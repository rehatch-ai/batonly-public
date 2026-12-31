//! Shared box interfaces for the Mac trial.
//!
//! A box is the closed-off space around an agent on the owner's computer.
//! These five interfaces are the seam every later slice builds on, each with
//! a test fake in [`fake`]:
//!
//! - [`BoxLauncher`]: put an agent in a box given the friend's folder, the
//!   agent's settings home and the box's limits, and run the interactive
//!   one-time sign-in attached to the owner's terminal.
//! - [`NetworkGate`]: open the host gate for an allowed host list and get
//!   the port the box must use.
//! - [`SignIn`]: read the sign-in state and start a sign-in.
//! - [`TaskRunner`]: run a task's text and files in the box and get back the
//!   answer, files and a record.
//! - [`Skills`]: list skills and name the folder whose skills are switched
//!   on.
//!
//! No agent runs on an owner's computer outside a box. On macOS the real
//! `sandbox-exec` launcher backend is compiled in; on other platforms there
//! is no real box backend, [`NoRealBoxLauncher`] refuses every launch, and
//! `require_real_box` refuses, so a release build without a real box refuses
//! to run. The fakes are compiled only in test and debug builds; a release
//! build has no fakes and can only use a real box backend.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;

/// Whether a real box backend is compiled into this build.
pub const HAS_REAL_BOX: bool = cfg!(target_os = "macos");

/// The default box limits: enough for an ordinary task, with a wall clock
/// and output cap so a stuck run cannot hold the owner's computer forever.
pub const DEFAULT_LIMITS: BoxLimits = BoxLimits {
    vcpus: 2,
    memory_mib: 2048,
    wall_clock: Duration::from_mins(5),
    max_output_bytes: 16 * 1024 * 1024,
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
    /// A slice does not support this operation yet.
    #[error("not supported: {0}")]
    Unsupported(&'static str),
    /// The network gate refused a host.
    #[error("host is not allowed through the gate: {0}")]
    HostNotAllowed(String),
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

/// Limits placed on one box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoxLimits {
    /// Virtual CPUs, 1 to 8.
    pub vcpus: u8,
    /// Memory in MiB, 256 to 16,384.
    pub memory_mib: u32,
    /// How long a task may run before it is stopped.
    pub wall_clock: Duration,
    /// The most output bytes a task may return.
    pub max_output_bytes: u64,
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
#[async_trait]
pub trait NetworkGate: Send + Sync {
    /// Opens the gate for `allowed_hosts` and returns the port the box must
    /// use. An empty list means no host is allowed.
    ///
    /// # Errors
    ///
    /// [`BoxError::HostNotAllowed`] when a host is refused,
    /// [`BoxError::Invalid`] for malformed hosts, or a gate error.
    async fn open(&self, allowed_hosts: &[String]) -> Result<GatePort, BoxError>;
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

/// Reports and starts an agent's sign-in.
#[async_trait]
pub trait SignIn: Send + Sync {
    /// The current sign-in state.
    ///
    /// # Errors
    ///
    /// A backend or I/O error while reading the state.
    async fn state(&self) -> Result<SignInState, BoxError>;

    /// Starts a sign-in if none is in progress, returning the new state.
    ///
    /// # Errors
    ///
    /// A sign-in or backend error.
    async fn start(&self) -> Result<SignInState, BoxError>;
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
#[async_trait]
pub trait Skills: Send + Sync {
    /// Every skill available to the box.
    ///
    /// # Errors
    ///
    /// [`BoxError::Skills`] when the list cannot be read.
    async fn list(&self) -> Result<Vec<Skill>, BoxError>;

    /// The folder from which switched-on skills are loaded.
    ///
    /// # Errors
    ///
    /// [`BoxError::Skills`] when the folder cannot be found.
    async fn switched_on_folder(&self) -> Result<PathBuf, BoxError>;

    /// Changes the switched-on skills folder.
    ///
    /// # Errors
    ///
    /// [`BoxError::Unsupported`] for implementations that fix the folder,
    /// or [`BoxError::Skills`] when it cannot be changed.
    async fn set_switched_on_folder(&self, folder: &Path) -> Result<(), BoxError> {
        let _ = folder;
        Err(BoxError::Unsupported("changing the switched-on folder"))
    }
}

pub mod probe;

#[cfg(any(test, target_os = "macos"))]
pub mod profile;

#[cfg(any(test, debug_assertions))]
pub mod fake;

#[cfg(test)]
mod tests;
