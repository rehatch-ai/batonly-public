//! Headless Claude Code runner: prepares the friend's box inputs, starts the
//! installed `claude` CLI inside the box, enforces the wall-clock limit and
//! cancellation, captures the answer/files/record and tears everything down.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use batonly_sandbox::boxed::TaskControl;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::credentials::{
    ShareOutcome, credentials_path, now_unix_ms, prepare_credentials, read_token_expiry,
    sync_credentials_after,
};
use crate::parse::{ParsedOutput, parse_stream_json};
use batonly_sandbox::boxed::{
    AgentSpec, BoxError, BoxLauncher, BoxLimits, BoxRequest, CommandSpec, GatePort, NetworkGate,
    NoRealBoxGate, NoRealBoxLauncher, NoRealBoxSignIn, PreparedBox, SignIn, SignInContext,
    SignInState, Skills,
};
#[cfg(unix)]
use batonly_sandbox::process_tree::{
    TRACK_FAST_WINDOW, TRACK_INTERVAL_FAST, TRACK_INTERVAL_SLOW, TaskProcessTree,
};

/// Claude Code headless arguments: print mode, stream JSON, verbose (required
/// with `--output-format stream-json` in print mode), and permission prompts
/// off. Only the isolated task home supplies skills. Ignore project settings,
/// disable hooks and connectors, and exclude built-in account operations.
pub const CLAUDE_ARGS: &[&str] = &[
    "-p",
    "--output-format",
    "stream-json",
    "--verbose",
    "--dangerously-skip-permissions",
    "--setting-sources",
    "user",
    "--settings",
    r#"{"disableAllHooks":true,"disableClaudeAiConnectors":true}"#,
    "--strict-mcp-config",
    "--tools",
    "Bash,Edit,Glob,Grep,NotebookEdit,Read,Skill,WebSearch,Write",
];

/// How long `stop` waits after SIGTERM before SIGKILL.
const STOP_GRACE: Duration = Duration::from_millis(250);
/// How long result capture waits for pipe readers after the child is gone.
const DRAIN_WAIT: Duration = Duration::from_secs(3);

/// One attached input file or returned result file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskFile {
    /// Relative path inside the friend's task folder, with `/` separators.
    pub name: String,
    /// File contents.
    pub bytes: Vec<u8>,
}

/// The three per-task folders, kept separate so the friend's task folder
/// never contains the settings home or the sharing sign-in folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoxContext {
    /// Friend task folder (the agent's working directory).
    pub friend_folder: PathBuf,
    /// Per-friend settings home.
    pub settings_home: PathBuf,
    /// Sharing sign-in folder.
    pub sign_in_folder: PathBuf,
}

/// One task handed to the runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRequest {
    /// Installed agent to run.
    pub agent: AgentSpec,
    /// Per-task folders.
    pub context: BoxContext,
    /// Task text, sent to the CLI on stdin (not in argv).
    pub text: String,
    /// Input files copied into the friend folder before start.
    pub files: Vec<TaskFile>,
    /// Optional override of the box's wall-clock limit.
    pub timeout: Option<Duration>,
}

/// Final state of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// The CLI exited zero and reported a successful result.
    Completed,
    /// The CLI failed, exited non-zero or reported an error result.
    Failed,
    /// The wall-clock limit fired and the process group was killed.
    TimedOut,
    /// The caller cancelled or stopped the run and the process group was
    /// killed.
    Cancelled,
}

/// Record returned with every task result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    /// Runner name (`claude`).
    pub runner: String,
    /// How the run ended.
    pub status: RunStatus,
    /// Exit code of the CLI, when it exited.
    pub exit_code: Option<i32>,
    /// Wall-clock run time in milliseconds.
    pub duration_ms: u64,
    /// Model reported by the CLI.
    pub model: Option<String>,
    /// Session id reported by the CLI.
    pub session_id: Option<String>,
    /// Usage object from the result event.
    pub usage: Option<Value>,
    /// Cost reported by the result event.
    pub total_cost_usd: Option<f64>,
    /// Number of turns reported by the result event.
    pub num_turns: Option<u64>,
    /// Tool names used by assistant events.
    pub tools_used: Vec<String>,
    /// Number of stream-json events parsed.
    pub event_count: usize,
    /// Answer length in bytes.
    pub answer_bytes: usize,
    /// Names of result files returned (created or changed in the friend
    /// folder).
    pub output_files: Vec<String>,
    /// Captured stderr (capped by `max_output_bytes`).
    pub stderr: String,
    /// Whether stdout hit the capture cap.
    pub stdout_truncated: bool,
    /// Whether stderr hit the capture cap.
    pub stderr_truncated: bool,
    /// Stored token expiry before the run, Unix milliseconds.
    pub token_expires_at_ms: Option<u64>,
    /// Whether the stored access token was expired before the run. The CLI
    /// refreshes it through the gate; this is diagnostic for P7.
    pub token_expired_before_run: bool,
    /// Failure message, when not completed.
    pub error: Option<String>,
}

/// Completed task: answer, result files and record.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskResult {
    /// Final answer text from the CLI's result event.
    pub answer: String,
    /// Files created or changed in the friend folder during the run.
    pub files: Vec<TaskFile>,
    /// Run metadata.
    pub record: RunRecord,
    file_calls: crate::parse::FileCalls,
    cwd: PathBuf,
}

impl TaskResult {
    /// Whether a successful Read of the source completed before a successful
    /// Write to the target started. Relative paths resolve against the task folder.
    #[must_use]
    pub fn read_then_write(&self, source: &Path, target: &Path) -> bool {
        self.file_calls.read_then_write(&self.cwd, source, target)
    }
}

/// Why a task did not complete.
#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    /// No real box is available; the runner refused to start.
    #[error("{0}")]
    BoxUnavailable(String),
    /// The box launcher failed after the readiness check.
    #[error("box launcher failed: {0}")]
    BoxFailed(String),
    /// The installed CLI is missing or not executable.
    #[error("claude CLI not available: {0}")]
    CliNotAvailable(String),
    /// The request was invalid (bad paths, names, limits or timeout).
    #[error("invalid task request: {0}")]
    InvalidRequest(String),
    /// The sharing folder has no sign-in; X3's start must be run first.
    #[error("sign-in required")]
    SignInRequired,
    /// Reading the sign-in state or credential file failed.
    #[error("sign-in failed: {0}")]
    SignIn(String),
    /// The credential helper failed.
    #[error("credentials failed: {0}")]
    Credentials(String),
    /// The network gate failed.
    #[error("network gate failed: {0}")]
    Gate(String),
    /// The switched-on skills could not be prepared for this friend.
    #[error("skills failed: {0}")]
    Skills(String),
    /// The boxed process could not be started.
    #[error("failed to start boxed process: {0}")]
    Spawn(String),
    /// Process setup or result file collection failed.
    #[error("task i/o failed: {0}")]
    Io(String),
    /// Result files exceeded the configured limits or were unsupported.
    #[error("result file error: {0}")]
    Output(String),
    /// The CLI exited or reported an error; the record is attached.
    #[error("task run failed ({status:?}): {message}")]
    RunFailed {
        /// Final state.
        status: RunStatus,
        /// Failure message.
        message: String,
        /// Run record.
        record: Box<RunRecord>,
    },
    /// The CLI's stream-json output could not be parsed; the record is
    /// attached.
    #[error("invalid claude output: {message}")]
    InvalidOutput {
        /// Parser failure message.
        message: String,
        /// Run record.
        record: Box<RunRecord>,
    },
}

impl RunnerError {
    /// The run record attached to a failed run, when there was one.
    #[must_use]
    pub fn record(&self) -> Option<&RunRecord> {
        match self {
            Self::RunFailed { record, .. } | Self::InvalidOutput { record, .. } => Some(record),
            _ => None,
        }
    }
}

/// Reason a run is being stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// Cancel immediately (SIGKILL the process group).
    Cancel,
    /// Stop with SIGTERM, then SIGKILL after a short grace period.
    Stop,
}

/// Handle to cancel or stop a running task from another task.
#[derive(Debug, Clone)]
pub struct RunControl {
    tx: watch::Sender<Option<StopReason>>,
    startup: TaskControl,
}

impl RunControl {
    fn new(startup: TaskControl) -> (Self, watch::Receiver<Option<StopReason>>) {
        let (tx, rx) = watch::channel(None);
        (Self { tx, startup }, rx)
    }

    /// Kill the process group now.
    pub fn cancel(&self) {
        self.startup.cancel();
        self.request(StopReason::Cancel);
    }

    /// Ask the CLI to stop, then kill its process group after a short grace.
    pub fn stop(&self) {
        self.startup.stop();
        self.request(StopReason::Stop);
    }

    fn request(&self, reason: StopReason) {
        self.tx.send_if_modified(|current| {
            if current.is_none()
                || (*current == Some(StopReason::Stop) && reason == StopReason::Cancel)
            {
                *current = Some(reason);
                true
            } else {
                false
            }
        });
    }
}

/// A started task. Await [`RunningTask::wait`] for the result; dropping it
/// kills the process group and closes the gate.
pub struct RunningTask {
    inner: Option<RunningInner>,
    control: RunControl,
}

impl RunningTask {
    /// A control handle that can cancel or stop this task.
    #[must_use]
    pub fn control(&self) -> RunControl {
        self.control.clone()
    }

    /// Kill the process group now.
    pub fn cancel(&self) {
        self.control.cancel();
    }

    /// Request a graceful stop, then kill after a short grace.
    pub fn stop(&self) {
        self.control.stop();
    }

    /// Wait for the task to finish, capture its result and tear everything
    /// down.
    ///
    /// # Errors
    ///
    /// Any [`RunnerError`], including a timeout/cancel/failed run with its
    /// record attached.
    pub async fn wait(mut self) -> Result<TaskResult, RunnerError> {
        let Some(inner) = self.inner.take() else {
            return Err(RunnerError::Io("running task has no state".to_owned()));
        };
        wait_inner(inner, self.control).await
    }
}

struct RunningInner {
    guard: Option<ChildGuard>,
    child: Option<Child>,
    writer: Option<JoinHandle<()>>,
    stdout: Option<JoinHandle<Capture>>,
    stderr: Option<JoinHandle<Capture>>,
    gate: Option<GateLease>,
    stop_rx: Option<watch::Receiver<Option<StopReason>>>,
    context: RunContext,
    limits: BoxLimits,
}

impl Drop for RunningInner {
    fn drop(&mut self) {
        if let Some(handle) = self.writer.take() {
            handle.abort();
        }
        if let Some(handle) = self.stdout.take() {
            handle.abort();
        }
        if let Some(handle) = self.stderr.take() {
            handle.abort();
        }
        if let Some(mut gate) = self.gate.take() {
            let _ = gate.release();
        }
        // Fields drop in declaration order: `guard` drops first, while
        // `child` is still alive, and kills the whole task process tree;
        // `child` has kill_on_drop as a backstop for the direct child. In
        // `wait_inner` the taken guard is declared after `child` for the same
        // reason.
    }
}

/// Reference-counted lease over the runner's single open network gate.
///
/// Concurrent tasks with the same allowed host set share one `open` and one
/// port; the last task to release its lease calls `close`. A different host
/// set while a gate is open fails closed instead of changing or closing the
/// active gate.
struct SharedGate {
    gate: Arc<dyn NetworkGate>,
    state: Mutex<SharedGateState>,
}

#[derive(Default)]
struct SharedGateState {
    active: usize,
    port: Option<u16>,
    hosts: Vec<String>,
}

impl SharedGate {
    fn new(gate: Arc<dyn NetworkGate>) -> Self {
        Self {
            gate,
            state: Mutex::new(SharedGateState::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SharedGateState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn acquire(self: &Arc<Self>, allowed_hosts: &[String]) -> Result<GateLease, BoxError> {
        let mut hosts = allowed_hosts.to_vec();
        hosts.sort();
        hosts.dedup();
        let mut state = self.lock();
        if state.active > 0 {
            if state.hosts != hosts {
                return Err(BoxError::Gate(
                    "network gate is already open for a different host set".to_owned(),
                ));
            }
            state.active = state
                .active
                .checked_add(1)
                .ok_or_else(|| BoxError::Gate("too many concurrent gate users".to_owned()))?;
            let port = state
                .port
                .ok_or_else(|| BoxError::Gate("gate is open without a port".to_owned()))?;
            return Ok(GateLease {
                shared: Arc::clone(self),
                port,
                released: false,
            });
        }
        let port = self.gate.open(&hosts)?.get();
        state.active = 1;
        state.port = Some(port);
        state.hosts = hosts;
        Ok(GateLease {
            shared: Arc::clone(self),
            port,
            released: false,
        })
    }

    fn release(&self) -> Result<(), BoxError> {
        let mut state = self.lock();
        if state.active == 0 {
            return Ok(());
        }
        state.active -= 1;
        if state.active > 0 {
            return Ok(());
        }
        let result = self.gate.close();
        state.port = None;
        state.hosts.clear();
        result
    }
}

struct GateLease {
    shared: Arc<SharedGate>,
    port: u16,
    released: bool,
}

impl GateLease {
    fn port(&self) -> u16 {
        self.port
    }

    fn release(&mut self) -> Result<(), BoxError> {
        if self.released {
            return Ok(());
        }
        self.released = true;
        self.shared.release()
    }
}

impl Drop for GateLease {
    fn drop(&mut self) {
        if !self.released {
            self.released = true;
            let _ = self.shared.release();
        }
    }
}

struct RunContext {
    agent_name: String,
    friend_folder: PathBuf,
    settings_home: PathBuf,
    sign_in_folder: PathBuf,
    started: Instant,
    timeout: Duration,
    token_expires_at_ms: Option<u64>,
    token_expired_before_run: bool,
    inputs: Vec<(String, Vec<u8>)>,
}

struct Capture {
    bytes: Vec<u8>,
    truncated: bool,
}

/// The runner. Holds the X0 traits; tests inject fakes.
#[derive(Clone)]
pub struct ClaudeRunner {
    launcher: Arc<dyn BoxLauncher>,
    gate: Arc<SharedGate>,
    sign_in: Arc<dyn SignIn>,
    skills: Option<Arc<dyn Skills>>,
    limits: BoxLimits,
}

impl ClaudeRunner {
    /// Build a runner with the box launcher, network gate and sign-in
    /// interface.
    #[must_use]
    pub fn new(
        launcher: Arc<dyn BoxLauncher>,
        gate: Arc<dyn NetworkGate>,
        sign_in: Arc<dyn SignIn>,
        limits: BoxLimits,
    ) -> Self {
        Self {
            launcher,
            gate: Arc::new(SharedGate::new(gate)),
            sign_in,
            skills: None,
            limits,
        }
    }

    /// A runner with no real box (fail closed): every task refuses at the
    /// readiness check before any gate, sign-in, file or process is touched.
    #[must_use]
    pub fn refusing() -> Self {
        Self::new(
            Arc::new(NoRealBoxLauncher),
            Arc::new(NoRealBoxGate),
            Arc::new(NoRealBoxSignIn),
            BoxLimits::default(),
        )
    }

    /// Wire the X0 skills interface for copying switched-on skills into the
    /// friend's settings home.
    #[must_use]
    pub fn with_skills(mut self, skills: Arc<dyn Skills>) -> Self {
        self.skills = Some(skills);
        self
    }

    /// Start the one-time sign-in (X3/X10). Headless task runs never do this
    /// themselves; they return [`RunnerError::SignInRequired`].
    ///
    /// # Errors
    ///
    /// The sign-in interface failed to start.
    pub fn start_sign_in(&self, context: &BoxContext) -> Result<(), RunnerError> {
        let context = resolve_box_context(context)?;
        self.sign_in
            .start(&SignInContext {
                friend_folder: context.friend_folder,
                settings_home: context.settings_home,
                sign_in_folder: context.sign_in_folder,
            })
            .map(|_| ())
            .map_err(|e: BoxError| RunnerError::SignIn(e.to_string()))
    }

    /// Run one task to completion.
    ///
    /// # Errors
    ///
    /// Any [`RunnerError`].
    pub async fn run_task(&self, request: TaskRequest) -> Result<TaskResult, RunnerError> {
        self.start_task(&request)?.wait().await
    }

    /// Prepare the box, start the CLI and return a cancel/stop handle.
    ///
    /// # Errors
    ///
    /// Validation, box readiness, CLI presence, sign-in, gate or spawn
    /// failures; nothing is started on any of them.
    pub fn start_task(&self, request: &TaskRequest) -> Result<RunningTask, RunnerError> {
        self.start_controlled(request, &TaskControl::new())
    }

    #[allow(clippy::too_many_lines)]
    fn start_controlled(
        &self,
        request: &TaskRequest,
        startup: &TaskControl,
    ) -> Result<RunningTask, RunnerError> {
        validate_request(request, &self.limits)?;
        self.launcher
            .check_ready(&request.agent)
            .map_err(|e| match e {
                BoxError::NoRealBox => RunnerError::BoxUnavailable(e.to_string()),
                BoxError::Unavailable(reason) => RunnerError::BoxUnavailable(reason),
                BoxError::Failed(reason) => RunnerError::BoxFailed(reason),
                other => RunnerError::BoxFailed(other.to_string()),
            })?;
        validate_cli(&request.agent.program)?;

        let effective_timeout = request.timeout.unwrap_or(self.limits.wall_clock);
        let limits = BoxLimits {
            wall_clock: effective_timeout,
            ..self.limits
        };
        let context = resolve_box_context(&request.context)?;
        let context = &context;
        prepare_folders(context)?;
        check_input_files(context, &request.files, false)?;
        let skills_folder = self.prepare_skills(&context.settings_home)?;

        let shared = prepare_credentials(&context.settings_home, &context.sign_in_folder)
            .map_err(|e| RunnerError::Credentials(e.to_string()))?;
        let sign_in_context = SignInContext {
            friend_folder: context.friend_folder.clone(),
            settings_home: context.settings_home.clone(),
            sign_in_folder: context.sign_in_folder.clone(),
        };
        let state = self
            .sign_in
            .state(&sign_in_context)
            .map_err(|e| RunnerError::SignIn(e.to_string()))?;
        if state != SignInState::SignedIn {
            return Err(RunnerError::SignInRequired);
        }
        let credentials = credentials_path(&context.settings_home);
        if shared == ShareOutcome::NotPresent || fs::symlink_metadata(&credentials).is_err() {
            return Err(RunnerError::SignIn(format!(
                "signed in but no credential file at {}",
                credentials.display()
            )));
        }
        let token_expires_at_ms = read_token_expiry(&context.settings_home)
            .map_err(|e| RunnerError::Credentials(e.to_string()))?;
        let now_ms = now_unix_ms();
        let token_expired_before_run = token_expires_at_ms.is_some_and(|expiry| expiry <= now_ms);

        let tmp_dir = context.settings_home.join("tmp");
        match fs::symlink_metadata(&tmp_dir) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(RunnerError::Io(format!(
                    "settings temp folder {} is not a real directory",
                    tmp_dir.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir_all(&tmp_dir)
                    .map_err(|e| RunnerError::Io(format!("create {}: {e}", tmp_dir.display())))?;
            }
            Err(error) => {
                return Err(RunnerError::Io(format!(
                    "reading {}: {error}",
                    tmp_dir.display()
                )));
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&tmp_dir, fs::Permissions::from_mode(0o700)).map_err(|e| {
                RunnerError::Io(format!("set permissions on {}: {e}", tmp_dir.display()))
            })?;
        }

        let mut gate_lease = self
            .gate
            .acquire(&request.agent.allowed_hosts)
            .map_err(|e| RunnerError::Gate(e.to_string()))?;
        let port = gate_lease.port();

        let command = build_command(&request.agent, context, &tmp_dir, port);
        let gate_port = match GatePort::new(port) {
            Ok(port) => port,
            Err(error) => {
                let _ = gate_lease.release();
                return Err(RunnerError::Gate(error.to_string()));
            }
        };
        let prepared = match self.launcher.prepare_task(
            BoxRequest {
                agent: request.agent.clone(),
                friend_folder: context.friend_folder.clone(),
                settings_home: context.settings_home.clone(),
                sign_in_folder: context.sign_in_folder.clone(),
                gate_port,
                limits,
                skills_folder: Some(skills_folder),
            },
            command,
            startup,
        ) {
            Ok(prepared) => prepared,
            Err(error) => {
                let _ = gate_lease.release();
                return Err(match error {
                    BoxError::NoRealBox => RunnerError::BoxUnavailable(error.to_string()),
                    BoxError::Unavailable(reason) => RunnerError::BoxUnavailable(reason),
                    other => RunnerError::BoxFailed(other.to_string()),
                });
            }
        };
        if prepared.command.program.as_os_str().is_empty() {
            let _ = gate_lease.release();
            return Err(RunnerError::BoxFailed(
                "box launcher returned an empty program".to_owned(),
            ));
        }

        let started = Instant::now();
        startup
            .while_running(|| ())
            .map_err(|e| RunnerError::BoxFailed(e.to_string()))?;
        check_input_files(context, &request.files, true)?;
        let mut child = match startup
            .while_running(|| spawn_boxed(&prepared))
            .map_err(|e| RunnerError::BoxFailed(e.to_string()))?
        {
            Ok(child) => child,
            Err(error) => {
                let _ = gate_lease.release();
                return Err(RunnerError::Spawn(error.to_string()));
            }
        };
        let guard = ChildGuard::new(child.id());
        let output_cap = usize::try_from(limits.max_output_bytes).unwrap_or(usize::MAX);
        let stdout = child
            .stdout
            .take()
            .map(|pipe| tokio::spawn(read_capped(pipe, output_cap)));
        let stderr = child
            .stderr
            .take()
            .map(|pipe| tokio::spawn(read_capped(pipe, output_cap)));
        let writer = child.stdin.take().map(|stdin| {
            let writer = startup.clone();
            let text = request.text.clone().into_bytes();
            tokio::spawn(async move {
                writer.write_prompt(stdin, &text).await;
            })
        });

        let context = RunContext {
            agent_name: request.agent.name.clone(),
            friend_folder: context.friend_folder.clone(),
            settings_home: context.settings_home.clone(),
            sign_in_folder: context.sign_in_folder.clone(),
            started,
            timeout: effective_timeout,
            token_expires_at_ms,
            token_expired_before_run,
            inputs: request
                .files
                .iter()
                .map(|file| (file.name.clone(), file.bytes.clone()))
                .collect(),
        };
        let (control, stop_rx) = RunControl::new(startup.clone());
        let inner = RunningInner {
            child: Some(child),
            guard: Some(guard),
            writer,
            stdout,
            stderr,
            gate: Some(gate_lease),
            stop_rx: Some(stop_rx),
            context,
            limits,
        };
        Ok(RunningTask {
            inner: Some(inner),
            control,
        })
    }

    fn prepare_skills(&self, settings_home: &Path) -> Result<PathBuf, RunnerError> {
        let target = settings_home.join("skills");
        let folder = self
            .skills
            .as_ref()
            .map(|skills| skills.switched_on_folder())
            .transpose()
            .map(Option::flatten)
            .map_err(|e: BoxError| RunnerError::Skills(e.to_string()))?;
        if let Ok(existing) = fs::symlink_metadata(&target) {
            if existing.is_dir() {
                fs::remove_dir_all(&target)
                    .map_err(|e| RunnerError::Skills(format!("{}: {e}", target.display())))?;
            } else {
                fs::remove_file(&target)
                    .map_err(|e| RunnerError::Skills(format!("{}: {e}", target.display())))?;
            }
        }
        if let Some(folder) = folder {
            let meta = fs::symlink_metadata(&folder)
                .map_err(|e| RunnerError::Skills(format!("{}: {e}", folder.display())))?;
            if !meta.is_dir() {
                return Err(RunnerError::Skills(format!(
                    "switched-on skills path {} is not a directory",
                    folder.display()
                )));
            }
            fs::create_dir_all(&target)
                .map_err(|e| RunnerError::Skills(format!("{}: {e}", target.display())))?;
            copy_dir_contents(&folder, &target)
                .map_err(|e| RunnerError::Skills(format!("copy skills: {e}")))?;
        }
        Ok(target)
    }
}

#[async_trait::async_trait]
impl batonly_sandbox::boxed::TaskRunner for ClaudeRunner {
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
        let task = TaskRequest {
            agent: request.agent,
            context: BoxContext {
                friend_folder: request.context.friend_folder,
                settings_home: request.context.settings_home,
                sign_in_folder: request.context.sign_in_folder,
            },
            text: request.text,
            files: request
                .files
                .into_iter()
                .map(|file| TaskFile {
                    name: file.path,
                    bytes: file.bytes,
                })
                .collect(),
            timeout: request.timeout,
        };
        let runner = self.clone();
        let startup = control.clone();
        let running = tokio::task::spawn_blocking(move || runner.start_controlled(&task, &startup))
            .await
            .map_err(|error| BoxError::Task(error.to_string()))?
            .map_err(|error| BoxError::Task(error.to_string()))?;
        let run_control = running.control();
        let shared_control = control.clone();
        let bridge = tokio::spawn(async move {
            match shared_control.wait_stop().await {
                batonly_sandbox::boxed::TaskStop::Cancel => run_control.cancel(),
                batonly_sandbox::boxed::TaskStop::Stop => run_control.stop(),
            }
        });
        let result = running.wait().await;
        bridge.abort();
        let result = result.map_err(|error| BoxError::Task(error.to_string()))?;
        let record_id = if id.is_empty() {
            result.record.session_id.clone().unwrap_or_default()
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
                summary: format!("{:?}", result.record.status),
            },
        })
    }
}

fn validate_request(request: &TaskRequest, limits: &BoxLimits) -> Result<(), RunnerError> {
    if request.agent.name.trim().is_empty() {
        return Err(RunnerError::InvalidRequest(
            "agent name is empty".to_owned(),
        ));
    }
    if request.agent.program.as_os_str().is_empty() {
        return Err(RunnerError::InvalidRequest(
            "agent program path is empty".to_owned(),
        ));
    }
    if request.timeout == Some(Duration::ZERO) {
        return Err(RunnerError::InvalidRequest(
            "timeout must be greater than zero".to_owned(),
        ));
    }
    validate_folder_path("friend folder", &request.context.friend_folder)?;
    validate_folder_path("settings home", &request.context.settings_home)?;
    validate_folder_path("sign-in folder", &request.context.sign_in_folder)?;
    let paths = [
        ("friend folder", &request.context.friend_folder),
        ("settings home", &request.context.settings_home),
        ("sign-in folder", &request.context.sign_in_folder),
    ];
    for (index, (name_a, a)) in paths.iter().enumerate() {
        for (name_b, b) in &paths[index + 1..] {
            if a == b || a.starts_with(b) || b.starts_with(a) {
                return Err(RunnerError::InvalidRequest(format!(
                    "{name_a} and {name_b} must be separate folders"
                )));
            }
        }
    }
    if request.files.len() > limits.max_input_files {
        return Err(RunnerError::InvalidRequest(format!(
            "too many input files: {} > {}",
            request.files.len(),
            limits.max_input_files
        )));
    }
    let mut names = BTreeSet::new();
    for file in &request.files {
        validate_relative_name(&file.name)?;
        if !names.insert(file.name.as_str()) {
            return Err(RunnerError::InvalidRequest(format!(
                "duplicate input file name: {}",
                file.name
            )));
        }
        if file.bytes.len() > limits.max_input_file_bytes {
            return Err(RunnerError::InvalidRequest(format!(
                "input file {} is too large: {} > {}",
                file.name,
                file.bytes.len(),
                limits.max_input_file_bytes
            )));
        }
    }
    let total_input: usize = request.files.iter().map(|f| f.bytes.len()).sum();
    if total_input > limits.max_total_input_bytes {
        return Err(RunnerError::InvalidRequest(format!(
            "input files exceed the total limit of {} bytes: {total_input}",
            limits.max_total_input_bytes
        )));
    }
    Ok(())
}

fn validate_folder_path(label: &str, path: &Path) -> Result<(), RunnerError> {
    if !path.is_absolute() {
        return Err(RunnerError::InvalidRequest(format!(
            "{label} {} must be an absolute path",
            path.display()
        )));
    }
    for component in path.components() {
        if matches!(component, Component::ParentDir | Component::CurDir) {
            return Err(RunnerError::InvalidRequest(format!(
                "{label} {} must be a clean path",
                path.display()
            )));
        }
    }
    Ok(())
}

fn resolve_box_context(context: &BoxContext) -> Result<BoxContext, RunnerError> {
    let friend_folder = resolve_context_folder("friend folder", &context.friend_folder)?;
    let settings_home = resolve_context_folder("settings home", &context.settings_home)?;
    let sign_in_folder = resolve_context_folder("sign-in folder", &context.sign_in_folder)?;
    let paths = [
        ("friend folder", &friend_folder),
        ("settings home", &settings_home),
        ("sign-in folder", &sign_in_folder),
    ];
    for (index, (name_a, a)) in paths.iter().enumerate() {
        for (name_b, b) in &paths[index + 1..] {
            if a == b || a.starts_with(b) || b.starts_with(a) {
                return Err(RunnerError::InvalidRequest(format!(
                    "{name_a} and {name_b} must be separate folders"
                )));
            }
        }
    }
    Ok(BoxContext {
        friend_folder,
        settings_home,
        sign_in_folder,
    })
}

fn resolve_context_folder(label: &str, path: &Path) -> Result<PathBuf, RunnerError> {
    validate_folder_path(label, path)?;
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return Err(RunnerError::InvalidRequest(format!(
                "{label} {} must be a real directory",
                path.display()
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(RunnerError::Io(format!(
                "reading {label} {}: {error}",
                path.display()
            )));
        }
    }
    resolve_box_path(path)
        .map_err(|error| RunnerError::Io(format!("resolving {label} {}: {error}", path.display())))
}

/// Resolves every existing ancestor of `path` and appends the missing tail,
/// with one canonical form across symlinked system roots (macOS `/var` and
/// `/private/var`).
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

fn validate_relative_name(name: &str) -> Result<(), RunnerError> {
    if name.is_empty() {
        return Err(RunnerError::InvalidRequest(
            "input file name is empty".to_owned(),
        ));
    }
    if name.contains('\0') || name.contains('\\') {
        return Err(RunnerError::InvalidRequest(format!(
            "input file name {name:?} contains a forbidden character"
        )));
    }
    let path = Path::new(name);
    if path.is_absolute() {
        return Err(RunnerError::InvalidRequest(format!(
            "input file name {name:?} must be relative"
        )));
    }
    // Attachments staged after inspection must not add a project skill or connector.
    if name
        .split('/')
        .any(|part| part.eq_ignore_ascii_case(".claude") || part.eq_ignore_ascii_case(".mcp.json"))
    {
        return Err(RunnerError::InvalidRequest(
            "reserved project settings path".into(),
        ));
    }
    let mut has_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(part) if !part.is_empty() => has_normal = true,
            _ => {
                return Err(RunnerError::InvalidRequest(format!(
                    "input file name {name:?} must contain only plain path parts"
                )));
            }
        }
    }
    if !has_normal {
        return Err(RunnerError::InvalidRequest(format!(
            "input file name {name:?} has no path parts"
        )));
    }
    Ok(())
}

fn validate_cli(program: &Path) -> Result<(), RunnerError> {
    if !program.is_absolute() {
        return Err(RunnerError::CliNotAvailable(format!(
            "{} is not an absolute path",
            program.display()
        )));
    }
    let meta = fs::symlink_metadata(program)
        .map_err(|e| RunnerError::CliNotAvailable(format!("{}: {e}", program.display())))?;
    let meta = if meta.file_type().is_symlink() {
        fs::metadata(program)
            .map_err(|e| RunnerError::CliNotAvailable(format!("{}: {e}", program.display())))?
    } else {
        meta
    };
    if !meta.is_file() {
        return Err(RunnerError::CliNotAvailable(format!(
            "{} is not a file",
            program.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err(RunnerError::CliNotAvailable(format!(
                "{} is not executable",
                program.display()
            )));
        }
    }
    Ok(())
}

fn prepare_folders(context: &BoxContext) -> Result<(), RunnerError> {
    for (label, path) in [
        ("friend folder", &context.friend_folder),
        ("settings home", &context.settings_home),
    ] {
        fs::create_dir_all(path)
            .map_err(|e| RunnerError::Io(format!("create {label} {}: {e}", path.display())))?;
        let meta = fs::symlink_metadata(path)
            .map_err(|e| RunnerError::Io(format!("{label} {}: {e}", path.display())))?;
        if !meta.is_dir() {
            return Err(RunnerError::Io(format!(
                "{label} {} is not a directory",
                path.display()
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|e| {
                RunnerError::Io(format!("set permissions on {}: {e}", path.display()))
            })?;
        }
    }
    if let Ok(meta) = fs::symlink_metadata(&context.sign_in_folder)
        && !meta.is_dir()
    {
        return Err(RunnerError::InvalidRequest(format!(
            "sign-in folder {} is not a directory",
            context.sign_in_folder.display()
        )));
    }
    Ok(())
}

fn copy_dir_contents(source: &Path, target: &Path) -> io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(source)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let meta = fs::symlink_metadata(entry.path())?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let dest = target.join(entry.file_name());
        if meta.is_dir() {
            fs::create_dir_all(&dest)?;
            copy_dir_contents(&entry.path(), &dest)?;
        } else if meta.is_file() {
            fs::copy(entry.path(), &dest)?;
        }
    }
    Ok(())
}

fn build_command(
    agent: &AgentSpec,
    context: &BoxContext,
    tmp_dir: &Path,
    gate_port: u16,
) -> CommandSpec {
    let mut args = Vec::new();
    for arg in CLAUDE_ARGS {
        args.push(OsString::from(arg));
    }
    let mut env = BTreeMap::new();
    let settings = &context.settings_home;
    env.insert(OsString::from("HOME"), settings.as_os_str().to_owned());
    env.insert("CLAUDE_CODE_DISABLE_BUNDLED_SKILLS".into(), "1".into());
    env.insert(
        OsString::from("ENABLE_CLAUDEAI_MCP_SERVERS"),
        OsString::from("false"),
    );
    env.insert(
        OsString::from("CLAUDE_CONFIG_DIR"),
        settings.as_os_str().to_owned(),
    );
    for key in ["TMPDIR", "TMP", "TEMP", "CLAUDE_CODE_TMPDIR"] {
        env.insert(OsString::from(key), tmp_dir.as_os_str().to_owned());
    }
    env.insert(
        OsString::from("SSL_CERT_FILE"),
        OsString::from("/private/etc/ssl/cert.pem"),
    );
    env.insert(OsString::from("PATH"), safe_path());
    let proxy = OsString::from(format!("http://127.0.0.1:{gate_port}"));
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        env.insert(OsString::from(key), proxy.clone());
    }
    CommandSpec {
        program: agent.program.clone(),
        args,
        env,
        cwd: context.friend_folder.clone(),
    }
}

fn safe_path() -> OsString {
    OsString::from("/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin")
}

fn spawn_boxed(prepared: &PreparedBox) -> io::Result<Child> {
    let plan: &CommandSpec = &prepared.command;
    let mut command = Command::new(&plan.program);
    command
        .args(&plan.args)
        .env_clear()
        .envs(&plan.env)
        .current_dir(&plan.cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        command.process_group(0);
    }
    command.spawn()
}

async fn read_capped<R: AsyncRead + Unpin>(mut reader: R, limit: usize) -> Capture {
    let mut bytes = Vec::new();
    let mut truncated = false;
    let mut chunk = [0_u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if bytes.len() < limit {
                    let room = limit - bytes.len();
                    let take = read.min(room);
                    bytes.extend_from_slice(&chunk[..take]);
                    if take < read {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
        }
    }
    Capture { bytes, truncated }
}

#[allow(clippy::too_many_lines)]
async fn wait_inner(
    mut inner: RunningInner,
    _control: RunControl,
) -> Result<TaskResult, RunnerError> {
    let mut child = inner
        .child
        .take()
        .expect("RunningInner is only built with a child");
    // Declared after `child` so on a dropped wait future the tree guard drops
    // (and scans/kills the tree) before `child`'s kill-on-drop kills only the
    // root and orphans its own-process-group children.
    let guard = inner
        .guard
        .take()
        .expect("RunningInner is only built with a process tree guard");
    let stop_rx = inner
        .stop_rx
        .take()
        .expect("RunningInner is only built with a stop receiver");
    let outcome = wait_for_child(&mut child, &guard, &inner.context.timeout, stop_rx).await;
    let gate_close = inner.gate.as_mut().map_or(Ok(()), GateLease::release);

    let writer = inner.writer.take();
    let stdout_handle = inner.stdout.take();
    let stderr_handle = inner.stderr.take();
    if let Some(handle) = writer {
        let _ = join_or_abort(handle, DRAIN_WAIT).await;
    }
    let stdout_capture = match stdout_handle {
        Some(handle) => join_or_abort(handle, DRAIN_WAIT)
            .await
            .unwrap_or_else(|| Capture {
                bytes: Vec::new(),
                truncated: true,
            }),
        None => Capture {
            bytes: Vec::new(),
            truncated: false,
        },
    };
    let stderr_capture = match stderr_handle {
        Some(handle) => join_or_abort(handle, DRAIN_WAIT)
            .await
            .unwrap_or_else(|| Capture {
                bytes: Vec::new(),
                truncated: true,
            }),
        None => Capture {
            bytes: Vec::new(),
            truncated: false,
        },
    };

    // A refreshed token must go back to the one sharing sign-in file before
    // the next friend (or next task) reads it, even when the CLI failed to
    // parse its own output. A failed sync is only returned when the task
    // itself completed; a failed run reports its own error.
    let credential_result =
        sync_credentials_after(&inner.context.settings_home, &inner.context.sign_in_folder);

    if let Err(error) = gate_close {
        return Err(RunnerError::Gate(error.to_string()));
    }

    let stdout_text = String::from_utf8_lossy(&stdout_capture.bytes).into_owned();
    let stderr_text = String::from_utf8_lossy(&stderr_capture.bytes).into_owned();

    match outcome {
        WaitOutcome::Exited(Ok(status)) if status.success() => {
            let parsed = match parse_stream_json(&stdout_text, stdout_capture.truncated) {
                Ok(parsed) => parsed,
                Err(message) => {
                    let record = make_record(
                        &inner.context,
                        RecordParts {
                            status: RunStatus::Failed,
                            exit_code: status.code(),
                            parsed: None,
                            answer_bytes: 0,
                            output_files: Vec::new(),
                            stderr: stderr_text.clone(),
                            stdout: &stdout_capture,
                            stderr_capture: &stderr_capture,
                            error: Some(message.clone()),
                        },
                    );
                    return Err(RunnerError::InvalidOutput {
                        message,
                        record: Box::new(record),
                    });
                }
            };
            if let Some(message) = &parsed.reported_error {
                let record = make_record(
                    &inner.context,
                    RecordParts {
                        status: RunStatus::Failed,
                        exit_code: status.code(),
                        parsed: Some(&parsed),
                        answer_bytes: parsed.answer.len(),
                        output_files: Vec::new(),
                        stderr: stderr_text.clone(),
                        stdout: &stdout_capture,
                        stderr_capture: &stderr_capture,
                        error: Some(message.clone()),
                    },
                );
                return Err(RunnerError::RunFailed {
                    status: RunStatus::Failed,
                    message: message.clone(),
                    record: Box::new(record),
                });
            }
            let files = match collect_output_files(&inner.context, &inner.limits) {
                Ok(files) => files,
                Err(error) => return Err(error),
            };
            let names: Vec<String> = files.iter().map(|file| file.name.clone()).collect();
            let record = make_record(
                &inner.context,
                RecordParts {
                    status: RunStatus::Completed,
                    exit_code: status.code(),
                    parsed: Some(&parsed),
                    answer_bytes: parsed.answer.len(),
                    output_files: names,
                    stderr: stderr_text.clone(),
                    stdout: &stdout_capture,
                    stderr_capture: &stderr_capture,
                    error: None,
                },
            );
            if let Err(error) = credential_result {
                return Err(RunnerError::Credentials(error.to_string()));
            }
            Ok(TaskResult {
                file_calls: parsed.file_calls,
                cwd: inner.context.friend_folder.clone(),
                answer: parsed.answer,
                files,
                record,
            })
        }
        WaitOutcome::Exited(Ok(status)) => {
            let message = format!(
                "claude exited with code {}",
                status
                    .code()
                    .map_or_else(|| "signal".to_owned(), |code| code.to_string())
            );
            let parsed = best_effort_parse(&stdout_text, stdout_capture.truncated);
            let record = make_record(
                &inner.context,
                RecordParts {
                    status: RunStatus::Failed,
                    exit_code: status.code(),
                    parsed: parsed.as_ref(),
                    answer_bytes: parsed.as_ref().map_or(0, |p| p.answer.len()),
                    output_files: Vec::new(),
                    stderr: stderr_text.clone(),
                    stdout: &stdout_capture,
                    stderr_capture: &stderr_capture,
                    error: Some(message.clone()),
                },
            );
            Err(RunnerError::RunFailed {
                status: RunStatus::Failed,
                message,
                record: Box::new(record),
            })
        }
        WaitOutcome::Exited(Err(error)) => Err(RunnerError::Io(format!(
            "waiting for claude failed: {error}"
        ))),
        #[cfg(unix)]
        WaitOutcome::CleanupFailed(error) => Err(RunnerError::Io(format!(
            "cleaning up claude process tree failed: {error}"
        ))),
        WaitOutcome::TimedOut => {
            let message = format!(
                "claude timed out after {} ms",
                inner.context.timeout.as_millis()
            );
            let parsed = best_effort_parse(&stdout_text, stdout_capture.truncated);
            let record = make_record(
                &inner.context,
                RecordParts {
                    status: RunStatus::TimedOut,
                    exit_code: None,
                    parsed: parsed.as_ref(),
                    answer_bytes: 0,
                    output_files: Vec::new(),
                    stderr: stderr_text.clone(),
                    stdout: &stdout_capture,
                    stderr_capture: &stderr_capture,
                    error: Some(message.clone()),
                },
            );
            Err(RunnerError::RunFailed {
                status: RunStatus::TimedOut,
                message,
                record: Box::new(record),
            })
        }
        WaitOutcome::Stopped(reason) => {
            let (status, message) = match reason {
                StopReason::Cancel => (RunStatus::Cancelled, "task cancelled".to_owned()),
                StopReason::Stop => (RunStatus::Cancelled, "task stopped".to_owned()),
            };
            let parsed = best_effort_parse(&stdout_text, stdout_capture.truncated);
            let record = make_record(
                &inner.context,
                RecordParts {
                    status,
                    exit_code: None,
                    parsed: parsed.as_ref(),
                    answer_bytes: 0,
                    output_files: Vec::new(),
                    stderr: stderr_text.clone(),
                    stdout: &stdout_capture,
                    stderr_capture: &stderr_capture,
                    error: Some(message.clone()),
                },
            );
            Err(RunnerError::RunFailed {
                status,
                message,
                record: Box::new(record),
            })
        }
    }
}

struct RecordParts<'a> {
    status: RunStatus,
    exit_code: Option<i32>,
    parsed: Option<&'a ParsedOutput>,
    answer_bytes: usize,
    output_files: Vec<String>,
    stderr: String,
    stdout: &'a Capture,
    stderr_capture: &'a Capture,
    error: Option<String>,
}

fn make_record(context: &RunContext, parts: RecordParts<'_>) -> RunRecord {
    let duration_ms = u64::try_from(context.started.elapsed().as_millis()).unwrap_or(u64::MAX);
    RunRecord {
        runner: context.agent_name.clone(),
        status: parts.status,
        exit_code: parts.exit_code,
        duration_ms,
        model: parts.parsed.and_then(|p| p.model.clone()),
        session_id: parts.parsed.and_then(|p| p.session_id.clone()),
        usage: parts.parsed.and_then(|p| p.usage.clone()),
        total_cost_usd: parts.parsed.and_then(|p| p.total_cost_usd),
        num_turns: parts.parsed.and_then(|p| p.num_turns),
        tools_used: parts.parsed.map_or_else(Vec::new, |p| p.tools_used.clone()),
        event_count: parts.parsed.map_or(0, |p| p.event_count),
        answer_bytes: parts.answer_bytes,
        output_files: parts.output_files,
        stderr: parts.stderr,
        stdout_truncated: parts.stdout.truncated,
        stderr_truncated: parts.stderr_capture.truncated,
        token_expires_at_ms: context.token_expires_at_ms,
        token_expired_before_run: context.token_expired_before_run,
        error: parts.error,
    }
}

fn best_effort_parse(stdout: &str, truncated: bool) -> Option<ParsedOutput> {
    if truncated || stdout.trim().is_empty() {
        None
    } else {
        parse_stream_json(stdout, false).ok()
    }
}

#[cfg(unix)]
type CleanupResult = io::Result<()>;
#[cfg(not(unix))]
type CleanupResult = NoCleanup;

#[cfg(not(unix))]
struct NoCleanup;

enum WaitOutcome {
    Exited(io::Result<std::process::ExitStatus>),
    #[cfg(unix)]
    CleanupFailed(io::Error),
    TimedOut,
    Stopped(StopReason),
}

trait CleanupOutcome {
    fn after_cleanup(self, outcome: WaitOutcome) -> WaitOutcome;
}

#[cfg(unix)]
impl CleanupOutcome for io::Result<()> {
    fn after_cleanup(self, outcome: WaitOutcome) -> WaitOutcome {
        match self {
            Ok(()) => outcome,
            Err(error) => WaitOutcome::CleanupFailed(error),
        }
    }
}

#[cfg(not(unix))]
impl CleanupOutcome for NoCleanup {
    fn after_cleanup(self, outcome: WaitOutcome) -> WaitOutcome {
        let _ = self;
        outcome
    }
}

async fn wait_for_child(
    child: &mut Child,
    guard: &ChildGuard,
    timeout: &Duration,
    mut stop_rx: watch::Receiver<Option<StopReason>>,
) -> WaitOutcome {
    let initial_stop = *stop_rx.borrow();
    if let Some(reason) = initial_stop {
        return stop_and_reap(child, guard, reason)
            .await
            .after_cleanup(WaitOutcome::Stopped(reason));
    }
    let deadline = tokio::time::sleep(*timeout);
    tokio::pin!(deadline);
    #[cfg(unix)]
    let outcome = {
        let started = Instant::now();
        loop {
            let track_sleep = tokio::time::sleep(if started.elapsed() < TRACK_FAST_WINDOW {
                TRACK_INTERVAL_FAST
            } else {
                TRACK_INTERVAL_SLOW
            });
            tokio::pin!(track_sleep);
            tokio::select! {
                result = child.wait() => break WaitOutcome::Exited(result),
                () = &mut deadline => break WaitOutcome::TimedOut,
                _ = stop_rx.changed() => {
                    let reason = *stop_rx.borrow();
                    break WaitOutcome::Stopped(reason.unwrap_or(StopReason::Cancel));
                }
                () = &mut track_sleep => {
                    let _ = guard.track();
                }
            }
        }
    };
    #[cfg(not(unix))]
    let outcome = tokio::select! {
        result = child.wait() => WaitOutcome::Exited(result),
        () = &mut deadline => WaitOutcome::TimedOut,
        _ = stop_rx.changed() => {
            let reason = *stop_rx.borrow();
            WaitOutcome::Stopped(reason.unwrap_or(StopReason::Cancel))
        }
    };
    match outcome {
        WaitOutcome::Exited(result) => guard
            .cleanup_after_exit()
            .await
            .after_cleanup(WaitOutcome::Exited(result)),
        WaitOutcome::TimedOut => stop_and_reap(child, guard, StopReason::Cancel)
            .await
            .after_cleanup(WaitOutcome::TimedOut),
        WaitOutcome::Stopped(reason) => stop_and_reap(child, guard, reason)
            .await
            .after_cleanup(WaitOutcome::Stopped(reason)),
        #[cfg(unix)]
        WaitOutcome::CleanupFailed(error) => WaitOutcome::CleanupFailed(error),
    }
}

async fn stop_and_reap(child: &mut Child, guard: &ChildGuard, reason: StopReason) -> CleanupResult {
    if reason == StopReason::Stop {
        let _ = guard.terminate();
        let sleep = tokio::time::sleep(STOP_GRACE);
        tokio::pin!(sleep);
        let mut reaped = false;
        tokio::select! {
            _ = child.wait() => {
                reaped = true;
            }
            () = &mut sleep => {}
        }
        let cleanup = guard.kill_async().await;
        if !reaped {
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
        cleanup
    } else {
        let cleanup = guard.kill_async().await;
        let _ = child.start_kill();
        let _ = child.wait().await;
        cleanup
    }
}

async fn join_or_abort<T>(mut handle: JoinHandle<T>, wait: Duration) -> Option<T> {
    match tokio::time::timeout(wait, &mut handle).await {
        Ok(Ok(value)) => Some(value),
        Ok(Err(_)) => None,
        Err(_) => {
            handle.abort();
            None
        }
    }
}

struct ChildGuard {
    #[cfg(unix)]
    tree: Option<TaskProcessTree>,
}

impl ChildGuard {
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
impl ChildGuard {
    fn terminate(&self) -> CleanupResult {
        if let Some(tree) = &self.tree {
            return tree.request_stop();
        }
        Ok(())
    }

    async fn kill_async(&self) -> CleanupResult {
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
impl ChildGuard {
    fn terminate(&self) -> CleanupResult {
        let _ = self;
        NoCleanup
    }

    fn kill_async(&self) -> std::future::Ready<CleanupResult> {
        let _ = self;
        std::future::ready(NoCleanup)
    }

    fn cleanup_after_exit(&self) -> std::future::Ready<CleanupResult> {
        let _ = self;
        std::future::ready(NoCleanup)
    }

    fn kill_blocking(&self) -> CleanupResult {
        let _ = self;
        NoCleanup
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.kill_blocking();
    }
}

fn check_input_files(
    context: &BoxContext,
    files: &[TaskFile],
    stage: bool,
) -> Result<(), RunnerError> {
    for file in files {
        let mut current = context.friend_folder.clone();
        let parts: Vec<&str> = file.name.split('/').collect();
        for (index, part) in parts.iter().enumerate() {
            current.push(part);
            let last = index + 1 == parts.len();
            match fs::symlink_metadata(&current) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(RunnerError::InvalidRequest(format!(
                            "input path {} crosses a symlink",
                            current.display()
                        )));
                    }
                    if last {
                        if meta.is_dir() {
                            return Err(RunnerError::InvalidRequest(format!(
                                "input file {} is a directory",
                                current.display()
                            )));
                        }
                    } else if !meta.is_dir() {
                        return Err(RunnerError::InvalidRequest(format!(
                            "input parent {} is not a directory",
                            current.display()
                        )));
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    if !stage {
                        continue;
                    }
                    let to_create = if last {
                        current.parent().unwrap_or(&context.friend_folder)
                    } else {
                        &current
                    };
                    fs::create_dir_all(to_create).map_err(|e| {
                        RunnerError::Io(format!("create {}: {e}", to_create.display()))
                    })?;
                }
                Err(error) => {
                    return Err(RunnerError::Io(format!("{}: {error}", current.display())));
                }
            }
        }
        if !stage {
            continue;
        }
        fs::write(&current, &file.bytes)
            .map_err(|e| RunnerError::Io(format!("write {}: {e}", current.display())))?;
    }
    Ok(())
}

fn collect_output_files(
    context: &RunContext,
    limits: &BoxLimits,
) -> Result<Vec<TaskFile>, RunnerError> {
    let mut out = Vec::new();
    let mut total = 0_usize;
    collect_output_dir(
        &context.friend_folder,
        "",
        context,
        limits,
        &mut out,
        &mut total,
    )?;
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

fn collect_output_dir(
    dir: &Path,
    prefix: &str,
    context: &RunContext,
    limits: &BoxLimits,
    out: &mut Vec<TaskFile>,
    total: &mut usize,
) -> Result<(), RunnerError> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| RunnerError::Io(format!("read {}: {e}", dir.display())))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| RunnerError::Io(format!("read {}: {e}", dir.display())))?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| RunnerError::Io(format!("{}: {e}", path.display())))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if meta.is_dir() {
            collect_output_dir(&path, &rel, context, limits, out, total)?;
        } else if meta.is_file() {
            let unchanged_input = context
                .inputs
                .iter()
                .find(|(input_name, _)| input_name == &rel)
                .is_some_and(|(_, input_bytes)| {
                    meta.len() == u64::try_from(input_bytes.len()).unwrap_or(u64::MAX)
                        && fs::read(&path).ok().as_deref() == Some(input_bytes.as_slice())
                });
            if unchanged_input {
                continue;
            }
            if out.len() >= limits.max_output_files {
                return Err(RunnerError::Output(format!(
                    "too many result files (limit {})",
                    limits.max_output_files
                )));
            }
            if meta.len() > u64::try_from(limits.max_output_file_bytes).unwrap_or(u64::MAX) {
                return Err(RunnerError::Output(format!(
                    "result file {rel} is too large (limit {} bytes)",
                    limits.max_output_file_bytes
                )));
            }
            let bytes = fs::read(&path)
                .map_err(|e| RunnerError::Io(format!("read {}: {e}", path.display())))?;
            if bytes.len() > limits.max_output_file_bytes {
                return Err(RunnerError::Output(format!(
                    "result file {rel} is too large (limit {} bytes)",
                    limits.max_output_file_bytes
                )));
            }
            *total = total
                .checked_add(bytes.len())
                .ok_or_else(|| RunnerError::Output("total result size overflow".to_owned()))?;
            if *total > limits.max_total_output_bytes {
                return Err(RunnerError::Output(format!(
                    "result files exceed the total limit of {} bytes",
                    limits.max_total_output_bytes
                )));
            }
            out.push(TaskFile { name: rel, bytes });
        }
    }
    Ok(())
}
