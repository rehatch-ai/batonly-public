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
//! On macOS the real backend is the system `/usr/bin/sandbox-exec` and
//! [`HAS_REAL_BOX`](crate::boxed::HAS_REAL_BOX) is true. On other platforms
//! the real launcher refuses with [`BoxError::NoRealBox`]. A test fake script
//! can only be built in unit tests and is refused when debug assertions are
//! off. The profile file is kept only for a session whose preflight passed.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;

use super::{
    ProfileAgent, ProfileRequest, reject_inside_sensitive, render_profile, validate_box_path,
};
use crate::boxed::{
    AgentSpec, BoxError, BoxId, BoxLauncher, BoxLimits, BoxRequest, CommandSpec, PreparedBox,
    require_real_box, resolve_box_path,
};

/// The system Seatbelt launcher used by the real backend.
pub const SYSTEM_SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Default preflight timeout for applying the profile to `/usr/bin/true`.
pub const DEFAULT_PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(10);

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
    sandbox_exec: PathBuf,
    preflight_timeout: Duration,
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
            sandbox_exec: PathBuf::from(SYSTEM_SANDBOX_EXEC),
            preflight_timeout: DEFAULT_PREFLIGHT_TIMEOUT,
            #[cfg(test)]
            test_fake: false,
        }
    }

    /// Sets the private folder under which per-launch session folders are
    /// created.
    #[must_use]
    pub fn with_session_root(mut self, session_root: impl Into<PathBuf>) -> Self {
        self.session_root = session_root.into();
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
        self.check_backend()?;

        let mut request = self.template.clone();
        request.friend_folder = friend_folder.to_path_buf();
        request.settings_home = settings_home.to_path_buf();
        self.prepare_request(&request)
    }

    #[allow(clippy::too_many_lines)]
    fn prepare_request(&self, request: &ProfileRequest) -> Result<PreparedMacBox, BoxError> {
        let mut request = request.clone();
        validate_request_paths(&request, Some(&self.session_root))?;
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
        let program = resolve_launcher_leaf(&request.agent_program, "agent program")?;
        if request.agent == ProfileAgent::Codex {
            let codex_root = request.real_home.join(".codex");
            if program.starts_with(&codex_root) {
                let parent = program.parent().ok_or_else(|| {
                    BoxError::Invalid("codex program path has no parent folder".into())
                })?;
                if parent == codex_root {
                    return Err(BoxError::Invalid(
                        "codex program must be inside a program folder under ~/.codex, not ~/.codex itself"
                            .into(),
                    ));
                }
                request.codex_program_dir = Some(parent.to_path_buf());
            }
        }
        request.agent_program = program;
        let allowed_codex_dir = if request.agent == ProfileAgent::Codex {
            request.codex_program_dir.as_deref()
        } else {
            None
        };
        let session_root = resolve_launcher_dir(&self.session_root, "session folder")?;

        // Validate the complete request before creating any folder.
        render_profile(&request)?;
        validate_agent_program(
            &request.real_home,
            &request.agent_program,
            allowed_codex_dir,
        )?;
        self.validate_session_root(&request, &session_root)?;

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
        request.settings_home = settings.clone();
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
        Ok(PreparedMacBox {
            id,
            profile_path,
            profile_text,
            sandbox_exec: self.sandbox_exec.clone(),
        })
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
        &self,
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
        if command.program != request.agent.program {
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
        let prepared = self.prepare_request(&profile)?;
        let wrapped = CommandSpec {
            program: prepared.sandbox_exec.clone(),
            args: prepared.command_args(&command.program, &command.args),
            env: command.env,
            cwd: command.cwd,
        };
        Ok(PreparedBox { command: wrapped })
    }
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

fn validate_agent_program(
    real_home: &Path,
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
    if let Some(dir) = allowed_codex_dir {
        let canonical_dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        if canonical.starts_with(&canonical_dir) {
            return Ok(());
        }
    }
    reject_inside_sensitive(real_home, &canonical, "agent program")?;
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
        let root = dir.path().to_path_buf();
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
            codex_program_dir: None,
            sign_in_flow: false,
        }
    }

    fn write_executable(path: &Path, body: &str) {
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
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
}
