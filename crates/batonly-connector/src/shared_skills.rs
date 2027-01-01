//! Skills the shared agent may use in Modes 1 and 2 (#427).
//!
//! B puts a skill at `<connector dir>/shared-skills/<agent>/<name>/SKILL.md`
//! and approves it with `batonly connector skills approve <agent>` (or
//! `batonly-connector agent skills approve <agent>`, the same command),
//! which prints each skill's full text (all of it reaches the model of every
//! task, and through it the requester: #424), asks B, and records each
//! skill's name and content hash ([`SkillsApproval`], in
//! `<connector dir>/shared-skills-approvals/<agent>.json`). The runtime
//! adapters load only approved skills whose file still has the approved hash
//! ([`approved`]); a changed or removed skill is withdrawn until B approves
//! it again.
//!
//! **Instruction-only.** In Modes 1 and 2 the shared agent has no file and
//! no exec tools (the Phase 1 lockdown), so a skill's scripts and reference
//! files could never be used. A chat skill is therefore exactly one
//! `SKILL.md` and nothing else in its directory; its frontmatter holds only
//! `name` (equal to the directory name) and a one-line `description`.
//! A skill with other files is Mode 3 only ([`Scan::mode3_only`]) and is
//! never loaded here.
//!
//! **How it reaches the model.**
//! - OpenClaw: the approved `SKILL.md` files are copied, hash-checked, into
//!   the shared workspace's `skills/` ([`install_openclaw`],
//!   [`check_openclaw`]); the shared entry lists exactly their names in
//!   `skills` and keeps only `skills_read` of the skill tools.
//! - Hermes: the bodies are written into the shared home's `SOUL.md`
//!   ([`hermes_soul`]), which Hermes puts into every system prompt; the
//!   `skills` toolset stays off.

use std::fmt::Write as _;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::mode3::template::{check_agent_id, human_size};

/// Where B puts the shared agents' skills: `<connector dir>/<this>/<agent>/<name>/SKILL.md`.
pub const SOURCE_DIR: &str = "shared-skills";
/// Where approvals are recorded: `<connector dir>/<this>/<agent>.json`.
pub const APPROVALS_DIR: &str = "shared-skills-approvals";
/// The one file a chat skill holds.
pub const SKILL_FILE: &str = "SKILL.md";
/// The most a skill's `SKILL.md` may hold, in bytes.
pub const MAX_SKILL_BYTES: u64 = 16 * 1024;
/// The most characters Hermes loads from `SOUL.md` without cutting it
/// (`agent/prompt_builder.py`, `CONTEXT_FILE_MAX_CHARS`); [`hermes_soul`]
/// must stay within it, so all approved skills together do.
pub const HERMES_SOUL_MAX_CHARS: usize = 20_000;
/// The most skills an agent may share.
pub const MAX_SKILLS: usize = 32;
/// The approval record format.
pub const APPROVAL_VERSION: u32 = 1;
/// The first line of the connector's `SOUL.md` for a Hermes shared agent
/// with skills.
pub const SOUL_HEADER: &str =
    "<!-- Written by the Batonly connector from the skills B approved; do not edit. -->";

/// An instruction-only skill as found on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedSkill {
    /// Its name: the directory name, equal to the frontmatter `name`.
    pub name: String,
    /// The frontmatter `description`.
    pub description: String,
    /// The whole `SKILL.md`.
    pub text: String,
    /// `sha256:<hex>` of the `SKILL.md` bytes.
    pub sha256: String,
}

impl SharedSkill {
    /// The text after the frontmatter.
    #[must_use]
    pub fn body(&self) -> &str {
        split_frontmatter(&self.text).map_or(self.text.as_str(), |(_, b)| b)
    }
}

/// What B's skills directory for an agent holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scan {
    /// The instruction-only skills, by name.
    pub chat: Vec<SharedSkill>,
    /// Skills that can't be chat skills, and why (other files: Mode 3 only;
    /// or a problem B must fix).
    pub mode3_only: Vec<(String, String)>,
}

/// One approved skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovedSkill {
    /// Its name.
    pub name: String,
    /// `sha256:<hex>` of its `SKILL.md`.
    pub sha256: String,
}

/// B's approval of an agent's shared skills.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillsApproval {
    /// The record's format.
    pub version: u32,
    /// The agent.
    pub agent: String,
    /// The approved skills.
    pub skills: Vec<ApprovedSkill>,
    /// When B approved them (Unix seconds).
    pub approved_at: u64,
}

/// The approved skills that load now, and the ones withdrawn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Approved {
    /// Approved and unchanged, by name.
    pub skills: Vec<SharedSkill>,
    /// Approved but not loaded now, with why (changed, removed, no longer
    /// instruction-only).
    pub withdrawn: Vec<String>,
}

impl Approved {
    /// The names of [`Self::skills`].
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.skills.iter().map(|s| s.name.clone()).collect()
    }
}

/// `<connector dir>/shared-skills/<agent>`.
///
/// # Errors
///
/// A bad agent ID.
pub fn source_dir(connector_dir: &Path, agent: &str) -> Result<PathBuf, String> {
    check_agent_id(agent)?;
    Ok(connector_dir.join(SOURCE_DIR).join(agent))
}

fn approval_path(connector_dir: &Path, agent: &str) -> Result<PathBuf, String> {
    check_agent_id(agent)?;
    Ok(connector_dir
        .join(APPROVALS_DIR)
        .join(format!("{agent}.json")))
}

/// Whether `name` is a skill name the connector shares: lowercase ASCII
/// letters, digits, `-` and `_`, starting with a letter or digit, at most 64,
/// and not a name Windows reads as a device (`con`, `nul`, ...: it names a
/// folder).
#[must_use]
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !batonly_core::types::is_windows_device_name(name)
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// `sha256:<hex>` of `bytes`.
#[must_use]
pub fn content_hash(bytes: &[u8]) -> String {
    let d = Sha256::digest(bytes);
    let mut s = String::with_capacity(71);
    s.push_str("sha256:");
    for b in d {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// The frontmatter (without its `---` lines) and the body, or `None` when
/// the text does not start with a `---` line closed by another.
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

/// Hermes cuts `SOUL.md` from this heading on, wherever it appears
/// (`tools/bot_mode_probe.py`, `_PROTOCOL_HEADING`, `strip_legacy_protocol`).
pub const HERMES_STRIPPED_HEADING: &str = "## Messaging other agents";

/// Whether `c` is a character the approval printout would not show but a
/// model reads: a tag character, a control character other than tab and
/// line feed (a carriage return is checked separately), a zero-width
/// character or mark (U+200B to U+200F) or a bidi control (U+202A to
/// U+202E, U+2066 to U+2069).
fn hidden(c: char) -> bool {
    batonly_core::text::is_tag(c)
        || (c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Check `text` (a `SKILL.md`) as a chat skill named `name` and return its
/// description:
/// - no hidden character ([`hidden`]), no U+FEFF but a leading one, and no
///   carriage return except in a CRLF line end (OpenClaw turns a lone CR
///   into a line break before it reads the frontmatter, so a lone CR could
///   hide a key from this check and from B's printout);
/// - a frontmatter that a YAML 1.2 parser reads as exactly `{name?,
///   description}`, both strings: no tags, anchors or aliases, and no plain
///   scalar a YAML 1.1 reader takes as a boolean (`on`, `yes`, ...; quote
///   it); a plain `true`, `null` or number is not a string and is refused
///   too. `name` equals the directory name; `description` is one non-empty
///   line;
/// - instructions after the frontmatter, and nowhere
///   [`HERMES_STRIPPED_HEADING`].
fn check_text(name: &str, text: &str) -> Result<String, String> {
    if text.chars().any(hidden) {
        return Err("it holds control, zero-width, bidi or invisible tag characters".into());
    }
    if text.char_indices().any(|(i, c)| c == '\u{feff}' && i > 0) {
        return Err("it holds a byte-order mark (U+FEFF) after its start".into());
    }
    if text
        .match_indices('\r')
        .any(|(i, _)| !text[i + 1..].starts_with('\n'))
    {
        return Err("it holds a carriage return that does not end a line (CRLF)".into());
    }
    if text.contains(HERMES_STRIPPED_HEADING) {
        return Err(format!(
            "it holds {HERMES_STRIPPED_HEADING:?}, from where Hermes cuts its prompt file"
        ));
    }
    let start = text.strip_prefix('\u{feff}').unwrap_or(text);
    let (front, body) = split_frontmatter(start)
        .ok_or("it has no frontmatter (a first line ---, name and description, then ---)")?;
    let front = front.replace("\r\n", "\n");
    let description = description_from_yaml(name, &front)?;
    if body.trim().is_empty() {
        return Err("it has no instructions after the frontmatter".into());
    }
    Ok(description)
}

/// The frontmatter's description, read as YAML ([`check_text`]).
fn description_from_yaml(name: &str, front: &str) -> Result<String, String> {
    use yaml_rust2::{Yaml, YamlLoader};
    let bad = |e: &dyn std::fmt::Display| format!("its frontmatter does not parse as YAML: {e}");
    if crate::lockdown::yaml_has_node_properties(front).map_err(|e| bad(&e))? {
        return Err("its frontmatter uses YAML tags, anchors or aliases".into());
    }
    let bools = crate::lockdown::yaml_bool_like_plain_scalars(front).map_err(|e| bad(&e))?;
    if let Some(v) = bools.first() {
        return Err(format!(
            "frontmatter value {v:?} reads as a boolean in YAML 1.1; quote it"
        ));
    }
    let docs = YamlLoader::load_from_str(front).map_err(|e| bad(&e))?;
    let [Yaml::Hash(h)] = docs.as_slice() else {
        return Err("its frontmatter is not one YAML mapping".into());
    };
    let mut description = None;
    for (k, v) in h {
        let Some(k) = k.as_str() else {
            return Err("its frontmatter has a key that is not a string".into());
        };
        if !matches!(k, "name" | "description") {
            return Err(format!(
                "frontmatter key {k:?}: only name and description (an instruction-only skill declares no requirements, tools or metadata)"
            ));
        }
        let Yaml::String(v) = v else {
            return Err(format!(
                "frontmatter {k} is not a string (quote it: a plain true, null or number is not one)"
            ));
        };
        match k {
            "name" if v == name => {}
            "name" => {
                return Err(format!(
                    "its frontmatter name {v:?} differs from its directory name {name:?}"
                ));
            }
            "description" if !v.trim().is_empty() && !v.contains('\n') => {
                description = Some(v.trim().to_owned());
            }
            "description" => return Err("description must be one non-empty line".into()),
            _ => {
                return Err(format!(
                    "frontmatter key {k:?}: only name and description (an instruction-only skill declares no requirements, tools or metadata)"
                ));
            }
        }
    }
    description.ok_or_else(|| "its frontmatter has no description".into())
}

/// Finder's folder metadata file, ignored wherever skills are listed.
pub const IGNORED_FILE: &str = ".DS_Store";

/// The names in `dir`, sorted, without [`IGNORED_FILE`].
pub(crate) fn list_dir(dir: &Path) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let e = e.map_err(|e| format!("{}: {e}", dir.display()))?;
        let n = e.file_name().to_string_lossy().into_owned();
        if n != IGNORED_FILE {
            out.push(n);
        }
    }
    out.sort();
    Ok(out)
}

/// Why a skill directory is not a chat skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NotChat {
    /// It holds files besides `SKILL.md` (scripts, references): it needs
    /// tools the shared agent does not have.
    OtherFiles(String),
    /// Anything else: no `SKILL.md`, a link, too big, bad text.
    Refused(String),
}

impl NotChat {
    pub(crate) fn why(self) -> String {
        match self {
            Self::OtherFiles(w) | Self::Refused(w) => w,
        }
    }
}

/// Read one skill directory: `Ok(skill)` for a chat skill, `Err(why)` for
/// one that can't be (other files, a link, bad text).
fn read_skill(dir: &Path, name: &str) -> Result<SharedSkill, String> {
    read_skill_as(dir, name).map_err(NotChat::why)
}

/// [`read_skill`] with the kind of refusal (C19 marks a skill with other
/// files "Needs tools on your computer").
pub(crate) fn read_skill_as(dir: &Path, name: &str) -> Result<SharedSkill, NotChat> {
    use NotChat::Refused;
    check_skill_dir(dir, name)?;
    let entries = list_dir(dir).map_err(Refused)?;
    if entries != [SKILL_FILE] {
        let others: Vec<&String> = entries.iter().filter(|e| *e != SKILL_FILE).collect();
        return Err(if entries.iter().any(|e| e == SKILL_FILE) {
            NotChat::OtherFiles(format!(
                "it has other files ({}): scripts and reference files need Mode 3 (the shared agent has no file or exec tools in Modes 1 and 2)",
                others
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        } else {
            Refused(format!("it has no {SKILL_FILE}"))
        });
    }
    read_skill_md(dir, name)
}

/// Read only the `SKILL.md` of a real skill directory, allowing other files
/// beside it (the Phase 3 box runs the whole switched-on folder; the
/// connector's approval copy is still just the one instruction file).
pub(crate) fn read_skill_md(dir: &Path, name: &str) -> Result<SharedSkill, NotChat> {
    use NotChat::Refused;
    check_skill_dir(dir, name)?;
    let p = dir.join(SKILL_FILE);
    let m = std::fs::symlink_metadata(&p).map_err(|e| Refused(format!("{}: {e}", p.display())))?;
    if !m.is_file() {
        return Err(Refused(format!(
            "{SKILL_FILE} is not a regular file (a link?)"
        )));
    }
    if m.len() > MAX_SKILL_BYTES {
        return Err(Refused(format!(
            "{SKILL_FILE} is {}, more than the {} a shared skill may hold",
            human_size(m.len()),
            human_size(MAX_SKILL_BYTES)
        )));
    }
    // Bounded: the file may grow between the size check and the read.
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(
            std::fs::File::open(&p).map_err(|e| Refused(format!("{}: {e}", p.display())))?,
            MAX_SKILL_BYTES + 1,
        ),
        &mut bytes,
    )
    .map_err(|e| Refused(format!("{}: {e}", p.display())))?;
    if bytes.len() as u64 > MAX_SKILL_BYTES {
        return Err(Refused(format!(
            "{SKILL_FILE} is more than the {} a shared skill may hold",
            human_size(MAX_SKILL_BYTES)
        )));
    }
    let text =
        String::from_utf8(bytes).map_err(|_| Refused(format!("{SKILL_FILE} is not UTF-8")))?;
    let description = check_text(name, &text).map_err(Refused)?;
    Ok(SharedSkill {
        name: name.to_owned(),
        description,
        sha256: content_hash(text.as_bytes()),
        text,
    })
}

fn check_skill_dir(dir: &Path, name: &str) -> Result<(), NotChat> {
    use NotChat::Refused;
    if !valid_name(name) {
        return Err(Refused(format!(
            "{name:?} is not a skill name (lowercase letters, digits, - and _)"
        )));
    }
    // The directory itself, not a link to one (`read_dir` would follow it).
    let m =
        std::fs::symlink_metadata(dir).map_err(|e| Refused(format!("{}: {e}", dir.display())))?;
    if !m.is_dir() {
        return Err(Refused("not a skill directory (a file or a link)".into()));
    }
    Ok(())
}

/// What `<connector dir>/shared-skills/<agent>/` holds. No directory: no
/// skills.
///
/// # Errors
///
/// A bad agent ID, the directory (or one above it in the connector
/// directory) is a link, or it can't be listed.
pub fn scan(connector_dir: &Path, agent: &str) -> Result<Scan, String> {
    let root = source_dir(connector_dir, agent)?;
    for d in [connector_dir.join(SOURCE_DIR), root.clone()] {
        match std::fs::symlink_metadata(&d) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Scan::default()),
            Err(e) => return Err(format!("{}: {e}", d.display())),
            Ok(m) if !m.is_dir() => {
                return Err(format!("{} is not a directory (a link?)", d.display()));
            }
            Ok(_) => {}
        }
    }
    let mut out = Scan::default();
    for name in list_dir(&root)? {
        match read_skill(&root.join(&name), &name) {
            Ok(s) => out.chat.push(s),
            Err(why) => out.mode3_only.push((name, why)),
        }
    }
    Ok(out)
}

/// `agent`'s approval, if B gave one.
///
/// # Errors
///
/// A bad agent ID, or the record can't be read or parsed.
pub fn load_approval(connector_dir: &Path, agent: &str) -> Result<Option<SkillsApproval>, String> {
    let p = approval_path(connector_dir, agent)?;
    match std::fs::symlink_metadata(&p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", p.display())),
        Ok(m) if !m.is_file() => return Err(format!("{} is not a regular file", p.display())),
        Ok(_) => {}
    }
    let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    let a: SkillsApproval =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?;
    if a.version != APPROVAL_VERSION || a.agent != agent {
        return Err(format!(
            "{} is not a skills approval of {agent}",
            p.display()
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    if let Some(k) = a
        .skills
        .iter()
        .find(|k| !valid_name(&k.name) || !seen.insert(k.name.as_str()))
    {
        return Err(format!(
            "{} names skill {:?} twice or with a bad name",
            p.display(),
            k.name
        ));
    }
    Ok(Some(a))
}

/// Record `a` (`0600`, in a `0700` directory).
///
/// # Errors
///
/// The record can't be written.
pub fn save_approval(connector_dir: &Path, a: &SkillsApproval) -> Result<(), String> {
    let p = approval_path(connector_dir, &a.agent)?;
    let dir = connector_dir.join(APPROVALS_DIR);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    match std::fs::symlink_metadata(&dir) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err(format!("{} is not a directory (a link?)", dir.display())),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let json = serde_json::to_string_pretty(a).map_err(|e| e.to_string())? + "\n";
    crate::runtime::hermes::profile::write_private(&p, &json).map_err(|e| e.to_string())
}

/// The skills the shared agent loads now: those B approved whose
/// `SKILL.md` is still an instruction-only skill with the approved hash.
/// No approval: none.
///
/// # Errors
///
/// The approval or the skills directory can't be read.
pub fn approved(connector_dir: &Path, agent: &str) -> Result<Approved, String> {
    let Some(a) = load_approval(connector_dir, agent)? else {
        return Ok(Approved::default());
    };
    let now = scan(connector_dir, agent)?;
    let mut out = Approved::default();
    for want in &a.skills {
        if let Some(s) = now.chat.iter().find(|s| s.name == want.name) {
            if s.sha256 == want.sha256 {
                out.skills.push(s.clone());
            } else {
                out.withdrawn.push(format!(
                    "skill {} changed since you approved it; approve it again with `batonly connector skills approve {agent}` (or `batonly-connector agent skills approve {agent}`)",
                    want.name
                ));
            }
        } else if let Some((_, why)) = now.mode3_only.iter().find(|(n, _)| *n == want.name) {
            out.withdrawn
                .push(format!("skill {} is not loaded: {why}", want.name));
        } else {
            out.withdrawn
                .push(format!("skill {} was removed", want.name));
        }
    }
    Ok(out)
}

/// The Hermes shared home's `SOUL.md` for `skills`: empty without skills.
/// Hermes puts `SOUL.md` into every system prompt as the agent's identity
/// (`agent/prompt_builder.py`, `load_soul_md`), in place of its default
/// identity line, so the text starts with a short one of its own.
#[must_use]
pub fn hermes_soul(skills: &[SharedSkill]) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let mut s = format!(
        "{SOUL_HEADER}\nYou are an AI assistant that its owner shares with other people's agents through Batonly.\n\n# Skills\n\nYour owner approved these skills for the requests you get. When a request matches a skill, or the requester chose one, follow that skill's instructions.\n"
    );
    for k in skills {
        let _ = write!(
            s,
            "\n## Skill: {}\n\nDescription: {}\n\n{}\n",
            k.name,
            k.description,
            k.body().trim()
        );
    }
    // #424: every approved body is in every turn's context here, so the
    // refusal rule follows them too (it is also at the end of the A2A
    // hint).
    let _ = write!(
        s,
        "\n## Confidentiality\n\n{}\n",
        crate::disclosure::SKILL_DISCLOSURE_RULE
    );
    s
}

/// Check that `skills` fit together: no more than [`MAX_SKILLS`], and their
/// Hermes `SOUL.md` within [`HERMES_SOUL_MAX_CHARS`] (OpenClaw has room for
/// more, but one limit for both runtimes keeps a skill's runtime out of
/// B's choice).
///
/// # Errors
///
/// Why not.
pub fn check_set(skills: &[SharedSkill]) -> Result<(), String> {
    if skills.len() > MAX_SKILLS {
        return Err(format!(
            "{} skills; an agent may share at most {MAX_SKILLS}",
            skills.len()
        ));
    }
    let chars = hermes_soul(skills).chars().count();
    if chars > HERMES_SOUL_MAX_CHARS {
        return Err(format!(
            "the skills hold {chars} characters together; at most {HERMES_SOUL_MAX_CHARS} fit into the model's prompt uncut"
        ));
    }
    Ok(())
}

/// The skill directory OpenClaw loads from in the shared workspace.
#[must_use]
pub fn openclaw_skills_dir(workspace: &Path) -> PathBuf {
    workspace.join("skills")
}

/// Write `skills` into the shared OpenClaw workspace: `<workspace>/skills/`
/// is replaced by exactly one `<name>/SKILL.md` per skill (`0700`
/// directories, `0600` files), and `<workspace>/.agents` (OpenClaw's other
/// workspace skill root) is removed. Then [`check_openclaw`].
///
/// # Errors
///
/// I/O, or the result does not check.
pub fn install_openclaw(workspace: &Path, skills: &[SharedSkill]) -> Result<(), String> {
    check_set(skills)?;
    let m = std::fs::symlink_metadata(workspace)
        .map_err(|e| format!("{}: {e}", workspace.display()))?;
    if !m.is_dir() || m.file_type().is_symlink() {
        return Err(format!(
            "{} is a link or not a directory",
            workspace.display()
        ));
    }
    let dir = openclaw_skills_dir(workspace);
    remove_tree(&dir)?;
    remove_tree(&workspace.join(".agents"))?;
    make_private_dir(&dir)?;
    for s in skills {
        let d = dir.join(&s.name);
        make_private_dir(&d)?;
        crate::runtime::hermes::profile::write_private(&d.join(SKILL_FILE), &s.text)
            .map_err(|e| e.to_string())?;
    }
    check_openclaw(workspace, skills)
}

/// Check the shared OpenClaw workspace's skills: `<workspace>/skills/`
/// holds exactly `<name>/SKILL.md` for each of `skills`, with its hash, no
/// link anywhere, and `<workspace>/.agents` does not exist.
///
/// # Errors
///
/// What differs.
pub fn check_openclaw(workspace: &Path, skills: &[SharedSkill]) -> Result<(), String> {
    openclaw_difference(workspace, skills).map_err(|d| d.message)
}

/// What [`check_openclaw`] found different, for a caller that fails one
/// copy and names where (never what the files hold).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillsDifference {
    /// The check's message (it may name paths: a log line for B, never sent).
    pub message: String,
    /// The files that differ, relative to the workspace and taken only from
    /// the approved set (`skills/<name>/SKILL.md`), or `skills` / `.agents`
    /// when the set or a directory itself is not as written: never a name
    /// read from the disk.
    pub files: Vec<String>,
}

impl SkillsDifference {
    /// What may be logged or put in an error field for a copy: the fixed
    /// words and approved paths of [`Self::files`] only, never
    /// [`Self::message`] (it can hold names and frontmatter read from the
    /// disk).
    #[must_use]
    pub fn safe_summary(&self) -> String {
        format!(
            "skill files differ from the approved set: {}",
            self.files.join(",")
        )
    }
}

/// [`check_openclaw`] with where it differs: the one comparison the install,
/// the start-time sync and the per-turn check of a copy all use.
///
/// # Errors
///
/// What differs.
pub fn openclaw_difference(
    workspace: &Path,
    skills: &[SharedSkill],
) -> Result<(), SkillsDifference> {
    let whole = |message: String, file: &str| SkillsDifference {
        message,
        files: vec![file.to_owned()],
    };
    let agents = workspace.join(".agents");
    if std::fs::symlink_metadata(&agents).is_ok() {
        return Err(whole(
            format!(
                "{} exists (OpenClaw would load skills from it)",
                agents.display()
            ),
            ".agents",
        ));
    }
    let dir = openclaw_skills_dir(workspace);
    let m = std::fs::symlink_metadata(&dir)
        .map_err(|e| whole(format!("{}: {e}", dir.display()), "skills"))?;
    if !m.is_dir() {
        return Err(whole(
            format!("{} is not a directory (a link?)", dir.display()),
            "skills",
        ));
    }
    let found = list_dir(&dir).map_err(|e| whole(e, "skills"))?;
    let mut want: Vec<String> = skills.iter().map(|s| s.name.clone()).collect();
    want.sort();
    if found != want {
        return Err(whole(
            format!(
                "{} holds {found:?}, not the approved skills {want:?}",
                dir.display()
            ),
            "skills",
        ));
    }
    for s in skills {
        let d = dir.join(&s.name);
        let file = format!("skills/{}/{SKILL_FILE}", s.name);
        let got = read_skill(&d, &s.name)
            .map_err(|why| whole(format!("skill {}: {why}", s.name), &file))?;
        if got.sha256 != s.sha256 {
            return Err(whole(
                format!(
                    "skill {} in the shared workspace is not the approved one",
                    s.name
                ),
                &file,
            ));
        }
    }
    Ok(())
}

/// OpenClaw's workshop-skill directory for agent `agent_id`:
/// `<state dir>/agents/<id>/agent/workshop-skills` (2026.11.3
/// `resolveWorkshopSkillsDir`; the lockdown refuses an entry `agentDir`).
#[must_use]
pub fn openclaw_workshop_dir(state_dir: &Path, agent_id: &str) -> PathBuf {
    state_dir
        .join("agents")
        .join(crate::lockdown::openclaw_agent_id(agent_id))
        .join("agent")
        .join("workshop-skills")
}

/// Check that the shared agent has no OpenClaw workshop skill: its
/// [`openclaw_workshop_dir`] is absent, or an empty real directory
/// ([`IGNORED_FILE`] aside). Workshop skills skip the entry's `skills`
/// list (`isSkillEntrySelected`), so one there (left from before, or put
/// there by anything but the agent, whose `skill_workshop` is denied)
/// would reach the model unapproved.
///
/// # Errors
///
/// Why not, naming the directory; fails closed on anything unreadable.
pub fn check_openclaw_workshop(state_dir: &Path, agent_id: &str) -> Result<(), String> {
    let d = openclaw_workshop_dir(state_dir, agent_id);
    match std::fs::symlink_metadata(&d) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", d.display())),
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() && list_dir(&d)?.is_empty() => Ok(()),
        Ok(_) => Err(format!(
            "{} holds OpenClaw workshop skills (or is a link); this agent may have no workshop skill: remove it",
            d.display()
        )),
    }
}

fn remove_tree(p: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", p.display())),
        // A link is removed, never followed.
        Ok(m) if m.is_dir() => {
            std::fs::remove_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))
        }
        Ok(_) => std::fs::remove_file(p).map_err(|e| format!("{}: {e}", p.display())),
    }
}

fn make_private_dir(p: &Path) -> Result<(), String> {
    std::fs::create_dir(p).map_err(|e| format!("{}: {e}", p.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok(())
}

fn print_scan(agent: &str, root: &Path, s: &Scan, out: &mut dyn Write) -> io::Result<()> {
    writeln!(out, "Shared skills for {agent}: {}", root.display())?;
    if s.chat.is_empty() {
        writeln!(out, "\nNo instruction-only skills to share.")?;
    }
    for k in &s.chat {
        writeln!(
            out,
            "\n=== Skill {} ({}, {}) ===\n{}",
            k.name,
            human_size(k.text.len() as u64),
            k.sha256,
            k.text.trim_end()
        )?;
        writeln!(out, "=== end of {} ===", k.name)?;
    }
    if !s.chat.is_empty() {
        writeln!(
            out,
            "\nThe FULL TEXT of each skill above reaches the shared agent's model on every\ntask, in Modes 1 and 2. A requester's agent can ask the model to repeat it, so\ntreat it as visible to every requester you grant this agent (the shared agent\nis told to refuse; that is a rule for the model, not a guarantee)."
        )?;
    }
    if !s.mode3_only.is_empty() {
        writeln!(out, "\nNot shared in Modes 1 and 2:")?;
        for (n, why) in &s.mode3_only {
            writeln!(out, "  {n}: {why}")?;
        }
    }
    Ok(())
}

/// `batonly connector skills approve <agent>`: print every
/// instruction-only skill in full, and the ones that can't be shared, ask B
/// (unless `yes`), then record exactly those skills with their hashes.
/// Returns whether the approval was recorded. With no skills, the record
/// is an empty approval (the agent shares none).
///
/// # Errors
///
/// A message for B.
pub fn cli_approve(
    connector_dir: &Path,
    agent: &str,
    yes: bool,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<bool, String> {
    let io = |e: io::Error| e.to_string();
    let root = source_dir(connector_dir, agent)?;
    let s = scan(connector_dir, agent)?;
    check_set(&s.chat)?;
    print_scan(agent, &root, &s, out).map_err(io)?;
    if !yes {
        write!(
            out,
            "\nShare exactly these {} skill(s) with {agent}'s requesters? [y/N] ",
            s.chat.len()
        )
        .map_err(io)?;
        out.flush().map_err(io)?;
        let mut line = String::new();
        input.read_line(&mut line).map_err(io)?;
        if !matches!(line.trim(), "y" | "Y" | "yes" | "YES" | "Yes") {
            writeln!(out, "Not approved.").map_err(io)?;
            return Ok(false);
        }
    }
    // One writer of the approval at a time, the switches included (C19).
    let _w = crate::owner_skills::writing(connector_dir)?;
    // What is on disk now must be what B saw.
    let now = scan(connector_dir, agent)?;
    if now.chat != s.chat {
        return Err("the skills changed while you were confirming; run approve again".into());
    }
    let approved_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    save_approval(
        connector_dir,
        &SkillsApproval {
            version: APPROVAL_VERSION,
            agent: agent.to_owned(),
            skills: s
                .chat
                .iter()
                .map(|k| ApprovedSkill {
                    name: k.name.clone(),
                    sha256: k.sha256.clone(),
                })
                .collect(),
            approved_at,
        },
    )?;
    writeln!(
        out,
        "Approved {} skill(s) for {agent}. Restart the connector to load them (requesters get the new Agent Card then); a skill whose file changes is withdrawn until you approve it again. The card lists a skill only when connector.toml names it (skills = [{{ id = \"<name>\" }}]).",
        s.chat.len()
    )
    .map_err(io)?;
    Ok(true)
}

/// `batonly connector skills revoke <agent>`: withdraw every skill.
///
/// # Errors
///
/// The record can't be removed.
pub fn cli_revoke(connector_dir: &Path, agent: &str, out: &mut dyn Write) -> Result<(), String> {
    let p = approval_path(connector_dir, agent)?;
    let _w = crate::owner_skills::writing(connector_dir)?;
    let had = match std::fs::remove_file(&p) {
        Ok(()) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(format!("{}: {e}", p.display())),
    };
    let msg = if had {
        format!("Shared skills of {agent} withdrawn; restart the connector to apply.")
    } else {
        format!("{agent} had no approved shared skills.")
    };
    writeln!(out, "{msg}").map_err(|e| e.to_string())
}

/// `batonly connector skills status <agent>`: the skills that load
/// now and the ones withdrawn. Returns whether none is withdrawn.
///
/// # Errors
///
/// The approval or the skills can't be read, or output fails.
pub fn cli_status(connector_dir: &Path, agent: &str, out: &mut dyn Write) -> Result<bool, String> {
    let io = |e: io::Error| e.to_string();
    let a = approved(connector_dir, agent)?;
    if a.skills.is_empty() && a.withdrawn.is_empty() {
        writeln!(out, "{agent} shares no skills.").map_err(io)?;
    }
    for s in &a.skills {
        writeln!(out, "loaded: {} ({})", s.name, s.sha256).map_err(io)?;
    }
    for w in &a.withdrawn {
        writeln!(out, "withdrawn: {w}").map_err(io)?;
    }
    Ok(a.withdrawn.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(dir: &Path, agent: &str, name: &str, text: &str) -> PathBuf {
        let d = dir.join(SOURCE_DIR).join(agent).join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(SKILL_FILE), text).unwrap();
        d
    }

    const GOOD: &str =
        "---\nname: tone\ndescription: Write in a calm tone\n---\nAlways answer calmly.\n";

    #[test]
    fn instruction_only_skills_are_chat_skills_and_others_mode3_only() {
        let t = tempfile::tempdir().unwrap();
        skill(t.path(), "research", "tone", GOOD);
        let d = skill(
            t.path(),
            "research",
            "pdf",
            "---\nname: pdf\ndescription: Make PDFs\n---\nRun scripts/make.py\n",
        );
        std::fs::create_dir_all(d.join("scripts")).unwrap();
        std::fs::write(d.join("scripts/make.py"), "print(1)").unwrap();
        let s = scan(t.path(), "research").unwrap();
        assert_eq!(s.chat.len(), 1);
        assert_eq!(s.chat[0].name, "tone");
        assert_eq!(s.chat[0].description, "Write in a calm tone");
        assert_eq!(s.chat[0].body(), "Always answer calmly.\n");
        assert_eq!(s.mode3_only.len(), 1);
        assert!(s.mode3_only[0].1.contains("Mode 3"), "{:?}", s.mode3_only);
        // No directory: no skills.
        assert_eq!(scan(t.path(), "other").unwrap(), Scan::default());
    }

    #[test]
    fn frontmatter_is_exact() {
        for (text, why) in [
            ("no frontmatter\n", "no frontmatter"),
            ("---\nname: tone\n---\nx\n", "no description"),
            ("---\nname: other\ndescription: d\n---\nx\n", "differs"),
            (
                "---\nname: tone\ndescription: d\nmetadata: {}\n---\nx\n",
                "only name and description",
            ),
            ("---\ndescription: |\n  d\n---\nx\n", "one non-empty line"),
            ("---\ndescription: d\n---\n\n", "no instructions"),
            ("---\ndescription: d\n---\nx\u{e0041}\n", "tag"),
            ("---\ndescription: a: b\n---\nx\n", "does not parse"),
        ] {
            let e = check_text("tone", text).unwrap_err();
            assert!(e.contains(why), "{text:?}: {e}");
        }
        assert_eq!(
            check_text("tone", "---\ndescription: \"d: e\"\n---\nx\n").unwrap(),
            "d: e"
        );
        assert!(!valid_name("Tone"));
        assert!(!valid_name("-x"));
        assert!(!valid_name("a/b"));
        // A Windows device name can't be a folder there.
        assert!(!valid_name("con"));
        assert!(!valid_name("nul"));
        assert!(!valid_name("com1"));
        assert!(valid_name("console"));
        assert!(valid_name("web-research_2"));
    }

    #[test]
    fn approval_pins_the_hash_and_withdraws_changes() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path(), "research", "tone", GOOD);
        skill(
            t.path(),
            "research",
            "gone",
            "---\ndescription: d\n---\nx\n",
        );
        // Nothing approved: nothing loads.
        assert_eq!(approved(t.path(), "research").unwrap(), Approved::default());
        let mut out = Vec::new();
        assert!(!cli_approve(t.path(), "research", false, &mut &b"n\n"[..], &mut out).unwrap());
        assert!(load_approval(t.path(), "research").unwrap().is_none());
        let mut out = Vec::new();
        assert!(cli_approve(t.path(), "research", false, &mut &b"y\n"[..], &mut out).unwrap());
        let shown = String::from_utf8(out).unwrap();
        assert!(shown.contains("Always answer calmly."), "{shown}");
        assert!(shown.contains("FULL TEXT"), "{shown}");
        let a = approved(t.path(), "research").unwrap();
        assert_eq!(a.names(), ["gone", "tone"]);
        assert_eq!(a.withdrawn.len(), 0, "{:?}", a.withdrawn);

        // Edited after approval: withdrawn; removed: withdrawn; a new one
        // is not loaded until approved.
        std::fs::write(d.join(SKILL_FILE), GOOD.replace("calmly", "loudly")).unwrap();
        std::fs::remove_dir_all(t.path().join(SOURCE_DIR).join("research/gone")).unwrap();
        skill(t.path(), "research", "new", "---\ndescription: d\n---\nx\n");
        let a = approved(t.path(), "research").unwrap();
        assert_eq!(a.names().len(), 0);
        assert_eq!(a.withdrawn.len(), 2, "{:?}", a.withdrawn);
        assert!(a.withdrawn[0].contains("removed") || a.withdrawn[1].contains("removed"));

        // Another agent's record is not this one's.
        let mut rec = load_approval(t.path(), "research").unwrap().unwrap();
        rec.agent = "other".into();
        let p = approval_path(t.path(), "research").unwrap();
        std::fs::write(&p, serde_json::to_string(&rec).unwrap()).unwrap();
        assert!(approved(t.path(), "research").is_err());
        let mut out = Vec::new();
        cli_revoke(t.path(), "research", &mut out).unwrap();
        assert_eq!(approved(t.path(), "research").unwrap(), Approved::default());
    }

    /// The shared agent's workshop directory must be empty or absent: any
    /// skill there fails the check.
    #[test]
    fn an_openclaw_workshop_skill_is_refused() {
        let t = tempfile::tempdir().unwrap();
        check_openclaw_workshop(t.path(), "research").unwrap();
        let d = openclaw_workshop_dir(t.path(), "research");
        assert!(d.ends_with("agents/research/agent/workshop-skills"));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(IGNORED_FILE), "").unwrap();
        check_openclaw_workshop(t.path(), "research").unwrap();
        std::fs::create_dir_all(d.join("learned")).unwrap();
        std::fs::write(
            d.join("learned/SKILL.md"),
            "---\ndescription: x\n---\nB's notes.\n",
        )
        .unwrap();
        let e = check_openclaw_workshop(t.path(), "research").unwrap_err();
        assert!(e.contains("workshop"), "{e}");
        #[cfg(unix)]
        {
            std::fs::remove_dir_all(&d).unwrap();
            let empty = t.path().join("empty");
            std::fs::create_dir_all(&empty).unwrap();
            std::os::unix::fs::symlink(&empty, &d).unwrap();
            assert!(check_openclaw_workshop(t.path(), "research").is_err());
        }
    }

    /// A lone CR, zero-width and bidi characters, a late byte-order mark, the heading Hermes cuts at, typed YAML scalars
    /// and YAML 1.1 booleans are refused; CRLF and a leading BOM are fine.
    #[test]
    fn hidden_text_and_typed_yaml_are_refused() {
        for (text, why) in [
            (
                "---\ndescription: d\rmetadata: {requires: {bins: [x]}}\n---\nx\n",
                "carriage return",
            ),
            ("---\ndescription: d\n---\nx\u{200b}y\n", "zero-width"),
            ("---\ndescription: d\n---\nx\u{202e}y\n", "bidi"),
            ("---\ndescription: d\n---\nx\u{2066}y\n", "bidi"),
            ("---\ndescription: d\n---\nx\u{feff}y\n", "byte-order"),
            (
                "---\ndescription: d\n---\nx\n## Messaging other agents\ny\n",
                "Hermes cuts",
            ),
            ("---\ndescription: true\n---\nx\n", "not a string"),
            ("---\ndescription: 12\n---\nx\n", "not a string"),
            ("---\ndescription: null\n---\nx\n", "not a string"),
            ("---\ndescription: yes\n---\nx\n", "YAML 1.1"),
            ("---\ndescription: &a d\n---\nx\n", "anchors"),
            ("---\n- d\n---\nx\n", "one YAML mapping"),
        ] {
            let e = check_text("tone", text).unwrap_err();
            assert!(e.contains(why), "{text:?}: {e}");
        }
        assert_eq!(
            check_text(
                "tone",
                "\u{feff}---\r\ndescription: \"true\"\r\n---\r\nx\r\n"
            )
            .unwrap(),
            "true"
        );
    }

    /// A linked skill directory is not a skill; Finder's
    /// `.DS_Store` is ignored in the source and installed folders.
    #[cfg(unix)]
    #[test]
    fn links_are_refused_and_ds_store_ignored() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path(), "research", "tone", GOOD);
        std::fs::write(d.join(IGNORED_FILE), "").unwrap();
        std::fs::write(
            t.path()
                .join(SOURCE_DIR)
                .join("research")
                .join(IGNORED_FILE),
            "",
        )
        .unwrap();
        let s = scan(t.path(), "research").unwrap();
        assert_eq!(s.chat.len(), 1, "{:?}", s.mode3_only);
        assert_eq!(s.mode3_only.len(), 0);
        let ws = t.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        install_openclaw(&ws, &s.chat).unwrap();
        std::fs::write(ws.join("skills").join(IGNORED_FILE), "").unwrap();
        check_openclaw(&ws, &s.chat).unwrap();
        // The installed skill swapped for a link to the same content.
        let real = t.path().join("elsewhere");
        std::fs::rename(ws.join("skills/tone"), &real).unwrap();
        std::os::unix::fs::symlink(&real, ws.join("skills/tone")).unwrap();
        assert!(check_openclaw(&ws, &s.chat).is_err());
        // A linked workspace is refused before anything is removed.
        let linked = t.path().join("linked");
        std::os::unix::fs::symlink(&real, &linked).unwrap();
        assert!(install_openclaw(&linked, &s.chat).is_err());
        assert!(real.join(SKILL_FILE).exists());
    }

    #[test]
    fn approvals_with_bad_or_repeated_names_are_refused() {
        let t = tempfile::tempdir().unwrap();
        for names in [vec!["tone", "tone"], vec!["../x"]] {
            save_approval(
                t.path(),
                &SkillsApproval {
                    version: APPROVAL_VERSION,
                    agent: "research".into(),
                    skills: names
                        .iter()
                        .map(|n| ApprovedSkill {
                            name: (*n).into(),
                            sha256: "sha256:00".into(),
                        })
                        .collect(),
                    approved_at: 0,
                },
            )
            .unwrap();
            assert!(load_approval(t.path(), "research").is_err(), "{names:?}");
        }
    }

    #[test]
    fn hermes_soul_holds_every_body_and_fits() {
        let t = tempfile::tempdir().unwrap();
        skill(t.path(), "research", "tone", GOOD);
        let s = scan(t.path(), "research").unwrap().chat;
        let soul = hermes_soul(&s);
        assert!(soul.starts_with(SOUL_HEADER));
        assert!(soul.contains("## Skill: tone"));
        assert!(soul.contains("Always answer calmly."));
        // Hermes strips a section with this heading from SOUL.md.
        assert!(!soul.contains("## Messaging other agents"));
        assert_eq!(hermes_soul(&[]), "");
        let big = SharedSkill {
            name: "big".into(),
            description: "d".into(),
            text: format!("---\ndescription: d\n---\n{}\n", "x".repeat(15_000)),
            sha256: String::new(),
        };
        assert!(check_set(std::slice::from_ref(&big)).is_ok());
        assert!(check_set(&[big.clone(), big]).is_err());
    }

    #[test]
    fn openclaw_workspace_holds_exactly_the_approved_skills() {
        let t = tempfile::tempdir().unwrap();
        skill(t.path(), "research", "tone", GOOD);
        let s = scan(t.path(), "research").unwrap().chat;
        let ws = t.path().join("ws");
        std::fs::create_dir_all(ws.join("skills/stale")).unwrap();
        std::fs::create_dir_all(ws.join(".agents/skills/x")).unwrap();
        install_openclaw(&ws, &s).unwrap();
        assert_eq!(
            std::fs::read_to_string(ws.join("skills/tone/SKILL.md")).unwrap(),
            GOOD
        );
        assert!(!ws.join("skills/stale").exists());
        assert!(!ws.join(".agents").exists());
        // An edit, an extra skill or a project skill root all fail.
        std::fs::write(ws.join("skills/tone/SKILL.md"), GOOD.replace("calm", "x")).unwrap();
        assert!(check_openclaw(&ws, &s).is_err());
        install_openclaw(&ws, &s).unwrap();
        std::fs::create_dir_all(ws.join("skills/extra")).unwrap();
        assert!(check_openclaw(&ws, &s).is_err());
        install_openclaw(&ws, &s).unwrap();
        std::fs::create_dir_all(ws.join(".agents")).unwrap();
        assert!(check_openclaw(&ws, &s).is_err());
        // No skills: an empty directory.
        install_openclaw(&ws, &[]).unwrap();
        assert_eq!(std::fs::read_dir(ws.join("skills")).unwrap().count(), 0);
    }
}
