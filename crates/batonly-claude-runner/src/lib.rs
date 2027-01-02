//! Headless Claude Code runner (phase 3 box slice X6).
//!
//! The runner starts the installed `claude` CLI in print mode inside the box,
//! with tools on and permission prompts off, a friend folder as its working
//! directory, a per-friend settings home (`HOME` and `CLAUDE_CONFIG_DIR`), the
//! shared sign-in credential linked into that settings home, and all network
//! traffic pointed at the loopback network gate. A task's text goes to stdin
//! and its attached files are copied into the friend folder; the answer,
//! created/changed result files and a JSON-serialisable record come back.
//!
//! Limits are enforced by the runner (wall-clock timeout, output capture cap,
//! input and output file caps). On timeout, cancel or stop the whole process
//! group is killed. The gate is always closed and the process group is always
//! torn down, including when the caller drops [`RunningTask`].
//!
//! # Shared box interfaces
//!
//! The runner uses the shared interfaces in `batonly_sandbox::boxed`: the
//! macOS `sandbox-exec` launcher, the loopback gate, the sharing sign-in
//! manager and the switched-on skills store all implement those traits. A
//! build with no real box backend fails closed through
//! [`NoRealBoxLauncher`] / [`ClaudeRunner::refusing`]; test fakes come from
//! `batonly_sandbox::boxed::fake` in test builds only.
//!
//! # Token expiry helper
//!
//! [`credentials`] links the sharing sign-in file into a settings home and
//! reads or forces the stored token expiry (`claudeAiOauth.expiresAt`, Unix
//! milliseconds) for the P7 probe and diagnostics. The runner records whether
//! the token was expired before the run; the CLI refreshes it through the
//! gate, with X3 keeping one writer.

pub mod credentials;
mod parse;
mod runner;

pub use batonly_sandbox::boxed::{
    AgentSpec, BoxError, BoxLauncher, BoxLimits, BoxRequest, CLAUDE_ALLOWED_HOSTS, CommandSpec,
    GatePort, NetworkGate, NoRealBoxGate, NoRealBoxLauncher, NoRealBoxSignIn, PreparedBox, SignIn,
    SignInContext, SignInState, Skill, Skills, TaskControl, TaskRunRequest, TaskStop,
};
pub use credentials::{
    CREDENTIALS_FILE, CredentialsError, ExpiryEdit, ShareOutcome, credential_value_is_usable,
    credentials_path, expiry_from_json, force_token_expiry, now_unix_ms, prepare_credentials,
    read_token_expiry, refresh_needed, share_credentials, sync_credentials_after, token_is_expired,
};
pub use runner::{
    BoxContext, CLAUDE_ARGS, ClaudeRunner, RunControl, RunRecord, RunStatus, RunnerError,
    RunningTask, StopReason, TaskFile, TaskRequest, TaskResult,
};
