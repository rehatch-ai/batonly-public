#![cfg(unix)]
#![allow(clippy::too_many_lines)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use batonly_claude_runner::{
    AgentSpec, BoxContext, BoxError, BoxLimits, CLAUDE_ALLOWED_HOSTS, CLAUDE_ARGS, ClaudeRunner,
    CredentialsError, NoRealBoxLauncher, RunStatus, RunnerError, ShareOutcome, Skill, TaskControl,
    TaskFile, TaskRequest, TaskRunRequest, credentials_path, force_token_expiry, now_unix_ms,
    prepare_credentials, read_token_expiry, refresh_needed, share_credentials,
    sync_credentials_after, token_is_expired,
};
use batonly_sandbox::boxed::TaskRunner;
use batonly_sandbox::boxed::fake::{FakeBoxLauncher, FakeGate, FakeSignIn, FakeSkills};

struct Fixture {
    _root: tempfile::TempDir,
    base: PathBuf,
    friend: PathBuf,
    settings: PathBuf,
    share: PathBuf,
    cli: PathBuf,
    capture: PathBuf,
    outside: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().to_path_buf();
        let friend = base.join("friend");
        let settings = base.join("settings");
        let share = base.join("share");
        let capture = base.join("capture");
        fs::create_dir_all(&share).unwrap();
        fs::create_dir_all(&capture).unwrap();
        let outside = base.join("outside-secret.txt");
        fs::write(&outside, "SECRET").unwrap();
        let cli = base.join("fake-claude");
        Self {
            _root: root,
            base,
            friend,
            settings,
            share,
            cli,
            capture,
            outside,
        }
    }

    fn write_credentials(&self, expiry_ms: u64) {
        let json = format!(
            r#"{{"claudeAiOauth":{{"accessToken":"access-secret","refreshToken":"refresh-secret","expiresAt":{expiry_ms},"scopes":["user:inference"]}}}}"#
        );
        fs::write(self.share.join(".credentials.json"), json).unwrap();
    }

    fn write_cli(&self, body: &str) {
        let script = body
            .replace("{CAP}", &self.capture.display().to_string())
            .replace("{OUTSIDE}", &self.outside.display().to_string())
            .replace("{BASE}", &self.base.display().to_string());
        let text = format!("#!/bin/sh\n{script}\n");
        fs::write(&self.cli, text).unwrap();
        fs::set_permissions(&self.cli, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn write_success_cli(&self) {
        self.write_cli(
            r#"
printf '%s\n' "$@" > "{CAP}/args"
cat > "{CAP}/stdin"
env > "{CAP}/env"
pwd > "{CAP}/cwd"
cat note.txt > "{CAP}/note_before"
cat keep.txt > "{CAP}/keep_before"
cat sub/data.bin > "{CAP}/data_before"
printf 'answer file\n' > result.txt
mkdir -p out
printf 'nested\n' > out/nested.txt
printf 'modified\n' > note.txt
ln -s "{OUTSIDE}" leak.txt
printf '%s\n' '{"type":"system","subtype":"init","session_id":"sess-1","model":"claude-test-model"}'
printf '%s\n' '{"type":"assistant","message":{"model":"claude-test-model","content":[{"type":"text","text":"working"},{"type":"tool_use","name":"Read","id":"r","input":{"file_path":"note.txt"}}]}}'
printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"r","content":"note"}]}}'
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Write","id":"w","input":{"file_path":"result.txt"}}]}}'
printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"w","content":"created"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"Hello from fake claude","session_id":"sess-1","num_turns":2,"total_cost_usd":0.0123,"usage":{"input_tokens":10,"output_tokens":5}}'
"#,
        );
    }

    fn context(&self) -> BoxContext {
        BoxContext {
            friend_folder: self.friend.clone(),
            settings_home: self.settings.clone(),
            sign_in_folder: self.share.clone(),
        }
    }

    fn request(&self, text: &str, files: Vec<TaskFile>) -> TaskRequest {
        TaskRequest {
            agent: AgentSpec::claude(self.cli.clone()),
            context: self.context(),
            text: text.to_owned(),
            files,
            timeout: None,
        }
    }

    fn ready(&self) -> (Arc<FakeBoxLauncher>, Arc<FakeGate>, Arc<FakeSignIn>) {
        self.write_credentials(now_unix_ms() + 3_600_000);
        let launcher = Arc::new(FakeBoxLauncher::new());
        let gate = Arc::new(FakeGate::new(43_123));
        let sign_in = Arc::new(FakeSignIn::signed_in());
        (launcher, gate, sign_in)
    }
}

fn default_inputs() -> Vec<TaskFile> {
    vec![
        TaskFile {
            name: "note.txt".to_owned(),
            bytes: b"original note\n".to_vec(),
        },
        TaskFile {
            name: "keep.txt".to_owned(),
            bytes: b"keep\n".to_vec(),
        },
        TaskFile {
            name: "sub/data.bin".to_owned(),
            bytes: b"binary\x00data".to_vec(),
        },
    ]
}

fn parse_env(text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in text.lines() {
        if let Some((key, value)) = line.split_once('=') {
            map.insert(key.to_owned(), value.to_owned());
        }
    }
    map
}

fn prepared_env_keys(env: &BTreeMap<std::ffi::OsString, std::ffi::OsString>) -> BTreeSet<String> {
    env.keys()
        .map(|key| key.to_string_lossy().into_owned())
        .collect()
}

fn process_alive(pid: u32) -> bool {
    let Some(pid) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    else {
        return false;
    };
    rustix::process::test_kill_process(pid).is_ok()
}

fn wait_for_file(path: &Path) -> bool {
    for _ in 0..200 {
        if path.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    path.exists()
}

fn wait_gone(pid: u32) -> bool {
    for _ in 0..200 {
        if !process_alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    !process_alive(pid)
}

fn read_pid(path: &Path) -> u32 {
    fs::read_to_string(path)
        .unwrap()
        .trim()
        .parse::<u32>()
        .unwrap()
}

#[tokio::test]
async fn success_captures_args_env_answer_files_and_record() {
    let fx = Fixture::new();
    let expiry = now_unix_ms() + 3_600_000;
    fx.write_credentials(expiry);
    fx.write_success_cli();
    let launcher = Arc::new(FakeBoxLauncher::new());
    let gate = Arc::new(FakeGate::new(43_123));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let limits = BoxLimits::default();
    let runner = ClaudeRunner::new(launcher.clone(), gate.clone(), sign_in.clone(), limits);
    let text = "Do the thing\nwith a second line\n";
    let result = runner
        .run_task(fx.request(text, default_inputs()))
        .await
        .unwrap();

    assert_eq!(result.answer, "Hello from fake claude");
    let names: Vec<&str> = result.files.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, vec!["note.txt", "out/nested.txt", "result.txt"]);
    assert_eq!(result.files[0].bytes, b"modified\n");
    assert_eq!(result.files[1].bytes, b"nested\n");
    assert_eq!(result.files[2].bytes, b"answer file\n");

    let args = fs::read_to_string(fx.capture.join("args")).unwrap();
    let args: Vec<&str> = args.lines().collect();
    assert_eq!(args, CLAUDE_ARGS);
    assert!(
        args.windows(2)
            .any(|pair| pair == ["--setting-sources", "user"])
    );
    assert!(args.contains(&"--strict-mcp-config"));
    assert!(args.windows(2).any(|pair| pair
        == [
            "--tools",
            "Bash,Edit,Glob,Grep,NotebookEdit,Read,Skill,WebSearch,Write"
        ]));
    assert_eq!(fs::read_to_string(fx.capture.join("stdin")).unwrap(), text);
    assert_eq!(
        fs::read(fx.capture.join("note_before")).unwrap(),
        b"original note\n"
    );
    assert_eq!(fs::read(fx.capture.join("keep_before")).unwrap(), b"keep\n");
    assert_eq!(
        fs::read(fx.capture.join("data_before")).unwrap(),
        b"binary\x00data"
    );
    assert_eq!(
        fs::canonicalize(fs::read_to_string(fx.capture.join("cwd")).unwrap().trim()).unwrap(),
        fs::canonicalize(&fx.friend).unwrap()
    );

    let expected_friend = fs::canonicalize(&fx.friend).unwrap();
    let expected_settings = fs::canonicalize(&fx.settings).unwrap();
    let expected_share = fs::canonicalize(&fx.share).unwrap();
    let expected_tmp = fs::canonicalize(fx.settings.join("tmp")).unwrap();
    let env = parse_env(&fs::read_to_string(fx.capture.join("env")).unwrap());
    if std::env::var_os("BATONLY_TEST_BOXED_TOOLS").is_some() {
        assert!(
            std::process::Command::new("/usr/bin/timeout")
                .env_clear()
                .env("HOME", std::env::var_os("HOME").unwrap())
                .args(["--kill-after=2", "55", "/usr/bin/python3", "-I"])
                .arg("../../scripts/contract/boxed-tools.py")
                .arg("claude")
                .args(&args)
                .env(
                    "CLAUDE_CODE_DISABLE_BUNDLED_SKILLS",
                    &env["CLAUDE_CODE_DISABLE_BUNDLED_SKILLS"]
                )
                .env(
                    "ENABLE_CLAUDEAI_MCP_SERVERS",
                    &env["ENABLE_CLAUDEAI_MCP_SERVERS"]
                )
                .status()
                .unwrap()
                .success()
        );
    }
    assert_eq!(
        env.get("HOME"),
        Some(&expected_settings.display().to_string())
    );
    assert_eq!(
        env.get("CLAUDE_CONFIG_DIR"),
        Some(&expected_settings.display().to_string())
    );
    for key in ["TMPDIR", "TMP", "TEMP", "CLAUDE_CODE_TMPDIR"] {
        assert_eq!(env.get(key), Some(&expected_tmp.display().to_string()));
    }
    assert_eq!(
        env.get("SSL_CERT_FILE"),
        Some(&"/private/etc/ssl/cert.pem".to_owned())
    );
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        assert_eq!(
            env.get(key),
            Some(&"http://127.0.0.1:43123".to_owned()),
            "proxy key {key}"
        );
    }
    for key in env.keys() {
        assert!(
            !key.starts_with("ANTHROPIC")
                && !key.starts_with("OPENAI")
                && !key.starts_with("AWS")
                && (!key.starts_with("CLAUDE_CODE_")
                    || key == "CLAUDE_CODE_TMPDIR"
                    || key == "CLAUDE_CODE_DISABLE_BUNDLED_SKILLS")
                && key != "SSH_AUTH_SOCK",
            "unexpected environment key leaked: {key}"
        );
    }

    let requests = launcher.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.agent.name, "claude");
    assert_eq!(request.agent.program, fx.cli);
    assert_eq!(request.friend_folder, expected_friend);
    assert_eq!(request.settings_home, expected_settings);
    assert_eq!(request.sign_in_folder, expected_share);
    assert_eq!(request.limits.wall_clock, limits.wall_clock);

    let prepared = launcher.prepared_commands();
    assert_eq!(prepared.len(), 1);
    let command = &prepared[0];
    assert_eq!(command.program, fx.cli);
    assert_eq!(command.cwd, expected_friend);
    let expected_args: Vec<std::ffi::OsString> =
        CLAUDE_ARGS.iter().map(std::ffi::OsString::from).collect();
    assert_eq!(command.args, expected_args);
    let expected_keys: BTreeSet<String> = [
        "HOME",
        "CLAUDE_CONFIG_DIR",
        "ENABLE_CLAUDEAI_MCP_SERVERS",
        "CLAUDE_CODE_DISABLE_BUNDLED_SKILLS",
        "TMPDIR",
        "TMP",
        "TEMP",
        "CLAUDE_CODE_TMPDIR",
        "SSL_CERT_FILE",
        "PATH",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .iter()
    .map(|key| (*key).to_owned())
    .collect();
    assert_eq!(prepared_env_keys(&command.env), expected_keys);
    assert_eq!(
        command.env[std::ffi::OsStr::new("ENABLE_CLAUDEAI_MCP_SERVERS")],
        "false"
    );
    for value in command
        .env
        .values()
        .filter(|value| value.to_string_lossy().starts_with("http://127.0.0.1:"))
    {
        assert_eq!(value, "http://127.0.0.1:43123");
    }

    let mut expected_hosts: Vec<String> = CLAUDE_ALLOWED_HOSTS
        .iter()
        .map(|host| (*host).to_owned())
        .collect();
    expected_hosts.sort();
    assert_eq!(gate.host_calls(), vec![expected_hosts]);
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);

    let contexts = sign_in.contexts();
    assert_eq!(contexts.len(), 1);
    assert_eq!(contexts[0].friend_folder, expected_friend);
    assert_eq!(contexts[0].settings_home, expected_settings);
    assert_eq!(contexts[0].sign_in_folder, expected_share);

    let link = fx.settings.join(".credentials.json");
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_link(&link).unwrap(),
        expected_share.join(".credentials.json")
    );
    assert_eq!(
        fs::read(&link).unwrap(),
        fs::read(fx.share.join(".credentials.json")).unwrap()
    );

    let record = &result.record;
    assert_eq!(record.runner, "claude");
    assert_eq!(record.status, RunStatus::Completed);
    assert_eq!(record.exit_code, Some(0));
    assert_eq!(record.model.as_deref(), Some("claude-test-model"));
    assert_eq!(record.session_id.as_deref(), Some("sess-1"));
    assert_eq!(
        record.usage.as_ref().unwrap()["input_tokens"].as_u64(),
        Some(10)
    );
    assert_eq!(record.total_cost_usd, Some(0.0123));
    assert_eq!(record.num_turns, Some(2));
    assert_eq!(record.tools_used, vec!["Read", "Write"]);
    assert!(result.read_then_write(Path::new("note.txt"), Path::new("result.txt")));
    assert!(!result.read_then_write(Path::new("keep.txt"), Path::new("result.txt")));
    assert_eq!(record.event_count, 6);
    assert_eq!(record.answer_bytes, "Hello from fake claude".len());
    assert_eq!(
        record.output_files,
        vec!["note.txt", "out/nested.txt", "result.txt"]
    );
    assert_eq!(record.stderr, "");
    assert!(!record.stdout_truncated);
    assert!(!record.stderr_truncated);
    assert_eq!(record.token_expires_at_ms, Some(expiry));
    assert!(!record.token_expired_before_run);
    assert_eq!(record.error, None);
    let json = serde_json::to_value(record).unwrap();
    assert_eq!(json["status"], "completed");
}

#[tokio::test]
async fn two_friends_share_sign_in_but_not_folders_and_token_expiry_can_be_forced() {
    let fx = Fixture::new();
    fx.write_credentials(now_unix_ms() + 3_600_000);
    fx.write_success_cli();
    let friend_b = fx.base.join("friend-b");
    let settings_b = fx.base.join("settings-b");
    let launcher = Arc::new(FakeBoxLauncher::new());
    let gate = Arc::new(FakeGate::new(43_124));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let runner = ClaudeRunner::new(
        launcher.clone(),
        gate.clone(),
        sign_in.clone(),
        BoxLimits::default(),
    );

    let result_a = runner
        .run_task(fx.request("task a", default_inputs()))
        .await
        .unwrap();
    assert!(result_a.record.token_expires_at_ms.is_some());

    let request_b = TaskRequest {
        agent: AgentSpec::claude(fx.cli.clone()),
        context: BoxContext {
            friend_folder: friend_b.clone(),
            settings_home: settings_b.clone(),
            sign_in_folder: fx.share.clone(),
        },
        text: "task b".to_owned(),
        files: default_inputs(),
        timeout: None,
    };
    let result_b = runner.run_task(request_b.clone()).await.unwrap();
    assert_eq!(result_b.answer, "Hello from fake claude");

    let link_a = fx.settings.join(".credentials.json");
    let link_b = settings_b.join(".credentials.json");
    assert!(
        fs::symlink_metadata(&link_a)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        fs::symlink_metadata(&link_b)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    let expected_share = fs::canonicalize(&fx.share).unwrap();
    assert_eq!(
        fs::read_link(&link_a).unwrap(),
        expected_share.join(".credentials.json")
    );
    assert_eq!(
        fs::read_link(&link_b).unwrap(),
        expected_share.join(".credentials.json")
    );
    assert_ne!(fx.settings, settings_b);
    assert!(fx.friend.join("result.txt").exists());
    assert!(friend_b.join("result.txt").exists());
    assert_eq!(gate.opens(), 2);
    assert_eq!(gate.closes(), 2);

    let past = 1_000_u64;
    let edit = force_token_expiry(&fx.settings, past).unwrap();
    assert!(edit.previous_ms.is_some());
    assert_eq!(edit.new_ms, past);
    assert!(
        fs::symlink_metadata(&link_a)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(read_token_expiry(&settings_b).unwrap(), Some(past));
    assert!(token_is_expired(&settings_b, 2_000).unwrap());
    assert!(refresh_needed(&settings_b, 1_000, 500).unwrap());
    assert!(
        fs::read_to_string(fx.share.join(".credentials.json"))
            .unwrap()
            .contains("refresh-secret")
    );

    let result_b2 = runner.run_task(request_b).await.unwrap();
    assert_eq!(result_b2.record.token_expires_at_ms, Some(past));
    assert!(result_b2.record.token_expired_before_run);
    assert_eq!(gate.opens(), 3);
    assert_eq!(gate.closes(), 3);
    assert_eq!(launcher.requests().len(), 3);
}

#[tokio::test]
async fn forced_expiry_refresh_writes_back_to_sharing_and_second_friend_reads_it() {
    let fx = Fixture::new();
    fx.write_credentials(now_unix_ms() + 3_600_000);
    fx.write_cli(
        r#"
N=0
if [ -f "{CAP}/refresh-count" ]; then N=$(cat "{CAP}/refresh-count"); fi
N=$((N+1))
printf '%s' "$N" > "{CAP}/refresh-count"
cp "$CLAUDE_CONFIG_DIR/.credentials.json" "{CAP}/seen-$N.json"
NEW_EXP=$(( $(date +%s) * 1000 + 7200000 ))
printf '{"claudeAiOauth":{"accessToken":"access-new-%s","refreshToken":"refresh-new-%s","expiresAt":%s,"scopes":["user:inference"]}}\n' "$N" "$N" "$NEW_EXP" > "$CLAUDE_CONFIG_DIR/.credentials.json.tmp"
mv "$CLAUDE_CONFIG_DIR/.credentials.json.tmp" "$CLAUDE_CONFIG_DIR/.credentials.json"
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"refreshed"}'
"#,
    );
    let launcher = Arc::new(FakeBoxLauncher::new());
    let gate = Arc::new(FakeGate::new(43_125));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let runner = ClaudeRunner::new(launcher, gate.clone(), sign_in, BoxLimits::default());

    // P7 forces expiry through the per-friend link, which edits the one
    // shared sign-in file.
    fs::create_dir_all(&fx.settings).unwrap();
    assert_eq!(
        share_credentials(&fx.settings, &fx.share),
        Ok(ShareOutcome::Linked)
    );
    let past = 1_000_u64;
    force_token_expiry(&fx.settings, past).unwrap();
    assert_eq!(read_token_expiry(&fx.share).unwrap(), Some(past));

    let result_a = runner
        .run_task(fx.request("task a", Vec::new()))
        .await
        .unwrap();
    assert_eq!(result_a.answer, "refreshed");
    assert!(result_a.record.token_expired_before_run);
    let now = now_unix_ms();
    let refreshed = read_token_expiry(&fx.share)
        .unwrap()
        .expect("shared expiry after refresh");
    assert!(
        refreshed > now,
        "refreshed expiry {refreshed} must be written back to the sharing sign-in, now {now}"
    );
    let shared: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(fx.share.join(".credentials.json")).unwrap())
            .unwrap();
    assert_eq!(shared["claudeAiOauth"]["accessToken"], "access-new-1");
    assert_eq!(shared["claudeAiOauth"]["refreshToken"], "refresh-new-1");
    assert_eq!(
        fs::metadata(fx.share.join(".credentials.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let link_a = fx.settings.join(".credentials.json");
    assert!(
        fs::symlink_metadata(&link_a)
            .unwrap()
            .file_type()
            .is_symlink(),
        "the per-friend credential must be a link again after sync"
    );
    assert_eq!(
        fs::canonicalize(&link_a).unwrap(),
        fs::canonicalize(fx.share.join(".credentials.json")).unwrap()
    );

    // The second friend folder must read the refreshed sharing credential,
    // not the expired file left behind by the old one-writer gap.
    let friend_b = fx.base.join("friend-b");
    let settings_b = fx.base.join("settings-b");
    let result_b = runner
        .run_task(TaskRequest {
            agent: AgentSpec::claude(fx.cli.clone()),
            context: BoxContext {
                friend_folder: friend_b,
                settings_home: settings_b.clone(),
                sign_in_folder: fx.share.clone(),
            },
            text: "task b".to_owned(),
            files: Vec::new(),
            timeout: None,
        })
        .await
        .unwrap();
    assert_eq!(result_b.answer, "refreshed");
    let seen_b: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(fx.capture.join("seen-2.json")).unwrap()).unwrap();
    assert_eq!(
        seen_b["claudeAiOauth"]["refreshToken"], "refresh-new-1",
        "second friend must inherit the refresh token from the first friend's refresh"
    );
    let shared_b: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(fx.share.join(".credentials.json")).unwrap())
            .unwrap();
    assert_eq!(shared_b["claudeAiOauth"]["refreshToken"], "refresh-new-2");
    assert!(read_token_expiry(&fx.share).unwrap().unwrap() > now);
    let link_b = settings_b.join(".credentials.json");
    assert!(
        fs::symlink_metadata(&link_b)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::canonicalize(&link_b).unwrap(),
        fs::canonicalize(fx.share.join(".credentials.json")).unwrap()
    );
    assert_eq!(gate.opens(), 2);
    assert_eq!(gate.closes(), 2);
}

#[tokio::test]
async fn box_unavailable_refuses_before_any_setup_or_spawn() {
    let fx = Fixture::new();
    fx.write_credentials(now_unix_ms() + 3_600_000);
    let marker = fx.capture.join("ran");
    fx.write_cli(&format!("printf ran > '{}'", marker.display()));
    let launcher = Arc::new(FakeBoxLauncher::unavailable("no box here"));
    let gate = Arc::new(FakeGate::new(43_125));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let runner = ClaudeRunner::new(
        launcher,
        gate.clone(),
        sign_in.clone(),
        BoxLimits::default(),
    );
    let error = runner
        .run_task(fx.request("hello", Vec::new()))
        .await
        .unwrap_err();
    match error {
        RunnerError::BoxUnavailable(reason) => assert!(reason.contains("no box here")),
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(!marker.exists());
    assert!(!fx.friend.exists());
    assert!(!fx.settings.exists());
    assert_eq!(gate.opens(), 0);
    assert_eq!(gate.closes(), 0);
    assert_eq!(sign_in.contexts().len(), 0);
}

#[tokio::test]
async fn missing_real_launcher_refuses_to_run() {
    let fx = Fixture::new();
    fx.write_credentials(now_unix_ms() + 3_600_000);
    let marker = fx.capture.join("ran");
    fx.write_cli(&format!("printf ran > '{}'", marker.display()));
    let gate = Arc::new(FakeGate::new(43_126));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let runner = ClaudeRunner::new(
        Arc::new(NoRealBoxLauncher),
        gate.clone(),
        sign_in,
        BoxLimits::default(),
    );
    let error = runner
        .run_task(fx.request("hello", Vec::new()))
        .await
        .unwrap_err();
    assert!(matches!(error, RunnerError::BoxUnavailable(_)));
    assert!(!marker.exists());
    assert_eq!(gate.opens(), 0);
    assert_eq!(gate.closes(), 0);
}

#[tokio::test]
async fn box_prepare_failure_closes_gate_and_does_not_spawn() {
    let fx = Fixture::new();
    fx.write_credentials(now_unix_ms() + 3_600_000);
    let marker = fx.capture.join("ran");
    fx.write_cli(&format!("printf ran > '{}'", marker.display()));
    let launcher = Arc::new(FakeBoxLauncher::failing_prepare("profile refused"));
    let gate = Arc::new(FakeGate::new(43_127));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let runner = ClaudeRunner::new(launcher, gate.clone(), sign_in, BoxLimits::default());
    let error = runner
        .run_task(fx.request("hello", Vec::new()))
        .await
        .unwrap_err();
    match error {
        RunnerError::BoxFailed(reason) => assert!(reason.contains("profile refused")),
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(!marker.exists());
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);
}

#[tokio::test]
async fn missing_or_non_executable_cli_errors_before_gate() {
    let fx = Fixture::new();
    fx.write_credentials(now_unix_ms() + 3_600_000);
    let launcher = Arc::new(FakeBoxLauncher::new());
    let gate = Arc::new(FakeGate::new(43_128));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let runner = ClaudeRunner::new(launcher, gate.clone(), sign_in, BoxLimits::default());
    let missing = fx.base.join("missing-claude");
    let mut request = fx.request("hello", Vec::new());
    request.agent = AgentSpec::claude(missing);
    let error = runner.run_task(request).await.unwrap_err();
    assert!(matches!(error, RunnerError::CliNotAvailable(_)));

    let plain = fx.base.join("not-executable");
    fs::write(&plain, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&plain, fs::Permissions::from_mode(0o644)).unwrap();
    let mut request = fx.request("hello", Vec::new());
    request.agent = AgentSpec::claude(plain);
    let error = runner.run_task(request).await.unwrap_err();
    assert!(matches!(error, RunnerError::CliNotAvailable(_)));
    assert_eq!(gate.opens(), 0);
    assert_eq!(gate.closes(), 0);
}

#[tokio::test]
async fn signed_out_or_missing_credentials_does_not_spawn() {
    let fx = Fixture::new();
    let marker = fx.capture.join("ran");
    fx.write_cli(&format!("printf ran > '{}'", marker.display()));
    let launcher = Arc::new(FakeBoxLauncher::new());
    let gate = Arc::new(FakeGate::new(43_129));
    let sign_in = Arc::new(FakeSignIn::signed_out());
    let runner = ClaudeRunner::new(
        launcher,
        gate.clone(),
        sign_in.clone(),
        BoxLimits::default(),
    );
    let error = runner
        .run_task(fx.request("hello", Vec::new()))
        .await
        .unwrap_err();
    assert!(matches!(error, RunnerError::SignInRequired));
    assert!(!marker.exists());
    assert_eq!(gate.opens(), 0);
    assert_eq!(sign_in.contexts().len(), 1);

    let launcher2 = Arc::new(FakeBoxLauncher::new());
    let sign_in2 = Arc::new(FakeSignIn::signed_in());
    let runner2 = ClaudeRunner::new(launcher2, gate.clone(), sign_in2, BoxLimits::default());
    let error = runner2
        .run_task(fx.request("hello", Vec::new()))
        .await
        .unwrap_err();
    assert!(matches!(error, RunnerError::SignIn(_)));
    assert!(!marker.exists());
    assert_eq!(gate.opens(), 0);
}

#[tokio::test]
async fn gate_open_failure_does_not_spawn() {
    let fx = Fixture::new();
    fx.write_credentials(now_unix_ms() + 3_600_000);
    let marker = fx.capture.join("ran");
    fx.write_cli(&format!("printf ran > '{}'", marker.display()));
    let launcher = Arc::new(FakeBoxLauncher::new());
    let gate = Arc::new(FakeGate::failing_open("port busy"));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let runner = ClaudeRunner::new(launcher, gate, sign_in, BoxLimits::default());
    let error = runner
        .run_task(fx.request("hello", Vec::new()))
        .await
        .unwrap_err();
    match error {
        RunnerError::Gate(reason) => assert!(reason.contains("port busy")),
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(!marker.exists());
}

#[tokio::test]
async fn gate_close_failure_is_reported_after_a_finished_run() {
    let fx = Fixture::new();
    fx.write_credentials(now_unix_ms() + 3_600_000);
    fx.write_success_cli();
    let launcher = Arc::new(FakeBoxLauncher::new());
    let gate = Arc::new(FakeGate::failing_close("close failed"));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let runner = ClaudeRunner::new(launcher, gate, sign_in, BoxLimits::default());
    let error = runner
        .run_task(fx.request("hello", default_inputs()))
        .await
        .unwrap_err();
    match error {
        RunnerError::Gate(reason) => assert!(reason.contains("close failed")),
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn timeout_kills_process_group_and_records_timeout() {
    let fx = Fixture::new();
    let (launcher, gate, sign_in) = fx.ready();
    fx.write_cli(
        r#"
printf '%s' "$$" > "{CAP}/pid"
sleep 30 &
printf '%s' "$!" > "{CAP}/child_pid"
wait
"#,
    );
    let runner = ClaudeRunner::new(launcher, gate.clone(), sign_in, BoxLimits::default());
    let mut request = fx.request("hello", Vec::new());
    request.timeout = Some(Duration::from_millis(400));
    let started = Instant::now();
    let error = runner.run_task(request).await.unwrap_err();
    let elapsed = started.elapsed();
    let record = error.record().expect("record on timeout").clone();
    assert_eq!(record.status, RunStatus::TimedOut);
    assert!(record.error.unwrap().contains("timed out"));
    assert!(elapsed < Duration::from_secs(5));
    let pid = read_pid(&fx.capture.join("pid"));
    let child_pid = read_pid(&fx.capture.join("child_pid"));
    assert!(wait_gone(pid));
    assert!(wait_gone(child_pid));
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);
}

#[tokio::test]
async fn cancel_and_stop_kill_process_group_and_close_gate() {
    let fx = Fixture::new();
    let (launcher, gate, sign_in) = fx.ready();
    fx.write_cli(
        r#"
printf '%s' "$$" > "{CAP}/pid"
sleep 30 &
printf '%s' "$!" > "{CAP}/child_pid"
wait
"#,
    );
    let runner = ClaudeRunner::new(launcher, gate.clone(), sign_in, BoxLimits::default());
    let mut request = fx.request("hello", Vec::new());
    request.timeout = Some(Duration::from_secs(30));
    let running = runner.start_task(&request).unwrap();
    let control = running.control();
    assert!(wait_for_file(&fx.capture.join("pid")));
    assert!(wait_for_file(&fx.capture.join("child_pid")));
    control.cancel();
    let error = running.wait().await.unwrap_err();
    let record = error.record().expect("record on cancel").clone();
    assert_eq!(record.status, RunStatus::Cancelled);
    assert!(record.error.unwrap().contains("cancelled"));
    let pid = read_pid(&fx.capture.join("pid"));
    let child_pid = read_pid(&fx.capture.join("child_pid"));
    assert!(wait_gone(pid));
    assert!(wait_gone(child_pid));
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);

    let fx2 = Fixture::new();
    let (launcher2, gate2, sign_in2) = fx2.ready();
    fx2.write_cli(
        r#"
trap '' TERM
printf '%s' "$$" > "{CAP}/pid"
while :; do sleep 1; done
"#,
    );
    let runner2 = ClaudeRunner::new(launcher2, gate2.clone(), sign_in2, BoxLimits::default());
    let mut request2 = fx2.request("hello", Vec::new());
    request2.timeout = Some(Duration::from_secs(30));
    let running2 = runner2.start_task(&request2).unwrap();
    let control2 = running2.control();
    assert!(wait_for_file(&fx2.capture.join("pid")));
    let started = Instant::now();
    control2.stop();
    let error2 = running2.wait().await.unwrap_err();
    let record2 = error2.record().expect("record on stop").clone();
    assert_eq!(record2.status, RunStatus::Cancelled);
    assert!(record2.error.unwrap().contains("stopped"));
    assert!(started.elapsed() < Duration::from_secs(5));
    let pid2 = read_pid(&fx2.capture.join("pid"));
    assert!(wait_gone(pid2));
    assert_eq!(gate2.opens(), 1);
    assert_eq!(gate2.closes(), 1);
}

#[tokio::test]
async fn dropped_running_task_kills_process_group_and_closes_gate() {
    let fx = Fixture::new();
    let (launcher, gate, sign_in) = fx.ready();
    fx.write_cli(
        r#"
printf '%s' "$$" > "{CAP}/pid"
sleep 30 &
printf '%s' "$!" > "{CAP}/child_pid"
wait
"#,
    );
    let runner = ClaudeRunner::new(launcher, gate.clone(), sign_in, BoxLimits::default());
    let mut request = fx.request("hello", Vec::new());
    request.timeout = Some(Duration::from_secs(30));
    let running = runner.start_task(&request).unwrap();
    assert!(wait_for_file(&fx.capture.join("pid")));
    assert!(wait_for_file(&fx.capture.join("child_pid")));
    drop(running);
    let pid = read_pid(&fx.capture.join("pid"));
    let child_pid = read_pid(&fx.capture.join("child_pid"));
    assert!(wait_gone(pid));
    assert!(wait_gone(child_pid));
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);
}

#[tokio::test]
async fn error_results_nonzero_exit_and_invalid_output_are_reported() {
    let fx = Fixture::new();
    let (launcher, gate, sign_in) = fx.ready();
    fx.write_cli(
        r#"printf '%s\n' '{"type":"result","subtype":"success","is_error":true,"result":"rate limited"}'"#,
    );
    let runner = ClaudeRunner::new(
        launcher.clone(),
        gate.clone(),
        sign_in.clone(),
        BoxLimits::default(),
    );
    let error = runner
        .run_task(fx.request("hello", Vec::new()))
        .await
        .unwrap_err();
    match &error {
        RunnerError::RunFailed {
            status,
            message,
            record,
        } => {
            assert_eq!(*status, RunStatus::Failed);
            assert_eq!(message, "rate limited");
            assert_eq!(record.status, RunStatus::Failed);
            assert_eq!(record.error.as_deref(), Some("rate limited"));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(gate.closes(), 1);

    fx.write_cli("cat > /dev/null\nprintf 'boom\\n' >&2\nexit 3\n");
    let runner = ClaudeRunner::new(
        launcher.clone(),
        gate.clone(),
        sign_in.clone(),
        BoxLimits::default(),
    );
    let error = runner
        .run_task(fx.request("hello", Vec::new()))
        .await
        .unwrap_err();
    match &error {
        RunnerError::RunFailed {
            status,
            message,
            record,
        } => {
            assert_eq!(*status, RunStatus::Failed);
            assert!(message.contains("code 3"), "{message}");
            assert_eq!(record.exit_code, Some(3));
            assert!(record.stderr.contains("boom"));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(gate.closes(), 2);

    fx.write_cli("printf 'not json\\n'");
    let runner = ClaudeRunner::new(
        launcher.clone(),
        gate.clone(),
        sign_in.clone(),
        BoxLimits::default(),
    );
    let error = runner
        .run_task(fx.request("hello", Vec::new()))
        .await
        .unwrap_err();
    match &error {
        RunnerError::InvalidOutput { message, record } => {
            assert!(message.contains("line 1"), "{message}");
            assert_eq!(record.status, RunStatus::Failed);
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(gate.closes(), 3);

    fx.write_cli(r#"printf '%s\n' '{"type":"assistant","message":{"content":[]}}'"#);
    let runner = ClaudeRunner::new(launcher, gate.clone(), sign_in, BoxLimits::default());
    let error = runner
        .run_task(fx.request("hello", Vec::new()))
        .await
        .unwrap_err();
    match &error {
        RunnerError::InvalidOutput { message, .. } => {
            assert!(message.contains("no result event"), "{message}");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(gate.closes(), 4);
}

#[tokio::test]
async fn stdout_and_stderr_capture_is_capped() {
    let fx = Fixture::new();
    let (launcher, gate, sign_in) = fx.ready();
    fx.write_cli(
        r#"
printf '1234567890'
printf 'abcdefghij' >&2
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"ok"}'
"#,
    );
    let limits = BoxLimits {
        max_output_bytes: 8,
        ..BoxLimits::default()
    };
    let runner = ClaudeRunner::new(launcher, gate.clone(), sign_in, limits);
    let error = runner
        .run_task(fx.request("hello", Vec::new()))
        .await
        .unwrap_err();
    match &error {
        RunnerError::InvalidOutput { record, .. } => {
            assert!(record.stdout_truncated);
            assert!(record.stderr_truncated);
            assert_eq!(record.stderr, "abcdefgh");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(gate.closes(), 1);
}

#[tokio::test]
async fn request_validation_and_input_limits_refuse_before_gate_or_spawn() {
    let fx = Fixture::new();
    fx.write_credentials(now_unix_ms() + 3_600_000);
    let marker = fx.capture.join("ran");
    fx.write_cli(&format!("printf ran > '{}'", marker.display()));
    let launcher = Arc::new(FakeBoxLauncher::new());
    let gate = Arc::new(FakeGate::new(43_130));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let mut limits = BoxLimits::default();
    let runner = ClaudeRunner::new(launcher, gate.clone(), sign_in, limits);

    let cases: Vec<TaskRequest> = vec![
        fx.request(
            "x",
            vec![TaskFile {
                name: "../escape".to_owned(),
                bytes: b"x".to_vec(),
            }],
        ),
        fx.request(
            "x",
            vec![TaskFile {
                name: "/abs/file".to_owned(),
                bytes: b"x".to_vec(),
            }],
        ),
        fx.request(
            "x",
            vec![TaskFile {
                name: "a\\b".to_owned(),
                bytes: b"x".to_vec(),
            }],
        ),
        fx.request(
            "x",
            vec![
                TaskFile {
                    name: "dup.txt".to_owned(),
                    bytes: b"x".to_vec(),
                },
                TaskFile {
                    name: "dup.txt".to_owned(),
                    bytes: b"y".to_vec(),
                },
            ],
        ),
        {
            let mut r = fx.request("x", Vec::new());
            r.timeout = Some(Duration::ZERO);
            r
        },
        {
            let mut r = fx.request("x", Vec::new());
            r.context.settings_home = fx.friend.clone();
            r
        },
        {
            let mut r = fx.request("x", Vec::new());
            r.context.sign_in_folder = fx.friend.join("nested");
            r
        },
        {
            let mut r = fx.request("x", Vec::new());
            r.context.friend_folder = PathBuf::from("relative/friend");
            r
        },
    ];
    for request in cases {
        let error = runner.run_task(request).await.unwrap_err();
        assert!(
            matches!(error, RunnerError::InvalidRequest(_)),
            "expected invalid request, got {error:?}"
        );
    }
    assert!(!marker.exists());
    assert_eq!(gate.opens(), 0);
    assert_eq!(gate.closes(), 0);

    limits.max_input_files = 1;
    let runner_small_count = ClaudeRunner::new(
        Arc::new(FakeBoxLauncher::new()),
        gate.clone(),
        Arc::new(FakeSignIn::signed_in()),
        limits,
    );
    let error = runner_small_count
        .run_task(fx.request(
            "x",
            vec![
                TaskFile {
                    name: "a".to_owned(),
                    bytes: b"1".to_vec(),
                },
                TaskFile {
                    name: "b".to_owned(),
                    bytes: b"2".to_vec(),
                },
            ],
        ))
        .await
        .unwrap_err();
    assert!(matches!(error, RunnerError::InvalidRequest(_)));

    limits.max_input_files = 4;
    limits.max_input_file_bytes = 2;
    let runner_small_file = ClaudeRunner::new(
        Arc::new(FakeBoxLauncher::new()),
        gate.clone(),
        Arc::new(FakeSignIn::signed_in()),
        limits,
    );
    let error = runner_small_file
        .run_task(fx.request(
            "x",
            vec![TaskFile {
                name: "big".to_owned(),
                bytes: b"123".to_vec(),
            }],
        ))
        .await
        .unwrap_err();
    assert!(matches!(error, RunnerError::InvalidRequest(_)));
    assert_eq!(gate.opens(), 0);
}

#[tokio::test]
async fn input_symlink_is_refused_and_never_followed() {
    let fx = Fixture::new();
    let (launcher, gate, sign_in) = fx.ready();
    let marker = fx.capture.join("ran");
    fx.write_cli(&format!("printf ran > '{}'", marker.display()));
    fs::create_dir_all(&fx.friend).unwrap();
    let outside_dir = fx.base.join("outside-dir");
    fs::create_dir_all(&outside_dir).unwrap();
    fs::write(outside_dir.join("file.txt"), "secret").unwrap();
    std::os::unix::fs::symlink(&outside_dir, fx.friend.join("evil")).unwrap();
    let runner = ClaudeRunner::new(launcher, gate.clone(), sign_in, BoxLimits::default());
    let error = runner
        .run_task(fx.request(
            "x",
            vec![TaskFile {
                name: "evil/file.txt".to_owned(),
                bytes: b"overwrite".to_vec(),
            }],
        ))
        .await
        .unwrap_err();
    assert!(matches!(error, RunnerError::InvalidRequest(_)));
    assert_eq!(
        fs::read_to_string(outside_dir.join("file.txt")).unwrap(),
        "secret"
    );
    assert!(!marker.exists());
    assert_eq!(gate.opens(), 0);
}

#[tokio::test]
async fn output_file_limits_are_enforced() {
    let fx = Fixture::new();
    let (launcher, gate, sign_in) = fx.ready();
    fx.write_cli(
        r#"
printf 'one' > one.txt
printf 'two' > two.txt
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"ok"}'
"#,
    );
    let limits = BoxLimits {
        max_output_files: 1,
        ..BoxLimits::default()
    };
    let runner = ClaudeRunner::new(launcher, gate.clone(), sign_in, limits);
    let error = runner
        .run_task(fx.request("hello", Vec::new()))
        .await
        .unwrap_err();
    assert!(matches!(error, RunnerError::Output(_)), "{error:?}");
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);

    let fx2 = Fixture::new();
    let (launcher2, gate2, sign_in2) = fx2.ready();
    fx2.write_cli(
        r#"
printf '0123456789' > big.txt
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"ok"}'
"#,
    );
    let limits2 = BoxLimits {
        max_output_file_bytes: 4,
        ..BoxLimits::default()
    };
    let runner2 = ClaudeRunner::new(launcher2, gate2.clone(), sign_in2, limits2);
    let error = runner2
        .run_task(fx2.request("hello", Vec::new()))
        .await
        .unwrap_err();
    assert!(matches!(error, RunnerError::Output(_)), "{error:?}");
    assert_eq!(gate2.closes(), 1);
}

#[tokio::test]
async fn switched_on_skills_are_copied_and_stale_skills_removed() {
    let fx = Fixture::new();
    fx.write_credentials(now_unix_ms() + 3_600_000);
    fx.write_success_cli();
    let skills_src = fx.base.join("skills-src");
    fs::create_dir_all(skills_src.join("on")).unwrap();
    fs::write(skills_src.join("on/SKILL.md"), "skill body").unwrap();
    fs::create_dir_all(fx.settings.join("skills")).unwrap();
    fs::write(fx.settings.join("skills/old.txt"), "old").unwrap();
    let skills = Arc::new(FakeSkills::new(
        vec![
            Skill {
                id: "on".to_owned(),
                name: "on".to_owned(),
                switched_on: true,
            },
            Skill {
                id: "off".to_owned(),
                name: "off".to_owned(),
                switched_on: false,
            },
        ],
        Some(skills_src),
    ));
    let launcher = Arc::new(FakeBoxLauncher::new());
    let gate = Arc::new(FakeGate::new(43_131));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let runner = ClaudeRunner::new(launcher, gate.clone(), sign_in, BoxLimits::default())
        .with_skills(skills.clone());
    let result = runner
        .run_task(fx.request("hello", default_inputs()))
        .await
        .unwrap();
    assert_eq!(result.answer, "Hello from fake claude");
    assert_eq!(
        fs::read_to_string(fx.settings.join("skills/on/SKILL.md")).unwrap(),
        "skill body"
    );
    assert!(!fx.settings.join("skills/old.txt").exists());
    assert!(!fx.settings.join("skills/off").exists());
    assert_eq!(skills.folder_calls(), 1);
    assert_eq!(gate.closes(), 1);
}

#[tokio::test]
async fn launcher_wrapper_is_what_actually_runs() {
    let fx = Fixture::new();
    let (_launcher, gate, sign_in) = fx.ready();
    fx.write_success_cli();
    let wrapper = fx.base.join("box-wrapper");
    let wrapper_text = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nshift 2\nexec \"$@\"\n",
        fx.capture.join("wrapper_args").display()
    );
    fs::write(&wrapper, wrapper_text).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let launcher = Arc::new(FakeBoxLauncher::new().with_wrapper(
        wrapper.clone(),
        vec!["--profile".to_owned(), "friend.sb".to_owned()],
    ));
    let runner = ClaudeRunner::new(
        launcher.clone(),
        gate.clone(),
        sign_in,
        BoxLimits::default(),
    );
    let result = runner
        .run_task(fx.request("hello", default_inputs()))
        .await
        .unwrap();
    assert_eq!(result.answer, "Hello from fake claude");
    let wrapper_args: Vec<String> = fs::read_to_string(fx.capture.join("wrapper_args"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(wrapper_args[0], "--profile");
    assert_eq!(wrapper_args[1], "friend.sb");
    assert_eq!(wrapper_args[2], fx.cli.display().to_string());
    let fake_args: Vec<String> = fs::read_to_string(fx.capture.join("args"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    let expected: Vec<String> = CLAUDE_ARGS.iter().map(|arg| (*arg).to_owned()).collect();
    assert_eq!(fake_args, expected);
    assert_eq!(launcher.requests().len(), 1);
    assert_eq!(gate.closes(), 1);
}

#[tokio::test]
async fn concurrent_tasks_share_one_gate_and_last_release_closes_it() {
    let fx = Fixture::new();
    let (launcher, gate, sign_in) = fx.ready();
    fx.write_cli(
        r#"
case "$(pwd)" in
  *friend-b*) task_id=b ;;
  *) task_id=a ;;
esac
touch "{CAP}/ready-$task_id"
while [ ! -f "{CAP}/go-$task_id" ]; do sleep 0.02; done
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"ok"}'
"#,
    );
    let friend_b = fx.base.join("friend-b");
    let settings_b = fx.base.join("settings-b");
    let runner = ClaudeRunner::new(launcher, gate.clone(), sign_in, BoxLimits::default());
    let mut request_a = fx.request("a", Vec::new());
    request_a.timeout = Some(Duration::from_secs(10));
    let request_b = TaskRequest {
        agent: AgentSpec::claude(fx.cli.clone()),
        context: BoxContext {
            friend_folder: friend_b,
            settings_home: settings_b,
            sign_in_folder: fx.share.clone(),
        },
        text: "b".to_owned(),
        files: Vec::new(),
        timeout: Some(Duration::from_secs(10)),
    };

    let running_a = runner.start_task(&request_a).unwrap();
    assert!(wait_for_file(&fx.capture.join("ready-a")));
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 0);

    let running_b = runner.start_task(&request_b).unwrap();
    assert!(wait_for_file(&fx.capture.join("ready-b")));
    assert_eq!(gate.opens(), 1, "the second task reuses the open gate");
    assert_eq!(gate.closes(), 0);
    assert_eq!(gate.host_calls().len(), 1);

    fs::write(fx.capture.join("go-a"), "go").unwrap();
    let result_a = running_a.wait().await.unwrap();
    assert_eq!(result_a.answer, "ok");
    assert_eq!(gate.opens(), 1);
    assert_eq!(
        gate.closes(),
        0,
        "the first finished task must not close the shared gate"
    );

    fs::write(fx.capture.join("go-b"), "go").unwrap();
    let result_b = running_b.wait().await.unwrap();
    assert_eq!(result_b.answer, "ok");
    assert_eq!(gate.opens(), 1);
    assert_eq!(
        gate.closes(),
        1,
        "the last task closes the shared gate exactly once"
    );
}

#[tokio::test]
async fn concurrent_cancel_keeps_gate_open_for_remaining_task() {
    let fx = Fixture::new();
    let (launcher, gate, sign_in) = fx.ready();
    fx.write_cli(
        r#"
case "$(pwd)" in
  *friend-b*) task_id=b ;;
  *) task_id=a ;;
esac
touch "{CAP}/ready-$task_id"
while [ ! -f "{CAP}/go-$task_id" ]; do sleep 0.02; done
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"ok"}'
"#,
    );
    let friend_b = fx.base.join("friend-b");
    let settings_b = fx.base.join("settings-b");
    let runner = ClaudeRunner::new(launcher, gate.clone(), sign_in, BoxLimits::default());
    let mut request_a = fx.request("a", Vec::new());
    request_a.timeout = Some(Duration::from_secs(10));
    let request_b = TaskRequest {
        agent: AgentSpec::claude(fx.cli.clone()),
        context: BoxContext {
            friend_folder: friend_b,
            settings_home: settings_b,
            sign_in_folder: fx.share.clone(),
        },
        text: "b".to_owned(),
        files: Vec::new(),
        timeout: Some(Duration::from_secs(10)),
    };

    let running_a = runner.start_task(&request_a).unwrap();
    assert!(wait_for_file(&fx.capture.join("ready-a")));
    let running_b = runner.start_task(&request_b).unwrap();
    assert!(wait_for_file(&fx.capture.join("ready-b")));
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 0);

    running_a.cancel();
    let error = running_a.wait().await.unwrap_err();
    assert!(matches!(
        error,
        RunnerError::RunFailed {
            status: RunStatus::Cancelled,
            ..
        }
    ));
    assert_eq!(gate.opens(), 1);
    assert_eq!(
        gate.closes(),
        0,
        "cancel must not close the other task's gate"
    );

    fs::write(fx.capture.join("go-b"), "go").unwrap();
    let result_b = running_b.wait().await.unwrap();
    assert_eq!(result_b.answer, "ok");
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);
}

#[tokio::test]
async fn different_host_set_while_gate_is_open_fails_closed() {
    let fx = Fixture::new();
    let (launcher, gate, sign_in) = fx.ready();
    fx.write_cli(
        r#"
case "$(pwd)" in
  *friend-b*) task_id=b ;;
  *) task_id=a ;;
esac
touch "{CAP}/ready-$task_id"
while [ ! -f "{CAP}/go-$task_id" ]; do sleep 0.02; done
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"ok"}'
"#,
    );
    let runner = ClaudeRunner::new(launcher, gate.clone(), sign_in, BoxLimits::default());
    let mut request_a = fx.request("a", Vec::new());
    request_a.timeout = Some(Duration::from_secs(10));
    let running_a = runner.start_task(&request_a).unwrap();
    assert!(wait_for_file(&fx.capture.join("ready-a")));

    let mut request_b = fx.request("b", Vec::new());
    request_b.agent = AgentSpec::claude(fx.cli.clone()).with_allowed_hosts(&["other.example"]);
    request_b.context.friend_folder = fx.base.join("friend-b");
    request_b.context.settings_home = fx.base.join("settings-b");
    request_b.timeout = Some(Duration::from_secs(10));
    let Err(error) = runner.start_task(&request_b) else {
        panic!("different host set should fail closed");
    };
    match error {
        RunnerError::Gate(message) => assert!(message.contains("different host set"), "{message}"),
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 0);
    assert_eq!(gate.host_calls().len(), 1);
    assert!(!fx.capture.join("ready-b").exists());

    fs::write(fx.capture.join("go-a"), "go").unwrap();
    let result_a = running_a.wait().await.unwrap();
    assert_eq!(result_a.answer, "ok");
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);
}

#[test]
fn credential_file_permissions_are_hardened() {
    let fx = Fixture::new();
    let expiry = 5_000_u64;
    fx.write_credentials(expiry);
    let source = fx.share.join(".credentials.json");
    fs::set_permissions(&source, fs::Permissions::from_mode(0o644)).unwrap();
    fs::create_dir_all(&fx.settings).unwrap();
    assert_eq!(
        share_credentials(&fx.settings, &fx.share),
        Ok(ShareOutcome::Linked)
    );
    assert_eq!(
        fs::metadata(&source).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let link = credentials_path(&fx.settings);
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(read_token_expiry(&fx.settings).unwrap(), Some(expiry));

    fs::set_permissions(&source, fs::Permissions::from_mode(0o666)).unwrap();
    let edit = force_token_expiry(&fx.settings, 42).unwrap();
    assert_eq!(edit.previous_ms, Some(expiry));
    assert_eq!(edit.new_ms, 42);
    assert_eq!(
        fs::metadata(&source).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(read_token_expiry(&fx.settings).unwrap(), Some(42));
    assert!(
        fs::read_to_string(&source)
            .unwrap()
            .contains("refresh-secret")
    );
}

#[test]
fn noncanonical_symlink_target_is_recognized_as_the_same_shared_credential() {
    let fx = Fixture::new();
    fx.write_credentials(5_000);
    // Build a path whose directory has a symlink component, so its raw form
    // differs from its canonical form on every system (as /var vs
    // /private/var does on macOS).
    let alias = fx.base.join("alias");
    std::os::unix::fs::symlink(&fx.base, &alias).unwrap();
    let alias_settings = alias.join("settings");
    let alias_share = alias.join("share");
    fs::create_dir_all(&alias_settings).unwrap();

    // An earlier writer created the per-friend link using the unresolved
    // alias path.
    assert_eq!(
        share_credentials(&alias_settings, &alias_share),
        Ok(ShareOutcome::Linked)
    );
    let target = alias_settings.join(".credentials.json");
    let raw_target = fs::read_link(&target).unwrap();
    assert!(raw_target.starts_with(&alias));
    assert_ne!(fs::canonicalize(&raw_target).unwrap(), raw_target);

    // The runner resolves its folders to canonical paths; the existing link
    // must still be recognized as the same sharing credential.
    let canonical_settings = fs::canonicalize(&alias_settings).unwrap();
    let canonical_share = fs::canonicalize(&alias_share).unwrap();
    assert_eq!(
        prepare_credentials(&canonical_settings, &canonical_share),
        Ok(ShareOutcome::AlreadyLinked)
    );
    assert_eq!(
        share_credentials(&canonical_settings, &canonical_share),
        Ok(ShareOutcome::AlreadyLinked)
    );

    // A link to a genuinely different credential file is still refused.
    let other = fx.base.join("other-credentials.json");
    fs::write(
        &other,
        r#"{"claudeAiOauth":{"accessToken":"other","refreshToken":"other","expiresAt":1}}"#,
    )
    .unwrap();
    fs::remove_file(&target).unwrap();
    std::os::unix::fs::symlink(&other, &target).unwrap();
    assert!(matches!(
        prepare_credentials(&canonical_settings, &canonical_share),
        Err(CredentialsError::Conflict(_))
    ));
    assert!(matches!(
        share_credentials(&canonical_settings, &canonical_share),
        Err(CredentialsError::Conflict(_))
    ));
}

#[tokio::test]
async fn forced_expiry_refresh_accepts_noncanonical_existing_share_symlink() {
    let fx = Fixture::new();
    fx.write_credentials(now_unix_ms() + 3_600_000);
    fx.write_cli(
        r#"
NEW_EXP=$(( $(date +%s) * 1000 + 7200000 ))
printf '{"claudeAiOauth":{"accessToken":"alias-access","refreshToken":"alias-refresh","expiresAt":%s,"scopes":["user:inference"]}}
' "$NEW_EXP" > "$CLAUDE_CONFIG_DIR/.credentials.json.tmp"
mv "$CLAUDE_CONFIG_DIR/.credentials.json.tmp" "$CLAUDE_CONFIG_DIR/.credentials.json"
printf '%s
' '{"type":"result","subtype":"success","is_error":false,"result":"alias refreshed"}'
"#,
    );
    let alias = fx.base.join("alias");
    std::os::unix::fs::symlink(&fx.base, &alias).unwrap();
    let alias_settings = alias.join("settings");
    let alias_share = alias.join("share");
    fs::create_dir_all(&alias_settings).unwrap();
    assert_eq!(
        share_credentials(&alias_settings, &alias_share),
        Ok(ShareOutcome::Linked)
    );
    let target = alias_settings.join(".credentials.json");
    let raw_target = fs::read_link(&target).unwrap();
    assert!(raw_target.starts_with(&alias));
    assert_ne!(fs::canonicalize(&raw_target).unwrap(), raw_target);
    force_token_expiry(&alias_settings, 1_000).unwrap();

    let launcher = Arc::new(FakeBoxLauncher::new());
    let gate = Arc::new(FakeGate::new(43_126));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let runner = ClaudeRunner::new(launcher, gate, sign_in, BoxLimits::default());
    let result = runner
        .run_task(TaskRequest {
            agent: AgentSpec::claude(fx.cli.clone()),
            context: BoxContext {
                friend_folder: fx.friend.clone(),
                settings_home: alias_settings.clone(),
                sign_in_folder: alias_share.clone(),
            },
            text: "task after expiry".to_owned(),
            files: Vec::new(),
            timeout: None,
        })
        .await
        .unwrap();
    assert_eq!(result.answer, "alias refreshed");
    let canonical_share = fs::canonicalize(&alias_share).unwrap();
    let shared: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(canonical_share.join(".credentials.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        shared["claudeAiOauth"]["refreshToken"], "alias-refresh",
        "refresh must write back through a canonical/noncanonical shared link"
    );
    assert!(
        fs::symlink_metadata(&target)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn prepare_credentials_recovers_a_newer_refreshed_regular_file_and_relinks() {
    let fx = Fixture::new();
    fx.write_credentials(1_000);
    fs::create_dir_all(&fx.settings).unwrap();
    std::thread::sleep(Duration::from_millis(20));
    let target = fx.settings.join(".credentials.json");
    fs::write(
        &target,
        r#"{"claudeAiOauth":{"accessToken":"recovered-access","refreshToken":"recovered-refresh","expiresAt":9000000,"scopes":["user:inference"]}}"#,
    )
    .unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();

    assert_eq!(
        prepare_credentials(&fx.settings, &fx.share),
        Ok(ShareOutcome::Linked)
    );
    assert_eq!(read_token_expiry(&fx.share).unwrap(), Some(9_000_000));
    assert!(
        fs::read_to_string(fx.share.join(".credentials.json"))
            .unwrap()
            .contains("recovered-refresh")
    );
    assert!(
        fs::symlink_metadata(&target)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::canonicalize(&target).unwrap(),
        fs::canonicalize(fx.share.join(".credentials.json")).unwrap()
    );
    assert_eq!(
        fs::metadata(fx.share.join(".credentials.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn empty_refreshed_credential_never_overwrites_the_sharing_sign_in() {
    let fx = Fixture::new();
    fx.write_credentials(1_000);
    let before = fs::read(fx.share.join(".credentials.json")).unwrap();
    fs::create_dir_all(&fx.settings).unwrap();
    let target = fx.settings.join(".credentials.json");
    std::thread::sleep(Duration::from_millis(20));
    fs::write(
        &target,
        r#"{"claudeAiOauth":{"accessToken":"","refreshToken":"","expiresAt":0}}"#,
    )
    .unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();

    let error = prepare_credentials(&fx.settings, &fx.share).unwrap_err();
    assert!(matches!(error, CredentialsError::Malformed(_)));
    assert_eq!(
        fs::read(fx.share.join(".credentials.json")).unwrap(),
        before,
        "the real sharing sign-in must stay byte-identical"
    );

    fs::write(
        &target,
        r#"{"claudeAiOauth":{"accessToken":"","refreshToken":""}}"#,
    )
    .unwrap();
    let error = sync_credentials_after(&fx.settings, &fx.share).unwrap_err();
    assert!(matches!(error, CredentialsError::Malformed(_)));
    assert_eq!(
        fs::read(fx.share.join(".credentials.json")).unwrap(),
        before,
        "a failed refresh must not overwrite the real sharing sign-in"
    );
}

#[test]
fn credential_symlink_source_is_rejected() {
    let fx = Fixture::new();
    let real = fx.base.join("real-credentials");
    fs::write(&real, "{}").unwrap();
    std::os::unix::fs::symlink(&real, fx.share.join(".credentials.json")).unwrap();
    fs::create_dir_all(&fx.settings).unwrap();
    assert!(matches!(
        share_credentials(&fx.settings, &fx.share),
        Err(CredentialsError::Conflict(_))
    ));
}

#[test]
fn credential_helpers_read_force_and_share() {
    let fx = Fixture::new();
    let expiry = 5_000_u64;
    fx.write_credentials(expiry);
    fs::create_dir_all(&fx.settings).unwrap();
    assert_eq!(
        share_credentials(&fx.settings, &fx.share),
        Ok(ShareOutcome::Linked)
    );
    assert_eq!(
        share_credentials(&fx.settings, &fx.share),
        Ok(ShareOutcome::AlreadyLinked)
    );
    let link = credentials_path(&fx.settings);
    assert_eq!(read_token_expiry(&fx.settings).unwrap(), Some(expiry));
    assert!(!token_is_expired(&fx.settings, 4_999).unwrap());
    assert!(token_is_expired(&fx.settings, 5_000).unwrap());
    assert!(refresh_needed(&fx.settings, 4_000, 1_000).unwrap());
    let edit = force_token_expiry(&fx.settings, 10).unwrap();
    assert_eq!(edit.previous_ms, Some(expiry));
    assert_eq!(edit.new_ms, 10);
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(read_token_expiry(&fx.share).unwrap(), Some(10));

    let empty = Fixture::new();
    assert_eq!(
        share_credentials(&empty.settings, &empty.share),
        Ok(ShareOutcome::NotPresent)
    );
    fs::create_dir_all(&empty.settings).unwrap();
    fs::write(empty.share.join(".credentials.json"), "{}").unwrap();
    fs::write(credentials_path(&empty.settings), "different").unwrap();
    assert!(matches!(
        share_credentials(&empty.settings, &empty.share),
        Err(CredentialsError::Conflict(_))
    ));

    let top = Fixture::new();
    let settings = top.base.join("top-settings");
    fs::create_dir_all(&settings).unwrap();
    fs::write(
        credentials_path(&settings),
        r#"{"expiresAt":123,"refreshToken":"r"}"#,
    )
    .unwrap();
    assert_eq!(read_token_expiry(&settings).unwrap(), Some(123));
    let edit = force_token_expiry(&settings, 45).unwrap();
    assert_eq!(edit.previous_ms, Some(123));
    assert_eq!(read_token_expiry(&settings).unwrap(), Some(45));
    assert!(
        fs::read_to_string(credentials_path(&settings))
            .unwrap()
            .contains("\"refreshToken\": \"r\"")
    );
    fs::write(credentials_path(&settings), "not-json").unwrap();
    assert!(matches!(
        read_token_expiry(&settings),
        Err(CredentialsError::Malformed(_))
    ));
    assert!(matches!(
        read_token_expiry(&top.base.join("absent")),
        Err(CredentialsError::NotFound(_))
    ));
}

#[tokio::test]
async fn shared_task_runner_runs_with_paths_and_stops() {
    let fx = Fixture::new();
    fx.write_credentials(now_unix_ms() + 3_600_000);
    fx.write_success_cli();
    let launcher = Arc::new(FakeBoxLauncher::new());
    let gate = Arc::new(FakeGate::new(43_140));
    let sign_in = Arc::new(FakeSignIn::signed_in());
    let runner = ClaudeRunner::new(launcher, gate.clone(), sign_in, BoxLimits::default());
    let request = TaskRunRequest {
        id: "run-1".into(),
        agent: AgentSpec::claude(fx.cli.clone()),
        context: batonly_claude_runner::SignInContext {
            friend_folder: fx.friend.clone(),
            settings_home: fx.settings.clone(),
            sign_in_folder: fx.share.clone(),
        },
        text: "shared".into(),
        files: default_inputs()
            .into_iter()
            .map(|file| batonly_sandbox::boxed::TaskFile::new(file.name, file.bytes))
            .collect(),
        timeout: None,
    };
    let result = TaskRunner::run_task(&runner, request, TaskControl::new())
        .await
        .unwrap();
    assert_eq!(result.answer, "Hello from fake claude");
    assert_eq!(result.record.id, "run-1");
    assert_eq!(result.record.summary, "Completed");
    assert_eq!(
        result
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        vec!["note.txt", "out/nested.txt", "result.txt"]
    );
    assert_eq!(gate.opens(), 1);
    assert_eq!(gate.closes(), 1);

    assert!(matches!(
        TaskRunner::run(&ClaudeRunner::refusing(), "x", &[])
            .await
            .unwrap_err(),
        BoxError::Invalid(_)
    ));

    let fx2 = Fixture::new();
    let (launcher2, gate2, sign_in2) = fx2.ready();
    fx2.write_cli(
        r#"
printf '%s' "$$" > "{CAP}/pid"
while :; do sleep 1; done
"#,
    );
    let runner2 = Arc::new(ClaudeRunner::new(
        launcher2,
        gate2.clone(),
        sign_in2,
        BoxLimits::default(),
    ));
    let request2 = TaskRunRequest {
        id: "run-2".into(),
        agent: AgentSpec::claude(fx2.cli.clone()),
        context: batonly_claude_runner::SignInContext {
            friend_folder: fx2.friend.clone(),
            settings_home: fx2.settings.clone(),
            sign_in_folder: fx2.share.clone(),
        },
        text: "stop".into(),
        files: Vec::new(),
        timeout: Some(Duration::from_secs(30)),
    };
    let control = TaskControl::new();
    let control2 = control.clone();
    let handle =
        tokio::spawn(async move { TaskRunner::run_task(&*runner2, request2, control2).await });
    let pid_path = fx2.capture.join("pid");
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
    let pid = read_pid(&pid_path);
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
