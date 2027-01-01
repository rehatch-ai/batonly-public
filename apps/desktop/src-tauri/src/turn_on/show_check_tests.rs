//! Item 895, "Show these settings" (Steerer's (ii)): `sharing_show_check`
//! is the `sharing` window's only, takes nothing, and only opens `main` on
//! "Is everything ready?" through the fixed `Target::ShareCheck`, which no
//! notification may carry.

use std::collections::HashMap;

use super::*;
use crate::notices::{TARGET_KEY, Target, target_of};

#[test]
fn only_the_sharing_window_may_ask_and_it_takes_nothing() {
    assert_eq!(
        crate::windows::only_window("sharing_show_check"),
        Some(Window::Sharing)
    );
    let src = include_str!("../turn_on.rs");
    let head = &src[src.find("pub fn sharing_show_check<").unwrap()..];
    let sig = &head[..head.find('{').unwrap()];
    assert!(sig.contains("(webview: tauri::Webview<R>)"), "{sig}");
    let body = &head[..head.find("\n}\n").unwrap()];
    let first = body
        .find("windows::require(&webview, Window::Sharing)")
        .unwrap();
    let open = body
        .find("crate::background::open(webview.app_handle(), crate::notices::Target::ShareCheck)")
        .unwrap();
    assert!(first < open);
    // It opens a page: nothing of the setup is called from it.
    for call in ["share_setup::", "connector_service::", "confirm::ask"] {
        assert!(!body.contains(call), "{call}");
    }
    let main: Value = serde_json::from_str(include_str!("../../capabilities/main.json")).unwrap();
    assert!(
        !main["permissions"]
            .to_string()
            .contains("allow-sharing-show-check")
    );
    let sharing: Value =
        serde_json::from_str(include_str!("../../capabilities/sharing.json")).unwrap();
    assert!(
        sharing["permissions"]
            .to_string()
            .contains("\"allow-sharing-show-check\"")
    );
}

#[test]
fn no_notification_may_carry_the_target() {
    let mut extra = HashMap::new();
    extra.insert(
        TARGET_KEY.to_owned(),
        serde_json::to_value(Target::ShareCheck).unwrap(),
    );
    assert_eq!(target_of(&extra), None);
    assert_eq!(
        serde_json::to_value(Target::ShareCheck).unwrap(),
        json!({"kind": "share_check"})
    );
}

/// Randy (Pro, #1773): the request is held while a question is open and
/// handed out once it closes, counted from its own request time (so the
/// watcher waits for it rather than dropping it), and forgotten only after
/// the watcher's bound, like Settings, Sharing.
#[test]
fn it_waits_while_a_system_question_is_open_and_is_handed_out_after() {
    use crate::background::{Background, Taken, held_back_by_a_question, open};
    use std::time::{Duration, Instant};
    use tauri::Manager as _;
    assert!(held_back_by_a_question(Some(&Target::ShareCheck)));
    let dir = tempfile::tempdir().unwrap();
    let app = tauri::test::mock_app();
    app.manage(Background::new(crate::settings::Store::open(dir.path())));
    let bg = app.state::<Background>();
    open(app.handle(), Target::ShareCheck);
    for _ in 0..3 {
        assert_eq!(bg.take_target_unless_asking(true), Taken::HeldBack);
    }
    // Its own request keeps the watcher waiting: not dropped while fresh.
    let now = Instant::now();
    assert!(!bg.drop_sharing_settings(Duration::from_mins(10), now));
    assert_eq!(
        bg.take_target_unless_asking(false),
        Taken::Target(Some(Target::ShareCheck))
    );
    assert_eq!(bg.take_target_unless_asking(false), Taken::Target(None));
    // Still open after the bound: forgotten, never opened much later.
    open(app.handle(), Target::ShareCheck);
    assert!(bg.drop_sharing_settings(
        Duration::from_mins(10),
        Instant::now() + Duration::from_mins(10)
    ));
    assert_eq!(bg.take_target_unless_asking(false), Taken::Target(None));
}

#[test]
fn box_setup_prompt_opens_its_screen_only_from_the_sharing_window() {
    assert_eq!(
        crate::windows::only_window("sharing_show_box_setup"),
        Some(Window::Sharing)
    );
    let src = include_str!("../turn_on.rs");
    let head = &src[src.find("pub fn sharing_show_box_setup<").unwrap()..];
    let body = &head[..head.find("\n}\n").unwrap()];
    assert!(body.contains("windows::require(&webview, Window::Sharing)"));
    assert!(body.contains("crate::notices::Target::BoxSetup"));
    for call in ["share_setup::", "connector_service::", "confirm::ask"] {
        assert!(!body.contains(call), "{call}");
    }
    let mut extra = HashMap::new();
    extra.insert(
        TARGET_KEY.to_owned(),
        serde_json::to_value(Target::BoxSetup).unwrap(),
    );
    assert_eq!(target_of(&extra), None);
    assert_eq!(
        serde_json::to_value(Target::BoxSetup).unwrap(),
        json!({"kind": "box_setup"})
    );
    let sharing: Value =
        serde_json::from_str(include_str!("../../capabilities/sharing.json")).unwrap();
    assert!(
        sharing["permissions"]
            .to_string()
            .contains("\"allow-sharing-show-box-setup\"")
    );
}
