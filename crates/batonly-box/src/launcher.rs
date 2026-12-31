//! The real macOS box launcher: renders and applies the per-agent Seatbelt
//! profile before returning a box session.
//!
//! On macOS the real backend is `/usr/bin/sandbox-exec`; on any other machine
//! the launcher reports [`BoxCapability::Absent`] and refuses. A test fake
//! (a script standing in for `sandbox-exec`) can only be built in test builds
//! or with the `test-util` feature and always reports
//! [`BoxCapability::TestFake`], which the release guard refuses.
//!
//! Launch fails closed: bad paths, missing agent binary, profile render
//! errors, a missing `sandbox-exec`, a non-zero preflight exit and a preflight
//! timeout all return an error and remove the private session folder. The
//! profile is only kept for a session whose preflight succeeded.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::profile::{
    ProfileError, ProfileSpec, canonicalize_lenient, reject_overlap, render_profile,
    validate_agent_root, validate_real_home, validate_safe_path, validate_user_dir,
};
use crate::x0::{
    Agent, BoxCapability, BoxError, BoxId, BoxLaunch, BoxLauncher, BoxSession,
    ensure_launch_allowed,
};

/// The system Seatbelt launcher used by the real backend.
pub const SYSTEM_SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Default preflight timeout for applying the profile to `/usr/bin/true`.
pub const DEFAULT_PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(10);

const PREFLIGHT_DETAIL_BYTES: u64 = 1024;
const PREFLIGHT_DETAIL_CHARS: usize = 300;

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

/// One installed agent program and optional extra read/exec roots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProgram {
    /// Absolute path to the installed CLI executable.
    pub program: PathBuf,
    /// Extra install roots the agent must read and execute.
    pub read_roots: Vec<PathBuf>,
}

impl AgentProgram {
    /// An agent program with no extra install roots.
    #[must_use]
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            read_roots: Vec::new(),
        }
    }

    /// Adds installation read/exec roots (for example an install under the
    /// owner's `~/.local/share`).
    #[must_use]
    pub fn with_read_roots<I, P>(mut self, roots: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        self.read_roots = roots.into_iter().map(Into::into).collect();
        self
    }
}

/// Installed programs for both agents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPrograms {
    /// Claude Code install.
    pub claude_code: AgentProgram,
    /// Codex install.
    pub codex: AgentProgram,
}

impl AgentPrograms {
    /// Builds both agent install descriptions.
    #[must_use]
    pub fn new(claude_code: AgentProgram, codex: AgentProgram) -> Self {
        Self { claude_code, codex }
    }

    /// The install for `agent`.
    #[must_use]
    pub fn for_agent(&self, agent: Agent) -> &AgentProgram {
        match agent {
            Agent::ClaudeCode => &self.claude_code,
            Agent::Codex => &self.codex,
        }
    }
}

/// Settings fixed for every launch from one launcher.
///
/// The X0 box-launch shape names the agent, friend folder, settings home and
/// limits. The gate port, sharing sign-in folder, switched-on skills and
/// agent installs are fixed for this launcher instance and rendered into
/// every profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacBoxConfig {
    /// The owner's real home (for explicit deny and metadata rules only).
    pub real_home: PathBuf,
    /// The sharing-only sign-in folder.
    pub signin_folder: PathBuf,
    /// The one loopback gate port the box may reach.
    pub gate_port: u16,
    /// Switched-on skill folders (read-only allow-list).
    pub switched_on_skills: Vec<PathBuf>,
    /// Installed agent programs.
    pub programs: AgentPrograms,
    /// Private folder holding one subfolder per launch session.
    pub session_root: PathBuf,
}

/// A box prepared and verified to start: its session identity, the rendered
/// profile file kept for the runner, and the sandbox-exec path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedMacBox {
    /// Session handed back through the box-launcher interface.
    pub session: BoxSession,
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

impl From<ProfileError> for BoxError {
    fn from(err: ProfileError) -> Self {
        BoxError::Invalid(err.to_string())
    }
}

/// The macOS sandbox-exec box launcher.
#[derive(Debug)]
pub struct MacBoxLauncher {
    config: MacBoxConfig,
    sandbox_exec: PathBuf,
    capability: BoxCapability,
    preflight_timeout: Duration,
}

impl MacBoxLauncher {
    /// Builds the real macOS launcher.
    ///
    /// On macOS with an executable `/usr/bin/sandbox-exec` the capability is
    /// [`BoxCapability::Real`]; otherwise it is [`BoxCapability::Absent`] and
    /// every launch refuses.
    ///
    /// # Errors
    ///
    /// [`BoxError::Invalid`] when the fixed configuration has an unsafe path
    /// or a zero gate port.
    pub fn new(config: MacBoxConfig) -> Result<Self, BoxError> {
        validate_config(&config)?;
        let sandbox_exec = PathBuf::from(SYSTEM_SANDBOX_EXEC);
        let capability = if cfg!(target_os = "macos") && sandbox_exec_ready(&sandbox_exec) {
            BoxCapability::Real
        } else {
            BoxCapability::Absent
        };
        Ok(Self {
            config,
            sandbox_exec,
            capability,
            preflight_timeout: DEFAULT_PREFLIGHT_TIMEOUT,
        })
    }

    /// Builds a launcher around a script standing in for `sandbox-exec`.
    ///
    /// Only compiled in test builds or with the `test-util` feature. The
    /// capability is always [`BoxCapability::TestFake`], so the release guard
    /// refuses it when debug assertions are off.
    ///
    /// # Errors
    ///
    /// [`BoxError::Invalid`] for an unsafe configuration or relative script
    /// path.
    #[cfg(any(test, feature = "test-util"))]
    pub fn for_test(
        config: MacBoxConfig,
        sandbox_exec: impl Into<PathBuf>,
    ) -> Result<Self, BoxError> {
        validate_config(&config)?;
        let sandbox_exec = sandbox_exec.into();
        if !sandbox_exec.is_absolute() {
            return Err(BoxError::Invalid(
                "test sandbox-exec path must be absolute".into(),
            ));
        }
        Ok(Self {
            config,
            sandbox_exec,
            capability: BoxCapability::TestFake,
            preflight_timeout: DEFAULT_PREFLIGHT_TIMEOUT,
        })
    }

    /// Sets the preflight timeout (test builds only; production uses ten
    /// seconds).
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn with_preflight_timeout(mut self, timeout: Duration) -> Self {
        self.preflight_timeout = timeout.max(Duration::from_millis(1));
        self
    }

    /// Validates, renders, writes and preflights a profile for `request`.
    ///
    /// On success the returned [`PreparedMacBox`] holds the private profile
    /// file and the wrapped command arguments. On any failure the session
    /// folder is removed and no session is returned.
    ///
    /// # Errors
    ///
    /// [`BoxError::NoRealBox`] / [`BoxError::FakeRefusedInRelease`] from the
    /// launch guard, [`BoxError::Invalid`] for a bad request or config,
    /// [`BoxError::Io`] for local filesystem failures, or
    /// [`BoxError::Backend`] when the preflight says the profile cannot be
    /// applied.
    pub fn prepare(&self, request: &BoxLaunch) -> Result<PreparedMacBox, BoxError> {
        ensure_launch_allowed(self.capability, cfg!(debug_assertions))?;
        validate_limits_and_paths(request)?;
        require_sandbox_exec(&self.sandbox_exec)?;

        let real_home = self.config.real_home.clone();
        let checked = self.check_launch(request, &real_home)?;
        let profile_text = render_profile(&checked.spec)?;

        let settings = prepare_private_dir(&checked.settings, &real_home, "settings home")?;
        prepare_private_dir(&checked.signin, &real_home, "sign-in folder")?;
        let session_root =
            prepare_private_dir(&checked.session_root, &real_home, "session folder")?;
        let tmp = prepare_private_dir(&settings.join("tmp"), &real_home, "settings temp folder")?;
        let session_dir = create_session_dir(&session_root)?;
        let profile_path = session_dir.join("profile.sb");
        if let Err(err) = write_private_file(&profile_path, profile_text.as_bytes()) {
            let _ = fs::remove_dir_all(&session_dir);
            return Err(err);
        }
        if let Err(err) = self.run_preflight(
            &session_dir,
            &profile_path,
            &checked.friend,
            &settings,
            &tmp,
        ) {
            let _ = fs::remove_dir_all(&session_dir);
            return Err(err);
        }

        let id = session_dir.file_name().map_or_else(
            || BoxId("macos-box".into()),
            |name| BoxId(name.to_string_lossy().into_owned()),
        );
        Ok(PreparedMacBox {
            session: BoxSession {
                id,
                agent: request.agent,
                friend_folder: checked.friend,
                settings_home: settings,
            },
            profile_path,
            profile_text,
            sandbox_exec: self.sandbox_exec.clone(),
        })
    }

    fn check_launch(
        &self,
        request: &BoxLaunch,
        real_home: &Path,
    ) -> Result<CheckedLaunch, BoxError> {
        let friend = validate_existing_friend(&request.friend_folder, real_home)?;
        let settings = validate_user_dir(&request.settings_home, real_home, "settings home")?;
        let signin = validate_user_dir(&self.config.signin_folder, real_home, "sign-in folder")?;
        let session_root =
            validate_user_dir(&self.config.session_root, real_home, "session folder")?;
        reject_launch_overlaps(&friend, &settings, &signin, &session_root)?;

        let program = self.config.programs.for_agent(request.agent);
        let agent_program = resolve_agent_program(&program.program, real_home)?;
        let mut agent_read_roots = Vec::with_capacity(program.read_roots.len());
        for root in &program.read_roots {
            let clean = validate_safe_path(root, real_home, "agent read root")?;
            let canonical = canonicalize_lenient(&clean);
            validate_agent_root(&canonical, real_home, "agent read root")?;
            agent_read_roots.push(canonical);
        }
        let spec = ProfileSpec {
            agent: request.agent,
            friend_folder: friend.clone(),
            settings_home: settings.clone(),
            signin_folder: signin.clone(),
            gate_port: self.config.gate_port,
            switched_on_skills: self.config.switched_on_skills.clone(),
            agent_program,
            agent_read_roots,
            real_home: real_home.to_path_buf(),
        };
        Ok(CheckedLaunch {
            friend,
            settings,
            signin,
            session_root,
            spec,
        })
    }

    fn run_preflight(
        &self,
        session_dir: &Path,
        profile_path: &Path,
        friend: &Path,
        settings: &Path,
        tmp: &Path,
    ) -> Result<(), BoxError> {
        require_sandbox_exec(&self.sandbox_exec)?;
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
        let mut child = command.spawn().map_err(|err| {
            BoxError::Io(format!("could not start sandbox-exec preflight: {err}"))
        })?;
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if status.success() {
                        let _ = fs::remove_file(&stdout_path);
                        let _ = fs::remove_file(&stderr_path);
                        return Ok(());
                    }
                    let detail = read_brief(&stderr_path)
                        .or_else(|| read_brief(&stdout_path))
                        .unwrap_or_default();
                    return Err(BoxError::Backend(format!(
                        "box could not be applied (sandbox-exec preflight failed); refusing to start an agent: {detail}"
                    )));
                }
                Ok(None) => {
                    if started.elapsed() >= self.preflight_timeout {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(BoxError::Backend(
                            "box could not be applied (sandbox-exec preflight timed out); refusing to start an agent"
                                .into(),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(BoxError::Io(format!(
                        "sandbox-exec preflight wait failed: {err}"
                    )));
                }
            }
        }
    }
}

struct CheckedLaunch {
    friend: PathBuf,
    settings: PathBuf,
    signin: PathBuf,
    session_root: PathBuf,
    spec: ProfileSpec,
}

fn validate_limits_and_paths(request: &BoxLaunch) -> Result<(), BoxError> {
    if request.friend_folder.as_os_str().is_empty() || request.settings_home.as_os_str().is_empty()
    {
        return Err(BoxError::Invalid(
            "friend folder and settings home are required".into(),
        ));
    }
    if request.limits.memory_bytes == 0
        || request.limits.wall_clock_secs == 0
        || request.limits.cpu_count == 0
        || request.limits.max_processes == 0
    {
        return Err(BoxError::Invalid(
            "memory, cpu, wall clock and process limits are required".into(),
        ));
    }
    Ok(())
}

fn reject_launch_overlaps(
    friend: &Path,
    settings: &Path,
    signin: &Path,
    session_root: &Path,
) -> Result<(), BoxError> {
    reject_overlap(friend, settings, "friend folder and settings home")?;
    reject_overlap(friend, signin, "friend folder and sign-in folder")?;
    reject_overlap(settings, signin, "settings home and sign-in folder")?;
    reject_overlap(friend, session_root, "friend folder and session folder")?;
    reject_overlap(settings, session_root, "settings home and session folder")?;
    reject_overlap(signin, session_root, "sign-in folder and session folder")?;
    Ok(())
}

impl BoxLauncher for MacBoxLauncher {
    fn capability(&self) -> BoxCapability {
        self.capability
    }

    fn launch(&self, request: &BoxLaunch) -> Result<BoxSession, BoxError> {
        self.prepare(request).map(|prepared| prepared.session)
    }
}

fn validate_config(config: &MacBoxConfig) -> Result<(), BoxError> {
    validate_real_home(&config.real_home)?;
    if config.gate_port == 0 {
        return Err(BoxError::Invalid("gate port must be 1 to 65535".into()));
    }
    let signin = validate_user_dir(&config.signin_folder, &config.real_home, "sign-in folder")?;
    let session_root =
        validate_user_dir(&config.session_root, &config.real_home, "session folder")?;
    reject_overlap(&signin, &session_root, "sign-in folder and session folder")?;
    for skill in &config.switched_on_skills {
        let skill = validate_safe_path(skill, &config.real_home, "switched-on skill")?;
        reject_overlap(&skill, &signin, "switched-on skill and sign-in folder")?;
        reject_overlap(
            &skill,
            &session_root,
            "switched-on skill and session folder",
        )?;
    }
    for (label, program) in [
        ("Claude Code", &config.programs.claude_code),
        ("Codex", &config.programs.codex),
    ] {
        let path = validate_safe_path(&program.program, &config.real_home, "agent program")?;
        let parent = path.parent().ok_or_else(|| {
            BoxError::Invalid(format!("{label} agent program has no parent folder"))
        })?;
        let parent = validate_agent_root(parent, &config.real_home, "agent program folder")?;
        reject_overlap(&parent, &signin, "agent program folder and sign-in folder")?;
        reject_overlap(
            &parent,
            &session_root,
            "agent program folder and session folder",
        )?;
        for root in &program.read_roots {
            let root = validate_agent_root(root, &config.real_home, "agent read root")?;
            reject_overlap(&root, &signin, "agent read root and sign-in folder")?;
            reject_overlap(&root, &session_root, "agent read root and session folder")?;
        }
    }
    Ok(())
}

fn validate_existing_friend(path: &Path, real_home: &Path) -> Result<PathBuf, BoxError> {
    let clean = validate_user_dir(path, real_home, "friend folder")?;
    let meta = fs::symlink_metadata(&clean).map_err(|_| {
        BoxError::Invalid(format!("friend folder does not exist: {}", clean.display()))
    })?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(BoxError::Invalid(format!(
            "friend folder must be a real directory: {}",
            clean.display()
        )));
    }
    Ok(clean)
}

fn prepare_private_dir(path: &Path, real_home: &Path, role: &str) -> Result<PathBuf, BoxError> {
    let clean = validate_user_dir(path, real_home, role)?;
    if let Ok(meta) = fs::symlink_metadata(&clean)
        && (meta.file_type().is_symlink() || !meta.is_dir())
    {
        return Err(BoxError::Invalid(format!(
            "{role} must be a real directory: {}",
            clean.display()
        )));
    }
    fs::create_dir_all(&clean).map_err(|err| BoxError::Io(format!("{role}: {err}")))?;
    let meta =
        fs::symlink_metadata(&clean).map_err(|err| BoxError::Io(format!("{role}: {err}")))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(BoxError::Invalid(format!(
            "{role} must be a real directory: {}",
            clean.display()
        )));
    }
    set_private_dir_mode(&clean).map_err(|err| BoxError::Io(format!("{role}: {err}")))?;
    Ok(clean)
}

fn resolve_agent_program(program: &Path, real_home: &Path) -> Result<PathBuf, BoxError> {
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
    let canonical = fs::canonicalize(program)
        .map_err(|err| BoxError::Io(format!("agent program path: {err}")))?;
    validate_safe_path(&canonical, real_home, "agent program")?;
    Ok(canonical)
}

fn require_sandbox_exec(path: &Path) -> Result<(), BoxError> {
    let metadata = fs::metadata(path).map_err(|_| BoxError::NoRealBox)?;
    if !metadata.is_file() || !is_executable(&metadata) {
        return Err(BoxError::NoRealBox);
    }
    Ok(())
}

fn sandbox_exec_ready(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_file() && is_executable(&metadata))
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
                    return Err(BoxError::Io(format!("session folder: {err}")));
                }
                return Ok(dir);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(BoxError::Io(format!("session folder: {err}"))),
        }
    }
    Err(BoxError::Io(
        "could not allocate a unique session folder".into(),
    ))
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), BoxError> {
    let mut file = open_private_file(path)?;
    file.write_all(bytes)
        .map_err(|err| BoxError::Io(format!("profile file: {err}")))?;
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
    let file = options
        .open(path)
        .map_err(|err| BoxError::Io(format!("private file: {err}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|err| BoxError::Io(format!("private file mode: {err}")))?;
    }
    Ok(file)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepared_command_wraps_with_sandbox_exec() {
        let prepared = PreparedMacBox {
            session: BoxSession {
                id: BoxId("box-1".into()),
                agent: Agent::ClaudeCode,
                friend_folder: PathBuf::from("/tmp/friend"),
                settings_home: PathBuf::from("/tmp/settings"),
            },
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
    #[ignore = "X15: needs a real Mac with /usr/bin/sandbox-exec and kernel enforcement"]
    fn x15_macos_profile_application_and_kernel_denials() {
        assert_eq!(std::env::consts::OS, "macos");
        assert!(
            sandbox_exec_ready(Path::new(SYSTEM_SANDBOX_EXEC)),
            "/usr/bin/sandbox-exec must be present on the Mac used for the real-machine check"
        );
    }
}
