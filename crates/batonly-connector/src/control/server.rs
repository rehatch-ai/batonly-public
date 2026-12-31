//! The control socket server: accept, the same-user check, connections,
//! the whole-socket limits, and the ops (ui-contract.md § 5.1 to § 5.5):
//! the reads of slice E1, from E2b every op of the executor's table but
//! `test.*` ([`QUEUE_OPS`]), from F1 `events.subscribe` (§ 5.4), which
//! streams the daemon's event log ([`crate::daemon::events`]) on the
//! connection that asked, from G1 the list reads and `command.status`,
//! and from H1 the config reads `config.get` and `config.diff`
//! ([`READ_OPS`]).
//!
//! Every changing op goes through the command queue (D8): the body is a
//! row of the `commands` table, the executor is woken, and the result is
//! read back when the executor's sink says a command finished. The socket
//! never writes the connector's state itself.
//!
//! The transport is apart (PR E2c): [`Server::accept_loop`] runs over any
//! [`Accept`], which yields a byte stream and whether its peer runs as the
//! connector's user. The Unix socket's is [`UnixAccept`] (`peer_cred`), the
//! Windows pipe's [`PipeAccept`] (the token SID of the client's process,
//! by its pid: no impersonation). The framing, limits, ops, events and
//! safety bound below are the same code for both.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use batonly_core::types::DeviceId;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;

use super::frame::{self, LineReader, Request, code, refusal};
use crate::daemon::activity::ActivityQuery;
use crate::daemon::events::{EventLog, Reader};

/// The whole socket's limits (ui-contract.md § 5.1).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// The longest request line, without its `\n`.
    pub request_max: usize,
    /// A request line, once begun, must be whole within this.
    pub line_within: Duration,
    /// `hello` must come within this of connecting.
    pub hello_within: Duration,
    /// A connection with nothing in flight is closed after this.
    pub idle_close: Duration,
    /// Connections at once.
    pub connections: usize,
    /// Requests in flight across all connections (safety ops apart).
    pub in_flight: usize,
    /// Requests in flight on one connection (safety ops apart).
    pub conn_in_flight: usize,
    /// Safety ops (`grant.revoke`, `task.stop`, `sharing.pause`,
    /// `peer.remove`: `commands::is_safety_op`) in flight across all
    /// connections: their own bound, apart from the others.
    pub safety_in_flight: usize,
    /// Queued (changing) ops a minute across all connections (safety ops
    /// apart).
    pub queued_per_minute: usize,
    /// Unsent output of one connection.
    pub output_max: usize,
    /// A connection that takes no bytes for this long is closed.
    pub write_stall: Duration,
    /// How long a stop may take before the server's tasks are aborted.
    pub stop_within: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            request_max: frame::REQUEST_MAX_BYTES,
            line_within: Duration::from_secs(10),
            hello_within: Duration::from_secs(5),
            idle_close: Duration::from_secs(60),
            connections: 8,
            in_flight: 16,
            conn_in_flight: 4,
            safety_in_flight: 16,
            queued_per_minute: 120,
            output_max: frame::OUTPUT_MAX_BYTES,
            write_stall: Duration::from_secs(10),
            stop_within: Duration::from_secs(1),
        }
    }
}

/// What `hello` reports about the connector.
#[derive(Debug, Clone)]
pub(crate) struct HelloInfo {
    pub connector_version: String,
    pub boot: String,
    pub started_at: String,
    pub restart_needed: bool,
}

/// What the socket reads and queues through. The daemon's is
/// [`super::DaemonLink`]; tests use their own.
pub(crate) trait Backend: Send + Sync + 'static {
    /// The connector's identity for `hello`. May block briefly (it reads
    /// the program file's identity).
    fn hello(&self) -> HelloInfo;
    /// `status.get`'s members (without `seq`). May block briefly.
    fn status(&self) -> Result<Value, Value>;
    /// Whether sharing is paused now. May block briefly.
    fn paused(&self) -> Result<bool, Value>;
    /// Whether a `sharing.` row numbered above `n` exists in the commands
    /// table, from any source (the socket or the file queue), finished or
    /// not. Blocks (the store).
    fn sharing_after(&self, n: i64) -> Result<bool, Value>;
    /// `approvals.list`'s items. May block briefly.
    fn approvals(&self) -> Result<Vec<Value>, Value>;
    /// `activity.list`'s members (without `seq`). Blocks (the stores).
    fn activity(&self, query: ActivityQuery) -> Result<Value, Value>;
    /// `peers.list`'s members (without `seq`). Blocks (the peer files).
    fn peers(&self) -> Result<Value, Value>;
    /// `notices.list`'s members (without `seq`, C49): the owner's notices.
    /// Blocks (the wire store and the peer files). A backend without them
    /// has none.
    fn notices(&self) -> Result<Value, Value> {
        Ok(json!({"notices": []}))
    }
    /// `reverify.view`'s members (without `seq`, C49 part 4a): the
    /// six-word check with `peer`, or `check: null` when there is none.
    /// Blocks (the wire store). A backend without checks has none.
    fn reverify_view(&self, peer: &DeviceId) -> Result<Value, Value> {
        Ok(json!({"peer": peer, "check": null}))
    }
    /// `grants.list`'s members (without `seq`). Blocks (the stores).
    fn grants(&self) -> Result<Value, Value>;
    /// `config.get`'s members (without `seq`, #387 PR H1). Blocks (reads
    /// `connector.toml`).
    fn config_get(&self) -> Result<Value, Value>;
    /// `config.diff`'s members for `patch` (without `seq`, #387 PR H1).
    /// Blocks (reads `connector.toml`).
    fn config_diff(&self, patch: &Value) -> Result<Value, Value>;
    /// `grant.preview` for `peer` and the body's `spec` (#387 PR G2): its
    /// members (without `seq`), or its refusal. Runs on the async threads
    /// (the daemon's checks are the issue's, which await). Without the
    /// daemon's, `unknown_command`.
    fn grant_preview(&self, peer: DeviceId, spec: Option<Value>) -> super::PreviewFuture {
        let _ = (peer, spec);
        no_preview()
    }
    /// Where queued command `n` stands (`command.status`). Blocks (the
    /// store).
    fn command_status(&self, n: i64) -> Result<CommandStatus, Value>;
    /// `lookup.opened` (C26): the lookup tool opened a page for `agent`;
    /// whether it counted for a card. From memory; without a daemon,
    /// nothing counts.
    fn lookup_opened(&self, agent: &str) -> Value {
        let _ = agent;
        json!({"counted": false})
    }
    /// `lookup.paused` (C27): a lookup for `agent` met a pause for the
    /// whole computer (`why`); whether a running card was marked. From
    /// memory; without a daemon, none is.
    fn lookup_paused(&self, agent: &str, why: crate::lookup::paused::Paused) -> Value {
        let _ = (agent, why);
        json!({"marked": false})
    }

    /// `lookup.home_addresses` (C74): the home's public addresses the
    /// connector holds, for the lookup tool. Without a daemon, refused, so
    /// the tool refuses every page.
    fn home_addresses(&self) -> Result<Value, Value> {
        Err(refusal(
            None,
            crate::daemon::cmd_code::COMMAND_FAILED,
            "the connector does not know the home's addresses now",
            json!({}),
        ))
    }

    /// The web search ops (C63): `websearch.state`, `websearch.key.set`,
    /// `websearch.key.remove` and `websearch.searched`, with their params
    /// (`bad_param` passed them). Without a daemon, `unknown_command`.
    fn web_search(&self, op: &str, params: &Map<String, Value>) -> Result<Value, Value> {
        let _ = (op, params);
        Err(refusal(
            None,
            crate::daemon::cmd_code::UNKNOWN_COMMAND,
            "the connector does not serve this op on its control socket",
            json!({}),
        ))
    }
    /// `friends.check` (C16 part 4): OpenRouter's lists read again for
    /// friends' cards. Without a daemon, `friends_not_served`.
    fn friends_check(&self) -> Result<Value, Value> {
        Err(refusal(
            None,
            crate::daemon::friends_check::CHECK_NOT_SERVED,
            crate::daemon::friends_check::NOT_SERVED_WHY,
            json!({}),
        ))
    }
    /// `pair.state` (G4b), from memory; without a daemon, no invitation.
    fn pair_state(&self) -> Value {
        json!({"phase": "none"})
    }
    /// `invite.link` (C12): the link of invite `id`, once, from memory;
    /// without a daemon, none. `terminal` (C89): the link is shown in a
    /// terminal (`batonly invite make`), not copied by the app.
    fn invite_link(&self, id: &str, terminal: bool) -> Result<Value, Value> {
        let _ = (id, terminal);
        Err(refusal(
            None,
            crate::daemon::invites_ctl::LINK_GONE,
            "this link was handed out already, or nobody took it in time; make a new one",
            json!({}),
        ))
    }
    /// Insert a command row; its number. Blocks (the store).
    fn enqueue(&self, body: &Value) -> Result<i64, Value>;
    /// Command `n`'s stored result, once finished. Blocks (the store).
    fn result(&self, n: i64) -> Result<Option<Value>, Value>;
    /// Whether command `n` has started. Blocks (the store).
    fn started(&self, n: i64) -> bool;
    /// Wake the executor: a row was added.
    fn wake(&self);
    /// Notified when a command starts or finishes.
    fn done(&self) -> &Notify;
    /// The daemon's event log (#387 PR F1): `events.subscribe` reads it,
    /// and every read answers with its `seq`.
    fn events(&self) -> &EventLog;
}

/// Where a queued command stands, for `command.status` (#387 PR G1).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CommandStatus {
    /// No row has this number.
    Unknown,
    /// In the queue, not started.
    Waiting,
    /// The executor is running it.
    Running,
    /// Finished: its stored result.
    Done(Value),
}

/// A transport's listener: each accepted connection, with the verdict of
/// the same-user check made on it before the connector reads any byte of
/// it or writes anything but the refusal (the check uses the connection's
/// handle only; [`peer_verdict`]: `Err` holds the words for the
/// connector's log).
pub(crate) trait Accept: Send + 'static {
    /// One accepted connection.
    type Conn: AsyncRead + AsyncWrite + Send + Unpin + 'static;
    /// The next connection. Cancel-safe: a connection is never lost when
    /// the future is dropped before it completes.
    fn accept(
        &mut self,
    ) -> impl Future<Output = std::io::Result<(Self::Conn, Result<(), String>)>> + Send;
}

/// The same-user decision, the same for both transports: `own` is the
/// connector's user (Unix: its effective uid; Windows: its token's SID),
/// `peer` what the OS said of the connecting process. `Ok` only when the
/// OS answered and the two are equal; otherwise the words for the log
/// (`other` names a user who is not the connector's).
pub(crate) fn peer_verdict<T: PartialEq>(
    own: &T,
    peer: &std::io::Result<T>,
    other: impl FnOnce(&T) -> String,
) -> Result<(), String> {
    match peer {
        Ok(p) if p == own => Ok(()),
        Ok(p) => Err(other(p)),
        Err(e) => Err(format!("whose user could not be read: {e}")),
    }
}

/// The peer's user id of an accepted connection. The OS's is
/// [`OsPeer`]; tests inject theirs, so they need no second user.
#[cfg(unix)]
pub(crate) trait PeerUid: Send + Sync + 'static {
    fn peer_uid(&self, s: &UnixStream) -> std::io::Result<u32>;
}

/// `getpeereid` on macOS, `SO_PEERCRED` on Linux (through tokio).
#[cfg(unix)]
pub(crate) struct OsPeer;

#[cfg(unix)]
impl PeerUid for OsPeer {
    fn peer_uid(&self, s: &UnixStream) -> std::io::Result<u32> {
        s.peer_cred().map(|c| c.uid())
    }
}

/// The Unix socket's listener: the peer's uid (`peers`) must be the
/// connector's effective uid.
#[cfg(unix)]
pub(crate) struct UnixAccept {
    pub listener: tokio::net::UnixListener,
    pub peers: Arc<dyn PeerUid>,
    pub uid: u32,
}

#[cfg(unix)]
impl Accept for UnixAccept {
    type Conn = UnixStream;

    async fn accept(&mut self) -> std::io::Result<(UnixStream, Result<(), String>)> {
        let (s, _) = self.listener.accept().await?;
        let verdict = peer_verdict(&self.uid, &self.peers.peer_uid(&s), |u| {
            format!("from uid {u}")
        });
        Ok((s, verdict))
    }
}

/// The Windows pipe's listener (ui-contract.md § 5.1, *Windows named
/// pipe*). One instance always waits for the next client; once one
/// connects, the next is made before the connection is handed over. Each
/// client's user, the token user of the process that opened the client end
/// (`GetNamedPipeClientProcessId`, that process held open and still running
/// while its token is read: [`batonly_winpipe::client_user`]), must be the
/// connector's token user. A client process the connector can't open or
/// whose token it can't read is refused the same way, never trusted.
#[cfg(windows)]
pub(crate) struct PipeAccept {
    pipe: batonly_winpipe::OwnerOnlyPipe,
    /// The instance waiting for a client; `None` after making one failed.
    next: Option<tokio::net::windows::named_pipe::NamedPipeServer>,
    user: batonly_winpipe::UserSid,
    /// One count per connection handed over (each holds a clone): with
    /// none and no waiting instance, the pipe is gone and is made again as
    /// a first instance, never joined.
    live: Arc<()>,
}

#[cfg(windows)]
impl PipeAccept {
    pub(crate) fn new(
        pipe: batonly_winpipe::OwnerOnlyPipe,
        first: tokio::net::windows::named_pipe::NamedPipeServer,
        user: batonly_winpipe::UserSid,
    ) -> Self {
        Self {
            pipe,
            next: Some(first),
            user,
            live: Arc::new(()),
        }
    }
}

/// A connected pipe instance; while it lives the pipe's name stays ours.
#[cfg(windows)]
pub(crate) struct PipeConn {
    inner: tokio::net::windows::named_pipe::NamedPipeServer,
    _live: Arc<()>,
}

#[cfg(windows)]
impl AsyncRead for PipeConn {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

#[cfg(windows)]
impl AsyncWrite for PipeConn {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(windows)]
impl Accept for PipeAccept {
    type Conn = PipeConn;

    async fn accept(&mut self) -> std::io::Result<(PipeConn, Result<(), String>)> {
        /// A client that connected and left before it was served.
        const ERROR_NO_DATA: i32 = 232;
        loop {
            if self.next.is_none() {
                // No instance waits (making one failed): with no
                // connection open either, the pipe is gone, and is made
                // again as a first instance so one another process made
                // meanwhile is refused, not joined.
                let first = Arc::strong_count(&self.live) == 1;
                self.next = Some(self.pipe.create(first)?);
            }
            let Some(waiting) = self.next.as_ref() else {
                continue;
            };
            // Cancel-safe (tokio): a client that connects while this is
            // dropped is found by the next call, on the same instance.
            match waiting.connect().await {
                Ok(()) => break,
                Err(e) if e.raw_os_error() == Some(ERROR_NO_DATA) => self.next = None,
                Err(e) => {
                    self.next = None;
                    return Err(e);
                }
            }
        }
        let Some(server) = self.next.take() else {
            return Err(std::io::Error::other("no pipe instance"));
        };
        // The next instance first, so a client always finds one waiting; a
        // failure is tried again at the next call.
        self.next = self.pipe.create(false).ok();
        let verdict = peer_verdict(&self.user, &batonly_winpipe::client_user(&server), |_| {
            "from another Windows user".to_owned()
        });
        Ok((
            PipeConn {
                inner: server,
                _live: Arc::clone(&self.live),
            },
            verdict,
        ))
    }
}

/// How the socket serves an op.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Served from read-only stores and memory.
    Read,
    /// A changing op through the queue.
    Queued,
    /// A safety op through the queue: exempt from the request limits.
    Safety,
    /// `events.subscribe`: answered at once from the event log, then
    /// event lines on this connection.
    Subscribe,
}

/// What one member of `params` must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Param {
    /// `true` or `false`.
    Bool,
    /// A string of at most [`TEXT_MAX_BYTES`].
    Text,
    /// A device ID (the executor's per-peer ordering key).
    Peer,
    /// An object, checked by the executor's own parser (`spec`, `shown`).
    Object,
    /// An object or `null` (`peer.remove`'s `pin`: `null` is "no peer
    /// file").
    ObjectOrNull,
    /// A list of at most [`LIST_MAX`] items or `null`, checked by the
    /// executor's own parser (`card.sentence_set`'s `sentence`: `null` is
    /// "the drafted one").
    ListOrNull,
    /// A list of at most [`LIST_MAX`] strings, each a [`Param::Text`].
    TextList,
    /// A non-negative integer.
    Count,
    /// An integer from the first bound to the second, both included.
    Range(u64, u64),
    /// An absolute path with no `..` (the connector writes there as its own
    /// user; the executor keeps its own checks).
    AbsPath,
}

/// The op groups `hello` names (ui-contract.md § 5.2). `sharer` (G1):
/// `activity.list`, `peers.list`, `grants.list`, `command.status`, and the
/// `grant.changed` and `command.done` events; `grant_preview` (G2):
/// `grant.preview`; `config_read` (H1): `config.get` and `config.diff`;
/// `config_write` (H2): `config.update` and `config.undo` (named only
/// while both are served: `config_write_is_named_only_with_both_ops`);
/// `pairing` (G4b): `pair.state`, `pair.invite`, `pair.decide` and
/// `pair.cancel`; `invites` (C12): `invite.make`, `invite.link`,
/// `invite.stop`, `invite.name` and the six-word switch's three (C15);
/// `lookup` (C26): `lookup.opened`, `lookup.paused` (C27) and
/// `lookup.home_addresses` (C74); `web_search` (C63): `websearch.state`,
/// `websearch.key.set`, `websearch.key.remove` and `websearch.searched`;
/// `friends` (C16 part 4): `friends.check`.
pub(crate) const FEATURES: &[&str] = &[
    "queue",
    "events",
    "status",
    "sharer",
    "grant_preview",
    "config_read",
    "config_write",
    "pairing",
    "invites",
    "lookup",
    "web_search",
    "friends",
];

/// The group of [`FEATURES`] a served op belongs to, as the app checks it
/// before asking (`control_client`); `None` for `hello` and
/// `approvals.list`, served from E1 without a group. ui-contract.md § 5.12
/// lists it per op (`control_the_documented_method_index_is_the_ops_the_socket_serves`).
#[cfg(test)]
pub(crate) fn feature_of(op: &str) -> Option<&'static str> {
    match op {
        "status.get" => Some("status"),
        SUBSCRIBE_OP => Some("events"),
        "activity.list" | "peers.list" | "grants.list" | "notices.list" | REVERIFY_VIEW_OP
        | "command.status" => Some("sharer"),
        crate::daemon::GRANT_PREVIEW_OP => Some("grant_preview"),
        "config.get" | "config.diff" => Some("config_read"),
        "config.update" | "config.undo" => Some("config_write"),
        "pair.state" | "pair.invite" | "pair.decide" | "pair.cancel" => Some("pairing"),
        "invite.make"
        | "invite.link"
        | "invite.stop"
        | "invite.name"
        | "invite.six_words"
        | "invite.six_words_on"
        | "invite.six_words_off" => Some("invites"),
        crate::lookup::report::OP | crate::lookup::report::PAUSED_OP | crate::lookup::home::OP => {
            Some("lookup")
        }
        _ if WEB_SEARCH_OPS.contains(&op) => Some("web_search"),
        crate::daemon::friends_check::OP_FRIENDS_CHECK => Some("friends"),
        _ if QUEUE_OPS.iter().any(|(o, _)| *o == op) => Some("queue"),
        _ => None,
    }
}

/// `reverify.view {peer}` (C49, part 4a): `peer` is required (the
/// allow-list let only a device ID through).
fn reverify_view(b: &dyn Backend, params: &Map<String, Value>) -> Result<Value, Value> {
    let peer = params
        .get("peer")
        .and_then(Value::as_str)
        .and_then(|p| p.parse::<DeviceId>().ok());
    let Some(peer) = peer else {
        return Err(refusal(
            None,
            crate::daemon::cmd_code::BAD_REQUEST,
            "`reverify.view` needs `peer`, a device ID",
            json!({"member": "peer"}),
        ));
    };
    b.reverify_view(&peer)
}

/// `grant.preview`'s answer where the backend has no daemon to ask.
pub(crate) fn no_preview() -> super::PreviewFuture {
    Box::pin(std::future::ready(Err(refusal(
        None,
        crate::daemon::cmd_code::UNKNOWN_COMMAND,
        "the connector does not serve this op on its control socket",
        json!({}),
    ))))
}

/// The longest string member of `params`.
pub(crate) const TEXT_MAX_BYTES: usize = 4096;
/// The longest list member of `params`.
pub(crate) const LIST_MAX: usize = 64;

/// The ops the socket serves from read-only stores and memory, with the
/// members each takes (an allow-list, as for the queue ops).
pub(crate) const READ_OPS: &[(&str, &[(&str, Param)])] = &[
    // Notes that hold for several entries:
    // - `activity.list`, `peers.list`, `grants.list`: G1.
    // - `config.get`, `config.diff`: H1: the config reads (`daemon::config_ops`); `patch`'s own
    //   bounds are checked there.
    // - `websearch.state`, `websearch.key.set`, `websearch.key.remove`, `websearch.searched`: C63:
    //   web search. Served straight from the socket, never through the command queue, whose table
    //   keeps each body on disk: the key must not be stored there. `websearch.key.set` and
    //   `websearch.key.remove` need `confirmed: true`, which the app sends only from its `sharing`
    //   window (a convention: any client of the owner's socket can send it).
    (
        "activity.list",
        &[
            (
                "recent_limit",
                Param::Range(0, crate::daemon::lists::ACTIVITY_RECENT_MAX),
            ),
            (
                "recent_hours",
                Param::Range(0, crate::daemon::lists::ACTIVITY_HOURS_MAX),
            ),
        ],
    ),
    ("approvals.list", &[]),
    // A row number of the `commands` table (SQLite's rowid: at most
    // `i64::MAX`).
    (
        "command.status",
        &[("command", Param::Range(1, i64::MAX.unsigned_abs()))],
    ),
    ("config.diff", &[("patch", Param::Object)]),
    ("config.get", &[]),
    // C16 part 4: "Check again" for friends' cards. No parameters; one at
    // a time, at most once in `friends_check::CHECK_EVERY_AT_MOST`. It
    // writes nothing: it reads OpenRouter's lists again (and, with no
    // route, makes the start check's small call on the owner's key).
    (crate::daemon::friends_check::OP_FRIENDS_CHECK, &[]),
    // G2: `grant.issue`'s members, without `confirmed` (a read takes no
    // yes).
    (
        crate::daemon::GRANT_PREVIEW_OP,
        &[("peer", Param::Peer), ("spec", Param::Object)],
    ),
    ("grants.list", &[]),
    // C12: a made invite link, once, from memory.
    (
        "invite.link",
        &[("invite", Param::Text), ("terminal", Param::Bool)],
    ),
    // C74: the home's public addresses the connector holds, from memory;
    // asking may start a refresh, nothing is written.
    (crate::lookup::home::OP, &[]),
    // C26: the lookup tool opened a page for this agent (or copy); counted
    // in memory for the card running there. Not a store read, but nothing
    // is written: it is served as a read.
    (crate::lookup::report::OP, &[("agent", Param::Text)]),
    // C27: a lookup for this agent met a pause for the whole computer;
    // marked in memory on the cards running there, as `lookup.opened`.
    (
        crate::lookup::report::PAUSED_OP,
        &[("agent", Param::Text), ("why", Param::Text)],
    ),
    // C49: the owner's notices, from the wire store.
    ("notices.list", &[]),
    // G4b: the open invitation, from memory.
    ("pair.state", &[]),
    ("peers.list", &[]),
    // C49, part 4a: where the six-word check with a device stands, from
    // the wire store (the six words while they are compared).
    (REVERIFY_VIEW_OP, &[("peer", Param::Peer)]),
    ("status.get", &[]),
    ("websearch.key.remove", &[("confirmed", Param::Bool)]),
    (
        "websearch.key.set",
        &[("key", Param::Text), ("confirmed", Param::Bool)],
    ),
    (
        crate::lookup::report::SEARCHED_OP,
        &[("agent", Param::Text), ("outcome", Param::Text)],
    ),
    ("websearch.state", &[]),
];

/// `reverify.view {peer}` (C49, part 4a): a read of the six-word check
/// with `peer`, in group `sharer`.
pub(crate) const REVERIFY_VIEW_OP: &str = "reverify.view";

/// The web search ops of [`READ_OPS`] (C63).
pub(crate) const WEB_SEARCH_OPS: &[&str] = &[
    "websearch.state",
    "websearch.key.set",
    "websearch.key.remove",
    crate::lookup::report::SEARCHED_OP,
];

/// `events.subscribe` (ui-contract.md § 5.4).
pub(crate) const SUBSCRIBE_OP: &str = "events.subscribe";

/// The members `events.subscribe` takes: `since` (a non-negative integer)
/// and `boot` (a string), nothing else.
pub(crate) const SUBSCRIBE_PARAMS: &[(&str, Param)] =
    &[("since", Param::Count), ("boot", Param::Text)];

/// Every op of the executor's table (`commands::TABLE`) but `test.*`, with
/// the members its body takes (ui-contract.md § 5.5: the queue body minus
/// `op`), read from the executor's handlers and the CLI's submitters.
/// `confirmed` is not listed: it is allowed, as a boolean, exactly on the
/// ops whose policy is `Confirm::Dialog` (`commands::CONFIRM_POLICY`). An
/// op's kind is not here either: a safety op is one the executor says is
/// (`commands::is_safety_op`). `control_socket_ops_are_the_executors`
/// fails when this list and the executor's table differ.
pub(crate) const QUEUE_OPS: &[(&str, &[(&str, Param)])] = {
    use Param::{AbsPath, Bool, Count, ListOrNull, Object, ObjectOrNull, Peer, Text, TextList};
    &[
        // Notes that hold for several entries:
        // - `pair.invite`, `pair.decide`, `pair.cancel`: Pairing as the sharer (G4b).
        // - `invite.make`, `invite.stop`, `invite.name`: Invite links (C12). `invite.stop` names a
        //   link by its record or its reference, never by the link itself.
        // - `invite.six_words`, `invite.six_words_on`, `invite.six_words_off`: The six-word switch
        //   (C15).
        // - `config.update`, `config.undo`: B's connector.toml (#387 PR H2); `patch`'s own bounds
        //   are checked by the command, as `config.diff` checks them.
        // - `skill.list`, `skill.switch_on`, `skill.switch_off`, `sharing.something_else_on`,
        //   `sharing.something_else_off`, `sharing.lookups_on`, `sharing.lookups_off`: What the
        //   agent offers (C19): the page passes names, never values (the note's part two, § 2.2).
        // - `card.files_off`, `card.files_on`: C25: "Friends can add a file" on one card (N22);
        //   `start` (C45): on only if the card's file switch was never set.
        // - `identity.rotate`, `identity.rotation`, `identity.exclude`, `identity.discard`: B's own
        //   device key change.
        // - `box.task.*`: Phase 3 box tasks (start/list history/usage/stop/kill), all through the
        //   daemon's BoxTaskControl; `attachments` items are checked by the executor.
        ("box.task.cancel", &[("friend_id", Text), ("task_id", Text)]),
        ("box.task.history", &[("friend_id", Text)]),
        ("box.task.kill", &[("friend_id", Text), ("task_id", Text)]),
        (
            "box.task.start",
            &[
                ("friend_id", Text),
                ("task_id", Text),
                ("timeout_ms", Count),
                ("attachments", ListOrNull),
            ],
        ),
        ("box.task.stop", &[("friend_id", Text), ("task_id", Text)]),
        ("box.task.usage", &[("friend_id", Text)]),
        ("card.files_off", &[("agent", Text), ("skill", Text)]),
        (
            "card.files_on",
            &[("agent", Text), ("skill", Text), ("start", Bool)],
        ),
        // C20: the owner's sentence for a card, or `null` for the drafted
        // one; its parts and limits are card.md's, checked by the command.
        (
            "card.sentence_set",
            &[("agent", Text), ("skill", Text), ("sentence", ListOrNull)],
        ),
        ("config.undo", &[("backup_id", Text)]),
        ("config.update", &[("patch", Object), ("preview_id", Text)]),
        ("connector.stop", &[]),
        ("grant.issue", &[("peer", Peer), ("spec", Object)]),
        ("grant.revoke", &[("peer", Peer), ("reason", Text)]),
        ("identity.discard", &[]),
        ("identity.exclude", &[("peer", Peer)]),
        ("identity.rotate", &[("confirmed_by", Text)]),
        ("identity.rotation", &[]),
        ("inbox.clear_set_aside", &[]),
        ("instance.export", &[("instance", Text), ("out", AbsPath)]),
        ("instance.list", &[]),
        ("instance.purge", &[("instance", Text), ("force", Bool)]),
        ("instance.reset", &[("instance", Text)]),
        ("instance.retry", &[("instance", Text)]),
        ("invite.make", &[]),
        ("invite.name", &[("name", Text), ("computer", Bool)]),
        ("invite.six_words", &[]),
        ("invite.six_words_off", &[]),
        ("invite.six_words_on", &[]),
        (
            "invite.stop",
            &[("invite", Text), ("link_ref", Text), ("all", Bool)],
        ),
        // The owner's notices (C49).
        // C17: "Check again" on a `disk_low` notice.
        ("notice.check_again", &[("notice", Text)]),
        ("notice.close", &[("notice", Text)]),
        ("pair.cancel", &[("session", Text)]),
        (
            "pair.decide",
            &[("session", Text), ("matched", Bool), ("words", TextList)],
        ),
        ("pair.invite", &[("name", Text)]),
        ("peer.confirm", &[("peer", Peer)]),
        // C49: the name the owner typed ("Add name"); empty takes it away.
        ("peer.name", &[("peer", Peer), ("name", Text)]),
        ("peer.own.clear", &[("peer", Peer)]),
        ("peer.own.set", &[("peer", Peer), ("shown", Object)]),
        ("peer.remove", &[("peer", Peer), ("pin", ObjectOrNull)]),
        ("relay.erase", &[("plan_id", Text)]),
        ("relay.erase.preview", &[]),
        ("reverify.cancel", &[("peer", Peer), ("session", Text)]),
        (
            "reverify.decide",
            &[
                ("peer", Peer),
                ("session", Text),
                ("matched", Bool),
                ("words", TextList),
            ],
        ),
        (
            "reverify.respond",
            &[("peer", Peer), ("session", Text), ("accept", Bool)],
        ),
        ("reverify.start", &[("peer", Peer)]),
        ("sharing.ask_off", &[("agent", Text)]),
        ("sharing.ask_on", &[("agent", Text)]),
        ("sharing.lookups_off", &[("agent", Text)]),
        ("sharing.lookups_on", &[("agent", Text)]),
        ("sharing.pause", &[]),
        // C52: "Remove everyone's access"; it names nobody.
        ("sharing.remove_all", &[]),
        ("sharing.resume", &[]),
        ("sharing.something_else_off", &[("agent", Text)]),
        ("sharing.something_else_on", &[("agent", Text)]),
        ("skill.list", &[("agent", Text)]),
        ("skill.switch_off", &[("agent", Text), ("skill", Text)]),
        ("skill.switch_on", &[("agent", Text), ("skill", Text)]),
        ("starter.events", &[("since", Count)]),
        ("starter.pause", &[]),
        (
            "starter.reset",
            &[("peer", Peer), ("requester_id", Text), ("agent_id", Text)],
        ),
        ("starter.reset_day", &[]),
        ("starter.resume", &[]),
        ("starter.set_budget", &[("daily_budget_usd", Text)]),
        ("starter.status", &[("peer", Peer)]),
        (
            "task.approve",
            &[("task", Text), ("view", Text), ("unseen_ack", Bool)],
        ),
        ("task.deny", &[("task", Text), ("note", Text)]),
        ("task.stop", &[("task", Text)]),
    ]
};

/// Whether `v` is what `p` asks for.
fn param_fits(p: Param, v: &Value) -> bool {
    let text = |v: &Value| v.as_str().is_some_and(|s| s.len() <= TEXT_MAX_BYTES);
    match p {
        Param::Bool => v.is_boolean(),
        Param::Text => text(v),
        Param::Peer => v
            .as_str()
            .is_some_and(|s| s.parse::<batonly_core::types::DeviceId>().is_ok()),
        Param::Object => v.is_object(),
        Param::ObjectOrNull => v.is_object() || v.is_null(),
        Param::ListOrNull => v.is_null() || v.as_array().is_some_and(|a| a.len() <= LIST_MAX),
        Param::TextList => v
            .as_array()
            .is_some_and(|a| a.len() <= LIST_MAX && a.iter().all(text)),
        Param::Count => v.is_u64(),
        Param::Range(lo, hi) => v.as_u64().is_some_and(|n| (lo..=hi).contains(&n)),
        Param::AbsPath => v.as_str().is_some_and(|s| {
            let p = std::path::Path::new(s);
            s.len() <= TEXT_MAX_BYTES
                && !s.contains('\0')
                && p.is_absolute()
                && !p.components().any(|c| c == std::path::Component::ParentDir)
        }),
    }
}

/// The first member of `params` that `op` does not take, or that is not
/// of its type; `None` when every member fits. An allow-list, so no member
/// the op does not name (`op`, or a `peer` on an op that names none)
/// reaches the executor's body or its ordering key.
pub(crate) fn bad_param<'a>(op: &str, params: &'a Map<String, Value>) -> Option<&'a str> {
    let spec: &[(&str, Param)] = if op == SUBSCRIBE_OP {
        SUBSCRIBE_PARAMS
    } else {
        READ_OPS
            .iter()
            .chain(QUEUE_OPS)
            .find(|(o, _)| *o == op)
            .map_or(&[], |(_, s)| *s)
    };
    let dialog = crate::daemon::confirm_of(op) == Some(crate::daemon::Confirm::Dialog);
    params
        .iter()
        .find(|(k, v)| {
            let want = if dialog && k.as_str() == "confirmed" {
                Some(Param::Bool)
            } else {
                spec.iter().find(|(n, _)| *n == k.as_str()).map(|(_, p)| *p)
            };
            !want.is_some_and(|p| param_fits(p, v))
        })
        .map(|(k, _)| k.as_str())
}

/// How the socket serves `op`; `None`: `unknown_command`.
pub(crate) fn kind_of(op: &str) -> Option<Kind> {
    if READ_OPS.iter().any(|(o, _)| *o == op) {
        return Some(Kind::Read);
    }
    if op == SUBSCRIBE_OP {
        return Some(Kind::Subscribe);
    }
    // `test.*` is never served, test build or not (it is not in the list;
    // this says it twice).
    if op.starts_with("test.") || !QUEUE_OPS.iter().any(|(o, _)| *o == op) {
        return None;
    }
    Some(if crate::daemon::is_safety_op(Some(op)) {
        Kind::Safety
    } else {
        Kind::Queued
    })
}

struct ConnInfo {
    open: HashSet<String>,
    /// Requests in flight here, safety ops apart.
    in_flight: usize,
    hello_done: bool,
    /// The connection holds a subscription: busy, never closed as idle
    /// or to make room.
    subscribed: bool,
    last_active: Instant,
    close: Arc<Notify>,
}

#[derive(Default)]
struct State {
    next_conn: u64,
    conns: BTreeMap<u64, ConnInfo>,
    in_flight: usize,
    safety_in_flight: usize,
    queued: VecDeque<Instant>,
    /// The last `sharing.pause` row the socket queued: a pause while it
    /// waits, or while sharing is still paused after it, is answered from
    /// it.
    pause_row: Option<i64>,
}

/// The server: shared by the accept loop and every connection.
pub(crate) struct Server {
    limits: Limits,
    backend: Arc<dyn Backend>,
    state: Mutex<State>,
    /// Held while a pause decides to join the last pause row or queue one:
    /// two pauses at once queue one row. Async, so no store I/O runs under
    /// `state`.
    pause_gate: tokio::sync::Mutex<()>,
    stop: watch::Sender<bool>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One line to the writer, or the end.
enum Out {
    Line(Vec<u8>),
    Close,
}

/// The sending half of a connection.
#[derive(Clone)]
struct Sender {
    tx: mpsc::UnboundedSender<Out>,
    pending: Arc<AtomicUsize>,
    /// Notified each time the writer has written a line.
    drained: Arc<Notify>,
    output_max: usize,
    close: Arc<Notify>,
}

impl Sender {
    /// Wait until the writer has nothing left to write: an event line is
    /// handed over only then, so a reader's backlog waits in its own
    /// bounded queue ([`Reader`]), never here.
    async fn wait_drained(&self) {
        loop {
            let drained = self.drained.notified();
            tokio::pin!(drained);
            drained.as_mut().enable();
            if self.pending.load(Ordering::SeqCst) == 0 {
                return;
            }
            drained.await;
        }
    }

    /// Queue a line; over the output cap the connection is closed instead.
    fn send(&self, v: &Value) {
        let mut line = v.to_string().into_bytes();
        line.push(b'\n');
        let len = line.len();
        let before = self.pending.fetch_add(len, Ordering::SeqCst);
        if before + len > self.output_max {
            self.pending.fetch_sub(len, Ordering::SeqCst);
            self.close.notify_one();
            return;
        }
        if self.tx.send(Out::Line(line)).is_err() {
            self.pending.fetch_sub(len, Ordering::SeqCst);
        }
    }

    fn finish(&self) {
        let _ = self.tx.send(Out::Close);
    }
}

/// Writes queued lines; a write that takes no bytes for `stall` closes the
/// connection.
async fn write_loop<W: AsyncWrite + Unpin>(
    mut wr: W,
    mut rx: mpsc::UnboundedReceiver<Out>,
    pending: Arc<AtomicUsize>,
    drained: Arc<Notify>,
    stall: Duration,
    close: Arc<Notify>,
) {
    while let Some(out) = rx.recv().await {
        match out {
            Out::Line(line) => {
                for chunk in line.chunks(64 * 1024) {
                    if !matches!(
                        tokio::time::timeout(stall, wr.write_all(chunk)).await,
                        Ok(Ok(()))
                    ) {
                        // `pending` stays raised for this line: the
                        // connection is closing, and its counter must not be
                        // reused afterwards.
                        close.notify_one();
                        return;
                    }
                }
                if !matches!(tokio::time::timeout(stall, wr.flush()).await, Ok(Ok(()))) {
                    close.notify_one();
                    return;
                }
                pending.fetch_sub(line.len(), Ordering::SeqCst);
                drained.notify_waiters();
            }
            Out::Close => {
                let _ = tokio::time::timeout(stall, wr.shutdown()).await;
                return;
            }
        }
    }
}

/// A connection's subscription: when dropped (the connection ends, or the
/// server stops), its forwarding task is aborted and its reader leaves the
/// log.
struct SubGuard {
    server: Arc<Server>,
    reader: Arc<Reader>,
    forward: tokio::task::JoinHandle<()>,
}

impl Drop for SubGuard {
    fn drop(&mut self) {
        self.forward.abort();
        self.server.backend.events().unsubscribe(&self.reader);
    }
}

/// Hands a subscription's lines to the connection's writer, one at a time
/// and only when it has written the last.
async fn forward(reader: Arc<Reader>, out: Sender) {
    loop {
        out.wait_drained().await;
        let ev = reader.next().await;
        out.send(&json!({"event": &*ev}));
    }
}

/// Removes the connection from the registry when it ends.
struct ConnGuard {
    server: Arc<Server>,
    id: u64,
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        lock(&self.server.state).conns.remove(&self.id);
    }
}

/// One request in flight: released when its task ends however it ends.
struct InFlight {
    server: Arc<Server>,
    conn: u64,
    id: String,
    safety: bool,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let mut st = lock(&self.server.state);
        if self.safety {
            st.safety_in_flight = st.safety_in_flight.saturating_sub(1);
        } else {
            st.in_flight = st.in_flight.saturating_sub(1);
        }
        if let Some(c) = st.conns.get_mut(&self.conn) {
            c.open.remove(&self.id);
            if !self.safety {
                c.in_flight = c.in_flight.saturating_sub(1);
            }
            c.last_active = Instant::now();
        }
    }
}

/// Why a request got no slot.
enum NoSlot {
    /// Answer with this line; the connection stays.
    Refuse(Value),
    /// The connection was closed meanwhile (evicted): end it.
    Close,
}

/// What to do after a line.
enum Flow {
    Go,
    Close,
}

impl Server {
    pub(crate) fn new(limits: Limits, backend: Arc<dyn Backend>) -> Arc<Self> {
        Arc::new(Self {
            limits,
            backend,
            state: Mutex::new(State::default()),
            pause_gate: tokio::sync::Mutex::new(()),
            stop: watch::channel(false).0,
        })
    }

    /// Ask the server to stop: no new connection or request is taken, and
    /// requests waiting on the queue are answered `connector_stopping`.
    pub(crate) fn request_stop(&self) {
        self.stop.send_replace(true);
    }

    /// [`Limits::stop_within`].
    pub(crate) fn stop_within(&self) -> Duration {
        self.limits.stop_within
    }

    fn stopping(&self) -> bool {
        *self.stop.borrow()
    }

    /// Accept until stopped; then give the connections the rest of
    /// [`Limits::stop_within`] to send their last lines.
    pub(crate) async fn accept_loop<A: Accept>(self: Arc<Self>, mut listener: A) {
        let mut conns = JoinSet::new();
        let mut stop = self.stop.subscribe();
        // A failing accept (out of file handles, say) is retried after a
        // pause that grows from 100 ms to 5 s, and logged once per new
        // error, not at every retry.
        let mut backoff: Option<Duration> = None;
        let mut logged: Option<String> = None;
        loop {
            tokio::select! {
                () = until_stop(&mut stop) => break,
                r = listener.accept() => match r {
                    Ok((s, verdict)) => {
                        if logged.take().is_some() {
                            batonly_core::elog!("batonly-connector: control socket: accepting again");
                        }
                        backoff = None;
                        let me = Arc::clone(&self);
                        conns.spawn(async move { me.admit(s, verdict).await });
                    }
                    Err(e) => {
                        let text = e.to_string();
                        if logged.as_deref() != Some(text.as_str()) {
                            batonly_core::elog!(
                                "batonly-connector: control socket: accept failed: {text}; retrying with a growing pause"
                            );
                            logged = Some(text);
                        }
                        let pause = backoff.map_or(Duration::from_millis(100), |d| {
                            (d * 2).min(Duration::from_secs(5))
                        });
                        backoff = Some(pause);
                        tokio::select! {
                            () = until_stop(&mut stop) => break,
                            () = tokio::time::sleep(pause) => {}
                        }
                    }
                },
                Some(_) = conns.join_next(), if !conns.is_empty() => {}
            }
        }
        drop(listener);
        let _ = tokio::time::timeout(self.limits.stop_within, async {
            while conns.join_next().await.is_some() {}
        })
        .await;
    }

    /// The same-user check's verdict (made by the transport, before a byte
    /// was read), then the connection limit, then serve.
    pub(crate) async fn admit<S>(self: Arc<Self>, s: S, verdict: Result<(), String>)
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let refuse = |code: &str, error: &str, params: Value| {
            let mut line = frame::refusal(None, code, error, params).to_string();
            line.push('\n');
            line
        };
        if let Err(why) = verdict {
            batonly_core::elog!("batonly-connector: control socket: refused a connection {why}");
            let line = refuse(
                code::PEER_NOT_SAME_USER,
                "the connecting process runs as another user",
                json!({}),
            );
            write_and_close(s, line.as_bytes(), self.limits.write_stall).await;
            return;
        }
        let Some((id, close)) = self.register() else {
            let line = refuse(
                code::TOO_MANY_CONNECTIONS,
                "the connector has too many control connections open",
                json!({"limit": self.limits.connections}),
            );
            write_and_close(s, line.as_bytes(), self.limits.write_stall).await;
            return;
        };
        self.serve(id, close, s).await;
    }

    /// Add a connection; at the limit an idle connection is closed to make
    /// room (one that has not said `hello` first, then the one idle
    /// longest), else `None`.
    fn register(&self) -> Option<(u64, Arc<Notify>)> {
        let mut st = lock(&self.state);
        if st.conns.len() >= self.limits.connections {
            let victim = st
                .conns
                .iter()
                .filter(|(_, c)| c.open.is_empty() && !c.subscribed)
                .min_by_key(|(_, c)| (c.hello_done, c.last_active))
                .map(|(id, _)| *id)?;
            if let Some(c) = st.conns.remove(&victim) {
                c.close.notify_one();
            }
        }
        st.next_conn += 1;
        let id = st.next_conn;
        let close = Arc::new(Notify::new());
        st.conns.insert(
            id,
            ConnInfo {
                open: HashSet::new(),
                in_flight: 0,
                hello_done: false,
                subscribed: false,
                last_active: Instant::now(),
                close: Arc::clone(&close),
            },
        );
        Some((id, close))
    }

    fn conn_busy(&self, id: u64) -> bool {
        lock(&self.state)
            .conns
            .get(&id)
            .is_some_and(|c| !c.open.is_empty() || c.subscribed)
    }

    fn conn_last_active(&self, id: u64) -> Instant {
        lock(&self.state)
            .conns
            .get(&id)
            .map_or_else(Instant::now, |c| c.last_active)
    }

    /// Serve one connection that passed the checks: read lines, answer
    /// them, close on the rules of § 5.1 and § 5.2.
    #[allow(clippy::too_many_lines)] // one connection's loop, read in order
    pub(crate) async fn serve<S>(self: Arc<Self>, id: u64, close: Arc<Notify>, io: S)
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let _guard = ConnGuard {
            server: Arc::clone(&self),
            id,
        };
        let (rd, wr) = tokio::io::split(io);
        let (tx, rx) = mpsc::unbounded_channel();
        let pending = Arc::new(AtomicUsize::new(0));
        let drained = Arc::new(Notify::new());
        let out = Sender {
            tx,
            pending: Arc::clone(&pending),
            drained: Arc::clone(&drained),
            output_max: self.limits.output_max,
            close: Arc::clone(&close),
        };
        let mut writer = tokio::spawn(write_loop(
            wr,
            rx,
            pending,
            drained,
            self.limits.write_stall,
            Arc::clone(&close),
        ));
        let mut reader = LineReader::new(rd, self.limits.request_max);
        let connected = Instant::now();
        let mut line_started: Option<Instant> = None;
        let mut hello_done = false;
        let mut tasks = JoinSet::new();
        // The connection's one subscription, if it made one.
        let mut sub: Option<SubGuard> = None;
        let mut stop = self.stop.subscribe();
        let mut stopped = false;
        'conn: loop {
            loop {
                match reader.take_line() {
                    Err(frame::TooLarge) => {
                        out.send(&refusal(
                            None,
                            code::REQUEST_TOO_LARGE,
                            "the request line is too large",
                            json!({"limit_bytes": self.limits.request_max}),
                        ));
                        break 'conn;
                    }
                    Ok(Some(line)) => {
                        line_started = reader.has_partial().then(Instant::now);
                        if let Some(c) = lock(&self.state).conns.get_mut(&id) {
                            c.last_active = Instant::now();
                        }
                        match self
                            .on_line(id, &line, &mut hello_done, &out, &mut tasks, &mut sub)
                            .await
                        {
                            Flow::Go => {}
                            Flow::Close => break 'conn,
                        }
                    }
                    Ok(None) => break,
                }
            }
            // When the connection closes unless something happens: `hello`
            // within its time, a begun line within its own (until `hello`,
            // the earlier of the two), and, with nothing in flight, the idle
            // time. Looked at again at least every second.
            let close_at = |line_started: Option<Instant>| {
                let hello_by = (!hello_done).then(|| connected + self.limits.hello_within);
                let line_by = line_started.map(|t| t + self.limits.line_within);
                let idle_by = (hello_done && line_started.is_none() && !self.conn_busy(id))
                    .then(|| self.conn_last_active(id) + self.limits.idle_close);
                [hello_by, line_by, idle_by].into_iter().flatten().min()
            };
            let now = Instant::now();
            let deadline = close_at(line_started).map_or(now + Duration::from_secs(1), |t| {
                t.min(now + Duration::from_secs(1))
            });
            tokio::select! {
                () = close.notified() => break,
                () = until_stop(&mut stop) => {
                    stopped = true;
                    break;
                }
                r = reader.read_some() => match r {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if line_started.is_none() {
                            line_started = Some(Instant::now());
                        }
                    }
                },
                () = tokio::time::sleep_until(deadline) => {
                    // Closed only if a rule still holds now: a request may
                    // have ended meanwhile, which counts as activity.
                    if close_at(line_started).is_some_and(|t| Instant::now() >= t) {
                        break;
                    }
                }
                Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            }
        }
        // The subscription ends with the connection: no event line after
        // this.
        drop(sub.take());
        if stopped {
            // Requests answer `connector_stopping` on their own; give them
            // a moment to, within the stop's budget.
            let _ = tokio::time::timeout(self.limits.stop_within / 2, async {
                while tasks.join_next().await.is_some() {}
            })
            .await;
        }
        drop(tasks);
        out.finish();
        drop(out);
        if tokio::time::timeout(
            self.limits.write_stall.min(Duration::from_secs(1)),
            &mut writer,
        )
        .await
        .is_err()
        {
            writer.abort();
        }
    }

    /// Answer one request line.
    async fn on_line(
        self: &Arc<Self>,
        conn: u64,
        line: &[u8],
        hello_done: &mut bool,
        out: &Sender,
        tasks: &mut JoinSet<()>,
        sub: &mut Option<SubGuard>,
    ) -> Flow {
        let req = match frame::parse_request(line) {
            Ok(r) => r,
            Err(id) => {
                out.send(&refusal(
                    id.as_deref(),
                    code::BAD_FRAME,
                    "the line is not one JSON object with `id` and `op` (and `params`)",
                    json!({}),
                ));
                return Flow::Close;
            }
        };
        if !*hello_done {
            return self.on_hello(conn, &req, hello_done, out).await;
        }
        let id = req.id.as_str();
        if req.op == "hello" {
            out.send(&refusal(
                Some(id),
                crate::daemon::cmd_code::BAD_REQUEST,
                "`hello` was already answered on this connection",
                json!({}),
            ));
            return Flow::Go;
        }
        let Some(kind) = kind_of(&req.op) else {
            out.send(&refusal(
                Some(id),
                crate::daemon::cmd_code::UNKNOWN_COMMAND,
                "the connector does not serve this op on its control socket",
                json!({}),
            ));
            return Flow::Go;
        };
        if let Some(member) = bad_param(&req.op, &req.params) {
            out.send(&refusal(
                Some(id),
                crate::daemon::cmd_code::BAD_REQUEST,
                "`params` holds a member this op does not take, or one of the wrong type",
                json!({"member": clip(member)}),
            ));
            return Flow::Go;
        }
        if self.stopping() {
            out.send(&stopping(id));
            return Flow::Go;
        }
        if kind == Kind::Subscribe {
            self.on_subscribe(conn, &req, out, sub);
            return Flow::Go;
        }
        let guard = match self.take_slot(conn, id, kind) {
            Ok(g) => g,
            Err(NoSlot::Refuse(v)) => {
                out.send(&v);
                return Flow::Go;
            }
            Err(NoSlot::Close) => return Flow::Close,
        };
        let me = Arc::clone(self);
        let out = out.clone();
        tasks.spawn(async move {
            let _guard = guard;
            let v = me.run(&req, kind, &out).await;
            out.send(&v);
        });
        Flow::Go
    }

    /// The first request: `hello` or the connection closes.
    async fn on_hello(
        &self,
        conn: u64,
        req: &Request,
        hello_done: &mut bool,
        out: &Sender,
    ) -> Flow {
        let id = req.id.as_str();
        if req.op != "hello" {
            out.send(&refusal(
                Some(id),
                code::HELLO_REQUIRED,
                "the first request must be `hello`",
                json!({}),
            ));
            return Flow::Close;
        }
        let Some(hello) = frame::parse_hello(&req.params) else {
            out.send(&refusal(
                Some(id),
                code::BAD_FRAME,
                "`hello` needs `versions`, a list of integers",
                json!({}),
            ));
            return Flow::Close;
        };
        let Some(version) = frame::choose_version(&hello.versions) else {
            out.send(&frame::version_refusal(id));
            return Flow::Close;
        };
        // Off the async threads: it reads the program file's identity
        // (`restart_needed`).
        let Some(info) = self.blocking(Backend::hello).await else {
            return Flow::Close;
        };
        out.send(&json!({
            "id": id,
            "ok": true,
            "result": {
                "version": version,
                // `queue`: every op of the executor's table (E2b).
                "features": FEATURES,
                "connector_version": info.connector_version,
                "boot": info.boot,
                "started_at": info.started_at,
                "restart_needed": info.restart_needed,
            },
        }));
        *hello_done = true;
        if let Some(c) = lock(&self.state).conns.get_mut(&conn) {
            c.hello_done = true;
        }
        Flow::Go
    }

    /// `events.subscribe {since?, boot?}`: one per connection
    /// (`subscription_exists`). The log registers the reader and this
    /// writes the `{boot, seq}` answer under the log's lock, so the answer
    /// comes before any event line and no event falls between them.
    fn on_subscribe(
        self: &Arc<Self>,
        conn: u64,
        req: &Request,
        out: &Sender,
        sub: &mut Option<SubGuard>,
    ) {
        let id = req.id.as_str();
        if sub.is_some() {
            out.send(&refusal(
                Some(id),
                code::SUBSCRIPTION_EXISTS,
                "this connection already holds a subscription; open another connection",
                json!({}),
            ));
            return;
        }
        // `bad_param` checked the types.
        let since = req.params.get("since").and_then(Value::as_u64);
        let boot = req.params.get("boot").and_then(Value::as_str);
        let reader = self.backend.events().subscribe(since, boot, |boot, seq| {
            out.send(&json!({"id": id, "ok": true, "result": {"boot": boot, "seq": seq}}));
        });
        if let Some(c) = lock(&self.state).conns.get_mut(&conn) {
            c.subscribed = true;
        }
        let forward = tokio::spawn(forward(Arc::clone(&reader), out.clone()));
        *sub = Some(SubGuard {
            server: Arc::clone(self),
            reader,
            forward,
        });
    }

    /// The request limits, the duplicate check and the slot it holds.
    fn take_slot(self: &Arc<Self>, conn: u64, id: &str, kind: Kind) -> Result<InFlight, NoSlot> {
        let too_many = |limit: usize, retry_after_ms: u64, error: &str| {
            NoSlot::Refuse(refusal(
                Some(id),
                code::TOO_MANY_REQUESTS,
                error,
                json!({"limit": limit, "retry_after_ms": retry_after_ms}),
            ))
        };
        let mut st = lock(&self.state);
        let now = Instant::now();
        while st
            .queued
            .front()
            .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
        {
            st.queued.pop_front();
        }
        let Some(c) = st.conns.get(&conn) else {
            // Closed to make room for another connection.
            return Err(NoSlot::Close);
        };
        if c.open.contains(id) {
            return Err(NoSlot::Refuse(refusal(
                Some(id),
                code::DUPLICATE_REQUEST_ID,
                "this request id is already open on this connection",
                json!({}),
            )));
        }
        let safety = kind == Kind::Safety;
        if safety {
            if st.safety_in_flight >= self.limits.safety_in_flight {
                return Err(too_many(
                    self.limits.safety_in_flight,
                    1000,
                    "too many stop, pause, revoke or unpair requests are in flight; send this one through the file queue",
                ));
            }
        } else {
            if st.in_flight >= self.limits.in_flight {
                return Err(too_many(
                    self.limits.in_flight,
                    1000,
                    "too many control requests are in flight",
                ));
            }
            if c.in_flight >= self.limits.conn_in_flight {
                return Err(too_many(
                    self.limits.conn_in_flight,
                    1000,
                    "too many control requests are in flight on this connection",
                ));
            }
        }
        if kind == Kind::Queued {
            if st.queued.len() >= self.limits.queued_per_minute {
                let retry = st.queued.front().map_or(1000, |t| {
                    let left = Duration::from_secs(60).saturating_sub(now.duration_since(*t));
                    u64::try_from(left.as_millis()).unwrap_or(60_000).max(1)
                });
                return Err(too_many(
                    self.limits.queued_per_minute,
                    retry,
                    "too many changing control requests this minute",
                ));
            }
            st.queued.push_back(now);
        }
        if safety {
            st.safety_in_flight += 1;
        } else {
            st.in_flight += 1;
        }
        if let Some(c) = st.conns.get_mut(&conn) {
            c.open.insert(id.to_owned());
            if !safety {
                c.in_flight += 1;
            }
        }
        Ok(InFlight {
            server: Arc::clone(self),
            conn,
            id: id.to_owned(),
            safety,
        })
    }

    /// Run one admitted request; its final line.
    async fn run(self: &Arc<Self>, req: &Request, kind: Kind, out: &Sender) -> Value {
        let id = req.id.as_str();
        match (kind, req.op.as_str()) {
            (Kind::Read, crate::daemon::GRANT_PREVIEW_OP) => {
                let seq = self.backend.events().seq();
                // `bad_param` checked the type: a `peer` given parses.
                let Some(peer) = req
                    .params
                    .get("peer")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<DeviceId>().ok())
                else {
                    return refusal(
                        Some(id),
                        crate::daemon::cmd_code::NO_PEER_NAMED,
                        "no peer named",
                        json!({}),
                    );
                };
                let preview = self
                    .backend
                    .grant_preview(peer, req.params.get("spec").cloned());
                let mut stop = self.stop.subscribe();
                tokio::select! {
                    r = preview => match r {
                        Ok(mut v) => {
                            v["seq"] = json!(seq);
                            json!({"id": id, "ok": true, "result": v})
                        }
                        Err(mut v) => {
                            v["id"] = json!(id);
                            v
                        }
                    },
                    () = until_stop(&mut stop) => stopping(id),
                }
            }
            (Kind::Read, op) => {
                // The `seq` the read is at, taken before it reads: an event
                // above it may or may not be in what it read, and the app
                // applies it either way (ui-contract.md § 5.4).
                let seq = self.backend.events().seq();
                let backend = Arc::clone(&self.backend);
                let op = op.to_owned();
                let params = req.params.clone();
                let read =
                    tokio::task::spawn_blocking(move || read_op(backend.as_ref(), &op, &params))
                        .await;
                match read {
                    Ok(Ok(mut v)) => {
                        v["seq"] = json!(seq);
                        json!({"id": id, "ok": true, "result": v})
                    }
                    Ok(Err(mut v)) => {
                        v["id"] = json!(id);
                        v
                    }
                    Err(_) => store_error(id),
                }
            }
            // Answered in `on_line`, never run as a request.
            (Kind::Subscribe, _) => store_error(id),
            (Kind::Queued | Kind::Safety, op) => {
                // `params` passed `bad_param`: no `op` among them.
                let mut body = req.params.clone();
                body.insert("op".to_owned(), Value::from(op));
                self.run_queued(id, Value::Object(body), op == "sharing.pause", out)
                    .await
            }
        }
    }

    /// Run `f` on the backend off the async threads (store I/O); `None`
    /// if it panicked.
    async fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&dyn Backend) -> T + Send + 'static,
    ) -> Option<T> {
        let b = Arc::clone(&self.backend);
        tokio::task::spawn_blocking(move || f(b.as_ref()))
            .await
            .ok()
    }

    /// For a pause: the last pause row to join (still waiting), or that
    /// row's answer (it succeeded and sharing is still paused). `None`:
    /// queue a new one. Called under `pause_gate`.
    ///
    /// Only while no `sharing.` row came after it (a resume from the
    /// socket or the file queue, waiting or done): the executor runs a
    /// family in row order, so "resume, then pause" ends paused only if the
    /// pause is a row above the resume. A store that cannot be read queues
    /// a new row too.
    async fn last_pause(&self) -> Option<Result<i64, Value>> {
        let n = lock(&self.state).pause_row?;
        let (result, paused, after) = self
            .blocking(move |b| (b.result(n), b.paused(), b.sharing_after(n)))
            .await?;
        if after != Ok(false) {
            return None;
        }
        match (result, paused) {
            (Ok(None), _) => Some(Ok(n)),
            (Ok(Some(r)), Ok(true)) if r.get("ok") == Some(&Value::Bool(true)) => Some(Err(r)),
            _ => None,
        }
    }

    /// Queue `body` (or, for a pause, join or answer from the socket's last
    /// pause), report progress, and wait for the result.
    async fn run_queued(&self, id: &str, body: Value, pause: bool, out: &Sender) -> Value {
        let n = {
            let _gate = if pause {
                Some(self.pause_gate.lock().await)
            } else {
                None
            };
            let last = if pause { self.last_pause().await } else { None };
            match last {
                Some(Ok(n)) => n,
                Some(Err(r)) => return answer(id, r),
                None => {
                    let queued = self.blocking(move |b| b.enqueue(&body)).await;
                    match queued {
                        Some(Ok(n)) => {
                            if pause {
                                lock(&self.state).pause_row = Some(n);
                            }
                            n
                        }
                        Some(Err(mut v)) => {
                            v["id"] = json!(id);
                            return v;
                        }
                        None => return store_error(id),
                    }
                }
            }
        };
        self.backend.wake();
        out.send(&json!({"id": id, "progress": {"command": n, "state": "waiting"}}));
        let mut told_running = false;
        let mut stop = self.stop.subscribe();
        loop {
            let notified = self.backend.done().notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let Some((result, started)) = self
                .blocking(move |b| (b.result(n), !told_running && b.started(n)))
                .await
            else {
                return store_error(id);
            };
            match result {
                Ok(Some(r)) => return answer(id, r),
                Ok(None) => {}
                Err(mut v) => {
                    v["id"] = json!(id);
                    return v;
                }
            }
            if started {
                told_running = true;
                out.send(&json!({"id": id, "progress": {"command": n, "state": "running"}}));
            }
            tokio::select! {
                () = &mut notified => {}
                // A result written by a path that does not notify is still
                // seen.
                () = tokio::time::sleep(Duration::from_secs(1)) => {}
                () = until_stop(&mut stop) => return stopping(id),
            }
        }
    }
}

/// `lookup.paused` (C27): `agent` and a known `why`, else `bad_request`.
fn lookup_paused(b: &dyn Backend, params: &Map<String, Value>) -> Result<Value, Value> {
    let agent = params
        .get("agent")
        .and_then(Value::as_str)
        .filter(|a| !a.is_empty());
    let why = params
        .get("why")
        .and_then(Value::as_str)
        .and_then(crate::lookup::paused::Paused::from_code);
    match (agent, why) {
        (Some(agent), Some(why)) => Ok(b.lookup_paused(agent, why)),
        (None, _) => Err(refusal(
            None,
            crate::daemon::cmd_code::BAD_REQUEST,
            "`lookup.paused` needs `agent`, the agent the lookup was for",
            json!({"member": "agent"}),
        )),
        (Some(_), None) => Err(refusal(
            None,
            crate::daemon::cmd_code::BAD_REQUEST,
            "`lookup.paused` needs `why`: `vpn`, `offline` or `cannot_check`",
            json!({"member": "why"}),
        )),
    }
}

/// Serve read op `op` (its `params` passed `bad_param`); its result
/// without `seq`, or its refusal (without `id`).
fn read_op(b: &dyn Backend, op: &str, params: &Map<String, Value>) -> Result<Value, Value> {
    let int = |k: &str| params.get(k).and_then(Value::as_u64);
    match op {
        "status.get" => b.status(),
        "pair.state" => Ok(b.pair_state()),
        "invite.link" => b.invite_link(
            params
                .get("invite")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            params.get("terminal").and_then(Value::as_bool) == Some(true),
        ),
        crate::lookup::report::OP => match params.get("agent").and_then(Value::as_str) {
            Some(agent) if !agent.is_empty() => Ok(b.lookup_opened(agent)),
            _ => Err(refusal(
                None,
                crate::daemon::cmd_code::BAD_REQUEST,
                "`lookup.opened` needs `agent`, the agent the page was opened for",
                json!({"member": "agent"}),
            )),
        },
        crate::lookup::report::PAUSED_OP => lookup_paused(b, params),
        crate::lookup::home::OP => b.home_addresses(),
        _ if WEB_SEARCH_OPS.contains(&op) => b.web_search(op, params),
        crate::daemon::friends_check::OP_FRIENDS_CHECK => b.friends_check(),
        "approvals.list" => b.approvals().map(|items| json!({"items": items})),
        "activity.list" => {
            let d = ActivityQuery::default();
            // `bad_param` bounded both.
            let n = |k: &str, or: u32| int(k).and_then(|v| u32::try_from(v).ok()).unwrap_or(or);
            b.activity(ActivityQuery {
                recent_limit: n("recent_limit", d.recent_limit),
                recent_hours: n("recent_hours", d.recent_hours),
            })
        }
        "peers.list" => b.peers(),
        "grants.list" => b.grants(),
        "notices.list" => b.notices(),
        REVERIFY_VIEW_OP => reverify_view(b, params),
        "config.get" => b.config_get(),
        "config.diff" => {
            let Some(patch) = params.get("patch") else {
                return Err(refusal(
                    None,
                    crate::daemon::cmd_code::BAD_REQUEST,
                    "`config.diff` needs `patch`, the settings to change",
                    json!({"member": "patch"}),
                ));
            };
            b.config_diff(patch)
        }
        "command.status" => {
            let Some(n) = int("command").and_then(|v| i64::try_from(v).ok()) else {
                return Err(refusal(
                    None,
                    crate::daemon::cmd_code::BAD_REQUEST,
                    "`command.status` needs `command`, a command row number",
                    json!({"member": "command"}),
                ));
            };
            let state = b.command_status(n)?;
            let mut v = json!({"command": n});
            match state {
                CommandStatus::Unknown => {
                    return Err(refusal(
                        None,
                        code::UNKNOWN_COMMAND_ROW,
                        "no queued command has this number",
                        json!({"command": n}),
                    ));
                }
                CommandStatus::Waiting => v["state"] = json!("waiting"),
                CommandStatus::Running => v["state"] = json!("running"),
                CommandStatus::Done(stored) => {
                    v["state"] = json!("done");
                    // The final line the op itself was answered with,
                    // without its `id`.
                    let mut a = answer("", stored);
                    if let Value::Object(m) = &mut a {
                        m.remove("id");
                    }
                    v["answer"] = a;
                }
            }
            Ok(v)
        }
        // `kind_of` serves no other read.
        _ => Err(refusal(
            None,
            crate::daemon::cmd_code::UNKNOWN_COMMAND,
            "the connector does not serve this op on its control socket",
            json!({}),
        )),
    }
}

/// A client's member name for `params.member`: at most 64 bytes, cut at a
/// character boundary.
fn clip(s: &str) -> &str {
    let mut end = s.len().min(64);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// `store_error` for request `id`, with a fixed text.
fn store_error(id: &str) -> Value {
    refusal(
        Some(id),
        code::STORE_ERROR,
        "the connector's store could not be read or written",
        json!({}),
    )
}

/// Resolves once the stop flag is set (or its sender is gone).
async fn until_stop(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|s| *s).await;
}

/// `connector_stopping` for request `id`.
fn stopping(id: &str) -> Value {
    refusal(
        Some(id),
        code::CONNECTOR_STOPPING,
        "the connector is stopping; a command already queued runs at its next start unless it lapses first",
        json!({}),
    )
}

/// A queued command's stored result as a socket answer: `{id, ok: true,
/// result}` without the stored `ok`, or the stored refusal with `id`.
pub(crate) fn answer(id: &str, stored: Value) -> Value {
    match stored {
        Value::Object(mut m) if m.get("ok") == Some(&Value::Bool(true)) => {
            m.remove("ok");
            json!({"id": id, "ok": true, "result": Value::Object(m)})
        }
        Value::Object(mut m) => {
            m.insert("id".to_owned(), Value::from(id));
            if !m.contains_key("code") {
                let c = crate::daemon::cmd_code::COMMAND_FAILED;
                m.insert("code".to_owned(), Value::from(c));
                m.insert("reason".to_owned(), Value::from(c));
                m.entry("params")
                    .or_insert_with(|| Value::Object(Map::new()));
            }
            Value::Object(m)
        }
        _ => refusal(
            Some(id),
            crate::daemon::cmd_code::COMMAND_FAILED,
            "the connector's answer was not an object",
            json!({}),
        ),
    }
}

/// Write one line to a connection that is refused, then close it.
async fn write_and_close<S: AsyncWrite + Unpin>(mut s: S, line: &[u8], stall: Duration) {
    let _ = tokio::time::timeout(stall.min(Duration::from_secs(1)), async {
        let _ = s.write_all(line).await;
        let _ = s.shutdown().await;
    })
    .await;
}
