#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use batonly_box::{
    Agent, AgentProgram, AgentPrograms, BoxError, BoxLaunch, BoxLauncher, BoxLimits, MacBoxConfig,
    MacBoxLauncher, launch_agent,
};

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    friend: PathBuf,
    other_friend: PathBuf,
    settings: PathBuf,
    signin: PathBuf,
    session_root: PathBuf,
    skill: PathBuf,
    bin: PathBuf,
    claude: PathBuf,
    codex: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let home = root.join("home");
    let friend = root.join("data/friends/friend-a");
    let other_friend = root.join("data/friends/friend-b");
    let settings = root.join("data/settings/friend-a");
    let signin = root.join("data/signin");
    let session_root = root.join("data/runs");
    let skill = root.join("data/skills/on");
    let bin = root.join("bin");
    for path in [&home, &friend, &other_friend, &signin, &skill, &bin] {
        fs::create_dir_all(path).unwrap();
    }
    let claude = bin.join("claude");
    let codex = bin.join("codex");
    for program in [&claude, &codex] {
        write_executable(program, "#!/bin/sh\nexit 0\n");
    }
    Fixture {
        _dir: dir,
        root,
        home,
        friend,
        other_friend,
        settings,
        signin,
        session_root,
        skill,
        bin,
        claude,
        codex,
    }
}

fn write_executable(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn write_script(path: &Path, log: &Path, env_log: &Path, body: &str) {
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nenv > '{}'\n{body}\n",
        log.display(),
        env_log.display()
    );
    write_executable(path, &script);
}

fn config(fixture: &Fixture) -> MacBoxConfig {
    MacBoxConfig {
        real_home: fixture.home.clone(),
        signin_folder: fixture.signin.clone(),
        gate_port: 19999,
        switched_on_skills: vec![fixture.skill.clone()],
        programs: AgentPrograms::new(
            AgentProgram::new(&fixture.claude),
            AgentProgram::new(&fixture.codex),
        ),
        session_root: fixture.session_root.clone(),
    }
}

fn limits() -> BoxLimits {
    BoxLimits {
        memory_bytes: 1 << 30,
        cpu_count: 1,
        wall_clock_secs: 60,
        max_processes: 16,
    }
}

fn request(fixture: &Fixture, agent: Agent) -> BoxLaunch {
    BoxLaunch::new(
        agent,
        fixture.friend.clone(),
        fixture.settings.clone(),
        limits(),
    )
}

fn temp_paths(fixture: &Fixture) -> (PathBuf, PathBuf) {
    let log = fixture.root.join("sandbox.args");
    let env_log = fixture.root.join("sandbox.env");
    (log, env_log)
}

#[test]
fn prepare_writes_private_profile_preflights_and_returns_session() {
    let fixture = fixture();
    let (log, env_log) = temp_paths(&fixture);
    let sandbox = fixture.root.join("fake-sandbox-exec");
    write_script(&sandbox, &log, &env_log, "exit 0");
    let launcher = MacBoxLauncher::for_test(config(&fixture), &sandbox)
        .unwrap()
        .with_preflight_timeout(Duration::from_secs(2));
    assert_eq!(launcher.capability(), batonly_box::BoxCapability::TestFake);

    let prepared = launcher
        .prepare(&request(&fixture, Agent::ClaudeCode))
        .unwrap();
    assert_eq!(prepared.session.agent, Agent::ClaudeCode);
    assert_eq!(prepared.session.friend_folder, fixture.friend);
    assert_eq!(prepared.session.settings_home, fixture.settings);
    assert!(prepared.session.id.0.starts_with("macos-box-"));

    let profile = fs::read_to_string(&prepared.profile_path).unwrap();
    assert_eq!(profile, prepared.profile_text);
    assert!(profile.contains(&format!("(subpath \"{}\")", fixture.friend.display())));
    assert!(profile.contains(&format!("(subpath \"{}\")", fixture.settings.display())));
    assert!(profile.contains(&format!("(subpath \"{}\")", fixture.signin.display())));
    assert!(profile.contains(&format!("(subpath \"{}\")", fixture.skill.display())));
    assert!(profile.contains("(remote ip \"localhost:19999\")"));
    assert!(!profile.contains("__"));

    let file_mode = fs::metadata(&prepared.profile_path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(file_mode, 0o600);
    let dir_mode = prepared
        .profile_path
        .parent()
        .unwrap()
        .metadata()
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700);
    assert!(fixture.settings.join("tmp").is_dir());

    let args: Vec<String> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        args,
        vec![
            "-f".to_owned(),
            prepared.profile_path.display().to_string(),
            "/usr/bin/true".to_owned()
        ]
    );

    let env = fs::read_to_string(&env_log).unwrap();
    let mut values = BTreeMap::new();
    for line in env.lines() {
        if let Some((key, value)) = line.split_once('=') {
            values.insert(key.to_owned(), value.to_owned());
        }
    }
    assert_eq!(
        values.get("HOME").map(String::as_str),
        Some(fixture.settings.to_str().unwrap())
    );
    assert_eq!(
        values.get("TMPDIR").map(String::as_str),
        Some(fixture.settings.join("tmp").to_str().unwrap())
    );
    assert_eq!(
        values.get("PATH").map(String::as_str),
        Some("/usr/bin:/bin:/usr/sbin:/sbin")
    );
    let allowed = [
        "HOME", "TMPDIR", "TMP", "TEMP", "PATH", "PWD", "SHLVL", "_", "OLDPWD",
    ];
    for key in values.keys() {
        assert!(allowed.contains(&key.as_str()), "host env leaked: {key}");
    }

    let second = launcher.prepare(&request(&fixture, Agent::Codex)).unwrap();
    assert_ne!(prepared.session.id, second.session.id);
    assert_ne!(prepared.profile_path, second.profile_path);
    assert_eq!(second.session.agent, Agent::Codex);
    assert!(second.profile_text.contains(&format!(
        "(literal \"{}\")",
        fixture.codex.canonicalize().unwrap().display()
    )));

    let guarded_session = launch_agent(&launcher, &request(&fixture, Agent::ClaudeCode)).unwrap();
    assert!(guarded_session.id.0.starts_with("macos-box-"));
}

#[test]
fn system_launcher_without_real_box_refuses_without_side_effects() {
    let fixture = fixture();
    let launcher = MacBoxLauncher::new(config(&fixture)).unwrap();
    if launcher.capability() == batonly_box::BoxCapability::Absent {
        let fresh_settings = fixture.root.join("data/settings/fresh");
        let request = BoxLaunch::new(
            Agent::ClaudeCode,
            fixture.friend.clone(),
            fresh_settings.clone(),
            limits(),
        );
        let err = launch_agent(&launcher, &request).unwrap_err();
        assert_eq!(err, BoxError::NoRealBox);
        assert!(!fresh_settings.exists());
        assert!(!fixture.session_root.exists());
    } else {
        assert_eq!(launcher.capability(), batonly_box::BoxCapability::Real);
    }
}

#[test]
fn preflight_failure_refuses_and_removes_the_session_folder() {
    let fixture = fixture();
    let (log, env_log) = temp_paths(&fixture);
    let sandbox = fixture.root.join("fake-sandbox-exec");
    write_script(
        &sandbox,
        &log,
        &env_log,
        "echo 'sandbox-exec: bad profile line 1' >&2\nexit 9",
    );
    let launcher = MacBoxLauncher::for_test(config(&fixture), &sandbox).unwrap();
    let err = launcher
        .prepare(&request(&fixture, Agent::ClaudeCode))
        .unwrap_err();
    match err {
        BoxError::Backend(message) => {
            assert!(message.contains("could not be applied"));
            assert!(message.contains("refusing to start an agent"));
            assert!(message.contains("bad profile line 1"));
        }
        other => panic!("unexpected error: {other}"),
    }
    assert!(fixture.session_root.is_dir());
    assert_eq!(fs::read_dir(&fixture.session_root).unwrap().count(), 0);

    let missing = fixture.root.join("no-such-sandbox-exec");
    let launcher = MacBoxLauncher::for_test(config(&fixture), &missing).unwrap();
    let err = launcher
        .prepare(&request(&fixture, Agent::ClaudeCode))
        .unwrap_err();
    assert_eq!(err, BoxError::NoRealBox);
    assert_eq!(fs::read_dir(&fixture.session_root).unwrap().count(), 0);
}

#[test]
fn preflight_timeout_refuses_and_removes_the_session_folder() {
    let fixture = fixture();
    let (log, env_log) = temp_paths(&fixture);
    let sandbox = fixture.root.join("sleeping-sandbox-exec");
    write_script(&sandbox, &log, &env_log, "exec /bin/sleep 5");
    let launcher = MacBoxLauncher::for_test(config(&fixture), &sandbox)
        .unwrap()
        .with_preflight_timeout(Duration::from_millis(100));
    let started = Instant::now();
    let err = launcher
        .prepare(&request(&fixture, Agent::ClaudeCode))
        .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(2));
    match err {
        BoxError::Backend(message) => assert!(message.contains("timed out")),
        other => panic!("unexpected error: {other}"),
    }
    assert_eq!(fs::read_dir(&fixture.session_root).unwrap().count(), 0);
}

#[test]
fn invalid_config_and_requests_are_refused_before_preflight() {
    let fixture = fixture();
    let mut bad_port = config(&fixture);
    bad_port.gate_port = 0;
    assert!(matches!(
        MacBoxLauncher::for_test(bad_port, fixture.root.join("x")),
        Err(BoxError::Invalid(_))
    ));

    let mut bad_signin = config(&fixture);
    bad_signin.signin_folder = fixture.home.join("Desktop/signin");
    assert!(matches!(
        MacBoxLauncher::for_test(bad_signin, fixture.root.join("x")),
        Err(BoxError::Invalid(_))
    ));

    let mut bad_program = config(&fixture);
    bad_program.programs.claude_code = AgentProgram::new("/claude");
    assert!(matches!(
        MacBoxLauncher::for_test(bad_program, fixture.root.join("x")),
        Err(BoxError::Invalid(_))
    ));

    let mut skill_in_signin = config(&fixture);
    skill_in_signin.switched_on_skills = vec![fixture.signin.join("skill")];
    assert!(matches!(
        MacBoxLauncher::for_test(skill_in_signin, fixture.root.join("x")),
        Err(BoxError::Invalid(_))
    ));

    let (log, env_log) = temp_paths(&fixture);
    let sandbox = fixture.root.join("fake-sandbox-exec");
    write_script(&sandbox, &log, &env_log, "exit 0");
    let launcher = MacBoxLauncher::for_test(config(&fixture), &sandbox).unwrap();

    let mut missing_friend = request(&fixture, Agent::ClaudeCode);
    missing_friend.friend_folder = fixture.root.join("missing-friend");
    assert!(matches!(
        launcher.prepare(&missing_friend),
        Err(BoxError::Invalid(_))
    ));

    let mut overlap = request(&fixture, Agent::ClaudeCode);
    overlap.settings_home = fixture.friend.join("settings");
    assert!(matches!(
        launcher.prepare(&overlap),
        Err(BoxError::Invalid(_))
    ));
    assert!(!fixture.settings.exists());

    let mut zero_limit = request(&fixture, Agent::ClaudeCode);
    zero_limit.limits.wall_clock_secs = 0;
    assert!(matches!(
        launcher.prepare(&zero_limit),
        Err(BoxError::Invalid(_))
    ));

    let mut missing_program = config(&fixture);
    missing_program.programs.codex = AgentProgram::new(fixture.bin.join("missing-codex"));
    let launcher_missing = MacBoxLauncher::for_test(missing_program, &sandbox).unwrap();
    assert!(matches!(
        launcher_missing.prepare(&request(&fixture, Agent::Codex)),
        Err(BoxError::Invalid(_))
    ));

    let nonexec = fixture.bin.join("not-executable");
    fs::write(&nonexec, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&nonexec, fs::Permissions::from_mode(0o644)).unwrap();
    let mut bad_exec = config(&fixture);
    bad_exec.programs.claude_code = AgentProgram::new(&nonexec);
    let launcher_nonexec = MacBoxLauncher::for_test(bad_exec, &sandbox).unwrap();
    assert!(matches!(
        launcher_nonexec.prepare(&request(&fixture, Agent::ClaudeCode)),
        Err(BoxError::Invalid(_))
    ));

    assert!(!log.exists(), "preflight ran for an invalid request");
    assert!(
        !fixture.session_root.exists() || fs::read_dir(&fixture.session_root).unwrap().count() == 0
    );
    assert!(!fixture.settings.exists());
}

#[test]
fn symlinked_friend_folder_is_refused() {
    let fixture = fixture();
    let (log, env_log) = temp_paths(&fixture);
    let sandbox = fixture.root.join("fake-sandbox-exec");
    write_script(&sandbox, &log, &env_log, "exit 0");
    let launcher = MacBoxLauncher::for_test(config(&fixture), &sandbox).unwrap();
    let link = fixture.root.join("friend-link");
    std::os::unix::fs::symlink(&fixture.friend, &link).unwrap();
    let mut request = request(&fixture, Agent::ClaudeCode);
    request.friend_folder = link;
    assert!(matches!(
        launcher.prepare(&request),
        Err(BoxError::Invalid(_))
    ));
    assert!(!log.exists());
}

#[test]
fn other_friend_folder_is_not_in_the_profile() {
    let fixture = fixture();
    let (log, env_log) = temp_paths(&fixture);
    let sandbox = fixture.root.join("fake-sandbox-exec");
    write_script(&sandbox, &log, &env_log, "exit 0");
    let launcher = MacBoxLauncher::for_test(config(&fixture), &sandbox).unwrap();
    let prepared = launcher.prepare(&request(&fixture, Agent::Codex)).unwrap();
    assert!(
        prepared
            .profile_text
            .contains(&fixture.friend.display().to_string())
    );
    assert!(
        !prepared
            .profile_text
            .contains(&fixture.other_friend.display().to_string())
    );
}
