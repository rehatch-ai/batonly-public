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

use batonly_codex_runner::{BoxLimits, CodexRunner, FriendTask, RunControl, RunnerError, TaskFile};
use batonly_sandbox::boxed::fake::{FakeBoxLauncher, FakeGate, FakeSignIn, FakeSkills};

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
    signin: PathBuf,
    capture: PathBuf,
    skills: PathBuf,
    cli: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let base = root.path().to_path_buf();
        let friend = base.join("friend");
        let settings = base.join("settings");
        let signin = base.join("signin");
        let capture = base.join("capture");
        let skills = base.join("skills");
        for dir in [&friend, &settings, &signin.join("codex"), &capture, &skills] {
            fs::create_dir_all(dir).expect("create fixture dir");
        }
        let auth = signin.join("codex").join("auth.json");
        fs::write(
            &auth,
            r#"{"last_refresh":"2026-12-01T00:00:00Z","tokens":{"access_token":"access","refresh_token":"refresh"}}"#,
        )
        .expect("write auth");
        fs::set_permissions(&auth, fs::Permissions::from_mode(0o600)).expect("auth mode");
        let cli = base.join("fake-codex");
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
        Self {
            _root: root,
            friend,
            settings,
            signin,
            capture,
            skills,
            cli,
        }
    }

    fn write_raw_cli(&self, body: &str) {
        let script = format!("#!/bin/sh\n{body}\n");
        fs::write(&self.cli, script).expect("write raw fake cli");
        fs::set_permissions(&self.cli, fs::Permissions::from_mode(0o755)).expect("cli mode");
    }

    fn runner(&self, wall_clock: Duration) -> CodexRunner {
        let skills = Arc::new(FakeSkills::new(vec![], Some(self.skills.clone())));
        CodexRunner::new(
            Arc::new(FakeBoxLauncher::new()),
            Arc::new(FakeGate::new(18_443)),
            Arc::new(FakeSignIn::signed_in()),
            skills,
            self.cli.clone(),
        )
        .with_limits(BoxLimits {
            wall_clock,
            ..BoxLimits::default()
        })
        .with_kill_grace(Duration::from_millis(100))
    }

    fn task(&self) -> FriendTask {
        FriendTask {
            task_id: "tree-task".to_owned(),
            friend_id: "friend-a".to_owned(),
            friend_folder: self.friend.clone(),
            settings_home: self.settings.clone(),
            sign_in_folder: self.signin.clone(),
            text: "run a command in the background\n".to_owned(),
            files: Vec::<TaskFile>::new(),
        }
    }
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
    let runner = Arc::new(fixture.runner(Duration::from_secs(30)));
    let control = RunControl::new();
    let control_for_run = control.clone();
    let task = fixture.task();
    let handle = {
        let runner = Arc::clone(&runner);
        tokio::spawn(async move { runner.run_task(task, control_for_run).await })
    };
    assert!(wait_for_file(&fixture.capture.join("child.pid")).await);
    assert!(wait_for_file(&fixture.capture.join("grandchild.pid")).await);
    let root_pid = read_pid(&fixture.capture.join("root.pid"));
    let child_pid = read_pid(&fixture.capture.join("child.pid"));
    let grandchild_pid = read_pid(&fixture.capture.join("grandchild.pid"));
    assert!(process_alive(root_pid));
    assert!(process_alive(child_pid));
    assert!(process_alive(grandchild_pid));
    assert!(process_alive(unrelated.pid()));

    control.stop();
    let result = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("cancel did not hang")
        .expect("join");
    assert!(matches!(result, Err(RunnerError::Cancelled)), "{result:?}");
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
    let runner = fixture.runner(Duration::from_millis(1500));
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        runner.run_task(fixture.task(), RunControl::new()),
    )
    .await
    .expect("timeout run did not hang")
    .expect_err("times out");
    assert!(matches!(result, RunnerError::TimedOut { .. }), "{result:?}");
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
        "OUT=\"\"\nprev=\"\"\n\
         for a in \"$@\"; do if [ \"$prev\" = \"--output-last-message\" ]; then OUT=\"$a\"; fi; prev=\"$a\"; done\n\
         printf '%s' \"$$\" > {cap}/root.pid\n\
         ( ( trap '' TERM; sleep 300 ) & printf '%s' \"$!\" > {cap}/grandchild.pid; wait ) &\n\
         printf '%s' \"$!\" > {cap}/child.pid\n\
         while [ ! -s {cap}/grandchild.pid ]; do sleep 0.02; done\n\
         printf 'normal exit answer\n' > \"$OUT\"\n\
         exit 0"
    ));
    let runner = fixture.runner(Duration::from_secs(30));
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        runner.run_task(fixture.task(), RunControl::new()),
    )
    .await
    .expect("normal exit did not hang")
    .expect("normal exit succeeds");
    assert_eq!(
        result.record.outcome,
        batonly_codex_runner::RunOutcome::Completed
    );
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
        "OUT=\"\"\nprev=\"\"\n\
         for a in \"$@\"; do if [ \"$prev\" = \"--output-last-message\" ]; then OUT=\"$a\"; fi; prev=\"$a\"; done\n\
         printf '%s' \"$$\" > {cap_q}/root.pid\n\
         /usr/bin/env BATONLY_PROCESS_TREE_ROLE=child BATONLY_PROCESS_TREE_LOG={cap_q} {exe_q} process_tree_helper --exact --nocapture >/dev/null 2>&1 &\n\
         while [ ! -s {cap_q}/child.pid ]; do /bin/sleep 0.02; done\n\
         while [ ! -s {cap_q}/grandchild.pid ]; do /bin/sleep 0.02; done\n\
         /bin/sleep 1\n\
         printf 'normal exit answer\\n' > \"$OUT\"\n\
         exit 0"
    ));
    let runner = fixture.runner(Duration::from_secs(30));
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        runner.run_task(fixture.task(), RunControl::new()),
    )
    .await
    .expect("normal exit did not hang")
    .expect("normal exit succeeds");
    assert_eq!(
        result.record.outcome,
        batonly_codex_runner::RunOutcome::Completed
    );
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
