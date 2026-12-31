//! The subscription acceptance record (G21 #1223; updated 31 Dec 2026): when
//! the shared agent's model can use a personal-subscription sign-in, setup
//! shows the warning and its tick box. This is a self-attestation, not
//! enforcement, and it never blocks the use case.
//!
//! One small command, `share_own_devices`: with `providers` it writes the
//! record, without it it reads it. The record is a plain file in the
//! connector's data folder (`own-devices.json`): the providers the check
//! named (as codes; empty when the sign-in cannot be seen), the time, the
//! warning wording version, and the agent's and the app's version. It holds
//! no secret and is not a boundary (the connector does not read it). `Stop
//! sharing` (`connector_remove`) deletes it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::billing::IpcError;

const FILE: &str = "own-devices.json";
/// The wording version written with a tick; bump it whenever the warning or tick
/// words change, so the updated words are asked again (the app checks the same
/// string in `lib/ownDevices.ts`).
pub(crate) const WARNING_VERSION: &str = "own-use-1";
/// Most providers one confirmation names, and the longest one's code.
const PROVIDERS_MAX: usize = 8;
const PROVIDER_MAX: usize = 40;
const VERSION_MAX: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Record {
    /// Sorted codes such as `openai_codex`, `anthropic_claude`; empty when the
    /// check named none (an unseen sign-in or none seen), which does not claim
    /// there is no sign-in.
    pub providers: Vec<String>,
    /// Seconds since 1970.
    pub confirmed_at: u64,
    pub agent_version: Option<String>,
    pub app_version: String,
    /// The warning wording version the tick was for; `None` in an older record.
    #[serde(default)]
    pub warning_version: Option<String>,
}

fn code_ok(s: &str, max: usize, extra: &[char]) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || extra.contains(&c))
}

fn file(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

/// The record in `dir`, or none (also when it can't be read or is not ours).
pub(crate) fn read(dir: &Path) -> Option<Record> {
    let bytes = std::fs::read(file(dir)).ok()?;
    let r: Record = serde_json::from_slice(&bytes).ok()?;
    let ok = r.providers.len() <= PROVIDERS_MAX
        && r.providers.iter().all(|p| code_ok(p, PROVIDER_MAX, &[]))
        && r.warning_version
            .as_deref()
            .is_none_or(|v| code_ok(v, VERSION_MAX, &['-', '.']));
    ok.then_some(r)
}

/// Write the confirmation for `providers` (checked, sorted, no repeats).
pub(crate) fn write(
    dir: &Path,
    providers: &[String],
    agent_version: Option<&str>,
    now: u64,
) -> Result<Record, IpcError> {
    let mut p: Vec<String> = providers.to_vec();
    p.sort();
    p.dedup();
    if p.len() > PROVIDERS_MAX || !p.iter().all(|x| code_ok(x, PROVIDER_MAX, &[])) {
        return Err(IpcError::new("bad_request"));
    }
    let agent_version = match agent_version {
        None => None,
        Some(v) if code_ok(v, VERSION_MAX, &['.', '+', '-']) => Some(v.to_owned()),
        Some(_) => return Err(IpcError::new("bad_request")),
    };
    let record = Record {
        providers: p,
        confirmed_at: now,
        agent_version,
        app_version: env!("CARGO_PKG_VERSION").to_owned(),
        warning_version: Some(WARNING_VERSION.to_owned()),
    };
    let tmp = dir.join(format!("{FILE}.tmp"));
    let body = serde_json::to_vec(&record).map_err(|_| IpcError::new("command_failed"))?;
    std::fs::write(&tmp, body)
        .and_then(|()| std::fs::rename(&tmp, file(dir)))
        .map_err(|_| IpcError::new("own_devices_unwritable"))?;
    Ok(record)
}

/// Delete the record (`Stop sharing`). Nothing there is not a failure.
pub(crate) fn clear(dir: &Path) {
    let _ = std::fs::remove_file(file(dir));
}

pub(crate) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn view(r: &Record) -> Value {
    json!({
        "providers": r.providers,
        "confirmed_at": r.confirmed_at,
        "agent_version": r.agent_version,
        "app_version": r.app_version,
        "warning_version": r.warning_version,
    })
}

/// Read or write the subscription acceptance record. With `providers`: the
/// person has ticked the box; the record is written and returned. Without:
/// the record, or `null`. `no_connector` when none is set up here (nothing to
/// attach it to). No gate: it starts nothing and holds no secret.
#[tauri::command]
pub async fn share_own_devices(
    providers: Option<Vec<String>>,
    agent_version: Option<String>,
) -> Result<Value, IpcError> {
    let dir = match crate::approvals::connector_dir() {
        Ok(f) if f.set_up => f.dir,
        _ => return Err(IpcError::new("no_connector")),
    };
    match providers {
        Some(p) => write(&dir, &p, agent_version.as_deref(), now()).map(|r| view(&r)),
        None => Ok(read(&dir).map_or(Value::Null, |r| view(&r))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn the_record_round_trips() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(read(d.path()), None);
        let w = write(d.path(), &s(&["openai_codex"]), Some("2026.4.2"), 1_000).unwrap();
        assert_eq!(read(d.path()), Some(w.clone()));
        assert_eq!(w.providers, s(&["openai_codex"]));
        assert_eq!(w.confirmed_at, 1_000);
        assert_eq!(w.agent_version.as_deref(), Some("2026.4.2"));
        assert_eq!(w.app_version, env!("CARGO_PKG_VERSION"));
        assert_eq!(w.warning_version.as_deref(), Some(WARNING_VERSION));
    }

    #[test]
    fn providers_are_sorted_and_not_repeated() {
        let d = tempfile::tempdir().unwrap();
        let w = write(d.path(), &s(&["b_two", "a_one", "b_two"]), None, 1).unwrap();
        assert_eq!(w.providers, s(&["a_one", "b_two"]));
    }

    #[test]
    fn what_is_not_a_plain_code_is_refused_and_nothing_is_written() {
        let d = tempfile::tempdir().unwrap();
        for bad in [
            s(&[""]),
            s(&["a b"]),
            s(&["../x"]),
            s(&["/Users/me"]),
            s(&["é"]),
        ] {
            assert!(write(d.path(), &bad, None, 1).is_err(), "{bad:?}");
        }
        assert!(write(d.path(), &s(&["ok"]), Some("1 2"), 1).is_err());
        assert!(write(d.path(), &s(&["ok"]), Some("/Users/me"), 1).is_err());
        assert!(!d.path().join(FILE).exists());
        assert!(!d.path().join("own-devices.json.tmp").exists());
    }

    #[test]
    fn an_unseen_sign_in_writes_an_empty_provider_list() {
        let d = tempfile::tempdir().unwrap();
        let w = write(d.path(), &[], None, 1).unwrap();
        assert!(w.providers.is_empty());
        assert_eq!(w.warning_version.as_deref(), Some(WARNING_VERSION));
        assert_eq!(read(d.path()), Some(w));
    }

    #[test]
    fn an_older_record_without_the_wording_version_still_reads() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join(FILE),
            br#"{"providers":["openai_codex"],"confirmed_at":1,"agent_version":null,"app_version":"1"}"#,
        )
        .unwrap();
        let r = read(d.path()).unwrap();
        assert_eq!(r.providers, s(&["openai_codex"]));
        assert_eq!(r.warning_version, None);
    }

    #[test]
    fn a_file_that_is_not_ours_reads_as_none() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join(FILE), b"not json").unwrap();
        assert_eq!(read(d.path()), None);
        std::fs::write(
            d.path().join(FILE),
            br#"{"providers":["a b"],"confirmed_at":1,"agent_version":null,"app_version":"1"}"#,
        )
        .unwrap();
        assert_eq!(read(d.path()), None);
    }

    #[test]
    fn stop_sharing_removes_it() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), &s(&["openai_codex"]), None, 1).unwrap();
        clear(d.path());
        assert_eq!(read(d.path()), None);
        clear(d.path()); // nothing there: no failure
    }

    #[test]
    fn the_connector_removal_clears_it() {
        let src = include_str!("connector_service.rs");
        let body = src.split("pub(crate) async fn remove<R>(").nth(1).unwrap();
        let body = &body[..body.find("\n}\n").unwrap()];
        assert!(body.contains("own_devices::clear("));
    }

    /// No command takes a path or the time; the record has no secret.
    #[test]
    fn the_command_takes_only_providers_and_a_version() {
        let src = include_str!("own_devices.rs");
        let sig = src.split("pub async fn share_own_devices(").nth(1).unwrap();
        let sig = &sig[..sig.find(") ->").unwrap()];
        assert_eq!(sig.matches(':').count(), 2, "{sig}");
    }
}
