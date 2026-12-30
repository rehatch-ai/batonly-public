//! One task at a time per runtime context (#449; task-lifecycle.md § Tasks
//! in one context).
//!
//! On a runtime that takes one turn per context
//! ([`crate::runtime::RuntimeAdapter::one_turn_per_context`]: OpenClaw folds
//! a second message into the running turn, Hermes interrupts it), a task
//! waits `SUBMITTED` while its runtime context holds:
//! - an open task admitted before it (in admission order,
//!   [`TaskRecord::admission_seq`], which the connector's own resubmission
//!   keeps), in any state, `INPUT_REQUIRED` and `AUTH_REQUIRED` included;
//! - an open task admitted after it that started, or whose start has passed
//!   this check ([`MarkSet::Cleared`]), so a check and the `WORKING` commit
//!   after it are never overtaken;
//! - an ended task whose turn might still run (a cancel or end still
//!   stopping it, a submission still in flight, or `runtime_may_continue:
//!   true`), until the adapter has seen the context idle twice, 30 s apart
//!   ([`crate::runtime::RuntimeAdapter::context_idle`]). If it has not
//!   within [`super::Config::turn_end_grace`] of that task's end, A's
//!   context is moved off that runtime context for good, as after a lost
//!   turn, and the waiting tasks go to the fresh one.
//!
//! A waiting task's wall clock does not run (it starts at its first
//! `WORKING`; a resubmission keeps its first attempt's), no Mode 2 key is
//! asked for except a renewal of one about to expire, and two bounds end it
//! `context_busy_timeout`: one per blocker, from the blocker's start and
//! B's settings ([`Orchestrator::blocker_deadline`]), and one on the whole
//! wait ([`super::Config::total_wait_limit`]).

use batonly_core::a2a::TaskState;
use batonly_core::grant::Caps;
use batonly_core::protocol::TaskReason;
use batonly_core::types::{Mode, Timestamp};
use serde_json::json;

use super::mode2::RENEW_BEFORE_S;
use super::{Orchestrator, Transition};
use crate::ids::new_id;
use crate::policy::{self, AdmissionContext, CredentialInfo, Decision, TaskRequest};
use crate::store::{KeyWait, StoreError, TaskRecord};

/// How often the adapter is asked whether an ended task's context is idle,
/// at most, per ended task.
const IDLE_CHECK_EVERY_S: i64 = 5;
/// An ended task's context is first asked about this long after its end,
/// and is settled after two idle readings this far apart.
const IDLE_APART_S: i64 = 30;
/// Readings older than this are forgotten.
const IDLE_FORGET_S: i64 = 3600;

/// The adapter's readings of one ended task's context.
#[derive(Debug, Clone, Copy)]
pub(super) struct IdleReadings {
    /// The latest reading.
    last: Timestamp,
    /// The first of the idle readings since the last busy or unknown one.
    first_idle: Option<Timestamp>,
}

/// What holds a task back.
#[derive(Debug, Clone)]
pub(super) enum Hold {
    /// Nothing: it may start.
    Free,
    /// An open task (its ID; `None` when the store could not be read).
    Open(Option<String>),
    /// Ended tasks whose turn might still run, oldest first.
    Unsettled(Vec<TaskRecord>),
}

/// The in-memory task sets a [`Mark`] puts a task in.
#[derive(Debug, Clone, Copy)]
pub(super) enum MarkSet {
    /// Its start passed the context check.
    Cleared,
    /// Its submission to the runtime is in flight.
    Submitting,
}

/// A task's place in a [`MarkSet`], until dropped.
pub(super) struct Mark {
    orch: Orchestrator,
    set: MarkSet,
    task_id: String,
}

impl Drop for Mark {
    fn drop(&mut self) {
        self.orch.set_of(self.set).remove(&self.task_id);
    }
}

/// A task's place in its context's queue: admission order (legacy tasks,
/// 0, first), then creation, then ID.
fn place(t: &TaskRecord) -> (u64, i64, &str) {
    (t.admission_seq, t.created_at.unix_millis(), &t.task_id)
}

/// Whether `u`'s runtime turn may have started (or will, before anything
/// else in its context): any open state but `SUBMITTED` and a pre-start
/// `AUTH_REQUIRED`. An `AUTH_REQUIRED` task that already ran a turn (the
/// runtime's own request, or A's answer waiting for B, which goes to the
/// runtime as soon as B approves it) has started.
fn started(u: &TaskRecord) -> bool {
    match u.state {
        TaskState::Submitted => false,
        TaskState::AuthRequired => {
            u.mid_task_approval || u.answer_approval || u.runtime.maybe_submitted()
        }
        _ => true,
    }
}

/// When `u` ended, as best the record says.
fn ended_at(u: &TaskRecord) -> Timestamp {
    u.terminal_at.unwrap_or(u.status_at)
}

/// `secs` as "N h M min" (or "M min").
fn span(secs: i64) -> String {
    let (h, m) = (secs / 3600, (secs % 3600 + 59) / 60);
    match (h, m) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, 60) => format!("{} h", h + 1),
        (h, m) => format!("{h} h {m} min"),
    }
}

fn secs(d: std::time::Duration) -> i64 {
    i64::try_from(d.as_secs()).unwrap_or(i64::MAX)
}

impl Orchestrator {
    fn set_of(&self, set: MarkSet) -> std::sync::MutexGuard<'_, std::collections::HashSet<String>> {
        let set = match set {
            MarkSet::Cleared => &self.inner.cleared,
            MarkSet::Submitting => &self.inner.submitting,
        };
        set.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Put `task_id` in `set` until the returned mark is dropped.
    pub(super) fn mark(&self, set: MarkSet, task_id: &str) -> Mark {
        self.set_of(set).insert(task_id.to_owned());
        Mark {
            orch: self.clone(),
            set,
            task_id: task_id.to_owned(),
        }
    }

    fn queues(&self, t: &TaskRecord) -> bool {
        t.mode != Mode::AHostsExecution
            && !t.runtime.context_id.is_empty()
            && self.inner.adapter.one_turn_per_context()
    }

    /// What holds `t` back in its runtime context now. `t` need not be
    /// stored yet (the connector's own resubmission asks before it inserts
    /// it).
    pub(super) fn hold_of(&self, t: &TaskRecord) -> Hold {
        if !self.queues(t) {
            return Hold::Free;
        }
        let Ok(open) = self.inner.store.open_tasks_for_grant(&t.grant_id) else {
            return Hold::Open(None);
        };
        let cleared = self.set_of(MarkSet::Cleared).clone();
        let blocker = open
            .iter()
            .filter(|u| {
                u.task_id != t.task_id
                    && u.mode != Mode::AHostsExecution
                    && !u.runtime.context_id.is_empty()
                    && u.runtime.context_id == t.runtime.context_id
                    && (place(u) < place(t) || started(u) || cleared.contains(&u.task_id))
            })
            .min_by(|a, b| place(a).cmp(&place(b)));
        if let Some(b) = blocker {
            return Hold::Open(Some(b.task_id.clone()));
        }
        let Ok(mut ended) = self
            .inner
            .store
            .unsettled_ended_tasks(&t.grant_id, &t.runtime.context_id)
        else {
            return Hold::Open(None);
        };
        // Tasks the connector is ending right now (a cap, a key reason): the
        // runtime stop runs after their end is stored.
        let ending: Vec<String> = self
            .inner
            .ending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .cloned()
            .collect();
        for id in ending {
            if ended.iter().any(|u| u.task_id == id) {
                continue;
            }
            if let Ok(Some(u)) = self.inner.store.task(&id)
                && u.state.is_terminal()
                && !u.turn_settled
                && u.grant_id == t.grant_id
                && u.runtime.context_id == t.runtime.context_id
                && u.runtime.maybe_submitted()
            {
                ended.push(u);
            }
        }
        ended.retain(|u| u.task_id != t.task_id);
        if ended.is_empty() {
            Hold::Free
        } else {
            Hold::Unsettled(ended)
        }
    }

    /// `t` as it may start now, with its [`MarkSet::Cleared`] mark, which
    /// holds later tasks until dropped; `None` while it waits behind
    /// another task in its runtime context (or ended waiting). The last
    /// context check and the mark are one step under the queue gate, with
    /// nothing awaited between: a start that checks after it sees `t`
    /// cleared and waits, and one that checked before has its own mark,
    /// which this check sees. Only then is the wait cleared and A told
    /// ([`Self::end_waiting`]); a task whose start stops there drops its
    /// mark and stays `SUBMITTED`.
    pub(super) async fn clear_context(&self, t: TaskRecord) -> Option<(TaskRecord, Mark)> {
        if !self.queues(&t) {
            let mark = self.mark(MarkSet::Cleared, &t.task_id);
            return Some((t, mark));
        }
        let mut t = self.follow_left_context(t).await;
        let mut hold = self.hold_after_settling(&t).await;
        // An ended task whose turn was never seen to end past the grace:
        // its runtime context is left for good, and `t` moves on.
        if let Hold::Unsettled(ended) = &hold
            && self.abandon_overdue(ended)
        {
            t = self.follow_left_context(t).await;
            hold = self.hold_after_settling(&t).await;
        }
        // A task `t` waited behind can end, leaving the context, at any point
        // after the read of "left" above: [`Self::clear_now`] reads it again
        // after it finds nothing holding `t`, and `t` moves on and is
        // checked again. A context can be left only a few times in a row;
        // past that `t` waits for the next look.
        let mut moves = 0;
        while matches!(hold, Hold::Free) {
            match self.clear_now(&t) {
                Ok(mark) => {
                    // A wait can last days: the grant is checked again.
                    if t.waiting_since.is_some() && !self.recheck_after_wait(&t).await {
                        return None;
                    }
                    let t = self.end_waiting(t).await?;
                    return Some((t, mark));
                }
                Err(Some(h)) => hold = h,
                Err(None) if moves < 3 => {
                    moves += 1;
                    t = self.follow_left_context(t).await;
                    hold = self.hold_after_settling(&t).await;
                }
                Err(None) => hold = Hold::Open(None),
            }
        }
        let blocker = match &hold {
            Hold::Free => None,
            Hold::Open(b) => b.clone(),
            Hold::Unsettled(ended) => Some(ended[0].task_id.clone()),
        };
        self.note_waiting(&t, blocker.as_deref()).await;
        None
    }

    /// #449: `t` waited behind an earlier task and may start now: check it
    /// against the current grant, as admission did, serialised with
    /// admission, grant issues and revocation
    /// ([`policy::recheck_after_wait`]). Whether it may go on. A grant
    /// that no longer allows it (revoked, expired, its agent, skill or mode
    /// no longer shared, its caps over the grant's, its Mode 2 key's
    /// provider or format no longer accepted) ends it `FAILED` with
    /// that reason, never sent. A skill that is now `ask`, for a task B did
    /// not approve, sends it to B as admission would: `AUTH_REQUIRED`
    /// (`awaiting_provider_approval`), moved to the runtime context a task
    /// B approves gets ([`Self::runtime_context_for`], #448). A store
    /// error leaves it waiting for the next try.
    async fn recheck_after_wait(&self, t: &TaskRecord) -> bool {
        let refused = {
            let _g = self.inner.admission.lock().await;
            let Ok(grant) = self.inner.store.grant(&t.grant_id) else {
                return false;
            };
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
            let mode3_ctx = self.mode3_context(t.mode, &t.agent_id, &t.requester, Some(&t.task_id));
            let admission = policy::recheck_after_wait(
                grant.as_ref(),
                &request,
                &AdmissionContext {
                    now: self.now(),
                    open_tasks: 0,
                    offer,
                    own_device: self.holds_own_device(&t.requester),
                    mode3: mode3_ctx,
                    starter: crate::starter::StarterContext {
                        stored: t.starter.is_some(),
                        ..Default::default()
                    },
                },
                t.approves_input,
            );
            match admission.decision {
                Decision::Admit { .. } => return true,
                Decision::Reject { reason, detail } => Some((reason, detail)),
                Decision::NeedsApproval {
                    effective_caps,
                    approval_deadline,
                } => {
                    self.ask_b_after_wait(t, effective_caps, approval_deadline);
                    None
                }
            }
        };
        // Flushed once the admission lock is released.
        if let Some((reason, detail)) = refused {
            let _ = self
                .fail(&t.task_id, reason, false, json!({ "detail": detail }))
                .await;
        }
        self.flush().await;
        false
    }

    /// [`Self::recheck_after_wait`]: `t` now needs B's approval. Under the
    /// admission lock.
    fn ask_b_after_wait(&self, t: &TaskRecord, caps: Caps, approval_deadline: Timestamp) {
        let context = t.runtime.context_id.clone();
        let still_waiting = |r: &TaskRecord| {
            r.state == TaskState::Submitted
                && !r.runtime.maybe_submitted()
                && r.runtime.context_id == context
        };
        // Checked before A's context is remapped: a task that ended
        // meanwhile (A's cancel does not take the admission lock) moves
        // nothing. The transition checks again.
        if !matches!(self.inner.store.task(&t.task_id), Ok(Some(r)) if still_waiting(&r)) {
            return;
        }
        let Ok(open) = self.inner.store.open_tasks_for_grant(&t.grant_id) else {
            return;
        };
        // A copy's task (#425): its context is minted in the copy at its
        // start, in one of its own as a task B approves.
        let mapped = if self.copy_serves(&t.agent_id, t.mode) {
            Ok((String::new(), false))
        } else {
            self.runtime_context_for(&t.grant_id, &t.context_id, true, &open)
        };
        let Ok((runtime_context, restarted)) = mapped else {
            return;
        };
        let _ = self.transition(&t.task_id, |r| {
            still_waiting(r).then(|| {
                r.caps = caps;
                r.approval_deadline = Some(approval_deadline);
                r.approves_input = true;
                r.runtime.context_id = runtime_context;
                r.context_restarted |= restarted;
                r.waiting_since = None;
                r.waiting_first_since = None;
                r.waiting_behind = None;
                Transition::new(
                    TaskState::AuthRequired,
                    json!({
                        "reason": TaskReason::AwaitingProviderApproval,
                        "waiting_on": "provider",
                    }),
                    Some("Waiting for B to approve this task"),
                )
            })
        });
    }

    /// What holds `t`, once the ended tasks whose turn might still run have
    /// been read ([`Self::settle`]).
    async fn hold_after_settling(&self, t: &TaskRecord) -> Hold {
        match self.hold_of(t) {
            Hold::Unsettled(ended) => self.settle(t, ended).await,
            h => h,
        }
    }

    /// Whether `t`, not yet submitted, still points at a runtime context
    /// that was left. Never for a Mode 3 task, which keeps its own.
    ///
    /// # Errors
    ///
    /// The store cannot be read: the caller must not take that for "not
    /// left".
    fn context_is_left(&self, t: &TaskRecord) -> Result<bool, StoreError> {
        if t.runtime.maybe_submitted() || t.mode == Mode::AHostsExecution {
            return Ok(false);
        }
        self.inner.store.runtime_context_left(
            &t.grant_id,
            &t.runtime.context_id,
            self.inner.adapter.lost_turn_blocks_context(),
        )
    }

    /// The context check and the [`MarkSet::Cleared`] mark of `t`, as one
    /// step under the queue gate; what holds it if it may not start, or
    /// `Err(None)` when nothing holds it but its runtime context was left.
    /// "Left" is read after "nothing holds": a task that no longer holds `t`
    /// has committed its end, and the commit that ends a lost turn is the one
    /// that leaves the context, so this read cannot miss it.
    fn clear_now(&self, t: &TaskRecord) -> Result<Mark, Option<Hold>> {
        let _gate = self
            .inner
            .queue_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match self.hold_of(t) {
            // A read that fails holds `t` (as [`Self::hold_of`] does): it
            // is looked at again, never started on a guess.
            Hold::Free => match self.context_is_left(t) {
                Ok(false) => Ok(self.mark(MarkSet::Cleared, &t.task_id)),
                Ok(true) => Err(None),
                Err(e) => {
                    batonly_core::elog!(
                        "batonly-connector: reading a waiting task's context failed: {e}"
                    );
                    Err(Some(Hold::Open(None)))
                }
            },
            h => Err(Some(h)),
        }
    }

    /// Read the runtime about each ended task whose turn might still run
    /// (not while its stop or submission is still running; first
    /// [`IDLE_APART_S`] after its end, then at most every
    /// [`IDLE_CHECK_EVERY_S`]); one seen idle twice, [`IDLE_APART_S`]
    /// apart, is marked settled. What still holds `t` afterwards.
    async fn settle(&self, t: &TaskRecord, ended: Vec<TaskRecord>) -> Hold {
        let left = self.settle_each(ended).await;
        if left.is_empty() {
            // Settled: what else holds it (nothing, or a task admitted
            // meanwhile that started).
            self.hold_of(t)
        } else {
            Hold::Unsettled(left)
        }
    }

    /// [`Self::settle`]'s readings: each of `ended` seen settled is marked
    /// so; the ones still unsettled are returned.
    pub(super) async fn settle_each(&self, ended: Vec<TaskRecord>) -> Vec<TaskRecord> {
        let now = self.now();
        self.inner
            .idle_checks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, r| now < r.last.plus_seconds(IDLE_FORGET_S));
        let mut left = Vec::new();
        for u in ended {
            if self.settled_now(&u, now).await {
                // A lost turn seen to end: A is told (#408).
                let _ = self.inner.store.update_task(&u.task_id, |r| {
                    r.turn_settled = true;
                    Some(Self::note_turn_ended(r, now))
                });
                self.inner
                    .idle_checks
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&u.task_id);
            } else {
                left.push(u);
            }
        }
        left
    }

    /// M2-06: whether a metered task (Mode 2, or Mode 1 through the Mode 1
    /// proxy) other than `t` ended within [`super::Config::turn_end_grace`]
    /// while its runtime turn might still run, in any grant or runtime
    /// context: the connector is still ending it, or it ended with a
    /// cancel unfinished or `runtime_may_continue` and has not been seen
    /// settled since ([`Self::settle_each`] reads the runtime, as for a
    /// task waiting in that context). The proxy's next session waits for
    /// it: that turn's calls carry the profile token, which is charged to
    /// whichever session runs. Past the grace it no longer holds the
    /// handover (its context is left by then, #449). A store that cannot
    /// be read holds it.
    pub(super) async fn metered_turn_may_run(&self, t: &TaskRecord) -> bool {
        let scope = self.hold_scope(t);
        let ending: Vec<String> = self
            .inner
            .ending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|id| **id != t.task_id)
            .cloned()
            .collect();
        for id in ending {
            match self.inner.store.task(&id) {
                Ok(Some(u)) if self.holds_start_of(&scope, &u) && u.runtime.maybe_submitted() => {
                    return true;
                }
                Ok(_) => {}
                Err(_) => return true,
            }
        }
        // A metered shared-profile task that reached the runtime and is
        // still open, whose session this process does not hold (a restart
        // found it, or its session was stopped): its turn may still call
        // the model, the profile's token names no task, and the next
        // session would be charged for it (12Q-P-05, 12Q-B-01). Held until
        // the restart pass or the tick has ended it.
        match self.inner.store.open_tasks() {
            Ok(open) => {
                if open.iter().any(|u| {
                    u.task_id != t.task_id
                        && self.holds_start_of(&scope, u)
                        && matches!(
                            u.state,
                            TaskState::Working | TaskState::AuthRequired | TaskState::InputRequired
                        )
                        && u.runtime.maybe_submitted()
                        && !self.holds_session(u)
                }) {
                    return true;
                }
            }
            Err(_) => return true,
        }
        let since = self
            .now()
            .plus_seconds(-secs(self.inner.config.turn_end_grace));
        let Ok(ended) = self.inner.store.unsettled_ended_since(since) else {
            return true;
        };
        let ended: Vec<TaskRecord> = ended
            .into_iter()
            .filter(|u| u.task_id != t.task_id && self.holds_start_of(&scope, u))
            .collect();
        !ended.is_empty() && !self.settle_each(ended).await.is_empty()
    }

    /// Whether ended task `u`'s turn is over now, by the rules of
    /// [`Self::settle`].
    async fn settled_now(&self, u: &TaskRecord, now: Timestamp) -> bool {
        if !u.runtime.maybe_submitted() {
            // It never reached the runtime: no turn.
            return true;
        }
        let stopping = u.cancel_pending
            || self
                .inner
                .ending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains(&u.task_id)
            || self.set_of(MarkSet::Submitting).contains(&u.task_id);
        if stopping || now < ended_at(u).plus_seconds(IDLE_APART_S) {
            return false;
        }
        let due = self
            .inner
            .idle_checks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&u.task_id)
            .is_none_or(|r| now >= r.last.plus_seconds(IDLE_CHECK_EVERY_S));
        if !due {
            return false;
        }
        let idle = self
            .inner
            .adapter
            .context_idle(u.runtime.session_key.as_deref(), u.runtime.handle.as_ref())
            .await;
        let mut checks = self
            .inner
            .idle_checks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let r = checks.entry(u.task_id.clone()).or_insert(IdleReadings {
            last: now,
            first_idle: None,
        });
        r.last = now;
        if idle == Some(true) {
            let first = *r.first_idle.get_or_insert(now);
            now >= first.plus_seconds(IDLE_APART_S)
        } else {
            r.first_idle = None;
            false
        }
    }

    /// #449 H-a: every ended task in `ended` whose turn was never seen to
    /// end within [`super::Config::turn_end_grace`] of its end: its runtime
    /// context is left for good. It is marked settled and
    /// `context_abandoned`, and A's context moves to a fresh runtime
    /// context if it still maps there, so nothing more goes where a turn may
    /// still run. Returns whether any was.
    fn abandon_overdue(&self, ended: &[TaskRecord]) -> bool {
        let now = self.now();
        let grace = secs(self.inner.config.turn_end_grace);
        let mut any = false;
        for u in ended {
            if now < ended_at(u).plus_seconds(grace) {
                continue;
            }
            let marked = self.inner.store.update_task(&u.task_id, |r| {
                (!r.turn_settled).then(|| {
                    r.turn_settled = true;
                    r.context_abandoned = true;
                    Vec::new()
                })
            });
            if !matches!(marked, Ok(Some(_))) {
                continue;
            }
            if let Some(g) = self.copy_gate()
                && g.serves(&u.agent_id, u.mode)
            {
                g.leave_context(&u.runtime.context_id);
            } else {
                let _ = self.inner.store.rotate_runtime_context(
                    &u.grant_id,
                    &u.context_id,
                    &u.runtime.context_id,
                    new_id,
                );
            }
            batonly_core::elog!(
                "batonly-connector: task {}: its runtime turn was not seen to end within {} of its end; later tasks in its conversation move to a fresh one",
                u.task_id,
                span(grace)
            );
            any = true;
        }
        any
    }

    /// The per-blocker safety bound (#449 M-c): `None` while `blocker` has
    /// not started (it is bounded itself) or has ended; otherwise its start
    /// plus the longest it can live by B's settings: its wall-clock cap (a
    /// day without one), the grant's approval and input waits, and
    /// [`super::Config::context_busy_slack`].
    pub(super) fn blocker_deadline(
        &self,
        t: &TaskRecord,
        blocker: &TaskRecord,
    ) -> Option<Timestamp> {
        if blocker.state.is_terminal() || !started(blocker) {
            return None;
        }
        let start = blocker.started_at?;
        let day = 86_400_u64;
        let (approval, input) = self
            .inner
            .store
            .grant(&t.grant_id)
            .ok()
            .flatten()
            .map_or((day, day), |g| (g.timeouts.approval_s, g.timeouts.input_s));
        let wall = self.wall_clock_cap(blocker).unwrap_or(day);
        let total = approval
            .saturating_add(wall)
            .saturating_add(input)
            .saturating_add(self.inner.config.context_busy_slack.as_secs());
        Some(start.plus_seconds(i64::try_from(total).unwrap_or(i64::MAX)))
    }

    /// `t` waits behind `blocker`. The first time, it says so to A (a
    /// `SUBMITTED` status with `waiting_on: "earlier_task"`; after B's
    /// approval this is its `AUTH_REQUIRED` → `SUBMITTED`). The recorded
    /// blocker changes only once it has ended, which starts the per-blocker
    /// count again; a later task that clears its check meanwhile does not
    /// make it flap. Past the recorded blocker's deadline
    /// ([`Self::blocker_deadline`]) or [`super::Config::total_wait_limit`]
    /// since it first waited, it fails `context_busy_timeout`,
    /// resubmittable and never sent.
    async fn note_waiting(&self, t: &TaskRecord, blocker: Option<&str>) {
        let now = self.now();
        let blocker_id = blocker.map(str::to_owned);
        if t.waiting_since.is_none() {
            let _ = self.transition(&t.task_id, |r| {
                (r.state == TaskState::Submitted && r.waiting_since.is_none()).then(|| {
                    r.waiting_since = Some(now);
                    r.waiting_first_since.get_or_insert(now);
                    r.waiting_behind.clone_from(&blocker_id);
                    Transition::new(
                        TaskState::Submitted,
                        json!({ "waiting_on": "earlier_task" }),
                        Some("Waiting for an earlier task in this conversation to finish"),
                    )
                })
            });
            self.flush().await;
            return;
        }
        let recorded = t
            .waiting_behind
            .as_deref()
            .and_then(|b| self.inner.store.task(b).ok().flatten());
        if blocker_id.is_some()
            && t.waiting_behind != blocker_id
            && recorded.as_ref().is_none_or(|b| b.state.is_terminal())
        {
            let _ = self.inner.store.update_task(&t.task_id, |r| {
                (r.state == TaskState::Submitted && r.waiting_since.is_some()).then(|| {
                    r.waiting_since = Some(now);
                    r.waiting_behind.clone_from(&blocker_id);
                    Vec::new()
                })
            });
            return;
        }
        let total = secs(self.inner.config.total_wait_limit);
        let first = t.waiting_first_since.or(t.waiting_since).unwrap_or(now);
        let detail = if now >= first.plus_seconds(total) {
            format!(
                "B's agent was busy with earlier tasks in this conversation for {}; send this again",
                span(total)
            )
        } else if let Some(b) = &recorded
            && let Some(deadline) = self.blocker_deadline(t, b)
            && now >= deadline
        {
            format!(
                "B's agent was busy with an earlier task in this conversation for {}, longer than it can run; send this again",
                span((now.unix_millis() - t.waiting_since.unwrap_or(now).unix_millis()) / 1000)
            )
        } else {
            return;
        };
        let _ = self
            .fail(
                &t.task_id,
                TaskReason::ContextBusyTimeout,
                true,
                json!({ "detail": detail }),
            )
            .await;
        self.flush().await;
    }

    /// `t` no longer waits: clear its wait, in a commit that checks it is
    /// still `SUBMITTED` in the same runtime context. An automatic Mode 2
    /// attempt still without a key asks A for one now, its key wait counted
    /// from now (none was asked for while it waited). A Mode 2 key that
    /// would run out before the task's wall clock (plus the renewal
    /// margin) is renewed now; one too close to expiry to start on keeps
    /// the task `SUBMITTED` until the renewal comes, or until
    /// [`super::Config::key_wait`] ends it `key_expired`. The task as it is
    /// now; `None` if it does not start now.
    async fn end_waiting(&self, t: TaskRecord) -> Option<TaskRecord> {
        if t.waiting_since.is_none() && t.renewal_deadline.is_none() {
            return Some(t);
        }
        let now = self.now();
        // Computed outside the store's transaction: they read the store.
        let key_deadline = self.key_deadline(&t, now);
        let wall = self.wall_clock_cap(&t);
        let context = t.runtime.context_id.clone();
        let renewal_wait = secs(self.inner.config.key_wait);
        let mut start = true;
        let mut renew = false;
        let updated = self.inner.store.update_task(&t.task_id, |r| {
            if r.state != TaskState::Submitted || r.runtime.context_id != context {
                return None;
            }
            // The first pass after the wait; later ones (held for a
            // renewal) send nothing new.
            let first_pass = r.waiting_since.is_some();
            r.waiting_since = None;
            r.waiting_first_since = None;
            r.waiting_behind = None;
            let mut out = Vec::new();
            if r.mode == Mode::APaysTokens && r.credential.is_none() && r.key_wait.is_some() {
                r.key_wait = Some(KeyWait {
                    deadline: key_deadline,
                    last_request: now,
                });
                out.push(Self::key_request(r));
            }
            if r.mode == Mode::APaysTokens
                && let Some(c) = &r.credential
            {
                let left = (c.expires_at.unix_millis() - now.unix_millis()) / 1000;
                let need = i64::try_from(wall.unwrap_or(0))
                    .unwrap_or(i64::MAX)
                    .saturating_add(RENEW_BEFORE_S);
                renew = left < need;
                if left <= RENEW_BEFORE_S {
                    start = false;
                    if r.renewal_deadline.is_none() {
                        r.renewal_deadline = Some(now.plus_seconds(renewal_wait));
                    }
                } else {
                    r.renewal_deadline = None;
                }
            }
            // The renewal before it runs is a request of its own: the one
            // sent while it waited (a key about to expire) does not stop it.
            // Once only: while the task is held for the renewal, the tick
            // comes back here, and the request stays once per key.
            if renew
                && first_pass
                && let Some(c) = r.credential.as_mut()
            {
                c.requested_for = None;
            }
            Some(out)
        });
        let Ok(Some(u)) = updated else {
            return None;
        };
        if renew {
            self.request_credential(&u, "expiring");
        }
        self.flush().await;
        let u = self.inner.store.task(&u.task_id).ok().flatten()?;
        start.then_some(u)
    }

    /// #449: `t`'s runtime context was left for good (a lost turn on a
    /// runtime where that blocks the context, Hermes; or abandoned after a
    /// turn never seen to end): every unstarted `SUBMITTED` task there,
    /// `t` included, in admission order and under the admission lock, goes
    /// where a task of its A context admitted now would:
    /// [`Self::runtime_context_for`], with its own approval status, so none
    /// crosses B's approval boundary (#448). Any other remapping of A's
    /// context leaves a waiting task where it was admitted. Each move is a
    /// compare-and-set on the old runtime context, and marks the task
    /// `context_restarted`. Returns `t` as it is now.
    async fn follow_left_context(&self, t: TaskRecord) -> TaskRecord {
        if !matches!(self.context_is_left(&t), Ok(true)) {
            return t;
        }
        let old = t.runtime.context_id.clone();
        {
            let _g = self.inner.admission.lock().await;
            let Ok(open) = self.inner.store.open_tasks_for_grant(&t.grant_id) else {
                return t;
            };
            let mut movers: Vec<&TaskRecord> = open
                .iter()
                .filter(|u| {
                    u.state == TaskState::Submitted
                        && !u.runtime.maybe_submitted()
                        && u.runtime.context_id == old
                        && u.mode != Mode::AHostsExecution
                })
                .collect();
            movers.sort_by(|a, b| place(a).cmp(&place(b)));
            // A copy's tasks (#425): the left context is retired in the
            // copy, and each mover gets a fresh one there at its start.
            let gate = self.copy_gate();
            if let Some(g) = &gate
                && movers.iter().any(|u| g.serves(&u.agent_id, u.mode))
            {
                g.leave_context(&old);
            }
            for u in movers {
                if gate.as_ref().is_some_and(|g| g.serves(&u.agent_id, u.mode)) {
                    let _ = self.inner.store.update_task(&u.task_id, |r| {
                        (r.state == TaskState::Submitted
                            && !r.runtime.maybe_submitted()
                            && r.runtime.context_id == old)
                            .then(|| {
                                r.runtime.context_id.clear();
                                r.context_restarted = true;
                                Vec::new()
                            })
                    });
                    continue;
                }
                let Ok((fresh, _)) =
                    self.runtime_context_for(&u.grant_id, &u.context_id, u.approves_input, &open)
                else {
                    continue;
                };
                if fresh == old {
                    continue;
                }
                let _ = self.inner.store.update_task(&u.task_id, |r| {
                    (r.state == TaskState::Submitted
                        && !r.runtime.maybe_submitted()
                        && r.runtime.context_id == old)
                        .then(|| {
                            r.runtime.context_id.clone_from(&fresh);
                            r.context_restarted = true;
                            Vec::new()
                        })
                });
            }
        }
        self.inner
            .store
            .task(&t.task_id)
            .ok()
            .flatten()
            .unwrap_or(t)
    }

    /// Start the first task waiting `SUBMITTED` in `task_id`'s runtime
    /// context, now that `task_id`'s driver stopped (it may have ended).
    /// Spawned on its own: a start must not run inside a driver that may
    /// be aborted. Anything else that ends a task leaves the next one to
    /// [`Self::tick`].
    pub(super) fn start_next_in_context(&self, task_id: &str) {
        let Ok(Some(t)) = self.inner.store.task(task_id) else {
            return;
        };
        if !self.queues(&t) {
            return;
        }
        let Ok(open) = self.inner.store.open_tasks_for_grant(&t.grant_id) else {
            return;
        };
        let Some(next) = open
            .into_iter()
            .filter(|u| {
                u.state == TaskState::Submitted
                    && u.runtime.context_id == t.runtime.context_id
                    && u.mode != Mode::AHostsExecution
            })
            .min_by(|a, b| place(a).cmp(&place(b)))
        else {
            return;
        };
        let me = self.clone();
        tokio::spawn(async move {
            me.start_task(&next.task_id).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::span;

    #[test]
    fn spans_read_as_hours_and_minutes() {
        assert_eq!(span(0), "0 min");
        assert_eq!(span(59), "1 min");
        assert_eq!(span(3600), "1 h");
        assert_eq!(span(3660), "1 h 1 min");
        assert_eq!(span(3599 + 3600), "2 h");
        assert_eq!(span(52 * 3600 + 1800), "52 h 30 min");
    }
}
