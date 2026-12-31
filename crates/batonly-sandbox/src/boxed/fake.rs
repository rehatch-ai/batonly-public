//! Test fakes for the box interfaces.
//!
//! Compiled only in test builds (`cfg(test)` or debug assertions): a release
//! build has no fakes and can only use a real box backend.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use async_trait::async_trait;

use super::{
    BoxError, BoxId, BoxLauncher, BoxLimits, GatePort, NetworkGate, SignIn, SignInBoxRequest,
    SignInBoxResult, SignInState, Skill, Skills, TaskFile, TaskRecord, TaskResult, TaskRunner,
};

/// One call recorded by [`FakeBoxLauncher`].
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

/// A launcher that records calls and returns deterministic box IDs.
#[derive(Debug, Default)]
pub struct FakeBoxLauncher {
    calls: Mutex<Vec<LaunchCall>>,
    sign_in_marker: Mutex<Option<(PathBuf, Vec<u8>)>>,
}

impl FakeBoxLauncher {
    /// A fresh fake with no calls.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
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

    /// Every launch call so far, oldest first.
    #[must_use]
    pub fn calls(&self) -> Vec<LaunchCall> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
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

    fn run_sign_in(&self, request: &SignInBoxRequest<'_>) -> Result<SignInBoxResult, BoxError> {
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

/// A gate that records allowed host lists and returns a fixed port.
#[derive(Debug)]
pub struct FakeGate {
    port: GatePort,
    calls: Mutex<Vec<Vec<String>>>,
}

impl FakeGate {
    /// A fake gate returning `port`.
    ///
    /// # Errors
    ///
    /// [`BoxError::Invalid`] when `port` is zero.
    pub fn new(port: u16) -> Result<Self, BoxError> {
        Ok(Self {
            port: GatePort::new(port)?,
            calls: Mutex::new(Vec::new()),
        })
    }

    /// Every host list opened so far, oldest first.
    #[must_use]
    pub fn calls(&self) -> Vec<Vec<String>> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl Default for FakeGate {
    fn default() -> Self {
        Self {
            port: GatePort::new(18_080).expect("fixed test port is non-zero"),
            calls: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl NetworkGate for FakeGate {
    async fn open(&self, allowed_hosts: &[String]) -> Result<GatePort, BoxError> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(allowed_hosts.to_vec());
        if allowed_hosts.is_empty() {
            return Err(BoxError::HostNotAllowed("no hosts allowed".into()));
        }
        Ok(self.port)
    }
}

#[derive(Debug, Default)]
struct FakeSignInInner {
    state: SignInState,
    starts: usize,
}

/// A sign-in fake whose state is held in memory.
#[derive(Debug)]
pub struct FakeSignIn {
    inner: Mutex<FakeSignInInner>,
}

impl FakeSignIn {
    /// A fake starting in `state`.
    #[must_use]
    pub fn new(state: SignInState) -> Self {
        Self {
            inner: Mutex::new(FakeSignInInner { state, starts: 0 }),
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

    /// Sets the state directly, for tests of later slices.
    pub fn set_state(&self, state: SignInState) {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .state = state;
    }
}

#[async_trait]
impl SignIn for FakeSignIn {
    async fn state(&self) -> Result<SignInState, BoxError> {
        Ok(self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .state)
    }

    async fn start(&self) -> Result<SignInState, BoxError> {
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

/// A runner that records inputs and returns a scripted result.
#[derive(Debug)]
pub struct FakeTaskRunner {
    result: TaskResult,
    calls: Mutex<Vec<TaskCall>>,
}

impl FakeTaskRunner {
    /// A fake returning `result` for every run.
    #[must_use]
    pub fn new(result: TaskResult) -> Self {
        Self {
            result,
            calls: Mutex::new(Vec::new()),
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
}

/// A skills fake holding a fixed list and a mutable switched-on folder.
#[derive(Debug)]
pub struct FakeSkills {
    skills: Vec<Skill>,
    switched_on_folder: Mutex<PathBuf>,
}

impl FakeSkills {
    /// A fake with `skills` and `switched_on_folder`.
    #[must_use]
    pub fn new(skills: Vec<Skill>, switched_on_folder: impl Into<PathBuf>) -> Self {
        Self {
            skills,
            switched_on_folder: Mutex::new(switched_on_folder.into()),
        }
    }
}

#[async_trait]
impl Skills for FakeSkills {
    async fn list(&self) -> Result<Vec<Skill>, BoxError> {
        Ok(self.skills.clone())
    }

    async fn switched_on_folder(&self) -> Result<PathBuf, BoxError> {
        Ok(self
            .switched_on_folder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone())
    }

    async fn set_switched_on_folder(&self, folder: &Path) -> Result<(), BoxError> {
        folder.clone_into(
            &mut *self
                .switched_on_folder
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        Ok(())
    }
}
