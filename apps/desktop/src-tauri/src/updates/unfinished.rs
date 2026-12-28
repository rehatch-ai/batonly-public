//! An install that ended without installing (Windows, standard user).
//!
//! On Windows the updater plugin hands the downloaded installer to the
//! system (`ShellExecuteW`) and ends this process (`std::process::exit(0)`)
//! at once, so the app is gone while Windows asks an administrator for
//! approval, and never sees the installer's exit code. When nobody approves,
//! the installer ends (error 1602, "cancelled by the user") and the old
//! version is still the one installed.
//!
//! So the app leaves a note before it starts the installer: the version it
//! is running. The next start reads the note and takes it away. A start that
//! finds the same version running takes the update as not installed
//! ([`decide`]), and raises [`super::Notice::NotInstalled`]. Nothing here
//! installs, elevates or retries anything.
//!
//! Known limit: a start of the old version while the approval prompt is still
//! waiting (or after a crash between the note and the installer) also finds
//! the same version, and says so even if the update is approved later.
//!
//! The decision and the note work on every platform (and are tested on
//! every platform); only the call that writes the note is made on Windows.

use std::path::Path;

/// The installer's exit code for "cancelled by the user" (`ERROR_INSTALL_USEREXIT`).
pub const INSTALL_CANCELLED: i32 = 1602;

/// What an install that has ended came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The new version is installed.
    Installed,
    /// Not installed, and nothing was changed: the installer was cancelled
    /// (1602), or the version is the same after the approval prompt.
    NotInstalled,
    /// The installer ended with some other error: its own words, not this
    /// one's.
    Failed,
    /// Nothing is known (no exit code, no version).
    Unknown,
}

/// What an ended install came to, from the installer's exit code (when it
/// is known) and whether the running version changed (when it is known).
#[must_use]
pub const fn decide(exit_code: Option<i32>, version_changed: Option<bool>) -> Outcome {
    match (exit_code, version_changed) {
        (Some(INSTALL_CANCELLED), _) | (Some(0) | None, Some(false)) => Outcome::NotInstalled,
        (Some(0) | None, Some(true)) | (Some(0), None) => Outcome::Installed,
        (Some(_), _) => Outcome::Failed,
        (None, None) => Outcome::Unknown,
    }
}

/// The note kept in the data directory between the install and the next start.
const NOTE: &str = "update-started.note";

/// Leave the note: this version is about to be replaced. A write that fails
/// is only logged: the update still goes ahead, without the later message.
pub fn note_started(dir: &Path, running: &str) {
    let written =
        std::fs::create_dir_all(dir).and_then(|()| std::fs::write(dir.join(NOTE), running));
    if let Err(e) = written {
        batonly_core::elog!("batonly: the update note was not written: {e}");
    }
}

/// Take the note away (an install that came back with an error of its own,
/// so no start follows it).
pub fn forget(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(NOTE));
}

/// At start: read and remove the note, and say what the install came to.
/// `None`: there was no note (nothing was started).
#[must_use]
pub fn after_start(dir: &Path, running: &str) -> Option<Outcome> {
    let path = dir.join(NOTE);
    let before = read_note(&path)?;
    let _ = std::fs::remove_file(&path);
    Some(decide(None, Some(before.trim() != running)))
}

/// The note's words: at most [`NOTE_MAX`] bytes are read, whatever the file is.
fn read_note(path: &Path) -> Option<String> {
    use std::io::Read as _;
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(NOTE_MAX)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// The most of the note that is read (a version is far shorter).
const NOTE_MAX: u64 = 64;

#[cfg(test)]
mod tests {
    use super::{INSTALL_CANCELLED, Outcome, after_start, decide, forget, note_started};

    #[test]
    fn exit_code_1602_is_not_installed_whatever_the_version() {
        assert_eq!(INSTALL_CANCELLED, 1602);
        for changed in [None, Some(false), Some(true)] {
            assert_eq!(decide(Some(1602), changed), Outcome::NotInstalled);
        }
    }

    #[test]
    fn exit_code_0_is_installed_unless_the_version_did_not_change() {
        assert_eq!(decide(Some(0), None), Outcome::Installed);
        assert_eq!(decide(Some(0), Some(true)), Outcome::Installed);
        assert_eq!(decide(Some(0), Some(false)), Outcome::NotInstalled);
    }

    #[test]
    fn another_exit_code_is_a_failure_of_its_own() {
        for code in [1, 2, 5, 1603, -1] {
            assert_eq!(decide(Some(code), None), Outcome::Failed);
            assert_eq!(decide(Some(code), Some(false)), Outcome::Failed);
        }
    }

    #[test]
    fn no_exit_code_goes_by_the_version_and_otherwise_is_unknown() {
        assert_eq!(decide(None, Some(false)), Outcome::NotInstalled);
        assert_eq!(decide(None, Some(true)), Outcome::Installed);
        assert_eq!(decide(None, None), Outcome::Unknown);
    }

    #[test]
    fn the_next_start_tells_a_changed_version_from_the_same_one() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(after_start(dir.path(), "0.9.3"), None);
        note_started(dir.path(), "0.9.3");
        assert_eq!(
            after_start(dir.path(), "0.9.3"),
            Some(Outcome::NotInstalled)
        );
        // The note counts for one start only.
        assert_eq!(after_start(dir.path(), "0.9.3"), None);
        note_started(dir.path(), "0.9.3");
        assert_eq!(after_start(dir.path(), "0.9.4"), Some(Outcome::Installed));
    }

    #[test]
    fn a_large_note_is_read_only_in_part() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(super::NOTE), "x".repeat(1_000_000)).unwrap();
        assert_eq!(after_start(dir.path(), "0.9.3"), Some(Outcome::Installed));
        assert_eq!(super::read_note(&dir.path().join(super::NOTE)), None);
    }

    #[test]
    fn a_forgotten_note_says_nothing() {
        let dir = tempfile::tempdir().unwrap();
        note_started(dir.path(), "0.9.3");
        forget(dir.path());
        assert_eq!(after_start(dir.path(), "0.9.3"), None);
    }
}
