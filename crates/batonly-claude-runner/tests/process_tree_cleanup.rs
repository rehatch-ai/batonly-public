#![cfg(unix)]
//! Cancel and timeout must stop the whole task process tree, including a
//! child that starts its own process group and a grandchild in another one,
//! without touching an unrelated process.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use batonly_claude_runner::{
    AgentSpec, BoxContext, BoxLimits, ClaudeRunner, RunStatus, RunnerError, RunningTask, TaskFile,
    TaskRequest, now_unix_ms,
};
use batonly_sandbox::boxed::fake::{FakeBoxLauncher, FakeGate, FakeSignIn};

fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn process_alive(pid: u32) -> bool {
    let Some(pid) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    else {
        return false;
    };
    if rustix::process::test_kill_process(pid).is_err() {
        return false;
    }
    let state = Command::new("/bin/ps")
        .args(["-p", &pid.as_raw_nonzero().get().to_string(), "-o", "stat="])
        .output();
    state.is_ok_and(|output| {
        !String::from_utf8_lossy(&output.stdout)
            .trim_start()
            .starts_with('Z')
    })
}

async fn wait_for_file(path: &Path) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    path.exists()
}

fn read_pid(path: &Path) -> u32 {
    fs::read_to_string(path)
        .expect("pid file")
        .trim()
        .parse()
        .expect("pid number")
}

struct Fixture {
    _root: tempfile::TempDir,
    friend: PathBuf,
    settings: PathBuf,
    share: PathBuf,
    capture: PathBuf,
    cli: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let base = root.path().to_path_buf();
        let friend = base.join("friend");
        let settings = base.join("settings");
        let share = base.join("share");
        let capture = base.join("capture");
        for dir in [&friend, &settings, &share, &capture] {
            fs::create_dir_all(dir).expect("create fixture dir");
        }
        let cli = base.join("fake-claude");
        let exe = std::env::current_exe().expect("current test exe");
        let script = format!(
            "#!/bin/sh\n\
             printf '%s' \"$$\" > {cap}/root.pid\n\
             export BATONLY_PROCESS_TREE_ROLE=root\n\
             export BATONLY_PROCESS_TREE_LOG={cap}\n\
             exec {exe} process_tree_helper --exact --nocapture\n",
            cap = sh_quote(capture.to_str().expect("capture path")),
            exe = sh_quote(exe.to_str().expect("exe path")),
        );
        fs::write(&cli, script).expect("write fake cli");
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).expect("cli mode");
        let json = format!(
            r#"{{"claudeAiOauth":{{"accessToken":"access","refreshToken":"refresh","expiresAt":{},"scopes":["user:inference"]}}}}"#,
            now_unix_ms() + 3_600_000
        );
        fs::write(share.join(".credentials.json"), json).expect("credentials");
        Self {
            _root: root,
            friend,
            settings,
            share,
            capture,
            cli,
        }
    }

    fn write_raw_cli(&self, body: &str) {
        let script = format!("#!/bin/sh\n{body}\n");
        fs::write(&self.cli, script).expect("write raw fake cli");
        fs::set_permissions(&self.cli, fs::Permissions::from_mode(0o755)).expect("cli mode");
    }

    fn runner() -> ClaudeRunner {
        ClaudeRunner::new(
            Arc::new(FakeBoxLauncher::new()),
            Arc::new(FakeGate::new(43_123)),
            Arc::new(FakeSignIn::signed_in()),
            BoxLimits::default(),
        )
    }

    fn request(&self, timeout: Duration) -> TaskRequest {
        TaskRequest {
            agent: AgentSpec::claude(self.cli.clone()),
            context: BoxContext {
                friend_folder: self.friend.clone(),
                settings_home: self.settings.clone(),
                sign_in_folder: self.share.clone(),
            },
            text: "run a command in the background\n".to_owned(),
            files: Vec::<TaskFile>::new(),
            timeout: Some(timeout),
        }
    }
}

/// Start the boxed fake CLI, retrying while its freshly written script is
/// briefly held open for writing by a fork in a parallel test (`Text file
/// busy`, ETXTBSY on Linux and macOS), mirroring the bounded spawn retry the
/// Hermes version check uses: up to 20 tries, 25 ms apart.
fn start_retrying(runner: &ClaudeRunner, request: &TaskRequest) -> RunningTask {
    for _ in 0..20 {
        match runner.start_task(request) {
            Err(RunnerError::Spawn(why)) if why.contains("Text file busy") => {
                std::thread::sleep(Duration::from_millis(25));
            }
            other => return other.expect("start task"),
        }
    }
    panic!("the fake cli stayed busy");
}

struct Unrelated(std::process::Child);

impl Drop for Unrelated {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Unrelated {
    fn spawn() -> Self {
        let child = Command::new("/bin/sleep")
            .arg("300")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn unrelated sleeper");
        Self(child)
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }
}

#[test]
#[allow(clippy::zombie_processes)] // helper child runs until the task tree is killed
fn process_tree_helper() {
    let Ok(role) = std::env::var("BATONLY_PROCESS_TREE_ROLE") else {
        return;
    };
    let log = PathBuf::from(std::env::var_os("BATONLY_PROCESS_TREE_LOG").expect("helper log"));
    let exe = std::env::current_exe().expect("current exe");
    let spawn_role = |next: &str| {
        let mut command = Command::new(&exe);
        command
            .args(["process_tree_helper", "--exact", "--nocapture"])
            .env_clear()
            .env("BATONLY_PROCESS_TREE_ROLE", next)
            .env("BATONLY_PROCESS_TREE_LOG", &log)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command.spawn().expect("spawn helper child");
    };
    match role.as_str() {
        "root" => spawn_role("child"),
        "child" => {
            rustix::process::setsid().expect("child setsid");
            fs::write(log.join("child.pid"), std::process::id().to_string())
                .expect("write child pid");
            spawn_role("grandchild");
            exec_term_ignoring_shell();
        }
        "grandchild" => {
            rustix::process::setsid().expect("grandchild setsid");
            fs::write(log.join("grandchild.pid"), std::process::id().to_string())
                .expect("write grandchild pid");
            exec_term_ignoring_shell();
        }
        other => panic!("unknown helper role {other}"),
    }
    loop {
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn exec_term_ignoring_shell() -> ! {
    let error = Command::new("/bin/sh")
        .args(["-c", "trap '' TERM; while :; do /bin/sleep 1; done"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .exec();
    panic!("exec term-ignoring shell: {error}");
}

#[tokio::test]
async fn cancel_kills_setsid_descendants_and_leaves_unrelated_process() {
    let fixture = Fixture::new();
    let unrelated = Unrelated::spawn();
    let runner = Fixture::runner();
    let request = fixture.request(Duration::from_secs(30));
    let running = runner.start_task(&request).expect("start task");
    let control = running.control();
    assert!(wait_for_file(&fixture.capture.join("child.pid")).await);
    assert!(wait_for_file(&fixture.capture.join("grandchild.pid")).await);
    let root_pid = read_pid(&fixture.capture.join("root.pid"));
    let child_pid = read_pid(&fixture.capture.join("child.pid"));
    let grandchild_pid = read_pid(&fixture.capture.join("grandchild.pid"));
    assert!(process_alive(root_pid));
    assert!(process_alive(child_pid));
    assert!(process_alive(grandchild_pid));
    assert!(process_alive(unrelated.pid()));

    control.cancel();
    let error = running.wait().await.expect_err("cancel fails the run");
    let record = error.record().expect("cancel record");
    assert_eq!(record.status, RunStatus::Cancelled);
    assert!(!process_alive(root_pid), "root {root_pid} survived cancel");
    assert!(
        !process_alive(child_pid),
        "new-group child {child_pid} survived cancel"
    );
    assert!(
        !process_alive(grandchild_pid),
        "grandchild {grandchild_pid} survived cancel"
    );
    assert!(
        process_alive(unrelated.pid()),
        "unrelated process was killed"
    );
}

#[tokio::test]
async fn timeout_kills_setsid_descendants_and_leaves_unrelated_process() {
    let fixture = Fixture::new();
    let unrelated = Unrelated::spawn();
    let runner = Fixture::runner();
    let request = fixture.request(Duration::from_millis(1500));
    let error = runner.run_task(request).await.expect_err("times out");
    let record = error.record().expect("timeout record");
    assert_eq!(record.status, RunStatus::TimedOut);
    let root_pid = read_pid(&fixture.capture.join("root.pid"));
    let child_pid = read_pid(&fixture.capture.join("child.pid"));
    let grandchild_pid = read_pid(&fixture.capture.join("grandchild.pid"));
    assert!(!process_alive(root_pid), "root {root_pid} survived timeout");
    assert!(
        !process_alive(child_pid),
        "new-group child {child_pid} survived timeout"
    );
    assert!(
        !process_alive(grandchild_pid),
        "grandchild {grandchild_pid} survived timeout"
    );
    assert!(
        process_alive(unrelated.pid()),
        "unrelated process was killed"
    );
}

#[tokio::test]
async fn normal_exit_cleanup_kills_leftover_children_and_keeps_success() {
    let fixture = Fixture::new();
    let unrelated = Unrelated::spawn();
    let cap = sh_quote(fixture.capture.to_str().expect("capture path"));
    fixture.write_raw_cli(&format!(
        "printf '%s' \"$$\" > {cap}/root.pid\n\
         ( ( trap '' TERM; sleep 300 ) & printf '%s' \"$!\" > {cap}/grandchild.pid; wait ) &\n\
         printf '%s' \"$!\" > {cap}/child.pid\n\
         while [ ! -s {cap}/grandchild.pid ]; do sleep 0.02; done\n\
         printf '%s\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"ok\"}}'\n\
         exit 0"
    ));
    let runner = Fixture::runner();
    let result = runner
        .run_task(fixture.request(Duration::from_secs(30)))
        .await
        .expect("normal exit succeeds");
    assert_eq!(result.record.status, RunStatus::Completed);
    let root_pid = read_pid(&fixture.capture.join("root.pid"));
    let child_pid = read_pid(&fixture.capture.join("child.pid"));
    let grandchild_pid = read_pid(&fixture.capture.join("grandchild.pid"));
    assert!(!process_alive(root_pid), "root {root_pid} still running");
    assert!(
        !process_alive(child_pid),
        "leftover child {child_pid} survived normal exit"
    );
    assert!(
        !process_alive(grandchild_pid),
        "leftover grandchild {grandchild_pid} survived normal exit"
    );
    assert!(
        process_alive(unrelated.pid()),
        "unrelated process was killed"
    );
}

#[tokio::test]
async fn stop_graceful_kills_setsid_descendants() {
    let fixture = Fixture::new();
    let unrelated = Unrelated::spawn();
    let runner = Fixture::runner();
    let request = fixture.request(Duration::from_secs(30));
    let running = start_retrying(&runner, &request);
    let control = running.control();
    assert!(wait_for_file(&fixture.capture.join("child.pid")).await);
    assert!(wait_for_file(&fixture.capture.join("grandchild.pid")).await);
    let root_pid = read_pid(&fixture.capture.join("root.pid"));
    let child_pid = read_pid(&fixture.capture.join("child.pid"));
    let grandchild_pid = read_pid(&fixture.capture.join("grandchild.pid"));
    control.stop();
    let error = running.wait().await.expect_err("stop fails the run");
    let record = error.record().expect("stop record");
    assert_eq!(record.status, RunStatus::Cancelled);
    assert!(!process_alive(root_pid), "root survived stop");
    assert!(!process_alive(child_pid), "child survived stop");
    assert!(!process_alive(grandchild_pid), "grandchild survived stop");
    assert!(process_alive(unrelated.pid()), "unrelated killed");
}

#[tokio::test]
async fn normal_exit_kills_reparented_own_session_child_and_grandchild() {
    let fixture = Fixture::new();
    let unrelated = Unrelated::spawn();
    let cap = fixture.capture.to_str().expect("capture path");
    let cap_q = sh_quote(cap);
    let exe_q = sh_quote(
        std::env::current_exe()
            .expect("current exe")
            .to_str()
            .expect("exe path"),
    );
    fixture.write_raw_cli(&format!(
        "printf '%s' \"$$\" > {cap_q}/root.pid\n\
         /usr/bin/env BATONLY_PROCESS_TREE_ROLE=child BATONLY_PROCESS_TREE_LOG={cap_q} {exe_q} process_tree_helper --exact --nocapture >/dev/null 2>&1 &\n\
         while [ ! -s {cap_q}/child.pid ]; do /bin/sleep 0.02; done\n\
         while [ ! -s {cap_q}/grandchild.pid ]; do /bin/sleep 0.02; done\n\
         /bin/sleep 1\n\
         printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"ok\"}}'\n\
         exit 0"
    ));
    let runner = Fixture::runner();
    let result = runner
        .run_task(fixture.request(Duration::from_secs(30)))
        .await
        .expect("normal exit succeeds");
    assert_eq!(result.record.status, RunStatus::Completed);
    let root_pid = read_pid(&fixture.capture.join("root.pid"));
    let child_pid = read_pid(&fixture.capture.join("child.pid"));
    let grandchild_pid = read_pid(&fixture.capture.join("grandchild.pid"));
    assert!(!process_alive(root_pid), "root {root_pid} still running");
    assert!(
        !process_alive(child_pid),
        "own-session child {child_pid} survived parent exit"
    );
    assert!(
        !process_alive(grandchild_pid),
        "own-session grandchild {grandchild_pid} survived parent exit"
    );
    assert!(process_alive(unrelated.pid()), "unrelated killed");
}

#[tokio::test]
async fn dropping_wait_after_stop_kills_own_group_child() {
    let fixture = Fixture::new();
    let unrelated = Unrelated::spawn();
    let runner = Fixture::runner();
    let running = runner
        .start_task(&fixture.request(Duration::from_secs(30)))
        .expect("start");
    let control = running.control();
    assert!(wait_for_file(&fixture.capture.join("child.pid")).await);
    assert!(wait_for_file(&fixture.capture.join("grandchild.pid")).await);
    let root_pid = read_pid(&fixture.capture.join("root.pid"));
    let child_pid = read_pid(&fixture.capture.join("child.pid"));
    let grandchild_pid = read_pid(&fixture.capture.join("grandchild.pid"));
    control.stop();
    let _ = tokio::time::timeout(Duration::from_millis(1), running.wait()).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!process_alive(root_pid), "root survived drop");
    assert!(
        !process_alive(child_pid),
        "own-group child {child_pid} survived drop after stop"
    );
    assert!(
        !process_alive(grandchild_pid),
        "grandchild {grandchild_pid} survived drop after stop"
    );
    assert!(process_alive(unrelated.pid()), "unrelated killed");
}
