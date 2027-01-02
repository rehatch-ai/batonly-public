use std::fs;
use std::sync::Arc;

use tempfile::tempdir;

use super::*;
use crate::fake::{FakeFinder, FakeSignIn, FakeSkills, folder_names, found_claude};

struct Harness {
    dir: tempfile::TempDir,
    finder: Arc<FakeFinder>,
    skills: Arc<FakeSkills>,
    sign_in: Arc<FakeSignIn>,
    setup: SetupOnce,
}

impl Harness {
    fn new(agent: Option<FoundAgent>, skill_names: &[&str], sign_in: SignInState) -> Self {
        let dir = tempdir().expect("temp dir");
        let finder = Arc::new(FakeFinder::new(agent));
        let skills = Arc::new(FakeSkills::off(skill_names, dir.path().join("switched-on")));
        let sign_in = Arc::new(FakeSignIn::new(sign_in));
        let setup = SetupOnce::new(
            dir.path().to_path_buf(),
            Arc::clone(&finder) as Arc<dyn AgentFinder>,
            Arc::clone(&skills) as Arc<dyn SetupSkills>,
            Arc::clone(&sign_in) as Arc<dyn SignIn>,
        );
        Self {
            dir,
            finder,
            skills,
            sign_in,
            setup,
        }
    }

    fn ready(&self) {
        let view = self
            .setup
            .set_accepted(true, SHARING_STEP_WORDS_VERSION)
            .expect("accept");
        assert!(!view.complete);
        self.sign_in.set_state(SignInState::SignedIn);
    }
}

#[test]
fn the_approved_sharing_words_and_tick_are_exact() {
    assert_eq!(
        SHARING_STEP_WORDS,
        "Your agent works for your friend on your computer, in a closed-off space, using your sign-in. A friend's task can get to the sign-in your agent uses and might use your account's connections. Share only with someone you trust. A personal subscription is meant for your own use."
    );
    assert_eq!(SHARING_STEP_TICK, "I understand, and I choose to share.");
    assert_eq!(SHARING_STEP_WORDS_VERSION, 2);
}

#[test]
fn setup_is_off_by_default_and_only_switched_on_skills_are_copied() {
    let h = Harness::new(
        Some(found_claude("2.1.358")),
        &["calendar", "notes"],
        SignInState::SignedOut,
    );
    let view = h.setup.view();
    assert!(!view.complete);
    assert_eq!(
        view.agent.as_ref().map(|a| a.kind),
        Some(AgentKind::ClaudeCode)
    );
    assert_eq!(view.skills.len(), 2);
    assert!(view.skills.iter().all(|skill| !skill.enabled));
    assert_eq!(
        view.blockers,
        vec![Blocker::NotAccepted, Blocker::SignInRequired]
    );
    assert!(!view.can_continue);

    // Switch only "notes" on; "calendar" stays off.
    let view = h.setup.set_skill("notes", true).expect("switch on");
    let notes = view.skills.iter().find(|s| s.name == "notes").unwrap();
    assert!(notes.enabled);
    let calendar = view.skills.iter().find(|s| s.name == "calendar").unwrap();
    assert!(!calendar.enabled);

    h.ready();
    let view = h.setup.view();
    assert!(view.can_continue, "{view:?}");
    assert_eq!(view.blockers, Vec::<Blocker>::new());

    let done = h.setup.continue_setup().expect("continue");
    assert!(done.complete);
    assert!(!done.can_continue);
    assert_eq!(done.blockers, Vec::<Blocker>::new());
    assert_eq!(
        done.completed.as_ref().map(|c| c.agent),
        Some(AgentKind::ClaudeCode)
    );
    assert_eq!(h.skills.folder_calls(), 1);
    let folder = h.dir.path().join("switched-on");
    assert_eq!(folder_names(&folder).unwrap(), vec!["notes"]);

    // The record holds the exact accepted words and tick, and no sign-in value.
    let raw = fs::read_to_string(h.dir.path().join(SETUP_RECORD_FILE)).unwrap();
    assert!(raw.contains(SHARING_STEP_WORDS));
    assert!(raw.contains(SHARING_STEP_TICK));
    assert!(!raw.contains(h.sign_in.token()));
}

// Phase 3 box setup is supported on macOS and Linux only; Windows is not a
// supported box host (`/opt/...` is not an absolute program path there).
#[cfg(unix)]
#[test]
fn the_completion_record_keeps_the_selected_program() {
    let h = Harness::new(Some(found_claude("2.1.358")), &[], SignInState::SignedIn);
    // Rebuild the flow's finder with a program path.
    let fake = FakeFinder::new(Some(found_claude("2.1.358")))
        .with_program(AgentKind::ClaudeCode, "/opt/agents/claude");
    let setup = SetupOnce::new(
        h.dir.path().to_path_buf(),
        Arc::new(fake) as Arc<dyn AgentFinder>,
        Arc::clone(&h.skills) as Arc<dyn SetupSkills>,
        Arc::clone(&h.sign_in) as Arc<dyn SignIn>,
    );
    setup
        .set_accepted(true, SHARING_STEP_WORDS_VERSION)
        .unwrap();
    setup.continue_setup().unwrap();
    let raw = fs::read_to_string(h.dir.path().join(SETUP_RECORD_FILE)).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["program"], "/opt/agents/claude");
}

#[cfg(unix)]
#[test]
fn a_legacy_record_reads_as_needing_finish_and_continue_rewrites_program_keeping_sharing() {
    let h = Harness::new(Some(found_claude("2.1.358")), &[], SignInState::SignedIn);
    let sharing = h
        .dir
        .path()
        .join("sharing")
        .join("claude-code")
        .join("owner");
    fs::create_dir_all(&sharing).unwrap();
    fs::write(sharing.join("signin-marker"), b"kept").unwrap();
    let legacy = serde_json::json!({
        "version": SETUP_RECORD_VERSION,
        "completed": true,
        "agent": "claude-code",
        "agent_version": "2.1.358",
        "words_version": SHARING_STEP_WORDS_VERSION,
        "words": SHARING_STEP_WORDS,
        "tick": SHARING_STEP_TICK,
    });
    let record_path = h.dir.path().join(SETUP_RECORD_FILE);
    fs::write(&record_path, legacy.to_string()).unwrap();
    let starts = h.sign_in.starts();

    // The old record is readable as legacy (prior consent kept), but not
    // complete for boxed use: Continue is available again without sign-in.
    let view = h.setup.view();
    assert!(!view.complete, "{view:?}");
    assert!(view.completed.is_none());
    assert!(view.accepted, "{view:?}");
    assert!(view.can_continue, "{view:?}");
    assert_eq!(view.blockers, Vec::<Blocker>::new());
    assert_eq!(h.sign_in.starts(), starts);

    // Continue rewrites the record with the finder's program and does not
    // touch the existing sharing sign-in folder or start sign-in again.
    let done = h.setup.continue_setup().expect("continue legacy");
    assert!(done.complete, "{done:?}");
    assert_eq!(h.sign_in.starts(), starts);
    assert_eq!(fs::read(sharing.join("signin-marker")).unwrap(), b"kept");
    let raw = fs::read_to_string(&record_path).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert!(
        v["program"]
            .as_str()
            .is_some_and(|p| std::path::Path::new(p).is_absolute())
    );
    let reopened = SetupOnce::new(
        h.dir.path().to_path_buf(),
        Arc::new(FakeFinder::new(Some(found_claude("2.1.358")))) as Arc<dyn AgentFinder>,
        Arc::clone(&h.skills) as Arc<dyn SetupSkills>,
        Arc::clone(&h.sign_in) as Arc<dyn SignIn>,
    );
    assert!(reopened.view().complete);
}

#[test]
fn continue_refuses_to_write_a_record_without_a_program() {
    let h = Harness::new(Some(found_claude("2.1.358")), &[], SignInState::SignedIn);
    h.finder.clear_program();
    h.setup
        .set_accepted(true, SHARING_STEP_WORDS_VERSION)
        .unwrap();
    assert_eq!(
        h.setup.continue_setup().unwrap_err().code(),
        "program_missing"
    );
    assert!(!h.dir.path().join(SETUP_RECORD_FILE).exists());
}

#[test]
fn continue_gating_exposes_each_missing_step_and_refuses_it() {
    // No agent installed.
    let h = Harness::new(None, &[], SignInState::SignedOut);
    let view = h.setup.view();
    assert_eq!(view.blockers, vec![Blocker::NoAgent, Blocker::NotAccepted]);
    assert!(!view.can_continue);
    assert_eq!(h.setup.continue_setup().unwrap_err().code(), "no_agent");
    h.finder.set(Ok(Some(FoundAgent {
        kind: AgentKind::Codex,
        version: Some("0.1.0".into()),
        supported: false,
    })));
    let view = h.setup.view();
    assert_eq!(
        view.blockers,
        vec![Blocker::AgentNotSupported, Blocker::NotAccepted]
    );
    assert_eq!(
        h.setup.continue_setup().unwrap_err().code(),
        "agent_not_supported"
    );

    // Finder failure.
    h.finder.set(Err(FindError::Unavailable("fake".into())));
    let view = h.setup.view();
    assert_eq!(view.find_error.map(|e| e.code), Some("find_failed"));
    assert_eq!(
        view.blockers,
        vec![Blocker::FindFailed, Blocker::NotAccepted]
    );
    assert_eq!(h.setup.continue_setup().unwrap_err().code(), "find_failed");

    // Skills list failure.
    let h = Harness::new(
        Some(found_claude("2.1.358")),
        &["notes"],
        SignInState::SignedOut,
    );
    h.skills.fail_list();
    h.setup
        .set_accepted(true, SHARING_STEP_WORDS_VERSION)
        .unwrap();
    let view = h.setup.view();
    assert_eq!(view.skills_error.map(|e| e.code), Some("skills_failed"));
    assert!(view.blockers.contains(&Blocker::SkillsFailed));
    assert!(view.blockers.contains(&Blocker::SignInRequired));
    assert!(!view.can_continue);
    assert_eq!(
        h.setup.continue_setup().unwrap_err().code(),
        "skills_failed"
    );

    // Sign-in state failure.
    let h = Harness::new(
        Some(found_claude("2.1.358")),
        &["notes"],
        SignInState::SignedOut,
    );
    h.sign_in.fail_state(SignInError::NoRealBox);
    h.setup
        .set_accepted(true, SHARING_STEP_WORDS_VERSION)
        .unwrap();
    let view = h.setup.view();
    assert_eq!(view.sign_in.error.map(|e| e.code), Some("no_real_box"));
    assert!(view.blockers.contains(&Blocker::SignInFailed));
    assert!(!view.can_continue);
    assert_eq!(h.setup.continue_setup().unwrap_err().code(), "no_real_box");

    // Not ticked.
    let h = Harness::new(
        Some(found_claude("2.1.358")),
        &["notes"],
        SignInState::SignedIn,
    );
    let view = h.setup.view();
    assert_eq!(view.blockers, vec![Blocker::NotAccepted]);
    assert_eq!(h.setup.continue_setup().unwrap_err().code(), "not_accepted");

    // Not signed in yet.
    let h = Harness::new(
        Some(found_claude("2.1.358")),
        &["notes"],
        SignInState::SignedOut,
    );
    h.setup
        .set_accepted(true, SHARING_STEP_WORDS_VERSION)
        .unwrap();
    let view = h.setup.view();
    assert_eq!(view.blockers, vec![Blocker::SignInRequired]);
    assert_eq!(
        h.setup.continue_setup().unwrap_err().code(),
        "sign_in_required"
    );

    // Wrong words version is refused and leaves acceptance off.
    let h = Harness::new(
        Some(found_claude("2.1.358")),
        &["notes"],
        SignInState::SignedOut,
    );
    assert_eq!(
        h.setup.set_accepted(true, 99).unwrap_err().code(),
        "words_changed"
    );
    assert!(!h.setup.view().accepted);

    // All steps done: Continue is open.
    let h = Harness::new(
        Some(found_claude("2.1.358")),
        &["notes"],
        SignInState::SignedIn,
    );
    let view = h
        .setup
        .set_accepted(true, SHARING_STEP_WORDS_VERSION)
        .unwrap();
    assert!(view.can_continue);
    assert_eq!(view.blockers, Vec::<Blocker>::new());
    assert!(h.setup.continue_setup().unwrap().complete);
}

#[test]
fn one_time_sign_in_goes_through_the_interface_and_never_reads_or_stores_it() {
    let h = Harness::new(
        Some(found_claude("2.1.358")),
        &["notes"],
        SignInState::SignedOut,
    );
    let view = h.setup.start_sign_in().expect("start sign-in");
    assert_eq!(view.sign_in.state, Some(SignInState::SignedIn));
    assert_eq!(h.sign_in.starts(), 1);
    assert!(!h.setup.view().complete);

    // A sign-in already done or under way is not started again.
    h.setup
        .start_sign_in()
        .expect("no second start when signed in");
    assert_eq!(h.sign_in.starts(), 1);

    let signing_in = Harness::new(Some(found_claude("2.1.358")), &[], SignInState::SigningIn);
    signing_in.setup.start_sign_in().expect("under way");
    assert_eq!(signing_in.sign_in.starts(), 0);

    let attention = Harness::new(
        Some(found_claude("2.1.358")),
        &[],
        SignInState::NeedsAttention,
    );
    attention
        .sign_in
        .set_start_result(Ok(SignInState::SigningIn));
    let view = attention.setup.start_sign_in().expect("needs attention");
    assert_eq!(view.sign_in.state, Some(SignInState::SigningIn));
    assert_eq!(attention.sign_in.starts(), 1);

    // A failed start is reported, not stored.
    let failed = Harness::new(Some(found_claude("2.1.358")), &[], SignInState::SignedOut);
    failed
        .sign_in
        .set_start_result(Err(SignInError::Unavailable("no box".into())));
    assert_eq!(
        failed.setup.start_sign_in().unwrap_err().code(),
        "sign_in_failed"
    );
    let raw = fs::read_to_string(failed.dir.path().join(SETUP_RECORD_FILE));
    assert!(raw.is_err());

    // The state view never carries the planted token anywhere.
    let json = serde_json::to_string(&h.setup.view()).unwrap();
    assert!(!json.contains(h.sign_in.token()));
}

#[test]
fn no_real_box_is_surfaced_from_sign_in() {
    let h = Harness::new(Some(found_claude("2.1.358")), &[], SignInState::SignedOut);
    h.sign_in.set_start_result(Err(SignInError::NoRealBox));
    assert_eq!(h.setup.start_sign_in().unwrap_err().code(), "no_real_box");
    let view = h.setup.view();
    assert!(!view.can_continue);
}

#[test]
fn skill_switch_errors_are_reported_and_change_nothing() {
    let h = Harness::new(
        Some(found_claude("2.1.358")),
        &["notes"],
        SignInState::SignedOut,
    );
    h.skills.fail_set();
    assert_eq!(
        h.setup.set_skill("notes", true).unwrap_err().code(),
        "skill_failed"
    );
    assert!(!h.setup.view().skills[0].enabled);
    // Unknown skill.
    let h = Harness::new(
        Some(found_claude("2.1.358")),
        &["notes"],
        SignInState::SignedOut,
    );
    assert_eq!(
        h.setup.set_skill("missing", true).unwrap_err().code(),
        "skill_failed"
    );
}

#[test]
fn completed_setup_only_rechecks_its_saved_program() {
    let h = Harness::new(
        Some(found_claude("2.1.358")),
        &["notes"],
        SignInState::SignedIn,
    );
    h.setup
        .set_accepted(true, SHARING_STEP_WORDS_VERSION)
        .unwrap();
    let done = h.setup.continue_setup().unwrap();
    assert!(done.complete);

    // A new service over the same folder returns the completed view without
    // searching PATH or opening skills or sign-in.
    let finder = Arc::new(FakeFinder::new(Some(found_claude("2.1.358"))));
    let skills = Arc::new(FakeSkills::off(&["notes"], h.dir.path().join("other")));
    let sign_in = Arc::new(FakeSignIn::new(SignInState::SignedOut));
    let reopened = SetupOnce::new(
        h.dir.path().to_path_buf(),
        Arc::clone(&finder) as Arc<dyn AgentFinder>,
        Arc::clone(&skills) as Arc<dyn SetupSkills>,
        Arc::clone(&sign_in) as Arc<dyn SignIn>,
    );
    let view = reopened.view();
    assert!(view.complete);
    assert!(!view.can_continue);
    assert_eq!(view.blockers, Vec::<Blocker>::new());
    assert_eq!(
        view.completed.as_ref().and_then(|c| c.version.as_deref()),
        Some("2.1.358")
    );
    assert_eq!(finder.calls(), 0);
    assert_eq!(skills.list_calls(), 0);
    assert_eq!(skills.folder_calls(), 0);
    assert_eq!(sign_in.state_calls(), 0);

    // Continue is a no-op afterwards and every mutating action is refused.
    let again = reopened.continue_setup().unwrap();
    assert!(again.complete);
    assert_eq!(finder.calls(), 0);
    assert_eq!(skills.folder_calls(), 0);
    assert_eq!(
        reopened
            .set_accepted(true, SHARING_STEP_WORDS_VERSION)
            .unwrap_err()
            .code(),
        "already_complete"
    );
    assert_eq!(
        reopened.set_skill("notes", true).unwrap_err().code(),
        "already_complete"
    );
    assert_eq!(
        reopened.start_sign_in().unwrap_err().code(),
        "already_complete"
    );
}

#[cfg(unix)]
#[test]
fn the_completion_record_is_owner_only() {
    use std::os::unix::fs::PermissionsExt as _;
    let h = Harness::new(Some(found_claude("2.1.358")), &[], SignInState::SignedIn);
    h.setup
        .set_accepted(true, SHARING_STEP_WORDS_VERSION)
        .unwrap();
    h.setup.continue_setup().unwrap();
    let meta = fs::metadata(h.dir.path().join(SETUP_RECORD_FILE)).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
}

#[test]
fn a_broken_or_linked_record_is_refused_not_trusted() {
    let h = Harness::new(Some(found_claude("2.1.358")), &[], SignInState::SignedIn);
    h.setup
        .set_accepted(true, SHARING_STEP_WORDS_VERSION)
        .unwrap();
    h.setup.continue_setup().unwrap();
    let path = h.dir.path().join(SETUP_RECORD_FILE);

    // Wrong words version in the file reads as not complete.
    let mut value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    value["words_version"] = serde_json::json!(99);
    fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    let view = h.setup.view();
    assert!(!view.complete);
    assert!(view.completed.is_none());
    assert!(view.record_error.is_none());

    // Corrupt JSON is an error, not a completed setup.
    fs::write(&path, b"{not json").unwrap();
    let view = h.setup.view();
    assert!(!view.complete);
    assert_eq!(view.record_error.map(|e| e.code), Some("record_unreadable"));
    assert_eq!(view.blockers, vec![Blocker::RecordUnreadable]);
    assert_eq!(
        h.setup.continue_setup().unwrap_err().code(),
        "record_unreadable"
    );

    // A symbolic link is refused.
    fs::remove_file(&path).unwrap();
    #[cfg(unix)]
    {
        let elsewhere = h.dir.path().join("elsewhere.json");
        fs::write(&elsewhere, b"{}").unwrap();
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
        let view = h.setup.view();
        assert_eq!(view.record_error.map(|e| e.code), Some("record_unreadable"));
    }
}

#[test]
fn a_record_from_older_words_is_not_complete() {
    let h = Harness::new(Some(found_claude("2.1.358")), &[], SignInState::SignedIn);
    h.setup
        .set_accepted(true, SHARING_STEP_WORDS_VERSION)
        .unwrap();
    h.setup.continue_setup().unwrap();
    let path = h.dir.path().join(SETUP_RECORD_FILE);
    let mut value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    value["tick"] = serde_json::json!("I accept something else.");
    fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(!h.setup.view().complete);
}

#[test]
fn skills_folder_failure_blocks_continue_and_writes_no_record() {
    let h = Harness::new(
        Some(found_claude("2.1.358")),
        &["notes"],
        SignInState::SignedIn,
    );
    h.setup
        .set_accepted(true, SHARING_STEP_WORDS_VERSION)
        .unwrap();
    h.skills.fail_folder();
    assert_eq!(
        h.setup.continue_setup().unwrap_err().code(),
        "skills_failed"
    );
    assert!(!h.dir.path().join(SETUP_RECORD_FILE).exists());
}

#[test]
fn recovery_preserves_the_record_and_owner_choices_until_continue() {
    let h = Harness::new(
        Some(found_claude("2.1.358")),
        &["notes"],
        SignInState::SignedIn,
    );
    h.ready();
    h.setup.set_skill("notes", true).unwrap();
    h.setup.continue_setup().unwrap();
    let path = h.dir.path().join(SETUP_RECORD_FILE);
    let before = fs::read(&path).unwrap();
    let mut updated = found_claude("2.1.359");
    updated.supported = false;
    h.finder.set(Ok(Some(updated)));
    let view = h.setup.view();
    assert!(!view.complete && !view.can_continue && view.accepted);
    assert_eq!(view.blockers, [Blocker::AgentNotSupported]);
    assert_eq!(
        h.setup.continue_setup().unwrap_err().code(),
        "agent_not_supported"
    );
    h.finder.set(Ok(Some(FoundAgent {
        kind: AgentKind::Codex,
        version: Some("0.180.0".into()),
        supported: true,
    })));
    let missing = h.setup.view();
    assert_eq!(missing.agent.unwrap().kind, AgentKind::ClaudeCode);
    assert_eq!(missing.blockers, [Blocker::NoAgent]);
    assert_eq!(h.setup.start_sign_in().unwrap_err().code(), "no_agent");
    assert_eq!(
        h.setup.set_skill("notes", false).unwrap_err().code(),
        "no_agent"
    );
    assert_eq!(h.setup.continue_setup().unwrap_err().code(), "no_agent");
    assert_eq!(fs::read(&path).unwrap(), before);
    let replacement = h.dir.path().join("other/claude");
    let finder = FakeFinder::new(Some(found_claude("2.1.358")))
        .with_program(AgentKind::ClaudeCode, &replacement);
    let reopened = SetupOnce::new(
        h.dir.path(),
        Arc::new(finder),
        h.skills.clone(),
        h.sign_in.clone(),
    );
    let view = reopened.view();
    assert!(view.can_continue && view.accepted && view.skills[0].enabled);
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(reopened.continue_setup().unwrap().complete);
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(saved["program"], replacement.to_str().unwrap());
    assert_eq!(h.sign_in.starts(), 0);
}

#[test]
fn an_earlier_warning_needs_the_existing_tick_once_and_cli_updates_keep_it() {
    let h = Harness::new(Some(found_claude("2.1.358")), &[], SignInState::SignedIn);
    h.ready();
    h.setup.continue_setup().unwrap();
    let path = h.dir.path().join(SETUP_RECORD_FILE);
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["words_version"] = serde_json::json!(1);
    record["words"] = serde_json::json!("Earlier warning");
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    let reopened = SetupOnce::new(
        h.dir.path(),
        h.finder.clone(),
        h.skills.clone(),
        h.sign_in.clone(),
    );
    let view = reopened.view();
    assert!(!view.complete && !view.accepted && !view.can_continue);
    assert!(matches!(
        reopened.continue_setup(),
        Err(SetupError::NotAccepted)
    ));
    assert!(reopened.set_accepted(true, 1).is_err());
    reopened
        .set_accepted(true, SHARING_STEP_WORDS_VERSION)
        .unwrap();
    assert!(reopened.continue_setup().unwrap().complete);
    h.finder.set(Ok(Some(found_claude("2.1.359"))));
    let updated = reopened.view();
    assert!(updated.complete && updated.accepted);
    assert_eq!(updated.agent.unwrap().version.as_deref(), Some("2.1.359"));
}
