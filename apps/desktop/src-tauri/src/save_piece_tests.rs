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
    assert_eq!(safe_file_name(&"x".repeat(200)).chars().count(), NAME_MAX);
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
