//! The real macOS `sandbox-exec` box launcher backend.
//!
//! This builds on the profile renderer and [`ProfileRequest`] in the parent
//! module: it validates the per-call paths and agent program, renders the
//! production profile, writes it to a private session folder, and applies it
//! with a fail-closed `sandbox-exec -f <profile> /usr/bin/true` preflight
//! before returning a box session id. Any render, filesystem, missing
//! `sandbox-exec`, non-zero preflight or timeout failure refuses the launch
//! and removes the session folder; no agent runs outside a box.
//!
//! Interactive one-time sign-in uses [`BoxLauncher::run_sign_in`]. It
//! renders a sign-in-only profile (`sign_in_flow`) with the documented
//! `/dev/ttysNNN` terminal ioctl allowance and runs the agent CLI attached to
//! the owner's terminal, or in a local macOS Terminal window when the app
//! has no attached terminal. Both paths clear the inherited environment and
//! give the CLI only the minimal sign-in environment. The CLI's output and
//! sign-in value are never captured, copied or logged; only the provider marker's existence is
//! checked. The CLI is stopped once the marker appears or the timeout
//! expires, the private session folder is removed, and the sharing-only
//! sign-in folder is kept for refresh and later friends. Without a real box
//! it refuses with [`BoxError::NoRealBox`] before creating any folder.
//!
//! On macOS the real backend is the system `/usr/bin/sandbox-exec` and
//! [`HAS_REAL_BOX`](crate::boxed::HAS_REAL_BOX) is true. On other platforms
//! the real launcher refuses with [`BoxError::NoRealBox`]. A test fake script
//! can only be built in unit tests and is refused when debug assertions are
//! off. The profile file is kept only for a session whose preflight passed.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
#[cfg(any(all(test, unix), target_os = "macos"))]
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{IsTerminal as _, Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;

use super::{
    ProfileAgent, ProfileRequest, reject_inside_sensitive, render_profile, validate_box_path,
};
use crate::boxed::probe::NetworkProbeMode;
use crate::boxed::{
    AgentSpec, BoxError, BoxId, BoxLauncher, BoxLimits, BoxRequest, CommandSpec,
    PROBE_SHELL_PROGRAM, PreparedBox, SignInBoxRequest, SignInBoxResult, require_real_box,
    resolve_box_path,
};

/// The system Seatbelt launcher used by the real backend.
pub const SYSTEM_SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Default preflight timeout for applying the profile to `/usr/bin/true`.
pub const DEFAULT_PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the CLI may stay open after the sign-in marker appears before
/// the launcher stops it.
const SIGN_IN_SETTLE: Duration = Duration::from_millis(500);

/// How long a stopped sign-in child gets after SIGTERM before SIGKILL.
const SIGN_IN_STOP_GRACE: Duration = Duration::from_secs(2);

/// Default terminal program path on macOS.
#[cfg(target_os = "macos")]
const SYSTEM_OPEN: &str = "/usr/bin/open";

const PREFLIGHT_DETAIL_BYTES: u64 = 1024;
const PREFLIGHT_DETAIL_CHARS: usize = 300;
const DEFAULT_SESSION_SUBDIR: &str = ".config/batonly/box-sessions";

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

/// A box prepared and verified to start: its session identity, the rendered
/// profile file kept for the runner, and the sandbox-exec path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedMacBox {
    /// Session handed back through the box-launcher interface.
    pub id: BoxId,
    /// The rendered profile file (private, mode 0600).
    pub profile_path: PathBuf,
    /// The rendered profile text.
    pub profile_text: String,
    /// The sandbox-exec executable used for preflight and wrapping.
    pub sandbox_exec: PathBuf,
}

impl PreparedMacBox {
    /// Arguments that run `program args` inside this prepared box:
    /// `sandbox-exec -f <profile> <program> <args...>`.
    #[must_use]
    pub fn command_args(&self, program: &Path, args: &[OsString]) -> Vec<OsString> {
        let mut out = vec![
            OsString::from("-f"),
            self.profile_path.as_os_str().to_os_string(),
            program.as_os_str().to_os_string(),
        ];
        out.extend(args.iter().cloned());
        out
    }
}

/// A [`BoxLauncher`] backed by a rendered macOS `sandbox-exec` profile.
///
/// The template holds everything except the per-call friend folder and
/// settings home. [`Self::render`] renders the production profile for a
/// launch; [`Self::prepare`] also writes the profile to a private session
/// folder and runs the fail-closed `sandbox-exec` preflight before returning
/// the session. [`BoxLauncher::launch`] does the same and returns only the
/// session id.
#[derive(Clone, Debug)]
pub struct MacBoxLauncher {
    template: ProfileRequest,
    session_root: PathBuf,
    session_root_beside_settings: bool,
    probe_helper_program: Option<PathBuf>,
    sandbox_exec: PathBuf,
    preflight_timeout: Duration,
    #[cfg(target_os = "macos")]
    terminal_window: bool,
    #[cfg(test)]
    test_fake: bool,
}

impl MacBoxLauncher {
    /// Builds a launcher from a profile template. The per-call friend folder
    /// and settings home are replaced when a launch or render is requested.
    ///
    /// The default private session folder root is
    /// `<real_home>/.config/batonly/box-sessions`; use
    /// [`Self::with_session_root`] to choose another folder.
    #[must_use]
    pub fn new(template: ProfileRequest) -> Self {
        let session_root = template.real_home.join(DEFAULT_SESSION_SUBDIR);
        Self {
            template,
            session_root,
            session_root_beside_settings: false,
            probe_helper_program: None,
            sandbox_exec: PathBuf::from(SYSTEM_SANDBOX_EXEC),
            preflight_timeout: DEFAULT_PREFLIGHT_TIMEOUT,
            #[cfg(target_os = "macos")]
            terminal_window: false,
            #[cfg(test)]
            test_fake: false,
        }
    }

    /// Sets the private folder under which per-launch session folders are
    /// created.
    #[must_use]
    pub fn with_session_root(mut self, session_root: impl Into<PathBuf>) -> Self {
        self.session_root = session_root.into();
        self.session_root_beside_settings = false;
        self
    }

    /// Sets the exact own shipped binary allowed to run the hidden
    /// network-probe helper inside probe boxes. Ordinary task and sign-in
    /// profiles never allow it; only [`BoxLauncher::prepare_probe`] accepts
    /// this program with one of the fixed helper modes.
    #[must_use]
    pub fn with_probe_helper_program(mut self, helper: impl Into<PathBuf>) -> Self {
        self.probe_helper_program = Some(helper.into());
        self
    }

    /// Uses a sibling `sessions` folder beside any settings home whose final
    /// folder name is `settings` (a per-task settings home), and the
    /// configured session root otherwise (probes and sign-in). This keeps a
    /// task's private session folder beside, never inside, its settings home.
    #[must_use]
    pub fn with_session_root_beside_settings(mut self) -> Self {
        self.session_root_beside_settings = true;
        self
    }

    fn session_root_for(&self, settings_home: &Path) -> PathBuf {
        if self.session_root_beside_settings
            && settings_home.file_name() == Some(OsStr::new("settings"))
            && let Some(parent) = settings_home.parent()
        {
            return parent.join("sessions");
        }
        self.session_root.clone()
    }

    /// Opens a local Terminal window for interactive sign-in when the app has
    /// no attached terminal (the normal case for a desktop app).
    #[cfg(target_os = "macos")]
    #[must_use]
    pub fn with_terminal_window(mut self, open: bool) -> Self {
        self.terminal_window = open;
        self
    }

    /// Test-only launcher around a script standing in for `sandbox-exec`.
    ///
    /// The capability is a test fake and is refused when debug assertions are
    /// off; normal builds cannot construct it.
    #[cfg(all(test, unix))]
    #[must_use]
    pub(crate) fn for_test(template: ProfileRequest, sandbox_exec: impl Into<PathBuf>) -> Self {
        let mut launcher = Self::new(template);
        launcher.sandbox_exec = sandbox_exec.into();
        launcher.test_fake = true;
        launcher
    }

    /// Test-only preflight timeout override.
    #[cfg(all(test, unix))]
    #[must_use]
    pub(crate) fn with_preflight_timeout(mut self, timeout: Duration) -> Self {
        self.preflight_timeout = timeout.max(Duration::from_millis(1));
        self
    }

    /// Renders the production profile for `friend_folder` and `settings_home`.
    ///
    /// # Errors
    ///
    /// [`BoxError::Invalid`] when the template or the per-call paths are
    /// unsafe or malformed.
    pub fn render(&self, friend_folder: &Path, settings_home: &Path) -> Result<String, BoxError> {
        let mut request = self.template.clone();
        request.friend_folder = friend_folder.to_path_buf();
        request.settings_home = settings_home.to_path_buf();
        resolve_render_request(&mut request)?;
        render_profile(&request)
    }

    /// Validates, renders, writes and preflights a profile for one launch.
    ///
    /// On success the returned [`PreparedMacBox`] holds the private profile
    /// file and the wrapped command arguments. On any failure the session
    /// folder is removed and no session is returned.
    ///
    /// # Errors
    ///
    /// [`BoxError::NoRealBox`] when no real box is available or `sandbox-exec`
    /// is missing, [`BoxError::Invalid`] for a bad request or template,
    /// [`BoxError::Io`] for local filesystem failures, or
    /// [`BoxError::Unavailable`] when the preflight says the profile cannot be
    /// applied.
    #[allow(clippy::too_many_lines)]
    pub fn prepare(
        &self,
        agent: &str,
        friend_folder: &Path,
        settings_home: &Path,
        limits: BoxLimits,
    ) -> Result<PreparedMacBox, BoxError> {
        let requested = ProfileAgent::from_launch_name(agent)?;
        if requested != self.template.agent {
            return Err(BoxError::Invalid(format!(
                "launcher is configured for {}, not {agent}",
                self.template.agent.as_str()
            )));
        }
        limits.check()?;
        let mut request = self.template.clone();
        request.friend_folder = friend_folder.to_path_buf();
        request.settings_home = settings_home.to_path_buf();
        self.prepare_request(&request)
            .map(|(prepared, _resolved)| prepared)
    }

    #[allow(clippy::too_many_lines)]
    fn prepare_request(
        &self,
        request: &ProfileRequest,
    ) -> Result<(PreparedMacBox, ProfileRequest), BoxError> {
        self.check_backend()?;
        let mut request = request.clone();
        validate_request_paths(&request, None)?;
        request.real_home = resolve_box_path(&request.real_home).map_err(BoxError::Io)?;
        request.friend_folder = resolve_existing_friend(&request.friend_folder)?;
        request.settings_home = resolve_launcher_dir(&request.settings_home, "settings home")?;
        request.signin_folder =
            resolve_launcher_dir(&request.signin_folder, "sharing sign-in folder")?;
        request.skills_folder =
            resolve_launcher_leaf(&request.skills_folder, "switched-on skills folder")?;
        if let Some(dir) = request.codex_program_dir.take() {
            request.codex_program_dir = Some(resolve_launcher_leaf(&dir, "codex program folder")?);
        }
        if let Some(helper) = request.probe_helper_program.take() {
            request.probe_helper_program = Some(resolve_box_path(&helper).map_err(BoxError::Io)?);
        }
        request.agent_program = resolve_agent_program(
            &request.real_home,
            request.agent,
            &request.agent_program,
            request.codex_program_dir.as_deref(),
        )?;
        let requested_session_root = self.session_root_for(&request.settings_home);
        validate_box_path("session folder", &requested_session_root)?;
        let session_root = resolve_launcher_dir(&requested_session_root, "session folder")?;

        // Validate the complete request before creating any folder.
        render_profile(&request)?;
        validate_agent_program(
            &request.real_home,
            request.agent,
            &request.agent_program,
            request.codex_program_dir.as_deref(),
        )?;
        Self::validate_session_root(&request, &session_root)?;

        let settings =
            prepare_private_dir(&request.settings_home, &request.real_home, "settings home")?;
        let signin = prepare_private_dir(
            &request.signin_folder,
            &request.real_home,
            "sharing sign-in folder",
        )?;
        let session_root =
            prepare_private_dir(&session_root, &request.real_home, "session folder")?;
        let tmp = prepare_private_dir(
            &settings.join("tmp"),
            &request.real_home,
            "settings temp folder",
        )?;
        request.settings_home.clone_from(&settings);
        request.signin_folder = signin;
        // Render again with the resolved paths after creating the folders so
        // the profile, preflight environment and working folder all agree.
        let profile_text = render_profile(&request)?;
        let session_dir = create_session_dir(&session_root)?;
        let profile_path = session_dir.join("profile.sb");
        if let Err(err) = write_private_file(&profile_path, profile_text.as_bytes()) {
            let _ = fs::remove_dir_all(&session_dir);
            return Err(err);
        }
        if let Err(err) = self.run_preflight(
            &session_dir,
            &profile_path,
            &request.friend_folder,
            &settings,
            &tmp,
        ) {
            let _ = fs::remove_dir_all(&session_dir);
            return Err(err);
        }
        let id = BoxId::new(session_dir.file_name().map_or_else(
            || "macos-box".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        ));
        Ok((
            PreparedMacBox {
                id,
                profile_path,
                profile_text,
                sandbox_exec: self.sandbox_exec.clone(),
            },
            request,
        ))
    }

    fn check_backend(&self) -> Result<(), BoxError> {
        #[cfg(test)]
        if self.test_fake {
            ensure_test_fake(cfg!(debug_assertions))?;
        }
        self.require_sandbox_exec()
    }

    fn require_sandbox_exec(&self) -> Result<(), BoxError> {
        #[cfg(test)]
        if self.test_fake {
            return require_sandbox_exec_leaf(&self.sandbox_exec);
        }
        require_real_box()?;
        require_system_sandbox_exec(&self.sandbox_exec)
    }

    fn validate_session_root(
        request: &ProfileRequest,
        session_root: &Path,
    ) -> Result<(), BoxError> {
        validate_box_path("session folder", session_root)?;
        reject_inside_sensitive(&request.real_home, session_root, "session folder")?;
        if request.real_home.starts_with(session_root) {
            return Err(BoxError::Invalid(format!(
                "session folder {} must not contain the real home",
                session_root.display()
            )));
        }
        for (label, path) in [
            ("friend folder", &request.friend_folder),
            ("settings home", &request.settings_home),
            ("sharing sign-in folder", &request.signin_folder),
            ("switched-on skills folder", &request.skills_folder),
            ("agent program", &request.agent_program),
        ] {
            if paths_overlap(session_root, path) {
                return Err(BoxError::Invalid(format!(
                    "session folder {} must not overlap the {label}",
                    session_root.display()
                )));
            }
        }
        if let Some(codex_program_dir) = &request.codex_program_dir
            && paths_overlap(session_root, codex_program_dir)
        {
            return Err(BoxError::Invalid(format!(
                "session folder {} must not overlap the codex program folder",
                session_root.display()
            )));
        }
        Ok(())
    }

    fn sign_in_profile(&self, request: &SignInBoxRequest<'_>) -> Result<ProfileRequest, BoxError> {
        let requested = ProfileAgent::from_launch_name(request.agent)?;
        if requested != self.template.agent {
            return Err(BoxError::Invalid(format!(
                "launcher is configured for {}, not {}",
                self.template.agent.as_str(),
                request.agent
            )));
        }
        if request.timeout.is_zero() {
            return Err(BoxError::Invalid(
                "sign-in timeout must be greater than zero".into(),
            ));
        }
        validate_sign_in_marker(request.signin_folder, request.marker_path)?;
        let mut profile = self.template.clone();
        profile.friend_folder = request.friend_folder.to_path_buf();
        profile.settings_home = request.settings_home.to_path_buf();
        profile.signin_folder = request.signin_folder.to_path_buf();
        profile.sign_in_flow = true;
        if requested == ProfileAgent::Codex && profile.codex_program_dir.is_none() {
            let codex_root = profile.real_home.join(".codex");
            if profile.agent_program.starts_with(&codex_root) {
                let parent = profile.agent_program.parent().ok_or_else(|| {
                    BoxError::Invalid("codex program path has no parent folder".into())
                })?;
                if parent == codex_root {
                    return Err(BoxError::Invalid(
                        "codex program must be inside a program folder under ~/.codex, not ~/.codex itself"
                            .into(),
                    ));
                }
                profile.codex_program_dir = Some(parent.to_path_buf());
            }
        }
        Ok(profile)
    }

    fn run_sign_in_direct(
        profile: &ProfileRequest,
        request: &SignInBoxRequest<'_>,
        prepared: &PreparedMacBox,
    ) -> Result<SignInBoxResult, BoxError> {
        let tmp = request.settings_home.join("tmp");
        let env = sign_in_env(profile, &tmp);
        let args = sign_in_args(profile.agent);
        let mut command = Command::new(&prepared.sandbox_exec);
        command
            .args(prepared.command_args(&profile.agent_program, &args))
            .env_clear()
            .envs(&env)
            .current_dir(request.friend_folder)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            command.process_group(0);
        }
        if std::io::stdin().is_terminal() {
            eprintln!("{}", sign_in_instruction(profile.agent));
        }
        let mut child = command.spawn().map_err(BoxError::Io)?;
        let started = Instant::now();
        let mut marker_since: Option<Instant> = None;
        loop {
            let marked = (request.signed_in)();
            if marked && marker_since.is_none() {
                marker_since = Some(Instant::now());
            }
            if let Some(status) = child.try_wait()? {
                return Ok(SignInBoxResult {
                    exit_code: status.code(),
                    signed_in: marked || (request.signed_in)(),
                    timed_out: false,
                });
            }
            if let Some(since) = marker_since
                && since.elapsed() >= SIGN_IN_SETTLE
            {
                let status = stop_child(&mut child)?;
                return Ok(SignInBoxResult {
                    exit_code: status.code(),
                    signed_in: true,
                    timed_out: false,
                });
            }
            if started.elapsed() >= request.timeout {
                let status = stop_child(&mut child)?;
                return Ok(SignInBoxResult {
                    exit_code: status.code(),
                    signed_in: (request.signed_in)(),
                    timed_out: true,
                });
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    #[cfg(target_os = "macos")]
    fn run_sign_in_in_terminal(
        profile: &ProfileRequest,
        request: &SignInBoxRequest<'_>,
        prepared: &PreparedMacBox,
    ) -> Result<SignInBoxResult, BoxError> {
        let session_dir = prepared
            .profile_path
            .parent()
            .ok_or_else(|| BoxError::Invalid("sign-in session has no folder".into()))?;
        let script_path = session_dir.join("signin.command");
        let status_path = session_dir.join("signin.status");
        let stop_path = session_dir.join("signin.stop");
        let body = terminal_script(profile, request, prepared, &status_path, &stop_path)?;
        write_private_file(&script_path, body.as_bytes())?;
        set_private_executable(&script_path)?;
        let opened = Command::new(SYSTEM_OPEN)
            .arg("-a")
            .arg("Terminal")
            .arg(&script_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|error| {
                BoxError::Unavailable(format!("could not open a terminal for sign-in: {error}"))
            })?;
        if !opened.success() {
            return Err(BoxError::Unavailable(
                "could not open a terminal for sign-in".into(),
            ));
        }
        let started = Instant::now();
        let mut stop_written = false;
        let deadline = started + request.timeout;
        loop {
            if let Ok(text) = fs::read_to_string(&status_path) {
                let exit_code = text.trim().parse::<i32>().ok();
                return Ok(SignInBoxResult {
                    exit_code,
                    signed_in: (request.signed_in)(),
                    timed_out: stop_written,
                });
            }
            if !stop_written && Instant::now() >= deadline {
                write_private_file(&stop_path, b"stop\n")?;
                stop_written = true;
            }
            if stop_written && started.elapsed() >= request.timeout + Duration::from_secs(5) {
                return Ok(SignInBoxResult {
                    exit_code: None,
                    signed_in: false,
                    timed_out: true,
                });
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn run_preflight(
        &self,
        session_dir: &Path,
        profile_path: &Path,
        friend: &Path,
        settings: &Path,
        tmp: &Path,
    ) -> Result<(), BoxError> {
        self.require_sandbox_exec()?;
        let stdout_path = session_dir.join("preflight.stdout");
        let stderr_path = session_dir.join("preflight.stderr");
        let stdout = open_private_file(&stdout_path)?;
        let stderr = open_private_file(&stderr_path)?;

        let mut command = Command::new(&self.sandbox_exec);
        command
            .arg("-f")
            .arg(profile_path)
            .arg("/usr/bin/true")
            .current_dir(friend)
            .env_clear()
            .env("HOME", settings)
            .env("TMPDIR", tmp)
            .env("TMP", tmp)
            .env("TEMP", tmp)
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr));
        let mut child = command.spawn()?;
        let started = Instant::now();
        loop {
            if let Some(status) = child.try_wait()? {
                if status.success() {
                    let _ = fs::remove_file(&stdout_path);
                    let _ = fs::remove_file(&stderr_path);
                    return Ok(());
                }
                let detail = read_brief(&stderr_path)
                    .or_else(|| read_brief(&stdout_path))
                    .unwrap_or_default();
                return Err(BoxError::Unavailable(format!(
                    "box could not be applied (sandbox-exec preflight failed); refusing to start an agent: {detail}"
                )));
            }
            if started.elapsed() >= self.preflight_timeout {
                let _ = child.kill();
                let _ = child.wait();
                return Err(BoxError::Unavailable(
                    "box could not be applied (sandbox-exec preflight timed out); refusing to start an agent"
                        .into(),
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[async_trait]
impl BoxLauncher for MacBoxLauncher {
    async fn launch(
        &self,
        agent: &str,
        friend_folder: &Path,
        settings_home: &Path,
        limits: BoxLimits,
    ) -> Result<BoxId, BoxError> {
        self.prepare(agent, friend_folder, settings_home, limits)
            .map(|prepared| prepared.id)
    }

    #[allow(clippy::too_many_lines)]
    fn run_sign_in(&self, request: &SignInBoxRequest<'_>) -> Result<SignInBoxResult, BoxError> {
        request.limits.check()?;
        let profile = self.sign_in_profile(request)?;
        let (prepared, resolved_profile) = self.prepare_request(&profile)?;
        let marker_path = request
            .marker_path
            .strip_prefix(request.signin_folder)
            .map_or_else(
                |_| resolved_profile.signin_folder.join(request.marker_path),
                |rel| resolved_profile.signin_folder.join(rel),
            );
        let resolved_request = SignInBoxRequest {
            agent: request.agent,
            friend_folder: &resolved_profile.friend_folder,
            settings_home: &resolved_profile.settings_home,
            signin_folder: &resolved_profile.signin_folder,
            marker_path: &marker_path,
            limits: request.limits,
            timeout: request.timeout,
            signed_in: request.signed_in,
        };
        let session_dir = prepared
            .profile_path
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| BoxError::Invalid("sign-in session has no folder".into()))?;
        let _cleanup = SessionCleanup(session_dir);
        #[cfg(target_os = "macos")]
        if self.terminal_window && !std::io::stdin().is_terminal() {
            return Self::run_sign_in_in_terminal(&resolved_profile, &resolved_request, &prepared);
        }
        Self::run_sign_in_direct(&resolved_profile, &resolved_request, &prepared)
    }

    fn check_ready(&self, agent: &AgentSpec) -> Result<(), BoxError> {
        let requested = ProfileAgent::from_launch_name(&agent.name)?;
        if requested != self.template.agent {
            return Err(BoxError::Invalid(format!(
                "launcher is configured for {}, not {}",
                self.template.agent.as_str(),
                agent.name
            )));
        }
        self.check_backend()
    }

    fn prepare(&self, request: BoxRequest, command: CommandSpec) -> Result<PreparedBox, BoxError> {
        self.prepare_for_run(request, command, false)
    }

    fn prepare_probe(
        &self,
        request: BoxRequest,
        command: CommandSpec,
    ) -> Result<PreparedBox, BoxError> {
        self.prepare_for_run(request, command, true)
    }
}

impl MacBoxLauncher {
    #[allow(clippy::too_many_lines)]
    fn prepare_for_run(
        &self,
        request: BoxRequest,
        command: CommandSpec,
        probe_shell: bool,
    ) -> Result<PreparedBox, BoxError> {
        let profile_agent = ProfileAgent::from_launch_name(&request.agent.name)?;
        if profile_agent != self.template.agent {
            return Err(BoxError::Invalid(format!(
                "launcher is configured for {}, not {}",
                self.template.agent.as_str(),
                request.agent.name
            )));
        }
        request.limits.check()?;
        self.check_backend()?;
        let validated_probe = if probe_shell {
            Some(validate_probe_command(
                &command,
                self.probe_helper_program.as_deref(),
            )?)
        } else {
            None
        };
        if !probe_shell && command.program != request.agent.program {
            return Err(BoxError::Invalid(
                "command program must be the boxed agent program".into(),
            ));
        }
        if command.cwd != request.friend_folder {
            return Err(BoxError::Invalid(
                "command working folder must be the friend folder".into(),
            ));
        }
        let mut profile = self.template.clone();
        profile.agent = profile_agent;
        profile.gate_port = request.gate_port;
        profile.friend_folder = request.friend_folder;
        profile.settings_home = request.settings_home;
        profile.signin_folder = request.sign_in_folder;
        profile.agent_program.clone_from(&request.agent.program);
        profile.probe_helper_program = validated_probe
            .as_ref()
            .and_then(|probe| probe.helper_program.clone());
        if let Some(skills_folder) = request.skills_folder {
            profile.skills_folder = skills_folder;
        }
        if profile_agent == ProfileAgent::Codex {
            let codex_root = profile.real_home.join(".codex");
            if request.agent.program.starts_with(&codex_root) {
                let parent = request.agent.program.parent().ok_or_else(|| {
                    BoxError::Invalid("codex program path has no parent folder".into())
                })?;
                if parent == codex_root {
                    return Err(BoxError::Invalid(
                        "codex program must be inside a program folder under ~/.codex, not ~/.codex itself"
                            .into(),
                    ));
                }
                profile.codex_program_dir = Some(parent.to_path_buf());
            }
        }
        let (prepared, resolved) = self.prepare_request(&profile)?;
        // Ordinary tasks run the boxed agent program. The probe-only path
        // runs the exact probe shell, under the same rendered agent profile;
        // it can never be reached with another program or through `prepare`.
        let run_program = match validated_probe.as_ref() {
            Some(probe) => probe.program.as_path(),
            None => resolved.agent_program.as_path(),
        };
        let wrapped = CommandSpec {
            program: prepared.sandbox_exec.clone(),
            args: prepared.command_args(run_program, &command.args),
            env: command.env,
            cwd: command.cwd,
        };
        Ok(PreparedBox { command: wrapped })
    }
}

struct ValidatedProbeCommand {
    program: PathBuf,
    helper_program: Option<PathBuf>,
}

fn validate_probe_command(
    command: &CommandSpec,
    configured_helper: Option<&Path>,
) -> Result<ValidatedProbeCommand, BoxError> {
    if command.program == Path::new(PROBE_SHELL_PROGRAM) {
        let mut args = command.args.iter();
        let first_command_arg = args
            .next()
            .is_some_and(|arg| arg.as_os_str() == OsStr::new("-c"))
            && args.next().is_some();
        if !first_command_arg || args.next().is_some() {
            return Err(BoxError::Invalid(format!(
                "probe shell command must be exactly {PROBE_SHELL_PROGRAM} -c <command>"
            )));
        }
        return Ok(ValidatedProbeCommand {
            program: PathBuf::from(PROBE_SHELL_PROGRAM),
            helper_program: None,
        });
    }

    let helper = configured_helper.ok_or_else(|| {
        BoxError::Invalid(format!(
            "probe command program must be the probe shell {PROBE_SHELL_PROGRAM}"
        ))
    })?;
    validate_box_path("probe helper program", helper)?;
    let helper_metadata = fs::metadata(helper).map_err(|_| {
        BoxError::Invalid(format!(
            "probe helper program not found: {}",
            helper.display()
        ))
    })?;
    if !helper_metadata.is_file() || !is_executable(&helper_metadata) {
        return Err(BoxError::Invalid(format!(
            "probe helper program is not an executable file: {}",
            helper.display()
        )));
    }
    let helper_canonical = fs::canonicalize(helper).map_err(BoxError::Io)?;
    let command_canonical = fs::canonicalize(&command.program).map_err(|_| {
        BoxError::Invalid(format!(
            "probe helper program does not match the configured helper: {}",
            command.program.display()
        ))
    })?;
    if command_canonical != helper_canonical {
        return Err(BoxError::Invalid(format!(
            "probe command program must be the configured probe helper {}",
            helper.display()
        )));
    }
    let args: Option<Vec<&str>> = command.args.iter().map(|arg| arg.to_str()).collect();
    let Some(args) = args else {
        return Err(BoxError::Invalid(
            "probe helper arguments must be UTF-8".into(),
        ));
    };
    NetworkProbeMode::from_helper_args(&args).map_err(|error| {
        BoxError::Invalid(format!(
            "probe helper command must use one of the fixed helper modes: {error}"
        ))
    })?;
    Ok(ValidatedProbeCommand {
        program: helper_canonical.clone(),
        helper_program: Some(helper_canonical),
    })
}

struct SessionCleanup(PathBuf);

impl Drop for SessionCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn validate_sign_in_marker(signin_folder: &Path, marker: &Path) -> Result<(), BoxError> {
    validate_box_path("sign-in marker", marker)?;
    let rel = marker.strip_prefix(signin_folder).map_err(|_| {
        BoxError::Invalid(format!(
            "sign-in marker {} must be inside the sharing sign-in folder {}",
            marker.display(),
            signin_folder.display()
        ))
    })?;
    if rel.as_os_str().is_empty()
        || rel
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(BoxError::Invalid(
            "sign-in marker must name a file inside the sharing sign-in folder".into(),
        ));
    }
    Ok(())
}

fn sign_in_args(agent: ProfileAgent) -> Vec<OsString> {
    match agent {
        ProfileAgent::ClaudeCode => Vec::new(),
        ProfileAgent::Codex => vec![OsString::from("login"), OsString::from("--device-auth")],
    }
}

fn sign_in_instruction(agent: ProfileAgent) -> &'static str {
    match agent {
        ProfileAgent::ClaudeCode => {
            "Claude Code sign-in inside the closed-off space: type /login, open the printed web address in your browser, finish signing in, and wait here. This closes by itself when you are signed in."
        }
        ProfileAgent::Codex => {
            "Codex sign-in inside the closed-off space: open the printed web address in your browser, enter the code, and wait here. This closes by itself when you are signed in."
        }
    }
}

fn sign_in_env(profile: &ProfileRequest, tmp: &Path) -> BTreeMap<OsString, OsString> {
    let mut env = BTreeMap::new();
    let mut set = |key: &str, value: &OsStr| {
        env.insert(OsString::from(key), value.to_os_string());
    };
    let path = OsStr::new("/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin");
    set("PATH", path);
    set("HOME", profile.settings_home.as_os_str());
    set("USER", OsStr::new("batonly"));
    set("LOGNAME", OsStr::new("batonly"));
    set("LANG", OsStr::new("en_US.UTF-8"));
    set("LC_ALL", OsStr::new("en_US.UTF-8"));
    for key in ["TMPDIR", "TMP", "TEMP", "CLAUDE_CODE_TMPDIR"] {
        set(key, tmp.as_os_str());
    }
    let proxy = format!("http://127.0.0.1:{}", profile.gate_port.get());
    let proxy_os = OsStr::new(&proxy);
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        set(key, proxy_os);
    }
    set("NO_PROXY", OsStr::new(""));
    set("no_proxy", OsStr::new(""));
    set("SSL_CERT_FILE", OsStr::new("/private/etc/ssl/cert.pem"));
    set(
        "CODEX_CA_CERTIFICATE",
        OsStr::new("/private/etc/ssl/cert.pem"),
    );
    set("DISABLE_AUTOUPDATER", OsStr::new("1"));
    set("CLAUDE_CODE_DISABLE_AUTO_MEMORY", OsStr::new("1"));
    set("CLAUDE_CODE_DISABLE_SANDBOX", OsStr::new("1"));
    set("CODEX_DISABLE_UPDATE_CHECK", OsStr::new("1"));
    set("npm_config_update_notifier", OsStr::new("false"));
    set("GIT_TERMINAL_PROMPT", OsStr::new("0"));
    let term = std::env::var("TERM")
        .ok()
        .filter(|value| !value.is_empty() && !value.contains('\0'))
        .unwrap_or_else(|| "xterm-256color".to_owned());
    set("TERM", OsStr::new(&term));
    match profile.agent {
        ProfileAgent::ClaudeCode => {
            set("CLAUDE_CONFIG_DIR", profile.signin_folder.as_os_str());
        }
        ProfileAgent::Codex => {
            let codex_home = profile.signin_folder.join("codex");
            set("CODEX_HOME", codex_home.as_os_str());
        }
    }
    env
}

#[cfg(any(all(test, unix), target_os = "macos"))]
fn shell_quote(value: &OsStr) -> Result<String, BoxError> {
    let text = value
        .to_str()
        .ok_or_else(|| BoxError::Invalid("sign-in terminal path is not valid UTF-8".into()))?;
    if text.chars().any(char::is_control) {
        return Err(BoxError::Invalid(
            "sign-in terminal value contains a control character".into(),
        ));
    }
    Ok(format!("'{}'", text.replace('\'', "'\\''")))
}

#[cfg(any(all(test, unix), target_os = "macos"))]
fn terminal_script(
    profile: &ProfileRequest,
    request: &SignInBoxRequest<'_>,
    prepared: &PreparedMacBox,
    status_path: &Path,
    stop_path: &Path,
) -> Result<String, BoxError> {
    let pid_path = status_path.with_extension("agent.pid");
    let mut script = String::from("#!/bin/sh\n");
    let _ = writeln!(
        script,
        "printf '%s\\n' {} >&2",
        shell_quote(OsStr::new(sign_in_instruction(profile.agent)))?
    );
    let _ = writeln!(
        script,
        "cd {} || exit 1",
        shell_quote(request.friend_folder.as_os_str())?
    );
    let _ = writeln!(
        script,
        "status={}\nstop={}\nmarker={}\nsandbox={}\nprofile={}\nprogram={}\nagent_pid={}",
        shell_quote(status_path.as_os_str())?,
        shell_quote(stop_path.as_os_str())?,
        shell_quote(request.marker_path.as_os_str())?,
        shell_quote(prepared.sandbox_exec.as_os_str())?,
        shell_quote(prepared.profile_path.as_os_str())?,
        shell_quote(profile.agent_program.as_os_str())?,
        shell_quote(pid_path.as_os_str())?,
    );
    // The desktop app has no attached terminal, so this script is the primary
    // sign-in path. Run the CLI in the foreground on the Terminal's real
    // stdin/tty, with `env -i` and only the explicit minimal environment from
    // `sign_in_env`, never the Terminal/login-shell environment (which can
    // carry SSH agents, exported API keys or tokens). A background watcher
    // reads the foreground agent's PID from the wrapper's pidfile and stops
    // it when the sign-in marker appears or the stop file asks for a timeout.
    let mut env_args = OsString::new();
    for (key, value) in sign_in_env(profile, &request.settings_home.join("tmp")) {
        let mut pair = key;
        pair.push("=");
        pair.push(value);
        env_args.push(" ");
        env_args.push(shell_quote(&pair)?);
    }
    let args = sign_in_args(profile.agent)
        .iter()
        .map(|arg| shell_quote(arg).map(|quoted| format!(" {quoted}")))
        .collect::<Result<String, _>>()?;
    let _ = writeln!(
        script,
        r#"(
  while [ ! -s "$agent_pid" ]; do /bin/sleep 0.05; done
  child=
  IFS= read -r child < "$agent_pid" || child=
  while [ -n "$child" ] && kill -0 "$child" 2>/dev/null; do
    if [ -s "$marker" ]; then
      /bin/sleep 1
      kill -TERM "$child" 2>/dev/null
      break
    fi
    if [ -f "$stop" ]; then
      kill -TERM "$child" 2>/dev/null
      /bin/sleep 1
      kill -KILL "$child" 2>/dev/null
      break
    fi
    /bin/sleep 0.2
  done
) </dev/null &
watcher=$!
/bin/sh -c 'printf "%s\n" "$$" > "$1"; shift; exec "$@"' sh "$agent_pid" /usr/bin/env -i{} "$sandbox" -f "$profile" "$program"{args}
agent_status=$?
kill -TERM "$watcher" 2>/dev/null
wait "$watcher" 2>/dev/null
if [ -f "$stop" ]; then
  code=124
elif [ -s "$marker" ]; then
  code=0
else
  code=$agent_status
fi
printf '%s\n' "$code" > "$status""#,
        env_args.to_string_lossy(),
        args = args,
    );
    Ok(script)
}
fn stop_child_with_grace(
    child: &mut std::process::Child,
    grace: Duration,
) -> Result<ExitStatus, BoxError> {
    #[cfg(unix)]
    {
        signal_group(child.id(), rustix::process::Signal::TERM);
        let deadline = Instant::now() + grace;
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        signal_group(child.id(), rustix::process::Signal::KILL);
    }
    #[cfg(not(unix))]
    {
        let _ = grace;
    }
    let _ = child.kill();
    child.wait().map_err(BoxError::Io)
}

#[allow(dead_code)]
fn stop_child(child: &mut std::process::Child) -> Result<ExitStatus, BoxError> {
    stop_child_with_grace(child, SIGN_IN_STOP_GRACE)
}

#[cfg(unix)]
fn signal_group(id: u32, signal: rustix::process::Signal) {
    if let Ok(raw) = i32::try_from(id)
        && let Some(pid) = rustix::process::Pid::from_raw(raw)
    {
        let _ = rustix::process::kill_process_group(pid, signal);
    }
}

#[cfg(target_os = "macos")]
fn set_private_executable(path: &Path) -> Result<(), BoxError> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(test)]
fn ensure_test_fake(debug_build: bool) -> Result<(), BoxError> {
    if debug_build {
        Ok(())
    } else {
        Err(BoxError::Unavailable(
            "a test sandbox-exec box cannot run in a release build".into(),
        ))
    }
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

fn validate_request_paths(
    request: &ProfileRequest,
    session_root: Option<&Path>,
) -> Result<(), BoxError> {
    validate_box_path("friend folder", &request.friend_folder)?;
    validate_box_path("settings home", &request.settings_home)?;
    validate_box_path("sharing sign-in folder", &request.signin_folder)?;
    validate_box_path("real home", &request.real_home)?;
    validate_box_path("switched-on skills folder", &request.skills_folder)?;
    validate_box_path("agent program", &request.agent_program)?;
    if let Some(session_root) = session_root {
        validate_box_path("session folder", session_root)?;
    }
    if let Some(dir) = &request.codex_program_dir {
        validate_box_path("codex program folder", dir)?;
    }
    Ok(())
}

fn resolve_render_request(request: &mut ProfileRequest) -> Result<(), BoxError> {
    validate_request_paths(request, None)?;
    request.friend_folder = resolve_box_path(&request.friend_folder).map_err(BoxError::Io)?;
    request.settings_home = resolve_box_path(&request.settings_home).map_err(BoxError::Io)?;
    request.signin_folder = resolve_box_path(&request.signin_folder).map_err(BoxError::Io)?;
    request.real_home = resolve_box_path(&request.real_home).map_err(BoxError::Io)?;
    request.skills_folder = resolve_box_path(&request.skills_folder).map_err(BoxError::Io)?;
    request.agent_program = resolve_box_path(&request.agent_program).map_err(BoxError::Io)?;
    if let Some(dir) = request.codex_program_dir.take() {
        request.codex_program_dir = Some(resolve_box_path(&dir).map_err(BoxError::Io)?);
    }
    if let Some(helper) = request.probe_helper_program.take() {
        request.probe_helper_program = Some(resolve_box_path(&helper).map_err(BoxError::Io)?);
    }
    Ok(())
}

fn resolve_existing_friend(path: &Path) -> Result<PathBuf, BoxError> {
    validate_box_path("friend folder", path)?;
    let meta = fs::symlink_metadata(path).map_err(|_| {
        BoxError::Invalid(format!("friend folder does not exist: {}", path.display()))
    })?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(BoxError::Invalid(format!(
            "friend folder must be a real directory: {}",
            path.display()
        )));
    }
    resolve_box_path(path).map_err(BoxError::Io)
}

/// Resolves a folder path whose final component must be a real directory
/// (never a symbolic link), creating it later with `prepare_private_dir`.
fn resolve_launcher_dir(path: &Path, label: &str) -> Result<PathBuf, BoxError> {
    validate_box_path(label, path)?;
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return Err(BoxError::Invalid(format!(
                "{label} must be a real directory: {}",
                path.display()
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(BoxError::Io(error)),
    }
    resolve_box_path(path).map_err(BoxError::Io)
}

/// Resolves the parent of a leaf path and keeps the leaf name as written.
fn resolve_launcher_leaf(path: &Path, label: &str) -> Result<PathBuf, BoxError> {
    validate_box_path(label, path)?;
    let Some(parent) = path.parent() else {
        return Ok(path.to_path_buf());
    };
    let Some(name) = path.file_name() else {
        return Ok(path.to_path_buf());
    };
    let parent = resolve_box_path(parent).map_err(BoxError::Io)?;
    Ok(parent.join(name))
}

fn resolve_agent_program(
    real_home: &Path,
    agent: ProfileAgent,
    program: &Path,
    allowed_codex_dir: Option<&Path>,
) -> Result<PathBuf, BoxError> {
    validate_agent_program(real_home, agent, program, allowed_codex_dir)?;
    // Follow the final leaf link too: the profile and the exec path must name
    // the real executable that Seatbelt will evaluate, not a symlink path
    // whose target sits in another folder.
    resolve_box_path(program).map_err(BoxError::Io)
}

pub(super) fn validate_agent_program(
    real_home: &Path,
    agent: ProfileAgent,
    program: &Path,
    allowed_codex_dir: Option<&Path>,
) -> Result<(), BoxError> {
    validate_box_path("agent program", program)?;
    let metadata = fs::metadata(program).map_err(|_| {
        BoxError::Invalid(format!("agent program not found: {}", program.display()))
    })?;
    if !metadata.is_file() {
        return Err(BoxError::Invalid(format!(
            "agent program is not a file: {}",
            program.display()
        )));
    }
    if !is_executable(&metadata) {
        return Err(BoxError::Invalid(format!(
            "agent program is not executable: {}",
            program.display()
        )));
    }
    let canonical = fs::canonicalize(program)?;
    // Codex installed by its shell installer is allowed only inside the one
    // explicit program folder under ~/.codex; every other sensitive folder
    // still refuses it.
    let covered_by_codex_program_dir = agent == ProfileAgent::Codex
        && allowed_codex_dir
            .and_then(|dir| fs::canonicalize(dir).ok())
            .is_some_and(|dir| canonical.starts_with(&dir));
    if !covered_by_codex_program_dir {
        reject_inside_sensitive(real_home, &canonical, "agent program")?;
    }
    Ok(())
}

fn prepare_private_dir(path: &Path, real_home: &Path, label: &str) -> Result<PathBuf, BoxError> {
    validate_box_path(label, path)?;
    reject_inside_sensitive(real_home, path, label)?;
    if let Ok(meta) = fs::symlink_metadata(path)
        && (meta.file_type().is_symlink() || !meta.is_dir())
    {
        return Err(BoxError::Invalid(format!(
            "{label} must be a real directory: {}",
            path.display()
        )));
    }
    fs::create_dir_all(path)?;
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(BoxError::Invalid(format!(
            "{label} must be a real directory: {}",
            path.display()
        )));
    }
    set_private_dir_mode(path)?;
    resolve_box_path(path).map_err(BoxError::Io)
}

fn require_sandbox_exec_leaf(path: &Path) -> Result<(), BoxError> {
    let metadata = fs::symlink_metadata(path).map_err(|_| BoxError::NoRealBox)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || !is_executable(&metadata) {
        return Err(BoxError::NoRealBox);
    }
    Ok(())
}

fn require_system_sandbox_exec(path: &Path) -> Result<(), BoxError> {
    let expected = Path::new(SYSTEM_SANDBOX_EXEC);
    if path != expected {
        return Err(BoxError::NoRealBox);
    }
    require_sandbox_exec_leaf(path)?;
    let canonical = fs::canonicalize(path).map_err(|_| BoxError::NoRealBox)?;
    if canonical != expected {
        return Err(BoxError::NoRealBox);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let metadata = fs::symlink_metadata(path).map_err(|_| BoxError::NoRealBox)?;
        if metadata.uid() != 0 {
            return Err(BoxError::NoRealBox);
        }
    }
    Ok(())
}

fn is_executable(metadata: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        !metadata.is_dir()
    }
}

fn create_session_dir(session_root: &Path) -> Result<PathBuf, BoxError> {
    for _ in 0..32 {
        let seq = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let name = format!("macos-box-{}-{seq}-{nanos}", std::process::id());
        let dir = session_root.join(name);
        match create_private_dir(&dir) {
            Ok(()) => {
                if let Err(err) = set_private_dir_mode(&dir) {
                    let _ = fs::remove_dir(&dir);
                    return Err(BoxError::Io(err));
                }
                return Ok(dir);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(BoxError::Io(err)),
        }
    }
    Err(BoxError::Unavailable(
        "could not allocate a unique session folder".into(),
    ))
}

#[cfg(unix)]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    builder.create(path)
}

#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    fs::DirBuilder::new().create(path)
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), BoxError> {
    let mut file = open_private_file(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn open_private_file(path: &Path) -> Result<File, BoxError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

#[cfg(unix)]
fn set_private_dir_mode(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn set_private_dir_mode(path: &Path) -> std::io::Result<()> {
    let permissions = fs::metadata(path)?.permissions();
    fs::set_permissions(path, permissions)
}

fn read_brief(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(PREFLIGHT_DETAIL_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        None
    } else {
        Some(collapsed.chars().take(PREFLIGHT_DETAIL_CHARS).collect())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::Duration;

    use super::*;
    use crate::boxed::GatePort;

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        real_home: PathBuf,
        friend: PathBuf,
        settings: PathBuf,
        signin: PathBuf,
        skills: PathBuf,
        session_root: PathBuf,
        program: PathBuf,
    }

    fn make_fixture(agent: ProfileAgent) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let real_home = root.join("home");
        let friend = root.join("data/friends/friend-a");
        let settings = root.join("data/settings/friend-a");
        let signin = root.join("data/signin");
        let skills = root.join("data/skills/on");
        let session_root = root.join("data/runs");
        let bin = root.join("bin");
        for path in [&real_home, &friend, &skills, &bin] {
            fs::create_dir_all(path).unwrap();
        }
        let program = bin.join(match agent {
            ProfileAgent::ClaudeCode => "claude",
            ProfileAgent::Codex => "codex",
        });
        write_executable(&program, "#!/bin/sh\nexit 0\n");
        Fixture {
            _dir: dir,
            root,
            real_home,
            friend,
            settings,
            signin,
            skills,
            session_root,
            program,
        }
    }

    fn template(fixture: &Fixture, agent: ProfileAgent) -> ProfileRequest {
        ProfileRequest {
            agent,
            gate_port: GatePort::new(18_080).expect("test port is non-zero"),
            friend_folder: fixture.friend.clone(),
            settings_home: fixture.settings.clone(),
            signin_folder: fixture.signin.clone(),
            real_home: fixture.real_home.clone(),
            agent_program: fixture.program.clone(),
            skills_folder: fixture.skills.clone(),
            probe_helper_program: None,
            codex_program_dir: None,
            sign_in_flow: false,
        }
    }

    fn write_executable(path: &Path, body: &str) {
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn symlink_claude_program(fixture: &Fixture) -> (PathBuf, PathBuf) {
        let versions = fixture
            .real_home
            .join(".local/share/claude/versions/2.1.358");
        fs::create_dir_all(&versions).unwrap();
        let target = versions.join("claude");
        write_executable(&target, "#!/bin/sh\nexit 0\n");
        let bin = fixture.real_home.join(".local/bin");
        fs::create_dir_all(&bin).unwrap();
        let link = bin.join("claude");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        (link, fs::canonicalize(target).unwrap())
    }

    fn symlink_npm_codex_program(fixture: &Fixture) -> (PathBuf, PathBuf, PathBuf) {
        let package = fixture.root.join("prefix/lib/node_modules/@openai/codex");
        let launcher = package.join("bin/codex.js");
        let native = package.join("node_modules/@openai/codex-darwin-arm64/bin/codex");
        for path in [&launcher, &native] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            write_executable(path, "#!/bin/sh\nexit 0\n");
        }
        let bin = fixture.root.join("prefix/bin");
        fs::create_dir_all(&bin).unwrap();
        let link = bin.join("codex");
        std::os::unix::fs::symlink(&launcher, &link).unwrap();
        (
            link,
            fs::canonicalize(&launcher).unwrap(),
            fs::canonicalize(&package).unwrap(),
        )
    }

    fn assert_resolved_claude_profile(profile: &str, real_home: &Path, link: &Path, target: &Path) {
        let target_dir = target.parent().unwrap();
        let link_dir = link.parent().unwrap();
        let read_allow = {
            let from = profile.find("(allow file-read*").unwrap();
            let rest = &profile[from..];
            &rest[..rest.find("(allow file-read-metadata").unwrap()]
        };
        let exec_allow = {
            let from = profile.find("(allow process-exec").unwrap();
            let rest = &profile[from..];
            &rest[..rest.find("(allow signal").unwrap()]
        };
        let target_literal = format!("(literal \"{}\")", target.display());
        let target_subpath = format!("(subpath \"{}\")", target_dir.display());
        assert!(
            read_allow.contains(&target_literal),
            "read allow missing resolved literal"
        );
        assert!(
            read_allow.contains(&target_subpath),
            "read allow missing resolved folder"
        );
        assert!(
            exec_allow.contains(&target_literal),
            "exec allow missing resolved literal"
        );
        assert!(
            exec_allow.contains(&target_subpath),
            "exec allow missing resolved folder"
        );

        // The raw launcher symlink path and its folder are not needed.
        assert!(!profile.contains(&format!("(literal \"{}\")", link.display())));
        assert!(!profile.contains(&format!("(subpath \"{}\")", link.display())));
        assert!(!profile.contains(&format!("(subpath \"{}\")", link_dir.display())));
        // Nothing wider than the resolved program folder is allowed.
        for broad in [
            real_home.to_path_buf(),
            real_home.join(".local"),
            real_home.join(".local/share"),
            real_home.join(".local/share/claude"),
        ] {
            assert!(
                !profile.contains(&format!("(subpath \"{}\")", broad.display())),
                "broad subpath allowed: {}",
                broad.display()
            );
        }

        // Sensitive real-home folders stay explicitly denied.
        let read_deny = {
            let from = profile.find("(deny file-read*").unwrap();
            let rest = &profile[from..];
            &rest[..rest.find("(deny file-write*").unwrap()]
        };
        for denied in [
            ".claude",
            ".codex",
            ".ssh",
            "Library/Keychains",
            "Library/Application Support/Claude",
            "Library/Application Support/Codex",
        ] {
            assert!(
                read_deny.contains(&format!(
                    "(subpath \"{}\")",
                    real_home.join(denied).display()
                )),
                "missing deny for {denied}"
            );
        }
    }

    fn write_script(path: &Path, log: &Path, env_log: &Path, body: &str) {
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nenv > '{}'\n{body}\n",
            log.display(),
            env_log.display()
        );
        write_executable(path, &script);
    }

    fn fake_launcher(
        fixture: &Fixture,
        agent: ProfileAgent,
        script: &str,
    ) -> (MacBoxLauncher, PathBuf, PathBuf) {
        let log = fixture.root.join("sandbox.args");
        let env_log = fixture.root.join("sandbox.env");
        let sandbox = fixture.root.join("fake-sandbox-exec");
        write_script(&sandbox, &log, &env_log, script);
        let launcher = MacBoxLauncher::for_test(template(fixture, agent), &sandbox)
            .with_session_root(&fixture.session_root)
            .with_preflight_timeout(Duration::from_secs(2));
        (launcher, log, env_log)
    }

    #[test]
    fn prepared_command_wraps_with_sandbox_exec() {
        let prepared = PreparedMacBox {
            id: BoxId::new("box-1"),
            profile_path: PathBuf::from("/tmp/session/profile.sb"),
            profile_text: String::new(),
            sandbox_exec: PathBuf::from(SYSTEM_SANDBOX_EXEC),
        };
        let args = prepared.command_args(
            Path::new("/opt/homebrew/bin/claude"),
            &[OsString::from("--version")],
        );
        assert_eq!(
            args,
            vec![
                OsString::from("-f"),
                OsString::from("/tmp/session/profile.sb"),
                OsString::from("/opt/homebrew/bin/claude"),
                OsString::from("--version"),
            ]
        );
    }

    #[test]
    fn sandbox_exec_symlink_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("sandbox-exec");
        write_executable(&real, "#!/bin/sh\nexit 0\n");
        let link = dir.path().join("sandbox-exec-link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(require_sandbox_exec_leaf(&real).is_ok());
        assert!(matches!(
            require_sandbox_exec_leaf(&link),
            Err(BoxError::NoRealBox)
        ));
    }

    #[test]
    fn test_fake_is_refused_without_debug_assertions() {
        assert!(ensure_test_fake(true).is_ok());
        assert!(matches!(
            ensure_test_fake(false),
            Err(BoxError::Unavailable(_))
        ));
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn prepare_writes_private_profile_preflights_and_returns_session() {
        let fixture = make_fixture(ProfileAgent::ClaudeCode);
        let (launcher, log, env_log) = fake_launcher(&fixture, ProfileAgent::ClaudeCode, "exit 0");
        let prepared = launcher
            .prepare(
                "claude",
                &fixture.friend,
                &fixture.settings,
                BoxLimits::default(),
            )
            .unwrap();
        assert!(prepared.id.as_str().starts_with("macos-box-"));
        assert_eq!(
            prepared.sandbox_exec,
            fixture.root.join("fake-sandbox-exec")
        );
        let profile = fs::read_to_string(&prepared.profile_path).unwrap();
        assert_eq!(profile, prepared.profile_text);
        let friend = fs::canonicalize(&fixture.friend).unwrap();
        let settings = fs::canonicalize(&fixture.settings).unwrap();
        let signin = fs::canonicalize(&fixture.signin).unwrap();
        let skills = fs::canonicalize(&fixture.skills).unwrap();
        assert!(profile.contains(&format!("(subpath \"{}\")", friend.display())));
        assert!(profile.contains(&format!("(subpath \"{}\")", settings.display())));
        assert!(profile.contains(&format!("(subpath \"{}\")", signin.display())));
        assert!(profile.contains(&format!("(subpath \"{}\")", skills.display())));
        assert!(profile.contains("(remote ip \"localhost:18080\")"));
        assert!(!profile.contains("__"));

        assert_eq!(
            fs::metadata(&prepared.profile_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            prepared
                .profile_path
                .parent()
                .unwrap()
                .metadata()
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&fixture.settings)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(fixture.settings.join("tmp"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&fixture.signin).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&fixture.session_root)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );

        let args: Vec<String> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(
            args,
            vec![
                "-f".to_owned(),
                prepared.profile_path.display().to_string(),
                "/usr/bin/true".to_owned()
            ]
        );
        let env = fs::read_to_string(&env_log).unwrap();
        let mut values = BTreeMap::new();
        for line in env.lines() {
            if let Some((key, value)) = line.split_once('=') {
                values.insert(key.to_owned(), value.to_owned());
            }
        }
        assert_eq!(
            values.get("HOME").map(String::as_str),
            Some(settings.to_str().unwrap())
        );
        let tmp = fs::canonicalize(fixture.settings.join("tmp")).unwrap();
        assert_eq!(
            values.get("TMPDIR").map(String::as_str),
            Some(tmp.to_str().unwrap())
        );
        assert_eq!(
            values.get("PATH").map(String::as_str),
            Some("/usr/bin:/bin:/usr/sbin:/sbin")
        );
        for key in values.keys() {
            for prefix in ["CARGO", "RUST", "ANTHROPIC", "OPENAI", "AWS", "SSH"] {
                assert!(!key.starts_with(prefix), "host env leaked: {key}");
            }
        }
    }

    #[tokio::test]
    async fn prepare_uses_a_unique_private_session_and_launch_returns_its_id() {
        let fixture = make_fixture(ProfileAgent::ClaudeCode);
        let (launcher, _log, _env_log) =
            fake_launcher(&fixture, ProfileAgent::ClaudeCode, "exit 0");
        let first = launcher
            .prepare(
                "claude",
                &fixture.friend,
                &fixture.settings,
                BoxLimits::default(),
            )
            .unwrap();
        let second = launcher
            .prepare(
                "claude",
                &fixture.friend,
                &fixture.settings,
                BoxLimits::default(),
            )
            .unwrap();
        assert_ne!(first.id, second.id);
        assert_ne!(first.profile_path, second.profile_path);
        let id = launcher
            .launch(
                "claude",
                &fixture.friend,
                &fixture.settings,
                BoxLimits::default(),
            )
            .await
            .unwrap();
        assert!(id.as_str().starts_with("macos-box-"));
    }

    #[tokio::test]
    async fn codex_launcher_renders_the_codex_profile() {
        let fixture = make_fixture(ProfileAgent::Codex);
        let (launcher, _log, _env_log) = fake_launcher(&fixture, ProfileAgent::Codex, "exit 0");
        let prepared = launcher
            .prepare(
                "codex",
                &fixture.friend,
                &fixture.settings,
                BoxLimits::default(),
            )
            .unwrap();
        assert!(prepared.profile_text.contains("production codex profile"));
        assert!(
            prepared
                .profile_text
                .contains("(allow file-read-metadata (literal \"/etc\"))")
        );
    }

    #[tokio::test]
    async fn preflight_failure_refuses_and_removes_the_session_folder() {
        let fixture = make_fixture(ProfileAgent::ClaudeCode);
        let (launcher, _log, _env_log) = fake_launcher(
            &fixture,
            ProfileAgent::ClaudeCode,
            "echo 'sandbox-exec: bad profile line 1' >&2\nexit 9",
        );
        let err = launcher
            .prepare(
                "claude",
                &fixture.friend,
                &fixture.settings,
                BoxLimits::default(),
            )
            .unwrap_err();
        match err {
            BoxError::Unavailable(message) => {
                assert!(message.contains("could not be applied"));
                assert!(message.contains("refusing to start an agent"));
                assert!(message.contains("bad profile line 1"));
            }
            other => panic!("unexpected error: {other}"),
        }
        assert!(fixture.session_root.is_dir());
        assert_eq!(fs::read_dir(&fixture.session_root).unwrap().count(), 0);

        let missing = fixture.root.join("no-such-sandbox-exec");
        let launcher =
            MacBoxLauncher::for_test(template(&fixture, ProfileAgent::ClaudeCode), &missing)
                .with_session_root(&fixture.session_root);
        let err = launcher
            .prepare(
                "claude",
                &fixture.friend,
                &fixture.settings,
                BoxLimits::default(),
            )
            .unwrap_err();
        assert!(matches!(err, BoxError::NoRealBox));
        assert_eq!(fs::read_dir(&fixture.session_root).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn preflight_timeout_refuses_and_removes_the_session_folder() {
        let fixture = make_fixture(ProfileAgent::ClaudeCode);
        let (launcher, _log, _env_log) =
            fake_launcher(&fixture, ProfileAgent::ClaudeCode, "exec /bin/sleep 5");
        let launcher = launcher.with_preflight_timeout(Duration::from_millis(100));
        let started = Instant::now();
        let err = launcher
            .prepare(
                "claude",
                &fixture.friend,
                &fixture.settings,
                BoxLimits::default(),
            )
            .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(5));
        match err {
            BoxError::Unavailable(message) => assert!(message.contains("timed out")),
            other => panic!("unexpected error: {other}"),
        }
        assert_eq!(fs::read_dir(&fixture.session_root).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn invalid_requests_and_templates_are_refused_before_preflight() {
        let fixture = make_fixture(ProfileAgent::ClaudeCode);
        let (launcher, log, _env_log) = fake_launcher(&fixture, ProfileAgent::ClaudeCode, "exit 0");

        assert!(matches!(
            launcher
                .prepare(
                    "codex",
                    &fixture.friend,
                    &fixture.settings,
                    BoxLimits::default()
                )
                .unwrap_err(),
            BoxError::Invalid(_)
        ));
        assert!(matches!(
            launcher
                .prepare(
                    "other",
                    &fixture.friend,
                    &fixture.settings,
                    BoxLimits::default()
                )
                .unwrap_err(),
            BoxError::Invalid(_)
        ));
        let zero_limits = BoxLimits {
            wall_clock: Duration::ZERO,
            ..BoxLimits::default()
        };
        assert!(matches!(
            launcher
                .prepare("claude", &fixture.friend, &fixture.settings, zero_limits)
                .unwrap_err(),
            BoxError::Invalid(_)
        ));
        assert!(matches!(
            launcher
                .prepare(
                    "claude",
                    &fixture.root.join("missing-friend"),
                    &fixture.settings,
                    BoxLimits::default()
                )
                .unwrap_err(),
            BoxError::Invalid(_)
        ));
        assert!(matches!(
            launcher
                .prepare(
                    "claude",
                    &fixture.friend,
                    &fixture.friend.join("settings"),
                    BoxLimits::default()
                )
                .unwrap_err(),
            BoxError::Invalid(_)
        ));
        assert!(!fixture.settings.exists());
        assert!(!log.exists());

        let nonexec_fixture = make_fixture(ProfileAgent::ClaudeCode);
        fs::set_permissions(&nonexec_fixture.program, fs::Permissions::from_mode(0o644)).unwrap();
        let (nonexec_launcher, log, _env_log) =
            fake_launcher(&nonexec_fixture, ProfileAgent::ClaudeCode, "exit 0");
        assert!(matches!(
            nonexec_launcher
                .prepare(
                    "claude",
                    &nonexec_fixture.friend,
                    &nonexec_fixture.settings,
                    BoxLimits::default()
                )
                .unwrap_err(),
            BoxError::Invalid(_)
        ));
        assert!(!log.exists());

        let overlap_fixture = make_fixture(ProfileAgent::ClaudeCode);
        let mut overlap = template(&overlap_fixture, ProfileAgent::ClaudeCode);
        overlap.friend_folder = overlap_fixture.friend.clone();
        let log = overlap_fixture.root.join("sandbox.args");
        let env_log = overlap_fixture.root.join("sandbox.env");
        let sandbox = overlap_fixture.root.join("fake-sandbox-exec");
        write_script(&sandbox, &log, &env_log, "exit 0");
        let launcher = MacBoxLauncher::for_test(overlap, &sandbox)
            .with_session_root(&overlap_fixture.friend)
            .with_preflight_timeout(Duration::from_secs(2));
        assert!(matches!(
            launcher
                .prepare(
                    "claude",
                    &overlap_fixture.friend,
                    &overlap_fixture.settings,
                    BoxLimits::default()
                )
                .unwrap_err(),
            BoxError::Invalid(_)
        ));
        assert!(!log.exists());
    }

    #[test]
    fn task_layout_with_sibling_sessions_passes_and_overlap_is_refused() {
        let fixture = make_fixture(ProfileAgent::ClaudeCode);
        let task_root = fixture
            .root
            .join("data/box-sessions/claude-code/friend-a/task-1");
        let settings = task_root.join("settings");
        fs::create_dir_all(&settings).unwrap();
        fs::set_permissions(&settings, fs::Permissions::from_mode(0o700)).unwrap();
        let log = fixture.root.join("task-sandbox.args");
        let env_log = fixture.root.join("task-sandbox.env");
        let sandbox = fixture.root.join("task-fake-sandbox-exec");
        write_script(&sandbox, &log, &env_log, "exit 0");
        let fallback = fixture.root.join("data/box-sessions/claude-code");
        let launcher =
            MacBoxLauncher::for_test(template(&fixture, ProfileAgent::ClaudeCode), &sandbox)
                .with_session_root(&fallback)
                .with_session_root_beside_settings()
                .with_preflight_timeout(Duration::from_secs(2));
        let prepared = launcher
            .prepare("claude", &fixture.friend, &settings, BoxLimits::default())
            .unwrap();
        assert!(log.is_file());
        assert!(
            prepared
                .profile_path
                .starts_with(task_root.join("sessions"))
        );
        assert!(!prepared.profile_path.starts_with(&settings));
        assert!(settings.join("tmp").is_dir());
        assert!(prepared.profile_path.parent().unwrap().is_dir());

        // A session root that overlaps the settings home is still refused
        // strictly by validate_session_root, without creating anything.
        let overlap_log = fixture.root.join("overlap-sandbox.args");
        let overlap_env = fixture.root.join("overlap-sandbox.env");
        let overlap_sandbox = fixture.root.join("overlap-fake-sandbox-exec");
        write_script(&overlap_sandbox, &overlap_log, &overlap_env, "exit 0");
        let overlap = MacBoxLauncher::for_test(
            template(&fixture, ProfileAgent::ClaudeCode),
            &overlap_sandbox,
        )
        .with_session_root(&task_root)
        .with_preflight_timeout(Duration::from_secs(2));
        let err = overlap
            .prepare("claude", &fixture.friend, &settings, BoxLimits::default())
            .unwrap_err();
        match err {
            BoxError::Invalid(message) => {
                assert!(
                    message.contains("must not overlap the settings home"),
                    "{message}"
                );
            }
            other => panic!("unexpected error: {other}"),
        }
        assert!(!overlap_log.exists());
    }

    fn write_sign_in_script(
        fixture: &Fixture,
        agent: ProfileAgent,
        root: &Path,
        marker_body: &str,
        after_marker: &str,
    ) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let log = fixture.root.join("signin.args");
        let env_log = fixture.root.join("signin.env");
        let profile_copy = fixture.root.join("signin.profile");
        let sandbox = root.join("fake-sandbox-exec");
        let body = match agent {
            ProfileAgent::ClaudeCode => format!(
                "mkdir -p \"$(dirname \"$CLAUDE_CONFIG_DIR/.credentials.json\")\"\nprintf '%s' '{marker_body}' > \"$CLAUDE_CONFIG_DIR/.credentials.json\"\n{after_marker}\n"
            ),
            ProfileAgent::Codex => format!(
                "mkdir -p \"$CODEX_HOME\"\nprintf '%s' '{marker_body}' > \"$CODEX_HOME/auth.json\"\n{after_marker}\n"
            ),
        };
        let script = format!(
            "#!/bin/sh\n\
printf '%s\\n' \"$@\" >> '{}'\n\
if [ \"$3\" = \"/usr/bin/true\" ]; then\n\
  printf 'preflight\\n' >> '{}'\n\
  exit 0\n\
fi\n\
cp \"$2\" '{}' 2>/dev/null || true\n\
env | sort > '{}'\n\
{}",
            log.display(),
            env_log.display(),
            profile_copy.display(),
            env_log.display(),
            body,
        );
        write_executable(&sandbox, &script);
        (sandbox, log, env_log, profile_copy)
    }

    fn sign_in_request<'a>(
        fixture: &'a Fixture,
        agent: &'a str,
        marker: &'a Path,
        signed_in: &'a dyn Fn() -> bool,
        timeout: Duration,
    ) -> SignInBoxRequest<'a> {
        SignInBoxRequest {
            agent,
            friend_folder: &fixture.friend,
            settings_home: &fixture.settings,
            signin_folder: &fixture.signin,
            marker_path: marker,
            limits: BoxLimits::default(),
            timeout,
            signed_in,
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn run_sign_in_claude_constructs_command_env_profile_and_cleans_session() {
        let fixture = make_fixture(ProfileAgent::ClaudeCode);
        let (sandbox, log, env_log, profile_copy) = write_sign_in_script(
            &fixture,
            ProfileAgent::ClaudeCode,
            &fixture.root,
            r#"{"token":"FAKE-TOKEN-inside-box"}"#,
            "exit 0",
        );
        let launcher =
            MacBoxLauncher::for_test(template(&fixture, ProfileAgent::ClaudeCode), &sandbox)
                .with_session_root(&fixture.session_root)
                .with_preflight_timeout(Duration::from_secs(2));
        let marker = fixture.signin.join(".credentials.json");
        let signed = || marker.is_file();
        let request = sign_in_request(&fixture, "claude", &marker, &signed, Duration::from_secs(5));
        let result = launcher.run_sign_in(&request).unwrap();
        assert_eq!(result.exit_code, Some(0));
        assert!(result.signed_in);
        assert!(!result.timed_out);
        assert!(marker.is_file());

        let args: Vec<String> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        // First call is the fail-closed preflight, then the actual CLI.
        assert_eq!(args[0], "-f");
        assert_eq!(args[2], "/usr/bin/true");
        assert_eq!(args[3], "-f");
        let profile_path = PathBuf::from(&args[1]);
        assert_eq!(args[4], profile_path.display().to_string());
        assert_eq!(args[5], fixture.program.display().to_string());
        assert_eq!(
            args.len(),
            6,
            "Claude Code login is interactive with no arguments"
        );

        let profile = fs::read_to_string(&profile_copy).unwrap();
        assert!(profile.starts_with(";; Batonly box: production claude-code profile"));
        assert!(profile.contains("(deny default)"));
        assert!(profile.contains("(regex #\"^/dev/ttys[0-9]+$\")"));
        assert!(profile.contains(&format!("(subpath \"{}\")", fixture.signin.display())));
        assert!(profile.contains(&format!("(subpath \"{}\")", fixture.settings.display())));
        assert!(profile.contains(&format!("(subpath \"{}\")", fixture.friend.display())));
        assert!(profile.contains("(remote ip \"localhost:18080\")"));
        assert!(profile.contains("(deny network*)"));
        for denied in [
            fixture.real_home.join(".claude"),
            fixture.real_home.join(".codex"),
            fixture.real_home.join("Library/Keychains"),
            fixture.real_home.join("Library/Application Support/Claude"),
        ] {
            assert!(
                profile.contains(&format!("(subpath \"{}\")", denied.display())),
                "missing deny for {}",
                denied.display()
            );
        }
        assert!(profile.contains("(global-name \"com.apple.pasteboard.1\")"));
        assert!(profile.contains("(literal \"/usr/bin/open\")"));
        assert!(profile.contains("(literal \"/usr/bin/osascript\")"));

        let env_text = fs::read_to_string(&env_log).unwrap();
        let mut env = BTreeMap::new();
        for line in env_text.lines() {
            if let Some((key, value)) = line.split_once('=') {
                env.insert(key.to_owned(), value.to_owned());
            }
        }
        assert_eq!(
            env.get("HOME").map(String::as_str),
            fixture.settings.to_str()
        );
        assert_eq!(
            env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
            fixture.signin.to_str()
        );
        assert_eq!(
            env.get("TMPDIR").map(String::as_str),
            fixture.settings.join("tmp").to_str()
        );
        assert_eq!(
            env.get("CLAUDE_CODE_TMPDIR").map(String::as_str),
            fixture.settings.join("tmp").to_str()
        );
        for key in [
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            assert_eq!(
                env.get(key).map(String::as_str),
                Some("http://127.0.0.1:18080")
            );
        }
        assert_eq!(env.get("NO_PROXY").map(String::as_str), Some(""));
        assert_eq!(
            env.get("DISABLE_AUTOUPDATER").map(String::as_str),
            Some("1")
        );
        for key in env.keys() {
            for prefix in ["CARGO", "RUST", "ANTHROPIC", "OPENAI", "AWS", "SSH"] {
                assert!(!key.starts_with(prefix), "host env leaked: {key}");
            }
        }
        assert!(!env_text.contains("FAKE-TOKEN-inside-box"));
        assert!(!profile.contains("FAKE-TOKEN-inside-box"));
        // The private session folder and its profile are removed afterwards.
        assert_eq!(fs::read_dir(&fixture.session_root).unwrap().count(), 0);
        assert!(!profile_path.exists());
        // The sharing-only folder is kept; the real home was untouched.
        assert!(fixture.signin.is_dir());
    }

    #[test]
    fn sign_in_preflight_checks_sensitive_paths_and_keeps_the_approved_directory() {
        use crate::boxed::profile::validate_sign_in_program;

        let fixture = make_fixture(ProfileAgent::Codex);
        let home = &fixture.real_home;
        let dir = home.join(".codex/packages/standalone");
        let program = dir.join("current/bin/codex");
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        write_executable(&program, "#!/bin/sh\nexit 0\n");
        assert!(validate_sign_in_program(home, ProfileAgent::Codex, &program, None).is_err());
        assert!(validate_sign_in_program(home, ProfileAgent::ClaudeCode, &program, None).is_err());
        validate_sign_in_program(home, ProfileAgent::Codex, &program, Some(&dir)).unwrap();

        let mut profile = template(&fixture, ProfileAgent::Codex);
        profile.agent_program = program;
        profile.codex_program_dir = Some(dir.clone());
        let launcher = MacBoxLauncher::new(profile);
        let marker = fixture.signin.join("codex/auth.json");
        let request = sign_in_request(
            &fixture,
            "codex",
            &marker,
            &|| false,
            Duration::from_secs(5),
        );
        assert_eq!(
            launcher
                .sign_in_profile(&request)
                .unwrap()
                .codex_program_dir,
            Some(dir)
        );
    }

    #[test]
    fn run_sign_in_codex_builds_login_command_and_allows_shell_installer_program_folder() {
        let fixture = make_fixture(ProfileAgent::Codex);
        let program_dir = fixture.real_home.join(".codex").join("bin");
        fs::create_dir_all(&program_dir).unwrap();
        let program = program_dir.join("codex");
        write_executable(&program, "#!/bin/sh\nexit 0\n");
        let mut req = template(&fixture, ProfileAgent::Codex);
        req.agent_program.clone_from(&program);
        req.codex_program_dir = None;
        let (sandbox, log, env_log, profile_copy) = write_sign_in_script(
            &fixture,
            ProfileAgent::Codex,
            &fixture.root,
            r#"{"tokens":{"access_token":"FAKE-TOKEN-codex"}}"#,
            "exit 0",
        );
        let launcher = MacBoxLauncher::for_test(req, &sandbox)
            .with_session_root(&fixture.session_root)
            .with_preflight_timeout(Duration::from_secs(2));
        let marker = fixture.signin.join("codex").join("auth.json");
        let signed = || marker.is_file();
        let request = sign_in_request(&fixture, "codex", &marker, &signed, Duration::from_secs(5));
        let result = launcher.run_sign_in(&request).unwrap();
        assert!(result.signed_in);
        assert_eq!(result.exit_code, Some(0));
        assert!(marker.is_file());

        let args: Vec<String> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(args[0], "-f");
        assert_eq!(args[2], "/usr/bin/true");
        assert_eq!(args[3], "-f");
        assert_eq!(args[5], program.display().to_string());
        assert_eq!(&args[args.len() - 2..], &["login", "--device-auth"]);
        assert_eq!(args.len(), 8);

        let profile = fs::read_to_string(&profile_copy).unwrap();
        assert!(profile.contains("production codex profile"));
        assert!(profile.contains("(regex #\"^/dev/ttys[0-9]+$\")"));
        assert!(profile.contains("Codex shell-installer program folder only"));
        assert!(profile.contains(&format!(
            "(allow file-read*\n    (subpath \"{}\")",
            program_dir.display()
        )));
        assert!(profile.contains(&format!(
            "(subpath \"{}\")",
            fixture.real_home.join(".codex").display()
        )));
        let codex_allow = {
            let from = profile
                .find(";; Codex shell-installer program folder only")
                .unwrap();
            let rest = &profile[from..];
            &rest[..rest.find("(deny network*)").unwrap()]
        };
        assert!(codex_allow.contains(&format!(
            "(allow process-exec\n    (subpath \"{}\")",
            program_dir.display()
        )));
        assert!(!codex_allow.contains("sessions"));
        assert!(!codex_allow.contains("auth.json"));
        assert!(profile.contains("(allow file-read-metadata (literal \"/etc\"))"));

        let env_text = fs::read_to_string(&env_log).unwrap();
        let mut env = BTreeMap::new();
        for line in env_text.lines() {
            if let Some((key, value)) = line.split_once('=') {
                env.insert(key.to_owned(), value.to_owned());
            }
        }
        assert_eq!(
            env.get("CODEX_HOME").map(String::as_str),
            fixture.signin.join("codex").to_str()
        );
        assert_eq!(
            env.get("CODEX_CA_CERTIFICATE").map(String::as_str),
            Some("/private/etc/ssl/cert.pem")
        );
        assert_eq!(
            env.get("SSL_CERT_FILE").map(String::as_str),
            Some("/private/etc/ssl/cert.pem")
        );
        assert_eq!(
            env.get("HOME").map(String::as_str),
            fixture.settings.to_str()
        );
        assert_eq!(fs::read_dir(&fixture.session_root).unwrap().count(), 0);
    }

    #[test]
    fn run_sign_in_stops_when_marker_appears_and_cleans_up() {
        let fixture = make_fixture(ProfileAgent::ClaudeCode);
        let (sandbox, _log, _env_log, _profile_copy) = write_sign_in_script(
            &fixture,
            ProfileAgent::ClaudeCode,
            &fixture.root,
            r#"{"token":"FAKE-TOKEN-auto-exit"}"#,
            "sleep 30",
        );
        let launcher =
            MacBoxLauncher::for_test(template(&fixture, ProfileAgent::ClaudeCode), &sandbox)
                .with_session_root(&fixture.session_root)
                .with_preflight_timeout(Duration::from_secs(2));
        let marker = fixture.signin.join(".credentials.json");
        let signed = || marker.is_file();
        let request = sign_in_request(&fixture, "claude", &marker, &signed, Duration::from_secs(5));
        let started = Instant::now();
        let result = launcher.run_sign_in(&request).unwrap();
        assert!(started.elapsed() < Duration::from_secs(4));
        assert!(result.signed_in);
        assert!(!result.timed_out);
        assert_eq!(fs::read_dir(&fixture.session_root).unwrap().count(), 0);
    }

    #[test]
    fn run_sign_in_timeout_stops_child_and_cleans_up() {
        let fixture = make_fixture(ProfileAgent::ClaudeCode);
        let log = fixture.root.join("signin.args");
        let env_log = fixture.root.join("signin.env");
        let sandbox = fixture.root.join("fake-sandbox-exec");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\nif [ \"$3\" = \"/usr/bin/true\" ]; then exit 0; fi\nsleep 30\n",
            log.display()
        );
        write_executable(&sandbox, &script);
        let _ = env_log;
        let launcher =
            MacBoxLauncher::for_test(template(&fixture, ProfileAgent::ClaudeCode), &sandbox)
                .with_session_root(&fixture.session_root)
                .with_preflight_timeout(Duration::from_secs(2));
        let marker = fixture.signin.join(".credentials.json");
        let signed = || marker.is_file();
        let request = sign_in_request(
            &fixture,
            "claude",
            &marker,
            &signed,
            Duration::from_millis(250),
        );
        let started = Instant::now();
        let result = launcher.run_sign_in(&request).unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(result.timed_out);
        assert!(!result.signed_in);
        assert!(!marker.exists());
        assert_eq!(fs::read_dir(&fixture.session_root).unwrap().count(), 0);
    }

    #[test]
    fn run_sign_in_fails_closed_without_a_real_box_or_sandbox_exec() {
        let fixture = make_fixture(ProfileAgent::ClaudeCode);
        let missing = fixture.root.join("no-such-sandbox-exec");
        let launcher =
            MacBoxLauncher::for_test(template(&fixture, ProfileAgent::ClaudeCode), &missing)
                .with_session_root(&fixture.session_root);
        let marker = fixture.signin.join(".credentials.json");
        let signed = || marker.is_file();
        let request = sign_in_request(&fixture, "claude", &marker, &signed, Duration::from_secs(5));
        let err = launcher.run_sign_in(&request).unwrap_err();
        assert!(matches!(err, BoxError::NoRealBox));
        assert!(!marker.exists());
        assert!(!fixture.settings.exists());
        assert!(!fixture.session_root.exists());
    }

    #[test]
    fn sign_in_rejects_marker_outside_sharing_folder_and_wrong_agent() {
        let fixture = make_fixture(ProfileAgent::ClaudeCode);
        let (sandbox, _log, _env_log, _profile_copy) = write_sign_in_script(
            &fixture,
            ProfileAgent::ClaudeCode,
            &fixture.root,
            "{}",
            "exit 0",
        );
        let launcher =
            MacBoxLauncher::for_test(template(&fixture, ProfileAgent::ClaudeCode), &sandbox)
                .with_session_root(&fixture.session_root)
                .with_preflight_timeout(Duration::from_secs(2));
        let outside = fixture.root.join("outside-marker");
        let signed = || false;
        let request = sign_in_request(
            &fixture,
            "claude",
            &outside,
            &signed,
            Duration::from_secs(1),
        );
        assert!(matches!(
            launcher.run_sign_in(&request).unwrap_err(),
            BoxError::Invalid(_)
        ));
        let marker = fixture.signin.join(".credentials.json");
        let request = sign_in_request(&fixture, "codex", &marker, &signed, Duration::from_secs(1));
        assert!(matches!(
            launcher.run_sign_in(&request).unwrap_err(),
            BoxError::Invalid(_)
        ));
        assert!(!fixture.session_root.exists());
    }

    #[test]
    fn terminal_script_quotes_values_syntax_checks_and_has_no_token() {
        let fixture = make_fixture(ProfileAgent::Codex);
        let mut profile = template(&fixture, ProfileAgent::Codex);
        profile.sign_in_flow = true;
        let prepared = PreparedMacBox {
            id: BoxId::new("sign-in-test"),
            profile_path: fixture.root.join("session").join("profile.sb"),
            profile_text: String::new(),
            sandbox_exec: fixture.root.join("fake sandbox-exec"),
        };
        let marker = fixture.signin.join("codex").join("auth.json");
        let status = fixture.root.join("signin.status");
        let stop = fixture.root.join("signin.stop");
        let signed = || false;
        let request = SignInBoxRequest {
            agent: "codex",
            friend_folder: &fixture.friend,
            settings_home: &fixture.settings,
            signin_folder: &fixture.signin,
            marker_path: &marker,
            limits: BoxLimits::default(),
            timeout: Duration::from_secs(30),
            signed_in: &signed,
        };
        let script = terminal_script(&profile, &request, &prepared, &status, &stop).unwrap();
        assert!(script.starts_with("#!/bin/sh\n"));
        assert!(script.contains("/usr/bin/env -i"));
        assert!(!script.contains("export "));
        assert!(script.contains("'CODEX_HOME="));
        assert!(script.contains("'HTTPS_PROXY=http://127.0.0.1:18080'"));
        assert!(script.contains("login' '--device-auth'"));
        assert!(script.contains(&format!("'{}'", marker.display())));
        assert!(!script.contains("token"));
        let script_path = fixture.root.join("check-script.sh");
        fs::write(&script_path, script).unwrap();
        let status = Command::new("/bin/sh")
            .arg("-n")
            .arg(&script_path)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[cfg(unix)]
    #[test]
    fn terminal_script_clears_inherited_host_environment_before_launch() {
        use std::os::unix::fs::PermissionsExt as _;
        let fixture = make_fixture(ProfileAgent::Codex);
        let mut profile = template(&fixture, ProfileAgent::Codex);
        profile.sign_in_flow = true;
        let sandbox = fixture.root.join("fake-sandbox-exec");
        let child_env_log = fixture.root.join("child.env");
        let marker = fixture.signin.join("codex").join("auth.json");
        let sandbox_script = format!(
            "#!/bin/sh\nenv | sort > '{}'\nmkdir -p '{}'\nprintf '{{}}' > '{}'\nexit 0\n",
            child_env_log.display(),
            marker.parent().unwrap().display(),
            marker.display(),
        );
        write_executable(&sandbox, &sandbox_script);
        let prepared = PreparedMacBox {
            id: BoxId::new("sign-in-env-test"),
            profile_path: fixture.root.join("session").join("profile.sb"),
            profile_text: String::new(),
            sandbox_exec: sandbox,
        };
        let status = fixture.root.join("signin.status");
        let stop = fixture.root.join("signin.stop");
        let signed = || false;
        let request = SignInBoxRequest {
            agent: "codex",
            friend_folder: &fixture.friend,
            settings_home: &fixture.settings,
            signin_folder: &fixture.signin,
            marker_path: &marker,
            limits: BoxLimits::default(),
            timeout: Duration::from_secs(30),
            signed_in: &signed,
        };
        let script = terminal_script(&profile, &request, &prepared, &status, &stop).unwrap();
        assert!(!script.contains("HOSTILE"));
        assert!(!script.contains("SSH_AUTH_SOCK"));
        assert!(!script.contains("OPENAI_API_KEY"));
        let script_path = fixture.root.join("signin.command");
        fs::write(&script_path, script).unwrap();
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o700)).unwrap();
        let exit = Command::new("/bin/sh")
            .arg(&script_path)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", "/hostile/home")
            .env("SSH_AUTH_SOCK", "/tmp/HOSTILE-SSH-AGENT")
            .env("OPENAI_API_KEY", "sk-HOSTILE-OPENAI-CANARY")
            .env("ANTHROPIC_API_KEY", "sk-ant-HOSTILE-CANARY")
            .env("AWS_SECRET_ACCESS_KEY", "HOSTILE-AWS-CANARY")
            .env("SOME_UNLISTED_VAR", "HOSTILE-UNLISTED-CANARY")
            .status()
            .unwrap();
        assert!(exit.success());
        let env_text = fs::read_to_string(&child_env_log).unwrap();
        for hostile in [
            "SSH_AUTH_SOCK",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "AWS_SECRET_ACCESS_KEY",
            "SOME_UNLISTED_VAR",
            "HOSTILE-",
        ] {
            assert!(!env_text.contains(hostile), "hostile env leaked: {hostile}");
        }
        let mut child_env = BTreeMap::new();
        for line in env_text.lines() {
            if let Some((key, value)) = line.split_once('=') {
                child_env.insert(key.to_owned(), value.to_owned());
            }
        }
        assert_eq!(
            child_env.get("HOME").map(String::as_str),
            fixture.settings.to_str()
        );
        assert_eq!(
            child_env.get("CODEX_HOME").map(String::as_str),
            fixture.signin.join("codex").to_str()
        );
        assert_eq!(
            child_env.get("HTTPS_PROXY").map(String::as_str),
            Some("http://127.0.0.1:18080")
        );
        for key in child_env.keys() {
            for prefix in ["CARGO", "RUST", "ANTHROPIC", "OPENAI", "AWS", "SSH"] {
                assert!(!key.starts_with(prefix), "host env leaked: {key}");
            }
        }
        assert_eq!(fs::read_to_string(&status).unwrap().trim(), "0");
        assert!(marker.is_file());
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn probe_shell_prepare_runs_exact_bin_sh_for_both_agents_and_task_prepare_refuses_it() {
        for agent in [ProfileAgent::ClaudeCode, ProfileAgent::Codex] {
            let fixture = make_fixture(agent);
            let sandbox = fixture.root.join("fake-sandbox-exec");
            let log = fixture.root.join("probe-shell.log");
            let body = format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\nif [ \"$3\" = \"/usr/bin/true\" ]; then exit 0; fi\nshift 2\nexec \"$@\"\n",
                log.display()
            );
            write_executable(&sandbox, &body);
            let launcher = MacBoxLauncher::for_test(template(&fixture, agent), &sandbox)
                .with_session_root(&fixture.session_root)
                .with_preflight_timeout(Duration::from_secs(2));
            let request = BoxRequest {
                agent: match agent {
                    ProfileAgent::ClaudeCode => AgentSpec::claude(fixture.program.clone()),
                    ProfileAgent::Codex => AgentSpec::codex(fixture.program.clone()),
                },
                friend_folder: fixture.friend.clone(),
                settings_home: fixture.settings.clone(),
                sign_in_folder: fixture.signin.clone(),
                gate_port: GatePort::new(19_090).unwrap(),
                limits: BoxLimits::default(),
                skills_folder: Some(fixture.skills.clone()),
            };
            let probe_command = CommandSpec {
                program: PathBuf::from(PROBE_SHELL_PROGRAM),
                args: vec![
                    OsString::from("-c"),
                    OsString::from("printf probe-shell-ok"),
                ],
                env: BTreeMap::new(),
                cwd: fixture.friend.clone(),
            };
            let prepared =
                BoxLauncher::prepare_probe(&launcher, request.clone(), probe_command).unwrap();
            assert_eq!(prepared.command.program, sandbox);
            assert_eq!(prepared.command.args[0], OsString::from("-f"));
            assert_eq!(
                prepared.command.args[2],
                OsString::from(PROBE_SHELL_PROGRAM)
            );
            assert_eq!(prepared.command.args[3], OsString::from("-c"));
            let output = Command::new(&prepared.command.program)
                .args(&prepared.command.args)
                .env_clear()
                .envs(&prepared.command.env)
                .current_dir(&prepared.command.cwd)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "probe shell command failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&output.stdout), "probe-shell-ok");
            let logged = fs::read_to_string(&log).unwrap();
            assert!(
                logged.lines().any(|line| line == PROBE_SHELL_PROGRAM),
                "probe shell was not the program handed to sandbox-exec: {logged}"
            );
            let profile = fs::read_to_string(PathBuf::from(&prepared.command.args[1])).unwrap();
            assert!(profile.contains(&format!("production {} profile", agent.as_str())));

            // The probe-only helper mode accepts only the exact configured
            // own binary and one fixed helper mode.
            let helper = fixture.root.join("own-helper");
            write_executable(&helper, "#!/bin/sh\nexit 0\n");
            let launcher = launcher.with_probe_helper_program(&helper);
            let helper_command = CommandSpec {
                program: helper.clone(),
                args: ["__probe-network", "direct"]
                    .iter()
                    .map(OsString::from)
                    .collect(),
                env: BTreeMap::new(),
                cwd: fixture.friend.clone(),
            };
            let prepared_helper =
                BoxLauncher::prepare_probe(&launcher, request.clone(), helper_command).unwrap();
            let helper_profile =
                fs::read_to_string(PathBuf::from(&prepared_helper.command.args[1])).unwrap();
            assert!(
                helper_profile.contains(&helper.display().to_string()),
                "probe helper profile must allow its exact program: {helper_profile}"
            );
            assert!(
                helper_profile.contains("(require-not (literal"),
                "probe helper profile must narrow the app-launcher deny to the exact helper: {helper_profile}"
            );
            assert_eq!(prepared_helper.command.args[2], helper.as_os_str());
            assert_eq!(
                &prepared_helper.command.args[3..],
                &[OsString::from("__probe-network"), OsString::from("direct")]
            );
            assert!(
                !profile.contains(&helper.display().to_string()),
                "the shell probe profile must not allow the helper binary"
            );
            let wrong_helper_args = CommandSpec {
                program: helper.clone(),
                args: ["__probe-network", "dns", "evil.example"]
                    .iter()
                    .map(OsString::from)
                    .collect(),
                env: BTreeMap::new(),
                cwd: fixture.friend.clone(),
            };
            assert!(matches!(
                BoxLauncher::prepare_probe(&launcher, request.clone(), wrong_helper_args)
                    .unwrap_err(),
                BoxError::Invalid(_)
            ));
            let wrong_helper_program = CommandSpec {
                program: fixture.program.clone(),
                args: ["__probe-network", "direct"]
                    .iter()
                    .map(OsString::from)
                    .collect(),
                env: BTreeMap::new(),
                cwd: fixture.friend.clone(),
            };
            assert!(matches!(
                BoxLauncher::prepare_probe(&launcher, request.clone(), wrong_helper_program)
                    .unwrap_err(),
                BoxError::Invalid(_)
            ));

            // The ordinary task path keeps the agent-program restriction.
            for program in [
                PathBuf::from(PROBE_SHELL_PROGRAM),
                helper.clone(),
                fixture.root.join("other"),
            ] {
                let wrong = CommandSpec {
                    program,
                    args: vec![OsString::from("-c"), OsString::from("printf nope")],
                    env: BTreeMap::new(),
                    cwd: fixture.friend.clone(),
                };
                let err = BoxLauncher::prepare(&launcher, request.clone(), wrong).unwrap_err();
                assert!(
                    matches!(err, BoxError::Invalid(ref message) if message.contains("command program must be the boxed agent program")),
                    "unexpected error: {err}"
                );
            }
            // The probe-only path refuses any program other than /bin/sh and
            // any argument shape other than `-c <command>`.
            let wrong_probe_program = CommandSpec {
                program: fixture.program.clone(),
                args: vec![OsString::from("-c"), OsString::from("printf nope")],
                env: BTreeMap::new(),
                cwd: fixture.friend.clone(),
            };
            assert!(matches!(
                BoxLauncher::prepare_probe(&launcher, request.clone(), wrong_probe_program)
                    .unwrap_err(),
                BoxError::Invalid(_)
            ));
            let wrong_probe_args = CommandSpec {
                program: PathBuf::from(PROBE_SHELL_PROGRAM),
                args: vec![OsString::from("script.sh")],
                env: BTreeMap::new(),
                cwd: fixture.friend.clone(),
            };
            assert!(matches!(
                BoxLauncher::prepare_probe(&launcher, request, wrong_probe_args).unwrap_err(),
                BoxError::Invalid(_)
            ));
        }
    }

    #[test]
    fn shared_launcher_prepare_wraps_command_with_request_profile() {
        let fixture = make_fixture(ProfileAgent::ClaudeCode);
        let (launcher, log, _env_log) = fake_launcher(&fixture, ProfileAgent::ClaudeCode, "exit 0");
        let agent = AgentSpec::claude(fixture.program.clone());
        BoxLauncher::check_ready(&launcher, &agent).unwrap();
        let custom_skills = fixture.root.join("data/skills/custom");
        fs::create_dir_all(&custom_skills).unwrap();
        let mut env = BTreeMap::new();
        env.insert(
            OsString::from("HOME"),
            fixture.settings.as_os_str().to_os_string(),
        );
        let command = CommandSpec {
            program: fixture.program.clone(),
            args: vec![OsString::from("-p"), OsString::from("--verbose")],
            env: env.clone(),
            cwd: fixture.friend.clone(),
        };
        let request = BoxRequest {
            agent,
            friend_folder: fixture.friend.clone(),
            settings_home: fixture.settings.clone(),
            sign_in_folder: fixture.signin.clone(),
            gate_port: GatePort::new(19_090).unwrap(),
            limits: BoxLimits::default(),
            skills_folder: Some(custom_skills.clone()),
        };
        let prepared = BoxLauncher::prepare(&launcher, request, command).unwrap();
        assert_eq!(
            prepared.command.program,
            fixture.root.join("fake-sandbox-exec")
        );
        assert_eq!(prepared.command.cwd, fixture.friend);
        assert_eq!(prepared.command.env, env);
        assert_eq!(prepared.command.args[0], OsString::from("-f"));
        let profile_path = PathBuf::from(&prepared.command.args[1]);
        assert_eq!(prepared.command.args[2], fixture.program.as_os_str());
        assert_eq!(
            &prepared.command.args[3..],
            &[OsString::from("-p"), OsString::from("--verbose")]
        );
        let profile = fs::read_to_string(&profile_path).unwrap();
        assert!(profile.contains("(remote ip \"localhost:19090\")"));
        assert!(profile.contains(&format!("(subpath \"{}\")", custom_skills.display())));
        assert!(log.is_file());

        let wrong_agent = AgentSpec::codex(fixture.program.clone());
        assert!(matches!(
            BoxLauncher::check_ready(&launcher, &wrong_agent).unwrap_err(),
            BoxError::Invalid(_)
        ));
        let wrong_program = CommandSpec {
            program: fixture.root.join("other"),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: fixture.friend.clone(),
        };
        let request = BoxRequest {
            agent: AgentSpec::claude(fixture.program.clone()),
            friend_folder: fixture.friend.clone(),
            settings_home: fixture.settings.clone(),
            sign_in_folder: fixture.signin.clone(),
            gate_port: GatePort::new(19_090).unwrap(),
            limits: BoxLimits::default(),
            skills_folder: None,
        };
        assert!(matches!(
            BoxLauncher::prepare(&launcher, request, wrong_program.clone()).unwrap_err(),
            BoxError::Invalid(_)
        ));
        let mut wrong_program = wrong_program;
        wrong_program.program = fixture.program.clone();
        wrong_program.cwd = fixture.root.clone();
        let request = BoxRequest {
            agent: AgentSpec::claude(fixture.program.clone()),
            friend_folder: fixture.friend.clone(),
            settings_home: fixture.settings.clone(),
            sign_in_folder: fixture.signin.clone(),
            gate_port: GatePort::new(19_090).unwrap(),
            limits: BoxLimits::default(),
            skills_folder: None,
        };
        assert!(matches!(
            BoxLauncher::prepare(&launcher, request, wrong_program).unwrap_err(),
            BoxError::Invalid(_)
        ));
    }

    #[test]
    fn shared_launcher_prepare_derives_codex_program_folder_and_terminal_delta() {
        let fixture = make_fixture(ProfileAgent::Codex);
        let program_dir = fixture.real_home.join(".codex").join("bin");
        fs::create_dir_all(&program_dir).unwrap();
        let program = program_dir.join("codex");
        write_executable(&program, "#!/bin/sh\nexit 0\n");
        let mut template = template(&fixture, ProfileAgent::Codex);
        template.sign_in_flow = true;
        let log = fixture.root.join("sandbox.args");
        let env_log = fixture.root.join("sandbox.env");
        let sandbox = fixture.root.join("fake-sandbox-exec");
        write_script(&sandbox, &log, &env_log, "exit 0");
        let launcher = MacBoxLauncher::for_test(template, &sandbox)
            .with_session_root(&fixture.session_root)
            .with_preflight_timeout(Duration::from_secs(2));
        let agent = AgentSpec::codex(program.clone());
        BoxLauncher::check_ready(&launcher, &agent).unwrap();
        let command = CommandSpec {
            program: program.clone(),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: fixture.friend.clone(),
        };
        let request = BoxRequest {
            agent,
            friend_folder: fixture.friend.clone(),
            settings_home: fixture.settings.clone(),
            sign_in_folder: fixture.signin.clone(),
            gate_port: GatePort::new(18_080).unwrap(),
            limits: BoxLimits::default(),
            skills_folder: Some(fixture.skills.clone()),
        };
        let prepared = BoxLauncher::prepare(&launcher, request, command).unwrap();
        let profile_path = PathBuf::from(&prepared.command.args[1]);
        let profile = fs::read_to_string(profile_path).unwrap();
        assert!(profile.contains("production codex profile"));
        assert!(profile.contains("Codex shell-installer program folder only"));
        assert!(profile.contains(&format!("(subpath \"{}\")", program_dir.display())));
        assert!(profile.contains("(allow file-read-metadata (literal \"/etc\"))"));
        assert!(profile.contains("(regex #\"^/dev/ttys[0-9]+$\")"));
        let real_codex = fixture.real_home.join(".codex");
        assert!(profile.contains(&format!("(subpath \"{}\")", real_codex.display())));
    }

    #[tokio::test]
    async fn non_macos_real_launcher_refuses_without_side_effects() {
        if cfg!(target_os = "macos") {
            return;
        }
        let fixture = make_fixture(ProfileAgent::ClaudeCode);
        let launcher = MacBoxLauncher::new(template(&fixture, ProfileAgent::ClaudeCode))
            .with_session_root(&fixture.session_root);
        let err = launcher
            .prepare(
                "claude",
                &fixture.friend,
                &fixture.settings,
                BoxLimits::default(),
            )
            .unwrap_err();
        assert!(matches!(err, BoxError::NoRealBox));
        assert!(!fixture.settings.exists());
        assert!(!fixture.session_root.exists());
    }
    #[test]
    fn symlinked_claude_program_is_resolved_for_profile_and_task_launch() {
        let fixture = make_fixture(ProfileAgent::ClaudeCode);
        let (link, target) = symlink_claude_program(&fixture);
        let mut req_template = template(&fixture, ProfileAgent::ClaudeCode);
        req_template.agent_program.clone_from(&link);
        let log = fixture.root.join("symlink-sandbox.args");
        let env_log = fixture.root.join("symlink-sandbox.env");
        let sandbox = fixture.root.join("fake-sandbox-exec");
        write_script(&sandbox, &log, &env_log, "exit 0");
        let launcher = MacBoxLauncher::for_test(req_template, &sandbox)
            .with_session_root(&fixture.session_root)
            .with_preflight_timeout(Duration::from_secs(2));
        let agent = AgentSpec::claude(link.clone());
        BoxLauncher::check_ready(&launcher, &agent).unwrap();
        let command = CommandSpec {
            program: link.clone(),
            args: vec![OsString::from("--version")],
            env: BTreeMap::new(),
            cwd: fixture.friend.clone(),
        };
        let request = BoxRequest {
            agent,
            friend_folder: fixture.friend.clone(),
            settings_home: fixture.settings.clone(),
            sign_in_folder: fixture.signin.clone(),
            gate_port: GatePort::new(18_081).unwrap(),
            limits: BoxLimits::default(),
            skills_folder: Some(fixture.skills.clone()),
        };
        let prepared = BoxLauncher::prepare(&launcher, request, command).unwrap();
        assert_eq!(prepared.command.args[2], target.as_os_str());
        let profile_path = PathBuf::from(&prepared.command.args[1]);
        let profile = fs::read_to_string(&profile_path).unwrap();
        assert_resolved_claude_profile(&profile, &fixture.real_home, &link, &target);
    }

    #[test]
    fn symlinked_claude_program_is_resolved_for_sign_in_profile_and_script() {
        let fixture = make_fixture(ProfileAgent::ClaudeCode);
        let (link, target) = symlink_claude_program(&fixture);
        let mut req = template(&fixture, ProfileAgent::ClaudeCode);
        req.agent_program.clone_from(&link);
        let (sandbox, log, _env_log, profile_copy) = write_sign_in_script(
            &fixture,
            ProfileAgent::ClaudeCode,
            &fixture.root,
            r#"{"token":"FAKE-TOKEN-symlink-claude"}"#,
            "exit 0",
        );
        let launcher = MacBoxLauncher::for_test(req, &sandbox)
            .with_session_root(&fixture.session_root)
            .with_preflight_timeout(Duration::from_secs(2));
        let marker = fixture.signin.join(".credentials.json");
        let signed = || marker.is_file();
        let request = sign_in_request(&fixture, "claude", &marker, &signed, Duration::from_secs(5));
        let result = launcher.run_sign_in(&request).unwrap();
        assert_eq!(result.exit_code, Some(0));
        assert!(result.signed_in);
        assert!(!result.timed_out);
        assert!(marker.is_file());

        let args: Vec<String> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(args[3], "-f");
        assert_eq!(args[5], target.display().to_string());
        let profile = fs::read_to_string(&profile_copy).unwrap();
        assert_resolved_claude_profile(&profile, &fixture.real_home, &link, &target);
        assert_eq!(fs::read_dir(&fixture.session_root).unwrap().count(), 0);
    }

    #[test]
    fn symlinked_npm_codex_program_allows_package_tree_and_launches_resolved_target() {
        let fixture = make_fixture(ProfileAgent::Codex);
        let (link, target, package) = symlink_npm_codex_program(&fixture);
        let mut req = template(&fixture, ProfileAgent::Codex);
        req.agent_program.clone_from(&link);
        let (sandbox, log, _env_log, profile_copy) = write_sign_in_script(
            &fixture,
            ProfileAgent::Codex,
            &fixture.root,
            r#"{"tokens":{"access_token":"FAKE-TOKEN-symlink-npm-codex"}}"#,
            "exit 0",
        );
        let launcher = MacBoxLauncher::for_test(req, &sandbox)
            .with_session_root(&fixture.session_root)
            .with_preflight_timeout(Duration::from_secs(2));
        let marker = fixture.signin.join("codex").join("auth.json");
        let signed = || marker.is_file();
        let request = sign_in_request(&fixture, "codex", &marker, &signed, Duration::from_secs(5));
        let result = launcher.run_sign_in(&request).unwrap();
        assert_eq!(result.exit_code, Some(0));
        assert!(result.signed_in);
        assert!(!result.timed_out);

        let args: Vec<String> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(args[5], target.display().to_string());
        assert_eq!(&args[args.len() - 2..], &["login", "--device-auth"]);

        let profile = fs::read_to_string(&profile_copy).unwrap();
        let read_allow = {
            let from = profile.find("(allow file-read*").unwrap();
            let rest = &profile[from..];
            &rest[..rest.find("(allow file-read-metadata").unwrap()]
        };
        let exec_allow = {
            let from = profile.find("(allow process-exec").unwrap();
            let rest = &profile[from..];
            &rest[..rest.find("(allow signal").unwrap()]
        };
        let target_literal = format!("(literal \"{}\")", target.display());
        let package_subpath = format!("(subpath \"{}\")", package.display());
        assert!(read_allow.contains(&target_literal));
        assert!(read_allow.contains(&package_subpath));
        assert!(exec_allow.contains(&target_literal));
        assert!(exec_allow.contains(&package_subpath));
        // The deeper npm package tree is covered by the package folder, but
        // the surrounding node_modules and prefix/lib trees are not.
        assert!(profile.contains(&package_subpath));
        assert!(!read_allow.contains(&format!(
            "(subpath \"{}\")",
            package.parent().unwrap().display()
        )));
        assert!(!exec_allow.contains(&format!(
            "(subpath \"{}\")",
            package.parent().unwrap().display()
        )));
        let node_modules = package.parent().unwrap().parent().unwrap();
        assert!(!profile.contains(&format!("(subpath \"{}\")", node_modules.display())));
        assert!(!profile.contains(&format!(
            "(subpath \"{}\")",
            link.parent().unwrap().display()
        )));
        assert!(!profile.contains(&format!("(literal \"{}\")", link.display())));
        assert!(!exec_allow.contains("(subpath \"/usr/local\")"));
        assert!(!exec_allow.contains("(subpath \"/usr/lib\")"));
        // ~/.codex exclusions still hold and no shell-installer folder was
        // inferred from this npm program.
        let read_deny = {
            let from = profile.find("(deny file-read*").unwrap();
            let rest = &profile[from..];
            &rest[..rest.find("(deny file-write*").unwrap()]
        };
        assert!(read_deny.contains(&format!(
            "(subpath \"{}\")",
            fixture.real_home.join(".codex").display()
        )));
        assert!(!profile.contains("Codex shell-installer program folder only"));
        assert_eq!(fs::read_dir(&fixture.session_root).unwrap().count(), 0);
    }

    #[test]
    fn terminal_script_runs_foreground_agent_with_real_stdin_and_marker_success() {
        use std::io::Write as _;
        let fixture = make_fixture(ProfileAgent::ClaudeCode);
        let mut profile = template(&fixture, ProfileAgent::ClaudeCode);
        profile.sign_in_flow = true;
        let sandbox = fixture.root.join("fake-sandbox-exec");
        let stdin_log = fixture.root.join("child.stdin");
        let marker = fixture.signin.join(".credentials.json");
        let sandbox_script = format!(
            "#!/bin/sh\nIFS= read -r line\nprintf '%s\\n' \"$line\" > '{}'\nmkdir -p '{}'\nprintf '{{}}' > '{}'\nexit 0\n",
            stdin_log.display(),
            marker.parent().unwrap().display(),
            marker.display(),
        );
        write_executable(&sandbox, &sandbox_script);
        let prepared = PreparedMacBox {
            id: BoxId::new("sign-in-foreground-test"),
            profile_path: fixture.root.join("session").join("profile.sb"),
            profile_text: String::new(),
            sandbox_exec: sandbox,
        };
        let status = fixture.root.join("signin.status");
        let stop = fixture.root.join("signin.stop");
        let signed = || false;
        let request = SignInBoxRequest {
            agent: "claude",
            friend_folder: &fixture.friend,
            settings_home: &fixture.settings,
            signin_folder: &fixture.signin,
            marker_path: &marker,
            limits: BoxLimits::default(),
            timeout: Duration::from_secs(30),
            signed_in: &signed,
        };
        let script = terminal_script(&profile, &request, &prepared, &status, &stop).unwrap();
        assert!(script.contains("exec \"$@\""));
        assert!(
            !script
                .lines()
                .any(|line| line.contains("\"$program\"") && line.trim_end().ends_with('&')),
            "agent must not be a background job: {script}"
        );
        let script_path = fixture.root.join("signin.command");
        fs::write(&script_path, script).unwrap();
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o700)).unwrap();
        let mut child = Command::new("/bin/sh")
            .arg(&script_path)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"typed-login\n")
            .unwrap();
        let exit = child.wait().unwrap();
        assert!(exit.success());
        assert_eq!(
            fs::read_to_string(&stdin_log).unwrap().trim(),
            "typed-login",
            "foreground agent did not receive the Terminal stdin"
        );
        assert!(marker.is_file());
        assert_eq!(fs::read_to_string(&status).unwrap().trim(), "0");
    }

    #[test]
    fn terminal_script_stop_file_stops_foreground_agent_and_reports_124() {
        let fixture = make_fixture(ProfileAgent::ClaudeCode);
        let mut profile = template(&fixture, ProfileAgent::ClaudeCode);
        profile.sign_in_flow = true;
        let sandbox = fixture.root.join("fake-sandbox-exec");
        write_executable(&sandbox, "#!/bin/sh\nexec /bin/sleep 30\n");
        let prepared = PreparedMacBox {
            id: BoxId::new("sign-in-stop-test"),
            profile_path: fixture.root.join("session").join("profile.sb"),
            profile_text: String::new(),
            sandbox_exec: sandbox,
        };
        let marker = fixture.signin.join(".credentials.json");
        let status = fixture.root.join("signin.status");
        let stop = fixture.root.join("signin.stop");
        let signed = || false;
        let request = SignInBoxRequest {
            agent: "claude",
            friend_folder: &fixture.friend,
            settings_home: &fixture.settings,
            signin_folder: &fixture.signin,
            marker_path: &marker,
            limits: BoxLimits::default(),
            timeout: Duration::from_secs(30),
            signed_in: &signed,
        };
        let script = terminal_script(&profile, &request, &prepared, &status, &stop).unwrap();
        let script_path = fixture.root.join("signin.command");
        fs::write(&script_path, script).unwrap();
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o700)).unwrap();
        let mut child = Command::new("/bin/sh")
            .arg(&script_path)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid_path = status.with_extension("agent.pid");
        let wait_start = Instant::now();
        while !pid_path.is_file() && wait_start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            pid_path.is_file(),
            "foreground agent pidfile was not written"
        );
        fs::write(&stop, "stop\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut reported = None;
        while Instant::now() < deadline {
            if let Ok(text) = fs::read_to_string(&status) {
                let text = text.trim().to_owned();
                if !text.is_empty() {
                    reported = Some(text);
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if reported.is_none() {
            let _ = child.kill();
        }
        let exit = child.wait().unwrap();
        assert_eq!(reported.as_deref(), Some("124"));
        assert!(exit.success());
    }
}
