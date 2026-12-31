//! Slice-local adapter for the box-launcher shape used by this slice.
//!
//! The shared box interfaces now live in `batonly_sandbox::boxed`. Its
//! [`BoxLauncher`](batonly_sandbox::boxed::BoxLauncher) takes only the agent
//! name, friend folder, settings home and limits and returns a box id; it
//! does not carry the gate port, sharing sign-in folder, switched-on skills,
//! agent program/read roots or the rendered profile and preflight this
//! launcher produces, and the shared crate still has no real box backend.
//! This module therefore keeps the richer slice-local launcher shape from the
//! phase 3 box plan, matching the other box slices' adapters, until the
//! shared interface covers those inputs. No X0-owned file is changed.
//!
//! - agent, friend folder, settings home and limits in;
//! - [`BoxLauncher::capability`] says whether this is a real box, a test fake
//!   or absent;
//! - [`ensure_launch_allowed`] and [`launch_agent`] are the guarded entry
//!   points: a release build refuses a test fake, and an absent box never
//!   runs.
//!
//! No agent runs outside a box in either case:
//! [`MacBoxLauncher`](crate::MacBoxLauncher) is the real backend and reports
//! [`BoxCapability::Absent`] on a machine where the real macOS box is not
//! available.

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
/// refusal guard always runs. `capability` says whether this launcher is a
/// real box, a test fake, or absent.
pub trait BoxLauncher: Send + Sync {
    /// Whether this launcher is backed by a real box.
    fn capability(&self) -> BoxCapability;

    /// Starts a box; prefer [`launch_agent`].
    ///
    /// # Errors
    ///
    /// The request is refused, no real box exists, or the box cannot be
    /// applied on this machine.
    fn launch(&self, request: &BoxLaunch) -> Result<BoxSession, BoxError>;
}

/// Checks whether a launcher may run a box in this kind of build.
///
/// A real box always may; a test fake may only in a debug build; an absent
/// box never may. Public so tests exercise the release branch without
/// compiling in release mode.
///
/// # Errors
///
/// [`BoxError::FakeRefusedInRelease`] for a fake in a release build, or
/// [`BoxError::NoRealBox`] when no real box exists.
pub fn ensure_launch_allowed(capability: BoxCapability, debug_build: bool) -> Result<(), BoxError> {
    match (capability, debug_build) {
        (BoxCapability::Real, _) | (BoxCapability::TestFake, true) => Ok(()),
        (BoxCapability::TestFake, false) => Err(BoxError::FakeRefusedInRelease),
        (BoxCapability::Absent, _) => Err(BoxError::NoRealBox),
    }
}

/// The guarded way to start an agent: checks the box is real in release
/// builds, then launches it inside the box.
///
/// # Errors
///
/// [`BoxError::Invalid`] for an incomplete request, or the guard or backend
/// refusal from [`ensure_launch_allowed`] / [`BoxLauncher::launch`].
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_box_is_refused_in_debug_and_release() {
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
    fn release_build_refuses_a_test_fake() {
        assert_eq!(
            ensure_launch_allowed(BoxCapability::TestFake, false),
            Err(BoxError::FakeRefusedInRelease)
        );
        assert_eq!(ensure_launch_allowed(BoxCapability::TestFake, true), Ok(()));
        assert_eq!(ensure_launch_allowed(BoxCapability::Real, false), Ok(()));
    }
}
