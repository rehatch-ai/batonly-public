//! The re-sign-in action (0.9.9 first patch, item 2539): after sharing is
//! set up the owner must be able to sign in again when the sharing sign-in
//! runs out. These tests drive the ran-out state with the `FakeSignIn`
//! stand-in and prove the first re-sign-in starts and the completion record
//! and every other completion guard stay untouched.

use std::fs;
use std::sync::Arc;

use tempfile::tempdir;

use super::*;
use crate::fake::{FakeFinder, FakeSignIn, FakeSkills, found_claude};

struct Harness {
    dir: tempfile::TempDir,
    sign_in: Arc<FakeSignIn>,
    setup: SetupOnce,
}

impl Harness {
    fn new(sign_in: SignInState) -> Self {
        let dir = tempdir().expect("temp dir");
        let finder = Arc::new(FakeFinder::new(Some(found_claude("2.1.358"))));
        let skills = Arc::new(FakeSkills::off(&[], dir.path().join("switched-on")));
        let sign_in = Arc::new(FakeSignIn::new(sign_in));
        let setup = SetupOnce::new(
            dir.path().to_path_buf(),
            finder as Arc<dyn AgentFinder>,
            skills as Arc<dyn SetupSkills>,
            Arc::clone(&sign_in) as Arc<dyn SignIn>,
        );
        Self {
            dir,
            sign_in,
            setup,
        }
    }

    fn complete(&self) {
        self.setup
            .set_accepted(true, SHARING_STEP_WORDS_VERSION)
            .expect("accept");
        let done = self.setup.continue_setup().expect("continue");
        assert!(done.complete);
    }

    /// A fresh flow over the same folder, as a restart would see, with a new
    /// sign-in stand-in holding `state` (a sharing sign-in that "ran out"
    /// reads as `SignedOut`).
    fn reopen(
        &self,
        state: SignInState,
    ) -> (SetupOnce, Arc<FakeFinder>, Arc<FakeSkills>, Arc<FakeSignIn>) {
        let finder = Arc::new(FakeFinder::new(Some(found_claude("2.1.358"))));
        let skills = Arc::new(FakeSkills::off(&[], self.dir.path().join("other")));
        let sign_in = Arc::new(FakeSignIn::new(state));
        let setup = SetupOnce::new(
            self.dir.path().to_path_buf(),
            Arc::clone(&finder) as Arc<dyn AgentFinder>,
            Arc::clone(&skills) as Arc<dyn SetupSkills>,
            Arc::clone(&sign_in) as Arc<dyn SignIn>,
        );
        (setup, finder, skills, sign_in)
    }
}

#[test]
fn the_first_re_sign_in_after_the_sign_in_ran_out_starts_and_succeeds() {
    let h = Harness::new(SignInState::SignedIn);
    h.complete();
    let record_path = h.dir.path().join(SETUP_RECORD_FILE);
    let before = fs::read(&record_path).expect("record readable");

    // A restart: the saved record is complete, but the sharing sign-in is now
    // unusable (Expired reads as SignedOut through the stand-in).
    let (setup, finder, skills, sign_in) = h.reopen(SignInState::SignedOut);
    assert!(setup.view().complete);
    assert_eq!(finder.calls(), 0);
    assert_eq!(skills.list_calls(), 0);
    assert_eq!(sign_in.state_calls(), 0);

    // The one-time sign-in still refuses once setup is complete: the
    // completion guard is intact and re-sign-in does not reuse it.
    assert_eq!(
        setup.start_sign_in().unwrap_err().code(),
        "already_complete"
    );

    // The first re-sign-in starts the sign-in again and succeeds.
    let view = setup.re_sign_in().expect("re-sign-in");
    assert!(view.complete, "{view:?}");
    assert_eq!(sign_in.starts(), 1);
    assert_eq!(sign_in.state_calls(), 1);

    // Only the sign-in was asked; the finder and skills were never run, and
    // the completion record is byte-identical (no setup step re-opened, no
    // program or sign-in value written).
    assert_eq!(finder.calls(), 0);
    assert_eq!(skills.list_calls(), 0);
    assert_eq!(skills.folder_calls(), 0);
    assert_eq!(fs::read(&record_path).expect("record readable"), before);

    // Every other mutating action still refuses: the completion guards are
    // untouched by re-sign-in.
    assert_eq!(
        setup.set_accepted(true, 1).unwrap_err().code(),
        "already_complete"
    );
    assert_eq!(
        setup.set_skill("notes", true).unwrap_err().code(),
        "already_complete"
    );
    assert!(setup.continue_setup().expect("continue no-op").complete);
}

#[test]
fn re_sign_in_leaves_an_already_usable_sign_in_alone() {
    let h = Harness::new(SignInState::SignedIn);
    h.complete();
    let (setup, _, _, sign_in) = h.reopen(SignInState::SignedIn);
    let view = setup.re_sign_in().expect("re-sign-in");
    assert!(view.complete);
    assert_eq!(sign_in.starts(), 0);
}

#[test]
fn re_sign_in_falls_back_to_the_normal_sign_in_when_setup_is_not_complete() {
    let h = Harness::new(SignInState::SignedOut);
    let view = h.setup.re_sign_in().expect("re-sign-in");
    assert!(!view.complete);
    // The start went through the SignIn interface (the normal one-time path).
    assert_eq!(h.sign_in.starts(), 1);
    assert_eq!(h.setup.view().sign_in.state, Some(SignInState::SignedIn));
}

#[test]
fn a_failed_re_sign_in_reports_and_touches_nothing() {
    let h = Harness::new(SignInState::SignedIn);
    h.complete();
    let record_path = h.dir.path().join(SETUP_RECORD_FILE);
    let before = fs::read(&record_path).expect("record readable");
    let (setup, _, _, sign_in) = h.reopen(SignInState::SignedOut);
    sign_in.set_start_result(Err(SignInError::Unavailable("no box".into())));
    assert_eq!(setup.re_sign_in().unwrap_err().code(), "sign_in_failed");
    assert_eq!(fs::read(&record_path).expect("record readable"), before);
    assert!(setup.view().complete);
}
