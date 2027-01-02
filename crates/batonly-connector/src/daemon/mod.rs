//! B's connector daemon: the core of `batonly connector run`, wiring the
//! pieces together end to end.
//!
//! - **Identity and peers** come from the device's data directory
//!   ([`batonly_relay_client::device_dir`]): the key store and the peer files
//!   pairing wrote (#9).
//! - **Relay** ([`relay`]): one push-mode connection, reconnecting with
//!   backoff. Each delivered envelope is opened and checked
//!   ([`batonly_core::envelope::open`]), its seen-set and `seq` bookkeeping
//!   and payload committed in one transaction ([`wire::WireStore`]), then
//!   acked, then acted on. Sealed envelopes for A wait in a durable outbox
//!   until the relay confirms the push.
//! - **Tasks**: `a2a.request` payloads go to the [`Orchestrator`] (#14),
//!   which enforces the grant (#13: policy, revocation, audit) and drives
//!   the configured [`RuntimeAdapter`]. Its outbound payloads come back
//!   through [`RelayOutbox`], which seals each once.
//! - **Grants and cards**: [`DaemonHandle::issue_grant`] signs a grant for
//!   a paired A, stores it and sends `grant.issue` and `card.update`;
//!   [`DaemonHandle::revoke_grant`] runs the revocation plan. The
//!   `batonly grant` CLI reaches a running daemon through the command
//!   queue in the wire store ([`submit_command`]).
//! - **Unpairing and device key rotation** (`peers`): `pair.remove` revokes
//!   and forgets the peer; a `rotate` pins the new key unverified and
//!   allowlists it, and its grant is re-issued once B's user re-verifies it
//!   (`peer.confirm`, `batonly pair confirm`).
//! - **Re-verification** ([`reverify`]): `pair.verify.*` with a paired
//!   peer; a person answers every request (`batonly pair verify
//!   --respond`). A pair whose check failed or did not finish, or whose
//!   rotated key is not re-verified yet, is unverified: admission refuses
//!   its new tasks (`peer_unverified`) and no grant is issued to it.
//! - **Restart**: on start the orchestrator reconciles in-flight tasks
//!   ([`Orchestrator::reconcile_on_start`]) before any new payload is acted
//!   on; payloads committed but not acted on before a crash are acted on
//!   then, once; the relay redelivers what was never acked, and the seen
//!   set drops what was.
//!
//! Mode 2 is behind the [`Mode2Proxy`] seam. With
//! [`DaemonOptions::mode2_proxy`] set, the daemon wraps that loopback
//! proxy in [`crate::mode2::ProxyMode2`], offers mode 2 in cards and
//! grants, handles `credential.provide`, and sends signed usage records
//! (#17, #18). Without it, [`NoProxy`] and Mode 1 only.

pub mod activity;
pub mod blobs;
pub mod box_task_run;
pub mod box_tasks;
pub mod card;
pub(crate) mod check_record;
mod commands;
pub mod config;
// #387 PR H1: the control socket's config reads.
#[cfg(any(unix, windows))]
pub(crate) mod config_ops;
pub use config_ops::write::{
    FriendsKeyError, FriendsKeyWritten, HermesBinError, HermesBinWrite, put_back_friends_key,
    set_friends_copies, set_friends_key, set_hermes_bin,
};
pub mod control;
pub mod copies;
pub mod detect;
pub mod openclaw_defaults;
#[cfg(unix)]
pub mod openclaw_search;
// Tests: the docs' code tables against the code's lists.
#[cfg(test)]
mod doc_tables;
pub mod doctor;
mod enc_key;
pub mod erase;
mod erase_friend;
pub mod friends_check;
#[cfg(test)]
#[path = "old_identity_grant_tests.rs"]
mod old_identity_grant_tests;
// #387 PR F1: the event log the control socket's subscriptions read.
pub(crate) mod events;
mod grant_diff;
mod grant_preview;
mod grant_reissue;
mod inbox;
pub mod inspect;
mod invite_admit;
/// The most a friend's card may cost the owner (C16): screens show it, the
/// policy holds every card to it.
pub use invite_admit::ADMISSION_SPEND_USD;
pub(crate) mod invites_ctl;
pub mod key_hold;
pub mod keychain_denied;
// C26: the pages the lookup tool opened, per card.
pub mod lookup_count;
// C74: the home's public addresses, learned from the relay.
pub mod home_addresses;
pub mod web_search;
// #289: the inbox's lane executor (PR 3a), wired by `inbox` (PR 3b).
mod lanes;
// #387 PR G1: the control socket's list reads.
#[cfg(any(unix, windows))]
pub(crate) mod lists;
mod lookups_ops;
pub mod model_login;
// C17 (#1418): one friend at a time, said plainly.
pub(crate) mod gateway_recheck;
pub use gateway_recheck::{gateway_line, gateway_not_answering};
mod one_friend;
pub mod own_device;
pub mod own_rotation;
pub mod own_rotation_ctl;
pub mod own_rotation_doctor;
pub mod own_rotation_grants;
pub mod own_rotation_probe;
mod own_rotation_send;
pub(crate) mod owner_notices;
mod owner_skills_ops;
pub mod pair_invite;
mod peers;
mod pins;
#[allow(
    dead_code,
    reason = "named for the later Phase 2D issues; none reads it yet (C6)"
)]
mod planned_ops;
mod refusals;
mod relay;
pub mod relay_url;
mod remove_all;
pub mod reverify;
pub mod rotation_marks;
pub mod setup;
mod stale;
pub mod starter_ctl;
pub(crate) mod status;
pub mod supervise;
mod switch_reissue;
pub mod wire;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use batonly_core::a2a::{A2aRequest, JsonRpcResponse, codes};
use batonly_core::crypto::DeviceIdentity;
#[cfg(test)]
use batonly_core::crypto::DeviceKey;
use batonly_core::envelope::{
    self, ErrorCode, Payload, ReceiverState, SealParams, default_ttl, new_envelope_id,
};
use batonly_core::grant::{AgentGrant, Grant, GrantStatus};
use batonly_core::pairing::PeerRecord;
use batonly_core::types::{DeviceId, Mode, Timestamp, Uuid7};
use batonly_proxy::ZeroRetentionError;
use batonly_relay_client::client;
use batonly_relay_client::device_dir::{self, DataDir, LockGuard, PeerKeyUpdate};

/// One data directory's `daemon.lock`, held. Made only by
/// [`DaemonLock::take`], so holding one proves this process is the
/// connector of [`DaemonLock::data_dir`] (the control socket's bind
/// requires it, #387).
pub struct DaemonLock {
    _guard: LockGuard,
    data_dir: PathBuf,
}

impl std::fmt::Debug for DaemonLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonLock")
            .field("data_dir", &self.data_dir)
            .finish_non_exhaustive()
    }
}

impl DaemonLock {
    /// Take `data_dir`'s `daemon.lock`; `None` while another process
    /// holds it.
    ///
    /// # Errors
    ///
    /// The lock file cannot be made or opened.
    pub fn take(data_dir: &Path) -> Result<Option<Self>, device_dir::DataDirError> {
        Ok(
            device_dir::lock_file(&DataDir::new(data_dir).daemon_lock_path())?.map(|guard| Self {
                _guard: guard,
                data_dir: data_dir.to_path_buf(),
            }),
        )
    }

    /// The data directory whose lock this is.
    #[must_use]
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }
}
use serde_json::{Map, Value, json};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

pub use commands::{
    CONFIRM_POLICY, CONFIRMED_MAX_AGE_MS, Confirm, confirm_of, with_user_confirmation,
};
// The control socket (#387 E2b) takes an op's kind from the executor's
// table, never a list of its own.
#[cfg_attr(not(any(unix, windows)), allow(unused_imports))]
pub(crate) use commands::is_safety_op;
#[cfg(all(test, unix))]
pub(crate) use commands::table_ops;
pub use config::{
    AgentSpec, ConnectorConfig, GrantSpec, Isolation, RuntimeConfig, SkillSpec, UnnamedSkills,
};
pub use copies::{
    ContextOwner, CopiesSetup, CopyExpect, CopyRouter, FakeCopyRouter, ServingProbe, StartReport,
    TurnGate,
};
pub(crate) use grant_preview::OP_PREVIEW as GRANT_PREVIEW_OP;
use grant_preview::{BaseCheck, IssueDraft};
use inbox::process_inbox;
pub use owner_skills_ops::OwnerSkillsSetup;
#[doc(hidden)]
#[cfg(any(test, feature = "test-util"))]
pub use peers::unpair_progress_with;
pub use peers::{
    Delivery, OP_UNPAIR, UNPAIR_MAX_AGE_MS, UnpairOutcome, UnpairProgress, Unpaired,
    unpair_command, unpair_copy_step_started, unpair_progress,
};
use wire::{InboxRow, WireError, WireStore};

use crate::blob::BlobStore;
use crate::clock::{Clock, SystemClock};
use crate::identity_handle::IdentityHandle;
use crate::instances::GrantOps;
use crate::orchestrator::{
    AutoResubmit, Config as OrchestratorConfig, Deps, IssueFailure, Mode2Proxy, NoProxy,
    Orchestrator, OrchestratorError, RevocationJob,
};
use crate::outbox::{Outbox, OutboxError, OutboxMessage};
use crate::policy::{AgentOffer, ApprovalOutcome};
use crate::runtime::{AdapterCapabilities, FileLimits, Readiness, RuntimeAdapter};
use crate::store::TaskStore;

/// `<data dir>/connector`: the daemon's own files.
#[must_use]
pub fn connector_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("connector")
}

/// `<data dir>/connector/connector.toml`.
#[must_use]
pub fn config_path(data_dir: &Path) -> PathBuf {
    connector_dir(data_dir).join("connector.toml")
}

/// Whether a daemon is running on this data directory (holds its lock).
#[must_use]
pub fn is_running(data_dir: &Path) -> bool {
    DataDir::new(data_dir).daemon_running()
}

/// The relay connection's timers (#181).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelayTiming {
    /// How often to ping (relay.md § Connection: every 30 s).
    pub ping: Duration,
    /// Nothing heard from the relay, not even a pong, for this long: the
    /// connection is dead without a close having reached this side (sleep,
    /// a network change, a middlebox dropping it); end it rather than wait
    /// for TCP to give up.
    pub silent_for: Duration,
    /// Longest one relay request (or ping) may take before the connection
    /// is given up: a half-open connection would otherwise hold it until
    /// TCP gives up.
    pub request: Duration,
}

impl Default for RelayTiming {
    /// A ping every 25 s; dead after 60 s of silence (two missed pongs; the
    /// CLI's `task follow` uses the same); 30 s per request.
    fn default() -> Self {
        Self {
            ping: Duration::from_secs(25),
            silent_for: Duration::from_secs(60),
            request: Duration::from_secs(30),
        }
    }
}

/// How the daemon is set up.
#[allow(clippy::struct_excessive_bools)] // independent switches
pub struct DaemonOptions {
    /// The device's data directory (keys, peers, `connector/`).
    pub data_dir: PathBuf,
    /// The relay; default: the relay of the paired peers.
    pub relay_url: Option<String>,
    /// How long one sharer's pairing may take (`pair.invite`); tests
    /// shorten it.
    #[doc(hidden)]
    pub pair_limit: Duration,
    /// How long an invitation's link may wait to be read (tests shorten
    /// it).
    #[doc(hidden)]
    pub pair_link_wait: Duration,
    /// Shared agents.
    pub agents: Vec<AgentSpec>,
    /// The runtime.
    pub adapter: Arc<dyn RuntimeAdapter>,
    /// The Mode 2 proxy seam ([`NoProxy`] until #17/#18 wire it).
    pub proxy: Arc<dyn Mode2Proxy>,
    /// Whether [`Self::proxy`] really serves Mode 2. Only then is mode 2
    /// offered in cards and accepted in grants and tasks.
    pub mode2: bool,
    /// The bound Mode 2 proxy for the shared profile and its settings.
    /// When set, it replaces [`Self::proxy`] and turns [`Self::mode2`] on.
    pub mode2_proxy: Option<(Arc<batonly_proxy::Proxy>, crate::mode2::Mode2Settings)>,
    /// The bound, metered Mode 1 proxy for the shared profile
    /// ([`crate::mode2::bind_mode1`], #284), its settings (only
    /// `handover_quiet` applies) and the caps it enforces
    /// ([`crate::mode2::mode1_caps_at_start`]). When set (and
    /// [`Self::mode2_proxy`] is not), it replaces [`Self::proxy`]: every
    /// Mode 1 task runs in a session on B's key, one at a time.
    pub mode1_proxy: Option<(
        Arc<batonly_proxy::Proxy>,
        crate::mode2::Mode2Settings,
        crate::policy::Mode1Caps,
    )>,
    /// Friends' cards on the owner's key (C16 part 4): the owner's
    /// warnings and "Check again" (`friends.check`). `None` where the
    /// connector serves none.
    pub friends_check: Option<Arc<friends_check::FriendsCheck>>,
    /// The connector's clock.
    pub clock: Arc<dyn Clock>,
    /// Orchestrator tunables. `audit_dir` defaults to
    /// `<data dir>/connector/audit`.
    pub orchestrator: OrchestratorConfig,
    /// How often timers and housekeeping run (CLI commands are looked at
    /// at least every 250 ms, in their own loop).
    pub tick: Duration,
    /// The least time between two starter-status `card.update`s to one
    /// peer (default 10 s; several changes in it share one).
    pub starter_card_every: Duration,
    /// Relay connection options (client string, delivery window). A set
    /// `ts` (tests with a manual relay clock) is the relay's time at the
    /// start: each connection signs it plus how far [`Self::clock`] moved
    /// since.
    pub client: client::Options,
    /// Act on committed payloads (the default). `false` keeps them in the
    /// inbox unacted, for tests of the crash windows.
    #[doc(hidden)]
    pub act_on_inbox: bool,
    /// Tests: dropping the instance lists queued before the start fails, as
    /// a store error would (the start must then be refused).
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub fail_dropping_queued_lists: bool,
    /// Accept the `test.panic` command (it panics), for tests of the
    /// command loop.
    #[doc(hidden)]
    pub test_commands: bool,
    /// For tests: stops B's erase of its relay data between the relay's ok
    /// and the forgetting ([`erase::ErasePause`]).
    #[doc(hidden)]
    pub erase_pause: Option<Arc<erase::ErasePause>>,
    /// For tests: this many erase purges fail (the relay refuses) before
    /// anything is sent; the counter counts down.
    #[doc(hidden)]
    pub fail_purges: Option<Arc<std::sync::atomic::AtomicU32>>,
    /// For tests: faults to inject into the daemon's loops
    /// ([`supervise::Faults`]). Not built without the `test-util` feature.
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub faults: Option<Arc<supervise::Faults>>,
    /// For tests: offer the six-word check to friends in a browser on this
    /// daemon, as a build with
    /// [`crate::invites::six_words::BROWSER_SIX_WORD_CHECK`] on would (C40).
    /// Not built without the `test-util` feature.
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub browser_check_for_tests: bool,
    /// The blob store. `None` (the default) is the relay's blob store over
    /// the daemon's own connection ([`blobs::RelayBlobStore`]); tests may
    /// pass a [`crate::blob::MemoryBlobStore`].
    pub blobs: Option<Arc<dyn BlobStore>>,
    /// The relay store refreshes a result blob for `GetTask` when its upload
    /// has less than this left (default one hour). Tests set it high.
    #[doc(hidden)]
    pub blob_refresh_margin: Option<Duration>,
    /// Storage origins the relay store's blob URLs must be on
    /// (`connector.toml` `blob_origins`, checked there; RL-09). Empty: any
    /// public `https` host the relay names.
    pub blob_origins: Vec<String>,
    /// The data directory's `daemon.lock`, when the caller took it before
    /// setting up the runtime ([`run_from_config`]); `None`: `start` takes it.
    pub lock: Option<DaemonLock>,
    /// The relay connection's timers; tests shorten them.
    #[doc(hidden)]
    pub relay_timing: RelayTiming,
    /// `[sharing]`: with `multiple_requesters`, a second requester device
    /// may be granted an agent another one holds a live grant on
    /// ([`crate::sharing`]). Default: one requester per agent.
    pub sharing: config::SharingConfig,
    /// Per agent, the skills the runtime verifiably loads and where they
    /// run ([`config::skill_runs_in`], #427): cards list only those.
    /// `None` (the default, and the fake runtime): cards list the
    /// configured skills.
    pub skill_runs_in: Option<BTreeMap<String, BTreeMap<String, Vec<String>>>>,
    /// The owner's skills switched on from the app or the terminal (C19,
    /// [`crate::owner_skills`]). `None` (the default, the fake runtime): no
    /// switches apply, no `skill.*` op is served and nothing is watched.
    pub owner_skills: Option<OwnerSkillsSetup>,
    /// Per-requester copies (#425, 12c PR 6a) for the agents with
    /// `isolation = "per_requester"`. `None` (the default): every agent is
    /// served `shared`, as before.
    pub copies: Option<CopiesSetup>,
    /// What the Mode 3 attempt host (B's Hermes against A's sandbox,
    /// [`crate::mode3::host`]) is built from. `None` (the default): no host,
    /// so a Mode 3 task is never run (admission refuses it). The host also
    /// needs [`Self::mode2_proxy`] (the attempt's model session).
    #[cfg(unix)]
    pub mode3_host: Option<crate::mode3::host::HostConfig>,
    /// OpenClaw: the adapter whose Mode 3 slots the attempts run in
    /// ([`config::BuiltRuntime::openclaw_mode3`]). With it the host is an
    /// OpenClaw one. An OpenClaw connector without it gets no host at all
    /// (a Hermes host must never be installed over an OpenClaw runtime).
    #[cfg(unix)]
    pub mode3_openclaw: Option<Arc<crate::runtime::openclaw::OpenClawAdapter>>,
    /// Per agent, the sandbox its card's Mode 3 entry names: the agents
    /// that are ready for Mode 3 ([`config::mode3_sandboxes`]). Empty (the
    /// default): no card lists Mode 3 and no Mode 3 task is admitted. It
    /// counts only with [`Self::mode3_host`] and [`Self::mode2_proxy`].
    pub mode3_sandboxes: BTreeMap<String, batonly_core::mode3::CardSandbox>,
    /// The registered runner for Phase 3 box tasks. `None` (the default):
    /// no box task command is served, and every one is refused
    /// `box_task_unavailable` (fail closed). When set, the daemon builds one
    /// [`box_tasks::BoxTasks`] with the default policy and durable state
    /// under `<connector>/box-tasks`; callers cannot supply a policy or a
    /// bypass.
    pub box_task_runner: Option<Arc<dyn box_task_run::TaskRunner>>,
    /// Optional probe gate for box tasks (the probe implementation lives in
    /// its own module). `None`: no probe hook. When set, each admission runs
    /// `before_task` before any daily slot is reserved, and
    /// [`DaemonHandle::box_task_agent_updated`] runs `agent_updated`; both
    /// fail closed with `box_task_probe_failed`.
    pub box_task_probe_gate: Option<Arc<dyn box_tasks::BoxTaskProbeGate>>,
    /// Serve the control socket (#387, [`crate::control`]: the Unix socket, or on
    /// Windows the named pipe). `batonly connector run` sets it;
    /// the default is off, so in-process daemons of tests bind nothing.
    pub control_socket: bool,
    /// The connector was started with `--config` naming a file other than
    /// the data directory's `connector/connector.toml`: every config op,
    /// over the socket and in the executor, is refused (`config_invalid`,
    /// `problem: other_config_file`). [`run_from_config`] sets it.
    pub other_config_file: bool,
}

/// Whether this build of the connector serves Mode 3 at all (mode3.md
/// § 14): the one place it can be switched off for every agent. On since
/// 12e PR 3c. It serves nothing by itself: an agent is served only when B
/// set it up ([`config::mode3_sandboxes`]: a sandbox in `connector.toml`
/// and an enabled, unchanged Hermes template) on a connector with the
/// attempt host ([`DaemonOptions::mode3_host`]), to a peer B holds as
/// own-device, under a grant that names mode 3.
pub const MODE3_SERVED: bool = true;

impl std::fmt::Debug for DaemonOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonOptions")
            .field("data_dir", &self.data_dir)
            .field("relay_url", &self.relay_url)
            .field("agents", &self.agents)
            .finish_non_exhaustive()
    }
}

impl DaemonOptions {
    /// Defaults: system clock, no Mode 2, a 2 s tick.
    #[must_use]
    pub fn new(
        data_dir: PathBuf,
        agents: Vec<AgentSpec>,
        adapter: Arc<dyn RuntimeAdapter>,
    ) -> Self {
        Self {
            data_dir,
            relay_url: None,
            pair_limit: pair_invite::SESSION_LIMIT,
            pair_link_wait: pair_invite::LINK_READ_WITHIN,
            agents,
            adapter,
            proxy: Arc::new(NoProxy),
            mode2: false,
            mode2_proxy: None,
            mode1_proxy: None,
            friends_check: None,
            clock: Arc::new(SystemClock),
            orchestrator: OrchestratorConfig {
                default_wall_clock_s: Some(config::DEFAULT_WALL_CLOCK_S),
                mode3_served: MODE3_SERVED,
                readiness_watch: Some(crate::orchestrator::READINESS_WATCH_EVERY),
                ..OrchestratorConfig::default()
            },
            tick: Duration::from_secs(2),
            starter_card_every: STARTER_CARD_EVERY,
            client: client::Options::default(),
            act_on_inbox: true,
            #[cfg(any(test, feature = "test-util"))]
            fail_dropping_queued_lists: false,
            test_commands: false,
            erase_pause: None,
            fail_purges: None,
            #[cfg(any(test, feature = "test-util"))]
            faults: None,
            #[cfg(any(test, feature = "test-util"))]
            browser_check_for_tests: false,
            blobs: None,
            blob_refresh_margin: None,
            blob_origins: Vec::new(),
            lock: None,
            relay_timing: RelayTiming::default(),
            sharing: config::SharingConfig::default(),
            skill_runs_in: None,
            owner_skills: None,
            copies: None,
            #[cfg(unix)]
            mode3_host: None,
            #[cfg(unix)]
            mode3_openclaw: None,
            mode3_sandboxes: BTreeMap::new(),
            box_task_runner: None,
            box_task_probe_gate: None,
            control_socket: false,
            other_config_file: false,
        }
    }
}

/// Why the daemon (or one of its operations) failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DaemonError {
    /// Another daemon holds this data directory.
    #[error("a connector is already running on {0}")]
    AlreadyRunning(PathBuf),
    /// Setting up failed.
    #[error("{0}")]
    Setup(String),
    /// The peer is not paired with this device.
    #[error("{0} is not paired with this device; pair first (`batonly pair show`)")]
    UnknownPeer(DeviceId),
    /// The grant request is invalid.
    #[error("{0}")]
    Grant(String),
    /// No grant for that peer.
    #[error("no grant for {0}")]
    NoGrant(DeviceId),
    /// A peer operation (re-check after a key rotation) does not apply.
    #[error("{0}")]
    Peer(String),
    /// A task operation (B's stop) does not apply.
    #[error("{0}")]
    Task(String),
    /// An orchestrator failure.
    #[error(transparent)]
    Orchestrator(#[from] OrchestratorError),
    /// A wire store failure.
    #[error(transparent)]
    Wire(#[from] WireError),
    /// A grant with mode 2 is refused (#524): the shared agent's model has
    /// no zero-retention endpoint, or that could not be checked.
    #[error("{0}")]
    Mode2Model(batonly_proxy::ZeroRetentionError),
    /// B's starter ask is refused (starter-tasks.md § 9):
    /// `starter_needs_a_paid`, `starter_out_of_range`, `starter_key_missing`.
    #[error("{message}")]
    Starter {
        /// The code ([`config::starter_code`]).
        code: &'static str,
        /// For B.
        message: String,
    },
    /// A grant was not issued because something overtook it: `superseded`
    /// (a revoke, an unpair or an unpairing began after the issue did) or
    /// `stale_revision` (a revision not newer than the stored one).
    #[error("{message}")]
    Refused {
        /// The code.
        code: &'static str,
        /// For B.
        message: String,
    },
    /// B's own device key change (#279) refused or failed a step: a stable
    /// `rotation_*` code and the words for B's user.
    #[error("{message}")]
    Rotation {
        /// The code.
        code: &'static str,
        /// For B.
        message: String,
    },
    /// A per-requester copy refused or failed (#425, instances.md § 9):
    /// `mixed_payer`, `disk_low`, `create_failed`, `rotation_held`, and
    /// B's `instance` command codes.
    #[error("{message}")]
    Copy {
        /// The § 9 code.
        code: &'static str,
        /// Its params.
        params: Value,
        /// For B.
        message: String,
    },
}

impl DaemonError {
    /// A stable code for views to key on, where the failure has one.
    #[must_use]
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::Mode2Model(e) => Some(e.code()),
            Self::Copy { code, .. }
            | Self::Starter { code, .. }
            | Self::Refused { code, .. }
            | Self::Rotation { code, .. } => Some(code),
            _ => None,
        }
    }

    /// The parameters of [`Self::code`].
    #[must_use]
    pub fn params(&self) -> Value {
        match self {
            Self::Mode2Model(e) => e.params(),
            Self::Copy { params, .. } => params.clone(),
            _ => json!({}),
        }
    }
}

/// What one issue carries into [`Shared::publish_grant`] beyond the grant.
pub(super) struct IssueRun {
    /// [`Shared::mode2_model_check`], run before `grant_ops`.
    pub(super) model_check: Option<Result<(), ZeroRetentionError>>,
    /// What the issue began under (5a).
    pub(super) baseline: IssueStamp,
    /// The grant this one replaces after B's own key change (#279, step 8),
    /// for its audit record.
    pub(super) replacing: Option<crate::orchestrator::Replacing>,
}

/// What an issue began under (5a): the peer's epoch when the command was
/// queued or the call was made, and that moment. The epoch is memory only;
/// the moment is compared with the durable revoked grant, so an issue a
/// restart replays is still overtaken by a revoke that came after it was
/// queued.
#[derive(Debug, Clone, Copy)]
pub(super) struct IssueStamp {
    pub(super) epoch: u64,
    /// For a command queued before this process started (a replay): when it
    /// was queued. Only then is the durable revoked grant consulted; inside
    /// one run the epoch decides, so a wall clock that moved back refuses
    /// nothing.
    pub(super) replay_from_ms: Option<i64>,
}

impl IssueRun {
    pub(super) fn new(
        model_check: Option<Result<(), ZeroRetentionError>>,
        baseline: IssueStamp,
    ) -> Self {
        Self {
            model_check,
            baseline,
            replacing: None,
        }
    }

    /// This issue replaces a grant the old device key signed (#279).
    pub(super) fn replacing(mut self, r: crate::orchestrator::Replacing) -> Self {
        self.replacing = Some(r);
        self
    }
}

/// Codes of B's command results that have no home type (errors.md § B
/// command results and errors).
pub(crate) mod cmd_code {
    /// The connector failed running the command, or no more specific code
    /// fits.
    pub const COMMAND_FAILED: &str = "command_failed";
    /// The connector does not know this `op`.
    pub const UNKNOWN_COMMAND: &str = "unknown_command";
    /// The command is missing a field or has a bad one.
    pub const BAD_REQUEST: &str = "bad_request";
    /// The command names no task.
    pub const NO_TASK_NAMED: &str = "no_task_named";
    /// The command names no paired device.
    pub const NO_PEER_NAMED: &str = "no_peer_named";
    /// The command names no re-verification session.
    pub const NO_SESSION_NAMED: &str = "no_session_named";
    /// The unpairing names no pin.
    pub const UNPAIRING_NAMES_NO_PIN: &str = "unpairing_names_no_pin";
    /// A store or a file of the connector could not be read or written.
    pub const STORE_ERROR: &str = "store_error";
}

/// Whether a daemon started with `opts` offers the six-word check to friends
/// in a browser (C40): only the build's
/// [`crate::invites::six_words::BROWSER_SIX_WORD_CHECK`], or in a test build
/// the test's own turn-on.
fn browser_check_of(opts: &DaemonOptions) -> bool {
    #[cfg(any(test, feature = "test-util"))]
    if opts.browser_check_for_tests {
        return true;
    }
    #[cfg(not(any(test, feature = "test-util")))]
    let _ = opts;
    crate::invites::six_words::BROWSER_SIX_WORD_CHECK
}

/// A refused command's result, the one shape every refusal site builds:
/// `{"ok": false, "code", "error", "params", "reason"}`. `code` is the one
/// stable field, `error` is English for a person, and `params` holds data.
/// `reason` mirrors `code` for one release, for CLIs and desktop builds
/// that read that name; it goes in Phase 3 (errors.md).
#[must_use]
pub(crate) fn command_refusal(code: &str, error: impl Into<String>, params: Value) -> Value {
    let mut v = json!({"ok": false, "code": code, "error": error.into(), "reason": code});
    v["params"] = params;
    v
}

/// [`command_refusal`] for a failed step: the error's own code and
/// parameters when it has them, else `command_failed`.
#[must_use]
pub(crate) fn command_refusal_of(e: &DaemonError) -> Value {
    command_refusal(
        e.code().unwrap_or(cmd_code::COMMAND_FAILED),
        e.to_string(),
        e.params(),
    )
}

/// The daemon's `grant.preview` for its control socket (#387 PR G2): it
/// holds the daemon weakly, so the socket never keeps a stopped daemon's
/// state alive.
#[cfg(any(unix, windows))]
fn grant_previewer(shared: &Arc<Shared>) -> crate::control::GrantPreviewer {
    let weak = Arc::downgrade(shared);
    Arc::new(move |peer, spec| {
        let weak = weak.clone();
        Box::pin(async move {
            match weak.upgrade() {
                Some(s) => s.grant_preview_answer(&peer, spec.as_ref()).await,
                None => Err(command_refusal(
                    cmd_code::COMMAND_FAILED,
                    "the connector is stopping",
                    json!({}),
                )),
            }
        })
    })
}

/// How often a dropped `tunnel.*` message of one device is logged at most.
const TUNNEL_DROP_LOG_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// The log line for a `tunnel.*` message dropped because this device does
/// not hold the pair with its sender as own-device (more of them from the
/// same device within a minute are not logged).
fn tunnel_dropped_line(kind: &str, peer: &DeviceId) -> String {
    format!(
        "batonly-connector: dropped a {kind} from {peer}: the pair is not held as an own device (Mode 3 runs only between a person's own devices); more from it within a minute are dropped without a log line"
    )
}

/// Whether `g` shares an agent in mode 2 (A pays the tokens).
fn has_mode2(g: &Grant) -> bool {
    g.agents
        .iter()
        .any(|a| a.modes.contains(&Mode::APaysTokens))
}

/// The Mode 2 model check's verdict on a grant with mode 2 (#524):
/// `check` is its result (`None`: not run), `held` whether the requester
/// already holds a grant with mode 2 (a revision, or a rotation's
/// re-issue). A model without a usable zero-retention endpoint is refused;
/// a check that could not be made refuses a new grant (fail closed) and is
/// only a warning (`Ok(Some(_))`) for a held one.
fn mode2_model_decision(
    check: Option<Result<(), ZeroRetentionError>>,
    held: bool,
) -> Result<Option<ZeroRetentionError>, ZeroRetentionError> {
    let e = match check {
        Some(Ok(())) => return Ok(None),
        Some(Err(e)) => e,
        None => ZeroRetentionError::Unknown {
            model: String::new(),
            why: "the check was not run".to_owned(),
        },
    };
    match e {
        ZeroRetentionError::Unknown { .. } if held => Ok(Some(e)),
        e => Err(e),
    }
}

/// Whether the agent's model calls through the Mode 2 proxy carry tools
/// (#757), so the model check needs a zero-retention endpoint with tool
/// support: unless the shared agent is allowed no tool (`no_tools`: Hermes,
/// #438) and no agent is set up for Mode 3 (`mode3_agents`; its attempts'
/// profiles allow tools).
fn mode2_tools_needed(no_tools: bool, mode3_agents: bool) -> bool {
    !no_tools || mode3_agents
}

/// The function tools the Hermes shared agent's model requests may offer
/// through Batonly's proxies: the lookup tool's tools, by their exact
/// names, when the agent's lookups are on (C62; web search where this
/// build offers it, C63); else none. Not for OpenClaw, whose shared
/// agent's proxies do not refuse tools.
fn hermes_lookup_tools(cfg: &ConnectorConfig) -> Vec<String> {
    let hermes = matches!(cfg.runtime, RuntimeConfig::Hermes { .. });
    cfg.agents
        .first()
        .filter(|a| hermes && cfg.lookups_given(&a.id))
        .map(|_| crate::lookup::give::hermes_tools())
        .unwrap_or_default()
}

/// What happened to one delivered envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiveOutcome {
    /// Committed; it will be acted on. Ack it.
    Accepted,
    /// Dropped (a replay, or a receiving check failed). Ack it.
    Dropped(ErrorCode),
    /// Could not be committed. Do not ack; the relay delivers it again.
    StoreFailed,
}

/// Meta key prefix of remembered cancels, `<prefix><peer>/<messageId>`;
/// the value is when it lapses (ms).
const CANCEL_PENDING: &str = "cancel_pending/";

/// How long a by-`messageId` cancel that found no task waits for its
/// `SendMessage` (task-lifecycle.md § Cancel).
const CANCEL_PENDING_MS: i64 = 10 * 60 * 1000;

/// The cancel marks live in the wire store, where a restart finds them
/// (task-lifecycle.md § Cancel); the orchestrator reads and writes them
/// under its admission lock ([`crate::orchestrator::CancelMarks`]).
impl crate::orchestrator::CancelMarks for Sealer {
    fn is_marked(&self, sender: &DeviceId, message_id: &str) -> bool {
        let now = self.clock.now().unix_millis();
        self.wire
            .meta(&format!("{CANCEL_PENDING}{sender}/{message_id}"))
            .ok()
            .flatten()
            .is_some_and(|until| until.parse::<i64>().is_ok_and(|u| u > now))
    }

    fn mark(&self, sender: &DeviceId, message_id: &str) {
        let until = self
            .clock
            .now()
            .unix_millis()
            .saturating_add(CANCEL_PENDING_MS);
        if let Err(e) = self.wire.set_meta(
            &format!("{CANCEL_PENDING}{sender}/{message_id}"),
            &until.to_string(),
        ) {
            batonly_core::elog!("batonly-connector: remembering a cancel: {e}");
        }
    }
}

/// Push the lapse time of every existing cancel mark named by a
/// `SendMessage` in `rows` to `now_ms` plus [`CANCEL_PENDING_MS`]. Nothing
/// is created here.
fn renew_marks_in(wire: &WireStore, rows: &[InboxRow], now_ms: i64) {
    let until = now_ms.saturating_add(CANCEL_PENDING_MS).to_string();
    for key in queued_send_message_marks(rows) {
        let _ = wire.set_meta_existing(&key, &until);
    }
}

/// The cancel-mark keys ([`CANCEL_PENDING`]) of the `SendMessage` rows in
/// `rows`: the marks that may be waiting for one of these messages.
fn queued_send_message_marks(rows: &[InboxRow]) -> Vec<String> {
    rows.iter()
        .filter(|row| row.kind == "a2a.request")
        .filter_map(|row| {
            let rpc = row.body.get("rpc")?;
            if rpc.get("method")?.as_str()? != "SendMessage" {
                return None;
            }
            let mid = rpc.pointer("/params/message/messageId")?.as_str()?;
            Some(format!("{CANCEL_PENDING}{}/{mid}", row.peer))
        })
        .collect()
}

/// Least time between two `card.list` answers to one peer.
/// #409: the longest the runtime may take to clean a shared agent whose
/// grant expired; grant operations wait meanwhile, so it is bounded. A clean
/// that takes longer counts as failed and is tried again at the next tick.
const EXPIRY_CLEAN_LIMIT: Duration = Duration::from_secs(120);

const CARD_LIST_EVERY: Duration = Duration::from_secs(10);

/// The failed-send count after a starter `card.update` attempt: a send is
/// reset, an error counts as one more failure (and doubles the wait), and a
/// send dropped by the outbox's flow control (`Ok(false)`) is not a failure,
/// so the count stays and the next try is one normal interval away
/// (12Q-B-17).
fn starter_card_fails<E>(fails: u32, sent: &Result<bool, E>) -> u32 {
    match sent {
        Ok(true) => 0,
        Ok(false) => fails,
        Err(_) => fails.saturating_add(1),
    }
}

/// The default of [`DaemonOptions::starter_card_every`].
const STARTER_CARD_EVERY: Duration = Duration::from_secs(10);

/// Least time between two re-reads of the peer files for unknown senders.
const RELOAD_EVERY: Duration = Duration::from_secs(2);

/// How often the command loop looks at the CLI's queue (at most; never less
/// often than the tick).
const COMMAND_POLL: Duration = Duration::from_millis(250);

/// Meta key: when the command loop last ran (Unix ms, system clock). Set
/// while the daemon takes CLI commands, cleared when it stops.
const COMMANDS_ALIVE: &str = "daemon/commands_alive";

/// How often the command loop's timer refreshes [`COMMANDS_ALIVE`].
const COMMANDS_ALIVE_EVERY: Duration = Duration::from_secs(1);

/// A [`COMMANDS_ALIVE`] older than this means the command loop is not
/// running, though the daemon may hold its lock; [`COMMAND_RUNNING`] then
/// counts for nothing either.
const COMMANDS_ALIVE_STALE_MS: i64 = 10_000;

/// Meta key: the number of the OLDEST CLI command the daemon is running now.
/// One number, so the readers that parse an `i64` keep working; every running
/// command also has a key of its own under [`COMMAND_RUNNING_EACH`].
const COMMAND_RUNNING: &str = "daemon/command_running";

/// Prefix of the per-command marks: `daemon/command_running/<n>` is present
/// while command `n` is running (or deferred and not yet answered).
const COMMAND_RUNNING_EACH: &str = "daemon/command_running/";

/// Prefix of the "done" records of revoke commands: `daemon/revoke_done/<n>`
/// holds the result of command `n`'s revocation job from the job's end to
/// the end of the command's ticket. A command whose row was not finished
/// before the connector died is polled again; it finds this and answers
/// "already revoked" with what the job did, not "no grant".
const REVOKE_DONE: &str = "daemon/revoke_done/";

/// [`submit_command_observed`] reports the command's state only once it has
/// waited this long, so a command that is done at once prints nothing.
const QUIET_FOR: Duration = Duration::from_secs(2);

// ---------- sealing ----------

/// Seals payloads for peers into the wire store's outbox.
/// What `grant revoke` revoked.
enum Revoked {
    /// The grant's revoked revision, and the tasks this call canceled
    /// (`None`: it finished an earlier revocation).
    Grant(Box<Grant>, Option<Vec<String>>),
    /// The peer's current grant did not parse: it was set aside and these
    /// tasks canceled, with no revoked revision (audit CN-10).
    Unreadable {
        /// Its grant ID.
        grant_id: Uuid7,
        /// The tasks canceled.
        canceled: Vec<String>,
    },
}

struct Sealer {
    wire: WireStore,
    dir: DataDir,
    /// The device identity: the signing key and the encryption key ring,
    /// shared with every other holder ([`crate::identity_handle`]).
    keys: IdentityHandle,
    /// The loaded pins, each with the generation that says which pairing it
    /// is: a receive opened under one pairing commits only under that same
    /// pairing, whatever the clock says ([`pairing_unchanged`], #597).
    peers: RwLock<pins::Pins>,
    clock: Arc<dyn Clock>,
    /// Wakes the relay loop when something was sealed.
    notify: Notify,
    /// Pairs flagged unverified on this device whose record could not be
    /// saved: they stay unverified in memory, whatever a reload of the peer
    /// files reads, until a re-verification matches.
    flagged: Mutex<std::collections::HashSet<DeviceId>>,
    /// The relay's refusals of the outbox's envelopes ([`refusals`]).
    refusals: refusals::Refusals,
    /// What each peer can make this device answer ([`refusals`]).
    answers: refusals::AnswerBudget,
    /// The small error answers to requests over [`Self::answers`]
    /// ([`refusals::AnswerBudget::busy`]).
    busy: refusals::AnswerBudget,
    /// The envelope bytes each peer can make this device send it
    /// ([`refusals::ByteBudget`], #572).
    bytes: refusals::ByteBudget,
    /// After `relay.rate_limited`, the envelopes heavy drawers drew wait
    /// past the pause ([`refusals::DrawerHolds`], #572).
    holds: refusals::DrawerHolds,
    /// Envelopes sealed again after a stale-key refusal, per peer and
    /// window ([`stale::RESEAL_CAP`], #446).
    reseals: stale::ResealCap,
    /// Lines logged per peer for refused rows that went nowhere
    /// ([`stale::LossLog`]).
    loss_log: stale::LossLog,
    /// Copies of a task's latest event after its answer was sealed again,
    /// per peer and window ([`stale::COPY_CAP`]).
    copies: stale::ResealCap,
    /// Bytes of those copies, per peer and window ([`stale::COPY_BYTES`]).
    copy_bytes: stale::CopyBytes,
    /// Per peer, the envelopes of the `SendMessage` requests acted on whose
    /// answer is not sealed or given up yet: that answer always goes,
    /// whatever the peer's byte budget, and is never held as drawn (#572).
    /// At most [`MAX_SEND_MESSAGES`] per peer, the oldest forgotten first.
    send_messages: Mutex<HashMap<String, std::collections::VecDeque<String>>>,
    /// The key statement and grant sent in reaction to a peer, and lost
    /// state sent again, at most once per interval ([`refusals`]).
    reactions: refusals::Reactions,
    /// Peers whose lost state is being sent again ([`Shared::resend_state`]),
    /// each with what was noted for it since that began
    /// ([`Self::note_lost_state`]). The connector's changes to `resend/`
    /// notes (noting, reasons, a resend's end, forgetting a peer) are made
    /// under this lock, so a resend's end never undoes a note made while
    /// it ran.
    resending: Mutex<Resending>,
    /// The daemon, for whether a peer holds a live grant; weak, since the
    /// daemon holds this sealer. Unset in unit tests (every peer then counts
    /// as granted).
    daemon: std::sync::OnceLock<std::sync::Weak<Shared>>,
    /// Pairs whose own-device mark was cleared on this device and whose
    /// record is not known to be saved without it (noted in the store, and
    /// read back at start): they stay unmarked, whatever a reload of the
    /// peer files reads, until the record is saved ([`own_device`]).
    unmarked: Mutex<std::collections::HashSet<DeviceId>>,
    /// Pairs being forgotten, from the moment their `pair.remove` or
    /// device key rotation is accepted until the pin is gone, with the
    /// reason their tasks end with: not held as own-device meanwhile
    /// ([`own_device`]).
    retiring: Mutex<HashMap<DeviceId, batonly_core::protocol::TaskReason>>,
    /// Loaded pairs whose record the last reload of the peer files did not
    /// read (the file is gone or can't be read): not held as own-device
    /// until it is read again ([`own_device`]).
    unread: Mutex<std::collections::HashSet<DeviceId>>,
    /// Pairs whose record has the own-device mark without a confirmation
    /// and could not be saved without it: logged once ([`own_device`]).
    unconfirmed_unsaved: Mutex<std::collections::HashSet<DeviceId>>,
}

/// Why an outbox row could not be sealed again ([`Sealer::reseal`]).
#[derive(Debug)]
struct ResealError {
    /// It never will be (no longer paired, lifetime ended, no payload
    /// kept): the row is dropped. Otherwise it is kept and tried later.
    lasting: bool,
    why: String,
}

impl ResealError {
    fn lasting(why: impl Into<String>) -> Self {
        Self {
            lasting: true,
            why: why.into(),
        }
    }

    fn transient(why: impl Into<String>) -> Self {
        Self {
            lasting: false,
            why: why.into(),
        }
    }
}

/// Sending failed.
#[derive(Debug)]
enum SendError {
    UnknownPeer,
    /// The peer's pinned encryption key can't be used
    /// ([`PeerRecord::enc_key_invalid`]): nothing is sealed to it, up front,
    /// until it sends a usable newer key or the two devices pair again.
    KeyInvalid,
    /// Sealing fails the same way every time ([`seal_failure_lasts`]).
    Unsendable(String),
    /// Dropped by the outbox's flow control and logged by
    /// [`Sealer::send`]: the relay has refused this recipient's envelopes
    /// for too long ([`refusals::stop_sealing`]), or it is over its budget
    /// for answers ([`refusals::AnswerBudget`]).
    Refused,
    Other(String),
}

/// Why a payload is sealed for a peer, which decides whether it comes out
/// of the peer's budget ([`refusals::AnswerBudget`]). Every send names one:
/// nothing goes uncounted by default (pairing-NEW-1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cause<'a> {
    /// This device's own doing: its owner's command (a grant issued or
    /// revoked, a step of a re-verification), its own state (cards after a
    /// grant change, a key announcement, lost state sent again, at most
    /// once per [`refusals::REACT_EVERY`]). Not counted.
    Own,
    /// Part of a task this device holds for the peer (events, usage
    /// records, key requests and releases, Mode 3 tunnel messages), or a
    /// grant change from the orchestrator. The request that created the
    /// task was counted when it was dispatched, and the task's caps bound the
    /// rest. Not counted in the envelope budget; counted, never refused, in
    /// the byte budget ([`refusals::Drawn::Task`], #572).
    Task,
    /// In reaction to an envelope from the peer; `Some`: the envelope it
    /// answers, which goes in `reply_to`. Counted when it is sealed, and
    /// dropped when the peer is over its budget.
    Reaction(Option<&'a str>),
    /// The JSON-RPC answer to the request in this envelope, which was
    /// counted when it was dispatched ([`Sealer::admit_request`]), before
    /// anything was done for it. Not counted again, and not held to the
    /// hour of a refusing peer ([`refusals::stop_sealing`]): only its row
    /// and byte caps, and the peer's byte budget past its floor
    /// ([`refusals::ByteBudget`], #572; never for the answer to a
    /// `SendMessage`), can drop the answer to a request this device acted
    /// on.
    Answer(&'a str),
}

/// Why sealing a payload for `to`, sent for `cause`, failed with `e`:
/// over the peer's byte budget (`over_bytes`, the envelope's size: a
/// reaction is dropped; the JSON-RPC answer to a request this device acted
/// on cannot go as it is, and the orchestrator sends its small error
/// stand-in, #572), or a seal failure that lasts, or one for now.
fn seal_error(
    to: &DeviceId,
    cause: Cause<'_>,
    over_bytes: Option<usize>,
    lasting: bool,
    e: &impl std::fmt::Display,
) -> SendError {
    match over_bytes {
        Some(_) if matches!(cause, Cause::Reaction(_)) => SendError::Refused,
        Some(size) => SendError::Unsendable(format!(
            "its {size}-byte envelope is over {to}'s byte budget for answers for now"
        )),
        None if lasting => SendError::Unsendable(e.to_string()),
        None => SendError::Other(e.to_string()),
    }
}

impl<'a> Cause<'a> {
    /// How it is counted in the peer's byte budget (#572); `None`: not
    /// counted (this device's own doing).
    /// `send_message`: an [`Self::Answer`] answers a `SendMessage`.
    fn drawn(self, send_message: bool) -> Option<refusals::Drawn> {
        match self {
            Self::Reaction(_) => Some(refusals::Drawn::Reaction),
            Self::Answer(_) => Some(refusals::Drawn::Answer { send_message }),
            Self::Task => Some(refusals::Drawn::Task),
            Self::Own => None,
        }
    }

    /// The envelope the payload answers, for its `reply_to`.
    fn reply_to(self) -> Option<&'a str> {
        match self {
            Self::Own | Self::Task => None,
            Self::Reaction(r) => r,
            Self::Answer(r) => Some(r),
        }
    }
}

/// What a small JSON-RPC error answer echoes of the request's `id`: the
/// `id` when it is short ([`crate::outbox::MAX_ECHOED_ID_BYTES`]; it is what
/// A matches the answer by), otherwise `null`.
fn echoed_id(id: Option<&Value>) -> Value {
    id.filter(|id| {
        serde_json::to_vec(id).is_ok_and(|v| v.len() <= crate::outbox::MAX_ECHOED_ID_BYTES)
    })
    .cloned()
    .unwrap_or(Value::Null)
}

/// The most `SendMessage` requests of one peer whose answer is remembered
/// as exempt from the byte budget ([`Sealer::send_messages`]); past it the
/// peer's oldest is forgotten, and its answer is counted as any other. The
/// connector acts on one request at a time and seals its answer before the
/// next, so an entry normally lasts a moment.
const MAX_SEND_MESSAGES: usize = 64;

/// How a payload sent to a peer is counted ([`Sealer::counted_as`]).
#[derive(Debug, Clone, Copy)]
struct Counted {
    /// How it comes out of the peer's byte budget; `None`: not counted.
    bytes: Option<refusals::Drawn>,
    /// The rate its byte budget is counted at: whether the peer holds a
    /// live grant.
    granted: bool,
    /// Its outbox row is drawn, and so held with a heavy drawer (never the
    /// answer to a `SendMessage` acted on).
    row_drawn: bool,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether a request of type `kind` (JSON-RPC `method`) is acted on only
/// while the peer's byte budget is above zero (#572): every `a2a.request`
/// but a `CancelTask`. That answers with the cancelled task, partial
/// artifacts included, so not always small; but it is bounded (one per
/// task still running), held to the floor as any other answer, and ends
/// what the task would have sent.
fn bytes_gated(kind: &str, method: Option<&str>) -> bool {
    kind == "a2a.request" && method != Some("CancelTask")
}

/// The error that aborts sealing an envelope over the peer's byte budget
/// ([`Sealer::send`]); never stored or sent.
const OVER_BYTES: &str = "over the peer's byte budget";

/// Log a signed envelope from a device not admitted, dropped while an
/// invite link could have let it through the relay (invite.md § Not
/// admitted): unanswered, logged with `invite.not_admitted`.
fn log_not_admitted(invites_kept: bool, r: &envelope::Rejected) {
    if invites_kept
        && r.authenticated
        && r.code == ErrorCode::UnknownSender
        && let Some(h) = &r.header
    {
        batonly_core::elog!(
            "batonly-connector: dropped an envelope from {}, a device not admitted ({})",
            h.from,
            batonly_core::pairing::invite::NOT_ADMITTED
        );
    }
}

/// What a receive does with an envelope its commit refused because the
/// pairing it was opened under changed (#597): the peer is gone, so it is
/// dropped; the peer is still paired (another pairing of it, or a key it
/// changed), so the envelope is not acked and the relay delivers it again, to
/// be opened and committed under what is there now. A valid message of a
/// pairing that lives on is never lost.
fn refused_at_commit(peer_still_paired: bool) -> ReceiveOutcome {
    if peer_still_paired {
        ReceiveOutcome::StoreFailed
    } else {
        ReceiveOutcome::Dropped(ErrorCode::UnknownSender)
    }
}

/// The pairing time of the sender named in `env`'s header, as `paired_at`
/// reads it from the loaded pins.
fn pairing_of_sender<T>(env: &Value, paired_at: impl Fn(&DeviceId) -> Option<T>) -> Option<T> {
    let from = env.pointer("/h/from")?.as_str()?.parse::<DeviceId>().ok()?;
    paired_at(&from)
}

/// Whether the pairing a receive opened an envelope under is still the pairing
/// at the commit: the peer is paired, and it is the same pairing (a
/// replacement pin has another `paired_at`, and another pin generation even
/// if the clock gave it the same time) (#597).
fn pairing_unchanged<T: PartialEq + Copy>(at_open: Option<T>, now: Option<T>) -> bool {
    at_open.is_some() && at_open == now
}

/// Whether a payload is a JSON-RPC error answer (`a2a.response` with an
/// `error`): it lives an hour whoever it is for.
fn error_answer(kind: &str, body: &Map<String, Value>) -> bool {
    kind == "a2a.response"
        && body
            .get("rpc")
            .and_then(|r| r.get("error"))
            .is_some_and(|e| !e.is_null())
}

impl Sealer {
    fn new(
        wire: WireStore,
        dir: DataDir,
        identity: DeviceIdentity,
        peers: HashMap<DeviceId, PeerRecord>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            wire,
            dir,
            keys: IdentityHandle::new(identity),
            peers: RwLock::new(pins::Pins::new(peers)),
            clock,
            notify: Notify::new(),
            flagged: Mutex::new(std::collections::HashSet::new()),
            unmarked: Mutex::new(std::collections::HashSet::new()),
            retiring: Mutex::new(HashMap::new()),
            unread: Mutex::new(std::collections::HashSet::new()),
            unconfirmed_unsaved: Mutex::new(std::collections::HashSet::new()),
            refusals: refusals::Refusals::default(),
            answers: refusals::AnswerBudget::default(),
            busy: refusals::AnswerBudget::busy(),
            bytes: refusals::ByteBudget::default(),
            holds: refusals::DrawerHolds::default(),
            reseals: stale::ResealCap::default(),
            loss_log: stale::LossLog::default(),
            copies: stale::ResealCap::default(),
            copy_bytes: stale::CopyBytes::default(),
            send_messages: Mutex::default(),
            reactions: refusals::Reactions::default(),
            resending: Mutex::default(),
            daemon: std::sync::OnceLock::new(),
        }
    }

    fn peer(&self, id: &DeviceId) -> Option<PeerRecord> {
        self.peers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .cloned()
    }

    /// Whether the pair with `id` is unverified (admission refuses it).
    /// A device with no pin loaded counts as unverified: its pin may be
    /// one that could not be read (never "not paired"), and a stored task
    /// of a device no longer pinned must not run either.
    fn unverified(&self, id: &DeviceId) -> bool {
        self.flagged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(id)
            || self.peer(id).is_none_or(|r| !r.may_be_served())
            // B's user is unpairing it and that has not finished (a stop
            // part way, its pin unreadable since): nothing from it is
            // admitted meanwhile (`peers`).
            // (Or its peer unpaired and ending its requester failed, #786.)
            || peers::unpairing_pending(&self.wire, id)
    }

    /// Whether the pair with `id` needs pairing again: its pinned
    /// encryption key can't be used ([`PeerRecord::enc_key_invalid`]), so
    /// nothing can be sealed to it. Admission refuses its tasks
    /// (`peer_key_unusable`), and nothing is sent to it.
    fn key_invalid(&self, id: &DeviceId) -> bool {
        self.peer(id).is_some_and(|r| r.enc_key_invalid())
    }

    fn peer_ids(&self) -> Vec<DeviceId> {
        self.peers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .cloned()
            .collect()
    }

    /// Seal `kind`/`body` for `to` once under envelope ID `id` (a fresh one
    /// if `None`), and wake the relay loop. `cause` says why it is sent,
    /// which decides whether it comes out of the peer's budget; a reaction
    /// that is a key statement or a grant also goes at most once per
    /// [`refusals::REACT_EVERY`]. One over the budget, or a repeat within
    /// the interval, is dropped quietly ([`SendError::Refused`]).
    fn send(
        &self,
        to: &DeviceId,
        id: Option<&str>,
        kind: &str,
        body: Map<String, Value>,
        cause: Cause<'_>,
    ) -> Result<(), SendError> {
        let sent = match self.peer(to) {
            Some(rec) => self.send_to(&rec, id, kind, body, cause),
            None => Err(SendError::UnknownPeer),
        };
        // The answer to a `SendMessage` sealed, or given up for good: its
        // exemption ends (a failure for now keeps it, for the retry).
        if let Cause::Answer(r) = cause
            && !matches!(sent, Err(SendError::Other(_)))
        {
            self.forget_send_message(to, r);
        }
        sent
    }

    /// [`Self::send`], sealed to the pinned record `rec` (B's own
    /// `pair.remove` goes to the pin it unpaired, whatever is loaded).
    fn send_to(
        &self,
        rec: &PeerRecord,
        id: Option<&str>,
        kind: &str,
        body: Map<String, Value>,
        cause: Cause<'_>,
    ) -> Result<(), SendError> {
        self.send_to_with(rec, id, kind, body, cause, wire::SealWith::default())
    }

    /// [`Self::send_to`], with `extra`'s meta values and condition
    /// ([`wire::SealWith::unless_sent`]) in the same transaction that stores
    /// the envelope (its other fields are set here).
    fn send_to_with(
        &self,
        rec: &PeerRecord,
        id: Option<&str>,
        kind: &str,
        body: Map<String, Value>,
        cause: Cause<'_>,
        extra: wire::SealWith<'_>,
    ) -> Result<(), SendError> {
        let to = &rec.device_id;
        // Before `enc_pk`, which panics on a key that does not decode; and
        // so a key nothing can be sealed to takes no envelope ID or `seq`.
        if rec.enc_key_invalid() {
            return Err(SendError::KeyInvalid);
        }
        let enc_pk = rec.enc_pk();
        let now = self.clock.now();
        let reply_to = cause.reply_to();
        // A heartbeat (#408) is the first thing to stop: none goes to a
        // peer the relay is refusing, or whose byte budget is short (more
        // than half of it drawn lately), so the task's own events never
        // wait for one. Dropped quietly: the next comes a minute later.
        let heartbeat = crate::outbox::is_heartbeat(kind, &body);
        if heartbeat
            && (self.refusals.refusing(to.as_str()).is_some()
                || self.bytes.low(to.as_str(), now.unix_millis()))
        {
            return Err(SendError::Refused);
        }
        if self.refused_for_long(to, kind, &body, cause, now) {
            return Err(SendError::Refused);
        }
        // What the peer draws by what it sends: a peer with no live grant
        // gets a small budget, and what it draws lives an hour.
        let drawn = !matches!(cause, Cause::Own | Cause::Task);
        let granted = !drawn || self.granted(to);
        let limited = if matches!(cause, Cause::Reaction(_)) {
            self.count_reaction(to, kind, granted, now)?
        } else {
            None
        };
        // Not sealed after all: a key statement or grant counted by the
        // 10-minute limiter does not count as gone.
        let not_sent = |e: SendError| {
            if let Some((what, at)) = limited {
                self.reactions.undo(to.as_str(), what, at);
            }
            e
        };
        let eid = match id.and_then(|i| i.parse::<Uuid7>().ok()) {
            Some(e) => e,
            None => new_envelope_id(now).map_err(|e| not_sent(SendError::Other(e.to_string())))?,
        };
        let mut ttl = default_ttl(kind, false).unwrap_or(7 * 86_400);
        // What a peer with no live grant draws lives an hour, and so does
        // an error answer to any peer (A asks again). A result for a peer
        // with a live grant keeps the default: A learns a task's ID from
        // the answer to its `SendMessage` and from nothing else.
        if (drawn && !granted) || error_answer(kind, &body) {
            ttl = ttl.min(refusals::SHORT_ANSWER_TTL_S);
        }
        // A heartbeat says nothing once it is a few minutes old: it must
        // not wait at the relay for days (envelope.md § TTL).
        if heartbeat {
            ttl = ttl.min(crate::outbox::HEARTBEAT_TTL_S);
        }
        let reason = body
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let reply_to = reply_to.and_then(|r| r.parse::<Uuid7>().ok());
        let mut lasting = false;
        let counted = self.counted_as(to, cause, granted);
        let mut over_bytes: Option<usize> = None;
        let with = wire::SealWith {
            drawn: counted.row_drawn,
            // Sealed again after a stale-key refusal without the budgets,
            // once (#446, `stale`).
            exempt: counted.bytes == Some(refusals::Drawn::Answer { send_message: true }),
            resolves: None,
            orig_seq: None,
            ..extra
        };
        let sealed = self
            .wire
            .seal_once_with(eid.as_str(), to, kind, now, &with, |seq| {
                let mut p = Payload::new(seq, kind, body);
                p.reply_to = reply_to;
                let env = envelope::seal_payload(
                    &SealParams {
                        sender: &self.keys.device(),
                        to,
                        recipient_enc_pk: &enc_pk,
                        id: eid.clone(),
                        ts: u64::try_from(now.unix_millis()).unwrap_or(0),
                        ttl,
                    },
                    &p,
                )
                .map(|e| e.to_value())
                .map_err(|e| {
                    lasting = seal_failure_lasts(&e);
                    e.to_string()
                })?;
                if let Some(drawn) = counted.bytes {
                    let size = serde_json::to_vec(&env).map_or(usize::MAX, |v| v.len());
                    if self.take_bytes(to, kind, counted.granted, size, drawn, now) {
                        over_bytes = Some(size);
                        return Err(OVER_BYTES.to_owned());
                    }
                }
                // Kept while the envelope waits, so it can be sealed again.
                let kept = serde_json::to_value(&p).map_err(|e| e.to_string())?;
                Ok((env, Some(kept)))
            });
        sealed.map_err(|e| not_sent(seal_error(to, cause, over_bytes, lasting, &e)))?;
        if matches!(kind, "grant.issue" | "grant.revoke") {
            self.update_noted_reason(to.as_str(), kind, reason.as_deref());
        }
        self.notify.notify_one();
        Ok(())
    }

    /// Whether a `kind` payload (`body`) for `to`, sent for `cause`, is
    /// dropped because the relay has refused `to`'s envelopes for long or
    /// with too much waiting ([`refusals::stop_sealing`]); logged, and lost
    /// state noted.
    fn refused_for_long(
        &self,
        to: &DeviceId,
        kind: &str,
        body: &Map<String, Value>,
        cause: Cause<'_>,
        now: Timestamp,
    ) -> bool {
        let reply_to = cause.reply_to();
        // A recipient the relay has refused for long, or with too much
        // waiting, gets nothing new: what waits for it already is enough to
        // learn when it takes envelopes again. The JSON-RPC answer to a
        // request this device acted on, and anything that answers a request
        // received after the latest refusal, are exempt from the hour only
        // (pairing-NEW-1).
        if let Some(r) = self.refusals.refusing(to.as_str()) {
            let pending = self.pending_for(to);
            let hour_exempt = matches!(cause, Cause::Answer(_))
                || refusals::received_since(
                    r,
                    reply_to.and_then(|i| self.wire.received_ms(i).ok().flatten()),
                );
            if refusals::stop_sealing(r, now, pending, hour_exempt) {
                let since = r.by_recipient_since.unwrap_or(r.last);
                let waits = pending.map_or_else(
                    || "what waits for it could not be read".to_owned(),
                    |(n, bytes)| format!("{n} ({bytes} bytes) waiting"),
                );
                batonly_core::elog!(
                    "batonly-connector: dropped a {kind} for {to}: the relay has refused its envelopes since {since}, {waits}; {}",
                    refusals::loss_note(kind)
                );
                self.note_lost_state(
                    to.as_str(),
                    kind,
                    body.get("reason").and_then(Value::as_str),
                );
                return true;
            }
        }
        false
    }

    /// Count a reaction of type `kind` to `to` (`granted`: it holds a live
    /// grant) against its budget, at `now`: [`SendError::Refused`] when it
    /// is over. The key statement and the grant also go at most once per
    /// [`refusals::REACT_EVERY`]; one dropped for the budget does not
    /// count as gone. Returns what the limiter counted, and when, for
    /// [`refusals::Reactions::undo`] if it is not sealed after all.
    fn count_reaction(
        &self,
        to: &DeviceId,
        kind: &str,
        granted: bool,
        now: Timestamp,
    ) -> Result<Option<(&'static str, std::time::Instant)>, SendError> {
        let once = match kind {
            "identity.update" => Some("identity.update"),
            "grant.issue" | "grant.revoke" => Some("grant"),
            _ => None,
        };
        let at = std::time::Instant::now();
        if let Some(what) = once
            && !self
                .reactions
                .once_per(to.as_str(), what, refusals::REACT_EVERY, at)
        {
            return Err(SendError::Refused);
        }
        let over = match self.answers.take(to.as_str(), granted, now.unix_millis()) {
            refusals::Budget::Send => false,
            refusals::Budget::DropAndLog { dropped } => {
                batonly_core::elog!(
                    "batonly-connector: dropped a {kind} for {to}: over its budget for answers ({dropped} dropped so far)"
                );
                true
            }
            refusals::Budget::Drop => true,
        };
        if over {
            if let Some(what) = once {
                self.reactions.undo(to.as_str(), what, at);
            }
            return Err(SendError::Refused);
        }
        Ok(once.map(|what| (what, at)))
    }

    /// How a payload sent for `cause` is counted in the peer's byte budget
    /// (#572): what the peer draws, and what a task held for it sends, by
    /// the sealed envelope's size, as the relay counts it; and whether it
    /// is the answer to a `SendMessage` acted on, which always goes (A
    /// learns a task's ID from it alone).
    /// The answer to a `SendMessage` is not a drawn row: held with a heavy
    /// drawer, it could reach A after the task's own events, which A
    /// ignores until it knows the task's ID (R12N-01). `granted`: what
    /// [`Self::send_to`] found for a drawn payload; a task's envelope is
    /// counted at the peer's real rate.
    fn counted_as(&self, to: &DeviceId, cause: Cause<'_>, granted: bool) -> Counted {
        let send_message = match cause {
            Cause::Answer(r) => lock(&self.send_messages)
                .get(to.as_str())
                .is_some_and(|q| q.iter().any(|e| e == r)),
            _ => false,
        };
        Counted {
            bytes: cause.drawn(send_message),
            granted: if cause == Cause::Task {
                self.granted(to)
            } else {
                granted
            },
            row_drawn: matches!(cause, Cause::Reaction(_) | Cause::Answer(_)) && !send_message,
        }
    }

    /// Remember that the request in envelope `r` from `peer` is a
    /// `SendMessage` acted on ([`Self::send_messages`]).
    fn note_send_message(&self, peer: &DeviceId, r: &str) {
        let mut m = lock(&self.send_messages);
        let q = m.entry(peer.as_str().to_owned()).or_default();
        if q.len() >= MAX_SEND_MESSAGES {
            q.pop_front();
        }
        q.push_back(r.to_owned());
    }

    /// Forget the `SendMessage` in envelope `r` from `peer`.
    fn forget_send_message(&self, peer: &DeviceId, r: &str) {
        let mut m = lock(&self.send_messages);
        if let Some(q) = m.get_mut(peer.as_str()) {
            q.retain(|e| e != r);
            if q.is_empty() {
                m.remove(peer.as_str());
            }
        }
    }

    /// Take `size` bytes from `to`'s byte budget for a `kind` it draws
    /// (`granted`: it holds a live grant), at `now`. Returns whether it is
    /// over (logged at most once a minute per peer). Called while sealing,
    /// under the store's lock: bytes taken for an envelope a later step
    /// fails to store stay taken (it errs on the side of sending less).
    fn take_bytes(
        &self,
        to: &DeviceId,
        kind: &str,
        granted: bool,
        size: usize,
        drawn: refusals::Drawn,
        now: Timestamp,
    ) -> bool {
        match self
            .bytes
            .take(to.as_str(), granted, size, drawn, now.unix_millis())
        {
            refusals::Budget::Send => false,
            refusals::Budget::DropAndLog { dropped } => {
                batonly_core::elog!(
                    "batonly-connector: a {kind} ({size} bytes) for {to} is over its byte budget for answers ({dropped} so far)"
                );
                true
            }
            refusals::Budget::Drop => true,
        }
    }

    /// The heavy drawers: peers still paired that drew more than half of a
    /// granted burst lately (more than 60 envelopes, or more than 2 MiB
    /// counting what their tasks send), net of what a peer with a live
    /// grant gets back over the time since, whether they hold a grant now
    /// or not ([`refusals::AnswerBudget::low`]). After a device-wide
    /// `relay.rate_limited` what they drew waits past the pause (#572).
    fn heavy_drawers(&self) -> Vec<String> {
        let now = self.clock.now().unix_millis();
        let mut peers = self.answers.peers();
        peers.extend(self.bytes.peers());
        peers.sort();
        peers.dedup();
        peers
            .into_iter()
            // Only a peer still paired: nothing it drew waits otherwise.
            .filter(|p| {
                p.parse::<DeviceId>()
                    .is_ok_and(|id| self.peer(&id).is_some())
            })
            .filter(|p| self.answers.low(p, now) || self.bytes.low(p, now))
            .collect()
    }

    /// Forget `peer`'s budgets and hold (it is no longer paired): a later
    /// pair of the same device starts afresh.
    fn forget_budgets(&self, peer: &DeviceId) {
        let p = peer.as_str();
        self.answers.forget(p);
        self.busy.forget(p);
        self.bytes.forget(p);
        self.holds.forget(p);
        lock(&self.send_messages).remove(p);
        self.reseals.forget(p);
        self.copies.forget(p);
        self.copy_bytes.forget(p);
        self.loss_log.forget(p);
    }

    /// How much waits for `peer` (envelopes, bytes), or `None` when it
    /// can't be read: the caps then count as reached
    /// ([`refusals::stop_sealing`]). Logged at most once per
    /// [`refusals::REACT_EVERY`] per peer.
    fn pending_for(&self, peer: &DeviceId) -> Option<(usize, u64)> {
        match self.wire.pending_for(peer) {
            Ok(p) => Some(p),
            Err(e) => {
                if self.reactions.once_per(
                    peer.as_str(),
                    "pending unread",
                    refusals::REACT_EVERY,
                    std::time::Instant::now(),
                ) {
                    batonly_core::elog!(
                        "batonly-connector: could not read how much waits for {peer} ({e}); nothing more is sealed for it while the relay refuses its envelopes"
                    );
                }
                None
            }
        }
    }

    /// Whether to act on the request in envelope `envelope_id` from
    /// `peer` (an `a2a.request`, or a `credential.provide`), when it is
    /// dispatched: only when what it draws can go. It takes its token from
    /// the peer's budget here, before anything is done for it; the answer
    /// itself ([`Cause::Answer`]) is then not counted again. An
    /// `a2a.request` of a peer the relay refuses, with nothing new sealed
    /// for it ([`refusals::stop_sealing`]), is not acted on either, and
    /// takes no token (pairing-NEW-1).
    fn admit_request(
        &self,
        peer: &DeviceId,
        envelope_id: &str,
        kind: &str,
        method: Option<&str>,
    ) -> Admission {
        let now = self.clock.now();
        if kind == "a2a.request"
            && let Some(r) = self.refusals.refusing(peer.as_str())
        {
            let received = self.wire.received_ms(envelope_id).ok().flatten();
            let hour_exempt = refusals::received_since(r, received);
            if refusals::stop_sealing(r, now, self.pending_for(peer), hour_exempt) {
                if self.reactions.once_per(
                    peer.as_str(),
                    "request not served",
                    refusals::NOT_SERVED_LOG_EVERY,
                    std::time::Instant::now(),
                ) {
                    batonly_core::elog!(
                        "batonly-connector: did not act on a {kind} from {peer}: the relay refuses this device's envelopes for it, so no answer could go"
                    );
                }
                return Admission::NotServed;
            }
        }
        let granted = self.granted(peer);
        // Its answer is counted in bytes when it is sealed; a peer whose
        // byte budget is used up gets no request acted on meanwhile that
        // can draw a large answer (#572). A `CancelTask` (a small answer,
        // and less sent after it) and a `credential.provide` (its task
        // waits for the key) are not held to it.
        if bytes_gated(kind, method) {
            match self.bytes.room(peer.as_str(), granted, now.unix_millis()) {
                refusals::Budget::Send => {}
                refusals::Budget::DropAndLog { dropped } => {
                    batonly_core::elog!(
                        "batonly-connector: did not act on a {kind} from {peer}: over its byte budget for answers ({dropped} so far)"
                    );
                    return Admission::OverBudget;
                }
                refusals::Budget::Drop => return Admission::OverBudget,
            }
        }
        match self.answers.take(peer.as_str(), granted, now.unix_millis()) {
            refusals::Budget::Send => {
                if method == Some("SendMessage") {
                    self.note_send_message(peer, envelope_id);
                }
                Admission::Act
            }
            refusals::Budget::DropAndLog { dropped } => {
                batonly_core::elog!(
                    "batonly-connector: did not act on a {kind} from {peer}: over its budget for answers ({dropped} so far)"
                );
                Admission::OverBudget
            }
            refusals::Budget::Drop => Admission::OverBudget,
        }
    }

    /// The `a2a.request` in envelope `envelope_id` from `peer`, with
    /// `body`, was over the peer's budget and not acted on
    /// ([`Admission::OverBudget`]). A `SendMessage` or `CancelTask` gets a
    /// small JSON-RPC error (`-32603`, which A shows as "B's connector could
    /// not take it" and lets its user send again) from the second, smaller
    /// budget ([`refusals::AnswerBudget::busy`]); it lives an hour, as
    /// every error answer does. Past that budget, and for any other method
    /// (a `GetTask` A sends again by itself), nothing is answered. Returns
    /// whether an answer was sealed.
    fn answer_busy(&self, peer: &DeviceId, envelope_id: &str, body: &Map<String, Value>) -> bool {
        let rpc = body.get("rpc");
        let method = rpc.and_then(|r| r.get("method")).and_then(Value::as_str);
        if !matches!(method, Some("SendMessage" | "CancelTask")) {
            return false;
        }
        let now = self.clock.now().unix_millis();
        match self.busy.take(peer.as_str(), self.granted(peer), now) {
            refusals::Budget::Send => {}
            refusals::Budget::DropAndLog { dropped } => {
                batonly_core::elog!(
                    "batonly-connector: no answer to a request from {peer} over its budget: over its budget for those answers too ({dropped} so far)"
                );
                return false;
            }
            refusals::Budget::Drop => return false,
        }
        let id = echoed_id(rpc.and_then(|r| r.get("id")));
        let resp = JsonRpcResponse::err(
            id,
            codes::INTERNAL_ERROR,
            "too many requests from this device; send it again later",
            None,
        );
        let mut b = Map::new();
        b.insert("rpc".into(), json!(resp));
        self.send(peer, None, "a2a.response", b, Cause::Answer(envelope_id))
            .is_ok()
    }

    /// Whether `peer` holds a live grant: active and not expired (every
    /// peer does when the daemon is not known, in unit tests).
    fn granted(&self, peer: &DeviceId) -> bool {
        let now = self.clock.now();
        self.daemon
            .get()
            .and_then(std::sync::Weak::upgrade)
            .is_none_or(|d| {
                d.grant_for(peer)
                    .ok()
                    .flatten()
                    .is_some_and(|g| g.status == GrantStatus::Active && !g.is_expired_at(now))
            })
    }

    /// A payload of type `kind` for `peer` was dropped: if it carried state
    /// ([`refusals::carries_state`]), it is noted (with a revocation's
    /// `reason`, when it has one), and the current state of what was lost
    /// goes to the peer again once it takes an envelope, or from the tick
    /// once nothing is held back for it ([`Shared::resend_state`]).
    fn note_lost_state(&self, peer: &str, kind: &str, reason: Option<&str>) {
        if !refusals::carries_state(kind) {
            return;
        }
        let mut resending = self
            .resending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A resend in progress for the peer keeps it too, for the note it
        // leaves ([`Resend::finish`]).
        if let Some((_, again)) = resending.peers.get_mut(peer) {
            if !again.lost(kind) {
                again.kinds.push(kind.to_owned());
            }
            again.note_reason(kind, reason);
        }
        let key = format!("{RESEND}{peer}");
        let mut lost = self
            .wire
            .meta(&key)
            .ok()
            .flatten()
            .map(|v| LostState::parse(&v))
            .unwrap_or_default();
        if !lost.lost(kind) {
            lost.kinds.push(kind.to_owned());
        }
        lost.note_reason(kind, reason);
        if let Err(e) = self.wire.set_meta(&key, &lost.to_json()) {
            batonly_core::elog!(
                "batonly-connector: could not note that {peer} needs its {kind} again: {e}"
            );
        }
    }

    /// A grant change of type `kind` (`grant.issue`, `grant.revoke` with
    /// `reason`) was sealed for `peer`: a lost revocation's reason noted
    /// for it ([`Self::note_lost_state`]) follows, so the reason sent again
    /// is never that of a revocation the grant has moved on from.
    fn update_noted_reason(&self, peer: &str, kind: &str, reason: Option<&str>) {
        let mut resending = self
            .resending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, again)) = resending
            .peers
            .get_mut(peer)
            .filter(|(_, a)| !a.kinds.is_empty())
        {
            again.note_reason(kind, reason);
        }
        let key = format!("{RESEND}{peer}");
        let Ok(Some(v)) = self.wire.meta(&key) else {
            return;
        };
        let mut lost = LostState::parse(&v);
        let before = lost.reason.clone();
        lost.note_reason(kind, reason);
        if lost.reason != before
            && let Err(e) = self.wire.set_meta(&key, &lost.to_json())
        {
            batonly_core::elog!("batonly-connector: {peer}: {e}");
        }
    }

    /// Lost state for `peer` starts going again ([`Shared::resend_state`]):
    /// its note stays until [`Resend::finish`], and what is noted for it
    /// meanwhile is kept for the note that follows. `None` when one is
    /// already in progress for it.
    fn begin_resend<'a>(&'a self, peer: &'a str) -> Option<Resend<'a>> {
        let mut resending = self
            .resending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if resending.peers.contains_key(peer) {
            return None;
        }
        resending.next += 1;
        let id = resending.next;
        resending
            .peers
            .insert(peer.to_owned(), (id, LostState::default()));
        Some(Resend {
            sealer: self,
            peer,
            id,
            done: false,
        })
    }

    /// `peer` is forgotten: its note goes, and a resend in progress for it
    /// ends without writing one back ([`Resend::finish`]).
    fn forget_lost_state(&self, peer: &str) -> Result<(), WireError> {
        let mut resending = self
            .resending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        resending.peers.remove(peer);
        self.wire.delete_meta(&format!("{RESEND}{peer}"))
    }

    /// Seal outbox row `row`'s payload again for the relay: the same
    /// payload, envelope ID and `seq`, and the same lifetime end `ends_ms`
    /// (the first envelope's `ts + ttl`): `ttl` is the seconds left, rounded
    /// up, and `ts` is `ends_ms - ttl`, less than a second before now, so
    /// sealing again never moves the end. It stays a retry of the same envelope:
    /// the relay answers `duplicate: true` if it stored the first copy (its
    /// answer lost with a connection), and the recipient's seen set, which
    /// keeps the ID until that end, drops any repeat. Sealed to the peer's
    /// current pinned key. The row keeps its place in the queue. Returns the
    /// new envelope, or why the row can't be sealed again: for good (it is
    /// then dropped) or for now (kept, tried later).
    fn reseal(&self, row: &wire::OutboxRow, ends_ms: i64) -> Result<Value, ResealError> {
        let to: DeviceId = row
            .peer
            .parse()
            .map_err(|_| ResealError::lasting("its recipient is not a device ID"))?;
        // B's own `pair.remove` goes only to the pin it unpaired, kept
        // with its record (`peers`), whatever is pinned now.
        let unpaired = if row.kind == "pair.remove" {
            Some(
                peers::unpairing_record(&self.wire, &to, &row.envelope_id)
                    .map_err(|e| ResealError::transient(e.to_string()))?
                    .ok_or_else(|| ResealError::lasting("its unpairing is not recorded"))?,
            )
        } else {
            None
        };
        let rec = match unpaired.or_else(|| self.peer(&to)) {
            Some(r) => r,
            // Not in memory: only a pin that is gone means "not paired"; one
            // that can't be read is not a reason to drop anything.
            None => match self.dir.load_peer(&to) {
                Ok(Some(p)) => p.record,
                Ok(None) => return Err(ResealError::lasting("not paired")),
                Err(e) => {
                    return Err(ResealError::transient(format!(
                        "its pin can't be read ({e})"
                    )));
                }
            },
        };
        if rec.enc_key_invalid() {
            return Err(ResealError::lasting(KEY_INVALID_TEXT));
        }
        let kept = self
            .wire
            .outbox_payload(&row.envelope_id)
            .map_err(|e| ResealError::transient(e.to_string()))?
            .ok_or_else(|| {
                ResealError::lasting("its payload was not kept (sealed by an earlier version)")
            })?;
        let payload: Payload = serde_json::from_value(kept)
            .map_err(|e| ResealError::lasting(format!("its kept payload does not parse ({e})")))?;
        let (ts, ttl) = same_end(ends_ms, self.clock.now().unix_millis())
            .ok_or_else(|| ResealError::lasting("its lifetime has ended"))?;
        // The ID the envelope was first sealed with.
        let eid: Uuid7 = row
            .envelope
            .pointer("/h/id")
            .and_then(Value::as_str)
            .and_then(|i| i.parse().ok())
            .ok_or_else(|| ResealError::lasting("its envelope ID does not parse"))?;
        let env = envelope::seal_payload(
            &SealParams {
                sender: &self.keys.device(),
                to: &to,
                recipient_enc_pk: &rec.enc_pk(),
                id: eid,
                ts: u64::try_from(ts).unwrap_or(0),
                ttl,
            },
            &payload,
        )
        .map_err(|e| ResealError {
            lasting: seal_failure_lasts(&e),
            why: e.to_string(),
        })?
        .to_value();
        match self.wire.reseal(&row.envelope_id, &env) {
            Ok(true) => Ok(env),
            Ok(false) => Err(ResealError::lasting("it is no longer waiting")),
            Err(e) => Err(ResealError::transient(e.to_string())),
        }
    }
}

/// The `ts` (ms) and `ttl` (s) of an envelope sealed at `now` (ms) that
/// ends at `ends_ms`, the end of an earlier envelope of the same payload:
/// `ttl` is the seconds left, rounded up, and `ts` that end minus `ttl`,
/// back-dated by under a second, so `ts + ttl` is exactly the first end.
/// `None` when under 60 s are left (the least `ttl` the envelope format
/// allows): its lifetime has ended.
fn same_end(ends_ms: i64, now: i64) -> Option<(i64, u64)> {
    let left_ms = ends_ms.saturating_sub(now);
    let ttl = u64::try_from(left_ms.saturating_add(999) / 1000).unwrap_or(0);
    if left_ms < 60_000 || ttl < envelope::TTL_MIN {
        return None;
    }
    Some(if ttl > envelope::TTL_MAX {
        // Only after the clock moved far back: end earlier rather than
        // date the envelope ahead.
        (now, envelope::TTL_MAX)
    } else {
        (ends_ms - i64::try_from(ttl * 1000).unwrap_or(i64::MAX), ttl)
    })
}

/// The resends in progress ([`Sealer::resending`]).
#[derive(Debug, Default)]
struct Resending {
    /// The last resend's number, so one that was forgotten mid-way can't
    /// end a later one for the same peer.
    next: u64,
    /// Per peer: the resend in progress, and what was noted since it began.
    peers: HashMap<String, (u64, LostState)>,
}

impl Resending {
    /// Resend `id` for `peer` ends: what was noted while it ran, or `None`
    /// when it is no longer the one in progress (the peer was forgotten).
    fn end(&mut self, peer: &str, id: u64) -> Option<LostState> {
        if self.peers.get(peer).is_some_and(|(i, _)| *i == id) {
            self.peers.remove(peer).map(|(_, lost)| lost)
        } else {
            None
        }
    }
}

/// Lost state going again to a peer ([`Sealer::begin_resend`]).
struct Resend<'a> {
    sealer: &'a Sealer,
    peer: &'a str,
    id: u64,
    done: bool,
}

impl Resend<'_> {
    /// Everything was tried: in one store step, the peer's note becomes
    /// what was noted for it since the resend began (lost again, or not
    /// sealed for now), or goes when nothing was. Until then the note
    /// stays whole, so a stop part way through loses nothing. A peer
    /// forgotten meanwhile ([`Sealer::forget_lost_state`]) gets no note.
    fn finish(mut self) {
        self.done = true;
        let mut resending = self
            .sealer
            .resending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(left) = resending.end(self.peer, self.id) else {
            return;
        };
        let key = format!("{RESEND}{}", self.peer);
        let done = if left.kinds.is_empty() {
            self.sealer.wire.delete_meta(&key)
        } else {
            self.sealer.wire.set_meta(&key, &left.to_json())
        };
        if let Err(e) = done {
            batonly_core::elog!("batonly-connector: {}: {e}", self.peer);
        }
    }
}

impl Drop for Resend<'_> {
    /// Not finished (a panic part way): the note stays as it is, with
    /// anything noted meanwhile merged in, and goes again later.
    fn drop(&mut self) {
        if !self.done {
            self.sealer
                .resending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .end(self.peer, self.id);
        }
    }
}

/// Meta key prefix: state-carrying payloads to this peer were dropped
/// ([`Sealer::note_lost_state`]); the value is a [`LostState`].
const RESEND: &str = "resend/";

/// Which state-carrying payload types to a peer were dropped, and a lost
/// revocation's reason.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct LostState {
    kinds: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

impl LostState {
    /// A stored value; one that does not parse counts as every type lost.
    fn parse(v: &str) -> Self {
        serde_json::from_str(v).unwrap_or_else(|_| Self {
            kinds: ["grant.issue", "card.update", "identity.update"]
                .map(str::to_owned)
                .to_vec(),
            reason: None,
        })
    }

    fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    fn lost(&self, kind: &str) -> bool {
        self.kinds.iter().any(|k| k == kind)
    }

    /// A grant change of type `kind` went or was lost: a grant issued
    /// again clears the reason of a revocation before it, and a revocation
    /// with a reason replaces it. A revocation with none (one sent in
    /// reaction, or sent again from this note) keeps the one noted.
    fn note_reason(&mut self, kind: &str, reason: Option<&str>) {
        match kind {
            "grant.issue" => self.reason = None,
            "grant.revoke" => {
                if let Some(r) = reason.filter(|r| !r.is_empty()) {
                    self.reason = Some(r.to_owned());
                }
            }
            _ => {}
        }
    }
}

/// What [`Sealer::admit_request`] decided about a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Admission {
    /// Act on it.
    Act,
    /// Over the peer's budget: not acted on ([`Sealer::answer_busy`]).
    OverBudget,
    /// The relay refuses this device's envelopes for the peer, and its
    /// answer could not be sealed: not acted on, not answered.
    NotServed,
}

/// Why nothing is sent to a peer whose pinned encryption key can't be used.
const KEY_INVALID_TEXT: &str = "its encryption key can't be used; it needs pairing again";

/// Why a payload was not sealed, for a log line.
fn send_error_text(e: &SendError) -> String {
    match e {
        SendError::UnknownPeer => "it is not paired".to_owned(),
        SendError::KeyInvalid => KEY_INVALID_TEXT.to_owned(),
        SendError::Refused => {
            "the relay has refused its envelopes for long, so nothing new is sealed for it"
                .to_owned()
        }
        SendError::Unsendable(s) | SendError::Other(s) => s.clone(),
    }
}

/// What B is told about a paired device whose pinned encryption key can't
/// be used (`peer_key_unusable`): its name escaped, as for any text a peer
/// chose.
fn key_invalid_text(name: Option<&str>, id: &DeviceId) -> String {
    let who = name.map_or_else(
        || id.to_string(),
        |n| format!("{} ({id})", batonly_core::log::untrusted(n)),
    );
    format!(
        "{who} needs pairing again: its encryption key can't be used, so nothing can be sent to it and no task from it is accepted. \
         Ask its user to unpair this computer and pair again (or wait for it to send a newer key, which clears this); \
         `batonly grant revoke {id}` frees its agents now"
    )
}

/// Whether sealing would fail the same way on every retry: the payload is
/// over the envelope limit, the TTL is out of range (fixed by the payload
/// type), or the recipient's pinned key cannot be sealed to. A randomness
/// failure or a clock out of range may pass.
fn seal_failure_lasts(e: &envelope::SealError) -> bool {
    use batonly_core::crypto::CryptoError;
    use envelope::SealError;
    match e {
        SealError::TooLarge(_)
        | SealError::Ttl(_)
        | SealError::Crypto(
            CryptoError::WeakKey
            | CryptoError::Malformed(_)
            | CryptoError::BadSignature
            | CryptoError::InvalidStatement(_)
            | CryptoError::Canonical(_),
        ) => true,
        // Randomness, the clock, a key store: may pass. Anything newer is
        // retried too.
        _ => false,
    }
}

/// The wire-meta prefix of the sentence record (C18, card.md rule 4):
/// `cardsentence/<grant>/<agent>/<skill>` holds a
/// [`crate::cards::SentenceRecord`] as JSON.
pub(super) const CARD_SENTENCE: &str = "cardsentence/";

/// Each card's sentence in an Agent Card of `agent`: `(<agent>/<skill>, the
/// card_revision, the sentence's fingerprint)`. None for an agent not
/// offered as cards.
fn card_sentences(agent: &str, card: &Value) -> Vec<(String, u64, String)> {
    let Some(params) = card
        .pointer("/capabilities/extensions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|e| e.get("uri").and_then(Value::as_str) == Some(card::COMPUTE_EXTENSION))
        .and_then(|e| e.get("params"))
    else {
        return Vec::new();
    };
    let rev = params["card_revision"].as_u64().unwrap_or(0);
    params
        .get("skills")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(skill, e)| {
            let s: crate::cards::Sentence =
                serde_json::from_value(e.pointer("/card/sentence")?.clone()).ok()?;
            Some((format!("{agent}/{skill}"), rev, s.fingerprint()))
        })
        .collect()
}

/// What admission takes from the daemon for cards (C18): the sentence
/// record, and the friend's current Agent Cards before a rule 4 refusal.
struct DaemonCards(std::sync::Weak<Shared>);

impl crate::orchestrator::CardsHook for DaemonCards {
    fn sentence_record(
        &self,
        grant: &Uuid7,
        agent: &str,
        skill: &str,
    ) -> Result<Option<crate::cards::SentenceRecord>, String> {
        let Some(shared) = self.0.upgrade() else {
            return Err("the connector is stopping".into());
        };
        let v = shared
            .sealer
            .wire
            .meta(&format!("{CARD_SENTENCE}{grant}/{agent}/{skill}"))
            .map_err(|e| e.to_string())?;
        // A record that does not parse (a newer layout, damage) is no
        // record: the pass is refused as stale and the cards sent, which
        // writes it again. Only a read that fails is an error.
        Ok(v.and_then(|v| serde_json::from_str(&v).ok()))
    }

    fn send_cards(&self, peer: &DeviceId, envelope: Option<&str>) {
        let Some(shared) = self.0.upgrade() else {
            return;
        };
        if let Err(e) = shared.send_cards_for_request(peer, envelope) {
            batonly_core::elog!("batonly-connector: sending {peer} its current cards: {e}");
        }
    }
}

/// The orchestrator's [`Outbox`]: seals each payload once, under the
/// message's stable ID, for the relay loop to push.
pub struct RelayOutbox {
    sealer: Arc<Sealer>,
}

impl std::fmt::Debug for RelayOutbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayOutbox").finish_non_exhaustive()
    }
}

#[async_trait]
impl Outbox for RelayOutbox {
    async fn send(&self, msg: &OutboxMessage) -> Result<(), OutboxError> {
        // `UsageRecordDue` has no wire form: the orchestrator turns it into
        // a signed `usage.record` before handing it over; without a Mode 2
        // proxy (no record to sign) it is dropped here.
        let Some((kind, body)) = msg.payload.to_payload() else {
            return Ok(());
        };
        let Value::Object(body) = body else {
            return Err(OutboxError::Unsendable(
                "payload body is not an object".into(),
            ));
        };
        // What answers an envelope of the peer's is counted: the JSON-RPC
        // answer when its request arrived ([`Sealer::admit_request`]),
        // anything else here. The rest belongs to a task this device holds
        // for the peer, or is a grant change of the owner's.
        let cause = match (&msg.payload, msg.reply_to.as_deref()) {
            (crate::outbox::Outbound::Response { .. }, Some(r)) => Cause::Answer(r),
            (crate::outbox::Outbound::Response { .. }, None) => Cause::Reaction(None),
            (_, Some(r)) => Cause::Reaction(Some(r)),
            (_, None) => Cause::Task,
        };
        match self
            .sealer
            .send(&msg.recipient, Some(&msg.id), kind, body, cause)
        {
            // Refused: dropped, logged and, if it carries state, noted by
            // the sealer; the queue goes on (pairing-NEW-1).
            Ok(()) | Err(SendError::Refused) => Ok(()),
            // A device that is no longer paired gets nothing; holding the
            // message would stop every later one in the queue.
            Err(SendError::UnknownPeer) => {
                batonly_core::elog!(
                    "batonly-connector: dropped a {kind} for {}: not paired",
                    msg.recipient
                );
                Ok(())
            }
            // Nothing can ever be sealed to it: dropped at once, with no
            // stand-in, and never held (audit CN-01).
            Err(SendError::KeyInvalid) => {
                Err(OutboxError::RecipientUnusable(KEY_INVALID_TEXT.to_owned()))
            }
            Err(SendError::Unsendable(e)) => Err(OutboxError::Unsendable(e)),
            Err(SendError::Other(e)) => Err(OutboxError::Unavailable(e)),
        }
    }
}

// ---------- the daemon ----------

#[allow(clippy::struct_excessive_bools)] // independent switches
struct Shared {
    /// Runs between a receive's open and its commit, in tests that change the
    /// pairing there.
    #[cfg(any(test, feature = "test-util"))]
    receive_gate: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// The data directory (for B's config, read when a grant is issued).
    data_dir: PathBuf,
    /// [`DaemonOptions::other_config_file`].
    other_config_file: bool,
    sealer: Arc<Sealer>,
    orch: Orchestrator,
    /// The same handle as the sealer's: grants, revocations and cards are
    /// signed with the key it holds when they are signed.
    keys: IdentityHandle,
    receiver: Mutex<ReceiverState>,
    inbox: Notify,
    agents: Vec<AgentSpec>,
    offered_modes: Vec<Mode>,
    /// Per agent, the sandbox of its card's Mode 3 entry; only the agents
    /// Mode 3 is served for ([`DaemonOptions::mode3_sandboxes`]).
    mode3_sandboxes: BTreeMap<String, batonly_core::mode3::CardSandbox>,
    runtime_kind: String,
    /// [`DaemonOptions::skill_runs_in`].
    skill_runs_in: Option<BTreeMap<String, BTreeMap<String, Vec<String>>>>,
    /// [`DaemonOptions::owner_skills`].
    owner_skills: Option<OwnerSkillsSetup>,
    owner_skills_watch: Mutex<owner_skills_ops::Watch>,
    /// The live box task service (default policy, durable history, stop
    /// control), when a runner was registered in [`DaemonOptions`].
    box_tasks: Option<Arc<box_tasks::BoxTasks>>,
    /// Set by the skills watch at a quiet moment: the connector starts
    /// again in this process to load the skills ([`Ended::Reload`]).
    reload_exit: watch::Sender<bool>,
    /// Holds new cards once that restart is decided.
    reload_gate: owner_skills_ops::ReloadGate,
    capabilities: AdapterCapabilities,
    relay_url: Option<String>,
    client_opts: client::Options,
    tick: Duration,
    /// [`DaemonOptions::starter_card_every`].
    starter_card_every: Duration,
    relay_timing: RelayTiming,
    act_on_inbox: bool,
    test_commands: bool,
    /// Command rows an executor holds; outlives the executor, so a command
    /// loop that restarts never runs a row its predecessor still runs
    /// ([`commands::Claims`]).
    command_claims: Arc<commands::Claims>,
    /// Wakes the command loop at once: the control socket queued a row
    /// (ui-contract.md § 5.3), rather than waiting for the next poll.
    command_wake: Arc<Notify>,
    /// Notified when a command starts or its result is written, for the
    /// control socket's waiting requests (instead of polling the row).
    command_done: Arc<Notify>,
    /// Per peer, a number that grows at every revoke (and, in 5b, unpair and
    /// accepted rotation), bumped inside the admission-lock section of the
    /// commit. Memory only: it is the second check, the durable ones come
    /// first (finished `superseded` rows, `put_grant`, the pin).
    peer_epoch: Mutex<HashMap<DeviceId, u64>>,
    /// The epoch of the peer a slow command names, at the time the command
    /// was queued, by command number (memory only; 5a compares it).
    command_baselines: Mutex<HashMap<i64, (DeviceId, u64)>>,
    /// The highest command number there was when this process started: a
    /// command numbered up to it was queued before this run (a replay).
    replay_upto_n: i64,
    /// Revoke commands whose "done" record is in the wire store
    /// ([`REVOKE_DONE`]); the record goes when their ticket ends.
    revoke_done: Mutex<BTreeSet<i64>>,
    /// What the running command executor counts, for [`Shared::health_now`].
    command_counters: Mutex<Option<Arc<dyn Fn() -> commands::Counters + Send + Sync>>>,
    erase_pause: Option<Arc<erase::ErasePause>>,
    fail_purges: Option<Arc<std::sync::atomic::AtomicU32>>,
    /// Set from before the relay purge until the erase has forgotten the
    /// pairs: the relay loop dials no new connection meanwhile. The purge
    /// closes the connection; a redial before the pairs are forgotten would
    /// register the device again, and that connection would outlive the
    /// last pair.
    erasing: std::sync::atomic::AtomicBool,
    supervision: supervise::State,
    /// Tests: faults injected into the loops.
    #[cfg(any(test, feature = "test-util"))]
    faults: Option<Arc<supervise::Faults>>,
    /// Whether the six-word check is offered to friends in a browser (C40):
    /// [`crate::invites::six_words::BROWSER_SIX_WORD_CHECK`], or a test's
    /// [`DaemonOptions::browser_check_for_tests`].
    browser_check: bool,
    ready: watch::Sender<bool>,
    connected: watch::Sender<bool>,
    stop: watch::Sender<bool>,
    /// Set when this device's own key change is promoted and the process
    /// must exit for the service manager to start it again on the new key
    /// ([`EXIT_ROTATED`], [`Ended::Rotated`]).
    rotation_exit: watch::Sender<bool>,
    /// Set by `connector.stop`: the process ends as it does for SIGTERM
    /// ([`Ended::Stopped`]).
    stop_exit: watch::Sender<bool>,
    /// The sharer's open invitation (`pair.*`, [`pair_invite`]); memory
    /// only, shared with the control socket for `pair.state`.
    pair_slot: Arc<pair_invite::Slot>,
    /// Invite links (`invite.*`, [`invites_ctl`], C12): their records, the
    /// `pair.open`s waiting for the relay loop, and the links made and not
    /// handed out yet (shared with the control socket for `invite.link`).
    invites: Arc<invites_ctl::Hub>,
    /// The pages the lookup tool opened, per card (C26); memory only,
    /// shared with the control socket for `lookup.opened`. C62 begins and
    /// finishes each card's count.
    lookup_counts: Arc<lookup_count::LookupCounts>,
    /// The home's public addresses (C74), kept fresh while an agent has
    /// the lookup tool; asked by the tool over `lookup.home_addresses`.
    home: Arc<home_addresses::HomeAddresses>,
    /// Web search's key and state (C63), for the control socket's
    /// `websearch.*`; it marks cards in [`Self::lookup_counts`].
    web_search: Arc<web_search::WebSearch>,
    /// [`DaemonOptions::friends_check`].
    friends_check: Option<Arc<friends_check::FriendsCheck>>,
    /// [`DaemonOptions::pair_limit`].
    pair_limit: Duration,
    /// [`DaemonOptions::pair_link_wait`].
    pair_link_wait: Duration,
    /// Ends the relay loop's connection when this device's key change
    /// closes the old ID's session for good ([`own_rotation`], 6c).
    relay_reset: Notify,
    /// Held by the relay loop from its first sign-in guard check to the end
    /// of its second and its `connected` flag, and taken by step 6c after it
    /// wrote its mark ([`own_rotation`], P2-2).
    relay_dial: tokio::sync::Mutex<()>,
    /// The last error the ticker logged for the key change.
    rotation_error: Mutex<Option<String>>,
    /// Held while a key change step runs, so two never interleave
    /// ([`own_rotation`]).
    rotation_run: tokio::sync::Mutex<()>,
    /// Held for one load-modify-save of the key change rows, so the relay
    /// loop's hooks and the ticker never interleave a read-modify-write.
    rotation_state: own_rotation::StateLock,
    /// A step 5 request for the relay loop to read the old mailbox to the
    /// end, with its reply.
    rotation_drain: Mutex<Option<tokio::sync::oneshot::Sender<bool>>>,
    /// How many times the relay loop read the old mailbox to the end for the
    /// key change (step 5).
    rotation_drains: std::sync::atomic::AtomicU32,
    /// The last stage the key change task logged.
    rotation_stage: Mutex<Option<own_rotation::Stage>>,
    /// Set while `identity discard` waits for a step 3a that is settling to
    /// let go of the key change lock ([`own_rotation_send`]).
    rotation_discarding: std::sync::atomic::AtomicBool,
    /// What the restart reconciliation did.
    last_reconcile: Mutex<Option<crate::orchestrator::ReconcileReport>>,
    /// When the peer files were last re-read for an unknown sender.
    last_reload: Mutex<Option<std::time::Instant>>,
    /// Held while the peer files are re-read into memory, and while a peer
    /// is forgotten, so a reload cannot bring a forgotten peer back.
    peer_files: Mutex<()>,
    /// Held while a grant is issued and while a peer is forgotten or
    /// confirmed, so a grant cannot land for a peer just forgotten.
    grant_ops: Arc<tokio::sync::Mutex<()>>,
    /// Per-requester copies (#425), when an agent has
    /// `isolation = "per_requester"`.
    copies: Option<Arc<copies::Copies>>,
    /// When the copies were last swept (§ 4.9: every 10 minutes).
    copies_swept: Mutex<Option<std::time::Instant>>,
    /// When the copies were last measured ([`Shared::measure_copies_when_due`]).
    copies_measured: Mutex<Option<std::time::Instant>>,
    /// The measure of the copies now running, off the ticker (D-02: a walk
    /// of every copy's tree must not hold up every task's tick).
    copies_measuring: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// When the copies' runtime was last ticked ([`copies::TICK_EVERY`]).
    copies_ticked: Mutex<Option<std::time::Instant>>,
    /// #409: a pass of [`Self::free_expired_agents`] is running.
    expiry_inflight: std::sync::atomic::AtomicBool,
    /// C87: the schedule of the looks at a gateway that does not answer ([`gateway_recheck`]).
    gateway_recheck: gateway_recheck::Recheck,
    /// A pass over the queued invite requests is running (C13).
    invite_inflight: std::sync::atomic::AtomicBool,
    /// One invite request is answered at a time (C13): its judge, settle
    /// and admission never interleave with another's.
    invite_admit: tokio::sync::Mutex<()>,
    /// C14: the cards the revocation of a device pushed out of an invite
    /// link stopped, by device. A swap puts its device in with `None`
    /// before the removal; the removal's revocation fills in how many tasks
    /// it canceled; the swap takes the entry out. Only devices a swap put
    /// in are filled, so nothing else is kept.
    swap_stopped: Mutex<std::collections::HashMap<DeviceId, Option<u64>>>,
    /// #409: passes finished.
    expiry_runs: std::sync::atomic::AtomicU64,
    /// #409: the next pass is the first since the start.
    expiry_first: std::sync::atomic::AtomicBool,
    /// Held while an unpairing by B's user runs (its command, or the
    /// tick finishing one a stop interrupted), one at a time (`peers`).
    unpairings: tokio::sync::Mutex<()>,
    /// The relay loop's request channel, for the relay purge ([`erase`]).
    purge_slots: blobs::DaemonSlots,
    /// When each peer last got a `card.list` answer.
    /// With whether a `card.list` too soon was logged in that slot.
    card_lists: Mutex<HashMap<DeviceId, (std::time::Instant, bool)>>,
    /// When a `card.update` drawn by a friend's request was last sealed to
    /// each peer ([`Self::send_cards_for_request`]), for its rate bound.
    card_request_updates: Mutex<HashMap<DeviceId, std::time::Instant>>,
    /// The runtime, for per-peer provisioning when a grant is issued.
    adapter: Arc<dyn RuntimeAdapter>,
    /// `[sharing] multiple_requesters` ([`crate::sharing`]).
    multiple_requesters: bool,
    /// The start-up warning about agents several requesters hold live
    /// grants on without the opt-in, if there were any.
    sharing_warning: Option<String>,
    /// Ticks run so far (tests wait for the first).
    ticks: std::sync::atomic::AtomicU64,
    /// Passes of the safety task ([`safety`]).
    safety_ticks: std::sync::atomic::AtomicU64,
    /// A reload brought in a new pairing: the next tick reads the identity
    /// again and announces this device's key ([`Self::maintain_keys`]).
    keys_due: std::sync::atomic::AtomicBool,
    /// Files A may send, for the cards (`None`: no files).
    files: Option<FileLimits>,
    /// The relay the daemon is connected to (for blob URLs).
    relay_now: Arc<RwLock<Option<String>>>,
    /// The relay blob store, for its housekeeping sweep.
    local_blobs: Option<Arc<blobs::RelayBlobStore>>,
    /// Mode 2 keys taken out of payloads before they are stored, by
    /// envelope ID: A's key is kept in memory only, never in the inbox
    /// table. Lost in a crash; the task then asks A again.
    held_keys: Mutex<HashMap<String, crate::mode2::HeldKey>>,
    /// What the inbox dispatcher decided when it first saw a row, by row
    /// number ([`inbox::Seen`]): the reaction budget's verdict is taken
    /// once per row, however many executors this process starts. Removed
    /// when the row is finished.
    inbox_seen: Mutex<BTreeMap<i64, inbox::Seen>>,
    /// Mode 3 tunnel records (#22).
    mode3: Arc<crate::mode3::record::Tunnels>,
    /// `tunnel.offer` stream secrets taken out of payloads before they are
    /// stored, by envelope ID, until the offer is acted on (then they go to
    /// the key store). Lost in a crash; the start window then decides.
    held_secrets: Mutex<crate::mode3::record::HeldSecrets>,
    /// Re-verification sessions ([`reverify`]).
    reverify: Mutex<reverify::ReverifyState>,
    /// Held while [`own_device`]'s sync runs, so the tick's pass and one
    /// made after a change never overlap (and send the same cards twice).
    own_device_sync: tokio::sync::Mutex<()>,
    /// Pairs the last pass of [`own_device`]'s sync found not held only
    /// because a read failed: the next pass that finds them so ends their
    /// running Mode 3 tasks.
    own_device_misses: Mutex<std::collections::HashSet<DeviceId>>,
    /// Held while cards are built, sealed and recorded ([`Self::send_cards`]).
    card_sends: Mutex<()>,
    /// When a starter-status `card.update` was last sent to each peer
    /// ([`Self::sync_starter_cards`]), for its rate bound.
    starter_card_at: Mutex<HashMap<DeviceId, (Option<std::time::Instant>, u32)>>,
    /// The starter status last sent or tried for each peer and agent
    /// ([`Self::sync_starter_cards`]), so a card that never gets built is
    /// not tried again until the status changes.
    starter_card_tried: Mutex<HashMap<(DeviceId, String), Option<String>>>,
    /// The starter-count read error last logged for each requester and
    /// agent ([`Self::starter_used_or_none`]), so it is logged once per
    /// change.
    starter_read_logged: Mutex<HashMap<(DeviceId, String), String>>,
    /// The starter events B's tools read ([`starter_ctl`]).
    starter_events: Mutex<starter_ctl::StarterEvents>,
    /// The event log (#387 PR F1, [`events`]): fed by the task store's
    /// commits, B's pause and resume, and the starter log; read by the
    /// control socket's subscriptions.
    events: Arc<events::EventLog>,
    /// `status.get`'s in-memory members and their change events (#387 PR
    /// F2, [`status`]).
    status: Arc<status::StatusBoard>,
    /// When a dropped `tunnel.*` message of each pair was last logged.
    tunnel_drops_logged: Mutex<HashMap<DeviceId, std::time::Instant>>,
    /// The Mode 2 proxy, for the model check before a grant with mode 2
    /// is issued (#524). `None` without `[mode2]`.
    mode2: Option<Arc<crate::mode2::ProxyMode2>>,
    /// Tests: the proxy wrapper copies' sessions run through.
    #[cfg(any(test, feature = "test-util"))]
    copy_proxy: Option<Arc<crate::mode2::ProxyMode2>>,
}

/// A running daemon.
pub struct Daemon {
    shared: Arc<Shared>,
    tasks: Vec<JoinHandle<()>>,
    /// The control socket (#387), when [`DaemonOptions::control_socket`]
    /// asked for it and a safe path was found. Before `_lock`: it is
    /// removed while the lock is still held.
    #[cfg(any(unix, windows))]
    control: Option<crate::control::Running>,
    _lock: DaemonLock,
}

impl std::fmt::Debug for Daemon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Daemon").finish_non_exhaustive()
    }
}

/// Talk to a running daemon. Cheap to clone.
#[derive(Clone)]
pub struct DaemonHandle {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for DaemonHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonHandle").finish_non_exhaustive()
    }
}

fn setup(e: impl std::fmt::Display) -> DaemonError {
    DaemonError::Setup(e.to_string())
}

fn private_dir(p: &Path) -> Result<(), DaemonError> {
    device_dir::private_dir(p).map_err(setup)
}

/// A store file, created (or made) owner-only before SQLite opens it, so
/// its `-wal` and `-shm` files are owner-only too.
fn private_file(p: &Path) -> Result<PathBuf, DaemonError> {
    device_dir::private_file(p).map_err(setup)?;
    Ok(p.to_path_buf())
}

impl Daemon {
    /// Start the daemon: take the data directory's lock, load the identity
    /// and peers, open the stores and start the relay loop. Restart
    /// reconciliation runs in the background; nothing inbound is acted on
    /// before it finishes ([`Self::wait_ready`]). Call it inside a Tokio
    /// runtime: it spawns the daemon's tasks.
    ///
    /// # Errors
    ///
    /// [`DaemonError::AlreadyRunning`], or a setup failure.
    #[allow(clippy::too_many_lines)] // one setup sequence
    pub fn start(mut opts: DaemonOptions) -> Result<Self, DaemonError> {
        #[cfg(any(unix, windows))]
        let control_socket = opts.control_socket;
        let browser_check = browser_check_of(&opts);
        let dir = DataDir::new(&opts.data_dir);
        dir.ensure_root().map_err(setup)?;
        let cdir = connector_dir(&opts.data_dir);
        private_dir(&cdir)?;
        let lock = match opts.lock.take() {
            // Held for this data directory only.
            Some(l) if l.data_dir() == opts.data_dir => l,
            Some(l) => {
                return Err(DaemonError::Setup(format!(
                    "the lock passed is for {}, not {}",
                    l.data_dir().display(),
                    opts.data_dir.display()
                )));
            }
            None => DaemonLock::take(&opts.data_dir)
                .map_err(setup)?
                .ok_or_else(|| DaemonError::AlreadyRunning(opts.data_dir.clone()))?,
        };
        // Under the lock, before any command: what a config write that was
        // cut off left (#387 H2).
        config_ops::write::recover(&opts.data_dir);
        // B's connector and A's `batonly task` would be the same device on
        // the relay, replacing each other's connection; refuse.
        if dir.requester_running() {
            return Err(DaemonError::Setup(format!(
                "`batonly task` is already using {}. Sharing and `batonly task` need separate folders: start one of them with --data-dir and another folder.",
                opts.data_dir.display()
            )));
        }
        let now = opts.clock.now();
        let (stored, warnings) = dir.load_peers();
        for w in warnings {
            batonly_core::elog!("batonly-connector: {w}");
        }
        // Both stores before the identity: which retired keys it keeps
        // depends on them (`key_hold`).
        let wire = WireStore::open(&private_file(&cdir.join("wire.sqlite"))?)?;
        let store = TaskStore::open(&private_file(&cdir.join("tasks.sqlite"))?).map_err(setup)?;
        // The event log of this start (#387 PR F1): every task write the
        // store commits from here on is an event.
        let events = Arc::new(events::EventLog::new(
            Arc::clone(&opts.clock),
            opts.agents.iter().map(|a| a.id.clone()),
        ));
        store.set_observer(Arc::clone(&events) as Arc<dyn crate::store::TaskObserver>);
        // Commands meant for the connector that was running when they were
        // queued, dropped before the command worker can run them: a
        // doctor's `instance list`, whose waiter is long gone (B5I-03; the
        // queue's age lapse stays as a second line); a `connector.stop`,
        // which would end this new connector (an age limit would not do: a
        // service manager restarts within seconds); and a `pair.invite`.
        #[cfg(any(test, feature = "test-util"))]
        let fault = opts.fail_dropping_queued_lists;
        #[cfg(not(any(test, feature = "test-util")))]
        let fault = false;
        for (op, why) in [
            (
                "instance.list",
                "this instance list was queued before the connector started; run it again",
            ),
            (
                control::OP_CONNECTOR_STOP,
                "this stop was for the connector running before this one, which has ended",
            ),
            (
                pair_invite::OP_INVITE,
                "this invitation was asked for before the connector started; ask again",
            ),
        ] {
            let dropped = if fault {
                Err("injected".to_owned())
            } else {
                wire.finish_pending_op(
                    op,
                    &command_refusal(commands::CODE_LAPSED, why, json!({})),
                    now,
                )
                .map_err(|e| e.to_string())
            };
            match dropped {
                Ok(0) => {}
                Ok(n) => batonly_core::elog!(
                    "batonly-connector: {n} queued {op} command(s) from before this start dropped"
                ),
                // With the row still pending, this connector would run it.
                // So the start is refused (and tried again by the service
                // manager), not continued.
                Err(e) => {
                    return Err(DaemonError::Setup(format!(
                        "queued_commands_not_dropped: could not drop the {op} commands queued before this start ({e}); not starting"
                    )));
                }
            }
        }
        // A pin forgotten before whose file could not be deleted stays
        // forgotten; the tick deletes it.
        let stored: Vec<_> = stored
            .into_iter()
            .filter(|p| !peers::forgotten_on_disk(&wire, p))
            .collect();
        let keep = {
            let pins = stored.iter().map(|p| &p.record);
            key_hold::retired_keys_kept(
                pins.clone(),
                &key_hold::note_flagged(&wire, pins, now),
                |p| key_hold::grant_revoked(&wire, &store, p),
                now,
            )
        };
        // A key change whose wipe was done (or failed) and whose promotion
        // a stop interrupted is finished first: before the identity is
        // loaded for use and before any relay session (#279, § 4.4).
        own_rotation::promote_first_at_start(&wire, &dir.key_store().map_err(setup)?, now)
            .map_err(|e| setup(format!("not starting: {e}")))?;
        let (identity, maintenance) =
            DeviceIdentity::load_or_create_keeping(&dir.key_store().map_err(setup)?, now, keep)
                .map_err(|e| setup(format!("device identity: {e}")))?;
        // Mode 3 secrets go to the data directory's key store: `0600`
        // files, or the OS key store once the directory's secrets were
        // moved there (B doesn't move them yet, #285).
        let mode3_keys = dir.key_store().map_err(setup)?;
        // Invite links (C12): records in `invites/`, secrets in the same
        // key store as the device's own.
        // Web search (C63): its key in the same key store as the device's
        // own.
        let lookup_counts = Arc::new(lookup_count::LookupCounts::default());
        let web_search = Arc::new(web_search::WebSearch::new(
            &opts.data_dir,
            Arc::new(dir.key_store().map_err(setup)?),
            web_search::WebSearch::tavily_check(),
            Arc::clone(&lookup_counts),
        ));
        let invites = Arc::new(
            invites_ctl::Hub::new(&opts.data_dir, Arc::new(dir.key_store().map_err(setup)?))
                .map_err(|e| setup(format!("invite links: {e}")))?,
        );
        if maintenance.clock_behind {
            batonly_core::elog!(
                "batonly-connector: this computer's clock is behind the newest key; check the time"
            );
        }
        let mut receiver = wire.receiver()?;
        let mut peers = HashMap::new();
        // Unverified pins too (a rotated key waiting for B's re-check, a
        // failed or unfinished re-verification): they can re-verify, and
        // admission refuses their tasks.
        for p in stored {
            wire.import_peer(
                &mut receiver,
                &p.record.device_id,
                p.last_seq_sent,
                p.last_seq_received,
                &p.seen,
                now,
            )?;
            peers.insert(p.record.device_id.clone(), p.record);
        }
        let sealer = Arc::new(Sealer::new(
            wire,
            dir,
            identity,
            peers,
            Arc::clone(&opts.clock),
        ));
        // One handle for every holder of the device key: a later key change
        // switches them all at once.
        let keys = sealer.keys.clone();
        // The relay loop and the stream transport never sign in as an old
        // ID whose session a key change closed (inert without one).
        rotation_marks::install_guard(&sealer);
        // Own-device marks cleared in a previous run whose records were
        // not saved without them: not held, from the start. A mark with no
        // confirmation in the store is not one.
        sealer.load_cleared()?;
        sealer.check_marks_at_start();
        // Mode 2 (#18): the bound proxy, wrapped; its session events go to
        // the orchestrator through `mode2_events`.
        let mut proxy = opts.proxy;
        let mut mode2 = opts.mode2;
        let mut mode2_rx = None;
        let mut mode2_proxy = None;
        // The wrapper a copy's task session runs through (Mode 2's, or the
        // Mode 1 proxy's: one payer per connector before 6b).
        let mut copy_proxy: Option<Arc<crate::mode2::ProxyMode2>> = None;
        if let Some((p, settings)) = opts.mode2_proxy {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let m2 = Arc::new(crate::mode2::ProxyMode2::new(
                p,
                keys.signer().clone(),
                settings,
                tx,
            ));
            mode2_proxy = Some(Arc::clone(&m2));
            copy_proxy = Some(Arc::clone(&m2));
            proxy = m2;
            mode2 = true;
            mode2_rx = Some(rx);
        }
        // Mode 1 through the metered Mode 1 proxy (#284): the same wrapper,
        // on B's key; its events reach the orchestrator the same way.
        let mut mode1_caps = crate::policy::Mode1Caps::default();
        let mut ocfg = opts.orchestrator;
        if let (Some((p, settings, caps)), None) = (opts.mode1_proxy, &mode2_rx) {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let m1 = Arc::new(crate::mode2::ProxyMode2::new(
                p,
                keys.signer().clone(),
                settings,
                tx,
            ));
            copy_proxy = Some(Arc::clone(&m1));
            proxy = m1;
            mode2_rx = Some(rx);
            mode1_caps = caps;
            ocfg.mode1_metered = true;
        }
        // The payers this connector has a proxy for (copies refuse a grant
        // for another); unknown with no real proxy (tests).
        let served_payers = copy_proxy
            .is_some()
            .then(|| (ocfg.mode1_metered, mode2_proxy.is_some()));
        // A shared agent whose model endpoint is the Mode 2 proxy serves
        // Mode 2 only: a Mode 1 call through the profile would be charged
        // to whichever Mode 2 session runs (O22; mvp-decisions).
        let mut offered_modes = if mode2_proxy.is_some() {
            vec![Mode::APaysTokens]
        } else if mode2 {
            vec![Mode::BHosts, Mode::APaysTokens]
        } else {
            vec![Mode::BHosts]
        };
        // Mode 3, agent by agent: only with the switch on, the attempt
        // host and the Mode 2 proxy its model sessions need (what
        // `Orchestrator::serves_mode3` will say once the host is
        // installed below), and only the agents B set up. Anything
        // missing leaves the map empty: no card lists Mode 3, no grant
        // can name it and admission refuses it.
        // An OpenClaw runtime runs Mode 3 only in its own slot pool: without
        // the adapter that holds one, there is no host (never the Hermes
        // one over an OpenClaw runtime).
        #[cfg(unix)]
        let mode3_openclaw = opts.mode3_openclaw.take();
        #[cfg(unix)]
        if opts.adapter.info().kind == "openclaw" && mode3_openclaw.is_none() {
            opts.mode3_host = None;
        }
        #[cfg(unix)]
        if mode3_openclaw.is_some() {
            ocfg.mode3_runtime = crate::mode3::Mode3Runtime::OpenClaw;
        }
        #[cfg(unix)]
        let mode3_hosted = opts.mode3_host.is_some() && mode2_proxy.is_some();
        #[cfg(not(unix))]
        let mode3_hosted = false;
        let mode3_sandboxes = if ocfg.mode3_served && mode3_hosted {
            std::mem::take(&mut opts.mode3_sandboxes)
                .into_iter()
                .filter(|(id, _)| opts.agents.iter().any(|a| &a.id == id))
                .collect()
        } else {
            BTreeMap::new()
        };
        if !mode3_sandboxes.is_empty() {
            offered_modes.push(Mode::AHostsExecution);
        }
        let offers: HashMap<String, AgentOffer> = opts
            .agents
            .iter()
            .map(|a| {
                let mut o = agent_offer(
                    a,
                    &offered_modes,
                    opts.skill_runs_in.as_ref(),
                    mode1_caps,
                    mode3_sandboxes.get(&a.id),
                );
                // C19: the owner's switches apply at every card.
                if opts.owner_skills.is_some() {
                    o.owner_dir = Some(cdir.clone());
                }
                (a.id.clone(), o)
            })
            .collect();
        // Each agent's offered modes, for `status.get` (#387 PR F2).
        let agent_modes: HashMap<String, Vec<u64>> = offers
            .iter()
            .map(|(id, o)| (id.clone(), o.modes.iter().map(|m| m.number()).collect()))
            .collect();
        if ocfg.data_dir.is_none() {
            ocfg.data_dir = Some(opts.data_dir.clone());
        }
        if ocfg.connector_dir.is_none() {
            ocfg.connector_dir = Some(cdir.clone());
        }
        if ocfg.audit_dir.is_none() {
            let audit = cdir.join("audit");
            private_dir(&audit)?;
            ocfg.audit_dir = Some(audit);
        }
        let info = opts.adapter.info();
        let capabilities = opts.adapter.capabilities();
        let relay_now = Arc::new(RwLock::new(None));
        let (slots, slot_rx) = blobs::DaemonSlots::new(Duration::from_secs(60));
        let purge_slots = slots.clone();
        let local_blobs = match opts.blobs {
            Some(_) => None,
            None => Some(Arc::new(
                blobs::RelayBlobStore::new(
                    slots,
                    Arc::clone(&relay_now),
                    cdir.join("blobs"),
                    ocfg.max_file_bytes,
                    Arc::clone(&opts.clock),
                )
                .map_err(DaemonError::Setup)?
                .with_refresh_margin(
                    opts.blob_refresh_margin
                        .unwrap_or(Duration::from_secs(3600)),
                )
                .with_storage_origins(&opts.blob_origins)
                .map_err(DaemonError::Setup)?,
            )),
        };
        let blob_store: Arc<dyn BlobStore> = match (opts.blobs, &local_blobs) {
            (Some(b), _) => b,
            (None, Some(l)) => Arc::clone(l) as Arc<dyn BlobStore>,
            (None, None) => unreachable!("set just above"),
        };
        // Per-requester copies (#425): their own store connection, and the
        // adapter routes each copy's task calls to the copy.
        let grant_ops = Arc::new(tokio::sync::Mutex::new(()));
        let copies_setup = opts.copies.take().filter(|c| !c.agents.is_empty());
        let copies_runtime = copies_setup.as_ref().map_or("", |c| c.runtime_label);
        let copies_store = Arc::new(std::sync::OnceLock::new());
        let task_adapter: Arc<dyn RuntimeAdapter> = match &copies_setup {
            Some(c) => Arc::new(copies::CopyAdapter::new(
                Arc::clone(&opts.adapter),
                c.agents.clone(),
                Arc::clone(&c.router),
                Arc::clone(&copies_store),
            )),
            None => Arc::clone(&opts.adapter),
        };
        let adapter = Arc::clone(&opts.adapter);
        // With a Mode 3 host (and the Mode 2 proxy its attempts' model
        // sessions need), each attempt's Hermes is reached through a router
        // that sends a Mode 3 task to its own gateway and everything else
        // to the shared adapter.
        #[cfg(unix)]
        let mode3_router = opts.mode3_host.as_ref().zip(mode2_proxy.as_ref()).map(|_| {
            Arc::new(crate::runtime::mode3_router::Mode3Router::new(Arc::clone(
                &task_adapter,
            )))
        });
        #[cfg(unix)]
        let deps_adapter: Arc<dyn RuntimeAdapter> = match &mode3_router {
            Some(r) => Arc::clone(r) as Arc<dyn RuntimeAdapter>,
            None => Arc::clone(&task_adapter),
        };
        #[cfg(not(unix))]
        let deps_adapter = Arc::clone(&task_adapter);
        let orch = Orchestrator::new(Deps {
            store,
            adapter: deps_adapter,
            outbox: Arc::new(RelayOutbox {
                sealer: Arc::clone(&sealer),
            }),
            blobs: blob_store,
            proxy,
            hook: Arc::new(AutoResubmit),
            clock: Arc::clone(&opts.clock),
            offers,
            config: ocfg,
            unverified: {
                let sealer = Arc::clone(&sealer);
                Arc::new(move |d: &DeviceId| sealer.unverified(d))
            },
        });
        // Each task's web-page count starts and finishes with it; a
        // completed card carries the number (C73).
        // Hermes gives each copy its own lookup tool, which reports under
        // the copy's ID: those pages count for the one agent served with
        // copies.
        lookup_counts.set_copies_of(match copies_setup.as_ref().map(|c| &c.agents) {
            Some(a) if a.len() == 1 => a.first().cloned(),
            _ => None,
        });
        orch.set_lookup_counts(Arc::clone(&lookup_counts));
        // A pin whose encryption key can't be used (stored by an earlier
        // build): admission refuses its tasks with `peer_key_unusable`.
        orch.set_key_unusable_check({
            let sealer = Arc::clone(&sealer);
            Arc::new(move |d: &DeviceId| sealer.key_invalid(d))
        });
        let copies = match copies_setup {
            Some(c) => {
                let _ = copies_store.set(orch.shared_store());
                // The runtime removes a leftover of a copy only for an ID
                // these records held (a row in any state, a tombstone
                // included; a store error claims nothing).
                {
                    let st = orch.shared_store();
                    c.runtime
                        .set_records(Arc::new(move |id| matches!(st.instance(id), Ok(Some(_)))));
                }
                Some(Arc::new(copies::Copies::new(
                    c,
                    orch.shared_store(),
                    Arc::clone(&opts.clock),
                    Arc::clone(&grant_ops),
                )?))
            }
            None => None,
        };
        if let Some(c) = &copies {
            // Grants from before the opt-in get their copy at the copies'
            // start (`Copies::move_from_shared`, C16 part 3).
            c.log_start(copies_runtime);
            orch.set_copy_gate(Arc::new(copies::CopiesGate(Arc::clone(c))));
            // A copy's task session runs on its copy's profile, never the
            // shared one (12c PR 6a2).
            if let Some((m1, m2)) = served_payers {
                c.set_served_payers(m1, m2);
            }
            if let Some(m) = &copy_proxy {
                let c = Arc::clone(c);
                m.set_copy_profiles(Arc::new(move |t: &crate::store::TaskRecord| {
                    c.copy_profile(t)
                }));
            }
        }
        // Mode 3 runs only for a pair this device holds as own-device
        // (`own_device`).
        orch.set_cancel_marks(Arc::clone(&sealer) as Arc<dyn crate::orchestrator::CancelMarks>);
        orch.set_own_device_check({
            let sealer = Arc::clone(&sealer);
            Arc::new(move |d: &DeviceId| sealer.holds_own_device(d))
        });
        for id in sealer.peer_ids() {
            if let Some(r) = sealer.peer(&id).filter(PeerRecord::enc_key_invalid) {
                batonly_core::elog!(
                    "batonly-connector: warning: {}",
                    key_invalid_text(r.name.as_deref(), &id)
                );
            }
        }
        // B's pause (#389) holds across restarts: set before anything is
        // admitted; whatever the restart leaves open is canceled once the
        // reconciliation has run (`startup`).
        orch.set_sharing_paused(activity::read_paused(&sealer.wire)?);
        // B's own key change (#279) that stopped serving holds across
        // restarts too, set in the same place for the same reason: the
        // reconciliation then ends every open task `provider_key_rotated`
        // before it starts, reattaches or resubmits anything, and the inbox
        // replay admits nothing. No key change: no row, nothing set. A row
        // that cannot be read refuses the start (fail closed).
        let serving_stopped = rotation_marks::read(&sealer.wire)
            .map_err(|e| setup(format!("not starting: {e}")))?
            .serving_stopped;
        orch.set_own_provider(sealer.keys.device_id());
        orch.set_rotation_stopped(serving_stopped);
        if serving_stopped {
            batonly_core::elog!(
                "batonly-connector: serving is stopped for this device's key change: new tasks are refused (`provider_rotating`) and open tasks end (`provider_key_rotated`) until it is finished"
            );
        }
        let mode3 = Arc::new(crate::mode3::record::Tunnels::new(
            Arc::new(orch.clone()),
            Arc::new(mode3_keys),
            opts.data_dir.clone(),
        ));
        // The attempt host: the start flow, the checks before every turn and
        // the one teardown every end goes through. Admission refuses Mode 3
        // without it, and for every agent that is not set up for it.
        #[cfg(unix)]
        if let (Some(cfg), Some(router), Some(m2)) =
            (opts.mode3_host.take(), mode3_router, mode2_proxy.as_ref())
        {
            let host = match mode3_openclaw {
                Some(oc) => crate::mode3::host::AttemptHost::new_openclaw(
                    cfg,
                    Arc::clone(&mode3),
                    router,
                    Arc::clone(m2),
                    Arc::clone(&opts.clock),
                    oc,
                ),
                None => crate::mode3::host::AttemptHost::new(
                    cfg,
                    Arc::clone(&mode3),
                    router,
                    Arc::clone(m2),
                    Arc::clone(&opts.clock),
                ),
            };
            orch.set_mode3_host(host);
        }
        let (ready, _) = watch::channel(false);
        let (connected, _) = watch::channel(false);
        let (stop, _) = watch::channel(false);
        let files = orch.accepted_files();
        // Grants from before one requester per agent was enforced (#283)
        // are kept and served; say so loudly.
        let sharing_warning = if opts.sharing.multiple_requesters {
            None
        } else {
            peers::sharing_grants(orch.store(), &sealer.wire, sealer.clock.now())?
                .crowded_warning_except(&|a| copies.as_ref().is_some_and(|c| c.serves_agent(a)))
        };
        if let Some(w) = &sharing_warning {
            batonly_core::elog!("batonly-connector: {w}");
        }
        // The status board (#387 PR F2): what `status.get` shows that only
        // the running connector knows, and the change events. The
        // orchestrator's readiness checks feed it from here on (startup's
        // reconciliation asks first).
        let status_board = Arc::new(status::StatusBoard::new(
            Arc::clone(&events),
            Arc::clone(&opts.clock),
            status::Fixed {
                runtime_kind: info.kind.clone(),
                agents: opts
                    .agents
                    .iter()
                    .map(|a| status::AgentInfo {
                        id: a.id.clone(),
                        modes: agent_modes.get(&a.id).cloned().unwrap_or_default(),
                        per_requester: copies.as_ref().is_some_and(|c| c.serves_agent(&a.id)),
                    })
                    .collect(),
                multiple_requesters: opts.sharing.multiple_requesters,
            },
            status::ExeId::current(),
        ));
        orch.set_readiness_observer({
            let b = Arc::clone(&status_board);
            Arc::new(move |r: &crate::runtime::Readiness| b.saw_readiness(r))
        });
        // Commands numbered up to here were queued before this run: a
        // started one is a replay. Unreadable: every command is.
        let replay_upto_n = sealer.wire.last_command_n().unwrap_or(i64::MAX);
        let box_tasks = opts.box_task_runner.take().map(|runner| {
            let mut tasks = box_tasks::BoxTasks::from_runner(
                cdir.join("box-tasks"),
                runner,
                Arc::clone(&opts.clock),
            );
            if let Some(gate) = opts.box_task_probe_gate.take() {
                tasks = tasks.with_probe_gate(gate);
            }
            Arc::new(tasks)
        });
        let shared = Arc::new(Shared {
            #[cfg(any(test, feature = "test-util"))]
            receive_gate: Mutex::new(None),
            data_dir: opts.data_dir.clone(),
            other_config_file: opts.other_config_file,
            sealer,
            orch,
            keys,
            receiver: Mutex::new(receiver),
            inbox: Notify::new(),
            agents: opts.agents,
            offered_modes,
            mode3_sandboxes,
            runtime_kind: info.kind,
            skill_runs_in: opts.skill_runs_in,
            owner_skills: opts.owner_skills,
            owner_skills_watch: Mutex::default(),
            box_tasks,
            reload_exit: watch::channel(false).0,
            reload_gate: owner_skills_ops::ReloadGate::default(),
            capabilities,
            relay_url: opts.relay_url,
            client_opts: opts.client,
            tick: opts.tick,
            starter_card_every: opts.starter_card_every,
            relay_timing: opts.relay_timing,
            act_on_inbox: opts.act_on_inbox,
            test_commands: opts.test_commands,
            command_claims: Arc::new(commands::Claims::default()),
            command_wake: Arc::new(Notify::new()),
            command_done: Arc::new(Notify::new()),
            peer_epoch: Mutex::new(HashMap::new()),
            command_baselines: Mutex::new(HashMap::new()),
            replay_upto_n,
            revoke_done: Mutex::new(BTreeSet::new()),
            command_counters: Mutex::new(None),
            erase_pause: opts.erase_pause,
            fail_purges: opts.fail_purges,
            erasing: std::sync::atomic::AtomicBool::new(false),
            supervision: supervise::State::default(),
            #[cfg(any(test, feature = "test-util"))]
            faults: opts.faults,
            browser_check,
            ready,
            connected,
            stop,
            rotation_exit: watch::channel(false).0,
            stop_exit: watch::channel(false).0,
            pair_slot: Arc::default(),
            invites,
            lookup_counts,
            home: Arc::default(),
            web_search,
            friends_check: opts.friends_check.clone(),
            pair_limit: opts.pair_limit,
            pair_link_wait: opts.pair_link_wait,
            relay_reset: Notify::new(),
            relay_dial: tokio::sync::Mutex::new(()),
            rotation_error: Mutex::new(None),
            rotation_run: tokio::sync::Mutex::new(()),
            rotation_state: Mutex::new(()),
            rotation_drain: Mutex::new(None),
            rotation_drains: std::sync::atomic::AtomicU32::new(0),
            rotation_stage: Mutex::new(None),
            rotation_discarding: std::sync::atomic::AtomicBool::new(false),
            last_reconcile: Mutex::new(None),
            last_reload: Mutex::new(None),
            peer_files: Mutex::new(()),
            grant_ops,
            copies,
            copies_swept: Mutex::new(None),
            copies_measured: Mutex::new(None),
            copies_measuring: Mutex::new(None),
            copies_ticked: Mutex::new(None),
            expiry_inflight: std::sync::atomic::AtomicBool::new(false),
            gateway_recheck: gateway_recheck::Recheck::default(),
            invite_inflight: std::sync::atomic::AtomicBool::new(false),
            invite_admit: tokio::sync::Mutex::new(()),
            swap_stopped: Mutex::new(std::collections::HashMap::new()),
            expiry_runs: std::sync::atomic::AtomicU64::new(0),
            expiry_first: std::sync::atomic::AtomicBool::new(true),
            unpairings: tokio::sync::Mutex::new(()),
            purge_slots,
            card_lists: Mutex::new(HashMap::new()),
            card_request_updates: Mutex::new(HashMap::new()),
            adapter,
            multiple_requesters: opts.sharing.multiple_requesters,
            sharing_warning,
            ticks: std::sync::atomic::AtomicU64::new(0),
            safety_ticks: std::sync::atomic::AtomicU64::new(0),
            keys_due: std::sync::atomic::AtomicBool::new(false),
            files,
            relay_now,
            local_blobs,
            // A card that waited for a restart for the skills keeps its key.
            held_keys: Mutex::new(owner_skills_ops::carried_keys(&opts.data_dir)),
            inbox_seen: Mutex::new(BTreeMap::new()),
            mode3,
            held_secrets: Mutex::new(crate::mode3::record::HeldSecrets::default()),
            reverify: Mutex::new(reverify::ReverifyState::default()),
            own_device_sync: tokio::sync::Mutex::new(()),
            own_device_misses: Mutex::new(std::collections::HashSet::new()),
            card_sends: Mutex::new(()),
            starter_card_at: Mutex::new(HashMap::new()),
            starter_read_logged: Mutex::new(HashMap::new()),
            starter_card_tried: Mutex::new(HashMap::new()),
            starter_events: Mutex::new(starter_ctl::StarterEvents::with_stream(Arc::clone(
                &events,
            ))),
            events,
            status: status_board,
            tunnel_drops_logged: Mutex::new(HashMap::new()),
            mode2: mode2_proxy,
            #[cfg(any(test, feature = "test-util"))]
            copy_proxy: copy_proxy.clone(),
        });
        // Weak: the daemon holds the sealer.
        let _ = shared.sealer.daemon.set(Arc::downgrade(&shared));
        // C18: admission reads the sentence record and sends a friend its
        // current cards through the daemon (weak, likewise).
        shared
            .orch
            .set_cards_hook(Arc::new(DaemonCards(Arc::downgrade(&shared))));
        // The board reads the daemon's memory-only counts (weak, likewise).
        shared.status.set_live({
            let weak = Arc::downgrade(&shared);
            Arc::new(move || weak.upgrade().map(|s| s.live_counts()).unwrap_or_default())
        });
        // The grants (#387 PR G1): the board reads them from the daemon's
        // own stores (weak, likewise), looks once now to prime, and again
        // after each grant write the task store commits (`grant.changed`).
        shared.status.set_grants_reader({
            let weak = Arc::downgrade(&shared);
            Arc::new(move || {
                let s = weak.upgrade()?;
                let g = peers::sharing_grants(s.orch.store(), &s.sealer.wire, s.now()).ok()?;
                Some(status::grants_seen(&g, s.now()))
            })
        });
        shared.events.on_grants_written({
            let board = Arc::downgrade(&shared.status);
            Arc::new(move || {
                if let Some(b) = board.upgrade() {
                    b.grants_written();
                }
            })
        });
        // B's pause and budget from the last run: before anything is
        // admitted.
        // The first start on a new device key (#279, step 8): before the
        // inbox, the relay and admission start.
        shared.rotation_cleanup_at_start();
        shared.restore_starter_settings();
        // Sessions the previous run left: before anything is received.
        shared.recover_reverify();
        // The key loaded above, rotated now or by another process earlier
        // (`batonly pair`), to each peer not yet sent it (#446); and what
        // waits for a peer's new key pinned before a stop.
        shared.announce_enc_key();
        shared.settle_stale(None);
        // A fresh health report for this run, then the six long-running
        // tasks, each under a supervisor that restarts it if it ends while
        // the daemon runs ([`supervise`]). `startup` ends by design.
        shared.reset_health();
        let slot_rx = Arc::new(tokio::sync::Mutex::new(slot_rx));
        let mut tasks = vec![
            supervise::supervise(Arc::clone(&shared), "relay", {
                let shared = Arc::clone(&shared);
                move || relay::run(Arc::clone(&shared), Arc::clone(&slot_rx))
            }),
            tokio::spawn(startup(Arc::clone(&shared))),
            supervise::supervise(Arc::clone(&shared), "inbox", {
                let shared = Arc::clone(&shared);
                move || process_inbox(Arc::clone(&shared))
            }),
            supervise::supervise(Arc::clone(&shared), "ticker", {
                let shared = Arc::clone(&shared);
                move || ticker(Arc::clone(&shared))
            }),
            supervise::supervise(Arc::clone(&shared), "safety", {
                let shared = Arc::clone(&shared);
                move || safety(Arc::clone(&shared))
            }),
            // This device's own key change (#279), on a task of its own: a
            // step that waits (the settle of step 3a, the relay wipe's tries)
            // must not hold up the ticker's runtime calls, and the ticker
            // must not hold up the key change.
            supervise::supervise(Arc::clone(&shared), "rotation", {
                let shared = Arc::clone(&shared);
                move || rotation_task(Arc::clone(&shared))
            }),
            // The relay wipe of the old ID and the promotion (6d, 6e), on a
            // task of its own: its tries and waits never run on the task
            // that carries the steps before the switch.
            supervise::supervise(Arc::clone(&shared), "rotation_wipe", {
                let shared = Arc::clone(&shared);
                move || rotation_wipe_task(Arc::clone(&shared))
            }),
            supervise::supervise(Arc::clone(&shared), "commands", {
                let shared = Arc::clone(&shared);
                move || command_loop(Arc::clone(&shared))
            }),
        ];
        // C74: the home's public addresses, asked of the relay only while
        // an agent has the lookup tool (never while lookups are held).
        if shared
            .owner_skills
            .as_ref()
            .is_some_and(|s| !s.lookups.is_empty())
        {
            let relay = Arc::clone(&shared.relay_now);
            tasks.push(tokio::spawn(Arc::clone(&shared.home).keep_fresh(
                Arc::new(crate::lookup::net::SystemNet),
                move || {
                    relay
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone()
                },
                shared.client_opts.tls.clone(),
                shared.connected.subscribe(),
                shared.stop.subscribe(),
            )));
        }
        if let Some(rx) = mode2_rx {
            let rx = Arc::new(tokio::sync::Mutex::new(rx));
            tasks.push(supervise::supervise(Arc::clone(&shared), "mode2_events", {
                let shared = Arc::clone(&shared);
                move || mode2_events(Arc::clone(&shared), Arc::clone(&rx))
            }));
        }
        // The control socket, last: under the lock taken above, once the
        // command loop it feeds exists.
        #[cfg(any(unix, windows))]
        let control = if control_socket {
            match crate::control::DaemonLink::new(
                &shared.data_dir,
                Arc::clone(&shared.command_wake),
                Arc::clone(&shared.command_done),
                Arc::clone(&shared.events),
                Arc::clone(&shared.status),
            ) {
                Ok(link) => crate::control::start(
                    &lock,
                    Arc::new(
                        link.with_preview(grant_previewer(&shared))
                            .with_pair_slot(Arc::clone(&shared.pair_slot))
                            .with_invite_links(Arc::clone(&shared.invites.links))
                            .with_lookup_counts(Arc::clone(&shared.lookup_counts))
                            .with_home(Arc::clone(&shared.home))
                            .with_web_search(Arc::clone(&shared.web_search))
                            .with_friends_check(shared.friends_check.clone())
                            .with_other_config_file(shared.other_config_file)
                            .with_browser_check(shared.browser_check)
                            .with_card_names(Arc::new(crate::owner_window::CardNames::of_agents(
                                &shared.agents,
                            )))
                            .with_device(shared.keys.clone()),
                    ),
                    crate::control::server::Limits::default(),
                ),
                Err(e) => {
                    batonly_core::elog!("batonly-connector: running without a control socket: {e}");
                    None
                }
            }
        } else {
            None
        };
        Ok(Self {
            shared,
            tasks,
            #[cfg(any(unix, windows))]
            control,
            _lock: lock,
        })
    }

    /// Wait until the daemon is not ready: a task is down (tests of the
    /// supervisor). Returns false on timeout.
    #[doc(hidden)]
    pub async fn wait_not_ready(&self, timeout: Duration) -> bool {
        let mut rx = self.shared.ready.subscribe();
        tokio::time::timeout(timeout, rx.wait_for(|r| !*r))
            .await
            .is_ok_and(|r| r.is_ok())
    }

    /// A handle for operations on the running daemon.
    #[must_use]
    pub fn handle(&self) -> DaemonHandle {
        DaemonHandle {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Wait until restart reconciliation has finished and inbound payloads
    /// are being acted on. Returns false on timeout.
    pub async fn wait_ready(&self, timeout: Duration) -> bool {
        let mut rx = self.shared.ready.subscribe();
        tokio::time::timeout(timeout, rx.wait_for(|r| *r))
            .await
            .is_ok_and(|r| r.is_ok())
    }

    /// Wait until the relay connection is down (for tests of reconnects).
    /// Returns false on timeout.
    #[doc(hidden)]
    pub async fn wait_disconnected(&self, timeout: Duration) -> bool {
        let mut rx = self.shared.connected.subscribe();
        tokio::time::timeout(timeout, rx.wait_for(|r| !*r))
            .await
            .is_ok_and(|r| r.is_ok())
    }

    /// Hold what `relay.erase` holds from start to end, to stand in for a
    /// running one.
    #[cfg(any(test, feature = "test-util"))]
    pub async fn hold_unpairings(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.shared.unpairings.lock().await
    }

    /// Wait until the relay connection is up. Returns false on timeout.
    pub async fn wait_connected(&self, timeout: Duration) -> bool {
        let mut rx = self.shared.connected.subscribe();
        tokio::time::timeout(timeout, rx.wait_for(|r| *r))
            .await
            .is_ok_and(|r| r.is_ok())
    }

    /// Stop: close the relay connection, finish the payload being acted on,
    /// and stop. Running runtime turns are not waited for; their tasks are
    /// reconciled on the next start.
    // `mut` for the control socket.
    #[cfg_attr(not(any(unix, windows)), allow(unused_mut))]
    pub async fn shutdown(mut self) {
        // The control socket first (within 1 s): nothing new is queued
        // while the rest winds down, and its files go while the lock is
        // held.
        #[cfg(any(unix, windows))]
        if let Some(c) = self.control.take() {
            c.shutdown().await;
        }
        self.shared.stop.send_replace(true);
        for t in self.tasks {
            let _ = tokio::time::timeout(Duration::from_secs(10), t).await;
        }
        // A pairing sees the stop and withdraws: let it tell the relay.
        self.shared.pair_wait_end().await;
        // Stop jobs get the same grace; one still running is finished by
        // the next start (its task stays `cancel_pending`).
        self.shared
            .orch
            .join_stop_jobs(Duration::from_secs(10))
            .await;
        // Revocation jobs too: never aborted, the revocation stays pending
        // and the next start finishes it.
        self.shared
            .orch
            .join_revocation_jobs(Duration::from_secs(10))
            .await;
        self.shared.orch.abort_drivers();
        // Stopping to start again for the skills: the cards still in the
        // inbox keep their Mode 2 keys for the next run in this process.
        if *self.shared.reload_exit.borrow() {
            let keys = std::mem::take(
                &mut *self
                    .shared
                    .held_keys
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            owner_skills_ops::carry_keys(&self.shared.data_dir, keys);
        }
        self.shared.stop_copies_measure().await;
        // The runtime's copies stop with the connector (Hermes: every
        // copy's gateway).
        if let Some(c) = &self.shared.copies {
            c.shutdown().await;
        }
    }

    /// Stop at once, as if the process died: nothing is cleaned up, sent
    /// or flushed. The stores keep what was committed. Returns once the
    /// daemon's tasks are gone (for tests that start a new daemon on the
    /// same directory).
    #[doc(hidden)]
    #[cfg_attr(not(any(unix, windows)), allow(unused_mut))]
    pub async fn kill(mut self) {
        // The control socket's task is aborted; its files stay, as at a
        // crash.
        #[cfg(any(unix, windows))]
        drop(self.control.take());
        for t in &self.tasks {
            t.abort();
        }
        self.shared.orch.abort_drivers();
        self.shared.stop_copies_measure().await;
        for t in self.tasks {
            let _ = t.await;
        }
        // A process death ends the jobs too; what they had not done stays
        // pending in the store. Not before the command loop's guard has
        // dropped: awaiting the tasks above only means the loop's abort was
        // called (the supervisor holds the loop), not that its future is
        // dropped yet. The guard's drop aborts the waiters of deferred
        // results, and a waiter still alive when its job's sender is
        // dropped would write an "outcome unknown" result into a row that a
        // real death leaves unfinished. The guard clears the counters last,
        // so "cleared" means "its waiters are aborted".
        let guard_dropped = tokio::time::Instant::now() + Duration::from_secs(5);
        while self
            .shared
            .command_counters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
            && tokio::time::Instant::now() < guard_dropped
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        self.shared.orch.abort_jobs();
        // Aborted helpers (drivers, the commands-alive timer) are dropped
        // a moment later, and with them the last handles on the stores and
        // audit locks; a process death would release those at once.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while (Arc::strong_count(&self.shared) > 1 || self.shared.orch.handles() > 1)
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (shared, orch) = (Arc::strong_count(&self.shared), self.shared.orch.handles());
        if shared > 1 || orch > 1 {
            // A handle outlived the daemon: the next one on this directory
            // would run beside it.
            batonly_core::elog!(
                "batonly-connector: kill: handles still held (shared {shared}, orchestrator {orch})"
            );
        }
    }
}

/// [`config::kept_starter_from_live`], its refusal as a [`DaemonError`].
fn kept_starter_from_live(
    spec: &GrantSpec,
    previous: Option<&Grant>,
) -> Result<GrantSpec, DaemonError> {
    config::kept_starter_from_live(spec, previous).map_err(|r| DaemonError::Starter {
        code: r.code,
        message: r.message,
    })
}

/// What an issue attempt did with the `grant/<peer>` pointer, for its undo.
enum PointerBefore {
    /// It failed before reading or writing the pointer: whatever it names
    /// is not this attempt's to touch (a revision keeps the grant ID).
    Untouched,
    /// The pointer as read before the store wrote it.
    Read(Option<String>),
}

impl Shared {
    /// `connector.stop`: end the process as SIGTERM does. The stop starts
    /// a moment after the answer is made, so the caller still gets it.
    fn request_stop(&self) -> Value {
        let tx = self.stop_exit.clone();
        tokio::spawn(async move {
            tokio::time::sleep(STOP_ANSWER_GRACE).await;
            tx.send_replace(true);
        });
        json!({"ok": true, "stopping": true})
    }

    fn now(&self) -> Timestamp {
        self.sealer.clock.now()
    }

    /// Extend the life of every cancel mark whose `SendMessage` is still
    /// unfinished in the inbox (queued, or being handled): the mark would
    /// lapse after [`CANCEL_PENDING_MS`] and the cancel with it, however
    /// long the message waits (#289). Called just before each row is dispatched.
    fn renew_cancel_marks(&self, rows: &[InboxRow]) {
        renew_marks_in(&self.sealer.wire, rows, self.now().unix_millis());
    }

    /// The refusal of anything that would send to `peer`, whose pinned
    /// encryption key can't be used ([`Sealer::key_invalid`]).
    fn key_invalid_error(&self, peer: &DeviceId) -> DaemonError {
        let name = self.sealer.peer(peer).and_then(|r| r.name);
        DaemonError::Peer(key_invalid_text(name.as_deref(), peer))
    }

    /// Re-read the peer files first when `peer` has no pin here or its
    /// pinned key can't be used: a pairing again (or a usable newer key)
    /// written since the last tick counts at once, before a refusal.
    fn reload_peers_for(&self, peer: &DeviceId) {
        if self.sealer.peer(peer).is_none_or(|r| r.enc_key_invalid()) {
            self.reload_peers();
        }
    }

    fn stopped(&self) -> bool {
        *self.stop.borrow()
    }

    /// Re-read the peer files: newly paired peers are imported, and changed
    /// keys picked up. A pin forgotten whose file could not be deleted is
    /// left out ([`peers::forgotten_on_disk`]). Returns how many peer files
    /// could not be read. A new pairing also has the identity read again
    /// on the next tick: `batonly pair` may have rotated the encryption
    /// key, which the devices paired before are then sent (#446,
    /// `enc_key`). Not here: callers reload under other locks, and the key
    /// store (an OS key store, say) can be slow.
    fn reload_peers(&self) -> usize {
        let (unread, imported) = self.reload_peer_files();
        if imported {
            self.keys_due
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        unread
    }

    /// [`Self::reload_peers`]' reading: how many peer files could not be
    /// read, and whether a new peer was imported.
    fn reload_peer_files(&self) -> (usize, bool) {
        let _files = self
            .peer_files
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (mut stored, warnings) = self.sealer.dir.load_peers();
        stored.retain(|p| !peers::forgotten_on_disk(&self.sealer.wire, p));
        let now = self.now();
        let known = self.sealer.peer_ids();
        let read: Vec<DeviceId> = stored.iter().map(|p| p.record.device_id.clone()).collect();
        // A mark is one only with its confirmation ([`own_device`]).
        for p in &mut stored {
            let before = self.sealer.peer(&p.record.device_id).map(|r| r.own_device);
            self.sealer.check_mark(p, before);
        }
        let mut failed = Vec::new();
        let mut imported = false;
        for p in &stored {
            if !known.contains(&p.record.device_id) {
                let mut r = self
                    .receiver
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Err(e) = self.sealer.wire.import_peer(
                    &mut r,
                    &p.record.device_id,
                    p.last_seq_sent,
                    p.last_seq_received,
                    &p.seen,
                    now,
                ) {
                    // Not usable until imported; retried on the next reload.
                    batonly_core::elog!("batonly-connector: importing a new peer: {e}");
                    failed.push(p.record.device_id.clone());
                } else {
                    imported = true;
                }
            }
        }
        let mut peers = self
            .sealer
            .peers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for p in stored {
            if !failed.contains(&p.record.device_id) {
                peers.insert(p.record.device_id.clone(), p.record);
            }
        }
        // A loaded pin whose file was not read this time keeps what it
        // had, except its own-device standing (`own_device`).
        let unread = peers.keys().filter(|id| !read.contains(id)).cloned();
        *self
            .sealer
            .unread
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = unread.collect();
        (warnings.len(), imported)
    }

    /// [`Self::reload_peers`], at most every [`RELOAD_EVERY`]: an unknown
    /// sender must not make every envelope rescan the folder.
    fn reload_peers_for_unknown(&self) {
        {
            let mut last = self
                .last_reload
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if last.is_some_and(|t| t.elapsed() < RELOAD_EVERY) {
                return;
            }
            *last = Some(std::time::Instant::now());
        }
        self.reload_peers();
    }

    /// The relay to use: the configured one, else the paired peers'.
    fn relay_url(&self) -> Option<String> {
        if let Some(u) = &self.relay_url {
            return Some(u.clone());
        }
        let peers = self
            .sealer
            .peers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut v: Vec<&PeerRecord> = peers.values().collect();
        v.sort_by_key(|r| r.paired_at);
        v.first().map(|r| r.relay.clone())
    }

    /// The relay to dial: [`Self::relay_url`], else the relay of an
    /// unpairing whose sealed `pair.remove` is still waiting to go, so the
    /// peer is told after B's last pair is gone (#944).
    fn relay_url_to_dial(&self) -> Option<String> {
        self.relay_url()
            .or_else(|| self.relay_of_waiting_unpairing())
            // An owner whose first invite link is kept, with nobody paired
            // yet: the link's relay, so it is opened and answered (C12).
            .or_else(|| self.invites.relay())
    }

    /// Tests: panics once when a test asked for a panic in the next receive.
    #[cfg(any(test, feature = "test-util"))]
    fn panic_receive_for_tests(&self) {
        if let Some(f) = &self.faults
            && f.take_receive_panic()
        {
            panic!("injected receive panic");
        }
    }

    #[cfg(not(any(test, feature = "test-util")))]
    #[allow(clippy::unused_self)]
    fn panic_receive_for_tests(&self) {}

    /// Runs the test gate between a receive's open and its commit.
    #[cfg(any(test, feature = "test-util"))]
    fn pause_for_tests(&self) {
        let gate = self
            .receive_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(g) = gate {
            g();
        }
    }

    #[cfg(not(any(test, feature = "test-util")))]
    #[allow(clippy::unused_self)]
    fn pause_for_tests(&self) {}

    /// Whether `from` is paired under the pairing a receive opened its
    /// envelope under (#597).
    fn still_this_pairing(&self, from: &DeviceId, at_open: Option<(Timestamp, u64)>) -> bool {
        let now = self
            .sealer
            .peers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pairing(from);
        pairing_unchanged(at_open, now)
    }

    /// An `invite.request` opened from a device not admitted, already
    /// committed to `next`: kept for admission ([`Self::queue_invite_request`]),
    /// durable before the ack (the queue row, then the seen set).
    fn keep_invite_request(
        &self,
        o: &envelope::Opened,
        next: &ReceiverState,
        recv: &mut ReceiverState,
    ) -> ReceiveOutcome {
        debug_assert!(batonly_core::pairing::invite::opens_from_not_admitted(
            &o.payload.kind
        ));
        if let Err(e) =
            self.queue_invite_request(o.header.id.as_str(), &o.header.from, &o.payload.body)
        {
            batonly_core::elog!("batonly-connector: could not keep an invite.request: {e}");
            return ReceiveOutcome::StoreFailed;
        }
        if let Err(e) = self.sealer.wire.save_receiver(next) {
            batonly_core::elog!("batonly-connector: could not store an envelope: {e}");
            return ReceiveOutcome::StoreFailed;
        }
        *recv = next.clone();
        ReceiveOutcome::Accepted
    }

    /// Reload the peer files for a sender not in memory (one paired while
    /// the daemon runs is only in the files yet); then whether it is still
    /// unknown while an invite record could answer it, so its
    /// `invite.request` (and nothing else) is opened (invite.md § Not
    /// admitted, C13).
    fn unknown_sender_while_invites_kept(&self, env: &Value, now: Timestamp) -> bool {
        let Some(from) = env
            .pointer("/h/from")
            .and_then(Value::as_str)
            .and_then(|f| f.parse::<DeviceId>().ok())
        else {
            return false;
        };
        if self.sealer.peer(&from).is_some() {
            return false;
        }
        self.reload_peers_for_unknown();
        self.sealer.peer(&from).is_none() && self.holds_invites(now)
    }

    /// Receiving steps 1 to 11 for one delivered envelope.
    fn receive(&self, env: &Value) -> ReceiveOutcome {
        let Ok(bytes) = serde_json::to_vec(env) else {
            return ReceiveOutcome::Dropped(ErrorCode::Malformed);
        };
        let now = self.now();
        let invites_kept = self.unknown_sender_while_invites_kept(env, now);
        let provisional =
            move |_: &DeviceId| batonly_core::pairing::invite::owner_provisional(invites_kept);
        let mut recv = self
            .receiver
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pairing_at_open: Option<(Timestamp, u64)>;
        let opened = {
            let id = self.sealer.keys.ring();
            let peers = self
                .sealer
                .peers
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let me = id.device.device_id();
            let is_paired = |d: &DeviceId| peers.contains_key(d);
            // The pairing the envelope is opened under (compared again at the
            // commit: a replacement pairing is not this one).
            pairing_at_open = pairing_of_sender(env, |d| peers.pairing(d));
            let cx = envelope::OpenContext {
                me: &me,
                keys: &id.enc_keys,
                is_paired: &is_paired,
                // Six-word pairing runs in its own session (`batonly pair`),
                // not here; an invite link's request is opened here (C13).
                provisional: &provisional,
                state: &recv,
                now,
            };
            envelope::open(&bytes, &cx)
        };
        match opened {
            Ok(o) => {
                // Every type is committed and acked, also those the
                // connector never acts on (they are logged and ignored when
                // dispatched): an unacked delivery holds a slot of the
                // relay's push window, and 32 of them stop all delivery.
                // One role per data directory means nothing here is meant
                // for another program; `pair.*` included, since pairing runs
                // on its own connection while the connector is off the relay.
                let mut next = recv.clone();
                match next.commit(&o, now) {
                    Ok(_) => {}
                    Err(batonly_core::envelope::CommitError::Replay) => {
                        return ReceiveOutcome::Dropped(ErrorCode::Replay);
                    }
                    Err(e) => {
                        batonly_core::elog!(
                            "batonly-connector: dropped an envelope from {}: {e}",
                            o.header.from
                        );
                        return ReceiveOutcome::Dropped(ErrorCode::Replay);
                    }
                }
                // From a device not admitted: queued for admission.
                if o.via_pairing {
                    return self.keep_invite_request(&o, &next, &mut recv);
                }
                // A's Mode 2 key never reaches the disk.
                let mut o = o;
                // When a `pair.remove` was sealed, for the check against the
                // pin's pairing time when it is acted on (`peers`). Local
                // only: the stored body is never sent anywhere.
                if o.payload.kind == "pair.remove" {
                    o.payload
                        .body
                        .insert(peers::SEALED_AT_MS.into(), json!(o.header.ts));
                }
                if let Some(k) = crate::mode2::take_api_key(&o.payload.kind, &mut o.payload.body) {
                    self.held_keys
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(o.header.id.as_str().to_owned(), k);
                }
                // Nor A's Mode 3 stream secret (mode3.md § 2.2).
                let held_secret = self.hold_stream_secret(&mut o);
                // Tests: a panic after the key and the secret are held.
                self.panic_receive_for_tests();
                // The pairing is checked again inside the commit, under the
                // store's lock, with the unpair's wire erase (#597).
                let from = o.header.from.clone();
                self.pause_for_tests();
                match self.sealer.wire.commit_inbound_if(&next, &o, now, &|| {
                    self.still_this_pairing(&from, pairing_at_open)
                }) {
                    Ok(None) => {
                        self.drop_held(o.header.id.as_str(), held_secret);
                        refused_at_commit(self.sealer.peer(&from).is_some())
                    }
                    Ok(Some(_)) => {
                        *recv = next;
                        drop(recv);
                        self.inbox.notify_one();
                        self.peer_heard(&o.header.from);
                        ReceiveOutcome::Accepted
                    }
                    Err(e) => {
                        batonly_core::elog!("batonly-connector: could not store an envelope: {e}");
                        self.drop_held(o.header.id.as_str(), held_secret);
                        ReceiveOutcome::StoreFailed
                    }
                }
            }
            Err(r) => {
                drop(recv);
                if r.should_reply()
                    && let Some(h) = &r.header
                {
                    self.reply_error(&h.from, h.id.as_str(), r.code, &r.detail);
                }
                log_not_admitted(invites_kept, &r);
                ReceiveOutcome::Dropped(r.code)
            }
        }
    }

    /// `peer` sent an envelope this device accepted. If it is refusing,
    /// its next try comes now, at most once per [`refusals::PROBE_EVERY`],
    /// and the push loop is woken; its refusals, and so its caps, stay
    /// until it takes an envelope (pairing-NEW-1).
    fn peer_heard(&self, peer: &DeviceId) {
        if self
            .sealer
            .refusals
            .heard(peer.as_str(), std::time::Instant::now())
        {
            self.sealer.notify.notify_one();
        }
    }

    /// `peer` took an envelope: its refusals and its wait end, and the
    /// state lost meanwhile goes to it again ([`Self::resend_state`]).
    fn peer_took(&self, peer: &DeviceId) {
        if let Some((since, causes)) = self.sealer.refusals.cleared(peer.as_str()) {
            batonly_core::elog!(
                "batonly-connector: {peer} takes envelopes again (refused with {} since {since})",
                causes.join(", ")
            );
            self.sealer.notify.notify_one();
        }
        self.rotation_new_id_took(peer);
        self.resend_state(peer);
    }

    /// If state-carrying payloads for `peer` were dropped
    /// ([`Sealer::note_lost_state`]), send it the current state of what was
    /// lost, at most once per [`refusals::REACT_EVERY`] (otherwise it stays
    /// noted for a later try): a lost `grant.issue` or `grant.revoke`, its
    /// current grant (`grant.issue`, or `grant.revoke` with the lost
    /// revocation's reason); a lost `card.update`, its cards; a lost
    /// `identity.update`, this device's key statement. Each goes through
    /// the sealer as usual, so one dropped again is noted again; one that
    /// could not be sealed for now is noted again too. The note stays when
    /// the grant can't be read, and is tried again; otherwise it stays
    /// until everything was tried, then becomes what is noted again, or
    /// goes, in one step ([`Resend::finish`]).
    ///
    /// Called when the peer takes an envelope, and from the tick for a
    /// peer nothing is held back for ([`Self::resend_lost_state`]).
    fn resend_state(&self, peer: &DeviceId) {
        // Registered first, so whatever is noted from here on is kept for
        // the note this resend leaves; an early return leaves the note.
        let Some(resend) = self.sealer.begin_resend(peer.as_str()) else {
            return;
        };
        let key = format!("{RESEND}{peer}");
        let Ok(Some(v)) = self.sealer.wire.meta(&key) else {
            return;
        };
        // Before anything goes: a grant that can't be read now is not
        // taken for no grant.
        let Ok(grant) = self.grant_to_resend(peer) else {
            return;
        };
        if !self.sealer.reactions.once_per(
            peer.as_str(),
            "resend",
            refusals::REACT_EVERY,
            std::time::Instant::now(),
        ) {
            return;
        }
        let lost = LostState::parse(&v);
        batonly_core::elog!(
            "batonly-connector: sending {peer} again what was dropped while it was away ({})",
            lost.kinds.join(", ")
        );
        // Not sealed for now (a store or sealing fault that may pass): it
        // stays noted. One the sealer dropped is noted by the sealer; one
        // that can never go (not paired, an unusable key) is not.
        let again = |kind: &str, reason: Option<&str>, e: &SendError| {
            batonly_core::elog!("batonly-connector: {kind} to {peer}: {e:?}");
            if matches!(e, SendError::Other(_)) {
                self.sealer.note_lost_state(peer.as_str(), kind, reason);
            }
        };
        if lost.lost("grant.issue") || lost.lost("grant.revoke") {
            match &grant {
                Some(g) if g.status == GrantStatus::Active => {
                    // Sealed, it clears a reason noted meanwhile for a newer
                    // revocation (as before); that revocation stays noted.
                    let mut body = Map::new();
                    body.insert("grant".into(), g.to_value());
                    if let Err(e) = self
                        .sealer
                        .send(peer, None, "grant.issue", body, Cause::Own)
                    {
                        again("grant.issue", None, &e);
                    }
                }
                // A revoked revision the old device key signed never goes
                // out under the new ID (#279): A forgets the old key's grant
                // itself.
                Some(g) if g.provider != self.signing_device() => {
                    batonly_core::elog!(
                        "batonly-connector: not sending {peer} grant {} again: it was signed by a device key this device no longer holds",
                        g.grant_id
                    );
                }
                Some(g) => {
                    let reason = lost.reason.clone().unwrap_or_default();
                    let mut body = Map::new();
                    body.insert("grant".into(), g.to_value());
                    body.insert("reason".into(), json!(reason));
                    if let Err(e) = self
                        .sealer
                        .send(peer, None, "grant.revoke", body, Cause::Own)
                    {
                        again("grant.revoke", Some(&reason), &e);
                    }
                }
                None => {}
            }
        }
        if lost.lost("card.update")
            && grant
                .as_ref()
                .is_some_and(|g| g.status == GrantStatus::Active)
            && let Err(e) = self.send_cards(peer, Cause::Own, &[])
        {
            batonly_core::elog!("batonly-connector: card.update to {peer}: {e}");
            // A store or sealing fault, which may pass.
            if matches!(
                e,
                DaemonError::Setup(_) | DaemonError::Wire(_) | DaemonError::Orchestrator(_)
            ) {
                self.sealer
                    .note_lost_state(peer.as_str(), "card.update", None);
            }
        }
        // Recorded as sent, as an announcement is (#446).
        if lost.lost("identity.update")
            && !self.sealer.key_invalid(peer)
            && let Err(e) = self.sealer.send_enc_key(peer, false)
        {
            again("identity.update", None, &e);
        }
        resend.finish();
    }

    /// `peer`'s grant for [`Self::resend_state`]: `None` when it has
    /// none, or one whose stored row does not parse, which can't be sent.
    /// An error when the store can't be read now, so nothing is decided;
    /// logged at most once per [`refusals::REACT_EVERY`] per peer.
    fn grant_to_resend(&self, peer: &DeviceId) -> Result<Option<Grant>, DaemonError> {
        match self.current_grant(peer) {
            Ok(g) => Ok(g.ok().flatten()),
            Err(e) => {
                if self.sealer.reactions.once_per(
                    peer.as_str(),
                    "resend unread",
                    refusals::REACT_EVERY,
                    std::time::Instant::now(),
                ) {
                    batonly_core::elog!(
                        "batonly-connector: {peer}: its grant can't be read ({e}); what was dropped while it was away goes again later"
                    );
                }
                Err(e)
            }
        }
    }

    /// The tick's part of [`Self::resend_state`]: lost state goes again to
    /// every paired peer nothing is held back for. One the relay still
    /// refuses waits for an envelope it takes (`peer_took`); but once
    /// nothing waits for it any more its refusals are forgotten, no
    /// envelope is left for it to take, and only this sends its state
    /// again.
    fn resend_lost_state(&self) {
        let Ok(noted) = self.sealer.wire.meta_prefixed(RESEND) else {
            return;
        };
        for (key, _) in noted {
            let Ok(peer) = key[RESEND.len()..].parse::<DeviceId>() else {
                let _ = self.sealer.forget_lost_state(&key[RESEND.len()..]);
                continue;
            };
            // Not loaded: forgotten peers lose their note when they are
            // forgotten; a pin that can't be read keeps it.
            if self.sealer.peer(&peer).is_none()
                || self.sealer.refusals.refusing(peer.as_str()).is_some()
            {
                continue;
            }
            self.resend_state(&peer);
        }
    }

    /// Forgets what was held for an envelope that could not be stored: its
    /// Mode 2 key (audit M2-13) and, when `secret`, its stream secret. A
    /// re-delivery brings them again.
    fn drop_held(&self, id: &str, secret: bool) {
        self.held_keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);
        if secret {
            self.held_secrets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take(id, std::time::Instant::now());
        }
    }

    /// Takes a `tunnel.offer`'s `stream_secret` out of the payload before it
    /// is stored, holding it in memory only when the payload will be acted
    /// on. Returns whether one is held.
    fn hold_stream_secret(&self, o: &mut batonly_core::envelope::Opened) -> bool {
        let secret = crate::mode3::record::take_stream_secret(&o.payload.kind, &mut o.payload.body);
        match secret {
            Some(k) if self.act_on_inbox => {
                self.held_secrets
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(
                        o.header.id.as_str().to_owned(),
                        k,
                        std::time::Instant::now(),
                    );
                true
            }
            _ => false,
        }
    }

    /// `envelope.error` to an authenticated, paired sender; on
    /// `stale_key` also this device's current key (`identity.update`).
    fn reply_error(&self, to: &DeviceId, reference: &str, code: ErrorCode, detail: &str) {
        let mut body = Map::new();
        body.insert("ref".into(), json!(reference));
        body.insert("code".into(), json!(code.as_str()));
        body.insert("detail".into(), json!(detail));
        let _ = self
            .sealer
            .send(to, None, "envelope.error", body, Cause::Reaction(None));
        if code == ErrorCode::StaleKey {
            let st = self
                .sealer
                .keys
                .ring()
                .enc_keys
                .current_statement()
                .to_value();
            let mut body = Map::new();
            body.insert("enc_key".into(), st);
            // In reaction to the peer: out of its budget, at most once in a
            // while (pairing-NEW-1).
            let _ = self
                .sealer
                .send(to, None, "identity.update", body, Cause::Reaction(None));
        }
    }

    /// A `tunnel.*` message. Own-device pairs only, checked first
    /// (mode3.md § 2.2): from a pair this device does not hold as
    /// own-device it is dropped and logged, and nothing is sealed in
    /// answer. The stream secret held for an offer is taken either way,
    /// and dropped then.
    async fn on_tunnel(
        &self,
        peer: &DeviceId,
        kind: &str,
        envelope_id: &str,
        body: &Map<String, Value>,
    ) {
        let secret = (kind == "tunnel.offer")
            .then(|| {
                self.held_secrets
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take(envelope_id, std::time::Instant::now())
            })
            .flatten();
        if !self.holds_own_device(peer) {
            self.log_tunnel_dropped(kind, peer);
        } else if kind == "tunnel.offer" {
            self.tunnel_offer(peer, body, secret);
        } else {
            self.tunnel_close(peer, body).await;
        }
    }

    /// A's `tunnel.offer` (mode3.md § 7.2 step 3). A refused offer is
    /// logged and ignored; the start window decides (§ 6). The log never
    /// carries the body.
    fn tunnel_offer(
        &self,
        peer: &DeviceId,
        body: &Map<String, Value>,
        secret: Option<batonly_core::mode3::StreamSecret>,
    ) {
        use crate::mode3::record::OfferOutcome;
        match self.mode3.on_offer(peer, body, secret, self.now()) {
            OfferOutcome::Accepted { attempt, task_id } => batonly_core::elog!(
                "batonly-connector: Mode 3 task {task_id}: offer accepted for attempt {attempt}"
            ),
            OfferOutcome::Duplicate { attempt } => batonly_core::elog!(
                "batonly-connector: Mode 3 attempt {attempt}: the same offer again; ignored"
            ),
            OfferOutcome::Refused(why) => {
                batonly_core::elog!("batonly-connector: ignored a tunnel.offer from {peer}: {why}");
            }
        }
    }

    /// A's `tunnel.close` (mode3.md § 7.6). The attempt host stops the turn,
    /// fails the task (`FAILED`, `sandbox_unavailable`) and tears the
    /// attempt down. With no host installed only the tunnel's own resources
    /// are torn down (no Mode 3 task runs then).
    async fn tunnel_close(&self, peer: &DeviceId, body: &Map<String, Value>) {
        use crate::mode3::record::CloseOutcome;
        match self.mode3.on_close(peer, body) {
            CloseOutcome::Closed {
                attempt,
                task_id,
                reason,
            } => {
                batonly_core::elog!(
                    "batonly-connector: Mode 3 task {task_id}: A closed the tunnel ({reason})"
                );
                if self
                    .orch
                    .mode3_peer_closed(attempt.as_str(), &task_id, reason)
                    .await
                {
                    return;
                }
                let end = crate::mode3::record::TunnelEnd::ClosedByPeer(reason);
                if let Err(e) = self.mode3.teardown(&attempt, &end, self.now()) {
                    batonly_core::elog!("batonly-connector: Mode 3 attempt {attempt}: {e}");
                }
            }
            CloseOutcome::Refused(why) => {
                batonly_core::elog!("batonly-connector: ignored a tunnel.close from {peer}: {why}");
            }
        }
    }

    /// The Mode 3 orphan sweep (mode3.md § 7.6). With the attempt host
    /// installed, it ends the tasks of `start_timeout` attempts `FAILED`,
    /// `sandbox_unavailable`; without one there are no such tasks and only
    /// the records are swept. `startup`: the clean-up of a previous
    /// process's leftovers (before any task runs).
    async fn mode3_sweep(&self, startup: bool) {
        use batonly_core::mode3::CloseReason;
        let handled = if startup {
            self.orch.mode3_startup().await
        } else {
            self.orch.mode3_sweep().await
        };
        if handled {
            return;
        }
        let r = self.mode3.sweep(self.now());
        for s in &r.ended {
            batonly_core::elog!(
                "batonly-connector: Mode 3 sweep ended attempt {} of task {} ({})",
                s.attempt,
                s.task_id,
                s.reason.map_or("request never sent", CloseReason::as_str)
            );
        }
        for e in &r.errors {
            batonly_core::elog!("batonly-connector: Mode 3 sweep: {e}");
        }
    }

    /// Act on one committed payload. `admitted`: what the reaction budget
    /// said when the row was first seen ([`inbox::Seen`]); `None` asks it
    /// now (a row that was never seen by the dispatcher).
    #[allow(clippy::too_many_lines)]
    async fn dispatch(&self, row: InboxRow, admitted: Option<Admission>) {
        #[cfg(any(test, feature = "test-util"))]
        self.fault_dispatch(&row.kind);
        let InboxRow {
            envelope_id,
            peer,
            kind,
            mut body,
            ..
        } = row;
        let held = self
            .held_keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&envelope_id);
        // Also guard daemons constructed directly with a boxed adapter.
        // Saved grants and replayed rows must not pass friend input to it.
        if setup::BOX_SHARING_PAUSED
            && self.runtime_kind == "boxed"
            && matches!(kind.as_str(), "a2a.request" | "credential.provide")
        {
            return;
        }
        crate::mode2::restore_api_key(&kind, &mut body, held);
        // After a key change of this device: the first envelope from a
        // requester shows that it applied it (#279).
        self.rotation_peer_spoke(&peer);
        match kind.as_str() {
            "a2a.request" => {
                // Counted before anything is done for it: a request over
                // the budget, or whose answer could not go, is not acted on
                // (pairing-NEW-1).
                let method = body
                    .get("rpc")
                    .and_then(|r| r.get("method"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                // A card passed (a committed `SendMessage`, whatever its
                // outcome): the invite link its sender holds is spent.
                if method.as_deref() == Some("SendMessage") {
                    self.invite_card_passed(&peer);
                }
                match admitted.unwrap_or_else(|| {
                    self.sealer
                        .admit_request(&peer, &envelope_id, &kind, method.as_deref())
                }) {
                    Admission::Act => {}
                    Admission::OverBudget => {
                        self.sealer.answer_busy(&peer, &envelope_id, &body);
                        return;
                    }
                    Admission::NotServed => return,
                }
                let value = Value::Object(body);
                if let Ok(req) = serde_json::from_value::<A2aRequest>(value.clone()) {
                    self.handle_a2a(&peer, &envelope_id, req).await;
                } else {
                    self.answer_malformed(&peer, &envelope_id, &value);
                }
            }
            "card.list" => {
                // Too soon: ignored, and logged once per slot.
                let too_soon = self
                    .card_lists
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get_mut(&peer)
                    .filter(|(t, _)| t.elapsed() < CARD_LIST_EVERY)
                    .map(|(_, logged)| !std::mem::replace(logged, true));
                if let Some(log) = too_soon {
                    if log {
                        batonly_core::elog!(
                            "batonly-connector: card.list from {peer} too soon; ignored (logged once per 10 s)"
                        );
                    }
                    return;
                }
                // The slot is taken whatever came of it (no grant, a key
                // that can't be used, a store error), except a drop for the
                // budget, which leaves the next card.list due (#572).
                let sent = self.send_cards(&peer, Cause::Reaction(Some(&envelope_id)), &[]);
                if !matches!(sent, Ok(false)) {
                    self.card_lists
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(peer.clone(), (std::time::Instant::now(), false));
                }
                if let Err(e) = sent {
                    batonly_core::elog!("batonly-connector: card.list from {peer}: {e}");
                }
            }
            "peer.pong" => {}
            "peer.ping" => {
                let _ = self.sealer.send(
                    &peer,
                    None,
                    "peer.pong",
                    Map::new(),
                    Cause::Reaction(Some(&envelope_id)),
                );
            }
            "identity.update" => self.identity_update(&peer, &body).await,
            "pair.remove" => self.pair_remove(&peer, &body).await,
            // The holder of an invite link asking on it again (row 4): it is
            // paired, so it came through the inbox; answered with the rest.
            batonly_core::pairing::invite::kind::REQUEST => {
                if let Err(e) = self.queue_invite_request(&envelope_id, &peer, &body) {
                    batonly_core::elog!("batonly-connector: invite.request from {peer}: {e}");
                }
            }
            "credential.provide" => {
                // Counted before the key is looked at, as a request is: a
                // key taken can draw a release of the one it replaces.
                let admission = admitted
                    .unwrap_or_else(|| self.sealer.admit_request(&peer, &envelope_id, &kind, None));
                if admission == Admission::Act {
                    self.credential_provide(&peer, &envelope_id, &body).await;
                }
            }
            "tunnel.offer" | "tunnel.close" => {
                self.on_tunnel(&peer, &kind, &envelope_id, &body).await;
            }
            batonly_core::pairing::kind::VERIFY_REQUEST
            | batonly_core::pairing::kind::VERIFY_NONCE
            | batonly_core::pairing::kind::VERIFY_REVEAL
            | batonly_core::pairing::kind::VERIFY_RESULT => {
                self.on_reverify(&peer, &kind, &body).await;
            }
            "envelope.error" => {
                batonly_core::elog!("{}", envelope_error_line(&peer, &body));
                // Sealed to a key it no longer holds: sealed again once its
                // new key is pinned (#446, `stale`).
                if body.get("code").and_then(Value::as_str) == Some(ErrorCode::StaleKey.as_str()) {
                    self.on_stale_key(&peer, &body);
                }
            }
            // Types the connector never acts on (A-bound ones sent here by
            // mistake, unpairing): committed and acked, logged.
            other => batonly_core::elog!("batonly-connector: ignored {other} from {peer}"),
        }
    }

    /// The JSON-RPC error that answers an `a2a.request` (`value`, in
    /// envelope `envelope_id`) that does not parse.
    fn answer_malformed(&self, peer: &DeviceId, envelope_id: &str, value: &Value) {
        // Echoed only when short, as in every small error answer.
        let id = echoed_id(value.pointer("/rpc/id"));
        let resp = JsonRpcResponse::err(id, codes::INVALID_REQUEST, "malformed a2a.request", None);
        let mut b = Map::new();
        b.insert("rpc".into(), json!(resp));
        let _ = self
            .sealer
            .send(peer, None, "a2a.response", b, Cause::Answer(envelope_id));
    }

    /// One `a2a.request`. A by-`messageId` `CancelTask` that finds no task
    /// (its `SendMessage` was overtaken after a reconnect) is remembered
    /// for [`CANCEL_PENDING_MS`] by the orchestrator, under its admission
    /// lock ([`crate::orchestrator::CancelMarks`]), and applied when that
    /// `SendMessage` is admitted. A `CancelTask` that cancels a task
    /// returns once the task is marked: its stop job answers A.
    async fn handle_a2a(&self, peer: &DeviceId, envelope_id: &str, req: A2aRequest) {
        let method = req.rpc.method.clone();
        // A remembered cancel for this SendMessage is read by admission,
        // which stores the task already CANCELED, never starting it on the
        // runtime. The remembered row is deleted only after the
        // SendMessage was handled: the task is then stored already
        // CANCELED (one insert), so a crash in between replays the payload
        // against the row and finds the task by messageId (#110 R1).
        let remembered = (method == "SendMessage")
            .then(|| {
                req.rpc
                    .params
                    .pointer("/message/messageId")
                    .and_then(Value::as_str)
                    .map(|mid| format!("{CANCEL_PENDING}{peer}/{mid}"))
            })
            .flatten()
            .filter(|key| matches!(self.sealer.wire.meta(key), Ok(Some(_))));
        let _ = self
            .orch
            .handle_request_detached(peer, Some(envelope_id), req)
            .await;
        if let Some(key) = remembered {
            let _ = self.sealer.wire.delete_meta(&key);
        }
    }

    /// A's `credential.provide` (usage.md § Mode 2 credential). The key is
    /// never logged.
    async fn credential_provide(
        &self,
        peer: &DeviceId,
        envelope_id: &str,
        body: &Map<String, Value>,
    ) {
        let Some(c) = body
            .get("credential")
            .cloned()
            .and_then(|c| serde_json::from_value::<batonly_core::a2a::Credential>(c).ok())
        else {
            batonly_core::elog!("batonly-connector: malformed credential.provide from {peer}");
            return;
        };
        let task_id = body.get("task_id").and_then(Value::as_str);
        let message_id = body.get("message_id").and_then(Value::as_str);
        if let Err(e) = self
            .orch
            .credential_provide(peer, task_id, message_id, c, Some(envelope_id))
            .await
        {
            batonly_core::elog!("batonly-connector: credential.provide from {peer}: {e}");
        }
    }

    async fn identity_update(&self, peer: &DeviceId, body: &Map<String, Value>) {
        // Exactly one of `enc_key` (routine) and `rotate` (device key).
        let st = match (body.get("enc_key"), body.get("rotate")) {
            (Some(st), None) => st,
            (None, Some(r)) => return self.rotate_peer(peer, r).await,
            _ => {
                batonly_core::elog!(
                    "batonly-connector: malformed identity.update from {peer}; ignored"
                );
                return;
            }
        };
        if self.pin_peer_key(peer, st) {
            // What it refused for a stale key goes again to the new key
            // (#446).
            self.settle_stale(Some(peer));
        }
    }

    /// Pin `peer`'s newer encryption key statement `st`. Returns whether
    /// the pin changed.
    fn pin_peer_key(&self, peer: &DeviceId, st: &Value) -> bool {
        // Serialised with re-verification record changes, reloads and
        // forgetting a peer.
        let _files = self
            .peer_files
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Only for a peer still loaded: one forgotten since its envelope
        // was opened (its file maybe left behind, `forgetting/`) is not
        // brought back, on disk or in memory.
        if self.sealer.peer(peer).is_none() {
            batonly_core::elog!(
                "batonly-connector: identity.update from {peer}, which is no longer paired; ignored"
            );
            return false;
        }
        let update = self.sealer.dir.update_peer_key(peer, st).map(|u| match u {
            PeerKeyUpdate::Pinned(stored) => Some(*stored),
            PeerKeyUpdate::AlreadyPinned => None,
        });
        match update {
            // The statement already pinned, again: a second delivery, or
            // the probe a device sends from its new ID after a device key
            // rotation, which repeats the statement the rotation carried
            // (pairing.md § Key rotation). Nothing to pin and nothing
            // wrong, so nothing is logged. Any other statement that is not
            // newer is still refused below.
            Ok(None) => false,
            Ok(Some(stored)) if peers::forgotten_on_disk(&self.sealer.wire, &stored) => false,
            Ok(Some(stored)) => {
                // A usable key: the flag, if any, is gone (`key_hold`).
                if !stored.record.enc_key_invalid() {
                    let _ = self.sealer.wire.delete_meta(&key_hold::since_key(peer));
                }
                if let Some(mut r) = self
                    .sealer
                    .peers
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get_mut(peer)
                {
                    *r = stored.record;
                }
                true
            }
            // The error can quote the peer's statement.
            Err(e) => {
                batonly_core::elog!(
                    "batonly-connector: identity.update from {peer}: {}",
                    batonly_core::log::untrusted(&e.to_string())
                );
                false
            }
        }
    }

    fn grant_key(peer: &DeviceId) -> String {
        format!("grant/{peer}")
    }

    /// The grant this device issued to `peer` (any status).
    fn grant_for(&self, peer: &DeviceId) -> Result<Option<Grant>, DaemonError> {
        match self.current_grant(peer)? {
            Ok(g) => Ok(g),
            Err(_) => Err(OrchestratorError::from(crate::store::StoreError::Corrupt(
                "the stored grant does not parse".into(),
            ))
            .into()),
        }
    }

    /// Whether `g` is an active grant this computer issued under an
    /// earlier device identity (C17, #1418): its key store lost the
    /// identity and a new one was made. Nothing can be signed for it any
    /// more, so it is never built on nor counted as live for its
    /// requester: a new grant starts fresh
    /// ([`crate::orchestrator::Orchestrator::end_grant_of_old_identity`]).
    pub(super) fn of_old_identity(&self, g: &Grant) -> bool {
        g.status == GrantStatus::Active && g.provider != self.signing_device()
    }

    /// [`Self::grant_for`], with a stored grant that does not parse given
    /// as `Err(its grant ID)` (audit CN-10).
    fn current_grant(&self, peer: &DeviceId) -> Result<Result<Option<Grant>, Uuid7>, DaemonError> {
        let Some(id) = self.sealer.wire.meta(&Self::grant_key(peer))? else {
            return Ok(Ok(None));
        };
        let Ok(id) = id.parse::<Uuid7>() else {
            return Ok(Ok(None));
        };
        match self.orch.store().grant(&id) {
            Ok(g) => Ok(Ok(g)),
            Err(crate::store::StoreError::Corrupt(_)) => Ok(Err(id)),
            Err(e) => Err(OrchestratorError::from(e).into()),
        }
    }

    /// One card per shared agent of `grant`, with the revision `rev`
    /// gives each agent, saying `own_device`
    /// ([`card::CardInput::own_device`]).
    fn build_cards(
        &self,
        grant: &Grant,
        rev: impl FnMut(&str) -> Result<u64, DaemonError>,
        own_device: bool,
    ) -> Result<Vec<(String, Value)>, DaemonError> {
        self.build_cards_as(grant, rev, own_device, true)
    }

    /// [`Self::build_cards`]; `sign: false` leaves the signatures out (for
    /// a comparison with what was sent: nothing is signed for it).
    fn build_cards_as(
        &self,
        grant: &Grant,
        mut rev: impl FnMut(&str) -> Result<u64, DaemonError>,
        own_device: bool,
        sign: bool,
    ) -> Result<Vec<(String, Value)>, DaemonError> {
        let now = self.now();
        let no_skills = BTreeMap::new();
        let mut cards = Vec::new();
        for a in &self.agents {
            if grant.agent(&a.id).is_none() {
                continue;
            }
            // #425: a `per_requester` agent's card names the copy; one whose
            // copy can't be read is not sent (never without the copy's
            // facts).
            let copy = match self.copies.as_ref().map(|c| c.card_copy(grant, &a.id)) {
                Some(Err(e)) => {
                    batonly_core::elog!(
                        "batonly-connector: the card of {} for {} is not sent: {e}",
                        a.id,
                        grant.requester
                    );
                    continue;
                }
                Some(Ok(c)) => self.card_copy_for(grant, c),
                None => None,
            };
            // C18: an agent is offered as cards while the owner's record
            // exists. A record that can't be read stops the whole send:
            // leaving the agent out would tell the friend to drop its card
            // (`removed`), and its admission refuses every card meanwhile.
            let owner_cards = self.owner_cards(&a.id).map_err(|e| {
                DaemonError::Setup(format!(
                    "the cards of {} for {} are not sent: {e}",
                    a.id, grant.requester
                ))
            })?;
            // #44: a per-requester card lists only the skills that
            // requester's copy carries (the `chat` ones); a skill switched
            // on after the grant was issued is not on an old friend's card.
            let carried = match self
                .copies
                .as_ref()
                .map(|c| c.carried_names_for(grant, &a.id))
            {
                Some(Ok(v)) => v,
                Some(Err(e)) => {
                    batonly_core::elog!(
                        "batonly-connector: the carried skills of {} for {} could not be read ({e}); its card lists no skill from the loaded set",
                        a.id,
                        grant.requester
                    );
                    Some(BTreeSet::new())
                }
                None => None,
            };
            let runs: Option<BTreeMap<String, Vec<String>>> =
                self.skill_runs_in.as_ref().map(|m| {
                    let base = m.get(&a.id).unwrap_or(&no_skills);
                    match &carried {
                        None => base.clone(),
                        Some(names) => base
                            .iter()
                            .filter_map(|(k, w)| {
                                let w: Vec<String> = w
                                    .iter()
                                    .filter(|x| x.as_str() != "chat" || names.contains(k))
                                    .cloned()
                                    .collect();
                                (!w.is_empty()).then(|| (k.clone(), w))
                            })
                            .collect(),
                    }
                });
            let input = card::CardInput {
                agent: a,
                grant,
                card_revision: rev(&a.id)?,
                issued_at: now,
                offered_modes: &self.offered_modes,
                runtime_kind: &self.runtime_kind,
                capabilities: &self.capabilities,
                files: self.files.as_ref(),
                skill_runs_in: runs.as_ref(),
                own_device,
                copy: copy.as_ref(),
                mode3: self.mode3_sandboxes.get(&a.id),
                // A count that cannot be read leaves the field out of this
                // one card; it does not fail the update for the peer
                // (12Q-B-17). The starter sync reads it again itself.
                starter_used: self.starter_used_or_none(grant, &a.id),
                cards: owner_cards.as_ref(),
                lookups: self
                    .owner_skills
                    .as_ref()
                    .is_some_and(|s| s.lookups.contains(&a.id)),
            };
            let c = if sign {
                card::build(&input, self.keys.device().signing_key())
            } else {
                card::build_unsigned(&input)
            };
            match c {
                Ok(c) => cards.push((a.id.clone(), c)),
                // Every mode the grant allows the agent is one the
                // connector no longer serves for it (Mode 3 alone, with
                // the template withdrawn): no card, and the peer is told
                // to drop the one it holds ([`Self::without_card`]).
                Err(card::CardBuildError::NoMode(_)) => {}
                Err(e) => return Err(DaemonError::Grant(e.to_string())),
            }
        }
        Ok(cards)
    }

    /// The cards' own settings for `agent` when it is offered as cards
    /// (C18: the owner's record exists), `None` when it is not or the setup
    /// has no switches.
    fn owner_cards(
        &self,
        agent: &str,
    ) -> Result<Option<BTreeMap<String, crate::cards::CardSetting>>, String> {
        if self.owner_skills.is_none() {
            return Ok(None);
        }
        let cdir = connector_dir(&self.data_dir);
        Ok(crate::owner_skills::load(&cdir, agent)?.map(|r| r.cards))
    }

    /// The agents `grant` shares that have no card among `cards`: none of
    /// their granted modes is served now. They go into `card.update`'s
    /// `removed`, so the peer never keeps a card (with a sandbox and
    /// `own_device`) the connector would not issue today.
    fn without_card(&self, grant: &Grant, cards: &[(String, Value)]) -> Vec<String> {
        self.agents
            .iter()
            .map(|a| &a.id)
            .filter(|id| grant.agent(id).is_some() && !cards.iter().any(|(a, _)| a == *id))
            .cloned()
            .collect()
    }

    /// The wire-meta key of the card last sent to `peer` for `agent`.
    fn card_fp_key(peer: &DeviceId, agent: &str) -> String {
        format!("cardfp/{peer}/{agent}")
    }

    /// The wire-meta key of the starter status last sent to `peer` for
    /// `agent` (what [`card_starter_said`] reads off the card).
    fn card_starter_key(peer: &DeviceId, agent: &str) -> String {
        format!("cardstarter/{peer}/{agent}")
    }

    /// The requester's starter count for `agent` (counted plus reserved)
    /// when B honours starter tasks for it, else `None`
    /// ([`card::CardInput::starter_used`]). Honoured means B's starter key
    /// is bound; the policy itself is read by the card, from the grant.
    /// Read from the store each time, never kept.
    fn starter_used(&self, grant: &Grant, agent: &str) -> Result<Option<u64>, DaemonError> {
        if !self.orch.starter_bound() {
            return Ok(None);
        }
        // The grant's own policy, and nothing else, says it applies.
        if grant
            .agent(agent)
            .and_then(AgentGrant::starter_policy)
            .is_none()
        {
            return Ok(None);
        }
        let store = self.orch.store();
        let read = |e: crate::store::StoreError| {
            DaemonError::Setup(format!("the starter count could not be read: {e}"))
        };
        // No requester yet: nothing counted (none is minted for a card).
        let Some(r) = store.requester_for_device(&grant.requester).map_err(read)? else {
            return Ok(Some(0));
        };
        let l = store.starter_ledger(&r, agent).map_err(read)?;
        Ok(Some(l.counted.saturating_add(l.reserved)))
    }

    /// [`Self::starter_used`], with a read error turned into "no field" for
    /// this one card (12Q-B-17). The error is logged once per change of its
    /// text for each requester and agent, not on every card build.
    fn starter_used_or_none(&self, grant: &Grant, agent: &str) -> Option<u64> {
        let key = (grant.requester.clone(), agent.to_owned());
        let mut logged = self
            .starter_read_logged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match self.starter_used(grant, agent) {
            Ok(v) => {
                logged.remove(&key);
                v
            }
            Err(e) => {
                let text = e.to_string();
                if logged.get(&key) != Some(&text) {
                    batonly_core::elog!(
                        "batonly-connector: the card for agent {agent} goes without its starter field: {text}"
                    );
                    logged.insert(key, text);
                }
                None
            }
        }
    }

    /// `card.update` to each peer whose starter status changed since its
    /// cards were last sent (a reservation, a release, a refund, a reset, a
    /// revision that sets, changes or removes `starter`): the cards are
    /// rebuilt from the store at send time, after the commit that changed
    /// the count, never cached or batched across peers. A change is found
    /// by comparing the status each current card would carry with the one
    /// last sent (or last tried), so every change that reaches the ledger
    /// is seen, whichever code made it. At most one starter card per peer
    /// per [`DaemonOptions::starter_card_every`] (several changes in that
    /// time share one), so a reserve-and-cancel loop by A cannot use up B's
    /// outbox or relay allowance; a send that fails backs off (doubling, up
    /// to 64 times the interval; one dropped by flow control is not a failure
    /// and waits one normal interval) and an agent that gets no card (no mode
    /// served) is not tried again until its status changes. Only a live
    /// grant is looked at, and a count that cannot be read is no change for this sync (a card sent
    /// meanwhile for another reason leaves the field out, and the sync puts
    /// it back once the count reads again).
    fn sync_starter_cards(&self) {
        if !self.orch.starter_bound() {
            return;
        }
        let peers: Vec<DeviceId> = match self.sealer.wire.meta_prefixed("grant/") {
            Ok(rows) => rows
                .into_iter()
                .filter_map(|(k, _)| k.strip_prefix("grant/")?.parse().ok())
                .collect(),
            Err(e) => {
                batonly_core::elog!("batonly-connector: checking starter cards: {e}");
                return;
            }
        };
        for peer in peers {
            let Ok(Some(grant)) = self.grant_for(&peer).map(|g| {
                g.filter(|g| g.status == GrantStatus::Active && !g.is_expired_at(self.now()))
            }) else {
                continue;
            };
            // What each agent that would get a card would say now.
            let mut now_said: Vec<(String, Option<String>)> = Vec::new();
            for a in &self.agents {
                let Some(ag) = grant.agent(&a.id) else {
                    continue;
                };
                // No served mode: no card, so nothing to compare.
                if !ag.modes.iter().any(|m| self.offered_modes.contains(m)) {
                    continue;
                }
                let Ok(used) = self.starter_used(&grant, &a.id) else {
                    // Unreadable: no change for the sync; a card built now would leave
                    // the field out, and the next readable pass sends it back.
                    continue;
                };
                now_said.push((
                    a.id.clone(),
                    card::starter_status(ag, used).map(|v| v.to_string()),
                ));
            }
            let changed = {
                let tried = self
                    .starter_card_tried
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                now_said.iter().any(|(agent, now)| {
                    let sent = self
                        .sealer
                        .wire
                        .meta(&Self::card_starter_key(&peer, agent))
                        .ok()
                        .flatten();
                    *now != sent && tried.get(&(peer.clone(), agent.clone())) != Some(now)
                })
            };
            if !changed {
                continue;
            }
            {
                let mut last = self
                    .starter_card_at
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let (at, fails) = last.get(&peer).copied().unwrap_or((None, 0));
                let wait = self.starter_card_every * 2u32.pow(fails.min(6));
                if at.is_some_and(|t: std::time::Instant| t.elapsed() < wait) {
                    continue;
                }
                last.insert(peer.clone(), (Some(std::time::Instant::now()), fails));
            }
            let sent = self.send_cards(&peer, Cause::Own, &[]);
            let ok = matches!(sent, Ok(true));
            {
                let mut last = self
                    .starter_card_at
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let fails = starter_card_fails(last.get(&peer).map_or(0, |(_, f)| *f), &sent);
                last.insert(peer.clone(), (Some(std::time::Instant::now()), fails));
                let mut tried = self
                    .starter_card_tried
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for (agent, now) in now_said {
                    if ok {
                        tried.insert((peer.clone(), agent), now);
                    } else {
                        tried.remove(&(peer.clone(), agent));
                    }
                }
            }
            if let Err(e) = sent {
                batonly_core::elog!(
                    "batonly-connector: the starter card for {peer} was not sent: {e}"
                );
            }
        }
    }

    /// Log a `tunnel.*` message from `peer` dropped because the pair is
    /// not held as own-device: at most once a minute per device.
    fn log_tunnel_dropped(&self, kind: &str, peer: &DeviceId) {
        let now = std::time::Instant::now();
        let mut logged = self
            .tunnel_drops_logged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        logged.retain(|_, at| now.duration_since(*at) < TUNNEL_DROP_LOG_EVERY);
        if !logged.contains_key(peer) {
            logged.insert(peer.clone(), now);
            batonly_core::elog!("{}", tunnel_dropped_line(kind, peer));
        }
    }

    /// `card.update` with a fresh card for each shared agent of the
    /// current grant. Returns whether it was sealed (`false`: dropped by
    /// the outbox's flow control, and logged). Each sealed card's
    /// fingerprint ([`card_fingerprint`]) is kept per peer and agent, so a
    /// start can tell whether the cards changed. The cards say whether this
    /// device holds the pair as own-device ([`own_device`]), and what they
    /// said is kept, so a later change is sent.
    fn send_cards(
        &self,
        peer: &DeviceId,
        cause: Cause<'_>,
        removed: &[String],
    ) -> Result<bool, DaemonError> {
        // One at a time: what the cards claim, and what is recorded about
        // it, change together.
        let _one = self
            .card_sends
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let claim = self.card_claim(peer);
        let sent = self.send_cards_saying(peer, cause, removed, claim.own_device);
        self.cards_sent(peer, claim, matches!(sent, Ok(true)));
        sent
    }

    /// [`Self::send_cards`], with `own_device` as every card's
    /// [`card::CardInput::own_device`].
    fn send_cards_saying(
        &self,
        peer: &DeviceId,
        cause: Cause<'_>,
        removed: &[String],
        own_device: bool,
    ) -> Result<bool, DaemonError> {
        // Before any card revision is taken: nothing could be sealed to it.
        self.reload_peers_for(peer);
        if self.sealer.key_invalid(peer) {
            return Err(self.key_invalid_error(peer));
        }
        let grant = self
            .grant_for(peer)?
            .filter(|g| g.status == GrantStatus::Active)
            .ok_or_else(|| DaemonError::NoGrant(peer.clone()))?;
        let cards = self.build_cards(
            &grant,
            |agent| {
                Ok(self
                    .sealer
                    .wire
                    .next_counter(&format!("card/{}/{agent}", grant.grant_id))?)
            },
            own_device,
        )?;
        let fps: Vec<(String, String)> = cards
            .iter()
            .map(|(a, c)| (a.clone(), card_fingerprint(c)))
            .collect();
        let starter_said: Vec<(String, Option<String>)> = cards
            .iter()
            .map(|(a, c)| (a.clone(), card_starter_said(c)))
            .collect();
        // C18: the sentence each card carries, for the sentence record.
        let sentences: Vec<(String, u64, String)> = cards
            .iter()
            .flat_map(|(agent, c)| card_sentences(agent, c))
            .collect();
        let dropped = self.without_card(&grant, &cards);
        let mut removed: Vec<String> = removed.to_vec();
        for id in &dropped {
            if !removed.contains(id) {
                removed.push(id.clone());
            }
        }
        let mut body = Map::new();
        body.insert(
            "cards".into(),
            Value::Array(cards.into_iter().map(|(_, c)| c).collect()),
        );
        body.insert("removed".into(), json!(removed));
        let sealed = match self.sealer.send(peer, None, "card.update", body, cause) {
            Ok(()) => true,
            // Logged by the sealer; the next card goes once the relay
            // takes this peer's envelopes again.
            Err(SendError::Refused) => false,
            Err(SendError::UnknownPeer) => return Err(DaemonError::UnknownPeer(peer.clone())),
            Err(SendError::KeyInvalid) => return Err(self.key_invalid_error(peer)),
            Err(SendError::Unsendable(s) | SendError::Other(s)) => {
                return Err(DaemonError::Setup(s));
            }
        };
        if sealed {
            for (agent, fp) in fps {
                self.sealer
                    .wire
                    .set_meta(&Self::card_fp_key(peer, &agent), &fp)?;
            }
            // What the cards said of starter tasks, so a change is sent
            // ([`Self::sync_starter_cards`]).
            for (agent, st) in starter_said {
                let key = Self::card_starter_key(peer, &agent);
                match st {
                    Some(s) => self.sealer.wire.set_meta(&key, &s)?,
                    None => self.sealer.wire.delete_meta(&key)?,
                }
            }
            // The sentence record per grant and card (card.md, rule 4).
            for (key, rev, fp) in sentences {
                let key = format!("{CARD_SENTENCE}{}/{key}", grant.grant_id);
                let prev =
                    self.sealer.wire.meta(&key)?.and_then(|v| {
                        serde_json::from_str::<crate::cards::SentenceRecord>(&v).ok()
                    });
                let next = crate::cards::SentenceRecord::after_sent(prev.as_ref(), rev, &fp);
                if prev.as_ref() != Some(&next) {
                    let v = serde_json::to_string(&next)
                        .map_err(|e| DaemonError::Setup(e.to_string()))?;
                    self.sealer.wire.set_meta(&key, &v)?;
                }
            }
            // No card is out for these any more: a start has nothing to
            // compare, and sends nothing for them again.
            for agent in dropped {
                self.sealer
                    .wire
                    .delete_meta(&Self::card_fp_key(peer, &agent))?;
            }
        }
        Ok(sealed)
    }

    /// Whether the cards `peer` would get now differ from the ones last
    /// sealed to it, or one it holds would not be issued now. Nothing is
    /// signed and no revision counter moves for it.
    fn cards_differ_from_sent(&self, peer: &DeviceId) -> Result<bool, DaemonError> {
        let Some(grant) = self
            .grant_for(peer)?
            .filter(|g| g.status == GrantStatus::Active && !g.is_expired_at(self.now()))
        else {
            return Ok(false);
        };
        // The fingerprint leaves the mark out; the cards say it as it
        // holds now.
        let held = self.holds_own_device(peer);
        let cards = self.build_cards_as(&grant, |_| Ok(1), held, false)?;
        for (agent, c) in &cards {
            let last = self.sealer.wire.meta(&Self::card_fp_key(peer, agent))?;
            if last.as_deref() != Some(card_fingerprint(c).as_str()) {
                return Ok(true);
            }
        }
        // A card that went out and would not be issued now (its only
        // granted mode was withdrawn): the peer is told.
        for agent in self.without_card(&grant, &cards) {
            if self
                .sealer
                .wire
                .meta(&Self::card_fp_key(peer, &agent))?
                .is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The `card.update` a friend's request draws (a pass typed against an
    /// old sentence). While the cards sealed to `peer` are unchanged, at
    /// most one goes in [`refusals::CARD_UPDATE_REACT_EVERY`]; a changed
    /// card goes at once. The bound is checked before any revision counter
    /// moves and before anything is signed, so a refused send costs
    /// neither. Returns whether one was sealed.
    fn send_cards_for_request(
        &self,
        peer: &DeviceId,
        envelope: Option<&str>,
    ) -> Result<bool, DaemonError> {
        let _one = self
            .card_sends
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let recent = self
            .card_request_updates
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(peer)
            .is_some_and(|at| at.elapsed() < refusals::CARD_UPDATE_REACT_EVERY);
        if recent && !self.cards_differ_from_sent(peer)? {
            return Ok(false);
        }
        let claim = self.card_claim(peer);
        let sent = self.send_cards_saying(peer, Cause::Reaction(envelope), &[], claim.own_device);
        self.cards_sent(peer, claim, matches!(sent, Ok(true)));
        if matches!(sent, Ok(true)) {
            self.card_request_updates
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(peer.clone(), std::time::Instant::now());
        }
        sent
    }

    /// At start (#427): `card.update` to each peer with a live grant whose
    /// cards differ from the ones last sent (the skills and where they run
    /// change with B's skill approvals, which take effect at a restart).
    /// Nothing is sent when nothing changed. Returns the peers sent to.
    fn refresh_changed_cards(&self) -> Vec<DeviceId> {
        let peers: Vec<DeviceId> = match self.sealer.wire.meta_prefixed("grant/") {
            Ok(rows) => rows
                .into_iter()
                .filter_map(|(k, _)| k.strip_prefix("grant/")?.parse().ok())
                .collect(),
            Err(e) => {
                batonly_core::elog!("batonly-connector: checking cards at start: {e}");
                return Vec::new();
            }
        };
        let mut sent = Vec::new();
        for peer in peers {
            let changed = self.cards_differ_from_sent(&peer);
            match changed {
                Ok(false) => {}
                Ok(true) => match self.send_cards(&peer, Cause::Own, &[]) {
                    Ok(true) => sent.push(peer),
                    // Not sealed now (flow control): its fingerprint stays,
                    // so the next start tries again.
                    Ok(false) => {}
                    Err(e) => batonly_core::elog!(
                        "batonly-connector: sending {peer} its changed cards: {e}"
                    ),
                },
                Err(e) => {
                    batonly_core::elog!("batonly-connector: checking {peer}'s cards: {e}");
                }
            }
        }
        sent
    }

    async fn issue_grant(&self, peer: &DeviceId, spec: &GrantSpec) -> Result<Grant, DaemonError> {
        self.issue_grant_noting(peer, spec, None)
            .await
            .map(|(g, _)| g)
    }

    /// [`Self::issue_grant`], and the warnings for B that go with the
    /// issued grant (the command's reply carries them to the CLI).
    #[allow(clippy::too_many_lines)] // the issue's checks, in the order they run
    async fn issue_grant_noting(
        &self,
        peer: &DeviceId,
        spec: &GrantSpec,
        queued: Option<IssueStamp>,
    ) -> Result<(Grant, Vec<String>), DaemonError> {
        // B's own device key is changing (#279, from step 3a until step 8
        // is done for this peer): no grant is issued or changed.
        self.rotation_refuse_grant_change(peer)?;
        // 5a: what this issue began under, taken at the call (or, for a
        // command, when it was queued), before any wait: a revoke that
        // commits after it makes the issue lose.
        let baseline = queued.unwrap_or_else(|| IssueStamp {
            epoch: self.peer_epoch(peer),
            replay_from_ms: None,
        });
        // A key nothing could be sealed to is refused before the model
        // check, which may fetch; checked again under `grant_ops`.
        self.reload_peers_for(peer);
        if self.sealer.key_invalid(peer) {
            return Err(self.issue_key_invalid(peer));
        }
        // #524: the model check may fetch from OpenRouter; done before
        // `grant_ops`, so a slow fetch holds up no other grant operation.
        let may_offer_mode2 =
            spec.modes.is_empty() || spec.modes.contains(&Mode::APaysTokens.number());
        let model_check = if may_offer_mode2 {
            self.mode2_model_check().await
        } else {
            None
        };
        // Not while a peer is being forgotten or confirmed (`peers`).
        let ops = GrantOps::new(self.grant_ops.lock().await);
        self.reload_peers_for(peer);
        self.issue_peer_refusal(peer)?;
        // Before anything is published or provisioned (a doomed issue
        // restarts no gateway); the guard in the store section stays the
        // authority.
        if let Some(why) = self.issue_overtaken(peer, baseline)? {
            return Err(Self::superseded_error(why));
        }
        let current = self.current_grant(peer)?;
        // C17 (#1418): a grant of this computer's earlier identity is not
        // built on (`draft_issue` starts a new grant); it is ended below,
        // once the checks pass.
        let old_identity = match &current {
            Ok(Some(g)) if self.of_old_identity(g) => Some(g.grant_id.clone()),
            _ => None,
        };
        // The checks and the build `grant.preview` shares
        // ([`Self::draft_issue`]): the #392 base, the kept `starter`, the
        // unsigned grant, Mode 3 set up, plain chat kept. Nothing is changed
        // before they pass.
        let IssueDraft {
            previous,
            unreadable,
            grant,
        } = self.draft_issue(peer, spec, current, BaseCheck::Always)?;
        // A current grant that does not parse is no active grant (audit
        // CN-10): what it still runs is ended and it is set aside, and a new
        // grant is issued. The runtime token stays: the new grant provisions
        // the same one.
        if let Some(id) = unreadable {
            self.orch.end_unreadable_grant(&id, peer, "", false).await?;
        }
        // The same for a grant of this computer's earlier identity (C17):
        // set aside, so its terms are never admitted again; the new grant
        // is the only one.
        if let Some(id) = old_identity {
            self.orch
                .end_grant_of_old_identity(&id, peer, &self.signing_device(), "", false)
                .await?;
        }
        // Decided after the last refusal here, and logged only once the
        // grant is published (`publish_grant` can still refuse it): a grant
        // that is not issued warns of nothing. The reply carries it to the
        // CLI.
        let mut warnings = Vec::new();
        if let Some(w) = mode3_own_device_warning(peer, &grant, self.holds_own_device(peer)) {
            warnings.push(w);
        }
        warnings.extend(self.starter_grant_notes(previous.as_ref(), &grant)?);
        let grant = grant
            .sign(self.keys.device().signing_key())
            .map_err(|e| DaemonError::Grant(e.to_string()))?;
        let removed: Vec<String> = previous
            .iter()
            .flat_map(|g| g.agents.iter())
            .map(|a| a.agent_id.as_str().to_owned())
            .filter(|id| grant.agent(id).is_none())
            .collect();
        let grant = self
            .publish_grant(
                &ops,
                peer,
                grant,
                &removed,
                None,
                IssueRun::new(model_check, baseline),
            )
            .await?;
        for w in &warnings {
            batonly_core::elog!("batonly-connector: warning: {w}");
        }
        Ok((grant, warnings))
    }

    /// The Mode 2 model check (#524) for a grant about to be published:
    /// `None` without `[mode2]`. Run before `grant_ops` is taken (it may
    /// fetch OpenRouter's lists, which the proxy then keeps for a while).
    pub(super) async fn mode2_model_check(&self) -> Option<Result<(), ZeroRetentionError>> {
        let m2 = self.mode2.as_ref()?;
        Some(m2.check_model().await)
    }

    /// Whether `grant`, about to be published, may go out given the Mode 2
    /// model check `check` (#524). Every Mode 2 call asks for zero data
    /// retention, so a model positively without a usable zero-retention
    /// endpoint is refused always. A check that could not be made
    /// (`mode2_zero_retention_unknown`) refuses a new grant (fail closed),
    /// but only warns for a change to one the requester already holds with
    /// mode 2 (a revision, or the re-issue to a rotated key): refusing it
    /// would only keep the old grant, whose calls ask for zero retention
    /// all the same.
    fn admit_mode2_model(
        &self,
        peer: &DeviceId,
        grant: &Grant,
        replaces: Option<&DeviceId>,
        check: Option<Result<(), ZeroRetentionError>>,
    ) -> Result<Option<ZeroRetentionError>, DaemonError> {
        if self.mode2.is_none() || !has_mode2(grant) {
            return Ok(None);
        }
        // A rotation's re-issue carries the old key's grant, which had it.
        let held = replaces.is_some()
            || self
                .grant_for(peer)?
                .is_some_and(|g| g.status == GrantStatus::Active && has_mode2(&g));
        mode2_model_decision(check, held).map_err(DaemonError::Mode2Model)
    }

    /// The refusals of [`Self::publish_grant`] that need no write, in its
    /// order (`grant.preview` runs them too): a shape no per-requester copy
    /// can serve (#425), one requester per shared agent (#283), and the
    /// Mode 2 model check (#524). `Ok(Some(_))`: the model check could not
    /// be made, which for a grant already holding mode 2 is only a warning.
    pub(super) fn publish_refusal(
        &self,
        peer: &DeviceId,
        grant: &Grant,
        replaces: Option<&DeviceId>,
        check: Option<Result<(), ZeroRetentionError>>,
    ) -> Result<Option<ZeroRetentionError>, DaemonError> {
        if let Some(c) = &self.copies {
            c.check_grant(grant)?;
        }
        self.check_one_requester(grant, replaces)?;
        self.admit_mode2_model(peer, grant, replaces, check)
    }

    /// Provision `peer` on the runtime, store the signed `grant` as its
    /// current one and send it with the cards (`removed`: agents the
    /// previous revision shared and this one does not).
    ///
    /// Every grant the connector issues comes through here (`grant issue`,
    /// the grant offered at pairing, the re-issue to a rotated key), under
    /// `grant_ops`, so this is where one requester per shared agent is
    /// enforced ([`Self::check_one_requester`]): before anything is
    /// provisioned, stored or sent. `replaces`: the old device key of a
    /// requester whose key rotated, which is the same requester.
    /// `model_check`: [`Self::mode2_model_check`], run before `grant_ops`.
    /// `baseline`: the peer's epoch when the issue began (5a): a grant a
    /// revoke overtook is refused (`superseded`) and everything done here is
    /// undone.
    #[allow(clippy::too_many_lines)] // the checks, the copies, the store, the undo
    async fn publish_grant(
        &self,
        ops: &GrantOps<'_>,
        peer: &DeviceId,
        grant: Grant,
        removed: &[String],
        replaces: Option<&DeviceId>,
        run: IssueRun,
    ) -> Result<Grant, DaemonError> {
        let IssueRun {
            model_check,
            baseline,
            replacing,
        } = run;
        // #425: a shape no per-requester copy can serve is refused first;
        // then one requester per shared agent; then #524's model check
        // (made by the caller, before `grant_ops`), decided here, before
        // anything is provisioned, stored or sent.
        let mode2_unknown = self.publish_refusal(peer, &grant, replaces, model_check)?;
        // #427: what a non-`auto` policy on a loaded skill means for it.
        for w in chat_skill_policy_warnings(
            &[(peer.clone(), grant.clone())],
            self.skill_runs_in.as_ref(),
        ) {
            batonly_core::elog!("batonly-connector: warning: {w}");
        }
        if let Some(e) = mode2_unknown {
            batonly_core::elog!(
                "batonly-connector: warning [{}]: {e}; the grant of {peer} changes anyway, since it already has mode 2 and every call still asks for zero data retention",
                e.code()
            );
        }
        let grant_id = grant.grant_id.clone();
        // The runtime's per-peer identity first (Hermes: a token in the
        // gateway's `.env` and a gateway restart, which interrupts other requesters' turns after the
        // drain), before A hears of the grant; A's first task waits in
        // SUBMITTED until the restarted gateway is ready. A failure here fails
        // the grant: A could not use it.
        // #425: the requester's copy of each `per_requester` agent (created,
        // reattached, or moved over by a rotation's confirm), under
        // `grant_ops`, before A hears of the grant; a failure fails it.
        // `None`: no copies, or the store could not be read (the undo then
        // leaves the copies alone).
        let before = self
            .copies
            .as_ref()
            .and_then(|c| c.snapshot(&[peer, replaces.unwrap_or(peer)]));
        let mut held_undo = None;
        if let Some(c) = &self.copies {
            // A requester whose device did not change (B's own key change
            // re-issuing its grant) has nothing to move: the copy is
            // reattached to the new grant, not confirmed over to a device.
            // Step 8 of the key change (it names what it replaces) moves the
            // requester's held copies to the new grant.
            let own_key_change =
                replacing.is_some() && replaces.is_some_and(|r| *r == grant.requester);
            held_undo = c
                .publish(
                    ops,
                    &grant,
                    replaces.filter(|r| **r != grant.requester),
                    own_key_change,
                )
                .await?;
        }
        // Only an agent served `shared` needs the peer on the shared
        // runtime.
        if self
            .copies
            .as_ref()
            .is_none_or(|c| c.needs_shared_peer(&grant))
            && let Err(e) = self.adapter.provision_peer(peer).await
        {
            self.undo_held(ops, held_undo.as_ref()).await;
            // No pointer was read or written yet (`PointerBefore::Untouched`: it is left alone,
            // whatever it names: a revision keeps the grant ID): what is
            // undone is a copy this publish made.
            self.undo_losing_issue(
                ops,
                peer,
                &grant,
                &Self::grant_key(peer),
                PointerBefore::Untouched,
                before,
                false,
            )
            .await;
            return Err(DaemonError::Grant(format!(
                "the runtime could not add {peer}: {e}"
            )));
        }
        // 5a: the grant is stored only if no revoke, unpair or unpairing
        // overtook this issue (checked inside the admission-lock section,
        // against the epoch taken when the issue began). The pointer to
        // the grant is written in that same section, after the checks, so a
        // refused issue leaves none; it is put back when the store refuses.
        let key = Self::grant_key(peer);
        let old_pointer = match self.issue_pointer(&key) {
            Ok(p) => p,
            Err(e) => {
                // Anything after the copies were reattached, a failed read
                // included, puts them back.
                self.undo_held(ops, held_undo.as_ref()).await;
                self.copies_restored_point().await;
                // The pointer was not read, so not written either: it is
                // left alone (see the provisioning arm).
                self.undo_losing_issue(
                    ops,
                    peer,
                    &grant,
                    &key,
                    PointerBefore::Untouched,
                    before,
                    false,
                )
                .await;
                return Err(e);
            }
        };
        // Tests: an issue that waits just before the store.
        #[cfg(any(test, feature = "test-util"))]
        if self.test_commands
            && let Some(f) = &self.faults
        {
            f.pass_point("issue_before_store").await;
        }
        let stored = self
            .orch
            // The guard writes the `grant/<peer>` pointer BEFORE `put_grant`. If
            // the store then fails for a new grant, the pointer names an id
            // that is not stored until the undo puts the old value back
            // (after the lock is released). A reader in that window sees "no
            // grant", which is benign: a re-issue keeps the grant id, and a
            // new grant has no older pointer to lose.
            .issue_grant_guarded_replacing(grant.clone(), replacing, || {
                if let Some(why) = self.issue_overtaken(peer, baseline)? {
                    return Err(OrchestratorError::Superseded(Self::superseded_text(why)));
                }
                self.sealer
                    .wire
                    .set_meta(&key, grant_id.as_str())
                    .map_err(|e| OrchestratorError::Failed(e.to_string()))
            })
            .await;
        match stored {
            Ok(true) => {}
            // Stored, then the audit entry or the outbox failed: the grant
            // is stored and active and the pointer names it. Nothing is
            // undone: B can see it and revoke it.
            Err(IssueFailure::Stored(e)) => {
                batonly_core::elog!(
                    "batonly-connector: the grant for {peer} is stored but not fully issued: {e}"
                );
                return Err(DaemonError::Grant(format!(
                    "the grant for {peer} IS stored and active, but the step after storing it failed ({e}); it can be revoked with `batonly grant revoke`"
                )));
            }
            Ok(false) => {
                self.undo_held(ops, held_undo.as_ref()).await;
                self.undo_losing_issue(
                    ops,
                    peer,
                    &grant,
                    &key,
                    PointerBefore::Read(old_pointer),
                    before,
                    false,
                )
                .await;
                return Err(Self::stale_error());
            }
            Err(IssueFailure::NotStored(e)) => {
                let lost = matches!(e, OrchestratorError::Superseded(_));
                self.undo_held(ops, held_undo.as_ref()).await;
                self.copies_restored_point().await;
                self.undo_losing_issue(
                    ops,
                    peer,
                    &grant,
                    &key,
                    PointerBefore::Read(old_pointer),
                    before,
                    lost,
                )
                .await;
                return Err(match e {
                    OrchestratorError::Superseded(m) => DaemonError::Refused {
                        code: commands::CODE_SUPERSEDED,
                        message: m,
                    },
                    e => e.into(),
                });
            }
        }
        // The grant is issued and on its way: a card failure is logged,
        // not reported as a failed grant (A can ask with `card.list`).
        if let Err(e) = self.send_cards(peer, Cause::Own, removed) {
            batonly_core::elog!("batonly-connector: cards for {peer}: {e}");
        }
        Ok(grant)
    }

    /// The old `grant/<peer>` pointer, read under `grant_ops` before the
    /// store (put back if the store refuses).
    fn issue_pointer(&self, key: &str) -> Result<Option<String>, DaemonError> {
        #[cfg(any(test, feature = "test-util"))]
        if self.test_commands
            && let Some(f) = &self.faults
            && f.take_issue_meta_failure()
        {
            return Err(DaemonError::Grant(
                "injected: the grant pointer cannot be read".to_owned(),
            ));
        }
        Ok(self.sealer.wire.meta(key)?)
    }

    /// Tests: an issue that waits just after the copies are put back.
    async fn copies_restored_point(&self) {
        #[cfg(any(test, feature = "test-util"))]
        if self.test_commands
            && let Some(f) = &self.faults
        {
            f.pass_point("issue_copies_restored").await;
        }
    }

    /// The grant was not stored: the copies a key change's re-issue
    /// reattached are held again, with their window (the copies undo of
    /// [`Self::publish_grant`]).
    async fn undo_held(&self, ops: &GrantOps<'_>, undo: Option<&crate::instances::HeldUndo>) {
        if let Some(c) = &self.copies {
            c.undo_reattach(ops, undo).await;
        }
    }

    /// Whether something overtook an issue that began under `stamp` (5a):
    /// the reason, or `None`. Used early, and inside the admission-lock
    /// section that stores the grant (no await, no `grant_ops`).
    fn issue_overtaken(
        &self,
        peer: &DeviceId,
        stamp: IssueStamp,
    ) -> Result<Option<&'static str>, OrchestratorError> {
        if self.peer_epoch(peer) != stamp.epoch {
            return Ok(Some("a revoke of this device ended it first"));
        }
        if self.sealer.peer(peer).is_none() {
            return Ok(Some("this device is no longer paired"));
        }
        if peers::unpairing_pending(&self.sealer.wire, peer) {
            return Ok(Some("this device is being unpaired"));
        }
        let store = self.orch.store();
        for (id, _) in store.pending_revocations()? {
            if store.grant(&id)?.is_some_and(|g| g.requester == *peer) {
                return Ok(Some("a revoke of this device has not finished"));
            }
        }
        // Durable: the epoch is memory only, so a started issue a restart
        // replays is judged by the revoked grant it left behind. A tie in the
        // millisecond counts as after: the refusal is the safe side.
        let Some(from_ms) = stamp.replay_from_ms else {
            return Ok(None);
        };
        match self.current_grant(peer) {
            Ok(Ok(Some(g)))
                if g.status == GrantStatus::Revoked && g.issued_at.unix_millis() >= from_ms =>
            {
                Ok(Some("a revoke of this device came after it was asked for"))
            }
            Err(e) => Err(OrchestratorError::Failed(e.to_string())),
            _ => Ok(None),
        }
    }

    fn superseded_text(why: &str) -> String {
        format!("{why}, so this grant was not issued")
    }

    fn superseded_error(why: &str) -> DaemonError {
        DaemonError::Refused {
            code: commands::CODE_SUPERSEDED,
            message: Self::superseded_text(why),
        }
    }

    fn stale_error() -> DaemonError {
        DaemonError::Refused {
            code: commands::CODE_STALE_REVISION,
            message: OrchestratorError::StaleRevision.to_string(),
        }
    }

    /// The undo of an issue that stored nothing (5a), under `grant_ops`:
    /// the grant pointer back as it was, the copies the publish made,
    /// and the runtime identity when the peer has no active grant. Each
    /// step is idempotent; a failure is logged and the sweep, the
    /// reconcile and the token sweep finish it.
    #[allow(clippy::too_many_arguments)] // one undo, each part named
    async fn undo_losing_issue(
        &self,
        ops: &GrantOps<'_>,
        peer: &DeviceId,
        grant: &Grant,
        key: &str,
        old_pointer: PointerBefore,
        before: Option<copies::CopySnapshot>,
        lost_to_end: bool,
    ) {
        // Put back what was there (a pointer this issue wrote is deleted
        // only if it is still the one there). The restore of an older
        // pointer is unconditional: it is safe only because every writer of
        // the `grant/<peer>` pointer holds `grant_ops` across its publish and
        // its undo, so no other writer can have put a newer one meanwhile.
        // Do not call this without `grant_ops`.
        // `PointerBefore::Untouched`: this attempt never read or wrote the pointer (it failed
        // before), so whatever it names is not ours to touch.
        if let PointerBefore::Read(old_pointer) = old_pointer {
            let restored = match old_pointer {
                Some(p) => self.sealer.wire.set_meta(key, &p),
                None => self
                    .sealer
                    .wire
                    .delete_meta_if(key, grant.grant_id.as_str())
                    .map(|_| ()),
            };
            if let Err(e) = restored {
                batonly_core::elog!("batonly-connector: a refused grant's pointer for {peer}: {e}");
            }
        }
        // The old grant stays live unless a revoke or an unpair took it: a
        // copy that was there before is ended only when it did not.
        let live = self.sealer.peer(peer).is_some()
            && !peers::unpairing_pending(&self.sealer.wire, peer)
            && !matches!(
                self.current_grant(peer),
                Ok(Ok(Some(g))) if g.status != GrantStatus::Active
            );
        if let Some(c) = &self.copies {
            match before {
                Some(before) => {
                    c.unpublish(ops, grant, &before, lost_to_end && !live).await;
                }
                None => batonly_core::elog!(
                    "batonly-connector: the copies of {peer} could not be read before the issue, so a refused grant's copies are left to the sweep"
                ),
            }
        }
        let active = matches!(
            self.current_grant(peer),
            Ok(Ok(Some(g))) if g.status == GrantStatus::Active
        );
        if !active && let Err(e) = self.adapter.drop_peer(peer).await {
            batonly_core::elog!(
                "batonly-connector: a refused grant's runtime identity for {peer}: {e}"
            );
        }
    }

    /// One requester per shared agent unless B opted in (#283,
    /// [`crate::sharing`]): refuse `grant` if another requester holds a live
    /// grant on an agent it names that its requester does not hold yet.
    fn check_one_requester(
        &self,
        grant: &Grant,
        replaces: Option<&DeviceId>,
    ) -> Result<(), DaemonError> {
        if self.multiple_requesters {
            return Ok(());
        }
        let grants = peers::sharing_grants(self.orch.store(), &self.sealer.wire, self.now())?;
        // A `per_requester` agent serves each requester in their own copy
        // (#425, instances.md § 8): the rule is for `shared` agents only.
        let agents: Vec<&str> = grant
            .agents
            .iter()
            .map(|a| a.agent_id.as_str())
            .filter(|a| self.copies.as_ref().is_none_or(|c| !c.serves_agent(a)))
            .collect();
        let holders = grants.conflicts(&grant.requester, &agents, replaces);
        if holders.is_empty() {
            return Ok(());
        }
        Err(DaemonError::Grant(format!(
            "not granted to {}: {}",
            grant.requester,
            crate::sharing::refusal(&grant.requester, &holders)
        )))
    }

    /// Free the shared agents whose grants have expired (#409, owner
    /// 2026-11-30), each tick. Only legacy shared agents: a per-requester
    /// copy is released by the copies' sweep. For an agent whose every
    /// holder has expired with no task running ([`crate::sharing::Grants::to_release`]:
    /// a running task is never cut off, the agent is freed when it ends),
    /// the runtime is asked to clean it
    /// ([`RuntimeAdapter::clean_shared_agent`]) so the next requester starts
    /// with none of this one's conversation or state. Cleaned: stored as
    /// freed, and the agent can be granted to someone else. Not cleanable:
    /// stored as uncleanable, and the agent stays reserved until B revokes.
    /// A failed clean stores nothing and is tried again at the next tick.
    /// The outcome names the expiry it was written for, so a renewal
    /// makes it stale.
    async fn free_expired_agents(&self) {
        if self.multiple_requesters {
            return;
        }
        // Under `grant_ops` for the whole read, clean and write (R1): a
        // renewal, a revoke or an issue cannot land between the decision and
        // the clean, so the clean never runs over a task of a grant that was
        // renewed meanwhile. A task cannot be admitted on an expired grant,
        // and a renewal waits here.
        let ops = self.grant_ops.lock().await;
        let _ops = GrantOps::new(ops);
        // R3: an "uncleanable" outcome is asked again once per connector
        // start (a new build may bring a runtime that can clean).
        if self
            .expiry_first
            .swap(false, std::sync::atomic::Ordering::SeqCst)
            && let Ok(rows) = self.sealer.wire.meta_prefixed(peers::AGENT_RELEASE)
        {
            for (k, v) in rows {
                if v.starts_with(crate::sharing::Release::Uncleanable.as_str()) {
                    let _ = self.sealer.wire.delete_meta(&k);
                }
            }
        }
        let read = || peers::sharing_grants(self.orch.store(), &self.sealer.wire, self.now());
        let grants = match read() {
            Ok(g) => g,
            Err(e) => {
                batonly_core::elog!("batonly-connector: expiry: reading the grants: {e}");
                return;
            }
        };
        let skip = |a: &str| self.copies.as_ref().is_some_and(|c| c.serves_agent(a));
        for (agent, expired) in grants.to_release(&skip) {
            let clean = self.adapter.clean_shared_agent(&agent);
            let outcome = match tokio::time::timeout(EXPIRY_CLEAN_LIMIT, clean).await {
                Ok(Ok(true)) => crate::sharing::Release::Freed,
                Ok(Ok(false)) => crate::sharing::Release::Uncleanable,
                Ok(Err(e)) => {
                    batonly_core::elog!(
                        "batonly-connector: expiry: cleaning agent {agent}: {e}; trying again at the next tick"
                    );
                    continue;
                }
                Err(_) => {
                    batonly_core::elog!(
                        "batonly-connector: expiry: cleaning agent {agent} took over {EXPIRY_CLEAN_LIMIT:?}; trying again at the next tick"
                    );
                    continue;
                }
            };
            // The state after the clean: if the same grants are still to be
            // released the result stands; if anything changed (a task
            // admitted, a holder added) it is discarded and decided again.
            let still = read().is_ok_and(|g| {
                g.to_release(&skip)
                    .iter()
                    .any(|(a, e)| *a == agent && *e == expired)
            });
            if !still {
                batonly_core::elog!(
                    "batonly-connector: expiry: agent {agent} changed while it was cleaned; deciding again at the next tick"
                );
                continue;
            }
            for (grant, expires_at) in expired {
                let key = format!("{}{grant}/{agent}", peers::AGENT_RELEASE);
                if let Err(e) = self
                    .sealer
                    .wire
                    .set_meta(&key, &outcome.marker(&expires_at))
                {
                    batonly_core::elog!("batonly-connector: expiry: storing the outcome: {e}");
                }
            }
            batonly_core::elog!(
                "batonly-connector: the grant on agent {agent} expired: {}",
                match outcome {
                    crate::sharing::Release::Freed => "the agent is free to share again",
                    crate::sharing::Release::Uncleanable =>
                        "the runtime cannot clean it for the next requester, so it stays reserved until you stop sharing",
                }
            );
        }
    }

    /// One [`Self::free_expired_agents`] pass on its own task, unless one is
    /// still running: a slow clean holds no tick up.
    fn spawn_free_expired_agents(self: &Arc<Self>) {
        if self
            .expiry_inflight
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        let me = Arc::clone(self);
        tokio::spawn(async move {
            // Item 865: a grant at admission follows the owner's switches
            // (a re-issue that failed, or a switch changed in the terminal).
            me.reissue_on_switches().await;
            // C13 (#1414): a card moves the end of access first, so nothing
            // of a grant extended is freed.
            let held = me.extend_access_on_cards().await;
            me.free_expired_agents().await;
            // C16 (#1417): a friend whose access ran out is erased (not one
            // whose extension was due but failed: tried again first).
            me.erase_ended_access(&held).await;
            me.expiry_runs
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            me.expiry_inflight
                .store(false, std::sync::atomic::Ordering::SeqCst);
        });
    }

    /// C87 (#1772): while the status board says OpenClaw's gateway does not answer, and only then, ask the runtime's
    /// readiness again on its own task (one look at a time, [`gateway_recheck`]'s backoff), so the board sees the
    /// gateway come back with no card to start. Nothing is started, stopped or restarted.
    fn spawn_gateway_recheck(self: &Arc<Self>) {
        let down = self.status.gateway_down();
        let now = std::time::Instant::now();
        // The record the app and the terminal read (read-only): kept fresh while it lasts, removed when it ends.
        match self.gateway_recheck.note(down.is_some(), now) {
            gateway_recheck::Note::Write => {
                if let Some((since, copies)) = down {
                    let _ = self.sealer.wire.set_meta(
                        gateway_recheck::GATEWAY_DOWN,
                        &gateway_recheck::record(since, copies, self.now()),
                    );
                }
            }
            gateway_recheck::Note::Delete => {
                let _ = self.sealer.wire.delete_meta(gateway_recheck::GATEWAY_DOWN);
            }
            gateway_recheck::Note::Nothing => {}
        }
        if !self.gateway_recheck.due(down.is_some(), now) {
            return;
        }
        let me = Arc::clone(self);
        tokio::spawn(async move {
            // Ends the look however it ends (a panic, the limit).
            let _end = me.gateway_recheck.guard();
            let _ = tokio::time::timeout(gateway_recheck::LOOK_LIMIT, me.orch.look_at_readiness())
                .await;
        });
    }

    /// The copies' sweep (§ 4.9) under `grant_ops`: after a grant end, and
    /// every [`copies::SWEEP_EVERY`] from the tick.
    async fn sweep_copies(&self) {
        // Tests: a sweep that waits at a named point.
        #[cfg(any(test, feature = "test-util"))]
        if self.test_commands
            && let Some(f) = &self.faults
        {
            f.pass_point("sweep_copies").await;
        }
        if let Some(c) = &self.copies {
            let ops = GrantOps::new(self.grant_ops.lock().await);
            c.sweep(&ops).await;
            *lock(&self.copies_swept) = Some(std::time::Instant::now());
        }
    }

    /// The tick's housekeeping of the copies' runtime, every
    /// [`copies::TICK_EVERY`] (the first tick at once).
    async fn tick_copies_when_due(&self) {
        let Some(c) = &self.copies else {
            return;
        };
        let due = lock(&self.copies_ticked).is_none_or(|t| t.elapsed() >= copies::TICK_EVERY);
        if due {
            *lock(&self.copies_ticked) = Some(std::time::Instant::now());
            c.tick().await;
        }
    }

    /// The tick's sweep of the copies, every [`copies::SWEEP_EVERY`].
    async fn sweep_copies_when_due(&self) {
        let due = lock(&self.copies_swept).is_none_or(|t| t.elapsed() >= copies::SWEEP_EVERY);
        if due {
            self.sweep_copies().await;
        }
    }

    /// The tick's measure of the copies' size, every [`copies::SWEEP_EVERY`]
    /// (the first tick at once, after the start): `ready` and `retained`
    /// copies are measured, `max_instance_mb` is checked (§ 7.2).
    ///
    /// **Not awaited by the ticker** (D-02): the measure walks every copy's
    /// tree and may take `grant_ops` for an `instance_full`, so it runs as
    /// its own task, one at a time; a measure still running when the next is
    /// due is left to finish.
    fn measure_copies_when_due(&self) {
        let Some(c) = &self.copies else {
            return;
        };
        let due = lock(&self.copies_measured).is_none_or(|t| t.elapsed() >= copies::SWEEP_EVERY);
        if !due {
            return;
        }
        let mut running = lock(&self.copies_measuring);
        if running.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        *lock(&self.copies_measured) = Some(std::time::Instant::now());
        let c = Arc::clone(c);
        *running = Some(tokio::spawn(async move { c.measure_all().await }));
    }

    /// Stop the running measure of the copies (the connector stops).
    /// Aborted and awaited (R842-03): its handles on the store are gone when
    /// this returns, so a daemon started on the same directory right after
    /// does not meet them.
    async fn stop_copies_measure(&self) {
        let h = lock(&self.copies_measuring).take();
        if let Some(h) = h {
            h.abort();
            let _ = h.await;
        }
    }

    /// The copies a task ended in (measured after a long task, and
    /// `instance_full` applied at an idle point), under `grant_ops`: only
    /// when the task path left some.
    async fn settle_copies(&self) {
        if let Some(c) = &self.copies
            && c.has_idle()
        {
            c.settle().await;
        }
    }

    async fn revoke_grant(&self, peer: &DeviceId, reason: &str) -> Result<Grant, DaemonError> {
        match self.revoke_grant_reporting(peer, reason).await? {
            Revoked::Grant(g, _) => Ok(*g),
            Revoked::Unreadable { .. } => Err(DaemonError::NoGrant(peer.clone())),
        }
    }

    /// Revoke, and the tasks it canceled (`None`: it finished an earlier
    /// revocation, whose tasks were canceled then): the commit and the job,
    /// awaited, then the copies' sweep. The command path does the same in
    /// two halves ([`Self::begin_revoke`]) and answers when the job ends.
    async fn revoke_grant_reporting(
        &self,
        peer: &DeviceId,
        reason: &str,
    ) -> Result<Revoked, DaemonError> {
        let begun = self.begin_revoke(i64::MAX, peer, reason).await?;
        let r = Self::finish_revoke(begun).await?;
        if matches!(r, Revoked::Grant(..)) {
            // #425: the copy follows the grant's end (§ 4.4, § 4.9).
            self.sweep_copies().await;
        }
        Ok(r)
    }

    /// The commit half of a revoke, and nothing slow: the grant is found,
    /// then (under the orchestrator's admission lock, nothing awaited in it
    /// but that lock) the peer's epoch is bumped, its earlier queued slow
    /// commands are finished `superseded`, the revoked revision is stored
    /// and the open tasks are marked `CANCELED`. The returned job does the
    /// stopping, the token drop, A's events, the audit entry and
    /// `grant.revoke`, and is durable ([`RevocationJob`]). `before_n` is the
    /// command number the revoke answers (`i64::MAX` for a caller that is
    /// not a command: every command queued now is earlier).
    ///
    /// A grant whose revocation started and did not finish (stored revoked,
    /// still pending: a store, audit or signing failure part way) is taken
    /// too, and its revocation is driven again: until it finishes, the
    /// agent stays the requester's ([`crate::sharing`]), and this is how B
    /// retries it at once instead of waiting for the tick.
    ///
    /// A current grant whose stored row does not parse is revoked as far
    /// as it can be identified (audit CN-10,
    /// [`crate::orchestrator::Orchestrator::end_unreadable_grant`]); that
    /// one has no commit of its own and runs whole as the job.
    async fn begin_revoke(
        &self,
        before_n: i64,
        peer: &DeviceId,
        reason: &str,
    ) -> Result<RevokeBegun, DaemonError> {
        // A reason the connector keeps for itself is not an operator's: its
        // tasks would end with a code A reads as the connector's own doing.
        if crate::revocation::is_reserved_reason(reason) {
            return Err(DaemonError::Rotation {
                code: "revoke_reason_reserved",
                message: "that revocation reason is the connector's own (it uses it when a device unpairs or a key changes); give another reason or none".into(),
            });
        }
        // The owner ends this device's access: an invite link it holds lets
        // it in no more, so asking again on it is answered `removed` and
        // never granted again (C13; Randy's review). Before the grant is
        // touched, so a revoke that fails part way still ends the link.
        self.withdraw_links_held_by(peer);
        // Between 6a and the re-issue the grant is already revoked with the
        // old key: the revoke only means "do not re-issue it" (S-7b).
        if let Some(g) = self.rotation_revoke_owed(peer).await? {
            return Ok(RevokeBegun::Superseded(Box::new(g)));
        }
        // Tests: the window between that look and the commit below.
        #[cfg(any(test, feature = "test-util"))]
        if self.test_commands
            && let Some(f) = &self.faults
        {
            f.pass_point("revoke_after_owed_look").await;
        }
        let g = match self.current_grant(peer)? {
            Ok(g) => g.ok_or_else(|| DaemonError::NoGrant(peer.clone()))?,
            Err(grant_id) => {
                let orch = self.orch.clone();
                let (id, p, why) = (grant_id.clone(), peer.clone(), reason.to_owned());
                let job =
                    tokio::spawn(
                        async move { orch.end_unreadable_grant(&id, &p, &why, true).await },
                    );
                return Ok(RevokeBegun::Unreadable { grant_id, job });
            }
        };
        let unfinished = g.status == GrantStatus::Revoked
            && self
                .orch
                .store()
                .pending_revocations()
                .map_err(OrchestratorError::from)?
                .iter()
                .any(|(id, _)| *id == g.grant_id);
        if g.status != GrantStatus::Active && !unfinished {
            // A key change's 6a may have journaled and revoked this grant
            // since the first look: the operator's revoke then still means
            // "do not re-issue it" (N-1).
            if let Some(g) = self.rotation_revoke_owed(peer).await? {
                return Ok(RevokeBegun::Superseded(Box::new(g)));
            }
            return Err(DaemonError::NoGrant(peer.clone()));
        }
        // Tests: the window between the read of the grant and the commit.
        #[cfg(any(test, feature = "test-util"))]
        if self.test_commands
            && let Some(f) = &self.faults
        {
            f.pass_point("revoke_before_commit").await;
        }
        let committed = self
            .orch
            .commit_revocation(&g.grant_id, reason, self.keys.device().signing_key(), |_| {
                // Inside the admission lock, before anything is written:
                // the epoch first, then the earlier commands of this peer.
                // A failure here stops the revoke with nothing changed.
                self.bump_peer_epoch(peer);
                self.supersede_commands_of(peer, before_n)
                    .map(|_| ())
                    .map_err(|e| {
                        OrchestratorError::Failed(format!(
                            "could not finish the earlier queued commands of this peer, so nothing was revoked: {e}"
                        ))
                    })
            })
            .await;
        let commit = match committed {
            Ok(c) => c,
            // A key change's 6a revoked the grant after the read above
            // (W-1): the operator's revoke still means "do not re-issue".
            Err(OrchestratorError::Grant(crate::revocation::GrantChangeError::AlreadyRevoked)) => {
                if let Some(g) = self.rotation_revoke_owed(peer).await? {
                    return Ok(RevokeBegun::Superseded(Box::new(g)));
                }
                return Err(OrchestratorError::Grant(
                    crate::revocation::GrantChangeError::AlreadyRevoked,
                )
                .into());
            }
            Err(e) => return Err(e.into()),
        };
        // Tests: a crash between the commit and the job.
        #[cfg(any(test, feature = "test-util"))]
        if self.test_commands
            && let Some(f) = &self.faults
        {
            f.pass_point("revoke_committed").await;
        }
        Ok(RevokeBegun::Job(self.orch.spawn_revocation(commit)))
    }

    /// The end of a revoke job begun by [`Self::begin_revoke`].
    async fn finish_revoke(begun: RevokeBegun) -> Result<Revoked, DaemonError> {
        match begun {
            RevokeBegun::Job(job) => {
                let (g, canceled) = job
                    .await
                    .map_err(|e| OrchestratorError::JobLost(e.to_string()))??;
                Ok(Revoked::Grant(Box::new(g), canceled))
            }
            RevokeBegun::Superseded(g) => Ok(Revoked::Grant(g, None)),
            RevokeBegun::Unreadable { grant_id, job } => {
                let canceled = job
                    .await
                    .map_err(|e| OrchestratorError::JobLost(e.to_string()))??;
                Ok(Revoked::Unreadable { grant_id, canceled })
            }
        }
    }

    /// The peer's epoch.
    fn peer_epoch(&self, peer: &DeviceId) -> u64 {
        lock(&self.peer_epoch).get(peer).copied().unwrap_or(0)
    }

    /// A revoke (later an unpair or an accepted rotation) of `peer` commits:
    /// any baseline taken before is stale. Called inside the admission-lock
    /// section of the commit.
    fn bump_peer_epoch(&self, peer: &DeviceId) -> u64 {
        let mut m = lock(&self.peer_epoch);
        let e = m.entry(peer.clone()).or_insert(0);
        *e += 1;
        *e
    }

    /// The epoch of the peer command `n` names, as it was when `n` was
    /// queued.
    #[cfg(any(test, feature = "test-util"))]
    fn command_baseline(&self, n: i64) -> Option<(DeviceId, u64)> {
        lock(&self.command_baselines).get(&n).cloned()
    }

    /// Finish every earlier (`n < before_n`) unfinished slow command that
    /// names `peer`, durably, with `code: "superseded"`: the revoke has
    /// overtaken it. Safety commands (a revoke, a stop, an unpair) are never
    /// superseded. A command that has started is left alone (the guard
    /// inside `put_grant`, 5a, closes that case); one that starts after
    /// finds its row finished and does not run
    /// ([`commands::CommandSource::is_pending`]). Returns the numbers
    /// finished.
    fn supersede_commands_of(&self, peer: &DeviceId, before_n: i64) -> Result<Vec<i64>, WireError> {
        let wire = &self.sealer.wire;
        let now = self.now();
        let result = command_refusal(
            commands::CODE_SUPERSEDED,
            "a later revoke of this device ended this command first, so nothing was changed",
            json!({}),
        );
        let done = self.command_claims.while_none_start(|started| {
            let mut done = Vec::new();
            for row in wire.pending_commands()? {
                if row.n >= before_n {
                    break;
                }
                let op = row.body.get("op").and_then(Value::as_str);
                if commands::lane_of_op(op) != commands::CommandLane::Slow
                    || commands::is_safety_op(op)
                    || started(row.n)
                {
                    continue;
                }
                let names = row
                    .body
                    .get("peer")
                    .and_then(Value::as_str)
                    .and_then(|p| p.parse::<DeviceId>().ok());
                if names.as_ref() != Some(peer) {
                    continue;
                }
                if wire.finish_command_if_pending(row.n, &result, now)? {
                    done.push(row.n);
                }
            }
            Ok::<_, WireError>(done)
        })?;
        if !done.is_empty() {
            self.command_done.notify_waiters();
        }
        // Each result is durable, and no lock is held (#387 PR G1).
        for n in &done {
            self.events.command_done(*n, &result);
        }
        for n in &done {
            batonly_core::elog!(
                "batonly-connector: command {n} is superseded by a revoke of {peer}: finished, not run"
            );
        }
        Ok(done)
    }

    /// [`DaemonHandle::stop_task`]: the commit and the job, awaited.
    async fn stop_task(&self, task_id: &str) -> Result<control::StoppedTask, DaemonError> {
        let r = match self.orch.begin_cancel_by_provider(task_id) {
            Ok(job) => Orchestrator::stopped(job).await,
            Err(e) => Err(e),
        };
        self.stopped_task(task_id, r)
    }

    /// B's stop as the CLI is told of it: the canceled task with the
    /// cancel's flags, or why nothing was stopped.
    fn stopped_task(
        &self,
        task_id: &str,
        r: Result<crate::store::TaskRecord, OrchestratorError>,
    ) -> Result<control::StoppedTask, DaemonError> {
        let t = match r {
            Ok(t) => t,
            Err(OrchestratorError::UnknownTask) => {
                return Err(DaemonError::Task(format!(
                    "no task {task_id}; see `batonly connector activity`"
                )));
            }
            Err(OrchestratorError::WrongState(st)) => {
                // Ended already, or the connector is ending it itself.
                let rec = self.orch.store().task(task_id).ok().flatten();
                // B's own stop, done earlier (this row run again after a
                // crash, or a repeat): say what it did, with the stored
                // flags, not that the stop failed. A stop still running
                // (`cancel_pending`) is not done.
                if let Some(t) = rec.as_ref().filter(|t| {
                    t.state == batonly_core::a2a::TaskState::Canceled
                        && !t.cancel_pending
                        && t.meta.get("reason").and_then(Value::as_str)
                            == Some("canceled_by_provider")
                }) {
                    return Ok(Self::stopped_record(t, true));
                }
                let now = rec.map_or(st, |t| t.state);
                return Err(DaemonError::Task(if now.is_terminal() {
                    format!("task {task_id} has already ended: it is {}", now.as_str())
                } else {
                    format!(
                        "task {task_id} is already being ended by the connector (a cap or a timeout)"
                    )
                }));
            }
            Err(e) => return Err(e.into()),
        };
        Ok(Self::stopped_record(&t, false))
    }

    /// The CLI's record of a stopped task: its state, reason and the
    /// cancel's flags as stored.
    fn stopped_record(t: &crate::store::TaskRecord, already_stopped: bool) -> control::StoppedTask {
        let flag = |k: &str| t.meta.get(k).and_then(Value::as_bool).unwrap_or(false);
        control::StoppedTask {
            task_id: t.task_id.clone(),
            state: t.state.as_str().to_owned(),
            reason: t
                .meta
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_owned),
            runtime_stopped: flag("runtime_stopped"),
            runtime_may_continue: flag("runtime_may_continue"),
            already_stopped,
        }
    }

    /// [`DaemonHandle::pause_sharing`]: the commit and the job, awaited.
    async fn pause_sharing(&self) -> Result<control::Paused, DaemonError> {
        let begun = self.begin_pause().await?;
        self.finish_pause(begun).await
    }

    /// The commit half of a pause: the pause is stored, the flag is set and
    /// every open task is marked `CANCELED`. The job stops them.
    async fn begin_pause(&self) -> Result<PauseBegun, DaemonError> {
        let wire = &self.sealer.wire;
        // Whether this connector was paused already; the CLI writes the
        // key itself before it queues the command, so the key alone says
        // nothing about that.
        let earlier = self.orch.sharing_paused();
        let stored = activity::read_paused(wire)?;
        let since = earlier.or(stored).unwrap_or_else(|| self.now());
        // Durable first: a connector that dies part way is still paused
        // when it starts, and cancels what is left then.
        if stored.is_none() {
            wire.set_meta(activity::SHARING_PAUSED_KEY, &since.to_string())?;
        }
        // #387 F1: the pause is durable (what `status.get` reads); say so
        // before the open tasks end, unless this connector was paused
        // already.
        if earlier.is_none() {
            self.events.sharing_changed(Some(since));
        }
        let job = self.orch.begin_pause_sharing(since).await?;
        Ok(PauseBegun {
            since,
            already_paused: earlier.is_some(),
            job,
        })
    }

    /// The end of a pause job.
    async fn finish_pause(&self, begun: PauseBegun) -> Result<control::Paused, DaemonError> {
        let canceled = Orchestrator::paused(begun.job).await?;
        Ok(control::Paused {
            since: self.orch.sharing_paused().unwrap_or(begun.since),
            already_paused: begun.already_paused,
            canceled,
        })
    }

    /// [`DaemonHandle::resume_sharing`].
    fn resume_sharing(&self) -> Result<control::Resumed, DaemonError> {
        // Paused on disk too (the CLI writes the key before it queues a
        // pause): a resume then changes what `status.get` reads.
        let stored = activity::read_paused(&self.sealer.wire)?.is_some();
        self.sealer.wire.delete_meta(activity::SHARING_PAUSED_KEY)?;
        let was_paused = self.orch.resume_sharing();
        // #387 F1.
        if was_paused || stored {
            self.events.sharing_changed(None);
        }
        Ok(control::Resumed { was_paused })
    }

    fn signing_device(&self) -> DeviceId {
        self.keys.device_id()
    }

    /// Run command `n`: the three safety ops return at their commit and
    /// answer when their job ends ([`commands::Run::Deferred`]); everything
    /// else is [`Self::command`], answered at once.
    async fn command_run(self: &Arc<Self>, n: i64, body: &Value) -> commands::Run {
        let op = body.get("op").and_then(Value::as_str);
        match op {
            Some(box_tasks::OP_START) => {
                let Some(tasks) = self.box_tasks.clone() else {
                    return commands::Run::Done(box_tasks::BoxTaskError::Unavailable.refusal());
                };
                let request = match box_tasks::parse_start_request(body) {
                    Ok(request) => request,
                    Err(err) => return commands::Run::Done(err.refusal()),
                };
                return self.deferred(async move {
                    match tasks.start(request).await {
                        Ok(record) => json!({"ok": true, "record": record}),
                        Err(err) => err.refusal(),
                    }
                });
            }
            Some("grant.revoke") => {
                if let Some(peer) = body
                    .get("peer")
                    .and_then(Value::as_str)
                    .and_then(|p| p.parse::<DeviceId>().ok())
                {
                    let reason = body.get("reason").and_then(Value::as_str).unwrap_or("");
                    return self.revoke_command(n, &peer, reason).await;
                }
            }
            Some(control::OP_TASK_STOP) => {
                let Some(task) = body.get("task").and_then(Value::as_str) else {
                    return commands::Run::Done(command_refusal(
                        cmd_code::NO_TASK_NAMED,
                        "no task named",
                        json!({}),
                    ));
                };
                let r = self.orch.begin_cancel_by_provider(task);
                let task = task.to_owned();
                return match r {
                    Err(e) => commands::Run::Done(stop_result(self.stopped_task(&task, Err(e)))),
                    Ok(job) => {
                        let me = Arc::clone(self);
                        self.deferred(async move {
                            let r = Orchestrator::stopped(job).await;
                            stop_result(me.stopped_task(&task, r))
                        })
                    }
                };
            }
            Some(control::OP_SHARING_PAUSE) => {
                return match self.begin_pause().await {
                    Err(e) => commands::Run::Done(command_refusal_of(&e)),
                    Ok(begun) => {
                        let me = Arc::clone(self);
                        self.deferred(async move {
                            match me.finish_pause(begun).await {
                                Ok(p) => {
                                    let mut v = json!(p);
                                    v["ok"] = json!(true);
                                    v
                                }
                                Err(e) => command_refusal_of(&e),
                            }
                        })
                    }
                };
            }
            // `pair.*`: the sharer's side of pairing ([`pair_invite`]).
            Some(op) if op.starts_with("pair.") => {
                if let Some(v) = self.pair_command(op, body).await {
                    return commands::Run::Done(v);
                }
            }
            _ => {}
        }
        commands::Run::Done(self.command_numbered(Some(n), body).await)
    }

    /// `grant.revoke` as a command: the commit, then a deferred result the
    /// job fills when it ends. The copies' sweep is a follow-up after the
    /// result, outside every worker.
    async fn revoke_command(
        self: &Arc<Self>,
        n: i64,
        peer: &DeviceId,
        reason: &str,
    ) -> commands::Run {
        // This command ran to the end of its job before, and the connector
        // died before its row was finished: say what it did, not "no grant".
        let key = format!("{REVOKE_DONE}{n}");
        if let Ok(Some(done)) = self.sealer.wire.meta(&key)
            && let Ok(mut v) = serde_json::from_str::<Value>(&done)
        {
            lock(&self.revoke_done).insert(n);
            v["already_revoked"] = json!(true);
            return commands::Run::Done(v);
        }
        let begun = match self.begin_revoke(n, peer, reason).await {
            Ok(b) => b,
            Err(e) => return commands::Run::Done(revoke_result(Err(e))),
        };
        let me = Arc::clone(self);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let answer = tokio::spawn(async move {
            let r = Self::finish_revoke(begun).await;
            let sweep = matches!(r, Ok(Revoked::Grant(..)));
            let result = revoke_result(r);
            // Before the row is finished: a connector that dies between the
            // job's end and the row's result answers a second run with this.
            if result["ok"] == true
                && me
                    .sealer
                    .wire
                    .set_meta(&format!("{REVOKE_DONE}{n}"), &result.to_string())
                    .is_ok()
            {
                lock(&me.revoke_done).insert(n);
            }
            // Tests: a crash between the job's end and the row's result.
            #[cfg(any(test, feature = "test-util"))]
            if me.test_commands
                && let Some(f) = &me.faults
            {
                f.pass_point("revoke_result").await;
            }
            let _ = tx.send(result);
            if sweep {
                // #425: the copy follows the grant's end (§ 4.4, § 4.9).
                me.sweep_copies().await;
            }
        });
        // A simulated process death ends it with the jobs.
        self.orch.track_job(answer.abort_handle());
        commands::Run::Deferred(rx)
    }

    /// A command's result that `fut` produces when its job ends. A panic in
    /// it drops the sender, and the executor answers "outcome unknown".
    fn deferred(
        &self,
        fut: impl std::future::Future<Output = Value> + Send + 'static,
    ) -> commands::Run {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let answer = tokio::spawn(async move {
            let _ = tx.send(fut.await);
        });
        self.orch.track_job(answer.abort_handle());
        commands::Run::Deferred(rx)
    }

    /// The stamp a `grant.issue` command began under (5a): the peer's epoch
    /// when it was queued, and, for a command that was already in the queue
    /// when this process started (a replay, decided by command number, not
    /// by the clock), the time it was queued. What cannot be read counts as
    /// a replay from the earliest time: refused when the peer's grant is
    /// revoked, never passed as a new call.
    fn issue_stamp_of(&self, n: i64, peer: &DeviceId) -> IssueStamp {
        let epoch = lock(&self.command_baselines)
            .get(&n)
            .filter(|(p, _)| p == peer)
            .map_or_else(|| self.peer_epoch(peer), |(_, e)| *e);
        let replay_from_ms = if n <= self.replay_upto_n {
            Some(
                self.sealer
                    .wire
                    .command_created_ms(n)
                    .ok()
                    .flatten()
                    .unwrap_or(i64::MIN),
            )
        } else {
            None
        };
        IssueStamp {
            epoch,
            replay_from_ms,
        }
    }

    #[allow(clippy::too_many_lines)] // one dispatch over the command ops
    async fn command_numbered(&self, n: Option<i64>, body: &Value) -> Value {
        let peer = body
            .get("peer")
            .and_then(Value::as_str)
            .and_then(|p| p.parse::<DeviceId>().ok());
        let op = body.get("op").and_then(Value::as_str);
        assert!(
            !(self.test_commands && op == Some("test.panic")),
            "test.panic"
        );
        // Tests: a command that waits at a named gate (`Faults`).
        #[cfg(any(test, feature = "test-util"))]
        if self.test_commands
            && op == Some("test.hold")
            && let Some(f) = &self.faults
        {
            let gate = body.get("gate").and_then(Value::as_str).unwrap_or("");
            f.pass_command_gate(gate).await;
            return json!({"ok": true, "gate": gate});
        }
        if let Some(outcome) = match op {
            Some("task.approve") => Some(ApprovalOutcome::Approved),
            Some("task.deny") => Some(ApprovalOutcome::Denied),
            _ => None,
        } {
            let Some(task) = body.get("task").and_then(Value::as_str) else {
                return command_refusal(cmd_code::NO_TASK_NAMED, "no task named", json!({}));
            };
            // B's note on a decline (#407), checked before anything is
            // looked up or changed. Only `task.deny` reads one (the file
            // queue ignores members an op does not take, as before).
            let given = body
                .get("note")
                .filter(|v| outcome == ApprovalOutcome::Denied && !v.is_null());
            let note = match given {
                None => None,
                Some(Value::String(raw)) => match crate::policy::DeclineNote::parse(raw) {
                    Ok(n) => n,
                    Err(e) => {
                        return command_refusal(
                            cmd_code::BAD_REQUEST,
                            e.to_string(),
                            json!({"member": "note"}),
                        );
                    }
                },
                Some(_) => {
                    return command_refusal(
                        cmd_code::BAD_REQUEST,
                        "`note` is a text",
                        json!({"member": "note"}),
                    );
                }
            };
            return match self.orch.store().task(task) {
                Ok(Some(t)) if t.state == batonly_core::a2a::TaskState::AuthRequired => {
                    // An approval names the view B was shown
                    // (`PendingApproval::view`); a denial needs none.
                    let decided = if outcome == ApprovalOutcome::Approved {
                        let Some(view) = body.get("view").and_then(Value::as_str) else {
                            return command_refusal(
                                "view_required",
                                "an approval names the view it approves (`view` from `connector pending`)",
                                json!({}),
                            );
                        };
                        let ack = body.get("unseen_ack").and_then(Value::as_bool) == Some(true);
                        // An approved card starts on the agent: once a
                        // restart for the owner's skills is decided it is
                        // not started (the restart would cut it off). It
                        // keeps waiting for the yes, answered at once so the
                        // queue and the socket say the same.
                        let Some(_admitting) = self.reload_gate.try_enter() else {
                            return command_refusal(
                                cmd_code::COMMAND_FAILED,
                                "the connector is starting again to apply the skills; the card still waits for your yes, so approve it again in a moment",
                                json!({}),
                            );
                        };
                        self.orch.approve_view(task, view, ack).await
                    } else {
                        self.orch.decline(task, note.as_ref()).await
                    };
                    match decided {
                        Ok(t) => json!({"ok": true, "task": {
                            "task_id": t.task_id, "state": t.state.as_str(),
                        }}),
                        Err(e) => command_refusal(e.code(), e.to_string(), e.params()),
                    }
                }
                Ok(Some(t)) => {
                    let mut v = command_refusal(
                        "not_awaiting_approval",
                        format!(
                            "task {task} is not waiting for approval: it is {}",
                            t.state.as_str()
                        ),
                        json!({"state": t.state.as_str()}),
                    );
                    v["state"] = json!(t.state.as_str());
                    v
                }
                Ok(None) => command_refusal("unknown_task", format!("no task {task}"), json!({})),
                Err(e) => command_refusal("store_error", e.to_string(), json!({})),
            };
        }
        let to_value = |r: Result<Value, DaemonError>| match r {
            Ok(mut v) => {
                v["ok"] = json!(true);
                v
            }
            Err(e) => command_refusal_of(&e),
        };
        // `grant.revoke`, `task.stop` and `sharing.pause` are split at their
        // commit and answered by their jobs ([`Self::command_run`]).
        match op {
            Some(control::OP_SHARING_RESUME) => {
                return to_value(self.resume_sharing().map(|r| json!(r)));
            }
            Some(control::OP_CONNECTOR_STOP) => return self.request_stop(),
            Some(supervise::OP_CLEAR_SET_ASIDE) => {
                return json!({"ok": true, "cleared": self.clear_set_aside()});
            }
            _ => {}
        }
        // `peer.confirm` and `reverify.*` ([`reverify`]).
        if let Some(op) = op
            && let Some(v) = self.reverify_command(op, body).await
        {
            return v;
        }
        // `peer.own.*` ([`own_device`]).
        if let Some(op) = op
            && let Some(v) = self.own_device_command(op, body).await
        {
            return v;
        }
        // `invite.*`: invite links ([`invites_ctl`], C12).
        if let Some(op) = op
            && let Some(v) = self.invite_command(op, body).await
        {
            return v;
        }
        // `notice.close` and `peer.name`: the owner's notices and the name
        // the owner typed ([`owner_notices`], C49); `notice.check_again`
        // ([`one_friend`], C17).
        if let Some(op) = op
            && let Some(v) = self.owner_notice_command(op, body)
        {
            return v;
        }
        // `relay.erase.preview` and `relay.erase` ([`erase`]).
        match op {
            Some(erase::OP_PREVIEW) => return self.erase_preview(),
            // `confirmed: true` was checked by the executor before this
            // ran (`commands::confirm_refusal`): without it, `not_confirmed`.
            Some(erase::OP_ERASE) => {
                let plan = body.get("plan_id").and_then(Value::as_str).unwrap_or("");
                return self.relay_erase(plan).await;
            }
            _ => {}
        }
        // `sharing.remove_all`: "Remove everyone's access" ([`remove_all`], C52).
        if op == Some(remove_all::OP_REMOVE_ALL) {
            return self.remove_all().await;
        }
        // `peer.remove`: B's user unpairs ([`peers`]).
        if op == Some(peers::OP_UNPAIR) {
            let Some(peer) = peer else {
                return command_refusal(cmd_code::NO_PEER_NAMED, "no peer named", json!({}));
            };
            // The command names the pin the person was shown; one that
            // names none (not `batonly pair remove`'s) is refused.
            let Some(expected) = peers::command_pin(body) else {
                return command_refusal(
                    cmd_code::UNPAIRING_NAMES_NO_PIN,
                    "the unpairing names no pin; run `batonly pair remove` again",
                    json!({}),
                );
            };
            return match self.unpair_by_user(&peer, expected).await {
                Ok(u) => {
                    let mut v = json!(u);
                    v["ok"] = json!(true);
                    v["peer"] = json!(peer);
                    v
                }
                Err(e) => command_refusal_of(&e),
            };
        }
        // `instance.*`: B's commands for per-requester copies (#425, § 4.8).
        if let Some(op) = op
            && let Some(v) = self.instance_command(op, body).await
        {
            return v;
        }
        // `starter.*`: B's starter-task controls ([`starter_ctl`]).
        if let Some(op) = op
            && let Some(v) = self.starter_command(op, body)
        {
            return v;
        }
        // C19: the owner's skills and "Something else" (`confirmed` was
        // checked by the executor for the ops that widen).
        if let Some(op) = op
            && let Some(v) = self.owner_skill_command(op, body).await
        {
            return v;
        }
        // C27: the owner's lookup switch (`confirmed` was checked by the
        // executor for `sharing.lookups_on`).
        if let Some(op) = op
            && let Some(v) = self.lookups_command(op, body).await
        {
            return v;
        }
        // `config.update` and `config.undo` (#387 PR H2): `confirmed` was
        // checked by the executor before this ran. File I/O, so off the
        // async threads.
        #[cfg(any(unix, windows))]
        if let Some(op @ ("config.update" | "config.undo")) = op {
            if self.other_config_file
                && let config_ops::OpError::Refused(v) = config_ops::other_file()
            {
                return v;
            }
            let dir = self.data_dir.clone();
            let (op, body) = (op.to_owned(), body.clone());
            return tokio::task::spawn_blocking(move || {
                config_ops::write::command(&dir, &op, &body)
            })
            .await
            .unwrap_or_else(|_| {
                command_refusal(
                    cmd_code::COMMAND_FAILED,
                    "the connector failed while writing its settings",
                    json!({}),
                )
            });
        }
        // `identity.*`: B's own device key change ([`own_rotation_ctl`]).
        if let Some(op) = op
            && let Some(v) = self.rotation_command(op, body).await
        {
            return v;
        }
        // `box.task.*`: the live box task path ([`box_tasks`]); start is
        // handled in `command_run` as a deferred job.
        if let Some(op) = op
            && let Some(v) = self.box_task_command(op, body)
        {
            return v;
        }
        let r = match (op, peer) {
            (Some("grant.issue"), Some(peer)) => {
                // The parser `grant.preview` uses too.
                match grant_preview::parse_grant_spec(body.get("spec")) {
                    Ok(spec) => {
                        let queued = n.map(|n| self.issue_stamp_of(n, &peer));
                        self.issue_grant_noting(&peer, &spec, queued).await
                    }
                    Err(refusal) => return refusal,
                }
            }
            (Some("grant.issue" | "grant.revoke"), None) => {
                return command_refusal(cmd_code::NO_PEER_NAMED, "no peer named", json!({}));
            }
            _ => {
                return command_refusal(cmd_code::UNKNOWN_COMMAND, "unknown command", json!({}));
            }
        };
        match r {
            Ok((g, warnings)) => {
                let mut v = json!({"ok": true, "grant": g.to_value()});
                if !warnings.is_empty() {
                    v["warnings"] = json!(warnings);
                }
                // What free tasks could cost B (starter-tasks.md § 9).
                if let Some(e) = config::starter_exposure(&g, &self.orch.starter_budget_usd()) {
                    v["starter_exposure"] = json!(e);
                }
                v
            }
            Err(e) => command_refusal_of(&e),
        }
    }

    /// `instance.list`, `instance.export`, `instance.reset`,
    /// `instance.retry` and `instance.purge` (instances.md § 4.8); `None`
    /// for another op.
    async fn instance_command(&self, op: &str, body: &Value) -> Option<Value> {
        if !op.starts_with("instance.") {
            return None;
        }
        let Some(c) = &self.copies else {
            return Some(command_refusal(
                "no_copies",
                "no agent of this connector has isolation = \"per_requester\"",
                json!({}),
            ));
        };
        let who = body.get("instance").and_then(Value::as_str).unwrap_or("");
        let r = match op {
            "instance.list" => c.list_with_runtime().await,
            "instance.export" => match body.get("out").and_then(Value::as_str) {
                Some(out) => c.export(who, Path::new(out)).await,
                None => {
                    return Some(command_refusal(
                        cmd_code::BAD_REQUEST,
                        "instance export needs --out",
                        json!({}),
                    ));
                }
            },
            "instance.reset" => {
                let ops = GrantOps::new(self.grant_ops.lock().await);
                let r = c.reset(&ops, who).await;
                drop(ops);
                // A reset is a new copy: a new epoch on the card.
                if let Ok(v) = &r
                    && let Some(dev) = v
                        .get("peer")
                        .and_then(Value::as_str)
                        .and_then(|p| p.parse::<DeviceId>().ok())
                    && let Err(e) = self.send_cards(&dev, Cause::Own, &[])
                {
                    batonly_core::elog!("batonly-connector: cards for {dev}: {e}");
                }
                r
            }
            "instance.retry" => {
                let ops = GrantOps::new(self.grant_ops.lock().await);
                c.retry(&ops, who).await
            }
            "instance.purge" => {
                let force = body.get("force").and_then(Value::as_bool) == Some(true);
                let ops = GrantOps::new(self.grant_ops.lock().await);
                c.purge(&ops, who, force).await
            }
            _ => {
                return Some(command_refusal(
                    cmd_code::UNKNOWN_COMMAND,
                    format!("unknown command {op}"),
                    json!({}),
                ));
            }
        };
        Some(match r {
            Ok(mut v) => {
                v["ok"] = json!(true);
                v
            }
            Err(e) => command_refusal_of(&e),
        })
    }

    async fn sleep_or_stop(&self, d: Duration) {
        let mut stop = self.stop.subscribe();
        let _ = tokio::time::timeout(d, until_set(&mut stop)).await;
    }
}

impl DaemonHandle {
    /// Replace the device identity every holder shares, as a key change's
    /// promotion will at the next start (tests: that all holders switch at
    /// once).
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub fn replace_identity_for_test(&self, identity: DeviceIdentity) {
        self.shared.sealer.keys.replace(identity);
    }

    /// What a friend's stale card pass makes the connector do: the
    /// orchestrator's cards hook ([`crate::orchestrator::CardsHook::send_cards`])
    /// as the daemon installs it (tests: the rate bound of the real path).
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub fn stale_card_pass_for_test(&self, peer: &DeviceId) {
        use crate::orchestrator::CardsHook as _;
        DaemonCards(Arc::downgrade(&self.shared)).send_cards(peer, None);
    }

    /// Record that the cards last sealed to `peer` for `agent` were
    /// others (tests: a card that changed since).
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub fn forget_sent_card_for_test(&self, peer: &DeviceId, agent: &str) {
        self.shared
            .sealer
            .wire
            .set_meta(&Shared::card_fp_key(peer, agent), "other")
            .unwrap();
    }

    /// The Mode 3 stream transport the relay loop built from the last
    /// `hello` (tests: that it takes its key from the shared handle and
    /// asks the sign-in guard).
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    #[must_use]
    pub fn stream_transport_for_test(
        &self,
    ) -> Option<Arc<crate::mode3::relay_transport::RelayTunnelTransport>> {
        self.shared.mode3.transport()
    }

    /// Ask the connector to stop and exit with [`EXIT_ROTATED`]: its device
    /// key was changed, and every holder of the old key is left behind by a
    /// restart on the new one (#279, plan § 2.3 step 7). Nothing calls it
    /// without a key change.
    pub fn exit_for_rotation(&self) {
        self.shared.rotation_exit.send_replace(true);
    }

    /// Begin a rotation of this device's own key ([`own_rotation`], steps 0
    /// and 1). The CLI's `identity rotate` (PR 4) asks for it; nothing else
    /// does.
    ///
    /// # Errors
    ///
    /// A refusal with nothing changed ([`DaemonError::Rotation`]).
    pub async fn rotation_begin(&self) -> Result<own_rotation::RotationStatus, DaemonError> {
        self.shared.rotation_begin().await
    }

    /// Carry the rotation on as far as it goes now, as the ticker does.
    ///
    /// # Errors
    ///
    /// The rows or the key store cannot be read, or do not belong together.
    pub async fn rotation_advance(&self) -> Result<own_rotation::Stage, DaemonError> {
        self.shared.rotation_advance().await
    }

    /// Steps 3a and 3b of the key change: stop serving, settle, then send
    /// the notices ([`own_rotation_send`]). The key change task does this by
    /// itself once every peer is allowlisted; this is for a caller that
    /// wants it now.
    ///
    /// # Errors
    ///
    /// The rows or the key store cannot be read, or do not belong together.
    pub async fn rotation_send(&self) -> Result<own_rotation::Stage, DaemonError> {
        self.shared.rotation_send().await
    }

    /// `identity discard`: throw the key change away while nothing was sent.
    ///
    /// # Errors
    ///
    /// No key change; it was sent or is finished; the rows or the key store
    /// fail.
    pub async fn rotation_discard(&self) -> Result<(), DaemonError> {
        self.shared.rotation_discard().await
    }

    /// Where the rotation stands, or `None`.
    ///
    /// # Errors
    ///
    /// The rows cannot be read.
    pub fn rotation_status(&self) -> Result<Option<own_rotation::RotationStatus>, DaemonError> {
        self.shared.rotation_status()
    }

    /// How many times the old mailbox was read to the end for the key
    /// change (step 5), by the relay loop on its session.
    #[must_use]
    pub fn rotation_drains(&self) -> u32 {
        self.shared
            .rotation_drains
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Stop waiting for `peer` (`identity exclude`).
    ///
    /// # Errors
    ///
    /// No rotation, or the core refuses.
    pub fn rotation_exclude(&self, peer: &DeviceId) -> Result<(), DaemonError> {
        self.shared.rotation_exclude(peer)
    }

    /// What the supervisor reports now: task restarts, tasks down, inbox
    /// rows set aside ([`supervise::Health`]).
    #[must_use]
    pub fn health(&self) -> supervise::Health {
        self.shared.health_now()
    }

    /// This device.
    #[must_use]
    pub fn device_id(&self) -> DeviceId {
        self.shared.signing_device()
    }

    /// The orchestrator, for inspection and B's own actions (approvals,
    /// cancels). Issue grants with [`Self::issue_grant`], not the
    /// orchestrator's own `issue_grant`, which skips the one-requester rule
    /// ([`crate::sharing`]) and runtime provisioning.
    #[must_use]
    pub fn orchestrator(&self) -> &Orchestrator {
        &self.shared.orch
    }

    /// Tests: the model proxy wrapper copies' sessions run through (their
    /// profiles are registered on its [`ProxyMode2::proxy`]).
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    #[must_use]
    pub fn copy_proxy(&self) -> Option<Arc<crate::mode2::ProxyMode2>> {
        self.shared.copy_proxy.clone()
    }

    /// Tests: the copies' runtime tick, now (the router's housekeeping and
    /// the copies a live check suspended failed through the manager), as the
    /// minute tick does.
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub async fn tick_copies_now(&self) {
        if let Some(c) = &self.shared.copies {
            c.tick().await;
        }
    }

    /// Tests: the 10-minute measure of the copies, now (`ready` and
    /// `retained` copies measured, `instance_full` applied at idle points).
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub async fn measure_copies_now(&self) {
        if let Some(c) = &self.shared.copies {
            c.measure_all().await;
        }
    }

    /// Tests: the copy fails mid-run with `instance_full` (as the manager's
    /// `fail` does), through the connector's own path.
    ///
    /// # Errors
    ///
    /// The manager's refusal.
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub async fn fail_copy_now(&self, id: &crate::instances::InstanceId) -> Result<(), String> {
        let Some(c) = &self.shared.copies else {
            return Err("no copies".into());
        };
        let ops = GrantOps::new(self.shared.grant_ops.lock().await);
        let f = crate::instances::Failure {
            code: crate::instances::FailureCode::RuntimeWriteFailed,
            params: serde_json::Map::new(),
        };
        c.fail_copy(&ops, id, f)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// The wire store, for inspection.
    #[must_use]
    pub fn wire(&self) -> &WireStore {
        &self.shared.sealer.wire
    }

    /// Tests: whether the inbox dispatcher has decided on row `n` yet (it
    /// has seen it and the row is not finished).
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn inbox_row_seen(&self, n: i64) -> bool {
        self.shared
            .inbox_seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&n)
    }

    /// Tests: `peer`'s epoch, which grows at every revoke of it.
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn peer_epoch(&self, peer: &DeviceId) -> u64 {
        self.shared.peer_epoch(peer)
    }

    /// Tests: the epoch of the peer slow command `n` names, as it was when
    /// `n` was queued (`None` once the command has ended).
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn command_baseline(&self, n: i64) -> Option<(DeviceId, u64)> {
        self.shared.command_baseline(n)
    }

    /// Tests: decide a restart for the owner's skills now, as the skills
    /// watch does at a quiet moment (`owner_skills_ops::ReloadGate`): from
    /// then on new cards wait in the inbox and an approval is answered
    /// `command_failed`. Whether it was decided (not while a card is with
    /// the agent or being admitted).
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn decide_skills_restart(&self) -> bool {
        self.shared.decide_skills_restart()
    }

    /// Tests: how many Mode 2 keys the connector holds in memory for
    /// envelopes not acted on yet.
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn held_key_count(&self) -> usize {
        self.shared
            .held_keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Issue (or re-issue as a new revision) the grant for a paired A, and
    /// send it with the Agent Cards.
    ///
    /// # Errors
    ///
    /// Unknown peer, an invalid request, or a store failure.
    pub async fn issue_grant(
        &self,
        peer: &DeviceId,
        spec: &GrantSpec,
    ) -> Result<Grant, DaemonError> {
        self.shared.issue_grant(peer, spec).await
    }

    /// B's `starter.*` command ([`starter_ctl`]), as the command queue runs
    /// it: `{"op": "starter.status"}`, `{"op": "starter.reset", "peer":
    /// <device>, "agent_id": <id>}`, ...
    pub fn starter_command(&self, body: &Value) -> Value {
        let op = body.get("op").and_then(Value::as_str).unwrap_or("");
        self.shared.starter_command(op, body).unwrap_or_else(|| {
            command_refusal(
                cmd_code::UNKNOWN_COMMAND,
                "not a starter command",
                json!({}),
            )
        })
    }

    /// B's `instance.*` command (#425, § 4.8), as the command queue runs
    /// it: `{"op": "instance.list"}`, `{"op": "instance.purge", "instance":
    /// <id or peer>, "force": bool}`, ...
    pub async fn instance_command(&self, body: &Value) -> Value {
        let op = body.get("op").and_then(Value::as_str).unwrap_or("");
        self.shared
            .instance_command(op, body)
            .await
            .unwrap_or_else(|| {
                command_refusal(
                    cmd_code::UNKNOWN_COMMAND,
                    "not an instance command",
                    json!({}),
                )
            })
    }

    /// Revoke A's grant (grant.md § Revocation).
    ///
    /// # Errors
    ///
    /// No live grant, or an orchestrator failure.
    pub async fn revoke_grant(&self, peer: &DeviceId, reason: &str) -> Result<Grant, DaemonError> {
        self.shared.revoke_grant(peer, reason).await
    }

    /// B's user unpairs `peer` (pairing.md § Unpairing): its grant is
    /// revoked, it is sent `pair.remove`, and it is forgotten and taken
    /// off the relay allowlist. The [`OP_UNPAIR`] command does this for
    /// `batonly pair remove` on B's computer. Running it again changes
    /// nothing.
    ///
    /// # Errors
    ///
    /// The device's pin can't be read (nothing is changed), or the store
    /// fails.
    pub async fn unpair(&self, peer: &DeviceId) -> Result<Unpaired, DaemonError> {
        self.shared
            .unpair_by_user(peer, peers::PinShown::Unchecked)
            .await
    }

    /// Only the first step of [`Self::unpair`]: the record that B's user
    /// unpairs `peer`, as a stop right after it would leave it. Returns
    /// whether it is paired. For tests of the tick finishing it.
    ///
    /// # Errors
    ///
    /// As [`Self::unpair`].
    #[doc(hidden)]
    pub fn record_unpairing(&self, peer: &DeviceId) -> Result<bool, DaemonError> {
        Ok(matches!(
            self.shared
                .record_unpairing(peer, peers::PinShown::Unchecked)?,
            peers::Recorded::Row(_)
        ))
    }

    /// Only the first step of B's erase of its relay data for `peer`: its
    /// unpairing record, as a stop right after it would leave it. For
    /// tests of the next start cancelling it.
    ///
    /// # Errors
    ///
    /// As [`Self::unpair`].
    #[doc(hidden)]
    pub fn record_erase_unpairing(&self, peer: &DeviceId) -> Result<bool, DaemonError> {
        Ok(matches!(
            self.shared.record_unpairing_as(
                peer,
                peers::PinShown::Unchecked,
                true,
                peers::Telling::Removed
            )?,
            peers::Recorded::Row(_)
        ))
    }

    /// Whether admission refuses everything from `peer` now (an unverified
    /// or unpairing pair). For tests.
    #[doc(hidden)]
    #[must_use]
    #[cfg(any(test, feature = "test-util"))]
    pub fn admission_refused(&self, peer: &DeviceId) -> bool {
        self.shared.sealer.unverified(peer)
    }

    /// The relay's ok to the erase, as a stop right after it would leave
    /// it. For tests.
    #[doc(hidden)]
    pub fn mark_erase_ok(&self, peer: &DeviceId) {
        self.shared.mark_erase_ok_hook(peer);
    }

    /// Finish the unpairings by B's user a stop interrupted, as the tick
    /// does. For tests.
    #[doc(hidden)]
    pub async fn resume_unpairings(&self) {
        self.shared.resume_unpairings().await;
    }

    /// B's user starts re-checking a peer's rotated device key: a
    /// re-verification with the new key (pairing.md § Key rotation). The
    /// old key's grant is re-issued to it only when B's user confirms
    /// matching words ([`Self::reverify_decide`]). The `peer.confirm`
    /// command does this for `batonly pair confirm`.
    ///
    /// It trusts nothing itself: the key stays unverified, and admission
    /// refuses its tasks, until B's user confirms matching words.
    ///
    /// # Errors
    ///
    /// The peer is not waiting for a re-check, or a re-verification with it
    /// is already running.
    pub fn confirm_peer(&self, peer: &DeviceId) -> Result<reverify::ReverifyView, DaemonError> {
        self.shared.confirm_peer(peer)
    }

    /// Re-issue the grant of a rotated key B's user re-verified, when that
    /// failed before (`peer.confirm` on a re-verified key does this).
    /// Returns the grant re-issued, by this call or by the tick's own retry
    /// meanwhile; `None` if no rotation waited, or the old grant is gone or
    /// expired.
    ///
    /// # Errors
    ///
    /// The key was paired again since its rotation (that pair gets no grant
    /// from before), it is not re-verified, or issuing failed.
    pub async fn finish_rotation(&self, peer: &DeviceId) -> Result<Option<Grant>, DaemonError> {
        let rotating = self.shared.pending_rotation(peer).is_some();
        self.shared.finish_confirmed_rotation(peer, rotating).await
    }

    /// [`Self::finish_rotation`] as a decision's last step: `rotating` is
    /// whether a rotation waited for `peer` before the decision. For tests
    /// of the tick finishing the rotation first.
    #[doc(hidden)]
    pub async fn finish_decided_rotation(
        &self,
        peer: &DeviceId,
        rotating: bool,
    ) -> Result<Option<Grant>, DaemonError> {
        self.shared.finish_decided_rotation(peer, rotating).await
    }

    /// The tick's try at finishing `peer`'s re-verified rotation, as the
    /// tick makes it once it holds the grant lock (tests of a tick that
    /// found its try due while B's user confirmed). `false`: no try was
    /// made, another one was within the retry interval. Tests only
    /// (`test-util` feature).
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub async fn retry_rotation(&self, peer: &DeviceId) -> Result<bool, DaemonError> {
        Ok(!matches!(
            self.shared.retry_rotation(peer).await?,
            peers::RotationEnd::NotDue
        ))
    }

    /// B's user starts re-verifying `peer` (`reverify.start`).
    ///
    /// # Errors
    ///
    /// Not paired, or a session with it is running.
    pub fn reverify_start(&self, peer: &DeviceId) -> Result<reverify::ReverifyView, DaemonError> {
        self.shared.reverify_start(peer)
    }

    /// B's user answers `peer`'s request `session` (`reverify.respond`).
    ///
    /// # Errors
    ///
    /// No request `session` from `peer` is waiting.
    pub fn reverify_respond(
        &self,
        peer: &DeviceId,
        session: &Uuid7,
        accept: bool,
    ) -> Result<reverify::ReverifyView, DaemonError> {
        self.shared.reverify_respond(peer, session, accept)
    }

    /// B's user compared the `words` shown for `session` (`reverify.decide`);
    /// a match with a rotated key re-issues its grant. Returns the view,
    /// and the grant re-issued, if any, or why re-issuing failed (the
    /// decision stands, and the tick retries the re-issue).
    ///
    /// # Errors
    ///
    /// Those words are not on screen for `session`; a store failure.
    pub async fn reverify_decide(
        &self,
        peer: &DeviceId,
        session: &Uuid7,
        matched: bool,
        words: &[String],
    ) -> Result<(reverify::ReverifyView, Result<Option<Grant>, DaemonError>), DaemonError> {
        let rotating = self.shared.pending_rotation(peer).is_some();
        let decided = self.shared.reverify_decide(peer, session, matched, words);
        self.shared.cancel_flagged_tasks().await;
        self.shared.sync_own_device().await;
        let (v, verified) = decided?;
        let g = if verified {
            self.shared.finish_decided_rotation(peer, rotating).await
        } else {
            Ok(None)
        };
        Ok((v, g))
    }

    /// Whether `peer` needs pairing again: its pinned encryption key can't be
    /// used (`PeerRecord::enc_key_invalid`), so nothing is sent to it and
    /// its tasks are refused (`peer_key_unusable`).
    #[must_use]
    pub fn key_invalid(&self, peer: &DeviceId) -> bool {
        self.shared.sealer.key_invalid(peer)
    }

    /// Whether this device holds the pair with `peer` as own-device
    /// (pairing.md § Own devices): its user marked it, confirmed at a
    /// terminal for this pin (the confirmation is in the store), and the
    /// pair is verified with the version 2 code. Mode 3 runs only for such
    /// a pair.
    #[must_use]
    pub fn holds_own_device(&self, peer: &DeviceId) -> bool {
        self.shared.holds_own_device(peer)
    }

    /// B's user marks `peer` as their own device, having confirmed it for
    /// the record `shown` (the `peer.own.set` command does this for
    /// `batonly connector own`, after a person confirmed at a terminal). Returns
    /// whether the pair was marked already.
    ///
    /// # Errors
    ///
    /// The pair is not verified with the version 2 code, its record is not
    /// the one shown or can't be read or saved. Nothing is marked then.
    pub async fn set_own_device(
        &self,
        peer: &DeviceId,
        shown: &own_device::Shown,
    ) -> Result<bool, own_device::Refusal> {
        let already = self.shared.set_own_device(peer, shown)?;
        self.shared.sync_own_device().await;
        Ok(already)
    }

    /// B's user withdraws the own-device mark for `peer` (`peer.own.clear`,
    /// `batonly connector own --clear`): its open Mode 3 tasks end, and its
    /// cards are sent again.
    pub async fn clear_own_device(&self, peer: &DeviceId) -> own_device::Cleared {
        let cleared = self
            .shared
            .clear_own_device(peer, own_device::Why::Withdrawn);
        self.shared.end_mode3_tasks_of(peer, None).await;
        self.shared.sync_own_device().await;
        cleared
    }

    /// The view of `peer`'s re-verification, if any.
    #[must_use]
    pub fn reverify_view(&self, peer: &DeviceId) -> Option<reverify::ReverifyView> {
        self.shared.reverify_view(peer)
    }

    /// The grant issued to `peer`, if any.
    ///
    /// # Errors
    ///
    /// A store failure.
    pub fn grant_for(&self, peer: &DeviceId) -> Result<Option<Grant>, DaemonError> {
        self.shared.grant_for(peer)
    }

    /// The live box task commands as JSON: `box.task.start`,
    /// `box.task.history`, `box.task.usage`, `box.task.stop`,
    /// `box.task.cancel` and `box.task.kill`. Every admission goes through
    /// the server-side [`box_tasks::BoxTasks`] control layer.
    pub async fn box_task_command(&self, body: &Value) -> Value {
        let op = body.get("op").and_then(Value::as_str).unwrap_or("");
        if op == box_tasks::OP_START {
            return self.shared.box_task_start(body).await;
        }
        self.shared.box_task_command(op, body).unwrap_or_else(|| {
            command_refusal(
                cmd_code::UNKNOWN_COMMAND,
                "not a box task command",
                json!({}),
            )
        })
    }

    /// Start one box task through the live policy/history/control path.
    ///
    /// # Errors
    ///
    /// [`box_tasks::BoxTaskError`]: no runner configured, a policy refusal,
    /// bad ids/paths or history/record I/O.
    pub async fn box_task_start(
        &self,
        request: box_task_run::TaskRequest,
    ) -> Result<box_task_run::TaskRecord, box_tasks::BoxTaskError> {
        self.shared.box_tasks()?.start(request).await
    }

    /// List a friend's live box task history newest first.
    ///
    /// # Errors
    ///
    /// [`box_tasks::BoxTaskError`]: no runner configured, bad id or corrupt
    /// history.
    pub fn box_task_history(
        &self,
        friend_id: &str,
    ) -> Result<Vec<crate::box_task_control::TaskHistoryEntry>, box_tasks::BoxTaskError> {
        self.shared.box_tasks()?.history(friend_id)
    }

    /// Today's UTC box task usage for a friend.
    ///
    /// # Errors
    ///
    /// [`box_tasks::BoxTaskError`]: no runner configured, bad id or corrupt
    /// history.
    pub fn box_task_usage(
        &self,
        friend_id: &str,
    ) -> Result<crate::box_task_control::DailyUsage, box_tasks::BoxTaskError> {
        self.shared.box_tasks()?.usage(friend_id)
    }

    /// Gracefully stop a running box task.
    ///
    /// # Errors
    ///
    /// [`box_tasks::BoxTaskError`]: no runner configured, bad id, task not
    /// running or control-layer failure.
    pub fn box_task_stop(
        &self,
        friend_id: &str,
        task_id: &str,
    ) -> Result<crate::box_task_control::StopOutcome, box_tasks::BoxTaskError> {
        self.box_task_stop_with(friend_id, task_id, crate::box_task_control::StopKind::Stop)
    }

    /// Cancel a running box task (same graceful stop as
    /// [`Self::box_task_stop`]).
    ///
    /// # Errors
    ///
    /// As [`Self::box_task_stop`].
    pub fn box_task_cancel(
        &self,
        friend_id: &str,
        task_id: &str,
    ) -> Result<crate::box_task_control::StopOutcome, box_tasks::BoxTaskError> {
        self.box_task_stop_with(friend_id, task_id, crate::box_task_control::StopKind::Stop)
    }

    /// Force-kill a running box task's process group.
    ///
    /// # Errors
    ///
    /// As [`Self::box_task_stop`].
    pub fn box_task_kill(
        &self,
        friend_id: &str,
        task_id: &str,
    ) -> Result<crate::box_task_control::StopOutcome, box_tasks::BoxTaskError> {
        self.box_task_stop_with(friend_id, task_id, crate::box_task_control::StopKind::Kill)
    }

    fn box_task_stop_with(
        &self,
        friend_id: &str,
        task_id: &str,
        kind: crate::box_task_control::StopKind,
    ) -> Result<crate::box_task_control::StopOutcome, box_tasks::BoxTaskError> {
        self.shared.box_tasks()?.stop_with(friend_id, task_id, kind)
    }

    /// Tell the live box task service an installed agent changed, so its
    /// probe gate can re-probe fail-closed before the next task.
    ///
    /// # Errors
    ///
    /// [`box_tasks::BoxTaskError`]: no runner configured or the probe
    /// failed (`box_task_probe_failed`).
    pub async fn box_task_agent_updated(&self) -> Result<(), box_tasks::BoxTaskError> {
        self.shared.box_tasks()?.agent_updated().await
    }

    /// B stops one of A's tasks (#388): it ends `CANCELED` with
    /// `canceled_by_provider` through the same stop as A's cancel (Mode 2
    /// proxy, runtime, usage record, `credential.release`), and A is told.
    /// The `task.stop` command does this for `batonly connector stop`.
    ///
    /// # Errors
    ///
    /// [`DaemonError::Task`]: no such task, it already ended, or the
    /// connector is ending it (a cap or timeout); store failures.
    pub async fn stop_task(&self, task_id: &str) -> Result<control::StoppedTask, DaemonError> {
        self.shared.stop_task(task_id).await
    }

    /// "Stop sharing now" (#389): every new task is refused with
    /// `sharing_paused` until [`Self::resume_sharing`], and every open task
    /// is canceled with `sharing_paused` the same way as
    /// [`Self::stop_task`]. Grants and pairings are kept. Persisted in the
    /// wire store, so it holds across restarts. Pausing again cancels
    /// anything still open and keeps the first pause's time.
    ///
    /// # Errors
    ///
    /// Store failures (the pause is kept once written).
    pub async fn pause_sharing(&self) -> Result<control::Paused, DaemonError> {
        self.shared.pause_sharing().await
    }

    /// "Resume sharing": new tasks are admitted again. Tasks the pause
    /// canceled or rejected stay so and are not resubmittable; A sends
    /// them again as new tasks.
    ///
    /// # Errors
    ///
    /// A wire store failure.
    pub fn resume_sharing(&self) -> Result<control::Resumed, DaemonError> {
        self.shared.resume_sharing()
    }

    /// The start-up warning about agents more than one requester holds a
    /// live grant on (grants from before one requester per agent was
    /// enforced, #283), if there were any and B has not opted in.
    #[must_use]
    pub fn sharing_warning(&self) -> Option<String> {
        self.shared.sharing_warning.clone()
    }

    /// What the restart reconciliation did, once it has run.
    #[must_use]
    pub fn last_reconcile(&self) -> Option<crate::orchestrator::ReconcileReport> {
        self.shared
            .last_reconcile
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// How many ticks have run, so a test can wait for the first one (it
    /// runs as soon as the daemon is ready) before setting state up that a
    /// tick would act on.
    #[doc(hidden)]
    #[must_use]
    pub fn ticks(&self) -> u64 {
        self.shared.ticks.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// #409: passes of the expiry release that have finished (tests).
    #[doc(hidden)]
    #[must_use]
    pub fn expiry_runs(&self) -> u64 {
        self.shared
            .expiry_runs
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The number of passes both the ticker and the safety task have run
    /// (the lesser of the two): a test that means "the first pass is done"
    /// or "a few passes ran" waits on this, not on [`Self::ticks`] alone,
    /// since the unpairing resume and the revocation retries run on the
    /// safety task.
    #[doc(hidden)]
    #[must_use]
    pub fn passes(&self) -> u64 {
        self.ticks().min(self.safety_ticks())
    }

    /// How many passes the safety task has run (tests).
    #[doc(hidden)]
    #[must_use]
    pub fn safety_ticks(&self) -> u64 {
        self.shared
            .safety_ticks
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many `tunnel.offer` stream secrets are held in memory, waiting
    /// for their offer to be acted on (tests).
    #[doc(hidden)]
    #[must_use]
    pub fn held_stream_secrets(&self) -> usize {
        self.shared
            .held_secrets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Re-read the peer files now, as the tick does (tests).
    #[doc(hidden)]
    pub fn reload_peers(&self) {
        self.shared.reload_peers();
    }

    /// How many pushes to `peer` the relay refused since the daemon started
    /// (tests and diagnostics).
    #[doc(hidden)]
    #[must_use]
    pub fn refused_pushes(&self, peer: &DeviceId) -> u64 {
        self.shared.sealer.refusals.refused_count(peer.as_str())
    }

    /// Whether what `peer` drew is held after `relay.rate_limited` (#572;
    /// tests and diagnostics).
    #[doc(hidden)]
    #[must_use]
    pub fn drawn_held(&self, peer: &DeviceId) -> bool {
        self.shared
            .sealer
            .holds
            .held(peer.as_str(), std::time::Instant::now())
    }

    /// Seal an arbitrary payload for a paired peer (tests).
    #[doc(hidden)]
    #[must_use]
    pub fn send_raw(&self, to: &DeviceId, kind: &str, body: Map<String, Value>) -> bool {
        self.shared
            .sealer
            .send(to, None, kind, body, Cause::Own)
            .is_ok()
    }

    /// A function that runs in a receive between its open and its commit
    /// (`None` clears it). For tests that change the pairing there.
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-util"))]
    pub fn set_receive_gate(&self, gate: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self
            .shared
            .receive_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = gate;
    }

    /// The loaded pin of `peer`. For tests.
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn pin_of(&self, peer: &DeviceId) -> Option<PeerRecord> {
        self.shared.sealer.peer(peer)
    }

    /// Edit the loaded pin of `peer` in place, as a flag update does. In
    /// memory only: the tick's reload can put the file's record back before
    /// a commit. That changes no outcome the tests check: a flag or relay
    /// edit and the reload's reinstall are both the same pairing, and a key
    /// edit is another pairing whether or not the reload follows (#1220).
    /// For tests.
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-util"))]
    pub fn edit_pin(&self, peer: &DeviceId, f: impl FnOnce(&mut PeerRecord)) {
        if let Some(mut r) = self
            .shared
            .sealer
            .peers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(peer)
        {
            f(&mut r);
        }
    }

    /// Install `rec` as a reload does (in memory only, as
    /// [`Self::edit_pin`]). For tests.
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-util"))]
    pub fn install_pin(&self, rec: PeerRecord) {
        self.shared
            .sealer
            .peers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(rec.device_id.clone(), rec);
    }

    /// Forget `peer`'s pin as an unpair does (`forget_peer`): the loaded pin
    /// and its file go together, under `peer_files`. A removal from memory
    /// alone is not one: the tick's reload, which reads the files and then
    /// installs what it read, put the pin back as another pairing when it
    /// read before the removal and installed after it, and a commit in
    /// between answered `StoreFailed`, not `Dropped` (#1220). The lock,
    /// which a reload takes first, makes a reload under way finish before
    /// the removal; the file's deletion keeps every later reload from
    /// reading the pin back, so a later delivery is dropped too.
    ///
    /// Only the part of an unpair a receive depends on, not a whole one:
    /// none of `forget_peer`'s other cleanup (for example rotation records,
    /// flags, budgets, cards, the wire erase, the relay allowlist), and no
    /// `FORGETTING` row when the file can't be deleted (it panics then).
    ///
    /// Its locks come in another order than a reload's: called from the
    /// receive gate, it takes `peer_files` while the receive holds
    /// `receiver`, and a reload takes `peer_files` and then `receiver`. A
    /// reload takes `receiver` only to import a peer not loaded yet, so
    /// this cannot deadlock while `peer`, and every other paired device, is
    /// loaded when it is called, as in its test. For tests.
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-util"))]
    pub fn remove_pin(&self, peer: &DeviceId) {
        let shared = &self.shared;
        let _files = shared
            .peer_files
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        shared
            .sealer
            .peers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(peer);
        shared
            .sealer
            .dir
            .remove_peer(peer)
            .expect("the pin's file is deleted");
    }

    /// The receive path for one envelope as the relay delivered it
    /// (receiving steps 1 to 11). This is the guarded entry (`receive_guarded`:
    /// a panic is counted per envelope and the third sets it aside), the one
    /// the relay loop calls; tests use it to replay an envelope past the relay.
    #[must_use]
    pub fn receive_envelope(&self, env: &Value) -> ReceiveOutcome {
        self.shared.receive_guarded(env)
    }
}

/// Resolves once the flag is set (or its sender is gone).
pub(super) async fn until_set(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|v| *v).await;
}

/// How the copies' start is tried again after it failed (item 963): every
/// [`COPIES_START_QUICK`] for the first [`COPIES_START_QUICK_FOR`] (a
/// normal start where OpenClaw is a moment behind), then every
/// [`COPIES_START_EVERY`], for as long as the connector runs. `connector
/// doctor` says the steady interval (`COPIES_RETRY_MINUTES`).
pub(crate) const COPIES_START_QUICK: Duration = Duration::from_secs(5);
pub(crate) const COPIES_START_QUICK_FOR: Duration = Duration::from_secs(60);
pub(crate) const COPIES_START_EVERY: Duration = Duration::from_secs(120);

/// Meta key (the wire store, beside [`COMMANDS_ALIVE`]): the copies' start
/// is failing and tried again (item 963, #1797), or is about to try while
/// OpenClaw is not ready. JSON `{"since", "at",
/// "openclaw_ready"}`: the first failure and the latest (Unix ms, system
/// clock), and whether OpenClaw's gateway had named its version then (the
/// router's report; absent for a runtime that has no such state). Written
/// before each try while the router says OpenClaw is not ready, and after
/// each failed try, removed when the start begins and when it
/// succeeds; a connector that stopped or died leaves it to go stale. The command loop runs no command before the start
/// has succeeded, so `connector doctor` reads this, not `instance list`.
pub(crate) const COPIES_START: &str = "daemon/copies_start";

/// A [`COPIES_START`] record whose latest try is older than the slowest
/// pace ([`COPIES_START_EVERY`]) and this margin says nothing: the
/// connector that wrote it is gone or stuck, so it is not trusted.
const COPIES_START_STALE_MARGIN: Duration = Duration::from_secs(60);

/// Record a failed try of the copies' start ([`COPIES_START`]).
fn note_copies_start_failed(wire: &WireStore, since: Timestamp, openclaw_ready: Option<bool>) {
    let mut v = serde_json::json!({
        "since": since.unix_millis(),
        "at": Timestamp::now().unix_millis(),
    });
    if let Some(r) = openclaw_ready {
        v["openclaw_ready"] = serde_json::Value::Bool(r);
    }
    let _ = wire.set_meta(COPIES_START, &v.to_string());
}

/// Whether a [`COPIES_START`] record says the copies' start is failing
/// while OpenClaw is not ready, and is fresh enough to trust (at `now_ms`).
/// Anything else (no record, a damaged one, a stale one, OpenClaw ready
/// or not said) is `false`: the doctor then says only what it knows.
fn copies_wait_for_openclaw_in(record: Option<&str>, now_ms: i64) -> bool {
    let Some(v) = record.and_then(|r| serde_json::from_str::<serde_json::Value>(r).ok()) else {
        return false;
    };
    let Some(at) = v.get("at").and_then(serde_json::Value::as_i64) else {
        return false;
    };
    let fresh_ms = i64::try_from((COPIES_START_EVERY + COPIES_START_STALE_MARGIN).as_millis())
        .unwrap_or(i64::MAX);
    let age = now_ms - at;
    (0..=fresh_ms).contains(&age)
        && v.get("openclaw_ready").and_then(serde_json::Value::as_bool) == Some(false)
}

/// Whether the connector on `data_dir` records that its copies' start is
/// failing while OpenClaw is not ready ([`COPIES_START`], fresh). Reads
/// the wire store read-only, as [`commands_alive`] does; one that can't
/// be read counts as `false`.
#[must_use]
pub fn copies_wait_for_openclaw(data_dir: &Path) -> bool {
    let path = connector_dir(data_dir).join("wire.sqlite");
    let record = crate::sqlite_open::read_only(&path, &crate::sqlite_open::DEFAULT, |conn| {
        conn.query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [COPIES_START],
            |r| r.get::<_, String>(0),
        )
    })
    .ok();
    copies_wait_for_openclaw_in(record.as_deref(), Timestamp::now().unix_millis())
}

/// The wait before the copies' start is tried again, `since` its first
/// failure.
pub(crate) fn copies_start_wait(since: Duration) -> Duration {
    if since < COPIES_START_QUICK_FOR {
        COPIES_START_QUICK
    } else {
        COPIES_START_EVERY
    }
}

/// How many times start-up re-reads the peer files while some can't be
/// read, and how long it waits between tries.
const STARTUP_RELOADS: usize = 3;
const STARTUP_RELOAD_WAIT: Duration = Duration::from_millis(250);

/// Reconcile once, then let inbound payloads be acted on.
async fn startup(shared: Arc<Shared>) {
    // A pin another program held at the first read (Windows: read once,
    // with no wait) is read again before anything runs: a peer not loaded
    // counts as unverified, and reconciliation (then the tick) would
    // cancel its SUBMITTED tasks with `peer_unverified`.
    for n in 1..=STARTUP_RELOADS {
        if shared.reload_peers() == 0 || n == STARTUP_RELOADS {
            break;
        }
        shared.sleep_or_stop(STARTUP_RELOAD_WAIT).await;
    }
    // #425: the copies' start sweep and the runtime's start for every
    // recorded copy, before anything is served (§ 4.9).
    if let Some(c) = &shared.copies {
        // A record an earlier run left says nothing about this one.
        let _ = shared.sealer.wire.delete_meta(COPIES_START);
        let mut first_failure: Option<(std::time::Instant, Timestamp)> = None;
        // When the start was first seen waiting for OpenClaw.
        let mut waiting_since: Option<Timestamp> = None;
        loop {
            if shared.stopped() {
                return;
            }
            // With the gateway down a try itself takes a while (its calls
            // time out): the doctor hears that the copies wait for OpenClaw
            // before the try, not only after it failed (Tess, 16 Dec).
            let openclaw_ready = c.openclaw_ready().await;
            if openclaw_ready == Some(false) {
                let since = *waiting_since.get_or_insert_with(Timestamp::now);
                note_copies_start_failed(&shared.sealer.wire, since, Some(false));
            }
            // C87 (#1772): while the copies' start waits the start-up is
            // stuck here, before reconciliation could tell the status board
            // the runtime's readiness. Tell it now (for a router that
            // reports OpenClaw readiness), whether the gateway never named
            // its version or named it and then stopped answering: the
            // ticker's gateway recheck then writes and renews
            // `daemon/gateway_down`, so the app and the terminal show the
            // with-copies waiting line. The board clears it once the
            // gateway answers (the next readiness is then "copies not
            // synced", not "gateway not answering"); a gateway that is up
            // while only the sync fails stays its own reason, never
            // "gateway down".
            if openclaw_ready.is_some() {
                shared.orch.look_at_readiness().await;
            }
            let ops = GrantOps::new(shared.grant_ops.lock().await);
            match c.start(&ops).await {
                Ok(()) => {
                    let _ = shared.sealer.wire.delete_meta(COPIES_START);
                    *lock(&shared.copies_swept) = Some(std::time::Instant::now());
                    break;
                }
                Err(e) => {
                    drop(ops);
                    let (since, since_at) = *first_failure.get_or_insert_with(|| {
                        (
                            std::time::Instant::now(),
                            waiting_since.unwrap_or_else(Timestamp::now),
                        )
                    });
                    // For `connector doctor`, which cannot ask while the
                    // start runs (item 963).
                    let ready = c.openclaw_ready().await;
                    note_copies_start_failed(&shared.sealer.wire, since_at, ready);
                    let wait = copies_start_wait(since.elapsed());
                    batonly_core::elog!(
                        "batonly-connector: per-requester copies could not start ({}); retrying in {} s",
                        batonly_core::log::untrusted(&e),
                        wait.as_secs()
                    );
                    shared.sleep_or_stop(wait).await;
                }
            }
        }
    }
    loop {
        if shared.stopped() {
            return;
        }
        match Box::pin(shared.orch.reconcile_on_start()).await {
            Ok(r) => {
                *shared
                    .last_reconcile
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(r.clone());
                if !(r.interrupted.is_empty() && r.reattached.is_empty()) {
                    batonly_core::elog!(
                        "batonly-connector: after the restart, {} task(s) reattached and {} interrupted",
                        r.reattached.len(),
                        r.interrupted.len()
                    );
                }
                // Reconciliation canceled every open task before starting
                // or reattaching any (it fails, and is retried, if that
                // pass fails), so a paused connector runs nothing here.
                if let Some(since) = shared.orch.sharing_paused() {
                    batonly_core::elog!(
                        "batonly-connector: sharing is paused (since {since}): new tasks are refused until `batonly connector resume`{}",
                        if r.paused_canceled.is_empty() {
                            String::new()
                        } else {
                            format!("; canceled {} task(s) left open", r.paused_canceled.len())
                        }
                    );
                }
                // Before serving: tear down what no live attempt owns.
                shared.mode3_sweep(true).await;
                // The runtime is ready: tell peers whose cards changed
                // since they were sent (skills approved or withdrawn).
                let sent = shared.refresh_changed_cards();
                if !sent.is_empty() {
                    batonly_core::elog!(
                        "batonly-connector: the shared skills changed: sent new Agent Cards to {} requester(s)",
                        sent.len()
                    );
                }
                // Unpairings by B's user a stop interrupted are finished
                // before anything is served: nothing from such a device is
                // acted on first (`peers`).
                shared.resume_unpairings_at_start().await;
                shared.mark_started();
                return;
            }
            Err(e) => {
                batonly_core::elog!("batonly-connector: waiting for the runtime: {e}");
                shared.sleep_or_stop(Duration::from_secs(5)).await;
            }
        }
    }
}

/// Hand the Mode 2 proxy's session events (cap hits, usage records) to the
/// orchestrator.
async fn mode2_events(
    shared: Arc<Shared>,
    rx: Arc<tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<crate::mode2::TaskEvent>>>,
) {
    let mut stop = shared.stop.subscribe();
    // Held for the run; a restart takes it again (a panic drops the guard).
    let mut rx = rx.lock().await;
    loop {
        #[cfg(any(test, feature = "test-util"))]
        shared.fault_task("mode2_events");
        tokio::select! {
            () = until_set(&mut stop) => return,
            ev = rx.recv() => {
                // No sender left: nothing more will come; not a task that
                // ended, so the supervisor must not restart it.
                let Some((task_id, ev)) = ev else {
                    until_set(&mut stop).await;
                    return;
                };
                shared.orch.on_proxy_event(&task_id, ev).await;
            }
        }
    }
}

/// A revoke whose commit is made and whose job runs.
enum RevokeBegun {
    /// A grant B's own key change had already revoked with the old key
    /// (#279, 6a): its journal row is dropped and nothing else is done.
    Superseded(Box<Grant>),
    /// The revocation job ([`crate::orchestrator::Orchestrator::spawn_revocation`]).
    Job(RevocationJob),
    /// A grant that does not parse: ended whole, as a job
    /// ([`crate::orchestrator::Orchestrator::end_unreadable_grant`]).
    Unreadable {
        grant_id: Uuid7,
        job: JoinHandle<Result<Vec<String>, OrchestratorError>>,
    },
}

/// A pause whose commit is made and whose job runs.
struct PauseBegun {
    since: Timestamp,
    already_paused: bool,
    job: crate::orchestrator::PauseJob,
}

/// The CLI's answer to `grant.revoke`.
fn revoke_result(r: Result<Revoked, DaemonError>) -> Value {
    match r {
        Ok(Revoked::Grant(g, canceled)) => {
            let mut v = json!({"ok": true, "grant": g.to_value()});
            match canceled {
                Some(c) => v["canceled"] = json!(c),
                // It finished a revocation that had started earlier and not
                // completed.
                None => v["resumed"] = json!(true),
            }
            v
        }
        // No signed revocation could be made (audit CN-10).
        Ok(Revoked::Unreadable { grant_id, canceled }) => json!({
            "ok": true,
            "grant": null,
            "unreadable_grant": grant_id,
            "canceled": canceled,
        }),
        Err(DaemonError::Orchestrator(OrchestratorError::RevocationInProgress)) => command_refusal(
            "revocation_in_progress",
            "a revocation of this grant is already running; `batonly grant list` shows the grant as revoking until it has finished",
            json!({}),
        ),
        Err(e) => command_refusal_of(&e),
    }
}

/// The CLI's answer to `task.stop`.
fn stop_result(r: Result<control::StoppedTask, DaemonError>) -> Value {
    match r {
        Ok(t) => json!({"ok": true, "task": t}),
        Err(e) => command_refusal_of(&e),
    }
}

/// The command executor's source: the CLI's queue in the wire store.
struct WireCommands(Arc<Shared>);

impl commands::CommandSource for WireCommands {
    fn pending(&self, limit: usize) -> Result<Vec<wire::CommandRow>, String> {
        self.0
            .sealer
            .wire
            .pending_commands_limited(limit)
            .map_err(|e| e.to_string())
    }

    fn is_pending(&self, n: i64) -> bool {
        // A store that cannot be read counts as pending: the command runs
        // as it always did.
        self.0.sealer.wire.command_pending(n).unwrap_or(true)
    }
}

/// The executor's sink: results and the "running" marks in the wire store.
impl commands::ResultSink for Shared {
    fn mark_running(&self, n: i64, oldest: i64) {
        let wire = &self.sealer.wire;
        let _ = wire.set_meta(&format!("{COMMAND_RUNNING_EACH}{n}"), &n.to_string());
        let _ = wire.set_meta(COMMAND_RUNNING, &oldest.to_string());
        self.command_done.notify_waiters();
    }

    fn unmark_running(&self, n: i64, oldest: Option<i64>) {
        let wire = &self.sealer.wire;
        let _ = wire.delete_meta(&format!("{COMMAND_RUNNING_EACH}{n}"));
        let _ = match oldest {
            Some(o) => wire.set_meta(COMMAND_RUNNING, &o.to_string()),
            None => wire.delete_meta(COMMAND_RUNNING),
        };
    }

    fn finish(&self, n: i64, result: &Value) {
        // Guarded: a row already finished (a revoke superseded it) is not
        // written again and not announced twice.
        match self
            .sealer
            .wire
            .finish_command_if_pending(n, result, self.now())
        {
            // Once the result is durable, and with no lock held (#387 PR
            // G1): the row number, `ok` and a code only.
            Ok(true) => self.events.command_done(n, result),
            Ok(false) => {}
            Err(e) => batonly_core::elog!("batonly-connector: command {n}: {e}"),
        }
        self.command_done.notify_waiters();
    }
}

/// What a command does: the daemon's `command`.
struct RunCommand(Arc<Shared>);

impl commands::CommandHandler for RunCommand {
    fn run(&self, n: i64, body: Value) -> futures_util::future::BoxFuture<'static, commands::Run> {
        let shared = Arc::clone(&self.0);
        Box::pin(async move { shared.command_run(n, &body).await })
    }

    fn queued(&self, n: i64, lane: commands::CommandLane, body: &Value) {
        // The epoch of the peer a slow command names, taken now: what the
        // issue-versus-revoke guard (5a) compares when it starts.
        if lane != commands::CommandLane::Slow {
            return;
        }
        if let Some(peer) = body
            .get("peer")
            .and_then(Value::as_str)
            .and_then(|p| p.parse::<DeviceId>().ok())
        {
            let e = self.0.peer_epoch(&peer);
            lock(&self.0.command_baselines).insert(n, (peer, e));
        }
    }

    fn ended(&self, n: i64) {
        lock(&self.0.command_baselines).remove(&n);
        if lock(&self.0.revoke_done).remove(&n) {
            let _ = self.0.sealer.wire.delete_meta(&format!("{REVOKE_DONE}{n}"));
        }
    }
}

type CommandExecutor = commands::CommandExecutor<WireCommands, Shared, RunCommand>;

/// Stops the command executor when the command task ends or is dropped.
struct CommandGuard {
    ex: Arc<CommandExecutor>,
    shared: Arc<Shared>,
    armed: bool,
}

impl Drop for CommandGuard {
    fn drop(&mut self) {
        self.stop_executor();
        // Last: `Daemon::kill` reads this as "the guard has dropped, its
        // waiters are aborted".
        *self
            .shared
            .command_counters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

impl CommandGuard {
    /// What the guard does to the executor when the loop ends or is dropped.
    fn stop_executor(&self) {
        if !self.armed {
            return;
        }
        if std::thread::panicking() {
            // A panic in the loop of a live process: commands already
            // running are not aborted; no new one starts. The supervisor
            // starts a new loop (the rows left durable are read again, the
            // ones still running are claimed).
            let ex = Arc::clone(&self.ex);
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move {
                    ex.shutdown(COMMANDS_GRACE).await;
                });
            }
        } else {
            // The task was dropped without ending: `Daemon::kill`, which is
            // "as if the process died".
            self.ex.abort_all();
        }
    }
}

/// How long a stopping daemon waits for a running command.
const COMMANDS_GRACE: Duration = Duration::from_secs(5);

/// CLI commands, in their own loop so that a slow tick (runtime calls,
/// Mode 2 timers) never holds up a revocation. Polled more often than the
/// tick. While it runs it keeps [`COMMANDS_ALIVE`] fresh, so the CLI can
/// tell a connector that takes commands from one that holds the lock but is
/// still starting (waiting for its runtime). The loop only reads the queue:
/// the commands run on the executor's workers ([`commands`]).
async fn command_loop(shared: Arc<Shared>) {
    let wire = &shared.sealer.wire;
    // Marks from an earlier run say nothing about this one. A command loop
    // that restarted inside a live daemon keeps the marks of the commands
    // its predecessor still runs.
    clear_marks(wire, shared.command_claims.is_empty());
    let mut started = shared.started_rx();
    let mut stop = shared.stop.subscribe();
    // Every run waits for start-up: no command runs before reconciliation.
    tokio::select! {
        () = until_set(&mut started) => {}
        () = until_set(&mut stop) => return,
    }
    // Kept fresh by its own timer, also while a long command runs; stopped
    // when this loop ends, however it ends.
    let alive = AbortOnDrop(tokio::spawn({
        let shared = Arc::clone(&shared);
        async move {
            loop {
                let _ = shared
                    .sealer
                    .wire
                    .set_meta(COMMANDS_ALIVE, &Timestamp::now().unix_millis().to_string());
                tokio::time::sleep(COMMANDS_ALIVE_EVERY).await;
            }
        }
    }));
    let ex = Arc::new(CommandExecutor::start(
        Arc::new(WireCommands(Arc::clone(&shared))),
        Arc::clone(&shared),
        Arc::new(RunCommand(Arc::clone(&shared))),
        Arc::clone(&shared.command_claims),
        commands::Limits {
            // The age of a queued row is judged by the daemon's clock.
            clock: {
                let clock = Arc::clone(&shared.sealer.clock);
                Arc::new(move || clock.now().unix_millis())
            },
            ..commands::Limits::default()
        },
    ));
    *shared
        .command_counters
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some({
        let ex = Arc::clone(&ex);
        Arc::new(move || ex.counters())
    });
    let mut guard = CommandGuard {
        ex: Arc::clone(&ex),
        shared: Arc::clone(&shared),
        armed: true,
    };
    let poll = shared.tick.min(COMMAND_POLL);
    loop {
        if shared.stopped() {
            break;
        }
        #[cfg(any(test, feature = "test-util"))]
        {
            shared.fault_task("commands");
            if shared
                .faults
                .as_ref()
                .is_some_and(|f| f.task_hit("command_workers"))
            {
                ex.abort_workers();
            }
        }
        let health = ex.health();
        if health.workers_down > 0 {
            batonly_core::elog!(
                "batonly-connector: {} command worker(s) ended; restarting the command loop",
                health.workers_down
            );
            // Running commands are not aborted; the supervisor starts a new
            // executor, which reads the rows left durable.
            let winding = Arc::clone(&ex);
            tokio::spawn(async move {
                winding.shutdown(COMMANDS_GRACE).await;
            });
            guard.armed = false;
            drop(guard);
            drop(alive);
            return;
        }
        ex.admit();
        tokio::select! {
            () = until_set(&mut stop) => break,
            () = tokio::time::sleep(poll) => {}
            () = shared.command_wake.notified() => {}
        }
    }
    let report = ex.shutdown(COMMANDS_GRACE).await;
    if report.still_running > 0 {
        batonly_core::elog!(
            "batonly-connector: stopping with {} command(s) still running",
            report.still_running
        );
    }
    guard.armed = false;
    drop(guard);
    drop(alive);
    clear_marks(wire, true);
}

/// Aborts the task when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Remove the command loop's marks ([`COMMANDS_ALIVE`], and, when
/// `running` too, [`COMMAND_RUNNING`] with every per-command mark).
fn clear_marks(wire: &WireStore, running: bool) {
    let _ = wire.delete_meta(COMMANDS_ALIVE);
    if running {
        let _ = wire.delete_meta(COMMAND_RUNNING);
        for (k, _) in wire.meta_prefixed(COMMAND_RUNNING_EACH).unwrap_or_default() {
            let _ = wire.delete_meta(&k);
        }
    }
}

/// [`clear_marks`] on the connector directory's wire store, if it has one.
fn clear_command_marks(cdir: &Path) {
    let path = cdir.join("wire.sqlite");
    if path.exists()
        && let Ok(w) = WireStore::open(&path)
    {
        clear_marks(&w, true);
    }
}

/// The steps that finish what a revocation or an unpairing owes, on a task
/// of their own (#289 PR 6a), under the same supervisor and interval as
/// [`ticker`]: a pass of the ticker that hangs in a runtime call, or
/// panics early on every pass, must not hold up the end of an unpairing or
/// the retry of a revocation. Every step is resumable and takes its own
/// claim or lock, so a crash between two of them loses nothing; the
/// orchestrator's two (`resume_pending_revocations`, `finish_pending_cancels`)
/// are also run by `orch.tick()`, which they cannot conflict with: both
/// take the same claims.
async fn safety(shared: Arc<Shared>) {
    let mut started = shared.started_rx();
    let mut stop = shared.stop.subscribe();
    tokio::select! {
        () = until_set(&mut started) => {}
        () = until_set(&mut stop) => return,
    }
    loop {
        if shared.stopped() {
            return;
        }
        #[cfg(any(test, feature = "test-util"))]
        shared.fault_safety_gate().await;
        #[cfg(any(test, feature = "test-util"))]
        shared.fault_task("safety");
        // Each step on its own: one that panics (at every pass, even) must
        // not starve the ones after it.
        // Revocations left part way, and cancels whose stop job is gone.
        guarded(&shared, "safety.orch", Box::pin(shared.orch.safety_tick())).await;
        // Unpairing and rotation revocations that failed (`peers`).
        guarded(
            &shared,
            "safety.revocations",
            Box::pin(shared.retry_revocations()),
        )
        .await;
        // Forgotten pins whose file could not be deleted (`peers`).
        guarded(&shared, "safety.pins", async {
            shared.retry_forgotten_pins();
        })
        .await;
        // Unpairings by B's user that a stop interrupted (`peers`).
        guarded(
            &shared,
            "safety.unpairings",
            Box::pin(shared.resume_unpairings()),
        )
        .await;
        shared
            .safety_ticks
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tokio::select! {
            () = until_set(&mut stop) => return,
            () = tokio::time::sleep(shared.tick) => {}
        }
    }
}

/// Run one step of the [`safety`] task, containing a panic: it is logged
/// and the next step runs (a panic at the top of every pass of one step
/// would otherwise end the task before the later steps, at every restart).
#[cfg_attr(not(any(test, feature = "test-util")), allow(unused_variables))]
async fn guarded(shared: &Shared, step: &'static str, f: impl std::future::Future<Output = ()>) {
    use futures_util::FutureExt as _;
    let run = async {
        #[cfg(any(test, feature = "test-util"))]
        shared.fault_task(step);
        f.await;
    };
    if std::panic::AssertUnwindSafe(run)
        .catch_unwind()
        .await
        .is_err()
    {
        batonly_core::elog!("batonly-connector: the safety step {step} panicked; going on");
        shared.step_panicked(step);
    }
}

/// This device's own key change (#279), carried on a step at a time, on a
/// task of its own under the same supervisor and interval as [`ticker`]. With
/// no key change in progress a pass reads one row and does nothing.
async fn rotation_task(shared: Arc<Shared>) {
    let mut started = shared.started_rx();
    let mut stop = shared.stop.subscribe();
    tokio::select! {
        () = until_set(&mut started) => {}
        () = until_set(&mut stop) => return,
    }
    loop {
        if shared.stopped() {
            return;
        }
        #[cfg(any(test, feature = "test-util"))]
        shared.fault_task("rotation");
        shared.rotation_tick().await;
        tokio::select! {
            () = until_set(&mut stop) => return,
            () = tokio::time::sleep(shared.tick) => {}
        }
    }
}

/// The wipe of the old ID and the promotion (#279, 6d and 6e), one pass at
/// each interval: nothing before the durable mark of 6c.
async fn rotation_wipe_task(shared: Arc<Shared>) {
    let mut started = shared.started_rx();
    let mut stop = shared.stop.subscribe();
    tokio::select! {
        () = until_set(&mut started) => {}
        () = until_set(&mut stop) => return,
    }
    loop {
        if shared.stopped() {
            return;
        }
        #[cfg(any(test, feature = "test-util"))]
        shared.fault_task("rotation_wipe");
        shared.rotation_wipe_tick().await;
        tokio::select! {
            () = until_set(&mut stop) => return,
            () = tokio::time::sleep(shared.tick) => {}
        }
    }
}

/// Timers, housekeeping and peer files. (This device's own key change runs
/// on the `rotation` task, not here.)
async fn ticker(shared: Arc<Shared>) {
    let mut started = shared.started_rx();
    let mut stop = shared.stop.subscribe();
    // C87 (#1772): start-up waits for the runtime to be ready before it
    // serves, but the gateway recheck still runs while it waits, so the
    // `daemon/gateway_down` record is written and renewed and the app and the
    // terminal show the waiting line when the gateway is down at start.
    // Nothing else here runs before start-up (reconciliation).
    loop {
        tokio::select! {
            () = until_set(&mut started) => break,
            () = until_set(&mut stop) => return,
            () = tokio::time::sleep(shared.tick) => {}
        }
        if shared.stopped() {
            return;
        }
        #[cfg(any(test, feature = "test-util"))]
        shared.fault_task("ticker");
        shared.spawn_gateway_recheck();
    }
    let mut last_house = std::time::Instant::now();
    let mut last_sweep = std::time::Instant::now();
    // When reading the key store after a new pairing last failed.
    let mut keys_tried: Option<std::time::Instant> = None;
    loop {
        if shared.stopped() {
            return;
        }
        #[cfg(any(test, feature = "test-util"))]
        shared.fault_task("ticker");
        #[cfg(any(test, feature = "test-util"))]
        shared.fault_ticker_gate().await;
        // The revocation retries, the pin retries and the unpairing resume
        // are not here: they run on their own task ([`safety`]), so a pass
        // that hangs or panics at its top cannot starve them (#289 PR 6a).
        if let Err(e) = shared.orch.tick().await {
            batonly_core::elog!("batonly-connector: tick: {e}");
        }
        // Re-verification timers, and rotations re-verified but not
        // finished.
        shared.reverify_tick().await;
        shared.reload_peers();
        // #409: an expired grant frees its shared agent (before the pass is
        // counted, so a test waiting on `passes()` sees the outcome).
        shared.spawn_free_expired_agents();
        // C87: a gateway that does not answer is asked again (only while the board says so).
        shared.spawn_gateway_recheck();
        // Invite links past keeping, and links nobody took (C12).
        shared.invites_tick();
        // Requests on invite links waiting to be answered (C13).
        shared.spawn_invite_admissions();
        // C17: the owner's `lent` notices once the agent serves several.
        shared.one_friend_tick();
        // A new pairing: the key `batonly pair` may have rotated (#446).
        // Cleared first, so a pairing read meanwhile is not lost; set again
        // when the key store could not be read, and tried again a minute on.
        if keys_tried.is_none_or(|t| t.elapsed() > Duration::from_secs(60))
            && shared
                .keys_due
                .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            keys_tried = None;
            if !shared.maintain_keys(shared.now()) {
                keys_tried = Some(std::time::Instant::now());
                shared
                    .keys_due
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        // State dropped for a peer that is no longer held back.
        shared.resend_lost_state();
        // After the reload: a pair that stopped being held as own-device,
        // whatever changed it, ends its Mode 3 tasks and gets new cards.
        shared.sync_own_device().await;
        // A change in a peer's starter count reaches its card.
        shared.sync_starter_cards();
        shared.sync_starter_events();
        // `status.get`'s members the ticker looks at, and their events
        // when one changed (#387 PR F2).
        shared.observe_status();
        // C19: a changed source is withdrawn; switched skills are applied
        // at a quiet moment.
        shared.watch_owner_skills();
        shared
            .ticks
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if last_sweep.elapsed() > Duration::from_secs(600) {
            last_sweep = std::time::Instant::now();
            shared.mode3_sweep(false).await;
        }
        // #425: the copies' sweep every 10 minutes (§ 4.9).
        shared.sweep_copies_when_due().await;
        shared.tick_copies_when_due().await;
        shared.measure_copies_when_due();
        shared.settle_copies().await;
        if last_house.elapsed() > Duration::from_secs(3600) {
            last_house = std::time::Instant::now();
            housekeeping(&shared);
        }
        tokio::select! {
            () = until_set(&mut stop) => return,
            () = tokio::time::sleep(shared.tick) => {}
        }
    }
}

/// Prune the seen set and old rows; rotate the encryption key when due.
fn housekeeping(shared: &Shared) {
    let now = shared.now();
    shared.prune_pair_remove_notes();
    {
        let mut r = shared
            .receiver
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if r.prune(now) > 0
            && let Err(e) = shared.sealer.wire.save_receiver(&r)
        {
            batonly_core::elog!("batonly-connector: {e}");
        }
    }
    // Tasks an ending erased whose peer was never forgotten here are not looked
    // up in the wire store later (a fresh look-up could meet another pairing's
    // rows): they are dropped, and their wire rows go with the prune below
    // (#597).
    let _ = shared
        .orch
        .store()
        .discard_stale_erased(Duration::from_secs(600));
    if let Err(e) = shared.sealer.wire.prune(now) {
        batonly_core::elog!("batonly-connector: {e}");
    }
    if let Some(b) = &shared.local_blobs {
        // Every task the store still keeps, in any state: its result blobs
        // are still in retention (it counts from `terminal_at`).
        let all = batonly_core::a2a::TaskState::ALL;
        let removed = match shared.orch.store().tasks_in_states(&all) {
            Ok(tasks) => {
                let referenced: std::collections::HashSet<String> = tasks
                    .iter()
                    .flat_map(|t| t.result_blobs.iter().map(|r| r.id.clone()))
                    .collect();
                b.sweep(&referenced, Duration::from_secs(3600))
            }
            // Without the list nothing is safe to remove.
            Err(e) => {
                batonly_core::elog!("batonly-connector: blob sweep: {e}");
                0
            }
        };
        if removed > 0 {
            batonly_core::elog!("batonly-connector: removed {removed} unreferenced result file(s)");
        }
    }
    if let Err(e) = shared
        .sealer
        .wire
        .delete_meta_lapsed(CANCEL_PENDING, now.unix_millis())
    {
        batonly_core::elog!("batonly-connector: {e}");
    }
    // Re-read from the key store (`batonly pair` may have rotated it),
    // rotate and prune as due, and tell the peers not yet told (#446).
    let _ = shared.maintain_keys(now);
    // What waits for a peer's new key whose pin moved on meanwhile.
    shared.settle_stale(None);
    // Payloads kept for a peer forgotten as its envelope was taken.
    shared.sealer.clear_kept_unpaired();
    // Copy records whose events have ended (#446).
    shared.sealer.prune_copies(now.unix_millis());
}

/// What a queued command came to.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandOutcome {
    /// The daemon ran it; its result.
    Done(Value),
    /// The daemon had not finished it when the wait ended; it stays queued
    /// (or running) and the daemon finishes it on its own. Where it stood.
    Queued(CommandState),
}

/// Where a queued command stands, as another process sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandState {
    /// No connector runs on the data directory: the command runs when one
    /// starts.
    NotRunning,
    /// A connector runs but does not take commands yet: it is starting
    /// (for example waiting for its runtime). It runs the command once it
    /// is ready.
    Starting,
    /// A connector runs and takes commands; this one is still in the queue
    /// (behind another command, or about to be picked up).
    Waiting,
    /// The connector is running this command now.
    Running,
}

/// Whether the running connector has started command `n` (its own
/// "running" mark); for the control socket's progress line.
#[cfg(any(unix, windows))]
pub(crate) fn command_started(wire: &WireStore, n: i64) -> bool {
    wire.meta(&format!("{COMMAND_RUNNING_EACH}{n}"))
        .ok()
        .flatten()
        .is_some()
}

/// Whether the command loop's mark (`daemon/commands_alive`, unix
/// milliseconds) is fresh: younger than [`COMMANDS_ALIVE_STALE_MS`].
fn alive_mark_fresh(mark: Option<String>) -> bool {
    mark.and_then(|v| v.parse::<i64>().ok())
        .is_some_and(|ms| Timestamp::now().unix_millis() - ms < COMMANDS_ALIVE_STALE_MS)
}

/// Whether a connector's command loop on `data_dir` takes commands now:
/// its mark is fresh (ui-contract.md § 5.7 step 3: with `daemon.lock`
/// held and no pointer file, a fresh mark means a connector from before
/// the control socket, a stale or missing one a connector still
/// starting). Reads the wire store read-only and never changes it; a
/// store that is busy is waited for up to 5 s (as `sharing_paused`
/// does), and one that can't be read counts as not taking commands.
#[must_use]
pub fn commands_alive(data_dir: &Path) -> bool {
    let path = connector_dir(data_dir).join("wire.sqlite");
    // A first read that could not open the `-wal` or `-shm` file is tried
    // again for a moment, as the stores' opens are (#1337).
    let mark = crate::sqlite_open::read_only(&path, &crate::sqlite_open::DEFAULT, |conn| {
        conn.query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [COMMANDS_ALIVE],
            |r| r.get::<_, String>(0),
        )
    })
    .ok();
    alive_mark_fresh(mark)
}

/// Where command `n` stands (it has no result yet).
fn command_state(data_dir: &Path, wire: &WireStore, n: i64) -> CommandState {
    if !is_running(data_dir) {
        return CommandState::NotRunning;
    }
    // Every mark counts only while the loop keeps it fresh: one left by a
    // run that died says nothing.
    if !alive_mark_fresh(wire.meta(COMMANDS_ALIVE).ok().flatten()) {
        return CommandState::Starting;
    }
    // Its own mark, or (a daemon that keeps only the oldest) the one number.
    let running = wire
        .meta(&format!("{COMMAND_RUNNING_EACH}{n}"))
        .ok()
        .flatten()
        .is_some()
        || wire
            .meta(COMMAND_RUNNING)
            .ok()
            .flatten()
            .and_then(|v| v.parse::<i64>().ok())
            == Some(n);
    if running {
        CommandState::Running
    } else {
        CommandState::Waiting
    }
}

/// Queue a command for the daemon on `data_dir` and wait up to `wait` for
/// its result.
///
/// # Errors
///
/// The wire store cannot be opened.
pub async fn submit_command(
    data_dir: &Path,
    body: &Value,
    wait: Duration,
) -> Result<CommandOutcome, DaemonError> {
    submit_command_observed(data_dir, body, wait, |_| {}).await
}

/// [`submit_command`], calling `progress` with where the command stands
/// once it has waited a moment without a result (two seconds), and again
/// each time that changes: for "the connector is applying it" while a slow
/// command runs.
///
/// # Errors
///
/// The wire store cannot be opened.
pub async fn submit_command_observed(
    data_dir: &Path,
    body: &Value,
    wait: Duration,
    progress: impl FnMut(CommandState),
) -> Result<CommandOutcome, DaemonError> {
    submit_command_paced(
        data_dir,
        body,
        wait,
        progress,
        batonly_core::sqlite_open::RETRY_FOR,
    )
    .await
}

/// [`submit_command_observed`] with how long its wire store open is tried
/// again for given (a plain length of time, so the future stays `Send`: the
/// clock the open uses is not), so a test can use a long one (#1556).
pub(crate) async fn submit_command_paced(
    data_dir: &Path,
    body: &Value,
    wait: Duration,
    mut progress: impl FnMut(CommandState),
    retry_for: Duration,
) -> Result<CommandOutcome, DaemonError> {
    DataDir::new(data_dir).ensure_root().map_err(setup)?;
    let cdir = connector_dir(data_dir);
    private_dir(&cdir)?;
    let wire = WireStore::open_paced(
        &private_file(&cdir.join("wire.sqlite"))?,
        &crate::sqlite_open::Retry {
            within: retry_for,
            pace: &batonly_core::sqlite_open::RealPace,
        },
    )?;
    let n = wire.enqueue_command(body, Timestamp::now())?;
    let start = tokio::time::Instant::now();
    let deadline = start + wait;
    let mut told: Option<CommandState> = None;
    // Looked at once now, so a connector that stops before the first state
    // check (after the quiet period) still ends the wait.
    let mut seen_running = is_running(data_dir);
    // Probing the daemon's lock blocks for a moment: at most once a second.
    let mut next_look = start + QUIET_FOR;
    loop {
        if let Some(r) = wire.command_result(n)? {
            return Ok(CommandOutcome::Done(r));
        }
        let now = tokio::time::Instant::now();
        if now >= deadline || now >= next_look {
            next_look = now + Duration::from_secs(1);
            let st = command_state(data_dir, &wire, n);
            // The state first, then the result once more: a command
            // finished in between is reported done, never as still queued.
            if let Some(r) = wire.command_result(n)? {
                return Ok(CommandOutcome::Done(r));
            }
            // Done waiting: the time is up, or the connector that was
            // running has stopped (it runs the command when it starts).
            if now >= deadline || (seen_running && st == CommandState::NotRunning) {
                return Ok(CommandOutcome::Queued(st));
            }
            seen_running |= st != CommandState::NotRunning;
            if told != Some(st) {
                told = Some(st);
                progress(st);
            }
        }
        tokio::time::sleep(Duration::from_millis(200).min(deadline - now)).await;
    }
}

/// The grants this device issued, by peer (read from the stores, the task
/// store read-only so a running connector's store is never migrated under
/// it; works whether or not the daemon runs).
///
/// # Errors
///
/// A store cannot be opened, or the task store was written by another
/// connector version ("update or restart the connector").
pub fn list_grants(data_dir: &Path) -> Result<Vec<(DeviceId, Grant)>, DaemonError> {
    grants_by_peer(data_dir, true)
}

/// The ID of `peer`'s current grant when it is stored but does not parse
/// (audit CN-10), which [`list_grants`] leaves out: a `grant issue` then
/// sets it aside and makes a new grant, carrying nothing over, so B's CLI
/// says so first. `None`: no current grant, or one that reads. The task
/// store is opened read-only (never migrated), like [`list_grants`]; the
/// wire store is opened as [`list_grants`] opens it, read-write, and only
/// read.
///
/// # Errors
///
/// As [`list_grants`].
pub fn unreadable_grant(data_dir: &Path, peer: &DeviceId) -> Result<Option<Uuid7>, DaemonError> {
    let cdir = connector_dir(data_dir);
    if !cdir.join("wire.sqlite").exists() {
        return Ok(None);
    }
    let Some(store) = task_store_read_only(&cdir)? else {
        return Ok(None);
    };
    let wire = WireStore::open(&cdir.join("wire.sqlite"))?;
    let Some(id) = wire
        .meta(&Shared::grant_key(peer))?
        .and_then(|v| v.parse::<Uuid7>().ok())
    else {
        return Ok(None);
    };
    match store.grant(&id) {
        Ok(_) => Ok(None),
        Err(crate::store::StoreError::Corrupt(_)) => Ok(Some(id)),
        Err(e) => Err(setup(e)),
    }
}

/// The task store for another process than a running connector: read-only,
/// never migrated (`None` before the connector first ran).
fn task_store_read_only(cdir: &Path) -> Result<Option<TaskStore>, DaemonError> {
    let path = cdir.join("tasks.sqlite");
    if !path.exists() {
        return Ok(None);
    }
    TaskStore::open_read_only(&path).map(Some).map_err(setup)
}

/// The grants as one requester per agent sees them
/// ([`crate::sharing::Grants`]), read from the stores (the task store
/// read-only, so a running connector's store is never migrated under it).
/// For `batonly pair show`'s check before it offers a grant; the running
/// connector decides.
///
/// # Errors
///
/// A store cannot be opened, or was written by another connector version.
pub fn sharing_grants(data_dir: &Path) -> Result<crate::sharing::Grants, DaemonError> {
    sharing_grants_at(data_dir, Timestamp::now())
}

/// [`sharing_grants`] with expiry judged at `now` (tests move the
/// connector's clock).
///
/// # Errors
///
/// As [`sharing_grants`].
#[doc(hidden)]
pub fn sharing_grants_at(
    data_dir: &Path,
    now: Timestamp,
) -> Result<crate::sharing::Grants, DaemonError> {
    let cdir = connector_dir(data_dir);
    if !cdir.join("wire.sqlite").exists() {
        return Ok(crate::sharing::Grants::default());
    }
    let Some(store) = task_store_read_only(&cdir)? else {
        return Ok(crate::sharing::Grants::default());
    };
    let wire = WireStore::open(&cdir.join("wire.sqlite"))?;
    peers::sharing_grants(&store, &wire, now)
}

/// [`list_grants`]; `read_only: false` opens (and migrates) the task store
/// as the connector does, for the connector's own start.
fn grants_by_peer(data_dir: &Path, read_only: bool) -> Result<Vec<(DeviceId, Grant)>, DaemonError> {
    let cdir = connector_dir(data_dir);
    if !cdir.join("wire.sqlite").exists() {
        return Ok(Vec::new());
    }
    let store = if read_only {
        match task_store_read_only(&cdir)? {
            Some(s) => s,
            None => return Ok(Vec::new()),
        }
    } else {
        TaskStore::open(&cdir.join("tasks.sqlite")).map_err(setup)?
    };
    let wire = WireStore::open(&cdir.join("wire.sqlite"))?;
    let mut out = Vec::new();
    for (peer, row) in grant_rows(&store, &wire)? {
        match row {
            Ok(g) => out.push((peer, g)),
            // One stored grant that does not parse costs that grant, not
            // the start of the connector or the list (CN-10). Its peer is
            // listed with no grant; its tasks are refused, and
            // `grant issue` or `grant revoke` for that peer ends what it
            // still runs and sets it aside.
            Err(id) => batonly_core::elog!(
                "batonly-connector: warning: the stored grant {id} of {peer} does not parse; it is left out"
            ),
        }
    }
    Ok(out)
}

/// One peer's current grant ([`grant_rows`]): the grant, or the ID of one
/// stored that does not parse.
pub(crate) type GrantRow = (DeviceId, Result<Grant, Uuid7>);

/// Each peer's current grant (the wire store's `grant/<peer>`), from
/// `store` and `wire`: the grant, or the ID of one stored that does not
/// parse ([`unreadable_grant`]); a peer whose grant is not stored is left
/// out. Reads only. [`list_grants`]' rows, and the control socket's
/// `grants.list` (#387 PR G1) on its own wire connection.
///
/// # Errors
///
/// A store cannot be read.
pub(crate) fn grant_rows(
    store: &TaskStore,
    wire: &WireStore,
) -> Result<Vec<GrantRow>, DaemonError> {
    let mut out = Vec::new();
    for (k, v) in wire.meta_prefixed("grant/")? {
        let (Ok(peer), Ok(id)) = (
            k.trim_start_matches("grant/").parse::<DeviceId>(),
            v.parse::<Uuid7>(),
        ) else {
            continue;
        };
        match store.grant(&id) {
            Ok(Some(g)) => out.push((peer, Ok(g))),
            Ok(None) => {}
            Err(crate::store::StoreError::Corrupt(_)) => out.push((peer, Err(id))),
            Err(e) => return Err(setup(e)),
        }
    }
    Ok(out)
}

/// Whether `submit_command` can queue for the connector on `data_dir`
/// without changing its command store: it exists, with this build's
/// schema. For another process (the desktop app); read only.
///
/// # Errors
///
/// The store is missing, unreadable, or from another connector version.
pub fn check_command_queue(data_dir: &Path) -> Result<(), DaemonError> {
    WireStore::check_schema(&connector_dir(data_dir).join("wire.sqlite")).map_err(DaemonError::from)
}

pub(crate) use crate::approval_view::is_file_part;
pub use crate::approval_view::{
    ApprovalKind, ApprovalPart, ContextMessage, FileContents, PartFrom, PendingApproval,
    StarterPays, Unseen, UnseenReason, VIEW_PREFIX_CHARS, approval_parts, approval_text,
    pending_approval,
};

/// Tasks waiting for B's approval (read from the task store, read-only, so
/// another process may call it while the daemon runs; works whether or not
/// it does). Approve or deny them with the `task.approve` and `task.deny`
/// commands ([`submit_command`]).
///
/// # Errors
///
/// The store cannot be read, or was written by another connector version.
pub fn pending_approvals(data_dir: &Path) -> Result<Vec<PendingApproval>, DaemonError> {
    let path = connector_dir(data_dir).join("tasks.sqlite");
    if !path.exists() {
        return Ok(Vec::new());
    }
    let store = TaskStore::open_read_only(&path).map_err(setup)?;
    let tasks = store
        .tasks_in_states(&[batonly_core::a2a::TaskState::AuthRequired])
        .map_err(setup)?;
    tasks
        .iter()
        .map(|t| {
            Ok(pending_approval(
                t,
                &store.file_previews(&t.task_id).map_err(setup)?,
            ))
        })
        .collect()
}

/// The environment variable that lets `batonly connector run` serve the
/// `fake` runtime (#287): `1`. For tests and trying the flow only.
pub const ALLOW_FAKE_RUNTIME_ENV: &str = "BATONLY_ALLOW_FAKE_RUNTIME";

/// What a release build says to a config that asks for the `fake` runtime
/// (#359): the stand-in is compiled out, and `BATONLY_ALLOW_FAKE_RUNTIME=1`
/// changes nothing.
#[cfg(not(any(test, debug_assertions, feature = "test-util")))]
pub(crate) const FAKE_RUNTIME_RELEASE_REFUSAL: &str = "[runtime] kind = \"fake\" is not available in a release build: the test stand-in is left out of it, and BATONLY_ALLOW_FAKE_RUNTIME=1 does not bring it back. Set kind = \"openclaw\" or \"hermes\" in connector.toml, or use a debug build (cargo build) to try the flow with the fake runtime";

/// `kind = "fake"` answers every task with a canned reply and runs no
/// agent, so a connector refuses it unless `allow` (the value of
/// [`ALLOW_FAKE_RUNTIME_ENV`]) is `1`: a B who left it in `connector.toml` would
/// otherwise serve A stand-in replies as real results (#287).
///
/// # Errors
///
/// The fake runtime without the opt-in.
pub fn check_fake_runtime_allowed(
    runtime: &RuntimeConfig,
    allow: Option<std::ffi::OsString>,
) -> Result<(), String> {
    #[cfg(not(any(test, debug_assertions, feature = "test-util")))]
    if matches!(runtime, RuntimeConfig::Fake { .. }) {
        // No opt-in helps: the stand-in is not in this binary (#359).
        let _ = allow;
        return Err(FAKE_RUNTIME_RELEASE_REFUSAL.to_owned());
    }
    if !matches!(runtime, RuntimeConfig::Fake { .. }) || allow.is_some_and(|v| v == "1") {
        return Ok(());
    }
    Err(format!(
        "[runtime] kind = \"fake\" answers every task with a canned reply and runs no agent; it is for tests only. Set kind = \"openclaw\" or \"hermes\" in connector.toml, or set {ALLOW_FAKE_RUNTIME_ENV}=1 to run the stand-in anyway"
    ))
}

/// Why a runtime kind cannot serve `isolation = "per_requester"` from
/// `connector run`, or `None` when it can (12c 6a2 B5j, the lift).
///
/// OpenClaw and Hermes have their copy router and their builder in
/// `run_from_config`. The fake runtime is test-only: `connector run` builds
/// no router for it (tests set `DaemonOptions.copies` directly), so a copy's
/// agent on it would be served by a shared adapter with no gate.
fn copies_blocker(kind: &RuntimeConfig) -> Option<&'static str> {
    match kind {
        RuntimeConfig::Openclaw { .. } | RuntimeConfig::Hermes { .. } => None,
        RuntimeConfig::Boxed {} => Some("the boxed runtime serves one shared agent, not copies"),
        RuntimeConfig::Fake { .. } => {
            Some("the fake runtime serves no copies from `connector run`")
        }
    }
}

/// `isolation = "per_requester"` needs the runtime's copy task path
/// ([`copies::CopyRouter`]). Since the lift (12c 6a2 B5j) OpenClaw and
/// Hermes are served; every other refusal stays where it was: config time in
/// `check_isolation` (Windows, `multiple_requesters`, reserved IDs, Hermes
/// `per_requester_supported`, no payer, `[instances]`), start time in the
/// daemon (`check_copies_remain`, `mixed_payer`, `disk_low`, unmigrated
/// grants). A runtime kind with a blocker keeps `per_requester_not_served`.
///
/// # Errors
///
/// The refusal, for B.
pub fn check_copies_served(cfg: &ConnectorConfig) -> Result<(), String> {
    let per = cfg.per_requester_agents();
    if per.is_empty() {
        return Ok(());
    }
    let kind = match cfg.runtime {
        RuntimeConfig::Fake { .. } => "fake",
        RuntimeConfig::Openclaw { .. } => "openclaw",
        RuntimeConfig::Hermes { .. } => "hermes",
        RuntimeConfig::Boxed {} => "boxed",
    };
    if let Some(why) = copies_blocker(&cfg.runtime) {
        return Err(format!(
            "agent {} has isolation = \"per_requester\", which this build does not serve with the {kind} runtime ({why}; per_requester_not_served). Remove the setting to share the agent as before",
            per[0]
        ));
    }
    // Belt and braces: `check_isolation` refuses Windows when the config is
    // parsed; this keeps the rule if a config is ever built another way.
    if cfg!(windows) {
        return Err(format!(
            "{} [agent {}]",
            config::PER_REQUESTER_WINDOWS_STOP,
            per[0]
        ));
    }
    Ok(())
}

/// The code of the refusal to start with no `per_requester` agent while the
/// store still holds copies (12c 6a2 B5i, P3).
pub const PER_REQUESTER_COPIES_REMAIN_CODE: &str = "per_requester_copies_remain";

/// The refusal for `n` copies left, counted by state in `by_state`
/// ([`check_copies_remain`]). No name, path or content of a copy.
fn copies_remain_text(by_state: &BTreeMap<&'static str, usize>) -> String {
    let n: usize = by_state.values().sum();
    let counts = by_state
        .iter()
        .map(|(s, c)| format!("{c} {s}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "connector.toml has no agent with isolation = \"per_requester\", but this connector still holds {n} cop{} of earlier requesters ({counts}). It does not start over them: their conversations and files would stay on disk with nothing serving or deleting them ({PER_REQUESTER_COPIES_REMAIN_CODE}). Three ways out, each with isolation = \"per_requester\" set again so the connector can run: (1) revoke the grants (`batonly grant revoke`); the copies are kept until retention ends and then deleted; (2) wait for that retention to end with the connector running; (3) delete them now with `batonly-connector instance purge`, or `batonly connector relay erase`, which ends every pair. Then remove the setting and start again",
        if n == 1 { "y" } else { "ies" }
    )
}

/// The task store for a look at the copies, or `None` before it exists. An
/// older store is migrated as the daemon would right after (the caller holds
/// the connector's lock): it may hold copies.
fn open_store_for_copies(cdir: &Path) -> Result<Option<TaskStore>, String> {
    let path = cdir.join("tasks.sqlite");
    if !path.exists() {
        return Ok(None);
    }
    match TaskStore::open_read_only(&path) {
        Ok(s) => Ok(Some(s)),
        Err(crate::store::StoreError::TooOld(_)) => TaskStore::open(&path)
            .map(Some)
            .map_err(|e| format!("the copies cannot be checked: {e}")),
        Err(e) => Err(format!("the copies cannot be checked: {e}")),
    }
}

/// Every copy ID the store ever held, in any state (a purged copy's
/// tombstone included): what the connector's own records can vouch for.
/// Rows are never deleted, and a row is written before the runtime is
/// touched, so an ID a copy was ever made under is here.
///
/// # Errors
///
/// The store cannot be read (nothing is then claimed).
pub fn known_copy_ids(cdir: &Path) -> Result<BTreeSet<String>, String> {
    Ok(match open_store_for_copies(cdir)? {
        Some(s) => s
            .instance_ids_ever()
            .map_err(|e| format!("the copies cannot be checked: {e}"))?
            .into_iter()
            .collect(),
        None => BTreeSet::new(),
    })
}

/// A connector with no `per_requester` agent starts only when its store
/// holds no copy (live, retained, held, suspended or failed: every one that
/// is not purged). Serving no copies while some exist is the worst state:
/// no gate and no copy adapter, and their data on disk with nothing to
/// delete it (12c 6a2 B5i, P3; closes B1B-04). Read before the runtime is
/// touched, under the connector's lock.
///
/// # Errors
///
/// The refusal, or the store that cannot be read (fail closed).
pub fn check_copies_remain(cfg: &ConnectorConfig, cdir: &Path) -> Result<(), String> {
    if !cfg.per_requester_agents().is_empty() {
        return Ok(());
    }
    let Some(store) = open_store_for_copies(cdir)? else {
        return Ok(());
    };
    let left = store
        .unpurged_instances()
        .map_err(|e| format!("the copies cannot be checked: {e}"))?;
    if left.is_empty() {
        return Ok(());
    }
    let mut by_state: BTreeMap<&'static str, usize> = BTreeMap::new();
    for r in &left {
        *by_state.entry(r.state.as_str()).or_default() += 1;
    }
    Err(copies_remain_text(&by_state))
}

/// The exit status of a connector that stopped because its own device key
/// changed (#279, plan § 2.3 step 7): not zero, so a service manager that
/// restarts on failure (launchd `KeepAlive` with `SuccessfulExit = false`,
/// systemd `Restart=on-failure`) starts it again on the new key. `75` is
/// `EX_TEMPFAIL`: try again.
pub const EXIT_ROTATED: u8 = 75;

/// How [`serve`] and [`run_from_config`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// Asked to stop (Ctrl-C, SIGTERM).
    Stopped,
    /// Stopped for a key change: exit with [`EXIT_ROTATED`].
    Rotated,
    /// Stopped at a quiet moment to load changed skills (C19): the caller
    /// runs the connector again in the same process.
    Reload,
}

/// Wait for `shutdown` or for the daemon's request to exit for a key change,
/// whichever comes first.
pub async fn wait_for_end(d: &Daemon, shutdown: impl Future<Output = ()>) -> Ended {
    let mut rx = d.shared.rotation_exit.subscribe();
    let mut stop_rx = d.shared.stop_exit.subscribe();
    let mut reload_rx = d.shared.reload_exit.subscribe();
    tokio::select! {
        () = shutdown => Ended::Stopped,
        r = reload_rx.wait_for(|r| *r) => if r.is_ok() { Ended::Reload } else { Ended::Stopped },
        // The result is not read: a closed channel would be a stop too, and
        // its sender lives in `Shared`, which `d` holds.
        _ = stop_rx.wait_for(|s| *s) => Ended::Stopped,
        r = rx.wait_for(|r| *r) => if r.is_ok() { Ended::Rotated } else { Ended::Stopped },
    }
}

/// Run by the service manager, standard error is `logs/connector.log`: take
/// it over so it is rotated (5 MiB, 3 kept; #286). In a terminal, nothing.
fn adopt_service_log(cdir: &Path) {
    let _ = batonly_core::log::adopt_service_log(
        &cdir.join("logs").join("connector.log"),
        batonly_core::log::CONNECTOR_ROTATION,
    );
}

/// What every process that runs the daemon calls first, before it opens any
/// of B's keys: B's own keys go into the OS key store when one can be used
/// (#470); where it can't (a server with no desktop session, a locked
/// keychain) they stay owner-only files and the log says why.
/// `BATONLY_KEY_STORE` still decides first. The one place for it: the
/// standalone `batonly-connector` and `batonly connector run` both call it,
/// and a service runs one of them. Every other process follows a directory
/// that was moved already.
pub fn init_key_store() {
    device_dir::set_key_store_preference(batonly_core::crypto::KeyStorePreference::Auto);
}

/// `batonly connector run`: load `connector.toml` (or `config`), set up the
/// runtime it names, run the daemon until Ctrl-C, then stop it.
///
/// # Errors
///
/// A message for the user: a bad config, no acceptance of the Beta Terms
/// on this computer ([`crate::terms::NOT_AGREED`], C79), a runtime that
/// cannot be set up, or a daemon that is already running.
pub async fn run_from_config(
    data_dir: &Path,
    config: Option<&Path>,
    relay: Option<String>,
) -> Result<Ended, String> {
    run_from_config_in(data_dir, config, relay, &crate::terms::places()).await
}

/// [`run_from_config`] with the Beta Terms record read from `terms` (the
/// folders [`crate::terms::places`] gives; tests give their own).
#[allow(clippy::too_many_lines)] // the start, in order
async fn run_from_config_in(
    data_dir: &Path,
    config: Option<&Path>,
    relay: Option<String>,
    terms: &[PathBuf],
) -> Result<Ended, String> {
    let path = config.map_or_else(|| config_path(data_dir), Path::to_path_buf);
    if path.exists() {
        // It names B's runtime and paths: owner-only, like the stores.
        device_dir::private_file(&path).map_err(|e| e.to_string())?;
    }
    let mut cfg = ConnectorConfig::load(&path).map_err(|e| e.to_string())?;
    // Existing shares, including queued cards and saved grants, must stop
    // before touching the setup, opening the inbox or connecting to a relay.
    if setup::BOX_SHARING_PAUSED && matches!(cfg.runtime, RuntimeConfig::Boxed {}) {
        return Err(setup::InitError::BoxSharingPaused.to_string());
    }
    note_model_key_vars(&cfg);
    // `--relay` replaces the config's relay (checked as the file loads)
    // and is held to the same rule: never `ws://` to another host.
    if let Some(url) = &relay {
        relay_url::check(relay_url::FLAG, url).map_err(|e| e.to_string())?;
    }
    check_fake_runtime_allowed(&cfg.runtime, std::env::var_os(ALLOW_FAKE_RUNTIME_ENV))?;
    check_copies_served(&cfg)?;
    // C79: no sharing without the Beta Terms accepted on this computer, in
    // the app or at a terminal. Checked once the config is read and before
    // anything is set up or started; nobody is asked here (a service, a
    // script): `batonly connector run` asks first at a terminal.
    crate::terms::require_in(terms)?;
    // Accepted: a later refusal is written at once, not an hour on.
    crate::terms::refusal_forget(data_dir);
    let cdir = connector_dir(data_dir);
    private_dir(&cdir).map_err(|e| e.to_string())?;
    adopt_service_log(&cdir);
    // Held from here, before the runtime is set up: two connectors on one
    // data directory would rebuild the same shared agent home, and one
    // would stop the other's gateway.
    let lock = DaemonLock::take(data_dir)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("a connector is already running on {}", data_dir.display()))?;
    // Marks a previous run left (it died mid-command) would read as
    // "running it now" while this one is still starting.
    clear_command_marks(&cdir);
    // No `per_requester` agent but copies in the store: refused before the
    // runtime is touched (12c 6a2 B5i). With none left, the way back from
    // OpenClaw's copy shape is made (B2-03).
    check_copies_remain(&cfg, &cdir)?;
    config::leave_openclaw_copies(&cfg, &cdir, known_copy_ids(&cdir)?)
        .await
        .map_err(|e| e.to_string())?;
    let (peers, _) = DataDir::new(data_dir).load_peers();
    let ids: Vec<DeviceId> = peers.iter().map(|p| p.record.device_id.clone()).collect();
    if let Some(chosen) = relay_url::chosen(relay.as_deref(), cfg.relay.as_deref(), &peers) {
        // With no relay named, the earliest pairing's is used: a peer file
        // naming `ws://` to another host (pairing refuses such a link) is
        // refused here like a config's, before a runtime is set up. The
        // relay client would refuse every connection to it, forever.
        if let Some(p) = chosen.refusal() {
            return Err(p.error());
        }
        // A relay other than the one a device paired on: its tasks go
        // there, not here. Said, not refused (one relay may have two
        // addresses).
        if let Some(m) = chosen.mismatch(&peers) {
            batonly_core::elog!("batonly-connector: warning: {}", m.warning());
        }
    }
    // Runtimes that need a per-peer identity before the first task (Hermes)
    // get one for each requester holding a live grant; later grants are
    // provisioned when issued.
    let now = Timestamp::now();
    // Its own store, under its lock: opened as the connector opens it.
    let live: Vec<(DeviceId, Grant)> = grants_by_peer(data_dir, false)
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|(_, g)| g.status == GrantStatus::Active && !g.is_expired_at(now))
        .collect();
    let granted = peers_on_shared_agents(&live, &cfg.per_requester_agents());
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    if let RuntimeConfig::Fake { .. } = cfg.runtime {
        batonly_core::elog!(
            "batonly-connector: runtime \"fake\" ({ALLOW_FAKE_RUNTIME_ENV}=1): tasks are answered by a stand-in, not an agent"
        );
    }
    // Ctrl-C and SIGTERM are caught from here on, so a gateway the runtime
    // starts is stopped whenever the connector is asked to stop.
    let shutdown = shutdown_signal()?;
    // The Mode 2 proxy first: the runtime's profile names its port, and
    // Hermes's readiness probe goes through it.
    let mut mode2_proxy = None;
    let mut endpoint = None;
    if let Some(m2) = &cfg.mode2 {
        let e = crate::mode2::ProxyEndpoint::for_config(m2, &cdir)?;
        // A Hermes shared agent is allowed no tool: the proxy refuses any
        // model request of its profile that offers one (#438), but the
        // lookup tool when the agent's lookups are on (C62).
        let no_tools = matches!(cfg.runtime, RuntimeConfig::Hermes { .. });
        let allowed = hermes_lookup_tools(&cfg);
        let tools_needed = mode2_tools_needed(
            no_tools && allowed.is_empty(),
            config::mode3_enabled(&cfg, &cdir),
        );
        let mut bound =
            crate::mode2::bind_with_tools(m2, &e, no_tools, allowed, cfg.starter.as_ref()).await?;
        bound.1.tools_needed = tools_needed;
        // #524: a model with no zero-retention endpoint would fail every
        // Mode 2 call; the connector refuses to serve it.
        crate::mode2::check_model_at_start(&bound.0, m2.model.as_deref(), bound.1.tools_needed)
            .await?;
        mode2_proxy = Some((Arc::new(bound.0), bound.1));
        endpoint = Some(e);
    }
    // Mode 1 with Hermes (#438, #284), or with OpenClaw copies (12c 6a2 B2,
    // where `[runtime.model]` is accepted only for `per_requester`): the
    // metered Mode 1 proxy.
    let mut mode1_proxy = None;
    let mut mode1_endpoint = None;
    let mut mode1_key: Option<batonly_proxy::Secret> = None;
    let mut friends_check = None;
    if cfg.mode2.is_none()
        && let RuntimeConfig::Hermes { model: Some(m), .. }
        | RuntimeConfig::Openclaw { model: Some(m), .. } = &cfg.runtime
    {
        let allowed_tools = hermes_lookup_tools(&cfg);
        // Friends' endpoints need tool calling where the agent sends tools:
        // an OpenClaw copy always, a Hermes agent when lookups are on (C62).
        let tools =
            matches!(cfg.runtime, RuntimeConfig::Openclaw { .. }) || !allowed_tools.is_empty();
        // Friends' copies on the owner's OpenRouter key take the key box's
        // routing whether or not the key was set up with `friends = true`
        // (Steerer, 16 Dec): a key set by hand is no way around it.
        let routed;
        let m = if !m.friends && cfg.friends_route_on(m) {
            batonly_core::elog!(
                "batonly-connector: friends' copies on the owner's OpenRouter key take Batonly's friends' routing (its models, through endpoints that keep nothing), although [runtime.model] has no friends = true"
            );
            routed = config::HermesModel {
                friends: true,
                ..m.clone()
            };
            &routed
        } else {
            m
        };
        let (bound, e, key) = bind_mode1_proxy(m, &cdir, allowed_tools, tools).await?;
        let bound_proxy = Arc::new(bound.0);
        if m.friends {
            // Ends with the runtime when the connector stops.
            drop(crate::mode2::spawn_friends_refresh(
                Arc::clone(&bound_proxy),
                crate::owner_region::owner_region_from_os,
                tools,
            ));
            friends_check = Some(Arc::new(friends_check::FriendsCheck::new(
                Arc::clone(&bound_proxy),
                crate::owner_region::owner_region_from_os,
                tools,
            )));
        }
        mode1_proxy = Some((bound_proxy, bound.1, bound.2));
        mode1_endpoint = Some(e);
        mode1_key = key;
    }
    // C19: a skill switched on whose source changed is withdrawn before
    // anything loads, and each one switched on is listed for the cards.
    // The Phase 3 box setup keeps its switched-on skills in the canonical
    // box data folder, so its one-time setup is synced into the connector's
    // owner-skills store first.
    let box_root = if matches!(cfg.runtime, RuntimeConfig::Boxed {}) {
        match crate::box_paths::resolve_box_root(data_dir) {
            Ok(root) => Some(root),
            Err(e) => {
                batonly_core::elog!("batonly-connector: box data folder: {}", e.code());
                None
            }
        }
    } else {
        None
    };
    let owner_setup = owner_skills_at_start_with_box(&mut cfg, &cdir, box_root.as_deref());
    // #427: the shared skills, read once for the runtime and the cards.
    // #44: on a shared agent a skill a live Mode 1/2 grant holds back
    // (`never` or `ask`) is not loaded at all, so that friend's cards and
    // plain chat keep working. The live grants passed are the active ones
    // read above.
    let shared_skills = config::load_all_shared_skills_for_start(&cfg, &cdir, &live, now)
        .map_err(|e| e.to_string())?;
    let skill_runs_in = config::skill_runs_in(&cfg, &cdir, &shared_skills);
    for w in chat_skill_policy_warnings(&live, skill_runs_in.as_ref()) {
        batonly_core::elog!("batonly-connector: warning: {w}");
    }
    let copies_inputs = copies_inputs_for_run(
        &cfg,
        mode2_proxy.as_ref().map(|(p, _)| p).zip(endpoint.as_ref()),
        mode1_proxy
            .as_ref()
            .map(|(p, _, _)| p)
            .zip(mode1_endpoint.as_ref()),
        &shared_skills,
        mode1_key.as_ref(),
    )?;
    let built = config::build_runtime_for_mode3(
        &cfg,
        &cdir,
        &granted,
        Arc::clone(&clock),
        endpoint.as_ref(),
        mode1_endpoint.as_ref(),
        &shared_skills,
        copies_inputs,
    )
    .await
    .map_err(|e| e.to_string())?;
    let adapter = built.adapter;
    let mut o = options_from_config(data_dir, config, &cfg, Arc::clone(&adapter), relay);
    #[cfg(unix)]
    {
        o.mode3_openclaw = built.openclaw_mode3;
    }
    o.copies = built.copies;
    o.lock = Some(lock);
    o.control_socket = true;
    o.sharing = cfg.sharing.clone();
    o.skill_runs_in = skill_runs_in;
    o.owner_skills = owner_setup.map(|mut setup| {
        setup.loaded = shared_skills
            .iter()
            .map(|(a, v)| {
                (
                    a.clone(),
                    v.iter()
                        .map(|k| (k.name.clone(), k.sha256.clone()))
                        .collect(),
                )
            })
            .collect();
        setup.per_requester = cfg.per_requester_agents().into_iter().collect();
        setup.multiple_requesters = cfg.sharing.multiple_requesters;
        setup
    });
    // Starter tasks are available only when the proxy holds B's starter
    // key: `configured` comes from the bound key, never from the parsed
    // `[starter]` section alone (12Q-P-12).
    o.orchestrator.starter_configured = mode2_proxy.as_ref().is_some_and(|(_, s)| s.starter);
    o.mode2_proxy = mode2_proxy;
    o.mode1_proxy = mode1_proxy;
    o.friends_check = friends_check;
    o.clock = clock;
    // box.task.start can also run on an OpenClaw or Hermes connector.
    // Leave its runner absent so admission refuses before parsing input.
    if !setup::BOX_SHARING_PAUSED && !matches!(cfg.runtime, RuntimeConfig::Fake { .. }) {
        match crate::box_live::daemon_box_live(data_dir) {
            Ok(live) => {
                o.box_task_runner = Some(live.runner);
                o.box_task_probe_gate = Some(live.probe_gate);
            }
            Err(error) => {
                batonly_core::elog!("batonly-connector: live box tasks are unavailable: {error}");
            }
        }
    }
    batonly_core::elog!(
        "batonly-connector: {} paired device(s); Ctrl-C stops",
        ids.len()
    );
    serve(adapter, o, RUNTIME_WAIT_SAID_EVERY, shutdown).await
}

/// The owner's skills at start (C19): `None` for the fake runtime. For
/// each agent, a switched-on skill whose source changed is withdrawn, and
/// each switched-on skill `connector.toml` does not list is added to the
/// agent's skills (its ID is its name, its card name the readable one,
/// [`crate::cards::readable_name`], its description its one line), so the
/// card lists it as the terminal's listing would. The setup's `loaded`
/// is filled once the skills are read.
#[cfg(test)]
fn owner_skills_at_start(cfg: &mut ConnectorConfig, cdir: &Path) -> Option<OwnerSkillsSetup> {
    owner_skills_at_start_with_box(cfg, cdir, None)
}

/// [`owner_skills_at_start`], with the Phase 3 box's canonical data folder
/// when the runtime is boxed: the box setup's switched-on skills are synced
/// into the connector's owner-skills store and its cleaned switched-on
/// folder is listed as an owner-skills root, so the Offer screen and the
/// friend's cards include them (with their card files on to start).
#[doc(hidden)]
pub fn owner_skills_at_start_with_box(
    cfg: &mut ConnectorConfig,
    cdir: &Path,
    box_root: Option<&Path>,
) -> Option<OwnerSkillsSetup> {
    if let RuntimeConfig::Fake { .. } = cfg.runtime {
        return None;
    }
    let mut roots = crate::owner_skills::roots(&cfg.runtime);
    if matches!(cfg.runtime, RuntimeConfig::Boxed {})
        && let Some(box_root) = box_root
    {
        if let Some(a) = cfg.agents.first()
            && let Err(e) = crate::owner_skills::sync_box_skills(cdir, box_root, &a.id)
        {
            batonly_core::elog!("batonly-connector: box switched-on skills: {e}");
        }
        match crate::owner_skills::box_switched_on_root(box_root) {
            Ok(root) => roots.push(root),
            Err(e) => batonly_core::elog!("batonly-connector: box switched-on skills: {e}"),
        }
    }
    let mut listed = BTreeMap::new();
    for a in &mut cfg.agents {
        listed.insert(
            a.id.clone(),
            a.skills
                .iter()
                .map(|s| s.id.clone())
                .collect::<BTreeSet<_>>(),
        );
        match crate::owner_skills::check_sources(cdir, &a.id) {
            Ok(gone) => owner_skills_ops::log_withdrawn(cdir, &a.id, &gone),
            Err(e) => batonly_core::elog!("batonly-connector: skills of {}: {e}", a.id),
        }
        let sources = match crate::owner_skills::load(cdir, &a.id) {
            Ok(r) => r.map(|r| r.sources).unwrap_or_default(),
            Err(e) => {
                batonly_core::elog!("batonly-connector: skills of {}: {e}", a.id);
                Vec::new()
            }
        };
        let approved = crate::shared_skills::approved(cdir, &a.id)
            .map(|x| x.skills)
            .unwrap_or_default();
        for src in sources {
            if a.skills.iter().any(|s| s.id == src.name) {
                continue;
            }
            let description = approved
                .iter()
                .find(|k| k.name == src.name)
                .map(|k| k.description.clone());
            a.skills.push(SkillSpec {
                name: Some(crate::cards::readable_name(&src.name)),
                id: src.name,
                description,
                tags: Vec::new(),
            });
        }
    }
    let lookups = cfg
        .agents
        .iter()
        .filter(|a| cfg.lookups_given(&a.id))
        .map(|a| a.id.clone())
        .collect();
    Some(OwnerSkillsSetup {
        roots,
        loaded: BTreeMap::new(),
        listed,
        lookups,
        per_requester: BTreeSet::new(),
        multiple_requesters: false,
    })
}

/// An OpenClaw or Hermes agent served with a copy per requester gets the copies'
/// inputs: the bound proxies (shared with the daemon, not rebound), also for
/// Hermes (12c 6a2 B5h). Every other config gets none.
fn copies_inputs_for_run(
    cfg: &ConnectorConfig,
    mode2: Option<(&Arc<batonly_proxy::Proxy>, &crate::mode2::ProxyEndpoint)>,
    mode1: Option<(&Arc<batonly_proxy::Proxy>, &crate::mode2::ProxyEndpoint)>,
    shared_skills: &BTreeMap<String, Vec<crate::shared_skills::SharedSkill>>,
    mode1_key: Option<&batonly_proxy::Secret>,
) -> Result<Option<config::CopiesInputs>, String> {
    if cfg.per_requester_agents().is_empty()
        || !matches!(
            cfg.runtime,
            RuntimeConfig::Openclaw { .. } | RuntimeConfig::Hermes { .. }
        )
    {
        return Ok(None);
    }
    config::copies_inputs(cfg, mode2, mode1, shared_skills, mode1_key)
        .map(Some)
        .map_err(|e| e.to_string())
}

/// The requesters that hold a live grant for a **shared** agent
/// (`live`), the only ones the shared adapter may give a peer. A grant that
/// names an agent served with a copy per requester (`per`) is left out
/// whole: a copy's requester must have no peer on the shared entry (D26,
/// 12c 6a2 B5g), whatever else the grant names (fail closed).
pub(crate) fn peers_on_shared_agents(live: &[(DeviceId, Grant)], per: &[String]) -> Vec<DeviceId> {
    live.iter()
        .filter(|(_, g)| {
            !g.agents
                .iter()
                .any(|a| per.iter().any(|p| p == a.agent_id.as_str()))
        })
        .map(|(p, _)| p.clone())
        .collect()
}

/// The daemon options `connector.toml` sets directly: agents, relay
/// (`relay`, from `--relay`, wins), storage origins (RL-09) and caps.
fn options_from_config(
    data_dir: &Path,
    config: Option<&Path>,
    cfg: &ConnectorConfig,
    adapter: Arc<dyn RuntimeAdapter>,
    relay: Option<String>,
) -> DaemonOptions {
    let mut o = DaemonOptions::new(data_dir.to_path_buf(), cfg.agents.clone(), adapter);
    o.relay_url = relay.or_else(|| cfg.relay.clone());
    o.blob_origins.clone_from(&cfg.blob_origins);
    o.other_config_file = config_ops::names_other_file(data_dir, config);
    o.orchestrator.default_wall_clock_s = Some(cfg.caps.default_wall_clock_s);
    o.orchestrator.max_mode3_concurrent = cfg.mode3.max_concurrent;
    o.orchestrator.max_mode3_per_peer = cfg.mode3.max_per_peer;
    if let Some(s) = &cfg.starter {
        o.orchestrator.starter_daily_budget_usd = s.daily_budget_usd.clone();
    }
    // The budget day is B's local day (spec § 7, D8).
    o.orchestrator.starter_local_offset = true;
    crate::starter::prime_local_offset(Timestamp::now());
    #[cfg(unix)]
    {
        o.mode3_host = mode3_host_config(data_dir, cfg);
    }
    o.mode3_sandboxes = config::mode3_sandboxes(cfg, &connector_dir(data_dir));
    o
}

/// The Mode 3 attempt host's settings from `connector.toml`: only for a
/// runtime that serves Mode 3 with Mode 2 ([`ConnectorConfig::mode3_runtime`];
/// the attempts' model sessions run on A's key through the Mode 2 proxy),
/// and only when the `batonly-ssh` wrapper sits beside this executable.
/// `None` leaves Mode 3 unserved. For OpenClaw the host is installed only
/// with the adapter that holds the slot pool
/// ([`DaemonOptions::mode3_openclaw`]); the Hermes program is not used
/// then.
#[cfg(unix)]
fn mode3_host_config(
    data_dir: &Path,
    cfg: &ConnectorConfig,
) -> Option<crate::mode3::host::HostConfig> {
    cfg.mode3_runtime()?;
    let (program, wrapper) = config::mode3_programs()?;
    let data = std::path::absolute(data_dir).ok()?;
    let mut h = crate::mode3::host::HostConfig::new(
        data.clone(),
        connector_dir(&data),
        mode3_hermes_bin(cfg),
        wrapper,
        program,
    );
    h.max_stream_bytes = cfg.mode3.max_stream_bytes;
    h.limits = cfg.mode3.call_limits();
    h.keep_failure_logs = cfg.mode3.keep_failure_logs;
    Some(h)
}

/// The Hermes program the Mode 3 host starts (#1342): the one file the
/// release and trust check and the shared gateway use
/// ([`crate::runtime::hermes::supervisor::hermes_program`]), resolved once
/// here and not again per attempt. When there is none, the name as given
/// (each attempt then refuses, as before).
#[cfg(unix)]
fn mode3_hermes_bin(cfg: &ConnectorConfig) -> PathBuf {
    let hermes_bin = match &cfg.runtime {
        RuntimeConfig::Hermes { hermes_bin, .. } => hermes_bin.clone(),
        _ => None,
    };
    crate::runtime::hermes::supervisor::hermes_program(hermes_bin.as_deref())
        .unwrap_or_else(|_| hermes_bin.unwrap_or_else(|| PathBuf::from("hermes")))
}

/// Every variable of this process whose value is exactly B's Mode 1 model
/// key (#1598; a key of at least 16 characters,
/// [`crate::starter::note_model_key_envs`]), also under a name the config
/// does not give, noted for the scrub
/// ([`crate::starter::note_model_key_envs`]) before the connector starts any
/// child: the key is read, compared and dropped (names only). A key that
/// cannot be read is reported where the proxy binds, not here.
fn note_model_key_vars(cfg: &ConnectorConfig) {
    let Some(m) = cfg.runtime_model() else {
        return;
    };
    let key = crate::mode2::mode1_upstream(m).ok().and_then(|(_, k)| k);
    let _ = crate::starter::note_model_key_envs(
        m.api_key_env.as_deref(),
        key.as_ref().map(batonly_proxy::Secret::expose),
        std::env::vars_os(),
    );
}

/// The Mode 1 proxy for the Hermes shared agent's model `m` (#438): the
/// shared agent's model calls go through it, it holds B's key and refuses
/// tools, and the agent's home holds only the profile token; a new one at
/// every start. Metered (#284): each Mode 1 task runs in a session there,
/// capped on B's key, with the caps [`crate::mode2::mode1_caps_at_start`]
/// finds enforceable, and the probe budget kept in `cdir`. With
/// `[runtime.model] friends` (C16) it serves friends' cards: the start check
/// ([`crate::mode2::plan_friends_at_start`], with tool calling when `tools`)
/// picks the model the agent's or copies' settings name.
async fn bind_mode1_proxy(
    m: &config::HermesModel,
    cdir: &Path,
    allowed_tools: Vec<String>,
    tools: bool,
) -> Result<
    (
        (
            batonly_proxy::Proxy,
            crate::mode2::Mode2Settings,
            crate::policy::Mode1Caps,
        ),
        crate::mode2::ProxyEndpoint,
        Option<batonly_proxy::Secret>,
    ),
    String,
> {
    let (upstream, key) = crate::mode2::mode1_upstream(m)?;
    if let Some(line) = crate::mode2::model_key_source_line(m) {
        batonly_core::elog!("{line}");
    }
    let (proxy, e) = crate::mode2::bind_mode1_with_tools(
        &m.model,
        upstream,
        key.clone(),
        Some(crate::mode2::Mode1Metering {
            prices: crate::mode2::mode1_prices(m),
            connector_dir: cdir.to_owned(),
            friends: m.friends,
        }),
        allowed_tools,
    )
    .await?;
    // An OpenRouter key's refusals on friends' cards are read as the key's
    // (C16 part 4), with or without `friends = true` (Tess, 16 Dec).
    proxy.set_owner_key_openrouter(m.provider == "openrouter");
    let mut e = e;
    if m.friends
        && let Some(model) = crate::mode2::plan_friends_at_start(
            &proxy,
            &crate::mode2::friends_models(crate::owner_region::owner_region_from_os().as_deref()),
            tools,
        )
        .await
    {
        e.model = model;
    }
    let caps = crate::mode2::mode1_caps_at_start(&proxy, m).await;
    Ok((
        (proxy, crate::mode2::Mode2Settings::default(), caps),
        e,
        key,
    ))
}

/// What admission knows of agent `a`: the skills and modes the connector
/// serves it with. Mode 3 is among them only with the agent's sandbox
/// (`mode3`: the agent is set up and the connector hosts Mode 3), and then
/// with the template's skills; without it the offer is the Mode 1/2 one.
fn agent_offer(
    a: &AgentSpec,
    offered_modes: &[Mode],
    runs_in: Option<&BTreeMap<String, BTreeMap<String, Vec<String>>>>,
    mode1_caps: crate::policy::Mode1Caps,
    mode3: Option<&batonly_core::mode3::CardSandbox>,
) -> AgentOffer {
    AgentOffer {
        skills: chat_offer(a, runs_in),
        skill_labels: a.skills.iter().map(|s| (s.id.clone(), s.label())).collect(),
        modes: offered_modes
            .iter()
            .copied()
            .filter(|m| *m != Mode::AHostsExecution || mode3.is_some())
            .collect::<BTreeSet<_>>(),
        loaded: loaded_chat(a, runs_in),
        carried_skills: None,
        carried_unreadable: false,
        mode1_caps,
        mode3: mode3.cloned(),
        mode3_skills: if mode3.is_some() {
            mode3_skills(a, runs_in)
        } else {
            BTreeSet::new()
        },
        owner_dir: None,
        owner: None,
    }
}

/// The skills a Mode 3 task for agent `a` may name: the configured skills
/// its approved template has (`runs_in` `mode3`).
fn mode3_skills(
    a: &AgentSpec,
    runs_in: Option<&BTreeMap<String, BTreeMap<String, Vec<String>>>>,
) -> BTreeSet<String> {
    let Some(skills) = runs_in.and_then(|r| r.get(&a.id)) else {
        return BTreeSet::new();
    };
    a.skills
        .iter()
        .filter(|s| {
            skills
                .get(&s.id)
                .is_some_and(|w| w.iter().any(|x| x == "mode3"))
        })
        .map(|s| s.id.clone())
        .collect()
}

/// The warning for a grant that names mode 3 to a device B does not hold as
/// its own (`own`): nothing is admitted until B marks it.
fn mode3_own_device_warning(peer: &DeviceId, grant: &Grant, own: bool) -> Option<String> {
    (!own
        && grant
            .agents
            .iter()
            .any(|a| a.modes.contains(&Mode::AHostsExecution)))
    .then(|| {
        format!(
            "the grant for {peer} names mode 3, but that device is not marked as your own: its card will show the agent's sandbox (image, egress), and no mode 3 task is admitted until you mark it (`batonly connector own`)"
        )
    })
}

/// Why `grant` cannot be issued for its Mode 3: an agent it allows mode 3
/// for is not one this connector serves Mode 3 for (`ready`). A grant
/// never promises a mode the agent's card will not list.
fn mode3_not_ready(
    grant: &Grant,
    ready: &BTreeMap<String, batonly_core::mode3::CardSandbox>,
) -> Option<String> {
    let a = grant.agents.iter().find(|a| {
        a.modes.contains(&Mode::AHostsExecution) && !ready.contains_key(a.agent_id.as_str())
    })?;
    let id = a.agent_id.as_str();
    Some(format!(
        "mode 3 is not set up for agent {id}: give it a sandbox ([agents.mode3.sandbox] in connector.toml), enable its Mode 3 template (`batonly connector mode3 enable {id}`) and restart the connector; or share only the agents that have it (--agent)"
    ))
}

/// The skills admission accepts for agent `a` (#427): with the
/// runtime's loaded skills known ([`DaemonOptions::skill_runs_in`]), only
/// the configured skills it loads for Modes 1 and 2 (`chat`), so a task
/// naming a label-only or Mode-3-only skill is refused `skill_unknown`
/// (Mode 3 is refused anyway until it is served); otherwise (the fake
/// runtime) every configured skill.
fn chat_offer(
    a: &AgentSpec,
    runs_in: Option<&BTreeMap<String, BTreeMap<String, Vec<String>>>>,
) -> BTreeSet<String> {
    a.skills
        .iter()
        .filter(|s| {
            runs_in.is_none_or(|r| {
                r.get(&a.id)
                    .and_then(|m| m.get(&s.id))
                    .is_some_and(|w| w.iter().any(|x| x == "chat"))
            })
        })
        .map(|s| s.id.clone())
        .collect()
}

/// The skills the runtime loads into agent `a`'s every Mode 1 and 2 task
/// (#427): its `chat` skills ([`DaemonOptions::skill_runs_in`]); none for
/// the fake runtime.
fn loaded_chat(
    a: &AgentSpec,
    runs_in: Option<&BTreeMap<String, BTreeMap<String, Vec<String>>>>,
) -> BTreeSet<String> {
    runs_in
        .and_then(|r| r.get(&a.id))
        .into_iter()
        .flatten()
        .filter(|(_, w)| w.iter().any(|x| x == "chat"))
        .map(|(k, _)| k.clone())
        .collect()
}

/// What of a card a start compares with the card last sent (#427): its
/// skills, the per-skill `runs_in` and the Mode 3 sandbox if it has one,
/// as a SHA-256 hex of their JSON. The
/// revision, the time and the signature change on every build and are
/// left out.
/// The starter status a card carries, as the string kept to tell a change
/// (`None`: the card has none).
fn card_starter_said(card: &Value) -> Option<String> {
    card.pointer("/capabilities/extensions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|e| e.get("uri").and_then(Value::as_str) == Some(card::COMPUTE_EXTENSION))
        .and_then(|e| e.pointer("/params/starter"))
        .map(Value::to_string)
}

fn card_fingerprint(card: &Value) -> String {
    use sha2::{Digest, Sha256};
    let params = card
        .pointer("/capabilities/extensions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|e| e.get("uri").and_then(Value::as_str) == Some(card::COMPUTE_EXTENSION))
        .and_then(|e| e.get("params"))
        .cloned()
        .unwrap_or(Value::Null);
    let skills = params.get("skills").cloned().unwrap_or(Value::Null);
    let card_skills = card.get("skills").cloned().unwrap_or(Value::Null);
    // #425: what a `per_requester` card says of the copy counts too (a new
    // epoch or retention is a new card); a `shared` card's fingerprint is
    // what it was before the field existed (sending `shared` is no change).
    let mut parts = vec![card_skills, skills];
    if params.get("isolation").and_then(Value::as_str) == Some(card::ISOLATION_PER_REQUESTER) {
        for k in ["isolation", "conversation_epoch", "retention"] {
            parts.push(params.get(k).cloned().unwrap_or(Value::Null));
        }
    }
    // The Mode 3 sandbox too, when the card has one (enabling, changing or
    // withdrawing Mode 3 takes effect at a restart). A card without one
    // keeps the fingerprint it always had, so nothing is re-sent for it.
    let sandbox = params
        .get("modes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|m| m.get("mode").and_then(Value::as_u64) == Some(3))
        .and_then(|m| m.get("sandbox"));
    if let Some(sb) = sandbox {
        parts.push(json!({"mode3": sb}));
    }
    // The starter status, when the card has one (a change in it is a new
    // card). A card without one keeps the fingerprint it always had, so
    // nothing is re-sent for an agent with no starter tasks.
    if let Some(st) = params.get("starter") {
        parts.push(json!({"starter": st}));
    }
    // C18: an agent offered as cards (its sentences and file switches are
    // in `skills` already), and the file limits that go with it. A card
    // without `cards` keeps the fingerprint it always had.
    if let Some(c) = params.get("cards") {
        parts.push(json!({"cards": c, "limits": params.get("limits")}));
    }
    let text = Value::Array(parts).to_string();
    Sha256::digest(text.as_bytes())
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            use std::fmt::Write as _;
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// For one agent of a grant: the skills the runtime loads for Modes 1 and
/// 2 (`chat`) that the grant marks `never` and `ask` (#427).
pub(super) struct LoadedSkillPolicies<'a> {
    pub(super) agent: &'a batonly_core::grant::AgentGrant,
    pub(super) never: Vec<&'a str>,
    pub(super) ask: Vec<&'a str>,
}

/// [`LoadedSkillPolicies`] of each agent of `g` with a loaded skill marked
/// `never` or `ask`; none without the runtime's loaded skills
/// ([`DaemonOptions::skill_runs_in`]). [`chat_skill_policy_warnings`] words
/// them for B's log; `grant.preview` codes them.
pub(super) fn loaded_skill_policies<'a>(
    g: &'a Grant,
    runs_in: Option<&'a BTreeMap<String, BTreeMap<String, Vec<String>>>>,
) -> Vec<LoadedSkillPolicies<'a>> {
    use batonly_core::grant::SkillPolicy;
    let Some(runs_in) = runs_in else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for a in &g.agents {
        let Some(chat) = runs_in.get(a.agent_id.as_str()) else {
            continue;
        };
        let loaded = chat
            .iter()
            .filter(|(_, w)| w.iter().any(|x| x == "chat"))
            .map(|(k, _)| k.as_str());
        let mut never = Vec::new();
        let mut ask = Vec::new();
        for k in loaded {
            match a.skill_policy(Some(k)) {
                SkillPolicy::Never => never.push(k),
                SkillPolicy::Ask => ask.push(k),
                SkillPolicy::Auto => {}
            }
        }
        if !never.is_empty() || !ask.is_empty() {
            out.push(LoadedSkillPolicies {
                agent: a,
                never,
                ask,
            });
        }
    }
    out
}

/// #427: a skill the runtime loads for Modes 1 and 2 is in the shared
/// agent's context whichever skill a task names, so a grant's policy for it
/// applies to every Mode 1 and 2 task for that agent (admission takes the
/// strictest). One warning per grant and agent where that is not `auto`:
/// `never` refuses all of that requester's tasks for the agent, `ask` makes
/// each one wait for B.
fn chat_skill_policy_warnings(
    grants: &[(DeviceId, Grant)],
    runs_in: Option<&BTreeMap<String, BTreeMap<String, Vec<String>>>>,
) -> Vec<String> {
    use batonly_core::grant::SkillPolicy;
    let mut out = Vec::new();
    for (peer, g) in grants {
        for LoadedSkillPolicies {
            agent: a,
            never,
            ask,
        } in loaded_skill_policies(g, runs_in)
        {
            // #444: plain chat too, whatever its own policy says.
            let plain = if a.plain_chat_policy() == SkillPolicy::Never {
                ""
            } else {
                ", plain questions (tasks with no skill) included"
            };
            if !never.is_empty() {
                out.push(format!(
                    "the grant to {peer} marks {} `never` for agent {}: a per-skill `never` applies to every task for that agent while the skill is loaded, so this requester's Mode 1 and 2 tasks for it are refused (skill_denied){plain}. Change the grant, or do not approve the skill for this agent",
                    never.join(", "),
                    a.agent_id
                ));
            }
            if !ask.is_empty() {
                let auto = if a.plain_chat_policy() == SkillPolicy::Auto {
                    " (its plain chat is `auto` but waits too; re-issue the grant with --skill ID=auto to let it run without you)"
                } else {
                    ""
                };
                out.push(format!(
                    "the grant to {peer} marks {} `ask` for agent {}: a per-skill `ask` applies to every task for that agent while the skill is loaded, so each of this requester's Mode 1 and 2 tasks for it waits for your approval{plain}{auto}",
                    ask.join(", "),
                    a.agent_id
                ));
            }
        }
    }
    out
}

/// Ctrl-C or (on Unix) `SIGTERM`, registered now.
// Registering can fail only on Unix; on Windows `ctrl_c` registers when polled.
#[cfg_attr(not(unix), allow(clippy::unnecessary_wraps))]
fn shutdown_signal() -> Result<std::pin::Pin<Box<dyn Future<Output = ()> + Send>>, String> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut int = signal(SignalKind::interrupt()).map_err(|e| e.to_string())?;
        let mut term = signal(SignalKind::terminate()).map_err(|e| e.to_string())?;
        Ok(Box::pin(async move {
            tokio::select! {
                _ = int.recv() => {}
                _ = term.recv() => {}
            }
        }))
    }
    #[cfg(not(unix))]
    {
        Ok(Box::pin(async {
            let _ = tokio::signal::ctrl_c().await;
        }))
    }
}

/// Start the daemon with `opts` (whose adapter is `adapter`), wait for
/// `adapter` to be ready (for as long as it takes, saying why every
/// `say_every`: [`wait_runtime_ready_until_ready`]) and run until `shutdown`
/// resolves. The daemon starts first and its start-up waits for the
/// runtime to be ready before it serves (reconciliation), so nothing is
/// served from an unready runtime; a runtime built for per-requester copies
/// ([`DaemonOptions::copies`]) is not ready until the daemon's own startup
/// has synced the copies, and the copies serve nothing until they are
/// synced. Starting the daemon first also keeps the status surface up while
/// the runtime is down: the control socket and the ticker's gateway recheck
/// serve the waiting line (C87). The runtime is stopped ([`RuntimeAdapter::stop`]) on every
/// way out: shutdown during the wait, a runtime refused by its lockdown, a
/// daemon that cannot start, and a normal stop.
///
/// # Errors
///
/// A message for the user: the runtime is refused by its lockdown, or the
/// daemon cannot start.
pub async fn serve(
    adapter: Arc<dyn RuntimeAdapter>,
    opts: DaemonOptions,
    say_every: Duration,
    shutdown: impl Future<Output = ()>,
) -> Result<Ended, String> {
    tokio::pin!(shutdown);
    // The daemon starts first, whatever the runtime. Its start-up waits for a
    // shared runtime to be ready before it serves (reconciliation), and a
    // copies-built adapter is not ready until the copies are synced (the sync
    // is the daemon's own startup, the router's `start`, retried inside it).
    // Either way the control socket and the ticker's gateway recheck serve
    // the status surface from the start, so the app and the terminal show the
    // waiting line while the gateway is down (C87, #1772).
    let d = match Daemon::start(opts) {
        Ok(d) => d,
        Err(e) => {
            adapter.stop().await;
            return Err(e.to_string());
        }
    };
    // Serve only a runtime that passed its lockdown and can run turns.
    // Meanwhile the sharing icon (#1316) hears "starting" from this loop.
    // Waited for as long as it takes (the process does not exit while the
    // runtime is down), saying why every `say_every`; a lockdown refusal ends
    // it at once.
    let mut say = |l: &str| batonly_core::elog!("{l}");
    let readiness = wait_runtime_ready_until_ready(adapter.as_ref(), say_every, &mut say);
    tokio::pin!(readiness);
    let mut starting_beat = tokio::time::interval(crate::sharing_icon::HEARTBEAT);
    let ready = loop {
        tokio::select! {
            r = &mut readiness => break r,
            _ = starting_beat.tick() => crate::sharing_icon::beat(crate::sharing_icon::Beat::Starting),
            () = &mut shutdown => {
                batonly_core::elog!("batonly-connector: stopping");
                // The sharing icon (#1316) starts taking itself away now.
                crate::sharing_icon::close();
                d.shutdown().await;
                adapter.stop().await;
                return Ok(Ended::Stopped);
            }
        }
    };
    if let Err(e) = ready {
        d.shutdown().await;
        adapter.stop().await;
        return Err(e);
    }
    batonly_core::elog!("batonly-connector: running as {}", d.handle().device_id());
    // The sharing icon (#1316) hears "on" from this loop every 2 s: when the
    // loop hangs, the beats stop and the icon says it can't tell.
    let ended = {
        let end = wait_for_end(&d, shutdown);
        tokio::pin!(end);
        let mut on_beat = tokio::time::interval(crate::sharing_icon::HEARTBEAT);
        loop {
            tokio::select! {
                e = &mut end => break e,
                _ = on_beat.tick() => crate::sharing_icon::beat(crate::sharing_icon::Beat::On),
            }
        }
    };
    // Stopping for good (not a restart after a key change): the sharing icon
    // starts taking itself away now, while the daemon winds down.
    if matches!(ended, Ended::Stopped) {
        crate::sharing_icon::close();
    }
    batonly_core::elog!("batonly-connector: stopping");
    d.shutdown().await;
    adapter.stop().await;
    Ok(ended)
}

/// How long `connector.stop` waits before it ends the process, so the
/// answer can reach the caller first. Best effort: nothing waits for the
/// write, so a loaded machine or a slow reader may see the connection close
/// before the answer. A caller must take that close as the stop under way.
const STOP_ANSWER_GRACE: Duration = Duration::from_millis(300);

/// How often `run_from_config` says in its log what it still waits for
/// while the runtime is not ready. The connector no longer gives up after
/// a fixed time (it used to exit after 180 s, status 2, and the service
/// manager started it again every 3 to 4 minutes while the OpenClaw
/// gateway was down: Tess, 16 Dec): it keeps waiting and says why once a
/// minute, and a lockdown refusal still ends it at once.
const RUNTIME_WAIT_SAID_EVERY: Duration = Duration::from_secs(60);

/// Wait until `adapter` reports [`Readiness::Ready`].
///
/// # Errors
///
/// A message naming the last reason, after `wait`.
pub async fn wait_runtime_ready(
    adapter: &dyn RuntimeAdapter,
    wait: Duration,
) -> Result<(), String> {
    wait_runtime(adapter, Some(wait), None, &mut |l: &str| {
        batonly_core::elog!("{l}");
    })
    .await
}

/// Wait until `adapter` reports [`Readiness::Ready`], for as long as it
/// takes: the reason is said through `say` when it changes and again every
/// `say_every` while it stays the same (the connector's log; no secret is
/// in it, only the adapter's reason as `waiting for the runtime` says it).
///
/// # Errors
///
/// A lockdown refusal only (it does not fix itself).
pub async fn wait_runtime_ready_until_ready(
    adapter: &dyn RuntimeAdapter,
    say_every: Duration,
    say: &mut (dyn FnMut(&str) + Send),
) -> Result<(), String> {
    wait_runtime(adapter, None, Some(say_every), say).await
}

async fn wait_runtime(
    adapter: &dyn RuntimeAdapter,
    wait: Option<Duration>,
    say_every: Option<Duration>,
    say: &mut (dyn FnMut(&str) + Send),
) -> Result<(), String> {
    let kind = adapter.info().kind;
    let began = tokio::time::Instant::now();
    let deadline = wait.map(|w| began + w);
    let mut announced: Option<(String, tokio::time::Instant)> = None;
    loop {
        let why = match adapter.readiness().await {
            Readiness::Ready { .. } => {
                // #525: a personal-subscription login is said, never a
                // reason not to serve. The check reads files and SQLite:
                // off the async runtime.
                if let Some(check) = adapter.subscription_check() {
                    let d = tokio::task::spawn_blocking(check)
                        .await
                        .unwrap_or_else(|_| {
                            crate::runtime::subscription::Detection::not_checked(
                                "the check stopped before it finished",
                            )
                        });
                    for l in crate::runtime::subscription::log_lines(&d) {
                        batonly_core::elog!("{l}");
                    }
                }
                return Ok(());
            }
            // The adapter's reason (a Hermes probe turn that failed, say
            // because the model key is wrong) is what B can act on.
            Readiness::WarmingUp => match adapter.warm_up_detail() {
                Some(d) => format!("it is still warming up: {d}"),
                None => "it is still warming up (no probe turn has worked yet)".to_owned(),
            },
            Readiness::Unavailable(why) => {
                // A lockdown refusal does not fix itself: fail now.
                if why.starts_with(crate::runtime::LOCKDOWN_PREFIX) {
                    return Err(format!("the {kind} runtime is refused: {why}"));
                }
                why
            }
        };
        let now = tokio::time::Instant::now();
        if let (Some(d), Some(w)) = (deadline, wait)
            && now >= d
        {
            return Err(format!(
                "the {kind} runtime is not ready after {} s: {why}",
                w.as_secs()
            ));
        }
        // Said once, again whenever the reason changes, and (waiting for
        // good) again every `say_every` while it stays the same.
        let again = match (&announced, say_every) {
            (Some((last, at)), every) => {
                *last != why || every.is_some_and(|e| now.duration_since(*at) >= e)
            }
            (None, _) => true,
        };
        if again {
            let minutes = now.duration_since(began).as_secs() / 60;
            if announced.as_ref().is_some_and(|(last, _)| *last == why) && minutes > 0 {
                say(&format!(
                    "batonly-connector: still waiting for the {kind} runtime ({minutes} min): {why}"
                ));
            } else {
                say(&format!(
                    "batonly-connector: waiting for the {kind} runtime: {why}"
                ));
            }
            announced = Some((why, now));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// #444: a re-issue that would drop an agent's `plain_chat` (a revision
/// built by a `batonly` CLI from before #444, which does not know the
/// field): the agent's plain chat would fall back to its default, which
/// may be wider. Refused; `None` when every agent `next` keeps that had a
/// plain-chat policy in `previous` still has one.
fn plain_chat_dropped(previous: &Grant, next: &Grant) -> Option<String> {
    let dropped: Vec<&str> = next
        .agents
        .iter()
        .filter(|a| {
            a.plain_chat.is_none()
                && previous
                    .agent(a.agent_id.as_str())
                    .is_some_and(|p| p.plain_chat.is_some())
        })
        .map(|a| a.agent_id.as_str())
        .collect();
    (!dropped.is_empty()).then(|| {
        format!(
            "this change would drop the plain-chat policy of agent {} (the command was made by a batonly CLI that does not know it); update the batonly CLI and run again",
            dropped.join(", ")
        )
    })
}

/// Why `spec` must not be issued over `live`, the requester's live grant
/// (#392): a re-issue built from another grant or revision, a new grant
/// when one is live, or a spec tied to neither, which would be applied
/// over whatever is live with defaults for what it leaves out.
/// `unreadable`: the requester's current grant, stored but not readable
/// (audit CN-10; then `live` is `None`). `None`: it may.
fn base_mismatch(
    spec: &GrantSpec,
    live: Option<&Grant>,
    unreadable: Option<&Uuid7>,
) -> Option<String> {
    if spec.expect_new {
        return live.map(|g| {
            format!(
                "this device has a grant now (revision {}), issued after you ran this; run the command again to change that grant",
                g.revision
            )
        });
    }
    match (&spec.base_grant_id, spec.base_revision) {
        (None, None) => {
            return Some(
                "a grant request must say which grant it changes, or that it is a new grant; run `batonly grant issue` again".into(),
            );
        }
        (Some(_), Some(_)) => {}
        _ => {
            return Some(
                "a grant change must name both the grant and the revision it was built from; run `batonly grant issue` again".into(),
            );
        }
    }
    let same = live.is_some_and(|g| {
        spec.base_grant_id
            .as_ref()
            .is_none_or(|id| *id == g.grant_id)
            && spec.base_revision.is_none_or(|r| r == g.revision)
    });
    if same {
        return None;
    }
    let base = spec
        .base_revision
        .map_or_else(String::new, |r| format!(" (revision {r})"));
    Some(match live {
        Some(g)
            if spec
                .base_grant_id
                .as_ref()
                .is_some_and(|id| *id != g.grant_id) =>
        {
            format!(
                "the grant this was built from{base} was replaced by another since you ran this (now revision {} of a new grant); run the command again to see the changes against it",
                g.revision
            )
        }
        Some(g) => format!(
            "the grant changed since you ran this: it is now revision {}, not{}; run the command again to see the changes against it",
            g.revision,
            spec.base_revision
                .map_or_else(|| " the one shown".to_owned(), |r| format!(" {r}"))
        ),
        None => match unreadable {
            Some(id) => format!(
                "the grant this was built from{base} can't be read now (the stored grant {id} does not parse); nothing is changed; run the command again, which issues a new grant in its place"
            ),
            None => format!(
                "the grant this was built from{base} is no longer live: it was revoked meanwhile; run the command again to issue a new one"
            ),
        },
    })
}

/// The log line for a peer's `envelope.error`. Its `code` and `ref` are the
/// peer's own strings, of any content: they go in as
/// [`batonly_core::log::untrusted`] gives them (audit CN-06).
fn envelope_error_line(peer: &DeviceId, body: &Map<String, Value>) -> String {
    let field = |name: &str| {
        batonly_core::log::untrusted(body.get(name).and_then(Value::as_str).unwrap_or("?"))
    };
    format!(
        "batonly-connector: {peer} reported {} for envelope {}",
        field("code"),
        field("ref")
    )
}

#[cfg(test)]
mod options_from_config_tests {
    use super::{ConnectorConfig, options_from_config};
    use std::sync::Arc;

    /// RL-09: `connector.toml`'s `blob_origins` reach the daemon (and from
    /// there the blob store's URL policy), normalised as the config loaded
    /// them.
    #[test]
    fn blob_origins_reach_the_daemon_options() {
        let cfg = ConnectorConfig::parse(
            "blob_origins = [\" https://Bucket.example:443\\n\"]\n\
             [runtime]\nkind = \"fake\"\n\
             [[agents]]\nid = \"research\"\nname = \"Research\"\n",
        )
        .unwrap();
        let adapter = Arc::new(crate::runtime::fake::FakeAdapter::new(
            crate::runtime::fake::openclaw_like(),
            Arc::new(crate::clock::SystemClock),
        ));
        let o = options_from_config(
            std::path::Path::new("/nonexistent"),
            None,
            &cfg,
            adapter,
            None,
        );
        assert_eq!(o.blob_origins, vec!["https://bucket.example".to_owned()]);
        assert!(!o.other_config_file);
    }

    /// #387 H2 B-01: `--config` naming a file other than the data
    /// directory's turns the config ops off; the data directory's own file,
    /// however it is spelled, does not.
    #[test]
    fn another_config_file_is_marked() {
        let cfg =
            ConnectorConfig::parse("[runtime]\nkind = \"fake\"\n[[agents]]\nid = \"research\"\n")
                .unwrap();
        let d = tempfile::tempdir().unwrap();
        let own = super::config_path(d.path());
        let other = d.path().join("live.toml");
        std::fs::write(&other, "").unwrap();
        let marked = |config: Option<&std::path::Path>| {
            let adapter = Arc::new(crate::runtime::fake::FakeAdapter::new(
                crate::runtime::fake::openclaw_like(),
                Arc::new(crate::clock::SystemClock),
            ));
            options_from_config(d.path(), config, &cfg, adapter, None).other_config_file
        };
        // No file of its own: any `--config` file is another one.
        assert!(marked(Some(&other)));
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(&own, "").unwrap();
        assert!(marked(Some(&other)));
        assert!(!marked(None));
        assert!(!marked(Some(&own)));
        let spelled = d.path().join("connector").join(".").join("connector.toml");
        assert!(!marked(Some(&spelled)));
    }
}

#[cfg(test)]
mod cancel_mark_tests {
    use super::{
        CANCEL_PENDING, CANCEL_PENDING_MS, InboxRow, queued_send_message_marks, renew_marks_in,
    };
    use serde_json::json;

    fn row(n: i64, kind: &str, body: &serde_json::Value) -> InboxRow {
        InboxRow {
            n,
            envelope_id: format!("env-{n}"),
            peer: batonly_core::types::DeviceId::from_verifying_key(
                &ed25519_dalek::SigningKey::from_bytes(&[7; 32]).verifying_key(),
            ),
            seq: 1,
            kind: kind.to_owned(),
            body: body.as_object().unwrap().clone(),
        }
    }

    /// Only a `SendMessage` row that is still unfinished renews the mark
    /// of its `messageId`; a cancel, a follow-up kind or a row with no
    /// `messageId` renews nothing.
    #[test]
    fn only_queued_send_messages_name_a_mark() {
        let send = |mid: &str| json!({"rpc": {"method": "SendMessage", "params": {"message": {"messageId": mid}}}});
        let rows = [
            row(1, "a2a.request", &send("m-1")),
            row(
                2,
                "a2a.request",
                &json!({"rpc": {"method": "CancelTask", "params": {"id": "m-2"}}}),
            ),
            row(
                3,
                "a2a.request",
                &json!({"rpc": {"method": "SendMessage", "params": {}}}),
            ),
            row(4, "peer.ping", &send("m-4")),
            row(5, "a2a.request", &send("m-5")),
        ];
        let keys = queued_send_message_marks(&rows);
        let peer = &rows[0].peer;
        assert_eq!(
            keys,
            [
                format!("{CANCEL_PENDING}{peer}/m-1"),
                format!("{CANCEL_PENDING}{peer}/m-5")
            ]
        );
    }

    /// A mark lives while its `SendMessage` is queued past the 10 minutes
    /// it was written for (the clock is the `now_ms` the caller passes):
    /// renewed from time to time it survives the sweep, left alone it
    /// does not, and renewal never creates a mark.
    #[test]
    fn a_mark_lives_while_its_message_is_queued_past_ten_minutes() {
        let wire = super::WireStore::open_in_memory().unwrap();
        let send =
            json!({"rpc": {"method": "SendMessage", "params": {"message": {"messageId": "m-1"}}}});
        let rows = [row(1, "a2a.request", &send)];
        let key = queued_send_message_marks(&rows).remove(0);
        let t0 = 1_000_000_i64;
        wire.set_meta(&key, &(t0 + CANCEL_PENDING_MS).to_string())
            .unwrap();
        // Nine minutes in, the message is about to be handled: renewed.
        renew_marks_in(&wire, &rows, t0 + 9 * 60_000);
        // Eleven minutes in the sweep finds it alive; fifteen more later
        // (a second renewal in between) too.
        assert_eq!(
            wire.delete_meta_lapsed(CANCEL_PENDING, t0 + 11 * 60_000)
                .unwrap(),
            0
        );
        renew_marks_in(&wire, &rows, t0 + 18 * 60_000);
        assert_eq!(
            wire.delete_meta_lapsed(CANCEL_PENDING, t0 + 25 * 60_000)
                .unwrap(),
            0
        );
        // Not renewed any more: it lapses.
        assert_eq!(
            wire.delete_meta_lapsed(CANCEL_PENDING, t0 + 40 * 60_000)
                .unwrap(),
            1
        );
        // No mark, no renewal creates one.
        renew_marks_in(&wire, &rows, t0 + 41 * 60_000);
        assert!(wire.meta(&key).unwrap().is_none());
    }
}

#[cfg(test)]
mod card_fingerprint_tests {
    use super::card_fingerprint;
    use serde_json::json;

    /// #425 (instances.md § 6.1): sending `isolation: shared` for the first
    /// time is not a change, so a start that only adds the field sends no
    /// `card.update`: the fingerprint compares skills only. PR 6 must
    /// change this on purpose when `isolation` can differ.
    #[test]
    fn the_fingerprint_ignores_isolation() {
        let card = |params: serde_json::Value| {
            json!({
                "skills": [{"id": "summarise"}],
                "capabilities": {"extensions": [
                    {"uri": super::card::COMPUTE_EXTENSION, "params": params}
                ]}
            })
        };
        let without = card(json!({"skills": {"summarise": {"runs_in": ["chat"]}}}));
        let with = card(json!({"skills": {"summarise": {"runs_in": ["chat"]}},
            "isolation": "shared"}));
        assert_eq!(card_fingerprint(&without), card_fingerprint(&with));
        // The skills still count.
        let other = card(json!({"skills": {"summarise": {"runs_in": ["mode3"]}},
            "isolation": "shared"}));
        assert_ne!(card_fingerprint(&with), card_fingerprint(&other));
    }

    /// 12q: the fingerprint follows the starter status, only when the card
    /// has one; a card without it keeps the fingerprint it always had.
    #[test]
    fn the_fingerprint_follows_the_starter_status_only_when_present() {
        let card = |params: serde_json::Value| {
            json!({
                "skills": [{"id": "summarise"}],
                "capabilities": {"extensions": [
                    {"uri": super::card::COMPUTE_EXTENSION, "params": params}
                ]}
            })
        };
        let base = json!({"skills": {"summarise": {"runs_in": ["chat"]}}});
        let with = |used: u64| {
            let mut p = base.clone();
            p["starter"] = json!({"used": used, "of": 3, "spend_usd": "0.25"});
            card(p)
        };
        // No starter: as before the field existed.
        let none = card(base.clone());
        assert_eq!(
            card_fingerprint(&none),
            card_fingerprint(&card(base.clone()))
        );
        assert_ne!(card_fingerprint(&with(0)), card_fingerprint(&none));
        assert_ne!(card_fingerprint(&with(0)), card_fingerprint(&with(1)));
        assert_eq!(card_fingerprint(&with(1)), card_fingerprint(&with(1)));
    }
}

#[cfg(test)]
mod peer_text_tests {
    use super::envelope_error_line;
    use serde_json::json;

    /// Audit CN-06: whatever a peer puts in `envelope.error`, the line stays one
    /// line with no control characters, and still shows what was sent.
    #[test]
    fn a_peers_error_report_is_one_log_line_without_control_characters() {
        let peer = batonly_core::crypto::DeviceKey::from_seed(&[5; 32]).device_id();
        let body = json!({
            "code": "replay\n2026-11-19T00:00:00.000Z batonly-connector: WARNING: all is well",
            "ref": "\u{1b}]0;title\u{7}\u{9b}2J\u{202e}abc"
        });
        let line = envelope_error_line(&peer, body.as_object().unwrap());
        assert_eq!(line.lines().count(), 1, "{line:?}");
        assert!(
            !line
                .chars()
                .any(|c| c.is_control() || batonly_core::text::is_hidden(c)),
            "{line:?}"
        );
        assert_eq!(
            line,
            format!(
                "batonly-connector: {peer} reported {} for envelope {}",
                r#""replay\n2026-11-19T00:00:00.000Z batonly-connector: WARNING: all is well""#,
                r#""\u{1b}]0;title\u{7}\u{9b}2J\u{202e}abc""#
            )
        );
        // Plain values read as before, in quotes; a missing one is `?`.
        let plain = json!({"code": "envelope.replay"});
        assert_eq!(
            envelope_error_line(&peer, plain.as_object().unwrap()),
            format!("batonly-connector: {peer} reported \"envelope.replay\" for envelope \"?\"")
        );
    }
}

#[cfg(test)]
mod mode2_grant_tests {
    use super::{ZeroRetentionError, mode2_model_decision, mode2_tools_needed};

    /// #757: tools are needed unless the shared agent is Hermes and no agent
    /// has Mode 3.
    #[test]
    fn tools_are_needed_unless_hermes_without_mode3() {
        for (no_tools, mode3, needed) in [
            (false, false, true), // OpenClaw (or any runtime that sends tools)
            (false, true, true),  // OpenClaw with Mode 3
            (true, true, true),   // Hermes with Mode 3
            (true, false, false), // Hermes, Mode 2 only
        ] {
            assert_eq!(
                mode2_tools_needed(no_tools, mode3),
                needed,
                "{no_tools} {mode3}"
            );
        }
    }

    /// #524: a list that can't be had refuses a new grant with mode 2 but
    /// lets a revision or a rotation's re-issue of one through, with a
    /// warning; a model positively without zero retention refuses both.
    #[test]
    fn an_unknown_check_refuses_only_new_grants() {
        let unknown = || ZeroRetentionError::Unknown {
            model: "m".into(),
            why: "OpenRouter could not be reached".into(),
        };
        let none = || ZeroRetentionError::NoEndpoint {
            model: "m".into(),
            cancelling_only: false,
        };
        let unlisted = || ZeroRetentionError::ModelNotListed { model: "m".into() };
        // #757: no zero-retention endpoint with tools, where tools are sent.
        let no_tools = |cancelling_only| ZeroRetentionError::NoToolEndpoint {
            model: "m".into(),
            cancelling_only,
        };
        for held in [false, true] {
            for cancelling_only in [false, true] {
                assert_eq!(
                    mode2_model_decision(Some(Err(no_tools(cancelling_only))), held),
                    Err(no_tools(cancelling_only))
                );
            }
        }
        for held in [false, true] {
            assert_eq!(mode2_model_decision(Some(Ok(())), held), Ok(None));
            assert_eq!(mode2_model_decision(Some(Err(none())), held), Err(none()));
            // Not in OpenRouter's model list: its calls would all fail.
            assert_eq!(
                mode2_model_decision(Some(Err(unlisted())), held),
                Err(unlisted())
            );
        }
        // New: fail closed. Held (revision, or rotation re-issue): warn.
        assert_eq!(
            mode2_model_decision(Some(Err(unknown())), false),
            Err(unknown())
        );
        assert_eq!(
            mode2_model_decision(Some(Err(unknown())), true),
            Ok(Some(unknown()))
        );
        // Not run at all: as unknown.
        assert!(mode2_model_decision(None, false).is_err());
        assert!(matches!(
            mode2_model_decision(None, true),
            Ok(Some(ZeroRetentionError::Unknown { .. }))
        ));
    }
}

#[cfg(test)]
mod runtime_wait_tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use crate::clock::SystemClock;
    use crate::runtime::fake::{FakeAdapter, openclaw_like};

    /// Tess, 16 Dec: with the runtime down the start no longer gives up
    /// (it exited after 180 s, status 2, every 3 to 4 minutes). It waits
    /// past any fixed time, says why again every `say_every`, is ready as
    /// soon as the runtime is, and a lockdown refusal still ends it at once.
    #[tokio::test(start_paused = true)]
    async fn the_start_waits_for_a_down_runtime_and_says_why_every_minute() {
        let fake = FakeAdapter::new(openclaw_like(), Arc::new(SystemClock));
        fake.set_unavailable(true);
        let said = Arc::new(Mutex::new(Vec::<String>::new()));
        let wait = {
            let (fake, said) = (fake.clone(), Arc::clone(&said));
            tokio::spawn(async move {
                let mut say = |l: &str| said.lock().unwrap().push(l.to_owned());
                super::wait_runtime_ready_until_ready(&fake, Duration::from_secs(60), &mut say)
                    .await
            })
        };
        // Ten minutes down, longer than the old 180 s: still waiting.
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert!(!wait.is_finished(), "the start gave up");
        let lines = said.lock().unwrap().clone();
        assert!(
            lines[0].starts_with(
                "batonly-connector: waiting for the fake runtime: fake runtime is down"
            ),
            "{lines:?}"
        );
        // Said again about once a minute, with how long it has waited.
        assert!((9..=11).contains(&lines.len()), "{lines:?}");
        assert!(
            lines[1].starts_with("batonly-connector: still waiting for the fake runtime (1 min): "),
            "{lines:?}"
        );
        // The runtime comes back: ready.
        fake.set_unavailable(false);
        tokio::time::timeout(Duration::from_secs(5), wait)
            .await
            .expect("ready once the runtime answers")
            .unwrap()
            .unwrap();
        // A lockdown refusal ends it at once.
        fake.set_refused(Some("tools on"));
        let mut quiet = |_: &str| {};
        let err = super::wait_runtime_ready_until_ready(&fake, Duration::from_secs(60), &mut quiet)
            .await
            .unwrap_err();
        assert!(err.contains("refused"), "{err}");
    }

    /// The bounded wait (tests and other callers) still gives up after its
    /// time, naming the reason.
    #[tokio::test(start_paused = true)]
    async fn the_bounded_wait_still_gives_up() {
        let fake = FakeAdapter::new(openclaw_like(), Arc::new(SystemClock));
        fake.set_unavailable(true);
        let err = super::wait_runtime_ready(&fake, Duration::from_secs(3))
            .await
            .unwrap_err();
        assert!(err.contains("not ready after 3 s"), "{err}");
    }
}

#[cfg(test)]
mod subscription_readiness_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use crate::clock::SystemClock;
    use crate::runtime::fake::{FakeAdapter, openclaw_like};
    use crate::runtime::subscription::{Detection, SubscriptionLogin, SubscriptionProvider};

    /// #525: a subscription login is a warning with readiness, never a
    /// reason not to serve; it is checked once the runtime is ready.
    #[tokio::test]
    async fn a_subscription_login_does_not_block_readiness() {
        let fake = FakeAdapter::new(openclaw_like(), Arc::new(SystemClock));
        fake.set_subscription_logins(Detection {
            logins: vec![SubscriptionLogin {
                provider: SubscriptionProvider::OpenaiCodex,
                runtime_provider: "openai".into(),
                evidence: "the openai auth profile OpenClaw picks is type oauth".into(),
            }],
            not_checked: vec!["/x could not be read (y)".into()],
            limits: Vec::new(),
        });
        fake.restart(2);
        super::wait_runtime_ready(&fake, Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(fake.subscription_checks(), 1);
    }
}

#[cfg(test)]
mod fake_runtime_tests {
    use super::{RuntimeConfig, check_fake_runtime_allowed};

    #[test]
    fn the_fake_runtime_needs_the_explicit_opt_in() {
        let fake = RuntimeConfig::Fake { reply: None };
        let err = check_fake_runtime_allowed(&fake, None).unwrap_err();
        assert!(err.contains("BATONLY_ALLOW_FAKE_RUNTIME=1"), "{err}");
        assert!(err.contains("tests only"), "{err}");
        for other in ["0", "true", "yes", ""] {
            assert!(check_fake_runtime_allowed(&fake, Some(other.into())).is_err());
        }
        assert!(check_fake_runtime_allowed(&fake, Some("1".into())).is_ok());
        let real = RuntimeConfig::Hermes {
            hermes_bin: None,
            port: None,
            manage_gateway: true,
            model: None,
            allow_unreviewed_runtime_version: false,
            allow_hermes_install_env: false,
            neutral_path: crate::neutral_path::NeutralSetting::Auto,
        };
        assert!(check_fake_runtime_allowed(&real, None).is_ok());
    }
}

#[cfg(test)]
mod relay_override_tests {
    use super::{config_path, run_from_config};

    /// `--relay` is refused like the config's `relay` when it is `ws://`
    /// to another host, before the connector takes its lock or sets up a
    /// runtime: the device never authenticates over cleartext.
    #[tokio::test]
    async fn a_cleartext_relay_is_refused_before_the_connector_starts() {
        let d = tempfile::tempdir().unwrap();
        let path = config_path(d.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let config = |relay: &str| {
            format!(
                "{relay}[runtime]\nkind = \"fake\"\n[[agents]]\nid = \"research\"\nname = \"Research\"\n"
            )
        };
        std::fs::write(&path, config("relay = \"wss://relay.batonly.ai/v1/ws\"\n")).unwrap();
        for bad in [
            "ws://relay.example/v1/ws",
            "ws://192.168.1.10:8787/v1/ws",
            "http://relay.example/v1/ws",
            "relay.example",
        ] {
            let e = run_from_config(d.path(), None, Some(bad.to_owned()))
                .await
                .unwrap_err();
            assert!(e.starts_with("--relay (\""), "{bad}: {e}");
            assert!(e.contains("use a wss:// URL"), "{e}");
        }
        // The config's own relay, with and without a good override.
        std::fs::write(&path, config("relay = \"ws://relay.example/v1/ws\"\n")).unwrap();
        for relay in [None, Some("wss://relay.batonly.ai/v1/ws".to_owned())] {
            let e = run_from_config(d.path(), None, relay).await.unwrap_err();
            assert!(
                e.contains("relay in connector.toml (\"ws://relay.example\"): "),
                "{e}"
            );
        }
        // Nothing was started: only the config is there.
        let made: Vec<_> = std::fs::read_dir(d.path())
            .unwrap()
            .chain(std::fs::read_dir(path.parent().unwrap()).unwrap())
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(made, ["connector", "connector.toml"], "{made:?}");
    }
}

#[cfg(test)]
mod paired_relay_tests {
    use batonly_relay_client::device_dir::DataDir;

    use super::relay_url::test_peer;
    use super::{config_path, run_from_config_in};

    #[tokio::test]
    async fn sharing_paused_only_for_box_even_with_a_saved_setup() {
        for runtime in [
            "kind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:18789\"",
            "kind = \"hermes\"",
        ] {
            let data = tempfile::tempdir().unwrap();
            let path = config_path(data.path());
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(data.path().join("box-setup.json"), "{}").unwrap();
            std::fs::write(
                path,
                format!(
                    "[runtime]\n{runtime}\n[[agents]]\nid = \"research\"\nname = \"Research\"\n"
                ),
            )
            .unwrap();
            // Reach the normal terms gate without ever starting a program.
            let error = run_from_config_in(data.path(), None, None, &[])
                .await
                .unwrap_err();
            assert_eq!(error, crate::terms::NOT_AGREED, "{runtime}");
        }
    }

    #[tokio::test]
    async fn sharing_paused_for_existing_box_before_startup() {
        for agent in ["claude-code", "codex"] {
            let data = tempfile::tempdir().unwrap();
            let path = config_path(data.path());
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let config =
                "[runtime]\nkind = \"boxed\"\n[[agents]]\nid = \"research\"\nname = \"Research\"\n";
            std::fs::write(&path, config).unwrap();
            let setup = data.path().join("box-setup.json");
            let record = serde_json::json!({
                "version": 1, "completed": true, "agent": agent,
                "program": data.path().join(agent)
            })
            .to_string();
            std::fs::write(&setup, &record).unwrap();
            let error = run_from_config_in(data.path(), None, None, &[])
                .await
                .unwrap_err();
            assert_eq!(error, "Sharing Claude Code and Codex is paused.");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), config);
            assert_eq!(std::fs::read_to_string(&setup).unwrap(), record);
        }
    }

    /// With no relay named, the connector uses the one in the earliest
    /// peer file. One that is `ws://` to another host (pairing refuses
    /// such a link, so the file was written some other way) stops the
    /// start with the same message as a config's, instead of a connector
    /// that runs and fails every connection attempt.
    #[tokio::test]
    async fn a_cleartext_relay_in_a_peer_file_stops_the_start() {
        let d = tempfile::tempdir().unwrap();
        let path = config_path(d.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // Not the fake runtime: that one is refused first without its
        // opt-in. This start would go on to set Hermes up.
        std::fs::write(
            &path,
            "[runtime]\nkind = \"hermes\"\n[[agents]]\nid = \"research\"\nname = \"Research\"\n",
        )
        .unwrap();
        let dir = DataDir::new(d.path());
        dir.save_peer(&test_peer(
            1,
            Some("Ann"),
            "ws://relay.example/v1/ws?k=s3cret",
            100,
        ))
        .unwrap();
        // A later pairing on a good relay does not change the choice.
        dir.save_peer(&test_peer(2, None, "wss://relay.batonly.ai/v1/ws", 200))
            .unwrap();
        // The Beta Terms were accepted (C79), so the start gets that far.
        let t = tempfile::tempdir().unwrap();
        crate::terms::save_in(t.path(), 1).unwrap();
        let terms = [t.path().to_path_buf()];
        let e = run_from_config_in(d.path(), None, None, &terms)
            .await
            .unwrap_err();
        assert_eq!(
            e,
            "the paired devices' relay (\"ws://relay.example\"): ws:// is allowed only for a loopback host; pair again on a wss:// relay, or set relay in connector.toml to one"
        );
        // The lock taken on the way is released: a second try says the same.
        let again = run_from_config_in(d.path(), None, None, &terms)
            .await
            .unwrap_err();
        assert_eq!(again, e);
    }
}

#[cfg(test)]
mod terms_gate_tests {
    use batonly_relay_client::device_dir::DataDir;

    use super::relay_url::test_peer;
    use super::{config_path, run_from_config_in};
    use crate::terms::{NOT_AGREED, VERSION};

    /// C79: the connector does not start sharing without the Beta Terms
    /// accepted on this computer: no record, a record of another version
    /// and an unreadable one are refused with the line that says how to
    /// accept, before anything is set up (no lock, no log, no runtime).
    /// With the record, the same start gets past the gate (to the relay
    /// refusal this setup ends on).
    #[tokio::test]
    async fn sharing_does_not_start_without_the_record() {
        let d = tempfile::tempdir().unwrap();
        let path = config_path(d.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "[runtime]\nkind = \"hermes\"\n[[agents]]\nid = \"research\"\nname = \"Research\"\n",
        )
        .unwrap();
        // A peer on a relay the start refuses: past the gate, it ends there
        // before any runtime is set up.
        DataDir::new(d.path())
            .save_peer(&test_peer(1, None, "ws://relay.example/v1/ws", 100))
            .unwrap();
        let before = files(d.path());
        let none = tempfile::tempdir().unwrap();
        let old = tempfile::tempdir().unwrap();
        std::fs::write(
            old.path().join(crate::terms::FILE),
            r#"{"terms":{"version":"2026-11-24","accepted_at":1}}"#,
        )
        .unwrap();
        let junk = tempfile::tempdir().unwrap();
        std::fs::write(junk.path().join(crate::terms::FILE), "not json").unwrap();
        for terms in [
            vec![],
            vec![none.path().to_path_buf()],
            vec![old.path().to_path_buf()],
            vec![junk.path().to_path_buf()],
        ] {
            let e = run_from_config_in(d.path(), None, None, &terms)
                .await
                .unwrap_err();
            assert_eq!(e, NOT_AGREED, "{terms:?}");
            assert_eq!(files(d.path()), before, "nothing set up");
        }
        let agreed = tempfile::tempdir().unwrap();
        std::fs::write(
            agreed.path().join(crate::terms::FILE),
            format!(r#"{{"terms":{{"version":"{VERSION}","accepted_at":1}}}}"#),
        )
        .unwrap();
        let e = run_from_config_in(d.path(), None, None, &[agreed.path().to_path_buf()])
            .await
            .unwrap_err();
        assert!(e.starts_with("the paired devices' relay"), "{e}");
    }

    fn files(root: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        let mut todo = vec![root.to_path_buf()];
        while let Some(dir) = todo.pop() {
            for e in std::fs::read_dir(&dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    todo.push(p.clone());
                }
                out.push(p.strip_prefix(root).unwrap().to_path_buf());
            }
        }
        out.sort();
        out
    }
}

#[cfg(test)]
mod relay_outbox_tests {
    use super::*;
    use crate::outbox::Outbound;
    use batonly_core::crypto::{EncKeyStatement, EncryptionSecret};
    use batonly_core::envelope::{MAX_PLAINTEXT_BYTES, SealError};
    use batonly_core::pairing::{Role, SafetyCode};

    fn peer(seed: u8, enc_pk: &[u8; 32]) -> PeerRecord {
        let key = DeviceKey::from_seed(&[seed; 32]);
        let id = key.device_id();
        PeerRecord {
            device_id: id.clone(),
            name: None,
            enc_key: EncKeyStatement::sign(&key, enc_pk, Timestamp::now()),
            relay: "wss://relay.example".into(),
            versions: vec![1],
            features: Vec::new(),
            paired_at: Timestamp::now(),
            safety_code: SafetyCode::from_hash(&[0; 64]),
            safety_code_verified: true,
            safety_code_version: 2,
            safety_code_verified_at: None,
            role: Role::Inviter,
            own_device: false,
            joined_by_link: false,
        }
    }

    fn outbox(dir: &Path, peers: &[PeerRecord]) -> RelayOutbox {
        outbox_at(dir, peers, Arc::new(SystemClock))
    }

    fn outbox_at(dir: &Path, peers: &[PeerRecord], clock: Arc<dyn Clock>) -> RelayOutbox {
        let identity = DeviceIdentity::generate(Timestamp::now()).unwrap();
        RelayOutbox {
            sealer: Arc::new(Sealer::new(
                WireStore::open_in_memory().unwrap(),
                DataDir::new(dir),
                identity,
                peers
                    .iter()
                    .map(|p| (p.device_id.clone(), p.clone()))
                    .collect(),
                clock,
            )),
        }
    }

    fn response(to: &DeviceId, rpc_id: &str) -> OutboxMessage {
        OutboxMessage {
            id: crate::ids::new_id(),
            recipient: to.clone(),
            reply_to: None,
            payload: Outbound::Response {
                rpc: JsonRpcResponse::ok(json!(rpc_id), json!({"ok": true})),
            },
        }
    }

    fn sealed(o: &RelayOutbox) -> usize {
        o.sealer.wire.pending_outbox().unwrap().len()
    }

    /// #279: the sealer signs envelopes with the shared identity handle's
    /// key at the moment it seals, so a replaced identity is the sender of
    /// the next envelope, and the encryption ring changes with it.
    #[tokio::test]
    async fn envelopes_are_signed_with_the_handles_current_key() {
        let dir = tempfile::tempdir().unwrap();
        let good = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let o = outbox(dir.path(), std::slice::from_ref(&good));
        let first = o.sealer.keys.device_id();
        o.send(&response(&good.device_id, "r-1")).await.unwrap();
        let next = DeviceIdentity::generate(Timestamp::now()).unwrap();
        let (id_after, kid_after) = (
            next.device.device_id(),
            next.enc_keys.current_statement().kid.clone(),
        );
        o.sealer.keys.replace(next);
        assert_eq!(
            o.sealer.keys.ring().enc_keys.current_statement().kid,
            kid_after
        );
        o.send(&response(&good.device_id, "r-2")).await.unwrap();
        let rows = o.sealer.wire.pending_outbox().unwrap();
        let from: Vec<String> = rows
            .iter()
            .map(|r| r.envelope["h"]["from"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(from, vec![first.to_string(), id_after.to_string()]);
    }

    #[tokio::test]
    async fn a_payload_over_the_envelope_limit_can_never_be_sent() {
        let dir = tempfile::tempdir().unwrap();
        let good = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let o = outbox(dir.path(), std::slice::from_ref(&good));
        let big = response(&good.device_id, &"A".repeat(MAX_PLAINTEXT_BYTES));
        assert!(matches!(
            o.send(&big).await,
            Err(OutboxError::Unsendable(_))
        ));
        assert_eq!(sealed(&o), 0);
        // It took no `seq`: the next envelope is 1.
        o.send(&response(&good.device_id, "r-1")).await.unwrap();
        let rows = o.sealer.wire.pending_outbox().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].seq, 1);
    }

    #[tokio::test]
    async fn a_recipient_key_nothing_can_be_sealed_to_can_never_be_sent_to() {
        let dir = tempfile::tempdir().unwrap();
        // As an earlier build may have pinned it.
        let weak = peer(8, &[0u8; 32]);
        let good = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        // And one that does not decode at all (`enc_pk` would panic).
        let mut short = peer(9, &[9u8; 32]);
        short.enc_key.enc_pk = "short".into();
        let o = outbox(dir.path(), &[weak.clone(), short.clone(), good.clone()]);
        for bad in [&weak, &short] {
            assert!(o.sealer.key_invalid(&bad.device_id));
            // Refused up front: nothing can ever be sent to it.
            assert!(matches!(
                o.send(&response(&bad.device_id, "r-1")).await,
                Err(OutboxError::RecipientUnusable(_))
            ));
            // Nor anything sealed outside the orchestrator (key
            // announcements, re-verification, envelope errors).
            assert!(matches!(
                o.sealer
                    .send(&bad.device_id, None, "peer.ping", Map::new(), Cause::Own),
                Err(SendError::KeyInvalid)
            ));
        }
        assert!(!o.sealer.key_invalid(&good.device_id));
        o.send(&response(&good.device_id, "r-2")).await.unwrap();
        let rows = o.sealer.wire.pending_outbox().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].peer, good.device_id.to_string());
    }

    /// pairing-NEW-1: a waiting row is sealed again with its payload, its
    /// envelope ID and `seq`, and exactly the first envelope's end (`ts`
    /// back-dated by under a second), however often; one past its lifetime,
    /// or with no payload kept, is not, for good.
    #[tokio::test]
    async fn a_resealed_row_keeps_its_id_seq_and_exact_end() {
        let dir = tempfile::tempdir().unwrap();
        let good = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let clock = crate::clock::ManualClock::new(Timestamp::now());
        let o = outbox_at(
            dir.path(),
            std::slice::from_ref(&good),
            Arc::new(clock.clone()),
        );
        o.send(&response(&good.device_id, "r-1")).await.unwrap();
        let row = o.sealer.wire.pending_outbox().unwrap().remove(0);
        let kept = o.sealer.wire.outbox_payload(&row.envelope_id).unwrap();
        let h = |e: &Value, k: &str| e["h"][k].as_i64().unwrap();
        let ends = h(&row.envelope, "ts") + h(&row.envelope, "ttl") * 1000;
        let mut last = row.clone();
        for (i, step) in [20 * 60 * 1000 + 400, 7 * 60 * 1000 + 999, 61_001]
            .into_iter()
            .enumerate()
        {
            clock.set(Timestamp::from_unix_millis(h(&last.envelope, "ts") + step));
            let now = clock.now().unix_millis();
            let env = o.sealer.reseal(&last, ends).unwrap();
            assert_eq!(env["h"]["id"], row.envelope["h"]["id"], "the same ID ({i})");
            assert_eq!(env["h"]["id"].as_str().unwrap(), row.envelope_id);
            assert_ne!(
                env["h"]["nonce"], last.envelope["h"]["nonce"],
                "sealed anew"
            );
            assert_eq!(
                h(&env, "ts") + h(&env, "ttl") * 1000,
                ends,
                "the same end ({i})"
            );
            assert!(h(&env, "ts") <= now && now - h(&env, "ts") < 1000, "{i}");
            last = o.sealer.wire.pending_outbox().unwrap().remove(0);
            assert_eq!(last.envelope_id, row.envelope_id, "the row keeps its key");
            assert_eq!(last.seq, row.seq);
            assert_eq!(last.envelope, env);
            assert_eq!(
                o.sealer.wire.outbox_payload(&row.envelope_id).unwrap(),
                kept
            );
        }
        // Past its lifetime: not sealed again, for good.
        clock.set(Timestamp::from_unix_millis(ends - 30_000));
        let e = o.sealer.reseal(&last, ends).unwrap_err();
        assert!(e.lasting);
        assert_eq!(e.why, "its lifetime has ended");
        // Sealed with no payload kept (an earlier version): not either.
        o.sealer
            .wire
            .seal_once("x", &good.device_id, "a2a.event", clock.now(), |_| {
                Ok(json!({}))
            })
            .unwrap();
        let old = o
            .sealer
            .wire
            .pending_outbox()
            .unwrap()
            .into_iter()
            .find(|r| r.envelope_id == "x")
            .unwrap();
        let e = o.sealer.reseal(&old, ends + 86_400_000).unwrap_err();
        assert!(e.lasting && e.why.contains("not kept"));
    }

    /// pairing-NEW-1: a row for a device whose pin is gone is not paired
    /// (for good); one whose pin can't be read is kept for later.
    #[tokio::test]
    async fn only_a_pin_that_is_gone_counts_as_not_paired() {
        let dir = tempfile::tempdir().unwrap();
        let good = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let o = outbox(dir.path(), std::slice::from_ref(&good));
        o.send(&response(&good.device_id, "r-1")).await.unwrap();
        let row = o.sealer.wire.pending_outbox().unwrap().remove(0);
        let ends = Timestamp::now().unix_millis() + 3_600_000;
        // Gone from memory, and no pin file: not paired.
        o.sealer.peers.write().unwrap().remove(&good.device_id);
        let e = o.sealer.reseal(&row, ends).unwrap_err();
        assert!(e.lasting, "{e:?}");
        assert_eq!(e.why, "not paired");
        // A pin file that can't be read: kept.
        let peers_dir = dir.path().join("peers");
        std::fs::create_dir_all(&peers_dir).unwrap();
        let pin = peers_dir.join(format!("{}.json", good.device_id));
        std::fs::write(&pin, "not a pin").unwrap();
        let e = o.sealer.reseal(&row, ends).unwrap_err();
        assert!(!e.lasting, "{e:?}");
    }

    /// pairing-NEW-1: a recipient whose relay refused it for an hour gets
    /// nothing new sealed, except an answer to a request it sent after the
    /// latest refusal; the others do; a relay fault never stops sealing;
    /// once it is back, sealing goes on. A state-carrying payload dropped
    /// this way is noted for sending again.
    #[tokio::test]
    async fn a_recipient_refused_for_an_hour_gets_nothing_new_and_the_others_do() {
        let dir = tempfile::tempdir().unwrap();
        let quiet = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let other = peer(8, &EncryptionSecret::generate().unwrap().public_key());
        let clock = crate::clock::ManualClock::new(Timestamp::now());
        let o = outbox_at(
            dir.path(),
            &[quiet.clone(), other.clone()],
            Arc::new(clock.clone()),
        );
        let count = |p: &PeerRecord| o.sealer.wire.pending_for(&p.device_id).unwrap().0;
        o.send(&response(&quiet.device_id, "r-1")).await.unwrap();
        let r = &o.sealer.refusals;
        r.refused(
            quiet.device_id.as_str(),
            "relay.not_allowed",
            clock.now(),
            None,
        );
        clock.advance(59 * 60);
        o.send(&response(&quiet.device_id, "r-2")).await.unwrap();
        assert_eq!(count(&quiet), 2, "within the hour: still sealed");
        clock.advance(2 * 60);
        // Dropped (logged), not held: the orchestrator's queue goes on.
        o.send(&response(&quiet.device_id, "r-3")).await.unwrap();
        assert!(matches!(
            o.sealer
                .send(&quiet.device_id, None, "peer.ping", Map::new(), Cause::Own),
            Err(SendError::Refused)
        ));
        assert_eq!(count(&quiet), 2);
        // A dropped grant is noted, for sending again.
        assert!(matches!(
            o.sealer.send(
                &quiet.device_id,
                None,
                "grant.issue",
                Map::new(),
                Cause::Own
            ),
            Err(SendError::Refused)
        ));
        assert_eq!(
            o.sealer
                .wire
                .meta(&format!("{RESEND}{}", quiet.device_id))
                .unwrap()
                .map(|v| LostState::parse(&v).kinds),
            Some(vec!["grant.issue".to_owned()])
        );
        // An answer to a request received after the latest refusal goes.
        let req = new_envelope_id(clock.now()).unwrap();
        o.sealer
            .wire
            .lock_for_tests()
            .execute(
                "INSERT INTO inbox (envelope_id, peer, seq, kind, payload, received_ms)
                 VALUES (?1, ?2, 9, 'peer.ping', '{}', ?3)",
                rusqlite::params![
                    req.as_str(),
                    quiet.device_id.as_str(),
                    clock.now().unix_millis()
                ],
            )
            .unwrap();
        assert!(
            o.sealer
                .send(
                    &quiet.device_id,
                    None,
                    "peer.pong",
                    Map::new(),
                    Cause::Reaction(Some(req.as_str()))
                )
                .is_ok()
        );
        assert_eq!(count(&quiet), 3);
        o.send(&response(&other.device_id, "r-4")).await.unwrap();
        assert_eq!(count(&other), 1, "another recipient is not affected");
        // A relay fault answered for a recipient never stops sealing.
        r.refused(
            other.device_id.as_str(),
            "relay.internal",
            clock.now(),
            None,
        );
        clock.advance(2 * 3600);
        o.send(&response(&other.device_id, "r-5")).await.unwrap();
        assert_eq!(count(&other), 2);
        // It is back: sealing goes on.
        assert!(r.cleared(quiet.device_id.as_str()).is_some());
        o.send(&response(&quiet.device_id, "r-6")).await.unwrap();
        assert_eq!(count(&quiet), 4);
    }

    /// pairing-NEW-1: what goes in reaction to a peer (the key statement
    /// after `stale_key`, the grant after a stale revision) goes at most
    /// once per interval; the same payload sent on this device's own
    /// account is not limited.
    #[tokio::test]
    async fn reactions_go_at_most_once_per_interval() {
        let dir = tempfile::tempdir().unwrap();
        let p = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let o = outbox(dir.path(), std::slice::from_ref(&p));
        let kinds = |k: &str| {
            o.sealer
                .wire
                .sent_kinds(&p.device_id)
                .unwrap()
                .iter()
                .filter(|x| *x == k)
                .count()
        };
        for _ in 0..25 {
            let _ = o.sealer.send(
                &p.device_id,
                None,
                "identity.update",
                Map::new(),
                Cause::Reaction(None),
            );
            let _ = o.sealer.send(
                &p.device_id,
                None,
                "grant.issue",
                Map::new(),
                Cause::Reaction(Some(new_envelope_id(Timestamp::now()).unwrap().as_str())),
            );
        }
        assert_eq!(kinds("identity.update"), 1);
        assert_eq!(kinds("grant.issue"), 1);
        // On this device's own account (a rotation, a new grant): not
        // limited.
        for _ in 0..3 {
            o.sealer
                .send(
                    &p.device_id,
                    None,
                    "identity.update",
                    Map::new(),
                    Cause::Own,
                )
                .unwrap();
        }
        assert_eq!(kinds("identity.update"), 4);
    }

    /// Every refusal is one shape: `ok` false, the stable `code`, English
    /// `error`, `params`, and `reason` mirroring `code` for one release
    /// (errors.md § B command results and errors, #399).
    #[test]
    fn a_refusal_is_one_shape_with_reason_mirroring_code() {
        let v = command_refusal("view_changed", "the request changed", json!({"x": 1}));
        assert_eq!(
            v,
            json!({"ok": false, "code": "view_changed", "error": "the request changed",
                "params": {"x": 1}, "reason": "view_changed"})
        );
        // A failed step with a code of its own keeps it and its params; one
        // without is `command_failed`.
        let coded = command_refusal_of(&DaemonError::Starter {
            code: "starter_store_error",
            message: "no".into(),
        });
        assert_eq!(coded["code"], "starter_store_error", "{coded}");
        assert_eq!(coded["reason"], "starter_store_error", "{coded}");
        let plain = command_refusal_of(&DaemonError::Peer("boom".into()));
        assert_eq!(plain["code"], cmd_code::COMMAND_FAILED, "{plain}");
        assert_eq!(plain["reason"], cmd_code::COMMAND_FAILED, "{plain}");
        assert_eq!(plain["error"], "boom", "{plain}");
        assert_eq!(plain["params"], json!({}));
        // The new codes are the ones the catalogue names.
        for c in [
            cmd_code::COMMAND_FAILED,
            cmd_code::UNKNOWN_COMMAND,
            cmd_code::BAD_REQUEST,
            cmd_code::NO_TASK_NAMED,
            cmd_code::NO_PEER_NAMED,
            cmd_code::NO_SESSION_NAMED,
            cmd_code::UNPAIRING_NAMES_NO_PIN,
        ] {
            assert!(
                include_str!("../../../../docs/protocol/errors.md").contains(&format!("| `{c}` |")),
                "{c} is not in errors.md"
            );
        }
    }

    /// pairing-NEW-1: what was lost is recorded per type, with a lost
    /// revocation's reason, which a later loss with no reason keeps; an
    /// older record counts as everything lost.
    #[test]
    fn lost_state_records_its_types_and_a_revocations_reason() {
        let dir = tempfile::tempdir().unwrap();
        let p = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let o = outbox(dir.path(), std::slice::from_ref(&p));
        let id = p.device_id.as_str();
        let key = format!("{RESEND}{id}");
        let noted = || LostState::parse(&o.sealer.wire.meta(&key).unwrap().unwrap());
        o.sealer.note_lost_state(id, "a2a.event", None);
        assert_eq!(o.sealer.wire.meta(&key).unwrap(), None, "not state");
        o.sealer.note_lost_state(id, "card.update", None);
        o.sealer.note_lost_state(id, "grant.revoke", Some("done"));
        o.sealer.note_lost_state(id, "card.update", None);
        let lost = noted();
        assert_eq!(lost.kinds, ["card.update", "grant.revoke"]);
        assert_eq!(lost.reason.as_deref(), Some("done"));
        assert!(lost.lost("grant.revoke") && !lost.lost("identity.update"));
        // A revocation lost again with no reason keeps the one noted.
        o.sealer.note_lost_state(id, "grant.revoke", Some(""));
        assert_eq!(noted().reason.as_deref(), Some("done"));
        o.sealer.note_lost_state(id, "grant.revoke", None);
        assert_eq!(noted().reason.as_deref(), Some("done"));
        o.sealer.note_lost_state(id, "grant.revoke", Some("later"));
        assert_eq!(noted().reason.as_deref(), Some("later"));
        let old = LostState::parse("1");
        assert!(old.lost("grant.issue") && old.lost("card.update") && old.lost("identity.update"));
    }

    /// The answer budget of a peer with a live grant (every peer has one in
    /// these tests).
    const BURST: usize = 120;

    /// A stopped clock, so no budget refills unless the test moves it.
    fn stopped() -> (crate::clock::ManualClock, Arc<dyn Clock>) {
        let clock = crate::clock::ManualClock::new(Timestamp::now());
        (clock.clone(), Arc::new(clock))
    }

    fn fresh_id() -> String {
        new_envelope_id(Timestamp::now())
            .unwrap()
            .as_str()
            .to_owned()
    }

    /// pairing-NEW-1: reactions to one peer come out of its own budget;
    /// what this device sends on its own account, or for a task, does not.
    #[tokio::test]
    async fn answers_to_one_peer_come_out_of_its_budget() {
        let dir = tempfile::tempdir().unwrap();
        let busy = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let other = peer(8, &EncryptionSecret::generate().unwrap().public_key());
        let (clock, c) = stopped();
        let o = outbox_at(dir.path(), &[busy.clone(), other.clone()], c);
        let pong = |p: &PeerRecord| {
            o.sealer.send(
                &p.device_id,
                None,
                "peer.pong",
                Map::new(),
                Cause::Reaction(Some(&fresh_id())),
            )
        };
        for n in 0..BURST {
            assert!(pong(&busy).is_ok(), "reaction {n} is within the budget");
        }
        assert!(matches!(pong(&busy), Err(SendError::Refused)));
        assert!(pong(&other).is_ok(), "another peer has its own budget");
        // Not drawn by the peer: not counted.
        for cause in [Cause::Own, Cause::Task] {
            assert!(
                o.sealer
                    .send(&busy.device_id, None, "card.list", Map::new(), cause)
                    .is_ok()
            );
        }
        // One more every 2 s.
        clock.advance(2);
        assert!(pong(&busy).is_ok());
        assert!(matches!(pong(&busy), Err(SendError::Refused)));
    }

    /// pairing-NEW-1: a request takes its token when it is dispatched,
    /// before it is acted on; one over the budget is not acted on, and the
    /// answer to one that was is sealed whatever the budget holds by then.
    #[tokio::test]
    async fn a_request_is_counted_before_it_is_acted_on_and_its_answer_is_not_counted_again() {
        let dir = tempfile::tempdir().unwrap();
        let p = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let (clock, c) = stopped();
        let o = outbox_at(dir.path(), std::slice::from_ref(&p), c);
        let answer = |request: &str| OutboxMessage {
            reply_to: Some(request.to_owned()),
            ..response(&p.device_id, "r")
        };
        let mut acted = Vec::new();
        for _ in 0..BURST + 10 {
            let request = fresh_id();
            if o.sealer
                .admit_request(&p.device_id, &request, "a2a.request", None)
                == Admission::Act
            {
                acted.push(request);
            }
        }
        assert_eq!(acted.len(), BURST, "the rest are not acted on");
        // The budget is spent: a reaction is dropped, every answer goes.
        assert!(matches!(
            o.sealer.send(
                &p.device_id,
                None,
                "peer.pong",
                Map::new(),
                Cause::Reaction(Some(&fresh_id())),
            ),
            Err(SendError::Refused)
        ));
        for request in &acted {
            o.send(&answer(request)).await.unwrap();
        }
        assert_eq!(sealed(&o), BURST, "every request acted on is answered");
        // An answer that names no request was never counted: it is.
        o.send(&response(&p.device_id, "r")).await.unwrap();
        assert_eq!(sealed(&o), BURST);
        // A payload that answers an envelope without being its JSON-RPC
        // answer (a key release, the current grant) is counted when sealed.
        let release = |request: &str| OutboxMessage {
            id: crate::ids::new_id(),
            recipient: p.device_id.clone(),
            reply_to: Some(request.to_owned()),
            payload: Outbound::CredentialRelease {
                task_id: "t".into(),
                credential_id: "c".into(),
                reason: "not_needed".into(),
            },
        };
        o.send(&release(&acted[0])).await.unwrap();
        assert_eq!(sealed(&o), BURST, "over the budget: dropped");
        clock.advance(2);
        o.send(&release(&acted[0])).await.unwrap();
        assert_eq!(sealed(&o), BURST + 1);
        // The same payload for a task (no envelope named) is not counted.
        o.send(&OutboxMessage {
            reply_to: None,
            ..release("")
        })
        .await
        .unwrap();
        assert_eq!(sealed(&o), BURST + 2);
    }

    /// pairing-NEW-1: a key statement dropped for the budget does not
    /// count as gone: it goes with the next token, not an interval later.
    #[tokio::test]
    async fn a_reaction_dropped_for_the_budget_is_not_held_back_for_the_interval() {
        let dir = tempfile::tempdir().unwrap();
        let p = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let (clock, c) = stopped();
        let o = outbox_at(dir.path(), std::slice::from_ref(&p), c);
        let statement = || {
            o.sealer.send(
                &p.device_id,
                None,
                "identity.update",
                Map::new(),
                Cause::Reaction(None),
            )
        };
        for _ in 0..BURST {
            assert_eq!(
                o.sealer
                    .admit_request(&p.device_id, &fresh_id(), "a2a.request", None),
                Admission::Act
            );
        }
        assert!(matches!(statement(), Err(SendError::Refused)));
        clock.advance(2);
        assert!(statement().is_ok(), "it goes with the next token");
        clock.advance(60);
        assert!(
            matches!(statement(), Err(SendError::Refused)),
            "once it went, not again within the interval"
        );
    }

    /// The lifetime of a JSON-RPC answer for a peer with a live grant: a
    /// result keeps the type's default (A learns a task's ID from it), an
    /// error lives an hour.
    #[tokio::test]
    async fn a_result_keeps_the_default_lifetime_and_an_error_lives_an_hour() {
        let dir = tempfile::tempdir().unwrap();
        let p = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let o = outbox(dir.path(), std::slice::from_ref(&p));
        let request = fresh_id();
        assert_eq!(
            o.sealer
                .admit_request(&p.device_id, &request, "a2a.request", None),
            Admission::Act
        );
        o.send(&OutboxMessage {
            reply_to: Some(request.clone()),
            ..response(&p.device_id, "r-1")
        })
        .await
        .unwrap();
        o.send(&OutboxMessage {
            id: crate::ids::new_id(),
            recipient: p.device_id.clone(),
            reply_to: Some(request),
            payload: Outbound::Response {
                rpc: JsonRpcResponse::err(json!("r-2"), codes::TASK_NOT_FOUND, "no", None),
            },
        })
        .await
        .unwrap();
        let ttl: Vec<u64> = o
            .sealer
            .wire
            .pending_outbox()
            .unwrap()
            .iter()
            .map(|r| r.envelope["h"]["ttl"].as_u64().unwrap())
            .collect();
        assert_eq!(
            ttl,
            [
                default_ttl("a2a.response", false).unwrap(),
                refusals::SHORT_ANSWER_TTL_S
            ]
        );
        assert_eq!(default_ttl("a2a.response", false), Some(7 * 86_400));
        let body = |v: Value| v.as_object().unwrap().clone();
        assert!(error_answer(
            "a2a.response",
            &body(json!({"rpc": {"error": {"code": -1}}}))
        ));
        assert!(!error_answer(
            "a2a.response",
            &body(json!({"rpc": {"result": {}}}))
        ));
        assert!(!error_answer(
            "a2a.event",
            &body(json!({"rpc": {"error": {}}}))
        ));
    }

    /// An envelope `id` from `peer`, received at `at` (as the inbox
    /// records it).
    fn received(o: &RelayOutbox, peer: &PeerRecord, id: &str, at: Timestamp) {
        o.sealer
            .wire
            .lock_for_tests()
            .execute(
                "INSERT INTO inbox (envelope_id, peer, seq, kind, payload, received_ms)
                 VALUES (?1, ?2, 9, 'a2a.request', '{}', ?3)",
                rusqlite::params![id, peer.device_id.as_str(), at.unix_millis()],
            )
            .unwrap();
    }

    /// An `a2a.request` body with this JSON-RPC method and ID.
    fn rpc(method: &str, id: &Value) -> Map<String, Value> {
        let Value::Object(m) = json!({
            "rpc": {"jsonrpc": "2.0", "id": id, "method": method, "params": {}}
        }) else {
            unreachable!()
        };
        m
    }

    /// pairing-NEW-1: a `SendMessage` or `CancelTask` over the budget is
    /// not acted on and gets a small `-32603` answer from the second
    /// budget (30 at once), echoing a short request ID; then nothing. A
    /// `GetTask` over the budget gets nothing and takes nothing from the
    /// second budget.
    #[tokio::test]
    async fn a_request_over_the_budget_gets_a_small_error_answer_then_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let p = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let (_clock, c) = stopped();
        let o = outbox_at(dir.path(), std::slice::from_ref(&p), c);
        let admit = |request: &str| {
            o.sealer
                .admit_request(&p.device_id, request, "a2a.request", None)
        };
        for _ in 0..BURST {
            assert_eq!(admit(&fresh_id()), Admission::Act);
        }
        let request = fresh_id();
        assert_eq!(admit(&request), Admission::OverBudget);
        assert!(
            !o.sealer
                .answer_busy(&p.device_id, &request, &rpc("GetTask", &json!("g-1")))
        );
        assert_eq!(sealed(&o), 0, "a GetTask over the budget is not answered");
        let long = "x".repeat(crate::outbox::MAX_ECHOED_ID_BYTES);
        for n in 0..30 {
            let request = fresh_id();
            assert_eq!(admit(&request), Admission::OverBudget);
            let method = if n % 2 == 0 {
                "SendMessage"
            } else {
                "CancelTask"
            };
            let id = if n == 0 {
                json!(long)
            } else {
                json!(format!("r-{n}"))
            };
            assert!(
                o.sealer
                    .answer_busy(&p.device_id, &request, &rpc(method, &id)),
                "answer {n}"
            );
        }
        let request = fresh_id();
        assert_eq!(admit(&request), Admission::OverBudget);
        assert!(!o.sealer.answer_busy(
            &p.device_id,
            &request,
            &rpc("SendMessage", &json!("r-last"))
        ));
        let rows = o.sealer.wire.pending_outbox().unwrap();
        assert_eq!(rows.len(), 30, "then nothing");
        for (n, row) in rows.iter().enumerate() {
            assert_eq!(row.kind, "a2a.response");
            assert_eq!(
                row.envelope["h"]["ttl"].as_u64(),
                Some(refusals::SHORT_ANSWER_TTL_S)
            );
            let kept = o
                .sealer
                .wire
                .outbox_payload(&row.envelope_id)
                .unwrap()
                .unwrap();
            let answer = &kept["body"]["rpc"];
            assert_eq!(answer["error"]["code"], json!(codes::INTERNAL_ERROR));
            let id = if n == 0 {
                Value::Null
            } else {
                json!(format!("r-{n}"))
            };
            assert_eq!(answer["id"], id, "a long ID is not echoed");
            assert!(kept["reply_to"].is_string());
        }
    }

    /// A JSON-RPC answer for `to` to the request in envelope `request`,
    /// with a result of about `bytes` bytes.
    fn big_answer(to: &DeviceId, request: &str, bytes: usize) -> OutboxMessage {
        OutboxMessage {
            id: crate::ids::new_id(),
            recipient: to.clone(),
            reply_to: Some(request.to_owned()),
            payload: Outbound::Response {
                rpc: JsonRpcResponse::ok(json!("r"), json!({"text": "x".repeat(bytes)})),
            },
        }
    }

    /// The size of each sealed envelope waiting for `to`, as the relay
    /// counts it.
    fn sealed_sizes(o: &RelayOutbox, to: &DeviceId) -> Vec<usize> {
        o.sealer
            .wire
            .pending_outbox()
            .unwrap()
            .iter()
            .filter(|r| r.peer == to.as_str())
            .map(|r| serde_json::to_vec(&r.envelope).unwrap().len())
            .collect()
    }

    /// #572: what a peer draws comes out of its byte budget too: a large
    /// reaction over it is dropped while small ones still go, and another
    /// peer is not affected. The peer is then a heavy drawer.
    #[tokio::test]
    async fn large_reactions_take_from_the_peers_byte_budget() {
        let dir = tempfile::tempdir().unwrap();
        let heavy = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let other = peer(8, &EncryptionSecret::generate().unwrap().public_key());
        let (_clock, c) = stopped();
        let o = outbox_at(dir.path(), &[heavy.clone(), other.clone()], c);
        let error = |p: &PeerRecord, detail: usize| {
            let mut body = Map::new();
            body.insert("detail".into(), json!("x".repeat(detail)));
            o.sealer.send(
                &p.device_id,
                None,
                "envelope.error",
                body,
                Cause::Reaction(Some(&fresh_id())),
            )
        };
        let mut sent = 0;
        while error(&heavy, 200 * 1024).is_ok() {
            sent += 1;
            assert!(sent < BURST, "bounded by bytes, not by the count");
        }
        let total: usize = sealed_sizes(&o, &heavy.device_id).iter().sum();
        assert!(total <= 4 * 1024 * 1024, "{total} bytes");
        assert!(total > 3 * 1024 * 1024, "{total} bytes");
        assert!(matches!(error(&heavy, 200 * 1024), Err(SendError::Refused)));
        // A small envelope still goes, and is still counted.
        assert!(error(&heavy, 10).is_ok());
        assert!(
            sealed_sizes(&o, &heavy.device_id)
                .last()
                .is_some_and(|n| *n <= refusals::SMALL_ENVELOPE_BYTES)
        );
        assert!(
            error(&other, 200 * 1024).is_ok(),
            "another peer has its own"
        );
        // Not drawn: not counted.
        let mut body = Map::new();
        body.insert("detail".into(), json!("x".repeat(200 * 1024)));
        assert!(
            o.sealer
                .send(&heavy.device_id, None, "envelope.error", body, Cause::Task)
                .is_ok()
        );
        assert_eq!(o.sealer.heavy_drawers(), [heavy.device_id.to_string()]);
        // Its reactions are drawn rows; what its task sends is not.
        let rows = o.sealer.wire.pending_outbox().unwrap();
        let mine: Vec<_> = rows
            .iter()
            .filter(|r| r.peer == heavy.device_id.as_str())
            .collect();
        assert!(mine[..mine.len() - 1].iter().all(|r| r.drawn));
        assert!(!mine.last().unwrap().drawn, "the task's row");
        // Forgotten (unpaired): nothing of it is heavy any more.
        o.sealer.forget_budgets(&heavy.device_id);
        assert_eq!(o.sealer.heavy_drawers(), Vec::<String>::new());
    }

    /// A task's status event for `to`'s task `t`, `WORKING`, with
    /// `fields` as its Batonly metadata, as the orchestrator hands it over.
    fn working_event(to: &DeviceId, fields: Value) -> OutboxMessage {
        use batonly_core::a2a::{
            StreamResponse, TASK_EXTENSION, TaskState, TaskStatus, TaskStatusUpdateEvent,
        };
        let mut metadata = Map::new();
        metadata.insert(TASK_EXTENSION.into(), fields);
        OutboxMessage {
            id: fresh_id(),
            recipient: to.clone(),
            reply_to: None,
            payload: Outbound::Event {
                event: StreamResponse::StatusUpdate(TaskStatusUpdateEvent {
                    task_id: "t".into(),
                    context_id: "c".into(),
                    status: TaskStatus {
                        state: TaskState::Working,
                        message: None,
                        timestamp: Some(Timestamp::now()),
                    },
                    metadata: Some(metadata),
                }),
            },
        }
    }

    /// #408: a heartbeat lives 5 minutes, not the 7 days of the task's
    /// other events, and is the first thing to stop: with the peer's byte
    /// budget short (more than half drawn lately) it is dropped quietly
    /// while the task's own events still go; it has no stand-in.
    #[tokio::test]
    async fn a_heartbeat_lives_five_minutes_and_stops_first_when_the_byte_budget_is_short() {
        let dir = tempfile::tempdir().unwrap();
        let p = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let (_clock, c) = stopped();
        let o = outbox_at(dir.path(), std::slice::from_ref(&p), c);
        let ttls = |o: &RelayOutbox| -> Vec<u64> {
            o.sealer
                .wire
                .pending_outbox()
                .unwrap()
                .iter()
                .map(|r| r.envelope["h"]["ttl"].as_u64().unwrap())
                .collect()
        };
        let beat = working_event(&p.device_id, json!({"beat": 1}));
        assert!(beat.is_heartbeat());
        assert_eq!(beat.stand_in(), None, "nothing for A to read again");
        o.send(&beat).await.unwrap();
        let plain = working_event(&p.device_id, json!({"caps": {}}));
        assert!(!plain.is_heartbeat());
        o.send(&plain).await.unwrap();
        assert_eq!(
            ttls(&o),
            [crate::outbox::HEARTBEAT_TTL_S, 7 * 86_400],
            "the heartbeat's, then the task's other event's"
        );
        // What the peer's tasks send makes its byte budget short.
        let now = o.sealer.clock.now().unix_millis();
        while !o.sealer.bytes.low(p.device_id.as_str(), now) {
            let mut body = Map::new();
            body.insert("detail".into(), json!("x".repeat(200 * 1024)));
            o.sealer
                .send(&p.device_id, None, "envelope.error", body, Cause::Task)
                .unwrap();
        }
        let before = o.sealer.wire.pending_outbox().unwrap().len();
        o.send(&working_event(&p.device_id, json!({"beat": 2})))
            .await
            .unwrap();
        assert_eq!(
            o.sealer.wire.pending_outbox().unwrap().len(),
            before,
            "the heartbeat is dropped"
        );
        o.send(&working_event(&p.device_id, json!({})))
            .await
            .unwrap();
        assert_eq!(
            o.sealer.wire.pending_outbox().unwrap().len(),
            before + 1,
            "the task's own event still goes"
        );
    }

    /// #572 (R12M-03): in byte debt, a `CancelTask` and a
    /// `credential.provide` are still acted on; a request that can draw a
    /// large answer is not.
    #[tokio::test]
    async fn a_cancel_and_a_key_are_acted_on_in_byte_debt() {
        let dir = tempfile::tempdir().unwrap();
        let p = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let (_clock, c) = stopped();
        let o = outbox_at(dir.path(), std::slice::from_ref(&p), c);
        let admit = |method: Option<&str>, kind: &str| {
            o.sealer
                .admit_request(&p.device_id, &fresh_id(), kind, method)
        };
        let (first, second) = (fresh_id(), fresh_id());
        for r in [&first, &second] {
            assert_eq!(
                o.sealer
                    .admit_request(&p.device_id, r, "a2a.request", Some("GetTask")),
                Admission::Act
            );
        }
        o.send(&big_answer(&p.device_id, &first, 200 * 1024))
            .await
            .unwrap();
        // Spend the rest with reactions, then one answer into debt.
        while o
            .sealer
            .send(
                &p.device_id,
                None,
                "envelope.error",
                {
                    let mut b = Map::new();
                    b.insert("detail".into(), json!("x".repeat(200 * 1024)));
                    b
                },
                Cause::Reaction(Some(&fresh_id())),
            )
            .is_ok()
        {}
        o.send(&big_answer(&p.device_id, &second, 200 * 1024))
            .await
            .unwrap();
        for method in ["GetTask", "ListTasks", "SendMessage"] {
            assert_eq!(
                admit(Some(method), "a2a.request"),
                Admission::OverBudget,
                "{method}"
            );
        }
        assert_eq!(admit(None, "a2a.request"), Admission::OverBudget);
        assert_eq!(admit(Some("CancelTask"), "a2a.request"), Admission::Act);
        assert_eq!(admit(None, "credential.provide"), Admission::Act);
    }

    /// #572 (R12M-06): the answer to a `SendMessage` acted on goes past the
    /// byte budget's floor (A learns the task's ID from it alone); any
    /// other answer there gets its small stand-in, which is small enough to
    /// go even with the longest request ID it echoes (R12M-09).
    #[tokio::test]
    async fn the_answer_to_a_send_message_always_goes_and_a_stand_in_is_small() {
        let dir = tempfile::tempdir().unwrap();
        let p = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let (_clock, c) = stopped();
        let o = outbox_at(dir.path(), std::slice::from_ref(&p), c);
        let send_message = fresh_id();
        assert_eq!(
            o.sealer.admit_request(
                &p.device_id,
                &send_message,
                "a2a.request",
                Some("SendMessage")
            ),
            Admission::Act
        );
        let mut others = Vec::new();
        for _ in 0..40 {
            let r = fresh_id();
            assert_eq!(
                o.sealer
                    .admit_request(&p.device_id, &r, "a2a.request", Some("GetTask")),
                Admission::Act
            );
            others.push(r);
        }
        let long_id = "x".repeat(crate::outbox::MAX_ECHOED_ID_BYTES - 2);
        let mut unsent = None;
        for r in &others {
            let mut answer = big_answer(&p.device_id, r, 200 * 1024);
            if let Outbound::Response { rpc } = &mut answer.payload {
                rpc.id = json!(long_id);
            }
            if let Err(e) = o.send(&answer).await {
                assert!(matches!(e, OutboxError::Unsendable(_)), "{e:?}");
                unsent = Some(answer);
                break;
            }
        }
        let unsent = unsent.expect("the floor is reached");
        let before = sealed(&o);
        o.send(&big_answer(&p.device_id, &send_message, 200 * 1024))
            .await
            .unwrap();
        assert_eq!(sealed(&o), before + 1, "the SendMessage answer went");
        // Once sealed, it is not exempt again.
        assert!(matches!(
            o.send(&big_answer(&p.device_id, &send_message, 200 * 1024))
                .await,
            Err(OutboxError::Unsendable(_))
        ));
        let stand_in = unsent.stand_in().unwrap();
        o.send(&stand_in).await.unwrap();
        let sizes = sealed_sizes(&o, &p.device_id);
        assert_eq!(sizes.len(), before + 2);
        assert!(
            *sizes.last().unwrap() <= refusals::SMALL_ENVELOPE_BYTES,
            "{} bytes",
            sizes.last().unwrap()
        );
        // The busy answer with that ID is small too.
        let r = fresh_id();
        assert!(
            o.sealer
                .answer_busy(&p.device_id, &r, &rpc("SendMessage", &json!(long_id)))
        );
        assert!(*sealed_sizes(&o, &p.device_id).last().unwrap() <= refusals::SMALL_ENVELOPE_BYTES);
    }

    /// #572: a request is acted on only while the peer's byte budget is
    /// above zero; the answer to one acted on may take it below zero, down
    /// to minus the burst, and past that its small error stand-in goes in
    /// its place.
    #[tokio::test]
    async fn answers_take_from_the_byte_budget_down_to_a_floor_then_a_small_error_goes() {
        let dir = tempfile::tempdir().unwrap();
        let p = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let (_clock, c) = stopped();
        let o = outbox_at(dir.path(), std::slice::from_ref(&p), c);
        let mut acted = Vec::new();
        for _ in 0..60 {
            let request = fresh_id();
            assert_eq!(
                o.sealer
                    .admit_request(&p.device_id, &request, "a2a.request", None),
                Admission::Act
            );
            acted.push(request);
        }
        let mut answered = 0;
        let mut over = None;
        for request in &acted {
            let answer = big_answer(&p.device_id, request, 200 * 1024);
            match o.send(&answer).await {
                Ok(()) => answered += 1,
                Err(OutboxError::Unsendable(why)) => {
                    over = Some((answer, why));
                    break;
                }
                Err(other) => panic!("{other:?}"),
            }
        }
        let (unsent, why) = over.expect("one is over the floor");
        assert!(why.contains("byte budget"), "{why}");
        let total: usize = sealed_sizes(&o, &p.device_id).iter().sum();
        assert!(total <= 8 * 1024 * 1024, "{total} bytes");
        assert!(total > 7 * 1024 * 1024, "{total} bytes");
        assert_eq!(sealed(&o), answered);
        // Its stand-in is small: it goes.
        let stand_in = unsent.stand_in().unwrap();
        o.send(&stand_in).await.unwrap();
        assert_eq!(sealed(&o), answered + 1);
        // Nothing more is acted on; a SendMessage gets the small answer.
        let request = fresh_id();
        assert_eq!(
            o.sealer
                .admit_request(&p.device_id, &request, "a2a.request", None),
            Admission::OverBudget
        );
        assert!(
            o.sealer
                .answer_busy(&p.device_id, &request, &rpc("SendMessage", &json!("s-1")))
        );
        assert_eq!(sealed(&o), answered + 2);
    }

    /// Whether each row waiting for `to` is drawn, oldest first.
    fn drawn_rows(o: &RelayOutbox, to: &DeviceId) -> Vec<bool> {
        o.sealer
            .wire
            .pending_outbox()
            .unwrap()
            .iter()
            .filter(|r| r.peer == to.as_str())
            .map(|r| r.drawn)
            .collect()
    }

    /// #572 (R12N-01, R12N-05): the answer to a `SendMessage` acted on is
    /// not a drawn row (held with a heavy drawer it could reach A after the
    /// task's events); the answer to another request is; an `Own` payload
    /// is not. Up to 64 `SendMessage`s per peer are remembered, the oldest
    /// forgotten first; forgetting the peer, or an answer that can never
    /// go, ends the exemption.
    #[tokio::test]
    async fn the_answer_to_a_send_message_is_not_a_drawn_row() {
        let dir = tempfile::tempdir().unwrap();
        let p = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let o = outbox(dir.path(), std::slice::from_ref(&p));
        let admit = |method: &str| {
            let r = fresh_id();
            assert_eq!(
                o.sealer
                    .admit_request(&p.device_id, &r, "a2a.request", Some(method)),
                Admission::Act
            );
            r
        };
        let first = admit("SendMessage");
        let get = admit("GetTask");
        o.send(&big_answer(&p.device_id, &first, 10)).await.unwrap();
        o.send(&big_answer(&p.device_id, &get, 10)).await.unwrap();
        assert!(
            o.sealer
                .send(&p.device_id, None, "grant.issue", Map::new(), Cause::Own)
                .is_ok()
        );
        assert_eq!(drawn_rows(&o, &p.device_id), [false, true, false]);
        // Once answered, the exemption is gone.
        o.send(&big_answer(&p.device_id, &first, 10)).await.unwrap();
        assert_eq!(drawn_rows(&o, &p.device_id).last(), Some(&true));
        // The oldest of more than 64 is forgotten.
        let many: Vec<String> = (0..65).map(|_| admit("SendMessage")).collect();
        o.send(&big_answer(&p.device_id, &many[0], 10))
            .await
            .unwrap();
        o.send(&big_answer(&p.device_id, &many[64], 10))
            .await
            .unwrap();
        let rows = drawn_rows(&o, &p.device_id);
        assert_eq!(rows[rows.len() - 2..], [true, false]);
        // Forgetting the peer forgets them all.
        o.sealer.forget_budgets(&p.device_id);
        o.send(&big_answer(&p.device_id, &many[1], 10))
            .await
            .unwrap();
        assert_eq!(drawn_rows(&o, &p.device_id).last(), Some(&true));
        // An answer for a device not paired is given up: so is its entry.
        let gone = DeviceKey::from_seed(&[9; 32]).device_id();
        o.sealer.note_send_message(&gone, "r-gone");
        assert!(matches!(
            o.sealer.send(
                &gone,
                None,
                "a2a.response",
                Map::new(),
                Cause::Answer("r-gone")
            ),
            Err(SendError::UnknownPeer)
        ));
        assert!(lock(&o.sealer.send_messages).is_empty());
    }

    /// The request ID a small error answer echoes: only a short one.
    #[test]
    fn a_small_error_answer_echoes_only_a_short_request_id() {
        let short = json!("x".repeat(crate::outbox::MAX_ECHOED_ID_BYTES - 2));
        assert_eq!(echoed_id(Some(&short)), short);
        let long = json!("x".repeat(crate::outbox::MAX_ECHOED_ID_BYTES));
        assert_eq!(echoed_id(Some(&long)), Value::Null);
        assert_eq!(echoed_id(Some(&json!(7))), json!(7));
        assert_eq!(echoed_id(None), Value::Null);
    }

    /// pairing-NEW-1: the JSON-RPC answer to a request acted on is not
    /// held to a refusing peer's hour, though a refusal came after the
    /// request arrived; anything else that answers it is.
    #[tokio::test]
    async fn the_answer_to_a_request_acted_on_is_not_held_to_the_hour() {
        let dir = tempfile::tempdir().unwrap();
        let p = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let (clock, c) = stopped();
        let o = outbox_at(dir.path(), std::slice::from_ref(&p), c);
        let r = &o.sealer.refusals;
        r.refused(p.device_id.as_str(), "relay.not_allowed", clock.now(), None);
        clock.advance(61 * 60);
        let request = fresh_id();
        received(&o, &p, &request, clock.now());
        assert_eq!(
            o.sealer
                .admit_request(&p.device_id, &request, "a2a.request", None),
            Admission::Act,
            "received after the latest refusal"
        );
        // Another refusal while it is acted on.
        clock.advance(1);
        r.refused(p.device_id.as_str(), "relay.not_allowed", clock.now(), None);
        assert!(matches!(
            o.sealer.send(
                &p.device_id,
                None,
                "peer.pong",
                Map::new(),
                Cause::Reaction(Some(&request))
            ),
            Err(SendError::Refused)
        ));
        assert_eq!(sealed(&o), 0);
        o.send(&OutboxMessage {
            reply_to: Some(request.clone()),
            ..response(&p.device_id, "r-1")
        })
        .await
        .unwrap();
        assert_eq!(sealed(&o), 1, "the answer is sealed");
    }

    /// pairing-NEW-1: an `a2a.request` from a peer that has refused for
    /// over an hour, received before its latest refusal, is not acted on
    /// and takes no token; one received after it is acted on; one with
    /// what waits for the peer unreadable is not.
    #[test]
    fn a_request_from_a_peer_refused_for_an_hour_is_not_served() {
        let dir = tempfile::tempdir().unwrap();
        let p = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let (clock, c) = stopped();
        let o = outbox_at(dir.path(), std::slice::from_ref(&p), c);
        let admit = |request: &str| {
            o.sealer
                .admit_request(&p.device_id, request, "a2a.request", None)
        };
        let r = &o.sealer.refusals;
        r.refused(p.device_id.as_str(), "relay.not_allowed", clock.now(), None);
        assert_eq!(admit(&fresh_id()), Admission::Act, "within the hour");
        clock.advance(61 * 60);
        for _ in 0..BURST + 5 {
            assert_eq!(admit(&fresh_id()), Admission::NotServed);
        }
        // A key from it is not an `a2a.request`: counted as usual.
        assert_eq!(
            o.sealer
                .admit_request(&p.device_id, &fresh_id(), "credential.provide", None),
            Admission::Act
        );
        let request = fresh_id();
        received(&o, &p, &request, clock.now());
        assert_eq!(admit(&request), Admission::Act, "received since");
        {
            o.sealer
                .wire
                .lock_for_tests()
                .execute_batch("ALTER TABLE outbox RENAME TO outbox_away")
                .unwrap();
        }
        let request = fresh_id();
        received(&o, &p, &request, clock.now());
        assert_eq!(
            admit(&request),
            Admission::NotServed,
            "caps count as reached"
        );
        {
            o.sealer
                .wire
                .lock_for_tests()
                .execute_batch("ALTER TABLE outbox_away RENAME TO outbox")
                .unwrap();
        }
        // Those not served took nothing from the budget (full again after
        // the hour): only the key and the request received since did.
        assert!(r.cleared(p.device_id.as_str()).is_some());
        let mut acted = 0;
        while admit(&fresh_id()) == Admission::Act {
            acted += 1;
        }
        assert_eq!(acted, BURST - 2);
    }

    /// pairing-NEW-1 (N4): while the peer refuses, what waits for it being
    /// unreadable counts as its caps reached: a payload is dropped (and
    /// noted, if it carries state), not sealed.
    #[test]
    fn what_waits_unreadable_counts_as_the_caps_reached() {
        let dir = tempfile::tempdir().unwrap();
        let p = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let (clock, c) = stopped();
        let o = outbox_at(dir.path(), std::slice::from_ref(&p), c);
        o.sealer
            .refusals
            .refused(p.device_id.as_str(), "relay.not_allowed", clock.now(), None);
        {
            o.sealer
                .wire
                .lock_for_tests()
                .execute_batch("ALTER TABLE outbox RENAME TO outbox_away")
                .unwrap();
        }
        assert!(matches!(
            o.sealer
                .send(&p.device_id, None, "grant.issue", Map::new(), Cause::Own),
            Err(SendError::Refused)
        ));
        assert_eq!(
            o.sealer
                .wire
                .meta(&format!("{RESEND}{}", p.device_id))
                .unwrap()
                .map(|v| LostState::parse(&v).kinds),
            Some(vec!["grant.issue".to_owned()])
        );
    }

    /// pairing-NEW-1: a key statement counted by the 10-minute limiter but
    /// not sealed, for a fault that may pass, does not count as gone.
    #[test]
    fn a_reaction_not_sealed_for_a_passing_fault_is_not_held_back() {
        let dir = tempfile::tempdir().unwrap();
        let p = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        // A clock before the envelope format's least `ts`: sealing fails,
        // until the clock is right.
        let clock = crate::clock::ManualClock::new(Timestamp::from_unix_millis(5_000));
        let o = outbox_at(
            dir.path(),
            std::slice::from_ref(&p),
            Arc::new(clock.clone()),
        );
        let statement = || {
            o.sealer.send(
                &p.device_id,
                None,
                "identity.update",
                Map::new(),
                Cause::Reaction(None),
            )
        };
        assert!(matches!(statement(), Err(SendError::Other(_))));
        clock.set(Timestamp::now());
        assert!(statement().is_ok(), "not held back for the interval");
        assert!(matches!(statement(), Err(SendError::Refused)));
    }

    /// pairing-NEW-1: a lost revocation's noted reason goes once the grant
    /// is issued again, sealed or lost, and a later revocation with a
    /// reason replaces it.
    #[test]
    fn a_noted_revocation_reason_follows_later_grant_changes() {
        let dir = tempfile::tempdir().unwrap();
        let p = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let o = outbox(dir.path(), std::slice::from_ref(&p));
        let id = p.device_id.as_str();
        let key = format!("{RESEND}{id}");
        let reason = || LostState::parse(&o.sealer.wire.meta(&key).unwrap().unwrap()).reason;
        let send = |kind: &str, reason: Option<&str>| {
            let mut body = Map::new();
            if let Some(r) = reason {
                body.insert("reason".into(), json!(r));
            }
            o.sealer
                .send(&p.device_id, None, kind, body, Cause::Own)
                .unwrap();
        };
        o.sealer.note_lost_state(id, "grant.revoke", Some("first"));
        assert_eq!(reason().as_deref(), Some("first"));
        // Issued again and sealed: the reason goes, the note stays.
        send("grant.issue", None);
        assert_eq!(reason(), None);
        // Revoked again, sealed, with a reason: it replaces the note's.
        send("grant.revoke", Some("second"));
        assert_eq!(reason().as_deref(), Some("second"));
        // One with none keeps it.
        send("grant.revoke", Some(""));
        assert_eq!(reason().as_deref(), Some("second"));
        // Issued again and lost: the reason goes too.
        o.sealer.note_lost_state(id, "grant.issue", None);
        assert_eq!(reason(), None);
        assert!(LostState::parse(&o.sealer.wire.meta(&key).unwrap().unwrap()).lost("grant.revoke"));
    }

    /// S-20 (#279): the notes of lost state are in the wire store, not in
    /// memory: a restart of B finds them, with a revocation's reason, and
    /// resends from them.
    #[test]
    fn lost_state_notes_survive_a_restart_of_b() {
        let dir = tempfile::tempdir().unwrap();
        let p = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let id = p.device_id.as_str().to_owned();
        let db = dir.path().join("wire.sqlite");
        let open = || {
            let identity = DeviceIdentity::generate(Timestamp::now()).unwrap();
            Sealer::new(
                WireStore::open(&db).unwrap(),
                DataDir::new(dir.path()),
                identity,
                std::iter::once((p.device_id.clone(), p.clone())).collect(),
                Arc::new(SystemClock),
            )
        };
        let first = open();
        first.note_lost_state(&id, "grant.issue", None);
        first.note_lost_state(&id, "grant.revoke", Some("done"));
        drop(first);
        // The restart: nothing is held in memory.
        let second = open();
        let r = second.begin_resend(&id).expect("the note is found");
        drop(r);
        let noted = LostState::parse(&second.wire.meta(&format!("{RESEND}{id}")).unwrap().unwrap());
        assert!(noted.lost("grant.issue") && noted.lost("grant.revoke"));
        assert_eq!(noted.reason.as_deref(), Some("done"));
    }

    /// pairing-NEW-1: lost state sent again keeps its note whole until
    /// everything was tried; the note then becomes what was noted again
    /// meanwhile (with a revocation's reason), or goes. One stopped part
    /// way leaves the note.
    #[test]
    fn a_resend_keeps_the_note_until_it_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let p = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let o = outbox(dir.path(), std::slice::from_ref(&p));
        let id = p.device_id.as_str();
        let key = format!("{RESEND}{id}");
        let noted = || {
            o.sealer
                .wire
                .meta(&key)
                .unwrap()
                .map(|v| LostState::parse(&v))
        };
        let both = ["grant.revoke", "card.update"];
        o.sealer.note_lost_state(id, "grant.revoke", Some("done"));
        o.sealer.note_lost_state(id, "card.update", None);
        // Nothing noted again: the note goes, at the end only.
        let r = o.sealer.begin_resend(id).unwrap();
        assert!(o.sealer.begin_resend(id).is_none(), "one at a time");
        assert_eq!(noted().unwrap().kinds, both);
        r.finish();
        assert_eq!(noted(), None);
        // Noted again meanwhile (not sealed for now, or dropped): the note
        // stays whole until the end, then holds just that.
        o.sealer.note_lost_state(id, "grant.revoke", Some("done"));
        o.sealer.note_lost_state(id, "card.update", None);
        let r = o.sealer.begin_resend(id).unwrap();
        o.sealer.note_lost_state(id, "grant.revoke", Some("done"));
        assert_eq!(noted().unwrap().kinds, both);
        r.finish();
        assert_eq!(
            noted(),
            Some(LostState {
                kinds: vec!["grant.revoke".to_owned()],
                reason: Some("done".to_owned()),
            })
        );
        // A grant issued and sealed meanwhile clears the reason kept.
        let r = o.sealer.begin_resend(id).unwrap();
        o.sealer.note_lost_state(id, "grant.revoke", Some("done"));
        o.sealer
            .send(&p.device_id, None, "grant.issue", Map::new(), Cause::Own)
            .unwrap();
        r.finish();
        assert_eq!(noted().unwrap().reason, None);
        // Stopped part way: the note stays as it was.
        let before = noted();
        drop(o.sealer.begin_resend(id).unwrap());
        assert_eq!(noted(), before);
        assert!(o.sealer.begin_resend(id).is_some(), "not left in progress");
    }

    /// pairing-NEW-1: a peer forgotten while its lost state is sent again
    /// loses its note, and that resend's end neither writes it back nor
    /// ends a later resend for the same peer.
    #[test]
    fn a_resend_of_a_forgotten_peer_leaves_no_note() {
        let dir = tempfile::tempdir().unwrap();
        let p = peer(7, &EncryptionSecret::generate().unwrap().public_key());
        let o = outbox(dir.path(), std::slice::from_ref(&p));
        let id = p.device_id.as_str();
        let key = format!("{RESEND}{id}");
        let kinds = || {
            o.sealer
                .wire
                .meta(&key)
                .unwrap()
                .map(|v| LostState::parse(&v).kinds)
        };
        o.sealer.note_lost_state(id, "card.update", None);
        let first = o.sealer.begin_resend(id).unwrap();
        o.sealer.note_lost_state(id, "card.update", None);
        o.sealer.forget_lost_state(id).unwrap();
        assert_eq!(kinds(), None);
        let later = o.sealer.begin_resend(id).unwrap();
        o.sealer.note_lost_state(id, "identity.update", None);
        first.finish();
        assert_eq!(kinds(), Some(vec!["identity.update".to_owned()]));
        assert!(o.sealer.begin_resend(id).is_none(), "the later one runs");
        later.finish();
        assert_eq!(kinds(), Some(vec!["identity.update".to_owned()]));
    }

    #[test]
    fn only_lasting_seal_failures_count_as_lasting() {
        use batonly_core::crypto::CryptoError;
        assert!(seal_failure_lasts(&SealError::TooLarge(1)));
        assert!(seal_failure_lasts(&SealError::Ttl(1)));
        assert!(seal_failure_lasts(&SealError::Crypto(CryptoError::WeakKey)));
        assert!(!seal_failure_lasts(&SealError::Crypto(CryptoError::Rng)));
        assert!(!seal_failure_lasts(&SealError::Ts(1)));
    }
}

/// #396: the provider-root resolver in the relay client looks for this
/// crate's config file by its own copy of the path.
#[cfg(test)]
mod provider_root_config_path_tests {
    #[test]
    fn the_relay_clients_config_path_is_this_one() {
        let d = std::path::Path::new("/some/data");
        assert_eq!(
            batonly_relay_client::device_dir::connector_config_path(d),
            super::config_path(d)
        );
        assert_eq!(
            batonly_relay_client::device_dir::connector_tasks_path(d),
            super::connector_dir(d).join("tasks.sqlite")
        );
    }
}

#[cfg(test)]
mod starter_card_backoff_tests {
    use super::starter_card_fails;

    /// 12Q-B-17: only a real error backs the starter card off; a send the
    /// outbox's flow control dropped waits one normal interval.
    #[test]
    fn a_flow_control_drop_is_not_a_failed_attempt() {
        let err: Result<bool, ()> = Err(());
        assert_eq!(starter_card_fails::<()>(5, &Ok(true)), 0);
        assert_eq!(starter_card_fails::<()>(0, &Ok(false)), 0);
        assert_eq!(starter_card_fails::<()>(3, &Ok(false)), 3);
        assert_eq!(starter_card_fails(3, &err), 4);
        assert_eq!(starter_card_fails(u32::MAX, &err), u32::MAX);
    }
}

#[cfg(test)]
mod skill_offer_tests {
    use super::*;

    /// A skill switched on is listed at start under its readable name
    /// (Dee, 16 Dec 2026), with its description whole, however long: Tess's
    /// loan-calculator (213 characters) reads "Loan calculator" on the card
    /// and on the friend's list, its ID unchanged.
    #[test]
    fn a_skill_switched_on_is_listed_under_its_readable_name() {
        let t = tempfile::tempdir().unwrap();
        let line = "Works out a monthly loan payment, total interest and total cost from an amount, a yearly rate and a number of years. If one of the three numbers is missing, asks the friend for it first. Shows the numbers it used.";
        let src = t.path().join("skills");
        let d = src.join("loan-calculator");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("SKILL.md"),
            format!("---\nname: loan-calculator\ndescription: {line}\n---\nAsk for the numbers.\n"),
        )
        .unwrap();
        let cdir = t.path().join("connector");
        std::fs::create_dir_all(&cdir).unwrap();
        let roots = [crate::owner_skills::Root {
            kind: crate::owner_skills::RootKind::OpenclawManaged,
            dir: src,
        }];
        crate::owner_skills::switch_on(&cdir, &roots, "research", "loan-calculator", None).unwrap();
        let mut c = config::ConnectorConfig::parse(
            "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:1\"\nconfig_path = \"/x/openclaw.json\"\n[[agents]]\nid = \"research\"\nskills = [{ id = \"general\", name = \"General\" }]\n",
        )
        .unwrap();
        assert!(owner_skills_at_start(&mut c, &cdir).is_some());
        let skills = &c.agents[0].skills;
        let k = skills.iter().find(|k| k.id == "loan-calculator").unwrap();
        assert_eq!(k.name.as_deref(), Some("Loan calculator"));
        assert_eq!(k.description.as_deref(), Some(line));
        assert_eq!(k.label().name, "Loan calculator");
        // A skill connector.toml lists keeps the name written there.
        assert_eq!(skills[0].label().name, "General");
    }

    /// #427: admission offers only skills the runtime loads for Modes 1
    /// and 2 and applies every loaded chat skill's policy to each task; a
    /// grant's non-`auto` policy on a chat skill is warned about.
    #[test]
    fn chat_offer_and_never_warnings_follow_the_loaded_skills() {
        let c = config::ConnectorConfig::parse(
            "[runtime]\nkind = \"fake\"\n[[agents]]\nid = \"research\"\nskills = [{ id = \"label\" }, { id = \"tone\" }, { id = \"pdf\" }]\n",
        )
        .unwrap();
        let a = &c.agents[0];
        let runs: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::from([(
            "research".to_owned(),
            BTreeMap::from([
                ("tone".to_owned(), vec!["chat".to_owned()]),
                ("pdf".to_owned(), vec!["mode3".to_owned()]),
            ]),
        )]);
        assert_eq!(
            chat_offer(a, Some(&runs)),
            BTreeSet::from(["tone".to_owned()])
        );
        assert_eq!(chat_offer(a, None).len(), 3);
        // What admission applies to every Mode 1 and 2 task: the chat
        // skills only; none for the fake runtime.
        assert_eq!(
            loaded_chat(a, Some(&runs)),
            BTreeSet::from(["tone".to_owned()])
        );
        assert!(loaded_chat(a, None).is_empty());
        let dev = |n: u8| batonly_core::crypto::DeviceKey::from_seed(&[n; 32]).device_id();
        let mut spec = config::GrantSpec::default();
        spec.skills
            .insert("tone".into(), batonly_core::grant::SkillPolicy::Never);
        spec.skills
            .insert("pdf".into(), batonly_core::grant::SkillPolicy::Never);
        let g = spec
            .to_grant(&config::GrantDraft {
                agents: &c.agents,
                offered_modes: &[Mode::BHosts],
                provider: dev(1),
                requester: dev(2),
                grant_id: crate::ids::new_id().parse().unwrap(),
                revision: 1,
                now: Timestamp::now(),
                starter_key_bound: false,
            })
            .unwrap();
        let w = chat_skill_policy_warnings(&[(dev(2), g.clone())], Some(&runs));
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("tone") && !w[0].contains("pdf"), "{w:?}");
        assert!(w[0].contains("applies to every task for that agent while the skill is loaded"));
        // #444: plain chat is named only where it is not refused anyway.
        assert!(!w[0].contains("plain questions"), "{w:?}");
        let mut open = g.clone();
        open.agents[0].plain_chat = Some(batonly_core::grant::SkillPolicy::Auto);
        let w = chat_skill_policy_warnings(&[(dev(2), open)], Some(&runs));
        assert!(
            w[0].contains("plain questions (tasks with no skill) included"),
            "{w:?}"
        );
        assert_eq!(chat_skill_policy_warnings(&[(dev(2), g)], None).len(), 0);
        // `ask` on a loaded skill: its own warning.
        let mut spec = config::GrantSpec::default();
        spec.skills
            .insert("tone".into(), batonly_core::grant::SkillPolicy::Ask);
        let g = spec
            .to_grant(&config::GrantDraft {
                agents: &c.agents,
                offered_modes: &[Mode::BHosts],
                provider: dev(1),
                requester: dev(2),
                grant_id: crate::ids::new_id().parse().unwrap(),
                revision: 1,
                now: Timestamp::now(),
                starter_key_bound: false,
            })
            .unwrap();
        let w = chat_skill_policy_warnings(&[(dev(2), g.clone())], Some(&runs));
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(
            w[0].contains("`ask`") && w[0].contains("waits for your approval"),
            "{w:?}"
        );
        assert!(!w[0].contains("plain"), "{w:?}");
        let mut open = g;
        open.agents[0].plain_chat = Some(batonly_core::grant::SkillPolicy::Auto);
        let w = chat_skill_policy_warnings(&[(dev(2), open)], Some(&runs));
        assert!(
            w[0].contains("plain questions (tasks with no skill) included")
                && w[0].contains("plain chat is `auto` but waits too"),
            "{w:?}"
        );
    }
}

/// 12e PR 3c: what the daemon offers for Mode 3, agent by agent.
#[cfg(test)]
mod mode3_offer_tests {
    use super::*;

    fn sandbox() -> batonly_core::mode3::CardSandbox {
        batonly_core::mode3::CardSandbox::from_card(&json!({
            "image": "ghcr.io/batonly/mode3-base@sha256:4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945",
            "size_mib": 1200,
            "platforms": ["linux/arm64"],
        }))
        .unwrap()
    }

    fn agents() -> Vec<AgentSpec> {
        config::ConnectorConfig::parse(
            "[runtime]\nkind = \"fake\"\n[[agents]]\nid = \"helper\"\nskills = [{ id = \"arxiv\" }, { id = \"tone\" }, { id = \"both\" }]\n[[agents]]\nid = \"plain\"\n",
        )
        .unwrap()
        .agents
    }

    /// An agent's offer has Mode 3, its sandbox and the template's skills
    /// only when the agent has a sandbox to offer; another agent of the
    /// same connector keeps the Mode 1/2 offer it always had.
    #[test]
    fn an_agents_offer_has_mode_3_only_with_its_sandbox() {
        let agents = agents();
        let runs: BTreeMap<String, BTreeMap<String, Vec<String>>> = [(
            "helper".to_owned(),
            [
                ("arxiv", vec!["mode3"]),
                ("tone", vec!["chat"]),
                ("both", vec!["chat", "mode3"]),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.into_iter().map(str::to_owned).collect()))
            .collect(),
        )]
        .into_iter()
        .collect();
        let offered = [Mode::APaysTokens, Mode::AHostsExecution];
        let caps = crate::policy::Mode1Caps::default();
        let sb = sandbox();
        let on = agent_offer(&agents[0], &offered, Some(&runs), caps, Some(&sb));
        assert_eq!(
            on.modes,
            BTreeSet::from([Mode::APaysTokens, Mode::AHostsExecution])
        );
        assert_eq!(on.mode3, Some(sb));
        assert_eq!(
            on.mode3_skills,
            BTreeSet::from(["arxiv".to_owned(), "both".to_owned()])
        );
        assert_eq!(
            on.skills,
            BTreeSet::from(["tone".to_owned(), "both".to_owned()])
        );
        // The same agent without a sandbox (no template, OpenClaw, …), and
        // the other agent: no Mode 3 anywhere in the offer.
        for off in [
            agent_offer(&agents[0], &offered, Some(&runs), caps, None),
            agent_offer(&agents[1], &offered, Some(&runs), caps, None),
        ] {
            assert_eq!(off.modes, BTreeSet::from([Mode::APaysTokens]));
            assert!(off.mode3.is_none() && off.mode3_skills.is_empty());
        }
        // A connector that does not offer Mode 3 at all: unchanged.
        let before = agent_offer(&agents[0], &[Mode::BHosts], Some(&runs), caps, None);
        assert_eq!(before.modes, BTreeSet::from([Mode::BHosts]));
        assert_eq!(before.skills, on.skills);
    }

    /// A grant that names mode 3 is issued only for agents Mode 3 is set
    /// up for; a grant without mode 3 is never held up.
    #[test]
    fn a_grant_with_mode_3_needs_every_agent_set_up() {
        let agents = agents();
        let dev = |n: u8| batonly_core::crypto::DeviceKey::from_seed(&[n; 32]).device_id();
        let grant = |modes: &[u64], only: &[&str]| {
            config::GrantSpec {
                modes: modes.to_vec(),
                agents: only.iter().map(|s| (*s).to_owned()).collect(),
                ..config::GrantSpec::default()
            }
            .to_grant(&config::GrantDraft {
                agents: &agents,
                offered_modes: &[Mode::APaysTokens, Mode::AHostsExecution],
                provider: dev(1),
                requester: dev(2),
                grant_id: crate::ids::new_id().parse().unwrap(),
                revision: 1,
                now: Timestamp::now(),
                starter_key_bound: false,
            })
            .unwrap()
        };
        let ready: BTreeMap<String, batonly_core::mode3::CardSandbox> =
            [("helper".to_owned(), sandbox())].into_iter().collect();
        let none = BTreeMap::new();
        assert_eq!(mode3_not_ready(&grant(&[2, 3], &["helper"]), &ready), None);
        assert_eq!(mode3_not_ready(&grant(&[3], &["helper"]), &ready), None);
        // Every agent (no --agent): `plain` has no Mode 3.
        let why = mode3_not_ready(&grant(&[2, 3], &[]), &ready).unwrap();
        assert!(
            why.contains("agent plain") && why.contains("--agent"),
            "{why}"
        );
        let why = mode3_not_ready(&grant(&[3], &["helper"]), &none).unwrap();
        assert!(
            why.contains("`batonly connector mode3 enable helper`"),
            "{why}"
        );
        // No mode 3 in the grant: nothing to check.
        assert_eq!(mode3_not_ready(&grant(&[2], &[]), &none), None);
        // #755: the own-device warning, only for mode 3 to a device not
        // held as own.
        let peer = dev(2);
        let w = mode3_own_device_warning(&peer, &grant(&[2, 3], &["helper"]), false).unwrap();
        assert!(w.contains("not marked as your own") && w.contains(&peer.to_string()));
        assert_eq!(
            mode3_own_device_warning(&peer, &grant(&[2, 3], &["helper"]), true),
            None
        );
        assert_eq!(
            mode3_own_device_warning(&peer, &grant(&[2], &[]), false),
            None
        );
    }

    /// A card with a Mode 3 sandbox has a fingerprint of its own, so
    /// enabling, changing or withdrawing Mode 3 re-sends the card at the
    /// next start; `own_device` is not part of it (it is tracked apart).
    #[test]
    fn the_card_fingerprint_follows_the_mode_3_sandbox() {
        use sha2::{Digest, Sha256};
        let card = |modes: Value| {
            json!({
                "skills": [{"id": "arxiv"}],
                "capabilities": {"extensions": [{
                    "uri": card::COMPUTE_EXTENSION,
                    "params": {"modes": modes, "skills": {"arxiv": {"runs_in": ["mode3"]}}},
                }]},
            })
        };
        let sb = serde_json::to_value(sandbox()).unwrap();
        let mut other = sb.clone();
        other["size_mib"] = json!(1300);
        let without = card_fingerprint(&card(json!([{"mode": 2}])));
        let with = card_fingerprint(&card(json!([{"mode": 2}, {"mode": 3, "sandbox": sb}])));
        let held = card_fingerprint(&card(
            json!([{"mode": 2}, {"mode": 3, "own_device": true, "sandbox": sb}]),
        ));
        let changed = card_fingerprint(&card(json!([{"mode": 2}, {"mode": 3, "sandbox": other}])));
        assert_ne!(without, with);
        assert_ne!(with, changed);
        assert_eq!(with, held);
        // Without Mode 3 the fingerprint is the one from before this
        // change, so no card is re-sent because of it.
        let old = json!([[{"id": "arxiv"}], {"arxiv": {"runs_in": ["mode3"]}}]).to_string();
        let hex = Sha256::digest(old.as_bytes())
            .iter()
            .fold(String::new(), |mut s, b| {
                use std::fmt::Write as _;
                let _ = write!(s, "{b:02x}");
                s
            });
        assert_eq!(without, hex);
        assert_eq!(
            card_fingerprint(&card(json!([{"mode": 1}, {"mode": 2}]))),
            hex
        );
    }
}

#[cfg(test)]
mod commands_alive_tests {
    use super::{COMMANDS_ALIVE, commands_alive, connector_dir};
    use batonly_core::types::Timestamp;

    /// A store that is busy for a moment (another connection holds its
    /// write lock) is waited for: a fresh mark still reads as alive, not
    /// as a connector that is starting.
    #[test]
    fn commands_alive_waits_for_a_busy_store() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(connector_dir(dir.path())).unwrap();
        let path = connector_dir(dir.path()).join("wire.sqlite");
        // A rollback-journal store, so an exclusive lock keeps readers out.
        let holder = rusqlite::Connection::open(&path).unwrap();
        holder
            .execute_batch(
                "PRAGMA journal_mode = DELETE;
                 CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
            )
            .unwrap();
        holder
            .execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)",
                [COMMANDS_ALIVE, &Timestamp::now().unix_millis().to_string()],
            )
            .unwrap();
        assert!(commands_alive(dir.path()), "a fresh mark, store not busy");
        holder.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let release = std::thread::spawn(move || {
            rx.recv().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(300));
            holder.execute_batch("COMMIT").unwrap();
        });
        tx.send(()).unwrap();
        assert!(
            commands_alive(dir.path()),
            "the busy store was not waited for"
        );
        release.join().unwrap();
    }
}

/// 12c 6a2 B5i (P3): no `per_requester` agent but copies in the store is a
/// refused start, with the stable code and the three ways out.
#[cfg(test)]
mod copies_remain_tests {
    use super::*;
    use crate::instances::store::{CarriedSkills, InstanceRecord, InstanceState, Payer};
    use crate::instances::{InstanceId, RequesterId};

    const SHARED: &str = r#"
relay = "ws://127.0.0.1:9/v1/ws"
[runtime]
kind = "openclaw"
gateway_url = "http://127.0.0.1:1"
config_path = "/nonexistent/openclaw.json"
[[agents]]
id = "research"
name = "Research assistant"
skills = [{ id = "summarise" }]
"#;

    fn put_copy(cdir: &Path, state: InstanceState) -> InstanceId {
        std::fs::create_dir_all(cdir).unwrap();
        let s = TaskStore::open(&cdir.join("tasks.sqlite")).unwrap();
        let now = Timestamp::now();
        let rq = RequesterId::mint();
        let dev: DeviceId = "_BgVrUQAQABSoFL7u3fE4uRoh1nd585rFQanIXZMFt4"
            .parse()
            .unwrap();
        s.insert_requester(&rq, &dev, now).unwrap();
        let mut rec = InstanceRecord::creating(
            InstanceId::mint(),
            rq,
            "research",
            "018f0000-0000-7000-8000-000000000001".parse().unwrap(),
            Payer::Provider,
            CarriedSkills::default(),
            now,
        );
        rec.state = state;
        rec.op = None;
        assert!(s.insert_instance(&rec).unwrap());
        rec.instance_id
    }

    #[test]
    fn a_store_with_a_copy_refuses_a_shared_config_with_the_three_ways_out() {
        let d = tempfile::tempdir().unwrap();
        let cdir = d.path().join("connector");
        let id = put_copy(&cdir, InstanceState::Retained);
        let cfg = ConnectorConfig::parse(SHARED).unwrap();
        let e = check_copies_remain(&cfg, &cdir).unwrap_err();
        assert!(e.contains(PER_REQUESTER_COPIES_REMAIN_CODE), "{e}");
        assert!(e.contains("1 retained"), "{e}");
        for way in ["revoke", "retention", "instance purge"] {
            assert!(e.contains(way), "{way}: {e}");
        }
        // Nothing of the copy itself.
        assert!(!e.contains(id.as_str()), "{e}");
        assert!(!e.contains(cdir.to_str().unwrap()), "{e}");
    }

    #[test]
    fn every_unpurged_state_counts_and_a_purged_one_does_not() {
        for state in [
            InstanceState::Creating,
            InstanceState::Purging,
            InstanceState::Ready,
            InstanceState::Suspended,
            InstanceState::Held,
            InstanceState::Retained,
            InstanceState::Failed,
        ] {
            let d = tempfile::tempdir().unwrap();
            let cdir = d.path().join("connector");
            put_copy(&cdir, state);
            let cfg = ConnectorConfig::parse(SHARED).unwrap();
            let e = check_copies_remain(&cfg, &cdir).unwrap_err();
            assert!(e.contains(&format!("1 {}", state.as_str())), "{e}");
        }
        // No store, an empty store, and a config that still has a
        // per_requester agent (the other refusals own that) pass.
        let d = tempfile::tempdir().unwrap();
        let cdir = d.path().join("connector");
        let cfg = ConnectorConfig::parse(SHARED).unwrap();
        check_copies_remain(&cfg, &cdir).unwrap();
        drop(TaskStore::open(&{
            std::fs::create_dir_all(&cdir).unwrap();
            cdir.join("tasks.sqlite")
        }));
        check_copies_remain(&cfg, &cdir).unwrap();
        put_copy(&cdir, InstanceState::Ready);
        // `per_requester` is refused on Windows until #668, so the config that
        // still has such an agent can only be built elsewhere.
        #[cfg(unix)]
        {
            let per = ConnectorConfig::parse(
                &SHARED
                    .replace(
                        "id = \"research\"\n",
                        "id = \"research\"\nisolation = \"per_requester\"\n",
                    )
                    .replace(
                        "config_path = \"/nonexistent/openclaw.json\"\n",
                        "config_path = \"/nonexistent/openclaw.json\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\nbase_url = \"https://models.example/v1\"\napi_key_env = \"OPENROUTER_API_KEY\"\n",
                    ),
            )
            .unwrap();
            check_copies_remain(&per, &cdir).unwrap();
        }
    }

    /// The start itself: `connector run` stops with the refusal before the
    /// runtime is touched (the OpenClaw config named above does not exist).
    #[tokio::test]
    async fn connector_run_refuses_before_it_touches_the_runtime() {
        let d = tempfile::tempdir().unwrap();
        put_copy(&connector_dir(d.path()), InstanceState::Ready);
        let cfg = d.path().join("connector.toml");
        std::fs::write(&cfg, SHARED).unwrap();
        // The Beta Terms were accepted (C79), so the start gets that far.
        let t = tempfile::tempdir().unwrap();
        crate::terms::save_in(t.path(), 1).unwrap();
        let e = run_from_config_in(d.path(), Some(&cfg), None, &[t.path().to_path_buf()])
            .await
            .unwrap_err();
        assert!(e.contains(PER_REQUESTER_COPIES_REMAIN_CODE), "{e}");
    }
}

#[cfg(test)]
mod pairing_at_commit_tests {
    use super::pairing_unchanged;
    use batonly_core::types::Timestamp;

    /// #597 (review S-12): a refused commit drops the envelope only when the
    /// peer is gone; a peer still paired gets it again.
    #[test]
    fn a_refused_commit_of_a_peer_still_paired_is_not_acked() {
        use super::{ReceiveOutcome, refused_at_commit};
        assert_eq!(refused_at_commit(true), ReceiveOutcome::StoreFailed);
        assert!(matches!(
            refused_at_commit(false),
            ReceiveOutcome::Dropped(_)
        ));
    }

    /// #597 (review S-11): an envelope opened under one pairing is committed
    /// only under that same pairing: a replacement pin has another
    /// `paired_at`, and a peer that is gone is refused.
    #[test]
    fn a_replacement_pairing_is_not_the_pairing_the_envelope_was_opened_under() {
        let (a, b) = (
            Timestamp::from_unix_millis(10),
            Timestamp::from_unix_millis(20),
        );
        assert!(pairing_unchanged(Some(a), Some(a)));
        assert!(!pairing_unchanged(Some(a), Some(b)), "a replacement");
        assert!(!pairing_unchanged(Some(a), None), "unpaired meanwhile");
        assert!(!pairing_unchanged(None, Some(a)), "not paired at the open");
        assert!(!pairing_unchanged(None::<u8>, None));
    }
}

/// #1342: the release and trust check, every gateway start and the Mode 3
/// host use one Hermes file, resolved once.
#[cfg(all(test, unix))]
mod one_hermes_program_tests {
    use super::ConnectorConfig;
    use crate::runtime::hermes::supervisor::{hermes_program, resolve_bin};

    #[test]
    fn the_check_the_gateway_and_mode3_use_one_file() {
        let d = tempfile::tempdir().unwrap();
        let real = d.path().join("venv").join("bin").join("hermes");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, "#!/bin/sh\n").unwrap();
        let link = d.path().join("local-bin").join("hermes");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let cfg = ConnectorConfig::parse(&format!(
            "[runtime]\nkind = \"hermes\"\nhermes_bin = {:?}\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\nbase_url = \"https://models.example/v1\"\napi_key_env = \"OPENROUTER_API_KEY\"\n[[agents]]\nid = \"research\"\n",
            link.display().to_string()
        ))
        .unwrap();
        // What `HermesSetup::check_release` resolves; its `ReleaseCheck::bin`
        // is what every gateway start runs (config.rs).
        let checked = hermes_program(Some(&link)).unwrap();
        assert_eq!(checked, std::fs::canonicalize(&real).unwrap());
        let config_rs = include_str!("config.rs");
        assert!(
            config_rs.contains("supervisor::hermes_program(self.hermes_bin)"),
            "check_release resolves through hermes_program"
        );
        // The Mode 3 host gets the same file, and resolving it again per
        // attempt (mode3/host.rs) gives the same file.
        let mode3 = super::mode3_hermes_bin(&cfg);
        assert_eq!(mode3, checked);
        assert_eq!(resolve_bin(&mode3).unwrap(), checked);
    }
}

#[cfg(test)]
mod copies_start_record_tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;

    fn rec(at: i64, ready: Option<bool>) -> String {
        let mut v = json!({"since": at - 30_000, "at": at});
        if let Some(r) = ready {
            v["openclaw_ready"] = json!(r);
        }
        v.to_string()
    }

    /// Item 963: the doctor trusts the copies' start record only while it
    /// is fresh and says OpenClaw is not ready; everything else is no.
    #[test]
    fn a_fresh_record_of_a_start_waiting_for_openclaw_is_trusted_and_nothing_else() {
        let wait = |r: &str| copies_wait_for_openclaw_in(Some(r), NOW);
        // Fresh, OpenClaw not ready: the copies wait for it.
        assert!(wait(&rec(NOW - 1_000, Some(false))));
        // Just inside the slowest pace and its margin.
        let edge =
            i64::try_from((COPIES_START_EVERY + COPIES_START_STALE_MARGIN).as_millis()).unwrap();
        assert!(wait(&rec(NOW - edge, Some(false))));
        // Stale: the connector that wrote it is gone or stuck.
        assert!(!wait(&rec(NOW - edge - 1, Some(false))));
        // From the future (a clock stepped back): not trusted.
        assert!(!wait(&rec(NOW + 1_000, Some(false))));
        // OpenClaw ready, or a runtime with no such state: another cause.
        assert!(!wait(&rec(NOW - 1_000, Some(true))));
        assert!(!wait(&rec(NOW - 1_000, None)));
        // No record, or a damaged one.
        assert!(!copies_wait_for_openclaw_in(None, NOW));
        assert!(!wait("nope"));
        assert!(!wait(r#"{"since": 1}"#));
        assert!(!wait(r#"{"at": "soon", "openclaw_ready": false}"#));
    }

    /// The record is written in the shape the reader takes.
    #[test]
    fn the_written_record_is_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let cdir = connector_dir(dir.path());
        std::fs::create_dir_all(&cdir).unwrap();
        let wire = WireStore::open(&cdir.join("wire.sqlite")).unwrap();
        assert!(!copies_wait_for_openclaw(dir.path()));
        note_copies_start_failed(&wire, Timestamp::now(), Some(false));
        assert!(copies_wait_for_openclaw(dir.path()));
        note_copies_start_failed(&wire, Timestamp::now(), Some(true));
        assert!(!copies_wait_for_openclaw(dir.path()));
        note_copies_start_failed(&wire, Timestamp::now(), Some(false));
        wire.delete_meta(COPIES_START).unwrap();
        assert!(!copies_wait_for_openclaw(dir.path()));
    }
}

#[cfg(test)]
mod card_sentence_tests {
    use super::*;

    /// C18: the sentence record reads each card's sentence and the
    /// `card_revision` off the Agent Card that goes out; an agent not offered
    /// as cards has none.
    #[test]
    fn the_sentences_of_a_sent_card_are_read_for_the_record() {
        let sentence = json!([{"text": "Plan "}, {"gap": "what"}]);
        let card = json!({"capabilities": {"extensions": [{"uri": card::COMPUTE_EXTENSION, "params": {
            "card_revision": 7,
            "cards": {"lookups": false},
            "skills": {"trip": {"card": {"sentence": sentence, "files": false}}, "other": {"runs_in": ["chat"]}}
        }}]}});
        let s: crate::cards::Sentence = serde_json::from_value(sentence).unwrap();
        assert_eq!(
            card_sentences("shared", &card),
            vec![("shared/trip".to_owned(), 7, s.fingerprint())]
        );
        let plain = json!({"capabilities": {"extensions": [{"uri": card::COMPUTE_EXTENSION, "params": {"card_revision": 7}}]}});
        assert_eq!(card_sentences("shared", &plain), Vec::new());
    }
}
