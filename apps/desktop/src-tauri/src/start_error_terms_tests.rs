//! The Beta Terms refusal an older connector writes after a new acceptance at restart (`terms::NOT_AGREED`) reaches
//! the screen as `connector_needs_update`, only the code.

use super::*;

const NOW: i64 = 1_797_100_300_000;

fn at(offset_s: i64, rest: &str) -> String {
    let ts = Timestamp::from_unix_millis(NOW + offset_s * 1000);
    format!("{ts} {rest}")
}

fn refused_at(dir: &std::path::Path, offset_s: i64) {
    let cdir = batonly_connector::daemon::connector_dir(dir);
    std::fs::create_dir_all(&cdir).unwrap();
    let secs = (NOW + offset_s * 1000) / 1000;
    std::fs::write(
        cdir.join(batonly_connector::terms::REFUSED_FILE),
        secs.to_string(),
    )
    .unwrap();
}

fn write_log(dir: &std::path::Path, lines: &[String]) {
    let log = batonly_connector::service::log_path(dir);
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    let mut text = lines.join("\n");
    text.push('\n');
    std::fs::write(log, text).unwrap();
}

/// The old connector wrote the refusal without a timestamp or `error: `, and kept its time in `terms-refused-at`.
/// After the new Beta Terms are accepted and the service restarts, that line reaches the screen as one code, and a
/// press of "Turn sharing on" does not hide it while the old connector keeps refusing. The standalone connector's
/// timestamped forms count for the whole hour the connector waits before writing it again.
#[test]
fn an_old_connectors_terms_refusal_after_a_restart_is_connector_needs_update() {
    let d = tempfile::tempdir().unwrap();
    write_log(d.path(), &[batonly_connector::terms::NOT_AGREED.to_owned()]);
    refused_at(d.path(), -50);
    let (e, text) = start_error_in(d.path(), NOW).unwrap();
    assert_eq!(e.code, "connector_needs_update");
    assert_eq!(
        serde_json::to_value(&e).unwrap(),
        serde_json::json!({"code": "connector_needs_update"})
    );
    assert_eq!(text, batonly_connector::terms::NOT_AGREED);
    batonly_connector::daemon::keychain_denied::note_start(d.path(), NOW - 10_000);
    assert_eq!(
        start_error_in(d.path(), NOW).unwrap().0.code,
        "connector_needs_update"
    );
    for line in [
        at(-1800, batonly_connector::terms::NOT_AGREED),
        at(
            -3500,
            &format!("error: {}", batonly_connector::terms::NOT_AGREED),
        ),
    ] {
        let t = tempfile::tempdir().unwrap();
        write_log(t.path(), &[line]);
        refused_at(t.path(), -3500);
        assert_eq!(
            start_error_in(t.path(), NOW).unwrap().0.code,
            "connector_needs_update"
        );
    }
}

/// A line with no fresh `terms-refused-at` record is old news and ignored, and the newest line wins.
#[test]
fn a_stale_or_unrecorded_terms_refusal_is_not_taken_and_the_newest_line_wins() {
    let d = tempfile::tempdir().unwrap();
    write_log(d.path(), &[batonly_connector::terms::NOT_AGREED.to_owned()]);
    assert!(start_error_in(d.path(), NOW).is_none());

    let stale = tempfile::tempdir().unwrap();
    write_log(
        stale.path(),
        &[batonly_connector::terms::NOT_AGREED.to_owned()],
    );
    refused_at(stale.path(), -4000);
    assert!(start_error_in(stale.path(), NOW).is_none());

    let newer_error = tempfile::tempdir().unwrap();
    write_log(
        newer_error.path(),
        &[
            batonly_connector::terms::NOT_AGREED.to_owned(),
            at(-5, "error: something else went wrong"),
        ],
    );
    refused_at(newer_error.path(), -50);
    assert_eq!(
        start_error_in(newer_error.path(), NOW).unwrap().0.code,
        "other"
    );

    let newer_terms = tempfile::tempdir().unwrap();
    write_log(
        newer_terms.path(),
        &[
            at(-50, "error: something else went wrong"),
            batonly_connector::terms::NOT_AGREED.to_owned(),
        ],
    );
    refused_at(newer_terms.path(), -5);
    assert_eq!(
        start_error_in(newer_terms.path(), NOW).unwrap().0.code,
        "connector_needs_update"
    );
}
