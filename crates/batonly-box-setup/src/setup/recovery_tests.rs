use super::*;
use crate::fake::{FakeFinder, FakeSignIn, FakeSkills, found_claude};

#[test]
fn saved_tick_is_read_only_through_removal_restoration_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let finder = Arc::new(FakeFinder::new(Some(found_claude("2.1.358"))));
    let open = || {
        SetupOnce::new(
            dir.path(),
            finder.clone(),
            Arc::new(FakeSkills::off(&[], dir.path().join("skills"))),
            Arc::new(FakeSignIn::new(SignInState::SignedIn)),
        )
    };
    let setup = open();
    setup
        .set_accepted(true, SHARING_STEP_WORDS_VERSION)
        .unwrap();
    setup.continue_setup().unwrap();
    let path = dir.path().join(SETUP_RECORD_FILE);
    let before = fs::read(&path).unwrap();
    let program = finder.program(AgentKind::ClaudeCode).unwrap();

    finder.set(Ok(None));
    for flow in [&setup, &open()] {
        let view = flow.view();
        assert!(view.accepted && !view.complete && !view.can_continue);
        assert_eq!(view.recovery_agent, Some(AgentKind::ClaudeCode));
        assert!(matches!(
            flow.set_accepted(false, SHARING_STEP_WORDS_VERSION),
            Err(SetupError::AlreadyComplete)
        ));
        assert!(flow.view().accepted);
    }
    finder.set(Ok(Some(found_claude("2.1.359"))));
    for flow in [&setup, &open()] {
        let view = flow.view();
        assert!(view.complete && view.accepted);
        assert!(flow.continue_setup().unwrap().complete);
        assert!(sharing_acknowledged(dir.path(), "claude-code", &program));
    }
    assert_eq!(fs::read(&path).unwrap(), before);

    for field in ["words_version", "words", "tick"] {
        let mut missing: serde_json::Value = serde_json::from_slice(&before).unwrap();
        missing.as_object_mut().unwrap().remove(field);
        fs::write(&path, serde_json::to_vec(&missing).unwrap()).unwrap();
        let restored = open();
        let status = restored.saved_status().unwrap();
        assert_eq!(status.0, AgentKind::ClaudeCode);
        assert!(!status.2);
        assert!(!restored.view().accepted);
        assert!(!sharing_acknowledged(dir.path(), "claude-code", &program));
    }
    let mut stale: serde_json::Value = serde_json::from_slice(&before).unwrap();
    stale["words_version"] = serde_json::json!(1);
    fs::write(&path, serde_json::to_vec(&stale).unwrap()).unwrap();
    for flow in [&setup, &open()] {
        let view = flow.view();
        assert!(!view.complete && !view.accepted && !view.can_continue);
        assert_eq!(view.recovery_agent, None);
        assert_eq!(flow.saved_status().unwrap().0, AgentKind::ClaudeCode);
        assert!(!flow.saved_status().unwrap().2);
        assert!(!sharing_acknowledged(dir.path(), "claude-code", &program));
        assert!(matches!(
            flow.continue_setup(),
            Err(SetupError::NotAccepted)
        ));
    }
}
