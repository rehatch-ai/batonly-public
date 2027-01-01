//! C44 part 3b (#1445): the first turn-on, in the `sharing` window only.
//!
//! The `sharing` window opens on "Share your agent" for an owner whose
//! agent is ready and whose sharing is not set up, or is set up and not
//! installed. Its one button, "Turn sharing on", calls
//! [`sharing_turn_on`]. That command:
//!
//! 1. picks the program itself, from a fresh detection, by the fixed
//!    order the docs name (OpenClaw, then Hermes, [`pick`]); the page
//!    never chooses the agent, and chooses the program only on a first
//!    setup with both programs found, by naming the other one, checked
//!    again here ([`pick_for`], C44 part 2b);
//! 2. for a new setup on OpenClaw, refuses before asking anything when
//!    OpenClaw already has an agent with the fixed ID ([`SHARED_AGENT_ID`];
//!    [`AGENT_ID_TAKEN`]), so nothing the owner made is written over;
//! 3. asks ONE system question ([`question`]: "Turn sharing on?", Dee's
//!    words, the texts of [`crate::connector_service::BACK_ON_TITLE`]),
//!    which authorises the setup and the install together (Steerer's
//!    ruling (a)); nothing is created or installed without its yes;
//! 4. creates the connector's setup with [`SHARED_AGENT_ID`], only when
//!    none exists: an owner's setup is never made again, so an agent ID
//!    the owner typed before is never renamed;
//! 5. checks it; a check that does not pass installs nothing ([`passed`]:
//!    a missing AI key alone passes, the key box comes in part 2);
//! 6. installs and starts sharing, asking nothing more.
//!
//! `share_create` and the install from `main` are gone: the main window
//! can no longer create a setup or install the service (Steerer's (c)).
//! No AI key is asked here: the key box comes with "Copy invite link"
//! (C44 part 2).

use std::future::Future;
use std::sync::Arc;

use serde_json::{Value, json};
use tauri::Manager as _;

use crate::approvals::{Approvals, DecideError};
use crate::billing::IpcError;
use crate::confirm::{self, Answer, Question};
use crate::connector_service::{self, BACK_ON_NOBODY_WORDS, BACK_ON_TITLE, BACK_ON_WORDS, Shown};
use crate::share_setup::{self, CreateArgs, Kept, Place, RuntimeChoice};
use crate::windows::{self, Window};

/// The shared agent's ID for a setup the app makes from now on. Never
/// shown, never typed, never chosen by the page. A setup that already
/// exists keeps the ID it was made with.
pub(crate) const SHARED_AGENT_ID: &str = "shared-agent";

/// OpenClaw already has an agent with [`SHARED_AGENT_ID`]: nothing is
/// asked, created or installed. `{agent}`: its name as the owner wrote it
/// (Dee's text names it).
pub(crate) const AGENT_ID_TAKEN: &str = "share_agent_id_taken";

/// OpenClaw's config can't be read to tell whether the ID is taken:
/// nothing is asked, created or installed.
pub(crate) const OPENCLAW_UNREADABLE: &str = "share_openclaw_config_unreadable";

/// No agent program is ready to share: nothing is asked. `{runtime}`:
/// the program found but not ready (OpenClaw first), absent when neither
/// was found.
pub(crate) const NOTHING_READY: &str = "share_nothing_ready";

/// The second question's text, after the subscription warning (Dee, 3b).
pub(crate) const LAST_STEP_WORDS: &str =
    "This is the last step. Your agent can take cards from the people you invite.";

/// C108 (#1869, Dee 16 Dec): the question's text when it is asked at once,
/// without "Share your agent"'s own press, for an owner who never set
/// sharing up: they have not read that screen's line about sharing in the
/// background, so the question says it.
pub(crate) const ASKED_AT_ONCE_WORDS: &str = "Your agent can take cards from the people you invite. \
     Batonly keeps sharing while this window is closed and after you restart the computer.";

/// The question of the first turn-on (Dee, 3b): "Turn sharing on?".
/// Sam's line about sharing in the background is on the screen whose
/// button asks it, so the short text is enough. An owner who has let
/// somebody in before is told "again". Asked a second time after the
/// subscription warning (`last`), it says this is the last step. Asked at
/// once for an owner who never set sharing up (`long`, C108), it says the
/// background line too ([`ASKED_AT_ONCE_WORDS`]).
pub(crate) fn question(paired: bool, last: bool, long: bool) -> Question {
    let message = if last {
        LAST_STEP_WORDS
    } else if long {
        ASKED_AT_ONCE_WORDS
    } else if paired {
        BACK_ON_WORDS
    } else {
        BACK_ON_NOBODY_WORDS
    };
    Question {
        target: "sharing_turn_on".to_owned(),
        title: BACK_ON_TITLE,
        message: message.to_owned(),
        yes: "Turn on",
    }
}

/// Whether `r` is ready to share in `share_detect`'s answer: its version
/// checked, or allowed from the command line, and nothing wrong found
/// (OpenClaw: its program found).
fn ready(detected: &Value, r: RuntimeChoice) -> bool {
    let ok = |v: &Value| {
        v.get("problem").is_none()
            && matches!(
                v.get("verdict").and_then(Value::as_str),
                Some("reviewed" | "unchecked_allowed")
            )
    };
    match r {
        RuntimeChoice::Openclaw => detected
            .get("openclaw")
            .is_some_and(|o| o.get("program") == Some(&Value::Bool(true)) && ok(o)),
        RuntimeChoice::Hermes => detected.get("hermes").is_some_and(ok),
        RuntimeChoice::Boxed => detected.get("boxed").is_some_and(|b| {
            b.is_object()
                && b.get("agent").is_some_and(Value::is_string)
                && b.get("needs_finish") != Some(&Value::Bool(true))
        }),
    }
}

/// The program to share, from `share_detect`'s answer: the first ready
/// one in the fixed order, OpenClaw then Hermes (as `PROGRAM_ORDER` and
/// `canShare` in the app).
pub(crate) fn pick(detected: &Value) -> Option<RuntimeChoice> {
    // A legacy box setup record needs finishing first: never fall back to
    // OpenClaw/Hermes while it exists.
    if boxed_needs_finish(detected) {
        return None;
    }
    [
        RuntimeChoice::Boxed,
        RuntimeChoice::Openclaw,
        RuntimeChoice::Hermes,
    ]
    .into_iter()
    .find(|r| ready(detected, *r))
}

/// Whether `share_detect` reported a readable legacy box setup record that
/// needs finishing before the boxed runtime can start.
fn boxed_needs_finish(detected: &Value) -> bool {
    detected
        .get("boxed")
        .is_some_and(|b| b.get("needs_finish") == Some(&Value::Bool(true)))
}

/// The program a first turn-on sets up (C44 part 2b, Steerer's ruling B):
/// the one the owner chose on "Share your agent" with "Share your … agent
/// instead", checked again here against the fresh detection; with no
/// choice, [`pick`]. A chosen program that is not ready (any more) is
/// [`NOTHING_READY`] naming it, nothing asked; the other program is never
/// taken in its place.
pub(crate) fn pick_for(
    detected: &Value,
    chosen: Option<RuntimeChoice>,
) -> Result<RuntimeChoice, DecideError> {
    if boxed_needs_finish(detected) {
        return Err(nothing_ready(detected));
    }
    match chosen {
        None => pick(detected).ok_or_else(|| nothing_ready(detected)),
        Some(c) if ready(detected, c) => Ok(c),
        Some(c) => {
            let mut e = DecideError::code(NOTHING_READY);
            e.params
                .insert("runtime".to_owned(), Value::String(name(c).to_owned()));
            say_not_found(&mut e, detected, c);
            Err(e)
        }
    }
}

/// C108: whether the question takes [`ASKED_AT_ONCE_WORDS`]: asked at once,
/// on a place never set up, with nobody ever let in (Dee: the longer text
/// is only for the owner who never set sharing up; one who set it up
/// before keeps today's short texts).
pub(crate) fn long_text(at_once: bool, set_up: bool, paired: bool) -> bool {
    at_once && !set_up && !paired
}

/// The program's name as the page and `nothing_ready`'s `runtime` say it.
fn name(r: RuntimeChoice) -> &'static str {
    match r {
        RuntimeChoice::Openclaw => "openclaw",
        RuntimeChoice::Hermes => "hermes",
        RuntimeChoice::Boxed => "boxed",
    }
}

/// What "Share your agent" says about the program (C44 part 2b, Dee's
/// line): `{shares, other}` only when BOTH programs are found (as
/// [`nothing_ready`] counts found: an answer that is not null, ready or
/// not); `shares` is the one a press with no choice sets up ([`pick`],
/// OpenClaw when neither is ready), `other` the one its link chooses.
/// Null with one program found or none: no line and no link.
pub(crate) fn programs(detected: &Value) -> Value {
    if detected.get("boxed").is_some_and(|v| !v.is_null()) {
        return Value::Null;
    }
    let found = |k: &str| detected.get(k).is_some_and(|v| !v.is_null());
    if !(found("openclaw") && found("hermes")) {
        return Value::Null;
    }
    let shares = pick(detected).unwrap_or(RuntimeChoice::Openclaw);
    let other = match shares {
        RuntimeChoice::Openclaw => RuntimeChoice::Hermes,
        RuntimeChoice::Hermes => RuntimeChoice::Openclaw,
        RuntimeChoice::Boxed => return Value::Null,
    };
    json!({"shares": name(shares), "other": name(other)})
}

/// Whether a new OpenClaw setup would write over an agent of the owner's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Taken {
    /// No agent holds [`SHARED_AGENT_ID`] (or the setup is not OpenClaw's).
    No,
    /// This agent of the owner's holds it, named as the owner wrote it.
    By(String),
    /// OpenClaw's config can't be read to tell.
    Unreadable,
}

/// What is known before anything is asked.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // one flag per fact the order reads
pub(crate) struct Facts {
    /// The connector's setup exists: it is not made again.
    pub set_up: bool,
    /// A new OpenClaw setup would write over an agent of the owner's.
    pub taken: Taken,
    /// Somebody was let in before (the question says "again").
    pub paired: bool,
    /// The subscription warning was answered just before this press (G21,
    /// Steerer's ruling A): it is not shown again, and the question says
    /// this is the last step.
    pub own_done: bool,
    /// C108: the question is asked at once (no "Share your agent" press)
    /// for an owner who never set sharing up and never let anybody in: it
    /// takes [`ASKED_AT_ONCE_WORDS`]. Rust sets it from its own facts
    /// ([`crate::sharing_window::take_at_once`], the setup, the peers): the
    /// page sends nothing about it.
    pub long: bool,
}

/// An [`IpcError`] as a [`DecideError`]: both cross to the web view as
/// `{code, params}`.
pub(crate) fn decide(e: &IpcError) -> DecideError {
    let v = serde_json::to_value(e).unwrap_or_default();
    DecideError {
        code: v
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("internal")
            .to_owned(),
        params: v
            .get("params")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
    }
}

/// The check's failing line that does not stop the turn-on: a Hermes
/// share with no AI key yet runs until the key box asks for one (C44
/// part 2), as the app's own `needsFixing` reads it.
pub(crate) const KEY_NOT_SET: &str = "model_key_not_set";

/// Whether `share_setup::check`'s answer lets sharing start: no line
/// fails, other than [`KEY_NOT_SET`]. No lines at all is not a pass.
pub(crate) fn passed(checked: &Value) -> bool {
    if checked.get("ok") == Some(&Value::Bool(true)) {
        return true;
    }
    let Some(lines) = checked.get("checks").and_then(Value::as_array) else {
        return false;
    };
    !lines.is_empty()
        && lines.iter().all(|l| {
            l.get("status").and_then(Value::as_str) != Some("fail")
                || l.get("code").and_then(Value::as_str) == Some(KEY_NOT_SET)
        })
}

/// `{on: false}` with why the turn-on stopped before the install
/// ([`stop_for`]'s answer).
fn stopped(why: Value) -> Value {
    let mut v = json!({"on": false});
    if let (Some(o), Value::Object(w)) = (v.as_object_mut(), why) {
        o.extend(w);
    }
    v
}

/// The first turn-on's order, with its steps given (the command passes
/// the real ones; the tests count them).
///
/// A taken ID refuses first. A new setup asks, creates, checks; a set-up
/// place checks first, so that its subscription warning (G21) comes before
/// the question. When the check shows a subscription sign-in not yet
/// confirmed (`stop`, [`stop_for`]), the answer is `{on: false, own:
/// {providers}}` and NOTHING is installed; the window shows the subscription warning and
/// presses again, and that press asks again (Steerer's ruling A). The
/// install runs only after a yes in the same call and a check that
/// passed. `{on: true}`, or `{on: false, check}` with the check's answer
/// when it did not pass.
pub(crate) async fn turn_on<A, AF, C, CF, K, KF, O, I, IF>(
    facts: Facts,
    ask: A,
    create: C,
    check: K,
    stop: O,
    install: I,
) -> Result<Value, DecideError>
where
    A: FnOnce(Question) -> AF,
    AF: Future<Output = Answer>,
    C: FnOnce() -> CF,
    CF: Future<Output = Result<Value, DecideError>>,
    K: FnOnce() -> KF,
    KF: Future<Output = Result<Value, DecideError>>,
    O: FnOnce(&Value) -> Option<Value>,
    I: FnOnce() -> IF,
    IF: Future<Output = Result<(), DecideError>>,
{
    if !facts.set_up {
        match facts.taken {
            Taken::No => {}
            Taken::By(agent) => {
                let mut e = DecideError::code(AGENT_ID_TAKEN);
                e.params.insert("agent".to_owned(), Value::String(agent));
                return Err(e);
            }
            Taken::Unreadable => return Err(DecideError::code(OPENCLAW_UNREADABLE)),
        }
    }
    if facts.set_up && !facts.own_done {
        // A set-up place: the check, and the subscription warning it may
        // call for, before the question.
        let checked = check().await?;
        if !passed(&checked) {
            return Ok(json!({"on": false, "check": checked}));
        }
        if let Some(why) = stop(&checked) {
            return Ok(stopped(why));
        }
        if let Some(c) = ask(question(facts.paired, false, facts.long))
            .await
            .refusal()
        {
            return Err(DecideError::code(c));
        }
    } else {
        if let Some(c) = ask(question(facts.paired, facts.own_done, facts.long))
            .await
            .refusal()
        {
            return Err(DecideError::code(c));
        }
        if !facts.set_up {
            create().await?;
        }
        let checked = check().await?;
        if !passed(&checked) {
            return Ok(json!({"on": false, "check": checked}));
        }
        // Also on the second press: a provider the owner did not just
        // confirm stops it again.
        if let Some(why) = stop(&checked) {
            return Ok(stopped(why));
        }
    }
    install().await?;
    Ok(json!({"on": true}))
}

/// The subscription sign-ins `share_setup::check` found (G21): each
/// `subscription_login_warning` line's `provider`, a plain code or
/// `unknown`, sorted, each once.
pub(crate) fn subscription_providers(checked: &Value) -> Vec<String> {
    let mut out: Vec<String> = checked
        .get("checks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|l| l.get("code").and_then(Value::as_str) == Some(SUBSCRIPTION_CODE))
        .map(|l| {
            l.pointer("/params/provider")
                .and_then(Value::as_str)
                .filter(|p| {
                    (1..=40).contains(&p.len())
                        && p.chars()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                })
                .unwrap_or("unknown")
                .to_owned()
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Why turning sharing on stops before the install, from the check (G21,
/// Sam's choice B): `{own: {providers}}` when the program shared is
/// OpenClaw and [`own_due`], i.e. a subscription sign-in whose provider is
/// not yet in the record. The window shows Dee's warning ("Your friends'
/// cards will use your own account"), whose "Continue" presses again, and
/// that press asks again (Steerer's ruling A). Never for Hermes: its
/// shared agent runs only on the owner's key (`openrouter` or `custom`,
/// no credential pool), so a friend's card can't use a sign-in there.
pub(crate) fn stop_for(
    openclaw: bool,
    checked: &Value,
    recorded: Option<&[String]>,
) -> Option<Value> {
    if !openclaw {
        return None;
    }
    own_due(checked, recorded).map(|p| json!({"own": {"providers": p}}))
}

/// The check's code for a subscription sign-in (G21).
pub(crate) const SUBSCRIPTION_CODE: &str = "subscription_login_warning";

/// Whether the subscription warning is due (G21, as the app's
/// `needsConfirmation`): a subscription sign-in whose providers are not
/// all in the record. The providers to confirm, or `None`.
pub(crate) fn own_due(checked: &Value, recorded: Option<&[String]>) -> Option<Vec<String>> {
    let now = subscription_providers(checked);
    if now.is_empty() || recorded.is_some_and(|r| now.iter().all(|p| r.contains(p))) {
        None
    } else {
        Some(now)
    }
}

/// The providers the last answer asked the owner to confirm, for the
/// connector folder it was about. Only Rust sets it; the next press with
/// `own: true` writes it to the record (or goes on when the write fails,
/// as the old setup did) and takes it.
static PENDING: std::sync::Mutex<Option<(std::path::PathBuf, Vec<String>)>> =
    std::sync::Mutex::new(None);

fn pending() -> std::sync::MutexGuard<'static, Option<(std::path::PathBuf, Vec<String>)>> {
    PENDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether OpenClaw's own config already has [`SHARED_AGENT_ID`]. No
/// config file yet is [`Taken::No`]; one that can't be read is
/// [`Taken::Unreadable`] (refused).
async fn openclaw_taken(place: &Place) -> Taken {
    let home = place.home.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let env = |k: &str| std::env::var_os(k);
        let cwd = home.clone().unwrap_or_default();
        let lookup = batonly_connector::daemon::setup::Lookup {
            env: &env,
            cwd: &cwd,
            os_homedir: home.clone(),
        };
        // Not found: the create step says why, after the question.
        let Ok(found) = batonly_connector::daemon::setup::locate_openclaw(
            &lookup,
            batonly_connector::daemon::setup::Overrides::default(),
        ) else {
            return Taken::No;
        };
        match std::fs::read_to_string(&found.config_path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Taken::No,
            Err(_) => Taken::Unreadable,
            Ok(text) => {
                match batonly_connector::runtime::openclaw::shared_config::config_agent_with_id(
                    &text,
                    SHARED_AGENT_ID,
                ) {
                    Ok(None) => Taken::No,
                    Ok(Some(agent)) => Taken::By(agent),
                    Err(_) => Taken::Unreadable,
                }
            }
        }
    })
    .await
    .unwrap_or(Taken::Unreadable)
}

/// [`NOTHING_READY`] with the program found but not ready, if any:
/// OpenClaw when `share_detect` says anything of it, else Hermes.
pub(crate) fn nothing_ready(detected: &Value) -> DecideError {
    let mut e = DecideError::code(NOTHING_READY);
    let found = |k: &str| detected.get(k).is_some_and(|v| !v.is_null());
    let runtime = if boxed_needs_finish(detected) {
        Some("boxed")
    } else if found("openclaw") {
        Some("openclaw")
    } else if found("hermes") {
        Some("hermes")
    } else {
        None
    };
    if let Some(r) = runtime {
        e.params
            .insert("runtime".to_owned(), Value::String(r.to_owned()));
        let choice = match r {
            "openclaw" => RuntimeChoice::Openclaw,
            "boxed" => RuntimeChoice::Boxed,
            _ => RuntimeChoice::Hermes,
        };
        say_not_found(&mut e, detected, choice);
    }
    e
}

/// "Show these settings" on "Sharing can't start yet" (item 895, Steerer's
/// (ii)): the main window comes to the front on "Is everything ready?"
/// (`ShareAgain` at its check, `Target::ShareCheck`), which offers
/// "Remove them…" for the OpenClaw settings the doctor refuses. The
/// removal there asks its own question (`share_openclaw_remove_defaults`,
/// `main` only) before anything changes. `sharing` only; no input; opens a
/// page and changes nothing.
///
/// # Errors
///
/// `wrong_window`.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn sharing_show_check<R: tauri::Runtime>(webview: tauri::Webview<R>) -> Result<(), IpcError> {
    windows::require(&webview, Window::Sharing)?;
    crate::background::open(webview.app_handle(), crate::notices::Target::ShareCheck);
    Ok(())
}

/// "Continue" on the box setup prompt ("Set up sharing once"): the main
/// window opens on the setup screen so the owner can finish a legacy setup
/// record. `sharing` only; opens a page and changes nothing.
///
/// # Errors
///
/// `wrong_window`.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn sharing_show_box_setup<R: tauri::Runtime>(
    webview: tauri::Webview<R>,
) -> Result<(), IpcError> {
    windows::require(&webview, Window::Sharing)?;
    crate::background::open(webview.app_handle(), crate::notices::Target::BoxSetup);
    Ok(())
}

/// Item 895 (Dee): OpenClaw's settings are on this computer but its
/// program was found nowhere Batonly looks (`problem: program_not_found`).
/// `{why: "program_not_found"}`, so the page says "Batonly can't find
/// OpenClaw" rather than "OpenClaw isn't set up yet". Hermes has no such
/// state: it is reported only once its program is found.
///
/// A0b (#68): for a version Batonly does not support, `{version_problem}`
/// (and `{version}`, when read) go with it, so the page shows Dee's words
/// for that version in place of "isn't set up yet".
fn say_not_found(e: &mut DecideError, detected: &Value, r: RuntimeChoice) {
    let key = name(r);
    let not_found = r == RuntimeChoice::Openclaw
        && detected
            .pointer("/openclaw/problem")
            .and_then(Value::as_str)
            == Some("program_not_found");
    if not_found {
        e.params.insert(
            "why".to_owned(),
            Value::String("program_not_found".to_owned()),
        );
    }
    let Some(entry) = detected.get(key).filter(|v| !v.is_null()) else {
        return;
    };
    if let Some(p) = share_setup::version_problem_for(key, entry) {
        e.params
            .insert("version_problem".to_owned(), Value::String(p.to_owned()));
        if let Some(v) = entry.get("version").and_then(Value::as_str) {
            e.params
                .insert("version".to_owned(), Value::String(v.to_owned()));
        }
    }
}

/// The place the check step is given (item 895, Tess's finding 5). The one
/// read before the press says "not set up" on a computer where the setup
/// is made by this very press, and `share_setup::check` refuses such a
/// place (`share_not_set_up`) without running the doctor: so after a
/// create the place is read again. A place set up before the press is
/// used as it is.
pub(crate) fn place_for_check(
    before: Place,
    again: impl FnOnce() -> Result<Place, IpcError>,
) -> Result<Place, IpcError> {
    if before.set_up { Ok(before) } else { again() }
}

/// "Share your agent"'s line about the program (C44 part 2b,
/// [`programs`]): `{shares, other}` or null. Null as well once sharing is
/// set up on this computer (`share_setup::locate`'s `set_up`, the test
/// [`share_setup::create`] refuses on), so the link shows only while
/// sharing has never been set up. Reads only, but starts the two programs'
/// version checks, so behind the Terms gate as `share_detect` is. The
/// `sharing` window only.
///
/// # Errors
///
/// `wrong_window`, `terms_not_accepted`, and `share_detect`'s codes
/// (`share_detect_busy` while another detection runs).
#[tauri::command]
pub async fn sharing_programs<R: tauri::Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Value, IpcError> {
    windows::require(&webview, Window::Sharing)?;
    crate::terms::require(&app)?;
    let place = share_setup::locate()?;
    if place.set_up {
        return Ok(Value::Null);
    }
    let detected = share_setup::detect(Some(&place)).await?;
    Ok(programs(&detected))
}

/// "Turn sharing on" on "Share your agent" (C44 part 3b): the `sharing`
/// window only, behind the Terms gate. `program` (C44 part 2b): the
/// program the owner chose with "Share your … agent instead"; it counts
/// only while no setup exists, and only if still ready ([`pick_for`]).
/// C108: the first press after the window was opened by "Turn sharing on"
/// in the main window or the tray (`sharing_window::take_at_once`) may
/// take the longer text ([`long_text`]); it changes only the text, never
/// what is asked or done, and the page sends nothing about it. `own`: the
/// press is the subscription warning's Continue (G21); it counts only for the providers
/// Rust itself asked about in its last answer, which are written to the
/// record only after this press's yes and a passing check. `ownSaved:
/// false` in the answer when that write failed (the screen says Batonly
/// will ask again).
// #1842's step lines made it longer; the steps read best in one place.
#[allow(clippy::too_many_lines)]
#[tauri::command]
pub async fn sharing_turn_on<R: tauri::Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    approvals: tauri::State<'_, Arc<Approvals>>,
    shown: tauri::State<'_, Arc<Shown>>,
    own: bool,
    program: Option<RuntimeChoice>,
) -> Result<Value, DecideError> {
    windows::require(&webview, Window::Sharing)?;
    // C108: taken first, so any press (asked or refused) uses it up.
    let at_once = crate::sharing_window::take_at_once(&app);
    crate::terms::require(&app).map_err(|e| decide(&e))?;
    // #1842 (Tess, Windows 11: a turn-on that failed after 60 to 100 s with
    // nothing in app.log): every step goes to app.log, with its time.
    let started = std::time::Instant::now();
    let step = |what: &str| connector_service::turn_on_step(started, what);
    step("started");
    let place = share_setup::locate()
        .map_err(|e| decide(&e))
        .inspect_err(|e| step(&format!("ended: {}", e.code)))?;
    // The providers the owner confirmed on the screen Rust asked for, if
    // this press is its Continue. Written to the record only after this
    // press's yes (a Cancel keeps nothing).
    let confirmed = match pending().take() {
        Some((dir, providers)) if own && place.set_up && dir == place.dir => Some(providers),
        _ => None,
    };
    let own_saved = std::sync::atomic::AtomicBool::new(true);
    let runtime = if place.set_up {
        None
    } else {
        let detected = share_setup::detect(Some(&place))
            .await
            .map_err(|e| decide(&e))
            .inspect_err(|e| step(&format!("ended: {}", e.code)))?;
        // The owner's choice counts only here, before any setup exists: a
        // set-up place keeps its program (Steerer's ruling B).
        Some(pick_for(&detected, program).inspect_err(|e| step(&format!("ended: {}", e.code)))?)
    };
    let facts = Facts {
        set_up: place.set_up,
        taken: if runtime == Some(RuntimeChoice::Openclaw) {
            openclaw_taken(&place).await
        } else {
            Taken::No
        },
        paired: place.set_up && connector_service::anybody_paired(&place.dir),
        own_done: confirmed.is_some(),
        // C108 (Dee): the longer text only for an owner who never set sharing
        // up; "never" as far as Rust can tell: no setup and nobody paired.
        long: long_text(
            at_once,
            place.set_up,
            connector_service::anybody_paired(&place.dir),
        ),
    };
    // Sam's choice B: the warning is for OpenClaw only (see `stop_for`).
    let openclaw = match runtime {
        Some(r) => r == RuntimeChoice::Openclaw,
        None => crate::ai_key::runtime_of(&place) == json!("openclaw"),
    };
    let dir = place.dir.clone();
    let (for_create, for_check) = (place.clone(), place);
    let mut r = turn_on(
        facts,
        |q| async {
            step("asking");
            let a = confirm::ask(&app, q).await;
            step(if matches!(a, Answer::Yes) {
                "answered yes"
            } else {
                "not answered yes"
            });
            a
        },
        || async move {
            step("creating the setup");
            let runtime = runtime.ok_or_else(|| DecideError::code(NOTHING_READY))?;
            let args = CreateArgs {
                runtime,
                agent: SHARED_AGENT_ID.to_owned(),
            };
            // Asked already, above: the setup asks nothing more.
            share_setup::create(for_create, args, Kept::app(), |_| async { Answer::Yes })
                .await
                .map_err(|e| decide(&e))
                .inspect(|_| step("setup created"))
                .inspect_err(|e| step(&e.code))
        },
        || async move {
            step("checking");
            let place = place_for_check(for_check, share_setup::locate).map_err(|e| decide(&e))?;
            share_setup::check(place)
                .await
                .map_err(|e| decide(&e))
                .inspect(|_| step("checked"))
                .inspect_err(|e| step(&e.code))
        },
        |checked| {
            let mut recorded = crate::own_devices::read(&dir).map(|r| r.providers);
            if let Some(c) = &confirmed {
                recorded
                    .get_or_insert_with(Vec::new)
                    .extend(c.iter().cloned());
            }
            let why = stop_for(openclaw, checked, recorded.as_deref());
            if let Some(p) = why
                .as_ref()
                .and_then(|w| w.pointer("/own/providers"))
                .and_then(Value::as_array)
            {
                let p = p
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                *pending() = Some((dir.clone(), p));
            }
            why
        },
        || async {
            // A record that can't be written never stops sharing; the
            // window says Batonly will ask again (as the old setup did).
            if let Some(p) = &confirmed {
                let ok =
                    crate::own_devices::write(&dir, p, None, crate::own_devices::now()).is_ok();
                own_saved.store(ok, std::sync::atomic::Ordering::Relaxed);
            }
            step("installing");
            connector_service::install_after_turn_on(&app, &approvals, &shown)
                .await
                .map(|_| ())
        },
    )
    .await
    .inspect_err(|e| step(&format!("ended: {}", e.code)))?;
    step(if r["on"] == Value::Bool(true) {
        "ended: on"
    } else {
        "ended: not on"
    });
    if !own_saved.load(std::sync::atomic::Ordering::Relaxed) {
        r["ownSaved"] = Value::Bool(false);
    }
    Ok(r)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod program_tests;

#[cfg(test)]
mod show_check_tests;

#[cfg(test)]
mod not_found_tests;

#[cfg(test)]
mod first_setup_tests;

/// C108's question at once, in its own file.
#[cfg(test)]
mod at_once_tests;
