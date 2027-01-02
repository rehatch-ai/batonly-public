//! The live daemon path for box tasks: the connector's commands and
//! [`DaemonHandle`](super::DaemonHandle) methods that start, list, inspect
//! usage and stop tasks all go through one [`BoxTaskControl`].
//!
//! The control layer is the only way the daemon admits a box task: it
//! enforces the server-side default policy (10 tasks per friend per UTC day
//! and 5 minutes per task), reserves the daily slot in durable history
//! before calling [`BoxTaskRun::run`], and records the final task record.
//! The runner is supplied by [`DaemonOptions::box_task_runner`] and is kept
//! inside the control loop; when no runner is configured every box task
//! command is refused with `box_task_unavailable` (fail closed). There is no
//! command or handle method that takes a `BoxTaskRun` or a policy from the
//! caller.
//!
//! Operations (all server-side, through `BoxTaskControl`):
//! - `box.task.start`: `{friend_id, task_id, timeout_ms?, attachments?}`;
//!   returns the terminal X5 [`TaskRecord`] after the task ends. Missing
//!   `timeout_ms` means the 5-minute maximum; `attachments` is a list of
//!   `{name, bytes_base64}` objects (standard base64).
//! - `box.task.history`: `{friend_id}`; returns the durable history newest
//!   first.
//! - `box.task.usage`: `{friend_id}`; returns today's UTC usage and limit.
//! - `box.task.stop`, `box.task.cancel`, `box.task.kill`:
//!   `{friend_id, task_id}`; route the graceful stop/cancel or forced kill
//!   through `BoxTaskControl` to the registered runner's process group.
//!
//! `box.task.start` is a dialog op (it may spend B's compute), slow and
//! deferred so the worker and command key are free while the task runs;
//! stop/cancel/kill are safety ops on the urgent lane; history and usage
//! are urgent reads. Public refusal messages carry stable codes and never
//! include filesystem paths or raw engine error text.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use batonly_sandbox::boxed::TaskControl;
use serde_json::{Value, json};

use super::{Shared, cmd_code, command_refusal};
use crate::box_task_control::{
    BoxTaskControl, DEFAULT_MAX_TASK_DURATION, DailyUsage, StopKind, StopOutcome, TaskControlError,
    TaskHistoryEntry, TaskPolicy, TaskRefusal,
};
use crate::clock::Clock;
use crate::daemon::box_task_run::{
    Attachment, BoxTaskRun, TaskRecord, TaskRequest, TaskRunner, TaskState,
};

/// Start one box task under the server-side policy.
pub const OP_START: &str = "box.task.start";
/// List a friend's durable task history, newest first.
pub const OP_HISTORY: &str = "box.task.history";
/// Today's UTC task usage for a friend.
pub const OP_USAGE: &str = "box.task.usage";
/// Gracefully stop a running task (same as [`OP_CANCEL`]).
pub const OP_STOP: &str = "box.task.stop";
/// Cancel a running task (same graceful stop as [`OP_STOP`]).
pub const OP_CANCEL: &str = "box.task.cancel";
/// Force-kill a running task's process group.
pub const OP_KILL: &str = "box.task.kill";

/// The refusal code when the daemon has no registered box task runner.
pub const CODE_UNAVAILABLE: &str = "box_task_unavailable";
/// The refusal code when the registered probe gate fails closed.
pub const CODE_PROBE_FAILED: &str = "box_task_probe_failed";

/// The small probe-gate hook the daemon calls around box tasks (the probe
/// implementation lives in its own module). `before_task` runs before every
/// admission reservation, so a failed probe runs nothing and uses no daily
/// slot; the implementation decides whether a cached pass is still fresh
/// (before the first task) or must re-probe after an agent update.
/// `agent_updated` is called when an installed agent changes and must fail
/// closed until a probe passes.
#[async_trait]
pub trait BoxTaskProbeGate: Send + Sync {
    /// Check before admitting a task. `Err` refuses the task fail-closed.
    async fn before_task(&self, request: &TaskRequest) -> Result<(), String>;

    /// Note that an installed agent changed and run/require the probe.
    /// `Err` leaves the gate refusing tasks until a later probe passes.
    async fn agent_updated(&self) -> Result<(), String>;
}

/// An error from the live box task path, with a stable code and a public
/// message that holds no paths or raw engine text.
#[derive(Debug)]
pub enum BoxTaskError {
    /// No box task runner is configured on this connector.
    Unavailable,
    /// The command body was missing a field or had a bad value.
    BadRequest(&'static str),
    /// The probe gate refused the operation (fail closed).
    ProbeFailed,
    /// The control layer refused or failed the operation.
    Control(TaskControlError),
}

impl BoxTaskError {
    /// The stable `snake_case` code for the command refusal.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Unavailable => CODE_UNAVAILABLE,
            Self::ProbeFailed => CODE_PROBE_FAILED,
            Self::BadRequest(_) => cmd_code::BAD_REQUEST,
            Self::Control(err) => err.code(),
        }
    }

    /// English for a person, containing no paths or raw engine error text.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::Unavailable => {
                "box task execution is not configured on this connector".to_owned()
            }
            Self::ProbeFailed => "the box task probe failed; refusing the task".to_owned(),
            Self::BadRequest(message) => (*message).to_owned(),
            Self::Control(err) => control_message(err),
        }
    }

    /// Data for the stable code: only the policy numbers are exposed.
    #[must_use]
    pub fn params(&self) -> Value {
        match self {
            Self::Control(TaskControlError::Refused(TaskRefusal::DailyLimitReached {
                day,
                limit,
                used,
            })) => json!({"day": day, "limit": limit, "used": used}),
            Self::Control(TaskControlError::Refused(TaskRefusal::TaskTimeLimitExceeded {
                requested_ms,
                max_ms,
            })) => json!({"requested_ms": requested_ms, "max_ms": max_ms}),
            _ => json!({}),
        }
    }

    /// The command-shaped refusal object.
    #[must_use]
    pub fn refusal(&self) -> Value {
        command_refusal(self.code(), self.message(), self.params())
    }
}

impl From<TaskControlError> for BoxTaskError {
    fn from(err: TaskControlError) -> Self {
        Self::Control(err)
    }
}

/// A safe public message for a control error (no filesystem paths, names or
/// runner text).
fn control_message(err: &TaskControlError) -> String {
    match err {
        TaskControlError::Refused(refusal) => refusal.to_string(),
        TaskControlError::InvalidName(_) => {
            "the friend id or task id is not a safe name".to_owned()
        }
        TaskControlError::UnsafePath(_) => {
            "an attachment name is not a safe relative path".to_owned()
        }
        TaskControlError::DuplicateAttachment(_) => "an attachment name is given twice".to_owned(),
        TaskControlError::LimitExceeded(_) => "a box task storage limit was exceeded".to_owned(),
        TaskControlError::TaskExists(_) => "a task with this id already exists".to_owned(),
        TaskControlError::TaskAlreadyRunning(_) => "the task is already running".to_owned(),
        TaskControlError::TaskNotRunning(_) => {
            "the task is not running (unknown or already finished)".to_owned()
        }
        TaskControlError::Runner(_) => "the box task runner failed".to_owned(),
        TaskControlError::Record(_) => {
            "the box task record could not be read or written".to_owned()
        }
        TaskControlError::CorruptHistory(_) => {
            "the box task history is invalid; refusing rather than resetting the day".to_owned()
        }
        TaskControlError::HistoryLocked => {
            "the box task history is busy with another writer".to_owned()
        }
        TaskControlError::HistoryLock(_) => {
            "the box task history lock could not be opened".to_owned()
        }
        TaskControlError::Io(_) => "a box task file operation failed".to_owned(),
    }
}

/// The daemon's single box task service: policy, history and stop control
/// over the registered task runner.
#[derive(Clone)]
pub struct BoxTasks {
    control: BoxTaskControl,
    probe_gate: Option<Arc<dyn BoxTaskProbeGate>>,
}

impl BoxTasks {
    /// Build a service over `task_run`, with `clock` and `policy`.
    #[must_use]
    pub fn new(
        state_dir: impl Into<PathBuf>,
        task_run: BoxTaskRun,
        clock: Arc<dyn Clock>,
        policy: TaskPolicy,
    ) -> Self {
        Self {
            control: BoxTaskControl::with_clock_and_policy(state_dir, task_run, clock, policy),
            probe_gate: None,
        }
    }

    /// Build the live daemon service from the registered runner, with the
    /// default policy (10 tasks per friend per UTC day, 5 minutes per task).
    /// The run tree lives under `state_dir/run`; history under
    /// `state_dir/task-history`.
    #[must_use]
    pub fn from_runner(
        state_dir: impl Into<PathBuf>,
        runner: Arc<dyn TaskRunner>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let state_dir = state_dir.into();
        let task_run = BoxTaskRun::new(state_dir.join("run"), runner);
        Self::new(state_dir, task_run, clock, TaskPolicy::default())
    }

    /// Attach the probe gate (before first task and after agent updates).
    /// Without a gate there is no probe check; with one, any probe failure
    /// refuses admission fail-closed before a daily slot is reserved.
    #[must_use]
    pub fn with_probe_gate(mut self, gate: Arc<dyn BoxTaskProbeGate>) -> Self {
        self.probe_gate = Some(gate);
        self
    }

    /// Tell the probe gate an installed agent changed; fail closed if its
    /// probe fails.
    ///
    /// # Errors
    ///
    /// [`BoxTaskError::ProbeFailed`] when the gate refuses.
    pub async fn agent_updated(&self) -> Result<(), BoxTaskError> {
        if let Some(gate) = &self.probe_gate {
            gate.agent_updated()
                .await
                .map_err(|_| BoxTaskError::ProbeFailed)?;
        }
        Ok(())
    }

    /// The active policy.
    #[must_use]
    pub fn policy(&self) -> TaskPolicy {
        self.control.policy()
    }

    /// Admit and run one task through the control layer.
    ///
    /// # Errors
    ///
    /// The policy refused it, an id/path/storage limit was refused, or
    /// history/record I/O failed.
    pub async fn start(&self, request: TaskRequest) -> Result<TaskRecord, BoxTaskError> {
        self.start_controlled(request, TaskControl::new()).await
    }

    pub(crate) async fn start_controlled(
        &self,
        request: TaskRequest,
        control: TaskControl,
    ) -> Result<TaskRecord, BoxTaskError> {
        // Let any in-flight diagnostic finish its own cleanup. A stopped card
        // never advances from the probe to daily reservation or file staging.
        let admission = if let Some(gate) = &self.probe_gate
            && control.requested().is_none()
        {
            gate.before_task(&request).await
        } else {
            Ok(())
        };
        if control.requested().is_some() {
            return Ok(TaskRecord {
                friend_id: request.friend_id,
                task_id: request.task_id,
                state: TaskState::Stopped,
                input_files: Vec::new(),
                result_files: Vec::new(),
                exit_code: None,
                error: None,
                error_code: None,
            });
        }
        admission.map_err(|_| BoxTaskError::ProbeFailed)?;
        self.control
            .run_controlled(request, control)
            .await
            .map_err(BoxTaskError::Control)
    }

    /// Read one stored result file of a finished task by its safe relative
    /// path.
    ///
    /// # Errors
    ///
    /// The task service is unavailable, an id or path is unsafe, or the file
    /// cannot be read.
    pub fn read_result_file(
        &self,
        friend_id: &str,
        task_id: &str,
        relative: &str,
    ) -> Result<Vec<u8>, BoxTaskError> {
        self.control
            .read_result_file(friend_id, task_id, relative)
            .map_err(BoxTaskError::Control)
    }

    /// Erase every box task artifact of a friend: durable history, task
    /// records, results and work folders. An active task is stopped and
    /// waited for before anything is removed.
    ///
    /// # Errors
    ///
    /// The id is unsafe, another running task service still has a live task
    /// for the friend, or removing the data fails.
    pub async fn erase_friend(&self, friend_id: &str) -> Result<(), BoxTaskError> {
        self.control
            .erase_friend(friend_id)
            .await
            .map_err(BoxTaskError::Control)
    }

    /// List a friend's history newest first.
    ///
    /// # Errors
    ///
    /// The id is unsafe or the history is corrupt/unreadable.
    pub fn history(&self, friend_id: &str) -> Result<Vec<TaskHistoryEntry>, BoxTaskError> {
        self.control
            .history(friend_id)
            .map_err(BoxTaskError::Control)
    }

    /// Today's UTC usage for a friend.
    ///
    /// # Errors
    ///
    /// The id is unsafe or the history is corrupt/unreadable.
    pub fn usage(&self, friend_id: &str) -> Result<DailyUsage, BoxTaskError> {
        self.control
            .daily_usage(friend_id)
            .map_err(BoxTaskError::Control)
    }

    /// Route a stop or kill through the control layer to the registered
    /// runner.
    ///
    /// # Errors
    ///
    /// An id is unsafe, the task is not running, or the control layer
    /// failed.
    pub fn stop_with(
        &self,
        friend_id: &str,
        task_id: &str,
        kind: StopKind,
    ) -> Result<StopOutcome, BoxTaskError> {
        self.control
            .stop_with(friend_id, task_id, kind)
            .map_err(BoxTaskError::Control)
    }
}

fn required_text<'a>(
    body: &'a Value,
    member: &str,
    missing: &'static str,
) -> Result<&'a str, BoxTaskError> {
    body.get(member)
        .and_then(Value::as_str)
        .ok_or(BoxTaskError::BadRequest(missing))
}

/// Parse a start command body into the X5 request shape. Field validation
/// (safe ids, attachment paths, policy limits) stays in the control/core
/// layers so the live path has no second set of limits.
pub(super) fn parse_start_request(body: &Value) -> Result<TaskRequest, BoxTaskError> {
    let friend_id = required_text(body, "friend_id", "box.task.start needs friend_id")?;
    let task_id = required_text(body, "task_id", "box.task.start needs task_id")?;
    let timeout = match body.get("timeout_ms") {
        None | Some(Value::Null) => DEFAULT_MAX_TASK_DURATION,
        Some(value) => {
            let ms = value.as_u64().ok_or(BoxTaskError::BadRequest(
                "timeout_ms must be a non-negative integer",
            ))?;
            Duration::from_millis(ms)
        }
    };
    let attachments = match body.get("attachments") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => {
            let items = value.as_array().ok_or(BoxTaskError::BadRequest(
                "attachments must be a list of {name, bytes_base64} objects",
            ))?;
            let mut attachments = Vec::with_capacity(items.len());
            for item in items {
                let name =
                    item.get("name")
                        .and_then(Value::as_str)
                        .ok_or(BoxTaskError::BadRequest(
                            "each attachment needs a string name",
                        ))?;
                let encoded = item.get("bytes_base64").and_then(Value::as_str).ok_or(
                    BoxTaskError::BadRequest("each attachment needs a string bytes_base64"),
                )?;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .map_err(|_| {
                        BoxTaskError::BadRequest("an attachment bytes_base64 is not valid base64")
                    })?;
                attachments.push(Attachment {
                    name: name.to_owned(),
                    bytes,
                });
            }
            attachments
        }
    };
    let text = body
        .get("text")
        .or_else(|| body.get("message"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let agent = match body.get("agent") {
        None | Some(Value::Null) => None,
        Some(Value::String(agent)) if !agent.trim().is_empty() => Some(agent.clone()),
        Some(_) => {
            return Err(BoxTaskError::BadRequest(
                "agent must be claude-code or codex when given",
            ));
        }
    };
    Ok(TaskRequest {
        friend_id: friend_id.to_owned(),
        task_id: task_id.to_owned(),
        text,
        agent,
        attachments,
        timeout,
    })
}

impl Shared {
    /// The daemon's box task service, or the unavailable refusal.
    pub(super) fn box_tasks(&self) -> Result<Arc<BoxTasks>, BoxTaskError> {
        self.box_tasks.clone().ok_or(BoxTaskError::Unavailable)
    }

    /// Run `box.task.start` through the control layer (the command loop
    /// wraps this in a deferred job so the worker is free while it runs).
    pub(super) async fn box_task_start(&self, body: &Value) -> Value {
        let tasks = match self.box_tasks() {
            Ok(tasks) => tasks,
            Err(err) => return err.refusal(),
        };
        let request = match parse_start_request(body) {
            Ok(request) => request,
            Err(err) => return err.refusal(),
        };
        match tasks.start(request).await {
            Ok(record) => json!({"ok": true, "record": record}),
            Err(err) => err.refusal(),
        }
    }

    /// Handle a synchronous `box.task.*` command; `None` for another op.
    pub(super) fn box_task_command(&self, op: &str, body: &Value) -> Option<Value> {
        if !op.starts_with("box.task.") {
            return None;
        }
        let result = match op {
            OP_HISTORY | OP_USAGE => {
                let friend_id = match required_text(body, "friend_id", "box.task needs friend_id") {
                    Ok(friend_id) => friend_id,
                    Err(err) => return Some(err.refusal()),
                };
                let tasks = match self.box_tasks() {
                    Ok(tasks) => tasks,
                    Err(err) => return Some(err.refusal()),
                };
                if op == OP_HISTORY {
                    tasks
                        .history(friend_id)
                        .map(|entries| json!({"ok": true, "entries": entries}))
                } else {
                    tasks
                        .usage(friend_id)
                        .map(|usage| json!({"ok": true, "usage": usage}))
                }
            }
            OP_STOP | OP_CANCEL | OP_KILL => {
                let friend_id = match required_text(body, "friend_id", "box.task needs friend_id") {
                    Ok(friend_id) => friend_id,
                    Err(err) => return Some(err.refusal()),
                };
                let task_id = match required_text(body, "task_id", "box.task needs task_id") {
                    Ok(task_id) => task_id,
                    Err(err) => return Some(err.refusal()),
                };
                let tasks = match self.box_tasks() {
                    Ok(tasks) => tasks,
                    Err(err) => return Some(err.refusal()),
                };
                let kind = if op == OP_KILL {
                    StopKind::Kill
                } else {
                    StopKind::Stop
                };
                tasks
                    .stop_with(friend_id, task_id, kind)
                    .map(|outcome| json!({"ok": true, "outcome": outcome}))
            }
            _ => {
                return Some(command_refusal(
                    cmd_code::UNKNOWN_COMMAND,
                    format!("unknown command {op}"),
                    json!({}),
                ));
            }
        };
        Some(match result {
            Ok(value) => value,
            Err(err) => err.refusal(),
        })
    }
}
