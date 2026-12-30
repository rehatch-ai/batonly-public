//! Automatic resubmission of an interrupted task (task-lifecycle.md §
//! Resubmission, #43), run by [`super::AutoResubmit`].
//!
//! When a task ends `FAILED` with `interrupted` (or `runtime_not_ready`)
//! and `resubmittable: true`, the grant's `restart.auto_resubmit_max` may
//! let the connector start the next attempt by itself. The attempt rule is
//! the one A's app follows (`batonly-client` `requester/resubmit.rs`): the
//! new attempt's number is at most `1 + auto_resubmit_max` and at most
//! [`super::Config::max_attempts`], counting every earlier attempt in the
//! chain, A's own resubmissions included. A follows only what that rule
//! allows, so B never starts an attempt A would not show. A chain gets at
//! most one automatic retry after `runtime_not_ready`, and that one starts
//! only once the runtime's warm-up window has passed.
//!
//! What A receives, in this order (the outbox sends in commit order; they
//! usually go out together, but a concurrent flush may send the first one
//! earlier):
//! 1. the old task's `FAILED` (committed before the hook ran);
//! 2. the old task's `FAILED` again, now with `resubmitted_as`;
//! 3. the new task as a `Task` event, whose metadata carries
//!    `resubmit_of`, `attempt` and the caps left;
//! 4. Mode 2: `credential.request` (`reason: "missing"`, no
//!    `credential_id`) for the new task, which stays `SUBMITTED` until A's
//!    `credential.provide` arrives. It asks again every
//!    [`super::Config::key_request_every`] and ends `FAILED`
//!    (`credential_missing`, resubmittable) after
//!    [`super::Config::key_wait`], or sooner if its wall-clock cap runs out;
//! 5. the new task's own events (`WORKING`, ...).
//!
//! Crash safety: the `FAILED` commit marks the task
//! [`crate::store::TaskRecord::auto_resubmit_due`]. A resubmission clears
//! the mark in the transaction that inserts the new attempt and links the
//! old one; a decision not to resubmit clears it too. A store failure
//! leaves it, so the next start ([`Orchestrator::reconcile_on_start`])
//! decides again; nothing is ever resubmitted twice, because the insert
//! re-checks the mark and the link in its own transaction.

use batonly_core::a2a::{Message, StreamResponse, TaskState, TaskStatus, TaskStatusUpdateEvent};
use batonly_core::grant::GrantStatus;
use batonly_core::protocol::TaskReason;
use batonly_core::types::{Mode, Timestamp};
use serde_json::{Value, json};

use super::Orchestrator;
use crate::audit::AuditEvent;
use crate::ids::new_id;
use crate::outbox::{Outbound, OutboxMessage};
use crate::policy::{self, AdmissionContext, Decision, TaskRequest};
use crate::store::{KeyWait, TaskRecord};

/// Why an interrupted task is not resubmitted automatically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Skip {
    /// Not a task this applies to (other reason, not resubmittable, already
    /// resubmitted, decided already).
    NotDue,
    /// The runtime may still be running the interrupted turn.
    MayContinue,
    /// The task had files: A deleted its uploads when the task ended, so it
    /// must upload them again with its own resubmission.
    Files,
    /// The grant is gone, revoked or expired.
    Grant,
    /// The grant's `restart.auto_resubmit_max` (or the attempt limit) is
    /// used up, or the chain already had its automatic `runtime_not_ready`
    /// retry.
    Limit,
    /// Caps used up or wall-clock past.
    Caps,
    /// Admission against the current grant refused it, or it would wait for
    /// B's approval in Mode 2 (no key can be asked for before approval).
    Refused,
    /// A store failure: the task stays due and the next start decides.
    Infra,
}

impl Skip {
    /// Whether this is a decision (the task is no longer due) rather than a
    /// failure to retry.
    fn decided(self) -> bool {
        self != Self::Infra
    }
}

fn reason_of(t: &TaskRecord) -> Option<&str> {
    t.meta.get("reason").and_then(Value::as_str)
}

impl Orchestrator {
    /// Whether `old` is resubmitted automatically now. Run under the
    /// admission lock, against the grant's current revision.
    fn auto_resubmit_check(&self, old: &TaskRecord) -> Result<(), Skip> {
        // B never resubmits a Mode 3 task by itself: the sandbox is A's, and
        // A decides whether to ask again (mode3.md, `sandbox_unavailable`).
        if old.mode == Mode::AHostsExecution {
            return Err(Skip::NotDue);
        }
        let reason = reason_of(old);
        let not_ready = reason == Some(TaskReason::RuntimeNotReady.as_str());
        let interrupted = reason == Some(TaskReason::Interrupted.as_str()) || not_ready;
        if !old.auto_resubmit_due || !interrupted || !Self::resubmittable(old) {
            return Err(Skip::NotDue);
        }
        // Never a starter task, whatever `restart.auto_resubmit_max` says
        // (starter-tasks.md § 4.6): it would use one of A's free tasks
        // without A choosing to. The old task stays `resubmittable`.
        if old.starter.is_some() {
            return Err(Skip::Refused);
        }
        // B paused sharing (#389): no new attempt; A may resubmit later.
        if self.stop_reason().is_some() {
            return Err(Skip::Refused);
        }
        // The pair is unverified, or its pinned key can't be used: nothing
        // new runs for it.
        if self.peer_refusal(&old.requester).is_some() {
            return Err(Skip::Refused);
        }
        if old
            .meta
            .get("runtime_may_continue")
            .and_then(Value::as_bool)
            == Some(true)
        {
            return Err(Skip::MayContinue);
        }
        if !old.attachments.is_empty() {
            return Err(Skip::Files);
        }
        let grant = match self.inner.store.grant(&old.grant_id) {
            Ok(Some(g)) => g,
            Ok(None) => return Err(Skip::Grant),
            Err(_) => return Err(Skip::Infra),
        };
        if grant.status != GrantStatus::Active || grant.is_expired_at(self.now()) {
            return Err(Skip::Grant);
        }
        // The attempt this would start, against what the grant allows by
        // itself (1 + auto_resubmit_max, the first attempt included).
        let next = u64::from(old.attempt) + 1;
        let allowed = grant.restart.auto_resubmit_max.min(3) + 1;
        if next > allowed || next > u64::from(self.inner.config.max_attempts) {
            return Err(Skip::Limit);
        }
        if not_ready && self.had_not_ready_retry(old)? {
            return Err(Skip::Limit);
        }
        if !self.may_resubmit(old) {
            return Err(Skip::Caps);
        }
        // C21: one version of a card at a time, numbered in order.
        if self.card_moved_on(old) {
            return Err(Skip::Refused);
        }
        Ok(())
    }

    /// Whether an earlier attempt in `old`'s chain ended `runtime_not_ready`
    /// and the connector retried it by itself.
    fn had_not_ready_retry(&self, old: &TaskRecord) -> Result<bool, Skip> {
        let mut at = old.clone();
        for _ in 0..self.inner.config.max_attempts {
            let Some(prev_id) = at.resubmit_of.clone() else {
                return Ok(false);
            };
            let Some(prev) = self.inner.store.task(&prev_id).map_err(|_| Skip::Infra)? else {
                return Ok(false);
            };
            if at.connector_resubmission
                && reason_of(&prev) == Some(TaskReason::RuntimeNotReady.as_str())
            {
                return Ok(true);
            }
            at = prev;
        }
        Ok(false)
    }

    /// Resubmit `old` by itself if the grant allows it (see the module
    /// docs). Returns the new attempt's task ID, or why not. A decision not
    /// to resubmit clears the task's mark; a store failure leaves it.
    pub(super) async fn auto_resubmit(&self, old: &TaskRecord) -> Result<String, Skip> {
        let outcome = self.try_auto_resubmit(&old.task_id).await;
        if let Err(s) = outcome
            && s.decided()
        {
            self.decline_auto_resubmit(&old.task_id);
        }
        let new_id = outcome?;
        self.flush().await;
        // During reconciliation the new attempt is started at its end,
        // after the running tasks were looked at.
        if !self
            .inner
            .reconciling
            .load(std::sync::atomic::Ordering::SeqCst)
            && self
                .inner
                .store
                .task(&new_id)
                .ok()
                .flatten()
                .is_some_and(|t| t.state == TaskState::Submitted)
        {
            self.start_task(&new_id).await;
        }
        Ok(new_id)
    }

    /// The automatic resubmission decision for `task_id` is made (not to
    /// resubmit): it is no longer due.
    pub fn decline_auto_resubmit(&self, task_id: &str) {
        let _ = self.inner.store.update_task(task_id, |r| {
            r.auto_resubmit_due.then(|| {
                r.auto_resubmit_due = false;
                Vec::new()
            })
        });
    }

    #[allow(clippy::too_many_lines)] // one linear admission sequence, as admit_new
    async fn try_auto_resubmit(&self, old_id: &str) -> Result<String, Skip> {
        // Held until the new attempt is committed: the decision, the grant
        // read and the insert see the same state, and A's own resubmission
        // (which takes the same lock) cannot interleave.
        let _admission = self.inner.admission.lock().await;
        let pause = self
            .inner
            .resubmit_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some((reached, go)) = pause {
            reached.notify_one();
            let _ = go.acquire().await.map(tokio::sync::SemaphorePermit::forget);
        }
        let store = &self.inner.store;
        let old = store
            .task(old_id)
            .map_err(|_| Skip::Infra)?
            .ok_or(Skip::NotDue)?;
        self.auto_resubmit_check(&old)?;
        let spec = self
            .next_attempt_spec(&old, None)
            .map_err(|_| Skip::Infra)?;
        let first = old.messages.first().ok_or(Skip::NotDue)?;
        // The original request again, under a message ID of the
        // connector's own (A's is taken by the old task).
        let msg = Message {
            message_id: new_id(),
            ..first.clone()
        };
        let request = TaskRequest {
            sender: old.requester.clone(),
            grant_id: spec.grant_id.clone(),
            grant_revision: spec.grant_revision,
            agent_id: spec.agent_id.clone(),
            skill_id: spec.skill_id.clone(),
            mode: spec.mode,
            caps: spec.caps.clone(),
            credential: None,
            inline_text_bytes: msg.inline_bytes(),
            has_raw_parts: msg.has_raw_parts(),
            has_tag_chars: msg.has_tag_chars(),
            mode3: old.mode3.clone(),
        };
        let grant = store.grant(&spec.grant_id).map_err(|_| Skip::Infra)?;
        let open = store
            .open_tasks_for_grant(&spec.grant_id)
            .map_err(|_| Skip::Infra)?
            .len() as u64;
        let now = self.now();
        let offer = &self.offer_for(&spec.agent_id, grant.as_ref());
        let mode3_ctx = self.mode3_context(
            request.mode,
            &old.agent_id,
            &request.sender,
            Some(&old.task_id),
        );
        let mut admission = policy::admit_auto_resubmission(
            grant.as_ref(),
            &request,
            &AdmissionContext {
                now,
                open_tasks: open,
                offer,
                own_device: self.holds_own_device(&request.sender),
                mode3: mode3_ctx,
                starter: crate::starter::StarterContext::default(),
            },
        );
        // The old task's cap may be from a higher ceiling: lowered (#231).
        let clamp = self.apply_wall_clock_ceiling(
            &mut admission.decision,
            grant.as_ref(),
            &spec.agent_id,
            offer,
            policy::OverCeiling::Clamp,
        );
        self.refuse_if_no_time_left(&mut admission.decision, spec.started_at);
        let (effective_caps, approval_deadline) = match &admission.decision {
            Decision::Admit { effective_caps } => (effective_caps.clone(), None),
            Decision::NeedsApproval {
                effective_caps,
                approval_deadline,
            } if spec.mode != Mode::APaysTokens => {
                (effective_caps.clone(), Some(*approval_deadline))
            }
            _ => return Err(Skip::Refused),
        };
        // As at admission: the message as the runtime gets it must fit
        // (#141; the runtime's limit may have changed since).
        if self.check_runtime_text(&msg).is_err() {
            return Err(Skip::Refused);
        }
        // Not the old task's runtime context where a lost turn blocks it
        // (Hermes pauses the conversation).
        let runtime_context = self
            .leave_lost_turn_context(&old)
            .map_err(|_| Skip::Infra)?;
        // An attempt B approves runs where only B-approved messages went.
        // A copy's attempt (#425) gets its context in the copy, at its start.
        let (runtime_context, context_restarted) = if self.copy_serves(&spec.agent_id, spec.mode) {
            (String::new(), false)
        } else if approval_deadline.is_some() {
            let open = store
                .open_tasks_for_grant(&spec.grant_id)
                .map_err(|_| Skip::Infra)?;
            self.runtime_context_for(&spec.grant_id, &old.context_id, true, &open)
                .map_err(|_| Skip::Infra)?
        } else {
            // One B is not asked about: never into a conversation a task B
            // approved is still open in (A's context moves to a fresh one),
            // and the conversation it goes on in is marked as having a
            // message B did not approve.
            let open = store
                .open_tasks_for_grant(&spec.grant_id)
                .map_err(|_| Skip::Infra)?;
            let approved_open = open.iter().any(|t| {
                t.approves_input
                    && !t.state.is_terminal()
                    && t.runtime.context_id == runtime_context
            });
            let mapped = store
                .context_mapping(&spec.grant_id, &old.context_id)
                .map_err(|_| Skip::Infra)?;
            if approved_open {
                let fresh = new_id();
                store
                    .map_runtime_context(&spec.grant_id, &old.context_id, &fresh, true)
                    .map_err(|_| Skip::Infra)?;
                (fresh, true)
            } else {
                if let Some((m, false)) = mapped
                    && m == runtime_context
                {
                    store
                        .map_runtime_context(&spec.grant_id, &old.context_id, &m, true)
                        .map_err(|_| Skip::Infra)?;
                }
                (runtime_context, false)
            }
        };
        let task_id = new_id();
        let mut t = self.new_record(
            &old.requester,
            &msg,
            old.accepted_output_modes.clone(),
            &spec,
            task_id.clone(),
            runtime_context,
            admission.evaluated_revision,
        );
        t.caps = effective_caps;
        t.connector_resubmission = true;
        t.context_restarted = context_restarted;
        // #449: it keeps its original's place in its context's queue. A
        // task from before the numbers (0, placed before every numbered
        // one) keeps it with the lowest number, 1: 0 would get it a new
        // number on insert, after the tasks admitted since.
        t.admission_seq = old.admission_seq.max(1);
        if reason_of(&old) == Some(TaskReason::RuntimeNotReady.as_str()) {
            // Started only once the runtime is past its warm-up window.
            let since = self.ready_since().unwrap_or(now);
            t.start_after = Some(since.plus_seconds(self.inner.config.runtime_not_ready_window_s));
        }
        if let Some(d) = approval_deadline {
            t.approval_deadline = Some(d);
            t.approves_input = true;
            let mut f = Self::first_event_fields(&t);
            f.insert("reason".into(), json!(TaskReason::AwaitingProviderApproval));
            f.insert("waiting_on".into(), json!("provider"));
            Self::apply_silently(
                &mut t,
                TaskState::AuthRequired,
                f,
                "Waiting for B to approve this task",
            );
        } else {
            // Behind another task in its context (#449) it waits, and asks
            // for its key only when it is about to run. This only decides
            // what A is told first: whether it may start is decided by its
            // start's own check, made and marked in one step
            // (`clear_context`), so a waiting task that cleared its check
            // meanwhile holds it back.
            let behind = match self.hold_of(&t) {
                super::context_queue::Hold::Free => None,
                super::context_queue::Hold::Open(b) => Some(b),
                super::context_queue::Hold::Unsettled(e) => Some(Some(e[0].task_id.clone())),
            };
            if let Some(b) = behind {
                t.waiting_since = Some(now);
                t.waiting_first_since = Some(now);
                t.waiting_behind = b;
            }
            let mut f = Self::first_event_fields(&t);
            if t.waiting_since.is_some() {
                f.insert("waiting_on".into(), json!("earlier_task"));
            }
            t.meta = Self::current_meta(&t, &f);
        }
        let mut new_out = vec![Self::message_to(
            &t,
            Outbound::Event {
                event: StreamResponse::Task(Self::to_task(&t)),
            },
        )];
        if t.mode == Mode::APaysTokens {
            t.key_wait = Some(KeyWait {
                deadline: self.key_deadline(&t, now),
                last_request: now,
            });
            if t.waiting_since.is_none() {
                new_out.push(Self::key_request(&t));
            }
        }
        let linked = store.insert_resubmission(&old.task_id, &t, &new_out, |r| {
            // Decided again inside the transaction: once only.
            if !r.auto_resubmit_due || !Self::resubmittable(r) {
                return None;
            }
            r.auto_resubmit_due = false;
            Self::link_resubmitted(r, &task_id);
            r.updated_at = now;
            Some(vec![Self::resubmitted_event(r)])
        });
        match linked {
            Ok(Some(_)) => {}
            Ok(None) => return Err(Skip::NotDue),
            Err(e) => {
                batonly_core::elog!(
                    "batonly-connector: automatic resubmission of {}: {e}",
                    old.task_id
                );
                return Err(Skip::Infra);
            }
        }
        // Audited once the attempt exists; a failure here is only logged.
        if let Err(e) = self.audit(
            &spec.grant_id,
            AuditEvent::admission(&request, &admission, &msg.message_id, Some(&task_id))
                .with_wall_clock_clamp(clamp),
        ) {
            batonly_core::elog!("batonly-connector: audit of an automatic resubmission: {e}");
        }
        Ok(task_id)
    }

    /// When an automatic Mode 2 attempt stops waiting for its key:
    /// [`super::Config::key_wait`] from `now`, or the end of its wall-clock
    /// cap if that is sooner.
    pub(super) fn key_deadline(&self, t: &TaskRecord, now: Timestamp) -> Timestamp {
        let wait = i64::try_from(self.inner.config.key_wait.as_secs()).unwrap_or(i64::MAX);
        let mut d = now.plus_seconds(wait);
        if let (Some(s), Some(w)) = (t.started_at, self.wall_clock_cap(t)) {
            let end = s.plus_seconds(i64::try_from(w).unwrap_or(i64::MAX));
            if end < d {
                d = end;
            }
        }
        d
    }

    /// `credential.request` (`missing`, naming no key) for a task with none.
    pub(super) fn key_request(t: &TaskRecord) -> OutboxMessage {
        Self::message_to(
            t,
            Outbound::CredentialRequest {
                task_id: t.task_id.clone(),
                credential_id: None,
                reason: "missing".into(),
                needed_by: None,
            },
        )
    }

    /// The old task's `FAILED` again, now carrying `resubmitted_as`
    /// (the state, message and time are those of the `FAILED` already
    /// sent).
    fn resubmitted_event(old: &TaskRecord) -> OutboxMessage {
        Self::message_to(
            old,
            Outbound::Event {
                event: StreamResponse::StatusUpdate(TaskStatusUpdateEvent {
                    task_id: old.task_id.clone(),
                    context_id: old.context_id.clone(),
                    status: TaskStatus {
                        state: old.state,
                        message: old.status_message.clone(),
                        timestamp: Some(old.status_at),
                    },
                    metadata: Some(super::ext(old.meta.clone())),
                }),
            },
        )
    }

    /// The connector's own new attempt of `old`, if it made one.
    pub(super) fn connector_attempt_of(&self, old: &TaskRecord) -> Option<TaskRecord> {
        let id = old.resubmitted_as.as_deref()?;
        self.inner
            .store
            .task(id)
            .ok()
            .flatten()
            .filter(|n| n.connector_resubmission && n.resubmit_of.as_deref() == Some(&old.task_id))
    }
}
