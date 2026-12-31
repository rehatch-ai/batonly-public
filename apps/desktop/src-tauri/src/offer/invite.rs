//! "Copy invite link" on "What should your agent offer?" (C44 part 2,
//! #1445). Four `sharing`-only commands, each with its label check first:
//!
//! - [`offer_invite_facts`]: what the press needs to know before any link
//!   is made: the program, whether this is Windows, whether an AI key for
//!   friends' cards is saved, whether the owner's own OpenClaw API key pays
//!   (C85, found for certain, read-only), whether a person has access now
//!   (and who, by the name the owner typed or the device's kind, never the
//!   device's own name), and where sharing stands. The page decides with C17's
//!   `atCopyInvite` (the key box, the Windows "already lent" box, or a copy)
//!   and Dee's lines for sharing that isn't running. Reads only.
//! - [`offer_invite_copy`]: makes one invite link (`invite.make`, which
//!   widens: `confirmed: true`, only from here, behind the terms gate; the
//!   press in this window is the yes, N10 § 2.3) and takes it once
//!   (`invite.link`). The link goes to the page once, for the clipboard; it
//!   is never logged, kept or sent in an event.
//! - [`offer_invite_stop`]: ends the one link `offer_invite_copy` just made
//!   when the clipboard refuses it, so no live link stays unknown to the
//!   owner. Takes the link, sends the connector only its one-way reference
//!   (`invite.stop`), and returns success or failure; it never logs or keeps
//!   the link. `sharing` only; no terms gate (it only narrows).
//! - [`sharing_see_why`]: "See why" when sharing is switched on but not
//!   working: opens the main window on Settings, Sharing, as the sharing
//!   icon's menu does (`Target::SharingSettings`). Changes nothing.
//!
//! Errors are `{code}`: `wrong_window`, `terms_not_accepted`, `not_set_up`,
//! the owner's invite codes and the connector's own (`no_connector`,
//! `connector_not_running`, `connect_failed`; [`INVITE_CODES`]), or
//! `command_failed`. The page says each in `FAILURE_WORDS` or its general
//! words; `invite.six_words_on` has Dee's own line.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tauri::{AppHandle, Manager as _, Runtime, State, Webview};

use crate::approvals::Approvals;
use crate::billing::IpcError;
use crate::connector_service::{self, State as Service};
use crate::windows::{self, Window};

/// `invite.make` waits up to 30 s for the relay and may wait in the queue
/// first; the CLI waits 60 s by default too.
const MAKE_WITHIN: Duration = Duration::from_secs(60);
/// `invite.link` is a read from memory. Neither call is sent again on a
/// lost connection: a link is handed out once.
const LINK_WITHIN: Duration = Duration::from_secs(10);
/// `invite.stop` is a queued commit (store and relay close); the app waits
/// at most as long as the read above.
const STOP_WITHIN: Duration = Duration::from_secs(10);

/// The owner's codes of making a link (errors.md § Invite), and the
/// connector's own when it can't be reached; any other is `command_failed`.
pub(crate) const INVITE_CODES: &[&str] = &[
    "invite.clock_off",
    "invite.link_gone",
    "invite.not_connected",
    "invite.not_kept",
    "invite.relay_refused",
    "invite.relay_too_old",
    "invite.six_words_on",
    "invite.stopped",
    "invite.too_many_links",
    "invite.unknown_link",
    "no_connector",
    "connector_not_running",
    "connect_failed",
];

fn ipc_of(code: &str) -> IpcError {
    IpcError::new(
        INVITE_CODES
            .iter()
            .find(|c| **c == code)
            .copied()
            .unwrap_or("command_failed"),
    )
}

/// Where sharing stands for the press (Dee, 16 Dec): `on` (the connector
/// answers), `starting` (it runs and is not taking commands yet, or the
/// connection is being made again), `off` (the owner turned it off, or it
/// is set up with no background part installed: Settings says "Sharing is
/// off" for both, and turning on installs it in this window) or
/// `not_working` (switched on and not running, or anything else), or
/// `paused` (C61, Petra's Should line, 17 Dec: it runs, and the lockdown
/// refuses the runtime): no new link is handed out for an agent that is
/// refusing cards.
pub(crate) fn sharing_of(state: &Service) -> &'static str {
    match state {
        Service::Running {
            paused: Some(_), ..
        } => "paused",
        Service::Running { .. } => "on",
        Service::Starting | Service::ConnectFailed => "starting",
        Service::Disabled { .. } | Service::NoService | Service::NotInstalled { .. } => "off",
        Service::NotSetUp
        | Service::InstalledStopped { .. }
        | Service::Unreachable { .. }
        | Service::NeedsRestart
        | Service::Refused { .. } => "not_working",
    }
}

/// Who has access now (C17: "a live grant, removed people not counted"),
/// from `peers.list` and `grants.list`. A grant whose state can't be told,
/// a list that was cut or could not be read, counts as somebody: the press
/// then shows the box rather than copying. A device marked as the owner's
/// own is not a person and does not count. The holder is told by the name
/// the owner typed or the device's kind only (`personName` on the page),
/// never by the name the device gave itself.
pub(crate) fn access_of(peers: Option<&Value>, grants: Option<&Value>) -> (bool, Value) {
    let rows = |v: Option<&Value>, key: &str| -> Option<Vec<Value>> {
        v.and_then(|v| v.get(key))
            .and_then(Value::as_array)
            .cloned()
    };
    let cut = |v: Option<&Value>, key: &str| {
        v.and_then(|v| v.get("omitted"))
            .and_then(|o| o.get(key))
            .and_then(Value::as_u64)
            .unwrap_or(0)
            > 0
    };
    let (Some(grant_rows), Some(peer_rows)) = (rows(grants, "grants"), rows(peers, "peers")) else {
        return (true, Value::Null);
    };
    let own: std::collections::HashSet<&str> = peer_rows
        .iter()
        .filter(|p| p.get("own_device") == Some(&Value::Bool(true)))
        .filter_map(|p| p.get("peer").and_then(Value::as_str))
        .collect();
    let mut someone = cut(grants, "grants");
    let mut holder: Option<&str> = None;
    for g in &grant_rows {
        let Some(peer) = g
            .get("peer")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
        else {
            someone = true;
            continue;
        };
        if own.contains(peer) {
            continue;
        }
        let states: Vec<&str> = g
            .get("agents")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|x| x.get("holder_state").and_then(Value::as_str).unwrap_or(""))
                    .collect()
            })
            .unwrap_or_default();
        let released = g.get("grant").is_some_and(|x| !x.is_null())
            && !states.is_empty()
            && states.iter().all(|s| *s == "released");
        if !released {
            someone = true;
            holder.get_or_insert(peer);
        }
    }
    let holder = holder
        .and_then(|id| {
            peer_rows
                .iter()
                .find(|p| p.get("peer").and_then(Value::as_str) == Some(id))
        })
        .map_or(Value::Null, |p| {
            // The name the owner typed; the kind only from its closed list
            // (the friend's side says it, invite.md § The kind of device).
            let typed = p.get("typed_name").and_then(Value::as_str);
            let kind = p
                .get("kind")
                .and_then(Value::as_str)
                .and_then(batonly_core::pairing::invite::JoinerKind::parse)
                .map(batonly_core::pairing::invite::JoinerKind::as_str);
            json!({"typedName": typed, "kind": kind})
        });
    (someone, holder)
}

/// Whether the shared OpenClaw agent of the setup in `dir` is paid with
/// the owner's own API key, found for certain (C85, #1761:
/// `model_login::login_kind`, read-only). False for Hermes, a personal
/// subscription (C44's warning is the one shown then), anything not found
/// for certain, and a setup that can't be read.
pub(crate) fn own_api_key_of(dir: &std::path::Path) -> bool {
    use batonly_connector::daemon::{self, model_login};
    daemon::ConnectorConfig::load(&daemon::config_path(dir))
        .is_ok_and(|cfg| model_login::login_kind(&cfg).is_owner_api_key())
}

/// Whether the app can see that the shared agent's model uses an API key:
/// OpenClaw when [`own_api_key_of`] finds the owner's API key for certain;
/// Hermes because its shared home is served only on a key (`openrouter` or
/// `custom`); false for the fake runtime and anything that cannot be read.
/// When false, the subscription warning and its tick box are due.
pub(crate) fn sees_agent_api_key(dir: &std::path::Path) -> bool {
    use batonly_connector::daemon::{self, RuntimeConfig};
    let Ok(cfg) = daemon::ConnectorConfig::load(&daemon::config_path(dir)) else {
        return false;
    };
    match &cfg.runtime {
        RuntimeConfig::Hermes { .. } => true,
        RuntimeConfig::Openclaw { .. } => own_api_key_of(dir),
        RuntimeConfig::Fake { .. } => false,
    }
}

/// What a press of "Copy invite link" needs to know first. `sharing` only;
/// reads only.
///
/// # Errors
///
/// `wrong_window`, `not_set_up`.
#[tauri::command]
pub async fn offer_invite_facts<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Arc<Approvals>>,
) -> Result<Value, IpcError> {
    windows::require(&webview, Window::Sharing)?;
    let place = tauri::async_runtime::spawn_blocking(crate::share_setup::locate)
        .await
        .map_err(|_| IpcError::new("command_failed"))?
        // Its codes can carry paths; this window is told none.
        .map_err(|_| IpcError::new("command_failed"))?;
    if !place.set_up {
        return Err(IpcError::new("not_set_up"));
    }
    let key_saved = crate::share_setup::key_saved(&place.dir);
    let runtime = crate::ai_key::runtime_of(&place);
    // C85: the owner's own API key, found for certain, read-only (files and
    // SQLite: off the async runtime). A yes or no only, never a key.
    let dir = place.dir.clone();
    let own_api_key = tauri::async_runtime::spawn_blocking(move || own_api_key_of(&dir))
        .await
        .unwrap_or(false);
    let client = state.control().cloned();
    let sharing =
        match connector_service::current(&connector_service::Host::system(), client.as_ref()).await
        {
            Ok(s) => sharing_of(&s.state),
            Err(_) => "not_working",
        };
    let (someone, holder) = match (sharing, client.as_ref()) {
        ("on", Some(c)) => {
            let peers = crate::control_client::ops::peers(c).await.ok();
            let grants = crate::control_client::ops::grants(c).await.ok();
            access_of(peers.as_ref(), grants.as_ref())
        }
        // Not readable now: somebody, as above.
        _ => (true, Value::Null),
    };
    Ok(json!({
        "runtime": runtime,
        "windows": cfg!(windows),
        "keySaved": key_saved,
        "ownApiKey": own_api_key,
        "someoneHasAccess": someone,
        "holder": holder,
        "sharing": sharing,
    }))
}

/// One invite link, taken once, for the clipboard. `sharing` only, behind
/// the terms gate: `invite.make` widens who can get in, and the press here
/// is its yes. Answers `{link}`.
///
/// # Errors
///
/// `wrong_window`, `terms_not_accepted`, the codes of [`INVITE_CODES`], or
/// `command_failed`.
#[tauri::command]
pub async fn offer_invite_copy<R: Runtime>(
    webview: Webview<R>,
    app: AppHandle<R>,
    state: State<'_, Arc<Approvals>>,
) -> Result<Value, IpcError> {
    windows::require(&webview, Window::Sharing)?;
    crate::terms::require(&app)?;
    let client = state
        .control()
        .ok_or_else(|| IpcError::new("no_connector"))?;
    let mut ask = Map::new();
    ask.insert("confirmed".to_owned(), Value::Bool(true));
    let made = client
        .call("invite.make", ask, Some("invites"), MAKE_WITHIN, false)
        .await
        .map(|(v, _)| v)
        .map_err(|e| ipc_of(&e.error().code))?;
    let id = made
        .get("invite")
        .and_then(Value::as_str)
        .ok_or_else(|| IpcError::new("command_failed"))?;
    let mut take = Map::new();
    take.insert("invite".to_owned(), Value::String(id.to_owned()));
    let link = client
        .call("invite.link", take, Some("invites"), LINK_WITHIN, false)
        .await
        .map(|(v, _)| v)
        .map_err(|e| ipc_of(&e.error().code))?;
    match link.get("link").and_then(Value::as_str) {
        Some(l) if l.starts_with("https://") || l.starts_with("batonly://") => {
            Ok(json!({"link": l}))
        }
        _ => Err(IpcError::new("command_failed")),
    }
}

/// Ends the one link just made, when copying it failed: the clipboard
/// refused it, so no unknown live link stays. `sharing` only; no terms gate
/// (it only narrows). Takes the link, sends only its one-way reference
/// (`invite.stop`), and returns success or failure; never logs or keeps it.
///
/// # Errors
///
/// `wrong_window`, the codes of [`INVITE_CODES`], or `command_failed`.
#[tauri::command]
pub async fn offer_invite_stop<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Arc<Approvals>>,
    link: String,
) -> Result<(), IpcError> {
    windows::require(&webview, Window::Sharing)?;
    let stop = stop_params(&link)?;
    let client = state
        .control()
        .ok_or_else(|| IpcError::new("no_connector"))?;
    let _ = client
        .call("invite.stop", stop, Some("invites"), STOP_WITHIN, false)
        .await
        .map_err(|e| ipc_of(&e.error().code))?;
    Ok(())
}

/// `invite.stop`'s arguments for `link`: only its one-way reference, never
/// the link itself. A link that does not parse is refused as
/// `invite.unknown_link`; nothing is logged or kept.
fn stop_params(link: &str) -> Result<Map<String, Value>, IpcError> {
    let link_ref = batonly_connector::invites::link_ref(link)
        .map_err(|_| IpcError::new("invite.unknown_link"))?;
    let mut stop = Map::new();
    stop.insert("link_ref".to_owned(), Value::String(link_ref));
    Ok(stop)
}

/// "See why": the main window comes to the front on Settings, with its
/// Sharing part in view, which says why sharing isn't working (the sharing
/// icon's way in, `Target::SharingSettings`). `sharing` only; opens a page,
/// changes nothing.
///
/// # Errors
///
/// `wrong_window`.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn sharing_see_why<R: Runtime>(webview: Webview<R>) -> Result<(), IpcError> {
    windows::require(&webview, Window::Sharing)?;
    crate::background::open(
        webview.app_handle(),
        crate::notices::Target::SharingSettings,
    );
    Ok(())
}

#[cfg(test)]
mod tests;
