//! macOS sandbox-exec (Seatbelt) profile rendering for the boxed agents.
//!
//! Both agents get the same deny-by-default boundary, rendered from their own
//! template with concrete paths and the one loopback gate port:
//!
//! - read/write: one friend folder, that friend's separate settings home and
//!   the sharing-only sign-in folder;
//! - read-only: switched-on skills (the allow-list);
//! - network: only `localhost:<gate port>`, plus no DNS, keychain, clipboard,
//!   app launch, ssh, launchctl or `~/Library`/`~/Desktop`/`~/Documents`/
//!   `~/Downloads` access.
//!
//! The renderer is a pure function and fails closed on bad input: relative or
//! broad paths, sensitive real-home paths, overlapping writable folders,
//! control characters in paths, gate port zero, or a template placeholder
//! left unreplaced.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use crate::x0::Agent;

/// The profile template for Claude Code.
pub const CLAUDE_TEMPLATE: &str = include_str!("../templates/claude-code.sb.tmpl");
/// The profile template for Codex.
pub const CODEX_TEMPLATE: &str = include_str!("../templates/codex.sb.tmpl");

/// Paths under the real home that are denied even when an allowed path is a
/// sibling: friend folders, settings homes, sign-in folders, skills and
/// agent install roots never live under these.
pub(crate) const SENSITIVE_REAL_SUBPATHS: &[&str] = &[
    ".claude",
    ".claude.json",
    ".codex",
    ".codex.json",
    ".ssh",
    "Library",
    "Desktop",
    "Documents",
    "Downloads",
];

const SKILL_PLACEHOLDER: &str = "/nonexistent-batonly-box-skill-placeholder";

/// The inputs to one rendered box profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileSpec {
    /// Agent the profile is for.
    pub agent: Agent,
    /// The one friend folder the box may read and write.
    pub friend_folder: PathBuf,
    /// This friend's separate settings home (also read and write).
    pub settings_home: PathBuf,
    /// The sharing-only sign-in folder (read and write for refresh).
    pub signin_folder: PathBuf,
    /// The one loopback gate port the box may reach.
    pub gate_port: u16,
    /// Switched-on skill folders (read-only allow-list).
    pub switched_on_skills: Vec<PathBuf>,
    /// The agent's installed executable.
    pub agent_program: PathBuf,
    /// Extra installation roots the agent must read/execute.
    pub agent_read_roots: Vec<PathBuf>,
    /// The owner's real home (used only for explicit deny and metadata rules).
    pub real_home: PathBuf,
}

impl ProfileSpec {
    /// Builds a spec with no extra skill or agent read roots.
    #[must_use]
    pub fn new(
        agent: Agent,
        friend_folder: PathBuf,
        settings_home: PathBuf,
        signin_folder: PathBuf,
        gate_port: u16,
        agent_program: PathBuf,
        real_home: PathBuf,
    ) -> Self {
        Self {
            agent,
            friend_folder,
            settings_home,
            signin_folder,
            gate_port,
            switched_on_skills: Vec::new(),
            agent_program,
            agent_read_roots: Vec::new(),
            real_home,
        }
    }
}

/// Why a profile could not be rendered.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProfileError {
    /// A path, port or other value was refused before rendering.
    #[error("invalid profile value: {0}")]
    Invalid(String),
    /// The template still held a placeholder after rendering.
    #[error("unreplaced profile placeholder: {0}")]
    UnreplacedPlaceholder(String),
}

/// Which template an agent uses.
#[must_use]
pub fn template_for(agent: Agent) -> &'static str {
    match agent {
        Agent::ClaudeCode => CLAUDE_TEMPLATE,
        Agent::Codex => CODEX_TEMPLATE,
    }
}

/// Renders the deny-by-default sandbox profile for `spec`.
///
/// # Errors
///
/// [`ProfileError::Invalid`] for unsafe or malformed paths/port, or
/// [`ProfileError::UnreplacedPlaceholder`] if a template placeholder remains.
pub fn render_profile(spec: &ProfileSpec) -> Result<String, ProfileError> {
    validate_real_home(&spec.real_home)?;
    if spec.gate_port == 0 {
        return Err(ProfileError::Invalid("gate port must be 1 to 65535".into()));
    }

    let friend = validate_user_dir(&spec.friend_folder, &spec.real_home, "friend folder")?;
    let settings = validate_user_dir(&spec.settings_home, &spec.real_home, "settings home")?;
    let signin = validate_user_dir(&spec.signin_folder, &spec.real_home, "sign-in folder")?;
    reject_overlap(&friend, &settings, "friend folder and settings home")?;
    reject_overlap(&friend, &signin, "friend folder and sign-in folder")?;
    reject_overlap(&settings, &signin, "settings home and sign-in folder")?;

    let writable = [friend.as_path(), settings.as_path(), signin.as_path()];

    let mut skill_paths = BTreeSet::new();
    for raw in &spec.switched_on_skills {
        let skill = validate_safe_path(raw, &spec.real_home, "switched-on skill")?;
        for dir in writable {
            reject_overlap(&skill, dir, "switched-on skill and writable folder")?;
        }
        skill_paths.insert(skill);
    }

    validate_agent_program(&spec.agent_program, &spec.real_home, &writable)?;
    let program = clean_absolute(&spec.agent_program, "agent program")?;
    let mut agent_dirs = BTreeSet::new();
    let parent = program
        .parent()
        .ok_or_else(|| ProfileError::Invalid("agent program has no parent folder".into()))?;
    validate_agent_root(parent, &spec.real_home, "agent program folder")?;
    for dir in writable {
        reject_overlap(parent, dir, "agent program folder and writable folder")?;
    }
    agent_dirs.insert(parent.to_path_buf());
    for raw in &spec.agent_read_roots {
        let root = validate_agent_root(raw, &spec.real_home, "agent read root")?;
        for dir in writable {
            reject_overlap(&root, dir, "agent read root and writable folder")?;
        }
        agent_dirs.insert(root);
    }

    let mut exec_rules = vec![format!("    (literal {})", sbpl_quoted(&program)?)];
    let mut read_rules = vec![format!("    (literal {})", sbpl_quoted(&program)?)];
    for dir in &agent_dirs {
        exec_rules.push(format!("    (subpath {})", sbpl_quoted(dir)?));
        read_rules.push(format!("    (subpath {})", sbpl_quoted(dir)?));
    }

    let skill_rules: Vec<String> = if skill_paths.is_empty() {
        vec![format!(
            "    (literal {})",
            sbpl_quoted(Path::new(SKILL_PLACEHOLDER))?
        )]
    } else {
        skill_paths
            .iter()
            .map(|p| Ok(format!("    (subpath {})", sbpl_quoted(p)?)))
            .collect::<Result<Vec<_>, ProfileError>>()?
    };

    let mut allowed_paths: Vec<&Path> = vec![
        friend.as_path(),
        settings.as_path(),
        signin.as_path(),
        program.as_path(),
        spec.real_home.as_path(),
    ];
    allowed_paths.extend(agent_dirs.iter().map(PathBuf::as_path));
    allowed_paths.extend(skill_paths.iter().map(PathBuf::as_path));
    let metadata_rules = ancestor_rules(&allowed_paths)?;

    let real_home = sbpl_inner(&spec.real_home)?;
    let repl = [
        ("__AGENT_EXEC_RULES__", exec_rules.join("\n")),
        ("__AGENT_READ_RULES__", read_rules.join("\n")),
        ("__FRIEND_DIR__", sbpl_inner(&friend)?),
        ("__SETTINGS_DIR__", sbpl_inner(&settings)?),
        ("__SIGNIN_DIR__", sbpl_inner(&signin)?),
        ("__SKILL_READ_RULES__", skill_rules.join("\n")),
        ("__ANCESTOR_METADATA_RULES__", metadata_rules.join("\n")),
        ("__REAL_HOME__", real_home),
        ("__GATE_PORT__", spec.gate_port.to_string()),
        ("__KEYCHAIN_DENY_RULES__", keychain_deny_rules()),
    ];
    let mut text = template_for(spec.agent).to_owned();
    for (placeholder, value) in repl {
        text = text.replace(placeholder, &value);
    }
    if let Some(leftover) = find_unreplaced_placeholder(&text) {
        return Err(ProfileError::UnreplacedPlaceholder(leftover));
    }
    Ok(text)
}

/// The fixed keychain/Security deny block (never allowed by this slice).
#[must_use]
pub fn keychain_deny_rules() -> String {
    let names = [
        "com.apple.securityd",
        "com.apple.securityd.xpc",
        "com.apple.securityd.aps",
        "com.apple.securityd.keychain",
        "com.apple.securityd.keychain.ios",
        "com.apple.securityd.lockd",
        "com.apple.SecurityServer",
        "com.apple.trustd",
        "com.apple.trustd.agent",
    ];
    let mut body = String::new();
    for name in names {
        body.push_str("    (global-name \"");
        body.push_str(name);
        body.push_str("\")\n");
    }
    format!("(deny mach-lookup\n{body})")
}

pub(crate) fn validate_real_home(real_home: &Path) -> Result<(), ProfileError> {
    let home = clean_absolute(real_home, "real home")?;
    if home == Path::new("/") {
        return Err(ProfileError::Invalid("real home must not be /".into()));
    }
    Ok(())
}

pub(crate) fn validate_user_dir(
    path: &Path,
    real_home: &Path,
    role: &str,
) -> Result<PathBuf, ProfileError> {
    let clean = clean_absolute(path, role)?;
    reject_sensitive(&clean, real_home, role)?;
    if clean == real_home {
        return Err(ProfileError::Invalid(format!(
            "{role} must not be the real home"
        )));
    }
    Ok(clean)
}

pub(crate) fn validate_safe_path(
    path: &Path,
    real_home: &Path,
    role: &str,
) -> Result<PathBuf, ProfileError> {
    let clean = clean_absolute(path, role)?;
    reject_sensitive(&clean, real_home, role)?;
    if clean == real_home {
        return Err(ProfileError::Invalid(format!(
            "{role} must not be the real home"
        )));
    }
    Ok(clean)
}

fn validate_agent_program(
    program: &Path,
    real_home: &Path,
    writable: &[&Path],
) -> Result<(), ProfileError> {
    let clean = validate_safe_path(program, real_home, "agent program")?;
    for dir in writable {
        reject_overlap(&clean, dir, "agent program and writable folder")?;
    }
    Ok(())
}

pub(crate) fn validate_agent_root(
    root: &Path,
    real_home: &Path,
    role: &str,
) -> Result<PathBuf, ProfileError> {
    let clean = validate_safe_path(root, real_home, role)?;
    let canonical_home = canonicalize_lenient(real_home);
    let canonical_root = canonicalize_lenient(&clean);
    if clean == Path::new("/")
        || clean == real_home
        || real_home.starts_with(&clean)
        || canonical_home.starts_with(&canonical_root)
    {
        return Err(ProfileError::Invalid(format!(
            "{role} is too broad (contains the real home or /)"
        )));
    }
    if clean.components().count() < 3 || canonical_root.components().count() < 3 {
        return Err(ProfileError::Invalid(format!(
            "{role} is too broad (name a specific install folder)"
        )));
    }
    Ok(clean)
}

pub(crate) fn reject_overlap(a: &Path, b: &Path, what: &str) -> Result<(), ProfileError> {
    let ca = canonicalize_lenient(a);
    let cb = canonicalize_lenient(b);
    if a == b
        || a.starts_with(b)
        || b.starts_with(a)
        || ca == cb
        || ca.starts_with(&cb)
        || cb.starts_with(&ca)
    {
        return Err(ProfileError::Invalid(format!("{what} must not overlap")));
    }
    Ok(())
}

fn reject_sensitive(path: &Path, real_home: &Path, role: &str) -> Result<(), ProfileError> {
    if path == Path::new("/") {
        return Err(ProfileError::Invalid(format!("{role} must not be /")));
    }
    for forbidden in [
        Path::new("/Applications"),
        Path::new("/System/Applications"),
    ] {
        if path.starts_with(forbidden) {
            return Err(ProfileError::Invalid(format!(
                "{role} is inside a denied application folder: {}",
                forbidden.display()
            )));
        }
    }
    let canonical_home = canonicalize_lenient(real_home);
    let canonical_path = canonicalize_lenient(path);
    for forbidden in [
        Path::new("/Applications"),
        Path::new("/System/Applications"),
    ] {
        if canonical_path.starts_with(forbidden) {
            return Err(ProfileError::Invalid(format!(
                "{role} resolves inside a denied application folder: {}",
                forbidden.display()
            )));
        }
    }
    for rel in SENSITIVE_REAL_SUBPATHS {
        let bad = real_home.join(rel);
        if path == bad || path.starts_with(&bad) {
            return Err(ProfileError::Invalid(format!(
                "{role} is inside a denied real-home path: {}",
                bad.display()
            )));
        }
        let canonical_bad = canonical_home.join(rel);
        if canonical_path == canonical_bad || canonical_path.starts_with(&canonical_bad) {
            return Err(ProfileError::Invalid(format!(
                "{role} resolves inside a denied real-home path: {}",
                canonical_bad.display()
            )));
        }
    }
    Ok(())
}

fn clean_absolute(path: &Path, role: &str) -> Result<PathBuf, ProfileError> {
    if path.as_os_str().is_empty() {
        return Err(ProfileError::Invalid(format!("{role} is empty")));
    }
    if !path.is_absolute() {
        return Err(ProfileError::Invalid(format!(
            "{role} must be an absolute path"
        )));
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(ProfileError::Invalid(format!("{role} must not contain ..")));
    }
    Ok(path.to_path_buf())
}

/// Resolves existing ancestors without requiring the leaf to exist.
pub(crate) fn canonicalize_lenient(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut current = path.to_path_buf();
    while !current.exists() {
        let Some(name) = current.file_name() else {
            break;
        };
        missing.push(name.to_os_string());
        if !current.pop() {
            break;
        }
    }
    let mut base = std::fs::canonicalize(&current).unwrap_or(current);
    for part in missing.iter().rev() {
        base.push(part);
    }
    base
}

fn sbpl_inner(path: &Path) -> Result<String, ProfileError> {
    let s = path
        .to_str()
        .ok_or_else(|| ProfileError::Invalid("path is not valid UTF-8".into()))?;
    if s.chars().any(|c| c < ' ' || c == '\u{7f}') {
        return Err(ProfileError::Invalid(
            "control character in path for sandbox profile".into(),
        ));
    }
    Ok(s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn sbpl_quoted(path: &Path) -> Result<String, ProfileError> {
    Ok(format!("\"{}\"", sbpl_inner(path)?))
}

fn ancestor_rules(paths: &[&Path]) -> Result<Vec<String>, ProfileError> {
    let mut ancestors = BTreeSet::new();
    for path in paths {
        let mut current = *path;
        loop {
            ancestors.insert(current.to_path_buf());
            let Some(parent) = current.parent() else {
                break;
            };
            if parent == current {
                break;
            }
            current = parent;
        }
    }
    let mut sorted: Vec<PathBuf> = ancestors.into_iter().collect();
    sorted.sort_by(|a, b| {
        let a = a.to_string_lossy();
        let b = b.to_string_lossy();
        a.len().cmp(&b.len()).then_with(|| a.cmp(&b))
    });
    sorted
        .iter()
        .map(|p| Ok(format!("    (literal {})", sbpl_quoted(p)?)))
        .collect()
}

fn find_unreplaced_placeholder(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if bytes[i] == b'_' && bytes[i + 1] == b'_' {
            let start = i;
            let mut j = i + 2;
            if j < bytes.len() && bytes[j].is_ascii_uppercase() {
                j += 1;
                while j < bytes.len()
                    && (bytes[j].is_ascii_uppercase()
                        || bytes[j].is_ascii_digit()
                        || bytes[j] == b'_')
                {
                    j += 1;
                }
                if j + 1 < bytes.len() && bytes[j] == b'_' && bytes[j + 1] == b'_' {
                    let end = j + 2;
                    return Some(text[start..end].to_owned());
                }
            }
        }
        i += 1;
    }
    None
}
