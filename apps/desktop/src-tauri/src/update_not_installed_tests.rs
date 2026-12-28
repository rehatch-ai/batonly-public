//! `update_not_installed`: the notice for an update the Windows installer
//! ended without installing reaches the window as a code, with no text
//! of the backend's own (the words are the window's, shown as text).

use crate::{UpdateStatusView, updates};

#[test]
fn the_not_installed_notice_reaches_the_window_as_a_bare_code() {
    let mut status = updates::Status::default();
    status.notices.push(updates::Notice::NotInstalled);
    let json = serde_json::to_value(UpdateStatusView::from(status)).unwrap();
    assert_eq!(json["notices"].as_array().unwrap().len(), 1);
    assert_eq!(json["notices"][0]["code"], "update_not_installed");
    assert!(
        json["notices"][0]["params"]
            .as_object()
            .is_none_or(serde_json::Map::is_empty)
    );
}
