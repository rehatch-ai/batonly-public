//! Force expiry in the sharing Codex sign-in file for the token refresh check.
//!
//! Codex keeps `auth.json` in its `CODEX_HOME`, with an OAuth access token in
//! `tokens.access_token` (a three-part JWT whose payload carries `exp`) and a
//! top-level `last_refresh`. This helper edits the stored expiry only; it
//! never prints or returns a token value.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::fsutil::atomic_write_0600;

/// The old timestamp written to `last_refresh` when forcing a refresh.
pub const STALE_LAST_REFRESH: &str = "2000-01-01T00:00:00Z";

/// Which stored expiry field(s) to move into the past.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExpiryStrategy {
    /// Tamper the JWT `exp` when the token is a JWT, and `last_refresh` as
    /// well; when there is no JWT, tamper `last_refresh` only.
    #[default]
    Auto,
    /// Tamper `last_refresh` only.
    LastRefresh,
    /// Tamper the JWT `exp` only.
    JwtExp,
    /// Tamper both `last_refresh` and the JWT `exp`.
    Both,
}

/// What [`expire_codex_token_at`] changed, with no token values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpiryReport {
    /// The credential file edited in the sharing sign-in folder.
    pub credential_path: PathBuf,
    /// The requested strategy.
    pub strategy: ExpiryStrategy,
    /// The field names changed.
    pub fields: Vec<String>,
    /// `last_refresh` before the edit.
    pub old_last_refresh: Option<String>,
    /// `last_refresh` after the edit.
    pub new_last_refresh: Option<String>,
    /// JWT `exp` before the edit.
    pub old_exp: Option<i64>,
    /// JWT `exp` after the edit.
    pub new_exp: Option<i64>,
    /// Whether the JWT payload was edited.
    pub jwt_exp_tampered: bool,
}

/// Error from the token-expiry helper.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TokenExpiryError {
    /// The sharing credential file does not exist.
    #[error("sign-in credential missing: {0}")]
    Missing(PathBuf),
    /// The file could not be read or written.
    #[error("credential file failed: {0}")]
    Io(String),
    /// The file was not the expected JSON object.
    #[error("sign-in credential JSON is not usable: {0}")]
    Invalid(String),
    /// The explicit JWT strategy needed a decodable three-part JWT.
    #[error("Codex access token has no decodable JWT expiry: {0}")]
    InvalidJwt(String),
}

/// Whether a Codex `auth.json` value holds a usable sign-in: `tokens` with a
/// non-empty `access_token` and a non-empty `refresh_token`. Only the field
/// shapes are checked; no token value is returned or logged.
///
/// # Errors
///
/// Returns [`TokenExpiryError::Invalid`] when the value is not the expected
/// auth JSON shape or either token is missing or empty.
pub fn validate_codex_auth_value(value: &serde_json::Value) -> Result<(), TokenExpiryError> {
    let object = value
        .as_object()
        .ok_or_else(|| TokenExpiryError::Invalid("top level is not an object".to_owned()))?;
    let tokens = object
        .get("tokens")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| TokenExpiryError::Invalid("auth JSON has no tokens object".to_owned()))?;
    let non_empty = |key: &str| {
        tokens
            .get(key)
            .and_then(serde_json::Value::as_str)
            .is_some_and(|token| !token.trim().is_empty())
    };
    if !non_empty("access_token") || !non_empty("refresh_token") {
        return Err(TokenExpiryError::Invalid(
            "auth JSON has missing or empty tokens".to_owned(),
        ));
    }
    Ok(())
}

/// Whether a Codex `auth.json` value holds usable tokens. Never reads,
/// returns or logs the token values.
#[must_use]
pub fn codex_auth_value_is_usable(value: &serde_json::Value) -> bool {
    validate_codex_auth_value(value).is_ok()
}

/// The Codex credential file in a sharing sign-in folder.
///
/// The sharing folder uses the trial's `signin/codex/auth.json` layout. If
/// that file is absent but `<sign-in folder>/auth.json` exists, that one is
/// used, so a flat sharing folder also works.
#[must_use]
pub fn codex_credential_path(sign_in_folder: &Path) -> PathBuf {
    let nested = sign_in_folder.join("codex").join("auth.json");
    if nested.exists() {
        return nested;
    }
    let flat = sign_in_folder.join("auth.json");
    if flat.exists() {
        return flat;
    }
    nested
}

/// Force expiry using the current clock.
///
/// # Errors
///
/// The credential file is missing, unreadable, not the expected JSON object,
/// or the explicit JWT strategy could not decode one.
pub fn expire_codex_token(
    sign_in_folder: &Path,
    strategy: ExpiryStrategy,
) -> Result<ExpiryReport, TokenExpiryError> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| TokenExpiryError::Io(e.to_string()))?
        .as_secs()
        .try_into()
        .map_err(|_| TokenExpiryError::Io("clock is out of range".to_owned()))?;
    expire_codex_token_at(sign_in_folder, now, strategy)
}

/// Force expiry with an explicit current time in Unix seconds.
///
/// # Errors
///
/// The credential file is missing, unreadable, not the expected JSON object,
/// or the explicit JWT strategy could not decode one.
#[allow(clippy::too_many_lines)]
pub fn expire_codex_token_at(
    sign_in_folder: &Path,
    now_unix: i64,
    strategy: ExpiryStrategy,
) -> Result<ExpiryReport, TokenExpiryError> {
    let path = codex_credential_path(sign_in_folder);
    match crate::fsutil::harden_credential_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(TokenExpiryError::Missing(path));
        }
        Err(e) => return Err(TokenExpiryError::Io(format!("{}: {e}", path.display()))),
    }
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(TokenExpiryError::Missing(path));
        }
        Err(e) => return Err(TokenExpiryError::Io(format!("{}: {e}", path.display()))),
    };
    let mut data: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| TokenExpiryError::Invalid(format!("JSON: {e}")))?;
    let object = data
        .as_object_mut()
        .ok_or_else(|| TokenExpiryError::Invalid("top level is not an object".to_owned()))?;

    let old_last_refresh = object
        .get("last_refresh")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let tokens = object.get("tokens");
    let access_token = tokens
        .and_then(serde_json::Value::as_object)
        .and_then(|t| t.get("access_token"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let use_jwt = matches!(strategy, ExpiryStrategy::JwtExp | ExpiryStrategy::Both)
        || (strategy == ExpiryStrategy::Auto && access_token.is_some());
    let edit_last_refresh = !matches!(strategy, ExpiryStrategy::JwtExp);

    let mut fields = Vec::new();
    let mut old_exp = None;
    let mut new_exp = None;
    let mut jwt_exp_tampered = false;

    if edit_last_refresh {
        object.insert(
            "last_refresh".to_owned(),
            serde_json::Value::String(STALE_LAST_REFRESH.to_owned()),
        );
        fields.push("last_refresh".to_owned());
    }

    if use_jwt {
        match access_token.as_deref() {
            None => {
                if matches!(strategy, ExpiryStrategy::JwtExp | ExpiryStrategy::Both) {
                    return Err(TokenExpiryError::InvalidJwt(
                        "auth JSON has no tokens.access_token JWT".to_owned(),
                    ));
                }
            }
            Some(token) => match rewrite_jwt_exp(token, now_unix) {
                Ok((rewritten, before, after)) => {
                    let tokens_object = object
                        .get_mut("tokens")
                        .and_then(serde_json::Value::as_object_mut)
                        .ok_or_else(|| {
                            TokenExpiryError::Invalid("auth JSON has no tokens object".to_owned())
                        })?;
                    tokens_object.insert(
                        "access_token".to_owned(),
                        serde_json::Value::String(rewritten),
                    );
                    old_exp = Some(before);
                    new_exp = Some(after);
                    jwt_exp_tampered = true;
                    fields.push("tokens.access_token.exp".to_owned());
                }
                Err(reason) => {
                    if matches!(strategy, ExpiryStrategy::JwtExp | ExpiryStrategy::Both) {
                        return Err(TokenExpiryError::InvalidJwt(reason));
                    }
                    // Auto with a non-JWT token falls back to last_refresh.
                }
            },
        }
    }

    if fields.is_empty() {
        return Err(TokenExpiryError::Invalid(
            "no expiry field could be edited".to_owned(),
        ));
    }

    let mut out = serde_json::to_vec(&data)
        .map_err(|e| TokenExpiryError::Io(format!("serializing auth JSON: {e}")))?;
    out.push(b'\n');
    atomic_write_0600(&path, &out)
        .map_err(|e| TokenExpiryError::Io(format!("{}: {e}", path.display())))?;

    let new_last_refresh = data
        .get("last_refresh")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    Ok(ExpiryReport {
        credential_path: path,
        strategy,
        fields,
        old_last_refresh,
        new_last_refresh,
        old_exp,
        new_exp,
        jwt_exp_tampered,
    })
}

fn rewrite_jwt_exp(token: &str, now_unix: i64) -> Result<(String, i64, i64), String> {
    let mut parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err("access_token is not a 3-part JWT".to_owned());
    }
    let payload_b64 = parts[1].trim_end_matches('=');
    let payload_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|e| format!("cannot decode JWT payload: {e}"))?;
    let mut payload: serde_json::Value =
        serde_json::from_slice(&payload_bytes).map_err(|e| format!("JWT payload JSON: {e}"))?;
    let object = payload
        .as_object_mut()
        .ok_or_else(|| "JWT payload is not an object".to_owned())?;
    let old_exp = object.get("exp").and_then(serde_json::Value::as_i64);
    let new_exp = now_unix.saturating_sub(3600);
    object.insert("exp".to_owned(), serde_json::Value::from(new_exp));
    let encoded =
        serde_json::to_vec(&payload).map_err(|e| format!("JWT payload serialization: {e}"))?;
    let middle = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(encoded);
    let before = old_exp.unwrap_or(-1);
    let rewritten = format!("{}.{}.{}", parts[0], middle, parts[2]);
    parts.clear();
    Ok((rewritten, before, new_exp))
}
