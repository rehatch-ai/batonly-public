//! The beta terms the person accepts on first run (legal decision D4).
//!
//! The acceptance is a version and a time, kept in the app's settings file
//! on this computer (`settings.rs`) and sent nowhere. Until the current
//! version is accepted the backend does not start (no relay connection, no
//! pairing, no sending), and the commands that reach the network by
//! themselves refuse. A new [`VERSION`] asks again.

use serde::{Deserialize, Deserializer, Serialize};
use tauri::{AppHandle, Manager, Runtime};

use crate::billing::IpcError;
use crate::settings::Settings;

/// The version of the beta terms the first-run screen asks about. Bump it
/// when the terms change: everyone is asked again. The window gets it from
/// [`terms_status`], not from a copy of its own.
pub const VERSION: &str = "2027-01-01";

/// The first day (UTC, `YYYY-MM-DD`) [`VERSION`] applies (C78, #1667): the
/// day the Beta Terms change takes effect. Before it, an owner who
/// accepted [`PREVIOUS_VERSION`] still stands and nothing is refused; from
/// it, the app asks. Set it with [`VERSION`]; the terminal's copy
/// (`batonly_connector::terms::EFFECTIVE_FROM`) must be the same, and a
/// test holds them equal.
pub const EFFECTIVE_FROM: &str = "2027-01-01";

/// The version that stands before [`EFFECTIVE_FROM`].
pub const PREVIOUS_VERSION: &str = "2026-12-15";

/// What was accepted, and when (seconds since 1970).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Acceptance {
    pub version: String,
    pub accepted_at: u64,
}

/// Reads the saved acceptance; anything that is not a version and a time
/// is no acceptance, and the other settings still read.
///
/// # Errors
///
/// Never: a bad value is `None`.
pub fn lenient<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Acceptance>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(value).ok())
}

/// Whether `settings` hold an acceptance that stands now: the current
/// version, or [`PREVIOUS_VERSION`] before [`EFFECTIVE_FROM`].
#[must_use]
pub fn accepted(settings: &Settings) -> bool {
    accepted_at(settings, now())
}

/// [`accepted`] at `at` (seconds since 1970, UTC day).
#[must_use]
pub fn accepted_at(settings: &Settings, at: u64) -> bool {
    settings.terms.as_ref().is_some_and(|a| {
        a.version == VERSION
            || (a.version == PREVIOUS_VERSION
                && batonly_connector::terms::day_of(at).as_str() < EFFECTIVE_FROM)
    })
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Records the acceptance of `version` in memory: refused unless it is the
/// current version (the window can't accept some other text).
///
/// # Errors
///
/// `terms_version_mismatch`.
pub fn record(settings: &mut Settings, version: &str) -> Result<(), IpcError> {
    if version != VERSION {
        return Err(IpcError::new("terms_version_mismatch").with("version", VERSION));
    }
    settings.terms = Some(Acceptance {
        version: VERSION.to_owned(),
        accepted_at: now(),
    });
    Ok(())
}

/// Whether the app may use the network or start the backend. Read from the
/// settings in memory.
#[must_use]
pub fn are_accepted<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.try_state::<crate::background::Background>()
        .is_some_and(|bg| accepted(&bg.settings.get()))
}

/// The refusal a gated command gives.
///
/// # Errors
///
/// `terms_not_accepted`.
pub fn require<R: Runtime>(app: &AppHandle<R>) -> Result<(), IpcError> {
    if are_accepted(app) {
        Ok(())
    } else {
        Err(IpcError::new("terms_not_accepted"))
    }
}

/// What the first-run screen needs: the version to ask about and whether
/// it was accepted.
#[derive(Serialize)]
pub struct TermsStatus {
    pub version: &'static str,
    pub accepted: bool,
}

/// Whether the current beta terms were accepted on this computer.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn terms_status(app: AppHandle) -> TermsStatus {
    TermsStatus {
        version: VERSION,
        accepted: are_accepted(&app),
    }
}

/// Saves the acceptance of `version`, and only when that worked does the
/// app count as accepted (in memory too): the gate stays shut while the
/// file is written and if it can't be.
///
/// # Errors
///
/// `terms_version_mismatch`, or `terms_not_saved`.
pub fn accept(store: &crate::settings::Store, version: &str) -> Result<(), IpcError> {
    accept_during(store, version, || {})
}

/// [`accept`], running `during` after the record is made and before it is
/// written.
fn accept_during(
    store: &crate::settings::Store,
    version: &str,
    during: impl FnOnce(),
) -> Result<(), IpcError> {
    let mut probe = store.get();
    record(&mut probe, version)?;
    let recorded = probe.terms;
    store
        .commit_during(|s| s.terms.clone_from(&recorded), during)
        .map_err(|e| IpcError::new("terms_not_saved").with("message", e))
}

/// Save the acceptance of `version` (the tick box and Continue), then
/// restart the app so the backend starts. Nothing is sent anywhere. The
/// tick box is enforced in the window; this takes only the version.
#[tauri::command]
pub async fn accept_terms(app: AppHandle, version: String) -> Result<(), IpcError> {
    let saved = tauri::async_runtime::spawn_blocking({
        let app = app.clone();
        move || {
            accept(
                &app.state::<crate::background::Background>().settings,
                &version,
            )
        }
    })
    .await
    .map_err(|e| IpcError::new("terms_not_saved").with("message", e.to_string()))?;
    saved?;
    let dir = app
        .state::<crate::background::Background>()
        .settings
        .dir()
        .to_path_buf();
    crate::open_arg::restart(&app, &dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Store;

    fn with_file(text: &str) -> (tempfile::TempDir, Settings) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(crate::settings::FILE), text).unwrap();
        let s = Store::open(dir.path()).get();
        (dir, s)
    }

    #[test]
    fn no_record_is_not_accepted() {
        assert!(!accepted(&Settings::default()));
        let (_d, s) = with_file("{}");
        assert!(!accepted(&s));
    }

    #[test]
    fn the_current_version_is_accepted_and_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path());
        let mut result = Ok(());
        store.change(|s| result = record(s, VERSION));
        result.unwrap();
        store.persist().unwrap();
        let again = Store::open(dir.path()).get();
        assert!(accepted(&again));
        let a = again.terms.unwrap();
        assert_eq!(a.version, "2027-01-01");
        assert!(a.accepted_at > 1_700_000_000);
    }

    /// C78 (#1667), with a set clock: the day before, the day itself, and an
    /// owner who accepted the new version early. The terminal reads the
    /// same file the same way.
    #[test]
    fn the_new_version_applies_from_its_day() {
        // 2027-01-01 00:00:00 UTC, and the second before.
        let (apply, before) = (1_798_761_600_u64, 1_798_761_599_u64);
        assert_eq!(
            batonly_connector::terms::day_of(apply),
            EFFECTIVE_FROM,
            "the test clock is the effective day"
        );
        let with = |v: &str| Settings {
            terms: Some(Acceptance {
                version: v.to_owned(),
                accepted_at: 1,
            }),
            ..Settings::default()
        };
        let previous = with(PREVIOUS_VERSION);
        assert!(accepted_at(&previous, before), "the day before it stands");
        assert!(!accepted_at(&previous, apply), "the day itself it asks");
        let early = with(VERSION);
        assert!(accepted_at(&early, before) && accepted_at(&early, apply));
        for old in ["2026-12-08", "2026-11-24", "2026-01-01", ""] {
            assert!(!accepted_at(&with(old), before), "{old}");
        }
        assert!(!accepted_at(&Settings::default(), before));
    }

    #[test]
    fn another_version_asks_again() {
        // The second is what was accepted before the tick box was reworded.
        for old in ["2026-12-08", "2026-01-01", "2026-11-24"] {
            let (_d, s) = with_file(&format!(
                r#"{{"terms":{{"version":"{old}","accepted_at":1}}}}"#
            ));
            assert!(!accepted(&s), "{old}");
        }
    }

    #[test]
    fn hostile_stored_values_are_ignored_and_other_settings_kept() {
        for bad in [
            r"true",
            r#""2026-12-15""#,
            r#"{"version":"2026-12-15"}"#,
            r#"{"version":true,"accepted_at":1}"#,
            r#"{"version":"2026-12-15","accepted_at":-5}"#,
            r#"{"version":"2026-12-15","accepted_at":"x"}"#,
            r#"[["2026-12-15",1]]"#,
            "null",
            r#"{"version":"2026-12-15 ","accepted_at":1}"#,
            r#"{"version":"2026-11-25","accepted_at":1}"#,
        ] {
            let (_d, s) = with_file(&format!(r#"{{"keep_running":false,"terms":{bad}}}"#));
            assert!(!accepted(&s), "{bad}");
            assert!(!s.keep_running, "{bad}: the other settings still read");
        }
    }

    #[test]
    fn only_the_current_version_can_be_recorded() {
        for v in [
            "",
            "2026-11-24",
            "2026-12-08",
            "2026-12-15",
            "2027-01-01 ",
            "2099-01-01",
        ] {
            let mut s = Settings::default();
            let e = record(&mut s, v).unwrap_err();
            assert_eq!(
                serde_json::to_value(e).unwrap()["code"],
                "terms_version_mismatch"
            );
            assert!(s.terms.is_none());
        }
    }

    /// The gate the commands use: closed with nothing managed and with no
    /// record, a stale record or a hostile file; open only for the current
    /// version.
    #[test]
    fn the_gate_refuses_until_the_current_version_is_accepted() {
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        let code =
            |r: Result<(), IpcError>| serde_json::to_value(r.unwrap_err()).unwrap()["code"].clone();
        assert_eq!(code(require(&handle)), "terms_not_accepted");
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(crate::settings::FILE),
            r#"{"terms":{"version":"1999-01-01","accepted_at":1}}"#,
        )
        .unwrap();
        handle.manage(crate::background::Background::new(Store::open(dir.path())));
        assert_eq!(code(require(&handle)), "terms_not_accepted");
        assert!(!are_accepted(&handle));
        // The update and billing commands share it.
        assert!(crate::gated(&handle).is_err());
        let bg = handle.state::<crate::background::Background>();
        let mut recorded = Ok(());
        bg.settings.change(|s| recorded = record(s, VERSION));
        recorded.unwrap();
        assert!(require(&handle).is_ok());
        assert!(are_accepted(&handle));
    }

    /// A save that fails leaves nothing accepted, in memory too: the gate
    /// stays shut for the rest of the run.
    #[test]
    fn a_failed_save_is_rolled_back() {
        let dir = tempfile::tempdir().unwrap();
        // A file where the data directory should be: the save can't work.
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, b"x").unwrap();
        let store = Store::open(&blocked);
        let e = accept(&store, VERSION).unwrap_err();
        assert_eq!(serde_json::to_value(e).unwrap()["code"], "terms_not_saved");
        assert!(!accepted(&store.get()));
        assert!(store.get().terms.is_none());
        // An earlier acceptance of another version is put back as it was.
        store.change(|s| {
            s.terms = Some(Acceptance {
                version: "2026-01-01".into(),
                accepted_at: 5,
            });
        });
        assert!(accept(&store, VERSION).is_err());
        assert_eq!(store.get().terms.unwrap().accepted_at, 5);
    }

    /// While the record is being written, and when that fails, a gated
    /// command is still refused.
    #[test]
    fn a_gated_command_is_refused_during_a_failing_save() {
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        let dir = tempfile::tempdir().unwrap();
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, b"x").unwrap();
        handle.manage(crate::background::Background::new(Store::open(&blocked)));
        let bg = handle.state::<crate::background::Background>();
        let mut refused_during = false;
        let r = accept_during(&bg.settings, VERSION, || {
            refused_during = require(&handle).is_err() && crate::gated(&handle).is_err();
        });
        assert!(r.is_err());
        assert!(refused_during, "the gate opened before the save worked");
        assert!(require(&handle).is_err());
    }

    #[test]
    fn a_good_save_through_accept_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path());
        accept(&store, VERSION).unwrap();
        assert!(accepted(&Store::open(dir.path()).get()));
        let e = accept(&store, "2026-11-23").unwrap_err();
        assert_eq!(
            serde_json::to_value(e).unwrap()["code"],
            "terms_version_mismatch"
        );
    }

    #[test]
    fn the_version_is_the_decided_one() {
        assert_eq!(VERSION, "2027-01-01");
    }

    /// C79: the terminal asks about the same version.
    #[test]
    fn the_terminal_has_the_same_version() {
        assert_eq!(VERSION, batonly_connector::terms::VERSION);
        assert_eq!(EFFECTIVE_FROM, batonly_connector::terms::EFFECTIVE_FROM);
        assert_eq!(PREVIOUS_VERSION, batonly_connector::terms::PREVIOUS_VERSION);
        assert_eq!(crate::settings::FILE, batonly_connector::terms::FILE);
    }

    /// C79: one record for the app and the terminal. What the terminal
    /// saves, the app reads as accepted (its other settings kept); what
    /// the app saves, the terminal reads as agreed; and for every file
    /// the two read the record the same way.
    #[test]
    fn the_app_and_the_terminal_read_one_record() {
        use batonly_connector::terms::{Standing, save_in, standing_in};
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(crate::settings::FILE),
            r#"{"keep_running":false,"close_notice_shown":true}"#,
        )
        .unwrap();
        save_in(dir.path(), 1_797_294_600).unwrap();
        let s = Store::open(dir.path()).get();
        assert!(accepted(&s));
        assert_eq!(s.terms.unwrap().accepted_at, 1_797_294_600);
        assert!(!s.keep_running && s.close_notice_shown);

        let app = tempfile::tempdir().unwrap();
        accept(&Store::open(app.path()), VERSION).unwrap();
        assert_eq!(standing_in(&[app.path().to_path_buf()]), Standing::Agreed);

        for text in [
            "{}",
            "",
            "not json",
            "[1]",
            r#"{"terms":true}"#,
            r#"{"terms":{"version":"2026-11-24","accepted_at":1}}"#,
            r#"{"terms":{"version":"2026-12-15","accepted_at":-1}}"#,
            r#"{"terms":{"version":"2026-12-15","accepted_at":1,"extra":2}}"#,
            r#"{"keep_running":"x","terms":{"version":"2026-12-15","accepted_at":1}}"#,
            r#"{"close_notice_shown":1,"terms":{"version":"2026-12-15","accepted_at":1}}"#,
            r#"{"sharing_opened_once":null,"terms":{"version":"2026-12-15","accepted_at":1}}"#,
            r#"{"other":"x","terms":{"version":"2026-12-15","accepted_at":1}}"#,
        ] {
            let (d, s) = with_file(text);
            assert_eq!(
                accepted(&s),
                standing_in(&[d.path().to_path_buf()]) == Standing::Agreed,
                "{text}"
            );
        }
    }
}
