//! "What should your agent offer?" (C44): what the window is told, and
//! what each switch sends.

use serde_json::{Map, Value, json};

use super::*;

fn map(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => panic!("not an object"),
    }
}

fn setup(runtime: &'static str) -> Setup {
    Setup {
        runtime,
        agent: "shared-hermes-pc".into(),
        key_saved: false,
    }
}

fn code(e: IpcError) -> String {
    serde_json::to_value(e).unwrap()["code"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn every_switch_starts_as_the_issue_says_until_the_owner_chose() {
    let list = map(json!({"ok": true, "agent": "a", "skills": [],
        "something_else": null, "ask_each_task": null}));
    let v = view_of(&list, None, &setup("hermes"), &[]);
    // "Something else" starts on; "Ask me before each task" starts off.
    assert_eq!(v["somethingElse"], true);
    assert_eq!(v["askEachTask"], false);
    let list = map(json!({"skills": [], "something_else": false, "ask_each_task": true}));
    let v = view_of(&list, None, &setup("hermes"), &[]);
    assert_eq!(v["somethingElse"], false);
    assert_eq!(v["askEachTask"], true);
}

#[test]
fn the_window_gets_each_row_with_only_its_name_line_and_marks() {
    let list = map(json!({"skills": [
        {"name": "recipes", "title": "Recipes", "description": "Plans a week of dinners", "offer": "offerable",
         "on": true, "changed": false, "waiting": true, "card": {"sentence": []}},
        {"name": "build", "title": "Build\u{202E}", "description": "Runs the build", "offer": "needs_tools", "on": true},
        {"name": "odd", "title": "  ", "description": "x", "offer": "refused", "on": false, "why": "/Users/me/x"},
        {"name": "Bad Name/..", "offer": "offerable", "on": true},
        {"name": "later", "offer": "something_new", "on": true},
    ]}));
    let v = view_of(&list, None, &setup("openclaw"), &[]);
    assert_eq!(
        v["skills"],
        json!([
            {"name": "recipes", "title": "Recipes", "line": "Plans a week of dinners", "offer": "offerable",
             "on": true, "changed": false, "waiting": true, "card": null},
            // A title that breaks the card name's rule, or a blank one: the name.
            {"name": "build", "title": "build", "line": null, "offer": "needs_tools", "on": false, "changed": false, "waiting": false, "card": null},
            {"name": "odd", "title": "odd", "line": null, "offer": "refused", "on": false, "changed": false, "waiting": false, "card": null},
            // No title (a connector before it): the name.
            {"name": "later", "title": "later", "line": null, "offer": "refused", "on": false, "changed": false, "waiting": false, "card": null},
        ])
    );
    // Never the agent's ID, a path, or a card that fails card.md's rule.
    let text = v.to_string();
    for bad in ["shared-hermes-pc", "/Users", "sentence", "why"] {
        assert!(!text.contains(bad), "{bad}");
    }
}

#[test]
fn the_name_line_says_where_the_name_comes_from() {
    let list = map(json!({"skills": []}));
    let s = setup("hermes");
    let v = view_of(
        &list,
        Some(&map(json!({"name": "Sam", "from": "computer"}))),
        &s,
        &[],
    );
    assert_eq!(
        (v["name"].clone(), v["nameFrom"].clone()),
        (json!("Sam"), json!("computer"))
    );
    let v = view_of(
        &list,
        Some(&map(json!({"name": "Sammy", "from": "chosen"}))),
        &s,
        &[],
    );
    assert_eq!(
        (v["name"].clone(), v["nameFrom"].clone()),
        (json!("Sammy"), json!("chosen"))
    );
    let v = view_of(
        &list,
        Some(&map(json!({"name": null, "from": "none"}))),
        &s,
        &[],
    );
    assert_eq!(
        (v["name"].clone(), v["nameFrom"].clone()),
        (Value::Null, json!("none"))
    );
    // Unread, or a name a link may not carry: no name.
    let v = view_of(&list, None, &s, &[]);
    assert_eq!(v["nameFrom"], "none");
    let v = view_of(
        &list,
        Some(&map(json!({"name": "a\u{202E}b", "from": "chosen"}))),
        &s,
        &[],
    );
    assert_eq!(
        (v["name"].clone(), v["nameFrom"].clone()),
        (Value::Null, json!("none"))
    );
}

#[test]
fn who_pays_is_told_from_the_setup_and_the_last_check() {
    let list = map(json!({"skills": []}));
    let s = setup("openclaw");
    let v = view_of(&list, None, &s, &["openai_codex".to_owned()]);
    assert_eq!(v["runtime"], "openclaw");
    assert_eq!(v["keySaved"], false);
    assert_eq!(v["subscriptions"], json!(["openai_codex"]));
    let mut s = setup("hermes");
    s.key_saved = true;
    assert_eq!(view_of(&list, None, &s, &[])["keySaved"], true);
}

#[test]
fn a_check_names_its_subscriptions_by_code_only() {
    let lines = vec![
        json!({"check": "model", "status": "warn", "code": "subscription_login_warning", "params": {"provider": "openai_codex"}}),
        json!({"check": "model", "status": "warn", "code": "subscription_login_warning", "params": {"provider": "openai_codex"}}),
        json!({"check": "model", "status": "warn", "code": "subscription_login_warning", "params": {"provider": "<b>Me</b>"}}),
        json!({"check": "relay", "status": "pass"}),
    ];
    assert_eq!(
        subscriptions_of(&lines),
        vec!["openai_codex", "other_oauth"]
    );
    assert_eq!(subscriptions_of(&[]), Vec::<String>::new());
}

#[test]
fn each_switch_is_its_op_with_the_yes_and_says_whether_it_widens() {
    let cases = [
        (
            json!({"what": "skill", "skill": "recipes", "on": true}),
            "skill.switch_on",
            true,
        ),
        (
            json!({"what": "skill", "skill": "recipes", "on": false}),
            "skill.switch_off",
            false,
        ),
        (
            json!({"what": "something_else", "on": true}),
            "sharing.something_else_on",
            true,
        ),
        (
            json!({"what": "something_else", "on": false}),
            "sharing.something_else_off",
            false,
        ),
        (
            json!({"what": "ask_each_task", "on": true}),
            "sharing.ask_on",
            false,
        ),
        (
            json!({"what": "ask_each_task", "on": false}),
            "sharing.ask_off",
            true,
        ),
    ];
    for (args, op, widens) in cases {
        let s: Switch = serde_json::from_value(args.clone()).unwrap();
        assert_eq!(s.op(), (op, widens), "{args}");
        let p = s.params("a1").unwrap();
        assert_eq!(p["agent"], "a1");
        // The yes only on a switch that widens: the connector refuses
        // `confirmed` on an op that only narrows.
        assert_eq!(p.get("confirmed"), widens.then_some(&Value::Bool(true)));
        assert_eq!(p.get("skill").is_some(), matches!(s, Switch::Skill { .. }));
    }
    // A name outside the skills' alphabet is never sent.
    let s: Switch =
        serde_json::from_value(json!({"what": "skill", "skill": "../x", "on": true})).unwrap();
    assert_eq!(code(s.params("a1").unwrap_err()), "skill_not_found");
    // Nothing else is taken.
    for bad in [
        json!({"what": "skill", "skill": "x", "on": true, "agent": "other"}),
        json!({"what": "lookups", "on": true}),
        json!({"what": "something_else"}),
    ] {
        assert!(
            serde_json::from_value::<Switch>(bad.clone()).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn a_name_is_taken_exactly_as_the_connectors_rule_takes_it() {
    assert_eq!(name_to_save("  Sam ").unwrap(), "Sam");
    // Taken whole (Dee, 15 Dec): an emoji family (joiners), a waving hand
    // with a skin tone, a rainbow flag (variation selector and joiner), a
    // Persian name with a zero-width non-joiner, a Hindi name.
    for name in [
        "Sam \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}",
        "\u{1F44B}\u{1F3FD} Ana",
        "\u{1F3F3}\u{FE0F}\u{200D}\u{1F308}",
        "\u{0646}\u{06CC}\u{06A9}\u{200C}\u{0646}\u{0627}\u{0645}",
        "\u{092A}\u{094D}\u{0930}\u{093F}\u{092F}\u{093E}",
        "Zo\u{00EB}",
    ] {
        assert_eq!(name_to_save(name).unwrap(), name, "{name:?}");
        assert!(batonly_core::pairing::name_ok(name), "{name:?}");
    }
    // Nothing drawn: empty.
    for empty in ["", "   ", "\u{200B}", " \u{200B}\u{2066} ", "\u{202E}"] {
        assert_eq!(
            code(name_to_save(empty).unwrap_err()),
            "name_empty",
            "{empty:?}"
        );
    }
    // A direction mark or a control character in a name: refused.
    for refused in ["a\u{202E}b", "Sam\u{200F}", "a\tb", "a\nb", "a\u{0007}"] {
        assert_eq!(
            code(name_to_save(refused).unwrap_err()),
            "name_refused",
            "{refused:?}"
        );
    }
    // The connector's 64 stays behind the box's 30.
    assert!(name_to_save(&"a".repeat(64)).is_ok());
    assert_eq!(
        code(name_to_save(&"a".repeat(65)).unwrap_err()),
        "name_refused"
    );
}

#[test]
fn only_the_codes_the_screen_tells_apart_pass() {
    assert_eq!(code(ipc_of("skill_not_offerable")), "skill_not_offerable");
    assert_eq!(
        code(ipc_of("connector_not_running")),
        "connector_not_running"
    );
    assert_eq!(code(ipc_of("store_error")), "command_failed");
}

/// Randy's nit on #1654: a switch that widens (a skill on, "Something
/// else" on, "Ask me before each task" off) is refused while the terms are
/// not accepted; one that narrows is not held by them. Called through Tauri
/// from a real `sharing` window of a mock app, which has no accepted terms.
/// Deleting `crate::terms::require` in `offer_switch` turns this red.
#[test]
fn the_terms_gate_refuses_a_switch_that_widens() {
    use tauri::Manager as _;
    use tauri::test::{INVOKE_KEY, MockRuntime, get_ipc_response, mock_builder};
    use tauri::webview::InvokeRequest;

    let context: tauri::Context<MockRuntime> = tauri::generate_context!(test = true);
    let app = mock_builder()
        .invoke_handler(tauri::generate_handler![super::offer_switch])
        .build(context)
        .unwrap();
    app.manage(std::sync::Arc::new(crate::approvals::Approvals::new(false)));
    let sharing = tauri::WebviewWindowBuilder::new(
        &app,
        crate::windows::Window::Sharing.label(),
        tauri::WebviewUrl::default(),
    )
    .build()
    .unwrap();
    let call = |change: Value| -> Value {
        let got = get_ipc_response(
            &sharing,
            InvokeRequest {
                cmd: "offer_switch".into(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: if cfg!(windows) {
                    "http://tauri.localhost"
                } else {
                    "tauri://localhost"
                }
                .parse()
                .unwrap(),
                body: tauri::ipc::InvokeBody::Json(json!({ "change": change })),
                headers: tauri::http::HeaderMap::default(),
                invoke_key: INVOKE_KEY.into(),
            },
        );
        got.expect_err("nothing here can switch for real")
    };
    for widens in [
        json!({"what": "skill", "skill": "recipes", "on": true}),
        json!({"what": "something_else", "on": true}),
        json!({"what": "ask_each_task", "on": false}),
        json!({"what": "card_files", "skill": "recipes", "on": true}),
    ] {
        assert_eq!(
            call(widens.clone())["code"],
            "terms_not_accepted",
            "{widens}"
        );
    }
    for narrows in [
        json!({"what": "skill", "skill": "recipes", "on": false}),
        json!({"what": "something_else", "on": false}),
        json!({"what": "ask_each_task", "on": true}),
        json!({"what": "card_files", "skill": "recipes", "on": false}),
    ] {
        let e = call(narrows.clone());
        assert_ne!(e["code"], "terms_not_accepted", "{narrows}");
        assert_ne!(e["code"], "wrong_window", "{narrows}");
    }
}

/// C45: a card reaches the window as `{name, sentence, drafted, files}`,
/// only for an offerable skill switched on, and only with a sentence that
/// passes card.md's rule, re-read as the connector's own parts (anything
/// else in it left out). A name that is too long or has a hidden character
/// shows as the skill's name.
#[test]
fn a_card_reaches_the_window_only_as_its_name_sentence_and_two_switches() {
    let sentence =
        json!([{"text": "Use Trip planner for "}, {"gap": "what you need"}, {"text": "."}]);
    let card = |name: Value, sentence: Value| json!({"name": name, "sentence": sentence, "drafted": true, "files": true, "extra": "/Users/me"});
    let list = map(json!({"skills": [
        {"name": "trip", "description": "Plans trips", "offer": "offerable", "on": true,
         "card": card(json!("Trip planner"), sentence.clone())},
        {"name": "off", "offer": "offerable", "on": false, "card": card(json!("Off"), sentence.clone())},
        {"name": "tools", "offer": "needs_tools", "on": true, "card": card(json!("T"), sentence.clone())},
        {"name": "long", "offer": "offerable", "on": true, "card": card(json!("x".repeat(65)), sentence.clone())},
        {"name": "hidden", "offer": "offerable", "on": true, "card": card(json!("Tr\u{200b}ip"), sentence.clone())},
        {"name": "nogap", "offer": "offerable", "on": true, "card": card(json!("N"), json!([{"text": "No gap"}]))},
        {"name": "extra", "offer": "offerable", "on": true,
         "card": card(json!("E"), json!([{"gap": "x", "html": "<b>"}]))},
        {"name": "none", "offer": "offerable", "on": true},
    ]}));
    let v = view_of(&list, None, &setup("openclaw"), &[]);
    let cards: Vec<Value> = v["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["card"].clone())
        .collect();
    assert_eq!(
        cards[0],
        json!({"name": "Trip planner", "sentence": sentence, "drafted": true, "files": true})
    );
    assert_eq!(cards[1], Value::Null, "a skill switched off has no card");
    assert_eq!(
        cards[2],
        Value::Null,
        "a skill that needs tools has no card"
    );
    assert_eq!(cards[3]["name"], "long");
    assert_eq!(cards[4]["name"], "hidden");
    assert_eq!(cards[5], Value::Null, "a sentence with no gap");
    assert_eq!(cards[6], Value::Null, "a part with another member");
    assert_eq!(cards[7], Value::Null);
    assert!(!v.to_string().contains("/Users"));
}

/// C45: "Friends can add a file" is a switch of `offer_switch`: on widens
/// (the yes, behind the terms gate), off narrows; a skill switched on gets
/// its card's file on after it (on to start), and nothing else does.
#[test]
fn the_card_file_switch_widens_on_and_starts_on_with_its_skill() {
    let on: Switch =
        serde_json::from_value(json!({"what": "card_files", "skill": "trip", "on": true})).unwrap();
    assert_eq!(on.op(), ("card.files_on", true));
    let p = on.params("a1").unwrap();
    assert_eq!(
        Value::Object(p),
        json!({"agent": "a1", "skill": "trip", "confirmed": true})
    );
    let off: Switch =
        serde_json::from_value(json!({"what": "card_files", "skill": "trip", "on": false}))
            .unwrap();
    assert_eq!(off.op(), ("card.files_off", false));
    assert_eq!(
        Value::Object(off.params("a1").unwrap()),
        json!({"agent": "a1", "skill": "trip"})
    );
    let bad: Switch =
        serde_json::from_value(json!({"what": "card_files", "skill": "../x", "on": true})).unwrap();
    assert_eq!(code(bad.params("a1").unwrap_err()), "skill_not_found");

    let skill_on: Switch =
        serde_json::from_value(json!({"what": "skill", "skill": "trip", "on": true})).unwrap();
    assert_eq!(skill_on.files_to_start(), Some(on.clone()));
    assert_eq!(
        Value::Object(on.start_params("a1").unwrap()),
        json!({"agent": "a1", "skill": "trip", "confirmed": true, "start": true})
    );
    for other in [
        json!({"what": "skill", "skill": "trip", "on": false}),
        json!({"what": "something_else", "on": true}),
        json!({"what": "ask_each_task", "on": false}),
        json!({"what": "card_files", "skill": "trip", "on": true}),
    ] {
        let s: Switch = serde_json::from_value(other.clone()).unwrap();
        assert_eq!(s.files_to_start(), None, "{other}");
    }
}

/// C45 (Dee): each cause of a sentence Batonly can't keep has its own
/// code, told before anything is sent; text parts left empty are dropped.
#[test]
fn a_sentence_is_checked_here_and_each_cause_told_apart() {
    use batonly_connector::cards::{CARD_FIXED_CHARS, CARD_HINT_CHARS, SentencePart};
    let parts = |v: Value| -> Vec<SentencePart> { serde_json::from_value(v).unwrap() };
    let ok = sentence_to_save(parts(json!([
        {"text": ""}, {"text": "Make "}, {"gap": "which text", "word": "my letter"}, {"text": ""}
    ])))
    .unwrap();
    assert_eq!(
        json!(ok),
        json!([{"text": "Make "}, {"gap": "which text", "word": "my letter"}])
    );
    let cases = [
        (
            json!([{"text": "Use "}, {"gap": "  "}]),
            "sentence_gap_empty",
        ),
        (json!([{"text": "Use "}, {"gap": ""}]), "sentence_gap_empty"),
        (json!([{"text": "Use\n"}, {"gap": "x"}]), "sentence_hidden"),
        (
            json!([{"text": "Use "}, {"gap": "x\u{202e}"}]),
            "sentence_hidden",
        ),
        (
            json!([{"text": "a".repeat(CARD_FIXED_CHARS + 1)}, {"gap": "x"}]),
            "sentence_too_long",
        ),
        (
            json!([{"text": "Use "}, {"gap": "h".repeat(CARD_HINT_CHARS + 1)}]),
            "sentence_hint_too_long",
        ),
        (json!([{"text": "No gap at all"}]), "sentence_refused"),
        (json!([]), "sentence_refused"),
    ];
    for (v, want) in cases {
        assert_eq!(
            code(sentence_to_save(parts(v.clone())).unwrap_err()),
            want,
            "{v}"
        );
    }
    // Exactly at the limits is kept.
    assert!(
        sentence_to_save(parts(json!([
            {"text": "a".repeat(CARD_FIXED_CHARS)}, {"gap": "h".repeat(CARD_HINT_CHARS)}
        ])))
        .is_ok()
    );
}
