use super::*;

#[test]
fn suggested_name_is_plain_and_never_empty() {
    assert_eq!(safe_file_name("Your trip plan.txt"), "Your trip plan.txt");
    assert_eq!(safe_file_name("../../secret.txt"), "secret.txt");
    assert_eq!(
        safe_file_name("a/b\\c:d*e?f\"g<h>i|j"),
        "a b c d e f g h i j"
    );
    assert_eq!(safe_file_name("  ..  "), DEFAULT_NAME);
    assert_eq!(safe_file_name("bad\u{0}name"), "bad name");
    assert_eq!(
        safe_file_name("Café trip — 日本.txt"),
        "Café trip — 日本.txt"
    );
    assert_eq!(safe_file_name(&"x".repeat(200)).chars().count(), NAME_MAX);
    for (name, want) in [
        ("CON", "_CON"),
        ("con.txt", "_con.txt"),
        ("PRN", "_PRN"),
        ("AUX.txt", "_AUX.txt"),
        ("NUL", "_NUL"),
        ("COM1", "_COM1"),
        ("com9.log", "_com9.log"),
        ("LPT1", "_LPT1"),
        ("lpt9.txt", "_lpt9.txt"),
        ("COM10.txt", "COM10.txt"),
    ] {
        assert_eq!(safe_file_name(name), want, "{name}");
    }
}

#[test]
fn cancel_writes_nothing_and_says_nothing() {
    assert_eq!(save_to_chosen(None, "Day 1.").unwrap(), false);
}

#[test]
fn save_writes_the_chosen_path_and_a_failure_is_an_ipc_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("piece.txt");
    assert_eq!(save_to_chosen(Some(path.clone()), "Day 1.").unwrap(), true);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "Day 1.");
    assert_eq!(save_to_chosen(Some(path.clone()), "Day 2.").unwrap(), true);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "Day 2.");
    let folder = dir.path().join("folder");
    std::fs::create_dir(&folder).unwrap();
    let e = save_to_chosen(Some(folder), "Day 3.").unwrap_err();
    assert_eq!(serde_json::to_value(&e).unwrap()["code"], "save_failed");
}

#[test]
fn another_dialog_open_is_dialog_open_not_save_failed() {
    let e = dialog_open_error();
    assert_eq!(serde_json::to_value(&e).unwrap()["code"], "dialog_open");
}

#[cfg(unix)]
#[test]
fn a_chosen_symlink_is_written_through_to_its_target() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target.txt");
    std::fs::write(&target, "Old.").unwrap();
    let link = dir.path().join("chosen.txt");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert_eq!(save_to_chosen(Some(link.clone()), "New.").unwrap(), true);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "New.");
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}
