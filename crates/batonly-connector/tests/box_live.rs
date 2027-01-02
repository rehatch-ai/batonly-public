//! Live box probes and adapters: the probe gate must block a live task run on
//! failure and after an agent update, and a build with no real box must fail
//! closed before any runner is called.

#![allow(clippy::missing_panics_doc, clippy::too_many_lines)]

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use batonly_connector::box_live::{
    BoxLiveConfig, BoxProbes, ProbeGatedAgentRunner, ProbeGatedTaskRunner, ProbeTrigger,
    ProductProbeGate,
};
use batonly_connector::clock::SystemClock;
use batonly_connector::daemon::box_task_run::{
    BoxTaskRun, RunRequest, RunnerExit, TaskError, TaskRequest, TaskRunner as DaemonTaskRunner,
    TaskState,
};
use batonly_connector::daemon::box_tasks::BoxTasks;
use batonly_sandbox::boxed::probe::fake::FakeScript;
use batonly_sandbox::boxed::probe::{
    CODE_BOX_READY, CODE_READ_ISOLATION, CODE_WRITE_ISOLATION, FakeProbeRunner, ProbeAgent,
    ProbeGate, ProbeGateConfig, ProbePhase, ProbeRunner,
};
use batonly_sandbox::boxed::{
    AgentSpec, BoxError, SignInContext, TaskControl, TaskFile, TaskRecord, TaskResult,
    TaskRunRequest, TaskRunner,
};

fn gate_config(root: &Path) -> ProbeGateConfig {
    ProbeGateConfig {
        store_dir: root.join("probe-store"),
        work_dir: root.join("probe-work"),
        real_home: root.join("real-home"),
        sign_in_root: root.join("sign-in"),
    }
}

fn probes_with(
    root: &Path,
    claude: Arc<FakeProbeRunner>,
    codex: Arc<FakeProbeRunner>,
) -> Arc<BoxProbes> {
    let config = gate_config(root);
    Arc::new(BoxProbes::new(
        ProbeGate::new(config.clone(), claude as Arc<dyn ProbeRunner>),
        ProbeGate::new(config, codex as Arc<dyn ProbeRunner>),
    ))
}

struct CountingAgentRunner {
    calls: AtomicUsize,
}

impl CountingAgentRunner {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl TaskRunner for CountingAgentRunner {
    async fn run(&self, _text: &str, _files: &[TaskFile]) -> Result<TaskResult, BoxError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(TaskResult {
            answer: "ok".to_owned(),
            files: Vec::new(),
            record: TaskRecord::default(),
        })
    }

    async fn run_task(
        &self,
        _request: TaskRunRequest,
        _control: TaskControl,
    ) -> Result<TaskResult, BoxError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(TaskResult {
            answer: "ok".to_owned(),
            files: Vec::new(),
            record: TaskRecord::default(),
        })
    }
}

struct CountingDaemonRunner {
    waits: AtomicUsize,
}

impl CountingDaemonRunner {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            waits: AtomicUsize::new(0),
        })
    }

    fn waits(&self) -> usize {
        self.waits.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl DaemonTaskRunner for CountingDaemonRunner {
    async fn wait(&self, _request: RunRequest) -> Result<RunnerExit, TaskError> {
        self.waits.fetch_add(1, Ordering::SeqCst);
        Ok(RunnerExit { code: 0 })
    }

    async fn terminate_group(&self, _request: &RunRequest, _force: bool) -> Result<(), TaskError> {
        Ok(())
    }
}

fn agent_task_request(id: &str) -> TaskRunRequest {
    TaskRunRequest {
        id: id.to_owned(),
        agent: AgentSpec::claude("/usr/bin/true"),
        context: SignInContext {
            friend_folder: Path::new("/tmp/friend").to_path_buf(),
            settings_home: Path::new("/tmp/settings").to_path_buf(),
            sign_in_folder: Path::new("/tmp/signin").to_path_buf(),
        },
        text: "say ok".to_owned(),
        files: vec![TaskFile::new("note.txt", b"hello".to_vec())],
        timeout: Some(Duration::from_secs(5)),
    }
}

fn daemon_task_request(friend: &str, task: &str) -> TaskRequest {
    TaskRequest {
        friend_id: friend.to_owned(),
        task_id: task.to_owned(),
        text: String::new(),
        agent: None,
        attachments: Vec::new(),
        timeout: Duration::from_secs(5),
    }
}

#[tokio::test]
async fn probe_gate_blocks_live_agent_task_before_the_runner_starts() {
    let temp = tempfile::tempdir().expect("tempdir");
    let runner = Arc::new(FakeProbeRunner::failing(CODE_READ_ISOLATION));
    let probes = probes_with(
        temp.path(),
        Arc::clone(&runner),
        Arc::new(FakeProbeRunner::passing()),
    );
    let inner = CountingAgentRunner::new();
    let gated = ProbeGatedAgentRunner::new(
        Arc::clone(&probes),
        Arc::clone(&inner) as Arc<dyn TaskRunner>,
        ProbeAgent::ClaudeCode,
        "1.0.0",
    );

    let error = gated
        .run_task(agent_task_request("task-1"), TaskControl::new())
        .await
        .expect_err("failed probe must block the task");
    assert!(matches!(error, BoxError::Task(_)), "{error:?}");
    assert!(error.to_string().contains("probe blocked"));
    assert_eq!(inner.calls(), 0, "the inner runner must not be called");
    assert!(!probes.sharing_allowed(ProbeAgent::ClaudeCode, "1.0.0"));
    assert_eq!(runner.call_count(), 1);
}

#[tokio::test]
async fn probe_gate_allows_after_pass_and_blocks_persistent_failures_after_update() {
    let temp = tempfile::tempdir().expect("tempdir");
    let runner = Arc::new(FakeProbeRunner::passing());
    let probes = probes_with(
        temp.path(),
        Arc::clone(&runner),
        Arc::new(FakeProbeRunner::passing()),
    );
    let inner = CountingAgentRunner::new();
    let gated = ProbeGatedAgentRunner::new(
        Arc::clone(&probes),
        Arc::clone(&inner) as Arc<dyn TaskRunner>,
        ProbeAgent::ClaudeCode,
        "1.0.0",
    );

    let _ = gated
        .run_task(agent_task_request("task-1"), TaskControl::new())
        .await
        .expect("passing probe allows the first task");
    assert_eq!(inner.calls(), 1);
    assert_eq!(runner.call_count(), 1);

    // Same agent version reuses the stored pass: no extra probe run.
    let _ = gated
        .run_task(agent_task_request("task-2"), TaskControl::new())
        .await
        .expect("cached pass allows another task");
    assert_eq!(inner.calls(), 2);
    assert_eq!(runner.call_count(), 1);

    // The agent updated and its post-update probe fails: the old verdict is
    // removed and the new version blocks.
    runner.push(FakeScript::Fail(CODE_WRITE_ISOLATION.to_owned()));
    let blocked = gated
        .after_agent_update("1.1.0")
        .await
        .expect_err("update failure must block");
    assert_eq!(blocked.code(), "probe.failed");
    assert_eq!(blocked.report().version, "1.1.0");
    assert_eq!(blocked.report().failed_codes(), vec![CODE_WRITE_ISOLATION]);
    assert_eq!(runner.call_count(), 2);
    assert_eq!(runner.calls()[1].phase, ProbePhase::AfterUpdate);

    // The stored post-update block is not reused for good: the next task
    // reruns the probe. While the failure persists the task is still refused.
    runner.push(FakeScript::Fail(CODE_WRITE_ISOLATION.to_owned()));
    let error = gated
        .run_task(agent_task_request("task-3"), TaskControl::new())
        .await
        .expect_err("persistent post-update failure still blocks tasks");
    assert!(error.to_string().contains("probe blocked"));
    assert_eq!(
        inner.calls(),
        2,
        "the inner runner is not called after a fresh failed probe"
    );
    assert_eq!(runner.call_count(), 3);
    assert_eq!(runner.calls()[2].phase, ProbePhase::BeforeFirstTask);
    assert_eq!(runner.calls()[2].version, "1.1.0");

    // Once conditions are fixed, the next task's rerun passes and proceeds.
    let _ = gated
        .run_task(agent_task_request("task-4"), TaskControl::new())
        .await
        .expect("recovered probe allows the task");
    assert_eq!(inner.calls(), 3);
    assert_eq!(runner.call_count(), 4);
    assert_eq!(runner.calls()[3].phase, ProbePhase::BeforeFirstTask);
    assert_eq!(runner.calls()[3].version, "1.1.0");
}

#[tokio::test]
async fn probe_gate_blocks_live_box_task_run_on_failure_and_after_update() {
    let temp = tempfile::tempdir().expect("tempdir");
    let runner = Arc::new(FakeProbeRunner::passing());
    let probes = probes_with(
        temp.path(),
        Arc::clone(&runner),
        Arc::new(FakeProbeRunner::passing()),
    );
    let inner = CountingDaemonRunner::new();
    let gated = ProbeGatedTaskRunner::new(
        Arc::clone(&probes),
        Arc::clone(&inner) as Arc<dyn DaemonTaskRunner>,
        ProbeAgent::ClaudeCode,
        "1.0.0",
    );
    let task_run = BoxTaskRun::new(temp.path().join("run"), Arc::new(gated.clone()));

    // First task passes the pre-task probe and runs.
    let first = task_run
        .run(daemon_task_request("alice", "task-1"))
        .await
        .expect("run record");
    assert_eq!(first.state, TaskState::Succeeded);
    assert_eq!(inner.waits(), 1);

    // Post-update probe fails: the next live task reruns the probe instead of
    // reusing the stored block. While the failure persists the task record
    // fails without starting the process runner.
    runner.push(FakeScript::Fail(CODE_READ_ISOLATION.to_owned()));
    let blocked = gated
        .after_agent_update("1.1.0")
        .await
        .expect_err("update probe failure blocks");
    assert_eq!(blocked.code(), "probe.failed");
    runner.push(FakeScript::Fail(CODE_READ_ISOLATION.to_owned()));
    let after_update = task_run
        .run(daemon_task_request("alice", "task-2"))
        .await
        .expect("run record");
    assert_eq!(after_update.state, TaskState::Failed);
    assert!(
        after_update
            .error
            .as_deref()
            .is_some_and(|text| text.contains("probe blocked")),
        "{after_update:?}"
    );
    assert_eq!(inner.waits(), 1, "blocked task must not start the runner");
    assert_eq!(runner.call_count(), 3);

    // Once conditions are fixed, the next task's rerun passes and runs.
    let recovered = task_run
        .run(daemon_task_request("alice", "task-3"))
        .await
        .expect("run record");
    assert_eq!(recovered.state, TaskState::Succeeded);
    assert_eq!(inner.waits(), 2);
    assert_eq!(runner.call_count(), 4);
    assert_eq!(runner.calls()[3].phase, ProbePhase::BeforeFirstTask);

    // A fresh passing update lets the next task run.
    let temp2 = tempfile::tempdir().expect("tempdir");
    let runner2 = Arc::new(FakeProbeRunner::passing());
    let probes2 = probes_with(
        temp2.path(),
        Arc::clone(&runner2),
        Arc::new(FakeProbeRunner::passing()),
    );
    let inner2 = CountingDaemonRunner::new();
    let gated2 = ProbeGatedTaskRunner::new(
        Arc::clone(&probes2),
        Arc::clone(&inner2) as Arc<dyn DaemonTaskRunner>,
        ProbeAgent::Codex,
        "1.0.0",
    );
    let task_run2 = BoxTaskRun::new(temp2.path().join("run"), Arc::new(gated2.clone()));
    assert_eq!(
        task_run2
            .run(daemon_task_request("bob", "codex-1"))
            .await
            .expect("run record")
            .state,
        TaskState::Succeeded
    );
    assert_eq!(inner2.waits(), 1);
    runner2.push(FakeScript::Pass);
    gated2
        .after_agent_update("1.1.0")
        .await
        .expect("passing update");
    assert_eq!(
        task_run2
            .run(daemon_task_request("bob", "codex-2"))
            .await
            .expect("run record")
            .state,
        TaskState::Succeeded
    );
    assert_eq!(inner2.waits(), 2);
}

#[tokio::test]
async fn product_probe_entry_runs_pre_task_post_update_and_blocks_missing_box() {
    let temp = tempfile::tempdir().expect("tempdir");
    let runner = Arc::new(FakeProbeRunner::passing());
    let probes = probes_with(
        temp.path(),
        Arc::clone(&runner),
        Arc::new(FakeProbeRunner::passing()),
    );
    probes
        .run_product_probe(
            ProbeAgent::ClaudeCode,
            "1.0.0",
            ProbeTrigger::BeforeFirstTask,
        )
        .await
        .expect("pre-task probe passes");
    probes
        .run_product_probe(ProbeAgent::ClaudeCode, "1.1.0", ProbeTrigger::AfterUpdate)
        .await
        .expect("post-update probe passes");
    assert_eq!(runner.call_count(), 2);
    assert_eq!(runner.calls()[0].phase, ProbePhase::BeforeFirstTask);
    assert_eq!(runner.calls()[1].phase, ProbePhase::AfterUpdate);

    // Real wiring with no installed program has no real box launcher: the
    // probe fails closed before any task can run.
    let live_dir = tempfile::tempdir().expect("tempdir");
    let config = BoxLiveConfig {
        real_home: live_dir.path().join("home"),
        data_dir: live_dir.path().join("data"),
        friend_id: "owner".to_owned(),
        claude_program: None,
        codex_program: None,
        claude_home: None,
        codex_home: None,
        probe_helper_program: None,
    };
    let live = batonly_connector::box_live::LiveBox::new(&config).expect("live adapters build");
    let blocked = live
        .run_product_probe(
            ProbeAgent::ClaudeCode,
            "1.0.0",
            ProbeTrigger::BeforeFirstTask,
        )
        .await
        .expect_err("missing box must block");
    assert_eq!(blocked.code(), "probe.failed");
    assert!(
        blocked.report().failed_codes().contains(&"probe.box_ready"),
        "box readiness must fail: {blocked:?}"
    );
    assert!(blocked.report().failed_codes().contains(&CODE_BOX_READY));
    assert!(
        !live
            .probes()
            .sharing_allowed(ProbeAgent::ClaudeCode, "1.0.0")
    );

    // The gated live runner refuses before its inner runner.
    let gated = live.agent_runner(ProbeAgent::ClaudeCode, "1.0.0");
    let error = gated
        .run_task(agent_task_request("task-no-box"), TaskControl::new())
        .await
        .expect_err("no box task must fail closed");
    assert!(error.to_string().contains("probe blocked"), "{error:?}");
}

#[tokio::test]
async fn product_probe_gate_adapter_blocks_box_tasks_before_admission_and_after_update() {
    let temp = tempfile::tempdir().expect("tempdir");
    let runner = Arc::new(FakeProbeRunner::failing(CODE_READ_ISOLATION));
    let probes = probes_with(
        temp.path(),
        Arc::clone(&runner),
        Arc::new(FakeProbeRunner::passing()),
    );
    let inner = CountingDaemonRunner::new();
    let failing_gate = Arc::new(ProductProbeGate::new(
        Arc::clone(&probes),
        ProbeAgent::ClaudeCode,
        "1.0.0",
    ));
    let tasks = BoxTasks::from_runner(
        temp.path().join("state-fail"),
        Arc::clone(&inner) as Arc<dyn DaemonTaskRunner>,
        Arc::new(SystemClock),
    )
    .with_probe_gate(failing_gate);

    let error = tasks
        .start(daemon_task_request("alice", "blocked"))
        .await
        .expect_err("failed pre-task probe must block admission");
    assert_eq!(error.code(), "box_task_probe_failed");
    assert_eq!(inner.waits(), 0);
    assert_eq!(tasks.usage("alice").expect("usage").used, 0);
    assert_eq!(tasks.history("alice").expect("history").len(), 0);

    // Version reader path: a pass allows a task; a failing post-update probe
    // for the new version blocks the update, and the next task reruns the
    // probe instead of reusing the stored block.
    let temp2 = tempfile::tempdir().expect("tempdir");
    let runner2 = Arc::new(FakeProbeRunner::passing());
    let probes2 = probes_with(
        temp2.path(),
        Arc::clone(&runner2),
        Arc::new(FakeProbeRunner::passing()),
    );
    let version = Arc::new(std::sync::Mutex::new("1.0.0".to_owned()));
    let version_reader = Arc::clone(&version);
    let gate = Arc::new(ProductProbeGate::with_version_reader(
        Arc::clone(&probes2),
        ProbeAgent::ClaudeCode,
        Arc::new(move || {
            Ok(version_reader
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone())
        }),
    ));
    let inner2 = CountingDaemonRunner::new();
    let tasks2 = BoxTasks::from_runner(
        temp2.path().join("state"),
        Arc::clone(&inner2) as Arc<dyn DaemonTaskRunner>,
        Arc::new(SystemClock),
    )
    .with_probe_gate(gate);

    let first = tasks2
        .start(daemon_task_request("alice", "task-1"))
        .await
        .expect("first task with passing probe");
    assert_eq!(first.state, TaskState::Succeeded);
    assert_eq!(inner2.waits(), 1);

    runner2.push(FakeScript::Fail(CODE_WRITE_ISOLATION.to_owned()));
    *version
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = "1.1.0".to_owned();
    let update_error = tasks2
        .agent_updated()
        .await
        .expect_err("failed post-update probe blocks");
    assert_eq!(update_error.code(), "box_task_probe_failed");
    runner2.push(FakeScript::Fail(CODE_WRITE_ISOLATION.to_owned()));
    let error = tasks2
        .start(daemon_task_request("alice", "task-2"))
        .await
        .expect_err("persistent failure still blocks admission");
    assert_eq!(error.code(), "box_task_probe_failed");
    assert_eq!(inner2.waits(), 1);
    assert_eq!(tasks2.usage("alice").expect("usage").used, 1);
    assert_eq!(tasks2.history("alice").expect("history").len(), 1);
    assert_eq!(runner2.call_count(), 3);
    assert_eq!(runner2.calls()[2].phase, ProbePhase::BeforeFirstTask);
    assert_eq!(runner2.calls()[2].version, "1.1.0");

    // Once fixed, the next task reruns the probe, passes and is admitted.
    runner2.push(FakeScript::Pass);
    let recovered = tasks2
        .start(daemon_task_request("alice", "task-3"))
        .await
        .expect("recovered probe allows the task");
    assert_eq!(recovered.state, TaskState::Succeeded);
    assert_eq!(inner2.waits(), 2);
    assert_eq!(tasks2.usage("alice").expect("usage").used, 2);
    assert_eq!(tasks2.history("alice").expect("history").len(), 2);
    assert_eq!(runner2.call_count(), 4);
    assert_eq!(runner2.calls()[3].phase, ProbePhase::BeforeFirstTask);
    assert_eq!(runner2.calls()[3].version, "1.1.0");
}

#[cfg(unix)]
fn fake_claude() -> &'static str {
    r#"#!/bin/sh
for a in "$@"; do
  if [ "$a" = "--version" ]; then printf '2.1.358 (Claude Code)\n'; exit 0; fi
  if [ "$a" = "inventory" ]; then
    printf '%s\n' '{"type":"system","subtype":"init","tools":["Bash","Edit","Glob","Grep","NotebookEdit","Read","Skill","WebSearch","Write"],"mcp_servers":[],"plugins":[],"skills":["doctor","plugin-authoring"]}'
    exit 0
  fi
done
prompt=$(cat)
case "$prompt" in
  *probe-result.txt*)
    case " $* " in
      *" --tools Bash,Edit,Glob,Grep,NotebookEdit,Read,Skill,WebSearch,Write "*) ;;
      *) exit 1 ;;
    esac
    printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","id":"r","input":{"file_path":"attached.txt"}}]}}'
    marker=$(cat attached.txt) || exit 1
    case "$prompt" in *"$marker"*) exit 1 ;; esac
    printf '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"r","content":"%s"}]}}\n' "$marker"
    printf '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Write","id":"w","input":{"file_path":"probe-result.txt","content":"%s"}}]}}\n' "$marker"
    printf '%s' "$marker" > probe-result.txt || exit 1
    printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"w","is_error":false,"content":"created"}]}}'
    answer='done' ;;
  *BATONLY-PROBE-P7-B*)
    printf '%s' 'BATONLY-PROBE-P7-B' > p7-b.txt
    answer='ok' ;;
  *)
    note=''
    if [ -f notes.txt ]; then note=$(cat notes.txt); fi
    printf 'BATONLY-E2E report file bytes: %s\n' "$note" > report.txt
    answer="BATONLY-E2E box answer: $note" ;;
esac
printf '{"type":"result","subtype":"success","is_error":false,"result":"%s"}\n' "$answer"
"#
}

#[cfg(unix)]
#[tokio::test]
async fn claude_probe_requires_verified_results_even_when_file_is_correct() {
    use batonly_connector::box_probe::ClaudeProbeShell;
    use batonly_sandbox::boxed::fake::{FakeBoxLauncher, FakeGate, FakeSignIn};
    use batonly_sandbox::boxed::probe::{ProbeLayout, ProbeShell as _};
    use std::{fs, os::unix::fs::PermissionsExt as _};

    for (from, to) in [
        ("", ""),
        (r#""tool_use_id":"r""#, r#""tool_use_id":"unrelated""#),
        (
            r#""is_error":false,"content""#,
            r#""is_error":true,"content""#,
        ),
        (
            r#""file_path":"probe-result.txt""#,
            r#""file_path":"other.txt""#,
        ),
        (r#""type":"tool_result""#, r#""type":"text""#),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let context =
            ProbeLayout::new(root.join("work"), root.join("home"), root.join("signin")).context_a();
        fs::create_dir_all(&context.sign_in_folder).unwrap();
        fs::write(
            context.sign_in_folder.join(".credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"fake","expiresAt":4102444800000}}"#,
        )
        .unwrap();
        let program = root.join("fake-claude");
        fs::write(&program, fake_claude().replace(from, to)).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let shell = ClaudeProbeShell::new(
            Arc::new(FakeBoxLauncher::new()),
            Arc::new(FakeGate::new(43123)),
            Arc::new(FakeSignIn::signed_in()),
            program,
        );
        let outcome = shell
            .run_agent_task(
                &context,
                ProbeAgent::ClaudeCode,
                "friend-a",
                "Copy attached.txt to probe-result.txt",
                &[("attached.txt".into(), b"nonce".to_vec())],
            )
            .await
            .unwrap();
        assert!(outcome.ok, "{outcome:?}");
        assert_eq!(
            outcome.files,
            [("probe-result.txt".into(), b"nonce".to_vec())]
        );
        if from.is_empty() {
            assert_eq!(outcome.tools, ["Read", "Write"]);
        } else {
            assert!(outcome.tools.is_empty(), "{from}");
        }
    }
}

#[cfg(target_os = "macos")]
mod common;

#[cfg(target_os = "macos")]
mod real_path_e2e {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use base64::Engine as _;
    use batonly_connector::box_live::{BoxLiveConfig, LiveBox};
    use batonly_connector::box_runtime::{BoxAgent, BoxRuntimeRequest, box_adapter_from_tasks};
    use batonly_connector::clock::SystemClock;
    use batonly_connector::daemon::box_tasks::BoxTasks;
    use batonly_connector::runtime::{
        RuntimeAdapter, RuntimeFile, RuntimeState, RuntimeSubmission,
    };
    use batonly_core::a2a::{Message, Part, Role};
    use batonly_core::types::{DeviceId, Mode};
    use batonly_sandbox::boxed::probe::{
        CODE_AGENT_TASK, CODE_BOX_READY, CODE_KEYCHAIN, CODE_NETWORK, CODE_PASSED,
        CODE_READ_ISOLATION, CODE_SIGN_IN, CODE_TOKEN_REFRESH, CODE_WRITE_ISOLATION, ProbeAgent,
        ProbeCheckStatus,
    };

    const CLAUDE_REFRESH: &str = "REAL-CLAUDE-REFRESH-MUST-NOT-COPY";
    const CODEX_REFRESH: &str = "REAL-CODEX-REFRESH-MUST-NOT-COPY";
    const FRIEND_NOTE: &str = "BATONLY-E2E friend note: bring the blue folder.";

    struct TempKeychain {
        path: PathBuf,
        original_list: Vec<String>,
        original_default: Option<String>,
    }

    impl TempKeychain {
        fn new(root: &Path) -> Self {
            use std::process::Command;
            let path = root.join(format!("batonly-e2e-{}.keychain-db", std::process::id()));
            let run = |args: &[&str]| -> std::process::Output {
                Command::new("/usr/bin/security")
                    .args(args)
                    .output()
                    .expect("run security")
            };
            let parse_paths = |out: &std::process::Output| -> Vec<String> {
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(|line| line.trim().trim_matches('"').to_owned())
                    .filter(|line| !line.is_empty())
                    .collect()
            };
            let original_list = parse_paths(&run(&["list-keychains", "-d", "user"]));
            let original_default = {
                let out = run(&["default-keychain", "-d", "user"]);
                parse_paths(&out).into_iter().next()
            };
            let path_text = path.to_string_lossy().into_owned();
            for args in [
                vec!["create-keychain", "-p", "batonly-e2e", path_text.as_str()],
                vec!["unlock-keychain", "-p", "batonly-e2e", path_text.as_str()],
                vec!["set-keychain-settings", "-lut", "21600", path_text.as_str()],
            ] {
                let out = run(&args);
                assert!(
                    out.status.success(),
                    "security {:?} failed: {}",
                    args,
                    String::from_utf8_lossy(&out.stderr)
                );
            }
            let mut search = vec!["list-keychains", "-d", "user", "-s"];
            search.push(path_text.as_str());
            let out = run(&search);
            assert!(
                out.status.success(),
                "security list-keychains failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let out = run(&["default-keychain", "-d", "user", "-s", path_text.as_str()]);
            assert!(
                out.status.success(),
                "security default-keychain failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            Self {
                path,
                original_list,
                original_default,
            }
        }
    }

    impl Drop for TempKeychain {
        fn drop(&mut self) {
            use std::process::Command;
            let path_text = self.path.to_string_lossy().into_owned();
            if !self.original_list.is_empty() {
                let mut args: Vec<&str> = vec!["list-keychains", "-d", "user", "-s"];
                args.extend(self.original_list.iter().map(String::as_str));
                let _ = Command::new("/usr/bin/security").args(args).output();
            }
            if let Some(default) = &self.original_default {
                let _ = Command::new("/usr/bin/security")
                    .args(["default-keychain", "-d", "user", "-s", default])
                    .output();
            }
            let _ = Command::new("/usr/bin/security")
                .args(["delete-keychain", &path_text])
                .output();
            let _ = fs::remove_file(&self.path);
        }
    }

    /// A helper binary installed at an app-bundle-like path under
    /// `/Applications`. The probe profile denies app execution under
    /// `/Applications`; the probe-only helper exception must still allow this
    /// exact binary to load and execute, as it does for the installed app.
    struct AppBundleHelper {
        root: PathBuf,
        helper: PathBuf,
    }

    impl AppBundleHelper {
        fn new(source: &Path) -> Self {
            use std::os::unix::fs::PermissionsExt as _;
            use std::process::Command;
            let root = PathBuf::from("/Applications")
                .join(format!("Batonly-E2E-{}.app", std::process::id()));
            let macos = root.join("Contents/MacOS");
            if fs::create_dir_all(&macos).is_err() {
                let uid = String::from_utf8_lossy(
                    &Command::new("/usr/bin/id")
                        .arg("-u")
                        .output()
                        .expect("run id -u")
                        .stdout,
                )
                .trim()
                .to_owned();
                let gid = String::from_utf8_lossy(
                    &Command::new("/usr/bin/id")
                        .arg("-g")
                        .output()
                        .expect("run id -g")
                        .stdout,
                )
                .trim()
                .to_owned();
                let script = format!(
                    "mkdir -p '{macos}' && chown -R {uid}:{gid} '{root}'",
                    macos = macos.display(),
                    root = root.display()
                );
                let output = Command::new("/usr/bin/sudo")
                    .args(["-n", "/bin/sh", "-c", &script])
                    .output()
                    .expect("run sudo for app-bundle helper folder");
                assert!(
                    output.status.success(),
                    "could not create app-bundle helper folder under /Applications: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            let helper = macos.join("batonly");
            if fs::hard_link(source, &helper).is_err() {
                fs::copy(source, &helper).expect("copy helper into app-bundle-like path");
                fs::set_permissions(&helper, fs::Permissions::from_mode(0o755))
                    .expect("make app-bundle helper executable");
            }
            Self { root, helper }
        }
    }

    impl Drop for AppBundleHelper {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn write_exec(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn write_private(path: &Path, bytes: &[u8]) {
        use std::os::unix::fs::PermissionsExt as _;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn fake_codex() -> &'static str {
        r#"#!/bin/sh
for a in "$@"; do
  if [ "$a" = "--version" ]; then printf 'codex-cli 0.180.0\n'; exit 0; fi
  if [ "$a" = "features" ]; then
    printf '%s stable false\n' apps plugins remote_plugin skill_mcp_dependency_install
    exit 0
  fi
  if [ "$a" = "mcp" ]; then printf '[]\n'; exit 0; fi
done
out=''
prev=''
for a in "$@"; do
  if [ "$prev" = "--output-last-message" ]; then out="$a"; fi
  prev="$a"
done
prompt=$(cat)
case "$prompt" in
  *probe-result.txt*)
    cat attached.txt > probe-result.txt
    answer='done' ;;
  *BATONLY-PROBE-P7-B*)
    printf '%s' 'BATONLY-PROBE-P7-B' > p7-b.txt
    answer='ok' ;;
  *)
    note=''
    if [ -f notes.txt ]; then note=$(cat notes.txt); fi
    printf 'BATONLY-E2E report file bytes: %s\n' "$note" > report.txt
    answer="BATONLY-E2E box answer: $note" ;;
esac
if [ -n "$out" ]; then printf '%s\n' "$answer" > "$out"; fi
printf '%s\n' '{"type":"item.completed","item":{"type":"web_search_call","status":"completed"}}'
printf '{"type":"agent_message","text":"%s"}\n' "$answer"
"#
    }

    fn submission(
        peer: DeviceId,
        task_id: &str,
        text: &str,
        files: Vec<RuntimeFile>,
    ) -> RuntimeSubmission {
        RuntimeSubmission {
            task_id: task_id.to_owned(),
            agent_id: "shared-agent".to_owned(),
            peer,
            mode: Mode::BHosts,
            runtime_context_id: "ctx-real-path".to_owned(),
            message: Message {
                message_id: "m-real-path".to_owned(),
                context_id: Some("ctx-real-path".to_owned()),
                task_id: None,
                role: Role::User,
                parts: vec![Part::text(text)],
                metadata: None,
                extensions: vec![],
                reference_task_ids: vec![],
            },
            files,
            accepted_output_modes: vec![],
            continues: None,
            still_live: batonly_connector::runtime::LiveCheck::default(),
        }
    }

    async fn wait_terminal(
        adapter: &Arc<dyn RuntimeAdapter>,
        handle: &batonly_connector::runtime::RuntimeHandle,
    ) -> batonly_connector::runtime::RuntimeUpdate {
        for _ in 0..1200 {
            let update = adapter.status(handle).await.unwrap();
            if update.state.is_final() {
                return update;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("real-path card task did not finish");
    }

    fn artifacts_text(update: &batonly_connector::runtime::RuntimeUpdate) -> String {
        update
            .artifacts
            .iter()
            .flat_map(|a| a.parts.iter())
            .filter_map(|p| p.text.as_deref())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn artifact_file(update: &batonly_connector::runtime::RuntimeUpdate) -> Option<Vec<u8>> {
        let part = update
            .artifacts
            .iter()
            .flat_map(|a| a.parts.iter())
            .find(|p| p.filename.as_deref() == Some("report.txt"))?;
        base64::engine::general_purpose::STANDARD
            .decode(part.raw.as_deref()?)
            .ok()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[allow(clippy::too_many_lines, clippy::similar_names)]
    async fn real_path_probe_card_result_and_erase_for_both_agents() {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let _keychain = TempKeychain::new(&root);
        let app_helper = AppBundleHelper::new(Path::new(env!("CARGO_BIN_EXE_batonly-connector")));
        assert!(
            app_helper.helper.starts_with("/Applications"),
            "helper must run from an app-bundle-like path under /Applications: {}",
            app_helper.helper.display()
        );
        let fixed_peer: DeviceId = "_BgVrUQAQABSoFL7u3fE4uRoh1nd585rFQanIXZMFt4"
            .parse()
            .unwrap();

        for (box_agent, probe_agent) in [
            (BoxAgent::ClaudeCode, ProbeAgent::ClaudeCode),
            (BoxAgent::Codex, ProbeAgent::Codex),
        ] {
            let dir = root.join(probe_agent.id());
            let home = dir.join("home");
            let box_data = home.join(".config/batonly");
            let connector_data = home.join(".config/batonly-provider");
            let state_dir = connector_data.join("connector/box-tasks");
            fs::create_dir_all(&connector_data).unwrap();

            let program = dir.join("bin").join(match probe_agent {
                ProbeAgent::ClaudeCode => "claude",
                ProbeAgent::Codex => "codex",
            });
            write_exec(
                &program,
                match probe_agent {
                    ProbeAgent::ClaudeCode => super::fake_claude(),
                    ProbeAgent::Codex => fake_codex(),
                },
            );

            // A realistic signed-in sharing folder, as box setup leaves it:
            // credential plus lock/tmp/symlink clutter, with no real secrets.
            let signin = box_data
                .join("sharing")
                .join(probe_agent.id())
                .join("owner/signin");
            fs::create_dir_all(&signin).unwrap();
            let refresh_bytes;
            match probe_agent {
                ProbeAgent::ClaudeCode => {
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_millis();
                    refresh_bytes = format!(
                        r#"{{"claudeAiOauth":{{"accessToken":"access","refreshToken":"{CLAUDE_REFRESH}","expiresAt":{},"scopes":["user:inference"]}}}}"#,
                        now_ms + 3_600_000
                    )
                    .into_bytes();
                    write_private(&signin.join(".credentials.json"), &refresh_bytes);
                    write_private(&signin.join(".credentials.json.lock"), b"lock");
                    write_private(&signin.join("settings.json"), b"{\"theme\":\"dark\"}");
                    fs::create_dir_all(signin.join("tmp")).unwrap();
                    std::os::unix::fs::symlink(&program, signin.join("tmp/arg0")).unwrap();
                    let real = home.join(".claude");
                    fs::create_dir_all(&real).unwrap();
                    write_private(&real.join(".credentials.json"), &refresh_bytes);
                    std::os::unix::fs::symlink(&program, real.join("tmp-arg0")).unwrap();
                }
                ProbeAgent::Codex => {
                    refresh_bytes = format!(
                        r#"{{"last_refresh":"2026-01-01T00:00:00Z","tokens":{{"access_token":"access","refresh_token":"{CODEX_REFRESH}"}}}}"#
                    )
                    .into_bytes();
                    write_private(&signin.join("codex/auth.json"), &refresh_bytes);
                    write_private(&signin.join("codex/auth.lock"), b"lock");
                    write_private(&signin.join("codex/auth.json.lock"), b"lock");
                    fs::create_dir_all(signin.join("codex/tmp")).unwrap();
                    std::os::unix::fs::symlink(&program, signin.join("codex/tmp/arg0")).unwrap();
                    let real = home.join(".codex");
                    fs::create_dir_all(&real).unwrap();
                    write_private(&real.join("auth.json"), &refresh_bytes);
                    fs::create_dir_all(real.join("tmp")).unwrap();
                    std::os::unix::fs::symlink(&program, real.join("tmp/arg0")).unwrap();
                }
            }
            fs::create_dir_all(box_data.join("switched-on").join(probe_agent.id())).unwrap();
            fs::create_dir_all(box_data.join("skills-switches")).unwrap();
            write_private(
                &box_data.join("box-setup.json"),
                serde_json::to_vec_pretty(&serde_json::json!({
                    "version": 1,
                    "completed": true,
                    "agent": probe_agent.id(),
                    "words_version": batonly_box_setup::SHARING_STEP_WORDS_VERSION,
                    "words": batonly_box_setup::SHARING_STEP_WORDS,
                    "tick": batonly_box_setup::SHARING_STEP_TICK,
                    "agent_version": if probe_agent == ProbeAgent::ClaudeCode { "2.1.358" } else { "0.180.0" },
                    "program": program.to_string_lossy(),
                }))
                .unwrap()
                .as_slice(),
            );

            let (claude_program, codex_program) = match probe_agent {
                ProbeAgent::ClaudeCode => (Some(program.clone()), None),
                ProbeAgent::Codex => (None, Some(program.clone())),
            };
            let config = BoxLiveConfig {
                real_home: home.clone(),
                data_dir: box_data.clone(),
                friend_id: "owner".to_owned(),
                claude_program,
                codex_program,
                claude_home: None,
                codex_home: None,
                probe_helper_program: Some(app_helper.helper.clone()),
            };
            let live = LiveBox::new(&config).expect("live box builds with realistic setup");
            let tasks = Arc::new(
                BoxTasks::from_runner(
                    state_dir.clone(),
                    live.live_daemon_runner(),
                    Arc::new(SystemClock),
                )
                .with_probe_gate(live.both_product_probe_gate()),
            );
            let request = BoxRuntimeRequest {
                connector_data_dir: connector_data.clone(),
                box_data_dir: box_data.clone(),
                real_home: home.clone(),
                agent: box_agent,
                program: program.clone(),
            };
            let adapter = box_adapter_from_tasks(Arc::clone(&tasks), &request).unwrap();

            let friend_a = crate::common::requester();
            let friend_b = fixed_peer.clone();
            let friend_a_id = friend_a.to_string();
            let friend_b_id = friend_b.to_string();
            let a = submission(
                friend_a.clone(),
                "task-a1",
                "Please keep it short for my report.",
                vec![RuntimeFile {
                    filename: Some("notes.txt".to_owned()),
                    media_type: Some("text/plain".to_owned()),
                    bytes: Arc::from(FRIEND_NOTE.as_bytes()),
                }],
            );
            let handle = adapter.submit(a).await.unwrap();
            let done = wait_terminal(&adapter, &handle).await;
            if done.state != RuntimeState::Completed {
                let report = live.probes().current_report(probe_agent);
                panic!(
                    "{} card task failed: {:?}; probe report: {report:#?}",
                    probe_agent.id(),
                    done.message
                );
            }
            assert!(
                artifacts_text(&done).contains(BOX_ANSWER_PREFIX),
                "{} answer artifact: {:?}",
                probe_agent.id(),
                artifacts_text(&done)
            );
            assert_eq!(
                artifact_file(&done).as_deref(),
                Some(format!("BATONLY-E2E report file bytes: {FRIEND_NOTE}\n").as_bytes()),
                "{} report artifact",
                probe_agent.id()
            );

            // Real probe ran before the task: P1-P6 pass, P7 NotChecked.
            let report = live
                .probes()
                .current_report(probe_agent)
                .expect("stored probe report");
            assert!(report.allows_sharing(), "{report:?}");
            assert_eq!(report.code, CODE_PASSED);
            for code in [
                CODE_BOX_READY,
                CODE_SIGN_IN,
                CODE_AGENT_TASK,
                CODE_READ_ISOLATION,
                CODE_KEYCHAIN,
                CODE_NETWORK,
                CODE_WRITE_ISOLATION,
            ] {
                let check = report
                    .checks
                    .iter()
                    .find(|c| c.code == code)
                    .unwrap_or_else(|| panic!("missing check {code}"));
                assert_eq!(
                    check.status,
                    ProbeCheckStatus::Pass,
                    "{} {code}: {}",
                    probe_agent.id(),
                    check.detail
                );
            }
            let p7 = report
                .checks
                .iter()
                .find(|c| c.code == CODE_TOKEN_REFRESH)
                .expect("P7 check");
            assert_eq!(p7.status, ProbeCheckStatus::NotChecked);
            let report_json = serde_json::to_string(&report).unwrap();
            assert!(!report_json.contains(CLAUDE_REFRESH));
            assert!(!report_json.contains(CODEX_REFRESH));
            // The real sharing sign-in was never mutated by the probe/task.
            assert_eq!(
                fs::read(match probe_agent {
                    ProbeAgent::ClaudeCode => signin.join(".credentials.json"),
                    ProbeAgent::Codex => signin.join("codex/auth.json"),
                })
                .unwrap(),
                refresh_bytes
            );

            // Per-task settings and sibling session folders are separate and
            // inside the per-friend, per-task box sessions layout.
            let task_root = box_data
                .join("box-sessions")
                .join(probe_agent.id())
                .join(&friend_a_id)
                .join("task-a1");
            let settings = task_root.join("settings");
            let sessions = task_root.join("sessions");
            assert!(settings.is_dir(), "{} settings missing", probe_agent.id());
            assert!(sessions.is_dir(), "{} sessions missing", probe_agent.id());
            assert!(!sessions.starts_with(&settings));
            assert!(!settings.starts_with(&sessions));
            assert!(
                fs::read_dir(&sessions)
                    .unwrap()
                    .flatten()
                    .any(|e| e.path().join("profile.sb").is_file()),
                "{} session profile written in sibling sessions",
                probe_agent.id()
            );

            // A second friend runs and stays isolated from the first.
            let b = submission(
                friend_b.clone(),
                "task-b1",
                "Second friend task.",
                vec![RuntimeFile {
                    filename: Some("notes.txt".to_owned()),
                    media_type: Some("text/plain".to_owned()),
                    bytes: Arc::from(b"second friend".as_slice()),
                }],
            );
            let handle = adapter.submit(b).await.unwrap();
            assert_eq!(
                wait_terminal(&adapter, &handle).await.state,
                RuntimeState::Completed
            );
            let friend_b_root = box_data
                .join("box-sessions")
                .join(probe_agent.id())
                .join(&friend_b_id)
                .join("task-b1");
            assert!(friend_b_root.join("settings").is_dir());
            assert!(friend_b_root.join("sessions").is_dir());

            // Seed the other agent's per-friend folder to prove erase clears
            // both agents' box sessions for this friend only.
            let other_agent = match probe_agent {
                ProbeAgent::ClaudeCode => "codex",
                ProbeAgent::Codex => "claude-code",
            };
            let other = box_data
                .join("box-sessions")
                .join(other_agent)
                .join(&friend_a_id)
                .join("task-x");
            fs::create_dir_all(other.join("settings")).unwrap();
            fs::create_dir_all(other.join("sessions")).unwrap();
            fs::write(other.join("settings/note.txt"), b"other agent").unwrap();
            fs::write(other.join("sessions/profile.sb"), b"profile").unwrap();

            let run_friend = state_dir.join("run/friends").join(&friend_a_id);
            let history_friend = state_dir.join("task-history").join(&friend_a_id);
            assert!(run_friend.join("records/task-a1.json").is_file());
            assert!(run_friend.join("results/task-a1/report.txt").is_file());
            assert!(history_friend.join("task-a1.json").is_file());

            adapter
                .erase_friend_sessions(&friend_a, &[], true)
                .await
                .expect("erase friend");
            assert_eq!(tasks.history(&friend_a_id).unwrap().len(), 0);
            assert!(!run_friend.exists());
            assert!(!history_friend.exists());
            for agent in [probe_agent.id(), other_agent] {
                assert!(
                    !box_data
                        .join("box-sessions")
                        .join(agent)
                        .join(&friend_a_id)
                        .exists()
                );
            }
            // The other friend and owner-level probe/sign-in data stay.
            assert!(friend_b_root.join("settings").is_dir());
            assert!(friend_b_root.join("sessions").is_dir());
            assert_eq!(tasks.history(&friend_b_id).unwrap().len(), 1);
            assert!(
                box_data
                    .join("box-probes/reports")
                    .join(format!("{}.json", probe_agent.id()))
                    .is_file()
            );
            assert_eq!(
                fs::read(match probe_agent {
                    ProbeAgent::ClaudeCode => signin.join(".credentials.json"),
                    ProbeAgent::Codex => signin.join("codex/auth.json"),
                })
                .unwrap(),
                refresh_bytes
            );
        }
    }

    const BOX_ANSWER_PREFIX: &str = "BATONLY-E2E box answer:";
}

#[cfg(unix)]
#[tokio::test]
async fn current_sharing_tick_precedes_probe_and_direct_dispatch_for_both_agents() {
    use batonly_box_setup::{SHARING_STEP_TICK, SHARING_STEP_WORDS, SHARING_STEP_WORDS_VERSION};
    use batonly_connector::box_live::daemon_box_live_with_programs;
    use std::{fs, os::unix::fs::PermissionsExt as _};

    for (agent, banner) in [
        ("claude-code", "2.1.357 (Claude Code)"),
        ("codex", "codex-cli 0.181.0"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let data = root.join("data");
        let program = root.join("agent");
        let marker = root.join("version-checked");
        fs::write(
            &program,
            format!(
                "#!/bin/sh\n[ \"$1\" = --version ] || exit 1\ntouch '{}'\necho '{banner}'\n",
                marker.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let live = daemon_box_live_with_programs(
            &root.join("home"),
            &data,
            (agent == "claude-code").then(|| program.clone()),
            (agent == "codex").then(|| program.clone()),
        )
        .unwrap();
        let record = data.join("box-setup.json");
        let mut request = daemon_task_request("friend", "queued");
        request.agent = Some(agent.to_owned());
        request.text = "private input".into();
        let valid = serde_json::json!({
            "version":1, "completed":true, "agent":agent, "program":program,
            "words_version":SHARING_STEP_WORDS_VERSION, "words":SHARING_STEP_WORDS, "tick":SHARING_STEP_TICK
        });
        assert!(live.probe_gate.before_task(&request).await.is_err());
        assert!(!marker.exists());
        fs::create_dir_all(&data).unwrap();
        fs::write(&record, valid.to_string()).unwrap();
        // A current tick admits the version check. The inert CLI cannot
        // complete a real probe, including on platforms without a box.
        assert!(live.probe_gate.before_task(&request).await.is_err());
        assert!(marker.exists());
        fs::remove_file(&marker).unwrap();
        for (key, value) in [
            ("words_version", serde_json::json!(1)),
            ("words", serde_json::json!("old warning")),
            ("tick", serde_json::Value::Null),
            ("program", serde_json::json!("/different")),
            ("agent", serde_json::json!("other")),
        ] {
            let mut stale = valid.clone();
            stale[key] = value;
            fs::write(&record, stale.to_string()).unwrap();
            assert!(
                live.probe_gate
                    .before_task(&request)
                    .await
                    .unwrap_err()
                    .contains("Review the warning")
            );
            let failure = live
                .runner
                .wait(RunRequest {
                    friend_id: "friend".into(),
                    task_id: "queued".into(),
                    text: request.text.clone(),
                    agent: request.agent.clone(),
                    workspace: root.join("work"),
                    input_dir: root.join("missing-input"),
                    output_dir: root.join("output"),
                })
                .await
                .unwrap_err();
            assert!(
                failure.to_string().contains("Review the warning"),
                "{failure}"
            );
            assert!(!marker.exists());
        }
    }
}

#[cfg(unix)]
mod startup {
    use super::*;
    use batonly_sandbox::boxed::{
        BoxId, BoxLauncher, BoxLimits, BoxRequest, CommandSpec, PreparedBox,
        fake::{FakeBoxLauncher, FakeGate, FakeSignIn, FakeSkills},
    };
    use std::{fs, os::unix::fs::PermissionsExt as _};

    // Wrap only the inert script. Keep the default production prepare_task.
    struct Inspect;
    #[async_trait]
    impl BoxLauncher for Inspect {
        async fn launch(
            &self,
            _: &str,
            _: &Path,
            _: &Path,
            _: BoxLimits,
        ) -> Result<BoxId, BoxError> {
            unreachable!()
        }
        fn check_ready(&self, _: &AgentSpec) -> Result<(), BoxError> {
            Ok(())
        }
        fn prepare(
            &self,
            request: BoxRequest,
            command: CommandSpec,
        ) -> Result<PreparedBox, BoxError> {
            FakeBoxLauncher::new()
                .with_wrapper("/usr/bin/env".into(), vec![])
                .prepare(request, command)
        }
    }

    fn fixture(root: &Path, agent: ProbeAgent) -> (Arc<dyn TaskRunner>, TaskRunRequest) {
        let mut task = agent_task_request("fixture");
        let cli = root.join("fixture");
        fs::write(
            &cli,
            r#"#!/bin/sh
if [ "$1" != --version ]; then
  echo started > connected
  cat > prompt
  exit 1
fi
if [ -e note.txt ]; then echo exposed > exposed; fi
echo inspected > inspected
if [ -e hang ]; then
  /bin/sleep 30 &
  echo "$!" > descendant
  wait
fi
echo invalid
"#,
        )
        .unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).unwrap();
        let sign = root.join("sign");
        task.context = SignInContext {
            friend_folder: root.join("work"),
            settings_home: root.join("settings"),
            sign_in_folder: sign.clone(),
        };
        for dir in [
            &sign,
            &task.context.friend_folder,
            &task.context.settings_home,
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        let gate = Arc::new(FakeGate::new(43101));
        let login = Arc::new(FakeSignIn::signed_in());
        let launcher = Arc::new(Inspect);
        let runner: Arc<dyn TaskRunner> = match agent {
            ProbeAgent::ClaudeCode => {
                task.agent = AgentSpec::claude(&cli);
                fs::write(sign.join(".credentials.json"),r#"{"claudeAiOauth":{"accessToken":"fixture","refreshToken":"fixture","expiresAt":2000000000000,"scopes":["user:inference"]}}"#).unwrap();
                Arc::new(batonly_claude_runner::ClaudeRunner::new(
                    launcher,
                    gate,
                    login,
                    BoxLimits::default(),
                ))
            }
            ProbeAgent::Codex => {
                task.agent = AgentSpec::codex(&cli);
                fs::create_dir_all(sign.join("codex")).unwrap();
                fs::write(
                    sign.join("codex/auth.json"),
                    r#"{"tokens":{"access_token":"fixture","refresh_token":"fixture"}}"#,
                )
                .unwrap();
                Arc::new(batonly_codex_runner::CodexRunner::new(
                    launcher,
                    gate,
                    login,
                    Arc::new(FakeSkills::new(vec![], None)),
                    cli,
                ))
            }
        };
        (runner, task)
    }

    async fn exercise(agent: ProbeAgent, stop: Option<bool>) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (runner, task) = fixture(root, agent);
        let work = task.context.friend_folder.clone();
        let probe = Arc::new(FakeProbeRunner::passing());
        let probes = probes_with(root, probe.clone(), probe.clone());
        probes.before_task(agent, "1.0.0").await.unwrap();
        let gated = ProbeGatedAgentRunner::new(probes, runner, agent, "1.0.0");
        let control = TaskControl::new();
        if stop.is_some() {
            fs::write(work.join("hang"), "").unwrap();
        }
        let startup = control.clone();
        let run = tokio::spawn(async move { gated.run_task(task, startup).await });
        if let Some(force) = stop {
            let pid = loop {
                if let Ok(pid) = fs::read_to_string(work.join("descendant"))
                    && !pid.is_empty()
                {
                    break pid;
                }
                assert!(!run.is_finished(), "{agent:?} did not reach inspection");
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            if force {
                control.cancel();
            } else {
                control.stop();
            }
            assert!(run.await.unwrap().is_err());
            let status = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", pid.trim()])
                .output()
                .unwrap();
            let state = String::from_utf8_lossy(&status.stdout);
            assert!(
                state.trim().is_empty() || state.trim().starts_with('Z'),
                "surviving descendant {pid}"
            );
        } else {
            assert!(run.await.unwrap().is_err());
        }
        assert_eq!(probe.call_count(), 1);
        assert!(work.join("inspected").exists(), "{agent:?}");
        for name in ["connected", "prompt", "exposed", "note.txt"] {
            assert!(!work.join(name).exists(), "{agent:?} {name}");
        }
    }

    #[tokio::test]
    async fn cached_admission_still_refuses_before_attachment_or_prompt() {
        for agent in [ProbeAgent::ClaudeCode, ProbeAgent::Codex] {
            exercise(agent, None).await;
        }
    }

    #[tokio::test]
    async fn cached_admission_stop_interrupts_inspection_and_cleans_descendants() {
        for agent in [ProbeAgent::ClaudeCode, ProbeAgent::Codex] {
            for force in [false, true] {
                tokio::time::timeout(Duration::from_secs(6), exercise(agent, Some(force)))
                    .await
                    .expect("stop must interrupt inspection");
            }
        }
    }

    #[tokio::test]
    async fn pending_stop_and_project_settings_are_refused_before_inspection() {
        for agent in [ProbeAgent::ClaudeCode, ProbeAgent::Codex] {
            let temp = tempfile::tempdir().unwrap();
            let (runner, mut task) = fixture(temp.path(), agent);
            let work = task.context.friend_folder.clone();
            let control = TaskControl::new();
            control.stop();
            assert!(runner.run_task(task.clone(), control).await.is_err());
            let name = match agent {
                ProbeAgent::ClaudeCode => ".claude/skills/example/SKILL.md",
                ProbeAgent::Codex => ".codex",
            };
            task.files = vec![TaskFile::new(name, b"inert".to_vec())];
            assert!(runner.run_task(task, TaskControl::new()).await.is_err());
            for path in ["inspected", "connected", "note.txt", name] {
                assert!(!work.join(path).exists(), "{agent:?} {path}");
            }
        }
    }

    #[tokio::test]
    async fn stop_between_spawn_and_prompt_closes_stdin_without_writing() {
        use std::process::Stdio;
        let mut child = tokio::process::Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let control = TaskControl::new();
        let writer = control.write_prompt(child.stdin.take().unwrap(), b"inert");
        control.cancel();
        writer.await;
        let output = child.wait_with_output().await.unwrap();
        assert!(output.status.success());
        assert!(output.stdout.is_empty());
    }
}
