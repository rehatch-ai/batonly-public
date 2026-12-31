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
//! # X0 interfaces in this slice
//!
//! The shared box interfaces live in `batonly_sandbox::boxed`, but they do
//! not yet carry the command wrapping, gate lease or sign-in context paths
//! this runner needs. [`x0`] holds clearly marked slice-local stand-ins for
//! the five X0 interfaces (box launcher, network gate, sign-in, task run
//! request/result shapes, skills) and [`fake`] holds fakes that compile only
//! for tests or with the explicit `test-util` feature enabled. The real build
//! uses [`x0::MissingBoxLauncher`], which refuses to start until a real box
//! launcher is wired in: no agent runs outside a box, and a release build
//! without that feature has no fake.
//!
//! # Token expiry helper
//!
//! [`credentials`] links the sharing sign-in file into a settings home and
//! reads or forces the stored token expiry (`claudeAiOauth.expiresAt`, Unix
//! milliseconds) for the P7 probe and diagnostics. The runner records whether
//! the token was expired before the run; the CLI refreshes it through the
//! gate, with X3 keeping one writer.

pub mod credentials;
#[cfg(any(test, feature = "test-util"))]
pub mod fake;
mod parse;
mod runner;
pub mod x0;

pub use credentials::{
    CREDENTIALS_FILE, CredentialsError, ExpiryEdit, ShareOutcome, credentials_path,
    expiry_from_json, force_token_expiry, now_unix_ms, read_token_expiry, refresh_needed,
    share_credentials, token_is_expired,
};
pub use runner::{
    BoxContext, CLAUDE_ARGS, ClaudeRunner, RunControl, RunRecord, RunStatus, RunnerError,
    RunningTask, StopReason, TaskFile, TaskRequest, TaskResult,
};
