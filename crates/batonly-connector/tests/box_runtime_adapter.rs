//! The boxed runtime adapter behind the existing card path: probe gate,
//! task text and attachments in, answer and result files out, limits and
//! stop/cancel through `BoxTasks`.

#![allow(
    clippy::missing_panics_doc,
    clippy::too_many_lines,
    clippy::type_complexity
)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use batonly_connector::box_live::daemon_box_live_with_programs;
use batonly_connector::box_runtime::{BoxAgent, BoxRuntimeRequest, box_adapter_from_tasks};
use batonly_connector::clock::SystemClock;
use batonly_connector::daemon::box_task_run::{
    Attachment, RunRequest, RunnerExit, TaskError, TaskRequest, TaskRunner, TaskState,
};
use batonly_connector::daemon::box_tasks::{BoxTaskProbeGate, BoxTasks};
use batonly_core::a2a::{Message, Part, Role};
use batonly_core::types::Mode;
use tokio::sync::watch;

struct RecordingRunner {
    requests: Mutex<Vec<TaskRequest>>,
    started: AtomicUsize,
    exits: Mutex<HashMap<(String, String), watch::Sender<Option<i32>>>>,
    kills: Mutex<Vec<(String, String, bool)>>,
    hold: bool,
}

impl RecordingRunner {
    fn new(hold: bool) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            started: AtomicUsize::new(0),
            exits: Mutex::new(HashMap::new()),
            kills: Mutex::new(Vec::new()),
            hold,
        })
    }

    fn requests(&self) -> Vec<TaskRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl TaskRunner for RecordingRunner {
    async fn wait(&self, request: RunRequest) -> Result<RunnerExit, TaskError> {
        self.started.fetch_add(1, Ordering::SeqCst);
        let mut attachments = Vec::new();
        for entry in std::fs::read_dir(&request.input_dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_file() {
                attachments.push(Attachment {
                    name: entry.file_name().to_string_lossy().into_owned(),
                    bytes: std::fs::read(entry.path()).unwrap(),
                });
            }
        }
        attachments.sort_by(|a, b| a.name.cmp(&b.name));
        self.requests.lock().unwrap().push(TaskRequest {
            friend_id: request.friend_id.clone(),
            task_id: request.task_id.clone(),
            text: request.text.clone(),
            agent: request.agent.clone(),
            attachments,
            timeout: Duration::ZERO,
        });
        std::fs::create_dir_all(&request.output_dir).unwrap();
        std::fs::write(
            request.output_dir.join("answer.md"),
            format!("answer to: {}", request.text),
        )
        .unwrap();
        std::fs::write(request.output_dir.join("report.txt"), b"report bytes").unwrap();
        if self.hold {
            let (tx, mut rx) = watch::channel(None);
            self.exits
                .lock()
                .unwrap()
                .insert((request.friend_id.clone(), request.task_id.clone()), tx);
            loop {
                if let Some(code) = *rx.borrow_and_update() {
                    return Ok(RunnerExit { code });
                }
                rx.changed()
                    .await
                    .map_err(|_| TaskError::Runner("exit channel closed".to_owned()))?;
            }
        }
        Ok(RunnerExit { code: 0 })
    }

    async fn terminate_group(&self, request: &RunRequest, force: bool) -> Result<(), TaskError> {
        self.kills.lock().unwrap().push((
            request.friend_id.clone(),
            request.task_id.clone(),
            force,
        ));
        let sender = self
            .exits
            .lock()
            .unwrap()
            .get(&(request.friend_id.clone(), request.task_id.clone()))
            .cloned();
        if let Some(sender) = sender {
            sender.send_replace(Some(if force { -9 } else { -15 }));
        }
        Ok(())
    }
}

#[derive(Default)]
struct Gate {
    fail: std::sync::atomic::AtomicBool,
    before: AtomicUsize,
}

#[async_trait]
impl BoxTaskProbeGate for Gate {
    async fn before_task(&self, _request: &TaskRequest) -> Result<(), String> {
        self.before.fetch_add(1, Ordering::SeqCst);
        if self.fail.load(Ordering::SeqCst) {
            Err("probe failed".to_owned())
        } else {
            Ok(())
        }
    }

    async fn agent_updated(&self) -> Result<(), String> {
        Ok(())
    }
}

fn submission(task_id: &str, text: &str) -> batonly_connector::runtime::RuntimeSubmission {
    let peer = "_BgVrUQAQABSoFL7u3fE4uRoh1nd585rFQanIXZMFt4"
        .parse()
        .unwrap();
    batonly_connector::runtime::RuntimeSubmission {
        task_id: task_id.to_owned(),
        agent_id: "shared-agent".to_owned(),
        peer,
        mode: Mode::BHosts,
        runtime_context_id: "ctx-1".to_owned(),
        message: Message {
            message_id: "m-1".to_owned(),
            context_id: Some("ctx-1".to_owned()),
            task_id: None,
            role: Role::User,
            parts: vec![Part::text(text)],
            metadata: None,
            extensions: vec![],
            reference_task_ids: vec![],
        },
        files: vec![batonly_connector::runtime::RuntimeFile {
            filename: Some("note.txt".to_owned()),
            media_type: Some("text/plain".to_owned()),
            bytes: Arc::from(b"hello attachment".as_slice()),
        }],
        accepted_output_modes: vec![],
        continues: None,
        still_live: batonly_connector::runtime::LiveCheck::default(),
    }
}

fn request(temp: &Path, agent: BoxAgent) -> BoxRuntimeRequest {
    let program = temp.join("agent-program");
    std::fs::write(&program, b"#!/bin/sh\nexit 0\n").unwrap();
    BoxRuntimeRequest {
        connector_data_dir: temp.join("connector-data"),
        box_data_dir: temp.join("box-data"),
        real_home: temp.join("home"),
        agent,
        program,
    }
}

async fn wait_terminal(
    adapter: &Arc<dyn batonly_connector::runtime::RuntimeAdapter>,
    handle: &batonly_connector::runtime::RuntimeHandle,
) -> batonly_connector::runtime::RuntimeUpdate {
    for _ in 0..200 {
        let update = adapter.status(handle).await.unwrap();
        if update.state.is_final() {
            return update;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("box adapter task did not finish");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn box_adapter_runs_card_task_through_probe_and_returns_answer_and_file() {
    for (agent, expected) in [
        (BoxAgent::ClaudeCode, "claude-code"),
        (BoxAgent::Codex, "codex"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let runner = RecordingRunner::new(false);
        let gate = Arc::new(Gate::default());
        let tasks = Arc::new(
            BoxTasks::from_runner(
                temp.path().join("state"),
                runner.clone(),
                Arc::new(SystemClock),
            )
            .with_probe_gate(gate.clone()),
        );
        let request = request(temp.path(), agent);
        let adapter = box_adapter_from_tasks(Arc::clone(&tasks), &request).unwrap();
        assert_eq!(adapter.info().kind, "boxed");
        let handle = adapter
            .submit(submission("task-1", "please read the note"))
            .await
            .unwrap();
        let done = wait_terminal(&adapter, &handle).await;
        assert_eq!(
            done.state,
            batonly_connector::runtime::RuntimeState::Completed
        );
        assert_eq!(gate.before.load(Ordering::SeqCst), 1);
        assert_eq!(done.artifacts.len(), 2);
        assert_eq!(done.artifacts[0].artifact_id, "answer");
        assert_eq!(
            done.artifacts[0].parts[0].text.as_deref(),
            Some("answer to: please read the note")
        );
        assert_eq!(done.artifacts[1].name.as_deref(), Some("report.txt"));
        let raw = done.artifacts[1].parts[0].raw.as_deref().unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(raw)
            .unwrap();
        assert_eq!(bytes, b"report bytes");
        let requests = runner.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].text, "please read the note");
        assert_eq!(requests[0].agent.as_deref(), Some(expected));
        assert_eq!(requests[0].attachments.len(), 1);
        assert_eq!(requests[0].attachments[0].name, "note.txt");
        assert_eq!(requests[0].attachments[0].bytes, b"hello attachment");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn box_adapter_probe_failure_blocks_before_runner_and_uses_no_slot() {
    let temp = tempfile::tempdir().unwrap();
    let runner = RecordingRunner::new(false);
    let gate = Arc::new(Gate::default());
    gate.fail.store(true, Ordering::SeqCst);
    let tasks = Arc::new(
        BoxTasks::from_runner(
            temp.path().join("state"),
            runner.clone(),
            Arc::new(SystemClock),
        )
        .with_probe_gate(gate.clone()),
    );
    let request = request(temp.path(), BoxAgent::ClaudeCode);
    let adapter = box_adapter_from_tasks(Arc::clone(&tasks), &request).unwrap();
    let handle = adapter
        .submit(submission("blocked-1", "should not run"))
        .await
        .unwrap();
    let done = wait_terminal(&adapter, &handle).await;
    assert!(matches!(
        done.state,
        batonly_connector::runtime::RuntimeState::Failed(_)
    ));
    assert_eq!(gate.before.load(Ordering::SeqCst), 1);
    assert_eq!(runner.requests().len(), 0);
    assert_eq!(
        tasks
            .usage(&submission("x", "x").peer.to_string())
            .unwrap()
            .used,
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn box_adapter_cancel_stops_the_registered_runner() {
    let temp = tempfile::tempdir().unwrap();
    let runner = RecordingRunner::new(true);
    let gate = Arc::new(Gate::default());
    let tasks = Arc::new(
        BoxTasks::from_runner(
            temp.path().join("state"),
            runner.clone(),
            Arc::new(SystemClock),
        )
        .with_probe_gate(gate),
    );
    let request = request(temp.path(), BoxAgent::ClaudeCode);
    let adapter = box_adapter_from_tasks(Arc::clone(&tasks), &request).unwrap();
    let handle = adapter
        .submit(submission("cancel-1", "hold"))
        .await
        .unwrap();
    for _ in 0..100 {
        if runner.started.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(runner.started.load(Ordering::SeqCst), 1);
    let outcome = adapter.cancel(&handle).await.unwrap();
    assert!(outcome.runtime_stopped);
    let done = wait_terminal(&adapter, &handle).await;
    assert_eq!(
        done.state,
        batonly_connector::runtime::RuntimeState::Canceled
    );
    let kills = runner.kills.lock().unwrap().clone();
    assert_eq!(kills.len(), 1);
    assert!(!kills[0].2, "graceful stop first");
    assert_eq!(
        tasks
            .history(&submission("x", "x").peer.to_string())
            .unwrap()[0]
            .state(),
        TaskState::Stopped
    );
}

#[test]
fn live_box_uses_the_app_data_root_for_signin_and_skills() {
    let temp = tempfile::tempdir().unwrap();
    let real_home = temp.path().join("home");
    let app = temp.path().join("batonly");
    std::fs::create_dir_all(&real_home).unwrap();
    let claude = temp.path().join("claude");
    let codex = temp.path().join("codex");
    std::fs::write(&claude, b"#!/bin/sh\n").unwrap();
    std::fs::write(&codex, b"#!/bin/sh\n").unwrap();
    let live = daemon_box_live_with_programs(&real_home, &app, Some(claude), Some(codex))
        .expect("live box wiring builds with both agents");
    // K-2: the sharing-only signin folder, not the isolated settings home.
    assert!(app.join("sharing/claude-code/owner/signin").is_dir());
    assert!(app.join("sharing/codex/owner/signin").is_dir());
    // Skills switches live at the app root, not a connector-local box-skills dir.
    assert!(!app.join("box-skills").exists());
    let _ = live.runner;
    let _ = live.probe_gate;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn box_adapter_erase_friend_removes_task_data_and_sessions_only_for_that_friend() {
    use batonly_connector::daemon::box_task_run::TaskState as RunState;
    let temp = tempfile::tempdir().unwrap();
    let runner = RecordingRunner::new(false);
    let state = temp.path().join("state");
    let tasks = Arc::new(BoxTasks::from_runner(&state, runner, Arc::new(SystemClock)));
    let request = request(temp.path(), BoxAgent::ClaudeCode);
    let adapter = box_adapter_from_tasks(Arc::clone(&tasks), &request).unwrap();
    let peer = submission("x", "x").peer;
    let friend_id = peer.to_string();
    let other = "bob";

    let other = other.to_owned();
    for (friend, task) in [
        (friend_id.clone(), "a1"),
        (friend_id.clone(), "a2"),
        (other.clone(), "b1"),
    ] {
        let request = TaskRequest {
            friend_id: friend,
            task_id: task.to_owned(),
            text: "hello".to_owned(),
            agent: None,
            attachments: Vec::new(),
            timeout: Duration::from_secs(5),
        };
        let record = tasks.start(request).await.unwrap();
        assert_eq!(record.state, RunState::Succeeded);
    }
    let box_root = request.box_data_dir.clone();
    for agent in ["claude-code", "codex"] {
        let base = box_root.join("box-sessions").join(agent);
        for friend in [&friend_id, &other] {
            let settings = base.join(friend).join("task-1/settings");
            std::fs::create_dir_all(&settings).unwrap();
            std::fs::write(settings.join("agent.txt"), friend.as_bytes()).unwrap();
        }
    }
    for path in [
        "sharing/claude-code/owner/signin",
        "switched-on/claude-code/skill.md",
        "box-probes/reports/report.json",
    ] {
        let path = box_root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"owner").unwrap();
    }

    adapter
        .erase_friend_sessions(&peer, &[], true)
        .await
        .unwrap();

    assert_eq!(tasks.history(&friend_id).unwrap().len(), 0);
    let run_root = state.join("run/friends");
    assert!(!run_root.join(&friend_id).exists());
    // The other friend's task data and sessions stay.
    assert!(run_root.join(&other).join("records/b1.json").is_file());
    assert!(run_root.join(&other).join("results").is_dir());
    assert_eq!(tasks.history(&other).unwrap().len(), 1);
    for agent in ["claude-code", "codex"] {
        let base = box_root.join("box-sessions").join(agent);
        assert!(!base.join(&friend_id).exists());
        assert!(
            base.join(&other)
                .join("task-1/settings/agent.txt")
                .is_file()
        );
    }
    // Owner-level sign-in, switched-on skills and probe reports stay.
    for path in [
        "sharing/claude-code/owner/signin",
        "switched-on/claude-code/skill.md",
        "box-probes/reports/report.json",
    ] {
        assert!(box_root.join(path).is_file(), "{path} stays");
    }
}
