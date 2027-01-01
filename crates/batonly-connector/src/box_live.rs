//! Live box wiring: concrete real box adapters, the product probe gate hook
//! and probe-gated live task runners.
//!
//! This module is the small server-side seam between the daemon's live box
//! task path and the shared box interfaces. It supplies:
//!
//! - concrete real adapters: the macOS `sandbox-exec` launcher dispatcher
//!   ([`LiveBoxLauncher`], or [`NoRealBoxLauncher`] on other builds), the
//!   loopback [`LocalGate`], the sharing [`BoxSignIn`] manager and the
//!   switched-on [`AgentSkills`] store, built from one [`BoxLiveConfig`];
//! - the connector probe shell adapters and the durable [`ProbeGate`] hook
//!   ([`BoxProbes`]) that runs the pre-first-task probe and the post-update
//!   re-check, failing closed on any failure, missing report or missing box;
//! - probe-gated live runners ([`ProbeGatedAgentRunner`] over the shared box
//!   [`TaskRunner`] and [`ProbeGatedTaskRunner`] over the daemon task-run
//!   [`DaemonTaskRunner`]) that run the probe before the task starts, with an
//!   explicit post-update entry ([`ProbeGatedTaskRunner::after_agent_update`])
//!   that blocks the next task when the re-check fails.
//!
//! No caller can skip the gate: the inner runner is private to the wrapper,
//! the probe gate is server-side, and a build without a real box uses
//! [`NoRealBoxLauncher`], whose `check_ready` refuses so the probe blocks
//! before any task runs.

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use batonly_box_signin::{
    BoxSignIn, BoxSignInConfig, BoxedUpstream, FileSignInProvider, SharingSignInHome,
    SignInProvider, SystemClock,
};
use batonly_claude_runner::ClaudeRunner;
use batonly_codex_runner::CodexRunner;
use batonly_network_gate::LocalGate;
use batonly_sandbox::boxed::probe::{
    ProbeAgent, ProbeBlocked, ProbeGate, ProbeGateConfig, ProbeReport, TrialProbeRunner,
};
use batonly_sandbox::boxed::{
    AgentSpec, BoxError, BoxLauncher, BoxLimits, BoxRequest, CommandSpec, NetworkGate,
    NoRealBoxLauncher, PreparedBox, SignIn, Skills, TaskControl, TaskFile, TaskResult,
    TaskRunRequest, TaskRunner, resolve_box_path,
};

use crate::box_probe::{ClaudeProbeShell, CodexProbeShell};
use crate::box_skills::{AgentHome, AgentKind, AgentSkills, BoxSkills};
use crate::daemon::box_task_run::{
    RunRequest, RunnerExit, TaskError, TaskRequest, TaskRunner as DaemonTaskRunner,
};
use crate::daemon::box_tasks::BoxTaskProbeGate;

/// Folder under the connector data folder holding the sharing-only sign-in
/// folders.
pub const SHARING_ROOT_DIR: &str = "sharing";
/// Folder under the connector data folder holding probe reports and scratch
/// workspaces.
pub const PROBE_DIR: &str = "box-probes";
/// Folder under the connector data folder holding box sessions.
pub const SESSION_DIR: &str = "box-sessions";
/// Folder under the connector data folder holding the skills switches and
/// switched-on copies.
pub const SKILLS_DIR: &str = "box-skills";

/// Agent folder names under the box sessions root: both supported boxed
/// agents.
const SESSION_AGENT_DIRS: [&str; 2] = ["claude-code", "codex"];

/// Remove every per-friend, per-task settings folder the boxed agents kept
/// under `<box_root>/box-sessions/<agent>/<friend_id>/`, for both supported
/// agents. Other friends and owner-level folders are never touched; an
/// unsafe friend id or a symlinked path fails closed.
///
/// # Errors
///
/// The friend id is unsafe, a path is a symlink or not a folder, or removing
/// a friend's folder fails.
pub(crate) fn erase_friend_box_sessions(box_root: &Path, friend_id: &str) -> Result<(), String> {
    if friend_id.is_empty()
        || friend_id.len() > 128
        || friend_id == "."
        || friend_id == ".."
        || friend_id.ends_with('.')
        || !friend_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err("the friend id is not a safe folder name".to_owned());
    }
    let sessions = box_root.join(SESSION_DIR);
    match fs::symlink_metadata(&sessions) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("the box sessions folder could not be read: {err}")),
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return Err("the box sessions folder is not a plain folder".to_owned());
        }
        Ok(_) => {}
    }
    for agent in SESSION_AGENT_DIRS {
        let agent_dir = sessions.join(agent);
        match fs::symlink_metadata(&agent_dir) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(format!(
                    "the box session agent folder could not be read: {err}"
                ));
            }
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err("a box session agent folder is not a plain folder".to_owned());
            }
            Ok(_) => {}
        }
        let friend_dir = agent_dir.join(friend_id);
        match fs::symlink_metadata(&friend_dir) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!(
                    "the friend's box session folder could not be read: {err}"
                ));
            }
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err("the friend's box session path is not a plain folder".to_owned());
            }
            Ok(_) => match fs::remove_dir_all(&friend_dir) {
                Ok(()) => {}
                // Another erase of the same friend (the immediate one and
                // the expiry pass can both run) already removed it: the
                // sessions are gone, so this is done.
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(format!(
                        "the friend's box session folder could not be removed: {err}"
                    ));
                }
            },
        }
    }
    Ok(())
}

/// Why the live box wiring could not be built.
#[derive(Debug, thiserror::Error)]
pub enum BoxLiveError {
    /// A configured path or id is unsafe.
    #[error("invalid box configuration: {0}")]
    Invalid(String),
    /// The signing-in folder setup failed.
    #[error("box sign-in setup failed: {0}")]
    SignIn(#[from] batonly_box_signin::SignInError),
    /// A box adapter operation failed.
    #[error("box adapter failed: {0}")]
    Box(#[from] BoxError),
}

/// What a caller may ask the product probe entry to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeTrigger {
    /// Preflight before the first task for an agent version.
    BeforeFirstTask,
    /// Re-check after the agent program was updated.
    AfterUpdate,
    /// Explicit manual re-check.
    Recheck,
}

/// Paths and installed programs the live box adapters need.
#[derive(Debug, Clone)]
pub struct BoxLiveConfig {
    /// The owner's real home folder the box must deny.
    pub real_home: PathBuf,
    /// The connector data folder (sharing, probes, sessions and skills live
    /// under it).
    pub data_dir: PathBuf,
    /// The sharing sign-in friend id to open.
    pub friend_id: String,
    /// Installed Claude Code program, when found.
    pub claude_program: Option<PathBuf>,
    /// Installed Codex program, when found.
    pub codex_program: Option<PathBuf>,
    /// Claude Code's owner settings home (defaults to `<real_home>/.claude`).
    pub claude_home: Option<PathBuf>,
    /// Codex's owner settings home (defaults to `<real_home>/.codex`).
    pub codex_home: Option<PathBuf>,
    /// Exact own shipped binary used for the hidden network-probe helper.
    /// `None` resolves this process's own executable (the bundled `batonly`
    /// or `batonly-connector` program); tests can point it at the built
    /// binary explicitly.
    pub probe_helper_program: Option<PathBuf>,
}

impl BoxLiveConfig {
    fn validate(&self) -> Result<(), BoxLiveError> {
        if !self.real_home.is_absolute() || self.real_home == Path::new("/") {
            return Err(BoxLiveError::Invalid(
                "real_home must be an absolute non-root path".to_owned(),
            ));
        }
        if !self.data_dir.is_absolute() {
            return Err(BoxLiveError::Invalid(
                "data_dir must be an absolute path".to_owned(),
            ));
        }
        if self.friend_id.is_empty()
            || self.friend_id.len() > 64
            || !self
                .friend_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(BoxLiveError::Invalid(
                "friend_id is not a safe folder name".to_owned(),
            ));
        }
        Ok(())
    }
}

/// A launcher adapter that routes each agent to its own real launcher.
///
/// The Claude Code and Codex launchers have their own profile template, so
/// the live backend builds one launcher per agent and this dispatcher picks
/// the right one by agent name. On builds without a real box both are
/// [`NoRealBoxLauncher`], so every task and probe fails closed.
#[derive(Clone)]
pub struct LiveBoxLauncher {
    claude: Arc<dyn BoxLauncher>,
    codex: Arc<dyn BoxLauncher>,
}

impl LiveBoxLauncher {
    /// Builds the dispatcher from one launcher per agent.
    #[must_use]
    pub fn new(claude: Arc<dyn BoxLauncher>, codex: Arc<dyn BoxLauncher>) -> Self {
        Self { claude, codex }
    }

    fn pick(&self, agent: &str) -> Result<Arc<dyn BoxLauncher>, BoxError> {
        match agent {
            "claude" | "claude-code" => Ok(Arc::clone(&self.claude)),
            "codex" => Ok(Arc::clone(&self.codex)),
            other => Err(BoxError::Invalid(format!("unknown boxed agent: {other}"))),
        }
    }
}

#[async_trait]
impl BoxLauncher for LiveBoxLauncher {
    async fn launch(
        &self,
        agent: &str,
        friend_folder: &Path,
        settings_home: &Path,
        limits: BoxLimits,
    ) -> Result<batonly_sandbox::boxed::BoxId, BoxError> {
        let launcher = self.pick(agent)?;
        launcher
            .launch(agent, friend_folder, settings_home, limits)
            .await
    }

    fn check_ready(&self, agent: &AgentSpec) -> Result<(), BoxError> {
        self.pick(&agent.name)?.check_ready(agent)
    }

    fn prepare(&self, request: BoxRequest, command: CommandSpec) -> Result<PreparedBox, BoxError> {
        let launcher = self.pick(&request.agent.name)?;
        launcher.prepare(request, command)
    }

    fn prepare_probe(
        &self,
        request: BoxRequest,
        command: CommandSpec,
    ) -> Result<PreparedBox, BoxError> {
        let launcher = self.pick(&request.agent.name)?;
        launcher.prepare_probe(request, command)
    }
}

/// The probe gate entry for both agents: pre-first-task and post-update.
#[derive(Clone)]
pub struct BoxProbes {
    claude: ProbeGate,
    codex: ProbeGate,
}

impl BoxProbes {
    /// Wraps the two per-agent durable probe gates.
    #[must_use]
    pub fn new(claude: ProbeGate, codex: ProbeGate) -> Self {
        Self { claude, codex }
    }

    /// The durable gate for `agent`.
    #[must_use]
    pub fn gate(&self, agent: ProbeAgent) -> &ProbeGate {
        match agent {
            ProbeAgent::ClaudeCode => &self.claude,
            ProbeAgent::Codex => &self.codex,
        }
    }

    /// Runs the product probe entry for `agent` at `version`.
    ///
    /// # Errors
    ///
    /// [`ProbeBlocked`] whenever the probe fails, is not checked, is missing
    /// or the box/store is unavailable. Callers must not start the task.
    pub async fn run_product_probe(
        &self,
        agent: ProbeAgent,
        version: &str,
        trigger: ProbeTrigger,
    ) -> Result<ProbeReport, ProbeBlocked> {
        match trigger {
            ProbeTrigger::BeforeFirstTask => {
                self.gate(agent).before_first_task(agent, version).await
            }
            ProbeTrigger::AfterUpdate => self.gate(agent).after_update(agent, version).await,
            ProbeTrigger::Recheck => self.gate(agent).recheck(agent, version).await,
        }
    }

    /// Pre-first-task gate entry: checks before a task starts.
    /// starts.
    ///
    /// # Errors
    ///
    /// [`ProbeBlocked`] when sharing is not allowed.
    pub async fn before_task(
        &self,
        agent: ProbeAgent,
        version: &str,
    ) -> Result<ProbeReport, ProbeBlocked> {
        self.run_product_probe(agent, version, ProbeTrigger::BeforeFirstTask)
            .await
    }

    /// Re-checks after an agent update, removing the old verdict first.
    ///
    /// # Errors
    ///
    /// [`ProbeBlocked`] when the new version does not pass.
    pub async fn after_agent_update(
        &self,
        agent: ProbeAgent,
        version: &str,
    ) -> Result<ProbeReport, ProbeBlocked> {
        self.run_product_probe(agent, version, ProbeTrigger::AfterUpdate)
            .await
    }

    /// Whether sharing is currently allowed for `agent` at `version`.
    #[must_use]
    pub fn sharing_allowed(&self, agent: ProbeAgent, version: &str) -> bool {
        self.gate(agent).sharing_allowed(agent, version)
    }

    /// The currently stored report for `agent`, if readable.
    #[must_use]
    pub fn current_report(&self, agent: ProbeAgent) -> Option<ProbeReport> {
        self.gate(agent).current_report(agent)
    }
}

/// The product probe gate adapter the live daemon tasks attach as
/// [`BoxTaskProbeGate`].
///
/// The daemon's before-task hook and agent-update hook both go through the
/// durable probe gate for the configured agent. The installed version is
/// either fixed in the adapter or read from a caller-supplied resolver at
/// every call, so an update is re-probed for the new version.
#[derive(Clone)]
pub struct ProductProbeGate {
    probes: Arc<BoxProbes>,
    agent: ProbeAgent,
    version: VersionSource,
}

#[derive(Clone)]
enum VersionSource {
    Fixed(String),
    Read(Arc<dyn Fn() -> Result<String, String> + Send + Sync>),
}

impl VersionSource {
    fn read(&self) -> Result<String, String> {
        match self {
            Self::Fixed(version) => Ok(version.clone()),
            Self::Read(read) => read().and_then(|version| {
                if version.trim().is_empty() {
                    Err("installed agent version is empty".to_owned())
                } else {
                    Ok(version)
                }
            }),
        }
    }
}

impl ProductProbeGate {
    /// Builds the gate for one agent at a fixed version.
    #[must_use]
    pub fn new(probes: Arc<BoxProbes>, agent: ProbeAgent, version: impl Into<String>) -> Self {
        Self {
            probes,
            agent,
            version: VersionSource::Fixed(version.into()),
        }
    }

    /// Builds the gate for one agent whose installed version is read on each
    /// call (for example from the installed-agent finder).
    #[must_use]
    pub fn with_version_reader(
        probes: Arc<BoxProbes>,
        agent: ProbeAgent,
        read: Arc<dyn Fn() -> Result<String, String> + Send + Sync>,
    ) -> Self {
        Self {
            probes,
            agent,
            version: VersionSource::Read(read),
        }
    }

    /// The agent this gate probes.
    #[must_use]
    pub fn agent(&self) -> ProbeAgent {
        self.agent
    }

    fn current_version(&self) -> Result<String, String> {
        self.version.read()
    }
}

#[async_trait]
impl BoxTaskProbeGate for ProductProbeGate {
    async fn before_task(&self, _request: &TaskRequest) -> Result<(), String> {
        let version = self.current_version()?;
        self.probes
            .before_task(self.agent, &version)
            .await
            .map(|_| ())
            .map_err(|blocked| blocked.to_string())
    }

    async fn agent_updated(&self) -> Result<(), String> {
        let version = self.current_version()?;
        self.probes
            .after_agent_update(self.agent, &version)
            .await
            .map(|_| ())
            .map_err(|blocked| blocked.to_string())
    }
}

/// The dual-agent live probe gate attached to the daemon's box task path.
struct BothProductProbeGate {
    probes: Arc<BoxProbes>,
    claude: Option<VersionSource>,
    codex: Option<VersionSource>,
    app_dir: PathBuf,
}

impl BothProductProbeGate {
    fn source(&self, agent: ProbeAgent) -> Option<&VersionSource> {
        match agent {
            ProbeAgent::ClaudeCode => self.claude.as_ref(),
            ProbeAgent::Codex => self.codex.as_ref(),
        }
    }

    fn pick_agent(&self, explicit: Option<&str>) -> Result<ProbeAgent, String> {
        let agent = match explicit {
            Some(value) => parse_agent_name(value)?,
            None => setup_agent(&self.app_dir).unwrap_or({
                if self.claude.is_some() {
                    ProbeAgent::ClaudeCode
                } else if self.codex.is_some() {
                    ProbeAgent::Codex
                } else {
                    return Err("no installed box agent is available".to_owned());
                }
            }),
        };
        if self.source(agent).is_none() {
            return Err(format!("the {} program was not found", agent.id()));
        }
        Ok(agent)
    }

    fn version(&self, agent: ProbeAgent) -> Result<String, String> {
        let source = self
            .source(agent)
            .ok_or_else(|| format!("the {} program was not found", agent.id()))?;
        source.read()
    }

    async fn recheck(&self, agent: ProbeAgent) -> Result<(), String> {
        let version = self.version(agent)?;
        self.probes
            .after_agent_update(agent, &version)
            .await
            .map(|_| ())
            .map_err(|blocked| blocked.to_string())
    }
}

#[async_trait]
impl BoxTaskProbeGate for BothProductProbeGate {
    async fn before_task(&self, request: &TaskRequest) -> Result<(), String> {
        let agent = self.pick_agent(request.agent.as_deref())?;
        let version = self.version(agent)?;
        self.probes
            .before_task(agent, &version)
            .await
            .map(|_| ())
            .map_err(|blocked| blocked.to_string())
    }

    async fn agent_updated(&self) -> Result<(), String> {
        let mut ran = false;
        let mut first_error = None;
        for agent in [ProbeAgent::ClaudeCode, ProbeAgent::Codex] {
            if self.source(agent).is_none() {
                continue;
            }
            ran = true;
            if let Err(error) = self.recheck(agent).await
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        if !ran {
            return Err("no installed box agent is available".to_owned());
        }
        first_error.map_or(Ok(()), Err)
    }
}

fn parse_agent_name(value: &str) -> Result<ProbeAgent, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-code" | "claude_code" => Ok(ProbeAgent::ClaudeCode),
        "codex" => Ok(ProbeAgent::Codex),
        other => Err(format!("unknown box agent {other:?}")),
    }
}

fn setup_agent(app_dir: &Path) -> Option<ProbeAgent> {
    let raw = fs::read_to_string(app_dir.join("box-setup.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    if value.get("completed").and_then(serde_json::Value::as_bool) != Some(true) {
        return None;
    }
    parse_agent_name(value.get("agent").and_then(serde_json::Value::as_str)?).ok()
}

/// The live daemon task runner over both real box runners.
struct LiveDaemonRunner {
    claude: Arc<dyn TaskRunner>,
    codex: Arc<dyn TaskRunner>,
    claude_program: Option<PathBuf>,
    codex_program: Option<PathBuf>,
    claude_sign_in: PathBuf,
    codex_sign_in: PathBuf,
    app_dir: PathBuf,
    controls: Mutex<HashMap<(String, String), TaskControl>>,
}

impl LiveDaemonRunner {
    fn select_agent(&self, explicit: Option<&str>) -> Result<ProbeAgent, TaskError> {
        let agent = match explicit {
            Some(value) => parse_agent_name(value).map_err(TaskError::Runner)?,
            None => setup_agent(&self.app_dir).unwrap_or({
                if self.claude_program.is_some() {
                    ProbeAgent::ClaudeCode
                } else if self.codex_program.is_some() {
                    ProbeAgent::Codex
                } else {
                    return Err(TaskError::Runner(
                        "no installed box agent is available".to_owned(),
                    ));
                }
            }),
        };
        let program = match agent {
            ProbeAgent::ClaudeCode => &self.claude_program,
            ProbeAgent::Codex => &self.codex_program,
        };
        if program.is_none() {
            return Err(TaskError::Runner(format!(
                "the {} program was not found",
                agent.id()
            )));
        }
        Ok(agent)
    }

    fn runner_for(&self, agent: ProbeAgent) -> Arc<dyn TaskRunner> {
        match agent {
            ProbeAgent::ClaudeCode => Arc::clone(&self.claude),
            ProbeAgent::Codex => Arc::clone(&self.codex),
        }
    }

    fn program_for(&self, agent: ProbeAgent) -> PathBuf {
        match agent {
            ProbeAgent::ClaudeCode => self.claude_program.clone(),
            ProbeAgent::Codex => self.codex_program.clone(),
        }
        .unwrap_or_else(|| PathBuf::from("/nonexistent/agent"))
    }

    fn sign_in_for(&self, agent: ProbeAgent) -> PathBuf {
        match agent {
            ProbeAgent::ClaudeCode => self.claude_sign_in.clone(),
            ProbeAgent::Codex => self.codex_sign_in.clone(),
        }
    }

    fn task_dirs(
        &self,
        agent: ProbeAgent,
        request: &RunRequest,
    ) -> Result<(PathBuf, PathBuf), TaskError> {
        task_dirs_at(&self.app_dir, agent, &request.friend_id, &request.task_id)
    }
}

/// The per-friend, per-task root under the canonical box sessions tree:
/// `<box_root>/box-sessions/<agent>/<friend>/<task>`. Its `settings` folder
/// is the task's settings home and its sibling `sessions` folder is the
/// launcher's private session root, so the two never overlap and `erase_friend`
/// removes both with the friend folder.
fn task_dirs_at(
    app_dir: &Path,
    agent: ProbeAgent,
    friend_id: &str,
    task_id: &str,
) -> Result<(PathBuf, PathBuf), TaskError> {
    let root = app_dir
        .join(SESSION_DIR)
        .join(agent.id())
        .join(friend_id)
        .join(task_id);
    fs::create_dir_all(&root)?;
    project_private_dir(&root)?;
    let settings = root.join("settings");
    fs::create_dir_all(&settings)?;
    project_private_dir(&settings)?;
    Ok((root, settings))
}

#[cfg(unix)]
fn project_private_dir(dir: &Path) -> Result<(), TaskError> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)] // fallible signature beside the unix implementation
fn project_private_dir(_dir: &Path) -> Result<(), TaskError> {
    Ok(())
}

#[async_trait]
impl DaemonTaskRunner for LiveDaemonRunner {
    async fn wait(&self, request: RunRequest) -> Result<RunnerExit, TaskError> {
        let agent = self.select_agent(request.agent.as_deref())?;
        let program = self.program_for(agent);
        let (_task_root, settings_home) = self.task_dirs(agent, &request)?;
        let files = read_input_files(&request.input_dir)?;
        let spec = match agent {
            ProbeAgent::ClaudeCode => AgentSpec::claude(program),
            ProbeAgent::Codex => AgentSpec::codex(program),
        };
        let control = TaskControl::new();
        let key = (request.friend_id.clone(), request.task_id.clone());
        self.controls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.clone(), control.clone());
        let run = TaskRunRequest {
            id: request.task_id.clone(),
            agent: spec,
            context: batonly_sandbox::boxed::SignInContext {
                friend_folder: request.workspace.clone(),
                settings_home,
                sign_in_folder: self.sign_in_for(agent),
            },
            text: request.text.clone(),
            files,
            timeout: None,
        };
        let runner = self.runner_for(agent);
        let result = runner.run_task(run, control).await;
        self.controls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&key);
        let result = result.map_err(|error| {
            let message = error.to_string();
            if is_sign_in_required_error(&message) {
                TaskError::SignInRequired
            } else {
                TaskError::Runner(message)
            }
        })?;
        write_results(&request.output_dir, &result.files, &result.answer)?;
        Ok(RunnerExit { code: 0 })
    }

    async fn terminate_group(&self, request: &RunRequest, force: bool) -> Result<(), TaskError> {
        let key = (request.friend_id.clone(), request.task_id.clone());
        let control = self
            .controls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .cloned();
        if let Some(control) = control {
            if force {
                control.cancel();
            } else {
                control.stop();
            }
        }
        Ok(())
    }
}

/// Whether a boxed runner error means the owner's sign-in is missing,
/// empty or unusable, so the owner sees a sign-in-needed state instead of a
/// generic failure.
fn is_sign_in_required_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("sign-in required") || lower.contains("sign-in is required")
}

fn read_input_files(input_dir: &Path) -> Result<Vec<TaskFile>, TaskError> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<TaskFile>) -> Result<(), TaskError> {
        let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                return Err(TaskError::UnsafePath(
                    "an attachment is a symbolic link".to_owned(),
                ));
            }
            if meta.is_dir() {
                walk(root, &path, out)?;
            } else if meta.is_file() {
                let rel = path.strip_prefix(root).map_err(|_| {
                    TaskError::UnsafePath("attachment left input folder".to_owned())
                })?;
                let mut name = String::new();
                for component in rel.components() {
                    let Component::Normal(part) = component else {
                        return Err(TaskError::UnsafePath("unsafe attachment path".to_owned()));
                    };
                    let part = part.to_str().ok_or_else(|| {
                        TaskError::UnsafePath("attachment name is not UTF-8".to_owned())
                    })?;
                    if !name.is_empty() {
                        name.push('/');
                    }
                    name.push_str(part);
                }
                out.push(TaskFile::new(name, fs::read(&path)?));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    if !input_dir.exists() {
        return Ok(out);
    }
    walk(input_dir, input_dir, &mut out)?;
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

fn write_results(output_dir: &Path, files: &[TaskFile], answer: &str) -> Result<(), TaskError> {
    fs::create_dir_all(output_dir)?;
    let mut names = std::collections::BTreeSet::new();
    for file in files {
        let rel = safe_relative(&file.path)?;
        if !names.insert(rel.clone()) {
            continue;
        }
        let dest = output_dir.join(&rel);
        if !dest.starts_with(output_dir) {
            return Err(TaskError::UnsafePath(
                "result left output folder".to_owned(),
            ));
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&dest, &file.bytes)?;
    }
    if !answer.trim().is_empty() && !names.contains(Path::new("answer.md")) {
        fs::write(output_dir.join("answer.md"), answer.as_bytes())?;
    }
    Ok(())
}

fn safe_relative(name: &str) -> Result<PathBuf, TaskError> {
    if name.is_empty() || name.starts_with('/') || name.contains('\\') || name.contains('\0') {
        return Err(TaskError::UnsafePath("unsafe result name".to_owned()));
    }
    let mut out = PathBuf::new();
    for component in Path::new(name).components() {
        match component {
            Component::Normal(part) if !part.is_empty() && part != "." && part != ".." => {
                out.push(part);
            }
            _ => return Err(TaskError::UnsafePath("unsafe result name".to_owned())),
        }
    }
    if out.as_os_str().is_empty() {
        return Err(TaskError::UnsafePath("empty result name".to_owned()));
    }
    Ok(out)
}

/// Probe-gated runner over the shared box [`TaskRunner`].
///
/// Every task run first asks the server-side probe gate for the current agent
/// version; a blocked probe returns an error before the inner runner is
/// called. Calling [`Self::after_agent_update`] clears the old verdict and
/// stores the post-update re-check before the next task can run.
#[derive(Clone)]
pub struct ProbeGatedAgentRunner {
    probes: Arc<BoxProbes>,
    inner: Arc<dyn TaskRunner>,
    agent: ProbeAgent,
    version: Arc<Mutex<String>>,
}

impl ProbeGatedAgentRunner {
    /// Wraps `inner` with the probe gate for `agent` at `version`.
    #[must_use]
    pub fn new(
        probes: Arc<BoxProbes>,
        inner: Arc<dyn TaskRunner>,
        agent: ProbeAgent,
        version: impl Into<String>,
    ) -> Self {
        Self {
            probes,
            inner,
            agent,
            version: Arc::new(Mutex::new(version.into())),
        }
    }

    /// The current agent version the gate checks.
    #[must_use]
    pub fn version(&self) -> String {
        self.version
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Re-checks the agent after an update; the new version is used for all
    /// following tasks even when the re-check blocks.
    ///
    /// # Errors
    ///
    /// [`ProbeBlocked`] when the post-update probe does not pass.
    pub async fn after_agent_update(&self, version: &str) -> Result<ProbeReport, ProbeBlocked> {
        {
            let mut current = self.version.lock().unwrap_or_else(PoisonError::into_inner);
            version.clone_into(&mut current);
        }
        self.probes.after_agent_update(self.agent, version).await
    }

    async fn gate(&self) -> Result<(), BoxError> {
        let version = self.version();
        self.probes
            .before_task(self.agent, &version)
            .await
            .map_err(|blocked| {
                BoxError::Task(format!(
                    "probe blocked ({}): {}",
                    blocked.code(),
                    blocked.message
                ))
            })?;
        Ok(())
    }
}

#[async_trait]
impl TaskRunner for ProbeGatedAgentRunner {
    async fn run(&self, text: &str, files: &[TaskFile]) -> Result<TaskResult, BoxError> {
        self.gate().await?;
        self.inner.run(text, files).await
    }

    async fn run_task(
        &self,
        request: TaskRunRequest,
        control: TaskControl,
    ) -> Result<TaskResult, BoxError> {
        self.gate().await?;
        self.inner.run_task(request, control).await
    }
}

/// Probe-gated runner over the daemon's live task-run `TaskRunner` seam.
///
/// Wrapping the daemon runner with this type makes every live task run the
/// pre-task probe before the inner runner is started. The inner runner
/// receives no call when the probe blocks.
#[derive(Clone)]
pub struct ProbeGatedTaskRunner {
    probes: Arc<BoxProbes>,
    inner: Arc<dyn DaemonTaskRunner>,
    agent: ProbeAgent,
    version: Arc<Mutex<String>>,
}

impl ProbeGatedTaskRunner {
    /// Wraps the daemon runner with the probe gate for `agent` at `version`.
    #[must_use]
    pub fn new(
        probes: Arc<BoxProbes>,
        inner: Arc<dyn DaemonTaskRunner>,
        agent: ProbeAgent,
        version: impl Into<String>,
    ) -> Self {
        Self {
            probes,
            inner,
            agent,
            version: Arc::new(Mutex::new(version.into())),
        }
    }

    /// The current agent version the gate checks.
    #[must_use]
    pub fn version(&self) -> String {
        self.version
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Re-checks the agent after an update; the new version is used for all
    /// following tasks even when the re-check blocks.
    ///
    /// # Errors
    ///
    /// [`ProbeBlocked`] when the post-update probe does not pass.
    pub async fn after_agent_update(&self, version: &str) -> Result<ProbeReport, ProbeBlocked> {
        {
            let mut current = self.version.lock().unwrap_or_else(PoisonError::into_inner);
            version.clone_into(&mut current);
        }
        self.probes.after_agent_update(self.agent, version).await
    }

    async fn gate(&self) -> Result<(), TaskError> {
        let version = self.version();
        self.probes
            .before_task(self.agent, &version)
            .await
            .map_err(|blocked| {
                TaskError::Runner(format!(
                    "probe blocked ({}): {}",
                    blocked.code(),
                    blocked.message
                ))
            })?;
        Ok(())
    }
}

#[async_trait]
impl DaemonTaskRunner for ProbeGatedTaskRunner {
    async fn wait(&self, request: RunRequest) -> Result<RunnerExit, TaskError> {
        self.gate().await?;
        self.inner.wait(request).await
    }

    async fn terminate_group(&self, request: &RunRequest, force: bool) -> Result<(), TaskError> {
        self.inner.terminate_group(request, force).await
    }
}

/// A probe gate that refuses every task and update (fail closed).
struct DenyProbeGate {
    reason: String,
}

#[async_trait]
impl BoxTaskProbeGate for DenyProbeGate {
    async fn before_task(&self, _request: &TaskRequest) -> Result<(), String> {
        Err(self.reason.clone())
    }

    async fn agent_updated(&self) -> Result<(), String> {
        Err(self.reason.clone())
    }
}

/// Builds the daemon's live probe gate for the box task path.
///
/// This is the composition-root attachment for the live daemon: it discovers
/// the installed Claude Code program, builds the real adapters and returns
/// the product gate whose version reader observes installed updates. Any
/// build or discovery failure returns a gate that refuses every task and
/// update, so the daemon never starts tasks without a working probe gate.
#[must_use]
pub fn daemon_probe_gate(data_dir: &Path) -> Arc<dyn BoxTaskProbeGate> {
    match build_daemon_probe_gate(data_dir) {
        Ok(gate) => Arc::new(gate),
        Err(error) => Arc::new(DenyProbeGate {
            reason: format!("live box probe gate unavailable: {error}"),
        }),
    }
}

fn build_daemon_probe_gate(data_dir: &Path) -> Result<ProductProbeGate, BoxLiveError> {
    let data_dir = resolve_box_path(data_dir).map_err(BoxError::Io)?;
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| BoxLiveError::Invalid("the user home folder is unavailable".into()))?;
    let real_home = resolve_box_path(&home).map_err(BoxError::Io)?;
    let path_env = std::env::var_os("PATH");
    let places = crate::runtime::acp::find::locate(
        path_env.as_deref(),
        &crate::runtime::acp::find::usual_dirs(Some(&real_home)),
        1,
    );
    let program = places.into_iter().next();
    let config = BoxLiveConfig {
        real_home,
        data_dir: data_dir.clone(),
        friend_id: "owner".to_owned(),
        claude_program: program.clone(),
        codex_program: None,
        claude_home: None,
        codex_home: None,
        probe_helper_program: None,
    };
    let live = LiveBox::new(&config)?;
    let scratch = data_dir.join(PROBE_DIR).join("version");
    let version_reader = Arc::new(move || {
        let program = program
            .as_ref()
            .ok_or_else(|| "Claude Code was not found".to_owned())?;
        crate::runtime::acp::find::read_version(
            program,
            &scratch,
            crate::runtime::acp::find::VERSION_WAIT,
        )
    });
    Ok(live.product_probe_gate_with_reader(ProbeAgent::ClaudeCode, version_reader))
}

/// Concrete real box adapters and the probe gate for the live daemon.
#[derive(Clone)]
pub struct LiveBox {
    probes: Arc<BoxProbes>,
    claude_runner: Arc<dyn TaskRunner>,
    codex_runner: Arc<dyn TaskRunner>,
    claude_program: Option<PathBuf>,
    codex_program: Option<PathBuf>,
    claude_sign_in: PathBuf,
    codex_sign_in: PathBuf,
    app_dir: PathBuf,
}

impl LiveBox {
    /// Builds the real macOS launcher, loopback gate, sharing sign-in manager,
    /// switched-on skills store and probe gate from `config`.
    ///
    /// On builds without a real box the launchers are [`NoRealBoxLauncher`],
    /// so probes and tasks fail closed there.
    ///
    /// # Errors
    ///
    /// [`BoxLiveError`] for invalid paths/ids or a sign-in folder setup
    /// failure.
    #[allow(clippy::too_many_lines)]
    pub fn new(config: &BoxLiveConfig) -> Result<Self, BoxLiveError> {
        config.validate()?;
        let resolved = BoxLiveConfig {
            real_home: resolve_box_path(&config.real_home).map_err(BoxError::Io)?,
            data_dir: resolve_box_path(&config.data_dir).map_err(BoxError::Io)?,
            ..config.clone()
        };
        let config = &resolved;
        let probe_helper_program = match &config.probe_helper_program {
            Some(path) => Some(resolve_box_path(path).map_err(BoxError::Io)?),
            None => std::env::current_exe()
                .ok()
                .and_then(|path| resolve_box_path(&path).ok()),
        };
        let probe_root = config.data_dir.join(PROBE_DIR);
        let store_dir = probe_root.join("reports");
        let work_dir = probe_root.join("work");
        let sessions = config.data_dir.join(SESSION_DIR);
        let sharing = SharingSignInHome::new(config.data_dir.join(SHARING_ROOT_DIR))?;
        let skills_store = BoxSkills::new(config.data_dir.clone());

        let claude = build_agent(
            config,
            ProbeAgent::ClaudeCode,
            config.claude_program.as_deref(),
            config
                .claude_home
                .clone()
                .unwrap_or_else(|| config.real_home.join(".claude")),
            &skills_store,
            &sharing,
            &sessions,
            &store_dir,
            &work_dir,
            probe_helper_program.as_deref(),
        )?;
        let codex = build_agent(
            config,
            ProbeAgent::Codex,
            config.codex_program.as_deref(),
            config
                .codex_home
                .clone()
                .unwrap_or_else(|| config.real_home.join(".codex")),
            &skills_store,
            &sharing,
            &sessions,
            &store_dir,
            &work_dir,
            probe_helper_program.as_deref(),
        )?;

        let claude_runner: Arc<dyn TaskRunner> = Arc::new(
            ClaudeRunner::new(
                Arc::clone(&claude.launcher),
                Arc::clone(&claude.gate),
                Arc::clone(&claude.sign_in),
                BoxLimits::default(),
            )
            .with_skills(Arc::clone(&claude.skills)),
        );
        let codex_runner: Arc<dyn TaskRunner> = Arc::new(CodexRunner::new(
            Arc::clone(&codex.launcher),
            Arc::clone(&codex.gate),
            Arc::clone(&codex.sign_in),
            Arc::clone(&codex.skills),
            codex
                .program
                .clone()
                .unwrap_or_else(|| PathBuf::from("/nonexistent/codex")),
        ));

        let probes = Arc::new(BoxProbes::new(
            claude.probe_gate.clone(),
            codex.probe_gate.clone(),
        ));
        Ok(Self {
            probes,
            claude_runner,
            codex_runner,
            claude_program: claude.program.clone(),
            codex_program: codex.program.clone(),
            claude_sign_in: claude.sign_in_folder.clone(),
            codex_sign_in: codex.sign_in_folder.clone(),
            app_dir: config.data_dir.clone(),
        })
    }

    /// The product probe gate hook the live task path calls.
    #[must_use]
    pub fn probes(&self) -> Arc<BoxProbes> {
        Arc::clone(&self.probes)
    }

    /// A probe-gated runner for `agent` at `version` over the real adapters.
    #[must_use]
    pub fn agent_runner(&self, agent: ProbeAgent, version: &str) -> ProbeGatedAgentRunner {
        let inner = match agent {
            ProbeAgent::ClaudeCode => Arc::clone(&self.claude_runner),
            ProbeAgent::Codex => Arc::clone(&self.codex_runner),
        };
        ProbeGatedAgentRunner::new(Arc::clone(&self.probes), inner, agent, version)
    }

    /// Wraps the daemon's live task runner with the probe gate.
    #[must_use]
    pub fn daemon_task_runner(
        &self,
        inner: Arc<dyn DaemonTaskRunner>,
        agent: ProbeAgent,
        version: &str,
    ) -> ProbeGatedTaskRunner {
        ProbeGatedTaskRunner::new(Arc::clone(&self.probes), inner, agent, version)
    }

    /// The live daemon box-task runner over both real agent runners.
    ///
    /// Each task runs through the real Claude Code or Codex box runner with
    /// the sharing sign-in folder, the switched-on skills and the task's
    /// staged inputs; the answer and result files are written to the task's
    /// output folder so the daemon's task-run core returns them.
    #[must_use]
    pub fn live_daemon_runner(&self) -> Arc<dyn DaemonTaskRunner> {
        Arc::new(LiveDaemonRunner {
            claude: Arc::clone(&self.claude_runner),
            codex: Arc::clone(&self.codex_runner),
            claude_program: self.claude_program.clone(),
            codex_program: self.codex_program.clone(),
            claude_sign_in: self.claude_sign_in.clone(),
            codex_sign_in: self.codex_sign_in.clone(),
            app_dir: self.app_dir.clone(),
            controls: Mutex::new(HashMap::new()),
        })
    }

    /// The dual-agent product probe gate for the live daemon.
    ///
    /// It resolves the task's agent (or the box setup's completed agent),
    /// reads the installed version for that agent on each call, and runs the
    /// durable before-task or post-update probe for it. Missing programs and
    /// unknown agents fail closed.
    #[must_use]
    pub fn both_product_probe_gate(&self) -> Arc<dyn BoxTaskProbeGate> {
        let scratch = self.app_dir.join(PROBE_DIR).join("version");
        let reader = |program: &Option<PathBuf>| {
            program.as_ref().map(|program| {
                let program = program.clone();
                let scratch = scratch.clone();
                VersionSource::Read(Arc::new(move || {
                    crate::runtime::acp::find::read_version(
                        &program,
                        &scratch,
                        crate::runtime::acp::find::VERSION_WAIT,
                    )
                }))
            })
        };
        Arc::new(BothProductProbeGate {
            probes: Arc::clone(&self.probes),
            claude: reader(&self.claude_program),
            codex: reader(&self.codex_program),
            app_dir: self.app_dir.clone(),
        })
    }

    /// The product probe gate adapter for the live daemon's box task path.
    ///
    /// Attach it to the live task service, for example
    /// `opts.box_task_probe_gate = Some(Arc::new(live.product_probe_gate(
    ///     ProbeAgent::ClaudeCode,
    ///     version,
    /// )))` or
    /// `BoxTasks::with_probe_gate(Arc::new(live.product_probe_gate(...)))`.
    #[must_use]
    pub fn product_probe_gate(
        &self,
        agent: ProbeAgent,
        version: impl Into<String>,
    ) -> ProductProbeGate {
        ProductProbeGate::new(Arc::clone(&self.probes), agent, version)
    }

    /// The product probe gate adapter reading the installed agent version on
    /// each call, so an update re-probes the new version.
    #[must_use]
    pub fn product_probe_gate_with_reader(
        &self,
        agent: ProbeAgent,
        read: Arc<dyn Fn() -> Result<String, String> + Send + Sync>,
    ) -> ProductProbeGate {
        ProductProbeGate::with_version_reader(Arc::clone(&self.probes), agent, read)
    }

    /// Runs the product probe entry (pre-task, post-update or manual).
    ///
    /// # Errors
    ///
    /// [`ProbeBlocked`] whenever the probe fails closed.
    pub async fn run_product_probe(
        &self,
        agent: ProbeAgent,
        version: &str,
        trigger: ProbeTrigger,
    ) -> Result<ProbeReport, ProbeBlocked> {
        self.probes.run_product_probe(agent, version, trigger).await
    }

    /// Post-update probe entry for the live agent-update path.
    ///
    /// # Errors
    ///
    /// [`ProbeBlocked`] when the re-check fails.
    pub async fn after_agent_update(
        &self,
        agent: ProbeAgent,
        version: &str,
    ) -> Result<ProbeReport, ProbeBlocked> {
        self.probes.after_agent_update(agent, version).await
    }
}

struct AgentWiring {
    launcher: Arc<dyn BoxLauncher>,
    gate: Arc<dyn NetworkGate>,
    sign_in: Arc<dyn SignIn>,
    skills: Arc<dyn Skills>,
    probe_gate: ProbeGate,
    program: Option<PathBuf>,
    sign_in_folder: PathBuf,
}

#[allow(clippy::too_many_arguments)]
fn build_agent(
    config: &BoxLiveConfig,
    agent: ProbeAgent,
    program: Option<&Path>,
    agent_home: PathBuf,
    skills_store: &BoxSkills,
    sharing: &SharingSignInHome,
    sessions: &Path,
    store_dir: &Path,
    work_dir: &Path,
    probe_helper_program: Option<&Path>,
) -> Result<AgentWiring, BoxLiveError> {
    let kind = match agent {
        ProbeAgent::ClaudeCode => AgentKind::ClaudeCode,
        ProbeAgent::Codex => AgentKind::Codex,
    };
    let managed_skills = skills_store.managed_folder(kind);
    let launcher = build_launcher(
        config,
        agent,
        program,
        &managed_skills,
        sessions,
        probe_helper_program,
    );
    let gate: Arc<dyn NetworkGate> = Arc::new(LocalGate::new());
    let provider: Arc<dyn SignInProvider> = Arc::new(provider_for(agent, &config.real_home)?);
    let upstream = Arc::new(BoxedUpstream::new(
        Arc::clone(&launcher),
        BoxLimits::default(),
    ));
    let manager = BoxSignIn::open(
        sharing,
        provider,
        &config.friend_id,
        upstream,
        Arc::new(SystemClock),
        BoxSignInConfig::default(),
    )?;
    let sign_in_folder = manager.folder().signin().to_path_buf();
    let sign_in: Arc<dyn SignIn> = Arc::new(manager);
    let skills: Arc<dyn Skills> = Arc::new(AgentSkills::new(
        skills_store.clone(),
        AgentHome::new(kind, agent_home),
    ));
    let fallback_program = match agent {
        ProbeAgent::ClaudeCode => PathBuf::from("/nonexistent/claude"),
        ProbeAgent::Codex => PathBuf::from("/nonexistent/codex"),
    };
    let shell_program = program.map_or_else(|| fallback_program.clone(), Path::to_path_buf);
    let probe_config = ProbeGateConfig {
        store_dir: store_dir.to_path_buf(),
        work_dir: work_dir.to_path_buf(),
        real_home: config.real_home.clone(),
        sign_in_root: sign_in_folder.clone(),
    };
    let probe_gate = match agent {
        ProbeAgent::ClaudeCode => {
            let mut shell = ClaudeProbeShell::new(
                Arc::clone(&launcher),
                Arc::clone(&gate),
                Arc::clone(&sign_in),
                shell_program,
            )
            .with_skills(Arc::clone(&skills));
            if let Some(helper) = probe_helper_program {
                shell = shell.with_probe_helper(helper);
            }
            ProbeGate::new(probe_config, Arc::new(TrialProbeRunner::new(shell)))
        }
        ProbeAgent::Codex => {
            let mut shell = CodexProbeShell::new(
                Arc::clone(&launcher),
                Arc::clone(&gate),
                Arc::clone(&sign_in),
                Arc::clone(&skills),
                shell_program,
            );
            if let Some(helper) = probe_helper_program {
                shell = shell.with_probe_helper(helper);
            }
            ProbeGate::new(probe_config, Arc::new(TrialProbeRunner::new(shell)))
        }
    };
    Ok(AgentWiring {
        launcher,
        gate,
        sign_in,
        skills,
        probe_gate,
        program: program.map(Path::to_path_buf),
        sign_in_folder,
    })
}

/// The credential-shape validator for one boxed agent's sharing sign-in.
/// The runner crate owns the validation; it checks only field shapes and
/// never returns or logs token values.
#[must_use]
pub fn boxed_credential_validator(agent: ProbeAgent) -> fn(&serde_json::Value) -> bool {
    match agent {
        ProbeAgent::ClaudeCode => {
            batonly_claude_runner::credential_value_is_usable as fn(&serde_json::Value) -> bool
        }
        ProbeAgent::Codex => {
            batonly_codex_runner::codex_auth_value_is_usable as fn(&serde_json::Value) -> bool
        }
    }
}

fn provider_for(
    agent: ProbeAgent,
    real_home: &Path,
) -> Result<FileSignInProvider, batonly_box_signin::SignInError> {
    let (agent_name, profile, marker, real_dir, sign_in_url) = match agent {
        ProbeAgent::ClaudeCode => (
            "claude-code",
            "claude-code",
            ".credentials.json",
            ".claude",
            "https://claude.ai/login",
        ),
        ProbeAgent::Codex => (
            "codex",
            "codex",
            "codex/auth.json",
            ".codex",
            "https://chatgpt.com/",
        ),
    };
    let provider = FileSignInProvider::new(
        agent_name,
        profile,
        vec![real_home.join(real_dir)],
        marker,
        sign_in_url,
    )?;
    Ok(provider.with_validator(boxed_credential_validator(agent)))
}

fn build_launcher(
    config: &BoxLiveConfig,
    agent: ProbeAgent,
    program: Option<&Path>,
    managed_skills: &Path,
    sessions: &Path,
    probe_helper_program: Option<&Path>,
) -> Arc<dyn BoxLauncher> {
    #[cfg(target_os = "macos")]
    if let Some(program) = program {
        use batonly_sandbox::boxed::profile::{MacBoxLauncher, ProfileAgent, ProfileRequest};
        let placeholder = config.data_dir.join("box-placeholder");
        let codex_program_dir = if agent == ProbeAgent::Codex {
            crate::runtime::acp::find::codex_program_dir(program)
        } else {
            None
        };
        let template = ProfileRequest {
            agent: match agent {
                ProbeAgent::ClaudeCode => ProfileAgent::ClaudeCode,
                ProbeAgent::Codex => ProfileAgent::Codex,
            },
            gate_port: batonly_sandbox::boxed::GatePort::new(1).expect("port 1 is non-zero"),
            friend_folder: placeholder.join("friend"),
            settings_home: placeholder.join("settings"),
            signin_folder: placeholder.join("signin"),
            real_home: config.real_home.clone(),
            agent_program: program.to_path_buf(),
            skills_folder: managed_skills.to_path_buf(),
            probe_helper_program: None,
            codex_program_dir,
            sign_in_flow: false,
        };
        let session_root = sessions.join(agent.id());
        let mut launcher = MacBoxLauncher::new(template)
            .with_session_root(session_root)
            .with_session_root_beside_settings();
        if let Some(helper) = probe_helper_program {
            launcher = launcher.with_probe_helper_program(helper);
        }
        return Arc::new(launcher);
    }
    let _ = (
        config,
        program,
        managed_skills,
        sessions,
        agent,
        probe_helper_program,
    );
    Arc::new(NoRealBoxLauncher)
}

/// The live daemon's box task runner and dual-agent probe gate.
pub struct DaemonBoxLive {
    /// The runner attached to `DaemonOptions::box_task_runner`.
    pub runner: Arc<dyn DaemonTaskRunner>,
    /// The probe gate attached to `DaemonOptions::box_task_probe_gate`.
    pub probe_gate: Arc<dyn BoxTaskProbeGate>,
}

/// The app's data folder for box sign-in, skills, setup, probes and
/// sessions: the same canonical box-root resolution as
/// [`crate::box_paths::resolve_box_root`].
///
/// The desktop app stores these under `~/.config/batonly`; the connector's
/// own state lives under `~/.config/batonly-provider`. Using one resolver
/// means the daemon's box writers and the friend erase agree on the folder
/// for every layout, including all box state (setup, sharing, skills
/// switches, switched-on skills, probes and sessions), custom data folders
/// and an explicit environment override.
///
/// # Errors
///
/// [`crate::box_paths::BoxSetupError`] when the box root is unsafe.
pub fn box_app_data_dir(
    connector_data_dir: &Path,
) -> Result<PathBuf, crate::box_paths::BoxSetupError> {
    crate::box_paths::resolve_box_root(connector_data_dir)
}

/// Builds the live daemon box wiring for `data_dir`, discovering both
/// installed agent programs through the real finder.
///
/// Missing programs or adapters fail closed by returning an error, so the
/// daemon attaches no runner and refuses every box task.
///
/// # Errors
///
/// [`BoxLiveError`] when no program is found or the live configuration is
/// invalid.
pub fn daemon_box_live(data_dir: &Path) -> Result<DaemonBoxLive, BoxLiveError> {
    use crate::runtime::acp::find;
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| BoxLiveError::Invalid("the user home folder is unavailable".into()))?;
    let real_home = resolve_box_path(&home).map_err(BoxError::Io)?;
    let app_dir = box_app_data_dir(data_dir)
        .map_err(|error| BoxLiveError::Invalid(format!("box data folder: {}", error.code())))?;
    let app_dir = resolve_box_path(&app_dir).map_err(BoxError::Io)?;
    let scratch = app_dir.join("agent-version-check");
    batonly_relay_client::device_dir::private_dir(&scratch)
        .map_err(|error| BoxLiveError::Invalid(error.to_string()))?;
    let path_env = std::env::var_os("PATH");
    let found = find::find_both(
        path_env.as_deref(),
        &find::usual_dirs(Some(&real_home)),
        &find::usual_codex_dirs(Some(&real_home)),
        &scratch,
        find::SEARCH_BUDGET,
        find::VERSION_WAIT,
    );
    let pick = |agent: find::Agent| {
        let mut installs = found.iter().filter(|install| install.kind == agent);
        installs
            .clone()
            .find(|install| install.verdict == find::Verdict::Supported)
            .or_else(|| installs.next())
            .map(|install| install.program.clone())
    };
    let claude_program = pick(find::Agent::ClaudeCode);
    let codex_program = pick(find::Agent::Codex);
    if claude_program.is_none() && codex_program.is_none() {
        return Err(BoxLiveError::Invalid(
            "no installed box agent program was found".into(),
        ));
    }
    daemon_box_live_with_programs(&real_home, &app_dir, claude_program, codex_program)
}

/// Builds the live daemon box wiring from explicit paths (tests and callers
/// that already ran the finder).
///
/// # Errors
///
/// [`BoxLiveError`] for an invalid configuration or sign-in folder setup
/// failure.
pub fn daemon_box_live_with_programs(
    real_home: &Path,
    data_dir: &Path,
    claude_program: Option<PathBuf>,
    codex_program: Option<PathBuf>,
) -> Result<DaemonBoxLive, BoxLiveError> {
    if claude_program.is_none() && codex_program.is_none() {
        return Err(BoxLiveError::Invalid(
            "no installed box agent program was found".into(),
        ));
    }
    let config = BoxLiveConfig {
        real_home: real_home.to_path_buf(),
        data_dir: data_dir.to_path_buf(),
        friend_id: "owner".to_owned(),
        claude_program,
        codex_program,
        claude_home: None,
        codex_home: None,
        probe_helper_program: None,
    };
    let live = LiveBox::new(&config)?;
    Ok(DaemonBoxLive {
        runner: live.live_daemon_runner(),
        probe_gate: live.both_product_probe_gate(),
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn box_app_data_dir_in(
        connector_data_dir: &Path,
        data_dir_env: Option<std::ffi::OsString>,
        home: Option<&Path>,
    ) -> Result<PathBuf, crate::box_paths::BoxSetupError> {
        crate::box_paths::box_data_dir_in(connector_data_dir, data_dir_env, home)
    }

    fn owner_only(root: &Path) {
        use std::os::unix::fs::PermissionsExt as _;
        let mut stack = vec![root.to_path_buf()];
        while let Some(path) = stack.pop() {
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let mode = if meta.is_dir() { 0o700 } else { 0o600 };
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(mode));
            if meta.is_dir()
                && let Ok(entries) = fs::read_dir(&path)
            {
                for entry in entries.flatten() {
                    stack.push(entry.path());
                }
            }
        }
    }

    #[test]
    fn task_layout_is_isolated_per_friend_and_erase_removes_settings_and_sessions() {
        let temp = tempfile::tempdir().unwrap();
        let app = std::fs::canonicalize(temp.path()).unwrap();
        let (root, settings) =
            task_dirs_at(&app, ProbeAgent::ClaudeCode, "friend-a", "task-1").expect("task dirs");
        assert_eq!(
            settings,
            app.join("box-sessions/claude-code/friend-a/task-1/settings")
        );
        let sessions = root.join("sessions");
        assert!(settings.is_dir());
        assert!(!paths_overlap_test(&settings, &sessions));
        fs::create_dir_all(&sessions).unwrap();
        fs::write(sessions.join("profile.sb"), b"profile").unwrap();
        for agent in SESSION_AGENT_DIRS {
            for (friend, marker) in [("friend-a", "a"), ("friend-b", "b")] {
                let task = app
                    .join(SESSION_DIR)
                    .join(agent)
                    .join(friend)
                    .join("task-1");
                fs::create_dir_all(task.join("settings")).unwrap();
                fs::create_dir_all(task.join("sessions")).unwrap();
                fs::write(task.join("settings/note.txt"), marker.as_bytes()).unwrap();
                fs::write(task.join("sessions/profile.sb"), b"profile").unwrap();
            }
        }
        crate::box_live::erase_friend_box_sessions(&app, "friend-a").unwrap();
        for agent in SESSION_AGENT_DIRS {
            assert!(!app.join(SESSION_DIR).join(agent).join("friend-a").exists());
            assert!(
                app.join(SESSION_DIR)
                    .join(agent)
                    .join("friend-b/task-1/settings/note.txt")
                    .is_file()
            );
            assert!(
                app.join(SESSION_DIR)
                    .join(agent)
                    .join("friend-b/task-1/sessions/profile.sb")
                    .is_file()
            );
        }
    }

    fn paths_overlap_test(a: &Path, b: &Path) -> bool {
        a == b || a.starts_with(b) || b.starts_with(a)
    }

    #[test]
    fn legacy_layout_with_only_probe_and_session_artifacts_erases_sessions() {
        let temp = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(temp.path()).unwrap();
        let app = home.join(".config/batonly");
        let provider = home.join(".config/batonly-provider");
        let friend = "friend-a";
        let other = "friend-b";
        fs::create_dir_all(app.join("box-probes/reports")).unwrap();
        fs::create_dir_all(provider.join("connector")).unwrap();
        fs::write(app.join("box-probes/reports/report.json"), b"owner").unwrap();
        for agent in SESSION_AGENT_DIRS {
            for (id, marker) in [(friend, "a"), (other, "b")] {
                let settings = app
                    .join(SESSION_DIR)
                    .join(agent)
                    .join(id)
                    .join("task-1/settings");
                fs::create_dir_all(&settings).unwrap();
                fs::write(settings.join("note.txt"), marker.as_bytes()).unwrap();
            }
        }
        owner_only(&home);

        // The app folder holds only probe and session artifacts: both the
        // live writer and the friend erase must resolve it as the box root.
        let writer_root = box_app_data_dir_in(&provider, None, Some(home.as_path())).unwrap();
        let erase_root =
            crate::box_paths::box_data_dir_in(&provider, None, Some(home.as_path())).unwrap();
        assert_eq!(writer_root, app);
        assert_eq!(erase_root, app);

        erase_friend_box_sessions(&erase_root, friend).unwrap();
        for agent in SESSION_AGENT_DIRS {
            assert!(!app.join(SESSION_DIR).join(agent).join(friend).exists());
            assert!(
                app.join(SESSION_DIR)
                    .join(agent)
                    .join(other)
                    .join("task-1/settings/note.txt")
                    .is_file()
            );
        }
        assert!(app.join("box-probes/reports/report.json").is_file());
        assert!(!provider.join(SESSION_DIR).exists());
    }
}
