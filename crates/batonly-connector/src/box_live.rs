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

use std::path::{Path, PathBuf};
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
        match &self.version {
            VersionSource::Fixed(version) => Ok(version.clone()),
            VersionSource::Read(read) => read().and_then(|version| {
                if version.trim().is_empty() {
                    Err("installed agent version is empty".to_owned())
                } else {
                    Ok(version)
                }
            }),
        }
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
        let probe_root = config.data_dir.join(PROBE_DIR);
        let store_dir = probe_root.join("reports");
        let work_dir = probe_root.join("work");
        let sessions = config.data_dir.join(SESSION_DIR);
        let sharing = SharingSignInHome::new(config.data_dir.join(SHARING_ROOT_DIR))?;
        let skills_store = BoxSkills::new(config.data_dir.join(SKILLS_DIR));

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

        let probes = Arc::new(BoxProbes::new(claude.probe_gate, codex.probe_gate));
        Ok(Self {
            probes,
            claude_runner,
            codex_runner,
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
) -> Result<AgentWiring, BoxLiveError> {
    let kind = match agent {
        ProbeAgent::ClaudeCode => AgentKind::ClaudeCode,
        ProbeAgent::Codex => AgentKind::Codex,
    };
    let managed_skills = skills_store.managed_folder(kind);
    let launcher = build_launcher(config, agent, program, &managed_skills, sessions);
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
    let sign_in_folder = manager.folder().home().to_path_buf();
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
        sign_in_root: sign_in_folder,
    };
    let probe_gate = match agent {
        ProbeAgent::ClaudeCode => {
            let shell = ClaudeProbeShell::new(
                Arc::clone(&launcher),
                Arc::clone(&gate),
                Arc::clone(&sign_in),
                shell_program,
            )
            .with_skills(Arc::clone(&skills));
            ProbeGate::new(probe_config, Arc::new(TrialProbeRunner::new(shell)))
        }
        ProbeAgent::Codex => {
            let shell = CodexProbeShell::new(
                Arc::clone(&launcher),
                Arc::clone(&gate),
                Arc::clone(&sign_in),
                Arc::clone(&skills),
                shell_program,
            );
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
    })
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
    FileSignInProvider::new(
        agent_name,
        profile,
        vec![real_home.join(real_dir)],
        marker,
        sign_in_url,
    )
}

fn build_launcher(
    config: &BoxLiveConfig,
    agent: ProbeAgent,
    program: Option<&Path>,
    managed_skills: &Path,
    sessions: &Path,
) -> Arc<dyn BoxLauncher> {
    #[cfg(target_os = "macos")]
    if let Some(program) = program {
        use batonly_sandbox::boxed::profile::{MacBoxLauncher, ProfileAgent, ProfileRequest};
        let placeholder = config.data_dir.join("box-placeholder");
        let codex_program_dir = if agent == ProbeAgent::Codex {
            let codex_root = config.real_home.join(".codex");
            program
                .starts_with(&codex_root)
                .then(|| program.parent().map(Path::to_path_buf))
                .flatten()
                .filter(|parent| parent != &codex_root)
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
            codex_program_dir,
            sign_in_flow: false,
        };
        let session_root = sessions.join(agent.id());
        return Arc::new(MacBoxLauncher::new(template).with_session_root(session_root));
    }
    let _ = (config, program, managed_skills, sessions, agent);
    Arc::new(NoRealBoxLauncher)
}
