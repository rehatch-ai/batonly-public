//! C61 (#1462): the connector's `status.get` says the lockdown refuses the
//! runtime while sharing runs; the tray says "Sharing is paused." (and
//! still offers to turn sharing off) instead of "Sharing is on", and the
//! window's state carries the cause code for its box.

use serde_json::json;

use crate::background::Sharing;
use crate::connector_service::{ConnectorState, State, tray_line};
use crate::control_client::paused_cause;

fn running(paused: Option<&str>) -> ConnectorState {
    ConnectorState {
        state: State::Running {
            restart_needed: false,
            unit_problem: None,
            paused: paused.map(str::to_owned),
        },
        setup: None,
        source: None,
        notes: Vec::new(),
    }
}

#[test]
fn a_refused_runtime_is_paused_with_its_cause() {
    let status = |rt: serde_json::Value| json!({"runtimes": [rt]});
    assert_eq!(
        paused_cause(&status(
            json!({"kind": "openclaw", "readiness": "unavailable",
            "code": "runtime_refused", "cause": "runtime_setting_on"})
        )),
        Some("runtime_setting_on".to_owned())
    );
    for cause in [
        "runtime_release_unreviewed",
        "runtime_entry_changed",
        "runtime_config_changed",
    ] {
        assert_eq!(
            paused_cause(&status(json!({"readiness": "unavailable",
                "code": "runtime_refused", "cause": cause}))),
            Some(cause.to_owned())
        );
    }
    // An older connector names no cause, or one this app does not know.
    assert_eq!(
        paused_cause(&status(
            json!({"readiness": "unavailable", "code": "runtime_refused"})
        )),
        Some("runtime_config_changed".to_owned())
    );
    assert_eq!(
        paused_cause(&status(json!({"readiness": "unavailable",
            "code": "runtime_refused", "cause": "<b>x</b>"}))),
        Some("runtime_config_changed".to_owned())
    );
    // Ready, warming up, or only down: not paused.
    assert_eq!(paused_cause(&status(json!({"readiness": "ready"}))), None);
    assert_eq!(
        paused_cause(&status(json!({"readiness": "warming_up"}))),
        None
    );
    assert_eq!(
        paused_cause(&status(
            json!({"readiness": "unavailable", "code": "runtime_unavailable"})
        )),
        None
    );
    assert_eq!(paused_cause(&json!({})), None);
}

#[test]
fn owner_pause_follows_status_and_does_not_mask_a_runtime_refusal() {
    let mut status = json!({"sharing": {"paused_since": "2027-01-02T00:00:00Z"}});
    assert_eq!(paused_cause(&status).as_deref(), Some("owner_paused"));
    status["runtimes"] = json!([{"code":"runtime_refused", "cause":"runtime_setting_on"}]);
    assert_eq!(paused_cause(&status).as_deref(), Some("runtime_setting_on"));
    status["runtimes"] = json!([]);
    status["sharing"]["paused_since"] = json!(null);
    assert_eq!(paused_cause(&status), None);
}

#[test]
fn the_tray_says_paused_and_still_offers_turn_off() {
    let line = tray_line(&running(Some("runtime_setting_on"))).unwrap();
    assert_eq!(line.sharing, Sharing::Paused);
    assert_eq!(line.sharing.line(), "Sharing is paused.");
    assert!(line.can_turn_off);
    let line = tray_line(&running(None)).unwrap();
    assert_eq!(line.sharing, Sharing::On);
}

#[test]
fn the_window_state_carries_the_cause() {
    let v = serde_json::to_value(running(Some("runtime_setting_on"))).unwrap();
    assert_eq!(v["state"], "running");
    assert_eq!(v["paused"], "runtime_setting_on");
    let v = serde_json::to_value(running(None)).unwrap();
    assert_eq!(v["paused"], serde_json::Value::Null);
}
