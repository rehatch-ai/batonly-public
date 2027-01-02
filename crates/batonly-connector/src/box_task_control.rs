//! Connector-layer task control for the Phase 3 box: a daily task limit per
//! friend (on by default), a per-task time limit (on by default), durable
//! task history, and typed stop/cancel/kill plumbing.
//!
//! **Relation to X5 (`daemon::box_task_run`).** This module is a thin policy
//! and history layer over X5's [`BoxTaskRun`]. It does not run processes and
//! does not edit X5. It expects:
//! - [`BoxTaskRun::run`]: `TaskRequest` in, X5 [`TaskRecord`] out;
//! - [`BoxTaskRun::stop`]: stop or kill a running task by friend and task;
//! - [`BoxTaskRun::read_record`]: read the current X5 record to refresh
//!   history entries for tasks that are still queued or running.
//!
//! X5's record carries no timestamps or UTC day and X5 has no history list or
//! admission hook. This module keeps its own durable per-task history entry
//! (admission time, completion time, UTC day, and the X5 record). A queued
//! placeholder is written before X5 runs the task, so the daily count is
//! reserved atomically and survives concurrent calls and restarts. Failed,
//! timed-out, stopped and killed tasks keep their daily slot.
//!
//! **Limits are on by default.** [`TaskPolicy::default`] allows at most
//! [`DEFAULT_DAILY_TASK_LIMIT`] admitted tasks per friend per UTC day and at
//! most [`DEFAULT_MAX_TASK_DURATION`] per task. A request whose timeout is
//! zero or above the policy maximum is refused with a typed
//! [`TaskRefusal`] and stable [`TaskRefusalCode`]; refused requests run
//! nothing and use no daily slot.
//!
//! **No bypass through this API.** Admission is serialised across the
//! controller (and across instances sharing the history folder) with a file
//! lock while history is counted and the placeholder is written. Corrupt or
//! tampered history fails closed as `corrupt_history`, never as an empty
//! day. The connector's task path must go through [`BoxTaskControl`]:
//! constructing and calling [`BoxTaskRun`] directly (internal code only)
//! bypasses this policy because X5 has no admission hook to attach one to.
//!
//! **History.** Entries live under
//! `<state>/task-history/<friend>/<task>.json`, one file per task, written
//! atomically and privately. [`BoxTaskControl::history`] lists a friend's
//! tasks newest first. While an entry is non-terminal its X5 record is
//! refreshed on read so a running task shows `Running`.
//!
//! **Stop control.** [`BoxTaskControl::stop`] and
//! [`BoxTaskControl::cancel`] send X5's graceful [`StopMode::Stop`];
//! [`BoxTaskControl::kill`] sends [`StopMode::Kill`]; and
//! [`BoxTaskControl::stop_with`] takes either [`StopKind`]. Success returns a
//! typed [`StopOutcome`]; an unknown or already-finished task returns
//! `task_not_running`. X5 reports both cases as `TaskNotFound`, so this
//! layer makes no finer distinction.

use std::collections::HashMap;
use std::fmt;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use batonly_sandbox::boxed::TaskControl;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::RwLock;

use crate::clock::{Clock, SystemClock};
use crate::daemon::box_task_run::{
    BoxTaskRun, StopMode, TaskError, TaskRecord, TaskRequest, TaskState,
};

/// Default maximum tasks admitted per friend per UTC day while the daily
/// limit is on.
pub const DEFAULT_DAILY_TASK_LIMIT: u32 = 10;

/// Default maximum run time for one task (five minutes; matches the box's
/// default wall clock).
pub const DEFAULT_MAX_TASK_DURATION: Duration = Duration::from_mins(5);

/// Folder under the state directory holding durable task history:
/// `task-history/<friend>/<task>.json`.
pub const HISTORY_DIR: &str = "task-history";

/// On-disk history entry format version.
const HISTORY_VERSION: u32 = 1;
/// Most bytes one history entry may hold.
const MAX_HISTORY_ENTRY_BYTES: u64 = 1024 * 1024;
/// How long admission waits for another writer's history lock.
const LOCK_WAIT: Duration = Duration::from_secs(5);
/// Lock file name inside the history folder.
const LOCK_FILE: &str = ".lock";

const MS_PER_DAY: i64 = 86_400_000;

/// Limits the connector applies to boxed tasks. Both limits are on by
/// default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskPolicy {
    /// Maximum tasks admitted per friend per UTC day. `None` turns the daily
    /// limit off; `Some(0)` refuses every task. Default:
    /// `Some(DEFAULT_DAILY_TASK_LIMIT)`.
    pub daily_task_limit: Option<u32>,
    /// Maximum time one task may run. A request with a timeout of zero or
    /// above this is refused. Default: [`DEFAULT_MAX_TASK_DURATION`].
    pub max_task_duration: Duration,
}

impl Default for TaskPolicy {
    fn default() -> Self {
        Self {
            daily_task_limit: Some(DEFAULT_DAILY_TASK_LIMIT),
            max_task_duration: DEFAULT_MAX_TASK_DURATION,
        }
    }
}

/// Stable machine codes for policy refusals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskRefusalCode {
    /// The friend already used today's task allowance.
    DailyLimitReached,
    /// The requested task timeout exceeds the configured per-task maximum.
    TaskTimeLimitExceeded,
    /// The requested task timeout is zero.
    InvalidTaskTimeLimit,
}

impl TaskRefusalCode {
    /// The code as a stable `snake_case` string for logs, JSON and the UI.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DailyLimitReached => "daily_limit_reached",
            Self::TaskTimeLimitExceeded => "task_time_limit_exceeded",
            Self::InvalidTaskTimeLimit => "invalid_task_time_limit",
        }
    }
}

/// Why a task was refused before it ran. Each variant carries the numbers
/// that explain the refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum TaskRefusal {
    /// The friend already admitted `used` tasks today (the limit is
    /// `limit`); the refused task did not run.
    DailyLimitReached {
        /// UTC day index (days since 1970-01-01).
        day: i64,
        /// The configured daily limit.
        limit: u32,
        /// Tasks already admitted today.
        used: u32,
    },
    /// The request asked for more wall-clock time than the policy allows.
    TaskTimeLimitExceeded {
        /// Requested timeout in milliseconds.
        requested_ms: u64,
        /// Policy maximum in milliseconds.
        max_ms: u64,
    },
    /// The request asked for a zero timeout.
    InvalidTaskTimeLimit,
}

impl TaskRefusal {
    /// The typed code for this refusal.
    #[must_use]
    pub const fn code(&self) -> TaskRefusalCode {
        match self {
            Self::DailyLimitReached { .. } => TaskRefusalCode::DailyLimitReached,
            Self::TaskTimeLimitExceeded { .. } => TaskRefusalCode::TaskTimeLimitExceeded,
            Self::InvalidTaskTimeLimit => TaskRefusalCode::InvalidTaskTimeLimit,
        }
    }

    /// The code as a stable `snake_case` string.
    #[must_use]
    pub const fn code_str(&self) -> &'static str {
        self.code().as_str()
    }
}

impl fmt::Display for TaskRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DailyLimitReached { day, limit, used } => write!(
                f,
                "daily task limit reached: {used} of {limit} tasks used on UTC day {day}"
            ),
            Self::TaskTimeLimitExceeded {
                requested_ms,
                max_ms,
            } => write!(
                f,
                "task time limit {requested_ms} ms exceeds the {max_ms} ms maximum"
            ),
            Self::InvalidTaskTimeLimit => f.write_str("task time limit must be greater than zero"),
        }
    }
}

/// Error from the task-control layer, with a stable machine code from
/// [`TaskControlError::code`].
#[derive(Debug, Error)]
pub enum TaskControlError {
    /// A policy limit refused the task before it ran.
    #[error("{0}")]
    Refused(TaskRefusal),
    /// A friend or task id is not a safe single path component.
    #[error("invalid name: {0}")]
    InvalidName(String),
    /// A relative path in the request is unsafe.
    #[error("unsafe path: {0}")]
    UnsafePath(String),
    /// The request named the same attachment twice.
    #[error("duplicate attachment: {0}")]
    DuplicateAttachment(String),
    /// The task exceeded an X5 storage or attachment limit.
    #[error("limit exceeded: {0}")]
    LimitExceeded(String),
    /// A task with this id already exists in history or in X5.
    #[error("task already exists: {0}")]
    TaskExists(String),
    /// X5 already has this task active.
    #[error("task is already running: {0}")]
    TaskAlreadyRunning(String),
    /// No running task matches this friend and task id (unknown or already
    /// finished).
    #[error("task is not running: {0}")]
    TaskNotRunning(String),
    /// The runner failed outside a terminal task record.
    #[error("runner failed: {0}")]
    Runner(String),
    /// X5 could not persist or read its task record.
    #[error("record error: {0}")]
    Record(String),
    /// The stored history is malformed, tampered with, or has an unexpected
    /// file; admission fails closed rather than treating it as empty.
    #[error("invalid task history: {0}")]
    CorruptHistory(String),
    /// Another writer held the history lock past the wait limit.
    #[error("task history is locked by another writer")]
    HistoryLocked,
    /// The history lock could not be opened.
    #[error("task history lock failed: {0}")]
    HistoryLock(String),
    /// A local file operation failed.
    #[error("task control I/O: {0}")]
    Io(#[from] std::io::Error),
}

impl TaskControlError {
    /// A stable `snake_case` code for logs, JSON and the UI.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Refused(refusal) => refusal.code_str(),
            Self::InvalidName(_) => "invalid_name",
            Self::UnsafePath(_) => "unsafe_path",
            Self::DuplicateAttachment(_) => "duplicate_attachment",
            Self::LimitExceeded(_) => "limit_exceeded",
            Self::TaskExists(_) => "task_exists",
            Self::TaskAlreadyRunning(_) => "task_already_running",
            Self::TaskNotRunning(_) => "task_not_running",
            Self::Runner(_) => "runner_failed",
            Self::Record(_) => "record_error",
            Self::CorruptHistory(_) => "corrupt_history",
            Self::HistoryLocked => "history_locked",
            Self::HistoryLock(_) => "history_lock_failed",
            Self::Io(_) => "io_error",
        }
    }
}

/// How a stop request is applied: gracefully or as an immediate kill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopKind {
    /// Ask the task to stop, then force-kill after X5's grace period.
    Stop,
    /// Kill the task's process group immediately.
    Kill,
}

impl StopKind {
    /// The stable `snake_case` name of this stop kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Kill => "kill",
        }
    }
}

/// Typed acknowledgment that X5 accepted a stop or kill signal for a running
/// task. The final state (`Stopped` or `Killed`, or another terminal state
/// if the task ended at the same time) appears in history when the run
/// returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopOutcome {
    /// A graceful stop signal was sent.
    StopRequested,
    /// An immediate kill signal was sent.
    KillRequested,
}

impl StopOutcome {
    /// The stable `snake_case` code for this outcome.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::StopRequested => "stop_requested",
            Self::KillRequested => "kill_requested",
        }
    }

    /// The stop kind this outcome acknowledges.
    #[must_use]
    pub const fn kind(self) -> StopKind {
        match self {
            Self::StopRequested => StopKind::Stop,
            Self::KillRequested => StopKind::Kill,
        }
    }
}

/// One task in the connector's durable history, wrapping the X5
/// [`TaskRecord`] with admission and completion times and its UTC day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskHistoryEntry {
    /// The X5 task record shape (friend, task, state, input/result files,
    /// exit code and error).
    pub record: TaskRecord,
    /// UTC day index (days since 1970-01-01) when the task was admitted.
    pub day: i64,
    /// Admission time in milliseconds since the Unix epoch.
    pub admitted_at_ms: i64,
    /// Completion time in milliseconds since the Unix epoch; `None` while
    /// the task is queued or running.
    pub completed_at_ms: Option<i64>,
}

impl TaskHistoryEntry {
    /// The friend this entry belongs to.
    #[must_use]
    pub fn friend_id(&self) -> &str {
        &self.record.friend_id
    }

    /// The task id.
    #[must_use]
    pub fn task_id(&self) -> &str {
        &self.record.task_id
    }

    /// The X5 lifecycle state.
    #[must_use]
    pub const fn state(&self) -> TaskState {
        self.record.state
    }

    /// Whether the task has reached a terminal state.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        self.record.state.is_terminal()
    }
}

/// Today's task usage for one friend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyUsage {
    /// UTC day index (days since 1970-01-01).
    pub day: i64,
    /// Tasks admitted today, including ones still running, failed, timed
    /// out, stopped or killed.
    pub used: u32,
    /// The configured daily limit; `None` means the daily limit is off.
    pub limit: Option<u32>,
    /// Tasks left today, saturating at zero; `None` when the limit is off.
    pub remaining: Option<u32>,
}

impl DailyUsage {
    /// Whether today's allowance is used up.
    #[must_use]
    pub const fn is_reached(&self) -> bool {
        matches!((self.limit, self.remaining), (Some(_), Some(0)))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredHistoryEntry {
    version: u32,
    entry: TaskHistoryEntry,
}

struct Inner {
    state_dir: PathBuf,
    task_run: BoxTaskRun,
    clock: Arc<dyn Clock>,
    policy: TaskPolicy,
    admission: Mutex<()>,
    friend_locks: Mutex<HashMap<String, Arc<RwLock<()>>>>,
}

/// Connector-layer control over X5 boxed tasks: admission limits, durable
/// history and stop/cancel/kill. Cheap to clone; clones share state and the
/// admission lock.
#[derive(Clone)]
pub struct BoxTaskControl {
    inner: Arc<Inner>,
}

impl BoxTaskControl {
    /// Create a controller with the default policy (daily and per-task
    /// limits on), the system clock, and history under `state_dir`.
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>, task_run: BoxTaskRun) -> Self {
        Self::with_clock_and_policy(
            state_dir,
            task_run,
            Arc::new(SystemClock),
            TaskPolicy::default(),
        )
    }

    /// Create a controller with an explicit clock and policy (tests and
    /// owner settings).
    #[must_use]
    pub fn with_clock_and_policy(
        state_dir: impl Into<PathBuf>,
        task_run: BoxTaskRun,
        clock: Arc<dyn Clock>,
        policy: TaskPolicy,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                state_dir: state_dir.into(),
                task_run,
                clock,
                policy,
                admission: Mutex::new(()),
                friend_locks: Mutex::new(HashMap::new()),
            }),
        }
    }

    fn friend_lock(&self, friend_id: &str) -> Arc<RwLock<()>> {
        self.inner
            .friend_locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(friend_id.to_owned())
            .or_insert_with(|| Arc::new(RwLock::new(())))
            .clone()
    }

    /// The active policy.
    #[must_use]
    pub fn policy(&self) -> TaskPolicy {
        self.inner.policy
    }

    /// The state folder's history directory:
    /// `<state>/task-history`.
    #[must_use]
    pub fn history_dir(&self) -> PathBuf {
        self.inner.state_dir.join(HISTORY_DIR)
    }

    /// Today's usage for `friend_id`, without creating any folder or file.
    ///
    /// # Errors
    ///
    /// The friend id is unsafe, or the stored history cannot be read or is
    /// corrupt.
    pub fn daily_usage(&self, friend_id: &str) -> Result<DailyUsage, TaskControlError> {
        validate_component(friend_id).map_err(|()| {
            TaskControlError::InvalidName(format!(
                "friend id {friend_id:?} is not a safe folder name"
            ))
        })?;
        let day = day_index(self.inner.clock.now().unix_millis());
        let entries = self.load_history_for(friend_id)?;
        let used = count_day(&entries, day);
        let limit = self.inner.policy.daily_task_limit;
        let remaining = limit.map(|limit| limit.saturating_sub(used));
        Ok(DailyUsage {
            day,
            used,
            limit,
            remaining,
        })
    }

    /// List `friend_id`'s task history, newest first. Entries that are still
    /// queued or running are refreshed from X5's current record when it is
    /// readable.
    ///
    /// # Errors
    ///
    /// The friend id is unsafe, or the stored history cannot be read or is
    /// corrupt (failed closed).
    pub fn history(&self, friend_id: &str) -> Result<Vec<TaskHistoryEntry>, TaskControlError> {
        validate_component(friend_id).map_err(|()| {
            TaskControlError::InvalidName(format!(
                "friend id {friend_id:?} is not a safe folder name"
            ))
        })?;
        let mut entries = self.load_history_for(friend_id)?;
        for entry in &mut entries {
            *entry = self.refresh_entry(entry.clone());
        }
        entries.sort_by(|a, b| {
            b.admitted_at_ms
                .cmp(&a.admitted_at_ms)
                .then_with(|| a.record.task_id.cmp(&b.record.task_id))
        });
        Ok(entries)
    }

    /// Read one history entry, or `None` when the task is not in history.
    ///
    /// # Errors
    ///
    /// An id is unsafe, or the stored entry cannot be read or is corrupt.
    pub fn history_entry(
        &self,
        friend_id: &str,
        task_id: &str,
    ) -> Result<Option<TaskHistoryEntry>, TaskControlError> {
        validate_ids(friend_id, task_id)?;
        let path = self.entry_path(friend_id, task_id);
        match std::fs::symlink_metadata(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(TaskControlError::Io(err)),
            Ok(_) => {
                let entry = read_entry_file(&path, friend_id, task_id)?;
                Ok(Some(self.refresh_entry(entry)))
            }
        }
    }

    /// Admit and run one task under the policy.
    ///
    /// The per-task timeout is checked first; the daily slot is then
    /// reserved by writing a queued history entry under the admission lock
    /// before X5 runs the task. The returned X5 [`TaskRecord`] is stored
    /// with the completion time. A policy refusal returns
    /// [`TaskControlError::Refused`] before anything runs and uses no slot.
    ///
    /// # Errors
    ///
    /// A policy limit refused the task, an id or path is unsafe, a storage
    /// limit was exceeded, the task already exists or is already running,
    /// or history/X5 I/O failed. Runner failures, timeouts and stops are
    /// returned as terminal [`TaskRecord`] states, not as errors. A slot is
    /// released on an error only when the error is certainly before the
    /// runner starts; an ambiguous I/O or record error keeps the reserved
    /// slot and records a failed task (fail closed).
    pub async fn run(&self, request: TaskRequest) -> Result<TaskRecord, TaskControlError> {
        self.run_controlled(request, TaskControl::new()).await
    }

    pub(crate) async fn run_controlled(
        &self,
        request: TaskRequest,
        control: TaskControl,
    ) -> Result<TaskRecord, TaskControlError> {
        validate_ids(&request.friend_id, &request.task_id)?;
        let friend_id = request.friend_id.clone();
        let friend_lock = self.friend_lock(&friend_id);
        let _friend_guard = friend_lock.read().await;
        let effective_timeout = self.check_time_limit(request.timeout)?;
        let task_id = request.task_id.clone();
        let mut request = request;
        request.timeout = effective_timeout;

        let now_ms = self.inner.clock.now().unix_millis();
        let placeholder = self.reserve(&friend_id, &task_id, now_ms)?;

        match self.inner.task_run.run_controlled(request, control).await {
            Ok(record) => {
                let completed_at_ms = self.inner.clock.now().unix_millis();
                let entry = TaskHistoryEntry {
                    record: record.clone(),
                    day: placeholder.day,
                    admitted_at_ms: placeholder.admitted_at_ms,
                    completed_at_ms: Some(completed_at_ms),
                };
                self.store_entry(&entry)?;
                Ok(record)
            }
            Err(err) => {
                // Only errors that are certainly before the runner started
                // release the daily slot. An I/O or record error may have
                // happened after execution (for example writing the final
                // record), so keep the reservation and record a failed task
                // rather than freeing a slot fail-open.
                if can_release_slot(&err) {
                    let _ = self.remove_entry(&friend_id, &task_id);
                } else {
                    let completed_at_ms = self.inner.clock.now().unix_millis();
                    let mut record = self
                        .inner
                        .task_run
                        .read_record(&friend_id, &task_id)
                        .unwrap_or_else(|_| placeholder.record.clone());
                    if !record.state.is_terminal() {
                        record.state = TaskState::Failed;
                    }
                    record.error = Some("task run failed after admission".to_owned());
                    let entry = TaskHistoryEntry {
                        record,
                        day: placeholder.day,
                        admitted_at_ms: placeholder.admitted_at_ms,
                        completed_at_ms: Some(completed_at_ms),
                    };
                    let _ = self.store_entry(&entry);
                }
                Err(map_task_error(err))
            }
        }
    }

    /// Erase every box task artifact of `friend_id`: its durable history
    /// folder and its run folder (records, results and work folders). A task
    /// still running for the friend is stopped first and waited for, so its
    /// open folders are never removed mid-run. Other friends are untouched.
    ///
    /// # Errors
    ///
    /// The friend id is unsafe, another running task service still has a
    /// live task for the friend, or removing the data fails.
    pub async fn erase_friend(&self, friend_id: &str) -> Result<(), TaskControlError> {
        validate_component(friend_id).map_err(|()| {
            TaskControlError::InvalidName(format!(
                "friend id {friend_id:?} is not a safe folder name"
            ))
        })?;
        let erase = self
            .inner
            .task_run
            .begin_erase_friend(friend_id)
            .await
            .map_err(map_task_error)?;
        let friend_lock = self.friend_lock(friend_id);
        let _write = friend_lock.write().await;
        self.inner
            .task_run
            .finish_erase_friend(erase)
            .await
            .map_err(map_task_error)?;
        self.erase_history_for(friend_id)
    }

    fn erase_history_for(&self, friend_id: &str) -> Result<(), TaskControlError> {
        let _memory = self
            .inner
            .admission
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let history_dir = self.history_dir();
        let meta = match std::fs::symlink_metadata(&history_dir) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(TaskControlError::Io(err)),
            Ok(meta) => meta,
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(TaskControlError::CorruptHistory(
                "history folder is not a plain folder".to_owned(),
            ));
        }
        let _lock = take_history_lock(&history_dir)?;
        let dir = history_dir.join(friend_id);
        let meta = match std::fs::symlink_metadata(&dir) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(TaskControlError::Io(err)),
            Ok(meta) => meta,
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(TaskControlError::CorruptHistory(
                "history folder is not a plain folder".to_owned(),
            ));
        }
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    /// Ask a running task to stop gracefully (the cancel path). Same as
    /// [`BoxTaskControl::cancel`].
    ///
    /// # Errors
    ///
    /// An id is unsafe, the task is not currently running, or history/X5 I/O
    /// failed.
    pub fn stop(&self, friend_id: &str, task_id: &str) -> Result<StopOutcome, TaskControlError> {
        self.stop_with(friend_id, task_id, StopKind::Stop)
    }

    /// Cancel a running task: the same graceful stop as
    /// [`BoxTaskControl::stop`].
    ///
    /// # Errors
    ///
    /// An id is unsafe, the task is not currently running, or history/X5 I/O
    /// failed.
    pub fn cancel(&self, friend_id: &str, task_id: &str) -> Result<StopOutcome, TaskControlError> {
        self.stop_with(friend_id, task_id, StopKind::Stop)
    }

    /// Force-kill a running task's process group at once.
    ///
    /// # Errors
    ///
    /// An id is unsafe, the task is not currently running, or history/X5 I/O
    /// failed.
    pub fn kill(&self, friend_id: &str, task_id: &str) -> Result<StopOutcome, TaskControlError> {
        self.stop_with(friend_id, task_id, StopKind::Kill)
    }

    /// Send a stop or kill signal to a running task.
    ///
    /// # Errors
    ///
    /// An id is unsafe, the task is not currently running, or history/X5 I/O
    /// failed.
    pub fn stop_with(
        &self,
        friend_id: &str,
        task_id: &str,
        kind: StopKind,
    ) -> Result<StopOutcome, TaskControlError> {
        validate_ids(friend_id, task_id)?;
        let mode = match kind {
            StopKind::Stop => StopMode::Stop,
            StopKind::Kill => StopMode::Kill,
        };
        match self.inner.task_run.stop(friend_id, task_id, mode) {
            Ok(()) => Ok(match kind {
                StopKind::Stop => StopOutcome::StopRequested,
                StopKind::Kill => StopOutcome::KillRequested,
            }),
            Err(err) => Err(map_task_error(err)),
        }
    }

    fn check_time_limit(&self, requested: Duration) -> Result<Duration, TaskControlError> {
        if requested.is_zero() {
            return Err(TaskControlError::Refused(TaskRefusal::InvalidTaskTimeLimit));
        }
        let max = self.inner.policy.max_task_duration;
        if requested > max {
            return Err(TaskControlError::Refused(
                TaskRefusal::TaskTimeLimitExceeded {
                    requested_ms: duration_ms(requested),
                    max_ms: duration_ms(max),
                },
            ));
        }
        Ok(requested)
    }

    fn reserve(
        &self,
        friend_id: &str,
        task_id: &str,
        now_ms: i64,
    ) -> Result<TaskHistoryEntry, TaskControlError> {
        let _memory = self
            .inner
            .admission
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let history_dir = self.history_dir();
        ensure_private_dir(&history_dir)?;
        let _lock = take_history_lock(&history_dir)?;
        let friend_dir = history_dir.join(friend_id);
        ensure_private_dir(&friend_dir)?;

        let entries = self.load_history_for(friend_id)?;
        if entries.iter().any(|entry| entry.record.task_id == task_id) {
            return Err(TaskControlError::TaskExists(format!(
                "{friend_id}/{task_id}"
            )));
        }
        let day = day_index(now_ms);
        let used = count_day(&entries, day);
        if let Some(limit) = self.inner.policy.daily_task_limit
            && used >= limit
        {
            return Err(TaskControlError::Refused(TaskRefusal::DailyLimitReached {
                day,
                limit,
                used,
            }));
        }
        let entry = TaskHistoryEntry {
            record: TaskRecord {
                friend_id: friend_id.to_owned(),
                task_id: task_id.to_owned(),
                state: TaskState::Queued,
                input_files: Vec::new(),
                result_files: Vec::new(),
                exit_code: None,
                error: None,
                error_code: None,
            },
            day,
            admitted_at_ms: now_ms,
            completed_at_ms: None,
        };
        self.write_entry_unlocked(&entry)?;
        Ok(entry)
    }

    fn store_entry(&self, entry: &TaskHistoryEntry) -> Result<(), TaskControlError> {
        let _memory = self
            .inner
            .admission
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let history_dir = self.history_dir();
        ensure_private_dir(&history_dir)?;
        let _lock = take_history_lock(&history_dir)?;
        self.write_entry_unlocked(entry)
    }

    fn remove_entry(&self, friend_id: &str, task_id: &str) -> Result<(), TaskControlError> {
        let _memory = self
            .inner
            .admission
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let history_dir = self.history_dir();
        if !history_dir.is_dir() {
            return Ok(());
        }
        let _lock = take_history_lock(&history_dir)?;
        let path = self.entry_path(friend_id, task_id);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(TaskControlError::Io(err)),
        }
        let tmp = tmp_path(&self.entry_path(friend_id, task_id));
        let _ = std::fs::remove_file(tmp);
        Ok(())
    }

    fn write_entry_unlocked(&self, entry: &TaskHistoryEntry) -> Result<(), TaskControlError> {
        let friend_dir = self.history_dir().join(&entry.record.friend_id);
        ensure_private_dir(&friend_dir)?;
        let stored = StoredHistoryEntry {
            version: HISTORY_VERSION,
            entry: entry.clone(),
        };
        let mut bytes = serde_json::to_vec_pretty(&stored)
            .map_err(|err| TaskControlError::Record(err.to_string()))?;
        bytes.push(b'\n');
        let path = friend_dir.join(format!("{}.json", entry.record.task_id));
        let tmp = tmp_path(&path);
        let _ = std::fs::remove_file(&tmp);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
            options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        let mut file = options.open(&tmp)?;
        let written = (|| -> Result<(), TaskControlError> {
            file.write_all(&bytes)?;
            file.sync_all()?;
            set_file_private(&file)?;
            Ok(())
        })();
        let result = match written {
            Ok(()) => {
                drop(file);
                rename_replace(&tmp, &path)
                    .map_err(TaskControlError::Io)
                    .and_then(|()| sync_directory(&friend_dir))
            }
            Err(err) => Err(err),
        };
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    fn entry_path(&self, friend_id: &str, task_id: &str) -> PathBuf {
        self.history_dir()
            .join(friend_id)
            .join(format!("{task_id}.json"))
    }

    fn load_history_for(&self, friend_id: &str) -> Result<Vec<TaskHistoryEntry>, TaskControlError> {
        let dir = self.history_dir().join(friend_id);
        let meta = match std::fs::symlink_metadata(&dir) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(TaskControlError::Io(err)),
            Ok(meta) => meta,
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(TaskControlError::CorruptHistory(format!(
                "history folder is not a plain folder: {}",
                dir.display()
            )));
        }
        let mut entries = Vec::new();
        for item in std::fs::read_dir(&dir)? {
            let item = item?;
            let name = item.file_name();
            let Some(name) = name.to_str() else {
                return Err(TaskControlError::CorruptHistory(
                    "history file name is not UTF-8".to_string(),
                ));
            };
            let path = item.path();
            let extension = path.extension().and_then(std::ffi::OsStr::to_str);
            if extension.is_some_and(|ext| ext.eq_ignore_ascii_case("tmp")) {
                continue;
            }
            if !extension.is_some_and(|ext| ext.eq_ignore_ascii_case("json")) {
                return Err(TaskControlError::CorruptHistory(format!(
                    "unexpected file in history: {name:?}"
                )));
            }
            let Some(stem) = path.file_stem().and_then(std::ffi::OsStr::to_str) else {
                return Err(TaskControlError::CorruptHistory(format!(
                    "history file name is not UTF-8: {name:?}"
                )));
            };
            validate_component(stem).map_err(|()| {
                TaskControlError::CorruptHistory(format!(
                    "history file has an unsafe task id: {name:?}"
                ))
            })?;
            let entry = read_entry_file(&path, friend_id, stem)?;
            entries.push(entry);
        }
        Ok(entries)
    }

    /// Read one stored result file of a finished task, by its safe relative
    /// path from the task record's `result_files`.
    ///
    /// # Errors
    ///
    /// An id or path is unsafe, the file is missing or not a regular file,
    /// or reading it fails.
    pub fn read_result_file(
        &self,
        friend_id: &str,
        task_id: &str,
        relative: &str,
    ) -> Result<Vec<u8>, TaskControlError> {
        validate_ids(friend_id, task_id)?;
        if relative.is_empty()
            || relative.len() > 512
            || relative.starts_with('/')
            || relative.contains('\\')
            || relative.contains('\0')
        {
            return Err(TaskControlError::UnsafePath(
                "unsafe result path".to_owned(),
            ));
        }
        let mut rel = PathBuf::new();
        for component in std::path::Path::new(relative).components() {
            match component {
                std::path::Component::Normal(part)
                    if !part.is_empty() && part != "." && part != ".." =>
                {
                    rel.push(part);
                }
                _ => {
                    return Err(TaskControlError::UnsafePath(
                        "unsafe result path".to_owned(),
                    ));
                }
            }
        }
        if rel.as_os_str().is_empty() {
            return Err(TaskControlError::UnsafePath("empty result path".to_owned()));
        }
        let base = self
            .inner
            .state_dir
            .join("run")
            .join("friends")
            .join(friend_id)
            .join("results")
            .join(task_id);
        let path = base.join(&rel);
        let base_c = std::fs::canonicalize(&base)?;
        let file_c = std::fs::canonicalize(&path)?;
        if !file_c.starts_with(&base_c) {
            return Err(TaskControlError::UnsafePath(
                "result path leaves the task results folder".to_owned(),
            ));
        }
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(TaskControlError::UnsafePath(
                "result path is not a regular file".to_owned(),
            ));
        }
        if meta.len() > 32 * 1024 * 1024 {
            return Err(TaskControlError::LimitExceeded(
                "result file is too large".to_owned(),
            ));
        }
        Ok(std::fs::read(path)?)
    }

    fn refresh_entry(&self, mut entry: TaskHistoryEntry) -> TaskHistoryEntry {
        if entry.record.state.is_terminal() {
            return entry;
        }
        if let Ok(record) = self
            .inner
            .task_run
            .read_record(&entry.record.friend_id, &entry.record.task_id)
        {
            let terminal = record.state.is_terminal();
            entry.record = record;
            if terminal && entry.completed_at_ms.is_none() {
                entry.completed_at_ms = Some(self.inner.clock.now().unix_millis());
            }
        }
        entry
    }
}

fn validate_ids(friend_id: &str, task_id: &str) -> Result<(), TaskControlError> {
    validate_component(friend_id).map_err(|()| {
        TaskControlError::InvalidName(format!("friend id {friend_id:?} is not a safe folder name"))
    })?;
    validate_component(task_id).map_err(|()| {
        TaskControlError::InvalidName(format!("task id {task_id:?} is not a safe folder name"))
    })
}

/// Whether an X5 error can only have happened before the task runner was
/// started (so the reserved daily slot may be released).
fn can_release_slot(err: &TaskError) -> bool {
    matches!(
        err,
        TaskError::InvalidName(_)
            | TaskError::UnsafePath(_)
            | TaskError::DuplicateAttachment(_)
            | TaskError::LimitExceeded(_)
            | TaskError::TaskExists(_)
            | TaskError::TaskNotFound(_)
            | TaskError::AlreadyRunning(_)
    )
}

fn map_task_error(err: TaskError) -> TaskControlError {
    match err {
        TaskError::InvalidName(message) => TaskControlError::InvalidName(message),
        TaskError::UnsafePath(message) => TaskControlError::UnsafePath(message),
        TaskError::DuplicateAttachment(message) => TaskControlError::DuplicateAttachment(message),
        TaskError::LimitExceeded(message) => TaskControlError::LimitExceeded(message),
        TaskError::TaskExists(message) => TaskControlError::TaskExists(message),
        TaskError::TaskNotFound(message) => TaskControlError::TaskNotRunning(message),
        TaskError::AlreadyRunning(message) => TaskControlError::TaskAlreadyRunning(message),
        TaskError::Runner(message) => TaskControlError::Runner(message),
        TaskError::SignInRequired => {
            TaskControlError::Runner("sign-in is required in the sharing folder".to_owned())
        }
        TaskError::Record(message) => TaskControlError::Record(message),
        TaskError::Io(err) => TaskControlError::Io(err),
    }
}

fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn day_index(unix_ms: i64) -> i64 {
    unix_ms.div_euclid(MS_PER_DAY)
}

fn count_day(entries: &[TaskHistoryEntry], day: i64) -> u32 {
    let count = entries.iter().filter(|entry| entry.day == day).count();
    u32::try_from(count).unwrap_or(u32::MAX)
}

fn read_entry_file(
    path: &Path,
    friend_id: &str,
    task_id: &str,
) -> Result<TaskHistoryEntry, TaskControlError> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(TaskControlError::CorruptHistory(format!(
            "history entry is not a regular file: {}",
            path.display()
        )));
    }
    if meta.len() > MAX_HISTORY_ENTRY_BYTES {
        return Err(TaskControlError::CorruptHistory(format!(
            "history entry is too large: {}",
            path.display()
        )));
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let mut file = options.open(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let stored: StoredHistoryEntry = serde_json::from_slice(&bytes)
        .map_err(|err| TaskControlError::CorruptHistory(format!("{}: {err}", path.display())))?;
    if stored.version != HISTORY_VERSION {
        return Err(TaskControlError::CorruptHistory(format!(
            "{}: unsupported history version {}",
            path.display(),
            stored.version
        )));
    }
    let entry = stored.entry;
    if entry.record.friend_id != friend_id || entry.record.task_id != task_id {
        return Err(TaskControlError::CorruptHistory(format!(
            "{}: entry ids do not match its path",
            path.display()
        )));
    }
    if entry.day != day_index(entry.admitted_at_ms) {
        return Err(TaskControlError::CorruptHistory(format!(
            "{}: entry day does not match its admission time",
            path.display()
        )));
    }
    Ok(entry)
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().map_or_else(
        || std::ffi::OsString::from("entry.json"),
        std::ffi::OsStr::to_os_string,
    );
    name.push(".tmp");
    path.with_file_name(name)
}

fn take_history_lock(
    history_dir: &Path,
) -> Result<batonly_relay_client::device_dir::LockGuard, TaskControlError> {
    let path = history_dir.join(LOCK_FILE);
    let until = std::time::Instant::now() + LOCK_WAIT;
    loop {
        match batonly_relay_client::device_dir::lock_file(&path) {
            Ok(Some(guard)) => return Ok(guard),
            Ok(None) if std::time::Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(None) => return Err(TaskControlError::HistoryLocked),
            Err(err) => return Err(TaskControlError::HistoryLock(err.to_string())),
        }
    }
}

fn validate_component(component: &str) -> Result<(), ()> {
    if component.is_empty() || component.len() > 128 || component == "." || component == ".." {
        return Err(());
    }
    if component.ends_with('.') {
        return Err(());
    }
    let safe_chars = component
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if !safe_chars {
        return Err(());
    }
    let stem = component
        .split('.')
        .next()
        .unwrap_or(component)
        .to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0');
    if reserved {
        return Err(());
    }
    Ok(())
}

#[cfg(unix)]
fn set_file_private(file: &std::fs::File) -> Result<(), TaskControlError> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)] // fallible signature beside the unix implementation
fn set_file_private(_file: &std::fs::File) -> Result<(), TaskControlError> {
    Ok(())
}

#[cfg(unix)]
fn set_dir_private(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)] // fallible signature beside the unix implementation
fn set_dir_private(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

fn ensure_private_dir(path: &Path) -> Result<(), TaskControlError> {
    std::fs::create_dir_all(path)?;
    set_dir_private(path)?;
    Ok(())
}

#[cfg(not(windows))]
fn rename_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to)
}

#[cfg(windows)]
fn rename_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            if to.exists() {
                std::fs::remove_file(to)?;
            }
            std::fs::rename(from, to)
        }
        Err(err) => Err(err),
    }
}

#[cfg(unix)]
fn sync_directory(path: &Path) -> Result<(), TaskControlError> {
    let dir = std::fs::File::open(path)?;
    match dir.sync_all() {
        Ok(()) => Ok(()),
        Err(err) if err.raw_os_error() == Some(libc::EINVAL) => Ok(()),
        Err(err) => Err(TaskControlError::Io(err)),
    }
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)] // fallible signature beside the unix implementation
fn sync_directory(_path: &Path) -> Result<(), TaskControlError> {
    Ok(())
}

#[cfg(test)]
mod tests;
