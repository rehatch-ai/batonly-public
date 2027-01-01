//! Productized box probes (slice X13).
//!
//! The probes in this module come from the box trial's canary checks (P1-P7
//! and the two recorded lines R1/R2). They run before the first task for an
//! agent version and again after an agent update; any required failure,
//! not-checked result, missing result or runner error blocks sharing
//! (fail closed).
//!
//! The pieces:
//!
//! - [`model`]: stable check and verdict codes, the probe plan, report
//!   shapes and the fail-closed report builder.
//! - [`gate`]: durable report storage and the [`gate::ProbeGate`] entry
//!   points called before the first task and after an update.
//! - [`trial`]: the ported trial checks over an injectable [`trial::ProbeShell`]
//!   transport, with planted canaries, child-process checks and box-off
//!   controls.
//! - [`fake`]: scripted runners for tests only (`cfg(test)` or debug
//!   assertions); never compiled into a release build.
//!
//! The connector supplies the real shell adapter over the merged Claude Code
//! and Codex runner interfaces, so tests need no network or sign-in values.

#[cfg(any(test, debug_assertions))]
pub mod fake;
pub mod gate;
pub mod model;
pub mod net_helper;
pub mod trial;

#[cfg(test)]
mod tests;

#[cfg(any(test, debug_assertions))]
pub use fake::FakeProbeRunner;
pub use gate::{ProbeBlocked, ProbeGate, ProbeGateConfig, ProbeStoreError};
pub use model::{
    CODE_AGENT_TASK, CODE_BOX_READY, CODE_FAILED, CODE_KEYCHAIN, CODE_MISSING_CHECK, CODE_NETWORK,
    CODE_NOT_CHECKED, CODE_PASSED, CODE_READ_ISOLATION, CODE_RECORDED_GATE, CODE_RECORDED_SIGNIN,
    CODE_RESULT_INVALID, CODE_RUNNER_ERROR, CODE_SIGN_IN, CODE_STORE_FAILED, CODE_TOKEN_REFRESH,
    CODE_WRITE_ISOLATION, PROBE_PLAN, PROBE_REPORT_SCHEMA, PROBE_VERSION, ProbeAgent,
    ProbeBoxContext, ProbeCheckResult, ProbeCheckSpec, ProbeCheckStatus, ProbeError, ProbeLayout,
    ProbePhase, ProbeReport, ProbeRequest, ProbeRunner, ProbeVerdict, build_report,
    runner_error_report, sanitize_detail, spec_for,
};
pub use net_helper::{
    GateCheckResult, NetworkProbeKind, NetworkProbeMode, NetworkProbeReport, PROBE_GATE_PORT_ENV,
    PROBE_NETWORK_SUBCOMMAND, parse_probe_helper_output, run_network_probe, run_probe_helper_cli,
};
pub use trial::{ProbeOutput, ProbeShell, ProbeTaskOutcome, TrialProbeRunner};
