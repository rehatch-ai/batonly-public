//! C60 PR 5 (#1461): the commands of what is kept for later are put away.
//! AI billing (`billing.rs`), the spending limit per task (`key_limits.rs`),
//! the starter's pay-instead and automatic pay (`starter.rs`) and the
//! own-device marks stay compiled and keep their own tests, but are not in
//! `generate_handler!`, not in `APP_COMMANDS` and granted by no window's
//! capability file, so no screen can call them.

use crate::app_commands::APP_COMMANDS;

/// Put away by C60 PR 5: each is still a `#[tauri::command]` in its file.
const PUT_AWAY: &[(&str, &str)] = &[
    ("billing.rs", "ai_billing_open_keys_page"),
    ("billing.rs", "ai_billing_open_settings_page"),
    ("billing.rs", "ai_billing_remove"),
    ("billing.rs", "ai_billing_save"),
    ("billing.rs", "ai_billing_status"),
    ("billing.rs", "ai_billing_test"),
    ("starter.rs", "auto_pay"),
    ("key_limits.rs", "key_limits"),
    ("lib.rs", "mark_own_device"),
    ("key_limits.rs", "preview_key_limits"),
    ("starter.rs", "send_again_you_pay"),
    ("starter.rs", "set_auto_pay"),
    ("key_limits.rs", "set_key_limits"),
    ("lib.rs", "unmark_own_device"),
];

fn source(file: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join(file);
    std::fs::read_to_string(p).unwrap()
}

/// The handler list in `lib.rs`, one command per line.
fn registered() -> Vec<String> {
    let lib = source("lib.rs");
    let list = lib
        .split("generate_handler![")
        .nth(1)
        .and_then(|s| s.split(']').next())
        .unwrap();
    list.split(',')
        .map(|c| c.trim().rsplit("::").next().unwrap().to_owned())
        .filter(|c| !c.is_empty())
        .collect()
}

#[test]
fn no_put_away_command_is_registered_or_listed() {
    let registered = registered();
    for (_, command) in PUT_AWAY {
        assert!(
            !registered.iter().any(|c| c == command),
            "{command} is registered"
        );
        assert!(
            !APP_COMMANDS.contains(command),
            "{command} is in APP_COMMANDS"
        );
    }
}

#[test]
fn no_window_is_granted_a_put_away_command() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("capabilities");
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        for (_, command) in PUT_AWAY {
            let permission = format!("\"allow-{}\"", command.replace('_', "-"));
            assert!(
                !text.contains(&permission),
                "{} grants {command}",
                path.display()
            );
        }
    }
}

#[test]
fn each_put_away_command_is_still_in_its_file() {
    for (file, command) in PUT_AWAY {
        let src = source(file);
        let at = src
            .find(&format!("fn {command}("))
            .unwrap_or_else(|| panic!("fn {command} not found in {file}"));
        let before = &src[..at];
        let attrs = &before[before.rfind("\n\n").unwrap_or(0)..];
        assert!(
            attrs.contains("#[tauri::command]"),
            "{command} is no longer a command"
        );
        assert!(
            attrs.contains("C60 (#1461): put away"),
            "{command} has no put-away note"
        );
    }
}
