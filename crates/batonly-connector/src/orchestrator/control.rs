//! Control paths: cancel, B's approvals, grant issue and revocation,
//! timeouts and caps, interruption.

use std::collections::HashMap;

use batonly_core::a2a::TaskState;
use batonly_core::grant::{Grant, GrantStatus};
use batonly_core::protocol::TaskReason;
use batonly_core::types::{DeviceId, Mode, Timestamp, Uuid7};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};

use super::{IssueFailure, Orchestrator, OrchestratorError, Transition};
use crate::audit::{ApprovalRecord, AuditError, AuditEvent};
use crate::outbox::{Outbound, OutboxMessage};
use crate::policy::{
    self, AdmissionContext, ApprovalOutcome, CredentialInfo, Decision, TaskRequest,
};
use crate::revocation::{OpenTask, RevocationAction, RevocationPlan, plan_revocation};
use crate::runtime::{AdapterError, CancelOutcome};
use crate::store::{StoreError, TaskRecord};

/// A revocation running in this process; dropping it clears the mark.
pub(super) struct RevocationClaim {
    orch: Orchestrator,
    grant_id: String,
}

/// What a re-issued grant replaces after B's own device key changed (#279,
/// step 8), for its audit record.
#[derive(Debug, Clone)]
pub struct Replacing {
    /// The grant the old key signed.
    pub grant: String,
    /// The device ID that signed it.
    pub device: String,
    /// When the key change was made (unix ms).
    pub at: i64,
}

impl Drop for RevocationClaim {
    fn drop(&mut self) {
        self.orch
            .inner
            .revoking
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.grant_id);
    }
}

/// The connector is ending a task itself ([`Orchestrator::claim_end`]);
/// dropping it clears the mark.
pub(super) struct EndClaim {
    orch: Orchestrator,
    task_id: String,
}

impl Drop for EndClaim {
    fn drop(&mut self) {
        self.orch
            .inner
            .ending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.task_id);
    }
}

/// A stop job is running for a task in this process
/// ([`Orchestrator::claim_stop`]); dropping it, on the job's end or when it
/// panics, clears the mark, and the tick then finds a task still
/// `cancel_pending` with no job and starts another.
pub(super) struct StopClaim {
    orch: Orchestrator,
    task_id: String,
}

impl Drop for StopClaim {
    fn drop(&mut self) {
        self.orch
            .inner
            .stopping
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.task_id);
    }
}

/// Counts a stop job while it runs; dropped when it ends, a panic included.
struct StopRunning(Orchestrator);

impl Drop for StopRunning {
    fn drop(&mut self) {
        self.0
            .inner
            .stop_jobs
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Counts a revocation job while it runs; dropped when it ends, a panic
/// included.
struct RevocationRunning(Orchestrator);

impl Drop for RevocationRunning {
    fn drop(&mut self) {
        self.0
            .inner
            .revocation_jobs
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The result of a revocation: the revoked grant, and the tasks the call
/// canceled (`None`: it finished a revocation an earlier call or run began).
pub type Revocation = (Grant, Option<Vec<String>>);

/// A revocation job: [`Orchestrator::spawn_revocation`].
pub type RevocationJob = tokio::task::JoinHandle<Result<Revocation, OrchestratorError>>;

/// A stop job: [`Orchestrator::spawn_stop`].
pub type StopJob = tokio::task::JoinHandle<Result<Option<TaskRecord>, OrchestratorError>>;

/// A pause's stop job: the tasks it canceled, sorted.
pub type PauseJob = tokio::task::JoinHandle<Result<Vec<String>, OrchestratorError>>;

/// A revocation that is committed and not yet finished: what
/// [`Orchestrator::commit_revocation`] decided under the admission lock, and
/// the claim that keeps the tick from finishing it meanwhile. Run it with
/// [`Orchestrator::finish_revocation`] or [`Orchestrator::spawn_revocation`].
/// Dropping it unfinished leaves the revocation pending, which the tick
/// resumes.
#[must_use = "a committed revocation is finished by a job"]
pub struct RevocationCommit {
    claim: RevocationClaim,
    grant_id: Uuid7,
    reason: String,
    what: Committed,
}

enum Committed {
    /// An earlier revocation of the grant began and did not finish: the job
    /// resumes it.
    Resume,
    /// The commit just made: the plan and the tasks it marked.
    New {
        plan: Box<RevocationPlan>,
        canceled: HashMap<String, TaskRecord>,
    },
}

/// What the commit of a pause marked: the tasks, their stop jobs' claims
/// (held by whoever stops them) and the first failure.
#[derive(Default)]
struct PausedMarks {
    marked: Vec<TaskRecord>,
    claims: Vec<StopClaim>,
    failed: Option<OrchestratorError>,
}

/// The cancel outcome as transition metadata.
pub(super) fn outcome_fields(o: CancelOutcome) -> serde_json::Value {
    json!({
        "runtime_stopped": o.runtime_stopped,
        "runtime_may_continue": o.runtime_may_continue,
    })
}

impl Orchestrator {
    /// Cancel a non-terminal task with `reason` (`canceled_by_requester` or
    /// `canceled_by_provider`): `CANCELED` at once, then the proxy and the
    /// runtime are stopped where they can be, then A is told, with
    /// `runtime_stopped` and `runtime_may_continue` set truthfully. Returns
    /// the canceled task, or `None` if it had already ended.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn cancel_task(
        &self,
        task_id: &str,
        reason: TaskReason,
    ) -> Result<Option<TaskRecord>, OrchestratorError> {
        // A stop job already on the task means it is `CANCELED` and being
        // stopped: nothing more to cancel.
        let Some(claim) = self.claim_stop(task_id) else {
            return Ok(None);
        };
        let Some(t) = self.mark_canceled(task_id, reason)? else {
            return Ok(None);
        };
        let done = self.run_stop(&t).await;
        drop(claim);
        done
    }

    /// The stop job of a canceled task: the runtime and proxy are stopped
    /// (a start in flight is waited for first, [`Self::stop_runtime`]), A is
    /// told with the final event and, if A's `CancelTask` asked for this,
    /// the answer to it in the same commit
    /// ([`Self::finish_cancel`]), then the queue is flushed. Never aborts
    /// anything: a running item of a live process finishes or times out on
    /// its own.
    pub(super) async fn run_stop(
        &self,
        t: &TaskRecord,
    ) -> Result<Option<TaskRecord>, OrchestratorError> {
        let outcome = self.stop_everything(t).await;
        let done = self.finish_cancel(&t.task_id, outcome)?;
        self.flush().await;
        Ok(done)
    }

    /// Claim the stop job of `task_id`; `None` while another runs.
    pub(super) fn claim_stop(&self, task_id: &str) -> Option<StopClaim> {
        self.inner
            .stopping
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(task_id.to_owned())
            .then(|| StopClaim {
                orch: self.clone(),
                task_id: task_id.to_owned(),
            })
    }

    /// Run the stop job of an already marked task in its own task. It is
    /// tracked by `claim` (the mark of a live job) and holds nothing else;
    /// a panic in it leaves the task `cancel_pending`, which
    /// [`Self::finish_pending_cancels`] finds.
    pub(super) fn spawn_stop(&self, claim: StopClaim, t: TaskRecord) -> StopJob {
        let me = self.clone();
        // Counted before the task runs, so a join right after sees it.
        self.inner
            .stop_jobs
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let job = tokio::spawn(async move {
            let _running = StopRunning(me.clone());
            let done = me.run_stop(&t).await;
            drop(claim);
            done
        });
        self.track_job(job.abort_handle());
        job
    }

    /// The tick's pass over tasks left `CANCELED` with `cancel_pending`
    /// and no live stop job (the job panicked or was lost; before this
    /// only a restart finished them): each gets a stop job, as the
    /// reconciliation at start gives it one. Not a task whose grant's
    /// revocation runs or is owed: that revocation stops it and tells A.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub(super) fn finish_pending_cancels(&self) -> Result<usize, OrchestratorError> {
        let mut started = 0;
        let now = self.now();
        // A cancel nobody answers (B's stop, a pause, an unpairing) is
        // stopped inline by its caller. Most callers hold the job's claim;
        // the few that do not (an unreadable grant's end) are left alone
        // until older than their longest stop (a wait for a submit plus
        // the runtime cancel) and a margin. A's cancel always has its
        // job's claim.
        let grace = self
            .inner
            .config
            .cancel_timeout
            .saturating_mul(2)
            .saturating_add(std::time::Duration::from_secs(30));
        let grace = i64::try_from(grace.as_secs()).unwrap_or(i64::MAX);
        for t in self.inner.store.cancel_pending_tasks()? {
            if self.is_revoking(&t.grant_id) || self.revocation_owed(&t.grant_id)? {
                continue;
            }
            if t.cancel_answer.is_none()
                && now < t.terminal_at.unwrap_or(t.status_at).plus_seconds(grace)
            {
                continue;
            }
            let Some(claim) = self.claim_stop(&t.task_id) else {
                continue;
            };
            // Read again with the claim held: a job that ended just now
            // cleared the mark.
            let Some(t) = self.inner.store.task(&t.task_id)? else {
                continue;
            };
            if !t.cancel_pending {
                continue;
            }
            batonly_core::elog!(
                "batonly-connector: task {}: finishing a cancel that no stop job is running",
                batonly_core::log::untrusted(&t.task_id)
            );
            drop(self.spawn_stop(claim, t));
            started += 1;
        }
        Ok(started)
    }

    /// Test hook: mark `task_id` `CANCELED` with the cancel pending and no
    /// stop job, as a job that died leaves it (`answer`: as A's cancel
    /// would, with its request kept). Only built for tests.
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn mark_canceled_without_job(
        &self,
        task_id: &str,
        answer: Option<(serde_json::Value, Option<String>)>,
    ) -> bool {
        let a = answer.map(|(rpc_id, reply_to)| crate::store::CancelAnswer { rpc_id, reply_to });
        self.mark_canceled_answering(task_id, TaskReason::CanceledByRequester, a.as_ref())
            .ok()
            .flatten()
            .is_some()
    }

    /// Test hook: hold the in-process revocation mark of `grant_id` until
    /// the returned guard is dropped. Only built for tests.
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn hold_revocation_mark(&self, grant_id: &Uuid7) -> Option<Box<dyn Send>> {
        self.claim_revocation(grant_id)
            .map(|c| Box::new(c) as Box<dyn Send>)
    }

    /// Whether a revocation of `grant_id` runs in this process.
    fn is_revoking(&self, grant_id: &Uuid7) -> bool {
        self.inner
            .revoking
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(grant_id.as_str())
    }

    /// Whether a revocation of `grant_id` is owed (started, not finished):
    /// it stops the grant's tasks and tells A itself.
    fn revocation_owed(&self, grant_id: &Uuid7) -> Result<bool, OrchestratorError> {
        Ok(self.inner.store.revocation_progress(grant_id)?.is_some())
    }

    /// Whether a stop job runs for `task_id` in this process.
    #[must_use]
    pub fn is_stopping(&self, task_id: &str) -> bool {
        self.inner
            .stopping
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(task_id)
    }

    /// B stops one task (`batonly connector stop <task>`, #388; the
    /// desktop app's Stop through the control API, #387): the same stop as
    /// A's cancel or a revocation, with `canceled_by_provider`. A task that
    /// already ended, or that the connector is ending itself (a cap or
    /// timeout), is [`OrchestratorError::WrongState`].
    ///
    /// # Errors
    ///
    /// [`OrchestratorError::UnknownTask`], [`OrchestratorError::WrongState`],
    /// store failures.
    pub async fn cancel_by_provider(&self, task_id: &str) -> Result<TaskRecord, OrchestratorError> {
        let job = self.begin_cancel_by_provider(task_id)?;
        Self::stopped(job).await
    }

    /// The commit of B's stop ([`Self::cancel_by_provider`]) and nothing
    /// else: the stop job's claim, then the task `CANCELED` in the store
    /// (`cancel_pending`), with no await. The returned job cuts the proxy,
    /// stops the runtime and tells A; its task is the canceled one, with
    /// the cancel's flags once it has ended.
    ///
    /// # Errors
    ///
    /// As [`Self::cancel_by_provider`].
    pub fn begin_cancel_by_provider(&self, task_id: &str) -> Result<StopJob, OrchestratorError> {
        let t = self
            .inner
            .store
            .task(task_id)?
            .ok_or(OrchestratorError::UnknownTask)?;
        if t.state.is_terminal() {
            return Err(OrchestratorError::WrongState(t.state));
        }
        // A stop job already on the task means it is `CANCELED` and being
        // stopped: nothing more to cancel. The claim is taken before the
        // mark and held to the end of the job.
        let claim = self
            .claim_stop(task_id)
            .ok_or(OrchestratorError::WrongState(TaskState::Canceled))?;
        let t = self
            .mark_canceled(task_id, TaskReason::CanceledByProvider)?
            .ok_or(OrchestratorError::WrongState(TaskState::Canceled))?;
        Ok(self.spawn_stop(claim, t))
    }

    /// The end of a stop job begun by [`Self::begin_cancel_by_provider`]:
    /// the canceled task.
    ///
    /// # Errors
    ///
    /// The job's failure; [`OrchestratorError::JobLost`] if it panicked.
    pub async fn stopped(job: StopJob) -> Result<TaskRecord, OrchestratorError> {
        job.await
            .map_err(|e| OrchestratorError::JobLost(e.to_string()))??
            .ok_or(OrchestratorError::WrongState(TaskState::Canceled))
    }

    /// The admission lock, held by the caller across its own steps: nothing
    /// is admitted, approved, revoked or resubmitted meanwhile. For B's own
    /// key change (#279, plan § 2.3 step 6), whose switch runs under it.
    /// Never await anything that itself waits for admission while holding it.
    pub async fn admission_lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.inner.admission.lock().await
    }

    /// Whether serving is stopped for B's own device key change (#279).
    #[must_use]
    pub fn rotation_stopped(&self) -> bool {
        self.inner
            .rotation_stopped
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Set or clear the key-change stop only, cancelling nothing: for the
    /// daemon's start, from the state it persisted, before any request is
    /// admitted. The reconciliation then ends whatever is open
    /// ([`Self::cancel_open_while_paused`]) before it starts, reattaches or
    /// resubmits anything.
    pub fn set_rotation_stopped(&self, stopped: bool) {
        self.inner
            .rotation_stopped
            .store(stopped, std::sync::atomic::Ordering::SeqCst);
    }

    /// B's own key change, step 3a (#279, plan 2.3): from now on every new
    /// task is `REJECTED` with `provider_rotating`, and every non-terminal
    /// task ends `CANCELED` with `provider_key_rotated` through the same stop
    /// as a cancel (the runtime, the Mode 2 proxy and the Mode 3 attempt and
    /// its stream are stopped, the final event and the usage record are
    /// queued). The flag is set under the admission lock, so an admission
    /// that read it before is committed and listed by the pass. The caller
    /// has written its durable mark (`serving_stopped`) first. Returns the
    /// tasks this call ended, sorted.
    ///
    /// # Errors
    ///
    /// Store failures. The stop holds whatever failed; the next call (or
    /// tick) ends the rest.
    pub async fn stop_serving_for_rotation(&self) -> Result<Vec<String>, OrchestratorError> {
        {
            let _g = self.inner.admission.lock().await;
            self.set_rotation_stopped(true);
        }
        self.cancel_open_while_paused().await
    }

    /// B's own key change, step 8 (#279, R2-7): every revocation committed
    /// and not finished when the key changed is finished **locally**: its
    /// record is written if it is missing and its pending mark is cleared,
    /// and **nothing is sent**. Its revoked revision was signed with the old
    /// key and must never go out under the new ID; A forgets the old key's
    /// grant itself when it applies the key change. A gap in the audit log
    /// is logged, never a reason to leave it pending (the resume would send
    /// it). Returns how many were finished.
    ///
    /// # Errors
    ///
    /// The store cannot be read or written.
    pub fn finish_pending_revocations_locally(&self) -> Result<usize, OrchestratorError> {
        let mut n = 0;
        for (grant_id, reason) in self.inner.store.pending_revocations()? {
            match self.inner.store.grant(&grant_id) {
                Ok(Some(g)) if g.status == GrantStatus::Revoked => {
                    let logged = self.revocation_logged(&g).unwrap_or(false);
                    if !logged {
                        let wrote = self
                            .revocation_event(&g, &reason)
                            .and_then(|e| self.write_revocation_record(&g, &reason, Some(&e)));
                        if let Err(e) = wrote {
                            batonly_core::elog!(
                                "batonly-connector: key change: the record of the revocation of grant {grant_id} could not be written ({e}); it is finished without one"
                            );
                        }
                    }
                    self.inner
                        .store
                        .finish_revocation(&grant_id, self.now(), &[])?;
                }
                _ => self.inner.store.drop_pending_revocation(&grant_id)?,
            }
            n += 1;
        }
        Ok(n)
    }

    /// B's own key change, step 6a, store half (#279): keep the revoked
    /// revision of a grant the old key signed. No pending revocation is
    /// marked, nothing is sent to A and the requester's runtime token and
    /// copies are untouched: A forgets the old key's grant itself. Stored
    /// only if newer, so it is safe to repeat.
    ///
    /// # Errors
    ///
    /// Store errors.
    pub fn supersede_store(&self, revoked: &Grant) -> Result<(), OrchestratorError> {
        self.inner.store.put_grant(revoked)?;
        Ok(())
    }

    /// B's own key change, step 6a, audit half: the `Revocation` record of
    /// `revoked` with the reason `provider_key_rotated`, naming the grant
    /// that replaces it (none for an expired grant). Written once: a record
    /// already in the log is not written again, so a repeat after a kill
    /// writes only what is missing.
    ///
    /// # Errors
    ///
    /// The log could not be read or written (the caller tries again).
    pub fn supersede_audit(
        &self,
        revoked: &Grant,
        replaced_by: Option<&str>,
    ) -> Result<(), OrchestratorError> {
        if self.revocation_logged(revoked)? {
            return Ok(());
        }
        let event = AuditEvent::Revocation {
            revision: revoked.revision,
            reason: crate::revocation::PROVIDER_KEY_ROTATED.to_owned(),
            canceled_tasks: Vec::new(),
            replaced_by: replaced_by.map(str::to_owned),
        };
        self.write_revocation_record(
            revoked,
            crate::revocation::PROVIDER_KEY_ROTATED,
            Some(&event),
        )
    }

    /// Why every open task ends and no new one runs, if something says so:
    /// B's own key change (`provider_key_rotated`, which wins) or B's pause
    /// (`sharing_paused`).
    pub(super) fn stop_reason(&self) -> Option<TaskReason> {
        if self.rotation_stopped() {
            Some(TaskReason::ProviderKeyRotated)
        } else {
            self.sharing_paused().map(|_| TaskReason::SharingPaused)
        }
    }

    /// Since when B has paused sharing, if B has ([`Self::pause_sharing`]).
    #[must_use]
    pub fn sharing_paused(&self) -> Option<Timestamp> {
        *self
            .inner
            .sharing_paused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether `peer`'s pair is unverified (its safety code check failed or
    /// did not finish, or its device key rotated and B has not re-verified
    /// it; [`super::Deps::unverified`]): admission refuses its new tasks with
    /// `peer_unverified`, its answers to `INPUT_REQUIRED` are refused, a
    /// task of it that waits for approval or to start is canceled instead,
    /// and no automatic resubmission starts for it.
    #[must_use]
    pub fn peer_unverified(&self, peer: &DeviceId) -> bool {
        (self.inner.unverified)(peer)
    }

    /// Ask the runtime's readiness now and tell the observer (C87, #1772): the daemon's look at a gateway that did not
    /// answer, so the status sees it come back with no card to start. The same ask as a card's start makes.
    pub async fn look_at_readiness(&self) {
        let readiness = self.inner.adapter.readiness().await;
        self.saw_readiness(&readiness);
    }

    /// Be told of every readiness the runtime gives the orchestrator (at
    /// start and at each task start), for the connector's status.
    pub fn set_readiness_observer(&self, observer: super::ReadinessObserver) {
        *self
            .inner
            .readiness_observer
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(observer);
    }

    /// Set how the orchestrator learns that a requester's pinned
    /// encryption key can't be used (`PeerRecord::enc_key_invalid`; the
    /// daemon, which owns the pins, sets it). Until set, no key is.
    pub fn set_key_unusable_check(&self, check: super::PeerCheck) {
        *self
            .inner
            .key_unusable
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = check;
    }

    /// Whether `peer`'s pinned encryption key can't be used
    /// ([`Self::set_key_unusable_check`]): nothing can be sent to it, so
    /// nothing new is taken on for it either. Admission refuses its new
    /// tasks with `peer_key_unusable`, its answers to `INPUT_REQUIRED` are
    /// refused, a task of it that waits for approval or to start is
    /// canceled instead, and no automatic resubmission starts for it. What
    /// already runs goes on (its events are dropped, as nothing can be
    /// sealed to it; A reads the task once the key is usable again).
    #[must_use]
    pub fn peer_key_unusable(&self, peer: &DeviceId) -> bool {
        let check = std::sync::Arc::clone(
            &self
                .inner
                .key_unusable
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        check(peer)
    }

    /// Why nothing new runs for `peer`, if anything stops it: its pinned
    /// encryption key can't be used (`peer_key_unusable`, first: no
    /// re-verification can clear it), or its pair is unverified
    /// (`peer_unverified`).
    #[must_use]
    pub fn peer_refusal(&self, peer: &DeviceId) -> Option<TaskReason> {
        if self.peer_key_unusable(peer) {
            Some(TaskReason::PeerKeyUnusable)
        } else if self.peer_unverified(peer) {
            Some(TaskReason::PeerUnverified)
        } else {
            None
        }
    }

    /// Set how the orchestrator learns whether B holds the pair with a
    /// requester as own-device (pairing.md § Own devices; the daemon,
    /// which owns the pins, sets it). Until set, no pair is held.
    pub fn set_own_device_check(&self, check: super::PeerCheck) {
        *self
            .inner
            .own_device
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = check;
    }

    /// Whether B holds the pair with `peer` as own-device
    /// ([`Self::set_own_device_check`]): B's user marked it, and B treats
    /// it as verified with the version 2 code. Mode 3 runs only for such a
    /// pair (mode3.md § 14): admission, B's approval and the start of a
    /// task that waited all check it ([`policy::AdmissionContext::own_device`]),
    /// and an open Mode 3 task ends when it stops being true
    /// ([`Self::cancel_open_mode3_tasks_of`]).
    #[must_use]
    pub fn holds_own_device(&self, peer: &DeviceId) -> bool {
        let check = std::sync::Arc::clone(
            &self
                .inner
                .own_device
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        check(peer)
    }

    /// The [`policy::Mode3Context`] for an admission or re-check of a task
    /// in `mode`. `served` is true only with the daemon's Mode 3 switch on
    /// and a host installed ([`Self::serves_mode3`]); `relay_stream` is the
    /// live value from the relay hello ([`Self::set_relay_stream`]).
    ///
    /// The Mode 3 tasks that are not terminal count across every grant (the
    /// limits are connector-wide and per requester), and so does every
    /// sandbox of a terminal task that is not yet gone (a torn-down or kept
    /// sandbox holds its slot until its files and keys are removed). The
    /// task being checked does not count (a resubmission's predecessor does,
    /// while its sandbox is not gone). A store that cannot be read counts as full, so the limit
    /// refuses rather than admits. Other modes do not read the store: the
    /// counts only matter to Mode 3.
    pub(super) fn mode3_context<'a>(
        &self,
        mode: Mode,
        agent_id: &str,
        sender: &DeviceId,
        this_task: Option<&str>,
    ) -> policy::Mode3Context<'a> {
        let (open, open_for_peer) = if mode == Mode::AHostsExecution {
            mode3_counts(
                self.inner.store.open_tasks(),
                self.inner.store.tunnels_needing_cleanup(),
                sender,
                this_task,
            )
        } else {
            (0, 0)
        };
        policy::Mode3Context {
            served: self.serves_mode3(),
            template_problem: self.mode3_template_problem(mode, agent_id, sender),
            relay_stream: self
                .inner
                .relay_stream
                .load(std::sync::atomic::Ordering::Acquire),
            open,
            open_for_peer,
            max_concurrent: self.inner.config.max_mode3_concurrent,
            max_per_peer: self.inner.config.max_mode3_per_peer,
        }
    }

    /// Whether the agent's template fails the live check of § 7.1 now: no
    /// approval, a shape that is not allowed, or content that is not the
    /// approved content. Run on every admission and re-check of a Mode 3
    /// task (after the own-device check, in `policy::admit`), never for other
    /// modes. It reads and hashes the template, so it runs only for a pair
    /// B holds as own-device (the others are refused before it matters).
    /// A connector without a data folder (a test setup) has no
    /// template to check; it does not serve Mode 3 either, and the daemon
    /// sets `served` only with a data folder.
    fn mode3_template_problem(
        &self,
        mode: Mode,
        agent_id: &str,
        sender: &DeviceId,
    ) -> Option<&'static str> {
        if mode != Mode::AHostsExecution || !self.holds_own_device(sender) {
            return None;
        }
        let dir = self.inner.config.connector_dir.as_deref()?;
        match crate::mode3::template::mode3_template_ok(dir, agent_id) {
            // Only a template for the runtime this connector runs Mode 3 on.
            Ok((approval, _)) if approval.runtime != self.inner.config.mode3_runtime => {
                Some("the template is not one this connector serves")
            }
            Ok(_) => None,
            Err(e) => {
                batonly_core::elog!("batonly-connector: mode 3 template of agent {agent_id}: {e}");
                Some("the template is not approved or has changed")
            }
        }
    }

    /// The pair with `peer` failed a check on this device (B's user said
    /// the words don't match, or a reveal did not open the commitment):
    /// every open task of it ends `CANCELED` with `peer_unverified`, through
    /// the same stop as a cancel. Returns the tasks canceled, sorted.
    ///
    /// # Errors
    ///
    /// The first store failure (the other tasks are still canceled).
    pub async fn cancel_open_tasks_of(
        &self,
        peer: &DeviceId,
    ) -> Result<Vec<String>, OrchestratorError> {
        self.cancel_tasks_of(peer, TaskReason::PeerUnverified, |_| true)
            .await
    }

    /// B stopped holding the pair with `peer` as own-device (mode3.md §
    /// 14.2, Withdrawing): every open Mode 3 task of it, running ones
    /// included, ends `CANCELED` with `reason`, through the same stop as a
    /// cancel. `reason` is `mode3_not_own_device` when B's user withdrew
    /// the mark, and the event's own reason when the pair stopped being
    /// held another way (`peer_unverified`, `peer_key_unusable`,
    /// `peer_key_rotated`, `peer_unpaired`). Tasks in Modes 1 and 2 are
    /// left as they are. Returns the tasks canceled, sorted.
    ///
    /// # Errors
    ///
    /// The first store failure (the other tasks are still canceled).
    pub async fn cancel_open_mode3_tasks_of(
        &self,
        peer: &DeviceId,
        reason: TaskReason,
    ) -> Result<Vec<String>, OrchestratorError> {
        self.cancel_tasks_of(peer, reason, |t| t.mode == Mode::AHostsExecution)
            .await
    }

    /// The requesters of the open Mode 3 tasks, each once.
    ///
    /// # Errors
    ///
    /// A store failure.
    pub fn open_mode3_requesters(&self) -> Result<Vec<DeviceId>, OrchestratorError> {
        let mut peers: Vec<DeviceId> = Vec::new();
        for t in self.inner.store.open_tasks()? {
            if t.mode == Mode::AHostsExecution && !peers.contains(&t.requester) {
                peers.push(t.requester);
            }
        }
        Ok(peers)
    }

    /// Cancel `peer`'s open tasks that `which` picks, with `reason`.
    async fn cancel_tasks_of(
        &self,
        peer: &DeviceId,
        reason: TaskReason,
        which: impl Fn(&TaskRecord) -> bool,
    ) -> Result<Vec<String>, OrchestratorError> {
        let mut failed: Option<OrchestratorError> = None;
        let mut claims = Vec::new();
        let marked = {
            let _g = self.inner.admission.lock().await;
            let mut marked = Vec::new();
            for t in self.inner.store.open_tasks()? {
                if &t.requester != peer || !which(&t) {
                    continue;
                }
                // The stop job's claim, held to the end of this call: the
                // tick finds a job for the task and leaves it alone.
                let Some(claim) = self.claim_stop(&t.task_id) else {
                    continue;
                };
                match self.mark_canceled(&t.task_id, reason) {
                    Ok(Some(t)) => {
                        claims.push(claim);
                        marked.push(t);
                    }
                    Ok(None) => {}
                    Err(e) => failed = failed.or(Some(e)),
                }
            }
            marked
        };
        let outcomes = futures_util::future::join_all(
            marked
                .iter()
                .map(|t| async move { (t.task_id.clone(), self.stop_everything(t).await) }),
        )
        .await;
        let mut canceled = Vec::new();
        for (task_id, o) in outcomes {
            match self.finish_cancel(&task_id, o) {
                Ok(_) => canceled.push(task_id),
                Err(e) => failed = failed.or(Some(e)),
            }
        }
        self.flush().await;
        drop(claims);
        if let Some(e) = failed {
            return Err(e);
        }
        canceled.sort();
        Ok(canceled)
    }

    /// Set or clear the pause flag only, cancelling nothing: for the
    /// daemon's start, from the state it persisted, before any request is
    /// admitted.
    pub fn set_sharing_paused(&self, since: Option<Timestamp>) {
        *self
            .inner
            .sharing_paused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = since;
    }

    /// "Stop sharing now" (#389): from now on every new task is `REJECTED`
    /// with `sharing_paused`, no task is started or approved and no
    /// automatic resubmission starts, and every non-terminal task (running,
    /// waiting for B or for A, queued) ends `CANCELED` with
    /// `sharing_paused`, through the same stop as a cancel: the Mode 2
    /// proxy and the runtime are stopped where they can be, the usage
    /// record and `credential.release` go out, and A is told the reason.
    /// Grants and pairings are kept. `since` is kept from an earlier pause.
    /// Returns the tasks this call canceled, sorted.
    ///
    /// Calling it again while paused cancels anything still open; the tick
    /// does too ([`Self::cancel_open_while_paused`]).
    ///
    /// # Errors
    ///
    /// Store failures. The pause holds whatever failed; every task that
    /// could be canceled was, and the next tick retries the rest.
    pub async fn pause_sharing(&self, since: Timestamp) -> Result<Vec<String>, OrchestratorError> {
        let job = self.begin_pause_sharing(since).await?;
        Self::paused(job).await
    }

    /// The commit of a pause ([`Self::pause_sharing`]) and nothing else:
    /// under the admission lock the pause flag is set and every open task is
    /// marked `CANCELED` (`cancel_pending`, each with its stop job's claim,
    /// held by the returned job). No await on a runtime or a network. The
    /// job stops them all at once, tells A and flushes; a task it did not
    /// finish (a panic) is finished by the tick.
    ///
    /// # Errors
    ///
    /// Store failures while marking come back from the job, after the other
    /// tasks are stopped.
    pub async fn begin_pause_sharing(
        &self,
        since: Timestamp,
    ) -> Result<PauseJob, OrchestratorError> {
        {
            // Under the admission lock: an admission that read the flag
            // before it was set has committed its task by now, and the
            // pass below lists it.
            let _g = self.inner.admission.lock().await;
            let mut p = self
                .inner
                .sharing_paused
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if p.is_none() {
                *p = Some(since);
            }
        }
        let marks = self.mark_open_while_paused().await;
        Ok(self.spawn_pause_stops(marks))
    }

    /// The end of a pause job: the tasks it canceled, sorted.
    ///
    /// # Errors
    ///
    /// The job's first failure; [`OrchestratorError::JobLost`] if it
    /// panicked.
    pub async fn paused(job: PauseJob) -> Result<Vec<String>, OrchestratorError> {
        job.await
            .map_err(|e| OrchestratorError::JobLost(e.to_string()))?
    }

    /// While sharing is paused: cancel every non-terminal task with
    /// `sharing_paused` (nothing when it is not paused). A task that cannot
    /// be marked is skipped and the error returned after the others are
    /// stopped and A told.
    ///
    /// # Errors
    ///
    /// The first store failure.
    pub(super) async fn cancel_open_while_paused(&self) -> Result<Vec<String>, OrchestratorError> {
        // The same pass for B's pause and for B's own key change (#279
        // step 3c): the reason differs, and is read again at the commit.
        if self.stop_reason().is_none() {
            return Ok(Vec::new());
        }
        let marks = self.mark_open_while_paused().await;
        self.stop_marked(marks).await
    }

    /// The commit half of [`Self::cancel_open_while_paused`]: under the
    /// admission lock, mark every open task `CANCELED` and claim its stop
    /// job. Nothing when nothing says to stop (B's pause or B's own key
    /// change, [`Self::stop_reason`]).
    async fn mark_open_while_paused(&self) -> PausedMarks {
        let mut marks = PausedMarks::default();
        let Some(reason) = self.stop_reason() else {
            return marks;
        };
        let _g = self.inner.admission.lock().await;
        let open = match self.inner.store.open_tasks() {
            Ok(o) => o,
            Err(e) => {
                marks.failed = Some(e.into());
                return marks;
            }
        };
        for t in open {
            let Some(claim) = self.claim_stop(&t.task_id) else {
                continue;
            };
            match self.mark_canceled(&t.task_id, reason) {
                Ok(Some(t)) => {
                    marks.claims.push(claim);
                    marks.marked.push(t);
                }
                Ok(None) => {}
                Err(e) => marks.failed = marks.failed.or(Some(e)),
            }
        }
        marks
    }

    /// The job half: stop what the commit marked, every stop at once (so N
    /// slow stops take as long as one), tell A, flush, release the claims.
    async fn stop_marked(&self, marks: PausedMarks) -> Result<Vec<String>, OrchestratorError> {
        let PausedMarks {
            marked,
            claims,
            mut failed,
        } = marks;
        let outcomes = futures_util::future::join_all(
            marked
                .iter()
                .map(|t| async move { (t.task_id.clone(), self.stop_everything(t).await) }),
        )
        .await;
        // Each task's notice on its own: one store failure leaves the
        // others told (a task left `cancel_pending` is finished on restart).
        let mut canceled = Vec::new();
        for (task_id, o) in outcomes {
            match self.finish_cancel(&task_id, o) {
                Ok(_) => canceled.push(task_id),
                Err(e) => failed = failed.or(Some(e)),
            }
        }
        self.flush().await;
        drop(claims);
        if let Some(e) = failed {
            return Err(e);
        }
        canceled.sort();
        Ok(canceled)
    }

    /// Run [`Self::stop_marked`] as a job in its own task, counted with the
    /// stop jobs ([`Self::join_stop_jobs`]).
    fn spawn_pause_stops(&self, marks: PausedMarks) -> PauseJob {
        let me = self.clone();
        self.inner
            .stop_jobs
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let job = tokio::spawn(async move {
            let _running = StopRunning(me.clone());
            me.stop_marked(marks).await
        });
        self.track_job(job.abort_handle());
        job
    }

    /// While nothing new may run for `requester` ([`Self::peer_refusal`]:
    /// its pinned key can't be used, or its pair is unverified), cancel
    /// `task_id` with that reason and say so.
    pub(super) async fn cancel_if_unverified(&self, task_id: &str, requester: &DeviceId) -> bool {
        let Some(reason) = self.peer_refusal(requester) else {
            return false;
        };
        let _ = self.cancel_task(task_id, reason).await;
        true
    }

    /// A Mode 3 task whose requester B no longer holds as own-device
    /// (mode3.md § 14.2): cancel it with `mode3_not_own_device` and say
    /// so. Other modes are left alone.
    pub(super) async fn cancel_if_not_own_device(&self, t: &TaskRecord) -> bool {
        if t.mode != Mode::AHostsExecution || self.holds_own_device(&t.requester) {
            return false;
        }
        let _ = self
            .cancel_task(&t.task_id, TaskReason::Mode3NotOwnDevice)
            .await;
        true
    }

    /// While paused, cancel `task_id` with `sharing_paused` and say so.
    pub(super) async fn cancel_if_paused(&self, task_id: &str) -> bool {
        let Some(reason) = self.stop_reason() else {
            return false;
        };
        let _ = self.cancel_task(task_id, reason).await;
        true
    }

    /// "Resume sharing": new tasks are admitted again. Returns whether
    /// sharing was paused. Tasks the pause canceled stay canceled (A sends
    /// them again as new tasks).
    pub fn resume_sharing(&self) -> bool {
        self.inner
            .sharing_paused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .is_some()
    }

    /// Claim the end of a non-terminal task for the connector itself (a
    /// cap, key reason, timeout or proxy end) before its slow runtime stop:
    /// `None` if another end already holds it. While the claim is held a
    /// cancel finds nothing to cancel ([`Self::mark_canceled`]), so the task
    /// ends with the connector's reason and only one stop runs.
    pub(super) fn claim_end(&self, task_id: &str) -> Option<EndClaim> {
        self.inner
            .ending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(task_id.to_owned())
            .then(|| EndClaim {
                orch: self.clone(),
                task_id: task_id.to_owned(),
            })
    }

    /// Tests: hold the end of `task_id` as a kill does between its claim and
    /// its commit; dropping the result releases it. `None` if another end
    /// holds it.
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    #[must_use]
    pub fn hold_claimed_end_for_test(
        &self,
        task_id: &str,
    ) -> Option<Box<dyn std::any::Any + Send>> {
        self.claim_end(task_id)
            .map(|c| Box::new(c) as Box<dyn std::any::Any + Send>)
    }

    /// Whether the connector is ending the task itself right now (a claim
    /// from [`Self::claim_end`] is held): that end will give the reason.
    pub(super) fn is_ending(&self, task_id: &str) -> bool {
        self.inner
            .ending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(task_id)
    }

    /// Step one of every cancel: the task is `CANCELED` in the store, so
    /// any later runtime output is discarded. A is told in
    /// [`Self::finish_cancel`]. `None` if the task already ended or the
    /// connector is ending it ([`Self::claim_end`]).
    pub(super) fn mark_canceled(
        &self,
        task_id: &str,
        reason: TaskReason,
    ) -> Result<Option<TaskRecord>, OrchestratorError> {
        self.mark_canceled_answering(task_id, reason, None)
    }

    /// [`Self::mark_canceled`], keeping `answer` (A's `CancelTask`
    /// request) with the mark, for whoever finishes the cancel to answer.
    pub(super) fn mark_canceled_answering(
        &self,
        task_id: &str,
        reason: TaskReason,
        answer: Option<&crate::store::CancelAnswer>,
    ) -> Result<Option<TaskRecord>, OrchestratorError> {
        // Held for the store update only, so a kill that claims next sees
        // the task terminal.
        let Some(_claim) = self.claim_end(task_id) else {
            return Ok(None);
        };
        let now = self.now();
        let t = self.inner.store.update_task(task_id, |t| {
            if t.state.is_terminal() {
                return None;
            }
            t.state = TaskState::Canceled;
            t.cancel_pending = true;
            t.cancel_answer = answer.cloned();
            t.status_at = now;
            t.updated_at = now;
            t.terminal_at = Some(now);
            // Its web-page count finishes with it (C73); a canceled card
            // carries none.
            self.note_lookup_end(t, TaskState::Canceled, &mut serde_json::Map::new());
            t.meta = Self::current_meta(t, &super::obj(json!({ "reason": reason })));
            Some(Vec::new())
        })?;
        if t.is_some() {
            self.stop_driver(task_id);
        }
        Ok(t)
    }

    /// Wait until no start of `task_id` is inside its submit to the
    /// runtime, at most [`super::Config::cancel_timeout`]. Whether it had to wait.
    async fn wait_submit(&self, task_id: &str) -> bool {
        let submitting = || {
            self.inner
                .submitting
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains(task_id)
        };
        if !submitting() {
            return false;
        }
        let _ = tokio::time::timeout(self.inner.config.cancel_timeout, async {
            while submitting() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await;
        true
    }

    /// Stop the Mode 2 proxy and the runtime task together. The proxy is
    /// polled first (`biased`): its first step closes the task's key and
    /// ends the session (new model calls are refused, the call in flight
    /// is aborted) before anything waits. It then waits for the aborted
    /// call's true cost (up to the proxy's `reconcile_wait`) while the
    /// runtime is cancelled, so a stop takes the longer of the two, not
    /// their sum.
    pub(super) async fn stop_everything(&self, t: &TaskRecord) -> CancelOutcome {
        let proxy = async {
            if self.metered(t) {
                self.stop_mode2(&t.task_id).await;
            }
        };
        let ((), out) = tokio::join!(biased; proxy, self.stop_runtime(t));
        out
    }

    /// A revocation's stops (its plan's step 2), all at once. Every Mode 2
    /// proxy the plan lists is cut first: the proxy stops are polled
    /// before the runtime cancels (`biased`), and a stop's first step
    /// closes the task's key and ends its session before anything waits.
    /// So no task's model calls keep flowing while a runtime cancel runs.
    /// The runtime cancels then run while the proxies wait for their
    /// aborted calls' true cost, so N slow stops take as long as one, and
    /// a revoked agent is not left running for that wait. Returns each
    /// canceled task's cancel outcome.
    async fn stop_revoked(
        &self,
        plan: &RevocationPlan,
        canceled: &HashMap<String, TaskRecord>,
    ) -> HashMap<String, CancelOutcome> {
        let proxies = plan.actions.iter().filter_map(|a| match a {
            RevocationAction::StopMode2Proxy { task_id } => Some(self.stop_mode2(task_id)),
            _ => None,
        });
        let runtimes = plan
            .actions
            .iter()
            .filter_map(|a| match a {
                RevocationAction::CancelRuntimeTask { task_id } => canceled.get(task_id),
                _ => None,
            })
            .map(|t| async move { (t.task_id.clone(), self.stop_runtime(t).await) });
        let (_, done) = tokio::join!(
            biased;
            futures_util::future::join_all(proxies),
            futures_util::future::join_all(runtimes),
        );
        done.into_iter().collect()
    }

    pub(super) async fn stop_runtime(&self, t: &TaskRecord) -> CancelOutcome {
        // A start that is inside `adapter.submit` is waited for (within
        // `cancel_timeout`) before the handle is read, so the runtime turn
        // it just began is stopped and reported truthfully, not "could not
        // stop" with the handle not back yet. The start's own end then
        // finds the task terminal and cancels again, harmlessly.
        let waited;
        let t = if self.wait_submit(&t.task_id).await {
            match self.inner.store.task(&t.task_id) {
                Ok(Some(fresh)) => {
                    waited = fresh;
                    &waited
                }
                _ => t,
            }
        } else {
            t
        };
        // A Mode 3 task with no attempt here (it ended, or it began before
        // a restart): its turn ran in that attempt's gateway, never in
        // B's own runtime, which is not asked about its handle. The
        // attempt's teardown and the sweep stop that gateway.
        if t.mode == Mode::AHostsExecution && !self.inner.adapter.has_mode3_attempt(&t.task_id) {
            return if t.runtime.maybe_submitted() {
                CancelOutcome::NOT_STOPPED
            } else {
                CancelOutcome {
                    runtime_stopped: true,
                    runtime_may_continue: false,
                }
            };
        }
        let Some(h) = &t.runtime.handle else {
            if t.runtime.maybe_submitted() {
                // Submission started, but the handle never came back: the
                // runtime may have the message.
                return CancelOutcome::NOT_STOPPED;
            }
            // Never reached the runtime.
            return CancelOutcome {
                runtime_stopped: true,
                runtime_may_continue: false,
            };
        };
        let r = tokio::time::timeout(
            self.inner.config.cancel_timeout,
            self.inner.adapter.cancel(h),
        )
        .await;
        match r {
            Ok(Ok(o)) => o,
            Ok(Err(AdapterError::NotFound)) => CancelOutcome {
                runtime_stopped: false,
                runtime_may_continue: self.inner.adapter.capabilities().may_resume_after_restart,
            },
            _ => CancelOutcome::NOT_STOPPED,
        }
    }

    /// Tell A a task was canceled, in one transaction: the `CANCELED` event
    /// with the cancel outcome, then for Mode 2 the usage record and
    /// `credential.release`.
    pub(super) fn finish_cancel(
        &self,
        task_id: &str,
        outcome: CancelOutcome,
    ) -> Result<Option<TaskRecord>, OrchestratorError> {
        Ok(self.inner.store.update_task(task_id, |t| {
            if !t.cancel_pending {
                return None;
            }
            t.cancel_pending = false;
            let reason = t
                .meta
                .get("reason")
                .cloned()
                .unwrap_or(json!(TaskReason::CanceledByProvider));
            let detail = match reason.as_str() {
                Some("canceled_by_requester") => "Canceled by you",
                Some("sharing_paused") => "B paused sharing",
                Some("provider_key_rotated") => "B is changing its device key",
                Some("grant_revoked") => "B stopped sharing this agent",
                Some("peer_unpaired") => "You unpaired from B",
                Some("peer_key_rotated") => {
                    "Your device key changed; B must re-check the safety code"
                }
                Some("mode3_not_own_device") => "B no longer has this pair marked as an own device",
                _ => "Canceled by B",
            };
            let mut fields = super::obj(outcome_fields(outcome));
            fields.insert("reason".into(), reason);
            let tr = Transition {
                state: TaskState::Canceled,
                fields,
                detail: Some(detail.into()),
                message: None,
            };
            let answer = t.cancel_answer.take();
            let mut out = self.apply(t, tr);
            // A's `CancelTask` is answered here, in the commit of the
            // final event, with the task as it now is (flags included): A
            // ignores the flags of anything that reaches it once its view
            // is terminal, so an earlier answer would lose them.
            if let Some(a) = answer {
                let task = serde_json::to_value(Self::to_task(t)).unwrap_or(Value::Null);
                out.push(OutboxMessage {
                    id: crate::ids::new_id(),
                    recipient: t.requester.clone(),
                    reply_to: a.reply_to,
                    payload: Outbound::Response {
                        rpc: batonly_core::a2a::JsonRpcResponse::ok(a.rpc_id, task),
                    },
                });
            }
            Some(out)
        })?)
    }

    /// B approves task `task_id` having been shown the view `view` (at
    /// least [`crate::approval_view::VIEW_PREFIX_CHARS`] characters of
    /// [`crate::approval_view::PendingApproval::view`]). The view is built
    /// again from the task as it is now; the approval is refused, with
    /// nothing changed, when it differs
    /// ([`OrchestratorError::ViewChanged`]), when a file is not shown in
    /// full ([`OrchestratorError::FilesNotShown`]), or when part of the
    /// message can't be shown and `unseen_ack` is not set
    /// ([`OrchestratorError::UnseenNotAcknowledged`]). Then as
    /// [`Self::approve`].
    ///
    /// # Errors
    ///
    /// Those refusals, and [`Self::approve`]'s.
    pub async fn approve_view(
        &self,
        task_id: &str,
        view: &str,
        unseen_ack: bool,
    ) -> Result<TaskRecord, OrchestratorError> {
        let t = self
            .inner
            .store
            .task(task_id)?
            .ok_or(OrchestratorError::UnknownTask)?;
        if t.state != TaskState::AuthRequired {
            return Err(OrchestratorError::WrongState(t.state));
        }
        let previews = self.inner.store.file_previews(task_id)?;
        let shown = crate::approval_view::pending_approval(&t, &previews);
        if !crate::approval_view::view_matches(&shown.view, view) {
            return Err(OrchestratorError::ViewChanged);
        }
        if !shown.ready {
            return Err(OrchestratorError::FilesNotShown(
                t.files_not_shown(&previews).len(),
            ));
        }
        if !shown.unseen.is_empty() && !unseen_ack {
            return Err(OrchestratorError::UnseenNotAcknowledged);
        }
        let seen = Seen::of(&t);
        Box::pin(self.decide(task_id, ApprovalOutcome::Approved, Some(&seen), None)).await
    }

    /// B declines a waiting task, with an optional note for A (#407):
    /// [`Self::approve`] with [`ApprovalOutcome::Denied`]. When the decline
    /// takes effect as `approval_denied`, the note is the status message
    /// and `detail` of A's `REJECTED` (or `FAILED`, mid-task) event, and
    /// is kept in B's own record of the decision (the grant's log). A decline that ends
    /// otherwise (past its deadline: `approval_timeout`) sends no note.
    ///
    /// # Errors
    ///
    /// As [`Self::approve`].
    pub async fn decline(
        &self,
        task_id: &str,
        note: Option<&policy::DeclineNote>,
    ) -> Result<TaskRecord, OrchestratorError> {
        Box::pin(self.decide(task_id, ApprovalOutcome::Denied, None, note)).await
    }

    /// B answers an approval request (#16), or it timed out.
    ///
    /// At task start: on approval the grant is checked again against its
    /// current revision and the task starts; otherwise it ends `REJECTED`.
    /// Mid-task (the runtime asked): approval returns the task to
    /// `WORKING`; a refusal or timeout ends it `FAILED`. A's answer to
    /// `INPUT_REQUIRED` in a task under approval: approval sends it to the
    /// runtime; a refusal or timeout ends the task `FAILED`.
    ///
    /// B approves only what B was shown: while a file in the message is not
    /// shown in full, approval is refused
    /// ([`OrchestratorError::FilesNotShown`]) and nothing changes. This
    /// call does not check the view B was shown: B's approvals go through
    /// [`Self::approve_view`]; this one is for denials, timeouts and
    /// callers that show the message themselves.
    ///
    /// # Errors
    ///
    /// [`OrchestratorError::UnknownTask`], [`OrchestratorError::WrongState`],
    /// [`OrchestratorError::FilesNotShown`], store or audit failures.
    pub async fn approve(
        &self,
        task_id: &str,
        outcome: ApprovalOutcome,
    ) -> Result<TaskRecord, OrchestratorError> {
        Box::pin(self.decide(task_id, outcome, None, None)).await
    }

    /// [`Self::approve`]; with `seen`, only the wait B was shown is decided:
    /// every state change checks it in its own commit, and one that no
    /// longer matches is refused ([`OrchestratorError::ViewChanged`]).
    /// `note`: B's note on a decline ([`Self::decline`]).
    #[allow(clippy::too_many_lines)] // one linear re-admission sequence
    async fn decide(
        &self,
        task_id: &str,
        outcome: ApprovalOutcome,
        seen: Option<&Seen>,
        note: Option<&policy::DeclineNote>,
    ) -> Result<TaskRecord, OrchestratorError> {
        let t = self
            .inner
            .store
            .task(task_id)?
            .ok_or(OrchestratorError::UnknownTask)?;
        if t.state != TaskState::AuthRequired {
            return Err(OrchestratorError::WrongState(t.state));
        }
        if seen.is_some_and(|s| !s.matches(&t)) {
            return Err(OrchestratorError::ViewChanged);
        }
        // Paused (#389): nothing is approved; the task ends as the pause
        // ends every task. A decline or timeout still applies.
        if outcome == ApprovalOutcome::Approved
            && let Some(reason) = self.stop_reason()
        {
            self.cancel_task(task_id, reason).await?;
            return Err(if reason == TaskReason::ProviderKeyRotated {
                OrchestratorError::ProviderRotating
            } else {
                OrchestratorError::SharingPaused
            });
        }
        if outcome == ApprovalOutcome::Approved && !t.awaits_runtime_request() {
            let previews = self.inner.store.file_previews(task_id)?;
            let not_shown = t.files_not_shown(&previews).len();
            if not_shown > 0 {
                return Err(OrchestratorError::FilesNotShown(not_shown));
            }
        }
        if t.mid_task_approval || t.answer_approval {
            return Box::pin(self.resolve_mid_task(&t, outcome, seen, note)).await;
        }
        // The pair became unverified while the task waited: it does not
        // start. A decline still applies.
        if outcome == ApprovalOutcome::Approved
            && let Some(reason) = self.peer_refusal(&t.requester)
        {
            self.cancel_task(task_id, reason).await?;
            return Err(if reason == TaskReason::PeerKeyUnusable {
                OrchestratorError::PeerKeyUnusable
            } else {
                OrchestratorError::PeerUnverified
            });
        }
        let mut ended_at_cap = None;
        let start = {
            // Serialised with admission and revocation: the grant read and
            // the state change see the same revision.
            let _g = self.inner.admission.lock().await;
            let grant = self.inner.store.grant(&t.grant_id)?;
            let request = TaskRequest {
                sender: t.requester.clone(),
                grant_id: t.grant_id.clone(),
                grant_revision: t.grant_revision,
                agent_id: t.agent_id.clone(),
                skill_id: t.skill_id.clone(),
                mode: t.mode,
                caps: Some(t.caps.clone()),
                credential: t.credential.as_ref().map(|c| CredentialInfo {
                    provider: c.provider,
                    format: c.format,
                    expires_at: c.expires_at,
                }),
                inline_text_bytes: 0,
                has_raw_parts: false,
                has_tag_chars: false,
                mode3: t.mode3.clone(),
            };
            let offer = &self.offer_for(&t.agent_id, grant.as_ref());
            let open = self.inner.store.open_tasks_for_grant(&t.grant_id)?.len() as u64;
            let mode3_ctx = self.mode3_context(t.mode, &t.agent_id, &t.requester, Some(&t.task_id));
            // The deadline recorded at admission is the only one; a task
            // without one is treated as past it (approval_timeout).
            let now = self.now();
            let (outcome, deadline) = match t.approval_deadline {
                Some(d) => (outcome, d),
                None => (ApprovalOutcome::TimedOut, now),
            };
            let mut admission = policy::resolve_pending_approval(
                grant.as_ref(),
                &request,
                &AdmissionContext {
                    now,
                    open_tasks: open.saturating_sub(1),
                    offer,
                    own_device: self.holds_own_device(&t.requester),
                    mode3: mode3_ctx,
                    starter: crate::starter::StarterContext {
                        stored: t.starter.is_some(),
                        ..Default::default()
                    },
                },
                outcome,
                deadline,
            );
            // B's note replaces the fixed text only on B's own decline
            // (#407): never on a timeout, which this may have become.
            let note = note.filter(|_| {
                matches!(
                    admission.decision,
                    Decision::Reject {
                        reason: TaskReason::ApprovalDenied,
                        ..
                    }
                )
            });
            if let (Some(n), Decision::Reject { detail, .. }) = (note, &mut admission.decision) {
                n.as_str().clone_into(detail);
            }
            // The task was admitted already, perhaps under a higher
            // ceiling: a cap now over it is lowered, not refused (#231).
            let clamp = self.apply_wall_clock_ceiling(
                &mut admission.decision,
                grant.as_ref(),
                &t.agent_id,
                offer,
                policy::OverCeiling::Clamp,
            );
            // An attempt whose wall clock has run out ends as the tick would
            // end it (FAILED cap_wall_clock), whenever B answers.
            // Audited once that end has taken effect (below).
            if self.admits_with_no_time_left(&admission.decision, t.started_at) {
                ended_at_cap = Some(AuditEvent::Approval {
                    task_id: task_id.to_owned(),
                    outcome: outcome.into(),
                    reason: Some(TaskReason::CapWallClock),
                    wall_clock_clamped: clamp,
                    note: None,
                });
                false
            } else {
                let audit_event = AuditEvent::approval(task_id, outcome, &admission)
                    .with_wall_clock_clamp(clamp)
                    .with_note(note);
                let changed = match admission.decision {
                    Decision::Reject { reason, detail } => {
                        // The key registered at admission dies first.
                        self.stop_proxy_if_mode2(task_id).await;
                        self.transition(task_id, |r| {
                            (r.state == TaskState::AuthRequired
                                && !r.mid_task_approval
                                && !r.answer_approval
                                && seen.is_none_or(|s| s.matches(r)))
                            .then(|| {
                                Transition::new(
                                    TaskState::Rejected,
                                    json!({ "reason": reason }),
                                    Some(&detail),
                                )
                            })
                        })?
                        .is_some()
                    }
                    Decision::Admit { effective_caps }
                    | Decision::NeedsApproval { effective_caps, .. } => {
                        // Back to SUBMITTED internally; start_task sends WORKING.
                        self.inner
                            .store
                            .update_task(task_id, |r| {
                                (r.state == TaskState::AuthRequired
                                    && !r.mid_task_approval
                                    && !r.answer_approval
                                    && seen.is_none_or(|s| s.matches(r)))
                                .then(|| {
                                    r.caps = effective_caps;
                                    r.state = TaskState::Submitted;
                                    r.approval_deadline = None;
                                    Vec::new()
                                })
                            })?
                            .is_some()
                    }
                };
                // Only a decision that took effect is audited (a concurrent
                // cancel or revocation may have ended the task first).
                if changed {
                    self.audit(&t.grant_id, audit_event)?;
                }
                changed
                    && !matches!(self.inner.store.task(task_id)?, Some(r) if r.state.is_terminal())
            }
        };
        if !start
            && let Some(s) = seen
            && let Some(now) = self.inner.store.task(task_id)?
            && now.state == TaskState::AuthRequired
            && !s.matches(&now)
        {
            return Err(OrchestratorError::ViewChanged);
        }
        if start {
            self.start_task(task_id).await;
        } else if let Some(event) = ended_at_cap
            && let Some(r) = self.inner.store.task(task_id)?
            && r.state == TaskState::AuthRequired
            && !r.mid_task_approval
            && !r.answer_approval
            && !self.wall_clock_left(&r)
        {
            // Tell A the cap it ends at, then end it there. Only an end
            // that took effect is audited (a cancel may have won).
            self.sync_wall_clock_cap(&r)?;
            self.kill(task_id, TaskReason::CapWallClock).await;
            if let Some(after) = self.inner.store.task(task_id)?
                && after.state == TaskState::Failed
                && after.meta.get("reason").and_then(serde_json::Value::as_str)
                    == Some(TaskReason::CapWallClock.as_str())
                && self.inner.store.grant(&t.grant_id)?.is_some()
            {
                self.audit(&t.grant_id, event)?;
            }
        }
        self.flush().await;
        self.inner
            .store
            .task(task_id)?
            .ok_or(OrchestratorError::UnknownTask)
    }

    /// B's answer to a wait in the middle of a task: the runtime's own
    /// request, or A's answer to `INPUT_REQUIRED` waiting for B
    /// ([`TaskRecord::answer_approval`]), which goes to the runtime once
    /// approved. An answer approved at or after its deadline is a timeout,
    /// or the end of the wall clock when that is what the deadline was.
    /// An approved answer is checked against the requester's standing
    /// ([`Self::peer_refusal`]) and then the current grant, under the
    /// admission lock as a task's start is; a refusal ends the task
    /// `FAILED` with its reason, audited, and nothing reaches the runtime.
    /// B's `note` on a decline (#407) is the `FAILED` event's status
    /// message and `detail` when the task ends `approval_denied`.
    #[allow(clippy::too_many_lines)] // one sequence per outcome
    async fn resolve_mid_task(
        &self,
        t: &TaskRecord,
        outcome: ApprovalOutcome,
        seen: Option<&Seen>,
        note: Option<&policy::DeclineNote>,
    ) -> Result<TaskRecord, OrchestratorError> {
        let answer = t.answer_approval;
        // A wait the wall clock ended: the task ends at its cap.
        if answer && !self.wall_clock_left(t) {
            self.kill(&t.task_id, TaskReason::CapWallClock).await;
            self.flush().await;
            return self
                .inner
                .store
                .task(&t.task_id)?
                .ok_or(OrchestratorError::UnknownTask);
        }
        let mut outcome = if answer
            && outcome == ApprovalOutcome::Approved
            && t.approval_deadline.is_none_or(|d| self.now() >= d)
        {
            ApprovalOutcome::TimedOut
        } else {
            outcome
        };
        let asked = outcome;
        let mut refused = None;
        let mut changed = false;
        if outcome == ApprovalOutcome::Approved {
            // Serialised with admission and revocation: the grant read and
            // the state change see the same revision.
            let _g = self.inner.admission.lock().await;
            if answer {
                let grant = self.inner.store.grant(&t.grant_id)?;
                // Nothing new is fed in for a requester whose pinned key
                // can't be used or whose pair is unverified (as when the
                // answer arrived): the answer is refused with that reason.
                if let Some(r) = self.peer_refusal(&t.requester) {
                    refused = Some(r);
                    outcome = ApprovalOutcome::Denied;
                } else if let Err(r) =
                    policy::check_follow_up(grant.as_ref(), &t.requester, &t.grant_id, &t.agent_id)
                {
                    refused = Some(r.reason.unwrap_or(TaskReason::GrantUnknown));
                    outcome = ApprovalOutcome::Denied;
                }
            }
            if refused.is_none() {
                changed = self
                    .transition(&t.task_id, |r| {
                        (r.state == TaskState::AuthRequired
                            && (r.mid_task_approval || r.answer_approval)
                            && seen.is_none_or(|s| s.matches(r)))
                        .then(|| {
                            r.mid_task_approval = false;
                            r.answer_approval = false;
                            r.approval_deadline = None;
                            r.runtime_request = None;
                            Transition::new(TaskState::Working, json!({}), None)
                        })
                    })?
                    .is_some();
                if !changed
                    && let Some(s) = seen
                    && let Some(now) = self.inner.store.task(&t.task_id)?
                    && now.state == TaskState::AuthRequired
                    && !s.matches(&now)
                {
                    return Err(OrchestratorError::ViewChanged);
                }
            }
        }
        // B's note goes only with B's own decline.
        let note = note.filter(|_| refused.is_none() && outcome == ApprovalOutcome::Denied);
        let reason = if outcome == ApprovalOutcome::Approved {
            None
        } else {
            let (reason, resubmittable) = match (refused, outcome) {
                (Some(r), _) => (r, false),
                (None, ApprovalOutcome::Denied) => (TaskReason::ApprovalDenied, false),
                _ => (TaskReason::ApprovalTimeout, true),
            };
            // Claimed before the slow stop, so a cancel meanwhile does not
            // turn the refusal into a CANCELED.
            let claim = self.claim_end(&t.task_id);
            let open = self
                .inner
                .store
                .task(&t.task_id)?
                .is_some_and(|now| !now.state.is_terminal());
            if claim.is_some() && open {
                self.stop_driver(&t.task_id);
                let stopped = self.stop_everything(t).await;
                let mut extra = outcome_fields(stopped);
                if let Some(n) = note {
                    extra["detail"] = json!(n.as_str());
                }
                changed = self
                    .fail(&t.task_id, reason, resubmittable, extra)
                    .await?
                    .is_some();
            }
            Some(reason)
        };
        // B's decision is audited whether or not the grant is still stored.
        if changed {
            self.audit(
                &t.grant_id,
                AuditEvent::Approval {
                    task_id: t.task_id.clone(),
                    outcome: ApprovalRecord::from(asked),
                    reason,
                    wall_clock_clamped: None,
                    note: note.map(|n| n.as_str().to_owned()),
                },
            )?;
        }
        self.flush().await;
        if answer && changed && outcome == ApprovalOutcome::Approved {
            // The approved answer goes to the runtime now.
            Box::pin(self.submit_answer_and_drive(&t.task_id)).await;
        }
        self.inner
            .store
            .task(&t.task_id)?
            .ok_or(OrchestratorError::UnknownTask)
    }

    /// Store a new grant revision B issued and send it to A (`grant.issue`).
    ///
    /// Low level: it does not apply one requester per shared agent
    /// ([`crate::sharing`]) or provision the peer on the runtime. The
    /// daemon's `DaemonHandle::issue_grant` does both and is the only
    /// caller outside tests; it stays public for the orchestrator's own
    /// integration tests.
    ///
    /// # Errors
    ///
    /// Store or audit failures.
    pub async fn issue_grant(&self, grant: Grant) -> Result<bool, OrchestratorError> {
        self.issue_grant_guarded(grant, || Ok(()))
            .await
            .map_err(IssueFailure::into_error)
    }

    /// [`Self::issue_grant`], with `guard` run inside the admission-lock
    /// section, right before the grant is stored (5a): the daemon compares
    /// the peer's epoch with the one its issue began under and re-checks
    /// that the peer is still paired, not unpairing and not being revoked,
    /// so an issue a revoke overtook stores nothing. It must not await.
    ///
    /// The error says whether the grant was stored: [`IssueFailure::NotStored`]
    /// (the guard or the store refused; nothing changed) or
    /// [`IssueFailure::Stored`] (the grant is stored and active, and a later
    /// step, the audit entry or the outbox, failed: the caller must keep
    /// what names it).
    ///
    /// # Errors
    ///
    /// As [`Self::issue_grant`], and whatever `guard` returns.
    pub async fn issue_grant_guarded(
        &self,
        grant: Grant,
        guard: impl FnOnce() -> Result<(), OrchestratorError>,
    ) -> Result<bool, IssueFailure> {
        self.issue_grant_guarded_replacing(grant, None, guard).await
    }

    /// [`Self::issue_grant_guarded`] for a grant that replaces one the old
    /// device key signed (#279, step 8): its record names the grant it
    /// replaces, the device ID that signed that one and when the key
    /// changed.
    ///
    /// # Errors
    ///
    /// As [`Self::issue_grant_guarded`].
    pub async fn issue_grant_guarded_replacing(
        &self,
        grant: Grant,
        replacing: Option<Replacing>,
        guard: impl FnOnce() -> Result<(), OrchestratorError>,
    ) -> Result<bool, IssueFailure> {
        {
            let _g = self.inner.admission.lock().await;
            guard().map_err(IssueFailure::NotStored)?;
            let stored = self
                .inner
                .store
                .put_grant(&grant)
                .map_err(|e| IssueFailure::NotStored(e.into()))?;
            if !stored {
                return Ok(false);
            }
        }
        self.finish_issue(grant, replacing)
            .await
            .map_err(IssueFailure::Stored)?;
        Ok(true)
    }

    /// What follows a stored grant: the audit entry, `grant.issue` queued
    /// for A and the flush.
    async fn finish_issue(
        &self,
        grant: Grant,
        replacing: Option<Replacing>,
    ) -> Result<(), OrchestratorError> {
        self.audit(
            &grant.grant_id,
            AuditEvent::GrantIssued {
                revision: grant.revision,
                replaces: replacing.as_ref().map(|r| r.grant.clone()),
                rotated_from: replacing.as_ref().map(|r| r.device.clone()),
                at: replacing.as_ref().map(|r| r.at),
            },
        )?;
        self.queue_grant_issue(grant).await
    }

    /// The `grant.issue` payload of a grant revision: its ID comes from the
    /// grant ID and the revision, so queuing it twice is one row (#980). A
    /// later revision has another ID.
    fn grant_issue_message(grant: Grant) -> OutboxMessage {
        OutboxMessage {
            id: crate::ids::derived_id(
                "grant.issue",
                &[grant.grant_id.as_str(), &grant.revision.to_string()],
            ),
            recipient: grant.requester.clone(),
            reply_to: None,
            payload: Outbound::GrantIssue { grant },
        }
    }

    /// Queue `grant.issue` for `grant` if its row is not queued, and wait
    /// until it is sealed: the cards sent after it must take later `seq`s.
    async fn queue_grant_issue(&self, grant: Grant) -> Result<(), OrchestratorError> {
        let m = Self::grant_issue_message(grant);
        self.inner.store.enqueue_if_absent(self.now(), &[m])?;
        // A plain flush returns at once when another pass holds the lock;
        // the card sent right after this could then be sealed with an
        // earlier seq than the grant and reach the peer first, which has
        // no grant yet and drops it.
        self.flush_and_wait().await;
        Ok(())
    }

    /// The resume of an issue whose grant is stored already (a kill between
    /// the store and the queue left it never sent, #980): queue `grant.issue`
    /// for the stored current revision of `grant_id` unless that row is
    /// queued. Nothing for a grant that is not stored or not active.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn resume_grant_issue(&self, grant_id: &Uuid7) -> Result<(), OrchestratorError> {
        let Some(grant) = self.inner.store.grant(grant_id)? else {
            return Ok(());
        };
        if grant.status != batonly_core::grant::GrantStatus::Active {
            return Ok(());
        }
        self.queue_grant_issue(grant).await
    }

    /// Revoke a grant (grant.md § Revocation) and execute the #85 plan.
    /// Returns the revoked revision.
    ///
    /// Under the admission lock, held briefly: the revoked revision is
    /// stored with a pending-revocation mark, then the open tasks are listed
    /// and marked `CANCELED`, so no task admitted under the old revision
    /// escapes. After the lock is released: the proxy and runtime cancels,
    /// the peer token drop, each task's final event, usage marker and
    /// `credential.release` (one transaction per task), the audit entry, and
    /// `grant.revoke` last. Slow runtime cancels never hold up admission
    /// for other grants.
    ///
    /// A revocation that failed part way (or a connector that died) is
    /// finished by calling this again, by [`Self::tick`] or by
    /// [`Self::reconcile_on_start`].
    ///
    /// # Errors
    ///
    /// Unknown or already revoked grant, signing, store or audit failures.
    pub async fn revoke_grant(
        &self,
        grant_id: &Uuid7,
        reason: &str,
        key: &SigningKey,
    ) -> Result<Grant, OrchestratorError> {
        Ok(self.revoke_grant_reporting(grant_id, reason, key).await?.0)
    }

    /// [`Self::revoke_grant`], also returning the tasks this call canceled
    /// (`None` when it finished a revocation that an earlier call or a
    /// previous run started, whose tasks were canceled then).
    ///
    /// The commit and the job in one call: [`Self::commit_revocation`], then
    /// [`Self::finish_revocation`] here, awaited.
    ///
    /// # Errors
    ///
    /// As [`Self::revoke_grant`].
    pub async fn revoke_grant_reporting(
        &self,
        grant_id: &Uuid7,
        reason: &str,
        key: &SigningKey,
    ) -> Result<Revocation, OrchestratorError> {
        let c = self
            .commit_revocation(grant_id, reason, key, |_| Ok(()))
            .await?;
        self.finish_revocation(c).await
    }

    /// The commit of a revocation, and nothing else: the revoked revision
    /// is stored with its pending mark and every open task of the grant is
    /// marked `CANCELED` (`cancel_pending`), under the admission lock, with
    /// no await inside it on a runtime, a network or another lock. After it
    /// the revocation is in force: no task is admitted under the grant, the
    /// open ones are ended in the store and A's key is not yet cut (the job
    /// does that first). The stops, the token drop, A's final events, the
    /// audit entry and `grant.revoke` are [`Self::finish_revocation`], a job
    /// that is durable and resumable (`pending_revocations`).
    ///
    /// `in_lock` runs inside the lock section, after the grant is read and
    /// before anything is written: the daemon bumps the peer's epoch and
    /// finishes the peer's earlier queued commands there (`superseded`). It
    /// must not await. An error from it ends the call with nothing changed
    /// by the revocation.
    ///
    /// A revocation that began and did not finish is not committed again:
    /// the returned commit resumes it.
    ///
    /// # Errors
    ///
    /// [`OrchestratorError::RevocationInProgress`] while one runs for the
    /// grant; unknown grant, signing, store or `in_lock` failures.
    pub async fn commit_revocation(
        &self,
        grant_id: &Uuid7,
        reason: &str,
        key: &SigningKey,
        in_lock: impl FnOnce(&Grant) -> Result<(), OrchestratorError>,
    ) -> Result<RevocationCommit, OrchestratorError> {
        let Some(claim) = self.claim_revocation(grant_id) else {
            return Err(OrchestratorError::RevocationInProgress);
        };
        if let Some((_, pending_reason)) = self
            .inner
            .store
            .pending_revocations()?
            .into_iter()
            .find(|(g, _)| g == grant_id)
        {
            return Ok(RevocationCommit {
                claim,
                grant_id: grant_id.clone(),
                reason: pending_reason,
                what: Committed::Resume,
            });
        }
        let (plan, canceled) = {
            let _g = self.inner.admission.lock().await;
            let grant = self
                .inner
                .store
                .grant(grant_id)?
                .ok_or(OrchestratorError::UnknownGrant)?;
            in_lock(&grant)?;
            let now = self.now();
            // Step 1 first: the revoked revision, durably, before listing.
            let first = plan_revocation(&grant, &[], reason, now, key)?;
            self.inner.store.begin_revocation(&first.revoked, reason)?;
            let tasks = self.inner.store.open_tasks_for_grant(grant_id)?;
            let open: Vec<OpenTask> = tasks
                .iter()
                .map(|t| OpenTask {
                    task_id: t.task_id.clone(),
                    mode: t.mode,
                    credential_id: t.credential.as_ref().map(|c| c.credential_id.clone()),
                })
                .collect();
            let plan = plan_revocation(&grant, &open, reason, now, key)?;
            let mut canceled: HashMap<String, TaskRecord> = HashMap::new();
            for action in &plan.actions {
                if let RevocationAction::CancelTask { task_id, reason } = action
                    && let Some(t) = self.mark_canceled(task_id, *reason)?
                {
                    canceled.insert(task_id.clone(), t);
                }
            }
            (plan, canceled)
        };
        Ok(RevocationCommit {
            claim,
            grant_id: grant_id.clone(),
            reason: reason.to_owned(),
            what: Committed::New {
                plan: Box::new(plan),
                canceled,
            },
        })
    }

    /// Run the revocation of `commit` as a job in its own task, counted in
    /// [`Self::revocation_jobs`]. It holds the commit's claim to its end,
    /// so the tick leaves it alone; a panic in it drops the claim and the
    /// tick resumes the revocation from `pending_revocations`. It is never
    /// aborted by a shutdown.
    #[must_use]
    pub fn spawn_revocation(&self, commit: RevocationCommit) -> RevocationJob {
        let me = self.clone();
        // Counted before the task runs, so a join right after sees it.
        self.inner
            .revocation_jobs
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let job = tokio::spawn(async move {
            let _running = RevocationRunning(me.clone());
            me.finish_revocation(commit).await
        });
        self.track_job(job.abort_handle());
        job
    }

    /// Everything after the commit of a revocation: the proxy and runtime
    /// stops, the peer token drop, each task's final event, usage marker
    /// and `credential.release` (one transaction per task), the audit entry,
    /// and `grant.revoke` last. Slow runtime cancels never hold up
    /// admission for other grants. The claim of `commit` is held to the end.
    ///
    /// # Errors
    ///
    /// Store, audit or signing failures; the revocation then stays pending.
    pub async fn finish_revocation(
        &self,
        commit: RevocationCommit,
    ) -> Result<Revocation, OrchestratorError> {
        let RevocationCommit {
            claim: _running,
            grant_id,
            reason,
            what,
        } = commit;
        let grant_id = &grant_id;
        let reason = reason.as_str();
        let (plan, canceled) = match what {
            Committed::Resume => {
                self.resume_claimed(grant_id, reason).await?;
                return Ok((
                    self.inner
                        .store
                        .grant(grant_id)?
                        .ok_or(OrchestratorError::UnknownGrant)?,
                    None,
                ));
            }
            Committed::New { plan, canceled } => (*plan, canceled),
        };
        let mut outcomes: HashMap<String, CancelOutcome> = HashMap::new();
        let mut stopped = false;
        for action in &plan.actions {
            match action {
                // Done under the lock in the commit.
                RevocationAction::PersistRevokedGrant { .. }
                | RevocationAction::CancelTask { .. }
                // Queued with each task's final event, in one transaction.
                | RevocationAction::SendFinalUsageRecord { .. }
                | RevocationAction::SendCredentialRelease { .. } => {}
                // The plan puts this after the stops and the tasks' final
                // events. A failure here leaves the revocation pending, so
                // the tick writes the record and sends `grant.revoke`
                // later; nothing that was stopped is undone.
                RevocationAction::AppendAudit(e) => {
                    // Every stop ran and A's final events are queued: a
                    // retry only writes the record and sends
                    // `grant.revoke`, and never stops anything again
                    // (audit CN-05).
                    self.inner.store.mark_revocation_stopped(grant_id)?;
                    if let Err(err) = self.write_revocation_record(&plan.revoked, reason, Some(e)) {
                        // A hears how its tasks ended without waiting for it.
                        self.flush().await;
                        return Err(err);
                    }
                }
                RevocationAction::StopMode2Proxy { .. }
                | RevocationAction::CancelRuntimeTask { .. } => {
                    // The plan lists every proxy stop, then every runtime
                    // cancel: all of them run on the first, the proxies
                    // cut before any runtime cancel starts.
                    if !stopped {
                        stopped = true;
                        outcomes = self.stop_revoked(&plan, &canceled).await;
                    }
                }
                RevocationAction::DropPeerToken { peer } => {
                    // Best effort: the grant is already revoked in the store.
                    self.drop_revoked_peer(peer, grant_id).await;
                }
                RevocationAction::SendFinalTaskEvent { task_id } => {
                    let o = outcomes
                        .get(task_id)
                        .copied()
                        .unwrap_or(CancelOutcome::NOT_STOPPED);
                    self.finish_cancel(task_id, o)?;
                }
                RevocationAction::SendGrantRevoke { grant, reason } => {
                    self.send_grant_revoke(grant, reason)?;
                }
            }
        }
        self.flush().await;
        let mut canceled: Vec<String> = canceled.into_keys().collect();
        canceled.sort();
        Ok((plan.revoked, Some(canceled)))
    }

    /// Revoke what can be identified of a grant whose stored row does not
    /// parse (audit CN-10). No revoked revision can be signed for it, so A
    /// is sent no `grant.revoke`; everything else goes. Under the admission
    /// lock its open tasks are marked `CANCELED` (`cancel_reason(reason)`),
    /// then the row is set aside ([`crate::store::TaskStore::set_aside_grant`]),
    /// so admission refuses the grant from then on, as an unknown one (it
    /// refused it before too, as a store error). Then the tasks are stopped
    /// and A is told how each ended, and with `drop_token` `requester`'s
    /// runtime token is dropped, unless it holds another active grant.
    /// Returns the tasks canceled.
    ///
    /// # Errors
    ///
    /// [`OrchestratorError::RevocationInProgress`];
    /// [`OrchestratorError::UnknownGrant`] when no unreadable grant is
    /// stored under `grant_id` (none, or one that reads); store errors.
    pub async fn end_unreadable_grant(
        &self,
        grant_id: &Uuid7,
        requester: &DeviceId,
        reason: &str,
        drop_token: bool,
    ) -> Result<Vec<String>, OrchestratorError> {
        let Some(_running) = self.claim_revocation(grant_id) else {
            return Err(OrchestratorError::RevocationInProgress);
        };
        let marked: Vec<TaskRecord> = {
            let _g = self.inner.admission.lock().await;
            match self.inner.store.grant(grant_id) {
                Err(StoreError::Corrupt(_)) => {}
                Err(e) => return Err(e.into()),
                // None stored, or one that reads (revoked the usual way).
                Ok(_) => return Err(OrchestratorError::UnknownGrant),
            }
            let mut v = Vec::new();
            for t in self.inner.store.open_tasks_for_grant(grant_id)? {
                if let Some(t) =
                    self.mark_canceled(&t.task_id, crate::revocation::cancel_reason(reason))?
                {
                    v.push(t);
                }
            }
            self.inner.store.set_aside_grant(grant_id, self.now())?;
            v
        };
        batonly_core::elog!(
            "batonly-connector: warning: the stored grant {grant_id} of {requester} does not parse; it is set aside, its {} open task(s) are canceled, and A is sent no grant.revoke (its requests under that grant are refused)",
            marked.len()
        );
        let outcomes =
            futures_util::future::join_all(marked.iter().map(|t| self.stop_everything(t))).await;
        if drop_token {
            self.drop_revoked_peer(requester, grant_id).await;
        }
        for (t, o) in marked.iter().zip(outcomes) {
            self.finish_cancel(&t.task_id, o)?;
        }
        self.release_audit_log(grant_id);
        self.flush().await;
        Ok(marked.into_iter().map(|t| t.task_id).collect())
    }

    /// End the active grant `grant_id` of `requester` that this computer
    /// issued under an earlier device identity (C17, #1418): the key store
    /// lost the identity (a Windows password reset, say) and a new one was
    /// made, so `current` (this computer's device ID now) can sign no
    /// revoked revision for it ([`batonly_core::grant::GrantError::WrongSigner`]).
    /// As [`Self::end_unreadable_grant`]: A is sent no `grant.revoke`
    /// (nothing signed by the old identity can be made, and A pinned that
    /// identity, which no longer reads its mailbox); under the admission
    /// lock its open tasks are marked `CANCELED` (`cancel_reason(reason)`)
    /// and the row is set aside
    /// ([`crate::store::TaskStore::set_aside_grant_of_old_identity`]), so
    /// admission refuses it from then on as an unknown grant, and a grant
    /// issued to `requester` later starts fresh, never from its terms.
    /// Then the tasks are stopped and A is told how each ended, and with
    /// `drop_token` `requester`'s runtime token is dropped, unless it holds
    /// another active grant. One log line. Returns the tasks canceled.
    ///
    /// # Errors
    ///
    /// [`OrchestratorError::RevocationInProgress`];
    /// [`OrchestratorError::UnknownGrant`] when no active grant of another
    /// identity than `current` is stored under `grant_id` for `requester`;
    /// store errors.
    pub async fn end_grant_of_old_identity(
        &self,
        grant_id: &Uuid7,
        requester: &DeviceId,
        current: &DeviceId,
        reason: &str,
        drop_token: bool,
    ) -> Result<Vec<String>, OrchestratorError> {
        let Some(_running) = self.claim_revocation(grant_id) else {
            return Err(OrchestratorError::RevocationInProgress);
        };
        let (issued_by, marked) = {
            let _g = self.inner.admission.lock().await;
            let issued_by = match self.inner.store.grant(grant_id)? {
                Some(g)
                    if g.status == GrantStatus::Active
                        && &g.provider != current
                        && &g.requester == requester =>
                {
                    g.provider
                }
                // None stored, one of this identity (revoked the usual
                // way), one already revoked, or another requester's.
                _ => return Err(OrchestratorError::UnknownGrant),
            };
            let mut v = Vec::new();
            for t in self.inner.store.open_tasks_for_grant(grant_id)? {
                if let Some(t) =
                    self.mark_canceled(&t.task_id, crate::revocation::cancel_reason(reason))?
                {
                    v.push(t);
                }
            }
            self.inner
                .store
                .set_aside_grant_of_old_identity(grant_id, current, self.now())?;
            (issued_by, v)
        };
        batonly_core::elog!(
            "batonly-connector: the grant {grant_id} of {requester} was issued by this computer's earlier device identity {issued_by} and can't be revoked with a signature now; it is set aside, its {} open task(s) are canceled, and A is sent no grant.revoke (its requests under that grant are refused)",
            marked.len()
        );
        let outcomes =
            futures_util::future::join_all(marked.iter().map(|t| self.stop_everything(t))).await;
        if drop_token {
            self.drop_revoked_peer(requester, grant_id).await;
        }
        for (t, o) in marked.iter().zip(outcomes) {
            self.finish_cancel(&t.task_id, o)?;
        }
        self.release_audit_log(grant_id);
        self.flush().await;
        Ok(marked.into_iter().map(|t| t.task_id).collect())
    }

    /// Mark a revocation as running in this process; `None` if it already
    /// is. The mark is cleared when the guard drops.
    fn claim_revocation(&self, grant_id: &Uuid7) -> Option<RevocationClaim> {
        let mut r = self
            .inner
            .revoking
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        r.insert(grant_id.as_str().to_owned())
            .then(|| RevocationClaim {
                orch: self.clone(),
                grant_id: grant_id.as_str().to_owned(),
            })
    }

    /// Tell the orchestrator which device ID signs this connector's grants.
    pub fn set_own_provider(&self, id: DeviceId) {
        *self
            .inner
            .own_provider
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(id);
    }

    fn send_grant_revoke(&self, grant: &Grant, reason: &str) -> Result<(), OrchestratorError> {
        // A revoked revision the old device key signed never goes out under
        // the new ID (#279): the mark is cleared and nothing is queued, on
        // every path that finishes a revocation.
        let foreign = self
            .inner
            .own_provider
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|p| *p != grant.provider);
        if foreign {
            batonly_core::elog!(
                "batonly-connector: not sending grant.revoke for grant {}: another device key signed it",
                grant.grant_id
            );
            self.inner
                .store
                .finish_revocation(&grant.grant_id, self.now(), &[])?;
            self.release_audit_log(&grant.grant_id);
            return Ok(());
        }
        let m = OutboxMessage {
            id: crate::ids::new_id(),
            recipient: grant.requester.clone(),
            reply_to: None,
            payload: Outbound::GrantRevoke {
                grant: grant.clone(),
                reason: reason.to_owned(),
            },
        };
        self.inner
            .store
            .finish_revocation(&grant.grant_id, self.now(), &[m])?;
        // Nothing more is written for a revoked grant: release its log.
        self.release_audit_log(&grant.grant_id);
        Ok(())
    }

    /// Finish every pending revocation not already running here.
    pub(super) async fn resume_pending_revocations(
        &self,
    ) -> Result<Vec<String>, OrchestratorError> {
        let mut done = Vec::new();
        for (grant_id, reason) in self.inner.store.pending_revocations()? {
            let Some(_claim) = self.claim_revocation(&grant_id) else {
                continue;
            };
            // One revocation that keeps failing must not hold up the others;
            // it stays pending and is retried on the next tick.
            match self.resume_claimed(&grant_id, &reason).await {
                Ok(()) => done.push(grant_id.as_str().to_owned()),
                Err(e) => batonly_core::elog!(
                    "batonly-connector: revocation of grant {grant_id} still pending: {e}"
                ),
            }
        }
        Ok(done)
    }

    /// Drop `peer`'s runtime token for the revocation of `revoked`, unless
    /// `peer` holds another active grant, issued while this revocation was
    /// pending: the runtime knows a requester by one token, which that
    /// grant uses too (audit CN-05). If the grants cannot be read, the
    /// token goes.
    async fn drop_revoked_peer(&self, peer: &DeviceId, revoked: &Uuid7) {
        let now = self.now();
        let held = self.inner.store.grants().is_ok_and(|gs| {
            gs.iter().any(|g| {
                g.grant_id != *revoked
                    && g.requester == *peer
                    && g.status == GrantStatus::Active
                    && !g.is_expired_at(now)
            })
        });
        if held {
            batonly_core::elog!(
                "batonly-connector: the revocation of grant {revoked} keeps {peer}'s runtime token: {peer} holds another active grant"
            );
            return;
        }
        let _ = self.inner.adapter.drop_peer(peer).await;
    }

    /// Write the audit record of the revocation of `revoked` (`planned`, or
    /// the one [`Self::audit_revocation_once`] builds), counting a failure
    /// of the grant's audit log; another failure (the store) is returned
    /// without counting. While the log has failed fewer than
    /// [`super::REVOCATION_AUDIT_ATTEMPTS`] times, a failure is returned
    /// and the revocation stays pending. At that count, `grant.revoke` is
    /// not held back any longer: the grant's log is set aside and a new one
    /// records the gap and the revocation
    /// ([`Self::record_revocation_in_new_log`]), and `Ok` is returned.
    fn write_revocation_record(
        &self,
        revoked: &Grant,
        reason: &str,
        planned: Option<&AuditEvent>,
    ) -> Result<(), OrchestratorError> {
        let written = match planned {
            Some(e) => self
                .audit_staged(&revoked.grant_id, e.clone())
                .map_err(RecordFailure::from),
            None => self.audit_revocation_once(revoked, reason),
        };
        let cause = match written {
            Ok(()) => {
                // A restart planned on an earlier attempt is not needed.
                self.drop_unused_restart_plan(&revoked.grant_id);
                return Ok(());
            }
            Err(RecordFailure::Other(e)) => return Err(e),
            Err(RecordFailure::Log { cause, error }) => (cause, error),
        };
        let failures = self
            .inner
            .store
            .note_revocation_audit_failure(&revoked.grant_id)?;
        if failures < super::REVOCATION_AUDIT_ATTEMPTS {
            return Err(cause.1.into());
        }
        self.record_revocation_in_new_log(revoked, reason, failures, cause.0, &cause.1)?;
        Ok(())
    }

    /// The grant's audit log could not take the revocation's record after
    /// `failures` attempts (audit CN-05): the log is moved aside, kept as
    /// it was, and a new log starts with a `log_restarted` record naming
    /// it, then the revocation's record. If even that fails, the
    /// revocation finishes without a record, and the stored revoked grant
    /// is what is left of it (`batonly grant audit` then reports the
    /// missing record); the restart stays planned, so whatever the new log
    /// records first, it begins with `log_restarted`. Either way the gap
    /// is logged.
    ///
    /// # Errors
    ///
    /// Store errors (reading the canceled tasks, or the log's stored head
    /// and its restart mark): the revocation stays pending.
    fn record_revocation_in_new_log(
        &self,
        revoked: &Grant,
        reason: &str,
        failures: u32,
        cause: crate::audit::RestartCause,
        error: &AuditError,
    ) -> Result<(), OrchestratorError> {
        let id = &revoked.grant_id;
        let record = self.revocation_event(revoked, reason)?;
        let plan = match self.restart_audit_log(id, failures, cause) {
            Ok(p) => p,
            // The task store failed: nothing is decided about the log's
            // head, so the revocation stays pending and is tried again
            // (audit CN-08).
            Err(super::RestartError::Store(e)) => return Err(e.into()),
            Err(super::RestartError::Log(e)) => {
                batonly_core::elog!(
                    "batonly-connector: warning: the audit log of grant {id} failed {failures} time(s) to record its revocation ({}: {error}) and could not be moved aside ({e}); the revocation finishes without an audit record",
                    cause.as_str()
                );
                return Ok(());
            }
        };
        let kept = match &plan {
            Some(AuditEvent::LogRestarted {
                set_aside: Some(n), ..
            }) => format!("the earlier log is kept as {n}"),
            _ => "there was no log file".to_owned(),
        };
        // An empty new log gets the planned `log_restarted` first; one that
        // has it (a restart cut short) gets only the revocation.
        let written = self.revocation_logged(revoked).and_then(|done| {
            if done {
                Ok(())
            } else {
                self.audit(id, record).map_err(OrchestratorError::from)
            }
        });
        // A task store failure decides nothing about the log: the
        // revocation stays pending and is tried again (audit CN-08).
        if matches!(written, Err(OrchestratorError::Audit(AuditError::Store(_)))) {
            return written;
        }
        match written {
            Ok(()) => batonly_core::elog!(
                "batonly-connector: warning: the audit log of grant {id} failed {failures} time(s) to record its revocation ({}: {error}); a new log was started with the revocation's record, and {kept}",
                cause.as_str()
            ),
            Err(e) => batonly_core::elog!(
                "batonly-connector: warning: the audit log of grant {id} failed {failures} time(s) to record its revocation ({}: {error}), and a new log could not be written either ({e}); {kept}, and the revocation finishes without an audit record",
                cause.as_str()
            ),
        }
        Ok(())
    }

    /// Finish a revocation cut short: cancel the grant's remaining tasks,
    /// finish those already marked, drop the peer token (once: a
    /// revocation whose stops already ran skips all of this, audit CN-05),
    /// write the audit entry if it is missing, send `grant.revoke`.
    async fn resume_claimed(
        &self,
        grant_id: &Uuid7,
        reason: &str,
    ) -> Result<(), OrchestratorError> {
        let Some(grant) = self.inner.store.grant(grant_id)? else {
            // Gone, or set aside as unreadable (which ends what it can of
            // the grant itself): nothing is left to finish.
            self.inner.store.drop_pending_revocation(grant_id)?;
            batonly_core::elog!(
                "batonly-connector: warning: the pending revocation of grant {grant_id} is dropped: the grant is no longer stored"
            );
            return Ok(());
        };
        let stopped = self
            .inner
            .store
            .revocation_progress(grant_id)?
            .is_some_and(|p| p.stopped);
        if !stopped {
            self.stop_for_revocation(&grant, reason).await?;
        }
        // Only now the audit record: a log that cannot be written must not
        // keep the grant's work running. Until it is written the
        // revocation stays pending and `grant.revoke` waits with it, up to
        // the attempts `write_revocation_record` allows.
        if let Err(e) = self.write_revocation_record(&grant, reason, None) {
            // A hears how its tasks ended without waiting for it.
            self.flush().await;
            return Err(e);
        }
        self.send_grant_revoke(&grant, reason)?;
        self.flush().await;
        Ok(())
    }

    /// The stops of a resumed revocation: cancel the grant's remaining
    /// tasks, stop them, drop the peer token, tell A how each ended, then
    /// mark the revocation stopped.
    async fn stop_for_revocation(
        &self,
        grant: &Grant,
        reason: &str,
    ) -> Result<(), OrchestratorError> {
        let grant_id = &grant.grant_id;
        let marked: Vec<TaskRecord> = {
            let _g = self.inner.admission.lock().await;
            let mut v = Vec::new();
            for t in self.inner.store.open_tasks_for_grant(grant_id)? {
                if let Some(t) =
                    self.mark_canceled(&t.task_id, crate::revocation::cancel_reason(reason))?
                {
                    v.push(t);
                }
            }
            v
        };
        let mut all: Vec<TaskRecord> = self
            .inner
            .store
            .tasks_in_states(&[TaskState::Canceled])?
            .into_iter()
            .filter(|t| &t.grant_id == grant_id && t.cancel_pending)
            .collect();
        for t in marked {
            if !all.iter().any(|a| a.task_id == t.task_id) {
                all.push(t);
            }
        }
        // All stops at once (each can take seconds), then A is told.
        let outcomes =
            futures_util::future::join_all(all.iter().map(|t| self.stop_everything(t))).await;
        self.drop_revoked_peer(&grant.requester, grant_id).await;
        for (t, o) in all.iter().zip(outcomes) {
            self.finish_cancel(&t.task_id, o)?;
        }
        self.inner.store.mark_revocation_stopped(grant_id)?;
        Ok(())
    }

    /// Write the `Revocation` audit entry for the grant's revoked revision
    /// unless the log already has it (the connector may have died before or
    /// after writing it). A failure of the log is told apart from a store
    /// failure: only the first counts against the log (audit CN-05).
    fn audit_revocation_once(&self, grant: &Grant, reason: &str) -> Result<(), RecordFailure> {
        if self.revocation_logged(grant).map_err(|e| match e {
            OrchestratorError::Audit(error) => RecordFailure::of(error, false),
            e => RecordFailure::Other(e),
        })? {
            return Ok(());
        }
        let event = self
            .revocation_event(grant, reason)
            .map_err(RecordFailure::Other)?;
        self.audit_staged(&grant.grant_id, event)?;
        Ok(())
    }

    /// Whether the grant's log already holds the `Revocation` record of its
    /// revoked revision (`true` too when the connector keeps no logs).
    ///
    /// # Errors
    ///
    /// [`OrchestratorError::Audit`]: the log could not be read or does not
    /// verify.
    fn revocation_logged(&self, grant: &Grant) -> Result<bool, OrchestratorError> {
        let Some(dir) = &self.inner.config.audit_dir else {
            return Ok(true);
        };
        let path = crate::audit::log_path(dir, &grant.grant_id);
        let records = crate::audit::verify(&path, &grant.grant_id, None)?;
        Ok(records.iter().any(|r| {
            matches!(&r.event, AuditEvent::Revocation { revision, .. } if *revision == grant.revision)
        }))
    }

    /// The `Revocation` record of `grant` (its revoked revision): the
    /// grant's tasks canceled with `reason`.
    ///
    /// # Errors
    ///
    /// Store errors.
    fn revocation_event(
        &self,
        grant: &Grant,
        reason: &str,
    ) -> Result<AuditEvent, OrchestratorError> {
        let canceled_tasks = self
            .inner
            .store
            .tasks_in_states(&[TaskState::Canceled])?
            .into_iter()
            .filter(|t| {
                t.grant_id == grant.grant_id
                    && t.meta.get("reason").and_then(serde_json::Value::as_str)
                        == Some(crate::revocation::cancel_reason(reason).as_str())
            })
            .map(|t| t.task_id)
            .collect();
        Ok(AuditEvent::Revocation {
            revision: grant.revision,
            reason: reason.to_owned(),
            canceled_tasks,
            replaced_by: None,
        })
    }

    /// Whether an interrupted task may be resubmitted: the grant is still
    /// active and unexpired, caps are left, and the attempt limit is not
    /// reached (task-lifecycle.md § On restart).
    pub(super) fn may_resubmit(&self, t: &TaskRecord) -> bool {
        let now = self.now();
        let grant_ok = self
            .inner
            .store
            .grant(&t.grant_id)
            .ok()
            .flatten()
            .is_some_and(|g| g.status == GrantStatus::Active && !g.is_expired_at(now));
        let wall_ok = self.wall_clock_left(t);
        let spend_ok = match (&t.caps.spend_usd, &t.consumption.spend_usd) {
            (Some(c), Some(u)) => u < c,
            _ => true,
        };
        let turns_ok = t.caps.turns.is_none_or(|c| t.consumption.turns < c);
        grant_ok && wall_ok && spend_ok && turns_ok && t.attempt < self.inner.config.max_attempts
    }

    /// The runtime context the next attempt of interrupted task `t` uses.
    /// On a runtime where a lost turn blocks its context
    /// ([`crate::runtime::RuntimeAdapter::lost_turn_blocks_context`],
    /// Hermes), A's context is first moved to a fresh runtime context if it
    /// still maps to `t`'s, so the attempt and A's later tasks in that
    /// context do not land in the paused conversation. Durable: the store
    /// keeps the mapping, so this holds across connector restarts. The
    /// FAILED's own commit already did it (`fail_interrupted`); this
    /// compare-and-set is then a no-op, and covers a task interrupted by
    /// an older connector that did not. Only an
    /// `interrupted` task lost a turn, and only if it reached the runtime;
    /// any other keeps its context.
    ///
    /// # Errors
    ///
    /// Store errors.
    pub(super) fn leave_lost_turn_context(&self, t: &TaskRecord) -> Result<String, StoreError> {
        let interrupted = t.meta.get("reason").and_then(serde_json::Value::as_str)
            == Some(TaskReason::Interrupted.as_str());
        if !self.inner.adapter.lost_turn_blocks_context()
            || !interrupted
            || !t.runtime.maybe_submitted()
            || t.runtime.context_id.is_empty()
        {
            return Ok(t.runtime.context_id.clone());
        }
        // A copy's task (#425): the context is left in the copy; the next
        // task gets a fresh one there at its start.
        if let Some(g) = self.copy_gate()
            && g.serves(&t.agent_id, t.mode)
        {
            g.leave_context(&t.runtime.context_id);
            return Ok(String::new());
        }
        self.inner.store.rotate_runtime_context(
            &t.grant_id,
            &t.context_id,
            &t.runtime.context_id,
            crate::ids::new_id,
        )
    }

    /// End a task `FAILED` with `reason: "interrupted"` and call the
    /// [`super::InterruptHook`].
    pub(super) async fn interrupt(
        &self,
        task_id: &str,
        runtime_may_continue: bool,
    ) -> Result<Option<TaskRecord>, OrchestratorError> {
        self.interrupt_because(task_id, runtime_may_continue, None)
            .await
    }

    /// [`Self::interrupt`] with the runtime's own reason as the detail
    /// (default: B's computer or agent restarted).
    pub(super) async fn interrupt_because(
        &self,
        task_id: &str,
        runtime_may_continue: bool,
        detail: Option<&str>,
    ) -> Result<Option<TaskRecord>, OrchestratorError> {
        self.interrupt_inner(task_id, runtime_may_continue, detail, false)
            .await
    }

    /// [`Self::interrupt_because`] for the task's driver: gives way to an
    /// end already claimed ([`Self::fail_driven`], #500).
    pub(super) async fn interrupt_driven(
        &self,
        task_id: &str,
        runtime_may_continue: bool,
        detail: Option<&str>,
    ) -> Result<Option<TaskRecord>, OrchestratorError> {
        self.interrupt_inner(task_id, runtime_may_continue, detail, true)
            .await
    }

    async fn interrupt_inner(
        &self,
        task_id: &str,
        runtime_may_continue: bool,
        detail: Option<&str>,
        give_way: bool,
    ) -> Result<Option<TaskRecord>, OrchestratorError> {
        let Some(t) = self.inner.store.task(task_id)? else {
            return Ok(None);
        };
        let resubmittable = self.may_resubmit(&t);
        let now = self.now();
        let rec = self
            .fail_core(
                task_id,
                TaskReason::Interrupted,
                resubmittable,
                json!({
                    "interrupted_at": now,
                    "side_effects_possible": true,
                    "runtime_may_continue": runtime_may_continue,
                    "attempt": t.attempt,
                    "detail": detail.map_or_else(
                        || format!("B's computer or agent restarted at {now}"),
                        str::to_owned,
                    ),
                }),
                super::drive::FailureAction::InterruptHook,
                give_way,
            )
            .await?;
        // The hook runs before the FAILED goes out, so A gets it, the
        // old task's link to a new attempt and the new task's first event
        // in one flush.
        // On Hermes the FAILED's commit also moved A's context to a fresh
        // runtime context (`fail_interrupted`), so the attempt starts there.
        if let Some(r) = &rec {
            self.run_interrupt_hook(r).await;
        }
        self.flush().await;
        Ok(rec)
    }

    /// The steps of [`Self::tick`] that finish what a revocation or a
    /// cancel owes, without the runtime calls of its timers: pending
    /// revocations are resumed and cancels whose stop job is gone are
    /// finished. The daemon runs this on its own task (#289 PR 6a) so a
    /// slow or failing `tick` cannot hold them up; `tick` still runs the
    /// same two steps, and both take the same claims, so neither does the
    /// other's work twice.
    pub async fn safety_tick(&self) {
        // A failure is logged and the next step still runs.
        if let Err(e) = self.resume_pending_revocations().await {
            batonly_core::elog!("batonly-connector: pending revocations: {e}");
        }
        if let Err(e) = self.finish_pending_cancels() {
            batonly_core::elog!("batonly-connector: pending cancels: {e}");
        }
    }

    /// Timers and housekeeping; call periodically (every few seconds).
    /// Ends tasks whose approval or input wait or wall-clock cap ran out,
    /// retries tasks waiting for the runtime to warm up, and purges tasks
    /// past retention (O17) with their blobs.
    ///
    /// # Errors
    ///
    /// Store failures.
    #[allow(clippy::too_many_lines)] // one pass over the open tasks
    pub async fn tick(&self) -> Result<(), OrchestratorError> {
        let now = self.now();
        // C61: a lockdown refusal shows within a minute, card or not.
        self.watch_readiness();
        // Wall-clock kills run together after the scan: each waits for its
        // runtime stop, which can take seconds.
        let mut expired: Vec<String> = Vec::new();
        // File previews to load for B's approvals, after the scan.
        let mut previews_due: Vec<String> = Vec::new();
        // A lowered ceiling reaches A before (or with) its effect.
        self.sync_wall_clock_caps();
        // A resubmission that can no longer run is no longer offered.
        self.withdraw_out_of_time_resubmissions();
        // Per-requester copies: tasks that ended let their copy go.
        self.tick_copies().await;
        // Starter tasks that ended and never got their final usage record.
        self.settle_overdue_starters(now);
        self.end_starter_orphans(now).await;
        // Paused (#389): whatever a pause could not cancel is retried here.
        if let Err(e) = self.cancel_open_while_paused().await {
            batonly_core::elog!("batonly-connector: sharing is paused, canceling open tasks: {e}");
        }
        // A task whose record no longer parses is left out of the scan
        // below: it is ended here instead of running on unwatched.
        if let Err(e) = self.end_unreadable_tasks().await {
            batonly_core::elog!("batonly-connector: ending unreadable tasks: {e}");
        }
        let open = self.inner.store.open_tasks()?;
        // Warm-up waits of tasks that are no longer queued are forgotten.
        self.lock_warming().retain(|id, _| {
            open.iter()
                .any(|t| t.task_id == *id && t.state == TaskState::Submitted)
        });
        // Signs of life for A while turns run (#408).
        self.send_heartbeats(&open, now);
        // One task's failure (a stored grant that does not parse, a store
        // error) must not keep the timers of the others from running, the
        // wall-clock kills least of all: the first error is returned once
        // the whole tick has run (audit CN-10).
        let mut failed: Option<OrchestratorError> = None;
        let mut rest = Vec::with_capacity(open.len());
        for t in open {
            // Wall-clock cap: counts all time since the first WORKING (O9).
            if let (Some(s), Some(w)) = (t.started_at, self.wall_clock_cap(&t))
                && now >= s.plus_seconds(i64::try_from(w).unwrap_or(i64::MAX))
            {
                expired.push(t.task_id.clone());
            } else {
                rest.push(t);
            }
        }
        // The kills first: the other timers may wait on the runtime (a
        // start's readiness check, an idle reading of a context, #449),
        // and must not hold up a cap.
        // Not a task whose runtime already reported it done or failed and
        // whose result only waits for its last model call's cost
        // ([`Self::mode2_completing`]): see [`Self::mode2_timers`].
        futures_util::future::join_all(
            expired
                .iter()
                .filter(|id| !self.mode2_completing(id))
                .map(|id| self.kill(id, TaskReason::CapWallClock)),
        )
        .await;
        for t in rest {
            match self.tick_task(&t, now).await {
                Ok(true) => previews_due.push(t.task_id.clone()),
                Ok(false) => {}
                Err(e) => {
                    failed.get_or_insert(e);
                }
            }
        }
        // B is shown the files' contents before deciding: each load runs on
        // its own (one per task at a time), not holding up the tick.
        for id in previews_due {
            let me = self.clone();
            tokio::spawn(async move { me.load_file_previews(&id).await });
        }
        // Revocations that failed part way are retried here; a failure is
        // logged and the rest of the tick still runs.
        // The daemon also runs these on its own task ([`Self::safety_tick`]).
        self.safety_tick().await;
        // Lost turns seen to end since: A is told (#408).
        self.settle_lost_turns(now).await;
        self.close_idle_audit_logs();
        for gone in self.inner.store.purge_expired(now)? {
            for b in &gone.result_blobs {
                let _ = self.inner.blobs.delete(b).await;
            }
        }
        self.flush().await;
        failed.map_or(Ok(()), Err)
    }

    /// Delete one file a task referenced (its local copy first, then the
    /// relay's), as retention does: for the erase of a friend's words (C16,
    /// #1417). A failure is left to the blob sweep and the relay's expiry.
    pub async fn delete_blob(&self, blob: &crate::blob::BlobRef) {
        let _ = self.inner.blobs.delete(blob).await;
    }

    /// Whether an unreadable task's runtime handle is not B's own runtime's
    /// to cancel: it is Mode 3 (its mode reads so, or its mode does not
    /// read and the tunnel store has a row for it, #808) and has no attempt
    /// here. A store error counts as Mode 3 (no cancel), and is logged.
    fn unreadable_is_mode3(&self, u: &crate::store::UnreadableTask) -> bool {
        let mode3 = match u.mode {
            Some(m) => m == Mode::AHostsExecution,
            None => match self.inner.store.has_tunnel_for_task(&u.task_id) {
                Ok(b) => b,
                Err(e) => {
                    batonly_core::elog!(
                        "batonly-connector: error: task {}: its mode does not read and the tunnel store could not be asked ({e}); its handle is not cancelled on the runtime",
                        u.task_id
                    );
                    true
                }
            },
        };
        mode3 && !self.inner.adapter.has_mode3_attempt(&u.task_id)
    }

    /// End every open task whose stored record does not parse (audit
    /// CN-10). Every other query leaves such a task out, so the tick, the
    /// wall-clock cap, a revocation and restart recovery would never stop
    /// its runtime turn. Its driver and Mode 2 session are stopped by task
    /// ID, its runtime turn through the handle if that part of the record
    /// still reads, and it ends `FAILED` (`runtime_error`, not
    /// resubmittable), which A is told, with the session's final usage
    /// record if one ran and a `credential.release` for each of A's keys
    /// the record still names. The grant's audit log, by the grant ID
    /// column, records the end. Returns the tasks ended.
    ///
    /// More than [`super::UNREADABLE_TASKS_LIMIT`] such tasks at once are
    /// not ended: that many is more likely records this build cannot read
    /// (a record shape changed between builds) than damage, and ending
    /// them would fail work that is fine. An error is logged instead.
    ///
    /// # Errors
    ///
    /// Store errors.
    #[allow(clippy::too_many_lines)] // one linear end, message by message
    pub(super) async fn end_unreadable_tasks(&self) -> Result<Vec<String>, OrchestratorError> {
        let unreadable = self.inner.store.unreadable_open_tasks()?;
        let refused = if unreadable.len() > super::UNREADABLE_TASKS_LIMIT {
            unreadable.len()
        } else {
            0
        };
        let before = self
            .inner
            .unreadable_refused
            .swap(refused, std::sync::atomic::Ordering::Relaxed);
        if refused > 0 {
            if before != refused {
                batonly_core::elog!(
                    "batonly-connector: error: {} open tasks have stored records this connector cannot read, more than {} at once; that many is more likely a record format from another build than damage, so none of them is ended, and their runtime turns may still be running. Run the connector build that wrote them",
                    unreadable.len(),
                    super::UNREADABLE_TASKS_LIMIT
                );
            }
            return Ok(Vec::new());
        }
        let mut ended = Vec::new();
        for u in unreadable {
            let Some(_claim) = self.claim_end(&u.task_id) else {
                continue;
            };
            self.stop_driver(&u.task_id);
            // A session that never ran is no session to stop, and has no
            // record; one that ran gives its final usage record.
            let usage = self.inner.proxy.stop_with_record(&u.task_id).await;
            self.forget_starter_session(&u.task_id);
            let outcome = match &u.handle {
                // A Mode 3 task with no attempt here ran in that attempt's
                // gateway, never in B's own runtime, which is not asked
                // about its handle (as `stop_runtime`). A record whose
                // mode does not read is told apart by the tunnel store
                // (#808): any tunnel row for the task shows Mode 3, and a
                // store error is treated as Mode 3 too (the safe
                // direction: no cancel of a handle that may not be B's).
                Some(_) if self.unreadable_is_mode3(&u) => CancelOutcome::NOT_STOPPED,
                Some(h) => {
                    match tokio::time::timeout(
                        self.inner.config.cancel_timeout,
                        self.inner.adapter.cancel(h),
                    )
                    .await
                    {
                        Ok(Ok(o)) => o,
                        _ => CancelOutcome::NOT_STOPPED,
                    }
                }
                // What the runtime has of it cannot be told.
                None => CancelOutcome::NOT_STOPPED,
            };
            let now = self.now();
            let detail =
                "B's connector could not read this task's stored record, so it ended the task";
            let mut fields = outcome_fields(outcome);
            fields["reason"] = json!(TaskReason::RuntimeError.as_str());
            fields["resubmittable"] = json!(false);
            fields["detail"] = json!(detail);
            let grant = u.grant_id.parse::<Uuid7>().ok();
            if let Some(g) = &grant {
                fields["grant_id"] = json!(g);
            }
            let mut out = Vec::new();
            if let Some(r) = &u.requester {
                let to = |payload| OutboxMessage {
                    id: crate::ids::new_id(),
                    recipient: r.clone(),
                    reply_to: None,
                    payload,
                };
                out.push(to(Outbound::Event {
                    event: batonly_core::a2a::StreamResponse::StatusUpdate(
                        batonly_core::a2a::TaskStatusUpdateEvent {
                            task_id: u.task_id.clone(),
                            context_id: u.context_id.clone(),
                            status: batonly_core::a2a::TaskStatus {
                                state: TaskState::Failed,
                                message: Some(batonly_core::a2a::Message::agent_text(
                                    crate::ids::new_id(),
                                    detail,
                                )),
                                timestamp: Some(now),
                            },
                            metadata: Some(super::ext(super::obj(fields.clone()))),
                        },
                    ),
                }));
                // As a readable Mode 2 task ends: its final usage record,
                // then `credential.release` (usage.md § Ending).
                if let Some(record) = &usage {
                    out.push(to(Outbound::UsageRecord {
                        record: record.clone(),
                    }));
                }
                for (i, c) in u.credential_ids.iter().enumerate() {
                    out.push(to(Outbound::CredentialRelease {
                        task_id: u.task_id.clone(),
                        credential_id: c.clone(),
                        reason: if i == 0 {
                            TaskReason::RuntimeError.as_str().to_owned()
                        } else {
                            "replaced".to_owned()
                        },
                    }));
                }
            }
            if !self
                .inner
                .store
                .fail_unreadable_task(&u.task_id, now, &out)?
            {
                continue;
            }
            let released = u.requester.is_some() && !u.credential_ids.is_empty();
            if let Some(g) = &grant {
                if let Some(record) = &usage
                    && let Err(e) = self.audit(g, AuditEvent::usage(&u.task_id, record))
                {
                    batonly_core::elog!(
                        "batonly-connector: audit of the final usage record of {}: {e}",
                        u.task_id
                    );
                }
                if let Err(e) = self.audit(
                    g,
                    AuditEvent::UnreadableTaskEnded {
                        task_id: u.task_id.clone(),
                        runtime_stopped: outcome.runtime_stopped,
                        runtime_may_continue: outcome.runtime_may_continue,
                        credential_released: released,
                    },
                ) {
                    batonly_core::elog!(
                        "batonly-connector: audit of the end of unreadable task {}: {e}",
                        u.task_id
                    );
                }
            }
            batonly_core::elog!(
                "batonly-connector: warning: task {} ended FAILED: its stored record does not parse (runtime stopped: {}, may continue: {}; mode: {}, keys released: {}, final usage record: {})",
                u.task_id,
                outcome.runtime_stopped,
                outcome.runtime_may_continue,
                u.mode
                    .map_or_else(|| "unknown".to_owned(), |m| m.number().to_string()),
                if released { u.credential_ids.len() } else { 0 },
                if usage.is_some() { "sent" } else { "none" },
            );
            if outcome.runtime_may_continue {
                batonly_core::elog!(
                    "batonly-connector: warning: the runtime turn of task {} may still be running: {}; check the runtime and stop it there if it is",
                    u.task_id,
                    if u.mode == Some(Mode::AHostsExecution)
                        && u.handle.is_some()
                        && !self.inner.adapter.has_mode3_attempt(&u.task_id)
                    {
                        "a Mode 3 task with no attempt here: B's own runtime was not asked; its sandbox attempt is ended by the sweep"
                    } else if u.handle.is_some() {
                        "the runtime did not confirm it stopped"
                    } else {
                        "its runtime handle could not be read, so it was not asked to stop"
                    }
                );
            }
            ended.push(u.task_id);
        }
        if !ended.is_empty() {
            self.flush().await;
        }
        Ok(ended)
    }

    /// One open task's timers in [`Self::tick`], the wall-clock cap apart:
    /// the approval and answer deadlines, a queued task's start, the timers
    /// of A's key (Modes 2 and 3). Returns whether B's approval view still lacks the
    /// task's file previews.
    async fn tick_task(&self, t: &TaskRecord, now: Timestamp) -> Result<bool, OrchestratorError> {
        let mut previews_due = false;
        match t.state {
            TaskState::AuthRequired => {
                if t.approval_deadline.is_some_and(|d| now >= d) {
                    if t.mid_task_approval || t.answer_approval {
                        self.resolve_mid_task(t, ApprovalOutcome::TimedOut, None, None)
                            .await?;
                    } else {
                        self.approve(&t.task_id, ApprovalOutcome::TimedOut).await?;
                    }
                } else if self.previews_due(t) {
                    previews_due = true;
                }
            }
            TaskState::InputRequired => {
                if let (Some(g), Some(since)) =
                    (&self.inner.store.grant(&t.grant_id)?, t.input_since)
                    && policy::input_timed_out(g, since, now)
                {
                    // No driver runs in INPUT_REQUIRED; stopping it anyway
                    // keeps "no driver, then stop, then terminal" true here
                    // as on the other timeout paths.
                    let Some(_claim) = self.claim_end(&t.task_id) else {
                        return Ok(false);
                    };
                    if self
                        .inner
                        .store
                        .task(&t.task_id)?
                        .is_none_or(|now| now.state.is_terminal())
                    {
                        return Ok(false);
                    }
                    self.stop_driver(&t.task_id);
                    let stopped = self.stop_everything(t).await;
                    let mut extra = outcome_fields(stopped);
                    extra["detail"] = json!("you did not answer in time");
                    self.fail(&t.task_id, TaskReason::InputTimeout, true, extra)
                        .await?;
                }
            }
            TaskState::Submitted => {
                let running = self.driver_running(&t.task_id);
                if !running {
                    self.start_task(&t.task_id).await;
                }
            }
            _ => {}
        }
        // A's keys (Modes 2 and 3, #802): expiry, renewal, a Mode 2 key
        // lost in a restart; after the state's own timers, which take
        // precedence.
        if matches!(t.mode, Mode::APaysTokens | Mode::AHostsExecution)
            && let Some(t) = self.inner.store.task(&t.task_id)?
            && !t.state.is_terminal()
        {
            self.mode2_timers(&t, now).await;
        }
        Ok(previews_due)
    }
}

/// The wait B was shown ([`Orchestrator::approve_view`]): the message it
/// was about and when it began. A decision taken with it applies only while
/// the task still waits for that.
pub(super) struct Seen {
    message_id: Option<String>,
    wait_started: Timestamp,
}

impl Seen {
    fn of(t: &TaskRecord) -> Self {
        Self {
            message_id: t.message_awaiting_approval().map(|m| m.message_id.clone()),
            wait_started: t.status_at,
        }
    }

    fn matches(&self, t: &TaskRecord) -> bool {
        t.state == TaskState::AuthRequired
            && t.status_at == self.wait_started
            && t.message_awaiting_approval().map(|m| m.message_id.as_str())
                == self.message_id.as_deref()
    }
}

/// Why a revocation's audit record was not written: the grant's log
/// (which counts toward [`super::REVOCATION_AUDIT_ATTEMPTS`]), or
/// something else, such as the store (which does not).
enum RecordFailure {
    /// The grant's audit log failed, for `cause`.
    Log {
        cause: crate::audit::RestartCause,
        error: AuditError,
    },
    /// Anything else.
    Other(OrchestratorError),
}

impl RecordFailure {
    /// `error`, met while `writing` or not: the log's, unless it is the
    /// task store's (audit CN-08), which is retried without counting.
    fn of(error: AuditError, writing: bool) -> Self {
        if matches!(error, AuditError::Store(_)) {
            Self::Other(OrchestratorError::Audit(error))
        } else {
            Self::Log {
                cause: crate::audit::RestartCause::of(&error, writing),
                error,
            }
        }
    }
}

impl From<super::StagedAuditError> for RecordFailure {
    fn from(e: super::StagedAuditError) -> Self {
        Self::of(e.error, e.writing)
    }
}

/// The Mode 3 sandboxes on the connector and from `sender` that hold a
/// slot: tasks that are not terminal, and sandboxes of other tasks that
/// still have resources to remove. Without `this_task`. A store that cannot
/// be read gives the largest counts, so every limit refuses.
fn mode3_counts(
    tasks: Result<Vec<crate::store::TaskRecord>, crate::store::StoreError>,
    held: Result<Vec<crate::store::TunnelRecord>, crate::store::StoreError>,
    sender: &DeviceId,
    this_task: Option<&str>,
) -> (u64, u64) {
    match (tasks, held) {
        (Ok(tasks), Ok(held)) => {
            let open: Vec<_> = tasks
                .iter()
                .map(|t| (t.task_id.as_str(), t.mode, &t.requester))
                .collect();
            let held: Vec<_> = held.iter().map(|h| (h.task_id.as_str(), &h.peer)).collect();
            count_mode3(&open, &held, sender, this_task)
        }
        _ => (u64::MAX, u64::MAX),
    }
}

/// [`mode3_counts`] over `(task id, mode, requester)` of the open tasks and
/// `(task id, peer)` of the sandboxes still to remove. A sandbox of an open
/// task is already counted with the task.
fn count_mode3<'a>(
    open: &[(&'a str, Mode, &'a DeviceId)],
    held: &[(&'a str, &'a DeviceId)],
    sender: &DeviceId,
    this_task: Option<&str>,
) -> (u64, u64) {
    let (mut all, mut for_peer) = (0, 0);
    let mut add = |peer: &DeviceId| {
        all += 1;
        if peer == sender {
            for_peer += 1;
        }
    };
    for &(id, mode, requester) in open {
        if mode == Mode::AHostsExecution && Some(id) != this_task {
            add(requester);
        }
    }
    // One slot per task, however many of its sandbox records are left.
    let mut seen: Vec<&str> = Vec::new();
    for &(id, peer) in held {
        let task_is_open = open.iter().any(|&(o, _, _)| o == id);
        if !task_is_open && Some(id) != this_task && !seen.contains(&id) {
            seen.push(id);
            add(peer);
        }
    }
    (all, for_peer)
}

#[cfg(test)]
mod mode3_count_tests {
    use super::*;

    fn device(n: u8) -> DeviceId {
        batonly_core::crypto::DeviceKey::from_seed(&[n; 32]).device_id()
    }

    #[test]
    fn a_store_that_cannot_be_read_counts_as_full() {
        let sender = device(1);
        let err = Err(crate::store::StoreError::Corrupt("test".to_owned()));
        assert_eq!(
            mode3_counts(err, Ok(Vec::new()), &sender, None),
            (u64::MAX, u64::MAX)
        );
        let err = Err(crate::store::StoreError::Corrupt("test".to_owned()));
        assert_eq!(
            mode3_counts(Ok(Vec::new()), err, &sender, None),
            (u64::MAX, u64::MAX)
        );
        assert_eq!(
            mode3_counts(Ok(Vec::new()), Ok(Vec::new()), &sender, None),
            (0, 0)
        );
    }

    #[test]
    fn only_mode_3_tasks_count_all_requesters_in_all_and_the_sender_in_peer() {
        let (a, b) = (device(1), device(2));
        let open = [
            ("t1", Mode::AHostsExecution, &a),
            ("t2", Mode::AHostsExecution, &b),
            ("t3", Mode::AHostsExecution, &a),
            ("t4", Mode::BHosts, &a),
        ];
        assert_eq!(count_mode3(&open, &[], &a, None), (3, 2));
        assert_eq!(count_mode3(&open, &[], &b, None), (3, 1));
        assert_eq!(count_mode3(&open, &[], &device(3), None), (3, 0));
    }

    #[test]
    fn the_task_being_admitted_does_not_count_itself() {
        let (a, b) = (device(1), device(2));
        let open = [
            ("t1", Mode::AHostsExecution, &a),
            ("t2", Mode::AHostsExecution, &b),
        ];
        assert_eq!(count_mode3(&open, &[], &a, Some("t1")), (1, 0));
        assert_eq!(count_mode3(&open, &[], &a, Some("t2")), (1, 1));
        assert_eq!(count_mode3(&open, &[], &a, Some("other")), (2, 1));
    }

    #[test]
    fn a_sandbox_still_to_remove_holds_its_slot_once_unless_its_task_is_open_or_excluded() {
        let (a, b) = (device(1), device(2));
        let open = [("t1", Mode::AHostsExecution, &a)];
        // t1's sandbox is counted with the task; t2 and t3 ended but are
        // not gone; t3 has two records left and counts once.
        let held = [("t1", &a), ("t2", &b), ("t3", &a), ("t3", &a)];
        assert_eq!(count_mode3(&open, &held, &a, None), (3, 2));
        assert_eq!(count_mode3(&open, &held, &a, Some("t3")), (2, 1));
        assert_eq!(count_mode3(&open, &held, &b, Some("t2")), (2, 0));
    }
}

#[cfg(all(test, unix))]
mod mode3_template_tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use super::*;
    use crate::clock::{Clock, ManualClock};
    use crate::mode3::Mode3Runtime;
    use crate::mode3::template::{cli_enable, template_root};
    use crate::runtime::fake::{FakeAdapter, openclaw_like};
    use crate::store::TaskStore;

    /// An orchestrator that runs Mode 3 on `served`, with its connector
    /// directory at `cdir` and every pair held as own-device.
    fn orch(dir: &std::path::Path, cdir: &std::path::Path, served: Mode3Runtime) -> Orchestrator {
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(
            batonly_core::types::Timestamp::from_unix_seconds(1_800_000_000),
        ));
        let o = Orchestrator::new(crate::orchestrator::Deps {
            store: TaskStore::open(&dir.join(format!("{served:?}.sqlite"))).unwrap(),
            adapter: Arc::new(FakeAdapter::new(openclaw_like(), Arc::clone(&clock))),
            outbox: Arc::new(crate::outbox::MemoryOutbox::new()),
            blobs: Arc::new(crate::blob::MemoryBlobStore::new()),
            proxy: Arc::new(crate::orchestrator::NoProxy),
            hook: Arc::new(crate::orchestrator::AskRequester),
            clock,
            offers: HashMap::new(),
            config: crate::orchestrator::Config {
                mode3_served: true,
                mode3_runtime: served,
                connector_dir: Some(cdir.to_path_buf()),
                ..crate::orchestrator::Config::default()
            },
            unverified: Arc::new(|_: &DeviceId| false),
        });
        o.set_own_device_check(Arc::new(|_: &DeviceId| true));
        o
    }

    fn enable(cdir: &std::path::Path, runtime: Mode3Runtime, agent: &str) {
        let root = template_root(cdir, runtime, agent).unwrap();
        let files: &[(&str, &str)] = match runtime {
            Mode3Runtime::Hermes => &[
                ("SOUL.md", "calm\n"),
                ("config.yaml", "terminal:\n  env_passthrough: []\n"),
            ],
            Mode3Runtime::OpenClaw => &[("AGENTS.md", "# Helper\n"), ("SOUL.md", "calm\n")],
        };
        for (rel, text) in files {
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join(rel), text).unwrap();
        }
        let mut out = Vec::new();
        assert!(cli_enable(cdir, agent, None, true, &mut std::io::empty(), &mut out).unwrap());
    }

    /// Admission admits a Mode 3 task only for an agent whose enabled
    /// template is one for the runtime this connector runs Mode 3 on: an
    /// OpenClaw template under a Hermes host, or a Hermes one under an
    /// OpenClaw host, is refused like a missing one, and so is a template
    /// that changed since B enabled it.
    #[tokio::test]
    async fn admission_takes_only_a_template_for_the_runtime_served() {
        let dir = tempfile::tempdir().unwrap();
        let cdir = dir.path().join("connector");
        enable(&cdir, Mode3Runtime::Hermes, "hermes-agent");
        enable(&cdir, Mode3Runtime::OpenClaw, "openclaw-agent");
        let sender = batonly_core::crypto::DeviceKey::from_seed(&[3; 32]).device_id();
        let m3 = Mode::AHostsExecution;
        for (served, good, bad) in [
            (Mode3Runtime::Hermes, "hermes-agent", "openclaw-agent"),
            (Mode3Runtime::OpenClaw, "openclaw-agent", "hermes-agent"),
        ] {
            let o = orch(dir.path(), &cdir, served);
            assert_eq!(
                o.mode3_template_problem(m3, good, &sender),
                None,
                "{served:?}"
            );
            assert_eq!(
                o.mode3_template_problem(m3, bad, &sender),
                Some("the template is not one this connector serves"),
                "{served:?}"
            );
            assert!(
                o.mode3_template_problem(m3, "no-such-agent", &sender)
                    .is_some()
            );
            // Other modes are not its business.
            assert_eq!(
                o.mode3_template_problem(Mode::APaysTokens, bad, &sender),
                None
            );
        }
        // Changed since B enabled it: refused, on OpenClaw as on Hermes.
        let root = template_root(&cdir, Mode3Runtime::OpenClaw, "openclaw-agent").unwrap();
        std::fs::write(root.join("SOUL.md"), "changed\n").unwrap();
        let o = orch(dir.path(), &cdir, Mode3Runtime::OpenClaw);
        assert_eq!(
            o.mode3_template_problem(m3, "openclaw-agent", &sender),
            Some("the template is not approved or has changed")
        );
    }
}
