//! Why sharing cannot start (#1473): the connector says it in its log (`error: ...`, again every 30 s while it
//! retries) and nowhere the screen can read. This reads the log's last lines (the connector's own bounded, escaped
//! reader), takes the newest error if it is recent, and gives the screen a short code, not the log's text. The line
//! itself goes to app.log, once per distinct line (for a store that can't be opened it names the store's full
//! path, as the connector's log does: both are local files; the screen only ever gets the code).
//!
//! A Beta Terms refusal is logged without `error:` by an older connector (`terms::NOT_AGREED`): the service's
//! `terms-refused-at` record times it, and it is read here as `connector_needs_update`, since an installed connector
//! that refuses the terms record the app saved knows only the older terms and must be updated.

use std::sync::Mutex;

use batonly_core::types::Timestamp;
use serde::Serialize;

use crate::connector_service::{Host, off_main_state};
use crate::windows::{self, Window};

/// How old the newest error may be and still count: the connector repeats it every 30 s, so a line this old is from
/// a run that has since ended.
const FRESH_MS: i64 = 100_000;
/// How old a Beta Terms refusal may be and still count: a restarted service retries every 30 s, but the connector
/// writes the refusal once, then at most once an hour (`terms::REFUSAL_EVERY_S`), with its time in `terms-refused-at`.
/// This is that hour plus a five-minute margin.
const TERMS_FRESH_MS: i64 = 3_900_000;
/// Lines of the log read.
const LINES: usize = 40;

/// What the screen is told.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StartError {
    /// `openclaw_config_missing`, `openclaw_settings_not_removed`, `store_unopenable`, `copies_need_openrouter`,
    /// `key_store_canceled` (C106, Mac: the owner denied the connector's keychain prompt),
    /// `key_store_identity_gone` (C89: the key store no longer holds this device's identity),
    /// `connector_needs_update` (the installed connector is older than the Beta Terms record on this computer), or
    /// `other`.
    pub code: &'static str,
    /// `openclaw_settings_not_removed` (C61): the settings Batonly tried to
    /// remove by itself, on the owner's remembered yes. Only names that may
    /// ever be removed (`OPENCLAW_REMOVABLE_SETTINGS`), never anything else
    /// from the log.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<String>,
    /// `agent_id_reserved` (C51): the owner's own OpenClaw agent whose ID Batonly keeps for itself, as the connector
    /// logs it (`agent=<id>`: lowercase letters, digits, `_` and `-`, at most 64, and only a name Batonly reserves:
    /// `rh-...` or `mode3`). Absent when the line does not carry one (the `rh-req-*` refusal of the copies).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// The settings of a failed removal on a remembered yes (C61): the
/// connector says `openclaw_settings_not_removed (settings=<a>,<b>): ...`.
fn not_removed(text: &str) -> Option<Vec<String>> {
    let code = batonly_connector::runtime::openclaw::REMOVE_FAILED_CODE;
    let rest = &text[text.find(code)? + code.len()..];
    let list = rest.strip_prefix(" (settings=")?.split(')').next()?;
    Some(
        list.split(',')
            .filter(|s| batonly_connector::lockdown::openclaw_removable_names().any(|r| r == *s))
            .map(str::to_owned)
            .collect(),
    )
}

/// The agent a reserved-ID refusal names (C51): `agent_id_reserved (agent=<id>, prefix=<p>): ...`. Only an ID the
/// connector itself normalises and reserves is passed on, so nothing else from the log reaches the screen.
fn reserved_agent(text: &str) -> Option<String> {
    let code = batonly_connector::lockdown::AGENT_ID_RESERVED;
    let rest = &text[text.find(code)? + code.len()..];
    let id = rest.strip_prefix(" (agent=")?.split(',').next()?;
    let reserved = id == "mode3"
        || id.starts_with(batonly_connector::lockdown::OPENCLAW_RESERVED_AGENT_PREFIX);
    let clean = !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    (reserved && clean).then(|| id.to_owned())
}

/// The error a log line holds: `<timestamp> error: <text>`, with its time.
fn error_of(line: &str) -> Option<(i64, &str)> {
    let (ts, rest) = line.split_once(' ')?;
    let text = rest.strip_prefix("error: ")?;
    let at = ts.parse::<Timestamp>().ok()?.unix_millis();
    Some((at, text))
}

/// Whether `line` is the Beta Terms refusal an installed connector wrote: the bare
/// `terms::NOT_AGREED` line (an older `batonly connector run` wrote it without a timestamp) or the same text after
/// a timestamp, with or without `error: ` (the standalone connector). Only a fresh `terms-refused-at` record on the
/// data folder makes it count: the record is written with the line and removed when a connector starts with the terms
/// accepted, so an old line left in the log after an update does not keep saying this.
fn is_terms_refusal(line: &str) -> bool {
    let refused = batonly_connector::terms::NOT_AGREED;
    if line == refused {
        return true;
    }
    let Some((_, rest)) = line.split_once(' ') else {
        return false;
    };
    rest == refused || rest.strip_prefix("error: ") == Some(refused)
}

/// When the terms refusal was written, in ms since 1970, from the connector's `terms-refused-at` record under `dir`.
fn terms_refused_at_ms(dir: &std::path::Path) -> Option<i64> {
    let path =
        batonly_connector::daemon::connector_dir(dir).join(batonly_connector::terms::REFUSED_FILE);
    let secs = std::fs::read_to_string(path)
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()?;
    i64::try_from(secs).ok()?.checked_mul(1000)
}

/// The newest error in `lines` if it is recent at `now_ms`: its code and its text (for app.log).
#[cfg(test)] // the screen reads `newest_error_since`; the tests read the whole log
pub(crate) fn newest_error(lines: &[String], now_ms: i64) -> Option<(StartError, String)> {
    newest_error_since(lines, now_ms, None)
}

/// [`newest_error`], ignoring lines logged at or before `since_ms` (when sharing was last turned on): a start error
/// from before the press is not why this start failed. The log is never rotated, so its old lines stay.
#[cfg(test)]
pub(crate) fn newest_error_since(
    lines: &[String],
    now_ms: i64,
    since_ms: Option<i64>,
) -> Option<(StartError, String)> {
    newest_error_since_with_terms(lines, now_ms, since_ms, None)
}

/// A log line that can be why sharing did not start.
enum RecentLine<'a> {
    Terms,
    Error(i64, &'a str),
}

/// The terms refusal as the screen hears it: one code, and the line for app.log. The record times it; an old refusal
/// left in the log after an update or after a connector starts with the terms accepted does not count.
fn terms_update(at: Option<i64>, now_ms: i64) -> Option<(StartError, String)> {
    let at = at?;
    if (now_ms - at).abs() > TERMS_FRESH_MS {
        return None;
    }
    Some((
        StartError {
            code: "connector_needs_update",
            settings: Vec::new(),
            agent: None,
        },
        batonly_connector::terms::NOT_AGREED.to_owned(),
    ))
}

/// [`newest_error_since`] with `terms_at_ms`, when the connector's terms refusal was written (its `terms-refused-at`
/// record). A terms refusal is not dropped by `since_ms`: a press does not make an older connector understand the
/// terms record, and it keeps refusing until it is updated (the record goes away when a connector starts with the
/// terms accepted).
fn newest_error_since_with_terms(
    lines: &[String],
    now_ms: i64,
    since_ms: Option<i64>,
    terms_at_ms: Option<i64>,
) -> Option<(StartError, String)> {
    let found = lines.iter().rev().find_map(|line| {
        if is_terms_refusal(line) {
            return Some(RecentLine::Terms);
        }
        error_of(line).map(|(at, text)| RecentLine::Error(at, text))
    })?;
    if matches!(found, RecentLine::Terms) {
        return terms_update(terms_at_ms, now_ms);
    }
    let RecentLine::Error(at, text) = found else {
        return None;
    };
    if (now_ms - at).abs() > FRESH_MS || since_ms.is_some_and(|s| at <= s) {
        return None;
    }
    if let Some(settings) = not_removed(text) {
        let code = "openclaw_settings_not_removed";
        return Some((
            StartError {
                code,
                settings,
                agent: None,
            },
            text.to_owned(),
        ));
    }
    if text.contains(batonly_connector::lockdown::AGENT_ID_RESERVED) {
        let (code, settings, agent) = ("agent_id_reserved", Vec::new(), reserved_agent(text));
        return Some((
            StartError {
                code,
                settings,
                agent,
            },
            text.to_owned(),
        ));
    }
    // C94: friends' copies on a key that is not an OpenRouter key (PR 1844): the connector refuses to start.
    let code = if batonly_core::crypto::is_key_store_canceled(text) {
        // C106: the owner denied the connector's keychain prompt (Mac); only that code, never a locked keychain.
        "key_store_canceled"
    } else if batonly_core::crypto::is_identity_missing(text) {
        // C89: the key store works and no longer holds this device's identity (Dee's words, by platform).
        "key_store_identity_gone"
    } else if text.contains(batonly_connector::daemon::config::COPIES_NEED_OPENROUTER_CODE) {
        "copies_need_openrouter"
    } else if text.starts_with("OpenClaw: ")
        && (text.contains("does not exist") || text.contains("does not say which OpenClaw"))
    {
        "openclaw_config_missing"
    } else if text.contains(batonly_core::sqlite_open::UNOPENABLE_CAUSE) {
        "store_unopenable"
    } else {
        "other"
    };
    let settings = Vec::new();
    Some((
        StartError {
            code,
            settings,
            agent: None,
        },
        text.to_owned(),
    ))
}

/// The newest recent error in the connector log under the data folder `dir`, at `now_ms`; None when the log can't
/// be read.
pub(crate) fn start_error_in(dir: &std::path::Path, now_ms: i64) -> Option<(StartError, String)> {
    // C106: while the marker of a denied keychain prompt holds the connector (Mac), that is why, however old the
    // log line is: nothing starts until sharing is turned on.
    if batonly_connector::daemon::keychain_denied::held(dir) {
        return Some(denied());
    }
    let lines = batonly_connector::service::log_tail(dir, LINES).ok()?;
    newest_error_since_with_terms(
        &lines,
        now_ms,
        batonly_connector::daemon::keychain_denied::last_start_ms(dir),
        terms_refused_at_ms(dir),
    )
}

/// The start error of a connector held by a denied keychain prompt (C106).
fn denied() -> (StartError, String) {
    (
        StartError {
            code: "key_store_canceled",
            settings: Vec::new(),
            agent: None,
        },
        batonly_connector::daemon::keychain_denied::HELD_LINE.to_owned(),
    )
}

/// The line last written to app.log, so a screen that asks again does not repeat it.
static LOGGED: Mutex<Option<String>> = Mutex::new(None);

/// Whether `text` is new against `last` (and now remembered).
fn is_new(last: &mut Option<String>, text: &str) -> bool {
    if last.as_deref() == Some(text) {
        return false;
    }
    *last = Some(text.to_owned());
    true
}

fn log_once(text: &str) {
    let Ok(mut last) = LOGGED.lock() else { return };
    if is_new(&mut last, text) {
        batonly_core::elog!("batonly: sharing cannot start: {text}");
    }
}

/// Why sharing cannot start, when the connector has said so a moment ago; null when no error is known (also when
/// the log can't be read). Read-only.
#[tauri::command]
pub async fn connector_start_error() -> Option<StartError> {
    read_start_error().await
}

/// [`connector_start_error`] for the `sharing` window (C106, #1853; Tess, Mac, 17 Dec): that window's capability
/// grants it no `main` command, so its screens could not ask why sharing did not start (a denied keychain prompt)
/// and kept saying "Sharing is taking a while". Read-only, the same answer (a code, nothing from the log), and only
/// here (`windows::WINDOW_ONLY`).
///
/// # Errors
///
/// `wrong_window`.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn sharing_start_error<R: tauri::Runtime>(
    webview: tauri::Webview<R>,
) -> Result<Option<StartError>, crate::billing::IpcError> {
    windows::require(&webview, Window::Sharing)?;
    Ok(read_start_error().await)
}

async fn read_start_error() -> Option<StartError> {
    let h = Host::system();
    let (e, text) = off_main_state(move || {
        let dir = (h.locate)().ok().filter(|f| f.set_up)?.dir;
        start_error_in(&dir, Timestamp::now().unix_millis())
    })
    .await
    .ok()??;
    log_once(&text);
    Some(e)
}

#[cfg(test)]
#[path = "start_error_c94_tests.rs"]
mod c94_tests;

#[cfg(test)]
#[path = "start_error_identity_gone_tests.rs"]
mod identity_gone_tests;

#[cfg(test)]
#[path = "start_error_keychain_tests.rs"]
mod keychain_tests;

#[cfg(test)]
#[path = "start_error_stale_tests.rs"]
mod stale_tests;

#[cfg(test)]
#[path = "start_error_terms_tests.rs"]
mod terms_tests;

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_797_100_300_000;

    fn at(offset_s: i64, rest: &str) -> String {
        let ts = Timestamp::from_unix_millis(NOW + offset_s * 1000);
        format!("{ts} {rest}")
    }

    #[test]
    fn a_recent_openclaw_config_error_is_found() {
        let lines = vec![at(
            -30,
            "error: OpenClaw: config_path C:\\x\\openclaw.json does not exist; set up OpenClaw (`openclaw onboard`)",
        )];
        let (e, text) = newest_error(&lines, NOW).unwrap();
        assert_eq!(e.code, "openclaw_config_missing");
        assert!(text.contains("does not exist"));
    }

    /// C61: a removal Batonly made by itself on the owner's remembered yes
    /// failed: the code, and only the names that may ever be removed.
    #[test]
    fn a_failed_removal_on_a_remembered_yes_names_its_settings() {
        let lines = vec![at(
            -5,
            "error: cannot write the OpenClaw template: openclaw_settings_not_removed (settings=plugins.entries.codex,skills.install,tools.profile,evil<b>): Batonly could not remove the OpenClaw settings the owner said yes to before: the backup failed",
        )];
        let (e, _) = newest_error(&lines, NOW).unwrap();
        assert_eq!(e.code, "openclaw_settings_not_removed");
        assert_eq!(
            e.settings,
            ["plugins.entries.codex", "skills.install", "tools.profile"]
        );
        let json = serde_json::to_value(&e).unwrap();
        assert_eq!(json["settings"][2], "tools.profile");
        // Any other error carries no settings at all.
        let (e, _) = newest_error(&[at(-5, "error: something else broke")], NOW).unwrap();
        assert!(serde_json::to_value(&e).unwrap().get("settings").is_none());
    }

    /// The app's list of removable settings (`checkWords.ts`
    /// `REMOVABLE_SETTINGS`) is the connector's one list, name for name and
    /// in order: a setting the connector offers that the app dropped would
    /// make the button's removal refuse ("no longer what the check found").
    #[test]
    fn the_apps_removable_settings_are_the_connectors() {
        let ts = include_str!("../../src/lib/checkWords.ts");
        let line = ts
            .lines()
            .find(|l| l.starts_with("export const REMOVABLE_SETTINGS = ["))
            .expect("REMOVABLE_SETTINGS in checkWords.ts");
        let inner = &line[line.find('[').unwrap() + 1..line.rfind(']').unwrap()];
        let app: Vec<&str> = inner
            .split(',')
            .map(|s| s.trim().trim_matches('"'))
            .filter(|s| !s.is_empty())
            .collect();
        let connector: Vec<&str> =
            batonly_connector::lockdown::openclaw_removable_names().collect();
        assert_eq!(app, connector);
    }

    /// C51: a reserved agent ID is its own code, with the ID only when it is one the connector reserves and wrote
    /// in its own normalised form; the other form (`rh-req-*` copies) and anything odd carry none.
    #[test]
    fn a_reserved_agent_id_is_its_own_code_with_a_clean_name() {
        let line = |t: &str| vec![at(-5, &format!("error: {t}"))];
        let (e, _) = newest_error(&line("agent_id_reserved (agent=rh-notes, prefix=rh-): agents.entries.rh-notes is not Batonly's"), NOW).unwrap();
        assert_eq!(e.code, "agent_id_reserved");
        assert_eq!(e.agent.as_deref(), Some("rh-notes"));
        assert_eq!(serde_json::to_value(&e).unwrap()["agent"], "rh-notes");
        let (e, _) = newest_error(
            &line("agent_id_reserved (agent=mode3, prefix=mode3): x"),
            NOW,
        )
        .unwrap();
        assert_eq!(e.agent.as_deref(), Some("mode3"));
        for odd in [
            "agent_id_reserved (agents.entries.rh-req-1): Batonly reserves the names rh-req-* and mode3 for per-requester copies; rename it",
            "agent_id_reserved (agent=notes, prefix=rh-): x",
            "agent_id_reserved (agent=rh-<b>x</b>, prefix=rh-): x",
            "agent_id_reserved (agent=RH-notes, prefix=rh-): x",
            "agent_id_reserved (agent=, prefix=rh-): x",
        ] {
            let (e, _) = newest_error(&line(odd), NOW).unwrap();
            assert_eq!(e.code, "agent_id_reserved", "{odd}");
            assert_eq!(e.agent, None, "{odd}");
            assert!(serde_json::to_value(&e).unwrap().get("agent").is_none());
        }
        let long = format!(
            "agent_id_reserved (agent=rh-{}, prefix=rh-): x",
            "a".repeat(70)
        );
        assert_eq!(newest_error(&line(&long), NOW).unwrap().0.agent, None);
    }

    #[test]
    fn a_store_that_cannot_be_opened_is_its_own_code() {
        let path = std::path::Path::new("/data/batonly/wire.sqlite");
        let text = batonly_core::sqlite_open::unopenable_text("wire store", path);
        let lines = vec![at(-5, &format!("error: {text}"))];
        let (e, _) = newest_error(&lines, NOW).unwrap();
        assert_eq!(e.code, "store_unopenable");
        // The screen is told the code and nothing else: no path.
        assert_eq!(
            serde_json::to_string(&e).unwrap(),
            r#"{"code":"store_unopenable"}"#
        );
    }

    #[test]
    fn another_recent_error_is_other() {
        let lines = vec![at(-5, "error: something else broke")];
        assert_eq!(newest_error(&lines, NOW).unwrap().0.code, "other");
    }

    #[test]
    fn an_old_error_or_none_is_nothing() {
        assert!(
            newest_error(
                &[at(-600, "error: OpenClaw: config_path /x does not exist")],
                NOW
            )
            .is_none()
        );
        assert!(
            newest_error(
                &[at(-5, "info: all good"), "no-timestamp error: x".into()],
                NOW
            )
            .is_none()
        );
        assert!(newest_error(&[], NOW).is_none());
    }

    #[test]
    fn the_same_line_is_logged_once() {
        let mut last = None;
        assert!(is_new(&mut last, "a"));
        assert!(!is_new(&mut last, "a"));
        assert!(is_new(&mut last, "b"));
    }

    /// #1473, as seen on Windows: the connector's own line (a Windows path, `.mmmZ`, CRLF line ends) read back
    /// from `<data dir>/connector/logs/connector.log` by the same reader the command uses.
    #[test]
    fn a_windows_openclaw_line_in_the_log_file_is_found() {
        let data = tempfile::tempdir().unwrap();
        let logs = data.path().join("connector").join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let line = "error: OpenClaw: config_path C:\\Users\\tsecond\\.openclaw\\openclaw.json does not exist; \
                    set up OpenClaw (`openclaw onboard`), or point [runtime] config_path at the openclaw.json of the \
                    gateway to share; `batonly connector doctor` checks the setup";
        let body =
            format!("2026-12-13T01:18:49.867Z {line}\r\n2026-12-13T01:19:19.867Z {line}\r\n");
        std::fs::write(logs.join("connector.log"), body).unwrap();
        let newest = "2026-12-13T01:19:19.867Z"
            .parse::<Timestamp>()
            .unwrap()
            .unix_millis();
        // The wait ended 28 s after the newest line and 58 s after the one before.
        let (e, text) = start_error_in(data.path(), newest + 28_000).unwrap();
        assert_eq!(e.code, "openclaw_config_missing");
        // The whole line after `error: `, path untouched and no line end left in it.
        assert_eq!(text, line.strip_prefix("error: ").unwrap());
        // Long after the connector stopped saying it: nothing.
        assert!(start_error_in(data.path(), newest + 600_000).is_none());
        // No log yet: nothing.
        assert!(start_error_in(&data.path().join("none"), newest).is_none());
    }

    #[test]
    fn the_newest_error_wins() {
        let lines = vec![
            at(-60, "error: OpenClaw: config_path /x does not exist"),
            at(-10, "error: other trouble"),
        ];
        assert_eq!(newest_error(&lines, NOW).unwrap().0.code, "other");
    }
}
