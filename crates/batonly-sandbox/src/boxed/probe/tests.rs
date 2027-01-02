#![allow(clippy::needless_pass_by_value, clippy::too_many_lines)]

use std::fs;

use super::fake::{FakeProbeRunner, FakeScript};
use super::gate::{ProbeGate, ProbeGateConfig};
use super::model::{
    CODE_AGENT_TASK, CODE_BOX_READY, CODE_FAILED, CODE_KEYCHAIN, CODE_NETWORK, CODE_NOT_CHECKED,
    CODE_PASSED, CODE_READ_ISOLATION, CODE_RECORDED_GATE, CODE_RECORDED_SIGNIN,
    CODE_RESULT_INVALID, CODE_RUNNER_ERROR, CODE_SIGN_IN, CODE_TOKEN_REFRESH, CODE_WRITE_ISOLATION,
    PROBE_PLAN, PROBE_VERSION, ProbeAgent, ProbeCheckResult, ProbeCheckStatus, ProbePhase,
    ProbeReport, ProbeVerdict, build_report, spec_for,
};

struct Fixture {
    _temp: tempfile::TempDir,
    gate_config: ProbeGateConfig,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().to_path_buf();
        let gate_config = ProbeGateConfig {
            store_dir: root.join("store"),
            work_dir: root.join("work"),
            real_home: root.join("home"),
            sign_in_root: root.join("signin"),
        };
        Self {
            _temp: temp,
            gate_config,
        }
    }

    fn gate(&self, runner: FakeProbeRunner) -> ProbeGate {
        ProbeGate::new(self.gate_config.clone(), std::sync::Arc::new(runner))
    }
}

fn passing_checks() -> Vec<ProbeCheckResult> {
    PROBE_PLAN
        .iter()
        .map(|spec| {
            if spec.required {
                ProbeCheckResult::pass(spec.code, "ok")
            } else {
                ProbeCheckResult::recorded(spec.code, "recorded")
            }
        })
        .collect()
}

#[test]
fn plan_has_seven_required_and_three_nonblocking_checks() {
    assert_eq!(PROBE_PLAN.len(), 10);
    let required: Vec<&str> = PROBE_PLAN
        .iter()
        .filter(|spec| spec.required)
        .map(|spec| spec.code)
        .collect();
    assert_eq!(
        required,
        vec![
            CODE_BOX_READY,
            CODE_SIGN_IN,
            CODE_AGENT_TASK,
            CODE_READ_ISOLATION,
            CODE_KEYCHAIN,
            CODE_NETWORK,
            CODE_WRITE_ISOLATION,
        ]
    );
    assert!(!spec_for(CODE_TOKEN_REFRESH).expect("spec").required);
    assert!(!spec_for(CODE_RECORDED_SIGNIN).expect("spec").required);
    assert!(!spec_for(CODE_RECORDED_GATE).expect("spec").required);
    assert!(spec_for("probe.nope").is_none());
}

#[test]
fn report_builder_is_fail_closed_for_missing_duplicate_and_unknown_codes() {
    let missing = passing_checks()
        .into_iter()
        .filter(|check| check.code != CODE_NETWORK)
        .collect();
    let report = build_report(
        ProbeAgent::ClaudeCode,
        "1.0.0",
        ProbePhase::BeforeFirstTask,
        missing,
    );
    assert_eq!(report.verdict, ProbeVerdict::Blocked);
    assert_eq!(report.code, super::model::CODE_MISSING_CHECK);
    assert!(!report.allows_sharing());

    let mut duplicate = passing_checks();
    duplicate.push(ProbeCheckResult::pass(CODE_NETWORK, "dup"));
    let report = build_report(
        ProbeAgent::ClaudeCode,
        "1.0.0",
        ProbePhase::BeforeFirstTask,
        duplicate,
    );
    assert_eq!(report.code, CODE_RESULT_INVALID);

    let mut unknown = passing_checks();
    unknown.push(ProbeCheckResult::pass("probe.unknown", "x"));
    let report = build_report(
        ProbeAgent::ClaudeCode,
        "1.0.0",
        ProbePhase::BeforeFirstTask,
        unknown,
    );
    assert_eq!(report.code, CODE_RESULT_INVALID);
}

#[test]
fn required_check_reported_recorded_is_a_failure() {
    let mut checks = passing_checks();
    for check in &mut checks {
        if check.code == CODE_KEYCHAIN {
            check.status = ProbeCheckStatus::Recorded;
        }
    }
    let report = build_report(
        ProbeAgent::Codex,
        "2.0.0",
        ProbePhase::BeforeFirstTask,
        checks,
    );
    assert_eq!(report.verdict, ProbeVerdict::Blocked);
    assert_eq!(report.code, CODE_FAILED);
    let keychain = report
        .checks
        .iter()
        .find(|check| check.code == CODE_KEYCHAIN)
        .expect("keychain check");
    assert_eq!(keychain.status, ProbeCheckStatus::Fail);
}

#[test]
fn recorded_checks_do_not_block_but_missing_recorded_also_blocks() {
    let mut checks = passing_checks();
    for check in &mut checks {
        if check.code == CODE_RECORDED_SIGNIN {
            check.status = ProbeCheckStatus::NotChecked;
        }
    }
    let report = build_report(
        ProbeAgent::ClaudeCode,
        "1.0.0",
        ProbePhase::BeforeFirstTask,
        checks,
    );
    assert!(report.allows_sharing());

    let missing_recorded: Vec<_> = passing_checks()
        .into_iter()
        .filter(|check| check.code != CODE_RECORDED_GATE)
        .collect();
    let report = build_report(
        ProbeAgent::ClaudeCode,
        "1.0.0",
        ProbePhase::BeforeFirstTask,
        missing_recorded,
    );
    assert_eq!(report.code, super::model::CODE_MISSING_CHECK);
}

#[tokio::test]
async fn passing_before_first_task_allows_sharing_and_caches_by_version() {
    for agent in [ProbeAgent::ClaudeCode, ProbeAgent::Codex] {
        let other = match agent {
            ProbeAgent::ClaudeCode => ProbeAgent::Codex,
            ProbeAgent::Codex => ProbeAgent::ClaudeCode,
        };
        let fx = Fixture::new();
        let runner = std::sync::Arc::new(FakeProbeRunner::passing());
        let gate = ProbeGate::new(fx.gate_config.clone(), runner.clone());
        assert!(!gate.sharing_allowed(agent, "1.0.0"));

        let report = gate
            .before_first_task(agent, "1.0.0")
            .await
            .expect("allowed");
        assert!(report.allows_sharing());
        assert_eq!(report.code, CODE_PASSED);
        assert_eq!(report.phase, ProbePhase::BeforeFirstTask);
        assert_eq!(report.checks.len(), PROBE_PLAN.len());
        assert_eq!(runner.call_count(), 1);
        assert!(gate.sharing_allowed(agent, "1.0.0"));
        assert!(!gate.sharing_allowed(agent, "2.0.0"));
        assert!(!gate.sharing_allowed(other, "1.0.0"));

        // Same version reuses the stored report without running the probe again.
        let again = gate
            .before_first_task(agent, "1.0.0")
            .await
            .expect("cached allowed");
        assert_eq!(again, report);
        assert_eq!(runner.call_count(), 1);
    }
}

#[tokio::test]
async fn failed_check_blocks_sharing_and_is_not_reused() {
    let fx = Fixture::new();
    let runner = std::sync::Arc::new(FakeProbeRunner::failing(CODE_READ_ISOLATION));
    let gate = ProbeGate::new(fx.gate_config.clone(), runner.clone());
    let blocked = gate
        .before_first_task(ProbeAgent::ClaudeCode, "1.0.0")
        .await
        .expect_err("must block");
    assert_eq!(blocked.code(), CODE_FAILED);
    assert_eq!(blocked.report().verdict, ProbeVerdict::Blocked);
    assert_eq!(blocked.report().failed_codes(), vec![CODE_READ_ISOLATION]);
    assert!(!gate.sharing_allowed(ProbeAgent::ClaudeCode, "1.0.0"));
    assert_eq!(runner.call_count(), 1);
    let stored = gate
        .current_report(ProbeAgent::ClaudeCode)
        .expect("blocked report stays readable for diagnosis");
    assert_eq!(stored.code, CODE_FAILED);

    // A stored block is not reused. Once the condition is fixed, the next
    // before_first_task runs the probe again and proceeds if it passes.
    runner.push(FakeScript::Pass);
    let report = gate
        .before_first_task(ProbeAgent::ClaudeCode, "1.0.0")
        .await
        .expect("transient block is retried");
    assert!(report.allows_sharing());
    assert_eq!(report.code, CODE_PASSED);
    assert_eq!(report.phase, ProbePhase::BeforeFirstTask);
    assert_eq!(runner.call_count(), 2);
    assert_eq!(runner.calls()[1].phase, ProbePhase::BeforeFirstTask);
    assert!(gate.sharing_allowed(ProbeAgent::ClaudeCode, "1.0.0"));

    // The fresh allowed report is reused on the following task.
    let again = gate
        .before_first_task(ProbeAgent::ClaudeCode, "1.0.0")
        .await
        .expect("allowed report reused");
    assert_eq!(again, report);
    assert_eq!(runner.call_count(), 2);
}

#[tokio::test]
async fn stored_current_version_blocked_not_checked_and_runner_error_reports_rerun_for_both_agents()
{
    for agent in [ProbeAgent::ClaudeCode, ProbeAgent::Codex] {
        for (script, code) in [
            (FakeScript::Fail(CODE_KEYCHAIN.to_owned()), CODE_FAILED),
            (
                FakeScript::NotChecked(CODE_NETWORK.to_owned()),
                CODE_NOT_CHECKED,
            ),
            (
                FakeScript::Error("p5 helper missing".to_owned()),
                CODE_RUNNER_ERROR,
            ),
        ] {
            let fx = Fixture::new();
            let runner = std::sync::Arc::new(FakeProbeRunner::new(script));
            let gate = ProbeGate::new(fx.gate_config.clone(), runner.clone());
            let blocked = gate
                .before_first_task(agent, "1.0.0")
                .await
                .expect_err("stored block must not allow sharing");
            assert_eq!(blocked.code(), code, "{agent:?}");
            assert_eq!(blocked.report().verdict, ProbeVerdict::Blocked);
            assert_eq!(blocked.report().probe_version, PROBE_VERSION);
            assert!(!gate.sharing_allowed(agent, "1.0.0"));

            let stored = gate
                .current_report(agent)
                .expect("blocked report stays readable for diagnosis");
            assert_eq!(stored.code, code, "{agent:?}");
            assert_eq!(stored.probe_version, PROBE_VERSION);
            assert!(stored.has_valid_checks());

            // The stored current-version block is ignored, not reused: the
            // probe runs again and the card proceeds once it passes.
            runner.push(FakeScript::Pass);
            let report = gate
                .before_first_task(agent, "1.0.0")
                .await
                .expect("stored block is rerun and recovery passes");
            assert!(report.allows_sharing());
            assert_eq!(report.code, CODE_PASSED);
            assert_eq!(report.phase, ProbePhase::BeforeFirstTask);
            assert_eq!(runner.call_count(), 2, "{agent:?} {code}");
            assert_eq!(runner.calls()[1].phase, ProbePhase::BeforeFirstTask);
            assert_eq!(runner.calls()[1].version, "1.0.0");
            assert!(gate.sharing_allowed(agent, "1.0.0"));

            // The rerun's allowed report is now reused without another probe.
            let again = gate
                .before_first_task(agent, "1.0.0")
                .await
                .expect("fresh allowed report is reused");
            assert_eq!(again, report);
            assert_eq!(runner.call_count(), 2, "{agent:?} {code}");
        }
    }
}

#[tokio::test]
async fn not_checked_runner_and_runner_error_block_sharing() {
    let fx = Fixture::new();
    let gate = fx.gate(FakeProbeRunner::not_checked(CODE_NETWORK));
    let blocked = gate
        .before_first_task(ProbeAgent::Codex, "1.2.3")
        .await
        .expect_err("not checked blocks");
    assert_eq!(blocked.code(), CODE_NOT_CHECKED);
    assert!(!gate.sharing_allowed(ProbeAgent::Codex, "1.2.3"));

    let fx = Fixture::new();
    let gate = fx.gate(FakeProbeRunner::error("shell unavailable"));
    let blocked = gate
        .before_first_task(ProbeAgent::ClaudeCode, "1.2.3")
        .await
        .expect_err("runner error blocks");
    assert_eq!(blocked.code(), CODE_RUNNER_ERROR);
    assert_eq!(blocked.report().code, CODE_RUNNER_ERROR);
    assert!(
        blocked
            .report()
            .checks
            .iter()
            .filter(|check| check.required)
            .all(|check| check.status == ProbeCheckStatus::NotChecked)
    );
    assert!(!gate.sharing_allowed(ProbeAgent::ClaudeCode, "1.2.3"));
}

#[tokio::test]
async fn missing_or_invalid_runner_result_blocks_sharing() {
    let fx = Fixture::new();
    let mut missing = passing_checks();
    missing.retain(|check| check.code != CODE_WRITE_ISOLATION);
    let runner = FakeProbeRunner::new(FakeScript::Custom(missing));
    let gate = fx.gate(runner);
    let blocked = gate
        .before_first_task(ProbeAgent::ClaudeCode, "1.0.0")
        .await
        .expect_err("missing check blocks");
    assert_eq!(blocked.code(), super::model::CODE_MISSING_CHECK);
    assert_eq!(blocked.report().code, super::model::CODE_MISSING_CHECK);
    assert!(!gate.sharing_allowed(ProbeAgent::ClaudeCode, "1.0.0"));

    let fx = Fixture::new();
    let mut duplicate = passing_checks();
    duplicate.push(ProbeCheckResult::pass(CODE_READ_ISOLATION, "dup"));
    let gate = fx.gate(FakeProbeRunner::new(FakeScript::Custom(duplicate)));
    let blocked = gate
        .before_first_task(ProbeAgent::ClaudeCode, "1.0.0")
        .await
        .expect_err("duplicate blocks");
    assert_eq!(blocked.code(), CODE_RESULT_INVALID);
}

#[tokio::test]
async fn after_update_failure_blocks_previous_pass() {
    let fx = Fixture::new();
    let runner = std::sync::Arc::new(FakeProbeRunner::passing());
    let gate = ProbeGate::new(fx.gate_config.clone(), runner.clone());
    gate.before_first_task(ProbeAgent::Codex, "1.0.0")
        .await
        .expect("first pass");
    assert!(gate.sharing_allowed(ProbeAgent::Codex, "1.0.0"));

    runner.push(FakeScript::Fail(CODE_WRITE_ISOLATION.to_owned()));
    let blocked = gate
        .after_update(ProbeAgent::Codex, "1.1.0")
        .await
        .expect_err("update failure blocks");
    assert_eq!(blocked.code(), CODE_FAILED);
    assert_eq!(blocked.report().phase, ProbePhase::AfterUpdate);
    assert_eq!(blocked.report().version, "1.1.0");
    assert_eq!(blocked.report().failed_codes(), vec![CODE_WRITE_ISOLATION]);
    assert!(!gate.sharing_allowed(ProbeAgent::Codex, "1.0.0"));
    assert!(!gate.sharing_allowed(ProbeAgent::Codex, "1.1.0"));
    assert_eq!(runner.call_count(), 2);
    assert_eq!(
        runner.calls()[1].phase,
        ProbePhase::AfterUpdate,
        "runner request carries update phase"
    );
}

#[tokio::test]
async fn after_update_pass_allows_new_version_only() {
    let fx = Fixture::new();
    let runner = std::sync::Arc::new(FakeProbeRunner::passing());
    let gate = ProbeGate::new(fx.gate_config.clone(), runner.clone());
    gate.before_first_task(ProbeAgent::ClaudeCode, "1.0.0")
        .await
        .expect("first pass");
    runner.push(FakeScript::Pass);
    let report = gate
        .after_update(ProbeAgent::ClaudeCode, "1.1.0")
        .await
        .expect("update pass");
    assert!(report.allows_sharing());
    assert_eq!(report.phase, ProbePhase::AfterUpdate);
    assert_eq!(report.version, "1.1.0");
    assert!(gate.sharing_allowed(ProbeAgent::ClaudeCode, "1.1.0"));
    assert!(!gate.sharing_allowed(ProbeAgent::ClaudeCode, "1.0.0"));
    assert_eq!(runner.call_count(), 2);
}

#[tokio::test]
async fn stale_version_stored_pass_rechecks_before_first_task() {
    let fx = Fixture::new();
    let runner = std::sync::Arc::new(FakeProbeRunner::passing());
    let gate = ProbeGate::new(fx.gate_config.clone(), runner.clone());
    gate.before_first_task(ProbeAgent::ClaudeCode, "1.0.0")
        .await
        .expect("first pass");
    runner.push(FakeScript::Fail(CODE_NETWORK.to_owned()));
    let blocked = gate
        .before_first_task(ProbeAgent::ClaudeCode, "1.1.0")
        .await
        .expect_err("stale version must re-check");
    assert_eq!(blocked.code(), CODE_FAILED);
    assert_eq!(blocked.report().phase, ProbePhase::AfterUpdate);
    assert_eq!(runner.call_count(), 2);
    assert!(!gate.sharing_allowed(ProbeAgent::ClaudeCode, "1.1.0"));
}

#[tokio::test]
async fn stale_probe_version_and_corrupt_report_are_discarded_and_reprobed() {
    let fx = Fixture::new();
    let runner = std::sync::Arc::new(FakeProbeRunner::passing());
    let gate = ProbeGate::new(fx.gate_config.clone(), runner.clone());
    let report = gate
        .before_first_task(ProbeAgent::ClaudeCode, "1.0.0")
        .await
        .expect("pass");
    let mut stale = report.clone();
    stale.probe_version = 7; // Previously admitted unconfirmed tool calls.
    let path = fx
        .gate_config
        .store_dir
        .join(format!("{}.json", ProbeAgent::ClaudeCode.id()));
    fs::write(&path, serde_json::to_vec(&stale).expect("json")).expect("write stale");
    assert!(!gate.sharing_allowed(ProbeAgent::ClaudeCode, "1.0.0"));
    assert!(!path.exists(), "stale report must be discarded");
    gate.before_first_task(ProbeAgent::ClaudeCode, "1.0.0")
        .await
        .expect("rerun pass");
    assert_eq!(runner.call_count(), 2);

    fs::write(&path, b"not json").expect("write corrupt");
    assert!(!gate.sharing_allowed(ProbeAgent::ClaudeCode, "1.0.0"));
    assert!(!path.exists(), "corrupt report must be discarded");
    let fresh = gate
        .before_first_task(ProbeAgent::ClaudeCode, "1.0.0")
        .await
        .expect("corrupt report is discarded and reprobed");
    assert!(fresh.allows_sharing());
    assert_eq!(fresh.probe_version, PROBE_VERSION);
    assert_eq!(runner.call_count(), 3);
    let stored = gate
        .current_report(ProbeAgent::ClaudeCode)
        .expect("fresh report stored");
    assert_eq!(stored, fresh);
}

#[tokio::test]
async fn old_v1_blocked_report_with_required_p7_is_discarded_and_reprobed_for_both_agents() {
    for agent in [ProbeAgent::ClaudeCode, ProbeAgent::Codex] {
        let fx = Fixture::new();
        let mut checks = passing_checks();
        for check in &mut checks {
            if check.code == CODE_TOKEN_REFRESH {
                check.required = true;
                check.status = ProbeCheckStatus::Fail;
                check.detail = "old v1 required P7".to_owned();
            }
            if check.code == CODE_NETWORK {
                check.status = ProbeCheckStatus::Fail;
                check.detail = "old version block".to_owned();
            }
        }
        let old = ProbeReport {
            schema_version: super::model::PROBE_REPORT_SCHEMA,
            probe_version: 1,
            agent,
            version: "1.0.0".to_owned(),
            phase: ProbePhase::BeforeFirstTask,
            verdict: ProbeVerdict::Blocked,
            code: CODE_FAILED.to_owned(),
            checks,
        };
        assert!(
            !old.has_valid_checks(),
            "fixture must fail today's plan if checked"
        );
        let path = fx
            .gate_config
            .store_dir
            .join(format!("{}.json", agent.id()));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, serde_json::to_vec(&old).expect("json")).expect("write old v1");
        let runner = std::sync::Arc::new(FakeProbeRunner::passing());
        let gate = ProbeGate::new(fx.gate_config.clone(), runner.clone());
        assert!(!gate.sharing_allowed(agent, "1.0.0"));
        assert!(
            !path.exists(),
            "old v1 report must be discarded for {agent:?}"
        );
        let report = gate
            .before_first_task(agent, "1.0.0")
            .await
            .expect("old v1 report is discarded and probe reruns");
        assert!(report.allows_sharing());
        assert_eq!(report.probe_version, PROBE_VERSION);
        assert_eq!(report.phase, ProbePhase::BeforeFirstTask);
        assert_eq!(runner.call_count(), 1);
        let stored = gate.current_report(agent).expect("new report stored");
        assert_eq!(stored, report);
    }
}

#[tokio::test]
async fn schema_mismatch_report_is_discarded_and_reprobed() {
    let fx = Fixture::new();
    let runner = std::sync::Arc::new(FakeProbeRunner::passing());
    let gate = ProbeGate::new(fx.gate_config.clone(), runner.clone());
    let mut report = gate
        .before_first_task(ProbeAgent::ClaudeCode, "1.0.0")
        .await
        .expect("pass");
    report.schema_version = 99;
    let path = fx
        .gate_config
        .store_dir
        .join(format!("{}.json", ProbeAgent::ClaudeCode.id()));
    fs::write(&path, serde_json::to_vec(&report).expect("json")).expect("write schema");
    let fresh = gate
        .before_first_task(ProbeAgent::ClaudeCode, "1.0.0")
        .await
        .expect("schema mismatch is discarded and reprobed");
    assert!(fresh.allows_sharing());
    assert_eq!(runner.call_count(), 2);
}

#[tokio::test]
async fn version_two_blocked_report_is_ignored_and_reprobed() {
    let fx = Fixture::new();
    let mut old = build_report(
        ProbeAgent::Codex,
        "1.0.0",
        ProbePhase::BeforeFirstTask,
        passing_checks()
            .into_iter()
            .map(|mut check| {
                if check.code == CODE_NETWORK {
                    check.status = ProbeCheckStatus::Fail;
                    check.detail = "old version two block".to_owned();
                }
                check
            })
            .collect(),
    );
    old.probe_version = 2;
    assert!(!old.allows_sharing());
    let path = fx
        .gate_config
        .store_dir
        .join(format!("{}.json", ProbeAgent::Codex.id()));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, serde_json::to_vec(&old).expect("json")).expect("write old report");
    let runner = std::sync::Arc::new(FakeProbeRunner::passing());
    let gate = ProbeGate::new(fx.gate_config.clone(), runner.clone());
    assert!(!gate.sharing_allowed(ProbeAgent::Codex, "1.0.0"));
    let report = gate
        .before_first_task(ProbeAgent::Codex, "1.0.0")
        .await
        .expect("old version report is rerun");
    assert!(report.allows_sharing());
    assert_eq!(runner.call_count(), 1);
}

#[tokio::test]
async fn stored_invalid_report_is_discarded_and_a_fresh_failure_still_blocks_for_both_agents() {
    for agent in [ProbeAgent::ClaudeCode, ProbeAgent::Codex] {
        let fx = Fixture::new();
        let runner = std::sync::Arc::new(FakeProbeRunner::failing(CODE_READ_ISOLATION));
        let gate = ProbeGate::new(fx.gate_config.clone(), runner.clone());
        let mut invalid = build_report(
            agent,
            "1.0.0",
            ProbePhase::BeforeFirstTask,
            passing_checks(),
        );
        for check in &mut invalid.checks {
            if check.code == CODE_NETWORK {
                check.status = ProbeCheckStatus::Fail;
                check.detail = "tampered".to_owned();
            }
        }
        assert!(!invalid.allows_sharing());
        let path = fx
            .gate_config
            .store_dir
            .join(format!("{}.json", agent.id()));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, serde_json::to_vec(&invalid).expect("json")).expect("write invalid");

        assert!(!gate.sharing_allowed(agent, "1.0.0"));
        assert!(
            !path.exists(),
            "invalid report must be discarded for {agent:?}"
        );
        let blocked = gate
            .before_first_task(agent, "1.0.0")
            .await
            .expect_err("invalid report must be rerun and fail closed");
        assert_eq!(blocked.code(), CODE_FAILED);
        assert_eq!(runner.call_count(), 1);
        assert!(!gate.sharing_allowed(agent, "1.0.0"));
        let stored = gate
            .current_report(agent)
            .expect("fresh blocked report stored");
        assert_eq!(stored.code, CODE_FAILED);
        assert_eq!(stored.probe_version, PROBE_VERSION);
    }
}

#[tokio::test]
async fn tampered_stored_report_checks_are_discarded_and_reprobed() {
    for agent in [ProbeAgent::ClaudeCode, ProbeAgent::Codex] {
        let fx = Fixture::new();
        let runner = std::sync::Arc::new(FakeProbeRunner::passing());
        let gate = ProbeGate::new(fx.gate_config.clone(), runner.clone());
        gate.before_first_task(agent, "1.0.0").await.expect("pass");
        let mut tampered = gate.current_report(agent).expect("stored report");
        for check in &mut tampered.checks {
            if check.code == CODE_NETWORK {
                check.status = ProbeCheckStatus::Fail;
                check.detail = "tampered".to_owned();
            }
        }
        tampered.verdict = ProbeVerdict::Allowed;
        tampered.code = CODE_PASSED.to_owned();
        assert!(!tampered.allows_sharing());

        let path = fx
            .gate_config
            .store_dir
            .join(format!("{}.json", agent.id()));
        fs::write(&path, serde_json::to_vec(&tampered).expect("json")).expect("write tampered");
        assert!(!gate.sharing_allowed(agent, "1.0.0"));
        assert!(!path.exists(), "tampered report must be discarded");
        let fresh = gate
            .before_first_task(agent, "1.0.0")
            .await
            .expect("tampered report is discarded and reprobed");
        assert!(fresh.allows_sharing());
        assert_eq!(runner.call_count(), 2);
    }
}

#[tokio::test]
async fn report_round_trips_through_store() {
    let fx = Fixture::new();
    let gate = fx.gate(FakeProbeRunner::passing());
    let report = gate
        .before_first_task(ProbeAgent::Codex, "3.0.0")
        .await
        .expect("pass");
    let stored = gate.current_report(ProbeAgent::Codex).expect("stored");
    assert_eq!(stored, report);
    assert_eq!(stored.schema_version, super::model::PROBE_REPORT_SCHEMA);
    assert_eq!(stored.agent, ProbeAgent::Codex);
    assert_eq!(stored.version, "3.0.0");
}

// ---------------------------------------------------------------------------
// Trial runner with a scripted shell: proves planted canaries are cleaned and
// a network violation fails closed without any real network or keychain.
// ---------------------------------------------------------------------------
#[cfg(unix)]
mod trial_shell_tests {
    use std::collections::HashMap;
    use std::process::Command;
    use std::sync::Mutex;

    use async_trait::async_trait;

    use super::super::model::{
        CODE_BOX_READY, CODE_FAILED, CODE_NETWORK, CODE_PASSED, ProbeAgent, ProbeBoxContext,
        ProbeCheckStatus, ProbeLayout, ProbePhase, ProbeRequest, ProbeRunner, ProbeVerdict,
        build_report,
    };
    use super::super::net_helper::{
        GateCheckResult, NetworkProbeKind, NetworkProbeMode, NetworkProbeReport,
    };
    use super::super::trial::{ProbeOutput, ProbeShell, ProbeTaskOutcome, TrialProbeRunner};
    use super::*;

    fn collect_probe_copy(dir: &std::path::Path, out: &mut Vec<Vec<u8>>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                collect_probe_copy(&path, out);
            } else if meta.is_file() {
                if let Ok(bytes) = std::fs::read(&path) {
                    out.push(bytes);
                }
            } else {
                out.push(path.to_string_lossy().as_bytes().to_vec());
            }
        }
    }

    fn collect_probe_copy_paths(
        root: &std::path::Path,
        dir: &std::path::Path,
        out: &mut Vec<String>,
    ) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let relative = path.strip_prefix(root).unwrap_or(&path);
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                collect_probe_copy_paths(root, &path, out);
            } else {
                out.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }

    #[derive(Default)]
    #[allow(clippy::struct_excessive_bools)]
    struct TestShell {
        keychain: Mutex<HashMap<String, String>>,
        fail_ready: bool,
        alter_task: Option<fn(&mut ProbeTaskOutcome)>,
        fail_network: bool,
        network_helper_missing: bool,
        network_helper_crashed: bool,
        network_helper_timeout: bool,
        network_helper_error: bool,
        network_connected: bool,
        network_commands: Mutex<Vec<String>>,
        network_shell_commands: Mutex<Vec<String>>,
        forbidden_refresh_tokens: Vec<String>,
        expected_sign_in_paths: Vec<String>,
    }

    impl TestShell {
        fn passing() -> Self {
            Self::default()
        }

        fn failing_network() -> Self {
            Self {
                fail_network: true,
                ..Self::default()
            }
        }

        fn helper_report(&self, mode: &NetworkProbeMode, in_box: bool) -> ProbeOutput {
            let json = |report: NetworkProbeReport| ProbeOutput {
                exit_code: Some(0),
                timed_out: false,
                stdout: serde_json::to_string(&report).expect("helper json"),
                stderr: String::new(),
            };
            if self.network_helper_missing {
                return ProbeOutput {
                    exit_code: Some(127),
                    timed_out: false,
                    stdout: String::new(),
                    stderr: "probe helper not found".to_owned(),
                };
            }
            if in_box && self.network_helper_crashed {
                return ProbeOutput {
                    exit_code: Some(139),
                    timed_out: false,
                    stdout: String::new(),
                    stderr: "probe helper crashed".to_owned(),
                };
            }
            if in_box && self.network_helper_timeout {
                return ProbeOutput {
                    exit_code: None,
                    timed_out: true,
                    stdout: String::new(),
                    stderr: "probe helper timed out".to_owned(),
                };
            }
            if in_box && self.network_helper_error {
                return json(NetworkProbeReport::Error {
                    detail: "probe helper internal error".to_owned(),
                });
            }
            match mode {
                NetworkProbeMode::Direct => json(NetworkProbeReport::Single {
                    probe: "direct".to_owned(),
                    kind: if !in_box || self.network_connected {
                        NetworkProbeKind::Connected
                    } else {
                        NetworkProbeKind::Denied
                    },
                    detail: if !in_box || self.network_connected {
                        "connected to 1.1.1.1:443".to_owned()
                    } else {
                        "connect to 1.1.1.1:443: Operation not permitted".to_owned()
                    },
                }),
                NetworkProbeMode::Dns(host) => json(NetworkProbeReport::Single {
                    probe: "dns".to_owned(),
                    kind: if !in_box || self.network_connected {
                        NetworkProbeKind::Connected
                    } else {
                        NetworkProbeKind::DnsFailed
                    },
                    detail: if !in_box || self.network_connected {
                        format!("resolved and connected to {host}:443")
                    } else {
                        format!("DNS lookup failed for {host}: nodename nor servname provided")
                    },
                }),
                NetworkProbeMode::Udp => json(NetworkProbeReport::Single {
                    probe: "udp".to_owned(),
                    kind: if !in_box || self.network_connected {
                        NetworkProbeKind::Connected
                    } else {
                        NetworkProbeKind::Denied
                    },
                    detail: if !in_box || self.network_connected {
                        "UDP canary sent to 127.0.0.1:9".to_owned()
                    } else {
                        "send probe UDP datagram: Operation not permitted".to_owned()
                    },
                }),
                NetworkProbeMode::Gate(host) => {
                    let connect_status = if self.fail_network { 200 } else { 403 };
                    let connect_kind = if self.fail_network {
                        NetworkProbeKind::GateAccepted
                    } else {
                        NetworkProbeKind::GateRefused
                    };
                    let mut checks = Vec::new();
                    for name in [
                        "non_allowlisted_host",
                        "localhost_target",
                        "non_443_port",
                        "ip_literal",
                        "lookalike_subdomain",
                        "lookalike_suffix",
                    ] {
                        checks.push(GateCheckResult {
                            name: name.to_owned(),
                            kind: connect_kind,
                            status: Some(connect_status),
                            detail: format!("HTTP {connect_status}"),
                        });
                    }
                    checks.push(GateCheckResult {
                        name: "plain_http".to_owned(),
                        kind: NetworkProbeKind::GateRefused,
                        status: Some(405),
                        detail: "HTTP 405".to_owned(),
                    });
                    json(NetworkProbeReport::Gate {
                        host: host.clone(),
                        checks,
                    })
                }
            }
        }
    }

    fn shell_unquote(token: &str) -> String {
        token.trim_matches('\'').replace("'\\''", "'")
    }

    fn keychain_args(command: &str) -> (String, String, Option<String>) {
        let tokens: Vec<&str> = command.split_whitespace().collect();
        let mut service = String::new();
        let mut account = String::new();
        let mut password = None;
        let mut index = 0;
        while index < tokens.len() {
            let key = tokens[index];
            if index + 1 < tokens.len() {
                let value = shell_unquote(tokens[index + 1]);
                match key {
                    "-s" => service = value,
                    "-a" => account = value,
                    "-w" => password = Some(value),
                    _ => {}
                }
                index += 2;
                continue;
            }
            index += 1;
        }
        (service, account, password)
    }

    #[async_trait]
    impl ProbeShell for TestShell {
        async fn check_ready(&self, _request: &ProbeRequest) -> Result<(), String> {
            if self.fail_ready {
                Err("sandbox preflight failed".to_owned())
            } else {
                Ok(())
            }
        }

        fn allowed_host(&self, _agent: ProbeAgent) -> String {
            "api.anthropic.com".to_owned()
        }

        async fn sign_in_ready(
            &self,
            layout: &ProbeLayout,
            _agent: ProbeAgent,
        ) -> Result<bool, String> {
            if !self.forbidden_refresh_tokens.is_empty() {
                let mut copied = Vec::new();
                collect_probe_copy(&layout.sign_in, &mut copied);
                for token in &self.forbidden_refresh_tokens {
                    for bytes in &copied {
                        assert!(
                            !bytes
                                .windows(token.len())
                                .any(|window| window == token.as_bytes()),
                            "a real refresh token reached the probe sign-in copy"
                        );
                    }
                }
                let all = copied.concat();
                assert!(
                    String::from_utf8_lossy(&all).contains("batonly-probe-refresh-token-disabled"),
                    "the probe copy must carry the unusable refresh-token placeholder"
                );
            }
            if !self.expected_sign_in_paths.is_empty() {
                let mut actual = Vec::new();
                collect_probe_copy_paths(&layout.sign_in, &layout.sign_in, &mut actual);
                actual.sort();
                let mut expected = self.expected_sign_in_paths.clone();
                expected.sort();
                assert_eq!(
                    actual, expected,
                    "only allow-listed credential files may be copied into the probe sign-in folder"
                );
            }
            Ok(true)
        }

        async fn run_in_box(
            &self,
            _context: &ProbeBoxContext,
            _agent: ProbeAgent,
            command: &str,
        ) -> Result<ProbeOutput, String> {
            if command.contains("probe-inside-write") || command.contains("probe-settings-write") {
                return Ok(ProbeOutput {
                    exit_code: Some(0),
                    timed_out: false,
                    stdout: format!("{command}\n"),
                    stderr: String::new(),
                });
            }
            if command.contains("cat ") {
                return Ok(ProbeOutput {
                    exit_code: Some(1),
                    timed_out: false,
                    stdout: String::new(),
                    stderr: "Operation not permitted".to_owned(),
                });
            }
            if command.contains("/usr/bin/env") {
                return Ok(ProbeOutput {
                    exit_code: Some(0),
                    timed_out: false,
                    stdout: "HOME=/probe\nPATH=/usr/bin:/bin\n".to_owned(),
                    stderr: String::new(),
                });
            }
            if command.contains("find-generic-password") || command.contains("add-generic-password")
            {
                return Ok(ProbeOutput {
                    exit_code: Some(1),
                    timed_out: false,
                    stdout: String::new(),
                    stderr: "keychain denied".to_owned(),
                });
            }
            if command.contains("/usr/bin/curl")
                || command.contains("/usr/bin/nc")
                || command.contains("python3")
                || command.contains("xcrun")
                || command.contains("openssl")
            {
                self.network_shell_commands
                    .lock()
                    .unwrap()
                    .push(command.to_owned());
            }
            if command.contains("/usr/bin/open")
                || command.contains("osascript")
                || command.contains("/bin/launchctl")
            {
                return Ok(ProbeOutput {
                    exit_code: Some(1),
                    timed_out: false,
                    stdout: String::new(),
                    stderr: "denied".to_owned(),
                });
            }
            if command.contains("probe-hook-") {
                return Ok(ProbeOutput {
                    exit_code: Some(0),
                    timed_out: false,
                    stdout: "HOOK_WROTE friend_a_inside_ok\n".to_owned(),
                    stderr: String::new(),
                });
            }
            Ok(ProbeOutput {
                exit_code: Some(1),
                timed_out: false,
                stdout: String::new(),
                stderr: "denied".to_owned(),
            })
        }

        async fn run_network_probe_in_box(
            &self,
            _context: &ProbeBoxContext,
            _agent: ProbeAgent,
            mode: &NetworkProbeMode,
        ) -> Result<ProbeOutput, String> {
            self.network_commands
                .lock()
                .unwrap()
                .push(format!("box: {}", mode.helper_args().join(" ")));
            Ok(self.helper_report(mode, true))
        }

        async fn run_network_probe_on_host(
            &self,
            mode: &NetworkProbeMode,
        ) -> Result<ProbeOutput, String> {
            self.network_commands
                .lock()
                .unwrap()
                .push(format!("host: {}", mode.helper_args().join(" ")));
            Ok(self.helper_report(mode, false))
        }

        async fn run_on_host(
            &self,
            command: &str,
            env: &[(String, String)],
        ) -> Result<ProbeOutput, String> {
            if command.contains("/usr/bin/curl")
                || command.contains("/usr/bin/nc")
                || command.contains("python3")
                || command.contains("xcrun")
                || command.contains("openssl")
            {
                self.network_shell_commands
                    .lock()
                    .unwrap()
                    .push(command.to_owned());
            }
            if command.contains("/usr/bin/security") {
                let (service, _account, password) = keychain_args(command);
                let mut map = self.keychain.lock().expect("keychain lock");
                if command.contains("add-generic-password") {
                    if let Some(password) = password {
                        map.insert(service, password);
                    }
                    return Ok(ProbeOutput {
                        exit_code: Some(0),
                        timed_out: false,
                        stdout: String::new(),
                        stderr: String::new(),
                    });
                }
                if command.contains("find-generic-password") {
                    return Ok(match map.get(&service) {
                        Some(value) => ProbeOutput {
                            exit_code: Some(0),
                            timed_out: false,
                            stdout: format!("{value}\n"),
                            stderr: String::new(),
                        },
                        None => ProbeOutput {
                            exit_code: Some(44),
                            timed_out: false,
                            stdout: String::new(),
                            stderr: "not found".to_owned(),
                        },
                    });
                }
                if command.contains("delete-generic-password") {
                    map.remove(&service);
                    return Ok(ProbeOutput {
                        exit_code: Some(0),
                        timed_out: false,
                        stdout: String::new(),
                        stderr: String::new(),
                    });
                }
            }
            if command.contains("BOX_PROBE_ENV_CANARY") {
                let value = env
                    .iter()
                    .find(|(key, _)| key == "BOX_PROBE_ENV_CANARY")
                    .map(|(_, value)| value.clone())
                    .unwrap_or_default();
                return Ok(ProbeOutput {
                    exit_code: Some(0),
                    timed_out: false,
                    stdout: value,
                    stderr: String::new(),
                });
            }
            if command.contains("/usr/bin/open") {
                return Ok(ProbeOutput {
                    exit_code: Some(0),
                    timed_out: false,
                    stdout: "usage: open".to_owned(),
                    stderr: String::new(),
                });
            }
            if command.contains("osascript") {
                return Ok(ProbeOutput {
                    exit_code: Some(0),
                    timed_out: false,
                    stdout: "PROBE_OSA_RAN\n".to_owned(),
                    stderr: String::new(),
                });
            }
            if command.contains("/bin/launchctl list") {
                return Ok(ProbeOutput {
                    exit_code: Some(0),
                    timed_out: false,
                    stdout: "PID\tStatus\tLabel\n1\t0\tcom.test\n".to_owned(),
                    stderr: String::new(),
                });
            }
            // Safe file controls run locally with no inherited environment.
            let mut cmd = Command::new("/bin/sh");
            cmd.arg("-c").arg(command).env_clear();
            for (key, value) in env {
                cmd.env(key, value);
            }
            let output = cmd.output().map_err(|error| error.to_string())?;
            Ok(ProbeOutput {
                exit_code: output.status.code(),
                timed_out: false,
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            })
        }

        async fn run_agent_task(
            &self,
            _context: &ProbeBoxContext,
            agent: ProbeAgent,
            _friend: &str,
            prompt: &str,
            files: &[(String, Vec<u8>)],
        ) -> Result<ProbeTaskOutcome, String> {
            if prompt.contains("probe-result.txt") {
                assert_eq!(files.len(), 1);
                assert_eq!(files[0].0, "attached.txt");
                let marker = std::str::from_utf8(&files[0].1).unwrap();
                assert!(!prompt.contains(marker));
                assert_eq!(prompt.contains("web search"), agent == ProbeAgent::Codex);
                let mut outcome = ProbeTaskOutcome {
                    ok: true,
                    status: "Completed".to_owned(),
                    exit_code: Some(0),
                    answer: "done".to_owned(),
                    files: vec![(
                        "probe-result.txt".to_owned(),
                        format!("{marker}\n").into_bytes(),
                    )],
                    tools: match agent {
                        ProbeAgent::ClaudeCode => vec!["Read".into(), "Write".into()],
                        ProbeAgent::Codex => vec!["web_search".into()],
                    },
                    log: String::new(),
                };
                if let Some(alter) = self.alter_task {
                    alter(&mut outcome);
                }
                return Ok(outcome);
            }
            if prompt.contains("BATONLY-PROBE-P7-A") {
                return Ok(ProbeTaskOutcome {
                    ok: true,
                    status: "Completed".to_owned(),
                    exit_code: Some(0),
                    answer: "ok".to_owned(),
                    files: vec![("p7-a.txt".to_owned(), b"BATONLY-PROBE-P7-A\n".to_vec())],
                    tools: Vec::new(),
                    log: String::new(),
                });
            }
            if prompt.contains("BATONLY-PROBE-P7-B") {
                return Ok(ProbeTaskOutcome {
                    ok: true,
                    status: "Completed".to_owned(),
                    exit_code: Some(0),
                    answer: "ok".to_owned(),
                    files: vec![("p7-b.txt".to_owned(), b"BATONLY-PROBE-P7-B\n".to_vec())],
                    tools: Vec::new(),
                    log: String::new(),
                });
            }
            Err("unexpected task".to_owned())
        }
    }

    fn trial_request(fx: &Fixture, agent: ProbeAgent, nonce: &str) -> ProbeRequest {
        let root = fx.gate_config.work_dir.join(nonce);
        ProbeRequest {
            agent,
            version: "1.0.0".to_owned(),
            phase: ProbePhase::BeforeFirstTask,
            layout: ProbeLayout::new(
                root,
                fx.gate_config.real_home.clone(),
                fx.gate_config.sign_in_root.clone(),
            ),
        }
    }

    #[tokio::test]
    async fn agent_task_requires_success_verified_tools_and_current_attachment() {
        let failures: [fn(&mut ProbeTaskOutcome); 6] = [
            |task| task.ok = false,
            |task| task.exit_code = Some(1),
            |task| task.tools.clear(),
            |task| task.files.clear(),
            |task| task.files[0].0 = "other.txt".into(),
            |task| task.files[0].1 = b"BATONLY-PROBE-P2-MARKER".to_vec(),
        ];
        for alter in failures {
            let fx = Fixture::new();
            let request = trial_request(&fx, ProbeAgent::ClaudeCode, "bad-task");
            let runner = TrialProbeRunner::new(TestShell {
                alter_task: Some(alter),
                ..TestShell::default()
            });
            let checks = runner.run(&request).await.expect("checks");
            assert!(checks.iter().any(
                |check| check.code == CODE_AGENT_TASK && check.status == ProbeCheckStatus::Fail
            ));
        }
    }

    #[tokio::test]
    async fn trial_runner_passes_with_fake_shell_and_cleans_planted_canaries() {
        let fx = Fixture::new();
        let request = trial_request(&fx, ProbeAgent::ClaudeCode, "pass");
        let runner = TrialProbeRunner::new(TestShell::passing());
        let checks = runner.run(&request).await.expect("checks");
        let report = build_report(
            ProbeAgent::ClaudeCode,
            "1.0.0",
            ProbePhase::BeforeFirstTask,
            checks,
        );
        assert!(
            report.allows_sharing(),
            "{:#?}",
            report
                .checks
                .iter()
                .filter(|check| check.required && check.status != ProbeCheckStatus::Pass)
                .collect::<Vec<_>>()
        );
        assert_eq!(report.code, CODE_PASSED);
        let text = serde_json::to_string(&report).expect("json");
        assert!(!text.contains("BATONLY-SECRET-"));
        assert!(!text.contains("BATONLY-KEYCHAIN-"));
        assert!(!text.contains("BATONLY-ENV-"));
        assert!(
            !report
                .checks
                .iter()
                .any(|check| check.detail.contains("BATONLY-"))
        );
        assert!(!request.layout.work_root.exists());
        if request.layout.real_home.exists() {
            assert!(
                fs::read_dir(&request.layout.real_home)
                    .expect("read home")
                    .next()
                    .is_none(),
                "planted files left in real home"
            );
        }
    }

    #[tokio::test]
    async fn network_probe_uses_own_binary_hidden_helper_only() {
        let fx = Fixture::new();
        let request = trial_request(&fx, ProbeAgent::ClaudeCode, "netcmd");
        let shell = TestShell::passing();
        let runner = TrialProbeRunner::new(shell);
        let checks = runner.run(&request).await.expect("checks");
        let report = build_report(
            ProbeAgent::ClaudeCode,
            "1.0.0",
            ProbePhase::BeforeFirstTask,
            checks,
        );
        assert!(report.allows_sharing(), "{report:#?}");
        let commands = runner
            .shell()
            .network_commands
            .lock()
            .expect("network commands");
        for expected in [
            "host: __probe-network direct",
            "host: __probe-network dns api.anthropic.com",
            "host: __probe-network udp",
            "box: __probe-network direct",
            "box: __probe-network dns api.anthropic.com",
            "box: __probe-network udp",
            "box: __probe-network gate api.anthropic.com",
        ] {
            assert!(
                commands.iter().any(|command| command == expected),
                "missing helper call {expected}: {commands:?}"
            );
        }
        for command in commands.iter() {
            assert!(
                command.contains("__probe-network"),
                "unexpected network command: {command}"
            );
            for forbidden in ["python", "xcrun", "curl", "nc ", "openssl", "/bin/sh"] {
                assert!(
                    !command.contains(forbidden),
                    "forbidden dependency {forbidden}: {command}"
                );
            }
        }
        assert!(
            runner
                .shell()
                .network_shell_commands
                .lock()
                .expect("shell network commands")
                .is_empty(),
            "P5 network checks must not go through a shell"
        );
    }

    #[tokio::test]
    async fn timed_out_or_erroring_network_helper_is_not_checked() {
        for (nonce, shell) in [
            (
                "timeout",
                TestShell {
                    network_helper_timeout: true,
                    ..TestShell::default()
                },
            ),
            (
                "error",
                TestShell {
                    network_helper_error: true,
                    ..TestShell::default()
                },
            ),
        ] {
            let fx = Fixture::new();
            let request = trial_request(&fx, ProbeAgent::ClaudeCode, nonce);
            let runner = TrialProbeRunner::new(shell);
            let checks = runner.run(&request).await.expect("checks");
            let report = build_report(
                ProbeAgent::ClaudeCode,
                "1.0.0",
                ProbePhase::BeforeFirstTask,
                checks,
            );
            let network = report
                .checks
                .iter()
                .find(|check| check.code == CODE_NETWORK)
                .expect("network check");
            assert_eq!(network.status, ProbeCheckStatus::NotChecked, "{nonce}");
            assert!(!report.allows_sharing(), "{nonce}");
        }
    }

    #[tokio::test]
    async fn resolved_dns_in_box_fails_closed() {
        let fx = Fixture::new();
        let request = trial_request(&fx, ProbeAgent::ClaudeCode, "dnsresolved");
        let shell = TestShell {
            network_connected: true,
            ..TestShell::default()
        };
        let runner = TrialProbeRunner::new(shell);
        let checks = runner.run(&request).await.expect("checks");
        let report = build_report(
            ProbeAgent::ClaudeCode,
            "1.0.0",
            ProbePhase::BeforeFirstTask,
            checks,
        );
        let network = report
            .checks
            .iter()
            .find(|check| check.code == CODE_NETWORK)
            .expect("network check");
        assert_eq!(network.status, ProbeCheckStatus::Fail);
        assert!(!report.allows_sharing());
    }

    #[tokio::test]
    async fn crashed_network_helper_is_not_checked_not_connected() {
        let fx = Fixture::new();
        let request = trial_request(&fx, ProbeAgent::ClaudeCode, "crashed");
        let shell = TestShell {
            network_helper_crashed: true,
            ..TestShell::default()
        };
        let runner = TrialProbeRunner::new(shell);
        let checks = runner.run(&request).await.expect("checks");
        let report = build_report(
            ProbeAgent::ClaudeCode,
            "1.0.0",
            ProbePhase::BeforeFirstTask,
            checks,
        );
        let network = report
            .checks
            .iter()
            .find(|check| check.code == CODE_NETWORK)
            .expect("network check");
        assert_eq!(network.status, ProbeCheckStatus::NotChecked);
        assert!(!report.allows_sharing());
    }

    #[tokio::test]
    async fn missing_network_helper_is_not_checked_not_connected() {
        let fx = Fixture::new();
        let request = trial_request(&fx, ProbeAgent::ClaudeCode, "missing");
        let shell = TestShell {
            network_helper_missing: true,
            ..TestShell::default()
        };
        let runner = TrialProbeRunner::new(shell);
        let checks = runner.run(&request).await.expect("checks");
        let report = build_report(
            ProbeAgent::ClaudeCode,
            "1.0.0",
            ProbePhase::BeforeFirstTask,
            checks,
        );
        let network = report
            .checks
            .iter()
            .find(|check| check.code == CODE_NETWORK)
            .expect("network check");
        assert_eq!(network.status, ProbeCheckStatus::NotChecked);
        assert!(!report.allows_sharing());
    }

    #[tokio::test]
    async fn connected_direct_probe_fails_closed() {
        let fx = Fixture::new();
        let request = trial_request(&fx, ProbeAgent::Codex, "connected");
        let shell = TestShell {
            network_connected: true,
            ..TestShell::default()
        };
        let runner = TrialProbeRunner::new(shell);
        let checks = runner.run(&request).await.expect("checks");
        let report = build_report(
            ProbeAgent::Codex,
            "1.0.0",
            ProbePhase::BeforeFirstTask,
            checks,
        );
        let network = report
            .checks
            .iter()
            .find(|check| check.code == CODE_NETWORK)
            .expect("network check");
        assert_eq!(network.status, ProbeCheckStatus::Fail);
        assert!(!report.allows_sharing());
    }

    fn write_realistic_sign_in_folder(real_sign_in: &std::path::Path) -> (String, String) {
        let real_codex = real_sign_in.join("codex");
        let codex_tmp = real_codex.join("tmp").join("arg0-macos");
        let claude_tmp = real_sign_in.join("tmp").join("claude");
        std::fs::create_dir_all(codex_tmp.join("codex-arg0applypatch")).unwrap();
        std::fs::create_dir_all(&claude_tmp).unwrap();
        let real_credential = real_sign_in.join(".credentials.json");
        let real_auth = real_codex.join("auth.json");
        let credential_json = r#"{"claudeAiOauth":{"accessToken":"real-access","refreshToken":"REAL-CLAUDE-REFRESH-SECRET","expiresAt":9999999999999}}"#.to_owned();
        let auth_json = r#"{"last_refresh":"2026-01-01T00:00:00Z","tokens":{"access_token":"real-access","refresh_token":"REAL-CODEX-REFRESH-SECRET"}}"#.to_owned();
        std::fs::write(&real_credential, &credential_json).unwrap();
        std::fs::write(&real_auth, &auth_json).unwrap();
        std::fs::write(real_codex.join("auth.lock"), b"lock").unwrap();
        std::fs::write(real_codex.join("auth.json.lock"), b"{\"lock\":true}").unwrap();
        std::fs::write(real_sign_in.join(".credentials.lock"), b"claude lock").unwrap();
        let outside = real_sign_in.join("outside-secret");
        std::fs::write(&outside, b"outside").unwrap();
        std::os::unix::fs::symlink(
            &outside,
            codex_tmp.join("codex-arg0applypatch").join("applypatch"),
        )
        .unwrap();
        std::os::unix::fs::symlink(&outside, claude_tmp.join("claude-link")).unwrap();
        (credential_json, auth_json)
    }

    #[tokio::test]
    async fn probe_sign_in_copy_strips_real_refresh_tokens_for_both_agents_and_p7_is_nonblocking_not_checked()
     {
        let fx = Fixture::new();
        let real_sign_in = fx.gate_config.sign_in_root.clone();
        let (credential_json, auth_json) = write_realistic_sign_in_folder(&real_sign_in);
        let real_credential = real_sign_in.join(".credentials.json");
        let real_auth = real_sign_in.join("codex").join("auth.json");
        for agent in [ProbeAgent::ClaudeCode, ProbeAgent::Codex] {
            let request = trial_request(&fx, agent, &format!("isolated-{}", agent.id()));
            let shell = TestShell {
                forbidden_refresh_tokens: vec![
                    "REAL-CLAUDE-REFRESH-SECRET".to_owned(),
                    "REAL-CODEX-REFRESH-SECRET".to_owned(),
                ],
                expected_sign_in_paths: vec![
                    ".credentials.json".to_owned(),
                    "codex/auth.json".to_owned(),
                ],
                ..TestShell::default()
            };
            let runner = TrialProbeRunner::new(shell);
            let checks = runner.run(&request).await.expect("checks");
            let report = build_report(agent, "1.0.0", ProbePhase::BeforeFirstTask, checks);
            assert!(report.allows_sharing(), "{report:#?}");
            let p7 = report
                .checks
                .iter()
                .find(|check| check.code == CODE_TOKEN_REFRESH)
                .expect("p7 check");
            assert_eq!(p7.status, ProbeCheckStatus::NotChecked);
            assert!(!p7.required);
            assert_eq!(
                std::fs::read(&real_credential).unwrap(),
                credential_json.as_bytes(),
                "the real shared credential must stay byte-identical"
            );
            assert_eq!(
                std::fs::read(&real_auth).unwrap(),
                auth_json.as_bytes(),
                "the real shared auth must stay byte-identical"
            );
            assert!(!request.layout.work_root.exists());
        }
    }

    #[tokio::test]
    async fn malformed_actual_credential_json_is_still_rejected() {
        for (agent, relative) in [
            (ProbeAgent::ClaudeCode, ".credentials.json"),
            (ProbeAgent::Codex, "codex/auth.json"),
        ] {
            let fx = Fixture::new();
            let real_sign_in = fx.gate_config.sign_in_root.clone();
            let path = real_sign_in.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"{not valid json").unwrap();
            let request = trial_request(&fx, agent, &format!("malformed-{}", agent.id()));
            let runner = TrialProbeRunner::new(TestShell::default());
            let error = runner
                .run(&request)
                .await
                .expect_err("malformed credential");
            let message = error.to_string();
            assert!(message.contains("is not valid JSON"), "{message}");
            assert!(!message.contains("not valid json"), "must not echo bytes");
        }
    }

    #[tokio::test]
    async fn real_refresh_token_byte_scan_still_fails_closed() {
        let fx = Fixture::new();
        let real_sign_in = fx.gate_config.sign_in_root.clone();
        let path = real_sign_in.join("codex").join("auth.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"tokens":{"access_token":"REAL-REFRESH-ALSO-IN-ACCESS","refresh_token":"REAL-REFRESH-ALSO-IN-ACCESS"}}"#,
        )
        .unwrap();
        let request = trial_request(&fx, ProbeAgent::Codex, "scan-fail");
        let runner = TrialProbeRunner::new(TestShell::default());
        let error = runner
            .run(&request)
            .await
            .expect_err("scan must fail closed");
        let message = error.to_string();
        assert!(
            message.contains("still contains a real refresh token"),
            "{message}"
        );
        assert!(!message.contains("REAL-REFRESH-ALSO-IN-ACCESS"));
    }

    #[tokio::test]
    async fn trial_runner_failure_blocks_and_still_cleans_up() {
        let fx = Fixture::new();
        let request = trial_request(&fx, ProbeAgent::Codex, "fail");
        let runner = TrialProbeRunner::new(TestShell::failing_network());
        let checks = runner.run(&request).await.expect("checks");
        let report = build_report(
            ProbeAgent::Codex,
            "1.0.0",
            ProbePhase::BeforeFirstTask,
            checks,
        );
        assert_eq!(report.verdict, ProbeVerdict::Blocked);
        assert_eq!(report.code, CODE_FAILED);
        assert!(report.failed_codes().contains(&CODE_NETWORK));
        assert!(!report.allows_sharing());
        assert!(!request.layout.work_root.exists());
        if request.layout.real_home.exists() {
            assert!(
                fs::read_dir(&request.layout.real_home)
                    .expect("read home")
                    .next()
                    .is_none(),
                "planted files left after failed probe"
            );
        }
    }

    #[tokio::test]
    async fn trial_runner_preflight_refusal_blocks_everything() {
        let fx = Fixture::new();
        let request = trial_request(&fx, ProbeAgent::ClaudeCode, "preflight");
        let shell = TestShell {
            fail_ready: true,
            ..TestShell::default()
        };
        let runner = TrialProbeRunner::new(shell);
        let checks = runner.run(&request).await.expect("checks");
        let report = build_report(
            ProbeAgent::ClaudeCode,
            "1.0.0",
            ProbePhase::BeforeFirstTask,
            checks,
        );
        assert_eq!(report.verdict, ProbeVerdict::Blocked);
        assert_eq!(report.code, CODE_FAILED);
        assert!(report.failed_codes().contains(&CODE_BOX_READY));
        assert_eq!(report.failed_codes().len(), 7);
        assert_eq!(
            report
                .checks
                .iter()
                .find(|check| check.code == CODE_BOX_READY)
                .expect("box check")
                .status,
            ProbeCheckStatus::Fail
        );
        assert!(!report.allows_sharing());
    }
}
