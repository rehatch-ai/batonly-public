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
        |_| None,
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
    own_done: false,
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
        own_done: false,
        long: false,
    };
    let r = run(facts, Answer::Yes, true, &log).unwrap();
    assert_eq!(r, json!({"on": true}));
    // A set-up place checks first, so that the own-devices screen can come
    // before the question.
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
        |_| None,
        || {
            installs.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }
        },
    ))
    .unwrap_err();
    assert_eq!(e.code, "share_hermes_changed");
    assert_eq!(installs.load(Ordering::SeqCst), 0);
}

/// Dee's words (3b): the short question, "again" for an owner who let
/// somebody in before.
#[test]
fn the_question_is_dees_short_one() {
    let q = question(false, false, false);
    assert_eq!(q.title, "Turn sharing on?");
    assert_eq!(
        q.message,
        "Your agent can take cards from the people you invite."
    );
    assert_eq!(q.yes, "Turn on");
    let again = question(true, false, false);
    assert_eq!(
        again.message,
        "Your friends can pass cards to your agent again."
    );
    for paired in [false, true] {
        let last = question(paired, true, false);
        assert_eq!(last.title, "Turn sharing on?");
        assert_eq!(
            last.message,
            "This is the last step. Your agent can take cards from the people you invite."
        );
        assert_eq!(last.yes, "Turn on");
    }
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

/// G21 under Steerer's ruling A, for OpenClaw (`on`; off is Hermes): a
/// check that calls for the warning stops BEFORE the install, after the first yes on a new
/// setup and before any question on a set-up place.
fn current(providers: &[&str]) -> crate::own_devices::Record {
    crate::own_devices::Record {
        providers: providers.iter().map(|x| (*x).to_owned()).collect(),
        confirmed_at: 1,
        agent_version: None,
        app_version: "test".to_owned(),
        warning_version: Some(crate::own_devices::WARNING_VERSION.to_owned()),
    }
}

fn run_own(on: bool, facts: Facts, answer: Answer, log: &Log) -> Result<Value, DecideError> {
    run_own_with(on, facts, answer, log, None, &["openai_codex"], false)
}

/// `recorded`: the acceptance record (with what the owner just confirmed);
/// `signed_in`: the providers the check finds; `api_key_seen`: whether the
/// app can see the shared agent's model uses an API key.
#[allow(clippy::fn_params_excessive_bools)]
fn run_own_with(
    on: bool,
    facts: Facts,
    answer: Answer,
    log: &Log,
    recorded: Option<&crate::own_devices::Record>,
    signed_in: &[&str],
    api_key_seen: bool,
) -> Result<Value, DecideError> {
    let lines: Vec<Value> = signed_in.iter().map(|p| sub(p)).collect();
    tauri::async_runtime::block_on(turn_on(
        facts,
        |q| {
            log.push(if q.message == LAST_STEP_WORDS {
                "ask_last"
            } else {
                "ask"
            });
            async move { answer }
        },
        || {
            log.push("create");
            async { Ok(json!({})) }
        },
        || {
            log.push("check");
            async move { Ok(json!({"ok": true, "checks": lines})) }
        },
        |c| stop_for(on, c, recorded, api_key_seen),
        || {
            log.push("install");
            async { Ok(()) }
        },
    ))
}

fn sub(provider: &str) -> Value {
    json!({"check": "model_login", "status": "warn", "code": SUBSCRIPTION_CODE, "params": {"provider": provider}})
}

#[test]
fn own_devices_on_a_new_setup_stops_before_the_install_and_the_next_press_asks_again() {
    let log = Log::default();
    let r = run_own(true, NEW.clone(), Answer::Yes, &log).unwrap();
    assert_eq!(
        r,
        json!({"on": false, "own": {"providers": ["openai_codex"]}})
    );
    assert_eq!(log.get(), ["ask", "create", "check"], "nothing installed");
    // Continue: the place is set up now; the second press needs its own yes.
    let second = Facts {
        set_up: true,
        own_done: true,
        ..NEW.clone()
    };
    let confirmed = current(&["openai_codex"]);
    for no in [Answer::No, Answer::TimedOut] {
        let log = Log::default();
        assert!(
            run_own_with(
                true,
                second.clone(),
                no,
                &log,
                Some(&confirmed),
                &["openai_codex"],
                false,
            )
            .is_err()
        );
        assert_eq!(log.get(), ["ask_last"], "no install without the second yes");
    }
    let log = Log::default();
    let r = run_own_with(
        true,
        second.clone(),
        Answer::Yes,
        &log,
        Some(&confirmed),
        &["openai_codex"],
        false,
    );
    assert_eq!(r.unwrap(), json!({"on": true}));
    assert_eq!(log.get(), ["ask_last", "check", "install"]);
    // A provider signed in since the screen was shown stops it again.
    let log = Log::default();
    let r = run_own_with(
        true,
        second,
        Answer::Yes,
        &log,
        Some(&confirmed),
        &["openai_codex", "anthropic_claude"],
        false,
    );
    assert_eq!(
        r.unwrap()["own"]["providers"],
        json!(["anthropic_claude", "openai_codex"])
    );
    assert_eq!(log.get(), ["ask_last", "check"], "nothing installed");
}

#[test]
fn own_devices_on_a_set_up_place_comes_before_the_question() {
    let log = Log::default();
    let facts = Facts {
        set_up: true,
        ..NEW.clone()
    };
    let r = run_own(true, facts, Answer::Yes, &log).unwrap();
    assert_eq!(r["own"]["providers"], json!(["openai_codex"]));
    assert_eq!(log.get(), ["check"], "the question is not reached");
}

#[test]
fn the_box_is_due_unless_an_api_key_is_seen_and_a_new_sign_in_asks_again() {
    let c = json!({"checks": [sub("openai_codex"), sub("anthropic_claude"), sub("Bad Code!")]});
    assert_eq!(
        subscription_providers(&c),
        ["anthropic_claude", "openai_codex", "unknown"]
    );
    let all = current(&["anthropic_claude", "openai_codex", "unknown"]);
    assert_eq!(own_due(&c, Some(&all), false), None);
    assert!(
        own_due(&c, Some(&current(&["anthropic_claude"])), false).is_some(),
        "a new provider asks again"
    );
    // The app sees the agent uses an API key: no box.
    assert_eq!(own_due(&c, Some(&all), true), None);
    assert_eq!(own_due(&c, None, true), None);
    // A provider already recorded under the old words is asked again.
    let old = crate::own_devices::Record {
        warning_version: None,
        ..current(&["anthropic_claude", "openai_codex", "unknown"])
    };
    assert!(own_due(&c, Some(&old), false).is_some());
    // A sign-in the app cannot see is included: no record asks; an acceptance
    // of the current words with no providers named is not asked again.
    let empty = json!({"checks": []});
    assert_eq!(own_due(&empty, None, false), Some(Vec::new()));
    assert_eq!(own_due(&empty, Some(&current(&[])), false), None);
    assert_eq!(own_due(&empty, Some(&current(&[])), true), None);
    // Hermes (Dee): never the warning, recorded or not.
    assert_eq!(stop_for(false, &c, None, false), None);
    let partial = current(&["anthropic_claude"]);
    assert_eq!(
        stop_for(true, &c, Some(&partial), false),
        Some(json!({"own": {"providers": ["anthropic_claude", "openai_codex", "unknown"]}}))
    );
}

/// Sam's choice B: no switch any more; the command asks for the warning
/// for OpenClaw only.
#[test]
fn the_warning_is_on_the_path_for_openclaw_only() {
    let src = include_str!("../turn_on.rs");
    assert!(!src.contains("OWN_DEVICES_ON_TURN_ON"));
    assert!(src.contains("stop_for(openclaw, checked,"));
}

/// Dee: a Hermes share never stops for a sign-in (its friends' cards run
/// on the owner's key); with an API key (no sign-in) OpenClaw goes on too.
#[test]
fn hermes_and_an_api_key_go_on_without_the_warning() {
    let log = Log::default();
    let r = run_own(false, NEW.clone(), Answer::Yes, &log).unwrap();
    assert_eq!(r, json!({"on": true}));
    assert_eq!(log.get(), ["ask", "create", "check", "install"]);
    let log = Log::default();
    let r = tauri::async_runtime::block_on(turn_on(
        NEW.clone(),
        |_| async { Answer::Yes },
        || async { Ok(json!({})) },
        || async {
            Ok(json!({"ok": true, "checks": [{"check": "model_login", "status": "pass"}]}))
        },
        |c| stop_for(true, c, None, true),
        || {
            log.push("install");
            async { Ok(()) }
        },
    ))
    .unwrap();
    assert_eq!(r, json!({"on": true}));
    assert_eq!(log.get(), ["install"]);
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

/// Randy (C44 part 3b): a subscription stop (the warning, Sam's choice B)
/// leaves NO service installed, on a new setup and on a set-up place. On a
/// new setup the setup itself (`connector.toml`) is written before the
/// stop: the check needs it (Randy's ruling: accepted, as nothing is
/// installed or started).
#[test]
fn a_subscription_stop_leaves_no_service_installed() {
    {
        let on = true; // the warning: OpenClaw (Hermes never stops)
        for set_up in [false, true] {
            let facts = Facts {
                set_up,
                ..NEW.clone()
            };
            let log = Log::default();
            let r = tauri::async_runtime::block_on(turn_on(
                facts,
                |_| {
                    log.push("ask");
                    async { Answer::Yes }
                },
                || {
                    log.push("create");
                    async { Ok(json!({})) }
                },
                || async { Ok(json!({"ok": true, "checks": [sub("openai_codex")]})) },
                |c| stop_for(on, c, None, false),
                || -> std::future::Ready<Result<(), DecideError>> {
                    panic!("installed after a stop (on: {on}, set_up: {set_up})")
                },
            ))
            .unwrap();
            assert_eq!(r["on"], json!(false), "on: {on}, set_up: {set_up}");
            assert_eq!(
                log.get().contains(&"create"),
                !set_up,
                "only a new setup writes its setup"
            );
        }
    }
    // And the command reaches the service install only through `install`,
    // the last step, after every `stop`.
    let src = include_str!("../turn_on.rs");
    let production = &src[..src.find("#[cfg(test)]").expect("the tests' line")];
    assert_eq!(production.matches("install_after_turn_on(").count(), 1);
    assert!(!production.contains("service::install("));
    let body = &production[production
        .find("pub(crate) async fn turn_on<")
        .expect("turn_on")..];
    let body = &body[..body.find("\n}\n").expect("its end")];
    let last_stop = body.rfind("stop(&checked)").expect("a stop");
    assert!(body.find("install().await").expect("the install") > last_stop);
    assert_eq!(body.matches("install()").count(), 1);
}
