//! One data folder for the Phase 3 box setup, shared by the app and the
//! connector.
//!
//! The owner's box setup files live in the app's data folder: by default
//! `~/.config/batonly` (or `$BATONLY_DATA_DIR` when set):
//!
//! - `box-setup.json` (completion record: agent, version, program);
//! - `sharing/` (sharing-only sign-in folders);
//! - `switched-on/<agent>/` (the clean switched-on skills folder);
//! - `skills-switches/<agent>.json` (which skills are switched on);
//! - `box-probes/` and `box-sessions/` (box probe reports and sessions).
//!
//! The connector's own state (`connector/`, task stores, box task history)
//! stays under the connector's data folder (`~/.config/batonly-provider` by
//! default). A connector set up on the default provider folder reads the
//! app's folder in place, so an owner who already set up and signed in under
//! the app does not sign in again and no file is duplicated or cleared. For
//! custom `--data-dir` folders (and tests), the connector folder is used as
//! given, unless it is already the app folder.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::box_skills::{AgentKind, BoxSkills};

/// The setup completion record under the box data folder.
pub const BOX_SETUP_FILE: &str = "box-setup.json";
/// Sharing-only sign-in folders.
pub const SHARING_ROOT_DIR: &str = "sharing";
/// The clean switched-on skills folder (`<root>/switched-on/<agent>`).
pub const SWITCHED_ON_DIR: &str = "switched-on";
/// The skills switches (`<root>/skills-switches/<agent>.json`).
pub const SKILLS_SWITCHES_DIR: &str = "skills-switches";
/// Probe reports and scratch workspaces.
pub const BOX_PROBES_DIR: &str = "box-probes";
/// Box task sessions.
pub const BOX_SESSIONS_DIR: &str = "box-sessions";
/// Working placeholder folder used by the box launcher template.
pub const BOX_PLACEHOLDER_DIR: &str = "box-placeholder";

/// The record format version written by the setup flow.
pub const SETUP_RECORD_VERSION: u32 = 1;
/// The most bytes the setup record may hold.
pub const MAX_SETUP_RECORD_BYTES: u64 = 64 * 1024;

/// The agent and program selected by the owner's completed box setup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoxSetup {
    /// Which agent program the setup is for (`claude-code` or `codex`).
    pub agent: AgentKind,
    /// The absolute installed program path recorded at completion.
    pub program: PathBuf,
    /// The agent version recorded at completion, when present.
    pub version: Option<String>,
}

/// The setup record as read for callers: complete, agent, version and program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupRecordInfo {
    /// Whether a valid completed setup record is present.
    pub complete: bool,
    /// The recorded agent, when complete.
    pub agent: Option<AgentKind>,
    /// The agent version recorded at completion, when present.
    pub version: Option<String>,
    /// The absolute installed program path, when present and valid.
    pub program: Option<PathBuf>,
}

/// Why the box setup record could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BoxSetupError {
    /// No completed setup record is present.
    #[error("box setup is not complete")]
    Missing,
    /// The record is a link, too large, unreadable or invalid.
    #[error("box setup record is unreadable")]
    Unreadable,
    /// The recorded agent is not one of the supported box agents.
    #[error("box agent is not supported")]
    AgentUnsupported,
    /// A completed record has no usable absolute program path.
    #[error("box program is missing")]
    ProgramMissing,
}

impl BoxSetupError {
    /// Stable machine code for logs and errors (never includes paths).
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Missing => "box_setup_missing",
            Self::Unreadable => "box_setup_unreadable",
            Self::AgentUnsupported => "box_agent_unsupported",
            Self::ProgramMissing => "box_program_missing",
        }
    }
}

#[derive(Deserialize)]
struct Record {
    version: u32,
    completed: bool,
    agent: String,
    #[serde(default)]
    agent_version: Option<String>,
    #[serde(default)]
    program: Option<String>,
}

/// Resolved box data folders for one connector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoxPaths {
    root: PathBuf,
}

impl BoxPaths {
    /// Paths rooted at `root` (the app data folder).
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The app data folder holding the box setup, sign-ins, skills and probes.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `<root>/box-setup.json`.
    #[must_use]
    pub fn setup_record(&self) -> PathBuf {
        self.root.join(BOX_SETUP_FILE)
    }

    /// `<root>/sharing`.
    #[must_use]
    pub fn sharing_root(&self) -> PathBuf {
        self.root.join(SHARING_ROOT_DIR)
    }

    /// The skills store rooted at `<root>`: switches at
    /// `<root>/skills-switches/<agent>.json` and the switched-on folder at
    /// `<root>/switched-on/<agent>`.
    #[must_use]
    pub fn skills_store(&self) -> BoxSkills {
        BoxSkills::new(&self.root)
    }

    /// `<root>/switched-on/<agent>`.
    #[must_use]
    pub fn switched_on_folder(&self, agent: AgentKind) -> PathBuf {
        self.skills_store().managed_folder(agent)
    }

    /// `<root>/box-probes`.
    #[must_use]
    pub fn probe_root(&self) -> PathBuf {
        self.root.join(BOX_PROBES_DIR)
    }

    /// `<root>/box-sessions`.
    #[must_use]
    pub fn sessions_root(&self) -> PathBuf {
        self.root.join(BOX_SESSIONS_DIR)
    }

    /// `<root>/box-placeholder`.
    #[must_use]
    pub fn placeholder_root(&self) -> PathBuf {
        self.root.join(BOX_PLACEHOLDER_DIR)
    }

    /// Reads the setup record without requiring a program path (UI/readers);
    /// a missing or invalid record reads as not complete.
    #[must_use]
    pub fn read_setup_record(&self) -> SetupRecordInfo {
        match self.load_setup() {
            Ok(setup) => SetupRecordInfo {
                complete: true,
                agent: Some(setup.agent),
                version: setup.version,
                program: Some(setup.program),
            },
            Err(_) => self.read_setup_record_partial(),
        }
    }

    fn read_setup_record_partial(&self) -> SetupRecordInfo {
        let none = SetupRecordInfo {
            complete: false,
            agent: None,
            version: None,
            program: None,
        };
        let path = self.setup_record();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            return none;
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_SETUP_RECORD_BYTES {
            return none;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            return none;
        };
        let Ok(record) = serde_json::from_str::<Record>(&text) else {
            return none;
        };
        if record.version != SETUP_RECORD_VERSION || !record.completed {
            return none;
        }
        let Some(agent) = parse_agent(&record.agent) else {
            return none;
        };
        let version = record
            .agent_version
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty() && v.len() <= 64)
            .map(str::to_owned);
        let program = record
            .program
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty() && p.len() <= 4096 && !p.chars().any(char::is_control))
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file()));
        SetupRecordInfo {
            complete: true,
            agent: Some(agent),
            version,
            program,
        }
    }

    /// Reads and validates `box-setup.json`, requiring the program path.
    ///
    /// # Errors
    ///
    /// [`BoxSetupError`] with a stable code; fail closed.
    pub fn load_setup(&self) -> Result<BoxSetup, BoxSetupError> {
        let path = self.setup_record();
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(BoxSetupError::Missing);
            }
            Err(_) => return Err(BoxSetupError::Unreadable),
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_SETUP_RECORD_BYTES {
            return Err(BoxSetupError::Unreadable);
        }
        let text = std::fs::read_to_string(&path).map_err(|_| BoxSetupError::Unreadable)?;
        let record: Record = serde_json::from_str(&text).map_err(|_| BoxSetupError::Unreadable)?;
        if record.version != SETUP_RECORD_VERSION || !record.completed {
            return Err(BoxSetupError::Unreadable);
        }
        let agent = parse_agent(&record.agent).ok_or(BoxSetupError::AgentUnsupported)?;
        let program = record
            .program
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty() && p.len() <= 4096)
            .filter(|p| !p.chars().any(char::is_control))
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or(BoxSetupError::ProgramMissing)?;
        let program_meta =
            std::fs::metadata(&program).map_err(|_| BoxSetupError::ProgramMissing)?;
        if !program_meta.is_file() {
            return Err(BoxSetupError::ProgramMissing);
        }
        let version = record
            .agent_version
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty() && v.len() <= 64)
            .map(str::to_owned);
        Ok(BoxSetup {
            agent,
            program,
            version,
        })
    }
}

fn parse_agent(value: &str) -> Option<AgentKind> {
    match value.trim().to_ascii_lowercase().as_str() {
        "claude-code" | "claude_code" | "claude" => Some(AgentKind::ClaudeCode),
        "codex" => Some(AgentKind::Codex),
        _ => None,
    }
}

fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

fn any_box_state(dir: &Path) -> bool {
    [
        BOX_SETUP_FILE,
        SHARING_ROOT_DIR,
        SKILLS_SWITCHES_DIR,
        SWITCHED_ON_DIR,
        BOX_PROBES_DIR,
        BOX_SESSIONS_DIR,
    ]
    .iter()
    .any(|name| dir.join(name).exists())
}

/// Resolves the box data folder with all inputs given (tests).
///
/// `data_dir_env` is `$BATONLY_DATA_DIR`, `home` the user's home folder and
/// `connector_data_dir` the connector's folder. Canonical root is the app's
/// `~/.config/batonly`; a default connector folder (`~/.config/batonly-provider`)
/// reads it in place, keeping the legacy provider folder only when it holds
/// box state and the app folder has none (read-only fallback; nothing is
/// moved, copied over, or cleared). Custom connector folders stay as given.
#[must_use]
pub fn box_data_dir_in(
    connector_data_dir: &Path,
    data_dir_env: Option<OsString>,
    home: Option<&Path>,
) -> PathBuf {
    let connector = absolute(connector_data_dir);
    if let Some(dir) = data_dir_env.filter(|v| !v.is_empty()) {
        return absolute(Path::new(&dir));
    }
    let Some(home) = home.filter(|h| h.is_absolute()) else {
        return connector;
    };
    let app = home.join(".config").join("batonly");
    let provider = home.join(".config").join("batonly-provider");
    if connector == app {
        return app;
    }
    if connector == provider {
        if any_box_state(&app) {
            return app;
        }
        if any_box_state(&provider) {
            return provider;
        }
        return app;
    }
    connector
}

/// Resolves the canonical box data root for `connector_data_dir`.
#[must_use]
pub fn resolve_box_root(connector_data_dir: &Path) -> PathBuf {
    box_data_dir(connector_data_dir)
}

/// Reads `box-setup.json` under the canonical box data root in a
/// UI-friendly shape: `{complete, agent, version, program}`.
#[must_use]
pub fn read_setup_record(box_root: &Path) -> SetupRecordInfo {
    BoxPaths::new(box_root).read_setup_record()
}

/// Resolves the box data folder from the current process environment.
#[must_use]
pub fn box_data_dir(connector_data_dir: &Path) -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    box_data_dir_in(
        connector_data_dir,
        std::env::var_os("BATONLY_DATA_DIR"),
        home.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn setup_json(program: &str) -> String {
        format!(
            "{{\"version\":1,\"completed\":true,\"agent\":\"claude-code\",\"agent_version\":\"2.1.358\",\"program\":{}}}",
            serde_json::Value::String(program.to_owned())
        )
    }

    #[test]
    fn default_provider_reads_app_folder_in_place_and_never_duplicates() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let app = home.join(".config/batonly");
        let provider = home.join(".config/batonly-provider");
        let bin = home.join("bin/claude");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::write(&bin, "#!/bin/sh\n").unwrap();
        fs::create_dir_all(app.join("sharing/claude-code/owner")).unwrap();
        fs::create_dir_all(app.join("switched-on/claude-code")).unwrap();
        fs::write(
            app.join("box-setup.json"),
            setup_json(bin.to_str().unwrap()),
        )
        .unwrap();

        let root = box_data_dir_in(&provider, None, Some(home));
        assert_eq!(root, app);
        let paths = BoxPaths::new(root);
        let setup = paths.load_setup().unwrap();
        assert_eq!(setup.agent, AgentKind::ClaudeCode);
        assert_eq!(setup.program, bin);
        assert_eq!(paths.sharing_root(), app.join("sharing"));
        assert_eq!(
            paths.switched_on_folder(AgentKind::ClaudeCode),
            app.join("switched-on/claude-code")
        );
        assert_eq!(paths.probe_root(), app.join("box-probes"));
        // Nothing was copied or moved into the provider folder.
        assert!(!provider.exists());
    }

    #[test]
    fn legacy_provider_box_state_is_read_only_when_app_has_none() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let app = home.join(".config/batonly");
        let provider = home.join(".config/batonly-provider");
        fs::create_dir_all(provider.join("sharing")).unwrap();
        assert_eq!(box_data_dir_in(&provider, None, Some(home)), provider);
        fs::create_dir_all(&app).unwrap();
        // Existing app state wins once present; provider stays untouched.
        fs::create_dir_all(app.join("switched-on")).unwrap();
        assert_eq!(box_data_dir_in(&provider, None, Some(home)), app);
        assert!(provider.join("sharing").exists());
    }

    #[test]
    fn env_override_and_custom_folders_are_kept() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let custom = home.join("custom");
        assert_eq!(
            box_data_dir_in(&custom, None, Some(home)),
            absolute(&custom)
        );
        let env = home.join("shared");
        assert_eq!(
            box_data_dir_in(&custom, Some(env.clone().into_os_string()), Some(home)),
            absolute(&env)
        );
    }

    #[test]
    fn record_fails_closed_on_missing_unreadable_and_missing_program() {
        let d = tempfile::tempdir().unwrap();
        let paths = BoxPaths::new(d.path());
        assert_eq!(paths.load_setup().unwrap_err(), BoxSetupError::Missing);

        fs::write(
            paths.setup_record(),
            "{\"version\":1,\"completed\":true,\"agent\":\"claude-code\",\"agent_version\":\"2.1.358\"}",
        )
        .unwrap();
        assert_eq!(
            paths.load_setup().unwrap_err(),
            BoxSetupError::ProgramMissing
        );

        fs::write(
            paths.setup_record(),
            "{\"version\":1,\"completed\":false,\"agent\":\"codex\"}",
        )
        .unwrap();
        assert_eq!(paths.load_setup().unwrap_err(), BoxSetupError::Unreadable);

        fs::write(
            paths.setup_record(),
            setup_json("/definitely/not/a/real/program"),
        )
        .unwrap();
        assert_eq!(
            paths.load_setup().unwrap_err(),
            BoxSetupError::ProgramMissing
        );

        let bad_agent = format!(
            "{{\"version\":1,\"completed\":true,\"agent\":\"other\",\"program\":\"/bin/sh\"}}"
        );
        fs::write(paths.setup_record(), bad_agent).unwrap();
        assert_eq!(
            paths.load_setup().unwrap_err(),
            BoxSetupError::AgentUnsupported
        );
    }

    #[test]
    fn record_and_links_fail_closed() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let d = tempfile::tempdir().unwrap();
            let paths = BoxPaths::new(d.path());
            let target = d.path().join("real.json");
            fs::write(&target, setup_json("/bin/sh")).unwrap();
            symlink(&target, paths.setup_record()).unwrap();
            assert_eq!(paths.load_setup().unwrap_err(), BoxSetupError::Unreadable);
        }
    }
}
