//! Small Batonly-owned metadata and lease records.
//!
//! Nothing here holds a sign-in value: only flags, timestamps, an account
//! label and the waiting URL.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::SignInError;
use crate::fs_util;

const MAX_RECORD_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct StoredState {
    pub version: u8,
    pub signed_in: bool,
    pub account: Option<String>,
    pub expires_at_ms: Option<u64>,
    pub waiting_url: Option<String>,
    pub last_refresh_at_ms: Option<u64>,
    pub last_refresh_failed: bool,
}

impl Default for StoredState {
    fn default() -> Self {
        Self {
            version: 1,
            signed_in: false,
            account: None,
            expires_at_ms: None,
            waiting_url: None,
            last_refresh_at_ms: None,
            last_refresh_failed: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct LeaseInfo {
    pub holder: String,
    pub purpose: String,
    pub acquired_at_ms: u64,
    pub expires_at_ms: u64,
}

pub(crate) fn read_state(control: &Path) -> Result<StoredState, SignInError> {
    let path = control.join("state.json");
    match fs_util::read_private_to_string(&path, MAX_RECORD_BYTES) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|_| SignInError::Invalid("sign-in state record is corrupt".into())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(StoredState::default()),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn write_state(control: &Path, state: &StoredState) -> Result<(), SignInError> {
    let bytes = serde_json::to_vec(state)
        .map_err(|_| SignInError::Invalid("sign-in state could not be encoded".into()))?;
    fs_util::write_atomic_private(&control.join("state.json"), &bytes)?;
    Ok(())
}

pub(crate) fn read_lease(control: &Path) -> Result<Option<LeaseInfo>, SignInError> {
    let path = control.join("refresh.lease");
    let text = match fs_util::read_private_to_string(&path, MAX_RECORD_BYTES) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|_| SignInError::Invalid("sign-in lease record is corrupt".into()))
}

pub(crate) fn write_lease(control: &Path, lease: &LeaseInfo) -> Result<(), SignInError> {
    let bytes = serde_json::to_vec(lease)
        .map_err(|_| SignInError::Invalid("sign-in lease could not be encoded".into()))?;
    fs_util::write_atomic_private(&control.join("refresh.lease"), &bytes)?;
    Ok(())
}

pub(crate) fn remove_lease_if_holder(control: &Path, holder: &str) {
    if read_lease(control)
        .ok()
        .flatten()
        .is_some_and(|lease| lease.holder == holder)
    {
        let _ = fs_util::remove_file_if_exists(&control.join("refresh.lease"));
    }
}

pub(crate) fn cleanup_temp_files(control: &Path) -> Result<(), SignInError> {
    let entries = match fs::read_dir(control) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(".tmp-") {
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(())
}
