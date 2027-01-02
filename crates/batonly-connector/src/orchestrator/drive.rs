//! Starting tasks on the runtime and following them to a final state.

use std::sync::Arc;

use batonly_core::a2a::{StreamResponse, TaskArtifactUpdateEvent, TaskState};
use batonly_core::protocol::TaskReason;
use batonly_core::types::Mode;
use serde_json::{Value, json};

use super::{Orchestrator, Transition};
use crate::blob::ForReader;
use crate::ids::new_id;
use crate::outbox::Outbound;
use crate::passthrough::{
    MAX_RESULT_JSON_BYTES, bound_artifacts, fit_message, fit_result, limit_inline, limit_message,
    rebuild_for_runtime, sanitize_artifacts, sanitize_message,
};
use crate::runtime::{
    AdapterError, LOCKDOWN_PREFIX, Readiness, RuntimeFailure, RuntimeFile, RuntimeHandle,
    RuntimeState, RuntimeSubmission, RuntimeUpdate, SessionRecovery,
};
use crate::store::TaskRecord;

/// Whether the driver keeps following the runtime task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Flow {
    Continue,
    Stop,
}

/// Local bookkeeping committed with the failure, separate from its wire fields.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FailureAction {
    None,
    InterruptHook,
    BoxProbeFailed,
}

pub(super) fn failure_reason(f: RuntimeFailure) -> TaskReason {
    match f {
        RuntimeFailure::Error | RuntimeFailure::BoxProbeFailed => TaskReason::RuntimeError,
        RuntimeFailure::SignInRequired => TaskReason::SignInRequired,
        RuntimeFailure::RateLimited => TaskReason::RuntimeRateLimited,
        RuntimeFailure::ResponseTooLarge => TaskReason::RuntimeResponseTooLarge,
        RuntimeFailure::Unavailable | RuntimeFailure::Refused { .. } => {
            TaskReason::RuntimeUnavailable
        }
        RuntimeFailure::Interrupted(_) => TaskReason::Interrupted,
    }
}

fn error_reason(e: &AdapterError) -> TaskReason {
    match e {
        AdapterError::Unavailable(_) => TaskReason::RuntimeUnavailable,
        AdapterError::RateLimited => TaskReason::RuntimeRateLimited,
        AdapterError::ResponseTooLarge => TaskReason::RuntimeResponseTooLarge,
        _ => TaskReason::RuntimeError,
    }
}

fn failure_detail(r: TaskReason) -> &'static str {
    match r {
        TaskReason::RuntimeUnavailable => "B's agent is not running or not reachable",
        TaskReason::SignInRequired => "B's agent needs its owner to sign in again",
        TaskReason::RuntimeRateLimited => "B's agent is rate limited",
        TaskReason::RuntimeResponseTooLarge => {
            "the reply is too large for B's agent to return; ask for the output as a file"
        }
        TaskReason::RuntimeNotReady => "B's agent answered before it was ready",
        TaskReason::SandboxUnavailable => "the sandbox on A is not available",
        TaskReason::InputHiddenText => {
            "an attached file has Unicode tag characters (U+E0000-U+E007F), which hide text from B"
        }
        _ => "B's agent failed the task",
    }
}

impl Orchestrator {
    /// Start an admitted task: `SUBMITTED` → `WORKING` (checkpointed before
    /// the runtime sees anything), then submit and follow it. A runtime that
    /// is still warming up leaves the task `SUBMITTED` for [`Self::tick`]
    /// to retry, up to [`super::Config::warm_up_limit`].
    pub(super) async fn start_task(&self, task_id: &str) {
        // Boxed: callers (admission, approval, the tick, reconciliation)
        // await it, and its future is large.
        Box::pin(self.start_task_now(task_id)).await;
    }

    /// [`Self::start_task`], unboxed.
    async fn start_task_now(&self, task_id: &str) {
        // Admission and the tick may both start a SUBMITTED task; only one
        // start runs at a time, the other returns.
        let Some(_claim) = self.claim_start(task_id) else {
            return;
        };
        let Ok(Some(t)) = self.inner.store.task(task_id) else {
            return;
        };
        // Paused (#389): ended unstarted, as the pause ends every task.
        // Nor while the pair is unverified (every start path comes here).
        if t.state != TaskState::Submitted
            || self.cancel_if_paused(task_id).await
            || self.cancel_if_unverified(task_id, &t.requester).await
        {
            return;
        }
        // An automatic retry after runtime_not_ready waits out the warm-up.
        if t.start_after.is_some_and(|a| self.now() < a) {
            return;
        }
        // A per-requester agent's task (#425): its copy must be ready
        // (rule 4b), and its runtime context is minted in the copy.
        let Some(t) = self.prepare_copy_start(t).await else {
            return;
        };
        // One task at a time per runtime context (#449): an earlier one
        // still open there holds this one SUBMITTED.
        // Past the check, later tasks wait for it until it returns.
        let Some((t, _cleared)) = self.clear_context(t).await else {
            return;
        };
        // A copy's task (#425): the queue may have moved its context (a
        // left one): it runs only in one its copy minted, never elsewhere.
        let Some(t) = self.recheck_copy_context(t).await else {
            return;
        };
        // The context check may have waited (the admission lock, the
        // runtime's idle reading, A's flush): the pause and the pair are
        // checked again.
        if self.cancel_if_paused(task_id).await
            || self.cancel_if_unverified(task_id, &t.requester).await
        {
            return;
        }
        // Mode 3 never runs on B's own runtime: the attempt flow starts it,
        // or the task fails closed.
        if t.mode == Mode::AHostsExecution {
            self.start_mode3(&t).await;
            return;
        }
        // A runtime that is down gets a few tries, one per call (the next
        // comes from tick), before the task fails (task-lifecycle.md:
        // SUBMITTED -> FAILED, runtime_unavailable). Nothing sleeps here.
        let checked_at = self.now().unix_millis();
        let readiness = self.inner.adapter.readiness().await;
        let check_ms = self.now().unix_millis().saturating_sub(checked_at);
        self.saw_readiness(&readiness);
        if !matches!(readiness, Readiness::WarmingUp) {
            self.lock_warming().remove(task_id);
        }
        match readiness {
            Readiness::Ready { since } => self.set_ready_since(since),
            // A runtime stuck warming up is treated as down once the task
            // has waited out the warm-up limit (#288).
            Readiness::WarmingUp => {
                // Once for each hold: the first look, not every tick of it.
                if !self.lock_warming().contains_key(task_id) {
                    Self::log_held_for_readiness(task_id, "warming up", check_ms);
                }
                self.wait_out_warm_up(task_id).await;
                return;
            }
            Readiness::Unavailable(why) => {
                Self::log_held_for_readiness(task_id, "not available", check_ms);
                let tries = t.start_failures + 1;
                if tries >= self.inner.config.start_retries.max(1) {
                    if why.starts_with(LOCKDOWN_PREFIX) {
                        // C61: the lockdown refuses the shared agent (a
                        // setting turned on by hand), so the card never
                        // started and the agent is off for now. It ends the
                        // way a card does that meets a pause, `sharing_paused`
                        // (`CANCELED`, never started), so the friend is told
                        // "off right now" and not "stopped before it
                        // finished". Nothing of the lockdown's text goes out.
                        let _ = self.cancel_task(task_id, TaskReason::SharingPaused).await;
                    } else {
                        let _ = self
                            .fail_driven(task_id, TaskReason::RuntimeUnavailable, true, json!({}))
                            .await;
                        self.flush().await;
                    }
                } else {
                    let _ = self.inner.store.update_task(task_id, |r| {
                        (r.state == TaskState::Submitted).then(|| {
                            r.start_failures = tries;
                            Vec::new()
                        })
                    });
                }
                return;
            }
        }
        let now = self.now();
        // Mode 2 (and Mode 1 through the Mode 1 proxy, #284): the proxy
        // session first; a busy profile (O22) or a missing key leaves the
        // task SUBMITTED for tick to retry.
        let Some(created) = self.begin_mode2(&t, now).await else {
            return;
        };
        let started = self.transition(task_id, |t| {
            (t.state == TaskState::Submitted).then(|| {
                t.started_at = t.started_at.or(Some(now));
                let mut tr = Transition::new(TaskState::Working, json!({}), None);
                tr.fields = Self::first_event_fields(t);
                tr
            })
        });
        let Ok(Some(_)) = started else {
            // Only a session this call started is stopped here.
            // Its session only: the task is not closed to keys. If the start
            // could not be stored the task stays queued and starts again
            // with its key; if it ended meanwhile (a cancel or revocation),
            // that end stops the task's proxy itself and closes it. Its
            // record is not kept: the session never served a call.
            if created {
                if t.starter.is_some() {
                    // A starter session may have been charged: its record
                    // is kept (stored with the task) and the marker stays,
                    // so the unit is never given back (12Q-A-03).
                    self.stop_mode2(task_id).await;
                } else {
                    self.inner.proxy.stop_session(task_id).await;
                }
            }
            return;
        };
        self.flush().await;
        self.submit_and_drive(task_id).await;
    }

    /// A start found the runtime warming up: one that stays so past
    /// [`super::Config::warm_up_limit`] is treated as down, and the task
    /// fails `runtime_unavailable` (#288); before that it stays `SUBMITTED`.
    async fn wait_out_warm_up(&self, task_id: &str) {
        let now = self.now();
        let ms = |d: std::time::Duration| i128::try_from(d.as_millis()).unwrap_or(i128::MAX);
        let between = |a: batonly_core::types::Timestamp, b: batonly_core::types::Timestamp| {
            i128::from(b.unix_millis()) - i128::from(a.unix_millis())
        };
        let since = {
            let mut warming = self.lock_warming();
            let w = warming
                .entry(task_id.to_owned())
                .or_insert(super::WarmUpWait {
                    since: now,
                    last: now,
                });
            // A long gap since the last check (the computer slept):
            // the warm-up is counted again from here.
            if between(w.last, now) > ms(self.inner.config.warm_up_gap) {
                w.since = now;
            }
            w.last = now;
            w.since
        };
        let limit = self.inner.config.warm_up_limit;
        if between(since, now) >= ms(limit) {
            self.lock_warming().remove(task_id);
            let detail = format!("B's agent was still warming up after {} s", limit.as_secs());
            let _ = self
                .fail_driven(
                    task_id,
                    TaskReason::RuntimeUnavailable,
                    true,
                    json!({ "detail": detail }),
                )
                .await;
            self.flush().await;
        }
    }

    /// A's answer to `INPUT_REQUIRED` (or B's approval of one) for the
    /// runtime, after the readiness check a new task's start runs (OC-06):
    /// it runs the runtime's lockdown and live checks when they are due. A
    /// lockdown refusal fails the task (`runtime_unavailable`,
    /// resubmittable) without sending the answer; a runtime that is only
    /// warming up or not reachable is left to the submission itself, as
    /// before.
    pub(super) async fn submit_answer_and_drive(&self, task_id: &str) {
        // Mode 3: the attempt's own gate and its check before the turn
        // (in `submit_and_drive`) stand in for the base runtime's checks.
        if self
            .inner
            .store
            .task(task_id)
            .ok()
            .flatten()
            .is_some_and(|t| t.mode == Mode::AHostsExecution)
        {
            self.submit_and_drive(task_id).await;
            return;
        }
        let readiness = self.inner.adapter.readiness().await;
        self.saw_readiness(&readiness);
        match readiness {
            Readiness::Ready { since } => self.set_ready_since(since),
            Readiness::Unavailable(why) if why.starts_with(crate::runtime::LOCKDOWN_PREFIX) => {
                batonly_core::elog!(
                    "batonly-connector: task {task_id}: the runtime is refused ({}); the answer is not sent and the task fails",
                    batonly_core::log::untrusted(&why)
                );
                let _ = self
                    .fail_driven(task_id, TaskReason::RuntimeUnavailable, true, json!({}))
                    .await;
                self.flush().await;
                return;
            }
            Readiness::WarmingUp | Readiness::Unavailable(_) => {}
        }
        self.submit_and_drive(task_id).await;
    }

    /// The second lock on a metered turn, in the one place a turn is sent
    /// for any record (so every caller, the first start, A's answer, B's
    /// approval of an answer, is held by it): the turn needs a session THIS
    /// process holds. After a restart there is none (such a task ends
    /// `interrupted` at the restart; this is the lock for a path that
    /// skipped it), and the profile's token names no task, so the turn's
    /// calls would be charged to whichever session runs, a starter one on
    /// B's key included (12Q-B-01). Checked on the record `submit_and_drive`
    /// just read, so a store read error sends nothing (12Q-A-17). Returns
    /// whether the turn is refused (the task then ends `interrupted`, unless the
    /// connector is already ending it: that end gives the reason).
    async fn turn_without_session_refused(&self, t: &TaskRecord) -> bool {
        if !self.on_shared_profile(t) || self.holds_session(t) {
            return false;
        }
        // A kill that has stopped the session and not yet committed its end
        // gives the task its own reason: the turn is refused, nothing else
        // is done (12Q-B-12).
        if self.is_ending(&t.task_id) {
            return true;
        }
        batonly_core::elog!(
            "batonly-connector: metered task {} has no session in this process; the turn is not sent and the task ends interrupted",
            t.task_id
        );
        let _ = self
            .interrupt_driven(
                &t.task_id,
                false,
                Some("B's connector restarted and could not resume this task"),
            )
            .await;
        true
    }

    /// Submit the task's latest message from A to the runtime and spawn its
    /// driver. The task must already be `WORKING` in the store.
    #[allow(clippy::too_many_lines)] // one arm per way a submit can end
    pub(super) async fn submit_and_drive(&self, task_id: &str) {
        let Ok(Some(t)) = self.inner.store.task(task_id) else {
            return;
        };
        // The one place a turn is sent for a starter record (see
        // [`Self::turn_without_session_refused`]).
        if self.turn_without_session_refused(&t).await {
            return;
        }
        let sub = match self.build_submission(&t).await {
            Ok(s) => s,
            Err((reason, resubmittable)) => {
                let _ = self
                    .fail_driven(task_id, reason, resubmittable, json!({}))
                    .await;
                self.flush().await;
                return;
            }
        };
        // Mode 3: before every turn, the host's check of the attempt (its
        // home, its shims, the gateway's port). A failed check ends the task.
        if t.mode == Mode::AHostsExecution && !self.mode3_turn_allowed(&t).await {
            return;
        }
        // And never through an adapter that could hand it to B's own
        // runtime: only the router sends a Mode 3 task to its attempt.
        if t.mode == Mode::AHostsExecution && !self.inner.adapter.routes_mode3() {
            batonly_core::elog!(
                "batonly-connector: task {task_id}: no Mode 3 router; the turn is not sent"
            );
            self.mode3_fail(
                task_id,
                "B's connector cannot run sandbox tasks",
                t.runtime.maybe_submitted(),
            )
            .await;
            return;
        }
        let key = self.inner.adapter.session_key(&sub);
        // The mark is taken before the checkpoint and kept until the handle
        // is stored (or the submit failed): a cancel that lands anywhere in
        // between finds the start in flight and waits for it
        // ([`Self::wait_submit`]) instead of reading a task with no handle.
        let submitting = self.mark(super::context_queue::MarkSet::Submitting, task_id);
        // Checkpoint before the runtime sees the message: from here on the
        // runtime may have it, with or without a session key.
        let marked = self.inner.store.update_task(task_id, |r| {
            // A Mode 3 turn is never sent once the connector is ending the
            // task (#802): a kill that claimed the end before this mark was
            // set may already have passed its runtime stop, and would report
            // a turn sent after it as stopped. One that claims it after
            // finds the mark and waits for this submit.
            if r.state.is_terminal() || (r.mode == Mode::AHostsExecution && self.is_ending(task_id))
            {
                return None;
            }
            r.runtime.session_key.clone_from(&key);
            r.runtime.submit_started = true;
            Some(Vec::new())
        });
        if !matches!(marked, Ok(Some(_))) {
            return;
        }
        self.log_turn_started(task_id, t.created_at);
        let submitted = self.inner.adapter.submit(sub).await;
        match submitted {
            Ok(h) => {
                let rec = self.inner.store.update_task(task_id, |r| {
                    r.runtime.handle = Some(h.clone());
                    if h.session_key.is_some() {
                        r.runtime.session_key.clone_from(&h.session_key);
                    }
                    Some(Vec::new())
                });
                // The handle is stored: a stop job waiting for this submit
                // reads it now.
                drop(submitting);
                match rec {
                    Ok(Some(r)) if !r.state.is_terminal() => self.spawn_driver(task_id, h),
                    // Canceled while submitting: stop what we just started.
                    _ => {
                        let _ = self.inner.adapter.cancel(&h).await;
                    }
                }
            }
            Err(AdapterError::SubmitOutcomeUnknown(why)) => {
                drop(submitting);
                batonly_core::elog!(
                    "batonly-connector: task {}: the runtime may be running it; its submit ended unconfirmed: {}",
                    batonly_core::log::untrusted(task_id),
                    batonly_core::log::untrusted(&why)
                );
                // The runtime may be running it: not a plain resendable
                // failure. The detail says so, not "restarted", and does not
                // echo the runtime's own error text to A. Boxed: this path
                // is rare and the future large.
                let _ = Box::pin(self.interrupt_driven(
                    task_id,
                    true,
                    Some("B's connector could not confirm whether the agent started this task"),
                ))
                .await;
                self.flush().await;
            }
            Err(AdapterError::Stopped) => {
                drop(submitting);
                // The task ended (canceled, a cap) during the file turns:
                // A's message was never sent and the end is recorded. If
                // the live check said "ended" only because the store could
                // not be read, the task is still open with no driver: fail
                // it, resubmittable (nothing of it ran but file turns).
                let open = self
                    .inner
                    .store
                    .task(task_id)
                    .map_or(true, |t| t.is_some_and(|t| !t.state.is_terminal()));
                if open {
                    let _ = Box::pin(self.fail_driven(
                        task_id,
                        TaskReason::RuntimeError,
                        true,
                        json!({"detail": "B's connector could not confirm the task was still running while sending its files"}),
                    ))
                    .await;
                }
                self.flush().await;
            }
            Err(AdapterError::FileRefused(why)) => {
                drop(submitting);
                // Sending it again would fail the same way.
                // Boxed: this path is rare and the future large.
                let detail = format!("B's agent cannot take the files: {why}");
                let _ = Box::pin(self.fail_driven(
                    task_id,
                    TaskReason::RuntimeError,
                    false,
                    json!({"detail": detail}),
                ))
                .await;
                self.flush().await;
            }
            Err(e) => {
                drop(submitting);
                let _ = self
                    .fail_driven(task_id, error_reason(&e), true, json!({}))
                    .await;
                self.flush().await;
            }
        }
    }

    /// Whether change `t` (Version 2 or later of a card) would start in a
    /// runtime conversation that does not hold its card's piece: it is
    /// marked `context_restarted` (the friend's copy was reset, B's approval
    /// boundary, a context left for good), or the card's latest earlier
    /// task that reached the runtime ran in another runtime context (an
    /// earlier change moved A's context and was taken back before it ran).
    /// A card none of whose earlier tasks reached the runtime has no piece
    /// to change either (Version 1 failed before the agent saw it): that
    /// is a change to nothing too. A store error is a fault, resubmittable.
    fn change_lost_its_conversation(&self, t: &TaskRecord) -> Result<bool, (TaskReason, bool)> {
        let (Some(card), Some(version)) = (t.card_id.as_deref(), t.version) else {
            return Ok(false);
        };
        if version < 2 {
            return Ok(false);
        }
        if t.context_restarted {
            return Ok(true);
        }
        let earlier = self
            .inner
            .store
            .list_tasks(
                &t.requester,
                Some(&t.context_id),
                None,
                super::inbound::CARD_CONTEXT_TASKS,
            )
            .map_err(|_| (TaskReason::RuntimeError, true))?
            .into_iter()
            .filter(|u| {
                u.task_id != t.task_id
                    && (u.card_id.as_deref() == Some(card) || u.task_id == card)
                    && u.grant_id == t.grant_id
                    && u.agent_id == t.agent_id
                    && u.created_at <= t.created_at
                    && u.runtime.maybe_submitted()
                    && !u.runtime.context_id.is_empty()
            })
            .max_by(|a, b| (a.created_at, a.admission_seq).cmp(&(b.created_at, b.admission_seq)));
        Ok(earlier.is_none_or(|u| u.runtime.context_id != t.runtime.context_id))
    }

    /// The submission for the task's latest message, or the failure reason
    /// and whether it is resubmittable.
    async fn build_submission(
        &self,
        t: &TaskRecord,
    ) -> Result<RuntimeSubmission, (TaskReason, bool)> {
        // C21: a change runs in its card's conversation, so the agent still
        // has the piece. One that would start without it would ask for a
        // change to nothing: it ends before the agent sees anything, and
        // the page offers to pass the card again (card.md § Versions of a
        // piece).
        if self.change_lost_its_conversation(t)? {
            return Err((TaskReason::CardGone, false));
        }
        let last = t.messages.last().ok_or((TaskReason::RuntimeError, false))?;
        let (mut message, files) = rebuild_for_runtime(last, &t.runtime.context_id, new_id())
            .map_err(|_| (TaskReason::RuntimeError, false))?;
        // C18, rule 8 again at the start (after a wait, after the owner's
        // approval): a card whose file switch went off meanwhile ends the
        // task before the agent sees anything.
        if t.card_id.is_some() && !files.is_empty() {
            let offer = self.offer_now(&t.agent_id);
            // Only a card whose file switch is on now takes it: a record
            // that is gone or can't be read keeps the file out.
            let files_on = t
                .skill_id
                .as_deref()
                .and_then(|s| offer.card_list().get(s).map(|c| c.files))
                .unwrap_or(false);
            if !files_on {
                return Err((TaskReason::CardFileNotAllowed, false));
            }
        }
        // #427: the skill A chose, as a connector-written line before A's
        // text (the runtime gets no task metadata).
        if let Some(line) = t
            .skill_id
            .as_deref()
            .and_then(crate::passthrough::chosen_skill_line)
        {
            message.parts.insert(0, batonly_core::a2a::Part::text(line));
        }
        if message.inline_bytes() > self.inner.adapter.capabilities().max_inline_text_bytes {
            // The runtime would cut it silently (OpenClaw at 64 KiB).
            return Err((TaskReason::RuntimeError, false));
        }
        let limits = self.start_file_limits(t, &files)?;
        let mut runtime_files = Vec::with_capacity(files.len());
        for f in files {
            // Admission already checked size and type against the card;
            // check again before downloading anything (a task admitted under
            // other limits, before a restart).
            let ok = limits.as_ref().is_some_and(|l| {
                f.blob.size <= l.max_file_bytes
                    && crate::runtime::media_type_accepted(
                        f.media_type
                            .as_deref()
                            .unwrap_or("application/octet-stream"),
                        &l.media_types,
                    )
            });
            if !ok {
                return Err((TaskReason::RuntimeError, false));
            }
            let bytes = self
                .inner
                .blobs
                .get(&f.blob)
                .await
                .map_err(|_| (TaskReason::RuntimeError, true))?;
            // The adapters put UTF-8 files into the model's text, which B
            // never sees: refuse tag characters there as in the message
            // (#152). Other encodings are never inlined.
            if std::str::from_utf8(&bytes).is_ok_and(|s| s.chars().any(batonly_core::text::is_tag))
            {
                return Err((TaskReason::InputHiddenText, false));
            }
            runtime_files.push(RuntimeFile {
                filename: f.filename,
                media_type: f.media_type,
                bytes: Arc::from(bytes),
            });
        }
        Ok(RuntimeSubmission {
            task_id: t.task_id.clone(),
            agent_id: t.agent_id.clone(),
            peer: t.requester.clone(),
            mode: t.mode,
            runtime_context_id: t.runtime.context_id.clone(),
            message,
            files: runtime_files,
            accepted_output_modes: t.accepted_output_modes.clone(),
            still_live: {
                // Weak: the adapter may keep the submission, and must not
                // keep the orchestrator (its stores, its audit locks) alive.
                let me = Arc::downgrade(&self.inner);
                let id = t.task_id.clone();
                crate::runtime::LiveCheck::new(move || {
                    me.upgrade().is_some_and(|inner| {
                        inner
                            .store
                            .task(&id)
                            .ok()
                            .flatten()
                            .is_some_and(|t| !t.state.is_terminal())
                    })
                })
            },
            continues: if t.messages.len() > 1 {
                t.runtime.handle.clone()
            } else {
                None
            },
        })
    }

    /// The file limits a task's files are checked against at its start: a
    /// card's own (C25, N22: checked by the connector again before the agent
    /// sees it), with the files' total against them.
    fn start_file_limits(
        &self,
        t: &TaskRecord,
        files: &[crate::store::Attachment],
    ) -> Result<Option<crate::runtime::FileLimits>, (TaskReason, bool)> {
        let limits = if t.card_id.is_some() {
            self.file_limits().map(crate::cards::card_file_limits)
        } else {
            self.file_limits()
        };
        let total = files
            .iter()
            .fold(0u64, |n, f| n.saturating_add(f.blob.size));
        if limits
            .as_ref()
            .and_then(|l| l.max_total_bytes)
            .is_some_and(|max| total > max)
        {
            return Err((TaskReason::RuntimeError, false));
        }
        Ok(limits)
    }

    pub(super) fn spawn_driver(&self, task_id: &str, handle: RuntimeHandle) {
        let me = self.clone();
        let id = task_id.to_owned();
        let generation = self
            .inner
            .next_driver
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut drivers = self.lock_drivers();
        if let Some((_, old)) = drivers.remove(task_id) {
            // A driver may hand over to a new one (reattach); it then
            // returns by itself and must not be aborted mid-commit.
            if tokio::task::try_id() != Some(old.id()) {
                old.abort();
            }
        }
        let h = tokio::spawn(async move {
            me.drive(&id, &handle).await;
            {
                let mut d = me.lock_drivers();
                if d.get(&id).is_some_and(|(g, _)| *g == generation) {
                    d.remove(&id);
                }
            }
            me.start_next_in_context(&id);
        });
        drivers.insert(task_id.to_owned(), (generation, h));
    }

    /// Follow one runtime task by stream, falling back to polling, until a
    /// final state or until the A-facing task ends.
    async fn drive(&self, task_id: &str, handle: &RuntimeHandle) {
        let caps = self.inner.adapter.capabilities();
        if caps.streaming
            && let Ok(Some(mut rx)) = self.inner.adapter.subscribe(handle).await
        {
            while let Some(u) = rx.recv().await {
                if self.on_update(task_id, handle, u).await == Flow::Stop {
                    return;
                }
            }
            // The stream ended without a final state: poll from here.
        }
        let mut errors = 0u32;
        loop {
            tokio::time::sleep(caps.poll_interval).await;
            match self.inner.adapter.status(handle).await {
                Ok(u) => {
                    errors = 0;
                    if self.on_update(task_id, handle, u).await == Flow::Stop {
                        return;
                    }
                }
                Err(AdapterError::NotFound) => {
                    let u = RuntimeUpdate::state(RuntimeState::NotFound);
                    if self.on_update(task_id, handle, u).await == Flow::Stop {
                        return;
                    }
                }
                Err(AdapterError::RateLimited) => {
                    tokio::time::sleep(caps.poll_interval * 4).await;
                }
                Err(e) => {
                    errors += 1;
                    if errors >= self.inner.config.max_poll_errors {
                        let _ = self
                            .fail_driven(task_id, error_reason(&e), true, json!({}))
                            .await;
                        self.flush().await;
                        return;
                    }
                }
            }
        }
    }

    /// Map one runtime observation onto the A-facing task.
    pub(super) async fn on_update(
        &self,
        task_id: &str,
        handle: &RuntimeHandle,
        u: RuntimeUpdate,
    ) -> Flow {
        let Ok(Some(t)) = self.inner.store.task(task_id) else {
            return Flow::Stop;
        };
        if t.state.is_terminal() {
            // Canceled or ended meanwhile: discard runtime output.
            self.forget_turn(task_id);
            return Flow::Stop;
        }
        if t.runtime.handle.as_ref() != Some(handle) {
            // A newer runtime task replaced this one.
            return Flow::Stop;
        }
        self.log_agent_answered(task_id, u.state);
        let flow = match u.state {
            RuntimeState::Submitted | RuntimeState::Working => self.on_working(&t, &u).await,
            RuntimeState::AuthRequired => {
                self.on_runtime_approval(&t, u.message.as_ref());
                Flow::Continue
            }
            RuntimeState::InputRequired => {
                self.on_input_required(&t, u).await;
                Flow::Stop
            }
            RuntimeState::Completed => {
                self.on_completed(&t, u).await;
                Flow::Stop
            }
            RuntimeState::Failed(RuntimeFailure::Interrupted(why)) => {
                // The runtime did not run the turn (Hermes's paused or
                // deferred notice): an interruption, in its words.
                let _ = self
                    .interrupt_driven(task_id, why.runtime_may_continue(), Some(why.detail()))
                    .await;
                Flow::Stop
            }
            RuntimeState::Failed(f) => {
                // What the adapter's stop of a refused turn achieved
                // (OC-06): carried into the task's end, so a turn that may
                // still run holds its context and the next metered session.
                let stopped = match f {
                    RuntimeFailure::Refused {
                        runtime_may_continue,
                    } => Some(crate::runtime::CancelOutcome {
                        runtime_stopped: !runtime_may_continue,
                        runtime_may_continue,
                    }),
                    _ => None,
                };
                // A turn that failed on the proxy's 403 failed because of
                // the cap: that reason, not a resubmittable runtime error.
                if self.metered(&t)
                    && let Some(reason) = self.fail_mode2(task_id).await
                {
                    match stopped {
                        Some(o) => self.kill_finished_with(task_id, reason, o).await,
                        None => self.kill_finished(task_id, reason).await,
                    }
                } else {
                    let r = failure_reason(f);
                    let extra = stopped.map_or_else(|| json!({}), super::control::outcome_fields);
                    let action = if f == RuntimeFailure::BoxProbeFailed {
                        FailureAction::BoxProbeFailed
                    } else {
                        FailureAction::None
                    };
                    let _ = self.fail_core(task_id, r, true, extra, action, true).await;
                }
                Flow::Stop
            }
            RuntimeState::Rejected => {
                // The runtime refused what admission accepted; resending the
                // same input would be refused again.
                let _ = self
                    .fail_driven(task_id, TaskReason::RuntimeError, false, json!({}))
                    .await;
                Flow::Stop
            }
            RuntimeState::Canceled => {
                // Nobody asked (the store is not terminal): Hermes reports
                // CANCELED on a graceful shutdown, whose drain may leave the
                // turn to be continued by the next gateway process (#214).
                // Interrupted, with what the adapter can tell about the turn.
                let may_continue = match self.inner.adapter.after_unrequested_cancel(handle).await {
                    Ok(SessionRecovery::Following(h)) => {
                        self.reattach(task_id, h);
                        self.flush().await;
                        return Flow::Stop;
                    }
                    Ok(SessionRecovery::NotRunning) => false,
                    _ => true,
                };
                let _ = self.interrupt_driven(task_id, may_continue, None).await;
                Flow::Stop
            }
            RuntimeState::NotFound => {
                // The runtime restarted under us and forgot the task.
                let may_continue = match &t.runtime.session_key {
                    Some(k) => match self.inner.adapter.follow_task(k, Some(handle)).await {
                        Ok(SessionRecovery::Following(h)) => {
                            self.reattach(task_id, h);
                            self.flush().await;
                            return Flow::Stop;
                        }
                        Ok(SessionRecovery::NotRunning) => false,
                        _ => true,
                    },
                    None => self.inner.adapter.capabilities().may_resume_after_restart,
                };
                let _ = self.interrupt_driven(task_id, may_continue, None).await;
                Flow::Stop
            }
        };
        self.flush().await;
        flow
    }

    async fn on_working(&self, t: &TaskRecord, u: &RuntimeUpdate) -> Flow {
        if t.state == TaskState::AuthRequired && t.mid_task_approval {
            // The runtime moved on by itself.
            let _ = self.transition(&t.task_id, |t| {
                (t.state == TaskState::AuthRequired).then(|| {
                    t.mid_task_approval = false;
                    t.approval_deadline = None;
                    t.runtime_request = None;
                    Transition::new(TaskState::Working, json!({}), None)
                })
            });
        }
        if !u.artifacts.is_empty() {
            let partial = sanitize_artifacts(&u.artifacts);
            // Partial content is delivered content too (G2): in a copy it
            // is stored only while the copy still serves, in the same
            // transaction as the check.
            let gate = self.delivery_gate(t);
            let stored = self.inner.store.update_task_checked(
                &t.task_id,
                String::new,
                |tx, r| gate.as_ref().is_none_or(|g| g.may_deliver_in(tx, r)),
                |r| {
                    (r.partial_artifacts != partial).then(|| {
                        r.partial_artifacts = partial;
                        (Vec::new(), false)
                    })
                },
            );
            if matches!(stored, Ok(crate::store::Checked::Refused) | Err(_)) && gate.is_some() {
                // Refused (or a store error: fail closed). The copy no
                // longer serves: the task ends without it.
                self.refuse_delivery(t, "partial result").await;
                return Flow::Stop;
            }
        }
        Flow::Continue
    }

    fn on_runtime_approval(&self, t: &TaskRecord, request: Option<&batonly_core::a2a::Message>) {
        if t.state != TaskState::Working {
            return;
        }
        // What the runtime asks B, shown to B with the task.
        let request = request.map(|m| sanitize_message(m, new_id()));
        let deadline = self
            .inner
            .store
            .grant(&t.grant_id)
            .ok()
            .flatten()
            .map(|g| self.approval_deadline(t, g.timeouts.approval_s));
        let _ = self.transition(&t.task_id, |r| {
            (r.state == TaskState::Working).then(|| {
                r.mid_task_approval = true;
                r.approval_deadline = deadline;
                r.runtime_request = request;
                Transition::new(
                    TaskState::AuthRequired,
                    json!({
                        "reason": TaskReason::AwaitingProviderApproval,
                        "waiting_on": "provider",
                    }),
                    Some("Waiting for B to approve an action"),
                )
            })
        });
    }

    async fn on_input_required(&self, t: &TaskRecord, u: RuntimeUpdate) {
        // A copy that stopped serving asks no question (G2): checked before
        // anything is uploaded for it, and again in the commit below.
        if !self.may_deliver(t) {
            self.refuse_delivery(t, "question").await;
            return;
        }
        let mut question = u.message.map_or_else(
            || batonly_core::a2a::Message::agent_text(new_id(), "B's agent needs more input"),
            |m| sanitize_message(&m, new_id()),
        );
        // As asked, before long content moves to blobs for A: shown to B
        // with an answer that waits for approval.
        let asked = question.clone();
        let mut blobs = limit_message(
            &mut question,
            self.inner.config.inline_result_limit,
            &ForReader::new(Arc::clone(&self.inner.blobs), t.requester.clone()),
        )
        .await
        .unwrap_or_default();
        // The question must fit one envelope as its status event and as
        // A's `GetTask` (connector-NEW-2).
        let (_, gone) = fit_message(&mut question, MAX_RESULT_JSON_BYTES);
        for b in &gone {
            if blobs.contains(b) {
                blobs.retain(|u| u != b);
                let _ = self.inner.blobs.delete(b).await;
            }
        }
        let now = self.now();
        let gate = self.delivery_gate(t);
        let stored = self.transition_checked(&t.task_id, false, gate.as_ref(), |r| {
            // A mid-task wait the runtime left for this question is over
            // (connector-NEW-1): A's answer must not inherit it.
            if r.mid_task_approval {
                r.mid_task_approval = false;
                r.approval_deadline = None;
            }
            r.runtime_request = None;
            r.input_since = Some(now);
            r.agent_question = Some(asked);
            r.result_blobs.extend(blobs.iter().cloned());
            let mut tr = Transition::new(
                TaskState::InputRequired,
                json!({
                    "reason": TaskReason::AwaitingRequesterInput,
                    "waiting_on": "requester",
                }),
                None,
            );
            tr.message = Some(question);
            Some(tr)
        });
        if matches!(stored, Ok(crate::store::Checked::Refused) | Err(_)) && gate.is_some() {
            // The copy stopped serving in between (or the store could not
            // be read): the question is dropped, with its blobs.
            for b in &blobs {
                let _ = self.inner.blobs.delete(b).await;
            }
            self.refuse_delivery(t, "question").await;
        }
    }

    /// Make a result fit one envelope, as the final task event and as the
    /// answer to A's `GetTask` (connector-NEW-2): parts over the limit are
    /// left out (their blobs deleted), and with `left_out` parts already
    /// left out by [`bound_artifacts`], a last note says how many
    /// ([`fit_result`]).
    async fn fit_to_envelope(
        &self,
        task_id: &str,
        artifacts: &mut Vec<batonly_core::a2a::Artifact>,
        uploaded: &mut Vec<crate::blob::BlobRef>,
        left_out: usize,
    ) {
        let (dropped, gone) = fit_result(artifacts, left_out);
        for b in &gone {
            if uploaded.contains(b) {
                uploaded.retain(|u| u != b);
                let _ = self.inner.blobs.delete(b).await;
            }
        }
        if left_out + dropped > 0 {
            batonly_core::elog!(
                "batonly-connector: task {task_id}: {} part(s) of the result were left out (larger than one message)",
                left_out + dropped
            );
        }
    }

    #[allow(clippy::too_many_lines)] // one result's path, step by step
    async fn on_completed(&self, t: &TaskRecord, u: RuntimeUpdate) {
        // Mode 2 (and metered Mode 1): the proxy stops first, before the
        // release is queued and as soon as the runtime is seen done (only a
        // refusal before this point fails the task). A cap or key reason
        // the proxy ended the task with wins over the agent's answer.
        if self.metered(t)
            && let Some(reason) = self.complete_mode2(&t.task_id).await
        {
            self.kill_finished(&t.task_id, reason).await;
            return;
        }
        let now = self.now();
        let warm_up = self
            .ready_since()
            .is_some_and(|s| now < s.plus_seconds(self.inner.config.runtime_not_ready_window_s));
        let has_content = u.artifacts.iter().any(|a| !a.parts.is_empty());
        if !has_content && warm_up {
            let failed = self
                .fail_core(
                    &t.task_id,
                    TaskReason::RuntimeNotReady,
                    true,
                    json!({}),
                    FailureAction::InterruptHook,
                    true,
                )
                .await;
            if let Ok(Some(rec)) = failed {
                self.run_interrupt_hook(&rec).await;
            }
            self.flush().await;
            return;
        }
        // A copy that stopped serving delivers nothing (G2): checked before
        // anything is uploaded for it, and again in the commit below.
        if !self.may_deliver(t) {
            self.refuse_delivery(t, "result").await;
            return;
        }
        let (mut artifacts, left_out) = bound_artifacts(&u.artifacts);
        let Ok(mut uploaded) = limit_inline(
            &mut artifacts,
            self.inner.config.inline_result_limit,
            &ForReader::new(Arc::clone(&self.inner.blobs), t.requester.clone()),
        )
        .await
        else {
            let _ = self
                .fail_driven(
                    &t.task_id,
                    TaskReason::RuntimeError,
                    true,
                    json!({ "detail": "the result could not be stored" }),
                )
                .await;
            return;
        };
        self.fit_to_envelope(&t.task_id, &mut artifacts, &mut uploaded, left_out)
            .await;
        let gate = self.delivery_gate(t);
        let stored = self.inner.store.update_task_checked(
            &t.task_id,
            String::new,
            |tx, r| gate.as_ref().is_none_or(|g| g.may_deliver_in(tx, r)),
            |r| {
                if r.state.is_terminal() {
                    return None;
                }
                r.artifacts = artifacts;
                r.partial_artifacts.clear();
                r.result_blobs.extend(uploaded.iter().cloned());
                r.state = TaskState::Completed;
                r.status_at = now;
                r.updated_at = now;
                r.terminal_at = Some(now);
                r.status_message = None;
                // Its web-page count finishes; a card says how many pages
                // its agent read (C73).
                self.note_lookup_end(r, TaskState::Completed, &mut serde_json::Map::new());
                r.meta = Self::current_meta(r, &serde_json::Map::new());
                let mut out: Vec<_> = r
                    .artifacts
                    .iter()
                    .map(|a| {
                        Self::message_to(
                            r,
                            Outbound::Event {
                                event: StreamResponse::ArtifactUpdate(TaskArtifactUpdateEvent {
                                    task_id: r.task_id.clone(),
                                    context_id: r.context_id.clone(),
                                    artifact: a.clone(),
                                    append: false,
                                    last_chunk: true,
                                    metadata: None,
                                }),
                            },
                        )
                    })
                    .collect();
                out.push(Self::message_to(
                    r,
                    Outbound::Event {
                        event: StreamResponse::Task(Self::to_task(r)),
                    },
                ));
                out.extend(Self::mode2_tail(r));
                Some((out, false))
            },
        );
        if !matches!(stored, Ok(crate::store::Checked::Updated(_))) {
            // Ended meanwhile, or refused: the uploaded blobs are not
            // referenced.
            for b in &uploaded {
                let _ = self.inner.blobs.delete(b).await;
            }
            if matches!(stored, Ok(crate::store::Checked::Refused) | Err(_)) && gate.is_some() {
                // The copy stopped serving between the check and the
                // commit: the result is not delivered.
                self.refuse_delivery(t, "result").await;
            }
        }
    }

    /// End a task `FAILED` with `reason`. A Mode 2 task's proxy is stopped
    /// first, so the key is dead before `credential.release` is queued.
    pub(super) async fn fail(
        &self,
        task_id: &str,
        reason: TaskReason,
        resubmittable: bool,
        extra: Value,
    ) -> Result<Option<TaskRecord>, crate::store::StoreError> {
        self.fail_interrupted(task_id, reason, resubmittable, extra, false)
            .await
    }

    /// [`Self::fail`] for the task's driver (#500): gives way, with nothing
    /// written, to an end the connector has claimed ([`Self::claim_end`]) and
    /// not yet committed. A driver aborted by that end can still be in its
    /// last poll, and its `Failed` (caused by the stop) would replace the
    /// end's reason (cancel, revoke, cap). `Ok(None)` when it gave way.
    pub(super) async fn fail_driven(
        &self,
        task_id: &str,
        reason: TaskReason,
        resubmittable: bool,
        extra: Value,
    ) -> Result<Option<TaskRecord>, crate::store::StoreError> {
        self.fail_core(
            task_id,
            reason,
            resubmittable,
            extra,
            FailureAction::None,
            true,
        )
        .await
    }

    /// [`Self::fail`]; `hook` marks the task for the
    /// [`super::InterruptHook`] in the same commit (when it is
    /// resubmittable), so the decision survives a crash before the hook ran.
    pub(super) async fn fail_interrupted(
        &self,
        task_id: &str,
        reason: TaskReason,
        resubmittable: bool,
        extra: Value,
        hook: bool,
    ) -> Result<Option<TaskRecord>, crate::store::StoreError> {
        let action = if hook {
            FailureAction::InterruptHook
        } else {
            FailureAction::None
        };
        self.fail_core(task_id, reason, resubmittable, extra, action, false)
            .await
    }

    /// The one commit of a `FAILED`. With `give_way` (a driver's), a claimed
    /// end wins: checked before the proxy is stopped and again inside the
    /// store update, after the last await.
    pub(super) async fn fail_core(
        &self,
        task_id: &str,
        reason: TaskReason,
        resubmittable: bool,
        extra: Value,
        action: FailureAction,
        give_way: bool,
    ) -> Result<Option<TaskRecord>, crate::store::StoreError> {
        if give_way && self.is_ending(task_id) {
            return Ok(None);
        }
        let detail = extra
            .get("detail")
            .and_then(Value::as_str)
            .map_or_else(|| failure_detail(reason).to_owned(), str::to_owned);
        let mut fields = super::obj(extra);
        fields.insert("reason".into(), json!(reason));
        fields.insert("resubmittable".into(), json!(resubmittable));
        self.stop_proxy_if_mode2(task_id).await;
        if matches!(
            reason,
            TaskReason::Interrupted | TaskReason::RuntimeNotReady | TaskReason::RuntimeRateLimited
        ) {
            self.trace_starter_end_to_input(task_id, reason);
        }
        // An interruption lost a turn: on a runtime where that blocks the
        // runtime context (Hermes), A's context moves to a fresh one in the
        // same commit as the FAILED.
        let lost_turn = reason == TaskReason::Interrupted;
        self.transition_rotating(task_id, lost_turn, |r| {
            // The claim holder's own stop covers the proxy, so the second
            // stop above is a harmless no-op (`stop_mode2` is idempotent).
            if give_way && self.is_ending(task_id) {
                return None;
            }
            // B never resubmits a Mode 3 task by itself (A decides).
            r.runtime.box_probe_failed = action == FailureAction::BoxProbeFailed;
            r.auto_resubmit_due = action == FailureAction::InterruptHook
                && resubmittable
                && r.mode != batonly_core::types::Mode::AHostsExecution;
            Some(Transition {
                state: TaskState::Failed,
                fields,
                detail: Some(detail),
                message: None,
            })
        })
    }

    /// Stop the task's proxy session, if its calls go through one (Mode 2,
    /// or Mode 1 through the Mode 1 proxy, #284).
    pub(super) async fn stop_proxy_if_mode2(&self, task_id: &str) {
        if let Ok(Some(t)) = self.inner.store.task(task_id)
            && self.metered(&t)
            && !t.state.is_terminal()
        {
            self.stop_mode2(task_id).await;
        }
    }

    /// Point a task at a runtime task found again after a restart and send
    /// `WORKING` with `reattached: true`.
    pub(super) fn reattach(&self, task_id: &str, h: RuntimeHandle) {
        let _ = self.inner.store.update_task(task_id, |r| {
            if r.state.is_terminal() {
                return None;
            }
            r.runtime.handle = Some(h.clone());
            if r.state == TaskState::AuthRequired && r.mid_task_approval {
                // Still waiting for B; the driver follows the runtime.
                return Some(Vec::new());
            }
            let tr = Transition::new(TaskState::Working, json!({ "reattached": true }), None);
            Some(self.apply(r, tr))
        });
        self.spawn_driver(task_id, h);
    }
}

#[cfg(test)]
mod desktop_lines_tests {
    use super::failure_detail;
    use crate::policy::APPROVAL_DENIED_DETAIL;
    use batonly_core::protocol::TaskReason;

    /// The desktop app tells B's note on an `approval_denied` from the
    /// connector's own text by these two exact strings
    /// (apps/desktop/src/lib/declineNote.ts `CONNECTOR_DECLINED_DETAIL` and
    /// `CONNECTOR_AGENT_FAILED_DETAIL`). If this test has to change, change
    /// declineNote.ts with it.
    #[test]
    fn declined_and_failed_details_match_the_desktop() {
        assert_eq!(APPROVAL_DENIED_DETAIL, "B declined the task");
        // A mid-task decline without a note takes the FAILED's default detail.
        assert_eq!(
            failure_detail(TaskReason::ApprovalDenied),
            "B's agent failed the task"
        );
        assert_eq!(
            failure_detail(TaskReason::RuntimeError),
            "B's agent failed the task"
        );
    }
}
