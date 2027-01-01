//! The AI key for friends' cards (C16 part 2, #1417): what the main window
//! may ask about it and do with it. The key is typed and saved only in the
//! `sharing` window (`share_key_save`, which widens what friends get); here
//! are only the row in Settings (whether a key is saved, never the key) and
//! "Remove key", which narrows it. After a save or a removal, sharing that
//! is on starts again, so the key in use is the one saved: with no
//! question, since the person pressed "Save" or "Remove key" for exactly
//! that. When it can't start again, the answer says so.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use serde_json::{Value, json};
use tauri::{AppHandle, Manager as _};

use crate::billing::IpcError;
use crate::confirm::Answer;
use crate::share_setup::{self, Place, code, locate};

/// The app, once its setup ran: [`saved`] restarts sharing through it. Not
/// set in tests, where nothing is restarted.
static APP: OnceLock<AppHandle> = OnceLock::new();

/// Called once from the app's setup.
pub(crate) fn start(app: &AppHandle) {
    let _ = APP.set(app.clone());
}

/// What a key was kept in use after, when sharing could not start again:
/// which of Dee's lines the Settings row shows (`lib/aiKey.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeptAfter {
    /// "Remove key": the removed key is still used.
    Removed,
    /// A new key saved over one there before: the old key is still used.
    Changed,
}

impl KeptAfter {
    fn word(self) -> &'static str {
        match self {
            Self::Removed => "removed",
            Self::Changed => "changed",
        }
    }
}

/// The connector run that kept the key it read at its start: the line
/// shows while that run is the one running (`boot`, its `hello` start ID;
/// `None` when it could not be read: then until sharing is seen off).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Kept {
    after: KeptAfter,
    boot: Option<String>,
}

/// Set when a restart after a save or a removal could not be done; taken
/// away once sharing is off or runs as a new start ([`still_kept`]). In
/// memory only: a new app start reads no line.
static KEPT: Mutex<Option<Kept>> = Mutex::new(None);

fn kept() -> std::sync::MutexGuard<'static, Option<Kept>> {
    KEPT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The mark after a restart that was tried: a failed one (after a removal
/// or a change) names the run that held the key before it (`boot_before`,
/// read before the restart); one that worked takes any mark away (the new
/// run reads the key file as it is).
fn mark(
    current: &mut Option<Kept>,
    restarted: &Restart,
    after: Option<KeptAfter>,
    boot_before: Option<String>,
) {
    match (restarted, after) {
        (Restart::Done, _) => *current = None,
        (Restart::Failed(_), Some(after)) => {
            *current = Some(Kept {
                after,
                boot: boot_before.filter(|b| !b.is_empty()),
            });
        }
        _ => {}
    }
}

/// Sharing was started, restarted or installed from the app (`action` of
/// `connector_start`, `connector_restart`, `turn_on::sharing_turn_on`): the run
/// that kept an old key is gone, so the row's line goes. `already_running`
/// started nothing.
pub(crate) fn sharing_started<E>(answer: &Result<serde_json::Map<String, Value>, E>) {
    if let Ok(a) = answer
        && a.get("action").and_then(Value::as_str) != Some("already_running")
    {
        *kept() = None;
    }
}

/// Whether the run that kept the old key may still be the one running:
/// running with the same start ID (or one that can't be read), or a state
/// on the way (starting, a socket not reached). Off, not set up, or a new
/// start: no.
pub(crate) fn still_kept(
    kept_boot: Option<&str>,
    state: &crate::connector_service::State,
    boot_now: Option<&str>,
) -> bool {
    use crate::connector_service::State;
    match state {
        State::Running { .. } => match (kept_boot, boot_now) {
            (Some(then), Some(now)) => then == now,
            _ => true,
        },
        State::Starting
        | State::NeedsRestart
        | State::ConnectFailed
        | State::Unreachable { .. } => true,
        _ => false,
    }
}

/// What came of starting sharing again after a save or a removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Restart {
    /// Sharing was off (or there is no app to act through): the connector
    /// reads the key file at its next start.
    NotOn,
    /// Sharing was on and started again: it reads the key file anew.
    Done,
    /// Sharing is on and could not be started again (`code`, the refusal:
    /// no service manager, no service of ours for a connector run by hand,
    /// a changed or unsafe unit, or a restart that failed). The connector
    /// that runs keeps the key it read at its start until it stops.
    Failed(String),
}

impl Restart {
    /// What a restart that was tried came to.
    fn of<T>(result: Result<T, crate::approvals::DecideError>) -> Self {
        match result {
            Ok(_) => Self::Done,
            Err(e) => Self::Failed(e.code),
        }
    }

    /// Add to an answer (`{removed: true}`, `{saved: true}`) that sharing
    /// that is on still runs on the key it read before: `restarted: false`
    /// and `restartCode`. Unchanged otherwise.
    pub(crate) fn add_to(&self, answer: &mut Value) {
        if let (Self::Failed(code), Some(map)) = (self, answer.as_object_mut()) {
            map.insert("restarted".to_owned(), json!(false));
            map.insert("restartCode".to_owned(), json!(code));
        }
    }
}

/// The key was saved (`share_key_save`): sharing, if on, starts again on it.
/// The answer of the save says when that could not be done.
/// `had_key`: a key was saved before this one (only then is an old key
/// still in use when the restart fails).
pub(crate) async fn saved(had_key: bool) -> Restart {
    match APP.get() {
        Some(app) => restart_if_on(&app.clone(), had_key.then_some(KeptAfter::Changed)).await,
        None => Restart::NotOn,
    }
}

/// Start sharing again when it is on, so the connector reads the key file
/// anew. Off, it reads it at its next start. No question: the person's
/// press asked for this. The tray and the window hear the new state. When it
/// fails, the run that keeps the key is remembered for the row's line
/// (`after`).
async fn restart_if_on(app: &AppHandle, after: Option<KeptAfter>) -> Restart {
    use crate::connector_service::{self as service, State};
    let simulated = app
        .try_state::<crate::AppState>()
        .is_some_and(|s| s.backend_kind == "mock");
    let client = app
        .try_state::<Arc<crate::approvals::Approvals>>()
        .and_then(|a| service::client_if_any(&a, simulated).ok().flatten());
    let host = service::Host::system();
    let on = matches!(
        service::current(&host, client.as_ref())
            .await
            .map(|s| s.state),
        Ok(State::Running { .. } | State::Starting | State::NeedsRestart | State::ConnectFailed)
    );
    if !on {
        return Restart::NotOn;
    }
    // The run that holds the key now, read before the restart: a restart
    // that times out may still finish in the background, and a boot read
    // after it would name the new run.
    let boot_before = match (&client, after) {
        (Some(c), Some(_)) => c.boot().await.ok(),
        _ => None,
    };
    let restarted = Restart::of(service::restart(&host, |_q| async { Answer::Yes }).await);
    if let Restart::Failed(code) = &restarted {
        batonly_core::elog!("batonly-desktop: AI key: sharing not started again ({code})");
    }
    mark(&mut kept(), &restarted, after, boot_before);
    if let Some(shown) = app.try_state::<Arc<service::Shown>>() {
        service::republish(app, &shown, client.as_ref()).await;
    }
    restarted
}

/// The runtime a set-up connector shares, as the key box names it:
/// `"hermes"`, `"openclaw"`, or null (not set up, or unreadable).
pub(crate) fn runtime_of(place: &Place) -> Value {
    use batonly_connector::daemon::{self, RuntimeConfig};
    if !place.set_up {
        return Value::Null;
    }
    match daemon::ConnectorConfig::load(&daemon::config_path(&place.dir)).map(|c| c.runtime) {
        Ok(RuntimeConfig::Hermes { .. }) => json!("hermes"),
        Ok(RuntimeConfig::Openclaw { .. }) => json!("openclaw"),
        Ok(RuntimeConfig::Boxed { .. }) => json!("boxed"),
        _ => Value::Null,
    }
}

/// `{saved, runtime}` for the Settings row: whether an AI key is saved (the
/// file is there; it is not read) and which runtime the box speaks of. On
/// Windows an OpenClaw setup is null: its copies are not available there
/// yet (`per_requester_windows_acl`, #668), so the row is not shown.
pub(crate) fn status(place: &Place) -> Value {
    json!({
        "saved": place.set_up && share_setup::key_saved(&place.dir),
        "runtime": offered(runtime_of(place), cfg!(windows)),
    })
}

/// The runtime the row is shown for: OpenClaw not on Windows (C16 part 3).
pub(crate) fn offered(runtime: Value, windows: bool) -> Value {
    if windows && runtime == "openclaw" {
        Value::Null
    } else {
        runtime
    }
}

/// Settings, Sharing: whether an AI key is saved, and `keptAfter`
/// (`"removed"`, `"changed"`, or null): sharing could not start again after
/// the last removal or change and the run that kept the old key still runs
/// (Hermes, and OpenClaw since its copies use the key, C16 part 3). Reads only;
/// never the key.
///
/// # Errors
///
/// The connector's folder can't be found.
#[tauri::command]
pub async fn ai_key_status(app: AppHandle) -> Result<Value, IpcError> {
    let mut answer = tauri::async_runtime::spawn_blocking(|| locate().map(|p| status(&p)))
        .await
        .map_err(|_| IpcError::new(code::INTERNAL))??;
    // Hermes, and OpenClaw, whose copies use the key (C16 part 3).
    let line = if answer["runtime"].is_null() {
        None
    } else {
        kept_line(&app).await
    };
    if let Some(map) = answer.as_object_mut() {
        map.insert("keptAfter".to_owned(), json!(line.map(KeptAfter::word)));
    }
    Ok(answer)
}

/// The row's line, if the run that kept the old key may still run; the
/// mark goes once it can't ([`still_kept`]).
async fn kept_line(app: &AppHandle) -> Option<KeptAfter> {
    use crate::connector_service as service;
    let mark = kept().clone()?;
    let simulated = app
        .try_state::<crate::AppState>()
        .is_some_and(|s| s.backend_kind == "mock");
    let client = app
        .try_state::<Arc<crate::approvals::Approvals>>()
        .and_then(|a| service::client_if_any(&a, simulated).ok().flatten());
    let state = service::current(&service::Host::system(), client.as_ref())
        .await
        .ok()?
        .state;
    let boot_now = match (&state, &client) {
        (service::State::Running { .. }, Some(c)) => c.boot().await.ok(),
        _ => None,
    };
    if still_kept(mark.boot.as_deref(), &state, boot_now.as_deref()) {
        Some(mark.after)
    } else {
        let mut k = kept();
        // Only this mark: a newer one set meanwhile stays.
        if k.as_ref() == Some(&mark) {
            *k = None;
        }
        None
    }
}

/// Settings, "Remove key", after the person said yes in the app's own
/// question: the key file goes, then sharing, if on, starts again (a setup
/// whose config names the file, Hermes or OpenClaw with copies, can't start
/// without it, so friends find the agent off). When sharing
/// is on and could not start again, the answer says so (`restarted: false`,
/// [`Restart::add_to`]): the connector that runs still pays with the removed
/// key until it stops, and the owner must stop or restart sharing. Narrows what
/// friends get, so the main window may call it; not behind the terms gate,
/// so a person who withdrew may still remove it.
///
/// # Errors
///
/// `share_ai_key_remove_failed` (the key is still there), or the folder's
/// codes.
#[tauri::command]
pub async fn ai_key_remove(app: AppHandle) -> Result<Value, IpcError> {
    let mut removed =
        tauri::async_runtime::spawn_blocking(|| locate().and_then(|p| share_setup::key_remove(&p)))
            .await
            .map_err(|_| IpcError::new(code::INTERNAL))??;
    // A key box left open on "Change key" now speaks of a key that is gone:
    // it closes, so "Add a key" opens the Save form (Randy on 1641).
    crate::sharing_window::close_change_form(&app);
    restart_if_on(&app, Some(KeptAfter::Removed))
        .await
        .add_to(&mut removed);
    Ok(removed)
}

#[cfg(test)]
mod offered_tests;
#[cfg(test)]
mod restart_tests;
