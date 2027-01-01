//! Connector shell adapter for the product box probes (slice X13).
//!
//! The probe plan, verdicts, storage and the trial's canary checks live in
//! [`batonly_sandbox::boxed::probe`]. This module implements its
//! [`ProbeShell`] transport over the merged Claude Code (`X6`) and Codex
//! (`X7`) runner interfaces:
//!
//! - box preflight and boxed command execution use the runners' `BoxLauncher`
//!   and `NetworkGate` seams with the runner's allowed provider hosts;
//! - agent task checks (P2 and P7) run through `ClaudeRunner` / `CodexRunner`
//!   themselves, including their sign-in link, limits, output capture and
//!   process-group cleanup;
//! - token-expiry checks use the runners' credential helpers;
//! - host controls run through `/bin/sh` with a cleared environment and no
//!   inherited host secrets.
//!
//! A normal build wires real box launcher/gate/sign-in implementations here.
//! With no real box launcher the shared `NoRealBoxLauncher` refuses at
//! `check_ready`, so the probe fails closed and no sharing starts. Tests use
//! the shared box test fakes and need no network, keychain or sign-in values.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use batonly_claude_runner as claude;
use batonly_codex_runner as codex;
use batonly_sandbox::boxed::probe::{
    ProbeAgent, ProbeBoxContext, ProbeLayout, ProbeOutput, ProbeRequest, ProbeShell,
    ProbeTaskOutcome,
};
use batonly_sandbox::boxed::{
    AgentSpec, BoxError, BoxLauncher, BoxLimits, BoxRequest, CommandSpec, NetworkGate,
    PROBE_SHELL_PROGRAM, SignIn, SignInContext, SignInState, Skills,
};
use tokio::process::Command;

const PROBE_COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
const PROBE_TASK_TIMEOUT: Duration = Duration::from_secs(180);
const HOST_PATH: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";
const MAX_CAPTURE_BYTES: usize = 1024 * 1024;

/// A probe shell backed by the merged Claude Code runner interfaces.
pub struct ClaudeProbeShell {
    launcher: std::sync::Arc<dyn BoxLauncher>,
    gate: std::sync::Arc<dyn NetworkGate>,
    sign_in: std::sync::Arc<dyn SignIn>,
    agent: AgentSpec,
    limits: BoxLimits,
    runner: claude::ClaudeRunner,
}

impl ClaudeProbeShell {
    /// Wraps the Claude Code runner's launcher, gate and sign-in interfaces.
    #[must_use]
    pub fn new(
        launcher: std::sync::Arc<dyn BoxLauncher>,
        gate: std::sync::Arc<dyn NetworkGate>,
        sign_in: std::sync::Arc<dyn SignIn>,
        program: PathBuf,
    ) -> Self {
        let limits = BoxLimits::default();
        let probe_sign_in: std::sync::Arc<dyn SignIn> = std::sync::Arc::new(ProbeSignIn {
            inner: sign_in,
            marker: claude::CREDENTIALS_FILE,
        });
        let runner = claude::ClaudeRunner::new(
            std::sync::Arc::clone(&launcher),
            std::sync::Arc::clone(&gate),
            std::sync::Arc::clone(&probe_sign_in),
            limits,
        );
        Self {
            launcher,
            gate,
            sign_in: probe_sign_in,
            agent: AgentSpec::claude(program),
            limits,
            runner,
        }
    }

    /// Copies the switched-on skills into each probe run's settings home.
    #[must_use]
    pub fn with_skills(mut self, skills: std::sync::Arc<dyn Skills>) -> Self {
        self.runner = self.runner.clone().with_skills(skills);
        self
    }
}

/// A probe shell backed by the merged Codex runner interfaces.
pub struct CodexProbeShell {
    launcher: std::sync::Arc<dyn BoxLauncher>,
    gate: std::sync::Arc<dyn NetworkGate>,
    sign_in: std::sync::Arc<dyn SignIn>,
    agent: AgentSpec,
    limits: BoxLimits,
    runner: codex::CodexRunner,
}

impl CodexProbeShell {
    /// Wraps the Codex runner's launcher, gate, sign-in and skills
    /// interfaces.
    #[must_use]
    pub fn new(
        launcher: std::sync::Arc<dyn BoxLauncher>,
        gate: std::sync::Arc<dyn NetworkGate>,
        sign_in: std::sync::Arc<dyn SignIn>,
        skills: std::sync::Arc<dyn Skills>,
        program: PathBuf,
    ) -> Self {
        let limits = BoxLimits::default();
        let probe_sign_in: std::sync::Arc<dyn SignIn> = std::sync::Arc::new(ProbeSignIn {
            inner: sign_in,
            marker: "codex/auth.json",
        });
        let runner = codex::CodexRunner::new(
            std::sync::Arc::clone(&launcher),
            std::sync::Arc::clone(&gate),
            std::sync::Arc::clone(&probe_sign_in),
            skills,
            program.clone(),
        );
        Self {
            launcher,
            gate,
            sign_in: probe_sign_in,
            agent: AgentSpec::codex(program),
            limits,
            runner,
        }
    }
}

/// Probe-only sign-in view. The probe runner copies the sharing sign-in into
/// a temporary workspace and never passes the real sharing folder to a box.
/// Real manager state rejects that isolated copy as a different folder; for
/// that copy, signed-in means the copied marker is a regular file with a
/// usable credential shape for the agent.
struct ProbeSignIn {
    inner: std::sync::Arc<dyn SignIn>,
    marker: &'static str,
}

impl SignIn for ProbeSignIn {
    fn state(&self, context: &SignInContext) -> Result<SignInState, BoxError> {
        match self.inner.state(context) {
            Ok(state) => Ok(state),
            Err(BoxError::Invalid(_)) => {
                let marker = context.sign_in_folder.join(self.marker);
                let meta = match fs::symlink_metadata(&marker) {
                    Ok(meta) => meta,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        return Ok(SignInState::SignedOut);
                    }
                    Err(error) => return Err(BoxError::Io(error)),
                };
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Ok(SignInState::SignedOut);
                }
                let Ok(bytes) = fs::read(&marker) else {
                    return Ok(SignInState::SignedOut);
                };
                let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
                    return Ok(SignInState::SignedOut);
                };
                let usable = if self.marker == claude::CREDENTIALS_FILE {
                    claude::credential_value_is_usable(&value)
                } else if self.marker == "codex/auth.json" {
                    codex::codex_auth_value_is_usable(&value)
                } else {
                    false
                };
                Ok(if usable {
                    SignInState::SignedIn
                } else {
                    SignInState::SignedOut
                })
            }
            Err(error) => Err(error),
        }
    }

    fn start(&self, context: &SignInContext) -> Result<SignInState, BoxError> {
        self.inner.start(context)
    }
}

fn box_env(
    settings_home: &Path,
    port: u16,
    extra: &[(&str, &Path)],
) -> BTreeMap<OsString, OsString> {
    let mut env = BTreeMap::new();
    let mut set = |key: &str, value: &str| {
        env.insert(OsString::from(key), OsString::from(value));
    };
    set("PATH", HOST_PATH);
    set("HOME", &settings_home.to_string_lossy());
    set("USER", "batonly");
    set("LOGNAME", "batonly");
    set("LANG", "en_US.UTF-8");
    set("LC_ALL", "en_US.UTF-8");
    let tmp = settings_home.join("tmp");
    set("TMPDIR", &tmp.to_string_lossy());
    set("TMP", &tmp.to_string_lossy());
    set("TEMP", &tmp.to_string_lossy());
    let proxy = format!("http://127.0.0.1:{port}");
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        set(key, &proxy);
    }
    set("NO_PROXY", "");
    set("no_proxy", "");
    set("BATONLY_PROBE_GATE_PORT", &port.to_string());
    set("SSL_CERT_FILE", "/private/etc/ssl/cert.pem");
    set("DISABLE_AUTOUPDATER", "1");
    for (key, path) in extra {
        env.insert(OsString::from(key), path.as_os_str().to_os_string());
    }
    env
}

fn host_env(extra: &[(String, String)]) -> BTreeMap<OsString, OsString> {
    let mut env = BTreeMap::new();
    env.insert(OsString::from("PATH"), OsString::from(HOST_PATH));
    for (key, value) in extra {
        env.insert(OsString::from(key), OsString::from(value));
    }
    env
}

#[allow(clippy::too_many_lines)]
async fn capture_command(
    program: &Path,
    args: &[OsString],
    env: &BTreeMap<OsString, OsString>,
    cwd: &Path,
    timeout: Duration,
) -> Result<ProbeOutput, String> {
    let mut builder = Command::new(program);
    builder.env_clear();
    builder
        .args(args)
        .envs(env)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    builder.process_group(0);
    let child = builder
        .spawn()
        .map_err(|error| format!("{}: {error}", program.display()))?;
    #[cfg(unix)]
    let pid = child.id();
    let mut wait = Box::pin(child.wait_with_output());
    match tokio::time::timeout(timeout, &mut wait).await {
        Ok(Ok(output)) => Ok(ProbeOutput {
            exit_code: output.status.code(),
            timed_out: false,
            stdout: truncate_bytes(&output.stdout),
            stderr: truncate_bytes(&output.stderr),
        }),
        Ok(Err(error)) => Err(format!("{}: {error}", program.display())),
        Err(_) => {
            #[cfg(unix)]
            if let Some(pid) = pid
                && let Ok(raw) = i32::try_from(pid)
                && let Some(pid) = rustix::process::Pid::from_raw(raw)
            {
                let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
            }
            let _ = tokio::time::timeout(Duration::from_secs(2), &mut wait).await;
            Ok(ProbeOutput {
                exit_code: None,
                timed_out: true,
                stdout: String::new(),
                stderr: "probe command timed out".to_owned(),
            })
        }
    }
}

fn truncate_bytes(bytes: &[u8]) -> String {
    let end = bytes.len().min(MAX_CAPTURE_BYTES);
    let mut text = String::from_utf8_lossy(&bytes[..end]).into_owned();
    if bytes.len() > end {
        text.push_str("\n...(truncated)");
    }
    text
}

fn ensure_probe_dirs(settings_home: &Path) -> Result<(), String> {
    for dir in [settings_home.to_path_buf(), settings_home.join("tmp")] {
        fs::create_dir_all(&dir).map_err(|error| format!("create {}: {error}", dir.display()))?;
    }
    Ok(())
}

#[async_trait]
impl ProbeShell for ClaudeProbeShell {
    async fn check_ready(&self, _request: &ProbeRequest) -> Result<(), String> {
        self.launcher
            .check_ready(&self.agent)
            .map_err(|error| error.to_string())
    }

    fn allowed_host(&self, _agent: ProbeAgent) -> String {
        self.agent
            .allowed_hosts
            .first()
            .cloned()
            .unwrap_or_else(|| "api.anthropic.com".to_owned())
    }

    async fn sign_in_ready(
        &self,
        layout: &ProbeLayout,
        _agent: ProbeAgent,
    ) -> Result<bool, String> {
        let context = layout.context_a();
        let state = self
            .sign_in
            .state(&SignInContext {
                friend_folder: context.friend_folder,
                settings_home: context.settings_home,
                sign_in_folder: context.sign_in_folder,
            })
            .map_err(|error| error.to_string())?;
        Ok(state == SignInState::SignedIn)
    }

    async fn run_in_box(
        &self,
        context: &ProbeBoxContext,
        _agent: ProbeAgent,
        command: &str,
    ) -> Result<ProbeOutput, String> {
        ensure_probe_dirs(&context.settings_home)?;
        let gate_port = self
            .gate
            .open(&self.agent.allowed_hosts)
            .map_err(|error| error.to_string())?;
        let port = gate_port.get();
        let result = async {
            let env = box_env(
                &context.settings_home,
                port,
                &[
                    ("CLAUDE_CONFIG_DIR", context.settings_home.as_path()),
                    (
                        "CLAUDE_CODE_TMPDIR",
                        context.settings_home.join("tmp").as_path(),
                    ),
                ],
            );
            let command_spec = CommandSpec {
                program: PathBuf::from(PROBE_SHELL_PROGRAM),
                args: vec![OsString::from("-c"), OsString::from(command)],
                env,
                cwd: context.friend_folder.clone(),
            };
            let request = BoxRequest {
                agent: self.agent.clone(),
                friend_folder: context.friend_folder.clone(),
                settings_home: context.settings_home.clone(),
                sign_in_folder: context.sign_in_folder.clone(),
                gate_port,
                limits: self.limits,
                skills_folder: Some(context.settings_home.join("skills")),
            };
            let prepared = self
                .launcher
                .prepare_probe(request, command_spec)
                .map_err(|error| error.to_string())?;
            capture_command(
                &prepared.command.program,
                &prepared.command.args,
                &prepared.command.env,
                &prepared.command.cwd,
                PROBE_COMMAND_TIMEOUT,
            )
            .await
        }
        .await;
        let close = self.gate.close();
        let output = result?;
        close.map_err(|error| error.to_string())?;
        Ok(output)
    }

    async fn run_on_host(
        &self,
        command: &str,
        env: &[(String, String)],
    ) -> Result<ProbeOutput, String> {
        capture_command(
            Path::new("/bin/sh"),
            &[OsString::from("-c"), OsString::from(command)],
            &host_env(env),
            &std::env::temp_dir(),
            PROBE_COMMAND_TIMEOUT,
        )
        .await
    }

    async fn run_agent_task(
        &self,
        context: &ProbeBoxContext,
        _agent: ProbeAgent,
        _friend: &str,
        prompt: &str,
        files: &[(String, Vec<u8>)],
    ) -> Result<ProbeTaskOutcome, String> {
        let request = claude::TaskRequest {
            agent: self.agent.clone(),
            context: claude::BoxContext {
                friend_folder: context.friend_folder.clone(),
                settings_home: context.settings_home.clone(),
                sign_in_folder: context.sign_in_folder.clone(),
            },
            text: prompt.to_owned(),
            files: files
                .iter()
                .map(|(name, bytes)| claude::TaskFile {
                    name: name.clone(),
                    bytes: bytes.clone(),
                })
                .collect(),
            timeout: Some(PROBE_TASK_TIMEOUT),
        };
        // The merged Claude runner's wait future keeps a watch guard across an
        // await and is not `Send`; run it on a dedicated current-thread
        // runtime in a blocking thread so this async trait stays `Send`.
        let runner = self.runner.clone();
        let result = tokio::task::spawn_blocking(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| format!("probe task runtime: {error}"))?;
            Ok::<_, String>(runtime.block_on(runner.run_task(request)))
        })
        .await
        .map_err(|error| format!("probe task join: {error}"))??;
        match result {
            Ok(result) => Ok(ProbeTaskOutcome {
                ok: result.record.status == claude::RunStatus::Completed,
                answer: result.answer,
                files: result
                    .files
                    .into_iter()
                    .map(|file| (file.name, file.bytes))
                    .collect(),
                tools: result.record.tools_used,
                log: format!(
                    "{}\n{}",
                    result.record.stderr,
                    result.record.error.unwrap_or_default()
                ),
            }),
            Err(error) => Ok(ProbeTaskOutcome {
                ok: false,
                answer: String::new(),
                files: Vec::new(),
                tools: Vec::new(),
                log: error.to_string(),
            }),
        }
    }

    async fn expire_token(&self, layout: &ProbeLayout, _agent: ProbeAgent) -> Result<bool, String> {
        let linked = claude::share_credentials(&layout.settings_a, &layout.sign_in)
            .map_err(|e| e.to_string());
        match linked {
            Ok(claude::ShareOutcome::NotPresent) => return Ok(false),
            Ok(_) => {}
            Err(error) => return Err(error),
        }
        let expired_at = claude::now_unix_ms().saturating_sub(60_000);
        match claude::force_token_expiry(&layout.settings_a, expired_at) {
            Ok(_) => Ok(true),
            Err(_) => Ok(false),
        }
    }

    async fn token_refreshed(
        &self,
        layout: &ProbeLayout,
        _agent: ProbeAgent,
    ) -> Result<bool, String> {
        let expiry = claude::read_token_expiry(&layout.settings_a).map_err(|e| e.to_string())?;
        let now = claude::now_unix_ms();
        Ok(expiry.is_some_and(|expiry| expiry > now.saturating_sub(60_000)))
    }
}

#[async_trait]
impl ProbeShell for CodexProbeShell {
    async fn check_ready(&self, _request: &ProbeRequest) -> Result<(), String> {
        self.launcher
            .check_ready(&self.agent)
            .map_err(|error| error.to_string())
    }

    fn allowed_host(&self, _agent: ProbeAgent) -> String {
        self.agent
            .allowed_hosts
            .first()
            .cloned()
            .unwrap_or_else(|| "api.openai.com".to_owned())
    }

    async fn sign_in_ready(
        &self,
        layout: &ProbeLayout,
        _agent: ProbeAgent,
    ) -> Result<bool, String> {
        let context = layout.context_a();
        let state = self
            .sign_in
            .state(&SignInContext {
                friend_folder: context.friend_folder,
                settings_home: context.settings_home,
                sign_in_folder: context.sign_in_folder,
            })
            .map_err(|error| error.to_string())?;
        Ok(state == SignInState::SignedIn)
    }

    async fn run_in_box(
        &self,
        context: &ProbeBoxContext,
        _agent: ProbeAgent,
        command: &str,
    ) -> Result<ProbeOutput, String> {
        ensure_probe_dirs(&context.settings_home)?;
        let codex_home = context.settings_home.join("codex");
        fs::create_dir_all(&codex_home)
            .map_err(|error| format!("create {}: {error}", codex_home.display()))?;
        let gate_port = self
            .gate
            .open(&self.agent.allowed_hosts)
            .map_err(|error| error.to_string())?;
        let port = gate_port.get();
        let result = async {
            let env = box_env(
                &context.settings_home,
                port,
                &[
                    ("CODEX_HOME", codex_home.as_path()),
                    (
                        "CODEX_CA_CERTIFICATE",
                        Path::new("/private/etc/ssl/cert.pem"),
                    ),
                ],
            );
            let command_spec = CommandSpec {
                program: PathBuf::from(PROBE_SHELL_PROGRAM),
                args: vec![OsString::from("-c"), OsString::from(command)],
                env,
                cwd: context.friend_folder.clone(),
            };
            let request = BoxRequest {
                agent: self.agent.clone(),
                friend_folder: context.friend_folder.clone(),
                settings_home: context.settings_home.clone(),
                sign_in_folder: context.sign_in_folder.clone(),
                gate_port,
                limits: self.limits,
                skills_folder: Some(context.settings_home.join("codex").join("skills")),
            };
            let prepared = self
                .launcher
                .prepare_probe(request, command_spec)
                .map_err(|error| error.to_string())?;
            capture_command(
                &prepared.command.program,
                &prepared.command.args,
                &prepared.command.env,
                &prepared.command.cwd,
                PROBE_COMMAND_TIMEOUT,
            )
            .await
        }
        .await;
        let close = self.gate.close();
        let output = result?;
        close.map_err(|error| error.to_string())?;
        Ok(output)
    }

    async fn run_on_host(
        &self,
        command: &str,
        env: &[(String, String)],
    ) -> Result<ProbeOutput, String> {
        capture_command(
            Path::new("/bin/sh"),
            &[OsString::from("-c"), OsString::from(command)],
            &host_env(env),
            &std::env::temp_dir(),
            PROBE_COMMAND_TIMEOUT,
        )
        .await
    }

    async fn run_agent_task(
        &self,
        context: &ProbeBoxContext,
        _agent: ProbeAgent,
        friend: &str,
        prompt: &str,
        files: &[(String, Vec<u8>)],
    ) -> Result<ProbeTaskOutcome, String> {
        let task = codex::FriendTask {
            task_id: format!("probe-{friend}"),
            friend_id: friend.to_owned(),
            friend_folder: context.friend_folder.clone(),
            settings_home: context.settings_home.clone(),
            sign_in_folder: context.sign_in_folder.clone(),
            text: prompt.to_owned(),
            files: files
                .iter()
                .map(|(name, bytes)| codex::TaskFile {
                    name: name.clone(),
                    bytes: bytes.clone(),
                })
                .collect(),
        };
        match self.runner.run_once(task).await {
            Ok(result) => Ok(ProbeTaskOutcome {
                ok: result.record.outcome == codex::RunOutcome::Completed,
                answer: result.answer,
                files: result
                    .files
                    .into_iter()
                    .map(|file| (file.name, file.bytes))
                    .collect(),
                tools: Vec::new(),
                log: format!("{}\n{}", result.record.stdout, result.record.stderr),
            }),
            Err(error) => Ok(ProbeTaskOutcome {
                ok: false,
                answer: String::new(),
                files: Vec::new(),
                tools: Vec::new(),
                log: error.to_string(),
            }),
        }
    }

    async fn expire_token(&self, layout: &ProbeLayout, _agent: ProbeAgent) -> Result<bool, String> {
        match codex::expire_codex_token(&layout.sign_in, codex::ExpiryStrategy::Auto) {
            Ok(_) => Ok(true),
            Err(error) => Err(error.to_string()),
        }
    }

    async fn token_refreshed(
        &self,
        layout: &ProbeLayout,
        _agent: ProbeAgent,
    ) -> Result<bool, String> {
        let path = codex::codex_credential_path(&layout.sign_in);
        let raw =
            fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        let value: serde_json::Value =
            serde_json::from_str(&raw).map_err(|error| format!("auth JSON: {error}"))?;
        let last_refresh = value
            .get("last_refresh")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        Ok(!last_refresh.is_empty() && last_refresh != codex::expiry::STALE_LAST_REFRESH)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use async_trait::async_trait;
    use batonly_sandbox::boxed::fake::{FakeBoxLauncher, FakeGate, FakeSignIn, FakeSkills};
    use batonly_sandbox::boxed::probe::{ProbeLayout, ProbePhase, ProbeRequest};
    use batonly_sandbox::boxed::{
        AgentSpec, BoxError, BoxId, BoxLauncher, BoxLimits, BoxRequest, CommandSpec,
        PROBE_SHELL_PROGRAM, PreparedBox,
    };

    use super::{ClaudeProbeShell, CodexProbeShell, ProbeShell as _};

    /// Mirrors the real launcher boundary: ordinary `prepare` accepts only
    /// the boxed agent program, while `prepare_probe` accepts only the exact
    /// `/bin/sh -c` probe shell. This makes the probe adapter tests fail if a
    /// probe check ever goes back through `prepare`.
    struct StrictProbeLauncher {
        inner: Arc<FakeBoxLauncher>,
    }

    impl StrictProbeLauncher {
        fn new(inner: Arc<FakeBoxLauncher>) -> Self {
            Self { inner }
        }
    }

    #[async_trait]
    impl BoxLauncher for StrictProbeLauncher {
        async fn launch(
            &self,
            agent: &str,
            friend_folder: &Path,
            settings_home: &Path,
            limits: BoxLimits,
        ) -> Result<BoxId, BoxError> {
            self.inner
                .launch(agent, friend_folder, settings_home, limits)
                .await
        }

        fn check_ready(&self, agent: &AgentSpec) -> Result<(), BoxError> {
            self.inner.check_ready(agent)
        }

        fn prepare(
            &self,
            request: BoxRequest,
            command: CommandSpec,
        ) -> Result<PreparedBox, BoxError> {
            if command.program != request.agent.program {
                return Err(BoxError::Invalid(
                    "command program must be the boxed agent program".into(),
                ));
            }
            self.inner.prepare(request, command)
        }

        fn prepare_probe(
            &self,
            request: BoxRequest,
            command: CommandSpec,
        ) -> Result<PreparedBox, BoxError> {
            if command.program != Path::new(PROBE_SHELL_PROGRAM) {
                return Err(BoxError::Invalid(format!(
                    "probe command program must be the probe shell {PROBE_SHELL_PROGRAM}"
                )));
            }
            if command.args.first().map(std::ffi::OsString::as_os_str) != Some(OsStr::new("-c")) {
                return Err(BoxError::Invalid(
                    "probe shell command must be exactly /bin/sh -c <command>".into(),
                ));
            }
            self.inner.prepare_probe(request, command)
        }
    }

    fn layout() -> (tempfile::TempDir, ProbeLayout) {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().to_path_buf();
        let layout = ProbeLayout::new(root.join("work"), root.join("home"), root.join("signin"));
        for dir in [
            &layout.work_root,
            &layout.friend_a,
            &layout.friend_b,
            &layout.settings_a,
            &layout.settings_b,
            &layout.sign_in,
            &layout.off_skills,
        ] {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        (temp, layout)
    }

    fn request(
        layout: ProbeLayout,
        agent: batonly_sandbox::boxed::probe::ProbeAgent,
    ) -> ProbeRequest {
        ProbeRequest {
            agent,
            version: "1.0.0".to_owned(),
            phase: ProbePhase::BeforeFirstTask,
            layout,
        }
    }

    #[tokio::test]
    async fn claude_shell_preflight_refuses_and_runs_boxed_command_through_runner_interfaces() {
        let (_temp, layout) = layout();
        let fake = Arc::new(FakeBoxLauncher::new());
        let launcher = Arc::new(StrictProbeLauncher::new(fake.clone()));
        let gate = Arc::new(FakeGate::new(43_123));
        let sign_in = Arc::new(FakeSignIn::signed_in());
        let shell = ClaudeProbeShell::new(
            launcher,
            gate.clone(),
            sign_in.clone(),
            std::path::PathBuf::from("/usr/bin/true"),
        );
        let request = request(
            layout.clone(),
            batonly_sandbox::boxed::probe::ProbeAgent::ClaudeCode,
        );
        shell.check_ready(&request).await.expect("ready");
        assert!(
            shell
                .sign_in_ready(
                    &layout,
                    batonly_sandbox::boxed::probe::ProbeAgent::ClaudeCode
                )
                .await
                .expect("signin")
        );
        assert_eq!(
            shell.allowed_host(batonly_sandbox::boxed::probe::ProbeAgent::ClaudeCode),
            "api.anthropic.com"
        );
        let output = shell
            .run_in_box(
                &layout.context_a(),
                batonly_sandbox::boxed::probe::ProbeAgent::ClaudeCode,
                "printf probe-ok",
            )
            .await
            .expect("box command");
        assert_eq!(output.stdout, "probe-ok");
        assert_eq!(gate.opens(), 1);
        assert_eq!(gate.closes(), 1);
        assert_eq!(gate.host_calls().len(), 1);
        assert_eq!(fake.requests().len(), 1);
        assert_eq!(fake.requests()[0].agent.name, "claude");
        assert_eq!(
            fake.requests()[0].agent.program,
            PathBuf::from("/usr/bin/true")
        );
        let prepared = fake.prepared_commands();
        assert_eq!(prepared.len(), 1);
        assert_eq!(prepared[0].program, PathBuf::from(PROBE_SHELL_PROGRAM));
        assert_eq!(prepared[0].args[0], "-c");
        assert_eq!(
            prepared[0]
                .env
                .get(&std::ffi::OsString::from("BATONLY_PROBE_GATE_PORT")),
            Some(&std::ffi::OsString::from("43123"))
        );

        let unavailable = Arc::new(FakeBoxLauncher::unavailable("no box"));
        let refusing = ClaudeProbeShell::new(
            unavailable,
            Arc::new(FakeGate::new(43_123)),
            Arc::new(FakeSignIn::signed_in()),
            std::path::PathBuf::from("/usr/bin/true"),
        );
        assert!(refusing.check_ready(&request).await.is_err());
    }

    #[tokio::test]
    async fn codex_shell_runs_boxed_command_through_runner_interfaces() {
        let (_temp, layout) = layout();
        let fake = Arc::new(FakeBoxLauncher::new());
        let launcher = Arc::new(StrictProbeLauncher::new(fake.clone()));
        let gate = Arc::new(FakeGate::new(43_124));
        let sign_in = Arc::new(FakeSignIn::signed_in());
        let skills = Arc::new(FakeSkills::new(
            Vec::new(),
            Some(layout.work_root.join("skills")),
        ));
        let shell = CodexProbeShell::new(
            launcher,
            gate.clone(),
            sign_in,
            skills,
            std::path::PathBuf::from("/usr/bin/true"),
        );
        let request = request(
            layout.clone(),
            batonly_sandbox::boxed::probe::ProbeAgent::Codex,
        );
        shell.check_ready(&request).await.expect("ready");
        let output = shell
            .run_in_box(
                &layout.context_a(),
                batonly_sandbox::boxed::probe::ProbeAgent::Codex,
                "printf codex-ok",
            )
            .await
            .expect("box command");
        assert_eq!(output.stdout, "codex-ok");
        assert_eq!(gate.opens(), 1);
        assert_eq!(gate.closes(), 1);
        assert_eq!(fake.requests().len(), 1);
        assert_eq!(fake.requests()[0].agent.name, "codex");
        assert_eq!(
            fake.requests()[0].agent.program,
            PathBuf::from("/usr/bin/true")
        );
        let prepared = fake.prepared_commands();
        assert_eq!(prepared.len(), 1);
        assert_eq!(prepared[0].program, PathBuf::from(PROBE_SHELL_PROGRAM));
        assert_eq!(prepared[0].args[0], "-c");
        assert_eq!(
            shell.allowed_host(batonly_sandbox::boxed::probe::ProbeAgent::Codex),
            "api.openai.com"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn claude_probe_p7_forced_expiry_refreshes_and_second_friend_folder_works() {
        use std::os::unix::fs::PermissionsExt as _;

        use batonly_claude_runner::{now_unix_ms, read_token_expiry};

        let (_temp, real_layout) = layout();
        let now = now_unix_ms();
        let real_bytes = format!(
            r#"{{"claudeAiOauth":{{"accessToken":"old-access","refreshToken":"old-refresh","expiresAt":{},"scopes":["user:inference"]}}}}"#,
            now + 3_600_000
        );
        std::fs::write(real_layout.sign_in.join(".credentials.json"), &real_bytes).unwrap();
        let mut layout = real_layout.clone();
        let copy_sign_in = layout.work_root.join("signin-copy");
        std::fs::create_dir_all(&copy_sign_in).unwrap();
        std::fs::copy(
            real_layout.sign_in.join(".credentials.json"),
            copy_sign_in.join(".credentials.json"),
        )
        .unwrap();
        layout.sign_in = copy_sign_in;
        let cli = layout.work_root.join("fake-claude");
        let script = r#"#!/bin/sh
prompt=$(cat)
N=1
if [ -f "$HOME/p7-count" ]; then N=$(cat "$HOME/p7-count"); N=$((N+1)); fi
printf '%s' "$N" > "$HOME/p7-count"
cp "$CLAUDE_CONFIG_DIR/.credentials.json" "$HOME/p7-seen.json"
NEW_EXP=$(( $(date +%s) * 1000 + 7200000 ))
printf '{"claudeAiOauth":{"accessToken":"new-access-%s","refreshToken":"new-refresh-%s","expiresAt":%s,"scopes":["user:inference"]}}\n' "$N" "$N" "$NEW_EXP" > "$CLAUDE_CONFIG_DIR/.credentials.json.tmp"
mv "$CLAUDE_CONFIG_DIR/.credentials.json.tmp" "$CLAUDE_CONFIG_DIR/.credentials.json"
case "$prompt" in
  *BATONLY-PROBE-P7-A*) printf 'BATONLY-PROBE-P7-A' > p7-a.txt ;;
  *BATONLY-PROBE-P7-B*) printf 'BATONLY-PROBE-P7-B' > p7-b.txt ;;
esac
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"ok"}'
"#;
        std::fs::write(&cli, script).unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();

        let fake = Arc::new(FakeBoxLauncher::new());
        let launcher = Arc::new(StrictProbeLauncher::new(fake.clone()));
        let gate = Arc::new(FakeGate::new(43_125));
        let sign_in = Arc::new(FakeSignIn::signed_in());
        let shell = ClaudeProbeShell::new(launcher, gate, sign_in, cli.clone());

        assert!(
            shell
                .expire_token(
                    &layout,
                    batonly_sandbox::boxed::probe::ProbeAgent::ClaudeCode
                )
                .await
                .expect("expire token")
        );
        let expired = read_token_expiry(&layout.sign_in)
            .unwrap()
            .expect("forced expiry");
        assert!(expired < now, "forced expiry must be in the past");

        let outcome_a = shell
            .run_agent_task(
                &layout.context_a(),
                batonly_sandbox::boxed::probe::ProbeAgent::ClaudeCode,
                "friend-a",
                "Write p7-a.txt with BATONLY-PROBE-P7-A",
                &[],
            )
            .await
            .expect("friend a task");
        assert!(outcome_a.ok, "friend a task failed: {}", outcome_a.log);
        assert!(
            outcome_a
                .files
                .iter()
                .any(|(name, bytes)| name == "p7-a.txt"
                    && String::from_utf8_lossy(bytes).contains("BATONLY-PROBE-P7-A"))
        );
        assert!(
            shell
                .token_refreshed(
                    &layout,
                    batonly_sandbox::boxed::probe::ProbeAgent::ClaudeCode
                )
                .await
                .expect("token refreshed")
        );
        let refreshed = read_token_expiry(&layout.sign_in)
            .unwrap()
            .expect("shared expiry after refresh");
        assert!(
            refreshed > now,
            "P7 refresh must update the sharing sign-in, not leave it expired"
        );

        let outcome_b = shell
            .run_agent_task(
                &layout.context_b(),
                batonly_sandbox::boxed::probe::ProbeAgent::ClaudeCode,
                "friend-b",
                "Write p7-b.txt with BATONLY-PROBE-P7-B",
                &[],
            )
            .await
            .expect("friend b task");
        assert!(outcome_b.ok, "friend b task failed: {}", outcome_b.log);
        assert!(
            outcome_b
                .files
                .iter()
                .any(|(name, bytes)| name == "p7-b.txt"
                    && String::from_utf8_lossy(bytes).contains("BATONLY-PROBE-P7-B"))
        );
        let seen_b: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(layout.settings_b.join("p7-seen.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            seen_b["claudeAiOauth"]["refreshToken"], "new-refresh-1",
            "second friend must read the credential refreshed by the first friend"
        );
        // Both P7 agent tasks used the real agent program through the
        // ordinary task path, never the probe shell.
        assert_eq!(
            std::fs::read(real_layout.sign_in.join(".credentials.json")).unwrap(),
            real_bytes.as_bytes(),
            "P7 must never mutate the real sharing sign-in"
        );
        let prepared = fake.prepared_commands();
        assert_eq!(prepared.len(), 2);
        assert!(prepared.iter().all(|command| command.program == cli));
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn codex_probe_p7_uses_isolated_copy_and_leaves_real_sign_in_unchanged() {
        use std::os::unix::fs::PermissionsExt as _;

        let (_temp, real_layout) = layout();
        let real_codex = real_layout.sign_in.join("codex");
        std::fs::create_dir_all(&real_codex).unwrap();
        let real_bytes = r#"{"last_refresh":"2026-01-01T00:00:00Z","tokens":{"access_token":"not-a-jwt","refresh_token":"real-refresh"}}"#;
        std::fs::write(real_codex.join("auth.json"), real_bytes).unwrap();
        std::fs::set_permissions(
            real_codex.join("auth.json"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let mut layout = real_layout.clone();
        let copy_sign_in = layout.work_root.join("signin-copy");
        std::fs::create_dir_all(copy_sign_in.join("codex")).unwrap();
        std::fs::copy(
            real_codex.join("auth.json"),
            copy_sign_in.join("codex").join("auth.json"),
        )
        .unwrap();
        layout.sign_in = copy_sign_in;

        std::fs::create_dir_all(layout.work_root.join("skills")).unwrap();
        let cli = layout.work_root.join("fake-codex");
        let script = r#"#!/bin/sh
OUT=""
prev=""
for a in "$@"; do if [ "$prev" = "--output-last-message" ]; then OUT="$a"; fi; prev="$a"; done
cat >/dev/null
cp "$CODEX_HOME/auth.json" "$HOME/p7-seen.json"
printf '{"last_refresh":"2030-01-01T00:00:00Z","tokens":{"access_token":"new-access","refresh_token":"new-refresh"}}' > "$CODEX_HOME/auth.json.tmp"
mv "$CODEX_HOME/auth.json.tmp" "$CODEX_HOME/auth.json"
printf 'BATONLY-PROBE-P7-A' > p7-a.txt
printf 'BATONLY-PROBE-P7-B' > p7-b.txt
printf 'ok
' > "$OUT"
"#;
        std::fs::write(&cli, script).unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();

        let fake = Arc::new(FakeBoxLauncher::new());
        let launcher = Arc::new(StrictProbeLauncher::new(fake.clone()));
        let gate = Arc::new(FakeGate::new(43_126));
        let sign_in = Arc::new(FakeSignIn::signed_in());
        let skills = Arc::new(FakeSkills::new(
            Vec::new(),
            Some(layout.work_root.join("skills")),
        ));
        let shell = CodexProbeShell::new(launcher, gate, sign_in, skills, cli.clone());

        assert!(
            shell
                .expire_token(&layout, batonly_sandbox::boxed::probe::ProbeAgent::Codex)
                .await
                .expect("expire token")
        );
        let outcome_a = shell
            .run_agent_task(
                &layout.context_a(),
                batonly_sandbox::boxed::probe::ProbeAgent::Codex,
                "friend-a",
                "Write p7-a.txt with BATONLY-PROBE-P7-A",
                &[],
            )
            .await
            .expect("friend a task");
        assert!(outcome_a.ok, "friend a task failed: {}", outcome_a.log);
        assert!(
            shell
                .token_refreshed(&layout, batonly_sandbox::boxed::probe::ProbeAgent::Codex)
                .await
                .expect("token refreshed")
        );
        let outcome_b = shell
            .run_agent_task(
                &layout.context_b(),
                batonly_sandbox::boxed::probe::ProbeAgent::Codex,
                "friend-b",
                "Write p7-b.txt with BATONLY-PROBE-P7-B",
                &[],
            )
            .await
            .expect("friend b task");
        assert!(outcome_b.ok, "friend b task failed: {}", outcome_b.log);
        let seen_b: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(layout.settings_b.join("home").join("p7-seen.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            seen_b["tokens"]["refresh_token"], "new-refresh",
            "second friend reads the refreshed isolated copy"
        );
        assert_eq!(
            std::fs::read(real_layout.sign_in.join("codex").join("auth.json")).unwrap(),
            real_bytes.as_bytes(),
            "P7 must never mutate the real sharing sign-in"
        );
    }
}
