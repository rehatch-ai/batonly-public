//! Check the installed CLI under the task profile, including on cached admission.
//! No task text, account operations or model responses are needed for these checks.
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::{BoxError, BoxRequest, CommandSpec, PreparedBox, supports_boxed_version};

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
) -> Result<(), BoxError> {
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
        inspect(cmd, init)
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
            if !check(&["--version"], false)?
                .trim()
                .strip_prefix("codex-cli ")
                .is_some_and(|v| supports_boxed_version("codex", v))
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
                || !check(&["--version"], false)?
                    .trim()
                    .strip_suffix(" (Claude Code)")
                    .is_some_and(|v| supports_boxed_version("claude", v))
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

fn staged_skills(request: &BoxRequest) -> Result<BTreeSet<String>, BoxError> {
    // The pinned CLI retains these two built-ins with bundled skills off.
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
fn inspect(mut cmd: Command, init: bool) -> Result<String, BoxError> {
    const LIMIT: u64 = 256 * 1024;
    let deadline = Instant::now() + Duration::from_secs(12);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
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
    let output = recv.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    if !init && output.is_ok() {
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait()? {
                return if status.success() {
                    output.map_err(|_| refused())
                } else {
                    Err(refused())
                };
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    #[cfg(unix)]
    let _ = tree.kill_blocking();
    let _ = child.kill();
    child.wait()?;
    if !init {
        return Err(refused());
    }
    output.map_err(|_| refused())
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
        assert!(run(&task, "codex-cli 0.180.1", "[]").is_err());
        assert!(run(&task, version, "[{}]").is_err());
        assert!(run(&task, version, "").is_err());
        task.args.push("--enable".into());
        task.args.push("apps".into());
        assert!(run(&task, version, "[]").is_err());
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
