//! B's app as a client of the connector's control socket (#387 PR F3a;
//! ui-contract.md § 5.1, § 5.2, § 5.4, § 5.7 step 3, § 5.10).
//!
//! Only this Rust side talks to the socket (AP-5, AD-09): the window calls
//! Tauri commands with IDs, and `confirmed` comes from Rust
//! ([`crate::approvals`]'s `decision`), never from the page.
//!
//! - **Where.** The socket path is derived from the connector's data folder
//!   by the connector's own rule
//!   ([`batonly_connector::control_client::expected_socket`]); the pointer
//!   file `connector/control.path` is read at every connect as a hint: its
//!   code says why there is no socket, and its `path` is accepted only when
//!   it is the expected one (otherwise `control_path_unsafe` with
//!   `not_expected_path`), so it never redirects the client.
//! - **Checks before a byte is sent.** The socket's folder (opened without
//!   following a link, owned by this user, no group or other bits), then,
//!   once connected, the server's uid (`server_not_same_user`), then
//!   `hello {versions: [1]}`, whose `features` say what may be asked. On
//!   Windows (#387 PR E2c) the endpoint is the connector's named pipe: no
//!   folder, the pipe opened with identification only, and the server's
//!   user is the token user of the process that made the pipe instance.
//! - **Two connections.** One for calls (one at a time, each with its own
//!   request ID; `progress` lines are read and kept) and one for events
//!   (`events.subscribe {since?, boot?}`). After each subscription the app
//!   reads `status.get` and `approvals.list` again, then applies only events
//!   above the `seq` those reads answered; a `resync` or a `seq` that jumps
//!   reads both again.
//! - **No polling.** While the socket is not reachable the app tries again
//!   after a backoff (1 s, doubling to 30 s: [`backoff`]; to 5 minutes
//!   for a connector without `events`: [`backoff_without_events`]).
//!   Meanwhile approvals keep the file queue and the 3 s look at the task
//!   store (D7), which stops while the events connection is up.
//! - **A quiet events connection.** The connector sends no keep-alive, so
//!   silence alone is not taken as an end: after 30 s with no change
//!   ([`CHECK_AFTER`]) the look asks `status.get` on the call connection
//!   once. An answer (or a refusal) means the connector is up and the look
//!   waits again; anything else ends `live`, so the look scans and
//!   decisions use the file queue, and the events connection, which reads
//!   with the same 30 s limit, is dropped and made again.
//!
//! Unix and Windows: the protocol logic here is the same for both; only
//! the endpoint and the user check differ, and those come from
//! [`batonly_connector::control_client`].

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use batonly_connector::control_client::{self as socket, Stream};
use batonly_connector::daemon::PendingApproval;
use serde_json::{Map, Value, json};
use tauri::{AppHandle, Emitter as _};

use crate::approvals::{Approvals, DecideError as ControlError};

/// Sent with the connector's `status.get` result whenever an event says
/// part of it changed.
pub const CONNECTOR_STATUS_EVENT: &str = "connector-status-updated";

/// The window's notices (#387 PR F3b; ui-contract.md § 5.10): each carries
/// only `{seq}`, the event's, and the window reads the list again with its
/// command. `task.changed`: `connector_activity`.
pub const CONNECTOR_ACTIVITY_EVENT: &str = "connector-activity-updated";
/// `peer.changed`: `connector_peers`.
pub const CONNECTOR_PEERS_EVENT: &str = "connector-peers-updated";
/// `grant.changed`: `connector_grants`.
pub const CONNECTOR_GRANTS_EVENT: &str = "connector-grants-updated";
/// `notices.changed` (C49): `connector_notices`.
pub const CONNECTOR_NOTICES_EVENT: &str = "connector-notices-updated";
/// `reverify.changed` (C49 part 4b): the six-word check with a person
/// changed; the person's page reads `connector_reverify_view` again. Only
/// `{seq}`, as the others: never the words.
pub const CONNECTOR_REVERIFY_EVENT: &str = "connector-reverify-updated";

/// The events after which `status.get` is read again.
const STATUS_EVENTS: &[&str] = &[
    "health.changed",
    "agents.changed",
    "sharing.changed",
    "pairing.changed",
    "warnings.changed",
    "peer.changed",
];

/// The events after which `approvals.list` is read again.
const APPROVAL_EVENTS: &[&str] = &["approval.waiting", "approval.ended"];

/// `hello` must be answered within this (the connector's own limit).
const HELLO_WITHIN: Duration = Duration::from_secs(5);
/// The most a [`Client::probe`] waits: the connection, then `hello`, each
/// within [`HELLO_WITHIN`] (`connect`). `OneRead`'s wait covers it (#1890).
pub(crate) const PROBE_WITHIN: Duration = Duration::from_secs(2 * HELLO_WITHIN.as_secs());
/// A read's answer must come within this.
const READ_WITHIN: Duration = Duration::from_secs(10);
/// How long "Check again" is waited for: the connector reads OpenRouter's
/// lists, and with no route set makes a test call on each model it could
/// use, each bounded by the proxy's upstream limit (one minute). Past this
/// the check still runs; its end shows in the status.
const CHECK_WITHIN: Duration = Duration::from_secs(150);
/// How long a queued op is waited for; after it the op still runs, and the
/// answer says it was queued (`queued_waiting`, `queued_running`).
const QUEUED_WITHIN: Duration = Duration::from_secs(10);
/// A call connection unused this long is opened again before the next
/// call: the connector closes one idle for 60 s.
const REOPEN_AFTER: Duration = Duration::from_secs(50);
/// The reconnect backoff's first wait and its ceiling.
const BACKOFF_FIRST: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// The ceiling for a connector that is up but lacks `events`: it gains
/// the feature only by an upgrade, which restarts it (and § 5.7's checks
/// see that anyway).
const BACKOFF_WITHOUT_EVENTS_MAX: Duration = Duration::from_secs(300);
/// While the events connection is up and quiet, the look checks the
/// connector after this, and the events read gives up this often to see
/// whether `live` was ended.
pub(crate) const CHECK_AFTER: Duration = Duration::from_secs(30);
/// The pointer file holds one short JSON object.
const POINTER_MAX_BYTES: u64 = 4096;

/// The client's own codes (ui-contract.md § 5.8, family `connector`, and
/// § 5.7 step 3's states); errors.md § Control socket client codes.
pub(crate) mod code {
    /// The socket at the path belongs to another user; nothing was sent.
    pub const SERVER_NOT_SAME_USER: &str = "server_not_same_user";
    /// The connector runs and wrote no pointer file: from before the
    /// socket (state `needs_restart`).
    pub const CONTROL_SOCKET_MISSING: &str = "control_socket_missing";
    /// An answer over the client's read limit; the connection is closed.
    pub const RESPONSE_TOO_LARGE: &str = "response_too_large";
    /// The socket's folder or path fails the checks.
    pub const CONTROL_PATH_UNSAFE: &str = "control_path_unsafe";
    /// `control_path_unsafe`'s `problem` when the pointer file names
    /// another path than the expected one.
    pub const NOT_EXPECTED_PATH: &str = "not_expected_path";
    /// State `connect_failed`: refused, closed before `hello` answered, or
    /// `too_many_connections`.
    pub const CONNECT_FAILED: &str = "connect_failed";
    /// State `starting`: `daemon.lock` held, no pointer file yet and the
    /// command loop not yet taking commands.
    pub const STARTING: &str = "starting";
    /// No connector is set up on this computer.
    pub const NO_CONNECTOR: &str = "no_connector";
    /// The connector is set up but does not run.
    pub const CONNECTOR_NOT_RUNNING: &str = "connector_not_running";
    /// The connector does not serve the op (its `features` lack it).
    pub const UNKNOWN_COMMAND: &str = "unknown_command";
    /// The codes the client finds itself (errors.md § Control socket
    /// client codes).
    #[cfg(all(test, unix))]
    pub const ALL: &[&str] = &[
        SERVER_NOT_SAME_USER,
        CONTROL_SOCKET_MISSING,
        RESPONSE_TOO_LARGE,
        CONNECT_FAILED,
        STARTING,
    ];
}

/// `{code, params}`.
fn coded(code: &str, params: Value) -> ControlError {
    ControlError {
        code: code.to_owned(),
        params: match params {
            Value::Object(m) => m,
            _ => Map::new(),
        },
    }
}

/// The wait before reconnect attempt `attempt` (0 for the first after a
/// failure): 1 s, doubling, at most 30 s.
#[must_use]
pub fn backoff(attempt: u32) -> Duration {
    doubling(attempt, BACKOFF_MAX)
}

/// The wait before attempt `attempt` while the connector answers but its
/// `features` lack `events`: 1 s, doubling, at most 5 minutes.
#[must_use]
pub fn backoff_without_events(attempt: u32) -> Duration {
    doubling(attempt, BACKOFF_WITHOUT_EVENTS_MAX)
}

fn doubling(attempt: u32, max: Duration) -> Duration {
    let factor = 1u32.checked_shl(attempt).unwrap_or(u32::MAX);
    BACKOFF_FIRST.saturating_mul(factor).min(max)
}

/// What the look does after [`Client::wait_look`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    /// The events connection is not up: read the task store.
    Scan,
    /// It is up and was quiet for [`CHECK_AFTER`]: check the connector
    /// ([`Client::confirm_live`]).
    Check,
}

/// Whether a check's answer shows the connector is up: it answered, or
/// refused (which it can do only while up). Anything else (not sent, lost,
/// timed out) does not.
#[must_use]
pub(crate) fn answered<T>(r: &Result<T, CallError>) -> bool {
    matches!(r, Ok(_) | Err(CallError::Refused(_)))
}

/// Why the socket can't be used now (ui-contract.md § 5.7 step 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unreached {
    /// No connector is set up (or the lookup failed: its code).
    NotFound(Option<ControlError>),
    /// Set up, not running.
    NotRunning,
    /// `unreachable`: the pointer file's code, a failed check, or
    /// `api_version_unsupported`.
    Unreachable(ControlError),
    /// `needs_restart`: running, its command loop fresh, no pointer file.
    NeedsRestart,
    /// `starting`.
    Starting,
    /// `connect_failed`.
    ConnectFailed,
    /// Reached, but the connector does not serve the op.
    NotServed(String),
}

impl Unreached {
    /// The code the window gets.
    pub(crate) fn error(&self) -> ControlError {
        match self {
            Self::NotFound(None) => coded(code::NO_CONNECTOR, json!({})),
            Self::NotFound(Some(lookup)) => {
                coded(code::CONNECTOR_NOT_RUNNING, json!({"lookup": lookup.code}))
            }
            Self::NotRunning => coded(code::CONNECTOR_NOT_RUNNING, json!({})),
            Self::Unreachable(e) => e.clone(),
            Self::NeedsRestart => coded(code::CONTROL_SOCKET_MISSING, json!({})),
            Self::Starting => coded(code::STARTING, json!({})),
            Self::ConnectFailed => coded(code::CONNECT_FAILED, json!({})),
            Self::NotServed(op) => coded(code::UNKNOWN_COMMAND, json!({"op": op})),
        }
    }
}

/// `control_path_unsafe {path, problem}`.
fn unsafe_path(path: &Path, problem: &str) -> Unreached {
    Unreached::Unreachable(coded(
        code::CONTROL_PATH_UNSAFE,
        json!({"path": path.to_string_lossy(), "problem": problem}),
    ))
}

/// What the pointer file says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Pointer {
    /// No file.
    Missing,
    /// `{"path", "boot"}`: where the connector says it listens.
    Path(PathBuf),
    /// `{"code", "params"}`: why it runs without a socket.
    Code(ControlError),
    /// Something else (not readable, a link, not the expected shape).
    Garbled,
}

/// Read the pointer file (not following a link, at most 4 KiB).
pub(crate) fn read_pointer(data_dir: &Path) -> Pointer {
    use std::io::Read as _;
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        open.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // FILE_FLAG_OPEN_REPARSE_POINT: a link is opened itself, never
        // followed (and refused below).
        open.custom_flags(0x0020_0000);
    }
    let file = open.open(socket::pointer_path(data_dir));
    let mut text = Vec::new();
    match file {
        // A link (Windows: opened as itself) is not the pointer file.
        Ok(f) if f.metadata().is_ok_and(|m| m.file_type().is_symlink()) => {
            return Pointer::Garbled;
        }
        Ok(f) => {
            if f.take(POINTER_MAX_BYTES + 1)
                .read_to_end(&mut text)
                .is_err()
                || text.len() as u64 > POINTER_MAX_BYTES
            {
                return Pointer::Garbled;
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Pointer::Missing,
        Err(_) => return Pointer::Garbled,
    }
    let Ok(Value::Object(v)) = serde_json::from_slice::<Value>(&text) else {
        return Pointer::Garbled;
    };
    if let Some(p) = v.get("path").and_then(Value::as_str) {
        return Pointer::Path(PathBuf::from(p));
    }
    // Only the codes the connector writes there.
    match v.get("code").and_then(Value::as_str) {
        Some(c @ ("control_path_unsafe" | "control_path_unavailable")) => Pointer::Code(coded(
            c,
            v.get("params").cloned().unwrap_or_else(|| json!({})),
        )),
        _ => Pointer::Garbled,
    }
}

/// Where to connect, from the expected path and the pointer file (a hint):
/// its code is why there is no socket; no file means a connector from
/// before the socket when its command loop is fresh (`alive`), else one
/// still starting; a `path` is used only when it is the expected one.
pub(crate) fn target(
    expected: Result<PathBuf, ControlError>,
    pointer: Pointer,
    alive: impl FnOnce() -> bool,
) -> Result<PathBuf, Unreached> {
    match pointer {
        Pointer::Code(e) => Err(Unreached::Unreachable(e)),
        Pointer::Missing if alive() => Err(Unreached::NeedsRestart),
        Pointer::Missing => Err(Unreached::Starting),
        Pointer::Garbled => Err(Unreached::ConnectFailed),
        Pointer::Path(named) => {
            let expected = expected.map_err(Unreached::Unreachable)?;
            if named == expected {
                Ok(expected)
            } else {
                Err(unsafe_path(&expected, code::NOT_EXPECTED_PATH))
            }
        }
    }
}

/// How the server's user is read (the OS's answer; tests stand in): its
/// uid on Unix, its token's SID on Windows.
pub(crate) type PeerCheck = dyn Fn(&Stream) -> io::Result<socket::User> + Send + Sync;

/// What `hello` said that the client uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hello {
    /// The op groups the connector serves.
    pub features: Vec<String>,
    /// This connector start's ID.
    pub boot: String,
    /// The program on disk is not the one running: restart it to finish an
    /// update (ui-contract.md § 5.7 step 3, a notice over `running`).
    pub restart_needed: bool,
}

/// Why a call did not give a result.
#[derive(Debug)]
pub(crate) enum CallError {
    /// Nothing was sent: the socket could not be used.
    NotSent(Unreached),
    /// The connector refused it.
    Refused(ControlError),
    /// Sent, and the connection ended or the time ran out before any
    /// progress line: whether it ran is not known.
    Lost,
    /// Queued (a `progress` line said so), and not finished in time: it
    /// runs when it can.
    Queued { command: i64, running: bool },
    /// An answer over [`socket::RESPONSE_MAX_BYTES`].
    TooLarge,
}

impl CallError {
    /// The code the window gets.
    pub(crate) fn error(&self) -> ControlError {
        match self {
            Self::NotSent(u) => u.error(),
            Self::Refused(e) => e.clone(),
            Self::Lost => coded(code::CONNECT_FAILED, json!({})),
            Self::Queued { command, running } => coded(
                if *running {
                    "queued_running"
                } else {
                    "queued_waiting"
                },
                json!({"command": command}),
            ),
            Self::TooLarge => coded(
                code::RESPONSE_TOO_LARGE,
                json!({"limit_bytes": socket::RESPONSE_MAX_BYTES}),
            ),
        }
    }
}

/// A refusal line as `{code, params}`: its `code`, else the `reason` it
/// mirrors, as every reader of B's codes takes them; `error` (English, for
/// the CLI) is never passed on (ui-contract.md § 5.2).
fn refusal(v: &Map<String, Value>) -> ControlError {
    let code = batonly_client::model::reason::from_b_fields(
        v.get("code").and_then(Value::as_str),
        v.get("reason").and_then(Value::as_str),
    )
    .unwrap_or("refused");
    coded(code, v.get("params").cloned().unwrap_or_else(|| json!({})))
}

/// One connection, after `hello`.
#[derive(Debug)]
pub(crate) struct Conn {
    stream: Stream,
    next: u64,
    hello: Hello,
    used: Instant,
}

impl Conn {
    fn serves(&self, feature: &str) -> bool {
        self.hello.features.iter().any(|f| f == feature)
    }

    /// Send `op` and read until its answer, keeping `progress` and passing
    /// over event lines and other requests' lines.
    async fn call(
        &mut self,
        op: &str,
        params: Map<String, Value>,
        within: Duration,
    ) -> Result<Map<String, Value>, CallError> {
        self.next += 1;
        self.used = Instant::now();
        let id = format!("r{}", self.next);
        let line = json!({"id": id, "op": op, "params": params});
        if self.stream.send(&line).await.is_err() {
            return Err(CallError::NotSent(Unreached::ConnectFailed));
        }
        let deadline = Instant::now() + within;
        let mut progress: Option<(i64, bool)> = None;
        let lost = |progress: Option<(i64, bool)>| match progress {
            Some((command, running)) => CallError::Queued { command, running },
            None => CallError::Lost,
        };
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let v = match self.stream.recv(Some(left)).await {
                Ok(v) => v,
                Err(socket::RecvError::TooLarge) => return Err(CallError::TooLarge),
                Err(_) => return Err(lost(progress)),
            };
            self.used = Instant::now();
            if v.contains_key("event") {
                continue;
            }
            match v.get("id").and_then(Value::as_str) {
                Some(other) if other != id => continue,
                // A refusal of the whole connection carries no `id`.
                None if v.get("ok") != Some(&Value::Bool(false)) => continue,
                _ => {}
            }
            if let Some(p) = v.get("progress") {
                if let Some(n) = p.get("command").and_then(Value::as_i64) {
                    let running = p.get("state").and_then(Value::as_str) == Some("running");
                    progress = Some((n, running || progress.is_some_and(|(_, r)| r)));
                }
                continue;
            }
            if v.get("ok") == Some(&Value::Bool(true)) {
                return Ok(match v.get("result") {
                    Some(Value::Object(m)) => m.clone(),
                    _ => Map::new(),
                });
            }
            return Err(CallError::Refused(refusal(&v)));
        }
    }
}

/// The client's same-user decision on the server: `server_not_same_user`
/// when the OS names another user, `connect_failed` when it could not say
/// (nothing is sent either way). On Windows a server process this user
/// may not open (another user's, or this user's running elevated while
/// the app does not) is the second.
pub(crate) fn server_verdict(
    user: socket::User,
    server: &io::Result<socket::User>,
) -> Result<(), Unreached> {
    match server {
        Ok(s) if *s == user => Ok(()),
        Ok(_) => Err(Unreached::Unreachable(coded(
            code::SERVER_NOT_SAME_USER,
            json!({}),
        ))),
        Err(_) => Err(Unreached::ConnectFailed),
    }
}

/// Connect to `socket` (on Windows the pipe's name) with every check
/// before a byte is sent: its folder (Unix: owned by `user`), then the
/// server's user (`peer`), then `hello`.
pub(crate) async fn connect(
    socket: &Path,
    user: socket::User,
    peer: &PeerCheck,
) -> Result<Conn, Unreached> {
    socket::check_endpoint(socket, &user)
        .map_err(|(folder, problem)| unsafe_path(&folder, problem))?;
    let stream = Stream::connect(socket, HELLO_WITHIN)
        .await
        .map_err(|_| Unreached::ConnectFailed)?;
    server_verdict(user, &peer(&stream))?;
    let mut conn = Conn {
        stream,
        next: 0,
        hello: Hello {
            features: Vec::new(),
            boot: String::new(),
            restart_needed: false,
        },
        used: Instant::now(),
    };
    let params = json!({
        "versions": socket::API_VERSIONS,
        "client": "desktop",
        "client_version": env!("CARGO_PKG_VERSION"),
    });
    let params = params.as_object().cloned().unwrap_or_default();
    match conn.call("hello", params, HELLO_WITHIN).await {
        Ok(r) => {
            conn.hello = Hello {
                features: r
                    .get("features")
                    .and_then(Value::as_array)
                    .map(|f| {
                        f.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
                boot: r
                    .get("boot")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                restart_needed: r.get("restart_needed").and_then(Value::as_bool) == Some(true),
            };
            Ok(conn)
        }
        Err(CallError::Refused(e)) if e.code == "api_version_unsupported" => {
            Err(Unreached::Unreachable(e))
        }
        Err(_) => Err(Unreached::ConnectFailed),
    }
}

/// What to read again (`status`, `approvals`), and which lists the window
/// is told to read again (`activity`, `peers`, `grants`: its notices).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // independent switches
pub(crate) struct Reread {
    pub status: bool,
    pub approvals: bool,
    pub activity: bool,
    pub peers: bool,
    pub grants: bool,
    pub notices: bool,
    pub reverify: bool,
}

impl Reread {
    /// Everything: after a subscription, a `resync` or a jump.
    const ALL: Self = Self {
        status: true,
        approvals: true,
        activity: true,
        peers: true,
        grants: true,
        notices: true,
        reverify: true,
    };
}

/// Lines events up with the reads (ui-contract.md § 5.4): the last `seq`
/// given, and the `seq` each read answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tracker {
    /// The last `seq` the subscription gave.
    pub given: u64,
    /// The `seq` the last `status.get` answered.
    pub status_at: u64,
    /// The `seq` the last `approvals.list` answered.
    pub approvals_at: u64,
}

impl Tracker {
    /// After `events.subscribe` answered `seq`.
    pub(crate) fn new(seq: u64) -> Self {
        Self {
            given: seq,
            status_at: seq,
            approvals_at: seq,
        }
    }

    /// What `event` asks to read again: nothing for an event at or below
    /// what the read already holds; everything on `resync` or a `seq` that
    /// does not follow the last one. The window's notices follow the event
    /// type alone (the window's own read answers its `seq`).
    pub(crate) fn on_event(&mut self, event: &Map<String, Value>) -> Reread {
        let ty = event.get("type").and_then(Value::as_str).unwrap_or("");
        if ty == "resync" {
            if let Some(last) = event
                .get("data")
                .and_then(|d| d.get("last_seq"))
                .and_then(Value::as_u64)
            {
                self.given = last;
            }
            return Reread::ALL;
        }
        let Some(seq) = event.get("seq").and_then(Value::as_u64) else {
            return Reread::default();
        };
        let follows = Some(seq) == self.given.checked_add(1);
        self.given = seq;
        if !follows {
            return Reread::ALL;
        }
        Reread {
            status: STATUS_EVENTS.contains(&ty) && seq > self.status_at,
            approvals: APPROVAL_EVENTS.contains(&ty) && seq > self.approvals_at,
            activity: ty == "task.changed",
            peers: ty == "peer.changed",
            grants: ty == "grant.changed",
            notices: ty == "notices.changed",
            reverify: ty == "reverify.changed",
        }
    }
}

/// Where the reads go: the window and the approvals.
pub(crate) trait Sink: Send + Sync {
    /// A fresh `status.get` result (with its `seq`).
    fn status(&self, status: &Value);
    /// A fresh `approvals.list`, read from the connector on `dir`.
    fn approvals(&self, dir: &Path, items: Vec<PendingApproval>);
    /// Tell the window to read a list again (`event`: one of the notices,
    /// [`CONNECTOR_ACTIVITY_EVENT`] and the rest), as of event `seq`.
    fn notice(&self, event: &'static str, seq: u64);
    /// C61: the paused cause ([`Client::paused`]) changed: the connector's
    /// state is looked at again (the window's line and the tray).
    fn paused_changed(&self) {}
}

/// The `runtimes[].cause` codes the window has words for; any other
/// refusal is [`CAUSE_CONFIG_CHANGED`].
const CAUSES: &[&str] = &[
    "runtime_setting_on",
    "runtime_release_unreviewed",
    "runtime_entry_changed",
    CAUSE_CONFIG_CHANGED,
];

/// A refusal with no cause the window knows (an older connector names none).
const CAUSE_CONFIG_CHANGED: &str = "runtime_config_changed";

/// C61: whether `status` (a `status.get` answer) says sharing is paused,
/// by its owner or by a runtime whose readiness is `unavailable` with
/// `code` `runtime_refused`. A code only, never the runtime's text.
pub(crate) fn paused_cause(status: &Value) -> Option<String> {
    // A runtime refusal keeps its own remedy. A separate owner pause
    // survives a restart and can only be cleared by sharing.resume.
    let Some(refused) = status
        .get("runtimes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|r| r.get("code").and_then(Value::as_str) == Some("runtime_refused"))
    else {
        return status
            .pointer("/sharing/paused_since")
            .and_then(Value::as_str)
            .map(|_| "owner_paused".to_owned());
    };
    let cause = refused.get("cause").and_then(Value::as_str).unwrap_or("");
    Some(
        CAUSES
            .iter()
            .find(|c| **c == cause)
            .copied()
            .unwrap_or(CAUSE_CONFIG_CHANGED)
            .to_owned(),
    )
}

/// How one subscription went.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Followed {
    /// No subscription: why.
    NotUp(Unreached),
    /// A connector without the `events` feature: approvals stay on the
    /// file queue and the look.
    NoEvents,
    /// Subscribed, read, followed, and then the connection ended.
    Ended,
}

/// Reads an environment variable (the per-user folder of the socket's
/// fallback path).
pub(crate) type Env = dyn Fn(&str) -> Option<OsString> + Send + Sync;

/// Finds the connector's data folder and whether it runs.
pub(crate) type Locate = dyn Fn() -> Result<Option<(PathBuf, bool)>, ControlError> + Send + Sync;

/// The app's client: the call connection, and whether the events
/// connection is up (`live`, with the folder it is for).
pub struct Client {
    locate: Box<Locate>,
    /// This process's user; `None` when it could not be read (Windows),
    /// and then nothing is connected to.
    user: Option<socket::User>,
    env: Box<Env>,
    peer: Box<PeerCheck>,
    call: tauri::async_runtime::Mutex<Option<(PathBuf, Conn)>>,
    live: Mutex<Option<PathBuf>>,
    changed: Condvar,
    check_after: Duration,
    /// How long the file queue waits for a running connector's answer
    /// ([`ops`]: the safety ops' second road).
    queue_wait: Duration,
    /// C61: the cause code of the runtime refusal the last `status.get`
    /// read while the events connection was up ([`paused_cause`]); `None`
    /// once it went down.
    paused: Mutex<Option<String>>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("live", &self.live_dir())
            .finish_non_exhaustive()
    }
}

impl Client {
    /// The client for the connector `locate` finds, as this process's user
    /// and with its environment.
    pub(crate) fn new(locate: Box<Locate>) -> Self {
        Self {
            locate,
            user: socket::current_user().ok(),
            env: Box::new(|k| std::env::var_os(k)),
            peer: Box::new(Stream::server_user),
            call: tauri::async_runtime::Mutex::new(None),
            live: Mutex::new(None),
            changed: Condvar::new(),
            check_after: CHECK_AFTER,
            queue_wait: QUEUED_WITHIN,
            paused: Mutex::new(None),
        }
    }

    /// The same with a shorter [`CHECK_AFTER`] (tests).
    #[cfg(all(test, unix))]
    pub(crate) fn checking_after(mut self, d: Duration) -> Self {
        self.check_after = d;
        self
    }

    /// The same with a shorter file queue wait (tests).
    #[cfg(all(test, unix))]
    pub(crate) fn queue_waiting(mut self, d: Duration) -> Self {
        self.queue_wait = d;
        self
    }

    /// The connector's folder and whether it runs (`daemon.lock` held), as
    /// § 5.7 step 1 finds them.
    pub(crate) fn locate_dir(&self) -> Result<(PathBuf, bool), Unreached> {
        match (self.locate)() {
            Ok(Some(found)) => Ok(found),
            Ok(None) => Err(Unreached::NotFound(None)),
            Err(e) => Err(Unreached::NotFound(Some(e))),
        }
    }

    /// The folder and the socket to connect to, with § 5.7's checks.
    fn reach(&self) -> Result<(PathBuf, PathBuf), Unreached> {
        let (dir, running) = self.locate_dir()?;
        if !running {
            return Err(Unreached::NotRunning);
        }
        let user = self.user.ok_or(Unreached::ConnectFailed)?;
        let expected = socket::expected_endpoint(&dir, &user, &*self.env)
            .map_err(|c| coded(c.code, Value::Object(c.params)));
        let socket = target(expected, read_pointer(&dir), || {
            batonly_connector::daemon::commands_alive(&dir)
        })?;
        Ok((dir, socket))
    }

    async fn open(&self) -> Result<(PathBuf, Conn), Unreached> {
        let (dir, path) = self.reach()?;
        let user = self.user.ok_or(Unreached::ConnectFailed)?;
        let conn = connect(&path, user, &*self.peer).await?;
        Ok((dir, conn))
    }

    /// Call `op` on the call connection (opened, or opened again, as
    /// needed); with the connector's folder. `feature`: the one `hello`
    /// must list, else nothing is sent. `retry`: on a connection that was
    /// open already and turned out closed, try once more on a new one (a
    /// read; never a queued op, which may have been queued).
    pub(crate) async fn call(
        &self,
        op: &str,
        params: Map<String, Value>,
        feature: Option<&str>,
        within: Duration,
        retry: bool,
    ) -> Result<(Map<String, Value>, PathBuf), CallError> {
        let mut slot = self.call.lock().await;
        if slot
            .as_ref()
            .is_some_and(|(_, c)| c.used.elapsed() >= REOPEN_AFTER)
        {
            *slot = None;
        }
        let mut reused = slot.is_some();
        loop {
            let (dir, conn) = match slot.as_mut() {
                Some(open) => open,
                None => slot.insert(self.open().await.map_err(CallError::NotSent)?),
            };
            if let Some(f) = feature
                && !conn.serves(f)
            {
                return Err(CallError::NotSent(Unreached::NotServed(op.to_owned())));
            }
            let dir = dir.clone();
            match conn.call(op, params.clone(), within).await {
                Ok(v) => return Ok((v, dir)),
                Err(CallError::Refused(e)) => return Err(CallError::Refused(e)),
                Err(e) => {
                    *slot = None;
                    let again = reused
                        && match e {
                            CallError::NotSent(_) => true,
                            CallError::Lost => retry,
                            _ => false,
                        };
                    if !again {
                        return Err(e);
                    }
                    reused = false;
                }
            }
        }
    }

    /// § 5.7 step 3 for the window's state (#387 G3, `connector_state`):
    /// a fresh connection with every check and `hello`, then closed. Its
    /// `restart_needed`, or why the socket can't be used.
    pub(crate) async fn probe(&self) -> Result<bool, Unreached> {
        let (_, conn) = self.open().await?;
        Ok(conn.hello.restart_needed)
    }

    /// The running connector's start ID (`hello`'s `boot`), over a fresh
    /// connection with every check: a new one means it started again.
    pub(crate) async fn boot(&self) -> Result<String, Unreached> {
        let (_, conn) = self.open().await?;
        Ok(conn.hello.boot)
    }

    /// Wait until the events connection's `live` differs from `live`, for
    /// at most `max` (#387 G3: the window's state is looked at again when
    /// the socket comes up or goes down). Whether it changed.
    pub(crate) fn wait_live_changed(&self, live: bool, max: Duration) -> bool {
        let g = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        let (g, _) = self
            .changed
            .wait_timeout_while(g, max, |l| l.is_some() == live)
            .unwrap_or_else(PoisonError::into_inner);
        g.is_some() != live
    }

    /// `status.get`.
    pub(crate) async fn status(&self) -> Result<Value, ControlError> {
        let v = self
            .call("status.get", Map::new(), Some("status"), READ_WITHIN, true)
            .await
            .map(|(v, _)| Value::Object(v))
            .map_err(|e| e.error())?;
        // The sharing part's device ID, kept at once (C53).
        crate::own_sharer::observe(&v);
        Ok(v)
    }

    /// `friends.check` (C16 part 4, "Check again"): the connector reads
    /// OpenRouter's lists again; `{route_set}`. Never sent twice: a second
    /// is refused while one runs.
    pub(crate) async fn friends_check(&self) -> Result<Value, ControlError> {
        use batonly_connector::daemon::friends_check::OP_FRIENDS_CHECK;
        self.call(
            OP_FRIENDS_CHECK,
            Map::new(),
            Some("friends"),
            CHECK_WITHIN,
            false,
        )
        .await
        .map(|(v, _)| Value::Object(v))
        .map_err(|e| e.error())
    }

    /// `approvals.list`: the folder, the `seq` it was read at, the items.
    pub(crate) async fn approvals(
        &self,
    ) -> Result<(PathBuf, u64, Vec<PendingApproval>), CallError> {
        let (v, dir) = self
            .call("approvals.list", Map::new(), None, READ_WITHIN, true)
            .await?;
        let seq = v.get("seq").and_then(Value::as_u64).unwrap_or(0);
        let items = v
            .get("items")
            .cloned()
            .map(serde_json::from_value::<Vec<PendingApproval>>)
            .transpose()
            .map_err(|_| CallError::Lost)?
            .unwrap_or_default();
        Ok((dir, seq, items))
    }

    /// Send B's decision, `body` as `approvals::decision` built it (the op
    /// and its params, `confirmed` among them for an approval). The task's
    /// new state.
    pub(crate) async fn decide(&self, body: Value) -> Result<String, CallError> {
        let Value::Object(mut params) = body else {
            return Err(CallError::NotSent(Unreached::ConnectFailed));
        };
        let Some(Value::String(op)) = params.remove("op") else {
            return Err(CallError::NotSent(Unreached::ConnectFailed));
        };
        let (v, _) = self
            .call(&op, params, Some("queue"), QUEUED_WITHIN, false)
            .await?;
        Ok(v.get("task")
            .and_then(|t| t.get("state"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned())
    }

    /// The connector's folder while the events connection is up.
    pub(crate) fn live_dir(&self) -> Option<PathBuf> {
        self.live
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// C61: the cause sharing is paused for, as the last `status.get`
    /// read while the events connection was up said it ([`paused_cause`]).
    pub(crate) fn paused(&self) -> Option<String> {
        self.paused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Keep `cause`; whether it changed.
    fn set_paused(&self, cause: Option<String>) -> bool {
        let mut g = self.paused.lock().unwrap_or_else(PoisonError::into_inner);
        let changed = *g != cause;
        *g = cause;
        changed
    }

    fn set_live(&self, dir: Option<PathBuf>) {
        if dir.is_none() {
            self.set_paused(None);
        }
        *self.live.lock().unwrap_or_else(PoisonError::into_inner) = dir;
        self.changed.notify_all();
    }

    /// The approvals look's wait: up to `every` while the socket is not
    /// live (sooner when it comes up), then, while it is, until it goes
    /// down again ([`Look::Scan`]) or for at most [`CHECK_AFTER`]
    /// ([`Look::Check`]). Every return is after a timed wait or a change
    /// of `live`, so the look cannot spin.
    pub(crate) fn wait_look(&self, every: Duration) -> Look {
        let g = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        let (g, _) = self
            .changed
            .wait_timeout_while(g, every, |l| l.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        if g.is_none() {
            return Look::Scan;
        }
        let (g, _) = self
            .changed
            .wait_timeout_while(g, self.check_after, |l| l.is_some())
            .unwrap_or_else(PoisonError::into_inner);
        if g.is_some() { Look::Check } else { Look::Scan }
    }

    /// After a quiet [`CHECK_AFTER`]: one `status.get` on the call
    /// connection. Whether the connector [`answered`]; when it did not,
    /// `live` ends, so the look scans and decisions use the file queue
    /// until the events connection is made again ([`Self::follow`] drops
    /// the old one within [`CHECK_AFTER`]).
    pub(crate) async fn confirm_live(&self) -> bool {
        let r = self
            .call("status.get", Map::new(), Some("status"), READ_WITHIN, true)
            .await;
        let up = answered(&r);
        if !up {
            self.set_live(None);
        }
        up
    }

    /// Read `what` again and hand it to `sink`, keeping the reads' `seq`.
    async fn reread(
        &self,
        sink: &dyn Sink,
        t: &mut Tracker,
        what: Reread,
    ) -> Result<(), CallError> {
        // The window's notices first: they read nothing here.
        for (on, event) in [
            (what.activity, CONNECTOR_ACTIVITY_EVENT),
            (what.peers, CONNECTOR_PEERS_EVENT),
            (what.grants, CONNECTOR_GRANTS_EVENT),
            (what.notices, CONNECTOR_NOTICES_EVENT),
            (what.reverify, CONNECTOR_REVERIFY_EVENT),
        ] {
            if on {
                sink.notice(event, t.given);
            }
        }
        if what.status {
            match self
                .call("status.get", Map::new(), Some("status"), READ_WITHIN, true)
                .await
            {
                Ok((v, _)) => {
                    t.status_at = v.get("seq").and_then(Value::as_u64).unwrap_or(t.status_at);
                    let v = Value::Object(v);
                    // The sharing part's device ID, kept at once (C53).
                    crate::own_sharer::observe(&v);
                    let changed = self.set_paused(paused_cause(&v));
                    sink.status(&v);
                    if changed {
                        sink.paused_changed();
                    }
                }
                // A connector without `status`: nothing to read.
                Err(CallError::NotSent(Unreached::NotServed(_))) => {}
                Err(e) => return Err(e),
            }
        }
        if what.approvals {
            let (dir, seq, items) = self.approvals().await?;
            t.approvals_at = seq;
            sink.approvals(&dir, items);
        }
        Ok(())
    }

    /// One subscription's life: connect, subscribe (from `since`, the last
    /// `boot` and `seq` given), read status and approvals again, then
    /// follow the events until the connection ends. `live` holds while it
    /// follows.
    pub(crate) async fn follow(
        &self,
        sink: &dyn Sink,
        since: &mut Option<(String, u64)>,
    ) -> Followed {
        let (dir, mut conn) = match self.open().await {
            Ok(c) => c,
            Err(u) => return Followed::NotUp(u),
        };
        if !conn.serves("events") {
            return Followed::NoEvents;
        }
        let mut params = Map::new();
        if let Some((boot, seq)) = since.as_ref() {
            params.insert("since".to_owned(), json!(seq));
            params.insert("boot".to_owned(), json!(boot));
        }
        let Ok(answer) = conn.call("events.subscribe", params, READ_WITHIN).await else {
            return Followed::NotUp(Unreached::ConnectFailed);
        };
        let boot = answer
            .get("boot")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let mut t = Tracker::new(answer.get("seq").and_then(Value::as_u64).unwrap_or(0));
        *since = Some((boot.clone(), t.given));
        // Subscribed first, then read: an event above a read's `seq` is
        // applied, one at or below it is already in what was read.
        if self.reread(sink, &mut t, Reread::ALL).await.is_err() {
            return Followed::NotUp(Unreached::ConnectFailed);
        }
        self.set_live(Some(dir));
        // So the log reads healthy, not only when the connection ends.
        batonly_core::elog!("batonly: connector socket: running");
        loop {
            let line = match conn.stream.recv(Some(self.check_after)).await {
                Ok(line) => line,
                // Quiet is not an end; `live` ended by the look's check is.
                Err(socket::RecvError::TimedOut) if self.live_dir().is_some() => continue,
                Err(_) => break,
            };
            let Some(Value::Object(event)) = line.get("event") else {
                continue;
            };
            let todo = t.on_event(event);
            *since = Some((boot.clone(), t.given));
            if todo != Reread::default() && self.reread(sink, &mut t, todo).await.is_err() {
                break;
            }
        }
        self.set_live(None);
        Followed::Ended
    }
}

/// Follow the connector's events for as long as the app runs, connecting
/// again after the backoff whenever there is no subscription.
pub(crate) fn spawn_follow(client: Arc<Client>, sink: Arc<dyn Sink>) {
    let _ = std::thread::Builder::new()
        .name("batonly-control".into())
        .spawn(move || {
            let mut since = None;
            let mut attempt = 0u32;
            let mut logged: Option<String> = None;
            loop {
                let r = tauri::async_runtime::block_on(client.follow(sink.as_ref(), &mut since));
                // Codes only, once per change: never a path.
                let now = match &r {
                    Followed::NotUp(u) => u.error().code,
                    Followed::NoEvents => "no_events".to_owned(),
                    Followed::Ended => "ended".to_owned(),
                };
                // "ended" follows a "running" line each time; a failure code is said once per change.
                if r == Followed::Ended || logged.as_deref() != Some(now.as_str()) {
                    batonly_core::elog!("batonly: connector socket: {now}");
                    logged = Some(now);
                }
                if r == Followed::Ended {
                    attempt = 0;
                }
                std::thread::sleep(if r == Followed::NoEvents {
                    backoff_without_events(attempt)
                } else {
                    backoff(attempt)
                });
                attempt = attempt.saturating_add(1);
            }
        });
}

/// The app's sink: `connector-status-updated` and the notices to the
/// window, approvals through the approvals' own notify-and-emit path.
pub(crate) struct AppSink {
    pub app: AppHandle,
    pub approvals: Arc<Approvals>,
}

impl Sink for AppSink {
    fn status(&self, status: &Value) {
        let _ = self
            .app
            .emit_to(crate::windows::MAIN, CONNECTOR_STATUS_EVENT, status);
    }

    fn approvals(&self, dir: &Path, items: Vec<PendingApproval>) {
        let st = crate::approvals::socket_state(dir, items);
        crate::approvals::publish(&self.app, &self.approvals, st);
    }

    fn notice(&self, event: &'static str, seq: u64) {
        let _ = self
            .app
            .emit_to(crate::windows::MAIN, event, json!({"seq": seq}));
    }

    fn paused_changed(&self) {
        use tauri::Manager as _;
        let app = self.app.clone();
        let client = self.approvals.control().cloned();
        tauri::async_runtime::spawn(async move {
            if let Some(shown) = app.try_state::<Arc<crate::connector_service::Shown>>() {
                crate::connector_service::republish(&app, &shown, client.as_ref()).await;
            }
        });
    }
}

pub(crate) mod ops;

#[cfg(all(test, unix))]
mod tests;
#[cfg(test)]
mod tests_any;
#[cfg(all(test, windows))]
mod tests_windows;
