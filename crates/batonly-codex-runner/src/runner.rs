//! The headless Codex task runner.
//!
//! One run starts the installed Codex CLI as `codex exec` inside the box
//! launcher's prepared command. The child's environment is cleared and set
//! explicitly (per-friend `HOME`, `CODEX_HOME` and temporary folder, plus the
//! one loopback gate port as the proxy); the task text goes on stdin; the
//! answer is read from `--output-last-message` or parsed from the JSONL
//! events; result files are collected from the friend folder. A wall-clock
//! timeout or a [`RunControl::stop`] sends `SIGTERM` to the process group,
//! then `SIGKILL` after the grace period.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::sync::watch;

use crate::expiry::codex_credential_path;
use crate::fsutil::{
    atomic_write_0600, ensure_private_dir, harden_credential_file, reject_symlink,
    remove_if_exists, set_file_mode_private,
};
use batonly_sandbox::boxed::{
    AgentSpec, BoxError, BoxLauncher, BoxLimits, BoxRequest, CommandSpec, GatePort, NetworkGate,
    NoRealBoxGate, NoRealBoxLauncher, NoRealBoxSignIn, NoRealBoxSkills, SignIn, SignInContext,
    SignInState, Skills,
};
#[cfg(unix)]
use batonly_sandbox::process_tree::{
    TRACK_FAST_WINDOW, TRACK_INTERVAL_FAST, TRACK_INTERVAL_SLOW, TaskProcessTree,
};

static NEXT_RUN: AtomicU64 = AtomicU64::new(0);

enum Wait {
    Exited(io::Result<ExitStatus>),
    TimedOut,
    Cancelled,
}

const CODEX_CONFIG: &str = "# Per-friend Codex settings for Batonly. The outer box is the\n\
# boundary; Codex's own sandbox and approval prompts are off inside it.\n\
approval_policy = \"never\"\n\
sandbox_mode = \"danger-full-access\"\n\
project_doc_max_bytes = 0\n";

/// One input attachment for a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskFile {
    /// Plain file name (no folder, `..` or control characters).
    pub name: String,
    /// Opaque bytes; never executed.
    pub bytes: Vec<u8>,
}

/// One task for the Codex runner: text and files in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FriendTask {
    /// A-facing task ID, recorded only.
    pub task_id: String,
    /// Friend ID, recorded only.
    pub friend_id: String,
    /// This friend's task folder; the agent's working directory.
    pub friend_folder: PathBuf,
    /// This friend's settings home.
    pub settings_home: PathBuf,
    /// The sharing sign-in folder.
    pub sign_in_folder: PathBuf,
    /// The task text, passed to Codex on stdin.
    pub text: String,
    /// Attached files placed in the friend folder before the run.
    pub files: Vec<TaskFile>,
}

/// One result file collected from the friend folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputFile {
    /// Relative path inside the friend folder, with `/` separators.
    pub name: String,
    /// Opaque bytes.
    pub bytes: Vec<u8>,
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    /// The agent exited successfully and produced an answer.
    Completed,
    /// The wall-clock limit was reached and the process group was killed.
    TimedOut,
    /// The run was stopped through [`RunControl`].
    Cancelled,
    /// The agent failed or produced no usable answer.
    Failed,
}

/// The record returned with a task result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    /// A-facing task ID.
    pub task_id: String,
    /// Friend ID.
    pub friend_id: String,
    /// Agent name (`codex`).
    pub agent: String,
    /// Exit code when the process exited normally.
    pub exit_code: Option<i32>,
    /// How the run ended.
    pub outcome: RunOutcome,
    /// Wall-clock duration of the run in milliseconds.
    pub duration_ms: u64,
    /// Captured stdout (bounded).
    pub stdout: String,
    /// Captured stderr (bounded).
    pub stderr: String,
    /// Total stdout bytes before truncation.
    pub stdout_bytes: u64,
    /// Total stderr bytes before truncation.
    pub stderr_bytes: u64,
    /// Whether stdout or stderr was truncated.
    pub output_truncated: bool,
    /// Whether the wall clock was reached.
    pub timed_out: bool,
    /// Whether the run was stopped.
    pub stopped: bool,
    /// Loopback gate port used as the proxy.
    pub gate_port: u16,
    /// Number of switched-on skills copied into the per-friend settings home.
    pub skills: usize,
    /// Number of input files staged.
    pub files_in: usize,
    /// Number of result files collected.
    pub files_out: usize,
}

/// The answer, result files and record from one task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskResult {
    /// Codex's final answer text.
    pub answer: String,
    /// Result files collected from the friend folder.
    pub files: Vec<OutputFile>,
    /// Run metadata.
    pub record: RunRecord,
}

/// A stop handle for one run. Clone it and call [`Self::stop`] to cancel.
#[derive(Debug, Clone)]
pub struct RunControl {
    sender: watch::Sender<bool>,
}

impl RunControl {
    /// A fresh, not-stopped control.
    #[must_use]
    pub fn new() -> Self {
        let (sender, _receiver) = watch::channel(false);
        Self { sender }
    }

    /// Ask the running task to stop: the runner ends the whole process group.
    pub fn stop(&self) {
        let _ = self.sender.send(true);
    }

    /// Whether [`Self::stop`] has been called.
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        *self.sender.borrow()
    }

    fn subscribe(&self) -> watch::Receiver<bool> {
        self.sender.subscribe()
    }
}

impl Default for RunControl {
    fn default() -> Self {
        Self::new()
    }
}

/// Why a task did not produce a result.
#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    /// The box launcher refused or failed.
    #[error(transparent)]
    Box(#[from] BoxError),
    /// The network gate refused or failed.
    #[error("network gate failed: {0}")]
    Gate(String),
    /// The sign-in state or start failed.
    #[error("sign-in failed: {0}")]
    SignIn(String),
    /// The skills interface failed.
    #[error("skills failed: {0}")]
    Skills(String),
    /// No sign-in exists in the sharing folder; the owner must sign in first.
    #[error("sign-in is required in the sharing folder before a task can run")]
    SignInRequired,
    /// The sharing sign-in credential file is missing or a symbolic link.
    #[error("sign-in credential is missing or not a regular file: {0}")]
    SignInCredentialMissing(PathBuf),
    /// The sharing sign-in credential ownership or permissions are unsafe.
    #[error("sign-in credential permissions are unsafe at {path}: {reason}")]
    SignInCredentialPermissions {
        /// Credential path.
        path: PathBuf,
        /// Why it was refused or could not be tightened.
        reason: String,
    },
    /// The friend folder, settings home and sign-in folder are not separate
    /// isolated folders, or one is a symbolic link.
    #[error("invalid box layout: {0}")]
    InvalidLayout(String),
    /// An input file name, count or total is not acceptable.
    #[error("invalid input file: {0}")]
    InvalidInput(String),
    /// Too many input files for one task.
    #[error("too many input files: {count} exceeds {max}")]
    TooManyInputFiles {
        /// Number given.
        count: usize,
        /// Limit.
        max: usize,
    },
    /// One input file is too large.
    #[error("input file {name} is too large: {size} bytes exceeds {max}")]
    InputTooLarge {
        /// The file name.
        name: String,
        /// Size given.
        size: u64,
        /// Limit.
        max: usize,
    },
    /// A result file or result set exceeds its limit.
    #[error("result file limit exceeded: {0}")]
    OutputLimitExceeded(String),
    /// A file operation failed.
    #[error("{what}: {source}")]
    Io {
        /// What failed.
        what: String,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
    /// The agent process could not be started.
    #[error("failed to start agent: {0}")]
    Spawn(String),
    /// The agent exited with a non-zero status.
    #[error("agent exited with {status}: {stderr}")]
    AgentFailed {
        /// Process status text.
        status: String,
        /// Captured stdout.
        stdout: String,
        /// Captured stderr.
        stderr: String,
    },
    /// The agent produced no answer on a successful exit.
    #[error("agent produced no answer")]
    MissingAnswer,
    /// The wall-clock limit was reached and the process group was killed.
    #[error("agent timed out after {after:?}")]
    TimedOut {
        /// The configured wall-clock limit.
        after: Duration,
    },
    /// The run was stopped and the process group was killed.
    #[error("agent was stopped")]
    Cancelled,
}

fn io_error(what: impl Into<String>, source: io::Error) -> RunnerError {
    RunnerError::Io {
        what: what.into(),
        source,
    }
}

impl RunnerError {
    fn io(what: impl Into<String>, source: io::Error) -> Self {
        io_error(what, source)
    }
}

#[derive(Default)]
struct GateLeaseState {
    users: usize,
    port: Option<u16>,
}

/// A lease on the runner's shared gate. Dropping it releases the lease even
/// when a task future is cancelled or unwinds, so the gate cannot be left
/// open by a task that never reaches its explicit release.
struct GateLease<'a> {
    runner: &'a CodexRunner,
    port: u16,
    released: bool,
}

impl GateLease<'_> {
    fn port(&self) -> u16 {
        self.port
    }

    fn release(mut self) -> Result<(), BoxError> {
        self.released = true;
        self.runner.release_gate()
    }
}

impl Drop for GateLease<'_> {
    fn drop(&mut self) {
        if !self.released {
            self.released = true;
            let _ = self.runner.release_gate();
        }
    }
}

/// The headless Codex runner behind the X0 box interfaces.
pub struct CodexRunner {
    launcher: Arc<dyn BoxLauncher>,
    gate: Arc<dyn NetworkGate>,
    gate_state: Mutex<GateLeaseState>,
    sign_in: Arc<dyn SignIn>,
    skills: Arc<dyn Skills>,
    agent: AgentSpec,
    limits: BoxLimits,
    kill_grace: Duration,
}

impl CodexRunner {
    /// Build a runner around a real (or fake) box launcher, gateway, sign-in
    /// source and skills source.
    #[must_use]
    pub fn new(
        launcher: Arc<dyn BoxLauncher>,
        gate: Arc<dyn NetworkGate>,
        sign_in: Arc<dyn SignIn>,
        skills: Arc<dyn Skills>,
        program: PathBuf,
    ) -> Self {
        Self {
            launcher,
            gate,
            gate_state: Mutex::new(GateLeaseState::default()),
            sign_in,
            skills,
            agent: AgentSpec::codex(program),
            limits: BoxLimits::default(),
            kill_grace: Duration::from_secs(2),
        }
    }

    /// A runner that has no real box (fail closed): every task is refused
    /// before any process, gate or file is touched.
    #[must_use]
    pub fn refusing() -> Self {
        Self::new(
            Arc::new(NoRealBoxLauncher),
            Arc::new(NoRealBoxGate),
            Arc::new(NoRealBoxSignIn),
            Arc::new(NoRealBoxSkills),
            PathBuf::from("codex"),
        )
    }

    /// Override the agent specification (for example a pinned host list).
    #[must_use]
    pub fn with_agent(mut self, agent: AgentSpec) -> Self {
        self.agent = agent;
        self
    }

    /// Override the task limits.
    #[must_use]
    pub fn with_limits(mut self, limits: BoxLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Override how long the runner waits after `SIGTERM` before `SIGKILL`.
    #[must_use]
    pub fn with_kill_grace(mut self, grace: Duration) -> Self {
        self.kill_grace = grace;
        self
    }

    fn acquire_gate(&self) -> Result<u16, BoxError> {
        let mut state = self
            .gate_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.users == 0 {
            let port = self.gate.open(&self.agent.allowed_hosts)?.get();
            state.port = Some(port);
        }
        state.users += 1;
        state
            .port
            .ok_or_else(|| BoxError::Gate("network gate has no port".to_owned()))
    }

    fn release_gate(&self) -> Result<(), BoxError> {
        let mut state = self
            .gate_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.users == 0 {
            return Ok(());
        }
        state.users -= 1;
        if state.users == 0 {
            state.port = None;
            self.gate.close()
        } else {
            Ok(())
        }
    }

    fn acquire_gate_lease(&self) -> Result<GateLease<'_>, BoxError> {
        let port = self.acquire_gate()?;
        Ok(GateLease {
            runner: self,
            port,
            released: false,
        })
    }

    /// Run one task. The box readiness check runs first; when it refuses, no
    /// gate is opened, no file is written and no process is started.
    ///
    /// # Errors
    ///
    /// Returns [`RunnerError`] for a missing box, sign-in or credential,
    /// invalid layout or files, gate or skills failures, spawn errors, a
    /// non-zero agent exit, a timeout, a stop, or a missing answer.
    #[allow(clippy::too_many_lines)]
    pub async fn run_task(
        &self,
        task: FriendTask,
        control: RunControl,
    ) -> Result<TaskResult, RunnerError> {
        // Fail closed: ask the box launcher before touching anything.
        self.launcher.check_ready(&self.agent)?;

        let layout = Layout::validate(&task)?;
        let context = SignInContext {
            friend_folder: layout.friend_folder.clone(),
            settings_home: layout.settings_home.clone(),
            sign_in_folder: layout.sign_in_folder.clone(),
        };
        if self
            .sign_in
            .state(&context)
            .map_err(|e| RunnerError::SignIn(e.to_string()))?
            != SignInState::SignedIn
        {
            return Err(RunnerError::SignInRequired);
        }
        validate_input_files(&task.files, &self.limits)?;

        prepare_layout_dirs(&layout)?;
        let credential = codex_credential_path(&layout.sign_in_folder);
        let credential_meta = fs::symlink_metadata(&credential)
            .map_err(|_| RunnerError::SignInCredentialMissing(credential.clone()))?;
        if credential_meta.file_type().is_symlink() || !credential_meta.is_file() {
            return Err(RunnerError::SignInCredentialMissing(credential));
        }
        harden_credential_file(&credential).map_err(|e| {
            RunnerError::SignInCredentialPermissions {
                path: credential.clone(),
                reason: e.to_string(),
            }
        })?;

        let skill_count = stage_skills(self.skills.as_ref(), &layout.settings_home)?;
        prepare_credential_link(&credential, &layout.settings_home)?;
        write_codex_config(&layout.settings_home)?;

        let last_message = unique_last_message_path(&layout.settings_home);
        remove_if_exists(&last_message)
            .map_err(|e| RunnerError::io("removing old last-message file", e))?;

        let gate = self
            .acquire_gate_lease()
            .map_err(|e| RunnerError::Gate(e.to_string()))?;
        let gate_port = gate.port();
        let run_result = self
            .run_inside(
                &task,
                &layout,
                &last_message,
                gate_port,
                skill_count,
                control,
            )
            .await;

        let close_result = gate.release();
        let credential_result = sync_credential_after(&credential, &layout.settings_home);
        let temp_result = remove_if_exists(&last_message);

        match run_result {
            Ok(mut result) => {
                close_result.map_err(|e| RunnerError::Gate(e.to_string()))?;
                credential_result?;
                temp_result.map_err(|e| RunnerError::io("removing last-message file", e))?;
                result.record.files_in = task.files.len();
                Ok(result)
            }
            Err(error) => {
                let _ = close_result;
                let _ = credential_result;
                let _ = temp_result;
                Err(error)
            }
        }
    }

    /// Run one task with a fresh, never-stopped control.
    ///
    /// # Errors
    ///
    /// Same as [`Self::run_task`].
    pub async fn run_once(&self, task: FriendTask) -> Result<TaskResult, RunnerError> {
        self.run_task(task, RunControl::new()).await
    }

    #[allow(clippy::too_many_lines)]
    async fn run_inside(
        &self,
        task: &FriendTask,
        layout: &Layout,
        last_message: &Path,
        gate_port: u16,
        skill_count: usize,
        control: RunControl,
    ) -> Result<TaskResult, RunnerError> {
        let started = Instant::now();
        let input_snapshot = stage_inputs(&layout.friend_folder, &task.files)?;
        let env = build_env(&layout.settings_home, gate_port);
        let args = build_args(&layout.friend_folder, last_message);
        let command = CommandSpec {
            program: self.agent.program.clone(),
            args,
            env,
            cwd: layout.friend_folder.clone(),
        };
        let request = BoxRequest {
            agent: self.agent.clone(),
            friend_folder: layout.friend_folder.clone(),
            settings_home: layout.settings_home.clone(),
            sign_in_folder: layout.sign_in_folder.clone(),
            gate_port: GatePort::new(gate_port).map_err(|e| RunnerError::Gate(e.to_string()))?,
            limits: self.limits,
            skills_folder: Some(layout.settings_home.join("codex").join("skills")),
        };
        let prepared = self.launcher.prepare_task(request, command)?;

        let mut command_builder = tokio::process::Command::new(&prepared.command.program);
        command_builder
            .args(&prepared.command.args)
            .env_clear()
            .envs(&prepared.command.env)
            .current_dir(&prepared.command.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command_builder.process_group(0);
        let mut child = command_builder.spawn().map_err(|e| {
            RunnerError::Spawn(format!("{}: {e}", prepared.command.program.display()))
        })?;
        let pid = child.id();
        let tree = TreeGuard::new(pid);

        if let Some(mut stdin) = child.stdin.take() {
            let prompt = task.text.clone().into_bytes();
            tokio::spawn(async move {
                use tokio::io::AsyncWriteExt as _;
                let _ = stdin.write_all(&prompt).await;
                let _ = stdin.shutdown().await;
            });
        }

        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill().await;
            return Err(RunnerError::Spawn("child has no stdout pipe".to_owned()));
        };
        let Some(stderr) = child.stderr.take() else {
            let _ = child.kill().await;
            return Err(RunnerError::Spawn("child has no stderr pipe".to_owned()));
        };
        let stdout_state = Arc::new(Mutex::new(Capture::default()));
        let stderr_state = Arc::new(Mutex::new(Capture::default()));
        let output_cap = usize::try_from(self.limits.max_output_bytes).unwrap_or(usize::MAX);
        let mut out_task = tokio::spawn(drain(stdout, output_cap, Arc::clone(&stdout_state)));
        let mut err_task = tokio::spawn(drain(stderr, output_cap, Arc::clone(&stderr_state)));

        let stop_rx = control.subscribe();
        let deadline = tokio::time::sleep(self.limits.wall_clock);
        tokio::pin!(deadline);
        #[cfg(unix)]
        let outcome = {
            let started_waiting = Instant::now();
            loop {
                let track_sleep =
                    tokio::time::sleep(if started_waiting.elapsed() < TRACK_FAST_WINDOW {
                        TRACK_INTERVAL_FAST
                    } else {
                        TRACK_INTERVAL_SLOW
                    });
                tokio::pin!(track_sleep);
                tokio::select! {
                    status = child.wait() => break Wait::Exited(status),
                    () = &mut deadline => break Wait::TimedOut,
                    () = wait_for_stop(stop_rx.clone()) => break Wait::Cancelled,
                    () = &mut track_sleep => {
                        let _ = tree.track();
                    }
                }
            }
        };
        #[cfg(not(unix))]
        let outcome = tokio::select! {
            status = child.wait() => Wait::Exited(status),
            () = &mut deadline => Wait::TimedOut,
            () = wait_for_stop(stop_rx) => Wait::Cancelled,
        };

        let (status, timed_out, stopped) = match outcome {
            Wait::Exited(Ok(status)) => {
                // The leader is reaped, but a command it left in its process
                // group or tree must not outlive the task.
                if let Some(error) = tree.cleanup_after_exit().await.cleanup_error() {
                    drain_tasks(&mut out_task, &mut err_task).await;
                    return Err(RunnerError::io("cleaning up agent process tree", error));
                }
                (Some(status), false, false)
            }
            Wait::Exited(Err(e)) => {
                let cleanup_error = tree.cleanup_after_exit().await.cleanup_error();
                drain_tasks(&mut out_task, &mut err_task).await;
                if let Some(error) = cleanup_error {
                    return Err(RunnerError::io("cleaning up agent process tree", error));
                }
                return Err(RunnerError::io("waiting for agent", e));
            }
            Wait::TimedOut => {
                let cleanup_error = terminate_tree(&tree, &mut child, self.kill_grace)
                    .await
                    .cleanup_error();
                if let Some(error) = cleanup_error {
                    drain_tasks(&mut out_task, &mut err_task).await;
                    return Err(RunnerError::io(
                        "cleaning up timed-out agent process tree",
                        error,
                    ));
                }
                (None, true, false)
            }
            Wait::Cancelled => {
                let cleanup_error = terminate_tree(&tree, &mut child, self.kill_grace)
                    .await
                    .cleanup_error();
                if let Some(error) = cleanup_error {
                    drain_tasks(&mut out_task, &mut err_task).await;
                    return Err(RunnerError::io(
                        "cleaning up cancelled agent process tree",
                        error,
                    ));
                }
                (None, false, true)
            }
        };
        drain_tasks(&mut out_task, &mut err_task).await;

        if timed_out {
            return Err(RunnerError::TimedOut {
                after: self.limits.wall_clock,
            });
        }
        if stopped {
            return Err(RunnerError::Cancelled);
        }
        let Some(status) = status else {
            return Err(RunnerError::io(
                "waiting for agent",
                io::Error::other("agent produced no exit status"),
            ));
        };

        let stdout_capture = snapshot_capture(&stdout_state);
        let stderr_capture = snapshot_capture(&stderr_state);
        let stdout_text = String::from_utf8_lossy(&stdout_capture.kept).into_owned();
        let stderr_text = String::from_utf8_lossy(&stderr_capture.kept).into_owned();

        if !status.success() {
            return Err(RunnerError::AgentFailed {
                status: status.to_string(),
                stdout: stdout_text,
                stderr: stderr_text,
            });
        }

        let files = collect_output_files(&layout.friend_folder, &input_snapshot, &self.limits)?;
        let answer = extract_answer(last_message, &stdout_text)?;
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let record = RunRecord {
            task_id: task.task_id.clone(),
            friend_id: task.friend_id.clone(),
            agent: self.agent.name.clone(),
            exit_code: status.code(),
            outcome: RunOutcome::Completed,
            duration_ms,
            stdout: stdout_text,
            stderr: stderr_text,
            stdout_bytes: stdout_capture.total,
            stderr_bytes: stderr_capture.total,
            output_truncated: stdout_capture.truncated || stderr_capture.truncated,
            timed_out: false,
            stopped: false,
            gate_port,
            skills: skill_count,
            files_in: task.files.len(),
            files_out: files.len(),
        };
        Ok(TaskResult {
            answer,
            files,
            record,
        })
    }
}

#[async_trait::async_trait]
impl batonly_sandbox::boxed::TaskRunner for CodexRunner {
    async fn run(
        &self,
        _text: &str,
        _files: &[batonly_sandbox::boxed::TaskFile],
    ) -> Result<batonly_sandbox::boxed::TaskResult, BoxError> {
        Err(BoxError::Invalid(
            "per-task paths are required to run an agent".into(),
        ))
    }

    async fn run_task(
        &self,
        request: batonly_sandbox::boxed::TaskRunRequest,
        control: batonly_sandbox::boxed::TaskControl,
    ) -> Result<batonly_sandbox::boxed::TaskResult, BoxError> {
        let id = request.id.clone();
        let task = FriendTask {
            task_id: id.clone(),
            friend_id: request
                .context
                .friend_folder
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
            friend_folder: request.context.friend_folder,
            settings_home: request.context.settings_home,
            sign_in_folder: request.context.sign_in_folder,
            text: request.text,
            files: request
                .files
                .into_iter()
                .map(|file| TaskFile {
                    name: file.path,
                    bytes: file.bytes,
                })
                .collect(),
        };
        let run_control = RunControl::new();
        let stop_control = run_control.clone();
        let shared_control = control.clone();
        let bridge = tokio::spawn(async move {
            shared_control.wait_stop().await;
            stop_control.stop();
        });
        let result = self.run_task(task, run_control).await;
        bridge.abort();
        let result = result.map_err(|error| BoxError::Task(error.to_string()))?;
        let record_id = if id.is_empty() {
            result.record.task_id.clone()
        } else {
            id
        };
        Ok(batonly_sandbox::boxed::TaskResult {
            answer: result.answer,
            files: result
                .files
                .into_iter()
                .map(|file| batonly_sandbox::boxed::TaskFile::new(file.name, file.bytes))
                .collect(),
            record: batonly_sandbox::boxed::TaskRecord {
                id: record_id,
                summary: format!("{:?}", result.record.outcome),
            },
        })
    }
}

struct Layout {
    friend_folder: PathBuf,
    settings_home: PathBuf,
    sign_in_folder: PathBuf,
}

impl Layout {
    fn validate(task: &FriendTask) -> Result<Self, RunnerError> {
        let friend_folder = normalize_path(&task.friend_folder)?;
        let settings_home = normalize_path(&task.settings_home)?;
        let sign_in_folder = normalize_path(&task.sign_in_folder)?;
        let folders = [
            ("friend folder", &friend_folder),
            ("settings home", &settings_home),
            ("sign-in folder", &sign_in_folder),
        ];
        let resolved: Vec<PathBuf> = folders
            .iter()
            .map(|(name, path)| {
                resolve_box_path(path).map_err(|e| RunnerError::io(format!("resolving {name}"), e))
            })
            .collect::<Result<_, _>>()?;
        for (index, (name, path)) in folders.iter().enumerate() {
            match fs::symlink_metadata(path) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(RunnerError::InvalidLayout(format!(
                            "{name} is a symbolic link: {}",
                            path.display()
                        )));
                    }
                    if !meta.is_dir() {
                        return Err(RunnerError::InvalidLayout(format!(
                            "{name} is not a directory: {}",
                            path.display()
                        )));
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(RunnerError::io(format!("reading {name}"), error));
                }
            }
            for (offset, (other_name, other)) in folders.iter().enumerate().skip(index + 1) {
                let resolved_path = &resolved[index];
                let resolved_other = &resolved[offset];
                if path == other
                    || path.starts_with(other)
                    || other.starts_with(path)
                    || resolved_path == resolved_other
                    || resolved_path.starts_with(resolved_other)
                    || resolved_other.starts_with(resolved_path)
                {
                    return Err(RunnerError::InvalidLayout(format!(
                        "{name} and {other_name} must be separate and not contain each other"
                    )));
                }
            }
        }
        Ok(Self {
            friend_folder: resolved[0].clone(),
            settings_home: resolved[1].clone(),
            sign_in_folder: resolved[2].clone(),
        })
    }
}

fn normalize_path(path: &Path) -> Result<PathBuf, RunnerError> {
    let absolute = std::path::absolute(path)
        .map_err(|e| RunnerError::InvalidLayout(format!("{}: {e}", path.display())))?;
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return Err(RunnerError::InvalidLayout(format!(
                        "path escapes its root: {}",
                        path.display()
                    )));
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    Ok(out)
}

/// Resolves every existing ancestor of `path` and appends the missing tail,
/// so path checks, profiles and child environments all see one canonical form
/// across symlinked system roots (macOS `/var` and `/private/var`).
fn resolve_box_path(path: &Path) -> io::Result<PathBuf> {
    let mut existing = path.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match fs::canonicalize(&existing) {
            Ok(canonical) => {
                let mut out = plain_path(canonical);
                for part in tail.iter().rev() {
                    out.push(part);
                }
                return Ok(out);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let Some(name) = existing.file_name().map(std::ffi::OsStr::to_os_string) else {
                    return Ok(path.to_path_buf());
                };
                tail.push(name);
                if !existing.pop() {
                    return Ok(path.to_path_buf());
                }
            }
            Err(error) => return Err(error),
        }
    }
}

fn plain_path(path: PathBuf) -> PathBuf {
    if !cfg!(windows) {
        return path;
    }
    let Some(text) = path.to_str() else {
        return path;
    };
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return PathBuf::from(rest);
        }
    }
    path
}

fn validate_input_files(files: &[TaskFile], limits: &BoxLimits) -> Result<(), RunnerError> {
    if files.len() > limits.max_input_files {
        return Err(RunnerError::TooManyInputFiles {
            count: files.len(),
            max: limits.max_input_files,
        });
    }
    let mut seen = BTreeSet::new();
    let mut total = 0_usize;
    for file in files {
        validate_input_name(&file.name)?;
        if !seen.insert(file.name.clone()) {
            return Err(RunnerError::InvalidInput(format!(
                "duplicate input file name: {}",
                file.name
            )));
        }
        let size = u64::try_from(file.bytes.len()).unwrap_or(u64::MAX);
        if file.bytes.len() > limits.max_input_file_bytes {
            return Err(RunnerError::InputTooLarge {
                name: file.name.clone(),
                size,
                max: limits.max_input_file_bytes,
            });
        }
        total = total
            .checked_add(file.bytes.len())
            .ok_or_else(|| RunnerError::InvalidInput("input files total overflow".into()))?;
        if total > limits.max_total_input_bytes {
            return Err(RunnerError::InvalidInput(format!(
                "input files exceed the total limit of {} bytes: {total}",
                limits.max_total_input_bytes
            )));
        }
    }
    Ok(())
}

fn validate_input_name(name: &str) -> Result<(), RunnerError> {
    if name.is_empty()
        || name.len() > 255
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', '\0'])
        || name.chars().any(char::is_control)
    {
        return Err(RunnerError::InvalidInput(format!(
            "unsafe file name: {name:?}"
        )));
    }
    Ok(())
}

fn prepare_layout_dirs(layout: &Layout) -> Result<(), RunnerError> {
    ensure_private_dir(&layout.friend_folder)
        .map_err(|e| RunnerError::io("creating friend folder", e))?;
    ensure_private_dir(&layout.settings_home)
        .map_err(|e| RunnerError::io("creating settings home", e))?;
    for sub in ["home", "codex", "tmp"] {
        ensure_private_dir(&layout.settings_home.join(sub))
            .map_err(|e| RunnerError::io(format!("creating settings {sub}"), e))?;
    }
    Ok(())
}

fn stage_inputs(
    friend_folder: &Path,
    files: &[TaskFile],
) -> Result<BTreeMap<String, Vec<u8>>, RunnerError> {
    let mut snapshot = BTreeMap::new();
    for file in files {
        let target = friend_folder.join(&file.name);
        reject_symlink(&target)
            .map_err(|e| RunnerError::io(format!("checking input file {}", file.name), e))?;
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&target)
            .map_err(|e| RunnerError::io(format!("writing input file {}", file.name), e))?;
        output
            .write_all(&file.bytes)
            .map_err(|e| RunnerError::io(format!("writing input file {}", file.name), e))?;
        drop(output);
        set_file_mode_private(&target)
            .map_err(|e| RunnerError::io(format!("setting mode on input file {}", file.name), e))?;
        snapshot.insert(file.name.clone(), file.bytes.clone());
    }
    Ok(snapshot)
}

fn stage_skills(skills: &dyn Skills, settings_home: &Path) -> Result<usize, RunnerError> {
    let source = skills
        .switched_on_folder()
        .map_err(|e| RunnerError::Skills(e.to_string()))?;
    let codex_skills = settings_home.join("codex").join("skills");
    let agent_skills = settings_home.join("home").join(".agents").join("skills");
    for directory in [&codex_skills, &agent_skills] {
        if let Some(parent) = directory.parent() {
            ensure_private_dir(parent).map_err(|e| {
                RunnerError::Skills(format!("creating skills parent {}: {e}", parent.display()))
            })?;
        }
        clear_dir(directory)
            .map_err(|e| RunnerError::Skills(format!("clearing {}: {e}", directory.display())))?;
    }
    let Some(source) = source else {
        return Ok(0);
    };
    let source_meta = fs::symlink_metadata(&source).map_err(|e| {
        RunnerError::Skills(format!(
            "reading switched-on skills folder {}: {e}",
            source.display()
        ))
    })?;
    if source_meta.file_type().is_symlink() || !source_meta.is_dir() {
        return Err(RunnerError::Skills(format!(
            "switched-on skills path is not a real directory: {}",
            source.display()
        )));
    }
    let mut count = 0usize;
    copy_dir_contents(&source, &codex_skills, 0)
        .map_err(|e| RunnerError::Skills(format!("copying skills into settings home: {e}")))?;
    copy_dir_contents(&source, &agent_skills, 0).map_err(|e| {
        RunnerError::Skills(format!("copying agent skills into settings home: {e}"))
    })?;
    for entry in fs::read_dir(&source)
        .map_err(|e| RunnerError::Skills(format!("listing switched-on skills: {e}")))?
    {
        if entry.is_ok() {
            count += 1;
        }
    }
    Ok(count)
}

fn clear_dir(path: &Path) -> io::Result<()> {
    ensure_private_dir(path)?;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn copy_dir_contents(source: &Path, destination: &Path, depth: usize) -> io::Result<()> {
    if depth > 32 {
        return Err(io::Error::other("skills folder is nested too deeply"));
    }
    ensure_private_dir(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        let from = entry.path();
        let to = destination.join(&name);
        let meta = fs::symlink_metadata(&from)?;
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing a symbolic link in switched-on skills",
            ));
        }
        if meta.is_dir() {
            copy_dir_contents(&from, &to, depth + 1)?;
        } else if meta.is_file() {
            reject_symlink(&to)?;
            let bytes = fs::read(&from)?;
            fs::write(&to, bytes)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = meta.permissions().mode();
                let private = (mode & 0o111) | 0o600;
                fs::set_permissions(&to, fs::Permissions::from_mode(private))?;
            }
            #[cfg(not(unix))]
            set_file_mode_private(&to)?;
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing a special file in switched-on skills",
            ));
        }
    }
    Ok(())
}

fn prepare_credential_link(target: &Path, settings_home: &Path) -> Result<(), RunnerError> {
    let auth = settings_home.join("codex").join("auth.json");
    match fs::symlink_metadata(&auth) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                if symlink_points_to(&auth, target) {
                    return Ok(());
                }
                fs::remove_file(&auth)
                    .map_err(|e| RunnerError::io("removing stale credential link", e))?;
            } else if meta.is_file() {
                // A previous run may have replaced the link with a new file
                // on refresh; keep the newest copy before re-linking.
                let friend_newer = fs::metadata(&auth)
                    .and_then(|a| Ok((a.modified()?, fs::metadata(target)?.modified()?)))
                    .is_ok_and(|(friend, shared)| friend > shared);
                if friend_newer {
                    let bytes = fs::read(&auth)
                        .map_err(|e| RunnerError::io("reading per-friend credential", e))?;
                    validate_codex_auth_bytes(&bytes)
                        .map_err(|e| RunnerError::io("validating recovered credential", e))?;
                    atomic_write_0600(target, &bytes)
                        .map_err(|e| RunnerError::io("updating sharing credential", e))?;
                }
                fs::remove_file(&auth)
                    .map_err(|e| RunnerError::io("removing per-friend credential copy", e))?;
            } else {
                return Err(RunnerError::io(
                    "checking per-friend credential",
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("unexpected file type at {}", auth.display()),
                    ),
                ));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(RunnerError::io("checking per-friend credential", e)),
    }
    link_credential(target, &auth)
}

fn link_credential(target: &Path, auth: &Path) -> Result<(), RunnerError> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, auth)
            .map_err(|e| RunnerError::io("linking sharing credential into settings home", e))
    }
    #[cfg(not(unix))]
    {
        let bytes =
            fs::read(target).map_err(|e| RunnerError::io("reading sharing credential", e))?;
        atomic_write_0600(auth, &bytes)
            .map_err(|e| RunnerError::io("copying sharing credential into settings home", e))
    }
}

fn sync_credential_after(target: &Path, settings_home: &Path) -> Result<(), RunnerError> {
    let auth = settings_home.join("codex").join("auth.json");
    match fs::symlink_metadata(&auth) {
        Ok(meta) if meta.file_type().is_symlink() => {
            if symlink_points_to(&auth, target) {
                return Ok(());
            }
            fs::remove_file(&auth)
                .map_err(|e| RunnerError::io("removing stale credential link", e))?;
            link_credential(target, &auth)
        }
        Ok(meta) if meta.is_file() => {
            let bytes =
                fs::read(&auth).map_err(|e| RunnerError::io("reading refreshed credential", e))?;
            validate_codex_auth_bytes(&bytes)
                .map_err(|e| RunnerError::io("validating refreshed credential", e))?;
            atomic_write_0600(target, &bytes)
                .map_err(|e| RunnerError::io("writing refreshed sharing credential", e))?;
            fs::remove_file(&auth)
                .map_err(|e| RunnerError::io("removing refreshed per-friend credential", e))?;
            link_credential(target, &auth)
        }
        Ok(_) => Err(RunnerError::io(
            "checking per-friend credential",
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unexpected file type at {}", auth.display()),
            ),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(RunnerError::io("checking per-friend credential", e)),
    }
}

fn validate_codex_auth_bytes(bytes: &[u8]) -> io::Result<()> {
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("refreshed auth is not valid JSON: {error}"),
        )
    })?;
    crate::expiry::validate_codex_auth_value(&value).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("refreshed auth is not usable: {error}"),
        )
    })
}

fn symlink_points_to(link: &Path, target: &Path) -> bool {
    if fs::read_link(link).is_ok_and(|points| points == target) {
        return true;
    }
    match (fs::canonicalize(link), fs::canonicalize(target)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn write_codex_config(settings_home: &Path) -> Result<(), RunnerError> {
    let path = settings_home.join("codex").join("config.toml");
    reject_symlink(&path).map_err(|e| RunnerError::io("checking Codex config", e))?;
    atomic_write_0600(&path, CODEX_CONFIG.as_bytes())
        .map_err(|e| RunnerError::io("writing Codex config", e))
}

fn unique_last_message_path(settings_home: &Path) -> PathBuf {
    let nonce = NEXT_RUN.fetch_add(1, Ordering::Relaxed);
    settings_home.join("tmp").join(format!(
        "batonly-last-message-{}-{nonce}.txt",
        std::process::id()
    ))
}

fn build_env(settings_home: &Path, gate_port: u16) -> BTreeMap<OsString, OsString> {
    let home = settings_home.join("home");
    let codex_home = settings_home.join("codex");
    let tmp = settings_home.join("tmp");
    let proxy = format!("http://127.0.0.1:{gate_port}");
    let mut env = BTreeMap::new();
    let mut set = |key: &str, value: &str| {
        env.insert(OsString::from(key), OsString::from(value));
    };
    set(
        "PATH",
        "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
    );
    set("HOME", &home.to_string_lossy());
    set("USER", "batonly");
    set("LOGNAME", "batonly");
    set("LANG", "en_US.UTF-8");
    set("LC_ALL", "en_US.UTF-8");
    set("TMPDIR", &tmp.to_string_lossy());
    set("TMP", &tmp.to_string_lossy());
    set("TEMP", &tmp.to_string_lossy());
    set("CODEX_HOME", &codex_home.to_string_lossy());
    set("CODEX_CA_CERTIFICATE", "/private/etc/ssl/cert.pem");
    set("SSL_CERT_FILE", "/private/etc/ssl/cert.pem");
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        set(key, &proxy);
    }
    set("NO_PROXY", "");
    set("no_proxy", "");
    set("DISABLE_AUTOUPDATER", "1");
    set("CODEX_DISABLE_UPDATE_CHECK", "1");
    set("npm_config_update_notifier", "false");
    set("GIT_TERMINAL_PROMPT", "0");
    set("TERM", "dumb");
    env
}

fn build_args(friend_folder: &Path, last_message: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = Vec::new();
    for arg in [
        "exec",
        "--skip-git-repo-check",
        "--json",
        "--dangerously-bypass-approvals-and-sandbox",
        // Explicit flags reject unknown features instead of silently using
        // the account defaults. Never retry without these restrictions.
        "--strict-config",
        "--disable",
        "apps",
        "--disable",
        "plugins",
        "--disable",
        "remote_plugin",
        "--disable",
        "skill_mcp_dependency_install",
        "-c",
        "mcp_servers={}",
    ] {
        args.push(OsString::from(arg));
    }
    args.push(OsString::from("--cd"));
    args.push(friend_folder.as_os_str().to_os_string());
    args.push(OsString::from("--output-last-message"));
    args.push(last_message.as_os_str().to_os_string());
    // The task text goes on stdin, so it never appears in the process list.
    args.push(OsString::from("-"));
    args
}

#[derive(Clone, Default)]
struct Capture {
    kept: Vec<u8>,
    total: u64,
    truncated: bool,
}

async fn drain<R: AsyncRead + Unpin>(mut reader: R, max: usize, state: Arc<Mutex<Capture>>) {
    let mut buffer = [0u8; 8192];
    loop {
        let read = match reader.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        if let Ok(mut capture) = state.lock() {
            let read_u64 = u64::try_from(read).unwrap_or(u64::MAX);
            capture.total = capture.total.saturating_add(read_u64);
            if capture.kept.len() < max {
                let room = max - capture.kept.len();
                let take = read.min(room);
                capture.kept.extend_from_slice(&buffer[..take]);
            }
            if capture.total > u64::try_from(capture.kept.len()).unwrap_or(u64::MAX) {
                capture.truncated = true;
            }
        }
    }
}

fn snapshot_capture(state: &Arc<Mutex<Capture>>) -> Capture {
    state
        .lock()
        .map(|capture| capture.clone())
        .unwrap_or_default()
}

async fn drain_tasks(
    out_task: &mut tokio::task::JoinHandle<()>,
    err_task: &mut tokio::task::JoinHandle<()>,
) {
    let limit = Duration::from_secs(2);
    let drained = tokio::time::timeout(limit, async {
        let _ = (&mut *out_task).await;
        let _ = (&mut *err_task).await;
    })
    .await;
    if drained.is_err() {
        out_task.abort();
        err_task.abort();
    }
}

async fn wait_for_stop(mut receiver: watch::Receiver<bool>) {
    if *receiver.borrow() {
        return;
    }
    loop {
        if receiver.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
        if *receiver.borrow() {
            return;
        }
    }
}

#[cfg(unix)]
type CleanupResult = io::Result<()>;
#[cfg(not(unix))]
type CleanupResult = NoCleanup;

#[cfg(not(unix))]
struct NoCleanup;

trait CleanupOutcome {
    fn cleanup_error(self) -> Option<io::Error>;
}

#[cfg(unix)]
impl CleanupOutcome for io::Result<()> {
    fn cleanup_error(self) -> Option<io::Error> {
        self.err()
    }
}

#[cfg(not(unix))]
impl CleanupOutcome for NoCleanup {
    fn cleanup_error(self) -> Option<io::Error> {
        let _ = self;
        None
    }
}

struct TreeGuard {
    #[cfg(unix)]
    tree: Option<TaskProcessTree>,
}

impl TreeGuard {
    fn new(process_id: Option<u32>) -> Self {
        #[cfg(unix)]
        {
            Self {
                tree: process_id.map(TaskProcessTree::new),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = process_id;
            Self {}
        }
    }
}

#[cfg(unix)]
impl TreeGuard {
    fn request_stop(&self) -> CleanupResult {
        if let Some(tree) = &self.tree {
            return tree.request_stop();
        }
        Ok(())
    }

    async fn kill(&self) -> CleanupResult {
        if let Some(tree) = &self.tree {
            return tree.kill().await;
        }
        Ok(())
    }

    async fn cleanup_after_exit(&self) -> CleanupResult {
        if let Some(tree) = &self.tree {
            return tree.cleanup_after_exit().await;
        }
        Ok(())
    }

    fn track(&self) -> CleanupResult {
        if let Some(tree) = &self.tree {
            return tree.track();
        }
        Ok(())
    }

    fn kill_blocking(&self) -> CleanupResult {
        if let Some(tree) = &self.tree {
            return tree.kill_blocking();
        }
        Ok(())
    }
}

#[cfg(not(unix))]
impl TreeGuard {
    fn cleanup_after_exit(&self) -> std::future::Ready<CleanupResult> {
        let _ = self;
        std::future::ready(NoCleanup)
    }

    fn kill_blocking(&self) -> CleanupResult {
        let _ = self;
        NoCleanup
    }
}

impl Drop for TreeGuard {
    fn drop(&mut self) {
        let _ = self.kill_blocking();
    }
}

async fn terminate_tree(
    tree: &TreeGuard,
    child: &mut tokio::process::Child,
    grace: Duration,
) -> CleanupResult {
    #[cfg(unix)]
    {
        let _ = tree.request_stop();
        let exited = wait_until_exit(child, grace).await;
        let cleanup = tree.kill().await;
        if !exited {
            let _ = child.start_kill();
            let _ = wait_until_exit(child, Duration::from_secs(2)).await;
        }
        cleanup
    }
    #[cfg(not(unix))]
    {
        let _ = tree;
        let _ = grace;
        let _ = child.start_kill();
        let _ = wait_until_exit(child, Duration::from_secs(2)).await;
        NoCleanup
    }
}

async fn wait_until_exit(child: &mut tokio::process::Child, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {
                if tokio::time::Instant::now() >= deadline {
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(_) => return false,
        }
    }
}

fn collect_output_files(
    friend_folder: &Path,
    inputs: &BTreeMap<String, Vec<u8>>,
    limits: &BoxLimits,
) -> Result<Vec<OutputFile>, RunnerError> {
    let mut files = Vec::new();
    let mut total = 0usize;
    let mut pending = vec![(PathBuf::new(), friend_folder.to_path_buf())];
    while let Some((relative, absolute)) = pending.pop() {
        let entries =
            fs::read_dir(&absolute).map_err(|e| RunnerError::io("reading friend folder", e))?;
        for entry in entries {
            let entry = entry.map_err(|e| RunnerError::io("reading friend folder entry", e))?;
            let file_type = entry
                .file_type()
                .map_err(|e| RunnerError::io("reading friend folder entry type", e))?;
            // Never follow a symbolic link out of the friend folder.
            if file_type.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let child_relative = relative.join(&name);
            if file_type.is_dir() {
                pending.push((child_relative, entry.path()));
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let bytes =
                fs::read(entry.path()).map_err(|e| RunnerError::io("reading result file", e))?;
            let relative_text = relative_name(&child_relative)?;
            if inputs
                .get(&relative_text)
                .is_some_and(|input| input.as_slice() == bytes.as_slice())
            {
                continue;
            }
            if files.len() >= limits.max_output_files {
                return Err(RunnerError::OutputLimitExceeded(format!(
                    "more than {} result files",
                    limits.max_output_files
                )));
            }
            if bytes.len() > limits.max_output_file_bytes {
                return Err(RunnerError::OutputLimitExceeded(format!(
                    "{} is {} bytes, over the {} byte per-file limit",
                    relative_text,
                    bytes.len(),
                    limits.max_output_file_bytes
                )));
            }
            total = total.saturating_add(bytes.len());
            if total > limits.max_total_output_bytes {
                return Err(RunnerError::OutputLimitExceeded(format!(
                    "result files total more than {} bytes",
                    limits.max_total_output_bytes
                )));
            }
            files.push(OutputFile {
                name: relative_text,
                bytes,
            });
        }
    }
    files.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(files)
}

fn relative_name(path: &Path) -> Result<String, RunnerError> {
    let mut pieces = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(piece) => {
                let text = piece.to_str().ok_or_else(|| {
                    RunnerError::InvalidInput("result file name is not UTF-8".to_owned())
                })?;
                pieces.push(text);
            }
            _ => {
                return Err(RunnerError::InvalidInput(
                    "result file path is not relative".to_owned(),
                ));
            }
        }
    }
    Ok(pieces.join("/"))
}

fn extract_answer(last_message: &Path, stdout: &str) -> Result<String, RunnerError> {
    // Never follow a symbolic link planted at the last-message path: the
    // path lives where the boxed agent can write, and the runner reads it
    // outside the box.
    if fs::symlink_metadata(last_message).is_ok_and(|meta| meta.is_file())
        && let Ok(bytes) = fs::read(last_message)
    {
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let trimmed = text.trim_end_matches(['\r', '\n']);
        if !trimmed.trim().is_empty() {
            return Ok(trimmed.to_owned());
        }
    }
    let mut answer: Option<String> = None;
    for line in stdout.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if let Some(text) = answer_text(&value)
            && !text.trim().is_empty()
        {
            answer = Some(text);
        }
    }
    answer.ok_or(RunnerError::MissingAnswer)
}

fn answer_text(value: &serde_json::Value) -> Option<String> {
    let kind = value.get("type").and_then(serde_json::Value::as_str);
    match kind {
        Some("agent_message" | "assistant_message") => {
            return value
                .get("text")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
        }
        Some("item.completed" | "item_completed") => {
            let item = value.get("item")?;
            return item_text(item);
        }
        Some("message")
            if value.get("role").and_then(serde_json::Value::as_str) == Some("assistant") =>
        {
            return message_text(value);
        }
        _ => {}
    }
    if let Some(item) = value.get("item") {
        return item_text(item);
    }
    None
}

fn item_text(item: &serde_json::Value) -> Option<String> {
    let kind = item.get("type").and_then(serde_json::Value::as_str);
    if matches!(
        kind,
        Some("agent_message" | "assistant_message" | "message")
    ) {
        return message_text(item);
    }
    None
}

fn message_text(value: &serde_json::Value) -> Option<String> {
    if let Some(text) = value.get("text").and_then(serde_json::Value::as_str) {
        return Some(text.to_owned());
    }
    if let Some(text) = value.get("content").and_then(serde_json::Value::as_str) {
        return Some(text.to_owned());
    }
    let parts = value.get("content")?.as_array()?;
    let mut out = String::new();
    for part in parts {
        if let Some(text) = part.get("text").and_then(serde_json::Value::as_str) {
            out.push_str(text);
        }
    }
    if out.is_empty() { None } else { Some(out) }
}
