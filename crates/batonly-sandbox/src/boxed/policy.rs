//! Check the installed CLI under the task profile, including on cached admission.
//! No task text, account operations or model responses are needed for these checks.
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::{
    BoxError, BoxRequest, CommandSpec, PreparedBox, TaskControl, boxed_version_from_output,
};

fn refused() -> BoxError {
    BoxError::Unavailable("cannot verify the boxed agent tool policy".into())
}

const FEATURES: [&str; 4] = [
    "apps",
    "plugins",
    "remote_plugin",
    "skill_mcp_dependency_install",
];
const TOOLS: &str = "Bash,Edit,Glob,Grep,NotebookEdit,Read,Skill,WebSearch,Write";

pub(super) fn verify(
    request: &BoxRequest,
    task: &CommandSpec,
    prepared: &PreparedBox,
    control: &TaskControl,
) -> Result<(), BoxError> {
    if request.agent.name == "codex" {
        // features list and mcp list cannot take exec's --strict-config.
        // Accept only our freshly generated file, even for legacy keys.
        let home = request.settings_home.join("codex");
        let config = home.join("config.toml");
        let meta = std::fs::symlink_metadata(&config)?;
        if task
            .env
            .get(OsStr::new("CODEX_HOME"))
            .map(std::path::Path::new)
            != Some(home.as_path())
            || !meta.is_file()
            || meta.len() != super::BOXED_CODEX_CONFIG.len() as u64
            || std::fs::read(config)? != super::BOXED_CODEX_CONFIG.as_bytes()
        {
            return Err(refused());
        }
    }
    let wrapped = &prepared.command;
    let prefix = wrapped
        .args
        .strip_suffix(task.args.as_slice())
        .ok_or_else(refused)?;
    if wrapped.env != task.env || wrapped.cwd != task.cwd || prefix.is_empty() {
        return Err(refused());
    }
    let check = |args: &[&str], init: bool| {
        let mut cmd = Command::new(&wrapped.program);
        cmd.env_clear()
            .envs(&wrapped.env)
            .current_dir(&wrapped.cwd)
            .args(prefix)
            .args(args);
        // The sandbox admits only the gate port. Never send the diagnostic
        // prompt to a model or use the gate for discovery during inspection.
        for key in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            cmd.env(key, "http://127.0.0.1:1");
        }
        if init {
            cmd.env("ANTHROPIC_BASE_URL", "http://127.0.0.1:1");
        }
        inspect(cmd, init, control)
    };
    verify_args(request, task, check)
}

fn verify_args(
    request: &BoxRequest,
    task: &CommandSpec,
    check: impl Fn(&[&str], bool) -> Result<String, BoxError>,
) -> Result<(), BoxError> {
    let args = task
        .args
        .iter()
        .map(|a| a.to_str().ok_or_else(refused))
        .collect::<Result<Vec<_>, _>>()?;
    match request.agent.name.as_str() {
        "codex" => {
            let [
                "exec",
                "--skip-git-repo-check",
                "--json",
                "--dangerously-bypass-approvals-and-sandbox",
                "--strict-config",
                "--no-subagents",
                flags @ ..,
                "--cd",
                folder,
                "--output-last-message",
                _,
                "-",
            ] = args.as_slice()
            else {
                return Err(refused());
            };
            if flags.len() != 10
                || std::path::Path::new(folder) != task.cwd
                || !matches!(std::fs::symlink_metadata(task.cwd.join(".codex")),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
            {
                return Err(refused());
            }
            if boxed_version_from_output("codex", &check(&["--version"], false)?).is_none()
                || !FEATURES
                    .iter()
                    .all(|f| flags.windows(2).any(|pair| pair == ["--disable", *f]))
                || !flags.ends_with(&["-c", "mcp_servers={}"])
            {
                return Err(refused());
            }
            let mut query = flags.to_vec();
            query.extend(["features", "list"]);
            if !disabled(&check(&query, false)?) {
                return Err(refused());
            }
            query.truncate(flags.len());
            query.extend(["mcp", "list", "--json"]);
            if !matches!(serde_json::from_str::<Value>(&check(&query,false)?),Ok(Value::Array(items)) if items.is_empty())
            {
                return Err(refused());
            }
        }
        "claude" => {
            check_claude_home(request, task)?;
            if task
                .env
                .get(OsStr::new("CLAUDE_CODE_DISABLE_BUNDLED_SKILLS"))
                != Some(&OsString::from("1"))
                || args.len() != 12
                || task.env.get(OsStr::new("ENABLE_CLAUDEAI_MCP_SERVERS"))
                    != Some(&OsString::from("false"))
                || !args.contains(&"--strict-mcp-config")
                || !args.windows(2).any(|p| p == ["--setting-sources", "user"])
                || !args.windows(2).any(|p| p == ["--tools", TOOLS])
                || !args.windows(2).any(|p| {
                    p == [
                        "--settings",
                        r#"{"disableAllHooks":true,"disableClaudeAiConnectors":true}"#,
                    ]
                })
                || boxed_version_from_output("claude", &check(&["--version"], false)?).is_none()
            {
                return Err(refused());
            }
            let mut probe = args;
            probe.extend(["--no-session-persistence", "--", "inventory"]);
            let init: Value = serde_json::from_str(&check(&probe, true)?).map_err(|_| refused())?;
            let skills = staged_skills(request)?;
            if !allowed_init(&init, &skills) {
                return Err(refused());
            }
        }
        _ => return Err(refused()),
    }
    Ok(())
}

fn check_claude_home(request: &BoxRequest, task: &CommandSpec) -> Result<(), BoxError> {
    for key in ["HOME", "CLAUDE_CONFIG_DIR"] {
        if task.env.get(OsStr::new(key)).map(std::path::Path::new)
            != Some(request.settings_home.as_path())
        {
            return Err(refused());
        }
    }
    for name in [
        ".claude.json",
        "settings.json",
        "settings.local.json",
        "plugins",
        "commands",
        "agents",
        ".claude",
        "CLAUDE.md",
    ] {
        if !matches!(std::fs::symlink_metadata(request.settings_home.join(name)),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
        {
            return Err(refused());
        }
    }
    Ok(())
}

fn staged_skills(request: &BoxRequest) -> Result<BTreeSet<String>, BoxError> {
    // The tested CLI retains these two built-ins with bundled skills off.
    let mut skills = BTreeSet::from(["doctor".to_owned(), "plugin-authoring".to_owned()]);
    if let Some(path) = &request.skills_folder
        && path.try_exists()?
    {
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() || !entry.path().join("SKILL.md").is_file() {
                return Err(refused());
            }
            skills.insert(entry.file_name().into_string().map_err(|_| refused())?);
        }
    }
    Ok(skills)
}

fn disabled(output: &str) -> bool {
    FEATURES.iter().all(|name| {
        let mut rows = output
            .lines()
            .filter(|line| line.split_whitespace().next() == Some(*name));
        rows.next()
            .is_some_and(|row| row.split_whitespace().eq([*name, "stable", "false"]))
            && rows.next().is_none()
    })
}

fn allowed_init(init: &Value, skills: &BTreeSet<String>) -> bool {
    let names = |field: &str| {
        init[field]
            .as_array()?
            .iter()
            .map(|s| s.as_str())
            .collect::<Option<BTreeSet<_>>>()
    };
    init["type"] == "system"
        && init["subtype"] == "init"
        && init["mcp_servers"].as_array().is_some_and(Vec::is_empty)
        && init["plugins"]
            .as_array()
            .is_some_and(|plugins| plugins.iter().all(|p| p["path"] == "builtin"))
        && names("tools") == Some(TOOLS.split(',').collect())
        && names("skills") == Some(skills.iter().map(String::as_str).collect())
}

// Bound output and wall time. Claude publishes its inventory before the
// first response. Stop at that event rather than waiting for network retries.
fn inspect(mut cmd: Command, init: bool, control: &TaskControl) -> Result<String, BoxError> {
    const LIMIT: u64 = 256 * 1024;
    let deadline = Instant::now() + Duration::from_secs(12);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = control.while_running(|| cmd.spawn())??;
    #[cfg(unix)]
    let tree = crate::process_tree::TaskProcessTree::new(child.id());
    let pipe = child.stdout.take().ok_or_else(refused)?;
    let (send, recv) = mpsc::channel();
    std::thread::spawn(move || {
        let mut stream = BufReader::new(pipe.take(LIMIT + 1));
        let mut text = String::new();
        if init {
            for line in stream.lines() {
                let Ok(line) = line else { return };
                let Ok(event) = serde_json::from_str::<Value>(&line) else {
                    return;
                };
                if event["type"] == "system" && event["subtype"] == "init" {
                    let _ = send.send(line);
                    return;
                }
            }
        } else if stream.read_to_string(&mut text).is_ok() && text.len() as u64 <= LIMIT {
            let _ = send.send(text);
        }
    });
    let mut output = None;
    while control.requested().is_none() && Instant::now() < deadline {
        #[cfg(unix)]
        if tree.track().is_err() {
            break;
        }
        if output.is_none() {
            match recv.recv_timeout(Duration::from_millis(25)) {
                Ok(text) => output = Some(text),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        if init {
            break;
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                // A diagnostic that closed stdout may still have descendants.
                // Finish cleanup before the workspace receives attachments.
                #[cfg(unix)]
                tree.kill_blocking()?;
                return output.ok_or_else(refused);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            _ => break,
        }
    }
    #[cfg(unix)]
    let cleanup = tree.kill_blocking();
    let _ = child.kill();
    child.wait()?;
    #[cfg(unix)]
    cleanup?;
    if !init || control.requested().is_some() {
        return Err(refused());
    }
    output.ok_or_else(refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_requires_verified_version_flags_and_empty_effective_server_list() {
        use crate::boxed::{AgentSpec, BoxLimits, GatePort};
        let root = tempfile::tempdir().unwrap();
        let request = BoxRequest {
            agent: AgentSpec::codex("codex"),
            friend_folder: root.path().into(),
            settings_home: root.path().join("settings"),
            sign_in_folder: root.path().join("sign-in"),
            gate_port: GatePort::new(18080).unwrap(),
            limits: BoxLimits::default(),
            skills_folder: None,
        };
        let mut task = CommandSpec {
            cwd: root.path().into(),
            args: [
                "exec",
                "--skip-git-repo-check",
                "--json",
                "--dangerously-bypass-approvals-and-sandbox",
                "--strict-config",
                "--no-subagents",
                "--disable",
                "apps",
                "--disable",
                "plugins",
                "--disable",
                "remote_plugin",
                "--disable",
                "skill_mcp_dependency_install",
                "-c",
                "mcp_servers={}",
                "--cd",
                root.path().to_str().unwrap(),
                "--output-last-message",
                "out",
                "-",
            ]
            .map(OsString::from)
            .to_vec(),
            ..CommandSpec::default()
        };
        let run = |task: &CommandSpec, version: &str, servers: &str| {
            verify_args(&request, task, |args, _| match args {
                ["--version"] => Ok(version.into()),
                [.., "features", "list"] => {
                    Ok(FEATURES.map(|f| format!("{f} stable false")).join("\n"))
                }
                [.., "mcp", "list", "--json"] => Ok(servers.into()),
                _ => Err(refused()),
            })
        };
        let version = "codex-cli 0.180.0";
        assert!(run(&task, version, "[]").is_ok());
        for missing in
            FEATURES
                .into_iter()
                .chain(["--no-subagents", "--strict-config", "mcp_servers={}"])
        {
            let mut incomplete = task.clone();
            incomplete.args.retain(|a| a != missing);
            assert!(run(&incomplete, version, "[]").is_err());
        }
        for banner in ["codex-cli 0.180.1", "codex-cli 0.179.0"] {
            assert!(run(&task, banner, "[]").is_ok());
            assert!(run(&task, banner, "[{}]").is_err());
        }
        assert!(run(&task, version, "[{}]").is_err());
        assert!(run(&task, version, "").is_err());
        if std::env::var_os("BATONLY_TEST_BOXED_TOOLS").is_some() {
            verify_local_codex(&request, task.clone());
        }
        task.args.push("--enable".into());
        task.args.push("apps".into());
        assert!(run(&task, version, "[]").is_err());
    }

    // Run the production checks with a local executable and temporary home.
    // No real credentials, model request, project settings or inherited env.
    fn verify_local_codex(request: &BoxRequest, mut task: CommandSpec) {
        let cli = std::path::PathBuf::from(std::env::var_os("HOME").unwrap())
            .join(".local/bin/codex")
            .canonicalize()
            .unwrap();
        let home = request.settings_home.join("codex");
        std::fs::create_dir_all(&home).unwrap();
        task.program.clone_from(&cli);
        task.env
            .insert("HOME".into(), request.settings_home.clone().into());
        task.env.insert("CODEX_HOME".into(), home.clone().into());
        task.env
            .insert("PATH".into(), "/usr/local/bin:/usr/bin:/bin".into());
        let mut command = task.clone();
        command.program = "/usr/bin/env".into();
        command.args.insert(0, cli.into());
        let prepared = PreparedBox { command };
        let check = || verify(request, &task, &prepared, &TaskControl::new());
        assert!(check().is_err());
        for text in [
            "[invalid",
            "experimental_use_rmcp_client = true",
            "[features]\napps = true",
            "[mcp_servers.fixture]\ncommand = 'fixture'",
        ] {
            std::fs::write(home.join("config.toml"), text).unwrap();
            assert!(check().is_err());
        }
        std::fs::write(home.join("config.toml"), super::super::BOXED_CODEX_CONFIG).unwrap();
        check().unwrap();
    }

    #[test]
    fn claude_rejects_overrides_and_missing_controls_before_a_task() {
        use crate::boxed::{AgentSpec, BoxLimits, GatePort};
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("settings");
        let folder = root.path().join("friend");
        let skill = home.join("skills/fixture");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: fixture\ndescription: a local fixture\n---\nInert skill.",
        )
        .unwrap();
        let request = BoxRequest {
            agent: AgentSpec::claude("claude"),
            friend_folder: folder.clone(),
            settings_home: home.clone(),
            sign_in_folder: root.path().join("sign-in"),
            gate_port: GatePort::new(18080).unwrap(),
            limits: BoxLimits::default(),
            skills_folder: Some(home.join("skills")),
        };
        let mut task = CommandSpec {
            cwd: folder,
            args: [
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--dangerously-skip-permissions",
                "--setting-sources",
                "user",
                "--settings",
                r#"{"disableAllHooks":true,"disableClaudeAiConnectors":true}"#,
                "--strict-mcp-config",
                "--tools",
                TOOLS,
            ]
            .map(OsString::from)
            .to_vec(),
            ..CommandSpec::default()
        };
        task.env.insert("HOME".into(), home.clone().into());
        task.env
            .insert("CLAUDE_CONFIG_DIR".into(), home.clone().into());
        task.env
            .insert("PATH".into(), "/usr/local/bin:/usr/bin:/bin".into());
        task.env
            .insert("CLAUDE_CODE_DISABLE_BUNDLED_SKILLS".into(), "1".into());
        let reported = |_: &[&str], init: bool| {
            if init {
                Ok(serde_json::json!({"type":"system","subtype":"init","tools":TOOLS.split(',').collect::<Vec<_>>(),"mcp_servers":[],"plugins":[],"skills":["fixture","doctor","plugin-authoring"]}).to_string())
            } else {
                Ok("2.1.358 (Claude Code)".into())
            }
        };
        assert!(verify_args(&request, &task, reported).is_err());
        task.env
            .insert("ENABLE_CLAUDEAI_MCP_SERVERS".into(), "false".into());
        verify_args(&request, &task, reported).unwrap();
        for body in ["{", r#"{"disableClaudeAiConnectors":false}"#] {
            std::fs::write(home.join("settings.json"), body).unwrap();
            assert!(verify_args(&request, &task, reported).is_err());
        }
        std::fs::remove_file(home.join("settings.json")).unwrap();
        let mut ignored = task.clone();
        ignored.args.retain(|a| a != "--strict-mcp-config");
        assert!(verify_args(&request, &ignored, reported).is_err());
        if std::env::var_os("BATONLY_TEST_BOXED_TOOLS").is_some() {
            std::fs::write(home.join(".credentials.json"),r#"{"claudeAiOauth":{"accessToken":"fixture","refreshToken":"fixture","expiresAt":2000000000000,"scopes":["user:inference","user:mcp_servers"]}}"#).unwrap();
            let cli = std::path::PathBuf::from(std::env::var_os("HOME").unwrap())
                .join(".local/bin/claude")
                .canonicalize()
                .unwrap();
            task.program.clone_from(&cli);
            let mut command = task.clone();
            command.program = "/usr/bin/env".into();
            command.args.insert(0, cli.into());
            let prepared = PreparedBox { command };
            verify(&request, &task, &prepared, &TaskControl::new()).unwrap();
            // The CLI has now populated this task's private settings.
            // Refuse reuse with a pre-existing connector source.
            std::fs::write(
                home.join(".claude.json"),
                r#"{"mcpServers":{"fixture":{}}}"#,
            )
            .unwrap();
            assert!(verify(&request, &task, &prepared, &TaskControl::new()).is_err());
        }
    }

    #[test]
    fn missing_conflicting_or_enabled_features_fail() {
        let off = FEATURES.map(|f| format!("{f} stable false")).join("\n");
        assert!(disabled(&off));
        assert!(!disabled(""));
        assert!(!disabled(
            &off.replace("apps stable false", "apps stable true")
        ));
        assert!(!disabled(&format!("{off}\napps stable true")));
    }

    #[test]
    fn reject_unexpected_tools_plugins_servers_and_skills() {
        let clean = serde_json::json!({"type":"system","subtype":"init","tools":TOOLS.split(',').collect::<Vec<_>>(),"mcp_servers":[],"plugins":[],"skills":["enabled"]});
        let expected = BTreeSet::from(["enabled".to_owned()]);
        assert!(allowed_init(&clean, &expected));
        for key in ["tools", "plugins", "skills", "mcp_servers"] {
            let mut other = clean.clone();
            other[key]
                .as_array_mut()
                .unwrap()
                .push(Value::from("unexpected"));
            assert!(!allowed_init(&other, &expected));
            other[key] = Value::Null;
            assert!(!allowed_init(&other, &expected));
        }
    }
}
