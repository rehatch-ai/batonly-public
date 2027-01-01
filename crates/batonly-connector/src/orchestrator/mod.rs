//! Task orchestration: the A2A server A talks to, in front of one runtime
//! adapter ([task-lifecycle.md](../../../docs/protocol/task-lifecycle.md)).
//!
//! [`Orchestrator::handle_request`] takes an inbound `a2a.request` body,
//! already decrypted and verified by the envelope side (#11), and:
//! - de-duplicates by `messageId` and runs admission (#13 policy engine);
//! - mints the task IDs A sees and the runtime context per A context;
//! - rebuilds the runtime's message from an allowlist
//!   ([`crate::passthrough`]);
//! - checkpoints, hands the task to the [`RuntimeAdapter`] and follows it by
//!   stream or poll, mapping runtime states to A2A states (an interrupted
//!   task is `FAILED` with `reason: "interrupted"`);
//! - stores results durably the moment the runtime completes, moving large
//!   content to blobs;
//! - writes every outbound payload in the same transaction as the change it
//!   reports, then hands it to the [`Outbox`].
//!
//! Control paths: cancel by A or B, B's approvals (#16), revocation plans
//! from [`crate::revocation`], timeouts and caps in [`Orchestrator::tick`],
//! restart reconciliation in [`Orchestrator::reconcile_on_start`], and
//! automatic resubmission of interrupted tasks through [`InterruptHook`]
//! ([`AutoResubmit`], #43).

mod approval;
pub mod card_limits;
mod card_lookups;
mod card_times;
mod card_timing;
pub use copies::{CopyGate, CopyStart, HoldScope, reserved_context_id};
mod context_queue;
mod control;
pub use control::{PauseJob, Replacing, Revocation, RevocationCommit, RevocationJob, StopJob};
mod copies;
mod drive;
pub mod friends_key;
mod heartbeat;
mod inbound;
mod mode2;
mod mode3;
pub use mode3::{Mode3Host, Mode3Turn};
mod restart;
mod resubmit;
mod starter_ctl;
pub use starter_ctl::{StarterBudgetView, StarterPairView};

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use batonly_core::a2a::{
    Credential, Message, StreamResponse, TASK_EXTENSION, Task, TaskState, TaskStatus,
    TaskStatusUpdateEvent,
};
use batonly_core::grant::Caps;
use batonly_core::types::{DeviceId, Mode, Timestamp, Uuid7};
use serde_json::{Map, Value, json};
use tokio::task::JoinHandle;

use crate::audit::{AuditError, AuditEvent, AuditLog, log_path};
use crate::blob::BlobStore;
use crate::clock::Clock;
use crate::ids::new_id;
use crate::outbox::{Outbound, Outbox, OutboxError, OutboxMessage};
use crate::policy::AgentOffer;
use crate::revocation::GrantChangeError;
use crate::runtime::{Readiness, RuntimeAdapter};
use crate::store::{Consumption, StoreError, TaskRecord, TaskStore};

pub use restart::ReconcileReport;

/// How many times a revocation's audit record may fail to be written
/// before `grant.revoke` is sent anyway, with the grant's log set aside
/// and a new one started (audit CN-05). The revocation's first run counts,
/// then each retry: on the tick (every 2 s), at start, or B's own
/// `grant revoke`.
pub const REVOCATION_AUDIT_ATTEMPTS: u32 = 3;

/// The most open tasks with unreadable stored records the tick ends at
/// once (audit CN-10). More than this are more likely records from another
/// build than damage, so none of them is ended and an error is logged.
pub const UNREADABLE_TASKS_LIMIT: usize = 5;

/// How long admission waits for `proxy.register` while it holds the
/// admission lock. A revoke's commit waits for that lock, so this bounds the
/// delay a stuck proxy can cause it. On a timeout the task is refused with a
/// connector fault (A may resubmit), nothing is stored and the key, if it
/// landed, is stopped. The real proxy's `register` takes no await, so it
/// never comes near this.
///
/// One second: the real `register` has no await, so any wait at all means a
/// broken proxy. The lock is FIFO and at most four `SendMessage` admissions
/// run at once, so a revoke (or any other holder of the lock) waits at most
/// four of these behind stuck registers. A proxy whose `register` really
/// awaits would want a circuit breaker (refuse the next admissions at once
/// after a timeout); the real one cannot time out, so there is none yet.
pub const REGISTER_TIMEOUT: Duration = Duration::from_secs(1);

/// Tunables. [`Config::default`] follows the spec.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)] // independent switches
pub struct Config {
    /// Inline result text per event before content moves to blobs (128 KiB).
    pub inline_result_limit: usize,
    /// An empty `COMPLETED` this soon after the runtime started is
    /// `runtime_not_ready` (60 s).
    pub runtime_not_ready_window_s: i64,
    /// How long a runtime cancel may take before the core reports it as not
    /// stopped (45 s). This is the hard bound on a stop: OpenClaw's stop
    /// runs the CLI a few times and gives up after its own `stop_wait`
    /// (20 s) only between CLI calls, each of which may take up to the
    /// CLI's `call_timeout`.
    pub cancel_timeout: Duration,
    /// How long [`Orchestrator::reconcile_on_start`] waits for the runtime
    /// to become ready.
    pub ready_wait: Duration,
    /// How often it checks.
    pub ready_poll: Duration,
    /// Consecutive failed polls before a task fails `runtime_unavailable`.
    pub max_poll_errors: u32,
    /// Attempts in one resubmission chain, the first included. An
    /// interrupted task at this attempt is not resubmittable.
    pub max_attempts: u32,
    /// Start attempts (the first, then one per [`Orchestrator::tick`]) that
    /// may find the runtime unavailable before the task fails
    /// `runtime_unavailable`.
    pub start_retries: u32,
    /// How long a task may wait in `SUBMITTED` for a runtime that keeps
    /// reporting it is warming up before it fails `runtime_unavailable`
    /// (resubmittable), like one whose runtime is down (10 minutes; real
    /// runtimes take 10-60 s). Counted from the first start attempt that
    /// found the runtime warming up, in this process.
    pub warm_up_limit: Duration,
    /// A gap longer than this between two start attempts that found the
    /// runtime warming up (the computer slept, or the connector was
    /// stopped in a debugger) starts the warm-up count again, so a sleep
    /// does not use up [`Self::warm_up_limit`] (2 minutes; the daemon
    /// ticks every 2 s).
    pub warm_up_gap: Duration,
    /// C61 (#1462): while sharing runs and no readiness was asked for this
    /// long (no task started), [`Orchestrator::tick`] asks once, so a
    /// lockdown refusal (a switch turned back on, an unreviewed release)
    /// reaches the status and the log within it without waiting for a
    /// card. One ask at a time, never more often than this after the last
    /// one ended. `None`: not watched (the orchestrator's own tests); the
    /// daemon sets [`READINESS_WATCH_EVERY`].
    pub readiness_watch: Option<Duration>,
    /// Largest file from A, bytes (the Agent Card's `limits.max_file_bytes`).
    pub max_file_bytes: u64,
    /// Most files in one message from A.
    pub max_files: usize,
    /// Where per-grant audit logs go; `None` disables auditing (tests).
    pub audit_dir: Option<PathBuf>,
    /// Most audit log handles kept open at once (each holds a file and a
    /// lock); the least recently used is closed first.
    pub max_open_audit_logs: usize,
    /// How long an automatic Mode 2 resubmission waits for A's first key
    /// before it ends `FAILED` (`credential_missing`, resubmittable), at
    /// most what is left of its wall-clock cap (10 minutes).
    pub key_wait: Duration,
    /// How often it asks A again while it waits (60 s).
    pub key_request_every: Duration,
    /// The wall-clock ceiling, seconds: the maximum for a grant that sets
    /// no wall-clock cap for the agent. At admission a task asking for none
    /// gets it (it is in the task's caps metadata) and one asking for more
    /// is refused; the timers hold a task admitted before the ceiling
    /// existed to it as well ([`Orchestrator::wall_clock_cap`]). `None`
    /// (the spec's reading, and tests): no ceiling. The daemon sets it from `connector.toml`
    /// (`[caps] default_wall_clock_s`, 4 hours by default).
    pub default_wall_clock_s: Option<u64>,
    /// The device's data directory, to name peers in B's notices
    /// ([`crate::notices`]); `None`: device IDs only.
    pub data_dir: Option<PathBuf>,
    /// The slack in a waiting task's per-blocker safety bound (#449): from
    /// the blocker's start, the longest it can run by B's settings
    /// (approval wait, wall clock, input wait) plus this, after which the
    /// waiting task fails `context_busy_timeout`, resubmittable (1 hour).
    pub context_busy_slack: Duration,
    /// How long after an earlier task ended a later one in its runtime
    /// context waits for the adapter to see the context idle, when that
    /// task's turn might still run (a stop not seen to work,
    /// `runtime_may_continue`), before A's context leaves that runtime
    /// context for a fresh one and the waiting tasks go there (#449; 10
    /// minutes, well past [`Self::cancel_timeout`]).
    pub turn_end_grace: Duration,
    /// The longest a task waits behind earlier tasks in its runtime
    /// context in all, however many there are (#449): then it fails
    /// `context_busy_timeout`, resubmittable (72 hours).
    pub total_wait_limit: Duration,
    /// Mode 1 tasks run in sessions of [`Deps::proxy`], the Mode 1 proxy
    /// (#284): started, completed, stopped and ended by cap reasons as
    /// Mode 2 tasks are, one at a time per shared profile (O22), with
    /// usage records `payer: "provider"`. Off (no Mode 1 proxy, as with
    /// OpenClaw): Mode 1 has no session.
    pub mode1_metered: bool,
    /// The connector's data directory, for Mode 3 template checks
    /// ([`crate::mode3::template::mode3_template_ok`]). `None` in tests
    /// that do not test templates.
    pub connector_dir: Option<PathBuf>,
    /// Whether the relay advertises the `stream` feature, as the start
    /// value of what [`Orchestrator::set_relay_stream`] keeps current: the
    /// daemon sets it from each relay hello. Mode 3 requires it; `false` by
    /// default.
    pub relay_stream: bool,
    /// Whether B serves Mode 3 tasks (mode3.md § 14). Even then a Mode 3
    /// task is admitted only with a [`Mode3Host`] installed
    /// ([`Orchestrator::set_mode3_host`]): one without cannot run it, so
    /// `served` stays false. `false` by default.
    pub mode3_served: bool,
    /// The runtime this connector runs Mode 3 attempts on: admission
    /// admits a Mode 3 task only for an agent whose enabled template is one
    /// for it. Hermes by default; the daemon sets OpenClaw when it installs
    /// the OpenClaw attempt host.
    pub mode3_runtime: crate::mode3::Mode3Runtime,
    /// Mode 3 connector-wide concurrency limit (`[mode3] max_concurrent`,
    /// default 2).
    pub max_mode3_concurrent: u64,
    /// Mode 3 per-peer concurrency limit (`[mode3] max_per_peer`,
    /// default 1).
    pub max_mode3_per_peer: u64,
    /// B's daily starter budget (`[starter] daily_budget_usd`, default
    /// "2.00"; "0" pauses starter tasks).
    pub starter_daily_budget_usd: batonly_core::types::Usd,
    /// B's starter key is bound to the proxy and a starter session can
    /// start. The daemon sets it from the **bound** key (`[starter]` with its
    /// variable set, on a `[mode2]` proxy), never from the parsed section
    /// alone; without it every starter candidate is `starter_unavailable`.
    pub starter_configured: bool,
    /// B's local offset from UTC in seconds, for the starter budget day;
    /// `None` (or unreadable) means UTC.
    pub starter_utc_offset_s: Option<i64>,
    /// Read B's local offset from the operating system at every use (the
    /// daemon sets it), so the budget day follows B's clock through a
    /// daylight-saving change; then [`Self::starter_utc_offset_s`] is not
    /// used. Off by default (a fixed offset, UTC when `None`).
    pub starter_local_offset: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            inline_result_limit: crate::passthrough::MAX_INLINE_RESULT_BYTES,
            runtime_not_ready_window_s: 60,
            cancel_timeout: Duration::from_secs(45),
            ready_wait: Duration::from_secs(300),
            ready_poll: Duration::from_secs(1),
            max_poll_errors: 20,
            max_attempts: 4,
            start_retries: 3,
            warm_up_limit: Duration::from_secs(600),
            warm_up_gap: Duration::from_secs(120),
            readiness_watch: None,
            max_file_bytes: 100 * 1024 * 1024,
            max_files: 10,
            audit_dir: None,
            max_open_audit_logs: 64,
            key_wait: Duration::from_secs(600),
            key_request_every: Duration::from_secs(60),
            default_wall_clock_s: None,
            data_dir: None,
            mode1_metered: false,
            connector_dir: None,
            relay_stream: false,
            mode3_served: false,
            mode3_runtime: crate::mode3::Mode3Runtime::Hermes,
            max_mode3_concurrent: 2,
            max_mode3_per_peer: 1,
            starter_daily_budget_usd: "2.00".parse().expect("a valid amount"),
            starter_configured: false,
            starter_utc_offset_s: None,
            starter_local_offset: false,
            context_busy_slack: Duration::from_hours(1),
            turn_end_grace: Duration::from_mins(10),
            total_wait_limit: Duration::from_hours(72),
        }
    }
}

/// How often the tick looks for starter units whose ended task never got
/// its final usage record ([`crate::starter::STARTER_FINAL_WAIT_S`]).
const STARTER_SETTLE_SCAN_MS: i64 = 30_000;

/// How long a starter task may stay open with its session stopped (its
/// terminal commit failed) before the tick ends it, in seconds. Longer than
/// the longest runtime stop (60 s), so a cap kill still stopping the runtime
/// is not taken for an orphan (12Q-B-12).
const STARTER_ORPHAN_AFTER_S: i64 = 90;

/// One task's wait for a runtime that is warming up
/// ([`Config::warm_up_limit`]).
#[derive(Debug, Clone, Copy)]
struct WarmUpWait {
    /// When the count started.
    since: Timestamp,
    /// The latest start attempt that found the runtime warming up.
    last: Timestamp,
}

/// The durable "this cancel overtook its `SendMessage`" marks (#289). A
/// by-`messageId` `CancelTask` that finds no task writes one, and admission
/// of that `SendMessage` reads it, both under the admission lock and
/// without an await, so one of the two always sees the other: either the
/// task was inserted first (the cancel finds it) or the mark was written
/// first (admission stores the task already `CANCELED`). The daemon keeps
/// the marks in its wire store, where a restart finds them.
pub trait CancelMarks: Send + Sync + 'static {
    /// Whether a live mark exists for `sender`'s message `message_id`.
    fn is_marked(&self, sender: &DeviceId, message_id: &str) -> bool;

    /// Write the mark (a fast local write; failures are logged by the
    /// implementation and mean the cancel is not remembered).
    fn mark(&self, sender: &DeviceId, message_id: &str);
}

/// Phase 2D cards (C18, [card.md](../../../docs/protocol/card.md)): what
/// admission takes from the daemon.
pub trait CardsHook: Send + Sync + 'static {
    /// The sentence record of `grant`'s card `skill` on `agent` (rule 4).
    ///
    /// # Errors
    ///
    /// The record can't be read: admission refuses the pass.
    fn sentence_record(
        &self,
        grant: &Uuid7,
        agent: &str,
        skill: &str,
    ) -> Result<Option<crate::cards::SentenceRecord>, String>;

    /// Send `peer` its current Agent Cards (`card.update`) now, in reaction
    /// to `envelope`: before a rule 4 refusal is answered.
    fn send_cards(&self, peer: &DeviceId, envelope: Option<&str>);
}

/// The Mode 2 proxy boundary (#17). The core hands it A's key and tells it
/// when to stop; it never stores the key itself.
#[async_trait]
pub trait Mode2Proxy: Send + Sync + 'static {
    /// Take A's key for a task. Returns the OS key-store reference to
    /// checkpoint, if the proxy keeps one.
    ///
    /// Admission waits for this under its lock for at most
    /// [`REGISTER_TIMEOUT`], then drops the future and calls
    /// [`Self::stop`] for the task. An implementation must therefore let
    /// no key land after that `stop` (the real proxy keeps the task in
    /// `closed`), and must not hold anything across an await that `stop`
    /// needs.
    async fn register(&self, task_id: &str, credential: &Credential, caps: &Caps)
    -> Option<String>;

    /// Refuse new model calls for the task and close its upstream
    /// connections.
    async fn stop(&self, task_id: &str);

    /// Spend and turns so far.
    async fn consumption(&self, task_id: &str) -> Consumption {
        let _ = task_id;
        Consumption::default()
    }

    /// Whether this proxy can serve a key for this provider, format and
    /// base URL. A key it cannot serve is `credential_missing`.
    fn accepts(&self, credential: &Credential) -> bool {
        let _ = credential;
        true
    }

    /// Start the task's proxy session, just before it first goes
    /// `WORKING`; wall-clock counts from `started_at`. At most one metered
    /// task (Mode 2, or Mode 1 through the Mode 1 proxy, #284) runs per
    /// shared profile (O22): a busy proxy leaves the task `SUBMITTED` until
    /// it is free.
    async fn start(&self, task: &TaskRecord, started_at: Timestamp) -> ProxyStart {
        let _ = (task, started_at);
        ProxyStart::Created
    }

    /// Start a **starter** task's session (starter-tasks.md § 4.4): a
    /// metered Mode 1 session on B's starter key, with the starter caps.
    /// Explicit and refused by default, so a proxy that does not know
    /// starter tasks can never run one with no session and no cap by
    /// falling through to [`Self::start`]'s default (12Q-P-02). The
    /// orchestrator starts a task whose record has `starter` only here,
    /// never through [`Self::start`] or [`Self::resume`]. A starter task
    /// found running after a restart is not resumed (Q3's fallback): it is
    /// stopped and ends `interrupted` (counted, refund-barred, at the full
    /// cap). The restart order of 12Q-P-05 is built (every running task is
    /// dealt with before any queued one starts), but a resumed starter
    /// session would need this method with `quiet = false` and the refund
    /// bar's `max(cap, final)` settlement, and is not built.
    async fn start_starter(&self, task: &TaskRecord, started_at: Timestamp) -> ProxyStart {
        let _ = (task, started_at);
        ProxyStart::Refused("starter sessions are not available".to_owned())
    }

    /// Start a session again for a Mode 1 task the runtime is still
    /// running after a connector restart (#284): its calls are refused
    /// without one. As [`Self::start`], without the wait for a free spell
    /// after the last session (none ran in this process).
    async fn resume(&self, task: &TaskRecord, started_at: Timestamp) -> ProxyStart {
        self.start(task, started_at).await
    }

    /// Replace the task's key (`credential.provide`). Returns whether the
    /// proxy took it; a key it did not take is released `not_needed` and
    /// the task keeps its old one. Once the task's session was completed
    /// or stopped ([`Self::complete_with_record`], [`Self::stop_with_record`])
    /// no key is taken, atomically with that end (#195).
    async fn renew(&self, task_id: &str, credential: &Credential) -> bool {
        let _ = (task_id, credential);
        false
    }

    /// Whether the proxy holds a key for the task (it holds keys in memory
    /// only, so not after a restart).
    fn has_credential(&self, task_id: &str) -> bool {
        let _ = task_id;
        true
    }

    /// [`Self::stop`], returning the session's final signed usage record
    /// if a session ran.
    async fn stop_with_record(&self, task_id: &str) -> Option<Value> {
        self.stop(task_id).await;
        None
    }

    /// [`Self::stop_with_record`] for a task the runtime reported done or
    /// failed: a model call still in flight may finish (bounded) so it is
    /// metered at its true cost, and meanwhile the session stays
    /// registered (a [`Self::stop_with_record`] then ends it at once and
    /// gets the same final record) and refuses a renewed key
    /// ([`Self::renew`] returns false). A returned record with `cap_hit`
    /// set means the proxy had already ended the task's model access, and
    /// the task fails with that reason.
    async fn complete_with_record(&self, task_id: &str) -> Option<Value> {
        self.stop_with_record(task_id).await
    }

    /// Whether the task's session is in [`Self::complete_with_record`]
    /// (its grace, then the wait for the last call's cost): a renewed key
    /// is refused, and the tick's wall-clock and key-expiry kills leave
    /// the task to its driver. True only while that call runs, so it must
    /// end when the call returns or is dropped.
    fn completing(&self, task_id: &str) -> bool {
        let _ = task_id;
        false
    }

    /// Undo the task's latest renewal to `credential_id` (its record could
    /// not be stored): the proxy goes back to the key it replaced. A no-op
    /// if the task's key is no longer that one.
    fn revert_renewal(&self, task_id: &str, credential_id: &str) {
        let _ = (task_id, credential_id);
    }

    /// End the task's session without ending the task: its start could
    /// not be stored, so it stays queued with its key, and may start again.
    /// Unlike [`Self::stop`], the task is not closed to keys.
    async fn stop_session(&self, task_id: &str) {
        self.stop(task_id).await;
    }

    /// Whether a key the task had before its latest renewal is still in
    /// use: a model call admitted with it is still running, or its true
    /// cost is still being fetched with it. The replaced key's
    /// `credential.release` waits until it is not (#195), so A does not
    /// disable a key a call still needs.
    fn replaced_key_in_use(&self, task_id: &str) -> bool {
        let _ = task_id;
        false
    }

    /// Whether the proxy holds a running session for the task. Only a proxy
    /// that knows its sessions (the real one) can refuse a turn for a metered
    /// task whose session did not survive a restart (12Q-B-01). Required:
    /// an implementation that forgets it would turn that lock off, so each
    /// says (a fake that holds no sessions says `true`).
    fn session_alive(&self, task_id: &str) -> bool;

    /// What the task's **starter** session recorded as it ended, typed (its
    /// last failed model call by status and class, never the body, and
    /// whether B's starter key was refused), kept from the moment the
    /// session ended. The connector classes a starter task's end from it
    /// (spec § 3.2), so the verdict does not depend on which message, the
    /// proxy's event or the task's end, is handled first. Read, not taken:
    /// a terminal commit that fails and is tried again still finds it. The
    /// default has none.
    fn session_evidence(&self, task_id: &str) -> SessionEvidence {
        let _ = task_id;
        SessionEvidence::default()
    }

    /// The last failed model call of the task's **other** (not starter)
    /// session, typed, kept from the moment the session ended (#783): for
    /// B's task view only, never for a starter task's classing. The default
    /// has none.
    fn session_failure(&self, task_id: &str) -> Option<batonly_proxy::upstream::UpstreamFailure> {
        let _ = task_id;
        None
    }

    /// The owner's key on friends' cards (C16 part 4): the cause and HTTP
    /// status of its last refusal while no call on it was answered since,
    /// for the owner's notice ([`batonly_proxy::Proxy::friends_key_failed`]).
    /// The default has none.
    fn owner_key_failed(&self) -> Option<(batonly_proxy::friends_key::FriendsKeyCause, u16)> {
        None
    }

    /// Sign a final usage record for a task whose session is gone (it never
    /// started, or the connector restarted): its last known totals, the
    /// next `seq`, and the cap or key reason it ended with.
    fn final_record(&self, task: &TaskRecord) -> Option<Value> {
        let _ = task;
        None
    }
}

/// What a starter session recorded as it ended ([`Mode2Proxy::session_evidence`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionEvidence {
    /// The last model call upstream did not answer with a result: status
    /// and class.
    pub failure: Option<batonly_proxy::upstream::UpstreamFailure>,
    /// B's starter key was refused (401, 402, or a 403 naming the key
    /// limit or a budget): the session's own verdict.
    pub key_failed: bool,
}

/// What [`Mode2Proxy::start`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyStart {
    /// This call started the task's session; the task may start.
    Created,
    /// The task's session was already running (another start of the same
    /// task got there first); this call must not stop it.
    AlreadyRunning,
    /// Another task's session runs on this profile (or one just ended):
    /// stay `SUBMITTED`.
    Busy,
    /// No key for the task (lost in a restart): ask A for one.
    NoCredential,
    /// The session cannot start for this reason; the task fails.
    Refused(String),
}

/// What the Mode 2 proxy reports about a running task
/// ([`Orchestrator::on_proxy_event`]).
#[derive(Debug, Clone, PartialEq)]
pub enum ProxyEvent {
    /// The proxy ended the task's model access with a cap or key reason.
    CapHit(batonly_core::protocol::TaskReason),
    /// The proxy stopped serving the task for another cause.
    Ended {
        /// Human text for A (the task's `detail`); `None` gives A the
        /// generic runtime-error wording, when why is B's to know (#524).
        detail: Option<String>,
        /// Human text for B's log.
        log: String,
        /// Whether A may resubmit.
        resubmittable: bool,
    },
    /// A signed usage record (interim or final).
    Usage(Value),
    /// B's starter key was refused upstream (401, 402, or a 403 naming the
    /// key's limit or a budget; starter-tasks.md § 4.4). Typed: a reason
    /// code and the HTTP status, never the response, so nothing A influenced
    /// can reach a decision here (G-c). Sent once per session.
    StarterKeyFailed {
        /// The reason code.
        reason: batonly_core::protocol::TaskReason,
        /// The HTTP status: 401, 402 or 403.
        status: u16,
    },
    /// The owner's key was refused on a friend's card (C16 part 4), for the
    /// cause OpenRouter's structured fields name: the card is marked. Typed:
    /// the cause and the HTTP status, never the response (G-c). Sent once
    /// per change on the card (the first refusal, and each refusal after an
    /// answered call).
    FriendsKeyFailed {
        /// What stopped the key.
        cause: batonly_proxy::friends_key::FriendsKeyCause,
        /// The HTTP status: 401, 402 or 403.
        status: u16,
    },
    /// The owner's key answered a call on a friend's card (C16 part 4): the
    /// card's mark goes. Sent once per change on the card (the first
    /// answered call, and each one after a refusal). The owner's notice is
    /// read from the proxy, not from these events.
    FriendsServed,
    /// A privacy event for B (#524), such as `mode2_byok_seen`: recorded in
    /// the grant's audit log and on B's log, never sent to A.
    Privacy {
        /// The machine-readable code.
        code: String,
        /// Its parameters.
        params: Value,
    },
}

/// No proxy (Mode 1 only, or tests).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoProxy;

#[async_trait]
impl Mode2Proxy for NoProxy {
    async fn register(&self, _: &str, _: &Credential, _: &Caps) -> Option<String> {
        None
    }
    async fn stop(&self, _: &str) {}
    fn session_alive(&self, _: &str) -> bool {
        // No proxy, no sessions to lose: a task on it is never metered but
        // for a test's, which has none to refuse for.
        true
    }
}

/// Called after a task ends `FAILED` with `interrupted` (or
/// `runtime_not_ready`) and its event is committed, before it is flushed
/// to A; again on restart for a task whose hook had not finished
/// ([`TaskRecord::auto_resubmit_due`]). The hook owns the mark: it clears
/// it when it has decided ([`Orchestrator::decline_auto_resubmit`]), and
/// leaves it on a failure that a later start should retry. A hook that
/// overrides [`Self::interrupted`] must clear it itself, or it runs again
/// on every start.
#[async_trait]
pub trait InterruptHook: Send + Sync + 'static {
    /// `task` is the interrupted task as committed. The default decides
    /// not to resubmit (A's user is asked).
    async fn interrupted(&self, orchestrator: &Orchestrator, task: &TaskRecord) {
        orchestrator.decline_auto_resubmit(&task.task_id);
    }
}

/// See `Inner::resubmit_pause`.
type ResubmitPause = (Arc<tokio::sync::Notify>, Arc<tokio::sync::Semaphore>);

/// Never resubmit automatically: A's user is asked.
#[derive(Debug, Default, Clone, Copy)]
pub struct AskRequester;

#[async_trait]
impl InterruptHook for AskRequester {}

/// The daemon's hook: resubmit an interrupted task by itself when the
/// grant's `restart.auto_resubmit_max` allows another attempt
/// (task-lifecycle.md § Resubmission); otherwise A's user is asked. With
/// `auto_resubmit_max` 0 (the default) it does what [`AskRequester`] does.
#[derive(Debug, Default, Clone, Copy)]
pub struct AutoResubmit;

#[async_trait]
impl InterruptHook for AutoResubmit {
    async fn interrupted(&self, orchestrator: &Orchestrator, task: &TaskRecord) {
        let _ = orchestrator.auto_resubmit(task).await;
    }
}

/// What the orchestrator is built from.
pub struct Deps {
    /// The durable store.
    pub store: TaskStore,
    /// The runtime.
    pub adapter: Arc<dyn RuntimeAdapter>,
    /// Where payloads for A go.
    pub outbox: Arc<dyn Outbox>,
    /// Blob storage.
    pub blobs: Arc<dyn BlobStore>,
    /// The Mode 2 proxy.
    pub proxy: Arc<dyn Mode2Proxy>,
    /// Restart hook (#43).
    pub hook: Arc<dyn InterruptHook>,
    /// Clock.
    pub clock: Arc<dyn Clock>,
    /// What B's setup offers per agent ID.
    pub offers: HashMap<String, AgentOffer>,
    /// Tunables.
    pub config: Config,
    /// Whether a requester's pair is unverified: admission refuses its new
    /// tasks, its answers and its task starts with `peer_unverified`. There
    /// is no default; a host without pairs passes one that says no.
    pub unverified: PeerCheck,
}

/// Orchestrator failures on control paths. Inbound requests never fail:
/// they turn into JSON-RPC errors.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum OrchestratorError {
    /// Store failure.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Audit log failure.
    #[error(transparent)]
    Audit(#[from] AuditError),
    /// Revocation failure.
    #[error(transparent)]
    Grant(#[from] GrantChangeError),
    /// No such task.
    #[error("unknown task")]
    UnknownTask,
    /// No such grant.
    #[error("unknown grant")]
    UnknownGrant,
    /// The task is not in a state this operation applies to.
    #[error("task is {0:?}")]
    WrongState(TaskState),
    /// A revocation of this grant is already running.
    #[error("revocation already in progress")]
    RevocationInProgress,
    /// The runtime did not become ready in time.
    #[error("runtime not ready: {0}")]
    RuntimeNotReady(String),
    /// A step the daemon runs inside a commit's lock section failed; the
    /// commit did not happen.
    #[error("{0}")]
    Failed(String),
    /// A grant was not stored: a revoke, an unpair or an unpairing in
    /// progress overtook the issue that began before it (`superseded`).
    #[error("{0}")]
    Superseded(String),
    /// A grant was not stored: the stored revision is not older
    /// (`stale_revision`).
    #[error("a newer revision of this grant is already stored, so this one was not issued")]
    StaleRevision,
    /// A job (revocation, stop) ended without a result: it panicked or was
    /// cancelled. What it did before is durable; the tick finishes the rest.
    #[error("the job ended before it finished ({0}); the connector finishes it by itself")]
    JobLost(String),
    /// B has paused sharing: the task was not approved, and was canceled
    /// with `sharing_paused`.
    #[error(
        "sharing is paused, so the task was canceled instead (`batonly connector resume` turns sharing back on)"
    )]
    SharingPaused,
    /// B's own device key change stopped serving: the task was not
    /// approved, and was canceled with `provider_key_rotated`.
    #[error(
        "this device is changing its own device key, so the task was canceled instead (`batonly identity rotation` says where it stands)"
    )]
    ProviderRotating,
    /// Approval refused: this many of A's files in the message are not
    /// shown in full (still loading, not loadable, or longer than can be
    /// shown). Nothing changed; the connector keeps loading them.
    #[error(
        "{0} attached file(s) are not shown in full yet, so you have not seen their contents; look at the task again in a moment"
    )]
    FilesNotShown(usize),
    /// Approval refused: the view it names is not the task's current view
    /// (the task or what is shown of it changed). Nothing changed.
    #[error("the task changed since you looked at it; look at it again before approving")]
    ViewChanged,
    /// Approval refused: part of the message can't be shown (a file that is
    /// not text), and the approval did not acknowledge that. Nothing
    /// changed.
    #[error(
        "part of this task can't be shown (a file that is not text); approve it only if you accept that, saying so"
    )]
    UnseenNotAcknowledged,
    /// The requester's pair is unverified: the task was not approved, and
    /// was canceled with `peer_unverified`.
    #[error(
        "this device's pair is unverified, so the task was canceled instead (re-verify it: `batonly pair verify <peer>`)"
    )]
    PeerUnverified,
    /// The requester's pinned encryption key can't be used (it needs
    /// pairing again): the task was not approved, and was canceled with
    /// `peer_key_unusable`.
    #[error(
        "this device's encryption key can't be used, so nothing can be sent to it and the task was canceled instead; it needs pairing again"
    )]
    PeerKeyUnusable,
}

/// How a guarded issue failed ([`Orchestrator::issue_grant_guarded`]).
#[derive(Debug)]
pub enum IssueFailure {
    /// The guard or the store refused: nothing was stored.
    NotStored(OrchestratorError),
    /// The grant is stored and active; a later step (audit, outbox) failed.
    Stored(OrchestratorError),
}

impl IssueFailure {
    /// The error, whichever side of the store it is on.
    #[must_use]
    pub fn into_error(self) -> OrchestratorError {
        match self {
            Self::NotStored(e) | Self::Stored(e) => e,
        }
    }
}

impl OrchestratorError {
    /// A stable code for the failure, for views to key on (never the
    /// message text).
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Store(_) => "store_error",
            Self::Audit(_) => "audit_error",
            Self::Grant(_) => "grant_error",
            Self::UnknownTask => "unknown_task",
            Self::UnknownGrant => "unknown_grant",
            Self::WrongState(_) => "wrong_state",
            Self::RevocationInProgress => "revocation_in_progress",
            Self::RuntimeNotReady(_) => "runtime_not_ready",
            Self::Failed(_) => "failed",
            Self::Superseded(_) => "superseded",
            Self::StaleRevision => "stale_revision",
            Self::JobLost(_) => "job_lost",
            Self::SharingPaused => "sharing_paused",
            Self::ProviderRotating => "provider_rotating",
            Self::FilesNotShown(_) => "files_not_shown",
            Self::ViewChanged => "view_changed",
            Self::UnseenNotAcknowledged => "unseen_not_acknowledged",
            Self::PeerUnverified => "peer_unverified",
            Self::PeerKeyUnusable => "peer_key_unusable",
        }
    }

    /// Parameters of the failure, for views to word it ([`Self::code`]).
    #[must_use]
    pub fn params(&self) -> Value {
        match self {
            Self::FilesNotShown(n) => json!({ "files": n }),
            Self::WrongState(s) => json!({ "state": s.as_str() }),
            _ => json!({}),
        }
    }
}

/// A failed audit write, and whether it failed while appending (`writing`)
/// or while opening and reading the log.
#[derive(Debug)]
struct StagedAuditError {
    writing: bool,
    error: AuditError,
}

/// Whether the log at `path` is the new log of a planned restart, so the
/// stored head `anchor` (the earlier log's) does not apply to it (audit
/// CN-08). All of: the task store marked the restart (`marked`, set before
/// anything moved, so files alone never decide this); the plan names
/// `anchor` as its `prior_head`; the earlier log is no longer at `path`
/// (moved aside, or there was none); and the log there now is empty or
/// begins with the plan.
fn restarted_from(
    marked: bool,
    dir: &std::path::Path,
    path: &std::path::Path,
    grant_id: &Uuid7,
    anchor: &crate::audit::AuditHead,
) -> bool {
    marked && crate::audit::read_restart_plan(path, grant_id).is_some_and(|plan| {
        !restart_waits_to_move(dir, &plan)
            && matches!(&plan, AuditEvent::LogRestarted { prior_head: Some(h), .. } if h == anchor)
            && (log_is_empty(path) || log_begins_with(path, &plan))
    })
}

/// Why [`Orchestrator::restart_audit_log`] failed.
#[derive(Debug)]
pub(super) enum RestartError {
    /// The plan or the log file: the restart did not happen.
    Log(AuditError),
    /// The task store: nothing is decided; try again.
    Store(AuditError),
}

/// Whether a log other than `plan`'s new one is at `path`: a non-empty
/// file (or anything that is not a file) that does not begin with it.
fn holds_other_log(path: &std::path::Path, plan: &AuditEvent) -> bool {
    !log_is_empty(path) && !log_begins_with(path, plan)
}

/// `plan`'s set-aside name, when it has one and nothing is there yet.
fn set_aside_free<'a>(dir: &std::path::Path, plan: &'a AuditEvent) -> Option<&'a str> {
    match plan {
        AuditEvent::LogRestarted {
            set_aside: Some(n), ..
        } if std::fs::symlink_metadata(dir.join(n)).is_err() => Some(n),
        _ => None,
    }
}

/// Whether the log at `path` is missing or empty.
fn log_is_empty(path: &std::path::Path) -> bool {
    std::fs::symlink_metadata(path).map_or(true, |m| m.is_file() && m.len() == 0)
}

/// Whether the planned restart `plan` names an earlier log that has not
/// been moved aside yet (no file under its set-aside name).
fn restart_waits_to_move(dir: &std::path::Path, plan: &AuditEvent) -> bool {
    matches!(plan, AuditEvent::LogRestarted { set_aside: Some(n), .. }
        if std::fs::symlink_metadata(dir.join(n)).is_err())
}

/// Where an append goes: the `seq` it writes and the hash of the head it
/// follows, read before the first attempt.
struct AppendAt {
    seq: u64,
    prev: String,
}

impl AppendAt {
    fn of(head: Option<&crate::audit::AuditHead>) -> Self {
        head.map_or_else(
            || Self {
                seq: 1,
                prev: crate::audit::GENESIS.to_owned(),
            },
            |h| Self {
                seq: h.seq + 1,
                prev: h.hash.clone(),
            },
        )
    }
}

/// Whether the reopened log's last record is the one the failed append of
/// `event` at `now` wrote: at its `seq`, after the head it followed, with
/// its time and event. Time and event alone do not say so: the same event
/// can be recorded twice in one second (audit L5).
fn append_reached_the_file(
    path: &std::path::Path,
    grant_id: &Uuid7,
    at: &AppendAt,
    now: Timestamp,
    event: &AuditEvent,
) -> Result<bool, AuditError> {
    let records = crate::audit::verify(path, grant_id, None)?;
    Ok(is_this_append(records.last(), at, now, event))
}

fn is_this_append(
    last: Option<&crate::audit::AuditRecord>,
    at: &AppendAt,
    now: Timestamp,
    event: &AuditEvent,
) -> bool {
    last.is_some_and(|r| r.seq == at.seq && r.prev == at.prev && r.ts == now && r.event == *event)
}

/// Whether the first record of the log at `path` is `plan`: the log is the
/// new one a restart began.
fn log_begins_with(path: &std::path::Path, plan: &AuditEvent) -> bool {
    use std::io::BufRead as _;
    let Ok(f) = std::fs::File::open(path) else {
        return false;
    };
    let mut first = String::new();
    if std::io::BufReader::new(f).read_line(&mut first).is_err() {
        return false;
    }
    serde_json::from_str::<crate::audit::AuditRecord>(first.trim_end())
        .is_ok_and(|r| r.seq == 1 && r.event == *plan)
}

/// Open audit log handles, one per grant, and the last head written to
/// each (the anchor when a handle is reopened).
#[derive(Default)]
struct AuditLogs {
    open: HashMap<String, AuditLog>,
    heads: HashMap<String, crate::audit::AuditHead>,
    /// Grants whose log was found not to verify, told once in the log
    /// until it verifies again.
    unverified: HashSet<String>,
    /// Last use per grant, for closing the least recently used handle.
    used: HashMap<String, u64>,
    clock: u64,
}

/// Running drivers by task ID, with a generation so a finishing driver
/// never removes its successor.
type Drivers = HashMap<String, (u64, JoinHandle<()>)>;

pub(crate) struct Inner {
    store: Arc<TaskStore>,
    adapter: Arc<dyn RuntimeAdapter>,
    outbox: Arc<dyn Outbox>,
    blobs: Arc<dyn BlobStore>,
    proxy: Arc<dyn Mode2Proxy>,
    hook: Arc<dyn InterruptHook>,
    clock: Arc<dyn Clock>,
    offers: HashMap<String, AgentOffer>,
    config: Config,
    drivers: Mutex<Drivers>,
    next_driver: std::sync::atomic::AtomicU64,
    /// How many unreadable open tasks the tick last refused to end (over
    /// [`UNREADABLE_TASKS_LIMIT`]), so the error is logged once per count.
    unreadable_refused: std::sync::atomic::AtomicUsize,
    flush_lock: tokio::sync::Mutex<()>,
    /// Something was queued since the holder of `flush_lock` last read the
    /// outbox: the holder runs another pass ([`Orchestrator::flush`]).
    flush_dirty: std::sync::atomic::AtomicBool,
    /// Tasks a stop job runs for ([`Orchestrator::claim_stop`]): a task
    /// that is `CANCELED` with `cancel_pending` and not in this set has no
    /// job, and the tick starts one.
    stopping: Mutex<std::collections::HashSet<String>>,
    /// Stop jobs running now ([`Orchestrator::join_stop_jobs`]).
    stop_jobs: std::sync::atomic::AtomicUsize,
    /// Revocation jobs running now ([`Orchestrator::join_revocation_jobs`]).
    revocation_jobs: std::sync::atomic::AtomicUsize,
    /// Abort handles of the stop, pause and revocation jobs, for
    /// [`Orchestrator::abort_jobs`] only (a simulated process death).
    job_handles: Mutex<Vec<tokio::task::AbortHandle>>,
    /// The cancel marks ([`CancelMarks`]), once the daemon sets them.
    cancel_marks: std::sync::RwLock<Option<Arc<dyn CancelMarks>>>,
    /// [`CardsHook`]; `None` until the daemon sets it: no pass is then
    /// fresh (rule 4), so every first pass is refused `card_gaps`.
    cards_hook: std::sync::RwLock<Option<Arc<dyn CardsHook>>>,
    /// Blob refreshes of `GetTask` answers in flight, by blob ID, so that
    /// repeated polls share one upload.
    blob_refreshes: Mutex<HashMap<String, BlobRefresh>>,
    /// Held from reading a grant to committing what was decided under it
    /// (admission, approval, grant changes, revocation).
    admission: tokio::sync::Mutex<()>,
    /// Open audit logs and their last heads, by grant ID.
    audit_logs: Mutex<AuditLogs>,
    /// Grants whose revocation is running in this process.
    revoking: Mutex<std::collections::HashSet<String>>,
    /// Tasks the connector is ending itself (a cap, key reason, timeout or
    /// proxy end) while it stops the runtime: a cancel or another kill
    /// that comes meanwhile leaves them alone.
    ending: Mutex<std::collections::HashSet<String>>,
    ready_since: Mutex<Option<Timestamp>>,
    /// Told of every readiness the orchestrator asks the runtime for (at
    /// start and at each task start): the daemon's status (#387 PR F2).
    readiness_observer: std::sync::RwLock<Option<ReadinessObserver>>,
    /// When the last readiness the orchestrator asked for came back
    /// ([`Config::readiness_watch`]).
    readiness_seen_at: Mutex<Option<tokio::time::Instant>>,
    /// A watch ask is running ([`Orchestrator::watch_readiness`]).
    readiness_watching: Arc<std::sync::atomic::AtomicBool>,
    /// The lockdown refusal cause the log last said sharing pauses for
    /// (C61): one line into it, one out.
    refusal_logged: Mutex<Option<&'static str>>,
    /// `SUBMITTED` tasks whose start attempts have found the runtime
    /// warming up: since when (the first such attempt in this process,
    /// or the first after a [`Config::warm_up_gap`]) and the latest such
    /// attempt; bounded by [`Config::warm_up_limit`]. A task's entry goes
    /// once an attempt finds the runtime ready or down, or the task is no
    /// longer `SUBMITTED` at a tick.
    warming: Mutex<HashMap<String, WarmUpWait>>,
    /// When each turn was sent to the runtime (the clock's ms), for the log's "agent answered after N ms"
    /// ([`Orchestrator::log_turn_started`]).
    turn_started: Mutex<HashMap<String, i64>>,
    /// Starter tasks this process opened a proxy session for: only these
    /// may be sent a turn after A's answer or B's approval (12Q-A-13).
    starter_sessions: Mutex<HashSet<String>>,
    /// Starter tasks whose end the connector traced to the requester's own
    /// input or tasks (12Q-P-14b), decided before the terminal commit (the
    /// store cannot be read inside it) and read by [`Orchestrator::apply`].
    starter_traced: Mutex<HashSet<String>>,
    /// Metered tasks whose session was stopped, and when: one whose
    /// terminal commit follows is dropped by the tick when it looks; one
    /// still open after [`STARTER_ORPHAN_AFTER_S`] (its commit failed) is
    /// ended by the tick ([`Orchestrator::end_starter_orphans`]).
    starter_gone: Mutex<std::collections::HashMap<String, Timestamp>>,
    /// B's starter key failed (401, 402, or a 403 naming the key's limit or
    /// a budget) and B has not acted: starter tasks are
    /// `starter_unavailable`. In memory; cleared at the next connector start,
    /// which reads the key again, and by `starter.resume` (Q4).
    starter_key_failed: std::sync::atomic::AtomicBool,
    /// The HTTP status (401, 402 or 403) that set `starter_key_failed`, 0
    /// when it is not known. For the status and the `starter.key_failed`
    /// event; never the response.
    starter_key_status: std::sync::atomic::AtomicU16,
    /// The owner's key on friends' cards (C16 part 4, [`friends_key`]).
    friends_key: friends_key::FriendsKey,
    /// The web pages each task's agent read (C73, [`card_lookups`]).
    task_counts: card_lookups::TaskCounts,
    /// B's daily starter budget now: `[starter] daily_budget_usd` until
    /// `starter.set_budget` changes it ([`Orchestrator::starter_budget_usd`]).
    starter_budget: Mutex<batonly_core::types::Usd>,
    /// B paused starter tasks (`starter.pause`, or a budget of "0"); the
    /// one flag both feed ([`Orchestrator::starter_paused`]).
    starter_paused: std::sync::atomic::AtomicBool,
    /// When (unix milliseconds) the overdue-settlement scan last ran
    /// ([`Orchestrator::settle_overdue_starters`]): at most every
    /// [`STARTER_SETTLE_SCAN_MS`].
    starter_settle_at: std::sync::atomic::AtomicI64,
    /// The starter ledger was reconciled in this process: once is enough
    /// (and a repeat would bar units whose session this process opened).
    starter_reconciled: std::sync::atomic::AtomicBool,
    /// Tasks whose file previews are being loaded (one load per task).
    preview_loads: Mutex<std::collections::HashSet<String>>,
    /// The adapter's readings of whether an ended task's runtime context is
    /// idle, by that task (#449).
    idle_checks: Mutex<HashMap<String, context_queue::IdleReadings>>,
    /// The heartbeats sent for `WORKING` tasks (#408), by task: when the
    /// last went and how many have. In memory: a restart ends or reattaches
    /// every running task, and the count starts again.
    beats: Mutex<HashMap<String, heartbeat::Beat>>,
    /// Tasks whose start has passed the context check and is on its way to
    /// `WORKING` (#449): they hold later tasks as a started one does.
    cleared: Mutex<std::collections::HashSet<String>>,
    /// Held while a start's last context check and its [`Self::cleared`]
    /// mark are made, as one step (#449): a start that checks after it
    /// sees the task cleared.
    queue_gate: Mutex<()>,
    /// Tasks whose submission to the runtime is in flight (#449): an ended
    /// one is not asked about until it is back.
    submitting: Mutex<std::collections::HashSet<String>>,
    /// Tasks a `start_task` is running for, so two starts of one task
    /// (admission and the tick) never overlap.
    starting: Mutex<std::collections::HashSet<String>>,
    /// `(sender, messageId)` of new tasks to end `CANCELED` at admission,
    /// before they start ([`Orchestrator::cancel_on_arrival`]).
    cancel_on_arrival: Mutex<std::collections::HashSet<(DeviceId, String)>>,
    /// Tasks a first Mode 2 key is being installed for (no key re-request
    /// meanwhile).
    installing: Mutex<std::collections::HashSet<String>>,
    /// Set while [`Orchestrator::reconcile_on_start`] runs: new attempts the
    /// hook makes then are started by it, once, at its end.
    reconciling: std::sync::atomic::AtomicBool,
    /// Test hook: pause an automatic resubmission once it holds the
    /// admission lock (`reached` is notified, then it waits for a `go`
    /// permit).
    resubmit_pause: Mutex<Option<ResubmitPause>>,
    /// Test hook: this many admissions panic right after the proxy took
    /// the key (`test-util` only; absent from release builds).
    #[cfg(any(test, feature = "test-util"))]
    panic_after_register: std::sync::atomic::AtomicU32,
    /// A test's own wait for `proxy.register`, in milliseconds (0: the
    /// default [`REGISTER_TIMEOUT`]; `test-util` only).
    #[cfg(any(test, feature = "test-util"))]
    register_timeout_ms: std::sync::atomic::AtomicU64,
    /// B stopped sharing ("Stop sharing now", #389): since when. While set,
    /// admission refuses every new task with `sharing_paused` and no
    /// automatic resubmission starts. The daemon persists it.
    sharing_paused: Mutex<Option<Timestamp>>,
    /// B's own device key change is under way and serving is stopped for it
    /// (#279, plan § 2.3 step 3): admission refuses every new task with
    /// `provider_rotating`, no task is started, reattached or resubmitted,
    /// and every open task ends `provider_key_rotated`. The daemon sets it
    /// at start from its persisted marks, before anything is admitted. Off
    /// without a key change.
    rotation_stopped: std::sync::atomic::AtomicBool,
    /// This device's own ID as the grants' provider (set by the daemon at
    /// start): a `grant.revoke` for a grant another provider signed (the old
    /// device key's, after B's own key change) is never sent (#279).
    own_provider: Mutex<Option<DeviceId>>,
    /// Whether a requester's pair is unverified (its safety code check
    /// failed or did not finish, or its device key rotated and B has not
    /// re-verified it): admission then refuses its new tasks with
    /// `peer_unverified`. Set by the daemon, which owns the pins.
    unverified: PeerCheck,
    /// Whether a requester's pinned encryption key can't be used, so
    /// nothing can be sent to it: admission then refuses its new tasks with
    /// `peer_key_unusable` ([`Orchestrator::set_key_unusable_check`]).
    /// Says no until the daemon sets it.
    key_unusable: std::sync::RwLock<PeerCheck>,
    /// Per-requester copies ([`copies`]), once the daemon sets them.
    copies: std::sync::RwLock<Option<Arc<dyn CopyGate>>>,
    /// Copy waits A was told about, per task ([`copies`]).
    copy_waits: Mutex<HashMap<String, &'static str>>,
    /// Whether B holds the pair with a requester as own-device
    /// ([`Orchestrator::set_own_device_check`]): a Mode 3 task is admitted,
    /// approved or started only for one that is. Says no until the daemon
    /// sets it.
    own_device: std::sync::RwLock<PeerCheck>,
    /// Whether the relay advertises the `stream` feature now
    /// ([`Orchestrator::set_relay_stream`]).
    relay_stream: std::sync::atomic::AtomicBool,
    /// The Mode 3 attempt flow ([`Orchestrator::set_mode3_host`]).
    mode3_host: std::sync::RwLock<Option<Arc<dyn Mode3Host>>>,
}

/// Whether a requester's pair is unverified ([`Orchestrator::set_unverified_check`]).
pub type PeerCheck = Arc<dyn Fn(&DeviceId) -> bool + Send + Sync>;

/// Told of each readiness the orchestrator saw
/// ([`Orchestrator::set_readiness_observer`]).
pub type ReadinessObserver = Arc<dyn Fn(&Readiness) + Send + Sync>;

/// A blob refresh in flight, shared by every `GetTask` that asks for the
/// same blob while it runs.
type BlobRefresh = futures_util::future::Shared<
    futures_util::future::BoxFuture<'static, Option<crate::blob::BlobRef>>,
>;

/// A running `start_task`; dropping it releases the claim.
struct StartClaim {
    orch: Orchestrator,
    task_id: String,
}

impl Drop for StartClaim {
    fn drop(&mut self) {
        self.orch
            .inner
            .starting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.task_id);
    }
}

/// How often the daemon's orchestrator asks the runtime's readiness while
/// nothing else did ([`Config::readiness_watch`], C61): a minute.
pub const READINESS_WATCH_EVERY: Duration = Duration::from_secs(60);

/// How long one watch ask may take before it is given up
/// ([`Orchestrator::watch_readiness`]).
const READINESS_WATCH_LIMIT: Duration = Duration::from_secs(300);

/// Lets the next readiness watch ask go when this one ends, however it ends
/// ([`Orchestrator::watch_readiness`]).
struct WatchDone(Arc<std::sync::atomic::AtomicBool>);

impl Drop for WatchDone {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// The connector core. Cheap to clone; clones share everything.
#[derive(Clone)]
pub struct Orchestrator {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Orchestrator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Orchestrator").finish_non_exhaustive()
    }
}

/// What became of one queued payload in [`Orchestrator::flush`].
enum Delivery {
    /// Sent, or dropped for good: the row is gone.
    Done,
    /// Kept for later; the recipient's later payloads wait behind it.
    Held,
    /// The store failed; the flush stops.
    StoreFailed,
}

/// `{TASK_EXTENSION: fields}`.
fn ext(fields: Map<String, Value>) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert(TASK_EXTENSION.into(), Value::Object(fields));
    m
}

/// A JSON object literal as a map.
fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// One state change to apply to a task record.
struct Transition {
    state: TaskState,
    /// Batonly metadata for this transition.
    fields: Map<String, Value>,
    /// Human text for the status message (also `detail`).
    detail: Option<String>,
    /// An explicit status message (a runtime question), instead of `detail`.
    message: Option<Message>,
}

impl Transition {
    fn new(state: TaskState, fields: Value, detail: Option<&str>) -> Self {
        Self {
            state,
            fields: obj(fields),
            detail: detail.map(str::to_owned),
            message: None,
        }
    }
}

impl Orchestrator {
    /// Build the orchestrator. Nothing runs until requests arrive or
    /// [`Self::reconcile_on_start`] is called.
    #[must_use]
    pub fn new(deps: Deps) -> Self {
        let relay_stream = deps.config.relay_stream;
        let starter_budget = deps.config.starter_daily_budget_usd.clone();
        Self {
            inner: Arc::new(Inner {
                store: Arc::new(deps.store),
                adapter: deps.adapter,
                outbox: deps.outbox,
                blobs: deps.blobs,
                proxy: deps.proxy,
                hook: deps.hook,
                clock: deps.clock,
                offers: deps.offers,
                config: deps.config,
                drivers: Mutex::new(HashMap::new()),
                next_driver: std::sync::atomic::AtomicU64::new(1),
                unreadable_refused: std::sync::atomic::AtomicUsize::new(0),
                flush_lock: tokio::sync::Mutex::new(()),
                flush_dirty: std::sync::atomic::AtomicBool::new(false),
                stopping: Mutex::new(std::collections::HashSet::new()),
                stop_jobs: std::sync::atomic::AtomicUsize::new(0),
                revocation_jobs: std::sync::atomic::AtomicUsize::new(0),
                job_handles: Mutex::new(Vec::new()),
                cancel_marks: std::sync::RwLock::new(None),
                cards_hook: std::sync::RwLock::new(None),
                blob_refreshes: Mutex::new(HashMap::new()),
                admission: tokio::sync::Mutex::new(()),
                revoking: Mutex::new(std::collections::HashSet::new()),
                ending: Mutex::new(std::collections::HashSet::new()),
                audit_logs: Mutex::new(AuditLogs::default()),
                ready_since: Mutex::new(None),
                readiness_observer: std::sync::RwLock::new(None),
                readiness_seen_at: Mutex::new(None),
                readiness_watching: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                refusal_logged: Mutex::new(None),
                warming: Mutex::new(HashMap::new()),
                turn_started: Mutex::new(HashMap::new()),
                starter_sessions: Mutex::new(HashSet::new()),
                starter_traced: Mutex::new(HashSet::new()),
                starter_gone: Mutex::new(std::collections::HashMap::new()),
                starter_key_failed: std::sync::atomic::AtomicBool::new(false),
                starter_key_status: std::sync::atomic::AtomicU16::new(0),
                friends_key: friends_key::FriendsKey::default(),
                task_counts: card_lookups::TaskCounts::default(),
                starter_budget: Mutex::new(starter_budget),
                starter_paused: std::sync::atomic::AtomicBool::new(false),
                starter_settle_at: std::sync::atomic::AtomicI64::new(0),
                starter_reconciled: std::sync::atomic::AtomicBool::new(false),
                preview_loads: Mutex::new(std::collections::HashSet::new()),
                cancel_on_arrival: Mutex::new(std::collections::HashSet::new()),
                installing: Mutex::new(std::collections::HashSet::new()),
                reconciling: std::sync::atomic::AtomicBool::new(false),
                resubmit_pause: Mutex::new(None),
                #[cfg(any(test, feature = "test-util"))]
                panic_after_register: std::sync::atomic::AtomicU32::new(0),
                #[cfg(any(test, feature = "test-util"))]
                register_timeout_ms: std::sync::atomic::AtomicU64::new(0),
                sharing_paused: Mutex::new(None),
                rotation_stopped: std::sync::atomic::AtomicBool::new(false),
                own_provider: Mutex::new(None),
                unverified: deps.unverified,
                key_unusable: std::sync::RwLock::new(Arc::new(|_: &DeviceId| false)),
                copies: std::sync::RwLock::new(None),
                copy_waits: Mutex::new(HashMap::new()),
                own_device: std::sync::RwLock::new(Arc::new(|_: &DeviceId| false)),
                relay_stream: std::sync::atomic::AtomicBool::new(relay_stream),
                mode3_host: std::sync::RwLock::new(None),
                starting: Mutex::new(std::collections::HashSet::new()),
                idle_checks: Mutex::new(HashMap::new()),
                beats: Mutex::new(HashMap::new()),
                cleared: Mutex::new(std::collections::HashSet::new()),
                queue_gate: Mutex::new(()),
                submitting: Mutex::new(std::collections::HashSet::new()),
            }),
        }
    }

    /// The next `SendMessage` from `sender` with `message_id` that creates a
    /// task is admitted and then at once `CANCELED` (`canceled_by_requester`)
    /// instead of started, so the runtime never sees it: A's by-`messageId`
    /// `CancelTask` overtook it (task-lifecycle.md § Cancel).
    pub fn cancel_on_arrival(&self, sender: &DeviceId, message_id: &str) {
        self.inner
            .cancel_on_arrival
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((sender.clone(), message_id.to_owned()));
    }

    /// Where the cancel marks live ([`CancelMarks`]); the daemon sets it.
    /// Until it is set no cancel is remembered across messages.
    pub fn set_cancel_marks(&self, marks: Arc<dyn CancelMarks>) {
        *self
            .inner
            .cancel_marks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(marks);
    }

    /// Where admission reads the sentence record and sends a friend's
    /// cards ([`CardsHook`]); the daemon sets it.
    pub fn set_cards_hook(&self, hook: Arc<dyn CardsHook>) {
        *self
            .inner
            .cards_hook
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
    }

    pub(crate) fn cards_hook(&self) -> Option<Arc<dyn CardsHook>> {
        self.inner
            .cards_hook
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn marks(&self) -> Option<Arc<dyn CancelMarks>> {
        self.inner
            .cancel_marks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Remember that A's cancel of `message_id` found no task (call under
    /// the admission lock).
    fn remember_cancel(&self, sender: &DeviceId, message_id: &str) {
        if let Some(m) = self.marks() {
            m.mark(sender, message_id);
        }
    }

    /// Whether a cancel of `message_id` is remembered (under the
    /// admission lock, with the insert it decides).
    fn cancel_marked(&self, sender: &DeviceId, message_id: &str) -> bool {
        self.marks()
            .is_some_and(|m| m.is_marked(sender, message_id))
    }

    /// Drop a [`Self::cancel_on_arrival`] mark that was not used.
    pub fn forget_cancel_on_arrival(&self, sender: &DeviceId, message_id: &str) {
        self.inner
            .cancel_on_arrival
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&(sender.clone(), message_id.to_owned()));
    }

    /// Pause the next automatic resubmissions once they hold the admission
    /// lock: `reached` is notified, then each waits for a permit of `go`
    /// (tests of races with A's resubmission). Only built for tests
    /// (`test-util` feature).
    #[cfg(any(test, feature = "test-util"))]
    pub fn pause_auto_resubmit(
        &self,
        reached: Arc<tokio::sync::Notify>,
        go: Arc<tokio::sync::Semaphore>,
    ) {
        *self
            .inner
            .resubmit_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((reached, go));
    }

    /// Make the next `times` admissions panic right after the proxy took
    /// A's key and before the task is stored (tests of the drop guard in
    /// admission). Only built for tests (`test-util` feature).
    #[cfg(any(test, feature = "test-util"))]
    pub fn panic_after_register(&self, times: u32) {
        self.inner
            .panic_after_register
            .store(times, std::sync::atomic::Ordering::SeqCst);
    }

    /// Wait this long for `proxy.register` (a test's short one, else
    /// [`REGISTER_TIMEOUT`]).
    fn register_timeout(&self) -> Duration {
        #[cfg(any(test, feature = "test-util"))]
        {
            let ms = self
                .inner
                .register_timeout_ms
                .load(std::sync::atomic::Ordering::SeqCst);
            if ms > 0 {
                return Duration::from_millis(ms);
            }
        }
        REGISTER_TIMEOUT
    }

    /// Wait this long for `proxy.register` instead of [`REGISTER_TIMEOUT`]
    /// (`0`: the default). Only built for tests (`test-util` feature).
    #[cfg(any(test, feature = "test-util"))]
    pub fn set_register_timeout_ms(&self, ms: u64) {
        self.inner
            .register_timeout_ms
            .store(ms, std::sync::atomic::Ordering::SeqCst);
    }

    /// Claim the start of `task_id`; `None` while another start of it runs.
    fn claim_start(&self, task_id: &str) -> Option<StartClaim> {
        self.inner
            .starting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(task_id.to_owned())
            .then(|| StartClaim {
                orch: self.clone(),
                task_id: task_id.to_owned(),
            })
    }

    fn take_cancel_on_arrival(&self, sender: &DeviceId, message_id: &str) -> bool {
        self.inner
            .cancel_on_arrival
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&(sender.clone(), message_id.to_owned()))
    }

    /// The files this connector accepts from A (the Agent Card's `limits`):
    /// the runtime's, capped by [`Config::max_file_bytes`]. `None`: none.
    #[must_use]
    pub fn accepted_files(&self) -> Option<crate::runtime::FileLimits> {
        self.file_limits()
    }

    /// The store, for inspection.
    #[must_use]
    pub fn store(&self) -> &TaskStore {
        &self.inner.store
    }

    /// The store, shared: per-requester copies (#425) use the
    /// orchestrator's own connection, so their writes and the task path's
    /// never contend as two connections would.
    #[must_use]
    pub fn shared_store(&self) -> Arc<TaskStore> {
        Arc::clone(&self.inner.store)
    }

    /// Whether the task's Mode 2 session is being completed
    /// ([`Mode2Proxy::completing`]): its runtime reported it done or
    /// failed, and its result waits for the last model call's cost. The
    /// tick's own kills leave such a task to its driver
    /// ([`Self::mode2_timers`]).
    #[must_use]
    pub fn mode2_completing(&self, task_id: &str) -> bool {
        self.inner.proxy.completing(task_id)
    }

    /// Run the [`InterruptHook`] for an interrupted task still due.
    async fn run_interrupt_hook(&self, task: &TaskRecord) {
        if !task.auto_resubmit_due {
            return;
        }
        self.inner.hook.interrupted(self, task).await;
    }

    /// What admission knows of `agent_id` for one card: B's setup's offer,
    /// with the owner's switches read now (C19), so a switch reaches every
    /// friend at their next card. A missing offer is an empty one.
    pub(crate) fn offer_now(&self, agent_id: &str) -> AgentOffer {
        let mut o = self.inner.offers.get(agent_id).cloned().unwrap_or_default();
        if let Some(dir) = &o.owner_dir {
            o.owner = Some(crate::owner_skills::view(dir, agent_id));
        }
        o
    }

    /// [`Self::offer_now`] for a task under `grant`: on an agent served
    /// with a copy per requester, the loaded skills are that requester's
    /// copy's carried set (#44), not every skill loaded connector-wide. An
    /// old grant that does not carry a skill switched on later keeps
    /// working; a skill the copy carries as `never` still refuses.
    pub(crate) fn offer_for(
        &self,
        agent_id: &str,
        grant: Option<&batonly_core::grant::Grant>,
    ) -> AgentOffer {
        let mut o = self.offer_now(agent_id);
        if let Some(grant) = grant
            && let Some(gate) = self.copy_gate()
            && let Some(carried) = gate.carried_skills(grant, agent_id)
        {
            if carried.is_empty() && gate.carried_skills_unreadable(grant, agent_id) {
                o.loaded.clear();
                o.carried_skills = Some(carried);
                o.carried_unreadable = true;
            } else {
                o.loaded.clone_from(&carried);
                o.carried_skills = Some(carried);
            }
        }
        o
    }

    fn now(&self) -> Timestamp {
        self.inner.clock.now()
    }

    /// Hand every queued payload to the outbox, each recipient's in order.
    ///
    /// A payload that fails for now (the outbox may take it later) stays
    /// queued and holds back only its recipient's later payloads, which
    /// keeps each recipient's order (the envelope `seq` is per recipient,
    /// envelope.md § Ordering) without letting one recipient stop the
    /// others. A payload that can never be sent is dropped and logged; a
    /// JSON-RPC response or a task's status is replaced by a short one in
    /// the same place ([`OutboxMessage::stand_in`]). A recipient nothing
    /// can ever be sent to (its pinned encryption key can't be used,
    /// [`OutboxError::RecipientUnusable`]) has each payload dropped at
    /// once, with no stand-in and nothing held back. Rows left by an
    /// earlier run go
    /// through the same rules at the first flush after a start.
    pub async fn flush(&self) {
        // Said first: the holder of the lock, if there is one, reads the
        // outbox after this and sees what the caller queued. A caller that
        // finds the lock taken returns (its payloads go out in the holder's
        // next pass), so a flush never waits behind a slow delivery
        // (#289). A bare "wake the holder" would lose a payload queued
        // after the holder read the list; the flag does not.
        self.inner
            .flush_dirty
            .store(true, std::sync::atomic::Ordering::SeqCst);
        loop {
            let Ok(g) = self.inner.flush_lock.try_lock() else {
                return;
            };
            while self
                .inner
                .flush_dirty
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                self.flush_pass().await;
            }
            drop(g);
            // Set by a caller that found the lock taken just before the
            // holder let go: the holder's job, now that it is free again.
            if !self
                .inner
                .flush_dirty
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return;
            }
        }
    }

    /// [`Self::flush`] for a caller that is about to remove a recipient
    /// (forget its pin): waits for the lock and for every pass the others
    /// asked for, so what was queued for it is sealed or dropped by the
    /// rules before it goes, not by the next holder after.
    pub async fn flush_and_wait(&self) {
        self.inner
            .flush_dirty
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let _g = self.inner.flush_lock.lock().await;
        while self
            .inner
            .flush_dirty
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            self.flush_pass().await;
        }
    }

    /// Tests: hold the flush lock so a caller that must wait for its
    /// payload to be sealed can be observed while the lock is taken.
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub async fn hold_flush_lock_for_test(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.inner.flush_lock.lock().await
    }

    /// One pass over the queued payloads, under `flush_lock`.
    async fn flush_pass(&self) {
        let Ok(pending) = self.inner.store.pending_outbound() else {
            return;
        };
        let mut held: HashSet<DeviceId> = HashSet::new();
        for m in pending {
            if held.contains(&m.recipient) {
                continue;
            }
            // The final usage record is signed when it is due (mode2.rs).
            let m = self.resolve_usage_due(m);
            match self.deliver(&m).await {
                Delivery::Done => {}
                Delivery::Held => {
                    held.insert(m.recipient);
                }
                Delivery::StoreFailed => return,
            }
        }
    }

    /// Hand one queued payload to the outbox (see [`Self::flush`]).
    async fn deliver(&self, m: &OutboxMessage) -> Delivery {
        let e = match self.inner.outbox.send(m).await {
            Ok(()) => return self.forget_outbound(&m.id),
            Err(OutboxError::Unavailable(e)) => {
                batonly_core::elog!(
                    "batonly-connector: could not send a payload ({}) to {} yet ({e}); kept for later",
                    m.kind(),
                    m.recipient
                );
                return Delivery::Held;
            }
            Err(OutboxError::Unsendable(e)) => e,
            // Nothing can ever go to this recipient: no stand-in either.
            Err(OutboxError::RecipientUnusable(e)) => {
                Self::log_unsendable(m, &e, false);
                return self.forget_outbound(&m.id);
            }
        };
        let stand_in = m.stand_in();
        Self::log_unsendable(m, &e, stand_in.is_some());
        let Some(stand_in) = stand_in else {
            return self.forget_outbound(&m.id);
        };
        // In the same row, so it keeps the original's place and is retried
        // like any payload if it cannot go now.
        if self.inner.store.replace_outbound(&stand_in).is_err() {
            return Delivery::StoreFailed;
        }
        match self.inner.outbox.send(&stand_in).await {
            Ok(()) => self.forget_outbound(&stand_in.id),
            Err(OutboxError::Unavailable(_)) => Delivery::Held,
            Err(OutboxError::Unsendable(e) | OutboxError::RecipientUnusable(e)) => {
                Self::log_unsendable(&stand_in, &e, false);
                self.forget_outbound(&stand_in.id)
            }
        }
    }

    fn forget_outbound(&self, id: &str) -> Delivery {
        match self.inner.store.mark_sent(id) {
            Ok(()) => Delivery::Done,
            Err(_) => Delivery::StoreFailed,
        }
    }

    /// Recipient, type and size only: never the content.
    fn log_unsendable(m: &OutboxMessage, why: &str, replaced: bool) {
        batonly_core::elog!(
            "batonly-connector: dropped a payload ({}, {} bytes) for {}: it can never be sent ({why}){}",
            m.kind(),
            m.body_bytes(),
            m.recipient,
            if replaced {
                "; a short replacement goes in its place"
            } else {
                ""
            }
        );
    }

    /// Wait until every task driver has stopped (each stops when its runtime
    /// task reaches a final state).
    pub async fn join_drivers(&self) {
        loop {
            let handles: Vec<JoinHandle<()>> = {
                let mut d = self.lock_drivers();
                d.drain().map(|(_, (_, h))| h).collect()
            };
            if handles.is_empty() {
                return;
            }
            for h in handles {
                let _ = h.await;
            }
        }
    }

    /// Wait until no stop job runs, at most `limit` (the daemon's shutdown
    /// grace). A job still running then is left alone: its task stays
    /// `cancel_pending` and the next start finishes it.
    pub async fn join_stop_jobs(&self, limit: Duration) {
        let _ = tokio::time::timeout(limit, async {
            while self
                .inner
                .stop_jobs
                .load(std::sync::atomic::Ordering::SeqCst)
                > 0
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
    }

    /// Revocation jobs running now ([`Orchestrator::spawn_revocation`]).
    #[must_use]
    pub fn revocation_jobs(&self) -> usize {
        self.inner
            .revocation_jobs
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Stop jobs running now (a stop, a pause's stops, a cancel's).
    #[must_use]
    pub fn stop_jobs(&self) -> usize {
        self.inner
            .stop_jobs
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Wait until no revocation job runs, at most `limit` (the daemon's
    /// shutdown grace). A job still running then is never aborted: its
    /// revocation stays pending (`pending_revocations`) and the next start
    /// finishes it.
    pub async fn join_revocation_jobs(&self, limit: Duration) {
        let _ = tokio::time::timeout(limit, async {
            while self.revocation_jobs() > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
    }

    /// Keep the abort handle of a job, for [`Self::abort_jobs`].
    pub fn track_job(&self, h: tokio::task::AbortHandle) {
        let mut v = self
            .inner
            .job_handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        v.retain(|h| !h.is_finished());
        v.push(h);
    }

    /// Abort every stop, pause and revocation job at once, as if the
    /// process died (`Daemon::kill`). Never called by a shutdown: a job
    /// there is waited for ([`Self::join_revocation_jobs`],
    /// [`Self::join_stop_jobs`]) and never aborted. What a job had not done
    /// stays pending in the store.
    pub fn abort_jobs(&self) {
        let v: Vec<_> = self
            .inner
            .job_handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
            .collect();
        for h in v {
            h.abort();
        }
    }

    /// Stop every driver at once, as if the connector process died. The
    /// store keeps the checkpoints; a new orchestrator over the same store
    /// picks them up in [`Self::reconcile_on_start`].
    /// How many handles on this orchestrator are alive (drivers hold one
    /// each until they are dropped).
    pub(crate) fn handles(&self) -> usize {
        Arc::strong_count(&self.inner)
    }

    pub fn abort_drivers(&self) {
        for (_, (_, h)) in self.lock_drivers().drain() {
            h.abort();
        }
    }

    /// Whether a driver for the task is still running: its handle is in the
    /// map and not finished. A driver that panicked keeps its entry (the
    /// removal after `drive` never ran) but is finished (#822 D-01).
    pub(super) fn driver_running(&self, task_id: &str) -> bool {
        self.lock_drivers()
            .get(task_id)
            .is_some_and(|(_, h)| !h.is_finished())
    }

    fn lock_drivers(&self) -> std::sync::MutexGuard<'_, Drivers> {
        self.inner
            .drivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn stop_driver(&self, task_id: &str) {
        if let Some((_, h)) = self.lock_drivers().remove(task_id) {
            h.abort();
        }
    }

    /// Tell the observer of a readiness the runtime gave.
    fn saw_readiness(&self, r: &Readiness) {
        *self
            .inner
            .readiness_seen_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tokio::time::Instant::now());
        self.log_refusal_change(r);
        let o = self
            .inner
            .readiness_observer
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(o) = o {
            o(r);
        }
    }

    /// C61: one log line when the lockdown starts refusing the runtime
    /// (sharing pauses: every card that starts fails until it passes), and
    /// one when it passes again. A refusal for another cause is a change
    /// too. An unreachable or warming runtime changes nothing here.
    fn log_refusal_change(&self, r: &Readiness) {
        let now = match r {
            Readiness::Ready { .. } => None,
            Readiness::Unavailable(why) => match crate::runtime::refusal_cause(why) {
                Some(c) => Some((c, why)),
                None => return,
            },
            Readiness::WarmingUp => return,
        };
        let mut logged = self
            .inner
            .refusal_logged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match now {
            Some((cause, why)) if *logged != Some(cause) => {
                *logged = Some(cause);
                batonly_core::elog!(
                    "batonly-connector: sharing is paused ({cause}): the lockdown refuses the runtime, and every task that starts fails until it passes again: {}",
                    batonly_core::log::untrusted(why)
                );
            }
            None if logged.is_some() => {
                *logged = None;
                batonly_core::elog!(
                    "batonly-connector: sharing goes on: the runtime passes the lockdown again"
                );
            }
            _ => {}
        }
    }

    /// C61: ask the runtime's readiness in the background when
    /// [`Config::readiness_watch`] is set and no readiness came back for
    /// that long; the answer goes to the status and the log like any
    /// other ask ([`Self::saw_readiness`]). One ask at a time: a slow one
    /// (a few gateway calls) is never joined by another.
    pub(crate) fn watch_readiness(&self) {
        use std::sync::atomic::Ordering;
        let Some(every) = self.inner.config.readiness_watch else {
            return;
        };
        let due = self
            .inner
            .readiness_seen_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_none_or(|t| t.elapsed() >= every);
        if !due
            || self
                .inner
                .readiness_watching
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return;
        }
        let done = WatchDone(Arc::clone(&self.inner.readiness_watching));
        let me = self.clone();
        tokio::spawn(async move {
            let _done = done;
            // A hung ask must not stop the watch: the next tick asks again.
            let Ok(r) =
                tokio::time::timeout(READINESS_WATCH_LIMIT, me.inner.adapter.readiness()).await
            else {
                batonly_core::elog!(
                    "batonly-connector: warning: the runtime's readiness did not answer within {} s; asked again later",
                    READINESS_WATCH_LIMIT.as_secs()
                );
                return;
            };
            me.saw_readiness(&r);
            if let Readiness::Ready { since } = r {
                me.set_ready_since(since);
            }
        });
    }

    fn set_ready_since(&self, t: Timestamp) {
        *self
            .inner
            .ready_since
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(t);
    }

    fn lock_warming(&self) -> std::sync::MutexGuard<'_, HashMap<String, WarmUpWait>> {
        self.inner
            .warming
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn ready_since(&self) -> Option<Timestamp> {
        *self
            .inner
            .ready_since
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A task's wall-clock cap, seconds, as the timers enforce it: its own;
    /// but when the task's current grant sets no wall-clock maximum for its
    /// agent, at most the connector's ceiling
    /// ([`Config::default_wall_clock_s`]), and the ceiling for a task
    /// admitted without one (before the ceiling existed).
    pub(super) fn wall_clock_cap(&self, t: &TaskRecord) -> Option<u64> {
        let own = t.caps.wall_clock_s;
        let Some(c) = self.inner.config.default_wall_clock_s else {
            return own;
        };
        let grant = self.inner.store.grant(&t.grant_id).ok().flatten();
        match own {
            None => Some(c),
            Some(w) if crate::policy::granted_wall_clock(grant.as_ref(), &t.agent_id).is_none() => {
                Some(w.min(c))
            }
            Some(w) => Some(w),
        }
    }

    /// Make the wall-clock cap A was told agree with the one the timers
    /// enforce ([`Self::wall_clock_cap`]), which is lower when B lowered
    /// the ceiling after `t` was admitted (or `t` predates the ceiling):
    /// the stored caps take the enforced value, A gets a status event in
    /// the same state with the task's metadata and the new `caps`, and the
    /// grant's audit log a `wall_clock_lowered` record. The cap is never
    /// raised. Nothing happens for a task already in agreement or ended.
    /// The event is queued; the caller flushes. An audit failure is
    /// logged (the change is committed and told to A by then).
    pub(super) fn sync_wall_clock_cap(&self, t: &TaskRecord) -> Result<(), StoreError> {
        let Some(enforced) = self.wall_clock_cap(t) else {
            return Ok(());
        };
        if t.caps.wall_clock_s.is_some_and(|w| w <= enforced) {
            return Ok(());
        }
        let now = self.now();
        let mut from = None;
        let updated = self.inner.store.update_task(&t.task_id, |r| {
            if r.state.is_terminal() || r.caps.wall_clock_s.is_some_and(|w| w <= enforced) {
                return None;
            }
            from = r.caps.wall_clock_s;
            r.caps.wall_clock_s = Some(enforced);
            r.updated_at = now;
            r.meta.insert("caps".into(), json!(r.caps));
            // Fields of the event before, not of this one.
            r.meta.remove("reattached");
            if let Some(s) = r.started_at {
                r.meta.insert("wall_clock_started_at".into(), json!(s));
            }
            Some(vec![Self::restate_event(r, now)])
        })?;
        if updated.is_some()
            && self.inner.store.grant(&t.grant_id)?.is_some()
            && let Err(e) = self.audit(
                &t.grant_id,
                AuditEvent::WallClockLowered {
                    task_id: t.task_id.clone(),
                    from_s: from,
                    to_s: enforced,
                },
            )
        {
            batonly_core::elog!("batonly-connector: audit of a lowered wall-clock cap: {e}");
        }
        Ok(())
    }

    /// A status event that repeats `r`'s state with its current metadata
    /// (after a change to it that is not a transition: lowered caps, a
    /// withdrawn resubmission).
    fn restate_event(r: &TaskRecord, now: Timestamp) -> OutboxMessage {
        Self::message_to(
            r,
            Outbound::Event {
                event: StreamResponse::StatusUpdate(TaskStatusUpdateEvent {
                    task_id: r.task_id.clone(),
                    context_id: r.context_id.clone(),
                    status: TaskStatus {
                        state: r.state,
                        message: r.status_message.clone(),
                        timestamp: Some(now),
                    },
                    metadata: Some(ext(r.meta.clone())),
                }),
            },
        )
    }

    /// Whether `cap` seconds counted from `started_at` have run out.
    fn wall_clock_out(&self, started_at: Option<Timestamp>, cap: Option<u64>) -> bool {
        matches!((started_at, cap), (Some(s), Some(w))
            if self.now() >= s.plus_seconds(i64::try_from(w).unwrap_or(i64::MAX)))
    }

    /// Whether `t`'s wall clock, as the timers enforce it (the current
    /// ceiling applied), has time left; part of [`Self::may_resubmit`].
    pub(super) fn wall_clock_left(&self, t: &TaskRecord) -> bool {
        !self.wall_clock_out(t.started_at, self.wall_clock_cap(t))
    }

    /// Whether `decision` admits a task (a new attempt, or one being
    /// approved) whose wall clock, counted from the first attempt's start,
    /// has already run out under its effective cap (perhaps just clamped to
    /// a lowered ceiling): it would only start a turn for the next tick to
    /// end.
    pub(super) fn admits_with_no_time_left(
        &self,
        decision: &crate::policy::Decision,
        started_at: Option<Timestamp>,
    ) -> bool {
        use crate::policy::Decision;
        match decision {
            Decision::Admit { effective_caps } | Decision::NeedsApproval { effective_caps, .. } => {
                self.wall_clock_out(started_at, effective_caps.wall_clock_s)
            }
            Decision::Reject { .. } => false,
        }
    }

    /// A new attempt with no wall-clock time left
    /// ([`Self::admits_with_no_time_left`]) is refused `not_resubmittable`,
    /// as [`Self::may_resubmit`] would have decided. True when it was; the
    /// caller then withdraws the old task's offer
    /// ([`Self::withdraw_resubmission`]).
    pub(super) fn refuse_if_no_time_left(
        &self,
        decision: &mut crate::policy::Decision,
        started_at: Option<Timestamp>,
    ) -> bool {
        if !self.admits_with_no_time_left(decision, started_at) {
            return false;
        }
        *decision = crate::policy::Decision::Reject {
            reason: batonly_core::protocol::TaskReason::NotResubmittable,
            detail: "no wall-clock time left: the cap, counted from the first attempt's start, has run out".into(),
        };
        true
    }

    /// `r`, a `FAILED` task that was resubmittable, no longer is (its
    /// wall-clock time ran out): its metadata says `resubmittable: false`,
    /// and the returned event repeats its `FAILED` with that, so A stops
    /// offering to send it again (#231).
    pub(super) fn withdraw_resubmission(r: &mut TaskRecord, now: Timestamp) -> OutboxMessage {
        r.meta.insert("resubmittable".into(), json!(false));
        r.updated_at = now;
        Self::restate_event(r, now)
    }

    /// [`Self::withdraw_resubmission`] for every resubmittable `FAILED`
    /// task whose wall clock (as the timers enforce it) has run out and
    /// whose resubmission the connector is not about to decide itself. A
    /// store failure is logged; the caller flushes.
    pub(super) fn withdraw_out_of_time_resubmissions(&self) {
        let failed = match self.inner.store.resubmittable_failed_tasks() {
            Ok(f) => f,
            Err(e) => {
                batonly_core::elog!("batonly-connector: resubmittable tasks not checked: {e}");
                return;
            }
        };
        let now = self.now();
        for t in failed {
            if !Self::resubmittable(&t) || t.auto_resubmit_due || self.wall_clock_left(&t) {
                continue;
            }
            if let Err(e) = self.inner.store.update_task(&t.task_id, |r| {
                (Self::resubmittable(r) && !r.auto_resubmit_due)
                    .then(|| vec![Self::withdraw_resubmission(r, now)])
            }) {
                batonly_core::elog!(
                    "batonly-connector: withdrawing the resubmission of {}: {e}",
                    t.task_id
                );
            }
        }
    }

    /// [`Self::sync_wall_clock_cap`] for every open task, logging a store
    /// failure and going on; the caller flushes.
    pub(super) fn sync_wall_clock_caps(&self) {
        let open = match self.inner.store.open_tasks() {
            Ok(o) => o,
            Err(e) => {
                batonly_core::elog!("batonly-connector: wall-clock caps not checked: {e}");
                return;
            }
        };
        for t in open {
            if let Err(e) = self.sync_wall_clock_cap(&t) {
                batonly_core::elog!(
                    "batonly-connector: lowering the wall-clock cap of {}: {e}",
                    t.task_id
                );
            }
        }
    }

    /// The connector's wall-clock ceiling for an admission or approval
    /// decision ([`crate::policy::apply_wall_clock_ceiling`]; an hour at
    /// most for a card, [`crate::policy::card_wall_clock_ceiling`], told by
    /// `offer`, the same read admission used): a request
    /// over it is refused or clamped as `over_ceiling` says; a clamp is
    /// returned for the audit log.
    pub(super) fn apply_wall_clock_ceiling(
        &self,
        decision: &mut crate::policy::Decision,
        grant: Option<&batonly_core::grant::Grant>,
        agent_id: &str,
        offer: &AgentOffer,
        over_ceiling: crate::policy::OverCeiling,
    ) -> Option<crate::policy::WallClockClamp> {
        crate::policy::apply_wall_clock_ceiling(
            decision,
            grant,
            agent_id,
            crate::policy::card_wall_clock_ceiling(offer, self.inner.config.default_wall_clock_s),
            over_ceiling,
        )
    }

    /// Append to the grant's audit log. One handle per grant stays open
    /// (opening locks the log and re-verifies the whole file), at most
    /// [`Config::max_open_audit_logs`] of them, least recently used closed
    /// first. A log is opened against the last head written to it, kept in
    /// the task store as well as in memory, so a log cut short or rewritten
    /// while the connector was stopped fails to open (audit CN-08). A
    /// handle that failed a write is dropped and the log reopened once
    /// against that head; if the failed write did reach the file, it is
    /// not written again. A log locked by another handle is an error once
    /// [`AuditLog::open`] has waited briefly for the lock (a forked child
    /// holds a closed handle's lock until its exec, #920).
    ///
    /// A log being started again ([`Self::restart_audit_log`]) whose new
    /// file is still empty gets its planned `log_restarted` record first,
    /// so the new log never starts without it (audit CN-05).
    #[allow(clippy::needless_pass_by_value)] // callers build the event for this call
    fn audit(&self, grant_id: &Uuid7, event: AuditEvent) -> Result<(), AuditError> {
        self.audit_staged(grant_id, event).map_err(|e| e.error)
    }

    /// [`Self::audit`], saying whether a failure came while appending
    /// (`writing`) or while opening and reading the log.
    #[allow(clippy::needless_pass_by_value)] // as `audit`
    #[allow(clippy::too_many_lines)] // open, anchor, restart plan and append, in one lock
    fn audit_staged(&self, grant_id: &Uuid7, event: AuditEvent) -> Result<(), StagedAuditError> {
        let Some(dir) = &self.inner.config.audit_dir else {
            return Ok(());
        };
        let reading = |error| StagedAuditError {
            writing: false,
            error,
        };
        let key = grant_id.as_str().to_owned();
        let path = log_path(dir, grant_id);
        let now = self.now();
        let mut logs = self
            .inner
            .audit_logs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        logs.clock += 1;
        let tick = logs.clock;
        let mut retried = false;
        // Where the append of this event goes, fixed at the first attempt:
        // a retry finds its record by it (audit L5).
        let mut attempt_at = None;
        loop {
            if !logs.open.contains_key(&key) {
                let cap = self.inner.config.max_open_audit_logs.max(1);
                while logs.open.len() >= cap {
                    let Some(oldest) = logs
                        .used
                        .iter()
                        .filter(|(k, _)| logs.open.contains_key(*k))
                        .min_by_key(|(_, t)| **t)
                        .map(|(k, _)| k.clone())
                    else {
                        break;
                    };
                    logs.open.remove(&oldest);
                }
                let mut log = self
                    .open_audit_log(&mut logs, grant_id, dir, &path)
                    .map_err(reading)?;
                if let Some(at) = attempt_at.as_ref().filter(|_| retried)
                    && append_reached_the_file(&path, grant_id, at, now, &event).map_err(reading)?
                {
                    // The failed append did reach the file: sync it, as the
                    // `Ok` says it is there.
                    log.sync().map_err(|error| StagedAuditError {
                        writing: true,
                        error,
                    })?;
                    if let Some(h) = log.head().cloned() {
                        self.keep_audit_head(&mut logs.heads, grant_id, h);
                    }
                    logs.open.insert(key.clone(), log);
                    logs.used.insert(key, tick);
                    return Ok(());
                }
                if let Some(plan) = crate::audit::read_restart_plan(&path, grant_id) {
                    let begun = if log.head().is_none() {
                        let head = log.append(now, plan).map_err(|error| StagedAuditError {
                            writing: true,
                            error,
                        })?;
                        logs.heads.insert(key.clone(), head);
                        true
                    } else {
                        log_begins_with(&path, &plan)
                    };
                    // The new log, which begins with the plan: its head is
                    // stored before the plan goes, and a store that fails
                    // keeps the plan and fails this write, to be tried again
                    // (audit CN-08). A log that does not begin with the plan
                    // keeps it.
                    if begun {
                        self.inner
                            .store
                            .set_audit_head(grant_id, log.head())
                            .map_err(|e| StagedAuditError {
                                writing: true,
                                error: AuditError::Store(e.to_string()),
                            })?;
                        let _ = std::fs::remove_file(crate::audit::restart_plan_path(&path));
                    }
                }
                logs.open.insert(key.clone(), log);
            }
            logs.used.insert(key.clone(), tick);
            let Some(log) = logs.open.get_mut(&key) else {
                continue;
            };
            if !retried {
                attempt_at = Some(AppendAt::of(log.head()));
            }
            match log.append(now, event.clone()) {
                Ok(head) => {
                    self.keep_audit_head(&mut logs.heads, grant_id, head);
                    return Ok(());
                }
                Err(AuditError::Poisoned | AuditError::Io(_)) if !retried => {
                    // Reopening truncates a torn line and re-verifies.
                    logs.open.remove(&key);
                    retried = true;
                }
                Err(e) => {
                    if matches!(e, AuditError::Poisoned) {
                        logs.open.remove(&key);
                    }
                    return Err(StagedAuditError {
                        writing: true,
                        error: e,
                    });
                }
            }
        }
    }

    /// Open the grant's audit log at `path` against its last head (in
    /// memory, else the task store's; audit CN-08), unless a planned
    /// restart already moved the log that head belongs to aside. A log that
    /// does not verify against it is said once in the log, with how to
    /// recover, until it verifies again.
    fn open_audit_log(
        &self,
        logs: &mut AuditLogs,
        grant_id: &Uuid7,
        dir: &std::path::Path,
        path: &std::path::Path,
    ) -> Result<AuditLog, AuditError> {
        let key = grant_id.as_str();
        let anchor = match logs.heads.get(key) {
            Some(h) => Some(h.clone()),
            None => self.stored_audit_head(grant_id)?,
        };
        let anchor = match anchor {
            Some(a) => {
                let marked = self
                    .inner
                    .store
                    .audit_restart_marked(grant_id)
                    .map_err(|e| AuditError::Store(e.to_string()))?;
                (!restarted_from(marked, dir, path, grant_id, &a)).then_some(a)
            }
            None => None,
        };
        match AuditLog::open(path, grant_id, anchor.as_ref()) {
            Ok(log) => {
                logs.unverified.remove(key);
                Ok(log)
            }
            Err(e) => {
                if matches!(
                    crate::audit::RestartCause::of(&e, false),
                    crate::audit::RestartCause::ChainMismatch
                ) && logs.unverified.insert(key.to_owned())
                {
                    batonly_core::elog!(
                        "batonly-connector: warning: the audit log of grant {grant_id} does not verify against the last record the connector wrote to it ({e}); requests under this grant are answered with a connector fault until the log is restored. To go on without it, revoke the grant (`batonly grant revoke`), which starts a new log and keeps this one aside, and issue a new grant"
                    );
                }
                Err(e)
            }
        }
    }

    /// The grant's audit log head kept in the task store, if any. A store
    /// that can't be read is an error: the log is not opened without its
    /// anchor (fail closed).
    fn stored_audit_head(
        &self,
        grant_id: &Uuid7,
    ) -> Result<Option<crate::audit::AuditHead>, AuditError> {
        self.inner
            .store
            .audit_head(grant_id)
            .map_err(|e| AuditError::Store(e.to_string()))
    }

    /// Remember `head` as the grant's audit log head, in memory and in the
    /// task store (audit CN-08). The record is on disk already, so a store
    /// failure is logged, not returned: the stored head then lags, which a
    /// later open still checks the log against.
    fn keep_audit_head(
        &self,
        heads: &mut HashMap<String, crate::audit::AuditHead>,
        grant_id: &Uuid7,
        head: crate::audit::AuditHead,
    ) {
        if let Err(e) = self.inner.store.set_audit_head(grant_id, Some(&head)) {
            batonly_core::elog!(
                "batonly-connector: warning: the head of grant {grant_id}'s audit log could not be stored: {e}"
            );
        }
        heads.insert(grant_id.as_str().to_owned(), head);
    }

    /// Close a grant's audit log handle, releasing its lock and file (for
    /// example before exporting the log). The next audited event reopens it.
    pub fn release_audit_log(&self, grant_id: &Uuid7) {
        let mut logs = self
            .inner
            .audit_logs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        logs.open.remove(grant_id.as_str());
        logs.used.remove(grant_id.as_str());
    }

    /// Start the grant's audit log again (audit CN-05): close its handle,
    /// forget its anchor, and move the log file, if there is one, to
    /// `<grant id>.jsonl.set-aside-<unix ms>` next to it, where it is kept
    /// as it was. The next audited event starts a new log, which begins
    /// with the returned `log_restarted` record ([`Self::audit`]): naming
    /// that file, `failures` and `cause`, the last head this process wrote
    /// to the earlier log, and the hash of its bytes.
    ///
    /// The record is planned on disk ([`crate::audit::restart_plan_path`])
    /// before anything moves. A restart already planned (one cut short by
    /// a crash or a failed write) is completed with its own plan: the log
    /// is never moved twice, so the file the plan names stays the earlier
    /// log, and a new log that is empty or holds only the plan is left
    /// where it is. `None`: the connector keeps no audit logs.
    ///
    /// # Errors
    ///
    /// [`RestartError::Log`]: the plan could not be written or the log
    /// could not be moved; the restart did not happen (no mark, the head
    /// kept). [`RestartError::Store`]: the task store failed; try again.
    pub(super) fn restart_audit_log(
        &self,
        grant_id: &Uuid7,
        failures: u32,
        cause: crate::audit::RestartCause,
    ) -> Result<Option<AuditEvent>, RestartError> {
        let Some(dir) = &self.inner.config.audit_dir else {
            return Ok(None);
        };
        let mut logs = self
            .inner
            .audit_logs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        logs.open.remove(grant_id.as_str());
        logs.used.remove(grant_id.as_str());
        let path = log_path(dir, grant_id);
        let store_err =
            |e: crate::store::StoreError| RestartError::Store(AuditError::Store(e.to_string()));
        let stored = self.inner.store.audit_head(grant_id).map_err(store_err)?;
        let marked = self
            .inner
            .store
            .audit_restart_marked(grant_id)
            .map_err(store_err)?;
        // A plan on disk is followed only when this connector marked the
        // restart in the store before this call and the plan names the head
        // stored now; and only if what is at the path can still be handled
        // under it (it is the new log, or the earlier log, not yet moved,
        // with the plan's set-aside name free). Otherwise a fresh plan
        // replaces it (audit CN-08).
        let reused = crate::audit::read_restart_plan(&path, grant_id).filter(|plan| {
            marked
                && matches!(plan, AuditEvent::LogRestarted { prior_head, .. } if *prior_head == stored)
                && (!holds_other_log(&path, plan) || set_aside_free(dir, plan).is_some())
        });
        let plan = if let Some(plan) = reused {
            plan
        } else {
            let earlier = std::fs::symlink_metadata(&path)
                .ok()
                .filter(|m| !m.is_file() || m.len() > 0);
            let plan = AuditEvent::LogRestarted {
                set_aside: earlier
                    .as_ref()
                    .map(|_| format!("{grant_id}.jsonl.set-aside-{}", self.now().unix_millis())),
                failed_attempts: failures,
                cause,
                prior_head: logs
                    .heads
                    .get(grant_id.as_str())
                    .cloned()
                    .or_else(|| stored.clone()),
                set_aside_sha256: earlier
                    .filter(std::fs::Metadata::is_file)
                    .and_then(|_| crate::audit::file_sha256(&path)),
            };
            if let Err(e) = crate::audit::write_restart_plan(&path, &plan) {
                // No restart: a mark an earlier attempt left goes too.
                self.inner
                    .store
                    .clear_audit_restart(grant_id)
                    .map_err(store_err)?;
                return Err(RestartError::Log(e));
            }
            // Before anything moves: the store says a restart is under way.
            self.inner
                .store
                .mark_audit_restart(grant_id)
                .map_err(store_err)?;
            plan
        };
        // The earlier log leaves the path before the head goes: the head is
        // forgotten only once no log other than the new one is there.
        if holds_other_log(&path, &plan) {
            let moved = set_aside_free(dir, &plan)
                .ok_or_else(|| {
                    AuditError::Io(std::io::Error::other("the planned set-aside name is taken"))
                })
                .and_then(|name| std::fs::rename(&path, dir.join(name)).map_err(AuditError::Io));
            if let Err(e) = moved {
                // The restart did not happen: no mark, no plan.
                self.inner
                    .store
                    .clear_audit_restart(grant_id)
                    .map_err(store_err)?;
                let _ = std::fs::remove_file(crate::audit::restart_plan_path(&path));
                return Err(RestartError::Log(e));
            }
        }
        logs.heads.remove(grant_id.as_str());
        self.inner
            .store
            .set_audit_head(grant_id, None)
            .map_err(store_err)?;
        Ok(Some(plan))
    }

    /// Forget a planned restart of the grant's log that never moved the
    /// log: the earlier log took the record after all.
    pub(super) fn drop_unused_restart_plan(&self, grant_id: &Uuid7) {
        let Some(dir) = &self.inner.config.audit_dir else {
            return;
        };
        let _logs = self
            .inner
            .audit_logs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let path = log_path(dir, grant_id);
        if let Some(plan) = crate::audit::read_restart_plan(&path, grant_id)
            && restart_waits_to_move(dir, &plan)
            && !log_begins_with(&path, &plan)
        {
            let _ = std::fs::remove_file(crate::audit::restart_plan_path(&path));
        }
        // The restart is not going ahead (audit CN-08). A store that fails
        // here leaves a mark that the next head written clears.
        if let Err(e) = self.inner.store.clear_audit_restart(grant_id) {
            batonly_core::elog!(
                "batonly-connector: warning: the planned restart of grant {grant_id}'s audit log could not be unmarked: {e}"
            );
        }
    }

    /// Close the handles of grants that are revoked (with no revocation
    /// pending) or expired: nothing more is written to them.
    pub(super) fn close_idle_audit_logs(&self) {
        let now = self.now();
        let keys: Vec<String> = self
            .inner
            .audit_logs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .open
            .keys()
            .cloned()
            .collect();
        let pending: Vec<String> = self
            .inner
            .store
            .pending_revocations()
            .map(|v| v.into_iter().map(|(g, _)| g.as_str().to_owned()).collect())
            .unwrap_or_default();
        for k in keys {
            let Ok(id) = k.parse::<Uuid7>() else {
                continue;
            };
            let done = match self.inner.store.grant(&id) {
                Ok(Some(g)) => {
                    (g.status == batonly_core::grant::GrantStatus::Revoked && !pending.contains(&k))
                        || g.is_expired_at(now)
                }
                Ok(None) => true,
                Err(_) => false,
            };
            if done {
                self.release_audit_log(&id);
            }
        }
    }

    /// Whether this process holds an open audit log handle for a grant.
    #[must_use]
    pub fn holds_audit_log(&self, grant_id: &Uuid7) -> bool {
        self.inner
            .audit_logs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .open
            .contains_key(grant_id.as_str())
    }

    fn message_to(t: &TaskRecord, payload: Outbound) -> OutboxMessage {
        OutboxMessage {
            id: new_id(),
            recipient: t.requester.clone(),
            reply_to: None,
            payload,
        }
    }

    /// The A2A task as A sees it.
    fn to_task(t: &TaskRecord) -> Task {
        // A cancel that is not finished (the stop is still running) says
        // the careful thing to anyone who asks now: A ignores the flags of
        // later messages once its view is terminal, so a `CANCELED` seen
        // before the stop's outcome must not claim the runtime stopped, nor
        // say nothing.
        let mut meta = t.meta.clone();
        if t.cancel_pending {
            meta.insert("runtime_stopped".into(), json!(false));
            meta.insert("runtime_may_continue".into(), json!(true));
        }
        Task {
            id: t.task_id.clone(),
            context_id: t.context_id.clone(),
            status: TaskStatus {
                state: t.state,
                message: t.status_message.clone(),
                timestamp: Some(t.status_at),
            },
            artifacts: t.artifacts.clone(),
            history: Vec::new(),
            metadata: Some(ext(meta)),
        }
    }

    /// The sidecar echo for a task's first event.
    fn first_event_fields(t: &TaskRecord) -> Map<String, Value> {
        let mut m = obj(json!({
            "grant_id": t.grant_id,
            "agent_id": t.agent_id,
            "mode": t.mode,
            "caps": t.caps,
            "attempt": t.attempt,
        }));
        if let Some(s) = t.started_at {
            m.insert("wall_clock_started_at".into(), json!(s));
        }
        if let Some(s) = &t.skill_id {
            m.insert("skill_id".into(), json!(s));
        }
        if let Some(r) = &t.resubmit_of {
            m.insert("resubmit_of".into(), json!(r));
        }
        if t.context_restarted {
            m.insert("context_restarted".into(), json!(true));
        }
        Self::insert_starter_meta(t, &mut m);
        Self::insert_card_meta(t, &mut m);
        Self::insert_card_times(t, &mut m);
        m
    }

    /// A card task's `card_id` and `version` (card.md § Versions of a
    /// piece, C21), sticky for the task's life: on its first event and in
    /// `Task.metadata`.
    fn insert_card_meta(t: &TaskRecord, m: &mut Map<String, Value>) {
        if let Some(c) = &t.card_id {
            m.insert("card_id".into(), json!(c));
            m.insert("version".into(), json!(t.version.unwrap_or(1)));
        }
    }

    /// A starter task's `starter {used, of}` (starter-tasks.md § 3.4),
    /// sticky for the task's life. Only these two: A learns nothing of B's
    /// budget, key or requester.
    fn insert_starter_meta(t: &TaskRecord, m: &mut Map<String, Value>) {
        if let Some(s) = &t.starter {
            m.insert("starter".into(), json!({ "used": s.used, "of": s.of }));
        }
    }

    /// Apply `tr` to `t` and return the payloads that report it: a
    /// `statusUpdate` event, and for a terminal Mode 2 task the final usage
    /// record and `credential.release`.
    fn apply(&self, t: &mut TaskRecord, tr: Transition) -> Vec<OutboxMessage> {
        let now = self.now();
        let mut fields = tr.fields;
        if let Some(d) = &tr.detail {
            fields.insert("detail".into(), json!(d));
        }
        let message = tr
            .message
            .or_else(|| tr.detail.map(|d| Message::agent_text(new_id(), d)));
        // The task's web-page count starts with its work (C73).
        self.note_lookup_start(t, t.state, tr.state);
        t.state = tr.state;
        t.status_at = now;
        t.updated_at = now;
        t.status_message.clone_from(&message);
        if tr.state.is_terminal() {
            t.terminal_at = Some(now);
            // The ending event says when, for a card (C24); a task that
            // ends `sharing_paused` carries when it was received too, card
            // ID or not (C61), so the friend's page can tell it never
            // started from the ending event alone.
            let sharing_paused = fields.get("reason").and_then(Value::as_str)
                == Some(batonly_core::protocol::TaskReason::SharingPaused.as_str());
            if t.card_id.is_some() || sharing_paused {
                fields.insert(card_times::ENDED_AT.into(), json!(now));
            }
            if sharing_paused && t.card_id.is_none() {
                fields.insert(card_times::RECEIVED_AT.into(), json!(t.created_at));
            }
        }
        if tr.state.is_terminal() {
            // Every end takes the card's mark (C16 part 4); a FAILED one of
            // a card the owner's key failed on carries its code, for the
            // friend's slip, unless the end names a code of its own.
            if self.take_friends_key_task(&t.task_id)
                && tr.state == TaskState::Failed
                && !fields.contains_key("code")
            {
                fields.insert("code".into(), json!(friends_key::FRIENDS_KEY_FAILED));
            }
            // A card at its time or spend limit says so, for the friend's
            // slip (C28), unless a code is given already.
            card_limits::insert_limit_code(t, tr.state, &mut fields);
            // Its web-page count finishes; a completed card says how many
            // pages its agent read (C73).
            self.note_lookup_end(t, tr.state, &mut fields);
            self.note_starter_end(t, &fields);
            self.note_upstream_failure(t);
            self.inner
                .starter_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&t.task_id);
        }
        t.meta = Self::current_meta(t, &fields);
        let mut out = vec![Self::message_to(
            t,
            Outbound::Event {
                event: StreamResponse::StatusUpdate(TaskStatusUpdateEvent {
                    task_id: t.task_id.clone(),
                    context_id: t.context_id.clone(),
                    status: TaskStatus {
                        state: tr.state,
                        message,
                        timestamp: Some(now),
                    },
                    metadata: Some(ext(fields)),
                }),
            },
        )];
        if tr.state.is_terminal() {
            out.extend(Self::mode2_tail(t));
        }
        out
    }

    /// A task that ends `FAILED` after a model call that upstream did not
    /// answer with a result keeps its status and class (#783), for B's task
    /// detail. Not for a starter task (its end is classed by
    /// [`Self::note_starter_end`]); never the reply text, never a key.
    fn note_upstream_failure(&self, t: &mut TaskRecord) {
        if t.starter.is_some() || t.state != TaskState::Failed || t.upstream_failure.is_some() {
            return;
        }
        t.upstream_failure = self.inner.proxy.session_failure(&t.task_id).map(|f| {
            crate::store::UpstreamFailureNote {
                status: f.status,
                class: f.class,
            }
        });
    }

    /// A starter task's typed end, for the ledger: the reason code and whose
    /// fault it was (spec § 3.1, § 3.2). The store derives the refund from it
    /// when the final usage record arrives; nothing here is free text. The
    /// evidence is typed: the key-failure flag, the proxy's typed record of
    /// the session's last failed call (taken here, once), and the trace to
    /// the requester's own input decided before the commit.
    fn note_starter_end(&self, t: &mut TaskRecord, fields: &Map<String, Value>) {
        let Some(s) = t.starter.as_mut() else {
            return;
        };
        let Some(reason) = fields
            .get("reason")
            .cloned()
            .and_then(|v| serde_json::from_value::<batonly_core::protocol::TaskReason>(v).ok())
        else {
            return;
        };
        let evidence = self.inner.proxy.session_evidence(&t.task_id);
        let failure = evidence.failure.map(|f| (f.status, f.class));
        // Read, not removed: if the commit this runs in fails, the retry
        // finds it again.
        let traced = self
            .inner
            .starter_traced
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&t.task_id);
        // The session's own verdict counts as well as the typed event's
        // mark on the task: whichever arrived first.
        let key_failed = s.key_failed || evidence.key_failed;
        // The connector-wide flag is set only the first time this task's
        // failure is noted: if the event already marked the record and B
        // then cleared the flag (`starter.resume`), this later end must not
        // set it again (12Q-B-13).
        if evidence.key_failed && !s.key_failed {
            if let Some((Some(status), _)) = &failure {
                self.inner
                    .starter_key_status
                    .store(*status, std::sync::atomic::Ordering::SeqCst);
            }
            self.inner
                .starter_key_failed
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        s.key_failed = key_failed;
        let mut ev = crate::starter::FaultEvidence::default().with_upstream(failure, key_failed);
        ev.traced_to_input |= traced;
        s.end_reason = Some(reason.as_str().to_owned());
        s.fault = Some(crate::starter::classify_fault(reason, ev));
    }

    /// B's starter budget day at `now` (spec § 7): B's local calendar day,
    /// UTC when no offset can be read (Q6).
    pub(super) fn starter_day(&self, now: Timestamp) -> String {
        let c = &self.inner.config;
        let off = if c.starter_local_offset {
            crate::starter::local_utc_offset_s(now)
        } else {
            c.starter_utc_offset_s
        };
        crate::starter::budget_day(now, off)
    }

    /// `Task.metadata`: this state's fields plus what always applies.
    fn current_meta(t: &TaskRecord, fields: &Map<String, Value>) -> Map<String, Value> {
        let mut m = fields.clone();
        m.insert("attempt".into(), json!(t.attempt));
        m.insert("grant_id".into(), json!(t.grant_id));
        m.insert("agent_id".into(), json!(t.agent_id));
        m.insert("mode".into(), json!(t.mode));
        m.insert("caps".into(), json!(t.caps));
        if let Some(s) = t.started_at {
            m.insert("wall_clock_started_at".into(), json!(s));
        }
        if let Some(s) = &t.skill_id {
            m.insert("skill_id".into(), json!(s));
        }
        if let Some(r) = &t.resubmit_of {
            m.insert("resubmit_of".into(), json!(r));
        }
        if let Some(r) = &t.resubmitted_as {
            m.insert("resubmitted_as".into(), json!(r));
        }
        // Sticky: the task started without its A context's earlier turns.
        if t.context_restarted {
            m.insert("context_restarted".into(), json!(true));
        }
        Self::insert_starter_meta(t, &mut m);
        Self::insert_card_meta(t, &mut m);
        Self::insert_card_times(t, &mut m);
        Self::insert_card_lookups(t, &mut m);
        m
    }

    /// `m` as an answer to the peer's envelope `envelope_id` (`reply_to`):
    /// for a payload that envelope drew by itself, with no task running
    /// for it (a key released as not needed, the tail of a request refused
    /// at admission). The outbox counts what answers an envelope against
    /// the peer that sent it; a task's own payloads are not marked
    /// (pairing-NEW-1).
    pub(super) fn answering(mut m: OutboxMessage, envelope_id: Option<&str>) -> OutboxMessage {
        m.reply_to = envelope_id.map(str::to_owned);
        m
    }

    /// For a Mode 2 task with a key: the final usage record, then
    /// `credential.release` (usage.md § Ending). For a Mode 1 task that ran
    /// in the Mode 1 proxy (#284; it kept a usage record): the final usage
    /// record (`payer: "provider"`).
    fn mode2_tail(t: &TaskRecord) -> Vec<OutboxMessage> {
        if t.mode == Mode::BHosts && t.consumption.record.is_some() {
            return vec![Self::message_to(
                t,
                Outbound::UsageRecordDue {
                    task_id: t.task_id.clone(),
                    r#final: true,
                },
            )];
        }
        // Mode 3 uses A's Mode 2 key as well (through the attempt's own
        // proxy session), so its tail is Mode 2's.
        let (Mode::APaysTokens | Mode::AHostsExecution, Some(c)) = (t.mode, &t.credential) else {
            return Vec::new();
        };
        let reason = t
            .meta
            .get("reason")
            .and_then(Value::as_str)
            .map_or_else(|| "completed".to_owned(), str::to_owned);
        let mut out = vec![
            Self::message_to(
                t,
                Outbound::UsageRecordDue {
                    task_id: t.task_id.clone(),
                    r#final: true,
                },
            ),
            Self::message_to(
                t,
                Outbound::CredentialRelease {
                    task_id: t.task_id.clone(),
                    credential_id: c.credential_id.clone(),
                    reason,
                },
            ),
        ];
        // Keys a renewal replaced while a call still used them (#195): the
        // session is over, so no call does any more.
        out.extend(c.replaced.iter().map(|old| {
            Self::message_to(
                t,
                Outbound::CredentialRelease {
                    task_id: t.task_id.clone(),
                    credential_id: old.clone(),
                    reason: "replaced".into(),
                },
            )
        }));
        out
    }

    /// Whether `t`'s model calls go through a proxy session: Mode 2, and
    /// Mode 1 through the Mode 1 proxy ([`Config::mode1_metered`], #284).
    pub(super) fn metered(&self, t: &TaskRecord) -> bool {
        match t.mode {
            // A Mode 3 attempt's session is on the attempt's own proxy
            // profile (mode3.md § 7.3): like Mode 2's, so the same stops,
            // records and key release.
            Mode::APaysTokens | Mode::AHostsExecution => true,
            // A starter task is always metered, whatever the Mode 1 proxy
            // setting: without a session it would run with no cap and no
            // handover hold (12Q-P-02).
            Mode::BHosts => self.inner.config.mode1_metered || t.starter.is_some(),
        }
    }

    /// Whether `t`'s model calls go through a profile on the proxy whose one
    /// session at a time is what M2-06's handover guards: the shared
    /// agent's, or (per-requester copies) its copy's. A Mode 3 task's calls
    /// go through its attempt's own profile (one session per profile), so it
    /// neither waits for nor holds up them. Which of these tasks hold which
    /// is [`Self::holds_start_of`]: only tasks of the same profile.
    pub(super) fn on_shared_profile(&self, t: &TaskRecord) -> bool {
        t.mode != Mode::AHostsExecution && self.metered(t)
    }

    /// Move a non-terminal task through `tr` and commit; `None` if the task
    /// is gone or already terminal (late runtime output is discarded).
    fn transition(
        &self,
        task_id: &str,
        tr: impl FnOnce(&mut TaskRecord) -> Option<Transition>,
    ) -> Result<Option<TaskRecord>, StoreError> {
        self.transition_rotating(task_id, false, tr)
    }

    /// [`Self::transition`]; with `lost_turn`, the task's A context also
    /// moves to a fresh runtime context in the same commit when the runtime
    /// says a lost turn blocks it and the task reached the runtime
    /// (`leave_lost_turn_context`).
    fn transition_rotating(
        &self,
        task_id: &str,
        lost_turn: bool,
        tr: impl FnOnce(&mut TaskRecord) -> Option<Transition>,
    ) -> Result<Option<TaskRecord>, StoreError> {
        match self.transition_checked(task_id, lost_turn, None, tr)? {
            crate::store::Checked::Updated(t) => Ok(Some(t)),
            crate::store::Checked::Skipped | crate::store::Checked::Refused => Ok(None),
        }
    }

    /// [`Self::transition_rotating`] with a copy's delivery check made
    /// inside the task's own transaction (G2): with `deliver` set, the
    /// transition is committed only while that gate says the task's copy
    /// still serves ([`crate::store::Checked::Refused`] otherwise, nothing
    /// written).
    fn transition_checked(
        &self,
        task_id: &str,
        lost_turn: bool,
        deliver: Option<&std::sync::Arc<dyn CopyGate>>,
        tr: impl FnOnce(&mut TaskRecord) -> Option<Transition>,
    ) -> Result<crate::store::Checked, StoreError> {
        let blocks = lost_turn && self.inner.adapter.lost_turn_blocks_context();
        let gate = self.copy_gate();
        let mut left = None;
        let r = self.inner.store.update_task_checked(
            task_id,
            crate::ids::new_id,
            |tx, t| deliver.is_none_or(|g| g.may_deliver_in(tx, t)),
            |t| {
                if t.state.is_terminal() {
                    return None;
                }
                let tr = tr(t)?;
                let rotate =
                    blocks && t.runtime.maybe_submitted() && !t.runtime.context_id.is_empty();
                // A copy's context (#425) is left in the copy instead.
                if rotate && gate.as_ref().is_some_and(|g| g.serves(&t.agent_id, t.mode)) {
                    left = Some(t.runtime.context_id.clone());
                    return Some((self.apply(t, tr), false));
                }
                Some((self.apply(t, tr), rotate))
            },
        );
        if let (Some(ctx), Some(g)) = (left, &gate)
            && !matches!(r, Ok(crate::store::Checked::Refused))
        {
            g.leave_context(&ctx);
        }
        r
    }
}

#[cfg(test)]
mod audit_retry_tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use super::{AppendAt, AuditEvent, Config, Deps, Orchestrator, is_this_append};
    use crate::audit::test_fault::{FailAt, fail_next};
    use crate::audit::{log_path, verify};
    use crate::clock::{Clock, ManualClock};
    use crate::runtime::fake::{FakeAdapter, openclaw_like};
    use batonly_core::types::{Timestamp, Uuid7};

    fn grant() -> Uuid7 {
        "019a7a3e-4000-7000-8000-000000000001".parse().unwrap()
    }

    fn orchestrator(dir: &std::path::Path) -> Orchestrator {
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(Timestamp::from_unix_seconds(
            1_800_000_000,
        )));
        Orchestrator::new(Deps {
            store: crate::store::TaskStore::open(&dir.join("tasks.sqlite")).unwrap(),
            adapter: Arc::new(FakeAdapter::new(openclaw_like(), Arc::clone(&clock))),
            outbox: Arc::new(crate::outbox::MemoryOutbox::new()),
            blobs: Arc::new(crate::blob::MemoryBlobStore::new()),
            proxy: Arc::new(super::NoProxy),
            hook: Arc::new(super::AskRequester),
            clock,
            offers: HashMap::new(),
            config: Config {
                audit_dir: Some(dir.join("audit")),
                ..Config::default()
            },
            unverified: Arc::new(|_: &batonly_core::types::DeviceId| false),
        })
    }

    /// The retry of a failed audit append goes by `seq` (audit L5, #343),
    /// through [`Orchestrator::audit`] with a fixed clock: two identical
    /// events in one second, then a third whose append fails before the
    /// write (appended once, not taken for either earlier record); then one
    /// whose line reached the file before the failure (found, not written
    /// again). Every state verifies against the stored head.
    #[test]
    fn a_failed_audit_append_is_retried_once_and_found_by_seq() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("audit")).unwrap();
        let o = orchestrator(dir.path());
        let g = grant();
        let path = log_path(&dir.path().join("audit"), &g);
        let issued = || AuditEvent::GrantIssued {
            revision: 2,
            replaces: None,
            rotated_from: None,
            at: None,
        };
        o.audit(&g, issued()).unwrap();
        o.audit(&g, issued()).unwrap();
        // 1: fails before the write; the retry writes it once.
        fail_next(FailAt::BeforeWrite);
        o.audit(&g, issued()).unwrap();
        let head = o.inner.store.audit_head(&g).unwrap().unwrap();
        let recs = verify(&path, &g, Some(&head)).unwrap();
        assert_eq!(recs.len(), 3);
        assert_eq!(head.seq, 3);
        assert_eq!(recs[2].hash, head.hash);
        // 2: the line reached the file, then the call and its rollback
        // failed; the retry finds the record and does not write it again.
        fail_next(FailAt::AfterWrite);
        o.audit(&g, issued()).unwrap();
        let head = o.inner.store.audit_head(&g).unwrap().unwrap();
        let recs = verify(&path, &g, Some(&head)).unwrap();
        assert_eq!(recs.len(), 4, "exactly one new record");
        assert_eq!(head.seq, 4);
        assert_eq!(recs[3].hash, head.hash);
        // The next append gets the next seq.
        o.audit(
            &g,
            AuditEvent::GrantIssued {
                revision: 3,
                replaces: None,
                rotated_from: None,
                at: None,
            },
        )
        .unwrap();
        let head = o.inner.store.audit_head(&g).unwrap().unwrap();
        let recs = verify(&path, &g, Some(&head)).unwrap();
        assert_eq!(recs.len(), 5);
        assert_eq!(recs[4].seq, 5);
    }

    /// The comparison itself: the record must be at the `seq`, after the
    /// head the append followed, at that time and with that event.
    #[test]
    fn the_retry_check_needs_seq_chain_time_and_event() {
        let dir = tempfile::tempdir().unwrap();
        let g = grant();
        let path = log_path(dir.path(), &g);
        let at: Timestamp = "2026-12-01T00:00:00Z".parse().unwrap();
        let event = AuditEvent::GrantIssued {
            revision: 2,
            replaces: None,
            rotated_from: None,
            at: None,
        };
        let mut log = crate::audit::AuditLog::open(&path, &g, None).unwrap();
        log.append(at, event.clone()).unwrap();
        let first = AppendAt::of(log.head());
        log.append(at, event.clone()).unwrap();
        drop(log);
        let recs = verify(&path, &g, None).unwrap();
        let last = recs.last();
        // The record at seq 2 after the head of seq 1 is the append.
        assert!(is_this_append(last, &first, at, &event));
        // The next append (seq 3) is not found: the identical record before
        // it is an earlier call's.
        let next = AppendAt::of(Some(&crate::audit::AuditHead {
            seq: 2,
            hash: recs[1].hash.clone(),
        }));
        assert!(!is_this_append(last, &next, at, &event));
        // A different event, time or chain position is not it.
        assert!(!is_this_append(
            last,
            &first,
            at,
            &AuditEvent::GrantIssued {
                revision: 3,
                replaces: None,
                rotated_from: None,
                at: None
            }
        ));
        assert!(!is_this_append(last, &first, at.plus_seconds(1), &event));
        let other_chain = AppendAt {
            seq: 2,
            prev: "0".repeat(64),
        };
        assert!(!is_this_append(last, &other_chain, at, &event));
        assert!(!is_this_append(None, &first, at, &event));
    }
}
