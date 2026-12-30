//! Per-requester copies in the task path (#425, 12c PR 6a; instances.md
//! § 5.2 rule 4b, § 6.1): the orchestrator asks a [`CopyGate`] (set by the
//! daemon for agents with `isolation = "per_requester"`) before a task of
//! such an agent starts. Agents the gate does not serve take the legacy
//! path, unchanged.
//!
//! - **Admission** (after rule 1): the policy hook (`PolicyBound::
//!   check_task`), and A's `context_id` refused when it holds a control
//!   character ([`reserved_context_id`]: the connector's own context keys
//!   start with one). Its length is bounded for every task (256 bytes,
//!   `check_echoed_sizes`). The task's runtime context is not minted at
//!   admission: it is minted in the copy, at the start
//!   ([`CopyGate::prepare`]).
//! - **Fail closed:** a task of a copy runs only in a runtime context its
//!   copy minted; one whose context was left (a lost turn, a turn never
//!   seen to end) gets a fresh one in the copy, never a legacy one.
//! - **Start** (rule 4b): the copy must be `ready` and its runtime able to
//!   run a turn now. Otherwise the task waits in `SUBMITTED` with
//!   `waiting_on` (`runtime_starting`, `runtime_busy`, `skill_update`) and
//!   `waiting_until` where known, told to A once per kind of wait; a
//!   `failed` copy fails it `runtime_unavailable` (resubmittable).
//! - **Contexts:** A's `context_id` resolves in the copy only
//!   (`InstanceManager::context`); `context_restarted` is set when the copy
//!   says the conversation starts over.

use async_trait::async_trait;
use batonly_core::grant::Grant;
use batonly_core::protocol::TaskReason;
use batonly_core::types::{Mode, Timestamp};
use serde_json::json;

use super::{Orchestrator, Transition};
use crate::instances::StoreTx;
use crate::store::TaskRecord;
use batonly_core::a2a::TaskState;

/// Whether A's `context_id` is one a per-requester agent refuses: any
/// control character. The connector keys its own contexts in a copy (a
/// task B approves) with a leading NUL, outside what A may send.
#[must_use]
pub fn reserved_context_id(context_id: &str) -> bool {
    context_id.chars().any(char::is_control)
}

/// What a task of a copy may do now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyStart {
    /// Run it in `runtime_context` (minted in the copy); `restarted` when
    /// the copy says A's conversation starts over (`context_restarted`).
    Go {
        /// The runtime context in the copy.
        runtime_context: String,
        /// The conversation starts over.
        restarted: bool,
    },
    /// Wait in `SUBMITTED` (rule 4b).
    Wait {
        /// `waiting_on`.
        waiting_on: &'static str,
        /// `waiting_until`, where known.
        until: Option<Timestamp>,
    },
    /// The copy can't serve: `FAILED`, `runtime_unavailable`, resubmittable.
    Fail {
        /// For B's log.
        detail: String,
    },
}

/// Whose metered turns hold a task's start (M2-06, instances.md § 4.10,
/// § 5.3): the model proxy has one session at a time **per profile**, and
/// a turn that outlives its task is charged to whichever session runs on
/// its profile, so only tasks on the same profile hold each other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldScope {
    /// The shared agent's profile: today's rule, every such task.
    Shared,
    /// This copy's profile: only the copy's own tasks.
    Copy(String),
    /// A copy's task whose copy can't be found (or a lookup failed): it
    /// holds, and is held by, every task. Fail closed.
    Unknown,
}

impl HoldScope {
    /// Whether tasks in the two scopes hold each other.
    #[must_use]
    pub fn meets(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Copy(a), Self::Copy(b)) => a == b,
            (Self::Shared, Self::Shared) | (Self::Unknown, _) | (_, Self::Unknown) => true,
            (Self::Shared, Self::Copy(_)) | (Self::Copy(_), Self::Shared) => false,
        }
    }
}

/// The daemon's per-requester copies, as the orchestrator sees them.
#[async_trait]
pub trait CopyGate: Send + Sync {
    /// Whether a task of `agent_id` in `mode` runs in a copy (a
    /// per-requester agent, Mode 1 or 2; Mode 3 never runs in a copy).
    fn serves(&self, agent_id: &str, mode: Mode) -> bool;

    /// The policy hook at admission, after rule 1 (instances.md § 11): a
    /// refusal maps to an existing task reason.
    ///
    /// # Errors
    ///
    /// The reason to reject the task with.
    fn check_task(
        &self,
        grant: &Grant,
        agent_id: &str,
        skill_id: Option<&str>,
        mode: Mode,
    ) -> Result<(), TaskReason>;

    /// Rule 4b before a start, and the task's runtime context in its copy.
    async fn prepare(&self, task: &TaskRecord) -> CopyStart;

    /// The orchestrator's tick: tasks that ended since are let go (the
    /// copy's proxy profile is disabled at its last open task).
    async fn reap(&self);

    /// The skills the requester's copy of `agent_id` carries for `grant`
    /// (#44), as recorded on the copy: `None` when the agent is not served
    /// with a copy per requester (or the copy cannot be read). Admission
    /// uses this set instead of the connector-wide loaded skills, so a
    /// skill a grant does not carry never refuses or reaches that friend.
    fn carried_skills(
        &self,
        grant: &Grant,
        agent_id: &str,
    ) -> Option<std::collections::BTreeSet<String>> {
        let _ = (grant, agent_id);
        None
    }

    /// Whether the copy record for `grant`'s requester could not be read:
    /// when true, an empty [`Self::carried_skills`] set means failure, not
    /// a copy that carries nothing, and admission refuses every named
    /// skill as `skill_unknown` (fail closed, never the loaded superset).
    fn carried_skills_unreadable(&self, grant: &Grant, agent_id: &str) -> bool {
        let _ = (grant, agent_id);
        false
    }

    /// Whether task `t`'s runtime context was minted in its requester's
    /// live copy (an empty one: no).
    fn owns_context(&self, t: &TaskRecord) -> bool;

    /// The runtime context `runtime_context` is left (a lost turn, a turn
    /// never seen to end): the next task of its A context gets a fresh one
    /// in the copy, and is told its conversation restarts.
    fn leave_context(&self, runtime_context: &str);

    /// Whose metered turns hold `t`'s start: its copy's own tasks for a
    /// task in a copy, every shared-profile task otherwise.
    fn hold_scope(&self, t: &TaskRecord) -> HoldScope {
        let _ = t;
        HoldScope::Shared
    }

    /// Whether task `t` (in a copy) may deliver content now: its copy is
    /// `ready`, its requester has no key rotation pending and still maps to
    /// the task's device, and the copy is the one that minted the task's
    /// runtime context. A store error is `false`. Read on its own
    /// transaction: an early check before something costly (a blob upload);
    /// the authoritative one is [`Self::may_deliver_in`].
    fn may_deliver(&self, t: &TaskRecord) -> bool {
        let _ = t;
        true
    }

    /// [`Self::may_deliver`], read **on the task store's own transaction**
    /// (12c PR 6a2 B1b, G2): the orchestrator calls it inside the task's
    /// write, so the check and the commit of a result are one atomic step
    /// against a suspend, hold or failure of the copy. The store's lock is
    /// not re-entrant: an implementation must read only through `tx`, never
    /// through the store (that would lock it against itself).
    ///
    /// **Required, no default** (D-03): a gate that overrode only
    /// [`Self::may_deliver`] would silently get no check at the commit, so
    /// the compiler asks every gate this question. A gate with no delivery
    /// rule says so with `true`.
    fn may_deliver_in(&self, tx: &StoreTx<'_, '_>, t: &TaskRecord) -> bool;

    /// The open, started tasks among `open` whose copy has failed (a copy that
    /// ended its grant has its own end for its tasks): they
    /// end `runtime_unavailable` with their proxy session stopped, so a
    /// copy marked `failed` mid-run takes its running turns down with it.
    fn stopped_tasks(&self, open: &[TaskRecord]) -> Vec<String> {
        let _ = open;
        Vec::new()
    }
}

impl Orchestrator {
    /// The copy gate, if the daemon set one.
    pub(super) fn copy_gate(&self) -> Option<std::sync::Arc<dyn CopyGate>> {
        self.inner
            .copies
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Whose metered turns hold `t`'s start (a task of a shared agent, or no
    /// copy gate: the shared profile's rule, as before copies).
    pub(super) fn hold_scope(&self, t: &TaskRecord) -> HoldScope {
        self.copy_gate()
            .map_or(HoldScope::Shared, |g| g.hold_scope(t))
    }

    /// Whether unsettled task `u` holds the start of `t`: `u` is metered on
    /// a profile (not a Mode 3 attempt's) and that profile is `t`'s. Tasks
    /// of one copy hold each other; shared agents' tasks keep exactly
    /// today's rule (all of them hold each other). `scope_of_t` is the
    /// scope of the task whose start is asked, computed once by the caller.
    pub(super) fn holds_start_of(&self, scope_of_t: &HoldScope, u: &TaskRecord) -> bool {
        self.on_shared_profile(u) && scope_of_t.meets(&self.hold_scope(u))
    }

    /// The gate that guards what task `t` delivers (G2): the copy gate, for
    /// a task that runs in a copy; none for every other task (a shared
    /// agent's tasks are never gated).
    ///
    /// A copy's task is one whose agent is served with copies **or** whose
    /// runtime context a copy minted ([`CopyGate::owns_context`]): the
    /// second keeps the gate on a task whose copy outlives today's setting
    /// (defence in depth for B1B-04: the start refuses a config with no
    /// `per_requester` agent over copies, and if that state ever arose the
    /// task's own context still decides, not the config).
    pub(super) fn delivery_gate(&self, t: &TaskRecord) -> Option<std::sync::Arc<dyn CopyGate>> {
        self.copy_gate()
            .filter(|g| g.serves(&t.agent_id, t.mode) || g.owns_context(t))
    }

    /// Whether `t` may deliver content now, before something costly (a blob
    /// upload): the early check. The commit is checked again inside its own
    /// transaction.
    pub(super) fn may_deliver(&self, t: &TaskRecord) -> bool {
        self.delivery_gate(t).is_none_or(|g| g.may_deliver(t))
    }

    /// A result (or partial result, or question) of a copy that stopped
    /// serving is not delivered: the turn and the model session are
    /// stopped, and the task ends `runtime_unavailable`, resubmittable, with
    /// the generic detail A gets for any stopped turn. The log says what was
    /// withheld, never its content.
    pub(super) async fn refuse_delivery(&self, t: &TaskRecord, what: &str) {
        batonly_core::elog!(
            "batonly-connector: task {}: its copy no longer serves; its {what} is not delivered and the task fails runtime_unavailable",
            t.task_id
        );
        let outcome = self.stop_everything(t).await;
        let _ = self
            .fail(
                &t.task_id,
                TaskReason::RuntimeUnavailable,
                true,
                super::control::outcome_fields(outcome),
            )
            .await;
        self.flush().await;
    }

    /// Whether a task of `agent_id` in `mode` runs in a copy.
    pub(super) fn copy_serves(&self, agent_id: &str, mode: Mode) -> bool {
        self.copy_gate().is_some_and(|g| g.serves(agent_id, mode))
    }

    /// After the context queue (#449) let `t` go: a copy's task runs only
    /// in a context its copy minted. A context that moved (a left one
    /// replaced) is minted again in the copy; one that reached the runtime
    /// in no copy fails the task, never runs elsewhere.
    pub(super) async fn recheck_copy_context(&self, t: TaskRecord) -> Option<TaskRecord> {
        let Some(gate) = self.copy_gate() else {
            return Some(t);
        };
        if !gate.serves(&t.agent_id, t.mode) || gate.owns_context(&t) {
            return Some(t);
        }
        if t.runtime.maybe_submitted() {
            let _ = self
                .fail(&t.task_id, TaskReason::RuntimeUnavailable, true, json!({}))
                .await;
            self.flush().await;
            return None;
        }
        let cleared = self.inner.store.update_task(&t.task_id, |r| {
            (r.state == TaskState::Submitted && !r.runtime.maybe_submitted()).then(|| {
                r.runtime.context_id.clear();
                Vec::new()
            })
        });
        let Ok(Some(t)) = cleared else {
            return None;
        };
        let t = self.prepare_copy_start(t).await?;
        gate.owns_context(&t).then_some(t)
    }

    /// Set the copy gate (the daemon, at start, before serving).
    pub fn set_copy_gate(&self, gate: std::sync::Arc<dyn CopyGate>) {
        *self
            .inner
            .copies
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(gate);
    }

    /// Rule 4b for a `SUBMITTED` task of a copy, before anything else of
    /// its start: `Some(t)` (with its runtime context set) when it may
    /// start now; `None` when it waits or failed.
    pub(super) async fn prepare_copy_start(&self, t: TaskRecord) -> Option<TaskRecord> {
        let Some(gate) = self.copy_gate() else {
            return Some(t);
        };
        if !gate.serves(&t.agent_id, t.mode) {
            return Some(t);
        }
        match gate.prepare(&t).await {
            CopyStart::Go {
                runtime_context,
                restarted,
            } => {
                self.forget_copy_wait(&t.task_id);
                if t.runtime.context_id == runtime_context && (!restarted || t.context_restarted) {
                    return Some(t);
                }
                let updated = self.inner.store.update_task(&t.task_id, |r| {
                    (r.state == TaskState::Submitted).then(|| {
                        r.runtime.context_id.clone_from(&runtime_context);
                        r.context_restarted |= restarted;
                        Vec::new()
                    })
                });
                match updated {
                    Ok(Some(r)) => Some(r),
                    _ => None,
                }
            }
            CopyStart::Wait { waiting_on, until } => {
                if self.note_copy_wait(&t.task_id, waiting_on) {
                    let detail = match waiting_on {
                        "runtime_busy" => "Waiting for a free place to run on B's computer",
                        "skill_update" => "Waiting for B's agent to update its skills",
                        _ => "Waiting for B's agent to start",
                    };
                    let mut fields = json!({ "waiting_on": waiting_on });
                    if let Some(u) = until {
                        fields["waiting_until"] = json!(u);
                    }
                    let _ = self.transition(&t.task_id, |r| {
                        (r.state == TaskState::Submitted)
                            .then(|| Transition::new(TaskState::Submitted, fields, Some(detail)))
                    });
                    self.flush().await;
                }
                None
            }
            CopyStart::Fail { detail } => {
                self.forget_copy_wait(&t.task_id);
                batonly_core::elog!(
                    "batonly-connector: task {}: its requester's copy can't serve it ({}); it fails runtime_unavailable",
                    t.task_id,
                    batonly_core::log::untrusted(&detail)
                );
                let _ = self
                    .fail(&t.task_id, TaskReason::RuntimeUnavailable, true, json!({}))
                    .await;
                self.flush().await;
                None
            }
        }
    }

    /// Record that `task_id` waits on `waiting_on`: `true` the first time
    /// for that kind of wait (A is told once, instances.md § 6.1).
    fn note_copy_wait(&self, task_id: &str, waiting_on: &'static str) -> bool {
        let mut w = self
            .inner
            .copy_waits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        w.insert(task_id.to_owned(), waiting_on) != Some(waiting_on)
    }

    fn forget_copy_wait(&self, task_id: &str) {
        self.inner
            .copy_waits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(task_id);
    }

    /// The tick's part for copies.
    pub(super) async fn tick_copies(&self) {
        if let Some(g) = self.copy_gate() {
            g.reap().await;
            // A copy that failed mid-run takes its running turns down with
            // it: each ends with its turn and model session stopped.
            if let Ok(open) = self.inner.store.open_tasks() {
                for id in g.stopped_tasks(&open) {
                    if let Some(t) = open.iter().find(|t| t.task_id == id) {
                        self.refuse_delivery(t, "work").await;
                    }
                }
            }
        }
        // Waits of tasks that are no longer queued are forgotten.
        let open: std::collections::HashSet<String> = self
            .inner
            .store
            .open_tasks()
            .map(|v| {
                v.into_iter()
                    .filter(|t| t.state == TaskState::Submitted)
                    .map(|t| t.task_id)
                    .collect()
            })
            .unwrap_or_default();
        self.inner
            .copy_waits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|id, _| open.contains(id));
    }
}
