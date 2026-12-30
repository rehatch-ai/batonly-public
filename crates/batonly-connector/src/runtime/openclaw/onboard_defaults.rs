//! Removing what OpenClaw's own setup leaves that the check refuses, after
//! B's yes (#1516).
//!
//! The setup check refuses B's gateway-wide settings
//! ([`crate::lockdown::openclaw_kept_settings_problems`], #1495). When the
//! only ones refused are [`crate::lockdown::OPENCLAW_REMOVABLE_SETTINGS`] in
//! their removable form ([`crate::lockdown::openclaw_removable_settings`]:
//! a Codex entry exactly as onboard writes it, `skills.install` exactly
//! `{"nodeManager": "npm"}`, `tools.profile` exactly `"full"`), and Codex is not installed ([`codex_installed`]: the program,
//! never the entry; an installed Codex runs without its entry), the app offers to remove them ([`offer`]). The removal is one
//! `openclaw config patch` (OpenClaw's own command, the one every connector
//! write uses, so OpenClaw validates and writes the file itself), with
//! `null` for each named setting and nothing else, after an owner-only
//! backup of `openclaw.json` (no backup, no write).
//!
//! The file is read once: those bytes are what is judged, what the record
//! of the removal quotes, and what is put back if anything after OpenClaw's
//! command fails (the command, a setting still there, anything else
//! changed, the record not written). A removal either ends with the named
//! settings gone, nothing else changed and the record written, or with the
//! file byte for byte as it was read and no record; failing that, the
//! backup's ID is returned for [`restore`].

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::OpenClawControl;
use crate::lockdown::GlobalToolsProfile;

/// The record of removals, in the connector's folder (#1516): what was
/// removed from which `openclaw.json`, with the values it had, for Phase
/// 2D (C61) to write back when sharing stops. Owner-only.
pub const RECORD_FILE: &str = "openclaw-removed-defaults.json";

/// [`RECORD_FILE`]'s content: every removal, oldest first.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub version: u32,
    pub removals: Vec<Removal>,
}

/// One removal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Removal {
    /// When, in milliseconds since 1970 (UTC).
    pub removed_at_ms: i64,
    /// The `openclaw.json` it was removed from.
    pub config_path: std::path::PathBuf,
    /// Each setting removed, by dotted name, with the value it had.
    pub entries: Vec<RemovedEntry>,
    /// The backup of the whole file taken first (`batonly connector config
    /// list` shows it).
    pub backup: String,
}

/// One setting removed and the value it had.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemovedEntry {
    pub name: String,
    pub value: Value,
}

/// Why the onboard defaults were not removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveDefaultsError {
    /// The connector's setup does not name an OpenClaw config to change
    /// (no `connector.toml`, another runtime, no `config_path`).
    Setup(String),
    /// OpenClaw's config could not be read: nothing was changed.
    Read(String),
    /// What the check refuses is no longer exactly `expected` (B changed the
    /// file since the question, or something else is refused): nothing was
    /// changed.
    Changed,
    /// The removal failed, and the file is byte for byte as it was read
    /// (checked); no record was written.
    Failed(String),
    /// The removal failed and the file could not be put back as it was:
    /// backup `backup` (taken first) holds it, for [`restore`].
    NotRestored { why: String, backup: String },
}

impl std::fmt::Display for RemoveDefaultsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Setup(e) => write!(f, "the connector's setup names no OpenClaw config: {e}"),
            Self::Read(e) => write!(f, "OpenClaw's config could not be read: {e}"),
            Self::Changed => f.write_str(
                "OpenClaw's config is no longer what the check found; nothing was changed. Check again",
            ),
            Self::Failed(e) => write!(f, "{e}; OpenClaw's config is as it was"),
            Self::NotRestored { why, backup } => {
                f.write_str(&copy_words::not_restored(why, backup))
            }
        }
    }
}

impl std::error::Error for RemoveDefaultsError {}

/// What the app may offer for the gateway settings the check refuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offer {
    /// Nothing to remove: nothing refused, or nothing refused is removable.
    Nothing,
    /// OpenClaw did not answer (its `plugins.list`), so whether Codex is
    /// installed could not be learnt and nothing is offered (#1516: no list,
    /// no button). Not "nothing to remove": the owner is told OpenClaw isn't
    /// answering (item 937, Dee's words in [`terminal_words`]).
    Unchecked,
    /// Codex is installed (it runs without its entry): no button; B
    /// uninstalls it in OpenClaw. Shown alone, whatever else is refused.
    CodexInstalled,
    /// Some refused settings may be removed (`removable`) while others
    /// (`others`) stay: the removable subset is offered after B's yes, and
    /// the words name it and give the exact `openclaw config unset <name>`
    /// for each of the others (the mixed words in
    /// [`terminal_words::mixed`]).
    Mixed {
        /// The removable subset, in the check's order.
        removable: Vec<String>,
        /// The rest, as OpenClaw names them, in the check's order.
        others: Vec<String>,
    },
    /// These may be removed after B's yes.
    Remove(Vec<String>),
}

/// The Codex entry's dotted name.
const CODEX_ENTRY: &str = "plugins.entries.codex";

/// What the app may offer for `root` (B's config) and the shared `agent`,
/// under `profile`, the rule for B's global `tools.profile` (C70: on a
/// reviewed OpenClaw it is accepted, so it is never offered for removal).
/// Asks the gateway whether Codex is installed only when its entry is
/// refused.
pub async fn offer(
    control: &dyn OpenClawControl,
    root: &Value,
    agent: &str,
    profile: GlobalToolsProfile,
) -> Offer {
    let kept = crate::lockdown::openclaw_kept_settings_problems(root, agent, profile);
    if kept.settings.iter().any(|s| s == CODEX_ENTRY) {
        match codex_installed(control).await {
            Ok(false) => {}
            Ok(true) => return Offer::CodexInstalled,
            Err(_) => return Offer::Unchecked,
        }
    }
    let removable = crate::lockdown::openclaw_removable_among(root, &kept);
    if removable.is_empty() {
        return Offer::Nothing;
    }
    if removable.len() == kept.settings.len() {
        return Offer::Remove(removable);
    }
    let others = kept
        .settings
        .iter()
        .filter(|s| !removable.contains(s))
        .cloned()
        .collect();
    Offer::Mixed { removable, others }
}

/// Whether the Codex program is installed (#1516; Randy's ruling). The
/// config entry never counts: a fresh onboard writes one with nothing
/// installed. From the gateway's `plugins.list`:
///
/// - the readiness check's own discovery ([`super::foreign_plugins`])
///   naming `codex` is positive proof: installed, whatever else the list
///   says;
/// - otherwise every record with ID `codex` whose origin is not `bundled`
///   (on or off) counts as installed, unless it is exactly
///   [`not_installed_catalog_record`]. Two records that disagree, a
///   missing field, an unknown state: installed (fails closed).
///
/// # Errors
///
/// The gateway did not answer, or answered without a plugin list (the
/// caller then offers nothing: no button).
pub async fn codex_installed(control: &dyn OpenClawControl) -> Result<bool, String> {
    let list = control.plugins_list().await.map_err(|e| e.to_string())?;
    codex_installed_in(&list)
}

/// [`codex_installed`] for a `plugins.list` answer.
fn codex_installed_in(list: &Value) -> Result<bool, String> {
    let plugins = list
        .get("plugins")
        .and_then(Value::as_array)
        .ok_or("plugins.list has no plugins list")?;
    let (running, _) = super::foreign_plugins(list)?;
    if running.iter().any(|id| id == "codex") {
        return Ok(true);
    }
    Ok(plugins.iter().any(|p| {
        p.get("id").and_then(Value::as_str) == Some("codex")
            && super::installed_apart(p)
            && !not_installed_catalog_record(p)
    }))
}

/// A `plugins.list` record that says Codex is not installed, exactly:
/// `id` `"codex"`, `origin` a string other than `"bundled"`, `installed`
/// the boolean `false` and `state` the string `"not-installed"`. Any other
/// shape counts as installed.
///
/// The shape is OpenClaw's own, re-checked when the OpenClaw pin moves
/// (docs/dev/openclaw-defaults.md, "Reviewing a new release"): 2026.11.3's
/// `listManagedPlugins` (`dist/management-service-*.mjs`), after the
/// installed plugins, appends every official catalog plugin not installed
/// (`officialEntries()`, from `dist/official-external-plugin-bundled-
/// catalogs-*.mjs`, which names `@openclaw/codex`, plugin ID `codex`) as
/// `{origin: "official", installed: false, enabled: false, state:
/// "not-installed"}`, once the catalog has refreshed.
fn not_installed_catalog_record(p: &Value) -> bool {
    p.get("id").and_then(Value::as_str) == Some("codex")
        && p.get("origin")
            .and_then(Value::as_str)
            .is_some_and(|o| o != "bundled")
        && p.get("installed") == Some(&Value::Bool(false))
        && p.get("state").and_then(Value::as_str) == Some("not-installed")
}

/// [`offer`] for the config file at `config_path`.
///
/// # Errors
///
/// The config cannot be read.
pub async fn offer_for(
    control: &dyn OpenClawControl,
    config_path: &Path,
    agent: &str,
) -> Result<Offer, RemoveDefaultsError> {
    let (_, root) = read(config_path)?;
    let profile = tools_profile_rule(control).await;
    Ok(offer(control, &root, agent, profile).await)
}

/// The rule for B's global `tools.profile` (C70,
/// [`GlobalToolsProfile::of`]) from the installed program's version and
/// the running gateway's, asked now. A version that can't be learnt (the
/// CLI fails, the gateway is down or names none) refuses it.
pub async fn tools_profile_rule(control: &dyn OpenClawControl) -> GlobalToolsProfile {
    let program = control.version().await.ok();
    let gateway = control.gateway_version().await.ok().flatten();
    GlobalToolsProfile::of(&[program.as_deref(), gateway.as_deref()])
}

/// The file's bytes and what they parse to (JSON5, as OpenClaw reads it).
pub(crate) fn read(config_path: &Path) -> Result<(Vec<u8>, Value), RemoveDefaultsError> {
    let bytes = std::fs::read(config_path)
        .map_err(|e| RemoveDefaultsError::Read(format!("{}: {e}", config_path.display())))?;
    let text = std::str::from_utf8(&bytes).map_err(|e| RemoveDefaultsError::Read(e.to_string()))?;
    let root: Value =
        json5::from_str(text).map_err(|e| RemoveDefaultsError::Read(e.to_string()))?;
    Ok((bytes, root))
}

/// Remove exactly `expected` (what B said yes to) from the config at
/// `config_path`, in one `openclaw config patch`, and add the removal to the
/// record at `record`. The file is judged again first ([`offer`]): unless
/// the offer is still to remove exactly `expected`, nothing is written.
/// The backup is taken in `store` first, always as a copy of its own (no
/// backup, no write); `control` writes without its own backups
/// (`unbacked_writes`), since this one is taken here.
///
/// # Errors
///
/// [`RemoveDefaultsError`]: `Read` and `Changed` changed nothing; `Failed`
/// put the file back as it was; `NotRestored` could not.
pub async fn remove(
    control: &dyn OpenClawControl,
    store: &crate::config_backup::Store,
    config_path: &Path,
    agent: &str,
    expected: &[String],
    record: &Path,
) -> Result<Removal, RemoveDefaultsError> {
    // Held to the end: no connector starts on this data folder and writes the
    // config meanwhile, so a write-back never undoes one of its writes.
    let _lock = store.connector_lock().map_err(|e| match e {
        crate::config_backup::BackupError::Running => RemoveDefaultsError::Failed(
            "a connector is running on this data folder; nothing was written".into(),
        ),
        e => RemoveDefaultsError::Failed(format!("nothing was written: {e}")),
    })?;
    remove_held(control, store, config_path, agent, expected, record).await
}

/// [`remove`] by a caller that already holds the connector's lock on the
/// data folder: the connector itself, removing on a remembered yes
/// ([`remove_remembered_held`], C61). On success the yes is remembered
/// ([`YES_FILE`], beside `record`), by value.
async fn remove_held(
    control: &dyn OpenClawControl,
    store: &crate::config_backup::Store,
    config_path: &Path,
    agent: &str,
    expected: &[String],
    record: &Path,
) -> Result<Removal, RemoveDefaultsError> {
    let (before_bytes, before) = read(config_path)?;
    let sorted = |l: &[String]| {
        let mut l = l.to_vec();
        l.sort();
        l
    };
    let profile = tools_profile_rule(control).await;
    match offer(control, &before, agent, profile).await {
        Offer::Remove(now) | Offer::Mixed { removable: now, .. }
            if sorted(&now) == sorted(expected) => {}
        _ => return Err(RemoveDefaultsError::Changed),
    }
    let removal = Removal {
        removed_at_ms: now_ms(),
        config_path: config_path.to_owned(),
        entries: expected
            .iter()
            .filter_map(|name| {
                at(&before, name).map(|v| RemovedEntry {
                    name: name.clone(),
                    value: v.clone(),
                })
            })
            .collect(),
        backup: String::new(),
    };
    let backup = store
        .take_always(config_path, &format!("{REASON}: {}", expected.join(", ")))
        .map_err(|e| RemoveDefaultsError::Failed(copy_words::copy_failed(&e)))?;
    let removal = Removal {
        backup: backup.id.clone(),
        ..removal
    };
    // A backup that is not the bytes judged (the file changed in between)
    // can't be the way back: nothing is written.
    if store
        .copy_of(&backup)
        .and_then(|p| std::fs::read(p).ok())
        .as_deref()
        != Some(before_bytes.as_slice())
    {
        return Err(RemoveDefaultsError::Changed);
    }
    let done = async {
        control
            .patch_config(&removal_patch(expected), &[])
            .await
            .map_err(|e| e.to_string())?;
        let (_, after) = read(config_path).map_err(|e| e.to_string())?;
        let left: Vec<&str> = expected
            .iter()
            .filter(|s| at(&after, s).is_some())
            .map(String::as_str)
            .collect();
        if !left.is_empty() {
            return Err(format!(
                "`openclaw config patch` ran, but the config still has {}",
                left.join(", ")
            ));
        }
        if without(&before, expected) != without(&after, &[]) {
            return Err("`openclaw config patch` changed more than the named settings".into());
        }
        add_to_record(record, &removal)
    }
    .await;
    match done {
        Ok(()) => {
            if let Err(e) = store.written(&backup) {
                batonly_core::elog!(
                    "batonly-connector: warning: could not record Batonly's write to {} for `batonly connector config undo`: {e}",
                    config_path.display()
                );
            }
            // C61: the yes is remembered only after a removal that worked
            // (a "Cancel" never reaches here, so it is never remembered).
            if let Err(e) = remember_yes(record, &removal) {
                batonly_core::elog!(
                    "batonly-connector: warning: could not remember the owner's yes to remove {} ({e}); the question shows again next time",
                    expected.join(", ")
                );
            }
            Ok(removal)
        }
        Err(why) => Err(put_back(config_path, &before_bytes, why, &backup.id)),
    }
}

/// The reason the removal's backup is recorded with (`config list`), and
/// what [`restore`] requires of the backup it is given.
pub const REASON: &str = "before removing OpenClaw setup settings (#1516)";

/// The terminal step that runs [`remove`] after the question (C72), as
/// `batonly connector doctor` names it.
pub const REMOVE_COMMAND: &str = "batonly connector remove-openclaw-settings";

/// The words of the terminal step (C72) and of `doctor`'s fix line for it,
/// in one place. The question itself is [`question`], the app's.
pub mod terminal_words {
    /// `doctor`'s fix line when the refused settings are exactly what the
    /// terminal step removes ([`super::REMOVE_COMMAND`]).
    #[must_use]
    pub fn doctor_fix() -> String {
        format!(
            "Run {}. It asks you first, keeps a copy of your OpenClaw settings, and removes only these. Or share from a separate OpenClaw. Then check again.",
            super::REMOVE_COMMAND
        )
    }
    /// The step could not ask OpenClaw ([`super::Offer::Unchecked`]; Dee,
    /// item 937).
    pub const NOT_ANSWERING: &str = "Batonly couldn't check OpenClaw's settings, because OpenClaw isn't answering. Batonly hasn't changed anything. If you just started OpenClaw, wait a moment; if it stays like this, start it again. Then run this again.";
    /// `doctor`'s fix line for [`super::Offer::Unchecked`] (Dee, item 937).
    pub const DOCTOR_NOT_ANSWERING: &str = "OpenClaw isn't answering, so Batonly couldn't check its settings. If you just started it, wait a moment. If it stays like this, start OpenClaw again. Then check again.";
    /// OpenClaw answered and nothing here is what the step removes.
    pub const NOTHING: &str = "No OpenClaw settings here need removing. Batonly hasn't changed anything. To see what stops sharing, run batonly connector doctor.";
    /// Only plain setting names are shown in terminal words: ASCII
    /// letters, digits and `. _ / @ : + -`, at most 200 characters. Other
    /// names would echo arbitrary config text into a terminal and are left
    /// out, as the app's `unsetSettings` does.
    fn plain_setting_name(name: &str) -> bool {
        let mut chars = 0;
        for c in name.chars() {
            if !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '@' | ':' | '+' | '-'))
            {
                return false;
            }
            chars += 1;
            if chars > 200 {
                return false;
            }
        }
        chars > 0
    }
    /// The mixed case (the agreed words): some refused settings
    /// Batonly can remove (`removable`), others it cannot (`others`). One
    /// `openclaw config unset <name>` line for each other setting, and the
    /// removable ones named as what the next run can remove.
    #[must_use]
    pub fn mixed(removable: &[String], others: &[String]) -> String {
        let others: Vec<&str> = others
            .iter()
            .map(String::as_str)
            .filter(|s| plain_setting_name(s))
            .collect();
        let removable: Vec<&str> = removable
            .iter()
            .map(String::as_str)
            .filter(|s| plain_setting_name(s))
            .collect();
        let others_text = if others.is_empty() {
            "other settings".to_owned()
        } else {
            others.join(", ")
        };
        let mut text = format!(
            "Batonly can't share your agent yet. It can't remove these OpenClaw settings for you: {others_text}. Remove each one yourself:"
        );
        for name in &others {
            text.push_str(&format!("\n  openclaw config unset {name}"));
        }
        let removable_text = if removable.is_empty() {
            "other settings".to_owned()
        } else {
            removable.join(", ")
        };
        text.push_str(&format!(
            "\nThis changes OpenClaw for all your agents, and Batonly keeps no copy of these, so note their values first. Then run this again, and Batonly can remove the rest: {removable_text}. Or share from a separate OpenClaw. Batonly hasn't changed anything."
        ));
        text
    }
    /// The owner said no.
    pub const DECLINED: &str = "Batonly hasn't changed anything.";
    /// No terminal to ask at.
    pub const NO_TERMINAL: &str =
        "Batonly hasn't changed anything. This step asks you first, so run it in a terminal.";
}

/// The question asked before [`remove`] (#1516), in Dee's words: what
/// changes for the owner's own OpenClaw. The app's system question and the
/// terminal step (`batonly connector remove-openclaw-settings`, C72) ask it
/// with these same words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub title: &'static str,
    pub message: String,
}

/// [`Question`] for `settings`, which are only
/// [`crate::lockdown::OPENCLAW_REMOVABLE_SETTINGS`]: the Codex entry (Codex
/// not installed), `skills.install` (exactly onboard's) and `tools.profile`
/// (exactly "full"). Only the tool profile changes anything for the owner's
/// own agents, so the tools sentence is said whenever it is among them, and
/// the leftover sentence otherwise (Dee, 16 Dec: true of every other setting
/// here).
#[must_use]
pub fn question(settings: &[String]) -> Question {
    // C61 (Dee, 13 Dec): Batonly puts the tool profile back when sharing stops.
    const TOOLS: &str = "While you share, your own OpenClaw agents lose the optional tools that plugins add. Batonly puts them back when you stop.";
    const COPY: &str = "Batonly keeps a copy of your OpenClaw settings first.";
    let profile = settings.iter().any(|s| s == PROFILE_SETTING);
    let (title, what) = match (settings.len(), profile) {
        (1, true) => ("Remove this OpenClaw setting?", TOOLS),
        (1, false) => (
            "Remove this OpenClaw setting?",
            "It is left over from OpenClaw's setup, and nothing you use changes.",
        ),
        (_, true) => ("Remove these OpenClaw settings?", TOOLS),
        (_, false) => (
            "Remove these OpenClaw settings?",
            "They are left over from OpenClaw's setup, and nothing you use changes.",
        ),
    };
    Question {
        title,
        message: format!("{what} {COPY}"),
    }
}

/// Why [`restore`] failed, in the words the app needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreError {
    /// `backup` is not a removal's backup of this config.
    NotOurs,
    /// The disk is full.
    DiskFull { copy: PathBuf },
    /// Batonly may not change the file.
    NotAllowed { copy: PathBuf },
    /// Another cause (in the log).
    Other { why: String, copy: Option<PathBuf> },
}

impl std::fmt::Display for RestoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotOurs => f.write_str(copy_words::not_ours()),
            Self::DiskFull { copy } => {
                write!(f, "the disk is full (the copy is at {})", copy.display())
            }
            Self::NotAllowed { copy } => write!(
                f,
                "not allowed to change OpenClaw's settings file (the copy is at {})",
                copy.display()
            ),
            Self::Other { why, copy } => match copy {
                Some(c) => write!(f, "{why} (the copy is at {})", c.display()),
                None => f.write_str(why),
            },
        }
    }
}

impl std::error::Error for RestoreError {}

/// Put the file at `config_path` back as backup `backup` (a removal's,
/// [`REASON`]) holds it, and check it reads so. B's "Put them back" after a
/// removal that could not be undone ([`RemoveDefaultsError::NotRestored`]).
///
/// # Errors
///
/// [`RestoreError`].
pub fn restore(
    store: &crate::config_backup::Store,
    config_path: &Path,
    backup: &str,
) -> Result<(), RestoreError> {
    let copy = removal_copy(store, config_path, backup).ok_or(RestoreError::NotOurs)?;
    let _lock = store.connector_lock().map_err(|e| RestoreError::Other {
        why: e.to_string(),
        copy: Some(copy.clone()),
    })?;
    // Checked again under the lock: still the newest backup of the file.
    if removal_copy(store, config_path, backup).is_none() {
        return Err(RestoreError::NotOurs);
    }
    let bytes = std::fs::read(&copy).map_err(|e| RestoreError::Other {
        why: format!("the copy can't be read: {e}"),
        copy: Some(copy.clone()),
    })?;
    if std::fs::read(config_path).is_ok_and(|now| now == bytes) {
        return Ok(());
    }
    let perms = std::fs::metadata(config_path).ok().map(|m| m.permissions());
    match write_back(config_path, &bytes, perms) {
        Ok(()) if std::fs::read(config_path).is_ok_and(|now| now == bytes) => Ok(()),
        Ok(()) => Err(RestoreError::Other {
            why: "the file was put back but reads differently".into(),
            copy: Some(copy),
        }),
        Err(e) if e.kind() == std::io::ErrorKind::StorageFull => {
            Err(RestoreError::DiskFull { copy })
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            Err(RestoreError::NotAllowed { copy })
        }
        Err(e) => Err(RestoreError::Other {
            why: e.to_string(),
            copy: Some(copy),
        }),
    }
}

/// Where backup `backup` keeps its copy, when it is the backup of a removal
/// ([`REASON`]) of the file at `config_path` that did not finish: no write
/// recorded after it, and still the newest backup of that file. `None`
/// otherwise, so an older removal's copy (B's file before a removal that
/// worked, with every write since lost) is never put back.
#[must_use]
pub fn removal_copy(
    store: &crate::config_backup::Store,
    config_path: &Path,
    backup: &str,
) -> Option<PathBuf> {
    let b = store.get(backup).ok()?;
    if b.path != config_path || !b.reason.starts_with(REASON) || b.after.is_some() {
        return None;
    }
    if store.newest(config_path).ok()??.id != b.id {
        return None;
    }
    store.copy_of(&b)
}

/// Write `bytes` over `path` through a temporary file beside it (with
/// `perms`, else owner-only), keeping the I/O error's kind.
fn write_back(
    path: &Path,
    bytes: &[u8],
    perms: Option<std::fs::Permissions>,
) -> std::io::Result<()> {
    use std::io::Write as _;
    // The file a dotfile manager's link points to, not the link.
    let path = &crate::config_backup::resolved(path);
    // Windows will not rename over a read-only file: clear the flag first;
    // the new file gets `perms` (read-only again) below.
    #[cfg(windows)]
    if let Some(p) = perms.as_ref().filter(|p| p.readonly()) {
        let mut writable = p.clone();
        #[allow(clippy::permissions_set_readonly_false)] // Windows: the flag only
        writable.set_readonly(false);
        std::fs::set_permissions(path, writable)?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.{}.batonly-tmp", now_ms()));
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let written = o.open(&tmp).and_then(|mut f| {
        f.write_all(bytes)?;
        f.sync_all()?;
        match perms {
            Some(p) => f.set_permissions(p),
            None => Ok(()),
        }
    });
    let renamed = written.and_then(|()| std::fs::rename(&tmp, path));
    if renamed.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    renamed
}

/// Put `bytes` back at `path` when the file is not exactly them any more,
/// and check it is: the error for a removal that failed with `why`.
fn put_back(path: &Path, bytes: &[u8], why: String, backup: &str) -> RemoveDefaultsError {
    let same = |p: &Path| std::fs::read(p).is_ok_and(|now| now == bytes);
    if same(path) {
        return RemoveDefaultsError::Failed(why);
    }
    let perms = std::fs::metadata(path).ok().map(|m| m.permissions());
    let backup = backup.to_owned();
    match write_back(path, bytes, perms) {
        Ok(()) if same(path) => RemoveDefaultsError::Failed(why),
        Ok(()) => RemoveDefaultsError::NotRestored {
            why: format!("{why}; the file was put back but reads differently"),
            backup,
        },
        Err(e) => RemoveDefaultsError::NotRestored {
            why: format!("{why}; putting it back failed: {e}"),
            backup,
        },
    }
}

/// Add `removal` to the record at `path` (created owner-only), written
/// whole through a temporary file.
fn add_to_record(path: &Path, removal: &Removal) -> Result<(), String> {
    let mut rec: Record = match std::fs::read(path) {
        Ok(b) => serde_json::from_slice(&b)
            .map_err(|e| format!("the record {} can't be read: {e}", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Record::default(),
        Err(e) => return Err(format!("the record {}: {e}", path.display())),
    };
    rec.version = 1;
    rec.removals.push(removal.clone());
    let text = serde_json::to_vec_pretty(&rec).map_err(|e| e.to_string())?;
    // Owner-only (0600 on Unix; the connector's folder is the owner's).
    crate::config_backup::write_via_temp(path, &text, None).map_err(|e| e.to_string())
}

/// The record at `path`; empty when there is none.
///
/// # Errors
///
/// It exists and cannot be read.
pub fn read_record(path: &Path) -> Result<Record, String> {
    match std::fs::read(path) {
        Ok(b) => serde_json::from_slice(&b).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Record::default()),
        Err(e) => Err(e.to_string()),
    }
}

/// The owner's remembered yes (C61; Dee, 13 Dec: the yes is asked once on
/// a computer), in the connector's folder beside [`RECORD_FILE`]: each
/// setting the owner said "Remove" to, with the value it had then. Written
/// only after a removal that worked; a "Cancel" is never written. Owner-only.
pub const YES_FILE: &str = "openclaw-removal-yes.json";

/// [`YES_FILE`]'s content.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RememberedYes {
    pub version: u32,
    /// Each setting, once, with the value the owner said yes to removing.
    pub entries: Vec<RemovedEntry>,
}

/// Where the remembered yes is kept: beside the record at `record`.
#[must_use]
pub fn yes_path(record: &Path) -> PathBuf {
    record.with_file_name(YES_FILE)
}

/// The remembered yes beside `record`; empty (no yes) when there is none
/// or it cannot be read, so the question shows again.
#[must_use]
pub fn read_yes(record: &Path) -> RememberedYes {
    std::fs::read(yes_path(record))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Add what `removal` removed to the remembered yes beside `record`: each
/// setting by name, with the value it had (a newer yes to the same setting
/// replaces the older value).
fn remember_yes(record: &Path, removal: &Removal) -> Result<(), String> {
    let mut yes = read_yes(record);
    yes.version = 1;
    for e in &removal.entries {
        yes.entries.retain(|y| y.name != e.name);
        yes.entries.push(e.clone());
    }
    let text = serde_json::to_vec_pretty(&yes).map_err(|e| e.to_string())?;
    crate::config_backup::write_via_temp(&yes_path(record), &text, None).map_err(|e| e.to_string())
}

/// Whether `yes` covers removing `names` from `root`: each one was said yes
/// to before, with exactly the value it has now (Bob, 13 Dec: by value). If
/// anything differs, the button and its question show again.
#[must_use]
pub fn yes_covers(yes: &RememberedYes, root: &Value, names: &[String]) -> bool {
    !names.is_empty()
        && names.iter().all(|n| {
            at(root, n)
                .is_some_and(|now| yes.entries.iter().any(|y| y.name == *n && y.value == *now))
        })
}

/// Remove, with no question, what the owner said yes to before (C61): when
/// [`offer`] would offer exactly settings that [`yes_covers`] covers, they
/// are removed as [`remove`] removes them (judged again, backed up first,
/// recorded). `None` when there is no remembered yes, nothing is offered,
/// or anything differs: the button and its question are the app's then.
/// `tools.profile` only when both OpenClaw versions are known and one is
/// outside the reviewed range (C70): a version that can't be learnt never
/// removes it by itself. The caller holds the connector's lock (the
/// connector, at the start of sharing).
///
/// # Errors
///
/// The names it tried to remove (none when the file could not be read),
/// with [`RemoveDefaultsError`], as [`remove`]'s.
pub(crate) async fn remove_remembered_held(
    control: &dyn OpenClawControl,
    store: &crate::config_backup::Store,
    config_path: &Path,
    agent: &str,
    record: &Path,
) -> Result<Option<Removal>, (Vec<String>, RemoveDefaultsError)> {
    if read_yes(record).entries.is_empty() {
        return Ok(None);
    }
    let (_, root) = read(config_path).map_err(|e| (Vec::new(), e))?;
    let program = control.version().await.ok();
    let gateway = control.gateway_version().await.ok().flatten();
    let Some(names) = removed_by_itself(
        control,
        &root,
        agent,
        record,
        [program.as_deref(), gateway.as_deref()],
    )
    .await
    else {
        return Ok(None);
    };
    remove_held(control, store, config_path, agent, &names, record)
        .await
        .map(Some)
        .map_err(|e| (names, e))
}

/// What a start removes from `root` by itself, with no question, before
/// its check ([`remove_remembered_held`], C61): the settings [`offer`]
/// would offer (the removable subset, even when other settings are left
/// untouched), when the remembered yes beside `record` covers
/// each with exactly its value now ([`yes_covers`]), and `tools.profile`
/// only when both OpenClaw versions (`[program, gateway]`) are known.
/// `None` otherwise. The start and the doctor's gateway settings line
/// (C105, while no connector runs) both ask this, so they never disagree.
pub async fn removed_by_itself(
    control: &dyn OpenClawControl,
    root: &Value,
    agent: &str,
    record: &Path,
    versions: [Option<&str>; 2],
) -> Option<Vec<String>> {
    let yes = read_yes(record);
    if yes.entries.is_empty() {
        return None;
    }
    let profile = GlobalToolsProfile::of(&versions);
    let names = match offer(control, root, agent, profile).await {
        Offer::Remove(names)
        | Offer::Mixed {
            removable: names, ..
        } => names,
        _ => return None,
    };
    if !yes_covers(&yes, root, &names) {
        return None;
    }
    if names.iter().any(|n| n == PROFILE_SETTING) && versions.iter().any(Option::is_none) {
        return None;
    }
    Some(names)
}

/// The removal record a start reads in the connector's folder
/// `connector_dir` (its journal's folder): only a connector's own
/// `<data>/connector` folder has one the start acts on
/// (`OpenClawAdapter::remove_remembered_defaults`).
#[must_use]
pub fn start_record(connector_dir: &Path) -> Option<PathBuf> {
    connector_dir
        .file_name()
        .is_some_and(|n| n == "connector")
        .then(|| connector_dir.join(RECORD_FILE))
}

/// The global tool profile's dotted name.
const PROFILE_SETTING: &str = "tools.profile";

/// Whether the record at `record` holds a removal of `tools.profile` from
/// `config_path` that is not put back yet: Batonly really took the tool
/// profile out, so the sentence on the sharing screen names "the optional
/// tools that plugins add" (C48, C61). False when the record can't be read.
#[must_use]
pub fn tool_profile_removed(record: &Path, config_path: &Path) -> bool {
    read_record(record).is_ok_and(|r| {
        r.removals.iter().any(|m| {
            m.config_path == config_path && m.entries.iter().any(|e| e.name == PROFILE_SETTING)
        })
    })
}

/// The merge patch that removes each dotted name: `null` at its place,
/// nothing else.
fn removal_patch(names: &[String]) -> Value {
    let mut patch = Value::Object(Map::new());
    for name in names {
        let mut here = &mut patch;
        let mut parts = name.split('.').peekable();
        while let Some(p) = parts.next() {
            let Value::Object(m) = here else { break };
            if parts.peek().is_none() {
                m.insert(p.to_owned(), Value::Null);
                break;
            }
            here = m
                .entry(p.to_owned())
                .or_insert_with(|| Value::Object(Map::new()));
        }
    }
    patch
}

/// The value at the dotted `name` in `root`.
pub(crate) fn at<'a>(root: &'a Value, name: &str) -> Option<&'a Value> {
    name.split('.').try_fold(root, |v, p| v.get(p))
}

/// `root` without the dotted `names`, without OpenClaw's own `meta` (its
/// write stamps it), and with no empty object left at any level: what must
/// be the same before and after a removal.
fn without(root: &Value, names: &[String]) -> Value {
    let mut v = root.clone();
    for name in names {
        // The names are fixed dotted keys (no `/` or `~`).
        let (parent, last) = name.rsplit_once('.').unwrap_or(("", name));
        let pointer = if parent.is_empty() {
            String::new()
        } else {
            format!("/{}", parent.replace('.', "/"))
        };
        if let Some(m) = v.pointer_mut(&pointer).and_then(Value::as_object_mut) {
            m.remove(last);
        }
    }
    if let Some(m) = v.as_object_mut() {
        m.remove("meta");
    }
    prune(&mut v);
    v
}

fn prune(v: &mut Value) {
    if let Value::Object(m) = v {
        for c in m.values_mut() {
            prune(c);
        }
        m.retain(|_, c| !matches!(c, Value::Object(o) if o.is_empty()));
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

pub mod copy_words;

#[cfg(test)]
mod tests;
