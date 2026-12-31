//! Test fakes for the slice-local X0 interfaces. Compiled only in test builds
//! (`cfg(test)` or the `test-util` feature); never in a release build.

use std::path::PathBuf;
use std::sync::Mutex;

use crate::x0::{
    AgentSpec, BoxError, BoxLauncher, BoxRequest, CommandSpec, GateError, NetworkGate, PreparedBox,
    SignIn, SignInContext, SignInError, SignInState, SkillInfo, Skills, SkillsError,
};

/// Fake box launcher that records every request and returns the command as
/// given (optionally wrapping it, to check the runner starts the prepared
/// command rather than its own).
pub struct FakeBoxLauncher {
    ready: Result<(), BoxError>,
    prepare_fails: Option<String>,
    wrapper: Option<(PathBuf, Vec<String>)>,
    requests: Mutex<Vec<BoxRequest>>,
    prepared: Mutex<Vec<CommandSpec>>,
}

impl FakeBoxLauncher {
    /// A launcher that reports the box is ready and applies no wrapper.
    #[must_use]
    pub fn new() -> Self {
        Self {
            ready: Ok(()),
            prepare_fails: None,
            wrapper: None,
            requests: Mutex::new(Vec::new()),
            prepared: Mutex::new(Vec::new()),
        }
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
    pub fn with_wrapper(mut self, program: PathBuf, mut prefix: Vec<String>) -> Self {
        self.wrapper = Some((program, std::mem::take(&mut prefix)));
        self
    }

    /// Recorded `prepare` requests.
    #[must_use]
    pub fn requests(&self) -> Vec<BoxRequest> {
        self.requests.lock().map(|v| v.clone()).unwrap_or_default()
    }

    /// Commands handed to `prepare`.
    #[must_use]
    pub fn prepared_commands(&self) -> Vec<CommandSpec> {
        self.prepared.lock().map(|v| v.clone()).unwrap_or_default()
    }
}

impl Default for FakeBoxLauncher {
    fn default() -> Self {
        Self::new()
    }
}

impl BoxLauncher for FakeBoxLauncher {
    fn check_ready(&self, _agent: &AgentSpec) -> Result<(), BoxError> {
        self.ready.clone()
    }

    fn prepare(&self, request: BoxRequest, command: CommandSpec) -> Result<PreparedBox, BoxError> {
        if let Ok(mut requests) = self.requests.lock() {
            requests.push(request);
        }
        if let Ok(mut prepared) = self.prepared.lock() {
            prepared.push(command.clone());
        }
        if let Some(reason) = &self.prepare_fails {
            return Err(BoxError::Failed(reason.clone()));
        }
        if let Some((program, prefix)) = &self.wrapper {
            let mut args: Vec<std::ffi::OsString> =
                prefix.iter().map(std::ffi::OsString::from).collect();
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

/// Fake network gate that records host lists, returns a fixed port and counts
/// opens and closes.
pub struct FakeGate {
    port: u16,
    fail_open: Option<String>,
    fail_close: Option<String>,
    state: Mutex<FakeGateState>,
}

#[derive(Default)]
struct FakeGateState {
    host_calls: Vec<Vec<String>>,
    opens: usize,
    closes: usize,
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
            ..Self::new(0)
        }
    }

    /// A gate whose close fails.
    #[must_use]
    pub fn failing_close(reason: &str) -> Self {
        Self {
            fail_close: Some(reason.to_owned()),
            ..Self::new(0)
        }
    }

    /// Host lists passed to `open`.
    #[must_use]
    pub fn host_calls(&self) -> Vec<Vec<String>> {
        self.state
            .lock()
            .map(|s| s.host_calls.clone())
            .unwrap_or_default()
    }

    /// Number of successful opens.
    #[must_use]
    pub fn opens(&self) -> usize {
        self.state.lock().map(|s| s.opens).unwrap_or(0)
    }

    /// Number of closes.
    #[must_use]
    pub fn closes(&self) -> usize {
        self.state.lock().map(|s| s.closes).unwrap_or(0)
    }
}

impl NetworkGate for FakeGate {
    fn open(&self, allowed_hosts: &[String]) -> Result<u16, GateError> {
        if let Ok(mut state) = self.state.lock() {
            state.host_calls.push(allowed_hosts.to_vec());
        }
        if let Some(reason) = &self.fail_open {
            return Err(GateError::Open(reason.clone()));
        }
        if let Ok(mut state) = self.state.lock() {
            state.opens += 1;
        }
        Ok(self.port)
    }

    fn close(&self) -> Result<(), GateError> {
        if let Ok(mut state) = self.state.lock() {
            state.closes += 1;
        }
        if let Some(reason) = &self.fail_close {
            return Err(GateError::Close(reason.clone()));
        }
        Ok(())
    }
}

/// Fake sign-in: fixed state, records contexts and start calls.
pub struct FakeSignIn {
    state: SignInState,
    fail_state: Option<String>,
    contexts: Mutex<Vec<SignInContext>>,
    starts: Mutex<usize>,
}

impl FakeSignIn {
    /// Signed-in fake.
    #[must_use]
    pub fn signed_in() -> Self {
        Self {
            state: SignInState::SignedIn,
            fail_state: None,
            contexts: Mutex::new(Vec::new()),
            starts: Mutex::new(0),
        }
    }

    /// Signed-out fake.
    #[must_use]
    pub fn signed_out() -> Self {
        Self {
            state: SignInState::SignedOut,
            ..Self::signed_in()
        }
    }

    /// Signed-in fake whose state check fails.
    #[must_use]
    pub fn failing_state(reason: &str) -> Self {
        Self {
            fail_state: Some(reason.to_owned()),
            ..Self::signed_in()
        }
    }

    /// Contexts passed to `state`.
    #[must_use]
    pub fn contexts(&self) -> Vec<SignInContext> {
        self.contexts.lock().map(|v| v.clone()).unwrap_or_default()
    }

    /// Number of `start` calls.
    #[must_use]
    pub fn starts(&self) -> usize {
        self.starts.lock().map(|n| *n).unwrap_or(0)
    }
}

impl SignIn for FakeSignIn {
    fn state(&self, context: &SignInContext) -> Result<SignInState, SignInError> {
        if let Ok(mut contexts) = self.contexts.lock() {
            contexts.push(context.clone());
        }
        if let Some(reason) = &self.fail_state {
            return Err(SignInError::Failed(reason.clone()));
        }
        Ok(self.state)
    }

    fn start(&self, _context: &SignInContext) -> Result<(), SignInError> {
        if let Ok(mut starts) = self.starts.lock() {
            *starts += 1;
        }
        Ok(())
    }
}

/// Fake skills: fixed list and optional switched-on folder.
pub struct FakeSkills {
    list: Vec<SkillInfo>,
    folder: Option<PathBuf>,
    fail_folder: Option<String>,
    calls: Mutex<usize>,
}

impl FakeSkills {
    /// Fake with the given skills and switched-on folder.
    #[must_use]
    pub fn new(list: Vec<SkillInfo>, folder: Option<PathBuf>) -> Self {
        Self {
            list,
            folder,
            fail_folder: None,
            calls: Mutex::new(0),
        }
    }

    /// Fake whose switched-on folder cannot be read.
    #[must_use]
    pub fn failing_folder(reason: &str) -> Self {
        Self {
            fail_folder: Some(reason.to_owned()),
            ..Self::new(Vec::new(), None)
        }
    }

    /// Number of calls to `switched_on_folder`.
    #[must_use]
    pub fn folder_calls(&self) -> usize {
        self.calls.lock().map(|n| *n).unwrap_or(0)
    }
}

impl Skills for FakeSkills {
    fn list(&self) -> Result<Vec<SkillInfo>, SkillsError> {
        Ok(self.list.clone())
    }

    fn switched_on_folder(&self) -> Result<Option<PathBuf>, SkillsError> {
        if let Ok(mut calls) = self.calls.lock() {
            *calls += 1;
        }
        if let Some(reason) = &self.fail_folder {
            return Err(SkillsError::Failed(reason.clone()));
        }
        Ok(self.folder.clone())
    }
}
