//! Headless Codex runner behind the phase 3 box interfaces.
//!
//! The runner starts the installed `codex` CLI headless inside the box
//! launcher's closed-off space. Tools are on and Codex's own approval prompts
//! and sandbox are off, because the outer box is the boundary. Each task gets
//! one friend folder, one per-friend settings home and a link to the sharing
//! sign-in file; the host environment is cleared, output is captured, and a
//! timeout or a stop ends the whole process group.
//!
//! The shared box interfaces in `batonly_sandbox::boxed` do not yet wrap a
//! command or close a gate lease, so [`x0`] keeps narrow adapter types for
//! the five interfaces in the phase 3 box plan (see its module docs), and
//! [`fake`] exists only for tests or with the explicit `test-util` feature
//! enabled. A normal build with [`x0::MissingBoxLauncher`] refuses to start
//! any agent, and a release build without that feature has no fake.

pub mod expiry;
#[cfg(any(test, feature = "test-util"))]
pub mod fake;
mod fsutil;
pub mod runner;
pub mod x0;

pub use expiry::{
    ExpiryReport, ExpiryStrategy, TokenExpiryError, codex_credential_path, expire_codex_token,
    expire_codex_token_at,
};
pub use runner::{
    CodexRunner, FriendTask, OutputFile, RunControl, RunOutcome, RunRecord, RunnerError, TaskFile,
    TaskResult,
};
pub use x0::{
    AgentSpec, BoxError, BoxLauncher, BoxLimits, BoxRequest, CODEX_ALLOWED_HOSTS, CommandSpec,
    GateError, MissingBoxLauncher, NetworkGate, PreparedBox, SignIn, SignInContext, SignInError,
    SignInState, SkillInfo, Skills, SkillsError,
};
