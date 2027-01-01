//! The guard's tests (C47 part A): the command list, the capability files,
//! what Tauri lets each window call with the real capability files, the
//! label check, how windows are made, and that no event is broadcast.

use super::*;
use crate::app_commands::APP_COMMANDS;
use serde_json::Value;
use std::collections::BTreeSet;
use tauri::test::{INVOKE_KEY, MockRuntime, get_ipc_response, mock_builder};
use tauri::webview::InvokeRequest;

/// The production part of a source file: everything above its tests.
fn production(src: &str) -> &str {
    let mut end = src.len();
    for marker in ["#[cfg(test)]\nmod tests", "\nmod tests {"] {
        if let Some(i) = src.find(marker) {
            end = end.min(i);
        }
    }
    &src[..end]
}

/// Every Rust source file of the app, outside the tests, by name.
fn sources() -> Vec<(String, String)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut out = Vec::new();
    let mut stack = vec![dir];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "rs")
                && !p
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .ends_with("tests.rs")
            {
                let s = std::fs::read_to_string(&p).unwrap();
                out.push((p.display().to_string(), production(&s).to_owned()));
            }
        }
    }
    out
}

fn capability(w: Window) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("capabilities")
        .join(format!("{}.json", w.label()));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn permission(command: &str) -> String {
    format!("allow-{}", command.replace('_', "-"))
}

/// `app_commands.rs` is exactly what `generate_handler!` registers.
#[test]
fn the_command_list_is_what_the_app_registers() {
    let lib = include_str!("../lib.rs");
    let block = lib
        .split("invoke_handler(tauri::generate_handler![")
        .nth(1)
        .and_then(|s| s.split("])").next())
        .expect("generate_handler! in lib.rs");
    let registered: Vec<&str> = block
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.rsplit("::").next().unwrap())
        .collect();
    assert_eq!(registered, APP_COMMANDS);
    let unique: BTreeSet<_> = APP_COMMANDS.iter().collect();
    assert_eq!(unique.len(), APP_COMMANDS.len());
}

/// guard.md § `sharing` in detail lists exactly the `sharing` window's
/// `WINDOW_ONLY` commands, one per line, sorted by name, so two pull
/// requests adding a command add it at different places. Read from disk:
/// the doc is not compiled in.
#[test]
fn the_guard_doc_lists_the_sharing_commands_sorted() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/dev/guard.md");
    let doc = std::fs::read_to_string(&path).expect("docs/dev/guard.md");
    let (_, detail) = doc
        .split_once("\n### `sharing` in detail\n")
        .expect("guard.md § `sharing` in detail");
    let listed: Vec<&str> = detail
        .lines()
        .skip_while(|l| !l.starts_with("- `"))
        .take_while(|l| l.starts_with("- `"))
        .filter_map(|l| l.strip_prefix("- `")?.split_once('`'))
        .map(|(name, _)| name)
        .collect();
    for pair in listed.windows(2) {
        assert!(
            pair[0] < pair[1],
            "guard.md § `sharing` in detail: put `{}` before `{}` \
             (byte order; python3 -I scripts/docs/sort_rows.py)",
            pair[1],
            pair[0]
        );
    }
    let listed: BTreeSet<&str> = listed.into_iter().collect();
    let sharing: BTreeSet<&str> = WINDOW_ONLY
        .iter()
        .filter(|(_, w)| *w == Window::Sharing)
        .map(|(c, _)| *c)
        .collect();
    assert_eq!(
        listed, sharing,
        "guard.md § `sharing` in detail and the `sharing` commands of WINDOW_ONLY"
    );
}

/// The command list (and so `generate_handler!`, which must be the same)
/// is sorted by name, so two pull requests adding a command add it at
/// different places.
#[test]
fn the_command_list_is_sorted() {
    for pair in APP_COMMANDS.windows(2) {
        assert!(
            pair[0] < pair[1],
            "app_commands.rs and generate_handler! in lib.rs: put `{}` before `{}` (byte order)",
            pair[1],
            pair[0]
        );
    }
}

/// Each window's file names that window only and grants exactly what this
/// module says; no other capability file exists.
#[test]
fn each_window_grants_exactly_its_commands() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("capabilities");
    let files: BTreeSet<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let expected: BTreeSet<String> = Window::ALL
        .iter()
        .map(|w| format!("{}.json", w.label()))
        .collect();
    assert_eq!(files, expected);
    for w in Window::ALL {
        let cap = capability(w);
        assert_eq!(cap["identifier"], w.label());
        assert_eq!(cap["windows"], serde_json::json!([w.label()]));
        assert!(cap.get("webviews").is_none() && cap.get("remote").is_none());
        let granted: BTreeSet<String> = cap["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().expect("a plain permission name").to_owned())
            .collect();
        let mut want: BTreeSet<String> = APP_COMMANDS
            .iter()
            .filter(|c| allowed_in(c, w))
            .map(|c| permission(c))
            .collect();
        if w == Window::Main {
            want.insert("core:event:allow-listen".into());
            want.insert("core:event:allow-unlisten".into());
        }
        assert_eq!(granted, want, "{}", w.label());
    }
}

/// Each window-only command exists, and checks its caller's window before
/// anything else it does.
#[test]
fn each_window_only_command_checks_its_caller() {
    let srcs = sources();
    for (command, w) in WINDOW_ONLY {
        assert!(
            APP_COMMANDS.contains(command),
            "{command} is not registered"
        );
        assert_ne!(*w, Window::Main, "{command}: main never widens");
        let needle = format!("fn {command}");
        let body = srcs
            .iter()
            .find_map(|(_, s)| s.split(&needle).nth(1))
            .unwrap_or_else(|| panic!("fn {command} not found"));
        let first = body.split('{').nth(1).unwrap_or_default();
        let want = format!("require(&webview, Window::{w:?})?");
        assert!(
            first.trim_start().starts_with(&want)
                || first
                    .trim_start()
                    .starts_with(&format!("crate::windows::{want}"))
                || first.trim_start().starts_with(&format!("windows::{want}")),
            "{command} must start with {want}"
        );
    }
}

/// A mock app with the real capability files and app manifest, whose
/// commands all answer "ran": what is refused is refused by Tauri's check
/// alone, before any command runs.
fn app_with_real_capabilities() -> tauri::App<MockRuntime> {
    let context: tauri::Context<MockRuntime> = tauri::generate_context!(test = true);
    mock_builder()
        .invoke_handler(|invoke| {
            invoke.resolver.resolve("ran");
            true
        })
        .build(context)
        .unwrap()
}

fn call(webview: &WebviewWindow<MockRuntime>, cmd: &str) -> Result<String, Value> {
    call_with(webview, cmd, Value::Null).map(|b| b.deserialize::<String>().unwrap())
}

fn call_with(
    webview: &WebviewWindow<MockRuntime>,
    cmd: &str,
    body: Value,
) -> Result<tauri::ipc::InvokeResponseBody, Value> {
    get_ipc_response(
        webview,
        InvokeRequest {
            cmd: cmd.into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: if cfg!(windows) {
                "http://tauri.localhost"
            } else {
                "tauri://localhost"
            }
            .parse()
            .unwrap(),
            body: if body.is_null() {
                tauri::ipc::InvokeBody::default()
            } else {
                tauri::ipc::InvokeBody::Json(body)
            },
            headers: tauri::http::HeaderMap::default(),
            invoke_key: INVOKE_KEY.into(),
        },
    )
}

/// Refused by Tauri's permission check itself, not by a missing argument
/// or a missing plugin.
fn refused_by_acl(got: &Result<String, Value>) -> bool {
    matches!(got, Err(Value::String(e)) if e.contains("not allowed"))
}

/// A valid `listen` request (the shape `@tauri-apps/api/event` sends).
fn listen_body() -> Value {
    serde_json::json!({"event": "x", "target": {"kind": "Any"}, "handler": 7})
}

/// The heart of F1: with the real files, `main` reaches every command it is
/// given, and `sharing` and `decide` reach only theirs. A command that is
/// not registered, and the window, webview and emit APIs, are refused to
/// all three.
#[test]
fn tauri_refuses_each_window_what_its_file_does_not_grant() {
    let app = app_with_real_capabilities();
    for w in Window::ALL {
        let view = WebviewWindowBuilder::new(&app, w.label(), WebviewUrl::default())
            .build()
            .unwrap();
        for command in APP_COMMANDS {
            let allowed = allowed_in(command, w);
            let got = call(&view, command);
            assert_eq!(
                got.is_ok(),
                allowed,
                "{command} from {}: {got:?}",
                w.label()
            );
        }
        for denied in [
            "not_a_command",
            "plugin:event|emit",
            "plugin:event|emit_to",
            "plugin:window|create",
            "plugin:webview|create_webview_window",
            "plugin:webview|create_webview",
            "plugin:webview|set_webview_focus",
            "plugin:dialog|ask",
            "plugin:opener|open_url",
        ] {
            let got = call(&view, denied);
            assert!(refused_by_acl(&got), "{denied} from {}: {got:?}", w.label());
        }
        // Only `main` may listen: a listener with the default target would
        // hear events sent to `main` too (see the module's notes). The same
        // valid request passes in `main`, so the refusal is the permission.
        let got = call_with(&view, "plugin:event|listen", listen_body());
        if w == Window::Main {
            assert!(got.is_ok(), "listen from main: {got:?}");
        } else {
            let got = got.map(|_| String::new());
            assert!(refused_by_acl(&got), "listen from {}: {got:?}", w.label());
        }
    }
}

/// `require` passes only the window it names.
#[test]
fn the_label_check_passes_only_its_window() {
    let app = tauri::test::mock_app();
    for w in Window::ALL {
        let view = WebviewWindowBuilder::new(&app, w.label(), WebviewUrl::default())
            .build()
            .unwrap();
        let webview = view.as_ref().clone();
        for want in Window::ALL {
            let got = require(&webview, want);
            assert_eq!(got.is_ok(), want == w, "{} as {}", w.label(), want.label());
        }
    }
    let other = WebviewWindowBuilder::new(&app, "sharing-2", WebviewUrl::default())
        .build()
        .unwrap();
    assert!(require(other.as_ref(), Window::Sharing).is_err());
}

/// `copy_text` is for `main` and `sharing` only (both have copy controls);
/// `decide` is refused by the same label check even if a capability is wrong.
#[test]
fn copy_text_is_only_for_main_and_sharing() {
    let app = tauri::test::mock_app();
    for w in Window::ALL {
        let view = WebviewWindowBuilder::new(&app, w.label(), WebviewUrl::default())
            .build()
            .unwrap();
        let got = require_one_of(view.as_ref(), &[Window::Main, Window::Sharing]);
        assert_eq!(got.is_ok(), w != Window::Decide, "{}", w.label());
    }
}

/// `open` makes one window per label, on its own page, and focuses the
/// open one the second time.
#[test]
fn open_makes_one_window_per_label() {
    let app = tauri::test::mock_app();
    for w in [Window::Sharing, Window::Decide] {
        let a = open(&app, w, "t", (400.0, 300.0)).unwrap();
        let b = open(&app, w, "t", (400.0, 300.0)).unwrap();
        assert_eq!(a.label(), w.label());
        assert_eq!(b.label(), w.label());
    }
    assert_eq!(app.webview_windows().len(), 2);
    assert_eq!(Window::Sharing.page(), "sharing.html");
    assert_eq!(Window::Decide.page(), "decide.html");
}

/// The Windows installer's publisher (Windows Installed apps) is Tauri's
/// `bundle.publisher`, which becomes the MSI `Manufacturer`. Without it
/// Tauri falls back to the second element of `identifier` ("batonly").
///
/// Windows Installer matches upgrades by `UpgradeCode`, not `Manufacturer`.
/// Tauri derives it from `productName` alone (`<productName>.exe.app.x64`,
/// `UUIDv5` in the DNS namespace: `17a79737-7279-507e-b658-c2eb2ad9069a` for
/// `Batonly`), and the Add/Remove Programs entry is keyed by the generated
/// `ProductCode`. The template's `Software\<publisher>\<productName>` HKCU
/// key only stores `InstallDir` and shortcut markers for its own installer;
/// changing `publisher` leaves the upgrade code, product identity and
/// default `Program Files\Batonly` install directory unchanged, and the old
/// product's uninstall removes its old `Software\batonly\Batonly` key. A
/// custom non-default install folder is not carried over, because that
/// template search follows the publisher key.
#[test]
fn windows_publisher_is_rehatch_without_changing_upgrade_identity() {
    let base: Value = serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
    assert_eq!(base["productName"], "Batonly");
    assert_eq!(base["identifier"], "ai.batonly.desktop");
    assert_eq!(base["bundle"]["publisher"], "Rehatch Inc.");
    let upgrade_code = "17a79737-7279-507e-b658-c2eb2ad9069a";
    for config in [
        base,
        serde_json::from_str(include_str!("../../tauri.bundle-program-windows.conf.json")).unwrap(),
    ] {
        if let Some(publisher) = config.pointer("/bundle/publisher") {
            assert_eq!(publisher, "Rehatch Inc.");
        }
        if let Some(product) = config.pointer("/productName") {
            assert_eq!(product, "Batonly");
        }
        if let Some(identifier) = config.pointer("/identifier") {
            assert_eq!(identifier, "ai.batonly.desktop");
        }
        if let Some(code) = config.pointer("/bundle/windows/wix/upgradeCode") {
            assert_eq!(code, upgrade_code);
        }
    }
}

/// `main` is made by Rust (`main_window`), so that it too refuses new
/// windows; the config file only describes it.
#[test]
fn main_is_made_by_rust() {
    let conf: Value = serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
    let windows = conf["app"]["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0]["label"], MAIN);
    assert_eq!(windows[0]["create"], false);
    let lib = production(include_str!("../lib.rs"));
    let setup = lib.split("fn setup(app: &mut tauri::App)").nth(1).unwrap();
    let first = setup.split('{').nth(1).unwrap().trim_start();
    assert!(
        first.starts_with("windows::main_window(app)?;"),
        "setup makes main first"
    );
    for (name, src) in sources() {
        if name.ends_with("windows.rs") {
            continue;
        }
        for bad in ["WebviewWindowBuilder", "WebviewBuilder", "WindowBuilder"] {
            assert!(!src.contains(bad), "{name} makes a window ({bad})");
        }
    }
}

/// Finding F5: no event is sent to every window. Each `emit_to` names
/// `main`; nothing calls `emit`, `emit_str` or `emit_filter`.
#[test]
fn no_event_is_broadcast() {
    let mut sends = 0;
    for (name, src) in sources() {
        for bad in [".emit(", ".emit_str(", ".emit_filter(", ".emit_str_filter("] {
            // The two modules that say they send nothing list the words.
            let mentions = src.matches(&format!("\"{bad}\"")).count();
            assert_eq!(src.matches(bad).count(), mentions, "{name}: {bad}");
        }
        for call in src.split(".emit_to(").skip(1) {
            sends += 1;
            assert!(
                call.trim_start().starts_with("crate::windows::MAIN,")
                    || call.trim_start().starts_with("windows::MAIN,"),
                "{name}: an event to a window other than main"
            );
        }
    }
    assert!(sends >= 20, "{sends}");
}

/// The window-only commands with their real handlers: what the label check
/// does when a capability file is wrong.
fn app_with_window_only_handlers() -> tauri::App<MockRuntime> {
    let context: tauri::Context<MockRuntime> = tauri::generate_context!(test = true);
    let app = mock_builder()
        .invoke_handler(tauri::generate_handler![
            crate::card_box::decide_card,
            crate::card_box::decide_open_card,
            crate::card_box::decide_close,
            crate::share_setup::share_key_save,
            crate::sharing_window::sharing_key_done,
            crate::sharing_window::sharing_view,
            crate::sharing_window::sharing_open_page,
            crate::six_words::sharing_six_words,
            crate::six_words::sharing_six_words_set,
            crate::start_error::sharing_start_error,
            crate::turn_on::sharing_turn_on,
            crate::turn_on::sharing_programs,
            crate::offer::offer_view,
            crate::offer::offer_switch,
            crate::offer::offer_name_set,
            crate::offer::offer_card_sentence,
            crate::offer::invite::offer_invite_facts,
            crate::offer::invite::offer_invite_copy,
            crate::offer::invite::offer_invite_stop,
            crate::offer::invite::sharing_see_why,
            crate::turn_on::sharing_show_box_setup,
            crate::turn_on::sharing_show_check,
            crate::web_search::web_search_state,
            crate::web_search::web_search_add,
            crate::web_search::web_search_remove,
            crate::web_search::web_search_open_page
        ])
        .build(context)
        .unwrap();
    app.manage(std::sync::Arc::new(crate::approvals::Approvals::new(false)));
    app.manage(crate::card_box::CardBox::default());
    app.manage(std::sync::Arc::new(
        crate::connector_service::Shown::default(),
    ));
    app
}

/// Every argument a window-only command takes, so a call gets past Tauri's
/// reading of its arguments to the command itself.
fn args() -> Value {
    // `page` is a page of Tavily's (C63) and none of the AI key box's two,
    // so `sharing_open_page` in its own window gets `unknown_page` and no
    // browser opens.
    serde_json::json!({"yes": true, "saved": false, "on": true, "args": {"key": "not-a-real-key"}, "page": "sign_up", "change": {"what": "something_else", "on": false}, "name": "Sam", "own": false, "skill": "recipes", "sentence": [], "link": "https://batonly.ai/pair#x"})
}

/// Got past both checks: neither Tauri's nor the label check refused it.
fn reached(got: &Result<tauri::ipc::InvokeResponseBody, Value>) -> bool {
    match got {
        Ok(_) => true,
        Err(Value::String(e)) => !e.contains("not allowed"),
        Err(e) => e.get("code").and_then(Value::as_str) != Some(WRONG_WINDOW),
    }
}

/// Randy's ask for part B: each window-only command is refused to every
/// other window by Tauri's check, and reaches its own (past the label
/// check: the card box answers `no_card` with no card held, the key save
/// `terms_not_accepted` in this mock). Fails if an entry leaves
/// `WINDOW_ONLY` or its grant moves to another file.
#[test]
fn each_window_only_command_is_refused_to_the_other_windows_and_reaches_its_own() {
    assert!(!WINDOW_ONLY.is_empty(), "this test needs an entry to bite");
    let app = app_with_window_only_handlers();
    // A window a command closed ("Close", the end of the key step) is made again.
    let view = |w: Window| {
        app.get_webview_window(w.label()).unwrap_or_else(|| {
            WebviewWindowBuilder::new(&app, w.label(), WebviewUrl::default())
                .build()
                .unwrap()
        })
    };
    for (command, own) in WINDOW_ONLY {
        for w in &Window::ALL {
            let got = call_with(&view(*w), command, args());
            if w == own {
                assert!(reached(&got), "{command} from {}: {got:?}", w.label());
            } else {
                let got = got.map(|_| String::new());
                assert!(
                    refused_by_acl(&got),
                    "{command} from {}: {got:?}",
                    w.label()
                );
            }
        }
    }
}

/// The label check holds by itself: with a capability file that wrongly
/// grants every window-only command to every window, each command still
/// refuses the windows it is not for (`wrong_window`) before it reads
/// anything. Fails if the check is removed from a window-only command.
#[test]
fn the_label_check_refuses_a_window_a_wrong_capability_file_lets_in() {
    let app = app_with_window_only_handlers();
    let mut mistake =
        tauri::ipc::CapabilityBuilder::new("mistake").windows(["main", "sharing", "decide"]);
    for (command, _) in WINDOW_ONLY {
        mistake = mistake.permission(permission(command));
    }
    app.add_capability(mistake).unwrap();
    for w in Window::ALL {
        let view = WebviewWindowBuilder::new(&app, w.label(), WebviewUrl::default())
            .build()
            .unwrap();
        for (command, own) in WINDOW_ONLY {
            if *own == w {
                continue;
            }
            let got = call_with(&view, command, args());
            assert_eq!(
                got.err(),
                Some(serde_json::json!({"code": WRONG_WINDOW, "params": {}})),
                "{command} from {}",
                w.label()
            );
        }
    }
}

/// Bob's condition for part C (N10): the `sharing` window shows no text a
/// friend wrote. It can't listen, so no event reaches it (checked above),
/// and each command it may call was read for what it answers: none answers
/// anything a friend wrote or a device said about itself. A command added
/// to `sharing` fails here until it is read and listed.
#[test]
fn nothing_a_friend_wrote_reaches_the_sharing_window() {
    // Each answers only the app's own facts: `{saved, serviceHoldsKey}`;
    // nothing; `{view, form, runtime, cardLimitUsd}` (two words from a
    // closed list, the runtime's kind from the owner's own config, and a
    // constant); nothing (a page from a closed list opens in the browser);
    // the six-word switch's `{on}` (C15); web search (C63): `{key,
    // usedUpUntil, keyRefused}` (two booleans and a date checked to be
    // digits and dashes, `view` in `web_search.rs`), `{key}`, `{key}`,
    // nothing. C44: the screen (`view_of` in `offer.rs`: the owner's own
    // skill names, checked to the skills' alphabet, and lines, the switches,
    // the owner's name checked with `name_ok`, codes and booleans) after a
    // read or a switch, and `{name, nameFrom}`. C45: the same screen after
    // a card's sentence is saved (each card's name, sentence and two
    // booleans, the sentence re-read as the connector's own type and
    // checked with card.md's rule; all of it the owner's own). C44 part 3b: the first
    // turn-on's `{on}`, or `{on: false, check}` with the owner's own setup
    // check (`share_setup::check`: check names, statuses, codes and their
    // params from the owner's own config). C44 part 2: "Copy invite link"'s
    // facts (the program, booleans, a state code, and a holder by the name
    // the owner typed and the kind from its closed list, never the device's
    // own name), the link made here (`{link}`), nothing for stopping it
    // (it takes the link and answers success or failure), and nothing for
    // "See why".
    // C44 part 2b: `{shares, other}`, two program names from a closed list,
    // or null. Item 895: nothing for "Show these settings". C106:
    // `{code}` or null from `start_error.rs`: a code from its closed list
    // (and, for two of them, setting names and the owner's own agent ID
    // checked to a closed alphabet), never a line of the connector's log.
    // `copy_text` (macOS clipboard write): takes text and returns nothing.
    const READ_FOR_FRIEND_TEXT: &[&str] = &[
        "copy_text",
        "share_key_save",
        "sharing_key_done",
        "sharing_view",
        "sharing_open_page",
        "sharing_six_words",
        "sharing_six_words_set",
        "sharing_start_error",
        "sharing_turn_on",
        "sharing_programs",
        "offer_view",
        "offer_switch",
        "offer_name_set",
        "offer_card_sentence",
        "offer_invite_facts",
        "offer_invite_copy",
        "offer_invite_stop",
        "sharing_see_why",
        "sharing_show_box_setup",
        "sharing_show_check",
        "web_search_state",
        "web_search_add",
        "web_search_remove",
        "web_search_open_page",
    ];
    let granted: BTreeSet<&str> = APP_COMMANDS
        .iter()
        .copied()
        .filter(|c| allowed_in(c, Window::Sharing))
        .collect();
    assert_eq!(granted, READ_FOR_FRIEND_TEXT.iter().copied().collect());
    let cap = capability(Window::Sharing);
    let perms: Vec<&str> = cap["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(perms.iter().all(|p| !p.starts_with("core:")), "{perms:?}");
    // No event is sent to it either: every `emit_to` names `main` (no_event_is_broadcast).
    for page in [
        include_str!("../../../src/components/SharingWindow.svelte"),
        include_str!("../../../src/components/AiKeyBox.svelte"),
        include_str!("../../../src/components/OfferScreen.svelte"),
        include_str!("../../../src/components/OfferNameBox.svelte"),
        // C44 part 2: "Copy invite link" and its lines.
        include_str!("../../../src/components/OfferCopy.svelte"),
        // C44 part 3b: "Share your agent" and what it shows.
        include_str!("../../../src/components/ShareStart.svelte"),
        include_str!("../../../src/components/SubscriptionWarning.svelte"),
        include_str!("../../../src/components/FailureBox.svelte"),
        include_str!("../../../src/components/WebSearchAdd.svelte"),
        include_str!("../../../src/components/WebSearchChange.svelte"),
    ] {
        for bad in [
            "{@html",
            "listen(",
            "api.approvals",
            "api.listTasks",
            "onApprovals",
        ] {
            assert!(!page.contains(bad), "{bad}");
        }
    }
}

/// `main` can only ask for the `sharing` window, from a closed list, and
/// only Rust makes it.
#[test]
fn main_asks_for_the_sharing_window_from_a_closed_list() {
    let _opens = crate::sharing_window::test_opens();
    let app = tauri::test::mock_app();
    let h = app.handle().clone();
    let e = crate::sharing_window::open_now(&h, "skills").unwrap_err();
    assert_eq!(serde_json::to_value(e).unwrap()["code"], "unknown_view");
    assert!(app.get_webview_window(Window::Sharing.label()).is_none());
    crate::sharing_window::open_now(&h, "key").unwrap();
    assert!(app.get_webview_window(Window::Sharing.label()).is_some());
    assert_eq!(crate::sharing_window::asked_view(), "key");
    // The main window's step ended there: it closes the key box, and only
    // that. The mock runtime removes a destroyed window only when an event
    // loop runs, so that it is gone is left to a run of the app.
    crate::sharing_window::sharing_close(h);
    assert!(
        app.get_webview_window(MAIN).is_none(),
        "nothing else is opened"
    );
}
