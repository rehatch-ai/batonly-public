//! "Share an agent from this computer": the app's setup commands (Phase 2B,
//! epic #1191; ui-contract § 5.10): `share_key_save`, `share_check` and
//! `share_detect` (G8 #1178; the detection itself is G2's). The setup
//! itself ([`create`]) runs only from `turn_on::sharing_turn_on` (C44).
//!
//! - **Nothing comes from the window but a choice and the key's value.** No
//!   path, no `confirmed`, no file text: the arguments are typed and refuse
//!   unknown fields; the folder is the one the connector itself uses
//!   ([`batonly_connector::discovery::find_connector`]), never the app's
//!   own; every write is asked in a system dialog Rust builds from state it
//!   read, and runs only on its yes.
//! - **Everything in-process.** The setup is the library's
//!   ([`batonly_connector::daemon::setup::init_connector`]), so it works with
//!   no `batonly` on the `PATH`.
//! - **The key** comes through the window once, as A's OpenRouter key does
//!   (`billing.rs`; threat-model R17), is checked, written to an owner-only
//!   file (G3) and wiped; the config names the file (`api_key_file`).
//!   It reaches no log, event or answer.
//! - All four are behind the beta-terms gate: the two reads start the
//!   agent programs, and `share_check` also reaches the relay (G14E-S1).

use std::future::Future;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::AppHandle;
use zeroize::Zeroizing;

use batonly_connector::daemon::setup::{InitRequest, InitRuntime, Lookup, NextStep, Overrides};
use batonly_connector::daemon::{self, doctor};

use crate::billing::IpcError;
use crate::confirm::{self, Answer, Question};
use crate::windows::{self, Window};

/// The refusal of a command that is registered and not built yet.
#[cfg(test)]
pub(crate) fn not_built() -> IpcError {
    IpcError::new("not_built")
}

/// A stub that is behind the terms gate: the gate first, then `not_built`.
#[cfg(test)]
pub(crate) fn gated_not_built<R: tauri::Runtime>(app: &AppHandle<R>) -> Result<Value, IpcError> {
    crate::terms::require(app)?;
    Err(not_built())
}

/// This module's own codes (errors.md § Share setup codes).
pub(crate) mod code {
    pub const ALREADY_SET_UP: &str = "share_already_set_up";
    pub const NOT_SET_UP: &str = batonly_connector::friends_key::code::NOT_SET_UP;
    pub const OUTSIDE_PROFILE: &str = batonly_connector::friends_key::code::OUTSIDE_PROFILE;
    // Set by the connector's key module (C102); named here for errors.md.
    #[cfg_attr(not(test), allow(dead_code))]
    pub const NOT_HERMES: &str = batonly_connector::friends_key::code::NOT_HERMES;
    // Set by the connector's key module (C102); named here for errors.md.
    #[cfg_attr(not(test), allow(dead_code))]
    pub const CONFIG_CHANGED: &str = batonly_connector::friends_key::code::CONFIG_CHANGED;
    // Set by the connector's key module (C102); named here for errors.md.
    #[cfg_attr(not(test), allow(dead_code))]
    pub const KEY_EMPTY: &str = batonly_connector::friends_key::code::KEY_EMPTY;
    // Set by the connector's key module (C102); named here for errors.md.
    #[cfg_attr(not(test), allow(dead_code))]
    pub const KEY_BAD_FORMAT: &str = batonly_connector::friends_key::code::KEY_BAD_FORMAT;
    // Set by the connector's key module (C102); named here for errors.md.
    #[cfg_attr(not(test), allow(dead_code))]
    pub const KEY_WRITE_FAILED: &str = batonly_connector::friends_key::code::KEY_WRITE_FAILED;
    /// C16 part 3: an OpenClaw setup on Windows, where friends' copies are
    /// not available yet (`per_requester_windows_acl`, #668); nothing
    /// written, the key not sent. The app shows no key box there.
    // Set by the connector's key module (C102); named here for errors.md.
    #[cfg_attr(not(test), allow(dead_code))]
    pub const AI_KEY_NO_COPIES: &str = batonly_connector::friends_key::code::AI_KEY_NO_COPIES;
    /// C16: not an OpenRouter key, or OpenRouter refused it; nothing written.
    pub const AI_KEY_REFUSED: &str = batonly_connector::friends_key::code::AI_KEY_REFUSED;
    /// C16: "Remove key" could not remove the key file; it is still there.
    // Set by the connector's key module (C102); named here for errors.md.
    #[cfg_attr(not(test), allow(dead_code))]
    pub const AI_KEY_REMOVE_FAILED: &str =
        batonly_connector::friends_key::code::AI_KEY_REMOVE_FAILED;
    // Set by the connector's key module (C102); named here for errors.md.
    #[cfg_attr(not(test), allow(dead_code))]
    pub const CONFIG_INVALID: &str = batonly_connector::friends_key::code::CONFIG_INVALID;
    pub const DETECT_BUSY: &str = "share_detect_busy";
    pub const CHECK_BUSY: &str = "share_check_busy";
    pub const CHECK_TIMEOUT: &str = "share_check_timeout";
    /// #1351: the OpenClaw program the screen offered no longer passes its
    /// check (gone, changed, or no usable Node any more).
    pub const OPENCLAW_CHANGED: &str = "share_openclaw_changed";
    /// #1516: the check does not refuse only OpenClaw's onboard defaults
    /// (any more): nothing is offered, nothing was changed.
    pub const DEFAULTS_NOT_REMOVABLE: &str = "share_defaults_not_removable";
    /// #1516: removing them failed (the backup, OpenClaw's command, or a
    /// setting still there after it).
    pub const DEFAULTS_REMOVE_FAILED: &str = "share_defaults_remove_failed";
    /// #1516: removing them failed and OpenClaw's settings file could not
    /// be put back as it was; param `backup`, the backup taken first, which
    /// `share_openclaw_restore_settings` puts back.
    pub const DEFAULTS_NOT_RESTORED: &str = "share_defaults_not_restored";
    /// #1516: putting the file back from that backup failed; params `cause`
    /// (`disk_full`, `not_allowed` or `other`) and `copy` (where the copy
    /// is, when known).
    pub const RESTORE_FAILED: &str = "share_restore_failed";
    /// C61: putting back what sharing changed on the owner's own OpenClaw
    /// agents failed again (`share_openclaw_put_back`); params `cause`
    /// (`disk_full`, `not_allowed` or `other`) and `copy` (the newest copy of
    /// the settings file, when there is one).
    pub const PUT_BACK_FAILED: &str = "share_put_back_failed";
    pub const INTERNAL: &str = "internal";
    #[cfg(test)]
    pub const ALL: &[&str] = &[
        ALREADY_SET_UP,
        NOT_SET_UP,
        OUTSIDE_PROFILE,
        NOT_HERMES,
        CONFIG_CHANGED,
        KEY_EMPTY,
        KEY_BAD_FORMAT,
        KEY_WRITE_FAILED,
        AI_KEY_NO_COPIES,
        AI_KEY_REFUSED,
        AI_KEY_REMOVE_FAILED,
        CONFIG_INVALID,
        DETECT_BUSY,
        CHECK_BUSY,
        CHECK_TIMEOUT,
        OPENCLAW_CHANGED,
        DEFAULTS_NOT_REMOVABLE,
        DEFAULTS_REMOVE_FAILED,
        DEFAULTS_NOT_RESTORED,
        RESTORE_FAILED,
        PUT_BACK_FAILED,
    ];
}

/// The runtime the person picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuntimeChoice {
    Openclaw,
    Hermes,
    Boxed,
}

/// What [`create`] takes: a choice and a name. Unknown fields are
/// refused, so a payload cannot carry a path or a `confirmed`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct CreateArgs {
    pub runtime: RuntimeChoice,
    /// The shared agent's id (the library checks it: letters, digits, `-`),
    /// the one the connector's config names. It is not the name a person who
    /// is asked sees (#1182): the screens must not pass that name here.
    pub agent: String,
}

/// What `share_key_save` takes: the key's value and nothing else.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyArgs {
    pub key: String,
}

/// Where the connector's folder is and what is known about this computer,
/// read by the command and handed to the logic (tests give their own).
#[derive(Debug, Clone)]
pub(crate) struct Place {
    pub dir: PathBuf,
    pub set_up: bool,
    pub home: Option<PathBuf>,
}

/// The connector's folder as the connector itself finds it.
pub(crate) fn locate() -> Result<Place, IpcError> {
    use batonly_connector::discovery::{DiscoveryEnv, find_connector};
    let home = std::env::home_dir();
    match find_connector(&DiscoveryEnv::from_process()) {
        Ok(f) => Ok(Place {
            dir: f.dir,
            set_up: f.set_up,
            home,
        }),
        Err(e) => {
            let mut err = IpcError::new(e.code);
            for (k, v) in e.params {
                err = err.with(&k, v);
            }
            Err(err)
        }
    }
}

/// CN-15: the data folder must be inside the user's profile
/// ([`batonly_connector::friends_key::inside_profile`], one rule for the app
/// and the terminal).
fn inside_profile(dir: &Path, home: Option<&Path>) -> bool {
    batonly_connector::friends_key::inside_profile(dir, home)
}

/// A code shared with the connector's key module, as the app's error.
impl From<&'static str> for IpcError {
    fn from(code: &'static str) -> Self {
        IpcError::new(code)
    }
}

fn refused(c: &'static str) -> IpcError {
    IpcError::new(c)
}

fn asked(a: Answer) -> Result<(), IpcError> {
    match a.refusal() {
        None => Ok(()),
        Some(c) => Err(IpcError::new(c)),
    }
}

/// [`create`]'s question, in Dee's words (C48): nothing more than the
/// setup itself. What sharing changes in the owner's own OpenClaw is said
/// once, under "Copy invite link" (`sharingChanges.ts`), not here.
fn create_question(
    _place: &Place,
    _runtime: RuntimeChoice,
    _shown: Option<&batonly_connector::daemon::setup::OpenClawSetup>,
) -> Question {
    Question {
        target: "share_create".to_owned(),
        title: "Set up sharing?",
        message: "Set up sharing from this computer?".to_owned(),
        yes: "Set up",
    }
}

fn next_code(n: NextStep) -> &'static str {
    match n {
        NextStep::SetUpOpenclaw => "set_up_openclaw",
        NextStep::InstallHermes => "install_hermes",
        NextStep::HermesModelKey => "hermes_model_key",
        NextStep::NameTheAgent => "name_the_agent",
        NextStep::Check => "check",
        NextStep::Start => "start",
    }
}

/// What the setup screen keeps between its commands: the Hermes choice
/// (and its one-at-a-time flag) and the OpenClaw program offered. The app
/// has one copy ([`Kept::app`]), which its commands use; [`create`] and
/// [`detect_with`] are handed theirs, so each test makes its own and no
/// test sees another's (#1374).
#[derive(Default)]
pub(crate) struct Kept {
    pub(crate) hermes: crate::share_hermes::Choice,
    pub(crate) openclaw: crate::share_openclaw::Offered,
}

impl Kept {
    /// The app's one copy.
    pub(crate) fn app() -> &'static Self {
        static APP: Kept = Kept {
            hermes: crate::share_hermes::Choice::new(),
            openclaw: crate::share_openclaw::Offered::new(),
        };
        &APP
    }
}

/// Create the connector's setup for `args` in `place`, after the dialog.
/// `{runtime, openclawFound?, next: [codes]}`: codes and values only, no path.
pub(crate) async fn create<F, Fut>(
    place: Place,
    args: CreateArgs,
    kept: &Kept,
    ask: F,
) -> Result<Value, IpcError>
where
    F: FnOnce(Question) -> Fut,
    Fut: Future<Output = Answer>,
{
    if place.set_up {
        return Err(refused(code::ALREADY_SET_UP));
    }
    if !inside_profile(&place.dir, place.home.as_deref()) {
        return Err(refused(code::OUTSIDE_PROFILE));
    }
    // OpenClaw is looked up before the dialog, so the person is shown which
    // settings file and gateway they agree to, and what is written is that.
    let shown = if args.runtime == RuntimeChoice::Openclaw {
        let home = place.home.clone();
        let found = tauri::async_runtime::spawn_blocking(move || {
            let env = |k: &str| std::env::var_os(k);
            let cwd = home.clone().unwrap_or_default();
            let lookup = Lookup {
                env: &env,
                cwd: &cwd,
                os_homedir: home.clone(),
            };
            batonly_connector::daemon::setup::locate_openclaw(&lookup, Overrides::default())
        })
        .await
        .map_err(|_| IpcError::new(code::INTERNAL))?;
        Some(found.map_err(|_| IpcError::new("init_openclaw_lookup"))?)
    } else {
        None
    };
    asked(ask(create_question(&place, args.runtime, shown.as_ref())).await)?;
    // Hermes: the program the setup screen offered or the person picked,
    // checked again now, goes into the file the setup creates (#1342).
    let hermes_bin = if args.runtime == RuntimeChoice::Hermes {
        crate::share_hermes::setup_program(&kept.hermes, daemon::config_path(&place.dir)).await?
    } else {
        None
    };
    // OpenClaw on macOS (#1351): the program the screen offered and its
    // Node, checked again now, go into the file the setup creates.
    let (openclaw_bin, node_bin) = if args.runtime == RuntimeChoice::Openclaw {
        crate::share_openclaw::setup_paths(&kept.openclaw)
            .await?
            .map_or((None, None), |(p, n)| (Some(p), n))
    } else {
        (None, None)
    };
    let CreateArgs { runtime, agent } = args;
    let init_runtime = match runtime {
        RuntimeChoice::Openclaw => InitRuntime::Openclaw,
        RuntimeChoice::Hermes => InitRuntime::Hermes,
        RuntimeChoice::Boxed => InitRuntime::Boxed,
    };
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let env = |k: &str| std::env::var_os(k);
        // The app has no useful working folder; relative paths are taken
        // against the home.
        let cwd = place.home.clone().unwrap_or_default();
        let lookup = Lookup {
            env: &env,
            cwd: &cwd,
            os_homedir: place.home.clone(),
        };
        batonly_connector::daemon::setup::init_connector(
            &InitRequest {
                data_dir: &place.dir,
                runtime: init_runtime,
                agent: &agent,
                gateway_url: shown.as_ref().map(|f| f.gateway_url.as_str()),
                openclaw: Overrides {
                    config_path: shown.as_ref().map(|f| f.config_path.as_path()),
                    state_dir: shown.as_ref().and_then(|f| f.state_dir.as_deref()),
                },
                hermes_bin: hermes_bin.as_deref(),
                openclaw_bin: openclaw_bin.as_deref(),
                node_bin: node_bin.as_deref(),
            },
            &lookup,
        )
    })
    .await
    .map_err(|_| IpcError::new(code::INTERNAL))?;
    match outcome {
        Ok(o) => Ok(json!({
            "runtime": match runtime {
                RuntimeChoice::Openclaw => "openclaw",
                RuntimeChoice::Hermes => "hermes",
                RuntimeChoice::Boxed => "boxed",
            },
            "openclawFound": o.found.is_some(),
            "next": o.next.into_iter().map(next_code).collect::<Vec<_>>(),
        })),
        Err(e) => Err(IpcError::new(init_code(e.code()))),
    }
}

/// The library's `init_*` codes are `'static` and already stable.
fn init_code(c: &'static str) -> &'static str {
    c
}

use batonly_connector::runtime::openclaw::onboard_defaults::{
    Offer, RemoveDefaultsError, RestoreError,
};

/// `share_openclaw_remove_defaults`'s question (#1516), in Dee's words
/// ([`batonly_connector::runtime::openclaw::onboard_defaults::question`],
/// which the terminal step of C72 asks too).
fn defaults_question(settings: &[String]) -> Question {
    let q = batonly_connector::runtime::openclaw::onboard_defaults::question(settings);
    Question {
        target: "share_openclaw_remove_defaults".to_owned(),
        title: q.title,
        message: q.message,
        yes: "Remove",
    }
}

/// Remove what OpenClaw's own setup left that the check refuses (#1516),
/// after the dialog; the window then checks again. Only what `offer` says
/// ([`batonly_connector::runtime::openclaw::onboard_defaults::offer`]: the
/// Codex entry with Codex not installed, `tools.profile` exactly "full",
/// nothing else refused); nothing is changed before the yes, and `remove`
/// judges the file again and takes an owner-only backup first.
/// `{removed: [names]}`.
pub(crate) async fn remove_defaults<O, R, RFut, F, Fut>(
    offer: O,
    remove: R,
    ask: F,
) -> Result<Value, IpcError>
where
    O: Future<Output = Result<Offer, RemoveDefaultsError>>,
    R: FnOnce(Vec<String>) -> RFut,
    RFut: Future<Output = Result<(), RemoveDefaultsError>>,
    F: FnOnce(Question) -> Fut,
    Fut: Future<Output = Answer>,
{
    let Ok(Offer::Remove(settings)) = offer.await else {
        return Err(refused(code::DEFAULTS_NOT_REMOVABLE));
    };
    asked(ask(defaults_question(&settings)).await)?;
    match remove(settings.clone()).await {
        Ok(()) => Ok(json!({"removed": settings})),
        Err(RemoveDefaultsError::Changed) => Err(refused(code::DEFAULTS_NOT_REMOVABLE)),
        // The connector's log has why (`openclaw_defaults::Shared::remove`).
        Err(RemoveDefaultsError::NotRestored { backup, .. }) => {
            Err(IpcError::new(code::DEFAULTS_NOT_RESTORED).with("backup", backup))
        }
        Err(_) => Err(IpcError::new(code::DEFAULTS_REMOVE_FAILED)),
    }
}

/// `share_openclaw_restore_settings`'s question (#1516).
fn restore_question() -> Question {
    Question {
        target: "share_openclaw_restore_settings".to_owned(),
        title: "Put your OpenClaw settings back?",
        message: "Batonly puts back its copy of your OpenClaw settings from before the removal."
            .to_owned(),
        yes: "Put them back",
    }
}

/// What `share_openclaw_restore_settings` takes: the backup a failed
/// removal named (`share_defaults_not_restored`'s `backup`), nothing else.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreArgs {
    pub backup: String,
}

/// Put OpenClaw's settings file back from the backup a failed removal took
/// (#1516), after the dialog. `ours` says whether the backup is a removal's
/// backup of the shared OpenClaw's config: anything else is refused before
/// any question. `{restored: true}`.
pub(crate) async fn restore_settings<R, F, Fut>(
    ours: bool,
    restore: R,
    ask: F,
) -> Result<Value, IpcError>
where
    R: FnOnce() -> Result<(), RestoreError> + Send + 'static,
    F: FnOnce(Question) -> Fut,
    Fut: Future<Output = Answer>,
{
    if !ours {
        return Err(refused(code::RESTORE_FAILED).with("cause", "other"));
    }
    asked(ask(restore_question()).await)?;
    let done = tauri::async_runtime::spawn_blocking(restore)
        .await
        .map_err(|_| IpcError::new(code::INTERNAL))?;
    let failed = |cause: &str, copy: Option<&Path>| {
        let e = IpcError::new(code::RESTORE_FAILED).with("cause", cause);
        match copy {
            Some(c) => e.with("copy", c.display().to_string()),
            None => e,
        }
    };
    match done {
        Ok(()) => Ok(json!({"restored": true})),
        Err(RestoreError::DiskFull { copy }) => Err(failed("disk_full", Some(&copy))),
        Err(RestoreError::NotAllowed { copy }) => Err(failed("not_allowed", Some(&copy))),
        Err(RestoreError::Other { copy, .. }) => Err(failed("other", copy.as_deref())),
        Err(RestoreError::NotOurs) => Err(failed("other", None)),
    }
}

/// "Put them back" (C61; Dee, 14 Dec): put back what sharing changed on the
/// owner's own OpenClaw agents, after a put-back at the stop failed. No
/// question (it only gives the owner's own settings back, with sharing
/// off). `{put_back: true}`; else [`code::PUT_BACK_FAILED`] with the cause
/// in a word and, when there is one, where the copy is (for the line only).
pub(crate) async fn put_back_now<P, Fut>(put_back: P) -> Result<Value, IpcError>
where
    P: FnOnce() -> Fut,
    Fut: Future<Output = Result<(), PutBackError>>,
{
    use batonly_connector::runtime::openclaw::put_back::FailCause;
    match put_back().await {
        Ok(()) => Ok(json!({"put_back": true})),
        Err(e) => {
            let cause = match e.cause {
                FailCause::DiskFull => "disk_full",
                FailCause::NotAllowed => "not_allowed",
                FailCause::Running | FailCause::Other => "other",
            };
            let err = IpcError::new(code::PUT_BACK_FAILED).with("cause", cause);
            Err(match e.copy {
                Some(c) => err.with("copy", c.display().to_string()),
                None => err,
            })
        }
    }
}

use batonly_connector::runtime::openclaw::put_back::PutBackError;

/// The name the key file has inside the connector's folder.
#[cfg(test)]
pub(crate) use batonly_connector::friends_key::KEY_FILE;

/// OpenRouter's read of the key it is called with (`GET`, the key as the
/// bearer): an answer about the key, nothing changed. Fixed in the
/// connector's key module, which the terminal uses too.
const OPENROUTER_KEY_URL: &str = batonly_connector::friends_key::OPENROUTER_KEY_URL;

/// How long the key's check with OpenRouter may take before the key is
/// saved unchecked.
const KEY_CHECK_WITHIN: std::time::Duration = batonly_connector::friends_key::KEY_CHECK_WITHIN;

/// What OpenRouter said of a key.
pub(crate) use batonly_connector::friends_key::{Accepts, accepts_of};

/// Ask OpenRouter whether it accepts `key`: one `GET` over `https`, no
/// redirect followed, within [`KEY_CHECK_WITHIN`]. The key goes only to
/// OpenRouter, as the bearer (a header reqwest marks sensitive); the answer's
/// body is not read.
pub(crate) async fn openrouter_accepts(key: Zeroizing<String>) -> Accepts {
    let Ok(client) = crate::updates::fetch::vitals_builder(KEY_CHECK_WITHIN)
        .redirect(reqwest::redirect::Policy::none())
        .https_only(true)
        .build()
    else {
        return Accepts::Unknown;
    };
    match client
        .get(OPENROUTER_KEY_URL)
        .bearer_auth(key.as_str())
        .send()
        .await
    {
        Ok(r) => accepts_of(r.status().as_u16()),
        Err(_) => Accepts::Unknown,
    }
}

/// Save the AI key for friends' cards (C16 part 2; G8's Hermes model key
/// before it) into the owner-only file, through the connector's key module
/// (`batonly_connector::friends_key`, which `batonly connector key add`
/// uses too, C102). Checked first: its shape (an OpenRouter key, `sk-or-`),
/// the place, and whether the setup can take it; then OpenRouter
/// (`check`): a key it refuses is `share_ai_key_refused` and nothing is
/// written. Hermes: the config is set to pay for friends' cards with that
/// file; OpenClaw (C16 part 3): the same, with the copies switched on. If
/// the config can't be written the key file is put back, so the key in use
/// stays. `{saved: true}`. No question first (C47 part C): only the
/// `sharing` window, which shows no friend's text, may call
/// `share_key_save`, and it checks the caller's label.
pub(crate) async fn key_save<C, Fut>(
    place: Place,
    key: Zeroizing<String>,
    check: C,
) -> Result<Value, IpcError>
where
    C: FnOnce(Zeroizing<String>) -> Fut,
    Fut: Future<Output = Accepts>,
{
    use batonly_connector::friends_key as fk;
    let key = fk::shaped(&key)?;
    fk::place_ok(&place.dir, place.set_up, place.home.as_deref())?;
    // The setup is read before the key goes anywhere: a setup that can't
    // take it never sends it to OpenRouter.
    let dir = place.dir.clone();
    tauri::async_runtime::spawn_blocking(move || can_take_key(&dir))
        .await
        .map_err(|_| IpcError::new(code::INTERNAL))??;
    if check(key.clone()).await == Accepts::No {
        return Err(IpcError::new(code::AI_KEY_REFUSED));
    }
    tauri::async_runtime::spawn_blocking(move || write_ai_key(&place.dir, &key))
        .await
        .map_err(|_| IpcError::new(code::INTERNAL))??;
    Ok(json!({"saved": true}))
}

/// Whether the setup in `dir` can take an AI key
/// ([`batonly_connector::friends_key::can_take_key`]).
fn can_take_key(dir: &Path) -> Result<(), IpcError> {
    batonly_connector::friends_key::can_take_key(dir).map_err(IpcError::new)
}

/// The key file, then the config that names it
/// ([`batonly_connector::friends_key::write`]).
fn write_ai_key(dir: &Path, key: &str) -> Result<(), IpcError> {
    batonly_connector::friends_key::write(dir, key).map_err(IpcError::new)
}

/// [`write_ai_key`] with the config's write given (a test makes it fail).
#[cfg(test)]
fn write_ai_key_with(
    dir: &Path,
    key: &str,
    write_config: impl FnOnce(&Path, &Path, bool) -> Result<(), IpcError>,
) -> Result<(), IpcError> {
    batonly_connector::friends_key::write_with(dir, key, write_config)
}

/// Whether an AI key is saved: the key file is there, a regular file (not
/// read). The key itself never leaves the file.
pub(crate) fn key_saved(dir: &Path) -> bool {
    batonly_connector::friends_key::saved(dir)
}

/// Remove the saved AI key (Settings, "Remove key"): the key file goes
/// ([`batonly_connector::friends_key::remove`]). A Hermes setup, or an
/// OpenClaw one with copies on (C16 part 3), can no longer start then (its
/// config names the file); the config is left as it is, so adding a key
/// again is one save. `{removed: true}`, also when there was none.
///
/// # Errors
///
/// `share_not_set_up`, `share_data_dir_outside_profile`, or
/// `share_ai_key_remove_failed` (the file is still there).
pub(crate) fn key_remove(place: &Place) -> Result<Value, IpcError> {
    use batonly_connector::friends_key as fk;
    fk::place_ok(&place.dir, place.set_up, place.home.as_deref())?;
    fk::remove(&place.dir)?;
    Ok(json!({"removed": true}))
}

/// How long the window waits for a health check.
const CHECK_WITHIN: std::time::Duration = std::time::Duration::from_secs(90);

/// Frees a [`one_at_a_time`] place, also when the work panics.
struct Release(&'static std::sync::atomic::AtomicBool);

impl Drop for Release {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Run `work` on its own thread, one at a time per `running`
/// ([`code::CHECK_BUSY`], nothing started), and wait at most `limit`
/// ([`code::CHECK_TIMEOUT`]). A check that ran out of time goes on, and
/// holds its place until it ends, so waiting less never starts more.
async fn one_at_a_time<T: Send + 'static>(
    running: &'static std::sync::atomic::AtomicBool,
    limit: std::time::Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, IpcError> {
    if running.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return Err(IpcError::new(code::CHECK_BUSY));
    }
    let release = Release(running);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("batonly-check".into())
        .spawn(move || {
            let out = work();
            // Free before the answer, so the next check is not refused.
            drop(release);
            let _ = tx.send(out);
        })
        .map_err(|_| IpcError::new(code::INTERNAL))?;
    tauri::async_runtime::spawn_blocking(move || rx.recv_timeout(limit))
        .await
        .map_err(|_| IpcError::new(code::INTERNAL))?
        .map_err(|e| match e {
            std::sync::mpsc::RecvTimeoutError::Timeout => IpcError::new(code::CHECK_TIMEOUT),
            std::sync::mpsc::RecvTimeoutError::Disconnected => IpcError::new(code::INTERNAL),
        })
}

/// The doctor's lines as the app reads them: `ok` (no line fails) and each
/// line's `{check, status, code?, params?}`.
///
/// A failed friend's copy (#1811) fails `batonly connector doctor`, but not
/// the app's check: its "Copy failed" lines and the "Copies" counts line
/// beside them read as warnings here and stay out of `ok`, so turning
/// sharing on is never stopped by one friend's copy (the copy is retried
/// by the running connector, which a stopped turn-on would never start).
/// Every other failing line still fails, the other "Copies" lines (copies
/// of earlier requesters, records that can't be read) included.
pub(crate) fn app_lines(checks: Vec<doctor::Check>) -> (bool, Vec<Value>) {
    let copy_failed = checks.iter().any(|c| c.name == COPY_FAILED);
    let warned_here = |c: &doctor::Check| {
        c.status == doctor::Status::Fail
            && (c.name == COPY_FAILED || (copy_failed && c.name == COPIES && c.code.is_none()))
    };
    let ok = !checks
        .iter()
        .any(|c| c.status == doctor::Status::Fail && !warned_here(c));
    let lines = checks
        .into_iter()
        .map(|c| {
            let status = if warned_here(&c) {
                doctor::Status::Warn
            } else {
                c.status
            };
            let mut v = json!({
                "check": c.name,
                "status": match status {
                    doctor::Status::Pass => "pass",
                    doctor::Status::Warn => "warn",
                    doctor::Status::Fail => "fail",
                    doctor::Status::Skip => "skip",
                },
            });
            if let Some(k) = c.code {
                v["code"] = json!(k.code);
                v["params"] = Value::Object(
                    k.params
                        .into_iter()
                        .map(|(n, p)| (n.to_owned(), json!(p)))
                        .collect(),
                );
            }
            v
        })
        .collect();
    (ok, lines)
}

/// The doctor's names of the copies' counts line and a failed copy's line.
const COPIES: &str = "Copies";
const COPY_FAILED: &str = "Copy failed";

#[cfg(test)]
#[path = "share_setup_copies_tests.rs"]
mod copies_tests;

/// The health check as codes: `{ok, checks: [{check, status, code?,
/// params?}]}`. Reads only; the connector's own English (`detail`, `fix`) is
/// not passed on (the window words each code, `checkWords.ts`).
pub(crate) async fn check(place: Place) -> Result<Value, IpcError> {
    // One check at a time (G14E-S2): each starts the agent's programs and
    // reaches the relay.
    static CHECKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !place.set_up {
        return Err(refused(code::NOT_SET_UP));
    }
    let dir = place.dir;
    let checks = one_at_a_time(&CHECKING, CHECK_WITHIN, move || {
        let mut o = doctor::DoctorOptions::new(&dir);
        // The connector runs as the user's service, which has none of the
        // app's environment variables: a key read from one is not there.
        o.service_env = true;
        // #1496: the check may run just after the OpenClaw gateway was
        // started: wait a bounded time for it to answer.
        o.gateway_wait = doctor::APP_GATEWAY_WAIT;
        tauri::async_runtime::block_on(doctor::run(&o))
    })
    .await?;
    let (ok, lines) = app_lines(checks);
    // The sharing screen's line on a personal subscription (C44).
    crate::offer::remember_check(&lines);
    Ok(json!({"ok": ok, "checks": lines}))
}

/// A private folder in the user's temporary folder for detection's
/// throwaway homes, removed when dropped. Its name is random, so it cannot
/// be guessed ahead.
pub(crate) struct Scratch(pub(crate) PathBuf);

impl Scratch {
    pub(crate) fn new() -> Option<Self> {
        Self::new_in(&std::env::temp_dir())
    }

    /// [`Scratch::new`] inside `parent` (a test gives its own).
    fn new_in(parent: &Path) -> Option<Self> {
        let mut r = [0u8; 8];
        getrandom::fill(&mut r).ok()?;
        let name = format!("{:016x}", u64::from_le_bytes(r));
        let dir = parent.join(format!("batonly-detect-{name}"));
        // Owner-only from the start, not tightened after the umask made it.
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut b = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(&dir).ok()?;
        let me = Self(dir);
        batonly_relay_client::device_dir::private_dir(&me.0).ok()?;
        Some(me)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What is on this computer, as G2's values: `{openclaw: {config, program,
/// version, verdict} | null, hermes: {version, verdict} | null}`. Runs
/// `openclaw --version` and `hermes --version` with throwaway homes made in
/// a private temporary folder and removed after; nothing of B's is handed to
/// them. `connector_config` is read only for the opt-in to an unreviewed
/// release.
pub(crate) async fn detect(place: Option<&Place>) -> Result<Value, IpcError> {
    // One detection at a time: each starts two programs (60 s each at most).
    static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }
    if RUNNING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return Err(IpcError::new(code::DETECT_BUSY));
    }
    let _release = Release;
    detect_with(
        place,
        Kept::app(),
        Path::new("openclaw"),
        Path::new("hermes"),
        std::env::temp_dir(),
    )
    .await
}

/// [`detect`] with the two programs given (a bare name is looked up on
/// `PATH`), so a test looks for none, and the folder its scratch folder is
/// made in, so a test looks only at its own.
async fn detect_with(
    place: Option<&Place>,
    kept: &Kept,
    openclaw_bin: &Path,
    hermes_bin: &Path,
    scratch_parent: PathBuf,
) -> Result<Value, IpcError> {
    let config = place.map_or_else(PathBuf::new, |p| daemon::config_path(&p.dir));
    let (oc, he) = (openclaw_bin.to_owned(), hermes_bin.to_owned());
    // The detection's own lookup is not `Sync`, so its future is not `Send`:
    // it runs to its end on a blocking thread.
    let found = tauri::async_runtime::spawn_blocking(move || {
        // No connector folder yet: no config to read, so no opt-in.
        let scratch =
            Scratch::new_in(&scratch_parent).ok_or_else(|| IpcError::new(code::INTERNAL))?;
        let env = |k: &str| std::env::var_os(k);
        // Relative OpenClaw paths are taken against the home, as [`create`]
        // takes them, so the two find the same settings file.
        let cwd = std::env::home_dir().unwrap_or_default();
        let lookup = Lookup {
            env: &env,
            cwd: &cwd,
            os_homedir: std::env::home_dir(),
        };
        // The usual places too (#1342): an app opened from Finder has none
        // of them on its `PATH`. A test passes a full path and no home.
        let dirs = if he.is_absolute() {
            Vec::new()
        } else {
            daemon::detect::usual_hermes_dirs(std::env::home_dir().as_deref())
        };
        // OpenClaw's and its Node's usual places (#1351, macOS; none
        // elsewhere). A test passes a full path: none.
        let (openclaw_dirs, node_dirs) = if oc.is_absolute() {
            (Vec::new(), Vec::new())
        } else {
            daemon::detect::usual_openclaw_places(std::env::home_dir().as_deref())
        };
        let found =
            tauri::async_runtime::block_on(daemon::detect::detect(&daemon::detect::Probe {
                lookup: &lookup,
                openclaw_bin: &oc,
                openclaw_dirs: &openclaw_dirs,
                node_dirs: &node_dirs,
                hermes_bin: &he,
                hermes_dirs: &dirs,
                hermes_budget: daemon::detect::HERMES_SEARCH_BUDGET,
                hermes_commit: batonly_connector::runtime::hermes::version::REVIEWED_COMMIT,
                scratch: &scratch.0,
                wait: std::time::Duration::from_secs(60),
                connector_config: &config,
            }));
        drop(scratch);
        Ok::<_, IpcError>(found)
    })
    .await
    .map_err(|_| IpcError::new(code::INTERNAL))??;
    // The rows' programs stay here; the web view gets their folders.
    crate::share_hermes::remember_search(&kept.hermes, &found);
    crate::share_openclaw::remember(&kept.openclaw, &found);
    let mut v = serde_json::to_value(&found).map_err(|_| IpcError::new(code::INTERNAL))?;
    // A0b (#68): what kind of unsupported version this is, when that is what
    // stops the runtime (the app's words pick their case from it).
    if let Some(p) = found
        .openclaw
        .as_ref()
        .and_then(batonly_connector::daemon::detect::OpenClaw::version_problem)
    {
        v["openclaw"]["version_problem"] = json!(p.as_str());
    }
    if let Some(p) = found
        .hermes
        .as_ref()
        .and_then(batonly_connector::daemon::detect::Hermes::version_problem)
    {
        v["hermes"]["version_problem"] = json!(p.as_str());
    }
    for (i, h) in found.hermes_found.iter().enumerate() {
        if let Some(p) = h.hermes.version_problem() {
            v["hermes_found"][i]["version_problem"] = json!(p.as_str());
        }
    }
    // The boxed setup is a third way to share: when its one-time setup
    // record is complete with a program, it is ready (no OpenClaw/Hermes
    // install needed). The record path is the canonical box data root; the
    // UI gets the agent and version only, never the program path.
    let box_root = place
        .map_or_else(
            || {
                batonly_connector::box_paths::resolve_box_root(
                    &batonly_relay_client::device_dir::DataDir::default_root(),
                )
            },
            |p| batonly_connector::box_paths::resolve_box_root(&p.dir),
        )
        .ok();
    let info = box_root.map_or(
        batonly_connector::box_paths::SetupRecordInfo {
            complete: false,
            agent: None,
            version: None,
            program: None,
        },
        |root| batonly_connector::box_paths::read_setup_record(&root),
    );
    v["boxed"] = match (info.complete, info.agent, info.program) {
        (true, Some(agent), Some(_)) => json!({
            "agent": agent.id(),
            "version": info.version,
        }),
        // A completed legacy record without a usable program (for example
        // one written before `program` existed) is readable, but not ready:
        // the UI shows it needs finishing, never the OpenClaw/Hermes fallback.
        (true, Some(agent), None) => json!({
            "agent": agent.id(),
            "version": info.version,
            "needs_finish": true,
        }),
        _ => Value::Null,
    };
    // #1490: whether the folder is set up already, by the same test
    // [`create`] refuses on, so the window goes to the check and never
    // to a create that is refused.
    v["set_up"] = json!(place.is_some_and(|p| p.set_up));
    Ok(v)
}

/// A0b (#68): the `version_problem` of a serialized runtime entry (`openclaw`
/// or `hermes`, as `share_detect` gives it, with or without the field added
/// above). Used by `turn_on` to hand the app what its words need when a
/// turn-on finds no program ready.
pub(crate) fn version_problem_for(runtime: &str, entry: &Value) -> Option<&'static str> {
    use batonly_connector::version_words::{
        OpenclawStanding, hermes_version_readable, openclaw_standing,
    };
    if let Some(s) = entry.get("version_problem").and_then(Value::as_str) {
        return Some(match s {
            "openclaw_too_new" => "openclaw_too_new",
            "openclaw_too_old" => "openclaw_too_old",
            "openclaw_unreadable" => "openclaw_unreadable",
            "hermes_unsupported" => "hermes_unsupported",
            "hermes_unreadable" => "hermes_unreadable",
            _ => return None,
        });
    }
    let version = entry.get("version").and_then(Value::as_str);
    match runtime {
        "openclaw" => {
            if entry.get("problem").is_some() {
                return None;
            }
            match entry.get("verdict").and_then(Value::as_str) {
                Some("not_supported") => match openclaw_standing(version) {
                    OpenclawStanding::TooNew => Some("openclaw_too_new"),
                    OpenclawStanding::TooOld => Some("openclaw_too_old"),
                    OpenclawStanding::Unreadable => Some("openclaw_unreadable"),
                    OpenclawStanding::Supported => None,
                },
                Some("unknown") => Some("openclaw_unreadable"),
                _ => None,
            }
        }
        "hermes" => match entry.get("verdict").and_then(Value::as_str) {
            Some("not_supported" | "unknown") => Some(if hermes_version_readable(version) {
                "hermes_unsupported"
            } else {
                "hermes_unreadable"
            }),
            _ => None,
        },
        _ => None,
    }
}

/// Find OpenClaw and Hermes on this computer (G2). Reads only, but starts
/// their programs: behind the terms gate.
#[tauri::command]
pub async fn share_detect(app: AppHandle) -> Result<Value, IpcError> {
    crate::terms::require(&app)?;
    // A folder that cannot be found yet is not an error here: detection
    // works before the first setup.
    let place = locate().ok();
    detect(place.as_ref()).await
}

/// Save the AI key into the owner-only file ([`key_save`]): one press in the
/// `sharing` window, no question (C47 part C, N10 § 2.4). Sharing (Hermes,
/// and OpenClaw since C16 part 3), when it is on, starts again on the new
/// key ([`crate::ai_key::saved`]);
/// the answer says when it could not (`restarted: false`).
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn share_key_save<R: tauri::Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    args: KeyArgs,
) -> Result<Value, IpcError> {
    windows::require(&webview, Window::Sharing)?;
    // Wiped when this returns (the copy in the IPC message and the web
    // view's own are not ours to wipe: threat model R17).
    let key = Zeroizing::new(args.key);
    crate::terms::require(&app)?;
    // The simulated backend reaches no service: the key is not sent anywhere.
    let simulated = tauri::Manager::try_state::<crate::AppState>(&app)
        .is_some_and(|s| s.backend_kind == "mock");
    let place = locate()?;
    // A key there before: if sharing can't start again, that one stays in use.
    let had_key = place.set_up && key_saved(&place.dir);
    let mut saved = key_save(place, key, |k| async move {
        if simulated {
            Accepts::Unknown
        } else {
            openrouter_accepts(k).await
        }
    })
    .await?;
    // Sharing, if on, starts again on the key: Hermes, and OpenClaw, whose
    // copies it switches on (C16 part 3).
    if let Ok(place) = locate()
        && !crate::ai_key::runtime_of(&place).is_null()
    {
        crate::ai_key::saved(had_key).await.add_to(&mut saved);
    }
    // An older service file may still hold the key in clear (it was installed
    // with `--env`); starting it is refused, and the window can say so.
    if let Ok(place) = locate() {
        add_service_flag(&mut saved, &place.dir);
    }
    Ok(saved)
}

/// Add `serviceHoldsKey` to the key save's answer: whether the installed
/// service file (of this folder) still sets a model key variable. A bool only.
fn add_service_flag(saved: &mut Value, data_dir: &Path) {
    use batonly_connector::service::Platform;
    if let (Some(home), Ok(platform)) = (std::env::home_dir(), Platform::current()) {
        let xdg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
        add_service_flag_for(saved, platform, &home, xdg.as_deref(), data_dir);
    }
}

/// [`add_service_flag`] with the place of the service file given.
fn add_service_flag_for(
    saved: &mut Value,
    platform: batonly_connector::service::Platform,
    home: &Path,
    xdg: Option<&Path>,
    data_dir: &Path,
) {
    if let Some(o) = saved.as_object_mut() {
        o.insert(
            "serviceHoldsKey".to_owned(),
            Value::Bool(batonly_connector::service::model_key_in_installed_unit(
                platform, home, xdg, data_dir,
            )),
        );
    }
}

/// Run the health check and answer its codes. Reads only, but starts the
/// agent's programs and reaches the relay: behind the terms gate.
#[tauri::command]
pub async fn share_check(app: AppHandle) -> Result<Value, IpcError> {
    crate::terms::require(&app)?;
    check(locate()?).await
}

/// Remove what OpenClaw's own setup left that the check refuses, after
/// the dialog (#1516). Changes the owner's OpenClaw config: behind the
/// terms gate and the system question.
#[tauri::command]
pub async fn share_openclaw_remove_defaults(app: AppHandle) -> Result<Value, IpcError> {
    crate::terms::require(&app)?;
    let shared = openclaw_shared().await?;
    let shared = &shared;
    remove_defaults(
        shared.offer(),
        |settings| async move { shared.remove(&settings).await.map(|_| ()) },
        |q| async move { confirm::ask(&app, q).await },
    )
    .await
}

/// The shared OpenClaw of the connector's folder, for #1516's commands.
async fn openclaw_shared() -> Result<batonly_connector::daemon::openclaw_defaults::Shared, IpcError>
{
    let place = locate()?;
    if !place.set_up {
        return Err(refused(code::NOT_SET_UP));
    }
    batonly_connector::daemon::openclaw_defaults::shared(&place.dir)
        .await
        .map_err(|_| IpcError::new(code::DEFAULTS_NOT_REMOVABLE))
}

/// Put OpenClaw's settings file back from a failed removal's backup, after
/// the dialog (#1516). Changes the owner's OpenClaw config: behind the
/// terms gate and the system question.
#[tauri::command]
pub async fn share_openclaw_restore_settings(
    app: AppHandle,
    args: RestoreArgs,
) -> Result<Value, IpcError> {
    crate::terms::require(&app)?;
    let shared = std::sync::Arc::new(
        openclaw_shared()
            .await
            .map_err(|_| IpcError::new(code::RESTORE_FAILED).with("cause", "other"))?,
    );
    let (s, b) = (std::sync::Arc::clone(&shared), args.backup.clone());
    let ours = tauri::async_runtime::spawn_blocking(move || s.is_removal_backup(&b))
        .await
        .map_err(|_| IpcError::new(code::INTERNAL))?;
    restore_settings(
        ours,
        move || shared.restore(&args.backup),
        |q| async move { confirm::ask(&app, q).await },
    )
    .await
}

/// Whether the last put-back of what sharing changed on the owner's own
/// OpenClaw agents failed (C61): the line next to the sharing switch while
/// sharing is off. Reads only; not behind the terms gate. `{failed}`.
#[tauri::command]
pub async fn share_openclaw_put_back_failed() -> Result<Value, IpcError> {
    let place = locate()?;
    let failed =
        place.set_up && batonly_connector::daemon::openclaw_defaults::put_back_failed(&place.dir);
    Ok(json!({ "failed": failed }))
}

/// "Put them back" (C61): put back what sharing changed on the owner's own
/// OpenClaw agents. Only gives the owner's settings back, with sharing off
/// (a running connector holds the folder, and then nothing is written): no
/// terms gate, no question.
#[tauri::command]
pub async fn share_openclaw_put_back() -> Result<Value, IpcError> {
    let place = locate()?;
    if !place.set_up {
        return Err(refused(code::NOT_SET_UP));
    }
    put_back_now(|| async move {
        batonly_connector::daemon::openclaw_defaults::put_back(&place.dir, false)
            .await
            .map(|_| ())
    })
    .await
}

#[cfg(test)]
mod openclaw_key_tests;

#[cfg(test)]
mod no_account_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tauri::Manager;

    const KEY: &str = "sk-or-v1-FAKEKEY-0123456789-DISTINCTIVE";

    /// No answer from OpenRouter: the key is saved.
    fn no_check(_: Zeroizing<String>) -> std::future::Ready<Accepts> {
        std::future::ready(Accepts::Unknown)
    }

    fn code_of(e: IpcError) -> String {
        serde_json::to_value(e).unwrap()["code"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// A fake home and a connector folder inside it.
    fn place(set_up: bool) -> (tempfile::TempDir, Place) {
        let home = tempfile::tempdir().unwrap();
        let home_path = std::fs::canonicalize(home.path()).unwrap();
        let dir = home_path.join(".config").join("batonly");
        std::fs::create_dir_all(&dir).unwrap();
        let p = Place {
            dir,
            set_up,
            home: Some(home_path),
        };
        (home, p)
    }

    /// An `ask` that records the questions and answers `answer`.
    fn asker(
        answer: Answer,
    ) -> (
        Arc<Mutex<Vec<Question>>>,
        impl Fn(Question) -> std::future::Ready<Answer>,
    ) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = Arc::clone(&seen);
        (seen, move |q: Question| {
            s.lock().unwrap().push(q);
            std::future::ready(answer)
        })
    }

    fn run<T>(f: impl Future<Output = T>) -> T {
        tauri::async_runtime::block_on(f)
    }

    fn hermes_args() -> CreateArgs {
        CreateArgs {
            runtime: RuntimeChoice::Hermes,
            agent: "research".to_owned(),
        }
    }

    /// Nothing but a choice and a name (or the key's value) crosses: a
    /// crafted payload with a path, a `confirmed` or file text is refused
    /// before anything runs.
    #[test]
    fn a_crafted_payload_is_refused() {
        for extra in [
            r#""path":"/tmp/x""#,
            r#""confirmed":true"#,
            r#""dataDir":"/tmp""#,
            r#""fileText":"x""#,
        ] {
            let c = format!(r#"{{"runtime":"hermes","agent":"a",{extra}}}"#);
            assert!(serde_json::from_str::<CreateArgs>(&c).is_err(), "{c}");
            let k = format!(r#"{{"key":"k",{extra}}}"#);
            assert!(serde_json::from_str::<KeyArgs>(&k).is_err(), "{k}");
        }
        assert!(serde_json::from_str::<CreateArgs>(r#"{"runtime":"fake","agent":"a"}"#).is_err());
        assert!(serde_json::from_str::<CreateArgs>(r#"{"runtime":"hermes","agent":"a"}"#).is_ok());
        assert!(serde_json::from_str::<KeyArgs>(r#"{"key":"k"}"#).is_ok());
    }

    #[test]
    fn create_writes_the_setup_in_the_connectors_folder_after_a_yes() {
        let (_home, p) = place(false);
        let (seen, ask) = asker(Answer::Yes);
        let r = run(create(p.clone(), hermes_args(), &Kept::default(), ask)).unwrap();
        assert_eq!(r["runtime"], "hermes");
        assert!(
            r["next"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c == "hermes_model_key")
        );
        // The answer is codes and values: no path.
        assert!(!r.to_string().contains(&p.dir.display().to_string()), "{r}");
        let cfg = daemon::config_path(&p.dir);
        assert!(daemon::ConnectorConfig::load(&cfg).is_ok());
        let qs = seen.lock().unwrap();
        assert_eq!(qs.len(), 1);
        // C48: no folder in the question.
        assert!(!qs[0].message.contains(&p.dir.display().to_string()));
        assert!(
            !qs[0].message.contains("dreaming"),
            "Hermes: nothing is turned off"
        );
    }

    #[test]
    fn the_openclaw_question_names_what_was_found_and_what_is_changed() {
        use batonly_connector::daemon::setup::OpenClawSetup;
        let (_home, p) = place(false);
        let found = OpenClawSetup {
            config_path: PathBuf::from("/h/.openclaw-work/openclaw.json"),
            state_dir: None,
            config_source: "default",
            state_source: "default",
            profile: None,
            exists: true,
            gateway_url: "http://127.0.0.1:18789".to_owned(),
            port_source: "default",
            problem: None,
        };
        let q = create_question(&p, RuntimeChoice::Openclaw, Some(&found));
        // C48 (Dee): nothing more than the setup; what sharing changes in
        // OpenClaw is said once, under "Copy invite link", not here.
        assert_eq!(q.message, "Set up sharing from this computer?");
        for bad in ["openclaw.json", "127.0.0.1", "18789", "/h/", "dreaming"] {
            assert!(!q.message.contains(bad), "{bad}: {}", q.message);
        }
        let h = create_question(&p, RuntimeChoice::Hermes, None);
        assert_eq!(h.message, q.message);
    }

    /// An OpenClaw `create` puts the found settings file in the
    /// config, and the question does not show its path (C48).
    #[test]
    fn an_openclaw_create_writes_the_settings_file_it_showed() {
        let (_home, p) = place(false);
        let (seen, ask) = asker(Answer::Yes);
        let args = CreateArgs {
            runtime: RuntimeChoice::Openclaw,
            agent: "helper".to_owned(),
        };
        run(create(p.clone(), args, &Kept::default(), ask)).unwrap();
        let q = seen.lock().unwrap()[0].message.clone();
        // The written value is read back by the config's own parser (a TOML
        // string, whatever quotes or backslashes the path needs), not by
        // splitting the text.
        let cfg = daemon::ConnectorConfig::load(&daemon::config_path(&p.dir)).unwrap();
        let daemon::RuntimeConfig::Openclaw {
            config_path: Some(written),
            ..
        } = &cfg.runtime
        else {
            panic!("an OpenClaw config naming its settings file");
        };
        // C48: the question never shows the file's path.
        assert!(!q.contains(&written.display().to_string()), "{q}");
        assert!(!q.contains("openclaw.json"), "{q}");
    }

    #[test]
    fn a_no_a_set_up_folder_or_a_folder_outside_the_profile_writes_nothing() {
        let (_home, p) = place(false);
        let (seen, ask) = asker(Answer::No);
        let e = run(create(p.clone(), hermes_args(), &Kept::default(), ask)).unwrap_err();
        assert_eq!(code_of(e), "not_confirmed");
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert!(!daemon::config_path(&p.dir).exists());
        let (seen, ask) = asker(Answer::Yes);
        let done = Place {
            set_up: true,
            ..p.clone()
        };
        let e = run(create(done, hermes_args(), &Kept::default(), ask)).unwrap_err();
        assert_eq!(code_of(e), code::ALREADY_SET_UP);
        assert!(seen.lock().unwrap().is_empty(), "nothing is asked");
        // CN-15: a folder outside the profile (or with no home known).
        let elsewhere = tempfile::tempdir().unwrap();
        for (dir, home) in [
            (elsewhere.path().to_owned(), p.home.clone()),
            (p.dir.clone(), None),
            // A `..` that climbs out of the profile, though it starts inside it.
            (
                p.home.clone().unwrap().join("..").join("elsewhere"),
                p.home.clone(),
            ),
        ] {
            let (seen, ask) = asker(Answer::Yes);
            let q = Place {
                dir,
                set_up: false,
                home,
            };
            let e = run(create(q, hermes_args(), &Kept::default(), ask)).unwrap_err();
            assert_eq!(code_of(e), code::OUTSIDE_PROFILE);
            assert!(seen.lock().unwrap().is_empty());
        }
        assert!(!daemon::config_path(elsewhere.path()).exists());
        // A bad name is the library's refusal, with its code.
        let (_s, ask) = asker(Answer::Yes);
        let bad = CreateArgs {
            runtime: RuntimeChoice::Hermes,
            agent: "Bad Name".to_owned(),
        };
        let e = run(create(p, bad, &Kept::default(), ask)).unwrap_err();
        assert_eq!(code_of(e), "init_bad_agent");
    }

    /// #1374: each setup has its own choice. Another one (another test's,
    /// or the app's) that is mid-check and keeps a program neither stops
    /// this setup nor reaches its file; while its own is mid-check, a setup
    /// is still refused, as in the app.
    #[test]
    fn a_setup_uses_only_its_own_choice() {
        let other = Kept {
            hermes: crate::share_hermes::Choice::checking_with(PathBuf::from(
                "/nonexistent/other-test/hermes",
            )),
            openclaw: crate::share_openclaw::Offered::default(),
        };
        let (_held_home, held) = place(false);
        let (_s, ask) = asker(Answer::Yes);
        let e = run(create(held.clone(), hermes_args(), &other, ask)).unwrap_err();
        assert_eq!(code_of(e), crate::share_hermes::code::BUSY);
        assert!(!daemon::config_path(&held.dir).exists());
        let (_home, p) = place(false);
        let (_s, ask) = asker(Answer::Yes);
        run(create(p.clone(), hermes_args(), &Kept::default(), ask)).unwrap();
        let text = std::fs::read_to_string(daemon::config_path(&p.dir)).unwrap();
        assert!(!text.contains("other-test"), "{text}");
    }

    fn set_up_hermes() -> (tempfile::TempDir, Place) {
        let (home, mut p) = place(false);
        let (_s, ask) = asker(Answer::Yes);
        run(create(p.clone(), hermes_args(), &Kept::default(), ask)).unwrap();
        p.set_up = true;
        (home, p)
    }

    #[test]
    fn the_key_goes_to_an_owner_only_file_and_the_config_names_it() {
        let (_home, p) = set_up_hermes();
        let r = run(key_save(
            p.clone(),
            Zeroizing::new(KEY.to_owned()),
            no_check,
        ))
        .unwrap();
        assert_eq!(r, json!({"saved": true}));
        // The answer never holds the key.
        assert!(!r.to_string().contains("DISTINCTIVE"));
        let key_path = daemon::connector_dir(&p.dir).join(KEY_FILE);
        assert_eq!(std::fs::read_to_string(&key_path).unwrap().trim(), KEY);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let cfg = daemon::ConnectorConfig::load(&daemon::config_path(&p.dir)).unwrap();
        let daemon::RuntimeConfig::Hermes { model: Some(m), .. } = &cfg.runtime else {
            panic!("hermes");
        };
        assert_eq!(m.api_key_file.as_deref(), Some(key_path.as_path()));
        // C16: the key pays for friends' cards, on one of Batonly's models
        // (the connector picks one for the owner's region at its start).
        assert!(m.friends);
        assert_ne!(m.model, "openai/gpt-4o-mini");
        // The variable's line stays (its name stays on record for the service
        // file guard): B1-R.
        assert_eq!(m.api_key_env.as_deref(), Some("OPENROUTER_API_KEY"));
        // The connector reads it back under G3's rules.
        let (_, key) = batonly_connector::mode2::mode1_upstream(m).unwrap();
        assert_eq!(key.unwrap().expose(), KEY);
        // The setup file stays owner-only and no temporary file is left.
        let leftovers: Vec<_> = std::fs::read_dir(daemon::connector_dir(&p.dir))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
        // A second save replaces the key in place.
        run(key_save(
            p.clone(),
            Zeroizing::new("sk-or-second-key-value".into()),
            no_check,
        ))
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&key_path).unwrap().trim(),
            "sk-or-second-key-value"
        );
    }

    #[test]
    fn a_bad_key_or_another_runtime_writes_nothing() {
        let (_home, p) = set_up_hermes();
        let before = std::fs::read_to_string(daemon::config_path(&p.dir)).unwrap();
        let key_path = daemon::connector_dir(&p.dir).join(KEY_FILE);
        for (bad, want) in [
            ("", code::KEY_EMPTY),
            ("two words", code::KEY_BAD_FORMAT),
            ("tab\tinside", code::KEY_BAD_FORMAT),
            ("clé-é", code::KEY_BAD_FORMAT),
        ] {
            let e = run(key_save(p.clone(), Zeroizing::new(bad.into()), no_check)).unwrap_err();
            assert_eq!(code_of(e), want, "{bad:?}");
        }
        assert!(!key_path.exists());
        assert_eq!(
            std::fs::read_to_string(daemon::config_path(&p.dir)).unwrap(),
            before
        );
        // Not set up.
        let not_yet = Place {
            set_up: false,
            ..p.clone()
        };
        let e = run(key_save(not_yet, Zeroizing::new(KEY.into()), no_check)).unwrap_err();
        assert_eq!(code_of(e), code::NOT_SET_UP);
        // A config that is not Hermes's.
        std::fs::write(
            daemon::config_path(&p.dir),
            "[runtime]\nkind = \"fake\"\n[[agents]]\nid = \"a\"\n",
        )
        .unwrap();
        let e = run(key_save(p.clone(), Zeroizing::new(KEY.into()), no_check)).unwrap_err();
        assert_eq!(code_of(e), code::NOT_HERMES);
        assert!(!key_path.exists());
        // A hand-edited config the app cannot change safely: no key file either.
        std::fs::write(
            daemon::config_path(&p.dir),
            "[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"custom\"\nmodel = \"m\"\nbase_url = \"http://127.0.0.1:9/v1\"\n[[agents]]\nid = \"a\"\n",
        )
        .unwrap();
        let e = run(key_save(p.clone(), Zeroizing::new(KEY.into()), no_check)).unwrap_err();
        assert_eq!(code_of(e), code::CONFIG_CHANGED);
        assert!(!key_path.exists());
    }

    #[test]
    fn check_answers_codes_only_and_needs_a_set_up_connector() {
        let (_home, p) = place(false);
        let e = run(check(p.clone())).unwrap_err();
        assert_eq!(code_of(e), code::NOT_SET_UP);
        let (_home, p) = set_up_hermes();
        let r = run(check(p)).unwrap();
        assert!(r["ok"].is_boolean());
        let checks = r["checks"].as_array().unwrap();
        assert_ne!(checks.len(), 0);
        for c in checks {
            let keys: Vec<&str> = c.as_object().unwrap().keys().map(String::as_str).collect();
            assert!(
                keys.iter()
                    .all(|k| ["check", "status", "code", "params"].contains(k)),
                "{keys:?}: the connector's English is not passed on"
            );
        }
    }

    #[test]
    fn detect_answers_the_programs_values_and_leaves_no_scratch_folder() {
        let (_home, p) = place(false);
        // The scratch folder is made in a folder of this test's own, so
        // another run on this computer (or another test) changes nothing.
        let parent = tempfile::tempdir().unwrap();
        let left = || std::fs::read_dir(parent.path()).unwrap().count();
        let none = tempfile::tempdir().unwrap();
        let missing = |n: &str| none.path().join(n);
        let r = run(detect_with(
            Some(&p),
            &Kept::default(),
            &missing("openclaw"),
            &missing("hermes"),
            parent.path().to_path_buf(),
        ))
        .unwrap();
        let obj = r.as_object().unwrap();
        assert!(
            obj.contains_key("openclaw") && obj.contains_key("hermes"),
            "{r}"
        );
        assert_eq!(obj["set_up"], json!(false), "{r}");
        // Only values and codes: no path of this computer.
        let text = r.to_string();
        assert!(!text.contains(&p.dir.display().to_string()), "{text}");
        assert_eq!(left(), 0, "the scratch folder is removed");
        // Before the first setup there is no folder to read: still answers.
        let r = run(detect_with(
            None,
            &Kept::default(),
            &missing("o"),
            &missing("h"),
            parent.path().to_path_buf(),
        ))
        .unwrap();
        assert_eq!(r["set_up"], json!(false), "{r}");
        assert_eq!(left(), 0, "the scratch folder is removed");
    }

    /// #1490: a set-up folder is said as such, by the test `create`
    /// refuses on, so the window never offers a create that is refused.
    #[test]
    fn detect_says_a_set_up_folder_is_set_up() {
        let (_home, p) = place(true);
        let parent = tempfile::tempdir().unwrap();
        let none = tempfile::tempdir().unwrap();
        let r = run(detect_with(
            Some(&p),
            &Kept::default(),
            &none.path().join("openclaw"),
            &none.path().join("hermes"),
            parent.path().to_path_buf(),
        ))
        .unwrap();
        assert_eq!(r["set_up"], json!(true), "{r}");
        let (seen, ask) = asker(Answer::Yes);
        let refused = run(create(p, hermes_args(), &Kept::default(), ask)).unwrap_err();
        assert_eq!(code_of(refused), code::ALREADY_SET_UP);
        assert!(seen.lock().unwrap().is_empty(), "nothing is asked");
    }

    /// G24-S1: the app's check asks the doctor for the service's view of the
    /// environment (a key variable the app happens to hold does not count).
    #[test]
    fn the_check_asks_for_the_services_environment() {
        let production = include_str!("share_setup.rs")
            .split("#[cfg(test)]\nmod tests")
            .next()
            .unwrap();
        assert!(production.contains("o.service_env = true;"));
    }

    /// One check at a time, and one that ran out of time keeps its place
    /// until it ends (G14E-S2).
    #[test]
    fn a_second_check_is_refused_until_the_first_has_ended() {
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        static RUNNING: AtomicBool = AtomicBool::new(false);
        let (finish, wait) = std::sync::mpsc::channel::<()>();
        let short = std::time::Duration::from_millis(20);
        let long = std::time::Duration::from_secs(20);
        let first = run(one_at_a_time(&RUNNING, short, move || wait.recv().is_ok()));
        assert_eq!(code_of(first.unwrap_err()), code::CHECK_TIMEOUT);
        let second = run(one_at_a_time(&RUNNING, long, || true));
        assert_eq!(code_of(second.unwrap_err()), code::CHECK_BUSY);
        finish.send(()).unwrap();
        while RUNNING.load(SeqCst) {
            std::thread::yield_now();
        }
        assert!(run(one_at_a_time(&RUNNING, long, || true)).unwrap());
        // Free again as soon as the answer is there.
        assert!(run(one_at_a_time(&RUNNING, long, || true)).unwrap());
    }

    /// Terms gate on all four commands, and no program is started by this
    /// module itself (it works with no `batonly` on the `PATH`): a check of
    /// the source, beside the behaviour above.
    #[test]
    fn the_gate_and_the_in_process_setup_are_in_the_source() {
        let production = include_str!("share_setup.rs")
            .split("#[cfg(test)]\nmod tests")
            .next()
            .unwrap();
        let body_of = |name: &str| -> &str {
            // `share_key_save` is generic over the runtime (C47: its window check).
            let at = [
                format!("pub async fn {name}("),
                format!("pub async fn {name}<"),
            ]
            .iter()
            .find_map(|h| production.find(h))
            .unwrap_or_else(|| panic!("{name}"));
            let rest = &production[at..];
            &rest[..rest.find("\n}\n").expect("its end")]
        };
        for name in ["share_key_save", "share_detect", "share_check"] {
            assert!(
                body_of(name).contains("crate::terms::require(&app)?"),
                "{name}"
            );
        }
        // The throwaway folder is a private temporary folder, never one the
        // page names.
        assert!(production.contains("batonly-detect-"));
        for spawn in ["Command::new", "std::process", "tokio::process"] {
            assert!(!production.contains(spawn), "{spawn}");
        }
        // The key is wiped and never formatted into a message.
        assert!(production.contains("Zeroizing::new(args.key)"));
    }

    /// Each of this module's codes is in errors.md § Share setup codes.
    #[test]
    fn the_codes_are_in_the_docs() {
        let doc = include_str!("../../../../docs/protocol/errors.md");
        let start = doc.find("## Share setup codes (B only, Phase 2B)").unwrap();
        let section = &doc[start..];
        let section = &section[..section[3..].find("\n## ").map_or(section.len(), |i| i + 3)];
        for c in code::ALL {
            assert!(section.contains(&format!("`{c}`")), "{c}");
        }
    }

    /// G0's behaviour test of the gate, kept: a gated command refuses with
    /// `terms_not_accepted` until the terms are recorded, then goes on.
    #[test]
    fn a_gated_command_refuses_at_the_gate_then_goes_on() {
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        assert_eq!(
            code_of(gated_not_built(&handle).unwrap_err()),
            "terms_not_accepted"
        );
        let dir = tempfile::tempdir().unwrap();
        handle.manage(crate::background::Background::new(
            crate::settings::Store::open(dir.path()),
        ));
        let bg = handle.state::<crate::background::Background>();
        let mut recorded = Ok(());
        bg.settings
            .change(|st| recorded = crate::terms::record(st, crate::terms::VERSION));
        recorded.unwrap();
        assert_eq!(code_of(gated_not_built(&handle).unwrap_err()), "not_built");
    }

    /// G0's source check, kept: the commands that write or start a process
    /// are behind the terms gate; switching off and removing are not.
    #[test]
    fn each_command_is_gated_or_not_as_the_issue_says() {
        let sources = [
            include_str!("share_setup.rs"),
            include_str!("connector_service.rs"),
        ];
        let body_of = |name: &str| -> &str {
            let heads = [
                format!("pub async fn {name}("),
                format!("pub async fn {name}<"),
            ];
            let (src, at) = sources
                .iter()
                .find_map(|s| heads.iter().find_map(|h| s.find(h)).map(|at| (s, at)))
                .unwrap_or_else(|| panic!("{name}"));
            let rest = &src[at..];
            &rest[..rest.find("\n}\n").expect("its end")]
        };
        for name in ["share_key_save", "share_detect", "share_check"] {
            assert!(body_of(name).contains("terms::require(&app)"), "{name}");
        }
        // Built (G10, G16): turning sharing ON takes the gate itself; turning
        // it off and removing it only withdraw, so they are not gated.
        assert!(body_of("connector_keep_sharing").contains("if on {"));
        assert!(body_of("connector_keep_sharing").contains("terms::require(&app)"));
        assert!(!body_of("connector_remove").contains("terms::require"));
        // C61: putting the owner's own OpenClaw settings back after sharing
        // stopped only gives back what they had, with sharing off: not gated.
        assert!(!body_of("share_openclaw_put_back").contains("terms::require"));
        assert!(!body_of("share_openclaw_put_back_failed").contains("terms::require"));
    }

    /// A pasted key with a newline or a space at an end is saved without it.
    #[test]
    fn a_key_with_a_newline_at_its_end_is_trimmed() {
        let (_home, p) = set_up_hermes();
        let padded = Zeroizing::new(format!("  {KEY}\r\n"));
        run(key_save(p.clone(), padded, no_check)).unwrap();
        let on_disk =
            std::fs::read_to_string(daemon::connector_dir(&p.dir).join(KEY_FILE)).unwrap();
        assert_eq!(on_disk.trim(), KEY);
    }

    /// A profile folder with an apostrophe or a backslash in its name: the key
    /// can be saved (the path is written as an escaped TOML string).
    #[test]
    fn a_folder_with_an_apostrophe_still_saves_the_key() {
        let home = tempfile::tempdir().unwrap();
        let home_p = std::fs::canonicalize(home.path()).unwrap().join("O'Brien");
        let dir = home_p.join(".config").join("batonly");
        std::fs::create_dir_all(&dir).unwrap();
        let p = Place {
            dir,
            set_up: false,
            home: Some(home_p),
        };
        let (_s, ask) = asker(Answer::Yes);
        run(create(p.clone(), hermes_args(), &Kept::default(), ask)).unwrap();
        let p = Place { set_up: true, ..p };
        run(key_save(
            p.clone(),
            Zeroizing::new(KEY.to_owned()),
            no_check,
        ))
        .unwrap();
        let cfg = daemon::ConnectorConfig::load(&daemon::config_path(&p.dir)).unwrap();
        let daemon::RuntimeConfig::Hermes { model: Some(m), .. } = cfg.runtime else {
            panic!("hermes")
        };
        assert_eq!(
            m.api_key_file.as_deref(),
            Some(daemon::connector_dir(&p.dir).join(KEY_FILE).as_path())
        );
    }

    // ---------- #1516: removing OpenClaw's setup settings ----------

    const PROFILE: &str = "tools.profile";
    const CODEX: &str = "plugins.entries.codex";

    fn ipc(e: IpcError) -> Value {
        serde_json::to_value(e).unwrap()
    }

    /// What a test's `remove` was asked to remove, if it ran.
    type Ran = Arc<Mutex<Option<Vec<String>>>>;

    /// A `remove` that records it ran and answers `with`.
    fn remover(
        with: Result<(), RemoveDefaultsError>,
    ) -> (
        Ran,
        impl FnOnce(Vec<String>) -> std::future::Ready<Result<(), RemoveDefaultsError>>,
    ) {
        let ran = Arc::new(Mutex::new(None));
        let r = Arc::clone(&ran);
        (ran, move |l| {
            *r.lock().unwrap() = Some(l);
            std::future::ready(with)
        })
    }

    fn offered(l: &[&str]) -> std::future::Ready<Result<Offer, RemoveDefaultsError>> {
        std::future::ready(Ok(Offer::Remove(
            l.iter().map(|s| (*s).to_owned()).collect(),
        )))
    }

    /// The user says no (or anything but a timely yes): the removal never
    /// runs, so OpenClaw's config is not touched.
    #[test]
    fn a_no_never_reaches_the_removal() {
        for answer in [
            Answer::No,
            Answer::TooFast,
            Answer::Busy,
            Answer::TooSoon,
            Answer::TimedOut,
        ] {
            let (seen, ask) = asker(answer);
            let (ran, remove) = remover(Ok(()));
            let e = run(remove_defaults(offered(&[PROFILE]), remove, ask)).unwrap_err();
            assert!(ran.lock().unwrap().is_none(), "{answer:?}");
            assert_eq!(seen.lock().unwrap().len(), 1);
            assert!(!code_of(e).starts_with("share_defaults"), "{answer:?}");
        }
    }

    /// Nothing may be removed (something else refused, Codex installed, the
    /// config unreadable): no question, no removal, only the reason.
    #[test]
    fn nothing_is_asked_when_nothing_may_be_removed() {
        for offer in [
            Ok(Offer::Nothing),
            Ok(Offer::Unchecked),
            Ok(Offer::CodexInstalled),
            Err(RemoveDefaultsError::Read("x".into())),
        ] {
            let (seen, ask) = asker(Answer::Yes);
            let (ran, remove) = remover(Ok(()));
            let e = run(remove_defaults(std::future::ready(offer), remove, ask)).unwrap_err();
            assert_eq!(code_of(e), code::DEFAULTS_NOT_REMOVABLE);
            assert!(seen.lock().unwrap().is_empty());
            assert!(ran.lock().unwrap().is_none());
        }
    }

    /// A yes removes exactly what was offered and asked about.
    #[test]
    fn a_yes_removes_what_was_asked_about() {
        let (_, ask) = asker(Answer::Yes);
        let (ran, remove) = remover(Ok(()));
        let r = run(remove_defaults(offered(&[CODEX, PROFILE]), remove, ask)).unwrap();
        assert_eq!(r, json!({"removed": [CODEX, PROFILE]}));
        assert_eq!(
            ran.lock().unwrap().clone().unwrap(),
            [CODEX.to_owned(), PROFILE.to_owned()]
        );
    }

    /// Dee's words: one setting or more, the tools sentence whenever the
    /// profile goes, the leftover sentence otherwise (nothing B uses changes).
    #[test]
    fn the_question_says_what_changes_for_the_owner() {
        let q = |l: &[&str]| {
            let (seen, ask) = asker(Answer::No);
            let (_, remove) = remover(Ok(()));
            let _ = run(remove_defaults(offered(l), remove, ask));
            seen.lock().unwrap().pop().unwrap()
        };
        let tools = "While you share, your own OpenClaw agents lose the optional tools that plugins add. Batonly puts them back when you stop. Batonly keeps a copy of your OpenClaw settings first.";
        let one = q(&[PROFILE]);
        assert_eq!(one.title, "Remove this OpenClaw setting?");
        assert_eq!(one.message, tools);
        let codex = q(&[CODEX]);
        assert_eq!(codex.title, "Remove this OpenClaw setting?");
        assert_eq!(
            codex.message,
            "It is left over from OpenClaw's setup, and nothing you use changes. Batonly keeps a copy of your OpenClaw settings first."
        );
        let both = q(&[CODEX, PROFILE]);
        assert_eq!(both.title, "Remove these OpenClaw settings?");
        assert_eq!(both.message, tools);
        // Dee, 16 Dec: two left over from a non-interactive onboard, no profile.
        let leftover = q(&[CODEX, "skills.install"]);
        assert_eq!(leftover.title, "Remove these OpenClaw settings?");
        assert_eq!(
            leftover.message,
            "They are left over from OpenClaw's setup, and nothing you use changes. Batonly keeps a copy of your OpenClaw settings first."
        );
        for x in [one, codex, both, leftover] {
            assert!(!x.message.to_lowercase().contains("codex"), "{}", x.message);
            assert_eq!(x.yes, "Remove");
            assert_eq!(x.target, "share_openclaw_remove_defaults");
        }
    }

    /// C61's "Put them back": the answer, and the failure's cause in a word
    /// with where the copy is; a running connector is "other".
    #[test]
    fn put_them_back_says_how_it_went() {
        use batonly_connector::runtime::openclaw::put_back::{FailCause, PutBackError};
        let ok = run(put_back_now(|| async { Ok(()) })).unwrap();
        assert_eq!(ok, json!({"put_back": true}));
        let fail = |cause, copy: Option<&str>| {
            ipc(run(put_back_now(|| async move {
                Err(PutBackError {
                    cause,
                    why: "x".into(),
                    copy: copy.map(PathBuf::from),
                })
            }))
            .unwrap_err())
        };
        let e = fail(FailCause::DiskFull, Some("/b/copy.json"));
        assert_eq!(e["code"], code::PUT_BACK_FAILED);
        assert_eq!(e["params"]["cause"], "disk_full");
        assert_eq!(e["params"]["copy"], "/b/copy.json");
        assert_eq!(
            fail(FailCause::NotAllowed, None)["params"]["cause"],
            "not_allowed"
        );
        let e = fail(FailCause::Running, None);
        assert_eq!(e["params"]["cause"], "other");
        assert!(e["params"].get("copy").is_none());
    }

    /// A failed removal: put back (the ordinary failure), not put back (the
    /// backup is named, for "Put them back"), or no longer what was asked.
    #[test]
    fn a_failed_removal_says_which() {
        let fail = |with| {
            let (_, ask) = asker(Answer::Yes);
            let (_, remove) = remover(Err(with));
            ipc(run(remove_defaults(offered(&[PROFILE]), remove, ask)).unwrap_err())
        };
        assert_eq!(
            fail(RemoveDefaultsError::Failed("x".into()))["code"],
            code::DEFAULTS_REMOVE_FAILED
        );
        assert_eq!(
            fail(RemoveDefaultsError::Changed)["code"],
            code::DEFAULTS_NOT_REMOVABLE
        );
        let e = fail(RemoveDefaultsError::NotRestored {
            why: "secret-free reason".into(),
            backup: "1765600000000-ab12".into(),
        });
        assert_eq!(e["code"], code::DEFAULTS_NOT_RESTORED);
        assert_eq!(e["params"], json!({"backup": "1765600000000-ab12"}));
    }

    /// "Put them back": refused before any question unless the backup is a
    /// removal's; a no restores nothing; a failure says why and where the
    /// copy is.
    #[test]
    fn put_them_back_goes_through_the_guard() {
        let restorer = |with: Result<(), RestoreError>| {
            let ran = Arc::new(Mutex::new(false));
            let r = Arc::clone(&ran);
            (ran, move || {
                *r.lock().unwrap() = true;
                with
            })
        };
        let (seen, ask) = asker(Answer::Yes);
        let (ran, restore) = restorer(Ok(()));
        let e = ipc(run(restore_settings(false, restore, ask)).unwrap_err());
        assert_eq!(e["code"], code::RESTORE_FAILED);
        assert!(seen.lock().unwrap().is_empty() && !*ran.lock().unwrap());
        let (seen, ask) = asker(Answer::No);
        let (ran, restore) = restorer(Ok(()));
        assert!(run(restore_settings(true, restore, ask)).is_err());
        assert!(!*ran.lock().unwrap());
        let q = seen.lock().unwrap().pop().unwrap();
        assert_eq!(q.yes, "Put them back");
        assert_eq!(q.target, "share_openclaw_restore_settings");
        let (_, ask) = asker(Answer::Yes);
        let (ran, restore) = restorer(Ok(()));
        assert_eq!(
            run(restore_settings(true, restore, ask)).unwrap(),
            json!({"restored": true})
        );
        assert!(*ran.lock().unwrap());
        let copy = PathBuf::from("/b/.config/batonly/connector/config-backups/files/1-ab.json");
        for (with, cause) in [
            (RestoreError::DiskFull { copy: copy.clone() }, "disk_full"),
            (
                RestoreError::NotAllowed { copy: copy.clone() },
                "not_allowed",
            ),
            (
                RestoreError::Other {
                    why: "x".into(),
                    copy: Some(copy.clone()),
                },
                "other",
            ),
        ] {
            let (_, ask) = asker(Answer::Yes);
            let (_, restore) = restorer(Err(with));
            let e = ipc(run(restore_settings(true, restore, ask)).unwrap_err());
            assert_eq!(e["code"], code::RESTORE_FAILED);
            assert_eq!(
                e["params"],
                json!({"cause": cause, "copy": copy.display().to_string()})
            );
        }
    }

    /// The key reaches no log, event or process: the production code of this
    /// module holds no log call, no event emit, no print and no process
    /// start (a check of the source, line by line and over the whole text).
    #[test]
    fn the_module_has_no_log_event_print_or_process_call() {
        let src = include_str!("share_setup.rs");
        let production = &src[..src.find("#[cfg(test)]\nmod tests").unwrap()];
        for bad in [
            "println!",
            "eprintln!",
            "dbg!",
            "log::",
            "tracing::",
            "elog!",
            ".emit(",
            "emit_to",
            "Command::new",
            "std::process",
            "tokio::process",
        ] {
            assert!(!production.contains(bad), "{bad}");
        }
    }

    /// The key save's answer says whether an older service file still holds
    /// the key (a bool; no name, no path).
    #[cfg(unix)]
    #[test]
    fn the_key_save_answer_says_when_the_service_file_holds_the_key() {
        use batonly_connector::service::{Platform, ServiceSpec, unit_path};
        let (_home, p) = set_up_hermes();
        let svc_home = tempfile::tempdir().unwrap();
        let unit = |vars: Vec<(String, String)>| {
            let spec = ServiceSpec::new("/b/batonly".into(), p.dir.clone(), vars).unwrap();
            let path = unit_path(Platform::Launchd, svc_home.path(), None);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, spec.render(Platform::Launchd)).unwrap();
        };
        // The config as the key save leaves it: the file named.
        let mut saved = run(key_save(
            p.clone(),
            Zeroizing::new(KEY.to_owned()),
            no_check,
        ))
        .unwrap();
        add_service_flag_for(&mut saved, Platform::Launchd, svc_home.path(), None, &p.dir);
        assert_eq!(saved["serviceHoldsKey"], false, "no unit yet");
        unit(vec![("OPENROUTER_API_KEY".into(), "x".into())]);
        add_service_flag_for(&mut saved, Platform::Launchd, svc_home.path(), None, &p.dir);
        assert_eq!(saved["serviceHoldsKey"], true);
        unit(vec![]);
        add_service_flag_for(&mut saved, Platform::Launchd, svc_home.path(), None, &p.dir);
        assert_eq!(saved["serviceHoldsKey"], false);
        assert!(!saved.to_string().contains("OPENROUTER"));
    }

    /// A custom variable name stays on the config after the save, so an older
    /// service file that copied it is recognised: the config and the guard
    /// tied together.
    #[cfg(unix)]
    #[test]
    fn a_custom_variable_name_stays_on_record_and_finds_the_old_unit() {
        use batonly_connector::service::{Platform, ServiceSpec, unit_path};
        let (_home, p) = set_up_hermes();
        let cfg_path = daemon::config_path(&p.dir);
        let text = std::fs::read_to_string(&cfg_path).unwrap();
        std::fs::write(&cfg_path, text.replace("OPENROUTER_API_KEY", "MY_LLM_KEY")).unwrap();
        let svc_home = tempfile::tempdir().unwrap();
        let spec = ServiceSpec::new(
            "/b/batonly".into(),
            p.dir.clone(),
            vec![("MY_LLM_KEY".into(), "x".into())],
        )
        .unwrap();
        let unit = unit_path(Platform::Launchd, svc_home.path(), None);
        std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
        std::fs::write(&unit, spec.render(Platform::Launchd)).unwrap();
        let mut saved = run(key_save(
            p.clone(),
            Zeroizing::new(KEY.to_owned()),
            no_check,
        ))
        .unwrap();
        add_service_flag_for(&mut saved, Platform::Launchd, svc_home.path(), None, &p.dir);
        assert_eq!(saved["serviceHoldsKey"], true);
    }

    /// A failed config write puts the key file back: none on a first save,
    /// the earlier key on a change. The key in use stays.
    #[test]
    fn a_failed_config_write_puts_the_key_file_back() {
        let (_home, p) = set_up_hermes();
        let cfg_path = daemon::config_path(&p.dir);
        let key_path = daemon::connector_dir(&p.dir).join(KEY_FILE);
        let before = std::fs::read_to_string(&cfg_path).unwrap();
        let fail = |_: &Path, _: &Path, _: bool| Err(IpcError::new(code::CONFIG_CHANGED));
        let e = write_ai_key_with(&p.dir, KEY, fail).unwrap_err();
        assert_eq!(code_of(e), code::CONFIG_CHANGED);
        assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), before);
        assert!(!key_saved(&p.dir), "no key file that no config names");
        run(key_save(p.clone(), Zeroizing::new(KEY.into()), no_check)).unwrap();
        let e = write_ai_key_with(&p.dir, "sk-or-the-new-one", fail).unwrap_err();
        assert_eq!(code_of(e), code::CONFIG_CHANGED);
        assert_eq!(std::fs::read_to_string(&key_path).unwrap().trim(), KEY);
    }

    /// A setup that can't take the key refuses before the key is sent.
    #[test]
    fn a_setup_that_cannot_take_the_key_never_sends_it() {
        let (_home, p) = set_up_hermes();
        let cfg_path = daemon::config_path(&p.dir);
        let text = std::fs::read_to_string(&cfg_path).unwrap();
        // A key file of the owner's own, elsewhere.
        let elsewhere = p
            .dir
            .join("elsewhere-key")
            .display()
            .to_string()
            .replace('\\', "\\\\");
        std::fs::write(
            &cfg_path,
            text.replace(
                "api_key_env = \"OPENROUTER_API_KEY\"",
                &format!("api_key_env = \"OPENROUTER_API_KEY\"\napi_key_file = \"{elsewhere}\""),
            ),
        )
        .unwrap();
        let sent = std::sync::atomic::AtomicBool::new(false);
        let e = run(key_save(p.clone(), Zeroizing::new(KEY.into()), |_| {
            sent.store(true, std::sync::atomic::Ordering::SeqCst);
            std::future::ready(Accepts::Yes)
        }))
        .unwrap_err();
        assert_eq!(code_of(e), code::CONFIG_CHANGED);
        assert!(!sent.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!key_saved(&p.dir));
    }

    /// C16: only an OpenRouter key, and only one OpenRouter accepts, is
    /// saved; a refused one writes nothing and is never sent when its shape
    /// is wrong.
    #[test]
    fn a_key_that_is_not_openrouter_s_or_that_it_refuses_writes_nothing() {
        let (_home, p) = set_up_hermes();
        let before = std::fs::read_to_string(daemon::config_path(&p.dir)).unwrap();
        let sent = std::sync::atomic::AtomicBool::new(false);
        let e = run(key_save(
            p.clone(),
            Zeroizing::new("sk-ant-0123456789".into()),
            |_| {
                sent.store(true, std::sync::atomic::Ordering::SeqCst);
                std::future::ready(Accepts::Yes)
            },
        ))
        .unwrap_err();
        assert_eq!(code_of(e), code::AI_KEY_REFUSED);
        assert!(!sent.load(std::sync::atomic::Ordering::SeqCst));
        let e = run(key_save(p.clone(), Zeroizing::new(KEY.into()), |_| {
            std::future::ready(Accepts::No)
        }))
        .unwrap_err();
        assert_eq!(code_of(e), code::AI_KEY_REFUSED);
        assert!(!key_saved(&p.dir));
        assert_eq!(
            std::fs::read_to_string(daemon::config_path(&p.dir)).unwrap(),
            before
        );
        // One OpenRouter accepts is saved.
        run(key_save(p.clone(), Zeroizing::new(KEY.into()), |_| {
            std::future::ready(Accepts::Yes)
        }))
        .unwrap();
        assert!(key_saved(&p.dir));
    }

    #[test]
    fn only_a_refusal_of_the_key_is_a_no() {
        assert_eq!(accepts_of(200), Accepts::Yes);
        assert_eq!(accepts_of(401), Accepts::No);
        assert_eq!(accepts_of(403), Accepts::No);
        for s in [301, 402, 404, 429, 500, 503] {
            assert_eq!(accepts_of(s), Accepts::Unknown, "{s}");
        }
    }

    /// OpenClaw (C16 part 3): the key file, then its copies switched on
    /// with it (on Windows nothing: no copies there yet).
    #[test]
    fn an_openclaw_save_switches_its_copies_on() {
        let (_home, p) = set_up_hermes();
        let cfg_path = daemon::config_path(&p.dir);
        let oc = p.dir.join("openclaw.json");
        std::fs::write(&oc, "{}\n").unwrap();
        let before = format!(
            "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:1\"\nconfig_path = {oc:?}\nopenclaw_bin = {:?}\n[[agents]]\nid = \"main\"\n",
            p.dir.join("no-openclaw"),
        );
        std::fs::write(&cfg_path, &before).unwrap();
        daemon::ConnectorConfig::load(&cfg_path).unwrap();
        let r = run(key_save(p.clone(), Zeroizing::new(KEY.into()), no_check));
        if cfg!(windows) {
            assert_eq!(code_of(r.unwrap_err()), code::AI_KEY_NO_COPIES);
            assert!(!key_saved(&p.dir));
            assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), before);
            return;
        }
        r.unwrap();
        assert!(key_saved(&p.dir));
        let cfg = daemon::ConnectorConfig::load(&cfg_path).unwrap();
        assert_eq!(cfg.per_requester_agents(), ["main"]);
        let daemon::RuntimeConfig::Openclaw { model: Some(m), .. } = &cfg.runtime else {
            panic!("no model");
        };
        assert!(m.friends);
        assert_eq!(
            m.api_key_file.as_deref(),
            Some(daemon::connector_dir(&p.dir).join(KEY_FILE).as_path())
        );
    }

    /// "Remove key": the file goes; a second remove is no error; the config
    /// stays.
    #[test]
    fn remove_takes_the_key_file_away_and_keeps_the_config() {
        let (_home, p) = set_up_hermes();
        run(key_save(p.clone(), Zeroizing::new(KEY.into()), no_check)).unwrap();
        let cfg = std::fs::read_to_string(daemon::config_path(&p.dir)).unwrap();
        assert_eq!(key_remove(&p).unwrap(), json!({"removed": true}));
        assert!(!key_saved(&p.dir));
        assert_eq!(key_remove(&p).unwrap(), json!({"removed": true}));
        assert_eq!(
            std::fs::read_to_string(daemon::config_path(&p.dir)).unwrap(),
            cfg
        );
        let not_yet = Place {
            set_up: false,
            ..p.clone()
        };
        assert_eq!(code_of(key_remove(&not_yet).unwrap_err()), code::NOT_SET_UP);
    }

    /// A link inside the profile that leads out of it does not count as inside.
    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_profile_is_not_inside_it() {
        let home = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let home_p = std::fs::canonicalize(home.path()).unwrap();
        std::os::unix::fs::symlink(out.path(), home_p.join("link")).unwrap();
        assert!(!inside_profile(
            &home_p.join("link").join("batonly"),
            Some(&home_p)
        ));
        assert!(inside_profile(
            &home_p.join(".config").join("batonly"),
            Some(&home_p)
        ));
    }
}
