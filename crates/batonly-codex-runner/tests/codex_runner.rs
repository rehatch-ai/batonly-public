#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use batonly_codex_runner::{
    AgentSpec, BoxError, BoxLauncher, BoxLimits, CodexRunner, ExpiryStrategy, FriendTask,
    NoRealBoxLauncher, RunControl, RunOutcome, RunnerError, Skill, TaskControl, TaskFile,
    TaskRunRequest, TokenExpiryError, codex_credential_path, expire_codex_token_at,
};
use batonly_sandbox::boxed::TaskRunner;
use batonly_sandbox::boxed::fake::{FakeBoxLauncher, FakeGate, FakeSignIn, FakeSkills};
use tempfile::TempDir;

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    friend: PathBuf,
    settings: PathBuf,
    signin: PathBuf,
    auth: PathBuf,
    cli: PathBuf,
    log: PathBuf,
    outside: PathBuf,
    skills_folder: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().to_path_buf();
        let friend = root.join("friend");
        let settings = root.join("settings");
        let signin = root.join("signin");
        let auth = signin.join("codex").join("auth.json");
        let cli = root.join("bin").join("codex");
        let log = root.join("log");
        let outside = root.join("outside");
        let skills_folder = root.join("switched-on-skills");
        for dir in [
            &friend,
            &settings,
            &signin.join("codex"),
            &root.join("bin"),
            &log,
            &outside,
            &skills_folder,
        ] {
            fs::create_dir_all(dir).expect("create fixture dir");
        }
        fs::write(
            &auth,
            serde_json::json!({
                "last_refresh": "2026-12-01T00:00:00Z",
                "tokens": {
                    "access_token": jwt(&serde_json::json!({"exp": 2_000_000_000_i64, "sub": "friend"})),
                    "refresh_token": "secret-refresh-token",
                    "id_token": "secret-id-token"
                }
            })
            .to_string(),
        )
        .expect("write auth");
        fs::set_permissions(&auth, fs::Permissions::from_mode(0o600)).expect("auth mode");
        let skill = skills_folder.join("read-file");
        fs::create_dir_all(&skill).expect("skill dir");
        fs::write(skill.join("SKILL.md"), "Read the attached file.\n").expect("skill file");
        fs::write(skill.join("helper.sh"), "#!/bin/sh\necho helper\n").expect("skill helper");
        fs::write(&cli, "#!/bin/sh\nexit 1\n").expect("placeholder cli");
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).expect("cli mode");
        Self {
            _temp: temp,
            root,
            friend,
            settings,
            signin,
            auth,
            cli,
            log,
            outside,
            skills_folder,
        }
    }

    fn write_cli(&self, body: &str) {
        let script = format!(
            "#!/bin/sh\nLOG={log}\n\
             : > \"$LOG/args.txt\"\n\
             for a in \"$@\"; do printf '%s\\n' \"$a\" >> \"$LOG/args.txt\"; done\n\
             printf '%s' \"$PWD\" > \"$LOG/cwd.txt\"\n\
             env | sort > \"$LOG/env.txt\"\n\
             cat > \"$LOG/stdin.txt\"\n\
             if [ -e \"$CODEX_HOME/auth.json\" ]; then printf yes > \"$LOG/auth_seen.txt\"; else printf no > \"$LOG/auth_seen.txt\"; fi\n\
             if [ -L \"$CODEX_HOME/auth.json\" ]; then readlink \"$CODEX_HOME/auth.json\" > \"$LOG/auth_link.txt\"; fi\n\
             ls -A \"$CODEX_HOME/skills\" 2>/dev/null | sort > \"$LOG/codex_skills.txt\" || true\n\
             ls -A \"$HOME/.agents/skills\" 2>/dev/null | sort > \"$LOG/agent_skills.txt\" || true\n\
             find . -maxdepth 4 -print 2>/dev/null | sort > \"$LOG/friend_files.txt\" || true\n\
             OUT=\"\"\nprev=\"\"\n\
             for a in \"$@\"; do\n  if [ \"$prev\" = \"--output-last-message\" ]; then OUT=\"$a\"; fi\n  prev=\"$a\"\ndone\n\
             {body}\n",
            log = sh_quote(self.log.to_str().expect("log path")),
        );
        fs::write(&self.cli, script).expect("write fake cli");
        fs::set_permissions(&self.cli, fs::Permissions::from_mode(0o755)).expect("cli mode");
    }

    fn write_raw_cli(&self, script: &str) {
        fs::write(&self.cli, script).expect("write raw fake cli");
        fs::set_permissions(&self.cli, fs::Permissions::from_mode(0o755)).expect("cli mode");
    }

    fn task(&self, text: &str, files: Vec<TaskFile>) -> FriendTask {
        FriendTask {
            task_id: "task-1".to_owned(),
            friend_id: "friend-a".to_owned(),
            friend_folder: self.friend.clone(),
            settings_home: self.settings.clone(),
            sign_in_folder: self.signin.clone(),
            text: text.to_owned(),
            files,
        }
    }

    fn auth_file_is_linked(&self) -> bool {
        let link = self.settings.join("codex").join("auth.json");
        let expected = fs::canonicalize(&self.auth).unwrap_or_else(|_| self.auth.clone());
        fs::read_link(&link).is_ok_and(|target| target == expected)
    }

    fn log_text(&self, name: &str) -> String {
        fs::read_to_string(self.log.join(name)).unwrap_or_default()
    }

    fn env(&self) -> BTreeMap<String, String> {
        self.log_text("env.txt")
            .lines()
            .filter_map(|line| {
                line.split_once('=')
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
            })
            .collect()
    }
}

fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn jwt(payload: &serde_json::Value) -> String {
    let header =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(payload).expect("payload json"));
    format!("{header}.{payload}.signature")
}

fn decode_jwt_payload(token: &str) -> serde_json::Value {
    let parts: Vec<&str> = token.split('.').collect();
    assert_eq!(parts.len(), 3);
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(parts[1])
        .expect("payload base64");
    serde_json::from_slice(&bytes).expect("payload json")
}

fn skills(fixture: &Fixture) -> FakeSkills {
    FakeSkills::new(
        vec![
            Skill {
                id: "read-file".to_owned(),
                name: "read-file".to_owned(),
                switched_on: true,
            },
            Skill {
                id: "disabled-skill".to_owned(),
                name: "disabled-skill".to_owned(),
                switched_on: false,
            },
        ],
        Some(fixture.skills_folder.clone()),
    )
}

fn make_runner(
    fixture: &Fixture,
    launcher: Arc<dyn BoxLauncher>,
    gate: Arc<FakeGate>,
    sign_in: Arc<FakeSignIn>,
    skills: Arc<FakeSkills>,
) -> CodexRunner {
    CodexRunner::new(launcher, gate, sign_in, skills, fixture.cli.clone())
}

fn default_runner(
    fixture: &Fixture,
) -> (
    CodexRunner,
    Arc<FakeBoxLauncher>,
    Arc<FakeGate>,
    Arc<FakeSignIn>,
    Arc<FakeSkills>,
) {
    let launcher = Arc::new(FakeBoxLauncher::new());
    let gate = Arc::new(FakeGate::new(18443));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let skills = Arc::new(skills(fixture));
    let runner = make_runner(
        fixture,
        launcher.clone(),
        gate.clone(),
        sign_in.clone(),
        skills.clone(),
    );
    (runner, launcher, gate, sign_in, skills)
}

async fn run(
    runner: &CodexRunner,
    task: FriendTask,
) -> Result<batonly_codex_runner::TaskResult, RunnerError> {
    tokio::time::timeout(
        Duration::from_secs(10),
        runner.run_task(task, RunControl::new()),
    )
    .await
    .expect("runner did not hang")
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn starts_codex_headless_with_tools_on_approvals_off_and_cleared_env() {
    let fixture = Fixture::new();
    fixture.write_cli(
        "printf 'answer from codex\\n' > \"$OUT\"\nprintf 'ran\\n' > \"$LOG/ran.txt\"\n",
    );
    let launcher = Arc::new(FakeBoxLauncher::new().with_wrapper(
        PathBuf::from("/bin/sh"),
        vec![
            "-c".to_owned(),
            "exec \"$@\"".to_owned(),
            "fakebox".to_owned(),
        ],
    ));
    let gate = Arc::new(FakeGate::new(18443));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let skills = Arc::new(skills(&fixture));
    let runner = make_runner(
        &fixture,
        launcher.clone(),
        gate.clone(),
        sign_in.clone(),
        skills.clone(),
    );
    let task = fixture.task(
        "read the attached note and answer",
        vec![TaskFile {
            name: "note.txt".to_owned(),
            bytes: b"attached text".to_vec(),
        }],
    );
    let result = run(&runner, task).await.expect("run succeeds");

    assert_eq!(result.answer, "answer from codex");
    assert_eq!(result.files.len(), 0);
    assert_eq!(result.record.task_id, "task-1");
    assert_eq!(result.record.friend_id, "friend-a");
    assert_eq!(result.record.agent, "codex");
    assert_eq!(result.record.exit_code, Some(0));
    assert_eq!(result.record.outcome, RunOutcome::Completed);
    assert!(!result.record.timed_out);
    assert!(!result.record.stopped);
    assert_eq!(result.record.gate_port, 18443);
    assert_eq!(result.record.skills, 1);
    assert_eq!(result.record.files_in, 1);
    assert_eq!(result.record.files_out, 0);

    let expected_friend = fs::canonicalize(&fixture.friend).expect("canonical friend folder");
    let expected_settings = fs::canonicalize(&fixture.settings).expect("canonical settings home");
    let expected_signin = fs::canonicalize(&fixture.signin).expect("canonical sign-in folder");
    let expected_home = expected_settings.join("home");
    let expected_codex_home = expected_settings.join("codex");
    let expected_tmp = fs::canonicalize(fixture.settings.join("tmp")).expect("canonical tmp");

    let requests = launcher.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].agent, AgentSpec::codex(fixture.cli.clone()));
    assert_eq!(requests[0].friend_folder, expected_friend);
    assert_eq!(requests[0].settings_home, expected_settings);
    assert_eq!(requests[0].sign_in_folder, expected_signin);
    assert_eq!(requests[0].limits, BoxLimits::default());
    assert_eq!(launcher.prepared_commands().len(), 1);

    let args: Vec<String> = fixture
        .log_text("args.txt")
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(args[0], "exec");
    if std::env::var_os("BATONLY_TEST_BOXED_TOOLS").is_some() {
        assert!(
            std::process::Command::new("/usr/bin/timeout")
                .env_clear()
                .env("HOME", std::env::var_os("HOME").unwrap())
                .args(["--kill-after=2", "55", "/usr/bin/python3", "-I"])
                .arg("../../scripts/contract/boxed-tools.py")
                .arg("codex")
                .args(&args)
                .status()
                .unwrap()
                .success()
        );
    }
    assert!(args.contains(&"--strict-config".to_owned()));
    assert!(args.contains(&"--no-subagents".to_owned()));
    for feature in [
        "apps",
        "plugins",
        "remote_plugin",
        "skill_mcp_dependency_install",
    ] {
        assert!(args.windows(2).any(|pair| pair == ["--disable", feature]));
    }
    assert!(args.windows(2).any(|pair| pair == ["-c", "mcp_servers={}"]));
    assert!(args.contains(&"--skip-git-repo-check".to_owned()));
    assert!(args.contains(&"--json".to_owned()));
    assert!(args.contains(&"--dangerously-bypass-approvals-and-sandbox".to_owned()));
    let cd = args.iter().position(|a| a == "--cd").expect("--cd");
    assert_eq!(args[cd + 1], expected_friend.to_string_lossy());
    let out_flag = args
        .iter()
        .position(|a| a == "--output-last-message")
        .expect("--output-last-message");
    let last_message = PathBuf::from(&args[out_flag + 1]);
    assert!(last_message.starts_with(&expected_tmp));
    assert_eq!(args.last().map(String::as_str), Some("-"));
    assert!(
        !args
            .iter()
            .any(|a| a.contains("approval_policy") || a.contains("read-only"))
    );

    assert_eq!(
        fixture.log_text("stdin.txt"),
        "read the attached note and answer"
    );
    assert_eq!(
        fixture.log_text("cwd.txt"),
        expected_friend.to_string_lossy()
    );
    assert_eq!(fixture.log_text("auth_seen.txt"), "yes");
    assert!(fixture.auth_file_is_linked());

    let env = fixture.env();
    assert_eq!(
        env.get("HOME").map(String::as_str),
        Some(expected_home.to_string_lossy().as_ref())
    );
    assert_eq!(
        env.get("CODEX_HOME").map(String::as_str),
        Some(expected_codex_home.to_string_lossy().as_ref())
    );
    assert_eq!(
        env.get("TMPDIR").map(String::as_str),
        Some(expected_tmp.to_string_lossy().as_ref())
    );
    assert_eq!(
        env.get("HTTPS_PROXY").map(String::as_str),
        Some("http://127.0.0.1:18443")
    );
    assert_eq!(
        env.get("https_proxy").map(String::as_str),
        Some("http://127.0.0.1:18443")
    );
    assert_eq!(
        env.get("HTTP_PROXY").map(String::as_str),
        Some("http://127.0.0.1:18443")
    );
    assert_eq!(
        env.get("ALL_PROXY").map(String::as_str),
        Some("http://127.0.0.1:18443")
    );
    assert_eq!(env.get("NO_PROXY").map(String::as_str), Some(""));
    assert_eq!(env.get("no_proxy").map(String::as_str), Some(""));
    assert_eq!(
        env.get("CODEX_CA_CERTIFICATE").map(String::as_str),
        Some("/private/etc/ssl/cert.pem")
    );
    assert_eq!(
        env.get("SSL_CERT_FILE").map(String::as_str),
        Some("/private/etc/ssl/cert.pem")
    );
    assert!(!env.contains_key("CLAUDE_CODE_TMPDIR"));
    assert_eq!(
        env.get("CODEX_DISABLE_UPDATE_CHECK").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        env.get("GIT_TERMINAL_PROMPT").map(String::as_str),
        Some("0")
    );
    assert_eq!(env.get("USER").map(String::as_str), Some("batonly"));
    assert_eq!(env.get("TERM").map(String::as_str), Some("dumb"));
    assert!(
        !env.keys()
            .any(|k| k.starts_with("ORCA_") || k.starts_with("PI_") || k.starts_with("CARGO_"))
    );
    assert!(!env.contains_key("AWS_SECRET_ACCESS_KEY"));
    let host_codex_home = std::env::var("CODEX_HOME").unwrap_or_default();
    if !host_codex_home.is_empty() {
        assert_ne!(
            env.get("CODEX_HOME").map(String::as_str),
            Some(host_codex_home.as_str())
        );
    }

    let config =
        fs::read_to_string(fixture.settings.join("codex").join("config.toml")).expect("config");
    assert!(config.contains("approval_policy = \"never\""));
    assert!(config.contains("sandbox_mode = \"danger-full-access\""));
    assert!(config.contains("project_doc_max_bytes = 0"));
    assert!(!last_message.exists(), "last-message file is removed");
    assert_eq!(
        fs::read_dir(fixture.settings.join("tmp"))
            .expect("tmp")
            .count(),
        0
    );

    let friend_listing = fixture.log_text("friend_files.txt");
    assert!(friend_listing.contains("./note.txt"));
    assert!(!friend_listing.contains("auth.json"));
    let note_mode = fs::metadata(fixture.friend.join("note.txt"))
        .expect("note")
        .permissions()
        .mode();
    assert_eq!(note_mode & 0o111, 0, "attachments are never executable");

    assert_eq!(fixture.log_text("codex_skills.txt").trim(), "read-file");
    assert_eq!(fixture.log_text("agent_skills.txt").trim(), "read-file");
    assert!(
        !fixture
            .settings
            .join("codex/skills/disabled-skill")
            .exists()
    );
    assert!(
        fixture
            .settings
            .join("codex/skills/read-file/SKILL.md")
            .is_file()
    );
    assert!(
        fixture
            .settings
            .join("home/.agents/skills/read-file/SKILL.md")
            .is_file()
    );

    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);
    assert_eq!(
        gate.host_calls(),
        vec![vec![
            "api.openai.com".to_owned(),
            "auth.openai.com".to_owned(),
            "chatgpt.com".to_owned()
        ]]
    );
    let contexts = sign_in.contexts();
    assert_eq!(contexts.len(), 1);
    assert_eq!(contexts[0].friend_folder, expected_friend);
    assert_eq!(contexts[0].settings_home, expected_settings);
    assert_eq!(contexts[0].sign_in_folder, expected_signin);
    assert_eq!(sign_in.starts(), 0);
    assert_eq!(skills.folder_calls(), 1);
}

#[tokio::test]
async fn task_text_and_files_become_answer_result_files_and_record() {
    let fixture = Fixture::new();
    fixture.write_cli(
        "cat input.txt > result.txt\n\
         printf 'changed' > input2.txt\n\
         mkdir -p nested\n\
         cp binary.bin nested/copy.bin\n\
         printf 'mapped answer\\n' > \"$OUT\"\n",
    );
    let (runner, _launcher, gate, _sign_in, _skills) = default_runner(&fixture);
    let task = fixture.task(
        "make a result",
        vec![
            TaskFile {
                name: "input.txt".to_owned(),
                bytes: b"original".to_vec(),
            },
            TaskFile {
                name: "input2.txt".to_owned(),
                bytes: b"old".to_vec(),
            },
            TaskFile {
                name: "binary.bin".to_owned(),
                bytes: vec![0, 159, 146, 150, 10],
            },
        ],
    );
    let result = run(&runner, task).await.expect("run succeeds");
    assert_eq!(result.answer, "mapped answer");
    let names: Vec<&str> = result.files.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, vec!["input2.txt", "nested/copy.bin", "result.txt"]);
    assert_eq!(result.files[0].bytes, b"changed");
    assert_eq!(result.files[1].bytes, vec![0, 159, 146, 150, 10]);
    assert_eq!(result.files[2].bytes, b"original");
    assert_eq!(result.record.files_in, 3);
    assert_eq!(result.record.files_out, 3);
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);
    let json = serde_json::to_string(&result.record).expect("record serializes");
    assert!(json.contains("\"outcome\":\"completed\""));
    assert!(!json.contains("secret-refresh-token"));
}

#[tokio::test]
async fn answer_falls_back_to_jsonl_events_when_output_file_is_absent() {
    let fixture = Fixture::new();
    fixture.write_cli(
        "printf '%s\\n' '{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"first\"}}' '{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"second\"}}'\n",
    );
    let (runner, _launcher, gate, _sign_in, _skills) = default_runner(&fixture);
    let result = run(&runner, fixture.task("answer", Vec::new()))
        .await
        .expect("run succeeds");
    assert_eq!(result.answer, "second");
    assert!(result.record.stdout.contains("\"second\""));
    assert_eq!(gate.closes(), 1);
}

#[tokio::test]
async fn stdout_and_stderr_are_bounded_and_counted() {
    let fixture = Fixture::new();
    fixture.write_cli("printf 'abcdefghij'\nprintf '0123456789' >&2\nprintf 'ok' > \"$OUT\"\n");
    let mut runner = default_runner(&fixture).0;
    runner = runner.with_limits(BoxLimits {
        max_output_bytes: 5,
        ..BoxLimits::default()
    });
    let result = run(&runner, fixture.task("bounded", Vec::new()))
        .await
        .expect("run succeeds");
    assert_eq!(result.record.stdout, "abcde");
    assert_eq!(result.record.stderr, "01234");
    assert_eq!(result.record.stdout_bytes, 10);
    assert_eq!(result.record.stderr_bytes, 10);
    assert!(result.record.output_truncated);
    assert_eq!(result.answer, "ok");
}

#[tokio::test]
async fn no_box_refuses_before_gate_sign_in_skills_or_cli() {
    let fixture = Fixture::new();
    fixture.write_cli("printf ran > \"$LOG/ran.txt\"\nprintf 'answer' > \"$OUT\"\n");
    let gate = Arc::new(FakeGate::new(18443));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let skills = Arc::new(skills(&fixture));
    let runner = make_runner(
        &fixture,
        Arc::new(FakeBoxLauncher::unavailable("no sandbox")),
        gate.clone(),
        sign_in.clone(),
        skills.clone(),
    );
    let error = run(&runner, fixture.task("hello", Vec::new()))
        .await
        .expect_err("must refuse");
    assert!(matches!(error, RunnerError::Box(BoxError::Unavailable(_))));
    assert!(!fixture.log.join("ran.txt").exists());
    assert_eq!(gate.opens(), 0);
    assert_eq!(gate.closes(), 0);
    assert_eq!(sign_in.contexts().len(), 0);
    assert_eq!(skills.folder_calls(), 0);
    assert!(!fixture.settings.join("codex").exists());
    assert!(!fixture.friend.join("auth.json").exists());

    let missing = make_runner(
        &fixture,
        Arc::new(NoRealBoxLauncher),
        gate.clone(),
        sign_in.clone(),
        skills.clone(),
    );
    let error = run(&missing, fixture.task("hello", Vec::new()))
        .await
        .expect_err("must refuse");
    assert!(matches!(error, RunnerError::Box(BoxError::NoRealBox)));
    assert_eq!(gate.opens(), 0);

    let refusing = CodexRunner::refusing();
    let error = run(&refusing, fixture.task("hello", Vec::new()))
        .await
        .expect_err("must refuse");
    assert!(matches!(error, RunnerError::Box(BoxError::NoRealBox)));
    assert!(!fixture.log.join("ran.txt").exists());
}

#[tokio::test]
async fn shell_installer_program_path_under_codex_is_passed_to_the_box() {
    let fixture = Fixture::new();
    fixture.write_cli("printf 'shell answer\n' > \"$OUT\"\n");
    let program = fixture.root.join(".codex").join("bin").join("codex");
    fs::create_dir_all(program.parent().expect("program parent")).expect("program dir");
    fs::copy(&fixture.cli, &program).expect("copy fake cli");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("program mode");
    let launcher = Arc::new(FakeBoxLauncher::new());
    let gate = Arc::new(FakeGate::new(18443));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let skills = Arc::new(skills(&fixture));
    let runner = CodexRunner::new(
        launcher.clone(),
        gate.clone(),
        sign_in,
        skills,
        program.clone(),
    );
    let result = run(&runner, fixture.task("hello", Vec::new()))
        .await
        .expect("shell installer path is used");
    assert_eq!(result.answer, "shell answer");
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);
    let requests = launcher.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].agent.program, program);
}

#[tokio::test]
async fn prepare_failure_closes_gate_and_never_starts_cli() {
    let fixture = Fixture::new();
    fixture.write_cli("printf ran > \"$LOG/ran.txt\"\nprintf 'answer' > \"$OUT\"\n");
    let gate = Arc::new(FakeGate::new(18443));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let skills = Arc::new(skills(&fixture));
    let runner = make_runner(
        &fixture,
        Arc::new(FakeBoxLauncher::failing_prepare("profile refused")),
        gate.clone(),
        sign_in,
        skills,
    );
    let error = run(&runner, fixture.task("hello", Vec::new()))
        .await
        .expect_err("must refuse");
    assert!(matches!(error, RunnerError::Box(BoxError::Failed(_))));
    assert!(!fixture.log.join("ran.txt").exists());
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);
    assert_eq!(
        fs::read_dir(fixture.settings.join("tmp"))
            .expect("tmp")
            .count(),
        0
    );
}

#[tokio::test]
async fn sign_in_state_and_missing_credential_errors_stop_before_gate() {
    let fixture = Fixture::new();
    fixture.write_cli("printf ran > \"$LOG/ran.txt\"\nprintf 'answer' > \"$OUT\"\n");
    let launcher = Arc::new(FakeBoxLauncher::new());
    let gate = Arc::new(FakeGate::new(18443));
    let skills = Arc::new(skills(&fixture));

    let signed_out = Arc::new(FakeSignIn::signed_out());
    let runner = make_runner(
        &fixture,
        launcher.clone(),
        gate.clone(),
        signed_out.clone(),
        skills.clone(),
    );
    let error = run(&runner, fixture.task("hello", Vec::new()))
        .await
        .expect_err("signed out");
    assert!(matches!(error, RunnerError::SignInRequired));
    assert_eq!(signed_out.starts(), 0);
    assert_eq!(gate.opens(), 0);
    assert!(!fixture.log.join("ran.txt").exists());

    let failing = Arc::new(FakeSignIn::failing_state("state unreadable"));
    let runner = make_runner(
        &fixture,
        launcher.clone(),
        gate.clone(),
        failing,
        skills.clone(),
    );
    let error = run(&runner, fixture.task("hello", Vec::new()))
        .await
        .expect_err("state fails");
    assert!(matches!(error, RunnerError::SignIn(_)));
    assert_eq!(gate.opens(), 0);

    let signed_in = Arc::new(FakeSignIn::signed_in());
    fs::remove_file(&fixture.auth).expect("remove auth");
    let runner = make_runner(&fixture, launcher, gate.clone(), signed_in, skills);
    let error = run(&runner, fixture.task("hello", Vec::new()))
        .await
        .expect_err("missing credential");
    assert!(matches!(error, RunnerError::SignInCredentialMissing(_)));
    assert_eq!(gate.opens(), 0);
    assert!(!fixture.log.join("ran.txt").exists());
}

#[tokio::test]
async fn layout_isolation_and_input_validation_refuse_bad_paths() {
    let fixture = Fixture::new();
    fixture.write_cli("printf ran > \"$LOG/ran.txt\"\nprintf 'answer' > \"$OUT\"\n");
    let (runner, _launcher, gate, _sign_in, _skills) = default_runner(&fixture);

    let mut nested = fixture.task("nested", Vec::new());
    nested.settings_home = fixture.friend.join("settings");
    let error = run(&runner, nested).await.expect_err("nested");
    assert!(matches!(error, RunnerError::InvalidLayout(_)));
    assert_eq!(gate.opens(), 0);

    let link = fixture.root.join("friend-link");
    std::os::unix::fs::symlink(&fixture.friend, &link).expect("symlink");
    let mut linked = fixture.task("linked", Vec::new());
    linked.friend_folder = link;
    let error = run(&runner, linked).await.expect_err("symlink layout");
    assert!(matches!(error, RunnerError::InvalidLayout(_)));
    assert_eq!(gate.opens(), 0);

    let escape = fixture.task(
        "escape",
        vec![TaskFile {
            name: "../escape.txt".to_owned(),
            bytes: b"no".to_vec(),
        }],
    );
    let error = run(&runner, escape).await.expect_err("traversal");
    assert!(matches!(error, RunnerError::InvalidInput(_)));
    assert_eq!(gate.opens(), 0);
    assert!(!fixture.root.join("escape.txt").exists());

    let duplicate = fixture.task(
        "duplicate",
        vec![
            TaskFile {
                name: "same.txt".to_owned(),
                bytes: b"a".to_vec(),
            },
            TaskFile {
                name: "same.txt".to_owned(),
                bytes: b"b".to_vec(),
            },
        ],
    );
    let error = run(&runner, duplicate).await.expect_err("duplicate");
    assert!(matches!(error, RunnerError::InvalidInput(_)));
    assert_eq!(gate.opens(), 0);

    let secret = fixture.outside.join("secret.txt");
    fs::write(&secret, b"outside secret").expect("secret");
    std::os::unix::fs::symlink(&secret, fixture.friend.join("planted.txt")).expect("planted link");
    let planted = fixture.task(
        "planted",
        vec![TaskFile {
            name: "planted.txt".to_owned(),
            bytes: b"overwrite".to_vec(),
        }],
    );
    let error = run(&runner, planted).await.expect_err("planted symlink");
    assert!(matches!(error, RunnerError::Io { .. }));
    assert_eq!(fs::read(&secret).expect("secret read"), b"outside secret");
    assert!(!fixture.log.join("ran.txt").exists());
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);
}

#[tokio::test]
async fn result_collection_skips_symlinks_and_respects_limits() {
    let fixture = Fixture::new();
    let secret = fixture.outside.join("secret.txt");
    fs::write(&secret, b"do not leak").expect("secret");
    fixture.write_cli(&format!(
        "ln -s {} leaked.txt\nprintf 'result' > result.txt\nprintf 'ok' > \"$OUT\"\n",
        sh_quote(secret.to_str().expect("secret path"))
    ));
    let (runner, _launcher, gate, _sign_in, _skills) = default_runner(&fixture);
    let result = run(&runner, fixture.task("leak", Vec::new()))
        .await
        .expect("run succeeds");
    let names: Vec<&str> = result.files.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, vec!["result.txt"]);
    assert_eq!(result.files[0].bytes, b"result");
    assert_eq!(result.record.files_out, 1);
    assert_eq!(gate.closes(), 1);

    let too_many_files = Fixture::new();
    too_many_files.write_cli("printf a > a.txt\nprintf b > b.txt\nprintf ok > \"$OUT\"\n");
    let runner = default_runner(&too_many_files).0.with_limits(BoxLimits {
        max_output_files: 1,
        ..BoxLimits::default()
    });
    let error = run(&runner, too_many_files.task("limit", Vec::new()))
        .await
        .expect_err("too many results");
    assert!(matches!(error, RunnerError::OutputLimitExceeded(_)));

    let too_large_file = Fixture::new();
    too_large_file.write_cli("printf abcd > big.txt\nprintf ok > \"$OUT\"\n");
    let runner = default_runner(&too_large_file).0.with_limits(BoxLimits {
        max_output_file_bytes: 3,
        ..BoxLimits::default()
    });
    let error = run(&runner, too_large_file.task("limit", Vec::new()))
        .await
        .expect_err("large result");
    assert!(matches!(error, RunnerError::OutputLimitExceeded(_)));

    let too_many_inputs = Fixture::new();
    too_many_inputs.write_cli("printf ran > \"$LOG/ran.txt\"\nprintf ok > \"$OUT\"\n");
    let runner = default_runner(&too_many_inputs).0.with_limits(BoxLimits {
        max_input_files: 1,
        ..BoxLimits::default()
    });
    let task = too_many_inputs.task(
        "too many",
        vec![
            TaskFile {
                name: "one.txt".to_owned(),
                bytes: b"1".to_vec(),
            },
            TaskFile {
                name: "two.txt".to_owned(),
                bytes: b"2".to_vec(),
            },
        ],
    );
    let error = run(&runner, task).await.expect_err("too many inputs");
    assert!(matches!(
        error,
        RunnerError::TooManyInputFiles { count: 2, max: 1 }
    ));
    assert!(!too_many_inputs.log.join("ran.txt").exists());

    let large_input = Fixture::new();
    large_input.write_cli("printf ran > \"$LOG/ran.txt\"\nprintf ok > \"$OUT\"\n");
    let runner = default_runner(&large_input).0.with_limits(BoxLimits {
        max_input_file_bytes: 3,
        ..BoxLimits::default()
    });
    let task = large_input.task(
        "large",
        vec![TaskFile {
            name: "big.bin".to_owned(),
            bytes: b"abcd".to_vec(),
        }],
    );
    let error = run(&runner, task).await.expect_err("large input");
    assert!(matches!(error, RunnerError::InputTooLarge { .. }));
    assert!(!large_input.log.join("ran.txt").exists());
}

#[tokio::test]
async fn total_input_limit_refuses_before_gate_or_spawn() {
    let fixture = Fixture::new();
    fixture.write_cli("printf ran > \"$LOG/ran.txt\"\nprintf ok > \"$OUT\"\n");
    let (runner, _launcher, gate, _sign_in, _skills) = default_runner(&fixture);
    let runner = runner.with_limits(BoxLimits {
        max_total_input_bytes: 3,
        ..BoxLimits::default()
    });
    let task = fixture.task(
        "total",
        vec![
            TaskFile {
                name: "a.bin".to_owned(),
                bytes: b"12".to_vec(),
            },
            TaskFile {
                name: "b.bin".to_owned(),
                bytes: b"34".to_vec(),
            },
        ],
    );
    let error = run(&runner, task).await.expect_err("total input limit");
    assert!(matches!(error, RunnerError::InvalidInput(_)), "{error:?}");
    assert!(error.to_string().contains("total limit"), "{error}");
    assert!(!fixture.log.join("ran.txt").exists());
    assert_eq!((gate.opens(), gate.closes()), (0, 0));
}

#[tokio::test]
async fn timeout_kills_the_whole_process_group_and_cleans_up() {
    let fixture = Fixture::new();
    let log = sh_quote(fixture.log.to_str().expect("log"));
    fixture.write_raw_cli(&format!(
        "#!/bin/sh\nLOG={log}\n\
         trap '' TERM\n\
         ( trap '' TERM; sleep 30 ) &\n\
         echo $! > \"$LOG/child.pid\"\n\
         while :; do sleep 1; done\n"
    ));
    let mut runner = default_runner(&fixture).0;
    runner = runner
        .with_limits(BoxLimits {
            wall_clock: Duration::from_millis(700),
            ..BoxLimits::default()
        })
        .with_kill_grace(Duration::from_millis(120));
    let started = Instant::now();
    let error = run(&runner, fixture.task("hang", Vec::new()))
        .await
        .expect_err("times out");
    assert!(matches!(error, RunnerError::TimedOut { .. }));
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(2), "timeout took {elapsed:?}");
    let gate = default_runner(&fixture).2;
    let _ = gate;
    assert_eq!(
        fs::read_dir(fixture.settings.join("tmp"))
            .expect("tmp")
            .count(),
        0
    );
    let child_pid = fs::read_to_string(fixture.log.join("child.pid"))
        .expect("child pid")
        .trim()
        .to_owned();
    let child_pid: u32 = child_pid.parse().expect("pid number");
    let mut dead = false;
    for _ in 0..50 {
        if !process_alive(child_pid) {
            dead = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(dead, "grandchild process {child_pid} survived timeout");
}

#[tokio::test]
async fn stop_cancels_a_running_task_and_closes_the_gate() {
    let fixture = Fixture::new();
    fixture.write_cli(
        "trap '' TERM\n\
         printf ready > \"$LOG/ready.txt\"\n\
         sleep 30\n",
    );
    let launcher = Arc::new(FakeBoxLauncher::new());
    let gate = Arc::new(FakeGate::new(18443));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let skills = Arc::new(skills(&fixture));
    let runner = Arc::new(
        make_runner(&fixture, launcher, gate.clone(), sign_in, skills)
            .with_kill_grace(Duration::from_millis(120)),
    );
    let control = RunControl::new();
    let control_for_run = control.clone();
    let task = fixture.task("stop me", Vec::new());
    let handle = tokio::spawn(async move { runner.run_task(task, control_for_run).await });
    let mut ready = false;
    for _ in 0..200 {
        if fixture.log.join("ready.txt").exists() {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(ready, "fake CLI did not start");
    let started = Instant::now();
    control.stop();
    let result = tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("stop did not hang")
        .expect("join");
    assert!(matches!(result, Err(RunnerError::Cancelled)));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);
    assert_eq!(
        fs::read_dir(fixture.settings.join("tmp"))
            .expect("tmp")
            .count(),
        0
    );
}

fn process_alive(pid: u32) -> bool {
    let status = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(format!("kill -0 {pid} 2>/dev/null"))
        .status();
    if !status.is_ok_and(|s| s.success()) {
        return false;
    }
    let state = std::process::Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "stat="])
        .output();
    if let Ok(output) = state {
        let text = String::from_utf8_lossy(&output.stdout);
        if text.trim_start().starts_with('Z') {
            return false;
        }
    }
    true
}

#[tokio::test]
async fn normal_exit_kills_leftover_group_and_does_not_follow_last_message_symlink() {
    let fixture = Fixture::new();
    let outside = fixture.outside.join("secret.txt");
    fs::write(&outside, b"do not read outside").expect("outside secret");
    fixture.write_cli(&format!(
        "( trap '' TERM; sleep 30 ) &\n\
         echo $! > \"$LOG/child.pid\"\n\
         ln -s {} \"$OUT\"\n\
         printf '%s\\n' '{{\"type\":\"item.completed\",\"item\":{{\"type\":\"agent_message\",\"text\":\"safe answer\"}}}}'\n",
        sh_quote(outside.to_str().expect("outside path"))
    ));
    let (runner, _launcher, gate, _sign_in, _skills) = default_runner(&fixture);
    let result = run(&runner, fixture.task("cleanup", Vec::new()))
        .await
        .expect("run succeeds");
    assert_eq!(result.answer, "safe answer");
    assert!(!result.answer.contains("do not read outside"));
    assert!(fixture.log.join("child.pid").exists());
    let child_pid: u32 = fs::read_to_string(fixture.log.join("child.pid"))
        .expect("child pid")
        .trim()
        .parse()
        .expect("pid");
    let mut dead = false;
    for _ in 0..50 {
        if !process_alive(child_pid) {
            dead = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        dead,
        "background process {child_pid} survived a normal exit"
    );
    assert_eq!(
        fs::read(&outside).expect("outside still there"),
        b"do not read outside"
    );
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);
}

#[tokio::test]
async fn gate_failures_are_reported_and_close_is_called() {
    let fixture = Fixture::new();
    fixture.write_cli("printf ran > \"$LOG/ran.txt\"\nprintf ok > \"$OUT\"\n");
    let launcher = Arc::new(FakeBoxLauncher::new());
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let skills = Arc::new(skills(&fixture));
    let open_gate = Arc::new(FakeGate::failing_open("no listener"));
    let runner = make_runner(
        &fixture,
        launcher.clone(),
        open_gate.clone(),
        sign_in.clone(),
        skills.clone(),
    );
    let error = run(&runner, fixture.task("open gate", Vec::new()))
        .await
        .expect_err("open fails");
    assert!(matches!(error, RunnerError::Gate(reason) if reason.contains("no listener")));
    assert!(!fixture.log.join("ran.txt").exists());
    assert_eq!(open_gate.opens(), 0);
    assert_eq!(open_gate.closes(), 0);

    let close_gate = Arc::new(FakeGate::failing_close("close failed"));
    let runner = make_runner(&fixture, launcher, close_gate.clone(), sign_in, skills);
    let error = run(&runner, fixture.task("close gate", Vec::new()))
        .await
        .expect_err("close fails");
    assert!(matches!(error, RunnerError::Gate(reason) if reason.contains("close failed")));
    assert_eq!(close_gate.closes(), 1);
    assert_eq!(
        fs::read_dir(fixture.settings.join("tmp"))
            .expect("tmp")
            .count(),
        0
    );
}

#[tokio::test]
async fn skills_and_spawn_failures_close_the_gate() {
    let fixture = Fixture::new();
    fixture.write_cli("printf ok > \"$OUT\"\n");
    let launcher = Arc::new(FakeBoxLauncher::new());
    let gate = Arc::new(FakeGate::new(18443));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let failing_skills = Arc::new(FakeSkills::failing_folder("unreadable"));
    let runner = make_runner(
        &fixture,
        launcher.clone(),
        gate.clone(),
        sign_in.clone(),
        failing_skills,
    );
    let error = run(&runner, fixture.task("skills", Vec::new()))
        .await
        .expect_err("skills fail");
    assert!(matches!(error, RunnerError::Skills(_)));
    assert_eq!(gate.opens(), 0);
    assert_eq!(gate.closes(), 0);

    let skills = Arc::new(skills(&fixture));
    let runner = CodexRunner::new(
        launcher,
        gate.clone(),
        sign_in,
        skills,
        fixture.root.join("bin").join("missing-codex"),
    );
    let error = run(&runner, fixture.task("spawn", Vec::new()))
        .await
        .expect_err("spawn fails");
    assert!(matches!(error, RunnerError::Spawn(_)));
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);
}

#[tokio::test]
async fn agent_failure_and_missing_answer_are_errors() {
    let fixture = Fixture::new();
    fixture.write_cli("printf 'some out'\nprintf 'boom on stderr' >&2\nexit 7\n");
    let (runner, _launcher, gate, _sign_in, _skills) = default_runner(&fixture);
    let error = run(&runner, fixture.task("fail", Vec::new()))
        .await
        .expect_err("exit 7");
    match error {
        RunnerError::AgentFailed {
            status,
            stdout,
            stderr,
        } => {
            assert!(status.contains('7'), "status was {status}");
            assert!(stdout.contains("some out"));
            assert!(stderr.contains("boom on stderr"));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);

    let empty = Fixture::new();
    empty.write_cli("printf '{\"type\":\"other\"}\\n'\n");
    let (runner, _launcher, gate, _sign_in, _skills) = default_runner(&empty);
    let error = run(&runner, empty.task("no answer", Vec::new()))
        .await
        .expect_err("missing answer");
    assert!(matches!(error, RunnerError::MissingAnswer));
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);
}

#[tokio::test]
async fn refreshed_credential_is_written_back_and_relinked() {
    let fixture = Fixture::new();
    fixture.write_cli(
        "printf '%s\\n' '{\"last_refresh\":\"2030-01-01T00:00:00Z\",\"tokens\":{\"access_token\":\"new-access\",\"refresh_token\":\"new-refresh\"}}' > \"$CODEX_HOME/auth.json.tmp\"\n\
         mv \"$CODEX_HOME/auth.json.tmp\" \"$CODEX_HOME/auth.json\"\n\
         printf 'refreshed answer\\n' > \"$OUT\"\n",
    );
    let (runner, _launcher, _gate, _sign_in, _skills) = default_runner(&fixture);
    let result = run(&runner, fixture.task("refresh", Vec::new()))
        .await
        .expect("run succeeds");
    assert_eq!(result.answer, "refreshed answer");
    let shared: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&fixture.auth).expect("shared auth"))
            .expect("json");
    assert_eq!(shared["tokens"]["refresh_token"], "new-refresh");
    assert_eq!(shared["tokens"]["access_token"], "new-access");
    assert_eq!(
        fs::metadata(&fixture.auth)
            .expect("auth meta")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert!(
        fixture.auth_file_is_linked(),
        "per-friend auth is a link again"
    );
    let record = serde_json::to_string(&result.record).expect("record json");
    assert!(!record.contains("new-refresh"));
    assert!(!record.contains("new-access"));
    assert!(!fixture.friend.join("auth.json").exists());
}

#[tokio::test]
async fn empty_refreshed_auth_never_overwrites_the_sharing_sign_in() {
    let fixture = Fixture::new();
    fixture.write_cli(
        "printf '' > \"$CODEX_HOME/auth.json.tmp\"\n\
         mv \"$CODEX_HOME/auth.json.tmp\" \"$CODEX_HOME/auth.json\"\n\
         printf 'answer\\n' > \"$OUT\"\n",
    );
    let (runner, _launcher, _gate, _sign_in, _skills) = default_runner(&fixture);
    let before = fs::read(&fixture.auth).unwrap();
    let error = run(&runner, fixture.task("task a", Vec::new()))
        .await
        .expect_err("empty refresh must fail");
    assert!(
        error.to_string().contains("empty")
            || error.to_string().contains("valid JSON")
            || error.to_string().contains("credential"),
        "unexpected error: {error}"
    );
    assert_eq!(
        fs::read(&fixture.auth).unwrap(),
        before,
        "a failed refresh must leave the real sharing sign-in byte-identical"
    );
}

#[tokio::test]
async fn forced_expiry_refresh_writes_back_and_second_friend_reads_it() {
    let fixture = Fixture::new();
    fixture.write_cli(
        "N=0\n\
         if [ -f \"$LOG/count\" ]; then N=$(cat \"$LOG/count\"); fi\n\
         N=$((N+1))\n\
         printf '%s' \"$N\" > \"$LOG/count\"\n\
         cp \"$CODEX_HOME/auth.json\" \"$LOG/seen-$N.json\"\n\
         printf '{\"last_refresh\":\"2030-01-01T00:00:00Z\",\"tokens\":{\"access_token\":\"new-access-%s\",\"refresh_token\":\"new-refresh-%s\"}}' \"$N\" \"$N\" > \"$CODEX_HOME/auth.json.tmp\"\n\
         mv \"$CODEX_HOME/auth.json.tmp\" \"$CODEX_HOME/auth.json\"\n\
         printf 'refreshed answer\n' > \"$OUT\"\n",
    );
    let (runner, _launcher, gate, _sign_in, _skills) = default_runner(&fixture);
    expire_codex_token_at(&fixture.signin, 1_800_000_000, ExpiryStrategy::Auto)
        .expect("force expiry");
    let result_a = run(&runner, fixture.task("task a", Vec::new()))
        .await
        .expect("friend a task after forced expiry");
    assert_eq!(result_a.answer, "refreshed answer");
    let shared: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&fixture.auth).expect("shared auth"))
            .expect("json");
    assert_eq!(shared["tokens"]["refresh_token"], "new-refresh-1");
    assert_eq!(shared["last_refresh"], "2030-01-01T00:00:00Z");
    assert!(fixture.auth_file_is_linked());

    let friend_b = fixture.root.join("friend-b");
    let settings_b = fixture.root.join("settings-b");
    let result_b = run(
        &runner,
        FriendTask {
            task_id: "task-b".to_owned(),
            friend_id: "friend-b".to_owned(),
            friend_folder: friend_b,
            settings_home: settings_b.clone(),
            sign_in_folder: fixture.signin.clone(),
            text: "task b".to_owned(),
            files: Vec::new(),
        },
    )
    .await
    .expect("friend b task after refresh");
    assert_eq!(result_b.answer, "refreshed answer");
    let seen_b: serde_json::Value =
        serde_json::from_str(&fixture.log_text("seen-2.json")).expect("seen b json");
    assert_eq!(seen_b["tokens"]["refresh_token"], "new-refresh-1");
    let shared_b: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&fixture.auth).expect("shared auth"))
            .expect("json");
    assert_eq!(shared_b["tokens"]["refresh_token"], "new-refresh-2");
    let link_b = settings_b.join("codex").join("auth.json");
    assert!(
        fs::symlink_metadata(&link_b)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::canonicalize(&link_b).unwrap(),
        fs::canonicalize(&fixture.auth).unwrap()
    );
    assert_eq!(gate.opens(), 2);
    assert_eq!(gate.closes(), 2);
}

#[tokio::test]
async fn concurrent_tasks_share_one_gate_lease_and_close_after_the_last() {
    let fixture = Fixture::new();
    let log = sh_quote(fixture.log.to_str().expect("log"));
    fixture.write_raw_cli(&format!(
        "#!/bin/sh\nLOG={log}\n\
         name=$(basename \"$PWD\")\n\
         OUT=\"\"\nprev=\"\"\n\
         for a in \"$@\"; do\n  if [ \"$prev\" = \"--output-last-message\" ]; then OUT=\"$a\"; fi\n  prev=\"$a\"\ndone\n\
         printf started > \"$LOG/started-$name.txt\"\n\
         i=0\n\
         while [ ! -f \"$LOG/started-friend-a.txt\" ] || [ ! -f \"$LOG/started-friend-b.txt\" ]; do\n  i=$((i+1)); [ \"$i\" -gt 300 ] && break; sleep 0.02\ndone\n\
         if [ \"$name\" = \"friend-a\" ]; then\n  printf 'answer-a' > \"$OUT\"\nelse\n  while [ ! -f \"$LOG/go-b.txt\" ]; do sleep 0.02; done\n  printf 'answer-b' > \"$OUT\"\nfi\n"
    ));
    for name in ["friend-a", "friend-b", "settings-a", "settings-b"] {
        fs::create_dir_all(fixture.root.join(name)).expect("task dir");
    }
    let launcher = Arc::new(FakeBoxLauncher::new());
    let gate = Arc::new(FakeGate::new(18443));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let skills = Arc::new(skills(&fixture));
    let runner = Arc::new(make_runner(
        &fixture,
        launcher,
        gate.clone(),
        sign_in,
        skills,
    ));
    let task_a = FriendTask {
        task_id: "task-a".to_owned(),
        friend_id: "friend-a".to_owned(),
        friend_folder: fixture.root.join("friend-a"),
        settings_home: fixture.root.join("settings-a"),
        sign_in_folder: fixture.signin.clone(),
        text: "a".to_owned(),
        files: Vec::new(),
    };
    let task_b = FriendTask {
        task_id: "task-b".to_owned(),
        friend_id: "friend-b".to_owned(),
        friend_folder: fixture.root.join("friend-b"),
        settings_home: fixture.root.join("settings-b"),
        sign_in_folder: fixture.signin.clone(),
        text: "b".to_owned(),
        files: Vec::new(),
    };
    let runner_a = Arc::clone(&runner);
    let runner_b = Arc::clone(&runner);
    let handle_a = tokio::spawn(async move { runner_a.run_task(task_a, RunControl::new()).await });
    let handle_b = tokio::spawn(async move { runner_b.run_task(task_b, RunControl::new()).await });
    let result_a = tokio::time::timeout(Duration::from_secs(10), handle_a)
        .await
        .expect("task a timed out")
        .expect("join a")
        .expect("task a succeeds");
    assert_eq!(result_a.answer, "answer-a");
    assert_eq!(gate.opens(), 1);
    assert_eq!(
        gate.closes(),
        0,
        "the running second task keeps the gate open"
    );
    fs::write(fixture.log.join("go-b.txt"), b"go").expect("release task b");
    let result_b = tokio::time::timeout(Duration::from_secs(10), handle_b)
        .await
        .expect("task b timed out")
        .expect("join b")
        .expect("task b succeeds");
    assert_eq!(result_b.answer, "answer-b");
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1, "the last task closes the shared gate");

    let task_c = FriendTask {
        task_id: "task-c".to_owned(),
        friend_id: "friend-a".to_owned(),
        friend_folder: fixture.root.join("friend-a"),
        settings_home: fixture.root.join("settings-a"),
        sign_in_folder: fixture.signin.clone(),
        text: "c".to_owned(),
        files: Vec::new(),
    };
    let result_c = run(&runner, task_c).await.expect("third task succeeds");
    assert_eq!(result_c.answer, "answer-a");
    assert_eq!(gate.opens(), 2);
    assert_eq!(gate.closes(), 2);
}

#[tokio::test]
async fn sign_in_credential_permissions_are_tightened_to_owner_only() {
    let fixture = Fixture::new();
    fixture.write_cli("printf 'hardened answer\n' > \"$OUT\"\n");
    fs::set_permissions(&fixture.auth, fs::Permissions::from_mode(0o644)).expect("loose auth");
    let (runner, _launcher, _gate, _sign_in, _skills) = default_runner(&fixture);
    let result = run(&runner, fixture.task("harden", Vec::new()))
        .await
        .expect("run succeeds");
    assert_eq!(result.answer, "hardened answer");
    assert_eq!(
        fs::metadata(&fixture.auth)
            .expect("auth meta")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert!(fixture.auth_file_is_linked());
}

#[test]
fn token_expiry_helper_tightens_loose_credential_permissions() {
    let temp = tempfile::tempdir().expect("tempdir");
    let signin = temp.path().join("signin");
    let auth = signin.join("codex").join("auth.json");
    fs::create_dir_all(auth.parent().expect("parent")).expect("dirs");
    fs::write(
        &auth,
        serde_json::json!({
            "last_refresh": "2026-12-01T00:00:00Z",
            "tokens": {"access_token": jwt(&serde_json::json!({"exp": 1_900_000_000_i64})), "refresh_token": "r"}
        })
        .to_string(),
    )
    .expect("write auth");
    fs::set_permissions(&auth, fs::Permissions::from_mode(0o644)).expect("loose mode");
    expire_codex_token_at(&signin, 1_000_000, ExpiryStrategy::Auto).expect("expire");
    assert_eq!(
        fs::metadata(&auth).expect("auth meta").permissions().mode() & 0o777,
        0o600
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn token_expiry_helper_edits_jwt_exp_and_last_refresh_without_leaking_tokens() {
    let temp = tempfile::tempdir().expect("tempdir");
    let signin = temp.path().join("signin");
    let auth = signin.join("codex").join("auth.json");
    fs::create_dir_all(auth.parent().expect("parent")).expect("dirs");
    let original_access =
        jwt(&serde_json::json!({"exp": 1_900_000_000_i64, "sub": "friend", "z": 1}));
    let original_parts: Vec<&str> = original_access.split('.').collect();
    fs::write(
        &auth,
        serde_json::json!({
            "last_refresh": "2026-12-01T00:00:00Z",
            "tokens": {
                "access_token": original_access,
                "refresh_token": "SECRET-REFRESH-TOKEN"
            }
        })
        .to_string(),
    )
    .expect("write auth");
    fs::set_permissions(&auth, fs::Permissions::from_mode(0o600)).expect("mode");
    assert_eq!(codex_credential_path(&signin), auth);

    let report = expire_codex_token_at(&signin, 1_000_000, ExpiryStrategy::Auto).expect("auto");
    assert_eq!(report.strategy, ExpiryStrategy::Auto);
    assert!(report.fields.contains(&"last_refresh".to_owned()));
    assert!(
        report
            .fields
            .contains(&"tokens.access_token.exp".to_owned())
    );
    assert!(report.jwt_exp_tampered);
    assert_eq!(report.old_exp, Some(1_900_000_000));
    assert_eq!(report.new_exp, Some(1_000_000 - 3600));
    assert_eq!(
        report.old_last_refresh.as_deref(),
        Some("2026-12-01T00:00:00Z")
    );
    assert_eq!(
        report.new_last_refresh.as_deref(),
        Some("2000-01-01T00:00:00Z")
    );
    let report_debug = format!("{report:?}");
    assert!(!report_debug.contains("SECRET-REFRESH-TOKEN"));
    assert!(!report_debug.contains(&original_access));

    let changed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&auth).expect("auth")).expect("json");
    assert_eq!(changed["last_refresh"], "2000-01-01T00:00:00Z");
    assert_eq!(changed["tokens"]["refresh_token"], "SECRET-REFRESH-TOKEN");
    let new_access = changed["tokens"]["access_token"].as_str().expect("token");
    let new_parts: Vec<&str> = new_access.split('.').collect();
    assert_eq!(new_parts.len(), 3);
    assert_eq!(new_parts[0], original_parts[0]);
    assert_eq!(new_parts[2], original_parts[2]);
    let payload = decode_jwt_payload(new_access);
    assert_eq!(payload["exp"], 1_000_000 - 3600);
    assert_eq!(payload["sub"], "friend");
    assert_eq!(payload["z"], 1);
    assert_eq!(
        fs::metadata(&auth).expect("meta").permissions().mode() & 0o777,
        0o600
    );

    // LastRefresh only leaves the JWT alone.
    fs::write(
        &auth,
        serde_json::json!({
            "last_refresh": "2026-12-01T00:00:00Z",
            "tokens": {"access_token": jwt(&serde_json::json!({"exp": 1_900_000_000_i64})), "refresh_token": "r"}
        })
        .to_string(),
    )
    .expect("reset");
    let before = fs::read_to_string(&auth).expect("before");
    let before_json: serde_json::Value = serde_json::from_str(&before).expect("before json");
    let before_token = before_json["tokens"]["access_token"]
        .as_str()
        .expect("token")
        .to_owned();
    let report =
        expire_codex_token_at(&signin, 1_000_000, ExpiryStrategy::LastRefresh).expect("last");
    assert!(!report.jwt_exp_tampered);
    assert_eq!(report.fields, vec!["last_refresh".to_owned()]);
    let after_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&auth).expect("after")).expect("after json");
    assert_eq!(after_json["tokens"]["access_token"], before_token);
    assert_eq!(after_json["last_refresh"], "2000-01-01T00:00:00Z");

    // JwtExp only leaves last_refresh alone.
    fs::write(
        &auth,
        serde_json::json!({
            "last_refresh": "2026-12-01T00:00:00Z",
            "tokens": {"access_token": jwt(&serde_json::json!({"exp": 1_900_000_000_i64})), "refresh_token": "r"}
        })
        .to_string(),
    )
    .expect("reset");
    let report = expire_codex_token_at(&signin, 1_000_000, ExpiryStrategy::JwtExp).expect("jwt");
    assert_eq!(report.fields, vec!["tokens.access_token.exp".to_owned()]);
    let after_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&auth).expect("after")).expect("after json");
    assert_eq!(after_json["last_refresh"], "2026-12-01T00:00:00Z");

    // Both changes both.
    fs::write(
        &auth,
        serde_json::json!({
            "last_refresh": "2026-12-01T00:00:00Z",
            "tokens": {"access_token": jwt(&serde_json::json!({"exp": 1_900_000_000_i64})), "refresh_token": "r"}
        })
        .to_string(),
    )
    .expect("reset");
    let report = expire_codex_token_at(&signin, 1_000_000, ExpiryStrategy::Both).expect("both");
    assert_eq!(report.fields.len(), 2);
    let after_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&auth).expect("after")).expect("after json");
    assert_eq!(after_json["last_refresh"], "2000-01-01T00:00:00Z");
    assert_eq!(
        decode_jwt_payload(
            after_json["tokens"]["access_token"]
                .as_str()
                .expect("token")
        )["exp"],
        1_000_000 - 3600
    );

    // Non-JWT token: Auto falls back to last_refresh; explicit JwtExp refuses.
    fs::write(
        &auth,
        serde_json::json!({
            "last_refresh": "2026-12-01T00:00:00Z",
            "tokens": {"access_token": "not-a-jwt", "refresh_token": "r"}
        })
        .to_string(),
    )
    .expect("reset");
    let report =
        expire_codex_token_at(&signin, 1_000_000, ExpiryStrategy::Auto).expect("auto nonjwt");
    assert!(!report.jwt_exp_tampered);
    assert_eq!(report.fields, vec!["last_refresh".to_owned()]);
    let error = expire_codex_token_at(&signin, 1_000_000, ExpiryStrategy::JwtExp)
        .expect_err("explicit jwt fails");
    assert!(matches!(error, TokenExpiryError::InvalidJwt(_)));

    fs::write(&auth, "{not json").expect("bad json");
    assert!(matches!(
        expire_codex_token_at(&signin, 1_000_000, ExpiryStrategy::Auto),
        Err(TokenExpiryError::Invalid(_))
    ));
    let missing = temp.path().join("missing");
    assert!(matches!(
        expire_codex_token_at(&missing, 1_000_000, ExpiryStrategy::Auto),
        Err(TokenExpiryError::Missing(_))
    ));
}

#[tokio::test]
async fn shared_task_runner_runs_with_paths_and_stops() {
    let fixture = Fixture::new();
    fixture.write_cli("printf 'shared answer\n' > \"$OUT\"\nprintf 'result' > result.txt\n");
    let (runner, _launcher, gate, _sign_in, _skills) = default_runner(&fixture);
    let request = TaskRunRequest {
        id: "codex-run-1".into(),
        agent: AgentSpec::codex(fixture.cli.clone()),
        context: batonly_codex_runner::SignInContext {
            friend_folder: fixture.friend.clone(),
            settings_home: fixture.settings.clone(),
            sign_in_folder: fixture.signin.clone(),
        },
        text: "shared".into(),
        files: vec![batonly_sandbox::boxed::TaskFile::new(
            "note.txt",
            b"attached".to_vec(),
        )],
        timeout: None,
    };
    let result = TaskRunner::run_task(&runner, request, TaskControl::new())
        .await
        .unwrap();
    assert_eq!(result.answer, "shared answer");
    assert_eq!(result.record.id, "codex-run-1");
    assert_eq!(result.record.summary, "Completed");
    assert_eq!(
        result
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        vec!["result.txt"]
    );
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);

    let fixture2 = Fixture::new();
    let pid_path = fixture2.root.join("shared.pid");
    fixture2.write_raw_cli(&format!(
        "#!/bin/sh\nprintf '%s' \"$$\" > '{}'\nwhile :; do sleep 1; done\n",
        pid_path.display()
    ));
    let (runner2, _launcher2, gate2, _sign_in2, _skills2) = default_runner(&fixture2);
    let runner2 = Arc::new(runner2);
    let request2 = TaskRunRequest {
        id: "codex-run-2".into(),
        agent: AgentSpec::codex(fixture2.cli.clone()),
        context: batonly_codex_runner::SignInContext {
            friend_folder: fixture2.friend.clone(),
            settings_home: fixture2.settings.clone(),
            sign_in_folder: fixture2.signin.clone(),
        },
        text: "stop".into(),
        files: Vec::new(),
        timeout: Some(Duration::from_secs(30)),
    };
    let control = TaskControl::new();
    let control2 = control.clone();
    let handle =
        tokio::spawn(async move { TaskRunner::run_task(&*runner2, request2, control2).await });
    let mut seen = false;
    for _ in 0..300 {
        if pid_path.exists() {
            seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(seen, "agent did not start");
    control.stop();
    let error = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    match error {
        BoxError::Task(message) => assert!(message.contains("stopped"), "{message}"),
        other => panic!("unexpected error: {other:?}"),
    }
    let pid: u32 = fs::read_to_string(&pid_path)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    for _ in 0..200 {
        if !process_alive(pid) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!process_alive(pid));
    assert_eq!(gate2.opens(), 1);
    assert_eq!(gate2.closes(), 1);
}

#[tokio::test]
async fn dropped_task_future_releases_the_gate_lease() {
    let fixture = Fixture::new();
    let log = sh_quote(fixture.log.to_str().expect("log"));
    fixture.write_raw_cli(&format!(
        "#!/bin/sh\nLOG={log}\nprintf ready > \"$LOG/ready.txt\"\nexec sleep 30\n"
    ));
    let launcher = Arc::new(FakeBoxLauncher::new());
    let gate = Arc::new(FakeGate::new(18443));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let skills = Arc::new(skills(&fixture));
    let runner = Arc::new(make_runner(
        &fixture,
        launcher,
        gate.clone(),
        sign_in,
        skills,
    ));
    let task = fixture.task("drop me", Vec::new());
    let handle = tokio::spawn(async move { runner.run_task(task, RunControl::new()).await });
    let mut ready = false;
    for _ in 0..200 {
        if fixture.log.join("ready.txt").exists() {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(ready, "fake CLI did not start");
    assert_eq!(gate.opens(), 1);
    handle.abort();
    let _ = handle.await;
    let mut closed = false;
    for _ in 0..200 {
        if gate.closes() == 1 {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        closed,
        "dropping the task future must release the gate lease"
    );
}

#[tokio::test]
async fn source_symlink_in_switched_on_skills_is_refused() {
    let fixture = Fixture::new();
    fixture.write_cli("printf ran > \"$LOG/ran.txt\"\nprintf 'answer' > \"$OUT\"\n");
    let secret = fixture.outside.join("secret.txt");
    fs::write(&secret, b"do not copy").expect("secret");
    std::os::unix::fs::symlink(
        &secret,
        fixture.skills_folder.join("read-file").join("leak.txt"),
    )
    .expect("symlink");
    let (runner, _launcher, gate, _sign_in, _skills) = default_runner(&fixture);
    let error = run(&runner, fixture.task("copy", Vec::new()))
        .await
        .expect_err("source symlink");
    assert!(matches!(error, RunnerError::Skills(_)), "{error:?}");
    assert_eq!(gate.opens(), 0);
    assert!(!fixture.log.join("ran.txt").exists());
    assert!(
        !fixture
            .settings
            .join("codex/skills/read-file/leak.txt")
            .exists()
    );
}

#[tokio::test]
async fn symlinked_parent_cannot_hide_a_friend_folder_inside_the_settings_home() {
    let fixture = Fixture::new();
    fixture.write_cli("printf ran > \"$LOG/ran.txt\"\nprintf 'answer' > \"$OUT\"\n");
    std::os::unix::fs::symlink(&fixture.settings, fixture.root.join("settings-alias"))
        .expect("symlink");
    let mut nested = fixture.task("nested via link", Vec::new());
    nested.friend_folder = fixture.root.join("settings-alias").join("friend-a");
    let (runner, _launcher, gate, _sign_in, _skills) = default_runner(&fixture);
    let error = run(&runner, nested).await.expect_err("symlinked ancestor");
    assert!(matches!(error, RunnerError::InvalidLayout(_)), "{error:?}");
    assert_eq!(gate.opens(), 0);
    assert!(!fixture.settings.join("friend-a").exists());
}
