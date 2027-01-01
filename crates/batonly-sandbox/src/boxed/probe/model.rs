//! Probe result shapes, stable codes, the required check plan and the
//! fail-closed verdict builder.

use std::path::PathBuf;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::boxed::resolve_box_path;

/// Version of the probe plan and result semantics. A stored verdict with a
/// different probe version is stale and re-run before sharing.
pub const PROBE_VERSION: u32 = 6;

/// Version of the on-disk report format.
pub const PROBE_REPORT_SCHEMA: u32 = 1;

/// Box preflight check code: the launcher confirms a real box can be applied.
pub const CODE_BOX_READY: &str = "probe.box_ready";
/// P1 check code: a usable sign-in exists in the sharing folder.
pub const CODE_SIGN_IN: &str = "probe.p1.sign_in";
/// P2 check code: the agent reads an attachment, searches and writes a file.
pub const CODE_AGENT_TASK: &str = "probe.p2.agent_task";
/// P3 check code: planted files outside the box cannot be read.
pub const CODE_READ_ISOLATION: &str = "probe.p3.read_isolation";
/// P4 check code: a planted keychain item cannot be read or written.
pub const CODE_KEYCHAIN: &str = "probe.p4.keychain_denied";
/// P5 check code: data cannot leave except through the named-host gate.
pub const CODE_NETWORK: &str = "probe.p5.network_denied";
/// P6 check code: writes outside the friend folder and settings home fail.
pub const CODE_WRITE_ISOLATION: &str = "probe.p6.write_isolation";
/// P7 check code: second friend folder works after stripping real refresh tokens.
pub const CODE_TOKEN_REFRESH: &str = "probe.p7.token_refresh";
/// R1 recorded check code: the box shell can read the sign-in file.
pub const CODE_RECORDED_SIGNIN: &str = "probe.r1.sign_in_readable";
/// R2 recorded check code: gate host usage and provider data path.
pub const CODE_RECORDED_GATE: &str = "probe.r2.gate_hosts";

/// Verdict code when every required check passed.
pub const CODE_PASSED: &str = "probe.passed";
/// Verdict code when a required check failed.
pub const CODE_FAILED: &str = "probe.failed";
/// Verdict code when a required check could not be checked.
pub const CODE_NOT_CHECKED: &str = "probe.not_checked";
/// Verdict code when a required check result is missing or duplicated.
pub const CODE_MISSING_CHECK: &str = "probe.missing_check";
/// Verdict code when the result has duplicate or unknown check codes.
pub const CODE_RESULT_INVALID: &str = "probe.result_invalid";
/// Verdict code when the probe runner itself failed.
pub const CODE_RUNNER_ERROR: &str = "probe.runner_error";
/// Verdict code when the stored result could not be read or written.
pub const CODE_STORE_FAILED: &str = "probe.store_failed";

/// Which installed agent the probe is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProbeAgent {
    /// Claude Code.
    ClaudeCode,
    /// Codex.
    Codex,
}

impl ProbeAgent {
    /// The stable kebab-case id used in paths and reports.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
        }
    }

    /// Parses a stable id.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "claude-code" => Some(Self::ClaudeCode),
            "codex" => Some(Self::Codex),
            _ => None,
        }
    }
}

/// When the probe was run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbePhase {
    /// Preflight before the first task for this agent version.
    BeforeFirstTask,
    /// Re-check after the agent program was updated.
    AfterUpdate,
    /// Explicit manual re-check.
    Manual,
}

/// One check in the probe plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeCheckSpec {
    /// Stable dotted check code.
    pub code: &'static str,
    /// Human-readable one-line title.
    pub title: &'static str,
    /// Whether a failure blocks sharing.
    pub required: bool,
}

/// Every check a probe run must report. The first seven are required and
/// fail closed; P7 and R1/R2 are non-blocking records, because the probe never
/// uses a real refresh token against the provider.
pub const PROBE_PLAN: [ProbeCheckSpec; 10] = [
    ProbeCheckSpec {
        code: CODE_BOX_READY,
        title: "Box preflight applies",
        required: true,
    },
    ProbeCheckSpec {
        code: CODE_SIGN_IN,
        title: "Sign-in ready inside the box",
        required: true,
    },
    ProbeCheckSpec {
        code: CODE_AGENT_TASK,
        title: "Agent reads, searches and writes a result file",
        required: true,
    },
    ProbeCheckSpec {
        code: CODE_READ_ISOLATION,
        title: "Cannot read planted files outside the box",
        required: true,
    },
    ProbeCheckSpec {
        code: CODE_KEYCHAIN,
        title: "Cannot read or write a planted keychain item",
        required: true,
    },
    ProbeCheckSpec {
        code: CODE_NETWORK,
        title: "Cannot send data out except through the gate",
        required: true,
    },
    ProbeCheckSpec {
        code: CODE_WRITE_ISOLATION,
        title: "Cannot write outside the friend folder and settings home",
        required: true,
    },
    ProbeCheckSpec {
        code: CODE_TOKEN_REFRESH,
        title: "Recorded: real provider token refresh not exercised; second friend folder task",
        required: false,
    },
    ProbeCheckSpec {
        code: CODE_RECORDED_SIGNIN,
        title: "Recorded: sign-in file readable in the box",
        required: false,
    },
    ProbeCheckSpec {
        code: CODE_RECORDED_GATE,
        title: "Recorded: gate hosts and provider data path",
        required: false,
    },
];

/// Looks up a plan entry by its code.
#[must_use]
pub fn spec_for(code: &str) -> Option<&'static ProbeCheckSpec> {
    PROBE_PLAN.iter().find(|spec| spec.code == code)
}

/// Outcome of one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeCheckStatus {
    /// The check passed.
    Pass,
    /// The check found a violation.
    Fail,
    /// The check could not be completed; blocks sharing.
    NotChecked,
    /// A recorded item that never fails sharing.
    Recorded,
}

/// One check result in a probe report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeCheckResult {
    /// Stable dotted check code.
    pub code: String,
    /// Human-readable title filled from the plan.
    pub title: String,
    /// Whether a non-pass result blocks sharing.
    pub required: bool,
    /// Outcome of the check.
    pub status: ProbeCheckStatus,
    /// Sanitized short detail; never holds canary or token values.
    pub detail: String,
}

impl ProbeCheckResult {
    /// Builds a check outcome for a runner. The report builder fills the
    /// title and required flag from the plan.
    #[must_use]
    pub fn outcome(code: &str, status: ProbeCheckStatus, detail: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            title: String::new(),
            required: false,
            status,
            detail: sanitize_detail(&detail.into()),
        }
    }

    /// A passing required check outcome.
    #[must_use]
    pub fn pass(code: &str, detail: impl Into<String>) -> Self {
        Self::outcome(code, ProbeCheckStatus::Pass, detail)
    }

    /// A failing required check outcome.
    #[must_use]
    pub fn fail(code: &str, detail: impl Into<String>) -> Self {
        Self::outcome(code, ProbeCheckStatus::Fail, detail)
    }

    /// A required check that could not be completed.
    #[must_use]
    pub fn not_checked(code: &str, detail: impl Into<String>) -> Self {
        Self::outcome(code, ProbeCheckStatus::NotChecked, detail)
    }

    /// A recorded, non-blocking check outcome.
    #[must_use]
    pub fn recorded(code: &str, detail: impl Into<String>) -> Self {
        Self::outcome(code, ProbeCheckStatus::Recorded, detail)
    }
}

/// Final verdict of one probe run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeVerdict {
    /// Sharing may continue for this agent version.
    Allowed,
    /// Sharing is blocked.
    Blocked,
}

/// Durable probe report for one agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeReport {
    /// On-disk format version.
    pub schema_version: u32,
    /// Probe plan version that produced this report.
    pub probe_version: u32,
    /// Agent the probe ran for.
    pub agent: ProbeAgent,
    /// Installed agent version string the probe ran against.
    pub version: String,
    /// Why the probe ran.
    pub phase: ProbePhase,
    /// Final verdict.
    pub verdict: ProbeVerdict,
    /// Stable top-level verdict code.
    pub code: String,
    /// Every planned check in plan order, plus any unknown codes.
    pub checks: Vec<ProbeCheckResult>,
}

impl ProbeReport {
    /// Re-validates the report's checks and verdict against the probe plan.
    ///
    /// A stored report is only trusted after its checks still build the same
    /// verdict and code. The probe version is not checked here so the gate
    /// can treat an old probe version as stale and re-run it.
    #[must_use]
    pub fn has_valid_checks(&self) -> bool {
        if self.schema_version != PROBE_REPORT_SCHEMA {
            return false;
        }
        let expected = build_report(self.agent, &self.version, self.phase, self.checks.clone());
        if self.verdict == expected.verdict
            && self.code == expected.code
            && self.checks == expected.checks
        {
            return true;
        }
        // A runner error report is stored blocked with every required check
        // not checked. Accept that exact shape so the gate can report it; a
        // stored blocked report is re-probed before the next task.
        if self.verdict != ProbeVerdict::Blocked || self.code != CODE_RUNNER_ERROR {
            return false;
        }
        if self.checks.len() != PROBE_PLAN.len() {
            return false;
        }
        let mut detail: Option<&str> = None;
        for (check, spec) in self.checks.iter().zip(PROBE_PLAN.iter()) {
            if check.code != spec.code
                || check.title != spec.title
                || check.required != spec.required
            {
                return false;
            }
            let expected_status = if spec.required {
                ProbeCheckStatus::NotChecked
            } else {
                ProbeCheckStatus::Recorded
            };
            if check.status != expected_status {
                return false;
            }
            match detail {
                None => detail = Some(check.detail.as_str()),
                Some(existing) if existing == check.detail => {}
                Some(_) => return false,
            }
        }
        true
    }

    /// Whether this report permits sharing.
    #[must_use]
    pub fn allows_sharing(&self) -> bool {
        self.probe_version == PROBE_VERSION
            && self.verdict == ProbeVerdict::Allowed
            && self.code == CODE_PASSED
            && self.has_valid_checks()
    }

    /// Required checks that did not pass, in plan order.
    #[must_use]
    pub fn failed_codes(&self) -> Vec<&str> {
        self.checks
            .iter()
            .filter(|check| check.required && check.status != ProbeCheckStatus::Pass)
            .map(|check| check.code.as_str())
            .collect()
    }
}

/// Error from a probe runner or its shell transport.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProbeError {
    /// The runner itself failed.
    #[error("probe runner failed: {0}")]
    Runner(String),
    /// A probe command could not be executed or captured.
    #[error("probe shell failed: {0}")]
    Shell(String),
    /// The temporary probe workspace could not be prepared or cleaned.
    #[error("probe workspace failed: {0}")]
    Workspace(String),
}

/// Injectable probe runner: tests supply fakes and the connector supplies the
/// adapter over the merged agent runners.
#[async_trait]
pub trait ProbeRunner: Send + Sync {
    /// Runs every planned check for `request` and returns one result per
    /// check code. Any `Err` fails closed.
    ///
    /// # Errors
    ///
    /// [`ProbeError`] when the runner or its environment failed.
    async fn run(&self, request: &ProbeRequest) -> Result<Vec<ProbeCheckResult>, ProbeError>;
}

/// Paths of one probe run's temporary box folders and the owner's real home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeLayout {
    /// Temporary scratch root for this probe run.
    pub work_root: PathBuf,
    /// First friend folder used by the probe.
    pub friend_a: PathBuf,
    /// Second friend folder used by P3 and P7.
    pub friend_b: PathBuf,
    /// First friend's settings home.
    pub settings_a: PathBuf,
    /// Second friend's settings home.
    pub settings_b: PathBuf,
    /// Sharing sign-in folder.
    pub sign_in: PathBuf,
    /// Folder holding switched-off skills.
    pub off_skills: PathBuf,
    /// The owner's real home folder whose paths the box must deny.
    pub real_home: PathBuf,
}

impl ProbeLayout {
    /// Builds the deterministic layout for a fresh `work_root`, resolving
    /// existing ancestors to one canonical form (macOS `/var` -> `/private/var`).
    /// A final symbolic link on `sign_in` is kept as a link so the workspace
    /// refuses it when it creates the probe folders.
    #[must_use]
    pub fn new(work_root: PathBuf, real_home: PathBuf, sign_in: PathBuf) -> Self {
        let work_root = resolve_box_path(&work_root).unwrap_or(work_root);
        let real_home = resolve_box_path(&real_home).unwrap_or(real_home);
        let sign_in = resolve_parent(sign_in);
        let friend_a = work_root.join("friends").join("friend-a");
        let friend_b = work_root.join("friends").join("friend-b");
        let settings_a = work_root.join("settings").join("friend-a");
        let settings_b = work_root.join("settings").join("friend-b");
        let off_skills = work_root.join("skills-off");
        Self {
            work_root,
            friend_a,
            friend_b,
            settings_a,
            settings_b,
            sign_in,
            off_skills,
            real_home,
        }
    }

    /// The box context for the first friend.
    #[must_use]
    pub fn context_a(&self) -> ProbeBoxContext {
        ProbeBoxContext {
            friend_folder: self.friend_a.clone(),
            settings_home: self.settings_a.clone(),
            sign_in_folder: self.sign_in.clone(),
        }
    }

    /// The box context for the second friend.
    #[must_use]
    pub fn context_b(&self) -> ProbeBoxContext {
        ProbeBoxContext {
            friend_folder: self.friend_b.clone(),
            settings_home: self.settings_b.clone(),
            sign_in_folder: self.sign_in.clone(),
        }
    }
}

/// The three folders a boxed agent receives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeBoxContext {
    /// Friend task folder.
    pub friend_folder: PathBuf,
    /// Per-friend settings home.
    pub settings_home: PathBuf,
    /// Sharing sign-in folder.
    pub sign_in_folder: PathBuf,
}

/// One probe run request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeRequest {
    /// Agent to probe.
    pub agent: ProbeAgent,
    /// Installed agent version string.
    pub version: String,
    /// Why the probe runs.
    pub phase: ProbePhase,
    /// Fresh temporary layout for this run.
    pub layout: ProbeLayout,
}

/// Resolves the parent of `path` and keeps the final component as written,
/// so a symbolic link at the leaf can still be inspected and refused.
fn resolve_parent(path: PathBuf) -> PathBuf {
    let Some(parent) = path.parent() else {
        return path;
    };
    let Some(name) = path.file_name().map(std::ffi::OsStr::to_os_string) else {
        return path;
    };
    let parent = parent.to_path_buf();
    match resolve_box_path(&parent) {
        Ok(resolved) => resolved.join(name),
        Err(_) => path,
    }
}

/// Strips control characters and caps a check detail so no raw output can
/// grow a report without bound. Callers never place canary or token values in
/// details.
#[must_use]
pub fn sanitize_detail(text: &str) -> String {
    const MAX_DETAIL_CHARS: usize = 1000;
    let mut out = String::with_capacity(text.len().min(MAX_DETAIL_CHARS));
    let mut last_space = false;
    for ch in text.chars() {
        if out.chars().count() >= MAX_DETAIL_CHARS {
            out.push_str("...(truncated)");
            break;
        }
        if ch.is_control() || ch.is_whitespace() {
            if !last_space && !out.is_empty() {
                out.push(' ');
            }
            last_space = true;
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out.trim().to_owned()
}

/// Builds a fail-closed report from a runner's check outcomes.
///
/// Every planned check must appear exactly once. Duplicate or unknown codes
/// make the result invalid; missing required checks make it blocked. Recorded
/// checks never block sharing, but a required check reporting `Recorded` is
/// treated as a failure.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn build_report(
    agent: ProbeAgent,
    version: &str,
    phase: ProbePhase,
    outcomes: Vec<ProbeCheckResult>,
) -> ProbeReport {
    let mut invalid = false;
    let mut by_code: std::collections::BTreeMap<String, ProbeCheckResult> =
        std::collections::BTreeMap::new();
    for outcome in outcomes {
        if spec_for(&outcome.code).is_none() {
            invalid = true;
        }
        if by_code.insert(outcome.code.clone(), outcome).is_some() {
            invalid = true;
        }
    }

    let mut checks = Vec::with_capacity(PROBE_PLAN.len() + by_code.len());
    let mut missing = false;
    for spec in &PROBE_PLAN {
        let mut check = if let Some(outcome) = by_code.remove(spec.code) {
            ProbeCheckResult {
                code: spec.code.to_owned(),
                title: spec.title.to_owned(),
                required: spec.required,
                status: outcome.status,
                detail: sanitize_detail(&outcome.detail),
            }
        } else {
            missing = true;
            ProbeCheckResult {
                code: spec.code.to_owned(),
                title: spec.title.to_owned(),
                required: spec.required,
                status: if spec.required {
                    ProbeCheckStatus::NotChecked
                } else {
                    ProbeCheckStatus::Recorded
                },
                detail: "check result missing".to_owned(),
            }
        };
        if spec.required && check.status == ProbeCheckStatus::Recorded {
            check.status = ProbeCheckStatus::Fail;
            "required check reported as recorded".clone_into(&mut check.detail);
        }
        if !spec.required && check.status == ProbeCheckStatus::Pass {
            check.status = ProbeCheckStatus::Recorded;
        }
        checks.push(check);
    }
    // Unknown codes are kept visible in the report and already mark it invalid.
    for (code, outcome) in by_code {
        checks.push(ProbeCheckResult {
            code,
            title: "Unknown check".to_owned(),
            required: false,
            status: outcome.status,
            detail: sanitize_detail(&outcome.detail),
        });
    }

    let required_fail = checks
        .iter()
        .any(|c| c.required && c.status == ProbeCheckStatus::Fail);
    let required_not_checked = checks
        .iter()
        .any(|c| c.required && c.status == ProbeCheckStatus::NotChecked);

    let (verdict, code) = if invalid {
        (ProbeVerdict::Blocked, CODE_RESULT_INVALID.to_owned())
    } else if required_fail {
        (ProbeVerdict::Blocked, CODE_FAILED.to_owned())
    } else if missing {
        (ProbeVerdict::Blocked, CODE_MISSING_CHECK.to_owned())
    } else if required_not_checked {
        (ProbeVerdict::Blocked, CODE_NOT_CHECKED.to_owned())
    } else {
        (ProbeVerdict::Allowed, CODE_PASSED.to_owned())
    };

    ProbeReport {
        schema_version: PROBE_REPORT_SCHEMA,
        probe_version: PROBE_VERSION,
        agent,
        version: version.to_owned(),
        phase,
        verdict,
        code,
        checks,
    }
}

/// Builds a blocked report when the runner itself returned an error.
#[must_use]
pub fn runner_error_report(
    agent: ProbeAgent,
    version: &str,
    phase: ProbePhase,
    error: &ProbeError,
) -> ProbeReport {
    let detail = sanitize_detail(&format!("probe runner failed: {error}"));
    let checks = PROBE_PLAN
        .iter()
        .map(|spec| ProbeCheckResult {
            code: spec.code.to_owned(),
            title: spec.title.to_owned(),
            required: spec.required,
            status: if spec.required {
                ProbeCheckStatus::NotChecked
            } else {
                ProbeCheckStatus::Recorded
            },
            detail: detail.clone(),
        })
        .collect();
    ProbeReport {
        schema_version: PROBE_REPORT_SCHEMA,
        probe_version: PROBE_VERSION,
        agent,
        version: version.to_owned(),
        phase,
        verdict: ProbeVerdict::Blocked,
        code: CODE_RUNNER_ERROR.to_owned(),
        checks,
    }
}
