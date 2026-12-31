use std::path::Path;

use super::fake::{FakeBoxLauncher, FakeGate, FakeSignIn, FakeSkills, FakeTaskRunner};
use super::{
    BoxError, BoxLauncher, BoxLimits, GatePort, HAS_REAL_BOX, NetworkGate, NoRealBoxLauncher,
    SignIn, SignInState, Skill, Skills, TaskFile, TaskRecord, TaskResult, TaskRunner,
    require_real_box,
};

#[test]
fn default_limits_are_valid_and_bad_limits_are_refused() {
    assert!(BoxLimits::DEFAULT.check().is_ok());
    let zero = BoxLimits {
        vcpus: 0,
        ..BoxLimits::default()
    };
    assert!(matches!(zero.check(), Err(BoxError::Invalid(_))));
    let no_time = BoxLimits {
        wall_clock: std::time::Duration::ZERO,
        ..BoxLimits::default()
    };
    assert!(matches!(no_time.check(), Err(BoxError::Invalid(_))));
}

#[tokio::test]
async fn fake_launcher_records_agent_folder_home_and_limits() {
    let fake = FakeBoxLauncher::new();
    let limits = BoxLimits::default();
    let id = fake
        .launch(
            "claude",
            Path::new("/friends/ada"),
            Path::new("/settings/box"),
            limits,
        )
        .await
        .unwrap();
    assert_eq!(id.as_str(), "fake-box-1");
    let calls = fake.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].agent, "claude");
    assert_eq!(calls[0].friend_folder, Path::new("/friends/ada"));
    assert_eq!(calls[0].settings_home, Path::new("/settings/box"));
    assert_eq!(calls[0].limits, limits);
}

#[tokio::test]
async fn release_build_without_a_real_box_refuses_to_run() {
    #[cfg(target_os = "macos")]
    {
        const { assert!(HAS_REAL_BOX) };
        assert!(require_real_box().is_ok());
    }
    #[cfg(not(target_os = "macos"))]
    {
        const { assert!(!HAS_REAL_BOX) };
        assert!(matches!(require_real_box(), Err(BoxError::NoRealBox)));
    }
    let err = NoRealBoxLauncher
        .launch(
            "claude",
            Path::new("/friends/ada"),
            Path::new("/settings/box"),
            BoxLimits::default(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, BoxError::NoRealBox));
    assert!(err.to_string().contains("no real box"));
}

#[tokio::test]
async fn fake_gate_records_allowed_hosts_and_returns_port() {
    let fake = FakeGate::new(18_081).unwrap();
    let hosts = vec!["api.example.com".to_owned(), "cdn.example.com".to_owned()];
    let port = fake.open(&hosts).await.unwrap();
    assert_eq!(port, GatePort::new(18_081).unwrap());
    assert_eq!(port.get(), 18_081);
    assert_eq!(fake.calls(), vec![hosts]);
    assert!(matches!(
        fake.open(&[]).await,
        Err(BoxError::HostNotAllowed(_))
    ));
    assert!(GatePort::new(0).is_err());
}

#[tokio::test]
async fn fake_sign_in_reports_state_and_starts() {
    let fake = FakeSignIn::new(SignInState::SignedOut);
    assert_eq!(fake.state().await.unwrap(), SignInState::SignedOut);
    assert_eq!(fake.starts(), 0);
    assert_eq!(fake.start().await.unwrap(), SignInState::SignedIn);
    assert_eq!(fake.state().await.unwrap(), SignInState::SignedIn);
    assert_eq!(fake.starts(), 1);
}

#[tokio::test]
async fn fake_task_runner_returns_answer_files_and_record() {
    let result = TaskResult {
        answer: "done".into(),
        files: vec![TaskFile::new("out/report.txt", b"hello".to_vec())],
        record: TaskRecord {
            id: "task-7".into(),
            summary: "finished".into(),
        },
    };
    let fake = FakeTaskRunner::new(result.clone());
    let input = vec![TaskFile::new("in/data.csv", b"a,b".to_vec())];
    let got = fake.run("summarize this", &input).await.unwrap();
    assert_eq!(got, result);
    let calls = fake.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].text, "summarize this");
    assert_eq!(calls[0].files, input);
}

#[tokio::test]
async fn fake_skills_lists_and_names_switched_on_folder() {
    let fake = FakeSkills::new(
        vec![Skill {
            id: "pdf".into(),
            name: "PDF reader".into(),
            switched_on: true,
        }],
        "/skills/on",
    );
    assert_eq!(
        fake.switched_on_folder().await.unwrap(),
        Path::new("/skills/on")
    );
    let list = fake.list().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, "pdf");
    assert!(list[0].switched_on);
    fake.set_switched_on_folder(Path::new("/skills/new"))
        .await
        .unwrap();
    assert_eq!(
        fake.switched_on_folder().await.unwrap(),
        Path::new("/skills/new")
    );
}
