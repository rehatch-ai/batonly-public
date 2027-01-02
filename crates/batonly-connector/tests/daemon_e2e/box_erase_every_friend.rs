//! Erasing a friend's boxed task data and session settings at each exit:
//! Remove, "Forget this browser", and the end of access. Another friend's
//! box data and the owner's sign-in, skills and probe reports stay.

use super::*;
use std::path::PathBuf;

use batonly_connector::box_runtime::{BoxAgent, BoxRuntimeRequest, box_adapter_from_tasks};
use batonly_connector::daemon::box_task_run::{
    RunRequest, RunnerExit, TaskError, TaskRequest, TaskRunner,
};
use batonly_connector::daemon::box_tasks::BoxTasks;

const OWNER_FILES: [&str; 4] = [
    "sharing/claude-code/owner/sign-in.json",
    "switched-on/claude-code/skill.md",
    "skills-switches/claude-code.json",
    "box-probes/reports/report.json",
];

struct EchoRunner;

#[async_trait::async_trait]
impl TaskRunner for EchoRunner {
    async fn wait(&self, request: RunRequest) -> Result<RunnerExit, TaskError> {
        std::fs::create_dir_all(&request.output_dir)?;
        std::fs::write(
            request.output_dir.join("answer.md"),
            format!("answer for {}", request.text),
        )?;
        Ok(RunnerExit { code: 0 })
    }

    async fn terminate_group(&self, _request: &RunRequest, _force: bool) -> Result<(), TaskError> {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Exit {
    Remove,
    Forget,
    AccessEnd,
}

#[cfg(unix)]
fn make_dirs_owner_only(root: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&dir) else {
            continue;
        };
        let mode = if meta.is_dir() { 0o700 } else { 0o600 };
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode));
        if meta.is_dir()
            && let Ok(entries) = std::fs::read_dir(&dir)
        {
            for entry in entries.flatten() {
                stack.push(entry.path());
            }
        }
    }
}

fn write_owner_data(box_root: &Path) {
    for rel in OWNER_FILES {
        let path = box_root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"owner data").unwrap();
    }
}

fn write_friend_sessions(box_root: &Path, friend_id: &str, marker: &str) {
    for agent in ["claude-code", "codex"] {
        let settings = box_root
            .join("box-sessions")
            .join(agent)
            .join(friend_id)
            .join("task-1/settings");
        std::fs::create_dir_all(&settings).unwrap();
        std::fs::write(settings.join("note.txt"), marker.as_bytes()).unwrap();
    }
}

fn friend_sessions_dir(box_root: &Path, friend_id: &str) -> PathBuf {
    box_root
        .join("box-sessions")
        .join("claude-code")
        .join(friend_id)
}

async fn run_tasks(tasks: &BoxTasks, friend_id: &str, task_ids: &[&str]) {
    for task_id in task_ids {
        let record = tasks
            .start(TaskRequest {
                friend_id: friend_id.to_owned(),
                task_id: (*task_id).to_owned(),
                text: format!("task {task_id}"),
                agent: None,
                attachments: Vec::new(),
                timeout: Duration::from_secs(5),
            })
            .await
            .unwrap();
        assert_eq!(
            record.state,
            batonly_connector::daemon::box_task_run::TaskState::Succeeded,
            "{task_id}"
        );
    }
}

async fn settled(h: &batonly_connector::daemon::DaemonHandle) {
    let want = h.expiry_runs() + 2;
    until_b("two expiry passes", || h.expiry_runs() >= want).await;
}

fn let_in_by_link(b_dir: &Path, h: &batonly_connector::daemon::DaemonHandle, peer: &DeviceId) {
    let dir = DataDir::new(b_dir);
    let mut s = dir.load_peer(peer).unwrap().unwrap();
    s.record.joined_by_link = true;
    dir.save_peer(&s).unwrap();
    h.reload_peers();
}

fn write_box_setup(box_root: &Path, program: &Path) {
    std::fs::create_dir_all(box_root).unwrap();
    std::fs::write(program, b"#!/bin/sh\nexit 0\n").unwrap();
    let setup = serde_json::json!({
        "version": 1, "completed": true, "agent": "claude-code", "program": program,
        "words_version": batonly_box_setup::SHARING_STEP_WORDS_VERSION,
        "words": batonly_box_setup::SHARING_STEP_WORDS,
        "tick": batonly_box_setup::SHARING_STEP_TICK
    });
    std::fs::write(box_root.join("box-setup.json"), setup.to_string()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o700)).unwrap();
        make_dirs_owner_only(box_root);
    }
}

async fn boxed_friend_exit(exit: Exit, tag: &str) {
    watchdog();
    let relay = relay_with_blobs().await;
    let (b_dir, a_dir, c_dir) = (
        scratch(&format!("{tag}-b")),
        scratch(&format!("{tag}-a")),
        scratch(&format!("{tag}-c")),
    );
    let (b_id, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let (_, c_id) = pair(&relay, &b_dir, &c_dir).await;
    let a_friend = a_id.to_string();
    let c_friend = c_id.to_string();
    let box_root = b_dir.join("box-data");
    let state_dir = b_dir.join("connector/box-tasks");
    let clock = ManualClock::new(Timestamp::now());
    let tasks = Arc::new(BoxTasks::from_runner(
        &state_dir,
        Arc::new(EchoRunner),
        Arc::new(clock.clone()),
    ));
    let program = b_dir.join("box-program");
    write_box_setup(&box_root, &program);
    let request = BoxRuntimeRequest {
        connector_data_dir: b_dir.to_path_buf(),
        box_data_dir: box_root.clone(),
        real_home: scratch(&format!("{tag}-home")).to_path_buf(),
        agent: BoxAgent::ClaudeCode,
        program,
    };
    let adapter = box_adapter_from_tasks(Arc::clone(&tasks), &request).unwrap();
    let mut opts = DaemonOptions::new(b_dir.to_path_buf(), agents(), adapter);
    opts.tick = Duration::from_millis(100);
    opts.orchestrator.ready_poll = Duration::from_millis(10);
    opts.clock = Arc::new(clock.clone());
    opts.sharing.multiple_requesters = true;
    let daemon = Daemon::start(opts).unwrap();
    assert!(daemon.wait_ready(T).await && daemon.wait_connected(T).await);
    let h = daemon.handle();
    let spec_a = if exit == Exit::AccessEnd {
        GrantSpec {
            expires_at: Some(clock.now().plus_seconds(60)),
            ..auto_spec()
        }
    } else {
        auto_spec()
    };
    h.issue_tied(&a_id, &spec_a).await.unwrap();
    h.issue_tied(&c_id, &auto_spec()).await.unwrap();
    let_in_by_link(&b_dir, &h, &a_id);
    let_in_by_link(&b_dir, &h, &c_id);

    run_tasks(&tasks, &a_friend, &["a1", "a2"]).await;
    run_tasks(&tasks, &c_friend, &["c1"]).await;
    write_friend_sessions(&box_root, &a_friend, "friend-a-settings");
    write_friend_sessions(&box_root, &c_friend, "friend-c-settings");
    write_owner_data(&box_root);
    let run_root = state_dir.join("run/friends");
    let history_root = state_dir.join("task-history");
    assert!(run_root.join(&a_friend).join("records/a1.json").is_file());
    assert!(
        run_root
            .join(&a_friend)
            .join("results/a1/answer.md")
            .is_file()
    );
    assert!(history_root.join(&a_friend).join("a1.json").is_file());
    assert!(friend_sessions_dir(&box_root, &a_friend).is_dir());

    match exit {
        Exit::Remove => {
            h.unpair(&a_id).await.unwrap();
        }
        Exit::Forget => {
            let mut a = A::open(&a_dir).await;
            let (a_key, b_enc) = a_keys(&a_dir, &b_id);
            let remove = seal_to(&a_key, &b_id, &b_enc, 10_000, "pair.remove", json!({}));
            a.client.push(&remove, None).await.unwrap();
            until_b("friend forgotten", || {
                DataDir::new(&b_dir).load_peer(&a_id).unwrap().is_none()
            })
            .await;
        }
        Exit::AccessEnd => {
            clock.advance(120);
            runs(&h, 2).await;
            assert!(DataDir::new(&b_dir).load_peer(&a_id).unwrap().is_some());
        }
    }
    if exit != Exit::AccessEnd {
        until_b("friend forgotten", || {
            DataDir::new(&b_dir).load_peer(&a_id).unwrap().is_none()
        })
        .await;
    }
    settled(&h).await;
    until_b("box erase settled", || {
        tasks.history(&a_friend).unwrap().is_empty()
            && !run_root.join(&a_friend).exists()
            && !friend_sessions_dir(&box_root, &a_friend).exists()
            && !box_root.join("box-sessions/codex").join(&a_friend).exists()
            && h.wire()
                .meta_prefixed("friend_erase_sessions/")
                .unwrap()
                .is_empty()
    })
    .await;
    daemon.shutdown().await;

    // The erased friend's box task records, results, history and settings
    // are gone from both session agent folders.
    assert!(!run_root.join(&a_friend).exists());
    assert!(!history_root.join(&a_friend).exists());
    assert_eq!(tasks.history(&a_friend).unwrap().len(), 0);
    for agent in ["claude-code", "codex"] {
        assert!(
            !box_root
                .join("box-sessions")
                .join(agent)
                .join(&a_friend)
                .exists()
        );
    }
    // The other friend's box task data and sessions stay.
    assert!(run_root.join(&c_friend).join("records/c1.json").is_file());
    assert!(
        run_root
            .join(&c_friend)
            .join("results/c1/answer.md")
            .is_file()
    );
    assert_eq!(tasks.history(&c_friend).unwrap().len(), 1);
    for agent in ["claude-code", "codex"] {
        assert!(
            box_root
                .join("box-sessions")
                .join(agent)
                .join(&c_friend)
                .join("task-1/settings/note.txt")
                .is_file()
        );
    }
    // Owner-level sign-in, switched-on skills and probe reports stay.
    for rel in OWNER_FILES {
        assert!(box_root.join(rel).is_file(), "{rel} stays");
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remove_erases_box_task_data_and_sessions_for_the_friend_only() {
    Box::pin(boxed_friend_exit(Exit::Remove, "box-erase-rm")).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forget_this_browser_erases_box_task_data_and_sessions_for_the_friend_only() {
    Box::pin(boxed_friend_exit(Exit::Forget, "box-erase-fg")).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_end_of_access_erases_box_task_data_and_sessions_for_the_friend_only() {
    Box::pin(boxed_friend_exit(Exit::AccessEnd, "box-erase-end")).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn box_task_service_erase_runs_from_the_daemon_without_a_boxed_adapter() {
    watchdog();
    let relay = relay_with_blobs().await;
    let (b_dir, a_dir, c_dir) = (
        scratch("box-tasks-erase-b"),
        scratch("box-tasks-erase-a"),
        scratch("box-tasks-erase-c"),
    );
    let (_, a_id) = pair(&relay, &b_dir, &a_dir).await;
    let (_, c_id) = pair(&relay, &b_dir, &c_dir).await;
    let a_friend = a_id.to_string();
    let c_friend = c_id.to_string();
    let fake = FakeAdapter::new(
        openclaw_like(),
        Arc::new(batonly_connector::clock::SystemClock),
    );
    let mut opts = DaemonOptions::new(b_dir.to_path_buf(), agents(), Arc::new(fake));
    opts.tick = Duration::from_millis(100);
    opts.orchestrator.ready_poll = Duration::from_millis(10);
    opts.sharing.multiple_requesters = true;
    opts.box_task_runner = Some(Arc::new(EchoRunner));
    let daemon = Daemon::start(opts).unwrap();
    assert!(daemon.wait_ready(T).await && daemon.wait_connected(T).await);
    let h = daemon.handle();
    h.issue_tied(&a_id, &auto_spec()).await.unwrap();
    h.issue_tied(&c_id, &auto_spec()).await.unwrap();
    h.box_task_start(TaskRequest {
        friend_id: a_friend.clone(),
        task_id: "a1".into(),
        text: "hello a".into(),
        agent: None,
        attachments: Vec::new(),
        timeout: Duration::from_secs(5),
    })
    .await
    .unwrap();
    h.box_task_start(TaskRequest {
        friend_id: c_friend.clone(),
        task_id: "c1".into(),
        text: "hello c".into(),
        agent: None,
        attachments: Vec::new(),
        timeout: Duration::from_secs(5),
    })
    .await
    .unwrap();
    let box_root = b_dir.clone();
    write_friend_sessions(&box_root, &a_friend, "a-settings");
    write_friend_sessions(&box_root, &c_friend, "c-settings");
    write_owner_data(&box_root);
    make_dirs_owner_only(&b_dir);
    let state_dir = b_dir.join("connector/box-tasks");
    assert!(
        state_dir
            .join("run/friends")
            .join(&a_friend)
            .join("records/a1.json")
            .is_file()
    );
    assert!(
        state_dir
            .join("task-history")
            .join(&a_friend)
            .join("a1.json")
            .is_file()
    );

    h.unpair(&a_id).await.unwrap();
    until_b("friend forgotten", || {
        DataDir::new(&b_dir).load_peer(&a_id).unwrap().is_none()
    })
    .await;
    settled(&h).await;
    until_b("box data erased", || {
        !state_dir.join("run/friends").join(&a_friend).exists()
            && !state_dir.join("task-history").join(&a_friend).exists()
            && !friend_sessions_dir(&box_root, &a_friend).exists()
            && !box_root.join("box-sessions/codex").join(&a_friend).exists()
            && h.wire()
                .meta_prefixed("friend_erase_sessions/")
                .unwrap()
                .is_empty()
    })
    .await;
    assert_eq!(h.box_task_history(&a_friend).unwrap().len(), 0);
    assert_eq!(h.box_task_history(&c_friend).unwrap().len(), 1);
    assert!(
        state_dir
            .join("run/friends")
            .join(&c_friend)
            .join("records/c1.json")
            .is_file()
    );
    for agent in ["claude-code", "codex"] {
        assert!(
            box_root
                .join("box-sessions")
                .join(agent)
                .join(&c_friend)
                .join("task-1/settings/note.txt")
                .is_file()
        );
    }
    for rel in OWNER_FILES {
        assert!(box_root.join(rel).is_file(), "{rel} stays");
    }
    daemon.shutdown().await;
}
