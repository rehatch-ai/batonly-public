//! The app as a background citizen: a tray (menu bar) icon that shows what
//! needs the user, a window that hides instead of closing, and
//! notifications that open their task when clicked.
//!
//! - The tray icon carries a dot (and, where the platform shows a tray
//!   title, the number) while tasks wait for the user's answer or, on a
//!   computer with a connector, for the user's approval. Its menu opens
//!   the window, the active tasks and the approvals, and quits. On a
//!   computer that shares an agent, the menu and the tooltip also say
//!   whether sharing is on ([`SharingLine`]), and the menu can turn it off.
//! - Closing the window hides it; the backend's worker keeps running, so
//!   results and questions still arrive. The first time, a notice says so.
//!   The user can turn this off ([`crate::settings`]), and it is off by
//!   itself where there is no tray to come back from
//!   ([`Background::tray_usable`]; on Linux, [`crate::tray_host`]).
//! - A notification carries its [`Target`]; a click raises the window and
//!   the web view opens the target (`take_open_target`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use batonly_client::model::{DisplayStatus, PeerView, TaskView};
use tauri::image::Image;
use tauri::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_notification::{ActionPerformed, NotificationExt};

use crate::notices::{self, Change, Notice, Target};
use crate::settings::{self, Settings};
use crate::tray_host::{self, Host, Observed};

/// Event: something asked to be opened; the window then takes it with
/// `take_open_target` (no payload, so the target lives in one place and is
/// handled once).
pub const OPEN_EVENT: &str = "open-target";

/// Event: something about the tray the user should read in the window;
/// the payload is a [`Note`].
pub const NOTE_EVENT: &str = "background-note";

const TRAY_ID: &str = "main";
const MENU_OPEN: &str = "open";
const MENU_APPROVALS: &str = "approvals";
const MENU_QUIT: &str = "quit";
const MENU_SHARING_OFF: &str = "sharing_off";
const MENU_SHARING_ON: &str = "sharing_on";
const MENU_SEE_WHY: &str = "see_why";
/// A task's menu line is `task:<local id>`.
const MENU_TASK: &str = "task:";

/// How long the sharing icon's "Turn sharing off" waits for the first
/// reading of sharing (C52): the app has just started, and the state is
/// read within seconds. A request older than this is dropped.
const OFF_ASKED_FOR: Duration = Duration::from_secs(60);

/// Most active tasks listed in the tray menu, and most characters of a
/// task's title there.
pub const MENU_TASKS: usize = 5;
const MENU_TITLE_MAX: usize = 48;

/// Changes within this long become one tray update.
const SETTLE: Duration = Duration::from_millis(150);

/// Task changes that follow each other within `BATCH_IDLE` are one batch
/// of notifications, up to `BATCH_MAX` after the first.
const BATCH_IDLE: Duration = Duration::from_millis(300);
const BATCH_MAX: Duration = Duration::from_secs(2);

/// What the tray needs to know about one task.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TrayTask {
    title: String,
    status: DisplayStatus,
    created_at: String,
    version: u64,
}

/// Whether a task is still under way (not ended), so the tray lists it.
#[must_use]
pub fn is_active(status: DisplayStatus) -> bool {
    use DisplayStatus as S;
    match status {
        S::Sending
        | S::WaitingForB
        | S::Delivered
        | S::QueuedAtB
        | S::WaitingForApproval
        | S::Working
        | S::NeedsAnswer => true,
        S::NotDelivered
        | S::Done
        | S::Failed
        | S::Interrupted
        | S::StoppedAtLimit
        | S::Canceled
        | S::DeclinedByB
        | S::NotAccepted => false,
    }
}

/// Whether sharing an agent from this computer is on, as the tray says
/// it: the one answer the sharing icon gives too
/// (`batonly_sharing_icon::switch`, C52). Read from the state the Settings
/// card reads (`connector_state`, [`crate::connector_service::tray_line`]);
/// never guessed: a state that is neither on nor off says so.
pub use batonly_sharing_icon::switch::{Item as SharingItem, Reading as Sharing};

/// The tray's sharing line: what it says, and what it can do from the menu
/// ([`Sharing::item`]): turn sharing off where there is a service to turn
/// off, turn it on where this computer can (not Linux), or see why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SharingLine {
    pub sharing: Sharing,
    pub can_turn_off: bool,
    pub can_turn_on: bool,
}

impl SharingLine {
    /// The one item under the line, if any.
    #[must_use]
    pub fn item(self) -> Option<SharingItem> {
        self.sharing.item(self.can_turn_on, self.can_turn_off)
    }
}

/// What the tray shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrayModel {
    /// Tasks that wait for the user's answer.
    pub answers: usize,
    /// Tasks that wait for the user's approval (this computer's connector).
    pub approvals: usize,
    /// The first active tasks: local ID and menu label. Those that need an
    /// answer first, then the newest.
    pub lines: Vec<(String, String)>,
    /// Active tasks not listed.
    pub more: usize,
    /// Whether sharing is on. None: nothing is watching it (no connector
    /// on this computer, or not read yet), so the tray says nothing of it.
    pub sharing: Option<SharingLine>,
}

impl TrayModel {
    /// The badge: everything that waits for the user.
    #[must_use]
    pub fn needs_you(&self) -> usize {
        self.answers + self.approvals
    }

    /// The menu's first line, in a sentence.
    #[must_use]
    pub fn summary(&self) -> String {
        let answers = match self.answers {
            0 => None,
            1 => Some("1 task needs your answer".to_owned()),
            n => Some(format!("{n} tasks need your answer")),
        };
        let approvals = match self.approvals {
            0 => None,
            1 => Some("1 task waits for your approval".to_owned()),
            n => Some(format!("{n} tasks wait for your approval")),
        };
        match (answers, approvals) {
            (None, None) => "Nothing needs you right now".to_owned(),
            (Some(a), None) | (None, Some(a)) => a,
            (Some(a), Some(b)) => format!("{a}, {b}"),
        }
    }

    /// The text shown when the pointer rests on the icon.
    #[must_use]
    pub fn tooltip(&self) -> String {
        let tasks = match self.needs_you() {
            0 => "Batonly".to_owned(),
            1 => "Batonly: 1 task needs you".to_owned(),
            n => format!("Batonly: {n} tasks need you"),
        };
        match self.sharing {
            Some(line) => format!("{tasks}\n{}", line.sharing.line()),
            None => tasks,
        }
    }

    /// The number next to the icon, where the platform shows one.
    #[must_use]
    pub fn count(&self) -> Option<String> {
        let n = self.needs_you();
        (n > 0).then(|| n.to_string())
    }
}

/// A menu label from untrusted text: plain, short, and with `&` doubled so
/// no platform reads it as a keyboard mnemonic.
fn menu_label(title: &str, status: DisplayStatus) -> String {
    let title = notices::plain(title, MENU_TITLE_MAX);
    let title = if title.is_empty() {
        "Untitled task".to_owned()
    } else {
        title.replace('&', "&&")
    };
    format!("{title} · {}", status.label())
}

/// The tray's view of `tasks`, of `approvals` tasks waiting for the user
/// and of `sharing`.
fn model(
    tasks: &HashMap<String, TrayTask>,
    approvals: usize,
    sharing: Option<SharingLine>,
) -> TrayModel {
    let mut active: Vec<(&String, &TrayTask)> =
        tasks.iter().filter(|(_, t)| is_active(t.status)).collect();
    // Needs an answer first, then newest first; the ID settles ties so the
    // menu doesn't reshuffle.
    active.sort_by(|(a_id, a), (b_id, b)| {
        let waits = |t: &TrayTask| t.status != DisplayStatus::NeedsAnswer;
        waits(a)
            .cmp(&waits(b))
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a_id.cmp(b_id))
    });
    TrayModel {
        answers: active
            .iter()
            .filter(|(_, t)| t.status == DisplayStatus::NeedsAnswer)
            .count(),
        approvals,
        lines: active
            .iter()
            .take(MENU_TASKS)
            .map(|(id, t)| ((*id).clone(), menu_label(&t.title, t.status)))
            .collect(),
        more: active.len().saturating_sub(MENU_TASKS),
        sharing,
    }
}

/// What the tray is to a window that is about to hide in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tray {
    /// No icon, or a desktop that shows none: nothing to come back from.
    None,
    /// An icon, and a desktop being asked whether it shows it (Linux,
    /// just after the start or after one failed check).
    Checking,
    /// An icon the user can see.
    Ready,
}

/// The tray's state: the icon was `built` and, on Linux (`needs_host`),
/// what is known of the desktop's `host` for it.
#[must_use]
pub fn tray_state(built: bool, needs_host: bool, host: Host) -> Tray {
    match (built, needs_host, host) {
        (false, ..) | (true, true, Host::Absent) => Tray::None,
        (true, false, _) | (true, true, Host::Present) => Tray::Ready,
        (true, true, Host::Checking) => Tray::Checking,
    }
}

/// What a click on the window's close button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    /// Close the window; the app quits, as it did before.
    Quit,
    /// Hide the window; the app keeps running.
    Hide,
    /// The first time: say that the app keeps running, then hide.
    HideAfterNotice,
    /// Keep the window where it is and say why: the user asked the app
    /// to keep running, and whether there is a tray to hide in isn't
    /// known yet. Neither quitting nor hiding would be right.
    Stay,
}

/// Decide what closing the window does. Without a tray there is no way
/// back to a hidden window, so the app quits whatever the setting says;
/// while that isn't known, the window stays. `recheck`: the tray was lost
/// during this run and no close has asked for it again yet.
#[must_use]
pub fn close_action(settings: &Settings, tray: Tray, recheck: bool) -> CloseAction {
    match tray {
        _ if !settings.keep_running => CloseAction::Quit,
        // A tray that was there a moment ago (a panel restarting) is
        // asked for once more before the app quits over it.
        Tray::None if recheck => CloseAction::Stay,
        Tray::None => CloseAction::Quit,
        Tray::Checking => CloseAction::Stay,
        Tray::Ready if settings.close_notice_shown => CloseAction::Hide,
        Tray::Ready => CloseAction::HideAfterNotice,
    }
}

/// One thing [`close_requested`] does, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseStep {
    /// Keep the window from closing (which would quit the app).
    PreventClose,
    Hide,
    /// Save that the first-close notice was shown, off the UI thread.
    SaveNoticeShown,
    /// The first-close notice, a dialog of its own.
    Notice,
    /// Tell the window, which stays, that the tray is being checked.
    NoteChecking,
}

/// What an action comes to. The window is hidden before the notice is
/// shown: whatever becomes of the dialog, the close button did something.
#[must_use]
pub fn close_steps(action: CloseAction) -> &'static [CloseStep] {
    use CloseStep as S;
    match action {
        CloseAction::Quit => &[],
        CloseAction::Hide => &[S::PreventClose, S::Hide],
        CloseAction::HideAfterNotice => &[S::PreventClose, S::Hide, S::SaveNoticeShown, S::Notice],
        CloseAction::Stay => &[S::PreventClose, S::NoteChecking],
    }
}

/// Something about the tray for the window to say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Note {
    /// `checking`: closing was held back while the desktop is asked about
    /// its tray. `lost`: the tray went away, so the window came back and
    /// closing it now quits. `ready`: the tray is (back) there.
    pub kind: &'static str,
    /// The code of where the tray icon lives ([`tray_place_code`]); the
    /// window words it.
    pub place: &'static str,
}

impl Note {
    fn of(kind: &'static str) -> Self {
        Self {
            kind,
            place: tray_place_code(),
        }
    }
}

/// Where the tray icon lives, as the code the window gets: `menu_bar`
/// (macOS), `notification_area` (Windows) or `system_tray`. The window has
/// the words for it; [`tray_place`] is the same place in English, for the
/// one native notice Rust composes.
#[must_use]
pub fn tray_place_code() -> &'static str {
    if cfg!(target_os = "macos") {
        "menu_bar"
    } else if cfg!(target_os = "windows") {
        "notification_area"
    } else {
        "system_tray"
    }
}

/// Where the tray icon lives, in the platform's words (English, for the
/// close notice, a native dialog the window can't word).
#[must_use]
pub fn tray_place() -> &'static str {
    if cfg!(target_os = "macos") {
        "menu bar"
    } else if cfg!(target_os = "windows") {
        "notification area"
    } else {
        "system tray"
    }
}

/// The one-time notice on the first close. `overflow` (Windows): say
/// where Windows may put the icon and how the person can keep it in view.
#[must_use]
pub fn close_notice(place: &str, overflow: bool) -> String {
    let overflow = if overflow {
        format!("\n\n{OVERFLOW_NOTE} {SHARING_ICON_NOTE}")
    } else {
        String::new()
    };
    format!(
        "Batonly keeps running in the {place} so results and questions reach you. Quit from the {place} icon.{overflow}\n\nYou can turn this off in Settings."
    )
}

/// Windows puts a new tray icon under the arrow by the clock (the
/// overflow), and only the person can bring it out: an app can't (#1316).
/// True on Windows 10 and 11.
pub const OVERFLOW_NOTE: &str = "Windows may hide the icon under the ^ arrow next to the clock, so to keep it in view, choose \u{201c}Open taskbar settings\u{201d} and turn on Batonly's icon there.";
/// The close notice's sentence about the sharing icon (Windows, #1316): it
/// shows while Batonly is quit and sharing goes on. Its absence is never
/// said to mean anything: the check is Settings, Sharing.
pub const SHARING_ICON_NOTE: &str = "When you quit Batonly while sharing is on, a separate sharing icon usually shows it; keep it in view the same way (taskbar settings may list it as \u{201c}Batonly sharing\u{201d} or as batonly-sharing). To check whether sharing is on, open Batonly, Settings, Sharing.";
/// The close notice's extra button on Windows (its first), and what it opens.
pub const TASKBAR_BUTTON: &str = "Open taskbar settings";
pub const TASKBAR_SETTINGS: &str = "ms-settings:taskbar";

/// What the settings window shows.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct BackgroundView {
    /// The setting: closing the window keeps the app running.
    pub keep_running: bool,
    /// There is a tray icon to come back from. Without one, closing the
    /// window quits whatever the setting says.
    pub available: bool,
    /// `menu_bar`, `notification_area` or `system_tray` ([`tray_place_code`]).
    pub place: &'static str,
    /// The number of the newest change applied; the window numbers its
    /// next one above it, so changes apply in click order.
    pub seq: u64,
    /// `ready`, `checking` (Linux: the desktop is being asked whether it
    /// shows the icon) or `none`.
    pub tray: &'static str,
}

/// How long the tray may stay "being checked". The watcher settles it
/// within two checks and the pause between them; past this it isn't
/// running (its thread couldn't start, or died), and there is no tray as
/// far as closing is concerned: the window must not be held open forever.
pub const CHECKING_MAX: Duration = Duration::from_secs(15);

/// `tray`, or no tray when it has been "being checked" for too long.
#[must_use]
pub fn settled(tray: Tray, checking_for: Duration) -> Tray {
    if tray == Tray::Checking && checking_for >= CHECKING_MAX {
        Tray::None
    } else {
        tray
    }
}

/// The app's background state, managed by Tauri.
pub struct Background {
    pub settings: settings::Store,
    tasks: Mutex<HashMap<String, TrayTask>>,
    approvals: Mutex<usize>,
    /// The tray icon was created.
    tray_built: AtomicBool,
    /// Linux: what is known of the desktop's host for tray icons
    /// ([`watch_host`]), as [`host_code`]. Not read on other platforms.
    host: AtomicU8,
    /// Since when `host` has been [`Host::Checking`] ([`settled`]).
    checking_since: Mutex<Instant>,
    /// The host was lost during this run and hasn't been asked for again
    /// by a close ([`close_action`]'s `recheck`).
    after_loss: AtomicBool,
    /// Wakes [`watch_host`] before its next turn (the setting changed).
    host_wake: Mutex<Option<mpsc::Sender<()>>>,
    /// A task change couldn't be queued for notifying (said once).
    queue_failed: AtomicBool,
    /// Linux: the notification server said it shows the body as plain
    /// text, so nothing is escaped for it.
    body_plain: AtomicBool,
    /// Task changes on their way to becoming notifications
    /// ([`watch_changes`]).
    changes: Mutex<Option<mpsc::Sender<Change>>>,
    /// Reads the paired devices (set by the app once its backend runs).
    peers: Mutex<Option<PeersReader>>,
    /// Bounds how many notifications one task and one device can raise.
    limiter: Mutex<notices::Limiter>,
    /// The start the limiter's times are counted from.
    started: Instant,
    /// What the window should open, until it takes it.
    pending: Mutex<Option<Target>>,
    /// When Settings, Sharing was last asked for (#1316): the wait for a
    /// system question counts from the newest request.
    sharing_asked_at: Mutex<Option<Instant>>,
    /// Wakes the thread that redraws the tray.
    wake: Mutex<Option<mpsc::Sender<()>>>,
    /// Whether sharing is on, and whether anything keeps that current:
    /// one lock, so a line is never kept after the watching ended.
    sharing: Mutex<SharingShown>,
    /// The tray's "Turn sharing off": turns it off, with no question.
    sharing_off: Mutex<Option<SharingOff>>,
    /// The tray's "Turn sharing on": asks its question, then turns it on.
    sharing_on: Mutex<Option<SharingOff>>,
    /// When the sharing icon asked for "Turn sharing off"
    /// (`--open=sharing-off`, C52): decided by the next line read within
    /// [`OFF_ASKED_FOR`] ([`Self::set_sharing`]).
    off_asked: Mutex<Option<Instant>>,
}

type PeersReader = Box<dyn Fn() -> Vec<PeerView> + Send>;
type SharingOff = Box<dyn Fn() + Send>;

/// What the tray knows of sharing.
#[derive(Debug, Default)]
struct SharingShown {
    /// Something keeps `line` current ([`Background::watch_sharing`]):
    /// without it a line read once would go stale, so none is kept.
    watched: bool,
    /// Whether sharing is on, while watched; None otherwise.
    line: Option<SharingLine>,
}

fn host_code(host: Host) -> u8 {
    match host {
        Host::Checking => 0,
        Host::Present => 1,
        Host::Absent => 2,
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Background {
    #[must_use]
    pub fn new(settings: settings::Store) -> Self {
        Self {
            settings,
            tasks: Mutex::new(HashMap::new()),
            approvals: Mutex::new(0),
            tray_built: AtomicBool::new(false),
            host: AtomicU8::new(host_code(Host::Checking)),
            checking_since: Mutex::new(Instant::now()),
            after_loss: AtomicBool::new(false),
            host_wake: Mutex::new(None),
            queue_failed: AtomicBool::new(false),
            body_plain: AtomicBool::new(false),
            changes: Mutex::new(None),
            peers: Mutex::new(None),
            limiter: Mutex::new(notices::Limiter::default()),
            started: Instant::now(),
            pending: Mutex::new(None),
            sharing_asked_at: Mutex::new(None),
            wake: Mutex::new(None),
            sharing: Mutex::new(SharingShown::default()),
            sharing_off: Mutex::new(None),
            sharing_on: Mutex::new(None),
            off_asked: Mutex::new(None),
        }
    }

    /// Something now keeps sharing's state current (`watching`), and
    /// `off` turns it off from the tray; or nothing does any more, and the
    /// tray stops saying anything about sharing.
    pub fn watch_sharing(&self, watching: bool, off: Option<SharingOff>, on: Option<SharingOff>) {
        {
            let mut shown = lock(&self.sharing);
            shown.watched = watching;
            if !watching {
                shown.line = None;
            }
        }
        if !watching {
            // An ask from the icon waits for this watcher's lines only.
            *lock(&self.off_asked) = None;
        }
        *lock(&self.sharing_off) = off;
        *lock(&self.sharing_on) = on;
        self.redraw();
    }

    /// The sharing icon's "Turn sharing off" started or reached this app
    /// (`--open=sharing-off`, C52). Only narrows: the next line read
    /// decides ([`Self::set_sharing`]). While sharing is on and this app's
    /// menu is there, it does exactly what that menu's "Turn sharing off"
    /// does ([`Self::turn_sharing_off`]); in any other state, or with no
    /// menu, it is dropped. Never anything else.
    pub fn ask_sharing_off(&self) {
        self.ask_sharing_off_at(Instant::now());
    }

    fn ask_sharing_off_at(&self, now: Instant) {
        *lock(&self.off_asked) = Some(now);
        let line = lock(&self.sharing).line;
        if line.is_some() {
            self.settle_off_asked(line, now);
        }
    }

    /// [`Self::ask_sharing_off`]'s decision, at a line read at `now`: one
    /// asked longer ago than [`OFF_ASKED_FOR`] is dropped, never acted on.
    /// Before the tray is up it waits (the app has just started); once it
    /// is up, the first line read decides, once.
    fn settle_off_asked(&self, line: Option<SharingLine>, now: Instant) {
        {
            let mut asked = lock(&self.off_asked);
            let Some(at) = *asked else {
                return;
            };
            if now.saturating_duration_since(at) > OFF_ASKED_FOR {
                *asked = None;
                return;
            }
            // Shown, not only built: on Linux also a desktop that shows it.
            if self.tray() != Tray::Ready {
                return;
            }
            *asked = None;
        }
        if line.and_then(SharingLine::item) == Some(SharingItem::TurnOff) {
            self.turn_sharing_off();
        }
    }

    /// Sharing's state as last read (None: it couldn't be read in a way
    /// that says anything). Kept only while it is watched: the flag is
    /// read under the same lock the line is written under, so a read
    /// racing the end of the watching can't put a line back after it.
    pub fn set_sharing(&self, line: Option<SharingLine>) {
        self.set_sharing_after(line, || {});
    }

    /// [`Self::set_sharing`], running `first` just before it takes the
    /// lock: where a check made outside the lock would already have been
    /// made (tests drive the race with it). Not behind `cfg(test)`: the
    /// hook has to sit inside the one body, between the start and the
    /// lock, for the test to fail on a check made before the hook; a
    /// test-only copy of the body would test code that doesn't ship.
    /// Its limit: a check placed between the hook and the lock would
    /// still pass the test while the race came back. The check that
    /// ships is inside the lock. Production passes a no-op, which
    /// compiles away.
    fn set_sharing_after(&self, line: Option<SharingLine>, first: impl FnOnce()) {
        first();
        let changed = {
            let mut shown = lock(&self.sharing);
            if !shown.watched {
                return;
            }
            let changed = shown.line != line;
            shown.line = line;
            changed
        };
        self.settle_off_asked(line, Instant::now());
        // Read every few seconds: the tray is woken only for a change.
        if changed {
            self.redraw();
        }
    }

    /// The tray's "Turn sharing off" was chosen. `off` is called with
    /// `sharing_off` held, so it must return at once and must not take
    /// any lock of this `Background`: the one set by
    /// `connector_service::watch` only spawns its task.
    fn turn_sharing_off(&self) {
        if let Some(off) = lock(&self.sharing_off).as_ref() {
            off();
        }
    }

    /// The tray's "Turn sharing on" was chosen: as [`Self::turn_sharing_off`],
    /// `on` only spawns its task (which asks its question first).
    fn turn_sharing_on(&self) {
        if let Some(on) = lock(&self.sharing_on).as_ref() {
            on();
        }
    }

    /// Remember a task as the backend last described it. An older version
    /// arriving late changes nothing.
    pub fn task_seen(&self, task: &TaskView) {
        {
            let mut tasks = lock(&self.tasks);
            if tasks
                .get(&task.local_id)
                .is_some_and(|t| t.version > task.version)
            {
                return;
            }
            tasks.insert(
                task.local_id.clone(),
                TrayTask {
                    title: task.title.clone(),
                    status: task.status,
                    created_at: task.created_at.clone(),
                    version: task.version,
                },
            );
        }
        self.redraw();
    }

    /// How many tasks wait for the user's approval on this computer.
    pub fn set_approvals(&self, waiting: usize) {
        *lock(&self.approvals) = waiting;
        self.redraw();
    }

    #[must_use]
    pub fn model(&self) -> TrayModel {
        model(
            &lock(&self.tasks),
            *lock(&self.approvals),
            lock(&self.sharing).line,
        )
    }

    /// What the window should open, taken once (the window takes it with
    /// [`Self::take_target_unless_asking`]).
    #[cfg(test)]
    #[must_use]
    pub fn take_target(&self) -> Option<Target> {
        lock(&self.pending).take()
    }

    /// Forget Settings, Sharing (or "Is everything ready?", item 895) if it
    /// is still waiting (and only those), when its newest request is at
    /// least `bound` old at `now`; whether it did.
    pub fn drop_sharing_settings(&self, bound: Duration, now: Instant) -> bool {
        let mut pending = lock(&self.pending);
        let old =
            lock(&self.sharing_asked_at).is_none_or(|t| now.saturating_duration_since(t) >= bound);
        if held_back_by_a_question(pending.as_ref()) && old {
            *pending = None;
            return true;
        }
        false
    }

    /// Whether the newest request for Settings, Sharing is younger than
    /// `bound` at `now`.
    fn sharing_asked_within(&self, bound: Duration, now: Instant) -> bool {
        lock(&self.sharing_asked_at).is_some_and(|t| now.saturating_duration_since(t) < bound)
    }

    /// As [`Self::take_target`], except that Settings, Sharing (the sharing
    /// icon's, #1316) is not handed out while one of the app's system
    /// questions is open (`asking`): it stays pending, so the page never
    /// opens over a question the person is deciding.
    #[must_use]
    pub fn take_target_unless_asking(&self, asking: bool) -> Taken {
        let mut pending = lock(&self.pending);
        if asking && held_back_by_a_question(pending.as_ref()) {
            return Taken::HeldBack;
        }
        Taken::Target(pending.take())
    }

    fn redraw(&self) {
        if let Some(wake) = lock(&self.wake).as_ref() {
            let _ = wake.send(());
        }
    }

    fn host(&self) -> Host {
        match self.host.load(Ordering::Acquire) {
            1 => Host::Present,
            2 => Host::Absent,
            _ => Host::Checking,
        }
    }

    /// What is known of the tray. Only reads memory, so it is safe on the
    /// UI thread.
    #[must_use]
    pub fn tray(&self) -> Tray {
        let tray = tray_state(
            self.tray_built.load(Ordering::Acquire),
            cfg!(target_os = "linux"),
            self.host(),
        );
        settled(tray, lock(&self.checking_since).elapsed())
    }

    fn set_host(&self, host: Host) {
        let before = self.host.swap(host_code(host), Ordering::AcqRel);
        if host == Host::Checking && before != host_code(Host::Checking) {
            *lock(&self.checking_since) = Instant::now();
        }
        if host == Host::Present {
            self.after_loss.store(false, Ordering::Release);
        }
    }

    /// Have the tray host asked about now, not at the next turn.
    pub fn check_host(&self) {
        if let Some(wake) = lock(&self.host_wake).as_ref() {
            let _ = wake.send(());
        }
    }

    /// The setting is being turned on: what is known of the host is stale
    /// (nothing is asked while it is off), so the tray is "being checked"
    /// from now. It doesn't wake the watcher: that is [`Self::check_host`],
    /// once the new setting is in memory, or the watcher would see the
    /// setting off and wait out its whole refresh (#418 m1). Call both
    /// only for a change that applies: a refused one must leave the tray
    /// state alone.
    pub fn begin_check(&self) {
        *lock(&self.checking_since) = Instant::now();
        self.host
            .store(host_code(Host::Checking), Ordering::Release);
    }

    #[must_use]
    pub fn view(&self) -> BackgroundView {
        let tray = self.tray();
        BackgroundView {
            keep_running: self.settings.get().keep_running,
            available: tray != Tray::None,
            place: tray_place_code(),
            seq: self.settings.seq(),
            tray: match tray {
                Tray::Ready => "ready",
                Tray::Checking => "checking",
                Tray::None => "none",
            },
        }
    }

    /// The window's close button was pressed: what to do about it. The
    /// first hide also notes, in memory, that its notice was shown (saved
    /// by [`CloseStep::SaveNoticeShown`]). Nothing here waits for a disk
    /// or the desktop.
    pub fn on_close(&self) -> CloseAction {
        let settings = self.settings.get();
        let tray = self.tray();
        // Used up by the close it holds back: the next one quits if the
        // tray is still gone.
        let recheck = settings.keep_running
            && tray == Tray::None
            && self.after_loss.swap(false, Ordering::AcqRel);
        let action = close_action(&settings, tray, recheck);
        if action == CloseAction::HideAfterNotice {
            self.settings.change(|s| s.close_notice_shown = true);
        }
        action
    }

    /// How the app reads the paired devices, to tell who unpaired.
    pub fn set_peers(&self, read: impl Fn() -> Vec<PeerView> + Send + 'static) {
        *lock(&self.peers) = Some(Box::new(read));
    }

    /// The reader is called with `peers` held, so it must not take any
    /// lock of this `Background`. The app's one reads the paired devices
    /// from the store, on the notifications thread only.
    fn read_peers(&self) -> Vec<PeerView> {
        lock(&self.peers)
            .as_ref()
            .map(|read| read())
            .unwrap_or_default()
    }

    /// A task changed. If the change may be worth a notification it is
    /// handed to [`watch_changes`], which batches: this runs on the
    /// backend's worker and only queues.
    pub fn task_changed(&self, previous: Option<&TaskView>, current: &TaskView) {
        let changed = previous.is_none_or(|p| p.status != current.status);
        let may_notify =
            current.wants_attention() || notices::ended_by_unpairing(previous, current);
        if changed
            && may_notify
            && let Some(changes) = lock(&self.changes).as_ref()
            && changes.send((previous.cloned(), current.clone())).is_err()
            && !self.queue_failed.swap(true, Ordering::AcqRel)
        {
            batonly_core::elog!("batonly: notifications stopped (their thread ended)");
        }
    }

    /// Run one turn of the tray host watcher. A panic in it must not end
    /// the watcher with the tray "being checked" for good: there is then
    /// no tray (closing quits) until a later turn says otherwise.
    fn guarded_turn<T>(&self, turn: impl FnOnce() -> T) -> Option<T> {
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(turn)).ok();
        if done.is_none() {
            self.set_host(Host::Absent);
        }
        done
    }

    /// `wanted` less what the limits per task and per device hold back
    /// (every notice whose words or timing the other side chooses goes
    /// through here).
    pub fn admit(&self, wanted: Vec<(Notice, notices::Source)>) -> Vec<Notice> {
        lock(&self.limiter).admit(self.started.elapsed(), wanted)
    }

    /// The notifications for one batch of task changes: what the changes
    /// call for, less what the limits per task and per device hold back.
    fn notices_for(&self, batch: &[Change]) -> Vec<Notice> {
        let wanted = notices::for_batch_sourced(batch, || self.read_peers());
        self.admit(wanted)
    }
}

/// The changes that belong with `first`: those that follow within `idle`
/// of each other, until `max` after the first.
fn batch(rx: &mpsc::Receiver<Change>, first: Change, idle: Duration, max: Duration) -> Vec<Change> {
    let began = Instant::now();
    let mut batch = vec![first];
    while began.elapsed() < max {
        match rx.recv_timeout(idle) {
            Ok(change) => batch.push(change),
            Err(_) => break,
        }
    }
    batch
}

/// Turn task changes into notifications on a thread of its own: B ending
/// fifteen tasks at once is one notification, and the paired devices are
/// read once for it, not on the backend's worker.
fn watch_changes<R: Runtime>(app: &AppHandle<R>) {
    let Some(bg) = app.try_state::<Background>() else {
        return;
    };
    let (tx, rx) = mpsc::channel();
    *lock(&bg.changes) = Some(tx);
    let app = app.clone();
    let _ = std::thread::Builder::new()
        .name("batonly-notices".into())
        .spawn(move || {
            while let Ok(first) = rx.recv() {
                let changes = batch(&rx, first, BATCH_IDLE, BATCH_MAX);
                // A batch that panics (a notification server gone wrong)
                // costs its own notifications, not every later one.
                let shown = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if let Some(bg) = app.try_state::<Background>() {
                        for notice in bg.notices_for(&changes) {
                            notify(&app, &notice);
                        }
                    }
                }));
                if shown.is_err() {
                    batonly_core::elog!("batonly: a batch of notifications failed");
                }
            }
        });
}

/// What an answer about the tray host means for the window: whether to
/// show it again (it was `hidden` and the host is gone for good), and what
/// to tell the user. `was` is the tray's state before the answer; `asked`:
/// the answer was asked for (a close was held back for it).
fn host_effects(
    seen: Observed,
    was: Tray,
    hidden: bool,
    asked: bool,
) -> (bool, Option<&'static str>) {
    match seen.host {
        // The window comes back, or was there all along.
        _ if seen.lost => (hidden, Some(if hidden { "lost" } else { "gone" })),
        // Also takes back an earlier "checking", "lost" or "none".
        Host::Present if was != Tray::Ready => (false, Some("ready")),
        // The answer a "checking" was waiting for.
        Host::Absent if was == Tray::Checking || asked => (false, Some("none")),
        _ => (false, None),
    }
}

/// Wait up to `limit`, or until woken (then true).
fn wait(rx: &mpsc::Receiver<()>, limit: Duration) -> bool {
    let woken = match rx.recv_timeout(limit) {
        Ok(()) => true,
        Err(mpsc::RecvTimeoutError::Timeout) => false,
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            std::thread::sleep(limit);
            false
        }
    };
    while rx.try_recv().is_ok() {}
    woken
}

/// One turn of the watcher: ask (unless the setting is off), remember,
/// and do what the answer calls for. Returns how long until the next.
fn host_turn<R: Runtime>(
    app: &AppHandle<R>,
    bg: &Background,
    watch: &mut tray_host::HostWatch,
    asked: bool,
) -> Duration {
    if !bg.settings.get().keep_running {
        // The answer is only used to hide the window.
        watch.reset();
        bg.set_host(Host::Checking);
        return tray_host::REFRESH;
    }
    let was = bg.tray();
    let seen = watch.observe(tray_host::present(), Instant::now());
    bg.set_host(seen.host);
    if seen.lost {
        bg.after_loss.store(true, Ordering::Release);
    }
    let hidden = app
        .get_webview_window("main")
        .is_some_and(|w| w.is_visible().is_ok_and(|shown| !shown));
    let (reshow, note) = host_effects(seen, was, hidden, asked);
    if reshow {
        show_quietly(app);
    }
    if let Some(kind) = note {
        let _ = app.emit_to(crate::windows::MAIN, NOTE_EVENT, Note::of(kind));
    }
    seen.next
}

/// Sets "no tray" when the watcher's thread ends, however it ends.
struct NoTrayOnExit<R: Runtime>(AppHandle<R>);

impl<R: Runtime> Drop for NoTrayOnExit<R> {
    fn drop(&mut self) {
        if let Some(bg) = self.0.try_state::<Background>() {
            bg.set_host(Host::Absent);
        }
    }
}

/// Linux: keep what is known of the tray host current on a thread of its
/// own, so the UI thread never waits for the session bus. One failed
/// check decides nothing ([`tray_host::HostWatch`]). When the host is gone
/// for good while the window is hidden, the window is shown again,
/// without taking the focus, and says why. Nothing is asked while the
/// setting is off: the answer is only used to hide the window.
///
/// The tray is never left "being checked" for good: a thread that can't
/// start, a turn that panics and a thread that ends all mean "no tray"
/// (closing quits), and [`settled`] says the same of a check that takes
/// too long. A turn that panicked is followed by the next as usual.
fn watch_host<R: Runtime>(app: &AppHandle<R>) {
    let Some(bg) = app.try_state::<Background>() else {
        return;
    };
    let (tx, rx) = mpsc::channel();
    *lock(&bg.host_wake) = Some(tx);
    let handle = app.clone();
    let spawned = std::thread::Builder::new()
        .name("batonly-tray-host".into())
        .spawn(move || {
            let _no_tray = NoTrayOnExit(handle.clone());
            let mut watch = tray_host::HostWatch::default();
            let mut asked = false;
            loop {
                let Some(bg) = handle.try_state::<Background>() else {
                    return;
                };
                let next = bg
                    .guarded_turn(|| host_turn(&handle, &bg, &mut watch, asked))
                    .unwrap_or_else(|| {
                        batonly_core::elog!(
                            "batonly: the tray check failed; closing the window quits"
                        );
                        watch.reset();
                        tray_host::REFRESH
                    });
                asked = wait(&rx, next);
            }
        });
    if spawned.is_err() {
        batonly_core::elog!("batonly: the tray can't be checked; closing the window quits");
        bg.set_host(Host::Absent);
    }
}

/// How often the notification server is asked again what it can do: it
/// can be replaced while the app runs (another daemon, a shell restart).
const CAPABILITIES_REFRESH: Duration = Duration::from_mins(5);

/// Linux: learn whether the notification server shows the body as plain
/// text, off the UI thread, and keep that current. Until it says so (and
/// whenever it can't be asked), bodies are escaped as for markup.
fn watch_capabilities<R: Runtime>(app: &AppHandle<R>) {
    let app = app.clone();
    let _ = std::thread::Builder::new()
        .name("batonly-notify-caps".into())
        .spawn(move || {
            loop {
                let plain = tray_host::body_is_plain_text();
                let Some(bg) = app.try_state::<Background>() else {
                    return;
                };
                bg.body_plain.store(plain, Ordering::Release);
                std::thread::sleep(CAPABILITIES_REFRESH);
            }
        });
}

/// The app icon with a dot in the top right corner: something needs the
/// user. `rgba` is `width` × `height` pixels of four bytes; anything else
/// is returned unchanged.
#[must_use]
pub fn badged(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut out = rgba.to_vec();
    let (wide, high) = (i64::from(width), i64::from(height));
    if wide == 0 || high == 0 || i64::try_from(out.len()).ok() != Some(wide * high * 4) {
        return out;
    }
    // A third of the icon wide, tucked into the corner.
    let radius = (wide.min(high) / 6).max(2);
    let (centre_x, centre_y) = (wide - radius - 1, radius);
    // A light ring keeps the dot apart from the icon behind it.
    let (dot, ring) = ([0xef, 0x44, 0x44, 0xff], [0xff, 0xff, 0xff, 0xff]);
    for (at, pixel) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let Ok(at) = i64::try_from(at) else { break };
        let distance2 = (at % wide - centre_x).pow(2) + (at / wide - centre_y).pow(2);
        if distance2 <= (radius - 1).pow(2) {
            *pixel = dot;
        } else if distance2 <= radius.pow(2) {
            *pixel = ring;
        }
    }
    out
}

/// The tray icon's picture, plain and with the dot.
struct Icons {
    plain: Vec<u8>,
    badged: Vec<u8>,
    width: u32,
    height: u32,
}

impl Icons {
    /// From the app's own icon (the bundle's first PNG, 32 × 32; the
    /// `.ico` on Windows), which Tauri decoded at build time.
    fn of(icon: &Image<'_>) -> Self {
        let (width, height) = (icon.width(), icon.height());
        Self {
            plain: icon.rgba().to_vec(),
            badged: badged(icon.rgba(), width, height),
            width,
            height,
        }
    }

    fn image(&self, badge: bool) -> Image<'_> {
        let rgba = if badge { &self.badged } else { &self.plain };
        Image::new(rgba, self.width, self.height)
    }
}

/// Bring the window back: shown, not minimized, in front.
pub fn show_main<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// Put the window back on screen without taking the focus from what the
/// user is doing (as far as the window manager leaves that to the app).
fn show_quietly<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
    }
}

/// The pages that never open over one of the app's system questions: they
/// wait until it closes ([`open_when_asked`]), and are dropped if it stays
/// open for [`QUESTION_LOOK_FOR`]. Settings, Sharing (#1316) and "Is
/// everything ready?" (`Target::ShareCheck`, item 895).
pub(crate) fn held_back_by_a_question(target: Option<&Target>) -> bool {
    matches!(
        target,
        Some(Target::SharingSettings | Target::ShareCheck | Target::BoxSetup)
    )
}

/// What [`Background::take_target_unless_asking`] gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Taken {
    Target(Option<Target>),
    /// Settings, Sharing waits for a system question to close.
    HeldBack,
}

/// How often, and how long at most, [`open_when_asked`] looks whether the
/// system question has closed.
const QUESTION_LOOK_EVERY: Duration = Duration::from_millis(250);
const QUESTION_LOOK_FOR: Duration = Duration::from_mins(10);

/// Tell the window again once the app's system question has closed, so it
/// takes the target held back meanwhile. One watcher at a time. If a new
/// question opens right after, the window's next ask is held back again and
/// starts a new watcher. If the question is still open after
/// [`QUESTION_LOOK_FOR`], the request is dropped (the window was in front
/// all along), so Settings never opens unasked much later.
pub fn open_when_asked<R: Runtime>(app: &AppHandle<R>) {
    static WATCHING: AtomicBool = AtomicBool::new(false);
    if WATCHING.swap(true, Ordering::AcqRel) {
        return;
    }
    let app = app.clone();
    let started = std::thread::Builder::new()
        .name("batonly-open-after-question".into())
        .spawn(move || {
            // Counted from the newest request (#1346): a new one while the
            // question stays open gives it the whole wait again.
            let fresh = || {
                app.try_state::<Background>()
                    .is_some_and(|bg| bg.sharing_asked_within(QUESTION_LOOK_FOR, Instant::now()))
            };
            let closed = loop {
                if !crate::confirm::dialog_open() {
                    break true;
                }
                if !fresh() {
                    break false;
                }
                std::thread::sleep(QUESTION_LOOK_EVERY);
            };
            WATCHING.store(false, Ordering::Release);
            if closed {
                let _ = app.emit_to(crate::windows::MAIN, OPEN_EVENT, ());
            } else if let Some(bg) = app.try_state::<Background>() {
                bg.drop_sharing_settings(QUESTION_LOOK_FOR, Instant::now());
            }
        });
    if started.is_err() {
        WATCHING.store(false, Ordering::Release);
    }
}

/// Raise the window and have it open `target`.
pub fn open<R: Runtime>(app: &AppHandle<R>, target: Target) {
    // A card notice's key opens its card only while that card waits.
    if let Target::Card { key } = &target {
        crate::card_notice::clicked(app, key);
        return;
    }
    if let Some(bg) = app.try_state::<Background>() {
        if held_back_by_a_question(Some(&target)) {
            *lock(&bg.sharing_asked_at) = Some(Instant::now());
        }
        *lock(&bg.pending) = Some(target);
    }
    show_main(app);
    let _ = app.emit_to(crate::windows::MAIN, OPEN_EVENT, ());
}

/// Show `notice`; a click on it opens its target, where the platform
/// reports clicks (see `apps/desktop/README.md` for where it doesn't).
/// Every notification of the app goes through here, so the body is escaped
/// where the server reads it as markup ([`notices::BODY_IS_MARKUP`], unless
/// the server said it shows plain text).
///
/// With a click handler registered the plugin waits for each notification
/// on a thread of its own on macOS and Windows, until it is clicked or
/// goes away. That is the plugin's design and the price of the click; the
/// threads are parked and end with the notification.
///
/// A card notice (C71) goes through [`crate::card_notice`] on Windows and
/// in the bundled macOS app, which can take it away again; elsewhere it
/// carries an ID the plugin can close it by (Linux).
pub fn notify<R: Runtime>(app: &AppHandle<R>, notice: &Notice) {
    let card = crate::card_notice::key_of(&notice.target);
    if let Some(key) = card
        && crate::card_notice::show(app, key, notice)
    {
        return;
    }
    let plain = app
        .try_state::<Background>()
        .is_some_and(|bg| bg.body_plain.load(Ordering::Acquire));
    let mut builder = app.notification().builder();
    if let Some(key) = card {
        builder = builder.id(crate::card_notice::plugin_id(key));
    }
    let _ = builder
        .title(&notice.title)
        .body(notices::body_for(
            &notice.body,
            notices::BODY_IS_MARKUP && !plain,
        ))
        .extra(notices::TARGET_KEY, &notice.target)
        .show();
}

/// A notification was clicked: open what it points at. A click that names
/// nothing we know still brings the window up.
fn clicked<R: Runtime>(app: &AppHandle<R>, performed: &ActionPerformed) {
    let target = performed
        .notification()
        .and_then(|n| notices::target_of(n.extra()));
    match target {
        Some(target) => open(app, target),
        None => show_main(app),
    }
}

fn listen_for_clicks<R: Runtime>(app: &AppHandle<R>) {
    let handle = app.clone();
    let _ = app
        .notification()
        .on_action(move |performed| clicked(&handle, performed));
}

fn build_menu<R: Runtime>(app: &AppHandle<R>, model: &TrayModel) -> tauri::Result<Menu<R>> {
    let none = None::<&str>;
    let menu = Menu::new(app)?;
    menu.append(&MenuItem::with_id(
        app,
        "summary",
        model.summary(),
        false,
        none,
    )?)?;
    menu.append(&MenuItem::with_id(
        app,
        MENU_OPEN,
        "Open Batonly",
        true,
        none,
    )?)?;
    if model.approvals > 0 {
        menu.append(&MenuItem::with_id(
            app,
            MENU_APPROVALS,
            "Review approvals…",
            true,
            none,
        )?)?;
    }
    if !model.lines.is_empty() {
        menu.append(&PredefinedMenuItem::separator(app)?)?;
        for (local_id, label) in &model.lines {
            menu.append(&MenuItem::with_id(
                app,
                format!("{MENU_TASK}{local_id}"),
                label,
                true,
                none,
            )?)?;
        }
        if model.more > 0 {
            let more = format!("{} more in Batonly", model.more);
            menu.append(&MenuItem::with_id(app, "more", more, false, none)?)?;
        }
    }
    if let Some(line) = model.sharing {
        menu.append(&PredefinedMenuItem::separator(app)?)?;
        menu.append(&MenuItem::with_id(
            app,
            "sharing",
            line.sharing.line(),
            false,
            none,
        )?)?;
        // The one item under the line, the same as the sharing icon's
        // (C52). "Turn sharing off" asks nothing (C47 part C).
        if let Some(item) = line.item() {
            let id = match item {
                SharingItem::TurnOff => MENU_SHARING_OFF,
                SharingItem::TurnOn => MENU_SHARING_ON,
                SharingItem::SeeWhy => MENU_SEE_WHY,
            };
            menu.append(&MenuItem::with_id(app, id, item.words(), true, none)?)?;
        }
    }
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    menu.append(&MenuItem::with_id(
        app,
        MENU_QUIT,
        "Quit Batonly",
        true,
        none,
    )?)?;
    Ok(menu)
}

/// What a tray menu line does, from its ID.
#[derive(Debug, PartialEq, Eq)]
enum MenuAction {
    Open,
    OpenTarget(Target),
    TurnSharingOff,
    TurnSharingOn,
    Quit,
}

fn menu_action(id: &str) -> Option<MenuAction> {
    match id {
        MENU_OPEN => Some(MenuAction::Open),
        MENU_APPROVALS => Some(MenuAction::OpenTarget(Target::Approvals)),
        MENU_QUIT => Some(MenuAction::Quit),
        MENU_SHARING_OFF => Some(MenuAction::TurnSharingOff),
        MENU_SHARING_ON => Some(MenuAction::TurnSharingOn),
        // "See why…": Settings, Sharing, where the cause and its fix are.
        MENU_SEE_WHY => Some(MenuAction::OpenTarget(Target::SharingSettings)),
        _ => id.strip_prefix(MENU_TASK).map(|local_id| {
            MenuAction::OpenTarget(Target::Task {
                local_id: local_id.to_owned(),
            })
        }),
    }
}

// Tauri hands the event over by value.
#[allow(clippy::needless_pass_by_value)]
fn on_menu<R: Runtime>(app: &AppHandle<R>, event: MenuEvent) {
    match menu_action(event.id().as_ref()) {
        Some(MenuAction::Open) => show_main(app),
        Some(MenuAction::OpenTarget(target)) => open(app, target),
        Some(MenuAction::TurnSharingOff) => {
            if let Some(bg) = app.try_state::<Background>() {
                bg.turn_sharing_off();
            }
        }
        Some(MenuAction::TurnSharingOn) => {
            if let Some(bg) = app.try_state::<Background>() {
                bg.turn_sharing_on();
            }
        }
        // Quit means quit: the worker stops with the process, as it did
        // when closing the window quit the app.
        Some(MenuAction::Quit) => app.exit(0),
        None => {}
    }
}

fn apply<R: Runtime>(app: &AppHandle<R>, icons: &Icons, model: &TrayModel) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    if let Ok(menu) = build_menu(app, model) {
        let _ = tray.set_menu(Some(menu));
    }
    let _ = tray.set_icon(Some(icons.image(model.needs_you() > 0)));
    let _ = tray.set_tooltip(Some(model.tooltip()));
    // macOS shows the number next to the icon, Linux where the desktop
    // does; Windows has no tray title (the dot and the tooltip say it).
    let _ = tray.set_title(model.count());
    // The Dock (macOS) and launchers that show a count (Linux); nothing on
    // Windows.
    if let Some(window) = app.get_webview_window("main") {
        let count = i64::try_from(model.needs_you()).ok().filter(|n| *n > 0);
        let _ = window.set_badge_count(count);
    }
}

/// Create the tray icon and keep it up to date. Without one (no tray
/// support on this desktop) the app works as before: closing the window
/// quits. Notification clicks are handled either way.
pub fn start<R: Runtime>(app: &AppHandle<R>) {
    listen_for_clicks(app);
    watch_changes(app);
    let Some(bg) = app.try_state::<Background>() else {
        return;
    };
    if cfg!(target_os = "linux") {
        watch_capabilities(app);
    }
    let icons = match guarded(|| build(app)) {
        Ok(icons) => icons,
        Err(why) => {
            batonly_core::elog!("batonly: no tray icon ({why}); closing the window quits");
            return;
        }
    };
    bg.tray_built.store(true, Ordering::Release);
    if cfg!(target_os = "linux") {
        watch_host(app);
    }

    // Redrawn on a thread of its own: the backend's worker reports task
    // changes and must never wait for the main thread.
    let (tx, rx) = mpsc::channel();
    *lock(&bg.wake) = Some(tx);
    let app = app.clone();
    let _ = std::thread::Builder::new()
        .name("batonly-tray".into())
        .spawn(move || {
            let mut shown = TrayModel::default();
            while rx.recv().is_ok() {
                std::thread::sleep(SETTLE);
                while rx.try_recv().is_ok() {}
                let Some(bg) = app.try_state::<Background>() else {
                    return;
                };
                let model = bg.model();
                if model != shown {
                    apply(&app, &icons, &model);
                    shown = model;
                }
            }
        });
}

/// Run `build`, turning a panic into an error. On Linux the tray library
/// is loaded when first used and panics when it isn't installed (the
/// panic's own message is still printed, which helps to see why): no tray
/// then, not no app.
fn guarded<T>(build: impl FnOnce() -> tauri::Result<T>) -> Result<T, String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(build)) {
        Ok(Ok(tray)) => Ok(tray),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("the tray library is missing or failed to load".to_owned()),
    }
}

fn build<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Icons> {
    let icons =
        Icons::of(app.default_window_icon().ok_or_else(|| {
            tauri::Error::InvalidIcon(std::io::Error::other("the app has no icon"))
        })?);
    let model = TrayModel::default();
    let tray = TrayIconBuilder::with_id(TRAY_ID)
        .icon(icons.image(false))
        .tooltip(model.tooltip())
        .menu(&build_menu(app, &model)?)
        // macOS: a click opens the menu, as menu bar icons do. Windows: a
        // click opens the window and a right click the menu. Linux only
        // has the menu.
        .show_menu_on_left_click(cfg!(target_os = "macos"))
        .on_menu_event(on_menu);
    #[cfg(not(target_os = "macos"))]
    let tray = tray.on_tray_icon_event(|tray, event| {
        use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            show_main(tray.app_handle());
        }
    });
    tray.build(app)?;
    Ok(icons)
}

/// Open Windows' taskbar settings, off the UI thread (the opener waits a
/// moment to see that it started).
fn open_taskbar_settings<R: Runtime>(app: AppHandle<R>) {
    use tauri_plugin_opener::OpenerExt as _;
    let _ = std::thread::Builder::new()
        .name("batonly-taskbar".into())
        .spawn(move || {
            if let Err(e) = app.opener().open_url(TASKBAR_SETTINGS, None::<&str>) {
                batonly_core::elog!("batonly: the taskbar settings didn't open: {e}");
            }
        });
}

/// Whether closing the window with this action ends the sharer's open
/// invitation: every close does, except the one that keeps the window.
#[must_use]
pub fn withdraws_on_close(action: CloseAction) -> bool {
    !matches!(action, CloseAction::Stay)
}

/// The window's close button was pressed: hide the window, keep it, or let
/// it close (which quits the app), as [`Background::on_close`] decides
/// and [`close_steps`] orders. Nothing here waits: the tray answer is the
/// one last heard, and the disk is written from a thread of its own.
pub fn close_requested<R: Runtime>(window: &tauri::Window<R>, api: &tauri::CloseRequestApi) {
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
    let app = window.app_handle();
    let Some(bg) = app.try_state::<Background>() else {
        crate::sharer_pair::withdraw_on_close(app);
        return;
    };
    let action = bg.on_close();
    // An open invitation does not outlive the window (G9b), unless the
    // window stays where it is (`Stay`).
    if withdraws_on_close(action) {
        crate::sharer_pair::withdraw_on_close(app);
    }
    for step in close_steps(action) {
        match step {
            CloseStep::PreventClose => api.prevent_close(),
            CloseStep::Hide => {
                let _ = window.hide();
            }
            CloseStep::SaveNoticeShown => {
                let saving = app.clone();
                let _ = std::thread::Builder::new()
                    .name("batonly-settings".into())
                    .spawn(move || {
                        if let Some(bg) = saving.try_state::<Background>()
                            && let Err(e) = bg.settings.persist()
                        {
                            // This run remembers; the next shows it again.
                            batonly_core::elog!("batonly: {e}");
                        }
                    });
            }
            // No parent: the window it would hang on is hidden. It is the
            // app's one system dialog while it is up; with another one open
            // it isn't shown (it only informs).
            // Windows: an extra button opens the taskbar settings, where
            // the person can bring the icon out of the overflow. It comes
            // first, as rfd reports only the first button as `true`; Esc
            // and the close box must not open anything.
            CloseStep::Notice => {
                if let Some(hold) = crate::confirm::hold_dialog() {
                    let windows = cfg!(target_os = "windows");
                    let buttons = if windows {
                        MessageDialogButtons::OkCancelCustom(
                            TASKBAR_BUTTON.to_owned(),
                            "OK".to_owned(),
                        )
                    } else {
                        MessageDialogButtons::Ok
                    };
                    let opener = app.clone();
                    app.dialog()
                        .message(crate::confirm::message_text(
                            &close_notice(tray_place(), windows),
                            crate::confirm::MESSAGE_IS_FORMAT,
                        ))
                        .title("Batonly keeps running")
                        .kind(MessageDialogKind::Info)
                        .buttons(buttons)
                        .show(move |first| {
                            drop(hold);
                            if windows && first {
                                open_taskbar_settings(opener);
                            }
                        });
                }
            }
            CloseStep::NoteChecking => {
                bg.check_host();
                let _ = app.emit_to(crate::windows::MAIN, NOTE_EVENT, Note::of("checking"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_window_that_stays_keeps_the_invitation() {
        use super::{CloseAction as A, withdraws_on_close};
        assert!(withdraws_on_close(A::Quit));
        assert!(withdraws_on_close(A::Hide));
        assert!(withdraws_on_close(A::HideAfterNotice));
        assert!(!withdraws_on_close(A::Stay));
    }

    use super::*;
    use crate::notices::tests::task;
    use batonly_client::model::TaskState;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    fn seen(bg: &Background, id: &str, state: TaskState, created: &str, title: &str) {
        let mut t = task(id, Some(state), None);
        t.created_at = created.into();
        t.title = title.into();
        bg.task_seen(&t);
    }

    fn background() -> (tempfile::TempDir, Background) {
        let dir = tempfile::tempdir().unwrap();
        let bg = Background::new(settings::Store::open(dir.path()));
        (dir, bg)
    }

    #[test]
    fn the_badge_counts_answers_and_approvals_and_nothing_else() {
        let (_dir, bg) = background();
        assert_eq!(bg.model(), TrayModel::default());
        assert_eq!(bg.model().count(), None);
        assert_eq!(bg.model().summary(), "Nothing needs you right now");
        assert_eq!(bg.model().tooltip(), "Batonly");

        seen(
            &bg,
            "a",
            TaskState::InputRequired,
            "2026-11-18T10:00:00Z",
            "A",
        );
        seen(&bg, "b", TaskState::Working, "2026-11-18T10:01:00Z", "B");
        seen(&bg, "c", TaskState::Completed, "2026-11-18T10:02:00Z", "C");
        seen(&bg, "d", TaskState::Failed, "2026-11-18T10:03:00Z", "D");
        let m = bg.model();
        assert_eq!((m.answers, m.approvals, m.needs_you()), (1, 0, 1));
        assert_eq!(m.summary(), "1 task needs your answer");
        assert_eq!(m.tooltip(), "Batonly: 1 task needs you");
        assert_eq!(m.count().as_deref(), Some("1"));

        bg.set_approvals(2);
        seen(
            &bg,
            "e",
            TaskState::InputRequired,
            "2026-11-18T10:04:00Z",
            "E",
        );
        let m = bg.model();
        assert_eq!((m.answers, m.approvals, m.needs_you()), (2, 2, 4));
        assert_eq!(
            m.summary(),
            "2 tasks need your answer, 2 tasks wait for your approval"
        );
        assert_eq!(m.tooltip(), "Batonly: 4 tasks need you");

        // Answered: the task works again and no longer counts.
        let mut answered = task("a", Some(TaskState::Working), None);
        answered.version = 2;
        bg.task_seen(&answered);
        bg.set_approvals(0);
        assert_eq!(bg.model().needs_you(), 1);
    }

    #[test]
    fn the_menu_lists_active_tasks_questions_first_then_newest_up_to_five() {
        let (_dir, bg) = background();
        for (i, state) in [
            TaskState::Working,
            TaskState::Submitted,
            TaskState::InputRequired,
            TaskState::Working,
            TaskState::AuthRequired,
            TaskState::Working,
            TaskState::Working,
        ]
        .into_iter()
        .enumerate()
        {
            let created = format!("2026-11-18T10:0{i}:00Z");
            seen(&bg, &format!("t{i}"), state, &created, &format!("Task {i}"));
        }
        // Ended tasks are not listed.
        seen(
            &bg,
            "done",
            TaskState::Completed,
            "2026-11-18T11:00:00Z",
            "x",
        );
        seen(
            &bg,
            "gone",
            TaskState::Canceled,
            "2026-11-18T11:00:00Z",
            "x",
        );

        let m = bg.model();
        let ids: Vec<&str> = m.lines.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["t2", "t6", "t5", "t4", "t3"]);
        assert_eq!(m.more, 2);
        assert_eq!(m.lines[0].1, "Task 2 · Needs your answer");
        assert_eq!(
            m.lines[3].1,
            "Task 4 · Waiting for the other computer to approve"
        );
    }

    #[test]
    fn menu_labels_are_plain_short_and_free_of_mnemonics() {
        assert_eq!(
            menu_label("Q&A\u{202e} for\nSam", DisplayStatus::Working),
            "Q&&A for Sam · Working"
        );
        let long = menu_label(&"x".repeat(200), DisplayStatus::Working);
        assert_eq!(
            long.chars().count(),
            MENU_TITLE_MAX + " · Working".chars().count()
        );
        assert_eq!(
            menu_label("\u{200b}", DisplayStatus::Sending),
            "Untitled task · Sending"
        );
    }

    #[test]
    fn an_older_version_arriving_late_changes_nothing() {
        let (_dir, bg) = background();
        let mut newer = task("a", Some(TaskState::Completed), None);
        newer.version = 5;
        bg.task_seen(&newer);
        let mut older = task("a", Some(TaskState::InputRequired), None);
        older.version = 4;
        bg.task_seen(&older);
        assert_eq!(bg.model().needs_you(), 0);
    }

    #[test]
    fn every_status_is_either_active_or_ended() {
        use DisplayStatus as S;
        let active = [
            S::Sending,
            S::WaitingForB,
            S::Delivered,
            S::QueuedAtB,
            S::WaitingForApproval,
            S::Working,
            S::NeedsAnswer,
        ];
        let ended = [
            S::NotDelivered,
            S::Done,
            S::Failed,
            S::Interrupted,
            S::StoppedAtLimit,
            S::Canceled,
            S::DeclinedByB,
            S::NotAccepted,
        ];
        assert!(active.into_iter().all(is_active));
        assert!(!ended.into_iter().any(is_active));
    }

    #[test]
    fn closing_hides_only_with_the_setting_on_and_a_tray_to_come_back_from() {
        let on = Settings::default();
        assert_eq!(
            close_action(&on, Tray::Ready, false),
            CloseAction::HideAfterNotice
        );
        let noticed = Settings {
            close_notice_shown: true,
            ..on.clone()
        };
        assert_eq!(
            close_action(&noticed, Tray::Ready, false),
            CloseAction::Hide
        );
        // No tray: never hide a window that couldn't be brought back.
        assert_eq!(close_action(&on, Tray::None, false), CloseAction::Quit);
        assert_eq!(close_action(&noticed, Tray::None, false), CloseAction::Quit);
        // Not known yet: neither hide nor quit behind the user's back.
        assert_eq!(close_action(&on, Tray::Checking, false), CloseAction::Stay);
        assert_eq!(
            close_action(&noticed, Tray::Checking, false),
            CloseAction::Stay
        );
        // A tray lost a moment ago: asked for once more before quitting.
        assert_eq!(close_action(&on, Tray::None, true), CloseAction::Stay);
        // With a tray, that makes no difference.
        assert_eq!(close_action(&noticed, Tray::Ready, true), CloseAction::Hide);
        // The setting off: closing quits, whatever the tray.
        let off = Settings {
            keep_running: false,
            ..noticed.clone()
        };
        for tray in [Tray::Ready, Tray::Checking, Tray::None] {
            for recheck in [false, true] {
                assert_eq!(close_action(&off, tray, recheck), CloseAction::Quit);
            }
        }
    }

    #[test]
    fn the_window_is_hidden_before_the_notice_and_stays_while_the_tray_is_checked() {
        use CloseStep as S;
        // Quit: nothing holds the window back.
        assert_eq!(close_steps(CloseAction::Quit), []);
        assert_eq!(close_steps(CloseAction::Hide), [S::PreventClose, S::Hide]);
        let first = close_steps(CloseAction::HideAfterNotice);
        let at = |step| first.iter().position(|s| *s == step).unwrap();
        assert_eq!(at(S::PreventClose), 0);
        assert!(
            at(S::Hide) < at(S::Notice),
            "hidden whatever the dialog does"
        );
        assert!(
            at(S::Hide) < at(S::SaveNoticeShown),
            "nor waits for the disk"
        );
        // Stay: kept open and told why; never hidden, no dialog.
        assert_eq!(
            close_steps(CloseAction::Stay),
            [S::PreventClose, S::NoteChecking]
        );
    }

    #[test]
    fn the_first_close_notice_names_the_place_and_how_to_quit() {
        assert_eq!(
            close_notice("menu bar", false),
            "Batonly keeps running in the menu bar so results and questions reach you. Quit from the menu bar icon.\n\nYou can turn this off in Settings."
        );
        assert!(["menu bar", "notification area", "system tray"].contains(&tray_place()));
        // The window gets the same place as a code, and words it itself.
        let code = tray_place_code();
        assert_eq!(code.replace('_', " "), tray_place());
    }

    #[test]
    fn the_windows_close_notice_says_where_the_icon_may_be_and_never_that_the_app_can_show_it() {
        let notice = close_notice("notification area", true);
        assert!(notice.contains(OVERFLOW_NOTE));
        assert!(notice.contains(TASKBAR_BUTTON));
        assert!(notice.ends_with("You can turn this off in Settings."));
        assert_eq!(TASKBAR_SETTINGS, "ms-settings:taskbar");
        let lower = notice.to_lowercase();
        // Only the person can bring the icon out (#1316).
        for claim in [
            "batonly will show",
            "batonly shows the icon",
            "we'll show",
            "install",
            "service",
        ] {
            assert!(!lower.contains(claim), "{claim}");
        }
        assert!(!close_notice("menu bar", false).contains(OVERFLOW_NOTE));
        // The sharing icon (#1316): said on Windows only, pointing to Settings,
        // Sharing, and never that a missing icon means sharing is off.
        assert!(notice.contains(SHARING_ICON_NOTE));
        assert!(!close_notice("menu bar", false).contains(SHARING_ICON_NOTE));
        let icon = SHARING_ICON_NOTE.to_lowercase();
        assert!(icon.contains("settings, sharing"));
        // The name from the icon's version resource, and its file name in
        // case taskbar settings show that instead (only a real PC can tell).
        assert!(SHARING_ICON_NOTE.contains("\u{201c}Batonly sharing\u{201d}"));
        assert!(icon.contains("may list it as"));
        assert!(icon.contains("batonly-sharing"));
        for word in [
            "off",
            "install",
            "service",
            "connector",
            "no icon",
            "missing",
        ] {
            assert!(!icon.contains(word), "{word}");
        }
    }

    fn line(sharing: Sharing, can_turn_off: bool) -> SharingLine {
        SharingLine {
            sharing,
            can_turn_off,
            can_turn_on: false,
        }
    }

    #[test]
    fn the_tray_says_sharing_only_while_it_is_watched() {
        let (_dir, bg) = background();
        // Read once with nothing keeping it current: not shown.
        bg.set_sharing(Some(line(Sharing::On, true)));
        assert_eq!(bg.model().sharing, None);
        assert_eq!(bg.model().tooltip(), "Batonly");

        bg.watch_sharing(true, None, None);
        assert_eq!(bg.model().sharing, None);
        bg.set_sharing(Some(line(Sharing::On, true)));
        assert_eq!(bg.model().sharing, Some(line(Sharing::On, true)));
        assert_eq!(bg.model().tooltip(), "Batonly\nSharing is on");
        seen(
            &bg,
            "a",
            TaskState::InputRequired,
            "2026-11-18T10:00:00Z",
            "A",
        );
        assert_eq!(
            bg.model().tooltip(),
            "Batonly: 1 task needs you\nSharing is on"
        );
        bg.set_sharing(Some(line(Sharing::CantTell, true)));
        assert_eq!(
            bg.model().tooltip(),
            "Batonly: 1 task needs you\nSharing isn't working"
        );

        // The watcher ended: what it read last is no longer said.
        bg.watch_sharing(false, None, None);
        assert_eq!(bg.model().sharing, None);
        bg.set_sharing(Some(line(Sharing::Off, false)));
        assert_eq!(bg.model().sharing, None);
    }

    #[test]
    fn the_tray_is_woken_only_when_the_sharing_line_changes() {
        let (_dir, bg) = background();
        let (tx, rx) = mpsc::channel();
        *lock(&bg.wake) = Some(tx);
        let wakes = |rx: &mpsc::Receiver<()>| rx.try_iter().count();
        bg.watch_sharing(true, None, None);
        assert_eq!(wakes(&rx), 1);
        // The first read wakes it; the same read again does not.
        bg.set_sharing(Some(line(Sharing::On, true)));
        assert_eq!(wakes(&rx), 1);
        bg.set_sharing(Some(line(Sharing::On, true)));
        assert_eq!(wakes(&rx), 0);
        // A change to "can't tell" does, once.
        bg.set_sharing(Some(line(Sharing::CantTell, true)));
        assert_eq!(wakes(&rx), 1);
        bg.set_sharing(Some(line(Sharing::CantTell, true)));
        assert_eq!(wakes(&rx), 0);
        // So does one that only changes the turn-off item, and nothing.
        bg.set_sharing(Some(line(Sharing::CantTell, false)));
        assert_eq!(wakes(&rx), 1);
        bg.set_sharing(None);
        assert_eq!(wakes(&rx), 1);
        bg.set_sharing(None);
        assert_eq!(wakes(&rx), 0);
        // Not watched: nothing is kept, nothing wakes.
        bg.watch_sharing(false, None, None);
        assert_eq!(wakes(&rx), 1);
        bg.set_sharing(Some(line(Sharing::On, true)));
        assert_eq!(wakes(&rx), 0);
    }

    #[test]
    fn a_read_racing_the_end_of_the_watching_never_puts_a_line_back() {
        let (_dir, bg) = background();
        bg.watch_sharing(true, None, None);
        bg.set_sharing(Some(line(Sharing::CantTell, true)));
        // A read arrives while the watching is on; the watching ends just
        // before the read takes the lock (where a check made outside the
        // lock would already have said "watched").
        bg.set_sharing_after(Some(line(Sharing::On, true)), || {
            bg.watch_sharing(false, None, None);
        });
        assert_eq!(bg.model().sharing, None);
        assert_eq!(bg.model().tooltip(), "Batonly");
    }

    #[test]
    fn the_trays_turn_off_runs_what_the_watcher_gave_it() {
        let (_dir, bg) = background();
        bg.turn_sharing_off();
        let runs = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&runs);
        bg.watch_sharing(
            true,
            Some(Box::new(move || {
                counted.fetch_add(1, Ordering::SeqCst);
            })),
            None,
        );
        bg.turn_sharing_off();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        bg.watch_sharing(false, None, None);
        bg.turn_sharing_off();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    /// The tray's turn-off and turn-on slots, each counting its calls.
    fn counted(bg: &Background) -> (Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let (off, on) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (o, n) = (Arc::clone(&off), Arc::clone(&on));
        bg.watch_sharing(
            true,
            Some(Box::new(move || {
                o.fetch_add(1, Ordering::SeqCst);
            })),
            Some(Box::new(move || {
                n.fetch_add(1, Ordering::SeqCst);
            })),
        );
        (off, on)
    }

    fn on_line() -> SharingLine {
        SharingLine {
            sharing: Sharing::On,
            can_turn_off: true,
            can_turn_on: false,
        }
    }

    /// Condition 2 (C52): `--open=sharing-off` is acted on only while
    /// sharing is on and the tray is up; otherwise it is ignored.
    #[test]
    fn the_icons_sharing_off_acts_only_while_on_and_with_the_tray() {
        // Every line but "on, with something to turn off": ignored.
        let mut not_on = vec![None];
        for sharing in [
            Sharing::Starting,
            Sharing::NotRunning,
            Sharing::Off,
            Sharing::CantTell,
        ] {
            for (off, on) in [(false, false), (true, false), (false, true), (true, true)] {
                not_on.push(Some(SharingLine {
                    sharing,
                    can_turn_off: off,
                    can_turn_on: on,
                }));
            }
        }
        for sharing in [Sharing::On, Sharing::OnNeedsRestart] {
            not_on.push(Some(SharingLine {
                sharing,
                can_turn_off: false,
                can_turn_on: true,
            }));
        }
        for line in not_on {
            let (_dir, bg) = background();
            with_tray(&bg);
            let (off, on) = counted(&bg);
            bg.ask_sharing_off();
            bg.set_sharing(line);
            // And the ask is spent: a later "on" doesn't revive it.
            bg.set_sharing(Some(on_line()));
            assert_eq!(off.load(Ordering::SeqCst), 0, "{line:?}");
            assert_eq!(on.load(Ordering::SeqCst), 0, "{line:?}");
        }

        // No tray: it waits, and is dropped once older than a minute.
        let (_dir, bg) = background();
        let (off, _) = counted(&bg);
        let t = Instant::now();
        bg.ask_sharing_off_at(t);
        bg.settle_off_asked(Some(on_line()), t);
        assert_eq!(off.load(Ordering::SeqCst), 0);
        with_tray(&bg);
        bg.settle_off_asked(
            Some(on_line()),
            t + OFF_ASKED_FOR + Duration::from_millis(1),
        );
        bg.settle_off_asked(Some(on_line()), t);
        assert_eq!(off.load(Ordering::SeqCst), 0);

        // Asked before the tray is up: it waits, and acts once it is.
        let (_dir, bg) = background();
        let (off, _) = counted(&bg);
        bg.ask_sharing_off();
        bg.set_sharing(Some(on_line()));
        assert_eq!(off.load(Ordering::SeqCst), 0);
        with_tray(&bg);
        bg.set_sharing(Some(on_line()));
        assert_eq!(off.load(Ordering::SeqCst), 1);

        // The watcher ends with the ask pending: it goes with it.
        let (_dir, bg) = background();
        let (off, _) = counted(&bg);
        bg.ask_sharing_off();
        bg.watch_sharing(false, None, None);
        let (off_again, _) = counted(&bg);
        with_tray(&bg);
        bg.set_sharing(Some(on_line()));
        assert_eq!(
            off.load(Ordering::SeqCst) + off_again.load(Ordering::SeqCst),
            0
        );

        // Not watched (no tray line at all): nothing runs.
        let (_dir, bg) = background();
        with_tray(&bg);
        bg.ask_sharing_off();
        bg.set_sharing(Some(on_line()));
        assert!(lock(&bg.sharing_off).is_none());

        // On, with the tray: once, and only once.
        for sharing in [Sharing::On, Sharing::OnNeedsRestart] {
            let (_dir, bg) = background();
            with_tray(&bg);
            let (off, on) = counted(&bg);
            bg.ask_sharing_off();
            bg.set_sharing(Some(SharingLine {
                sharing,
                ..on_line()
            }));
            bg.set_sharing(Some(on_line()));
            assert_eq!(off.load(Ordering::SeqCst), 1, "{sharing:?}");
            assert_eq!(on.load(Ordering::SeqCst), 0);
        }
        // Asked when the line is already read: at once.
        let (_dir, bg) = background();
        with_tray(&bg);
        let (off, _) = counted(&bg);
        bg.set_sharing(Some(on_line()));
        bg.ask_sharing_off();
        assert_eq!(off.load(Ordering::SeqCst), 1);
    }

    /// Condition 3 (C52): the icon's ask runs exactly the tray menu's
    /// "Turn sharing off": the same slot, which `connector_service::watch`
    /// fills with `turn_off_from_tray` and nothing else.
    #[test]
    fn the_icons_sharing_off_runs_the_tray_menus_own_turn_off() {
        let (_dir, bg) = background();
        with_tray(&bg);
        let (off, on) = counted(&bg);
        bg.set_sharing(Some(on_line()));
        assert_eq!(
            menu_action(MENU_SHARING_OFF),
            Some(MenuAction::TurnSharingOff)
        );
        bg.turn_sharing_off(); // What on_menu does for that item.
        assert_eq!(off.load(Ordering::SeqCst), 1);
        bg.ask_sharing_off();
        assert_eq!(off.load(Ordering::SeqCst), 2);
        assert_eq!(on.load(Ordering::SeqCst), 0);
        let src = include_str!("connector_service.rs");
        let fills = src
            .split("bg.watch_sharing(\n            true,")
            .nth(1)
            .and_then(|s| s.split(");").next())
            .unwrap_or_default();
        let off_slot = fills.split("Some(Box::new(").nth(1).unwrap_or_default();
        assert!(off_slot.contains("turn_off_from_tray("), "{fills}");
        assert!(!off_slot.contains("turn_on"), "{fills}");
    }

    /// Condition 4 (C52): nothing but the tray menu's own "Turn sharing
    /// on" item runs the turn-on, and that only asks its question first.
    /// No line, no ask from the icon, no other menu id reaches it.
    #[test]
    fn only_the_tray_menus_turn_on_item_turns_sharing_on() {
        let lines = [
            Sharing::On,
            Sharing::Starting,
            Sharing::OnNeedsRestart,
            Sharing::NotRunning,
            Sharing::Off,
            Sharing::CantTell,
        ]
        .into_iter()
        .flat_map(|sharing| {
            [(false, false), (true, false), (false, true), (true, true)]
                .into_iter()
                .map(move |(off, on)| {
                    Some(SharingLine {
                        sharing,
                        can_turn_off: off,
                        can_turn_on: on,
                    })
                })
        })
        .chain([None]);
        let (_dir, bg) = background();
        with_tray(&bg);
        let (_, on) = counted(&bg);
        for line in lines {
            bg.ask_sharing_off();
            bg.set_sharing(line);
            bg.ask_sharing_off();
        }
        assert_eq!(on.load(Ordering::SeqCst), 0);
        for id in [
            "open",
            "quit",
            "approvals",
            "sharing_off",
            "see_why",
            "task:x",
            "sharing",
            "",
        ] {
            assert_ne!(menu_action(id), Some(MenuAction::TurnSharingOn), "{id}");
        }
        assert_eq!(
            menu_action(MENU_SHARING_ON),
            Some(MenuAction::TurnSharingOn)
        );
    }

    #[test]
    fn every_sharing_line_is_plain_and_asks_before_turning_off() {
        for s in [
            Sharing::On,
            Sharing::Starting,
            Sharing::OnNeedsRestart,
            Sharing::NotRunning,
            Sharing::Off,
            Sharing::CantTell,
        ] {
            let w = s.line().to_lowercase();
            assert!(w.contains("sharing"), "{w}");
            assert!(!w.contains("install") && !w.contains("service"), "{w}");
            assert!(!w.contains('&'), "{w}");
        }
    }

    #[test]
    fn menu_lines_open_what_they_name() {
        assert_eq!(menu_action("open"), Some(MenuAction::Open));
        assert_eq!(menu_action("quit"), Some(MenuAction::Quit));
        assert_eq!(
            menu_action("approvals"),
            Some(MenuAction::OpenTarget(Target::Approvals))
        );
        assert_eq!(
            menu_action("task:local-0001"),
            Some(MenuAction::OpenTarget(Target::Task {
                local_id: "local-0001".into()
            }))
        );
        assert_eq!(menu_action("sharing_off"), Some(MenuAction::TurnSharingOff));
        // The summary, sharing and "more" lines, and anything else, do nothing.
        for id in ["summary", "sharing", "more", "", "tasks"] {
            assert_eq!(menu_action(id), None, "{id}");
        }
    }

    #[test]
    fn the_badge_dot_sits_in_the_top_right_corner_and_leaves_the_rest() {
        let (w, h) = (32u32, 32u32);
        let plain = vec![0x10u8; 32 * 32 * 4];
        let dotted = badged(&plain, w, h);
        assert_eq!(dotted.len(), plain.len());
        let px = |x: usize, y: usize| &dotted[(y * 32 + x) * 4..][..4];
        assert_eq!(px(26, 5), [0xef, 0x44, 0x44, 0xff], "the dot's centre");
        assert_eq!(px(16, 16), [0x10; 4], "the middle");
        assert_eq!(px(2, 2), [0x10; 4], "the top left");
        assert_eq!(px(28, 28), [0x10; 4], "the bottom right");
        let changed = dotted
            .as_chunks::<4>()
            .0
            .iter()
            .zip(plain.as_chunks::<4>().0)
            .filter(|(a, b)| a != b)
            .count();
        assert!((40..160).contains(&changed), "{changed} pixels");
        // Bytes that aren't the stated picture are left alone.
        assert_eq!(badged(&plain[..10], w, h), &plain[..10]);
        assert_eq!(badged(&[], 0, 0), Vec::<u8>::new());
    }

    #[test]
    fn the_tray_keeps_the_icon_plain_and_with_its_dot() {
        let rgba = vec![0x10u8; 32 * 32 * 4];
        let icons = Icons::of(&Image::new(&rgba, 32, 32));
        let centre = (5 * 32 + 26) * 4;
        let plain = icons.image(false);
        assert_eq!((plain.width(), plain.height()), (32, 32));
        assert_eq!(plain.rgba(), rgba);
        let dotted = icons.image(true);
        assert_eq!((dotted.width(), dotted.height()), (32, 32));
        assert_eq!(dotted.rgba()[centre..centre + 4], [0xef, 0x44, 0x44, 0xff]);
        assert_eq!(dotted.rgba()[..4], [0x10; 4]);
    }

    #[test]
    fn a_target_waits_for_the_window_and_is_taken_once() {
        let (_dir, bg) = background();
        let app = tauri::test::mock_app();
        app.manage(bg);
        let target = Target::Task {
            local_id: "local-0001".into(),
        };
        open(app.handle(), target.clone());
        // A newer click replaces an older one the window hasn't taken yet.
        open(app.handle(), Target::Approvals);
        let bg = app.state::<Background>();
        assert_eq!(bg.take_target(), Some(Target::Approvals));
        assert_eq!(bg.take_target(), None);
        open(app.handle(), target.clone());
        assert_eq!(bg.take_target(), Some(target));
    }

    #[test]
    fn sharing_settings_waits_while_a_system_question_is_open_and_nothing_else_does() {
        // #1316: the sharing icon's page, asked while the app starts or runs.
        let (_dir, bg) = background();
        let app = tauri::test::mock_app();
        app.manage(bg);
        let bg = app.state::<Background>();
        open(app.handle(), Target::SharingSettings);
        // A question is open: it stays, however often the window asks.
        for _ in 0..3 {
            assert_eq!(bg.take_target_unless_asking(true), Taken::HeldBack);
        }
        // Closed: handed out once.
        assert_eq!(
            bg.take_target_unless_asking(false),
            Taken::Target(Some(Target::SharingSettings))
        );
        assert_eq!(bg.take_target_unless_asking(false), Taken::Target(None));
        // Other targets are not held back by a question (as before).
        open(app.handle(), Target::Approvals);
        assert_eq!(
            bg.take_target_unless_asking(true),
            Taken::Target(Some(Target::Approvals))
        );
        // A newer target replaces the page not yet taken.
        open(app.handle(), Target::SharingSettings);
        open(app.handle(), Target::Inbox);
        assert_eq!(
            bg.take_target_unless_asking(true),
            Taken::Target(Some(Target::Inbox))
        );
        // Dropping the page after the watcher's bound forgets only the page,
        // and only once its newest request is that old (#1346).
        open(app.handle(), Target::SharingSettings);
        let now = Instant::now();
        assert!(!bg.drop_sharing_settings(QUESTION_LOOK_FOR, now));
        assert!(bg.sharing_asked_within(QUESTION_LOOK_FOR, now));
        assert!(!bg.sharing_asked_within(QUESTION_LOOK_FOR, now + QUESTION_LOOK_FOR));
        assert!(bg.drop_sharing_settings(QUESTION_LOOK_FOR, now + QUESTION_LOOK_FOR));
        assert_eq!(bg.take_target_unless_asking(false), Taken::Target(None));
        // A newer request restarts the count.
        open(app.handle(), Target::SharingSettings);
        let later = Instant::now();
        assert!(!bg.drop_sharing_settings(QUESTION_LOOK_FOR, later + QUESTION_LOOK_FOR / 2));
        assert!(bg.drop_sharing_settings(QUESTION_LOOK_FOR, later + QUESTION_LOOK_FOR));
        open(app.handle(), Target::Approvals);
        bg.drop_sharing_settings(Duration::ZERO, Instant::now());
        assert_eq!(
            bg.take_target_unless_asking(false),
            Taken::Target(Some(Target::Approvals))
        );
    }

    #[test]
    fn the_sharing_settings_target_reaches_the_window_by_its_name() {
        assert_eq!(
            serde_json::to_value(Target::SharingSettings).unwrap(),
            serde_json::json!({"kind": "sharing_settings"})
        );
    }

    #[test]
    fn a_tray_is_ready_when_built_and_on_linux_only_with_a_host() {
        // macOS, Windows: the icon is enough, whatever the unused field says.
        for host in [Host::Checking, Host::Present, Host::Absent] {
            assert_eq!(tray_state(true, false, host), Tray::Ready);
            // Never without an icon.
            assert_eq!(tray_state(false, false, host), Tray::None);
            assert_eq!(tray_state(false, true, host), Tray::None);
        }
        // Linux: also a host that shows it.
        assert_eq!(tray_state(true, true, Host::Present), Tray::Ready);
        assert_eq!(tray_state(true, true, Host::Absent), Tray::None);
        assert_eq!(tray_state(true, true, Host::Checking), Tray::Checking);
    }

    /// A background whose tray icon exists and whose desktop shows it.
    fn with_tray(bg: &Background) {
        bg.tray_built.store(true, Ordering::Release);
        bg.set_host(Host::Present);
    }

    #[test]
    fn the_close_button_quits_without_a_tray_and_hides_with_one() {
        let (dir, bg) = background();
        // No tray icon was built: the window closes and nothing is saved.
        assert_eq!(bg.tray(), Tray::None);
        let view = bg.view();
        assert!(view.keep_running && !view.available);
        assert_eq!(bg.on_close(), CloseAction::Quit);
        assert!(!bg.settings.get().close_notice_shown);

        // With a tray (and, on Linux, a host): the first close explains
        // itself once, later ones just hide.
        with_tray(&bg);
        assert!(bg.tray() == Tray::Ready && bg.view().available);
        assert_eq!(bg.on_close(), CloseAction::HideAfterNotice);
        assert_eq!(bg.on_close(), CloseAction::Hide);
        // Deciding never touched the disk (it runs on the UI thread) ...
        assert!(!dir.path().join(settings::FILE).exists());
        // ... the save is a step of its own, and the next run reads it.
        bg.settings.persist().unwrap();
        let next_run = Background::new(settings::Store::open(dir.path()));
        with_tray(&next_run);
        assert_eq!(next_run.on_close(), CloseAction::Hide);

        // Turned off: closing quits again.
        bg.settings.change(|s| s.keep_running = false);
        assert_eq!(bg.on_close(), CloseAction::Quit);
    }

    #[test]
    fn a_notice_that_cannot_be_saved_still_hides_the_window() {
        let dir = tempfile::tempdir().unwrap();
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, b"x").unwrap();
        let bg = Background::new(settings::Store::open(&blocked));
        with_tray(&bg);
        assert_eq!(bg.on_close(), CloseAction::HideAfterNotice);
        assert!(bg.settings.persist().is_err());
        // This run remembers it was shown.
        assert_eq!(bg.on_close(), CloseAction::Hide);
    }

    #[test]
    fn while_the_tray_is_being_checked_the_window_stays() {
        // Linux, just started: an icon, and nothing heard of a host yet.
        let on = Settings::default();
        let checking = tray_state(true, true, Host::Checking);
        assert_eq!(close_action(&on, checking, false), CloseAction::Stay);
        // Two answers of no later: closing quits, as without a tray.
        let none = tray_state(true, true, Host::Absent);
        assert_eq!(close_action(&on, none, false), CloseAction::Quit);
        // What the app keeps is what it reads back.
        let (_dir, bg) = background();
        for host in [Host::Checking, Host::Present, Host::Absent] {
            bg.set_host(host);
            assert_eq!(bg.host.load(Ordering::Acquire), host_code(host));
        }
    }

    #[test]
    fn a_check_that_never_ends_means_no_tray_not_a_window_held_open_for_good() {
        // Within the time the watcher needs: still being checked.
        assert_eq!(settled(Tray::Checking, Duration::ZERO), Tray::Checking);
        let longest = 2 * tray_host::LIMIT + tray_host::RECHECK;
        assert_eq!(settled(Tray::Checking, longest), Tray::Checking);
        // Past it, the watcher isn't running: closing quits.
        assert_eq!(settled(Tray::Checking, CHECKING_MAX), Tray::None);
        assert_eq!(
            close_action(
                &Settings::default(),
                settled(Tray::Checking, CHECKING_MAX),
                false
            ),
            CloseAction::Quit
        );
        // Settled answers don't age.
        let ages = Duration::from_hours(1);
        assert_eq!(settled(Tray::Ready, ages), Tray::Ready);
        assert_eq!(settled(Tray::None, ages), Tray::None);

        // The app's own clock: it starts when the check starts, and again
        // when the setting is turned on.
        let (_dir, bg) = background();
        *lock(&bg.checking_since) = Instant::now()
            .checked_sub(CHECKING_MAX)
            .expect("the machine has been up that long");
        assert!(lock(&bg.checking_since).elapsed() >= CHECKING_MAX);
        bg.begin_check();
        assert!(lock(&bg.checking_since).elapsed() < CHECKING_MAX);
        assert_eq!(bg.host(), Host::Checking);
        // A settled answer and back to checking restarts it too.
        *lock(&bg.checking_since) = Instant::now().checked_sub(CHECKING_MAX).unwrap();
        bg.set_host(Host::Present);
        bg.set_host(Host::Checking);
        assert!(lock(&bg.checking_since).elapsed() < CHECKING_MAX);
        // Checking again and again (the setting is off) doesn't.
        *lock(&bg.checking_since) = Instant::now().checked_sub(CHECKING_MAX).unwrap();
        bg.set_host(Host::Checking);
        assert!(lock(&bg.checking_since).elapsed() >= CHECKING_MAX);
    }

    #[test]
    fn a_watcher_turn_that_panics_means_no_tray_and_the_next_turn_still_runs() {
        let (_dir, bg) = background();
        bg.set_host(Host::Present);
        // Whatever goes wrong inside a turn: not "checking" for good.
        let turn: Option<Duration> = bg.guarded_turn(|| panic!("the probe blew up"));
        assert_eq!(turn, None);
        assert_eq!(bg.host(), Host::Absent);
        // The watcher carries on: a later turn that works is believed.
        let next = bg.guarded_turn(|| {
            bg.set_host(Host::Present);
            tray_host::REFRESH
        });
        assert_eq!(next, Some(tray_host::REFRESH));
        assert_eq!(bg.host(), Host::Present);
    }

    #[test]
    fn a_tray_lost_a_moment_ago_holds_one_close_back_for_a_recheck() {
        let (_dir, bg) = background();
        with_tray(&bg);
        bg.settings.change(|s| s.close_notice_shown = true);
        assert_eq!(bg.on_close(), CloseAction::Hide);
        // The panel restarts: the watcher confirms the loss.
        bg.set_host(Host::Absent);
        bg.after_loss.store(true, Ordering::Release);
        if cfg!(target_os = "linux") {
            // The first close asks again instead of quitting ...
            assert_eq!(bg.on_close(), CloseAction::Stay);
            // ... and if the tray is still gone, the next one quits.
            assert_eq!(bg.on_close(), CloseAction::Quit);
            // It came back meanwhile: hidden as usual, nothing pending.
            bg.after_loss.store(true, Ordering::Release);
            bg.set_host(Host::Present);
            assert!(!bg.after_loss.load(Ordering::Acquire));
            assert_eq!(bg.on_close(), CloseAction::Hide);
        } else {
            // No host is needed here: the icon is enough.
            assert_eq!(bg.on_close(), CloseAction::Hide);
        }
    }

    #[test]
    fn the_settings_view_says_ready_checking_or_none() {
        let (_dir, bg) = background();
        assert_eq!((bg.view().tray, bg.view().available), ("none", false));
        bg.tray_built.store(true, Ordering::Release);
        bg.set_host(Host::Present);
        assert_eq!((bg.view().tray, bg.view().available), ("ready", true));
        if cfg!(target_os = "linux") {
            bg.begin_check();
            assert_eq!((bg.view().tray, bg.view().available), ("checking", true));
            bg.set_host(Host::Absent);
            assert_eq!((bg.view().tray, bg.view().available), ("none", false));
        }
    }

    fn seen_host(host: Host, lost: bool) -> Observed {
        Observed {
            host,
            lost,
            next: tray_host::REFRESH,
        }
    }

    #[test]
    fn a_lost_tray_brings_a_hidden_window_back_and_says_so_once_confirmed() {
        // Gone for good while hidden: shown again, with the reason.
        assert_eq!(
            host_effects(seen_host(Host::Absent, true), Tray::Checking, true, false),
            (true, Some("lost"))
        );
        // The window was on screen all along: nothing "came back".
        assert_eq!(
            host_effects(seen_host(Host::Absent, true), Tray::Checking, false, false),
            (false, Some("gone"))
        );
        // One failed check: nothing moves, nothing is said.
        assert_eq!(
            host_effects(seen_host(Host::Checking, false), Tray::Ready, true, false),
            (false, None)
        );
        // There (again) after a check or a loss: the earlier note is taken back.
        assert_eq!(
            host_effects(
                seen_host(Host::Present, false),
                Tray::Checking,
                false,
                false
            ),
            (false, Some("ready"))
        );
        assert_eq!(
            host_effects(seen_host(Host::Present, false), Tray::None, false, true),
            (false, Some("ready"))
        );
        // Still there: nothing to say every 30 seconds.
        assert_eq!(
            host_effects(seen_host(Host::Present, false), Tray::Ready, true, false),
            (false, None)
        );
    }

    #[test]
    fn the_answer_to_a_check_is_said_also_when_it_is_no_tray() {
        // The first answers settle on none: whoever was told "checking"
        // (a held-back close, the settings window) hears how it ended.
        assert_eq!(
            host_effects(seen_host(Host::Absent, false), Tray::Checking, false, false),
            (false, Some("none"))
        );
        // A close asked once more after a loss, and the tray is still gone.
        assert_eq!(
            host_effects(seen_host(Host::Absent, false), Tray::None, false, true),
            (false, Some("none"))
        );
        // Nobody asked and nothing changed: not said every 30 seconds.
        assert_eq!(
            host_effects(seen_host(Host::Absent, false), Tray::None, false, false),
            (false, None)
        );
        assert_eq!(
            host_effects(seen_host(Host::Absent, false), Tray::None, true, false),
            (false, None)
        );
    }

    #[test]
    fn a_failed_check_then_a_real_loss_through_the_whole_chain() {
        // The watcher's turns, without the bus: answers in, effects out.
        let (_dir, bg) = background();
        bg.tray_built.store(true, Ordering::Release);
        let mut watch = tray_host::HostWatch::default();
        let t0 = Instant::now();
        let mut step = |present: bool, secs: u64, hidden: bool, asked: bool| {
            let was = settled(tray_state(true, true, bg.host()), Duration::ZERO);
            let seen = watch.observe(present, t0 + Duration::from_secs(secs));
            bg.set_host(seen.host);
            (host_effects(seen, was, hidden, asked), seen.next)
        };
        let (refresh, recheck) = (tray_host::REFRESH, tray_host::RECHECK);
        assert_eq!(
            step(true, 0, false, false),
            ((false, Some("ready")), refresh)
        );
        // Hidden in the tray; one probe fails (a slow bus): asked again
        // in seconds, the window stays hidden.
        assert_eq!(step(false, 30, true, false), ((false, None), recheck));
        assert_eq!(
            step(true, 33, true, false),
            ((false, Some("ready")), refresh)
        );
        // The panel really goes. A close meanwhile wakes the watcher too
        // soon to count; only the no three seconds on brings the window
        // back.
        assert_eq!(step(false, 63, true, false), ((false, None), recheck));
        assert_eq!(
            step(false, 64, true, true),
            ((false, None), Duration::from_secs(2))
        );
        assert_eq!(
            step(false, 66, true, false),
            ((true, Some("lost")), tray_host::AFTER_LOSS)
        );
        // Asked for often now: the panel is back five seconds later.
        assert_eq!(
            step(false, 71, false, false),
            ((false, None), tray_host::AFTER_LOSS)
        );
        assert_eq!(
            step(true, 76, false, false),
            ((false, Some("ready")), refresh)
        );
    }

    #[test]
    fn changes_that_come_together_are_one_batch() {
        use batonly_client::model::TaskState;
        let change = |id: &str| -> Change {
            (
                Some(task(id, Some(TaskState::Working), None)),
                task(id, Some(TaskState::Canceled), Some("grant_revoked")),
            )
        };
        let (tx, rx) = mpsc::channel();
        for id in ["b", "c"] {
            tx.send(change(id)).unwrap();
        }
        let idle = Duration::from_millis(50);
        let together = batch(&rx, change("a"), idle, Duration::from_secs(5));
        let ids: Vec<&str> = together.iter().map(|(_, t)| t.local_id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "c"]);
        // A stream that never pauses is still cut at the limit.
        let feeder = std::thread::spawn(move || {
            for _ in 0..200 {
                if tx.send(change("x")).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let began = Instant::now();
        let cut = batch(&rx, change("first"), idle, Duration::from_millis(150));
        assert!(
            began.elapsed() < Duration::from_millis(900),
            "{:?}",
            began.elapsed()
        );
        assert!(cut.len() > 1 && cut.len() < 200, "{}", cut.len());
        drop(rx);
        feeder.join().unwrap();
    }

    #[test]
    fn the_sink_queues_only_changes_that_may_notify_and_the_devices_are_read_once() {
        use batonly_client::model::{PeerStatus, TaskState};
        let (_dir, bg) = background();
        let (tx, rx) = mpsc::channel();
        *lock(&bg.changes) = Some(tx);
        let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = std::sync::Arc::clone(&reads);
        bg.set_peers(move || {
            counted.fetch_add(1, Ordering::Relaxed);
            vec![PeerView {
                device_id: "peer".into(),
                name: None,
                relay_host: "relay.example".into(),
                paired_at: "2026-11-18T10:00:00Z".into(),
                safety_code: String::new(),
                status: PeerStatus::UnpairedByPeer,
                replaces: None,
                code_version: 0,
                verified_at: String::new(),
                key_invalid: false,
                joined_by_link: false,
                safety_code_verified: false,
                own_device: false,
                own_device_held: false,
                own_device_blocked: None,
                own_device_cleared_by: None,
                own_device_since: None,
            }]
        });

        let working = task("m-0", Some(TaskState::Working), None);
        // Progress, and a usage record on a finished task: not queued.
        bg.task_changed(None, &working);
        let done = task("m-0", Some(TaskState::Completed), None);
        bg.task_changed(Some(&done), &done);
        // B unpairs: every open task of that device ends (the tasks' key
        // is `peer/agent`).
        for i in 1..=4 {
            let id = format!("m-{i}");
            let before = task(&id, Some(TaskState::Working), None);
            let ended = task(&id, Some(TaskState::Canceled), Some("peer_unpaired"));
            bg.task_changed(Some(&before), &ended);
        }
        let queued: Vec<Change> = rx.try_iter().collect();
        assert_eq!(queued.len(), 4);

        let notices = bg.notices_for(&queued);
        assert_eq!(reads.load(Ordering::Relaxed), 1, "once for the batch");
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_eq!(notices[0].title, "This computer was unpaired");
        assert_eq!(
            notices[0].body,
            "Device “Sam” unpaired this computer. 4 tasks ended."
        );
        assert_eq!(notices[0].target, Target::Inbox);

        // A unpaired the device itself: the same changes, no notification.
        bg.set_peers(Vec::new);
        assert_eq!(bg.notices_for(&queued).len(), 0);
        // And a batch with no unpairing in it never reads the devices.
        bg.set_peers(|| panic!("not needed"));
        let finished = [(Some(working), done)];
        assert_eq!(bg.notices_for(&finished).len(), 1);
    }

    #[test]
    fn a_panic_while_building_the_tray_means_no_tray_not_no_app() {
        let e = guarded(|| -> tauri::Result<()> { panic!("libayatana-appindicator3 not found") })
            .unwrap_err();
        assert!(e.contains("missing or failed to load"), "{e}");
        let e = guarded(|| -> tauri::Result<()> {
            Err(tauri::Error::InvalidIcon(std::io::Error::other("no icon")))
        })
        .unwrap_err();
        assert!(e.contains("no icon"), "{e}");
        assert_eq!(guarded(|| Ok(7)), Ok(7));
    }

    /// A click as the notification plugin reports it, carrying `extra`.
    fn click(extra: &serde_json::Value) -> ActionPerformed {
        serde_json::from_value(serde_json::json!({
            "actionId": "tap",
            "inputValue": null,
            "notification": { "id": 7, "title": "x", "body": "y", "extra": extra },
        }))
        .unwrap()
    }

    #[test]
    fn a_clicked_notification_opens_its_target_and_junk_opens_nothing() {
        let (_dir, bg) = background();
        let app = tauri::test::mock_app();
        app.manage(bg);
        let bg = app.state::<Background>();

        // As `notify` attaches it.
        let target = Target::Task {
            local_id: "local-0001".into(),
        };
        let extra = serde_json::json!({ notices::TARGET_KEY: target });
        let performed = click(&extra);
        assert!(performed.notification().is_some(), "the payload is read");
        clicked(app.handle(), &performed);
        assert_eq!(bg.take_target(), Some(target));

        let approvals = serde_json::json!({ notices::TARGET_KEY: {"kind": "approvals"} });
        clicked(app.handle(), &click(&approvals));
        assert_eq!(bg.take_target(), Some(Target::Approvals));

        // Someone else's payload, or none: the window comes up, no target.
        for junk in [
            serde_json::json!({ notices::TARGET_KEY: {"kind": "task", "local_id": "../x"} }),
            serde_json::json!({ "other": 1 }),
            serde_json::json!({}),
        ] {
            clicked(app.handle(), &click(&junk));
            assert_eq!(bg.take_target(), None);
        }
        let unreadable: ActionPerformed = serde_json::from_value(serde_json::json!({
            "actionId": "tap",
            "notification": { "id": "not a number" },
        }))
        .unwrap();
        clicked(app.handle(), &unreadable);
        assert_eq!(bg.take_target(), None);
    }
}
