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
use crate::runtime::acp::find;

/// Check the actual selected program in an isolated version-check home.
///
/// # Errors
///
/// Refuses missing, disallowed, unreadable and unrecognized installations.
pub fn boxed_version(agent: find::Agent, program: &Path, scratch: &Path) -> Result<String, String> {
    let unavailable = || "Batonly couldn't check your agent. Check it and try again.".to_owned();
    if !program.is_absolute()
        || !program.is_file()
        || (agent == find::Agent::Codex && !find::codex_program_path_allowed(program))
    {
        return Err(unavailable());
    }
    batonly_relay_client::device_dir::private_dir(scratch).map_err(|_| unavailable())?;
    find::read_version_for(agent, program, scratch, find::VERSION_WAIT)
        .ok()
        .and_then(|(version, eligible)| eligible.then_some(version))
        .ok_or_else(unavailable)
}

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
    /// The saved sharing acknowledgement needs to be renewed.
    #[error("review the current sharing warning in setup")]
    ConsentRequired,
    /// A box data folder or environment path is unsafe (relative, a link,
    /// another owner's, group/other writable, or outside the box root).
    #[error("box data folder is invalid")]
    PathUnsafe,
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
            Self::ConsentRequired => "box_consent_required",
            Self::PathUnsafe => "box_data_dir_invalid",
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

    /// Validates the box root and its known subfolders (canonical, no
    /// symlinks, contained, owner and safe modes).
    ///
    /// # Errors
    ///
    /// [`BoxSetupError::PathUnsafe`] when any path is unsafe.
    pub fn validate(&self) -> Result<PathBuf, BoxSetupError> {
        validate_box_root(&self.root)
    }

    /// Reads the setup record without requiring a program path (UI/readers);
    /// a missing or invalid record reads as not complete.
    #[must_use]
    pub fn read_setup_record(&self) -> SetupRecordInfo {
        if self.validate().is_err() {
            return SetupRecordInfo {
                complete: false,
                agent: None,
                version: None,
                program: None,
            };
        }
        match self.load_ready_setup() {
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
        // load_setup already rejected this program. Never recover an invalid
        // or disallowed path with a weaker metadata-only check.
        SetupRecordInfo {
            complete: true,
            agent: Some(agent),
            version,
            program: None,
        }
    }

    /// Check the recorded program and the current warning for readiness.
    ///
    /// # Errors
    ///
    /// Returns a setup error for a missing program or outdated acknowledgement.
    pub(crate) fn load_ready_setup(&self) -> Result<BoxSetup, BoxSetupError> {
        let setup = self.load_setup()?;
        if !batonly_box_setup::sharing_acknowledged(&self.root, setup.agent.id(), &setup.program) {
            return Err(BoxSetupError::ConsentRequired);
        }
        Ok(setup)
    }

    /// Reads and validates `box-setup.json`, requiring the program path.
    ///
    /// # Errors
    ///
    /// [`BoxSetupError`] with a stable code; fail closed.
    pub fn load_setup(&self) -> Result<BoxSetup, BoxSetupError> {
        let canonical_root = self.validate()?;
        if !canonical_root.exists() {
            return Err(BoxSetupError::Missing);
        }
        let path = canonical_root.join(BOX_SETUP_FILE);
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
        let program_real =
            std::fs::canonicalize(&program).map_err(|_| BoxSetupError::ProgramMissing)?;
        let program_meta =
            std::fs::metadata(&program_real).map_err(|_| BoxSetupError::ProgramMissing)?;
        if !program_meta.is_file() {
            return Err(BoxSetupError::ProgramMissing);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if program_meta.permissions().mode() & 0o111 == 0 {
                return Err(BoxSetupError::ProgramMissing);
            }
        }
        #[cfg(not(unix))]
        let _ = &program_meta;
        if agent == AgentKind::Codex && !find::codex_program_path_allowed(&program) {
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

#[cfg(unix)]
fn check_owner_only(meta: &std::fs::Metadata) -> Result<(), BoxSetupError> {
    use std::os::unix::fs::MetadataExt as _;
    use std::os::unix::fs::PermissionsExt as _;
    let me = rustix::process::geteuid().as_raw();
    if meta.uid() != me || meta.permissions().mode() & 0o022 != 0 {
        return Err(BoxSetupError::PathUnsafe);
    }
    Ok(())
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn check_owner_only(_meta: &std::fs::Metadata) -> Result<(), BoxSetupError> {
    Ok(())
}

fn canonical_existing_dir(path: &Path) -> Result<PathBuf, BoxSetupError> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| BoxSetupError::PathUnsafe)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(BoxSetupError::PathUnsafe);
    }
    check_owner_only(&meta)?;
    let canonical = std::fs::canonicalize(path).map_err(|_| BoxSetupError::PathUnsafe)?;
    if !canonical.is_dir() {
        return Err(BoxSetupError::PathUnsafe);
    }
    Ok(canonical)
}

fn canonical_maybe_missing(path: &Path) -> Result<PathBuf, BoxSetupError> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => canonical_existing_dir(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let absolute = std::path::absolute(path).map_err(|_| BoxSetupError::PathUnsafe)?;
            // Refuse a link on the last existing component of the path.
            let mut cur = absolute.as_path();
            while let Some(parent) = cur.parent() {
                if std::fs::symlink_metadata(parent).is_ok() {
                    let real =
                        std::fs::canonicalize(parent).map_err(|_| BoxSetupError::PathUnsafe)?;
                    let rest = absolute
                        .strip_prefix(parent)
                        .map_err(|_| BoxSetupError::PathUnsafe)?;
                    return Ok(real.join(rest));
                }
                cur = parent;
            }
            Ok(absolute)
        }
        Err(_) => Err(BoxSetupError::PathUnsafe),
    }
}

/// Checks one existing entry under the box root: not a link, owned by this
/// user, not group/other writable, and its canonical path is inside `root`.
fn check_child(root: &Path, path: &Path, want_dir: bool) -> Result<(), BoxSetupError> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(BoxSetupError::PathUnsafe),
    };
    if meta.file_type().is_symlink() {
        return Err(BoxSetupError::PathUnsafe);
    }
    if want_dir && !meta.is_dir() {
        return Err(BoxSetupError::PathUnsafe);
    }
    check_owner_only(&meta)?;
    let canonical = std::fs::canonicalize(path).map_err(|_| BoxSetupError::PathUnsafe)?;
    if !canonical.starts_with(root) || canonical == root {
        return Err(BoxSetupError::PathUnsafe);
    }
    Ok(())
}

fn validate_box_root(root: &Path) -> Result<PathBuf, BoxSetupError> {
    let canonical = canonical_maybe_missing(root)?;
    match std::fs::symlink_metadata(&canonical) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(BoxSetupError::PathUnsafe);
            }
            check_owner_only(&meta)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(canonical),
        Err(_) => return Err(BoxSetupError::PathUnsafe),
    }
    for dir in [
        SHARING_ROOT_DIR,
        SWITCHED_ON_DIR,
        SKILLS_SWITCHES_DIR,
        BOX_PROBES_DIR,
        BOX_SESSIONS_DIR,
        BOX_PLACEHOLDER_DIR,
    ] {
        check_child(&canonical, &canonical.join(dir), true)?;
    }
    for agent in ["claude-code", "codex"] {
        check_child(
            &canonical,
            &canonical.join(SHARING_ROOT_DIR).join(agent),
            true,
        )?;
        check_child(
            &canonical,
            &canonical.join(SHARING_ROOT_DIR).join(agent).join("owner"),
            true,
        )?;
        check_child(
            &canonical,
            &canonical.join(SWITCHED_ON_DIR).join(agent),
            true,
        )?;
        check_child(
            &canonical,
            &canonical
                .join(SKILLS_SWITCHES_DIR)
                .join(format!("{agent}.json")),
            false,
        )?;
    }
    Ok(canonical)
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
///
/// # Errors
///
/// [`BoxSetupError::PathUnsafe`] when `$BATONLY_DATA_DIR` is relative,
/// missing, a symlink, another owner's or unsafe, or when the resolved box
/// root or one of its known subfolders is a symlink, escapes the root, has
/// an unsafe owner/mode, or is not a directory.
pub fn box_data_dir_in(
    connector_data_dir: &Path,
    data_dir_env: Option<OsString>,
    home: Option<&Path>,
) -> Result<PathBuf, BoxSetupError> {
    let connector = absolute(connector_data_dir);
    let home = home.filter(|h| h.is_absolute());
    let mut env = data_dir_env.filter(|v| !v.is_empty());
    if let Some(dir) = env.as_ref() {
        let p = PathBuf::from(dir);
        if !p.is_absolute() {
            return Err(BoxSetupError::PathUnsafe);
        }
        // The installed service used to set BATONLY_DATA_DIR to the
        // connector's own state folder (`~/.config/batonly-provider`). That
        // is not a box data folder: ignore the old collision and resolve the
        // canonical app folder below, still validating it as usual. Any other
        // absolute env value remains a box root override and is validated.
        if let Some(home) = home {
            let provider = home.join(".config").join("batonly-provider");
            let same_lexically = absolute(&p) == absolute(&provider);
            let same_canonically = p.exists()
                && provider.exists()
                && std::fs::canonicalize(&p).ok() == std::fs::canonicalize(&provider).ok();
            if same_lexically || same_canonically {
                env = None;
            }
        }
    }
    if let Some(dir) = env {
        return canonical_existing_dir(Path::new(&dir));
    }
    let Some(home) = home else {
        return Ok(connector);
    };
    let app = home.join(".config").join("batonly");
    let provider = home.join(".config").join("batonly-provider");
    if connector == app {
        return validate_box_root(&app);
    }
    if connector == provider {
        let app_state = any_box_state(&app);
        let provider_state = !app_state && any_box_state(&provider);
        if app_state || !provider_state {
            return validate_box_root(&app);
        }
        return validate_box_root(&provider);
    }
    validate_box_root(&connector)
}

/// Resolves the canonical box data root for `connector_data_dir`.
///
/// # Errors
///
/// [`BoxSetupError::PathUnsafe`] for an invalid `$BATONLY_DATA_DIR` or an
/// unsafe box root (relative, symlink, wrong owner, group/other writable or
/// escaping path).
pub fn resolve_box_root(connector_data_dir: &Path) -> Result<PathBuf, BoxSetupError> {
    box_data_dir(connector_data_dir)
}

/// Check the recorded installation for the desktop sharing picker. Keep the
/// saved agent and consent visible, but withhold the program when setup must
/// be finished again. Unlike the structural reader this runs `--version`.
#[must_use]
pub fn read_setup_record(box_root: &Path) -> SetupRecordInfo {
    let mut info = BoxPaths::new(box_root).read_setup_record();
    if let (Some(kind), Some(program)) = (info.agent, info.program.as_ref()) {
        let agent = match kind {
            AgentKind::ClaudeCode => find::Agent::ClaudeCode,
            AgentKind::Codex => find::Agent::Codex,
        };
        let scratch = box_root.join("agent-version-check");
        if let Ok(version) = boxed_version(agent, program, &scratch) {
            info.version = Some(version);
        } else {
            info.program = None;
        }
    }
    info
}

/// Resolves the box data folder from the current process environment.
///
/// # Errors
///
/// [`BoxSetupError::PathUnsafe`] for an invalid `$BATONLY_DATA_DIR` or an
/// unsafe box root.
pub fn box_data_dir(connector_data_dir: &Path) -> Result<PathBuf, BoxSetupError> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    box_data_dir_in(
        connector_data_dir,
        std::env::var_os("BATONLY_DATA_DIR"),
        home.as_deref(),
    )
}

// Phase 3 boxed runtime is supported on macOS and Linux only; its box
// folder security tests use Unix ownership/mode rules, so Windows skips them.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;

    fn tighten_fixture(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let Ok(meta) = fs::symlink_metadata(path) else {
                return;
            };
            if meta.file_type().is_symlink() {
                return;
            }
            let mode = if meta.is_dir() || meta.permissions().mode() & 0o111 != 0 {
                0o755
            } else {
                0o600
            };
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
            if meta.is_dir()
                && let Ok(entries) = fs::read_dir(path)
            {
                for entry in entries.flatten() {
                    tighten_fixture(&entry.path());
                }
            }
        }
        #[cfg(not(unix))]
        let _ = path;
    }

    fn setup_json(program: &str) -> String {
        serde_json::json!({
            "version":1, "completed":true, "agent":"claude-code", "agent_version":"2.1.358", "program":program,
            "words_version":batonly_box_setup::SHARING_STEP_WORDS_VERSION,
            "words":batonly_box_setup::SHARING_STEP_WORDS,
            "tick":batonly_box_setup::SHARING_STEP_TICK
        }).to_string()
    }

    #[test]
    fn live_version_check_accepts_updates_refuses_wrong_banner_and_recovers_in_place() {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let scratch = root.join("scratch");
        let program = root.join("codex");
        let install = |banner: &str| {
            fs::write(&program, format!(
                "#!/bin/sh\n[ \"$1\" = --version ] && [ -n \"$CODEX_HOME\" ] && [ -z \"$CLAUDE_CONFIG_DIR\" ] || exit 1\necho '{banner}'\n"
            )).unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        };
        let check = || boxed_version(find::Agent::Codex, &program, &scratch);
        install("codex-cli 0.180.0");
        assert_eq!(check().unwrap(), "0.180.0");
        install("codex-cli 0.181.0");
        assert_eq!(check().unwrap(), "0.181.0");
        for banner in ["codex-cli 0.180.0-beta", "other 0.180.0", "unknown"] {
            install(banner);
            let reason = check().unwrap_err();
            assert_eq!(
                reason,
                "Batonly couldn't check your agent. Check it and try again."
            );
            assert!(!reason.contains(root.to_str().unwrap()));
        }
        fs::remove_file(&program).unwrap();
        assert!(check().is_err());
        install("codex-cli 0.180.0");
        assert_eq!(check().unwrap(), "0.180.0");
    }

    #[test]
    fn sharing_picker_keeps_saved_agent_but_withholds_an_ineligible_program() {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        tighten_fixture(&root);
        let program = root.join("claude");
        let record = root.join(BOX_SETUP_FILE);
        let original = setup_json(program.to_str().unwrap());
        fs::write(&record, &original).unwrap();
        fs::write(&program, "#!/bin/sh\necho '2.1.358 (Claude Code)'\n").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(read_setup_record(&root).program.as_ref(), Some(&program));
        fs::write(&program, "#!/bin/sh\necho '2.1.359 (Claude Code)'\n").unwrap();
        let updated = read_setup_record(&root);
        assert!(updated.complete);
        assert_eq!(updated.agent, Some(AgentKind::ClaudeCode));
        assert_eq!(updated.program.as_ref(), Some(&program));
        assert_eq!(updated.version.as_deref(), Some("2.1.359"));
        let paths = BoxPaths::new(&root);
        assert!(paths.load_ready_setup().is_ok());
        let mut stale: serde_json::Value = serde_json::from_str(&original).unwrap();
        stale["words_version"] = serde_json::json!(1);
        fs::write(&record, stale.to_string()).unwrap();
        assert_eq!(
            paths.load_ready_setup(),
            Err(BoxSetupError::ConsentRequired)
        );
        assert!(paths.read_setup_record().program.is_none());
        assert!(read_setup_record(&root).program.is_none());
        fs::write(&record, &original).unwrap();
        fs::remove_file(program).unwrap();
        assert!(read_setup_record(&root).program.is_none());
        assert_eq!(fs::read_to_string(record).unwrap(), original);
    }

    #[test]
    fn default_provider_reads_app_folder_in_place_and_never_duplicates() {
        let d = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(d.path()).unwrap();
        let app = home.join(".config/batonly");
        let provider = home.join(".config/batonly-provider");
        let bin = home.join("bin/claude");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::write(&bin, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::create_dir_all(app.join("sharing/claude-code/owner")).unwrap();
        fs::create_dir_all(app.join("switched-on/claude-code")).unwrap();
        fs::write(
            app.join("box-setup.json"),
            setup_json(bin.to_str().unwrap()),
        )
        .unwrap();
        tighten_fixture(&home);

        let root = box_data_dir_in(&provider, None, Some(home.as_path())).unwrap();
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
        let home = std::fs::canonicalize(d.path()).unwrap();
        let app = home.join(".config/batonly");
        let provider = home.join(".config/batonly-provider");
        fs::create_dir_all(provider.join("sharing")).unwrap();
        tighten_fixture(&home);
        assert_eq!(
            box_data_dir_in(&provider, None, Some(home.as_path())).unwrap(),
            provider
        );
        fs::create_dir_all(&app).unwrap();
        // Existing app state wins once present; provider stays untouched.
        fs::create_dir_all(app.join("switched-on")).unwrap();
        tighten_fixture(&home);
        assert_eq!(
            box_data_dir_in(&provider, None, Some(home.as_path())).unwrap(),
            app
        );
        assert!(provider.join("sharing").exists());
    }

    #[test]
    fn env_override_and_custom_folders_are_kept() {
        let d = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(d.path()).unwrap();
        let custom = home.join("custom");
        assert_eq!(
            box_data_dir_in(&custom, None, Some(home.as_path())).unwrap(),
            absolute(&custom)
        );
        let env = home.join("shared");
        fs::create_dir_all(&env).unwrap();
        tighten_fixture(&home);
        assert_eq!(
            box_data_dir_in(
                &custom,
                Some(env.clone().into_os_string()),
                Some(home.as_path())
            )
            .unwrap(),
            fs::canonicalize(&env).unwrap()
        );
    }

    #[test]
    fn record_fails_closed_on_missing_unreadable_and_missing_program() {
        let d = tempfile::tempdir().unwrap();
        tighten_fixture(d.path());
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

        let bad_agent =
            "{\"version\":1,\"completed\":true,\"agent\":\"other\",\"program\":\"/bin/sh\"}";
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
            tighten_fixture(d.path());
            symlink(&target, paths.setup_record()).unwrap();
            assert_eq!(paths.load_setup().unwrap_err(), BoxSetupError::Unreadable);
        }
    }
    #[test]
    fn invalid_env_and_symlinked_paths_fail_closed() {
        let d = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(d.path()).unwrap();
        let custom = home.join("custom");
        fs::create_dir_all(&custom).unwrap();

        // Relative BATONLY_DATA_DIR is refused.
        assert_eq!(
            box_data_dir_in(
                &custom,
                Some(std::ffi::OsString::from("relative/box")),
                Some(home.as_path()),
            )
            .unwrap_err(),
            BoxSetupError::PathUnsafe
        );
        // Missing env folder is refused.
        assert_eq!(
            box_data_dir_in(
                &custom,
                Some(home.join("missing").into_os_string()),
                Some(home.as_path()),
            )
            .unwrap_err(),
            BoxSetupError::PathUnsafe
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let real = home.join("real-env");
            fs::create_dir_all(&real).unwrap();
            tighten_fixture(&home);
            let link = home.join("linked-env");
            symlink(&real, &link).unwrap();
            assert_eq!(
                box_data_dir_in(&custom, Some(link.into_os_string()), Some(home.as_path()),)
                    .unwrap_err(),
                BoxSetupError::PathUnsafe
            );

            // Symlinked box root is refused.
            let real_root = home.join("real-root");
            fs::create_dir_all(&real_root).unwrap();
            tighten_fixture(&home);
            let linked_root = home.join("linked-root");
            symlink(&real_root, &linked_root).unwrap();
            assert_eq!(
                BoxPaths::new(&linked_root).validate().unwrap_err(),
                BoxSetupError::PathUnsafe
            );

            // Symlinked subfolders (sharing, skills, probes) are refused.
            for sub in ["sharing", "switched-on", "box-probes"] {
                let root = home.join(format!("root-{sub}"));
                fs::create_dir_all(&root).unwrap();
                let target = home.join(format!("target-{sub}"));
                fs::create_dir_all(&target).unwrap();
                tighten_fixture(&home);
                symlink(&target, root.join(sub)).unwrap();
                assert_eq!(
                    BoxPaths::new(&root).validate().unwrap_err(),
                    BoxSetupError::PathUnsafe,
                    "{sub}"
                );
            }
        }
    }

    #[test]
    fn legacy_provider_env_collision_uses_app_box_root_and_loads_setup() {
        let d = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(d.path()).unwrap();
        let app = home.join(".config/batonly");
        let provider = home.join(".config/batonly-provider");
        let bin = home.join("bin/claude");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::write(&bin, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::create_dir_all(app.join("sharing/claude-code/owner")).unwrap();
        fs::create_dir_all(provider.join("connector")).unwrap();
        fs::write(
            app.join("box-setup.json"),
            setup_json(bin.to_str().unwrap()),
        )
        .unwrap();
        tighten_fixture(&home);

        // An old installed unit sets BATONLY_DATA_DIR to the provider folder:
        // it must not hide the app's box setup and sign-in.
        let root = box_data_dir_in(
            &provider,
            Some(provider.clone().into_os_string()),
            Some(home.as_path()),
        )
        .unwrap();
        assert_eq!(root, app);
        let setup = BoxPaths::new(&root).load_setup().unwrap();
        assert_eq!(setup.agent, AgentKind::ClaudeCode);
        assert_eq!(setup.program, bin);

        // A real custom override still works and is validated.
        let custom = home.join("custom-box");
        fs::create_dir_all(&custom).unwrap();
        tighten_fixture(&home);
        assert_eq!(
            box_data_dir_in(
                &provider,
                Some(custom.clone().into_os_string()),
                Some(home.as_path()),
            )
            .unwrap(),
            std::fs::canonicalize(&custom).unwrap()
        );
    }

    #[test]
    fn legacy_record_without_program_is_legacy_and_rewritten_record_is_accepted() {
        let d = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(d.path()).unwrap();
        let app = home.join(".config/batonly");
        let provider = home.join(".config/batonly-provider");
        let bin = home.join("bin/claude");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::write(&bin, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::create_dir_all(&app).unwrap();
        fs::write(
            app.join("box-setup.json"),
            "{\"version\":1,\"completed\":true,\"agent\":\"claude-code\",\"agent_version\":\"2.1.358\"}",
        )
        .unwrap();
        tighten_fixture(&home);
        let root = box_data_dir_in(
            &provider,
            Some(provider.clone().into_os_string()),
            Some(home.as_path()),
        )
        .unwrap();
        let paths = BoxPaths::new(&root);
        // Readable as legacy, but the boxed runtime refuses it.
        let legacy = paths.read_setup_record();
        assert!(legacy.complete);
        assert_eq!(legacy.agent, Some(AgentKind::ClaudeCode));
        assert_eq!(legacy.program, None);
        assert_eq!(
            paths.load_setup().unwrap_err(),
            BoxSetupError::ProgramMissing
        );
        // Rewriting with the finder program lets the boxed runtime load it.
        fs::write(
            app.join("box-setup.json"),
            setup_json(bin.to_str().unwrap()),
        )
        .unwrap();
        tighten_fixture(&home);
        let setup = paths.load_setup().unwrap();
        assert_eq!(setup.agent, AgentKind::ClaudeCode);
        assert_eq!(setup.program, bin);
    }
}
