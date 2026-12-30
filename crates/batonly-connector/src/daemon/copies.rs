//! Per-requester copies wired into the daemon (#425, 12c PR 6a;
//! [instances.md]), behind the per-agent opt-in
//! `[[agents]] isolation = "per_requester"`. An agent left `shared` (the
//! default) is served exactly as before: nothing here runs for it.
//!
//! For a `per_requester` agent:
//! - **Construction** ([`CopiesSetup`]): the [`InstanceManager`] over the
//!   runtime's [`InstanceRuntime`], with the daemon's `grant_ops`, the
//!   `[instances]` settings, a host backed by the task store
//!   ([`StoreHost`]: grant liveness, open tasks by copy, free disk) and an
//!   event sink that logs ([`LogSink`]; the control API transport is
//!   #387/12b).
//! - **Start:** the start sweep (§ 4.9, residuals included) and the
//!   runtime's own start for every recorded copy ([`CopyRouter::start`])
//!   run before anything is served; then the sweep runs every 10 minutes
//!   and right after every grant end, unpair and failed create.
//! - **Grants** ([`Copies::publish`]): in `publish_grant`, under
//!   `grant_ops`: the policy hook, the requester minted or looked up, the
//!   copy created or reattached (a Mode-3-only grant makes none); a failure
//!   fails the grant with its § 9 code. Before 6b a copy has the one payer
//!   the connector serves, and a grant allowing Modes 1 and 2 is refused
//!   `mixed_payer`.
//! - **Grant ends:** a revoke or expiry is found by the sweep (grant
//!   liveness); a rotation holds every copy of the requester in one
//!   transaction ([`Copies::hold`]), its confirm moves them to the
//!   re-issued grant, a decline or unpair purges them.
//! - **Tasks** ([`CopiesGate`], [`CopyAdapter`]): rule 4b, contexts keyed
//!   by copy, and every runtime call of a task routed to its copy by the
//!   runtime context it was minted in.
//!
//! [instances.md]: ../../../../docs/protocol/instances.md

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use batonly_core::a2a::{TaskSidecar, TaskState};
use batonly_core::grant::{Grant, GrantStatus};
use batonly_core::protocol::TaskReason;
use batonly_core::types::{DeviceId, Mode, Timestamp, Uuid7};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::clock::Clock;
use crate::instances::StoreTx;
use crate::instances::{
    CarriedSkills, EventSink, Failure, FailureCode, GrantLiveness, GrantOps, GrantUnknown,
    HeldUndo, InstanceError, InstanceEvent, InstanceHost, InstanceId, InstanceManager,
    InstanceRecord, InstanceRuntime, InstanceSettings, InstanceState, Namespace, NoPolicy, Payer,
    PolicyBound, PolicyRefusal, RequesterId, SweepReport, needs_copy,
};
use crate::orchestrator::{CopyGate, CopyStart, HoldScope};
use crate::runtime::{
    AdapterCapabilities, AdapterError, CancelOutcome, FileLimits, Readiness, RuntimeAdapter,
    RuntimeHandle, RuntimeInfo, RuntimeSubmission, RuntimeUpdate, SessionRecovery, TaskPresence,
};
use crate::store::{TaskRecord, TaskStore};

/// How long between sweeps (§ 4.9: every 10 minutes).
pub const SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(600);

/// How often the copies' runtime is ticked ([`CopyRouter::tick`]).
pub const TICK_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// The approved skills a copy carries for a grant (#427, § 2.4).
pub type SkillsFor = Arc<dyn Fn(&str, &Grant) -> CarriedSkills + Send + Sync>;

/// What the daemon needs to serve per-requester copies
/// ([`super::DaemonOptions::copies`]).
pub struct CopiesSetup {
    /// The agents served with a copy per requester.
    pub agents: BTreeSet<String>,
    /// `[instances]`.
    pub settings: InstanceSettings,
    /// The runtime's copy operations.
    pub runtime: Arc<dyn InstanceRuntime>,
    /// The runtime's task path for copies.
    pub router: Arc<dyn CopyRouter>,
    /// Where copies live on disk.
    pub namespace: Namespace,
    /// The policy hook (§ 11): [`NoPolicy`] in the open connector.
    pub policy: Arc<dyn PolicyBound>,
    /// The skills a copy carries for a grant (default: none).
    pub skills: SkillsFor,
    /// The runtime's name, for the start's log line (`openclaw`).
    pub runtime_label: &'static str,
    /// Tests: this many requester ends (unpair, decline) fail as a store
    /// error would, before anything is written.
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub fail_ends: u32,
    /// Tests: run when an injected end failure fires, as another process
    /// would act while the end runs (a pairing made meanwhile).
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub on_end_failure: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Tests: this many attempts to hold a requester's copies for a key
    /// rotation fail as a moved generation would ([`InstanceError::Stale`]),
    /// before anything is written.
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub fail_holds: u32,
    /// Tests: this many attempts to mark a copy the runtime could not take
    /// in again as failed fail as a store write error would.
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub fail_marks: u32,
    /// How long a grant waits before each new try of a copy whose create
    /// failed for a cause that may pass (a runtime write or read-back, such
    /// as another copy's purge in flight): [`CREATE_RETRY_WAITS`] by default.
    pub create_retry_waits: Vec<std::time::Duration>,
}

/// The waits before a grant tries a failed create again (item 963
/// follow-up): twice, after 5 s and after 10 s more.
pub const CREATE_RETRY_WAITS: [std::time::Duration; 2] = [
    std::time::Duration::from_secs(5),
    std::time::Duration::from_secs(10),
];

impl std::fmt::Debug for CopiesSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CopiesSetup")
            .field("agents", &self.agents)
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl CopiesSetup {
    /// `agents` served by `runtime` and `router`, with copies under
    /// `namespace`, the default settings, [`NoPolicy`] and no skills.
    #[must_use]
    pub fn new(
        agents: impl IntoIterator<Item = String>,
        runtime: Arc<dyn InstanceRuntime>,
        router: Arc<dyn CopyRouter>,
        namespace: Namespace,
    ) -> Self {
        Self {
            agents: agents.into_iter().collect(),
            settings: InstanceSettings::default(),
            runtime,
            router,
            namespace,
            policy: Arc::new(NoPolicy),
            skills: Arc::new(|_: &str, _: &Grant| CarriedSkills::default()),
            runtime_label: "",
            #[cfg(any(test, feature = "test-util"))]
            fail_ends: 0,
            #[cfg(any(test, feature = "test-util"))]
            on_end_failure: None,
            #[cfg(any(test, feature = "test-util"))]
            fail_holds: 0,
            #[cfg(any(test, feature = "test-util"))]
            fail_marks: 0,
            create_retry_waits: CREATE_RETRY_WAITS.to_vec(),
        }
    }
}

/// Whether a copy's runtime can run a task's turn now (rule 4b).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnGate {
    /// Yes.
    Go,
    /// Not yet: the task waits in `SUBMITTED`.
    Wait {
        /// `waiting_on` (`runtime_starting`, `runtime_busy`,
        /// `skill_update`).
        waiting_on: &'static str,
        /// `waiting_until`, where known.
        until: Option<Timestamp>,
    },
    /// Never: the task fails `runtime_unavailable`, resubmittable.
    Fail(String),
}

/// What the connector's record expects of one copy at the runtime's start
/// ([`CopyRouter::start`]).
#[derive(Debug, Clone)]
pub struct CopyExpect {
    /// The copy's record.
    pub record: InstanceRecord,
    /// Whether the runtime has the copy's peer (token) now: only a `ready`
    /// copy. The others are carried so each runtime's config and
    /// registrations stay whole (a kept, held, suspended or failed copy
    /// still has its entry), but they get no task.
    pub peer_present: bool,
}

/// What a runtime's start did for each copy ([`CopyRouter::start`]).
#[derive(Debug, Default)]
#[must_use]
pub struct StartReport {
    /// The copies the runtime could not take in again, each with why (a
    /// router must never put a secret in the reason: it goes to B's log): only
    /// that copy stops serving (it is failed through the manager); the rest
    /// of the start goes on.
    pub failed: Vec<(InstanceId, String)>,
}

/// Whether a copy may serve a result right now: it is `ready`, its
/// requester has no key rotation pending and is still mapped. A store
/// error is `false` (fail closed). Read from the store on each call.
pub type ServingProbe = Arc<dyn Fn(&InstanceId) -> bool + Send + Sync>;

/// [`ServingProbe`] over the task store: the copy's generation while it may
/// serve (state `ready`, its requester with no key rotation pending and a
/// current device), else `None`; a store error is `None` (fail closed).
fn serving_generation(store: &TaskStore, id: &InstanceId) -> Option<u64> {
    let Ok(Some(rec)) = store.instance(id) else {
        return None;
    };
    (rec.state == InstanceState::Ready
        && matches!(store.rotation_until(&rec.requester_id), Ok(None))
        && store
            .requester_devices(&rec.requester_id)
            .is_ok_and(|d| d.iter().any(|(_, _, until)| until.is_none())))
    .then_some(rec.generation)
}

fn copy_serving(store: &TaskStore, id: &InstanceId) -> bool {
    serving_generation(store, id).is_some()
}

/// The copy that minted a runtime context: `Ok(None)` for a context no copy
/// minted, `Err` when the lookup failed (a store error). A copy's adapter
/// refuses a submission naming a context another copy minted.
pub type ContextOwner = Arc<dyn Fn(&str) -> Result<Option<InstanceId>, String> + Send + Sync>;

/// A runtime's task path for its copies (OpenClaw, Hermes, the fake).
#[async_trait]
pub trait CopyRouter: Send + Sync {
    /// At start, after the start sweep and before anything is served: take
    /// **every recorded (unpurged) copy** into the runtime again, each with
    /// what its record expects ([`CopyExpect`]). OpenClaw: one
    /// `OpenClawInstances::sync_all` for every copy (never a per-copy create
    /// or adopt: a single-copy write is checked against the whole template;
    /// a kept copy's entry is in OpenClaw's config, so leaving it out would
    /// fail the whole sync); Hermes: `register_profile` for each copy that
    /// has a home. Only `ready` copies get tasks.
    ///
    /// # Errors
    ///
    /// The whole start failed; the connector doesn't serve then (it is
    /// tried again). A single copy that fails goes into
    /// [`StartReport::failed`] instead: only that copy stops serving.
    async fn start(&self, copies: &[CopyExpect]) -> Result<StartReport, String> {
        let _ = copies;
        Ok(StartReport::default())
    }

    /// At start, before [`Self::start`], for a copy whose carried skill set
    /// differs from what today's approvals and its grant allow (a skill B
    /// withdrew, or a file that changed; § 2.4): make the runtime carry
    /// exactly `skills` in that copy. A skill that can no longer be carried
    /// is removed, not a failure. A router must not put a secret in an
    /// error: it goes to B's log, and the copy is failed (a `ready` one) or
    /// left unsynced (any other: it cannot become `ready` until a start
    /// takes it in). The default does nothing (a runtime that converges the
    /// set in [`Self::start`] itself, as OpenClaw's `sync_all` does).
    ///
    /// # Errors
    ///
    /// The runtime could not carry the set.
    async fn sync_skills(
        &self,
        rec: &InstanceRecord,
        skills: &CarriedSkills,
    ) -> Result<(), String> {
        let _ = (rec, skills);
        Ok(())
    }

    /// Handed to the router once, before [`Self::start`]: the check each
    /// adapter makes before it serves a result (early exit; the commit gate
    /// is the authoritative check, 12c PR 6a2 B1b).
    fn set_probe(&self, probe: ServingProbe) {
        let _ = probe;
    }

    /// Handed to the router once, with [`Self::set_probe`]: which copy
    /// minted a runtime context (the task store's own lookup), so an
    /// adapter can refuse a submission naming another copy's context.
    fn set_contexts(&self, contexts: ContextOwner) {
        let _ = contexts;
    }

    /// Before a task's turn in `rec` (a ready copy): can it run now?
    /// Called again for the same task until it starts (Hermes: the same
    /// task ID at each poll of a starting gateway).
    async fn before_turn(&self, rec: &InstanceRecord, task_id: &str) -> TurnGate {
        let _ = (rec, task_id);
        TurnGate::Go
    }

    /// The task's turn is about to start in `rec`: the copy's proxy
    /// profile is enabled (§ 5.3). Called once the gate said go, under the
    /// copies' profile lock, **once per task** (idempotent: a second
    /// `prepare` of the same task, a task that stays `SUBMITTED` and is
    /// tried again at each tick, does not call it again). **Lock order:** it
    /// must never take `grant_ops` or an instance's lock (a lifecycle call
    /// holding those may wait on the task path).
    ///
    /// # Errors
    ///
    /// The turn can't start (no gateway, the proxy refused the profile): the
    /// task fails `runtime_unavailable` (resubmittable) and is not counted
    /// as started; nothing is left to end.
    async fn turn_started(&self, rec: &InstanceRecord, task_id: &str) -> Result<(), String> {
        let _ = (rec, task_id);
        Ok(())
    }

    /// The task ended; `last`: it was the copy's last open task, and the
    /// copy's proxy profile is disabled. As [`Self::turn_started`], it must
    /// never take `grant_ops` or an instance's lock. Also what gives back a
    /// task that was started and then ended (cancelled, expired) while still
    /// `SUBMITTED`.
    async fn turn_ended(&self, instance: &InstanceId, task_id: &str, last: bool) {
        let _ = (instance, task_id, last);
    }

    /// A task that was told to wait ([`TurnGate::Wait`]) and will never run
    /// (it ended, was cancelled or expired, or failed while waiting): give
    /// back what the wait reserved (Hermes: its place on a starting
    /// gateway). Unknown tasks are ignored.
    async fn waiter_gone(&self, task_id: &str) {
        let _ = task_id;
    }

    /// The daemon's tick (about every minute): idle stops, restarts and the
    /// like.
    async fn tick(&self) {}

    /// What the runtime says of itself for B's doctor (`instance list`'s
    /// `runtime`), as JSON with a `runtime` name, or `None` for a router
    /// with nothing to say. **Counts, flags and limits only**: never a
    /// copy's content, a token or a path (12c 6a2 B5i). OpenClaw:
    /// `serving` (the copies are synced) and `dead_end_verified` (`rh-none`
    /// is as the connector wrote it); Hermes: `running`, `max_running`,
    /// `available_memory_mb`, `min_free_memory_mb`.
    async fn runtime_status(&self) -> Option<Value> {
        None
    }

    /// Copies the runtime itself found different from what the connector
    /// wrote and stopped serving (OpenClaw: a live check that found one
    /// copy's entry, provider, binding or peer changed), which the manager
    /// has not recorded yet, each with the names of the fields (never a
    /// value). A look does **not drain** the list: a router that keeps it
    /// must implement [`Self::failure_handled`], which removes an entry, and
    /// must leave out a copy the runtime no longer holds as failed. The
    /// daemon's tick fails each through the manager, so its sessions end and
    /// it is `failed` in the store (with `instance retry` as the way back);
    /// the rest of the copies keep serving.
    fn pending_failures(&self) -> Vec<(InstanceId, String)> {
        Vec::new()
    }

    /// The tick dealt with a copy [`Self::pending_failures`] named: the manager
    /// recorded its failure, or it needs none (it is failed, purged or
    /// gone). Until then a router keeps naming it (a store error, or a copy
    /// that is held or draining at that moment, must not make the manager
    /// forget a copy the runtime stopped serving).
    fn failure_handled(&self, instance: &InstanceId) {
        let _ = instance;
    }

    /// How the manager records the copy [`Self::pending_failures`] named
    /// (`fields` is what it gave): the default is a runtime config that
    /// differs (`runtime_verify_failed`, `config_mismatch`, the field
    /// names); a router with other causes (Hermes: a gateway that would not
    /// start, a `SOUL.md` changed outside) says which. Never a value.
    /// `None`: nothing to record (a router that answers from what its
    /// [`Self::pending_failures`] read, as Hermes' does, gives `None` only
    /// for a copy it did not name); the tick then skips the copy, and the
    /// router leaves it out of its next look once the cause is gone.
    fn failure_for(&self, instance: &InstanceId, fields: &str) -> Option<Failure> {
        let _ = instance;
        Some(Failure {
            code: FailureCode::RuntimeVerifyFailed,
            params: serde_json::Map::from_iter([
                ("detail_code".to_owned(), json!("config_mismatch")),
                ("fields".to_owned(), json!(fields)),
            ]),
        })
    }

    /// The connector is stopping: stop whatever the router runs (every
    /// copy's gateway).
    async fn shutdown(&self) {}

    /// The adapter that runs turns in `instance`. `None`: the copy isn't
    /// served by this runtime (its calls are refused).
    ///
    /// **OpenClaw (the #683 rule, per session):** the copy's adapter holds
    /// every `COMPLETED` or `INPUT_REQUIRED` result in its `status` (reports
    /// it still working) until `OpenClawInstances::check_session(copy,
    /// session key)` has succeeded for that result's session: per session
    /// key, before every result of it (a copy gets a new session per
    /// context, and provider and tools are per session), never once per
    /// copy. "Not yet" (`Ok(false)`) is held for at most 60 s or the task's
    /// remaining wall clock, whichever is smaller; past it, and on any
    /// mismatch (`Err`), the result is refused: the task fails without it,
    /// as the legacy path's refusal does. Nothing is ever delivered
    /// unchecked. It is the shared adapter's #722 gate (`first_read_gate`:
    /// every status, result and file-turn end of a session waits on it,
    /// followed turns use the handle's own session key, reads queue on the
    /// live-check lock, the pending read is dropped when the task ends, and
    /// past the bound the turn is stopped before it fails), with
    /// `check_session` as the read, and run for every result rather than
    /// once per session.
    fn adapter(&self, instance: &InstanceId) -> Option<Arc<dyn RuntimeAdapter>>;
}

/// The fake runtime's router (tests, and the fake runtime): every copy's
/// turns go to one adapter, the submission naming the copy as its agent.
/// A test can make the gate wait or fail, and see the calls.
pub struct FakeCopyRouter {
    adapter: Arc<dyn RuntimeAdapter>,
    gate: Mutex<Option<TurnGate>>,
    log: Mutex<Vec<String>>,
    /// What the last `start` was given, per copy: `(copy, peer present)`.
    started_with: Mutex<Vec<(InstanceId, bool)>>,
    /// Copies the next `start`s report failed.
    fail_start_for: Mutex<Vec<InstanceId>>,
    /// The whole next `start` fails with this.
    fail_start: Mutex<Option<String>>,
    /// The next `turn_started` calls fail, this many.
    fail_turn_starts: std::sync::atomic::AtomicU32,
    /// Open turns per copy as a real router counts them: one per
    /// `turn_started` call, one less per `turn_ended` call.
    opens: Mutex<HashMap<InstanceId, i64>>,
    /// `turn_started` calls that reached the router, per task.
    turn_starts: Mutex<HashMap<String, u32>>,
    waiters_gone: Mutex<Vec<String>>,
    ticks: std::sync::atomic::AtomicU32,
    shut_down: std::sync::atomic::AtomicBool,
    probe: std::sync::OnceLock<ServingProbe>,
    /// The skill sets `sync_skills` was asked to carry: `(copy, skill names)`.
    skill_syncs: Mutex<Vec<(InstanceId, Vec<String>)>>,
    /// Copies whose `sync_skills` fails.
    fail_skill_sync_for: Mutex<Vec<InstanceId>>,
    /// What [`CopyRouter::pending_failures`] hands over next.
    runtime_failures: Mutex<Vec<(InstanceId, String)>>,
    /// Every `start` fails with this until it is cleared.
    failing_start: Mutex<Option<String>>,
    /// What [`CopyRouter::runtime_status`] reports.
    status: Mutex<Option<Value>>,
}

impl std::fmt::Debug for FakeCopyRouter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeCopyRouter").finish_non_exhaustive()
    }
}

impl FakeCopyRouter {
    /// Turns go to `adapter`.
    #[must_use]
    pub fn new(adapter: Arc<dyn RuntimeAdapter>) -> Self {
        Self {
            adapter,
            gate: Mutex::new(None),
            log: Mutex::new(Vec::new()),
            started_with: Mutex::new(Vec::new()),
            fail_start_for: Mutex::new(Vec::new()),
            fail_start: Mutex::new(None),
            fail_turn_starts: std::sync::atomic::AtomicU32::new(0),
            opens: Mutex::new(HashMap::new()),
            turn_starts: Mutex::new(HashMap::new()),
            waiters_gone: Mutex::new(Vec::new()),
            ticks: std::sync::atomic::AtomicU32::new(0),
            shut_down: std::sync::atomic::AtomicBool::new(false),
            probe: std::sync::OnceLock::new(),
            skill_syncs: Mutex::new(Vec::new()),
            fail_skill_sync_for: Mutex::new(Vec::new()),
            runtime_failures: Mutex::new(Vec::new()),
            failing_start: Mutex::new(None),
            status: Mutex::new(None),
        }
    }

    /// Every `start` fails with `why` until this is called with `None`
    /// (a runtime that is not ready yet).
    pub fn keep_failing_start(&self, why: Option<&str>) {
        *lock(&self.failing_start) = why.map(str::to_owned);
    }

    /// What `runtime_status` reports from now on.
    pub fn set_runtime_status(&self, status: Option<Value>) {
        *lock(&self.status) = status;
    }

    /// The runtime "found" copy `id` changed: the next
    /// [`CopyRouter::pending_failures`] hands it over.
    pub fn mismatch_found(&self, id: &InstanceId, fields: &str) {
        let mut q = lock(&self.runtime_failures);
        // A set, as the real router keeps it: one entry per copy.
        q.retain(|(i, _)| i != id);
        q.push((id.clone(), fields.to_owned()));
    }

    /// The copies the runtime still names to the tick (not yet handled).
    #[must_use]
    pub fn failures_pending(&self) -> Vec<InstanceId> {
        lock(&self.runtime_failures)
            .iter()
            .map(|(i, _)| i.clone())
            .collect()
    }

    /// The skill sets [`CopyRouter::sync_skills`] was asked to carry.
    #[must_use]
    pub fn skill_syncs(&self) -> Vec<(InstanceId, Vec<String>)> {
        lock(&self.skill_syncs).clone()
    }

    /// The next `sync_skills` calls for these copies fail.
    pub fn fail_skill_sync_of(&self, ids: Vec<InstanceId>) {
        *lock(&self.fail_skill_sync_for) = ids;
    }

    /// What [`CopyRouter::before_turn`] answers (`None`: go).
    pub fn set_gate(&self, gate: Option<TurnGate>) {
        *lock(&self.gate) = gate;
    }

    /// The profile calls so far: `enable <copy>` at a turn's start,
    /// `disable <copy>` at its last task's end.
    #[must_use]
    pub fn profile_calls(&self) -> Vec<String> {
        lock(&self.log).clone()
    }

    /// The copies the latest `start` was given, each with whether its peer
    /// is expected present.
    #[must_use]
    pub fn started_with(&self) -> Vec<(InstanceId, bool)> {
        lock(&self.started_with).clone()
    }

    /// The next `start`s report these copies failed.
    pub fn fail_start_of(&self, ids: Vec<InstanceId>) {
        *lock(&self.fail_start_for) = ids;
    }

    /// The next `start` fails as a whole with `why` (once).
    pub fn fail_whole_start(&self, why: &str) {
        *lock(&self.fail_start) = Some(why.to_owned());
    }

    /// The next `n` `turn_started` calls fail.
    pub fn fail_turn_starts(&self, n: u32) {
        self.fail_turn_starts
            .store(n, std::sync::atomic::Ordering::SeqCst);
    }

    /// Open turns of `copy` as a real router counts them (Hermes: the
    /// gateway's open-task count; zero lets it idle-stop).
    #[must_use]
    pub fn open_turns(&self, copy: &InstanceId) -> i64 {
        lock(&self.opens).get(copy).copied().unwrap_or(0)
    }

    /// How often `turn_started` reached the router for `task`.
    #[must_use]
    pub fn turn_starts_of(&self, task: &str) -> u32 {
        lock(&self.turn_starts).get(task).copied().unwrap_or(0)
    }

    /// The tasks `waiter_gone` was called for.
    #[must_use]
    pub fn waiters_gone(&self) -> Vec<String> {
        lock(&self.waiters_gone).clone()
    }

    /// How often the daemon ticked the router.
    #[must_use]
    pub fn ticks(&self) -> u32 {
        self.ticks.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether the router was shut down.
    #[must_use]
    pub fn shut_down(&self) -> bool {
        self.shut_down.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// What the connector's [`ServingProbe`] says of `copy` now (`None`
    /// before the router was handed one).
    #[must_use]
    pub fn serving(&self, copy: &InstanceId) -> Option<bool> {
        self.probe.get().map(|p| p(copy))
    }
}

#[async_trait]
impl CopyRouter for FakeCopyRouter {
    fn pending_failures(&self) -> Vec<(InstanceId, String)> {
        // Not drained: an entry stays until the tick says it dealt with it.
        lock(&self.runtime_failures).clone()
    }

    fn failure_handled(&self, instance: &InstanceId) {
        lock(&self.runtime_failures).retain(|(i, _)| i != instance);
    }

    async fn runtime_status(&self) -> Option<Value> {
        lock(&self.status).clone()
    }

    async fn start(&self, copies: &[CopyExpect]) -> Result<StartReport, String> {
        if let Some(why) = lock(&self.fail_start).take() {
            return Err(why);
        }
        if let Some(why) = lock(&self.failing_start).clone() {
            return Err(why);
        }
        *lock(&self.started_with) = copies
            .iter()
            .map(|c| (c.record.instance_id.clone(), c.peer_present))
            .collect();
        let bad = lock(&self.fail_start_for).clone();
        Ok(StartReport {
            failed: copies
                .iter()
                .filter(|c| bad.contains(&c.record.instance_id))
                .map(|c| {
                    (
                        c.record.instance_id.clone(),
                        "fake start failure".to_owned(),
                    )
                })
                .collect(),
        })
    }

    async fn sync_skills(
        &self,
        rec: &InstanceRecord,
        skills: &CarriedSkills,
    ) -> Result<(), String> {
        lock(&self.skill_syncs).push((
            rec.instance_id.clone(),
            skills.skills.iter().map(|s| s.name.clone()).collect(),
        ));
        if lock(&self.fail_skill_sync_for).contains(&rec.instance_id) {
            return Err("fake skill sync failure".to_owned());
        }
        Ok(())
    }

    fn set_probe(&self, probe: ServingProbe) {
        let _ = self.probe.set(probe);
    }

    async fn before_turn(&self, _rec: &InstanceRecord, _task_id: &str) -> TurnGate {
        lock(&self.gate).clone().unwrap_or(TurnGate::Go)
    }

    async fn turn_started(&self, rec: &InstanceRecord, task_id: &str) -> Result<(), String> {
        *lock(&self.turn_starts)
            .entry(task_id.to_owned())
            .or_default() += 1;
        if self
            .fail_turn_starts
            .try_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |n| n.checked_sub(1),
            )
            .is_ok()
        {
            return Err("fake turn start failure".to_owned());
        }
        *lock(&self.opens)
            .entry(rec.instance_id.clone())
            .or_default() += 1;
        lock(&self.log).push(format!("enable {}", rec.instance_id));
        Ok(())
    }

    async fn turn_ended(&self, instance: &InstanceId, _task_id: &str, last: bool) {
        *lock(&self.opens).entry(instance.clone()).or_default() -= 1;
        if last {
            lock(&self.log).push(format!("disable {instance}"));
        }
    }

    async fn waiter_gone(&self, task_id: &str) {
        lock(&self.waiters_gone).push(task_id.to_owned());
    }

    async fn tick(&self) {
        self.ticks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    async fn shutdown(&self) {
        self.shut_down
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn adapter(&self, _instance: &InstanceId) -> Option<Arc<dyn RuntimeAdapter>> {
        Some(Arc::clone(&self.adapter))
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The manager's events, logged for B (the control API's transport is
/// #387/12b). Machine codes only: no content, no token.
#[derive(Debug, Default)]
pub struct LogSink;

impl EventSink for LogSink {
    fn emit(&self, event: InstanceEvent) {
        match event {
            InstanceEvent::StateChanged {
                instance_id,
                agent_id,
                from,
                to,
                cause,
                ..
            } => batonly_core::elog!(
                "batonly-connector: copy {instance_id} of {agent_id}: {} -> {} ({})",
                from.map_or("new", InstanceState::as_str),
                to.as_str(),
                cause.code
            ),
            InstanceEvent::OrphanFound { path, delete_after } => batonly_core::elog!(
                "batonly-connector: moved an unrecorded copy aside to {}; it is deleted after {delete_after}",
                path.display()
            ),
        }
    }
}

/// The manager's view of the connector: grants and tasks from the task
/// store, free disk from the OS.
pub struct StoreHost {
    store: Arc<TaskStore>,
}

impl std::fmt::Debug for StoreHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreHost").finish_non_exhaustive()
    }
}

/// Whether open task `t` runs in copy `rec` (or waits to: a task that has
/// no runtime context yet counts for its grant's copy of its agent).
fn task_in_copy(store: &TaskStore, t: &TaskRecord, rec: &InstanceRecord) -> bool {
    if !matches!(t.mode, Mode::BHosts | Mode::APaysTokens) || t.agent_id != rec.agent_id {
        return false;
    }
    if t.runtime.context_id.is_empty() {
        return t.grant_id == rec.grant_id;
    }
    // A lookup that fails counts the task: a copy is never purged under
    // a task it can't rule out.
    store
        .instance_for_runtime_context(&t.runtime.context_id)
        .map_or(true, |i| i.as_ref() == Some(&rec.instance_id))
}

/// How many started tasks (not `SUBMITTED`, with a runtime context of the
/// copy) are open in copy `instance`: turns that may still answer. A store
/// error counts one.
fn started_tasks_in(store: &TaskStore, instance: &InstanceId) -> u32 {
    let Ok(open) = store.open_tasks() else {
        return 1;
    };
    let mut n = 0;
    for t in open
        .iter()
        .filter(|t| t.state != TaskState::Submitted && !t.runtime.context_id.is_empty())
    {
        match store.instance_for_runtime_context(&t.runtime.context_id) {
            Ok(Some(i)) if i == *instance => n += 1,
            Ok(_) => {}
            Err(_) => n += 1,
        }
    }
    n
}

/// How many open tasks run in (or wait for) copy `instance`; a store error
/// counts one (a copy is never ended or measured as idle under a task it
/// can't rule out).
fn open_tasks_in(store: &TaskStore, instance: &InstanceId) -> u32 {
    let Ok(Some(rec)) = store.instance(instance) else {
        return 1;
    };
    match store.open_tasks() {
        Ok(open) => u32::try_from(open.iter().filter(|t| task_in_copy(store, t, &rec)).count())
            .unwrap_or(u32::MAX),
        Err(_) => 1,
    }
}

impl InstanceHost for StoreHost {
    fn open_tasks(&self, instance: &InstanceId) -> u32 {
        open_tasks_in(&self.store, instance)
    }

    fn grant(&self, grant_id: &Uuid7) -> Result<GrantLiveness, GrantUnknown> {
        match self.store.grant(grant_id) {
            Ok(None) => Ok(GrantLiveness::Missing),
            Ok(Some(g)) if g.status == GrantStatus::Active => Ok(GrantLiveness::Live {
                expires_at: g.expires_at,
            }),
            // A revoked revision's `issued_at` is the revocation's time.
            Ok(Some(g)) => Ok(GrantLiveness::Revoked { at: g.issued_at }),
            Err(_) => Err(GrantUnknown),
        }
    }

    fn free_disk_mb(&self, path: &Path) -> std::io::Result<u64> {
        free_disk_mb(path)
    }
}

#[cfg(unix)]
pub(super) fn free_disk_mb(path: &Path) -> std::io::Result<u64> {
    let st = rustix::fs::statvfs(path).map_err(std::io::Error::from)?;
    Ok(st.f_bavail.saturating_mul(st.f_frsize) / (1024 * 1024))
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)] // the Unix version can fail
pub(super) fn free_disk_mb(_path: &Path) -> std::io::Result<u64> {
    // Copies are refused on Windows until #668 (config check).
    Ok(u64::MAX)
}

/// A grant's copy failed: the § 9 code, its params and a line for B.
fn grant_error(e: &InstanceError) -> super::DaemonError {
    let (code, params) = match e {
        InstanceError::DiskLow {
            free_mb,
            min_free_mb,
        } => (
            "disk_low",
            json!({"free_mb": free_mb, "min_free_mb": min_free_mb}),
        ),
        InstanceError::CreateFailed { failure } => (
            "create_failed",
            json!({"code": failure.code, "params": failure.params}),
        ),
        InstanceError::RotationHeld { keep_until } => {
            ("rotation_held", json!({"keep_until": keep_until}))
        }
        InstanceError::HasOpenTasks { open_tasks } => {
            ("has_open_tasks", json!({"open_tasks": open_tasks}))
        }
        _ => ("create_failed", json!({"code": "runtime_write_failed"})),
    };
    let message = match code {
        "disk_low" => format!(
            "not granted: not enough free disk for a new copy of the agent ({e}). Free space, purge kept copies (`batonly-connector instance purge`), or lower [instances] min_free_disk_mb"
        ),
        "rotation_held" => format!(
            "not granted: this person's device key change waits for your re-check (`batonly pair confirm`) ({e})"
        ),
        _ => format!("not granted: the agent's copy for this person could not be made ({e})"),
    };
    super::DaemonError::Copy {
        code,
        params,
        message,
    }
}

fn store_error(e: impl std::fmt::Display) -> super::DaemonError {
    super::DaemonError::Setup(format!("per-requester copies: {e}"))
}

/// A requester's copies before a publish ([`Copies::snapshot`]).
#[derive(Debug, Default)]
pub(super) struct CopySnapshot {
    copies: std::collections::HashSet<InstanceId>,
}

/// The daemon's per-requester copies.
pub struct Copies {
    agents: BTreeSet<String>,
    settings: InstanceSettings,
    manager: InstanceManager<Arc<dyn InstanceRuntime>>,
    /// The connector's `grant_ops`, taken by the measure only around a
    /// failure it applies (never while it walks a directory).
    grant_ops: Arc<tokio::sync::Mutex<()>>,
    router: Arc<dyn CopyRouter>,
    policy: Arc<dyn PolicyBound>,
    skills: SkillsFor,
    store: Arc<TaskStore>,
    clock: Arc<dyn Clock>,
    /// Tasks started in a copy, until they end ([`CopyGate::reap`]).
    active: Mutex<HashMap<String, InstanceId>>,
    /// Tasks told to wait ([`CopyStart::Wait`]) and not yet started or
    /// ended: what [`CopyRouter::waiter_gone`] is called for when one
    /// ends without running.
    waiting: Mutex<BTreeSet<String>>,
    /// Held while a proxy profile is enabled or disabled, with `active`
    /// changed first, so a disable never overtakes an enable.
    profile_ops: tokio::sync::Mutex<()>,
    /// Tests: [`CopiesSetup::fail_ends`] left.
    #[cfg(any(test, feature = "test-util"))]
    fail_ends: std::sync::atomic::AtomicU32,
    /// Tests: [`CopiesSetup::on_end_failure`].
    #[cfg(any(test, feature = "test-util"))]
    on_end_failure: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Tests: [`CopiesSetup::fail_marks`] left.
    #[cfg(any(test, feature = "test-util"))]
    fail_marks: std::sync::atomic::AtomicU32,
    /// [`CopiesSetup::create_retry_waits`].
    create_retry_waits: Vec<std::time::Duration>,
    /// The payers the connector serves, `(Mode 1, Mode 2)`: set by the
    /// daemon when it has a real proxy for copies' model calls; unset (the
    /// fake runtime in tests) nothing is checked.
    served_payers: std::sync::OnceLock<(bool, bool)>,
    /// Tests: [`CopiesSetup::fail_holds`] left.
    #[cfg(any(test, feature = "test-util"))]
    fail_holds: std::sync::atomic::AtomicU32,
    /// Copies the task path found idle (a task of the copy ended), each with
    /// whether the copy's size is to be measured: settled by the daemon's
    /// tick under `grant_ops` ([`Copies::settle`]), because the task path
    /// never takes it (lock order).
    idle: Mutex<std::collections::BTreeMap<InstanceId, bool>>,
    /// Copies the runtime could not take in again at the last start while
    /// they were not `ready` (a kept, held, suspended or failed copy): none
    /// becomes `ready` again before a start has taken it in (B1A-04).
    unsynced: Mutex<BTreeSet<InstanceId>>,
    /// The last size level logged per copy (`instance_disk_high` once per
    /// change of level), and the last free-disk level logged.
    levels: Mutex<HashMap<InstanceId, SizeLevel>>,
    /// Measures in a row that could not walk a copy's tree, per copy
    /// (B1B-07).
    measure_failures: Mutex<HashMap<InstanceId, u32>>,
    free_level: Mutex<DiskLevel>,
}

/// Measures in a row that cannot walk a copy's tree before it counts as
/// full (B1B-07).
const MEASURE_FAILURES_FULL: u32 = 3;

/// How full a copy is against `max_instance_mb` (§ 7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SizeLevel {
    Ok,
    /// At 80% of the limit.
    High,
    /// At the limit.
    Full,
}

/// How low the free disk is against `min_free_disk_mb` (§ 7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiskLevel {
    Ok,
    /// Below twice the minimum.
    Warn,
    /// At or below the minimum.
    Refuse,
}

/// The size at which a copy's `instance_disk_high` warning starts: 80%.
const HIGH_PERCENT: u64 = 80;

/// A task that ran this long (seconds) makes its copy measured at its end.
pub const MEASURE_AFTER_TASK_S: i64 = 60;

impl std::fmt::Debug for Copies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Copies")
            .field("agents", &self.agents)
            .finish_non_exhaustive()
    }
}

/// The modes of `grant` for `agent`, if it names it.
fn agent_modes(grant: &Grant, agent: &str) -> Option<Vec<Mode>> {
    grant.agent(agent).map(|a| a.modes.clone())
}

impl Copies {
    /// The copies of `setup`, over the orchestrator's task store and
    /// `grant_ops`.
    ///
    /// # Errors
    ///
    /// The settings are out of range.
    pub(super) fn new(
        setup: CopiesSetup,
        store: Arc<TaskStore>,
        clock: Arc<dyn Clock>,
        grant_ops: Arc<tokio::sync::Mutex<()>>,
    ) -> Result<Self, super::DaemonError> {
        let host = Arc::new(StoreHost {
            store: Arc::clone(&store),
        });
        let manager = InstanceManager::new(
            Arc::clone(&store),
            setup.runtime,
            setup.namespace,
            setup.settings.clone(),
            host,
            Arc::new(LogSink),
            Arc::clone(&grant_ops),
        )
        .map_err(store_error)?;
        {
            let st = Arc::clone(&store);
            setup
                .router
                .set_probe(Arc::new(move |id: &InstanceId| copy_serving(&st, id)));
            let st = Arc::clone(&store);
            setup.router.set_contexts(Arc::new(move |ctx: &str| {
                st.instance_for_runtime_context(ctx)
                    .map_err(|e| e.to_string())
            }));
        }
        Ok(Self {
            agents: setup.agents,
            settings: setup.settings,
            manager,
            grant_ops,
            router: setup.router,
            policy: setup.policy,
            skills: setup.skills,
            store,
            clock,
            active: Mutex::new(HashMap::new()),
            waiting: Mutex::new(BTreeSet::new()),
            profile_ops: tokio::sync::Mutex::new(()),
            #[cfg(any(test, feature = "test-util"))]
            fail_ends: std::sync::atomic::AtomicU32::new(setup.fail_ends),
            #[cfg(any(test, feature = "test-util"))]
            on_end_failure: setup.on_end_failure,
            #[cfg(any(test, feature = "test-util"))]
            fail_holds: std::sync::atomic::AtomicU32::new(setup.fail_holds),
            #[cfg(any(test, feature = "test-util"))]
            fail_marks: std::sync::atomic::AtomicU32::new(setup.fail_marks),
            create_retry_waits: setup.create_retry_waits,
            served_payers: std::sync::OnceLock::new(),
            idle: Mutex::new(std::collections::BTreeMap::new()),
            unsynced: Mutex::new(BTreeSet::new()),
            levels: Mutex::new(HashMap::new()),
            measure_failures: Mutex::new(HashMap::new()),
            free_level: Mutex::new(DiskLevel::Ok),
        })
    }

    fn now(&self) -> Timestamp {
        self.clock.now()
    }

    /// Whether `agent` is served with a copy per requester.
    pub(super) fn serves_agent(&self, agent: &str) -> bool {
        self.agents.contains(agent)
    }

    /// The skills the copy of `grant`'s requester for `agent` carries
    /// today (#44): `None` when `agent` is not served with copies or no
    /// live copy exists yet (a Mode 3 only grant makes none); `Some` with
    /// the copy's recorded set otherwise. The card and admission read this
    /// per requester, so a skill switched on after a grant was issued
    /// never refuses or appears for an old friend.
    ///
    /// # Errors
    ///
    /// The requester mapping or the copy record can't be read.
    pub(super) fn carried_names_for(
        &self,
        grant: &Grant,
        agent: &str,
    ) -> Result<Option<BTreeSet<String>>, String> {
        if !self.serves_agent(agent) {
            return Ok(None);
        }
        let Some(rq) = self
            .manager
            .requester_for(&grant.requester)
            .map_err(|e| format!("the requester of {}: {e}", grant.requester))?
        else {
            return Ok(None);
        };
        let rec = self
            .store
            .live_instance(&rq, agent)
            .map_err(|e| format!("the copy of {} for {agent}: {e}", grant.requester))?;
        Ok(rec.map(|r| {
            r.skills
                .skills
                .into_iter()
                .map(|s| s.name)
                .collect::<BTreeSet<_>>()
        }))
    }

    /// The payer of `grant`'s copy of `agent` (Q-b, before 6b): `None` for
    /// a grant that makes no copy (Mode 3 only).
    ///
    /// # Errors
    ///
    /// `mixed_payer` for a grant allowing Modes 1 and 2.
    fn payer_of(grant: &Grant, agent: &str) -> Result<Option<Payer>, super::DaemonError> {
        let Some(modes) = agent_modes(grant, agent) else {
            return Ok(None);
        };
        if !needs_copy(&modes) {
            return Ok(None);
        }
        let m1 = modes.contains(&Mode::BHosts);
        let m2 = modes.contains(&Mode::APaysTokens);
        if m1 && m2 {
            let nums: Vec<u64> = modes.iter().map(|m| m.number()).collect();
            return Err(super::DaemonError::Copy {
                code: "mixed_payer",
                params: json!({"modes": nums}),
                message: format!(
                    "not granted: agent {agent} gives each person their own copy, and a copy has one payer: allow Mode 1 (you pay) or Mode 2 (they pay), not both (mixed_payer)"
                ),
            });
        }
        Ok(Some(if m2 {
            Payer::Requester
        } else {
            Payer::Provider
        }))
    }

    /// Before anything of `grant` is provisioned, stored or sent: refuse a
    /// shape no copy can serve.
    ///
    /// # Errors
    ///
    /// `mixed_payer`.
    pub(super) fn check_grant(&self, grant: &Grant) -> Result<(), super::DaemonError> {
        for a in &grant.agents {
            if self.serves_agent(a.agent_id.as_str())
                && let Some(payer) = Self::payer_of(grant, a.agent_id.as_str())?
            {
                self.check_payer_served(a.agent_id.as_str(), payer)?;
            }
        }
        Ok(())
    }

    /// Whether `grant` names any agent served by the shared runtime (a
    /// `shared` agent): only then does the shared runtime need the peer.
    pub(super) fn needs_shared_peer(&self, grant: &Grant) -> bool {
        grant
            .agents
            .iter()
            .any(|a| !self.serves_agent(a.agent_id.as_str()))
    }

    /// `publish_grant`'s copy step (§ 4.3, § 4.5, § 4.7 step 2), under
    /// `grant_ops`, before anything is stored or sent: for a rotation's
    /// re-issue (`replaces`: the old device), the held copies move to the
    /// new grant; then every agent of the grant that needs a copy gets its
    /// requester's copy created or reattached. A failure fails the grant.
    ///
    /// A rotation's re-issue (B's own key change) reattaches the held
    /// copies to the new grant before the rest of the grant is known to
    /// succeed (#786, K6A-06). A failure of this call, or of anything in
    /// `publish_grant` before the grant is stored, puts them back
    /// ([`Self::undo_reattach`]): held again with their window and no new
    /// token, so nothing is served on a grant that does not exist. If that
    /// put-back itself fails, or the process stops between the reattach and
    /// the store, it is logged and the sweep decides: a `ready` copy whose
    /// grant is not stored is ended as an expiry now. It is then kept for
    /// `retain_after_expiry_days` and the retried re-issue reattaches it; with
    /// 0 days it is purged once drained, and the person's conversations in it
    /// go. (A copy that moved since the reattach, such as one a later step of
    /// the same publish ended, is left as it is by the put-back; the others
    /// are still put back.)
    ///
    /// A revision that no longer names an agent served per requester ends
    /// that agent's copy for this requester (suspended, then retained as at
    /// a revoke): fail closed, its token goes with the agent. Adding the
    /// agent back reattaches it. A failure to end it fails the revision.
    /// This is done after the other copies were created or reattached, so a
    /// refusal or a failed create leaves it alone; but a later failure in
    /// `publish_grant` (provisioning, the store write) leaves the stored
    /// grant still naming the agent with its copy ended (and purged with 0
    /// days of revoke retention): destructive but fail closed, and what B's
    /// revision asked for. A copy held for a rotation that the re-issue no
    /// longer names is not `ready`: it stays held on the new grant, serving
    /// nothing (retention is 6b's).
    ///
    /// The requester is minted before the policy hook because the hook
    /// takes it. A refused grant that minted it (the device had none) takes
    /// it and its device history away again when nothing else uses it, and
    /// logs a failure to; one that already existed stays.
    ///
    /// # Errors
    ///
    /// The policy's refusal, `mixed_payer`, `disk_low`, `create_failed`,
    /// `rotation_held`.
    pub(super) async fn publish(
        &self,
        ops: &GrantOps<'_>,
        grant: &Grant,
        replaces: Option<&DeviceId>,
        own_key_change: bool,
    ) -> Result<Option<HeldUndo>, super::DaemonError> {
        let mut undo = None;
        match self
            .publish_steps(ops, grant, replaces, own_key_change, &mut undo)
            .await
        {
            Ok(()) => Ok(undo),
            Err(e) => {
                // A copy reattached to a grant that is then refused is held
                // again, with its window.
                self.undo_reattach(ops, undo.as_ref()).await;
                Err(e)
            }
        }
    }

    /// Put back the copies a reattach moved, when the grant it was for was
    /// not stored. Copies that did not move since are held again (window
    /// back, their new tokens removed); a copy that moved stays as it is.
    /// A failure is logged and the sweep decides about what stayed (a copy
    /// on a grant that is not stored is suspended by it).
    pub(super) async fn undo_reattach(&self, ops: &GrantOps<'_>, undo: Option<&HeldUndo>) {
        if let Some(u) = undo
            && let Err(e) = self.manager.undo_reattach(ops, u).await
        {
            batonly_core::elog!(
                "batonly-connector: putting back the copies a refused re-issue reattached failed: {e}; the sweep decides"
            );
        }
    }

    async fn publish_steps(
        &self,
        ops: &GrantOps<'_>,
        grant: &Grant,
        replaces: Option<&DeviceId>,
        own_key_change: bool,
        undo: &mut Option<HeldUndo>,
    ) -> Result<(), super::DaemonError> {
        let now = self.now();
        let mut want = Vec::new();
        for a in &grant.agents {
            let id = a.agent_id.as_str();
            if self.serves_agent(id)
                && let Some(payer) = Self::payer_of(grant, id)?
            {
                want.push((id.to_owned(), payer));
            }
        }
        if let Some(old) = replaces {
            self.confirm(ops, old, &grant.requester, Some(&grant.grant_id), None)
                .await?;
        }
        if own_key_change {
            *undo = self.reattach_held(ops, grant).await?;
        }
        if want.is_empty() {
            return self.end_dropped_agent_copies(ops, grant, &want, now).await;
        }
        // Whether this call inserted the requester, from the insert itself
        // (a requester a starter task minted meanwhile is not ours to take
        // back).
        let (rq, minted) = self
            .manager
            .mint_requester_noting(ops, &grant.requester, now)
            .map_err(store_error)?;
        if let Err(r) = self.policy.check_grant(&rq, grant) {
            // A refused grant leaves no requester row it minted.
            if minted && let Err(e) = self.store.discard_unused_requester(&rq) {
                batonly_core::elog!(
                    "batonly-connector: a refused grant's requester row could not be taken back: {e}"
                );
            }
            return Err(super::DaemonError::Grant(format!(
                "not granted: {}",
                r.reason()
            )));
        }
        // One payer per connector until 6b (P6A2-06): a revision that
        // changes a copy's payer while it is `ready` is refused. Everything
        // is checked before any copy is made or reattached.
        for (agent, payer) in &want {
            self.check_payer_served(agent, *payer)?;
            let live = self.store.live_instance(&rq, agent).map_err(store_error)?;
            // A copy the runtime could not take in again at the last start
            // does not become `ready` again (a re-grant reattaches it, a
            // confirm moves it) before a start has taken it in (B1A-04).
            if let Some(rec) = &live
                && rec.state != InstanceState::Ready
                && lock(&self.unsynced).contains(&rec.instance_id)
            {
                return Err(grant_error(&InstanceError::CreateFailed {
                    failure: Failure {
                        code: FailureCode::RuntimeVerifyFailed,
                        params: serde_json::Map::from_iter([(
                            "detail_code".to_owned(),
                            json!("unsynced"),
                        )]),
                    },
                }));
            }
            if let Some(rec) = live {
                Self::payer_kept(agent, &rec, *payer)?;
            }
        }
        // One budget for the whole grant (Randy): however many of its agents
        // fail and are tried again, the grant waits at most the sum of the
        // setup's `create_retry_waits` (15 s by default) under the lock.
        let mut retry_budget: std::time::Duration = self.create_retry_waits.iter().sum();
        for (agent, payer) in want.clone() {
            let skills = (self.skills)(&agent, grant);
            let made = self
                .create_retrying(
                    ops,
                    &rq,
                    &agent,
                    grant,
                    payer,
                    skills,
                    now,
                    &mut retry_budget,
                )
                .await?;
            if let Err(e) = made {
                // A failed create is a failed transition: the sweep cleans
                // what it left (§ 4.9).
                let _ = self.manager.sweep(ops, now).await;
                return Err(grant_error(&e));
            }
        }
        self.end_dropped_agent_copies(ops, grant, &want, now).await
    }

    /// [`InstanceManager::create_or_reattach`] for `agent`, tried again
    /// after each of the setup's `create_retry_waits` while it fails for a
    /// cause that may pass: the runtime's write or read-back (another copy's
    /// purge in flight, a slow gateway; item 963 follow-up). A grant is still
    /// never issued for a copy that did not check: each try ends `ready` or
    /// `failed`. The outer error is a store read; the inner, the last try's.
    /// Each wait is taken from `budget`, the whole grant's: a wait it can
    /// no longer pay is not waited, and the try fails as it is.
    #[allow(clippy::too_many_arguments)] // the create's own inputs, passed on
    async fn create_retrying(
        &self,
        ops: &GrantOps<'_>,
        rq: &RequesterId,
        agent: &str,
        grant: &Grant,
        payer: Payer,
        skills: CarriedSkills,
        now: Timestamp,
        budget: &mut std::time::Duration,
    ) -> Result<Result<InstanceRecord, InstanceError>, super::DaemonError> {
        let mut made = self
            .manager
            .create_or_reattach(
                ops,
                rq,
                agent,
                &grant.grant_id,
                payer,
                skills.clone(),
                false,
                now,
            )
            .await;
        for wait in &self.create_retry_waits {
            let Err(InstanceError::CreateFailed { failure }) = &made else {
                break;
            };
            if !matches!(
                failure.code,
                FailureCode::RuntimeWriteFailed | FailureCode::RuntimeVerifyFailed
            ) {
                break;
            }
            let Some(rec) = self.store.live_instance(rq, agent).map_err(store_error)? else {
                break;
            };
            if rec.state != InstanceState::Failed || *wait > *budget {
                break;
            }
            *budget -= *wait;
            batonly_core::elog!(
                "batonly-connector: copy {} for agent {agent} could not be made ({:?}); trying again in {} s",
                rec.instance_id,
                failure.code,
                wait.as_secs()
            );
            tokio::time::sleep(*wait).await;
            made = self
                .manager
                .retry(ops, &rec.instance_id, Some(skills.clone()))
                .await;
        }
        Ok(made)
    }

    /// B's own key change re-issues `grant` to the same requester device
    /// (#279 step 8, #786): the requester's copies held for the rotation
    /// move to the new grant and are `ready` again
    /// ([`InstanceManager::reattach_held`]). Nothing to do when the device
    /// has no requester or no rotation hold stands (the ordinary create or
    /// reattach follows, which refuses while a hold stands). A refusal while
    /// a hold stands fails the grant as `rotation_held`, with the reason,
    /// and changes nothing: the journal row stays owed. A copy the runtime
    /// did not take in again at the last start stays held, as in
    /// [`Self::confirm`].
    ///
    /// # Errors
    ///
    /// `rotation_held`, or a store or runtime failure.
    async fn reattach_held(
        &self,
        ops: &GrantOps<'_>,
        grant: &Grant,
    ) -> Result<Option<HeldUndo>, super::DaemonError> {
        let Some(rq) = self
            .manager
            .requester_for(&grant.requester)
            .map_err(store_error)?
        else {
            return Ok(None);
        };
        let Some(until) = self.store.rotation_until(&rq).map_err(store_error)? else {
            return Ok(None);
        };
        let held = |why: &str| super::DaemonError::Copy {
            code: "rotation_held",
            params: json!({"keep_until": until, "reason": why}),
            message: format!(
                "not granted: this person's copy is held for the device key change and could not be moved to the new grant ({why}) (rotation_held)"
            ),
        };
        // As in `confirm`: a copy list that can't be read refuses too.
        let unsynced = match self.store.instances_of(&rq) {
            Ok(copies) => copies
                .iter()
                .any(|c| lock(&self.unsynced).contains(&c.instance_id)),
            Err(_) => true,
        };
        if unsynced {
            return Err(held("unsynced"));
        }
        match self
            .manager
            .reattach_held(ops, &grant.requester, grant, self.now())
            .await
        {
            Ok(done) => Ok(Some(done.undo)),
            Err(InstanceError::ReattachRefused { reason }) => Err(held(reason.as_str())),
            Err(e) => Err(grant_error(&e)),
        }
    }

    /// What the requesters of `devices` have before a publish, to undo it:
    /// each copy's state. A re-issue to a rotated key names the old device
    /// too, whose held copies the publish moves. `None` when the store could
    /// not be read: then nothing is known, and the undo must not purge.
    pub(super) fn snapshot(&self, devices: &[&DeviceId]) -> Option<CopySnapshot> {
        let mut copies = std::collections::HashSet::new();
        for d in devices {
            let Some(rq) = self.manager.requester_for(d).ok()? else {
                continue;
            };
            for r in self.store.instances_of(&rq).ok()? {
                copies.insert(r.instance_id);
            }
        }
        Some(CopySnapshot { copies })
    }

    /// Undo [`Self::publish`] of a grant that was not stored (5a), under
    /// `grant_ops`. A copy the publish made is purged at once, with the
    /// reason that ends no requester (a purge that does not finish here is
    /// finished by the sweep; the device stays paired). A copy that was there
    /// before is ended as a revoke ends it only when `end_existing`: the
    /// issue lost to a revoke or an unpair, so its grant is ending anyway; a
    /// refusal that leaves the old grant live leaves its copies alone.
    /// Only copies of this grant's id are touched. Idempotent: a copy already
    /// ended or purged is left. A failure is logged and the sweep (§ 4.9)
    /// finishes it.
    pub(super) async fn unpublish(
        &self,
        ops: &GrantOps<'_>,
        grant: &Grant,
        before: &CopySnapshot,
        end_existing: bool,
    ) {
        let now = self.now();
        let Ok(Some(rq)) = self.manager.requester_for(&grant.requester) else {
            return;
        };
        let Ok(copies) = self.store.instances_of(&rq) else {
            return;
        };
        for rec in copies {
            if rec.grant_id != grant.grant_id
                || matches!(
                    rec.state,
                    InstanceState::Purging | InstanceState::Purged | InstanceState::Suspended
                )
            {
                continue;
            }
            let reason = if before.copies.contains(&rec.instance_id) {
                if !end_existing {
                    continue;
                }
                crate::instances::EndReason::Revoked
            } else {
                crate::instances::EndReason::Reset
            };
            if let Err(e) = self
                .manager
                .end_copy(
                    ops,
                    &rec.instance_id,
                    crate::instances::Ended { reason, at: now },
                    now,
                )
                .await
            {
                batonly_core::elog!(
                    "batonly-connector: undoing a refused grant's copy {}: {e}; the sweep finishes it",
                    rec.instance_id
                );
            }
        }
    }

    /// A revision of a live grant: the requester's ready copies of this
    /// grant for agents the revision no longer names (`want` has the agents
    /// it still needs a copy for) are ended as at a revoke (#786, K6A-06).
    async fn end_dropped_agent_copies(
        &self,
        ops: &GrantOps<'_>,
        grant: &Grant,
        want: &[(String, Payer)],
        now: Timestamp,
    ) -> Result<(), super::DaemonError> {
        let Some(rq) = self
            .manager
            .requester_for(&grant.requester)
            .map_err(store_error)?
        else {
            return Ok(());
        };
        for rec in self.store.instances_of(&rq).map_err(store_error)? {
            if rec.state == InstanceState::Ready
                && rec.grant_id == grant.grant_id
                && !want.iter().any(|(a, _)| *a == rec.agent_id)
            {
                self.manager
                    .end_copy(
                        ops,
                        &rec.instance_id,
                        crate::instances::Ended {
                            reason: crate::instances::EndReason::Revoked,
                            at: now,
                        },
                        now,
                    )
                    .await
                    .map_err(|e| grant_error(&e))?;
            }
        }
        Ok(())
    }

    /// A rotation's confirm (§ 4.7 step 2): `old`'s requester moves to
    /// `new`, its held copies to `new_grant` (or, with no grant to re-issue,
    /// kept as after `expired`'s expiry). Nothing to do for a device that
    /// never had a copy, or whose requester has no rotation pending.
    ///
    /// # Errors
    ///
    /// The manager's refusal (the rotation then stays pending).
    pub(super) async fn confirm(
        &self,
        ops: &GrantOps<'_>,
        old: &DeviceId,
        new: &DeviceId,
        new_grant: Option<&Uuid7>,
        expired: Option<(&Uuid7, Timestamp)>,
    ) -> Result<(), super::DaemonError> {
        let Some(rq) = self.manager.requester_for(old).map_err(store_error)? else {
            return Ok(());
        };
        if self
            .store
            .rotation_until(&rq)
            .map_err(store_error)?
            .is_none()
        {
            return Ok(());
        }
        // As in `publish`: a held copy the runtime did not take in again at
        // the last start does not become `ready` before a start does.
        // A copy list that can't be read refuses too (fail closed).
        let unsynced = match self.store.instances_of(&rq) {
            Ok(copies) => copies
                .iter()
                .any(|c| lock(&self.unsynced).contains(&c.instance_id)),
            Err(_) => true,
        };
        if unsynced {
            return Err(super::DaemonError::Peer(
                "the agent's copy for this person was not taken in again by the runtime at the last start; restart the connector (or purge the copy), then `batonly pair confirm` again".to_owned(),
            ));
        }
        match self
            .manager
            .confirm_rotation(ops, old, new, new_grant, expired, self.now())
            .await
        {
            Ok(_) | Err(InstanceError::NotFound) => Ok(()),
            Err(e) => Err(super::DaemonError::Peer(format!(
                "the agent's copy for this person could not be moved to the new key ({e}); try `batonly pair confirm` again"
            ))),
        }
    }

    /// A key rotation arrived from `old` (§ 4.7 step 1): every copy of its
    /// requester is held, in one transaction.
    pub(super) async fn hold(&self, ops: &GrantOps<'_>, old: &DeviceId) {
        // A copy that changed between the read and the write
        // ([`InstanceError::Stale`], nothing written) is read again: a few
        // tries under the same `grant_ops` hold.
        const TRIES: u32 = 3;
        let mut tries = 0;
        let err = loop {
            tries += 1;
            let r = match self.injected_hold_failure() {
                Ok(()) => {
                    self.manager
                        .hold_requester_for_rotation(ops, old, self.now())
                        .await
                }
                Err(e) => Err(e),
            };
            match r {
                Ok(()) => return,
                Err(InstanceError::Stale) if tries < TRIES => {}
                Err(e) => break e,
            }
        };
        batonly_core::elog!(
            "batonly-connector: holding the copies of {old} for its key change failed after {tries} tr{}: {err}; if nothing was written they are not held, and the sweep treats them as revoked (a failure after the write is finished by the sweep)",
            if tries == 1 { "y" } else { "ies" }
        );
    }

    /// Tests: an injected store failure of marking a copy failed
    /// ([`CopiesSetup::fail_marks`]).
    #[allow(clippy::unnecessary_wraps)]
    fn injected_fail_failure(&self) -> Result<(), InstanceError> {
        #[cfg(any(test, feature = "test-util"))]
        if self
            .fail_marks
            .try_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |n| n.checked_sub(1),
            )
            .is_ok()
        {
            return Err(InstanceError::Stale);
        }
        Ok(())
    }

    /// One payer per connector until 6b (P6A2-06): `mode_not_served` for a
    /// revision that changes the payer of `agent`'s copy `rec` while it is
    /// `ready`.
    fn payer_kept(
        agent: &str,
        rec: &InstanceRecord,
        payer: Payer,
    ) -> Result<(), super::DaemonError> {
        if rec.state != InstanceState::Ready || rec.payer == payer {
            return Ok(());
        }
        let mode = match payer {
            Payer::Provider => Mode::BHosts.number(),
            Payer::Requester => Mode::APaysTokens.number(),
        };
        Err(super::DaemonError::Copy {
            code: "mode_not_served",
            params: json!({"mode": mode}),
            message: format!(
                "not granted: agent {agent}'s copy for this person is paid by {} and a copy keeps its payer until 6b; revoke the grant and grant again to change who pays (with 0 days of revoke retention, revoking purges this person's copy and its conversations) (mode_not_served)",
                rec.payer.as_str()
            ),
        })
    }

    /// For `grant.preview`, reading only: the payer checks [`Self::publish`]
    /// makes before it creates anything ([`Self::check_grant`], then
    /// [`Self::payer_kept`] against the requester's copies, found without
    /// minting a requester), and each payer change of a copy that is not
    /// `ready`, which the issue applies: `{agent_id, from, to}` (`provider`
    /// or `requester`).
    ///
    /// # Errors
    ///
    /// `mixed_payer`, `mode_not_served`, or the store.
    pub(super) fn preview_payers(&self, grant: &Grant) -> Result<Vec<Value>, super::DaemonError> {
        self.check_grant(grant)?;
        let rq = self
            .store
            .requester_for_device(&grant.requester)
            .map_err(store_error)?;
        let mut switches = Vec::new();
        for a in &grant.agents {
            let id = a.agent_id.as_str();
            if !self.serves_agent(id) {
                continue;
            }
            let (Some(payer), Some(rq)) = (Self::payer_of(grant, id)?, &rq) else {
                continue;
            };
            let Some(rec) = self.store.live_instance(rq, id).map_err(store_error)? else {
                continue;
            };
            Self::payer_kept(id, &rec, payer)?;
            if rec.payer != payer {
                switches.push(json!({"agent_id": id, "from": rec.payer, "to": payer}));
            }
        }
        Ok(switches)
    }

    /// Tell the copies which payers the connector has a proxy for (the
    /// daemon, when it has one): a grant for another is refused.
    pub(super) fn set_served_payers(&self, mode1: bool, mode2: bool) {
        let _ = self.served_payers.set((mode1, mode2));
    }

    /// `mode_not_served` for a payer the connector has no proxy for.
    fn check_payer_served(&self, agent: &str, payer: Payer) -> Result<(), super::DaemonError> {
        let Some((m1, m2)) = self.served_payers.get().copied() else {
            return Ok(());
        };
        let (ok, mode) = match payer {
            Payer::Provider => (m1, Mode::BHosts),
            Payer::Requester => (m2, Mode::APaysTokens),
        };
        if ok {
            return Ok(());
        }
        Err(super::DaemonError::Copy {
            code: "mode_not_served",
            params: json!({"mode": mode.number()}),
            message: format!(
                "not granted: agent {agent} gives each person their own copy and this connector has no proxy for Mode {} model calls (mode_not_served)",
                mode.number()
            ),
        })
    }

    /// Tests: an injected failure of a hold ([`CopiesSetup::fail_holds`]).
    #[allow(clippy::unnecessary_wraps)]
    fn injected_hold_failure(&self) -> Result<(), InstanceError> {
        #[cfg(any(test, feature = "test-util"))]
        if self
            .fail_holds
            .try_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |n| n.checked_sub(1),
            )
            .is_ok()
        {
            return Err(InstanceError::Stale);
        }
        Ok(())
    }

    /// An unpair of `device` (§ 4.6): every copy of its requester is
    /// purged once drained. During a pending rotation the requester maps
    /// through the old device, which the caller passes.
    ///
    /// # Errors
    ///
    /// The manager's, logged; a device that maps to no requester is `Ok`.
    pub(super) async fn unpair(
        &self,
        ops: &GrantOps<'_>,
        device: &DeviceId,
    ) -> Result<(), InstanceError> {
        self.injected_end_failure()?;
        match self.manager.forget_device(ops, device, self.now()).await {
            Ok(()) | Err(InstanceError::NotFound) => Ok(()),
            Err(e) => {
                batonly_core::elog!(
                    "batonly-connector: purging the copies of {device}: {e}; the sweep finishes it"
                );
                Err(e)
            }
        }
    }

    /// A rotation from `old` declined (§ 4.7 step 4): purged at once.
    ///
    /// # Errors
    ///
    /// The manager's, logged; a device that maps to no requester is `Ok`.
    pub(super) async fn decline(
        &self,
        ops: &GrantOps<'_>,
        old: &DeviceId,
    ) -> Result<(), InstanceError> {
        self.injected_end_failure()?;
        match self.manager.decline_rotation(ops, old, self.now()).await {
            Ok(()) | Err(InstanceError::NotFound) => Ok(()),
            Err(e) => {
                batonly_core::elog!(
                    "batonly-connector: purging the copies of {old} after its declined key change: {e}; the sweep finishes it"
                );
                Err(e)
            }
        }
    }

    /// Tests: an injected failure of a requester's end
    /// ([`CopiesSetup::fail_ends`]).
    #[allow(clippy::unnecessary_wraps)]
    fn injected_end_failure(&self) -> Result<(), InstanceError> {
        #[cfg(any(test, feature = "test-util"))]
        if self
            .fail_ends
            .try_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |n| n.checked_sub(1),
            )
            .is_ok()
        {
            if let Some(f) = &self.on_end_failure {
                f();
            }
            return Err(InstanceError::Stale);
        }
        Ok(())
    }

    /// The sweep (§ 4.9), logged.
    pub(super) async fn sweep(&self, ops: &GrantOps<'_>) -> SweepReport {
        let r = self.manager.sweep(ops, self.now()).await;
        // Left contexts no task names any more (O17 pruned them) are
        // forgotten: nothing can call for them.
        if let Err(e) = self.store.prune_left_contexts() {
            batonly_core::elog!("batonly-connector: copies sweep: {e}");
        }
        for e in &r.errors {
            batonly_core::elog!("batonly-connector: copies sweep: {e}");
        }
        if !r.orphans_unknown.is_empty() {
            batonly_core::elog!(
                "batonly-connector: warning: {} named like a Batonly copy but the connector never recorded it; left alone (rename it: Batonly reserves rh-req-*)",
                r.orphans_unknown
                    .iter()
                    .map(InstanceId::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        if !r.quarantine_unknown.is_empty() {
            batonly_core::elog!(
                "batonly-connector: warning: {} folder(s) in the orphan quarantine ({}) were not put there by this connector; left alone. Delete them by hand when you know they are not needed",
                r.quarantine_unknown.len(),
                r.quarantine_unknown.join(", ")
            );
        }
        if let Some(code) = &r.residuals {
            batonly_core::elog!(
                "batonly-connector: warning: a purged copy left something in the runtime ({code}); every sweep tries again"
            );
        }
        r
    }

    /// The skills `rec`'s copy may carry today: its grant's approved set
    /// (§ 2.4). A grant that no longer exists carries none (the narrowest).
    ///
    /// # Errors
    ///
    /// The grant can't be read.
    fn rederived_skills(&self, rec: &InstanceRecord) -> Result<CarriedSkills, String> {
        match self.store.grant(&rec.grant_id) {
            Ok(Some(g)) => Ok((self.skills)(&rec.agent_id, &g)),
            Ok(None) => Ok(CarriedSkills::default()),
            Err(e) => Err(format!(
                "the grant of copy {} can't be read: {e}",
                rec.instance_id
            )),
        }
    }

    /// At the start: a withdrawn skill never keeps reaching a copy (§ 2.4,
    /// #427): every copy that is not being created or purged (a kept, held
    /// or failed copy too, so none becomes `ready` carrying one) has its
    /// carried set re-derived from today's approvals and its grant. A copy
    /// whose set changed is given to the router to carry
    /// ([`CopyRouter::sync_skills`]) and then recorded. Returns the copies
    /// the runtime could not carry the set in, with why.
    ///
    /// # Errors
    ///
    /// A store error (the start is tried again; nothing is served).
    async fn resync_skills(
        &self,
        ops: &GrantOps<'_>,
        records: &[InstanceRecord],
    ) -> Result<Vec<(InstanceId, String)>, String> {
        let mut failed = Vec::new();
        for rec in records {
            if matches!(
                rec.state,
                InstanceState::Creating | InstanceState::Purging | InstanceState::Purged
            ) {
                continue;
            }
            let want = self.rederived_skills(rec)?;
            if want == rec.skills {
                continue;
            }
            if let Err(why) = self.router.sync_skills(rec, &want).await {
                failed.push((rec.instance_id.clone(), why));
                continue;
            }
            match self.manager.set_skills(ops, &rec.instance_id, want).await {
                Ok(_) | Err(InstanceError::Busy { .. } | InstanceError::NotFound) => {}
                Err(e) => return Err(format!("copy {}: {e}", rec.instance_id)),
            }
        }
        Ok(failed)
    }

    /// The start (§ 4.9, before serving): the sweep, then every copy's
    /// carried skills are re-derived and synced, then the runtime takes
    /// every recorded copy in again: **all unpurged ones**, each with what
    /// its record expects (a peer only for `ready`), never just the ready
    /// ones (P6A2-02). A copy the runtime could not take in is failed alone
    /// when it is `ready`; it and its tasks stop serving, the rest goes on.
    /// One that is not `ready` stays unsynced: nothing makes it `ready`
    /// before a start has taken it in (B1A-04). A copy that failed in an
    /// earlier run for a cause that may have passed (`runtime_write_failed`,
    /// `runtime_verify_failed`, `skill_copy_failed`, `gateway_start_failed`,
    /// `disk_low`) is retried ([`InstanceManager::retry`]); `instance_full`
    /// and `skills_changed_outside` are B's to retry.
    ///
    /// # Errors
    ///
    /// The runtime's start failed as a whole (nothing is served; the daemon
    /// tries again).
    #[allow(clippy::too_many_lines)] // the start's steps, in the order they run
    pub(super) async fn start(&self, ops: &GrantOps<'_>) -> Result<(), String> {
        self.sweep(ops).await;
        let before: Vec<InstanceRecord> =
            self.store.unpurged_instances().map_err(|e| e.to_string())?;
        let mut reported = self.resync_skills(ops, &before).await?;
        let all: Vec<InstanceRecord> =
            self.store.unpurged_instances().map_err(|e| e.to_string())?;
        let expect: Vec<CopyExpect> = all
            .iter()
            .map(|r| CopyExpect {
                record: r.clone(),
                peer_present: r.state == InstanceState::Ready,
            })
            .collect();
        let report = self.router.start(&expect).await?;
        reported.extend(report.failed);
        let mut failed: Vec<InstanceId> = Vec::new();
        let mut unsynced: BTreeSet<InstanceId> = BTreeSet::new();
        for (id, why) in reported {
            batonly_core::elog!(
                "batonly-connector: copy {id}: the runtime could not take it in again ({}); it serves nothing",
                batonly_core::log::untrusted(&why)
            );
            // Only a copy this start knows, and only once.
            if failed.contains(&id) || !all.iter().any(|r| r.instance_id == id) {
                continue;
            }
            failed.push(id.clone());
            let f = Failure {
                code: FailureCode::RuntimeVerifyFailed,
                params: serde_json::Map::from_iter([(
                    "detail_code".to_owned(),
                    json!("start_failed"),
                )]),
            };
            let marked = match self.injected_fail_failure() {
                Ok(()) => self.manager.fail(ops, &id, f).await,
                Err(e) => Err(e),
            };
            match marked {
                Ok(_) => {}
                // Not `ready`: nothing to fail, but it is not taken in
                // either, so it can't become `ready` (B1A-04).
                Err(InstanceError::Busy { .. }) => {
                    unsynced.insert(id);
                }
                // A copy that can't be marked failed is still `ready` in the
                // store, so it would serve: the whole start fails (the daemon
                // retries it and serves nothing meanwhile), fail closed.
                Err(e) => {
                    return Err(format!("copy {id} could not be marked failed: {e}"));
                }
            }
        }
        *lock(&self.unsynced) = unsynced;
        // Copies that failed in an earlier run, for a cause that may have
        // passed.
        for rec in all.iter().filter(|r| {
            r.state == InstanceState::Failed
                && r.ended.is_none()
                && !failed.contains(&r.instance_id)
                && r.failed.as_ref().is_some_and(|f| {
                    matches!(
                        f.code,
                        FailureCode::DiskLow
                            | FailureCode::RuntimeWriteFailed
                            | FailureCode::RuntimeVerifyFailed
                            | FailureCode::SkillCopyFailed
                            | FailureCode::GatewayStartFailed
                    )
                })
        }) {
            match self.retry_copy(ops, rec).await {
                Ok(_) => batonly_core::elog!(
                    "batonly-connector: copy {}: failed in an earlier run, retried and ready",
                    rec.instance_id
                ),
                Err(e) => batonly_core::elog!(
                    "batonly-connector: copy {}: failed in an earlier run, and it is not retried now ({e}); the next start or `instance retry` tries again",
                    rec.instance_id
                ),
            }
        }
        // Friends from the shared days get their copy (before the records
        // are read again: the new copies are ready, and open tasks are
        // looked at after).
        self.move_from_shared(ops).await?;
        // The records as they are now (a retry may have made a copy ready).
        let all: Vec<InstanceRecord> =
            self.store.unpurged_instances().map_err(|e| e.to_string())?;
        let ready: Vec<InstanceRecord> = all
            .into_iter()
            .filter(|r| r.state == InstanceState::Ready && !failed.contains(&r.instance_id))
            .collect();
        // Every profile starts disabled (`CopyRouter::start`); a task left
        // open by the last run (reattached, or waiting for A's answer)
        // gets its copy's profile enabled again.
        let open = self.store.open_tasks().map_err(|e| e.to_string())?;
        let _g = self.profile_ops.lock().await;
        for t in open.iter().filter(|t| !t.runtime.context_id.is_empty()) {
            // Strictly: the context's copy, of the task's own requester, not
            // waiting for a key rotation; a store error skips the task.
            let Ok(Some(id)) = self
                .store
                .instance_for_runtime_context(&t.runtime.context_id)
            else {
                continue;
            };
            let Some(rec) = ready.iter().find(|r| r.instance_id == id) else {
                continue;
            };
            // Nothing runs on in a left context.
            if !matches!(
                self.store.copy_context_left(&t.runtime.context_id),
                Ok(false)
            ) {
                continue;
            }
            let mine = matches!(
                self.manager.requester_for(&t.requester),
                Ok(Some(rq)) if rq == rec.requester_id
            );
            if !mine || !matches!(self.store.rotation_until(&rec.requester_id), Ok(None)) {
                continue;
            }
            if let Err(e) = self.start_turn(rec, &t.task_id).await {
                batonly_core::elog!(
                    "batonly-connector: task {}: its copy's turn could not be taken in again ({}); the restart pass decides its end",
                    t.task_id,
                    batonly_core::log::untrusted(&e)
                );
            }
        }
        Ok(())
    }

    /// The turn of `task_id` starts in `rec`, **once per task**: a task
    /// already started in this copy is not given to the router again (a
    /// `SUBMITTED` task is prepared at every tick), so an open-turn count
    /// never grows past one per task. A task started in another copy first
    /// gives that one back. Under `profile_ops`; nothing is recorded when the
    /// router refuses.
    ///
    /// # Errors
    ///
    /// The router's refusal.
    async fn start_turn(&self, rec: &InstanceRecord, task_id: &str) -> Result<(), String> {
        let prev = lock(&self.active).get(task_id).cloned();
        match prev {
            Some(id) if id == rec.instance_id => return Ok(()),
            Some(old) => {
                let last = {
                    let mut a = lock(&self.active);
                    a.remove(task_id);
                    !a.values().any(|i| *i == old)
                };
                self.router.turn_ended(&old, task_id, last).await;
            }
            None => {}
        }
        self.router.turn_started(rec, task_id).await?;
        lock(&self.active).insert(task_id.to_owned(), rec.instance_id.clone());
        Ok(())
    }

    /// The daemon's tick: the router's housekeeping.
    pub(super) async fn tick(&self) {
        self.router.tick().await;
        self.fail_runtime_mismatches().await;
    }

    /// The copies the runtime suspended (a live mismatch of one copy's
    /// own parts, [`CopyRouter::pending_failures`]) are failed through the
    /// manager, each alone, under `grant_ops`.
    async fn fail_runtime_mismatches(&self) {
        if self.router.pending_failures().is_empty() {
            return;
        }
        let ops = GrantOps::new(self.grant_ops.lock().await);
        // Asked again under `grant_ops` (R842-02): a sync that made a copy
        // healthy since the first look must not be followed by the manager
        // failing that copy; the router drops an entry the runtime no longer
        // holds as failed.
        for (id, fields) in self.router.pending_failures() {
            // Nothing to record: the router no longer names it at its next
            // look, so nothing needs handling here.
            let Some(f) = self.router.failure_for(&id, &fields) else {
                continue;
            };
            match self.fail_copy(&ops, &id, f).await {
                // Done, gone, or already failed or purged: nothing more.
                Ok(_)
                | Err(
                    InstanceError::NotFound
                    | InstanceError::Busy {
                        state:
                            InstanceState::Failed | InstanceState::Purging | InstanceState::Purged,
                    },
                ) => self.router.failure_handled(&id),
                // Held, draining, being created or at rest: the runtime has
                // stopped serving it and the store does not say `failed` yet.
                // The router keeps naming it until the copy is failed,
                // purged, or the runtime no longer holds it as failed (a
                // retry or a sync made it healthy again).
                Err(InstanceError::Busy { .. }) => {}
                // The store (or the like) failed: tried again at the next
                // tick, never dropped.
                Err(e) => batonly_core::elog!(
                    "batonly-connector: copy {id}: could not fail it after a config mismatch (tried again at the next tick): {e}"
                ),
            }
        }
    }

    /// The connector stops: the router stops what it runs.
    pub(super) async fn shutdown(&self) {
        self.router.shutdown().await;
    }

    /// [`InstanceManager::retry`] with the skills re-derived from today's
    /// approvals (a skill approved again is carried again, a withdrawn one
    /// is not).
    async fn retry_copy(
        &self,
        ops: &GrantOps<'_>,
        rec: &InstanceRecord,
    ) -> Result<InstanceRecord, InstanceError> {
        // A copy is never brought back under a task that ran across its
        // failure (G2): the commit check reads the copy's state *now*, so a
        // result of a turn that began before the failure would pass it once
        // the copy is `ready` again. The retry waits until every started task
        // of the copy has ended (the orchestrator's tick ends them: the copy
        // is `failed`); a store error counts as one.
        let started = started_tasks_in(&self.store, &rec.instance_id);
        if started > 0 {
            return Err(InstanceError::HasOpenTasks {
                open_tasks: started,
            });
        }
        let skills = self
            .rederived_skills(rec)
            .map_err(|_| InstanceError::Busy { state: rec.state })?;
        let r = self
            .manager
            .retry(ops, &rec.instance_id, Some(skills))
            .await;
        if r.is_ok() {
            lock(&self.unsynced).remove(&rec.instance_id);
        }
        r
    }

    /// `instance retry`: a `failed` copy goes through its create steps again
    /// and is `ready` if they succeed. A copy that failed `instance_full` is
    /// measured first and stays failed while it is still over the limit (B
    /// exports, resets or raises `max_instance_mb`).
    ///
    /// # Errors
    ///
    /// `instance_full`, `create_failed`, `disk_low`, or the copy is not
    /// failed.
    pub(super) async fn retry(
        &self,
        ops: &GrantOps<'_>,
        who: &str,
    ) -> Result<Value, super::DaemonError> {
        let id = self.resolve(who)?;
        let rec = self
            .store
            .instance(&id)
            .map_err(store_error)?
            .ok_or_else(|| super::DaemonError::Peer(format!("no copy {id}")))?;
        if rec.state == InstanceState::Failed
            && rec
                .failed
                .as_ref()
                .is_some_and(|f| f.code == FailureCode::InstanceFull)
        {
            let limit = self.size_limit();
            let bytes = match self.manager.measure(&id, rec.generation).await {
                Ok(Some(b)) => b,
                Ok(None) => rec.bytes_on_disk,
                Err(e) => return Err(instance_error(&e)),
            };
            if bytes >= limit {
                return Err(super::DaemonError::Copy {
                    code: "instance_full",
                    params: json!({"bytes": bytes, "limit_bytes": limit}),
                    message: format!(
                        "the copy still holds {bytes} bytes, at or over the {limit} byte limit (max_instance_mb): export it, reset it or raise the limit, then retry (instance_full)"
                    ),
                });
            }
        }
        let rec = self
            .retry_copy(ops, &rec)
            .await
            .map_err(|e| instance_error(&e))?;
        Ok(json!({"instance_id": rec.instance_id.as_str(), "state": rec.state.as_str()}))
    }

    /// The copy fails mid-run (`failure`; the manager's `fail`): it serves
    /// nothing, its token is removed and its runtime sessions aborted, and
    /// its open tasks end with their turn and model session stopped: the
    /// orchestrator's tick ends every open task of a failed copy
    /// ([`CopyGate::stopped_tasks`]), so the failure is paired with the stop
    /// of the copy's proxy session **within one orchestrator tick**, not at
    /// the instant of the failure. Nothing a failed copy's turn produced
    /// meanwhile is delivered (the commit gate).
    ///
    /// # Errors
    ///
    /// As the manager's `fail`.
    pub(super) async fn fail_copy(
        &self,
        ops: &GrantOps<'_>,
        id: &InstanceId,
        failure: Failure,
    ) -> Result<InstanceRecord, InstanceError> {
        let r = self.manager.fail(ops, id, failure).await?;
        // A failed copy starts its unreadable-tree count again after a retry.
        lock(&self.measure_failures).remove(id);
        batonly_core::elog!(
            "batonly-connector: copy {id} of {}: failed mid-run; its running tasks end",
            r.agent_id
        );
        Ok(r)
    }

    /// `max_instance_mb` in bytes.
    fn size_limit(&self) -> u64 {
        self.settings.max_instance_mb.saturating_mul(1024 * 1024)
    }

    /// Note that copy `id` has no open turn now (a task of it ended), and
    /// whether its size is to be measured (the task ran
    /// [`MEASURE_AFTER_TASK_S`] seconds or more). The daemon's tick settles
    /// it under `grant_ops` ([`Self::settle`]).
    fn note_idle(&self, id: &InstanceId, measure: bool) {
        *lock(&self.idle).entry(id.clone()).or_default() |= measure;
    }

    /// Whether the task path left copies to settle.
    pub(super) fn has_idle(&self) -> bool {
        !lock(&self.idle).is_empty()
    }

    /// The copies a task ended in: measured when that task ran long, and
    /// `instance_full` applied at this idle point (no open task) if the copy
    /// is over its limit.
    pub(super) async fn settle(&self) {
        let todo = std::mem::take(&mut *lock(&self.idle));
        for (id, measure) in todo {
            self.check_size(&id, measure).await;
        }
    }

    /// The 10-minute measure (§ 7.2): every `ready` and `retained` copy is
    /// measured; the free-disk level is checked.
    pub(super) async fn measure_all(&self) {
        match self.store.unpurged_instances() {
            Ok(all) => {
                let live: Vec<&InstanceRecord> = all
                    .iter()
                    .filter(|r| matches!(r.state, InstanceState::Ready | InstanceState::Retained))
                    .collect();
                // A count of a copy that is failed or purged is dropped.
                lock(&self.measure_failures)
                    .retain(|id, _| live.iter().any(|r| r.instance_id == *id));
                for rec in live {
                    self.check_size(&rec.instance_id, true).await;
                }
            }
            Err(e) => batonly_core::elog!("batonly-connector: copies measure: {e}"),
        }
        self.check_free_disk();
    }

    /// Measure copy `id` (with `measure`), log its size level once per
    /// change (`instance_disk_high`: 80% and 100% of `max_instance_mb`), and
    /// at 100% fail a `ready` copy with `instance_full` **at an idle point
    /// only**: with a task open it is left running (a mid-task failure would
    /// throw away the running result, and § 7.2 says only new tasks fail),
    /// and the end of that task settles it again.
    async fn check_size(&self, id: &InstanceId, measure: bool) {
        let Ok(Some(mut rec)) = self.store.instance(id) else {
            return;
        };
        if !matches!(rec.state, InstanceState::Ready | InstanceState::Retained) {
            return;
        }
        let mut forced_full = false;
        if measure {
            match self.manager.measure(id, rec.generation).await {
                Ok(Some(_)) => match self.store.instance(id) {
                    Ok(Some(r)) => rec = r,
                    _ => return,
                },
                // Changed meanwhile: the next measure sees it.
                Ok(None) => return,
                // The store failed: it says nothing about this copy's tree
                // and would count against every copy at once (B3A-06).
                Err(e @ InstanceError::Store(_)) => {
                    batonly_core::elog!("batonly-connector: measuring copy {id}: {e}");
                    return;
                }
                Err(e) => {
                    // A tree that cannot be walked is not known to be
                    // within the limit (B1B-07): the first failure is a
                    // warning, and after [`MEASURE_FAILURES_FULL`] in a row
                    // the copy counts as full, applied at its idle point as
                    // `instance_full` is.
                    let n = {
                        let mut m = lock(&self.measure_failures);
                        let n = m.entry(id.clone()).or_insert(0);
                        *n += 1;
                        *n
                    };
                    batonly_core::elog!(
                        "batonly-connector: measuring copy {id}: {e} (attempt {n} in a row)"
                    );
                    if n < MEASURE_FAILURES_FULL {
                        return;
                    }
                    forced_full = true;
                    rec.bytes_on_disk = rec.bytes_on_disk.max(self.size_limit());
                    batonly_core::elog!(
                        "batonly-connector: warning: copy {id}: its tree could not be measured {MEASURE_FAILURES_FULL} times in a row; it counts as full (instance_full, could_not_be_measured)"
                    );
                }
            }
            if !forced_full {
                lock(&self.measure_failures).remove(id);
            }
        }
        let limit = self.size_limit();
        let (bytes, lim) = (u128::from(rec.bytes_on_disk), u128::from(limit));
        let level = if bytes >= lim {
            SizeLevel::Full
        } else if bytes * 100 >= lim * u128::from(HIGH_PERCENT) {
            SizeLevel::High
        } else {
            SizeLevel::Ok
        };
        let was = lock(&self.levels).insert(id.clone(), level);
        if was.unwrap_or(SizeLevel::Ok) != level && level != SizeLevel::Ok {
            batonly_core::elog!(
                "batonly-connector: warning: instance_disk_high: copy {id} of {} (requester {}) holds {} of {limit} bytes ({})",
                rec.agent_id,
                rec.requester_id,
                rec.bytes_on_disk,
                if level == SizeLevel::Full {
                    "full"
                } else {
                    "warn"
                }
            );
        }
        if level == SizeLevel::Full && rec.state == InstanceState::Ready {
            // `grant_ops` only around the failure (the walk above held
            // nothing): the state and the open-task count are read again
            // under it, so a copy that changed or took a task meanwhile is
            // left to the next idle point.
            let ops = GrantOps::new(self.grant_ops.lock().await);
            let still = matches!(
                self.store.instance(id),
                Ok(Some(r)) if r.state == InstanceState::Ready && r.generation == rec.generation
            );
            if still && open_tasks_in(&self.store, id) == 0 {
                let mut params = serde_json::Map::from_iter([
                    ("bytes".to_owned(), json!(rec.bytes_on_disk)),
                    ("limit_bytes".to_owned(), json!(limit)),
                ]);
                // The size is the limit by assumption, not a reading: say so.
                if forced_full {
                    params.insert("detail_code".to_owned(), json!("could_not_be_measured"));
                }
                let f = Failure {
                    code: FailureCode::InstanceFull,
                    params,
                };
                if let Err(e) = self.fail_copy(&ops, id, f).await {
                    batonly_core::elog!("batonly-connector: copy {id}: instance_full: {e}");
                }
            }
        }
    }

    /// `disk_low` at twice `min_free_disk_mb` (a warning, before anything is
    /// refused) and at the minimum, logged once per change of level.
    fn check_free_disk(&self) {
        let min = self.settings.min_free_disk_mb;
        let Ok(free) = free_disk_mb(self.manager.namespace().root()) else {
            return;
        };
        let level = if free < min {
            DiskLevel::Refuse
        } else if free < min.saturating_mul(2) {
            DiskLevel::Warn
        } else {
            DiskLevel::Ok
        };
        let was = std::mem::replace(&mut *lock(&self.free_level), level);
        if was != level && level != DiskLevel::Ok {
            batonly_core::elog!(
                "batonly-connector: warning: disk_low: {free} MB free, {min} MB needed for a new copy ({})",
                if level == DiskLevel::Refuse {
                    "refuse"
                } else {
                    "warn"
                }
            );
        }
    }

    /// Where the model session of `t` runs on the proxy (12c PR 6a2,
    /// instances.md § 5.3): a task of a per-requester agent in Mode 1 or 2
    /// runs on its copy's profile, **found by the runtime context its copy
    /// minted**; every other task on the shared profile. A task of a copy
    /// whose copy can't be found, is not `ready`, or whose mode does not
    /// match the copy's payer (Mode 1 needs `provider`; Mode 2 and a starter
    /// task need `requester`) is refused: never the shared profile.
    pub(super) fn copy_profile(&self, t: &TaskRecord) -> crate::mode2::CopyProfile {
        use crate::mode2::CopyProfile::{Copy, Refused, Shared};
        if !self.serves_agent(&t.agent_id) || !matches!(t.mode, Mode::BHosts | Mode::APaysTokens) {
            return Shared;
        }
        let ctx = &t.runtime.context_id;
        if ctx.is_empty() {
            return Refused("the task has no copy context".to_owned());
        }
        let id = match self.store.instance_for_runtime_context(ctx) {
            Ok(Some(id)) => id,
            Ok(None) => return Refused("the task's context is in no copy".to_owned()),
            Err(e) => return Refused(format!("the task's copy can't be looked up: {e}")),
        };
        let rec = match self.store.instance(&id) {
            Ok(Some(r)) if r.state == InstanceState::Ready => r,
            Ok(_) => return Refused("the task's copy is not serving".to_owned()),
            Err(e) => return Refused(format!("the task's copy can't be read: {e}")),
        };
        let want = if t.starter.is_some() || t.mode == Mode::APaysTokens {
            Payer::Requester
        } else {
            Payer::Provider
        };
        if rec.payer != want {
            return Refused(format!(
                "the task's mode does not match its copy's payer (mode_not_served, mode {})",
                t.mode.number()
            ));
        }
        match batonly_proxy::ProfileId::new(id.as_str()) {
            Ok(p) => Copy(p),
            Err(e) => Refused(e.to_string()),
        }
    }

    /// One log line at start: the runtime, the copies by state.
    pub(super) fn log_start(&self, runtime: &str) {
        let mut by_state: std::collections::BTreeMap<&'static str, usize> =
            std::collections::BTreeMap::new();
        let counts = match self.store.unpurged_instances() {
            Ok(all) => {
                for r in &all {
                    *by_state.entry(r.state.as_str()).or_default() += 1;
                }
                if by_state.is_empty() {
                    "none yet".to_owned()
                } else {
                    by_state
                        .iter()
                        .map(|(k, n)| format!("{k} {n}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            }
            Err(e) => {
                batonly_core::elog!(
                    "batonly-connector: warning: could not count the copies at start: {e}"
                );
                "unknown".to_owned()
            }
        };
        batonly_core::elog!(
            "batonly-connector: per-requester copies on the {} runtime for agent(s) {}; copies: {counts}",
            if runtime.is_empty() {
                "unnamed"
            } else {
                runtime
            },
            self.agents.iter().cloned().collect::<Vec<_>>().join(", ")
        );
    }

    /// The live grants on a `per_requester` agent that have no copy made
    /// for them: granted while the agent was `shared` (§ 6.3). A copy kept
    /// from an earlier grant isn't this grant's.
    ///
    /// # Errors
    ///
    /// The store can't be read.
    pub(super) fn unmigrated_grants(&self) -> Result<Vec<Grant>, super::DaemonError> {
        let now = self.now();
        let grants = self.store.grants().map_err(store_error)?;
        let mut out = Vec::new();
        for g in grants
            .into_iter()
            .filter(|g| g.status == GrantStatus::Active && !g.is_expired_at(now))
        {
            let mut missing = false;
            for a in &g.agents {
                let id = a.agent_id.as_str();
                if !self.serves_agent(id) || !needs_copy(&a.modes) {
                    continue;
                }
                let has = match self.manager.requester_for(&g.requester) {
                    Ok(Some(rq)) => self
                        .store
                        .live_instance(&rq, id)
                        .map_err(store_error)?
                        .is_some_and(|r| r.grant_id == g.grant_id),
                    Ok(None) => false,
                    Err(e) => return Err(store_error(e)),
                };
                missing |= !has;
            }
            if missing {
                out.push(g);
            }
        }
        Ok(out)
    }

    /// The move from a shared agent to copies (C16 part 3, #1417; § 6.3, as
    /// the copy-per-friend spike #1405 § 4 changed it), at every start once
    /// the router runs: each live grant from the shared days gets a
    /// **fresh** copy under the same grant ([`Self::publish`]), nothing
    /// carried over. A card running in the shared agent ends `interrupted`
    /// at the restart pass, which comes after (its session is gone); one
    /// waiting for A's answer ends `runtime_unavailable` when the answer
    /// comes (its context belongs to no copy: `context_left`); one that
    /// waits runs in the new copy.
    /// Then the shared agent's own state goes at once, with no 30-day keep
    /// ([`InstanceRuntime::retire_shared`]): only the friend who held it
    /// (and friends removed before) ever used it. A grant whose copy was
    /// not made (a policy refusal, a rotation hold) is logged and has none:
    /// its cards end `no_copy` and the next start tries again; one whose
    /// create failed has a failed copy, retried as any failed copy is
    /// (`retry_copy`, `instance retry`). A state that could not be removed
    /// is logged and tried again at the next start (nothing left: no call).
    async fn move_from_shared(&self, ops: &GrantOps<'_>) -> Result<(), String> {
        for g in self.unmigrated_grants().map_err(|e| e.to_string())? {
            match self.publish(ops, &g, None, false).await {
                Ok(_) => batonly_core::elog!(
                    "batonly-connector: {}: a copy of its own now, made at the move from the shared agent",
                    g.requester
                ),
                Err(e) => batonly_core::elog!(
                    "batonly-connector: {}: no copy could be made at the move from the shared agent ({e}); its cards are refused until the next start makes one",
                    g.requester
                ),
            }
        }
        if let Err(e) = self.manager.runtime().retire_shared().await {
            batonly_core::elog!(
                "batonly-connector: the shared agent's state from before the copies is not removed yet ({e}); the next start tries again"
            );
        }
        Ok(())
    }

    /// The card's copy facts for `grant` and `agent` (§ 6.1): `None` for a
    /// `shared` agent; else the copy's epoch (`None` when the grant makes
    /// no copy) and the retention days.
    ///
    /// # Errors
    ///
    /// The store can't be read: no card is sent (never one without the
    /// copy's epoch and retention).
    pub(super) fn card_copy(
        &self,
        grant: &Grant,
        agent: &str,
    ) -> Result<Option<super::card::CardCopy>, super::DaemonError> {
        if !self.serves_agent(agent) {
            return Ok(None);
        }
        let epoch = match self
            .manager
            .requester_for(&grant.requester)
            .map_err(store_error)?
        {
            Some(rq) => self
                .store
                .live_instance(&rq, agent)
                .map_err(store_error)?
                .map(|r| r.epoch.as_str().to_owned()),
            None => None,
        };
        Ok(Some(super::card::CardCopy {
            epoch,
            after_revoke_days: self.settings.retain_after_revoke_days,
            after_expiry_days: self.settings.retain_after_expiry_days,
        }))
    }

    // ---- B's commands (§ 4.8) ----

    /// `instance list`: every copy that isn't purged, as JSON.
    ///
    /// # Errors
    ///
    /// Store errors.
    pub(super) fn list(&self) -> Result<Value, super::DaemonError> {
        let all = self.store.unpurged_instances().map_err(store_error)?;
        let rows: Vec<Value> = all
            .iter()
            .map(|r| {
                let devices = self.store.requester_devices(&r.requester_id).ok();
                let peer = devices.and_then(|d| {
                    d.into_iter()
                        .find(|(_, _, until)| until.is_none())
                        .map(|(dev, _, _)| dev.to_string())
                });
                json!({
                    "instance_id": r.instance_id.as_str(),
                    "agent_id": r.agent_id,
                    "requester_id": r.requester_id.as_str(),
                    "peer": peer,
                    "grant_id": r.grant_id,
                    "state": r.state.as_str(),
                    "payer": r.payer.as_str(),
                    "skills": r.skills.skills.iter().map(|s| s.name.clone()).collect::<Vec<_>>(),
                    "bytes_on_disk": r.bytes_on_disk,
                    "last_task_at": r.last_task_at,
                    "keep_until": r.keep_until,
                    "ended": r.ended.map(|e| json!({"reason": e.reason.as_str(), "at": e.at})),
                    "failed": r.failed.as_ref().map(|f| json!({"code": f.code, "params": f.params})),
                    "generation": r.generation,
                })
            })
            .collect();
        Ok(json!({ "instances": rows }))
    }

    /// Whether OpenClaw's gateway has named its version, as the router
    /// reports it (`openclaw_ready`, item 963); `None` for a runtime that
    /// has no such state.
    pub(super) async fn openclaw_ready(&self) -> Option<bool> {
        self.router
            .runtime_status()
            .await
            .and_then(|v| v.get("openclaw_ready").and_then(Value::as_bool))
    }

    /// [`Self::list`] with the runtime's own report (`runtime`: see
    /// [`CopyRouter::runtime_status`]; `null` when it has none), for
    /// `instance list` and B's doctor.
    pub(super) async fn list_with_runtime(&self) -> Result<Value, super::DaemonError> {
        let mut v = self.list()?;
        v["runtime"] = self.router.runtime_status().await.unwrap_or(Value::Null);
        Ok(v)
    }

    /// The copy named by `who`: an instance ID, or a peer (device) ID whose
    /// requester has exactly one copy.
    fn resolve(&self, who: &str) -> Result<InstanceId, super::DaemonError> {
        if let Ok(id) = who.parse::<InstanceId>() {
            return Ok(id);
        }
        let dev: DeviceId = who
            .parse()
            .map_err(|_| super::DaemonError::Peer(format!("no copy or peer {who}")))?;
        let rq = self
            .manager
            .requester_for(&dev)
            .map_err(store_error)?
            .ok_or_else(|| super::DaemonError::Peer(format!("{who} has no copy")))?;
        let mut copies = self.store.instances_of(&rq).map_err(store_error)?;
        match copies.len() {
            1 => Ok(copies.remove(0).instance_id),
            0 => Err(super::DaemonError::Peer(format!("{who} has no copy"))),
            _ => Err(super::DaemonError::Peer(format!(
                "{who} has several copies: name one by its ID (`instance list`)"
            ))),
        }
    }

    /// `instance export`.
    ///
    /// # Errors
    ///
    /// `export_failed`, `out_dir_unsafe`, or no such copy.
    pub(super) async fn export(&self, who: &str, out: &Path) -> Result<Value, super::DaemonError> {
        let id = self.resolve(who)?;
        let e = self
            .manager
            .export(&id, out)
            .await
            .map_err(|e| instance_error(&e))?;
        Ok(json!({"path": e.path, "bytes": e.bytes,
            "warning": "the export holds this person's conversations with your agent: keep it private and delete it when done"}))
    }

    /// `instance reset`.
    ///
    /// # Errors
    ///
    /// `has_open_tasks`, `not_ended`, or the create's errors.
    pub(super) async fn reset(
        &self,
        ops: &GrantOps<'_>,
        who: &str,
    ) -> Result<Value, super::DaemonError> {
        let id = self.resolve(who)?;
        let rec = self
            .manager
            .reset(ops, &id, self.now())
            .await
            .map_err(|e| instance_error(&e))?;
        let peer = self
            .store
            .requester_devices(&rec.requester_id)
            .ok()
            .and_then(|d| d.into_iter().find(|(_, _, u)| u.is_none()))
            .map(|(dev, _, _)| dev.to_string());
        Ok(
            json!({"instance_id": rec.instance_id.as_str(), "state": rec.state.as_str(), "peer": peer}),
        )
    }

    /// `instance purge`.
    ///
    /// # Errors
    ///
    /// `not_ended`, `rotation_held`, `has_open_tasks`.
    pub(super) async fn purge(
        &self,
        ops: &GrantOps<'_>,
        who: &str,
        force: bool,
    ) -> Result<Value, super::DaemonError> {
        let id = self.resolve(who)?;
        let rec = self
            .manager
            .purge(ops, &id, force, self.now())
            .await
            .map_err(|e| instance_error(&e))?;
        Ok(json!({"instance_id": rec.instance_id.as_str(), "state": rec.state.as_str()}))
    }
}

/// An `instance` command's refusal with its § 9 code.
fn instance_error(e: &InstanceError) -> super::DaemonError {
    let params = match e {
        InstanceError::NotEnded { state } => json!({"state": state.as_str()}),
        InstanceError::RotationHeld { keep_until } => json!({"keep_until": keep_until}),
        InstanceError::HasOpenTasks { open_tasks } => json!({"open_tasks": open_tasks}),
        InstanceError::ExportFailed { detail_code } => json!({"detail_code": detail_code}),
        InstanceError::CreateFailed { failure } => {
            json!({"code": failure.code, "params": failure.params})
        }
        InstanceError::DiskLow {
            free_mb,
            min_free_mb,
        } => json!({"free_mb": free_mb, "min_free_mb": min_free_mb}),
        InstanceError::OutDirUnsafe { path } => json!({"path": path}),
        _ => json!({}),
    };
    match e.code() {
        Some(code) => super::DaemonError::Copy {
            code,
            params,
            message: e.to_string(),
        },
        None => super::DaemonError::Peer(e.to_string()),
    }
}

/// The orchestrator's view of the copies ([`CopyGate`]).
#[derive(Debug, Clone)]
pub struct CopiesGate(pub Arc<Copies>);

/// The context key a task B approves runs under (#425, 12c PR 6a): its own,
/// per task, so a B-approved turn never follows content B did not see
/// (the legacy rule of `runtime_context_for`, by the safer reading). It
/// starts with a NUL, which admission refuses in A's `context_id`
/// ([`crate::orchestrator::reserved_context_id`]), so A can't seed it.
fn approved_context_key(task_id: &str) -> String {
    format!("\u{0}approved/{task_id}")
}

/// The requester a task's policy check is asked about. A lookup that fails
/// is not "no requester": a policy that can't be asked refuses (#786,
/// K6A-06).
fn requester_or_refuse(
    found: Result<Option<RequesterId>, InstanceError>,
) -> Result<Option<RequesterId>, TaskReason> {
    found.map_err(|e| {
        batonly_core::elog!(
            "batonly-connector: the requester of a task can't be looked up ({e}); the task is refused"
        );
        TaskReason::RuntimeUnavailable
    })
}

#[async_trait]
impl CopyGate for CopiesGate {
    fn serves(&self, agent_id: &str, mode: Mode) -> bool {
        self.0.serves_agent(agent_id) && matches!(mode, Mode::BHosts | Mode::APaysTokens)
    }

    fn carried_skills(&self, grant: &Grant, agent_id: &str) -> Option<BTreeSet<String>> {
        match self.0.carried_names_for(grant, agent_id) {
            Ok(v) => v,
            Err(e) => {
                batonly_core::elog!(
                    "batonly-connector: the carried skills of {agent_id} for {} could not be read ({e}); refusing named skills until it can be read",
                    grant.requester
                );
                Some(BTreeSet::new())
            }
        }
    }

    fn carried_skills_unreadable(&self, grant: &Grant, agent_id: &str) -> bool {
        self.0.carried_names_for(grant, agent_id).is_err()
    }

    fn check_task(
        &self,
        grant: &Grant,
        agent_id: &str,
        skill_id: Option<&str>,
        mode: Mode,
    ) -> Result<(), TaskReason> {
        let Some(rq) = requester_or_refuse(self.0.manager.requester_for(&grant.requester))? else {
            // No requester: the grant made no copy; the start fails it.
            return Ok(());
        };
        let mut sc = json!({
            "grant_id": grant.grant_id.as_str(),
            "agent_id": agent_id,
            "mode": mode.number(),
        });
        if let Some(s) = skill_id {
            sc["skill_id"] = json!(s);
        }
        let Ok(sidecar) = serde_json::from_value::<TaskSidecar>(sc) else {
            return Ok(());
        };
        self.0
            .policy
            .check_task(&rq, grant, &sidecar)
            .map_err(|r| match r {
                PolicyRefusal::AgentNotShared => TaskReason::AgentNotShared,
                PolicyRefusal::SkillDenied => TaskReason::SkillDenied,
                PolicyRefusal::ModeNotAllowed => TaskReason::ModeNotAllowed,
                PolicyRefusal::CapsExceedGrant => TaskReason::CapsExceedGrant,
            })
    }

    async fn prepare(&self, t: &TaskRecord) -> CopyStart {
        let c = &self.0;
        let r = self.prepare_start(t).await;
        // Who is waiting: a waiter that fails or goes gives its place back.
        match &r {
            CopyStart::Go { .. } => {
                lock(&c.waiting).remove(&t.task_id);
            }
            CopyStart::Wait { .. } => {
                lock(&c.waiting).insert(t.task_id.clone());
            }
            CopyStart::Fail { .. } => {
                if lock(&c.waiting).remove(&t.task_id) {
                    c.router.waiter_gone(&t.task_id).await;
                }
            }
        }
        r
    }

    async fn reap(&self) {
        let c = &self.0;
        let _g = c.profile_ops.lock().await;
        let active: Vec<(String, InstanceId)> = lock(&c.active)
            .iter()
            .map(|(t, i)| (t.clone(), i.clone()))
            .collect();
        for (task, id) in active {
            // Whether it ended, and whether it ran long enough to measure
            // its copy at its end.
            let (ended, long) = match c.store.task(&task) {
                Ok(Some(t)) => (
                    t.state.is_terminal(),
                    matches!((t.started_at, t.terminal_at), (Some(a), Some(b))
                        if b.unix_millis().saturating_sub(a.unix_millis())
                            >= MEASURE_AFTER_TASK_S * 1000),
                ),
                Ok(None) => (true, false),
                Err(_) => (false, false),
            };
            if !ended {
                continue;
            }
            let last = {
                let mut a = lock(&c.active);
                a.remove(&task);
                !a.values().any(|i| i == &id)
            };
            c.router.turn_ended(&id, &task, last).await;
            // The copy may be idle now (`instance_full` applies at an idle
            // point), and a long task's end measures it.
            if last || long {
                c.note_idle(&id, long);
            }
        }
        // A waiting task that is terminal or unknown never runs: the wait's
        // reservation goes back (a store error leaves it for the next tick).
        let waiting: Vec<String> = lock(&c.waiting).iter().cloned().collect();
        for task in waiting {
            let gone = match c.store.task(&task) {
                Ok(Some(t)) => t.state.is_terminal(),
                Ok(None) => true,
                Err(_) => false,
            };
            if gone && lock(&c.waiting).remove(&task) {
                c.router.waiter_gone(&task).await;
            }
        }
    }

    fn owns_context(&self, t: &TaskRecord) -> bool {
        let c = &self.0;
        if t.runtime.context_id.is_empty() {
            return false;
        }
        let Ok(Some(rq)) = c.manager.requester_for(&t.requester) else {
            return false;
        };
        let Ok(Some(rec)) = c.store.live_instance(&rq, &t.agent_id) else {
            return false;
        };
        matches!(
            c.store.instance_for_runtime_context(&t.runtime.context_id),
            Ok(Some(id)) if id == rec.instance_id
        ) && matches!(c.store.copy_context_left(&t.runtime.context_id), Ok(false))
    }

    fn hold_scope(&self, t: &TaskRecord) -> HoldScope {
        let c = &self.0;
        if !c.serves_agent(&t.agent_id) || !matches!(t.mode, Mode::BHosts | Mode::APaysTokens) {
            return HoldScope::Shared;
        }
        // The copy of the task: the one that minted its runtime context, or,
        // before it has one, its requester's live copy of the agent.
        let id = if t.runtime.context_id.is_empty() {
            match c.manager.requester_for(&t.requester) {
                Ok(Some(rq)) => match c.store.live_instance(&rq, &t.agent_id) {
                    Ok(Some(r)) => Some(r.instance_id),
                    _ => None,
                },
                _ => None,
            }
        } else {
            c.store
                .instance_for_runtime_context(&t.runtime.context_id)
                .ok()
                .flatten()
        };
        id.map_or(HoldScope::Unknown, |i| HoldScope::Copy(i.to_string()))
    }

    fn leave_context(&self, runtime_context: &str) {
        if let Err(e) = self.0.store.retire_runtime_context(runtime_context) {
            batonly_core::elog!("batonly-connector: leaving a copy's context: {e}");
        }
    }

    fn may_deliver(&self, t: &TaskRecord) -> bool {
        self.0.store.copy_may_deliver(t)
    }

    fn may_deliver_in(&self, tx: &StoreTx<'_, '_>, t: &TaskRecord) -> bool {
        tx.copy_may_deliver(t)
    }

    fn stopped_tasks(&self, open: &[TaskRecord]) -> Vec<String> {
        let c = &self.0;
        let mut out = Vec::new();
        for t in open {
            // A task that has not started has no turn or session to stop
            // (the start fails it).
            if t.state == TaskState::Submitted
                || !c.serves_agent(&t.agent_id)
                || !matches!(t.mode, Mode::BHosts | Mode::APaysTokens)
                || t.runtime.context_id.is_empty()
            {
                continue;
            }
            // Only a copy that failed, or is gone: a copy that ended its
            // grant has its own end for its tasks. A lookup that fails
            // stops nothing here (the commit gate still refuses).
            let Ok(Some(id)) = c.store.instance_for_runtime_context(&t.runtime.context_id) else {
                continue;
            };
            if matches!(c.store.instance(&id), Ok(Some(r)) if r.state == InstanceState::Failed) {
                out.push(t.task_id.clone());
            }
        }
        out
    }
}

impl CopiesGate {
    /// [`CopyGate::prepare`] before the waiters' bookkeeping.
    #[allow(clippy::too_many_lines)] // one arm per way a start can go
    async fn prepare_start(&self, t: &TaskRecord) -> CopyStart {
        let c = &self.0;
        let fail = |d: &str| CopyStart::Fail {
            detail: d.to_owned(),
        };
        let Ok(Some(rq)) = c.manager.requester_for(&t.requester) else {
            return fail("no_copy");
        };
        // Nothing runs while the requester's key rotation is pending (#694
        // follow-up 1), with or without a runtime context already.
        if !matches!(c.store.rotation_until(&rq), Ok(None)) {
            return fail("rotation_pending");
        }
        let Ok(Some(rec)) = c.store.live_instance(&rq, &t.agent_id) else {
            return fail("no_copy");
        };
        match rec.state {
            InstanceState::Ready => {}
            InstanceState::Creating => {
                return CopyStart::Wait {
                    waiting_on: "runtime_starting",
                    until: None,
                };
            }
            s => return fail(s.as_str()),
        }
        // Admission refuses it; a resubmission, or a task admitted while
        // the agent was shared, is checked here too.
        if crate::orchestrator::reserved_context_id(&t.context_id) {
            return fail("reserved_context_id");
        }
        // A task already holding a runtime context runs only in the copy
        // that minted it, and only while that context isn't left. One not
        // yet sent anywhere whose context was left (another task's lost
        // turn) or is no copy's gets a fresh one in its copy; one of
        // another copy, or already sent, fails.
        let mut fresh = t.runtime.context_id.is_empty();
        if !fresh {
            let ctx = &t.runtime.context_id;
            let ours = match c.store.instance_for_runtime_context(ctx) {
                Ok(Some(id)) if id == rec.instance_id => true,
                Ok(None) => false,
                _ => return fail("context_of_another_copy"),
            };
            let left = ours && !matches!(c.store.copy_context_left(ctx), Ok(false));
            if !ours || left {
                if t.runtime.maybe_submitted() {
                    return fail("context_left");
                }
                fresh = true;
            }
        }
        match c.router.before_turn(&rec, &t.task_id).await {
            TurnGate::Go => {}
            TurnGate::Wait { waiting_on, until } => {
                return CopyStart::Wait { waiting_on, until };
            }
            TurnGate::Fail(d) => return fail(&d),
        }
        let (runtime_context, restarted) = if fresh {
            let key = if t.approves_input {
                let key = approved_context_key(&t.task_id);
                // Its own: the key names this task, and no other open task
                // may hold its runtime context (a retry after a crash
                // between the mint and the task's record finds its own).
                match c.store.instance_context(&rec.instance_id, &key) {
                    Ok(None | Some(None)) => {}
                    Ok(Some(Some(rt))) => {
                        let held = c.store.open_tasks().map_or(true, |open| {
                            open.iter()
                                .any(|o| o.task_id != t.task_id && o.runtime.context_id == rt)
                        });
                        if held {
                            return fail("approved_context_taken");
                        }
                    }
                    Err(_) => return fail("store"),
                }
                key
            } else {
                t.context_id.clone()
            };
            match c.manager.context(&rec.instance_id, &key) {
                Ok(l) => {
                    // An approved task starts fresh in its own context: A is
                    // told when A's conversation had turns in this copy.
                    // (In this copy, or an earlier copy of the requester.)
                    let used = t.approves_input
                        && !matches!(
                            c.store
                                .context_used(&rec.requester_id, &rec.agent_id, &t.context_id),
                            Ok(false)
                        );
                    // A context replaced here (left, or no copy's) starts
                    // over too.
                    let replaced = !t.runtime.context_id.is_empty();
                    (l.runtime_context_id, l.restarted || used || replaced)
                }
                // Not ready (a transition raced this), or the requester's
                // key rotation is pending.
                Err(_) => return fail("not_ready"),
            }
        } else {
            (t.runtime.context_id.clone(), false)
        };
        let _ = c
            .manager
            .record_task(&rec.instance_id, rec.generation, c.now())
            .await;
        {
            // Under the profile lock a reap sees the task only once its
            // turn is started; once per task, however often it is prepared.
            let _g = c.profile_ops.lock().await;
            if let Err(e) = c.start_turn(&rec, &t.task_id).await {
                batonly_core::elog!(
                    "batonly-connector: task {}: its copy's turn could not start ({})",
                    t.task_id,
                    batonly_core::log::untrusted(&e)
                );
                return fail("turn_start_failed");
            }
        }
        CopyStart::Go {
            runtime_context,
            restarted,
        }
    }
}

/// What a call to a copy's adapter is for (#786, K6A-06): serving a task
/// (a submission, or anything that reads its progress or result) needs a
/// copy that is `ready`; ending one (cancel, a presence check) works on a
/// copy that is draining, held or retained too, or its tasks could never
/// end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Use {
    Serving,
    Ending,
}

/// The adapter the orchestrator drives when copies are served: a task's
/// runtime calls go to its copy's adapter, found by the runtime context it
/// was minted in; every other call goes to the shared runtime, unchanged.
/// A submission to a copy names the copy as its agent (the copy's runtime
/// agent: OpenClaw's entry, Hermes's home).
pub struct CopyAdapter {
    shared: Arc<dyn RuntimeAdapter>,
    /// The `per_requester` agents: their Modes 1 and 2 submissions run in a
    /// copy or nowhere.
    agents: BTreeSet<String>,
    router: Arc<dyn CopyRouter>,
    /// The orchestrator's store, set once the orchestrator exists (it is
    /// built with this adapter).
    store: Arc<std::sync::OnceLock<Arc<TaskStore>>>,
}

impl std::fmt::Debug for CopyAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CopyAdapter").finish_non_exhaustive()
    }
}

impl CopyAdapter {
    /// Over `shared`, routing copies' contexts by `store` (set later) to
    /// `router`.
    #[must_use]
    pub fn new(
        shared: Arc<dyn RuntimeAdapter>,
        agents: BTreeSet<String>,
        router: Arc<dyn CopyRouter>,
        store: Arc<std::sync::OnceLock<Arc<TaskStore>>>,
    ) -> Self {
        Self {
            shared,
            agents,
            router,
            store,
        }
    }

    /// The adapter for runtime context `ctx`: its copy's, or the shared
    /// one's for a context no copy minted.
    ///
    /// # Errors
    ///
    /// The lookup failed, or the copy has no adapter: refused, never sent
    /// to the shared runtime.
    fn route(
        &self,
        ctx: &str,
        use_: Use,
    ) -> Result<(Option<InstanceId>, Arc<dyn RuntimeAdapter>), AdapterError> {
        if ctx.is_empty() {
            return Ok((None, Arc::clone(&self.shared)));
        }
        let Some(store) = self.store.get() else {
            return Err(AdapterError::Unavailable("the copies are starting".into()));
        };
        match store.instance_for_runtime_context(ctx) {
            Ok(None) => Ok((None, Arc::clone(&self.shared))),
            // A copy that is gone serves nothing.
            Ok(Some(id)) => {
                let (state, generation) = match store.instance(&id) {
                    Ok(Some(r)) if r.state != InstanceState::Purged => (r.state, r.generation),
                    _ => {
                        return Err(AdapterError::Unavailable(
                            "the requester's copy is gone".into(),
                        ));
                    }
                };
                // A suspended, held, retained or failed copy serves no
                // task and returns no result.
                if use_ == Use::Serving && state != InstanceState::Ready {
                    return Err(AdapterError::Unavailable(
                        "the requester's copy is not serving".into(),
                    ));
                }
                match self.router.adapter(&id) {
                    Some(a) => Ok((
                        Some(id.clone()),
                        Self::guarded(a, use_, store, &id, generation),
                    )),
                    None => Err(AdapterError::Unavailable(
                        "the requester's copy is not served".into(),
                    )),
                }
            }
            Err(e) => Err(AdapterError::Unavailable(format!(
                "the copy of the task can't be looked up: {e}"
            ))),
        }
    }

    /// What a call that serves a task gets of a copy's adapter (G2, layer
    /// a): the adapter wrapped in a [`GuardedAdapter`]. A call that ends a
    /// task (cancel, a presence check) gets the adapter itself.
    fn guarded(
        a: Arc<dyn RuntimeAdapter>,
        use_: Use,
        store: &Arc<TaskStore>,
        id: &InstanceId,
        generation: u64,
    ) -> Arc<dyn RuntimeAdapter> {
        match use_ {
            Use::Serving => Arc::new(GuardedAdapter {
                inner: a,
                store: Arc::clone(store),
                id: id.clone(),
                generation,
            }),
            Use::Ending => a,
        }
    }

    /// [`Self::route`] for a runtime handle: a handle whose context maps to
    /// no copy but whose session key names one is refused, never sent to
    /// the shared runtime.
    fn route_handle(
        &self,
        h: &RuntimeHandle,
        use_: Use,
    ) -> Result<(Option<InstanceId>, Arc<dyn RuntimeAdapter>), AdapterError> {
        let r = self.route(&h.context_id, use_)?;
        // A session key that names a copy must name the copy the context
        // routes to.
        if let Some(k) = h.session_key.as_deref()
            && k.contains(InstanceId::PREFIX)
            && key_copy(k).is_none_or(|named| r.0.as_ref() != Some(&named))
        {
            return Err(AdapterError::Unavailable(
                "the handle's session key and context name different copies".into(),
            ));
        }
        Ok(r)
    }

    /// The adapter for a session key: a copy's when the key names one
    /// (its runtime agent is the copy), the shared one's otherwise; a key
    /// that looks like a copy's but names none is refused.
    fn by_key(&self, key: &str, use_: Use) -> Result<Arc<dyn RuntimeAdapter>, AdapterError> {
        if let Some(id) = key_copy(key) {
            // A copy that is gone serves nothing, nor one that is not
            // ready for serving, as in `route`.
            let rec = self.store.get().and_then(|s| match s.instance(&id) {
                Ok(Some(r)) if r.state != InstanceState::Purged => Some(r),
                _ => None,
            });
            let (Some(rec), Some(store)) = (rec, self.store.get()) else {
                return Err(AdapterError::Unavailable(
                    "the requester's copy is gone".into(),
                ));
            };
            if use_ == Use::Serving && rec.state != InstanceState::Ready {
                return Err(AdapterError::Unavailable(
                    "the requester's copy is not serving".into(),
                ));
            }
            return self
                .router
                .adapter(&id)
                .map(|a| Self::guarded(a, use_, store, &id, rec.generation))
                .ok_or_else(|| {
                    AdapterError::Unavailable("the requester's copy is not served".into())
                });
        }
        if key.contains(InstanceId::PREFIX) {
            return Err(AdapterError::Unavailable(
                "a copy's session key names no copy".into(),
            ));
        }
        Ok(Arc::clone(&self.shared))
    }

    fn for_sub(
        &self,
        sub: &RuntimeSubmission,
    ) -> Result<(RuntimeSubmission, Arc<dyn RuntimeAdapter>), AdapterError> {
        let (id, a) = self.route(&sub.runtime_context_id, Use::Serving)?;
        // Fail closed: a copy's task never goes to the shared runtime.
        if id.is_none()
            && self.agents.contains(&sub.agent_id)
            && matches!(sub.mode, Mode::BHosts | Mode::APaysTokens)
        {
            return Err(AdapterError::Unavailable(
                "the task's context is in no copy of the requester".into(),
            ));
        }
        let mut sub = sub.clone();
        if let Some(id) = id {
            id.as_str().clone_into(&mut sub.agent_id);
        }
        Ok((sub, a))
    }
}

#[async_trait]
impl RuntimeAdapter for CopyAdapter {
    fn info(&self) -> RuntimeInfo {
        self.shared.info()
    }
    fn capabilities(&self) -> AdapterCapabilities {
        self.shared.capabilities()
    }
    async fn readiness(&self) -> Readiness {
        self.shared.readiness().await
    }
    fn warm_up_detail(&self) -> Option<String> {
        self.shared.warm_up_detail()
    }
    fn subscription_check(&self) -> Option<crate::runtime::SubscriptionCheck> {
        self.shared.subscription_check()
    }
    fn session_key(&self, submission: &RuntimeSubmission) -> Option<String> {
        let (sub, a) = self.for_sub(submission).ok()?;
        a.session_key(&sub)
    }
    async fn submit(&self, submission: RuntimeSubmission) -> Result<RuntimeHandle, AdapterError> {
        let (sub, a) = self.for_sub(&submission)?;
        a.submit(sub).await
    }
    async fn status(&self, handle: &RuntimeHandle) -> Result<RuntimeUpdate, AdapterError> {
        self.route_handle(handle, Use::Serving)?
            .1
            .status(handle)
            .await
    }
    async fn subscribe(
        &self,
        handle: &RuntimeHandle,
    ) -> Result<Option<mpsc::Receiver<RuntimeUpdate>>, AdapterError> {
        self.route_handle(handle, Use::Serving)?
            .1
            .subscribe(handle)
            .await
    }
    async fn cancel(&self, handle: &RuntimeHandle) -> Result<CancelOutcome, AdapterError> {
        self.route_handle(handle, Use::Ending)?
            .1
            .cancel(handle)
            .await
    }
    async fn lookup(&self, handle: &RuntimeHandle) -> Result<TaskPresence, AdapterError> {
        self.route_handle(handle, Use::Ending)?
            .1
            .lookup(handle)
            .await
    }
    async fn follow_session(&self, session_key: &str) -> Result<SessionRecovery, AdapterError> {
        self.by_key(session_key, Use::Serving)?
            .follow_session(session_key)
            .await
    }
    async fn follow_task(
        &self,
        session_key: &str,
        handle: Option<&RuntimeHandle>,
    ) -> Result<SessionRecovery, AdapterError> {
        match handle {
            Some(h) => {
                self.route_handle(h, Use::Serving)?
                    .1
                    .follow_task(session_key, handle)
                    .await
            }
            None => {
                self.by_key(session_key, Use::Serving)?
                    .follow_task(session_key, None)
                    .await
            }
        }
    }
    async fn after_unrequested_cancel(
        &self,
        handle: &RuntimeHandle,
    ) -> Result<SessionRecovery, AdapterError> {
        self.route_handle(handle, Use::Serving)?
            .1
            .after_unrequested_cancel(handle)
            .await
    }
    fn lost_turn_blocks_context(&self) -> bool {
        self.shared.lost_turn_blocks_context()
    }
    fn one_turn_per_context(&self) -> bool {
        self.shared.one_turn_per_context()
    }
    async fn context_idle(
        &self,
        session_key: Option<&str>,
        handle: Option<&RuntimeHandle>,
    ) -> Option<bool> {
        match handle {
            Some(h) => {
                self.route_handle(h, Use::Ending)
                    .ok()?
                    .1
                    .context_idle(session_key, handle)
                    .await
            }
            None => match session_key {
                Some(k) => {
                    self.by_key(k, Use::Ending)
                        .ok()?
                        .context_idle(session_key, None)
                        .await
                }
                None => self.shared.context_idle(None, None).await,
            },
        }
    }
    async fn drop_peer(&self, peer: &DeviceId) -> Result<(), AdapterError> {
        self.shared.drop_peer(peer).await
    }
    async fn erase_friend_sessions(
        &self,
        peer: &DeviceId,
        session_keys: &[String],
        whole_peer: bool,
    ) -> Result<(), AdapterError> {
        self.shared
            .erase_friend_sessions(peer, session_keys, whole_peer)
            .await
    }
    async fn provision_peer(&self, peer: &DeviceId) -> Result<(), AdapterError> {
        self.shared.provision_peer(peer).await
    }
    fn provision_restarts(&self, peer: &DeviceId) -> bool {
        self.shared.provision_restarts(peer)
    }
    fn file_limits(&self) -> Option<FileLimits> {
        self.shared.file_limits()
    }
    async fn stop(&self) {
        self.shared.stop().await;
    }
}

/// How many updates a guarded stream holds between the runtime and the
/// orchestrator: a small buffer, so a copy that stops serving has little
/// in flight (and the commit gate refuses what is).
const PUMP_BUFFER: usize = 4;

/// A copy's adapter as the orchestrator is handed it for a call that serves
/// a task (G2, layer a: an early exit; the commit gate,
/// [`CopyGate::may_deliver_in`], is the authoritative check). It re-reads
/// the copy from the store **at each call**: a `status` answered after the
/// copy stopped serving is refused, and a stream goes through a pump that
/// reads the copy again before each update and drops it (closing the
/// stream, so the orchestrator falls back to `status`, which is refused)
/// unless the copy is still `ready` **under the generation the stream was
/// opened on**. A store error counts as not serving. Everything else goes to
/// the copy's adapter unchanged.
struct GuardedAdapter {
    inner: Arc<dyn RuntimeAdapter>,
    store: Arc<TaskStore>,
    id: InstanceId,
    /// The copy's generation when this adapter was handed out.
    generation: u64,
}

impl GuardedAdapter {
    fn serving(&self) -> bool {
        serving_generation(&self.store, &self.id) == Some(self.generation)
    }
}

fn stopped_serving() -> AdapterError {
    AdapterError::Unavailable("the requester's copy is not serving".into())
}

#[async_trait]
impl RuntimeAdapter for GuardedAdapter {
    fn info(&self) -> RuntimeInfo {
        self.inner.info()
    }
    fn capabilities(&self) -> AdapterCapabilities {
        self.inner.capabilities()
    }
    async fn readiness(&self) -> Readiness {
        self.inner.readiness().await
    }
    fn warm_up_detail(&self) -> Option<String> {
        self.inner.warm_up_detail()
    }
    fn subscription_check(&self) -> Option<crate::runtime::SubscriptionCheck> {
        self.inner.subscription_check()
    }
    fn session_key(&self, submission: &RuntimeSubmission) -> Option<String> {
        self.inner.session_key(submission)
    }
    async fn submit(&self, submission: RuntimeSubmission) -> Result<RuntimeHandle, AdapterError> {
        self.inner.submit(submission).await
    }
    async fn status(&self, handle: &RuntimeHandle) -> Result<RuntimeUpdate, AdapterError> {
        if !self.serving() {
            return Err(stopped_serving());
        }
        let u = self.inner.status(handle).await?;
        // The answer may have waited (OpenClaw holds a result up to 60 s):
        // the copy is read again before it is handed on.
        if self.serving() {
            Ok(u)
        } else {
            Err(stopped_serving())
        }
    }
    async fn subscribe(
        &self,
        handle: &RuntimeHandle,
    ) -> Result<Option<mpsc::Receiver<RuntimeUpdate>>, AdapterError> {
        if !self.serving() {
            return Err(stopped_serving());
        }
        let Some(mut rx) = self.inner.subscribe(handle).await? else {
            return Ok(None);
        };
        let (tx, out) = mpsc::channel(PUMP_BUFFER);
        let (store, id, generation) = (Arc::clone(&self.store), self.id.clone(), self.generation);
        tokio::spawn(async move {
            loop {
                // The orchestrator dropping its end ends the pump at once,
                // not at the runtime's next update.
                let u = tokio::select! {
                    () = tx.closed() => break,
                    u = rx.recv() => match u {
                        Some(u) => u,
                        None => break,
                    },
                };
                // Read before each update, after it has waited in the
                // runtime's stream: a change (state, rotation, the mapping,
                // the generation) or a store error ends the stream.
                if serving_generation(&store, &id) != Some(generation) {
                    break;
                }
                if tx.send(u).await.is_err() {
                    break;
                }
            }
        });
        Ok(Some(out))
    }
    async fn cancel(&self, handle: &RuntimeHandle) -> Result<CancelOutcome, AdapterError> {
        self.inner.cancel(handle).await
    }
    async fn lookup(&self, handle: &RuntimeHandle) -> Result<TaskPresence, AdapterError> {
        self.inner.lookup(handle).await
    }
    async fn follow_session(&self, session_key: &str) -> Result<SessionRecovery, AdapterError> {
        self.inner.follow_session(session_key).await
    }
    async fn follow_task(
        &self,
        session_key: &str,
        handle: Option<&RuntimeHandle>,
    ) -> Result<SessionRecovery, AdapterError> {
        self.inner.follow_task(session_key, handle).await
    }
    async fn after_unrequested_cancel(
        &self,
        handle: &RuntimeHandle,
    ) -> Result<SessionRecovery, AdapterError> {
        self.inner.after_unrequested_cancel(handle).await
    }
    fn lost_turn_blocks_context(&self) -> bool {
        self.inner.lost_turn_blocks_context()
    }
    fn one_turn_per_context(&self) -> bool {
        self.inner.one_turn_per_context()
    }
    async fn context_idle(
        &self,
        session_key: Option<&str>,
        handle: Option<&RuntimeHandle>,
    ) -> Option<bool> {
        self.inner.context_idle(session_key, handle).await
    }
    async fn drop_peer(&self, peer: &DeviceId) -> Result<(), AdapterError> {
        self.inner.drop_peer(peer).await
    }
    async fn erase_friend_sessions(
        &self,
        peer: &DeviceId,
        session_keys: &[String],
        whole_peer: bool,
    ) -> Result<(), AdapterError> {
        self.inner
            .erase_friend_sessions(peer, session_keys, whole_peer)
            .await
    }
    async fn provision_peer(&self, peer: &DeviceId) -> Result<(), AdapterError> {
        self.inner.provision_peer(peer).await
    }
    fn provision_restarts(&self, peer: &DeviceId) -> bool {
        self.inner.provision_restarts(peer)
    }
    fn file_limits(&self) -> Option<FileLimits> {
        self.inner.file_limits()
    }
    fn routes_mode3(&self) -> bool {
        self.inner.routes_mode3()
    }
    fn has_mode3_attempt(&self, task_id: &str) -> bool {
        self.inner.has_mode3_attempt(task_id)
    }
    // `stop` stays the default: the connector stops the shared adapter, and
    // a copy's adapter is the router's to stop.
}

/// The copy a session key names (its runtime agent or peer), if any.
fn key_copy(key: &str) -> Option<InstanceId> {
    key.split(':').find_map(|p| p.parse::<InstanceId>().ok())
}

/// Where the fake runtime's copies live: `<connector dir>/batonly-shared/
/// instances/fake`, its quarantine beside it.
///
/// # Errors
///
/// As [`Namespace::new`].
pub fn fake_namespace(connector_dir: &Path) -> std::io::Result<Namespace> {
    let root: PathBuf = connector_dir.join("batonly-shared").join("instances");
    std::fs::create_dir_all(&root)?;
    Namespace::new(root.join("fake"), root.join("fake-orphans"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instances::runtime::FakeInstanceRuntime;
    use std::time::Duration;

    /// #694 follow-up 1 in the task path: a task of a copy doesn't start
    /// while its requester's key rotation is pending, whether or not it
    /// holds a runtime context already.
    #[tokio::test]
    async fn no_task_of_a_copy_starts_while_its_rotation_is_pending() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(TaskStore::open(&dir.path().join("tasks.sqlite")).unwrap());
        let fake = crate::runtime::fake::FakeAdapter::new(
            crate::runtime::fake::openclaw_like(),
            Arc::new(crate::clock::SystemClock),
        );
        let setup = CopiesSetup::new(
            ["research".to_owned()],
            Arc::new(FakeInstanceRuntime::new()),
            Arc::new(FakeCopyRouter::new(Arc::new(fake))),
            fake_namespace(dir.path()).unwrap(),
        );
        let grant_ops = Arc::new(tokio::sync::Mutex::new(()));
        let c = Arc::new(
            Copies::new(
                setup,
                Arc::clone(&store),
                Arc::new(crate::clock::SystemClock),
                Arc::clone(&grant_ops),
            )
            .unwrap(),
        );
        let gate = CopiesGate(Arc::clone(&c));
        let mut t =
            crate::store::tests::record("t1", "m1", batonly_core::a2a::TaskState::Submitted);
        t.agent_id = "research".into();
        t.mode = Mode::BHosts;
        let now = Timestamp::now();
        let rec = {
            let ops = GrantOps::new(grant_ops.lock().await);
            let rq = c.manager.mint_requester(&ops, &t.requester, now).unwrap();
            c.manager
                .create_or_reattach(
                    &ops,
                    &rq,
                    "research",
                    &t.grant_id,
                    Payer::Provider,
                    CarriedSkills::default(),
                    false,
                    now,
                )
                .await
                .unwrap()
        };
        t.runtime.context_id.clear();
        let CopyStart::Go {
            runtime_context, ..
        } = gate.prepare(&t).await
        else {
            panic!("a ready copy starts the task")
        };
        store
            .start_rotation(&rec.requester_id, now.plus_seconds(3600))
            .unwrap();
        // With the context it got, and without one.
        t.runtime.context_id = runtime_context;
        assert!(matches!(gate.prepare(&t).await, CopyStart::Fail { .. }));
        t.runtime.context_id.clear();
        assert!(matches!(gate.prepare(&t).await, CopyStart::Fail { .. }));
    }

    /// Second review, item 2: a handle in a copy's context that was left
    /// (or whose copy is gone) never goes to the shared runtime: to the
    /// copy's adapter, or refused.
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one scenario, step by step
    async fn a_handle_in_a_left_copy_context_never_reaches_the_shared_runtime() {
        use crate::runtime::fake::{FakeAdapter, openclaw_like};
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(TaskStore::open(&dir.path().join("tasks.sqlite")).unwrap());
        let clock: Arc<dyn Clock> = Arc::new(crate::clock::SystemClock);
        let (shared, copy) = (
            FakeAdapter::new(openclaw_like(), Arc::clone(&clock)),
            FakeAdapter::new(openclaw_like(), Arc::clone(&clock)),
        );
        let router: Arc<dyn CopyRouter> = Arc::new(FakeCopyRouter::new(Arc::new(copy.clone())));
        let setup = CopiesSetup::new(
            ["research".to_owned()],
            Arc::new(FakeInstanceRuntime::new()),
            Arc::clone(&router),
            fake_namespace(dir.path()).unwrap(),
        );
        let grant_ops = Arc::new(tokio::sync::Mutex::new(()));
        let c = Arc::new(
            Copies::new(setup, Arc::clone(&store), clock, Arc::clone(&grant_ops)).unwrap(),
        );
        let gate = CopiesGate(Arc::clone(&c));
        let mut t =
            crate::store::tests::record("t1", "m1", batonly_core::a2a::TaskState::Submitted);
        t.agent_id = "research".into();
        t.mode = Mode::BHosts;
        t.runtime.context_id.clear();
        let now = Timestamp::now();
        let rec = {
            let ops = GrantOps::new(grant_ops.lock().await);
            let rq = c.manager.mint_requester(&ops, &t.requester, now).unwrap();
            c.manager
                .create_or_reattach(
                    &ops,
                    &rq,
                    "research",
                    &t.grant_id,
                    Payer::Provider,
                    CarriedSkills::default(),
                    false,
                    now,
                )
                .await
                .unwrap()
        };
        let CopyStart::Go {
            runtime_context, ..
        } = gate.prepare(&t).await
        else {
            panic!("go")
        };
        let cell = Arc::new(std::sync::OnceLock::new());
        let _ = cell.set(Arc::clone(&store));
        let adapter = CopyAdapter::new(
            Arc::new(shared.clone()),
            ["research".to_owned()].into(),
            router,
            cell,
        );
        let handle = |ctx: &str, key: Option<&str>| RuntimeHandle {
            task_id: "rt-1".into(),
            context_id: ctx.into(),
            session_key: key.map(str::to_owned),
        };
        // Left: still the copy's.
        store.retire_runtime_context(&runtime_context).unwrap();
        assert!(store.copy_context_left(&runtime_context).unwrap());
        let _ = adapter.cancel(&handle(&runtime_context, None)).await;
        let _ = adapter.status(&handle(&runtime_context, None)).await;
        assert_eq!(copy.cancel_calls(), ["rt-1"]);
        assert_eq!(
            shared.cancel_calls(),
            Vec::<String>::new(),
            "never the shared runtime"
        );
        // The copy's context with a session key naming another copy:
        // refused.
        let other = format!("agent:{}:a2a:default:direct:x:y", InstanceId::mint());
        assert!(
            adapter
                .cancel(&handle(&runtime_context, Some(&other)))
                .await
                .is_err()
        );
        assert_eq!(copy.cancel_calls(), ["rt-1"]);
        // No copy's context, but a copy's session key: refused.
        let key = format!("agent:{}:a2a:default:direct:x:y", rec.instance_id);
        assert!(adapter.cancel(&handle("other", Some(&key))).await.is_err());
        assert_eq!(shared.cancel_calls(), Vec::<String>::new());
        // The copy gone: refused.
        {
            let ops = GrantOps::new(grant_ops.lock().await);
            c.manager
                .forget_device(&ops, &t.requester, now)
                .await
                .unwrap();
        }
        assert!(
            adapter
                .cancel(&handle(&runtime_context, None))
                .await
                .is_err()
        );
        // A session key alone naming the gone copy: refused too.
        assert!(adapter.follow_session(&key).await.is_err());
        assert_eq!(shared.cancel_calls(), Vec::<String>::new());
        assert_eq!(copy.cancel_calls(), ["rt-1"]);
        // No task names the left context: the sweep forgets it.
        assert_eq!(store.prune_left_contexts().unwrap(), 1);
        assert!(!store.copy_context_left(&runtime_context).unwrap());
    }

    /// #786, K6A-06: a requester lookup that fails refuses the task; no
    /// requester is not a refusal (the start fails that task itself).
    #[test]
    fn a_failed_requester_lookup_refuses_the_task() {
        assert_eq!(requester_or_refuse(Ok(None)), Ok(None));
        assert_eq!(
            requester_or_refuse(Err(InstanceError::Stale)),
            Err(TaskReason::RuntimeUnavailable)
        );
    }

    /// One ready copy with a started task context, as the tests above set
    /// one up: the copies, the store, the copy's and the shared fakes, the
    /// gate's task and its context.
    #[allow(clippy::type_complexity)]
    async fn ready_copy(
        dir: &Path,
    ) -> (
        Arc<Copies>,
        Arc<TaskStore>,
        Arc<tokio::sync::Mutex<()>>,
        crate::runtime::fake::FakeAdapter,
        crate::runtime::fake::FakeAdapter,
        Arc<dyn CopyRouter>,
        TaskRecord,
        InstanceRecord,
        String,
    ) {
        use crate::runtime::fake::{FakeAdapter, openclaw_like};
        let store = Arc::new(TaskStore::open(&dir.join("tasks.sqlite")).unwrap());
        let clock: Arc<dyn Clock> = Arc::new(crate::clock::SystemClock);
        let (shared, copy) = (
            FakeAdapter::new(openclaw_like(), Arc::clone(&clock)),
            FakeAdapter::new(openclaw_like(), Arc::clone(&clock)),
        );
        let router: Arc<dyn CopyRouter> = Arc::new(FakeCopyRouter::new(Arc::new(copy.clone())));
        let setup = CopiesSetup::new(
            ["research".to_owned()],
            Arc::new(FakeInstanceRuntime::new()),
            Arc::clone(&router),
            fake_namespace(dir).unwrap(),
        );
        let grant_ops = Arc::new(tokio::sync::Mutex::new(()));
        let c = Arc::new(
            Copies::new(setup, Arc::clone(&store), clock, Arc::clone(&grant_ops)).unwrap(),
        );
        let gate = CopiesGate(Arc::clone(&c));
        let mut t = crate::store::tests::record("t1", "m1", batonly_core::a2a::TaskState::Working);
        t.agent_id = "research".into();
        t.mode = Mode::BHosts;
        t.runtime.context_id.clear();
        let now = Timestamp::now();
        let rec = {
            let ops = GrantOps::new(grant_ops.lock().await);
            let rq = c.manager.mint_requester(&ops, &t.requester, now).unwrap();
            c.manager
                .create_or_reattach(
                    &ops,
                    &rq,
                    "research",
                    &t.grant_id,
                    Payer::Provider,
                    CarriedSkills::default(),
                    false,
                    now,
                )
                .await
                .unwrap()
        };
        let CopyStart::Go {
            runtime_context, ..
        } = gate.prepare(&t).await
        else {
            panic!("go")
        };
        (
            c,
            store,
            grant_ops,
            shared,
            copy,
            router,
            t,
            rec,
            runtime_context,
        )
    }

    /// #786 (a): an open task whose context was left when its requester
    /// ended still counts for its copy, so the copy is not drained under
    /// it.
    #[tokio::test]
    async fn an_open_task_in_a_context_left_at_the_requesters_end_keeps_its_copy_open() {
        let dir = tempfile::tempdir().unwrap();
        let (c, store, grant_ops, _, _, _, mut t, rec, ctx) = ready_copy(dir.path()).await;
        t.runtime.context_id.clone_from(&ctx);
        store.insert_task(&t, &[]).unwrap();
        let host = StoreHost {
            store: Arc::clone(&store),
        };
        assert_eq!(host.open_tasks(&rec.instance_id), 1);
        {
            let ops = GrantOps::new(grant_ops.lock().await);
            c.manager
                .forget_device(&ops, &t.requester, Timestamp::now())
                .await
                .unwrap();
        }
        assert!(
            store.copy_context_left(&ctx).unwrap(),
            "the context was left at the requester's end"
        );
        assert_eq!(
            host.open_tasks(&rec.instance_id),
            1,
            "the open task still counts for its copy"
        );
        assert_ne!(
            store.instance(&rec.instance_id).unwrap().unwrap().state,
            InstanceState::Purged,
            "not purged under an open task"
        );
    }

    /// #786, K6A-06: a copy that is not `ready` (suspended, here) is handed
    /// out to end its tasks, never to serve one or return a result.
    #[tokio::test]
    async fn a_copy_that_is_not_ready_ends_tasks_but_serves_none() {
        let dir = tempfile::tempdir().unwrap();
        let (c, store, grant_ops, shared, copy, router, t, rec, ctx) = ready_copy(dir.path()).await;
        let cell = Arc::new(std::sync::OnceLock::new());
        let _ = cell.set(Arc::clone(&store));
        let adapter = CopyAdapter::new(
            Arc::new(shared.clone()),
            ["research".to_owned()].into(),
            router,
            cell,
        );
        let h = RuntimeHandle {
            task_id: "rt-1".into(),
            context_id: ctx.clone(),
            session_key: None,
        };
        // Ready: the call reaches the copy (which does not know the task).
        let ready = adapter.status(&h).await.unwrap_err().to_string();
        assert!(!ready.contains("not serving"), "{ready}");
        {
            let ops = GrantOps::new(grant_ops.lock().await);
            c.manager
                .suspend(
                    &ops,
                    &rec.instance_id,
                    crate::instances::Ended {
                        reason: crate::instances::EndReason::Revoked,
                        at: Timestamp::now(),
                    },
                    Timestamp::now(),
                )
                .await
                .unwrap();
        }
        assert_eq!(
            store.instance(&rec.instance_id).unwrap().unwrap().state,
            InstanceState::Suspended
        );
        // Suspended: no result, no new task...
        let refused = |e: AdapterError| {
            assert!(e.to_string().contains("not serving"), "{e}");
        };
        refused(adapter.status(&h).await.unwrap_err());
        refused(adapter.subscribe(&h).await.unwrap_err());
        let key = format!("agent:{}:a2a:default:direct:x:y", rec.instance_id);
        refused(adapter.follow_session(&key).await.unwrap_err());
        refused(adapter.follow_task("k", Some(&h)).await.unwrap_err());
        let sub = RuntimeSubmission {
            task_id: "t1".into(),
            agent_id: "research".into(),
            peer: t.requester.clone(),
            mode: Mode::BHosts,
            runtime_context_id: ctx.clone(),
            message: batonly_core::a2a::Message {
                message_id: "m".into(),
                context_id: Some(ctx),
                task_id: None,
                role: batonly_core::a2a::Role::User,
                parts: vec![batonly_core::a2a::Part::text("hi")],
                metadata: None,
                extensions: vec![],
                reference_task_ids: vec![],
            },
            files: vec![],
            accepted_output_modes: vec![],
            still_live: crate::runtime::LiveCheck::default(),
            continues: None,
        };
        refused(adapter.submit(sub).await.unwrap_err());
        assert!(copy.submissions().is_empty(), "nothing reached the copy");
        // ...but it can still be asked to end its task.
        refused(adapter.after_unrequested_cancel(&h).await.unwrap_err());
        // Ending calls still reach the copy: what the copy answers directly
        // is what the adapter answers (a refusal would differ).
        assert_eq!(
            format!("{:?}", adapter.lookup(&h).await),
            format!("{:?}", copy.lookup(&h).await)
        );
        assert_eq!(
            adapter.context_idle(None, Some(&h)).await,
            copy.context_idle(None, Some(&h)).await
        );
        assert!(copy.context_idle(None, Some(&h)).await.is_some());
        assert!(adapter.route_handle(&h, Use::Ending).is_ok());
        assert!(adapter.route_handle(&h, Use::Serving).is_err());
        let _ = adapter.cancel(&h).await;
        assert_eq!(copy.cancel_calls(), ["rt-1"]);
        assert_eq!(shared.cancel_calls(), Vec::<String>::new());
    }

    // ---- 12c PR 6a2, B1a: the router's seams ----

    /// Copies over a fake router, with `retain` days of revoke retention.
    struct Rig {
        c: Arc<Copies>,
        gate: CopiesGate,
        store: Arc<TaskStore>,
        ops: Arc<tokio::sync::Mutex<()>>,
        router: Arc<FakeCopyRouter>,
    }

    /// A live grant in the store (the example's, so its ID is the one the
    /// copies here are made under).
    fn put_live_grant(store: &TaskStore) {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/protocol/examples/grant.valid.json"
        );
        let v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let mut g = Grant::from_value(&v).unwrap();
        g.expires_at = Some(Timestamp::now().plus_seconds(86_400));
        store.put_grant(&g).unwrap();
    }

    fn rig_in(dir: &Path, retain: u32) -> Rig {
        rig_with(dir, retain, 0)
    }

    fn rig_with(dir: &Path, retain: u32, fail_marks: u32) -> Rig {
        rig_setup(dir, |setup| {
            setup.settings.retain_after_revoke_days = retain;
            setup.fail_marks = fail_marks;
        })
    }

    /// A rig whose setup `f` adjusts (settings, skills).
    fn rig_setup(dir: &Path, f: impl FnOnce(&mut CopiesSetup)) -> Rig {
        let store = Arc::new(TaskStore::open(&dir.join("tasks.sqlite")).unwrap());
        let clock: Arc<dyn Clock> = Arc::new(crate::clock::SystemClock);
        let fake = crate::runtime::fake::FakeAdapter::new(
            crate::runtime::fake::openclaw_like(),
            Arc::clone(&clock),
        );
        let router = Arc::new(FakeCopyRouter::new(Arc::new(fake)));
        let mut setup = CopiesSetup::new(
            ["research".to_owned()],
            Arc::new(FakeInstanceRuntime::new()),
            router.clone(),
            fake_namespace(dir).unwrap(),
        );
        f(&mut setup);
        let ops = Arc::new(tokio::sync::Mutex::new(()));
        put_live_grant(&store);
        let c = Arc::new(Copies::new(setup, Arc::clone(&store), clock, Arc::clone(&ops)).unwrap());
        Rig {
            gate: CopiesGate(Arc::clone(&c)),
            c,
            store,
            ops,
            router,
        }
    }

    fn device(n: u8) -> DeviceId {
        batonly_core::crypto::DeviceKey::from_seed(&[n; 32]).device_id()
    }

    /// A ready copy of `dev` for `research`, paid by `payer`.
    async fn copy_of(r: &Rig, dev: &DeviceId, payer: Payer) -> InstanceRecord {
        let ops = GrantOps::new(r.ops.lock().await);
        let now = Timestamp::now();
        let rq = r.c.manager.mint_requester(&ops, dev, now).unwrap();
        r.c.manager
            .create_or_reattach(
                &ops,
                &rq,
                "research",
                &"019a7a3e-4000-7000-8000-000000000001".parse().unwrap(),
                payer,
                CarriedSkills::default(),
                false,
                now,
            )
            .await
            .unwrap()
    }

    /// #44: a copy record that cannot be read must fail closed for named
    /// skills (`skill_unknown`), never fall back to the connector-wide
    /// loaded set (which could admit or wait on a skill outside the copy).
    #[tokio::test]
    async fn unreadable_copy_record_refuses_named_skills() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 0);
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/protocol/examples/grant.valid.json"
        );
        let v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let grant = Grant::from_value(&v).unwrap();
        let _copy = copy_of(&r, &grant.requester, Payer::Provider).await;
        // Break the copy-record table under the running store, as a
        // damaged store would when the record is read.
        let db = rusqlite::Connection::open(dir.path().join("tasks.sqlite")).unwrap();
        db.execute_batch("PRAGMA foreign_keys = OFF; DROP TABLE instances;")
            .unwrap();
        let carried = r.gate.carried_skills(&grant, "research");
        assert!(
            carried.is_some(),
            "a broken copy record must not fall back to the loaded set"
        );
        assert!(carried.unwrap().is_empty());
        assert!(r.gate.carried_skills_unreadable(&grant, "research"));
    }

    /// A submitted task of `dev` (stored), in `mode`.
    fn task_of(r: &Rig, id: &str, dev: &DeviceId, mode: Mode) -> TaskRecord {
        let t = task_unstored(id, dev, mode);
        r.store.insert_task(&t, &[]).unwrap();
        t
    }

    /// [`task_of`] not in the store (a task the store has never heard of).
    fn task_unstored(id: &str, dev: &DeviceId, mode: Mode) -> TaskRecord {
        let mut t = crate::store::tests::record(
            id,
            &format!("m-{id}"),
            batonly_core::a2a::TaskState::Submitted,
        );
        t.requester = dev.clone();
        t.mode = mode;
        t.runtime.context_id.clear();
        t.context_id = format!("c-{id}");
        t
    }

    fn end_task(r: &Rig, id: &str) {
        r.store
            .update_task(id, |t| {
                t.state = batonly_core::a2a::TaskState::Failed;
                Some(Vec::new())
            })
            .unwrap();
    }

    /// P6A2-03: a task that stays `SUBMITTED` is prepared at every tick; its
    /// turn is started once, so a router counting open turns (Hermes)
    /// returns to zero when the task ends, the copy's profile is disabled
    /// and nothing leaks.
    #[tokio::test]
    async fn a_task_prepared_again_and_again_starts_its_turn_once() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 0);
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        let t = task_of(&r, "t1", &device(1), Mode::BHosts);
        for _ in 0..10 {
            assert!(matches!(r.gate.prepare(&t).await, CopyStart::Go { .. }));
        }
        assert_eq!(r.router.turn_starts_of("t1"), 1);
        assert_eq!(r.router.open_turns(&rec.instance_id), 1);
        // A second task of the copy counts for itself.
        let t2 = task_of(&r, "t2", &device(1), Mode::BHosts);
        assert!(matches!(r.gate.prepare(&t2).await, CopyStart::Go { .. }));
        assert!(matches!(r.gate.prepare(&t2).await, CopyStart::Go { .. }));
        assert_eq!(r.router.open_turns(&rec.instance_id), 2);
        end_task(&r, "t1");
        r.gate.reap().await;
        assert_eq!(r.router.open_turns(&rec.instance_id), 1);
        assert!(
            r.router
                .profile_calls()
                .iter()
                .all(|c| !c.starts_with("disable"))
        );
        end_task(&r, "t2");
        r.gate.reap().await;
        r.gate.reap().await;
        assert_eq!(r.router.open_turns(&rec.instance_id), 0, "no leaked slot");
        assert_eq!(
            r.router
                .profile_calls()
                .iter()
                .filter(|c| c.starts_with("disable"))
                .count(),
            1,
            "the profile is disabled once, at the last task"
        );
    }

    /// GAP-4: a turn the router can't start fails the task (resubmittable)
    /// and leaves nothing in `active`; the next try starts it.
    #[tokio::test]
    async fn a_turn_the_router_cannot_start_fails_the_task_and_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 0);
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        let t = task_of(&r, "t1", &device(1), Mode::BHosts);
        r.router.fail_turn_starts(1);
        assert!(matches!(
            r.gate.prepare(&t).await,
            CopyStart::Fail { detail } if detail == "turn_start_failed"
        ));
        assert!(lock(&r.c.active).is_empty(), "nothing to end");
        assert_eq!(r.router.open_turns(&rec.instance_id), 0);
        r.gate.reap().await;
        assert!(matches!(r.gate.prepare(&t).await, CopyStart::Go { .. }));
        assert_eq!(r.router.open_turns(&rec.instance_id), 1);
    }

    /// GAP-5: a waiter that is cancelled, expires, or fails while it waits
    /// is given back to the router once; one that went on to run is not.
    #[tokio::test]
    async fn a_waiter_that_never_runs_is_given_back() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 0);
        copy_of(&r, &device(1), Payer::Provider).await;
        let wait = TurnGate::Wait {
            waiting_on: "runtime_busy",
            until: None,
        };
        r.router.set_gate(Some(wait.clone()));
        let (w1, w2, w3, w4) = (
            task_of(&r, "w1", &device(1), Mode::BHosts),
            task_unstored("w2", &device(1), Mode::BHosts),
            task_of(&r, "w3", &device(1), Mode::BHosts),
            task_of(&r, "w4", &device(1), Mode::BHosts),
        );
        for t in [&w1, &w2, &w3, &w4] {
            assert!(matches!(r.gate.prepare(t).await, CopyStart::Wait { .. }));
        }
        // w2 is unknown to the store: given back at once; the others are
        // still waiting.
        r.gate.reap().await;
        assert_eq!(r.router.waiters_gone(), ["w2"]);
        // w1 is cancelled while waiting.
        end_task(&r, "w1");
        // w3 fails at its next try (the gate now says so); w4 starts.
        r.router
            .set_gate(Some(TurnGate::Fail("gateway_start_failed".into())));
        assert!(matches!(r.gate.prepare(&w3).await, CopyStart::Fail { .. }));
        r.router.set_gate(None);
        assert!(matches!(r.gate.prepare(&w4).await, CopyStart::Go { .. }));
        r.gate.reap().await;
        r.gate.reap().await;
        let mut gone = r.router.waiters_gone();
        gone.sort();
        assert_eq!(gone, ["w1", "w2", "w3"], "once each; not w4, which ran");
        // w4 ending is an ended turn, not a waiter.
        end_task(&r, "w4");
        r.gate.reap().await;
        assert_eq!(r.router.waiters_gone().len(), 3);
    }

    /// P6A2-02: the start gives the router every unpurged copy, a peer
    /// expected only for the `ready` one: a retained and a held copy are in
    /// the runtime's config still.
    #[tokio::test]
    async fn the_start_passes_every_unpurged_copy_with_what_its_record_expects() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 30);
        let ready = copy_of(&r, &device(1), Payer::Provider).await;
        let kept = copy_of(&r, &device(2), Payer::Provider).await;
        let held = copy_of(&r, &device(3), Payer::Provider).await;
        let now = Timestamp::now();
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.manager
                .end_copy(
                    &ops,
                    &kept.instance_id,
                    crate::instances::Ended {
                        reason: crate::instances::EndReason::Revoked,
                        at: now,
                    },
                    now,
                )
                .await
                .unwrap();
            r.c.manager
                .hold_requester_for_rotation(&ops, &device(3), now)
                .await
                .unwrap();
        }
        let state = |id: &InstanceId| r.store.instance(id).unwrap().unwrap().state;
        assert_eq!(state(&kept.instance_id), InstanceState::Retained);
        assert_eq!(state(&held.instance_id), InstanceState::Held);
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.start(&ops).await.unwrap();
        }
        let mut got = r.router.started_with();
        got.sort_by_key(|(i, _)| i.to_string());
        let mut want = vec![
            (ready.instance_id.clone(), true),
            (kept.instance_id.clone(), false),
            (held.instance_id.clone(), false),
        ];
        want.sort_by_key(|(i, _)| i.to_string());
        assert_eq!(got, want);
    }

    /// GAP-9, GAP-10: a copy the runtime can't take in again fails alone; the
    /// others serve. A whole-start failure is an error (nothing serves) and
    /// fails no copy.
    #[tokio::test]
    async fn a_start_report_fails_only_the_copy_it_names() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 0);
        let bad = copy_of(&r, &device(1), Payer::Provider).await;
        let good = copy_of(&r, &device(2), Payer::Provider).await;
        let (tb, tg) = (
            task_of(&r, "tb", &device(1), Mode::BHosts),
            task_of(&r, "tg", &device(2), Mode::BHosts),
        );
        r.router.fail_whole_start("the runtime is down");
        {
            let ops = GrantOps::new(r.ops.lock().await);
            assert_eq!(r.c.start(&ops).await.unwrap_err(), "the runtime is down");
        }
        let state = |id: &InstanceId| r.store.instance(id).unwrap().unwrap().state;
        assert_eq!(state(&bad.instance_id), InstanceState::Ready);
        r.router.fail_start_of(vec![
            bad.instance_id.clone(),
            // A copy this start doesn't know is ignored.
            InstanceId::mint(),
        ]);
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.start(&ops).await.unwrap();
        }
        assert_eq!(state(&bad.instance_id), InstanceState::Failed);
        assert_eq!(
            r.store
                .instance(&bad.instance_id)
                .unwrap()
                .unwrap()
                .failed
                .unwrap()
                .code,
            FailureCode::RuntimeVerifyFailed
        );
        assert_eq!(state(&good.instance_id), InstanceState::Ready);
        assert_eq!(r.router.serving(&bad.instance_id), Some(false));
        assert_eq!(r.router.serving(&good.instance_id), Some(true));
        assert!(matches!(
            r.gate.prepare(&tb).await,
            CopyStart::Fail { detail } if detail == "failed"
        ));
        assert!(matches!(r.gate.prepare(&tg).await, CopyStart::Go { .. }));
    }

    /// The serving probe reads the store: `ready`, no rotation window, the
    /// requester mapped; an unknown or purged copy is `false`.
    #[tokio::test]
    async fn the_serving_probe_reads_the_store_and_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 0);
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        assert_eq!(r.router.serving(&rec.instance_id), Some(true));
        assert_eq!(r.router.serving(&InstanceId::mint()), Some(false));
        let now = Timestamp::now();
        r.store
            .start_rotation(&rec.requester_id, now.plus_seconds(3600))
            .unwrap();
        assert_eq!(r.router.serving(&rec.instance_id), Some(false), "rotation");
    }

    /// 12c PR 6a2: every metered turn of a copy is placed on its copy's
    /// profile, found by its runtime context; a task of a shared agent, or
    /// of Mode 3, stays on the shared profile; a task whose mode does not
    /// match its copy's payer (one payer per connector) or whose copy can't
    /// be found is refused.
    #[tokio::test]
    async fn a_copys_task_resolves_to_its_profile_and_a_payer_mismatch_is_refused() {
        use crate::mode2::CopyProfile::{Copy, Refused, Shared};
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 0);
        let (prov, req) = (
            copy_of(&r, &device(1), Payer::Provider).await,
            copy_of(&r, &device(2), Payer::Requester).await,
        );
        let in_copy = |id: &str, dev: u8, mode: Mode, ctx: &InstanceRecord| {
            let mut t = task_of(&r, id, &device(dev), mode);
            let l =
                r.c.manager
                    .context(&ctx.instance_id, &t.context_id)
                    .unwrap();
            t.runtime.context_id = l.runtime_context_id;
            t
        };
        let profile = |rec: &InstanceRecord| {
            Copy(batonly_proxy::ProfileId::new(rec.instance_id.as_str()).unwrap())
        };
        // B-paid copy: Mode 1 runs, Mode 2 and a starter are refused.
        let m1 = in_copy("m1", 1, Mode::BHosts, &prov);
        assert_eq!(r.c.copy_profile(&m1), profile(&prov));
        let m2 = in_copy("m2", 1, Mode::APaysTokens, &prov);
        assert!(matches!(r.c.copy_profile(&m2), Refused(w) if w.contains("mode_not_served")));
        let mut st = in_copy("st", 1, Mode::BHosts, &prov);
        st.starter = Some(Box::new(crate::store::StarterTask {
            used: 1,
            of: 3,
            cap_usd: "0.25".parse().unwrap(),
            daily_budget_usd: "2.00".parse().unwrap(),
            requester_id: "rq-0000000000000000".to_owned(),
            day: "2026-12-01".to_owned(),
            key_failed: false,
            end_reason: None,
            fault: None,
            live_final_seq: None,
        }));
        assert!(matches!(r.c.copy_profile(&st), Refused(_)));
        // A-paid copy: Mode 2 and a starter run, Mode 1 is refused.
        let a2 = in_copy("a2", 2, Mode::APaysTokens, &req);
        assert_eq!(r.c.copy_profile(&a2), profile(&req));
        let mut sta = in_copy("sta", 2, Mode::BHosts, &req);
        sta.starter = st.starter.clone();
        assert_eq!(r.c.copy_profile(&sta), profile(&req));
        let a1 = in_copy("a1", 2, Mode::BHosts, &req);
        assert!(matches!(r.c.copy_profile(&a1), Refused(w) if w.contains("mode_not_served")));
        // No context, a context no copy minted: refused, never shared.
        let none = task_of(&r, "none", &device(1), Mode::BHosts);
        assert!(matches!(r.c.copy_profile(&none), Refused(_)));
        let mut stray = none.clone();
        stray.runtime.context_id = "no-copys".into();
        assert!(matches!(r.c.copy_profile(&stray), Refused(_)));
        // Another agent, or Mode 3: the shared profile.
        let mut other = m1.clone();
        other.agent_id = "other".into();
        assert_eq!(r.c.copy_profile(&other), Shared);
        let mut m3 = m1.clone();
        m3.mode = Mode::AHostsExecution;
        assert_eq!(r.c.copy_profile(&m3), Shared);
        // A copy that isn't serving.
        {
            let ops = GrantOps::new(r.ops.lock().await);
            let now = Timestamp::now();
            r.c.manager
                .suspend(
                    &ops,
                    &prov.instance_id,
                    crate::instances::Ended {
                        reason: crate::instances::EndReason::Revoked,
                        at: now,
                    },
                    now,
                )
                .await
                .unwrap();
        }
        assert!(matches!(r.c.copy_profile(&m1), Refused(w) if w.contains("not serving")));
    }

    /// 12c PR 6a2: the holds are scoped by the task's copy.
    #[tokio::test]
    async fn the_hold_scope_is_the_tasks_copy() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 0);
        let (c1, c2) = (
            copy_of(&r, &device(1), Payer::Provider).await,
            copy_of(&r, &device(2), Payer::Provider).await,
        );
        let mut t1 = task_of(&r, "t1", &device(1), Mode::BHosts);
        let mut t2 = task_of(&r, "t2", &device(2), Mode::BHosts);
        // Before a context: the requester's live copy.
        assert_eq!(
            r.gate.hold_scope(&t1),
            HoldScope::Copy(c1.instance_id.to_string())
        );
        for (t, c) in [(&mut t1, &c1), (&mut t2, &c2)] {
            t.runtime.context_id =
                r.c.manager
                    .context(&c.instance_id, &t.context_id)
                    .unwrap()
                    .runtime_context_id;
        }
        let (s1, s2) = (r.gate.hold_scope(&t1), r.gate.hold_scope(&t2));
        assert_eq!(s1, HoldScope::Copy(c1.instance_id.to_string()));
        assert!(!s1.meets(&s2) && s1.meets(&s1));
        // A shared agent's task, and Mode 3.
        let mut shared = t1.clone();
        shared.agent_id = "other".into();
        assert_eq!(r.gate.hold_scope(&shared), HoldScope::Shared);
        assert!(!s1.meets(&HoldScope::Shared) && HoldScope::Shared.meets(&HoldScope::Shared));
        // A context no copy minted: fail closed, holds everything.
        let mut lost = t1.clone();
        lost.runtime.context_id = "nobody's".into();
        let u = r.gate.hold_scope(&lost);
        assert_eq!(u, HoldScope::Unknown);
        assert!(u.meets(&s1) && u.meets(&s2) && u.meets(&HoldScope::Shared));
    }

    /// B1A-01: a copy the runtime reported failed that can't be marked
    /// failed (a store write error) fails the whole start, so nothing is
    /// served while the store still says `ready`; the retry marks it.
    #[tokio::test]
    async fn a_failure_that_cannot_be_recorded_fails_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_with(dir.path(), 0, 1);
        let bad = copy_of(&r, &device(1), Payer::Provider).await;
        r.router.fail_start_of(vec![bad.instance_id.clone()]);
        {
            let ops = GrantOps::new(r.ops.lock().await);
            let e = r.c.start(&ops).await.unwrap_err();
            assert!(e.contains("could not be marked failed"), "{e}");
        }
        let state = |id: &InstanceId| r.store.instance(id).unwrap().unwrap().state;
        assert_eq!(state(&bad.instance_id), InstanceState::Ready);
        // The retry (the daemon's) marks it.
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.start(&ops).await.unwrap();
        }
        assert_eq!(state(&bad.instance_id), InstanceState::Failed);
    }

    /// B1A-06: with a real proxy for one payer only, a grant for the other
    /// is refused `mode_not_served`.
    #[tokio::test]
    async fn a_payer_the_connector_has_no_proxy_for_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 0);
        // Unknown (no real proxy, the fake runtime): nothing is checked.
        assert!(r.c.check_payer_served("research", Payer::Provider).is_ok());
        r.c.set_served_payers(false, true);
        let e =
            r.c.check_payer_served("research", Payer::Provider)
                .unwrap_err();
        assert_eq!(e.code(), Some("mode_not_served"));
        assert!(r.c.check_payer_served("research", Payer::Requester).is_ok());
    }

    // ---- 12c PR 6a2, B1b: G2 at the commit and the lifecycle exits ----

    /// A copy's context for a task of `dev` in `rec`, as `prepare` mints it.
    fn context_in(r: &Rig, rec: &InstanceRecord, task: &mut TaskRecord) {
        task.runtime.context_id =
            r.c.manager
                .context(&rec.instance_id, &task.context_id)
                .unwrap()
                .runtime_context_id;
    }

    /// What the commit's check says of `t`, read inside its own write (the
    /// task must be stored).
    fn commits(r: &Rig, t: &TaskRecord) -> bool {
        use crate::orchestrator::CopyGate as _;
        let g = r.gate.clone();
        let c = r
            .store
            .update_task_checked(
                &t.task_id,
                String::new,
                |tx, task| g.may_deliver_in(tx, task),
                |_| Some((Vec::new(), false)),
            )
            .unwrap();
        match c {
            crate::store::Checked::Updated(_) => true,
            crate::store::Checked::Refused => false,
            crate::store::Checked::Skipped => panic!("the task is stored and open"),
        }
    }

    /// G2 (P6A2-01): the commit's check reads, in the task's own
    /// transaction, that the copy is `ready`, its requester has no key
    /// rotation pending and still maps to the task's device, and that the
    /// copy is the one that minted the task's context. The early check
    /// (own transaction) says the same. Every other answer is no.
    #[tokio::test]
    async fn the_commit_check_reads_ready_rotation_mapping_and_the_copy() {
        use crate::orchestrator::CopyGate as _;
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 30);
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        let other = copy_of(&r, &device(2), Payer::Provider).await;
        let mut t = task_of(&r, "t1", &device(1), Mode::BHosts);
        context_in(&r, &rec, &mut t);
        r.store
            .update_task(&t.task_id, |x| {
                x.state = batonly_core::a2a::TaskState::Working;
                x.runtime.context_id.clone_from(&t.runtime.context_id);
                Some(Vec::new())
            })
            .unwrap();
        // Ready: yes, both ways.
        assert!(r.gate.may_deliver(&t));
        assert!(commits(&r, &t));
        // A task whose context another copy minted: no.
        let mut stray = task_of(&r, "t2", &device(1), Mode::BHosts);
        context_in(&r, &other, &mut stray);
        r.store
            .update_task(&stray.task_id, |x| {
                x.state = batonly_core::a2a::TaskState::Working;
                x.runtime.context_id.clone_from(&stray.runtime.context_id);
                Some(Vec::new())
            })
            .unwrap();
        assert!(!r.gate.may_deliver(&stray) && !commits(&r, &stray));
        // No context, or a context in no copy: no.
        let mut none = t.clone();
        none.runtime.context_id.clear();
        assert!(!r.gate.may_deliver(&none));
        none.runtime.context_id = "nobody's".into();
        assert!(!r.gate.may_deliver(&none));
        // The requester's device no longer maps to it: no.
        let now = Timestamp::now();
        r.store.end_requester(&rec.requester_id, now, &[]).unwrap();
        assert!(!r.gate.may_deliver(&t) && !commits(&r, &t));
        // A key rotation pending: no (fresh rig: the mapping is intact).
        let dir2 = tempfile::tempdir().unwrap();
        let r = rig_in(dir2.path(), 30);
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        let mut t = task_of(&r, "t1", &device(1), Mode::BHosts);
        context_in(&r, &rec, &mut t);
        r.store
            .update_task(&t.task_id, |x| {
                x.state = batonly_core::a2a::TaskState::Working;
                x.runtime.context_id.clone_from(&t.runtime.context_id);
                Some(Vec::new())
            })
            .unwrap();
        assert!(commits(&r, &t));
        r.store
            .start_rotation(&rec.requester_id, now.plus_seconds(3600))
            .unwrap();
        assert!(!r.gate.may_deliver(&t) && !commits(&r, &t));
        // Not `ready` (suspended): no.
        let dir3 = tempfile::tempdir().unwrap();
        let r = rig_in(dir3.path(), 30);
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        let mut t = task_of(&r, "t1", &device(1), Mode::BHosts);
        context_in(&r, &rec, &mut t);
        r.store
            .update_task(&t.task_id, |x| {
                x.state = batonly_core::a2a::TaskState::Working;
                x.runtime.context_id.clone_from(&t.runtime.context_id);
                Some(Vec::new())
            })
            .unwrap();
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.manager
                .suspend(
                    &ops,
                    &rec.instance_id,
                    crate::instances::Ended {
                        reason: crate::instances::EndReason::Revoked,
                        at: now,
                    },
                    now,
                )
                .await
                .unwrap();
        }
        assert!(!r.gate.may_deliver(&t) && !commits(&r, &t));
        // A refused commit wrote nothing.
        assert_eq!(r.store.task("t1").unwrap().unwrap().artifacts.len(), 0);
    }

    /// A runtime adapter whose `status` runs a hook before it answers
    /// `COMPLETED`, and whose stream is the test's own channel.
    struct HookAdapter {
        base: crate::runtime::fake::FakeAdapter,
        on_status: Mutex<Option<Box<dyn Fn() + Send>>>,
        stream: Mutex<Option<mpsc::Receiver<RuntimeUpdate>>>,
    }

    #[async_trait]
    impl RuntimeAdapter for HookAdapter {
        fn info(&self) -> RuntimeInfo {
            self.base.info()
        }
        fn capabilities(&self) -> AdapterCapabilities {
            self.base.capabilities()
        }
        async fn readiness(&self) -> Readiness {
            self.base.readiness().await
        }
        async fn submit(&self, s: RuntimeSubmission) -> Result<RuntimeHandle, AdapterError> {
            self.base.submit(s).await
        }
        async fn status(&self, _: &RuntimeHandle) -> Result<RuntimeUpdate, AdapterError> {
            if let Some(f) = lock(&self.on_status).as_ref() {
                f();
            }
            Ok(RuntimeUpdate::state(
                crate::runtime::RuntimeState::Completed,
            ))
        }
        async fn subscribe(
            &self,
            _: &RuntimeHandle,
        ) -> Result<Option<mpsc::Receiver<RuntimeUpdate>>, AdapterError> {
            Ok(lock(&self.stream).take())
        }
        async fn cancel(&self, h: &RuntimeHandle) -> Result<CancelOutcome, AdapterError> {
            self.base.cancel(h).await
        }
    }

    /// A copy adapter over a [`HookAdapter`] for the copy of `device(1)`;
    /// the handle of its running task.
    #[allow(clippy::type_complexity)]
    async fn guarded_rig(
        dir: &Path,
    ) -> (
        Rig,
        Arc<HookAdapter>,
        CopyAdapter,
        RuntimeHandle,
        InstanceRecord,
    ) {
        let clock: Arc<dyn Clock> = Arc::new(crate::clock::SystemClock);
        let hook = Arc::new(HookAdapter {
            base: crate::runtime::fake::FakeAdapter::new(
                crate::runtime::fake::openclaw_like(),
                clock,
            ),
            on_status: Mutex::new(None),
            stream: Mutex::new(None),
        });
        let r = rig_in(dir, 30);
        let router: Arc<dyn CopyRouter> = Arc::new(FakeCopyRouter::new(hook.clone()));
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        let mut t = task_unstored("t1", &device(1), Mode::BHosts);
        context_in(&r, &rec, &mut t);
        let cell = Arc::new(std::sync::OnceLock::new());
        let _ = cell.set(Arc::clone(&r.store));
        let adapter = CopyAdapter::new(hook.clone(), ["research".to_owned()].into(), router, cell);
        let h = RuntimeHandle {
            task_id: "rt-1".into(),
            context_id: t.runtime.context_id,
            session_key: None,
        };
        (r, hook, adapter, h, rec)
    }

    /// G2, layer a: a `status` the runtime answers after the copy stopped
    /// serving (OpenClaw's gate can hold it 60 s) is refused, not handed on.
    #[tokio::test]
    async fn a_status_answered_after_the_copy_stopped_serving_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (r, hook, adapter, h, rec) = guarded_rig(dir.path()).await;
        // Serving throughout: the answer is handed on.
        assert!(adapter.status(&h).await.is_ok());
        // The copy's requester starts a key rotation while the runtime
        // answers.
        let (store, rq) = (Arc::clone(&r.store), rec.requester_id.clone());
        *lock(&hook.on_status) = Some(Box::new(move || {
            store
                .start_rotation(&rq, Timestamp::now().plus_seconds(3600))
                .unwrap();
        }));
        let e = adapter.status(&h).await.unwrap_err();
        assert!(e.to_string().contains("not serving"), "{e}");
    }

    /// The next update of a guarded stream (`None`: it was closed).
    async fn wait(o: &mut mpsc::Receiver<RuntimeUpdate>) -> Option<RuntimeUpdate> {
        tokio::time::timeout(Duration::from_secs(10), o.recv())
            .await
            .expect("the stream answers")
    }

    /// G2, layer a: a stream goes through a pump that reads the copy before
    /// **each** update: updates already buffered in the runtime's stream
    /// when the copy stops serving are never delivered, and the stream
    /// closes (the orchestrator falls back to `status`, which is refused).
    #[tokio::test]
    async fn buffered_stream_updates_are_dropped_when_the_copy_stops_serving() {
        use crate::runtime::RuntimeState;
        let dir = tempfile::tempdir().unwrap();
        let (r, hook, adapter, h, rec) = guarded_rig(dir.path()).await;
        let (tx, rx) = mpsc::channel(16);
        *lock(&hook.stream) = Some(rx);
        let mut out = adapter.subscribe(&h).await.unwrap().unwrap();
        // While the copy serves, updates pass.
        tx.send(RuntimeUpdate::state(RuntimeState::Working))
            .await
            .unwrap();
        assert!(wait(&mut out).await.is_some());
        // Several updates are buffered in the runtime's stream, then the
        // copy stops serving: none is delivered.
        for _ in 0..3 {
            tx.send(RuntimeUpdate::state(RuntimeState::Working))
                .await
                .unwrap();
        }
        r.store
            .start_rotation(&rec.requester_id, Timestamp::now().plus_seconds(3600))
            .unwrap();
        assert!(wait(&mut out).await.is_none(), "the stream is cut");
    }

    /// G2, layer a: a stream opened on one generation of the copy is cut by
    /// a change of generation, also while the copy stays `ready`: the
    /// `ready` to `ready` writes that bump it are `grant_changed` (a
    /// re-grant under another grant or payer), `skills_resynced` (the start
    /// re-derived the carried set) and `marker_cleared` (a stale marker on a
    /// ready copy); the orchestrator then polls `status`, which still
    /// serves.
    #[tokio::test]
    async fn a_stream_is_cut_when_the_copys_generation_moves() {
        use crate::runtime::RuntimeState;
        let dir = tempfile::tempdir().unwrap();
        let (r, hook, adapter, h, rec) = guarded_rig(dir.path()).await;
        let (tx, rx) = mpsc::channel(16);
        *lock(&hook.stream) = Some(rx);
        let mut out = adapter.subscribe(&h).await.unwrap().unwrap();
        tx.send(RuntimeUpdate::state(RuntimeState::Working))
            .await
            .unwrap();
        assert!(out.recv().await.is_some());
        // A re-grant under another grant ID: ready to ready, generation up.
        {
            let ops = GrantOps::new(r.ops.lock().await);
            let again =
                r.c.manager
                    .create_or_reattach(
                        &ops,
                        &rec.requester_id,
                        "research",
                        &"019a7a3e-4000-7000-8000-0000000000ff".parse().unwrap(),
                        Payer::Provider,
                        CarriedSkills::default(),
                        false,
                        Timestamp::now(),
                    )
                    .await
                    .unwrap();
            assert_eq!(again.state, InstanceState::Ready);
            assert!(again.generation > rec.generation);
        }
        tx.send(RuntimeUpdate::state(RuntimeState::Working))
            .await
            .unwrap();
        assert!(out.recv().await.is_none(), "cut by the generation");
        // The poll path still serves (status does not compare generations).
        assert!(adapter.status(&h).await.is_ok());
    }

    /// A rig with skills a test can change (the approvals) and a copy for
    /// `device(1)` carrying `names`.
    async fn skilled(dir: &Path, names: &[&str]) -> (Rig, Arc<Mutex<Vec<String>>>, InstanceRecord) {
        let approved = Arc::new(Mutex::new(
            names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>(),
        ));
        let a = Arc::clone(&approved);
        let r = rig_setup(dir, move |setup| {
            setup.skills = Arc::new(move |_: &str, _: &Grant| {
                CarriedSkills::new(
                    lock(&a)
                        .iter()
                        .map(|n| crate::instances::SkillPin {
                            name: n.clone(),
                            sha256: "ab".repeat(32),
                        })
                        .collect(),
                )
            });
        });
        let rec = {
            let ops = GrantOps::new(r.ops.lock().await);
            let now = Timestamp::now();
            let rq = r.c.manager.mint_requester(&ops, &device(1), now).unwrap();
            let g = r
                .store
                .grant(&"019a7a3e-4000-7000-8000-000000000001".parse().unwrap())
                .unwrap()
                .unwrap();
            r.c.manager
                .create_or_reattach(
                    &ops,
                    &rq,
                    "research",
                    &g.grant_id,
                    Payer::Provider,
                    (r.c.skills)("research", &g),
                    false,
                    now,
                )
                .await
                .unwrap()
        };
        (r, approved, rec)
    }

    /// P6A2-04, the withdrawn-skill paragraph: at the start every copy's
    /// carried set is re-derived from today's approvals and synced before
    /// anything is served: a skill B withdrew is gone from a `ready` copy
    /// and from a kept (`retained`) one, and the record says so.
    #[tokio::test]
    async fn a_withdrawn_skill_is_removed_from_every_copy_at_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let (r, approved, rec) = skilled(dir.path(), &["alpha", "beta"]).await;
        assert_eq!(rec.skills.skills.len(), 2);
        // A second copy, kept after a revoke.
        let kept = {
            let ops = GrantOps::new(r.ops.lock().await);
            let now = Timestamp::now();
            let rq = r.c.manager.mint_requester(&ops, &device(2), now).unwrap();
            let g = r
                .store
                .grant(&"019a7a3e-4000-7000-8000-000000000001".parse().unwrap())
                .unwrap()
                .unwrap();
            let k =
                r.c.manager
                    .create_or_reattach(
                        &ops,
                        &rq,
                        "research",
                        &g.grant_id,
                        Payer::Provider,
                        (r.c.skills)("research", &g),
                        false,
                        now,
                    )
                    .await
                    .unwrap();
            r.c.manager
                .end_copy(
                    &ops,
                    &k.instance_id,
                    crate::instances::Ended {
                        reason: crate::instances::EndReason::Expired,
                        at: now,
                    },
                    now,
                )
                .await
                .unwrap();
            k
        };
        // Nothing changed: nothing is synced.
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.start(&ops).await.unwrap();
        }
        assert_eq!(r.router.skill_syncs().len(), 0);
        // B withdraws `beta`.
        *lock(&approved) = vec!["alpha".to_owned()];
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.start(&ops).await.unwrap();
        }
        let mut syncs = r.router.skill_syncs();
        syncs.sort_by_key(|(i, _)| i.to_string());
        let mut want = vec![
            (rec.instance_id.clone(), vec!["alpha".to_owned()]),
            (kept.instance_id.clone(), vec!["alpha".to_owned()]),
        ];
        want.sort_by_key(|(i, _)| i.to_string());
        assert_eq!(syncs, want, "both copies are given the narrower set");
        for id in [&rec.instance_id, &kept.instance_id] {
            let now = r.store.instance(id).unwrap().unwrap();
            assert_eq!(
                now.skills
                    .skills
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>(),
                ["alpha"],
                "the record carries it too"
            );
        }
        // The router could not carry the set in the ready copy: it fails
        // (alone); in the kept one it stays unsynced.
        *lock(&approved) = vec![];
        r.router
            .fail_skill_sync_of(vec![rec.instance_id.clone(), kept.instance_id.clone()]);
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.start(&ops).await.unwrap();
        }
        let st = |id: &InstanceId| r.store.instance(id).unwrap().unwrap().state;
        assert_eq!(st(&rec.instance_id), InstanceState::Failed);
        assert_eq!(st(&kept.instance_id), InstanceState::Retained);
        assert!(lock(&r.c.unsynced).contains(&kept.instance_id));
    }

    /// A grant for `dev` the rig's store knows the shape of, under `id`.
    fn grant_for_dev(r: &Rig, dev: &DeviceId, id: &str) -> Grant {
        let mut g = r
            .store
            .grant(&"019a7a3e-4000-7000-8000-000000000001".parse().unwrap())
            .unwrap()
            .unwrap();
        g.grant_id = id.parse().unwrap();
        g.requester = dev.clone();
        g.agents[0].modes = vec![Mode::BHosts];
        g
    }

    const G_A: &str = "019a7a3e-4000-7000-8000-0000000000aa";
    const G_B: &str = "019a7a3e-4000-7000-8000-0000000000bb";

    fn live_copies_of(r: &Rig, dev: &DeviceId) -> Vec<InstanceRecord> {
        r.c.manager
            .requester_for(dev)
            .unwrap()
            .map(|rq| r.store.instances_of(&rq).unwrap())
            .unwrap_or_default()
    }

    /// 5a: the undo of a publish whose grant was not stored purges the copy
    /// the publish made, and is idempotent.
    #[tokio::test]
    async fn unpublish_undoes_a_publish_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 30);
        let fresh = device(7);
        let g = grant_for_dev(&r, &fresh, G_A);
        let before = r.c.snapshot(&[&fresh]).unwrap();
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.publish(&ops, &g, None, false).await.unwrap();
        }
        assert_eq!(live_copies_of(&r, &fresh).len(), 1);
        for _ in 0..2 {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.unpublish(&ops, &g, &before, false).await;
            assert!(live_copies_of(&r, &fresh).is_empty(), "the copy is purged");
        }
    }

    /// 5a: a copy that was there before is ended only when the issue lost to
    /// a revoke or an unpair; a refusal that leaves the old grant live
    /// leaves it alone. Only copies of the issue's own grant id are touched.
    #[tokio::test]
    async fn unpublish_ends_an_earlier_copy_only_when_told_to_and_only_of_its_grant() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 30);
        let dev = device(8);
        let kept = copy_of(&r, &dev, Payer::Provider).await;
        let g = grant_for_dev(&r, &dev, "019a7a3e-4000-7000-8000-000000000001");
        let before = r.c.snapshot(&[&dev]).unwrap();
        let state = || r.store.instance(&kept.instance_id).unwrap().unwrap().state;
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.publish(&ops, &g, None, false).await.unwrap();
            r.c.unpublish(&ops, &g, &before, false).await;
        }
        assert_eq!(state(), InstanceState::Ready, "the live grant's copy stays");
        // Another grant's id: nothing of the requester's is touched.
        let other = grant_for_dev(&r, &dev, G_B);
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.unpublish(&ops, &other, &CopySnapshot::default(), true)
                .await;
        }
        assert_eq!(
            state(),
            InstanceState::Ready,
            "a grant id that is not its own"
        );
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.unpublish(&ops, &g, &before, true).await;
            r.c.unpublish(&ops, &g, &before, true).await;
        }
        assert_eq!(
            state(),
            InstanceState::Retained,
            "ended as a revoke ends it"
        );
    }

    /// 5a review F4: an undo whose purge fails must not end the requester of
    /// a device that is still paired.
    #[tokio::test]
    async fn a_failed_purge_in_the_undo_keeps_the_paired_requester() {
        use crate::instances::runtime::{FakeOp, Fault};
        let dir = tempfile::tempdir().unwrap();
        let rt = FakeInstanceRuntime::new();
        let rt2 = rt.clone();
        let r = rig_setup(dir.path(), move |s| {
            s.settings.retain_after_revoke_days = 30;
            s.runtime = Arc::new(rt2);
        });
        let dev = device(7);
        let rq = {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.manager
                .mint_requester(&ops, &dev, Timestamp::now())
                .unwrap()
        };
        let g = grant_for_dev(&r, &dev, G_B);
        let before = r.c.snapshot(&[&dev]).unwrap();
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.publish(&ops, &g, None, false).await.unwrap();
            rt.fault(FakeOp::Purge, 1, Fault::Fail);
            r.c.unpublish(&ops, &g, &before, true).await;
        }
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.manager.sweep(&ops, Timestamp::now()).await;
        }
        assert_eq!(
            r.c.manager.requester_for(&dev).unwrap(),
            Some(rq),
            "the still-paired device keeps its requester"
        );
    }

    /// Item 963 follow-up (Tess, 16 Dec 11:07): a create that fails for a
    /// cause that may pass (here the runtime's write, once) is tried again
    /// before the grant fails, so the friend is not turned away; one that
    /// keeps failing still fails the grant, and no copy that did not check
    /// is ever `ready`.
    #[tokio::test]
    async fn a_create_that_fails_once_is_tried_again_before_the_grant_fails() {
        use crate::instances::runtime::{FakeOp, Fault};
        let dir = tempfile::tempdir().unwrap();
        let rt = FakeInstanceRuntime::new();
        let rt2 = rt.clone();
        let r = rig_setup(dir.path(), move |s| {
            s.runtime = Arc::new(rt2);
            s.create_retry_waits = vec![
                std::time::Duration::from_millis(10),
                std::time::Duration::from_millis(10),
            ];
        });
        let dev = device(9);
        let g = grant_for_dev(&r, &dev, G_B);
        rt.fault(FakeOp::Create, 1, Fault::Fail);
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.publish(&ops, &g, None, false).await.unwrap();
        }
        let rq = r.c.manager.requester_for(&dev).unwrap().unwrap();
        let live = r.store.live_instance(&rq, "research").unwrap().unwrap();
        assert_eq!(live.state, InstanceState::Ready);
        assert_eq!(rt.calls(FakeOp::Create), 2, "one failure, one retry");
        // Failing every time: the grant fails after the tries, nothing ready.
        let dev2 = device(10);
        let g2 = grant_for_dev(&r, &dev2, "019a7a3e-4000-7000-8000-0000000000cc");
        for n in 1..=3 {
            rt.fault(FakeOp::Create, n, Fault::Fail);
        }
        {
            let ops = GrantOps::new(r.ops.lock().await);
            assert!(r.c.publish(&ops, &g2, None, false).await.is_err());
        }
        if let Some(rq2) = r.c.manager.requester_for(&dev2).unwrap() {
            for c in r.store.instances_of(&rq2).unwrap() {
                assert_ne!(c.state, InstanceState::Ready, "{c:?}");
            }
        }
    }

    /// Randy (PR 1814): the retries' waits are one budget for the whole
    /// grant, not one per agent: a grant naming two agents holds the
    /// grant-operations lock at most the budget (the sum of the waits), so
    /// another grant waits no longer than that. The first agent's create
    /// fails once and its retry passes, which pays one wait out of the
    /// budget; the second keeps failing and may spend only what is left (one
    /// wait). With a budget per agent it would spend two (the whole of its
    /// own), and make one more try and wait one more. The clock is paused,
    /// so the waits are exact virtual time and the tries are counted: no
    /// wall-clock bound that a loaded runner can break.
    #[tokio::test(start_paused = true)]
    async fn a_grant_of_two_failing_agents_waits_one_budget() {
        use crate::instances::runtime::{FakeOp, Fault};
        let dir = tempfile::tempdir().unwrap();
        let rt = FakeInstanceRuntime::new();
        let rt2 = rt.clone();
        let wait = std::time::Duration::from_millis(300);
        let r = rig_setup(dir.path(), move |s| {
            s.agents = ["research".to_owned(), "other".to_owned()]
                .into_iter()
                .collect();
            s.runtime = Arc::new(rt2);
            s.create_retry_waits = vec![wait, wait];
        });
        let dev = device(11);
        let mut g = grant_for_dev(&r, &dev, "019a7a3e-4000-7000-8000-0000000000dd");
        let mut second = g.agents[0].clone();
        second.agent_id = "other".parse().unwrap();
        g.agents.push(second);
        // The first agent's create (call 1) fails and its retry (call 2)
        // passes; every create and retry of the second fails (calls 3 on).
        rt.fault(FakeOp::Create, 1, Fault::Fail);
        for n in 3..=10 {
            rt.fault(FakeOp::Create, n, Fault::Fail);
        }
        // Paused clock: the retries' sleeps advance virtual time exactly by
        // their length.
        let started = tokio::time::Instant::now();
        let ops = GrantOps::new(r.ops.lock().await);
        // Another owner grant asks for the lock while this one holds it.
        let other = tokio::spawn({
            let lock = Arc::clone(&r.ops);
            async move {
                let asked = tokio::time::Instant::now();
                let _g = lock.lock().await;
                asked.elapsed()
            }
        });
        assert!(r.c.publish(&ops, &g, None, false).await.is_err());
        drop(ops);
        let took = started.elapsed();
        let other_waited = other.await.unwrap();
        // One budget (600 ms): the first agent's retry paid 300 ms, the
        // second's one retry the other 300 ms. A budget per agent would let
        // the second wait 600 ms (900 ms in all).
        assert_eq!(took, 2 * wait, "{took:?}");
        // Two tries for the first agent, two for the second (per agent: 3).
        assert_eq!(rt.calls(FakeOp::Create), 4);
        // The other grant waited exactly that one budget.
        assert_eq!(other_waited, took, "{other_waited:?}");
    }

    /// #786: B's own key change re-issues the grant to the same device:
    /// `publish` with `own_key_change` reattaches the held copy. A refusal
    /// (the grant not live) fails as `rotation_held` and changes nothing;
    /// without `own_key_change` a held copy is never reattached.
    #[tokio::test]
    async fn an_own_key_change_reissue_reattaches_the_held_copy_or_stays_held() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 30);
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.manager
                .hold_requester_for_rotation(&ops, &device(1), Timestamp::now())
                .await
                .unwrap();
        }
        let state = || r.store.instance(&rec.instance_id).unwrap().unwrap();
        assert_eq!(state().state, InstanceState::Held);
        let ops = GrantOps::new(r.ops.lock().await);
        // An ordinary grant never reattaches it.
        let g = grant_for_dev(&r, &device(1), G_A);
        let e = r.c.publish(&ops, &g, None, false).await.unwrap_err();
        assert!(e.to_string().contains("rotation_held"), "{e}");
        assert_eq!(state().state, InstanceState::Held);
        // The re-issue with a grant that is not live is refused, nothing moves.
        let mut dead = grant_for_dev(&r, &device(1), G_A);
        dead.expires_at = Some(Timestamp::from_unix_seconds(1));
        let e = r.c.publish(&ops, &dead, None, true).await.unwrap_err();
        assert!(e.to_string().contains("rotation_held"), "{e}");
        assert!(e.to_string().contains("grant_not_live"), "{e}");
        assert_eq!(state().state, InstanceState::Held);
        assert_eq!(state().grant_id, rec.grant_id);
        // A live one reattaches the same copy to it.
        r.c.publish(&ops, &g, None, true).await.unwrap();
        let after = state();
        assert_eq!(after.state, InstanceState::Ready);
        assert_eq!(after.grant_id, g.grant_id);
        assert_eq!(after.epoch, rec.epoch);
    }

    /// R1: `publish` reattaches, and the grant is then not stored: the
    /// undo it returned puts the copy back held, with its window and no token.
    /// A publish that fails after the reattach undoes it itself.
    #[tokio::test]
    async fn a_reattach_is_undone_when_the_grant_is_not_stored() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 30);
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.manager
                .hold_requester_for_rotation(&ops, &device(1), Timestamp::now())
                .await
                .unwrap();
        }
        let rq = rec.requester_id.clone();
        let window = r.store.rotation_until(&rq).unwrap();
        assert!(window.is_some());
        let state = || r.store.instance(&rec.instance_id).unwrap().unwrap();
        let g = grant_for_dev(&r, &device(1), G_A);
        let ops = GrantOps::new(r.ops.lock().await);
        let undo = r.c.publish(&ops, &g, None, true).await.unwrap();
        assert!(undo.is_some());
        assert_eq!(state().state, InstanceState::Ready);
        r.c.undo_reattach(&ops, undo.as_ref()).await;
        assert_eq!(state().state, InstanceState::Held);
        assert_eq!(state().grant_id, rec.grant_id);
        assert_eq!(r.store.rotation_until(&rq).unwrap(), window);
    }

    /// R1: a publish that fails after it reattached (a revision that
    /// changes the copy's payer is refused) puts the copy back held.
    #[tokio::test]
    async fn a_publish_failing_after_the_reattach_holds_the_copy_again() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 30);
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.manager
                .hold_requester_for_rotation(&ops, &device(1), Timestamp::now())
                .await
                .unwrap();
        }
        let rq = rec.requester_id.clone();
        let window = r.store.rotation_until(&rq).unwrap();
        let mut g = grant_for_dev(&r, &device(1), G_A);
        g.agents[0].modes = vec![Mode::APaysTokens];
        let ops = GrantOps::new(r.ops.lock().await);
        let e = r.c.publish(&ops, &g, None, true).await.unwrap_err();
        assert!(e.to_string().contains("mode_not_served"), "{e}");
        let now = r.store.instance(&rec.instance_id).unwrap().unwrap();
        assert_eq!(now.state, InstanceState::Held);
        assert_eq!(now.grant_id, rec.grant_id);
        assert_eq!(r.store.rotation_until(&rq).unwrap(), window);
    }

    /// 5a review F5: the undo of a refused rotation re-issue must not purge
    /// the held copies the publish moved to the new key.
    #[tokio::test]
    async fn the_undo_of_a_rotation_reissue_keeps_the_held_copy() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 30);
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.manager
                .hold_requester_for_rotation(&ops, &device(1), Timestamp::now())
                .await
                .unwrap();
        }
        let g = grant_for_dev(&r, &device(9), G_A);
        let before = r.c.snapshot(&[&device(9), &device(1)]).unwrap();
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.publish(&ops, &g, Some(&device(1)), false)
                .await
                .unwrap();
            r.c.unpublish(&ops, &g, &before, false).await;
        }
        let st = r.store.instance(&rec.instance_id).unwrap().map(|c| c.state);
        assert!(
            !matches!(
                st,
                None | Some(InstanceState::Purged | InstanceState::Purging)
            ),
            "the held copy is not purged: {st:?}"
        );
    }

    /// B1A-04: a kept copy the runtime could not take in again does not
    /// become `ready` again (a re-grant reattaches it) before a start has
    /// taken it in.
    #[tokio::test]
    async fn a_kept_copy_the_runtime_did_not_take_in_is_not_reattached() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 30);
        let kept = copy_of(&r, &device(1), Payer::Provider).await;
        let now = Timestamp::now();
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.manager
                .end_copy(
                    &ops,
                    &kept.instance_id,
                    crate::instances::Ended {
                        reason: crate::instances::EndReason::Expired,
                        at: now,
                    },
                    now,
                )
                .await
                .unwrap();
        }
        let state = || r.store.instance(&kept.instance_id).unwrap().unwrap().state;
        assert_eq!(state(), InstanceState::Retained);
        r.router.fail_start_of(vec![kept.instance_id.clone()]);
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.start(&ops).await.unwrap();
        }
        assert_eq!(state(), InstanceState::Retained, "nothing to fail");
        let regrant = || async {
            let mut g = r
                .store
                .grant(&"019a7a3e-4000-7000-8000-000000000001".parse().unwrap())
                .unwrap()
                .unwrap();
            g.requester = device(1);
            g.agents[0].modes = vec![Mode::BHosts];
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.publish(&ops, &g, None, false).await
        };
        // A re-grant is refused while the copy is not taken in.
        let e = regrant().await.unwrap_err();
        assert_eq!(e.code(), Some("create_failed"), "{e}");
        assert!(e.to_string().contains("could not be made"), "{e}");
        assert_eq!(state(), InstanceState::Retained, "not reattached");
        assert!(lock(&r.c.unsynced).contains(&kept.instance_id));
        // A start that takes it in clears the record.
        r.router.fail_start_of(vec![]);
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.start(&ops).await.unwrap();
        }
        assert!(!lock(&r.c.unsynced).contains(&kept.instance_id));
        // Now the re-grant reattaches it.
        regrant().await.unwrap();
        assert_eq!(state(), InstanceState::Ready);
    }

    /// GAP-15, P6A2-09: a failed copy has a way back. `instance retry` (and
    /// the next start, for a cause that may have passed) makes it again,
    /// verifies it and makes it `ready`; a copy that is not failed is not
    /// retried.
    #[tokio::test]
    async fn a_failed_copy_is_retried_to_ready() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 0);
        let bad = copy_of(&r, &device(1), Payer::Provider).await;
        let fine = copy_of(&r, &device(2), Payer::Provider).await;
        let st = |id: &InstanceId| r.store.instance(id).unwrap().unwrap().state;
        let fail = |code: FailureCode| Failure {
            code,
            params: serde_json::Map::new(),
        };
        // A ready copy is not retried.
        {
            let ops = GrantOps::new(r.ops.lock().await);
            let e = r.c.retry(&ops, bad.instance_id.as_str()).await.unwrap_err();
            assert!(e.to_string().contains("ready"), "{e}");
        }
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.fail_copy(
                &ops,
                &bad.instance_id,
                fail(FailureCode::RuntimeWriteFailed),
            )
            .await
            .unwrap();
        }
        assert_eq!(st(&bad.instance_id), InstanceState::Failed);
        let epoch = r.store.instance(&bad.instance_id).unwrap().unwrap().epoch;
        // B's `instance retry`.
        {
            let ops = GrantOps::new(r.ops.lock().await);
            let v = r.c.retry(&ops, bad.instance_id.as_str()).await.unwrap();
            assert_eq!(v["state"], "ready");
        }
        let now = r.store.instance(&bad.instance_id).unwrap().unwrap();
        assert_eq!(now.state, InstanceState::Ready);
        assert!(now.failed.is_none());
        assert_eq!(now.epoch, epoch, "the same copy, the same conversation");
        // The next start retries a copy that failed for a cause that may
        // have passed, and leaves `instance_full` and a tampered copy to B.
        {
            let ops = GrantOps::new(r.ops.lock().await);
            for (id, code) in [
                (&bad.instance_id, FailureCode::GatewayStartFailed),
                (&fine.instance_id, FailureCode::SkillsChangedOutside),
            ] {
                r.c.fail_copy(&ops, id, fail(code)).await.unwrap();
            }
            r.c.start(&ops).await.unwrap();
        }
        assert_eq!(st(&bad.instance_id), InstanceState::Ready, "retried");
        assert_eq!(st(&fine.instance_id), InstanceState::Failed, "B's to retry");
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.retry(&ops, fine.instance_id.as_str()).await.unwrap();
        }
        assert_eq!(st(&fine.instance_id), InstanceState::Ready);
    }

    /// 12c 6a2 B3: a runtime that found one copy changed and suspended it
    /// (`CopyRouter::pending_failures`) gets that copy, and only that copy,
    /// failed through the manager at the tick; the other copy keeps serving.
    #[tokio::test]
    async fn a_runtime_mismatch_fails_that_copy_alone_at_the_tick() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 0);
        let bad = copy_of(&r, &device(1), Payer::Provider).await;
        let fine = copy_of(&r, &device(2), Payer::Provider).await;
        let st = |id: &InstanceId| r.store.instance(id).unwrap().unwrap();
        // Nothing found: a tick changes nothing.
        r.c.tick().await;
        assert_eq!(st(&bad.instance_id).state, InstanceState::Ready);
        r.router
            .mismatch_found(&bad.instance_id, "agents.entries.x,channels.a2a.peers.x");
        r.c.tick().await;
        let b = st(&bad.instance_id);
        assert_eq!(b.state, InstanceState::Failed);
        let f = b.failed.expect("a failure is recorded");
        assert_eq!(f.code, FailureCode::RuntimeVerifyFailed);
        assert_eq!(f.params["detail_code"], "config_mismatch");
        assert_eq!(st(&fine.instance_id).state, InstanceState::Ready);
        assert!(r.router.failures_pending().is_empty(), "handled");
        // A copy already failed is left alone, and the entry is dropped.
        r.router.mismatch_found(&bad.instance_id, "again");
        r.c.tick().await;
        assert_eq!(st(&bad.instance_id).state, InstanceState::Failed);
        assert!(
            r.router.failures_pending().is_empty(),
            "already failed: handled"
        );
        // The way back is the same as any failed copy's.
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.retry(&ops, bad.instance_id.as_str()).await.unwrap();
        }
        assert_eq!(st(&bad.instance_id).state, InstanceState::Ready);
    }

    /// B3A-04: a copy the runtime suspended that the manager cannot fail
    /// yet (it is held for a key rotation, so not `ready`) is not dropped
    /// from the runtime's list: it stays named at every tick until it is
    /// failed, purged or the runtime no longer holds it.
    #[tokio::test]
    async fn a_suspended_copy_the_manager_could_not_fail_yet_stays_named() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 0);
        let held = copy_of(&r, &device(1), Payer::Provider).await;
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.manager
                .hold_for_rotation(&ops, &held.instance_id, r.c.now())
                .await
                .unwrap();
        }
        let state = |id: &InstanceId| r.store.instance(id).unwrap().unwrap().state;
        assert_eq!(state(&held.instance_id), InstanceState::Held);
        r.router
            .mismatch_found(&held.instance_id, "agents.entries.x");
        for _ in 0..3 {
            r.c.tick().await;
            assert_eq!(state(&held.instance_id), InstanceState::Held, "not failed");
            assert_eq!(
                r.router.failures_pending(),
                vec![held.instance_id.clone()],
                "still named: a held copy is not dropped"
            );
        }
    }

    /// The failure itself and a copy whose grant ended: not retried.
    #[tokio::test]
    async fn a_failed_copy_whose_grant_ended_is_not_retried() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 30);
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        let now = Timestamp::now();
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.fail_copy(
                &ops,
                &rec.instance_id,
                Failure {
                    code: FailureCode::RuntimeWriteFailed,
                    params: serde_json::Map::new(),
                },
            )
            .await
            .unwrap();
            r.c.manager
                .suspend(
                    &ops,
                    &rec.instance_id,
                    crate::instances::Ended {
                        reason: crate::instances::EndReason::Revoked,
                        at: now,
                    },
                    now,
                )
                .await
                .unwrap();
            assert!(r.c.retry(&ops, rec.instance_id.as_str()).await.is_err());
            r.c.start(&ops).await.unwrap();
        }
        assert_eq!(
            r.store.instance(&rec.instance_id).unwrap().unwrap().state,
            InstanceState::Failed
        );
    }

    /// Bytes put in a copy's directory (what the runtime measures).
    fn fill(r: &Rig, rec: &InstanceRecord, mib: usize) {
        std::fs::write(
            r.c.manager
                .namespace()
                .dir_for(&rec.instance_id)
                .join("blob"),
            vec![7u8; mib * 1024 * 1024],
        )
        .unwrap();
    }

    fn bytes_of(r: &Rig, rec: &InstanceRecord) -> u64 {
        r.store
            .instance(&rec.instance_id)
            .unwrap()
            .unwrap()
            .bytes_on_disk
    }

    /// `disk_low` has three levels against `min_free_disk_mb` (instances.md
    /// 7.2): ok at twice the minimum or more, a warning below twice the
    /// minimum (before anything is refused), refusing below the minimum.
    /// The minimum is set relative to the real free space, so each level is
    /// reached with room to spare.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_free_disk_level_is_ok_warn_or_refuse_against_the_minimum() {
        let probe = tempfile::tempdir().unwrap();
        let free = free_disk_mb(probe.path()).unwrap();
        if free < 1000 {
            // Too little room to put the minimum between the levels.
            return;
        }
        let level_at = |min: u64| {
            let dir = tempfile::tempdir().unwrap();
            let r = rig_setup(dir.path(), |s| s.settings.min_free_disk_mb = min);
            // The check reads the free space of the namespace root (it
            // exists in a running connector; the fake namespace only
            // creates its parent).
            std::fs::create_dir_all(r.c.manager.namespace().root()).unwrap();
            r.c.check_free_disk();
            *lock(&r.c.free_level)
        };
        // Twice the minimum is still below the free space: nothing to say.
        assert_eq!(level_at(free / 4), DiskLevel::Ok);
        // The free space is above the minimum but below twice it: warn.
        assert_eq!(level_at(free / 4 * 3), DiskLevel::Warn);
        // Below the minimum: a new copy is refused.
        assert_eq!(level_at(free + free / 2), DiskLevel::Refuse);
    }

    /// GAP-7 (D30): `instance_full` is applied at the copy's next idle point,
    /// never under a running task. The 10-minute measure records the size;
    /// with a task open the copy keeps serving; when the task ends the copy
    /// fails (new tasks fail, resubmittable). A retained copy is measured
    /// but never failed.
    #[tokio::test]
    async fn instance_full_waits_for_an_idle_point() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_setup(dir.path(), |s| s.settings.max_instance_mb = 1);
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        let mut t = task_of(&r, "t1", &device(1), Mode::BHosts);
        context_in(&r, &rec, &mut t);
        r.store
            .update_task(&t.task_id, |x| {
                x.state = batonly_core::a2a::TaskState::Working;
                x.runtime.context_id.clone_from(&t.runtime.context_id);
                Some(Vec::new())
            })
            .unwrap();
        let st = || r.store.instance(&rec.instance_id).unwrap().unwrap().state;
        // Under the limit: measured, serving.
        fill(&r, &rec, 0);
        r.c.measure_all().await;
        assert_eq!(st(), InstanceState::Ready);
        // Over the limit with a task open: recorded, still serving.
        fill(&r, &rec, 2);
        r.c.measure_all().await;
        assert!(bytes_of(&r, &rec) >= 2 * 1024 * 1024);
        assert_eq!(st(), InstanceState::Ready, "not under a running task");
        // The task ends: the copy is idle, and the task path says so.
        r.gate.prepare(&t).await;
        end_task(&r, "t1");
        r.gate.reap().await;
        assert!(r.c.has_idle());
        r.c.settle().await;
        assert_eq!(st(), InstanceState::Failed);
        let f = r
            .store
            .instance(&rec.instance_id)
            .unwrap()
            .unwrap()
            .failed
            .unwrap();
        assert_eq!(f.code, FailureCode::InstanceFull);
        assert_eq!(f.params["limit_bytes"], 1024 * 1024);
        // B can't retry it while it is still full; after it shrinks it works.
        {
            let ops = GrantOps::new(r.ops.lock().await);
            let e = r.c.retry(&ops, rec.instance_id.as_str()).await.unwrap_err();
            assert_eq!(e.code(), Some("instance_full"), "{e}");
        }
        std::fs::remove_file(
            r.c.manager
                .namespace()
                .dir_for(&rec.instance_id)
                .join("blob"),
        )
        .unwrap();
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.retry(&ops, rec.instance_id.as_str()).await.unwrap();
        }
        assert_eq!(st(), InstanceState::Ready);
    }

    /// B1B-07: a tree the measure cannot walk (a directory it may not read)
    /// is not known to be within the limit: the first failures only warn
    /// and the copy keeps its last size; after three in a row it counts as
    /// full and fails `instance_full` at its idle point. A walk that works
    /// again resets the count.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_tree_that_cannot_be_measured_counts_as_full_after_three_tries() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let r = rig_setup(dir.path(), |s| s.settings.max_instance_mb = 1);
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        let st = || r.store.instance(&rec.instance_id).unwrap().unwrap().state;
        let sub =
            r.c.manager
                .namespace()
                .dir_for(&rec.instance_id)
                .join("sub");
        std::fs::create_dir(&sub).unwrap();
        r.c.measure_all().await;
        assert_eq!(st(), InstanceState::Ready, "walks fine");
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads anything: the case cannot be made there.
        if std::fs::read_dir(&sub).is_ok() {
            std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
            return;
        }
        r.c.measure_all().await;
        r.c.measure_all().await;
        assert_eq!(st(), InstanceState::Ready, "two failures only warn");
        // A walk that works again resets the count.
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
        r.c.measure_all().await;
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o000)).unwrap();
        r.c.measure_all().await;
        r.c.measure_all().await;
        assert_eq!(st(), InstanceState::Ready, "the count started again");
        r.c.measure_all().await;
        assert_eq!(st(), InstanceState::Failed, "the third in a row");
        let f = r
            .store
            .instance(&rec.instance_id)
            .unwrap()
            .unwrap()
            .failed
            .unwrap();
        assert_eq!(f.code, FailureCode::InstanceFull);
        // B3A-06: it says the tree could not be measured, not that it is full.
        assert_eq!(f.params["detail_code"], "could_not_be_measured");
        // After B's retry the count starts again: the first unreadable
        // measure does not fail the copy at once.
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.retry(&ops, rec.instance_id.as_str()).await.unwrap();
        }
        assert_eq!(st(), InstanceState::Ready, "retried");
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o000)).unwrap();
        r.c.measure_all().await;
        assert_eq!(
            st(),
            InstanceState::Ready,
            "the count was cleared at the failure"
        );
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    /// A retained copy is measured by the sweep (never failed, whatever its
    /// size); a copy with no open task fails `instance_full` at the sweep.
    #[tokio::test]
    async fn the_measure_covers_ready_and_retained_copies() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_setup(dir.path(), |s| {
            s.settings.max_instance_mb = 1;
            s.settings.retain_after_revoke_days = 30;
        });
        let idle = copy_of(&r, &device(1), Payer::Provider).await;
        let kept = copy_of(&r, &device(2), Payer::Provider).await;
        let now = Timestamp::now();
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.manager
                .end_copy(
                    &ops,
                    &kept.instance_id,
                    crate::instances::Ended {
                        reason: crate::instances::EndReason::Revoked,
                        at: now,
                    },
                    now,
                )
                .await
                .unwrap();
        }
        fill(&r, &idle, 2);
        fill(&r, &kept, 2);
        r.c.measure_all().await;
        let st = |id: &InstanceId| r.store.instance(id).unwrap().unwrap().state;
        assert!(bytes_of(&r, &kept) >= 2 * 1024 * 1024, "retained: measured");
        assert_eq!(st(&kept.instance_id), InstanceState::Retained);
        assert_eq!(st(&idle.instance_id), InstanceState::Failed);
    }

    /// D30: the end of a task that ran 60 s or more measures its copy; a
    /// shorter one does not (the measure is the sweep's).
    #[tokio::test]
    async fn the_end_of_a_long_task_measures_its_copy() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 0);
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        fill(&r, &rec, 1);
        for (id, secs, measured) in [("short", 59, false), ("long", 60, true)] {
            let t = task_of(&r, id, &device(1), Mode::BHosts);
            assert!(matches!(r.gate.prepare(&t).await, CopyStart::Go { .. }));
            let start = Timestamp::now();
            r.store
                .update_task(id, |x| {
                    x.state = batonly_core::a2a::TaskState::Completed;
                    x.started_at = Some(start);
                    x.terminal_at = Some(start.plus_seconds(secs));
                    Some(Vec::new())
                })
                .unwrap();
            r.gate.reap().await;
            r.c.settle().await;
            assert_eq!(
                bytes_of(&r, &rec) > 0,
                measured,
                "a task of {secs} s: measured = {measured}"
            );
        }
    }

    /// A copy that fails mid-run takes its running tasks down with it: the
    /// gate names the open tasks of a failed copy (the orchestrator ends
    /// each with its model session stopped), and not those of other copies,
    /// nor a task that has not started.
    #[tokio::test]
    async fn a_failed_copy_names_its_running_tasks_to_be_stopped() {
        use crate::orchestrator::CopyGate as _;
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 0);
        let (a, b) = (
            copy_of(&r, &device(1), Payer::Provider).await,
            copy_of(&r, &device(2), Payer::Provider).await,
        );
        let mut running = Vec::new();
        for (id, dev, rec) in [("a1", 1, &a), ("a2", 1, &a), ("b1", 2, &b)] {
            let mut t = task_of(&r, id, &device(dev), Mode::BHosts);
            context_in(&r, rec, &mut t);
            r.store
                .update_task(id, |x| {
                    x.state = batonly_core::a2a::TaskState::Working;
                    x.runtime.context_id.clone_from(&t.runtime.context_id);
                    Some(Vec::new())
                })
                .unwrap();
            running.push(r.store.task(id).unwrap().unwrap());
        }
        // A task that has not started (SUBMITTED) has nothing to stop.
        let mut waiting = running[0].clone();
        waiting.task_id = "a3".into();
        waiting.state = batonly_core::a2a::TaskState::Submitted;
        running.push(waiting);
        assert!(
            r.gate.stopped_tasks(&running).is_empty(),
            "all copies ready"
        );
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.fail_copy(
                &ops,
                &a.instance_id,
                Failure {
                    code: FailureCode::GatewayStartFailed,
                    params: serde_json::Map::new(),
                },
            )
            .await
            .unwrap();
        }
        let mut named = r.gate.stopped_tasks(&running);
        named.sort();
        assert_eq!(named, ["a1", "a2"]);
    }

    /// A started task (`WORKING`, in its copy's context) of `dev`.
    fn started_task(r: &Rig, id: &str, dev: u8, rec: &InstanceRecord) -> TaskRecord {
        let mut t = task_of(r, id, &device(dev), Mode::BHosts);
        context_in(r, rec, &mut t);
        r.store
            .update_task(id, |x| {
                x.state = batonly_core::a2a::TaskState::Working;
                x.runtime.context_id.clone_from(&t.runtime.context_id);
                Some(Vec::new())
            })
            .unwrap();
        r.store.task(id).unwrap().unwrap()
    }

    fn fail_with(code: FailureCode) -> Failure {
        Failure {
            code,
            params: serde_json::Map::new(),
        }
    }

    /// B1B-01 (G2): a copy is never brought back under a task that ran
    /// across its failure. The retry (B's, and the start's) waits until the
    /// copy has no started task; until then the commit check refuses the
    /// runtime's answer because the copy is failed, and once the retry has
    /// run, the ended task can no longer deliver.
    #[tokio::test]
    async fn a_failed_copy_is_not_retried_under_a_task_that_ran_across_its_failure() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 0);
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        let t = started_task(&r, "t1", 1, &rec);
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.fail_copy(
                &ops,
                &rec.instance_id,
                fail_with(FailureCode::RuntimeWriteFailed),
            )
            .await
            .unwrap();
            // B's retry: refused while the turn is open.
            let e = r.c.retry(&ops, rec.instance_id.as_str()).await.unwrap_err();
            assert_eq!(e.code(), Some("has_open_tasks"), "{e}");
            // The start's retry skips it.
            r.c.start(&ops).await.unwrap();
        }
        let st = || r.store.instance(&rec.instance_id).unwrap().unwrap().state;
        assert_eq!(st(), InstanceState::Failed);
        // The runtime answers meanwhile: nothing is delivered.
        assert!(!commits(&r, &t));
        // The tick ends the task (here: the store says so); then it works.
        end_task(&r, "t1");
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.retry(&ops, rec.instance_id.as_str()).await.unwrap();
        }
        assert_eq!(st(), InstanceState::Ready);
        // The ended task's late answer is dropped by the task itself.
        assert!(matches!(
            r.store
                .update_task_checked(
                    "t1",
                    String::new,
                    |_, _| true,
                    |x| (!x.state.is_terminal()).then(|| (Vec::new(), false)),
                )
                .unwrap(),
            crate::store::Checked::Skipped
        ));
    }

    /// B1B-03: a retry the connector stopped in the middle (state
    /// `creating`) is not purged as an unfinished first create when its
    /// grant has ended meanwhile: it goes back to `failed` with the end its
    /// grant had and that end's retention (D5), conversations kept.
    #[tokio::test]
    async fn an_unfinished_retry_goes_back_to_failed_not_to_a_purge() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 0);
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.fail_copy(
                &ops,
                &rec.instance_id,
                fail_with(FailureCode::RuntimeWriteFailed),
            )
            .await
            .unwrap();
        }
        // The retry's first commit landed, then the connector stopped.
        let mut cut = r.store.instance(&rec.instance_id).unwrap().unwrap();
        let gen_ = cut.generation;
        cut.state = InstanceState::Creating;
        cut.op = Some(crate::instances::store::PendingOp::Retry);
        cut.failed = None;
        cut.generation += 1;
        assert!(r.store.write_instance(&cut, gen_).unwrap());
        // Its grant expired while the connector was down.
        let mut g = r.store.grant(&cut.grant_id).unwrap().unwrap();
        g.revision += 1;
        g.expires_at = Some(Timestamp::now().plus_seconds(-100));
        assert!(r.store.put_grant(&g).unwrap());
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.manager.sweep(&ops, Timestamp::now()).await;
        }
        let now = r.store.instance(&rec.instance_id).unwrap().unwrap();
        assert_eq!(now.state, InstanceState::Failed, "not purged");
        assert_eq!(
            now.ended.map(|e| e.reason),
            Some(crate::instances::EndReason::Expired)
        );
        assert!(now.keep_until.is_some(), "kept with its retention");
        assert!(now.op.is_none());
    }

    /// B1B-06: the B1A-04 guard at a rotation's confirm: a held copy the
    /// runtime did not take in at the last start is not moved to the new
    /// key.
    #[tokio::test]
    async fn a_rotation_confirm_is_refused_for_a_copy_the_runtime_did_not_take_in() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 30);
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        let now = Timestamp::now();
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.manager
                .hold_requester_for_rotation(&ops, &device(1), now)
                .await
                .unwrap();
        }
        lock(&r.c.unsynced).insert(rec.instance_id.clone());
        let g = r
            .store
            .grant(&"019a7a3e-4000-7000-8000-000000000001".parse().unwrap())
            .unwrap()
            .unwrap();
        {
            let ops = GrantOps::new(r.ops.lock().await);
            let e =
                r.c.confirm(&ops, &device(1), &device(9), Some(&g.grant_id), None)
                    .await
                    .unwrap_err();
            assert!(e.to_string().contains("not taken in again"), "{e}");
        }
        assert_eq!(
            r.store.instance(&rec.instance_id).unwrap().unwrap().state,
            InstanceState::Held
        );
        // Taken in: the confirm goes through.
        lock(&r.c.unsynced).clear();
        {
            let ops = GrantOps::new(r.ops.lock().await);
            r.c.confirm(&ops, &device(1), &device(9), Some(&g.grant_id), None)
                .await
                .unwrap();
        }
        assert_eq!(
            r.store.instance(&rec.instance_id).unwrap().unwrap().state,
            InstanceState::Ready
        );
    }

    /// The store-error arms (G4): a copy row the store can't read refuses
    /// the commit check, the early check and the guarded adapter's probe.
    #[tokio::test]
    async fn a_store_error_refuses_the_commit_check_and_the_probe() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_in(dir.path(), 0);
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        let t = started_task(&r, "t1", 1, &rec);
        assert!(commits(&r, &t) && serving_generation(&r.store, &rec.instance_id).is_some());
        // A state no build wrote: the row does not parse.
        r.store
            .lock()
            .execute(
                "UPDATE instances SET state = 'bogus' WHERE instance_id = ?1",
                [rec.instance_id.as_str()],
            )
            .unwrap();
        assert!(!commits(&r, &t), "the commit check fails closed");
        assert!(!crate::orchestrator::CopyGate::may_deliver(&r.gate, &t));
        assert!(serving_generation(&r.store, &rec.instance_id).is_none());
        assert!(!copy_serving(&r.store, &rec.instance_id));
    }

    /// A refused commit takes back what it uploaded: see the orchestrator
    /// tests; here, the pump ends at once when the orchestrator drops its
    /// end of the stream.
    #[tokio::test]
    async fn the_pump_ends_when_the_orchestrator_drops_the_stream() {
        let dir = tempfile::tempdir().unwrap();
        let (_r, hook, adapter, h, _rec) = guarded_rig(dir.path()).await;
        let (tx, rx) = mpsc::channel(16);
        *lock(&hook.stream) = Some(rx);
        let out = adapter.subscribe(&h).await.unwrap().unwrap();
        drop(out);
        // The runtime's side sees the pump's receiver gone without having
        // to send one more update.
        tokio::time::timeout(Duration::from_secs(10), tx.closed())
            .await
            .expect("the pump dropped the runtime's stream");
    }

    /// B1B-02: the measure walks the copies without holding `grant_ops`: a
    /// grant operation in progress neither waits for it nor makes it wait
    /// (it takes the lock only around a failure it applies).
    #[tokio::test]
    async fn the_measure_does_not_hold_grant_ops_while_it_walks() {
        let dir = tempfile::tempdir().unwrap();
        let r = rig_setup(dir.path(), |s| s.settings.max_instance_mb = 1);
        let rec = copy_of(&r, &device(1), Payer::Provider).await;
        fill(&r, &rec, 0);
        let held = GrantOps::new(r.ops.lock().await);
        tokio::time::timeout(Duration::from_secs(10), r.c.measure_all())
            .await
            .expect("the measure needs no grant_ops while nothing fails");
        drop(held);
    }
}
