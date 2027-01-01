//! A's side over the real relay: send tasks to a paired B and follow them
//! (#15 network side, used by `batonly task`).
//!
//! Everything durable is in A's local [`Store`]: tasks, outgoing `seq`, the
//! outbox of sealed envelopes and, in its `meta` table, the envelope
//! layer's receiver state (seen set), the grant and Agent Cards from each
//! B, and which JSON-RPC request answers which task. Receiving commits the
//! receiver state, the documents and the task's new view in one
//! transaction before the relay ack (envelope.md § Receiving, step 11).
//!
//! The device identity and pinned peers come from the data directory
//! ([`batonly_relay_client::device_dir`]), as pairing left them.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use batonly_core::a2a::{
    A2A_VERSION, A2aEvent, A2aRequest, A2aResponse, JsonRpcRequest, Message, Part, Role,
    StreamResponse, TASK_EXTENSION, Task, TaskSidecar,
};
use batonly_core::blob::BlobRef;
use batonly_core::crypto::DeviceIdentity;
use batonly_core::envelope::{
    self, ErrorCode, OpenContext, Payload, ReceiverState, SealParams, default_ttl, new_envelope_id,
};
use batonly_core::grant::{Caps, Grant, GrantMessage, GrantStatus, SkillPolicy};
use batonly_core::mode3::{TUNNEL_CLOSE, TUNNEL_REQUEST};
use batonly_core::pairing::PeerRecord;
use batonly_core::types::{DeviceId, Mode, Timestamp, Uuid7};
use batonly_relay_client::client::{self, Client, ClientError, Event};
use batonly_relay_client::device_dir::{self, DataDir, LockGuard};
use batonly_relay_client::frames::ErrorCode as RelayCode;
use serde_json::{Map, Value, json};

use crate::model::{
    Artifact, DeliveryState, DisplayStatus, Speaker, TaskState, TaskView, TimelineEntry,
};
use crate::store::{EventEffect, Outgoing, SeqOutcome, Store, StoreError};

mod actions;
mod enc_key;
mod erase;
mod foreign;
mod invite_join;
pub use invite_join::{
    InviteJoinState, InviteJoinView, refusal as invite_refusal, this_computer_kind,
};
mod keypass;
mod mode2;
mod mode3;
mod outbox;
pub use outbox::CLOCK_OFF_TEXT;
mod own_caps;
mod own_device;
mod own_rotation;
pub use own_rotation::{
    OldKeyNotice, OwnRotationPeer, OwnRotationPeerStatus, OwnRotationStep, OwnRotationView,
    PROBE_EVERY_MS, PROBE_FOR_MS, StopWaiting, old_key_notices, old_key_notices_all, old_key_why,
    still_trusts_old_key_text, stop_waiting_text,
};
mod peers;
mod pin_hold;
pub(crate) use pin_hold::pin_trouble;
mod refetch;
mod remove_owner;
mod resubmit;
pub use remove_owner::Removal;
mod reverify;
mod starter;
pub use starter::{
    AutoPay, NOTE_DAILY_LIMIT, NOTE_NOT_SENT, STARTER_UNAVAILABLE, STARTER_USED_UP,
    auto_pay_setting,
};
mod tunnel;
pub(crate) use actions::ActionWorld;
pub use actions::apply_actions;
pub use erase::{
    BUSY as ERASE_BUSY, ERASED, EraseOptions, NOT_CONFIRMED as ERASE_NOT_CONFIRMED,
    PARTLY_ERASED as ERASE_PARTLY_ERASED, PREVIEW_CHANGED as ERASE_PREVIEW_CHANGED,
    RELAY_REFUSED as ERASE_RELAY_REFUSED, RELAY_UNKNOWN as ERASE_RELAY_UNKNOWN,
    RELAY_UNREACHABLE as ERASE_RELAY_UNREACHABLE, RelayEraseError, RelayErasePreview,
    RelayEraseResult, RelayFailure, relay_host,
};
pub use keypass::{
    KEY_CALL_LIMIT, KEY_DISABLE_LIMIT, KEY_PASS_BUDGET, KEY_PASS_LIMIT, KEY_RETRY_AFTER,
};
pub use mode2::{
    CredentialReport, LedgerEntry, MAX_RENEWALS, MAX_UNUSED_MISSING, NO_KEY_LEFT,
    NO_KEY_PARENT_GONE, RENEWAL_SETTLE_AFTER_DISABLE_MS, RENEWAL_SETTLE_MAX_MS,
    RENEWAL_SETTLE_STABLE_MS, SUPERSEDED_OVERLAP_MS, UNSENT_AGE_MS, WAITING_REVERIFY,
    WALL_CLOCK_KEY_GRACE_S, ledger_writes,
};
/// The code of a send with no skill when the agent's plain-chat policy is
/// `never` and A can pick no skill (#444; A-local, not a wire code).
pub const PLAIN_CHAT_NOT_ALLOWED: &str = crate::model::reason::PLAIN_CHAT_NOT_ALLOWED;
pub use mode3::{GRANT_MODES_NOTE, ONE_DEVICE_NOTE, ask_for_grant};
pub use own_caps::{
    CEILING_UNREADABLE, CeilingProblem, CeilingReport, DEFAULT_KEY_LIFETIME_CEILING_S,
    DEFAULT_KEY_SPEND_CEILING_USD, GrantChange, GrantNotice, GrantNoticeView, KeyCeiling,
    KeyLimitsSet, KeyLimitsView, MAX_KEY_LIFETIME_CEILING_S, MAX_KEY_SPEND_CEILING_USD,
    MAX_NOTICE_CHANGES, MAX_SEEN_GONE, MIN_KEY_LIFETIME_CEILING_S, MIN_KEY_SPEND_CEILING_USD,
    SPEND_CAP_MISSING, SPEND_OVER_CEILING, a_pays, a_pays_mode, grant_notice_views, grant_notices,
    key_ceiling, mode_allowed, over_ceiling_message, over_ceiling_params, own_wall_clock_s,
};
pub use own_device::{
    BY_NOT_SAVED, BY_UNPAIRED, BY_USER, CHANGE_CLEARED, CHANGE_SET, CLEARED_BY_KEY_ROTATION,
    CLEARED_BY_NO_MATCH, CONFIRMATION_STALE, GoneOwnDeviceEvent, OwnDeviceEvent,
    OwnDeviceHistoryEntry, OwnDeviceStanding, PAIR_UNREADABLE, PEER_OLD_CODE, StampTime,
    own_device_events, own_device_history,
};
#[cfg(test)]
pub(crate) use peers::tests as peer_tests;
pub use peers::{
    PendingRotation, UnconfirmedUnpairing, UnpairOutcome, UnpairedNotice, key_change_not_them,
    peer_views, pending_rotations, unconfirmed_unpairings, unpaired_notices,
};
pub use resubmit::Resubmitted;
pub use reverify::ReverifyRefused;

const RECEIVER_KEY: &str = "requester/receiver";
const IMPORTED: &str = "requester/imported/";
const GRANT: &str = "requester/grant/";
const CARD: &str = "requester/card/";
/// The last `isolation` A saw on an agent's card, per B device and agent
/// (not per grant: a re-issued grant has a new ID):
/// `<prefix><device ID>/<agent ID>` = `per_requester` | `shared`.
const ISOLATION: &str = "requester/isolation/";
/// Notices about B's agents until A dismisses them:
/// `<prefix><device ID>/<agent ID>/<code>` = `{"at": RFC 3339}`, or
/// `null` once withdrawn.
const AGENT_NOTICE: &str = "requester/agent_notice/";
const RPC: &str = "requester/rpc/";
const ENV: &str = "requester/env/";
const GET_TASK: &str = "requester/get_task/";
/// Blob IDs A uploaded for a task: `<prefix><local id>`.
const UPLOAD: &str = "requester/upload/";
/// Result files: `<prefix><local id>/<artifact id>/<part index>`, a
/// [`crate::blobs::ResultFile`].
const RESULT_BLOB: &str = "requester/result_blob/";
/// task-lifecycle.md § Reconciliation on A's side: at most one `GetTask`
/// per task per 10 minutes.
const GET_TASK_EVERY_MS: u64 = 10 * 60 * 1000;
/// When the request rows ([`RPC`]) were last gone through for ones whose
/// answer never came ([`Requester::expire_requests`]).
const RPC_SWEPT: &str = "requester/rpc_swept";
/// The request rows are gone through at most this often.
const RPC_SWEEP_EVERY_MS: u64 = 60 * 60 * 1000;

/// How long the row of an unanswered request is kept: as long as its
/// answer can still arrive, and a day more. envelope.md § TTL: the request
/// waits for B up to its own TTL (72 hours for a `SendMessage`, 24 for any
/// other request) and the answer waits for A up to 7 days, so 11 days for
/// a `SendMessage` and 9 for a `GetTask` or `CancelTask`. An answer is
/// taken whenever it comes within that: the `GetTask` of an ended task
/// (refetch.rs) is asked only a few times, and its answer is the only way
/// the task's results arrive.
fn request_kept_ms(send_message: bool) -> u64 {
    const DAY_S: u64 = 24 * 60 * 60;
    let request = default_ttl("a2a.request", send_message).unwrap_or(3 * DAY_S);
    let answer = default_ttl("a2a.response", false).unwrap_or(7 * DAY_S);
    (request + answer + DAY_S) * 1000
}

/// Most inline text in one message (envelope.md § Size limits).
pub const MAX_INLINE_TEXT_BYTES: usize = 32 * 1024;

/// Most credential requests A keeps from one peer for tasks it doesn't
/// hold (a request can arrive before B's answer naming its task).
const MAX_CREDENTIAL_REQUESTS: usize = 64;

/// Longest `credential_id` or `reason` of a key request A keeps (audit M2-08):
/// A's own IDs and B's reasons are far shorter.
const MAX_CREDENTIAL_FIELD_CHARS: usize = 128;

/// Largest Agent Card A keeps (a card is a few KiB); larger ones are
/// ignored.
const MAX_CARD_BYTES: usize = 64 * 1024;

/// Most Agent Cards A keeps per grant (one per agent B shares); new ones
/// past it are ignored.
const MAX_CARDS: usize = 64;
/// Most notices about one device's agents A keeps ([`Requester::prune_agent_memory`]).
const MAX_AGENT_NOTICES: usize = 64;

/// A requester failure, shown to A as is.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RequesterError {
    /// The data directory (keys, peers).
    #[error(transparent)]
    DataDir(#[from] batonly_relay_client::device_dir::DataDirError),
    /// A's local store.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The relay.
    #[error("relay: {0}")]
    Relay(#[from] ClientError),
    /// Something A asked for is not possible.
    #[error("{0}")]
    Invalid(String),
    /// Sealing.
    #[error("sealing: {0}")]
    Seal(String),
    /// Something A asked for is not possible, with a code the app words
    /// itself (ui-contract.md § 2.12.1); `message` is the CLI's text.
    #[error("{message}")]
    Coded {
        code: &'static str,
        params: Map<String, Value>,
        message: String,
    },
    /// [`Requester::sync`] ended the connection on purpose: a paired
    /// device's pin reads again, and what it sent while it couldn't comes
    /// again, in order, on the next connection (`pin_hold`). Not a
    /// failure: connect again and go on.
    #[error("a paired device's record reads again; reconnecting to take what it sent")]
    Redeliver,
}

impl RequesterError {
    /// The variant's name (a [`Self::Coded`] error's code), for a log line
    /// that names the cause without the text, which may carry a name or a
    /// path (C53, #1454).
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::DataDir(_) => "data_dir",
            Self::Store(_) => "store",
            Self::Relay(_) => "relay",
            Self::Invalid(_) => "invalid",
            Self::Seal(_) => "seal",
            Self::Coded { code, .. } => code,
            Self::Redeliver => "redeliver",
        }
    }
}

/// The `CancelTask` params for `view`: by B's task ID, or by `messageId`
/// before B answered.
fn cancel_params(view: &TaskView) -> Value {
    match &view.task_id {
        Some(id) => json!({"id": id}),
        None => {
            json!({"id": view.local_id, "metadata": {TASK_EXTENSION: {"by_message_id": true}}})
        }
    }
}

type Result<T> = std::result::Result<T, RequesterError>;

/// Which cancel mark reads fail, in a test.
#[cfg(feature = "mock-openrouter")]
enum MarkReadFailure {
    Off,
    All,
    Task(String),
}

#[cfg(feature = "mock-openrouter")]
thread_local! {
    static FAIL_MARK_READS: std::cell::RefCell<MarkReadFailure> =
        const { std::cell::RefCell::new(MarkReadFailure::Off) };
}

/// Make the cancel mark reads of this thread fail (`true`) or work again.
/// For tests only (feature `mock-openrouter`); a test runs its requester on
/// its own thread.
#[cfg(feature = "mock-openrouter")]
#[doc(hidden)]
pub fn set_mark_read_failure(on: bool) {
    FAIL_MARK_READS.with(|c| {
        *c.borrow_mut() = if on {
            MarkReadFailure::All
        } else {
            MarkReadFailure::Off
        };
    });
}

/// Make the cancel mark reads for the task `local_id` fail, on this thread.
#[cfg(feature = "mock-openrouter")]
#[doc(hidden)]
pub fn set_mark_read_failure_for(local_id: &str) {
    FAIL_MARK_READS.with(|c| *c.borrow_mut() = MarkReadFailure::Task(local_id.to_owned()));
}

#[cfg(feature = "mock-openrouter")]
fn inject_mark_read_failure(local_id: &str) -> bool {
    FAIL_MARK_READS.with(|c| match &*c.borrow() {
        MarkReadFailure::Off => false,
        MarkReadFailure::All => true,
        MarkReadFailure::Task(id) => id == local_id,
    })
}

fn invalid(s: impl Into<String>) -> RequesterError {
    RequesterError::Invalid(s.into())
}

/// How long after a canceled or interrupted turn B couldn't stop a
/// follow-up in its conversation is refused (`follow_up_context`).
pub const MAY_CONTINUE_FOR_MS: u64 = 10 * 60 * 1000;
/// How long after an interrupted task a follow-up in its conversation
/// waits for B's own resubmission of it to show up.
pub const AUTO_RESUBMIT_WAIT_MS: u64 = 2 * 60 * 1000;

/// Milliseconds since the RFC 3339 time `at`, if it parses.
fn ms_since(at: &str) -> Option<u64> {
    let t = u64::try_from(at.parse::<Timestamp>().ok()?.unix_millis()).ok()?;
    Some(now_ms().saturating_sub(t))
}

/// A `meta` key prefix on a queued send's extra rows: the rest of the key is
/// a row that must hold the value given, in the commit that queues the send
/// ([`crate::store::Outgoing::require`]).
pub(crate) const REQUIRE: &str = "?require/";
/// Store key prefix: the card a pass carried (`SendTask::card`), by local
/// task ID, so a resubmission sends it again (C53).
pub(crate) const CARD_PASS: &str = "requester/card_pass/";

/// A new task for B.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SendTask {
    /// The text.
    pub text: String,
    /// The agent; default: the grant's only agent.
    pub agent_id: Option<String>,
    /// The skill; default: the agent's only `auto` skill, if it has exactly
    /// one; with no `auto` skill, and a grant that refuses a task naming no
    /// skill, its only `ask` skill (B approves the task); else none (the
    /// grant's policy for a task with no skill applies).
    pub skill_id: Option<String>,
    /// The mode; default: the agent's default mode, except that Mode 2
    /// (A pays) is used only when named: with a Mode 2 default, Mode 1 if
    /// the grant allows it.
    pub mode: Option<u8>,
    /// Caps A asks for; a field left out takes the grant's, except the
    /// spend cap of a Mode 2 send, which must be A's own.
    pub caps: Caps,
    /// Files already uploaded for B ([`crate::blobs::upload`]).
    pub files: Vec<crate::blobs::SentFile>,
    /// The local task this sends again (a link on A only; never sent).
    pub resubmit_of: Option<String>,
    /// The local task this follows up (#174, task-lifecycle.md: "a
    /// follow-up after a terminal state is a new task in the same
    /// context"): it goes to the same peer and agent, in that task's
    /// `contextId`, once that task has ended.
    pub follow_up_of: Option<String>,
    /// For a follow-up: send it even though B said its agent may still be
    /// running a turn in that conversation (a canceled or interrupted
    /// task's), where the follow-up would land on it.
    pub even_if_running: bool,
    /// The `since_ms` of the device's grant notice as A was shown it, or
    /// the time taken just before the notices were fetched (ms; never the
    /// time they were drawn): once the task is queued, the notice of its
    /// device is dismissed if it hasn't changed since. `None`: the send
    /// dismisses nothing.
    pub notices_shown_ms: Option<u64>,
    /// Mode 3 only: what A chose within its approval of the agent's
    /// sandbox, and A's confirmation to start on battery.
    pub mode3: Option<crate::mode3::view::Mode3Send>,
    /// A's own note that this Mode 2 task pays for a free one B could not
    /// give ("Send again, you pay", or the automatic resend): set only by
    /// A's own paid-send paths ([`Requester::send_again_you_pay`]), never
    /// from anything B sent.
    pub paid_instead: Option<crate::model::PaidInstead>,
    /// The claim (its full row value) this paid send owns: the queue commit
    /// requires the claim row to still hold it, so a send whose claim was
    /// taken over by another run queues nothing.
    pub paid_claim: Option<String>,
    /// Phase 2D (C53): the card this pass carries, as the friend's page
    /// sends it ([card.md § Passing a card](../../../docs/protocol/card.md#passing-a-card)):
    /// `gaps` with `card_revision` for a first pass (the notes, if any, are
    /// `text`, which may then be empty), or `change_of` for "Ask for a
    /// change" (`text` is the change asked for; it goes in the conversation
    /// of `follow_up_of`, naming Version 1 in `referenceTaskIds`).
    pub card: Option<batonly_core::a2a::CardPass>,
}

/// What one delivered envelope did.
#[derive(Debug, Clone, PartialEq)]
pub enum Received {
    /// Committed. `task` is the task view it changed, if any.
    Accepted {
        /// The payload type.
        kind: String,
        /// The changed task.
        task: Option<Box<TaskView>>,
        /// The task it resubmits, if the same commit changed that too
        /// (`resubmitted` set to match its attempts, #139).
        predecessor: Option<Box<TaskView>>,
    },
    /// Dropped (a replay or a failed receiving check). Ack it.
    Dropped(ErrorCode),
    /// Held: from a paired device whose pin can't be read now
    /// (`pin_hold`). Don't ack it; the relay delivers it again on the next
    /// connection.
    Held,
}

/// One envelope for [`Requester::queue`].
struct Out<'a> {
    to: &'a DeviceId,
    kind: &'a str,
    body: Map<String, Value>,
    reply_to: Option<&'a str>,
    local_id: Option<&'a str>,
    send_message: bool,
    /// Stored in the same transaction.
    task: Option<&'a TaskView>,
    meta: Vec<(String, String)>,
    /// The envelope ID, when the caller needs it before queuing.
    id: Option<Uuid7>,
}

impl<'a> Out<'a> {
    fn new(to: &'a DeviceId, kind: &'a str, body: Map<String, Value>) -> Self {
        Self {
            to,
            kind,
            body,
            reply_to: None,
            local_id: None,
            send_message: false,
            task: None,
            meta: Vec::new(),
            id: None,
        }
    }
}

/// What key housekeeping a [`Requester::sync_with`] runs after each
/// delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncKeys {
    /// None: the caller does it itself.
    Off,
    /// Only the disables of finished keys (no mints, spend reads, deletes
    /// or sweeps): for a sync whose caller may drop it midway (one under a
    /// time limit), where a mint must not be cut off.
    Disables,
    /// All of it ([`Requester::service_credentials`]).
    Full,
}

/// How often [`keep_alive`] checks the relay connection: well inside the
/// relay's 90 s idle limit (relay.md § Connection: every 30 s).
pub const KEEP_ALIVE_EVERY: Duration = Duration::from_secs(25);

/// Run `work` (key housekeeping, say) while keeping `client`'s relay
/// connection from going idle: a request every `every`, so the relay
/// doesn't close it and a half-open one is noticed. `work` runs to its end
/// whatever happens to the connection, and goes on while a check waits.
/// Returns its output, and the connection's first failure if there was
/// one (the connection must then be dropped).
pub async fn keep_alive<F: std::future::Future>(
    client: &mut Client,
    every: Duration,
    work: F,
) -> (F::Output, Option<ClientError>) {
    const CHECK_TIMEOUT: Duration = Duration::from_secs(10);
    let note =
        |lost: &mut Option<ClientError>, r: std::result::Result<client::Result<_>, _>| match r {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => *lost = Some(e),
            Err(_) => *lost = Some(ClientError::Timeout(CHECK_TIMEOUT)),
        };
    tokio::pin!(work);
    let mut lost: Option<ClientError> = None;
    loop {
        tokio::select! {
            r = &mut work => return (r, lost),
            () = tokio::time::sleep(every), if lost.is_none() => {}
        }
        // The check, while the work goes on; a check under way is finished
        // (not dropped midway) when the work ends first.
        let check = tokio::time::timeout(CHECK_TIMEOUT, client.peers_list());
        tokio::pin!(check);
        tokio::select! {
            r = &mut work => {
                let c = (&mut check).await;
                note(&mut lost, c);
                return (r, lost);
            }
            c = &mut check => note(&mut lost, c),
        }
    }
}

/// A's side, over one data directory.
pub struct Requester {
    dir: DataDir,
    identity: DeviceIdentity,
    /// Shared with the key guard ([`foreign::ForeignKeyGuard`]).
    store: std::sync::Arc<Store>,
    receiver: ReceiverState,
    /// Ended tasks a received envelope changed after its commit (a
    /// `grant.revoke`'s `kept_until`), until [`Self::take_backfilled`].
    backfilled: Vec<TaskView>,
    peers: HashMap<DeviceId, PeerRecord>,
    client_opts: client::Options,
    /// Mints A's Mode 2 keys ([`Self::set_credential_provider`]).
    credentials: Option<std::sync::Arc<dyn crate::credentials::CredentialProvider>>,
    /// The same provider, as the guard it is wrapped in: which keys it
    /// holds (another management key's, not seen by this one).
    guard: Option<std::sync::Arc<foreign::ForeignKeyGuard>>,
    /// The provider changed (or was first set): the keys not stamped as
    /// its own are to be verified against it.
    verify_keys: bool,
    /// After a key couldn't be asked about: the wait before the rest are
    /// tried again (doubling), and when it ends.
    verify_wait_ms: u64,
    verify_after_ms: u64,
    /// Tasks (local ID) whose request for more budget is held because
    /// their spend can't be read, and since when (ms).
    held_requests: HashMap<String, u64>,
    /// The final provider figure each task's view is decided for (local
    /// ID to figure): shown, or never to be shown (a mode A's keys don't
    /// pay for). Such a view is not read again while its figure stays the
    /// same ([`Self::note_provider_figures`]).
    provider_figures: HashMap<String, String>,
    /// [`mode2::SPEND_HOLD_WARN_MS`], shorter in tests.
    spend_hold_warn_ms: u64,
    /// Whether the key sweeper ran in this process.
    swept: bool,
    /// Whether this computer runs on battery ([`Self::set_battery_probe`]).
    on_battery: fn() -> Option<bool>,
    /// How sandbox egress is enforced on this computer
    /// ([`Self::set_egress_profile`]).
    egress_profile: batonly_sandbox::msb::EgressProfile,
    /// [`mode2::USAGE_SETTLE_MS`], shorter in tests.
    usage_settle_ms: u64,
    /// [`mode2::USAGE_SETTLE_MIN_MS`], shorter in tests.
    usage_settle_min_ms: u64,
    /// [`mode2::USAGE_SETTLE_MAX_MS`], shorter in tests.
    usage_settle_max_ms: u64,
    /// How long a renewal waits for its task's earlier spend to settle
    /// ([`mode2::RENEWAL_SETTLE_MAX_MS`] and the others), shorter in tests.
    renewal_settle: mode2::RenewalSettle,
    /// [`mode2::SUPERSEDED_OVERLAP_MS`], shorter in tests.
    superseded_overlap_ms: u64,
    /// When an idle sync last looked at settling keys.
    settle_polled_ms: u64,
    /// Whether [`Self::sync`] does key housekeeping itself (the CLI); the
    /// desktop app does it on its own schedule instead.
    keys_in_sync: bool,
    /// [`KEY_PASS_BUDGET`], [`KEY_CALL_LIMIT`], [`KEY_DISABLE_LIMIT`] and
    /// [`KEY_RETRY_AFTER`], shorter in tests.
    key_limits: mode2::KeyLimits,
    /// Until when key housekeeping is skipped: a pass found the provider
    /// unreachable.
    keys_down_until: std::sync::Mutex<Option<tokio::time::Instant>>,
    /// Keys whose disable got no answer, by ledger ID: when to try again,
    /// and the wait before that ([`mode2`], #253).
    disable_backoff: std::sync::Mutex<HashMap<String, mode2::Backoff>>,
    /// A `credential.request` or `credential.release` arrived since
    /// [`Self::take_keys_wanted`] last looked: key housekeeping is due.
    keys_wanted: std::sync::atomic::AtomicBool,
    /// When [`Self::maintain_keys`] last ran (ms).
    keys_maintained_ms: u64,
    /// Re-verification sessions with paired devices (`reverify`).
    /// Boxed: it would make every future holding a `Requester` larger.
    reverify: Box<reverify::ReverifyState>,
    /// What the outbox remembers between passes ([`Self::clock_off`],
    /// refusals already logged). Boxed, as `reverify` is.
    outbox: Box<outbox::OutboxState>,
    /// Deliveries held on the current connection (`pin_hold`).
    /// Boxed, like the state above: a future holding a `Requester` stays
    /// as small as it was.
    pin_holds: Box<pin_hold::ConnHolds>,
    /// What this process remembers of its own key rotation's probes
    /// (`own_rotation`). Boxed, like the state above.
    own_rotation_mem: Box<own_rotation::RotationMem>,
    /// Only one `Requester` per data directory at a time.
    _lock: LockGuard,
}

impl std::fmt::Debug for Requester {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Requester")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

#[cfg(not(test))]
fn now() -> Timestamp {
    Timestamp::now()
}

/// The clock, which a test can move ahead on its own thread
/// ([`tests::advance_clock`]) to reach a deadline.
#[cfg(test)]
fn now() -> Timestamp {
    Timestamp::from_unix_millis(
        Timestamp::now().unix_millis() + tests::CLOCK_AHEAD_MS.with(std::cell::Cell::get),
    )
}

/// Commit `o` to the stored receiver state (`None`: none yet) and prune it,
/// returning the new state and its JSON; `None` for a replay, a full
/// sender or an unreadable state. Pruning drops seen IDs past their
/// freshness window, like the connector but on each envelope, so the state
/// stays small and a long-lived pairing never reaches its per-sender limit
/// (#37). The horizon only moves forward, so a pruned envelope stays
/// refused as expired.
fn commit_to_receiver_state(
    stored: Option<&str>,
    o: &envelope::Opened,
    now: Timestamp,
) -> Option<(String, ReceiverState)> {
    let mut st: ReceiverState = match stored {
        Some(s) => serde_json::from_str(s).ok()?,
        None => ReceiverState::default(),
    };
    if let Err(e) = st.commit(o, now) {
        if e != batonly_core::envelope::CommitError::Replay {
            batonly_core::elog!("batonly: dropped an envelope from {}: {e}", o.header.from);
        }
        return None;
    }
    st.prune(now);
    let text = serde_json::to_string(&st).ok()?;
    Some((text, st))
}

fn now_ms() -> u64 {
    u64::try_from(now().unix_millis()).unwrap_or(0)
}

fn new_uuid() -> Result<String> {
    new_envelope_id(now())
        .map(|u| u.as_str().to_owned())
        .map_err(|e| RequesterError::Seal(e.to_string()))
}

/// When the `UUIDv7` `id` was made (its first 48 bits: milliseconds since
/// the epoch), if it has the form of one.
fn uuid7_ms(id: &str) -> Option<u64> {
    let b = id.as_bytes();
    if b.len() != 36 || !id.is_ascii() || b[8] != b'-' || b[13] != b'-' || b[14] != b'7' {
        return None;
    }
    let hex = [&id[..8], &id[9..13]].concat();
    u64::from_str_radix(&hex, 16).ok()
}

fn identity_error(e: &batonly_core::crypto::CryptoError) -> RequesterError {
    RequesterError::DataDir(batonly_relay_client::device_dir::DataDirError(format!(
        "device identity: {e}"
    )))
}

/// Load (or create) this device's identity, rotating its encryption key
/// if due, as [`batonly_relay_client::device_dir::DataDir::identity`]
/// does, but keeping the retired keys A's side holds for peers that have
/// not used the new key yet. For A's other programs that load the
/// identity without a [`Requester`] (pairing). A rotation made here is
/// announced by the requester's next look ([`Requester::maintain_keys`]).
///
/// # Errors
///
/// Key store failures or a corrupt identity.
pub fn load_identity(
    data_dir: &Path,
    now: Timestamp,
) -> Result<(DeviceIdentity, batonly_core::crypto::Maintenance)> {
    load_identity_keeping(data_dir, now, batonly_core::crypto::KeepPolicy::default())
}

/// [`load_identity`], also keeping the retired keys `also` names: on B's
/// data directory, those B's connector keeps for a paired device whose
/// pinned key can't be used (`batonly_connector::daemon::key_hold`), so a
/// `batonly pair` there never prunes what the connector holds.
///
/// # Errors
///
/// Key store failures or a corrupt identity.
pub fn load_identity_keeping(
    data_dir: &Path,
    now: Timestamp,
    also: batonly_core::crypto::KeepPolicy,
) -> Result<(DeviceIdentity, batonly_core::crypto::Maintenance)> {
    let dir = DataDir::new(data_dir);
    let path = store_path(data_dir);
    // Which retired keys are held is in A's store; when that can't be
    // read, every retired key is kept (up to 45 days) rather than a held
    // one deleted.
    let keep = if path.exists() {
        match Store::open(&path)
            .map_err(RequesterError::from)
            .and_then(|s| enc_key::held_kids(&s))
        {
            Ok(k) => k,
            Err(e) => {
                batonly_core::elog!(
                    "batonly: reading the encryption keys to keep: {e}; keeping every retired key"
                );
                batonly_core::crypto::KeepPolicy::All
            }
        }
    } else {
        batonly_core::crypto::KeepPolicy::default()
    };
    DeviceIdentity::load_or_create_keeping(&dir.key_store()?, now, keep.union(also))
        .map_err(|e| identity_error(&e))
}

/// What [`Requester::flush`] pushes envelopes through: the relay client,
/// or a test's stand-in.
trait Pusher {
    async fn push_env(&mut self, env: &Value) -> std::result::Result<(), ClientError>;

    /// The relay this connection is to (a rotation's rows go only through
    /// a connection to the rotation's relay, #655).
    fn url(&self) -> &str;

    /// The relay's clock now, ms, as its `hello` gave it and the time
    /// since (for saying how far off this device's clock is). A stand-in
    /// has this device's.
    fn relay_now_ms(&self) -> i64 {
        i64::try_from(now_ms()).unwrap_or(i64::MAX)
    }
}

impl Pusher for Client {
    async fn push_env(&mut self, env: &Value) -> std::result::Result<(), ClientError> {
        self.push(env, None).await.map(drop)
    }

    fn url(&self) -> &str {
        Client::url(self)
    }

    fn relay_now_ms(&self) -> i64 {
        Client::relay_now_ms(self)
    }
}

/// `<data dir>/requester.sqlite`.
#[must_use]
pub fn store_path(data_dir: &Path) -> PathBuf {
    data_dir.join("requester.sqlite")
}

/// Which program holds A's side of a data directory (its requester lock),
/// so one that finds it taken can say what to quit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    /// A `batonly` command (`batonly task`, `batonly pair`, …).
    Command,
    /// The desktop app.
    DesktopApp,
    /// `batonly task host`: the app's backend without a window. It runs
    /// until it is told to stop, so "wait for it to finish" is not said.
    Host,
}

impl Holder {
    fn label(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::DesktopApp => "desktop",
            Self::Host => "host",
        }
    }
}

/// `<data dir>/requester.holder`: which program took the requester lock
/// last ([`Holder`]). Read only while the lock is held by someone else, and
/// only compared against the known labels.
fn holder_path(dir: &DataDir) -> PathBuf {
    dir.root().join("requester.holder")
}

/// The refusal when A's side of `data_dir` is already open elsewhere,
/// naming what holds it when that is known.
fn lock_taken(dir: &DataDir) -> RequesterError {
    let held_by = std::fs::read_to_string(holder_path(dir)).ok();
    invalid(match held_by.as_deref().map(str::trim) {
        Some("desktop") => {
            "the Batonly desktop app is using this data directory; quit the app first, then run this again"
        }
        Some("host") => {
            "`batonly task host` is using this data directory; stop it first (its `quit` command, or close its input), then run this again"
        }
        Some("command") => {
            "another `batonly` command (such as `batonly task`) is using this data directory; wait for it to finish or stop it, then run this again"
        }
        _ => {
            "another program is using this data directory: the Batonly desktop app or another `batonly` command (such as `batonly task`); quit it first, then run this again"
        }
    })
}

impl Requester {
    /// Open A's side for a `batonly` command ([`Self::open_as`]).
    ///
    /// # Errors
    ///
    /// As [`Self::open_as`].
    pub fn open(data_dir: &Path) -> Result<Self> {
        Self::open_as(data_dir, Holder::Command)
    }

    /// Open A's side: identity, peers and the local store at
    /// [`store_path`], for `holder`.
    ///
    /// # Errors
    ///
    /// The identity, the peers or the store cannot be loaded; the
    /// connector daemon or another `Requester` uses this data directory.
    pub fn open_as(data_dir: &Path, holder: Holder) -> Result<Self> {
        Self::open_as_by(
            data_dir,
            holder,
            &crate::store::sqlite_open::DEFAULT.deadline(),
        )
    }

    /// [`Self::open_as`], its store opened until `deadline` ([`Store::open_by`]).
    ///
    /// # Errors
    ///
    /// As [`Self::open_as`].
    pub fn open_as_by(
        data_dir: &Path,
        holder: Holder,
        deadline: &crate::store::sqlite_open::Deadline<'_>,
    ) -> Result<Self> {
        let dir = DataDir::new(data_dir);
        dir.ensure_root()?;
        // A's side and B's connector on one directory would be one device
        // on the relay, replacing each other's connection and acking each
        // other's payloads.
        // Lock first, then look for the connector: it does the same in the
        // other order of roles, so the two can never both start.
        let lock =
            device_dir::lock_file(&dir.requester_lock_path())?.ok_or_else(|| lock_taken(&dir))?;
        // Who holds it now, for the next one that finds it taken. Only a
        // hint: a failure to write it changes nothing else.
        let hint = holder_path(&dir);
        if device_dir::private_file(&hint).is_ok() {
            let _ = std::fs::write(&hint, holder.label());
        }
        if dir.daemon_running() {
            return Err(invalid(format!(
                "Batonly's sharing already uses {}. To pass cards from this computer too, give `batonly task` a folder of its own with --data-dir.",
                data_dir.display()
            )));
        }
        let path = store_path(data_dir);
        device_dir::private_file(&path)?;
        let store = Store::open_by(&path, deadline)?;
        // An erase that was cut short queued `pair.remove` envelopes: they
        // are dropped here, before anything can send them.
        erase::drop_interrupted(&store)?;
        // The retired keys A holds are kept (`enc_key`). A rotation here, or
        // one another process made, is announced by `reload_peers` below.
        let keep = enc_key::held_kids(&store)?;
        let identity = DeviceIdentity::load_or_create_keeping(&dir.key_store()?, now(), keep)
            .map_err(|e| identity_error(&e))?
            .0;
        let receiver = match store.meta(RECEIVER_KEY)? {
            Some(s) => serde_json::from_str(&s)
                .map_err(|e| invalid(format!("receiver state is unreadable: {e}")))?,
            None => ReceiverState::default(),
        };
        let reverify = Box::new(reverify::ReverifyState::for_dir(dir.root()));
        let mut me = Self {
            dir,
            identity,
            store: std::sync::Arc::new(store),
            receiver,
            backfilled: Vec::new(),
            peers: HashMap::new(),
            client_opts: client::Options::default(),
            credentials: None,
            guard: None,
            verify_keys: false,
            verify_wait_ms: 0,
            verify_after_ms: 0,
            held_requests: HashMap::new(),
            provider_figures: HashMap::new(),
            spend_hold_warn_ms: mode2::SPEND_HOLD_WARN_MS,
            swept: false,
            on_battery: crate::power::on_battery,
            egress_profile: batonly_sandbox::msb::EgressProfile::for_platform(),
            usage_settle_ms: mode2::USAGE_SETTLE_MS,
            usage_settle_min_ms: mode2::USAGE_SETTLE_MIN_MS,
            usage_settle_max_ms: mode2::USAGE_SETTLE_MAX_MS,
            renewal_settle: mode2::RenewalSettle::default(),
            superseded_overlap_ms: mode2::SUPERSEDED_OVERLAP_MS,
            settle_polled_ms: 0,
            keys_in_sync: true,
            key_limits: mode2::KeyLimits::default(),
            keys_down_until: std::sync::Mutex::new(None),
            disable_backoff: std::sync::Mutex::new(HashMap::new()),
            keys_wanted: std::sync::atomic::AtomicBool::new(false),
            keys_maintained_ms: 0,
            reverify,
            outbox: Box::default(),
            pin_holds: Box::default(),
            own_rotation_mem: Box::default(),
            _lock: lock,
        };
        // A promotion of this device's own key that a kill cut short is
        // finished before anything can be pushed (`own_rotation`).
        me.rotation_on_open();
        me.reload_peers()?;
        // A re-verification whose nonce went out before a restart: every
        // such pair is flagged, and one that can't be recorded counts as
        // flagged while this process runs.
        if let Err(e) = me.recover_reverify() {
            batonly_core::elog!("batonly: ending an interrupted re-verification: {e}");
        }
        // A's key ceiling over what was stored before it held: once it has
        // been applied in full. A pass that fails marks nothing, so the
        // next open tries again.
        if let Err(e) = me.apply_key_ceiling_once() {
            batonly_core::elog!(
                "batonly: applying the model key ceiling: {e}; it is tried again the next time Batonly opens"
            );
        }
        // An unpairing or rotation cut short last time.
        if let Err(e) = me.finish_retirements() {
            batonly_core::elog!("batonly: finishing an unpairing: {e}");
        }
        // A key allowed under this device's new ID for a re-check cut
        // short by the restart: taken off again (#958). After the line
        // above (#964): a re-check that matched but was cut short before
        // its key change's row went is finished there first, so its key
        // is not taken off.
        if let Err(e) = me.held_allows_reopened() {
            eprintln!("batonly: holding back a key not re-checked: {e}");
        }
        if let Err(e) = me.compact_tasks() {
            batonly_core::elog!("batonly: trimming oversized tasks: {e}");
        }
        Ok(me)
    }

    /// Re-read the peer files and import pairing's bookkeeping for new
    /// ones (their `seq` and seen rows), once per peer. Then re-read the
    /// identity and tell peers a rotated encryption key
    /// ([`Self::maintain_keys`]): pairing may have rotated it.
    ///
    /// # Errors
    ///
    /// The store fails.
    pub fn reload_peers(&mut self) -> Result<()> {
        self.load_pins()?;
        self.maintain_keys()
    }

    /// [`Self::reload_peers`] without the key housekeeping after it: the
    /// peer files read and imported, the holds swept. For this device's
    /// own key rotation, which finishes at open with the pins loaded but
    /// before any routine announcement (`own_rotation`).
    ///
    /// # Errors
    ///
    /// The store fails.
    pub(super) fn load_pins(&mut self) -> Result<()> {
        let (stored, _) = self.dir.load_peers();
        let retiring = self.retiring()?;
        // Every pinned device is a peer, verified or not: a flagged pair
        // and a rotated key waiting for its re-check still exchange
        // envelopes (what is admitted from the latter, and what A sends to
        // either, is limited: peers.rs). One being forgotten is not.
        for p in stored
            .into_iter()
            .filter(|p| !retiring.contains(&p.record.device_id))
        {
            let id = p.record.device_id.clone();
            let key = format!("{IMPORTED}{id}");
            if self.store.meta(&key)?.is_none() {
                let rows: Vec<_> = self.receiver.seen.rows().chain(p.seen.clone()).collect();
                let mut next = self.receiver.clone();
                next.seen = batonly_core::envelope::SeenSet::from_rows(
                    rows,
                    self.receiver.seen.horizon_ms(),
                    self.receiver.seen.newest_ts_ms(),
                );
                let state = serde_json::to_string(&next).map_err(|e| invalid(e.to_string()))?;
                // Outgoing seq continues after pairing's, incoming is at
                // pairing's, seen rows merged: one transaction.
                self.store.import_pairing(
                    id.as_str(),
                    p.last_seq_sent,
                    p.last_seq_received,
                    now_ms(),
                    &[(RECEIVER_KEY.into(), state), (key, "1".into())],
                )?;
                self.receiver = next;
                // Paired again after an unpairing: what that left queued
                // (its `pair.remove`, `peers.remove`, the note) must not
                // undo the new pair. (A re-check owed from before a new
                // pairing is dropped as the pin loads: `pin_hold`.)
                self.forget_unpairing(&id)?;
                // A first load after a new pairing: that pairing compared
                // the safety words, so a mark from before it goes, unless
                // deliveries were dropped while this pin couldn't be read
                // (it may be the pin from before them: `pin_hold`). A pin
                // deleted by hand and paired again isn't loaded for the
                // first time here: it keeps a stale mark until the user
                // re-verifies, by design.
                let mark = self.store.meta(&format!("{}{id}", reverify::UNRECORDED))?;
                if mark.is_some_and(|m| m != pin_hold::DROPPED) {
                    self.reverify_recorded(&id)?;
                }
            }
            self.peers.insert(id, p.record);
        }
        // Devices whose deliveries were held or dropped (`pin_hold`).
        self.sweep_pin_holds()
    }

    /// This device.
    #[must_use]
    pub fn device_id(&self) -> DeviceId {
        self.identity.device.device_id()
    }

    /// A's local store.
    #[must_use]
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// The store, shared (for readers that outlive a borrow of `self`).
    #[doc(hidden)]
    #[must_use]
    pub fn shared_store(&self) -> std::sync::Arc<Store> {
        std::sync::Arc::clone(&self.store)
    }

    /// A's device key, for the Mode 3 tunnel ends (they authenticate to the
    /// relay as this device).
    #[must_use]
    pub(crate) fn device_signing_key(&self) -> ed25519_dalek::SigningKey {
        self.identity.device.signing_key().clone()
    }

    /// A paired device by ID, ID prefix or name.
    ///
    /// # Errors
    ///
    /// No such device, or more than one.
    pub fn find_peer(&self, query: &str) -> Result<PeerRecord> {
        Ok(self.dir.find_peer(query)?.record)
    }

    /// The grant `peer` issued to this device, if any (any status).
    ///
    /// # Errors
    ///
    /// The store fails or holds an unreadable grant.
    pub fn grant(&self, peer: &DeviceId) -> Result<Option<Grant>> {
        stored_grant(&self.store, peer)
    }

    /// Dismiss the notice `code` about `peer`'s agent `agent_id`. Nothing
    /// to dismiss is no error.
    ///
    /// # Errors
    ///
    /// The store fails.
    pub fn dismiss_agent_notice(&self, peer: &DeviceId, agent_id: &str, code: &str) -> Result<()> {
        Ok(self
            .store
            .delete_meta(&format!("{AGENT_NOTICE}{peer}/{agent_id}/{code}"))?)
    }

    /// The verified Agent Cards `peer` sent for the grant A holds now.
    ///
    /// # Errors
    ///
    /// The store fails.
    pub fn cards(&self, peer: &DeviceId) -> Result<Vec<Value>> {
        let Some(g) = self.grant(peer)? else {
            return Ok(Vec::new());
        };
        Ok(self
            .store
            .meta_prefixed(&card_prefix(peer, g.grant_id.as_str()))?
            .into_iter()
            .filter_map(|(_, v)| serde_json::from_str::<Value>(&v).ok())
            .filter(Value::is_object)
            .collect())
    }

    /// The relay to use for `peer` (one relay per device in MVP).
    ///
    /// # Errors
    ///
    /// Unknown peer, or one whose new safety code A has not confirmed.
    pub fn relay_for(&self, peer: &DeviceId) -> Result<String> {
        if let Some(r) = self.peers.get(peer) {
            return Ok(r.relay.clone());
        }
        // Says why when its safety code changed.
        self.refuse_unverified(peer)?;
        Err(self.not_loaded(peer))
    }

    /// Whether `id` is a paired device this requester has loaded.
    #[must_use]
    pub fn knows(&self, id: &DeviceId) -> bool {
        self.peers.contains_key(id)
    }

    /// The paired devices this requester has loaded: device ID and pinned
    /// name (untrusted), by ID. A device whose file can't be read any more
    /// is still here until the next reload.
    #[must_use]
    pub fn loaded_peers(&self) -> Vec<(String, Option<String>)> {
        let mut v: Vec<_> = self
            .peers
            .iter()
            .map(|(id, r)| (id.as_str().to_owned(), r.name.clone()))
            .collect();
        v.sort();
        v
    }

    /// The relay of the first paired device; with none left, the relay of
    /// a relay allowlist change still to make (an unpairing's `peers.remove`
    /// and `pair.remove`).
    #[must_use]
    pub fn any_relay(&self) -> Option<String> {
        let mut v: Vec<&PeerRecord> = self.peers.values().collect();
        v.sort_by_key(|r| r.paired_at);
        v.first()
            .map(|r| r.relay.clone())
            .or_else(|| self.pending_allowlist_relay())
            .or_else(|| self.invite_relay())
    }

    /// Connect to `url` as this device, in push mode. An `auth` the relay
    /// takes, or refuses while its clock is far from this device's, also
    /// says whether this device's clock is off ([`Self::clock_off`]).
    ///
    /// # Errors
    ///
    /// Connection or auth failure.
    pub async fn connect(&self, url: &str) -> Result<Client> {
        let mut relay_time = None;
        let connected = Client::connect_with_time(
            url,
            self.identity.device.signing_key(),
            &self.client_opts,
            &mut relay_time,
        )
        .await;
        match connected {
            Ok((client, _)) => {
                self.auth_taken();
                self.new_connection();
                Ok(client)
            }
            Err(e) => {
                if e.code() == Some(RelayCode::AuthFailed)
                    && let Some(relay_ms) = relay_time
                {
                    self.auth_refused(relay_ms);
                }
                Err(e.into())
            }
        }
    }

    /// Seal a payload with the next `seq` and keep it in the outbox until
    /// the relay confirms the push, storing `out.task` and `out.meta` in the
    /// same transaction. Returns the envelope ID.
    fn queue(&self, out: Out<'_>) -> Result<String> {
        let to = out.to;
        let rec = self.peers.get(to).ok_or_else(|| self.not_loaded(to))?;
        // A pin nothing can be sealed to (stored by an earlier build).
        if rec.enc_key_invalid() {
            return Err(peers::key_unusable(rec));
        }
        let now = now();
        let id = match out.id {
            Some(id) => id,
            None => new_envelope_id(now).map_err(|e| RequesterError::Seal(e.to_string()))?,
        };
        let reply_to = out.reply_to.and_then(|r| r.parse::<Uuid7>().ok());
        let ttl = default_ttl(out.kind, out.send_message).unwrap_or(86_400);
        // Entries under `REQUIRE` are conditions of the commit, not rows.
        let (required, mut meta): (Vec<_>, Vec<_>) = out
            .meta
            .into_iter()
            .partition(|(k, _)| k.starts_with(REQUIRE));
        let required: Vec<(String, String)> = required
            .into_iter()
            .map(|(k, v)| (k[REQUIRE.len()..].to_owned(), v))
            .collect();
        if out.send_message
            && let Some(l) = out.local_id
        {
            meta.push((format!("{ENV}{id}"), l.to_owned()));
        }
        // Kept with the row, so it can be sealed again should it wait
        // longer than the relay takes it for (`outbox`).
        meta.push((
            format!("{}{id}", crate::store::OUTBOX_NOTE),
            outbox::note(out.kind, &out.body, out.reply_to, &rec.enc_key),
        ));
        let (kind, body, device) = (out.kind, out.body, &self.identity.device);
        self.store.queue_envelope(
            out.task,
            &meta,
            &Outgoing {
                envelope_id: id.as_str(),
                peer: to.as_str(),
                local_id: out.local_id,
                created_ms: now_ms(),
                require: &required,
            },
            |seq| {
                let mut p = Payload::new(seq, kind, body);
                p.reply_to = reply_to;
                envelope::seal_payload(
                    &SealParams {
                        sender: device,
                        to,
                        recipient_enc_pk: &rec.enc_pk(),
                        id: id.clone(),
                        ts: u64::try_from(now.unix_millis()).unwrap_or(0),
                        ttl,
                    },
                    &p,
                )
                .map(|e| e.to_vec())
                .map_err(|e| e.to_string())
            },
        )?;
        Ok(id.as_str().to_owned())
    }

    /// An `a2a.request` about task `local_id`; `task` (its new view) and the
    /// request bookkeeping are stored with the envelope in one transaction.
    fn a2a(
        &self,
        to: &DeviceId,
        method: &str,
        params: Value,
        sidecar: Option<TaskSidecar>,
        local_id: &str,
        task: Option<&TaskView>,
    ) -> Result<()> {
        self.a2a_with_meta(to, method, params, sidecar, local_id, task, Vec::new())
    }

    /// [`Self::a2a`], with `meta` rows written in the same transaction.
    #[allow(clippy::too_many_arguments)] // `a2a`'s, plus the rows
    fn a2a_with_meta(
        &self,
        to: &DeviceId,
        method: &str,
        params: Value,
        sidecar: Option<TaskSidecar>,
        local_id: &str,
        task: Option<&TaskView>,
        meta: Vec<(String, String)>,
    ) -> Result<()> {
        let rpc_id = new_uuid()?;
        let req = A2aRequest {
            a2a_version: A2A_VERSION.into(),
            extensions: vec![TASK_EXTENSION.into()],
            rpc: JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: json!(rpc_id),
                method: method.into(),
                params,
            },
            task: sidecar,
        };
        let Value::Object(body) = serde_json::to_value(&req).map_err(|e| invalid(e.to_string()))?
        else {
            return Err(invalid("request is not an object"));
        };
        let mut out = Out::new(to, "a2a.request", body);
        out.local_id = Some(local_id);
        out.send_message = method == "SendMessage";
        out.task = task;
        out.meta = meta;
        out.meta.push((
            format!("{RPC}{rpc_id}"),
            json!({"local_id": local_id, "method": method}).to_string(),
        ));
        self.queue(out)?;
        Ok(())
    }

    /// The card the pass `local_id` carried, if it was a card's.
    ///
    /// # Errors
    ///
    /// The store fails.
    pub(crate) fn card_of(&self, local_id: &str) -> Result<Option<batonly_core::a2a::CardPass>> {
        Ok(self
            .store
            .meta(&format!("{CARD_PASS}{local_id}"))?
            .and_then(|v| serde_json::from_str(&v).ok()))
    }

    /// Build, seal and queue a `SendMessage` for a new task under the grant
    /// `peer` issued. Returns the task as A first sees it (*Sending*); push
    /// it with [`Self::flush`].
    ///
    /// # Errors
    ///
    /// No usable grant, an agent, skill or mode the grant does not allow,
    /// text over 32 KiB, or a store failure.
    /// Mode 2 tasks need a minted key: use [`Self::send_task_minting`].
    pub fn send_task(&mut self, peer: &DeviceId, req: &SendTask) -> Result<TaskView> {
        let v = self.send_task_inner(peer, req, None)?;
        self.card_passed(peer);
        Ok(v)
    }

    /// The skill A picks for a task to `peer` that names none
    /// ([`SendTask::skill_id`]), with its policy, so a front end can say
    /// before sending that B must approve it (`ask`). `agent_id`: as in
    /// [`SendTask::agent_id`]. Only when the agent's plain-chat policy
    /// itself (`plain_chat`, else `default_skill_policy`) is `never` does A
    /// pick: its only `auto` skill, else its only `ask` skill. `None`: no
    /// grant, no single agent, or a plain-chat policy that is not `never`
    /// (the task names no skill and is sent as plain chat), or no single
    /// candidate (several `auto` skills, several `ask` skills and no `auto`
    /// one, or none).
    ///
    /// # Errors
    ///
    /// A store failure.
    pub fn default_skill_for(
        &self,
        peer: &DeviceId,
        agent_id: Option<&str>,
    ) -> Result<Option<(String, SkillPolicy)>> {
        let Some(grant) = self.grant(peer)? else {
            return Ok(None);
        };
        let agent = match agent_id {
            Some(a) => grant.agent(a),
            None => match grant.agents.as_slice() {
                [one] => Some(one),
                _ => None,
            },
        };
        let Some(a) = agent else {
            return Ok(None);
        };
        // Only a plain-chat policy of `never` picks a skill (#444): a task
        // with no skill is sent as plain chat otherwise.
        if a.plain_chat_policy() != SkillPolicy::Never {
            return Ok(None);
        }
        Ok(default_skill(&a.skills).map(|k| {
            let p = a.skill_policy(Some(&k));
            (k, p)
        }))
    }

    /// What a send with no skill takes for `agent_id` of `peer` in Modes 1
    /// and 2 (#444, #427): the strictest of the plain-chat policy and the
    /// policy of every skill the agent's card lists as loaded for chat,
    /// and the loaded skill that made it stricter, if one did. `None`: no
    /// grant, or no single agent. A front end says before sending that B
    /// approves a plain send (`ask`).
    ///
    /// # Errors
    ///
    /// A store failure.
    pub fn plain_chat_for(
        &self,
        peer: &DeviceId,
        agent_id: Option<&str>,
    ) -> Result<Option<crate::cards::PlainChatPolicy>> {
        let Some(grant) = self.grant(peer)? else {
            return Ok(None);
        };
        let agent = match agent_id {
            Some(a) => grant.agent(a),
            None => match grant.agents.as_slice() {
                [one] => Some(one),
                _ => None,
            },
        };
        let Some(agent) = agent else {
            return Ok(None);
        };
        self.plain_chat_policy(peer, agent, Mode::BHosts).map(Some)
    }

    /// [`crate::cards::plain_chat_effective`] for `agent` of `peer` with the
    /// agent's verified card on hand (without one, or in Mode 3, which
    /// loads no skill text, the plain-chat policy alone).
    fn plain_chat_policy(
        &self,
        peer: &DeviceId,
        agent: &batonly_core::grant::AgentGrant,
        mode: Mode,
    ) -> Result<crate::cards::PlainChatPolicy> {
        if !matches!(mode, Mode::BHosts | Mode::APaysTokens) {
            return Ok(crate::cards::plain_chat_effective(agent, None));
        }
        // The card for this agent that verifies against the grant, as
        // `max_total_file_bytes` finds it; none that does: no loaded skill
        // is known.
        let Some(grant) = self.grant(peer)? else {
            return Ok(crate::cards::plain_chat_effective(agent, None));
        };
        let card = self.cards(peer)?.into_iter().find(|c| {
            crate::cards::summarize(c, &grant, peer, "", now())
                .is_ok_and(|s| s.agent_id == agent.agent_id.as_str())
        });
        Ok(crate::cards::plain_chat_effective(agent, card.as_ref()))
    }

    /// The skill a send names: the one chosen (refused when its policy is
    /// `never`); for none chosen, none when plain chat is allowed (`auto`
    /// or `ask`), a skill A picks only when the plain-chat policy itself is
    /// `never` (#444), and A's own refusal `plain_chat_not_allowed` when
    /// that finds none. A loaded skill that alone makes the effective policy
    /// `never` (a card older than the grant) is not refused here, and A
    /// picks no skill for it: the task goes with no skill, as the spec says,
    /// and B refuses it with `skill_denied`, which A shows as such.
    pub(crate) fn resolve_skill(
        &self,
        peer: &DeviceId,
        agent: &batonly_core::grant::AgentGrant,
        chosen: Option<&str>,
        mode: Mode,
    ) -> Result<Option<String>> {
        if let Some(s) = chosen {
            if agent.skill_policy(Some(s)) == SkillPolicy::Never {
                return Err(invalid(format!("the grant does not allow skill {s}")));
            }
            return Ok(Some(s.to_owned()));
        }
        let plain = self.plain_chat_policy(peer, agent, mode)?;
        if plain.policy != SkillPolicy::Never || plain.limited_by.is_some() {
            return Ok(None);
        }
        pick_or_refuse_plain_chat(agent)
    }

    /// A card passed to `peer`: an invite link that let this app in is no
    /// use any more, and its secret goes (C53).
    pub(super) fn card_passed(&self, peer: &DeviceId) {
        if let Err(e) = self.invite_spent(peer) {
            batonly_core::elog!("batonly: invite: forgetting a used link: {e}");
        }
    }

    /// [`Self::send_task`], with a Mode 2 task's `messageId` and key.
    #[allow(clippy::too_many_lines)] // one linear build of the request and the view
    fn send_task_inner(
        &mut self,
        peer: &DeviceId,
        req: &SendTask,
        mode2: Option<(String, batonly_core::a2a::Credential)>,
    ) -> Result<TaskView> {
        self.refuse_unverified(peer)?;
        let grant = self.grant(peer)?.ok_or_else(|| {
            invalid(mode3::ask_for_grant(
                "this device has no grant from that peer yet",
                req.mode == Some(3),
                true,
            ))
        })?;
        if grant.status == GrantStatus::Revoked {
            return Err(invalid(mode3::ask_for_grant(
                "the grant from that peer was revoked",
                req.mode == Some(3),
                true,
            )));
        }
        if grant.is_expired_at(now()) {
            return Err(invalid(mode3::ask_for_grant(
                "the grant from that peer has expired",
                req.mode == Some(3),
                true,
            )));
        }
        let agent = match &req.agent_id {
            Some(a) => grant
                .agent(a)
                .ok_or_else(|| invalid(format!("the grant does not share agent {a}")))?,
            None => match grant.agents.as_slice() {
                [one] => one,
                many => {
                    let ids: Vec<&str> = many.iter().map(|a| a.agent_id.as_str()).collect();
                    return Err(invalid(format!(
                        "choose an agent with --agent: {}",
                        ids.join(", ")
                    )));
                }
            },
        };
        let mode = own_caps::send_mode(agent, req.mode)?;
        // Mode 3 runs only between own devices, whatever the grant says:
        // checked before anything else about the mode, and before a key.
        if mode == Mode::AHostsExecution {
            self.mode3_send_allowed(peer, agent.agent_id.as_str())?;
        }
        // A no-key send of one of B's free tasks (starter-tasks.md § 5):
        // Mode 1 on an agent that offers `starter` and no Mode 1. Its
        // allowance is checked below, after the skill, and it mints nothing.
        let free = starter::is_candidate(agent, mode);
        if !free && !agent.modes.contains(&mode) {
            return Err(invalid(mode3::mode_not_allowed(mode.number())));
        }
        // A mode A pays for: A's own spend cap, whoever calls.
        if own_caps::a_pays(mode) {
            own_caps::own_spend(
                mode,
                &req.caps,
                &agent.max_caps(&grant.caps),
                &self.key_ceiling()?,
            )?;
        }
        // Mode 3 after its own-device check (above) and A's spend cap, and
        // before a skill: A's approval and the battery question.
        let mode3_block = if mode == Mode::AHostsExecution {
            Some(self.check_mode3_send(peer, agent.agent_id.as_str(), req)?)
        } else {
            None
        };
        let given_a_key = mode2.is_some();
        let (message_id, credential) = match (mode, mode2) {
            (Mode::BHosts, _) => (new_uuid()?, None),
            // Mode 3 spends A's model key as Mode 2 does.
            (Mode::APaysTokens | Mode::AHostsExecution, Some((m, c))) => (m, Some(c)),
            (m, None) if own_caps::a_pays(m) => {
                return Err(invalid(format!(
                    "mode {} needs a per-task model key: send it with a key provider set up",
                    m.number()
                )));
            }
            (m, _) => {
                return Err(invalid(format!("mode {} is not supported", m.number())));
            }
        };
        let skill_id = self.resolve_skill(peer, agent, req.skill_id.as_deref(), mode)?;
        // After the skill and plain-chat checks (a task they refuse
        // reserves no free task), before anything is queued. A key is never
        // part of it: `credential` stays `None` below.
        let starter_plan = if free {
            if given_a_key {
                return Err(invalid("a free task is sent without a key"));
            }
            Some(self.plan_starter(peer, agent, req)?)
        } else {
            None
        };
        // A first pass of a card carries the friend's words in its gaps:
        // its notes may be empty.
        let first_pass = req.card.as_ref().is_some_and(|c| c.gaps.is_some());
        if req.text.trim().is_empty() && !first_pass {
            return Err(invalid("write the task first"));
        }
        if req.text.len() > MAX_INLINE_TEXT_BYTES {
            return Err(invalid(
                "the text is over 32 KiB; send it as a file (--file)",
            ));
        }
        if !req.files.is_empty() {
            self.check_files(peer, agent.agent_id.as_str(), &req.files)?;
        }
        let context_id = match &req.follow_up_of {
            Some(old) => {
                self.follow_up_context(peer, agent.agent_id.as_str(), old, req.even_if_running)?
            }
            None => new_uuid()?,
        };
        let sent_caps = starter_plan.as_ref().map_or(&req.caps, |p| &p.caps);
        let caps = if sent_caps.is_empty() {
            None
        } else {
            Some(sent_caps.clone())
        };
        let sidecar = TaskSidecar {
            grant_id: Some(grant.grant_id.clone()),
            grant_revision: Some(grant.revision),
            agent_id: Some(agent.agent_id.as_str().to_owned()),
            skill_id: skill_id.clone(),
            mode: Some(mode),
            caps: caps.clone(),
            credential,
            mode3: mode3_block
                .as_ref()
                .map(|p| serde_json::to_value(&p.block).map_err(|e| invalid(e.to_string())))
                .transpose()?,
            resubmit_of: None,
            card: req.card.clone(),
        };
        // "Ask for a change" names Version 1 (card.md § Asking for a change).
        let references: Vec<String> = req
            .card
            .as_ref()
            .and_then(|c| c.change_of.clone())
            .into_iter()
            .collect();
        // What the orchestrator needs of the block, kept with the request.
        let mut extra: Vec<(String, String)> = mode3_block
            .iter()
            .map(|p| p.sent_row(req, &message_id))
            .collect();
        // Recorded with the task: this one went without a key.
        extra.extend(
            starter_plan
                .iter()
                .map(|p| starter::sent_row(&message_id, p.of, p.card_rev)),
        );
        // The card, so a resubmission sends it again.
        if let Some(card) = &req.card {
            extra.push((
                format!("{CARD_PASS}{message_id}"),
                serde_json::to_string(card).map_err(|e| invalid(e.to_string()))?,
            ));
        }
        // A paid send for a free task: the task's claim says which sent
        // it, in the commit that queues it.
        if mode == Mode::APaysTokens
            && let Some(old) = req.paid_instead.as_ref().and_then(|p| p.of_task.as_deref())
        {
            let claim = req
                .paid_claim
                .as_ref()
                .ok_or_else(|| invalid("a paid send of a free task needs its claim"))?;
            extra.push(starter::paid_row(old, &message_id));
            extra.push(starter::require_claim(old, claim));
        }
        let at = crate::clock::rfc3339(now_ms());
        let peer_name = self
            .peers
            .get(peer)
            .and_then(|r| r.name.as_deref().and_then(crate::cards::clean_device_name))
            .unwrap_or_else(|| peer.as_str().to_owned());
        let view = TaskView {
            local_id: message_id.clone(),
            task_id: None,
            context_id,
            agent_key: format!("{peer}/{}", agent.agent_id),
            agent_name: agent.agent_id.as_str().to_owned(),
            peer_name,
            skill_id,
            mode: u8::try_from(mode.number()).unwrap_or(1),
            caps: caps.unwrap_or_default(),
            b_caps: None,
            wall_clock_started_at: None,
            title: title_from(&req.text),
            prompt: req.text.clone(),
            attachments: req
                .files
                .iter()
                .map(|f| crate::model::Attachment {
                    path: String::new(),
                    name: f.filename.clone(),
                    size: f.blob.size,
                    sha256: Some(f.blob.sha256.clone()),
                })
                .collect(),
            delivery: DeliveryState::Sending,
            state: None,
            reason: None,
            waiting_on: None,
            status_message: None,
            resubmittable: None,
            runtime_may_continue: None,
            may_continue_until: None,
            context_restarted: false,
            last_sign_of_life_at: None,
            turn_ended: false,
            conversation_epoch: None,
            starter: None,
            // Only for a Mode 2 task: the paid send of a free one.
            paid_instead: req
                .paid_instead
                .clone()
                .filter(|_| mode == Mode::APaysTokens),
            auto_pay_note: None,
            isolation: None,
            grant_id: None,
            waiting_until: None,
            follow_up_of: req.follow_up_of.clone(),
            resubmit_of: req.resubmit_of.clone(),
            resubmitted: false,
            artifacts: Vec::new(),
            usage: None,
            provider_figure: None,
            trimmed: crate::bounds::Trimmed::default(),
            timeline: vec![TimelineEntry {
                at: at.clone(),
                speaker: Speaker::Me,
                text: req.text.clone(),
            }],
            results_dir: None,
            created_at: at.clone(),
            updated_at: at,
            version: 0,
            status: DisplayStatus::Sending,
            status_label: String::new(),
            reason_params: serde_json::Map::new(),
            actions: crate::model::TaskActions::default(),
            actions_rev: 0,
            actions_version: 0,
            mode3: None,
        };
        let view = self.queue_send(peer, view, &references, &req.files, sidecar, extra)?;
        // A sent after seeing the notice: it has done its job. The task is
        // queued whatever happens to the notice.
        if let Some(shown) = req.notices_shown_ms
            && let Err(e) = self.dismiss_grant_notice_shown(peer, shown)
        {
            batonly_core::elog!("batonly: could not dismiss a grant notice: {e}");
        }
        Ok(view)
    }

    /// The `contextId` a follow-up of `old` (a local task ID) takes: that
    /// task's, if it went to `peer`'s `agent` and has ended. A task still
    /// running or waiting takes an answer instead.
    pub(super) fn follow_up_context(
        &self,
        peer: &DeviceId,
        agent: &str,
        old: &str,
        even_if_running: bool,
    ) -> Result<String> {
        let t = self
            .store
            .task(old)?
            .ok_or_else(|| invalid("there is no such task to follow up"))?;
        if Self::task_peer(&t).ok().as_ref() != Some(peer) || t.agent_name != agent {
            return Err(invalid(
                "a follow-up goes to the same device and agent as the task it follows",
            ));
        }
        if !t.state.is_some_and(TaskState::is_terminal) {
            return Err(invalid(if t.state == Some(TaskState::InputRequired) {
                "that task is waiting for your answer: answer it instead"
            } else {
                "that task hasn't ended yet; follow it up once it has"
            }));
        }
        // One task at a time in a conversation: B runs a context's turns in
        // one runtime session, where two at once can mix their replies.
        let tasks = self.store.tasks()?;
        if actions::conversation_busy(&tasks, &t, peer) {
            return Err(invalid(
                "another task in this conversation hasn't ended yet; follow up once it has",
            ));
        }
        // An attempt here that A could resubmit needs no check: once this
        // follow-up exists, A refuses that (the conversation went on,
        // `resubmit_check`). But B's connector resubmits an interrupted one
        // by itself when the grant says so, without looking at A's
        // follow-ups: wait a moment for that attempt to show up.
        let mut b_may_resubmit = false;
        for o in actions::in_conversation(&tasks, &t, peer) {
            b_may_resubmit = b_may_resubmit || self.b_may_resubmit(o)?.is_some();
        }
        if b_may_resubmit {
            return Err(invalid(
                "B may still send an interrupted task in this conversation again by itself; try again in a minute",
            ));
        }
        if actions::runtime_may_continue(&tasks, &t, peer) && !even_if_running {
            return Err(invalid(
                "B's agent may still be running an earlier turn in this conversation; wait a few minutes, start a new task, or send it anyway (--even-if-running)",
            ));
        }
        Ok(t.context_id)
    }

    /// Queue the `SendMessage` that starts `view` (its `local_id` is the
    /// `messageId`; its context and prompt are the message's), with
    /// `files` attached and `references` as `referenceTaskIds`. The uploads
    /// are recorded first, and the view is stored with the envelope.
    fn queue_send(
        &mut self,
        peer: &DeviceId,
        mut view: TaskView,
        references: &[String],
        files: &[crate::blobs::SentFile],
        sidecar: TaskSidecar,
        extra: Vec<(String, String)>,
    ) -> Result<TaskView> {
        // The copy of B's agent A sends this to, as A knows it now.
        if let Some(g) = &sidecar.grant_id {
            view.grant_id = Some(g.as_str().to_owned());
        }
        let terms = card_terms(&self.store, peer, &view.agent_name);
        view.isolation = terms.as_ref().map(|t| t.isolation);
        view.conversation_epoch = terms.and_then(|t| t.conversation_epoch);
        let message_id = view.local_id.clone();
        // A card's first pass with no notes has no text part (card.md: at
        // most one, the notes); everything else has its text.
        let mut parts = if view.prompt.trim().is_empty() {
            Vec::new()
        } else {
            vec![Part::text(view.prompt.clone())]
        };
        parts.extend(files.iter().map(|f| {
            f.blob
                .to_part(Some(f.filename.clone()), Some(f.media_type.clone()))
        }));
        let message = Message {
            message_id: message_id.clone(),
            context_id: Some(view.context_id.clone()),
            task_id: None,
            role: Role::User,
            parts,
            metadata: None,
            extensions: Vec::new(),
            reference_task_ids: references.to_vec(),
        };
        let params = json!({
            "message": message,
            "configuration": {"acceptedOutputModes": ["text/plain", "text/markdown"], "returnImmediately": true},
        });
        view.touch();
        // Record the uploads before queuing: a queued task must never point
        // at files a failed record made the caller delete.
        let upload_key = format!("{UPLOAD}{message_id}");
        if !files.is_empty() {
            let ids: Vec<&str> = files.iter().map(|f| f.blob.id.as_str()).collect();
            self.store.set_meta(&upload_key, &json!(ids).to_string())?;
        }
        // Marked before it is queued, so a crash in between errs on the
        // side of keeping the notice; undone if the queue fails and this
        // call set it (nothing went to the shared agent then).
        let marked = view.isolation == Some(crate::model::Isolation::Shared)
            && matches!(view.mode, 1 | 2)
            && self.note_sent_while_shared(peer, &view.agent_name)?;
        if let Err(e) = self.a2a_with_meta(
            peer,
            "SendMessage",
            params,
            Some(sidecar),
            &message_id,
            Some(&view),
            extra,
        ) {
            if !files.is_empty() {
                let _ = self.store.set_meta(&upload_key, "[]");
            }
            if marked && let Err(u) = self.set_sent_while_shared(peer, &view.agent_name, false) {
                batonly_core::elog!("batonly: undoing the mark of a task not sent: {u}");
            }
            return Err(e);
        }
        Ok(view)
    }

    /// Check `files` against the Agent Card B sent for `agent`: B must
    /// accept files, of these types and sizes.
    fn check_files(
        &self,
        peer: &DeviceId,
        agent: &str,
        files: &[crate::blobs::SentFile],
    ) -> Result<()> {
        let limits = self.file_limits(peer, agent)?;
        let Some((max, types)) = limits else {
            return Err(invalid(
                "that agent does not accept files (its Agent Card says so); paste the text instead",
            ));
        };
        for f in files {
            if f.blob.size > max {
                return Err(invalid(format!(
                    "{} is {} bytes; that agent takes files up to {max} bytes",
                    f.filename, f.blob.size
                )));
            }
            if !crate::blobs::media_type_accepted(&f.media_type, &types) {
                return Err(invalid(format!(
                    "{} is {}; that agent takes {}",
                    f.filename,
                    f.media_type,
                    types.join(", ")
                )));
            }
        }
        let total = files
            .iter()
            .try_fold(0u64, |acc, f| acc.checked_add(f.blob.size))
            .unwrap_or(u64::MAX);
        if let Some(max) = self.max_total_file_bytes(peer, agent)?
            && total > max
        {
            return Err(invalid(format!(
                "the files are {total} bytes together; that agent takes up to {max} bytes of files per message"
            )));
        }
        Ok(())
    }

    /// `limits.max_total_file_bytes` of `agent`'s verified Agent Card, if
    /// it sets one.
    fn max_total_file_bytes(&self, peer: &DeviceId, agent: &str) -> Result<Option<u64>> {
        let Some(grant) = self.grant(peer)? else {
            return Ok(None);
        };
        for card in self.cards(peer)? {
            let Ok(s) = crate::cards::summarize(&card, &grant, peer, "", now()) else {
                continue;
            };
            if s.agent_id == agent {
                return Ok(card_total_file_bytes(&card));
            }
        }
        Ok(None)
    }

    /// What files `agent` on `peer` accepts, from its verified Agent Card:
    /// the largest size and the media types (empty: any). `None` if it
    /// takes none, or no card has arrived.
    ///
    /// # Errors
    ///
    /// The store fails.
    pub fn file_limits(&self, peer: &DeviceId, agent: &str) -> Result<Option<(u64, Vec<String>)>> {
        let Some(grant) = self.grant(peer)? else {
            return Ok(None);
        };
        for card in self.cards(peer)? {
            let Ok(s) = crate::cards::summarize(&card, &grant, peer, "", now()) else {
                continue;
            };
            if s.agent_id != agent {
                continue;
            }
            if !s.accepts_files {
                return Ok(None);
            }
            let types = card_file_types(&card);
            return Ok(Some((s.max_file_bytes, types)));
        }
        Ok(None)
    }

    /// Result files B sent for task `local_id` (blob references), newest
    /// reference per file.
    ///
    /// # Errors
    ///
    /// The store fails.
    pub fn result_files(&self, local_id: &str) -> Result<Vec<crate::blobs::ResultFile>> {
        Ok(self
            .store
            .meta_prefixed(&format!("{RESULT_BLOB}{local_id}/"))?
            .into_iter()
            .filter_map(|(_, v)| serde_json::from_str(&v).ok())
            .collect())
    }

    /// Blob IDs of the files A uploaded for task `local_id`.
    ///
    /// # Errors
    ///
    /// The store fails.
    pub fn uploaded_blobs(&self, local_id: &str) -> Result<Vec<String>> {
        uploads_in(&self.store, local_id)
    }

    /// Note where `local_id`'s attachments came from (`paths`, in the
    /// order they were sent), so a resubmission can upload them again.
    /// Only on this device; never sent.
    ///
    /// # Errors
    ///
    /// The store fails.
    pub fn remember_paths(&self, local_id: &str, paths: &[String]) -> Result<Option<TaskView>> {
        let Some(mut t) = self.store.task(local_id)? else {
            return Ok(None);
        };
        if paths.len() != t.attachments.len() {
            return Ok(Some(t));
        }
        for (a, p) in t.attachments.iter_mut().zip(paths) {
            a.path = std::fs::canonicalize(p)
                .map_or_else(|_| p.clone(), |c| c.to_string_lossy().into_owned());
        }
        t.touch();
        self.store.put_task(&t)?;
        Ok(Some(t))
    }

    /// Forget the uploaded blobs of `local_id` (after deleting them).
    ///
    /// # Errors
    ///
    /// The store fails.
    pub fn forget_uploads(&self, local_id: &str) -> Result<()> {
        Ok(self.store.set_meta(&format!("{UPLOAD}{local_id}"), "[]")?)
    }

    /// Record on the stored task `local_id` that its result files `names`
    /// can no longer be downloaded ([`Artifact::unavailable`]: B's device
    /// was forgotten before they were), so the task says so after a
    /// restart too (#958). Only file artifacts not downloaded are marked;
    /// nothing is stored when none changes.
    ///
    /// # Errors
    ///
    /// The store fails.
    pub fn mark_results_unavailable(&self, local_id: &str, names: &[&str]) -> Result<()> {
        // Another writer may store a newer view meanwhile: tried again on it.
        for _ in 0..3 {
            let Some(mut t) = self.store.task(local_id)? else {
                return Ok(());
            };
            if !mark_unavailable(&mut t.artifacts, names) {
                return Ok(());
            }
            t.touch();
            if self.store.put_task(&t)? {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Undo [`Self::mark_results_unavailable`] for `names`: the files were
    /// downloaded after all (#958). Nothing is stored when none changes.
    ///
    /// # Errors
    ///
    /// The store fails.
    pub fn mark_results_available(&self, local_id: &str, names: &[&str]) -> Result<()> {
        for _ in 0..3 {
            let Some(mut t) = self.store.task(local_id)? else {
                return Ok(());
            };
            let mut changed = false;
            for name in names {
                if let Some(a) = t
                    .artifacts
                    .iter_mut()
                    .find(|a| a.name == *name && a.unavailable)
                {
                    a.unavailable = false;
                    changed = true;
                }
            }
            if !changed {
                return Ok(());
            }
            t.touch();
            if self.store.put_task(&t)? {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Queue `GetTask` for `local_id` now, whatever its state: B answers
    /// with fresh blob references for result files that expired at the
    /// relay (task-lifecycle.md § Retention).
    ///
    /// # Errors
    ///
    /// The task has no task ID yet, its device is not verified now (a key
    /// change A has not re-checked, or a flagged pair:
    /// [`Self::refuse_unverified`], #958), or a store failure.
    pub fn refresh_task(&mut self, local_id: &str) -> Result<()> {
        let view = self
            .store
            .task(local_id)?
            .ok_or_else(|| invalid("no such task"))?;
        let id = view
            .task_id
            .clone()
            .ok_or_else(|| invalid("B has not answered this task yet"))?;
        let peer = Self::task_peer(&view)?;
        // Nothing is queued to a key A has not verified, a `GetTask` either.
        self.refuse_unverified(&peer)?;
        self.a2a(&peer, "GetTask", json!({"id": id}), None, local_id, None)
    }

    fn task_peer(view: &TaskView) -> Result<DeviceId> {
        view.agent_key
            .split('/')
            .next()
            .and_then(|p| p.parse::<DeviceId>().ok())
            .ok_or_else(|| invalid("the task's peer is unknown"))
    }

    /// The task by local ID, task ID or a unique prefix of either.
    ///
    /// # Errors
    ///
    /// None or several match.
    pub fn find_task(&self, query: &str) -> Result<TaskView> {
        find_task(&self.store, query)
    }

    /// Queue `CancelTask` (by task ID, or by `messageId` before B answered).
    ///
    /// # Errors
    ///
    /// The task is already over, or a store failure.
    pub fn cancel_task(&mut self, local_id: &str) -> Result<TaskView> {
        let view = self
            .store
            .task(local_id)?
            .ok_or_else(|| invalid("no such task"))?;
        if !view.can_cancel() {
            return Err(invalid(format!(
                "this task can't be canceled now: it is {}",
                view.status_label
            )));
        }
        let peer = Self::task_peer(&view)?;
        // A task A pays for: its model keys are switched off at the next
        // key pass, as for an ended task, whatever B answers (audit M2-04).
        // The mark is written with the request. A cancel that cannot be
        // queued (`peer_key_unusable`) writes none; unpairing is the way
        // out. B may then end the task as failed (`key_revoked`) when the
        // disable beats `CancelTask`; the view is not changed for that.
        // The mark covers every attempt of the task that exists now: the
        // whole tree from the chain's root, siblings included, so an
        // attempt B starts from any of them gets no key (`first_key`). A
        // task A sends again after this starts a chain of its own.
        let mut meta = Vec::new();
        if own_caps::a_pays_mode(view.mode) {
            for id in self.attempts_of_the_task(&view)? {
                meta.push((format!("{}{id}", mode2::CANCEL_ASKED), "1".to_owned()));
            }
        }
        self.a2a_with_meta(
            &peer,
            "CancelTask",
            cancel_params(&view),
            None,
            local_id,
            None,
            meta,
        )?;
        self.keys_wanted
            .store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(view)
    }

    /// The local IDs of every attempt of `view`'s task that exists: the
    /// whole tree from the first attempt, A's and B's, siblings included.
    /// An attempt A sends again after a connector fault goes out as a new
    /// task in a new conversation, so the skeletons of every conversation
    /// are read (skeletons only: the rows are parsed without their bulk).
    /// There is no bound on the depth or the width, and a loop in the links
    /// ends the walk.
    fn attempts_of_the_task(&self, view: &TaskView) -> Result<Vec<String>> {
        use std::collections::{HashMap, HashSet};
        let skeletons = self.store.task_skeletons(None)?;
        let mut parent_of: HashMap<&str, Option<&str>> = skeletons
            .iter()
            .map(|t| (t.local_id.as_str(), t.resubmit_of.as_deref()))
            .collect();
        parent_of.insert(view.local_id.as_str(), view.resubmit_of.as_deref());
        // Up to the root.
        let mut root = view.local_id.as_str();
        let mut seen: HashSet<&str> = HashSet::from([root]);
        while let Some(parent) = parent_of.get(root).copied().flatten() {
            if !parent_of.contains_key(parent) || !seen.insert(parent) {
                break;
            }
            root = parent;
        }
        // Down from it.
        let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
        for (id, parent) in &parent_of {
            if let Some(p) = parent {
                children.entry(p).or_default().push(id);
            }
        }
        let mut found = vec![root];
        let mut done: HashSet<&str> = HashSet::from([root]);
        let mut i = 0;
        while i < found.len() {
            for c in children.get(found[i]).into_iter().flatten() {
                if done.insert(c) {
                    found.push(c);
                }
            }
            i += 1;
        }
        if done.insert(view.local_id.as_str()) {
            found.push(view.local_id.as_str());
        }
        Ok(found.into_iter().map(str::to_owned).collect())
    }

    /// Whether every key of every attempt of `local_id`'s task that may
    /// still spend is off: what a cancel makes final.
    ///
    /// # Errors
    ///
    /// The store fails, or a cancel mark cannot be read.
    pub fn task_tree_keys_disabled(&self, local_id: &str) -> Result<bool> {
        let view = self
            .store
            .task(local_id)?
            .ok_or_else(|| invalid("no such task"))?;
        for id in self.attempts_of_the_task(&view)? {
            if !self.task_keys_disabled(&id)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Queue an answer to a task in `INPUT_REQUIRED` (task-lifecycle.md §
    /// Input-required): `SendMessage` in the task's context with its
    /// `taskId` and no sidecar.
    ///
    /// # Errors
    ///
    /// The task is not waiting for A, the text is empty or too long, or a
    /// store failure.
    pub fn answer_task(&mut self, local_id: &str, text: &str) -> Result<TaskView> {
        let mut view = self
            .store
            .task(local_id)?
            .ok_or_else(|| invalid("no such task"))?;
        let Some(task_id) = view.task_id.clone().filter(|_| view.can_answer()) else {
            return Err(invalid(format!(
                "this task is not waiting for an answer: it is {}",
                view.status_label
            )));
        };
        if text.trim().is_empty() {
            return Err(invalid("write an answer first"));
        }
        if text.len() > MAX_INLINE_TEXT_BYTES {
            return Err(invalid("the answer is over 32 KiB"));
        }
        let peer = Self::task_peer(&view)?;
        let message = Message {
            message_id: new_uuid()?,
            context_id: Some(view.context_id.clone()),
            task_id: Some(task_id),
            role: Role::User,
            parts: vec![Part::text(text)],
            metadata: None,
            extensions: Vec::new(),
            reference_task_ids: Vec::new(),
        };
        view.timeline.push(TimelineEntry {
            at: crate::clock::rfc3339(now_ms()),
            speaker: Speaker::Me,
            text: text.to_owned(),
        });
        view.touch();
        self.a2a(
            &peer,
            "SendMessage",
            json!({"message": message}),
            None,
            local_id,
            Some(&view),
        )?;
        Ok(view)
    }

    /// Queue `GetTask` for every task that is not over and has a task ID,
    /// at most once per task per 10 minutes (task-lifecycle.md §
    /// Reconciliation on A's side), and for every task a shortened event
    /// asked to read again (`refetch.rs`). Returns how many.
    ///
    /// # Errors
    ///
    /// A store failure. A task that can't be asked about is logged and
    /// skipped, and asked about again 10 minutes later.
    pub fn reconcile(&mut self) -> Result<usize> {
        // Refetches a shortened event asked for that are due (or that a
        // crash left unasked), and those asked and never answered.
        let mut n = self.serve_refetches()?;
        for t in self.store.open_tasks()? {
            let Some(id) = &t.task_id else { continue };
            // An ID longer than A takes (kept by an earlier build): B is
            // not asked about it, and nothing B sends about it is taken,
            // so the task is ended here.
            if id.len() > crate::bounds::MAX_TASK_ID_BYTES {
                self.end_task_with_long_id(t)?;
                continue;
            }
            let Ok(peer) = Self::task_peer(&t) else {
                continue;
            };
            // Not paired, or nothing can be sealed to it (the device list
            // flags it): nothing to ask.
            if self
                .peers
                .get(&peer)
                .is_none_or(PeerRecord::enc_key_invalid)
            {
                continue;
            }
            // At most one GetTask per task per 10 minutes.
            let key = format!("{GET_TASK}{}", t.local_id);
            let now = now_ms();
            if self
                .store
                .meta(&key)?
                .and_then(|v| v.parse::<u64>().ok())
                .is_some_and(|last| now.saturating_sub(last) < GET_TASK_EVERY_MS)
            {
                continue;
            }
            // One task that can't be asked about doesn't stop the others.
            if let Err(e) = self.a2a_with_meta(
                &peer,
                "GetTask",
                json!({"id": id}),
                None,
                &t.local_id,
                None,
                vec![(key.clone(), now.to_string())],
            ) {
                batonly_core::elog!(
                    "batonly: asking {peer} about task {}: {e}",
                    crate::bounds::shown_id(id)
                );
                // Counts as asked: tried (and logged) again in 10 minutes,
                // not on every pass.
                self.store.set_meta(&key, &now.to_string())?;
                continue;
            }
            n += 1;
        }
        Ok(n)
    }

    /// End `t` here: B's ID for it is longer than A takes
    /// ([`crate::bounds::MAX_TASK_ID_BYTES`]; a task an earlier build
    /// stored), so no event or answer about it is taken and it could never
    /// change again. It ends `FAILED` with the A-local reason
    /// `task_id_too_long`, not resubmittable (a resubmission would name
    /// the same ID). Its Mode 2 keys are released as for any ended task:
    /// key housekeeping is due at once.
    fn end_task_with_long_id(&self, mut t: TaskView) -> Result<()> {
        let why = crate::model::reason::TASK_ID_TOO_LONG;
        t.state = Some(TaskState::Failed);
        t.set_reason(Some(why.into()), Map::new());
        t.resubmittable = Some(false);
        t.waiting_on = None;
        t.waiting_until = None;
        t.timeline.push(TimelineEntry {
            at: crate::clock::rfc3339(now_ms()),
            speaker: Speaker::System,
            text: crate::model::reason::explain(why)
                .unwrap_or("Ended.")
                .to_owned(),
        });
        t.touch();
        self.store.put_task(&t)?;
        self.keys_wanted
            .store(true, std::sync::atomic::Ordering::SeqCst);
        batonly_core::elog!(
            "batonly: ended task {}: the ID its device gave it is {} bytes (over {})",
            t.local_id,
            t.task_id.as_deref().map_or(0, str::len),
            crate::bounds::MAX_TASK_ID_BYTES
        );
        Ok(())
    }

    /// Delete the bookkeeping rows of requests B never answered
    /// (`requester/rpc/<id>`), once their answer can no longer arrive
    /// ([`request_kept_ms`]). A row goes with its answer otherwise. The
    /// rows are gone through at most once per [`RPC_SWEEP_EVERY_MS`].
    /// Returns how many went.
    ///
    /// Called once the deliveries waiting at the relay have been taken
    /// ([`Self::sync_with`], when the connection goes idle), never before
    /// them: an answer that waited in the mailbox while this device was
    /// away finds its row.
    ///
    /// # Errors
    ///
    /// A store failure.
    fn expire_requests(&self) -> Result<usize> {
        let now = now_ms();
        if self
            .store
            .meta(RPC_SWEPT)?
            .and_then(|v| v.parse::<u64>().ok())
            .is_some_and(|last| now.saturating_sub(last) < RPC_SWEEP_EVERY_MS)
        {
            return Ok(0);
        }
        let mut n = 0;
        for (key, row) in self.store.meta_prefixed(RPC)? {
            let send = serde_json::from_str::<Value>(&row)
                .is_ok_and(|v| v["method"].as_str() == Some("SendMessage"));
            let keep = request_kept_ms(send);
            // The request's ID is a UUIDv7: it says when it was made. A
            // key that isn't one was never written here.
            let due =
                uuid7_ms(&key[RPC.len()..]).is_none_or(|made| now.saturating_sub(made) >= keep);
            if due {
                self.store.delete_meta(&key)?;
                n += 1;
            }
        }
        self.store.set_meta(RPC_SWEPT, &now.to_string())?;
        Ok(n)
    }

    /// Queue `card.list` for `peer`.
    ///
    /// # Errors
    ///
    /// Unknown peer or a store failure.
    pub fn request_cards(&mut self, peer: &DeviceId) -> Result<()> {
        self.queue(Out::new(peer, "card.list", Map::new()))?;
        Ok(())
    }

    /// Make the queued relay allowlist changes, then push every queued
    /// envelope. Returns how many envelopes the relay confirmed.
    ///
    /// # Errors
    ///
    /// The connection failed (what was not confirmed stays queued).
    pub async fn flush(&mut self, client: &mut Client) -> Result<usize> {
        // Allowlist changes first: a device just confirmed may answer what
        // this pass pushes to it.
        self.apply_allowlist(client).await?;
        // A friend's invite requests (C53), each with its link's token.
        self.invite_sweep()?;
        self.push_invites(client).await?;
        // The clock is off: a short pause (`outbox`).
        if self.outbox.clock_paused() {
            return Ok(0);
        }
        self.check_clock(client);
        self.outbox.begin_pass(&client.hello().nonce);
        // Boxed: the pass is a large future, and every caller of `flush`
        // would carry it.
        Box::pin(self.push_queued(client)).await
    }

    /// The devices being forgotten, each with the one envelope that may
    /// still go to it (its `pair.remove`), if any.
    fn retiring_keeps(&self) -> Result<HashMap<String, Option<String>>> {
        Ok(self
            .store
            .meta_prefixed(peers::RETIRE)?
            .into_iter()
            .map(|(k, v)| {
                let keep = serde_json::from_str::<Value>(&v)
                    .ok()
                    .and_then(|v| v.get("keep").and_then(Value::as_str).map(str::to_owned));
                (k[peers::RETIRE.len()..].to_owned(), keep)
            })
            .collect())
    }

    /// Push every queued envelope through `relay` ([`Self::flush`], after
    /// its pre-steps: the clock pause, the clock check, the pass start).
    #[allow(clippy::too_many_lines)] // one pass over the rows, in order
    async fn push_queued<P: Pusher>(&mut self, relay: &mut P) -> Result<usize> {
        // This process holds its own key rotation's new identity but could
        // not record the promotion yet: rows the old ID sealed may still be
        // queued, so nothing goes until that is done (`own_rotation`).
        if self.rotation_blocks_pushes() {
            return Ok(0);
        }
        let mut n = 0;
        let mut held: Vec<String> = Vec::new();
        // Mode 3 tasks still queued here that may no longer be sent
        // (mode3.md § 14.2, Send row): checked once each, before anything
        // about them is pushed (or sealed again), and ended instead.
        let mut checked: HashMap<String, own_device::Mode3Push> = HashMap::new();
        // Devices being forgotten: nothing goes to them but the row's own
        // `pair.remove` (`keep`), even while forgetting them has not
        // finished (it drops the rest, `finish_retirements`).
        let retiring = self.retiring_keeps()?;
        // A cancel owed by a Mode 3 request taken back or given up just
        // before a crash: its row is gone, so nothing below comes to it.
        self.finish_owed_cancels()?;
        // What is never pushed in this pass is left out before the pass is
        // shared out and counted: rows to a device being forgotten (but
        // its `keep`), and rows of a Mode 3 task that may no longer be sent
        // (ended now, or held). They would take the share of the rows
        // after them (`this_pass`), the `pair.remove` among them, and count
        // toward the cut-off of what waits (`waiting_per_peer`).
        let mut pending = Vec::new();
        for e in self.store.outbox_pending()? {
            if let Some(keep) = retiring.get(&e.peer)
                && keep.as_deref() != Some(e.envelope_id.as_str())
            {
                continue;
            }
            if let Some(l) = &e.local_id {
                let check = if let Some(c) = checked.get(l) {
                    *c
                } else {
                    let c = self.mode3_still_sendable(l)?;
                    checked.insert(l.clone(), c);
                    c
                };
                if check == own_device::Mode3Push::Skip {
                    continue;
                }
            }
            pending.push(e);
        }
        let waiting = outbox::waiting_per_peer(&pending);
        // This device's own key rotation's rows: its rotation messages and
        // probes, which the give-up rules below never drop
        // (`own_rotation`).
        let rotation_rows = self.rotation_rows();
        for e in self.outbox.this_pass(pending) {
            if held.contains(&e.peer) || self.outbox.backing_off(&e.peer) {
                continue;
            }
            // Only the task's request (named in `ENV`), not a cancel the
            // user queued for it while it was still unsent.
            let attempt = match e.local_id.as_ref() {
                Some(l) if checked.get(l) == Some(&own_device::Mode3Push::Queued) => {
                    self.store
                        .meta(&format!("{ENV}{}", e.envelope_id))?
                        .as_deref()
                        == Some(l.as_str())
                }
                _ => false,
            };
            let Ok(mut env) = serde_json::from_slice::<Value>(&e.bytes) else {
                // Never pushable: dropped as any row given up, so what
                // waited on it is told before it goes.
                let kind = self.outbox_kind(&e.envelope_id);
                self.drop_row(&e, &kind, "it can't be read", outbox::Cause::Waited)?;
                continue;
            };
            if let Some(row) = rotation_rows.get(&e.envelope_id) {
                match self.push_rotation_row(relay, &e, env, row).await? {
                    own_rotation::RowFlow::Pushed => n += 1,
                    own_rotation::RowFlow::Held => held.push(e.peer.clone()),
                    own_rotation::RowFlow::Skip => {}
                    own_rotation::RowFlow::Break => break,
                }
                continue;
            }
            // Held back while the clock is in question (`outbox`).
            if self.outbox.clock_holds(&e.envelope_id, &env) {
                continue;
            }
            // Sealed so long ago by this device's clock that the relay
            // would refuse it for its age: sealed again, or dropped, before
            // it is pushed, so it never holds back what comes after it.
            if outbox::sealed_long_ago(&env, now_ms()) {
                match self.refresh(&e, &env)? {
                    Some(fresh) => env = fresh,
                    None => continue,
                }
            }
            // A Mode 3 request may reach the relay even when its answer is
            // lost (the connection drops, the pass is cut short): from now
            // on it is not "never sent" (`take_back_unsent`). Only a
            // queued Mode 3 task's request is marked (`attempt`). Sealing
            // again keeps the envelope ID, so the marker names whichever
            // copy reached the relay. `push_row` sets it before each push
            // and removes it only when the relay's answer proves it does
            // not hold the envelope: accepted, or refused when no earlier
            // push of it went unanswered. A row given up while it is there
            // ends its task as maybe sent (`drop_row`).
            let marker = format!("{}{}", own_device::PUSHING, e.envelope_id);
            let pushed = self
                .push_row(relay, &e, env, attempt.then_some(marker.as_str()))
                .await?;
            let answer = match pushed {
                outbox::Pushed::Answer(r) => r,
                outbox::Pushed::Skipped => continue,
                // Only its recipient waits (a growing pause); the others'
                // rows go on.
                outbox::Pushed::Held => {
                    held.push(e.peer.clone());
                    self.recipient_refused(&e.peer, None, outbox::Refusal::Envelope)?;
                    continue;
                }
            };
            match answer {
                Ok(()) => {
                    self.outbox.clock_fine();
                    self.recipient_answered(&e.peer)?;
                    self.store.outbox_done(&e.envelope_id)?;
                    self.reverify_pushed(&e.envelope_id, true);
                    n += 1;
                    if let Some(l) = &e.local_id {
                        self.set_delivery(l, DeliveryState::Queued)?;
                    }
                    if let Ok(p) = e.peer.parse::<DeviceId>()
                        && self.retired(&p)
                    {
                        self.unpairing_pushed(&p, &e.envelope_id)?;
                    }
                }
                Err(ClientError::Relay { code, message, .. }) => {
                    self.log_refusal(&e, code, &message);
                    match code {
                        // A device that is no longer paired and refuses this
                        // (an unpairing's `pair.remove`) has most likely
                        // unpaired too: not retried, but A is told it may not
                        // have arrived (#276).
                        // Not one whose pin is there but can't be read: it
                        // is still paired, and its rows wait (`pin_hold`).
                        RelayCode::NotAllowed
                            if e.peer
                                .parse::<DeviceId>()
                                .is_ok_and(|p| self.retired(&p) && !self.pin_unloaded(&p)) =>
                        {
                            // The note first: a crash between leaves the
                            // row, refused again on the next pass.
                            if let Ok(p) = e.peer.parse::<DeviceId>() {
                                self.unpairing_refused(&p, &e.envelope_id)?;
                            }
                            self.store.outbox_done(&e.envelope_id)?;
                        }
                        // A re-verification reveal the relay refuses ends that
                        // session: no words are shown. Ending it may change
                        // how the pair stands, which the Mode 3 check made
                        // at the start of the pass (`checked`) read: nothing
                        // more goes to that device in this pass.
                        RelayCode::NotAllowed | RelayCode::MailboxFull
                            if self.is_reverify_reveal(&e.envelope_id) =>
                        {
                            held.push(e.peer.clone());
                            self.store.outbox_done(&e.envelope_id)?;
                            self.reverify_pushed(&e.envelope_id, false);
                        }
                        // Only this recipient's rows wait, with a growing
                        // pause; one refusing for too long has what waits
                        // for it dropped.
                        RelayCode::NotAllowed | RelayCode::MailboxFull => {
                            held.push(e.peer.clone());
                            self.recipient_refused(
                                &e.peer,
                                waiting.get(&e.peer).copied(),
                                outbox::Refusal::Recipient,
                            )?;
                        }
                        // Sealed just now by this device's clock (or sealed
                        // again and refused again): the clock is off, and
                        // anything else sealed here would be refused alike.
                        RelayCode::ClockSkew => {
                            self.note_clock_off(relay.relay_now_ms());
                            break;
                        }
                        // The relay's or the connection's, not this envelope's.
                        RelayCode::RateLimited | RelayCode::Internal | RelayCode::Unavailable => {
                            break;
                        }
                        // Can never be accepted (expired, malformed).
                        _ => {
                            held.push(e.peer.clone());
                            self.refused_for_good(&e, code)?;
                        }
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(n)
    }

    fn set_delivery(&self, local_id: &str, d: DeliveryState) -> Result<()> {
        if let Some(mut v) = self.store.task(local_id)?
            && v.delivery == DeliveryState::Sending
        {
            v.delivery = d;
            v.touch();
            self.store.put_task(&v)?;
        }
        Ok(())
    }

    /// Receiving steps 1 to 11 for one delivered envelope. Ack it to the
    /// relay after this returns `Ok`.
    ///
    /// # Errors
    ///
    /// The store failed: nothing was committed, do not ack.
    #[allow(clippy::too_many_lines)] // one dispatch over payload types
    pub fn receive(&mut self, env: &Value) -> Result<Received> {
        let bytes = serde_json::to_vec(env).map_err(|e| invalid(e.to_string()))?;
        if let Some(from) = env
            .pointer("/h/from")
            .and_then(Value::as_str)
            .and_then(|f| f.parse::<DeviceId>().ok())
            && !self.peers.contains_key(&from)
        {
            self.reload_peers()?;
            // A device whose deliveries were held loaded again: they come
            // again on the next connection, in order, and this one with
            // them (`pin_hold`).
            if self.redeliver_held() {
                return Ok(Received::Held);
            }
        }
        let me = self.device_id();
        let now = now();
        // Owners whose answer to an invite request this app awaits (C53):
        // read only for a sender that is not paired.
        let waiting = match env
            .pointer("/h/from")
            .and_then(Value::as_str)
            .and_then(|f| f.parse::<DeviceId>().ok())
        {
            Some(from) if !self.peers.contains_key(&from) => self.invite_waiting(),
            _ => std::collections::HashSet::new(),
        };
        let opened = {
            let peers = &self.peers;
            let is_paired = |d: &DeviceId| peers.contains_key(d);
            let provisional = |d: &DeviceId| Self::invite_admits(&waiting, d);
            envelope::open(
                &bytes,
                &OpenContext {
                    me: &me,
                    keys: &self.identity.enc_keys,
                    is_paired: &is_paired,
                    provisional: &provisional,
                    state: &self.receiver,
                    now,
                },
            )
        };
        let o = match opened {
            Ok(o) => o,
            Err(r) => {
                // From a paired device whose pin can't be read now: held,
                // so a `pair.remove` or a rotation from it isn't lost.
                if r.code == ErrorCode::UnknownSender
                    && let Some(h) = &r.header
                    && self.pin_hold(&h.from)?
                {
                    return Ok(Received::Held);
                }
                if r.should_reply()
                    && let Some(h) = &r.header
                {
                    let mut b = Map::new();
                    b.insert("ref".into(), json!(h.id));
                    b.insert("code".into(), json!(r.code.as_str()));
                    b.insert("detail".into(), json!(r.detail));
                    if self.outbox.answer_allowed(h.from.as_str(), now_ms()) {
                        let _ = self.queue(Out::new(&h.from, "envelope.error", b));
                    }
                    // With the current key, so the sender can seal again
                    // (envelope.md § Receiving); at most hourly, since a
                    // refused envelope is not in the seen set and can come
                    // again and again.
                    if r.code == ErrorCode::StaleKey {
                        let _ = self.resend_enc_key(&h.from);
                    }
                }
                return Ok(Received::Dropped(r.code));
            }
        };
        // An owner's answer to this app's invite request (C53): the sender
        // is not paired yet, and nothing else of it is opened.
        if o.via_pairing {
            return self.invite_answer(&o);
        }
        // Every type is committed (and acked by the caller), also those A
        // never acts on: an unacked delivery holds a slot of the relay's
        // push window, and 32 of them stop all delivery.
        let peer = o.header.from.clone();
        let kind = o.payload.kind.clone();
        let body = Value::Object(o.payload.body.clone());
        let mut meta: Vec<(String, String)> = Vec::new();
        // (envelope type, code) to report after the commit.
        let mut report: Option<&'static str> = None;
        let mut local_id: Option<String> = None;
        let mut change: Option<Change> = None;
        // A task A never sent, which B's connector resubmitted by itself;
        // or A's own resubmission, adopted with B's task ID.
        let mut seed: Option<TaskView> = None;
        let mut adopt: Option<String> = None;
        // An unpairing or a rotation is recorded: carry it out after the commit.
        let mut retire = false;
        // A re-verification message, handled after the commit.
        let mut reverify_msg = false;
        // From a pair not verified (a rotated key not yet re-checked, a
        // flagged pair) everything is taken as usual: what it shares is
        // shown as unverified, and nothing new is sent to it
        // (`refuse_unverified`) until a re-verification matches.
        // B's shortened event asked to read the task again (refetch.rs).
        let mut refetch = false;
        // B answered a `GetTask` about this task: its refetch is over.
        let mut get_task_answered: Option<String> = None;
        // The request bookkeeping row of a response that was answered.
        let mut answered_rpc: Option<String> = None;
        // A `tunnel.request` for a task that ended: refused after the commit.
        let mut tunnel_refuse: Option<String> = None;
        match kind.as_str() {
            "a2a.response" => {
                if let Ok(r) = serde_json::from_value::<A2aResponse>(body) {
                    let rpc_id = r.rpc.id.as_str().unwrap_or_default().to_owned();
                    let rpc_key = format!("{RPC}{rpc_id}");
                    if let Some(m) = self.store.meta(&rpc_key)?
                        && let Ok(m) = serde_json::from_str::<Value>(&m)
                    {
                        // Only the device the request went to may answer it.
                        let task = m["local_id"]
                            .as_str()
                            .and_then(|l| self.store.task(l).ok().flatten());
                        let gone = task.is_none();
                        // Whether the answer holds a task A doesn't take:
                        // decided here once, before anything of it is kept
                        // (its result files below, then the task itself).
                        let not_taken = r.rpc.result.as_ref().is_some_and(|res| {
                            let held = task.as_ref().and_then(|t| t.task_id.as_deref());
                            answers_another_task(&peer, held, res)
                        });
                        local_id = task
                            .filter(|t| Self::task_peer(t).ok().as_ref() == Some(&peer))
                            .map(|t| t.local_id);
                        // Answered (or its task is gone): the row goes.
                        if local_id.is_some() || gone {
                            answered_rpc = Some(rpc_key);
                        }
                        let method = m["method"].as_str().unwrap_or_default().to_owned();
                        if method == "GetTask" {
                            get_task_answered.clone_from(&local_id);
                        }
                        if !not_taken {
                            change = Some(Change::Response {
                                method,
                                result: r.rpc.result,
                                error: r.rpc.error.map(|e| RpcFailure {
                                    code: e.code,
                                    message: e.message,
                                    reason: rpc_error_reason(e.data.as_ref()),
                                }),
                            });
                        }
                    }
                }
            }
            "a2a.event" => {
                if let Ok(ev) = serde_json::from_value::<A2aEvent>(body) {
                    let task_id = match &ev.event {
                        StreamResponse::Task(t) => Some(t.id.clone()),
                        StreamResponse::StatusUpdate(s) => Some(s.task_id.clone()),
                        StreamResponse::ArtifactUpdate(a) => Some(a.task_id.clone()),
                        StreamResponse::Message(m) => m.task_id.clone(),
                    };
                    // An ID longer than A takes: the event is about no
                    // task A holds or would start to follow.
                    let task_id = task_id.filter(|tid| task_id_taken(&peer, tid, "an event"));
                    if let Some(tid) = task_id {
                        // Task IDs are B's: only that device's events count.
                        local_id = self.task_of(&peer, &tid)?;
                        if local_id.is_none() {
                            let fields = match &ev.event {
                                StreamResponse::Task(t) => ext(t.metadata.as_ref()),
                                StreamResponse::StatusUpdate(s) => ext(s.metadata.as_ref()),
                                _ => Map::new(),
                            };
                            match self.seed_resubmission(&peer, &tid, &fields)? {
                                resubmit::Seed::Ignore => {}
                                resubmit::Seed::Adopt(l) => {
                                    local_id = Some(l);
                                    adopt = Some(tid.clone());
                                }
                                resubmit::Seed::New(v) => {
                                    local_id = Some(v.local_id.clone());
                                    seed = Some(*v);
                                }
                            }
                        }
                    }
                    if let Some(state) = refetch::refetch_state(&ev.event)
                        && let Some(l) = &local_id
                        && let Some(row) = self.plan_refetch(l, state)?
                    {
                        meta.push(row);
                        refetch = true;
                    }
                    change = Some(Change::Event(Box::new(ev.event)));
                }
            }
            "grant.issue" | "grant.revoke" => {
                let message = if kind == "grant.issue" {
                    GrantMessage::Issue
                } else {
                    GrantMessage::Revoke
                };
                let held = self.grant(&peer)?;
                match Grant::accept(&body["grant"], &peer, &me, held.as_ref(), message) {
                    Ok(new) => {
                        meta.push((format!("{GRANT}{peer}"), body["grant"].to_string()));
                        // What A now saw per agent, and a notice when it is
                        // more than before (Mode 2, higher caps).
                        if kind == "grant.issue" {
                            meta.extend(self.grant_rows(&peer, held.as_ref(), &new)?);
                        }
                    }
                    Err(e) => report = Some(e.code()),
                }
            }
            "card.update" => {
                if let Some(grant) = self.grant(&peer)? {
                    let prefix = card_prefix(&peer, grant.grant_id.as_str());
                    // Agents the grant no longer shares (only cards A
                    // holds: an ID it never had adds nothing).
                    for id in body["removed"].as_array().into_iter().flatten() {
                        if let Some(id) = id.as_str() {
                            let key = format!("{prefix}{id}");
                            if self.store.meta(&key)?.is_some_and(|v| v != "null") {
                                meta.push((key, "null".into()));
                            }
                        }
                    }
                    let name = self
                        .peers
                        .get(&peer)
                        .and_then(|r| r.name.clone())
                        .unwrap_or_default();
                    // Cards A holds for this grant: at most MAX_CARDS.
                    let mut held_keys: std::collections::HashSet<String> = self
                        .store
                        .meta_prefixed(&prefix)?
                        .into_iter()
                        .filter(|(k, v)| v != "null" && !meta.iter().any(|(m, _)| m == k))
                        .map(|(k, _)| k)
                        .collect();
                    for card in body["cards"].as_array().into_iter().flatten() {
                        let text = card.to_string();
                        if text.len() > MAX_CARD_BYTES {
                            batonly_core::elog!(
                                "batonly: ignored an Agent Card from {peer} of {} bytes (over {MAX_CARD_BYTES})",
                                text.len()
                            );
                            continue;
                        }
                        // A card that is B's (signed, bound to this
                        // grant, for an agent it shares) but offers no
                        // mode A's app can use is still the agent's
                        // latest card: it is kept like any other, so an
                        // older revision never stands in for it (what it
                        // says about Mode 3's own-device mark is read
                        // from it). B is told all the same.
                        // Isolation describes Modes 1 and 2 only
                        // (instances.md § 6.1): it is remembered only for
                        // an agent the card offers in one of them.
                        let mut chat_isolation = None;
                        let agent_id =
                            match crate::cards::summarize(card, &grant, &peer, &name, now) {
                                Ok(s) => {
                                    if s.modes.iter().any(|m| matches!(m, 1 | 2)) {
                                        chat_isolation = Some(s.isolation);
                                    }
                                    Ok(s.agent_id)
                                }
                                Err(e @ crate::cards::CardError::NoCommonMode) => {
                                    report = e.code();
                                    crate::cards::verified_agent_id(card, &grant, &peer, now)
                                }
                                Err(e) => Err(e),
                            };
                        match agent_id {
                            Ok(agent_id) => {
                                // Revisions count per grant: a new grant's
                                // cards start again at 1.
                                let key = format!("{prefix}{agent_id}");
                                let held_card = self
                                    .store
                                    .meta(&key)?
                                    .and_then(|v| serde_json::from_str::<Value>(&v).ok())
                                    .filter(Value::is_object);
                                let held = held_card.as_ref().and_then(crate::cards::card_revision);
                                let rev = crate::cards::card_revision(card);
                                if held.is_none_or(|h| rev.is_some_and(|r| r > h)) {
                                    if !held_keys.contains(&key) && held_keys.len() >= MAX_CARDS {
                                        batonly_core::elog!(
                                            "batonly: ignored an Agent Card from {peer}: already {MAX_CARDS} for its grant"
                                        );
                                        continue;
                                    }
                                    held_keys.insert(key.clone());
                                    meta.push((key, text));
                                    if let Some(isolation) = chat_isolation {
                                        let rows = self.isolation_rows(
                                            &peer,
                                            &agent_id,
                                            isolation,
                                            held_card
                                                .as_ref()
                                                .map(|c| crate::cards::instance_terms(c).isolation),
                                            &meta,
                                            now,
                                        )?;
                                        meta.extend(rows);
                                    }
                                }
                            }
                            Err(e) => {
                                if let Some(c) = e.code() {
                                    report = Some(c);
                                }
                            }
                        }
                    }
                } else if body["cards"]
                    .as_array()
                    .is_some_and(|cards| !cards.is_empty())
                {
                    // A card sealed before its grant (an earlier version
                    // sent the two in an order that could reverse): it
                    // cannot be checked against a grant yet, so ask again.
                    if let Err(e) = self.queue(Out::new(&peer, "card.list", Map::new())) {
                        batonly_core::elog!(
                            "batonly: asking {peer} for its cards after one arrived before its grant: {e}"
                        );
                    }
                }
            }
            "identity.update" => {
                if let Some(rotate) = body.get("rotate") {
                    // B's safety code changed (peers.rs).
                    match self.plan_rotation(&peer, rotate) {
                        Ok(rows) => {
                            meta.extend(rows);
                            retire = true;
                        }
                        Err(refused) => {
                            batonly_core::elog!(
                                "batonly: refused a key rotation from {peer}: {}",
                                refused.why
                            );
                            // The old key is forgotten all the same.
                            if !refused.rows.is_empty() {
                                meta.extend(refused.rows);
                                retire = true;
                            }
                        }
                    }
                } else if let Some(st) = body.get("enc_key")
                    && let Err(e) = self.update_pin_key(&peer, st)
                {
                    batonly_core::elog!(
                        "batonly: a new encryption key from {peer} is not taken: {}",
                        batonly_core::log::untrusted(&e.to_string())
                    );
                }
            }
            "pair.remove" => {
                // B unpaired this device (peers.rs), unless it was sealed
                // before this pair was made (a remove of an earlier pair).
                if self.sealed_before_pairing(&peer, o.header.ts) {
                    batonly_core::elog!(
                        "batonly: ignored a pair.remove from {peer} sealed before the current pairing"
                    );
                } else {
                    meta.extend(self.plan_unpaired_by(&peer));
                    retire = true;
                }
            }
            "envelope.error" => {
                batonly_core::elog!(
                    "batonly: {} reported {} for an envelope",
                    peer,
                    batonly_core::log::untrusted(body["code"].as_str().unwrap_or("?"))
                );
                if body["code"].as_str() == Some("envelope.unknown_type") {
                    // Maybe a peer without re-verification refusing our
                    // request (checked against `ref`).
                    reverify_msg = true;
                }
            }
            k if k.starts_with("pair.verify.") => reverify_msg = true,
            "peer.ping" | "peer.pong" => {}
            "credential.request" => {
                // Answered by `service_credentials` (it needs the network).
                self.keys_wanted
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                if let Some(t) = body
                    .get("task_id")
                    .and_then(Value::as_str)
                    .filter(|t| task_id_taken(&peer, t, "a key request"))
                {
                    let key = format!("{}{peer}/{t}", mode2::CREDREQ);
                    // One per task; and at most a few for tasks A doesn't
                    // hold (yet), which housekeeping removes.
                    let room = self.store.meta(&key)?.is_some()
                        || self.task_of(&peer, t)?.is_some()
                        || self
                            .store
                            .meta_prefixed(&format!("{}{peer}/", mode2::CREDREQ))?
                            .len()
                            < MAX_CREDENTIAL_REQUESTS;
                    if room {
                        // Only the fields the answer reads (audit M2-08), each
                        // short: what B adds is not stored.
                        let mut b = json!({"peer": peer, "task_id": t});
                        for field in ["credential_id", "reason"] {
                            if let Some(v) = body.get(field).and_then(Value::as_str) {
                                b[field] = json!(
                                    v.chars()
                                        .take(MAX_CREDENTIAL_FIELD_CHARS)
                                        .collect::<String>()
                                );
                            }
                        }
                        meta.push((key, b.to_string()));
                    }
                }
            }
            "credential.release" => {
                self.keys_wanted
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                if let Some(row) = self.on_release(&peer, &body) {
                    meta.push(row);
                }
            }
            "usage.record" => {
                let record = &body["record"];
                let ok = batonly_core::jws::verify(
                    record,
                    &peer,
                    batonly_core::jws::DocumentType::UsageRecord,
                )
                .is_ok()
                    && record["provider"].as_str() == Some(peer.as_str())
                    && record["requester"].as_str() == Some(me.as_str());
                if ok {
                    let tid = record["task_id"].as_str().unwrap_or_default();
                    local_id = self.task_of(&peer, tid)?;
                    if local_id.is_some() {
                        change = Some(Change::Usage(usage_of(record)));
                    } else {
                        report = Some("usage.invalid");
                    }
                } else {
                    report = Some("usage.bad_signature");
                }
            }
            // B's side of a Mode 3 tunnel (`tunnel`): one inbox row,
            // committed here; a request for an ended task is refused
            // after the commit.
            TUNNEL_REQUEST | TUNNEL_CLOSE => {
                let t = self.on_tunnel_message(&peer, &kind, &body, o.header.ts);
                meta.extend(t.row);
                tunnel_refuse = t.refuse;
            }
            // A never receives requests: committed, acked and ignored.
            other => batonly_core::elog!("batonly: ignored {other} from {peer}"),
        }
        // Result files: keep each blob reference (the latest one, after a
        // GetTask refresh) for downloading.
        // Only within A's limits per task (`blobs::admit`): the rest are
        // not kept, so they are never fetched.
        if let (Some(l), Some(ch)) = (&local_id, &change) {
            let new: Vec<_> = result_blobs(ch).into_iter().map(|(_, f)| f).collect();
            if !new.is_empty() {
                let held = self.result_files(l)?;
                let (taken, refused) = crate::blobs::admit(&held, new);
                if !refused.is_empty() {
                    batonly_core::elog!(
                        "batonly: {} result file(s) from {peer} over this device's limits for one task, not kept",
                        refused.len()
                    );
                }
                for file in taken {
                    if let Ok(v) = serde_json::to_string(&file) {
                        meta.push((format!("{RESULT_BLOB}{l}/{}", file.key), v));
                    }
                }
            }
        }
        // Read before the transaction: the grant the reason params come from,
        // and the attempts A holds that the change names in `resubmitted_as`.
        let grant = self.grant(&peer).ok().flatten();
        // After a revoke, what each agent's card said about keeping A's
        // copy (`grant_revoked`'s `kept_until`).
        let revoked_terms = revoked_terms(&self.store, &peer, grant.as_ref());
        // A store error here skips B's `resubmitted_as` (storing the new
        // attempt marks the old one anyway), never the envelope.
        let held = held_attempts(change.as_ref(), &peer, |ctx| {
            self.store.task_skeletons(Some(&[ctx])).unwrap_or_else(|e| {
                batonly_core::elog!("batonly: reading the conversation for resubmitted_as: {e}");
                Vec::new()
            })
        });
        // Whether A sent this task without a key, as one of B's free
        // tasks: only then does B's `starter` label it (#876).
        let free_of = local_id.as_deref().and_then(|l| self.starter_sent_of(l));
        let mut changed: Option<TaskView> = None;
        let out = &mut changed;
        let relinked: std::cell::RefCell<Option<TaskView>> = std::cell::RefCell::new(None);
        // A newer attempt stored: its predecessor is marked `resubmitted`
        // unless every attempt of it is REJECTED (B's, or A-local
        // `request_refused`) or undelivered, in the same commit (#139).
        let relink = |old: TaskView, newer: &[TaskView]| {
            let v = resubmit::relink_predecessor(old, newer)?;
            *relinked.borrow_mut() = Some(v.clone());
            Some(v)
        };
        // The receiver state is re-read inside the transaction and the
        // envelope committed against it, so nothing committed meanwhile is
        // overwritten and a replay that raced in is refused there.
        let mut committed: Option<ReceiverState> = None;
        let mut update = |stored: Option<&str>| {
            let (text, st) = commit_to_receiver_state(stored, &o, now)?;
            committed = Some(st);
            Some(text)
        };
        let received = self.store.receive_linked(
            peer.as_str(),
            o.payload.seq,
            now_ms(),
            Some((RECEIVER_KEY, &mut update)),
            &meta,
            local_id.as_deref(),
            |_, effect, current| {
                // A seeded task is new: its first event sets its state.
                let (mut view, effect) = match current {
                    Some(v) => (v, effect),
                    None => (seed.clone()?, EventEffect::State),
                };
                if view.task_id.is_none() {
                    view.task_id.clone_from(&adopt);
                }
                let ch = change?;
                let reason_before = view.reason.clone();
                if !apply_with(&mut view, ch, effect, &held) {
                    return None;
                }
                note_grant_params(
                    &mut view,
                    reason_before.as_deref(),
                    grant.as_ref(),
                    &revoked_terms,
                );
                Self::gate_starter_label(&mut view, free_of);
                *out = Some(view.clone());
                Some(view)
            },
            Some(&relink),
        )?;
        let (Some(received), Some(next)) = (received, committed) else {
            return Ok(Received::Dropped(ErrorCode::Replay));
        };
        self.receiver = next;
        // B refused a free task `starter_used_up`: none left until a newer
        // card says otherwise. Only for a task A sent without a key.
        if free_of.is_some()
            && let Some(v) = &changed
            && v.reason.as_deref() == Some(STARTER_USED_UP)
            && let Err(e) = self.note_starter_used_up(&peer, &v.agent_name, &v.local_id)
        {
            batonly_core::elog!("batonly: noting that {peer} has no free task left: {e}");
        }
        // A peer speaking to this device's new key after its own key
        // rotation: it applied the rotation (`own_rotation`).
        self.rotation_peer_spoke(&peer);
        // A new attempt B started: its predecessor is resubmitted.
        if received.stored
            && let Some(old) = seed
                .and_then(|s| s.resubmit_of)
                .and_then(|o| self.store.task(&o).ok().flatten())
            && !old.resubmitted
        {
            let mut old = old;
            old.resubmitted = true;
            old.touch();
            let _ = self.store.put_task(&old);
        }
        if let Some(code) = report {
            let mut b = Map::new();
            b.insert("ref".into(), json!(o.header.id));
            b.insert("code".into(), json!(code));
            if self.outbox.answer_allowed(peer.as_str(), now_ms()) {
                let _ = self.queue(Out::new(&peer, "envelope.error", b));
            }
        }
        // Sealed to a retired key: the peer missed the current one.
        let _ = self.peer_sealed_to(&peer, &o.header.rkid);
        // A new grant replaces the old one: its cards go.
        if kind == "grant.issue"
            && report.is_none()
            && let Err(e) = self.prune_cards(&peer)
        {
            batonly_core::elog!("batonly: removing the cards of {peer}'s earlier grant: {e}");
        }
        if matches!(kind.as_str(), "grant.issue" | "card.update")
            && let Err(e) = self.prune_agent_memory(&peer)
        {
            batonly_core::elog!("batonly: tidying what A remembers of {peer}'s agents: {e}");
        }
        // B ends a revoked grant's tasks before it sends the revoke
        // (grant.md § Revocation step 4): they get `kept_until` now.
        if kind == "grant.revoke" && report.is_none() {
            match self.backfill_revoke_kept_until(&peer) {
                Ok(v) => self.backfilled.extend(v),
                Err(e) => {
                    batonly_core::elog!("batonly: noting how long {peer} keeps the copies: {e}");
                }
            }
        }
        if retire && let Err(e) = self.finish_retirements() {
            // Committed: the next run finishes it.
            batonly_core::elog!("batonly: forgetting {peer}: {e}");
        }
        // A changed card or grant can stop B's half of Mode 3's own-device
        // rule, or the grant itself: what is still queued ends here, before
        // it is sent (mode3.md § 14.2). `flush` checks again.
        if matches!(
            kind.as_str(),
            "card.update" | "grant.issue" | "grant.revoke"
        ) && let Err(e) = self.end_mode3_unheld()
        {
            batonly_core::elog!("batonly: ending Mode 3 tasks that may no longer run: {e}");
        }
        if let Some(task_id) = tunnel_refuse {
            match self.queue_tunnel_close(
                &peer,
                &task_id,
                None,
                batonly_core::mode3::ACloseReason::TaskEnded,
            ) {
                // Once per task: a later request for it is not answered
                // again (F11).
                Ok(_) => {
                    let _ = self
                        .store
                        .set_meta(&format!("{}{peer}/{task_id}", tunnel::REFUSED), "1");
                }
                Err(e) => batonly_core::elog!("batonly: refusing a tunnel.request of {peer}: {e}"),
            }
        }
        if reverify_msg {
            if kind.starts_with("pair.verify.") {
                let b = o.payload.body.clone();
                self.on_reverify(&peer, &kind, &b);
            } else if kind == "envelope.error" {
                let refers_to = o
                    .payload
                    .body
                    .get("ref")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                self.reverify_unsupported(&peer, &refers_to);
            }
        }
        if kind == "peer.ping" && self.outbox.answer_allowed(peer.as_str(), now_ms()) {
            let mut pong = Out::new(&peer, "peer.pong", Map::new());
            pong.reply_to = Some(o.header.id.as_str());
            let _ = self.queue(pong);
        }
        if let Some(l) = &get_task_answered
            && let Err(e) = self.refetch_answered(l)
        {
            batonly_core::elog!("batonly: {e}");
        }
        if let Some(k) = &answered_rpc
            && let Err(e) = self.store.delete_meta(k)
        {
            batonly_core::elog!("batonly: {e}");
        }
        // envelope.md § Ordering: after a gap, reconcile open tasks (which
        // serves a refetch too).
        if matches!(received.seq, SeqOutcome::Gap { .. }) {
            let _ = self.reconcile();
        } else if refetch && let Err(e) = self.serve_refetches() {
            // Committed: the next reconciliation asks.
            batonly_core::elog!("batonly: reading a task again: {e}");
        }
        Ok(Received::Accepted {
            kind,
            task: changed.map(Box::new),
            predecessor: relinked.into_inner().map(Box::new),
        })
    }

    /// The ended tasks received envelopes changed after their commit
    /// (a `grant.revoke` adds `kept_until`, [`Self::backfill_revoke_kept_until`]),
    /// since the last call: publish them too.
    pub fn take_backfilled(&mut self) -> Vec<TaskView> {
        std::mem::take(&mut self.backfilled)
    }

    /// After `peer`'s grant was revoked: every Mode 1 or 2 task of that
    /// peer that ended `grant_revoked` under the revoked `grant_id`, and
    /// has no `kept_until` yet, gets it ([`revoke_kept_until`], from the
    /// cards the revoked grant had). Returns the tasks changed.
    ///
    /// # Errors
    ///
    /// The store fails.
    fn backfill_revoke_kept_until(&self, peer: &DeviceId) -> Result<Vec<TaskView>> {
        let Some(grant) = self
            .grant(peer)?
            .filter(|g| g.status == GrantStatus::Revoked)
        else {
            return Ok(Vec::new());
        };
        let terms = revoked_terms(&self.store, peer, Some(&grant));
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for mut t in self.store.tasks()? {
            if Self::task_peer(&t).ok().as_ref() != Some(peer)
                || t.grant_id.as_deref() != Some(grant.grant_id.as_str())
                || t.reason_params.contains_key("kept_until")
            {
                continue;
            }
            if let Some(at) = revoke_kept_until(&t, &grant, &terms) {
                t.reason_params.insert("kept_until".into(), json!(at));
                t.touch();
                self.store.put_task(&t)?;
                out.push(t);
            }
        }
        Ok(out)
    }

    /// A's local ID of the task `peer` knows as `task_id`, if A holds one.
    fn task_of(&self, peer: &DeviceId, task_id: &str) -> Result<Option<String>> {
        Ok(self
            .store
            .tasks_with_task_id(task_id)?
            .into_iter()
            .find(|t| Self::task_peer(t).ok().as_ref() == Some(peer))
            .map(|t| t.local_id))
    }

    /// The rows that record a stored card's `isolation` for `peer`'s
    /// `agent_id` (instances.md § 6.2), given the rows already planned in
    /// `pending`: the new value when it changed, and the one-time
    /// [`crate::model::notice::AGENT_BECAME_SHARED`] notice when it went
    /// from `per_requester` to `shared` (a card that dropped the field
    /// included). With no value remembered yet, the card A held before
    /// (`held_card`, its isolation) is the earlier value: a store from
    /// before A remembered isolation still notices the first flip. Only
    /// the first card A ever sees raises nothing. A flip back to
    /// `per_requester` withdraws a notice not yet dismissed, which no
    /// longer holds, unless A sent the agent a task while it was shared
    /// ([`Self::note_sent_while_shared`]): then it stays.
    fn isolation_rows(
        &self,
        peer: &DeviceId,
        agent_id: &str,
        isolation: crate::model::Isolation,
        held_card: Option<crate::model::Isolation>,
        pending: &[(String, String)],
        now: Timestamp,
    ) -> Result<Vec<(String, String)>> {
        use crate::model::{Isolation, notice};
        let key = format!("{ISOLATION}{peer}/{agent_id}");
        let remembered = match pending.iter().rev().find(|(k, _)| *k == key) {
            Some((_, v)) => Some(v.clone()),
            None => self.store.meta(&key)?,
        };
        let mut rows = Vec::new();
        if remembered.as_deref() == Some(isolation.as_str()) {
            return Ok(rows);
        }
        // With nothing remembered for this key and no card held: if it is
        // the new key of a rotation A hasn't re-checked yet (the same B),
        // what A remembers under the old key is the earlier value, so a
        // flip across the rotation is still noticed.
        let before = match remembered.or_else(|| held_card.map(|i| i.as_str().to_owned())) {
            Some(b) => Some(b),
            None => self.rotated_from_isolation(peer, agent_id)?,
        };
        rows.push((key, isolation.as_str().to_owned()));
        let notice_key = format!(
            "{AGENT_NOTICE}{peer}/{agent_id}/{}",
            notice::AGENT_BECAME_SHARED
        );
        let noticed = match pending.iter().rev().find(|(k, _)| *k == notice_key) {
            Some((_, v)) => Some(v.clone()),
            None => self.store.meta(&notice_key)?,
        }
        .and_then(|v| serde_json::from_str::<Value>(&v).ok())
        .filter(Value::is_object);
        // Withdrawn only if A sent it nothing while it was shared.
        let withdrawable = noticed
            .as_ref()
            .is_some_and(|n| n.get("sent_while_shared") != Some(&Value::Bool(true)));
        match (before.as_deref(), isolation) {
            (Some("per_requester"), Isolation::Shared) => {
                let at = crate::clock::rfc3339(u64::try_from(now.unix_millis()).unwrap_or(0));
                rows.push((notice_key, json!({ "at": at }).to_string()));
            }
            (_, Isolation::PerRequester) if withdrawable => {
                rows.push((notice_key, "null".into()));
            }
            _ => {}
        }
        Ok(rows)
    }

    /// The last `isolation` A remembers for `agent_id` under the old key
    /// of a pending rotation whose new key is `peer`, if any.
    fn rotated_from_isolation(&self, peer: &DeviceId, agent_id: &str) -> Result<Option<String>> {
        for p in pending_rotations(&self.store)? {
            if &p.new == peer && p.old != p.new {
                return Ok(self
                    .store
                    .meta(&format!("{ISOLATION}{}/{agent_id}", p.old))?);
            }
        }
        Ok(None)
    }

    /// A sent `agent_id` of `peer` a Mode 1 or 2 task while its card said
    /// `shared`: a notice that it became shared, not yet dismissed, stays
    /// even if it turns `per_requester` again ([`Self::isolation_rows`]).
    /// Returns whether this call set the mark (it wasn't there before).
    fn note_sent_while_shared(&self, peer: &DeviceId, agent_id: &str) -> Result<bool> {
        self.set_sent_while_shared(peer, agent_id, true)
    }

    /// Set (`on`) or clear the "sent while shared" mark on `peer`'s
    /// `agent_became_shared` notice for `agent_id`, if there is one;
    /// whether it changed.
    fn set_sent_while_shared(&self, peer: &DeviceId, agent_id: &str, on: bool) -> Result<bool> {
        let key = format!(
            "{AGENT_NOTICE}{peer}/{agent_id}/{}",
            crate::model::notice::AGENT_BECAME_SHARED
        );
        let Some(mut n) = self
            .store
            .meta(&key)?
            .and_then(|v| serde_json::from_str::<Value>(&v).ok())
            .filter(Value::is_object)
        else {
            return Ok(false);
        };
        let is_on = n.get("sent_while_shared") == Some(&Value::Bool(true));
        if is_on == on {
            return Ok(false);
        }
        match n.as_object_mut() {
            Some(o) if on => {
                o.insert("sent_while_shared".into(), json!(true));
            }
            Some(o) => {
                o.remove("sent_while_shared");
            }
            None => return Ok(false),
        }
        self.store.set_meta(&key, &n.to_string())?;
        Ok(true)
    }

    /// Keep what A remembers about `peer`'s agents bounded: the last
    /// isolation only for agents its grant still shares, withdrawn
    /// notices not at all, and at most [`MAX_AGENT_NOTICES`] notices not
    /// yet dismissed (the oldest go first). An undismissed notice about an
    /// agent the grant dropped stays (A hasn't seen it).
    fn prune_agent_memory(&self, peer: &DeviceId) -> Result<()> {
        let Some(g) = self.grant(peer)? else {
            return Ok(());
        };
        let shared = |agent: &str| g.agent(agent).is_some();
        let isolation = format!("{ISOLATION}{peer}/");
        for (key, _) in self.store.meta_prefixed(&isolation)? {
            if !shared(&key[isolation.len()..]) {
                self.store.delete_meta(&key)?;
            }
        }
        let notices = format!("{AGENT_NOTICE}{peer}/");
        let mut live = Vec::new();
        for (key, v) in self.store.meta_prefixed(&notices)? {
            let at = serde_json::from_str::<Value>(&v)
                .ok()
                .and_then(|n| n.get("at").and_then(Value::as_str).map(str::to_owned));
            match at {
                Some(at) => live.push((at, key)),
                None => self.store.delete_meta(&key)?,
            }
        }
        if live.len() > MAX_AGENT_NOTICES {
            live.sort();
            for (_, key) in &live[..live.len() - MAX_AGENT_NOTICES] {
                self.store.delete_meta(key)?;
            }
        }
        Ok(())
    }

    /// Remove the cards `peer` sent for grants other than the one A holds.
    fn prune_cards(&self, peer: &DeviceId) -> Result<()> {
        let Some(g) = self.grant(peer)? else {
            return Ok(());
        };
        let keep = card_prefix(peer, g.grant_id.as_str());
        for (key, _) in self.store.meta_prefixed(&format!("{CARD}{peer}/"))? {
            if !key.starts_with(&keep) {
                self.store.delete_meta(&key)?;
            }
        }
        Ok(())
    }

    /// Bring stored tasks back within [`crate::bounds`] (a store written
    /// before those limits, or by a build with other ones), so one
    /// oversized task can't keep slowing every event and every start.
    fn compact_tasks(&self) -> Result<()> {
        for id in self
            .store
            .task_ids_over(crate::bounds::MAX_TIMELINE_BYTES)?
        {
            // One at a time: never all of them in memory together.
            let Some(mut t) = self.store.task(&id).ok().flatten() else {
                continue;
            };
            let before = t.clone();
            crate::bounds::bound_view(&mut t);
            if t != before {
                t.touch();
                self.store.put_task(&t)?;
            }
        }
        Ok(())
    }

    /// Connect, push the outbox, and process deliveries until `done` says
    /// so (given the store) or `idle` passes with nothing new. `on_task` is
    /// called with every task view a delivery changed. Key housekeeping
    /// runs in it as [`Self::set_keys_in_sync`] says.
    ///
    /// # Errors
    ///
    /// Connection or store failures.
    /// [`RequesterError::Redeliver`] is not one: connect again and call
    /// this again.
    pub async fn sync<D, F>(
        &mut self,
        client: &mut Client,
        idle: Duration,
        done: D,
        on_task: F,
    ) -> Result<()>
    where
        D: FnMut(&Store) -> bool,
        F: FnMut(&TaskView),
    {
        let keys = if self.keys_in_sync {
            SyncKeys::Full
        } else {
            SyncKeys::Off
        };
        self.sync_with(client, idle, keys, done, on_task).await
    }

    /// [`Self::sync`], with `keys` saying what key housekeeping runs in it
    /// (for this call only, whatever [`Self::set_keys_in_sync`] says).
    ///
    /// # Errors
    ///
    /// Connection or store failures.
    pub async fn sync_with<D, F>(
        &mut self,
        client: &mut Client,
        idle: Duration,
        keys: SyncKeys,
        mut done: D,
        mut on_task: F,
    ) -> Result<()>
    where
        D: FnMut(&Store) -> bool,
        F: FnMut(&TaskView),
    {
        // Not on the word of the previous connection's pass: what this
        // finishes may end tasks (`may_drop`).
        self.outbox.new_connection(&client.hello().nonce);
        // An unpairing or rotation a store error cut short.
        if let Err(e) = self.finish_retirements() {
            batonly_core::elog!("batonly: finishing an unpairing: {e}");
        }
        // A long-running app rotates too, and announces it. A key store
        // that fails now is tried again in an hour; the sync goes on.
        if now_ms().saturating_sub(self.keys_maintained_ms) >= enc_key::MAINTAIN_EVERY_MS
            && let Err(e) = self.maintain_keys()
        {
            batonly_core::elog!("batonly: encryption key maintenance: {e}");
        }
        if let Err(e) = self.reverify_tick() {
            batonly_core::elog!("batonly: re-verification: {e}");
        }
        // Probes after this device's own key rotation that are due.
        self.rotation_tick();
        self.flush(client).await?;
        self.publish_dropped(&mut on_task);
        loop {
            if self.redeliver_held() {
                return Err(RequesterError::Redeliver);
            }
            if done(&self.store) {
                return Ok(());
            }
            let ev = match tokio::time::timeout(idle, client.next_event()).await {
                Err(_) => {
                    // Nothing more is waiting at the relay: every answer
                    // that was has been taken. Only now are outbox rows
                    // given up (`outbox`): one put off before is looked at
                    // again, with B's answers read. Not while deliveries
                    // are held on this connection (`pin_hold`): those are
                    // not read yet, an answer may be among them.
                    if !self.holding() && self.outbox.caught_up(&client.hello().nonce) {
                        self.flush(client).await?;
                        self.publish_dropped(&mut on_task);
                    }
                    // And only now do the rows of requests whose answer can
                    // no longer come go.
                    if let Err(e) = self.expire_requests() {
                        batonly_core::elog!("batonly: removing old request rows: {e}");
                    }
                    // A key waiting for its spend to be booked is deleted
                    // on a later pass, with no event to prompt it (#159).
                    if keys == SyncKeys::Full
                        && self.credentials.is_some()
                        && self.keys_settling()?
                    {
                        self.service_credentials_over(client).await?;
                        // A key it minted (a renewal, a resubmission's
                        // first key) goes out now.
                        self.flush(client).await?;
                        self.publish_dropped(&mut on_task);
                    }
                    return Ok(());
                }
                Ok(r) => r?,
            };
            if let Event::Deliver(d) = ev {
                let mut held = false;
                if let Some(env) = &d.env {
                    match self.receive(env)? {
                        Received::Accepted {
                            task, predecessor, ..
                        } => {
                            for t in task.iter().chain(&predecessor) {
                                on_task(t);
                            }
                        }
                        Received::Held => held = true,
                        Received::Dropped(_) => {}
                    }
                    for t in self.take_backfilled() {
                        on_task(&t);
                    }
                } else if let Some(n) = &d.notice
                    && let Some(old) = self.expired(&n.id)?
                {
                    on_task(&old);
                }
                // Held: not acked, the next connection brings it again.
                if !held {
                    client.ack(&[d.cursor]).await?;
                    self.store.set_cursor(d.cursor)?;
                }
            }
            if self.redeliver_held() {
                return Err(RequesterError::Redeliver);
            }
            // Mode 2 keys: renewals, deletions, the sweeper; or only the
            // disables of finished keys.
            if self.credentials.is_some() {
                match keys {
                    SyncKeys::Full => {
                        self.service_credentials_over(client).await?;
                    }
                    SyncKeys::Disables => self.disable_finished_over(client).await?,
                    SyncKeys::Off => {}
                }
            }
            if let Err(e) = self.reverify_tick() {
                batonly_core::elog!("batonly: re-verification: {e}");
            }
            self.flush(client).await?;
            self.publish_dropped(&mut on_task);
        }
    }

    /// Whether a `credential.request` or `credential.release` arrived since
    /// the last look: key housekeeping is due at once (B waits for a key,
    /// or a released key is to be disabled). Clears it.
    pub fn take_keys_wanted(&self) -> bool {
        self.keys_wanted
            .swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether [`Self::sync`] does key housekeeping itself.
    #[must_use]
    pub fn keys_in_sync(&self) -> bool {
        self.keys_in_sync
    }

    /// [`Self::disable_finished_keys`] while `client`'s relay connection is
    /// kept from going idle.
    ///
    /// # Errors
    ///
    /// The store fails, or the connection was lost meanwhile.
    pub async fn disable_finished_over(&mut self, client: &mut Client) -> Result<()> {
        let (r, lost) = keep_alive(
            client,
            KEEP_ALIVE_EVERY,
            Box::pin(self.disable_finished_keys()),
        )
        .await;
        r?;
        match lost {
            Some(e) => Err(RequesterError::Relay(e)),
            None => Ok(()),
        }
    }

    /// Leave key housekeeping out of [`Self::sync`]: the caller does it
    /// itself ([`Self::service_credentials`]), keeping its connection
    /// alive meanwhile.
    pub fn set_keys_in_sync(&mut self, on: bool) {
        self.keys_in_sync = on;
    }

    /// [`Self::service_credentials`] while `client`'s relay connection is
    /// kept from going idle ([`keep_alive`]): a pass can take longer than
    /// the relay's idle limit allows a silent connection.
    ///
    /// # Errors
    ///
    /// The store fails, or the connection was lost meanwhile.
    pub async fn service_credentials_over(
        &mut self,
        client: &mut Client,
    ) -> Result<CredentialReport> {
        let (r, lost) = keep_alive(
            client,
            KEEP_ALIVE_EVERY,
            Box::pin(self.service_credentials()),
        )
        .await;
        let report = r?;
        match lost {
            Some(e) => Err(RequesterError::Relay(e)),
            None => Ok(report),
        }
    }

    /// The relay expired an envelope this device sent: a task request
    /// never reached B (A-local outcome `undelivered`). For a resubmission,
    /// its predecessor is offered again in the same write once no attempt
    /// of it reached B or was taken (#139); returned if so.
    ///
    /// Not for a task B has answered for ([`answered_by_b`]): B has the
    /// request, and the envelope that expired, or that the relay refused,
    /// was a later copy of it. (The relay may forget an envelope ID before
    /// the envelope's lifetime is over, once the recipient acked it; a copy
    /// sealed again after that is stored, refused or expired as a new one.)
    /// The task is left as it is, with a log line.
    fn expired(&self, envelope_id: &str) -> Result<Option<TaskView>> {
        self.undelivered(envelope_id, Map::new())
            .map(|(_, old)| old)
    }

    /// [`Self::expired`], with the reason's `params`. Returns the task
    /// marked, if one was, and the predecessor offered again.
    fn undelivered(
        &self,
        envelope_id: &str,
        params: Map<String, Value>,
    ) -> Result<(Option<String>, Option<TaskView>)> {
        let Some(local_id) = self.store.meta(&format!("{ENV}{envelope_id}"))? else {
            return Ok((None, None));
        };
        let relinked: std::cell::RefCell<Option<TaskView>> = std::cell::RefCell::new(None);
        let relink = |old: TaskView, newer: &[TaskView]| {
            let v = resubmit::relink_predecessor(old, newer)?;
            *relinked.borrow_mut() = Some(v.clone());
            Some(v)
        };
        let mut marked = None;
        if let Some(mut v) = self.store.task(&local_id)? {
            if answered_by_b(&v) {
                batonly_core::elog!(
                    "batonly: an envelope of task {} was not delivered, but the task has B's answer (or its outcome) already: it is left as it is",
                    batonly_core::log::untrusted(&local_id)
                );
            } else {
                v.delivery = DeliveryState::Expired;
                v.set_reason(Some(crate::model::reason::UNDELIVERED.into()), params);
                v.touch();
                self.store.put_task_linked(&v, &relink)?;
                marked = Some(local_id);
            }
        }
        Ok((marked, relinked.into_inner()))
    }
}

/// Whether B has answered for task `v`: it has B's task ID, a state, or
/// B's answer to its request (`delivery`). B then has the request, whatever
/// becomes of a later copy of its envelope.
fn answered_by_b(v: &TaskView) -> bool {
    v.task_id.is_some()
        || v.state.is_some()
        || matches!(v.delivery, DeliveryState::Delivered | DeliveryState::Acked)
}

/// The grant `peer` issued to this device, as `store` holds it (any status).
///
/// # Errors
///
/// The store fails or holds an unreadable grant.
fn stored_grant(store: &Store, peer: &DeviceId) -> Result<Option<Grant>> {
    let Some(s) = store.meta(&format!("{GRANT}{peer}"))? else {
        return Ok(None);
    };
    let v: Value = serde_json::from_str(&s).map_err(|e| invalid(e.to_string()))?;
    Ok(Some(
        Grant::from_value(&v).map_err(|e| invalid(e.to_string()))?,
    ))
}

/// Mark the file artifacts named `names` that are not downloaded as
/// [`Artifact::unavailable`] (one artifact per name, the first not yet
/// marked, as a download fills them). Whether any changed.
pub fn mark_unavailable(artifacts: &mut [Artifact], names: &[&str]) -> bool {
    let mut changed = false;
    for name in names {
        if let Some(a) = artifacts.iter_mut().find(|a| {
            a.name == *name && a.text.is_none() && a.local_path.is_none() && !a.unavailable
        }) {
            a.unavailable = true;
            changed = true;
        }
    }
    changed
}

/// The task in `store` by local ID, task ID, or a unique prefix of either
/// (at least 4 characters).
///
/// # Errors
///
/// None or several match, or the store fails.
pub fn find_task(store: &Store, query: &str) -> Result<TaskView> {
    let tasks = store.tasks()?;
    if let Some(t) = tasks
        .iter()
        .find(|t| t.local_id == query || t.task_id.as_deref() == Some(query))
    {
        return Ok(t.clone());
    }
    let m: Vec<&TaskView> = tasks
        .iter()
        .filter(|t| {
            query.len() >= 4
                && (t.local_id.starts_with(query)
                    || t.task_id.as_deref().is_some_and(|i| i.starts_with(query)))
        })
        .collect();
    match m.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(invalid(format!("no task matches {query:?}"))),
        _ => Err(invalid(format!("{query:?} matches more than one task"))),
    }
}

/// Open A's store read-mostly, without taking A's lock (for listing).
///
/// # Errors
///
/// It cannot be created owner-only or opened.
pub fn open_store(data_dir: &Path) -> Result<Store> {
    open_store_by(data_dir, &crate::store::sqlite_open::DEFAULT.deadline())
}

/// [`open_store`] until `deadline` ([`Store::open_by`]).
///
/// # Errors
///
/// As [`open_store`].
pub fn open_store_by(
    data_dir: &Path,
    deadline: &crate::store::sqlite_open::Deadline<'_>,
) -> Result<Store> {
    DataDir::new(data_dir).ensure_root()?;
    let path = store_path(data_dir);
    device_dir::private_file(&path)?;
    Ok(Store::open_by(&path, deadline)?)
}

/// The notices about B's agents A hasn't dismissed
/// ([`crate::model::AgentNotice`]), oldest first.
///
/// # Errors
///
/// The store fails.
pub fn agent_notices(store: &Store) -> Result<Vec<crate::model::AgentNotice>> {
    let mut out: Vec<crate::model::AgentNotice> = store
        .meta_prefixed(AGENT_NOTICE)?
        .into_iter()
        .filter_map(|(k, v)| {
            // The device ID and the code hold no `/`; the agent ID is
            // what is between.
            let (device, rest) = k[AGENT_NOTICE.len()..].split_once('/')?;
            let (agent, code) = rest.rsplit_once('/')?;
            let at = serde_json::from_str::<Value>(&v)
                .ok()?
                .get("at")?
                .as_str()?
                .to_owned();
            let mut params = Map::new();
            params.insert("device_id".into(), json!(device));
            params.insert("agent_id".into(), json!(agent));
            Some(crate::model::AgentNotice {
                code: code.to_owned(),
                params,
                at,
            })
        })
        .collect();
    out.sort_by(|a, b| a.at.cmp(&b.at));
    Ok(out)
}

/// What the card A holds for `peer`'s agent `agent_id` under its current
/// grant says about B's copies ([`crate::cards::InstanceTerms`]), if A
/// holds one.
pub(crate) fn card_terms(
    store: &Store,
    peer: &DeviceId,
    agent_id: &str,
) -> Option<crate::cards::InstanceTerms> {
    let grant = stored_grant(store, peer).ok().flatten()?;
    let card = store
        .meta(&format!(
            "{}{agent_id}",
            card_prefix(peer, grant.grant_id.as_str())
        ))
        .ok()
        .flatten()?;
    let card: Value = serde_json::from_str(&card).ok().filter(Value::is_object)?;
    Some(crate::cards::instance_terms(&card))
}

fn card_prefix(peer: &DeviceId, grant_id: &str) -> String {
    format!("{CARD}{peer}/{grant_id}/")
}

/// A JSON-RPC error answer.
struct RpcFailure {
    code: i64,
    message: String,
    reason: Option<String>,
}

/// What a payload does to a task view.
enum Change {
    Response {
        method: String,
        result: Option<Value>,
        error: Option<RpcFailure>,
    },
    Event(Box<StreamResponse>),
    /// A verified usage record.
    Usage(crate::model::Usage),
}

/// Whether a record with `payer` can belong to a task in mode number
/// `mode`: `requester` only where A pays, `provider` only where it doesn't.
/// One that doesn't say (or says something unknown) fits any mode and is
/// shown, but never counted as A's spend ([`crate::model::Usage::requester_spend`]).
fn payer_fits(payer: crate::model::Payer, mode: u8) -> bool {
    use crate::model::Payer;
    match payer {
        Payer::Requester => a_pays_mode(mode),
        Payer::Provider => !a_pays_mode(mode),
        Payer::Unknown => true,
    }
}

/// The view's summary of a usage record.
fn usage_of(r: &Value) -> crate::model::Usage {
    use crate::bounds::{MAX_CODE_BYTES, clipped};
    crate::model::Usage {
        seq: r["seq"].as_u64().unwrap_or(0),
        is_final: r["final"].as_bool() == Some(true),
        wall_clock_s: r["wall_clock_s"].as_u64().unwrap_or(0),
        turns: r["turns"].as_u64().unwrap_or(0),
        cost_usd: r
            .pointer("/model/cost_usd")
            .and_then(Value::as_str)
            .map(|c| clipped(c.to_owned(), MAX_CODE_BYTES)),
        cost_source: clipped(
            r.pointer("/model/cost_source")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned(),
            MAX_CODE_BYTES,
        ),
        cap_hit: r["cap_hit"]
            .as_str()
            .map(|c| clipped(c.to_owned(), MAX_CODE_BYTES)),
        payer: crate::model::Payer::parse(r["payer"].as_str()),
    }
}

fn title_from(prompt: &str) -> String {
    let first = prompt
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("Task")
        .trim();
    if first.chars().count() > 60 {
        format!("{}…", first.chars().take(59).collect::<String>())
    } else {
        first.to_owned()
    }
}

fn model_state(s: batonly_core::a2a::TaskState) -> Option<TaskState> {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| serde_json::from_value(v).ok())
}

fn ext(meta: Option<&Map<String, Value>>) -> Map<String, Value> {
    meta.and_then(|m| m.get(TASK_EXTENSION))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn text_of(m: &Message) -> String {
    m.parts
        .iter()
        .filter_map(|p| p.text.as_deref())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The view name of an artifact's file part: its file name, else the
/// artifact's name with the part's position.
fn file_part_name(a: &batonly_core::a2a::Artifact, index: usize, p: &Part) -> String {
    let name = p
        .filename
        .clone()
        .unwrap_or_else(|| format!("{}-{}", artifact_name(a), index + 1));
    crate::bounds::clipped(name, crate::bounds::MAX_NAME_BYTES)
}

/// An artifact's view name: its name, else its ID, within
/// [`crate::bounds::MAX_NAME_BYTES`].
fn artifact_name(a: &batonly_core::a2a::Artifact) -> String {
    let name = a.name.clone().unwrap_or_else(|| a.artifact_id.clone());
    crate::bounds::clipped(name, crate::bounds::MAX_NAME_BYTES)
}

/// A2A artifact to view artifacts: one for its text (if any), and one per
/// file (blob) part, whose bytes are fetched separately.
fn to_artifacts(a: &batonly_core::a2a::Artifact) -> Vec<Artifact> {
    let mut out = Vec::new();
    let texts: Vec<&str> = a.parts.iter().filter_map(|p| p.text.as_deref()).collect();
    if !texts.is_empty() || a.parts.iter().all(|p| !p.is_blob_ref()) {
        let text = texts.join("\n");
        let media = a
            .parts
            .iter()
            .filter(|p| p.text.is_some())
            .find_map(|p| p.media_type.clone())
            .unwrap_or_else(|| "text/plain".into());
        out.push(Artifact {
            name: artifact_name(a),
            media_type: media,
            size: text.len() as u64,
            renamed: false,
            unavailable: false,
            text: Some(text),
            local_path: None,
        });
    }
    for (i, p) in a.parts.iter().enumerate() {
        if let Some(r) = BlobRef::from_part(p) {
            out.push(Artifact {
                name: file_part_name(a, i, p),
                media_type: p
                    .media_type
                    .clone()
                    .unwrap_or_else(|| "application/octet-stream".into()),
                size: r.size,
                renamed: false,
                unavailable: false,
                text: None,
                local_path: None,
            });
        }
    }
    out
}

fn add_artifacts(view: &mut TaskView, artifacts: &[batonly_core::a2a::Artifact]) -> bool {
    let mut changed = false;
    for a in artifacts.iter().flat_map(to_artifacts) {
        // `local_path` is A's own (where A saved the file), never on the
        // wire: an artifact that arrives again unchanged keeps it.
        // A text A cut ([`crate::bounds`]) is the same as the whole one
        // arriving again: it is neither replaced nor counted again.
        let same = |x: &crate::model::Artifact| {
            let mut x = x.clone();
            x.local_path.clone_from(&a.local_path);
            if let (Some(held), Some(new)) = (&x.text, &a.text)
                && crate::bounds::is_cut_from(held, new)
            {
                x.text.clone_from(&a.text);
            }
            x == a
        };
        if view.artifacts.iter().any(same) {
            continue;
        }
        // A changed artifact replaces the old one in place (its saved
        // file, if any, is stale now).
        match view.artifacts.iter().position(|x| x.name == a.name) {
            Some(i) => view.artifacts[i] = a,
            None => view.artifacts.push(a),
        }
        changed = true;
    }
    changed
}

/// Blob IDs of the files A uploaded for task `local_id` and hasn't deleted
/// yet, read from `store` (also from a second connection to it).
///
/// # Errors
///
/// The store fails.
pub fn uploads_in(store: &Store, local_id: &str) -> Result<Vec<String>> {
    Ok(store
        .meta(&format!("{UPLOAD}{local_id}"))?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

/// The result files a change carries, keyed `<artifact id>/<part index>`.
/// Whether A takes `id` as a task ID of `peer`'s: at most
/// [`crate::bounds::MAX_TASK_ID_BYTES`] long. A longer one is logged (by
/// its length only), and `what` named it is ignored.
fn task_id_taken(peer: &DeviceId, id: &str, what: &str) -> bool {
    let max = crate::bounds::MAX_TASK_ID_BYTES;
    if id.len() <= max {
        return true;
    }
    batonly_core::elog!(
        "batonly: ignored {what} from {peer} about a task whose ID is {} bytes (over {max})",
        id.len()
    );
    false
}

/// Whether `result`, `peer`'s answer to a request about the task it knows
/// as `held` (none yet before its first answer), holds a task A doesn't
/// take: another task than `held`, or one with an ID longer than A takes.
/// Nothing of such an answer is kept. An answer with no task in it is
/// taken as before.
fn answers_another_task(peer: &DeviceId, held: Option<&str>, result: &Value) -> bool {
    // SendMessage answers {"task": …}; GetTask and CancelTask the task.
    let task = result.get("task").unwrap_or(result);
    let Some(id) = task.get("id").and_then(Value::as_str) else {
        return false;
    };
    if !task_id_taken(peer, id, "an answer") {
        return true;
    }
    if held.is_some_and(|h| h != id) {
        batonly_core::elog!(
            "batonly: ignored an answer from {peer} about another task than the one asked about"
        );
        return true;
    }
    false
}

fn result_blobs(ch: &Change) -> Vec<(String, crate::blobs::ResultFile)> {
    let artifacts: Vec<batonly_core::a2a::Artifact> = match ch {
        Change::Event(ev) => match ev.as_ref() {
            StreamResponse::Task(t) => t.artifacts.clone(),
            StreamResponse::ArtifactUpdate(a) => vec![a.artifact.clone()],
            _ => Vec::new(),
        },
        Change::Response {
            result: Some(r), ..
        } => {
            let task = r.get("task").cloned().unwrap_or_else(|| r.clone());
            serde_json::from_value::<Task>(task)
                .map(|t| t.artifacts)
                .unwrap_or_default()
        }
        Change::Response { .. } | Change::Usage(_) => Vec::new(),
    };
    let mut out = Vec::new();
    for a in &artifacts {
        for (i, p) in a.parts.iter().enumerate() {
            if let Some(blob) = BlobRef::from_part(p) {
                out.push((
                    format!("{}/{i}", a.artifact_id),
                    crate::blobs::ResultFile {
                        key: format!("{}/{i}", a.artifact_id),
                        name: file_part_name(a, i, p),
                        media_type: p
                            .media_type
                            .clone()
                            .unwrap_or_else(|| "application/octet-stream".into()),
                        blob,
                    },
                ));
            }
        }
    }
    out
}

/// `limits.max_total_file_bytes` of a card's compute extension, if set.
fn card_total_file_bytes(card: &Value) -> Option<u64> {
    card.pointer("/capabilities/extensions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|e| e.get("uri").and_then(Value::as_str) == Some(COMPUTE_EXTENSION))
        .and_then(|e| e.pointer("/params/limits/max_total_file_bytes"))
        .and_then(Value::as_u64)
}

/// `limits.file_media_types` of a card's compute extension.
fn card_file_types(card: &Value) -> Vec<String> {
    card.pointer("/capabilities/extensions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|e| e.get("uri").and_then(Value::as_str) == Some(COMPUTE_EXTENSION))
        .and_then(|e| e.pointer("/params/limits/file_media_types"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}

/// The Batonly compute extension URI (agent-card.md).
const COMPUTE_EXTENSION: &str = "https://batonly.ai/ext/compute/v1";

/// B's effective caps in an event's Batonly metadata (`caps`,
/// grant.md § Caps), field by field: a field of the wrong type or out of
/// range (`wall_clock_s` 1 to 2,592,000, `turns` 1 to 100,000, `spend_usd`
/// a USD amount above zero) is left out, as if B sent none; the valid ones
/// stay (#230). `None` without a cap object or without one valid field.
fn reported_caps(fields: &Map<String, Value>) -> Option<Caps> {
    let c = fields.get("caps")?.as_object()?;
    let ranged = |name: &str, max: u64| {
        c.get(name)
            .and_then(Value::as_u64)
            .filter(|v| (1..=max).contains(v))
    };
    let caps = Caps {
        spend_usd: c
            .get("spend_usd")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<batonly_core::types::Usd>().ok())
            .filter(|s| s.picodollars() > 0),
        wall_clock_s: ranged("wall_clock_s", 2_592_000),
        turns: ranged("turns", 100_000),
    };
    (!caps.is_empty()).then_some(caps)
}

/// Take B's caps and the start of its wall clock from an event about
/// `view` (#230), whether or not it may change the state: B sends `caps`
/// on a task's first event, in `Task.metadata`, and on a status event
/// repeating the current state when it lowers its wall-clock ceiling
/// (#231); the first event can arrive after a later one.
///
/// - Caps: they only ever go down, field by field (B never raises an
///   attempt's caps), so the order events arrive in doesn't matter.
/// - Start: B's `wall_clock_started_at` (the first
///   attempt's for a resubmission), and the timestamp of any event in a
///   state past the start (`WORKING`, `INPUT_REQUIRED`), each an upper
///   bound. The start only ever moves earlier, never past A's own clock
///   (B can't move the end later), and never before A sent the attempt
///   (for a resubmission, before that less its wall-clock cap).
fn note_caps_and_start(
    view: &mut TaskView,
    state: Option<TaskState>,
    fields: &Map<String, Value>,
    at: Option<Timestamp>,
) {
    if let Some(caps) = reported_caps(fields) {
        view.b_caps = Some(match &view.b_caps {
            Some(held) => held.tighter(&caps),
            None => caps,
        });
    }
    let ms = |t: Timestamp| u64::try_from(t.unix_millis()).ok();
    let reported = fields
        .get("wall_clock_started_at")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<Timestamp>().ok())
        .and_then(ms);
    let seen = at
        .filter(|_| matches!(state, Some(TaskState::Working | TaskState::InputRequired)))
        .and_then(ms);
    let Some(b) = [reported, seen].into_iter().flatten().min() else {
        return;
    };
    let created = view
        .created_at
        .parse::<Timestamp>()
        .ok()
        .and_then(ms)
        .unwrap_or(0);
    let floor = if view.resubmit_of.is_some() {
        let cap = view.effective_caps().wall_clock_s.unwrap_or(0);
        created.saturating_sub(cap.saturating_mul(1000))
    } else {
        created
    };
    let start = b.max(floor).min(now_ms());
    let current = view
        .wall_clock_started_at
        .as_deref()
        .and_then(|s| s.parse::<Timestamp>().ok())
        .and_then(ms);
    if current.is_none_or(|c| start < c) {
        view.wall_clock_started_at = Some(crate::clock::rfc3339(start));
    }
}

/// An ended task whose stored status message is empty takes the message
/// from any later read of the task (`GetTask`, a full-task event) in the
/// same ended state, once: after that the message is no longer empty. This
/// is how B's shortened final event (refetch.rs) gets its message. Nothing
/// else about the state changes.
fn fill_final_message(view: &mut TaskView, state: TaskState, message: Option<&Message>) {
    if !view.state.is_some_and(TaskState::is_terminal)
        || view.state != Some(state)
        || view.status_message.is_some()
    {
        return;
    }
    if let Some(t) = message
        .map(text_of)
        .filter(|t| !t.is_empty())
        .map(|t| crate::bounds::clipped(t, crate::bounds::MAX_TEXT_BYTES))
    {
        push_unique(view, Speaker::Peer, t.clone());
        view.status_message = Some(t);
    }
}

/// Move the view to `state` with the Batonly metadata of the transition.
/// A terminal task never changes state again.
fn set_state(
    view: &mut TaskView,
    state: TaskState,
    fields: &Map<String, Value>,
    message: Option<&Message>,
) {
    if view.state.is_some_and(TaskState::is_terminal) {
        return;
    }
    let before = view.state.replace(state);
    view.delivery = DeliveryState::Acked;
    // `code` first, else the `reason` B mirrors for one release (#399).
    let (reason, by) = reason_from_b(
        state,
        crate::model::reason::sent_field(fields.get("code"), fields.get("reason")),
    );
    if reason != view.reason {
        // B's caps from this event are in already (`note_caps_and_start`).
        let mut params = view.cap_reason_params(reason.as_deref());
        if let Some(by) = by {
            params.insert("by".into(), json!(by));
        }
        view.set_reason(reason, params);
    }
    // Who the task waits for: an open set of codes (`requester`,
    // `provider`, and `earlier_task` while it waits in SUBMITTED behind an
    // earlier open task of its conversation, #449). B's text, so only a
    // code is kept, and only in a state that waits; any other state
    // clears it.
    let waits = matches!(
        state,
        TaskState::Submitted | TaskState::AuthRequired | TaskState::InputRequired
    );
    view.waiting_on = fields
        .get("waiting_on")
        .and_then(Value::as_str)
        .filter(|w| waits && crate::model::reason::is_code(w))
        .map(str::to_owned);
    // Until about when, where B knows a bound (instances.md § 6.1): a
    // time, kept as A writes times, only with a `waiting_on` (kept and
    // cleared with it, ui-contract.md § 2.5.1).
    let has_wait = view.waiting_on.is_some();
    view.waiting_until = fields
        .get("waiting_until")
        .and_then(Value::as_str)
        .filter(|_| has_wait)
        .and_then(|w| w.parse::<Timestamp>().ok())
        .map(|t| t.to_string());
    // A withheld reply is never offered again, even when `code` is not a
    // code A takes and only the mirrored `reason` names it (#891).
    let withheld =
        fields.get("reason").and_then(Value::as_str) == Some(crate::model::reason::REPLY_WITHHELD);
    view.resubmittable = crate::model::reason::resubmittable_from_b(
        view.reason
            .as_deref()
            .or(withheld.then_some(crate::model::reason::REPLY_WITHHELD)),
        fields.get("resubmittable").and_then(Value::as_bool),
    );
    view.runtime_may_continue = fields.get("runtime_may_continue").and_then(Value::as_bool);
    let text = message
        .map(text_of)
        .filter(|t| !t.is_empty())
        .map(|t| crate::bounds::clipped(t, crate::bounds::MAX_TEXT_BYTES));
    // A status event repeating the state and its message (B's connector
    // sends one to tell A of new caps, #231) adds nothing to the timeline.
    let repeated = before == Some(state) && view.status_message == text;
    if let Some(t) = text.as_ref().filter(|_| !repeated) {
        // B's text either way: its agent's question, or its connector's
        // status line. Never the app's own (#144).
        let speaker = if state == TaskState::InputRequired {
            Speaker::Agent
        } else {
            Speaker::Peer
        };
        push_unique(view, speaker, t.clone());
    }
    view.status_message = text;
}

/// The task reason in a JSON-RPC error's `data` from B: its `code`, else
/// the `reason` B mirrors for one release (#399, #891). A `code` that is
/// not a string is no code, so `reason` is read.
fn rpc_error_reason(data: Option<&Value>) -> Option<String> {
    let d = data?;
    crate::model::reason::sent_field(d.get("code"), d.get("reason")).map(str::to_owned)
}

/// `reason_params` of an A-local `request_refused` (ui-contract.md §
/// 2.5.1): B's JSON-RPC code, and the task reason B gave in
/// `error.data` (`code` first, else `reason`, #399) as `cause`, or null. `cause` is B's text, so it is
/// kept only when it is a code A may take from B (`snake_case`, at most 64
/// bytes, not one only A's app sets): the front end looks it up, never
/// shows it.
fn refused_params(f: &RpcFailure) -> Map<String, Value> {
    let cause = f.reason.as_deref().and_then(crate::model::reason::from_b);
    let mut params = Map::new();
    params.insert("rpc_code".into(), json!(f.code));
    params.insert("cause".into(), json!(cause));
    params
}

/// Record the `reason_params` that come from `grant` (the one A holds), only
/// in the change that sets the reason (`before` is the reason before it):
/// so they are that moment's grant's, and a task stored before #386 keeps
/// `{}` rather than taking a later grant's terms.
fn note_grant_params(
    view: &mut TaskView,
    before: Option<&str>,
    grant: Option<&Grant>,
    revoked_terms: &HashMap<String, crate::cards::InstanceTerms>,
) {
    if view.reason.as_deref() != before
        && view.reason_params.is_empty()
        && let Some(g) = grant
    {
        view.reason_params = grant_reason_params(view, g);
        if let Some(at) = revoke_kept_until(view, g, revoked_terms) {
            view.reason_params.insert("kept_until".into(), json!(at));
        }
    }
}

/// The cards A holds for `peer`'s `grant`, by agent ID, as
/// [`crate::cards::InstanceTerms`]: only once the grant is revoked (empty
/// otherwise).
fn revoked_terms(
    store: &Store,
    peer: &DeviceId,
    grant: Option<&Grant>,
) -> HashMap<String, crate::cards::InstanceTerms> {
    let Some(g) = grant.filter(|g| g.status == GrantStatus::Revoked) else {
        return HashMap::new();
    };
    let prefix = card_prefix(peer, g.grant_id.as_str());
    store
        .meta_prefixed(&prefix)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(k, v)| {
            let card = serde_json::from_str::<Value>(&v)
                .ok()
                .filter(Value::is_object)?;
            Some((
                k[prefix.len()..].to_owned(),
                crate::cards::instance_terms(&card),
            ))
        })
        .collect()
}

/// For a Mode 1 or 2 task that ended `grant_revoked` under a revoked
/// grant: until when B says it keeps A's copy of the agent (instances.md
/// § 6.1): the revoke (the revoked revision's `issued_at`) plus the card's
/// `after_revoke_days`, when that is above 0 on a `per_requester` card.
/// `None` otherwise: the copy is deleted once the tasks drain, or A
/// doesn't know.
fn revoke_kept_until(
    view: &TaskView,
    grant: &Grant,
    terms: &HashMap<String, crate::cards::InstanceTerms>,
) -> Option<String> {
    if view.reason.as_deref() != Some(crate::model::reason::GRANT_REVOKED)
        || grant.status != GrantStatus::Revoked
        || !matches!(view.mode, 1 | 2)
        // Only a task A recorded as sent under this grant (one sent
        // before A recorded it gets no date, as in the backfill).
        || view.grant_id.as_deref() != Some(grant.grant_id.as_str())
    {
        return None;
    }
    let t = terms.get(&view.agent_name)?;
    let days = t
        .retention
        .filter(|_| t.isolation == crate::model::Isolation::PerRequester)?
        .after_revoke_days;
    (days > 0)
        .then(|| crate::cards::plus_days(grant.issued_at, days))
        .flatten()
}

/// `reason_params` that come from the grant A holds (ui-contract.md §
/// 2.5.1), for a reason that has some: B sends only the reason. Empty for
/// any other reason, or when the grant doesn't say.
fn grant_reason_params(view: &TaskView, grant: &Grant) -> Map<String, Value> {
    use crate::model::reason as r;
    let mut params = Map::new();
    match view.reason.as_deref() {
        Some(r::CAPS_EXCEED_GRANT) => {
            let Some(agent) = grant.agent(&view.agent_name) else {
                return params;
            };
            let max = agent.max_caps(&grant.caps);
            let asked = &view.caps;
            // The first field that exceeds, in the order B checks them.
            let Some(field) = asked.exceeding(&max).first().copied() else {
                return params;
            };
            let (value, limit) = match field {
                "spend_usd" => (
                    asked
                        .spend_usd
                        .as_ref()
                        .and_then(|u| serde_json::to_value(u).ok()),
                    max.spend_usd
                        .as_ref()
                        .and_then(|u| serde_json::to_value(u).ok()),
                ),
                "wall_clock_s" => (
                    asked.wall_clock_s.map(Value::from),
                    max.wall_clock_s.map(Value::from),
                ),
                _ => (asked.turns.map(Value::from), max.turns.map(Value::from)),
            };
            if let (Some(value), Some(limit)) = (value, limit) {
                params.insert("field".into(), json!(field));
                params.insert("value".into(), value);
                params.insert("limit".into(), limit);
            }
        }
        Some(r::APPROVAL_TIMEOUT) => {
            params.insert("approval_s".into(), json!(grant.timeouts.approval_s));
        }
        Some(r::INPUT_TIMEOUT) => {
            params.insert("input_s".into(), json!(grant.timeouts.input_s));
        }
        Some(r::CONCURRENCY_LIMIT) => {
            params.insert("concurrent_tasks".into(), json!(grant.concurrent_tasks));
        }
        Some(r::GRANT_EXPIRED) => {
            if let Some(at) = grant
                .expires_at
                .as_ref()
                .and_then(|t| u64::try_from(t.unix_millis()).ok())
            {
                params.insert("expired_at".into(), json!(crate::clock::rfc3339(at)));
            }
        }
        _ => {}
    }
    params
}

/// The reason A records for B's `reason` on a change to `state`, and for
/// `peer_unpaired` / `peer_key_rotated` who did it (`reason_params.by`).
///
/// A reason only A's app sets means something else on B
/// (errors.md § Task reasons). B ends a task `CANCELED` with
/// `peer_unpaired` when A unpaired it (B received A's `pair.remove`), and
/// with `peer_key_rotated` when A rotated its device key: so A records
/// them as its own doing, `by: "self"`, which never reads as B's safety
/// code having changed (that is A's own `by: "peer"`, when B rotated).
/// B's `provider_key_rotated` on `CANCELED` is B's own key change (#279):
/// recorded as B's doing, `by: "peer"`, like A's own record of it.
/// Any other A-only code, the same codes on another state, and anything
/// not shaped like a code are no reason: the generic outcome of the state.
fn reason_from_b(state: TaskState, sent: Option<&str>) -> (Option<String>, Option<&'static str>) {
    use crate::model::reason as r;
    match sent {
        Some(code @ (r::PEER_UNPAIRED | r::PEER_KEY_ROTATED)) if state == TaskState::Canceled => {
            (Some(code.to_owned()), Some("self"))
        }
        Some(code @ r::PROVIDER_KEY_ROTATED) if state == TaskState::Canceled => {
            (Some(code.to_owned()), Some("peer"))
        }
        Some(code) => (r::from_b(code).map(str::to_owned), None),
        None => (None, None),
    }
}

/// Add a timeline line unless it repeats the last one (a response or
/// event processed again after a redelivery).
fn push_unique(view: &mut TaskView, speaker: Speaker, text: String) {
    let text = crate::bounds::clipped(text, crate::bounds::MAX_TEXT_BYTES);
    if view
        .timeline
        .last()
        .is_some_and(|e| e.speaker == speaker && e.text == text)
    {
        return;
    }
    view.timeline.push(TimelineEntry {
        at: crate::clock::rfc3339(now_ms()),
        speaker,
        text,
    });
}

/// An attempt A holds that B may name in an older task's
/// `resubmitted_as`: its B task ID, and the local ID of the attempt it
/// resubmits (its `resubmit_of`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct HeldAttempt {
    task_id: String,
    resubmit_of: String,
}

/// The attempts A holds from `peer` that `ch` names in `resubmitted_as`
/// ([`note_resubmitted`]): not one B rejected or never got (the #139
/// rule of [`resubmit::relink_predecessor`]), so B can't mark a task
/// resubmitted by naming an attempt that never ran. `tasks` gives the
/// tasks of a conversation (the named attempt is in the event's own); it
/// is called only when the change names one.
fn held_attempts(
    ch: Option<&Change>,
    peer: &DeviceId,
    tasks: impl FnOnce(&str) -> Vec<TaskView>,
) -> Vec<HeldAttempt> {
    let (fields, context) = match ch {
        Some(Change::Event(ev)) => match ev.as_ref() {
            StreamResponse::Task(t) => (ext(t.metadata.as_ref()), t.context_id.clone()),
            StreamResponse::StatusUpdate(s) => (ext(s.metadata.as_ref()), s.context_id.clone()),
            _ => return Vec::new(),
        },
        Some(Change::Response {
            result: Some(r), ..
        }) => {
            let task = r.get("task").unwrap_or(r);
            let fields = task
                .get("metadata")
                .and_then(|m| m.get(TASK_EXTENSION))
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let context = task
                .get("contextId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            (fields, context)
        }
        _ => return Vec::new(),
    };
    let Some(named) = fields.get("resubmitted_as").and_then(Value::as_str) else {
        return Vec::new();
    };
    tasks(&context)
        .iter()
        .filter(|t| {
            t.task_id.as_deref() == Some(named)
                && Requester::task_peer(t).ok().as_ref() == Some(peer)
                && !resubmit::rejected(t)
                && !resubmit::undelivered(t)
        })
        .filter_map(|t| {
            Some(HeldAttempt {
                task_id: named.to_owned(),
                resubmit_of: t.resubmit_of.clone()?,
            })
        })
        .collect()
}

/// B's connector resubmitted the task (by itself, or for A), or withdrew
/// the offer to resubmit it (its wall-clock time ran out, #231): also on
/// an event that can't change its state any more. `resubmitted_as` counts
/// only on a task that has ended, and only when it names an attempt A
/// holds that resubmits this task (`held`): B can't mark a task A could
/// still resubmit for an attempt A never sees. (Until A holds it, storing
/// the new attempt marks this one, [`resubmit::relink_predecessor`].)
fn note_resubmitted(view: &mut TaskView, fields: &Map<String, Value>, held: &[HeldAttempt]) {
    if view.state.is_some_and(TaskState::is_terminal)
        && let Some(named) = fields.get("resubmitted_as").and_then(Value::as_str)
        && held
            .iter()
            .any(|h| h.task_id == named && h.resubmit_of == view.local_id)
    {
        view.resubmitted = true;
    }
    if fields.get("resubmittable").and_then(Value::as_bool) == Some(false) {
        view.resubmittable = Some(false);
    }
}

/// B's connector moved the task's conversation to a fresh runtime context
/// (`context_restarted: true`): sticky, never cleared by a later event.
fn note_context_restarted(view: &mut TaskView, fields: &Map<String, Value>) {
    if fields.get("context_restarted").and_then(Value::as_bool) == Some(true) {
        view.context_restarted = true;
    }
}

/// Whether the Batonly metadata `fields` are a heartbeat's (`beat`, a
/// whole number, #408).
fn is_beat(fields: &Map<String, Value>) -> bool {
    fields.get("beat").is_some_and(Value::is_u64)
}

/// A heartbeat stamped `at` by B arrived: the task's turn ran then. Never
/// later than A's clock, and never moves back.
fn note_sign_of_life(view: &mut TaskView, at: Option<Timestamp>) {
    let now = now_ms();
    let at = at
        .map(Timestamp::unix_millis)
        .and_then(|ms| u64::try_from(ms).ok())
        .map_or(now, |ms| ms.min(now));
    let before = view
        .last_sign_of_life_at
        .as_deref()
        .and_then(|s| s.parse::<Timestamp>().ok())
        .and_then(|t| u64::try_from(t.unix_millis()).ok());
    if before.is_none_or(|b| at > b) {
        view.last_sign_of_life_at = Some(crate::clock::rfc3339(at));
    }
}

/// B's connector saw the lost turn of this ended task end (`turn_ended:
/// true`, #408): B's agent no longer may run it, so A no longer waits for
/// it. Only on an ended task; sticky.
fn note_turn_ended(view: &mut TaskView, fields: &Map<String, Value>) {
    if fields.get("turn_ended").and_then(Value::as_bool) == Some(true)
        && view.state.is_some_and(TaskState::is_terminal)
    {
        view.turn_ended = true;
    }
    if view.turn_ended && view.runtime_may_continue == Some(true) {
        view.runtime_may_continue = Some(false);
    }
}

/// B admitted the task as one of its free tasks (`starter: {used, of}`,
/// starter-tasks.md § 3.4): "free task `used` of `of`", `used` counting
/// this task. The first valid value is kept; a later one never changes
/// it. Not valid, so the task is not a starter task: a `starter` that
/// isn't an object of two whole numbers, `of` above 100 (the most a grant
/// carries), `used` 0 or above `of`.
fn note_starter(view: &mut TaskView, fields: &Map<String, Value>) {
    if view.starter.is_some() {
        return;
    }
    let Some(s) = fields.get("starter").and_then(Value::as_object) else {
        return;
    };
    let count = |key: &str| {
        s.get(key)
            .and_then(Value::as_u64)
            .filter(|n| *n <= batonly_core::grant::AgentStarter::MAX_TASKS)
            .and_then(|n| u32::try_from(n).ok())
    };
    if let (Some(used), Some(of)) = (count("used"), count("of"))
        && (1..=of).contains(&used)
    {
        view.starter = Some(crate::model::TaskStarter { used, of });
    }
}

/// Apply a status event. `Some`: a heartbeat on a task already `WORKING`
/// or ended, fully handled (whether anything changed); `None`: applied, the
/// common tail of [`apply_with`] follows.
fn apply_status(
    view: &mut TaskView,
    s: &batonly_core::a2a::TaskStatusUpdateEvent,
    effect: EventEffect,
    held: &[HeldAttempt],
) -> Option<bool> {
    let fields = ext(s.metadata.as_ref());
    let state = model_state(s.status.state);
    // A heartbeat (#408): only when A last heard the turn runs. It repeats
    // `WORKING` with no message, so on a task already `WORKING` it leaves
    // the status line and the time A last heard of a change alone; after
    // the task ended it says nothing.
    if is_beat(&fields) {
        if view.state.is_some_and(TaskState::is_terminal) {
            return Some(false);
        }
        note_sign_of_life(view, s.status.timestamp);
        if view.state == Some(TaskState::Working) && state == Some(TaskState::Working) {
            view.touch();
            return Some(true);
        }
    }
    note_context_restarted(view, &fields);
    note_starter(view, &fields);
    note_caps_and_start(view, state, &fields, s.status.timestamp);
    if effect == EventEffect::State
        && let Some(st) = state
    {
        set_state(view, st, &fields, s.status.message.as_ref());
    }
    note_resubmitted(view, &fields, held);
    // After the state: the event that says so repeats the ended state with
    // `runtime_may_continue` too.
    note_turn_ended(view, &fields);
    None
}

fn apply_task(view: &mut TaskView, t: &Task, effect: EventEffect, held: &[HeldAttempt]) {
    if view.task_id.is_none() {
        view.task_id = Some(t.id.clone());
    }
    add_artifacts(view, &t.artifacts);
    let fields = ext(t.metadata.as_ref());
    note_context_restarted(view, &fields);
    note_starter(view, &fields);
    let state = model_state(t.status.state);
    // Before the state: a state that can't change any more still takes
    // B's caps and start, from an event that arrived late too.
    note_caps_and_start(view, state, &fields, t.status.timestamp);
    if effect == EventEffect::State
        && let Some(s) = state
    {
        set_state(view, s, &fields, t.status.message.as_ref());
    }
    if let Some(s) = state {
        fill_final_message(view, s, t.status.message.as_ref());
    }
    // After the state: `resubmitted_as` counts on an ended task only.
    note_resubmitted(view, &fields, held);
    note_turn_ended(view, &fields);
}

/// Apply a change; false when nothing changed. B's `resubmitted_as` is
/// not taken ([`apply_with`] with the attempts A holds does).
#[cfg(test)]
fn apply(view: &mut TaskView, ch: Change, effect: EventEffect) -> bool {
    apply_with(view, ch, effect, &[])
}

/// Apply a change, with `held` the attempts A holds that it names in
/// `resubmitted_as` ([`held_attempts`]); false when nothing changed.
fn apply_with(view: &mut TaskView, ch: Change, effect: EventEffect, held: &[HeldAttempt]) -> bool {
    match ch {
        Change::Usage(u) => {
            // Cumulative: the highest seq wins.
            if view.usage.as_ref().is_some_and(|h| h.seq >= u.seq) {
                return false;
            }
            // Whose key paid must fit the task's mode: A's key only in a
            // mode A pays for, B's only in one it doesn't (Mode 1). A
            // record that doesn't fit is not taken, so B's spend never
            // shows as A's, nor A's figure is replaced by B's.
            if !payer_fits(u.payer, view.mode) {
                batonly_core::elog!(
                    "batonly: a usage record whose payer doesn't fit the task's mode {}, not taken",
                    view.mode
                );
                return false;
            }
            view.usage = Some(u);
        }
        Change::Response {
            method,
            result,
            error,
        } => {
            if let Some(f) = error {
                let detail = match &f.reason {
                    Some(r) => format!("{} ({r})", f.message),
                    None => f.message.clone(),
                };
                if method == "SendMessage" && view.state.is_none() {
                    // No task exists on B. These outcomes are A-local
                    // (like `undelivered`), not states B sent.
                    view.delivery = DeliveryState::Acked;
                    if f.code == batonly_core::a2a::codes::INTERNAL_ERROR {
                        // A fault on B's side: A may send it again.
                        view.set_reason(
                            Some(crate::model::reason::CONNECTOR_FAULT.into()),
                            Map::new(),
                        );
                        view.resubmittable = Some(true);
                        view.status_message =
                            Some(format!("B's connector could not take it: {detail}"));
                    } else {
                        view.state = Some(TaskState::Rejected);
                        view.set_reason(
                            Some(crate::model::reason::REQUEST_REFUSED.into()),
                            refused_params(&f),
                        );
                        view.status_message = Some(format!("B refused the request: {detail}"));
                    }
                } else if method == "GetTask" {
                    // B could not send the task again (connector-NEW-2):
                    // say what is missing rather than show an empty result.
                    let text =
                        if view.state == Some(TaskState::Completed) && view.artifacts.is_empty() {
                            format!("The result of this task could not be fetched from B: {detail}")
                        } else {
                            format!("This task could not be read again from B: {detail}")
                        };
                    push_unique(view, Speaker::Peer, text);
                } else {
                    push_unique(view, Speaker::Peer, format!("{method}: {}", f.message));
                }
            } else if let Some(r) = result {
                // SendMessage answers {"task": …}; GetTask and CancelTask the task.
                let task = r.get("task").cloned().unwrap_or(r);
                if let Ok(t) = serde_json::from_value::<Task>(task) {
                    // About another task than the one B named for this
                    // one: not taken. `receive` drops such an answer before
                    // it gets here, result files and all; this holds for
                    // the task as stored in the transaction.
                    if view.task_id.as_ref().is_some_and(|id| id != &t.id) {
                        return false;
                    }
                    // A response is newer than the request it answers.
                    apply_task(view, &t, effect, held);
                }
            }
        }
        Change::Event(ev) => match *ev {
            StreamResponse::Task(t) => apply_task(view, &t, effect, held),
            StreamResponse::StatusUpdate(s) => {
                if let Some(changed) = apply_status(view, &s, effect, held) {
                    return changed;
                }
            }
            StreamResponse::ArtifactUpdate(a) => {
                add_artifacts(view, std::slice::from_ref(&a.artifact));
            }
            StreamResponse::Message(m) => view.timeline.push(TimelineEntry {
                at: crate::clock::rfc3339(now_ms()),
                speaker: Speaker::Agent,
                text: text_of(&m),
            }),
        },
    }
    // Within what one task may make A store: what B sent past it is cut
    // or dropped, and `trimmed` says so.
    crate::bounds::bound_view(view);
    // When A last heard of the task: the inbox shows it, and the waits
    // after a task ended (B's own resubmission, a turn B couldn't stop)
    // count from it (#250).
    view.updated_at = crate::clock::rfc3339(now_ms());
    view.touch();
    true
}

/// The plain-chat policy is `never`: the skill A picks for a task naming
/// none ([`default_skill`]), or `plain_chat_not_allowed` (A-local, not a wire
/// code) when none fits (#444).
fn pick_or_refuse_plain_chat(agent: &batonly_core::grant::AgentGrant) -> Result<Option<String>> {
    if let Some(k) = default_skill(&agent.skills) {
        return Ok(Some(k));
    }
    let mut params = Map::new();
    params.insert("field".into(), Value::from("skill_id"));
    Err(RequesterError::Coded {
        code: PLAIN_CHAT_NOT_ALLOWED,
        params,
        message: format!(
            "agent {} doesn't take plain questions: choose a skill with --skill",
            agent.agent_id
        ),
    })
}

/// The skill A picks for a task that names none, when the plain-chat policy
/// is `never` (#444): the agent's only `auto` skill; with no `auto` skill,
/// its only `ask` skill, so a grant that asks B for every listed skill (the
/// default since #391) still has a task to ask about; else none.
fn default_skill(skills: &BTreeMap<String, SkillPolicy>) -> Option<String> {
    let only = |want: SkillPolicy| {
        let mut it = skills.iter().filter(|(_, p)| **p == want).map(|(k, _)| k);
        match (it.next(), it.next()) {
            (Some(one), None) => Some(one.clone()),
            _ => None,
        }
    };
    if skills.values().any(|p| *p == SkillPolicy::Auto) {
        only(SkillPolicy::Auto)
    } else {
        only(SkillPolicy::Ask)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// B's JSON-RPC error carries the task reason as `code` (and, for one
    /// release, `reason`): A reads `code` first, else `reason`, and a
    /// `code` that is not a string is no code (#399, #891).
    #[test]
    fn an_rpc_errors_reason_is_read_from_code_first_then_reason() {
        let read = |d: Value| rpc_error_reason(Some(&d));
        assert_eq!(
            read(json!({"code": "new", "reason": "old"})).as_deref(),
            Some("new")
        );
        assert_eq!(read(json!({"code": "only"})).as_deref(), Some("only"));
        assert_eq!(read(json!({"reason": "old"})).as_deref(), Some("old"));
        assert_eq!(
            read(json!({"code": 7, "reason": "old"})).as_deref(),
            Some("old")
        );
        assert_eq!(
            read(json!({"code": null, "reason": "old"})).as_deref(),
            Some("old")
        );
        // A string code is taken as it is; `reason` is not read in its place.
        assert_eq!(
            read(json!({"code": "Not a code", "reason": "old"})).as_deref(),
            Some("Not a code")
        );
        let refused = |d: Value| {
            refused_params(&RpcFailure {
                code: -32602,
                message: String::new(),
                reason: rpc_error_reason(Some(&d)),
            })["cause"]
                .clone()
        };
        assert_eq!(
            refused(json!({"code": "busy", "reason": "old"})),
            json!("busy")
        );
        assert_eq!(refused(json!({"code": 7, "reason": "old"})), json!("old"));
        assert_eq!(
            refused(json!({"code": "Not a code", "reason": "old"})),
            json!(null)
        );
        assert_eq!(read(json!({})), None);
        assert_eq!(rpc_error_reason(None), None);
    }

    /// A second opening of A's side of one data directory is refused, and
    /// the refusal names what holds it, so the user knows what to quit.
    #[test]
    fn a_second_opening_names_what_holds_the_data_directory() {
        let dir = tempfile::tempdir().unwrap();
        let app = Requester::open_as(dir.path(), Holder::DesktopApp).unwrap();
        let e = Requester::open(dir.path()).err().unwrap().to_string();
        assert!(e.contains("the Batonly desktop app"), "{e}");
        assert!(e.contains("quit the app first"), "{e}");
        drop(app);
        let cli = Requester::open(dir.path()).unwrap();
        let e = Requester::open(dir.path()).err().unwrap().to_string();
        assert!(e.contains("another `batonly` command"), "{e}");
        drop(cli);
        // The host runs until it is stopped: nobody is told to wait for it.
        let host = Requester::open_as(dir.path(), Holder::Host).unwrap();
        let e = Requester::open(dir.path()).err().unwrap().to_string();
        assert_eq!(
            e,
            "`batonly task host` is using this data directory; stop it first (its `quit` command, or close its input), then run this again"
        );
        drop(host);
        // Not known: both are named.
        let held = Requester::open(dir.path()).unwrap();
        std::fs::write(dir.path().join("requester.holder"), "?").unwrap();
        let e = Requester::open(dir.path()).err().unwrap().to_string();
        assert!(
            e.contains("desktop app") && e.contains("`batonly` command"),
            "{e}"
        );
        drop(held);
    }

    thread_local! {
        /// How far this thread's requester clock runs ahead.
        pub(crate) static CLOCK_AHEAD_MS: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
    }

    /// Move this thread's requester clock ahead by `ms`.
    pub(crate) fn advance_clock(ms: i64) {
        CLOCK_AHEAD_MS.with(|c| c.set(c.get() + ms));
    }

    /// #444: with plain chat `never`, the agent's only `auto` skill (else
    /// its only `ask` skill) is picked; with none, A refuses locally with
    /// its own code.
    #[test]
    fn a_skill_is_picked_only_when_plain_chat_is_never() {
        use SkillPolicy::{Ask, Auto, Never};
        let mut a = test_agent(Some(Never), Ask);
        a.skills.insert("summarise".into(), Auto);
        a.skills.insert("send-email".into(), Ask);
        assert_eq!(
            pick_or_refuse_plain_chat(&a).unwrap().as_deref(),
            Some("summarise")
        );
        // No skill fits: two `auto` skills.
        a.skills.insert("tone".into(), Auto);
        match pick_or_refuse_plain_chat(&a) {
            Err(RequesterError::Coded {
                code,
                params,
                message,
            }) => {
                assert_eq!(code, PLAIN_CHAT_NOT_ALLOWED);
                assert_eq!(params["field"], "skill_id");
                assert!(message.contains("choose a skill"), "{message}");
            }
            other => panic!("{other:?}"),
        }
        // None listed at all.
        let none = test_agent(Some(Never), Never);
        assert!(matches!(
            pick_or_refuse_plain_chat(&none),
            Err(RequesterError::Coded {
                code: "plain_chat_not_allowed",
                ..
            })
        ));
    }

    fn test_agent(
        plain_chat: Option<SkillPolicy>,
        default: SkillPolicy,
    ) -> batonly_core::grant::AgentGrant {
        let mut a = serde_json::json!({
            "agent_id": "research", "skills": {},
            "default_skill_policy": default, "modes": [1], "default_mode": 1,
        });
        if let Some(p) = plain_chat {
            a["plain_chat"] = serde_json::to_value(p).unwrap();
        }
        serde_json::from_value(a).unwrap()
    }

    #[test]
    fn a_task_naming_no_skill_takes_the_only_auto_else_the_only_ask_skill() {
        use SkillPolicy::{Ask, Auto, Never};
        let m = |v: &[(&str, SkillPolicy)]| -> BTreeMap<String, SkillPolicy> {
            v.iter().map(|(k, p)| ((*k).to_owned(), *p)).collect()
        };
        let pick = |v: &[(&str, SkillPolicy)]| default_skill(&m(v));
        assert_eq!(pick(&[("a", Auto), ("b", Ask)]), Some("a".into()));
        // #391: a grant that asks B for its one skill still sends it.
        assert_eq!(pick(&[("general", Ask)]), Some("general".into()));
        assert_eq!(pick(&[("a", Ask), ("b", Never)]), Some("a".into()));
        // Ambiguous, or nothing usable: none (the grant's default applies).
        assert_eq!(pick(&[("a", Auto), ("b", Auto)]), None);
        assert_eq!(pick(&[("a", Auto), ("b", Auto), ("c", Ask)]), None);
        assert_eq!(pick(&[("a", Ask), ("b", Ask)]), None);
        assert_eq!(pick(&[("a", Never)]), None);
        assert_eq!(pick(&[]), None);
    }

    /// #444: B's `plain_chat_denied` is the reason A shows as its own
    /// `plain_chat_not_allowed`, whatever state it came with.
    #[test]
    fn bs_plain_chat_denied_is_shown_as_plain_chat_not_allowed() {
        assert_eq!(
            reason_from_b(TaskState::Rejected, Some("plain_chat_denied")),
            (Some("plain_chat_not_allowed".into()), None)
        );
    }

    /// #139: the relay's expiry notice was wrong; B fetched A's
    /// resubmission and runs it. Through the real receive path (the effect
    /// the store works out, then `apply`): B's WORKING response sets the
    /// attempt's state over the A-local `undelivered`, and marks the old task
    /// resubmitted again, so A can't send a second attempt; B's COMPLETED
    /// keeps it so. A local view still can't revive an undelivered row.
    #[test]
    fn a_false_expiry_then_b_runs_it_marks_the_old_task_again() {
        use crate::store::{EventEffect, Store};
        let store = Store::open_in_memory().unwrap();
        let mut old = view();
        old.local_id = "old".into();
        old.task_id = Some("b-old".into());
        old.state = Some(TaskState::Failed);
        old.resubmittable = Some(true);
        old.resubmitted = true;
        old.touch();
        store.put_task(&old).unwrap();
        let mut r1 = view();
        r1.local_id = "r1".into();
        r1.resubmit_of = Some("old".into());
        r1.touch();
        store.put_task(&r1).unwrap();
        // `expired`, as it does it.
        r1.delivery = DeliveryState::Expired;
        r1.reason = Some(crate::model::reason::UNDELIVERED.into());
        r1.touch();
        assert!(
            store
                .put_task_linked(&r1, &resubmit::relink_predecessor)
                .unwrap()
        );
        assert!(!store.task("old").unwrap().unwrap().resubmitted, "reopened");

        let task = |state: &str| {
            json!({"task": {"id": "b-r1", "contextId": "c", "status": {"state": state},
                "metadata": {TASK_EXTENSION: {"resubmit_of": "b-old", "attempt": 2}}}})
        };
        let recv = |seq: u64, ch: Change| {
            let mut eff = None;
            let r = store
                .receive_linked(
                    "p",
                    seq,
                    1,
                    None,
                    &[],
                    Some("r1"),
                    |_, effect, cur| {
                        eff = Some(effect);
                        let mut v = cur?;
                        if !apply(&mut v, ch, effect) {
                            return None;
                        }
                        v.touch();
                        Some(v)
                    },
                    Some(&resubmit::relink_predecessor),
                )
                .unwrap()
                .unwrap();
            (eff, r.stored)
        };
        let working = Change::Response {
            method: "SendMessage".into(),
            result: Some(task("TASK_STATE_WORKING")),
            error: None,
        };
        assert_eq!(recv(1, working), (Some(EventEffect::State), true));
        let r = store.task("r1").unwrap().unwrap();
        assert_eq!(r.state, Some(TaskState::Working));
        assert_eq!(r.task_id.as_deref(), Some("b-r1"));
        assert_eq!(r.reason, None);
        assert_eq!(r.delivery, DeliveryState::Acked);
        assert!(!resubmit::undelivered(&r), "B named it");
        assert!(
            store
                .open_tasks()
                .unwrap()
                .iter()
                .any(|t| t.local_id == "r1"),
            "reconciled again on start"
        );
        let o = store.task("old").unwrap().unwrap();
        assert!(o.resubmitted, "an attempt B runs links it again");
        assert!(!Requester::may_resubmit(&o, std::slice::from_ref(&r)));

        let done = Change::Response {
            method: "GetTask".into(),
            result: Some(task("TASK_STATE_COMPLETED")),
            error: None,
        };
        assert_eq!(recv(2, done), (Some(EventEffect::State), true));
        let r = store.task("r1").unwrap().unwrap();
        let o = store.task("old").unwrap().unwrap();
        assert_eq!(r.state, Some(TaskState::Completed));
        assert!(o.resubmitted);
        assert!(!Requester::may_resubmit(&o, std::slice::from_ref(&r)));

        // A's own undelivered row, with no word from B, stays final.
        let mut lone = view();
        lone.local_id = "lone".into();
        lone.delivery = DeliveryState::Expired;
        lone.reason = Some(crate::model::reason::UNDELIVERED.into());
        lone.touch();
        store.put_task(&lone).unwrap();
        let mut local = lone.clone();
        local.reason = None;
        local.delivery = DeliveryState::Sending;
        local.touch();
        assert!(!store.put_task(&local).unwrap());
    }

    /// connector-NEW-2: a `GetTask` B could not answer says plainly that the
    /// result is missing, rather than leaving an empty completed task.
    #[test]
    fn a_refetch_b_could_not_answer_says_the_result_is_missing() {
        let failed = || Change::Response {
            method: "GetTask".into(),
            result: None,
            error: Some(RpcFailure {
                code: batonly_core::a2a::codes::INTERNAL_ERROR,
                message: "the response could not be sent".into(),
                reason: None,
            }),
        };
        let mut v = view();
        v.state = Some(TaskState::Completed);
        assert!(apply(&mut v, failed(), EventEffect::State));
        assert_eq!(
            v.timeline.last().unwrap().text,
            "The result of this task could not be fetched from B: the response could not be sent"
        );
        let mut v = view();
        v.state = Some(TaskState::Working);
        assert!(apply(&mut v, failed(), EventEffect::State));
        assert_eq!(
            v.timeline.last().unwrap().text,
            "This task could not be read again from B: the response could not be sent"
        );
    }

    #[test]
    fn an_interrupted_task_keeps_whether_bs_agent_may_still_finish_it() {
        let mut v = view();
        let fields: Map<String, Value> = serde_json::from_value(json!({
            "reason": "interrupted",
            "resubmittable": true,
            "runtime_may_continue": true,
        }))
        .unwrap();
        set_state(&mut v, TaskState::Failed, &fields, None);
        assert_eq!(v.runtime_may_continue, Some(true));
        let mut w = view();
        let fields: Map<String, Value> =
            serde_json::from_value(json!({"reason": "interrupted", "resubmittable": true}))
                .unwrap();
        set_state(&mut w, TaskState::Failed, &fields, None);
        assert_eq!(w.runtime_may_continue, None);
    }

    #[test]
    fn a_follow_up_needs_the_same_peer_and_agent_an_ended_task_and_a_quiet_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let mut req = Requester::open(dir.path()).unwrap();
        let peer = req.device_id().clone();
        req.pin_in_memory(&peer);
        let put = |id: &str, ctx: &str, state: Option<TaskState>| {
            let mut v = view();
            v.local_id = id.into();
            v.context_id = ctx.into();
            v.agent_key = format!("{peer}/a");
            v.agent_name = "a".into();
            v.state = state;
            req.store.put_task(&v).unwrap();
        };
        put("done", "c1", Some(TaskState::Completed));
        assert_eq!(
            req.follow_up_context(&peer, "a", "done", false).unwrap(),
            "c1"
        );
        let refused = |id: &str, agent: &str| {
            req.follow_up_context(&peer, agent, id, false)
                .unwrap_err()
                .to_string()
        };
        assert!(refused("done", "b").contains("same device and agent"));
        assert!(refused("nope", "a").contains("no such task"));
        put("asks", "c2", Some(TaskState::InputRequired));
        assert!(refused("asks", "a").contains("answer it instead"));
        put("runs", "c3", Some(TaskState::Working));
        assert!(refused("runs", "a").contains("hasn't ended"));
        put("unsent", "c4", None);
        assert!(refused("unsent", "a").contains("hasn't ended"));
        // Another task still open in the same conversation.
        put("next", "c1", Some(TaskState::Working));
        assert!(refused("done", "a").contains("another task in this conversation"));
        // A task in the conversation that can still be sent again.
        put("ok", "c5", Some(TaskState::Completed));
        let mut attempt = view();
        attempt.local_id = "again".into();
        attempt.context_id = "c5".into();
        attempt.agent_key = format!("{peer}/a");
        attempt.agent_name = "a".into();
        attempt.state = Some(TaskState::Failed);
        attempt.reason = Some("interrupted".into());
        attempt.task_id = Some("t-again".into());
        attempt.resubmittable = Some(true);
        req.store.put_task(&attempt).unwrap();
        // Allowed: the attempt's resubmission is what gets refused then.
        assert_eq!(
            req.follow_up_context(&peer, "a", "ok", false).unwrap(),
            "c5"
        );
        // A canceled turn B couldn't stop: only with --even-if-running.
        let mut canceled = view();
        canceled.local_id = "stopped".into();
        canceled.context_id = "c6".into();
        canceled.agent_key = format!("{peer}/a");
        canceled.agent_name = "a".into();
        canceled.state = Some(TaskState::Canceled);
        canceled.reason = Some("canceled_by_requester".into());
        canceled.runtime_may_continue = Some(true);
        canceled.updated_at = Timestamp::now().to_string();
        req.store.put_task(&canceled).unwrap();
        assert!(refused("stopped", "a").contains("--even-if-running"));
        assert_eq!(
            req.follow_up_context(&peer, "a", "stopped", true).unwrap(),
            "c6"
        );
        // Long after, or a stop whose turn can't go on: no longer refused.
        canceled.updated_at = "2020-01-01T00:00:00Z".into();
        canceled.version += 1;
        req.store.put_task(&canceled).unwrap();
        assert_eq!(
            req.follow_up_context(&peer, "a", "stopped", false).unwrap(),
            "c6"
        );
        canceled.updated_at = Timestamp::now().to_string();
        canceled.state = Some(TaskState::Failed);
        canceled.reason = Some("cap_spend".into());
        canceled.version += 1;
        req.store.put_task(&canceled).unwrap();
        assert_eq!(
            req.follow_up_context(&peer, "a", "stopped", false).unwrap(),
            "c6"
        );
        // Once a follow-up went out, the attempt before it is not resubmitted
        // into the conversation after it.
        let mut later = view();
        later.local_id = "later".into();
        later.context_id = "c5".into();
        later.agent_key = format!("{peer}/a");
        later.agent_name = "a".into();
        later.state = Some(TaskState::Completed);
        later.created_at = "2099-01-01T00:00:00Z".into();
        req.store.put_task(&later).unwrap();
        let err = req.resubmit_check("again").unwrap_err().to_string();
        assert!(err.contains("went on with a follow-up"), "{err}");
    }

    /// #182: a completed reply that ends with a question invites a
    /// follow-up; the last text result counts, else the agent's last line.
    #[test]
    fn a_completed_reply_ending_with_a_question_is_noticed() {
        let art = |text: &str| Artifact {
            name: "reply".into(),
            media_type: "text/plain".into(),
            text: Some(text.into()),
            local_path: None,
            size: 0,
            renamed: false,
            unavailable: false,
        };
        let mut v = view();
        v.artifacts = vec![art("Done.\n\nWhich year do you want next?")];
        assert!(!v.ended_with_question(), "not ended yet");
        v.state = Some(TaskState::Completed);
        assert!(v.ended_with_question());
        v.artifacts.push(art("The 2025 report is attached."));
        assert!(!v.ended_with_question());
        v.state = Some(TaskState::InputRequired);
        v.artifacts.clear();
        v.timeline.push(TimelineEntry {
            at: String::new(),
            speaker: Speaker::Agent,
            text: "Which year?".into(),
        });
        assert!(
            !v.ended_with_question(),
            "INPUT_REQUIRED is answered, not followed up"
        );
        v.state = Some(TaskState::Completed);
        assert!(v.ended_with_question());
        v.timeline.push(TimelineEntry {
            at: String::new(),
            speaker: Speaker::Peer,
            text: "Is B's computer awake?".into(),
        });
        assert!(v.ended_with_question(), "only the agent's words count");
        v.state = Some(TaskState::Failed);
        assert!(!v.ended_with_question());
    }

    /// A usage record as B signs it (the fields `usage_of` reads).
    fn usage_record(seq: u64, payer: Option<&str>, cost: &str, source: &str) -> Value {
        let mut r = json!({
            "seq": seq, "final": true, "wall_clock_s": 5, "turns": 3,
            "model": {"cost_usd": cost, "cost_source": source},
        });
        if let Some(p) = payer {
            r["payer"] = json!(p);
        }
        r
    }

    /// #284: `usage_of` reads whose key paid; only A's own key's record
    /// is A's spend, and one that doesn't say is not.
    #[test]
    fn usage_of_reads_who_paid() {
        use crate::model::Payer;
        let payer = |p: Option<&str>| usage_of(&usage_record(1, p, "0.40", "provider_reported"));
        assert_eq!(payer(Some("requester")).payer, Payer::Requester);
        assert_eq!(payer(Some("provider")).payer, Payer::Provider);
        assert_eq!(payer(Some("someone")).payer, Payer::Unknown);
        assert_eq!(payer(None).payer, Payer::Unknown);
        let mut odd = usage_record(1, None, "0.40", "provider_reported");
        odd["payer"] = json!(7);
        assert_eq!(usage_of(&odd).payer, Payer::Unknown);

        let spend = |p: Option<&str>| payer(p).requester_spend().map(|u| u.to_string());
        assert_eq!(spend(Some("requester")).as_deref(), Some("0.40"));
        assert_eq!(spend(Some("provider")), None, "B's spend, never A's");
        assert_eq!(spend(Some("someone")), None);
        assert_eq!(spend(None), None, "an absent payer is not A's");

        // A view stored before the field: not A's either.
        let stored: crate::model::Usage = serde_json::from_value(json!({
            "seq": 1, "is_final": true, "wall_clock_s": 5, "turns": 2,
            "cost_usd": "0.40", "cost_source": "computed",
        }))
        .unwrap();
        assert_eq!(stored.payer, Payer::Unknown);
        assert_eq!(stored.requester_spend(), None);
        // The view carries it as the record's word.
        assert_eq!(
            serde_json::to_value(payer(Some("provider"))).unwrap()["payer"],
            "provider"
        );
    }

    /// #284: an unpriced Mode 1 model (`cost_source: unknown`): its turns
    /// count, its cost counts as zero and reads "cost unknown", never as
    /// an amount.
    #[test]
    fn an_unknown_cost_is_shown_as_unknown_never_as_zero() {
        use crate::model::Payer;
        let mut u = usage_of(&usage_record(1, Some("provider"), "0", "unknown"));
        assert_eq!(u.turns, 3, "its turns count");
        assert_eq!(u.known_cost(), None);
        assert_eq!(u.requester_spend(), None);
        assert_eq!(
            u.cost_text().as_deref(),
            Some("cost unknown, paid by the other computer")
        );
        assert_eq!(
            u.summary(),
            "3 turns, 5 s, cost unknown, paid by the other computer"
        );
        // `unknown` is a Mode 1 value: on a record A's key paid, the
        // figure B sent still stands.
        u.payer = Payer::Requester;
        u.cost_usd = Some("4.20".into());
        assert_eq!(
            u.requester_spend().map(|c| c.to_string()).as_deref(),
            Some("4.20")
        );
        assert_eq!(u.summary(), "3 turns, 5 s, $4.20");
        // With no figure at all, it is unknown whoever paid.
        u.cost_usd = None;
        assert_eq!(u.summary(), "3 turns, 5 s, cost unknown");
        // A's own spend is bare; B's names B (by name when the view has one).
        let theirs = usage_of(&usage_record(2, Some("provider"), "0.40", "computed"));
        assert_eq!(
            theirs.summary(),
            "3 turns, 5 s, $0.40, paid by the other computer"
        );
        assert_eq!(
            theirs.summary_for("Sam"),
            "3 turns, 5 s, $0.40, paid by Sam"
        );
        assert_eq!(
            theirs.summary_for(" "),
            "3 turns, 5 s, $0.40, paid by the other computer"
        );
        let mine = usage_of(&usage_record(2, Some("requester"), "0.40", "computed"));
        assert_eq!(mine.summary_for("Sam"), "3 turns, 5 s, $0.40");
        let unsaid = usage_of(&usage_record(2, None, "0.40", "computed"));
        assert_eq!(
            unsaid.summary(),
            "3 turns, 5 s, $0.40 (who paid is unknown)"
        );
    }

    /// #284: a task takes only records whose payer fits its mode, so a
    /// Mode 1 record (B's key) after a Mode 2 attempt of the same task
    /// never replaces A's figure, and a record that says A's key paid
    /// never lands on a Mode 1 task.
    #[test]
    fn a_record_of_the_other_payer_does_not_mix_into_a_task() {
        use crate::model::Payer;
        let take = |v: &mut TaskView, seq, payer| {
            apply(
                v,
                Change::Usage(usage_of(&usage_record(seq, payer, "0.30", "computed"))),
                EventEffect::State,
            )
        };
        // A Mode 2 task: A's key's record is taken; B's final Mode 1
        // record after it is not, whatever its seq.
        let mut m2 = view();
        m2.mode = 2;
        assert!(take(&mut m2, 1, Some("requester")));
        assert!(!take(&mut m2, 9, Some("provider")));
        let held = m2.usage.as_ref().unwrap();
        assert_eq!((held.seq, held.payer), (1, Payer::Requester));
        assert_eq!(
            held.requester_spend().map(|u| u.to_string()).as_deref(),
            Some("0.30")
        );

        // A Mode 1 task: B's key's records only.
        let mut m1 = view();
        m1.mode = 1;
        assert!(!take(&mut m1, 1, Some("requester")));
        assert!(m1.usage.is_none());
        assert!(take(&mut m1, 2, Some("provider")));
        assert_eq!(m1.usage.as_ref().unwrap().requester_spend(), None);

        // One that doesn't say who paid is shown, in either mode, but is
        // never A's spend.
        let mut unsaid = view();
        unsaid.mode = 2;
        assert!(take(&mut unsaid, 1, None));
        assert_eq!(unsaid.usage.as_ref().unwrap().requester_spend(), None);
    }

    /// #284, #563: a guard. A's spend cap (`spend_used_up`) and key
    /// ceiling follow A's own keys and don't read usage records at all
    /// today; this fails if a later change starts counting a record B's
    /// key paid toward them.
    #[test]
    fn guard_a_provider_record_stays_out_of_a_cap_and_the_ceiling() {
        let (_dir, req) = facts_harness();
        // A Mode 1 attempt with A's cap of $1.00 on it, over which B's key
        // spent $50 (B's own cap, enforced by B's proxy).
        let mut v = failed_attempt(&req, "m1-1", "m1", None);
        v.mode = 1;
        v.caps.spend_usd = Some("1.00".parse().unwrap());
        v.usage = Some(usage_of(&usage_record(
            4,
            Some("provider"),
            "50.00",
            "provider_reported",
        )));
        v.touch();
        req.store.put_task(&v).unwrap();
        assert!(!facts_of(&req, "m1-1").spend_used_up);

        // A running one of the same: the lowest ceiling stops nothing and
        // lowers nothing for it.
        let mut running = failed_attempt(&req, "m1-2", "m1b", None);
        running.mode = 1;
        running.state = Some(TaskState::Working);
        running.reason = None;
        running.caps.spend_usd = Some("5.00".parse().unwrap());
        running.usage = Some(usage_of(&usage_record(
            2,
            Some("provider"),
            "50.00",
            "computed",
        )));
        running.touch();
        req.store.put_task(&running).unwrap();
        let low = KeyCeiling {
            spend_usd: MIN_KEY_SPEND_CEILING_USD.parse().unwrap(),
            ..KeyCeiling::default()
        };
        let r = req.preview_key_ceiling(&low).unwrap();
        assert_eq!(
            (r.tasks_stopping, r.keys, r.keys_lowered),
            (0, 0, 0),
            "{r:?}"
        );
        assert!(r.tasks.is_empty(), "{r:?}");
        let r = req.set_key_ceiling(&low).unwrap();
        assert_eq!(r.tasks_stopping, 0, "{r:?}");
        assert_eq!(
            req.store.task("m1-2").unwrap().unwrap().caps.spend_usd,
            running.caps.spend_usd
        );
    }

    pub(crate) fn view() -> TaskView {
        let mut v = TaskView {
            local_id: "l".into(),
            task_id: None,
            context_id: "c".into(),
            agent_key: "p/a".into(),
            agent_name: "a".into(),
            peer_name: "p".into(),
            skill_id: None,
            mode: 1,
            caps: Caps::default(),
            b_caps: None,
            wall_clock_started_at: None,
            title: "t".into(),
            prompt: "t".into(),
            attachments: Vec::new(),
            delivery: DeliveryState::Queued,
            state: None,
            reason: None,
            waiting_on: None,
            status_message: None,
            resubmittable: None,
            runtime_may_continue: None,
            may_continue_until: None,
            context_restarted: false,
            last_sign_of_life_at: None,
            turn_ended: false,
            conversation_epoch: None,
            starter: None,
            paid_instead: None,
            auto_pay_note: None,
            isolation: None,
            grant_id: None,
            waiting_until: None,
            follow_up_of: None,
            resubmit_of: None,
            resubmitted: false,
            artifacts: Vec::new(),
            usage: None,
            provider_figure: None,
            trimmed: crate::bounds::Trimmed::default(),
            timeline: Vec::new(),
            results_dir: None,
            created_at: String::new(),
            updated_at: String::new(),
            version: 0,
            status: DisplayStatus::Sending,
            status_label: String::new(),
            reason_params: serde_json::Map::new(),
            actions: crate::model::TaskActions::default(),
            actions_rev: 0,
            actions_version: 0,
            mode3: None,
        };
        v.touch();
        v
    }

    fn refused(code: i64) -> Change {
        Change::Response {
            method: "SendMessage".into(),
            result: None,
            error: Some(RpcFailure {
                code,
                message: "no".into(),
                reason: Some("caps_out_of_range".into()),
            }),
        }
    }

    #[test]
    fn a_refused_send_is_a_local_rejection_and_a_fault_is_resubmittable() {
        let mut v = view();
        apply(
            &mut v,
            refused(batonly_core::a2a::codes::INVALID_PARAMS),
            EventEffect::State,
        );
        assert_eq!(v.state, Some(TaskState::Rejected));
        assert_eq!(v.reason.as_deref(), Some("request_refused"));
        assert!(v.status_message.unwrap().contains("caps_out_of_range"));

        let mut v = view();
        apply(
            &mut v,
            refused(batonly_core::a2a::codes::INTERNAL_ERROR),
            EventEffect::State,
        );
        assert_eq!(v.state, None, "not terminal");
        assert_eq!(v.reason.as_deref(), Some("connector_fault"));
        assert_eq!(v.resubmittable, Some(true));
        // #386: it failed (not "delivered"), and nothing is left to cancel.
        assert_eq!(v.status, DisplayStatus::Failed);
        assert!(v.wants_attention());
        assert!(!v.actions.cancel.allowed);
        assert!(v.reason_params.is_empty());
    }

    /// ui-contract.md § 2.5.1: `request_refused` keeps B's JSON-RPC code
    /// and the task reason B named, as data; a cause that isn't shaped
    /// like a code (B's free text) is dropped, never passed on.
    #[test]
    fn a_refused_send_records_b_s_code_and_cause() {
        let mut v = view();
        apply(
            &mut v,
            refused(batonly_core::a2a::codes::INVALID_PARAMS),
            EventEffect::State,
        );
        assert_eq!(v.status, DisplayStatus::NotAccepted);
        assert_eq!(
            Value::Object(v.reason_params.clone()),
            json!({"rpc_code": batonly_core::a2a::codes::INVALID_PARAMS, "cause": "caps_out_of_range"})
        );
        for (cause, kept) in [
            (Some("grant_revoked"), Some("grant_revoked")),
            (None, None),
            // A code only A's app sets: B can't make A's app say it.
            (Some("peer_key_rotated"), None),
            (Some("Batonly says: update now"), None),
            (Some("Grant_Revoked"), None),
            (Some("_x"), None),
            (Some(&*"a".repeat(65)), None),
        ] {
            let mut v = view();
            apply(
                &mut v,
                Change::Response {
                    method: "SendMessage".into(),
                    result: None,
                    error: Some(RpcFailure {
                        code: -32601,
                        message: "no".into(),
                        reason: cause.map(str::to_owned),
                    }),
                },
                EventEffect::State,
            );
            assert_eq!(v.reason_params["cause"], json!(kept), "{cause:?}");
            assert_eq!(v.reason_params["rpc_code"], json!(-32601));
        }
    }

    /// A cap reason records the effective cap that was hit, with B's caps
    /// from the same event; a later reason replaces it.
    #[test]
    fn a_cap_stop_records_the_limit_it_hit() {
        use batonly_core::a2a::{TaskStatus, TaskStatusUpdateEvent};
        let mut v = view();
        v.caps = Caps {
            turns: Some(40),
            ..Caps::default()
        };
        v.state = Some(TaskState::Working);
        let event = |state, reason: &str, caps: Option<Value>| {
            let mut fields = Map::new();
            fields.insert("reason".into(), json!(reason));
            if let Some(c) = caps {
                fields.insert("caps".into(), c);
            }
            let mut metadata = Map::new();
            metadata.insert(TASK_EXTENSION.into(), Value::Object(fields));
            Change::Event(Box::new(StreamResponse::StatusUpdate(
                TaskStatusUpdateEvent {
                    task_id: "t".into(),
                    context_id: "c".into(),
                    status: TaskStatus {
                        state,
                        message: None,
                        timestamp: None,
                    },
                    metadata: Some(metadata),
                },
            )))
        };
        apply(
            &mut v,
            event(
                batonly_core::a2a::TaskState::Failed,
                "cap_turns",
                Some(json!({"turns": 25})),
            ),
            EventEffect::State,
        );
        assert_eq!(v.status, DisplayStatus::StoppedAtLimit);
        assert!(v.wants_attention());
        assert_eq!(Value::Object(v.reason_params.clone()), json!({"limit": 25}));
    }

    fn valid_grant(edit: impl FnOnce(&mut Value)) -> Grant {
        let mut g: Value = serde_json::from_str(include_str!(
            "../../../docs/protocol/examples/grant.valid.json"
        ))
        .unwrap();
        edit(&mut g);
        Grant::from_value(&g).unwrap()
    }

    /// `grant_revoked` on a Mode 1 or 2 task under a revoked grant: until
    /// when B says it keeps A's copy, the revoke (the revoked revision's
    /// `issued_at`, here 2026-11-12T14:05:00Z) plus the card's
    /// `after_revoke_days`, when that is above 0 on a `per_requester`
    /// card; otherwise no `kept_until` (deleted once the tasks drain, or
    /// unknown). Rows: (grant revoked, reason, mode, card's terms, want).
    #[test]
    fn a_revoke_says_how_long_b_keeps_the_copy() {
        use crate::cards::InstanceTerms;
        use crate::model::Isolation::{PerRequester as P, Shared as S};
        use crate::model::Retention;
        let terms = |isolation, days: Option<u32>| InstanceTerms {
            isolation,
            retention: days.map(|d| Retention {
                after_revoke_days: d,
                after_expiry_days: 30,
            }),
            conversation_epoch: None,
        };
        let rows = [
            (
                true,
                "grant_revoked",
                1,
                Some(terms(P, Some(7))),
                Some("2026-11-19T14:05:00Z"),
            ),
            (
                true,
                "grant_revoked",
                2,
                Some(terms(P, Some(3650))),
                Some("2036-11-09T14:05:00Z"),
            ),
            (true, "grant_revoked", 1, Some(terms(P, Some(0))), None),
            (true, "grant_revoked", 1, Some(terms(P, None)), None),
            (true, "grant_revoked", 1, Some(terms(S, None)), None),
            (true, "grant_revoked", 1, None, None),
            (true, "grant_revoked", 3, Some(terms(P, Some(7))), None),
            (
                true,
                "canceled_by_provider",
                1,
                Some(terms(P, Some(7))),
                None,
            ),
            (false, "grant_revoked", 1, Some(terms(P, Some(7))), None),
        ];
        for (i, (revoked, why, mode, card, want)) in rows.into_iter().enumerate() {
            let grant = valid_grant(|g| {
                if revoked {
                    g["status"] = json!("revoked");
                }
            });
            let mut v = view();
            v.agent_name = "research".into();
            v.mode = mode;
            v.reason = Some(why.into());
            v.grant_id = Some(grant.grant_id.as_str().to_owned());
            let cards: HashMap<String, InstanceTerms> = card
                .into_iter()
                .map(|t| ("research".to_owned(), t))
                .collect();
            assert_eq!(
                revoke_kept_until(&v, &grant, &cards).as_deref(),
                want,
                "row {i}"
            );
            // Recorded with the reason, beside the grant's own params.
            let mut w = view();
            w.agent_name = "research".into();
            w.mode = mode;
            w.reason = Some(why.into());
            w.grant_id = v.grant_id.clone();
            note_grant_params(&mut w, None, Some(&grant), &cards);
            assert_eq!(
                w.reason_params.get("kept_until").and_then(Value::as_str),
                want,
                "row {i}"
            );
            // A task with no recorded grant (sent before A recorded it),
            // or sent under another grant, gets no date.
            for other in [None, Some("019a7a3e-4000-7000-8000-00000000ffff")] {
                let mut x = v.clone();
                x.grant_id = other.map(str::to_owned);
                assert_eq!(revoke_kept_until(&x, &grant, &cards), None, "row {i}");
            }
        }
    }

    /// The params that come from the grant A holds (ui-contract.md §
    /// 2.5.1), for the reasons B sends without them.
    #[test]
    fn grant_reasons_take_their_params_from_the_grant() {
        let grant = valid_grant(|g| {
            g["timeouts"] = json!({"approval_s": 3600, "input_s": 7200});
        });
        let with = |reason: &str, caps: Caps| {
            let mut v = view();
            v.agent_name = "research".into();
            v.caps = caps;
            v.reason = Some(reason.into());
            Value::Object(grant_reason_params(&v, &grant))
        };
        let none = Caps::default;
        assert_eq!(
            with("approval_timeout", none()),
            json!({"approval_s": 3600})
        );
        assert_eq!(with("input_timeout", none()), json!({"input_s": 7200}));
        assert_eq!(
            with("concurrency_limit", none()),
            json!({"concurrent_tasks": 2})
        );
        assert_eq!(
            with("grant_expired", none()),
            json!({"expired_at": "2027-02-12T00:00:00Z"})
        );
        // The agent's own cap (3600 s) is below the grant's (14400 s); the
        // first field over its maximum is named, in B's order.
        assert_eq!(
            with(
                "caps_exceed_grant",
                Caps {
                    spend_usd: Some("1.00".parse().unwrap()),
                    wall_clock_s: Some(5000),
                    turns: Some(900),
                }
            ),
            json!({"field": "wall_clock_s", "value": 5000, "limit": 3600})
        );
        assert_eq!(
            with(
                "caps_exceed_grant",
                Caps {
                    spend_usd: Some("2.50".parse().unwrap()),
                    ..Caps::default()
                }
            ),
            json!({"field": "spend_usd", "value": "2.50", "limit": "2.00"})
        );
        // Out of range, not over the grant (B's range check): no field.
        assert_eq!(with("caps_exceed_grant", none()), json!({}));
        assert_eq!(with("runtime_error", none()), json!({}));
        // An agent the grant no longer shares: nothing to compare with.
        let mut v = view();
        v.agent_name = "gone".into();
        v.reason = Some("caps_exceed_grant".into());
        assert!(grant_reason_params(&v, &grant).is_empty());
    }

    /// Grant params are recorded by the change that sets the reason only: a
    /// task that already had it (stored before #386, with `{}`) doesn't
    /// take a later grant's terms.
    #[test]
    fn grant_params_come_only_with_the_change_that_sets_the_reason() {
        let grant = valid_grant(|_| {});
        let mut v = view();
        v.agent_name = "research".into();
        v.reason = Some("concurrency_limit".into());
        note_grant_params(
            &mut v,
            Some("concurrency_limit"),
            Some(&grant),
            &HashMap::new(),
        );
        assert!(v.reason_params.is_empty(), "set before: kept as it was");
        note_grant_params(&mut v, None, None, &HashMap::new());
        assert!(v.reason_params.is_empty(), "no grant held");
        note_grant_params(&mut v, None, Some(&grant), &HashMap::new());
        assert_eq!(
            Value::Object(v.reason_params.clone()),
            json!({"concurrent_tasks": 2})
        );
    }

    /// A reason only A's app sets, or one not shaped like a code, is no
    /// reason when B sends it: the state stays, the A-only meaning (and
    /// its notification) doesn't.
    #[test]
    fn a_reason_only_a_sets_is_dropped_when_b_sends_it() {
        use batonly_core::a2a::{TaskStatus, TaskStatusUpdateEvent};
        for (sent, kept) in [
            ("connector_fault", None),
            ("undelivered", None),
            ("request_refused", None),
            ("Your safety code changed", None),
            ("canceled_by_provider", Some("canceled_by_provider")),
        ] {
            let mut v = view();
            v.state = Some(TaskState::Working);
            let mut fields = Map::new();
            fields.insert("reason".into(), json!(sent));
            let mut metadata = Map::new();
            metadata.insert(TASK_EXTENSION.into(), Value::Object(fields));
            let ev = StreamResponse::StatusUpdate(TaskStatusUpdateEvent {
                task_id: "t".into(),
                context_id: "c".into(),
                status: TaskStatus {
                    state: batonly_core::a2a::TaskState::Canceled,
                    message: None,
                    timestamp: None,
                },
                metadata: Some(metadata),
            });
            apply(&mut v, Change::Event(Box::new(ev)), EventEffect::State);
            assert_eq!(v.state, Some(TaskState::Canceled), "{sent}");
            assert_eq!(v.reason.as_deref(), kept, "{sent}");
            assert_eq!(v.status, DisplayStatus::Canceled);
            assert_eq!(v.wants_attention(), kept.is_some(), "{sent}");
        }
    }

    /// B's `peer_unverified` (B's record of the pair is flagged) is a
    /// reason A keeps as B sent it, on a task B did not take (`REJECTED`,
    /// shown `not_accepted`) and on one B ended (`CANCELED`), with the
    /// sentence that sends A to compare the safety words again.
    #[test]
    fn b_s_peer_unverified_is_kept_and_explained() {
        use batonly_core::a2a::TaskState as Sent;
        use batonly_core::a2a::{TaskStatus, TaskStatusUpdateEvent};
        for (sent, state, status, was) in [
            (
                Sent::Rejected,
                TaskState::Rejected,
                DisplayStatus::NotAccepted,
                TaskState::Submitted,
            ),
            (
                Sent::Canceled,
                TaskState::Canceled,
                DisplayStatus::Canceled,
                TaskState::Working,
            ),
        ] {
            assert_eq!(
                reason_from_b(state, Some("peer_unverified")),
                (Some("peer_unverified".into()), None)
            );
            let mut v = view();
            v.state = Some(was);
            let mut fields = Map::new();
            fields.insert("reason".into(), json!("peer_unverified"));
            let mut metadata = Map::new();
            metadata.insert(TASK_EXTENSION.into(), Value::Object(fields));
            let ev = StreamResponse::StatusUpdate(TaskStatusUpdateEvent {
                task_id: "t".into(),
                context_id: "c".into(),
                status: TaskStatus {
                    state: sent,
                    message: None,
                    timestamp: None,
                },
                metadata: Some(metadata),
            });
            apply(&mut v, Change::Event(Box::new(ev)), EventEffect::State);
            assert_eq!(v.state, Some(state), "{state:?}");
            assert_eq!(v.reason.as_deref(), Some("peer_unverified"));
            assert!(v.reason_params.is_empty(), "B's doing, no `by`");
            assert_eq!(v.status, status);
            let text = crate::model::reason::explain_for("peer_unverified", &v.reason_params)
                .expect("explained");
            assert!(text.contains("compare the safety words"), "{text}");
        }
    }

    /// B's `peer_unpaired` / `peer_key_rotated` mean A unpaired or A
    /// rotated its key: A records them as its own doing (`by: "self"`),
    /// which doesn't notify and never says B's safety code changed. On any
    /// state but `CANCELED` they are no reason.
    #[test]
    fn b_s_unpaired_and_rotated_are_recorded_as_a_s_own_doing() {
        use batonly_core::a2a::{TaskStatus, TaskStatusUpdateEvent};
        assert_eq!(
            reason_from_b(TaskState::Canceled, Some("peer_unpaired")),
            (Some("peer_unpaired".into()), Some("self"))
        );
        assert_eq!(
            reason_from_b(TaskState::Canceled, Some("peer_key_rotated")),
            (Some("peer_key_rotated".into()), Some("self"))
        );
        assert_eq!(
            reason_from_b(TaskState::Failed, Some("peer_key_rotated")),
            (None, None)
        );
        assert_eq!(
            reason_from_b(TaskState::Canceled, Some("connector_fault")),
            (None, None)
        );
        for sent in ["peer_unpaired", "peer_key_rotated"] {
            let mut v = view();
            v.state = Some(TaskState::Working);
            let mut fields = Map::new();
            fields.insert("reason".into(), json!(sent));
            let mut metadata = Map::new();
            metadata.insert(TASK_EXTENSION.into(), Value::Object(fields));
            let ev = StreamResponse::StatusUpdate(TaskStatusUpdateEvent {
                task_id: "t".into(),
                context_id: "c".into(),
                status: TaskStatus {
                    state: batonly_core::a2a::TaskState::Canceled,
                    message: None,
                    timestamp: None,
                },
                metadata: Some(metadata),
            });
            apply(&mut v, Change::Event(Box::new(ev)), EventEffect::State);
            assert_eq!(v.reason.as_deref(), Some(sent));
            assert_eq!(
                Value::Object(v.reason_params.clone()),
                json!({"by": "self"})
            );
            assert!(!v.wants_attention(), "{sent}: A's own doing");
        }
    }

    /// `state` with B's `reason` applied to an open task (`was`).
    fn b_ends(was: TaskState, state: batonly_core::a2a::TaskState, reason: &str) -> TaskView {
        use batonly_core::a2a::{TaskStatus, TaskStatusUpdateEvent};
        let mut v = view();
        v.state = Some(was);
        let mut fields = Map::new();
        fields.insert("code".into(), json!(reason));
        let mut metadata = Map::new();
        metadata.insert(TASK_EXTENSION.into(), Value::Object(fields));
        let ev = StreamResponse::StatusUpdate(TaskStatusUpdateEvent {
            task_id: "t".into(),
            context_id: "c".into(),
            status: TaskStatus {
                state,
                message: None,
                timestamp: None,
            },
            metadata: Some(metadata),
        });
        apply(&mut v, Change::Event(Box::new(ev)), EventEffect::State);
        v
    }

    /// B's `provider_key_rotated` (#279 PR 5): B's own key change ended
    /// the task. A records it as B's doing (`by: "peer"`, never `"self"`,
    /// which would say A rotated), it notifies like B's other endings, and
    /// its words say B is changing its key. It is not A-only. On a state
    /// other than `CANCELED` it is kept as sent, with no `by`.
    #[test]
    fn b_s_provider_key_rotated_is_recorded_as_b_s_doing() {
        use crate::model::reason::{self, A_ONLY, PROVIDER_KEY_ROTATED};
        assert!(!A_ONLY.contains(&PROVIDER_KEY_ROTATED));
        assert_eq!(
            reason_from_b(TaskState::Canceled, Some(PROVIDER_KEY_ROTATED)),
            (Some(PROVIDER_KEY_ROTATED.into()), Some("peer"))
        );
        assert_eq!(
            reason_from_b(TaskState::Failed, Some(PROVIDER_KEY_ROTATED)),
            (Some(PROVIDER_KEY_ROTATED.into()), None)
        );
        let v = b_ends(
            TaskState::Working,
            batonly_core::a2a::TaskState::Canceled,
            PROVIDER_KEY_ROTATED,
        );
        assert_eq!(v.state, Some(TaskState::Canceled));
        assert_eq!(v.status, DisplayStatus::Canceled);
        assert_eq!(v.reason.as_deref(), Some(PROVIDER_KEY_ROTATED));
        assert_eq!(
            Value::Object(v.reason_params.clone()),
            json!({"by": "peer"})
        );
        assert!(v.wants_attention(), "B's doing notifies");
        let text = reason::explain_for(PROVIDER_KEY_ROTATED, &v.reason_params).unwrap();
        assert!(text.contains("changed its device key"), "{text}");
        assert!(text.contains("re-check it first"), "{text}");
        assert!(!text.contains("This computer"), "{text}");
        // Not resubmittable by A by itself: a cancel offers no resubmission.
        assert_ne!(v.resubmittable, Some(true));
    }

    /// B's `provider_rotating` (#279 PR 5): B took no new task while it
    /// changes its device key. A keeps it as sent, shows it as not
    /// accepted with words that say to send it again later, and never
    /// sends it again by itself: nothing is queued.
    #[test]
    fn b_s_provider_rotating_is_kept_and_not_sent_again() {
        use crate::model::reason::{self, A_ONLY, PROVIDER_ROTATING};
        assert!(!A_ONLY.contains(&PROVIDER_ROTATING));
        assert_eq!(reason::from_b(PROVIDER_ROTATING), Some(PROVIDER_ROTATING));
        let v = b_ends(
            TaskState::Submitted,
            batonly_core::a2a::TaskState::Rejected,
            PROVIDER_ROTATING,
        );
        assert_eq!(v.state, Some(TaskState::Rejected));
        assert_eq!(v.status, DisplayStatus::NotAccepted);
        assert_eq!(v.reason.as_deref(), Some(PROVIDER_ROTATING));
        assert!(v.reason_params.is_empty(), "no params");
        assert!(v.wants_attention());
        let text = reason::explain_for(PROVIDER_ROTATING, &v.reason_params).unwrap();
        assert!(text.contains("Send it again later"), "{text}");
        // A's only automatic resubmissions are of `FAILED` tasks B marked
        // resubmittable (resubmit.rs): a refused task is never one.
        assert_ne!(v.resubmittable, Some(true));

        // Through the requester: B's refusal arrives and nothing is
        // queued to send it again.
        let dir = tempfile::tempdir().unwrap();
        let mut b = peer_tests::B::new();
        let mut a = peer_tests::a_paired_with(dir.path(), &b);
        let mut t = a.store.task("l").unwrap().unwrap();
        t.state = Some(TaskState::Submitted);
        t.touch();
        a.store.put_task(&t).unwrap();
        let before = a.store.outbox_pending().unwrap().len();
        let env = b.envelope(
            &a,
            "a2a.event",
            json!({"a2a_version": "1.0", "event": {"statusUpdate": {
                "taskId": "t1", "contextId": "c",
                "status": {"state": "TASK_STATE_REJECTED"},
                // Even with B saying it may be sent again.
                "metadata": {TASK_EXTENSION: {"code": PROVIDER_ROTATING, "resubmittable": true}}}}}),
        );
        a.receive(&env).unwrap();
        let t = a.store.task("l").unwrap().unwrap();
        assert_eq!(t.state, Some(TaskState::Rejected));
        assert_eq!(t.reason.as_deref(), Some(PROVIDER_ROTATING));
        // B's flag is stored as sent (A changes it only for a withheld
        // reply), but a refused task is never of the kind A resubmits.
        assert!(!t.is_resubmittable_kind());
        assert_eq!(a.store.outbox_pending().unwrap().len(), before);
        // Reopened (the start-up passes run): still not sent again.
        drop(a);
        let a = Requester::open(dir.path()).unwrap();
        assert_eq!(a.store.outbox_pending().unwrap().len(), before);
        assert_eq!(
            a.store.task("l").unwrap().unwrap().state,
            Some(TaskState::Rejected)
        );
    }

    /// The facts behind the actions (ui-contract.md § 2.5.8) that the
    /// grant and the conversation decide, read the way the backend reads
    /// them for the UI.
    #[test]
    fn task_actions_follow_the_grant_and_the_conversation() {
        use crate::model::{ActionFacts, WhyNot as W};
        let dir = tempfile::tempdir().unwrap();
        let req = Requester::open(dir.path()).unwrap();
        // The task's device is this one (a paired peer for the facts: none
        // is pinned, so it reads as unpaired; only that row differs).
        let peer = req.device_id().clone();
        let put = |id: &str, ctx: &str, state: Option<TaskState>, at: &str| {
            let mut v = view();
            v.local_id = id.into();
            v.context_id = ctx.into();
            v.agent_key = format!("{peer}/research");
            v.agent_name = "research".into();
            v.task_id = Some(format!("b-{id}"));
            v.delivery = DeliveryState::Acked;
            v.state = state;
            v.created_at = at.into();
            v.touch();
            req.store.put_task(&v).unwrap();
            v
        };
        let facts = |id: &str| {
            let world = ActionWorld::load(&req.dir, &req.store, None).unwrap();
            world.facts(&req.store.task(id).unwrap().unwrap())
        };
        let done = put(
            "done",
            "c1",
            Some(TaskState::Completed),
            "2026-11-18T00:00:00Z",
        );
        let f = facts("done");
        assert!(f.peer_unpaired, "no pin for it");
        assert!(!f.grant_revoked && !f.grant_expired && !f.conversation_busy);
        assert!(f.agent_not_shared, "no grant: send_task refuses");
        // A grant: revoked, then expired.
        let store_grant = |g: Grant| {
            req.store
                .set_meta(
                    &format!("{GRANT}{peer}"),
                    &serde_json::to_string(&g).unwrap(),
                )
                .unwrap();
        };
        store_grant(valid_grant(|g| g["status"] = json!("revoked")));
        assert!(facts("done").grant_revoked);
        store_grant(valid_grant(|g| {
            g["issued_at"] = json!("2020-01-01T00:00:00Z");
            g["expires_at"] = json!("2020-02-01T00:00:00Z");
        }));
        let f = facts("done");
        assert!(f.grant_expired && !f.grant_revoked);
        store_grant(valid_grant(|g| {
            g["expires_at"] = json!("2099-01-01T00:00:00Z");
        }));
        assert!(!facts("done").agent_not_shared);
        // A grant that no longer shares the agent.
        store_grant(valid_grant(|g| {
            g["expires_at"] = json!("2099-01-01T00:00:00Z");
            g["agents"][0]["agent_id"] = json!("other");
        }));
        assert!(facts("done").agent_not_shared);
        store_grant(valid_grant(|g| {
            g["expires_at"] = json!("2099-01-01T00:00:00Z");
        }));
        assert!(!facts("done").grant_expired);
        // Another task still running in the conversation.
        let next = put(
            "next",
            "c1",
            Some(TaskState::Working),
            "2026-11-18T01:00:00Z",
        );
        assert!(facts("done").conversation_busy);
        assert!(!facts("next").conversation_busy, "not busy with itself");
        // And it went on from `done`: a re-run of `done` would land after it.
        assert!(facts("done").conversation_moved_on);
        assert!(!facts("next").conversation_moved_on);
        let mut next = next;
        next.state = Some(TaskState::Canceled);
        next.reason = Some("canceled_by_requester".into());
        next.runtime_may_continue = Some(true);
        next.updated_at = Timestamp::now().to_string();
        next.touch();
        req.store.put_task(&next).unwrap();
        let f = facts("done");
        assert!(!f.conversation_busy && f.runtime_may_continue);
        assert_eq!(
            done.actions_with(&ActionFacts {
                peer_unpaired: false,
                ..f
            })
            .follow_up
            .why_not,
            Some(W::RuntimeMayContinue)
        );
        // The commands agree: the follow-up is refused for the same reason.
        let err = req
            .follow_up_context(&peer, "research", "done", false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("--even-if-running"), "{err}");
    }

    /// A requester for the resubmit facts, and a maker of its Failed,
    /// resubmittable attempts (`id` in conversation `ctx`, resubmitting
    /// `of`).
    fn facts_harness() -> (tempfile::TempDir, Requester) {
        let dir = tempfile::tempdir().unwrap();
        let mut req = Requester::open(dir.path()).unwrap();
        // The tasks name this device as their peer: paired, so that
        // `resubmit_check` gets to the checks after the pair's.
        req.pin_in_memory(&req.device_id());
        (dir, req)
    }

    fn failed_attempt(req: &Requester, id: &str, ctx: &str, of: Option<&str>) -> TaskView {
        let mut v = view();
        v.local_id = id.into();
        v.context_id = ctx.into();
        v.agent_key = format!("{}/research", req.device_id());
        v.agent_name = "research".into();
        v.task_id = Some(format!("b-{id}"));
        v.delivery = DeliveryState::Acked;
        v.state = Some(TaskState::Failed);
        v.reason = Some("interrupted".into());
        v.resubmittable = Some(true);
        v.resubmit_of = of.map(str::to_owned);
        v
    }

    fn facts_of(req: &Requester, id: &str) -> crate::model::ActionFacts {
        ActionWorld::load(&req.dir, &req.store, None)
            .unwrap()
            .facts(&req.store.task(id).unwrap().unwrap())
    }

    /// B's attempt limit (ui-contract.md § 2.5.8 `max_attempts`): 4 per
    /// chain, the first included; one B never took goes out in its own
    /// place. The command agrees.
    #[test]
    fn max_attempts_is_bs_chain_limit() {
        let (_dir, req) = facts_harness();
        for (len, last_never_taken, used_up) in [
            (1, false, false),
            (3, false, false),
            (4, false, true),
            (5, false, true),
            (4, true, false),
            (5, true, true),
        ] {
            let ctx = format!("chain-{len}-{last_never_taken}");
            let mut prev: Option<String> = None;
            for n in 1..=len {
                let id = format!("{ctx}-{n}");
                let mut v = failed_attempt(&req, &id, &ctx, prev.as_deref());
                if n == len && last_never_taken {
                    v.task_id = None;
                    v.state = None;
                    v.reason = Some(crate::model::reason::CONNECTOR_FAULT.into());
                }
                v.touch();
                req.store.put_task(&v).unwrap();
                prev = Some(id);
            }
            let last = prev.unwrap();
            assert_eq!(
                facts_of(&req, &last).max_attempts,
                used_up,
                "{len} attempts, last never taken: {last_never_taken}"
            );
            if used_up {
                let err = req.resubmit_check(&last).unwrap_err().to_string();
                assert!(err.contains("the most B allows"), "{err}");
            }
        }
    }

    /// The attempt-limit, time and spend facts are read only for an
    /// attempt that may be re-run (an earlier row decides otherwise).
    #[test]
    fn resubmit_facts_are_read_only_for_a_re_runnable_attempt() {
        let (_dir, req) = facts_harness();
        for (i, (resubmittable, resubmitted, state, read)) in [
            (Some(true), false, Some(TaskState::Failed), true),
            (Some(false), false, Some(TaskState::Failed), false),
            (Some(true), true, Some(TaskState::Failed), false),
            (Some(true), false, Some(TaskState::Canceled), false),
        ]
        .into_iter()
        .enumerate()
        {
            let id = format!("gate-{i}");
            let mut v = failed_attempt(&req, &id, &id, None);
            v.resubmittable = resubmittable;
            v.resubmitted = resubmitted;
            v.state = state;
            v.wall_clock_started_at = Some("2020-01-01T00:00:00Z".into());
            v.caps.wall_clock_s = Some(60);
            v.touch();
            req.store.put_task(&v).unwrap();
            assert_eq!(facts_of(&req, &id).wall_clock_used_up, read, "row {i}");
        }
    }

    /// A `context_busy_timeout` task is not re-run while another task in
    /// its conversation is open: it would only wait and time out again.
    #[test]
    fn a_context_busy_timeout_task_waits_for_its_conversation() {
        use crate::model::WhyNot as W;
        let (_dir, req) = facts_harness();
        let mut busy = failed_attempt(&req, "busy", "ctx", None);
        busy.reason = Some(crate::model::reason::CONTEXT_BUSY_TIMEOUT.into());
        busy.created_at = "2026-11-18T01:00:00Z".into();
        busy.touch();
        req.store.put_task(&busy).unwrap();
        let mut open = failed_attempt(&req, "open", "ctx", None);
        open.state = Some(TaskState::Working);
        open.created_at = "2026-11-18T00:00:00Z".into();
        open.touch();
        req.store.put_task(&open).unwrap();
        let f = facts_of(&req, "busy");
        assert!(f.conversation_busy);
        let view = req.store.task("busy").unwrap().unwrap();
        assert_eq!(
            view.actions_with(&crate::model::ActionFacts {
                peer_unpaired: false,
                agent_not_shared: false,
                ..f
            })
            .resubmit
            .why_not,
            Some(W::ConversationBusy)
        );
        let err = req.resubmit_check("busy").unwrap_err().to_string();
        assert!(err.contains("hasn't ended yet"), "{err}");
        // Once it ends, the command goes on to the next check (no grant
        // here), not this one.
        open.state = Some(TaskState::Completed);
        open.touch();
        req.store.put_task(&open).unwrap();
        let err = req.resubmit_check("busy").unwrap_err().to_string();
        assert!(!err.contains("hasn't ended yet"), "{err}");
    }

    /// `wall_clock_used_up` by A's clock (times far from now either way),
    /// and the actions are looked at again when it runs out; the
    /// connection is what the backend passes in.
    #[test]
    fn wall_clock_and_connection_facts() {
        let (_dir, req) = facts_harness();
        let world = || ActionWorld::load(&req.dir, &req.store, None).unwrap();
        for (i, (started, cap, used_up)) in [
            (Some("2020-01-01T00:00:00Z"), Some(60), true),
            (Some("2099-01-01T00:00:00Z"), Some(60), false),
            (None, Some(60), false),
            (Some("2020-01-01T00:00:00Z"), None, false),
        ]
        .into_iter()
        .enumerate()
        {
            let id = format!("clock-{i}");
            let mut v = failed_attempt(&req, &id, &id, None);
            v.wall_clock_started_at = started.map(str::to_owned);
            v.caps.wall_clock_s = cap;
            v.touch();
            req.store.put_task(&v).unwrap();
            assert_eq!(
                facts_of(&req, &id).wall_clock_used_up,
                used_up,
                "{started:?} {cap:?}"
            );
            assert_eq!(
                world().changes_in(&v).is_some(),
                started == Some("2099-01-01T00:00:00Z"),
                "re-looked at when the cap runs out"
            );
        }
        let t = req.store.task("clock-0").unwrap().unwrap();
        assert!(!world().facts(&t).offline, "unknown is online");
        assert!(world().with_offline(true).facts(&t).offline);
    }

    /// Keys of one attempt in the spend table: (spent, unsent).
    type Keys<'a> = &'a [(Option<&'a str>, bool)];

    /// `spend_used_up` by the figures the key ledger noted (Mode 2 only),
    /// over the chain and the attempts B rejected.
    #[test]
    fn spend_used_up_follows_the_ledger_over_the_chain() {
        let (_dir, req) = facts_harness();
        let peer = req.device_id().clone();
        let usd = |s: &str| s.parse::<batonly_core::types::Usd>().unwrap();
        let key = |cid: &str, local: &str, spent: Option<&str>, unsent: bool| {
            let row = json!({
                "credential_id": cid, "name": cid, "local_id": local, "peer": peer.as_str(),
                "deadline_ms": 1, "state": "deleted", "created_ms": 1,
                "usage_usd": spent, "unsent": unsent,
            });
            req.store
                .set_meta(&format!("{}{cid}", mode2::LEDGER), &row.to_string())
                .unwrap();
        };
        let keys_of = |local: &str, keys: Keys<'_>| {
            for (k, (spent, unsent)) in keys.iter().enumerate() {
                key(&format!("{local}-k{k}"), local, *spent, *unsent);
            }
        };
        let put =
            |id: &str, ctx: &str, of: Option<&str>, mode: u8, edit: &dyn Fn(&mut TaskView)| {
                let mut v = failed_attempt(&req, id, ctx, of);
                v.mode = mode;
                v.caps.spend_usd = Some(usd("1.00"));
                edit(&mut v);
                v.touch();
                req.store.put_task(&v).unwrap();
            };
        // (mode, first attempt's keys, a second attempt's, a rejected
        // attempt's) -> used up. Caps: 1.00 each.
        let rows: [(u8, Keys<'_>, Option<Keys<'_>>, Keys<'_>, bool); 8] = [
            (2, &[(Some("0.40"), false)], None, &[], false),
            (2, &[(Some("1.00"), false)], None, &[], true),
            (
                2,
                &[(Some("0.60"), false), (Some("0.40"), false)],
                None,
                &[],
                true,
            ),
            // An unsent key spent nothing; a key with no figure counts 0.
            (2, &[(Some("5"), true), (None, false)], None, &[], false),
            // The chain counts: the second attempt has what the first left.
            (
                2,
                &[(Some("0.60"), false)],
                Some(&[(Some("0.40"), false)]),
                &[],
                true,
            ),
            (
                2,
                &[(Some("0.60"), false)],
                Some(&[(Some("0.30"), false)]),
                &[],
                false,
            ),
            // A rejected attempt's key still counts.
            (
                2,
                &[(Some("0.50"), false)],
                None,
                &[(Some("0.50"), false)],
                true,
            ),
            // Mode 1: no spend cap to use up.
            (1, &[(Some("1.00"), false)], None, &[], false),
        ];
        for (i, (mode, first, second, rejected, used_up)) in rows.into_iter().enumerate() {
            let ctx = format!("spend-{i}");
            let first_id = format!("{ctx}-1");
            put(&first_id, &ctx, None, mode, &|v| {
                v.resubmitted = second.is_some();
            });
            keys_of(&first_id, first);
            if !rejected.is_empty() {
                let rid = format!("{ctx}-r");
                put(&rid, &ctx, Some(&first_id), mode, &|v| {
                    v.state = Some(TaskState::Rejected);
                });
                keys_of(&rid, rejected);
            }
            let last = match second {
                Some(keys) => {
                    let id = format!("{ctx}-2");
                    put(&id, &ctx, Some(&first_id), mode, &|_| {});
                    keys_of(&id, keys);
                    id
                }
                None => first_id,
            };
            assert_eq!(facts_of(&req, &last).spend_used_up, used_up, "row {i}");
        }
    }

    /// #625: `spend_used_up` counts the attempts of the task off the chain
    /// too: a sibling of the chain's second attempt, and what hangs off it.
    #[test]
    fn spend_used_up_counts_the_siblings_of_the_chain() {
        let (_dir, req) = facts_harness();
        let peer = req.device_id().clone();
        let usd = |s: &str| s.parse::<batonly_core::types::Usd>().unwrap();
        let key = |cid: &str, local: &str, spent: &str| {
            let row = json!({
                "credential_id": cid, "name": cid, "local_id": local, "peer": peer.as_str(),
                "deadline_ms": 1, "state": "deleted", "created_ms": 1,
                "usage_usd": spent,
            });
            req.store
                .set_meta(&format!("{}{cid}", mode2::LEDGER), &row.to_string())
                .unwrap();
        };
        let put = |id: &str, of: Option<&str>| {
            let mut v = failed_attempt(&req, id, "sib", of);
            v.mode = 2;
            v.caps.spend_usd = Some(usd("1.00"));
            v.touch();
            req.store.put_task(&v).unwrap();
        };
        // A (spent 0.30), its resubmission B (0.20) and another one, S
        // (0.25), with S's own resubmission T (0.25).
        put("sib-a", None);
        put("sib-b", Some("sib-a"));
        put("sib-s", Some("sib-a"));
        put("sib-t", Some("sib-s"));
        key("ka", "sib-a", "0.30");
        key("kb", "sib-b", "0.20");
        assert!(!facts_of(&req, "sib-b").spend_used_up, "0.50 of 1.00");
        key("ks", "sib-s", "0.25");
        assert!(!facts_of(&req, "sib-b").spend_used_up, "0.75 of 1.00");
        key("kt", "sib-t", "0.25");
        assert!(facts_of(&req, "sib-b").spend_used_up, "1.00 of 1.00");
    }

    /// #625: a sibling's live key counts at its whole limit, so the app does
    /// not offer a resubmission that `remaining_caps` would refuse for the
    /// cap; what hangs off a rejected sibling counts; and a tree past the
    /// walk limit leaves nothing.
    #[test]
    fn spend_used_up_counts_live_keys_and_deeper_attempts() {
        let (_dir, req) = facts_harness();
        let peer = req.device_id().clone();
        let usd = |s: &str| s.parse::<batonly_core::types::Usd>().unwrap();
        let key = |cid: &str, local: &str, spent: &str, limit: &str, state: &str| {
            let row = json!({
                "credential_id": cid, "name": cid, "local_id": local, "peer": peer.as_str(),
                "deadline_ms": 1, "state": state, "created_ms": 1,
                "usage_usd": spent, "limit_usd": limit,
            });
            req.store
                .set_meta(&format!("{}{cid}", mode2::LEDGER), &row.to_string())
                .unwrap();
        };
        let put = |id: &str, of: Option<&str>, rejected: bool| {
            let mut v = failed_attempt(&req, id, "live", of);
            v.mode = 2;
            v.caps.spend_usd = Some(usd("1.00"));
            if rejected {
                v.state = Some(TaskState::Rejected);
            }
            v.touch();
            req.store.put_task(&v).unwrap();
        };
        put("liv-a", None, false);
        put("liv-b", Some("liv-a"), false);
        put("liv-s", Some("liv-a"), false);
        key("ka", "liv-a", "0.30", "0.30", "deleted");
        key("kb", "liv-b", "0.20", "0.20", "deleted");
        assert!(!facts_of(&req, "liv-b").spend_used_up, "0.50 left");
        // S's live key may still be charged its whole limit (0.25 spent of
        // 0.50): 0.30 + 0.20 + 0.50 = 1.00.
        key("ks", "liv-s", "0.25", "0.50", "live");
        assert!(facts_of(&req, "liv-b").spend_used_up);
        // A smaller limit leaves something.
        key("ks", "liv-s", "0.25", "0.40", "live");
        assert!(!facts_of(&req, "liv-b").spend_used_up);
        // An attempt under a rejected one counts at its live limit.
        put("liv-r", Some("liv-a"), true);
        put("liv-g", Some("liv-r"), false);
        key("kg", "liv-g", "0", "0.10", "live");
        assert!(facts_of(&req, "liv-b").spend_used_up, "0.30+0.20+0.40+0.10");
        // A tree past the walk limit leaves nothing, whatever it spent.
        let (_dir, req) = facts_harness();
        let put = |id: &str, of: Option<&str>| {
            let mut v = failed_attempt(&req, id, "big", of);
            v.mode = 2;
            v.caps.spend_usd = Some(usd("1.00"));
            v.touch();
            req.store.put_task(&v).unwrap();
        };
        put("big-a", None);
        put("big-b", Some("big-a"));
        for n in 0..10 {
            put(&format!("big-s{n}"), Some("big-a"));
        }
        assert!(
            !facts_of(&req, "big-b").spend_used_up,
            "10 siblings, none spent"
        );
        for n in 10..300 {
            put(&format!("big-s{n}"), Some("big-a"));
        }
        assert!(facts_of(&req, "big-b").spend_used_up, "300 siblings");
    }

    /// A status event about task `t` in `state`, with `fields` as its
    /// Batonly metadata.
    fn status_event(state: batonly_core::a2a::TaskState, fields: Value) -> Change {
        use batonly_core::a2a::{TaskStatus, TaskStatusUpdateEvent};
        let mut metadata = Map::new();
        metadata.insert(TASK_EXTENSION.into(), fields);
        Change::Event(Box::new(StreamResponse::StatusUpdate(
            TaskStatusUpdateEvent {
                task_id: "t".into(),
                context_id: "c".into(),
                status: TaskStatus {
                    state,
                    message: None,
                    timestamp: None,
                },
                metadata: Some(metadata),
            },
        )))
    }

    /// #399: A takes `code` first, else the `reason` B mirrors; an unknown
    /// code-shaped value is kept (the front end words it as a plain
    /// failure), a value that is not code-shaped is no reason.
    #[test]
    fn a_task_reason_is_read_from_code_first_then_reason() {
        use batonly_core::a2a::TaskState as Wire;
        let reason_of = |fields: Value| {
            let mut v = view();
            v.state = Some(TaskState::Working);
            apply(
                &mut v,
                status_event(Wire::Failed, fields),
                EventEffect::State,
            );
            (v.reason.clone(), v.resubmittable)
        };
        let both = json!({"code": "reply_check_unavailable", "reason": "runtime_error",
            "resubmittable": true});
        assert_eq!(
            reason_of(both),
            (Some("reply_check_unavailable".into()), Some(true))
        );
        assert_eq!(
            reason_of(json!({"reason": "runtime_error"})).0.as_deref(),
            Some("runtime_error")
        );
        assert_eq!(
            reason_of(json!({"code": "runtime_error"})).0.as_deref(),
            Some("runtime_error")
        );
        // Withheld stays not resubmittable whichever field carries it.
        for fields in [
            json!({"code": "reply_withheld", "resubmittable": true}),
            json!({"reason": "reply_withheld", "resubmittable": true}),
        ] {
            assert_eq!(
                reason_of(fields),
                (Some("reply_withheld".into()), Some(false))
            );
        }
        // A later build's code: kept as a code, no words of its own.
        assert_eq!(
            reason_of(json!({"code": "a_later_code"})).0.as_deref(),
            Some("a_later_code")
        );
        // Not a code: no reason, and `reason` is not read in its place.
        assert_eq!(
            reason_of(json!({"code": "Not a code", "reason": "runtime_error"})).0,
            None
        );
        // A `code` that is not a string is no code: `reason` is read.
        for code in [json!(7), json!(null), json!({"a": 1}), json!(["x"])] {
            assert_eq!(
                reason_of(json!({"code": code, "reason": "runtime_error"}))
                    .0
                    .as_deref(),
                Some("runtime_error")
            );
        }
        // Withheld is never resubmittable, even when `code` is garbage and
        // only `reason` names it (the reason itself is then not taken).
        for code in [json!("Not a code"), json!(7), json!(null)] {
            let (reason, resubmittable) =
                reason_of(json!({"code": code, "reason": "reply_withheld", "resubmittable": true}));
            assert_eq!(resubmittable, Some(false), "{code}");
            assert_eq!(reason.is_some(), !code.is_string(), "{code}");
        }
        // A-only codes are never taken from B, in either field.
        assert_eq!(reason_of(json!({"code": "undelivered"})).0, None);
        assert_eq!(reason_of(json!({"reason": "undelivered"})).0, None);
    }

    /// B's `resubmitted_as` marks a task only once it has ended, and only
    /// for an attempt A holds that resubmits it (#386).
    #[test]
    fn resubmitted_as_counts_only_for_an_ended_task_and_an_attempt_a_holds() {
        use batonly_core::a2a::TaskState as Wire;
        let held = |task_id: &str, of: &str| HeldAttempt {
            task_id: task_id.into(),
            resubmit_of: of.into(),
        };
        // (state before, event state, effect, held, marked)
        let rows = [
            // Ended, attempt held: marked, also on an event that can't
            // change the state any more.
            (
                Some(TaskState::Failed),
                Wire::Failed,
                EventEffect::ContentOnly,
                vec![held("t2", "l")],
                true,
            ),
            (
                Some(TaskState::Working),
                Wire::Failed,
                EventEffect::State,
                vec![held("t2", "l")],
                true,
            ),
            // Not held, held under another ID, or resubmitting another task.
            (
                Some(TaskState::Failed),
                Wire::Failed,
                EventEffect::ContentOnly,
                vec![],
                false,
            ),
            (
                Some(TaskState::Failed),
                Wire::Failed,
                EventEffect::ContentOnly,
                vec![held("t3", "l")],
                false,
            ),
            (
                Some(TaskState::Failed),
                Wire::Failed,
                EventEffect::ContentOnly,
                vec![held("t2", "other")],
                false,
            ),
            // Not ended: an open task is never marked.
            (
                Some(TaskState::Working),
                Wire::Working,
                EventEffect::State,
                vec![held("t2", "l")],
                false,
            ),
            (
                None,
                Wire::Working,
                EventEffect::State,
                vec![held("t2", "l")],
                false,
            ),
        ];
        for (i, (before, state, effect, held, marked)) in rows.into_iter().enumerate() {
            let mut v = view();
            v.state = before;
            let ch = status_event(state, json!({"resubmitted_as": "t2"}));
            assert!(apply_with(&mut v, ch, effect, &held));
            assert_eq!(v.resubmitted, marked, "row {i}");
        }
    }

    /// Which held attempts an event names: only A's own tasks from that
    /// peer with B's named ID, and the store is read only when the event
    /// names one.
    #[test]
    fn held_attempts_are_those_of_the_peer_named_in_resubmitted_as() {
        use batonly_core::a2a::TaskState as Wire;
        let peer: DeviceId = "A".repeat(43).parse().unwrap();
        let other: DeviceId = "E".repeat(43).parse().unwrap();
        let task = |p: &DeviceId, tid: &str, of: Option<&str>| {
            let mut v = view();
            v.agent_key = format!("{p}/a");
            v.task_id = Some(tid.into());
            v.resubmit_of = of.map(str::to_owned);
            v.state = Some(TaskState::Working);
            v
        };
        let mut rejected = task(&peer, "t2", Some("r"));
        rejected.state = Some(TaskState::Rejected);
        let mut undelivered = task(&peer, "t2", Some("u"));
        undelivered.task_id = None;
        undelivered.state = None;
        undelivered.reason = Some(crate::model::reason::UNDELIVERED.into());
        let tasks = vec![
            task(&peer, "t2", Some("l")),
            task(&other, "t2", Some("x")),
            task(&peer, "t3", Some("y")),
            task(&peer, "t2", None),
            rejected,
            undelivered,
        ];
        let named = status_event(Wire::Failed, json!({"resubmitted_as": "t2"}));
        let mut asked = None;
        let got = held_attempts(Some(&named), &peer, |ctx| {
            asked = Some(ctx.to_owned());
            tasks.clone()
        });
        assert_eq!(
            got,
            vec![HeldAttempt {
                task_id: "t2".into(),
                resubmit_of: "l".into()
            }]
        );
        assert_eq!(asked.as_deref(), Some("c"), "the event's conversation");
        let plain = status_event(Wire::Failed, json!({}));
        let none = held_attempts(Some(&plain), &peer, |_| panic!("not read"));
        assert_eq!(none, []);
        let none = held_attempts(None, &peer, |_| panic!("not read"));
        assert_eq!(none, []);
    }

    /// `waiting_on` (#449): B's code while the task waits (`earlier_task`
    /// in SUBMITTED, also right after B approved it), cleared when it
    /// leaves the waiting states; text that isn't a code is never kept.
    #[test]
    fn waiting_on_follows_the_waiting_states() {
        use batonly_core::a2a::TaskState as Wire;
        // (events in order: state, waiting_on) -> waiting_on after
        type Events<'a> = &'a [(Wire, Option<&'a str>)];
        let rows: &[(Events<'_>, Option<&str>)] = &[
            (
                &[(Wire::Submitted, Some("earlier_task"))],
                Some("earlier_task"),
            ),
            (
                &[
                    (Wire::AuthRequired, Some("provider")),
                    (Wire::Submitted, Some("earlier_task")),
                ],
                Some("earlier_task"),
            ),
            (
                &[
                    (Wire::Submitted, Some("earlier_task")),
                    (Wire::Working, None),
                ],
                None,
            ),
            // A stale code on a state that doesn't wait is dropped.
            (
                &[
                    (Wire::Submitted, Some("earlier_task")),
                    (Wire::Working, Some("earlier_task")),
                ],
                None,
            ),
            (
                &[(Wire::InputRequired, Some("requester"))],
                Some("requester"),
            ),
            // An unknown code is kept (the generic wait); text isn't.
            (
                &[(Wire::Submitted, Some("something_new"))],
                Some("something_new"),
            ),
            (&[(Wire::Submitted, Some("Waiting for Bob!"))], None),
        ];
        for (i, (events, want)) in rows.iter().enumerate() {
            let mut v = view();
            for (state, waiting) in *events {
                let fields = match waiting {
                    Some(w) => json!({"waiting_on": w}),
                    None => json!({}),
                };
                apply(&mut v, status_event(*state, fields), EventEffect::State);
            }
            assert_eq!(v.waiting_on.as_deref(), *want, "row {i}");
        }
        let mut v = view();
        apply(
            &mut v,
            status_event(Wire::Submitted, json!({"waiting_on": "earlier_task"})),
            EventEffect::State,
        );
        assert_eq!(v.status, crate::model::DisplayStatus::QueuedAtB);
    }

    /// `waiting_until` (instances.md § 6.1): B's bound on a wait, kept
    /// beside `waiting_on` while the task waits, as A writes times;
    /// cleared when the task leaves the waiting states, or when an event
    /// no longer carries it; anything that isn't an RFC 3339 UTC time is
    /// dropped.
    #[test]
    #[allow(clippy::too_many_lines)] // one table
    fn waiting_until_is_kept_with_waiting_on() {
        use batonly_core::a2a::TaskState as Wire;
        // (events in order: state, fields) -> (waiting_on, waiting_until) after
        type Events = Vec<(Wire, Value)>;
        let at = "2026-11-19T10:00:00Z";
        let rows: Vec<(Events, Option<&str>, Option<&str>)> = vec![
            (
                vec![(
                    Wire::Submitted,
                    json!({"waiting_on": "payer_switch", "waiting_until": at}),
                )],
                Some("payer_switch"),
                Some(at),
            ),
            (
                vec![(
                    Wire::Submitted,
                    json!({"waiting_on": "runtime_busy",
                    "waiting_until": "2026-11-19T10:00:00.250Z"}),
                )],
                Some("runtime_busy"),
                Some("2026-11-19T10:00:00.250Z"),
            ),
            // A bound with no `waiting_on` isn't kept: it goes with it.
            (
                vec![(Wire::Submitted, json!({"waiting_until": at}))],
                None,
                None,
            ),
            // An unknown code is still a wait, so its bound is kept.
            (
                vec![(
                    Wire::Submitted,
                    json!({"waiting_on": "something_new", "waiting_until": at}),
                )],
                Some("something_new"),
                Some(at),
            ),
            (
                vec![(Wire::Submitted, json!({"waiting_on": "runtime_starting"}))],
                Some("runtime_starting"),
                None,
            ),
            // Not a time A takes.
            (
                vec![(
                    Wire::Submitted,
                    json!({"waiting_on": "payer_switch",
                    "waiting_until": "2026-11-19T10:00:00+01:00"}),
                )],
                Some("payer_switch"),
                None,
            ),
            (
                vec![(
                    Wire::Submitted,
                    json!({"waiting_on": "payer_switch",
                    "waiting_until": "tomorrow"}),
                )],
                Some("payer_switch"),
                None,
            ),
            (
                vec![(
                    Wire::Submitted,
                    json!({"waiting_on": "payer_switch",
                    "waiting_until": 1_795_000_000}),
                )],
                Some("payer_switch"),
                None,
            ),
            // Cleared on leaving the waiting states, even if repeated.
            (
                vec![
                    (
                        Wire::Submitted,
                        json!({"waiting_on": "payer_switch", "waiting_until": at}),
                    ),
                    (Wire::Working, json!({"waiting_until": at})),
                ],
                None,
                None,
            ),
            // A later wait without a bound drops the old one.
            (
                vec![
                    (
                        Wire::Submitted,
                        json!({"waiting_on": "runtime_busy", "waiting_until": at}),
                    ),
                    (Wire::Submitted, json!({"waiting_on": "skill_update"})),
                ],
                Some("skill_update"),
                None,
            ),
            (
                vec![(
                    Wire::InputRequired,
                    json!({"waiting_on": "requester", "waiting_until": at}),
                )],
                Some("requester"),
                Some(at),
            ),
        ];
        for (i, (events, on, until)) in rows.iter().enumerate() {
            let mut v = view();
            for (state, fields) in events {
                apply(
                    &mut v,
                    status_event(*state, fields.clone()),
                    EventEffect::State,
                );
            }
            assert_eq!(
                (v.waiting_on.as_deref(), v.waiting_until.as_deref()),
                (*on, *until),
                "row {i}"
            );
        }
    }

    /// At a flip to `shared` (instances.md § 6.1 step 3) B sends an
    /// earlier resubmittable `FAILED` again with `resubmittable: false`:
    /// A takes the changed flag on the ended task (its reason stays), and
    /// a later `true` never brings the offer back.
    #[test]
    fn a_failed_sent_again_takes_resubmittable_false() {
        use batonly_core::a2a::TaskState as Wire;
        let mut v = view();
        apply(
            &mut v,
            status_event(
                Wire::Failed,
                json!({"reason": "interrupted", "resubmittable": true}),
            ),
            EventEffect::State,
        );
        assert_eq!(v.resubmittable, Some(true));
        apply(
            &mut v,
            status_event(
                Wire::Failed,
                json!({"reason": "interrupted", "resubmittable": false}),
            ),
            EventEffect::State,
        );
        assert_eq!(v.resubmittable, Some(false));
        assert_eq!(v.reason.as_deref(), Some("interrupted"));
        apply(
            &mut v,
            status_event(
                Wire::Failed,
                json!({"reason": "interrupted", "resubmittable": true}),
            ),
            EventEffect::State,
        );
        assert_eq!(v.resubmittable, Some(false));
    }

    /// #846: B's reply check ends a task `reply_withheld` (never offered
    /// again, even if B's wire says true or says nothing) or
    /// `reply_check_unavailable` (as B says); a code A doesn't know stays
    /// a plain failure with B's `resubmittable` as sent; a reason that is
    /// not code-shaped is no reason.
    #[test]
    fn reply_check_reasons_set_the_resubmit_offer_and_unknown_codes_stay_plain() {
        use batonly_core::a2a::TaskState as Wire;
        let failed = |meta: Value| {
            let mut v = view();
            apply(&mut v, status_event(Wire::Failed, meta), EventEffect::State);
            v
        };
        for meta in [
            json!({"reason": "reply_withheld", "resubmittable": true}),
            json!({"reason": "reply_withheld", "resubmittable": false}),
            json!({"reason": "reply_withheld"}),
        ] {
            let v = failed(meta);
            assert_eq!(v.reason.as_deref(), Some("reply_withheld"));
            assert_eq!(v.resubmittable, Some(false));
        }
        let v = failed(json!({"reason": "reply_check_unavailable", "resubmittable": true}));
        assert_eq!(v.reason.as_deref(), Some("reply_check_unavailable"));
        assert_eq!(v.resubmittable, Some(true));
        let v = failed(json!({"reason": "reply_check_next_gen", "resubmittable": true}));
        assert_eq!(v.reason.as_deref(), Some("reply_check_next_gen"));
        assert_eq!(v.resubmittable, Some(true));
        let v = failed(json!({"reason": "Reply withheld: x", "resubmittable": false}));
        assert_eq!(v.reason, None);
        assert_eq!(v.resubmittable, Some(false));
    }

    /// `context_restarted` from any event or snapshot, sticky, and never
    /// a reason to notify.
    #[test]
    fn context_restarted_is_sticky_from_any_event() {
        use batonly_core::a2a::TaskState as Wire;
        let snapshot = |restarted: Value| {
            let task: Task = serde_json::from_value(json!({
                "id": "t", "contextId": "c", "status": {"state": "TASK_STATE_WORKING"},
                "metadata": {TASK_EXTENSION: {"context_restarted": restarted}}
            }))
            .unwrap();
            Change::Event(Box::new(StreamResponse::Task(task)))
        };
        // (changes in order, restarted after)
        let rows: Vec<(Vec<(Change, EventEffect)>, bool)> = vec![
            (vec![(snapshot(json!(true)), EventEffect::State)], true),
            (
                vec![(snapshot(json!(true)), EventEffect::ContentOnly)],
                true,
            ),
            (
                vec![(
                    status_event(Wire::Working, json!({"context_restarted": true})),
                    EventEffect::State,
                )],
                true,
            ),
            (
                vec![
                    (snapshot(json!(true)), EventEffect::State),
                    (snapshot(json!(false)), EventEffect::State),
                    (status_event(Wire::Completed, json!({})), EventEffect::State),
                ],
                true,
            ),
            (vec![(snapshot(json!(false)), EventEffect::State)], false),
            (vec![(snapshot(json!("true")), EventEffect::State)], false),
            (
                vec![(status_event(Wire::Working, json!({})), EventEffect::State)],
                false,
            ),
        ];
        for (i, (changes, want)) in rows.into_iter().enumerate() {
            let mut v = view();
            for (ch, effect) in changes {
                apply(&mut v, ch, effect);
            }
            assert_eq!(v.context_restarted, want, "row {i}");
            assert!(!v.wants_attention() || v.state == Some(TaskState::Completed));
        }
        // It survives the store (stored, not derived).
        let store = Store::open_in_memory().unwrap();
        let mut v = view();
        apply(&mut v, snapshot(json!(true)), EventEffect::State);
        store.put_task(&v).unwrap();
        assert!(store.task("l").unwrap().unwrap().context_restarted);
    }

    /// A heartbeat (#408): `beat` in a `WORKING` status event, at `at` (ms).
    fn beat_event(n: u64, at: Option<i64>) -> Change {
        use batonly_core::a2a::TaskState as Wire;
        let mut ch = status_event(Wire::Working, json!({"beat": n}));
        if let Change::Event(ev) = &mut ch
            && let StreamResponse::StatusUpdate(s) = ev.as_mut()
        {
            s.status.timestamp = at.map(Timestamp::from_unix_millis);
        }
        ch
    }

    /// #408: a heartbeat records when A last heard the turn runs, from
    /// B's time but never later than A's clock and never backwards; it
    /// leaves the status line and the time of the last change of a
    /// `WORKING` task alone, moves a task A had not seen start to
    /// `WORKING`, and says nothing once the task ended.
    #[test]
    fn a_heartbeat_records_the_last_sign_of_life_and_nothing_else() {
        use batonly_core::a2a::TaskState as Wire;
        let now = i64::try_from(now_ms()).unwrap();
        let mut v = view();
        apply(
            &mut v,
            status_event(Wire::Working, json!({})),
            EventEffect::State,
        );
        v.status_message = Some("B's connector: started".into());
        v.updated_at = "2026-01-01T00:00:00Z".into();
        let version = v.version;
        assert!(apply(
            &mut v,
            beat_event(1, Some(now - 30_000)),
            EventEffect::State
        ));
        assert_eq!(
            v.last_sign_of_life_at,
            Some(crate::clock::rfc3339(u64::try_from(now - 30_000).unwrap()))
        );
        assert_eq!(v.state, Some(TaskState::Working));
        assert_eq!(v.status_message.as_deref(), Some("B's connector: started"));
        assert_eq!(v.updated_at, "2026-01-01T00:00:00Z");
        assert!(v.version > version, "published");
        // An older one (late) does not move it back; one from B's future is
        // taken at A's clock.
        apply(
            &mut v,
            beat_event(2, Some(now - 90_000)),
            EventEffect::ContentOnly,
        );
        assert_eq!(
            v.last_sign_of_life_at,
            Some(crate::clock::rfc3339(u64::try_from(now - 30_000).unwrap()))
        );
        apply(
            &mut v,
            beat_event(3, Some(now + 3_600_000)),
            EventEffect::State,
        );
        let at: Timestamp = v.last_sign_of_life_at.as_deref().unwrap().parse().unwrap();
        assert!(at.unix_millis() <= i64::try_from(now_ms()).unwrap());
        // A task A had not seen start: the heartbeat says it runs.
        let mut w = view();
        apply(&mut w, beat_event(1, None), EventEffect::State);
        assert_eq!(w.state, Some(TaskState::Working));
        assert!(w.last_sign_of_life_at.is_some());
        // Ended: a heartbeat that comes late changes nothing.
        let mut x = view();
        apply(
            &mut x,
            status_event(Wire::Completed, json!({})),
            EventEffect::State,
        );
        let before = x.clone();
        assert!(!apply(
            &mut x,
            beat_event(9, None),
            EventEffect::ContentOnly
        ));
        assert_eq!(x, before);
        // It survives the store.
        let store = Store::open_in_memory().unwrap();
        store.put_task(&v).unwrap();
        assert_eq!(
            store.task("l").unwrap().unwrap().last_sign_of_life_at,
            v.last_sign_of_life_at
        );
    }

    /// #408: an A without the heartbeat reads B's metadata member by
    /// member: a `beat` or `turn_ended` member it does not know changes
    /// nothing else, and values of the wrong type are no heartbeat and no
    /// turn end.
    #[test]
    fn unknown_or_malformed_heartbeat_members_are_ignored() {
        use batonly_core::a2a::TaskState as Wire;
        let fields: Map<String, Value> =
            serde_json::from_value(json!({"beat": 3, "turn_ended": true, "later": {"x": 1}}))
                .unwrap();
        // The members the rest of the parser reads are unaffected.
        assert!(fields.get("reason").is_none());
        assert!(!is_beat(
            &serde_json::from_value(json!({"beat": "3"})).unwrap()
        ));
        assert!(!is_beat(
            &serde_json::from_value(json!({"beat": -1})).unwrap()
        ));
        assert!(!is_beat(&serde_json::from_value(json!({})).unwrap()));
        let mut v = view();
        apply(
            &mut v,
            status_event(Wire::Working, json!({"beat": "3"})),
            EventEffect::State,
        );
        assert_eq!(v.state, Some(TaskState::Working));
        assert_eq!(v.last_sign_of_life_at, None);
        let mut f = view();
        apply(
            &mut f,
            status_event(
                Wire::Failed,
                json!({"reason": "interrupted", "runtime_may_continue": true, "turn_ended": "yes"}),
            ),
            EventEffect::State,
        );
        assert_eq!(f.runtime_may_continue, Some(true));
        assert!(!f.turn_ended);
    }

    /// #408: `turn_ended: true` on an ended task clears
    /// `runtime_may_continue` (and the wait it gives), from the event that
    /// says so, which repeats the ended state with the old flag, from a
    /// snapshot, or arriving before the end it follows; sticky. Not on an
    /// open task.
    #[test]
    fn turn_ended_clears_runtime_may_continue() {
        use batonly_core::a2a::TaskState as Wire;
        let interrupted =
            json!({"reason": "interrupted", "resubmittable": true, "runtime_may_continue": true});
        let mut ended = interrupted.clone();
        ended["turn_ended"] = json!(true);
        let mut v = view();
        apply(
            &mut v,
            status_event(Wire::Failed, interrupted.clone()),
            EventEffect::State,
        );
        assert!(v.may_still_run_turn());
        assert!(v.may_continue_until.is_some());
        assert!(apply(
            &mut v,
            status_event(Wire::Failed, ended.clone()),
            EventEffect::ContentOnly
        ));
        assert_eq!(v.runtime_may_continue, Some(false));
        assert!(v.turn_ended);
        assert!(!v.may_still_run_turn());
        assert_eq!(v.may_continue_until, None);
        // A later snapshot with the old flag does not bring it back.
        let task: Task = serde_json::from_value(json!({
            "id": "t", "contextId": "c", "status": {"state": "TASK_STATE_FAILED"},
            "metadata": {TASK_EXTENSION: interrupted}
        }))
        .unwrap();
        apply(
            &mut v,
            Change::Event(Box::new(StreamResponse::Task(task))),
            EventEffect::ContentOnly,
        );
        assert_eq!(v.runtime_may_continue, Some(false));
        // The end and the turn's end in one (the restated event came first).
        let mut w = view();
        apply(
            &mut w,
            status_event(Wire::Failed, ended.clone()),
            EventEffect::State,
        );
        assert_eq!(w.runtime_may_continue, Some(false));
        assert!(w.turn_ended);
        // From a snapshot (`GetTask`).
        let snap: Task = serde_json::from_value(json!({
            "id": "t", "contextId": "c", "status": {"state": "TASK_STATE_FAILED"},
            "metadata": {TASK_EXTENSION: ended}
        }))
        .unwrap();
        let mut x = view();
        apply(
            &mut x,
            Change::Event(Box::new(StreamResponse::Task(snap))),
            EventEffect::State,
        );
        assert_eq!(x.runtime_may_continue, Some(false));
        // An open task: not taken.
        let mut y = view();
        apply(
            &mut y,
            status_event(Wire::Working, json!({"turn_ended": true})),
            EventEffect::State,
        );
        assert!(!y.turn_ended);
        // It survives the store.
        let store = Store::open_in_memory().unwrap();
        store.put_task(&v).unwrap();
        let back = store.task("l").unwrap().unwrap();
        assert!(back.turn_ended);
        assert_eq!(back.runtime_may_continue, Some(false));
    }

    /// #408, the expired heartbeat: one A never got (its 5-minute lifetime
    /// ended at the relay) is a hole in B's `seq`. A does not wait for it:
    /// the next event is taken at once and may change the task's state,
    /// the hole only asks for a reconciliation (bounded to one `GetTask`
    /// per task per 10 minutes), and the heartbeat, should it come after
    /// all, changes nothing on the ended task.
    #[test]
    fn an_expired_heartbeat_leaves_a_hole_that_holds_nothing_up() {
        use batonly_core::a2a::TaskState as Wire;
        let s = Store::open_in_memory().unwrap();
        let mut v = view();
        apply(
            &mut v,
            status_event(Wire::Working, json!({})),
            EventEffect::State,
        );
        s.put_task(&v).unwrap();
        let take = |seq: u64, ch: Change| {
            s.receive("B", seq, 0, Some("l"), |_, effect, current| {
                let mut view = current.unwrap();
                apply(&mut view, ch, effect).then_some(view)
            })
            .unwrap()
        };
        let r = take(1, beat_event(1, None));
        assert_eq!((r.seq, r.effect), (SeqOutcome::InOrder, EventEffect::State));
        // Seq 2, the second heartbeat, expired: seq 3 ends the task.
        let r = take(3, status_event(Wire::Completed, json!({})));
        assert_eq!(r.seq, SeqOutcome::Gap { missing: 1 });
        assert_eq!(r.effect, EventEffect::State);
        assert_eq!(
            s.task("l").unwrap().unwrap().state,
            Some(TaskState::Completed)
        );
        // The heartbeat arriving after all fills the hole and changes nothing.
        let r = take(2, beat_event(2, None));
        assert_eq!(r.seq, SeqOutcome::FillsGap);
        assert_eq!(r.effect, EventEffect::ContentOnly);
        assert_eq!(
            s.task("l").unwrap().unwrap().state,
            Some(TaskState::Completed)
        );
    }

    /// starter-tasks.md § 3.4: `starter {used, of}` in the task's Batonly
    /// metadata is "free task n of N", from any event or snapshot; the
    /// first valid value stays, a task with none (or an invalid one) is
    /// not a starter task, and it survives the store.
    #[test]
    #[allow(clippy::too_many_lines, clippy::type_complexity)] // one table
    fn starter_metadata_labels_the_task_and_stays() {
        use crate::model::TaskStarter;
        use batonly_core::a2a::TaskState as Wire;
        let snapshot = |starter: Value| {
            let task: Task = serde_json::from_value(json!({
                "id": "t", "contextId": "c", "status": {"state": "TASK_STATE_WORKING"},
                "metadata": {TASK_EXTENSION: {"starter": starter}}
            }))
            .unwrap();
            Change::Event(Box::new(StreamResponse::Task(task)))
        };
        let free = |used, of| Some(TaskStarter { used, of });
        // (changes in order, starter after)
        let rows: Vec<(Vec<(Change, EventEffect)>, Option<TaskStarter>)> = vec![
            (
                vec![(snapshot(json!({"used": 2, "of": 3})), EventEffect::State)],
                free(2, 3),
            ),
            (
                vec![(
                    snapshot(json!({"used": 2, "of": 3})),
                    EventEffect::ContentOnly,
                )],
                free(2, 3),
            ),
            (
                vec![(
                    status_event(Wire::Working, json!({"starter": {"used": 1, "of": 3}})),
                    EventEffect::State,
                )],
                free(1, 3),
            ),
            // The last of the free tasks.
            (
                vec![(snapshot(json!({"used": 3, "of": 3})), EventEffect::State)],
                free(3, 3),
            ),
            // The first value stays: a later event never changes or clears it.
            (
                vec![
                    (snapshot(json!({"used": 1, "of": 3})), EventEffect::State),
                    (snapshot(json!({"used": 2, "of": 3})), EventEffect::State),
                    (snapshot(json!({"used": 0, "of": 0})), EventEffect::State),
                    (status_event(Wire::Completed, json!({})), EventEffect::State),
                ],
                free(1, 3),
            ),
            // An invalid value is skipped; the next valid one is taken.
            (
                vec![
                    (snapshot(json!({"used": 0, "of": 3})), EventEffect::State),
                    (snapshot(json!({"used": 2, "of": 3})), EventEffect::State),
                ],
                free(2, 3),
            ),
            // Not a starter task: no key, or a value that isn't `{used, of}`.
            (
                vec![(status_event(Wire::Working, json!({})), EventEffect::State)],
                None,
            ),
            (vec![(snapshot(json!(null)), EventEffect::State)], None),
            (vec![(snapshot(json!(true)), EventEffect::State)], None),
            (vec![(snapshot(json!([2, 3])), EventEffect::State)], None),
            (
                vec![(snapshot(json!({"used": 2})), EventEffect::State)],
                None,
            ),
            (vec![(snapshot(json!({"of": 3})), EventEffect::State)], None),
            (
                vec![(snapshot(json!({"used": 0, "of": 3})), EventEffect::State)],
                None,
            ),
            (
                vec![(snapshot(json!({"used": 4, "of": 3})), EventEffect::State)],
                None,
            ),
            (
                vec![(snapshot(json!({"used": 1, "of": 101})), EventEffect::State)],
                None,
            ),
            (
                vec![(snapshot(json!({"used": "2", "of": 3})), EventEffect::State)],
                None,
            ),
            (
                vec![(snapshot(json!({"used": 1.5, "of": 3})), EventEffect::State)],
                None,
            ),
            (
                vec![(snapshot(json!({"used": -1, "of": 3})), EventEffect::State)],
                None,
            ),
        ];
        for (i, (changes, want)) in rows.into_iter().enumerate() {
            let mut v = view();
            for (ch, effect) in changes {
                apply(&mut v, ch, effect);
            }
            assert_eq!(v.starter, want, "row {i}");
        }
        // It survives the store (stored, not derived), and a task stored
        // without it reads as not a starter task.
        let store = Store::open_in_memory().unwrap();
        let mut v = view();
        apply(
            &mut v,
            snapshot(json!({"used": 2, "of": 3})),
            EventEffect::State,
        );
        store.put_task(&v).unwrap();
        assert_eq!(store.task("l").unwrap().unwrap().starter, free(2, 3));
        let mut old = serde_json::to_value(view()).unwrap();
        old.as_object_mut().unwrap().remove("starter");
        assert_eq!(
            serde_json::from_value::<crate::model::TaskView>(old)
                .unwrap()
                .starter,
            None
        );
    }

    /// #231: B withdraws a resubmission it offered (no wall-clock time
    /// left) with a repeat of the task's FAILED; A stops offering it.
    #[test]
    fn resubmittable_false_withdraws_the_offer_on_a_task_that_already_ended() {
        use batonly_core::a2a::{TaskStatus, TaskStatusUpdateEvent};
        let mut v = view();
        v.state = Some(TaskState::Failed);
        v.resubmittable = Some(true);
        let mut fields = Map::new();
        fields.insert("reason".into(), json!("interrupted"));
        fields.insert("resubmittable".into(), json!(false));
        let mut metadata = Map::new();
        metadata.insert(TASK_EXTENSION.into(), Value::Object(fields));
        let ev = StreamResponse::StatusUpdate(TaskStatusUpdateEvent {
            task_id: "t".into(),
            context_id: "c".into(),
            status: TaskStatus {
                state: batonly_core::a2a::TaskState::Failed,
                message: None,
                timestamp: None,
            },
            metadata: Some(metadata),
        });
        assert!(apply(
            &mut v,
            Change::Event(Box::new(ev)),
            EventEffect::ContentOnly
        ));
        assert_eq!(v.resubmittable, Some(false));
        assert!(!v.resubmitted);
    }

    #[test]
    fn a_response_seen_twice_adds_one_timeline_line() {
        let mut v = view();
        let ch = || Change::Response {
            method: "CancelTask".into(),
            result: None,
            error: Some(RpcFailure {
                code: -32001,
                message: "task not found".into(),
                reason: None,
            }),
        };
        apply(&mut v, ch(), EventEffect::State);
        apply(&mut v, ch(), EventEffect::ContentOnly);
        assert_eq!(v.timeline.len(), 1);
    }

    #[test]
    fn a_failed_seal_queues_nothing_and_uses_no_seq() {
        let store = Store::open_in_memory().unwrap();
        let v = view();
        let out = |id| Outgoing {
            envelope_id: id,
            peer: "p",
            local_id: Some("l"),
            require: &[],
            created_ms: 1,
        };
        let r = store.queue_envelope(Some(&v), &[("k".into(), "v".into())], &out("e1"), |_| {
            Err("no key".into())
        });
        assert!(matches!(r, Err(StoreError::Seal(_))));
        assert!(store.task("l").unwrap().is_none(), "the view is not kept");
        assert!(store.meta("k").unwrap().is_none(), "nor the meta");
        assert_eq!(store.outbox_pending().unwrap().len(), 0);
        let seq = store
            .queue_envelope(Some(&v), &[], &out("e2"), |s| {
                Ok(vec![u8::try_from(s).unwrap()])
            })
            .unwrap();
        assert_eq!(seq, 1, "the failed seal used no seq");
        assert!(store.task("l").unwrap().is_some());
        assert_eq!(store.outbox_pending().unwrap()[0].bytes, [1]);
    }

    #[test]
    fn a_receive_against_newer_state_is_refused() {
        let store = Store::open_in_memory().unwrap();
        let mut refuse = |_: Option<&str>| None;
        let r = store
            .receive_checked(
                "p",
                1,
                1,
                Some(("state", &mut refuse)),
                &[("doc".into(), "x".into())],
                None,
                |_, _, _| None,
            )
            .unwrap();
        assert!(r.is_none());
        assert!(store.meta("doc").unwrap().is_none(), "nothing written");
    }

    #[test]
    fn an_artifact_that_arrives_again_keeps_where_a_saved_it() {
        use batonly_core::a2a::{Artifact as A2aArtifact, Part};
        let wire = |text: &str| A2aArtifact {
            artifact_id: "r".into(),
            name: Some("report".into()),
            description: None,
            parts: vec![Part::text(text)],
            metadata: None,
            extensions: Vec::new(),
        };
        let other = A2aArtifact {
            artifact_id: "n".into(),
            name: Some("notes".into()),
            description: None,
            parts: vec![Part::text("n")],
            metadata: None,
            extensions: Vec::new(),
        };
        let mut v = view();
        v.artifacts.clear();
        assert!(add_artifacts(&mut v, &[wire("one"), other.clone()]));
        v.artifacts[0].local_path = Some("/saved/report".into());
        // The same artifact again (a Task snapshot, GetTask): nothing changes.
        assert!(!add_artifacts(&mut v, &[wire("one"), other]));
        assert_eq!(v.artifacts[0].local_path.as_deref(), Some("/saved/report"));
        // A changed one replaces it in place; the saved copy is stale.
        assert!(add_artifacts(&mut v, &[wire("two")]));
        assert_eq!(v.artifacts[0].name, "report");
        assert_eq!(v.artifacts[0].local_path, None);
        assert_eq!(v.artifacts.len(), 2);
    }

    #[test]
    fn the_receiver_state_is_pruned_and_a_pruned_id_stays_expired() {
        use batonly_core::crypto::{DeviceKey, EncKeyRing, EncryptionSecret};
        use batonly_core::envelope::{
            ErrorCode, Opened, SKEW_MS, SealParams, new_envelope_id, seal,
        };

        let a = DeviceKey::from_seed(&[1; 32]);
        let b = DeviceKey::from_seed(&[2; 32]);
        let a_id = a.device_id();
        let t0: Timestamp = "2026-11-12T14:02:30Z".parse().unwrap();
        let ring = EncKeyRing::with_current(
            &a,
            EncryptionSecret::from_bytes([3; 32]),
            t0.plus_seconds(-86_400),
        );
        let a_pk = ring.current().secret.public_key();
        let peer = b.device_id();
        let is_paired = |d: &DeviceId| *d == peer;
        let seal_at = |at: Timestamp, seq: u64| {
            let p = SealParams {
                sender: &b,
                to: &a_id,
                recipient_enc_pk: &a_pk,
                id: new_envelope_id(at).unwrap(),
                ts: u64::try_from(at.unix_millis()).unwrap(),
                ttl: 60,
            };
            let body = format!(r#"{{"v":1,"seq":{seq},"type":"peer.ping","body":{{}}}}"#);
            seal(&p, body.as_bytes()).unwrap().to_vec()
        };
        let open_at = |bytes: &[u8], state: &ReceiverState, now: Timestamp| {
            envelope::open(
                bytes,
                &OpenContext {
                    me: &a_id,
                    keys: &ring,
                    is_paired: &is_paired,
                    provisional: &batonly_core::envelope::no_provisional,
                    state,
                    now,
                },
            )
        };

        let mut stored: Option<String> = None;
        let mut state = ReceiverState::default();
        let mut first = Vec::new();
        for seq in 1..=50 {
            let bytes = seal_at(t0, seq);
            let o: Opened = open_at(&bytes, &state, t0).unwrap();
            let (text, st) = commit_to_receiver_state(stored.as_deref(), &o, t0).unwrap();
            (stored, state) = (Some(text), st);
            if seq == 1 {
                first = bytes;
            }
        }
        assert_eq!(state.seen.len(), 50);
        let horizon_before = state.seen.horizon_ms();

        // Past the first fifty's freshness window: the next envelope's commit
        // prunes them.
        let later = Timestamp::from_unix_millis(t0.unix_millis() + 60_000 + SKEW_MS + 1);
        let bytes = seal_at(later, 51);
        let o = open_at(&bytes, &state, later).unwrap();
        let (text, st) = commit_to_receiver_state(stored.as_deref(), &o, later).unwrap();
        (stored, state) = (Some(text), st);
        assert!(stored.is_some());
        assert_eq!(state.seen.len(), 1, "only the newest is kept");
        assert!(state.seen.horizon_ms() > horizon_before);

        // A replay of a pruned envelope is refused as expired, even with the
        // clock back at its own time.
        let r = open_at(&first, &state, t0).unwrap_err();
        assert_eq!(r.code, ErrorCode::Expired);
    }

    /// #230: B's caps from its events, through the real receive path (the
    /// store works out the effect from the per-peer `seq`, then `apply`).
    mod b_caps {
        use super::*;
        use crate::store::{EventEffect, Store};

        fn status(state: &str, at: &str, meta: &Value) -> Change {
            let ev: StreamResponse = serde_json::from_value(json!({"statusUpdate": {
                "taskId": "b1", "contextId": "c",
                "status": {"state": state, "timestamp": at},
                "metadata": {TASK_EXTENSION: meta},
            }}))
            .unwrap();
            Change::Event(Box::new(ev))
        }

        fn sent(caps: Caps) -> Store {
            let store = Store::open_in_memory().unwrap();
            let mut v = view();
            v.caps = caps;
            v.touch();
            store.put_task(&v).unwrap();
            store
        }

        fn recv(store: &Store, seq: u64, ch: Change) -> EventEffect {
            store
                .receive_with_meta("p", seq, 1, &[], Some("l"), |_, effect, cur| {
                    let mut v = cur?;
                    if !apply(&mut v, ch, effect) {
                        return None;
                    }
                    v.touch();
                    Some(v)
                })
                .unwrap()
                .effect
        }

        fn task(store: &Store) -> TaskView {
            store.task("l").unwrap().unwrap()
        }

        const T0: &str = "2026-01-02T10:00:00Z";

        #[test]
        fn a_task_without_a_wall_clock_cap_gets_bs_ceiling() {
            let store = sent(Caps::default());
            let first = json!({"grant_id": "g", "mode": 1, "caps": {"wall_clock_s": 14_400}});
            recv(&store, 1, status("TASK_STATE_WORKING", T0, &first));
            let t = task(&store);
            assert_eq!(t.effective_caps().wall_clock_s, Some(14_400));
            assert_eq!(t.caps, Caps::default(), "A's own caps are kept apart");
            assert_eq!(t.wall_clock_started_at.as_deref(), Some(T0));
            assert_eq!(
                t.wall_clock_ends_at().as_deref(),
                Some("2026-01-02T14:00:00Z")
            );
            // A later event without caps (most of B's) keeps them.
            recv(
                &store,
                2,
                status(
                    "TASK_STATE_INPUT_REQUIRED",
                    "2026-01-02T10:05:00Z",
                    &json!({}),
                ),
            );
            let t = task(&store);
            assert_eq!(t.effective_caps().wall_clock_s, Some(14_400));
            assert_eq!(
                t.wall_clock_started_at.as_deref(),
                Some(T0),
                "the first start"
            );
        }

        #[test]
        fn bs_caps_only_tighten_as_own() {
            let own = Caps {
                spend_usd: Some("0.50".parse().unwrap()),
                wall_clock_s: Some(600),
                turns: Some(10),
            };
            let store = sent(own.clone());
            let looser = json!({"caps": {"spend_usd": "5.00", "wall_clock_s": 14_400, "turns": 3}});
            recv(&store, 1, status("TASK_STATE_WORKING", T0, &looser));
            let t = task(&store);
            let held = t.effective_caps();
            assert_eq!(held.spend_usd, own.spend_usd, "B can't raise A's spend cap");
            assert_eq!(held.wall_clock_s, Some(600), "nor the wall clock");
            assert_eq!(held.turns, Some(3), "a lower one holds");
            assert_eq!(t.caps, own);
            // Mode 1: B leaves out the caps it doesn't enforce; A's stay.
            recv(
                &store,
                2,
                status(
                    "TASK_STATE_WORKING",
                    T0,
                    &json!({"caps": {"wall_clock_s": 300}}),
                ),
            );
            let held = task(&store).effective_caps();
            assert_eq!(held.spend_usd, own.spend_usd);
            assert_eq!(held.wall_clock_s, Some(300));
            assert_eq!(
                held.turns,
                Some(3),
                "B's lower turns stay: its caps only go down"
            );
        }

        #[test]
        fn bs_caps_only_go_down_whatever_order_events_arrive_in() {
            let store = sent(Caps::default());
            let caps = |w: u64| json!({"caps": {"wall_clock_s": w}});
            assert_eq!(
                recv(&store, 5, status("TASK_STATE_WORKING", T0, &caps(600))),
                EventEffect::State
            );
            // An older event arriving late (a lower seq) with higher caps
            // changes nothing.
            assert_eq!(
                recv(&store, 3, status("TASK_STATE_WORKING", T0, &caps(14_400))),
                EventEffect::ContentOnly
            );
            assert_eq!(task(&store).effective_caps().wall_clock_s, Some(600));
            // Nor does a newer one: B never raises an attempt's caps.
            recv(&store, 6, status("TASK_STATE_WORKING", T0, &caps(900)));
            assert_eq!(task(&store).effective_caps().wall_clock_s, Some(600));
            // A lower one holds (B lowered its ceiling, #231).
            recv(&store, 7, status("TASK_STATE_WORKING", T0, &caps(300)));
            assert_eq!(task(&store).effective_caps().wall_clock_s, Some(300));
            recv(&store, 8, status("TASK_STATE_COMPLETED", T0, &caps(1200)));
            let t = task(&store);
            assert_eq!(t.state, Some(TaskState::Completed));
            assert_eq!(t.effective_caps().wall_clock_s, Some(300));
        }

        fn said(state: &str, text: &str, meta: &Value) -> Change {
            let ev: StreamResponse = serde_json::from_value(json!({"statusUpdate": {
                "taskId": "b1", "contextId": "c",
                "status": {"state": state, "timestamp": T0,
                    "message": {"messageId": "m", "role": "ROLE_AGENT", "parts": [{"text": text}]}},
                "metadata": {TASK_EXTENSION: meta},
            }}))
            .unwrap();
            Change::Event(Box::new(ev))
        }

        /// #231: B lowers its ceiling on a running task and repeats the
        /// task's current state with the new caps. A lowers the caps and
        /// adds nothing to the timeline; the status stays the same, so the
        /// app doesn't notify again (it notifies on a status change).
        #[test]
        fn a_repeated_state_with_lower_caps_only_lowers_them() {
            let store = sent(Caps::default());
            let first = json!({"caps": {"wall_clock_s": 14_400}, "wall_clock_started_at": T0});
            recv(&store, 1, said("TASK_STATE_WORKING", "Started", &first));
            // The agent says something in between.
            let msg: StreamResponse = serde_json::from_value(json!({"message": {
                "messageId": "a1", "role": "ROLE_AGENT", "parts": [{"text": "Reading the files"}]}}))
            .unwrap();
            recv(&store, 2, Change::Event(Box::new(msg)));
            let before = task(&store);
            let lowered = json!({"caps": {"wall_clock_s": 3600}, "wall_clock_started_at": T0});
            recv(&store, 3, said("TASK_STATE_WORKING", "Started", &lowered));
            let t = task(&store);
            assert_eq!(t.effective_caps().wall_clock_s, Some(3600));
            assert_eq!(t.timeline, before.timeline, "no repeated line");
            assert_eq!(t.status, before.status);
            assert_eq!(
                t.wall_clock_ends_at().as_deref(),
                Some("2026-01-02T11:00:00Z")
            );

            // The same while A is asked a question.
            recv(
                &store,
                4,
                said(
                    "TASK_STATE_INPUT_REQUIRED",
                    "Which file?",
                    &json!({"reason": "awaiting_requester_input", "waiting_on": "requester"}),
                ),
            );
            let before = task(&store);
            let agent_lines = |t: &TaskView| {
                t.timeline
                    .iter()
                    .filter(|e| e.speaker == Speaker::Agent)
                    .count()
            };
            let lowered = json!({"reason": "awaiting_requester_input", "waiting_on": "requester",
                "caps": {"wall_clock_s": 1800}, "wall_clock_started_at": T0});
            recv(
                &store,
                5,
                said("TASK_STATE_INPUT_REQUIRED", "Which file?", &lowered),
            );
            let t = task(&store);
            assert_eq!(t.effective_caps().wall_clock_s, Some(1800));
            assert_eq!(agent_lines(&t), agent_lines(&before), "not asked again");
            assert_eq!(t.timeline, before.timeline);
            assert_eq!(
                (t.status, t.waiting_on.clone()),
                (before.status, before.waiting_on.clone())
            );
            // A new question with the same state still shows.
            recv(
                &store,
                6,
                said("TASK_STATE_INPUT_REQUIRED", "And which folder?", &json!({})),
            );
            assert_eq!(agent_lines(&task(&store)), agent_lines(&before) + 1);
        }

        #[test]
        fn garbage_caps_are_ignored() {
            let store = sent(Caps {
                spend_usd: Some("1.00".parse().unwrap()),
                ..Caps::default()
            });
            recv(
                &store,
                1,
                status(
                    "TASK_STATE_WORKING",
                    T0,
                    &json!({"caps": {"wall_clock_s": 600}}),
                ),
            );
            let bad = [
                json!("600"),
                json!([600]),
                json!(null),
                json!({"wall_clock_s": 0}),
                json!({"wall_clock_s": 2_592_001}),
                json!({"wall_clock_s": -5}),
                json!({"wall_clock_s": "60"}),
                json!({"turns": 0}),
                json!({"turns": 100_001}),
                json!({"spend_usd": "abc"}),
                json!({"spend_usd": "0"}),
                json!({"spend_usd": 0.1}),
            ];
            for (i, c) in bad.iter().enumerate() {
                recv(
                    &store,
                    2 + i as u64,
                    status("TASK_STATE_WORKING", T0, &json!({ "caps": c })),
                );
                let t = task(&store);
                assert_eq!(
                    t.b_caps,
                    Some(Caps {
                        wall_clock_s: Some(600),
                        ..Caps::default()
                    }),
                    "{c}"
                );
                assert_eq!(t.state, Some(TaskState::Working), "the event still applies");
            }
            assert_eq!(
                reported_caps(
                    json!({"caps": {"wall_clock_s": 60, "extra": 1}})
                        .as_object()
                        .unwrap()
                ),
                Some(Caps {
                    wall_clock_s: Some(60),
                    ..Caps::default()
                }),
                "an unknown field is left out, as for any cap object"
            );
        }

        #[test]
        fn b_cant_move_the_start_of_its_wall_clock_later_than_now() {
            let store = sent(Caps::default());
            recv(
                &store,
                1,
                status(
                    "TASK_STATE_WORKING",
                    "2099-01-01T00:00:00Z",
                    &json!({"caps": {"wall_clock_s": 60}}),
                ),
            );
            let t = task(&store);
            let start = t.wall_clock_started_at.clone().unwrap();
            assert!(start.as_str() < "2099", "{start}");
            let end = t.wall_clock_ends_at().unwrap();
            assert!(
                end.parse::<Timestamp>().unwrap().unix_millis()
                    <= i64::try_from(now_ms()).unwrap() + 61_000,
                "{end}"
            );
        }

        /// Review of #236: B sends `caps` only on the first event, which can
        /// arrive after a later one.
        #[test]
        fn a_first_event_that_arrives_late_still_brings_bs_caps_and_start() {
            let store = sent(Caps::default());
            let later = "2026-01-02T10:05:00Z";
            assert_eq!(
                recv(
                    &store,
                    2,
                    status("TASK_STATE_INPUT_REQUIRED", later, &json!({}))
                ),
                EventEffect::State
            );
            let t = task(&store);
            assert_eq!(t.b_caps, None);
            assert_eq!(t.wall_clock_started_at.as_deref(), Some(later), "a bound");
            let first = json!({"caps": {"wall_clock_s": 14_400}, "wall_clock_started_at": T0});
            assert_eq!(
                recv(&store, 1, status("TASK_STATE_WORKING", T0, &first)),
                EventEffect::ContentOnly
            );
            let t = task(&store);
            assert_eq!(t.state, Some(TaskState::InputRequired), "state unchanged");
            assert_eq!(t.effective_caps().wall_clock_s, Some(14_400));
            assert_eq!(
                t.wall_clock_started_at.as_deref(),
                Some(T0),
                "moved earlier"
            );
            // A late event never moves it later.
            recv(
                &store,
                3,
                status("TASK_STATE_WORKING", "2026-01-02T11:00:00Z", &json!({})),
            );
            assert_eq!(task(&store).wall_clock_started_at.as_deref(), Some(T0));
        }

        /// A `Task` snapshot's timestamp is its latest transition, not the
        /// start: B's `wall_clock_started_at` gives the start.
        #[test]
        fn a_task_snapshot_takes_the_start_from_bs_wall_clock_started_at() {
            let store = sent(Caps::default());
            let snapshot = Change::Response {
                method: "GetTask".into(),
                result: Some(json!({"id": "b1", "contextId": "c",
                    "status": {"state": "TASK_STATE_INPUT_REQUIRED", "timestamp": "2026-01-02T10:30:00Z"},
                    "metadata": {TASK_EXTENSION: {"caps": {"wall_clock_s": 3600}, "wall_clock_started_at": T0}}})),
                error: None,
            };
            recv(&store, 1, snapshot);
            let t = task(&store);
            assert_eq!(t.wall_clock_started_at.as_deref(), Some(T0));
            assert_eq!(
                t.wall_clock_ends_at().as_deref(),
                Some("2026-01-02T11:00:00Z")
            );
        }

        #[test]
        fn b_cant_start_the_wall_clock_before_a_sent_the_task() {
            let store = Store::open_in_memory().unwrap();
            let mut v = view();
            v.created_at = "2026-01-02T09:00:00Z".into();
            v.touch();
            store.put_task(&v).unwrap();
            let early = json!({"caps": {"wall_clock_s": 3600}, "wall_clock_started_at": "1970-01-01T00:00:00Z"});
            recv(
                &store,
                1,
                status("TASK_STATE_WORKING", "1970-01-01T00:00:01Z", &early),
            );
            assert_eq!(
                task(&store).wall_clock_started_at.as_deref(),
                Some("2026-01-02T09:00:00Z")
            );

            // A resubmission's start is the first attempt's: at most its
            // wall-clock cap before this attempt was sent.
            let store = Store::open_in_memory().unwrap();
            let mut v = view();
            v.created_at = "2026-01-02T12:00:00Z".into();
            v.resubmit_of = Some("old".into());
            v.touch();
            store.put_task(&v).unwrap();
            let caps = json!({"caps": {"wall_clock_s": 14_400}, "wall_clock_started_at": "1970-01-01T00:00:00Z"});
            recv(&store, 1, status("TASK_STATE_SUBMITTED", T0, &caps));
            assert_eq!(
                task(&store).wall_clock_started_at.as_deref(),
                Some("2026-01-02T08:00:00Z")
            );
            let first = json!({"wall_clock_started_at": T0});
            recv(
                &store,
                2,
                status("TASK_STATE_WORKING", "2026-01-02T12:00:01Z", &first),
            );
            assert_eq!(
                task(&store).wall_clock_started_at.as_deref(),
                Some("2026-01-02T08:00:00Z")
            );
        }

        #[test]
        fn an_invalid_cap_field_drops_only_that_field() {
            let caps = |c: Value| reported_caps(json!({ "caps": c }).as_object().unwrap());
            assert_eq!(
                caps(json!({"spend_usd": "0.00", "wall_clock_s": 600, "turns": 0})),
                Some(Caps {
                    wall_clock_s: Some(600),
                    ..Caps::default()
                }),
                "B's own arithmetic can leave a spend of 0.00"
            );
            assert_eq!(
                caps(json!({"spend_usd": "0.25", "wall_clock_s": "600", "turns": 7})),
                Some(Caps {
                    spend_usd: Some("0.25".parse().unwrap()),
                    turns: Some(7),
                    ..Caps::default()
                })
            );
            assert_eq!(caps(json!({"spend_usd": "0", "turns": -1})), None);
        }

        #[test]
        fn a_resubmission_keeps_the_first_start_and_follow_ups_ask_for_as_own() {
            let mut old = view();
            old.state = Some(TaskState::Failed);
            old.b_caps = Some(Caps {
                wall_clock_s: Some(14_400),
                ..Caps::default()
            });
            old.wall_clock_started_at = Some(T0.into());
            let next = resubmit::next_attempt(&old);
            assert_eq!(next.wall_clock_started_at.as_deref(), Some(T0));
            assert_eq!(
                next.b_caps, None,
                "the new attempt's own come with its events"
            );
            assert_eq!(next.caps, Caps::default(), "A's own, not B's ceiling");
        }
    }
}
