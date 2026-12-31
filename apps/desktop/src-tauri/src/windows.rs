//! The app's three windows, each with only the commands it needs (N10,
//! docs/dev/phase2d-note-part2.md § 2.2; C47, #1448).
//!
//! - `main` shows friends' cards and text. It reads, opens the decision
//!   box, and narrows; it never widens what friends get.
//! - `sharing` ("What should your agent offer?", Settings, the key boxes)
//!   never shows a friend's text, and is the only window that may widen.
//! - `decide` shows one card and may decide only that card.
//!
//! Three things hold this, so that one mistake does not open it:
//! 1. **The capability files** (`capabilities/<label>.json`). `build.rs`
//!    declares the app manifest (`app_commands.rs`), so Tauri refuses any
//!    app command a window's file does not grant (finding F1).
//! 2. **The label check.** Each command in [`WINDOW_ONLY`] calls
//!    [`require`] with the window it belongs to, and refuses any other.
//! 3. **Only Rust makes windows.** No window has a window or webview API.
//!    [`open`] builds `sharing` and `decide`; [`main_window`] builds
//!    `main`. Each refuses every new window a page asks for (`window.open`,
//!    a link with a target), and the navigation guard (`navigation.rs`)
//!    keeps each on the app's own pages.
//!
//! **Events go to one window** (finding F5). The app sends each event to
//! `main` only ([`MAIN`] in `emit_to`); none is broadcast. That alone is
//! not enough: in Tauri 2.12 a page listener registered with the default
//! target ("any") receives an event sent to another window's label too
//! (`match_any_or_filter` in tauri's `event/listener.rs`). What keeps a
//! friend's text out of `sharing` is that it may not listen at all: only
//! `main.json` grants `core:event:allow-listen`. A window that needs to
//! hear of a change asks Rust with a command of its own instead, and a
//! test fails if `sharing` or `decide` is granted listen.
//!
//! **Storage.** `sharing` and `decide` each get a web store of their own
//! that is not kept on disk ([`open`]), so a page in `main` cannot leave
//! web storage, `IndexedDB` or a `BroadcastChannel` message there.

use tauri::webview::NewWindowResponse;
use tauri::{Manager, Runtime, Webview, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::billing::IpcError;

/// The main window's label (`tauri.conf.json`). Every event goes here.
pub const MAIN: &str = "main";

/// One of the app's windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Window {
    /// The owner's cards and notices; shows friends' text.
    Main,
    /// What friends get; never shows a friend's text.
    Sharing,
    /// The decision box for one card.
    Decide,
}

impl Window {
    /// Every window, in the order of N10's table.
    #[cfg_attr(not(test), allow(dead_code, reason = "the tests read it"))]
    pub const ALL: [Self; 3] = [Self::Sharing, Self::Main, Self::Decide];

    /// The window's label: also its capability file's name and identifier.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Main => MAIN,
            Self::Sharing => "sharing",
            Self::Decide => "decide",
        }
    }

    /// The page the window loads (a Vite entry beside `index.html`).
    const fn page(self) -> &'static str {
        match self {
            Self::Main => "index.html",
            Self::Sharing => "sharing.html",
            Self::Decide => "decide.html",
        }
    }
}

/// The commands only one window may call. Each is granted in that window's
/// capability file and in no other, and checks the caller with [`require`]
/// before it does anything. The widening operations of N10 § 2.3 join this
/// list in the pull request that builds each (`sharing`: C12, C15, C16,
/// C19, C23, C25, C27, C44, C63, C69; `decide`: C47 part B). A system
/// question is taken away from a widening operation only once its command
/// is here. An operation that only narrows (stopping sharing, from any
/// window or the tray) needs no window check and no question (N10 § 2.3).
#[cfg_attr(not(test), allow(dead_code, reason = "the tests read it"))]
pub const WINDOW_ONLY: &[(&str, Window)] = &[
    // The decision box (C47 part B, `card_box.rs`).
    ("decide_card", Window::Decide),
    ("decide_open_card", Window::Decide),
    ("decide_close", Window::Decide),
    // The `sharing` window (C47 part C, `sharing_window.rs`): the AI key
    // (C16 part 2), saved with no question, the box's form, its two
    // OpenRouter links, and the end of that step.
    ("share_key_save", Window::Sharing),
    ("sharing_key_done", Window::Sharing),
    // What `main` asked it to show (the key box's form, the six-word
    // switch, or the offer screen) and the key box's two OpenRouter links
    // (C16 part 2).
    ("sharing_view", Window::Sharing),
    ("sharing_open_page", Window::Sharing),
    // The six-word switch (C15, `six_words.rs`): turning it off widens, so
    // only here.
    ("sharing_six_words", Window::Sharing),
    ("sharing_six_words_set", Window::Sharing),
    // Why sharing did not start (C106, `start_error.rs`): the same read-only
    // code as `main`'s, for the screens that wait for the start (a denied
    // keychain prompt, #1853).
    ("sharing_start_error", Window::Sharing),
    // The first turn-on (C44 part 3b, `turn_on.rs`): the only place that
    // sets sharing up or installs it, behind its one question.
    ("sharing_turn_on", Window::Sharing),
    // Which program that first turn-on would set up, and the other one
    // found (C44 part 2b): a read for its line on "Share your agent".
    ("sharing_programs", Window::Sharing),
    // "What should your agent offer?" (C44, `offer.rs`): the screen, its
    // switches and the name, with no question here and only here (N10
    // § 2.3).
    ("offer_view", Window::Sharing),
    ("offer_switch", Window::Sharing),
    ("offer_name_set", Window::Sharing),
    ("offer_card_sentence", Window::Sharing),
    // "Copy invite link" (C44 part 2, `offer/invite.rs`): what the press
    // needs to know, the link made and taken once (the press is the yes,
    // N10 § 2.3), and "See why", which brings `main` to the front.
    ("offer_invite_facts", Window::Sharing),
    ("offer_invite_copy", Window::Sharing),
    ("offer_invite_stop", Window::Sharing),
    ("sharing_see_why", Window::Sharing),
    // "Show these settings" (item 895): opens `main` on "Is everything
    // ready?", which offers the removal behind its own question.
    ("sharing_show_check", Window::Sharing),
    // Legacy box setup record: "Continue" opens `main` on the box setup
    // screen, which finishes it; changes nothing.
    ("sharing_show_box_setup", Window::Sharing),
    // Web search (C63, `web_search.rs`): adding the search key and taking
    // it out ask no question here, and only here (N10 § 2.3).
    ("web_search_state", Window::Sharing),
    ("web_search_add", Window::Sharing),
    ("web_search_remove", Window::Sharing),
    ("web_search_open_page", Window::Sharing),
];

/// The window `command` is limited to, if it is in [`WINDOW_ONLY`].
#[cfg_attr(not(test), allow(dead_code, reason = "the tests read it"))]
#[must_use]
pub fn only_window(command: &str) -> Option<Window> {
    WINDOW_ONLY
        .iter()
        .find(|(c, _)| *c == command)
        .map(|(_, w)| *w)
}

/// Commands both `main` and `sharing` may call (and `decide` may not). The
/// clipboard write belongs here: both windows have copy controls, it takes
/// text only from the app's own windows and changes nothing else, and the
/// decision box has no copy control.
pub const MAIN_AND_SHARING: &[&str] = &["copy_text"];

/// Whether window `w` may call `command`: the one window of [`WINDOW_ONLY`],
/// both `main` and `sharing` for [`MAIN_AND_SHARING`], else `main` only.
#[cfg_attr(not(test), allow(dead_code, reason = "the tests read it"))]
#[must_use]
pub fn allowed_in(command: &str, w: Window) -> bool {
    if let Some(only) = only_window(command) {
        return only == w;
    }
    if MAIN_AND_SHARING.contains(&command) {
        return matches!(w, Window::Main | Window::Sharing);
    }
    w == Window::Main
}

/// Refuses unless the calling web view and its window are one of `windows`
/// (`copy_text` takes only `main` or `sharing`). The same label check as
/// [`require`], for a command more than one window may call.
pub fn require_one_of<R: Runtime>(
    webview: &Webview<R>,
    windows: &[Window],
) -> Result<(), WrongWindow> {
    if windows
        .iter()
        .any(|w| webview.label() == w.label() && webview.window().label() == w.label())
    {
        Ok(())
    } else {
        Err(WrongWindow)
    }
}

/// The code a command answers when the wrong window calls it. Nobody sees
/// it in normal use: the page that calls it is not the page that has it.
pub const WRONG_WINDOW: &str = "wrong_window";

/// A command was called from a window it does not belong to. Turns into
/// each command family's error, with the code [`WRONG_WINDOW`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrongWindow;

impl From<WrongWindow> for IpcError {
    fn from(_: WrongWindow) -> Self {
        Self::new(WRONG_WINDOW)
    }
}

impl From<WrongWindow> for crate::approvals::DecideError {
    fn from(_: WrongWindow) -> Self {
        Self::code(WRONG_WINDOW)
    }
}

/// Refuses unless the calling web view is `window`, and the window it sits
/// in is too. Tauri gives a command its caller (`webview: tauri::Webview`).
pub fn require<R: Runtime>(webview: &Webview<R>, window: Window) -> Result<(), WrongWindow> {
    if webview.label() == window.label() && webview.window().label() == window.label() {
        Ok(())
    } else {
        Err(WrongWindow)
    }
}

/// A page's request for a new window: always refused.
fn no_new_window<R: Runtime>(url: &tauri::Url) -> NewWindowResponse<R> {
    batonly_core::elog!(
        "batonly: a page asked for a new window ({}); refused",
        url.scheme()
    );
    NewWindowResponse::Deny
}

/// Builds `main` from its entry in `tauri.conf.json` (which says
/// `"create": false`, so Tauri does not), with the new-window refusal the
/// config file cannot express. Called first in `setup`.
pub fn main_window<R: Runtime, M: Manager<R>>(app: &M) -> tauri::Result<WebviewWindow<R>> {
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == MAIN)
        .cloned()
        .unwrap_or_default();
    WebviewWindowBuilder::from_config(app, &config)?
        .on_new_window(|url, _| no_new_window(&url))
        .build()
}

/// Opens `sharing` or `decide` (focusing it if it is open): only Rust
/// calls this, never a page. Its web store is its own and is not kept on
/// disk: `incognito` (on macOS a store of its own for each window), and on
/// Windows and Linux a data folder of its own as well.
pub fn open<R: Runtime, M: Manager<R>>(
    app: &M,
    window: Window,
    title: &str,
    size: (f64, f64),
) -> tauri::Result<WebviewWindow<R>> {
    assert!(window != Window::Main, "main is built by main_window");
    if let Some(open) = app.get_webview_window(window.label()) {
        let _ = open.unminimize();
        let _ = open.show();
        let _ = open.set_focus();
        return Ok(open);
    }
    let builder =
        WebviewWindowBuilder::new(app, window.label(), WebviewUrl::App(window.page().into()))
            .title(title)
            .inner_size(size.0, size.1)
            .incognito(true)
            .on_new_window(|url, _| no_new_window(&url))
            .on_page_load(|w, p| page_load(w.label(), p.event()));
    #[cfg(not(target_os = "macos"))]
    let builder = match app.path().app_local_data_dir() {
        Ok(dir) => builder.data_directory(dir.join("webviews").join(window.label())),
        Err(_) => builder,
    };
    // #1842: each step of the build goes to app.log, so a window that stays
    // blank says where it stopped (Windows, Tess: a white window and no line).
    batonly_core::elog!("{}", step_line(window.label(), "building"));
    let built = builder.build();
    match &built {
        Ok(_) => batonly_core::elog!("{}", step_line(window.label(), "built")),
        Err(e) => batonly_core::elog!("{}", step_line(window.label(), &format!("not built: {e}"))),
    }
    built
}

/// One `app.log` line about a step of a window Rust opens (#1842): the
/// window's label (one of ours) and the step, never a page's address.
pub(crate) fn step_line(label: &str, step: &str) -> String {
    format!("batonly: window {label}: {step}")
}

/// The page of a window Rust opened started or finished loading.
fn page_load(label: &str, event: tauri::webview::PageLoadEvent) {
    let step = match event {
        tauri::webview::PageLoadEvent::Started => "page started loading",
        tauri::webview::PageLoadEvent::Finished => "page loaded",
    };
    batonly_core::elog!("{}", step_line(label, step));
}

#[cfg(test)]
mod tests;
