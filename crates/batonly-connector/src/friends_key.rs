//! The AI key for friends' cards (C16 parts 2 and 3; C102 #1822): the one
//! place that saves it, says whether one is saved and removes it, for the
//! app's key box and Settings row (`share_key_save`, `ai_key_status`,
//! `ai_key_remove`) and the terminal's `batonly connector key` alike, so the
//! two always agree.
//!
//! - **Saving** checks the key's shape (one token of visible ASCII that
//!   starts `sk-or-`), that the connector is set up in a folder inside the
//!   user's profile, and that the setup can take the key ([`can_take_key`]),
//!   all before the key goes anywhere; then the caller asks OpenRouter
//!   ([`Accepts`]); then the key file is replaced in one step and the config
//!   that names it is written ([`write`]), the key file put back as it was
//!   if the config can't be.
//! - **Removing** deletes the key file and leaves the config, so adding a
//!   key again is one save.
//! - **Nothing here** returns, prints, logs or formats the key: the errors
//!   are codes ([`code`]).

use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use crate::daemon::{self, FriendsKeyError, RuntimeConfig};
use crate::starter_key::{Problem, check_model_key, write_model_key};

/// The codes a save or a removal is refused with: the app's own
/// (`share_setup::code`), the same strings.
pub mod code {
    /// The connector is not set up in its folder.
    pub const NOT_SET_UP: &str = "share_not_set_up";
    /// CN-15: the connector's folder is not inside the user's profile.
    pub const OUTSIDE_PROFILE: &str = "share_data_dir_outside_profile";
    /// The setup's runtime takes no key (the stand-in).
    pub const NOT_HERMES: &str = "share_not_hermes";
    /// The config was changed so that the key can't be added safely.
    pub const CONFIG_CHANGED: &str = "share_config_changed";
    /// Nothing was given.
    pub const KEY_EMPTY: &str = "share_key_empty";
    /// Not one token of visible ASCII.
    pub const KEY_BAD_FORMAT: &str = "share_key_bad_format";
    /// The key file or the config could not be written.
    pub const KEY_WRITE_FAILED: &str = "share_key_write_failed";
    /// C16 part 3: an OpenClaw setup on Windows, where friends' copies are
    /// not available yet (`per_requester_windows_acl`, #668).
    pub const AI_KEY_NO_COPIES: &str = "share_ai_key_no_copies";
    /// Not an OpenRouter key, or OpenRouter refused it.
    pub const AI_KEY_REFUSED: &str = "share_ai_key_refused";
    /// The key file could not be removed; it is still there.
    pub const AI_KEY_REMOVE_FAILED: &str = "share_ai_key_remove_failed";
    /// The config can't be read.
    pub const CONFIG_INVALID: &str = "share_config_invalid";
}

/// The name the key file has inside the connector's folder.
pub const KEY_FILE: &str = "model-key";

/// How every OpenRouter key starts: anything else is refused before it is
/// sent anywhere.
pub const OPENROUTER_KEY_START: &str = "sk-or-";

/// OpenRouter's read of the key it is called with (`GET`, the key as the
/// bearer): an answer about the key, nothing changed. Fixed here.
pub const OPENROUTER_KEY_URL: &str = "https://openrouter.ai/api/v1/key";

/// How long the key's check with OpenRouter may take before the key is
/// saved unchecked.
pub const KEY_CHECK_WITHIN: std::time::Duration = std::time::Duration::from_secs(10);

/// What OpenRouter said of a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accepts {
    /// It answered with the key's record.
    Yes,
    /// It refused the key (401 or 403).
    No,
    /// No answer about the key (no network, another status, too slow): the
    /// key is saved, and the connector's start check finds a key that does
    /// not work.
    Unknown,
}

/// [`Accepts`] for an HTTP status from [`OPENROUTER_KEY_URL`].
#[must_use]
pub fn accepts_of(status: u16) -> Accepts {
    match status {
        200..=299 => Accepts::Yes,
        401 | 403 => Accepts::No,
        _ => Accepts::Unknown,
    }
}

/// Ask OpenRouter whether it accepts `key`, the terminal's way: one `GET`
/// of [`OPENROUTER_KEY_URL`] over the connector's own checked connection
/// (the one web pages and Tavily are reached with), the key only as the
/// bearer (a header marked sensitive), within [`KEY_CHECK_WITHIN`]. The
/// app asks the same address with its own HTTP client; both read the status
/// with [`accepts_of`].
pub async fn openrouter_accepts(key: &str) -> Accepts {
    let Ok(deps) = crate::lookup::fetch::Deps::system() else {
        return Accepts::Unknown;
    };
    match tokio::time::timeout(
        KEY_CHECK_WITHIN,
        crate::lookup::search::bearer_get_status(&deps, OPENROUTER_KEY_URL, key),
    )
    .await
    {
        Ok(Some(s)) => accepts_of(s),
        _ => Accepts::Unknown,
    }
}

/// CN-15: the data folder must be inside the user's profile (a folder
/// elsewhere may be readable by other accounts, and its list is not
/// checked). No known home also refuses.
#[must_use]
pub fn inside_profile(dir: &Path, home: Option<&Path>) -> bool {
    use std::path::Component;
    let Some(home) = home else { return false };
    if dir.components().any(|c| c == Component::ParentDir) {
        return false;
    }
    // Links (a junction, a symbolic link) are looked through: the nearest
    // folder that exists is resolved, and the rest follows it.
    let (dir, home) = (resolved(dir), resolved(home));
    let (dir, home) = (dir.as_path(), home.as_path());
    #[cfg(windows)]
    {
        let low = |p: &Path| p.to_string_lossy().to_lowercase().replace('/', "\\");
        let (d, h) = (low(dir), low(home));
        d.starts_with(&format!("{}\\", h.trim_end_matches('\\'))) && d != h
    }
    #[cfg(not(windows))]
    {
        dir != home && dir.starts_with(home)
    }
}

/// `p` with the nearest existing folder made canonical (links followed); the
/// part that does not exist yet stays as it is.
fn resolved(p: &Path) -> PathBuf {
    let mut tail = Vec::new();
    let mut at = p;
    loop {
        if let Ok(c) = std::fs::canonicalize(at) {
            return tail.iter().rev().fold(c, |acc, part| acc.join(part));
        }
        match (at.parent(), at.file_name()) {
            (Some(up), Some(name)) => {
                tail.push(name.to_owned());
                at = up;
            }
            _ => return p.to_path_buf(),
        }
    }
}

/// `key` trimmed (a pasted key often has a newline or a space at an end),
/// when it has an OpenRouter key's shape.
///
/// # Errors
///
/// [`code::KEY_EMPTY`], [`code::KEY_BAD_FORMAT`] or
/// [`code::AI_KEY_REFUSED`] (not `sk-or-`).
pub fn shaped(key: &str) -> Result<Zeroizing<String>, &'static str> {
    let key = Zeroizing::new(key.trim().to_owned());
    check_model_key(&key).map_err(|p| match p {
        Problem::Empty => code::KEY_EMPTY,
        _ => code::KEY_BAD_FORMAT,
    })?;
    if !key.starts_with(OPENROUTER_KEY_START) {
        return Err(code::AI_KEY_REFUSED);
    }
    Ok(key)
}

/// Where the connector is and whether a key may be saved or removed there:
/// set up, in a folder inside the user's profile.
///
/// # Errors
///
/// [`code::NOT_SET_UP`] or [`code::OUTSIDE_PROFILE`].
pub fn place_ok(dir: &Path, set_up: bool, home: Option<&Path>) -> Result<(), &'static str> {
    if !set_up {
        return Err(code::NOT_SET_UP);
    }
    if !inside_profile(dir, home) {
        return Err(code::OUTSIDE_PROFILE);
    }
    Ok(())
}

/// Whether the setup in `dir` can take an AI key: OpenClaw (not on
/// Windows, [`code::AI_KEY_NO_COPIES`]; no `[mode2]` or
/// `multiple_requesters`, and a `[runtime.model]`, if any, OpenRouter's with
/// no key file of its own elsewhere), or Hermes with OpenRouter's
/// `[runtime.model]` and no key file of its own elsewhere: what
/// [`daemon::set_friends_key`] and [`daemon::set_friends_copies`] refuse,
/// checked before the key is sent anywhere.
///
/// # Errors
///
/// The code.
pub fn can_take_key(dir: &Path) -> Result<(), &'static str> {
    can_take_key_on(dir, cfg!(windows))
}

/// [`can_take_key`] as on Windows (`windows`) or elsewhere.
///
/// # Errors
///
/// The code.
pub fn can_take_key_on(dir: &Path, windows: bool) -> Result<(), &'static str> {
    let cfg = daemon::ConnectorConfig::load(&daemon::config_path(dir))
        .map_err(|_| code::CONFIG_INVALID)?;
    let ours = |f: &Path| f == daemon::connector_dir(dir).join(KEY_FILE);
    match &cfg.runtime {
        // C16 part 3: the key switches the copies on (`set_friends_copies`).
        RuntimeConfig::Openclaw { .. } if windows => Err(code::AI_KEY_NO_COPIES),
        RuntimeConfig::Openclaw { model, .. }
            if cfg.mode2.is_none()
                && !cfg.sharing.multiple_requesters
                && model.as_ref().is_none_or(|m| {
                    m.provider == "openrouter" && m.api_key_file.as_deref().is_none_or(ours)
                }) =>
        {
            Ok(())
        }
        RuntimeConfig::Hermes { model: Some(m), .. }
            if m.provider == "openrouter" && m.api_key_file.as_deref().is_none_or(ours) =>
        {
            Ok(())
        }
        RuntimeConfig::Openclaw { .. } | RuntimeConfig::Hermes { .. } => Err(code::CONFIG_CHANGED),
        RuntimeConfig::Fake { .. } | RuntimeConfig::Boxed {} => Err(code::NOT_HERMES),
    }
}

/// The key file, then the config that names it: in that order, so a config
/// never names a file that is not there (that would stop the connector).
/// If the config can't be written, the key file goes back to what it was
/// (the earlier key, or none): the key in use stays.
///
/// # Errors
///
/// The code.
pub fn write(dir: &Path, key: &str) -> Result<(), &'static str> {
    write_with(dir, key, |dir, key_path, hermes| {
        if hermes {
            daemon::set_friends_key(dir, key_path)
        } else {
            daemon::set_friends_copies(dir, key_path)
        }
        .map(drop)
        .map_err(|e| match e {
            FriendsKeyError::Unreadable => code::CONFIG_INVALID,
            FriendsKeyError::NotHermes
            | FriendsKeyError::NotOpenRouter
            | FriendsKeyError::NotEditable
            | FriendsKeyError::Changed
            | FriendsKeyError::LinkNotPrivate => code::CONFIG_CHANGED,
            FriendsKeyError::Failed => code::KEY_WRITE_FAILED,
            FriendsKeyError::NoCopies => code::AI_KEY_NO_COPIES,
        })
    })
}

/// [`write`] with the config's write given (a test makes it fail).
///
/// # Errors
///
/// The code.
pub fn write_with<E>(
    dir: &Path,
    key: &str,
    write_config: impl FnOnce(&Path, &Path, bool) -> Result<(), E>,
) -> Result<(), E>
where
    E: From<&'static str>,
{
    let hermes = match daemon::ConnectorConfig::load(&daemon::config_path(dir))
        .map_err(|_| E::from(code::CONFIG_INVALID))?
        .runtime
    {
        RuntimeConfig::Hermes { .. } => true,
        RuntimeConfig::Openclaw { .. } => false,
        RuntimeConfig::Fake { .. } | RuntimeConfig::Boxed {} => {
            return Err(E::from(code::NOT_HERMES));
        }
    };
    let key_path = daemon::connector_dir(dir).join(KEY_FILE);
    // The folder's own owner-only setting is made sure of before a key goes
    // in (a folder an older build made keeps what it had).
    batonly_relay_client::device_dir::private_dir(&daemon::connector_dir(dir))
        .map_err(|_| E::from(code::KEY_WRITE_FAILED))?;
    // The key in use, kept (wiped after) to be put back.
    let before = std::fs::read_to_string(&key_path).ok().map(Zeroizing::new);
    write_model_key(&key_path, key).map_err(|_| E::from(code::KEY_WRITE_FAILED))?;
    if let Err(e) = write_config(dir, &key_path, hermes) {
        match &before {
            Some(old) => {
                let _ = write_model_key(&key_path, old.trim());
            }
            None => {
                let _ = std::fs::remove_file(&key_path);
            }
        }
        return Err(e);
    }
    Ok(())
}

/// Whether an AI key is saved: the key file is there, a regular file (not
/// read). The key itself never leaves the file.
#[must_use]
pub fn saved(dir: &Path) -> bool {
    std::fs::symlink_metadata(daemon::connector_dir(dir).join(KEY_FILE))
        .is_ok_and(|m| m.file_type().is_file())
}

/// Remove the saved AI key: the key file goes. A Hermes setup, or an
/// OpenClaw one with copies on (C16 part 3), can no longer start then (its
/// config names the file); the config is left as it is, so adding a key
/// again is one save. `Ok` also when there was none.
///
/// # Errors
///
/// [`code::AI_KEY_REMOVE_FAILED`] (the file is still there).
pub fn remove(dir: &Path) -> Result<(), &'static str> {
    match std::fs::remove_file(daemon::connector_dir(dir).join(KEY_FILE)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(code::AI_KEY_REMOVE_FAILED),
    }
}

#[cfg(test)]
mod tests;
