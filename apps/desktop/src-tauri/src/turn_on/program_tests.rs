//! C44 part 2b (#1445, Steerer's ruling B): the program the first turn-on
//! sets up when the owner chose the other one on "Share your agent", and
//! the line's facts (`programs`).

use super::*;

fn oc(ready: bool) -> Value {
    json!({"program": true, "verdict": if ready { "reviewed" } else { "unknown" }, "config": "found"})
}

fn he(ready: bool) -> Value {
    json!({"verdict": if ready { "unchecked_allowed" } else { "not_supported" }})
}

#[test]
fn a_chosen_program_is_set_up_only_while_it_is_ready() {
    let both = json!({"openclaw": oc(true), "hermes": he(true)});
    assert_eq!(pick_for(&both, None).unwrap(), RuntimeChoice::Openclaw);
    assert_eq!(
        pick_for(&both, Some(RuntimeChoice::Hermes)).unwrap(),
        RuntimeChoice::Hermes
    );
    assert_eq!(
        pick_for(&both, Some(RuntimeChoice::Openclaw)).unwrap(),
        RuntimeChoice::Openclaw
    );
    // Dee's 6b: the chosen program is no longer ready. It is named, and
    // the other, ready program is NOT taken in its place.
    let hermes_gone = json!({"openclaw": oc(true), "hermes": he(false)});
    let e = pick_for(&hermes_gone, Some(RuntimeChoice::Hermes)).unwrap_err();
    assert_eq!(e.code, NOTHING_READY);
    assert_eq!(e.params["runtime"], "hermes");
    let gone = json!({"openclaw": oc(true), "hermes": null});
    let e = pick_for(&gone, Some(RuntimeChoice::Hermes)).unwrap_err();
    assert_eq!(e.params["runtime"], "hermes");
    let oc_gone = json!({"openclaw": oc(false), "hermes": he(true)});
    let e = pick_for(&oc_gone, Some(RuntimeChoice::Openclaw)).unwrap_err();
    assert_eq!(e.params["runtime"], "openclaw");
    // With no choice, the order as before.
    assert_eq!(pick_for(&oc_gone, None).unwrap(), RuntimeChoice::Hermes);
    let none = pick_for(&json!({"openclaw": null, "hermes": null}), None).unwrap_err();
    assert!(none.params.get("runtime").is_none());
}

#[test]
fn a_complete_box_setup_is_ready_and_preferred() {
    let boxed = json!({
        "openclaw": null,
        "hermes": null,
        "boxed": {"agent": "claude-code", "version": "2.1.358"}
    });
    assert_eq!(pick(&boxed), Some(RuntimeChoice::Boxed));
    assert_eq!(pick_for(&boxed, None).unwrap(), RuntimeChoice::Boxed);
    assert_eq!(programs(&boxed), Value::Null);
    // A box setup wins over OpenClaw/Hermes when it is complete.
    let both = json!({
        "openclaw": oc(true),
        "hermes": he(true),
        "boxed": {"agent": "codex", "version": null}
    });
    assert_eq!(pick(&both), Some(RuntimeChoice::Boxed));
    // Incomplete/absent record is not ready.
    assert_eq!(
        pick(&json!({"openclaw": null, "hermes": null, "boxed": null})),
        None
    );
    assert_eq!(pick(&json!({"boxed": {}})), None);
}

#[test]
fn a_legacy_box_setup_needs_finishing_and_never_falls_back() {
    let legacy = json!({
        "openclaw": oc(true),
        "hermes": he(true),
        "boxed": {"agent": "claude-code", "version": "2.1.358", "needs_finish": true}
    });
    assert!(!ready(&legacy, RuntimeChoice::Boxed));
    assert_eq!(pick(&legacy), None);
    // Even a chosen OpenClaw/Hermes is refused while the legacy box record
    // waits to be finished, and the failure names the box setup.
    for chosen in [
        None,
        Some(RuntimeChoice::Openclaw),
        Some(RuntimeChoice::Hermes),
    ] {
        let e = pick_for(&legacy, chosen).unwrap_err();
        assert_eq!(e.code, NOTHING_READY);
        assert_eq!(e.params["runtime"], "boxed");
    }
    assert_eq!(programs(&legacy), Value::Null);
}

/// Dee's ruling (16 Dec, her 6b changed): (1) both programs FOUND, ready
/// or not: the line and link; (3) one program found: neither. (2), a press
/// with the named program not ready, is `pick_for`'s test above.
#[test]
fn the_line_shows_only_with_both_programs_found() {
    let line = |shares: &str, other: &str| json!({"shares": shares, "other": other});
    assert_eq!(
        programs(&json!({"openclaw": oc(true), "hermes": he(true)})),
        line("openclaw", "hermes")
    );
    // Found but not ready still counts as found; the line names the one a
    // plain press sets up.
    assert_eq!(
        programs(&json!({"openclaw": oc(false), "hermes": he(true)})),
        line("hermes", "openclaw")
    );
    assert_eq!(
        programs(&json!({"openclaw": oc(true), "hermes": he(false)})),
        line("openclaw", "hermes")
    );
    assert_eq!(
        programs(&json!({"openclaw": oc(false), "hermes": he(false)})),
        line("openclaw", "hermes")
    );
    for one in [
        json!({"openclaw": oc(true), "hermes": null}),
        json!({"openclaw": null, "hermes": he(true)}),
        json!({"openclaw": null, "hermes": null}),
        json!({}),
    ] {
        assert_eq!(programs(&one), Value::Null, "{one}");
    }
}

/// The page can name only the two programs: anything else does not
/// deserialise into the command's argument.
#[test]
fn the_choice_is_one_of_two_names() {
    for ok in ["openclaw", "hermes"] {
        assert!(serde_json::from_value::<RuntimeChoice>(json!(ok)).is_ok());
    }
    for bad in ["OpenClaw", "both", "", "../hermes"] {
        assert!(
            serde_json::from_value::<RuntimeChoice>(json!(bad)).is_err(),
            "{bad}"
        );
    }
}

/// `sharing_programs` is the `sharing` window's only; it checks its window
/// first, then the terms (it starts the programs, as `share_detect`
/// does), and answers null once a setup exists, before any detection. The
/// choice counts in `sharing_turn_on` only where no setup exists.
#[test]
fn the_programs_read_is_gated_and_the_choice_counts_only_before_a_setup() {
    assert_eq!(
        crate::windows::only_window("sharing_programs"),
        Some(Window::Sharing)
    );
    let src = include_str!("../turn_on.rs");
    let body = &src[src.find("pub async fn sharing_programs<").unwrap()..];
    let body = &body[..body.find("\n}\n").unwrap()];
    let first = body
        .find("windows::require(&webview, Window::Sharing)")
        .unwrap();
    let terms = body.find("crate::terms::require(&app)").unwrap();
    let set_up = body.find("if place.set_up {").unwrap();
    let detect = body.find("share_setup::detect(").unwrap();
    assert!(first < terms && terms < set_up && set_up < detect);
    let turn_on = &src[src.find("pub async fn sharing_turn_on<").unwrap()..];
    let set_up = turn_on.find("let runtime = if place.set_up {").unwrap();
    let chosen = turn_on.find("pick_for(&detected, program)").unwrap();
    assert!(set_up < chosen);
    let sharing: Value =
        serde_json::from_str(include_str!("../../capabilities/sharing.json")).unwrap();
    assert!(
        sharing["permissions"]
            .to_string()
            .contains("\"allow-sharing-programs\"")
    );
    let main: Value = serde_json::from_str(include_str!("../../capabilities/main.json")).unwrap();
    assert!(
        !main["permissions"]
            .to_string()
            .contains("allow-sharing-programs")
    );
}
