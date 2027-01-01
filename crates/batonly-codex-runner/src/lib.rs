//! Headless Codex runner behind the phase 3 box interfaces.
//!
//! The runner starts the installed `codex` CLI headless inside the box
//! launcher's closed-off space. Tools are on and Codex's own approval prompts
//! and sandbox are off, because the outer box is the boundary. Each task gets
//! one friend folder, one per-friend settings home and a link to the sharing
//! sign-in file; the host environment is cleared, output is captured, and a
//! timeout or a stop ends the whole process group.
//!
//! The runner uses the shared interfaces in `batonly_sandbox::boxed`. The
//! macOS `sandbox-exec` launcher, the loopback gate, the sharing sign-in
//! manager and the switched-on skills store implement those traits. A normal
//! build with no real box backend fails closed through [`NoRealBoxLauncher`]
//! / [`CodexRunner::refusing`]; test fakes come from
//! `batonly_sandbox::boxed::fake` in test builds only.

pub mod expiry;
mod fsutil;
pub mod runner;

pub use batonly_sandbox::boxed::{
    AgentSpec, BoxError, BoxLauncher, BoxLimits, BoxRequest, CODEX_ALLOWED_HOSTS, CommandSpec,
    GatePort, NetworkGate, NoRealBoxGate, NoRealBoxLauncher, NoRealBoxSignIn, NoRealBoxSkills,
    PreparedBox, SignIn, SignInContext, SignInState, Skill, Skills, TaskControl, TaskRunRequest,
    TaskStop,
};
pub use expiry::{
    ExpiryReport, ExpiryStrategy, TokenExpiryError, codex_auth_value_is_usable,
    codex_credential_path, expire_codex_token, expire_codex_token_at, validate_codex_auth_value,
};
pub use runner::{
    CodexRunner, FriendTask, OutputFile, RunControl, RunOutcome, RunRecord, RunnerError, TaskFile,
    TaskResult,
};
