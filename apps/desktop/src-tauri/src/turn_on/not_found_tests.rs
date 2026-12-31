//! Item 895 (Tess, finding 5): OpenClaw set up and its program found
//! nowhere Batonly looks is said as such (`why: program_not_found`), not
//! as "OpenClaw isn't set up yet".

use super::*;

fn missing() -> Value {
    json!({"openclaw": {"config": "found", "program": false, "verdict": "unknown", "problem": "program_not_found"}, "hermes": null})
}

#[test]
fn a_missing_openclaw_program_is_named() {
    let e = nothing_ready(&missing());
    assert_eq!(e.params["runtime"], "openclaw");
    assert_eq!(e.params["why"], "program_not_found");
    let e = pick_for(&missing(), Some(RuntimeChoice::Openclaw)).unwrap_err();
    assert_eq!(e.params["why"], "program_not_found");
}

#[test]
fn other_not_ready_cases_carry_no_why() {
    let old = json!({"openclaw": {"program": true, "verdict": "not_supported", "version": "2026.3.13"}, "hermes": null});
    let old = nothing_ready(&old);
    assert!(old.params.get("why").is_none());
    assert_eq!(old.params["version_problem"], "openclaw_too_old");
    assert_eq!(old.params["version"], "2026.3.13");
    let new = json!({"openclaw": {"program": true, "verdict": "not_supported", "version": "2026.12.24"}, "hermes": null});
    assert_eq!(
        nothing_ready(&new).params["version_problem"],
        "openclaw_too_new"
    );
    let unreadable = json!({"openclaw": {"program": true, "verdict": "unknown", "version": null}, "hermes": null});
    assert_eq!(
        nothing_ready(&unreadable).params["version_problem"],
        "openclaw_unreadable"
    );
    let node = json!({"openclaw": {"program": true, "verdict": "reviewed", "problem": "node_not_found"}, "hermes": null});
    assert!(nothing_ready(&node).params.get("why").is_none());
    assert!(nothing_ready(&node).params.get("version_problem").is_none());
    let hermes = json!({"openclaw": null, "hermes": {"verdict": "not_supported", "version": null}});
    let hermes = nothing_ready(&hermes);
    assert!(hermes.params.get("why").is_none());
    assert_eq!(hermes.params["version_problem"], "hermes_unreadable");
    let e = pick_for(&missing(), Some(RuntimeChoice::Hermes)).unwrap_err();
    assert!(e.params.get("why").is_none());
}
