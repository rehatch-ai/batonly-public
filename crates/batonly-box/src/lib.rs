//! macOS sandbox-exec box profiles and launcher for the phase 3 agents.
//!
//! Slice X1 provides the macOS Seatbelt boundary for Claude Code
//! and Codex behind the shared box-launcher shape:
//!
//! - [`profile::render_profile`] renders a deny-by-default Seatbelt profile
//!   per agent: one loopback gate port, one friend folder, that friend's
//!   separate settings home, the sharing-only sign-in folder, and a read-only
//!   allow-list of switched-on skills. Real settings/sign-in, keychain, DNS,
//!   home/LAN network, clipboard, app launch, ssh, launchctl and
//!   `~/Library`/`~/Desktop`/`~/Documents`/`~/Downloads` are denied.
//! - [`MacBoxLauncher`] implements the box-launcher interface: it validates
//!   the request, renders and writes the profile privately, and runs a real
//!   `sandbox-exec -f <profile> /usr/bin/true` preflight before returning a
//!   session. If the profile cannot be applied, launch fails closed and no
//!   agent starts.
//! - A release build (or any launcher that reports [`BoxCapability::Absent`])
//!   refuses to run: there is no fallback that starts an agent outside a box.
//!   Test fakes exist only in test builds/features and are refused when debug
//!   assertions are off.
//!
//! # Slice-local interfaces
//!
//! The shared box interfaces now live in `batonly_sandbox::boxed`, but the
//! shared launcher takes only agent, friend folder, settings home and limits
//! and has no real backend or profile/preflight path yet. [`x0`] therefore
//! keeps the clearly marked slice-local launcher adapter for the inputs this
//! slice needs (gate port, sharing sign-in folder, switched-on skills, agent
//! program/read roots and the wrapped profile); replace it with an adapter
//! over the shared crate when that interface covers those inputs. No
//! X0-owned file is changed by this slice.
//!
//! # What Linux tests cover and what waits for X15 (a real Mac)
//!
//! Linux unit tests cover profile rendering, path validation, escaping,
//! placeholder refusal, launcher guards, private session files, preflight
//! invocation (with a fake `sandbox-exec` script), timeout/failure refusal,
//! and that env is cleared. They do not run macOS kernel enforcement.
//! Mac-only, marked for X15 in the mac run: real `/usr/bin/sandbox-exec`
//! profile syntax and apply, real kernel refusals for files/keychain/DNS/
//! network/clipboard/app launch/ssh/launchctl, and real agent CLI runs.

pub mod launcher;
pub mod profile;
pub mod x0;

pub use launcher::{
    AgentProgram, AgentPrograms, MacBoxConfig, MacBoxLauncher, PreparedMacBox, SYSTEM_SANDBOX_EXEC,
};
pub use profile::{
    CLAUDE_TEMPLATE, CODEX_TEMPLATE, ProfileError, ProfileSpec, render_profile, template_for,
};
pub use x0::{
    Agent, BoxCapability, BoxError, BoxId, BoxLaunch, BoxLauncher, BoxLimits, BoxSession,
    ensure_launch_allowed, launch_agent,
};
