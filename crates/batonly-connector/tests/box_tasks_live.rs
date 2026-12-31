//! The live daemon box-task path: every admission goes through
//! `BoxTaskControl`, so the default daily and per-task limits, durable
//! history/usage and stop/cancel/kill all work on the real daemon command
//! and handle surfaces, not just the control module's own tests.

#![allow(
    clippy::missing_panics_doc,
    clippy::too_many_lines,
    clippy::similar_names
)]

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use batonly_connector::clock::SystemClock;
use batonly_connector::daemon::box_task_run::{
    RunRequest, RunnerExit, TaskError, TaskRequest, TaskRunner, TaskState,
};
use batonly_connector::daemon::box_tasks::BoxTaskProbeGate;
use batonly_connector::daemon::{
    CommandOutcome, Daemon, DaemonOptions, submit_command, with_user_confirmation,
};
use batonly_connector::runtime::fake::{FakeAdapter, openclaw_like};
use serde_json::json;
use tokio::sync::watch;

enum Script {
    Exit(i32),
    Wait,
}

type ExitSenders = Mutex<HashMap<(String, String), watch::Sender<Option<i32>>>>;

struct FakeRunner {
    scripts: Mutex<VecDeque<Script>>,
    started: watch::Sender<usize>,
    starts: AtomicUsize,
    exits: ExitSenders,
    kills: Mutex<Vec<(String, String, bool)>>,
}

impl FakeRunner {
    fn new(scripts: Vec<Script>) -> Arc<Self> {
        let (started, _) = watch::channel(0);
        Arc::new(Self {
            scripts: Mutex::new(VecDeque::from(scripts)),
            started,
            starts: AtomicUsize::new(0),
            exits: Mutex::new(HashMap::new()),
            kills: Mutex::new(Vec::new()),
        })
    }

    async fn wait_started(&self, count: usize) {
        let mut rx = self.started.subscribe();
        tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|n| *n >= count))
            .await
            .expect("fake runner did not start in time")
            .expect("fake runner start channel closed");
    }

    fn starts(&self) -> usize {
        self.starts.load(Ordering::SeqCst)
    }

    fn kills(&self) -> Vec<(String, String, bool)> {
        self.kills.lock().unwrap().clone()
    }
}

#[async_trait]
impl TaskRunner for FakeRunner {
    async fn wait(&self, request: RunRequest) -> Result<RunnerExit, TaskError> {
        let script = self
            .scripts
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Script::Exit(0));
        self.starts.fetch_add(1, Ordering::SeqCst);
        match script {
            Script::Exit(code) => {
                self.started.send_modify(|n| *n += 1);
                Ok(RunnerExit { code })
            }
            Script::Wait => {
                let key = (request.friend_id.clone(), request.task_id.clone());
                let (tx, mut rx) = watch::channel(None);
                self.exits.lock().unwrap().insert(key, tx);
                self.started.send_modify(|n| *n += 1);
                loop {
                    if let Some(code) = *rx.borrow_and_update() {
                        return Ok(RunnerExit { code });
                    }
                    rx.changed()
                        .await
                        .map_err(|_| TaskError::Runner("fake exit channel closed".to_string()))?;
                }
            }
        }
    }

    async fn terminate_group(&self, request: &RunRequest, force: bool) -> Result<(), TaskError> {
        self.kills.lock().unwrap().push((
            request.friend_id.clone(),
            request.task_id.clone(),
            force,
        ));
        let key = (request.friend_id.clone(), request.task_id.clone());
        let sender = self.exits.lock().unwrap().get(&key).cloned();
        if let Some(sender) = sender {
            sender.send_replace(Some(if force { -9 } else { -15 }));
        }
        Ok(())
    }
}

fn start_live(dir: &Path, runner: Arc<dyn TaskRunner>) -> Daemon {
    let fake = FakeAdapter::new(openclaw_like(), Arc::new(SystemClock));
    let mut opts = DaemonOptions::new(dir.to_path_buf(), Vec::new(), Arc::new(fake));
    opts.tick = Duration::from_millis(50);
    opts.relay_url = Some("ws://127.0.0.1:9".to_owned());
    opts.box_task_runner = Some(runner);
    Daemon::start(opts).unwrap()
}

fn start_live_with_gate(
    dir: &Path,
    runner: Arc<dyn TaskRunner>,
    gate: Arc<dyn BoxTaskProbeGate>,
) -> Daemon {
    let fake = FakeAdapter::new(openclaw_like(), Arc::new(SystemClock));
    let mut opts = DaemonOptions::new(dir.to_path_buf(), Vec::new(), Arc::new(fake));
    opts.tick = Duration::from_millis(50);
    opts.relay_url = Some("ws://127.0.0.1:9".to_owned());
    opts.box_task_runner = Some(runner);
    opts.box_task_probe_gate = Some(gate);
    Daemon::start(opts).unwrap()
}

fn request(friend_id: &str, task_id: &str, timeout: Duration) -> TaskRequest {
    TaskRequest {
        friend_id: friend_id.to_string(),
        task_id: task_id.to_string(),
        text: String::new(),
        agent: None,
        attachments: Vec::new(),
        timeout,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_start_enforces_daily_limit_history_and_usage() {
    let dir = tempfile::tempdir().unwrap();
    let runner = FakeRunner::new((0..13).map(|_| Script::Exit(0)).collect());
    let daemon = start_live(dir.path(), runner.clone());
    let handle = daemon.handle();

    for index in 0..10 {
        tokio::time::sleep(Duration::from_millis(2)).await;
        let record = handle
            .box_task_start(request(
                "alice",
                &format!("task-{index}"),
                Duration::from_secs(1),
            ))
            .await
            .unwrap();
        assert_eq!(record.state, TaskState::Succeeded, "task-{index}");
    }
    let err = handle
        .box_task_start(request("alice", "task-over", Duration::from_secs(1)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "daily_limit_reached");
    assert_eq!(err.params()["limit"], json!(10));
    assert_eq!(err.params()["used"], json!(10));
    assert_eq!(runner.starts(), 10);
    assert!(
        handle
            .box_task_history("alice")
            .unwrap()
            .iter()
            .all(|entry| { entry.task_id().starts_with("task-") })
    );

    let usage = handle.box_task_usage("alice").unwrap();
    assert_eq!(usage.limit, Some(10));
    assert_eq!(usage.used, 10);
    assert_eq!(usage.remaining, Some(0));
    assert!(usage.is_reached());

    let entries = handle.box_task_history("alice").unwrap();
    assert_eq!(entries.len(), 10);
    assert_eq!(entries[0].task_id(), "task-9");
    assert!(
        entries
            .iter()
            .all(|entry| entry.admitted_at_ms > 0 && entry.completed_at_ms.is_some())
    );
    assert!(
        entries
            .iter()
            .all(|entry| entry.state() == TaskState::Succeeded)
    );

    // The limit is per friend.
    let bob = handle
        .box_task_start(request("bob", "bob-0", Duration::from_secs(1)))
        .await
        .unwrap();
    assert_eq!(bob.state, TaskState::Succeeded);
    assert_eq!(handle.box_task_usage("bob").unwrap().used, 1);
    assert_eq!(handle.box_task_usage("bob").unwrap().remaining, Some(9));
    assert_eq!(handle.box_task_history("bob").unwrap().len(), 1);

    // Durable across a real daemon restart: the history and spent slot stay.
    daemon.shutdown().await;
    let restarted_runner = FakeRunner::new(vec![Script::Exit(0)]);
    let restarted = start_live(dir.path(), restarted_runner.clone());
    let restarted_handle = restarted.handle();
    let after = restarted_handle.box_task_history("alice").unwrap();
    assert_eq!(after, entries);
    assert_eq!(restarted_handle.box_task_usage("alice").unwrap().used, 10);
    let err = restarted_handle
        .box_task_start(request("alice", "after-restart", Duration::from_secs(1)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "daily_limit_reached");
    assert_eq!(restarted_runner.starts(), 0);
    restarted.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_start_enforces_five_minute_limit() {
    let dir = tempfile::tempdir().unwrap();
    let runner = FakeRunner::new(vec![Script::Exit(0), Script::Wait]);
    let daemon = start_live(dir.path(), runner.clone());
    let handle = daemon.handle();

    let err = handle
        .box_task_start(request("alice", "too-long", Duration::from_millis(300_001)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "task_time_limit_exceeded");
    assert_eq!(err.params()["requested_ms"], json!(300_001));
    assert_eq!(err.params()["max_ms"], json!(300_000));
    let err = handle
        .box_task_start(request("alice", "zero", Duration::ZERO))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "invalid_task_time_limit");
    assert_eq!(runner.starts(), 0);
    assert_eq!(handle.box_task_history("alice").unwrap().len(), 0);
    assert_eq!(handle.box_task_usage("alice").unwrap().used, 0);

    // Exactly the 5-minute maximum is accepted and runs.
    let record = handle
        .box_task_start(request("alice", "exact-max", Duration::from_mins(5)))
        .await
        .unwrap();
    assert_eq!(record.state, TaskState::Succeeded);
    assert_eq!(runner.starts(), 1);

    // A shorter accepted timeout still enforces the wall clock through the
    // same live path (timed out, force-killed, slot kept).
    let timed_out = handle
        .box_task_start(request("alice", "short", Duration::from_millis(30)))
        .await
        .unwrap();
    assert_eq!(timed_out.state, TaskState::TimedOut);
    assert_eq!(
        runner.kills(),
        vec![("alice".to_string(), "short".to_string(), true)]
    );
    assert_eq!(handle.box_task_usage("alice").unwrap().used, 2);
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_stop_cancel_kill_reach_registered_runner() {
    let dir = tempfile::tempdir().unwrap();
    let runner = FakeRunner::new(vec![Script::Wait, Script::Wait, Script::Wait]);
    let daemon = start_live(dir.path(), runner.clone());
    let handle = daemon.handle();

    let stop_handle = {
        let handle = handle.clone();
        tokio::spawn(async move {
            handle
                .box_task_start(request("alice", "stop-me", Duration::from_secs(300)))
                .await
        })
    };
    runner.wait_started(1).await;
    assert_eq!(
        handle.box_task_stop("alice", "stop-me").unwrap(),
        batonly_connector::box_task_control::StopOutcome::StopRequested
    );
    let stopped = stop_handle.await.unwrap().unwrap();
    assert_eq!(stopped.state, TaskState::Stopped);
    assert_eq!(
        handle.box_task_history("alice").unwrap()[0].state(),
        TaskState::Stopped
    );

    let kill_handle = {
        let handle = handle.clone();
        tokio::spawn(async move {
            handle
                .box_task_start(request("alice", "kill-me", Duration::from_secs(300)))
                .await
        })
    };
    runner.wait_started(2).await;
    assert_eq!(
        handle.box_task_kill("alice", "kill-me").unwrap(),
        batonly_connector::box_task_control::StopOutcome::KillRequested
    );
    let killed = kill_handle.await.unwrap().unwrap();
    assert_eq!(killed.state, TaskState::Killed);

    let cancel_handle = {
        let handle = handle.clone();
        tokio::spawn(async move {
            handle
                .box_task_start(request("alice", "cancel-me", Duration::from_secs(300)))
                .await
        })
    };
    runner.wait_started(3).await;
    assert_eq!(
        handle.box_task_cancel("alice", "cancel-me").unwrap(),
        batonly_connector::box_task_control::StopOutcome::StopRequested
    );
    let canceled = cancel_handle.await.unwrap().unwrap();
    assert_eq!(canceled.state, TaskState::Stopped);

    assert_eq!(
        runner.kills(),
        vec![
            ("alice".to_string(), "stop-me".to_string(), false),
            ("alice".to_string(), "kill-me".to_string(), true),
            ("alice".to_string(), "cancel-me".to_string(), false),
        ]
    );
    let err = handle.box_task_stop("alice", "never").unwrap_err();
    assert_eq!(err.code(), "task_not_running");
    let err = handle.box_task_stop("alice", "stop-me").unwrap_err();
    assert_eq!(err.code(), "task_not_running");
    let err = handle.box_task_stop("alice", "../escape").unwrap_err();
    assert_eq!(err.code(), "invalid_name");
    assert!(!err.message().contains('/'));
    assert_eq!(handle.box_task_usage("alice").unwrap().used, 3);
    daemon.shutdown().await;
}

#[derive(Default)]
struct ToggleGate {
    fail_before: std::sync::atomic::AtomicBool,
    fail_update: std::sync::atomic::AtomicBool,
    blocked: std::sync::atomic::AtomicBool,
    updates: AtomicUsize,
}

#[async_trait]
impl BoxTaskProbeGate for ToggleGate {
    async fn before_task(&self, _request: &TaskRequest) -> Result<(), String> {
        if self.fail_before.load(Ordering::SeqCst) || self.blocked.load(Ordering::SeqCst) {
            Err("probe failed".to_string())
        } else {
            Ok(())
        }
    }

    async fn agent_updated(&self) -> Result<(), String> {
        self.updates.fetch_add(1, Ordering::SeqCst);
        if self.fail_update.load(Ordering::SeqCst) {
            self.blocked.store(true, Ordering::SeqCst);
            Err("agent probe failed".to_string())
        } else {
            self.blocked.store(false, Ordering::SeqCst);
            Ok(())
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_probe_gate_fails_closed_before_admission_and_on_agent_update() {
    let dir = tempfile::tempdir().unwrap();
    let runner = FakeRunner::new(vec![Script::Exit(0), Script::Exit(0)]);
    let gate = Arc::new(ToggleGate::default());
    let daemon = start_live_with_gate(dir.path(), runner.clone(), gate.clone());
    let handle = daemon.handle();

    gate.fail_before.store(true, Ordering::SeqCst);
    let err = handle
        .box_task_start(request("alice", "blocked", Duration::from_secs(1)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "box_task_probe_failed");
    assert_eq!(runner.starts(), 0);
    assert_eq!(handle.box_task_usage("alice").unwrap().used, 0);
    assert_eq!(handle.box_task_history("alice").unwrap().len(), 0);

    gate.fail_before.store(false, Ordering::SeqCst);
    let record = handle
        .box_task_start(request("alice", "allowed", Duration::from_secs(1)))
        .await
        .unwrap();
    assert_eq!(record.state, TaskState::Succeeded);
    assert_eq!(runner.starts(), 1);

    gate.fail_update.store(true, Ordering::SeqCst);
    let err = handle.box_task_agent_updated().await.unwrap_err();
    assert_eq!(err.code(), "box_task_probe_failed");
    assert_eq!(gate.updates.load(Ordering::SeqCst), 1);
    // The failed update probe keeps the gate closed for the next task.
    let err = handle
        .box_task_start(request(
            "alice",
            "blocked-after-update",
            Duration::from_secs(1),
        ))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "box_task_probe_failed");
    assert_eq!(runner.starts(), 1);
    assert_eq!(handle.box_task_usage("alice").unwrap().used, 1);

    gate.fail_update.store(false, Ordering::SeqCst);
    handle.box_task_agent_updated().await.unwrap();
    assert_eq!(gate.updates.load(Ordering::SeqCst), 2);
    let record = handle
        .box_task_start(request("alice", "after-update", Duration::from_secs(1)))
        .await
        .unwrap();
    assert_eq!(record.state, TaskState::Succeeded);
    assert_eq!(runner.starts(), 2);
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_without_runner_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeAdapter::new(openclaw_like(), Arc::new(SystemClock));
    let mut opts = DaemonOptions::new(dir.path().to_path_buf(), Vec::new(), Arc::new(fake));
    opts.tick = Duration::from_millis(50);
    opts.relay_url = Some("ws://127.0.0.1:9".to_owned());
    let daemon = Daemon::start(opts).unwrap();
    let handle = daemon.handle();
    let err = handle
        .box_task_start(request("alice", "no-runner", Duration::from_secs(1)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "box_task_unavailable");
    let err = handle.box_task_history("alice").unwrap_err();
    assert_eq!(err.code(), "box_task_unavailable");
    let err = handle.box_task_stop("alice", "no-runner").unwrap_err();
    assert_eq!(err.code(), "box_task_unavailable");
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_corrupt_history_fails_closed_without_path_leak() {
    let dir = tempfile::tempdir().unwrap();
    let runner = FakeRunner::new(vec![Script::Exit(0)]);
    let daemon = start_live(dir.path(), runner.clone());
    let handle = daemon.handle();
    handle
        .box_task_start(request("alice", "first", Duration::from_secs(1)))
        .await
        .unwrap();
    let history = dir.path().join("connector/box-tasks/task-history/alice");
    std::fs::write(history.join("broken.json"), b"not json").unwrap();

    let err = handle.box_task_usage("alice").unwrap_err();
    assert_eq!(err.code(), "corrupt_history");
    assert!(!err.message().contains(dir.path().to_str().unwrap()));
    assert!(!err.message().contains('/'));
    let err = handle
        .box_task_start(request("alice", "second", Duration::from_secs(1)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "corrupt_history");
    assert_eq!(runner.starts(), 1);
    let refusal = handle
        .box_task_command(&json!({
            "op": "box.task.history",
            "friend_id": "alice"
        }))
        .await;
    assert_eq!(refusal["ok"], false);
    assert_eq!(refusal["code"], "corrupt_history");
    assert!(
        !refusal["error"]
            .as_str()
            .unwrap()
            .contains(dir.path().to_str().unwrap())
    );
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_daemon_commands_start_list_stop() {
    let dir = tempfile::tempdir().unwrap();
    let runner = FakeRunner::new(vec![Script::Exit(0), Script::Wait]);
    let daemon = start_live(dir.path(), runner.clone());
    let _ = daemon.handle();
    let wait = Duration::from_secs(10);

    // Without the dialog yes, start is refused before the runner.
    let out = submit_command(
        dir.path(),
        &json!({
            "op": "box.task.start",
            "friend_id": "alice",
            "task_id": "nope",
            "timeout_ms": 300_000
        }),
        wait,
    )
    .await
    .unwrap();
    let CommandOutcome::Done(refused) = out else {
        panic!("unconfirmed start was not answered: {out:?}");
    };
    assert_eq!(refused["code"], "not_confirmed");
    assert_eq!(runner.starts(), 0);

    // Confirmed start with no timeout_ms uses the default five minutes.
    let out = submit_command(
        dir.path(),
        &with_user_confirmation(&json!({
            "op": "box.task.start",
            "friend_id": "alice",
            "task_id": "cmd-ok",
            "attachments": [{"name": "note.txt", "bytes_base64": "aGk="}]
        })),
        wait,
    )
    .await
    .unwrap();
    let CommandOutcome::Done(done) = out else {
        panic!("start was not answered: {out:?}");
    };
    assert_eq!(done["ok"], true);
    assert_eq!(done["record"]["state"], "succeeded");
    assert_eq!(done["record"]["input_files"], json!(["note.txt"]));
    assert_eq!(runner.starts(), 1);

    let out = submit_command(
        dir.path(),
        &json!({"op": "box.task.history", "friend_id": "alice"}),
        wait,
    )
    .await
    .unwrap();
    let CommandOutcome::Done(history) = out else {
        panic!("history was not answered: {out:?}");
    };
    assert_eq!(history["ok"], true);
    assert_eq!(history["entries"].as_array().unwrap().len(), 1);
    assert_eq!(history["entries"][0]["record"]["task_id"], "cmd-ok");

    let out = submit_command(
        dir.path(),
        &json!({"op": "box.task.usage", "friend_id": "alice"}),
        wait,
    )
    .await
    .unwrap();
    let CommandOutcome::Done(usage) = out else {
        panic!("usage was not answered: {out:?}");
    };
    assert_eq!(usage["usage"]["used"], 1);
    assert_eq!(usage["usage"]["limit"], 10);

    // A deferred start runs while the urgent stop command stops its runner.
    let start_body = with_user_confirmation(&json!({
        "op": "box.task.start",
        "friend_id": "alice",
        "task_id": "cmd-stop",
        "timeout_ms": 300_000
    }));
    let dir_for_start = dir.path().to_path_buf();
    let start_task =
        tokio::spawn(async move { submit_command(&dir_for_start, &start_body, wait).await });
    runner.wait_started(2).await;
    let out = submit_command(
        dir.path(),
        &json!({
            "op": "box.task.stop",
            "friend_id": "alice",
            "task_id": "cmd-stop"
        }),
        wait,
    )
    .await
    .unwrap();
    let CommandOutcome::Done(stopped) = out else {
        panic!("stop was not answered: {out:?}");
    };
    assert_eq!(stopped["ok"], true);
    assert_eq!(stopped["outcome"], "stop_requested");
    let out = start_task.await.unwrap().unwrap();
    let CommandOutcome::Done(record) = out else {
        panic!("deferred start was not answered: {out:?}");
    };
    assert_eq!(record["record"]["state"], "stopped");
    assert_eq!(
        runner.kills(),
        vec![("alice".to_string(), "cmd-stop".to_string(), false)]
    );
    daemon.shutdown().await;
}
