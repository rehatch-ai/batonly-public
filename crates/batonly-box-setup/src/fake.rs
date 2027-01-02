//! Test fakes for the setup-once interfaces.
//!
//! Compiled only in test builds (`cfg(test)` or debug assertions): a release
//! build has no fakes. They exercise the real flow in tests without a real
//! box, finder or skills folder.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::{
    AgentFinder, AgentKind, FindError, FoundAgent, SetupSkills, SignIn, SignInError, SignInState,
    SkillRow, SkillsError,
};

/// A finder returning a scripted reply and counting calls.
#[derive(Debug)]
pub struct FakeFinder {
    reply: Mutex<Result<Option<FoundAgent>, FindError>>,
    program: Mutex<Option<(AgentKind, PathBuf)>>,
    calls: AtomicUsize,
}

impl FakeFinder {
    /// A finder returning `agent` (or `None`).
    #[must_use]
    pub fn new(agent: Option<FoundAgent>) -> Self {
        let program = agent.as_ref().map(|a| (a.kind, default_program(a.kind)));
        Self {
            reply: Mutex::new(Ok(agent)),
            program: Mutex::new(program),
            calls: AtomicUsize::new(0),
        }
    }

    /// A finder that fails.
    #[must_use]
    pub fn failing() -> Self {
        Self {
            reply: Mutex::new(Err(FindError::Unavailable("fake finder failed".into()))),
            program: Mutex::new(None),
            calls: AtomicUsize::new(0),
        }
    }

    /// How many times [`AgentFinder::find`] was called.
    #[must_use]
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// Removes the program path returned by [`AgentFinder::program`].
    pub fn clear_program(&self) {
        *self
            .program
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// Sets the selected program path returned by [`AgentFinder::program`].
    #[must_use]
    pub fn with_program(self, kind: AgentKind, program: impl Into<PathBuf>) -> Self {
        *self
            .program
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((kind, program.into()));
        self
    }

    /// Changes the next replies.
    pub fn set(&self, reply: Result<Option<FoundAgent>, FindError>) {
        *self
            .reply
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = reply;
    }
}

fn default_program(kind: AgentKind) -> PathBuf {
    std::env::temp_dir().join(format!("batonly-fake-{}", kind.id()))
}

impl AgentFinder for FakeFinder {
    fn saved_program(&self, _kind: AgentKind, path: &Path) -> Option<PathBuf> {
        Some(path.to_owned())
    }

    fn find(&self) -> Result<Option<FoundAgent>, FindError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.reply
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn program(&self, kind: AgentKind) -> Option<PathBuf> {
        self.program
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .filter(|(k, _)| *k == kind)
            .map(|(_, p)| p.clone())
    }
}

/// An in-memory skills store: every skill starts off until a test switches
/// it on; [`SetupSkills::switched_on_folder`] builds a folder holding one
/// folder per enabled skill.
#[derive(Debug)]
pub struct FakeSkills {
    rows: Mutex<Vec<SkillRow>>,
    folder: PathBuf,
    list_fail: AtomicBool,
    set_fail: AtomicBool,
    folder_fail: AtomicBool,
    list_calls: AtomicUsize,
    set_calls: AtomicUsize,
    folder_calls: AtomicUsize,
}

impl FakeSkills {
    /// A skills fake with `rows` and a switched-on folder at `folder`.
    #[must_use]
    pub fn new(rows: Vec<SkillRow>, folder: impl Into<PathBuf>) -> Self {
        Self {
            rows: Mutex::new(rows),
            folder: folder.into(),
            list_fail: AtomicBool::new(false),
            set_fail: AtomicBool::new(false),
            folder_fail: AtomicBool::new(false),
            list_calls: AtomicUsize::new(0),
            set_calls: AtomicUsize::new(0),
            folder_calls: AtomicUsize::new(0),
        }
    }

    /// A skills fake with available, off skills named `names`.
    #[must_use]
    pub fn off(names: &[&str], folder: impl Into<PathBuf>) -> Self {
        let rows = names
            .iter()
            .map(|name| SkillRow {
                name: (*name).to_owned(),
                label: (*name).to_owned(),
                description: String::new(),
                enabled: false,
                available: true,
                why: None,
            })
            .collect();
        Self::new(rows, folder)
    }

    /// Makes listing fail.
    pub fn fail_list(&self) {
        self.list_fail.store(true, Ordering::SeqCst);
    }

    /// Makes switching a skill fail.
    pub fn fail_set(&self) {
        self.set_fail.store(true, Ordering::SeqCst);
    }

    /// Makes building the switched-on folder fail.
    pub fn fail_folder(&self) {
        self.folder_fail.store(true, Ordering::SeqCst);
    }

    /// How many times [`SetupSkills::list`] was called.
    #[must_use]
    pub fn list_calls(&self) -> usize {
        self.list_calls.load(Ordering::SeqCst)
    }

    /// How many times [`SetupSkills::set_switched_on`] was called.
    #[must_use]
    pub fn set_calls(&self) -> usize {
        self.set_calls.load(Ordering::SeqCst)
    }

    /// How many times [`SetupSkills::switched_on_folder`] was called.
    #[must_use]
    pub fn folder_calls(&self) -> usize {
        self.folder_calls.load(Ordering::SeqCst)
    }

    /// The current rows, cloned.
    #[must_use]
    pub fn rows(&self) -> Vec<SkillRow> {
        self.rows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl SetupSkills for FakeSkills {
    fn list(&self, _agent: AgentKind) -> Result<Vec<SkillRow>, SkillsError> {
        self.list_calls.fetch_add(1, Ordering::SeqCst);
        if self.list_fail.load(Ordering::SeqCst) {
            return Err(SkillsError::Unavailable("fake list failed".into()));
        }
        Ok(self.rows())
    }

    fn set_switched_on(&self, _agent: AgentKind, name: &str, on: bool) -> Result<(), SkillsError> {
        self.set_calls.fetch_add(1, Ordering::SeqCst);
        if self.set_fail.load(Ordering::SeqCst) {
            return Err(SkillsError::Refused("fake switch refused".into()));
        }
        let mut rows = self
            .rows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(row) = rows.iter_mut().find(|row| row.name == name) else {
            return Err(SkillsError::Refused("no such skill".into()));
        };
        if on && !row.available {
            return Err(SkillsError::Refused("skill cannot be offered".into()));
        }
        row.enabled = on;
        Ok(())
    }

    fn switched_on_folder(&self, _agent: AgentKind) -> Result<PathBuf, SkillsError> {
        self.folder_calls.fetch_add(1, Ordering::SeqCst);
        if self.folder_fail.load(Ordering::SeqCst) {
            return Err(SkillsError::Unavailable("fake folder failed".into()));
        }
        if self.folder.exists() {
            fs::remove_dir_all(&self.folder)
                .map_err(|error| SkillsError::Unavailable(error.to_string()))?;
        }
        fs::create_dir_all(&self.folder)
            .map_err(|error| SkillsError::Unavailable(error.to_string()))?;
        for row in self.rows() {
            if !row.enabled {
                continue;
            }
            let dir = self.folder.join(&row.name);
            fs::create_dir_all(&dir)
                .map_err(|error| SkillsError::Unavailable(error.to_string()))?;
            fs::write(
                dir.join("SKILL.md"),
                format!("---\nname: {}\n---\n", row.name),
            )
            .map_err(|error| SkillsError::Unavailable(error.to_string()))?;
        }
        Ok(self.folder.clone())
    }
}

/// An in-memory sign-in state with a planted sign-in value the flow must
/// never see or store.
#[derive(Debug)]
pub struct FakeSignIn {
    state: Mutex<SignInState>,
    token: &'static str,
    start_result: Mutex<Option<Result<SignInState, SignInError>>>,
    state_error: Mutex<Option<SignInError>>,
    state_calls: AtomicUsize,
    starts: AtomicUsize,
    state_for_calls: Mutex<Vec<AgentKind>>,
    start_for_calls: Mutex<Vec<(AgentKind, Option<PathBuf>)>>,
}

impl FakeSignIn {
    /// A sign-in fake starting in `state`, holding a planted token that is
    /// never handed to the flow.
    #[must_use]
    pub fn new(state: SignInState) -> Self {
        Self {
            state: Mutex::new(state),
            token: "fake-sign-in-token-never-stored",
            start_result: Mutex::new(None),
            state_error: Mutex::new(None),
            state_calls: AtomicUsize::new(0),
            starts: AtomicUsize::new(0),
            state_for_calls: Mutex::new(Vec::new()),
            start_for_calls: Mutex::new(Vec::new()),
        }
    }

    /// The planted sign-in value, for tests that check it is never stored.
    #[must_use]
    pub fn token(&self) -> &'static str {
        self.token
    }

    /// Sets the state directly.
    pub fn set_state(&self, state: SignInState) {
        *self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = state;
    }

    /// Makes [`SignIn::state`] fail.
    pub fn fail_state(&self, error: SignInError) {
        *self
            .state_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(error);
    }

    /// Sets what [`SignIn::start`] answers and sets as the new state.
    pub fn set_start_result(&self, result: Result<SignInState, SignInError>) {
        *self
            .start_result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(result);
    }

    /// How many times [`SignIn::state`] was called.
    #[must_use]
    pub fn state_calls(&self) -> usize {
        self.state_calls.load(Ordering::SeqCst)
    }

    /// How many times [`SignIn::start`] was called.
    #[must_use]
    pub fn starts(&self) -> usize {
        self.starts.load(Ordering::SeqCst)
    }

    /// The agent kinds passed to [`SignIn::state_for`], in call order.
    #[must_use]
    pub fn state_for_kinds(&self) -> Vec<AgentKind> {
        self.state_for_calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The (kind, recorded program) pairs passed to [`SignIn::start_for`],
    /// in call order.
    #[must_use]
    pub fn start_for_calls(&self) -> Vec<(AgentKind, Option<PathBuf>)> {
        self.start_for_calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl SignIn for FakeSignIn {
    fn state(&self) -> Result<SignInState, SignInError> {
        self.state_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(error) = self
            .state_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            return Err(error);
        }
        Ok(*self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    fn start(&self) -> Result<SignInState, SignInError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        let result = self
            .start_result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .unwrap_or(Ok(SignInState::SignedIn));
        if let Ok(state) = result {
            self.set_state(state);
        }
        result
    }

    fn state_for(&self, kind: AgentKind) -> Result<SignInState, SignInError> {
        self.state_for_calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(kind);
        self.state()
    }

    fn start_for(
        &self,
        kind: AgentKind,
        program: Option<PathBuf>,
    ) -> Result<SignInState, SignInError> {
        self.start_for_calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((kind, program));
        self.start()
    }
}

/// A simple supported Claude Code agent for tests.
#[must_use]
pub fn found_claude(version: &str) -> FoundAgent {
    FoundAgent {
        kind: AgentKind::ClaudeCode,
        version: Some(version.to_owned()),
        supported: true,
    }
}

/// A simple supported Codex agent for tests.
#[must_use]
pub fn found_codex(version: &str) -> FoundAgent {
    FoundAgent {
        kind: AgentKind::Codex,
        version: Some(version.to_owned()),
        supported: true,
    }
}

/// Reads the names of the folders directly inside `dir`.
///
/// # Errors
///
/// Returns the folder's I/O error.
pub fn folder_names(dir: &Path) -> Result<Vec<String>, std::io::Error> {
    let mut names: Vec<String> = fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    Ok(names)
}
