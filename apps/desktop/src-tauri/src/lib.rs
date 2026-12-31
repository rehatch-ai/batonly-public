//! A's desktop app (#15): task inbox, send, progress and results, over an
//! [`backend::AppBackend`]: the relay ([`relay_backend::RelayBackend`]) by
//! default, or the mock with `BATONLY_BACKEND=mock`; see
//! `apps/desktop/README.md`.

use batonly_client::{backend, mock, model, pairing, relay_backend};

// The command list: `build.rs` gives it to tauri-build; here only the tests
// read it (`windows/tests.rs`).
#[cfg(test)]
mod app_commands;
// The AI key for friends' cards (C16 part 2): the Settings row and its removal.
mod ai_key;
mod approvals;
mod attach;
mod background;
mod billing;
mod box_setup;
#[cfg(all(test, any(unix, windows)))]
mod c61_paused_tests;
mod card_box;
mod card_notice;
mod clipboard;
mod confirm;
mod connector_service;
#[cfg(any(unix, windows))]
mod control_client;
mod deep_link;
mod feedback;
mod first_open;
mod friend_pass;
mod friends_notice;
mod install_stop;
#[cfg(target_os = "macos")]
mod instance;
mod kept;
mod key_file_mode;
#[cfg(test)]
mod key_file_mode_tests;
mod key_limits;
#[cfg(test)]
mod key_store_identity_gone_tests;
mod navigation;
mod notices;
mod offer;
mod save_piece;
#[cfg(test)]
mod update_not_installed_tests;
// C60 (#1461): the six old pairing commands cannot be called.
#[cfg(test)]
mod old_pairing_gone_tests;
mod open_arg;
mod own_devices;
mod own_rotation;
mod own_sharer;
mod owner_hand;
mod person_name;
#[cfg(test)]
mod put_away_tests;
mod relay_erase;
mod remove_all;
mod send_failure;
mod settings;
mod share_hermes;
mod share_openclaw;
mod share_setup;
mod sharer;
mod sharer_pair;
mod sharing_window;
mod site;
mod six_words;
mod start_error;
mod starter;
mod terms;
#[cfg(test)]
mod terms_gate_share_tests;
#[cfg(test)]
mod terms_gate_tests;
mod tray_host;
mod turn_on;
mod updates;
mod vitals;
mod web_search;
mod windows;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;

use backend::{AppBackend, EventSink};
use model::{AgentSummary, SendTaskRequest, TaskView};

/// Event the UI listens to; the payload is the full [`TaskView`].
pub const TASK_EVENT: &str = "task-updated";
/// The agent list may have changed; no payload.
pub const AGENTS_EVENT: &str = "agents-updated";
/// The warnings may have changed; no payload.
pub const STATUS_EVENT: &str = "status-updated";
/// The pairing session changed; the payload is the full [`pairing::PairingView`].
pub const PAIRING_EVENT: &str = "pairing-updated";
/// The paired devices may have changed (unpaired, safety code changed).
pub const PEERS_EVENT: &str = "peers-updated";
/// A re-verification changed (a request came in, words can be shown, it
/// ended); the payload is the full list of [`model::ReverifyView`]s.
pub const REVERIFY_EVENT: &str = "reverify-updated";

/// The backend the commands use.
pub struct AppState {
    backend: Arc<dyn AppBackend>,
    backend_kind: &'static str,
    /// Where results go, and what there is to say about it ([`results_dir`]).
    results: Results,
    /// The files A may attach this session ([`attach`]). Only these can be
    /// attached: the web view can name a path, but can't make it attachable.
    picked: Mutex<attach::Picked>,
}

/// Forwards backend updates to the window and the tray, and notifies when
/// a task newly needs A (done, failed, waiting for an answer, not
/// delivered, ended by B): what the notification says is in `notices.rs`.
struct TauriSink(AppHandle);

impl EventSink for TauriSink {
    fn task_updated(&self, previous: Option<&TaskView>, current: &TaskView) {
        let _ = self.0.emit_to(crate::windows::MAIN, TASK_EVENT, current);
        if let Some(bg) = self.0.try_state::<background::Background>() {
            bg.task_seen(current);
            // Queued, not shown here: notifications are batched off this
            // thread (the backend's worker), see `background.rs`.
            bg.task_changed(previous, current);
        }
    }

    fn agents_changed(&self) {
        let _ = self.0.emit_to(crate::windows::MAIN, AGENTS_EVENT, ());
        end_stale_restore(&self.0);
    }

    fn peers_changed(&self) {
        let _ = self.0.emit_to(crate::windows::MAIN, PEERS_EVENT, ());
        end_stale_restore(&self.0);
    }

    fn status_changed(&self) {
        let _ = self.0.emit_to(crate::windows::MAIN, STATUS_EVENT, ());
    }

    fn pairing_changed(&self, view: &pairing::PairingView) {
        let _ = self.0.emit_to(crate::windows::MAIN, PAIRING_EVENT, view);
    }

    fn reverify_changed(&self, views: &[model::ReverifyView]) {
        let _ = self.0.emit_to(crate::windows::MAIN, REVERIFY_EVENT, views);
    }
}

/// After a share was revoked, a device unpaired or its key changed: end a
/// restore of files ("Edit and send again") for an agent that can no longer
/// be sent to, so it doesn't come back to life if the same device is paired
/// again. Asks the backend on a thread of its own: this is called from the
/// backend's worker.
fn end_stale_restore(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(state) = app.try_state::<AppState>() else {
            return;
        };
        // If the agents can't be read just now, the restore is dropped too:
        // it must not survive an unpairing because a read failed.
        let agents = state.backend.agents().ok();
        state
            .picked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keep_restore_only_for(agents.as_deref());
    });
}

/// Stands in when the real backend can't start (e.g. the connector uses the
/// same data directory), so the window opens and says why.
/// Earlier tasks still show, read from the store (with the data directory
/// it is in), if there is one.
struct Unavailable(
    String,
    Option<(batonly_client::store::Store, std::path::PathBuf)>,
);

impl Unavailable {
    /// `deadline`: the failed start's (#1340). Once it has passed (the start
    /// spent it on a store that would not open), the store is not opened
    /// again: the window shows sooner, without the earlier tasks.
    fn new(
        why: String,
        data_dir: &std::path::Path,
        deadline: &batonly_client::store::sqlite_open::Deadline<'_>,
    ) -> Self {
        // Only an existing store: never create one in a directory that
        // belongs to something else (e.g. the connector's).
        let store = (!deadline.passed()
            && batonly_client::requester::store_path(data_dir).is_file())
        .then(|| batonly_client::requester::open_store_by(data_dir, deadline).ok())
        .flatten()
        .map(|s| (s, data_dir.to_path_buf()));
        Self(why, store)
    }
}

impl AppBackend for Unavailable {
    fn agents(&self) -> backend::BackendResult<Vec<AgentSummary>> {
        Ok(Vec::new())
    }
    fn tasks(&self) -> backend::BackendResult<Vec<TaskView>> {
        let Some((store, dir)) = &self.1 else {
            return Ok(Vec::new());
        };
        let mut tasks = store.tasks().unwrap_or_default();
        // With the actions the store's pairs, grants and conversations allow,
        // as the real backend's views carry them.
        if let Err(e) = batonly_client::requester::apply_actions(dir, store, &mut tasks) {
            batonly_core::elog!("batonly: task actions: {e}");
        }
        Ok(tasks)
    }
    fn task(&self, local_id: &str) -> backend::BackendResult<TaskView> {
        let (store, dir) = self
            .1
            .as_ref()
            .ok_or_else(|| backend::BackendError::UnknownTask(local_id.to_owned()))?;
        let mut t = store
            .task(local_id)
            .ok()
            .flatten()
            .ok_or_else(|| backend::BackendError::UnknownTask(local_id.to_owned()))?;
        if let Err(e) =
            batonly_client::requester::apply_actions(dir, store, std::slice::from_mut(&mut t))
        {
            batonly_core::elog!("batonly: task actions: {e}");
        }
        Ok(t)
    }
    fn send(&self, _: SendTaskRequest) -> backend::BackendResult<TaskView> {
        Err(backend::BackendError::Other(self.0.clone()))
    }
    fn answer(&self, _: &str, _: &str) -> backend::BackendResult<TaskView> {
        Err(backend::BackendError::Other(self.0.clone()))
    }
    fn cancel(&self, _: &str) -> backend::BackendResult<TaskView> {
        Err(backend::BackendError::Other(self.0.clone()))
    }
    fn set_sink(&self, _: Arc<dyn EventSink>) {}
    fn warnings(&self) -> Vec<String> {
        vec![self.0.clone()]
    }
}

impl AppState {
    /// The files A may attach, locked.
    fn picked(&self) -> std::sync::MutexGuard<'_, attach::Picked> {
        self.picked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

type CmdResult<T> = Result<T, String>;

/// A command error as it crosses to the web view: English text (most
/// failures, until they are coded), or a code and its parameters
/// (`{code, params}`, ui-contract.md § 2.12.1) where the backend gives one.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(untagged)]
enum CmdError {
    Text(String),
    Coded(billing::IpcError),
}

impl From<billing::IpcError> for CmdError {
    fn from(e: billing::IpcError) -> Self {
        Self::Coded(e)
    }
}

impl From<String> for CmdError {
    fn from(s: String) -> Self {
        Self::Text(s)
    }
}

/// An update that is too large, an install while another runs, an update
/// signed by a retired or unknown release key, and one whose signing time
/// is refused are coded (`update_too_large`, `update_install_running`,
/// `update_key_retired`, `update_key_unknown`, `update_signed_before_seen`,
/// `update_signed_in_future`, ui-contract.md § 0.3), and so are a manifest
/// refused for what it says (`update_signature_invalid`,
/// `update_version_mismatch`, `update_wrong_channel`,
/// `update_outside_repository`, `update_no_platform_entry`, #878); the
/// updater's other failures are still text.
impl From<updates::UpdateError> for CmdError {
    fn from(e: updates::UpdateError) -> Self {
        use updates::UpdateError as U;
        let Some(code) = e.code() else {
            return Self::Text(e.to_string());
        };
        let coded = billing::IpcError::new(code);
        Self::Coded(match e {
            U::TooLarge { what, limit } => coded.with("what", what).with("limit_bytes", limit),
            U::KeyRetired { key_id } | U::KeyUnknown { key_id } => coded.with("key_id", key_id),
            U::SignedBeforeSeen { signed_at, newest } => coded
                .with("signed_at", signed_at)
                .with("newest_seen", newest),
            U::SignedInFuture { signed_at, now } => {
                coded.with("signed_at", signed_at).with("now", now)
            }
            U::InstallRunning | U::Refused { .. } | U::Other(_) => coded,
        })
    }
}

impl From<backend::BackendError> for CmdError {
    fn from(e: backend::BackendError) -> Self {
        match e {
            backend::BackendError::Coded { code, params } => {
                let mut c = billing::IpcError::new(code);
                for (k, v) in params {
                    c = c.with(&k, v);
                }
                Self::Coded(c)
            }
            e => Self::Text(e.to_string()),
        }
    }
}

/// [`off_main`], keeping the backend's coded errors.
async fn off_main_coded<T: Send + 'static>(
    state: &State<'_, AppState>,
    f: impl FnOnce(&dyn AppBackend) -> backend::BackendResult<T> + Send + 'static,
) -> Result<T, CmdError> {
    let b = Arc::clone(&state.backend);
    tauri::async_runtime::spawn_blocking(move || f(b.as_ref()))
        .await
        .map_err(|e| CmdError::Text(e.to_string()))?
        .map_err(CmdError::from)
}

// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
async fn list_agents(state: State<'_, AppState>) -> CmdResult<Vec<AgentSummary>> {
    off_main(&state, |b| b.agents()).await
}

/// Run a backend call that may wait for the network worker on a blocking
/// thread, not the main (UI) thread a sync command would run on.
async fn off_main<T: Send + 'static>(
    state: &State<'_, AppState>,
    f: impl FnOnce(&dyn AppBackend) -> backend::BackendResult<T> + Send + 'static,
) -> CmdResult<T> {
    let b = Arc::clone(&state.backend);
    tauri::async_runtime::spawn_blocking(move || f(b.as_ref()))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// [`off_main`] for a command that rejects with a code and parameters
/// (ui-contract.md § 2.12.1): the backend's code where its refusal has
/// one, else `internal` with the debug text as `params.message`.
async fn off_main_ipc<T: Send + 'static>(
    state: &State<'_, AppState>,
    f: impl FnOnce(&dyn AppBackend) -> backend::BackendResult<T> + Send + 'static,
) -> Result<T, billing::IpcError> {
    let b = Arc::clone(&state.backend);
    tauri::async_runtime::spawn_blocking(move || f(b.as_ref()))
        .await
        .map_err(|e| billing::IpcError::new("internal").with("message", e.to_string()))?
        .map_err(|e| coded(&e))
}

/// A backend error as a code and parameters.
fn coded(e: &backend::BackendError) -> billing::IpcError {
    if let backend::BackendError::Coded { code, params } = e {
        let mut c = billing::IpcError::new(code);
        for (k, v) in params {
            c = c.with(k, v.clone());
        }
        return c;
    }
    match e {
        backend::BackendError::UnknownTask(id) => {
            return billing::IpcError::new("unknown_task").with("local_id", id.clone());
        }
        backend::BackendError::UnknownAgent(key) => {
            return billing::IpcError::new("unknown_agent").with("agent_key", key.clone());
        }
        _ => {}
    }
    match e.code() {
        Some(code) => billing::IpcError::new(code),
        None => billing::IpcError::new("internal").with("message", e.to_string()),
    }
}

// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn list_tasks(state: State<'_, AppState>) -> CmdResult<Vec<TaskView>> {
    state.backend.tasks().map_err(|e| e.to_string())
}

/// The app-wide keep-awake state of Mode 3 turns (ui-contract.md § 2.6.4).
#[tauri::command]
async fn power_status(
    state: State<'_, AppState>,
) -> CmdResult<batonly_client::mode3::view::PowerStatus> {
    let b = Arc::clone(&state.backend);
    tauri::async_runtime::spawn_blocking(move || b.power_status())
        .await
        .map_err(|e| e.to_string())
}

// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn get_task(state: State<'_, AppState>, local_id: String) -> CmdResult<TaskView> {
    state.backend.task(&local_id).map_err(|e| e.to_string())
}

/// Send a task. Its attachments must be files A picked in the dialog, or,
/// with `restore` (the token `restore_files` gave), the files of the ended
/// task being edited and sent again. Rejects with `{code, params}` where
/// the error has a code, among them `spend_cap_missing {field, mode}`, `spend_over_ceiling
/// {field, value, limit}`, `ceiling_unreadable`, `file_not_picked {name}`,
/// `restore_on_follow_up`, `restore_in_use`, `file_missing`, `file_changed`
/// and `file_linked` (each `{name}`), `mode3_needs_own_device {missing}` and the starter
/// codes. Any other failure, a picked path that is not a regular file
/// (`attach::pinned`) among them, still rejects with English text.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
async fn send_task(
    state: State<'_, AppState>,
    billing: State<'_, Arc<billing::Billing>>,
    mut request: SendTaskRequest,
    restore: Option<String>,
) -> Result<TaskView, CmdError> {
    // Taken out in one step, under the lock: a pick, and a restore, is good
    // for one send, also when two sends arrive at once.
    // Every failure below writes an app.log line naming it (`send_failure`,
    // C53): a code or a kind, never the error's text.
    let claim = state
        .picked()
        .claim(&request, restore.as_deref())
        .inspect_err(|_| send_failure::note("files_picked"))?;
    // The real backend hashes what it uploads and checks it; the simulated
    // peers don't, so the hash a later restore needs is taken here.
    let hash_here = state.backend_kind == "mock";
    // Looks at the files (and may hash them): off the main thread. If
    // that fails outright (it panicked), what was taken is given back:
    // nothing was sent.
    let check = claim.clone();
    let checked = tauri::async_runtime::spawn_blocking(move || {
        let checked = attach::checked_attachments(&check, &mut request, hash_here);
        (request, checked)
    })
    .await;
    let request = match checked {
        Ok((request, Ok(()))) => request,
        Ok((_, Err(e))) => {
            send_failure::note("attachments");
            state.picked().release(claim);
            return Err(e);
        }
        Err(e) => {
            send_failure::note("attachments_stopped");
            state.picked().release(claim);
            return Err(e.to_string().into());
        }
    };
    // A task A pays for gets a key minted now: not while a new management
    // key is being checked and saved (`Billing::turn`). A free send (Mode 1)
    // may mint one too, when "use my key automatically" is on and none is
    // left. The setting can be turned on, and a key save started, between
    // looking at it here and the send, so every Mode 1 send takes the turn
    // (`billing::send_takes_turn`), whatever the setting says now.
    let _turn = if billing::send_takes_turn(request.mode) {
        Some(billing.turn().await)
    } else {
        None
    };
    // The send runs off the main thread; a send that stopped there (it
    // panicked) is named too (`send_stopped`).
    let backend = Arc::clone(&state.backend);
    let sent = match tauri::async_runtime::spawn_blocking(move || backend.send(request)).await {
        Ok(r) => r
            .inspect_err(|e| send_failure::note(e.kind()))
            .map_err(CmdError::from),
        Err(e) => {
            send_failure::note("send_stopped");
            Err(CmdError::Text(e.to_string()))
        }
    };
    match sent {
        Ok(task) => {
            state.picked().finish(&claim);
            Ok(task)
        }
        // A send that fails queued nothing (uploads are deleted again), so
        // A can press Send again with the same files.
        Err(e) => {
            state.picked().release(claim);
            Err(e)
        }
    }
}

/// The task `local_id`, with "already sent again" counted only when this
/// computer has the newer attempt ([`attach::with_known_attempts`]).
fn recorded_task(b: &dyn AppBackend, local_id: &str) -> backend::BackendResult<TaskView> {
    let task = b.task(local_id)?;
    if !task.resubmitted {
        return Ok(task);
    }
    Ok(attach::with_known_attempts(task, &b.tasks()?))
}

/// Ends the open "attach these files again?" question when dropped, however
/// `restore_files` ends.
struct AskingGuard<'a>(&'a AppState);

impl Drop for AskingGuard<'_> {
    fn drop(&mut self) {
        self.0.picked().stop_asking();
    }
}

/// Ask A, in a system dialog owned by the main window, whether to attach
/// `files` (of `task`) again. Doesn't hold a runtime thread while A decides.
/// It is the app's one system dialog while it is up (`confirm::hold_dialog`).
///
/// # Errors
///
/// `dialog_open`: another dialog of the app is open; nothing was asked.
async fn ask_to_attach(
    app: &AppHandle,
    task: &TaskView,
    files: &[model::Attachment],
) -> Result<bool, billing::IpcError> {
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
    let hold =
        confirm::hold_dialog().ok_or_else(|| billing::IpcError::new(confirm::DIALOG_OPEN))?;
    let (answer, mut answered) = tauri::async_runtime::channel::<bool>(1);
    let mut dialog = app
        .dialog()
        .message(confirm::message_text(
            &attach::question(task, files),
            confirm::MESSAGE_IS_FORMAT,
        ))
        .title("Edit and send again")
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Attach".into(),
            "Don't attach".into(),
        ));
    if let Some(window) = app.get_webview_window("main") {
        dialog = dialog.parent(&window);
    }
    dialog.show(move |attach| {
        drop(hold);
        let _ = answer.try_send(attach);
    });
    // A dialog that goes away without an answer attaches nothing.
    Ok(answered.recv().await.unwrap_or(false))
}

/// "Edit and send again" of the ended task `local_id`: which of its files
/// are still on this computer exactly as that task sent them, and a token
/// that lets one send to the same agent attach them. The paths, sizes and
/// hashes come from A's own store, never from the web view, which names
/// only the task; and A is asked in a system dialog, which the web view
/// can't answer, before anything becomes attachable. One such question at
/// a time: a call while one is open is refused as busy. After the answer,
/// the task and its agent are read again, since A may have taken long. A
/// later call replaces the token.
#[tauri::command]
async fn restore_files(
    app: AppHandle,
    state: State<'_, AppState>,
    local_id: String,
) -> Result<attach::RestoredFiles, billing::IpcError> {
    let id = local_id.clone();
    let task = off_main_ipc(&state, move |b| recorded_task(b, &id)).await?;
    state.picked().start_asking(&task.agent_key)?;
    let _asking = AskingGuard(state.inner());
    // Reads and hashes the files: off the main thread.
    let (task, files) = tauri::async_runtime::spawn_blocking(move || {
        let files = attach::look(&task);
        (task, files)
    })
    .await
    .map_err(|_| billing::IpcError::internal())?;
    let mut files = files?;
    if !files.available.is_empty() {
        if ask_to_attach(&app, &task, &files.available).await? {
            // Still an ended task that wasn't sent again, to an agent that
            // is still shared, on a device still paired and confirmed.
            let now = off_main_ipc(&state, move |b| recorded_task(b, &local_id)).await?;
            let agents = off_main(&state, |b| b.agents()).await.ok();
            attach::still_restorable(&now, agents.as_deref())?;
        } else {
            files.available.clear();
            files.declined = true;
        }
    }
    let token = attach::new_token()?;
    state.picked().begin(&task, files, token)
}

/// The dialog that asked for the restore `token` closed, or A picked
/// another agent there: its files are no longer attachable.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn forget_restore(state: State<'_, AppState>, token: String) {
    state
        .picked
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .forget(&token);
}

/// Files picked in the system dialog that are no longer in the Send dialog
/// (taken off there, or the dialog closed): not attachable any more.
/// `None`: every dialog pick. A pick a send has already taken is that
/// send's and is not affected.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn forget_picks(state: State<'_, AppState>, paths: Option<Vec<String>>) {
    state.picked().forget_picks(paths.as_deref());
}

// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
async fn answer_task(
    state: State<'_, AppState>,
    local_id: String,
    text: String,
) -> CmdResult<TaskView> {
    off_main(&state, move |b| b.answer(&local_id, &text)).await
}

// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
async fn cancel_task(state: State<'_, AppState>, local_id: String) -> CmdResult<TaskView> {
    off_main(&state, move |b| b.cancel(&local_id)).await
}

/// Send an interrupted task again; returns the new attempt.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
async fn resubmit_task(
    state: State<'_, AppState>,
    billing: State<'_, Arc<billing::Billing>>,
    local_id: String,
) -> CmdResult<TaskView> {
    // As for a send: a new key is minted for a task A pays for.
    let pays = state
        .backend
        .task(&local_id)
        .is_ok_and(|t| billing::pays_for_ai(t.mode));
    let _turn = if pays {
        Some(billing.turn().await)
    } else {
        None
    };
    off_main(&state, move |b| b.resubmit(&local_id)).await
}

/// Explain a task reason code for A, if the app knows it, with the task's
/// `reason_params` where they change the sentence (who unpaired or rotated).
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn explain_reason(
    code: String,
    params: Option<serde_json::Map<String, serde_json::Value>>,
) -> Option<String> {
    model::reason::explain_for(&code, &params.unwrap_or_default()).map(str::to_owned)
}

#[derive(serde::Serialize)]
struct AppInfo {
    version: &'static str,
    backend: &'static str,
    /// `None` when results are not saved (`results_note` says why).
    results_dir: Option<String>,
    /// One line about the results folder: why results are not saved, that
    /// a chosen folder is open to other users, or where an earlier
    /// version's results are.
    results_note: Option<String>,
    /// The update channel this build follows, `stable` or `beta` (#404).
    /// Fixed at build time; read-only.
    update_channel: &'static str,
}

// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn app_info(state: State<'_, AppState>) -> AppInfo {
    AppInfo {
        version: batonly_core::VERSION,
        backend: state.backend_kind,
        results_dir: state.results.dir.as_ref().map(|d| d.display().to_string()),
        results_note: state.results.note.clone(),
        update_channel: updates::Channel::BUILT.as_str(),
    }
}

/// Start pairing: show a link, or use the other device's.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
async fn pair_start(
    state: State<'_, AppState>,
    start: pairing::PairStart,
) -> CmdResult<pairing::PairingView> {
    // B's own invitation pasted into the join screen: refused in plain
    // words, as when its link is opened (G9b).
    if let pairing::PairStart::Join { link, .. } = &start
        && sharer_pair::is_own_link(link)
    {
        return Err(sharer_pair::OWN_LINK_MESSAGE.to_owned());
    }
    off_main(&state, move |b| b.pair_start(start)).await
}

/// The relay a pasted pairing link names, shown before Pair is pressed
/// (#144). Only parses the link (and reads this computer's peers), off the
/// main thread: it runs as the link is typed.
#[tauri::command]
async fn pair_link_relay(link: String) -> Option<pairing::LinkRelay> {
    if sharer_pair::is_own_link(&link) {
        return None;
    }
    tauri::async_runtime::spawn_blocking(move || {
        pairing::link_relay(
            &link,
            &relay_backend::default_data_dir(),
            &pairing::default_relay(),
        )
    })
    .await
    .ok()
    .flatten()
}

/// The running or last pairing session.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn pairing_state(state: State<'_, AppState>) -> Option<pairing::PairingView> {
    state.backend.pairing()
}

/// Answer *Match* or *Doesn't match* for `peer` in session `id`. A match
/// is asked again in a system dialog first, with the words and the device
/// the backend shows for that session (AD-09); anything but its yes refuses
/// (the codes of `confirm::Answer::refusal`) and decides nothing.
#[tauri::command]
async fn pair_decide(
    app: AppHandle,
    state: State<'_, AppState>,
    id: u64,
    peer: String,
    matched: bool,
) -> CmdResult<()> {
    if matched {
        let q = confirm::pair_question(state.backend.pairing().as_ref(), id, &peer)
            .ok_or(confirm::CHECK_ENDED)?;
        if let Some(code) = confirm::ask(&app, q).await.refusal() {
            return Err(code.to_owned());
        }
    }
    off_main(&state, move |b| b.pair_decide(id, &peer, matched)).await
}

/// Stop pairing session `id`.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn pair_cancel(state: State<'_, AppState>, id: u64) {
    state.backend.pair_cancel(id);
}

/// Paired devices, devices whose safety code changed, and devices that
/// unpaired this one.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn list_peers(state: State<'_, AppState>) -> CmdResult<Vec<model::PeerView>> {
    state.backend.peers().map_err(|e| e.to_string())
}

/// Open a friend's invite link in this app (C53, #1454): start joining
/// the owner's agent, or say why not (ui-contract.md § 2.2.2). A link this
/// computer made is refused first, so it is never sent anywhere and never
/// spent: its six-word pairing link, as on the join screen, and an invite
/// link of its sharing part ([`own_sharer`]). Nothing is logged of the link.
#[tauri::command]
async fn invite_join(
    app: AppHandle,
    state: State<'_, AppState>,
    approvals: State<'_, Arc<approvals::Approvals>>,
    link: String,
) -> CmdResult<batonly_client::requester::InviteJoinView> {
    use batonly_client::requester::invite_refusal;
    let sharer = match approvals.control() {
        Some(c) => c
            .status()
            .await
            .ok()
            .as_ref()
            .and_then(own_sharer::of_status),
        None => None,
    };
    let set_up = sharer.is_none() && share_setup::locate().is_ok_and(|p| p.set_up);
    let refused = if sharer_pair::is_own_link(&link) {
        Some(invite_refusal::OWN_LINK)
    } else {
        match own_sharer::whose(
            &link,
            sharer.as_deref(),
            own_sharer::dir(&app).as_deref(),
            set_up,
        ) {
            own_sharer::Whose::Mine => Some(invite_refusal::OWN_LINK),
            own_sharer::Whose::Unknown => Some(invite_refusal::OWN_UNKNOWN),
            own_sharer::Whose::Other => None,
        }
    };
    if let Some(code) = refused {
        return Ok(batonly_client::requester::InviteJoinView {
            owner: String::new(),
            name: None,
            state: batonly_client::requester::InviteJoinState::Ended,
            code: Some(code.to_owned()),
            pushed: false,
            may_ask_again: false,
        });
    }
    off_main(&state, move |b| b.invite_join(&link)).await
}

/// The invite attempts this app keeps, newest first.
#[tauri::command]
async fn invite_joins(
    state: State<'_, AppState>,
) -> CmdResult<Vec<batonly_client::requester::InviteJoinView>> {
    off_main(&state, |b| b.invite_joins()).await
}

/// Forget an attempt that ended, once the window showed its end.
#[tauri::command]
async fn invite_dismiss(state: State<'_, AppState>, owner: String) -> CmdResult<()> {
    off_main(&state, move |b| b.invite_dismiss(&owner)).await
}

/// "Remove" a friend's agent (C53, #1454): unpair the owner and erase the
/// cards this computer passed it, with their saved results, for any pair.
/// `true`: some is left (a file in use), and "Finish removing" shows.
#[tauri::command]
async fn friend_agent_remove(state: State<'_, AppState>, owner: String) -> CmdResult<bool> {
    off_main(&state, move |b| b.remove_owner(&owner)).await
}

/// "Finish removing": the erasing left is tried again; `true` while some
/// is still left.
#[tauri::command]
async fn friend_agent_finish_removing(state: State<'_, AppState>) -> CmdResult<bool> {
    off_main(&state, |b| b.finish_removing()).await
}

/// The owners whose removal is not finished.
#[tauri::command]
async fn friend_agent_removals(
    state: State<'_, AppState>,
) -> CmdResult<Vec<batonly_client::requester::Removal>> {
    off_main(&state, |b| b.removals()).await
}

/// Unpair a device (or, for a new key whose safety code wasn't confirmed,
/// "the codes don't match").
#[tauri::command]
async fn unpair_peer(
    state: State<'_, AppState>,
    kept: State<'_, Arc<kept::Kept>>,
    device_id: String,
) -> CmdResult<()> {
    let device = device_id.clone();
    off_main(&state, move |b| b.unpair(&device_id)).await?;
    // Its agents' unsent drafts go with it (AD-10).
    if kept.drop_device(&device) {
        let k = Arc::clone(&kept);
        let _ = tauri::async_runtime::spawn_blocking(move || k.persist()).await;
    }
    Ok(())
}

/// What the window keeps between runs: unsent drafts and the name given
/// when pairing, from the data directory (`kept.rs`, AD-10).
// Off the main thread, as every command that reads a store.
#[tauri::command]
async fn kept_values(kept: State<'_, Arc<kept::Kept>>) -> CmdResult<serde_json::Value> {
    Ok(serde_json::json!({ "values": kept.values(), "seq": kept.seq() }))
}

/// Keep `value` under `key` (`None` removes it). `seq` numbers the
/// window's changes, so one that overtook a newer one is dropped.
#[tauri::command]
async fn keep_value(
    kept: State<'_, Arc<kept::Kept>>,
    key: String,
    value: Option<String>,
    seq: u64,
) -> CmdResult<()> {
    if kept.set(&key, value, seq).map_err(str::to_owned)? {
        let k = Arc::clone(&kept);
        tauri::async_runtime::spawn_blocking(move || k.persist())
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("It couldn't be kept: {e}"))?;
    }
    Ok(())
}

/// Why the web view can't mark a device as the user's own: the mark is
/// set only after the user confirmed it in the app's system confirmation
/// dialog, which is drawn from the backend's own state and is not built
/// yet. Until it is, only `batonly pair own` sets the mark.
const NEEDS_CONFIRMATION_DIALOG: &str = "needs_confirmation_dialog";

/// Mark a paired device as this user's own (mode3.md § 14): **closed**.
/// It always rejects with `needs_confirmation_dialog` and changes
/// nothing, whatever `device_id` is: a command the web view can call must
/// not be able to set the mark by itself. The mark is set through
/// [`AppBackend::mark_own_device`], which takes the proof of a yes in the
/// system confirmation dialog
/// ([`backend::OwnDeviceConfirmation::from_system_dialog`]); that dialog's
/// code path will be the only caller.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
// C60 (#1461): put away. Not in `generate_handler!`, so no screen can call it; kept compiling and tested.
#[allow(dead_code)]
#[tauri::command]
fn mark_own_device(device_id: String) -> Result<(), billing::IpcError> {
    let _ = device_id;
    Err(billing::IpcError::new(NEEDS_CONFIRMATION_DIALOG))
}

/// Withdraw the own-device mark of a paired device. Always allowed; Mode 3
/// between the two devices ends at once.
// C60 (#1461): put away. Not in `generate_handler!`, so no screen can call it; kept compiling and tested.
#[allow(dead_code)]
#[tauri::command]
async fn unmark_own_device(
    state: State<'_, AppState>,
    device_id: String,
) -> Result<(), billing::IpcError> {
    off_main_ipc(&state, move |b| b.unmark_own_device(&device_id)).await
}

/// Re-check a device whose safety code changed: starts a re-verification
/// with its new key and returns it, as [`reverify_start`] does (the words
/// come in `reverify-updated`); the key is trusted only when they match on
/// both screens.
#[tauri::command]
async fn confirm_peer(
    state: State<'_, AppState>,
    device_id: String,
) -> CmdResult<model::ReverifyView> {
    off_main(&state, move |b| b.confirm_peer(&device_id)).await
}

/// Running and last re-verifications, one per device.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn reverifications(state: State<'_, AppState>) -> CmdResult<Vec<model::ReverifyView>> {
    state.backend.reverifications().map_err(|e| e.to_string())
}

/// Start re-verifying a paired device (both users present or on a call).
/// Returns the new re-verification; `reverifications` lists it by the time
/// this answers.
#[tauri::command]
async fn reverify_start(
    state: State<'_, AppState>,
    device_id: String,
) -> CmdResult<model::ReverifyView> {
    off_main(&state, move |b| b.reverify_start(&device_id)).await
}

/// Answer a device's re-verification request `session` (the one shown):
/// `accept` only when its user is with this one now. Nothing is sent before
/// this; a request that replaced the one shown needs its own answer.
#[tauri::command]
async fn reverify_respond(
    state: State<'_, AppState>,
    device_id: String,
    session: String,
    accept: bool,
) -> CmdResult<()> {
    off_main(&state, move |b| {
        b.reverify_respond(&device_id, &session, accept)
    })
    .await
}

/// *Match* (`matched: true`) or *Doesn't match* on a re-verification's
/// words. A match is asked again in a system dialog first, with the words
/// the backend shows for that session (AD-09); anything but its yes refuses
/// (the codes of `confirm::Answer::refusal`) and decides nothing.
#[tauri::command]
async fn reverify_decide(
    app: AppHandle,
    state: State<'_, AppState>,
    device_id: String,
    session: String,
    matched: bool,
) -> Result<(), billing::IpcError> {
    if matched {
        let views = off_main_ipc(&state, |b| b.reverifications()).await?;
        let q = confirm::reverify_question(&views, &device_id, &session)
            .ok_or_else(|| billing::IpcError::new(confirm::CHECK_ENDED))?;
        if let Some(code) = confirm::ask(&app, q).await.refusal() {
            return Err(billing::IpcError::new(code));
        }
    }
    off_main_ipc(&state, move |b| {
        b.reverify_decide(&device_id, &session, matched)
    })
    .await
}

/// Cancel the running re-verification `session` with a device: the one
/// the user was shown. The backend checks the session and cancels in one
/// step; with another session's ID nothing is cancelled and the command
/// rejects with `reverify_session_mismatch` (`reverify_not_running` when
/// it has already ended).
#[tauri::command]
async fn reverify_cancel(
    state: State<'_, AppState>,
    device_id: String,
    session: String,
) -> Result<(), billing::IpcError> {
    off_main_ipc(&state, move |b| b.reverify_cancel(&device_id, &session)).await
}

/// Take the finished re-verification `session` with a device off the
/// list. Rejects with `reverify_running` for one that has not ended
/// (cancel it instead) and `reverify_session_mismatch` for another
/// session's ID; nothing changes then.
#[tauri::command]
async fn reverify_dismiss(
    state: State<'_, AppState>,
    device_id: String,
    session: String,
) -> Result<(), billing::IpcError> {
    off_main_ipc(&state, move |b| b.reverify_dismiss(&device_id, &session)).await
}

/// Dismiss the notice that a device unpaired this one.
#[tauri::command]
async fn dismiss_peer_notice(state: State<'_, AppState>, device_id: String) -> CmdResult<()> {
    off_main(&state, move |b| b.dismiss_peer_notice(&device_id)).await
}

/// The grant notices: devices whose re-issued grant offers more (a mode A
/// pays for added, a cap raised), until dismissed or sent to after being
/// shown. Fetched again on `status-updated`.
#[tauri::command]
async fn grant_notices(
    state: State<'_, AppState>,
) -> CmdResult<Vec<batonly_client::requester::GrantNoticeView>> {
    off_main(&state, |b| b.grant_notices()).await
}

/// Dismiss the warning that a device re-issued its grant with more (Mode 2
/// added, a cap raised). A send to that device dismisses it too. With
/// `shown_ms` (`shownMs` from the web view: the `since_ms` of the notice
/// as shown, or the time taken just before it fetched the notices; never
/// the time it drew them), only a notice that has not changed since
/// goes, the rule of a send's `notices_shown_ms`; one that grew after it
/// stays, whole, and is still in `grant_notices`. Without it, the notice
/// goes whatever it holds.
#[tauri::command]
async fn dismiss_grant_notice(
    state: State<'_, AppState>,
    device_id: String,
    shown_ms: Option<u64>,
) -> CmdResult<()> {
    off_main(&state, move |b| {
        b.dismiss_grant_notice(&device_id, shown_ms)
    })
    .await
}

/// Notices about the other devices' agents not yet dismissed
/// (ui-contract.md § 2.3): fetch again on `agents-updated`.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn list_agent_notices(state: State<'_, AppState>) -> CmdResult<Vec<model::AgentNotice>> {
    state.backend.agent_notices().map_err(|e| e.to_string())
}

/// Dismiss a notice about an agent.
#[tauri::command]
async fn dismiss_agent_notice(
    state: State<'_, AppState>,
    device_id: String,
    agent_id: String,
    code: String,
) -> CmdResult<()> {
    off_main(&state, move |b| {
        b.dismiss_agent_notice(&device_id, &agent_id, &code)
    })
    .await
}

/// The current pairing link as an SVG QR code, if one is showing.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn pairing_qr(state: State<'_, AppState>) -> Option<String> {
    match state.backend.pairing()?.stage {
        pairing::PairStage::Link { link, .. } => qr_svg(&link),
        _ => None,
    }
}

/// `text` as a QR code (error correction M, as pairing.md says), as SVG.
fn qr_svg(text: &str) -> Option<String> {
    let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M).ok()?;
    Some(
        code.render::<qrcode::render::svg::Color<'_>>()
            .min_dimensions(240, 240)
            .quiet_zone(true)
            .dark_color(qrcode::render::svg::Color("#000000"))
            .light_color(qrcode::render::svg::Color("#ffffff"))
            .build(),
    )
}

/// A pairing link opened before the window was listening, if any.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn take_pair_link(app: AppHandle) -> Option<String> {
    deep_link::take(&app)
}

/// What a notification click or a tray menu line asked the window to open,
/// if anything (taken once).
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn take_open_target(
    app: AppHandle,
    state: State<'_, background::Background>,
) -> Option<notices::Target> {
    // Settings, Sharing (#1316) waits while a system question is open; the
    // window is told again once it closes.
    match state.take_target_unless_asking(confirm::dialog_open()) {
        background::Taken::Target(t) => t,
        background::Taken::HeldBack => {
            background::open_when_asked(&app);
            None
        }
    }
}

/// Whether closing the window keeps the app running, and whether this
/// desktop has a tray icon to come back from (as last heard). Off the
/// main thread, like every settings command.
#[tauri::command]
async fn background_settings(
    app: AppHandle,
) -> Result<background::BackgroundView, billing::IpcError> {
    tauri::async_runtime::spawn_blocking(move || app.state::<background::Background>().view())
        .await
        .map_err(|_| billing::IpcError::internal())
}

/// What `set_keep_running` answers: the settings now, and whether the
/// change was dropped because a newer one had already been applied (the
/// window then shows what is stored, not what was clicked).
#[derive(serde::Serialize)]
struct KeepRunningReply {
    #[serde(flatten)]
    view: background::BackgroundView,
    superseded: bool,
}

/// Turn "closing the window keeps Batonly running" on or off. Saved in the
/// data directory (`settings.rs`), off the main thread. `seq` numbers the
/// window's changes: one that arrives after a newer one is dropped, so
/// what is saved is the last click, and one far out of range is refused.
#[tauri::command]
async fn set_keep_running(
    app: AppHandle,
    keep: bool,
    seq: u64,
) -> Result<KeepRunningReply, billing::IpcError> {
    tauri::async_runtime::spawn_blocking(move || {
        let bg = app.state::<background::Background>();
        // Linux is asked about its tray now (nothing is asked while the
        // setting is off), before the save: a slow disk doesn't hold the
        // answer up. Until it comes the view says "checking". All of it is
        // inside the change, which holds the settings lock and runs only
        // for a change that applies: the watcher then reads the new
        // setting, and a refused or superseded change leaves the tray
        // state alone (#418 m1).
        let applied = bg.settings.update_in_order(seq, |s| {
            s.keep_running = keep;
            if keep {
                bg.begin_check();
                bg.check_host();
            }
        });
        let applied = applied.map_err(|e| match e {
            settings::OrderedError::OutOfOrder => billing::IpcError::new("out_of_order"),
            settings::OrderedError::Save(kind) => {
                billing::IpcError::new("save_failed").with("kind", format!("{kind:?}"))
            }
        })?;
        Ok(KeepRunningReply {
            view: bg.view(),
            superseded: applied.superseded,
        })
    })
    .await
    .map_err(|_| billing::IpcError::internal())?
}

/// Refuses until the beta terms are accepted (`terms.rs`).
fn gated<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Result<(), CmdError> {
    terms::require(app).map_err(CmdError::Coded)
}

/// A newer version, if there is one (and this build has an updater).
#[tauri::command]
async fn update_check(app: AppHandle) -> Result<Option<updates::Available>, CmdError> {
    gated(&app)?;
    Ok(updates::check(&app).await?)
}

/// What the updater knows for Settings and the update dialog
/// (`update_status`, ui-contract.md § 2.12.7); fetch again on the
/// `update-status` event.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
struct UpdateStatusView {
    /// The last check finished and offered nothing newer.
    up_to_date: bool,
    /// Signing time of the newest release seen on this build's channel
    /// (unix seconds), or null.
    newest_signed_at: Option<u64>,
    /// `{code, params}`: `update_key_changed`, `update_record_damaged`, `update_stale`, `update_never_verified`, `update_not_installed`.
    notices: Vec<billing::IpcError>,
    /// The last check was refused: its `{code, params}` or text, else null.
    refused: Option<CmdError>,
    /// When `refused` was found (unix seconds): it stays until a verified
    /// check clears it, so it can be older than the last check.
    refused_at: Option<u64>,
}

impl From<updates::Status> for UpdateStatusView {
    fn from(s: updates::Status) -> Self {
        Self {
            up_to_date: s.up_to_date,
            newest_signed_at: s.newest_signed_at,
            notices: s
                .notices
                .iter()
                .map(|n| match n {
                    updates::Notice::KeyChanged { retired, trusted } => {
                        billing::IpcError::new(n.code())
                            .with("retired_key_id", retired.as_str())
                            .with("trusted_key_id", trusted.as_str())
                    }
                    updates::Notice::RecordDamaged | updates::Notice::NotInstalled => {
                        billing::IpcError::new(n.code())
                    }
                    updates::Notice::Stale { signed_at } => {
                        billing::IpcError::new(n.code()).with("signed_at", *signed_at)
                    }
                    updates::Notice::NeverVerified { built_at } => {
                        billing::IpcError::new(n.code()).with("built_at", *built_at)
                    }
                })
                .collect(),
            refused: s.refused.map(CmdError::from),
            refused_at: s.refused_at,
        }
    }
}

/// What the updater has seen and noticed this run.
#[tauri::command]
fn update_status() -> UpdateStatusView {
    updates::status().into()
}

/// Download, verify against the release key, install and restart.
#[tauri::command]
async fn update_install(app: AppHandle) -> Result<(), CmdError> {
    gated(&app)?;
    Ok(updates::install(&app).await?)
}

/// Look for updates shortly after start, then every 6 hours (only with
/// the release key built in).
fn watch_updates(handle: AppHandle) {
    if updates::release_keys().is_none() {
        return;
    }
    std::thread::spawn(move || {
        updates::note_unfinished_install(&handle);
        std::thread::sleep(Duration::from_secs(15));
        loop {
            tauri::async_runtime::block_on(updates::check_and_announce(handle.clone()));
            std::thread::sleep(Duration::from_hours(6));
        }
    });
}

/// B's approvals, when this computer also runs the connector (not with
/// simulated peers).
fn start_approvals(app: &tauri::App, mock: bool) {
    let (approvals, shown) = manage_approvals(app, mock);
    approvals::watch(app.handle().clone(), Arc::clone(&approvals));
    if let Some(c) = approvals.control() {
        connector_service::watch(app.handle().clone(), shown, Arc::clone(c));
    }
}

/// The state the sharing commands use. With `mock` (simulated peers, or the
/// terms not accepted) there is no control client, which is what refuses the
/// commands that widen or restore access then (G14A3-3).
fn manage_approvals<R: tauri::Runtime>(
    app: &impl Manager<R>,
    mock: bool,
) -> (Arc<approvals::Approvals>, Arc<connector_service::Shown>) {
    let approvals = Arc::new(approvals::Approvals::new(!mock));
    // The connector's state for the window (#387 G3, `connector-state-updated`).
    let shown = Arc::new(connector_service::Shown::default());
    app.manage(Arc::clone(&shown));
    app.manage(Arc::clone(&approvals));
    (approvals, shown)
}

/// Tasks waiting for B's approval on this computer's connector (#16).
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
async fn approvals_list(
    state: State<'_, std::sync::Arc<approvals::Approvals>>,
) -> CmdResult<approvals::ApprovalsState> {
    // Over the control socket while it is up (#387 PR F3a), else the
    // connector's store, off the main thread.
    Ok(state.current().await)
}

/// The connector's status (`status.get` over its control socket, #387 PR
/// F3a; ui-contract.md § 5.5, § 5.10). Fetch again on
/// `connector-status-updated`, which carries the same result. Fails with
/// `{code, params}`: the connector's refusal, or why the socket can't be
/// used (§ 5.7 step 3: `control_socket_missing`, `starting`,
/// `connect_failed`, `server_not_same_user`, `control_path_unsafe`, ...).
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[cfg(any(unix, windows))]
#[tauri::command]
async fn connector_status(
    state: State<'_, std::sync::Arc<approvals::Approvals>>,
) -> Result<serde_json::Value, approvals::DecideError> {
    match state.control() {
        Some(c) => c.status().await,
        None => Err(approvals::DecideError::code("no_connector")),
    }
}

/// The connector's status: no control socket or pipe on this platform.
#[cfg(not(any(unix, windows)))]
#[tauri::command]
async fn connector_status() -> Result<serde_json::Value, approvals::DecideError> {
    Err(approvals::DecideError::code("control_path_unavailable"))
}

/// What a task is likely to cost, from earlier ones (#46).
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
async fn estimate_cost(
    state: State<'_, AppState>,
    agent_key: String,
    skill_id: Option<String>,
) -> CmdResult<Option<batonly_client::estimate::Estimate>> {
    off_main(&state, move |b| b.estimate(&agent_key, skill_id.as_deref())).await
}

/// The relay connection's state for the window (`clock_off`: this
/// computer's clock is off, so sending pauses). Fetch again on
/// `status-updated`, with the warnings.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn relay_status(state: State<'_, AppState>) -> backend::RelayStatus {
    state.backend.relay_status()
}

/// Problems to show A that aren't about one task (e.g. the store can't save).
/// Not the management key's: AI billing is put away (C60, #1461), so nothing
/// in the window uses the key and no alert is shown for it (Petra, 17 Dec).
/// A key file others can read is set to owner-only at start, with a line in
/// `app.log` ([`key_file_mode`]).
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn warnings(state: State<'_, AppState>) -> WarningsView {
    warnings_view(state.backend.as_ref(), state.results.unsaved.as_deref())
}

/// The warnings banner: first that results are not saved and why
/// (`unsaved`), so it is said on every screen, then the backend's.
fn shown_warnings(backend: &dyn AppBackend, unsaved: Option<&str>) -> Vec<String> {
    unsaved
        .map(str::to_owned)
        .into_iter()
        .chain(without_key_warning(backend))
        .collect()
}

fn without_key_warning(backend: &dyn AppBackend) -> Vec<String> {
    let key = backend.model_key_warning();
    let mut all = backend.warnings();
    all.retain(|w| Some(w) != key.as_ref());
    all
}

/// What the window's warnings area shows, with the clock state it needs,
/// from ONE answer (so the banner and the line can never disagree).
#[derive(serde::Serialize)]
struct WarningsView {
    /// The warnings to list, without the clock line.
    lines: Vec<String>,
    /// This computer's clock is off: the window shows its banner instead
    /// of the line (kept in the backend's `warnings()` for the CLI, #562).
    clock_off: bool,
    /// C89 (#1777): the code of a start that failed for a reason the window has words for:
    /// `app_key_store_canceled` (the owner denied the keychain prompt at start, Mac) or
    /// `app_key_store_identity_gone` (the key store no longer holds this device's identity). Its raw line is not in `lines`
    /// (it stays in app.log); the window shows Dee's words and "Copy details" for the code.
    failure: Option<&'static str>,
}

/// The code the window has words for when the app's own start was stopped by the owner's Deny at the keychain prompt
/// (`key_store_canceled`, from `batonly-core`); a locked keychain and every other key-store failure keep their line.
const APP_KEY_STORE_CANCELED: &str = "app_key_store_canceled";

/// The code for the same start stopped because the key store no longer holds the identity (Mac and Windows have
/// their own words, by the window's platform).
const APP_KEY_STORE_IDENTITY_GONE: &str = "app_key_store_identity_gone";

/// Takes out of `lines` the raw line of a key-store failure the window has words for and answers its code: the
/// owner's Deny at the keychain prompt first, then an identity the key store no longer holds. A locked keychain
/// and every other failure keep their line and give none.
fn take_key_store_failure(lines: &mut Vec<String>) -> Option<&'static str> {
    let denied = lines
        .iter()
        .any(|w| batonly_core::crypto::is_key_store_canceled(w));
    lines.retain(|w| !batonly_core::crypto::is_key_store_canceled(w));
    let gone = lines
        .iter()
        .any(|w| batonly_core::crypto::is_identity_missing(w));
    lines.retain(|w| !batonly_core::crypto::is_identity_missing(w));
    if denied {
        Some(APP_KEY_STORE_CANCELED)
    } else if gone {
        Some(APP_KEY_STORE_IDENTITY_GONE)
    } else {
        None
    }
}

/// The status is read first and the line is looked for in the same pass:
/// the line is always taken out of `lines` (by the constant the backend
/// pushes, not by its words) and, if it was there, `clock_off` is true
/// whatever the status said. So the clock is told by the banner exactly
/// when it is told at all: never twice, never not at all.
fn warnings_view(backend: &dyn AppBackend, unsaved: Option<&str>) -> WarningsView {
    let status = backend.relay_status().clock_off;
    let mut lines = shown_warnings(backend, unsaved);
    // C89: a key-store failure the window has words for is told by its code, not by the raw line.
    let failure = take_key_store_failure(&mut lines);
    let before = lines.len();
    lines.retain(|w| w != batonly_client::requester::CLOCK_OFF_TEXT);
    WarningsView {
        clock_off: status || lines.len() != before,
        lines,
        failure,
    }
}

/// Show a task's saved results folder in Finder / Explorer.
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
fn reveal_results(app: AppHandle, state: State<'_, AppState>, local_id: String) -> CmdResult<()> {
    let task = state.backend.task(&local_id).map_err(|e| e.to_string())?;
    let dir = task
        .results_dir
        .ok_or("this task has no saved results yet")?;
    // Only folders under the app's results directory, compared as real paths,
    // so `..` components and symlinks can't point outside it.
    let real = |p: &std::path::Path| {
        p.canonicalize()
            .map_err(|e| format!("{}: {e}", p.display()))
    };
    let base = state
        .results
        .dir
        .as_deref()
        .ok_or("results are not saved on this computer")?;
    let dir = real(&PathBuf::from(dir))?;
    if !dir.starts_with(real(base)?) {
        return Err("refusing to open a folder outside the results directory".into());
    }
    app.opener()
        .reveal_item_in_dir(&dir)
        .map_err(|e| e.to_string())
}

/// A picked file's path as it is kept: resolved (as the store keeps a sent
/// file's path, so that "Edit and send again" can later tell whether the
/// path still leads to the same place). A link picked as the file itself
/// is not followed: it stays a link, and is refused, never sent as a file
/// A didn't see in the dialog (#143).
fn picked_path(p: &std::path::Path) -> String {
    // A regular file (not a link): its whole path resolved, so the name is
    // the one on disk, however it was typed in the dialog (another case, a
    // short 8.3 name). That is the path a later check compares against.
    let is_file = std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_file());
    if is_file && let Ok(whole) = std::fs::canonicalize(p) {
        return whole.display().to_string();
    }
    // Anything else, a link included: only the folder resolved, so the
    // send's check still sees the link itself and refuses it.
    let resolved = p
        .parent()
        .zip(p.file_name())
        .and_then(|(dir, name)| Some(std::fs::canonicalize(dir).ok()?.join(name)));
    resolved.as_deref().unwrap_or(p).display().to_string()
}

/// Show the system file dialog and return what A picked (regular files only).
/// The dialog runs here, not in the web view, and the picks are remembered so
/// `send_task` accepts only these files.
#[tauri::command]
async fn pick_files(
    app: AppHandle,
    state: State<'_, AppState>,
) -> CmdResult<Vec<model::Attachment>> {
    use tauri_plugin_dialog::DialogExt;
    // The app's one system dialog while the picker is up.
    let hold = confirm::hold_dialog().ok_or(confirm::DIALOG_OPEN)?;
    // Owned by the main window, and doesn't hold a runtime thread while A
    // chooses (as `ask_to_attach`).
    let (answer, mut answered) = tauri::async_runtime::channel::<Option<Vec<_>>>(1);
    let mut dialog = app.dialog().file();
    if let Some(window) = app.get_webview_window("main") {
        dialog = dialog.set_parent(&window);
    }
    dialog.pick_files(move |chosen| {
        drop(hold);
        let _ = answer.try_send(chosen);
    });
    // A dialog that goes away without an answer picks nothing.
    let chosen = answered.recv().await.flatten();
    let Some(chosen) = chosen else {
        return Ok(Vec::new());
    };
    let paths: Vec<String> = chosen
        .into_iter()
        .filter_map(|f| f.into_path().ok())
        .map(|p| picked_path(&p))
        .collect();
    let described = batonly_client::files::describe(&paths)?;
    state
        .picked
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .dialog
        .extend(described.iter().map(|a| a.path.clone()));
    Ok(described)
}

/// Where results go, and what the app says about it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Results {
    /// `None`: results are not saved.
    dir: Option<PathBuf>,
    /// Why results are not saved: for the warnings banner, on every screen.
    unsaved: Option<String>,
    /// Everything there is to say, for Settings: `unsaved`, or that a
    /// chosen folder is open to other users, and where an earlier
    /// version's results are.
    note: Option<String>,
}

impl Results {
    /// From the folder (`None`: there is no home folder to put one in),
    /// its check when the app starts, and the earlier version's results.
    fn from_check(
        dir: Option<PathBuf>,
        check: Option<batonly_client::results::BaseCheck>,
        old: Option<String>,
    ) -> Self {
        let (dir, unsaved, note) = match (dir, check) {
            (Some(dir), Some(check)) if check.usable => (Some(dir), None, check.note),
            (Some(_), Some(check)) => (
                None,
                Some(
                    check
                        .note
                        .unwrap_or_else(|| "Results are not saved.".to_owned()),
                ),
                None,
            ),
            _ => (
                None,
                Some(
                    "Results are not saved: no home folder was found. Set BATONLY_RESULTS_DIR to a folder of your own."
                        .to_owned(),
                ),
                None,
            ),
        };
        let all: Vec<String> = unsaved.iter().cloned().chain(note).chain(old).collect();
        Self {
            dir,
            unsaved,
            note: (!all.is_empty()).then(|| all.join(" ")),
        }
    }
}

/// Where results go: `$BATONLY_RESULTS_DIR`, else `~/Batonly/Tasks`.
/// Not saved without a home folder (never the temp folder, which other
/// users share), or in a folder that can't be used
/// ([`batonly_client::results::prepare_base`]: Batonly's own is made
/// owner-only, one the user chose is left as it is). Results an earlier
/// version saved in the temp folder are closed or pointed out.
fn results_dir(app: &AppHandle) -> Results {
    use batonly_client::results;
    let set = std::env::var_os("BATONLY_RESULTS_DIR").filter(|d| !d.is_empty());
    let chosen = set.is_some();
    let old = results::old_temp_results();
    let dir = results_dir_from(set, app.path().home_dir().ok());
    let check = dir.as_deref().map(|d| results::prepare_base(d, chosen));
    let found = Results::from_check(dir, check, old);
    if let Some(n) = &found.note {
        batonly_core::elog!("batonly: {n}");
    }
    found
}

/// `set` (`$BATONLY_RESULTS_DIR`), else `<home>/Batonly/Tasks`; `None`
/// with neither.
fn results_dir_from(set: Option<std::ffi::OsString>, home: Option<PathBuf>) -> Option<PathBuf> {
    set.filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            home.filter(|h| !h.as_os_str().is_empty())
                .map(|h| h.join("Batonly").join("Tasks"))
        })
}

/// `BATONLY_BACKEND=mock` runs the simulated peers (UI work and demos). Only
/// in a debug build (`pnpm tauri dev`): a release build ignores it (#359).
/// `debug` is whether this is a debug build, `backend` the value of
/// `BATONLY_BACKEND`; the one caller passes `cfg!(debug_assertions)`.
fn use_mock(debug: bool, backend: Option<&str>) -> bool {
    debug && backend == Some("mock")
}

/// The mock's data directory: `$BATONLY_DATA_DIR`, else the app data
/// folder. Its store gets demo tasks on first run ([`mock_on`]).
fn mock_data_dir(handle: &AppHandle) -> tauri::Result<PathBuf> {
    std::env::var_os("BATONLY_DATA_DIR")
        .map(PathBuf::from)
        .map_or_else(|| handle.path().app_data_dir(), Ok)
}

/// The mock on `data_dir`. A store that can't be opened (another
/// schema version, damaged, locked) is left exactly as it is: the app opens
/// anyway and its banner says what happened and what to do (#278).
fn mock_on(
    data_dir: &std::path::Path,
    results_dir: Option<&std::path::Path>,
) -> Arc<dyn AppBackend> {
    let opened = batonly_client::store::Store::open(&data_dir.join("batonly.db"))
        .map_err(|e| match e {
            // No path in the window's text (#1573).
            batonly_client::store::StoreError::Unopenable { .. } => {
                batonly_core::elog!("batonly: {e}");
                batonly_core::sqlite_open::UNOPENABLE_APP_TEXT.to_owned()
            }
            e => e.to_string(),
        })
        .and_then(|store| {
            mock::MockBackend::with_store(
                results_dir.map(std::path::Path::to_path_buf),
                Arc::new(store),
            )
            .map_err(|e| e.to_string())
        });
    match opened {
        Ok(mock) => {
            let mock = Arc::new(mock);
            if mock.tasks().is_ok_and(|t| t.is_empty()) {
                // First run: two finished tasks, so the inbox isn't empty.
                mock.add_demo_tasks();
            }
            mock.start_clock(Duration::from_millis(100));
            mock
        }
        Err(why) => {
            batonly_core::elog!("batonly: {why}");
            Arc::new(Unavailable(why, None))
        }
    }
}

/// The relay backend on `data_dir`, or, if it can't start (e.g. A's store
/// was written by another version, or the connector uses this directory),
/// [`Unavailable`] saying why. Nothing in the data directory is moved or
/// emptied either way (#278).
///
/// It runs in `setup`, on the thread that shows the window, so the start
/// and the "unavailable" view share one deadline for opening A's store
/// (#1340): a store that never opens costs about
/// [`batonly_client::store::sqlite_open::RETRY_FOR`] (2 s) in all, plus
/// SQLite's own wait on a try.
fn relay_on(
    data_dir: &std::path::Path,
    results_dir: Option<&std::path::Path>,
) -> Arc<dyn AppBackend> {
    relay_on_by(
        data_dir,
        results_dir,
        &batonly_client::store::sqlite_open::DEFAULT.deadline(),
    )
}

/// [`relay_on`] until `deadline`.
fn relay_on_by(
    data_dir: &std::path::Path,
    results_dir: Option<&std::path::Path>,
    deadline: &batonly_client::store::sqlite_open::Deadline<'_>,
) -> Arc<dyn AppBackend> {
    match relay_backend::RelayBackend::start_by(
        data_dir,
        results_dir.map(std::path::Path::to_path_buf),
        deadline,
    ) {
        Ok(b) => Arc::new(b),
        Err(e) => {
            batonly_core::elog!("batonly: {e}");
            Arc::new(Unavailable::new(e.to_string(), data_dir, deadline))
        }
    }
}

/// Start reporting `backend`'s task changes to `sink`, then tell the tray
/// what is already under way. In that order: a change the worker makes in
/// between reaches the sink (the tray keeps the newer version of a task
/// reported twice), where reading first would lose it for good.
fn connect(backend: &dyn AppBackend, bg: &background::Background, sink: Arc<dyn EventSink>) {
    backend.set_sink(sink);
    for task in backend.tasks().unwrap_or_default() {
        bg.task_seen(&task);
    }
}

/// The cards' state and the card notice, set up before any link is read:
/// the card box is managed first, then the notice starts, since on macOS
/// the click that launched the app reaches the notification centre's
/// delegate (C71).
fn cards_before_links(app: &tauri::App) {
    // The AI key's restart after a save (C16 part 2) needs the app too.
    ai_key::start(app.handle());
    app.manage(card_box::CardBox::default());
    card_notice::start(app.handle());
}

/// Start everything behind the window: links, the tray, the backend, the
/// update and approval watchers.
#[allow(clippy::too_many_lines)] // one line per started part
fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    windows::main_window(app)?;
    let handle = app.handle().clone();
    install_stop::wait(&handle); // C109: close for an installer upgrade.
    own_sharer::start(&handle);
    app.manage(deep_link::Pending::default());
    cards_before_links(app);
    {
        use tauri_plugin_deep_link::DeepLinkExt;
        // The installers register the scheme. An AppImage has none,
        // and moves on update, so it registers itself (its path) on
        // each start. Nothing else does: a dev build would take the
        // scheme over from the installed app.
        #[cfg(target_os = "linux")]
        if app.env().appimage.is_some() {
            let _ = app.deep_link().register_all();
        }
        let links = handle.clone();
        app.deep_link().on_open_url(move |e| {
            let urls: Vec<String> = e.urls().iter().map(ToString::to_string).collect();
            deep_link::opened(&links, &urls);
        });
        // The link that launched the app, if any.
        if let Ok(Some(urls)) = app.deep_link().get_current() {
            let urls: Vec<String> = urls.iter().map(ToString::to_string).collect();
            deep_link::opened(&handle, &urls);
        }
    }
    let results = results_dir(&handle);
    let results_dir = results.dir.clone();
    // The same data directory as the CLI (`$BATONLY_DATA_DIR`, else
    // `~/.config/batonly`), so `batonly pair` pairs this app too, unless a
    // connector is set up on this computer: then `batonly pair` uses the
    // connector's folder (pass `--data-dir` for this app's).
    let (data_dir, backend_kind) = if use_mock(
        cfg!(debug_assertions),
        std::env::var("BATONLY_BACKEND").ok().as_deref(),
    ) {
        // The simulated backend mints nothing. A key typed in its AI
        // billing sheet stays in memory: no key file is touched
        // (`BATONLY_DATA_DIR` may be the real data directory), and nothing
        // is sent to OpenRouter.
        app.manage(Arc::new(billing::Billing::simulated()));
        (mock_data_dir(&handle)?, "mock")
    } else {
        let data_dir = relay_backend::default_data_dir();
        // A's side: move this data directory's secrets (device identity,
        // management key) into the OS key store when it works (#285;
        // `BATONLY_KEY_STORE=file` keeps files).
        batonly_relay_client::device_dir::set_key_store_preference(
            batonly_core::crypto::KeyStorePreference::Auto,
        );
        app.manage(Arc::new(billing::Billing::in_data_dir(&data_dir)));
        (data_dir, "relay")
    };
    // The app's own log, `<data dir>/logs/app.log` (1 MiB, 2 kept; #286,
    // #856): the notices and failures `elog!` writes, also on stderr.
    // `batonly logs export` reads it. A log that can't be opened leaves
    // them on stderr only.
    let _ = batonly_core::log::install_file(
        &data_dir.join("logs").join("app.log"),
        batonly_core::log::APP_ROTATION,
        true,
    );
    // C60 (#1461): a key file others can read is made owner-only, logged.
    key_file_mode::at_start(&data_dir, backend_kind);
    // The tray icon and the app's own settings, before anything can
    // report a task or ask to close the window.
    app.manage(background::Background::new(settings::Store::open(
        &data_dir,
    )));
    started_by_the_icon(&handle);
    app.manage(Arc::new(kept::Kept::open(&data_dir)));
    // The owner's setup-once flow (Phase 3, X10) over the merged finder,
    // skills and sharing-folder sign-in adapters.
    app.manage(box_setup::BoxSetupState::new(&data_dir));
    // Opt-in usage vitals (G22b): nothing is sent until the person says yes.
    let vitals_state = Arc::new(vitals::Vitals::open(&data_dir));
    app.manage(Arc::clone(&vitals_state));
    {
        // A panic leaves a marker; the next start reports it once, if opted in.
        let dir = data_dir.clone();
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            vitals::leave_crash_marker(&dir);
            previous(info);
        }));
    }
    background::start(&handle);
    // First run, or new terms: nothing that uses the network or the
    // data directory's stores starts until the person accepts (`terms.rs`).
    // Accepting restarts the app, which then starts as usual.
    // Both only take away, so neither waits for the terms: a leftover service
    // (G14A2-4; bringing sharing back after an update does wait), and an
    // invitation an earlier run left open, which keeps the connector off the
    // relay (G14A1-2).
    if backend_kind != "mock" {
        connector_service::clear_stale_unit_at_start();
        sharer_pair::end_left_over_at_start();
    }
    if !terms::are_accepted(&handle) {
        let backend: Arc<dyn AppBackend> = Arc::new(Unavailable(
            "Accept the beta terms to use Batonly.".to_owned(),
            None,
        ));
        app.manage(AppState {
            backend,
            backend_kind,
            results,
            picked: Mutex::new(attach::Picked::default()),
        });
        // The approvals state the commands need, with nothing watching.
        start_approvals(app, true);
        return Ok(());
    }
    // Terms accepted: queued events (an update, a crash marker), app opened,
    // and day 7 (sharing on) go out, only if the person said yes.
    vitals_state.at_start(approvals::connector_dir().is_ok_and(|f| f.set_up && f.running));
    let backend = if backend_kind == "mock" {
        mock_on(&data_dir, results_dir.as_deref())
    } else {
        relay_on(&data_dir, results_dir.as_deref())
    };
    // Who unpaired is read from the paired devices (through the store's
    // reader, not the worker), once per batch of notifications.
    let peers = Arc::clone(&backend);
    app.state::<background::Background>()
        .set_peers(move || peers.peers().unwrap_or_default());
    app.manage(AppState {
        backend: Arc::clone(&backend),
        backend_kind,
        results,
        picked: Mutex::new(attach::Picked::default()),
    });
    connect(
        backend.as_ref(),
        &app.state::<background::Background>(),
        Arc::new(TauriSink(handle.clone())),
    );
    watch_updates(handle);
    start_approvals(app, backend_kind == "mock");
    Ok(())
}

/// macOS: take the place of the one running copy, through a lock and a
/// socket in a folder of the user's own (`instance.rs`).
#[cfg(target_os = "macos")]
fn the_one_copy(identifier: &str) -> instance::Start {
    match instance::dir(std::env::var_os("HOME").as_deref(), identifier) {
        Some(dir) => instance::start(&dir),
        None => instance::Start::Unguarded("no home directory".into()),
    }
}

/// What a start by the sharing icon asks (#1316, C52), once the tray's
/// state exists. Any other argument opens the app as usual.
fn started_by_the_icon(handle: &tauri::AppHandle) {
    let after = || std::env::args_os().skip(1);
    // "See why…": the window opens Settings, Sharing once its data is loaded.
    if open_arg::asks_sharing(after()) {
        background::open(handle, notices::Target::SharingSettings);
    }
    let Some(bg) = handle.try_state::<background::Background>() else {
        return;
    };
    // The app's own restart keeps its arguments: not a new ask (and the
    // note is taken away here, whatever the arguments).
    let restarted = open_arg::restarted_just_now(bg.settings.dir(), std::time::SystemTime::now());
    // "Turn sharing off": asked, not done. The tray turns it off once it
    // is up and reads sharing as on, within a minute; otherwise the ask is
    // dropped.
    if open_arg::asks_sharing_off(after()) && !restarted {
        bg.ask_sharing_off();
    }
}

/// Run the app.
///
/// # Panics
///
/// If Tauri fails to start, which it reports itself.
#[allow(clippy::too_many_lines)] // the command list grows with the app
pub fn run() {
    // The release scripts read the build's channel from the binary.
    updates::keep_build_marker();
    // Windows: the "it runs" sign the sharing icon looks for (#1316), held
    // to the end; an update's new process takes it before this one ends.
    open_arg::hold_running_sign();
    let context = tauri::generate_context!();
    // macOS: one copy at a time (`instance.rs`). Before anything else starts.
    #[cfg(target_os = "macos")]
    let guard = match the_one_copy(&context.config().identifier) {
        instance::Start::First(guard) => Some(guard),
        // Another copy runs and was asked to show its window.
        instance::Start::Second => return,
        instance::Start::Unguarded(why) => {
            batonly_core::elog!("batonly: no single-instance guard: {why}");
            None
        }
    };
    let builder = tauri::Builder::default();
    // Only a build with the release key has an updater (`updates.rs`).
    let builder = match updates::plugin() {
        Some(p) => builder.plugin(p),
        None => builder,
    };
    // One copy at a time: a second launch focuses the first window instead of
    // opening the same local store twice. Registered first, as the plugin asks.
    // Not on macOS: there the app keeps its own guard, in a folder of the
    // user's (`instance.rs`).
    #[cfg(not(target_os = "macos"))]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
        match open_arg::second_launch(&args) {
            // The sharing icon's "See why…" (#1316, C52): exactly one
            // argument, `--open=sharing`. It opens a page, nothing more.
            open_arg::SecondLaunch::SharingSettings => {
                static LAST: std::sync::Mutex<Option<std::time::Instant>> =
                    std::sync::Mutex::new(None);
                if open_arg::sharing_due(&LAST, std::time::Instant::now()) {
                    background::open(app, notices::Target::SharingSettings);
                } else {
                    background::show_main(app);
                }
            }
            // The sharing icon's "Turn sharing off" (C52): only forwarded to
            // the tray, which runs its own turn-off if sharing is on.
            open_arg::SecondLaunch::SharingOff => {
                if let Some(bg) = app.try_state::<background::Background>() {
                    bg.ask_sharing_off();
                }
            }
            // A second launch to open a link (Windows, Linux): the deep-link
            // code decides whether to raise the window (at most every 3 s).
            open_arg::SecondLaunch::Link => {}
            // The window may be hidden (closed to the tray): bring it back.
            open_arg::SecondLaunch::Show => background::show_main(app),
        }
    }));
    let builder = builder
        // After single-instance: a second launch with a link hands it to the
        // first window through this plugin.
        .plugin(tauri_plugin_deep_link::init())
        // No window leaves the app's own pages (AD-09).
        .plugin(navigation::guard())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init());
    #[cfg(target_os = "macos")]
    let builder = builder.setup(move |app| {
        // A second launch brings this window back (also from the tray).
        if let Some(guard) = guard {
            let handle = app.handle().clone();
            app.manage(guard.serve(move || background::show_main(&handle)));
        }
        setup(app)
    });
    #[cfg(not(target_os = "macos"))]
    let builder = builder.setup(setup);
    builder
        // Closing the window hides it while the app keeps running, unless
        // the user turned that off or there is no tray (`background.rs`).
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event
                && window.label() == "main"
            {
                background::close_requested(window, api);
            }
        })
        .invoke_handler(tauri::generate_handler![
            terms::accept_terms,
            ai_key::ai_key_remove,
            ai_key::ai_key_status,
            answer_task,
            app_info,
            approvals_list,
            background_settings,
            box_setup::box_setup_accept,
            box_setup::box_setup_continue,
            box_setup::box_setup_record,
            box_setup::box_setup_sign_in,
            box_setup::box_setup_skill,
            box_setup::box_setup_state,
            cancel_task,
            card_box::card_box_open,
            confirm_peer,
            sharer::connector_activity,
            sharer::connector_approve_and_allow,
            sharer::connector_config_undo,
            sharer::connector_config_update,
            sharer::connector_grant_issue,
            sharer::connector_grant_preview,
            sharer::connector_grant_revoke,
            sharer::connector_grants,
            connector_service::connector_keep_sharing,
            sharer::connector_notice_check_again,
            sharer::connector_notice_close,
            sharer::connector_notices,
            sharer::connector_pause,
            sharer::connector_peer_name,
            sharer::connector_peers,
            connector_service::connector_remove,
            connector_service::connector_restart,
            sharer::connector_resume,
            sharer::connector_reverify_cancel,
            sharer::connector_reverify_no,
            sharer::connector_reverify_start,
            sharer::connector_reverify_view,
            sharer::connector_reverify_yes,
            connector_service::connector_start,
            start_error::connector_start_error,
            connector_service::connector_state,
            connector_status,
            sharer::connector_stop_task,
            connector_service::connector_turn_off,
            sharer::connector_unpair,
            clipboard::copy_text,
            card_box::decide_card,
            card_box::decide_close,
            card_box::decide_open_card,
            dismiss_agent_notice,
            dismiss_grant_notice,
            own_rotation::dismiss_old_key_notice,
            dismiss_peer_notice,
            estimate_cost,
            explain_reason,
            feedback::feedback_preview,
            feedback::feedback_send,
            forget_picks,
            forget_restore,
            friend_agent_finish_removing,
            friend_agent_removals,
            friend_agent_remove,
            friend_pass::friend_pass_failed,
            friends_notice::friends_check_again,
            friends_notice::friends_open_page,
            get_task,
            grant_notices,
            invite_dismiss,
            invite_join,
            invite_joins,
            keep_value,
            kept_values,
            list_agent_notices,
            list_agents,
            list_peers,
            list_tasks,
            offer::offer_card_sentence,
            offer::invite::offer_invite_copy,
            offer::invite::offer_invite_facts,
            offer::invite::offer_invite_stop,
            offer::offer_name_set,
            offer::offer_switch,
            offer::offer_view,
            site::open_beta_terms,
            site::open_privacy_notice,
            site::open_teams_page,
            owner_hand::owner_hand,
            pair_cancel,
            pair_decide,
            pair_link_relay,
            pair_start,
            pairing_qr,
            pairing_state,
            pick_files,
            power_status,
            relay_erase::relay_erase,
            relay_erase::relay_erase_preview,
            relay_status,
            restore_files,
            resubmit_task,
            reveal_results,
            reverifications,
            reverify_cancel,
            reverify_decide,
            reverify_dismiss,
            reverify_respond,
            reverify_start,
            own_rotation::rotation_discard,
            own_rotation::rotation_exclude_peer,
            own_rotation::rotation_resume,
            own_rotation::rotation_start,
            own_rotation::rotation_status,
            save_piece::save_piece,
            send_task,
            set_keep_running,
            share_setup::share_check,
            share_setup::share_detect,
            share_hermes::share_hermes_choose,
            share_hermes::share_hermes_saved,
            share_hermes::share_hermes_set,
            share_setup::share_key_save,
            share_setup::share_openclaw_put_back,
            share_setup::share_openclaw_put_back_failed,
            share_setup::share_openclaw_remove_defaults,
            share_setup::share_openclaw_restore_settings,
            share_openclaw::share_openclaw_saved,
            own_devices::share_own_devices,
            sharer_pair::sharer_pair_clear_left_over,
            sharing_window::sharing_close,
            sharing_window::sharing_key_done,
            sharing_window::sharing_open,
            first_open::sharing_open_first,
            sharing_window::sharing_open_page,
            turn_on::sharing_programs,
            remove_all::sharing_remove_all,
            offer::invite::sharing_see_why,
            turn_on::sharing_show_box_setup,
            turn_on::sharing_show_check,
            six_words::sharing_six_words,
            six_words::sharing_six_words_set,
            start_error::sharing_start_error,
            turn_on::sharing_turn_on,
            sharing_window::sharing_view,
            six_words::six_words_on,
            six_words::six_words_state,
            take_open_target,
            take_pair_link,
            terms::terms_status,
            unpair_peer,
            update_check,
            update_install,
            update_status,
            vitals::vitals_note,
            vitals::vitals_reset_id,
            vitals::vitals_set,
            vitals::vitals_status,
            warnings,
            web_search::web_search_add,
            web_search::web_search_open_page,
            web_search::web_search_remove,
            web_search::web_search_state
        ])
        .build(context)
        .expect("error while running the Batonly desktop app")
        .run(|app, event| {
            if matches!(
                event,
                tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit
            ) {
                sharer_pair::withdraw_on_exit(app);
            }
            // macOS: a click on the Dock icon brings a hidden window back.
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen {
                has_visible_windows: false,
                ..
            } = event
            {
                background::show_main(app);
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (app, event);
        });
}

#[cfg(test)]
mod tests {
    /// G14A3-3: six commands that widen or restore access hold no terms check
    /// of their own. Each is called here as it stands before acceptance, and
    /// refused because that start makes no control client.
    #[test]
    fn before_the_terms_the_widening_commands_have_no_connector() {
        // Setup's branch for unaccepted terms, and what it calls. Only the
        // code above the tests is read, so no needle can find itself.
        let source = include_str!("lib.rs");
        let code = source.split("\nmod tests {").next().unwrap();
        let unaccepted = code
            .split("if !terms::are_accepted(&handle) {")
            .nth(1)
            .and_then(|s| s.split("return Ok(());").next())
            .expect("setup's branch for unaccepted terms");
        assert!(unaccepted.contains("start_approvals(app, true);"));
        // The two that only take away run before it, terms or not (N-1).
        let before = code
            .split("if !terms::are_accepted(&handle) {")
            .next()
            .unwrap();
        assert!(before.contains("sharer_pair::end_left_over_at_start();"));
        assert!(before.contains("connector_service::clear_stale_unit_at_start();"));
        // C61: a put-back that failed is tried again with it, terms or not.
        assert!(include_str!("connector_service.rs").contains("    put_back_at_start();\n"));
        let start = code
            .split("\nfn start_approvals(")
            .nth(1)
            .and_then(|s| s.split("\n}\n").next())
            .expect("start_approvals");
        assert!(start.contains("manage_approvals(app, mock)"));
        assert!(!start.contains("Approvals::new"));

        let app = tauri::test::mock_app();
        manage_approvals(&app, true);
        let state = || app.state::<std::sync::Arc<approvals::Approvals>>();
        // First, so that a client made here fails before any command could
        // reach a connector on this computer.
        assert!(state().control().is_none(), "a client before the terms");
        let h = || app.handle().clone();
        let id = || "t".to_owned();
        let spec = serde_json::json!({});
        let codes = tauri::async_runtime::block_on(async {
            [
                sharer::connector_grant_issue(h(), state(), id(), spec.clone())
                    .await
                    .map(drop),
                sharer::connector_resume(h(), state()).await.map(drop),
                sharer::connector_config_update(h(), state(), spec.clone())
                    .await
                    .map(drop),
                sharer::connector_config_undo(h(), state(), id())
                    .await
                    .map(drop),
                sharer::connector_approve_and_allow(h(), state(), id(), None, None)
                    .await
                    .map(drop),
                card_box::card_box_open(h(), state(), id()).await.map(drop),
            ]
            .map(|r| r.expect_err("refused").code)
        });
        assert_eq!(codes, ["no_connector"; 6]);
    }

    use super::*;

    #[test]
    fn the_mock_backend_is_for_debug_builds_only() {
        assert!(use_mock(true, Some("mock")));
        assert!(!use_mock(false, Some("mock")), "a release build refuses it");
        assert!(!use_mock(true, Some("relay")));
        assert!(!use_mock(true, None));
    }

    /// An update that is too large crosses as `update_too_large` with what
    /// it was and the limit; the updater's other failures as their text.
    #[test]
    fn an_update_that_is_too_large_crosses_as_a_code() {
        let e = CmdError::from(updates::UpdateError::TooLarge {
            what: "package",
            limit: updates::fetch::PACKAGE_MAX,
        });
        assert_eq!(
            serde_json::to_value(e).unwrap(),
            serde_json::json!({
                "code": "update_too_large",
                "params": { "what": "package", "limit_bytes": 314_572_800_u64 }
            })
        );
        let e = CmdError::from(updates::UpdateError::InstallRunning);
        assert_eq!(
            serde_json::to_value(e).unwrap(),
            serde_json::json!({ "code": "update_install_running", "params": {} })
        );
        for (e, expected) in [
            (
                updates::UpdateError::KeyRetired {
                    key_id: "0B0B0B0B0B0B0B0B".into(),
                },
                serde_json::json!({ "code": "update_key_retired", "params": { "key_id": "0B0B0B0B0B0B0B0B" } }),
            ),
            (
                updates::UpdateError::KeyUnknown {
                    key_id: "0B0B0B0B0B0B0B0B".into(),
                },
                serde_json::json!({ "code": "update_key_unknown", "params": { "key_id": "0B0B0B0B0B0B0B0B" } }),
            ),
            (
                updates::UpdateError::SignedBeforeSeen {
                    signed_at: 1_794_000_000,
                    newest: 1_795_000_000,
                },
                serde_json::json!({ "code": "update_signed_before_seen", "params": { "signed_at": 1_794_000_000_u64, "newest_seen": 1_795_000_000_u64 } }),
            ),
            (
                updates::UpdateError::SignedInFuture {
                    signed_at: 1_896_000_000,
                    now: 1_795_000_000,
                },
                serde_json::json!({ "code": "update_signed_in_future", "params": { "signed_at": 1_896_000_000_u64, "now": 1_795_000_000_u64 } }),
            ),
        ] {
            assert_eq!(serde_json::to_value(CmdError::from(e)).unwrap(), expected);
        }
        let e = CmdError::from(updates::UpdateError::Other(
            "No update is available any more.".into(),
        ));
        assert_eq!(
            serde_json::to_value(e).unwrap(),
            serde_json::json!("No update is available any more.")
        );
    }

    /// The threat model lists every command the web view can call (AP-5,
    /// AD-11): the list there is the one registered here, no more, no less.
    /// The commands registered in `generate_handler!`, sorted.
    fn registered_commands() -> Vec<&'static str> {
        let source = include_str!("lib.rs");
        let start = source.find("generate_handler![").expect("the handler list")
            + "generate_handler![".len();
        let end = start + source[start..].find(']').expect("its end");
        let mut registered: Vec<&str> = source[start..end]
            .split(',')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(|c| c.rsplit("::").next().unwrap_or(c))
            .collect();
        assert!(!registered.is_empty(), "no registered commands found");
        registered.sort_unstable();
        registered
    }

    /// The `api` object of `src/lib/api.ts` is sorted by name, so two pull
    /// requests adding a command add it at different places.
    #[test]
    fn the_api_object_is_sorted() {
        let src = include_str!("../../src/lib/api.ts");
        let (_, body) = src
            .split_once("\nexport const api = {\n")
            .expect("the api object in src/lib/api.ts");
        let body = body.split("\n};").next().unwrap_or(body);
        let names: Vec<&str> = body
            .lines()
            .filter_map(|l| l.strip_prefix("  "))
            .filter(|l| l.starts_with(|c: char| c.is_ascii_alphabetic()))
            .filter_map(|l| l.split(|c: char| !c.is_ascii_alphanumeric()).next())
            .collect();
        assert!(names.len() > 10, "no names in the api object");
        for pair in names.windows(2) {
            assert!(
                pair[0] < pair[1],
                "src/lib/api.ts: put `{}` before `{}` in the api object (byte order)",
                pair[1],
                pair[0]
            );
        }
    }

    /// Every registered command has a typed name in `src/lib/api.ts`, or for
    /// the decision box in `src/lib/decideBox.ts` (an `invoke` of its name
    /// there, with its result type), so a page calls it through one checked
    /// place (#387 G3).
    #[test]
    fn every_command_has_a_typed_name() {
        // The decision box's two calls are typed in its own module (C47).
        let api = [
            include_str!("../../src/lib/api.ts"),
            include_str!("../../src/lib/decideBox.ts"),
        ]
        .concat();
        let missing: Vec<&str> = registered_commands()
            .into_iter()
            .filter(|c| !api.contains(&format!("(\"{c}\"")))
            .collect();
        assert!(
            missing.is_empty(),
            "add these to the api object in src/lib/api.ts: {missing:?}"
        );
    }

    #[test]
    fn the_threat_model_lists_every_registered_command() {
        let registered = registered_commands();
        let doc = include_str!("../../../../docs/security/threat-model.md");
        let mut lines = doc.lines();
        lines
            .find(|l| l.starts_with("AP-5's commands, as registered"))
            .expect("the AP-5 command list");
        let listed: Vec<&str> = lines
            .skip_while(|l| l.trim().is_empty())
            .take_while(|l| l.starts_with("- `"))
            .map(|l| l.trim_start_matches("- `").trim_end_matches('`'))
            .collect();
        assert_eq!(
            listed, registered,
            "update the list under AP-5 in threat-model.md (one command per line, alphabetical)"
        );
    }

    /// threat-model.md "AP-5 in detail": in each list the first bullet has
    /// no label and the others are in byte order of their bold label, so
    /// that two PRs adding a bullet change different lines.
    #[test]
    fn the_threat_model_ap5_bullets_are_in_label_order() {
        let doc = include_str!("../../../../docs/security/threat-model.md");
        let (_, detail) = doc
            .split_once("\n#### AP-5 in detail\n")
            .expect("the `#### AP-5 in detail` heading in threat-model.md");
        let detail = detail
            .split("\nAP-5's commands, as registered")
            .next()
            .unwrap_or(detail);
        for list in ["Existing control:", "Gap:"] {
            let bullets: Vec<&str> = detail
                .lines()
                .skip_while(|l| *l != list)
                .skip(1)
                .skip_while(|l| l.trim().is_empty())
                .take_while(|l| l.starts_with("- "))
                .collect();
            assert!(!bullets.is_empty(), "AP-5 in detail: no `{list}` list");
            assert!(
                !bullets[0].starts_with("- **"),
                "AP-5 {list} the first bullet has no label: {}",
                bullets[0]
            );
            let labels: Vec<&str> = bullets[1..]
                .iter()
                .map(|b| {
                    let (label, _) = b
                        .strip_prefix("- **")
                        .and_then(|r| r.split_once(":**"))
                        .unwrap_or_else(|| {
                            panic!("AP-5 {list} a bullet with no `**label:**`: {b}")
                        });
                    label
                })
                .collect();
            for pair in labels.windows(2) {
                assert!(
                    pair[0] < pair[1],
                    "AP-5 {list} put `{}` before `{}` (byte order of the bold labels)",
                    pair[1],
                    pair[0]
                );
            }
        }
    }

    #[test]
    fn a_coded_backend_error_crosses_as_code_and_params() {
        let mut params = serde_json::Map::new();
        params.insert("mode".into(), 2.into());
        let e = CmdError::from(backend::BackendError::Coded {
            code: "spend_cap_missing",
            params,
        });
        assert_eq!(
            serde_json::to_value(e).unwrap(),
            serde_json::json!({"code": "spend_cap_missing", "params": {"mode": 2}})
        );
        let e = CmdError::from(backend::BackendError::Other("no".into()));
        assert_eq!(serde_json::to_value(e).unwrap(), serde_json::json!("no"));
    }
    use batonly_client::model::{Attachment, Caps};

    /// The web view alone can't set the own-device mark: the command it
    /// can call refuses with `needs_confirmation_dialog`, whatever it is
    /// given, and reaches no backend (it has none to change anything
    /// with). The mark is set only with the proof of a yes in the system
    /// confirmation dialog, which no command hands out.
    /// #1340: once the failed start's deadline has passed (it spent it on a
    /// store that would not open), the "unavailable" view does not open the
    /// store again; before it, it does (the earlier tasks show).
    #[test]
    fn the_unavailable_view_opens_the_store_only_within_the_starts_deadline() {
        use batonly_client::store::sqlite_open::{Pace, RETRY_FOR, Retry};
        struct Stopped(std::time::Instant, std::cell::Cell<bool>);
        impl Pace for Stopped {
            fn now(&self) -> std::time::Instant {
                if self.1.get() {
                    self.0 + RETRY_FOR
                } else {
                    self.0
                }
            }
            fn sleep(&self, _: std::time::Duration) {}
        }
        let dir = tempfile::tempdir().unwrap();
        drop(batonly_client::requester::open_store(dir.path()).unwrap());
        let pace = Stopped(std::time::Instant::now(), std::cell::Cell::new(false));
        let deadline = Retry {
            within: RETRY_FOR,
            pace: &pace,
        }
        .deadline();
        assert!(
            Unavailable::new("why".into(), dir.path(), &deadline)
                .1
                .is_some()
        );
        pace.1.set(true);
        assert!(deadline.passed());
        assert!(
            Unavailable::new("why".into(), dir.path(), &deadline)
                .1
                .is_none()
        );
    }

    #[test]
    fn the_web_view_cannot_mark_a_device_as_the_users_own() {
        for id in [
            "",
            "not a device",
            "_BgVrUQAQABSoFL7u3fE4uRoh1nd585rFQanIXZMFt4",
        ] {
            let refused = mark_own_device(id.to_owned()).unwrap_err();
            assert_eq!(
                serde_json::to_value(refused).unwrap(),
                serde_json::json!({"code": "needs_confirmation_dialog", "params": {}})
            );
        }
        // The backend's own entry point takes the dialog's proof, not a
        // device ID: without one there is nothing to call it with. A
        // backend that can't mark says so in words, not as that code.
        let shown = model::PeerView {
            device_id: "_BgVrUQAQABSoFL7u3fE4uRoh1nd585rFQanIXZMFt4".into(),
            name: None,
            relay_host: String::new(),
            paired_at: String::new(),
            safety_code: String::new(),
            status: model::PeerStatus::Paired,
            replaces: None,
            code_version: 2,
            verified_at: "2026-11-21T00:00:00Z".into(),
            key_invalid: false,
            joined_by_link: false,
            safety_code_verified: false,
            own_device: false,
            own_device_held: false,
            own_device_blocked: None,
            own_device_cleared_by: None,
            own_device_since: None,
        };
        let proof = backend::OwnDeviceConfirmation::from_system_dialog(&shown);
        assert_eq!(proof.device_id(), shown.device_id);
        assert_eq!(proof.verified_at(), shown.verified_at);
        let e = Unavailable("no backend".into(), None)
            .mark_own_device(&proof)
            .unwrap_err();
        assert_eq!(e.code(), None);
    }

    /// A backend with a settable clock state and warnings, for the wiring.
    struct ClockBackend {
        clock_off: bool,
        lines: Vec<String>,
    }
    impl AppBackend for ClockBackend {
        fn agents(&self) -> backend::BackendResult<Vec<AgentSummary>> {
            Ok(Vec::new())
        }
        fn tasks(&self) -> backend::BackendResult<Vec<TaskView>> {
            Ok(Vec::new())
        }
        fn task(&self, id: &str) -> backend::BackendResult<TaskView> {
            Err(backend::BackendError::UnknownTask(id.to_owned()))
        }
        fn send(&self, _: SendTaskRequest) -> backend::BackendResult<TaskView> {
            Err(backend::BackendError::Other(String::new()))
        }
        fn answer(&self, _: &str, _: &str) -> backend::BackendResult<TaskView> {
            Err(backend::BackendError::Other(String::new()))
        }
        fn cancel(&self, _: &str) -> backend::BackendResult<TaskView> {
            Err(backend::BackendError::Other(String::new()))
        }
        fn set_sink(&self, _: Arc<dyn EventSink>) {}
        fn relay_status(&self) -> backend::RelayStatus {
            backend::RelayStatus {
                clock_off: self.clock_off,
            }
        }
        fn warnings(&self) -> Vec<String> {
            self.lines.clone()
        }
    }

    /// A wrong clock is told by the window's banner alone: the backend's
    /// line is taken out of the list, and the clock state comes from the
    /// same answer, so the window never shows it twice or not at all.
    #[test]
    fn the_clock_is_told_once_by_one_answer() {
        let clock = batonly_client::requester::CLOCK_OFF_TEXT.to_owned();
        let other = "Can't reach the relay (network). Retrying...".to_owned();
        let backend = |clock_off: bool, lines: &[&String]| ClockBackend {
            clock_off,
            lines: lines.iter().map(|l| (*l).clone()).collect(),
        };
        // Off, with its line: the line is out, the banner is on.
        let v = warnings_view(&backend(true, &[&other, &clock]), None);
        assert_eq!((v.lines, v.clock_off), (vec![other.clone()], true));
        // Right clock: nothing about it.
        let v = warnings_view(&backend(false, &[&other]), None);
        assert_eq!((v.lines, v.clock_off), (vec![other.clone()], false));
        // The status flipped on after the warnings were read: banner, no line.
        let v = warnings_view(&backend(true, &[&other]), None);
        assert_eq!((v.lines, v.clock_off), (vec![other.clone()], true));
        // The status flipped off after it was read: the line was there, so
        // the banner still tells it (one alert, not none).
        let v = warnings_view(&backend(false, &[&clock]), None);
        assert_eq!((v.lines, v.clock_off), (Vec::<String>::new(), true));
    }

    /// C89 (#1777): the owner's Deny at the keychain prompt is told by its code and its raw line leaves the list; a
    /// locked keychain and every other key-store failure keep their line and give no code.
    #[test]
    fn a_denied_keychain_prompt_is_a_code_and_a_locked_one_keeps_its_line() {
        let backend = |line: &str| ClockBackend {
            clock_off: false,
            lines: vec![line.to_owned()],
        };
        let denied = "cannot load the device identity: OS key store: key_store_canceled: the keychain prompt was denied";
        let v = warnings_view(&backend(denied), None);
        assert_eq!(
            (v.lines, v.failure, v.clock_off),
            (Vec::<String>::new(), Some("app_key_store_canceled"), false)
        );
        let locked = "cannot load the device identity: OS key store: platform failure: User interaction is not allowed. (if the keychain is locked, run `security unlock-keychain`)";
        let v = warnings_view(&backend(locked), None);
        assert_eq!((v.lines, v.failure), (vec![locked.to_owned()], None));
    }

    /// Why results are not saved leads the warnings banner, so it is said
    /// on every screen; a note about a folder in use stays in Settings.
    #[test]
    fn unsaved_results_lead_the_warnings_banner() {
        use batonly_client::results::BaseCheck;
        let dir = tempfile::tempdir().unwrap();
        let backend = mock_on(dir.path(), None);
        let usual = without_key_warning(backend.as_ref());
        let banner = |r: &Results| shown_warnings(backend.as_ref(), r.unsaved.as_deref());

        // No home folder.
        let none = Results::from_check(None, None, None);
        let why = none.unsaved.clone().unwrap();
        assert!(
            why.starts_with("Results are not saved: no home folder"),
            "{why}"
        );
        assert_eq!((none.dir.as_ref(), none.note.as_ref()), (None, Some(&why)));
        assert_eq!(banner(&none).first(), Some(&why));
        assert_eq!(banner(&none)[1..], usual[..]);

        // A folder that was refused, with an earlier version's results.
        let refused = Results::from_check(
            Some(PathBuf::from("/r")),
            Some(BaseCheck {
                usable: false,
                note: Some("Results are not saved: why".into()),
            }),
            Some("Old ones.".into()),
        );
        assert_eq!(refused.dir, None);
        assert_eq!(
            banner(&refused).first().unwrap(),
            "Results are not saved: why"
        );
        assert_eq!(
            refused.note.as_deref(),
            Some("Results are not saved: why Old ones.")
        );

        // A folder in use: nothing in the banner, the note for Settings.
        let noted = Results::from_check(
            Some(PathBuf::from("/r")),
            Some(BaseCheck {
                usable: true,
                note: Some("Others can open it.".into()),
            }),
            None,
        );
        assert_eq!(noted.dir, Some(PathBuf::from("/r")));
        assert_eq!(noted.note.as_deref(), Some("Others can open it."));
        assert_eq!(banner(&noted), usual);
        let fine = Results::from_check(
            Some(PathBuf::from("/r")),
            Some(BaseCheck {
                usable: true,
                note: None,
            }),
            None,
        );
        assert_eq!((fine.unsaved, fine.note), (None, None));
    }

    #[test]
    fn results_never_default_to_a_shared_folder() {
        let home = Some(PathBuf::from("/h"));
        let tasks = PathBuf::from("/h").join("Batonly").join("Tasks");
        assert_eq!(
            results_dir_from(Some("/r".into()), home.clone()),
            Some(PathBuf::from("/r"))
        );
        assert_eq!(results_dir_from(None, home.clone()), Some(tasks.clone()));
        assert_eq!(results_dir_from(Some("".into()), home), Some(tasks));
        // No home folder: results are not saved, not put in the temp folder.
        assert_eq!(results_dir_from(None, None), None);
        assert_eq!(results_dir_from(None, Some(PathBuf::new())), None);
    }

    fn request(path: &str, size: u64) -> SendTaskRequest {
        SendTaskRequest {
            agent_key: "p/a".into(),
            skill_id: None,
            mode: 1,
            caps: Caps::default(),
            prompt: "x".into(),
            attachments: vec![Attachment {
                path: path.into(),
                name: "f".into(),
                size,
                sha256: None,
            }],
            follow_up_of: None,
            notices_shown_ms: None,
            mode3: None,
            card: None,
        }
    }

    /// Every file in `dir`, by name, with its bytes.
    fn snapshot(dir: &std::path::Path) -> Vec<(std::ffi::OsString, Vec<u8>)> {
        let mut all: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().is_file())
            .map(|e| (e.file_name(), std::fs::read(e.path()).unwrap()))
            .collect();
        all.sort();
        all
    }

    /// A store at `path` stamped with schema version `v`, holding one table.
    fn stamped(path: &std::path::Path, v: i64) {
        let c = rusqlite::Connection::open(path).unwrap();
        c.execute_batch("CREATE TABLE tasks (local_id TEXT PRIMARY KEY);")
            .unwrap();
        c.pragma_update(None, "user_version", v).unwrap();
    }

    /// The three refused files: no version with a table that isn't ours (not
    /// an unfinished creation), newer, damaged.
    fn refused_files(path: &std::path::Path, case: usize) {
        match case {
            0 => stamped(path, 0),
            1 => stamped(path, 999),
            _ => std::fs::write(path, b"this is not a SQLite database, just some bytes.").unwrap(),
        }
    }

    fn assert_refused(backend: &dyn AppBackend, path: &std::path::Path, case: usize) {
        let warnings = backend.warnings();
        let w = warnings.join("\n");
        assert!(w.contains(&path.display().to_string()), "{case}: {w}");
        assert!(w.contains("Nothing was deleted or moved"), "{case}: {w}");
        let expected = [
            "tables Batonly doesn't make",
            "a newer version of Batonly has already opened and updated this data",
            "damaged",
        ][case];
        assert!(w.contains(expected), "{case}: {w}");
        assert_eq!(backend.tasks().unwrap().len(), 0, "{case}: no tasks shown");
        assert!(
            backend.send(request("x", 1)).is_err(),
            "nothing can be sent"
        );
    }

    #[test]
    fn the_mock_refuses_an_unusable_store_and_leaves_it_untouched() {
        for case in 0..3 {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("batonly.db");
            refused_files(&path, case);
            let before = snapshot(dir.path());
            let backend = mock_on(dir.path(), Some(&dir.path().join("results")));
            assert_refused(backend.as_ref(), &path, case);
            drop(backend);
            assert_eq!(
                snapshot(dir.path()),
                before,
                "{case}: same files, same bytes"
            );
        }
    }

    #[test]
    fn the_relay_backend_refuses_an_unusable_requester_store_and_leaves_it_untouched() {
        for case in 0..3 {
            let dir = tempfile::tempdir().unwrap();
            let path = batonly_client::requester::store_path(dir.path());
            refused_files(&path, case);
            let before = std::fs::read(&path).unwrap();
            let backend = relay_on(dir.path(), Some(&dir.path().join("results")));
            assert_refused(backend.as_ref(), &path, case);
            drop(backend);
            assert_eq!(std::fs::read(&path).unwrap(), before, "{case}: same bytes");
            let names: Vec<_> = std::fs::read_dir(dir.path())
                .unwrap()
                .filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            assert!(
                !names.iter().any(|n| n.contains("unreadable")
                    || (n.starts_with("requester.sqlite") && n != "requester.sqlite")),
                "{case}: nothing moved aside or added next to it: {names:?}"
            );
        }
    }

    /// A backend that changes a task the moment something reads the tasks,
    /// as the relay worker may between the app's start and its first read.
    struct Racing {
        sink: Mutex<Option<Arc<dyn EventSink>>>,
    }

    impl AppBackend for Racing {
        fn agents(&self) -> backend::BackendResult<Vec<AgentSummary>> {
            Ok(Vec::new())
        }
        fn tasks(&self) -> backend::BackendResult<Vec<TaskView>> {
            use batonly_client::model::TaskState;
            let before = notices::tests::task("t", Some(TaskState::Working), None);
            let mut after = notices::tests::task("t", Some(TaskState::InputRequired), None);
            after.version = before.version + 1;
            // The worker publishes the change now: heard only by a sink
            // that is already set.
            if let Some(sink) = self.sink.lock().unwrap().as_ref() {
                sink.task_updated(Some(&before), &after);
            }
            // The read itself still saw the task before the change.
            Ok(vec![before])
        }
        fn task(&self, id: &str) -> backend::BackendResult<TaskView> {
            Err(backend::BackendError::UnknownTask(id.to_owned()))
        }
        fn send(&self, _: SendTaskRequest) -> backend::BackendResult<TaskView> {
            Err(backend::BackendError::Other("no".into()))
        }
        fn answer(&self, _: &str, _: &str) -> backend::BackendResult<TaskView> {
            Err(backend::BackendError::Other("no".into()))
        }
        fn cancel(&self, _: &str) -> backend::BackendResult<TaskView> {
            Err(backend::BackendError::Other("no".into()))
        }
        fn set_sink(&self, sink: Arc<dyn EventSink>) {
            *self.sink.lock().unwrap() = Some(sink);
        }
    }

    /// The sink's tray half, without a window.
    struct ToTray(Arc<background::Background>);

    impl EventSink for ToTray {
        fn task_updated(&self, _: Option<&TaskView>, current: &TaskView) {
            self.0.task_seen(current);
        }
    }

    #[test]
    fn a_change_between_start_and_the_first_read_still_reaches_the_tray() {
        let dir = tempfile::tempdir().unwrap();
        let bg = Arc::new(background::Background::new(settings::Store::open(
            dir.path(),
        )));
        let backend = Racing {
            sink: Mutex::new(None),
        };
        connect(&backend, &bg, Arc::new(ToTray(Arc::clone(&bg))));
        // The question asked meanwhile counts, and the older snapshot
        // didn't put "Working" back.
        assert_eq!(bg.model().answers, 1);
    }

    /// Review m5: after the key is saved or removed, the backend looks at
    /// the key file at once, not at its next housekeeping (30 s later).
    ///
    /// The backend starts with a key file it can't use, and the test waits
    /// for its warning: that is the mark that the housekeeping done at
    /// start is over, so nothing but the wake can make it look again
    /// within the time allowed (well under the 30 s between passes).
    #[cfg(unix)]
    #[test]
    fn a_changed_key_is_picked_up_by_the_backend_at_once() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let file = relay_backend::ModelKeys::in_data_dir(dir.path()).file;
        let unusable = || {
            std::fs::write(&file, "sk-or-v1-test-0123456789abwxyz\n").unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        };
        unusable();
        let backend = relay_on(dir.path(), Some(&dir.path().join("results")));
        let within = |secs: u64, what: &str, done: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(secs);
            while !done() {
                assert!(std::time::Instant::now() < deadline, "{what}");
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        within(60, "the housekeeping at start never ran", &|| {
            backend.model_key_warning().is_some()
        });

        // Removed, and the backend is told: it drops the key at once.
        std::fs::remove_file(&file).unwrap();
        backend.model_key_changed();
        within(12, "the removal was not noticed", &|| {
            backend.model_key_warning().is_none()
        });
        // A key file appears again, and the backend is told.
        unusable();
        backend.model_key_changed();
        within(12, "the new key file was not looked at", &|| {
            backend.model_key_warning().is_some()
        });
    }

    /// Pin a device in `dir` as pairing does, on a relay address nothing
    /// listens on (the backend then serves the UI while it retries).
    /// Returns its device ID.
    fn pin_a_device(dir: &std::path::Path) -> String {
        use batonly_core::pairing::{PeerRecord, Role, SafetyCode};
        use batonly_core::types::Timestamp;
        use batonly_relay_client::device_dir::{DataDir, StoredPeer};
        let now = Timestamp::now();
        let dd = DataDir::new(dir);
        // This computer's identity exists before the pin, as after pairing.
        let _ = dd.identity(now).unwrap();
        let other = batonly_core::crypto::DeviceIdentity::generate(now).unwrap();
        let enc_key = other.enc_keys.current_statement().clone();
        let device_id = enc_key.device_id.clone();
        dd.save_peer(&StoredPeer {
            record: PeerRecord {
                device_id: device_id.clone(),
                name: Some("Sam's MacBook".into()),
                enc_key,
                relay: "ws://127.0.0.1:9/v1/ws".into(),
                versions: vec![1],
                features: Vec::new(),
                paired_at: now,
                safety_code: SafetyCode::from_hash(&[0; 64]),
                safety_code_verified: true,
                safety_code_version: 2,
                safety_code_verified_at: None,
                role: Role::Joiner,
                own_device: false,
                joined_by_link: false,
            },
            last_seq_sent: 0,
            last_seq_received: 0,
            seen: Vec::new(),
            peer_paired_at_ms: None,
        })
        .unwrap();
        device_id.to_string()
    }

    /// `reverify_start` answers with the new re-verification, and
    /// `reverifications` right after holds that same one: against the
    /// running backend, many times over, since the worker publishes on its
    /// own thread. What the UI gets carries the step's deadline.
    #[test]
    fn a_started_reverification_is_returned_and_listed_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let id = pin_a_device(dir.path());
        let backend = relay_on(dir.path(), Some(&dir.path().join("results")));
        assert_eq!(backend.reverifications().unwrap(), Vec::new());
        for round in 0..25 {
            let started = backend.reverify_start(&id).unwrap();
            let listed = backend.reverifications().unwrap();
            assert_eq!(listed, vec![started.clone()], "round {round}");

            let json = serde_json::to_value(&started).unwrap();
            assert_eq!(json["device_id"], id.as_str());
            assert_eq!(json["name"], "Sam's MacBook");
            assert_eq!(json["side"], "initiator");
            assert_eq!(json["stage"], "waiting_for_peer");
            assert_eq!(json["session"], started.session.as_str());
            // 15 minutes for the other user to accept, by the same clock.
            let due: batonly_core::types::Timestamp =
                json["expires_at"].as_str().unwrap().parse().unwrap();
            let left = due.unix_millis() - batonly_core::types::Timestamp::now().unix_millis();
            assert!((14 * 60_000..=15 * 60_000).contains(&left), "{left} ms");

            // A session ID that is not this one: refused with its code as
            // the UI gets it, and nothing is cancelled or dismissed.
            let stale = "019a9b00-0000-7000-8000-0000000000aa";
            for refusal in [
                backend.reverify_cancel(&id, stale),
                backend.reverify_dismiss(&id, stale),
            ] {
                assert_eq!(
                    serde_json::to_value(coded(&refusal.unwrap_err())).unwrap(),
                    serde_json::json!({"code": "reverify_session_mismatch", "params": {}})
                );
            }
            let running = backend.reverify_dismiss(&id, &started.session);
            assert_eq!(running.unwrap_err().code(), Some("reverify_running"));
            assert_eq!(backend.reverifications().unwrap(), listed);

            // Cancelled: ended in the list at once, with no deadline left.
            backend.reverify_cancel(&id, &started.session).unwrap();
            let ended = serde_json::to_value(backend.reverifications().unwrap()).unwrap();
            assert_eq!(ended[0]["stage"], "done", "round {round}");
            assert_eq!(ended[0]["outcome"], "cancelled");
            assert!(ended[0].get("expires_at").is_none());
            let again = backend.reverify_cancel(&id, &started.session);
            assert_eq!(again.unwrap_err().code(), Some("reverify_not_running"));
            // Dismissed: gone at once.
            backend.reverify_dismiss(&id, &started.session).unwrap();
            assert_eq!(backend.reverifications().unwrap(), Vec::new());
        }
        // A failure without a code crosses as `internal`, its text kept
        // for the log.
        let e = backend.reverify_cancel("not a device", "x").unwrap_err();
        let json = serde_json::to_value(coded(&e)).unwrap();
        assert_eq!(json["code"], "internal");
        assert!(json["params"]["message"].as_str().is_some());
    }

    /// An unknown task or agent crosses with the code and the parameter the
    /// UI contract names, not as `internal`.
    #[test]
    fn an_unknown_task_or_agent_crosses_with_its_code() {
        let task = coded(&backend::BackendError::UnknownTask("t1".into()));
        assert_eq!(
            serde_json::to_value(task).unwrap(),
            serde_json::json!({"code": "unknown_task", "params": {"local_id": "t1"}})
        );
        let agent = coded(&backend::BackendError::UnknownAgent("k".into()));
        assert_eq!(
            serde_json::to_value(agent).unwrap(),
            serde_json::json!({"code": "unknown_agent", "params": {"agent_key": "k"}})
        );
    }

    /// A pairing link made for another handshake version comes back from
    /// `pair_start` as a failed session with its code and who has to
    /// update, as data; `pairing_state` shows the same.
    #[test]
    fn a_link_of_another_version_reaches_the_ui_as_code_and_params() {
        use batonly_core::pairing::{HANDSHAKE, LINK_PREFIX, PairingPayload};
        let dir = tempfile::tempdir().unwrap();
        let backend = relay_on(dir.path(), Some(&dir.path().join("results")));
        let link = |v: u64| {
            let mut payload = PairingPayload::create(
                "wss://relay.batonly.ai/v1/ws",
                batonly_core::crypto::DeviceKey::from_seed(&[3; 32]).device_id(),
                [9; 32],
                None,
                vec![],
                batonly_core::types::Timestamp::now(),
            )
            .unwrap()
            .to_value();
            payload["v"] = serde_json::json!(v);
            format!(
                "{LINK_PREFIX}{}",
                batonly_core::types::b64u_encode(serde_json::to_vec(&payload).unwrap())
            )
        };
        for (v, older) in [(HANDSHAKE - 1, true), (HANDSHAKE + 1, false)] {
            let view = backend
                .pair_start(pairing::PairStart::Join {
                    link: link(v),
                    name: None,
                })
                .unwrap();
            let json = serde_json::to_value(&view).unwrap();
            assert_eq!(json["role"], "join");
            assert_eq!(json["stage"], "failed");
            assert_eq!(json["code"], "pair.unsupported_version");
            assert_eq!(
                json["params"],
                serde_json::json!({"older": older, "peer_version": v, "ours": HANDSHAKE})
            );
            assert!(json["message"].as_str().is_some_and(|m| !m.is_empty()));
            assert_eq!(serde_json::to_value(backend.pairing()).unwrap(), json);
        }
    }

    #[test]
    fn a_pairing_link_fits_in_a_qr_code() {
        // About 450 characters, as pairing.md says.
        let link = format!("https://batonly.ai/pair#{}", "A".repeat(430));
        let svg = qr_svg(&link).expect("encodes");
        assert!(svg.contains("<svg"), "{}", &svg[..80]);
        // Version 15 at M, far below the format's limit.
        let code = qrcode::QrCode::with_error_correction_level(&link, qrcode::EcLevel::M).unwrap();
        assert!(code.width() <= 81, "width {}", code.width());
    }
}
