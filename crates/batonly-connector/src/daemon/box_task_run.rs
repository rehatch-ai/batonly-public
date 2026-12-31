//! Automatic task-run core: one isolated folder per friend, attachments in,
//! results out, a persisted task record, and a time limit with stop/kill
//! cleanup through a small runner seam.
//!
//! No real sandbox or agent runs here. [`TaskRunner`] is the seam a real
//! process-group runner implements; tests use a fake that records process
//! group termination.

use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::watch;

/// The default grace period between a graceful stop and a forced kill, and
/// between a forced kill and giving up on the runner's exit notification.
const DEFAULT_STOP_GRACE: Duration = Duration::from_millis(250);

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
    pub attachments: Vec<Attachment>,
    pub timeout: Duration,
}

/// What the runner receives for one task. Every path is inside the friend's
/// folder.
#[derive(Debug, Clone)]
pub struct RunRequest {
    pub friend_id: String,
    pub task_id: String,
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
    #[error("task already exists: {0}")]
    TaskExists(String),
    #[error("task is not running: {0}")]
    TaskNotFound(String),
    #[error("task is already running: {0}")]
    AlreadyRunning(String),
    #[error("runner failed: {0}")]
    Runner(String),
    #[error("record error: {0}")]
    Record(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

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

struct Inner {
    root: PathBuf,
    runner: Arc<dyn TaskRunner>,
    stop_grace: Duration,
    stops: Mutex<HashMap<String, watch::Sender<Option<StopMode>>>>,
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
        Self {
            inner: Arc::new(Inner {
                root: root.into(),
                runner,
                stop_grace,
                stops: Mutex::new(HashMap::new()),
            }),
        }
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
        let path = self
            .friend_dir(friend_id)?
            .join("records")
            .join(format!("{task_id}.json"));
        let bytes = std::fs::read(path)?;
        serde_json::from_slice(&bytes).map_err(|e| TaskError::Record(e.to_string()))
    }

    /// Stop or kill a running task's process group.
    ///
    /// # Errors
    ///
    /// The task is not currently registered as running.
    pub fn stop(&self, task_id: &str, mode: StopMode) -> Result<(), TaskError> {
        let stops = self
            .inner
            .stops
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(sender) = stops.get(task_id) else {
            return Err(TaskError::TaskNotFound(task_id.to_string()));
        };
        sender.send_replace(Some(mode));
        Ok(())
    }

    /// Stage inputs, run the task, copy results out, clean up work files and
    /// persist the terminal record.
    ///
    /// # Errors
    ///
    /// A name or path is unsafe, the task already exists, or filesystem
    /// staging fails. Runner failures, timeouts and stops are returned as a
    /// terminal [`TaskRecord`].
    #[allow(clippy::too_many_lines)] // one entry point stages, runs, cleans and records
    pub async fn run(&self, request: TaskRequest) -> Result<TaskRecord, TaskError> {
        validate_component(&request.friend_id).map_err(|()| {
            TaskError::InvalidName(format!(
                "friend id {:?} is not a safe folder name",
                request.friend_id
            ))
        })?;
        validate_component(&request.task_id).map_err(|()| {
            TaskError::InvalidName(format!(
                "task id {:?} is not a safe folder name",
                request.task_id
            ))
        })?;

        let mut seen = BTreeSet::new();
        let mut attachments = Vec::with_capacity(request.attachments.len());
        for attachment in &request.attachments {
            let rel = validate_relative_path(&attachment.name)?;
            if !seen.insert(rel.clone()) {
                return Err(TaskError::DuplicateAttachment(attachment.name.clone()));
            }
            attachments.push((rel, attachment.bytes.clone()));
        }

        let friend = self.friend_dir(&request.friend_id)?;
        let records_dir = friend.join("records");
        let results_dir = friend.join("results");
        let task_root = friend.join("tasks").join(&request.task_id);
        let record_path = records_dir.join(format!("{}.json", request.task_id));

        if record_path.exists() || task_root.exists() {
            return Err(TaskError::TaskExists(request.task_id.clone()));
        }

        std::fs::create_dir_all(&records_dir)?;
        std::fs::create_dir_all(&results_dir)?;
        std::fs::create_dir_all(&task_root)?;

        let input_dir = task_root.join("input");
        let workspace = task_root.join("workspace");
        let output_dir = task_root.join("output");

        let staged = (|| -> Result<Vec<String>, TaskError> {
            std::fs::create_dir_all(&input_dir)?;
            std::fs::create_dir_all(&workspace)?;
            std::fs::create_dir_all(&output_dir)?;
            let mut names = Vec::with_capacity(attachments.len());
            for (rel, bytes) in &attachments {
                let dest = contained_join(&input_dir, rel)?;
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&dest, bytes)?;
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
            friend_id: request.friend_id.clone(),
            task_id: request.task_id.clone(),
            state: TaskState::Queued,
            input_files,
            result_files: Vec::new(),
            exit_code: None,
            error: None,
        };
        if let Err(err) = self.write_record(&record) {
            let _ = remove_dir_all_if_exists(&task_root);
            return Err(err);
        }

        if self
            .inner
            .stops
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&request.task_id)
        {
            let _ = remove_dir_all_if_exists(&task_root);
            return Err(TaskError::AlreadyRunning(request.task_id.clone()));
        }

        let (stop_tx, mut stop_rx) = watch::channel(None);
        self.inner
            .stops
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(request.task_id.clone(), stop_tx);
        let _registration = StopRegistration {
            inner: &self.inner,
            task_id: request.task_id.clone(),
        };

        record.state = TaskState::Running;
        if let Err(err) = self.write_record(&record) {
            let _ = remove_dir_all_if_exists(&task_root);
            return Err(err);
        }

        let run_request = RunRequest {
            friend_id: request.friend_id.clone(),
            task_id: request.task_id.clone(),
            workspace: workspace.clone(),
            input_dir,
            output_dir: output_dir.clone(),
        };

        let wait_fut = self.inner.runner.wait(run_request.clone());
        tokio::pin!(wait_fut);

        let chosen = {
            let sleep = tokio::time::sleep(request.timeout);
            tokio::pin!(sleep);
            tokio::select! {
                res = &mut wait_fut => Chosen::Done(res),
                () = &mut sleep => Chosen::Timeout,
                changed = stop_rx.changed() => {
                    let _ = changed;
                    let mode = (*stop_rx.borrow()).unwrap_or(StopMode::Stop);
                    Chosen::Stop(mode)
                }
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
                record.error = Some(err.to_string());
            }
            Chosen::Timeout => {
                record.state = TaskState::TimedOut;
                if let Err(err) = self.inner.runner.terminate_group(&run_request, true).await {
                    record.error = Some(format!("timeout cleanup: {err}"));
                }
                let _ = tokio::time::timeout(self.inner.stop_grace, &mut wait_fut).await;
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
                                let _ = tokio::time::timeout(self.inner.stop_grace, &mut wait_fut)
                                    .await;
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
                let _ = tokio::time::timeout(self.inner.stop_grace, &mut wait_fut).await;
            }
        }

        let results_root = results_dir;
        let final_results = results_root.join(&request.task_id);
        let staging_results = results_root.join(format!(".staging-{}", request.task_id));

        if copy_results {
            match copy_results_out(&output_dir, &results_root, &request.task_id) {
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

        self.write_record(&record)?;
        Ok(record)
    }

    fn write_record(&self, record: &TaskRecord) -> Result<(), TaskError> {
        let friend = self.friend_dir(&record.friend_id)?;
        let records = friend.join("records");
        std::fs::create_dir_all(&records)?;
        let path = records.join(format!("{}.json", record.task_id));
        let bytes =
            serde_json::to_vec_pretty(record).map_err(|e| TaskError::Record(e.to_string()))?;
        std::fs::write(path, bytes)?;
        Ok(())
    }
}

struct StopRegistration<'a> {
    inner: &'a Inner,
    task_id: String,
}

impl Drop for StopRegistration<'_> {
    fn drop(&mut self) {
        self.inner
            .stops
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.task_id);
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

fn copy_results_out(
    output_dir: &Path,
    results_root: &Path,
    task_id: &str,
) -> Result<Vec<String>, TaskError> {
    let staging = results_root.join(format!(".staging-{task_id}"));
    let final_dir = results_root.join(task_id);
    remove_dir_all_if_exists(&staging)?;
    remove_dir_all_if_exists(&final_dir)?;
    std::fs::create_dir_all(&staging)?;

    let mut files = Vec::new();
    let copied = if output_dir.exists() {
        copy_dir_contents(output_dir, output_dir, &staging, &mut files)
    } else {
        Ok(())
    };
    if let Err(err) = copied {
        let _ = remove_dir_all_if_exists(&staging);
        let _ = remove_dir_all_if_exists(&final_dir);
        return Err(err);
    }
    files.sort();
    if let Err(err) = std::fs::rename(&staging, &final_dir) {
        let _ = remove_dir_all_if_exists(&staging);
        let _ = remove_dir_all_if_exists(&final_dir);
        return Err(TaskError::Io(err));
    }
    Ok(files)
}

fn copy_dir_contents(
    root: &Path,
    dir: &Path,
    staging: &Path,
    files: &mut Vec<String>,
) -> Result<(), TaskError> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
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
            std::fs::create_dir_all(&dest)?;
            copy_dir_contents(root, &source, staging, files)?;
        } else if file_type.is_file() {
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(&source, &dest)?;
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

    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    use tokio::sync::watch;

    #[derive(Debug, Clone)]
    enum FakeScript {
        Output { path: String, bytes: Vec<u8> },
        PartialOutputThenWait { path: String, bytes: Vec<u8> },
        Fail(String),
        SymlinkResult { link: String, target: PathBuf },
    }

    struct FakeRunner {
        script: Mutex<Option<FakeScript>>,
        started: watch::Sender<bool>,
        exit: watch::Sender<Option<i32>>,
        kills: Mutex<Vec<(String, bool)>>,
        inputs: Mutex<Vec<(String, Vec<u8>)>>,
    }

    impl FakeRunner {
        fn new(script: FakeScript) -> Arc<Self> {
            let (started, _) = watch::channel(false);
            let (exit, _) = watch::channel(None);
            Arc::new(Self {
                script: Mutex::new(Some(script)),
                started,
                exit,
                kills: Mutex::new(Vec::new()),
                inputs: Mutex::new(Vec::new()),
            })
        }

        async fn wait_started(&self) {
            let mut rx = self.started.subscribe();
            rx.wait_for(|started| *started).await.unwrap();
        }

        fn release(&self, code: i32) {
            self.exit.send_replace(Some(code));
        }

        fn kills(&self) -> Vec<(String, bool)> {
            self.kills.lock().unwrap().clone()
        }

        fn inputs(&self) -> Vec<(String, Vec<u8>)> {
            self.inputs.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl TaskRunner for FakeRunner {
        async fn wait(&self, request: RunRequest) -> Result<RunnerExit, TaskError> {
            let script = self.script.lock().unwrap().take();
            let mut auto_exit = false;
            match script {
                Some(FakeScript::Output { path, bytes }) => {
                    let dest = request.output_dir.join(&path);
                    if let Some(parent) = dest.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(dest, bytes)?;
                    auto_exit = true;
                }
                Some(FakeScript::PartialOutputThenWait { path, bytes }) => {
                    let dest = request.output_dir.join(&path);
                    if let Some(parent) = dest.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(dest, bytes)?;
                }
                Some(FakeScript::Fail(message)) => {
                    self.started.send_replace(true);
                    return Err(TaskError::Runner(message));
                }
                Some(FakeScript::SymlinkResult { link, target }) => {
                    std::fs::create_dir_all(&request.output_dir)?;
                    #[cfg(unix)]
                    symlink(&target, request.output_dir.join(link))?;
                    #[cfg(not(unix))]
                    let _ = (link, target);
                    auto_exit = true;
                }
                None => {}
            }

            let mut inputs = Vec::new();
            collect_files(&request.input_dir, &request.input_dir, &mut inputs)?;
            *self.inputs.lock().unwrap() = inputs;

            self.started.send_replace(true);
            if auto_exit {
                return Ok(RunnerExit { code: 0 });
            }

            let mut rx = self.exit.subscribe();
            loop {
                if let Some(code) = *rx.borrow_and_update() {
                    return Ok(RunnerExit { code });
                }
                rx.changed()
                    .await
                    .map_err(|_| TaskError::Runner("fake exit channel closed".to_string()))?;
            }
        }

        async fn terminate_group(
            &self,
            request: &RunRequest,
            force: bool,
        ) -> Result<(), TaskError> {
            self.kills
                .lock()
                .unwrap()
                .push((request.task_id.clone(), force));
            self.exit.send_replace(Some(if force { -9 } else { -15 }));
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
            attachments,
            timeout,
        }
    }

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
        assert_eq!(runner.kills(), vec![("slow".to_string(), true)]);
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
        stop_engine.stop("stopped", StopMode::Stop).unwrap();
        let stopped = stop_handle.await.unwrap().unwrap();
        assert_eq!(stopped.state, TaskState::Stopped);
        assert_eq!(stopped.exit_code, Some(-15));
        assert_eq!(stop_runner.kills(), vec![("stopped".to_string(), false)]);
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
        kill_engine.stop("killed", StopMode::Kill).unwrap();
        let killed = kill_handle.await.unwrap().unwrap();
        assert_eq!(killed.state, TaskState::Killed);
        assert_eq!(killed.exit_code, None);
        assert_eq!(kill_runner.kills(), vec![("killed".to_string(), true)]);
        assert!(!friend.join("tasks/killed").exists());
        assert!(!friend.join("results/killed").exists());
        assert!(!friend.join("results/.staging-killed").exists());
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

        let error_runner = FakeRunner::new(FakeScript::Fail("boom".to_string()));
        let error_engine = BoxTaskRun::new(root.path(), error_runner);
        let failed = error_engine
            .run(request("alice", "error", vec![], Duration::from_secs(5)))
            .await
            .unwrap();
        assert_eq!(failed.state, TaskState::Failed);
        assert!(failed.error.unwrap().contains("boom"));
        assert!(!friend.join("tasks/error").exists());
        assert!(!friend.join("results/error").exists());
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
        }
    }
}
