//! Pluggable agent provider description for a sharing sign-in folder.
//!
//! A provider names the agent passed to the box launcher, the profile id
//! used in the folder path, the real settings/sign-in paths that must never
//! overlap the sharing root, the marker files that mean signed in (relative
//! to the sharing-only sign-in folder), and the one-time sign-in URL. It must
//! never hand a sign-in value back to Batonly.

use std::fs;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::SignInError;
use crate::folder::{ensure_private_dir, validate_component};

/// What the provider reports about its sharing folder, without any token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProviderState {
    /// No sign-in is present in the sharing folder.
    SignedOut,
    /// A sign-in is present. Only labels and timestamps, never a token.
    SignedIn {
        /// Account label, if the provider gives one.
        account: Option<String>,
        /// Expiry timestamp from the provider, if it has one.
        expires_at_ms: Option<u64>,
    },
}

/// One agent's provider contract.
pub trait SignInProvider: Send + Sync {
    /// The agent name passed to the box launcher.
    fn agent(&self) -> String;

    /// A path-safe profile id, for example `claude-code` or `codex`.
    fn profile_id(&self) -> &str;

    /// Real settings and sign-in paths that the sharing root must not touch.
    fn real_settings_paths(&self) -> Vec<PathBuf>;

    /// Prepares provider-owned folders inside the sharing-only sign-in folder
    /// `signin_folder`. Must not touch anything outside `signin_folder` and
    /// must not write a sign-in value.
    ///
    /// # Errors
    /// Returns [`SignInError`] when preparation fails or a path is unsafe.
    fn prepare(&self, signin_folder: &Path) -> Result<(), SignInError>;

    /// Reports state by looking at the sharing-only sign-in folder. A
    /// configured validator may read the sign-in file to check its shape,
    /// but must never return, log or store a token value.
    ///
    /// # Errors
    /// Returns [`SignInError`] when the folder cannot be inspected. A
    /// missing, empty, invalid or symbolic-link sign-in fails closed to
    /// [`ProviderState::SignedOut`].
    fn probe(&self, signin_folder: &Path) -> Result<ProviderState, SignInError>;

    /// The URL or instruction text for the one-time sign-in started inside
    /// the box.
    fn sign_in_url(&self) -> String;

    /// The marker path relative to the sharing-only sign-in folder. Its
    /// contents are never returned or logged.
    fn marker(&self) -> &Path;
}

/// Maximum sign-in file size the validator reads.
const MAX_CREDENTIAL_BYTES: u64 = 64 * 1024;

type CredentialValidator = Arc<dyn Fn(&Value) -> bool + Send + Sync>;

/// A provider that checks a configured marker file, optionally validating its
/// JSON shape. It never returns or logs a token value. The marker paths and
/// validators are configured by the caller, so no agent profile path is
/// hardcoded here.
#[derive(Clone)]
pub struct FileSignInProvider {
    agent: String,
    profile_id: String,
    real_paths: Vec<PathBuf>,
    marker: PathBuf,
    account: Option<String>,
    sign_in_url: String,
    validator: Option<CredentialValidator>,
}

impl std::fmt::Debug for FileSignInProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileSignInProvider")
            .field("agent", &self.agent)
            .field("profile_id", &self.profile_id)
            .field("real_paths", &self.real_paths)
            .field("marker", &self.marker)
            .field("account", &self.account)
            .field("sign_in_url", &self.sign_in_url)
            .field("validator", &self.validator.is_some())
            .finish()
    }
}

fn validate_agent(agent: &str) -> Result<(), SignInError> {
    if agent.is_empty()
        || agent.len() > 64
        || !agent
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(SignInError::Invalid("agent name is not valid".into()));
    }
    Ok(())
}

impl FileSignInProvider {
    /// Builds a provider for one agent profile.
    ///
    /// `marker` is relative to the sharing home. `profile_id` must be a safe
    /// folder name.
    ///
    /// # Errors
    /// Returns [`SignInError::Invalid`] for an unsafe profile id, agent name,
    /// marker path or empty URL, or for an empty real settings path.
    pub fn new(
        agent: impl Into<String>,
        profile_id: impl Into<String>,
        real_paths: Vec<PathBuf>,
        marker: impl Into<PathBuf>,
        sign_in_url: impl Into<String>,
    ) -> Result<Self, SignInError> {
        let agent = agent.into();
        validate_agent(&agent)?;
        let profile_id = profile_id.into();
        validate_component(&profile_id, "provider profile")?;
        let marker = marker.into();
        validate_relative_marker(&marker)?;
        let sign_in_url = sign_in_url.into();
        if sign_in_url.is_empty() {
            return Err(SignInError::Invalid("sign-in URL is empty".into()));
        }
        if real_paths.iter().any(|p| p.as_os_str().is_empty()) {
            return Err(SignInError::Invalid("a real settings path is empty".into()));
        }
        Ok(Self {
            agent,
            profile_id,
            real_paths,
            marker,
            account: None,
            sign_in_url,
            validator: None,
        })
    }

    /// Checks the parsed marker JSON before reporting signed in. An invalid
    /// or unusable value fails closed to signed out; the value is never
    /// returned, logged or stored.
    #[must_use]
    pub fn with_validator(
        mut self,
        validator: impl Fn(&Value) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.validator = Some(Arc::new(validator));
        self
    }

    /// Sets the account label reported while signed in.
    #[must_use]
    pub fn with_account(mut self, account: impl Into<String>) -> Self {
        self.account = Some(account.into());
        self
    }

    /// The relative marker file checked for signed-in state.
    #[must_use]
    pub fn marker(&self) -> &Path {
        &self.marker
    }
}

impl SignInProvider for FileSignInProvider {
    fn agent(&self) -> String {
        self.agent.clone()
    }

    fn profile_id(&self) -> &str {
        &self.profile_id
    }

    fn real_settings_paths(&self) -> Vec<PathBuf> {
        self.real_paths.clone()
    }

    fn prepare(&self, signin_folder: &Path) -> Result<(), SignInError> {
        ensure_plain_dir(signin_folder)?;
        if let Some(parent) = self.marker.parent() {
            let mut current = signin_folder.to_path_buf();
            for component in parent.components() {
                let Component::Normal(name) = component else {
                    return Err(SignInError::Invalid(
                        "provider marker path is not relative".into(),
                    ));
                };
                current.push(name);
                ensure_private_dir(&current)?;
            }
        }
        Ok(())
    }

    fn probe(&self, signin_folder: &Path) -> Result<ProviderState, SignInError> {
        let mut current = signin_folder.to_path_buf();
        let parent = self.marker.parent().unwrap_or_else(|| Path::new(""));
        for component in parent.components() {
            let Component::Normal(name) = component else {
                return Err(SignInError::Invalid(
                    "provider marker path is not relative".into(),
                ));
            };
            current.push(name);
            match fs::symlink_metadata(&current) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() || !meta.is_dir() {
                        return Ok(ProviderState::SignedOut);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(ProviderState::SignedOut);
                }
                Err(e) => return Err(e.into()),
            }
        }
        let marker = signin_folder.join(&self.marker);
        match fs::symlink_metadata(&marker) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Ok(ProviderState::SignedOut);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ProviderState::SignedOut);
            }
            Err(e) => return Err(e.into()),
        }
        if let Some(validator) = &self.validator {
            let Ok(bytes) = read_credential_bytes(&marker) else {
                return Ok(ProviderState::SignedOut);
            };
            let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
                return Ok(ProviderState::SignedOut);
            };
            if !validator(&value) {
                return Ok(ProviderState::SignedOut);
            }
        }
        Ok(ProviderState::SignedIn {
            account: self.account.clone(),
            expires_at_ms: None,
        })
    }

    fn sign_in_url(&self) -> String {
        self.sign_in_url.clone()
    }

    fn marker(&self) -> &Path {
        &self.marker
    }
}

fn read_credential_bytes(path: &Path) -> std::io::Result<Vec<u8>> {
    let file = crate::fs_util::open_private_read(path)?;
    let len = file.metadata()?.len();
    if len > MAX_CREDENTIAL_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "credential file is larger than the allowed limit",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_CREDENTIAL_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_CREDENTIAL_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "credential file is larger than the allowed limit",
        ));
    }
    Ok(bytes)
}

fn ensure_plain_dir(path: &Path) -> Result<(), SignInError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(SignInError::Invalid(
                    "sign-in home is not a plain directory".into(),
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn validate_relative_marker(marker: &Path) -> Result<(), SignInError> {
    let mut saw_normal = false;
    for component in marker.components() {
        match component {
            Component::Normal(_) => saw_normal = true,
            Component::CurDir => {}
            _ => {
                return Err(SignInError::Invalid(
                    "provider marker path must stay inside the sharing home".into(),
                ));
            }
        }
    }
    if !saw_normal {
        return Err(SignInError::Invalid("provider marker path is empty".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_must_be_relative_and_inside_home() {
        assert!(validate_relative_marker(Path::new("auth.json")).is_ok());
        assert!(validate_relative_marker(Path::new(".config/auth.json")).is_ok());
        assert!(validate_relative_marker(Path::new("/abs/auth.json")).is_err());
        assert!(validate_relative_marker(Path::new("../auth.json")).is_err());
        assert!(validate_relative_marker(Path::new(".")).is_err());
    }

    #[test]
    fn agent_names_are_safe() {
        assert!(validate_agent("claude-code").is_ok());
        assert!(validate_agent("codex").is_ok());
        assert!(validate_agent("").is_err());
        assert!(validate_agent("with space").is_err());
    }
}
