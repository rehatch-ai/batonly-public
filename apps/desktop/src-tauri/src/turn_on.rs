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
use crate::connector_service::{self, BACK_ON_NOBODY_WORDS, BACK_ON_TITLE, Shown};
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

/// C108 (#1869, Dee 16 Dec): the question's text when it is asked at once,
/// without "Share your agent"'s own press, for an owner who never set
/// sharing up: they have not read that screen's line about sharing in the
/// background, so the question says it.
pub(crate) const ASKED_AT_ONCE_WORDS: &str = "People you invite can ask your agent for help. \
     Batonly keeps sharing while this window is closed and after you restart the computer.";

/// The question of the first turn-on (item 2456): "Turn sharing on?". Asked
/// once, with the same short text whether or not anybody was paired before.
/// Asked at once for an owner who never set sharing up (`long`, C108), it
/// says the background line too ([`ASKED_AT_ONCE_WORDS`]).
pub(crate) fn question(long: bool) -> Question {
    let message = if long {
        ASKED_AT_ONCE_WORDS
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
        RuntimeChoice::Boxed => false,
    }
}

/// The program to share, from `share_detect`'s answer: the first ready
/// one in the fixed order, OpenClaw then Hermes (as `PROGRAM_ORDER` and
/// `canShare` in the app).
pub(crate) fn pick(detected: &Value) -> Option<RuntimeChoice> {
    // A paused setup must never silently switch to another agent.
    if boxed_paused(detected) {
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

/// Both completed and legacy setup records belong to the paused runtime.
fn boxed_paused(detected: &Value) -> bool {
    detected.get("boxed").is_some_and(Value::is_object)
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
    if boxed_paused(detected) {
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
    /// Somebody was let in before (C108's longer text is only for a first setup).
    pub paired: bool,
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

/// The first turn-on's order, with its steps given (the command passes
/// the real ones; the tests count them).
///
/// A taken ID refuses first. A new setup asks once, creates, checks; a
/// set-up place checks first, then asks once. The install runs only after a
/// yes and a check that passed. `{on: true}`, or `{on: false, check}` with
/// the check's answer when it did not pass.
pub(crate) async fn turn_on<A, AF, C, CF, K, KF, I, IF>(
    facts: Facts,
    ask: A,
    create: C,
    check: K,
    install: I,
) -> Result<Value, DecideError>
where
    A: FnOnce(Question) -> AF,
    AF: Future<Output = Answer>,
    C: FnOnce() -> CF,
    CF: Future<Output = Result<Value, DecideError>>,
    K: FnOnce() -> KF,
    KF: Future<Output = Result<Value, DecideError>>,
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
    if facts.set_up {
        // A set-up place checks before it asks.
        let checked = check().await?;
        if !passed(&checked) {
            return Ok(json!({"on": false, "check": checked}));
        }
        if let Some(c) = ask(question(facts.long)).await.refusal() {
            return Err(DecideError::code(c));
        }
    } else {
        if let Some(c) = ask(question(facts.long)).await.refusal() {
            return Err(DecideError::code(c));
        }
        create().await?;
        let checked = check().await?;
        if !passed(&checked) {
            return Ok(json!({"on": false, "check": checked}));
        }
    }
    install().await?;
    Ok(json!({"on": true}))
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
    let runtime = if boxed_paused(detected) {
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
/// what is asked or done, and the page sends nothing about it. The system
/// box is asked once; nothing asks a second question.
// #1842's step lines made it longer; the steps read best in one place.
#[allow(clippy::too_many_lines)]
#[tauri::command]
pub async fn sharing_turn_on<R: tauri::Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    approvals: tauri::State<'_, Arc<Approvals>>,
    shown: tauri::State<'_, Arc<Shown>>,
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
    let runtime = if place.set_up {
        // A saved connector keeps its own runtime, even with a separate
        // box setup on disk. Refuse a boxed restart before the dialog.
        use batonly_connector::daemon::{self, config::RuntimeConfig};
        if daemon::ConnectorConfig::load(&daemon::config_path(&place.dir))
            .is_ok_and(|cfg| matches!(cfg.runtime, RuntimeConfig::Boxed {}))
        {
            return Err(nothing_ready(&json!({"boxed": {}})));
        }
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
        // C108 (Dee): the longer text only for an owner who never set sharing
        // up; "never" as far as Rust can tell: no setup and nobody paired.
        long: long_text(
            at_once,
            place.set_up,
            connector_service::anybody_paired(&place.dir),
        ),
    };
    let (for_create, for_check) = (place.clone(), place);
    let r = turn_on(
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
        || async {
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
