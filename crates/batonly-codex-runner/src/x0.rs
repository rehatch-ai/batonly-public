//! Slice-local adapter interfaces for the box runners.
//!
//! The shared box interfaces now live in `batonly_sandbox::boxed`. They do
//! not yet cover what a command-running runner needs to wrap a child command
//! and manage one lease across concurrent tasks:
//!
//! - `boxed::BoxLauncher::launch(agent, friend_folder, settings_home,
//!   limits)` returns a `BoxId` and takes no program path, argv, environment,
//!   sign-in folder or command to wrap.
//! - `boxed::NetworkGate::open` is async and returns a `GatePort`, but the
//!   trait has no `close`; this runner needs a synchronous lease whose last
//!   release closes the loopback gate.
//! - `boxed::SignIn` has no context paths on `state`/`start`, and
//!   `boxed::Skills::switched_on_folder` always returns a folder rather than
//!   an optional one.
//! - `boxed::TaskRunner` is the high-level task seam; it does not carry the
//!   per-task friend folder, settings home, sign-in folder or stop control
//!   that this runner takes.
//!
//! This module therefore keeps the runner's narrower command-wrapping
//! adapter types, matching the five interfaces in the phase 3 box plan:
//!
//! - [`BoxLauncher`]: agent, friend folder, settings home, sharing sign-in
//!   folder and limits in; a command wrapped for the box out.
//! - [`NetworkGate`]: allowed provider hosts in; the loopback gate port out,
//!   with a clean close when the last task releases the shared lease.
//! - [`SignIn`]: state and start, against the friend folder, settings home
//!   and sharing sign-in folder.
//! - [`Skills`]: list and the switched-on folder (the task-run types are the
//!   runner's own request/result shapes, matching "text and files in; answer,
//!   files and record out").
//!
//! No X0-owned shared file is changed. When the shared launcher/gate/sign-in
//! interfaces gain command wrapping, context paths and close/lease support,
//! these names can be replaced by adapters over `batonly_sandbox::boxed`. The
//! fakes in [`crate::fake`] exist only for tests or with the explicit
//! `test-util` feature enabled. A real build has [`MissingBoxLauncher`], which
//! always refuses to start: there is no fallback that runs an agent outside a
//! box.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

/// Hosts Codex may reach through the network gate.
///
/// The gate checks the TLS server name and refuses anything else. The trial
/// records any further host the installed CLI asks for (R2 in the plan); add
/// only provider-owned hosts here.
pub const CODEX_ALLOWED_HOSTS: &[&str] = &["api.openai.com", "auth.openai.com", "chatgpt.com"];

/// The runner's name for the installed Codex CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSpec {
    /// Display name recorded in the run record.
    pub name: String,
    /// Absolute path to the installed `codex` CLI.
    pub program: PathBuf,
    /// Hosts the network gate may tunnel to for this agent.
    pub allowed_hosts: Vec<String>,
}

impl AgentSpec {
    /// Codex with the provider hosts needed for API calls, sign-in and
    /// token refresh.
    #[must_use]
    pub fn codex(program: PathBuf) -> Self {
        Self {
            name: "codex".to_owned(),
            program,
            allowed_hosts: CODEX_ALLOWED_HOSTS
                .iter()
                .map(|host| (*host).to_owned())
                .collect(),
        }
    }

    /// Override the provider host list (for a future pinned host set).
    #[must_use]
    pub fn with_allowed_hosts(mut self, hosts: &[&str]) -> Self {
        self.allowed_hosts = hosts.iter().map(|host| (*host).to_owned()).collect();
        self
    }
}

/// Limits handed to the box launcher and enforced by the runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoxLimits {
    /// Wall-clock limit for one task, including startup and result capture.
    pub wall_clock: Duration,
    /// Maximum stdout and maximum stderr bytes kept (the rest is drained and
    /// counted as truncated).
    pub max_output_bytes: usize,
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

impl Default for BoxLimits {
    fn default() -> Self {
        Self {
            wall_clock: Duration::from_secs(300),
            max_output_bytes: 4 * 1024 * 1024,
            max_input_files: 32,
            max_input_file_bytes: 16 * 1024 * 1024,
            max_total_input_bytes: 64 * 1024 * 1024,
            max_output_files: 64,
            max_output_file_bytes: 16 * 1024 * 1024,
            max_total_output_bytes: 64 * 1024 * 1024,
        }
    }
}

/// Everything the box launcher needs to build the closed-off space for one
/// task. The three paths must be separate and must not contain each other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoxRequest {
    /// Installed agent being run.
    pub agent: AgentSpec,
    /// This friend's task folder; the agent's working directory.
    pub friend_folder: PathBuf,
    /// This friend's settings home; `HOME` and `CODEX_HOME` live here.
    pub settings_home: PathBuf,
    /// The sharing sign-in folder; only its credential file is linked into
    /// the settings home, never copied into the friend folder.
    pub sign_in_folder: PathBuf,
    /// Effective limits for this task.
    pub limits: BoxLimits,
}

/// A command ready to be started: complete environment (the runner clears
/// the host environment before applying this), arguments and working folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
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

/// A command after the box launcher wrapped it (for example with
/// `sandbox-exec -f <profile>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedBox {
    /// The command the runner starts.
    pub command: CommandSpec,
}

/// Box launcher interface (X0).
pub trait BoxLauncher: Send + Sync {
    /// Check that a real box can be applied before the runner does anything
    /// else. Release builds with no real box must return an error here; the
    /// runner then refuses to start the agent.
    ///
    /// # Errors
    ///
    /// The box cannot be applied on this machine/build.
    fn check_ready(&self, agent: &AgentSpec) -> Result<(), BoxError>;

    /// Wrap the agent command in the box. Must not return a command that runs
    /// outside the box.
    ///
    /// # Errors
    ///
    /// The box profile could not be built or applied.
    fn prepare(&self, request: BoxRequest, command: CommandSpec) -> Result<PreparedBox, BoxError>;
}

/// Error from the box launcher.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BoxError {
    /// No real box is available (fail closed).
    #[error("box unavailable: {0}")]
    Unavailable(String),
    /// The launcher could not prepare the box.
    #[error("box launcher failed: {0}")]
    Failed(String),
}

/// The real launcher to use until X1's sandbox launcher is merged: it refuses
/// every start, so no agent can run outside a box in a release build.
#[derive(Debug, Default, Clone, Copy)]
pub struct MissingBoxLauncher;

impl BoxLauncher for MissingBoxLauncher {
    fn check_ready(&self, _agent: &AgentSpec) -> Result<(), BoxError> {
        Err(BoxError::Unavailable(
            "no real box launcher is wired; refusing to start an agent outside a box".to_owned(),
        ))
    }

    fn prepare(
        &self,
        _request: BoxRequest,
        _command: CommandSpec,
    ) -> Result<PreparedBox, BoxError> {
        Err(BoxError::Unavailable(
            "no real box launcher is wired; refusing to start an agent outside a box".to_owned(),
        ))
    }
}

/// Network gate interface (X0): named provider hosts in, loopback gate port
/// out.
pub trait NetworkGate: Send + Sync {
    /// Start (or reuse) the gate for these hosts and return the localhost port
    /// the boxed agent must use as its HTTPS proxy.
    ///
    /// # Errors
    ///
    /// The gate could not be started or the hosts were refused.
    fn open(&self, allowed_hosts: &[String]) -> Result<u16, GateError>;

    /// Stop the gate and release its listener. Called after every run.
    ///
    /// # Errors
    ///
    /// The gate could not be closed cleanly.
    fn close(&self) -> Result<(), GateError>;
}

/// Error from the network gate.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GateError {
    /// The gate could not be opened.
    #[error("network gate failed to open: {0}")]
    Open(String),
    /// The gate could not be closed.
    #[error("network gate failed to close: {0}")]
    Close(String),
}

/// Sign-in state reported by X3 for a friend's box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInState {
    /// No sign-in file; the owner must sign in inside the box (X3 start).
    SignedOut,
    /// A credential file exists. Its access token may be near expiry; the CLI
    /// refreshes it through the gate (X3 keeps one writer).
    SignedIn,
}

/// Paths X3's sign-in state and start operate on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInContext {
    /// Friend task folder.
    pub friend_folder: PathBuf,
    /// Per-friend settings home.
    pub settings_home: PathBuf,
    /// Shared sign-in folder.
    pub sign_in_folder: PathBuf,
}

/// Sign-in interface (X0): state and start.
pub trait SignIn: Send + Sync {
    /// Report whether the sharing sign-in folder holds a sign-in.
    ///
    /// # Errors
    ///
    /// The sign-in state could not be read.
    fn state(&self, context: &SignInContext) -> Result<SignInState, SignInError>;

    /// Start the one-time sign-in inside the box (X3/X10). The headless task
    /// runner never calls this itself; it reports
    /// [`crate::RunnerError::SignInRequired`] and the setup screen calls this.
    ///
    /// # Errors
    ///
    /// The sign-in could not be started.
    fn start(&self, context: &SignInContext) -> Result<(), SignInError>;
}

/// Error from the sign-in interface.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SignInError {
    /// Sign-in state or start failed.
    #[error("sign-in failed: {0}")]
    Failed(String),
}

/// One skill as X8 lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillInfo {
    /// Skill folder name.
    pub name: String,
    /// Whether the owner switched it on for sharing.
    pub switched_on: bool,
}

/// Skills interface (X0): list and the folder of switched-on skills.
pub trait Skills: Send + Sync {
    /// List all skills and whether each is switched on.
    ///
    /// # Errors
    ///
    /// The skill list could not be read.
    fn list(&self) -> Result<Vec<SkillInfo>, SkillsError>;

    /// The folder holding only switched-on skills, ready to copy into the
    /// friend's settings home; `None` when no skills are switched on.
    ///
    /// # Errors
    ///
    /// The switched-on folder could not be prepared.
    fn switched_on_folder(&self) -> Result<Option<PathBuf>, SkillsError>;
}

/// Error from the skills interface.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SkillsError {
    /// Skills could not be listed or copied.
    #[error("skills failed: {0}")]
    Failed(String),
}
