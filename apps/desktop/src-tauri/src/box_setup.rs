//! The owner's setup-once flow (Phase 3, slice X10) over the box setup
//! interfaces in `batonly-box-setup`.
//!
//! The completion record lives in `<data dir>/box-setup.json`; the flow never
//! reads or stores a sign-in value, and after completion its state reads do
//! no work and ask the finder, skills and sign-in nothing.
//!
//! The adapters wrap the merged slices: the installed-agent finder uses
//! `batonly_connector::runtime::acp::find`, skills use the owner's skills
//! store (`batonly_connector::box_skills`), and one-time sign-in uses the
//! sharing-only sign-in folder (`batonly_box_signin::BoxSignIn`) through the
//! boxed upstream and box launcher interface. A build or machine without a
//! real box refuses sign-in with `no_real_box`; no agent runs outside a box.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use batonly_box_setup::{
    AgentFinder, AgentKind, FindError, FoundAgent, SetupError, SetupOnce, SetupSkills, SetupView,
    SignIn, SignInError, SignInState, SkillRow, SkillsError,
};
use batonly_box_signin::{
    BoxSignIn, BoxSignInConfig, BoxedUpstream, FileSignInProvider, SharingSignInHome,
    SignInError as BoxSignInError, SignInStatus, SystemClock,
};
use batonly_connector::box_skills::{
    AgentHome, AgentKind as SkillsAgentKind, AgentSkills, BoxSkills, SkillRow as SkillsSkillRow,
};
use batonly_connector::runtime::acp::find;
use batonly_sandbox::boxed::probe::ProbeAgent;
use batonly_sandbox::boxed::{
    BoxError, BoxLauncher, BoxLimits, NoRealBoxLauncher, resolve_box_path,
};
use tauri::State;

use crate::billing::IpcError;

/// The folder under the app's data directory holding sharing-only sign-in
/// folders.
const SHARING_ROOT_DIR: &str = "sharing";

/// The owner's one-time sign-in folder for each agent kind.
const OWNER_FRIEND_ID: &str = "owner";

/// Where each installed agent program was found, shared between the finder
/// and the sign-in adapter so neither runs the finder twice.
#[derive(Debug, Default)]
struct AgentPrograms {
    found: Mutex<Vec<(AgentKind, PathBuf)>>,
    selected: Mutex<Option<AgentKind>>,
}

impl AgentPrograms {
    fn record(&self, kind: AgentKind, program: PathBuf) {
        let mut found = self
            .found
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        found.retain(|(existing, _)| *existing != kind);
        found.push((kind, program));
        let mut selected = self
            .selected
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if selected.is_none() {
            *selected = Some(kind);
        }
    }

    fn select(&self, kind: AgentKind) {
        *self
            .selected
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(kind);
    }

    fn selected(&self) -> Option<AgentKind> {
        *self
            .selected
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[allow(dead_code)]
    fn program(&self, kind: AgentKind) -> Option<PathBuf> {
        self.found
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|(existing, _)| *existing == kind)
            .map(|(_, program)| program.clone())
    }
}

fn real_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .map(|home| fs::canonicalize(&home).unwrap_or(home))
}

/// Finds installed Claude Code and Codex through the merged finder
/// interface and keeps each program path for the boxed sign-in adapter.
#[derive(Debug)]
pub struct DesktopAgentFinder {
    scratch: PathBuf,
    path_env: Option<OsString>,
    dirs: Vec<PathBuf>,
    codex_dirs: Vec<PathBuf>,
    programs: Arc<AgentPrograms>,
}

impl DesktopAgentFinder {
    fn new(data_dir: &Path, programs: Arc<AgentPrograms>) -> Self {
        let home = real_home();
        Self {
            scratch: data_dir.join("agent-version-check"),
            path_env: std::env::var_os("PATH"),
            dirs: find::usual_dirs(home.as_deref()),
            codex_dirs: find::usual_codex_dirs(home.as_deref()),
            programs,
        }
    }

    #[cfg(all(test, unix))]
    fn with_dirs(scratch: PathBuf, path_env: Option<OsString>, dirs: Vec<PathBuf>) -> Self {
        Self::with_dirs_and_programs(scratch, path_env, dirs, Arc::new(AgentPrograms::default()))
    }

    #[cfg(all(test, unix))]
    fn with_dirs_and_programs(
        scratch: PathBuf,
        path_env: Option<OsString>,
        dirs: Vec<PathBuf>,
        programs: Arc<AgentPrograms>,
    ) -> Self {
        Self {
            scratch,
            path_env,
            dirs: dirs.clone(),
            codex_dirs: dirs,
            programs,
        }
    }

    fn found_agents(&self) -> Result<Vec<FoundAgent>, FindError> {
        batonly_relay_client::device_dir::private_dir(&self.scratch)
            .map_err(|error| FindError::Unavailable(error.to_string()))?;
        let found = find::find_both(
            self.path_env.as_deref(),
            &self.dirs,
            &self.codex_dirs,
            &self.scratch,
            find::SEARCH_BUDGET,
            find::VERSION_WAIT,
        );
        let mut out = Vec::new();
        for agent in [find::Agent::ClaudeCode, find::Agent::Codex] {
            let mut installs = found.iter().filter(|install| install.kind == agent);
            let chosen = installs
                .clone()
                .find(|install| install.verdict == find::Verdict::Supported)
                .or_else(|| installs.next());
            if let Some(install) = chosen {
                let kind = match agent {
                    find::Agent::ClaudeCode => AgentKind::ClaudeCode,
                    find::Agent::Codex => AgentKind::Codex,
                };
                self.programs.record(kind, install.program.clone());
                out.push(FoundAgent {
                    kind,
                    version: install.version.clone(),
                    supported: install.verdict == find::Verdict::Supported,
                });
            }
        }
        if let Some(chosen) = out
            .iter()
            .find(|agent| agent.supported)
            .or_else(|| out.first())
        {
            self.programs.select(chosen.kind);
        }
        Ok(out)
    }
}

impl AgentFinder for DesktopAgentFinder {
    fn find(&self) -> Result<Option<FoundAgent>, FindError> {
        let found = self.found_agents()?;
        // The first install that can be shared is offered, else the first
        // found (the finder's own choice in the detection screen). The
        // selected kind is recorded for the sign-in adapter too.
        let chosen = found
            .iter()
            .find(|agent| agent.supported)
            .or_else(|| found.first())
            .cloned();
        if let Some(chosen) = &chosen {
            self.programs.select(chosen.kind);
        }
        Ok(chosen)
    }

    fn find_all(&self) -> Result<Vec<FoundAgent>, FindError> {
        self.found_agents()
    }

    fn saved_program(&self, kind: AgentKind, path: &Path) -> Option<PathBuf> {
        let agent = match kind {
            AgentKind::ClaudeCode => SkillsAgentKind::ClaudeCode,
            AgentKind::Codex => SkillsAgentKind::Codex,
        };
        let canonical = batonly_connector::box_paths::validate_setup_program(agent, path).ok()?;
        // Only compare paths. Never run a saved program to discover its identity.
        let search = self.path_env.as_deref();
        let candidates = match kind {
            AgentKind::ClaudeCode => find::locate(search, &self.dirs, find::MAX_INSTALLS),
            AgentKind::Codex => find::locate_codex(search, &self.codex_dirs, find::MAX_INSTALLS),
        };
        if !candidates
            .iter()
            .any(|candidate| fs::canonicalize(candidate).is_ok_and(|p| p == canonical))
        {
            return None;
        }
        #[cfg(target_os = "macos")]
        {
            use batonly_sandbox::boxed::profile::{ProfileAgent, validate_sign_in_program};
            let profile = match kind {
                AgentKind::ClaudeCode => ProfileAgent::ClaudeCode,
                AgentKind::Codex => ProfileAgent::Codex,
            };
            let dir = if kind == AgentKind::Codex {
                find::codex_program_dir(&canonical)
            } else {
                None
            };
            validate_sign_in_program(&real_home()?, profile, &canonical, dir.as_deref()).ok()?;
        }
        Some(canonical)
    }

    fn program(&self, kind: AgentKind) -> Option<PathBuf> {
        self.programs.program(kind)
    }
}

type EnvLookup = Arc<dyn Fn(&str) -> Option<OsString> + Send + Sync>;

/// Lists and switches the owner's skills through the merged skills store.
pub struct DesktopSkills {
    store: BoxSkills,
    env: EnvLookup,
    home: Option<PathBuf>,
}

impl DesktopSkills {
    fn new(state_dir: &Path) -> Self {
        Self {
            store: BoxSkills::new(state_dir),
            env: Arc::new(|key| std::env::var_os(key)),
            home: real_home(),
        }
    }

    #[cfg(test)]
    fn with_env(state_dir: &Path, home: Option<PathBuf>, env: EnvLookup) -> Self {
        Self {
            store: BoxSkills::new(state_dir),
            env,
            home,
        }
    }

    fn agent_home(&self, kind: AgentKind) -> Result<AgentHome, SkillsError> {
        let kind = match kind {
            AgentKind::ClaudeCode => SkillsAgentKind::ClaudeCode,
            AgentKind::Codex => SkillsAgentKind::Codex,
        };
        let lookup = |key: &str| (self.env)(key);
        AgentHome::resolve(kind, &lookup, self.home.as_deref()).ok_or_else(|| {
            SkillsError::Unavailable("the agent's settings home is unavailable".into())
        })
    }

    fn skills_for(&self, kind: AgentKind) -> Result<AgentSkills, SkillsError> {
        Ok(AgentSkills::new(self.store.clone(), self.agent_home(kind)?))
    }
}

impl SetupSkills for DesktopSkills {
    fn list(&self, agent: AgentKind) -> Result<Vec<SkillRow>, SkillsError> {
        let rows = self
            .skills_for(agent)?
            .rows()
            .map_err(|error| SkillsError::Unavailable(error.to_string()))?;
        Ok(rows.into_iter().map(skill_row).collect())
    }

    fn set_switched_on(&self, agent: AgentKind, name: &str, on: bool) -> Result<(), SkillsError> {
        self.skills_for(agent)?
            .set_enabled(name, on)
            .map_err(|error| SkillsError::Refused(error.to_string()))?;
        Ok(())
    }

    fn switched_on_folder(&self, agent: AgentKind) -> Result<PathBuf, SkillsError> {
        let skills = self.skills_for(agent)?;
        skills
            .store()
            .switched_on_folder(skills.agent())
            .map_err(|error| SkillsError::Unavailable(error.to_string()))
    }
}

fn skill_row(row: SkillsSkillRow) -> SkillRow {
    SkillRow {
        name: row.name,
        label: row.label,
        description: row.description,
        enabled: row.enabled,
        available: row.available,
        why: row.why,
    }
}

#[cfg(test)]
enum TestLauncher {
    Default,
    NoRealBox,
    Fixed(Arc<dyn BoxLauncher>),
}

/// The sharing folder's one-time sign-in over the merged `BoxSignIn`.
///
/// The sign-in files stay in the sharing folder and the box; this adapter
/// only reads and reports the state, starts one sign-in, and never hands a
/// sign-in value back.
pub struct DesktopSignIn {
    data_dir: PathBuf,
    real_home: Option<PathBuf>,
    programs: Arc<AgentPrograms>,
    #[cfg(test)]
    launcher: TestLauncher,
}

impl DesktopSignIn {
    fn new(data_dir: &Path, real_home: Option<PathBuf>, programs: Arc<AgentPrograms>) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            real_home,
            programs,
            #[cfg(test)]
            launcher: TestLauncher::Default,
        }
    }

    #[cfg(test)]
    fn with_launcher(
        data_dir: &Path,
        real_home: Option<PathBuf>,
        programs: Arc<AgentPrograms>,
        launcher: Arc<dyn BoxLauncher>,
    ) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            real_home,
            programs,
            launcher: TestLauncher::Fixed(launcher),
        }
    }

    #[cfg(test)]
    fn with_no_real_box(
        data_dir: &Path,
        real_home: Option<PathBuf>,
        programs: Arc<AgentPrograms>,
    ) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            real_home,
            programs,
            launcher: TestLauncher::NoRealBox,
        }
    }

    fn kind(&self) -> AgentKind {
        self.programs.selected().unwrap_or(AgentKind::ClaudeCode)
    }

    fn provider_for(&self, kind: AgentKind) -> Result<FileSignInProvider, BoxSignInError> {
        let real_home = self
            .real_home
            .as_deref()
            .ok_or_else(|| BoxSignInError::Invalid("the user home folder is unavailable".into()))?;
        provider_for(kind, real_home)
    }

    fn resolved_data_dir(&self) -> PathBuf {
        resolve_box_path(&self.data_dir).unwrap_or_else(|_| self.data_dir.clone())
    }

    fn open_manager(
        &self,
        kind: AgentKind,
        launcher: Arc<dyn BoxLauncher>,
    ) -> Result<BoxSignIn, BoxSignInError> {
        let provider = self.provider_for(kind)?;
        let home = SharingSignInHome::new(self.resolved_data_dir().join(SHARING_ROOT_DIR))?;
        let upstream = Arc::new(BoxedUpstream::new(launcher, BoxLimits::default()));
        BoxSignIn::open(
            &home,
            Arc::new(provider),
            OWNER_FRIEND_ID,
            upstream,
            Arc::new(SystemClock),
            BoxSignInConfig::default(),
        )
    }

    #[cfg(test)]
    #[allow(clippy::unnecessary_wraps)]
    fn launcher(
        &self,
        kind: AgentKind,
        _program: Option<PathBuf>,
    ) -> Result<Arc<dyn BoxLauncher>, BoxSignInError> {
        let _ = kind;
        match &self.launcher {
            TestLauncher::Fixed(launcher) => Ok(Arc::clone(launcher)),
            TestLauncher::Default | TestLauncher::NoRealBox => Ok(Arc::new(NoRealBoxLauncher)),
        }
    }

    #[cfg(all(not(test), not(target_os = "macos")))]
    #[allow(clippy::unnecessary_wraps)]
    fn launcher(
        &self,
        _kind: AgentKind,
        _program: Option<PathBuf>,
    ) -> Result<Arc<dyn BoxLauncher>, BoxSignInError> {
        let _ = self;
        Ok(Arc::new(NoRealBoxLauncher))
    }

    #[cfg(all(not(test), target_os = "macos"))]
    fn launcher(
        &self,
        kind: AgentKind,
        program: Option<PathBuf>,
    ) -> Result<Arc<dyn BoxLauncher>, BoxSignInError> {
        self.mac_launcher(kind, program)
    }

    #[cfg(all(not(test), target_os = "macos"))]
    fn mac_launcher(
        &self,
        kind: AgentKind,
        program: Option<PathBuf>,
    ) -> Result<Arc<dyn BoxLauncher>, BoxSignInError> {
        use batonly_network_gate::NetworkGate as _;
        use batonly_sandbox::boxed::GatePort;
        use batonly_sandbox::{MacBoxLauncher, ProfileAgent, ProfileRequest};

        let real_home = self
            .real_home
            .as_deref()
            .ok_or_else(|| BoxSignInError::Invalid("the user home folder is unavailable".into()))?;
        let program = program
            .or_else(|| self.programs.program(kind))
            .ok_or_else(|| {
                BoxSignInError::Invalid("the installed agent program was not found".into())
            })?;
        let provider = provider_for(kind, real_home)?;
        let sharing = SharingSignInHome::new(self.resolved_data_dir().join(SHARING_ROOT_DIR))?;
        let folder = sharing.folder(&provider, OWNER_FRIEND_ID)?;
        let gate = Arc::new(batonly_network_gate::LocalGate::new());
        let gate_agent = match kind {
            AgentKind::ClaudeCode => batonly_network_gate::Agent::ClaudeCode,
            AgentKind::Codex => batonly_network_gate::Agent::Codex,
        };
        let port = gate
            .open(&batonly_network_gate::allowed_hosts_for_agent(gate_agent))
            .map_err(|error| BoxSignInError::Upstream(format!("sign-in gate failed: {error}")))?;
        let gate_port =
            GatePort::new(port.0).map_err(|error| BoxSignInError::Upstream(error.to_string()))?;
        let container = folder.container();
        let template = ProfileRequest {
            agent: match kind {
                AgentKind::ClaudeCode => ProfileAgent::ClaudeCode,
                AgentKind::Codex => ProfileAgent::Codex,
            },
            gate_port,
            friend_folder: folder.work().to_path_buf(),
            settings_home: folder.home().to_path_buf(),
            signin_folder: folder.signin().to_path_buf(),
            real_home: real_home.to_path_buf(),
            codex_program_dir: if kind == AgentKind::Codex {
                find::codex_program_dir(&program)
            } else {
                None
            },
            agent_program: program,
            skills_folder: container.join("skills"),
            probe_helper_program: None,
            sign_in_flow: true,
        };
        let inner = MacBoxLauncher::new(template)
            .with_session_root(container.join("sessions"))
            .with_terminal_window(true);
        Ok(Arc::new(GatedMacLauncher { inner, _gate: gate }))
    }
}

#[cfg(all(not(test), target_os = "macos"))]
struct GatedMacLauncher {
    inner: batonly_sandbox::MacBoxLauncher,
    _gate: Arc<batonly_network_gate::LocalGate>,
}

#[cfg(all(not(test), target_os = "macos"))]
#[async_trait::async_trait]
impl BoxLauncher for GatedMacLauncher {
    async fn launch(
        &self,
        agent: &str,
        friend_folder: &Path,
        settings_home: &Path,
        limits: BoxLimits,
    ) -> Result<batonly_sandbox::boxed::BoxId, BoxError> {
        self.inner
            .launch(agent, friend_folder, settings_home, limits)
            .await
    }

    fn run_sign_in(
        &self,
        request: &batonly_sandbox::boxed::SignInBoxRequest<'_>,
    ) -> Result<batonly_sandbox::boxed::SignInBoxResult, BoxError> {
        self.inner.run_sign_in(request)
    }
}

fn provider_for(kind: AgentKind, real_home: &Path) -> Result<FileSignInProvider, BoxSignInError> {
    let (marker, real_settings, sign_in_url, probe_agent) = match kind {
        AgentKind::ClaudeCode => (
            ".credentials.json",
            ".claude",
            "https://claude.ai/login",
            ProbeAgent::ClaudeCode,
        ),
        AgentKind::Codex => (
            "codex/auth.json",
            ".codex",
            "https://chatgpt.com/",
            ProbeAgent::Codex,
        ),
    };
    let provider = FileSignInProvider::new(
        kind.id(),
        kind.id(),
        vec![real_home.join(real_settings)],
        marker,
        sign_in_url,
    )?;
    Ok(
        provider.with_validator(batonly_connector::box_live::boxed_credential_validator(
            probe_agent,
        )),
    )
}

fn map_box_sign_in_error(error: BoxSignInError) -> SignInError {
    match error {
        BoxSignInError::Box(BoxError::NoRealBox) => SignInError::NoRealBox,
        BoxSignInError::Canceled => SignInError::Canceled,
        BoxSignInError::TimedOut => SignInError::TimedOut,
        BoxSignInError::Invalid(message) => SignInError::Unavailable(message),
        other => SignInError::Failed(other.to_string()),
    }
}

fn map_status(status: &SignInStatus) -> SignInState {
    match status {
        SignInStatus::SignedOut | SignInStatus::Expired { .. } => SignInState::SignedOut,
        SignInStatus::WaitingForUser { .. } => SignInState::NeedsAttention,
        SignInStatus::SignedIn { .. } => SignInState::SignedIn,
    }
}

impl SignIn for DesktopSignIn {
    fn state(&self) -> Result<SignInState, SignInError> {
        self.state_for(self.kind())
    }

    fn state_for(&self, kind: AgentKind) -> Result<SignInState, SignInError> {
        #[cfg(test)]
        if matches!(
            self.launcher,
            TestLauncher::Default | TestLauncher::NoRealBox
        ) {
            return Err(SignInError::NoRealBox);
        }
        #[cfg(not(test))]
        if !batonly_sandbox::boxed::HAS_REAL_BOX {
            return Err(SignInError::NoRealBox);
        }
        let manager = self
            .open_manager(kind, Arc::new(NoRealBoxLauncher))
            .map_err(map_box_sign_in_error)?;
        let report = manager.report().map_err(map_box_sign_in_error)?;
        Ok(map_status(&report.status))
    }

    fn start(&self) -> Result<SignInState, SignInError> {
        self.start_for(self.kind(), self.programs.program(self.kind()))
    }

    fn start_for(
        &self,
        kind: AgentKind,
        program: Option<PathBuf>,
    ) -> Result<SignInState, SignInError> {
        let launcher = self
            .launcher(kind, program)
            .map_err(map_box_sign_in_error)?;
        let manager = self
            .open_manager(kind, launcher)
            .map_err(map_box_sign_in_error)?;
        let _start = manager.start_sign_in().map_err(map_box_sign_in_error)?;
        let report = manager.report().map_err(map_box_sign_in_error)?;
        Ok(map_status(&report.status))
    }
}

/// The saved completion summary, read without running the finder, skills or
/// sign-in again. `complete` is true only for a valid completed record for
/// a supported boxed agent with an absolute program path. A valid older
/// record without a program is readable as legacy (`needs_finish`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct BoxSetupRecord {
    /// Whether setup is complete for boxed sharing (including `program`).
    pub complete: bool,
    /// The agent setup finished for (`claude-code` or `codex`), when readable.
    pub agent: Option<&'static str>,
    /// The agent's version at completion, when recorded.
    pub version: Option<String>,
    /// A completed legacy/incomplete record that needs finishing before use.
    pub needs_finish: bool,
}

/// The completion record at `state_dir/box-setup.json`, read only. A missing,
/// unreadable, oversized or invalid record reads as not complete.
#[must_use]
pub fn record_at(state_dir: &Path) -> BoxSetupRecord {
    let none = BoxSetupRecord {
        complete: false,
        agent: None,
        version: None,
        needs_finish: false,
    };
    let path = state_dir.join(batonly_box_setup::SETUP_RECORD_FILE);
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return none;
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > 64 * 1024 {
        return none;
    }
    let Ok(text) = fs::read_to_string(&path) else {
        return none;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return none;
    };
    if value.get("completed").and_then(serde_json::Value::as_bool) != Some(true) {
        return none;
    }
    if value.get("version").and_then(serde_json::Value::as_u64)
        != Some(u64::from(batonly_box_setup::SETUP_RECORD_VERSION))
    {
        return none;
    }
    if value
        .get("words_version")
        .and_then(serde_json::Value::as_u64)
        != Some(u64::from(batonly_box_setup::SHARING_STEP_WORDS_VERSION))
        || value.get("words").and_then(serde_json::Value::as_str)
            != Some(batonly_box_setup::SHARING_STEP_WORDS)
        || value.get("tick").and_then(serde_json::Value::as_str)
            != Some(batonly_box_setup::SHARING_STEP_TICK)
    {
        return none;
    }
    let agent = match value.get("agent").and_then(serde_json::Value::as_str) {
        Some("claude-code") => "claude-code",
        Some("codex") => "codex",
        _ => return none,
    };
    let version = value
        .get("agent_version")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty() && v.len() <= 64)
        .map(str::to_owned);
    let program = value
        .get("program")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty() && p.len() <= 4096 && !p.chars().any(char::is_control))
        .is_some_and(|p| Path::new(p).is_absolute());
    BoxSetupRecord {
        complete: program,
        agent: Some(agent),
        version,
        needs_finish: !program,
    }
}

/// The app's setup flow, managed in Tauri's state.
pub struct BoxSetupState {
    setup: Arc<SetupOnce>,
    data_dir: PathBuf,
}

impl BoxSetupState {
    /// Builds the flow over the finder and the merged skills/sign-in
    /// adapters, storing its completion record under `data_dir`.
    #[must_use]
    pub fn new(data_dir: &Path) -> Self {
        let programs = Arc::new(AgentPrograms::default());
        let data_dir = resolve_box_path(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
        Self {
            setup: Arc::new(SetupOnce::new(
                &data_dir,
                Arc::new(DesktopAgentFinder::new(&data_dir, Arc::clone(&programs))),
                Arc::new(DesktopSkills::new(&data_dir)),
                Arc::new(DesktopSignIn::new(&data_dir, real_home(), programs)),
            )),
            data_dir,
        }
    }

    /// The saved completion summary (read only; no finder, skills or sign-in).
    #[must_use]
    pub fn record(&self) -> BoxSetupRecord {
        record_at(&self.data_dir)
    }
}

async fn off_main<T, F>(state: &State<'_, BoxSetupState>, action: F) -> Result<T, IpcError>
where
    T: Send + 'static,
    F: FnOnce(&SetupOnce) -> T + Send + 'static,
{
    let setup = Arc::clone(&state.setup);
    tauri::async_runtime::spawn_blocking(move || action(&setup))
        .await
        .map_err(|_| IpcError::internal())
}

fn coded(error: &SetupError) -> IpcError {
    IpcError::new(error.code())
}

/// The current setup screen state and what still blocks "Continue".
#[tauri::command]
pub async fn box_setup_state(state: State<'_, BoxSetupState>) -> Result<SetupView, IpcError> {
    off_main(&state, SetupOnce::view_with_sign_in).await
}

/// The saved completion summary only (no finder, skills or sign-in calls):
/// lets "My agent" know setup is complete without the OpenClaw/Hermes check.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn box_setup_record(state: State<'_, BoxSetupState>) -> BoxSetupRecord {
    state.record()
}

/// Tick or clear the one box accepting the approved sharing-step words.
#[tauri::command]
pub async fn box_setup_accept(
    state: State<'_, BoxSetupState>,
    accepted: bool,
    words_version: u32,
) -> Result<SetupView, IpcError> {
    off_main(&state, move |setup| {
        setup
            .set_accepted(accepted, words_version)
            .map_err(|e| coded(&e))
    })
    .await?
}

/// Switch one of the agent's skills on or off.
#[tauri::command]
pub async fn box_setup_skill(
    state: State<'_, BoxSetupState>,
    name: String,
    on: bool,
) -> Result<SetupView, IpcError> {
    off_main(&state, move |setup| {
        setup.set_skill(&name, on).map_err(|e| coded(&e))
    })
    .await?
}

/// Start the one-time sign-in through the sharing folder/box interface.
#[tauri::command]
pub async fn box_setup_sign_in(state: State<'_, BoxSetupState>) -> Result<SetupView, IpcError> {
    off_main(&state, |setup| setup.start_sign_in().map_err(|e| coded(&e))).await?
}

/// Re-run the one-time sign-in for a completed setup whose sign-in has
/// become unusable. Only the sharing sign-in is cleared and restarted; the
/// completion record and the setup flow are never touched.
#[tauri::command]
pub async fn box_setup_re_sign_in(state: State<'_, BoxSetupState>) -> Result<SetupView, IpcError> {
    off_main(&state, |setup| setup.re_sign_in().map_err(|e| coded(&e))).await?
}

/// Finish setup once: check every step, copy only the switched-on skills and
/// save the completion record.
#[tauri::command]
pub async fn box_setup_continue(state: State<'_, BoxSetupState>) -> Result<SetupView, IpcError> {
    off_main(&state, |setup| {
        setup.continue_setup().map_err(|e| coded(&e))
    })
    .await?
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    #[cfg(unix)]
    use batonly_box_setup::fake::FakeSkills;
    use batonly_box_setup::fake::{FakeFinder, found_claude};
    use batonly_box_setup::{Blocker, SETUP_RECORD_FILE, SHARING_STEP_WORDS_VERSION, SetupOnce};
    use batonly_sandbox::boxed::fake::FakeBoxLauncher;
    use tempfile::tempdir;

    use super::*;

    fn write_file(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, text).unwrap();
    }

    fn write_skill(home: &Path, name: &str, description: &str) {
        write_file(
            &home.join("skills").join(name).join("SKILL.md"),
            &format!("---\nname: {name}\ndescription: {description}\n---\nUse this skill.\n"),
        );
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    // Phase 3 boxed agents are supported on macOS and Linux only; the record
    // tests use Unix absolute program paths and Unix owner/mode checks.
    #[cfg(unix)]
    #[test]
    fn completion_record_reads_without_finder_and_rejects_incomplete_or_invalid() {
        let dir = tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let absent = record_at(&root);
        assert!(!absent.complete);
        assert!(!absent.needs_finish);
        let record_with_program = |completed: bool,
                                   agent: &str,
                                   words: &str,
                                   program: Option<&str>| {
            let program = program.map_or_else(String::new, |p| format!(",\"program\":\"{p}\""));
            format!(
                "{{\"version\":{},\"completed\":{},\"agent\":\"{agent}\",\"agent_version\":\"0.180.0\"{program},\"words_version\":{},\"words\":\"{words}\",\"tick\":\"{}\"}}",
                batonly_box_setup::SETUP_RECORD_VERSION,
                completed,
                batonly_box_setup::SHARING_STEP_WORDS_VERSION,
                batonly_box_setup::SHARING_STEP_TICK
            )
        };
        let record = |completed: bool, agent: &str, words: &str| {
            record_with_program(completed, agent, words, Some("/opt/agents/codex"))
        };
        write_file(
            &root.join(SETUP_RECORD_FILE),
            &record(false, "claude-code", batonly_box_setup::SHARING_STEP_WORDS),
        );
        assert!(!record_at(&root).complete);
        write_file(
            &root.join(SETUP_RECORD_FILE),
            &record(true, "codex", batonly_box_setup::SHARING_STEP_WORDS),
        );
        assert_eq!(
            record_at(&root),
            BoxSetupRecord {
                complete: true,
                agent: Some("codex"),
                version: Some("0.180.0".to_owned()),
                needs_finish: false,
            }
        );
        // A completed record from before `program` is readable as legacy,
        // but not complete for boxed sharing.
        write_file(
            &root.join(SETUP_RECORD_FILE),
            &record_with_program(
                true,
                "claude-code",
                batonly_box_setup::SHARING_STEP_WORDS,
                None,
            ),
        );
        let legacy = record_at(&root);
        assert!(!legacy.complete);
        assert!(legacy.needs_finish);
        assert_eq!(legacy.agent, Some("claude-code"));
        assert_eq!(legacy.version, Some("0.180.0".to_owned()));
        // An invalid relative program path is likewise needing finish.
        write_file(
            &root.join(SETUP_RECORD_FILE),
            &record_with_program(
                true,
                "claude-code",
                batonly_box_setup::SHARING_STEP_WORDS,
                Some("relative/program"),
            ),
        );
        let invalid = record_at(&root);
        assert!(!invalid.complete);
        assert!(invalid.needs_finish);
        write_file(
            &root.join(SETUP_RECORD_FILE),
            &record(true, "codex", "stale words"),
        );
        assert!(!record_at(&root).complete);
        assert!(!record_at(&root).needs_finish);
        write_file(
            &root.join(SETUP_RECORD_FILE),
            &record(true, "other", batonly_box_setup::SHARING_STEP_WORDS),
        );
        assert!(!record_at(&root).complete);
        #[cfg(unix)]
        {
            let target = root.join("real-box-setup.json");
            write_file(
                &target,
                &record(true, "codex", batonly_box_setup::SHARING_STEP_WORDS),
            );
            let link = root.join(SETUP_RECORD_FILE);
            fs::remove_file(&link).unwrap();
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(!record_at(&root).complete);
        }
    }

    #[test]
    fn skills_adapter_lists_off_by_default_and_copies_only_switched_on() {
        let dir = tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let home = root.join("home");
        let claude = home.join(".claude");
        write_skill(&claude, "notes", "Take notes");
        write_skill(&claude, "calendar", "Plan the week");
        let data = root.join("data");
        let skills = DesktopSkills::with_env(&data, Some(home.clone()), Arc::new(|_| None));

        let rows = skills.list(AgentKind::ClaudeCode).unwrap();
        assert_eq!(
            rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
            ["calendar", "notes"]
        );
        assert!(rows.iter().all(|row| !row.enabled && row.available));
        assert_eq!(rows[0].label, "calendar");
        assert_eq!(rows[0].description, "Plan the week");
        assert!(!data.join("skills-switches").exists());

        skills
            .set_switched_on(AgentKind::ClaudeCode, "notes", true)
            .unwrap();
        let folder = skills.switched_on_folder(AgentKind::ClaudeCode).unwrap();
        assert_eq!(folder, data.join("switched-on").join("claude-code"));
        assert_eq!(names_in(&folder), ["notes"]);

        let rows = skills.list(AgentKind::ClaudeCode).unwrap();
        assert!(rows.iter().find(|row| row.name == "notes").unwrap().enabled);
        assert!(
            !rows
                .iter()
                .find(|row| row.name == "calendar")
                .unwrap()
                .enabled
        );

        // A skill that cannot be switched on is refused.
        assert!(matches!(
            skills.set_switched_on(AgentKind::ClaudeCode, "missing", true),
            Err(SkillsError::Refused(_))
        ));

        skills
            .set_switched_on(AgentKind::ClaudeCode, "notes", false)
            .unwrap();
        let folder = skills.switched_on_folder(AgentKind::ClaudeCode).unwrap();
        assert_eq!(names_in(&folder), Vec::<String>::new());
    }

    #[test]
    fn sign_in_adapter_uses_the_sharing_folder_and_never_returns_a_value() {
        let dir = tempdir().unwrap();
        let root = resolve_box_path(dir.path()).unwrap();
        let home = root.join("home");
        let real_settings = home.join(".claude");
        write_file(
            &real_settings.join(".credentials.json"),
            r#"{"token":"real-owner-signin"}"#,
        );
        let data = root.join("data");
        let programs = Arc::new(AgentPrograms::default());
        programs.record(AgentKind::ClaudeCode, root.join("bin/claude"));
        let folder = data
            .join(SHARING_ROOT_DIR)
            .join("claude-code")
            .join(OWNER_FRIEND_ID);
        let token = "FAKE-TOKEN-setup-adapter-4f9c";
        let launcher = Arc::new(FakeBoxLauncher::new().with_sign_in_marker(
            folder.join("signin").join(".credentials.json"),
            format!(
                r#"{{"claudeAiOauth":{{"accessToken":"{token}","refreshToken":"refresh-canary"}}}}"#
            ),
        ));
        let sign_in = DesktopSignIn::with_launcher(
            &data,
            Some(home.clone()),
            Arc::clone(&programs),
            Arc::clone(&launcher) as Arc<dyn BoxLauncher>,
        );

        assert_eq!(sign_in.state().unwrap(), SignInState::SignedOut);
        let state = sign_in.start().unwrap();
        assert_eq!(state, SignInState::SignedIn);

        let calls = launcher.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].agent, "claude-code");
        assert_eq!(calls[0].friend_folder, folder.join("work"));
        assert_eq!(calls[0].settings_home, folder.join("home"));

        // The provider validates the marker's shape and reports signed in.
        assert_eq!(sign_in.state().unwrap(), SignInState::SignedIn);

        // The real settings are untouched and the token is not in Batonly's
        // setup state or the sharing control folder.
        assert_eq!(
            fs::read_to_string(real_settings.join(".credentials.json")).unwrap(),
            r#"{"token":"real-owner-signin"}"#
        );
        let control = folder.join("control");
        for entry in fs::read_dir(&control).unwrap() {
            let bytes = fs::read(entry.unwrap().path()).unwrap_or_default();
            assert!(!String::from_utf8_lossy(&bytes).contains(token));
        }
    }

    #[test]
    fn sign_in_adapter_supports_the_codex_marker() {
        let dir = tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let home = root.join("home");
        let data = root.join("data");
        let programs = Arc::new(AgentPrograms::default());
        programs.record(AgentKind::Codex, root.join("bin/codex"));
        let folder = data
            .join(SHARING_ROOT_DIR)
            .join("codex")
            .join(OWNER_FRIEND_ID);
        let launcher = Arc::new(FakeBoxLauncher::new().with_sign_in_marker(
            folder.join("signin").join("codex").join("auth.json"),
            r#"{"tokens":{"access_token":"canary","refresh_token":"refresh-canary"}}"#,
        ));
        let sign_in = DesktopSignIn::with_launcher(
            &data,
            Some(home),
            programs,
            Arc::clone(&launcher) as Arc<dyn BoxLauncher>,
        );

        assert_eq!(sign_in.start().unwrap(), SignInState::SignedIn);
        let calls = launcher.calls();
        assert_eq!(calls[0].agent, "codex");
        assert_eq!(
            calls[0].settings_home,
            calls[0].friend_folder.parent().unwrap().join("home")
        );
        assert_eq!(sign_in.state().unwrap(), SignInState::SignedIn);
    }

    #[cfg(unix)]
    #[test]
    fn sign_in_status_requires_usable_tokens_for_both_agents() {
        use std::os::unix::fs::PermissionsExt as _;

        let cases = [
            (
                AgentKind::ClaudeCode,
                ".credentials.json",
                r#"{"claudeAiOauth":{"accessToken":"access","refreshToken":"refresh"}}"#,
                r#"{"claudeAiOauth":{"accessToken":"","refreshToken":""}}"#,
                r#"{"claudeAiOauth":{"accessToken":"access","refreshToken":""}}"#,
                "not-json",
            ),
            (
                AgentKind::Codex,
                "codex/auth.json",
                r#"{"tokens":{"access_token":"access","refresh_token":"refresh"}}"#,
                r#"{"tokens":{"access_token":"","refresh_token":""}}"#,
                r#"{"tokens":{"access_token":"access","refresh_token":""}}"#,
                "{\"tokens\":{}}",
            ),
        ];
        for (kind, marker_rel, valid, empty, partial, invalid) in cases {
            let dir = tempdir().unwrap();
            let root = fs::canonicalize(dir.path()).unwrap();
            let home = root.join("home");
            let data = root.join("data");
            let programs = Arc::new(AgentPrograms::default());
            programs.record(kind, root.join("bin").join(kind.id()));
            let launcher = Arc::new(FakeBoxLauncher::new());
            let sign_in = DesktopSignIn::with_launcher(
                &data,
                Some(home.clone()),
                programs,
                Arc::clone(&launcher) as Arc<dyn BoxLauncher>,
            );
            let marker = data
                .join(SHARING_ROOT_DIR)
                .join(kind.id())
                .join(OWNER_FRIEND_ID)
                .join("signin")
                .join(marker_rel);

            // Missing, empty, partial and invalid credentials all fail closed
            // to signed out, so the setup page keeps its Sign in action.
            assert_eq!(sign_in.state().unwrap(), SignInState::SignedOut, "{kind:?}");
            for content in [empty, partial, invalid] {
                write_file(&marker, content);
                fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
                assert_eq!(
                    sign_in.state().unwrap(),
                    SignInState::SignedOut,
                    "{kind:?}: {content}"
                );
            }

            write_file(&marker, valid);
            fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(sign_in.state().unwrap(), SignInState::SignedIn, "{kind:?}");

            let real = home
                .join(if kind == AgentKind::ClaudeCode {
                    ".claude"
                } else {
                    ".codex"
                })
                .join(marker.file_name().unwrap());
            write_file(&real, valid);
            fs::remove_file(&marker).unwrap();
            std::os::unix::fs::symlink(&real, &marker).unwrap();
            assert_eq!(sign_in.state().unwrap(), SignInState::SignedOut, "{kind:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn empty_sign_in_keeps_setup_on_sign_in_until_usable_for_both_agents() {
        use std::os::unix::fs::PermissionsExt as _;

        for (kind, marker_rel, empty, valid) in [
            (
                AgentKind::ClaudeCode,
                ".credentials.json",
                r#"{"claudeAiOauth":{"accessToken":"","refreshToken":""}}"#,
                r#"{"claudeAiOauth":{"accessToken":"access","refreshToken":"refresh"}}"#,
            ),
            (
                AgentKind::Codex,
                "codex/auth.json",
                r#"{"tokens":{"access_token":"","refresh_token":""}}"#,
                r#"{"tokens":{"access_token":"access","refresh_token":"refresh"}}"#,
            ),
        ] {
            let dir = tempdir().unwrap();
            let root = fs::canonicalize(dir.path()).unwrap();
            let home = root.join("home");
            let data = root.join("data");
            let programs = Arc::new(AgentPrograms::default());
            programs.record(kind, root.join("bin").join(kind.id()));
            let launcher = Arc::new(FakeBoxLauncher::new());
            let sign_in = Arc::new(DesktopSignIn::with_launcher(
                &data,
                Some(home),
                programs,
                Arc::clone(&launcher) as Arc<dyn BoxLauncher>,
            ));
            let finder = Arc::new(FakeFinder::new(Some(FoundAgent {
                kind,
                version: Some(
                    if kind == AgentKind::ClaudeCode {
                        "2.1.358"
                    } else {
                        "0.180.0"
                    }
                    .to_owned(),
                ),
                supported: true,
            })));
            let skills = Arc::new(FakeSkills::off(&[], root.join("skills-on")));
            let setup = SetupOnce::new(
                &data,
                finder,
                skills,
                Arc::clone(&sign_in) as Arc<dyn SignIn>,
            );
            setup
                .set_accepted(true, SHARING_STEP_WORDS_VERSION)
                .unwrap();

            let marker = data
                .join(SHARING_ROOT_DIR)
                .join(kind.id())
                .join(OWNER_FRIEND_ID)
                .join("signin")
                .join(marker_rel);
            write_file(&marker, empty);
            fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
            let view = setup.view();
            assert_eq!(view.sign_in.state, Some(SignInState::SignedOut), "{kind:?}");
            assert!(view.blockers.contains(&Blocker::SignInRequired), "{kind:?}");
            assert!(!view.can_continue, "{kind:?}");

            write_file(&marker, valid);
            fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
            let view = setup.view();
            assert_eq!(view.sign_in.state, Some(SignInState::SignedIn), "{kind:?}");
            assert!(
                !view.blockers.contains(&Blocker::SignInRequired),
                "{kind:?}"
            );
            assert!(view.can_continue, "{kind:?}");
        }
    }

    #[test]
    fn a_build_with_no_real_box_refuses_sign_in() {
        let dir = tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let programs = Arc::new(AgentPrograms::default());
        programs.record(AgentKind::ClaudeCode, root.join("bin/claude"));
        let sign_in = DesktopSignIn::with_launcher(
            &root,
            Some(root.join("home")),
            programs,
            Arc::new(NoRealBoxLauncher),
        );
        assert_eq!(sign_in.start().unwrap_err().code(), "no_real_box");
    }

    #[test]
    fn setup_flow_wires_the_real_skill_and_sign_in_adapters() {
        let dir = tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let home = root.join("home");
        write_skill(&home.join(".claude"), "notes", "Take notes");
        write_skill(&home.join(".claude"), "calendar", "Plan the week");
        let data = root.join("data");
        let programs = Arc::new(AgentPrograms::default());
        programs.record(AgentKind::ClaudeCode, root.join("bin/claude"));
        let folder = data
            .join(SHARING_ROOT_DIR)
            .join("claude-code")
            .join(OWNER_FRIEND_ID);
        let launcher = Arc::new(FakeBoxLauncher::new().with_sign_in_marker(
            folder.join("signin").join(".credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"setup-flow-canary","refreshToken":"refresh-canary"}}"#,
        ));
        let skills = Arc::new(DesktopSkills::with_env(
            &data,
            Some(home.clone()),
            Arc::new(|_| None),
        ));
        let sign_in = Arc::new(DesktopSignIn::with_launcher(
            &data,
            Some(home),
            Arc::clone(&programs),
            Arc::clone(&launcher) as Arc<dyn BoxLauncher>,
        ));
        let finder = Arc::new(FakeFinder::new(Some(found_claude("2.1.358"))));
        let setup = SetupOnce::new(
            &data,
            Arc::clone(&finder) as Arc<dyn AgentFinder>,
            Arc::clone(&skills) as Arc<dyn SetupSkills>,
            Arc::clone(&sign_in) as Arc<dyn SignIn>,
        );

        let view = setup.view();
        assert!(!view.complete);
        assert_eq!(
            view.blockers,
            vec![Blocker::NotAccepted, Blocker::SignInRequired]
        );
        assert_eq!(view.skills.len(), 2);
        assert!(view.skills.iter().all(|row| !row.enabled));

        setup.set_skill("notes", true).expect("switch on");
        setup
            .set_accepted(true, SHARING_STEP_WORDS_VERSION)
            .expect("accept");
        let view = setup.start_sign_in().expect("start sign-in");
        assert_eq!(view.sign_in.state, Some(SignInState::SignedIn));
        assert!(view.can_continue, "{view:?}");
        assert_eq!(view.blockers, Vec::<Blocker>::new());

        let done = setup.continue_setup().expect("continue");
        assert!(done.complete);
        let folder = data.join("switched-on").join("claude-code");
        assert_eq!(names_in(&folder), ["notes"]);
        let record = data.join(SETUP_RECORD_FILE);
        assert!(record.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                fs::metadata(&record).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn legacy_setup_finishes_without_reentering_sign_in_and_boxed_runtime_accepts_record() {
        let dir = tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let home = root.join("home");
        let bin = home.join(".local").join("bin").join("claude");
        write_fake_agent_program(&bin, "2.1.358 (Claude Code)");
        let data = root.join("data");
        let folder = data
            .join(SHARING_ROOT_DIR)
            .join("claude-code")
            .join(OWNER_FRIEND_ID);
        let marker = folder.join("signin").join(".credentials.json");
        write_file(
            &marker,
            r#"{"claudeAiOauth":{"accessToken":"existing-owner-signin","refreshToken":"refresh-canary"}}"#,
        );
        let legacy = serde_json::json!({
            "version": batonly_box_setup::SETUP_RECORD_VERSION,
            "completed": true,
            "agent": "claude-code",
            "agent_version": "2.1.358",
            "words_version": batonly_box_setup::SHARING_STEP_WORDS_VERSION,
            "words": batonly_box_setup::SHARING_STEP_WORDS,
            "tick": batonly_box_setup::SHARING_STEP_TICK,
        });
        write_file(&data.join(SETUP_RECORD_FILE), &legacy.to_string());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&data, fs::Permissions::from_mode(0o700)).unwrap();
            fs::set_permissions(
                data.join(SHARING_ROOT_DIR),
                fs::Permissions::from_mode(0o700),
            )
            .unwrap();
        }

        let programs = Arc::new(AgentPrograms::default());
        programs.record(AgentKind::ClaudeCode, bin.clone());
        let launcher = Arc::new(FakeBoxLauncher::new());
        let sign_in = Arc::new(DesktopSignIn::with_launcher(
            &data,
            Some(home.clone()),
            Arc::clone(&programs),
            Arc::clone(&launcher) as Arc<dyn BoxLauncher>,
        ));
        let skills = Arc::new(DesktopSkills::with_env(
            &data,
            Some(home),
            Arc::new(|_| None),
        ));
        let finder = Arc::new(
            FakeFinder::new(Some(found_claude("2.1.358")))
                .with_program(AgentKind::ClaudeCode, bin.clone()),
        );
        let setup = SetupOnce::new(
            &data,
            Arc::clone(&finder) as Arc<dyn AgentFinder>,
            Arc::clone(&skills) as Arc<dyn SetupSkills>,
            Arc::clone(&sign_in) as Arc<dyn SignIn>,
        );

        let before = record_at(&data);
        assert!(!before.complete, "{before:?}");
        assert!(before.needs_finish, "{before:?}");
        assert_eq!(before.agent, Some("claude-code"));
        let view = setup.view();
        assert!(!view.complete, "{view:?}");
        assert!(view.accepted, "{view:?}");
        assert!(view.can_continue, "{view:?}");
        assert_eq!(view.blockers, Vec::<Blocker>::new());

        let done = setup.continue_setup().expect("finish legacy setup");
        assert!(done.complete, "{done:?}");
        assert_eq!(launcher.calls().len(), 0, "no fresh sign-in launched");
        assert_eq!(
            fs::read_to_string(&marker).unwrap(),
            r#"{"claudeAiOauth":{"accessToken":"existing-owner-signin","refreshToken":"refresh-canary"}}"#
        );
        let after = record_at(&data);
        assert!(after.complete, "{after:?}");
        assert!(!after.needs_finish, "{after:?}");
        let raw: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(data.join(SETUP_RECORD_FILE)).unwrap())
                .unwrap();
        assert_eq!(raw["program"], bin.to_string_lossy().as_ref());
        // The connector's boxed runtime reads the rewritten record.
        let boxed = batonly_connector::box_paths::BoxPaths::new(&data)
            .load_setup()
            .expect("boxed runtime loads rewritten setup");
        assert_eq!(boxed.agent.id(), "claude-code");
        assert_eq!(boxed.program, bin);
    }

    #[test]
    fn a_release_adapter_with_no_real_box_never_signs_in() {
        let dir = tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let home = root.join("home");
        let programs = Arc::new(AgentPrograms::default());
        programs.record(AgentKind::ClaudeCode, root.join("bin/claude"));
        let skills = Arc::new(DesktopSkills::with_env(
            &root,
            Some(home.clone()),
            Arc::new(|_| None),
        ));
        let sign_in = Arc::new(DesktopSignIn::with_no_real_box(&root, Some(home), programs));
        let finder = Arc::new(FakeFinder::new(Some(found_claude("2.1.358"))));
        let setup = SetupOnce::new(
            root,
            finder,
            skills,
            Arc::clone(&sign_in) as Arc<dyn SignIn>,
        );
        setup.set_accepted(true, 1).unwrap();
        let view = setup.view();
        assert!(!view.complete);
        assert!(!view.can_continue);
        assert_eq!(view.sign_in.error.unwrap().code, "no_real_box");
        assert_eq!(setup.continue_setup().unwrap_err().code(), "no_real_box");
    }

    #[cfg(unix)]
    #[test]
    fn resolved_data_dir_follows_symlinked_data_folders() {
        use std::os::unix::fs::symlink;
        let dir = tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let real = root.join("real-data");
        fs::create_dir_all(&real).unwrap();
        let link = root.join("linked-data");
        symlink(&real, &link).unwrap();
        assert_eq!(resolve_box_path(&link).unwrap(), real);
    }

    #[cfg(unix)]
    #[test]
    fn the_finder_uses_the_merged_install_and_version_check() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let home = root.join("home");
        let bin = home.join(".local").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let program = bin.join("claude");
        std::fs::write(&program, "#!/bin/sh\necho '2.1.358 (Claude Code)'\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let finder = DesktopAgentFinder::with_dirs(root.join("scratch"), None, vec![bin.clone()]);
        let found = finder.find().unwrap().unwrap();
        assert_eq!(found.kind, AgentKind::ClaudeCode);
        assert_eq!(found.version.as_deref(), Some("2.1.358"));
        assert!(found.supported);

        // Older versions are found and reported as unsupported.
        std::fs::write(&program, "#!/bin/sh\necho '2.1.357 (Claude Code)'\n").unwrap();
        let found = finder.find().unwrap().unwrap();
        assert_eq!(found.version.as_deref(), Some("2.1.357"));
        assert!(!found.supported);
    }

    #[cfg(unix)]
    fn save_restart_record(record: &Path, kind: AgentKind, path: &Path) {
        write_file(
            record,
            &serde_json::json!({
                "version": batonly_box_setup::SETUP_RECORD_VERSION,
                "completed": true, "agent": kind.id(), "program": path,
                "words_version": SHARING_STEP_WORDS_VERSION,
                "words": batonly_box_setup::SHARING_STEP_WORDS,
                "tick": batonly_box_setup::SHARING_STEP_TICK,
            })
            .to_string(),
        );
    }

    #[cfg(unix)]
    #[test]
    fn restart_checks_the_saved_install_before_opening_the_sharing_folder() {
        use std::os::unix::fs::symlink;

        for (kind, name, marker, credentials) in [
            (
                AgentKind::ClaudeCode,
                "claude",
                ".credentials.json",
                r#"{"claudeAiOauth":{"accessToken":"access","refreshToken":"refresh"}}"#,
            ),
            (
                AgentKind::Codex,
                "codex",
                "codex/auth.json",
                r#"{"tokens":{"access_token":"access","refresh_token":"refresh"}}"#,
            ),
        ] {
            let dir = tempdir().unwrap();
            let root = fs::canonicalize(dir.path()).unwrap();
            let home = root.join("home");
            let data = root.join("data");
            let bin = home.join(".local/bin");
            let program = bin.join(name);
            let folder = data
                .join(SHARING_ROOT_DIR)
                .join(kind.id())
                .join(OWNER_FRIEND_ID);
            let sentinel = folder.join("signin/keep");
            write_file(&sentinel, "preserve");
            let launcher = Arc::new(
                FakeBoxLauncher::new()
                    .with_sign_in_marker(folder.join("signin").join(marker), credentials),
            );
            let programs = Arc::new(AgentPrograms::default());
            if kind == AgentKind::Codex {
                programs.record(AgentKind::ClaudeCode, bin.join("claude"));
            }
            let finder = Arc::new(DesktopAgentFinder::with_dirs_and_programs(
                root.join("scratch"),
                None,
                vec![bin.clone()],
                Arc::clone(&programs),
            ));
            let setup = SetupOnce::new(
                &data,
                finder.clone(),
                Arc::new(FakeSkills::off(&[], root.join("skills"))),
                Arc::new(DesktopSignIn::with_launcher(
                    &data,
                    Some(home.clone()),
                    programs,
                    launcher.clone(),
                )),
            );
            let record = data.join(SETUP_RECORD_FILE);
            let save = |path: &Path| save_restart_record(&record, kind, path);
            let rejected = |path: &Path| {
                save(path);
                assert_eq!(setup.view_with_sign_in().sign_in.state, None);
                assert_eq!(setup.re_sign_in().unwrap_err().code(), "program_missing");
                assert_eq!(fs::read_to_string(&sentinel).unwrap(), "preserve");
                assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
                assert_eq!(launcher.calls().len(), 0);
            };
            rejected(Path::new("relative"));
            rejected(&program);
            write_file(&program, "not executable");
            rejected(&program);
            fs::remove_file(&program).unwrap();
            let other = bin.join(if name == "claude" { "codex" } else { "claude" });
            write_fake_agent_program(&other, "other agent");
            rejected(&other);
            if kind == AgentKind::Codex {
                let denied = home.join(".codex/settings/codex");
                write_fake_agent_program(&denied, "denied");
                symlink(&denied, &program).unwrap();
                rejected(&program);
                fs::remove_file(&program).unwrap();
            }

            let target = home.join("versions").join(name);
            write_fake_agent_program(&target, "installed");
            symlink(&target, &program).unwrap();
            save(&program);
            let before = fs::read(&record).unwrap();
            assert_eq!(finder.saved_program(kind, &program), Some(target));
            assert_eq!(
                setup.view_with_sign_in().sign_in.state,
                Some(SignInState::SignedOut)
            );
            assert_eq!(
                setup.re_sign_in().unwrap().sign_in.state,
                Some(SignInState::SignedIn)
            );
            assert_eq!(
                setup.view_with_sign_in().sign_in.state,
                Some(SignInState::SignedIn)
            );
            assert_eq!(launcher.calls().len(), 1);
            assert_eq!(launcher.calls()[0].agent, kind.id());
            assert_eq!(fs::read(record).unwrap(), before);
        }
    }

    #[cfg(unix)]
    fn write_fake_agent_program(path: &Path, version_line: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("#!/bin/sh\necho '{version_line}'\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn both_agents_found_screen_and_sign_in_choose_claude() {
        use batonly_box_setup::AgentFinder as _;
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let home = root.join("home");
        let claude_bin = home.join(".local").join("bin");
        let codex_bin = home.join(".codex").join("bin");
        let claude = claude_bin.join("claude");
        let codex = codex_bin.join("codex");
        write_fake_agent_program(&claude, "2.1.358 (Claude Code)");
        write_fake_agent_program(&codex, "codex-cli 0.180.0");

        let data = root.join("data");
        let programs = Arc::new(AgentPrograms::default());
        let finder = DesktopAgentFinder::with_dirs_and_programs(
            root.join("scratch"),
            None,
            vec![claude_bin.clone(), codex_bin],
            Arc::clone(&programs),
        );
        let all = finder.find_all().unwrap();
        assert_eq!(all.len(), 2, "{all:?}");
        assert_eq!(all[0].kind, AgentKind::ClaudeCode);
        assert_eq!(all[1].kind, AgentKind::Codex);
        let chosen = finder.find().unwrap().unwrap();
        assert_eq!(chosen.kind, AgentKind::ClaudeCode);
        assert_eq!(programs.selected(), Some(AgentKind::ClaudeCode));
        assert_eq!(programs.program(AgentKind::ClaudeCode), Some(claude));

        let folder = data
            .join(SHARING_ROOT_DIR)
            .join("claude-code")
            .join(OWNER_FRIEND_ID);
        let launcher = Arc::new(FakeBoxLauncher::new().with_sign_in_marker(
            folder.join("signin").join(".credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"both-agents-claude-canary","refreshToken":"refresh-canary"}}"#,
        ));
        let sign_in = DesktopSignIn::with_launcher(
            &data,
            Some(home),
            Arc::clone(&programs),
            Arc::clone(&launcher) as Arc<dyn BoxLauncher>,
        );
        assert_eq!(sign_in.kind(), AgentKind::ClaudeCode);
        assert_eq!(sign_in.start().unwrap(), SignInState::SignedIn);
        let calls = launcher.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].agent, "claude-code");
        assert_eq!(calls[0].friend_folder, folder.join("work"));
    }

    #[cfg(unix)]
    #[test]
    fn codex_only_screen_and_sign_in_choose_codex() {
        use batonly_box_setup::AgentFinder as _;
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let home = root.join("home");
        let codex_bin = home.join(".codex").join("bin");
        let codex = codex_bin.join("codex");
        write_fake_agent_program(&codex, "codex-cli 0.180.0");

        let data = root.join("data");
        let programs = Arc::new(AgentPrograms::default());
        let finder = DesktopAgentFinder::with_dirs_and_programs(
            root.join("scratch"),
            None,
            vec![codex_bin],
            Arc::clone(&programs),
        );
        let chosen = finder.find().unwrap().unwrap();
        assert_eq!(chosen.kind, AgentKind::Codex);
        assert_eq!(programs.selected(), Some(AgentKind::Codex));
        assert_eq!(programs.program(AgentKind::Codex), Some(codex));

        let folder = data
            .join(SHARING_ROOT_DIR)
            .join("codex")
            .join(OWNER_FRIEND_ID);
        let launcher = Arc::new(FakeBoxLauncher::new().with_sign_in_marker(
            folder.join("signin").join("codex").join("auth.json"),
            r#"{"tokens":{"access_token":"codex-only-canary","refresh_token":"refresh-canary"}}"#,
        ));
        let sign_in = DesktopSignIn::with_launcher(
            &data,
            Some(home),
            programs,
            Arc::clone(&launcher) as Arc<dyn BoxLauncher>,
        );
        assert_eq!(sign_in.kind(), AgentKind::Codex);
        assert_eq!(sign_in.start().unwrap(), SignInState::SignedIn);
        let calls = launcher.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].agent, "codex");
        assert_eq!(calls[0].friend_folder, folder.join("work"));
    }

    #[cfg(unix)]
    #[test]
    fn the_finder_finds_codex_and_lists_both_agents() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let claude_bin = home.join(".local").join("bin");
        let codex_bin = home.join(".codex").join("bin");
        for bin in [&claude_bin, &codex_bin] {
            std::fs::create_dir_all(bin).unwrap();
        }
        let claude = claude_bin.join("claude");
        std::fs::write(&claude, "#!/bin/sh\necho '2.1.358 (Claude Code)'\n").unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        let codex = codex_bin.join("codex");
        std::fs::write(&codex, "#!/bin/sh\necho 'codex-cli 0.180.0'\n").unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
        let finder = DesktopAgentFinder::with_dirs(
            dir.path().join("scratch"),
            None,
            vec![claude_bin, codex_bin],
        );
        let all = finder.find_all().unwrap();
        assert_eq!(all.len(), 2, "{all:?}");
        assert_eq!(all[0].kind, AgentKind::ClaudeCode);
        assert_eq!(all[1].kind, AgentKind::Codex);
        assert_eq!(all[1].version.as_deref(), Some("0.180.0"));
        assert!(all[1].supported);
        // With only Codex installed, setup finds Codex.
        std::fs::remove_file(&claude).unwrap();
        let found = finder.find().unwrap().unwrap();
        assert_eq!(found.kind, AgentKind::Codex);
        assert_eq!(found.version.as_deref(), Some("0.180.0"));
        assert!(found.supported);
    }
}
