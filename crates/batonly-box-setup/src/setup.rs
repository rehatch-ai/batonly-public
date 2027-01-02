//! The setup-once flow: state, gating, one-time sign-in and the saved
//! completion record.
//!
//! The flow is built from three small interfaces so tests run with fakes and
//! no real box: [`AgentFinder`] (the merged agent-finder slice), [`SetupSkills`]
//! (the merged skills slice, X8) and [`SignIn`] (X0/X3). Sign-in and skill
//! values stay in those interfaces; this module only keeps the owner's
//! acceptance and the completion record.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

/// The exact sharing-step words approved by the owner (used by X10).
pub const SHARING_STEP_WORDS: &str = "Your agent works for your friend on your computer, in a closed-off space, using your sign-in. A friend's task can get to the sign-in your agent uses and might use your account's connections. Share only with someone you trust. A personal subscription is meant for your own use.";

/// The exact tick text approved by the owner (used by X10).
pub const SHARING_STEP_TICK: &str = "I understand, and I choose to share.";

/// The version of the approved sharing-step words and tick text. An
/// acceptance made for another version is refused.
pub const SHARING_STEP_WORDS_VERSION: u32 = 2;

/// The saved completion record's format version.
pub const SETUP_RECORD_VERSION: u32 = 1;

/// The completion record's file name under the app's state folder.
pub const SETUP_RECORD_FILE: &str = "box-setup.json";

/// The most bytes a setup record may hold.
const MAX_RECORD_BYTES: u64 = 64 * 1024;

/// Which installed agent program the setup is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentKind {
    /// Claude Code.
    ClaudeCode,
    /// Codex.
    Codex,
}

impl AgentKind {
    /// The stable kebab-case ID used by the app, the sharing folder and the
    /// skills switches (`claude-code`, `codex`).
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
        }
    }
}

/// One agent install the finder found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FoundAgent {
    /// Which agent program it is.
    pub kind: AgentKind,
    /// Its version, when the finder could read one.
    pub version: Option<String>,
    /// Whether it may be shared (supported version and trust check).
    pub supported: bool,
}

/// Why finding the agent failed. The message is for logs; the UI gets the
/// code from [`FindError::code`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FindError {
    /// No finder is available in this build or the lookup failed.
    #[error("the agent could not be checked: {0}")]
    Unavailable(String),
}

impl FindError {
    /// The stable code shown to the owner.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        "find_failed"
    }
}

/// Finds the installed agent programs (slice-local shape of the agent finder
/// interface; replace with its adapter when merged).
pub trait AgentFinder: Send + Sync {
    /// Returns the agent to set up, or `None` when none is installed.
    ///
    /// # Errors
    ///
    /// [`FindError`] when the check itself could not run.
    fn find(&self) -> Result<Option<FoundAgent>, FindError>;

    /// Returns every installed agent (Claude Code and Codex when both are
    /// installed), so both can appear; the default wraps [`Self::find`].
    ///
    /// # Errors
    ///
    /// [`FindError`] when the check itself could not run.
    fn find_all(&self) -> Result<Vec<FoundAgent>, FindError> {
        Ok(self.find()?.into_iter().collect())
    }

    /// Recheck the recorded path in place, even if it is no longer on PATH.
    /// Return the live version only when eligible for boxed sharing.
    fn saved_version(&self, kind: AgentKind, program: &Path) -> Option<String>;

    /// Keep the sharing sign-in adapter on the same agent during recovery.
    fn select(&self, _kind: AgentKind) {}

    /// The absolute installed program path selected for `kind`, when the
    /// finder keeps it. Written into the completion record so the connector
    /// runs the same program the owner set up; the default (test fakes) is
    /// `None`.
    fn program(&self, kind: AgentKind) -> Option<PathBuf> {
        let _ = kind;
        None
    }
}

/// One skill row as the setup screen shows it (the same shape as X8's
/// `SkillRow`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillRow {
    /// The skill's folder name and stable ID.
    pub name: String,
    /// The display label.
    pub label: String,
    /// Its one-line description (empty when unavailable).
    #[serde(default)]
    pub description: String,
    /// Whether the owner switched it on. Every skill starts off.
    pub enabled: bool,
    /// Whether it can be switched on now.
    pub available: bool,
    /// Why it cannot be switched on, when `available` is false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// Why a skills operation failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SkillsError {
    /// Skills cannot be listed or copied in this build or from this folder.
    #[error("skills are unavailable: {0}")]
    Unavailable(String),
    /// The skill cannot be switched on (unknown, unsafe or changed).
    #[error("skill refused: {0}")]
    Refused(String),
}

/// Lists skills and switches them on or off, and builds the folder holding
/// only the switched-on skills (slice-local shape of X8's skills interface;
/// replace with its adapter when merged).
pub trait SetupSkills: Send + Sync {
    /// Lists every skill of `agent`, off by default.
    ///
    /// # Errors
    ///
    /// [`SkillsError`] when the list cannot be read.
    fn list(&self, agent: AgentKind) -> Result<Vec<SkillRow>, SkillsError>;

    /// Switches `name` on or off for `agent`.
    ///
    /// # Errors
    ///
    /// [`SkillsError`] when the switch cannot be saved or the skill cannot
    /// be switched on.
    fn set_switched_on(&self, agent: AgentKind, name: &str, on: bool) -> Result<(), SkillsError>;

    /// Builds (or returns) the folder holding exactly the switched-on
    /// skills for `agent`.
    ///
    /// # Errors
    ///
    /// [`SkillsError`] when the folder cannot be built.
    fn switched_on_folder(&self, agent: AgentKind) -> Result<PathBuf, SkillsError>;
}

/// What a sign-in is doing now (the X0 [`SignIn`] states).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignInState {
    /// Nobody is signed in.
    SignedOut,
    /// A sign-in is in progress.
    SigningIn,
    /// The sharing folder's sign-in is usable.
    SignedIn,
    /// The person must act before the sign-in can continue.
    NeedsAttention,
}

/// Why a sign-in operation failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SignInError {
    /// No real box backend exists in this build, so no sign-in box runs.
    #[error("no real box is available in this build")]
    NoRealBox,
    /// Sign-in is unavailable here.
    #[error("sign-in unavailable: {0}")]
    Unavailable(String),
    /// The sign-in interface failed.
    #[error("sign-in failed: {0}")]
    Failed(String),
}

impl SignInError {
    /// The stable code shown to the owner.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::NoRealBox => "no_real_box",
            Self::Unavailable(_) | Self::Failed(_) => "sign_in_failed",
        }
    }
}

/// Reports and starts the agent's one-time sign-in (slice-local shape of the
/// X0 [`SignIn`] interface; replace with its adapter when merged).
///
/// Implementations keep the sign-in inside the sharing folder and the box;
/// they never hand a sign-in value back.
pub trait SignIn: Send + Sync {
    /// Reads the current sign-in state.
    ///
    /// # Errors
    ///
    /// [`SignInError`] when the state cannot be read.
    fn state(&self) -> Result<SignInState, SignInError>;

    /// Starts a sign-in if none is in progress and returns the new state.
    ///
    /// # Errors
    ///
    /// [`SignInError`] when the sign-in cannot start.
    fn start(&self) -> Result<SignInState, SignInError>;
}

/// A stable code crossing to the web view, as `{code}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Coded {
    /// The code.
    pub code: &'static str,
}

impl Coded {
    fn of(code: &'static str) -> Self {
        Self { code }
    }
}

/// What still blocks "Continue", in a stable byte order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Blocker {
    /// The saved completion record cannot be read.
    RecordUnreadable,
    /// Checking for the agent failed.
    FindFailed,
    /// No installed agent was found.
    NoAgent,
    /// The found agent is not supported yet.
    AgentNotSupported,
    /// The skills could not be read.
    SkillsFailed,
    /// The box accepting the sharing step is not ticked.
    NotAccepted,
    /// Reading or starting sign-in failed.
    SignInFailed,
    /// The one-time sign-in is not done yet.
    SignInRequired,
}

/// Why a setup action was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SetupError {
    /// The saved completion record cannot be read.
    #[error("the setup record cannot be read")]
    RecordUnreadable,
    /// No installed agent was found.
    #[error("no installed agent was found")]
    NoAgent,
    /// The installed agent is not supported yet.
    #[error("this version of the agent is not supported yet")]
    AgentNotSupported,
    /// Checking for the agent failed.
    #[error("the agent could not be checked")]
    FindFailed,
    /// A skills operation failed.
    #[error("skills failed")]
    SkillsFailed,
    /// A skill switch was refused.
    #[error("the skill could not be switched")]
    SkillFailed,
    /// The sharing-step box is not ticked (or was ticked for older words).
    #[error("the sharing step was not accepted")]
    NotAccepted,
    /// The accepted words are not the approved words of this version.
    #[error("the sharing-step words changed")]
    WordsChanged,
    /// The sign-in is not done yet.
    #[error("sign-in is not done yet")]
    SignInRequired,
    /// Reading or starting sign-in failed.
    #[error("sign-in failed")]
    SignInFailed,
    /// The build has no real box backend, so sign-in cannot start.
    #[error("no real box is available in this build")]
    NoRealBox,
    /// The finder did not provide an absolute program path to save.
    #[error("the installed agent program path is missing")]
    ProgramMissing,
    /// Setup was already completed.
    #[error("setup is already complete")]
    AlreadyComplete,
    /// The completion record could not be saved.
    #[error("the setup record could not be saved")]
    SaveFailed,
}

impl SetupError {
    /// The stable code crossing to the web view.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::RecordUnreadable => "record_unreadable",
            Self::NoAgent => "no_agent",
            Self::AgentNotSupported => "agent_not_supported",
            Self::FindFailed => "find_failed",
            Self::SkillsFailed => "skills_failed",
            Self::SkillFailed => "skill_failed",
            Self::NotAccepted => "not_accepted",
            Self::WordsChanged => "words_changed",
            Self::SignInRequired => "sign_in_required",
            Self::SignInFailed => "sign_in_failed",
            Self::NoRealBox => "no_real_box",
            Self::ProgramMissing => "program_missing",
            Self::AlreadyComplete => "already_complete",
            Self::SaveFailed => "save_failed",
        }
    }
}

/// The sign-in part of the setup view.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SignInView {
    /// The state when it could be read.
    pub state: Option<SignInState>,
    /// Why the state could not be read, as `{code}`.
    pub error: Option<Coded>,
}

/// The saved completion summary, shown once setup is done.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CompletedView {
    /// The agent setup finished for.
    pub agent: AgentKind,
    /// Its version when setup finished.
    pub version: Option<String>,
    /// The sharing-step words version the owner accepted.
    pub words_version: u32,
}

/// What the setup screen shows and what "Continue" needs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SetupView {
    /// Whether setup is already complete.
    pub complete: bool,
    /// The agent whose saved setup needs a new program check.
    pub recovery_agent: Option<AgentKind>,
    /// The found agent, when one was found.
    pub agent: Option<FoundAgent>,
    /// Why checking for the agent failed.
    pub find_error: Option<Coded>,
    /// The agent's skills, every one off until switched on.
    pub skills: Vec<SkillRow>,
    /// Why the skills could not be read.
    pub skills_error: Option<Coded>,
    /// The one-time sign-in's state.
    pub sign_in: SignInView,
    /// Whether the owner ticked the sharing-step box in this run.
    pub accepted: bool,
    /// The approved sharing-step words version the tick box is for.
    pub words_version: u32,
    /// Everything still blocking "Continue".
    pub blockers: Vec<Blocker>,
    /// Whether "Continue" can be pressed.
    pub can_continue: bool,
    /// The completed setup summary, when complete.
    pub completed: Option<CompletedView>,
    /// Why the saved record could not be read.
    pub record_error: Option<Coded>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SetupRecord {
    version: u32,
    completed: bool,
    agent: AgentKind,
    agent_version: Option<String>,
    /// The absolute program path selected at completion; owner-only record,
    /// never logged or returned to the page. Older records may lack it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    program: Option<String>,
    // Older records can identify the agent without proving consent.
    #[serde(default)]
    words_version: u32,
    #[serde(default)]
    words: String,
    #[serde(default)]
    tick: String,
}

impl SetupRecord {
    fn current_consent(&self) -> bool {
        self.words_version == SHARING_STEP_WORDS_VERSION
            && self.words == SHARING_STEP_WORDS
            && self.tick == SHARING_STEP_TICK
    }
}

/// The owner's setup-once flow over the finder, skills and sign-in
/// interfaces.
pub struct SetupOnce {
    state_dir: PathBuf,
    finder: Arc<dyn AgentFinder>,
    skills: Arc<dyn SetupSkills>,
    sign_in: Arc<dyn SignIn>,
    accepted: AtomicBool,
}

impl SetupOnce {
    /// Builds the flow for `state_dir` (where `box-setup.json` is kept) over
    /// the three interfaces. Nothing is written until "Continue" completes.
    #[must_use]
    pub fn new(
        state_dir: impl Into<PathBuf>,
        finder: Arc<dyn AgentFinder>,
        skills: Arc<dyn SetupSkills>,
        sign_in: Arc<dyn SignIn>,
    ) -> Self {
        Self {
            state_dir: state_dir.into(),
            finder,
            skills,
            sign_in,
            accepted: AtomicBool::new(false),
        }
    }

    /// Read the saved agent and check its exact program without discovering
    /// alternatives or opening skills and sign-in.
    #[must_use]
    pub fn saved_status(&self) -> Option<(AgentKind, Option<String>, bool)> {
        let record = self.completed_record().ok()??;
        let live = self.current_version(&record);
        let ready = live.is_some();
        Some((record.agent, live.or(record.agent_version), ready))
    }

    fn current_version(&self, record: &SetupRecord) -> Option<String> {
        if !record.current_consent() {
            return None;
        }
        record
            .program
            .as_deref()
            .and_then(validate_program)
            .and_then(|program| self.finder.saved_version(record.agent, Path::new(&program)))
    }

    /// Recheck the saved program before reporting setup complete.
    #[must_use]
    pub fn view(&self) -> SetupView {
        match load_record(&self.state_dir) {
            Err(error) => self.blocked_by_record(&error),
            Ok(Some(mut record)) => {
                if let Some(version) = self.current_version(&record) {
                    record.agent_version = Some(version);
                    Self::completed_view(&record)
                } else {
                    self.partial_view(Some(&record))
                }
            }
            Ok(None) => self.partial_view(None),
        }
    }

    fn blocked_by_record(&self, error: &SetupError) -> SetupView {
        SetupView {
            complete: false,
            recovery_agent: None,
            agent: None,
            find_error: None,
            skills: Vec::new(),
            skills_error: None,
            sign_in: SignInView {
                state: None,
                error: None,
            },
            accepted: self.accepted.load(Ordering::SeqCst),
            words_version: SHARING_STEP_WORDS_VERSION,
            blockers: vec![Blocker::RecordUnreadable],
            can_continue: false,
            completed: None,
            record_error: Some(Coded::of(error.code())),
        }
    }

    fn completed_view(record: &SetupRecord) -> SetupView {
        SetupView {
            complete: true,
            recovery_agent: None,
            agent: Some(FoundAgent {
                kind: record.agent,
                version: record.agent_version.clone(),
                supported: true,
            }),
            find_error: None,
            skills: Vec::new(),
            skills_error: None,
            sign_in: SignInView {
                state: None,
                error: None,
            },
            accepted: true,
            words_version: record.words_version,
            blockers: Vec::new(),
            can_continue: false,
            completed: Some(CompletedView {
                agent: record.agent,
                version: record.agent_version.clone(),
                words_version: record.words_version,
            }),
            record_error: None,
        }
    }

    fn partial_view(&self, legacy: Option<&SetupRecord>) -> SetupView {
        let accepted = self.accepted_for(legacy);
        let mut blockers = Vec::new();
        let mut agent = None;
        let mut find_error = None;
        let mut skills = Vec::new();
        let mut skills_error = None;
        let mut sign_in = SignInView {
            state: None,
            error: None,
        };

        if let Ok(chosen) = self.choose_agent(legacy) {
            if let Some(found) = chosen {
                if found.supported {
                    if let Ok(rows) = self.skills.list(found.kind) {
                        skills = rows;
                    } else {
                        skills_error = Some(Coded::of("skills_failed"));
                        blockers.push(Blocker::SkillsFailed);
                    }
                    match self.sign_in.state() {
                        Ok(state) => sign_in.state = Some(state),
                        Err(error) => {
                            sign_in.error = Some(Coded::of(error.code()));
                            blockers.push(Blocker::SignInFailed);
                        }
                    }
                    if sign_in.error.is_none()
                        && sign_in
                            .state
                            .is_some_and(|state| state != SignInState::SignedIn)
                    {
                        blockers.push(Blocker::SignInRequired);
                    }
                } else {
                    blockers.push(Blocker::AgentNotSupported);
                }
                agent = Some(found);
            } else {
                // Show which agent needs reinstalling without substituting another.
                agent = legacy.map(|record| FoundAgent {
                    kind: record.agent,
                    version: None,
                    supported: false,
                });
                blockers.push(Blocker::NoAgent);
            }
        } else {
            find_error = Some(Coded::of("find_failed"));
            blockers.push(Blocker::FindFailed);
        }

        if !accepted {
            blockers.push(Blocker::NotAccepted);
        }
        blockers.sort_by_key(|b| blocker_order(*b));
        let can_continue = blockers.is_empty();

        SetupView {
            complete: false,
            recovery_agent: legacy.filter(|r| r.current_consent()).map(|r| r.agent),
            agent,
            find_error,
            skills,
            skills_error,
            sign_in,
            accepted,
            words_version: SHARING_STEP_WORDS_VERSION,
            blockers,
            can_continue,
            completed: None,
            record_error: None,
        }
    }

    fn completed_record(&self) -> Result<Option<SetupRecord>, SetupError> {
        load_record(&self.state_dir)
    }

    fn editable_record(&self) -> Result<Option<SetupRecord>, SetupError> {
        let saved = self.completed_record()?;
        if saved
            .as_ref()
            .is_some_and(|record| self.current_version(record).is_some())
        {
            return Err(SetupError::AlreadyComplete);
        }
        Ok(saved)
    }

    fn accepted_for(&self, saved: Option<&SetupRecord>) -> bool {
        saved.is_some_and(SetupRecord::current_consent) || self.accepted.load(Ordering::SeqCst)
    }

    fn choose_agent(&self, saved: Option<&SetupRecord>) -> Result<Option<FoundAgent>, FindError> {
        let found = self.finder.find_all()?;
        let mut candidates = found
            .into_iter()
            .filter(|a| saved.is_none_or(|r| r.agent == a.kind));
        let chosen = candidates
            .clone()
            .find(|a| a.supported)
            .or_else(|| candidates.next());
        if let Some(agent) = &chosen {
            self.finder.select(agent.kind);
        }
        Ok(chosen)
    }

    fn required_agent(&self, saved: Option<&SetupRecord>) -> Result<FoundAgent, SetupError> {
        let agent = self
            .choose_agent(saved)
            .map_err(|_| SetupError::FindFailed)?
            .ok_or(SetupError::NoAgent)?;
        if !agent.supported {
            return Err(SetupError::AgentNotSupported);
        }
        Ok(agent)
    }

    fn map_sign_in(error: &SignInError) -> SetupError {
        match error {
            SignInError::NoRealBox => SetupError::NoRealBox,
            SignInError::Unavailable(_) | SignInError::Failed(_) => SetupError::SignInFailed,
        }
    }

    /// Ticks or clears the one box accepting the sharing-step words, for the
    /// given words version.
    ///
    /// # Errors
    ///
    /// [`SetupError::AlreadyComplete`] once setup finished,
    /// [`SetupError::RecordUnreadable`] when the saved record cannot be read,
    /// or [`SetupError::WordsChanged`] when `words_version` is not the
    /// approved version.
    pub fn set_accepted(
        &self,
        accepted: bool,
        words_version: u32,
    ) -> Result<SetupView, SetupError> {
        // The saved tick is read-only even while the program is missing.
        if self
            .completed_record()?
            .as_ref()
            .is_some_and(SetupRecord::current_consent)
        {
            return Err(SetupError::AlreadyComplete);
        }
        if words_version != SHARING_STEP_WORDS_VERSION {
            return Err(SetupError::WordsChanged);
        }
        self.accepted.store(accepted, Ordering::SeqCst);
        Ok(self.view())
    }

    /// Switches one skill on or off for the found agent.
    ///
    /// # Errors
    ///
    /// [`SetupError::AlreadyComplete`], [`SetupError::RecordUnreadable`],
    /// [`SetupError::NoAgent`], [`SetupError::AgentNotSupported`],
    /// [`SetupError::FindFailed`] or [`SetupError::SkillFailed`].
    pub fn set_skill(&self, name: &str, on: bool) -> Result<SetupView, SetupError> {
        let agent = self.required_agent(self.editable_record()?.as_ref())?;
        self.skills
            .set_switched_on(agent.kind, name, on)
            .map_err(|_| SetupError::SkillFailed)?;
        Ok(self.view())
    }

    /// Starts the one-time sign-in through the [`SignIn`] interface. A
    /// sign-in already done or under way is not started again.
    ///
    /// # Errors
    ///
    /// [`SetupError::AlreadyComplete`], [`SetupError::RecordUnreadable`],
    /// [`SetupError::NoAgent`], [`SetupError::AgentNotSupported`],
    /// [`SetupError::FindFailed`], [`SetupError::SignInFailed`] or
    /// [`SetupError::NoRealBox`].
    pub fn start_sign_in(&self) -> Result<SetupView, SetupError> {
        self.required_agent(self.editable_record()?.as_ref())?;
        let state = self.sign_in.state().map_err(|e| Self::map_sign_in(&e))?;
        match state {
            SignInState::SignedIn | SignInState::SigningIn => {}
            SignInState::SignedOut | SignInState::NeedsAttention => {
                self.sign_in.start().map_err(|e| Self::map_sign_in(&e))?;
            }
        }
        Ok(self.view())
    }

    /// Checks every step again, builds the folder holding only the
    /// switched-on skills, saves the completion record and returns the
    /// completed view. A still-eligible saved program needs no other setup work.
    ///
    /// # Errors
    ///
    /// [`SetupError`] with the first step still blocking, or
    /// [`SetupError::SaveFailed`] when the record cannot be written.
    pub fn continue_setup(&self) -> Result<SetupView, SetupError> {
        let existing = self.completed_record()?;
        if let Some(record) = existing.as_ref()
            && let Some(version) = self.current_version(record)
        {
            let mut current = record.clone();
            current.agent_version = Some(version);
            return Ok(Self::completed_view(&current));
        }
        let agent = self.required_agent(existing.as_ref())?;
        if !self.accepted_for(existing.as_ref()) {
            return Err(SetupError::NotAccepted);
        }
        self.skills
            .list(agent.kind)
            .map_err(|_| SetupError::SkillsFailed)?;
        self.skills
            .switched_on_folder(agent.kind)
            .map_err(|_| SetupError::SkillsFailed)?;
        match self.sign_in.state().map_err(|e| Self::map_sign_in(&e))? {
            SignInState::SignedIn => {}
            SignInState::SignedOut | SignInState::SigningIn | SignInState::NeedsAttention => {
                return Err(SetupError::SignInRequired);
            }
        }
        let program = self
            .finder
            .program(agent.kind)
            .ok_or(SetupError::ProgramMissing)?;
        let program =
            validate_program(&program.to_string_lossy()).ok_or(SetupError::ProgramMissing)?;
        let record = SetupRecord {
            version: SETUP_RECORD_VERSION,
            completed: true,
            agent: agent.kind,
            agent_version: agent.version,
            program: Some(program),
            words_version: SHARING_STEP_WORDS_VERSION,
            words: SHARING_STEP_WORDS.to_owned(),
            tick: SHARING_STEP_TICK.to_owned(),
        };
        save_record(&self.state_dir, &record)?;
        self.accepted.store(false, Ordering::SeqCst);
        Ok(Self::completed_view(&record))
    }
}

fn validate_program(program: &str) -> Option<String> {
    let program = program.trim();
    if program.is_empty()
        || program.len() > 4096
        || program.chars().any(char::is_control)
        || !Path::new(program).is_absolute()
    {
        return None;
    }
    Some(program.to_owned())
}

/// A stable order for blockers so the view is deterministic.
fn blocker_order(blocker: Blocker) -> u8 {
    match blocker {
        Blocker::RecordUnreadable => 0,
        Blocker::FindFailed => 1,
        Blocker::NoAgent => 2,
        Blocker::AgentNotSupported => 3,
        Blocker::SkillsFailed => 4,
        Blocker::NotAccepted => 5,
        Blocker::SignInFailed => 6,
        Blocker::SignInRequired => 7,
    }
}

fn record_path(state_dir: &Path) -> PathBuf {
    state_dir.join(SETUP_RECORD_FILE)
}

fn load_record(state_dir: &Path) -> Result<Option<SetupRecord>, SetupError> {
    let path = record_path(state_dir);
    match fs::symlink_metadata(&path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(SetupError::RecordUnreadable);
            }
            if meta.len() > MAX_RECORD_BYTES {
                return Err(SetupError::RecordUnreadable);
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(SetupError::RecordUnreadable),
    }
    let text = fs::read_to_string(&path).map_err(|_| SetupError::RecordUnreadable)?;
    let record: SetupRecord =
        serde_json::from_str(&text).map_err(|_| SetupError::RecordUnreadable)?;
    if record.version != SETUP_RECORD_VERSION || !record.completed {
        return Ok(None);
    }
    Ok(Some(record))
}

/// Require the existing sharing tick for the current warning, agent and program.
/// Agent updates at the same path do not change the owner's choice.
#[must_use]
pub fn sharing_acknowledged(root: &Path, agent: &str, program: &Path) -> bool {
    matches!(load_record(root), Ok(Some(record)) if record.current_consent() && record.agent.id() == agent
        && record.program.as_deref().map(Path::new) == Some(program))
}

fn save_record(state_dir: &Path, record: &SetupRecord) -> Result<(), SetupError> {
    ensure_plain_dir(state_dir)?;
    let dest = record_path(state_dir);
    match fs::symlink_metadata(&dest) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
            return Err(SetupError::SaveFailed);
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(SetupError::SaveFailed),
    }
    let json = serde_json::to_vec_pretty(record).map_err(|_| SetupError::SaveFailed)?;
    let mut tmp = None;
    for attempt in 0..32u32 {
        let candidate = state_dir.join(format!(
            ".{SETUP_RECORD_FILE}.{}.{attempt}.tmp",
            std::process::id()
        ));
        match new_private_file(&candidate) {
            Ok(file) => {
                tmp = Some((candidate, file));
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(SetupError::SaveFailed),
        }
    }
    let Some((tmp_path, mut file)) = tmp else {
        return Err(SetupError::SaveFailed);
    };
    let write = (|| -> io::Result<()> {
        file.write_all(&json)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, &dest)?;
        Ok(())
    })();
    if write.is_err() {
        let _ = fs::remove_file(&tmp_path);
        return Err(SetupError::SaveFailed);
    }
    Ok(())
}

fn ensure_plain_dir(path: &Path) -> Result<(), SetupError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(SetupError::SaveFailed);
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(path).map_err(|_| SetupError::SaveFailed)?;
            let meta = fs::symlink_metadata(path).map_err(|_| SetupError::SaveFailed)?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(SetupError::SaveFailed);
            }
            tighten_dir(path);
            Ok(())
        }
        Err(_) => Err(SetupError::SaveFailed),
    }
}

#[cfg(unix)]
fn tighten_dir(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn tighten_dir(_path: &Path) {}

fn new_private_file(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod recovery_tests;
