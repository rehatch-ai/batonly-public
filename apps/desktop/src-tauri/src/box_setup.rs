//! The owner's setup-once flow (Phase 3, slice X10) over the box setup
//! interfaces in `batonly-box-setup`.
//!
//! The completion record lives in `<data dir>/box-setup.json`; the flow never
//! reads or stores a sign-in value, and after completion its state reads do
//! no work and ask the finder, skills and sign-in nothing.
//!
//! **Adapters (replace on rebase).** The installed-agent finder uses the
//! merged finder interface (`batonly_connector::runtime::acp::find`). The
//! sharing sign-in folder (X3, `batonly-box-signin`) is merged and implements
//! the X0 `SignIn`; the setup flow still needs its provider, friend folder
//! and box upstream wired here, so the adapter below keeps the seam and
//! refuses with `no_real_box`. The skills store (X8) is merged but not wired
//! into this desktop adapter yet; its adapter refuses with `skills_failed`.
//! They never
//! launch an agent outside a box and, in particular, a release build with no
//! real box refuses sign-in with `no_real_box`. No X0-owned file is edited;
//! replace the two adapter bodies when those pieces are wired and delete this
//! note.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use batonly_box_setup::{
    AgentFinder, AgentKind, FindError, FoundAgent, SetupError, SetupOnce, SetupSkills, SetupView,
    SignIn, SignInError, SignInState, SkillRow, SkillsError,
};
use batonly_connector::runtime::acp::find;
use tauri::State;

use crate::billing::IpcError;

/// Finds the installed Claude Code through the merged finder interface.
#[derive(Debug)]
pub struct DesktopAgentFinder {
    scratch: PathBuf,
    path_env: Option<OsString>,
    dirs: Vec<PathBuf>,
}

impl DesktopAgentFinder {
    fn new(data_dir: &Path) -> Self {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        Self {
            scratch: data_dir.join("claude-version-check"),
            path_env: std::env::var_os("PATH"),
            dirs: find::usual_dirs(home.as_deref()),
        }
    }

    #[cfg(all(test, unix))]
    fn with_dirs(scratch: PathBuf, path_env: Option<OsString>, dirs: Vec<PathBuf>) -> Self {
        Self {
            scratch,
            path_env,
            dirs,
        }
    }
}

impl AgentFinder for DesktopAgentFinder {
    fn find(&self) -> Result<Option<FoundAgent>, FindError> {
        batonly_relay_client::device_dir::private_dir(&self.scratch)
            .map_err(|error| FindError::Unavailable(error.to_string()))?;
        let found = find::find(
            self.path_env.as_deref(),
            &self.dirs,
            &self.scratch,
            find::SEARCH_BUDGET,
            find::VERSION_WAIT,
        );
        // The first install that can be shared is offered, else the first
        // found (the finder's own choice in the detection screen).
        let chosen = found
            .iter()
            .find(|install| install.verdict == find::Verdict::Supported)
            .or_else(|| found.first());
        Ok(chosen.map(|install| FoundAgent {
            kind: AgentKind::ClaudeCode,
            version: install.version.clone(),
            supported: install.verdict == find::Verdict::Supported,
        }))
    }
}

/// Lists and switches the owner's skills (slice-local X8 adapter; replace
/// on rebase).
#[derive(Debug, Default)]
pub struct DesktopSkills;

impl SetupSkills for DesktopSkills {
    fn list(&self, _agent: AgentKind) -> Result<Vec<SkillRow>, SkillsError> {
        Err(SkillsError::Unavailable(
            "the skills store is not wired yet".into(),
        ))
    }

    fn set_switched_on(
        &self,
        _agent: AgentKind,
        _name: &str,
        _on: bool,
    ) -> Result<(), SkillsError> {
        Err(SkillsError::Unavailable(
            "the skills store is not wired yet".into(),
        ))
    }

    fn switched_on_folder(&self, _agent: AgentKind) -> Result<std::path::PathBuf, SkillsError> {
        Err(SkillsError::Unavailable(
            "the skills store is not wired yet".into(),
        ))
    }
}

/// The sharing folder's one-time sign-in (slice-local X3 adapter over the X0
/// `SignIn` shape; replace on rebase). Refuses every read and start with
/// `no_real_box`: there is no real box backend in this build yet, so no agent
/// or sign-in box runs.
#[derive(Debug, Default)]
pub struct DesktopSignIn;

impl SignIn for DesktopSignIn {
    fn state(&self) -> Result<SignInState, SignInError> {
        Err(SignInError::NoRealBox)
    }

    fn start(&self) -> Result<SignInState, SignInError> {
        Err(SignInError::NoRealBox)
    }
}

/// The app's setup flow, managed in Tauri's state.
pub struct BoxSetupState {
    setup: Arc<SetupOnce>,
}

impl BoxSetupState {
    /// Builds the flow over the finder and the slice-local adapters, storing
    /// its completion record under `data_dir`.
    #[must_use]
    pub fn new(data_dir: &Path) -> Self {
        Self {
            setup: Arc::new(SetupOnce::new(
                data_dir,
                Arc::new(DesktopAgentFinder::new(data_dir)),
                Arc::new(DesktopSkills),
                Arc::new(DesktopSignIn),
            )),
        }
    }
}

async fn off_main<T, F>(state: &State<'_, BoxSetupState>, action: F) -> Result<T, IpcError>
where
    T: Send + 'static,
    F: FnOnce(&SetupOnce) -> T + Send + 'static,
{
    let setup = Arc::clone(&state.setup);
    tauri::async_runtime::spawn_blocking(move || action(&setup))
        .await
        .map_err(|_| IpcError::internal())
}

fn coded(error: &SetupError) -> IpcError {
    IpcError::new(error.code())
}

/// The current setup screen state and what still blocks "Continue".
#[tauri::command]
pub async fn box_setup_state(state: State<'_, BoxSetupState>) -> Result<SetupView, IpcError> {
    off_main(&state, SetupOnce::view).await
}

/// Tick or clear the one box accepting the approved sharing-step words.
#[tauri::command]
pub async fn box_setup_accept(
    state: State<'_, BoxSetupState>,
    accepted: bool,
    words_version: u32,
) -> Result<SetupView, IpcError> {
    off_main(&state, move |setup| {
        setup
            .set_accepted(accepted, words_version)
            .map_err(|e| coded(&e))
    })
    .await?
}

/// Switch one of the agent's skills on or off.
#[tauri::command]
pub async fn box_setup_skill(
    state: State<'_, BoxSetupState>,
    name: String,
    on: bool,
) -> Result<SetupView, IpcError> {
    off_main(&state, move |setup| {
        setup.set_skill(&name, on).map_err(|e| coded(&e))
    })
    .await?
}

/// Start the one-time sign-in through the sharing folder/box interface.
#[tauri::command]
pub async fn box_setup_sign_in(state: State<'_, BoxSetupState>) -> Result<SetupView, IpcError> {
    off_main(&state, |setup| setup.start_sign_in().map_err(|e| coded(&e))).await?
}

/// Finish setup once: check every step, copy only the switched-on skills and
/// save the completion record.
#[tauri::command]
pub async fn box_setup_continue(state: State<'_, BoxSetupState>) -> Result<SetupView, IpcError> {
    off_main(&state, |setup| {
        setup.continue_setup().map_err(|e| coded(&e))
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use batonly_box_setup::fake::{FakeFinder, FakeSkills, found_claude};

    #[test]
    fn the_slice_adapters_refuse_until_the_real_slices_merge() {
        assert!(matches!(
            DesktopSkills.list(AgentKind::ClaudeCode).unwrap_err(),
            SkillsError::Unavailable(_)
        ));
        assert_eq!(DesktopSignIn.state().unwrap_err().code(), "no_real_box");
        assert_eq!(DesktopSignIn.start().unwrap_err().code(), "no_real_box");
        let boxed: IpcError = coded(&SetupError::NoRealBox);
        assert_eq!(serde_json::to_value(boxed).unwrap()["code"], "no_real_box");
    }

    #[test]
    fn a_release_adapter_with_no_real_box_never_signs_in() {
        let dir = tempfile::tempdir().unwrap();
        let finder = Arc::new(FakeFinder::new(Some(found_claude("2.1.358"))));
        let skills = Arc::new(FakeSkills::off(&[], dir.path().join("switched-on")));
        let setup = SetupOnce::new(dir.path(), finder, skills, Arc::new(DesktopSignIn));
        setup.set_accepted(true, 1).unwrap();
        let view = setup.view();
        assert!(!view.complete);
        assert!(!view.can_continue);
        assert_eq!(view.sign_in.error.unwrap().code, "no_real_box");
        assert_eq!(setup.continue_setup().unwrap_err().code(), "no_real_box");
    }

    #[cfg(unix)]
    #[test]
    fn the_finder_uses_the_merged_install_and_version_check() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let bin = home.join(".local").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let program = bin.join("claude");
        std::fs::write(&program, "#!/bin/sh\necho '2.1.358 (Claude Code)'\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let finder =
            DesktopAgentFinder::with_dirs(dir.path().join("scratch"), None, vec![bin.clone()]);
        let found = finder.find().unwrap().unwrap();
        assert_eq!(found.kind, AgentKind::ClaudeCode);
        assert_eq!(found.version.as_deref(), Some("2.1.358"));
        assert!(found.supported);

        // Older versions are found and reported as unsupported.
        std::fs::write(&program, "#!/bin/sh\necho '2.1.357 (Claude Code)'\n").unwrap();
        let found = finder.find().unwrap().unwrap();
        assert_eq!(found.version.as_deref(), Some("2.1.357"));
        assert!(!found.supported);
    }
}
