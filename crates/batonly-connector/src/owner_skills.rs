//! What the agent offers, chosen by the owner (C19, #1420; the note's part
//! two, N19): the owner's own skills in their OpenClaw or Hermes, each
//! switched on or off, and two switches for the whole agent, "Something
//! else" and "Ask me before each task". The app's control ops
//! (`skill.list`, `skill.switch_on`, `skill.switch_off`,
//! `sharing.something_else_on`, `sharing.something_else_off`, and C20's
//! `card.sentence_set`) and the terminal (`batonly connector skills
//! list|on|off|something-else|ask`) both call the functions here; neither
//! has rules of its own.
//!
//! **Reading the owner's skills.** Only the skill folders the agent program
//! itself loads from, found without reading its settings ([`roots`]):
//! OpenClaw's personal skills (`<home>/.agents/skills`) and its managed
//! skills (`<state dir>/skills`), and Hermes's `<home>/skills`, where a
//! folder without a `SKILL.md` is a category holding skills one level down.
//! Nothing there is ever written. No link is followed (a root, a category
//! or a skill folder that is a link is skipped), nothing outside the root
//! is read, and of a skill only its folder's names and at most
//! [`MAX_SKILL_BYTES`](crate::shared_skills::MAX_SKILL_BYTES) (+1) of its
//! `SKILL.md` are read. An OpenClaw agent's own workspace skills and
//! Hermes profiles' skills are not listed: finding them needs the
//! program's settings (N19's skip line).
//!
//! **Which can be offered** is #427's rule, unchanged
//! ([`crate::shared_skills`]): one `SKILL.md`, a name and a one-line
//! description. A skill with other files is [`Offer::NeedsTools`]; one
//! refused for anything else (its text, its size, a link) is
//! [`Offer::Refused`].
//!
//! **Switching on** copies the `SKILL.md` into Batonly's own folder
//! (`<connector dir>/shared-skills/<agent>/<name>/SKILL.md`), approves and
//! pins it with its SHA-256 in #427's approval record, and records where it
//! came from in the owner's switches ([`OwnerSwitches`], the file
//! `<connector dir>/owner-switches/<agent>.json`, `0600` in a `0700`
//! folder). The shared agent loads it at the connector's next start, which
//! the running connector makes at a quiet moment (the daemon's skills
//! watch). Every skill starts off.
//!
//! **A changed source.** [`check_sources`] compares each switched-on
//! skill's source with its pin. A skill whose source changed, went away or
//! can no longer be offered is withdrawn (its approval and copy go) and
//! keeps a row marked [`Row::changed`] until it is switched on again or
//! off. Batonly's copy never changes by itself.
//!
//! **Already-admitted friends.** Admission reads [`view`] at every card
//! (`policy::AgentOffer::owner`), so a switch turned off stops the next
//! card of every friend, and one turned on applies to them too
//! ([`OwnerView`]).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::cards::{CardSetting, Sentence};
use crate::daemon::RuntimeConfig;
use crate::shared_skills::{self, ApprovedSkill, NotChat, SKILL_FILE, SharedSkill, SkillsApproval};

/// Where the owner's switches are kept: `<connector dir>/<this>/<agent>.json`.
pub const SWITCHES_DIR: &str = "owner-switches";
/// The switches record's format.
pub const SWITCHES_VERSION: u32 = 1;
/// How long a writer waits for another (the app and a terminal at once).
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// One of the program's own skill folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootKind {
    /// OpenClaw: `<home>/.agents/skills`.
    OpenclawPersonal,
    /// OpenClaw: `<state dir>/skills`.
    OpenclawManaged,
    /// Hermes: `<home>/skills`, with categories.
    Hermes,
    /// Phase 3 box setup: `<box root>/switched-on/<agent>`.
    BoxSwitchedOn,
}

/// A skill folder of the owner's program, in the order the program
/// prefers it when two hold the same name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    /// Which one.
    pub kind: RootKind,
    /// Its path.
    pub dir: PathBuf,
}

/// The owner's skill folders for `runtime`, from the process's
/// environment. None for the fake runtime.
#[must_use]
pub fn roots(runtime: &RuntimeConfig) -> Vec<Root> {
    roots_from(runtime, &|k| std::env::var_os(k), cfg!(windows))
}

/// [`roots`] from the variables `env` returns.
#[must_use]
pub fn roots_from(
    runtime: &RuntimeConfig,
    env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    windows: bool,
) -> Vec<Root> {
    match runtime {
        RuntimeConfig::Fake { .. } | RuntimeConfig::Boxed {} => Vec::new(),
        RuntimeConfig::Openclaw {
            config_path,
            state_dir,
            ..
        } => {
            let mut v = Vec::new();
            // OpenClaw's own precedence: personal before managed.
            if let Some(h) = crate::runtime::subscription::openclaw_home(env) {
                v.push(Root {
                    kind: RootKind::OpenclawPersonal,
                    dir: h.join(".agents").join("skills"),
                });
            }
            let cp = config_path.clone().unwrap_or_default();
            if let Some(s) =
                crate::runtime::subscription::openclaw_state_dir(state_dir.as_deref(), &cp, env)
            {
                v.push(Root {
                    kind: RootKind::OpenclawManaged,
                    dir: s.join("skills"),
                });
            }
            v
        }
        RuntimeConfig::Hermes { .. } => {
            // The home the owner's Hermes uses: `HERMES_HOME` when set,
            // else the first of its defaults that exists.
            let homes = crate::runtime::hermes::profile::own_hermes_homes_from(env, windows);
            let set = env("HERMES_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            let home = set.or_else(|| {
                homes
                    .iter()
                    .find(|h| std::fs::symlink_metadata(h).is_ok_and(|m| m.is_dir()))
                    .cloned()
            });
            home.map(|h| Root {
                kind: RootKind::Hermes,
                dir: h.join("skills"),
            })
            .into_iter()
            .collect()
        }
    }
}

/// Whether a skill can be offered, as the app marks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Offer {
    /// Yes.
    Offerable,
    /// It has scripts or other files: "Needs tools on your computer.
    /// Can't be offered yet."
    NeedsTools,
    /// Its text, size or shape is refused (#427's checks).
    Refused,
}

/// One skill found in the owner's folders.
#[derive(Debug, Clone)]
pub struct Found {
    /// Its folder name.
    pub name: String,
    /// The folder it is in.
    pub root: RootKind,
    /// Whether it can be offered.
    pub offer: Offer,
    /// The skill, when it can be offered.
    pub skill: Option<SharedSkill>,
    /// Why it can't be offered (#427's check's own words), when it can't.
    pub why: Option<String>,
}

/// The owner's skills in `roots`, by name; a name in two folders is taken
/// from the first ([`roots`]' order). A folder name that is not a skill
/// name ([`shared_skills::valid_name`]) is left out, so only names of the
/// fixed alphabet ever reach a screen. A root that is missing, a link or
/// unreadable holds none.
#[must_use]
pub fn list_sources(roots: &[Root]) -> Vec<Found> {
    let mut out: Vec<Found> = Vec::new();
    for r in roots {
        for (dir, name) in skill_dirs(r) {
            if out.iter().any(|f| f.name == name) {
                continue;
            }
            let read = if r.kind == RootKind::BoxSwitchedOn {
                shared_skills::read_skill_md(&dir, &name)
            } else {
                shared_skills::read_skill_as(&dir, &name)
            };
            let (offer, skill, why) = match read {
                Ok(s) => (Offer::Offerable, Some(s), None),
                Err(NotChat::OtherFiles(w)) => (Offer::NeedsTools, None, Some(w)),
                Err(NotChat::Refused(w)) => (Offer::Refused, None, Some(w)),
            };
            out.push(Found {
                name,
                root: r.kind,
                offer,
                skill,
                why,
            });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// A real directory (not a link).
fn is_real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

/// The skill folders of one root, with their names: each real folder
/// holding a `SKILL.md` entry; for Hermes, a real folder without one is a
/// category, and its real subfolders are looked at once more. Dot folders
/// are skipped.
fn skill_dirs(r: &Root) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    if !is_real_dir(&r.dir) {
        return out;
    }
    let names = |d: &Path| -> Vec<String> {
        shared_skills::list_dir(d)
            .unwrap_or_default()
            .into_iter()
            .filter(|n| !n.starts_with('.'))
            .collect()
    };
    for n in names(&r.dir) {
        let d = r.dir.join(&n);
        if !is_real_dir(&d) {
            continue;
        }
        if std::fs::symlink_metadata(d.join(SKILL_FILE)).is_ok() {
            if shared_skills::valid_name(&n) {
                out.push((d, n));
            }
        } else if r.kind == RootKind::Hermes {
            for m in names(&d) {
                let s = d.join(&m);
                if is_real_dir(&s)
                    && shared_skills::valid_name(&m)
                    && std::fs::symlink_metadata(s.join(SKILL_FILE)).is_ok()
                {
                    out.push((s, m));
                }
            }
        }
    }
    out
}

/// Where a switched-on skill came from, and its pin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    /// The skill's name.
    pub name: String,
    /// The folder it was copied from.
    pub root: RootKind,
    /// That folder's path as it was found when the skill was switched on
    /// (absolute). The source is looked for there, not in [`roots`] of the
    /// process that checks: a terminal and the service can see different
    /// environments (`OPENCLAW_HOME` set only in the owner's shell).
    pub root_dir: PathBuf,
    /// `sha256:<hex>` of the `SKILL.md` copied.
    pub sha256: String,
}

/// The owner's switches for one agent (`<connector dir>/owner-switches/<agent>.json`).
/// Which skills are on is #427's approval record; this holds what that
/// record does not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerSwitches {
    /// [`SWITCHES_VERSION`].
    pub version: u32,
    /// The agent.
    pub agent: String,
    /// Each skill switched on from the owner's folders.
    #[serde(default)]
    pub sources: Vec<Source>,
    /// Skills withdrawn because their source changed: their rows say so
    /// until they are switched on again or off.
    #[serde(default)]
    pub changed: Vec<String>,
    /// "Something else" (plain questions): `None` until the owner chooses.
    #[serde(default)]
    pub something_else: Option<bool>,
    /// "Ask me before each task": `None` until the owner chooses.
    #[serde(default)]
    pub ask_each_task: Option<bool>,
    /// Each card's own settings (C18, [card.md](../../../docs/protocol/card.md)):
    /// its sentence and its file switch, by skill. The agent is offered as
    /// cards exactly while this record exists.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cards: BTreeMap<String, CardSetting>,
}

impl OwnerSwitches {
    fn new(agent: &str) -> Self {
        Self {
            version: SWITCHES_VERSION,
            agent: agent.to_owned(),
            sources: Vec::new(),
            changed: Vec::new(),
            something_else: None,
            ask_each_task: None,
            cards: BTreeMap::new(),
        }
    }
}

fn switches_path(cdir: &Path, agent: &str) -> Result<PathBuf, String> {
    crate::mode3::template::check_agent_id(agent)?;
    Ok(cdir.join(SWITCHES_DIR).join(format!("{agent}.json")))
}

/// The owner's switches for `agent`, if any were ever set.
///
/// # Errors
///
/// A bad agent ID, or the record can't be read or is not this agent's.
pub fn load(cdir: &Path, agent: &str) -> Result<Option<OwnerSwitches>, String> {
    let p = switches_path(cdir, agent)?;
    match std::fs::symlink_metadata(&p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", p.display())),
        Ok(m) if !m.is_file() => return Err(format!("{} is not a regular file", p.display())),
        Ok(_) => {}
    }
    let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    let r: OwnerSwitches =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?;
    if r.version != SWITCHES_VERSION || r.agent != agent {
        return Err(format!("{} is not the switches of {agent}", p.display()));
    }
    if r.sources
        .iter()
        .any(|s| !shared_skills::valid_name(&s.name))
        || r.changed.iter().any(|n| !shared_skills::valid_name(n))
    {
        return Err(format!("{} names a skill with a bad name", p.display()));
    }
    for (name, c) in &r.cards {
        if !shared_skills::valid_name(name) {
            return Err(format!("{} names a card with a bad name", p.display()));
        }
        if let Some(s) = &c.sentence
            && let Err(e) = s.check()
        {
            return Err(format!("{}: the sentence of {name}: {e}", p.display()));
        }
    }
    Ok(Some(r))
}

fn save(cdir: &Path, r: &OwnerSwitches) -> Result<(), String> {
    let p = switches_path(cdir, &r.agent)?;
    let dir = cdir.join(SWITCHES_DIR);
    batonly_relay_client::device_dir::private_dir(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let json = serde_json::to_string_pretty(r).map_err(|e| e.to_string())? + "\n";
    crate::runtime::hermes::profile::write_private(&p, &json).map_err(|e| e.to_string())
}

/// Held while the switches and the approval change: one writer at a time
/// across processes (the app's connector and a terminal).
pub(crate) struct Writing(#[allow(dead_code)] batonly_relay_client::device_dir::LockGuard);

pub(crate) fn writing(cdir: &Path) -> Result<Writing, String> {
    let p = cdir.join(SWITCHES_DIR).join(".lock");
    let until = std::time::Instant::now() + LOCK_WAIT;
    loop {
        match batonly_relay_client::device_dir::lock_file(&p) {
            Ok(Some(g)) => return Ok(Writing(g)),
            Ok(None) if std::time::Instant::now() < until => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Ok(None) => return Err("another change to the skills is under way; try again".into()),
            Err(e) => return Err(format!("{}: {e}", p.display())),
        }
    }
}

/// Why a switch was refused: a code the app and the CLI map to words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchError {
    /// `skill_not_found`, `skill_not_offerable`, `skills_too_many`,
    /// `skill_changed` or `switch_failed`.
    pub code: &'static str,
    /// For the log and the terminal (it may name paths; never sent to a
    /// friend).
    pub message: String,
}

impl SwitchError {
    fn failed(message: impl Into<String>) -> Self {
        Self {
            code: "switch_failed",
            message: message.into(),
        }
    }
}

impl std::fmt::Display for SwitchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The approval as it is, or an empty one.
fn approval_or_empty(cdir: &Path, agent: &str) -> Result<SkillsApproval, String> {
    Ok(
        shared_skills::load_approval(cdir, agent)?.unwrap_or(SkillsApproval {
            version: shared_skills::APPROVAL_VERSION,
            agent: agent.to_owned(),
            skills: Vec::new(),
            approved_at: 0,
        }),
    )
}

/// The Phase 3 box setup's cleaned switched-on folder as an owner-skills
/// root, from the canonical box data folder.
///
/// # Errors
///
/// The box setup record or program is missing, unreadable or unsafe.
pub fn box_switched_on_root(box_root: &Path) -> Result<Root, String> {
    let paths = crate::box_paths::BoxPaths::new(box_root);
    let setup = paths
        .load_setup()
        .map_err(|e| format!("box setup: {}", e.code()))?;
    Ok(Root {
        kind: RootKind::BoxSwitchedOn,
        dir: paths.switched_on_folder(setup.agent),
    })
}

/// Sync the box setup's switched-on skills (`<box root>/skills-switches/
/// <agent>.json` and `<box root>/switched-on/<agent>/`) into the
/// connector's owner-skills store for `agent`: each one gets a copy of its
/// `SKILL.md` under the connector's `shared-skills`, an approval, a
/// [`RootKind::BoxSwitchedOn`] source, and its card's "Friends can add a
/// file" on to start. Box skills removed from the switches leave the store.
///
/// # Errors
///
/// A box setup/skill/switches error, or the connector store can't be read
/// or written.
pub fn sync_box_skills(connector_dir: &Path, box_root: &Path, agent: &str) -> Result<(), String> {
    let paths = crate::box_paths::BoxPaths::new(box_root);
    let setup = paths
        .load_setup()
        .map_err(|e| format!("box setup: {}", e.code()))?;
    let root = Root {
        kind: RootKind::BoxSwitchedOn,
        dir: paths.switched_on_folder(setup.agent),
    };
    let enabled = crate::box_skills::BoxSkills::new(box_root)
        .enabled(setup.agent)
        .map_err(|e| format!("box skills: {e}"))?;
    let mut wanted = Vec::with_capacity(enabled.len());
    for name in &enabled {
        wanted.push(
            shared_skills::read_skill_md(&root.dir.join(name), name)
                .map_err(|e| format!("box skill {name}: {}", e.why()))?,
        );
    }
    shared_skills::check_set(&wanted)?;
    let _w = writing(connector_dir)?;
    let before = load(connector_dir, agent)?;
    let stale: Vec<String> = before
        .as_ref()
        .map(|r| {
            r.sources
                .iter()
                .filter(|s| s.root == RootKind::BoxSwitchedOn && !enabled.contains(&s.name))
                .map(|s| s.name.clone())
                .collect()
        })
        .unwrap_or_default();
    for name in stale {
        withdraw(connector_dir, agent, &name, false)?;
    }
    let mut rec = load(connector_dir, agent)?.unwrap_or_else(|| OwnerSwitches::new(agent));
    let mut approval = approval_or_empty(connector_dir, agent)?;
    let mut approval_changed = false;
    let mut record_changed = false;
    let root_dir = std::path::absolute(&root.dir).unwrap_or_else(|_| root.dir.clone());
    let shared_root = shared_skills::source_dir(connector_dir, agent)?;
    for skill in wanted {
        let src_ok = rec.sources.iter().any(|s| {
            s.name == skill.name
                && s.root == RootKind::BoxSwitchedOn
                && s.root_dir == root_dir
                && s.sha256 == skill.sha256
        });
        let approval_ok = approval
            .skills
            .iter()
            .any(|k| k.name == skill.name && k.sha256 == skill.sha256);
        let dir = shared_root.join(&skill.name);
        let copy_ok =
            shared_skills::read_skill_md(&dir, &skill.name).is_ok_and(|s| s.sha256 == skill.sha256);
        if !(src_ok && approval_ok && copy_ok) {
            for d in [
                connector_dir.join(shared_skills::SOURCE_DIR),
                shared_root.clone(),
                dir.clone(),
            ] {
                batonly_relay_client::device_dir::private_dir(&d)
                    .map_err(|e| format!("{}: {e}", d.display()))?;
            }
            crate::runtime::hermes::profile::write_private(&dir.join(SKILL_FILE), &skill.text)
                .map_err(|e| e.to_string())?;
            approval.skills.retain(|k| k.name != skill.name);
            approval.skills.push(ApprovedSkill {
                name: skill.name.clone(),
                sha256: skill.sha256.clone(),
            });
            approval.skills.sort_by(|a, b| a.name.cmp(&b.name));
            approval_changed = true;
            rec.sources.retain(|s| s.name != skill.name);
            rec.sources.push(Source {
                name: skill.name.clone(),
                root: RootKind::BoxSwitchedOn,
                root_dir: root_dir.clone(),
                sha256: skill.sha256.clone(),
            });
            rec.sources.sort_by(|a, b| a.name.cmp(&b.name));
            rec.changed.retain(|n| n != &skill.name);
            record_changed = true;
        }
        let c = rec.cards.entry(skill.name.clone()).or_default();
        if !c.files_set {
            c.files = true;
            c.files_set = true;
            record_changed = true;
        }
    }
    if approval_changed {
        approval.approved_at = now_secs();
        shared_skills::save_approval(connector_dir, &approval)?;
    }
    if record_changed {
        save(connector_dir, &rec)?;
    }
    Ok(())
}

/// Find `name` in the owner's folders as an offerable skill, with the
/// folder it is in.
fn find_offerable(roots: &[Root], name: &str) -> Result<(Root, SharedSkill), SwitchError> {
    let found = list_sources(roots);
    let Some(f) = found.into_iter().find(|f| f.name == name) else {
        return Err(SwitchError {
            code: "skill_not_found",
            message: format!("no skill {name:?} in the program's skill folders"),
        });
    };
    let root = roots
        .iter()
        .find(|r| r.kind == f.root)
        .cloned()
        .ok_or_else(|| SwitchError::failed(format!("skill {name}: its folder is not known")))?;
    match f.skill {
        Some(s) => Ok((root, s)),
        None => Err(SwitchError {
            code: "skill_not_offerable",
            // Not the check's reason: it may name a path, and this message
            // reaches the app. The terminal's list prints it.
            message: format!(
                "skill {name} can't be offered; `batonly connector skills list` says why"
            ),
        }),
    }
}

/// The skill `name` as it would be switched on now: for the terminal's
/// printout before its yes.
///
/// # Errors
///
/// As [`switch_on`] before it writes.
pub fn preview(roots: &[Root], name: &str) -> Result<SharedSkill, SwitchError> {
    find_offerable(roots, name).map(|(_, s)| s)
}

/// Switch `name` on for `agent`: copy it from the owner's folders into
/// Batonly's, approve and pin it, and record its source. `expect` is the
/// hash the owner saw (the terminal's printout); another is
/// `skill_changed` and nothing is written. Switching on a skill that is on
/// with the same text changes nothing.
///
/// # Errors
///
/// A [`SwitchError`]; nothing is changed then.
pub fn switch_on(
    cdir: &Path,
    roots: &[Root],
    agent: &str,
    name: &str,
    expect: Option<&str>,
) -> Result<SharedSkill, SwitchError> {
    let _w = writing(cdir).map_err(SwitchError::failed)?;
    let (root, skill) = find_offerable(roots, name)?;
    if expect.is_some_and(|h| h != skill.sha256) {
        return Err(SwitchError {
            code: "skill_changed",
            message: format!("skill {name} changed while you were confirming; run it again"),
        });
    }
    let mut approval = approval_or_empty(cdir, agent).map_err(SwitchError::failed)?;
    // The set it would make must fit together (#427's limits).
    let mut set: Vec<SharedSkill> = shared_skills::approved(cdir, agent)
        .map_err(SwitchError::failed)?
        .skills
        .into_iter()
        .filter(|s| s.name != name)
        .collect();
    set.push(skill.clone());
    shared_skills::check_set(&set).map_err(|m| SwitchError {
        code: "skills_too_many",
        message: m,
    })?;
    // The copy, then the approval (what loads), then the record.
    let dir = shared_skills::source_dir(cdir, agent)
        .map_err(SwitchError::failed)?
        .join(name);
    // A skill of that name put in Batonly's folder by hand (the terminal's
    // `approve`) is never overwritten.
    let ours = load(cdir, agent)
        .map_err(SwitchError::failed)?
        .is_some_and(|r| r.sources.iter().any(|s| s.name == name));
    if !ours && std::fs::symlink_metadata(&dir).is_ok() {
        return Err(SwitchError {
            code: "skill_not_offerable",
            message: format!(
                "a skill named {name} is already in {} (put there for `skills approve`); remove or rename one of them",
                dir.display()
            ),
        });
    }
    for d in [
        cdir.join(shared_skills::SOURCE_DIR),
        shared_skills::source_dir(cdir, agent).map_err(SwitchError::failed)?,
        dir.clone(),
    ] {
        batonly_relay_client::device_dir::private_dir(&d)
            .map_err(|e| SwitchError::failed(format!("{}: {e}", d.display())))?;
    }
    crate::runtime::hermes::profile::write_private(&dir.join(SKILL_FILE), &skill.text)
        .map_err(|e| SwitchError::failed(e.to_string()))?;
    approval.skills.retain(|k| k.name != name);
    approval.skills.push(ApprovedSkill {
        name: name.to_owned(),
        sha256: skill.sha256.clone(),
    });
    approval.skills.sort_by(|a, b| a.name.cmp(&b.name));
    approval.approved_at = now_secs();
    shared_skills::save_approval(cdir, &approval).map_err(SwitchError::failed)?;
    let mut r = load(cdir, agent)
        .map_err(SwitchError::failed)?
        .unwrap_or_else(|| OwnerSwitches::new(agent));
    r.sources.retain(|s| s.name != name);
    r.sources.push(Source {
        name: name.to_owned(),
        root: root.kind,
        root_dir: std::path::absolute(&root.dir).unwrap_or(root.dir),
        sha256: skill.sha256.clone(),
    });
    r.sources.sort_by(|a, b| a.name.cmp(&b.name));
    r.changed.retain(|n| n != name);
    save(cdir, &r).map_err(SwitchError::failed)?;
    Ok(skill)
}

/// Switch `name` off for `agent`: it leaves the record first (admission
/// refuses it from the next card), then the approval, then Batonly's copy
/// when the switch made it (a skill put there by hand for the terminal's
/// `approve` keeps its file). Returns whether anything was on or marked.
///
/// # Errors
///
/// The record or the approval can't be read or written.
pub fn switch_off(cdir: &Path, agent: &str, name: &str) -> Result<bool, SwitchError> {
    let _w = writing(cdir).map_err(SwitchError::failed)?;
    withdraw(cdir, agent, name, false).map_err(SwitchError::failed)
}

/// Take `name` out; `changed`: keep its row as changed.
fn withdraw(cdir: &Path, agent: &str, name: &str, changed: bool) -> Result<bool, String> {
    let mut any = false;
    let mut copied = false;
    if let Some(mut r) = load(cdir, agent)? {
        let before = r.clone();
        copied = r.sources.iter().any(|s| s.name == name);
        r.sources.retain(|s| s.name != name);
        r.changed.retain(|n| n != name);
        if changed {
            r.changed.push(name.to_owned());
            r.changed.sort();
        }
        if r != before {
            save(cdir, &r)?;
            any = true;
        }
    }
    if let Some(mut a) = shared_skills::load_approval(cdir, agent)? {
        let n = a.skills.len();
        a.skills.retain(|k| k.name != name);
        if a.skills.len() != n {
            shared_skills::save_approval(cdir, &a)?;
            any = true;
        }
    }
    if copied {
        let d = shared_skills::source_dir(cdir, agent)?.join(name);
        match std::fs::symlink_metadata(&d) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", d.display())),
            Ok(m) if m.is_dir() => {
                std::fs::remove_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
            }
            Ok(_) => std::fs::remove_file(&d).map_err(|e| format!("{}: {e}", d.display()))?,
        }
    }
    Ok(any)
}

/// Set "Something else" for `agent`.
///
/// # Errors
///
/// The record can't be read or written.
pub fn set_something_else(cdir: &Path, agent: &str, on: bool) -> Result<(), String> {
    let _w = writing(cdir)?;
    let mut r = load(cdir, agent)?.unwrap_or_else(|| OwnerSwitches::new(agent));
    r.something_else = Some(on);
    save(cdir, &r)
}

/// Set "Ask me before each task" for `agent`. The `sharing.ask_on` and
/// `sharing.ask_off` ops (C23) call this when they are built; the terminal
/// calls it now.
///
/// # Errors
///
/// The record can't be read or written.
pub fn set_ask_each_task(cdir: &Path, agent: &str, on: bool) -> Result<(), String> {
    let _w = writing(cdir)?;
    let mut r = load(cdir, agent)?.unwrap_or_else(|| OwnerSwitches::new(agent));
    r.ask_each_task = Some(on);
    save(cdir, &r)
}

/// Set the sentence of `skill`'s card for `agent` (C18; C20's drafting and
/// the owner's edits call this). `None` goes back to the drafted sentence.
///
/// # Errors
///
/// A bad skill name, a sentence that breaks card.md's rules
/// ([`Sentence::check`]), or the record can't be read or written.
pub fn set_card_sentence(
    cdir: &Path,
    agent: &str,
    skill: &str,
    sentence: Option<Sentence>,
) -> Result<(), String> {
    if !shared_skills::valid_name(skill) {
        return Err(format!("{skill:?} is not a skill name"));
    }
    if let Some(s) = &sentence {
        s.check()?;
    }
    let _w = writing(cdir)?;
    let mut r = load(cdir, agent)?.unwrap_or_else(|| OwnerSwitches::new(agent));
    r.cards.entry(skill.to_owned()).or_default().sentence = sentence;
    save(cdir, &r)
}

/// Whether `skill` is one of the approved skills of `agent` and the agent is
/// offered as cards (its record exists): a card's setting never turns cards
/// on by itself. The one check behind the app's `card.*` ops and the
/// terminal's `skills files` (C102).
///
/// # Errors
///
/// The record or the approval can't be read.
pub(crate) fn is_switched_on(cdir: &Path, agent: &str, skill: &str) -> Result<bool, String> {
    if load(cdir, agent)?.is_none() {
        return Ok(false);
    }
    let approved = shared_skills::approved(cdir, agent)?.skills;
    Ok(approved.iter().any(|k| k.name == skill))
}

/// Set "Friends can add a file" on `skill`'s card for `agent` (C18; the
/// ops `card.files_on` and `card.files_off` call it, C25).
///
/// # Errors
///
/// A bad skill name, or the record can't be read or written.
pub fn set_card_files(cdir: &Path, agent: &str, skill: &str, on: bool) -> Result<(), String> {
    if !shared_skills::valid_name(skill) {
        return Err(format!("{skill:?} is not a skill name"));
    }
    let _w = writing(cdir)?;
    let mut r = load(cdir, agent)?.unwrap_or_else(|| OwnerSwitches::new(agent));
    let c = r.cards.entry(skill.to_owned()).or_default();
    c.files = on;
    c.files_set = true;
    save(cdir, &r)
}

/// "Friends can add a file" on to start (C45): on for `skill`'s card of
/// `agent` only while its switch was never set, so an owner's own choice,
/// off included, stays when the skill is switched off and on again.
/// Whether it changed anything.
///
/// # Errors
///
/// A bad skill name, or the record can't be read or written.
pub fn start_card_files(cdir: &Path, agent: &str, skill: &str) -> Result<bool, String> {
    if !shared_skills::valid_name(skill) {
        return Err(format!("{skill:?} is not a skill name"));
    }
    let _w = writing(cdir)?;
    let mut r = load(cdir, agent)?.unwrap_or_else(|| OwnerSwitches::new(agent));
    let c = r.cards.entry(skill.to_owned()).or_default();
    if c.files_set {
        return Ok(false);
    }
    c.files = true;
    c.files_set = true;
    save(cdir, &r)?;
    Ok(true)
}

/// Withdraw every switched-on skill whose source no longer matches its pin
/// (changed, gone, or no longer offerable), keeping its row as changed.
/// Returns the names withdrawn now. A skill put in Batonly's folder by hand
/// has no source and is not looked at here (#427's own check covers it).
///
/// # Errors
///
/// The record or the approval can't be read or written.
pub fn check_sources(cdir: &Path, agent: &str) -> Result<Vec<String>, String> {
    // Cheap look first; then the decision under the lock, on the record as
    // it is then (a switch made meanwhile is not withdrawn).
    if load(cdir, agent)?.is_none_or(|r| r.sources.is_empty()) {
        return Ok(Vec::new());
    }
    let _w = writing(cdir)?;
    let Some(r) = load(cdir, agent)? else {
        return Ok(Vec::new());
    };
    // Each source in the folder it was switched on from (`root_dir`), never
    // re-derived from this process's environment.
    let stale: Vec<String> = r
        .sources
        .iter()
        .filter(|s| {
            let at = Root {
                kind: s.root,
                dir: s.root_dir.clone(),
            };
            !skill_dirs(&at)
                .into_iter()
                .filter(|(_, n)| *n == s.name)
                .any(|(dir, n)| {
                    let read = if s.root == RootKind::BoxSwitchedOn {
                        shared_skills::read_skill_md(&dir, &n)
                    } else {
                        shared_skills::read_skill_as(&dir, &n)
                    };
                    read.is_ok_and(|k| k.sha256 == s.sha256)
                })
        })
        .map(|s| s.name.clone())
        .collect();
    for n in &stale {
        withdraw(cdir, agent, n, true)?;
    }
    Ok(stale)
}

/// One row of "What should your agent offer?".
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Row {
    /// The skill's name (the fixed alphabet of
    /// [`shared_skills::valid_name`]).
    pub name: String,
    /// Its one line, for an offerable skill (the owner's own text; shown as
    /// text only).
    pub description: Option<String>,
    /// Whether it can be offered.
    pub offer: Offer,
    /// Switched on: approved, and unchanged since.
    pub on: bool,
    /// Withdrawn because it changed: "Changed since you switched it on.
    /// Switch it on again to offer the new version."
    pub changed: bool,
    /// Why it can't be offered, in #427's check's words (it may name a
    /// path): for the terminal only, never sent to the app.
    #[serde(skip)]
    pub why: Option<String>,
}

/// What the owner sees for `agent`: [`check_sources`] first, then each
/// skill of the owner's folders, and each one on or marked changed that is
/// no longer there.
///
/// # Errors
///
/// The record or the approval can't be read or written.
pub fn rows(cdir: &Path, roots: &[Root], agent: &str) -> Result<Vec<Row>, String> {
    rows_and_withdrawn(cdir, roots, agent).map(|(r, _)| r)
}

/// [`rows`], with the names [`check_sources`] withdrew for it, so the
/// caller can say so ([`withdrawn_lines`]).
///
/// # Errors
///
/// As [`rows`].
pub fn rows_and_withdrawn(
    cdir: &Path,
    roots: &[Root],
    agent: &str,
) -> Result<(Vec<Row>, Vec<String>), String> {
    let gone = check_sources(cdir, agent)?;
    // A skill switched on from a folder this process does not see (another
    // environment's: `OPENCLAW_HOME` set only in the owner's shell) is
    // listed from there, first, so its row shows the skill that is on. Only
    // that skill: the others there can't be switched on from here.
    let mut found: Vec<Found> = Vec::new();
    if let Some(r) = load(cdir, agent)? {
        for s in r.sources {
            if roots.iter().any(|x| x.dir == s.root_dir) {
                continue;
            }
            let at = [Root {
                kind: s.root,
                dir: s.root_dir,
            }];
            found.extend(list_sources(&at).into_iter().filter(|f| f.name == s.name));
        }
    }
    for f in list_sources(roots) {
        if !found.iter().any(|g| g.name == f.name) {
            found.push(f);
        }
    }
    let on: BTreeSet<String> = shared_skills::approved(cdir, agent)?
        .skills
        .into_iter()
        .map(|s| s.name)
        .collect();
    let changed: BTreeSet<String> = load(cdir, agent)?
        .map(|r| r.changed.into_iter().collect())
        .unwrap_or_default();
    let mut out: Vec<Row> = found
        .into_iter()
        .map(|f| Row {
            on: f.skill.is_some() && on.contains(&f.name),
            changed: changed.contains(&f.name),
            description: f.skill.map(|s| s.description),
            offer: f.offer,
            why: f.why,
            name: f.name,
        })
        .collect();
    for n in on.iter().chain(changed.iter()) {
        if !out.iter().any(|r| &r.name == n) {
            out.push(Row {
                name: n.clone(),
                description: None,
                offer: Offer::Refused,
                on: on.contains(n),
                changed: changed.contains(n),
                why: None,
            });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((out, gone))
}

/// The friends `skill` of `agent` holds back while it is on, read from
/// the stores of the connector dir `cdir` ([`held_back::held_back`]).
///
/// # Errors
///
/// The grants can't be read.
pub fn held_back_by(
    cdir: &Path,
    agent: &str,
    skill: &str,
) -> Result<Vec<held_back::Friend>, String> {
    held_back::held_back(cdir.parent().unwrap_or(cdir), agent, skill)
}

/// What the log and the terminal say for each skill of `agent` in `gone`,
/// withdrawn because its source changed: whose cards it no longer holds
/// back ([`held_back::withdrawn_lines`]; nothing for a skill that held no
/// friend back). A failed read of the grants is said in its place, as the
/// error it is.
#[must_use]
pub fn withdrawn_lines(cdir: &Path, agent: &str, gone: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for n in gone {
        match held_back_by(cdir, agent, n) {
            Ok(f) => out.extend(held_back::withdrawn_lines(n, &f)),
            Err(e) => out.push(format!("error: the grants could not be read: {e}")),
        }
    }
    out
}

/// What admission takes from the owner's switches, read fresh for each
/// card ([`view`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnerView {
    /// The skills switched on now (#427's approval record): a skill not
    /// here is refused, whatever the friend's grant says.
    pub on: BTreeSet<String>,
    /// "Something else", when the owner chose.
    pub something_else: Option<bool>,
    /// "Ask me before each task", when the owner chose.
    pub ask_each_task: Option<bool>,
    /// The cards' own settings, by skill, while the agent is offered as
    /// cards (its record exists); `None`: it is not, and today's rules apply.
    pub cards: Option<BTreeMap<String, CardSetting>>,
}

/// [`OwnerView`] for `agent`.
///
/// # Errors
///
/// The record or the approval can't be read: admission refuses then.
pub fn view(cdir: &Path, agent: &str) -> Result<OwnerView, String> {
    let on = shared_skills::load_approval(cdir, agent)?
        .map(|a| a.skills.into_iter().map(|k| k.name).collect())
        .unwrap_or_default();
    let r = load(cdir, agent)?;
    Ok(OwnerView {
        on,
        something_else: r.as_ref().and_then(|r| r.something_else),
        ask_each_task: r.as_ref().and_then(|r| r.ask_each_task),
        cards: r.map(|r| r.cards),
    })
}

/// The skills that load for `agent` now, with their hashes: what the
/// running connector compares with what it loaded at start.
///
/// # Errors
///
/// The approval or the skills can't be read.
pub fn loadable(cdir: &Path, agent: &str) -> Result<Vec<(String, String)>, String> {
    Ok(shared_skills::approved(cdir, agent)?
        .skills
        .into_iter()
        .map(|s| (s.name, s.sha256))
        .collect())
}

pub mod cli;
pub mod held_back;

#[cfg(test)]
mod tests;
