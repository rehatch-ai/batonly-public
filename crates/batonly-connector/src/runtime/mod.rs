//! The runtime adapter boundary: how the connector core drives one local
//! agent runtime (OpenClaw #72, Hermes #73) without knowing which.
//!
//! The connector is an A2A (or later ACP) **client** of the runtime. An
//! adapter owns everything runtime-specific: the transport (A2A v1.0 or
//! v0.3 on loopback), the per-peer token, how files are handed over (neither
//! MVP runtime accepts A2A file parts: [`files`]), how progress is observed (stream or
//! poll), what cancel really does, and how to tell after a restart whether
//! the runtime still knows a task. The core never sees runtime metadata:
//! [`RuntimeUpdate`] carries only state, message and artifacts, and the core
//! strips their metadata again before anything reaches A.
//!
//! Behaviour the interface accommodates, from spikes #1 and #2:
//! - OpenClaw: `returnImmediately` + `GetTask` polling, no streaming, no
//!   A2A cancel (the adapter stops a turn with the gateway's
//!   `sessions.abort` instead), no task continuation (an answer to
//!   `input-required` is a new
//!   runtime task in the same context), 1 MiB reply limit, loses every task
//!   on restart but may resume the interrupted turn by itself in the same
//!   session ([`RuntimeAdapter::follow_session`]).
//! - Hermes: `SendMessage` blocks, so the adapter streams; A2A cancel marks
//!   the task canceled but the turn runs on (the adapter stops it through
//!   the gateway's session authority instead); a graceful shutdown reports
//!   `CANCELED` nobody asked for, and its durable admissions may run or
//!   continue the turn in the next gateway process
//!   ([`RuntimeAdapter::after_unrequested_cancel`],
//!   [`RuntimeAdapter::follow_task`]); `/health` is green ~10 s before
//!   turns work and tasks sent then complete empty ([`Readiness`]).

pub mod acp;
pub mod boxed;
// Only in debug builds, tests and the `test-util` feature: a release binary
// has no stand-in runtime to ask for (#359).
#[cfg(any(test, debug_assertions, feature = "test-util"))]
pub mod fake;
pub mod files;
pub mod hermes;
pub mod mode3_router;
pub mod openclaw;
pub mod program_trust;
pub mod subscription;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use batonly_core::a2a::{Artifact, Message};
use batonly_core::types::{DeviceId, Mode, Timestamp};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

/// Which runtime and version an adapter fronts; stored in each checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeInfo {
    /// Runtime kind, for example `openclaw` or `hermes`.
    pub kind: String,
    /// Runtime version as the adapter detected it.
    pub version: String,
}

/// The A2A version the adapter speaks to its runtime. v0.3 never crosses the
/// relay; the adapter translates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuntimeProtocol {
    /// A2A v1.0.
    A2aV1_0,
    /// A2A v0.3 (`CrewAI` and other older servers).
    A2aV0_3,
}

/// What `cancel` can do on this runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CancelSupport {
    /// No cancel at all.
    None,
    /// The runtime marks the task canceled but the turn keeps running.
    StateOnly,
    /// Cancel actually stops the turn (OpenClaw, through `sessions.abort`;
    /// Hermes, through its session authority's `prompt.cancel`; each
    /// [`RuntimeAdapter::cancel`] still says whether it did).
    Stops,
}

/// Static facts about an adapter and its runtime.
#[allow(clippy::struct_excessive_bools)] // each flag is one runtime capability
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterCapabilities {
    /// Protocol spoken to the runtime.
    pub protocol: RuntimeProtocol,
    /// [`RuntimeAdapter::subscribe`] yields a stream; otherwise the core polls
    /// [`RuntimeAdapter::status`] every [`Self::poll_interval`].
    pub streaming: bool,
    /// The runtime can push to a webhook. The core never relies on it.
    pub push: bool,
    /// What cancel does.
    pub cancel: CancelSupport,
    /// The runtime accepts A2A file parts. If false, the adapter hands
    /// [`RuntimeFile`]s over its own way (inline text, loopback URL).
    pub file_parts: bool,
    /// A follow-up can continue the same runtime task (`message.taskId`).
    /// If false, each answer to `input-required` is a new runtime task in
    /// the same runtime context.
    pub task_continuation: bool,
    /// Most inline text the runtime takes unchanged in one message, bytes.
    /// The core fails a task rather than send more (OpenClaw cuts silently
    /// at 64 KiB). A reply over the runtime's own limit is the adapter's to
    /// report, as [`RuntimeFailure::ResponseTooLarge`].
    pub max_inline_text_bytes: usize,
    /// The runtime keeps tasks across its own restart (neither MVP runtime
    /// does).
    pub keeps_tasks_across_restart: bool,
    /// The runtime may resume an interrupted turn by itself after a restart
    /// (OpenClaw session recovery; Hermes runs queued admissions in the next
    /// gateway process, and a drain-interrupted session is marked for its
    /// next turn, #214).
    pub may_resume_after_restart: bool,
    /// How often to poll when not streaming.
    pub poll_interval: Duration,
}

/// Whether the runtime can run turns now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Readiness {
    /// Ready since `since` (the runtime's start, as best the adapter knows).
    /// An empty `COMPLETED` within 60 s of it is treated as
    /// `runtime_not_ready`.
    Ready {
        /// When the runtime (re)started.
        since: Timestamp,
    },
    /// Up but not yet able to run turns (Hermes's warm-up after `/health`).
    WarmingUp,
    /// Not running or not reachable.
    Unavailable(String),
}

/// A file from A, already fetched from the blob store, decrypted and
/// checked. The adapter decides how the runtime gets it. `Debug` shows the
/// size, not the contents.
#[derive(Clone, PartialEq, Eq)]
pub struct RuntimeFile {
    /// File name, if A gave one.
    pub filename: Option<String>,
    /// Media type, if A gave one.
    pub media_type: Option<String>,
    /// Contents.
    pub bytes: Arc<[u8]>,
}

impl std::fmt::Debug for RuntimeFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeFile")
            .field("filename", &self.filename)
            .field("media_type", &self.media_type)
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

/// A [`RuntimeAdapter::subscription_check`], ready to run off the async
/// runtime.
pub type SubscriptionCheck = Box<dyn FnOnce() -> subscription::Detection + Send + 'static>;

/// One message for the runtime, rebuilt by the core from an allowlist.
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeSubmission {
    /// The A-facing task ID, for the adapter's own bookkeeping and logs. The
    /// adapter must not send it to the runtime.
    pub task_id: String,
    /// B's shared agent profile.
    pub agent_id: String,
    /// The requester; the adapter maps it to the runtime's per-peer token.
    pub peer: DeviceId,
    /// Compute mode (Mode 2 points the profile at the proxy).
    pub mode: Mode,
    /// The connector-minted runtime context for A's context under this
    /// grant (threat model RT-11). The message carries it as `contextId`.
    pub runtime_context_id: String,
    /// The message: `ROLE_USER`, connector-minted `messageId`, text and data
    /// parts only, no metadata, no extensions, no `taskId`.
    pub message: Message,
    /// A's files.
    pub files: Vec<RuntimeFile>,
    /// Output media types A accepts.
    pub accepted_output_modes: Vec<String>,
    /// For an answer to `input-required`: the runtime task that asked. With
    /// [`AdapterCapabilities::task_continuation`] the adapter continues it;
    /// otherwise it starts a new runtime task in the same context.
    pub continues: Option<RuntimeHandle>,
    /// Whether the A-facing task is still live. An adapter that does more
    /// than one runtime call in `submit` (file turns, [`files`]) checks it
    /// before each and stops with [`AdapterError::Stopped`] once the task
    /// was canceled or ended by a cap meanwhile.
    pub still_live: LiveCheck,
}

/// A check the core passes with a submission: is the task still live?
/// The default always says yes. Submissions compare equal whatever it is.
#[derive(Clone, Default)]
pub struct LiveCheck(Option<Arc<dyn Fn() -> bool + Send + Sync>>);

impl LiveCheck {
    /// A check that asks `f`.
    #[must_use]
    pub fn new(f: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self(Some(Arc::new(f)))
    }

    /// Whether the task is still live.
    #[must_use]
    pub fn is_live(&self) -> bool {
        self.0.as_ref().is_none_or(|f| f())
    }
}

impl std::fmt::Debug for LiveCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "LiveCheck"
        } else {
            "LiveCheck(always)"
        })
    }
}

impl PartialEq for LiveCheck {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// How the adapter finds a runtime task again. Stored in the checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeHandle {
    /// The runtime's task ID. Never sent to A.
    pub task_id: String,
    /// The runtime context.
    pub context_id: String,
    /// The runtime session key, if the runtime has one (OpenClaw:
    /// `agent:<agent>:a2a:default:direct:<peer>:<contextId>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
}

/// Why the runtime failed a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuntimeFailure {
    /// The runtime failed the task (`runtime_error`).
    Error,
    /// The box check refused admission before the runner started.
    BoxProbeFailed,
    /// The boxed agent's owner sign-in is missing, empty or unusable
    /// (`sign_in_required`).
    SignInRequired,
    /// The runtime's own rate limit persisted (`runtime_rate_limited`).
    RateLimited,
    /// The reply is over the runtime's limit (`runtime_response_too_large`).
    ResponseTooLarge,
    /// The runtime went away (`runtime_unavailable`).
    Unavailable,
    /// The adapter's lockdown check refused what the runtime runs while the
    /// turn was running, and it tried to stop the turn
    /// (`runtime_unavailable`, OC-06). `runtime_may_continue`: the stop was
    /// not seen to work, so the turn may still run; the task ends saying so,
    /// and later tasks wait for it as for any such end.
    Refused {
        /// The turn was not seen to stop.
        runtime_may_continue: bool,
    },
    /// The runtime did not run the turn and said so in its own words
    /// instead of failing the task (Hermes answers `COMPLETED` with a
    /// notice). The core ends the task `interrupted`.
    Interrupted(Interruption),
}

/// Why a runtime did not run a turn ([`RuntimeFailure::Interrupted`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Interruption {
    /// The runtime context is paused by a turn the runtime lost earlier:
    /// nothing runs there (`runtime_may_continue: false`).
    ContextPaused,
    /// The runtime queued the message to run later, when it is back from a
    /// restart or done with other work in that context, with nobody waiting
    /// for the reply (`runtime_may_continue: true`).
    Deferred,
}

impl Interruption {
    /// Whether the runtime may still run the turn.
    #[must_use]
    pub fn runtime_may_continue(self) -> bool {
        matches!(self, Self::Deferred)
    }

    /// The status detail A sees.
    #[must_use]
    pub fn detail(self) -> &'static str {
        match self {
            Self::ContextPaused => {
                "B's agent did not run this message: its conversation was paused by a turn lost in an earlier restart"
            }
            Self::Deferred => {
                "B's agent queued this message to answer later (it was restarting or busy); it may still run, with nobody waiting for its reply"
            }
        }
    }
}

/// A runtime task's state as the adapter reports it. These are A2A states
/// plus [`RuntimeState::NotFound`]; the core maps them to the A-facing
/// state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuntimeState {
    /// Accepted, not started.
    Submitted,
    /// Running.
    Working,
    /// The agent asks the requester something.
    InputRequired,
    /// The runtime waits for an approval (mid-task).
    AuthRequired,
    /// Done.
    Completed,
    /// Failed.
    Failed(RuntimeFailure),
    /// Canceled, asked for or not.
    Canceled,
    /// The runtime refused the message.
    Rejected,
    /// The runtime does not know the task (any more).
    NotFound,
}

impl RuntimeState {
    /// Whether the runtime task is over: nothing more will come from it.
    #[must_use]
    pub fn is_final(self) -> bool {
        !matches!(self, Self::Submitted | Self::Working | Self::AuthRequired)
    }
}

/// One observation of a runtime task.
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeUpdate {
    /// State.
    pub state: RuntimeState,
    /// Status message (the question on `InputRequired`, the error text on
    /// `Failed`).
    pub message: Option<Message>,
    /// The task's artifacts so far (all of them, not a delta).
    pub artifacts: Vec<Artifact>,
}

impl RuntimeUpdate {
    /// An update with just a state.
    #[must_use]
    pub fn state(state: RuntimeState) -> Self {
        Self {
            state,
            message: None,
            artifacts: Vec::new(),
        }
    }
}

/// What `cancel` achieved. Reported to A as `runtime_stopped` and
/// `runtime_may_continue`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CancelOutcome {
    /// The turn is known to have stopped.
    pub runtime_stopped: bool,
    /// The turn may still be running (and spending, using tools).
    pub runtime_may_continue: bool,
}

impl CancelOutcome {
    /// Nothing could be stopped.
    pub const NOT_STOPPED: Self = Self {
        runtime_stopped: false,
        runtime_may_continue: true,
    };
}

/// After a restart: does the runtime still know the task?
#[allow(clippy::large_enum_variant)] // returned once per task, never stored
#[derive(Debug, Clone, PartialEq)]
pub enum TaskPresence {
    /// Yes; its current state.
    Known(RuntimeUpdate),
    /// No.
    Unknown,
}

/// After a restart: did the runtime resume the turn by itself?
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionRecovery {
    /// Yes, and the adapter can follow it with this handle and capture its
    /// reply: treat the task as reattached.
    Following(RuntimeHandle),
    /// The adapter can rule it out.
    NotRunning,
    /// The adapter can neither follow nor rule it out: the task is
    /// interrupted with `runtime_may_continue: true`.
    Unknown,
}

/// An adapter call failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AdapterError {
    /// The runtime is not running or not reachable.
    #[error("runtime unavailable: {0}")]
    Unavailable(String),
    /// The runtime does not know the task.
    #[error("runtime task not found")]
    NotFound,
    /// The runtime's rate limit.
    #[error("runtime rate limited")]
    RateLimited,
    /// The request is over the runtime's size limit.
    #[error("request too large for the runtime")]
    RequestTooLarge,
    /// The reply is over the runtime's size limit.
    #[error("runtime response too large")]
    ResponseTooLarge,
    /// The runtime does not support this operation.
    #[error("not supported by the runtime: {0}")]
    Unsupported(&'static str),
    /// [`RuntimeAdapter::submit`] only: one of A's files cannot reach the
    /// runtime (not UTF-8 text, or too much text); the reason is for A.
    /// Nothing was sent. The core fails the task, not resubmittable.
    #[error("file refused: {0}")]
    FileRefused(String),
    /// [`RuntimeAdapter::submit`] only: the task ended (canceled, a cap)
    /// while the adapter was still sending file turns
    /// ([`RuntimeSubmission::still_live`]); A's message was not sent.
    #[error("the task ended before its message was sent")]
    Stopped,
    /// [`RuntimeAdapter::submit`] only: the message reached the runtime but
    /// no answer came back, so the runtime may be running it. The core ends
    /// the task `interrupted` with `runtime_may_continue: true` instead of
    /// failing it as safe to resend (a resend could run it twice).
    #[error("the runtime may have accepted the message: {0}")]
    SubmitOutcomeUnknown(String),
    /// Anything else the runtime or transport got wrong.
    #[error("runtime protocol error: {0}")]
    Protocol(String),
}

/// One local runtime, driven by the connector core. One implementation per
/// runtime (#72 OpenClaw, #73 Hermes); [`fake::FakeAdapter`] for tests.
///
/// Methods take `&self` and may be called concurrently for different tasks.
#[async_trait]
pub trait RuntimeAdapter: Send + Sync + 'static {
    /// Runtime kind and version.
    fn info(&self) -> RuntimeInfo;

    /// What the runtime and adapter support.
    fn capabilities(&self) -> AdapterCapabilities;

    /// Whether the runtime can run turns now. A health endpoint alone is not
    /// enough (Hermes); the adapter must report [`Readiness::WarmingUp`]
    /// until it has a real signal.
    async fn readiness(&self) -> Readiness;

    /// Why the runtime is still [`Readiness::WarmingUp`], if the adapter
    /// knows (Hermes: the last probe turn's failure), for B's operator.
    fn warm_up_detail(&self) -> Option<String> {
        None
    }

    /// The check for personal-subscription logins the shared agent's model
    /// can use (`subscription_login_warning`, #525): a warning with
    /// readiness that never blocks it. For B only: never put into anything
    /// A sees (task metadata, Agent Cards, grants). It reads the runtime's
    /// config and state files (and SQLite), so the caller runs it on a
    /// blocking thread (`tokio::task::spawn_blocking`). `None`: nothing to
    /// check (the default, and Mode 2).
    fn subscription_check(&self) -> Option<SubscriptionCheck> {
        None
    }

    /// The runtime session key a submission will land in, if the runtime has
    /// one. Called before [`Self::submit`] so the checkpoint has it even if
    /// the connector dies before `submit` returns.
    fn session_key(&self, submission: &RuntimeSubmission) -> Option<String> {
        let _ = submission;
        None
    }

    /// Hand a message to the runtime and return as soon as the runtime task
    /// exists. Must not wait for the reply (Hermes blocks on `SendMessage`;
    /// its adapter streams and returns on the first frame). Files too large
    /// for one message first go in file turns ([`files`]), which `submit`
    /// does wait for; the handle is then the turn of A's message.
    async fn submit(&self, submission: RuntimeSubmission) -> Result<RuntimeHandle, AdapterError>;

    /// The task's current state (A2A `GetTask`). [`AdapterError::NotFound`]
    /// when the runtime does not know it.
    async fn status(&self, handle: &RuntimeHandle) -> Result<RuntimeUpdate, AdapterError>;

    /// A stream of updates, if the adapter streams; `None` means poll
    /// [`Self::status`]. The stream ends after a final state, or early if the
    /// connection drops (the core then polls).
    async fn subscribe(
        &self,
        handle: &RuntimeHandle,
    ) -> Result<Option<mpsc::Receiver<RuntimeUpdate>>, AdapterError> {
        let _ = handle;
        Ok(None)
    }

    /// Stop the runtime turn where the runtime allows it, and say
    /// truthfully whether it stopped: `runtime_stopped` only once the
    /// adapter has seen the turn stopped (or already over), otherwise
    /// [`CancelOutcome::NOT_STOPPED`]. The core calls it for cancel,
    /// revocation, every cap and key reason, the wall clock and the input
    /// timeout, within its `cancel_timeout` (a stop first waits up to as long again
    /// for a start that is inside its submit).
    async fn cancel(&self, handle: &RuntimeHandle) -> Result<CancelOutcome, AdapterError>;

    /// Restart introspection (#43): does the runtime still know this task?
    async fn lookup(&self, handle: &RuntimeHandle) -> Result<TaskPresence, AdapterError> {
        match self.status(handle).await {
            Ok(u) if u.state != RuntimeState::NotFound => Ok(TaskPresence::Known(u)),
            Ok(_) | Err(AdapterError::NotFound) => Ok(TaskPresence::Unknown),
            Err(e) => Err(e),
        }
    }

    /// Restart introspection (#43): the runtime lost the task; did it resume
    /// the turn by itself in session `session_key`? The default cannot tell.
    async fn follow_session(&self, session_key: &str) -> Result<SessionRecovery, AdapterError> {
        let _ = session_key;
        Ok(SessionRecovery::Unknown)
    }

    /// Restart introspection (#43) for one task, which the core calls
    /// instead of [`Self::follow_session`]: the runtime lost the task (it is
    /// not found any more, or the connector restarted and the runtime does
    /// not know it); did its turn go on, or will it? `handle` is the task's
    /// runtime handle when the core has one, so the adapter can look up
    /// exactly that turn (Hermes: the task's durable admission, #214). The
    /// default asks [`Self::follow_session`].
    async fn follow_task(
        &self,
        session_key: &str,
        handle: Option<&RuntimeHandle>,
    ) -> Result<SessionRecovery, AdapterError> {
        let _ = handle;
        self.follow_session(session_key).await
    }

    /// The runtime ended `handle`'s task `CANCELED` though nobody asked it
    /// to (Hermes on a graceful shutdown): may the turn still run, or run
    /// again after the runtime restarts? [`SessionRecovery::Following`]
    /// reattaches the task; [`SessionRecovery::Unknown`] (or an error) ends
    /// it `interrupted` with `runtime_may_continue: true`. The default says
    /// [`SessionRecovery::NotRunning`]: the cancel ended the turn.
    async fn after_unrequested_cancel(
        &self,
        handle: &RuntimeHandle,
    ) -> Result<SessionRecovery, AdapterError> {
        let _ = handle;
        Ok(SessionRecovery::NotRunning)
    }

    /// Whether a turn the runtime lost leaves its runtime context unusable,
    /// so the core must not send anything there again. Hermes `b5f15a6`
    /// fences a turn its gateway lost in a crash as `unknown` and pauses that
    /// conversation until its owner sends `/discard` or `/reset`, which a
    /// peer cannot do over A2A. When this is true, the core gives A's context
    /// a fresh runtime context once a task in it is interrupted, so a
    /// resubmission and A's later tasks start a new runtime conversation
    /// (task-lifecycle.md § Resubmission). The default (OpenClaw) keeps the
    /// context: its session may even resume the turn.
    fn lost_turn_blocks_context(&self) -> bool {
        false
    }

    /// Whether the core must run one task at a time in each runtime
    /// context (#449). OpenClaw's default queue mode (`steer`) folds a
    /// message that arrives while a turn runs in its session into that
    /// turn: one run answers both, and the later A2A task never reaches a
    /// final state; Hermes's busy gateway interrupts the running turn or
    /// defers the new message unattended. When this is true, a task whose
    /// runtime context holds an earlier open task stays `SUBMITTED` until
    /// every earlier one has ended, then starts, in admission order
    /// (task-lifecycle.md § Tasks in one context). Mode 3 tasks run in
    /// their own slot sessions and are never held. The default sends each
    /// task when it is admitted.
    fn one_turn_per_context(&self) -> bool {
        false
    }

    /// #449: an ended task's runtime turn might still run (its stop was not
    /// seen to work, or `runtime_may_continue`). Is the runtime context it
    /// ran in idle now? `Some(true)`: nothing runs there (the next task may
    /// start); `Some(false)`: a turn runs; `None`: the adapter cannot tell.
    /// `session_key` and `handle` are the ended task's. The default cannot
    /// tell.
    async fn context_idle(
        &self,
        session_key: Option<&str>,
        handle: Option<&RuntimeHandle>,
    ) -> Option<bool> {
        let _ = (session_key, handle);
        None
    }

    /// #409: the grant of the last requester of shared agent `agent_id`
    /// expired and none of its tasks is still running; make the agent safe
    /// for the next requester, who must start with none of this one's
    /// conversation, memory or workspace state. `Ok(true)`: it is clean,
    /// and the connector frees the agent. `Ok(false)`: the runtime cannot
    /// clean it that way (the default: no runtime can yet), and the agent
    /// stays reserved until B revokes. An error is retried at the next
    /// tick and the agent stays held meanwhile. Only a legacy shared agent
    /// is asked: a per-requester copy is released by construction.
    async fn clean_shared_agent(&self, agent_id: &str) -> Result<bool, AdapterError> {
        let _ = agent_id;
        Ok(false)
    }

    /// Revocation step 3: drop the requester's per-peer token on the runtime.
    async fn drop_peer(&self, peer: &DeviceId) -> Result<(), AdapterError> {
        let _ = peer;
        Ok(())
    }

    /// The erase of one friend's words (C16, #1417): delete what the
    /// runtime keeps of `peer`'s own conversations in the shared agent, the
    /// sessions `session_keys` names (those of other agents or peers are
    /// skipped) and, with `whole_peer`, any other session of that peer
    /// there; never the agent itself and never another peer's session. A
    /// friend's copy is purged with the copy, not here. The default keeps
    /// no conversations of its own.
    async fn erase_friend_sessions(
        &self,
        peer: &DeviceId,
        session_keys: &[String],
        whole_peer: bool,
    ) -> Result<(), AdapterError> {
        let _ = (peer, session_keys, whole_peer);
        Ok(())
    }

    /// A grant was issued to `peer`: give it a per-peer identity on the
    /// runtime now, if the runtime needs one before its first task (Hermes
    /// reads its tokens at gateway start). The default does nothing; OpenClaw
    /// provisions a peer on its first task.
    async fn provision_peer(&self, peer: &DeviceId) -> Result<(), AdapterError> {
        let _ = peer;
        Ok(())
    }

    /// Whether [`Self::provision_peer`] for `peer` would restart the
    /// runtime now (Hermes: a new token in the gateway's `.env`, which
    /// restarts the gateway and drops the turns it runs). Read only: it
    /// changes nothing. The default, like [`Self::provision_peer`]'s,
    /// restarts nothing (OpenClaw adds a peer at its first task).
    fn provision_restarts(&self, peer: &DeviceId) -> bool {
        let _ = peer;
        false
    }

    /// The files this adapter can hand to its runtime, for the Agent Card's
    /// `limits`; `None` if it takes none.
    fn file_limits(&self) -> Option<FileLimits> {
        None
    }

    /// Whether this adapter sends a Mode 3 task only to its own attempt's
    /// runtime and refuses it otherwise
    /// ([`mode3_router::Mode3Router`]). `false` (the default) for every
    /// runtime adapter itself: the orchestrator never submits a Mode 3
    /// task through one.
    fn routes_mode3(&self) -> bool {
        false
    }

    /// Whether Mode 3 task `task_id` has an attempt of its own here now
    /// ([`mode3_router::Mode3Router::has_attempt`]). `false` (the default)
    /// for every runtime adapter itself.
    fn has_mode3_attempt(&self, task_id: &str) -> bool {
        let _ = task_id;
        false
    }

    /// The connector is stopping: stop whatever the adapter runs itself
    /// (the Hermes gateway). The default does nothing.
    async fn stop(&self) {}
}

/// How a [`Readiness::Unavailable`] reason starts when the lockdown refused
/// the shared agent's config: that does not fix itself, so startup fails at
/// once instead of waiting.
pub const LOCKDOWN_PREFIX: &str = "lockdown: ";

/// How a [`Readiness::Unavailable`] reason starts when OpenClaw's gateway did
/// not answer (down, still starting, hung; C87, #1772): the status says it
/// with its own code ([`gateway_not_answering`]).
pub const GATEWAY_NOT_REACHABLE: &str = "OpenClaw gateway not reachable";
/// The same, from the live check or the deferred write (`... unreachable (why)`).
pub const GATEWAY_UNREACHABLE: &str = "OpenClaw gateway unreachable";

/// Whether an `Unavailable` reason says the gateway did not answer. A
/// lockdown refusal is never this, even when its text mentions an
/// unanswered check.
#[must_use]
pub fn gateway_not_answering(why: &str) -> bool {
    !why.starts_with(LOCKDOWN_PREFIX)
        && (why.starts_with(GATEWAY_NOT_REACHABLE) || why.starts_with(GATEWAY_UNREACHABLE))
}

/// `status.get`'s `runtimes[].cause` for a lockdown refusal (C61, #1462):
/// a switch the connector turns off in OpenClaw (memory dreaming, the
/// `deep-research` plugin, the `session-memory` hook) was turned back on.
pub const CAUSE_SETTING_ON: &str = "runtime_setting_on";
/// The runtime is an OpenClaw newer than the releases Batonly has
/// reviewed (an update): a newer Batonly may serve it. An older or
/// unreadable release, or a Hermes one, is [`CAUSE_CONFIG_CHANGED`] (the
/// window's words for a release say "update Batonly").
pub const CAUSE_RELEASE_UNREVIEWED: &str = "runtime_release_unreviewed";
/// The shared agent's entry (or a slot's) is not the template.
pub const CAUSE_ENTRY_CHANGED: &str = "runtime_entry_changed";
/// Any other lockdown refusal.
pub const CAUSE_CONFIG_CHANGED: &str = "runtime_config_changed";

/// The setting paths of the switches [`CAUSE_SETTING_ON`] names, as the
/// refusals spell them (`lockdown::openclaw_dreaming_problem`,
/// `openclaw_live_dreaming_problem`, `openclaw_hooks_problem`).
const SWITCH_PATHS: &[&str] = &[
    "plugins.entries.memory-core.config.dreaming.enabled",
    "plugins.entries.deep-research",
    "hooks.internal.entries.session-memory.enabled",
];

/// Whether `rest` (a refusal without its prefix) names one of the
/// [`SWITCH_PATHS`] as a whole path: `plugins.entries.deep-research-pro`
/// (another plugin, which turning sharing off and on does not fix) is not
/// the `deep-research` switch.
fn names_switch(rest: &str) -> bool {
    SWITCH_PATHS.iter().any(|p| {
        rest.match_indices(p).any(|(i, _)| {
            rest[i + p.len()..]
                .chars()
                .next()
                .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        })
    })
}

/// Whether `rest` is an OpenClaw release refusal for a version newer than
/// the reviewed ones (`openclaw_version_refused`, or
/// `openclaw_version_unreviewed` with `version=` above
/// [`openclaw::MAX_REVIEWED_VERSION`]).
fn newer_openclaw(rest: &str) -> bool {
    if rest.starts_with(openclaw::OPENCLAW_VERSION_REFUSED) {
        return true;
    }
    let Some(args) = rest.strip_prefix(openclaw::OPENCLAW_VERSION_UNREVIEWED) else {
        return false;
    };
    let Some(v) = args
        .split_once("version=")
        .map(|(_, v)| v.split([',', ')']).next().unwrap_or(""))
    else {
        return false;
    };
    let mut parts = v.trim().trim_matches('"').split('.').map(|p| {
        p.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse::<u32>()
            .ok()
    });
    match (
        parts.next().flatten(),
        parts.next().flatten(),
        parts.next().flatten(),
    ) {
        (Some(a), Some(b), Some(c)) => (a, b, c) > openclaw::MAX_REVIEWED_VERSION,
        _ => false,
    }
}

/// The cause code of a [`Readiness::Unavailable`] reason: `None` unless it
/// is a lockdown refusal ([`LOCKDOWN_PREFIX`]); otherwise one of
/// [`CAUSE_SETTING_ON`], [`CAUSE_RELEASE_UNREVIEWED`],
/// [`CAUSE_ENTRY_CHANGED`] or [`CAUSE_CONFIG_CHANGED`]. Only a code leaves
/// the connector this way, never the reason's text (which may name B's
/// config keys).
#[must_use]
pub fn refusal_cause(why: &str) -> Option<&'static str> {
    let rest = why.strip_prefix(LOCKDOWN_PREFIX)?;
    let rest = rest.strip_prefix("(live) ").unwrap_or(rest);
    if newer_openclaw(rest) {
        return Some(CAUSE_RELEASE_UNREVIEWED);
    }
    if names_switch(rest) {
        return Some(CAUSE_SETTING_ON);
    }
    let entry = rest.contains("agents.entries.")
        && (rest.contains(" is not exactly the template")
            || rest.contains(" other than the template"));
    Some(if entry {
        CAUSE_ENTRY_CHANGED
    } else {
        CAUSE_CONFIG_CHANGED
    })
}

/// The `[runtime]` key in `connector.toml` with which B serves a runtime
/// release Batonly has not reviewed: one other than the reviewed
/// release(s), which are the contract suite's pins in
/// `scripts/contract/versions.env` (an older one needs it too). Off by
/// default: what such a
/// release does by default, outside its tools, has not been checked
/// against the lockdown (docs/dev/openclaw-defaults.md). When it is on and
/// used, the connector says so on stderr at start and in `doctor`.
pub const UNREVIEWED_VERSION_OPT_IN: &str = "allow_unreviewed_runtime_version";

/// The stderr warning printed when [`UNREVIEWED_VERSION_OPT_IN`] lets an
/// unreviewed runtime release be served; `why` says which.
#[must_use]
pub fn unreviewed_version_warning(why: &str) -> String {
    format!(
        "batonly-connector: WARNING: serving an unreviewed runtime release because {UNREVIEWED_VERSION_OPT_IN} = true. {why}. Features it turns on by default are not covered by the lockdown and may reach requesters' turns; go back to the reviewed release and remove the setting as soon as you can"
    )
}

/// R7: OpenClaw puts the machine's name in every prompt of the shared agent
/// (`Runtime: ... host=<name>`, from `scutil --get ComputerName` on macOS
/// and `os.hostname()` elsewhere, read once per gateway process), and has no
/// setting to change or hide it. On a Mac the default computer name is
/// `<B's full name>'s MacBook ...`, so this is often B's real name. Printed
/// at start.
pub const OPENCLAW_HOST_NAME_WARNING: &str = "batonly-connector: warning: OpenClaw puts this computer's name in every prompt of the shared agent (Runtime: host=...), so a requester's agent can learn it; on a Mac that is the Computer Name, by default \"<your full name>'s MacBook ...\", i.e. your real name. OpenClaw has no setting for it. To hide it, rename the computer (macOS: System Settings > General > About > Name, or `sudo scutil --set ComputerName <name>`; Linux: `hostnamectl set-hostname <name>`) and restart the OpenClaw gateway";

/// Where to put the connector's data so the runtimes' prompts don't name B.
pub const DATA_DIR_REMEDY: &str =
    "put the connector's data directory outside your home (--data-dir or BATONLY_DATA_DIR)";

/// R7: the warning for `path`, which the runtime shows the model in every
/// prompt (OpenClaw's shared workspace and install, Hermes's home), when it
/// is under `home` (B's home directory) and so carries B's login name;
/// `None` otherwise. `what` names the path, `remedy` says how to move it.
/// The two are also compared with links resolved, when both exist: on
/// Windows a resolved path is spelled `\\?\C:\...`, which never starts
/// with a plain `C:\Users\...`, and on macOS `/var` is `/private/var`.
#[must_use]
pub fn prompt_path_warning(
    what: &str,
    path: &std::path::Path,
    home: &std::path::Path,
    remedy: &str,
) -> Option<String> {
    let under = |p: &std::path::Path, h: &std::path::Path| h.parent().is_some() && p.starts_with(h);
    let resolved = || {
        std::fs::canonicalize(path)
            .ok()
            .zip(std::fs::canonicalize(home).ok())
            .is_some_and(|(p, h)| under(&p, &h))
    };
    if home.parent().is_none() || !(under(path, home) || resolved()) {
        return None;
    }
    Some(format!(
        "batonly-connector: warning: {what} {} is inside your home directory, and the runtime shows this path to requesters' agents in every prompt, so they can learn your login name. To keep it out, {remedy}",
        path.display()
    ))
}

/// B's home directory as the R7 warnings read it: `HOME`, else
/// `USERPROFILE` (Windows sets no `HOME`), as `doctor` does; empty is unset.
/// The login-name scrub ([`crate::neutral_path`]) reads it the same way.
pub(crate) fn r7_home(
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<std::ffi::OsString> {
    ["HOME", "USERPROFILE"]
        .into_iter()
        .find_map(|k| var(k).filter(|h| !h.is_empty()))
}

/// [`prompt_path_warning`] against B's home ([`r7_home`]), printed when it
/// applies.
pub fn warn_prompt_path(what: &str, path: &std::path::Path, remedy: &str) {
    let Some(home) = r7_home(|k| std::env::var_os(k)) else {
        return;
    };
    if let Some(w) = prompt_path_warning(what, path, std::path::Path::new(&home), remedy) {
        batonly_core::elog!("{w}");
    }
}

/// The git root OpenClaw would show as `repo=` for `workspace` when it is
/// not the workspace itself: the nearest directory above it holding a
/// `.git`, if the workspace has none of its own. `None` otherwise. The
/// path is also looked at with symlinks resolved, so a symlinked
/// directory whose target is inside a repository counts.
#[must_use]
pub fn enclosing_git_root(workspace: &std::path::Path) -> Option<std::path::PathBuf> {
    fn above(w: &std::path::Path) -> Option<std::path::PathBuf> {
        w.ancestors()
            .skip(1)
            .find(|d| d.join(".git").exists())
            .map(std::path::Path::to_path_buf)
    }
    if workspace.join(".git").exists() {
        return None;
    }
    above(workspace).or_else(|| {
        std::fs::canonicalize(workspace)
            .ok()
            .and_then(|c| above(&c))
    })
}

/// `program` as the OS would run it, with symlinks resolved: a path with a
/// directory part as given (made absolute against the current directory),
/// a bare name looked up in `PATH`. `None` when it cannot be found.
#[must_use]
pub fn resolve_program(program: &std::path::Path) -> Option<std::path::PathBuf> {
    let found = if program.components().count() > 1 {
        std::path::absolute(program).ok()?
    } else {
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|d| d.join(program))
            .find(|p| p.is_file())?
    };
    std::fs::canonicalize(found).ok()
}

/// The files a program called `p` can be started from (#1380). On Windows a
/// name with no extension is `name.exe`, `name.cmd` or `name.bat`, in that
/// order, and never the bare name: the extensionless file beside an npm
/// `openclaw.cmd` is a shell script, which Windows cannot start (a search
/// that took it as the program found it, then failed to run it). A name
/// with an extension, and every name off Windows, is itself.
#[must_use]
pub(crate) fn program_files(p: &std::path::Path) -> Vec<std::path::PathBuf> {
    program_files_on(p, cfg!(windows))
}

/// [`program_files`] for a given system (tests run both on any host).
#[must_use]
pub(crate) fn program_files_on(p: &std::path::Path, windows: bool) -> Vec<std::path::PathBuf> {
    if windows && p.extension().is_none() {
        ["exe", "cmd", "bat"].map(|e| p.with_extension(e)).to_vec()
    } else {
        vec![p.to_path_buf()]
    }
}

/// The file to start for `name` (a path, or a bare name looked up on
/// `path_env`, absolute folders only), found here so that a Windows npm
/// shim (`openclaw.cmd`) is the one run, by its full path (#1380). `None`
/// when none is there.
#[must_use]
pub(crate) fn program_to_start(
    name: &std::path::Path,
    path_env: Option<&std::ffi::OsStr>,
) -> Option<std::path::PathBuf> {
    program_trust::search(&name.to_string_lossy(), None, path_env, name, &[], 1)
        .into_iter()
        .next()
}

/// A media type without its parameters, trimmed and lower case.
#[must_use]
pub fn essence(media: &str) -> String {
    media
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

/// Whether `media` is one of `accepted` (`text/*` style; empty accepts any).
#[must_use]
pub fn media_type_accepted(media: &str, accepted: &[String]) -> bool {
    // `text/plain; charset=utf-8` is `text/plain`; case does not matter.
    let media = essence(media);
    accepted.is_empty()
        || accepted.iter().any(|a| {
            *a == media
                || a.strip_suffix("/*")
                    .is_some_and(|top| media.split('/').next() == Some(top))
        })
}

/// Which files from A an adapter can hand to its runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileLimits {
    /// Largest file, bytes.
    pub max_file_bytes: u64,
    /// Accepted media types (`text/*` style); empty for any.
    pub media_types: Vec<String>,
    /// Most bytes of all files in one message together, if limited.
    pub max_total_bytes: Option<u64>,
    /// File text one file turn carries, if the adapter sends files too
    /// large for A's message in file turns ([`files`]); `None`: inline only.
    pub turn_bytes: Option<u64>,
}

impl FileLimits {
    /// At most how many file turns `count` files of `total` bytes take (0
    /// when inline only, or when they fit in one turn's budget): an upper
    /// bound, see [`files::max_file_turns`]. Each file turn is at least
    /// one model call.
    #[must_use]
    pub fn file_turns_for(&self, total: u64, count: usize) -> u64 {
        match self.turn_bytes {
            Some(b) if b > 0 && total > b => files::max_file_turns(total, count, b),
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// #1380: on Windows a name without an extension is never itself (npm's
    /// `openclaw` is a shell script); elsewhere it always is.
    #[test]
    fn a_windows_name_without_extension_is_tried_with_exe_cmd_and_bat_only() {
        let bare = Path::new("npm/openclaw");
        assert_eq!(
            program_files_on(bare, true),
            ["npm/openclaw.exe", "npm/openclaw.cmd", "npm/openclaw.bat"].map(Path::new)
        );
        assert_eq!(program_files_on(bare, false), [bare]);
        let named = Path::new("npm/openclaw.cmd");
        assert_eq!(program_files_on(named, true), [named]);
    }

    #[test]
    fn a_prompt_path_inside_the_home_is_warned_about() {
        let home = Path::new("/Users/alice");
        let w = prompt_path_warning(
            "the shared workspace",
            Path::new("/Users/alice/.config/batonly/connector/batonly-shared/research"),
            home,
            DATA_DIR_REMEDY,
        )
        .unwrap();
        assert!(w.contains("/Users/alice/.config/batonly"), "{w}");
        assert!(w.contains("BATONLY_DATA_DIR"), "{w}");
        for outside in ["/opt/batonly/connector", "/Users/alice2/x", "/Users"] {
            assert!(
                prompt_path_warning("x", Path::new(outside), home, "r").is_none(),
                "{outside}"
            );
        }
        // `HOME=/` would match every path: no warning.
        assert!(prompt_path_warning("x", Path::new("/opt/x"), Path::new("/"), "r").is_none());
    }

    /// A path inside the home spelled differently once links are resolved
    /// (Windows' `\\?\` form, macOS' `/private/var`) is still warned about;
    /// a sibling is not. Here the home is a link to a directory, and the
    /// path is spelled through the directory itself.
    #[cfg(unix)]
    #[test]
    fn a_prompt_path_inside_the_home_is_warned_about_with_links_resolved() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real-home");
        std::fs::create_dir_all(real.join("data")).unwrap();
        std::fs::create_dir_all(dir.path().join("other")).unwrap();
        let home = dir.path().join("home-link");
        std::os::unix::fs::symlink(&real, &home).unwrap();
        let inside = std::fs::canonicalize(real.join("data")).unwrap();
        assert!(!inside.starts_with(&home), "the spellings must differ");
        assert!(prompt_path_warning("x", &inside, &home, "r").is_some());
        let sibling = std::fs::canonicalize(dir.path().join("other")).unwrap();
        assert!(prompt_path_warning("x", &sibling, &home, "r").is_none());
    }

    #[test]
    fn the_r7_home_falls_back_to_userprofile() {
        let os = |v: &str| Some(std::ffi::OsString::from(v));
        let home = r7_home(|k| match k {
            "HOME" => os("/home/b"),
            "USERPROFILE" => os(r"C:\Users\b"),
            _ => None,
        });
        assert_eq!(home, os("/home/b"));
        // Windows: no HOME (or an empty one), USERPROFILE set.
        for h in [None, os("")] {
            let got = r7_home(|k| match k {
                "HOME" => h.clone(),
                "USERPROFILE" => os(r"C:\Users\b"),
                _ => None,
            });
            assert_eq!(got, os(r"C:\Users\b"));
        }
        assert_eq!(r7_home(|_| None), None);
    }

    #[test]
    fn roots_and_programs_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("a/b/c");
        std::fs::create_dir_all(&ws).unwrap();
        assert_eq!(enclosing_git_root(&ws), None);
        std::fs::create_dir_all(dir.path().join("a/.git")).unwrap();
        assert_eq!(enclosing_git_root(&ws), Some(dir.path().join("a")));
        // Reached through a symlink from outside the repository.
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&ws, &link).unwrap();
            let found = enclosing_git_root(&link).unwrap();
            assert_eq!(found, std::fs::canonicalize(dir.path().join("a")).unwrap());
        }
        // The workspace's own repo (OpenClaw's `git init`) wins: no warning.
        std::fs::create_dir_all(ws.join(".git")).unwrap();
        assert_eq!(enclosing_git_root(&ws), None);
        // A relative path with a directory part resolves against the cwd
        // (so it still works after the CLI's cwd changes).
        let bin = ws.join("tool");
        std::fs::write(&bin, "").unwrap();
        assert_eq!(
            resolve_program(&bin),
            Some(std::fs::canonicalize(&bin).unwrap())
        );
        assert_eq!(resolve_program(Path::new("no-such-dir/tool")), None);
    }
}
