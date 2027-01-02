//! Shared box interfaces for the Mac trial.
//!
//! A box is the closed-off space around an agent on the owner's computer.
//! These five interfaces are the seam every later slice builds on, each with
//! a test fake in [`fake`]:
//!
//! - [`BoxLauncher`]: check readiness, render and preflight a box, wrap
//!   an agent command (program, argv, complete environment and working
//!   folder) for the friend's folder, settings home and sharing sign-in
//!   folder under the box's limits, and run the interactive one-time sign-in
//!   attached to the owner's terminal. [`BoxLauncher::launch`] remains the
//!   low-level preflight-only entry for callers that just need a box id.
//! - [`NetworkGate`]: open the host gate for an allowed host list, get the
//!   port the box must use, and close the gate.
//! - [`SignIn`]: read the sign-in state and start a sign-in against the
//!   friend folder, settings home and sharing sign-in folder.
//! - [`TaskRunner`]: run a task's text and files in the box with per-task
//!   paths and stop control, and get back the answer, files and a record.
//! - [`Skills`]: list skills and name the folder whose skills are switched
//!   on (`None` when no skills are switched on).
//!
//! No agent runs on an owner's computer outside a box. On macOS the real
//! `sandbox-exec` launcher backend is compiled in; on other platforms there
//! is no real box backend, [`NoRealBoxLauncher`] refuses every launch, and
//! `require_real_box` refuses, so a release build without a real box refuses
//! to run. The fakes are compiled only in test and debug builds; a release
//! build has no fakes and can only use a real box backend.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::watch;

/// Whether a real box backend is compiled into this build.
pub const HAS_REAL_BOX: bool = cfg!(target_os = "macos");

/// Entire settings file written and checked for each Codex task.
pub const BOXED_CODEX_CONFIG: &str = "# Per-friend Codex settings for Batonly. The outer box is the\n\
# boundary; Codex's own sandbox and approval prompts are off inside it.\n\
approval_policy = \"never\"\n\
sandbox_mode = \"danger-full-access\"\n\
project_doc_max_bytes = 0\n";

/// Parse the CLI banner for probe invalidation without a version floor or pin.
#[must_use]
pub fn boxed_version_from_output<'a>(agent: &str, output: &'a str) -> Option<&'a str> {
    let version = match agent {
        "claude" | "claude-code" => output.trim().strip_suffix(" (Claude Code)")?,
        "codex" => output.trim().strip_prefix("codex-cli ")?,
        _ => return None,
    };
    let mut parts = version.split('.');
    (parts
        .by_ref()
        .take(3)
        .filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        .count()
        == 3
        && parts.next().is_none())
    .then_some(version)
}

/// Provider hosts Claude Code may reach through the gate.
///
/// The exact hosts from the box allowlist; no wildcards. Add a host only
/// after recording why, and only if it is provider-owned.
pub const CLAUDE_ALLOWED_HOSTS: &[&str] = &[
    "api.anthropic.com",
    "console.anthropic.com",
    "platform.claude.com",
    "claude.ai",
    "statsig.anthropic.com",
];

/// The exact shell program the built-in product probe may run inside a box.
///
/// The probe's isolation checks need `/bin/sh -c <command>` inside the same
/// agent profile as a task, while an ordinary friend task still accepts only
/// the boxed agent program. This constant is used by [`BoxLauncher::prepare_probe`]
/// and the connector probe adapter so both name the same path.
pub const PROBE_SHELL_PROGRAM: &str = "/bin/sh";

/// Provider hosts Codex may reach through the gate.
///
/// The exact hosts from the box allowlist; no wildcards. Add a host only
/// after recording why, and only if it is provider-owned.
pub const CODEX_ALLOWED_HOSTS: &[&str] = &["api.openai.com", "auth.openai.com", "chatgpt.com"];

/// The default box limits: enough for an ordinary task, with a wall clock
/// and output cap so a stuck run cannot hold the owner's computer forever.
pub const DEFAULT_LIMITS: BoxLimits = BoxLimits {
    vcpus: 2,
    memory_mib: 2048,
    wall_clock: Duration::from_mins(5),
    max_output_bytes: 4 * 1024 * 1024,
    max_input_files: 32,
    max_input_file_bytes: 16 * 1024 * 1024,
    max_total_input_bytes: 64 * 1024 * 1024,
    max_output_files: 64,
    max_output_file_bytes: 16 * 1024 * 1024,
    max_total_output_bytes: 64 * 1024 * 1024,
};

/// Why a box operation failed.
#[derive(Debug, thiserror::Error)]
pub enum BoxError {
    /// This build has no real box backend, so no agent may run.
    #[error("no real box is available in this build")]
    NoRealBox,
    /// A value was refused before it reached a box.
    #[error("invalid box request: {0}")]
    Invalid(String),
    /// The box or one of its pieces could not be used here.
    #[error("box unavailable: {0}")]
    Unavailable(String),
    /// The box launcher failed after the readiness check.
    #[error("box launcher failed: {0}")]
    Failed(String),
    /// A slice does not support this operation yet.
    #[error("not supported: {0}")]
    Unsupported(&'static str),
    /// The network gate refused a host.
    #[error("host is not allowed through the gate: {0}")]
    HostNotAllowed(String),
    /// The network gate failed.
    #[error("network gate failed: {0}")]
    Gate(String),
    /// The sign-in step failed.
    #[error("sign-in failed: {0}")]
    SignIn(String),
    /// Running the task in the box failed.
    #[error("task failed: {0}")]
    Task(String),
    /// Listing or switching skills failed.
    #[error("skills failed: {0}")]
    Skills(String),
    /// A local file or process error.
    #[error("box I/O: {0}")]
    Io(#[from] std::io::Error),
}

/// Limits placed on one box and its task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoxLimits {
    /// Virtual CPUs, 1 to 8.
    pub vcpus: u8,
    /// Memory in MiB, 256 to 16,384.
    pub memory_mib: u32,
    /// How long a task may run before it is stopped.
    pub wall_clock: Duration,
    /// The most output bytes kept for one task's stdout or stderr stream.
    pub max_output_bytes: u64,
    /// Maximum number of input files attached to one task.
    pub max_input_files: usize,
    /// Maximum size of one input file.
    pub max_input_file_bytes: usize,
    /// Maximum total size of all input files for one task.
    pub max_total_input_bytes: usize,
    /// Maximum number of result files returned from the friend folder.
    pub max_output_files: usize,
    /// Maximum size of one result file.
    pub max_output_file_bytes: usize,
    /// Maximum total size of the result files.
    pub max_total_output_bytes: usize,
}

impl BoxLimits {
    /// A reasonable default for an ordinary task.
    pub const DEFAULT: Self = DEFAULT_LIMITS;

    /// A reasonable default for an ordinary task.
    #[must_use]
    pub const fn default_limits() -> Self {
        DEFAULT_LIMITS
    }

    /// Checks every limit before a box is launched.
    ///
    /// # Errors
    ///
    /// [`BoxError::Invalid`] when a limit is missing or out of range.
    pub fn check(self) -> Result<Self, BoxError> {
        if !(1..=8).contains(&self.vcpus) {
            return Err(BoxError::Invalid("vcpus must be 1 to 8".into()));
        }
        if !(256..=16_384).contains(&self.memory_mib) {
            return Err(BoxError::Invalid("memory_mib must be 256 to 16384".into()));
        }
        if self.wall_clock.is_zero() {
            return Err(BoxError::Invalid(
                "wall_clock must be greater than zero".into(),
            ));
        }
        if self.max_output_bytes == 0 {
            return Err(BoxError::Invalid(
                "max_output_bytes must be greater than zero".into(),
            ));
        }
        Ok(self)
    }
}

impl Default for BoxLimits {
    fn default() -> Self {
        Self::default_limits()
    }
}

/// A launched box's identifier.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BoxId(String);

impl BoxId {
    /// Wraps a backend's box identifier.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// The identifier as the backend uses it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The installed agent being run inside one box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentSpec {
    /// Display name recorded in the run record (`claude`, `codex`).
    pub name: String,
    /// Absolute path to the installed agent CLI.
    pub program: PathBuf,
    /// Hosts the network gate may tunnel to for this agent.
    pub allowed_hosts: Vec<String>,
}

impl AgentSpec {
    /// Claude Code with the provider hosts Claude needs for API calls, login
    /// and token refresh.
    #[must_use]
    pub fn claude(program: impl Into<PathBuf>) -> Self {
        Self {
            name: "claude".to_owned(),
            program: program.into(),
            allowed_hosts: CLAUDE_ALLOWED_HOSTS
                .iter()
                .map(|host| (*host).to_owned())
                .collect(),
        }
    }

    /// Codex with the provider hosts needed for API calls, sign-in and
    /// token refresh.
    #[must_use]
    pub fn codex(program: impl Into<PathBuf>) -> Self {
        Self {
            name: "codex".to_owned(),
            program: program.into(),
            allowed_hosts: CODEX_ALLOWED_HOSTS
                .iter()
                .map(|host| (*host).to_owned())
                .collect(),
        }
    }

    /// Override the provider host list (for a pinned host set).
    #[must_use]
    pub fn with_allowed_hosts(mut self, hosts: &[&str]) -> Self {
        self.allowed_hosts = hosts.iter().map(|host| (*host).to_owned()).collect();
        self
    }
}

/// A command ready to be started: complete environment (the runner clears
/// the host environment before applying this), arguments and working folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandSpec {
    /// Executable to start.
    pub program: PathBuf,
    /// Arguments in order.
    pub args: Vec<OsString>,
    /// The entire environment for the child.
    pub env: BTreeMap<OsString, OsString>,
    /// Working directory for the child.
    pub cwd: PathBuf,
}

/// Everything the box launcher needs to build the closed-off space for one
/// task. The three writable folders must be separate and must not contain
/// each other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxRequest {
    /// Installed agent being run.
    pub agent: AgentSpec,
    /// This friend's task folder; the agent's working directory.
    pub friend_folder: PathBuf,
    /// This friend's settings home; the agent's HOME/config points here.
    pub settings_home: PathBuf,
    /// The sharing sign-in folder; only its credential file is linked into
    /// the settings home, never copied into the friend folder.
    pub sign_in_folder: PathBuf,
    /// The loopback network gate port the profile may connect to.
    pub gate_port: GatePort,
    /// Effective limits for this task.
    pub limits: BoxLimits,
    /// Optional read-only switched-on skills folder to allow in the profile.
    pub skills_folder: Option<PathBuf>,
}

/// A command after the box launcher wrapped it (for example with
/// `sandbox-exec -f <profile>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedBox {
    /// The command the runner starts.
    pub command: CommandSpec,
}

/// One interactive sign-in run inside a box.
#[derive(Clone, Copy)]
pub struct SignInBoxRequest<'a> {
    /// The agent name passed to the launcher (`claude-code` or `codex`).
    pub agent: &'a str,
    /// The scratch friend/cwd folder handed to the sign-in box.
    pub friend_folder: &'a Path,
    /// The isolated settings home handed to the sign-in box (HOME/tmp).
    pub settings_home: &'a Path,
    /// The sharing-only sign-in folder where the provider writes its sign-in
    /// files; never the owner's real settings or home.
    pub signin_folder: &'a Path,
    /// The absolute path of the provider marker inside `signin_folder`,
    /// checked for existence only, never read.
    pub marker_path: &'a Path,
    /// The run's bounds.
    pub limits: BoxLimits,
    /// How long the owner has to finish signing in.
    pub timeout: Duration,
    /// Polled while the CLI runs; true once the provider marker exists.
    pub signed_in: &'a dyn Fn() -> bool,
}

impl std::fmt::Debug for SignInBoxRequest<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignInBoxRequest")
            .field("agent", &self.agent)
            .field("friend_folder", &self.friend_folder)
            .field("settings_home", &self.settings_home)
            .field("signin_folder", &self.signin_folder)
            .field("marker_path", &self.marker_path)
            .field("limits", &self.limits)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// What an interactive sign-in box did. No output or sign-in value is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignInBoxResult {
    /// The CLI's exit code when it exited normally.
    pub exit_code: Option<i32>,
    /// Whether the provider marker existed when the run ended.
    pub signed_in: bool,
    /// Whether the sign-in box timed out and was stopped.
    pub timed_out: bool,
}

/// Launches an agent inside a box.
#[async_trait]
pub trait BoxLauncher: Send + Sync {
    /// Starts `agent` in a new box using `friend_folder` as the friend's
    /// folder, `settings_home` as the agent's settings home, and `limits`
    /// as the run's bounds.
    ///
    /// An implementation must confine the agent to the box, give it only
    /// that friend folder and settings home, and enforce the limits.
    ///
    /// # Errors
    ///
    /// [`BoxError::NoRealBox`] in a build without a real box backend,
    /// [`BoxError::Invalid`] for bad inputs or limits, or a backend error.
    async fn launch(
        &self,
        agent: &str,
        friend_folder: &Path,
        settings_home: &Path,
        limits: BoxLimits,
    ) -> Result<BoxId, BoxError>;

    /// Check that a real box can be applied for `agent` before the runner
    /// touches files or opens the gate. Release builds with no real box must
    /// return an error here; the runner then refuses to start the agent.
    ///
    /// # Errors
    ///
    /// [`BoxError::NoRealBox`] when no real box backend is available, or
    /// [`BoxError::Invalid`] for an unsupported agent.
    fn check_ready(&self, agent: &AgentSpec) -> Result<(), BoxError> {
        let _ = agent;
        Err(BoxError::NoRealBox)
    }

    /// Wrap `command` in the box for `request`. Must not return a command
    /// that runs outside the box.
    ///
    /// # Errors
    ///
    /// [`BoxError::NoRealBox`] when no real box backend is available,
    /// [`BoxError::Invalid`] for bad inputs or limits, or a backend error.
    fn prepare(&self, request: BoxRequest, command: CommandSpec) -> Result<PreparedBox, BoxError> {
        let _ = (request, command);
        Err(BoxError::NoRealBox)
    }

    /// Prepare an agent turn, checking policy inside the same sandbox before
    /// sending any task text. The low-level prepare API also serves non-task probes.
    ///
    /// # Errors
    /// Refuses unsupported CLIs, ambiguous policy or a failed sandbox check.
    fn prepare_task(
        &self,
        request: BoxRequest,
        command: CommandSpec,
        control: &TaskControl,
    ) -> Result<PreparedBox, BoxError> {
        let prepared = self.prepare(request.clone(), command.clone())?;
        policy::verify(&request, &command, &prepared, control)?;
        Ok(prepared)
    }

    /// Wrap a built-in product probe shell command or the probe's hidden
    /// own-binary network helper in the box for `request`.
    ///
    /// This is the narrow probe-only path: implementations must accept only
    /// the exact [`PROBE_SHELL_PROGRAM`] with the `-c` command form, or the
    /// exact configured own shipped binary in one of the fixed hidden helper
    /// modes, under the same folders and limits as [`Self::prepare`]. Any
    /// other program or helper argument is refused. Friend tasks and other
    /// callers always use [`Self::prepare`], which keeps the boxed agent
    /// program restriction and never allows the helper program. The default
    /// refuses fail closed.
    ///
    /// # Errors
    ///
    /// [`BoxError::NoRealBox`] when no real box backend is available,
    /// [`BoxError::Invalid`] for a program or argument form outside the probe
    /// shell or for bad inputs/limits, or a backend error.
    fn prepare_probe(
        &self,
        request: BoxRequest,
        command: CommandSpec,
    ) -> Result<PreparedBox, BoxError> {
        let _ = (request, command);
        Err(BoxError::NoRealBox)
    }

    /// Runs the agent CLI's interactive sign-in flow inside a box under a
    /// sign-in profile, attached to the owner's terminal so they can type the
    /// code or passkey. No output or sign-in value is captured or returned.
    ///
    /// An implementation must fail closed when no real box is available, let
    /// the agent write only the sharing-only sign-in folder and scratch
    /// folders, and stop the CLI once the provider marker exists or the
    /// timeout expires.
    ///
    /// # Errors
    ///
    /// [`BoxError::NoRealBox`] in a build without a real box backend,
    /// [`BoxError::Invalid`] for bad inputs or limits, or a backend error.
    fn run_sign_in(&self, request: &SignInBoxRequest<'_>) -> Result<SignInBoxResult, BoxError> {
        let _ = request;
        Err(BoxError::NoRealBox)
    }
}

/// Resolves `path` to one canonical form for box paths: every existing
/// ancestor is canonicalized (so macOS `/var` and `/private/var`, or `/tmp`
/// and `/private/tmp`, become the same path) and the missing tail is appended.
///
/// Callers that refuse a symbolic link at the final component must check
/// `symlink_metadata` before calling this; this function follows an existing
/// final link when resolving.
///
/// # Errors
///
/// An I/O error from reading the path or canonicalizing an existing ancestor.
pub fn resolve_box_path(path: &Path) -> io::Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::absolute(path)?
    };
    let mut existing = absolute.clone();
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
                    return Ok(absolute);
                };
                tail.push(name);
                if !existing.pop() {
                    return Ok(absolute);
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// Drops the `\\?\` prefix `canonicalize` adds on Windows so one canonical
/// path form reaches boxes and their profiles on every platform.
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

/// The launcher of a build with no real box backend.
///
/// It refuses every launch: no agent runs on an owner's computer outside a
/// box, and in particular a release build with no real box refuses to run.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoRealBoxLauncher;

#[async_trait]
impl BoxLauncher for NoRealBoxLauncher {
    async fn launch(
        &self,
        agent: &str,
        friend_folder: &Path,
        settings_home: &Path,
        limits: BoxLimits,
    ) -> Result<BoxId, BoxError> {
        let _ = (agent, friend_folder, settings_home, limits);
        Err(BoxError::NoRealBox)
    }

    fn check_ready(&self, agent: &AgentSpec) -> Result<(), BoxError> {
        let _ = agent;
        Err(BoxError::NoRealBox)
    }

    fn prepare(&self, request: BoxRequest, command: CommandSpec) -> Result<PreparedBox, BoxError> {
        let _ = (request, command);
        Err(BoxError::NoRealBox)
    }

    fn prepare_probe(
        &self,
        request: BoxRequest,
        command: CommandSpec,
    ) -> Result<PreparedBox, BoxError> {
        let _ = (request, command);
        Err(BoxError::NoRealBox)
    }
}

/// Refuses unless a real box backend is compiled into this build.
///
/// # Errors
///
/// [`BoxError::NoRealBox`] when [`HAS_REAL_BOX`] is false (on platforms other
/// than macOS).
pub fn require_real_box() -> Result<(), BoxError> {
    if HAS_REAL_BOX {
        Ok(())
    } else {
        Err(BoxError::NoRealBox)
    }
}

/// The local port a box must send its network traffic through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GatePort(u16);

impl GatePort {
    /// Checks that `port` is a usable non-zero TCP port.
    ///
    /// # Errors
    ///
    /// [`BoxError::Invalid`] when the port is zero.
    pub fn new(port: u16) -> Result<Self, BoxError> {
        if port == 0 {
            return Err(BoxError::Invalid("gate port must not be zero".into()));
        }
        Ok(Self(port))
    }

    /// The port number.
    #[must_use]
    pub fn get(self) -> u16 {
        self.0
    }
}

/// Opens the host gate through which a box's network traffic must pass.
///
/// An implementation must make the returned port the box's only network
/// path and permit only `allowed_hosts`; an empty list allows no host.
pub trait NetworkGate: Send + Sync {
    /// Opens the gate for `allowed_hosts` and returns the port the box must
    /// use. An empty list means no host is allowed.
    ///
    /// # Errors
    ///
    /// [`BoxError::HostNotAllowed`] when a host is refused,
    /// [`BoxError::Invalid`] for malformed hosts, or a gate error.
    fn open(&self, allowed_hosts: &[String]) -> Result<GatePort, BoxError>;

    /// Stops the gate, closes active connections and releases its listener.
    ///
    /// # Errors
    ///
    /// The gate worker did not stop cleanly or a gate error.
    fn close(&self) -> Result<(), BoxError>;
}

/// A gate that refuses every open when no real bar is wired.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoRealBoxGate;

impl NetworkGate for NoRealBoxGate {
    fn open(&self, allowed_hosts: &[String]) -> Result<GatePort, BoxError> {
        let _ = allowed_hosts;
        Err(BoxError::NoRealBox)
    }

    fn close(&self) -> Result<(), BoxError> {
        Ok(())
    }
}

/// What a sign-in is doing now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SignInState {
    /// Nobody is signed in.
    #[default]
    SignedOut,
    /// A sign-in is in progress.
    SigningIn,
    /// The account is signed in and usable.
    SignedIn,
    /// The person must act before the sign-in can continue.
    NeedsAttention,
}

/// Paths a sign-in state read or start operates on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignInContext {
    /// Friend task folder.
    pub friend_folder: PathBuf,
    /// Per-friend settings home.
    pub settings_home: PathBuf,
    /// Sharing sign-in folder.
    pub sign_in_folder: PathBuf,
}

/// Reports and starts an agent's sign-in.
pub trait SignIn: Send + Sync {
    /// The current sign-in state for `context`.
    ///
    /// # Errors
    ///
    /// A backend or I/O error while reading the state.
    fn state(&self, context: &SignInContext) -> Result<SignInState, BoxError>;

    /// Starts a sign-in if none is in progress, returning the new state.
    ///
    /// # Errors
    ///
    /// A sign-in or backend error.
    fn start(&self, context: &SignInContext) -> Result<SignInState, BoxError>;
}

/// A sign-in source that refuses every state read and start when no real box
/// is wired.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoRealBoxSignIn;

impl SignIn for NoRealBoxSignIn {
    fn state(&self, context: &SignInContext) -> Result<SignInState, BoxError> {
        let _ = context;
        Err(BoxError::NoRealBox)
    }

    fn start(&self, context: &SignInContext) -> Result<SignInState, BoxError> {
        let _ = context;
        Err(BoxError::NoRealBox)
    }
}

/// One file passed into or out of a task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskFile {
    /// The path inside the task's folder, as supplied by the caller.
    ///
    /// Implementations must check it is relative and free of traversal
    /// before writing or reading it.
    pub path: String,
    /// The file's bytes.
    pub bytes: Vec<u8>,
}

impl TaskFile {
    /// Builds a task file from a path and its bytes.
    #[must_use]
    pub fn new(path: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            path: path.into(),
            bytes: bytes.into(),
        }
    }
}

/// What running a task produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskResult {
    /// The agent's answer text.
    pub answer: String,
    /// Files the task created or changed.
    pub files: Vec<TaskFile>,
    /// The record of the run.
    pub record: TaskRecord,
}

/// The record kept for one task run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskRecord {
    /// The run's identifier.
    pub id: String,
    /// A short description of how the run ended.
    pub summary: String,
}

/// How a running task is being stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskStop {
    /// Kill the task's process group at once.
    Cancel,
    /// Ask the task to stop, then kill after a short grace period.
    Stop,
}

/// A task request carrying the per-task paths and box agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskRunRequest {
    /// The run's identifier, recorded in the result.
    pub id: String,
    /// Installed agent to run.
    pub agent: AgentSpec,
    /// Per-task friend folder, settings home and sign-in folder.
    pub context: SignInContext,
    /// Task text, sent to the agent on stdin.
    pub text: String,
    /// Input files copied into the friend folder before start.
    pub files: Vec<TaskFile>,
    /// Optional override of the box's wall-clock limit.
    pub timeout: Option<Duration>,
}

/// Stop handle for one task run. Clones share the same stop request.
#[derive(Clone, Debug)]
pub struct TaskControl {
    tx: Arc<watch::Sender<Option<TaskStop>>>,
    // Keep one receiver alive so the sender always updates even before the
    // runner subscribes to a stop request.
    _rx: watch::Receiver<Option<TaskStop>>,
}

impl Default for TaskControl {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskControl {
    /// A fresh, not-stopped control.
    #[must_use]
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(None);
        Self {
            tx: Arc::new(tx),
            _rx: rx,
        }
    }

    /// Kill the task's process group now.
    pub fn cancel(&self) {
        self.request(TaskStop::Cancel);
    }

    /// Request a graceful stop, then kill after a short grace period.
    pub fn stop(&self) {
        self.request(TaskStop::Stop);
    }

    fn request(&self, reason: TaskStop) {
        let _ = self.tx.send_if_modified(|current| {
            if current.is_none() || (*current == Some(TaskStop::Stop) && reason == TaskStop::Cancel)
            {
                *current = Some(reason);
                true
            } else {
                false
            }
        });
    }

    /// The requested stop mode, if one was requested.
    #[must_use]
    pub fn requested(&self) -> Option<TaskStop> {
        *self.tx.borrow()
    }

    /// Serialize one launch or input operation with acceptance of a stop.
    /// Never hold the guard across a wait for the child.
    ///
    /// # Errors
    /// Refuses the operation after a stop or cancellation.
    pub fn while_running<T>(&self, operation: impl FnOnce() -> T) -> Result<T, BoxError> {
        let state = self.tx.borrow();
        if state.is_some() {
            return Err(BoxError::Task("task stopped during startup".into()));
        }
        let result = operation();
        drop(state);
        Ok(result)
    }

    /// Close stdin on cancellation, including when a write is pending.
    pub async fn write_prompt(&self, mut stdin: tokio::process::ChildStdin, mut data: &[u8]) {
        use tokio::io::AsyncWrite as _;
        while !data.is_empty() {
            let write = std::future::poll_fn(|cx| {
                self.while_running(|| std::pin::Pin::new(&mut stdin).poll_write(cx, data))
                    .unwrap_or(std::task::Poll::Ready(Ok(0)))
            });
            tokio::select! {
                biased;
                _ = self.wait_stop() => return,
                result = write => match result {
                    Ok(0) | Err(_) => return,
                    Ok(n) => data = &data[n..],
                }
            }
        }
    }

    /// Wait until a stop or cancel is requested.
    pub async fn wait_stop(&self) -> TaskStop {
        let mut rx = self.tx.subscribe();
        loop {
            if let Some(reason) = *rx.borrow() {
                return reason;
            }
            if rx.changed().await.is_err() {
                return TaskStop::Cancel;
            }
        }
    }
}

/// Runs a task inside a box.
#[async_trait]
pub trait TaskRunner: Send + Sync {
    /// Runs `text` with input `files` in the box and returns the answer,
    /// output files and record.
    ///
    /// # Errors
    ///
    /// [`BoxError::Task`] when the agent or box fails, or a backend error.
    async fn run(&self, text: &str, files: &[TaskFile]) -> Result<TaskResult, BoxError>;

    /// Runs one task with per-task paths, agent and stop control.
    ///
    /// The default refuses: a runner must explicitly support the per-task
    /// paths and stop control before callers may use this entry.
    ///
    /// # Errors
    ///
    /// [`BoxError::Unsupported`] for runners that only implement [`Self::run`],
    /// or any task/back-end error.
    async fn run_task(
        &self,
        request: TaskRunRequest,
        control: TaskControl,
    ) -> Result<TaskResult, BoxError> {
        let _ = (request, control);
        Err(BoxError::Unsupported("task runs with per-task paths"))
    }
}

/// One skill the agent can use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skill {
    /// The skill's stable identifier.
    pub id: String,
    /// The name shown in the app.
    pub name: String,
    /// Whether the skill is switched on for this box.
    pub switched_on: bool,
}

/// Lists skills and names the folder whose skills are switched on.
pub trait Skills: Send + Sync {
    /// Every skill available to the box.
    ///
    /// # Errors
    ///
    /// [`BoxError::Skills`] when the list cannot be read.
    fn list(&self) -> Result<Vec<Skill>, BoxError>;

    /// The folder from which switched-on skills are loaded, or `None` when
    /// no skills are switched on.
    ///
    /// # Errors
    ///
    /// [`BoxError::Skills`] when the folder cannot be found.
    fn switched_on_folder(&self) -> Result<Option<PathBuf>, BoxError>;

    /// Changes the switched-on skills folder.
    ///
    /// # Errors
    ///
    /// [`BoxError::Unsupported`] for implementations that fix the folder,
    /// or [`BoxError::Skills`] when it cannot be changed.
    fn set_switched_on_folder(&self, folder: &Path) -> Result<(), BoxError> {
        let _ = folder;
        Err(BoxError::Unsupported("changing the switched-on folder"))
    }
}

/// A skills source that refuses every read when no real box is wired.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoRealBoxSkills;

impl Skills for NoRealBoxSkills {
    fn list(&self) -> Result<Vec<Skill>, BoxError> {
        Err(BoxError::NoRealBox)
    }

    fn switched_on_folder(&self) -> Result<Option<PathBuf>, BoxError> {
        Err(BoxError::NoRealBox)
    }
}

mod policy;
pub mod probe;

#[cfg(any(test, target_os = "macos"))]
pub mod profile;

#[cfg(any(test, debug_assertions))]
pub mod fake;

#[cfg(test)]
mod tests;
