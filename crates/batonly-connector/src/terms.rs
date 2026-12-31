//! The Beta Terms record that the app and the terminal share (C79, #1692).
//!
//! There is one record on this computer: the `terms` entry in the desktop
//! app's settings file (`desktop-settings.json` in
//! [`DataDir::default_root`], written by `apps/desktop/src-tauri/src/terms.rs`).
//! It holds the version that was accepted and when (seconds since 1970). It
//! is sent nowhere. The terminal reads and writes that same entry, so an
//! acceptance on either side counts for both.
//!
//! The connector does not start sharing without an acceptance of
//! [`VERSION`]: [`crate::daemon::run_from_config`] refuses with
//! [`NOT_AGREED`] before it sets anything up. `batonly connector run` asks
//! first when a person is at the terminal (the CLI's `terms.rs`).
//!
//! A service the app or `connector service install` writes sets
//! `BATONLY_DATA_DIR` to the connector's own folder. So the record is read
//! from [`DataDir::default_root`] and also from the default folder in the
//! home directory, where the app keeps it when no variable is set.

use std::path::{Path, PathBuf};

use batonly_relay_client::device_dir::{DataDir, home_dir, private_dir};
use serde::{Deserialize, Deserializer, Serialize};

/// The version of the Beta Terms. It must be the app's `VERSION` in
/// `apps/desktop/src-tauri/src/terms.rs`, the one place the release check
/// reads; an app test holds the two equal.
pub const VERSION: &str = "2026-12-31";

/// The first day (UTC, `YYYY-MM-DD`) [`VERSION`] applies (C78, #1667). It
/// must be the app's `EFFECTIVE_FROM`; an app test holds the two equal.
/// Before that day the owner who accepted [`PREVIOUS_VERSION`] still
/// stands, and nothing is refused; from that day only [`VERSION`] stands.
pub const EFFECTIVE_FROM: &str = "2026-12-31";

/// The version that stands before [`EFFECTIVE_FROM`]. It must be the
/// app's `PREVIOUS_VERSION`; an app test holds the two equal.
pub const PREVIOUS_VERSION: &str = "2026-12-15";

/// The UTC day of `secs` (seconds since 1970) as `YYYY-MM-DD`, so two
/// days compare as text.
#[must_use]
pub fn day_of(secs: u64) -> String {
    // Days since 1970-01-01 to a civil date (Hinnant's algorithm).
    let z = i64::try_from(secs / 86_400).unwrap_or(i64::MAX / 2) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Whether an acceptance of `version` counts at `now` (seconds since
/// 1970): [`VERSION`] always; [`PREVIOUS_VERSION`] only before
/// [`EFFECTIVE_FROM`] (UTC).
#[must_use]
pub fn stands(version: &str, now: u64) -> bool {
    version == VERSION || (version == PREVIOUS_VERSION && day_of(now).as_str() < EFFECTIVE_FROM)
}

/// The Beta Terms' address. It must be the app's `BETA_TERMS_PAGE`
/// (`apps/desktop/src-tauri/src/site.rs`); an app test holds them equal.
pub const BETA_TERMS_ADDRESS: &str = "https://batonly.ai/beta-terms";

/// The Privacy notice's address. It must be the app's `PRIVACY_PAGE`
/// (`apps/desktop/src-tauri/src/site.rs`); an app test holds them equal.
pub const PRIVACY_ADDRESS: &str = "https://batonly.ai/privacy";

/// The app's settings file, in the app's data folder.
pub const FILE: &str = "desktop-settings.json";

/// What is written when sharing can't start because nobody can answer
/// (sign-in, a script). Dee's words, 15 Dec 2026, naming the one command
/// (the Steerer's ruling): last, with no full stop, so it can be copied
/// whole. One line: the log writer escapes a line break.
pub const NOT_AGREED: &str = "Sharing didn't start, because the Beta Terms haven't been agreed to on this computer. To read and answer them, run this in a terminal: batonly connector service restart";

/// After a "yes" to `batonly connector service restart` where no sign-in
/// service is installed: the answer was saved (Dee, 15 Dec 2026).
pub const SAVED_NO_SERVICE: &str = "Saved. The sign-in service isn't installed on this computer, so nothing was restarted. Sharing starts the next time you run it.";

/// What was accepted, and when: the app's `Acceptance`, field for field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Acceptance {
    pub version: String,
    pub accepted_at: u64,
}

/// The app's settings file as the app reads it (its `Settings`): a field
/// of the wrong type makes the whole file unreadable, so the app reads
/// it as no acceptance, and so does this. A field the app adds to
/// `Settings` goes here too. Fields this does not name are ignored, as
/// the app ignores them.
#[derive(Deserialize)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools, dead_code)] // read only to fail as the app fails
struct AppFile {
    keep_running: bool,
    close_notice_shown: bool,
    #[serde(deserialize_with = "lenient")]
    terms: Option<Acceptance>,
    sharing_opened_once: bool,
}

impl Default for AppFile {
    fn default() -> Self {
        Self {
            keep_running: true,
            close_notice_shown: false,
            terms: None,
            sharing_opened_once: false,
        }
    }
}

/// A saved value that is not a version and a time is no acceptance (the
/// app's `terms::lenient`).
fn lenient<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Acceptance>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(value).ok())
}

/// Where this computer stands with the Beta Terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// [`VERSION`] was accepted, or [`PREVIOUS_VERSION`] before
    /// [`EFFECTIVE_FROM`] (see [`stands`]).
    Agreed,
    /// Another version was accepted, at this time (seconds since 1970):
    /// the terms changed since.
    Changed { accepted_at: u64 },
    /// Nothing was accepted (or nothing readable).
    Never,
}

/// The acceptance saved in the folder `dir`, if any.
fn saved_in(dir: &Path) -> Option<Acceptance> {
    let bytes = std::fs::read(dir.join(FILE)).ok()?;
    serde_json::from_slice::<AppFile>(&bytes).ok()?.terms
}

/// Where the record is read: the app's data folder first,
/// [`DataDir::default_root`] (where the terminal writes it, and the app
/// keeps it: `$BATONLY_DATA_DIR`, else `~/.config/batonly`), then the
/// default folder in the home directory (the app's, when a service set
/// `BATONLY_DATA_DIR` to the connector's own folder). Each folder once.
/// With no variable and no home directory known, none: never the shared
/// temporary folder `default_root` falls back to, where another account
/// could leave a record.
#[must_use]
pub fn places() -> Vec<PathBuf> {
    let home = home_dir().map(|h| h.join(".config").join("batonly"));
    let root = std::env::var_os("BATONLY_DATA_DIR").map(|_| DataDir::default_root());
    places_from(root, home)
}

fn places_from(root: Option<PathBuf>, home: Option<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = root.into_iter().collect();
    if let Some(h) = home
        && !out.contains(&h)
    {
        out.push(h);
    }
    out
}

/// Where this computer stands, from the record in `dirs`, now: see
/// [`standing_at`].
#[must_use]
pub fn standing_in(dirs: &[PathBuf]) -> Standing {
    standing_at(dirs, now_s())
}

/// Where this computer stands at `now` (seconds since 1970), from the
/// record in `dirs`: agreed when any of them holds a version that
/// [`stands`] at `now`; else changed when any holds another version (the
/// newest acceptance's time); else never.
#[must_use]
pub fn standing_at(dirs: &[PathBuf], now: u64) -> Standing {
    let saved: Vec<Acceptance> = dirs.iter().filter_map(|d| saved_in(d)).collect();
    if saved.iter().any(|a| stands(&a.version, now)) {
        return Standing::Agreed;
    }
    saved
        .iter()
        .map(|a| a.accepted_at)
        .max()
        .map_or(Standing::Never, |accepted_at| Standing::Changed {
            accepted_at,
        })
}

/// [`standing_in`] the [`places`].
#[must_use]
pub fn standing() -> Standing {
    standing_in(&places())
}

/// The gate: `Ok` only when [`VERSION`] was accepted in `dirs`.
///
/// # Errors
///
/// [`NOT_AGREED`].
pub fn require_in(dirs: &[PathBuf]) -> Result<(), String> {
    match standing_in(dirs) {
        Standing::Agreed => Ok(()),
        Standing::Changed { .. } | Standing::Never => Err(NOT_AGREED.to_owned()),
    }
}

/// How often, at most, a connector that keeps being refused writes
/// [`NOT_AGREED`] again (the Steerer, 15 Dec 2026): a service is started
/// again every 30 seconds, and its log would fill with the same line.
pub const REFUSAL_EVERY_S: u64 = 3600;

/// When the refusal was last written, in the connector's folder
/// (`<data dir>/connector/`): seconds since 1970, as text.
pub const REFUSED_FILE: &str = "terms-refused-at";

fn refused_file(data_dir: &Path) -> PathBuf {
    crate::daemon::connector_dir(data_dir).join(REFUSED_FILE)
}

/// Whether the refusal is to be written now, `now` seconds since 1970,
/// for the connector on `data_dir`: the first time, then once
/// [`REFUSAL_EVERY_S`] has passed since it was last written (or the clock
/// went back). When it is due, the time is kept, so the restarts that
/// follow stay quiet. A time that can't be kept leaves it due every time:
/// the line is never lost, only repeated.
#[must_use]
pub fn refusal_due(data_dir: &Path, now: u64) -> bool {
    let path = refused_file(data_dir);
    let last = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| t.trim().parse::<u64>().ok());
    let due = last.is_none_or(|at| now < at || now - at >= REFUSAL_EVERY_S);
    if due {
        let _ = write_whole(&path, now.to_string().as_bytes());
    }
    due
}

/// Forget when the refusal was last written (the terms were accepted):
/// a later refusal is written at once.
pub fn refusal_forget(data_dir: &Path) {
    let _ = std::fs::remove_file(refused_file(data_dir));
}

/// Seconds since 1970, now.
#[must_use]
pub fn now_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Save the acceptance of [`VERSION`] at `at` in the app's settings file in
/// `dir`, the app's other settings kept as they are. The folder is made
/// owner-only, the file is written whole to a new temporary file, flushed
/// and renamed over (a crash leaves the old file or the new one), and read
/// back: only a record the app would read as accepted counts.
///
/// A file that is not a JSON object is replaced by one holding the
/// record only, as the app replaces a settings file it can't read on its
/// next save.
///
/// # Errors
///
/// A message for the person when it couldn't be saved.
pub fn save_in(dir: &Path, at: u64) -> Result<(), String> {
    let path = dir.join(FILE);
    let failed = |e: &dyn std::fmt::Display| format!("{} couldn't be saved: {e}", path.display());
    private_dir(dir).map_err(|e| failed(&e))?;
    let mut settings = match std::fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<serde_json::Value>(&bytes) {
            Ok(serde_json::Value::Object(m)) => m,
            _ => serde_json::Map::new(),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::Map::new(),
        Err(e) => return Err(failed(&e)),
    };
    let record = Acceptance {
        version: VERSION.to_owned(),
        accepted_at: at,
    };
    settings.insert(
        "terms".to_owned(),
        serde_json::to_value(&record).map_err(|e| failed(&e))?,
    );
    let mut text = serde_json::to_string_pretty(&serde_json::Value::Object(settings))
        .map_err(|e| failed(&e))?;
    text.push('\n');
    write_whole(&path, text.as_bytes()).map_err(|e| failed(&e))?;
    if saved_in(dir).is_some_and(|a| a == record) {
        Ok(())
    } else {
        Err(failed(&"the app would not read it"))
    }
}

/// Write `bytes` to `path` through a temporary file of this process's own
/// (named as the app names its own, so the app clears one a crash left),
/// opened only if nothing is there: a file or link left under that name is
/// never written through.
fn write_whole(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.{}-terms-{n}.tmp", std::process::id()));
    let written = (|| {
        let mut open = std::fs::OpenOptions::new();
        open.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            open.mode(0o600);
        }
        let mut file = open.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return written;
    }
    if let Some(dir) = path.parent()
        && let Ok(dir) = std::fs::File::open(dir)
    {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// The date of `secs` (seconds since 1970) as the prompt says it, "15 Dec
/// 2026", in the zone `offset_s` seconds from UTC (UTC when unknown).
#[must_use]
pub fn shown_date(secs: u64, offset_s: Option<i64>) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let local = i64::try_from(secs)
        .unwrap_or(i64::MAX)
        .saturating_add(offset_s.unwrap_or(0));
    let (y, m, d) = crate::starter::civil_from_days(local.div_euclid(86_400));
    let month = usize::try_from(m - 1)
        .ok()
        .and_then(|i| MONTHS.get(i))
        .copied()
        .unwrap_or("?");
    format!("{d} {month} {y}")
}

/// This computer's offset from UTC now, in seconds, where it can be read
/// (not on Windows in this build: the date is then UTC's).
#[must_use]
pub fn local_offset_now() -> Option<i64> {
    let now = batonly_core::types::Timestamp::now();
    crate::starter::prime_local_offset(now);
    crate::starter::local_utc_offset_s(now)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir_with(text: &str) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join(FILE), text).unwrap();
        d
    }

    fn one(d: &tempfile::TempDir) -> Vec<PathBuf> {
        vec![d.path().to_path_buf()]
    }

    #[test]
    fn no_record_is_never_agreed_and_refused() {
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(standing_in(&one(&empty)), Standing::Never);
        assert_eq!(require_in(&one(&empty)).unwrap_err(), NOT_AGREED);
        assert_eq!(standing_in(&[]), Standing::Never);
        let d = dir_with("{}");
        assert_eq!(standing_in(&one(&d)), Standing::Never);
    }

    /// The first second of the effective day, and the last one before it.
    const DAY: u64 = 1_798_675_200;
    const DAY_BEFORE_END: u64 = DAY - 1;

    #[test]
    fn days_are_utc_dates() {
        assert_eq!(day_of(0), "1970-01-01");
        assert_eq!(day_of(DAY), "2026-12-31");
        assert_eq!(day_of(DAY_BEFORE_END), "2026-12-30");
        assert_eq!(day_of(1_709_208_000), "2024-02-29");
        assert_eq!(EFFECTIVE_FROM.len(), 10);
    }

    /// C78 (#1667), with a set clock: the day before, the day itself, and
    /// an owner who accepted the new version early.
    #[test]
    fn the_new_version_applies_from_its_day() {
        let previous = dir_with(&format!(
            r#"{{"terms":{{"version":"{PREVIOUS_VERSION}","accepted_at":9}}}}"#
        ));
        let early = dir_with(&format!(
            r#"{{"terms":{{"version":"{VERSION}","accepted_at":9}}}}"#
        ));
        let older = dir_with(r#"{"terms":{"version":"2026-11-24","accepted_at":9}}"#);
        assert_eq!(
            day_of(DAY),
            EFFECTIVE_FROM,
            "the test clock is the effective day"
        );
        let (apply, before) = (DAY, DAY_BEFORE_END);
        // The day before: the version accepted still stands, nothing refused.
        assert_eq!(standing_at(&one(&previous), before), Standing::Agreed);
        // The day itself: the new version is asked.
        assert_eq!(
            standing_at(&one(&previous), apply),
            Standing::Changed { accepted_at: 9 }
        );
        // An owner who accepted early stands on both days.
        assert_eq!(standing_at(&one(&early), before), Standing::Agreed);
        assert_eq!(standing_at(&one(&early), apply), Standing::Agreed);
        // Nobody on a version older than the previous one is let through.
        assert_eq!(
            standing_at(&one(&older), before),
            Standing::Changed { accepted_at: 9 }
        );
        // Nothing accepted is asked on either day.
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(standing_at(&one(&empty), before), Standing::Never);
    }

    #[test]
    fn the_current_version_is_agreed_and_another_is_changed() {
        let d = dir_with(&format!(
            r#"{{"terms":{{"version":"{VERSION}","accepted_at":7}}}}"#
        ));
        assert_eq!(standing_in(&one(&d)), Standing::Agreed);
        assert!(require_in(&one(&d)).is_ok());
        let old = dir_with(r#"{"terms":{"version":"2026-11-24","accepted_at":9}}"#);
        assert_eq!(
            standing_in(&one(&old)),
            Standing::Changed { accepted_at: 9 }
        );
        assert_eq!(require_in(&one(&old)).unwrap_err(), NOT_AGREED);
        // Either place counts; the current version wins over an old one.
        let both = vec![old.path().to_path_buf(), d.path().to_path_buf()];
        assert_eq!(standing_in(&both), Standing::Agreed);
    }

    /// What the app reads as no acceptance is none here too.
    #[test]
    fn hostile_values_are_no_acceptance() {
        for bad in [
            r"true",
            r#""2026-12-31""#,
            r#"{"version":"2026-12-31"}"#,
            r#"{"version":true,"accepted_at":1}"#,
            r#"{"version":"2026-12-31","accepted_at":-5}"#,
            r#"{"version":"2026-12-31","accepted_at":"x"}"#,
            "null",
            r#"{"version":"2026-12-31 ","accepted_at":1}"#,
        ] {
            let d = dir_with(&format!(r#"{{"terms":{bad}}}"#));
            assert!(require_in(&one(&d)).is_err(), "{bad}");
        }
        // A field of the wrong type makes the app read the whole file as
        // its defaults: no acceptance.
        let d = dir_with(&format!(
            r#"{{"keep_running":"x","terms":{{"version":"{VERSION}","accepted_at":1}}}}"#
        ));
        assert!(require_in(&one(&d)).is_err());
        for junk in ["", "not json", "[1]"] {
            assert!(require_in(&one(&dir_with(junk))).is_err(), "{junk}");
        }
    }

    #[test]
    fn a_save_keeps_the_other_settings_and_reads_back() {
        let d = dir_with(
            r#"{"keep_running":false,"terms":{"version":"2026-01-01","accepted_at":1},"future":3}"#,
        );
        save_in(d.path(), 1_765_800_000).unwrap();
        assert_eq!(standing_in(&one(&d)), Standing::Agreed);
        let v: serde_json::Value =
            serde_json::from_slice(&std::fs::read(d.path().join(FILE)).unwrap()).unwrap();
        assert_eq!(v["keep_running"], false);
        assert_eq!(v["future"], 3);
        assert_eq!(v["terms"]["version"], VERSION);
        assert_eq!(v["terms"]["accepted_at"], 1_765_800_000_u64);
        // Nothing else is left in the folder.
        let names: Vec<_> = std::fs::read_dir(d.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [FILE]);
    }

    #[test]
    fn a_save_into_a_new_folder_makes_it_owner_only() {
        let d = tempfile::tempdir().unwrap();
        let app = d.path().join("batonly");
        save_in(&app, 5).unwrap();
        assert_eq!(standing_in(std::slice::from_ref(&app)), Standing::Agreed);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&app).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{mode:o}");
        }
    }

    #[test]
    fn a_save_that_cant_be_written_leaves_no_record() {
        let d = tempfile::tempdir().unwrap();
        let blocked = d.path().join("blocked");
        std::fs::write(&blocked, b"x").unwrap();
        assert!(save_in(&blocked, 5).is_err());
        assert_eq!(standing_in(&[blocked]), Standing::Never);
    }

    #[test]
    fn the_places_are_the_root_then_the_home_default_once() {
        let root = PathBuf::from("/r");
        assert_eq!(
            places_from(
                Some(root.clone()),
                Some(PathBuf::from("/h/.config/batonly"))
            ),
            [root.clone(), PathBuf::from("/h/.config/batonly")]
        );
        // No variable: the home default only; nothing known: nowhere.
        assert_eq!(
            places_from(None, Some(PathBuf::from("/h/.config/batonly"))),
            [PathBuf::from("/h/.config/batonly")]
        );
        assert_eq!(places_from(None, None), Vec::<PathBuf>::new());
        assert_eq!(
            places_from(Some(root.clone()), Some(root.clone())),
            std::slice::from_ref(&root)
        );
        assert_eq!(places_from(Some(root.clone()), None), [root]);
    }

    /// The refusal names the one command, last and whole (no full stop
    /// after it), on one line.
    #[test]
    fn the_refusal_names_the_one_command() {
        assert!(NOT_AGREED.ends_with(": batonly connector service restart"));
        assert!(!NOT_AGREED.contains('\n'));
    }

    /// The Steerer's rule: the refusal once, then at most once an hour
    /// while it keeps refusing; after an acceptance, at once again.
    #[test]
    fn the_refusal_is_written_once_an_hour_at_most() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(crate::daemon::connector_dir(d.path())).unwrap();
        let t = 1_797_294_600;
        assert!(refusal_due(d.path(), t), "the first one");
        assert!(!refusal_due(d.path(), t + 30), "a restart 30 s later");
        assert!(
            !refusal_due(d.path(), t + REFUSAL_EVERY_S - 1),
            "within the hour"
        );
        assert!(refusal_due(d.path(), t + REFUSAL_EVERY_S), "after the hour");
        assert!(!refusal_due(d.path(), t + REFUSAL_EVERY_S + 30));
        // A clock set back writes it again rather than never.
        assert!(refusal_due(d.path(), t - 10));
        refusal_forget(d.path());
        assert!(refusal_due(d.path(), t - 5), "after an acceptance, at once");
        // A time that can't be kept: written every time.
        let blocked = d.path().join("blocked");
        std::fs::write(&blocked, b"x").unwrap();
        assert!(refusal_due(&blocked, t));
        assert!(refusal_due(&blocked, t + 1));
    }

    #[test]
    fn the_date_is_day_short_month_year() {
        // 2026-12-15 00:30 UTC.
        let t = 1_797_294_600;
        assert_eq!(shown_date(t, None), "15 Dec 2026");
        assert_eq!(shown_date(t, Some(0)), "15 Dec 2026");
        // Vancouver, eight hours behind: still the 14th there.
        assert_eq!(shown_date(t, Some(-8 * 3600)), "14 Dec 2026");
        assert_eq!(shown_date(0, None), "1 Jan 1970");
    }
}
