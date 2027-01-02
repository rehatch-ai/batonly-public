//! C44 part 3b: the first turn-on's order and refusals, with the steps
//! counted instead of run, and the lists that keep it in the `sharing`
//! window.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// What ran, in order.
#[derive(Default)]
struct Log(std::sync::Mutex<Vec<&'static str>>);

impl Log {
    fn push(&self, s: &'static str) {
        self.0.lock().unwrap().push(s);
    }
    fn get(&self) -> Vec<&'static str> {
        self.0.lock().unwrap().clone()
    }
}

fn run(facts: Facts, answer: Answer, check_ok: bool, log: &Log) -> Result<Value, DecideError> {
    tauri::async_runtime::block_on(turn_on(
        facts,
        |q| {
            log.push("ask");
            assert_eq!(q.title, BACK_ON_TITLE);
            async move { answer }
        },
        || {
            log.push("create");
            async { Ok(json!({})) }
        },
        || {
            log.push("check");
            async move { Ok(json!({"ok": check_ok})) }
        },
        || {
            log.push("install");
            async { Ok(()) }
        },
    ))
}

const NEW: Facts = Facts {
    set_up: false,
    taken: Taken::No,
    paired: false,
    long: false,
};

#[test]
fn a_yes_creates_checks_and_installs_in_that_order() {
    let log = Log::default();
    let r = run(NEW, Answer::Yes, true, &log).unwrap();
    assert_eq!(r, json!({"on": true}));
    assert_eq!(log.get(), ["ask", "create", "check", "install"]);
}

/// Steerer's (a): nothing is created or installed without the yes, for
/// every way the question can end without one.
#[test]
fn nothing_is_created_or_installed_without_the_yes() {
    for a in [
        Answer::No,
        Answer::TooFast,
        Answer::Busy,
        Answer::TooSoon,
        Answer::TimedOut,
    ] {
        for set_up in [false, true] {
            let log = Log::default();
            let facts = Facts {
                set_up,
                ..NEW.clone()
            };
            let e = run(facts, a, true, &log).unwrap_err();
            assert_eq!(Some(e.code.as_str()), a.refusal(), "{a:?}");
            // A set-up place checks first (which writes nothing).
            let want: &[&str] = if set_up { &["check", "ask"] } else { &["ask"] };
            assert_eq!(log.get(), want, "{a:?}");
        }
    }
}

/// Steerer's (d): an OpenClaw agent the owner already has under the fixed
/// ID is refused before anything is asked or written.
#[test]
fn a_taken_id_refuses_before_asking() {
    let log = Log::default();
    let taken = Facts {
        taken: Taken::By("Shared-Agent".to_owned()),
        ..NEW.clone()
    };
    let e = run(taken, Answer::Yes, true, &log).unwrap_err();
    assert_eq!(e.code, AGENT_ID_TAKEN);
    assert_eq!(e.params["agent"], "Shared-Agent");
    assert_eq!(log.get(), Vec::<&str>::new());
    let unreadable = Facts {
        taken: Taken::Unreadable,
        ..NEW.clone()
    };
    let e = run(unreadable, Answer::Yes, true, &log).unwrap_err();
    assert_eq!(e.code, OPENCLAW_UNREADABLE);
    assert_eq!(log.get(), Vec::<&str>::new());
}

/// Steerer's (d): a setup that exists is never made again, so the agent ID
/// it was made with is never renamed.
#[test]
fn a_set_up_place_is_not_made_again() {
    let log = Log::default();
    let facts = Facts {
        set_up: true,
        taken: Taken::By("shared-agent".to_owned()),
        paired: true,
        long: false,
    };
    let r = run(facts, Answer::Yes, true, &log).unwrap();
    assert_eq!(r, json!({"on": true}));
    // A set-up place checks first, then asks once.
    assert_eq!(log.get(), ["check", "ask", "install"]);
}

#[test]
fn a_check_that_does_not_pass_installs_nothing() {
    let log = Log::default();
    let r = run(NEW, Answer::Yes, false, &log).unwrap();
    assert_eq!(r["on"], false);
    assert_eq!(r["check"]["ok"], false);
    assert_eq!(log.get(), ["ask", "create", "check"]);
}

#[test]
fn a_failed_create_stops_there() {
    let installs = AtomicUsize::new(0);
    let e = tauri::async_runtime::block_on(turn_on(
        NEW,
        |_| async { Answer::Yes },
        || async { Err(DecideError::code("share_hermes_changed")) },
        || async { Ok(json!({"ok": true})) },
        || {
            installs.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }
        },
    ))
    .unwrap_err();
    assert_eq!(e.code, "share_hermes_changed");
    assert_eq!(installs.load(Ordering::SeqCst), 0);
}

/// Item 2456: the short question, the same for an owner who let somebody in before, and no second question.
#[test]
fn the_question_is_dees_short_one() {
    let q = question(false);
    assert_eq!(q.title, "Turn sharing on?");
    assert_eq!(q.message, "People you invite can ask your agent for help.");
    assert_eq!(q.yes, "Turn on");
    assert_eq!(question(true).message, ASKED_AT_ONCE_WORDS);
    assert!(!include_str!("../turn_on.rs").contains("LAST_STEP_WORDS"));
}

#[test]
fn the_program_is_picked_in_the_fixed_order() {
    let oc = |program: bool, verdict: &str| json!({"program": program, "verdict": verdict, "config": "found"});
    let he = |verdict: &str| json!({"verdict": verdict});
    let both = json!({"openclaw": oc(true, "reviewed"), "hermes": he("reviewed")});
    assert_eq!(pick(&both), Some(RuntimeChoice::Openclaw));
    let oc_no_program =
        json!({"openclaw": oc(false, "reviewed"), "hermes": he("unchecked_allowed")});
    assert_eq!(pick(&oc_no_program), Some(RuntimeChoice::Hermes));
    let mut problem = oc(true, "reviewed");
    problem["problem"] = json!("node_not_found");
    assert_eq!(
        pick(&json!({"openclaw": problem, "hermes": he("reviewed")})),
        Some(RuntimeChoice::Hermes)
    );
    assert_eq!(
        pick(&json!({"openclaw": oc(true, "not_supported"), "hermes": he("unknown")})),
        None
    );
    assert_eq!(pick(&json!({})), None);
}

/// Steerer's (c): only the `sharing` window can set sharing up or install
/// it. `main` has neither the command nor the old ones.
#[test]
fn only_the_sharing_window_can_turn_sharing_on_first() {
    assert_eq!(
        crate::windows::only_window("sharing_turn_on"),
        Some(Window::Sharing)
    );
    let main: Value = serde_json::from_str(include_str!("../../capabilities/main.json")).unwrap();
    let perms = main["permissions"].to_string();
    for p in [
        "allow-sharing-turn-on",
        "allow-share-create",
        "allow-connector-install",
    ] {
        assert!(!perms.contains(p), "{p}");
    }
    let sharing: Value =
        serde_json::from_str(include_str!("../../capabilities/sharing.json")).unwrap();
    assert!(
        sharing["permissions"]
            .to_string()
            .contains("\"allow-sharing-turn-on\"")
    );
    let handlers = include_str!("../lib.rs");
    assert!(!handlers.contains("share_setup::share_create,"));
    assert!(!handlers.contains("connector_service::connector_install,"));
    // The command checks its window first, then the terms.
    let src = include_str!("../turn_on.rs");
    let body = &src[src.find("pub async fn sharing_turn_on<").unwrap()..];
    let first = body
        .find("windows::require(&webview, Window::Sharing)")
        .unwrap();
    let terms = body.find("crate::terms::require(&app)").unwrap();
    assert!(first < terms);
    // The setup runs from here only.
    for (file, text) in [
        ("share_setup.rs", include_str!("../share_setup.rs")),
        (
            "connector_service.rs",
            include_str!("../connector_service.rs"),
        ),
        ("lib.rs", handlers),
    ] {
        assert!(!text.contains("share_setup::create("), "{file}");
    }
    assert!(src.contains("share_setup::create("));
}

#[test]
fn only_a_missing_key_lets_a_failing_check_through() {
    let line = |status: &str, code: &str| json!({"check": "c", "status": status, "code": code});
    assert!(passed(&json!({"ok": true, "checks": []})));
    assert!(passed(
        &json!({"ok": false, "checks": [line("pass", "x"), line("fail", KEY_NOT_SET)]})
    ));
    assert!(!passed(
        &json!({"ok": false, "checks": [line("fail", KEY_NOT_SET), line("fail", "other")]})
    ));
    assert!(!passed(&json!({"ok": false, "checks": []})));
    assert!(!passed(&json!({"ok": false})));
}

#[test]
fn nothing_ready_names_the_program_found() {
    let oc = json!({"openclaw": {"program": false, "verdict": "unknown"}, "hermes": null});
    assert_eq!(nothing_ready(&oc).params["runtime"], "openclaw");
    let he = json!({"openclaw": null, "hermes": {"verdict": "not_supported"}});
    assert_eq!(nothing_ready(&he).params["runtime"], "hermes");
    let none = nothing_ready(&json!({"openclaw": null, "hermes": null}));
    assert_eq!(none.code, NOTHING_READY);
    assert!(none.params.get("runtime").is_none());
}

/// Item 2456: a subscription sign-in is no longer a stop, and the system box is asked once before the install.
#[test]
fn a_subscription_sign_in_asks_once_and_turns_on() {
    let log = Log::default();
    let sub = json!({"check": "model_login", "status": "warn", "code": "subscription_login_warning", "params": {"provider": "openai_codex"}});
    let r = tauri::async_runtime::block_on(turn_on(
        NEW.clone(),
        |q| {
            log.push("ask");
            assert_eq!(q.message, BACK_ON_NOBODY_WORDS);
            async { Answer::Yes }
        },
        || {
            log.push("create");
            async { Ok(json!({})) }
        },
        || {
            log.push("check");
            async move { Ok(json!({"ok": true, "checks": [sub]})) }
        },
        || {
            log.push("install");
            async { Ok(()) }
        },
    ))
    .unwrap();
    assert_eq!(r, json!({"on": true}));
    assert_eq!(log.get(), ["ask", "create", "check", "install"]);
    let src = include_str!("../turn_on.rs");
    assert!(!src.contains("stop_for"));
    assert!(!src.contains("own_done"));
}

/// The window names the fixed ID in Dee's words: the same ID as here.
#[test]
fn the_window_names_the_same_agent_id() {
    let words = include_str!("../../../src/lib/failure.ts");
    assert!(words.contains(&format!(
        "export const SHARED_AGENT_ID = \"{SHARED_AGENT_ID}\";"
    )));
    // And the question's own ends that leave the screen as it was.
    let start = include_str!("../../../src/lib/shareStart.ts");
    for a in [
        Answer::No,
        Answer::TooFast,
        Answer::Busy,
        Answer::TooSoon,
        Answer::TimedOut,
    ] {
        let code = a.refusal().unwrap();
        assert!(start.contains(&format!("\"{code}\"")), "{code}");
    }
}
