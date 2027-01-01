//! The boxed runtime seam: the connector's `[runtime] kind = "boxed"`
//! startup calls [`build_box_runtime`], and tests can attach an already
//! built [`BoxTasks`](crate::daemon::box_tasks::BoxTasks) through
//! [`box_adapter_from_tasks`].

use std::path::PathBuf;
use std::sync::Arc;

use batonly_sandbox::boxed::probe::ProbeAgent;

use crate::box_live::{BoxLiveConfig, LiveBox};
use crate::clock::SystemClock;
use crate::daemon::box_tasks::BoxTasks;
use crate::daemon::config::ConfigError;
use crate::runtime::RuntimeAdapter;
use crate::runtime::boxed::{BoxAdapter, BoxAdapterConfig};

pub use crate::runtime::boxed::BoxAdapter as BoxedAdapter;

/// Which box agent the setup completed for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxAgent {
    /// Claude Code.
    ClaudeCode,
    /// Codex.
    Codex,
}

impl BoxAgent {
    /// The kebab-case id stored in `box-setup.json` and folder names.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
        }
    }

    /// Parses a stored agent id.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "claude-code" => Some(Self::ClaudeCode),
            "codex" => Some(Self::Codex),
            _ => None,
        }
    }

    /// The shared probe agent.
    #[must_use]
    pub const fn probe_agent(self) -> ProbeAgent {
        match self {
            Self::ClaudeCode => ProbeAgent::ClaudeCode,
            Self::Codex => ProbeAgent::Codex,
        }
    }
}

/// Everything the boxed runtime needs, resolved from `box-setup.json` and
/// the connector's data folders.
#[derive(Debug, Clone)]
pub struct BoxRuntimeRequest {
    /// The connector's own data folder (`connector/box-tasks` lives here).
    pub connector_data_dir: PathBuf,
    /// The canonical box data folder (`~/.config/batonly` or a test folder).
    pub box_data_dir: PathBuf,
    /// The owner's real home folder the box denies.
    pub real_home: PathBuf,
    /// The setup record's agent.
    pub agent: BoxAgent,
    /// The setup record's absolute agent program path.
    pub program: PathBuf,
}

/// Build the box adapter over an existing task service (tests use a fake
/// runner and a fake probe gate around the same `BoxTasks`).
///
/// # Errors
///
/// [`ConfigError`] when the program path is not absolute.
pub fn box_adapter_from_tasks(
    tasks: Arc<BoxTasks>,
    request: &BoxRuntimeRequest,
) -> Result<Arc<dyn RuntimeAdapter>, ConfigError> {
    if !request.program.is_absolute() {
        return Err(ConfigError("box program path must be absolute".into()));
    }
    if !request.box_data_dir.is_absolute() {
        return Err(ConfigError("box data folder must be absolute".into()));
    }
    let config = BoxAdapterConfig {
        box_data_dir: request.box_data_dir.clone(),
        agent: request.agent.probe_agent(),
        program: Some(request.program.clone()),
    };
    Ok(Arc::new(BoxAdapter::from_tasks(tasks, config)))
}

/// Build the live boxed runtime for the connector's `[runtime] kind = "boxed"`.
///
/// # Errors
///
/// [`ConfigError`] when the live box adapters cannot be built or the setup
/// record's program is missing.
pub fn build_box_runtime(
    request: &BoxRuntimeRequest,
) -> Result<Arc<dyn RuntimeAdapter>, ConfigError> {
    if !request.program.is_absolute() || !request.program.is_file() {
        return Err(ConfigError("box_program_missing".into()));
    }
    if !request.real_home.is_absolute()
        || !request.box_data_dir.is_absolute()
        || !request.connector_data_dir.is_absolute()
    {
        return Err(ConfigError("box_setup_unreadable".into()));
    }
    let agent = request.agent.probe_agent();
    let (claude_program, codex_program) = match agent {
        ProbeAgent::ClaudeCode => (Some(request.program.clone()), None),
        ProbeAgent::Codex => (None, Some(request.program.clone())),
    };
    let live_config = BoxLiveConfig {
        real_home: request.real_home.clone(),
        data_dir: request.box_data_dir.clone(),
        friend_id: "owner".to_owned(),
        claude_program,
        codex_program,
        claude_home: None,
        codex_home: None,
        probe_helper_program: None,
    };
    let live = LiveBox::new(&live_config)
        .map_err(|error| ConfigError(format!("box runtime unavailable: {error}")))?;
    let state_dir = request
        .connector_data_dir
        .join("connector")
        .join("box-tasks");
    let tasks = BoxTasks::from_runner(state_dir, live.live_daemon_runner(), Arc::new(SystemClock))
        .with_probe_gate(live.both_product_probe_gate());
    box_adapter_from_tasks(Arc::new(tasks), request)
}
