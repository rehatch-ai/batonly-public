//! The connector as a per-user background service, so it survives logout and
//! reboot without a terminal (#13). `batonly connector service
//! install|uninstall|status|start|stop|restart|log` is one caller; the code
//! is here so the desktop app can be another (#387 D3, D4: [`state`] and
//! [`log_tail`]; D5: [`stop`]). Every failure is a [`ServiceError`]: a
//! stable code and params (errors.md, "Service codes"), and the English the
//! CLI prints.
//!
//! - **macOS:** a launchd `LaunchAgent`, `~/Library/LaunchAgents/ai.batonly.connector.plist`,
//!   loaded into the user's GUI domain (`gui/<uid>`). Never a system daemon,
//!   never root.
//! - **Linux:** a systemd user unit, `$XDG_CONFIG_HOME/systemd/user/batonly-connector.service`
//!   (default `~/.config/systemd/user`), run by `systemctl --user`.
//! - **Windows and others:** not supported yet; `batonly connector run` in a
//!   terminal. A scheduled task cannot ask the connector to stop gracefully
//!   (Task Scheduler ends it without a console event), so running tasks and
//!   the shared agent would not be wound down; a proper Windows service is
//!   for later.
//!
//! The unit runs `<the batonly given> connector run --data-dir <dir>`. Stopping
//! it sends `SIGTERM`, which the connector handles like Ctrl-C (it stops the
//! runtime, a managed Hermes gateway included, within 40 s); the units give
//! it 60 s before `SIGKILL`. It is restarted only after a failed exit (a
//! clean exit only happens when it was asked to stop). Output goes to
//! `<data dir>/connector/logs/connector.log`, which the connector rotates
//! itself (5 MiB, 3 kept; `batonly_core::log`).
//!
//! Every unit carries a marker line naming the data directory. `install`
//! writes only a missing unit or one with the marker for the same data
//! directory (unchanged: nothing to do), and `uninstall` removes only a unit
//! with the marker. Nothing here runs `launchctl` or `systemctl` except the
//! commands themselves ([`Runner`]); the tests use a recording fake.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::daemon;

/// The launchd label.
pub const LAUNCHD_LABEL: &str = "ai.batonly.connector";
/// The systemd user unit's name.
pub const SYSTEMD_UNIT: &str = "batonly-connector.service";
/// Marks a unit this command wrote; followed by ` data-dir-hex=<hex>`.
const MARKER: &str = "batonly-connector-service v1";
/// Seconds the service manager waits after `SIGTERM` before `SIGKILL`. The
/// connector stops a managed Hermes gateway within 40 s.
const STOP_TIMEOUT_S: u32 = 60;
/// Seconds between restarts after a failed exit.
const RESTART_DELAY_S: u32 = 30;
/// `PATH` for the service when the installing shell has none.
const FALLBACK_PATH: &str = "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";
/// Variables copied into the unit from the installing shell when set: they
/// choose which OpenClaw the connector fronts, as in a terminal run.
const COPIED_VARS: &[&str] = &["OPENCLAW_CONFIG_PATH", "OPENCLAW_STATE_DIR", "HERMES_HOME"];
/// Variables the service manages itself; `--env` may not name them. The
/// data directory is passed with `--data-dir` (never through
/// `BATONLY_DATA_DIR`, which can also name the box data folder).
const SET_VARS: &[&str] = &["BATONLY_DATA_DIR", "PATH"];
/// How long to wait for a booted-out job to go before loading it again:
/// past `ExitTimeOut`.
const BOOTOUT_WAIT_S: u32 = STOP_TIMEOUT_S + 5;

/// The stable codes of a service failure (errors.md, "Service codes").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ServiceErrorCode {
    /// No service manager on this operating system.
    UnsupportedOs,
    /// The unit file was not written by batonly.
    UnitForeign,
    /// The unit serves another data directory.
    UnitOtherDataDir,
    /// A path a unit file cannot hold.
    BadPath,
    /// An environment variable that is missing or may not be used.
    BadEnv,
    /// A service-manager command (or `id`) did not do its job.
    ManagerFailed,
    /// There is no `connector.toml` yet.
    NotSetUp,
    /// `connector.toml` does not load.
    ConfigInvalid,
    /// The configured runtime is one the service must not run.
    RuntimeRefused,
    /// Asked to load the service as root.
    RootRefused,
    /// A file or folder could not be read, written or removed.
    Io,
    /// There is no unit to start, stop or restart.
    NotInstalled,
    /// The unit carries the marker but is not what `install` writes.
    UnitChanged,
    /// The unit file (or a drop-in for it) is not safe to load.
    UnitUnsafe,
    /// Another process holds the service lock for this data directory.
    Busy,
}

use ServiceErrorCode as Code;

impl ServiceErrorCode {
    /// Every code.
    pub const ALL: [Self; 15] = [
        Self::UnsupportedOs,
        Self::UnitForeign,
        Self::UnitOtherDataDir,
        Self::BadPath,
        Self::BadEnv,
        Self::ManagerFailed,
        Self::NotSetUp,
        Self::ConfigInvalid,
        Self::RuntimeRefused,
        Self::RootRefused,
        Self::Io,
        Self::NotInstalled,
        Self::UnitChanged,
        Self::UnitUnsafe,
        Self::Busy,
    ];

    /// The code as sent to a tool.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedOs => "service_unsupported_os",
            Self::UnitForeign => "service_unit_foreign",
            Self::UnitOtherDataDir => "service_unit_other_data_dir",
            Self::BadPath => "service_bad_path",
            Self::BadEnv => "service_bad_env",
            Self::ManagerFailed => "service_manager_failed",
            Self::NotSetUp => "service_not_set_up",
            Self::ConfigInvalid => "service_config_invalid",
            Self::RuntimeRefused => "service_runtime_refused",
            Self::RootRefused => "service_root_refused",
            Self::Io => "service_io",
            Self::NotInstalled => "service_not_installed",
            Self::UnitChanged => "service_unit_changed",
            Self::UnitUnsafe => "service_unit_unsafe",
            Self::Busy => "service_busy",
        }
    }
}

/// Why a service operation failed: a code and params for a tool, and the
/// English ([`std::fmt::Display`]) for a person.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ServiceError {
    /// What a tool branches on.
    pub code: ServiceErrorCode,
    /// Data for the tool, an object; never a variable's value.
    pub params: Value,
    message: String,
}

impl ServiceError {
    fn new(code: ServiceErrorCode, params: Value, message: impl Into<String>) -> Self {
        Self {
            code,
            params,
            message: message.into(),
        }
    }

    fn bad_path(path: &Path, problem: &str) -> Self {
        Self::new(
            Code::BadPath,
            json!({"path": path.to_string_lossy()}),
            format!("{} {problem}", path.display()),
        )
    }

    fn bad_env(name: &str, problem: &str, message: String) -> Self {
        Self::new(
            Code::BadEnv,
            json!({"name": name, "problem": problem}),
            message,
        )
    }

    fn manager(tool: &str, status: &str, message: String) -> Self {
        Self::new(
            Code::ManagerFailed,
            json!({"tool": tool, "status": status}),
            message,
        )
    }

    fn io(path: &Path, e: &std::io::Error) -> Self {
        Self::new(
            Code::Io,
            json!({"path": path.to_string_lossy()}),
            format!("{}: {e}", path.display()),
        )
    }
}

/// A unit file's text without characters that draw nothing or reorder it
/// (joiners and presentation selectors are kept). Must match the CLI's
/// `commands::clean`.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|&c| {
            matches!(c, '\u{200C}' | '\u{200D}' | '\u{FE00}'..='\u{FE0F}')
                || !batonly_core::text::is_hidden(c)
        })
        .collect()
}

/// The service manager on this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// macOS.
    Launchd,
    /// Linux.
    Systemd,
    /// Windows: a per-user sign-in task ([`windows`]).
    Windows,
}

impl Platform {
    /// This computer's, or why there is none.
    ///
    /// # Errors
    ///
    /// Not macOS, Linux or Windows.
    pub fn current() -> Result<Self, ServiceError> {
        if cfg!(target_os = "macos") {
            Ok(Self::Launchd)
        } else if cfg!(target_os = "linux") {
            Ok(Self::Systemd)
        } else if cfg!(windows) {
            Ok(Self::Windows)
        } else {
            Err(ServiceError::new(
                Code::UnsupportedOs,
                json!({"os": std::env::consts::OS}),
                format!(
                    "running the connector as a service is not supported on {} yet; keep `batonly connector run` open in a terminal",
                    std::env::consts::OS
                ),
            ))
        }
    }
}

/// Where the unit file goes, from the user's home (and `$XDG_CONFIG_HOME`
/// on Linux). On Windows, where Task Scheduler holds the task, the record
/// of its data folder.
#[must_use]
pub fn unit_path(platform: Platform, home: &Path, xdg_config_home: Option<&Path>) -> PathBuf {
    match platform {
        Platform::Launchd => home
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{LAUNCHD_LABEL}.plist")),
        Platform::Systemd => xdg_config_home
            .filter(|p| p.is_absolute())
            .map_or_else(|| home.join(".config"), Path::to_path_buf)
            .join("systemd")
            .join("user")
            .join(SYSTEMD_UNIT),
        Platform::Windows => home
            .join("AppData")
            .join("Local")
            .join("BatonlyConnector")
            .join("sign-in-task.txt"),
    }
}

/// The connector's log file.
#[must_use]
pub fn log_path(data_dir: &Path) -> PathBuf {
    daemon::connector_dir(data_dir)
        .join("logs")
        .join("connector.log")
}

/// What the unit runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceSpec {
    /// The `batonly` executable, absolute.
    pub exe: PathBuf,
    /// The data directory, absolute.
    pub data_dir: PathBuf,
    /// Environment, sorted by name; `PATH` and copied variables included.
    /// `BATONLY_DATA_DIR` is never written: the data directory is passed by
    /// `--data-dir`, so an installed unit cannot collide with the box root.
    pub env: Vec<(String, String)>,
}

impl ServiceSpec {
    /// Check and complete: absolute paths, no control characters, and the
    /// environment without `BATONLY_DATA_DIR` (the data directory is passed
    /// with `--data-dir`).
    ///
    /// # Errors
    ///
    /// A path or value that a unit file cannot hold safely.
    pub fn new(
        exe: PathBuf,
        data_dir: PathBuf,
        mut env: Vec<(String, String)>,
    ) -> Result<Self, ServiceError> {
        for p in [&exe, &data_dir] {
            if !p.is_absolute() {
                return Err(ServiceError::bad_path(p, "is not an absolute path"));
            }
            text_of(p)?;
        }
        env.retain(|(k, _)| k != "BATONLY_DATA_DIR");
        for (k, v) in &env {
            check_env_name(k)?;
            if has_control(v) {
                return Err(ServiceError::bad_env(
                    k,
                    "control_character",
                    format!("${k} holds a control character or line break"),
                ));
            }
        }
        env.sort();
        env.dedup_by(|a, b| a.0 == b.0);
        Ok(Self { exe, data_dir, env })
    }

    /// `<exe> connector run --data-dir <dir>`.
    fn args(&self) -> Vec<String> {
        vec![
            self.exe.to_string_lossy().into_owned(),
            "connector".to_owned(),
            "run".to_owned(),
            "--data-dir".to_owned(),
            self.data_dir.to_string_lossy().into_owned(),
        ]
    }

    fn marker(&self) -> String {
        format!(
            "{MARKER} data-dir-hex={}",
            hex(self.data_dir.to_string_lossy().as_bytes())
        )
    }

    /// The unit file's text.
    #[must_use]
    pub fn render(&self, platform: Platform) -> String {
        match platform {
            Platform::Launchd => self.launchd_plist(),
            Platform::Systemd => self.systemd_unit(),
            Platform::Windows => format!("{}\n", self.marker()),
        }
    }

    /// The `LaunchAgent`: started at login (`RunAtLoad`), restarted after a
    /// failed exit (`KeepAlive` `SuccessfulExit = false`), stopped with
    /// `SIGTERM` and `ExitTimeOut` seconds of grace.
    #[must_use]
    pub fn launchd_plist(&self) -> String {
        let log = xml(&log_path(&self.data_dir).to_string_lossy());
        let wd = xml(&daemon::connector_dir(&self.data_dir).to_string_lossy());
        let mut s = String::new();
        s.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        s.push_str("<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n");
        let _ = writeln!(s, "<!-- {} -->", self.marker());
        s.push_str("<!-- Written by `batonly connector service install`; remove it with `batonly connector service uninstall`. -->\n");
        s.push_str("<plist version=\"1.0\">\n<dict>\n");
        let _ = writeln!(s, "  <key>Label</key>\n  <string>{LAUNCHD_LABEL}</string>");
        s.push_str("  <key>ProgramArguments</key>\n  <array>\n");
        for a in self.args() {
            let _ = writeln!(s, "    <string>{}</string>", xml(&a));
        }
        s.push_str("  </array>\n  <key>EnvironmentVariables</key>\n  <dict>\n");
        for (k, v) in &self.env {
            let _ = writeln!(
                s,
                "    <key>{}</key>\n    <string>{}</string>",
                xml(k),
                xml(v)
            );
        }
        s.push_str("  </dict>\n");
        let _ = writeln!(s, "  <key>WorkingDirectory</key>\n  <string>{wd}</string>");
        s.push_str("  <key>RunAtLoad</key>\n  <true/>\n");
        s.push_str("  <key>KeepAlive</key>\n  <dict>\n    <key>SuccessfulExit</key>\n    <false/>\n  </dict>\n");
        let _ = writeln!(
            s,
            "  <key>ThrottleInterval</key>\n  <integer>{RESTART_DELAY_S}</integer>"
        );
        let _ = writeln!(
            s,
            "  <key>ExitTimeOut</key>\n  <integer>{STOP_TIMEOUT_S}</integer>"
        );
        // 0o077: the connector's files are owner-only anyway.
        s.push_str("  <key>Umask</key>\n  <integer>63</integer>\n");
        let _ = writeln!(s, "  <key>StandardOutPath</key>\n  <string>{log}</string>");
        let _ = writeln!(
            s,
            "  <key>StandardErrorPath</key>\n  <string>{log}</string>"
        );
        s.push_str("</dict>\n</plist>\n");
        s
    }

    /// The systemd user unit: enabled for `default.target` (the user's
    /// manager starts it at login, or at boot with lingering), restarted
    /// after a failed exit, `SIGTERM` to the connector only (`KillMode=mixed`:
    /// it stops its own runtime) and `TimeoutStopSec` of grace.
    #[must_use]
    pub fn systemd_unit(&self) -> String {
        let log = sd_value(&log_path(&self.data_dir).to_string_lossy());
        let wd = sd_value(&daemon::connector_dir(&self.data_dir).to_string_lossy());
        let exec: Vec<String> = self.args().iter().map(|a| sd_exec_arg(a)).collect();
        let mut s = String::new();
        let _ = writeln!(s, "# {}", self.marker());
        s.push_str("# Written by `batonly connector service install`; remove it with `batonly connector service uninstall`.\n");
        s.push_str("[Unit]\nDescription=Batonly connector (serves your shared agents to paired devices)\n\n");
        s.push_str("[Service]\nType=simple\n");
        let _ = writeln!(s, "ExecStart={}", exec.join(" "));
        for (k, v) in &self.env {
            let _ = writeln!(s, "Environment={}", sd_quote(&format!("{k}={v}"), false));
        }
        let _ = writeln!(s, "WorkingDirectory={wd}");
        s.push_str("UMask=0077\nRestart=on-failure\n");
        let _ = writeln!(s, "RestartSec={RESTART_DELAY_S}");
        s.push_str("KillMode=mixed\nKillSignal=SIGTERM\n");
        let _ = writeln!(s, "TimeoutStopSec={STOP_TIMEOUT_S}");
        let _ = writeln!(s, "StandardOutput=append:{log}");
        let _ = writeln!(s, "StandardError=append:{log}");
        s.push_str("\n[Install]\nWantedBy=default.target\n");
        s
    }
}

/// What is at the unit path now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Existing {
    /// Nothing.
    Absent,
    /// Exactly what we would write.
    Same,
    /// Ours, for this data directory, but different (a new `batonly` path
    /// or environment).
    Ours,
    /// Ours, for another data directory.
    OtherDataDir(String),
    /// Not written by this command.
    Foreign,
}

/// The data directory named by a unit's marker, if it has one.
#[must_use]
pub fn marker_data_dir(text: &str) -> Option<String> {
    let line = text.lines().find(|l| l.contains(MARKER))?;
    let hex_part = line.split("data-dir-hex=").nth(1)?;
    let hex_part: String = hex_part
        .chars()
        .take_while(char::is_ascii_hexdigit)
        .collect();
    String::from_utf8(unhex(&hex_part)?).ok()
}

/// Compare what is there with what `spec` renders.
#[must_use]
pub fn classify(current: Option<&str>, spec: &ServiceSpec, platform: Platform) -> Existing {
    let Some(current) = current else {
        return Existing::Absent;
    };
    if current == spec.render(platform) {
        return Existing::Same;
    }
    match marker_data_dir(current) {
        None => Existing::Foreign,
        Some(d) if d == spec.data_dir.to_string_lossy() => Existing::Ours,
        Some(d) => Existing::OtherDataDir(d),
    }
}

/// One command for the service manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    /// The program.
    pub program: String,
    /// Its arguments.
    pub args: Vec<String>,
}

impl Cmd {
    fn new(program: &str, args: &[&str]) -> Self {
        Self {
            program: program.to_owned(),
            args: args.iter().map(|&a| a.to_owned()).collect(),
        }
    }
}

impl std::fmt::Display for Cmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.program, self.args.join(" "))
    }
}

/// What a command printed and whether it succeeded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdOutput {
    /// Exit status 0.
    pub ok: bool,
    /// Standard output and standard error.
    pub text: String,
}

/// The windowless connector programs seen running ([`Runner::windowless`]).
#[derive(Debug, Clone, Default)]
pub struct Windowless {
    /// The Windows session of this process.
    pub own_session: Option<u32>,
    pub others: Vec<OtherProgram>,
}

/// One of them: its account's id and its session, where they can be read.
#[derive(Debug, Clone, Default)]
pub struct OtherProgram {
    pub owner: Option<String>,
    pub session: Option<u32>,
}

/// Runs service-manager commands: the real one, or a fake in tests.
pub trait Runner {
    /// Run `cmd` to completion.
    ///
    /// # Errors
    ///
    /// The program could not be started.
    fn run(&mut self, cmd: &Cmd) -> Result<CmdOutput, String>;

    /// Wait before polling again (the fake in tests does not).
    fn sleep(&mut self, d: std::time::Duration) {
        std::thread::sleep(d);
    }

    /// The Windows account this process runs as, as its id (`S-1-…`).
    ///
    /// # Errors
    ///
    /// The account could not be read, or this is not Windows.
    fn user(&mut self) -> Result<String, String> {
        #[cfg(windows)]
        return batonly_winpipe::current_user()
            .map(|sid| sid.to_string())
            .map_err(|e| format!("this Windows account could not be read: {e}"));
        #[cfg(not(windows))]
        Err("this is not Windows".to_owned())
    }

    /// `path` with every link in it followed, as the task is to name it
    /// (Windows): a link above the program cannot then be pointed elsewhere.
    fn real_path(&mut self, path: &Path) -> PathBuf {
        if cfg!(windows) {
            std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        } else {
            path.to_path_buf()
        }
    }

    /// The account that owns `path`, as its id (Windows).
    ///
    /// # Errors
    ///
    /// It could not be read, or this is not Windows.
    fn owner(&mut self, path: &Path) -> Result<String, String> {
        #[cfg(windows)]
        return batonly_winpipe::acl::owner_of(path)
            .map(|sid| sid.to_string())
            .map_err(|e| format!("its owner could not be read: {e}"));
        #[cfg(not(windows))]
        {
            let _ = path;
            Err("this is not Windows".to_owned())
        }
    }

    /// Whether the access list of `folder` lets only this account,
    /// administrators and Windows itself change it (Windows; `scratch` is a
    /// folder of our own). Its owner is asked for apart ([`Runner::owner`]).
    ///
    /// # Errors
    ///
    /// Who else can, or why the access list could not be read.
    fn folder_closed(&mut self, folder: &Path, scratch: &Path) -> Result<(), String> {
        #[cfg(windows)]
        {
            let me = self.user()?;
            let sddl = crate::neutral_path::folder_sddl(folder, scratch)?;
            let sddl = windows::without_installer_account(&sddl);
            crate::neutral_path::sddl_writable_by_others(&sddl, &me).map_or(Ok(()), Err)
        }
        #[cfg(not(windows))]
        {
            let _ = (folder, scratch);
            Ok(())
        }
    }

    /// Every `batonly-connectorw.exe` that runs, this process aside, with
    /// what can be read of whose it is (Windows). Without administrator
    /// rights nothing can be read of another account's.
    fn windowless(&mut self) -> Windowless {
        #[cfg(windows)]
        {
            use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
            let mut system = System::new();
            system.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing().with_user(UpdateKind::Always),
            );
            let own = std::process::id();
            Windowless {
                own_session: system
                    .process(Pid::from_u32(own))
                    .and_then(sysinfo::Process::session_id)
                    .map(Pid::as_u32),
                others: system
                    .processes()
                    .iter()
                    .filter(|(pid, p)| {
                        pid.as_u32() != own && p.name().eq_ignore_ascii_case(windows::WINDOWLESS)
                    })
                    .map(|(_, p)| OtherProgram {
                        owner: p.user_id().map(|u| u.to_string()),
                        session: p.session_id().map(Pid::as_u32),
                    })
                    .collect(),
            }
        }
        #[cfg(not(windows))]
        Windowless::default()
    }

    /// Whether a connector runs on `data_dir`, from its lock.
    fn connector_running(&mut self, data_dir: &Path) -> bool {
        daemon::is_running(data_dir)
    }

    /// Ask the connector on `data_dir` to stop (`connector.stop`); whether
    /// it took it.
    fn polite_stop(&mut self, data_dir: &Path) -> bool {
        windows::queue_stop(data_dir)
    }

    /// Whether this process runs elevated (Windows): only then does the
    /// uninstaller look at other accounts' tasks and records (#1480).
    fn elevated(&mut self) -> bool {
        #[cfg(windows)]
        return batonly_winpipe::profiles::is_elevated().unwrap_or(false);
        #[cfg(not(windows))]
        false
    }

    /// The computer's user profiles from the registry's `ProfileList`
    /// (Windows): each key's name and its `ProfileImagePath` as stored,
    /// unexpanded, and the Windows folder for a path that starts with
    /// `%SystemRoot%`. Never `USERPROFILE` (#1480).
    ///
    /// # Errors
    ///
    /// The list could not be read, or this is not Windows.
    fn profile_list(&mut self) -> Result<(Vec<(String, OsString)>, PathBuf), String> {
        #[cfg(windows)]
        {
            let list = batonly_winpipe::profiles::profile_list()
                .map_err(|e| format!("the list of user profiles could not be read: {e}"))?;
            let windows = batonly_winpipe::profiles::windows_dir()
                .map_err(|e| format!("the Windows folder could not be read: {e}"))?;
            Ok((list, windows))
        }
        #[cfg(not(windows))]
        Err("this is not Windows".to_owned())
    }

    /// Remove `path` only if it is one plain file reached through no link
    /// (Windows); `Ok(false)` when nothing is there. See
    /// `batonly_winpipe::profiles::remove_plain_file`.
    ///
    /// # Errors
    ///
    /// Anything else is there, or it could not be removed.
    fn remove_plain_file(&mut self, path: &Path) -> Result<bool, String> {
        #[cfg(windows)]
        return batonly_winpipe::profiles::remove_plain_file(path).map_err(|e| e.to_string());
        #[cfg(not(windows))]
        {
            let _ = path;
            Err("this is not Windows".to_owned())
        }
    }

    /// The user ID this process runs as (the fake in tests gives its own).
    ///
    /// # Errors
    ///
    /// There is no user ID on this system.
    fn uid(&mut self) -> Result<u32, String> {
        process_uid()
    }
}

/// This process's real user ID.
// Always `Ok` on Unix; there is none on Windows.
#[allow(clippy::unnecessary_wraps)]
fn process_uid() -> Result<u32, String> {
    #[cfg(unix)]
    {
        Ok(rustix::process::getuid().as_raw())
    }
    #[cfg(not(unix))]
    {
        Err("there is no user ID on this system".to_owned())
    }
}

/// Debug builds only: a folder that holds the service-manager tools in
/// place of `/bin` and `/usr/bin`, so the CLI's binary tests can point the
/// commands at stubs. A release build never reads it.
#[cfg(debug_assertions)]
pub const TEST_TOOL_DIR_ENV: &str = "BATONLY_TEST_SERVICE_TOOL_DIR";

/// The absolute path [`SystemRunner`] runs for a tool's name: never a
/// `PATH` search. `launchctl` is `/bin/launchctl`; `systemctl` and
/// `loginctl` are in `/usr/bin`, else `/bin`.
fn tool_path(name: &str) -> Result<PathBuf, String> {
    #[cfg(debug_assertions)]
    let dir = std::env::var_os(TEST_TOOL_DIR_ENV).map(PathBuf::from);
    #[cfg(not(debug_assertions))]
    let dir: Option<PathBuf> = None;
    tool_path_in(name, dir.as_deref())
}

/// [`tool_path`], with the test folder (debug builds) given.
fn tool_path_in(name: &str, test_dir: Option<&Path>) -> Result<PathBuf, String> {
    let candidates: &[&str] = match name {
        "launchctl" => &["/bin/launchctl"],
        "systemctl" => &["/usr/bin/systemctl", "/bin/systemctl"],
        "loginctl" => &["/usr/bin/loginctl", "/bin/loginctl"],
        "schtasks" => {
            return windows::schtasks_path(test_dir, std::env::var_os("SystemRoot"));
        }
        _ => return Err(format!("could not run {name}: not a service-manager tool")),
    };
    if let Some(d) = test_dir.filter(|d| d.is_absolute()) {
        return Ok(d.join(name));
    }
    candidates
        .iter()
        .map(PathBuf::from)
        .find(|p| p.metadata().is_ok_and(|m| m.is_file()))
        .ok_or_else(|| {
            format!(
                "could not run {name}: not found at {}",
                candidates.join(" or ")
            )
        })
}

/// Runs commands for real.
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&mut self, cmd: &Cmd) -> Result<CmdOutput, String> {
        let program = tool_path(&cmd.program)?;
        run_with_deadline(&program, &cmd.args, COMMAND_DEADLINE).map_err(|e| match e {
            RunError::Start(e) => format!("could not run {}: {e}", cmd.program),
            RunError::Deadline => format!(
                "{} did not finish within {} s and was stopped",
                cmd.program,
                COMMAND_DEADLINE.as_secs()
            ),
        })
    }
}

/// Seconds one service-manager command may run before it is killed: the
/// units' own stop grace ([`STOP_TIMEOUT_S`], which `stop`, `restart` and
/// `launchctl bootout` can wait for in full) plus 30 s, so the client never
/// gives up on a stop that is still inside its grace.
const COMMAND_DEADLINE_S: u32 = STOP_TIMEOUT_S + 30;

/// How long one service-manager command may run before it is killed. The
/// commands (`launchctl`, `systemctl`, `loginctl`) answer in well under a
/// second, except a stop, which waits up to [`STOP_TIMEOUT_S`]; this is the
/// bound for a manager that hangs, so a call never keeps a thread and the
/// operation lock for ever.
pub const COMMAND_DEADLINE: std::time::Duration =
    std::time::Duration::from_secs(COMMAND_DEADLINE_S as u64);

const _: () = assert!(COMMAND_DEADLINE_S > STOP_TIMEOUT_S);

enum RunError {
    Start(std::io::Error),
    Deadline,
}

/// The service manager's `program`, without B's keys' variables in its
/// environment.
fn manager_command(program: &Path) -> std::process::Command {
    let mut child = std::process::Command::new(program);
    // The service manager has no use for the starter key or the model key
    // (12Q-P-11a, #1598).
    crate::starter::scrub_env(&mut child);
    // `CREATE_NO_WINDOW`: no console flashes up when the app asks.
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut child, 0x0800_0000);
    child
}

/// Run `program` with `args`, its output read on two threads, and kill it
/// when `deadline` passes (only that process: the manager's commands start
/// no children of their own that this needs to reach).
fn run_with_deadline(
    program: &Path,
    args: &[String],
    deadline: std::time::Duration,
) -> Result<CmdOutput, RunError> {
    use std::io::Read as _;
    let mut child = manager_command(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(RunError::Start)?;
    let read = |pipe: Option<Box<dyn std::io::Read + Send>>| {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            let _ = tx.send(buf);
        });
        rx
    };
    let out_rx = read(child.stdout.take().map(|p| Box::new(p) as _));
    let err_rx = read(child.stderr.take().map(|p| Box::new(p) as _));
    let started = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if started.elapsed() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(RunError::Deadline);
            }
        }
    };
    let grace = std::time::Duration::from_secs(2);
    let mut text =
        String::from_utf8_lossy(&out_rx.recv_timeout(grace).unwrap_or_default()).into_owned();
    text.push_str(&String::from_utf8_lossy(
        &err_rx.recv_timeout(grace).unwrap_or_default(),
    ));
    Ok(CmdOutput {
        ok: status.success(),
        text,
    })
}

/// Everything the commands need, so tests can point them at a temporary
/// home and a fake runner.
pub struct Env<'a, R: Runner> {
    /// launchd or systemd.
    pub platform: Platform,
    /// The user's home.
    pub home: PathBuf,
    /// `$XDG_CONFIG_HOME`.
    pub xdg_config_home: Option<PathBuf>,
    /// The service manager.
    pub runner: &'a mut R,
    /// Lines for the user (printed by the caller).
    pub log: Vec<String>,
}

impl<R: Runner> Env<'_, R> {
    fn unit(&self) -> PathBuf {
        unit_path(self.platform, &self.home, self.xdg_config_home.as_deref())
    }

    /// Add a line for the user to [`Env::log`].
    pub fn say(&mut self, line: impl Into<String>) {
        self.log.push(line.into());
    }

    fn run(&mut self, cmd: &Cmd) -> Result<CmdOutput, ServiceError> {
        self.runner
            .run(cmd)
            .map_err(|e| ServiceError::manager(&cmd.program, "not_runnable", e))
    }

    /// Run `cmd` and fail with its output if it fails.
    fn must(&mut self, cmd: &Cmd) -> Result<(), ServiceError> {
        let out = self.run(cmd)?;
        if out.ok {
            self.say(format!("Ran `{cmd}`."));
            Ok(())
        } else {
            Err(ServiceError::manager(
                &cmd.program,
                "failed",
                format!("`{cmd}` failed: {}", out.text.trim()),
            ))
        }
    }

    /// The user's ID; root is refused. `verb` says what was refused
    /// (`install`, `stop`...).
    fn uid(&mut self, verb: &str) -> Result<String, ServiceError> {
        let uid = self.runner.uid().map_err(|e| {
            ServiceError::manager(
                "id",
                "no_user_id",
                format!("could not find your user ID: {e}"),
            )
        })?;
        if uid == 0 {
            return Err(ServiceError::new(
                Code::RootRefused,
                json!({}),
                format!(
                    "refusing to {verb} the connector service for root; run this as the user whose agent you share"
                ),
            ));
        }
        Ok(uid.to_string())
    }

    fn launchd_loaded(&mut self, target: &str) -> Result<bool, ServiceError> {
        Ok(self.run(&Cmd::new("launchctl", &["print", target]))?.ok)
    }

    /// The job's targets in every domain it is loaded in: the GUI
    /// session's and the background (`user/<uid>`) one. It can be in both:
    /// installed over SSH into `user/`, then loaded into `gui/` again by a
    /// later login (`RunAtLoad`).
    fn launchd_find(&mut self, uid: &str) -> Result<Vec<String>, ServiceError> {
        let mut found = Vec::new();
        for d in ["gui", "user"] {
            let target = format!("{d}/{uid}/{LAUNCHD_LABEL}");
            if self.launchd_loaded(&target)? {
                found.push(target);
            }
        }
        Ok(found)
    }

    /// The domain to load into: the user's GUI session, or, when there is
    /// none (a headless Mac, or SSH with nobody logged in at the screen),
    /// the background `user/<uid>` domain, with a warning.
    fn launchd_domain(&mut self, uid: &str) -> Result<(String, bool), ServiceError> {
        let gui = format!("gui/{uid}");
        if self.run(&Cmd::new("launchctl", &["print", &gui]))?.ok {
            return Ok((gui, false));
        }
        self.say(format!(
            "No GUI login session for this user (a headless Mac, or SSH with nobody logged in at the screen): loading it into user/{uid} instead. It runs now, but after a reboot launchd starts it only when you log in at the screen; on a headless Mac turn on automatic login."
        ));
        Ok((format!("user/{uid}"), true))
    }

    /// `launchctl bootout`, then wait until the job is gone (it gets
    /// `SIGTERM` and up to `ExitTimeOut` to stop).
    fn launchd_bootout(&mut self, target: &str) -> Result<(), ServiceError> {
        self.must(&Cmd::new("launchctl", &["bootout", target]))?;
        for _ in 0..BOOTOUT_WAIT_S {
            if !self.launchd_loaded(target)? {
                return Ok(());
            }
            self.runner.sleep(std::time::Duration::from_secs(1));
        }
        Err(ServiceError::manager(
            "launchctl",
            "still_stopping",
            format!(
                "{target} was still stopping after {BOOTOUT_WAIT_S} s; run this again in a moment"
            ),
        ))
    }

    /// `launchctl bootstrap`, retried once on the errors launchd gives for
    /// a label that is still being torn down (5, 37).
    fn launchd_bootstrap(
        &mut self,
        domain: &str,
        unit: &str,
        headless: bool,
    ) -> Result<(), ServiceError> {
        let cmd = Cmd::new("launchctl", &["bootstrap", domain, unit]);
        let mut out = self.run(&cmd)?;
        if !out.ok && is_transient_bootstrap_error(&out.text) {
            self.runner.sleep(std::time::Duration::from_secs(2));
            out = self.run(&cmd)?;
        }
        if out.ok {
            self.say(format!("Ran `{cmd}`."));
            return Ok(());
        }
        let mut e = format!("`{cmd}` failed: {}", out.text.trim());
        if headless {
            e.push_str(
                "; with no GUI login the LaunchAgent may not load until someone logs in at the screen: log in (or turn on automatic login) and run this again. The unit is written and loads at the next login.",
            );
        }
        Err(ServiceError::manager("launchctl", "failed", e))
    }

    /// `launchctl disable` or `enable` for the job in the GUI and the
    /// background domain, so a login in either one finds it switched the
    /// same way. A domain that does not exist (no GUI session on a
    /// headless Mac) is skipped; it fails only when no domain took it.
    fn launchd_set_enabled(&mut self, uid: &str, enabled: bool) -> Result<(), ServiceError> {
        let verb = if enabled { "enable" } else { "disable" };
        let mut done = 0;
        let mut last = None;
        for d in ["gui", "user"] {
            let target = format!("{d}/{uid}/{LAUNCHD_LABEL}");
            let cmd = Cmd::new("launchctl", &[verb, &target]);
            let out = self.run(&cmd)?;
            if out.ok {
                self.say(format!("Ran `{cmd}`."));
                done += 1;
            } else {
                let why = format!("`{cmd}` failed: {}", out.text.trim());
                self.say(format!("Not set in {d}/{uid}: {why}"));
                last = Some(why);
            }
        }
        match (done, last) {
            (0, Some(e)) => Err(ServiceError::manager("launchctl", "failed", e)),
            _ => Ok(()),
        }
    }

    /// Whether launchd has the job switched off in either domain (our own
    /// `disable`, or the person's switch in Login Items), from
    /// `launchctl print-disabled`. A domain that cannot be asked counts as
    /// not disabled.
    fn launchd_disabled(&mut self, uid: &str) -> Result<bool, ServiceError> {
        for d in ["gui", "user"] {
            let domain = format!("{d}/{uid}");
            let out = self.run(&Cmd::new("launchctl", &["print-disabled", &domain]))?;
            if out.ok && parse_print_disabled(&out.text, LAUNCHD_LABEL) == Some(true) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn systemctl(args: &[&str]) -> Cmd {
        let mut a = vec!["--user"];
        a.extend_from_slice(args);
        Cmd::new("systemctl", &a)
    }

    /// Each launchd domain the job is loaded in, and whether it runs there
    /// (state `running`), GUI domain first.
    fn launchd_jobs(&mut self, uid: &str) -> Result<Vec<(String, bool)>, ServiceError> {
        let mut found = Vec::new();
        for d in ["gui", "user"] {
            let target = format!("{d}/{uid}/{LAUNCHD_LABEL}");
            let out = self.run(&Cmd::new("launchctl", &["print", &target]))?;
            if out.ok {
                let mut s = Status::blank(PathBuf::new());
                parse_launchctl_print(&out.text, &mut s);
                found.push((target, s.state.as_deref() == Some("running")));
            }
        }
        Ok(found)
    }

    /// The unit's `ActiveState`.
    fn systemd_state(&mut self) -> Result<String, ServiceError> {
        let cmd = Env::<R>::systemctl(&["show", SYSTEMD_UNIT, "--property=ActiveState"]);
        let out = self.run(&cmd)?;
        if !out.ok {
            return Err(ServiceError::manager(
                "systemctl",
                "failed",
                format!("`{cmd}` failed: {}", out.text.trim()),
            ));
        }
        let mut s = Status::blank(PathBuf::new());
        parse_systemctl_show(&out.text, &mut s);
        Ok(s.state.unwrap_or_default())
    }

    /// Whether the unit is switched off (`UnitFileState=disabled`): it does
    /// not start at the next login until switched on (C52). A query that
    /// fails is an error; any other value is "not switched off".
    fn systemd_disabled(&mut self) -> Result<bool, ServiceError> {
        let cmd = Env::<R>::systemctl(&["show", SYSTEMD_UNIT, "--property=UnitFileState"]);
        let out = self.run(&cmd)?;
        if !out.ok {
            return Err(ServiceError::manager(
                "systemctl",
                "failed",
                format!("`{cmd}` failed: {}", out.text.trim()),
            ));
        }
        Ok(out
            .text
            .lines()
            .any(|l| l.trim_end() == "UnitFileState=disabled"))
    }

    /// Boot out every loaded copy in `jobs` (waiting), then load the unit
    /// file as it is now, as `install` does: the job runs the current unit.
    ///
    /// The unit is checked again ([`loadable_unit`]) right before the
    /// load, after the wait.
    fn launchd_reload(
        &mut self,
        uid: &str,
        data_dir: &Path,
        jobs: &[(String, bool)],
    ) -> Result<(), ServiceError> {
        for (t, _) in jobs {
            self.launchd_bootout(t)?;
        }
        let unit = loadable_unit(self, data_dir)?;
        self.launchd_load(uid, &unit)
    }

    /// `systemctl --user daemon-reload`, then the unit as systemd now
    /// sees it ([`Env::systemd_check_fragment`]) and the file checked
    /// again ([`loadable_unit`]), right before a start or restart.
    fn systemd_reload_checked(&mut self, data_dir: &Path) -> Result<(), ServiceError> {
        self.must(&Env::<R>::systemctl(&["daemon-reload"]))?;
        let unit = self.unit();
        self.systemd_check_fragment(&unit)?;
        loadable_unit(self, data_dir)?;
        Ok(())
    }

    /// systemd loads the unit from `unit` and from no drop-in: its
    /// `FragmentPath` is our file and its `DropInPaths` is empty, wherever
    /// systemd looks for them.
    fn systemd_check_fragment(&mut self, unit: &Path) -> Result<(), ServiceError> {
        let cmd =
            Env::<R>::systemctl(&["show", SYSTEMD_UNIT, "--property=FragmentPath,DropInPaths"]);
        let out = self.run(&cmd)?;
        if !out.ok {
            return Err(ServiceError::manager(
                "systemctl",
                "failed",
                format!("`{cmd}` failed: {}", out.text.trim()),
            ));
        }
        let mut fragment = "";
        let mut drop_ins = "";
        for line in out.text.lines() {
            if let Some(v) = line.strip_prefix("FragmentPath=") {
                fragment = v;
            } else if let Some(v) = line.strip_prefix("DropInPaths=") {
                drop_ins = v.trim();
            }
        }
        if fragment != unit.to_string_lossy() {
            return Err(ServiceError::new(
                Code::UnitUnsafe,
                json!({"path": unit.to_string_lossy(), "problem": "fragment"}),
                format!(
                    "systemd loads {SYSTEMD_UNIT} from {}, not from {}; not starting it",
                    clean(fragment),
                    unit.display()
                ),
            ));
        }
        if let Some(first) = drop_ins.split_whitespace().next() {
            return Err(ServiceError::new(
                Code::UnitUnsafe,
                json!({"path": clean(first), "problem": "drop_in"}),
                format!(
                    "{} is a drop-in that changes {SYSTEMD_UNIT}; remove it (or `uninstall`); not starting it",
                    clean(first)
                ),
            ));
        }
        Ok(())
    }

    /// Take every loaded copy out (one `bootout` each; an error is not
    /// final: a job that is still ending answers the second `bootout` with
    /// one) and wait, up to [`BOOTOUT_WAIT_S`] s, until none is loaded. A job
    /// that is merely still there is not gone.
    fn launchd_wait_gone(&mut self, uid: &str) -> Result<(), ServiceError> {
        let loaded = self.launchd_find(uid)?;
        if loaded.is_empty() {
            return Ok(());
        }
        for target in &loaded {
            // The outcome is the look below, not this answer.
            let _ = self.run(&Cmd::new("launchctl", &["bootout", target]));
        }
        for _ in 0..BOOTOUT_WAIT_S {
            if self.launchd_find(uid)?.is_empty() {
                return Ok(());
            }
            self.runner.sleep(std::time::Duration::from_secs(1));
        }
        Err(ServiceError::manager(
            "launchctl",
            "still_stopping",
            format!("{LAUNCHD_LABEL} was still loaded after {BOOTOUT_WAIT_S} s"),
        ))
    }

    /// Load the unit file into the launchd domain for this session and
    /// start it (`RunAtLoad`), as `install` does.
    fn launchd_load(&mut self, uid: &str, unit: &Path) -> Result<(), ServiceError> {
        let (domain, headless) = self.launchd_domain(uid)?;
        let target = format!("{domain}/{LAUNCHD_LABEL}");
        self.must(&Cmd::new("launchctl", &["enable", &target]))?;
        self.launchd_bootstrap(&domain, &unit.to_string_lossy(), headless)
    }
}

/// The log file and its folders, owner-only, before the service manager
/// opens it. A failure names the one that failed.
fn prepare_log(data_dir: &Path, log: &Path) -> Result<(), ServiceError> {
    use batonly_relay_client::device_dir::{DataDir, DataDirError, private_dir, private_file};
    let Some(dir) = log.parent() else {
        return Ok(());
    };
    let at = |path: &Path| {
        let path = path.to_string_lossy().into_owned();
        move |e: DataDirError| ServiceError::new(Code::Io, json!({"path": path}), e.to_string())
    };
    let connector = daemon::connector_dir(data_dir);
    DataDir::new(data_dir).ensure_root().map_err(at(data_dir))?;
    private_dir(&connector).map_err(at(&connector))?;
    private_dir(dir).map_err(at(dir))?;
    private_file(log).map_err(at(log))
}

/// What can still refuse after `install` wrote the unit: the log file and,
/// unless `no_start`, the checks `start` makes before a load (an existing
/// unit is used as it is when unchanged). On a refusal a unit this command
/// just wrote (`wrote`) goes again: a new one is removed, a changed one
/// put back as `previous`: a refused install must not
/// leave a unit the service manager starts at login.
fn check_after_write<R: Runner>(
    env: &Env<'_, R>,
    spec: &ServiceSpec,
    path: &Path,
    wrote: bool,
    previous: Option<&str>,
    no_start: bool,
) -> Result<(), ServiceError> {
    let ready = prepare_log(&spec.data_dir, &log_path(&spec.data_dir)).and_then(|()| {
        if no_start {
            Ok(())
        } else {
            loadable_unit(env, &spec.data_dir).map(|_| ())
        }
    });
    if ready.is_err() && wrote {
        let _ = match previous {
            Some(text) => write_private(path, text),
            None => std::fs::remove_file(path).map_err(|e| ServiceError::io(path, &e)),
        };
    }
    ready
}

/// C106 (#1853): turning sharing on takes away the marker a denied keychain
/// prompt left (`daemon::keychain_denied`), so this start asks once more.
fn clear_keychain_denied(data_dir: &Path) -> Result<(), ServiceError> {
    crate::daemon::keychain_denied::clear(data_dir).map_err(|e| {
        ServiceError::io(&crate::daemon::keychain_denied::marker_path(data_dir), &e)
    })?;
    note_press(data_dir);
    Ok(())
}

/// [`note_press`], unless nothing is started (`install` with `no_start`).
fn note_press_unless(no_start: bool, data_dir: &Path) {
    if !no_start {
        note_press(data_dir);
    }
}

/// Sharing is turned on (every system): the start error the log still holds from before this press is old news (the
/// app's `start_error` reads only lines newer than this).
fn note_press(data_dir: &Path) {
    if crate::daemon::connector_dir(data_dir).is_dir() {
        crate::daemon::keychain_denied::note_start(
            data_dir,
            batonly_core::types::Timestamp::now().unix_millis(),
        );
    }
}

/// Install (or update) the unit, and unless `no_start`, load and start it.
///
/// # Errors
///
/// A unit that is not ours, one for another data directory, a file that
/// cannot be written, or a service-manager command that failed.
pub fn install<R: Runner>(
    env: &mut Env<'_, R>,
    spec: &ServiceSpec,
    no_start: bool,
) -> Result<(), ServiceError> {
    if env.platform == Platform::Windows {
        note_press_unless(no_start, &spec.data_dir);
        return windows::install(env, spec, no_start);
    }
    // Root first: nothing is read, written or run for root.
    let uid = env.uid("install")?;
    clear_keychain_denied(&spec.data_dir)?;
    let _lock = lock_op(env, &spec.data_dir, true)?;
    let path = env.unit();
    let current = read_if_exists(&path)?;
    let state = classify(current.as_deref(), spec, env.platform);
    match &state {
        Existing::Foreign => {
            return Err(ServiceError::new(
                Code::UnitForeign,
                json!({"path": path.to_string_lossy()}),
                format!(
                    "{} exists and was not written by batonly; move it away or remove it yourself first",
                    path.display()
                ),
            ));
        }
        Existing::OtherDataDir(d) => {
            return Err(ServiceError::new(
                Code::UnitOtherDataDir,
                json!({"path": path.to_string_lossy(), "data_dir": clean(d)}),
                format!(
                    "{} runs the connector for another data directory ({}); uninstall that first (`batonly connector service uninstall`)",
                    path.display(),
                    clean(d)
                ),
            ));
        }
        Existing::Same => env.say(format!("{} is up to date.", path.display())),
        Existing::Absent | Existing::Ours => {
            // The program is checked before the unit is written: a refused
            // install must not leave a unit the service manager starts at
            // login (a unit written, then refused at load, stayed behind).
            check_program(&spec.exe)?;
            let parent = path
                .parent()
                .ok_or_else(|| ServiceError::bad_path(&path, "has no folder"))?;
            create_unit_dir(parent)?;
            write_private(&path, &spec.render(env.platform))?;
            env.say(format!(
                "{} {}.",
                if state == Existing::Absent {
                    "Wrote"
                } else {
                    "Updated"
                },
                path.display()
            ));
        }
    }
    let log = log_path(&spec.data_dir);
    let wrote = matches!(state, Existing::Absent | Existing::Ours);
    check_after_write(env, spec, &path, wrote, current.as_deref(), no_start)?;
    if no_start {
        env.say("Not started (--no-start).");
        return Ok(());
    }
    let changed = state != Existing::Same;
    let unit = path.to_string_lossy().into_owned();
    match env.platform {
        Platform::Windows => return Err(not_here()),
        Platform::Launchd => {
            let loaded = env.launchd_find(&uid)?;
            let (domain, headless) = env.launchd_domain(&uid)?;
            let target = format!("{domain}/{LAUNCHD_LABEL}");
            if !changed && loaded == [target.clone()] {
                env.say(format!("{target} is already loaded."));
                return Ok(());
            }
            // Every copy goes first: a changed unit (SIGTERM, wait, fresh
            // start), a copy in user/ when a GUI session now exists (moved
            // to gui/), or a second copy in the other domain.
            for t in &loaded {
                if t != &target {
                    env.say(format!("Moving the job out of {t}."));
                }
                env.launchd_bootout(t)?;
            }
            loadable_unit(env, &spec.data_dir)?;
            env.must(&Cmd::new("launchctl", &["enable", &target]))?;
            env.launchd_bootstrap(&domain, &unit, headless)?;
        }
        Platform::Systemd => {
            env.must(&Env::<R>::systemctl(&["daemon-reload"]))?;
            env.systemd_check_fragment(&path)?;
            loadable_unit(env, &spec.data_dir)?;
            env.must(&Env::<R>::systemctl(&["enable", SYSTEMD_UNIT]))?;
            let verb = if changed { "restart" } else { "start" };
            env.must(&Env::<R>::systemctl(&[verb, SYSTEMD_UNIT]))?;
            let linger = env.run(&Cmd::new(
                "loginctl",
                &["show-user", &uid, "--property=Linger", "--value"],
            ));
            if linger.is_ok_and(|o| o.ok && o.text.trim() == "no") {
                env.say(
                    "It starts when you log in. To start it at boot without logging in, run `loginctl enable-linger`.",
                );
            }
        }
    }
    env.say(format!("Log: {}", log.display()));
    Ok(())
}

/// Stop the service and remove its unit, if this command wrote it.
///
/// # Errors
///
/// A unit that is not ours, or a command that failed.
pub fn uninstall<R: Runner>(env: &mut Env<'_, R>) -> Result<(), ServiceError> {
    if env.platform == Platform::Windows {
        return windows::uninstall(env);
    }
    let uid = env.uid("uninstall")?;
    let path = env.unit();
    let Some(current) = read_if_exists(&path)? else {
        env.say(format!(
            "Nothing to remove: {} does not exist.",
            path.display()
        ));
        return Ok(());
    };
    let Some(data_dir) = marker_data_dir(&current) else {
        return Err(ServiceError::new(
            Code::UnitForeign,
            json!({"path": path.to_string_lossy()}),
            format!(
                "{} was not written by batonly; leaving it alone",
                path.display()
            ),
        ));
    };
    let _lock = lock_op(env, Path::new(&data_dir), false)?;
    match env.platform {
        Platform::Windows => return Err(not_here()),
        Platform::Launchd => {
            // From every domain it is in, so no copy keeps running.
            for target in env.launchd_find(&uid)? {
                // SIGTERM: the connector stops its runtime and exits.
                env.launchd_bootout(&target)?;
            }
        }
        Platform::Systemd => {
            env.must(&Env::<R>::systemctl(&["disable", "--now", SYSTEMD_UNIT]))?;
        }
    }
    std::fs::remove_file(&path).map_err(|e| ServiceError::io(&path, &e))?;
    env.say(format!("Removed {}.", path.display()));
    if env.platform == Platform::Systemd {
        env.must(&Env::<R>::systemctl(&["daemon-reload"]))?;
    }
    Ok(())
}

/// What [`start`], [`stop`], [`restart`], [`disable`] or [`enable`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// The service was not running and was started.
    Started,
    /// It was running already; nothing was done.
    AlreadyRunning,
    /// It was loaded or running and was stopped.
    Stopped,
    /// It was not running; nothing was done.
    AlreadyStopped,
    /// It was stopped and started again.
    Restarted,
    /// It was switched off (and stopped if it ran): it stays off, across
    /// logins, until [`enable`].
    Disabled,
    /// It was switched on again and started.
    Enabled,
}

impl Action {
    /// The word a tool sees (`--json`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::AlreadyRunning => "already_running",
            Self::Stopped => "stopped",
            Self::AlreadyStopped => "already_stopped",
            Self::Restarted => "restarted",
            Self::Disabled => "disabled",
            Self::Enabled => "enabled",
        }
    }
}

/// The unit file and its text, when it is one `install` wrote for
/// `data_dir` (its marker names that data directory). Runs nothing.
fn our_unit<R: Runner>(
    env: &Env<'_, R>,
    data_dir: &Path,
) -> Result<(PathBuf, String), ServiceError> {
    let path = env.unit();
    let Some(current) = read_if_exists(&path)? else {
        return Err(ServiceError::new(
            Code::NotInstalled,
            json!({"path": path.to_string_lossy()}),
            format!(
                "{} does not exist; install the service first (`batonly connector service install`)",
                path.display()
            ),
        ));
    };
    let data_dir = std::path::absolute(data_dir).map_err(|e| ServiceError::io(data_dir, &e))?;
    match marker_data_dir(&current) {
        None => Err(ServiceError::new(
            Code::UnitForeign,
            json!({"path": path.to_string_lossy()}),
            format!(
                "{} was not written by batonly; leaving it alone",
                path.display()
            ),
        )),
        Some(d) if d != data_dir.to_string_lossy() => Err(ServiceError::new(
            Code::UnitOtherDataDir,
            json!({"path": path.to_string_lossy(), "data_dir": clean(&d)}),
            format!(
                "{} runs the connector for another data directory ({}); use `--data-dir` with that one",
                path.display(),
                clean(&d)
            ),
        )),
        Some(_) => Ok((path, current)),
    }
}

/// A unit 0.9.8 wrote is the current format plus one extra environment
/// entry, `BATONLY_DATA_DIR=<data dir>` (0.9.8 recorded the data directory
/// there as well as in the marker). Rewrite exactly that one known old shape
/// in place to the current format, so [`start`] and [`restart`] keep working
/// after an in-app update. Anything else is left as it is for
/// [`loadable_unit`] to refuse with `service_unit_changed`.
fn upgrade_098_unit<R: Runner>(env: &mut Env<'_, R>, data_dir: &Path) -> Result<(), ServiceError> {
    let (path, text) = our_unit(env, data_dir)?;
    let Some(spec) = recorded_spec(&text, env.platform) else {
        return Ok(());
    };
    if legacy_098_render(&spec, env.platform) != text {
        return Ok(());
    }
    write_private(&path, &spec.render(env.platform))?;
    env.say(format!(
        "Updated {} from the 0.9.8 format to the current one.",
        path.display()
    ));
    Ok(())
}

/// A [`ServiceErrorCode::UnitUnsafe`] error.
fn unsafe_unit(p: &Path, problem: &str, what: &str) -> ServiceError {
    ServiceError::new(
        Code::UnitUnsafe,
        json!({"path": p.to_string_lossy(), "problem": problem}),
        format!("{} {what}; not loading it", p.display()),
    )
}

/// [`our_unit`], and the checks before the service manager loads it
/// ([`install`], [`start`], [`restart`]), run again right before the load:
///
/// - the unit's folder is not a link, is owned by this user and not
///   writable by group or others (Unix);
/// - the file, opened through that folder without following a link, is a
///   plain file owned by this user and not writable by group or others;
///   its text is read from that same handle (Unix);
/// - that text is exactly what `install` writes for the program, data
///   directory and environment it records ([`ServiceSpec::render`]);
/// - the program it records, if it exists, is owned by this user or root
///   and not writable by group or others (Unix);
/// - on Linux, no file in the `<unit>.d` drop-in folder next to it (after
///   a `daemon-reload`, [`Env::systemd_check_fragment`] asks systemd too).
///
/// Runs nothing.
fn loadable_unit<R: Runner>(env: &Env<'_, R>, data_dir: &Path) -> Result<PathBuf, ServiceError> {
    let (path, first) = our_unit(env, data_dir)?;
    let text = read_unit_checked(&path)?;
    if text != first
        || recorded_spec(&text, env.platform).is_none_or(|s| s.render(env.platform) != text)
    {
        return Err(ServiceError::new(
            Code::UnitChanged,
            json!({"path": path.to_string_lossy()}),
            format!(
                "{} was written by batonly but has been changed since; run `batonly connector service install` again to write it afresh",
                path.display()
            ),
        ));
    }
    if !model_vars_in_unit(&text, data_dir).is_empty() {
        return Err(unsafe_unit(
            &path,
            "model_key_in_unit",
            "still sets a model key variable (the key in clear) although connector.toml now reads it from api_key_file: run `batonly connector service install` again without `--env` for it",
        ));
    }
    if let Some(spec) = recorded_spec(&text, env.platform) {
        check_program(&spec.exe)?;
    }
    if env.platform == Platform::Systemd {
        let drop_in = path.with_file_name(format!("{SYSTEMD_UNIT}.d"));
        match std::fs::read_dir(&drop_in) {
            Ok(mut rd) => {
                if rd.next().is_some() {
                    return Err(unsafe_unit(
                        &drop_in,
                        "drop_in",
                        "holds drop-in files that change the unit (remove them, or `uninstall`)",
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(ServiceError::io(&drop_in, &e)),
        }
    }
    Ok(path)
}

/// Owner and mode checks for a file or folder (Unix): owned by this user
/// (or root when `root_ok`), not writable by group or others.
#[cfg(unix)]
fn check_owner_mode(
    p: &Path,
    meta: &std::fs::Metadata,
    root_ok: bool,
    prefix: &str,
    what: &str,
) -> Result<(), ServiceError> {
    use std::os::unix::fs::MetadataExt as _;
    let me = process_uid().map_err(|e| ServiceError::manager("id", "no_user_id", e))?;
    if meta.uid() != me && !(root_ok && meta.uid() == 0) {
        return Err(unsafe_unit(
            p,
            &format!("{prefix}owner"),
            &format!("({what}) is owned by another user"),
        ));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(unsafe_unit(
            p,
            &format!("{prefix}writable"),
            &format!("({what}) can be written by other users (group or others)"),
        ));
    }
    Ok(())
}

/// The unit's text, read through one handle: its folder opened without
/// following a link and checked, then the file opened in that folder
/// without following a link, checked and read (Unix).
#[cfg(unix)]
fn read_unit_checked(path: &Path) -> Result<String, ServiceError> {
    use rustix::fs::{CWD, Mode, OFlags, openat};
    use std::io::Read as _;
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(ServiceError::bad_path(path, "has no folder"));
    };
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let dir_file = match openat(CWD, dir, flags | OFlags::DIRECTORY, Mode::empty()) {
        Ok(fd) => std::fs::File::from(fd),
        Err(e) if e == rustix::io::Errno::LOOP || e == rustix::io::Errno::NOTDIR => {
            return Err(unsafe_unit(
                dir,
                "folder_link",
                "(the unit's folder) is a link",
            ));
        }
        Err(e) => return Err(ServiceError::io(dir, &e.into())),
    };
    let dir_meta = dir_file.metadata().map_err(|e| ServiceError::io(dir, &e))?;
    check_owner_mode(dir, &dir_meta, false, "folder_", "the unit's folder")?;
    let mut file = match openat(&dir_file, name, flags | OFlags::NONBLOCK, Mode::empty()) {
        Ok(fd) => std::fs::File::from(fd),
        Err(e) if e == rustix::io::Errno::LOOP => {
            return Err(unsafe_unit(path, "link", "is a link"));
        }
        Err(e) => return Err(ServiceError::io(path, &e.into())),
    };
    let meta = file.metadata().map_err(|e| ServiceError::io(path, &e))?;
    if !meta.file_type().is_file() {
        return Err(unsafe_unit(path, "not_file", "is not a plain file"));
    }
    check_owner_mode(path, &meta, false, "", "the unit file")?;
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|e| ServiceError::io(path, &e))?;
    Ok(text)
}

/// The unit's text, refusing a link or anything but a plain file.
#[cfg(not(unix))]
fn read_unit_checked(path: &Path) -> Result<String, ServiceError> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| ServiceError::io(path, &e))?;
    if meta.file_type().is_symlink() {
        return Err(unsafe_unit(path, "link", "is a link"));
    }
    if !meta.file_type().is_file() {
        return Err(unsafe_unit(path, "not_file", "is not a plain file"));
    }
    std::fs::read_to_string(path).map_err(|e| ServiceError::io(path, &e))
}

/// The program a unit runs, if it exists, is owned by this user or root
/// and not writable by group or others (Unix). One that does not exist is
/// not refused: the service manager cannot start it anyway.
fn check_program(exe: &Path) -> Result<(), ServiceError> {
    match std::fs::metadata(exe) {
        #[cfg(unix)]
        Ok(meta) => check_owner_mode(exe, &meta, true, "program_", "the program the unit runs"),
        #[cfg(not(unix))]
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(ServiceError::io(exe, &e)),
    }
}

/// The unit's folder, made `0755` if missing (whatever the umask), so the
/// folder check before a load passes for a folder `install` made.
fn create_unit_dir(dir: &Path) -> Result<(), ServiceError> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o755);
    b.create(dir).map_err(|e| ServiceError::io(dir, &e))
}

/// Seconds a caller waits for another process's service lock before
/// [`ServiceErrorCode::Busy`].
const LOCK_WAIT_S: u32 = 10;

/// The service lock file for a data directory.
#[must_use]
pub fn lock_path(data_dir: &Path) -> PathBuf {
    daemon::connector_dir(data_dir).join("service.lock")
}

/// Held for the whole of [`install`], [`uninstall`], [`start`], [`stop`]
/// and [`restart`]: the in-process lock, then a file lock on
/// [`lock_path`], so two callers in one process, or the app and the CLI,
/// do not run at once. A caller waits up to `LOCK_WAIT_S` for another
/// process (10 s), then gets [`ServiceErrorCode::Busy`].
struct OpLock {
    _in_process: std::sync::MutexGuard<'static, ()>,
    _file: Option<std::fs::File>,
}

/// Take the [`OpLock`] for `data_dir`. `create`: make the data and
/// connector folders first (install); otherwise, with no connector folder,
/// only the in-process lock is taken (the operation then finds no unit or
/// another data directory's and refuses).
fn lock_op<R: Runner>(
    env: &mut Env<'_, R>,
    data_dir: &Path,
    create: bool,
) -> Result<OpLock, ServiceError> {
    let in_process = one_at_a_time();
    let data_dir = std::path::absolute(data_dir).map_err(|e| ServiceError::io(data_dir, &e))?;
    let connector = daemon::connector_dir(&data_dir);
    if create {
        use batonly_relay_client::device_dir::{DataDir, private_dir};
        let at = |p: &Path| {
            let p = p.to_string_lossy().into_owned();
            move |e: batonly_relay_client::device_dir::DataDirError| {
                ServiceError::new(Code::Io, json!({"path": p}), e.to_string())
            }
        };
        DataDir::new(&data_dir)
            .ensure_root()
            .map_err(at(&data_dir))?;
        private_dir(&connector).map_err(at(&connector))?;
    } else if !connector.is_dir() {
        return Ok(OpLock {
            _in_process: in_process,
            _file: None,
        });
    }
    let file = lock_file(env, &lock_path(&data_dir))?;
    Ok(OpLock {
        _in_process: in_process,
        _file: file,
    })
}

#[cfg(unix)]
fn lock_file<R: Runner>(
    env: &mut Env<'_, R>,
    path: &Path,
) -> Result<Option<std::fs::File>, ServiceError> {
    use rustix::fs::{FlockOperation, flock};
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| ServiceError::io(path, &e))?;
    for _ in 0..LOCK_WAIT_S * 10 {
        match flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(Some(file)),
            Err(e) if e == rustix::io::Errno::WOULDBLOCK || e == rustix::io::Errno::INTR => {
                env.runner.sleep(std::time::Duration::from_millis(100));
            }
            Err(e) => return Err(ServiceError::io(path, &e.into())),
        }
    }
    Err(busy(path))
}

#[cfg(not(unix))]
fn lock_file<R: Runner>(
    env: &mut Env<'_, R>,
    path: &Path,
) -> Result<Option<std::fs::File>, ServiceError> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|e| ServiceError::io(path, &e))?;
    for _ in 0..LOCK_WAIT_S * 10 {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) => {
                env.runner.sleep(std::time::Duration::from_millis(100));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(ServiceError::io(path, &e)),
        }
    }
    Err(busy(path))
}

fn busy(path: &Path) -> ServiceError {
    ServiceError::new(
        Code::Busy,
        json!({"path": path.to_string_lossy()}),
        format!(
            "another batonly (the app or a terminal) is changing the connector service ({} is held); try again when it is done",
            path.display()
        ),
    )
}

/// Windows is answered by [`windows`] before the code for the other service
/// managers; a caller that gets past that is told so, not stopped by a panic.
fn not_here() -> ServiceError {
    ServiceError::manager(
        "schtasks",
        "unsupported",
        "this operation is not available on Windows".to_owned(),
    )
}

/// The home the service's own files are found from. On Windows the
/// account's profile, whatever `HOME` says in one terminal, so that the app,
/// the installer and a command read the same record.
#[must_use]
pub fn service_home() -> Option<PathBuf> {
    #[cfg(windows)]
    if let Some(profile) = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return Some(profile);
    }
    batonly_relay_client::device_dir::home_dir()
}

/// The spec a unit `install` wrote was rendered from: the program and
/// environment it records, and the data directory its marker names.
/// `None` when the text is not in the shape `install` writes.
fn recorded_spec(text: &str, platform: Platform) -> Option<ServiceSpec> {
    let data_dir = PathBuf::from(marker_data_dir(text)?);
    let (args, env) = match platform {
        Platform::Launchd => plist_fields(text)?,
        Platform::Systemd => unit_fields(text)?,
        // The Windows record is not a definition of what runs.
        Platform::Windows => return None,
    };
    let exe = PathBuf::from(args.first()?);
    ServiceSpec::new(exe, data_dir, env).ok()
}

/// The unit 0.9.8 wrote differs from the current format in one known way:
/// it recorded the data directory in `BATONLY_DATA_DIR` as well as in the
/// marker. Rebuild that one old shape for `spec` (the environment plus that
/// one entry), so a unit that is exactly it can be recognised and upgraded
/// without mistaking any other change for it.
fn legacy_098_render(spec: &ServiceSpec, platform: Platform) -> String {
    let mut env = spec.env.clone();
    env.push((
        "BATONLY_DATA_DIR".to_owned(),
        spec.data_dir.to_string_lossy().into_owned(),
    ));
    env.sort();
    ServiceSpec {
        exe: spec.exe.clone(),
        data_dir: spec.data_dir.clone(),
        env,
    }
    .render(platform)
}

/// The program the installed service unit of ours for `data_dir` runs
/// (nothing is run; the file is only read), by the unit `env` looks at. For a
/// check about the program the connector really runs, not the one asking.
#[must_use]
pub fn unit_program<R: Runner>(env: &Env<'_, R>, data_dir: &Path) -> Option<PathBuf> {
    let (_, text) = our_unit(env, data_dir).ok()?;
    recorded_spec(&text, env.platform).map(|spec| spec.exe)
}

/// [`unit_program`] for this user's own service unit.
#[must_use]
pub fn installed_program(data_dir: &Path) -> Option<PathBuf> {
    let mut runner = SystemRunner;
    let env = Env {
        platform: Platform::current().ok()?,
        home: batonly_relay_client::device_dir::home_dir()?,
        xdg_config_home: std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
        runner: &mut runner,
        log: Vec::new(),
    };
    unit_program(&env, data_dir)
}

/// The `PATH` the installed service unit of ours for `data_dir` gives the
/// connector (launchd, systemd): where its start looks up a bare `hermes`
/// (#1342). Nothing is run; the file is only read. `None` with no such
/// unit, and on Windows, where a sign-in task has no environment of its
/// own: it gets the user's.
#[must_use]
pub fn installed_path(data_dir: &Path) -> Option<String> {
    let mut runner = SystemRunner;
    let env = Env {
        platform: Platform::current().ok()?,
        home: batonly_relay_client::device_dir::home_dir()?,
        xdg_config_home: std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
        runner: &mut runner,
        log: Vec::new(),
    };
    unit_path_var(&env, data_dir)
}

/// [`installed_path`] by the unit `env` looks at: the `PATH` the unit of
/// ours for `data_dir` records, as written. `None` with no such unit, one
/// written by something else or for another folder, and on Windows.
#[must_use]
pub fn unit_path_var<R: Runner>(env: &Env<'_, R>, data_dir: &Path) -> Option<String> {
    let (_, text) = our_unit(env, data_dir).ok()?;
    recorded_spec(&text, env.platform)?
        .env
        .into_iter()
        .find_map(|(k, v)| (k == "PATH").then_some(v))
}

/// A unit's program arguments and environment.
type UnitFields = (Vec<String>, Vec<(String, String)>);

/// `ProgramArguments` and `EnvironmentVariables` of a plist in the shape
/// [`ServiceSpec::launchd_plist`] writes.
fn plist_fields(text: &str) -> Option<UnitFields> {
    let mut lines = text.lines();
    lines
        .by_ref()
        .find(|l| *l == "  <key>ProgramArguments</key>")?;
    if lines.next()? != "  <array>" {
        return None;
    }
    let mut args = Vec::new();
    loop {
        let l = lines.next()?;
        if l == "  </array>" {
            break;
        }
        args.push(unxml(
            l.strip_prefix("    <string>")?.strip_suffix("</string>")?,
        ));
    }
    if lines.next()? != "  <key>EnvironmentVariables</key>" || lines.next()? != "  <dict>" {
        return None;
    }
    let mut env = Vec::new();
    loop {
        let l = lines.next()?;
        if l == "  </dict>" {
            break;
        }
        let k = unxml(l.strip_prefix("    <key>")?.strip_suffix("</key>")?);
        let v = lines.next()?;
        let v = unxml(v.strip_prefix("    <string>")?.strip_suffix("</string>")?);
        env.push((k, v));
    }
    Some((args, env))
}

/// `ExecStart` and `Environment` of a unit in the shape
/// [`ServiceSpec::systemd_unit`] writes.
fn unit_fields(text: &str) -> Option<UnitFields> {
    let args = sd_words(
        text.lines().find_map(|l| l.strip_prefix("ExecStart="))?,
        true,
    )?;
    let mut env = Vec::new();
    for l in text.lines().filter_map(|l| l.strip_prefix("Environment=")) {
        let w = sd_words(l, false)?;
        let [one] = w.as_slice() else {
            return None;
        };
        let (k, v) = one.split_once('=')?;
        env.push((k.to_owned(), v.to_owned()));
    }
    Some((args, env))
}

/// The words [`sd_quote`] wrote, separated by spaces; `exec` as there.
fn sd_words(s: &str, exec: bool) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut chars = s.chars();
    loop {
        match chars.next() {
            None => return Some(out),
            Some(' ') => continue,
            Some('"') => {}
            Some(_) => return None,
        }
        let mut w = String::new();
        loop {
            match chars.next()? {
                '"' => break,
                '\\' => w.push(chars.next()?),
                '%' => {
                    if chars.next()? != '%' {
                        return None;
                    }
                    w.push('%');
                }
                '$' if exec => {
                    if chars.next()? != '$' {
                        return None;
                    }
                    w.push('$');
                }
                c => w.push(c),
            }
        }
        out.push(w);
    }
}

/// [`xml`] undone.
fn unxml(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// The in-process half of [`OpLock`].
static SERVICE_OP: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    SERVICE_OP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `ActiveState` of a unit that is not running and not on its way.
fn systemd_stopped(state: &str) -> bool {
    state.is_empty() || state == "inactive" || state == "failed"
}

/// `ActiveState` of a running unit.
fn systemd_running(state: &str) -> bool {
    state == "active"
}

/// Start the installed service for `data_dir`. Running already: nothing
/// to do ([`Action::AlreadyRunning`]); a running service keeps the unit
/// it was started with ([`restart`] picks up a changed one).
///
/// launchd: every loaded copy that is not running (after a clean exit, or
/// waiting to be restarted) is booted out first, waiting as [`stop`]
/// does, so the job is loaded from the unit file as it is now; then it is
/// loaded as `install` loads it (`enable`, `bootstrap` into `gui/<uid>`,
/// else `user/<uid>`). systemd: `systemctl --user daemon-reload`, as
/// `install` does, so a unit `install --no-start` wrote or changed is the
/// one started, then `systemctl --user enable` and `start`: a unit the app
/// switched off ([`disable`]) starts at the next login again (C52).
///
/// Blocking: it can take 65 s (launchd: a loaded copy to boot out) and
/// more while the service manager works; never call it on a UI thread.
/// Calls in one process run one at a time; another process is not
/// waited for (see [`stop`]).
///
/// # Errors
///
/// No unit ([`ServiceErrorCode::NotInstalled`]), a unit that is not ours or
/// serves another data directory, one that was changed
/// ([`ServiceErrorCode::UnitChanged`]) or is not safe to load
/// ([`ServiceErrorCode::UnitUnsafe`]), root, or a command that failed.
pub fn start<R: Runner>(env: &mut Env<'_, R>, data_dir: &Path) -> Result<Action, ServiceError> {
    if env.platform == Platform::Windows {
        note_press(data_dir);
        return windows::start(env, data_dir);
    }
    let uid = env.uid("start")?;
    clear_keychain_denied(data_dir)?;
    let _lock = lock_op(env, data_dir, false)?;
    upgrade_098_unit(env, data_dir)?;
    loadable_unit(env, data_dir)?;
    match env.platform {
        Platform::Windows => return Err(not_here()),
        Platform::Launchd => {
            let jobs = env.launchd_jobs(&uid)?;
            if let Some((t, _)) = jobs.iter().find(|j| j.1) {
                env.say(format!("The connector service is already running ({t})."));
                return Ok(Action::AlreadyRunning);
            }
            env.launchd_reload(&uid, data_dir, &jobs)?;
        }
        Platform::Systemd => {
            let state = env.systemd_state()?;
            if systemd_running(&state) {
                env.say("The connector service is already running.");
                return Ok(Action::AlreadyRunning);
            }
            env.systemd_reload_checked(data_dir)?;
            // Switched on as well, as launchd's start does: a start after
            // the app turned sharing off keeps it on at the next login (C52).
            env.must(&Env::<R>::systemctl(&["enable", SYSTEMD_UNIT]))?;
            env.must(&Env::<R>::systemctl(&["start", SYSTEMD_UNIT]))?;
        }
    }
    env.say("Started the connector service.");
    Ok(Action::Started)
}

/// Stop the installed service for `data_dir` and wait (up to 65 s, past
/// the units' 60 s stop grace) until it no longer runs. Not running:
/// nothing to do ([`Action::AlreadyStopped`]).
///
/// It stays stopped until [`start`], or until the service manager starts
/// it again as the installed service it still is: on macOS at the user's
/// next login (launchd loads every `LaunchAgent` then, `RunAtLoad`); on
/// Linux when the user's systemd manager starts (a login with no other
/// session of that user, or boot with lingering on), which starts the
/// enabled unit. The unit stays installed and is not changed; to keep it
/// off, [`uninstall`] it.
///
/// launchd: `launchctl bootout` from every domain it is loaded in: the
/// job is unloaded, so `KeepAlive` cannot start it again. systemd:
/// `systemctl --user stop`; `Restart=on-failure` does not apply to a
/// stop that was asked for.
///
/// Blocking: up to 65 s of waiting, plus the commands; never call it on a
/// UI thread. Calls of [`install`], [`uninstall`], [`start`], [`stop`] and
/// [`restart`] in one process run one at a time; two processes (the app
/// and the CLI) are not serialized, so the second may find the first's
/// result ([`Action::AlreadyStopped`] and the like).
///
/// Only the unit's marker is checked: stopping loads nothing.
///
/// # Errors
///
/// No unit, a unit that is not ours or serves another data directory, a
/// command that failed, or a service still stopping after the wait
/// (`service_manager_failed`, status `still_stopping`).
pub fn stop<R: Runner>(env: &mut Env<'_, R>, data_dir: &Path) -> Result<Action, ServiceError> {
    if env.platform == Platform::Windows {
        return windows::stop(env, data_dir);
    }
    let uid = env.uid("stop")?;
    let _lock = lock_op(env, data_dir, false)?;
    // Only the marker: stopping loads nothing, and a changed unit is
    // still stopped.
    our_unit(env, data_dir)?;
    match env.platform {
        Platform::Windows => return Err(not_here()),
        Platform::Launchd => {
            let jobs = env.launchd_jobs(&uid)?;
            if jobs.is_empty() {
                env.say("The connector service is not running (not loaded); nothing to stop.");
                return Ok(Action::AlreadyStopped);
            }
            for (t, _) in &jobs {
                env.launchd_bootout(t)?;
            }
        }
        Platform::Systemd => {
            let state = env.systemd_state()?;
            if systemd_stopped(&state) {
                env.say("The connector service is not running; nothing to stop.");
                return Ok(Action::AlreadyStopped);
            }
            env.must(&Env::<R>::systemctl(&["stop", SYSTEMD_UNIT]))?;
            systemd_wait_stopped(env)?;
        }
    }
    env.say(
        "Stopped the connector service. It starts again with `batonly connector service start`, or when the service manager starts it (macOS: your next login; Linux: when your user manager starts, at a login with no other session or at boot with lingering on).",
    );
    Ok(Action::Stopped)
}

/// Poll until the unit is inactive or failed, for at most
/// [`BOOTOUT_WAIT_S`] seconds.
fn systemd_wait_stopped<R: Runner>(env: &mut Env<'_, R>) -> Result<(), ServiceError> {
    for _ in 0..BOOTOUT_WAIT_S {
        if systemd_stopped(&env.systemd_state()?) {
            return Ok(());
        }
        env.runner.sleep(std::time::Duration::from_secs(1));
    }
    Err(ServiceError::manager(
        "systemctl",
        "still_stopping",
        format!(
            "{SYSTEMD_UNIT} was still stopping after {BOOTOUT_WAIT_S} s; run this again in a moment"
        ),
    ))
}

/// Switch the service off for `data_dir` and stop it: it stays off, also
/// across logins and reboots, until [`enable`] (or [`install`] or
/// [`start`], which load it again). Not running: only the switch is set.
///
/// macOS: `launchctl disable` for the job in the GUI and the background
/// domain, then a `bootout` from every domain it is loaded in, waiting as
/// [`stop`] does. Linux (C52, #1523): `systemctl --user disable --now`,
/// then the same wait. The unit file is not changed. Windows: its
/// sign-in task is switched off ([`windows::disable`]).
///
/// Blocking: up to 65 s; never call it on a UI thread. Root is refused
/// first; the unit's marker is checked as for [`stop`].
///
/// # Errors
///
/// As [`stop`].
pub fn disable<R: Runner>(env: &mut Env<'_, R>, data_dir: &Path) -> Result<Action, ServiceError> {
    if env.platform == Platform::Windows {
        return windows::disable(env, data_dir);
    }
    let uid = env.uid("turn off")?;
    let _lock = lock_op(env, data_dir, false)?;
    our_unit(env, data_dir)?;
    if env.platform == Platform::Systemd {
        // Switched off and stopped in one call, then waited for as `stop`
        // waits: it no longer starts at a login (C52, #1523).
        env.must(&Env::<R>::systemctl(&["disable", "--now", SYSTEMD_UNIT]))?;
        systemd_wait_stopped(env)?;
        env.say(
            "Switched the connector service off and stopped it. It stays off, also after a login, until it is switched on again.",
        );
        return Ok(Action::Disabled);
    }
    let jobs = env.launchd_jobs(&uid)?;
    // Disabled first, so no login between the two loads it again.
    env.launchd_set_enabled(&uid, false)?;
    for (t, _) in &jobs {
        env.launchd_bootout(t)?;
    }
    env.say(
        "Switched the connector service off and stopped it. It stays off, also after a login, until it is switched on again.",
    );
    Ok(Action::Disabled)
}

/// Switch the service on again for `data_dir` and start it, as [`start`]
/// does (the unit is checked first, a loaded copy that is not running is
/// replaced): the job's switch is cleared in both domains whether or not
/// it was off. Already running: the switch is cleared and nothing else is
/// done ([`Action::AlreadyRunning`]).
///
/// Linux: the unit is reloaded and checked as [`start`] does, then
/// `systemctl --user enable`, then `start` unless it runs already.
///
/// Blocking: as [`start`].
///
/// # Errors
///
/// As [`start`].
pub fn enable<R: Runner>(env: &mut Env<'_, R>, data_dir: &Path) -> Result<Action, ServiceError> {
    if env.platform == Platform::Windows {
        note_press(data_dir);
        return windows::enable(env, data_dir);
    }
    let uid = env.uid("turn on")?;
    clear_keychain_denied(data_dir)?;
    let _lock = lock_op(env, data_dir, false)?;
    loadable_unit(env, data_dir)?;
    if env.platform == Platform::Systemd {
        env.systemd_reload_checked(data_dir)?;
        env.must(&Env::<R>::systemctl(&["enable", SYSTEMD_UNIT]))?;
        if systemd_running(&env.systemd_state()?) {
            env.say("The connector service is already running.");
            return Ok(Action::AlreadyRunning);
        }
        env.must(&Env::<R>::systemctl(&["start", SYSTEMD_UNIT]))?;
        env.say("Switched the connector service on and started it.");
        return Ok(Action::Enabled);
    }
    env.launchd_set_enabled(&uid, true)?;
    let jobs = env.launchd_jobs(&uid)?;
    if let Some((t, _)) = jobs.iter().find(|j| j.1) {
        env.say(format!("The connector service is already running ({t})."));
        return Ok(Action::AlreadyRunning);
    }
    env.launchd_reload(&uid, data_dir, &jobs)?;
    env.say("Switched the connector service on and started it.");
    Ok(Action::Enabled)
}

/// Whether `exe` is inside a Trash: the user's (`<home>/.Trash`) or a
/// volume's (`.Trashes`). Any `.Trashes` folder in the path counts, also one
/// somebody made by hand: the effect is only that the program's own
/// `LaunchAgent` is removed ([`leave_if_trashed`]), never any data.
#[must_use]
pub fn in_trash(exe: &Path, home: &Path) -> bool {
    exe.starts_with(home.join(".Trash"))
        || exe
            .components()
            .any(|c| c.as_os_str() == std::ffi::OsStr::new(".Trashes"))
}

/// The Trash guard (G16): a connector whose program (`exe`) is in the
/// Trash (the person dragged the app away) removes its own `LaunchAgent`, so
/// it does not start again at every login, and says so; the caller then
/// exits. Only a unit that is ours for `data_dir` is touched, and only on
/// macOS. Returns whether `exe` was in the Trash (the unit is then gone or
/// was never there). The unit file goes first, then the job is booted out
/// of every domain without waiting: it is this very process, which the
/// service manager then ends.
///
/// # Errors
///
/// Root, or a command that failed.
pub fn leave_if_trashed<R: Runner>(
    env: &mut Env<'_, R>,
    data_dir: &Path,
    exe: &Path,
) -> Result<bool, ServiceError> {
    if env.platform != Platform::Launchd || !in_trash(exe, &env.home) {
        return Ok(false);
    }
    remove_own_unit(env, data_dir, exe, None, "The program is in the Trash")?;
    Ok(true)
}

/// The app bundle (`Something.app`) that holds `exe`, if it is inside one.
#[must_use]
pub fn app_bundle_of(exe: &Path) -> Option<PathBuf> {
    exe.ancestors()
        .find(|a| a.extension().is_some_and(|e| e == "app"))
        .map(Path::to_owned)
}

/// The environment entry that binds a unit to the installed copy of its
/// program (G16): the program file's identity when the app wrote the unit.
/// A unit without it (set up from the terminal) is never touched by the
/// checks below.
pub const BOUND_ENV: &str = "BATONLY_BOUND_PROGRAM";

/// The identity of the program file at `path` (inode, size and modification
/// time; not the device number, which macOS can number differently after a
/// reboot): the same file the unit was written for, not another one at the
/// same path (the app was dragged to the Trash and installed again). A
/// restore from the Trash keeps it; a reinstall, a Time Machine restore or a
/// disk clone does not. `None` when it is not there, or off Unix.
#[must_use]
pub fn program_identity(path: &Path) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let m = std::fs::metadata(path).ok()?;
        m.is_file()
            .then(|| format!("{}:{}:{}", m.ino(), m.len(), m.mtime()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

impl ServiceSpec {
    /// The same spec bound to the program file as it is now
    /// ([`BOUND_ENV`]); unchanged when the file has no identity.
    ///
    /// # Errors
    ///
    /// As [`ServiceSpec::new`].
    pub fn bound_to_program(self) -> Result<Self, ServiceError> {
        self.bound_when(cfg!(target_os = "macos"))
    }

    /// [`Self::bound_to_program`] where the binding is wanted (`wanted`
    /// false: macOS only, because only there is the unit cleaned up when the
    /// binding no longer fits; Linux stays command-line only and Windows has
    /// none until its service lands). The program's real path is recorded,
    /// so a link on `PATH` is not what the connector later compares.
    ///
    /// # Errors
    ///
    /// As [`ServiceSpec::new`].
    pub fn bound_when(mut self, wanted: bool) -> Result<Self, ServiceError> {
        if !wanted {
            return Ok(self);
        }
        if let Ok(real) = self.exe.canonicalize() {
            self.exe = real;
        }
        let Some(id) = program_identity(&self.exe) else {
            return Ok(self);
        };
        let mut env: Vec<(String, String)> = self
            .env
            .into_iter()
            .filter(|(k, _)| k != BOUND_ENV)
            .collect();
        env.push((BOUND_ENV.to_owned(), id));
        Self::new(self.exe, self.data_dir, env)
    }
}

/// Whether `exe` is still the copy the unit was bound to: the same file, and
/// the app bundle around it (if it is in one) still there.
#[must_use]
pub fn program_is_bound(exe: &Path, bound: &str) -> bool {
    program_identity(exe).as_deref() == Some(bound) && app_bundle_of(exe).is_none_or(|b| b.exists())
}

/// The program and binding of the unit of ours for `data_dir` that the app
/// wrote (it carries [`BOUND_ENV`]); `None` for no unit, another folder's,
/// a foreign one, or one set up from the terminal.
#[must_use]
pub fn unit_binding<R: Runner>(env: &Env<'_, R>, data_dir: &Path) -> Option<(PathBuf, String)> {
    let (_, text) = our_unit(env, data_dir).ok()?;
    let spec = recorded_spec(&text, env.platform)?;
    let id = spec
        .env
        .iter()
        .find(|(k, _)| k == BOUND_ENV)
        .map(|(_, v)| v.clone())?;
    Some((spec.exe, id))
}

/// The program is not the copy the unit was bound to (G16): it is gone, or
/// another file stands at its path (the app was dragged to the Trash, and
/// installed again). The unit of ours that the app wrote for `data_dir` and
/// that runs `exe` is removed (switched off first) and its job booted out,
/// so sharing never returns by itself. A unit set up from the terminal, one
/// that runs another program and one for another folder are left alone.
/// Returns whether it removed the unit.
///
/// # Errors
///
/// Root, or a command that failed.
pub fn leave_if_unbound<R: Runner>(
    env: &mut Env<'_, R>,
    data_dir: &Path,
    exe: &Path,
) -> Result<bool, ServiceError> {
    if env.platform != Platform::Launchd {
        return Ok(false);
    }
    let Some((unit_exe, bound)) = unit_binding(env, data_dir) else {
        return Ok(false);
    };
    if unit_exe != exe || program_is_bound(exe, &bound) {
        return Ok(false);
    }
    remove_own_unit(
        env,
        data_dir,
        exe,
        Some(&bound),
        "The program is not the one this service was set up for",
    )
}

/// Remove the unit file of ours for `data_dir` that runs `exe`, switch the
/// job off and boot it out of every domain, without waiting (it may be this
/// very process, which the service manager then ends). A unit for another
/// data folder, or one that runs another program (a healthy install beside
/// an old copy), is left alone. Whether it removed one.
fn remove_own_unit<R: Runner>(
    env: &mut Env<'_, R>,
    data_dir: &Path,
    exe: &Path,
    expect_binding: Option<&str>,
    why: &str,
) -> Result<bool, ServiceError> {
    let uid = env.uid("remove")?;
    let _lock = lock_op(env, data_dir, false)?;
    let Ok((path, text)) = our_unit(env, data_dir) else {
        return Ok(false);
    };
    if recorded_spec(&text, env.platform).is_none_or(|spec| spec.exe != exe) {
        return Ok(false);
    }
    // Under the lock again: the unit may have been written anew for the
    // copy now installed since it was looked at (T-6).
    if let Some(bound) = expect_binding
        && unit_binding(env, data_dir).is_none_or(|(p, b)| p != exe || b != bound)
    {
        return Ok(false);
    }
    // Off first (so no login loads it again), then the file, then the job.
    let _ = env.launchd_set_enabled(&uid, false);
    std::fs::remove_file(&path).map_err(|e| ServiceError::io(&path, &e))?;
    env.say(format!(
        "{why}: removed {} so it does not start again at login.",
        path.display()
    ));
    for target in env.launchd_find(&uid)? {
        env.must(&Cmd::new("launchctl", &["bootout", &target]))?;
    }
    Ok(true)
}

/// Take the unit's job out of the service manager without touching the file,
/// the switch or the data (macOS: `bootout` from every domain it is loaded
/// in; nothing loaded is fine; Linux and Windows: nothing to do). For a unit
/// that is written again and must be read afresh at its next load. For an idle job:
/// it does not wait for a job to be gone, as [`stop`] does.
///
/// # Errors
///
/// Root, a unit that is not ours, or a command that failed.
pub fn unload<R: Runner>(env: &mut Env<'_, R>, data_dir: &Path) -> Result<(), ServiceError> {
    if env.platform == Platform::Windows {
        return windows::unload(env, data_dir);
    }
    let uid = env.uid("unload")?;
    let _lock = lock_op(env, data_dir, false)?;
    our_unit(env, data_dir)?;
    if env.platform != Platform::Launchd {
        return Ok(());
    }
    for target in env.launchd_find(&uid)? {
        env.must(&Cmd::new("launchctl", &["bootout", &target]))?;
    }
    Ok(())
}

/// What [`resume`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resumed {
    /// The old job was gone (or never loaded) and the unit was loaded and
    /// started again.
    Started,
    /// The person's switch is off (every system; Linux since C52): nothing was started and nothing
    /// was switched on. Not an error: sharing is off because they said so.
    SwitchedOff,
}

/// Bring a service back as it was, after an update that stopped it (or tried
/// to). Under the lock: a switch that is off is left off ([`Resumed::SwitchedOff`];
/// nothing runs, and `launchctl enable` is never run); otherwise every loaded
/// copy is taken out and waited for until none is loaded (a job still ending
/// is not counted as running), the unit is checked again, the switch is
/// looked at once more, and the unit is loaded. Only a load that was done is
/// [`Resumed::Started`].
///
/// Blocking: up to 65 s of waiting plus the commands; never call it on a UI
/// thread.
///
/// # Errors
///
/// As [`start`]; a job still loaded after the wait
/// (`service_manager_failed`, status `still_stopping`); a unit that is
/// refused or gone since ([`ServiceErrorCode::UnitUnsafe`],
/// [`ServiceErrorCode::UnitChanged`], [`ServiceErrorCode::NotInstalled`]):
/// waiting would not change those.
pub fn resume<R: Runner>(env: &mut Env<'_, R>, data_dir: &Path) -> Result<Resumed, ServiceError> {
    if env.platform == Platform::Windows {
        return windows::resume_after_stop(env, data_dir);
    }
    let uid = env.uid("resume")?;
    let _lock = lock_op(env, data_dir, false)?;
    loadable_unit(env, data_dir)?;
    match env.platform {
        Platform::Launchd => {
            if env.launchd_disabled(&uid)? {
                env.say("The connector service is switched off; leaving it off.");
                return Ok(Resumed::SwitchedOff);
            }
            env.launchd_wait_gone(&uid)?;
            let unit = loadable_unit(env, data_dir)?;
            // The wait can be long: the person's switch is asked again.
            if env.launchd_disabled(&uid)? {
                env.say("The connector service was switched off meanwhile; leaving it off.");
                return Ok(Resumed::SwitchedOff);
            }
            let (domain, headless) = env.launchd_domain(&uid)?;
            env.launchd_bootstrap(&domain, &unit.to_string_lossy(), headless)?;
        }
        Platform::Systemd => {
            if env.systemd_disabled()? {
                env.say("The connector service is switched off; leaving it off.");
                return Ok(Resumed::SwitchedOff);
            }
            env.systemd_reload_checked(data_dir)?;
            env.must(&Env::<R>::systemctl(&["start", SYSTEMD_UNIT]))?;
        }
        Platform::Windows => return Err(not_here()),
    }
    env.say("Started the connector service again.");
    Ok(Resumed::Started)
}

/// What [`stop_for_update`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateStop {
    /// The note is saved and the connector is seen to be gone.
    Stopped,
    /// The note could not be saved: nothing was stopped.
    NoteNotSaved,
}

/// Whether the note of a stop for an app update is still there (Windows
/// only): nothing has started the connector again since. Reads only.
#[must_use]
pub fn stopped_by_update<R: Runner>(env: &Env<'_, R>) -> bool {
    env.platform == Platform::Windows && windows::stopped_by_update(env)
}

/// Windows only: stop the sign-in task's connector for an app update,
/// leaving the installer to start it again ([`resume`] if no installer
/// runs after all, [`resume_left_by_update`] at the app's next start).
///
/// # Errors
///
/// As [`stop`]; `service_unsupported_os` elsewhere.
pub fn stop_for_update<R: Runner>(
    env: &mut Env<'_, R>,
    data_dir: &Path,
) -> Result<UpdateStop, ServiceError> {
    if env.platform != Platform::Windows {
        return Err(no_service_manager());
    }
    windows::stop_for_update(env, data_dir)
}

/// For the app's start: bring back, never switching it on, a connector that
/// [`stop_for_update`] stopped and nothing started again. `None` when there
/// is nothing to bring back (also: every other system).
///
/// # Errors
///
/// As [`resume`]. The note stays for the next start only when a later try may
/// succeed.
pub fn resume_left_by_update<R: Runner>(
    env: &mut Env<'_, R>,
    data_dir: &Path,
) -> Result<Option<Resumed>, ServiceError> {
    if env.platform != Platform::Windows {
        return Ok(None);
    }
    windows::resume_left_by_update(env, data_dir)
}

/// Whether sharing must not be called off: a connector holds the folder, or
/// (Windows) this account's program runs and may be about to start one.
pub fn runs_or_may_start<R: Runner>(env: &mut Env<'_, R>, data_dir: &Path) -> bool {
    if env.platform != Platform::Windows {
        return env.runner.connector_running(data_dir);
    }
    windows::runs_or_may_start(env, data_dir)
}

/// What can be told about this account's sharing without knowing a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MayShare {
    /// Its sign-in task is there, or its program runs.
    Yes,
    /// Neither.
    No,
    /// The account or the task list could not be read.
    Unknown,
}

/// [`MayShare`] when no folder can be named (Windows; `No` elsewhere, where
/// the unit names the folder).
pub fn may_be_sharing<R: Runner>(env: &mut Env<'_, R>) -> MayShare {
    if env.platform == Platform::Windows {
        windows::may_be_sharing(env)
    } else {
        MayShare::No
    }
}

/// The name of this account's sign-in task, for the dialogs: `None` off
/// Windows or when the account cannot be read.
pub fn sign_in_task_name<R: Runner>(env: &mut Env<'_, R>) -> Option<String> {
    if env.platform != Platform::Windows {
        return None;
    }
    env.runner.user().ok().map(|sid| windows::task_name(&sid))
}

/// The refusal where there is no service manager to ask (the answer of
/// [`Platform::current`] on Windows); for tests and callers that hold a
/// platform that is not there.
#[must_use]
pub fn no_service_manager() -> ServiceError {
    ServiceError::new(
        Code::UnsupportedOs,
        json!({"os": std::env::consts::OS}),
        "there is no service manager to ask here",
    )
}

/// The value launchd's `print-disabled` lists for `label`: `Some(true)`
/// for `disabled` (older systems print `true`), `Some(false)` for
/// `enabled`, `None` when it is not listed.
fn parse_print_disabled(text: &str, label: &str) -> Option<bool> {
    let quoted = format!("\"{label}\"");
    text.lines().find_map(|line| {
        let (k, v) = line.trim().split_once("=>")?;
        if k.trim() != quoted {
            return None;
        }
        match v.trim().trim_end_matches(';') {
            "disabled" | "true" => Some(true),
            "enabled" | "false" => Some(false),
            _ => None,
        }
    })
}

/// Stop the installed service for `data_dir` (as [`stop`], waiting) and
/// start it again from the unit file as it is now; not running, it is
/// started ([`Action::Started`]).
///
/// launchd: `bootout` from every domain (waiting), then `enable` and
/// `bootstrap` as `install` does. systemd: `daemon-reload`, then
/// `systemctl --user restart` (which systemd runs to the end itself; no
/// separate wait).
///
/// Blocking: 65 to 130 s at worst on launchd (the stop's wait, then the
/// load); never call it on a UI thread.
///
/// # Errors
///
/// As [`stop`] and [`start`].
pub fn restart<R: Runner>(env: &mut Env<'_, R>, data_dir: &Path) -> Result<Action, ServiceError> {
    if env.platform == Platform::Windows {
        note_press(data_dir);
        return windows::restart(env, data_dir);
    }
    let uid = env.uid("restart")?;
    clear_keychain_denied(data_dir)?;
    let _lock = lock_op(env, data_dir, false)?;
    upgrade_098_unit(env, data_dir)?;
    loadable_unit(env, data_dir)?;
    let was_running = match env.platform {
        Platform::Windows => return Err(not_here()),
        Platform::Launchd => {
            let jobs = env.launchd_jobs(&uid)?;
            env.launchd_reload(&uid, data_dir, &jobs)?;
            jobs.iter().any(|j| j.1)
        }
        Platform::Systemd => {
            let state = env.systemd_state()?;
            env.systemd_reload_checked(data_dir)?;
            env.must(&Env::<R>::systemctl(&["restart", SYSTEMD_UNIT]))?;
            !systemd_stopped(&state)
        }
    };
    if was_running {
        env.say("Restarted the connector service.");
        Ok(Action::Restarted)
    } else {
        env.say("Started the connector service (it was not running).");
        Ok(Action::Started)
    }
}

/// Why the service is not installed for a data directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NotInstalledReason {
    /// No unit file.
    Absent,
    /// A unit file batonly did not write (`install` refuses it).
    Foreign,
    /// batonly's unit for another data directory (`install` refuses it).
    OtherDataDir,
}

/// Why an installed unit would not be loaded ([`start`] refuses it): the
/// app offers "install again" for it, not "start".
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", content = "problem", rename_all = "snake_case")]
pub enum UnitProblem {
    /// Edited since `install` wrote it (`service_unit_changed`).
    Changed,
    /// Not safe to load (`service_unit_unsafe`), with its `problem` word.
    Unsafe(String),
}

/// Where the connector stands for one data directory: the states a
/// "can't connect" screen tells apart (#387 D4).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SetupState {
    /// Neither `connector.toml` nor `connector/tasks.sqlite`: `batonly
    /// connector init` first.
    NotSetUp,
    /// Set up, on a system with no service support (Windows): the
    /// connector runs in a terminal (`batonly connector run`).
    NoService,
    /// Set up, but no service unit for this data directory.
    NotInstalled {
        /// Which case.
        reason: NotInstalledReason,
    },
    /// The service unit for this data directory is installed.
    Installed {
        /// The service manager reports it running.
        running: bool,
        /// Set when [`start`] would refuse the unit.
        unit_problem: Option<UnitProblem>,
    },
    /// The unit is installed and switched off: by [`disable`], or on macOS
    /// by the person in Login Items (Linux: `UnitFileState=disabled`). Not running; it stays off, across
    /// logins, until [`enable`]. Not an error.
    Disabled {
        /// Set when [`enable`] would refuse the unit.
        unit_problem: Option<UnitProblem>,
    },
}

/// Whether a connector was set up in `data_dir`: its `connector.toml` or
/// its task store (`connector/tasks.sqlite`) exists, as
/// [`batonly_relay_client::device_dir::has_connector_state`] decides (a
/// connector run with `--config` kept elsewhere counts). A folder that
/// cannot be looked at is [`ServiceErrorCode::Io`], not "not set up".
fn is_set_up(data_dir: &Path) -> Result<bool, ServiceError> {
    batonly_relay_client::device_dir::has_connector_state(data_dir).map_err(|e| {
        ServiceError::new(
            Code::Io,
            json!({"path": data_dir.to_string_lossy()}),
            e.to_string(),
        )
    })
}

/// The [`SetupState`] of `data_dir` on this computer: set up or not first
/// (`connector.toml` or `connector/tasks.sqlite`, so `NotSetUp` needs no
/// service support), then
/// [`Platform::current`] (none: [`SetupState::NoService`]), then
/// [`state`] with the real service manager. `home` and
/// `xdg_config_home` locate the unit as for [`Env`].
///
/// Runs the service manager only to read the state of a unit that is ours
/// (`launchctl print`, `systemctl --user show`); it can block for as long
/// as those take, so not on a UI thread.
///
/// # Errors
///
/// As [`state`].
pub fn setup_state(
    data_dir: &Path,
    home: &Path,
    xdg_config_home: Option<&Path>,
) -> Result<SetupState, ServiceError> {
    setup_state_with(
        data_dir,
        Platform::current(),
        home,
        xdg_config_home,
        &mut SystemRunner,
    )
}

/// [`setup_state`] with the platform and runner given (tests).
fn setup_state_with<R: Runner>(
    data_dir: &Path,
    platform: Result<Platform, ServiceError>,
    home: &Path,
    xdg_config_home: Option<&Path>,
    runner: &mut R,
) -> Result<SetupState, ServiceError> {
    let abs = std::path::absolute(data_dir).map_err(|e| ServiceError::io(data_dir, &e))?;
    if !is_set_up(&abs)? {
        return Ok(SetupState::NotSetUp);
    }
    let platform = match platform {
        Ok(p) => p,
        Err(e) if e.code == Code::UnsupportedOs => return Ok(SetupState::NoService),
        Err(e) => return Err(e),
    };
    let mut env = Env {
        platform,
        home: home.to_path_buf(),
        xdg_config_home: xdg_config_home.map(Path::to_path_buf),
        runner,
        log: Vec::new(),
    };
    state(&mut env, &abs)
}

/// The [`SetupState`] of `data_dir` with `env`'s service manager, from
/// whether it is set up (`connector.toml` or `connector/tasks.sqlite`),
/// the unit file and [`status`]. Runs the service
/// manager only when the unit is ours for this data directory. A unit
/// that carries the marker but that [`start`] would refuse (changed, or
/// not safe to load) is `Installed` with its `unit_problem`.
///
/// A unit in the one known 0.9.8 format is upgraded in place first (as
/// [`start`] and [`restart`] do), so the desktop app's status/startable
/// check and its Start and Restart do not refuse it as changed after an
/// in-app update. Any other difference still reports `changed`.
///
/// # Errors
///
/// Root ([`ServiceErrorCode::RootRefused`], before anything is read), a
/// path that cannot be made absolute, a data folder that cannot be
/// looked at, a unit file that cannot be read, a command that cannot be
/// started, or the service manager's status query failing.
pub fn state<R: Runner>(env: &mut Env<'_, R>, data_dir: &Path) -> Result<SetupState, ServiceError> {
    let abs = std::path::absolute(data_dir).map_err(|e| ServiceError::io(data_dir, &e))?;
    if env.platform == Platform::Windows {
        return windows::state(env, &abs);
    }
    let uid = env.uid("check")?;
    if !is_set_up(&abs)? {
        return Ok(SetupState::NotSetUp);
    }
    let reason = match our_unit(env, &abs) {
        Ok(_) => None,
        Err(e) => match e.code {
            Code::NotInstalled => Some(NotInstalledReason::Absent),
            Code::UnitForeign => Some(NotInstalledReason::Foreign),
            Code::UnitOtherDataDir => Some(NotInstalledReason::OtherDataDir),
            _ => return Err(e),
        },
    };
    if let Some(reason) = reason {
        return Ok(SetupState::NotInstalled { reason });
    }
    upgrade_098_unit(env, &abs)?;
    let unit_problem = match loadable_unit(env, &abs) {
        Ok(_) => None,
        Err(e) if e.code == Code::UnitChanged => Some(UnitProblem::Changed),
        Err(e) if e.code == Code::UnitUnsafe => Some(UnitProblem::Unsafe(
            e.params["problem"].as_str().unwrap_or_default().to_owned(),
        )),
        Err(e) => return Err(e),
    };
    let s = status(env)?;
    if let Some(e) = s.error {
        let tool = match env.platform {
            Platform::Windows => return Err(not_here()),
            Platform::Launchd => "launchctl",
            Platform::Systemd => "systemctl",
        };
        return Err(ServiceError::manager(tool, "failed", e));
    }
    // Switched off (and not running): told apart from merely stopped.
    // Only asked of a job that is not running.
    let switched_off = !s.running()
        && match env.platform {
            Platform::Launchd => env.launchd_disabled(&uid)?,
            Platform::Systemd => env.systemd_disabled()?,
            Platform::Windows => false,
        };
    if switched_off {
        return Ok(SetupState::Disabled { unit_problem });
    }
    Ok(SetupState::Installed {
        running: s.running(),
        unit_problem,
    })
}

/// A [`ServiceErrorCode::Io`] refusal of a log path.
fn log_refused(p: &Path, what: &str) -> ServiceError {
    ServiceError::new(
        Code::Io,
        json!({"path": p.to_string_lossy()}),
        format!("{} {what}", p.display()),
    )
}

/// The log file opened for [`log_tail`]: `connector`, then `logs` in it,
/// then the file in that, each opened without following a link (so no
/// link can be swapped in between a check and the open), the file without
/// waiting (a pipe in its place does not block). `None`: no such folder
/// or file.
#[cfg(unix)]
fn open_log(data_dir: &Path) -> Result<Option<std::fs::File>, ServiceError> {
    use rustix::fs::{CWD, Mode, OFlags, openat};
    let connector = daemon::connector_dir(data_dir);
    let logs = connector.join("logs");
    let path = log_path(data_dir);
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let refused = |p: &Path| {
        if std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) {
            log_refused(p, "is a link")
        } else {
            log_refused(p, "is not a folder")
        }
    };
    let dir = match openat(CWD, &connector, flags | OFlags::DIRECTORY, Mode::empty()) {
        Ok(fd) => fd,
        Err(e) if e == rustix::io::Errno::NOENT => return Ok(None),
        Err(e) if e == rustix::io::Errno::LOOP || e == rustix::io::Errno::NOTDIR => {
            return Err(refused(&connector));
        }
        Err(e) => return Err(ServiceError::io(&connector, &e.into())),
    };
    let dir = match openat(&dir, "logs", flags | OFlags::DIRECTORY, Mode::empty()) {
        Ok(fd) => fd,
        Err(e) if e == rustix::io::Errno::NOENT => return Ok(None),
        Err(e) if e == rustix::io::Errno::LOOP || e == rustix::io::Errno::NOTDIR => {
            return Err(refused(&logs));
        }
        Err(e) => return Err(ServiceError::io(&logs, &e.into())),
    };
    match openat(
        &dir,
        "connector.log",
        flags | OFlags::NONBLOCK,
        Mode::empty(),
    ) {
        Ok(fd) => Ok(Some(std::fs::File::from(fd))),
        Err(e) if e == rustix::io::Errno::NOENT => Ok(None),
        Err(e) if e == rustix::io::Errno::LOOP => Err(log_refused(&path, "is a link")),
        Err(e) => Err(ServiceError::io(&path, &e.into())),
    }
}

/// [`open_log`] on Windows: the folders must not be links (checked before
/// the open, so not proof against a swap in between), and the file is
/// opened as itself, not as what a link points to
/// (`FILE_FLAG_OPEN_REPARSE_POINT`), so a link is then refused as not a
/// plain file.
#[cfg(not(unix))]
fn open_log(data_dir: &Path) -> Result<Option<std::fs::File>, ServiceError> {
    let connector = daemon::connector_dir(data_dir);
    for dir in [connector.clone(), connector.join("logs")] {
        match std::fs::symlink_metadata(&dir) {
            Ok(m) if m.file_type().is_symlink() => return Err(log_refused(&dir, "is a link")),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(ServiceError::io(&dir, &e)),
        }
    }
    let path = log_path(data_dir);
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(windows)]
    {
        /// Open a link itself, not its target.
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        std::os::windows::fs::OpenOptionsExt::custom_flags(&mut o, FILE_FLAG_OPEN_REPARSE_POINT);
    }
    match o.open(&path) {
        Ok(f) => Ok(Some(f)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ServiceError::io(&path, &e)),
    }
}

/// The most bytes [`log_tail`] reads and returns.
pub const LOG_TAIL_MAX_BYTES: usize = 8 * 1024;

/// The last lines of the service's log (`connector/logs/connector.log`,
/// [`log_path`]): at most `max_lines` and [`LOG_TAIL_MAX_BYTES`], read
/// from the end of the file without loading the rest. Each line is
/// written as the log writer writes a file line
/// ([`batonly_core::log::file_line`]: control characters as escapes, at
/// most 1 KiB), so no byte of the file reaches a terminal or a screen
/// unescaped. No file yet: no lines.
///
/// The window read starts at a line start when it can: a line cut by the
/// start of the window is dropped. A window with no line break in it (one
/// line longer than the window) is returned as one line: the end of that
/// line, cut by the log writer's rule.
///
/// The folders and the file are opened without following a link
/// ([`open_log`]; on Windows the folders are checked before the open), the
/// file without waiting on Unix (a pipe in its place cannot block), and it
/// must be a plain file.
///
/// The lines escape control and bidirectional characters, not `<` or
/// `&`: show them as plain text, never as markup.
///
/// # Errors
///
/// The file or a folder is a link, the file is not a plain file, or it
/// cannot be read ([`ServiceErrorCode::Io`]).
pub fn log_tail(data_dir: &Path, max_lines: usize) -> Result<Vec<String>, ServiceError> {
    use std::io::{Read as _, Seek as _};
    let path = log_path(data_dir);
    let Some(mut f) = open_log(data_dir)? else {
        return Ok(Vec::new());
    };
    let meta = f.metadata().map_err(|e| ServiceError::io(&path, &e))?;
    if !meta.file_type().is_file() {
        return Err(log_refused(&path, "is not a plain file"));
    }
    if max_lines == 0 {
        return Ok(Vec::new());
    }
    // One byte before the window too, to see whether it starts a line.
    let want = LOG_TAIL_MAX_BYTES as u64 + 1;
    let from = meta.len().saturating_sub(want);
    let mut buf = Vec::with_capacity(LOG_TAIL_MAX_BYTES + 1);
    f.seek(std::io::SeekFrom::Start(from))
        .and_then(|_| f.take(want).read_to_end(&mut buf))
        .map_err(|e| ServiceError::io(&path, &e))?;
    let mut bytes = &buf[..];
    if buf.len() as u64 == want {
        // `bytes[0]` is the byte before the window: a line break there
        // means the window starts a line; otherwise drop the cut line,
        // unless it is all there is.
        bytes = match bytes.iter().position(|&b| b == b'\n') {
            Some(i) => &bytes[i + 1..],
            None => &bytes[1..],
        };
    }
    let text = String::from_utf8_lossy(bytes);
    let all: Vec<&str> = text.lines().collect();
    // Newest first, so escapes (which make a line longer) cost the oldest
    // lines, not the newest.
    let mut lines = Vec::new();
    let mut total = 0;
    for l in all.iter().rev().take(max_lines) {
        let l = batonly_core::log::file_line(l);
        total += l.len() + 1;
        if total > LOG_TAIL_MAX_BYTES {
            break;
        }
        lines.push(l);
    }
    lines.reverse();
    Ok(lines)
}

/// The service's state.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Status {
    /// The unit file.
    pub unit: PathBuf,
    /// `none`, `batonly` or `foreign`.
    pub installed: &'static str,
    /// The data directory the unit serves.
    pub data_dir: Option<String>,
    /// Loaded into the service manager.
    pub loaded: bool,
    /// The manager's state word (`running`, `active`, ...).
    pub state: Option<String>,
    /// The connector's process ID.
    pub pid: Option<u32>,
    /// The last exit status the manager saw.
    pub last_exit: Option<String>,
    /// The log file.
    pub log: Option<PathBuf>,
    /// Why the service manager could not be asked.
    pub error: Option<String>,
    /// launchd: each domain the job is loaded in, with its own state. More
    /// than one means two copies (one of them failing on the data
    /// directory's lock); `install` or `uninstall` clears that up.
    pub domains: Vec<DomainStatus>,
    /// Starter key variables the unit still sets although `[starter]` now
    /// reads its key from a file (12Q-B-02): the unit holds a key in clear.
    /// Names only.
    pub starter_key_in_unit: Vec<String>,
    /// The same for the model key (Hermes `[runtime.model]`, G3): variables
    /// the unit still sets although the config reads the key from
    /// `api_key_file` (a person who moved from the variable to the file and
    /// did not install again). Names only.
    pub model_key_in_unit: Vec<String>,
}

impl Status {
    fn blank(unit: PathBuf) -> Self {
        Self {
            unit,
            installed: "none",
            data_dir: None,
            loaded: false,
            state: None,
            pid: None,
            last_exit: None,
            log: None,
            error: None,
            domains: Vec::new(),
            starter_key_in_unit: Vec::new(),
            model_key_in_unit: Vec::new(),
        }
    }

    /// The connector runs: launchd's state `running` in a domain it is
    /// loaded in, or systemd's `ActiveState` `active`.
    #[must_use]
    pub fn running(&self) -> bool {
        if self.domains.is_empty() {
            self.state
                .as_deref()
                .is_some_and(|st| st == "active" || st.starts_with("active ("))
        } else {
            self.domains
                .iter()
                .any(|d| d.state.as_deref() == Some("running"))
        }
    }
}

/// The names of the environment variables a unit sets, read the way the
/// unit is written (not a search of its text: `KeepAlive` is not a variable).
/// Empty when the text is not in the shape `install` writes.
fn unit_env_names(unit: &str) -> Vec<String> {
    plist_fields(unit)
        .or_else(|| unit_fields(unit))
        .map(|(_, env)| env.into_iter().map(|(k, _)| k).collect())
        .unwrap_or_default()
}

/// Variables every unit sets or the runtime uses: never a model key's name
/// (a config naming one as `api_key_env` would make every unit refused).
const RESERVED_ENV: &[&str] = &["PATH", "HOME", "BATONLY_DATA_DIR", "BATONLY_BOUND_PROGRAM"];

/// Whether `name` can be an environment variable's name (letters, digits and
/// `_`, not starting with a digit): the rule `[starter] api_key_env` has.
fn is_env_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The variables of `candidates` the unit text `unit` sets, compared by exact
/// name.
fn names_in_unit(unit: &str, candidates: Vec<String>) -> Vec<String> {
    let parsed = plist_fields(unit).or_else(|| unit_fields(unit)).is_some();
    let set = unit_env_names(unit);
    // A unit not in the shape `install` writes (edited, or written by another
    // build) is not loaded (`service_unit_changed`), but the key in it is
    // still named: its lines are matched by the whole name.
    let in_lines = |n: &str| {
        let eq = format!("{n}=");
        unit.lines().any(|l| {
            let l = l.trim();
            l.contains(&format!("<key>{n}</key>"))
                || l.strip_prefix("Environment=").is_some_and(|v| {
                    v.split_whitespace()
                        .any(|w| w.trim_matches('"').starts_with(&eq))
                })
        })
    };
    let mut found: Vec<String> = candidates
        .into_iter()
        .filter(|n| is_env_name(n) && !RESERVED_ENV.contains(&n.as_str()))
        .filter(|n| if parsed { set.contains(n) } else { in_lines(n) })
        .collect();
    found.dedup();
    found
}

/// The names of starter key variables the unit text `unit` still carries
/// when the config in `data_dir` reads the key from a file: the documented
/// default name and the one `api_key_env` still names.
fn starter_vars_in_unit(unit: &str, data_dir: &Path) -> Vec<String> {
    let Ok(cfg) = daemon::ConnectorConfig::load(&daemon::config_path(data_dir)) else {
        return Vec::new();
    };
    let Some(s) = cfg.starter.filter(|s| s.api_key_file.is_some()) else {
        return Vec::new();
    };
    let mut names = vec![crate::starter::DEFAULT_KEY_ENV.to_owned()];
    names.extend(s.api_key_env);
    names_in_unit(unit, names)
}

/// The variables a model key could have been copied into a unit as, when the
/// model reads its key from a file: the documented name and the one
/// `api_key_env` names. Empty when no key file is set (the variable is then
/// the key's source and the unit is right to carry it).
fn model_key_names(cfg: &daemon::ConnectorConfig) -> Vec<String> {
    let Some(m) = cfg.runtime_model().filter(|m| m.api_key_file.is_some()) else {
        return Vec::new();
    };
    // The documented name is looked for whatever the config says: the app's
    // key setup keeps the `api_key_env` line, but a config edited by hand
    // may not name the variable an older unit copied.
    let mut names = vec![crate::starter::DEFAULT_MODEL_KEY_ENV.to_owned()];
    names.extend(m.api_key_env.clone());
    names
}

/// The model key variables the unit text `unit` still sets when the config in
/// `data_dir` reads the model key from a file (G3): by exact name, the
/// documented one whatever the config still says, and the one
/// `[runtime.model] api_key_env` names.
fn model_vars_in_unit(unit: &str, data_dir: &Path) -> Vec<String> {
    let Ok(cfg) = daemon::ConnectorConfig::load(&daemon::config_path(data_dir)) else {
        return Vec::new();
    };
    names_in_unit(unit, model_key_names(&cfg))
}

/// The warning for `--env <var>` naming a model key variable while
/// `api_key_file` is set (G3): the value would be copied into the unit,
/// where nothing reads it.
fn model_env_warning(cfg: &daemon::ConnectorConfig, vars: &[String]) -> Option<String> {
    let names = model_key_names(cfg);
    let k = vars.iter().find(|k| names.contains(k))?;
    Some(format!(
        "--env {k} copies the model key into the service file in clear, but connector.toml reads it from api_key_file: leave --env {k} out"
    ))
}

/// Whether the installed unit (if any) of the data folder `data_dir` still
/// sets a model key variable although its config reads the key from a file
/// (G3): the state the app's key setup can leave behind. Reads only; false
/// when there is no unit of ours for that folder.
#[must_use]
pub fn model_key_in_installed_unit(
    platform: Platform,
    home: &Path,
    xdg_config_home: Option<&Path>,
    data_dir: &Path,
) -> bool {
    let Ok(Some(text)) = read_if_exists(&unit_path(platform, home, xdg_config_home)) else {
        return false;
    };
    marker_data_dir(&text).is_some_and(|d| {
        let same = std::path::absolute(Path::new(&d))
            .is_ok_and(|a| std::path::absolute(data_dir).is_ok_and(|b| a == b));
        same && !model_vars_in_unit(&text, data_dir).is_empty()
    })
}

/// The job in one launchd domain.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DomainStatus {
    /// `gui/<uid>/ai.batonly.connector` or `user/<uid>/...`.
    pub target: String,
    /// launchd's state word.
    pub state: Option<String>,
    /// The process ID.
    pub pid: Option<u32>,
    /// The last exit status.
    pub last_exit: Option<String>,
}

/// Look up the service.
///
/// # Errors
///
/// The unit file cannot be read, or a command cannot be started.
pub fn status<R: Runner>(env: &mut Env<'_, R>) -> Result<Status, ServiceError> {
    if env.platform == Platform::Windows {
        return windows::status(env);
    }
    let uid = env.uid("check")?;
    let unit = env.unit();
    let current = read_if_exists(&unit)?;
    let data_dir = current.as_deref().and_then(marker_data_dir);
    let installed = match (&current, &data_dir) {
        (None, _) => "none",
        (Some(_), Some(_)) => "batonly",
        (Some(_), None) => "foreign",
    };
    let starter_key_in_unit = current
        .as_deref()
        .zip(data_dir.as_deref())
        .map(|(u, d)| starter_vars_in_unit(u, Path::new(d)))
        .unwrap_or_default();
    let model_key_in_unit = current
        .as_deref()
        .zip(data_dir.as_deref())
        .map(|(u, d)| model_vars_in_unit(u, Path::new(d)))
        .unwrap_or_default();
    let mut s = Status {
        unit,
        installed,
        starter_key_in_unit,
        model_key_in_unit,
        log: data_dir.as_deref().map(|d| log_path(Path::new(d))),
        data_dir,
        loaded: false,
        state: None,
        pid: None,
        last_exit: None,
        error: None,
        domains: Vec::new(),
    };
    if current.is_none() {
        return Ok(s);
    }
    match env.platform {
        Platform::Windows => return Err(not_here()),
        Platform::Launchd => {
            for target in env.launchd_find(&uid)? {
                let out = env.run(&Cmd::new("launchctl", &["print", &target]))?;
                if !out.ok {
                    continue;
                }
                let mut one = s.clone();
                parse_launchctl_print(&out.text, &mut one);
                if !s.loaded {
                    // The first (GUI) copy is the headline.
                    s.loaded = true;
                    s.state.clone_from(&one.state);
                    s.pid = one.pid;
                    s.last_exit.clone_from(&one.last_exit);
                }
                s.domains.push(DomainStatus {
                    target,
                    state: one.state,
                    pid: one.pid,
                    last_exit: one.last_exit,
                });
            }
        }
        Platform::Systemd => {
            let out = env.run(&Env::<R>::systemctl(&[
                "show",
                SYSTEMD_UNIT,
                "--property=LoadState,ActiveState,SubState,MainPID,ExecMainStatus",
            ]))?;
            if out.ok {
                parse_systemctl_show(&out.text, &mut s);
            } else {
                s.error = Some(format!(
                    "`systemctl --user show` failed: {}",
                    out.text.trim()
                ));
            }
        }
    }
    Ok(s)
}

/// Read `state`, `pid` and `last exit code` from `launchctl print`.
pub fn parse_launchctl_print(text: &str, s: &mut Status) {
    for line in text.lines() {
        let Some((k, v)) = line.split_once(" = ") else {
            continue;
        };
        // Only the service's own top-level fields (one tab deep).
        if !line.starts_with('\t') || line.starts_with("\t\t") {
            continue;
        }
        match k.trim() {
            "state" => s.state = Some(v.trim().to_owned()),
            "pid" => s.pid = v.trim().parse().ok(),
            "last exit code" => s.last_exit = Some(v.trim().to_owned()),
            _ => {}
        }
    }
}

/// Read `systemctl show --property=...` output.
pub fn parse_systemctl_show(text: &str, s: &mut Status) {
    let mut sub = None;
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k {
            "LoadState" => s.loaded = v == "loaded",
            "ActiveState" => s.state = Some(v.to_owned()),
            "SubState" => sub = Some(v.to_owned()),
            "MainPID" => s.pid = v.parse().ok().filter(|&p| p != 0),
            "ExecMainStatus" => s.last_exit = Some(v.to_owned()),
            _ => {}
        }
    }
    if let (Some(st), Some(sub)) = (&mut s.state, sub) {
        let _ = write!(st, " ({sub})");
    }
}

/// launchd's "try again" errors for a label still being torn down:
/// 5 (Input/output error) and 37 (Operation already in progress).
fn is_transient_bootstrap_error(text: &str) -> bool {
    text.contains("failed: 5:") || text.contains("failed: 37:")
}

/// The `batonly` path for the unit: a `PATH` entry that resolves to the
/// program `current` (keeping a symlink such as Homebrew's `bin/batonly`,
/// which survives upgrades), else the resolved path, with a warning when
/// that lies in a Homebrew Cellar or a build folder.
#[must_use]
pub fn pick_exe(current: &Path, path_var: Option<&std::ffi::OsStr>) -> (PathBuf, Option<String>) {
    let real = current
        .canonicalize()
        .unwrap_or_else(|_| current.to_path_buf());
    let name = current
        .file_name()
        .unwrap_or_else(|| std::ffi::OsStr::new("batonly"));
    if let Some(pv) = path_var {
        for d in std::env::split_paths(pv).filter(|d| d.is_absolute()) {
            let cand = d.join(name);
            if cand.canonicalize().is_ok_and(|c| c == real) && text_of(&cand).is_ok() {
                return (cand, None);
            }
        }
    }
    let shown = real.to_string_lossy();
    let warn = if shown.contains("/Cellar/") {
        Some("this batonly is inside a Homebrew Cellar folder, which an upgrade removes; put Homebrew's bin on PATH and install again".to_owned())
    } else if shown.contains("/target/debug/") || shown.contains("/target/release/") {
        Some("this batonly is in a cargo build folder; a rebuild or `cargo clean` changes or removes it".to_owned())
    } else {
        None
    };
    (real, warn)
}

fn read_if_exists(path: &Path) -> Result<Option<String>, ServiceError> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ServiceError::io(path, &e)),
    }
}

/// Write `text` to `path` through a temporary file in the same folder,
/// owner-only (it may hold variables the user asked to copy).
fn write_private(path: &Path, text: &str) -> Result<(), ServiceError> {
    use std::io::Write as _;
    let tmp = path.with_extension("batonly-tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let done = o
        .open(&tmp)
        .and_then(|mut f| {
            f.write_all(text.as_bytes())?;
            f.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = done {
        let _ = std::fs::remove_file(&tmp);
        return Err(ServiceError::io(path, &e));
    }
    Ok(())
}

fn text_of(p: &Path) -> Result<&str, ServiceError> {
    let s = p
        .to_str()
        .ok_or_else(|| ServiceError::bad_path(p, "is not valid UTF-8"))?;
    if has_control(s) {
        return Err(ServiceError::bad_path(p, "holds a control character"));
    }
    Ok(s)
}

fn has_control(s: &str) -> bool {
    s.chars().any(char::is_control)
}

fn check_env_name(k: &str) -> Result<(), ServiceError> {
    let ok = !k.is_empty()
        && !k.starts_with(|c: char| c.is_ascii_digit())
        && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if ok {
        Ok(())
    } else {
        Err(ServiceError::bad_env(
            k,
            "bad_name",
            format!("{k:?} is not an environment variable name"),
        ))
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().fold(String::new(), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// XML text: `&`, `<`, `>`, `"`, `'` escaped.
fn xml(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c => o.push(c),
        }
    }
    o
}

/// A systemd value taken literally: `%` specifiers escaped.
fn sd_value(s: &str) -> String {
    s.replace('%', "%%")
}

/// A double-quoted systemd word: `\` and `"` escaped, `%` specifiers
/// escaped, and in `ExecStart` (`exec`) `$` variable expansion too.
fn sd_quote(s: &str, exec: bool) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '"' => o.push_str("\\\""),
            '%' => o.push_str("%%"),
            '$' if exec => o.push_str("$$"),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn sd_exec_arg(s: &str) -> String {
    sd_quote(s, true)
}

/// The service's `PATH`: the installing shell's absolute entries, so the
/// connector finds `openclaw`, `hermes` and `node` as it does in a
/// terminal.
#[must_use]
pub fn service_path(current: Option<&std::ffi::OsStr>) -> String {
    let entries: Vec<String> = current
        .map(|p| {
            std::env::split_paths(p)
                .filter(|d| d.is_absolute())
                .filter_map(|d| d.to_str().map(str::to_owned))
                .filter(|d| !d.contains(':') && !has_control(d))
                .collect()
        })
        .unwrap_or_default();
    let mut seen = Vec::new();
    for e in entries {
        if !seen.contains(&e) {
            seen.push(e);
        }
    }
    if seen.is_empty() {
        FALLBACK_PATH.to_owned()
    } else {
        seen.join(":")
    }
}

/// The variable that connector.toml reads a model key from, if any.
fn key_env_of(cfg: &daemon::ConnectorConfig) -> Option<String> {
    match &cfg.runtime {
        daemon::RuntimeConfig::Hermes {
            model: Some(m),
            manage_gateway: true,
            ..
        } if cfg.mode2.is_none() && m.api_key_file.is_none() => m.api_key_env.clone(),
        _ => None,
    }
}

/// The variable `[starter] api_key_env` reads B's starter key from, if the
/// connector has one and no key file: `api_key_file` wins, and then the
/// service needs no variable and the unit file holds no key (only the
/// connector's config holds the file's path, 12Q-B-02). The connector will
/// not start without the key (it stops, not only the starter tasks), so a
/// service without it would restart forever.
fn starter_env_of(cfg: &daemon::ConnectorConfig) -> Option<String> {
    cfg.starter
        .as_ref()
        .filter(|s| s.api_key_file.is_none())
        .and_then(|s| s.api_key_env.clone())
}

/// The error for a fake runtime the service would not run. Only a debug
/// build can run the stand-in, so only there does passing the variable help
/// (#359). `debug` is whether this is a debug build.
fn fake_service_error(e: String, debug: bool) -> String {
    if debug {
        format!(
            "{e}; for the service, pass `--env {}` with it set",
            daemon::ALLOW_FAKE_RUNTIME_ENV
        )
    } else {
        e
    }
}

/// Build the spec for this data directory: the config must exist and parse,
/// and a model key variable it reads must be named in `vars`.
///
/// `exe` is the `batonly` program the unit is to run, absolute; the caller
/// chooses it (a `PATH` entry resolving to it is preferred, [`pick_exe`]).
/// The values of `PATH`, the runtime's own variables and `vars` are read
/// from this process's environment. Warnings for the user are added to
/// `warnings`, also when an error follows.
///
/// # Errors
///
/// A connector that is not set up, a config that does not load, a variable
/// that is missing or may not be named, or a path a unit file cannot hold.
pub fn spec_for(
    data_dir: &Path,
    exe: &Path,
    vars: &[String],
    warnings: &mut Vec<String>,
) -> Result<ServiceSpec, ServiceError> {
    if !exe.is_absolute() {
        return Err(ServiceError::bad_path(exe, "is not an absolute path"));
    }
    let data_dir = std::path::absolute(data_dir).map_err(|e| ServiceError::io(data_dir, &e))?;
    let cfg_path = daemon::config_path(&data_dir);
    if !cfg_path.exists() {
        return Err(ServiceError::new(
            Code::NotSetUp,
            json!({"path": cfg_path.to_string_lossy()}),
            format!(
                "{} does not exist; set up the connector first (`batonly connector init`) and check it runs (`batonly connector run`)",
                cfg_path.display()
            ),
        ));
    }
    let cfg = daemon::ConnectorConfig::load(&cfg_path).map_err(|e| {
        ServiceError::new(
            Code::ConfigInvalid,
            json!({"path": cfg_path.to_string_lossy()}),
            e.to_string(),
        )
    })?;
    if let Some(k) = key_env_of(&cfg)
        && !vars.contains(&k)
    {
        return Err(ServiceError::bad_env(
            &k,
            "model_key_needed",
            format!(
                "connector.toml reads the model's API key from ${k}, which the service would not have; pass `--env {k}` to copy its value into the service file (owner-only, stored in clear)"
            ),
        ));
    }
    // B's starter key (12q): the same, and its value lands in the service
    // file in clear (owner-only), one more place that holds it besides the
    // connector's own environment.
    if let Some(k) = starter_env_of(&cfg)
        && !vars.contains(&k)
    {
        return Err(ServiceError::bad_env(
            &k,
            "starter_key_needed",
            format!(
                "connector.toml has [starter], which reads B's starter key from ${k}; the service would not have it and the connector would not start. Better: keep the key in a file, which leaves it out of the service file (`batonly starter key set`, then `api_key_file = \"<path>\"` under [starter]). Or pass `--env {k}` to copy its value into the service file (owner-only, stored in clear), or remove [starter]"
            ),
        ));
    }
    // `--env` for a starter variable while the key comes from a file: the
    // value would be copied into the unit although nothing reads it there.
    if let Some(sc) = cfg.starter.as_ref().filter(|s| s.api_key_file.is_some()) {
        let default = crate::starter::DEFAULT_KEY_ENV;
        if let Some(k) = vars
            .iter()
            .find(|k| k.as_str() == default || sc.api_key_env.as_deref() == Some(k.as_str()))
        {
            warnings.push(format!(
                "--env {k} copies the starter key into the service file in clear, but connector.toml reads it from api_key_file: leave --env {k} out"
            ));
        }
    }
    // The same for the model key (G3): `--env` for the variable
    // `[runtime.model] api_key_env` names while `api_key_file` is set.
    warnings.extend(model_env_warning(&cfg, vars));
    // The service's connector gets only the variables passed with `--env`:
    // a fake runtime without the opt-in there would exit at every start
    // and be restarted forever (#287); a release build never runs it (#359).
    let allow = vars
        .iter()
        .any(|k| k == daemon::ALLOW_FAKE_RUNTIME_ENV)
        .then(|| std::env::var_os(daemon::ALLOW_FAKE_RUNTIME_ENV))
        .flatten();
    daemon::check_fake_runtime_allowed(&cfg.runtime, allow).map_err(|e| {
        ServiceError::new(
            Code::RuntimeRefused,
            json!({}),
            fake_service_error(e, cfg!(debug_assertions)),
        )
    })?;
    let (exe, warning) = pick_exe(exe, std::env::var_os("PATH").as_deref());
    warnings.extend(warning);
    let mut env = vec![(
        "PATH".to_owned(),
        service_path(std::env::var_os("PATH").as_deref()),
    )];
    for k in COPIED_VARS {
        if let Some(v) = std::env::var_os(k).and_then(|v| v.into_string().ok()) {
            env.push(((*k).to_owned(), v));
        }
    }
    for k in vars {
        check_env_name(k)?;
        if SET_VARS.contains(&k.as_str()) || COPIED_VARS.contains(&k.as_str()) {
            let why = if k == "BATONLY_DATA_DIR" {
                "the service passes the data directory itself; leave it out"
            } else {
                "the service sets it itself; leave it out"
            };
            return Err(ServiceError::bad_env(
                k,
                "set_by_service",
                format!("--env {k}: {why}"),
            ));
        }
        let v = std::env::var(k)
            .map_err(|_| ServiceError::bad_env(k, "not_set", format!("${k} is not set")))?;
        env.push((k.clone(), v));
    }
    ServiceSpec::new(exe, data_dir, env)
}

#[cfg(test)]
mod tests_sweep;
#[cfg(test)]
mod tests_windows;
// Pure text and a `Runner`, so it is built and tested on every platform;
// only the real `schtasks` call is Windows-only (G7 #1177).
mod windows;
pub use windows::{TASK_NAME as WINDOWS_TASK_NAME, WINDOWLESS, polled_read, run_windowless};
// The tests use Unix paths; the service is macOS and Linux only.
#[cfg(all(test, unix))]
mod tests;
// Tests that build on every system (Windows included).
#[cfg(test)]
mod tests_any;
