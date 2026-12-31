use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;

use super::fake::{FakeBoxLauncher, FakeGate, FakeSignIn, FakeSkills, FakeTaskRunner};
use super::{
    AgentSpec, BoxError, BoxLauncher, BoxLimits, BoxRequest, CommandSpec, GatePort, HAS_REAL_BOX,
    NetworkGate, NoRealBoxGate, NoRealBoxLauncher, NoRealBoxSignIn, NoRealBoxSkills, SignIn,
    SignInContext, SignInState, Skill, Skills, TaskControl, TaskFile, TaskRecord, TaskResult,
    TaskRunRequest, TaskRunner, require_real_box,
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
async fn fake_launcher_prepares_and_wraps_commands() {
    let fake = FakeBoxLauncher::new().with_wrapper(
        "/usr/bin/sandbox-exec".into(),
        vec!["-f".into(), "/tmp/profile.sb".into()],
    );
    let agent = AgentSpec::claude("/bin/claude");
    fake.check_ready(&agent).unwrap();
    let request = BoxRequest {
        agent,
        friend_folder: "/friends/ada".into(),
        settings_home: "/settings/box".into(),
        sign_in_folder: "/signin/ada".into(),
        gate_port: GatePort::new(18_080).unwrap(),
        limits: BoxLimits::default(),
        skills_folder: Some("/skills/on".into()),
    };
    let command = CommandSpec {
        program: "/bin/claude".into(),
        args: vec![OsString::from("-p")],
        env: BTreeMap::new(),
        cwd: "/friends/ada".into(),
    };
    let prepared = fake.prepare(request.clone(), command.clone()).unwrap();
    assert_eq!(prepared.command.program, Path::new("/usr/bin/sandbox-exec"));
    assert_eq!(
        prepared.command.args,
        vec![
            OsString::from("-f"),
            OsString::from("/tmp/profile.sb"),
            OsString::from("/bin/claude"),
            OsString::from("-p"),
        ]
    );
    assert_eq!(prepared.command.env, command.env);
    assert_eq!(prepared.command.cwd, command.cwd);
    assert_eq!(fake.requests(), vec![request]);
    assert_eq!(fake.prepared_commands(), vec![command]);
    assert!(matches!(
        FakeBoxLauncher::unavailable("no box")
            .check_ready(&AgentSpec::codex("/bin/codex"))
            .unwrap_err(),
        BoxError::Unavailable(_)
    ));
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
    let agent = AgentSpec::claude("/bin/claude");
    assert!(matches!(
        NoRealBoxLauncher.check_ready(&agent),
        Err(BoxError::NoRealBox)
    ));
    let request = BoxRequest {
        agent: agent.clone(),
        friend_folder: "/friends/ada".into(),
        settings_home: "/settings/box".into(),
        sign_in_folder: "/signin/ada".into(),
        gate_port: GatePort::new(18_080).unwrap(),
        limits: BoxLimits::default(),
        skills_folder: None,
    };
    assert!(matches!(
        NoRealBoxLauncher.prepare(request, CommandSpec::default()),
        Err(BoxError::NoRealBox)
    ));
    assert!(matches!(
        NoRealBoxGate.open(&["api.example.com".into()]),
        Err(BoxError::NoRealBox)
    ));
    assert!(NoRealBoxGate.close().is_ok());
    let context = SignInContext {
        friend_folder: "/friends/ada".into(),
        settings_home: "/settings/box".into(),
        sign_in_folder: "/signin/ada".into(),
    };
    assert!(matches!(
        NoRealBoxSignIn.state(&context),
        Err(BoxError::NoRealBox)
    ));
    assert!(matches!(
        NoRealBoxSignIn.start(&context),
        Err(BoxError::NoRealBox)
    ));
    assert!(matches!(
        NoRealBoxSkills.switched_on_folder(),
        Err(BoxError::NoRealBox)
    ));
}

#[test]
fn fake_gate_records_allowed_hosts_and_closes() {
    let fake = FakeGate::new(18_081);
    let hosts = vec!["api.example.com".to_owned(), "cdn.example.com".to_owned()];
    let port = fake.open(&hosts).unwrap();
    assert_eq!(port, GatePort::new(18_081).unwrap());
    assert_eq!(port.get(), 18_081);
    assert_eq!(fake.calls(), vec![hosts]);
    assert_eq!(fake.opens(), 1);
    assert_eq!(fake.closes(), 0);
    fake.close().unwrap();
    assert_eq!(fake.closes(), 1);
    assert!(matches!(fake.open(&[]), Err(BoxError::HostNotAllowed(_))));
    assert!(GatePort::new(0).is_err());
    assert!(matches!(
        FakeGate::failing_open("busy").open(&["api.example.com".into()]),
        Err(BoxError::Gate(_))
    ));
    assert!(matches!(
        FakeGate::failing_close("stuck").close(),
        Err(BoxError::Gate(_))
    ));
}

#[test]
fn fake_sign_in_reports_state_contexts_and_starts() {
    let fake = FakeSignIn::new(SignInState::SignedOut);
    let context = SignInContext {
        friend_folder: "/friends/ada".into(),
        settings_home: "/settings/box".into(),
        sign_in_folder: "/signin/ada".into(),
    };
    assert_eq!(fake.state(&context).unwrap(), SignInState::SignedOut);
    assert_eq!(fake.starts(), 0);
    assert_eq!(fake.start(&context).unwrap(), SignInState::SignedIn);
    assert_eq!(fake.state(&context).unwrap(), SignInState::SignedIn);
    assert_eq!(fake.starts(), 1);
    assert_eq!(fake.contexts(), vec![context.clone(), context]);
    assert!(matches!(
        FakeSignIn::failing_state("unreadable")
            .state(&SignInContext {
                friend_folder: "/friends/ada".into(),
                settings_home: "/settings/box".into(),
                sign_in_folder: "/signin/ada".into(),
            })
            .unwrap_err(),
        BoxError::SignIn(_)
    ));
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

    let request = TaskRunRequest {
        id: "task-8".into(),
        agent: AgentSpec::claude("/bin/claude"),
        context: SignInContext {
            friend_folder: "/friends/ada".into(),
            settings_home: "/settings/box".into(),
            sign_in_folder: "/signin/ada".into(),
        },
        text: "with paths".into(),
        files: input.clone(),
        timeout: None,
    };
    let control = TaskControl::new();
    control.stop();
    let got = fake.run_task(request.clone(), control).await.unwrap();
    assert_eq!(got, result);
    let task_calls = fake.task_calls();
    assert_eq!(task_calls.len(), 1);
    assert_eq!(task_calls[0].request, request);
    assert_eq!(task_calls[0].stop_requested, Some(super::TaskStop::Stop));
}

#[test]
fn fake_skills_lists_and_names_optional_switched_on_folder() {
    let fake = FakeSkills::new(
        vec![Skill {
            id: "pdf".into(),
            name: "PDF reader".into(),
            switched_on: true,
        }],
        Some("/skills/on".into()),
    );
    assert_eq!(
        fake.switched_on_folder().unwrap(),
        Some("/skills/on".into())
    );
    let list = fake.list().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, "pdf");
    assert!(list[0].switched_on);
    fake.set_switched_on_folder(Path::new("/skills/new"))
        .unwrap();
    assert_eq!(
        fake.switched_on_folder().unwrap(),
        Some("/skills/new".into())
    );
    let empty = FakeSkills::new(Vec::new(), None);
    assert_eq!(empty.switched_on_folder().unwrap(), None);
    assert!(matches!(
        FakeSkills::failing_folder("unreadable").switched_on_folder(),
        Err(BoxError::Skills(_))
    ));
}
