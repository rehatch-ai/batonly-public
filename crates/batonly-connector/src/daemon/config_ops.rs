//! The control socket's config ops (#387; ui-contract.md § 5.5 *Config*):
//! the reads `config.get` and `config.diff` (PR H1, here) and the writes
//! `config.update` and `config.undo` (PR H2, [`write`]).
//!
//! **The reads.** Both read `connector/connector.toml` once, as bytes:
//! no write, no command row, no event, no lock. `config.get` also lists
//! the backups of [`write`]'s own store (`connector/config-backups/toml/`,
//! [`backups`]) by ID and time, without creating it. The backups of #393
//! ([`crate::config_backup`]) are not opened: they are whole-file copies
//! of B's `openclaw.json` (they hold A2A tokens) in their own folder.
//!
//! **Secrets.** `config.get` echoes a value only when its key is on
//! [`ECHOED`] (an allow-list) and the value is not shaped like a secret
//! ([`secret_shaped`]); every other member is `{"set": bool}`. So the
//! starter key's file and variable (`[starter] api_key_file`,
//! `api_key_env`), B's model key's variable (`[runtime.model]
//! api_key_env` and `api_key_file`), any key whose name names a secret
//! ([`crate::config_backup::secret_key`]) and any key not on the list are
//! never shown.
//!
//! **`config.diff {patch}`.** `patch` is nested like the file (`{"mode3":
//! {"max_concurrent": 3}}`); `null` takes a key out (its default applies).
//! Only the keys of [`WRITABLE`] may be changed. A key the app may not
//! change is `config_key_refused` (`relay`, the runtime's kind, programs,
//! paths and endpoints, the opt-ins with their own dialog, the agents, the
//! storage origins, and any key that holds or names a secret); a key the
//! file has no place for, a value of the wrong type, or a file the change
//! would make invalid (checked by [`super::config::ConnectorConfig::parse`])
//! is `config_invalid`; a value shaped like a secret is
//! `config_secret_refused`. The patch is at most [`PATCH_MAX_BYTES`] of
//! JSON, [`PATCH_MAX_DEPTH`] tables deep and [`PATCH_MAX_KEYS`] members.
//! `preview_id` is the SHA-256 of the file's hash and the patch's
//! canonical JSON (sorted keys): the connector stores no previews.
//! `config.update` recomputes it from the file it reads.
//!
//! **Live or restart.** The connector reads `connector.toml` only when it
//! starts, so no key of it applies live today: [`LIVE`] is empty and any
//! change is `restart_needed`. What ui-contract.md § 5.9 item 4 calls live
//! (grants, skill approvals, the sharing pause, the starter budget) is
//! changed by its own ops, not by this file.

use std::path::Path;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::config_backup::{secret_key, secret_value};

/// The refusal codes of the config ops (errors.md § Config read codes).
pub(crate) mod code {
    /// The file does not load, a key the file has no place for, a value
    /// of the wrong type, or a change that would make the file invalid.
    pub(crate) const CONFIG_INVALID: &str = "config_invalid";
    /// A key the app may not change.
    pub(crate) const CONFIG_KEY_REFUSED: &str = "config_key_refused";
    /// A value shaped like a secret.
    pub(crate) const CONFIG_SECRET_REFUSED: &str = "config_secret_refused";
    /// `config.update` and `config.undo`: the file or a backup could not be
    /// written (nothing changed).
    pub(crate) const CONFIG_WRITE_FAILED: &str = "config_write_failed";
    /// Every code above.
    #[cfg(test)]
    pub(crate) const ALL: &[&str] = &[
        CONFIG_INVALID,
        CONFIG_KEY_REFUSED,
        CONFIG_SECRET_REFUSED,
        CONFIG_WRITE_FAILED,
    ];
}

/// The keys whose values `config.get` shows (dotted; `[]` is each element
/// of an array). An entry covers what is below it. Every other key is
/// `{"set": bool}`.
pub(crate) const ECHOED: &[&str] = &[
    "relay",
    "blob_origins",
    "runtime.kind",
    "runtime.agent",
    "runtime.reply",
    "runtime.gateway_url",
    "runtime.openclaw_bin",
    "runtime.node_bin",
    "runtime.config_path",
    "runtime.state_dir",
    "runtime.hermes_bin",
    "runtime.port",
    "runtime.manage_gateway",
    "runtime.allow_unreviewed_runtime_version",
    "runtime.allow_hermes_install_env",
    "runtime.neutral_path",
    "runtime.model.provider",
    "runtime.model.model",
    "runtime.model.base_url",
    "agents[].id",
    "agents[].name",
    "agents[].description",
    "agents[].isolation",
    "agents[].lookups",
    "agents[].skills[].id",
    "agents[].skills[].name",
    "agents[].skills[].description",
    "agents[].skills[].tags",
    "agents[].mode3",
    "mode2.port",
    "mode2.model",
    "mode2.openrouter_base_url",
    "mode2.handover_quiet_s",
    "mode2.cancel_routing",
    "starter.daily_budget_usd",
    "files.mode1_file_turns",
    "caps.default_wall_clock_s",
    "sharing.multiple_requesters",
    "mode3",
    "instances",
];

/// The type a writable key takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ty {
    Bool,
    /// A non-negative integer.
    Int,
    /// A string.
    Text,
}

/// The keys `config.diff` (and later `config.update`) may change, with
/// their types. The rest of the file is not the app's to change.
pub(crate) const WRITABLE: &[(&str, Ty)] = &[
    ("sharing.multiple_requesters", Ty::Bool),
    ("files.mode1_file_turns", Ty::Bool),
    ("caps.default_wall_clock_s", Ty::Int),
    ("mode3.max_concurrent", Ty::Int),
    ("mode3.max_per_peer", Ty::Int),
    ("mode3.max_stream_bytes", Ty::Int),
    ("mode3.call_timeout_s", Ty::Int),
    ("mode3.call_output_bytes", Ty::Int),
    ("mode3.keep_failure_logs", Ty::Bool),
    ("instances.min_free_disk_mb", Ty::Int),
    ("instances.max_instance_mb", Ty::Int),
    ("instances.hermes_max_running", Ty::Int),
    ("instances.hermes_min_free_memory_mb", Ty::Int),
    ("instances.hermes_idle_stop_s", Ty::Int),
    ("instances.hermes_max_rss_mb", Ty::Int),
    ("instances.hermes_start_wait_s", Ty::Int),
    ("instances.retain_after_revoke_days", Ty::Int),
    ("instances.retain_after_expiry_days", Ty::Int),
    ("starter.daily_budget_usd", Ty::Text),
    ("mode2.model", Ty::Text),
    ("mode2.handover_quiet_s", Ty::Int),
    ("mode2.cancel_routing", Ty::Text),
    ("runtime.model.model", Ty::Text),
];

/// The tables a patch may go into (to reach a writable key).
const TABLES: &[&str] = &[
    "sharing",
    "files",
    "caps",
    "mode3",
    "instances",
    "starter",
    "mode2",
    "runtime",
    "runtime.model",
];

/// Keys of the file the app may not change (`config_key_refused`): the
/// relay; the runtime's kind, programs, paths and endpoints; the opt-ins
/// that have their own dialog (`allow_unreviewed_runtime_version`,
/// `allow_hermes_install_env`); the keys that name a secret's file or
/// variable; and, in H1, the agents, the storage origins, the ports and
/// the Mode 2 and model endpoints.
const REFUSED: &[&str] = &[
    "relay",
    "blob_origins",
    "agents",
    "runtime.kind",
    "runtime.agent",
    "runtime.reply",
    "runtime.gateway_url",
    "runtime.openclaw_bin",
    "runtime.node_bin",
    "runtime.config_path",
    "runtime.state_dir",
    "runtime.hermes_bin",
    "runtime.port",
    "runtime.manage_gateway",
    "runtime.allow_unreviewed_runtime_version",
    "runtime.allow_hermes_install_env",
    "runtime.neutral_path",
    "runtime.model.provider",
    "runtime.model.base_url",
    "runtime.model.api_key_env",
    "runtime.model.api_key_file",
    "mode2.port",
    "mode2.openrouter_base_url",
    "starter.api_key_file",
    "starter.api_key_env",
];

/// The keys that apply without a restart: none (the connector reads the
/// file only when it starts; module docs).
pub(crate) const LIVE: &[&str] = &[];

/// The most JSON a patch may take.
pub(crate) const PATCH_MAX_BYTES: usize = 16 * 1024;
/// The deepest a patch may nest (`runtime.model.model` is 3).
pub(crate) const PATCH_MAX_DEPTH: usize = 4;
/// The most members a patch may have, tables included.
pub(crate) const PATCH_MAX_KEYS: usize = 64;
/// The longest key a refusal names.
const KEY_MAX_BYTES: usize = 64;

/// Why a config read failed.
#[derive(Debug)]
pub(crate) enum OpError {
    /// The file could not be read (the detail is for the log only).
    Store(String),
    /// A refusal (without `id`).
    Refused(Value),
}

fn refused(code: &str, error: &str, params: Value) -> OpError {
    OpError::Refused(super::command_refusal(code, error, params))
}

fn invalid(key: Option<&str>, problem: &str, error: &str) -> OpError {
    let mut p = json!({"problem": problem});
    if let Some(k) = key {
        p["key"] = json!(shown_key(k));
    }
    refused(code::CONFIG_INVALID, error, p)
}

/// A key as a refusal names it: cut to [`KEY_MAX_BYTES`], and never a
/// member name shaped like a secret.
fn shown_key(k: &str) -> String {
    if secret_shaped(k) {
        return "<hidden>".to_owned();
    }
    let mut end = k.len().min(KEY_MAX_BYTES);
    while !k.is_char_boundary(end) {
        end -= 1;
    }
    k[..end].to_owned()
}

/// Whether a string holds a secret whatever its key: the backups' test
/// ([`secret_value`]: user information in a URL, a secret-named parameter,
/// an authorization value, a `name=value` with a secret name), a word
/// that starts with a model-key prefix ([`crate::redact::KEY_PREFIXES`]; any
/// case, and a word of a URL's path or query counts), or a word the
/// redactor's word test names ([`crate::redact::secret_word`]: long runs of
/// letters and digits, such as a JSON web token or a code host's token) that
/// is not shaped like a model's name ([`is_slug`]).
pub(crate) fn secret_shaped(s: &str) -> bool {
    secret_value(s)
        || s.split(|c: char| {
            c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | '=' | '/' | '?' | '&' | ':')
        })
        .any(|w| {
            let w = w.to_ascii_lowercase();
            crate::redact::KEY_PREFIXES
                .iter()
                .any(|p| w.len() > p.len() && w.starts_with(p))
        })
        || s.split(|c: char| !crate::redact::token_char(c))
            .any(|w| crate::redact::secret_word(w) && !is_slug(w))
}

/// The longest part of an [`is_slug`] name made of letters only.
const SLUG_LETTERS_MAX: usize = 16;
/// The longest part of an [`is_slug`] name made of digits only (a date).
const SLUG_DIGITS_MAX: usize = 8;
/// The longest part of an [`is_slug`] name that mixes letters and digits
/// (`405b`, `v3p1`, `8x22b`).
const SLUG_MIXED_MAX: usize = 6;
/// The most parts of an [`is_slug`] name that mix letters and digits.
const SLUG_MIXED_PARTS: usize = 2;
/// An [`is_slug`] name has a part of at least this many letters only.
const SLUG_NAME_MIN: usize = 3;

/// Whether `w` is shaped like a model id or a setting's name
/// (`claude-3-5-sonnet-20241022`, `llama-v3p1-405b-instruct`): two or more
/// parts joined by `-` or `_`, each of ASCII letters and digits and either
/// letters only (at most [`SLUG_LETTERS_MAX`]), digits only (at most
/// [`SLUG_DIGITS_MAX`]) or both (at most [`SLUG_MIXED_MAX`], in at most
/// [`SLUG_MIXED_PARTS`] parts), with at least one part of
/// [`SLUG_NAME_MIN`] or more letters only. A token's groups do not fit.
fn is_slug(w: &str) -> bool {
    let mut mixed = 0;
    let mut named = false;
    for p in w.split(['-', '_']) {
        if p.is_empty() || !p.bytes().all(|c| c.is_ascii_alphanumeric()) {
            return false;
        }
        let digits = p.bytes().filter(u8::is_ascii_digit).count();
        let max = if digits == 0 {
            named |= p.len() >= SLUG_NAME_MIN;
            SLUG_LETTERS_MAX
        } else if digits == p.len() {
            SLUG_DIGITS_MAX
        } else {
            mixed += 1;
            SLUG_MIXED_MAX
        };
        if p.len() > max {
            return false;
        }
    }
    w.contains(['-', '_']) && named && mixed <= SLUG_MIXED_PARTS
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = std::fmt::Write::write_fmt(&mut s, format_args!("{b:02x}"));
        s
    })
}

/// The SHA-256 (hex) of the file's bytes: `config.get`'s `file_hash`.
pub(crate) fn file_hash(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// `config.diff`'s `preview_id`: the SHA-256 (hex) of the file's hash, a
/// line feed and the patch's canonical JSON (members sorted, no spaces).
pub(crate) fn preview_id(file_hash: &str, patch: &Value) -> String {
    let mut h = Sha256::new();
    h.update(file_hash.as_bytes());
    h.update(b"\n");
    h.update(canonical(patch).as_bytes());
    hex(&h.finalize())
}

/// `v` as JSON with every object's members sorted.
fn canonical(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let body: Vec<String> = keys
                .iter()
                .map(|k| format!("{}:{}", Value::String((*k).clone()), canonical(&m[*k])))
                .collect();
            format!("{{{}}}", body.join(","))
        }
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(canonical).collect::<Vec<_>>().join(",")
        ),
        other => other.to_string(),
    }
}

/// The file as read: its text, its bytes' hash and its TOML as JSON. The
/// file must load ([`super::config::ConnectorConfig::parse`]).
struct File {
    text: String,
    hash: String,
    json: Value,
}

/// Whether `config` (`connector run --config`) names a file other than the
/// data directory's own `connector/connector.toml`, the only file the config
/// ops read and write. Paths are compared resolved; one that cannot be
/// resolved (the data directory has no such file) counts as another file.
pub(crate) fn names_other_file(data_dir: &Path, config: Option<&Path>) -> bool {
    let Some(given) = config else { return false };
    match (
        std::fs::canonicalize(given),
        std::fs::canonicalize(super::config_path(data_dir)),
    ) {
        (Ok(given), Ok(own)) => given != own,
        _ => true,
    }
}

/// Every config op's refusal on a connector started with another file
/// ([`names_other_file`]): nothing is read or written.
pub(crate) fn other_file() -> OpError {
    invalid(
        None,
        "other_config_file",
        "the connector was started with `--config` naming another file, so the app can't read or change its settings; edit that file by hand",
    )
}

fn read_file(data_dir: &Path) -> Result<File, OpError> {
    let path = super::config_path(data_dir);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(invalid(
                None,
                "missing",
                "connector.toml is missing; set the connector up again",
            ));
        }
        Err(e) => return Err(OpError::Store(format!("{}: {e}", path.display()))),
    };
    let hash = file_hash(&bytes);
    let not_loading = || {
        invalid(
            None,
            "file_rejected",
            "connector.toml does not load; `batonly connector doctor` says why",
        )
    };
    let text = std::str::from_utf8(&bytes).map_err(|_| not_loading())?;
    // Checked as the connector checks it at start; the reason is not
    // passed on (doctor has it), so no value of the file is repeated.
    super::config::ConnectorConfig::parse(text).map_err(|_| not_loading())?;
    let table: toml::Table = text.parse().map_err(|_| not_loading())?;
    let json = serde_json::to_value(&table).map_err(|_| not_loading())?;
    Ok(File {
        text: text.to_owned(),
        hash,
        json,
    })
}

/// Whether `path` (dotted, `[]` per array element) is shown.
fn echoed(path: &str) -> bool {
    ECHOED.iter().any(|p| {
        path == *p
            || path
                .strip_prefix(p)
                .is_some_and(|rest| rest.starts_with('.') || rest.starts_with('['))
    })
}

/// Whether a value counts as set: anything but an empty string, list or
/// table.
fn is_set(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        _ => true,
    }
}

fn set(v: &Value) -> Value {
    json!({"set": is_set(v)})
}

/// `v` at `path` with every member that is not shown as `{"set": bool}`.
fn mask(v: &Value, path: &str) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| {
                    let child = join(path, k);
                    let x = if secret_key(k) {
                        set(x)
                    } else {
                        mask(x, &child)
                    };
                    (k.clone(), x)
                })
                .collect(),
        ),
        Value::Array(a) => {
            let child = format!("{path}[]");
            let below = |p: &&str| p.starts_with(child.as_str());
            if echoed(&child) || ECHOED.iter().any(below) {
                Value::Array(a.iter().map(|x| mask(x, &child)).collect())
            } else {
                set(v)
            }
        }
        Value::String(s) if !echoed(path) || secret_shaped(s) => set(v),
        other if !echoed(path) => set(other),
        other => other.clone(),
    }
}

fn join(at: &str, k: &str) -> String {
    if at.is_empty() {
        k.to_owned()
    } else {
        format!("{at}.{k}")
    }
}

/// `config.get`'s members (without `seq`).
///
/// # Errors
///
/// `config_invalid` when the file is missing or does not load;
/// [`OpError::Store`] when it or the backups' folder cannot be read.
pub(crate) fn get(data_dir: &Path) -> Result<Value, OpError> {
    let f = read_file(data_dir)?;
    // The diffs `config.update` kept (H2), not #393's whole-file copies of
    // B's `openclaw.json` (module docs). Listed by ID and time only.
    let backups: Vec<Value> = backups::list(data_dir)
        .map_err(OpError::Store)?
        .into_iter()
        .map(|b| json!({"backup_id": b.id, "at": b.at}))
        .collect();
    Ok(json!({
        "config": mask(&f.json, ""),
        "file_hash": f.hash,
        "backups": backups,
    }))
}

/// One validated change of a patch: the key and its new value (`null`:
/// taken out).
struct Leaf {
    key: String,
    to: Value,
}

/// Check `patch` and collect its leaves, in key order.
fn leaves(patch: &Value) -> Result<Vec<Leaf>, OpError> {
    let Value::Object(top) = patch else {
        return Err(invalid(
            Some("(patch)"),
            "wrong_type",
            "`patch` must be an object",
        ));
    };
    let bytes = serde_json::to_vec(patch).map_or(usize::MAX, |b| b.len());
    if bytes > PATCH_MAX_BYTES {
        return Err(invalid(
            Some("(patch)"),
            "too_large",
            &format!("`patch` is over {PATCH_MAX_BYTES} bytes"),
        ));
    }
    match members(patch, 0) {
        Some(n) if n <= PATCH_MAX_KEYS => {}
        Some(_) => {
            return Err(invalid(
                Some("(patch)"),
                "too_many_keys",
                &format!("`patch` has more than {PATCH_MAX_KEYS} members"),
            ));
        }
        None => {
            return Err(invalid(
                Some("(patch)"),
                "too_deep",
                &format!("`patch` nests more than {PATCH_MAX_DEPTH} tables"),
            ));
        }
    }
    let mut out = Vec::new();
    walk(top, "", &mut out)?;
    Ok(out)
}

/// How many members `v` has, tables and lists included, at every depth;
/// `None` when it nests deeper than [`PATCH_MAX_DEPTH`] (`depth`: the
/// tables above `v`).
fn members(v: &Value, depth: usize) -> Option<usize> {
    let below: Box<dyn Iterator<Item = &Value>> = match v {
        Value::Object(m) => Box::new(m.values()),
        Value::Array(a) => Box::new(a.iter()),
        _ => return Some(0),
    };
    if depth >= PATCH_MAX_DEPTH {
        return None;
    }
    below.map(|x| Some(1 + members(x, depth + 1)?)).sum()
}

fn walk(m: &Map<String, Value>, at: &str, out: &mut Vec<Leaf>) -> Result<(), OpError> {
    for (k, v) in m {
        let key = join(at, k);
        // One table per level: a dotted member is not a path.
        if k.is_empty() || k.contains(['.', '[', ']']) {
            return Err(invalid(
                Some(&key),
                "unknown_key",
                "connector.toml has no such setting (name each table as an object)",
            ));
        }
        if let Some((_, ty)) = WRITABLE.iter().find(|(w, _)| *w == key) {
            let fits = match (ty, v) {
                (_, Value::Null) | (Ty::Bool, Value::Bool(_)) => true,
                (Ty::Int, n) => n.is_u64(),
                (Ty::Text, Value::String(s)) => s.len() <= 4096,
                _ => false,
            };
            if !fits {
                return Err(invalid(
                    Some(&key),
                    "wrong_type",
                    "this setting takes another kind of value",
                ));
            }
            if v.as_str().is_some_and(secret_shaped) {
                return Err(refused(
                    code::CONFIG_SECRET_REFUSED,
                    "this value looks like a key or a token; secrets never go into connector.toml through the app",
                    json!({"key": key}),
                ));
            }
            out.push(Leaf { key, to: v.clone() });
        } else if REFUSED.contains(&key.as_str()) || secret_key(k) {
            return Err(refused(
                code::CONFIG_KEY_REFUSED,
                "the app may not change this setting",
                json!({"key": shown_key(&key)}),
            ));
        } else if TABLES.contains(&key.as_str()) {
            match v {
                Value::Object(sub) => walk(sub, &key, out)?,
                _ => {
                    return Err(invalid(
                        Some(&key),
                        "wrong_type",
                        "this is a table: name the settings in it",
                    ));
                }
            }
        } else {
            return Err(invalid(
                Some(&key),
                "unknown_key",
                "connector.toml has no such setting",
            ));
        }
    }
    Ok(())
}

/// The value at dotted `key` in `v` (`Null` when absent).
fn at<'a>(v: &'a Value, key: &str) -> &'a Value {
    key.split('.')
        .try_fold(v, |v, k| v.get(k))
        .unwrap_or(&Value::Null)
}

/// Set (or, for `null`, take out) dotted `key` in `v`, making tables on the
/// way.
fn put(v: &mut Value, key: &str, to: &Value) {
    let mut parts: Vec<&str> = key.split('.').collect();
    let Some(last) = parts.pop() else { return };
    let mut cur = v;
    for p in parts {
        if !cur.get(p).is_some_and(Value::is_object) {
            cur[p] = json!({});
        }
        cur = &mut cur[p];
    }
    if let Value::Object(m) = cur {
        if to.is_null() {
            m.remove(last);
        } else {
            m.insert(last.to_owned(), to.clone());
        }
    }
}

/// One key a patch changes, with the file's value (`from`) and the
/// patch's (`to`); `Null`: not in the file, or taken out.
pub(super) struct Change {
    pub(super) key: String,
    pub(super) from: Value,
    pub(super) to: Value,
}

/// What a patch does to the file as read: the changes (only the keys whose
/// value changes, in key order) and the file as JSON after them, checked to
/// load as the connector loads it.
struct Plan {
    changes: Vec<Change>,
    after: Value,
}

/// `patch`'s leaves applied to `f` (`config.diff` and, on the file it reads
/// again, `config.update`).
fn plan(f: &File, leaves: &[Leaf]) -> Result<Plan, OpError> {
    let mut after = f.json.clone();
    let mut changes = Vec::new();
    for l in leaves {
        let from = at(&f.json, &l.key);
        if *from != l.to {
            changes.push(Change {
                key: l.key.clone(),
                from: from.clone(),
                to: l.to.clone(),
            });
        }
        put(&mut after, &l.key, &l.to);
    }
    if !changes.is_empty() {
        check_after(&after, leaves)?;
    }
    Ok(Plan { changes, after })
}

/// The keys of `changes` that apply without a restart, and whether any
/// other changed.
fn live_of(changes: &[Change]) -> (Vec<&str>, bool) {
    let live: Vec<&str> = changes
        .iter()
        .map(|c| c.key.as_str())
        .filter(|k| LIVE.contains(k))
        .collect();
    let restart_needed = changes.len() > live.len();
    (live, restart_needed)
}

/// `config.diff`'s members (without `seq`) for `patch`.
///
/// # Errors
///
/// `config_invalid`, `config_key_refused` or `config_secret_refused` (the
/// module docs say when); [`OpError::Store`] when the file cannot be read.
pub(crate) fn diff(data_dir: &Path, patch: &Value) -> Result<Value, OpError> {
    let leaves = leaves(patch)?;
    let f = read_file(data_dir)?;
    let p = plan(&f, &leaves)?;
    let changes: Vec<Value> = p
        .changes
        .iter()
        .map(|c| json!({"key": c.key, "from": mask(&c.from, &c.key), "to": mask(&c.to, &c.key)}))
        .collect();
    let (live, restart_needed) = live_of(&p.changes);
    Ok(json!({
        "preview_id": preview_id(&f.hash, patch),
        "changes": changes,
        "restart_needed": restart_needed,
        "live": live,
    }))
}

/// The file with the patch applied must load as the connector loads it.
fn check_after(after: &Value, leaves: &[Leaf]) -> Result<(), OpError> {
    let key = match leaves {
        [one] => one.key.as_str(),
        _ => "(patch)",
    };
    let table: toml::Table = serde_json::from_value(after.clone())
        .map_err(|_| invalid(Some(key), "wrong_type", "a value does not fit the file"))?;
    let text = toml::to_string(&table)
        .map_err(|_| invalid(Some(key), "wrong_type", "a value does not fit the file"))?;
    super::config::ConnectorConfig::parse(&text).map_err(|e| {
        // The connector's own words (they never repeat a key; a second
        // line takes out anything shaped like one).
        let words = crate::redact::redact_text(&e.0, &[]);
        invalid(Some(key), "rejected", &words)
    })?;
    Ok(())
}

pub(crate) mod backups;
pub(crate) mod write;

#[cfg(test)]
mod tests;
