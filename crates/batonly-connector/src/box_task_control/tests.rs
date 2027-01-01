use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use batonly_core::types::Timestamp;
use tokio::sync::watch;

use super::*;
use crate::clock::ManualClock;
use crate::daemon::box_task_run::{Attachment, RunRequest, RunnerExit, TaskRunner};

const DAY: i64 = 20_000;

// The Phase 3 box host is supported on macOS and Linux, not Windows;
// Windows is kept building this test module without these Unix-only cases.
#[cfg_attr(windows, allow(dead_code))]
enum Script {
    Output { path: String, bytes: Vec<u8> },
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
        tokio::time::timeout(Duration::from_secs(2), rx.wait_for(|n| *n >= count))
            .await
            .expect("fake runner did not start in time")
            .expect("fake runner start channel closed");
    }

    fn release(&self, code: i32) {
        let senders = self
            .exits
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for sender in senders {
            sender.send_replace(Some(code));
        }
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
            Script::Output { path, bytes } => {
                let dest = request.output_dir.join(path);
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&dest, bytes)?;
                self.started.send_modify(|n| *n += 1);
                Ok(RunnerExit { code: 0 })
            }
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

struct Fixture {
    root: tempfile::TempDir,
    control: BoxTaskControl,
    clock: ManualClock,
    runner: Arc<FakeRunner>,
    task_run: BoxTaskRun,
}

fn fixture(policy: TaskPolicy, scripts: Vec<Script>) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let runner = FakeRunner::new(scripts);
    let task_run = BoxTaskRun::new(root.path().join("run"), runner.clone());
    let clock = ManualClock::new(Timestamp::from_unix_millis(DAY * MS_PER_DAY + 1000));
    let control = BoxTaskControl::with_clock_and_policy(
        root.path().join("state"),
        task_run.clone(),
        Arc::new(clock.clone()),
        policy,
    );
    Fixture {
        root,
        control,
        clock,
        runner,
        task_run,
    }
}

fn policy_with_daily(limit: u32) -> TaskPolicy {
    TaskPolicy {
        daily_task_limit: Some(limit),
        ..TaskPolicy::default()
    }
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

#[tokio::test]
async fn defaults_are_on_and_default_limits_refuse_without_running() {
    assert_eq!(
        TaskPolicy::default().daily_task_limit,
        Some(DEFAULT_DAILY_TASK_LIMIT)
    );
    assert_eq!(
        TaskPolicy::default().max_task_duration,
        DEFAULT_MAX_TASK_DURATION
    );
    assert!(!DEFAULT_MAX_TASK_DURATION.is_zero());

    let fx = fixture(
        TaskPolicy::default(),
        (0..DEFAULT_DAILY_TASK_LIMIT)
            .map(|_| Script::Exit(0))
            .collect(),
    );
    assert_eq!(fx.control.policy(), TaskPolicy::default());

    // Per-task limit is on by default: too long and zero timeouts refuse
    // before anything runs or uses a slot.
    let oversized = DEFAULT_MAX_TASK_DURATION + Duration::from_secs(1);
    let err = fx
        .control
        .run(request("alice", "too-long", oversized))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "task_time_limit_exceeded");
    assert!(matches!(
        err,
        TaskControlError::Refused(TaskRefusal::TaskTimeLimitExceeded { .. })
    ));
    let err = fx
        .control
        .run(request("alice", "zero-timeout", Duration::ZERO))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "invalid_task_time_limit");
    assert_eq!(fx.runner.starts(), 0);
    assert_eq!(fx.control.history("alice").unwrap(), Vec::new());

    // Daily limit is on by default: exactly the default allowance runs.
    for index in 0..DEFAULT_DAILY_TASK_LIMIT {
        let record = fx
            .control
            .run(request(
                "alice",
                &format!("task-{index}"),
                Duration::from_secs(1),
            ))
            .await
            .unwrap();
        assert_eq!(record.state, TaskState::Succeeded);
    }
    let err = fx
        .control
        .run(request("alice", "task-over", Duration::from_secs(1)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "daily_limit_reached");
    match &err {
        TaskControlError::Refused(TaskRefusal::DailyLimitReached { day, limit, used }) => {
            assert_eq!(*day, DAY);
            assert_eq!(*limit, DEFAULT_DAILY_TASK_LIMIT);
            assert_eq!(*used, DEFAULT_DAILY_TASK_LIMIT);
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(fx.runner.starts(), DEFAULT_DAILY_TASK_LIMIT as usize);
    assert!(
        fx.control
            .history_entry("alice", "task-over")
            .unwrap()
            .is_none()
    );
    let usage = fx.control.daily_usage("alice").unwrap();
    assert_eq!(usage.day, DAY);
    assert_eq!(usage.used, DEFAULT_DAILY_TASK_LIMIT);
    assert_eq!(usage.remaining, Some(0));
    assert!(usage.is_reached());
}

#[tokio::test]
async fn failed_stopped_and_timed_out_tasks_keep_their_daily_slot() {
    let fx = fixture(
        policy_with_daily(3),
        vec![Script::Exit(7), Script::Wait, Script::Wait],
    );

    let failed = fx
        .control
        .run(request("alice", "failed", Duration::from_secs(5)))
        .await
        .unwrap();
    assert_eq!(failed.state, TaskState::Failed);
    assert_eq!(failed.exit_code, Some(7));

    let stop_control = fx.control.clone();
    let stop_handle = tokio::spawn(async move {
        stop_control
            .run(request("alice", "stopped", Duration::from_secs(5)))
            .await
    });
    fx.runner.wait_started(2).await;
    assert_eq!(
        fx.control.cancel("alice", "stopped").unwrap(),
        StopOutcome::StopRequested
    );
    let stopped = stop_handle.await.unwrap().unwrap();
    assert_eq!(stopped.state, TaskState::Stopped);

    let timed_out = fx
        .control
        .run(request("alice", "timed-out", Duration::from_millis(30)))
        .await
        .unwrap();
    assert_eq!(timed_out.state, TaskState::TimedOut);

    let err = fx
        .control
        .run(request("alice", "over-limit", Duration::from_secs(5)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "daily_limit_reached");
    assert_eq!(fx.runner.starts(), 3);

    let entries = fx.control.history("alice").unwrap();
    assert_eq!(entries.len(), 3);
    let states = entries
        .iter()
        .map(TaskHistoryEntry::state)
        .collect::<Vec<_>>();
    assert!(states.contains(&TaskState::Failed));
    assert!(states.contains(&TaskState::Stopped));
    assert!(states.contains(&TaskState::TimedOut));
    assert!(entries.iter().all(TaskHistoryEntry::is_terminal));
    assert_eq!(fx.control.daily_usage("alice").unwrap().remaining, Some(0));
}

#[tokio::test]
async fn daily_limit_resets_at_utc_midnight_and_is_per_friend() {
    let fx = fixture(
        policy_with_daily(1),
        vec![Script::Exit(0), Script::Exit(0), Script::Exit(0)],
    );
    // One second before UTC midnight of DAY, so the next task crosses a day.
    fx.clock.set(Timestamp::from_unix_millis(
        DAY * MS_PER_DAY + MS_PER_DAY - 1000,
    ));

    fx.control
        .run(request("alice", "a1", Duration::from_secs(1)))
        .await
        .unwrap();
    let err = fx
        .control
        .run(request("alice", "a2", Duration::from_secs(1)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "daily_limit_reached");

    // Bob has his own daily allowance.
    fx.control
        .run(request("bob", "b1", Duration::from_secs(1)))
        .await
        .unwrap();
    let err = fx
        .control
        .run(request("bob", "b2", Duration::from_secs(1)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "daily_limit_reached");

    fx.clock.advance(1);
    let usage = fx.control.daily_usage("alice").unwrap();
    assert_eq!(usage.day, DAY + 1);
    assert_eq!(usage.used, 0);
    assert_eq!(usage.remaining, Some(1));

    fx.control
        .run(request("alice", "a2", Duration::from_secs(1)))
        .await
        .unwrap();
    let usage = fx.control.daily_usage("alice").unwrap();
    assert_eq!(usage.day, DAY + 1);
    assert_eq!(usage.used, 1);
    assert_eq!(usage.remaining, Some(0));

    let entries = fx.control.history("alice").unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].task_id(), "a2");
    assert_eq!(entries[0].day, DAY + 1);
    assert_eq!(entries[1].task_id(), "a1");
    assert_eq!(entries[1].day, DAY);
}

// Phase 3 box task runs are supported on macOS and Linux only; Windows is
// not a supported box host (the task-run path separators differ there).
#[cfg(unix)]
#[tokio::test]
async fn history_keeps_the_x5_record_shape_and_survives_restart() {
    let fx = fixture(
        policy_with_daily(2),
        vec![
            Script::Output {
                path: "nested/report.txt".to_string(),
                bytes: b"hello from task".to_vec(),
            },
            Script::Exit(0),
        ],
    );
    let mut first = request("alice", "task-a", Duration::from_secs(5));
    first.attachments.push(Attachment {
        name: "notes.txt".to_string(),
        bytes: b"attached notes".to_vec(),
    });
    let record = fx.control.run(first).await.unwrap();
    assert_eq!(record.state, TaskState::Succeeded);
    assert_eq!(record.exit_code, Some(0));
    assert_eq!(record.input_files, vec!["notes.txt"]);
    assert_eq!(record.result_files, vec!["nested/report.txt"]);

    let entry = fx
        .control
        .history_entry("alice", "task-a")
        .unwrap()
        .expect("task-a is in history");
    assert_eq!(entry.record, record);
    assert_eq!(entry.day, DAY);
    assert_eq!(entry.admitted_at_ms, DAY * MS_PER_DAY + 1000);
    assert_eq!(entry.completed_at_ms, Some(DAY * MS_PER_DAY + 1000));
    assert!(entry.is_terminal());
    assert_eq!(entry.friend_id(), "alice");
    assert_eq!(fx.control.history_entry("alice", "missing").unwrap(), None);

    fx.clock.advance(10);
    fx.control
        .run(request("alice", "task-b", Duration::from_secs(5)))
        .await
        .unwrap();
    fx.control
        .run(request("bob", "task-a", Duration::from_secs(5)))
        .await
        .unwrap();
    let entries = fx.control.history("alice").unwrap();
    assert_eq!(
        entries
            .iter()
            .map(TaskHistoryEntry::task_id)
            .collect::<Vec<_>>(),
        vec!["task-b", "task-a"]
    );
    assert_eq!(fx.control.history("bob").unwrap().len(), 1);

    // A new controller over the same state folder sees the same history and
    // the same spent daily slots: a restart is not a reset.
    let restarted = BoxTaskControl::with_clock_and_policy(
        fx.control.history_dir().parent().unwrap(),
        fx.task_run.clone(),
        Arc::new(fx.clock.clone()),
        policy_with_daily(2),
    );
    let entries_after = restarted.history("alice").unwrap();
    assert_eq!(entries_after, entries);
    let err = restarted
        .run(request("alice", "task-c", Duration::from_secs(1)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "daily_limit_reached");
    assert_eq!(restarted.daily_usage("alice").unwrap().used, 2);
}

#[tokio::test]
async fn concurrent_admissions_reserve_daily_slots_atomically() {
    let fx = fixture(policy_with_daily(2), vec![Script::Wait, Script::Wait]);
    let mut handles = Vec::new();
    for index in 0..5 {
        let control = fx.control.clone();
        handles.push(tokio::spawn(async move {
            control
                .run(request(
                    "alice",
                    &format!("concurrent-{index}"),
                    Duration::from_secs(5),
                ))
                .await
        }));
    }
    fx.runner.wait_started(2).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    fx.runner.release(0);

    let mut succeeded = 0;
    let mut refused = 0;
    for handle in handles {
        match tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("concurrent task timed out")
            .unwrap()
        {
            Ok(record) => {
                assert_eq!(record.state, TaskState::Succeeded);
                succeeded += 1;
            }
            Err(err) => {
                assert_eq!(err.code(), "daily_limit_reached");
                refused += 1;
            }
        }
    }
    assert_eq!(succeeded, 2);
    assert_eq!(refused, 3);
    assert_eq!(fx.runner.starts(), 2);
    assert_eq!(fx.control.history("alice").unwrap().len(), 2);
    let usage = fx.control.daily_usage("alice").unwrap();
    assert_eq!(usage.used, 2);
    assert_eq!(usage.remaining, Some(0));
}

#[tokio::test]
async fn stop_cancel_kill_are_typed_and_unknown_is_not_running() {
    let fx = fixture(policy_with_daily(10), vec![Script::Wait, Script::Wait]);

    let stop_control = fx.control.clone();
    let stop_handle = tokio::spawn(async move {
        stop_control
            .run(request("alice", "stop-me", Duration::from_secs(5)))
            .await
    });
    fx.runner.wait_started(1).await;
    let outcome = fx.control.cancel("alice", "stop-me").unwrap();
    assert_eq!(outcome, StopOutcome::StopRequested);
    assert_eq!(outcome.code(), "stop_requested");
    assert_eq!(outcome.kind(), StopKind::Stop);
    let stopped = stop_handle.await.unwrap().unwrap();
    assert_eq!(stopped.state, TaskState::Stopped);
    assert_eq!(
        fx.control
            .history_entry("alice", "stop-me")
            .unwrap()
            .unwrap()
            .state(),
        TaskState::Stopped
    );
    assert_eq!(
        fx.runner.kills(),
        vec![("alice".to_string(), "stop-me".to_string(), false)]
    );

    let kill_control = fx.control.clone();
    let kill_handle = tokio::spawn(async move {
        kill_control
            .run(request("alice", "kill-me", Duration::from_secs(5)))
            .await
    });
    fx.runner.wait_started(2).await;
    let outcome = fx.control.kill("alice", "kill-me").unwrap();
    assert_eq!(outcome, StopOutcome::KillRequested);
    assert_eq!(outcome.code(), "kill_requested");
    let killed = kill_handle.await.unwrap().unwrap();
    assert_eq!(killed.state, TaskState::Killed);
    assert_eq!(
        fx.control
            .history_entry("alice", "kill-me")
            .unwrap()
            .unwrap()
            .state(),
        TaskState::Killed
    );
    assert_eq!(
        fx.runner.kills(),
        vec![
            ("alice".to_string(), "stop-me".to_string(), false),
            ("alice".to_string(), "kill-me".to_string(), true),
        ]
    );

    let err = fx.control.stop("alice", "never-started").unwrap_err();
    assert_eq!(err.code(), "task_not_running");
    assert!(matches!(err, TaskControlError::TaskNotRunning(_)));
    let err = fx.control.stop("alice", "stop-me").unwrap_err();
    assert_eq!(err.code(), "task_not_running");
    let err = fx.control.stop("../escape", "stop-me").unwrap_err();
    assert_eq!(err.code(), "invalid_name");
    let err = fx.control.stop("alice", "../escape").unwrap_err();
    assert_eq!(err.code(), "invalid_name");
}

#[tokio::test]
async fn x5_rejections_and_bad_ids_do_not_use_a_daily_slot_or_bypass_it() {
    let fx = fixture(policy_with_daily(1), vec![Script::Exit(0), Script::Exit(0)]);

    let mut bad = request("alice", "bad-attachment", Duration::from_secs(1));
    bad.attachments.push(Attachment {
        name: "../escape".to_string(),
        bytes: b"nope".to_vec(),
    });
    let err = fx.control.run(bad).await.unwrap_err();
    assert_eq!(err.code(), "unsafe_path");
    assert_eq!(fx.runner.starts(), 0);
    assert_eq!(fx.control.history("alice").unwrap(), Vec::new());
    assert_eq!(fx.control.daily_usage("alice").unwrap().used, 0);

    let err = fx
        .control
        .run(request("../escape", "task", Duration::from_secs(1)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "invalid_name");
    let err = fx
        .control
        .run(request("alice", "bad/id", Duration::from_secs(1)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "invalid_name");
    assert_eq!(fx.runner.starts(), 0);

    fx.control
        .run(request("alice", "the-one-slot", Duration::from_secs(1)))
        .await
        .unwrap();
    // Reusing an existing task id is refused even when it would also hit the
    // daily limit, and the runner is never called again.
    let err = fx
        .control
        .run(request("alice", "the-one-slot", Duration::from_secs(1)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "task_exists");
    let err = fx
        .control
        .run(request("alice", "another", Duration::from_secs(1)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "daily_limit_reached");
    assert_eq!(fx.runner.starts(), 1);
}

#[tokio::test]
async fn post_execution_record_error_keeps_the_daily_slot() {
    let fx = fixture(policy_with_daily(1), vec![Script::Wait]);
    let control = fx.control.clone();
    let handle = tokio::spawn(async move {
        control
            .run(request("alice", "post-error", Duration::from_secs(5)))
            .await
    });
    fx.runner.wait_started(1).await;
    // Force the final record write (after the runner completed) to fail by
    // making the record path a directory.
    let records = fx.task_run.friend_dir("alice").unwrap().join("records");
    let record_path = records.join("post-error.json");
    std::fs::remove_file(&record_path).unwrap();
    std::fs::create_dir(&record_path).unwrap();
    fx.runner.release(0);

    let err = handle.await.unwrap().unwrap_err();
    assert!(
        matches!(err, TaskControlError::Record(_) | TaskControlError::Io(_)),
        "unexpected error: {err:?}"
    );
    assert!(matches!(err.code(), "record_error" | "io_error"));
    assert_eq!(fx.control.daily_usage("alice").unwrap().used, 1);
    let entry = fx
        .control
        .history_entry("alice", "post-error")
        .unwrap()
        .expect("the reserved slot stays in history");
    assert_eq!(entry.state(), TaskState::Failed);
    assert_eq!(
        entry.record.error.as_deref(),
        Some("task run failed after admission")
    );

    let err = fx
        .control
        .run(request("alice", "second", Duration::from_secs(1)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "daily_limit_reached");
    assert_eq!(fx.runner.starts(), 1);
}

#[tokio::test]
async fn corrupt_history_fails_closed_instead_of_resetting_the_day() {
    let fx = fixture(policy_with_daily(1), vec![Script::Exit(0), Script::Exit(0)]);
    fx.control
        .run(request("alice", "task-1", Duration::from_secs(1)))
        .await
        .unwrap();
    let friend_history = fx.control.history_dir().join("alice");
    std::fs::write(friend_history.join("task-2.json"), b"not json").unwrap();

    let err = fx
        .control
        .run(request("alice", "task-3", Duration::from_secs(1)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "corrupt_history");
    assert_eq!(fx.runner.starts(), 1);
    let err = fx.control.history("alice").unwrap_err();
    assert_eq!(err.code(), "corrupt_history");
    let err = fx.control.daily_usage("alice").unwrap_err();
    assert_eq!(err.code(), "corrupt_history");
    assert!(
        fx.control
            .history_entry("alice", "task-3")
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn erase_friend_removes_their_history_records_results_and_keeps_other_friends() {
    let fx = fixture(
        policy_with_daily(10),
        vec![
            Script::Output {
                path: "report.txt".to_string(),
                bytes: b"alice result".to_vec(),
            },
            Script::Output {
                path: "report.txt".to_string(),
                bytes: b"bob result".to_vec(),
            },
        ],
    );
    fx.control
        .run(request("alice", "a1", Duration::from_secs(5)))
        .await
        .unwrap();
    fx.control
        .run(request("bob", "b1", Duration::from_secs(5)))
        .await
        .unwrap();
    let alice_dir = fx.task_run.friend_dir("alice").unwrap();
    let bob_dir = fx.task_run.friend_dir("bob").unwrap();
    assert!(alice_dir.join("records/a1.json").is_file());
    assert!(alice_dir.join("results/a1/report.txt").is_file());
    assert!(fx.control.history_dir().join("alice/a1.json").is_file());

    fx.control.erase_friend("alice").await.unwrap();

    assert!(!alice_dir.exists(), "alice's run folder is gone");
    assert!(
        !fx.control.history_dir().join("alice").exists(),
        "alice's history folder is gone"
    );
    assert_eq!(fx.control.history("alice").unwrap().len(), 0);
    assert_eq!(fx.control.daily_usage("alice").unwrap().used, 0);
    assert!(fx.control.history_entry("alice", "a1").unwrap().is_none());
    assert!(!alice_dir.join("results/a1/report.txt").exists());

    // Another friend's records, results, history and daily use stay.
    assert!(bob_dir.join("records/b1.json").is_file());
    assert_eq!(
        std::fs::read(bob_dir.join("results/b1/report.txt")).unwrap(),
        b"bob result"
    );
    assert_eq!(fx.control.history("bob").unwrap().len(), 1);
    assert_eq!(fx.control.daily_usage("bob").unwrap().used, 1);

    // Erasing again is harmless, and the freed daily slot can be used again.
    fx.control.erase_friend("alice").await.unwrap();
    let record = fx
        .control
        .run(request("alice", "a1", Duration::from_secs(5)))
        .await
        .unwrap();
    assert_eq!(record.state, TaskState::Succeeded);
}

#[tokio::test]
async fn erase_friend_stops_waits_for_an_active_task_and_leaves_no_folders() {
    let fx = fixture(policy_with_daily(10), vec![Script::Wait]);
    let control = fx.control.clone();
    let run = tokio::spawn(async move {
        control
            .run(request("alice", "active", Duration::from_secs(30)))
            .await
    });
    fx.runner.wait_started(1).await;
    let alice_dir = fx.task_run.friend_dir("alice").unwrap();
    assert!(alice_dir.join("records/active.json").is_file());
    assert!(alice_dir.join("tasks/active").is_dir());

    let erase_control = fx.control.clone();
    let erase = tokio::spawn(async move { erase_control.erase_friend("alice").await });
    let record = run.await.unwrap().unwrap();
    assert_eq!(record.state, TaskState::Killed);
    erase.await.unwrap().unwrap();

    assert!(
        fx.runner
            .kills()
            .iter()
            .any(|(friend, task, force)| friend == "alice" && task == "active" && *force)
    );
    assert!(
        !alice_dir.exists(),
        "no task, result or record folder remains"
    );
    assert!(!fx.control.history_dir().join("alice").exists());
    assert_eq!(fx.control.history("alice").unwrap().len(), 0);
    assert_eq!(fx.control.daily_usage("alice").unwrap().used, 0);
}

#[tokio::test]
async fn erase_friend_rejects_unsafe_friend_ids_without_touching_paths() {
    let fx = fixture(policy_with_daily(10), vec![]);
    let outside = fx.root.path().join("escape");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("keep.txt"), b"keep").unwrap();
    for bad in ["", ".", "..", "../escape", "a/b", "a\\b", "bad."] {
        let err = fx.control.erase_friend(bad).await.unwrap_err();
        assert_eq!(err.code(), "invalid_name", "{bad:?}");
        let err = fx.task_run.erase_friend(bad).await.unwrap_err();
        assert!(matches!(err, TaskError::InvalidName(_)), "{bad:?}");
    }
    assert_eq!(std::fs::read(outside.join("keep.txt")).unwrap(), b"keep");
    assert_eq!(
        std::fs::read_dir(fx.root.path().join("run/friends")).map_or(0, Iterator::count),
        0
    );
}
