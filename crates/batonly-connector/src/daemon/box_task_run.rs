//! Automatic task-run core: one isolated folder per friend, attachments in,
//! results out, a persisted task record, and a time limit with stop/kill
//! cleanup through a small runner seam.
//!
//! No real sandbox or agent runs here. [`TaskRunner`] is the seam a real
//! process-group runner implements; tests use a fake that records process
//! group termination.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use batonly_sandbox::boxed::{TaskControl, TaskStop};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::{OwnedMutexGuard, RwLock};

/// The default grace period between a graceful stop and a forced kill, and
/// between a forced kill and giving up on the runner's exit notification.
const DEFAULT_STOP_GRACE: Duration = Duration::from_millis(250);
/// How long after a forced stop/timeout kill to wait for the runner to confirm
/// its whole process tree is gone before returning the task record.
const CLEANUP_WAIT: Duration = Duration::from_secs(20);

const DEFAULT_MAX_ATTACHMENT_FILES: usize = 32;
const DEFAULT_MAX_ATTACHMENT_BYTES: u64 = 8 * 1024 * 1024;
const DEFAULT_MAX_ATTACHMENT_TOTAL_BYTES: u64 = 32 * 1024 * 1024;
const DEFAULT_MAX_RESULT_ENTRIES: usize = 128;
const DEFAULT_MAX_RESULT_BYTES: u64 = 8 * 1024 * 1024;
const DEFAULT_MAX_RESULT_TOTAL_BYTES: u64 = 32 * 1024 * 1024;

/// Storage bounds enforced before and while staging inputs and copying results.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskLimits {
    pub max_attachment_files: usize,
    pub max_attachment_bytes: u64,
    pub max_attachment_total_bytes: u64,
    pub max_result_entries: usize,
    pub max_result_bytes: u64,
    pub max_result_total_bytes: u64,
}

impl Default for TaskLimits {
    fn default() -> Self {
        Self {
            max_attachment_files: DEFAULT_MAX_ATTACHMENT_FILES,
            max_attachment_bytes: DEFAULT_MAX_ATTACHMENT_BYTES,
            max_attachment_total_bytes: DEFAULT_MAX_ATTACHMENT_TOTAL_BYTES,
            max_result_entries: DEFAULT_MAX_RESULT_ENTRIES,
            max_result_bytes: DEFAULT_MAX_RESULT_BYTES,
            max_result_total_bytes: DEFAULT_MAX_RESULT_TOTAL_BYTES,
        }
    }
}

/// How a running task is being stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopMode {
    /// Ask the task's process group to stop, then kill it if it does not.
    Stop,
    /// Kill the task's process group at once.
    Kill,
}

/// A task's lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    /// The task is staged and waiting for its runner.
    Queued,
    /// The runner is executing the task.
    Running,
    /// The runner exited with code 0 and its results were copied out.
    Succeeded,
    /// The runner failed, exited nonzero, or result copying was refused.
    Failed,
    /// The task exceeded its time limit and was killed.
    TimedOut,
    /// The task stopped gracefully.
    Stopped,
    /// The task was force-killed.
    Killed,
}

impl TaskState {
    /// Whether no further transition can happen.
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::TimedOut | Self::Stopped | Self::Killed
        )
    }
}

/// The durable record kept per friend and task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub friend_id: String,
    pub task_id: String,
    pub state: TaskState,
    pub input_files: Vec<String>,
    pub result_files: Vec<String>,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    /// Stable failure classification when the runner failed before the task
    /// could run, for example `sign_in_required`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

/// One attached file copied into a task's input folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    /// A safe relative path, for example `notes.txt` or `docs/plan.md`.
    pub name: String,
    pub bytes: Vec<u8>,
}

/// A request to run one task for one friend.
#[derive(Debug, Clone)]
pub struct TaskRequest {
    pub friend_id: String,
    pub task_id: String,
    /// The friend's message text for the agent.
    pub text: String,
    /// Optional agent id (`claude-code` or `codex`); the live runner picks
    /// the box setup's agent when absent.
    pub agent: Option<String>,
    pub attachments: Vec<Attachment>,
    pub timeout: Duration,
}

/// What the runner receives for one task. Every path is inside the friend's
/// folder.
#[derive(Debug, Clone)]
pub struct RunRequest {
    pub friend_id: String,
    pub task_id: String,
    pub text: String,
    pub agent: Option<String>,
    pub workspace: PathBuf,
    pub input_dir: PathBuf,
    pub output_dir: PathBuf,
}

/// A runner's exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunnerExit {
    pub code: i32,
}

/// The small seam the task-run core uses to execute and clean up a task's
/// process group.
#[async_trait]
pub trait TaskRunner: Send + Sync {
    /// Wait for the task to exit. The runner's process group must stay alive
    /// until this resolves or [`TaskRunner::terminate_group`] is called.
    async fn wait(&self, request: RunRequest) -> Result<RunnerExit, TaskError>;

    /// Share the stop signal with startup before a process group exists.
    async fn wait_controlled(
        &self,
        request: RunRequest,
        _control: TaskControl,
    ) -> Result<RunnerExit, TaskError> {
        self.wait(request).await
    }

    /// Stop the task's process group. `force` is a hard kill; otherwise it is
    /// a graceful stop request.
    async fn terminate_group(&self, request: &RunRequest, force: bool) -> Result<(), TaskError>;
}

/// Errors from validation, filesystem work, or a runner failure.
#[derive(Debug, Error)]
pub enum TaskError {
    #[error("invalid name: {0}")]
    InvalidName(String),
    #[error("unsafe path: {0}")]
    UnsafePath(String),
    #[error("duplicate attachment: {0}")]
    DuplicateAttachment(String),
    #[error("limit exceeded: {0}")]
    LimitExceeded(String),
    #[error("task already exists: {0}")]
    TaskExists(String),
    #[error("task is not running: {0}")]
    TaskNotFound(String),
    #[error("task is already running: {0}")]
    AlreadyRunning(String),
    #[error("runner failed: {0}")]
    Runner(String),
    /// The runner refused because the owner's sign-in is missing, empty or
    /// unusable.
    #[error("sign-in is required in the sharing folder before a task can run")]
    SignInRequired,
    #[error("record error: {0}")]
    Record(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Whether a runner error reports that process-tree cleanup did not confirm
/// the task's descendants gone (as opposed to the ordinary timeout/cancel
/// result the runner returns after a clean stop).
fn reports_cleanup_failure(error: &TaskError) -> bool {
    let text = error.to_string().to_ascii_lowercase();
    text.contains("cleanup") || text.contains("process tree") || text.contains("descendant")
}

type TaskKey = (String, String);

enum Chosen {
    Done(Result<RunnerExit, TaskError>),
    Timeout,
    Stop(StopMode),
}

/// The automatic task-run core, cheap to clone.
#[derive(Clone)]
pub struct BoxTaskRun {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct RunCoord {
    stops: HashMap<TaskKey, TaskControl>,
    erasing: HashSet<String>,
}

struct Inner {
    root: PathBuf,
    runner: Arc<dyn TaskRunner>,
    stop_grace: Duration,
    limits: TaskLimits,
    coord: Mutex<RunCoord>,
    friend_locks: Mutex<HashMap<String, Arc<RwLock<()>>>>,
    erase_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

/// Holds a friend's erase mark until the erase finishes or fails, so a task
/// started at the same time either stops before its folder is removed or
/// starts after the erase. Also serialises concurrent erases of one friend.
pub(crate) struct EraseGuard {
    inner: Arc<Inner>,
    friend_id: String,
    _erase_lock: OwnedMutexGuard<()>,
}

impl Drop for EraseGuard {
    fn drop(&mut self) {
        self.inner
            .coord
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .erasing
            .remove(&self.friend_id);
    }
}

impl BoxTaskRun {
    /// Create a task-run core rooted at `root`. Every friend gets a folder
    /// under `<root>/friends/<friend_id>/`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>, runner: Arc<dyn TaskRunner>) -> Self {
        Self::new_with_stop_grace(root, runner, DEFAULT_STOP_GRACE)
    }

    /// Like [`BoxTaskRun::new`], with an explicit stop grace period.
    #[must_use]
    pub fn new_with_stop_grace(
        root: impl Into<PathBuf>,
        runner: Arc<dyn TaskRunner>,
        stop_grace: Duration,
    ) -> Self {
        Self::new_with_stop_grace_and_limits(root, runner, stop_grace, TaskLimits::default())
    }

    /// Like [`BoxTaskRun::new`], with explicit storage limits.
    #[must_use]
    pub fn new_with_limits(
        root: impl Into<PathBuf>,
        runner: Arc<dyn TaskRunner>,
        limits: TaskLimits,
    ) -> Self {
        Self::new_with_stop_grace_and_limits(root, runner, DEFAULT_STOP_GRACE, limits)
    }

    /// Create a task-run core with explicit stop grace and storage limits.
    #[must_use]
    pub fn new_with_stop_grace_and_limits(
        root: impl Into<PathBuf>,
        runner: Arc<dyn TaskRunner>,
        stop_grace: Duration,
        limits: TaskLimits,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                root: root.into(),
                runner,
                stop_grace,
                limits,
                coord: Mutex::new(RunCoord::default()),
                friend_locks: Mutex::new(HashMap::new()),
                erase_locks: Mutex::new(HashMap::new()),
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

    fn erase_lock(&self, friend_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.inner
            .erase_locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(friend_id.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Mark `friend_id` as being erased, block new runs and stop the ones
    /// already running. The returned guard clears the mark when dropped.
    ///
    /// # Errors
    ///
    /// The friend id is unsafe, or another erase is already in progress.
    pub(crate) async fn begin_erase_friend(
        &self,
        friend_id: &str,
    ) -> Result<EraseGuard, TaskError> {
        validate_component(friend_id).map_err(|()| {
            TaskError::InvalidName(format!("friend id {friend_id:?} is not a safe folder name"))
        })?;
        let erase_lock = self.erase_lock(friend_id);
        let erase_guard = erase_lock.lock_owned().await;
        let mut coord = self
            .inner
            .coord
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !coord.erasing.insert(friend_id.to_owned()) {
            return Err(TaskError::AlreadyRunning(format!(
                "the friend {friend_id:?} is already being erased"
            )));
        }
        for ((friend, _task), sender) in &coord.stops {
            if friend == friend_id {
                sender.cancel();
            }
        }
        drop(coord);
        Ok(EraseGuard {
            inner: Arc::clone(&self.inner),
            friend_id: friend_id.to_owned(),
            _erase_lock: erase_guard,
        })
    }

    /// Finish an erase begun by [`Self::begin_erase_friend`]: wait for every
    /// running task of the friend to end, then remove the friend's whole task
    /// folder (records, results and work folders).
    ///
    /// # Errors
    ///
    /// Another running task service still holds a live task for the friend,
    /// or removing the folder fails.
    pub(crate) async fn finish_erase_friend(&self, guard: EraseGuard) -> Result<(), TaskError> {
        let friend_id = guard.friend_id.clone();
        let lock = self.friend_lock(&friend_id);
        let _write = lock.write().await;
        let friend = self.friend_dir(&friend_id)?;
        verify_no_live_task_locks(&friend)?;
        remove_friend_dir(&friend)?;
        drop(guard);
        Ok(())
    }

    /// Erase all box task data for `friend_id`: stop and wait for any active
    /// task of theirs, then remove `run/friends/<friend_id>`.
    ///
    /// # Errors
    ///
    /// The friend id is unsafe, another running task service has a live task
    /// for the friend, or removing the folder fails.
    pub async fn erase_friend(&self, friend_id: &str) -> Result<(), TaskError> {
        let guard = self.begin_erase_friend(friend_id).await?;
        self.finish_erase_friend(guard).await
    }

    /// The friend's isolated folder.
    ///
    /// # Errors
    ///
    /// The friend id is not a safe single path component.
    pub fn friend_dir(&self, friend_id: &str) -> Result<PathBuf, TaskError> {
        validate_component(friend_id).map_err(|()| {
            TaskError::InvalidName(format!("friend id {friend_id:?} is not a safe folder name"))
        })?;
        Ok(self.inner.root.join("friends").join(friend_id))
    }

    /// Read a persisted task record.
    ///
    /// # Errors
    ///
    /// The ids are unsafe, the record is missing or unreadable, or its JSON is
    /// corrupt.
    pub fn read_record(&self, friend_id: &str, task_id: &str) -> Result<TaskRecord, TaskError> {
        validate_component(friend_id).map_err(|()| {
            TaskError::InvalidName(format!("friend id {friend_id:?} is not a safe folder name"))
        })?;
        validate_component(task_id).map_err(|()| {
            TaskError::InvalidName(format!("task id {task_id:?} is not a safe folder name"))
        })?;
        let friend = self.friend_dir(friend_id)?;
        verify_dir_secure(&self.inner.root)?;
        verify_dir_secure(&self.inner.root.join("friends"))?;
        verify_dir_secure(&friend)?;
        let records = friend.join("records");
        verify_dir_secure(&records)?;
        let path = records.join(format!("{task_id}.json"));
        let (mut file, _) = open_regular_nofollow(&path, "record")?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        serde_json::from_slice(&bytes).map_err(|e| TaskError::Record(e.to_string()))
    }

    /// Stop or kill a running task's process group for one friend.
    ///
    /// # Errors
    ///
    /// The friend and task are not currently registered as running.
    pub fn stop(&self, friend_id: &str, task_id: &str, mode: StopMode) -> Result<(), TaskError> {
        let key: TaskKey = (friend_id.to_string(), task_id.to_string());
        let coord = self
            .inner
            .coord
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(sender) = coord.stops.get(&key) else {
            return Err(TaskError::TaskNotFound(format!("{friend_id}/{task_id}")));
        };
        match mode {
            StopMode::Kill => sender.cancel(),
            StopMode::Stop => sender.stop(),
        }
        Ok(())
    }

    /// Stage inputs, run the task, copy results out, clean up work files and
    /// persist the terminal record.
    ///
    /// # Errors
    ///
    /// A name or path is unsafe, a limit is exceeded, the task already exists,
    /// or filesystem staging fails. Runner failures, timeouts and stops are
    /// returned as a terminal [`TaskRecord`].
    pub async fn run(&self, request: TaskRequest) -> Result<TaskRecord, TaskError> {
        self.run_controlled(request, TaskControl::new()).await
    }

    #[allow(clippy::too_many_lines)] // one entry point stages, runs, cleans and records
    pub(crate) async fn run_controlled(
        &self,
        request: TaskRequest,
        control: TaskControl,
    ) -> Result<TaskRecord, TaskError> {
        let TaskRequest {
            friend_id,
            task_id,
            text,
            agent,
            attachments: raw_attachments,
            timeout,
        } = request;

        validate_component(&friend_id).map_err(|()| {
            TaskError::InvalidName(format!("friend id {friend_id:?} is not a safe folder name"))
        })?;
        validate_component(&task_id).map_err(|()| {
            TaskError::InvalidName(format!("task id {task_id:?} is not a safe folder name"))
        })?;
        let friend_lock = self.friend_lock(&friend_id);
        let _friend_guard = friend_lock.read().await;
        if self
            .inner
            .coord
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .erasing
            .contains(&friend_id)
        {
            return Err(TaskError::AlreadyRunning(format!(
                "the friend {friend_id:?} is being erased"
            )));
        }

        if raw_attachments.len() > self.inner.limits.max_attachment_files {
            return Err(TaskError::LimitExceeded(format!(
                "attachment count {} exceeds {}",
                raw_attachments.len(),
                self.inner.limits.max_attachment_files
            )));
        }

        let mut seen = BTreeSet::new();
        let mut attachments = Vec::with_capacity(raw_attachments.len());
        let mut total_attachment_bytes: u64 = 0;
        for attachment in raw_attachments {
            let rel = validate_relative_path(&attachment.name)?;
            if !seen.insert(rel.clone()) {
                return Err(TaskError::DuplicateAttachment(attachment.name));
            }
            let len = u64::try_from(attachment.bytes.len()).map_err(|_| {
                TaskError::LimitExceeded("attachment size does not fit in u64".to_string())
            })?;
            if len > self.inner.limits.max_attachment_bytes {
                return Err(TaskError::LimitExceeded(format!(
                    "attachment {} is {len} bytes, exceeds {}",
                    attachment.name, self.inner.limits.max_attachment_bytes
                )));
            }
            total_attachment_bytes = match total_attachment_bytes.checked_add(len) {
                Some(total) if total <= self.inner.limits.max_attachment_total_bytes => total,
                _ => {
                    return Err(TaskError::LimitExceeded(format!(
                        "attachment total exceeds {} bytes",
                        self.inner.limits.max_attachment_total_bytes
                    )));
                }
            };
            attachments.push((rel, attachment.bytes));
        }

        let friend = self.ensure_friend_dir(&friend_id)?;
        let records_dir = friend.join("records");
        let results_dir = friend.join("results");
        let tasks_dir = friend.join("tasks");
        ensure_private_dir(&records_dir)?;
        ensure_private_dir(&results_dir)?;
        ensure_private_dir(&tasks_dir)?;
        let task_root = tasks_dir.join(&task_id);
        let record_path = records_dir.join(format!("{task_id}.json"));

        if record_path.exists() || task_root.exists() {
            return Err(TaskError::TaskExists(task_id));
        }

        let lock_path = records_dir.join(format!("{task_id}.lock"));
        let lock_file = match open_private_new_file(&lock_path) {
            Ok(file) => file,
            Err(TaskError::Io(err)) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(TaskError::TaskExists(task_id));
            }
            Err(err) => return Err(err),
        };
        if lock_file.try_lock().is_err() {
            return Err(TaskError::TaskExists(task_id));
        }
        let _reservation = Reservation {
            path: lock_path,
            file: Some(lock_file),
        };
        if record_path.exists() {
            return Err(TaskError::TaskExists(task_id));
        }

        match create_new_private_dir(&task_root) {
            Ok(()) => {}
            Err(TaskError::Io(err)) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(TaskError::TaskExists(task_id));
            }
            Err(err) => return Err(err),
        }

        let input_dir = task_root.join("input");
        let workspace = task_root.join("workspace");
        let output_dir = task_root.join("output");

        let staged = (|| -> Result<Vec<String>, TaskError> {
            ensure_private_dir(&input_dir)?;
            ensure_private_dir(&workspace)?;
            ensure_private_dir(&output_dir)?;
            let mut names = Vec::with_capacity(attachments.len());
            for (rel, bytes) in &attachments {
                let dest = contained_join(&input_dir, rel)?;
                ensure_relative_dirs(&input_dir, rel)?;
                let mut file = open_private_new_file(&dest)?;
                file.write_all(bytes)?;
                file.sync_all()?;
                names.push(rel.to_string_lossy().replace('\\', "/"));
            }
            Ok(names)
        })();
        let input_files = match staged {
            Ok(names) => names,
            Err(err) => {
                let _ = remove_dir_all_if_exists(&task_root);
                return Err(err);
            }
        };

        let mut record = TaskRecord {
            friend_id: friend_id.clone(),
            task_id: task_id.clone(),
            state: TaskState::Queued,
            input_files,
            result_files: Vec::new(),
            exit_code: None,
            error: None,
            error_code: None,
        };
        if let Err(err) = self.write_record(&record) {
            let _ = remove_dir_all_if_exists(&task_root);
            return Err(err);
        }

        let key: TaskKey = (friend_id.clone(), task_id.clone());
        {
            let mut coord = self
                .inner
                .coord
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if coord.erasing.contains(&friend_id) {
                drop(coord);
                let _ = remove_dir_all_if_exists(&task_root);
                return Err(TaskError::AlreadyRunning(format!(
                    "the friend {friend_id:?} is being erased"
                )));
            }
            if coord.stops.contains_key(&key) {
                drop(coord);
                let _ = remove_dir_all_if_exists(&task_root);
                return Err(TaskError::AlreadyRunning(format!("{friend_id}/{task_id}")));
            }
            coord.stops.insert(key.clone(), control.clone());
        }
        let _registration = StopRegistration {
            inner: &self.inner,
            key,
        };

        record.state = TaskState::Running;
        if let Err(err) = self.write_record(&record) {
            let _ = remove_dir_all_if_exists(&task_root);
            return Err(err);
        }

        let run_request = RunRequest {
            friend_id: friend_id.clone(),
            task_id: task_id.clone(),
            text,
            agent,
            workspace: workspace.clone(),
            input_dir,
            output_dir: output_dir.clone(),
        };

        let wait_fut = async {
            // Cleanup also polls this future. A stop between admission and
            // registration must never let that first poll start the runner.
            if control.requested().is_some() {
                return Err(TaskError::Runner("task stopped during startup".into()));
            }
            self.inner
                .runner
                .wait_controlled(run_request.clone(), control.clone())
                .await
        };
        tokio::pin!(wait_fut);

        let chosen = {
            let sleep = tokio::time::sleep(timeout);
            tokio::pin!(sleep);
            tokio::select! {
                biased;
                reason = control.wait_stop() => Chosen::Stop(match reason {
                    TaskStop::Stop => StopMode::Stop,
                    TaskStop::Cancel => StopMode::Kill,
                }),
                () = &mut sleep => {
                    control.cancel();
                    Chosen::Timeout
                },
                res = &mut wait_fut => Chosen::Done(res),
            }
        };

        let mut copy_results = false;
        match chosen {
            Chosen::Done(Ok(exit)) if exit.code == 0 => {
                record.state = TaskState::Succeeded;
                record.exit_code = Some(exit.code);
                copy_results = true;
            }
            Chosen::Done(Ok(exit)) => {
                record.state = TaskState::Failed;
                record.exit_code = Some(exit.code);
            }
            Chosen::Done(Err(err)) => {
                record.state = TaskState::Failed;
                record.error_code =
                    matches!(err, TaskError::SignInRequired).then(|| "sign_in_required".to_owned());
                record.error = Some(
                    match self.inner.runner.terminate_group(&run_request, true).await {
                        Ok(()) => err.to_string(),
                        Err(kill_err) => format!("{err}; error cleanup: {kill_err}"),
                    },
                );
            }
            Chosen::Timeout => {
                record.state = TaskState::TimedOut;
                if let Err(err) = self.inner.runner.terminate_group(&run_request, true).await {
                    record.error = Some(format!("timeout cleanup: {err}"));
                }
                match tokio::time::timeout(CLEANUP_WAIT, &mut wait_fut).await {
                    Ok(Err(err)) if reports_cleanup_failure(&err) => {
                        let detail = err.to_string();
                        record.error = Some(match record.error.take() {
                            Some(previous) => format!("{previous}; timeout cleanup: {detail}"),
                            None => format!("timeout cleanup: {detail}"),
                        });
                    }
                    Ok(_) => {}
                    Err(_) => {
                        let detail = "timeout cleanup did not finish in time".to_owned();
                        record.error = Some(match record.error.take() {
                            Some(previous) => format!("{previous}; {detail}"),
                            None => detail,
                        });
                    }
                }
            }
            Chosen::Stop(StopMode::Stop) => {
                match self.inner.runner.terminate_group(&run_request, false).await {
                    Ok(()) => {
                        match tokio::time::timeout(self.inner.stop_grace, &mut wait_fut).await {
                            Ok(Ok(exit)) => {
                                record.state = TaskState::Stopped;
                                record.exit_code = Some(exit.code);
                            }
                            Ok(Err(err)) => {
                                record.state = TaskState::Stopped;
                                record.error = Some(err.to_string());
                            }
                            Err(_) => {
                                record.state = TaskState::Killed;
                                if let Err(err) =
                                    self.inner.runner.terminate_group(&run_request, true).await
                                {
                                    record.error = Some(format!("stop cleanup: {err}"));
                                }
                                match tokio::time::timeout(CLEANUP_WAIT, &mut wait_fut).await {
                                    Ok(Err(err)) if reports_cleanup_failure(&err) => {
                                        record.error = Some(format!("stop cleanup: {err}"));
                                    }
                                    Ok(_) => {}
                                    Err(_) => {
                                        record.error =
                                            Some("stop cleanup did not finish in time".to_owned());
                                    }
                                }
                            }
                        }
                    }
                    Err(err) => {
                        record.state = TaskState::Failed;
                        record.error = Some(format!("stop failed: {err}"));
                    }
                }
            }
            Chosen::Stop(StopMode::Kill) => {
                record.state = TaskState::Killed;
                if let Err(err) = self.inner.runner.terminate_group(&run_request, true).await {
                    record.error = Some(format!("kill cleanup: {err}"));
                }
                match tokio::time::timeout(CLEANUP_WAIT, &mut wait_fut).await {
                    Ok(Err(err)) if reports_cleanup_failure(&err) => {
                        record.error = Some(format!("kill cleanup: {err}"));
                    }
                    Ok(_) => {}
                    Err(_) => {
                        let detail = "kill cleanup did not finish in time".to_owned();
                        record.error = Some(match record.error.take() {
                            Some(previous) => format!("{previous}; {detail}"),
                            None => detail,
                        });
                    }
                }
            }
        }

        let final_results = results_dir.join(&task_id);
        let staging_results = results_dir.join(format!(".staging-{task_id}"));

        if copy_results {
            match copy_results_out(&output_dir, &results_dir, &task_id, self.inner.limits) {
                Ok(files) => record.result_files = files,
                Err(err) => {
                    record.state = TaskState::Failed;
                    record.error = Some(format!("result copy refused: {err}"));
                    let _ = remove_dir_all_if_exists(&final_results);
                    let _ = remove_dir_all_if_exists(&staging_results);
                }
            }
        }

        let _ = remove_dir_all_if_exists(&task_root);
        if record.state != TaskState::Succeeded {
            let _ = remove_dir_all_if_exists(&final_results);
            let _ = remove_dir_all_if_exists(&staging_results);
        }

        if let Err(err) = self.write_record(&record) {
            let _ = remove_dir_all_if_exists(&final_results);
            let _ = remove_dir_all_if_exists(&staging_results);
            return Err(err);
        }
        Ok(record)
    }

    fn ensure_friend_dir(&self, friend_id: &str) -> Result<PathBuf, TaskError> {
        let friend = self.friend_dir(friend_id)?;
        ensure_private_dir(&self.inner.root)?;
        ensure_private_dir(&self.inner.root.join("friends"))?;
        ensure_private_dir(&friend)?;
        Ok(friend)
    }

    fn write_record(&self, record: &TaskRecord) -> Result<(), TaskError> {
        let friend = self.ensure_friend_dir(&record.friend_id)?;
        let records = friend.join("records");
        ensure_private_dir(&records)?;
        let path = records.join(format!("{}.json", record.task_id));
        let tmp = records.join(format!("{}.json.tmp", record.task_id));
        let bytes =
            serde_json::to_vec_pretty(record).map_err(|e| TaskError::Record(e.to_string()))?;
        let result = (|| -> Result<(), TaskError> {
            let mut file = open_private_replace_file(&tmp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            rename_replace(&tmp, &path)?;
            sync_directory(&records)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = remove_file_if_exists(&tmp);
        }
        result
    }
}

struct StopRegistration<'a> {
    inner: &'a Inner,
    key: TaskKey,
}

impl Drop for StopRegistration<'_> {
    fn drop(&mut self) {
        // A dropped wait cannot leave blocking inspection free to launch later.
        if let Some(control) = self
            .inner
            .coord
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stops
            .remove(&self.key)
        {
            control.cancel();
        }
    }
}

struct Reservation {
    path: PathBuf,
    file: Option<std::fs::File>,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = remove_file_if_exists(&self.path);
    }
}

/// Refuse to remove a friend folder while another task service still holds a
/// live task lock inside it.
fn verify_no_live_task_locks(friend: &Path) -> Result<(), TaskError> {
    let records = friend.join("records");
    let entries = match std::fs::read_dir(&records) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(TaskError::Io(err)),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if !name.to_string_lossy().ends_with(".lock") {
            continue;
        }
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(TaskError::UnsafePath(format!(
                "task lock is not a regular file: {}",
                path.display()
            )));
        }
        if batonly_relay_client::device_dir::is_locked(&path) {
            return Err(TaskError::AlreadyRunning(
                "a task of this friend is still running".to_owned(),
            ));
        }
    }
    Ok(())
}

fn remove_friend_dir(friend: &Path) -> Result<(), TaskError> {
    let meta = match std::fs::symlink_metadata(friend) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(TaskError::Io(err)),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(TaskError::UnsafePath(format!(
            "friend folder is not a plain folder: {}",
            friend.display()
        )));
    }
    remove_dir_all_if_exists(friend)?;
    if let Some(parent) = friend.parent() {
        sync_directory(parent)?;
    }
    Ok(())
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

fn validate_relative_path(name: &str) -> Result<PathBuf, TaskError> {
    if name.is_empty() || name.len() > 512 || name.contains('\0') || name.contains('\\') {
        return Err(TaskError::UnsafePath(name.to_string()));
    }
    let path = Path::new(name);
    if path.is_absolute() {
        return Err(TaskError::UnsafePath(name.to_string()));
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                let Some(part) = part.to_str() else {
                    return Err(TaskError::UnsafePath(name.to_string()));
                };
                if validate_component(part).is_err() {
                    return Err(TaskError::UnsafePath(name.to_string()));
                }
                out.push(part);
            }
            _ => return Err(TaskError::UnsafePath(name.to_string())),
        }
    }
    if out.as_os_str().is_empty() {
        return Err(TaskError::UnsafePath(name.to_string()));
    }
    Ok(out)
}

fn contained_join(base: &Path, rel: &Path) -> Result<PathBuf, TaskError> {
    let joined = base.join(rel);
    if !joined.starts_with(base) {
        return Err(TaskError::UnsafePath(rel.display().to_string()));
    }
    Ok(joined)
}

fn ensure_relative_dirs(base: &Path, rel: &Path) -> Result<(), TaskError> {
    let Some(parent) = rel.parent() else {
        return Ok(());
    };
    let mut current = base.to_path_buf();
    for component in parent.components() {
        if let Component::Normal(part) = component {
            let part = part
                .to_str()
                .ok_or_else(|| TaskError::UnsafePath(rel.display().to_string()))?;
            if validate_component(part).is_err() {
                return Err(TaskError::UnsafePath(rel.display().to_string()));
            }
            current.push(part);
            if !current.starts_with(base) {
                return Err(TaskError::UnsafePath(rel.display().to_string()));
            }
            ensure_private_dir(&current)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn create_private_dir_raw(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_private_dir_raw(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir(path)
}

#[cfg(unix)]
fn set_dir_private(dir: &std::fs::File) -> Result<(), TaskError> {
    use std::os::unix::fs::PermissionsExt;
    dir.set_permissions(std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(not(unix))]
struct DirHandle;

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)] // fallible signature beside the unix implementation
fn set_dir_private(_dir: &DirHandle) -> Result<(), TaskError> {
    Ok(())
}

#[cfg(unix)]
fn set_file_private(file: &std::fs::File) -> Result<(), TaskError> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)] // fallible signature beside the unix implementation
fn set_file_private(_file: &std::fs::File) -> Result<(), TaskError> {
    Ok(())
}

#[cfg(unix)]
fn open_dir_nofollow(path: &Path) -> Result<std::fs::File, TaskError> {
    use std::os::unix::fs::OpenOptionsExt;
    match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(dir) => Ok(dir),
        Err(err) if matches!(err.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {
            Err(TaskError::UnsafePath(format!(
                "directory is a symlink or not a directory: {}",
                path.display()
            )))
        }
        Err(err) => Err(TaskError::Io(err)),
    }
}

#[cfg(not(unix))]
fn open_dir_nofollow(path: &Path) -> Result<DirHandle, TaskError> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(TaskError::UnsafePath(format!(
            "directory is a symlink or not a directory: {}",
            path.display()
        )));
    }
    Ok(DirHandle)
}

fn verify_dir_secure(path: &Path) -> Result<(), TaskError> {
    open_dir_nofollow(path).map(|_| ())
}

fn ensure_private_dir(path: &Path) -> Result<(), TaskError> {
    match open_dir_nofollow(path) {
        Ok(dir) => {
            set_dir_private(&dir)?;
            Ok(())
        }
        Err(TaskError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {
            match create_private_dir_raw(path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(TaskError::Io(err)),
            }
            let dir = open_dir_nofollow(path)?;
            set_dir_private(&dir)?;
            Ok(())
        }
        Err(err) => Err(err),
    }
}

fn create_new_private_dir(path: &Path) -> Result<(), TaskError> {
    create_private_dir_raw(path)?;
    let dir = open_dir_nofollow(path)?;
    set_dir_private(&dir)?;
    Ok(())
}

fn map_nofollow_error(err: std::io::Error, path: &Path, what: &str) -> TaskError {
    #[cfg(unix)]
    if err.raw_os_error() == Some(libc::ELOOP) {
        return TaskError::UnsafePath(format!("symlink in {what}: {}", path.display()));
    }
    let _ = (path, what);
    TaskError::Io(err)
}

fn open_private_file(path: &Path, create_new: bool) -> Result<std::fs::File, TaskError> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    if create_new {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let file = options
        .open(path)
        .map_err(|err| map_nofollow_error(err, path, "file"))?;
    set_file_private(&file)?;
    Ok(file)
}

fn open_private_new_file(path: &Path) -> Result<std::fs::File, TaskError> {
    open_private_file(path, true)
}

fn open_private_replace_file(path: &Path) -> Result<std::fs::File, TaskError> {
    open_private_file(path, false)
}

#[cfg(unix)]
fn open_regular_nofollow(
    path: &Path,
    what: &str,
) -> Result<(std::fs::File, std::fs::Metadata), TaskError> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|err| map_nofollow_error(err, path, what))?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(TaskError::UnsafePath(format!(
            "not a regular file in {what}: {}",
            path.display()
        )));
    }
    Ok((file, meta))
}

#[cfg(not(unix))]
fn open_regular_nofollow(
    path: &Path,
    what: &str,
) -> Result<(std::fs::File, std::fs::Metadata), TaskError> {
    let link_meta = std::fs::symlink_metadata(path)?;
    if link_meta.file_type().is_symlink() {
        return Err(TaskError::UnsafePath(format!(
            "symlink in {what}: {}",
            path.display()
        )));
    }
    let file = std::fs::File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(TaskError::UnsafePath(format!(
            "not a regular file in {what}: {}",
            path.display()
        )));
    }
    Ok((file, meta))
}

#[cfg(not(windows))]
fn rename_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to)
}

#[cfg(windows)]
fn rename_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            std::fs::remove_file(to)?;
            std::fs::rename(from, to)
        }
        Err(err) => Err(err),
    }
}

#[cfg(unix)]
fn sync_directory(path: &Path) -> Result<(), TaskError> {
    let dir = open_dir_nofollow(path)?;
    match dir.sync_all() {
        Ok(()) => Ok(()),
        Err(err) if err.raw_os_error() == Some(libc::EINVAL) => Ok(()),
        Err(err) => Err(TaskError::Io(err)),
    }
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)] // fallible signature beside the unix implementation
fn sync_directory(_path: &Path) -> Result<(), TaskError> {
    Ok(())
}

fn copy_results_out(
    output_dir: &Path,
    results_root: &Path,
    task_id: &str,
    limits: TaskLimits,
) -> Result<Vec<String>, TaskError> {
    let staging = results_root.join(format!(".staging-{task_id}"));
    let final_dir = results_root.join(task_id);
    remove_dir_all_if_exists(&staging)?;
    remove_dir_all_if_exists(&final_dir)?;
    ensure_private_dir(output_dir)?;
    create_new_private_dir(&staging)?;

    let mut files = Vec::new();
    let mut entries = 0usize;
    let mut total_bytes = 0u64;
    let copied = copy_dir_contents(
        output_dir,
        output_dir,
        &staging,
        limits,
        &mut entries,
        &mut total_bytes,
        &mut files,
    );
    if let Err(err) = copied {
        let _ = remove_dir_all_if_exists(&staging);
        let _ = remove_dir_all_if_exists(&final_dir);
        return Err(err);
    }
    files.sort();
    if let Err(err) = rename_replace(&staging, &final_dir) {
        let _ = remove_dir_all_if_exists(&staging);
        let _ = remove_dir_all_if_exists(&final_dir);
        return Err(TaskError::Io(err));
    }
    sync_directory(results_root)?;
    Ok(files)
}

fn copy_dir_contents(
    root: &Path,
    dir: &Path,
    staging: &Path,
    limits: TaskLimits,
    entries: &mut usize,
    total_bytes: &mut u64,
    files: &mut Vec<String>,
) -> Result<(), TaskError> {
    verify_dir_secure(dir)?;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        *entries = entries
            .checked_add(1)
            .ok_or_else(|| TaskError::LimitExceeded("result entry count overflow".to_string()))?;
        if *entries > limits.max_result_entries {
            return Err(TaskError::LimitExceeded(format!(
                "result entries exceed {}",
                limits.max_result_entries
            )));
        }
        let file_type = entry.file_type()?;
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            return Err(TaskError::UnsafePath(
                name_os.to_string_lossy().into_owned(),
            ));
        };
        if validate_component(name).is_err() {
            return Err(TaskError::UnsafePath(name.to_string()));
        }
        let source = entry.path();
        let rel = source
            .strip_prefix(root)
            .map_err(|_| TaskError::UnsafePath(source.display().to_string()))?;
        let Some(rel_str) = rel.to_str() else {
            return Err(TaskError::UnsafePath(rel.display().to_string()));
        };
        let rel_safe = validate_relative_path(rel_str)?;
        let dest = contained_join(staging, &rel_safe)?;
        if file_type.is_symlink() {
            return Err(TaskError::UnsafePath(format!(
                "symlink in results: {}",
                rel_safe.display()
            )));
        }
        if file_type.is_dir() {
            ensure_private_dir(&dest)?;
            copy_dir_contents(root, &source, staging, limits, entries, total_bytes, files)?;
        } else if file_type.is_file() {
            let (mut source_file, meta) = open_regular_nofollow(&source, "results")?;
            let declared = meta.len();
            if declared > limits.max_result_bytes {
                return Err(TaskError::LimitExceeded(format!(
                    "result file {} is {declared} bytes, exceeds {}",
                    rel_safe.display(),
                    limits.max_result_bytes
                )));
            }
            if total_bytes
                .checked_add(declared)
                .is_none_or(|total| total > limits.max_result_total_bytes)
            {
                return Err(TaskError::LimitExceeded(format!(
                    "result total exceeds {} bytes",
                    limits.max_result_total_bytes
                )));
            }
            if let Some(parent) = dest.parent() {
                ensure_private_dir(parent)?;
            }
            let mut dest_file = open_private_new_file(&dest)?;
            let cap = limits.max_result_bytes.saturating_add(1);
            let mut limited = std::io::Read::take(&mut source_file, cap);
            let copied = std::io::copy(&mut limited, &mut dest_file)?;
            if copied > limits.max_result_bytes {
                return Err(TaskError::LimitExceeded(format!(
                    "result file {} exceeds {} bytes",
                    rel_safe.display(),
                    limits.max_result_bytes
                )));
            }
            let next_total = total_bytes
                .checked_add(copied)
                .ok_or_else(|| TaskError::LimitExceeded("result total overflow".to_string()))?;
            if next_total > limits.max_result_total_bytes {
                return Err(TaskError::LimitExceeded(format!(
                    "result total exceeds {} bytes",
                    limits.max_result_total_bytes
                )));
            }
            dest_file.sync_all()?;
            *total_bytes = next_total;
            files.push(rel_safe.to_string_lossy().replace('\\', "/"));
        } else {
            return Err(TaskError::UnsafePath(format!(
                "not a regular file: {}",
                rel_safe.display()
            )));
        }
    }
    Ok(())
}

fn remove_file_if_exists(path: &Path) -> Result<(), TaskError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(TaskError::Io(err)),
    }
}

fn remove_dir_all_if_exists(path: &Path) -> Result<(), TaskError> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(TaskError::Io(err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::VecDeque;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    use tokio::sync::watch;

    #[derive(Debug, Clone)]
    enum FakeScript {
        Output {
            path: String,
            bytes: Vec<u8>,
        },
        OutputMany {
            files: Vec<(String, Vec<u8>)>,
        },
        PartialOutputThenWait {
            path: String,
            bytes: Vec<u8>,
        },
        Fail(String),
        #[cfg(unix)]
        SymlinkResult {
            link: String,
            target: PathBuf,
        },
    }

    struct FakeRunner {
        scripts: Mutex<VecDeque<FakeScript>>,
        started: watch::Sender<usize>,
        exits: Mutex<HashMap<TaskKey, watch::Sender<Option<i32>>>>,
        kills: Mutex<Vec<(String, String, bool)>>,
        inputs: Mutex<Vec<(String, Vec<u8>)>>,
    }

    impl FakeRunner {
        fn new(script: FakeScript) -> Arc<Self> {
            Self::new_many(vec![script])
        }

        fn new_many(scripts: Vec<FakeScript>) -> Arc<Self> {
            let (started, _) = watch::channel(0);
            Arc::new(Self {
                scripts: Mutex::new(VecDeque::from(scripts)),
                started,
                exits: Mutex::new(HashMap::new()),
                kills: Mutex::new(Vec::new()),
                inputs: Mutex::new(Vec::new()),
            })
        }

        async fn wait_started(&self) {
            self.wait_started_count(1).await;
        }

        async fn wait_started_count(&self, count: usize) {
            let mut rx = self.started.subscribe();
            rx.wait_for(|started| *started >= count).await.unwrap();
        }

        fn release(&self, code: i32) {
            let senders = self
                .exits
                .lock()
                .unwrap()
                .values()
                .cloned()
                .collect::<Vec<_>>();
            for sender in senders {
                sender.send_replace(Some(code));
            }
        }

        fn kills(&self) -> Vec<(String, String, bool)> {
            self.kills.lock().unwrap().clone()
        }

        // Used by the Unix card-path happy-path test below; Windows is not
        // a supported Phase 3 box host.
        #[cfg(unix)]
        fn inputs(&self) -> Vec<(String, Vec<u8>)> {
            self.inputs.lock().unwrap().clone()
        }

        fn write_output(root: &Path, rel: &str, bytes: &[u8]) -> Result<(), TaskError> {
            let dest = root.join(rel);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(dest, bytes)?;
            Ok(())
        }
    }

    #[async_trait]
    impl TaskRunner for FakeRunner {
        async fn wait(&self, request: RunRequest) -> Result<RunnerExit, TaskError> {
            let script = self.scripts.lock().unwrap().pop_front();
            let mut auto_exit = false;
            match script {
                Some(FakeScript::Output { path, bytes }) => {
                    Self::write_output(&request.output_dir, &path, &bytes)?;
                    auto_exit = true;
                }
                Some(FakeScript::OutputMany { files }) => {
                    for (path, bytes) in files {
                        Self::write_output(&request.output_dir, &path, &bytes)?;
                    }
                    auto_exit = true;
                }
                Some(FakeScript::PartialOutputThenWait { path, bytes }) => {
                    Self::write_output(&request.output_dir, &path, &bytes)?;
                }
                Some(FakeScript::Fail(message)) => {
                    self.started.send_modify(|count| *count += 1);
                    return Err(TaskError::Runner(message));
                }
                #[cfg(unix)]
                Some(FakeScript::SymlinkResult { link, target }) => {
                    std::fs::create_dir_all(&request.output_dir)?;
                    symlink(&target, request.output_dir.join(link))?;
                    auto_exit = true;
                }
                None => {}
            }

            let mut inputs = Vec::new();
            collect_files(&request.input_dir, &request.input_dir, &mut inputs)?;
            *self.inputs.lock().unwrap() = inputs;

            let key: TaskKey = (request.friend_id.clone(), request.task_id.clone());
            let mut exit_rx = if auto_exit {
                None
            } else {
                let (exit_tx, exit_rx) = watch::channel(None);
                self.exits.lock().unwrap().insert(key, exit_tx);
                Some(exit_rx)
            };

            self.started.send_modify(|count| *count += 1);
            if auto_exit {
                return Ok(RunnerExit { code: 0 });
            }

            let Some(exit_rx) = exit_rx.as_mut() else {
                return Ok(RunnerExit { code: 0 });
            };
            loop {
                if let Some(code) = *exit_rx.borrow_and_update() {
                    return Ok(RunnerExit { code });
                }
                exit_rx
                    .changed()
                    .await
                    .map_err(|_| TaskError::Runner("fake exit channel closed".to_string()))?;
            }
        }

        async fn terminate_group(
            &self,
            request: &RunRequest,
            force: bool,
        ) -> Result<(), TaskError> {
            self.kills.lock().unwrap().push((
                request.friend_id.clone(),
                request.task_id.clone(),
                force,
            ));
            let key: TaskKey = (request.friend_id.clone(), request.task_id.clone());
            let sender = self.exits.lock().unwrap().get(&key).cloned();
            if let Some(sender) = sender {
                sender.send_replace(Some(if force { -9 } else { -15 }));
            }
            Ok(())
        }
    }

    fn collect_files(
        root: &Path,
        dir: &Path,
        files: &mut Vec<(String, Vec<u8>)>,
    ) -> Result<(), TaskError> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                collect_files(root, &path, files)?;
            } else {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .to_string();
                files.push((rel, std::fs::read(&path)?));
            }
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(())
    }

    fn request(
        friend_id: &str,
        task_id: &str,
        attachments: Vec<Attachment>,
        timeout: Duration,
    ) -> TaskRequest {
        TaskRequest {
            friend_id: friend_id.to_string(),
            task_id: task_id.to_string(),
            text: String::new(),
            agent: None,
            attachments,
            timeout,
        }
    }

    #[tokio::test]
    async fn stop_latched_before_registration_never_polls_the_runner() {
        let temp = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new(FakeScript::Fail("unexpected start".into()));
        let tasks = BoxTaskRun::new(temp.path(), runner.clone());
        let control = TaskControl::new();
        control.stop();
        let task = request("friend", "pending", vec![], Duration::from_secs(5));
        let record = tasks.run_controlled(task, control).await.unwrap();
        assert_eq!(record.state, TaskState::Stopped);
        assert_eq!(*runner.started.borrow(), 0);
        assert_eq!(runner.scripts.lock().unwrap().len(), 1);
    }

    // Phase 3 box task runs are supported on macOS and Linux only; Windows
    // is not a supported box host (its relative result paths use `\\`).
    #[cfg(unix)]
    #[tokio::test]
    async fn happy_path_copies_attachments_in_and_results_out() {
        let root = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new(FakeScript::Output {
            path: "nested/report.txt".to_string(),
            bytes: b"hello from task".to_vec(),
        });
        let engine = BoxTaskRun::new(root.path(), runner.clone());
        let record = engine
            .run(request(
                "alice",
                "task-1",
                vec![
                    Attachment {
                        name: "notes.txt".to_string(),
                        bytes: b"attached notes".to_vec(),
                    },
                    Attachment {
                        name: "docs/plan.md".to_string(),
                        bytes: b"# plan".to_vec(),
                    },
                ],
                Duration::from_secs(5),
            ))
            .await
            .unwrap();

        assert_eq!(record.state, TaskState::Succeeded);
        assert_eq!(record.exit_code, Some(0));
        assert!(record.error.is_none());
        assert_eq!(record.input_files, vec!["notes.txt", "docs/plan.md"]);
        assert_eq!(record.result_files, vec!["nested/report.txt"]);

        let friend = engine.friend_dir("alice").unwrap();
        let result_file = friend.join("results/task-1/nested/report.txt");
        assert_eq!(std::fs::read(&result_file).unwrap(), b"hello from task");
        assert!(!friend.join("tasks/task-1").exists());
        assert!(!friend.join("results/.staging-task-1").exists());
        assert!(!friend.join("records/task-1.lock").exists());

        let persisted = engine.read_record("alice", "task-1").unwrap();
        assert_eq!(persisted, record);

        let inputs = runner.inputs();
        assert_eq!(
            inputs,
            vec![
                ("docs/plan.md".to_string(), b"# plan".to_vec()),
                ("notes.txt".to_string(), b"attached notes".to_vec()),
            ]
        );
    }

    #[tokio::test]
    async fn timeout_kills_process_group_and_removes_partial_results() {
        let root = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new(FakeScript::PartialOutputThenWait {
            path: "partial.txt".to_string(),
            bytes: b"partial".to_vec(),
        });
        let engine = BoxTaskRun::new(root.path(), runner.clone());
        let record = engine
            .run(request("alice", "slow", vec![], Duration::from_millis(80)))
            .await
            .unwrap();

        assert_eq!(record.state, TaskState::TimedOut);
        assert!(record.error.is_none());
        assert_eq!(
            runner.kills(),
            vec![("alice".to_string(), "slow".to_string(), true)]
        );
        let friend = engine.friend_dir("alice").unwrap();
        assert!(!friend.join("tasks/slow").exists());
        assert!(!friend.join("results/slow").exists());
        assert!(!friend.join("results/.staging-slow").exists());
        assert!(!friend.join("results/slow/partial.txt").exists());
        assert_eq!(
            engine.read_record("alice", "slow").unwrap().state,
            TaskState::TimedOut
        );
    }

    #[tokio::test]
    async fn stop_is_graceful_and_kill_is_forced_with_group_cleanup() {
        let root = tempfile::tempdir().unwrap();

        let stop_runner = FakeRunner::new(FakeScript::PartialOutputThenWait {
            path: "partial.txt".to_string(),
            bytes: b"partial".to_vec(),
        });
        let stop_engine = BoxTaskRun::new(root.path(), stop_runner.clone());
        let stop_handle = {
            let engine = stop_engine.clone();
            tokio::spawn(async move {
                engine
                    .run(request("alice", "stopped", vec![], Duration::from_secs(5)))
                    .await
            })
        };
        stop_runner.wait_started().await;
        assert_eq!(
            stop_engine.read_record("alice", "stopped").unwrap().state,
            TaskState::Running
        );
        stop_engine
            .stop("alice", "stopped", StopMode::Stop)
            .unwrap();
        let stopped = stop_handle.await.unwrap().unwrap();
        assert_eq!(stopped.state, TaskState::Stopped);
        assert_eq!(stopped.exit_code, Some(-15));
        assert_eq!(
            stop_runner.kills(),
            vec![("alice".to_string(), "stopped".to_string(), false)]
        );
        let friend = stop_engine.friend_dir("alice").unwrap();
        assert!(!friend.join("tasks/stopped").exists());
        assert!(!friend.join("results/stopped").exists());

        let kill_runner = FakeRunner::new(FakeScript::PartialOutputThenWait {
            path: "partial.txt".to_string(),
            bytes: b"partial".to_vec(),
        });
        let kill_engine = BoxTaskRun::new(root.path(), kill_runner.clone());
        let kill_handle = {
            let engine = kill_engine.clone();
            tokio::spawn(async move {
                engine
                    .run(request("alice", "killed", vec![], Duration::from_secs(5)))
                    .await
            })
        };
        kill_runner.wait_started().await;
        kill_engine.stop("alice", "killed", StopMode::Kill).unwrap();
        let killed = kill_handle.await.unwrap().unwrap();
        assert_eq!(killed.state, TaskState::Killed);
        assert_eq!(killed.exit_code, None);
        assert_eq!(
            kill_runner.kills(),
            vec![("alice".to_string(), "killed".to_string(), true)]
        );
        assert!(!friend.join("tasks/killed").exists());
        assert!(!friend.join("results/killed").exists());
        assert!(!friend.join("results/.staging-killed").exists());
    }

    #[tokio::test]
    async fn stop_is_keyed_by_friend_and_task() {
        let root = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new_many(vec![
            FakeScript::PartialOutputThenWait {
                path: "alice.txt".to_string(),
                bytes: b"a".to_vec(),
            },
            FakeScript::PartialOutputThenWait {
                path: "bob.txt".to_string(),
                bytes: b"b".to_vec(),
            },
        ]);
        let engine = BoxTaskRun::new(root.path(), runner.clone());
        let alice_handle = {
            let engine = engine.clone();
            tokio::spawn(async move {
                engine
                    .run(request("alice", "shared", vec![], Duration::from_secs(5)))
                    .await
            })
        };
        let bob_handle = {
            let engine = engine.clone();
            tokio::spawn(async move {
                engine
                    .run(request("bob", "shared", vec![], Duration::from_secs(5)))
                    .await
            })
        };
        runner.wait_started_count(2).await;
        engine.stop("alice", "shared", StopMode::Stop).unwrap();
        let alice = alice_handle.await.unwrap().unwrap();
        assert_eq!(alice.state, TaskState::Stopped);
        assert_eq!(
            engine.read_record("bob", "shared").unwrap().state,
            TaskState::Running
        );
        assert!(matches!(
            engine.stop("carol", "shared", StopMode::Stop),
            Err(TaskError::TaskNotFound(_))
        ));
        engine.stop("bob", "shared", StopMode::Kill).unwrap();
        let bob = bob_handle.await.unwrap().unwrap();
        assert_eq!(bob.state, TaskState::Killed);
        assert_eq!(
            runner.kills(),
            vec![
                ("alice".to_string(), "shared".to_string(), false),
                ("bob".to_string(), "shared".to_string(), true),
            ]
        );
    }

    #[tokio::test]
    async fn concurrent_same_friend_task_is_rejected_atomically() {
        let root = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new(FakeScript::PartialOutputThenWait {
            path: "partial.txt".to_string(),
            bytes: b"partial".to_vec(),
        });
        let engine = BoxTaskRun::new(root.path(), runner.clone());
        let first_handle = {
            let engine = engine.clone();
            tokio::spawn(async move {
                engine
                    .run(request("alice", "same", vec![], Duration::from_secs(5)))
                    .await
            })
        };
        let second_handle = {
            let engine = engine.clone();
            tokio::spawn(async move {
                engine
                    .run(request("alice", "same", vec![], Duration::from_secs(5)))
                    .await
            })
        };
        runner.wait_started().await;
        tokio::task::yield_now().await;
        runner.release(0);
        let first = first_handle.await.unwrap();
        let second = second_handle.await.unwrap();
        let outcomes = [first, second];
        let succeeded = outcomes
            .iter()
            .filter(|outcome| matches!(outcome, Ok(record) if record.state == TaskState::Succeeded))
            .count();
        let rejected = outcomes
            .iter()
            .filter(|outcome| matches!(outcome, Err(TaskError::TaskExists(_))))
            .count();
        assert_eq!((succeeded, rejected), (1, 1));
        let friend = engine.friend_dir("alice").unwrap();
        assert!(!friend.join("records/same.lock").exists());
        assert!(friend.join("records/same.json").is_file());
    }

    #[tokio::test]
    async fn attachment_caps_are_enforced_before_staging() {
        let root = tempfile::tempdir().unwrap();
        let limits = TaskLimits {
            max_attachment_files: 2,
            max_attachment_bytes: 4,
            max_attachment_total_bytes: 6,
            ..TaskLimits::default()
        };
        let runner = FakeRunner::new(FakeScript::Output {
            path: "ok.txt".to_string(),
            bytes: b"ok".to_vec(),
        });
        let engine = BoxTaskRun::new_with_limits(root.path(), runner, limits);

        let too_many = engine
            .run(request(
                "alice",
                "too-many",
                vec![
                    Attachment {
                        name: "a.txt".to_string(),
                        bytes: b"a".to_vec(),
                    },
                    Attachment {
                        name: "b.txt".to_string(),
                        bytes: b"b".to_vec(),
                    },
                    Attachment {
                        name: "c.txt".to_string(),
                        bytes: b"c".to_vec(),
                    },
                ],
                Duration::from_secs(5),
            ))
            .await;
        assert!(matches!(too_many, Err(TaskError::LimitExceeded(_))));
        assert!(!engine.friend_dir("alice").unwrap().exists());

        let per_file = engine
            .run(request(
                "alice",
                "per-file",
                vec![Attachment {
                    name: "big.txt".to_string(),
                    bytes: b"12345".to_vec(),
                }],
                Duration::from_secs(5),
            ))
            .await;
        assert!(matches!(per_file, Err(TaskError::LimitExceeded(_))));
        assert!(!engine.friend_dir("alice").unwrap().exists());

        let total = engine
            .run(request(
                "alice",
                "total",
                vec![
                    Attachment {
                        name: "a.txt".to_string(),
                        bytes: b"1234".to_vec(),
                    },
                    Attachment {
                        name: "b.txt".to_string(),
                        bytes: b"5678".to_vec(),
                    },
                ],
                Duration::from_secs(5),
            ))
            .await;
        assert!(matches!(total, Err(TaskError::LimitExceeded(_))));
        assert!(!engine.friend_dir("alice").unwrap().exists());

        let boundary = engine
            .run(request(
                "alice",
                "boundary",
                vec![
                    Attachment {
                        name: "a.txt".to_string(),
                        bytes: b"1234".to_vec(),
                    },
                    Attachment {
                        name: "b.txt".to_string(),
                        bytes: b"56".to_vec(),
                    },
                ],
                Duration::from_secs(5),
            ))
            .await
            .unwrap();
        assert_eq!(boundary.state, TaskState::Succeeded);
    }

    #[tokio::test]
    async fn result_caps_are_enforced_and_partial_results_removed() {
        let root = tempfile::tempdir().unwrap();
        let limits = TaskLimits {
            max_result_entries: 2,
            max_result_bytes: 4,
            max_result_total_bytes: 6,
            ..TaskLimits::default()
        };
        let runner = FakeRunner::new_many(vec![
            FakeScript::OutputMany {
                files: vec![("big.txt".to_string(), b"12345".to_vec())],
            },
            FakeScript::OutputMany {
                files: vec![
                    ("a.txt".to_string(), b"1".to_vec()),
                    ("b.txt".to_string(), b"2".to_vec()),
                    ("c.txt".to_string(), b"3".to_vec()),
                ],
            },
            FakeScript::OutputMany {
                files: vec![
                    ("a.txt".to_string(), b"1234".to_vec()),
                    ("b.txt".to_string(), b"5678".to_vec()),
                ],
            },
        ]);
        let engine = BoxTaskRun::new_with_limits(root.path(), runner, limits);
        let friend = engine.friend_dir("alice").unwrap();
        for task_id in ["per-file", "too-many", "total"] {
            let record = engine
                .run(request("alice", task_id, vec![], Duration::from_secs(5)))
                .await
                .unwrap();
            assert_eq!(record.state, TaskState::Failed, "{task_id}");
            assert!(
                record
                    .error
                    .as_deref()
                    .is_some_and(|error| error.contains("limit exceeded")),
                "{task_id}"
            );
            assert!(!friend.join("tasks").join(task_id).exists());
            assert!(!friend.join("results").join(task_id).exists());
            assert!(
                !friend
                    .join("results")
                    .join(format!(".staging-{task_id}"))
                    .exists()
            );
        }
    }

    #[tokio::test]
    async fn failed_or_cancelled_task_cleans_partial_work_and_outputs() {
        let root = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new(FakeScript::PartialOutputThenWait {
            path: "partial.txt".to_string(),
            bytes: b"partial".to_vec(),
        });
        let engine = BoxTaskRun::new(root.path(), runner.clone());
        let handle = {
            let engine = engine.clone();
            tokio::spawn(async move {
                engine
                    .run(request("alice", "broken", vec![], Duration::from_secs(5)))
                    .await
            })
        };
        runner.wait_started().await;
        runner.release(7);
        let record = handle.await.unwrap().unwrap();
        assert_eq!(record.state, TaskState::Failed);
        assert_eq!(record.exit_code, Some(7));
        let friend = engine.friend_dir("alice").unwrap();
        assert!(!friend.join("tasks/broken").exists());
        assert!(!friend.join("results/broken").exists());
        assert!(!friend.join("results/.staging-broken").exists());
    }

    #[tokio::test]
    async fn runner_error_kills_process_group() {
        let root = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new(FakeScript::Fail("boom".to_string()));
        let engine = BoxTaskRun::new(root.path(), runner.clone());
        let record = engine
            .run(request("alice", "error", vec![], Duration::from_secs(5)))
            .await
            .unwrap();
        assert_eq!(record.state, TaskState::Failed);
        assert!(record.error.unwrap().contains("boom"));
        assert_eq!(
            runner.kills(),
            vec![("alice".to_string(), "error".to_string(), true)]
        );
        let friend = engine.friend_dir("alice").unwrap();
        assert!(!friend.join("tasks/error").exists());
        assert!(!friend.join("results/error").exists());
    }

    #[tokio::test]
    async fn record_writes_are_atomic_private_and_clean() {
        let root = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new(FakeScript::PartialOutputThenWait {
            path: "out.txt".to_string(),
            bytes: b"out".to_vec(),
        });
        let engine = BoxTaskRun::new(root.path(), runner.clone());
        let handle = {
            let engine = engine.clone();
            tokio::spawn(async move {
                engine
                    .run(request(
                        "alice",
                        "atomic",
                        vec![Attachment {
                            name: "notes.txt".to_string(),
                            bytes: b"hi".to_vec(),
                        }],
                        Duration::from_secs(5),
                    ))
                    .await
            })
        };
        runner.wait_started().await;
        let friend = engine.friend_dir("alice").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let task_root = friend.join("tasks/atomic");
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&friend), 0o700);
            assert_eq!(mode(&friend.join("records")), 0o700);
            assert_eq!(mode(&task_root.join("input")), 0o700);
            assert_eq!(mode(&task_root.join("input/notes.txt")), 0o600);
            assert_eq!(mode(&task_root.join("workspace")), 0o700);
            assert_eq!(mode(&task_root.join("output")), 0o700);
        }
        runner.release(0);
        let record = handle.await.unwrap().unwrap();
        assert_eq!(record.state, TaskState::Succeeded);
        assert_eq!(engine.read_record("alice", "atomic").unwrap(), record);
        assert!(!friend.join("records/atomic.json.tmp").exists());
        assert!(
            !std::fs::read_dir(friend.join("records"))
                .unwrap()
                .any(|entry| entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp"))
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&friend.join("results/atomic/out.txt")), 0o600);
            assert_eq!(mode(&friend.join("results/atomic")), 0o700);
            assert_eq!(mode(&friend.join("results")), 0o700);
            assert_eq!(mode(&friend.join("records/atomic.json")), 0o600);
        }
    }

    #[tokio::test]
    async fn final_record_write_failure_removes_copied_results() {
        let root = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new(FakeScript::PartialOutputThenWait {
            path: "out.txt".to_string(),
            bytes: b"out".to_vec(),
        });
        let engine = BoxTaskRun::new(root.path(), runner.clone());
        let handle = {
            let engine = engine.clone();
            tokio::spawn(async move {
                engine
                    .run(request(
                        "alice",
                        "write-fail",
                        vec![],
                        Duration::from_secs(5),
                    ))
                    .await
            })
        };
        runner.wait_started().await;
        let friend = engine.friend_dir("alice").unwrap();
        let tmp_blocker = friend.join("records/write-fail.json.tmp");
        std::fs::create_dir(&tmp_blocker).unwrap();
        runner.release(0);
        let result = handle.await.unwrap();
        assert!(matches!(result, Err(TaskError::Io(_))));
        assert!(!friend.join("results/write-fail").exists());
        assert!(!friend.join("results/.staging-write-fail").exists());
        assert!(!friend.join("tasks/write-fail").exists());
        assert_eq!(
            engine.read_record("alice", "write-fail").unwrap().state,
            TaskState::Running
        );
        assert!(!friend.join("records/write-fail.lock").exists());
    }

    #[tokio::test]
    async fn no_writes_outside_the_friend_folder() {
        let root = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new(FakeScript::Output {
            path: "ok.txt".to_string(),
            bytes: b"ok".to_vec(),
        });
        let engine = BoxTaskRun::new(root.path(), runner);

        let traversal_friend = engine
            .run(request("../escape", "task", vec![], Duration::from_secs(5)))
            .await;
        assert!(matches!(traversal_friend, Err(TaskError::InvalidName(_))));
        assert!(!root.path().join("escape").exists());

        let traversal_attachment = engine
            .run(request(
                "alice",
                "bad-attach",
                vec![Attachment {
                    name: "../escape.txt".to_string(),
                    bytes: b"nope".to_vec(),
                }],
                Duration::from_secs(5),
            ))
            .await;
        assert!(matches!(
            traversal_attachment,
            Err(TaskError::UnsafePath(_))
        ));
        assert!(!root.path().join("escape.txt").exists());
        assert!(!engine.friend_dir("alice").unwrap().exists());

        let absolute_attachment = engine
            .run(request(
                "alice",
                "abs-attach",
                vec![Attachment {
                    name: "/tmp/escape.txt".to_string(),
                    bytes: b"nope".to_vec(),
                }],
                Duration::from_secs(5),
            ))
            .await;
        assert!(matches!(absolute_attachment, Err(TaskError::UnsafePath(_))));
        assert!(!engine.friend_dir("alice").unwrap().exists());

        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            let secret = outside.path().join("secret.txt");
            std::fs::write(&secret, b"outside secret").unwrap();
            let link_runner = FakeRunner::new(FakeScript::SymlinkResult {
                link: "leak.txt".to_string(),
                target: secret.clone(),
            });
            let link_engine = BoxTaskRun::new(root.path(), link_runner);
            let record = link_engine
                .run(request("alice", "symlink", vec![], Duration::from_secs(5)))
                .await
                .unwrap();
            assert_eq!(record.state, TaskState::Failed);
            assert!(record.error.unwrap().contains("symlink"));
            assert_eq!(std::fs::read(&secret).unwrap(), b"outside secret");
            let alice = link_engine.friend_dir("alice").unwrap();
            assert!(!alice.join("results/symlink").exists());
            assert!(!alice.join("results/symlink/leak.txt").exists());
            assert!(!alice.join("tasks/symlink").exists());
            assert!(!root.path().join("leak.txt").exists());
            assert!(!root.path().join("results").exists());

            let outside_friend = tempfile::tempdir().unwrap();
            let friends = root.path().join("friends");
            std::fs::create_dir_all(&friends).unwrap();
            let evil = friends.join("evil");
            symlink(outside_friend.path(), &evil).unwrap();
            let result = engine
                .run(request("evil", "task", vec![], Duration::from_secs(5)))
                .await;
            assert!(matches!(result, Err(TaskError::UnsafePath(_))));
            assert_eq!(std::fs::read_dir(outside_friend.path()).unwrap().count(), 0);
        }
    }
}
