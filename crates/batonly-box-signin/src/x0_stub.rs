//! Slice-local copy of the X0 box and sign-in interfaces.
//!
//! The shared X0 interfaces are not merged on this branch yet. This module
//! carries the exact shapes of the two X0 interfaces this slice builds
//! against (`BoxLauncher`/`launch_agent` and `SignIn`) so the slice compiles
//! and its tests run on their own. No X0-owned file is edited here. When X0
//! merges, replace this module with `batonly_core::boxed` and delete the
//! copy; the release refusal and the public types stay the same.
//!
//! A box is the only place an agent may run. A release build with no real
//! box refuses to run, and a test fake is accepted only in a debug/test
//! build.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Which agent a box runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Agent {
    /// Claude Code.
    ClaudeCode,
    /// Codex.
    Codex,
}

impl Agent {
    /// A stable, path-safe key for this agent.
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
        }
    }
}

/// Limits placed on a box.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoxLimits {
    /// Memory ceiling in bytes.
    pub memory_bytes: u64,
    /// CPU count or fraction exposed to the box.
    pub cpu_count: u8,
    /// Wall-clock lifetime of the box in seconds.
    pub wall_clock_secs: u64,
    /// Maximum processes inside the box.
    pub max_processes: u32,
}

/// Everything the launcher needs to start a box.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoxLaunch {
    /// Agent to run inside the box.
    pub agent: Agent,
    /// Folder shared with the friend's task.
    pub friend_folder: PathBuf,
    /// Isolated settings home given to the agent.
    pub settings_home: PathBuf,
    /// Limits for the box.
    pub limits: BoxLimits,
}

impl BoxLaunch {
    /// Builds a launch request from its four inputs.
    #[must_use]
    pub fn new(
        agent: Agent,
        friend_folder: PathBuf,
        settings_home: PathBuf,
        limits: BoxLimits,
    ) -> Self {
        Self {
            agent,
            friend_folder,
            settings_home,
            limits,
        }
    }
}

/// A started box's identity.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BoxId(pub String);

/// What a real or test box reports after launch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoxSession {
    /// Identity of the running box.
    pub id: BoxId,
    /// Agent running inside it.
    pub agent: Agent,
    /// Friend folder mounted in the box.
    pub friend_folder: PathBuf,
    /// Isolated settings home.
    pub settings_home: PathBuf,
}

/// Whether the launcher is backed by a real box.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoxCapability {
    /// A real box backend is present.
    Real,
    /// A test fake (accepted only in debug/test builds).
    TestFake,
    /// No box backend is present.
    Absent,
}

/// Errors from starting or guarding a box.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum BoxError {
    /// A value was refused before launch.
    #[error("invalid box request: {0}")]
    Invalid(String),
    /// No real box backend exists on this computer.
    #[error("no real box is available; refusing to run an agent outside a box")]
    NoRealBox,
    /// A test fake was offered to a release build.
    #[error("a test box cannot run in a release build")]
    FakeRefusedInRelease,
    /// The box backend failed.
    #[error("box backend failed: {0}")]
    Backend(String),
    /// Local I/O failed.
    #[error("box I/O: {0}")]
    Io(String),
}

/// Starts a box around an agent.
///
/// Callers must use [`launch_agent`], not `launch` directly, so the release
/// refusal guard always runs.
pub trait BoxLauncher: Send + Sync {
    /// Whether this launcher is backed by a real box.
    fn capability(&self) -> BoxCapability;

    /// Starts a box; prefer [`launch_agent`].
    fn launch(&self, request: &BoxLaunch) -> Result<BoxSession, BoxError>;
}

/// Checks whether a launcher may run a box in this kind of build.
///
/// A real box always may; a test fake may only in a debug build; an absent
/// box never may.
#[must_use]
pub fn ensure_launch_allowed(capability: BoxCapability, debug_build: bool) -> Result<(), BoxError> {
    match (capability, debug_build) {
        (BoxCapability::Real, _) => Ok(()),
        (BoxCapability::TestFake, true) => Ok(()),
        (BoxCapability::TestFake, false) => Err(BoxError::FakeRefusedInRelease),
        (BoxCapability::Absent, _) => Err(BoxError::NoRealBox),
    }
}

/// The guarded way to start an agent: checks the box is real in release
/// builds, then launches it inside the box.
///
/// # Errors
/// Returns [`BoxError::NoRealBox`] or [`BoxError::FakeRefusedInRelease`] when
/// the guard refuses the launcher, [`BoxError::Invalid`] for an incomplete
/// request, or whatever the selected backend returns.
pub fn launch_agent(
    launcher: &dyn BoxLauncher,
    request: &BoxLaunch,
) -> Result<BoxSession, BoxError> {
    ensure_launch_allowed(launcher.capability(), cfg!(debug_assertions))?;
    if request.friend_folder.as_os_str().is_empty()
        || request.settings_home.as_os_str().is_empty()
        || request.limits.memory_bytes == 0
        || request.limits.wall_clock_secs == 0
    {
        return Err(BoxError::Invalid(
            "friend folder, settings home and limits are required".into(),
        ));
    }
    launcher.launch(request)
}

/// The sign-in state of the owner's agent account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SignInState {
    /// Not signed in.
    SignedOut,
    /// The owner must finish signing in at this URL.
    WaitingForUser {
        /// URL to open or show.
        url: String,
    },
    /// Signed in.
    SignedIn {
        /// Account label, if the provider gives one.
        account: Option<String>,
    },
}

/// A started sign-in attempt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignInStart {
    /// URL the owner opens to finish signing in.
    pub url: String,
}

/// Errors from reading or starting sign-in.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum SignInError {
    /// Sign-in is unavailable in this environment.
    #[error("sign-in unavailable: {0}")]
    Unavailable(String),
    /// Starting or checking sign-in failed.
    #[error("sign-in failed: {0}")]
    Failed(String),
}

/// The owner's sign-in interface for the agent.
pub trait SignIn: Send + Sync {
    /// Current sign-in state.
    ///
    /// # Errors
    /// Returns [`SignInError`] when the state cannot be read.
    fn state(&self) -> Result<SignInState, SignInError>;

    /// Starts a sign-in attempt and returns the URL.
    ///
    /// # Errors
    /// Returns [`SignInError`] when the attempt cannot be started.
    fn start(&self) -> Result<SignInStart, SignInError>;
}

#[cfg(test)]
mod tests {
    use super::{BoxCapability, BoxError, ensure_launch_allowed};

    #[test]
    fn absent_box_is_refused() {
        assert_eq!(
            ensure_launch_allowed(BoxCapability::Absent, true),
            Err(BoxError::NoRealBox)
        );
        assert_eq!(
            ensure_launch_allowed(BoxCapability::Absent, false),
            Err(BoxError::NoRealBox)
        );
    }

    #[test]
    fn release_build_refuses_a_fake_box() {
        assert_eq!(
            ensure_launch_allowed(BoxCapability::TestFake, false),
            Err(BoxError::FakeRefusedInRelease)
        );
        assert_eq!(
            ensure_launch_allowed(BoxCapability::TestFake, true),
            Ok(())
        );
        assert_eq!(ensure_launch_allowed(BoxCapability::Real, false), Ok(()));
    }
}
