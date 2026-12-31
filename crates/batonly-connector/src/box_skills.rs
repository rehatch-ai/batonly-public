//! Skills for the Phase 3 box: list the owner's skills, off by default, and
//! copy only the switched-on ones into a friend's isolated setup.
//!
//! **Scope.** The owner's skills are read from the agent program's own
//! skills folder, read only: `<agent home>/skills` for Claude Code
//! (`~/.claude/skills`) and Codex (`~/.codex/skills`). Nothing in the
//! owner's program or settings is written. Every skill starts off; the
//! switches live in Batonly's own state folder, per agent kind, as
//! `skills-switches/<agent>.json` (`0600` in a `0700` folder), written by
//! rename under a lock. A skill that was switched on and then disappeared
//! stays listed as unavailable and is never silently skipped when the
//! switched-on folder is built: copying refuses with the missing name.
//!
//! **Safe reading and copying.** A root, a skill folder or any entry under
//! it that is a link is refused (never followed); only safe component
//! names are accepted; only the folder's regular files and folders are
//! copied, within [`MAX_SKILL_FILES`], [`MAX_SKILL_TREE_BYTES`] and
//! [`MAX_TREE_DEPTH`]; `SKILL.md` is at most [`MAX_SKILL_MD_BYTES`] and
//! must hold valid frontmatter with a matching `name` and a `description`.
//! Hidden/control characters in the metadata are refused. Names use
//! [`valid_name`]; display labels use [`valid_label`].
//!
//! **Credential-like names are refused on a best-effort basis.** Files and
//! folders named like common credential stores are never offered or copied,
//! compared case-insensitively. The name check cannot catch every case (a
//! hard link with a plain name, or an unusual spelling), so the owner should
//! review each skill before switching it on.
//!
//! **Only switched-on skills.** [`BoxSkills::switched_on_folder`] builds a
//! clean Batonly-owned folder holding exactly the switched-on skills (one
//! folder per skill, deterministic byte order); [`BoxSkills::install_into`]
//! writes the same set into `<friend settings home>/skills`, replacing any
//! previous contents of that folder. Staging is built beside the target and
//! swapped in only after every file was copied, so a refusal leaves the
//! previous target untouched.
//!
//! **Slice-local interfaces (replace on rebase).** This module stands in
//! for two interfaces owned by other slices while they are not merged:
//! - X4's found agent home: [`AgentHome::new`], [`AgentHome::resolve`] and
//!   [`AgentHome::with_skills_dirs`] are a small adapter that reads the
//!   agent kind's config home (`CLAUDE_CONFIG_DIR` or `CODEX_HOME`, else
//!   the user's `~/.claude` or `~/.codex`). It is not a program finder or
//!   a trust check; when X4/X0 merge, pass the home from that interface.
//! - X4's agent home: `runtime::acp::find` reports the installed program
//!   and version, not the program's config home, so [`AgentHome::resolve`]
//!   is the local home adapter for now. Replace it when a shared found-agent
//!   record names the home.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The one skill instruction file.
pub const SKILL_FILE: &str = "SKILL.md";
/// The switches record directory under the state folder.
pub const SWITCHES_DIR: &str = "skills-switches";
/// The Batonly-owned folder holding exactly the switched-on skills, under
/// the state folder.
pub const SWITCHED_ON_DIR: &str = "switched-on";
/// The switches record format.
pub const SWITCHES_VERSION: u32 = 1;
/// The longest skill name, in bytes.
pub const MAX_NAME_BYTES: usize = 64;
/// The longest display label, in characters.
pub const MAX_LABEL_CHARS: usize = 120;
/// The longest `SKILL.md`, in bytes.
pub const MAX_SKILL_MD_BYTES: u64 = 16 * 1024;
/// The most files one skill may hold.
pub const MAX_SKILL_FILES: usize = 256;
/// The most bytes one skill tree may hold.
pub const MAX_SKILL_TREE_BYTES: u64 = 8 * 1024 * 1024;
/// The deepest folder nesting one skill may hold.
pub const MAX_TREE_DEPTH: usize = 8;
/// The longest description kept, in characters.
pub const MAX_DESCRIPTION_CHARS: usize = 512;
/// How long a writer waits for another (the app and a terminal at once).
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Which owner agent program a skill home belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentKind {
    /// Claude Code: `~/.claude/skills`, `CLAUDE_CONFIG_DIR` when set.
    ClaudeCode,
    /// Codex: `~/.codex/skills`, `CODEX_HOME` when set.
    Codex,
}

impl AgentKind {
    /// Every agent kind, in a stable order.
    pub const ALL: [Self; 2] = [Self::ClaudeCode, Self::Codex];

    /// Its stable ID, used in the state file name and the UI.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
        }
    }

    /// The environment variable naming its config home, when set.
    #[must_use]
    pub const fn config_home_env(self) -> &'static str {
        match self {
            Self::ClaudeCode => "CLAUDE_CONFIG_DIR",
            Self::Codex => "CODEX_HOME",
        }
    }

    /// Its default config folder under the user's home.
    #[must_use]
    pub const fn default_home_dir(self) -> &'static str {
        match self {
            Self::ClaudeCode => ".claude",
            Self::Codex => ".codex",
        }
    }
}

/// The owner's agent home for one installed program, and the skill roots
/// read from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentHome {
    kind: AgentKind,
    home: PathBuf,
    roots: Vec<PathBuf>,
}

impl AgentHome {
    /// The agent's config home and its own `skills` folder.
    #[must_use]
    pub fn new(kind: AgentKind, home: impl Into<PathBuf>) -> Self {
        let home = home.into();
        let roots = vec![home.join("skills")];
        Self { kind, home, roots }
    }

    /// A home with explicit skill roots, in precedence order (the first
    /// root holding a name wins). For tests and future roots; the normal
    /// case is [`Self::new`].
    #[must_use]
    pub fn with_skills_dirs(
        kind: AgentKind,
        home: impl Into<PathBuf>,
        roots: Vec<PathBuf>,
    ) -> Self {
        Self {
            kind,
            home: home.into(),
            roots,
        }
    }

    /// Resolve the agent home from the environment and the user's home.
    ///
    /// Slice-local X4 adapter: when X4's found-agent record is merged,
    /// build [`AgentHome`] from its home instead of this lookup.
    #[must_use]
    pub fn resolve(
        kind: AgentKind,
        env: &dyn Fn(&str) -> Option<OsString>,
        user_home: Option<&Path>,
    ) -> Option<Self> {
        let var = kind.config_home_env();
        let from_env = env(var).filter(|v| !v.is_empty()).map(PathBuf::from);
        if let Some(home) = from_env {
            return home.is_absolute().then(|| Self::new(kind, home));
        }
        let user_home = user_home?;
        if !user_home.is_absolute() {
            return None;
        }
        Some(Self::new(kind, user_home.join(kind.default_home_dir())))
    }

    /// Which agent kind.
    #[must_use]
    pub fn kind(&self) -> AgentKind {
        self.kind
    }

    /// The agent's config home.
    #[must_use]
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// The skill roots read for this agent, in precedence order.
    #[must_use]
    pub fn skills_dirs(&self) -> &[PathBuf] {
        &self.roots
    }
}

/// Whether `name` is a valid skill folder name: lowercase ASCII letters,
/// digits, `-` and `_`, starting with a letter or digit, at most
/// [`MAX_NAME_BYTES`], and not a name Windows reads as a device.
#[must_use]
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && !batonly_core::types::is_windows_device_name(name)
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Whether `label` is a safe display label: non-empty, trimmed, at most
/// [`MAX_LABEL_CHARS`] characters, and no control, zero-width, bidi,
/// variation-selector or tag characters.
#[must_use]
pub fn valid_label(label: &str) -> bool {
    !label.is_empty()
        && label.trim() == label
        && label.chars().count() <= MAX_LABEL_CHARS
        && !label
            .chars()
            .any(|c| c.is_control() || batonly_core::text::is_hidden(c))
}

/// Whether a path component (a file or folder name inside a skill) is
/// safe: not `.` or `..`, no separator, no NUL/control/hidden character,
/// not empty, and not a Windows device name.
fn valid_component(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.len() <= 255
        && !name.contains(['/', '\\'])
        && !name
            .chars()
            .any(|c| c.is_control() || batonly_core::text::is_hidden(c))
        && !batonly_core::types::is_windows_device_name(name)
}

/// Why a skill or switch operation was refused. The message is for the
/// owner's log, the setup UI and tests: it names no skill body and no
/// friend path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillError {
    /// A skill name is malformed or not allowed.
    InvalidName(String),
    /// No skill of that name exists in the agent's skill folders.
    NotFound(String),
    /// The skill exists but cannot be listed or copied (bad metadata, a
    /// link, unsafe entries, too large, or no `SKILL.md`).
    NotOfferable(String),
    /// An enabled skill is missing when the switched-on folder is built.
    Missing(String),
    /// The switches record names a skill twice or is otherwise invalid.
    Duplicate(String),
    /// A path is a link or an unsafe state record was found.
    Unsafe(String),
    /// The switches could not be read or written, or copying failed.
    Io(String),
    /// Another writer holds the switches lock.
    Locked,
}

impl std::fmt::Display for SkillError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidName(m)
            | Self::NotFound(m)
            | Self::NotOfferable(m)
            | Self::Missing(m)
            | Self::Duplicate(m)
            | Self::Unsafe(m)
            | Self::Io(m) => f.write_str(m),
            Self::Locked => f.write_str("another change to the skills is under way; try again"),
        }
    }
}

impl std::error::Error for SkillError {}

fn error(code: &str, message: impl Into<String>) -> SkillError {
    let message = message.into();
    match code {
        "invalid_name" => SkillError::InvalidName(message),
        "not_found" => SkillError::NotFound(message),
        "not_offerable" => SkillError::NotOfferable(message),
        "missing" => SkillError::Missing(message),
        "duplicate" => SkillError::Duplicate(message),
        "unsafe" => SkillError::Unsafe(message),
        _ => SkillError::Io(message),
    }
}

/// What a skill listed for the setup UI is: its stable name, its display
/// label, its one-line description, whether it is switched on now, and
/// whether it can be offered (or why not).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillRow {
    /// The skill's folder name and stable ID.
    pub name: String,
    /// The display label (validated with [`valid_label`]).
    pub label: String,
    /// Its one-line description (empty when unavailable).
    pub description: String,
    /// Whether the owner switched it on. Every skill starts off.
    pub enabled: bool,
    /// Whether the skill can be offered right now.
    pub available: bool,
    /// Why it cannot be offered, when `available` is false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// One discovered skill's source and metadata, before the state is joined.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Discovered {
    name: String,
    label: String,
    description: String,
    source: PathBuf,
    invalid: Option<String>,
}

/// Read `SKILL.md` as text: at most [`MAX_SKILL_MD_BYTES`], UTF-8, no
/// hidden characters (CRLF line ends are allowed). Returns the text and the
/// owned metadata (label, description).
fn read_metadata(dir: &Path, name: &str) -> Result<(String, String), String> {
    let p = dir.join(SKILL_FILE);
    let m = std::fs::symlink_metadata(&p).map_err(|_| "its SKILL.md can't be read".to_owned())?;
    if !m.is_file() || m.file_type().is_symlink() {
        return Err("its SKILL.md is not a regular file (a link?)".into());
    }
    if m.len() > MAX_SKILL_MD_BYTES {
        return Err("its SKILL.md is too large".into());
    }
    let mut bytes = Vec::new();
    let mut f = open_no_follow(&p).map_err(|_| "its SKILL.md can't be opened".to_owned())?;
    f.by_ref()
        .take(MAX_SKILL_MD_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "its SKILL.md can't be read".to_owned())?;
    if bytes.len() as u64 > MAX_SKILL_MD_BYTES {
        return Err("its SKILL.md is too large".into());
    }
    let text = String::from_utf8(bytes).map_err(|_| "its SKILL.md is not UTF-8".to_owned())?;
    let start = text.strip_prefix('\u{feff}').unwrap_or(&text);
    if hidden_in(start) {
        return Err(
            "its SKILL.md holds control, zero-width, bidi or invisible tag characters".into(),
        );
    }
    let (front, body) = split_frontmatter(start)
        .ok_or_else(|| "its SKILL.md has no frontmatter (---, name/description, ---)".to_owned())?;
    if body.trim().is_empty() {
        return Err("its SKILL.md has no instructions after the frontmatter".into());
    }
    let front = front.replace("\r\n", "\n");
    let (label, description) = metadata_from_yaml(name, &front)?;
    Ok((label, description))
}

/// Hidden characters in `text`, allowing a CR only as part of a CRLF.
fn hidden_in(text: &str) -> bool {
    let bytes = text.as_bytes();
    text.char_indices().any(|(i, c)| {
        if c == '\r' && bytes.get(i + 1) == Some(&b'\n') {
            return false;
        }
        if c == '\n' || c == '\t' {
            return false;
        }
        c.is_control() || batonly_core::text::is_hidden(c)
    })
}

/// The frontmatter and body, or `None` when the text does not start with a
/// `---` line closed by another.
fn split_frontmatter(text: &str) -> Option<(&str, &str)> {
    let rest = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))?;
    let mut at = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return Some((&rest[..at], &rest[at + line.len()..]));
        }
        at += line.len();
    }
    None
}

/// Read `name` and `description` from the skill frontmatter. Extra keys
/// are allowed and ignored; `name`, when present, must equal the folder
/// name; `description` is required, one line, and safe to show.
fn metadata_from_yaml(name: &str, front: &str) -> Result<(String, String), String> {
    use yaml_rust2::{Yaml, YamlLoader};
    if crate::lockdown::yaml_has_node_properties(front)
        .map_err(|e| format!("its frontmatter does not parse as YAML: {e}"))?
    {
        return Err("its frontmatter uses YAML tags, anchors or aliases".into());
    }
    let docs = YamlLoader::load_from_str(front)
        .map_err(|e| format!("its frontmatter does not parse as YAML: {e}"))?;
    let [Yaml::Hash(h)] = docs.as_slice() else {
        return Err("its frontmatter is not one YAML mapping".into());
    };
    let mut label = name.to_owned();
    let mut description = None;
    for (k, v) in h {
        let Some(key) = k.as_str() else {
            return Err("its frontmatter has a key that is not a string".into());
        };
        match key {
            "name" => {
                let Yaml::String(s) = v else {
                    return Err("its frontmatter name is not a string".into());
                };
                if s != name || !valid_name(s) {
                    return Err("its frontmatter name differs from its folder name".into());
                }
                if !valid_label(s) {
                    return Err("its frontmatter name is not a safe label".into());
                }
                label.clone_from(s);
            }
            "description" => {
                let Yaml::String(s) = v else {
                    return Err("its frontmatter description is not a string".into());
                };
                let s = s.trim();
                if s.is_empty()
                    || s.contains('\n')
                    || s.chars().count() > MAX_DESCRIPTION_CHARS
                    || s.chars()
                        .any(|c| c.is_control() || batonly_core::text::is_hidden(c))
                {
                    return Err("its frontmatter description must be one short safe line".into());
                }
                description = Some(s.to_owned());
            }
            _ => {}
        }
    }
    let description = description.ok_or_else(|| "its frontmatter has no description".to_owned())?;
    Ok((label, description))
}

/// Open `p` without following a final symlink on Unix.
fn open_no_follow(p: &Path) -> io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        o.custom_flags(libc::O_NOFOLLOW);
    }
    o.open(p)
}

/// A real directory (not a link).
fn is_real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

/// Discover the skills in `roots`, in root precedence order; a name found
/// in an earlier root wins. Names that are not [`valid_name`] are skipped
/// (so only the fixed alphabet reaches a screen). A root that is missing,
/// a link or unreadable holds no skills.
fn discover(roots: &[PathBuf]) -> Vec<Discovered> {
    let mut out: Vec<Discovered> = Vec::new();
    for root in roots {
        if !is_real_dir(root) {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(root) else {
            continue;
        };
        let mut names: Vec<String> = Vec::new();
        for entry in rd.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name != ".DS_Store" {
                names.push(name);
            }
        }
        names.sort();
        for name in names {
            if !valid_name(&name) || out.iter().any(|d| d.name == name) {
                continue;
            }
            let dir = root.join(&name);
            // A linked skill folder, or a file with a skill's name, is not
            // listed (a previously switched-on name becomes "missing").
            if !is_real_dir(&dir) {
                continue;
            }
            match read_metadata(&dir, &name) {
                Ok((label, description)) => match prepare_with(&dir, &name, false) {
                    Ok(_) => out.push(Discovered {
                        name,
                        label,
                        description,
                        source: dir,
                        invalid: None,
                    }),
                    Err(e) => out.push(Discovered {
                        name: name.clone(),
                        label: name,
                        description: String::new(),
                        source: dir,
                        invalid: Some(e.to_string()),
                    }),
                },
                Err(why) => out.push(Discovered {
                    name: name.clone(),
                    label: name,
                    description: String::new(),
                    source: dir,
                    invalid: Some(why),
                }),
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// The switches record, one per agent kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Switches {
    version: u32,
    agent: String,
    enabled: Vec<String>,
}

impl Switches {
    fn new(kind: AgentKind) -> Self {
        Self {
            version: SWITCHES_VERSION,
            agent: kind.id().to_owned(),
            enabled: Vec::new(),
        }
    }
}

/// One file of a skill tree, with its relative path and contents.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SkillFile {
    rel: PathBuf,
    bytes: Vec<u8>,
    executable: bool,
}

/// The whole validated skill tree read into memory before staging.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PreparedSkill {
    name: String,
    files: Vec<SkillFile>,
    dirs: Vec<PathBuf>,
}

/// Check a path component from `read_dir` is safe to copy.
fn safe_entry_name(p: &Path) -> Result<String, SkillError> {
    let name = p
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| error("not_offerable", "a skill entry name is not UTF-8"))?;
    if !valid_component(name) {
        return Err(error(
            "not_offerable",
            "a skill entry name is not allowed (a path separator, control character or device name)",
        ));
    }
    Ok(name.to_owned())
}

/// The files and folders collected while walking one skill tree.
#[derive(Default)]
struct WalkState {
    files: Vec<SkillFile>,
    dirs: Vec<PathBuf>,
    bytes: u64,
}

/// Whether a skill entry looks like a credential or secret store: never
/// offered, never copied. Names are compared case-insensitively.
fn credential_name(name: &str, is_dir: bool) -> bool {
    let lower = name.to_ascii_lowercase();
    let exact = matches!(
        lower.as_str(),
        "auth.json"
            | "credentials"
            | "credentials.json"
            | "secrets"
            | "secret"
            | "token.json"
            | "service-account.json"
            | "netrc"
            | "npmrc"
            | "pypirc"
            | "htpasswd"
            | "id_rsa"
            | "id_dsa"
            | "id_ecdsa"
            | "id_ed25519"
    );
    if exact || (is_dir && matches!(lower.as_str(), "credentials" | "secrets" | "keys")) {
        return true;
    }
    if lower.starts_with("id_rsa")
        || lower.starts_with("id_dsa")
        || lower.starts_with("id_ecdsa")
        || lower.starts_with("id_ed25519")
    {
        return true;
    }
    let extensions = [
        ".pem",
        ".key",
        ".p12",
        ".pfx",
        ".jks",
        ".keystore",
        ".ppk",
        ".kdbx",
        ".env",
        ".netrc",
        ".npmrc",
        ".pypirc",
        ".htpasswd",
    ];
    lower.contains(".env.") || extensions.iter().any(|e| lower.ends_with(e))
}

/// Walk `dir` and collect every regular file of the skill, refusing links,
/// special files, unsafe names, deep trees and oversized trees. Every path
/// is checked to stay inside `root`. With `load_bytes` false only metadata
/// is read (for listing); with true each file's bytes are read (for copy).
#[allow(clippy::too_many_lines)] // one complete walk through the refusals
fn read_skill_tree(
    root: &Path,
    dir: &Path,
    depth: usize,
    state: &mut WalkState,
    load_bytes: bool,
) -> Result<(), SkillError> {
    if depth > MAX_TREE_DEPTH {
        return Err(error(
            "not_offerable",
            "a skill folder is nested too deeply",
        ));
    }
    let rel = dir
        .strip_prefix(root)
        .map_err(|_| error("not_offerable", "a skill path left its folder"))?;
    for comp in rel.components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(error(
                "not_offerable",
                "a skill path is not a plain relative path",
            ));
        }
    }
    let rd = std::fs::read_dir(dir).map_err(|_| error("io", "a skill folder can't be read"))?;
    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    for entry in rd {
        let entry = entry.map_err(|_| error("io", "a skill folder can't be read"))?;
        let path = entry.path();
        let name = safe_entry_name(&path)?;
        if name == ".DS_Store" {
            continue;
        }
        if name.starts_with('.') {
            return Err(error(
                "not_offerable",
                "a skill holds a hidden file or folder (not copied)",
            ));
        }
        entries.push((name, path));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, path) in entries {
        let m = std::fs::symlink_metadata(&path)
            .map_err(|_| error("io", "a skill entry can't be read"))?;
        let ft = m.file_type();
        if ft.is_symlink() {
            return Err(error(
                "not_offerable",
                "a skill holds a link; links are never followed or copied",
            ));
        }
        if credential_name(&name, ft.is_dir()) {
            return Err(error(
                "not_offerable",
                "a skill holds a credential-like file or folder (not copied)",
            ));
        }
        if ft.is_dir() {
            let r = path
                .strip_prefix(root)
                .map_err(|_| error("not_offerable", "a skill path left its folder"))?;
            if r.components().any(|c| !matches!(c, Component::Normal(_))) {
                return Err(error(
                    "not_offerable",
                    "a skill path is not a plain relative path",
                ));
            }
            state.dirs.push(r.to_path_buf());
            read_skill_tree(root, &path, depth + 1, state, load_bytes)?;
        } else if ft.is_file() {
            if state.files.len() + 1 > MAX_SKILL_FILES {
                return Err(error("not_offerable", "a skill holds too many files"));
            }
            let remaining = MAX_SKILL_TREE_BYTES.saturating_sub(state.bytes);
            if m.len() > remaining {
                return Err(error("not_offerable", "a skill is too large"));
            }
            let rel = path
                .strip_prefix(root)
                .map_err(|_| error("not_offerable", "a skill path left its folder"))?;
            if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
                return Err(error(
                    "not_offerable",
                    "a skill path is not a plain relative path",
                ));
            }
            #[cfg(unix)]
            let executable = {
                use std::os::unix::fs::PermissionsExt as _;
                m.permissions().mode() & 0o111 != 0
            };
            #[cfg(not(unix))]
            let executable = false;
            if load_bytes {
                let mut data = Vec::new();
                let mut f = open_no_follow(&path)
                    .map_err(|_| error("io", "a skill file can't be opened"))?;
                f.by_ref()
                    .take(remaining + 1)
                    .read_to_end(&mut data)
                    .map_err(|_| error("io", "a skill file can't be read"))?;
                if data.len() as u64 > remaining {
                    return Err(error("not_offerable", "a skill is too large"));
                }
                state.bytes += data.len() as u64;
                state.files.push(SkillFile {
                    rel: rel.to_path_buf(),
                    bytes: data,
                    executable,
                });
            } else {
                state.bytes += m.len();
                state.files.push(SkillFile {
                    rel: rel.to_path_buf(),
                    bytes: Vec::new(),
                    executable,
                });
            }
        } else {
            return Err(error(
                "not_offerable",
                "a skill holds a special file (not a regular file or folder)",
            ));
        }
    }
    Ok(())
}

/// Read one skill completely and validate its metadata before copying any
/// byte.
fn prepare(source: &Path, name: &str) -> Result<PreparedSkill, SkillError> {
    prepare_with(source, name, true)
}

/// Validate one skill (metadata and tree shape; with `load_bytes` also read
/// every file's bytes for copying).
fn prepare_with(source: &Path, name: &str, load_bytes: bool) -> Result<PreparedSkill, SkillError> {
    if !valid_name(name) {
        return Err(SkillError::InvalidName(format!(
            "{name:?} is not a skill name"
        )));
    }
    if !is_real_dir(source) {
        return Err(error(
            "not_offerable",
            format!("skill {name} is not a real directory"),
        ));
    }
    let _ = read_metadata(source, name)
        .map_err(|why| error("not_offerable", format!("skill {name}: {why}")))?;
    let mut state = WalkState::default();
    read_skill_tree(source, source, 0, &mut state, load_bytes)?;
    if state.files.is_empty() || !state.files.iter().any(|f| f.rel == Path::new(SKILL_FILE)) {
        return Err(error(
            "not_offerable",
            format!("skill {name} has no {SKILL_FILE}"),
        ));
    }
    Ok(PreparedSkill {
        name: name.to_owned(),
        files: state.files,
        dirs: state.dirs,
    })
}

/// Create an owner-only folder (`0700` on Unix).
fn make_private_dir(p: &Path) -> Result<(), SkillError> {
    batonly_relay_client::device_dir::private_dir(p)
        .map_err(|_| error("io", "can't create a private folder"))
}

/// Write `bytes` to a new private file `p`.
fn write_private_file(p: &Path, bytes: &[u8], executable: bool) -> Result<(), SkillError> {
    use std::io::Write as _;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        o.mode(if executable { 0o700 } else { 0o600 });
    }
    let mut f = o
        .open(p)
        .map_err(|e| error("io", format!("can't create a skill file: {:?}", e.kind())))?;
    f.write_all(bytes)
        .and_then(|()| f.sync_all())
        .map_err(|e| error("io", format!("can't write a skill file: {:?}", e.kind())))?;
    drop(f);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = if executable { 0o700 } else { 0o600 };
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).map_err(|e| {
            error(
                "io",
                format!("can't set a skill file's permissions: {:?}", e.kind()),
            )
        })?;
    }
    #[cfg(not(unix))]
    let _ = executable;
    Ok(())
}

/// Remove a directory's entries without following a link, then the
/// directory itself. A missing path is fine.
fn remove_tree(p: &Path) -> Result<(), SkillError> {
    let m = match std::fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(error("io", format!("can't read a folder entry: {e}"))),
    };
    if m.file_type().is_symlink() {
        return Err(error("unsafe", "refusing to touch a link"));
    }
    if m.is_dir() {
        for entry in std::fs::read_dir(p)
            .map_err(|e| error("io", format!("can't read a folder entry: {e}")))?
        {
            let entry =
                entry.map_err(|e| error("io", format!("can't read a folder entry: {e}")))?;
            let child = entry.path();
            let cm = std::fs::symlink_metadata(&child)
                .map_err(|e| error("io", format!("can't read a folder entry: {e}")))?;
            if cm.is_dir() && !cm.file_type().is_symlink() {
                remove_tree(&child)?;
            } else {
                std::fs::remove_file(&child)
                    .map_err(|e| error("io", format!("can't remove a folder entry: {e}")))?;
            }
        }
        std::fs::remove_dir(p)
            .map_err(|e| error("io", format!("can't remove a folder entry: {e}")))?;
    } else {
        std::fs::remove_file(p)
            .map_err(|e| error("io", format!("can't remove a folder entry: {e}")))?;
    }
    Ok(())
}

/// Write a prepared skill tree into `dir`, creating `dir` and its
/// subfolders. `dir` must not exist yet.
fn write_skill(dir: &Path, skill: &PreparedSkill) -> Result<(), SkillError> {
    make_private_dir(dir)?;
    for rel in &skill.dirs {
        let d = dir.join(rel);
        if !d.starts_with(dir) {
            return Err(error("unsafe", "a skill folder left its target"));
        }
        make_private_dir(&d)?;
    }
    for file in &skill.files {
        let p = dir.join(&file.rel);
        if !p.starts_with(dir)
            || file
                .rel
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(error("unsafe", "a skill file left its target"));
        }
        if let Some(parent) = p.parent() {
            make_private_dir(parent)?;
        }
        write_private_file(&p, &file.bytes, file.executable)?;
    }
    Ok(())
}

/// Replace `dest` with exactly `skills` (one folder each), staging beside
/// it and swapping only after all copies succeeded. `dest` itself is the
/// folder whose children are the skill folders.
fn replace_folder(dest: &Path, skills: &[PreparedSkill]) -> Result<(), SkillError> {
    let parent = dest
        .parent()
        .ok_or_else(|| error("unsafe", "the switched-on folder has no parent"))?;
    make_private_dir(parent)?;
    let had_old = match std::fs::symlink_metadata(dest) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(error("io", format!("can't read the target folder: {e}"))),
        Ok(m) if m.file_type().is_symlink() => {
            return Err(error(
                "unsafe",
                "the target skills folder is a link (not followed)",
            ));
        }
        Ok(m) if !m.is_dir() => {
            return Err(error(
                "unsafe",
                "the target skills folder is not a directory",
            ));
        }
        Ok(_) => true,
    };
    let stage = parent.join(format!(
        ".{}.stage-{}",
        dest.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("skills"),
        crate::ids::new_id()
    ));
    make_private_dir(&stage)?;
    let built = (|| -> Result<(), SkillError> {
        for skill in skills {
            if !stage.join(&skill.name).starts_with(&stage) {
                return Err(error("unsafe", "a skill name left the staged folder"));
            }
            write_skill(&stage.join(&skill.name), skill)?;
        }
        Ok(())
    })();
    if let Err(e) = built {
        let _ = remove_tree(&stage);
        return Err(e);
    }
    let backup = parent.join(format!(
        ".{}.old-{}",
        dest.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("skills"),
        crate::ids::new_id()
    ));
    if had_old && let Err(e) = std::fs::rename(dest, &backup) {
        let _ = remove_tree(&stage);
        return Err(error(
            "io",
            format!("can't replace the target folder: {:?}", e.kind()),
        ));
    }
    if let Err(e) = std::fs::rename(&stage, dest) {
        if had_old {
            let _ = std::fs::rename(&backup, dest);
        }
        let _ = remove_tree(&stage);
        return Err(error(
            "io",
            format!("can't replace the target folder: {:?}", e.kind()),
        ));
    }
    if had_old {
        remove_tree(&backup).map_err(|_| error("io", "can't remove the replaced skills folder"))?;
    }
    Ok(())
}

/// The box skills store: skills discovery and default-off switches, kept
/// in a Batonly-owned state folder.
#[derive(Debug, Clone)]
pub struct BoxSkills {
    state_dir: PathBuf,
}

impl BoxSkills {
    /// A store under `state_dir` (the connector's data folder or a test's
    /// temporary folder). Nothing is created until a switch is saved or a
    /// switched-on folder is built.
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
        }
    }

    /// The state folder this store writes to.
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Where one agent kind's switches record lives:
    /// `<state>/skills-switches/<agent>.json`.
    #[must_use]
    pub fn state_path(&self, kind: AgentKind) -> PathBuf {
        self.state_dir
            .join(SWITCHES_DIR)
            .join(format!("{}.json", kind.id()))
    }

    /// The Batonly-owned folder holding exactly the switched-on skills of
    /// `kind`: `<state>/switched-on/<agent>`.
    #[must_use]
    pub fn managed_folder(&self, kind: AgentKind) -> PathBuf {
        self.state_dir.join(SWITCHED_ON_DIR).join(kind.id())
    }

    /// Read the enabled names for `kind`, sorted; a missing record means
    /// every skill is off. A record that is a link, not this agent's, names
    /// a bad skill or names one twice is refused.
    ///
    /// # Errors
    ///
    /// The record can't be read/parsed or is invalid.
    pub fn enabled(&self, kind: AgentKind) -> Result<BTreeSet<String>, SkillError> {
        Ok(self.load_switches(kind)?.enabled.into_iter().collect())
    }

    fn load_switches(&self, kind: AgentKind) -> Result<Switches, SkillError> {
        let p = self.state_path(kind);
        match std::fs::symlink_metadata(&p) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Switches::new(kind)),
            Err(e) => return Err(error("io", format!("can't read the skills switches: {e}"))),
            Ok(m) if m.file_type().is_symlink() || !m.is_file() => {
                return Err(error(
                    "unsafe",
                    "the skills switches file is not a regular file (a link?)",
                ));
            }
            Ok(_) => {}
        }
        let text = std::fs::read_to_string(&p)
            .map_err(|e| error("io", format!("can't read the skills switches: {e}")))?;
        let mut s: Switches = serde_json::from_str(&text)
            .map_err(|e| error("io", format!("the skills switches are not valid: {e}")))?;
        if s.version != SWITCHES_VERSION || s.agent != kind.id() {
            return Err(error(
                "unsafe",
                format!(
                    "the switches record is not the skills switches of {}",
                    kind.id()
                ),
            ));
        }
        let mut seen = BTreeSet::new();
        for name in &s.enabled {
            if !valid_name(name) {
                return Err(SkillError::InvalidName(format!(
                    "the skills switches name skill {name:?} with a bad name"
                )));
            }
            if !seen.insert(name.as_str()) {
                return Err(SkillError::Duplicate(format!(
                    "the skills switches name skill {name:?} twice"
                )));
            }
        }
        s.enabled = seen.into_iter().map(str::to_owned).collect();
        Ok(s)
    }

    fn save_switches(&self, kind: AgentKind, enabled: &BTreeSet<String>) -> Result<(), SkillError> {
        let dir = self.state_dir.join(SWITCHES_DIR);
        make_private_dir(&dir)?;
        let s = Switches {
            version: SWITCHES_VERSION,
            agent: kind.id().to_owned(),
            enabled: enabled.iter().cloned().collect(),
        };
        let json = serde_json::to_string_pretty(&s).map_err(|e| error("io", e.to_string()))? + "\n";
        let p = self.state_path(kind);
        crate::runtime::hermes::profile::write_private(&p, &json)
            .map_err(|_| error("io", "can't write the skills switches"))
    }

    fn take_lock(&self) -> Result<batonly_relay_client::device_dir::LockGuard, SkillError> {
        let p = self.state_dir.join(SWITCHES_DIR).join(".lock");
        let until = std::time::Instant::now() + LOCK_WAIT;
        loop {
            match batonly_relay_client::device_dir::lock_file(&p) {
                Ok(Some(g)) => return Ok(g),
                Ok(None) if std::time::Instant::now() < until => {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Ok(None) => return Err(SkillError::Locked),
                Err(e) => return Err(error("io", format!("can't lock the skills switches: {e}"))),
            }
        }
    }

    /// List `agent`'s skills for the setup UI, sorted by name: every
    /// discovered skill (switched on or off) plus any switched-on skill
    /// whose source is now missing or invalid, which is `available: false`
    /// so the owner can turn it off. Every discovered skill starts `enabled:
    /// false`; nothing is written.
    ///
    /// # Errors
    ///
    /// The switches record can't be read or is invalid.
    pub fn list(&self, agent: &AgentHome) -> Result<Vec<SkillRow>, SkillError> {
        let enabled = self.enabled(agent.kind)?;
        let mut found = discover(agent.skills_dirs());
        let mut rows: Vec<SkillRow> = found
            .drain(..)
            .map(|d| SkillRow {
                enabled: enabled.contains(&d.name),
                available: d.invalid.is_none(),
                why: d.invalid,
                label: d.label,
                description: d.description,
                name: d.name,
            })
            .collect();
        for name in &enabled {
            if !rows.iter().any(|r| r.name == *name) {
                rows.push(SkillRow {
                    name: name.clone(),
                    label: name.clone(),
                    description: String::new(),
                    enabled: true,
                    available: false,
                    why: Some("missing from the agent's skills folder".to_owned()),
                });
            }
        }
        rows.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(rows)
    }

    /// Switch `name` on or off for `agent.kind`. Switching on requires the
    /// skill to exist and be offerable now; switching off always succeeds
    /// for a valid name (also when its source went missing). Returns
    /// whether the record changed.
    ///
    /// # Errors
    ///
    /// [`SkillError::InvalidName`], [`SkillError::NotFound`],
    /// [`SkillError::NotOfferable`], a bad record, the lock, or I/O.
    pub fn set_enabled(
        &self,
        agent: &AgentHome,
        name: &str,
        enabled: bool,
    ) -> Result<bool, SkillError> {
        if !valid_name(name) {
            return Err(SkillError::InvalidName(format!(
                "{name:?} is not a skill name"
            )));
        }
        let _lock = self.take_lock()?;
        let mut current = self.enabled(agent.kind)?;
        if enabled {
            let found = discover(agent.skills_dirs());
            let Some(d) = found.iter().find(|d| d.name == name) else {
                return Err(SkillError::NotFound(format!(
                    "no skill {name:?} in the agent's skills folder"
                )));
            };
            if let Some(why) = &d.invalid {
                return Err(error("not_offerable", format!("skill {name}: {why}")));
            }
            // Validate the whole tree before recording the switch, so a
            // skill with a link or too-large tree cannot be turned on.
            prepare(&d.source, name)?;
            if !current.insert(name.to_owned()) {
                return Ok(false);
            }
        } else if !current.remove(name) {
            return Ok(false);
        }
        self.save_switches(agent.kind, &current)?;
        Ok(true)
    }

    /// Flip `name`'s switch and return its new state.
    ///
    /// # Errors
    ///
    /// As [`Self::set_enabled`].
    pub fn toggle(&self, agent: &AgentHome, name: &str) -> Result<bool, SkillError> {
        let on = self.enabled(agent.kind)?.contains(name);
        self.set_enabled(agent, name, !on)?;
        Ok(!on)
    }

    /// Turn off every switched-on skill of `agent.kind` (the owner's "all
    /// off" switch for the setup UI). Returns how many were on.
    ///
    /// # Errors
    ///
    /// The record can't be read or written.
    pub fn clear(&self, agent: &AgentHome) -> Result<usize, SkillError> {
        let _lock = self.take_lock()?;
        let current = self.enabled(agent.kind)?;
        let n = current.len();
        if n > 0 {
            self.save_switches(agent.kind, &BTreeSet::new())?;
        }
        Ok(n)
    }

    /// Resolve `enabled` to their validated skill trees, in name order.
    /// Any enabled skill that is missing, is a link, or has a bad tree is
    /// an error: nothing is partially copied.
    fn prepare_enabled(&self, agent: &AgentHome) -> Result<Vec<PreparedSkill>, SkillError> {
        let enabled = self.enabled(agent.kind)?;
        let found = discover(agent.skills_dirs());
        let mut out = Vec::with_capacity(enabled.len());
        for name in enabled {
            let Some(d) = found.iter().find(|d| d.name == name) else {
                return Err(SkillError::Missing(format!(
                    "switched-on skill {name} is missing from the agent's skills folder"
                )));
            };
            out.push(prepare(&d.source, &name)?);
        }
        Ok(out)
    }

    /// Build the Batonly-owned folder holding exactly the switched-on
    /// skills: `<state>/switched-on/<agent>`. Its direct children are the
    /// skill folders (nothing else). A missing/invalid switched-on skill
    /// fails closed and leaves the previous folder untouched.
    ///
    /// # Errors
    ///
    /// The record or a skill can't be read, or writing the folder fails.
    pub fn switched_on_folder(&self, agent: &AgentHome) -> Result<PathBuf, SkillError> {
        let skills = self.prepare_enabled(agent)?;
        let dest = self.managed_folder(agent.kind);
        replace_folder(&dest, &skills)?;
        Ok(dest)
    }

    /// Put exactly the switched-on skills into a friend's isolated setup:
    /// `<friend_settings_home>/skills` (creating the settings home if it is
    /// missing, refusing a link). Existing contents of that `skills` folder
    /// are replaced so only switched-on skills remain. Returns that folder.
    ///
    /// # Errors
    ///
    /// The record or a skill can't be read, the settings home is a link,
    /// or writing fails.
    pub fn install_into(
        &self,
        agent: &AgentHome,
        friend_settings_home: &Path,
    ) -> Result<PathBuf, SkillError> {
        match std::fs::symlink_metadata(friend_settings_home) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                make_private_dir(friend_settings_home)?;
            }
            Err(_) => {
                return Err(error("io", "can't read the agent settings home"));
            }
            Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
                return Err(error(
                    "unsafe",
                    "the agent settings home is not a real directory (a link?)",
                ));
            }
            Ok(_) => {}
        }
        let skills = self.prepare_enabled(agent)?;
        let dest = friend_settings_home.join("skills");
        replace_folder(&dest, &skills)?;
        Ok(dest)
    }
}

/// One agent's skills behind the shared box [`Skills`] interface
/// (`batonly_sandbox::boxed::Skills`), for a box launcher and the setup UI.
///
/// `list` maps each [`SkillRow`] to the shared `Skill` (`id` is the skill's
/// stable name, `name` its display label, `switched_on` its switch);
/// `switched_on_folder` builds and returns the clean switched-on folder.
/// Changing the folder itself is not offered: switching a skill on or off
/// always goes through [`BoxSkills::set_enabled`], which validates and
/// copies the skill safely.
#[derive(Debug, Clone)]
pub struct AgentSkills {
    store: BoxSkills,
    agent: AgentHome,
}

impl AgentSkills {
    /// Bind `store` to one agent home.
    #[must_use]
    pub fn new(store: BoxSkills, agent: AgentHome) -> Self {
        Self { store, agent }
    }

    /// The underlying store, for the setup UI's switches.
    #[must_use]
    pub fn store(&self) -> &BoxSkills {
        &self.store
    }

    /// The agent home these skills belong to.
    #[must_use]
    pub fn agent(&self) -> &AgentHome {
        &self.agent
    }

    /// The setup UI's rows, with labels, descriptions and availability.
    ///
    /// # Errors
    ///
    /// The switches record can't be read or is invalid.
    pub fn rows(&self) -> Result<Vec<SkillRow>, SkillError> {
        self.store.list(&self.agent)
    }

    /// Switch `name` on or off (the setup UI's toggle).
    ///
    /// # Errors
    ///
    /// As [`BoxSkills::set_enabled`].
    pub fn set_enabled(&self, name: &str, enabled: bool) -> Result<bool, SkillError> {
        self.store.set_enabled(&self.agent, name, enabled)
    }

    /// Install only the switched-on skills into a friend's isolated setup.
    ///
    /// # Errors
    ///
    /// As [`BoxSkills::install_into`].
    pub fn install_into(&self, friend_settings_home: &Path) -> Result<PathBuf, SkillError> {
        self.store.install_into(&self.agent, friend_settings_home)
    }
}

impl batonly_sandbox::boxed::Skills for AgentSkills {
    fn list(&self) -> Result<Vec<batonly_sandbox::boxed::Skill>, batonly_sandbox::boxed::BoxError> {
        let rows = self.rows().map_err(|e| box_skills_error(&e))?;
        Ok(rows
            .into_iter()
            .map(|r| batonly_sandbox::boxed::Skill {
                id: r.name,
                name: r.label,
                switched_on: r.enabled,
            })
            .collect())
    }

    fn switched_on_folder(&self) -> Result<Option<PathBuf>, batonly_sandbox::boxed::BoxError> {
        let enabled = self
            .store
            .enabled(self.agent.kind())
            .map_err(|e| box_skills_error(&e))?;
        if enabled.is_empty() {
            return Ok(None);
        }
        self.store
            .switched_on_folder(&self.agent)
            .map(Some)
            .map_err(|e| box_skills_error(&e))
    }
}

fn box_skills_error(e: &SkillError) -> batonly_sandbox::boxed::BoxError {
    batonly_sandbox::boxed::BoxError::Skills(e.to_string())
}
