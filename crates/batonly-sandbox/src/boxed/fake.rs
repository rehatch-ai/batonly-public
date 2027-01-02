//! Test fakes for the box interfaces.
//!
//! Compiled only in test builds (`cfg(test)` or debug assertions): a release
//! build has no fakes and can only use a real box backend.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use async_trait::async_trait;

use super::{
    AgentSpec, BoxError, BoxId, BoxLauncher, BoxLimits, BoxRequest, CommandSpec, GatePort,
    NetworkGate, PreparedBox, SignIn, SignInBoxRequest, SignInBoxResult, SignInContext,
    SignInState, Skill, Skills, TaskControl, TaskFile, TaskRecord, TaskResult, TaskRunRequest,
    TaskRunner,
};

/// One launch call recorded by [`FakeBoxLauncher`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchCall {
    /// The agent name passed to [`BoxLauncher::launch`].
    pub agent: String,
    /// The friend's folder.
    pub friend_folder: PathBuf,
    /// The agent's settings home.
    pub settings_home: PathBuf,
    /// The box's limits.
    pub limits: BoxLimits,
}

fn clone_box_error(error: &BoxError) -> BoxError {
    match error {
        BoxError::NoRealBox => BoxError::NoRealBox,
        BoxError::Invalid(reason) => BoxError::Invalid(reason.clone()),
        BoxError::Unavailable(reason) => BoxError::Unavailable(reason.clone()),
        BoxError::Failed(reason) => BoxError::Failed(reason.clone()),
        BoxError::Unsupported(reason) => BoxError::Unsupported(reason),
        BoxError::HostNotAllowed(reason) => BoxError::HostNotAllowed(reason.clone()),
        BoxError::Gate(reason) => BoxError::Gate(reason.clone()),
        BoxError::SignIn(reason) => BoxError::SignIn(reason.clone()),
        BoxError::Task(reason) => BoxError::Task(reason.clone()),
        BoxError::Skills(reason) => BoxError::Skills(reason.clone()),
        BoxError::Io(error) => BoxError::Io(std::io::Error::new(error.kind(), error.to_string())),
    }
}

/// A launcher that records calls, can wrap commands, and returns
/// deterministic box IDs.
#[derive(Debug)]
pub struct FakeBoxLauncher {
    ready: Result<(), BoxError>,
    prepare_fails: Option<String>,
    wrapper: Option<(PathBuf, Vec<String>)>,
    calls: Mutex<Vec<LaunchCall>>,
    requests: Mutex<Vec<BoxRequest>>,
    prepared: Mutex<Vec<CommandSpec>>,
    sign_in_marker: Mutex<Option<(PathBuf, Vec<u8>)>>,
}

impl FakeBoxLauncher {
    /// A fresh fake with no calls; the box reports ready and applies no
    /// wrapper.
    #[must_use]
    pub fn new() -> Self {
        Self {
            ready: Ok(()),
            prepare_fails: None,
            wrapper: None,
            calls: Mutex::new(Vec::new()),
            requests: Mutex::new(Vec::new()),
            prepared: Mutex::new(Vec::new()),
            sign_in_marker: Mutex::new(None),
        }
    }

    /// Makes [`Self::run_sign_in`] write `bytes` to `marker` during the
    /// simulated interactive sign-in, as the agent CLI would.
    #[must_use]
    pub fn with_sign_in_marker(
        self,
        marker: impl Into<PathBuf>,
        bytes: impl Into<Vec<u8>>,
    ) -> Self {
        *self
            .sign_in_marker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((marker.into(), bytes.into()));
        self
    }

    /// A launcher whose box is unavailable (release-like refusal).
    #[must_use]
    pub fn unavailable(reason: &str) -> Self {
        Self {
            ready: Err(BoxError::Unavailable(reason.to_owned())),
            ..Self::new()
        }
    }

    /// Fail in `prepare` after `check_ready` passed.
    #[must_use]
    pub fn failing_prepare(reason: &str) -> Self {
        Self {
            prepare_fails: Some(reason.to_owned()),
            ..Self::new()
        }
    }

    /// Wrap commands with a program and leading arguments, like
    /// `sandbox-exec -f profile`.
    #[must_use]
    pub fn with_wrapper(mut self, program: PathBuf, prefix: Vec<String>) -> Self {
        self.wrapper = Some((program, prefix));
        self
    }

    /// Every launch call so far, oldest first.
    #[must_use]
    pub fn calls(&self) -> Vec<LaunchCall> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Recorded `prepare` requests, oldest first.
    #[must_use]
    pub fn requests(&self) -> Vec<BoxRequest> {
        self.requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Commands handed to `prepare`, oldest first.
    #[must_use]
    pub fn prepared_commands(&self) -> Vec<CommandSpec> {
        self.prepared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl FakeBoxLauncher {
    fn prepare_recorded(
        &self,
        request: BoxRequest,
        command: CommandSpec,
    ) -> Result<PreparedBox, BoxError> {
        self.requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(request);
        self.prepared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(command.clone());
        if let Some(reason) = &self.prepare_fails {
            return Err(BoxError::Failed(reason.clone()));
        }
        if let Some((program, prefix)) = &self.wrapper {
            let mut args: Vec<OsString> = prefix.iter().map(OsString::from).collect();
            args.push(command.program.into_os_string());
            args.extend(command.args);
            return Ok(PreparedBox {
                command: CommandSpec {
                    program: program.clone(),
                    args,
                    env: command.env,
                    cwd: command.cwd,
                },
            });
        }
        Ok(PreparedBox { command })
    }
}

impl Default for FakeBoxLauncher {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl BoxLauncher for FakeBoxLauncher {
    async fn launch(
        &self,
        agent: &str,
        friend_folder: &Path,
        settings_home: &Path,
        limits: BoxLimits,
    ) -> Result<BoxId, BoxError> {
        if let Err(error) = &self.ready {
            return Err(clone_box_error(error));
        }
        let mut calls = self
            .calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let n = calls.len() + 1;
        calls.push(LaunchCall {
            agent: agent.to_owned(),
            friend_folder: friend_folder.to_owned(),
            settings_home: settings_home.to_owned(),
            limits,
        });
        Ok(BoxId::new(format!("fake-box-{n}")))
    }

    fn check_ready(&self, _agent: &AgentSpec) -> Result<(), BoxError> {
        match &self.ready {
            Ok(()) => Ok(()),
            Err(error) => Err(clone_box_error(error)),
        }
    }

    fn prepare(&self, request: BoxRequest, command: CommandSpec) -> Result<PreparedBox, BoxError> {
        self.prepare_recorded(request, command)
    }

    fn prepare_task(
        &self,
        request: BoxRequest,
        command: CommandSpec,
        _control: &super::TaskControl,
    ) -> Result<PreparedBox, BoxError> {
        self.prepare(request, command)
    }

    fn prepare_probe(
        &self,
        request: BoxRequest,
        command: CommandSpec,
    ) -> Result<PreparedBox, BoxError> {
        self.prepare_recorded(request, command)
    }

    fn run_sign_in(&self, request: &SignInBoxRequest<'_>) -> Result<SignInBoxResult, BoxError> {
        if let Err(error) = &self.ready {
            return Err(clone_box_error(error));
        }
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(LaunchCall {
                agent: request.agent.to_owned(),
                friend_folder: request.friend_folder.to_owned(),
                settings_home: request.settings_home.to_owned(),
                limits: request.limits,
            });
        let marker = self
            .sign_in_marker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some((path, bytes)) = marker {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, bytes)?;
        }
        Ok(SignInBoxResult {
            exit_code: Some(0),
            signed_in: (request.signed_in)(),
            timed_out: false,
        })
    }
}

#[derive(Debug, Default)]
struct FakeGateState {
    host_calls: Vec<Vec<String>>,
    opens: usize,
    closes: usize,
}

/// A gate that records allowed host lists, returns a fixed port and counts
/// opens and closes.
#[derive(Debug)]
pub struct FakeGate {
    port: u16,
    fail_open: Option<String>,
    fail_close: Option<String>,
    state: Mutex<FakeGateState>,
}

impl FakeGate {
    /// A gate that opens on `port`.
    #[must_use]
    pub fn new(port: u16) -> Self {
        Self {
            port,
            fail_open: None,
            fail_close: None,
            state: Mutex::new(FakeGateState::default()),
        }
    }

    /// A gate whose open fails.
    #[must_use]
    pub fn failing_open(reason: &str) -> Self {
        Self {
            fail_open: Some(reason.to_owned()),
            ..Self::new(18_080)
        }
    }

    /// A gate whose close fails.
    #[must_use]
    pub fn failing_close(reason: &str) -> Self {
        Self {
            fail_close: Some(reason.to_owned()),
            ..Self::new(18_080)
        }
    }

    /// Every host list opened so far, oldest first.
    #[must_use]
    pub fn calls(&self) -> Vec<Vec<String>> {
        self.host_calls()
    }

    /// Host lists passed to `open`.
    #[must_use]
    pub fn host_calls(&self) -> Vec<Vec<String>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .host_calls
            .clone()
    }

    /// Number of successful opens.
    #[must_use]
    pub fn opens(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .opens
    }

    /// Number of closes.
    #[must_use]
    pub fn closes(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .closes
    }
}

impl Default for FakeGate {
    fn default() -> Self {
        Self::new(18_080)
    }
}

impl NetworkGate for FakeGate {
    fn open(&self, allowed_hosts: &[String]) -> Result<GatePort, BoxError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.host_calls.push(allowed_hosts.to_vec());
        drop(state);
        if let Some(reason) = &self.fail_open {
            return Err(BoxError::Gate(format!("open: {reason}")));
        }
        if allowed_hosts.is_empty() {
            return Err(BoxError::HostNotAllowed("no hosts allowed".into()));
        }
        let port = GatePort::new(self.port)?;
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .opens += 1;
        Ok(port)
    }

    fn close(&self) -> Result<(), BoxError> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .closes += 1;
        if let Some(reason) = &self.fail_close {
            return Err(BoxError::Gate(format!("close: {reason}")));
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
struct FakeSignInInner {
    state: SignInState,
    starts: usize,
}

/// A sign-in fake whose state is held in memory and records contexts.
#[derive(Debug)]
pub struct FakeSignIn {
    inner: Mutex<FakeSignInInner>,
    fail_state: Option<String>,
    contexts: Mutex<Vec<SignInContext>>,
}

impl FakeSignIn {
    /// A fake starting in `state`.
    #[must_use]
    pub fn new(state: SignInState) -> Self {
        Self {
            inner: Mutex::new(FakeSignInInner { state, starts: 0 }),
            fail_state: None,
            contexts: Mutex::new(Vec::new()),
        }
    }

    /// A signed-in fake.
    #[must_use]
    pub fn signed_in() -> Self {
        Self::new(SignInState::SignedIn)
    }

    /// A signed-out fake.
    #[must_use]
    pub fn signed_out() -> Self {
        Self::new(SignInState::SignedOut)
    }

    /// A signed-in fake whose state read fails.
    #[must_use]
    pub fn failing_state(reason: &str) -> Self {
        Self {
            fail_state: Some(reason.to_owned()),
            ..Self::signed_in()
        }
    }

    /// How many times [`SignIn::start`] was called.
    #[must_use]
    pub fn starts(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .starts
    }

    /// Contexts passed to [`SignIn::state`].
    #[must_use]
    pub fn contexts(&self) -> Vec<SignInContext> {
        self.contexts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Sets the state directly, for tests of later slices.
    pub fn set_state(&self, state: SignInState) {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .state = state;
    }
}

impl SignIn for FakeSignIn {
    fn state(&self, context: &SignInContext) -> Result<SignInState, BoxError> {
        self.contexts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(context.clone());
        if let Some(reason) = &self.fail_state {
            return Err(BoxError::SignIn(reason.clone()));
        }
        Ok(self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .state)
    }

    fn start(&self, _context: &SignInContext) -> Result<SignInState, BoxError> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.starts += 1;
        inner.state = SignInState::SignedIn;
        Ok(inner.state)
    }
}

/// One task run recorded by [`FakeTaskRunner`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskCall {
    /// The task's text.
    pub text: String,
    /// The task's input files.
    pub files: Vec<TaskFile>,
}

/// One per-task-path run recorded by [`FakeTaskRunner`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskRunCall {
    /// The request handed to [`TaskRunner::run_task`].
    pub request: TaskRunRequest,
    /// Whether the control was stopped when the call finished.
    pub stop_requested: Option<super::TaskStop>,
}

/// A runner that records inputs and returns a scripted result.
#[derive(Debug)]
pub struct FakeTaskRunner {
    result: TaskResult,
    calls: Mutex<Vec<TaskCall>>,
    task_calls: Mutex<Vec<TaskRunCall>>,
}

impl FakeTaskRunner {
    /// A fake returning `result` for every run.
    #[must_use]
    pub fn new(result: TaskResult) -> Self {
        Self {
            result,
            calls: Mutex::new(Vec::new()),
            task_calls: Mutex::new(Vec::new()),
        }
    }

    /// Every recorded run, oldest first.
    #[must_use]
    pub fn calls(&self) -> Vec<TaskCall> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Every recorded per-task-path run, oldest first.
    #[must_use]
    pub fn task_calls(&self) -> Vec<TaskRunCall> {
        self.task_calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl Default for FakeTaskRunner {
    fn default() -> Self {
        Self::new(TaskResult {
            answer: String::new(),
            files: Vec::new(),
            record: TaskRecord {
                id: "fake-task-1".into(),
                summary: "ok".into(),
            },
        })
    }
}

#[async_trait]
impl TaskRunner for FakeTaskRunner {
    async fn run(&self, text: &str, files: &[TaskFile]) -> Result<TaskResult, BoxError> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(TaskCall {
                text: text.to_owned(),
                files: files.to_vec(),
            });
        Ok(self.result.clone())
    }

    async fn run_task(
        &self,
        request: TaskRunRequest,
        control: TaskControl,
    ) -> Result<TaskResult, BoxError> {
        let stop_requested = control.requested();
        let mut result = self.result.clone();
        if result.record.id.is_empty() {
            result.record.id.clone_from(&request.id);
        }
        self.task_calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(TaskRunCall {
                request,
                stop_requested,
            });
        Ok(result)
    }
}

/// A skills fake holding a fixed list and an optional switched-on folder.
#[derive(Debug)]
pub struct FakeSkills {
    skills: Vec<Skill>,
    switched_on_folder: Mutex<Option<PathBuf>>,
    fail_folder: Option<String>,
    calls: Mutex<usize>,
}

impl FakeSkills {
    /// A fake with `skills` and optional `switched_on_folder`.
    #[must_use]
    pub fn new(skills: Vec<Skill>, switched_on_folder: Option<PathBuf>) -> Self {
        Self {
            skills,
            switched_on_folder: Mutex::new(switched_on_folder),
            fail_folder: None,
            calls: Mutex::new(0),
        }
    }

    /// A fake whose switched-on folder cannot be read.
    #[must_use]
    pub fn failing_folder(reason: &str) -> Self {
        Self {
            fail_folder: Some(reason.to_owned()),
            ..Self::new(Vec::new(), None)
        }
    }

    /// Number of calls to [`Skills::switched_on_folder`].
    #[must_use]
    pub fn folder_calls(&self) -> usize {
        *self
            .calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Skills for FakeSkills {
    fn list(&self) -> Result<Vec<Skill>, BoxError> {
        Ok(self.skills.clone())
    }

    fn switched_on_folder(&self) -> Result<Option<PathBuf>, BoxError> {
        *self
            .calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) += 1;
        if let Some(reason) = &self.fail_folder {
            return Err(BoxError::Skills(reason.clone()));
        }
        Ok(self
            .switched_on_folder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone())
    }

    fn set_switched_on_folder(&self, folder: &Path) -> Result<(), BoxError> {
        *self
            .switched_on_folder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(folder.to_path_buf());
        Ok(())
    }
}
