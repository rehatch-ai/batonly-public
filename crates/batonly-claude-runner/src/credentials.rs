//! Credential sharing and token-expiry helpers for the Claude Code runner.
//!
//! Claude Code keeps its subscription sign-in in `.credentials.json` inside
//! its config folder. With the keychain denied in the box, that file is the
//! sign-in (plan P4/P7). X3 owns the sharing folder and refresh with one
//! writer; this module links the one credential file into each friend's
//! settings home and reads or forces the stored expiry for diagnostics and
//! the P7 trial probe.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// Name Claude Code uses for its credential file in the config folder.
pub const CREDENTIALS_FILE: &str = ".credentials.json";

/// Error from a credential helper.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CredentialsError {
    /// The credential file is missing.
    #[error("credentials file not found: {0}")]
    NotFound(String),
    /// Reading or writing failed.
    #[error("credentials i/o failed: {0}")]
    Io(String),
    /// The file is not the expected JSON shape.
    #[error("credentials file is malformed: {0}")]
    Malformed(String),
    /// A different file is already linked in the settings home.
    #[error("credentials conflict: {0}")]
    Conflict(String),
    /// The credential file has unsafe ownership or permissions.
    #[error("credentials permissions unsafe: {0}")]
    Permissions(String),
    /// Sharing could not be set up on this platform.
    #[error("credentials sharing unsupported: {0}")]
    Unsupported(String),
}

/// Outcome of linking the sharing credential into a settings home.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareOutcome {
    /// The per-friend settings home now links to the sharing file.
    Linked,
    /// The link was already in place.
    AlreadyLinked,
    /// The sharing folder has no credential file yet.
    NotPresent,
}

/// Result of forcing the stored token expiry (the P7 probe edits this).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExpiryEdit {
    /// Expiry before the edit, in Unix milliseconds, if there was one.
    pub previous_ms: Option<u64>,
    /// Expiry after the edit, in Unix milliseconds.
    pub new_ms: u64,
}

/// The credential file path inside a settings home.
#[must_use]
pub fn credentials_path(settings_home: &Path) -> PathBuf {
    settings_home.join(CREDENTIALS_FILE)
}

/// Current Unix time in milliseconds.
#[must_use]
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Read the stored access-token expiry (Unix milliseconds) from a settings
/// home's credential file. Understands Claude Code's
/// `claudeAiOauth.expiresAt` and, for older files, a top-level `expiresAt`.
///
/// # Errors
///
/// The credential file is missing, unreadable or malformed.
pub fn read_token_expiry(settings_home: &Path) -> Result<Option<u64>, CredentialsError> {
    let path = credentials_path(settings_home);
    let text = fs::read_to_string(&path).map_err(|e| io_error(&path, &e))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| CredentialsError::Malformed(format!("{}: {e}", path.display())))?;
    Ok(expiry_from_json(&value))
}

/// Read the expiry directly from a credential JSON value.
#[must_use]
pub fn expiry_from_json(value: &Value) -> Option<u64> {
    value
        .get("claudeAiOauth")
        .and_then(|oauth| oauth.get("expiresAt"))
        .and_then(Value::as_u64)
        .or_else(|| value.get("expiresAt").and_then(Value::as_u64))
        .or_else(|| value.get("expires_at").and_then(Value::as_u64))
}

/// Whether the stored access token is at or past its expiry.
///
/// A missing expiry field is `false` (unknown, left to the CLI/X3 refresh).
///
/// # Errors
///
/// The credential file is missing, unreadable or malformed.
pub fn token_is_expired(settings_home: &Path, now_ms: u64) -> Result<bool, CredentialsError> {
    Ok(read_token_expiry(settings_home)?.is_some_and(|expiry| expiry <= now_ms))
}

/// Whether the stored token is expired or within `skew_ms` of expiring.
///
/// # Errors
///
/// The credential file is missing, unreadable or malformed.
pub fn refresh_needed(
    settings_home: &Path,
    now_ms: u64,
    skew_ms: u64,
) -> Result<bool, CredentialsError> {
    let cutoff = now_ms.saturating_add(skew_ms);
    Ok(read_token_expiry(settings_home)?.is_some_and(|expiry| expiry <= cutoff))
}

/// Force the stored token expiry to `expired_at_ms`. Used by the trial's P7
/// probe ("force expiry") and tests; the rest of the credential file is kept.
/// Editing through a per-friend symlink updates the shared target, not the
/// symlink.
///
/// # Errors
///
/// The credential file is missing, unreadable, malformed or cannot be
/// written.
pub fn force_token_expiry(
    settings_home: &Path,
    expired_at_ms: u64,
) -> Result<ExpiryEdit, CredentialsError> {
    let path = credentials_path(settings_home);
    let text = fs::read_to_string(&path).map_err(|e| io_error(&path, &e))?;
    let mut value: Value = serde_json::from_str(&text)
        .map_err(|e| CredentialsError::Malformed(format!("{}: {e}", path.display())))?;
    let previous_ms = expiry_from_json(&value);
    let object = value
        .as_object_mut()
        .ok_or_else(|| CredentialsError::Malformed("top-level JSON is not an object".to_owned()))?;
    if let Some(oauth) = object
        .get_mut("claudeAiOauth")
        .and_then(Value::as_object_mut)
    {
        oauth.insert("expiresAt".to_owned(), Value::from(expired_at_ms));
    } else if object.contains_key("expiresAt") {
        object.insert("expiresAt".to_owned(), Value::from(expired_at_ms));
    } else if object.contains_key("expires_at") {
        object.insert("expires_at".to_owned(), Value::from(expired_at_ms));
    } else {
        let mut oauth = serde_json::Map::new();
        oauth.insert("expiresAt".to_owned(), Value::from(expired_at_ms));
        object.insert("claudeAiOauth".to_owned(), Value::Object(oauth));
    }
    write_json_following_symlink(&path, &value)?;
    Ok(ExpiryEdit {
        previous_ms,
        new_ms: expired_at_ms,
    })
}

/// Link the shared credential file into a friend's settings home. On Unix the
/// link is a symlink so there is one writer (X3); other platforms copy, as
/// the real run is macOS only.
///
/// # Errors
///
/// The sharing file is not a regular file, a different credential file
/// already sits in the settings home, or linking/copying fails.
pub fn share_credentials(
    settings_home: &Path,
    sign_in_folder: &Path,
) -> Result<ShareOutcome, CredentialsError> {
    let source = sign_in_folder.join(CREDENTIALS_FILE);
    let target = settings_home.join(CREDENTIALS_FILE);
    let source_meta = match fs::symlink_metadata(&source) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if fs::symlink_metadata(&target).is_ok() {
                return Err(CredentialsError::Conflict(format!(
                    "{} exists while the sharing credential {} is missing",
                    target.display(),
                    source.display()
                )));
            }
            return Ok(ShareOutcome::NotPresent);
        }
        Err(e) => return Err(io_error(&source, &e)),
    };
    if !source_meta.file_type().is_file() {
        return Err(CredentialsError::Conflict(format!(
            "sharing credential {} is not a regular file",
            source.display()
        )));
    }
    harden_credential_permissions(&source, &source_meta)?;
    fs::create_dir_all(settings_home).map_err(|e| io_error(settings_home, &e))?;
    link_or_copy(&source, &target)
}

/// Prepare the per-friend credential link before a task run.
///
/// This is the runner's entry point. Unlike [`share_credentials`], it also
/// recovers a previous run that left a regular refreshed credential in the
/// per-friend settings home: when that file is newer than the sharing file it
/// is copied back atomically to the one shared sign-in file, then the
/// per-friend entry is replaced by the link again. A stale regular file is
/// replaced by the link to the sharing file without overwriting it.
///
/// # Errors
///
/// The sharing file is not a regular file, a different link or unexpected
/// file type is present, or linking/copying fails.
pub fn prepare_credentials(
    settings_home: &Path,
    sign_in_folder: &Path,
) -> Result<ShareOutcome, CredentialsError> {
    sync_credentials_impl(settings_home, sign_in_folder, false)
}

/// Sync refreshed credentials back to the sharing sign-in after a task run.
///
/// The boxed agent can replace the per-friend `.credentials.json` symlink
/// with a regular file when it refreshes the token. Left alone, the sharing sign-in
/// file keeps the expired token and the next friend (or next task) can fail
/// its refresh. This copies the refreshed regular file back to the sharing
/// file atomically with private permissions, then restores the per-friend
/// symlink so every friend keeps reading the one shared sign-in.
///
/// # Errors
///
/// The refreshed file is not valid credential JSON, the sharing file is not a
/// regular file, a different link is present, or linking/copying fails.
pub fn sync_credentials_after(
    settings_home: &Path,
    sign_in_folder: &Path,
) -> Result<ShareOutcome, CredentialsError> {
    sync_credentials_impl(settings_home, sign_in_folder, true)
}

fn sync_credentials_impl(
    settings_home: &Path,
    sign_in_folder: &Path,
    always_copy_regular: bool,
) -> Result<ShareOutcome, CredentialsError> {
    let source = sign_in_folder.join(CREDENTIALS_FILE);
    let target = settings_home.join(CREDENTIALS_FILE);
    let source_meta = match fs::symlink_metadata(&source) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if fs::symlink_metadata(&target).is_ok() {
                return Err(CredentialsError::Conflict(format!(
                    "{} exists while the sharing credential {} is missing",
                    target.display(),
                    source.display()
                )));
            }
            return Ok(ShareOutcome::NotPresent);
        }
        Err(e) => return Err(io_error(&source, &e)),
    };
    if !source_meta.file_type().is_file() {
        return Err(CredentialsError::Conflict(format!(
            "sharing credential {} is not a regular file",
            source.display()
        )));
    }
    harden_credential_permissions(&source, &source_meta)?;
    fs::create_dir_all(settings_home).map_err(|e| io_error(settings_home, &e))?;
    match fs::symlink_metadata(&target) {
        Ok(meta) if meta.file_type().is_symlink() => link_or_copy(&source, &target),
        Ok(meta) if meta.is_file() => {
            let target_newer = meta
                .modified()
                .ok()
                .zip(fs::metadata(&source).and_then(|m| m.modified()).ok())
                .is_some_and(|(target, source)| target > source);
            if always_copy_regular || target_newer {
                copy_refreshed_credentials(&source, &target)?;
            }
            fs::remove_file(&target).map_err(|e| io_error(&target, &e))?;
            link_or_copy(&source, &target)
        }
        Ok(_) => Err(CredentialsError::Conflict(format!(
            "{} exists and is not a regular file or the shared link",
            target.display()
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => link_or_copy(&source, &target),
        Err(e) => Err(io_error(&target, &e)),
    }
}

fn copy_refreshed_credentials(source: &Path, target: &Path) -> Result<(), CredentialsError> {
    let bytes = fs::read(target).map_err(|e| io_error(target, &e))?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|e| CredentialsError::Malformed(format!("{}: {e}", target.display())))?;
    if !credential_value_is_usable(&value) {
        return Err(CredentialsError::Malformed(format!(
            "{}: refreshed credential has no usable tokens; keeping the sharing sign-in",
            target.display()
        )));
    }
    write_json_following_symlink(source, &value)
}

fn credential_value_is_usable(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    if object.is_empty() {
        return false;
    }
    if let Some(oauth) = object.get("claudeAiOauth").and_then(Value::as_object) {
        let access = oauth
            .get("accessToken")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let refresh = oauth
            .get("refreshToken")
            .and_then(Value::as_str)
            .unwrap_or_default();
        return !access.is_empty() || !refresh.is_empty();
    }
    let refresh = object
        .get("refreshToken")
        .and_then(Value::as_str)
        .unwrap_or_default();
    !refresh.is_empty() || object.contains_key("expiresAt") || object.contains_key("expires_at")
}

#[cfg(unix)]
fn link_or_copy(source: &Path, target: &Path) -> Result<ShareOutcome, CredentialsError> {
    use std::os::unix::fs::symlink;
    match fs::symlink_metadata(target) {
        Ok(meta) if meta.file_type().is_symlink() => {
            if symlink_points_to(target, source) {
                return Ok(ShareOutcome::AlreadyLinked);
            }
            match fs::read_link(target) {
                Ok(dest) => Err(CredentialsError::Conflict(format!(
                    "{} links to {} rather than {}",
                    target.display(),
                    dest.display(),
                    source.display()
                ))),
                Err(e) => Err(io_error(target, &e)),
            }
        }
        Ok(_) => Err(CredentialsError::Conflict(format!(
            "{} already exists and is not the shared link",
            target.display()
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            symlink(source, target).map_err(|e| io_error(target, &e))?;
            Ok(ShareOutcome::Linked)
        }
        Err(e) => Err(io_error(target, &e)),
    }
}

#[cfg(unix)]
fn symlink_points_to(link: &Path, source: &Path) -> bool {
    // A raw string comparison is not enough on macOS: `/var` and other
    // system paths are symlinks to their `/private/var` canonical forms, and
    // the runner resolves its context folders while an earlier link may keep
    // the unresolved path as its target. Resolve both sides before deciding;
    // a broken link or a genuinely different target still fails closed.
    if fs::read_link(link).is_ok_and(|points| points == source) {
        return true;
    }
    match (fs::canonicalize(link), fs::canonicalize(source)) {
        (Ok(linked), Ok(source)) => linked == source,
        _ => false,
    }
}

#[cfg(not(unix))]
fn link_or_copy(source: &Path, target: &Path) -> Result<ShareOutcome, CredentialsError> {
    let existed = target.exists();
    let same = existed
        && match (fs::read(target), fs::read(source)) {
            (Ok(target_bytes), Ok(source_bytes)) => target_bytes == source_bytes,
            _ => false,
        };
    if !same {
        fs::copy(source, target).map_err(|e| io_error(target, &e))?;
    }
    Ok(if existed && same {
        ShareOutcome::AlreadyLinked
    } else {
        ShareOutcome::Linked
    })
}

fn write_json_following_symlink(path: &Path, value: &Value) -> Result<(), CredentialsError> {
    let target = fs::canonicalize(path).map_err(|e| io_error(path, &e))?;
    let target_meta = fs::metadata(&target).map_err(|e| io_error(&target, &e))?;
    if !target_meta.is_file() {
        return Err(CredentialsError::Malformed(format!(
            "{} is not a regular file",
            target.display()
        )));
    }
    check_credential_owner(&target, &target_meta)?;
    let parent = target
        .parent()
        .ok_or_else(|| CredentialsError::Io(format!("{} has no parent", target.display())))?;
    let mut bytes = serde_json::to_vec_pretty(value)
        .map_err(|e| CredentialsError::Malformed(format!("serialize: {e}")))?;
    bytes.push(b'\n');
    let temp = parent.join(format!(
        ".credentials.tmp.{}.{}",
        std::process::id(),
        now_unix_ms()
    ));
    write_private(&temp, &bytes)?;
    set_private_permissions(&temp)?;
    fs::rename(&temp, &target).map_err(|e| {
        let _ = fs::remove_file(&temp);
        io_error(&target, &e)
    })?;
    set_private_permissions(&target)
}

#[cfg(unix)]
fn harden_credential_permissions(path: &Path, meta: &fs::Metadata) -> Result<(), CredentialsError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    check_credential_owner(path, meta)?;
    let mode = meta.mode();
    if mode & 0o7777 != 0o600 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|e| io_error(path, &e))?;
    }
    Ok(())
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn harden_credential_permissions(
    _path: &Path,
    _meta: &fs::Metadata,
) -> Result<(), CredentialsError> {
    Ok(())
}

#[cfg(unix)]
fn check_credential_owner(path: &Path, meta: &fs::Metadata) -> Result<(), CredentialsError> {
    use std::os::unix::fs::MetadataExt;
    let euid = rustix::process::geteuid().as_raw();
    if meta.uid() != euid {
        return Err(CredentialsError::Permissions(format!(
            "{} is owned by uid {}, not uid {}",
            path.display(),
            meta.uid(),
            euid
        )));
    }
    Ok(())
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn check_credential_owner(_path: &Path, _meta: &fs::Metadata) -> Result<(), CredentialsError> {
    Ok(())
}

#[cfg(unix)]
fn set_private_permissions(path: &Path) -> Result<(), CredentialsError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|e| io_error(path, &e))
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn set_private_permissions(_path: &Path) -> Result<(), CredentialsError> {
    Ok(())
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), CredentialsError> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| io_error(path, &e))?;
    file.write_all(bytes).map_err(|e| io_error(path, &e))
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), CredentialsError> {
    fs::write(path, bytes).map_err(|e| io_error(path, &e))
}

fn io_error(path: &Path, error: &io::Error) -> CredentialsError {
    if error.kind() == io::ErrorKind::NotFound {
        CredentialsError::NotFound(path.display().to_string())
    } else {
        CredentialsError::Io(format!("{}: {error}", path.display()))
    }
}
