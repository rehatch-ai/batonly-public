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
async fn probe_gate_allows_after_pass_and_blocks_after_update_failure() {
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
    // removed, the new version blocks, and the next task does not start.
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

    let error = gated
        .run_task(agent_task_request("task-3"), TaskControl::new())
        .await
        .expect_err("post-update block must block tasks");
    assert!(error.to_string().contains("probe blocked"));
    assert_eq!(
        inner.calls(),
        2,
        "the inner runner is not called after update failure"
    );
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

    // Post-update probe fails: the next live task record fails without
    // starting the process runner.
    runner.push(FakeScript::Fail(CODE_READ_ISOLATION.to_owned()));
    let blocked = gated
        .after_agent_update("1.1.0")
        .await
        .expect_err("update probe failure blocks");
    assert_eq!(blocked.code(), "probe.failed");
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
    // for the new version blocks both the update and the next task.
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
    let error = tasks2
        .start(daemon_task_request("alice", "task-2"))
        .await
        .expect_err("blocked update keeps tasks refused");
    assert_eq!(error.code(), "box_task_probe_failed");
    assert_eq!(inner2.waits(), 1);
    assert_eq!(tasks2.usage("alice").expect("usage").used, 1);
    assert_eq!(tasks2.history("alice").expect("history").len(), 1);
}
