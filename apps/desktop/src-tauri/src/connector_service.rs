//! B's connector as a service, from the window (#387 G3; ui-contract.md
//! § 5.7, § 5.10): where it stands (`connector_state`, the D4/D5 states),
//! turning it on (install, start, restart: each behind the system dialog),
//! turning it off (`service::stop`, no dialog: it only reduces access) and
//! removal.
//!
//! Everything goes through the connector's own library, never the
//! socket's ops (D3): [`batonly_connector::discovery::find_connector`] for the folder,
//! [`service::state`] and [`service::status`] for the service manager's
//! view, [`service::install`], [`service::start`], [`service::restart`]
//! and [`service::stop`] to change it; the control socket only for `hello`
//! (§ 5.7 step 3, [`crate::control_client::Client::probe`]).
//!
//! - **Off the main thread, with a limit.** The service calls wait on the
//!   service manager (a stop up to 65 s, a launchd restart up to 130 s,
//!   another caller's lock up to 10 s): each runs on its own thread, and
//!   the command gives up waiting after a limit ([`code::SERVICE_CALL_TIMEOUT`]);
//!   the call itself still runs to its end, and `connector-state-updated`
//!   says what came of it.
//! - **Codes, not words.** A refusal is the library's `{code, params}`
//!   ([`service::ServiceErrorCode`], errors.md § Service codes), the
//!   lookup's, or one of this module's; the library's English is not
//!   passed on.
//! - **The dialog is Rust's.** No command takes `confirmed` or a path: the
//!   question is built here from state read fresh (the service manager's
//!   view, the folder, the unit file and, for install, the program Rust
//!   resolves), and the call is made only on its yes.
//! - **Windows.** The library's service there is the per-user sign-in task.
//!   Around an update the installer stops and starts it, not this app.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use batonly_connector::discovery::{Coded, DiscoveryError, Found, Source};
use batonly_connector::service::{
    self, Action, Cmd, CmdOutput, Env, MayShare, NotInstalledReason, Platform, Runner,
    ServiceError, ServiceErrorCode, ServiceSpec, SetupState, UnitProblem,
};
use batonly_relay_client::device_dir;
use serde::Serialize;
use serde_json::{Map, Value, json};
use tauri::{AppHandle, Emitter as _, State as Managed};

use crate::approvals::{Approvals, DecideError};
use crate::background::{Sharing, SharingLine};
use crate::confirm;
use crate::confirm::{Answer, Question};
use crate::control_client::{Client, Unreached};
use crate::updates::{Before, StopFailed};

/// Sent with the fresh [`ConnectorState`] whenever it changed.
pub const CONNECTOR_STATE_EVENT: &str = "connector-state-updated";

/// How long the state's service-manager reads may take.
const STATE_WITHIN: Duration = Duration::from_secs(30);
/// Start, restart and install: a launchd restart's 130 s at worst, plus
/// the 10 s another caller's lock is waited for.
const START_WITHIN: Duration = Duration::from_secs(150);
/// Stop: its 65 s wait (Windows: 60 s and two waits of 10 s), plus the
/// lock's 10 s and the manager's commands.
const STOP_WITHIN: Duration = Duration::from_secs(100);
/// The state's look while the socket is not up: first after this,
/// doubling while nothing changes, at most [`LOOK_MAX`].
const LOOK_FIRST: Duration = Duration::from_secs(2);
const LOOK_MAX: Duration = Duration::from_secs(30);
/// While the socket is up the state is looked at again when it goes down,
/// and at least this often (an update's `restart_needed`).
const LOOK_WHILE_LIVE: Duration = Duration::from_mins(5);
/// The program the service runs: the `batonly` command line tool.
const PROGRAM: &str = if cfg!(windows) {
    "batonly.exe"
} else {
    "batonly"
};

/// This module's own codes (family `connector`, ui-contract.md § 5.8;
/// errors.md § Connector service client codes).
pub(crate) mod code {
    /// The service manager did not finish within the app's wait; the call
    /// goes on, and `connector-state-updated` follows. Param: `waited_s`.
    pub const SERVICE_CALL_TIMEOUT: &str = "service_call_timeout";
    /// Install: no `batonly` program in the folders the app looks in.
    /// Param: `looked_in` (the folders).
    pub const PROGRAM_NOT_FOUND: &str = "connector_program_not_found";
    /// Too many service calls are still running (one that timed out goes
    /// on). Param: `limit`.
    pub const SERVICE_CALLS_PENDING: &str = "service_calls_pending";
    /// "Keep sharing" was asked while the app runs from a place the service
    /// would break at the next login (a disk image, Downloads, a translocated
    /// read-only copy): nothing was installed. Param: `kind`
    /// (`disk_image`, `downloads`, `translocated`; Windows: `downloads`,
    /// `network`, `temporary`).
    pub const APP_LOCATION: &str = "connector_app_location";
    /// The codes this module finds itself. Read by this module's tests,
    /// which run on Unix only (`cfg(all(test, unix))`).
    #[cfg(all(test, unix))]
    pub const ALL: &[&str] = &[
        SERVICE_CALL_TIMEOUT,
        PROGRAM_NOT_FOUND,
        SERVICE_CALLS_PENDING,
        APP_LOCATION,
    ];
}

/// `{code, params}`.
fn coded(code: &str, params: Value) -> DecideError {
    DecideError {
        code: code.to_owned(),
        params: match params {
            Value::Object(m) => m,
            _ => Map::new(),
        },
    }
}

/// The library's refusal as `{code, params}`, without its English.
fn service_error(e: &ServiceError) -> DecideError {
    coded(e.code.as_str(), e.params.clone())
}

/// The connector's state as the window shows it (§ 5.7): step 2's answer
/// when the socket was not tried, else step 3's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum State {
    /// No connector is set up on this computer.
    NotSetUp,
    /// Set up, on a system with no service support (Windows), and not
    /// running.
    NoService,
    /// Set up, no service unit for its folder (or one that is not ours).
    NotInstalled { reason: NotInstalledReason },
    /// The unit is installed and the service manager does not report it
    /// running ("stopped"). `unit_problem`: start would refuse the unit
    /// (offer install again). `last_exit`: the manager's last exit status.
    InstalledStopped {
        unit_problem: Option<UnitProblem>,
        last_exit: Option<String>,
    },
    /// The unit is installed and switched off (turned off from the window,
    /// or off in macOS Login Items): stopped until it is turned on, across
    /// logins. Not an error. `unit_problem` as above.
    Disabled { unit_problem: Option<UnitProblem> },
    /// A successful `hello`. `restart_needed`: restart it to finish an
    /// update (a notice); `unit_problem` as above, when installed.
    Running {
        restart_needed: bool,
        unit_problem: Option<UnitProblem>,
        /// C61: sharing is paused (the lockdown refuses the runtime), for
        /// this `status.get` cause code; `None` while it serves.
        paused: Option<String>,
    },
    /// The pointer file's code, a failed client check, or
    /// `api_version_unsupported`.
    Unreachable {
        code: String,
        params: Map<String, Value>,
    },
    /// Running, but the connection failed (the reconnect backoff applies).
    ConnectFailed,
    /// Running, from before the control socket: restart it.
    NeedsRestart,
    /// Running, not yet taking commands.
    Starting,
    /// The lookup or the service manager refused (`data_dir_ambiguous`, a
    /// service code).
    Refused {
        code: String,
        params: Map<String, Value>,
    },
}

/// What `connector_state` answers and `connector-state-updated` carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectorState {
    #[serde(flatten)]
    pub state: State,
    /// Step 2's answer (`service::state`), when it was asked and answered;
    /// with a connector run by hand (`running` while not installed) it
    /// says so.
    pub setup: Option<SetupState>,
    /// Why the folder was chosen, when one was.
    pub source: Option<Source>,
    /// The lookup's notes (§ 5.7 step 1), as codes.
    pub notes: Vec<Coded>,
}

impl ConnectorState {
    fn bare(state: State) -> Self {
        Self {
            state,
            setup: None,
            source: None,
            notes: Vec::new(),
        }
    }
}

/// This computer's service manager, as [`service::SystemRunner`] runs it.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SystemManager;

impl Runner for SystemManager {
    fn run(&mut self, cmd: &Cmd) -> Result<CmdOutput, String> {
        service::SystemRunner.run(cmd)
    }
}

/// The connector's folder lookup (§ 5.7 step 1).
pub(crate) type Locate = dyn Fn() -> Result<Found, DiscoveryError> + Send + Sync;

/// What the service calls run against: the platform, the user's home (and
/// `$XDG_CONFIG_HOME`), the service manager, the folder lookup and the
/// folders where install looks for the program. Tests give their own.
#[derive(Clone)]
pub(crate) struct Host<R> {
    pub platform: Result<Platform, ServiceError>,
    pub home: Option<PathBuf>,
    pub xdg_config_home: Option<PathBuf>,
    pub runner: R,
    pub locate: Arc<Locate>,
    pub program_dirs: Vec<PathBuf>,
}

impl Host<SystemManager> {
    /// This process's.
    pub(crate) fn system() -> Self {
        let home = service::service_home();
        Self {
            platform: Platform::current(),
            program_dirs: program_dirs(
                app_dir().as_deref(),
                std::env::var_os("PATH").as_deref(),
                home.as_deref(),
            ),
            home,
            xdg_config_home: std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
            runner: SystemManager,
            locate: Arc::new(crate::approvals::connector_dir),
        }
    }
}

impl<R: Runner> Host<R> {
    /// The library's `Env`, or the platform's refusal
    /// (`service_unsupported_os` where there is no service manager).
    fn env(&mut self) -> Result<Env<'_, R>, DecideError> {
        let platform = self.platform.clone().map_err(|e| service_error(&e))?;
        let home = self
            .home
            .clone()
            .ok_or_else(|| coded("service_bad_path", json!({"path": "~"})))?;
        Ok(Env {
            platform,
            home,
            xdg_config_home: self.xdg_config_home.clone(),
            runner: &mut self.runner,
            log: Vec::new(),
        })
    }

    /// The unit file's path, when there is a service manager.
    fn unit(&self) -> Option<PathBuf> {
        let platform = self.platform.clone().ok()?;
        let home = self.home.as_deref()?;
        Some(service::unit_path(
            platform,
            home,
            self.xdg_config_home.as_deref(),
        ))
    }
}

/// The folder of this app's own executable: `Batonly.app/Contents/MacOS`,
/// or the installer's folder on Windows, where the release builds put the
/// `batonly` program (G5). Looked at through the real path of the
/// executable, so a link to the app finds the app's folder. `None` when the
/// executable cannot be found.
pub(crate) fn app_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()?
        .canonicalize()
        .ok()?
        .parent()
        .map(Path::to_owned)
}

/// The folders install looks in for `batonly`, in order: `app_dir` (the
/// program bundled in the app, so a person with only the app has it, and
/// no `PATH` entry can stand in for it), the absolute entries of the app's
/// `PATH`, then the usual install folders the app's `PATH` lacks when it was started from the Dock or Finder (Homebrew's,
/// `/usr/local/bin`, `~/.local/bin`, `~/.cargo/bin`).
pub(crate) fn program_dirs(
    app_dir: Option<&Path>,
    path: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = app_dir.map(Path::to_owned).into_iter().collect();
    dirs.extend(
        path.map(|p| {
            std::env::split_paths(p)
                .filter(|d| d.is_absolute())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default(),
    );
    for d in usual_program_dirs(home, cfg!(windows)) {
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    dirs
}

/// The usual install folders [`program_dirs`] adds after `PATH`'s. On
/// Windows there is no Homebrew or `/usr/local`: only the user's cargo folder
/// (`windows` is given so a test can ask for either list).
fn usual_program_dirs(home: Option<&Path>, windows: bool) -> Vec<PathBuf> {
    let mut usual = if windows {
        Vec::new()
    } else {
        vec![
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ]
    };
    if let Some(h) = home {
        if !windows {
            usual.push(h.join(".local").join("bin"));
        }
        usual.push(h.join(".cargo").join("bin"));
    }
    usual
}

/// The first `batonly` in `dirs` that is a plain file (on Unix, one that
/// can be run).
pub(crate) fn find_program(dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter().map(|d| d.join(PROGRAM)).find(|p| {
        p.metadata().is_ok_and(|m| {
            #[cfg(unix)]
            let runnable = std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o111 != 0;
            #[cfg(not(unix))]
            let runnable = true;
            m.is_file() && runnable
        })
    })
}

/// Where the program the service would run sits, as far as "keep sharing"
/// cares (G10): the unit records its path, so a place that goes away or
/// is read-only breaks sharing at the next login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppPlace {
    /// A place that stays.
    Fine,
    /// Inside a mounted disk image or another volume (`/Volumes/...`): gone
    /// when it is ejected.
    DiskImage,
    /// The Downloads folder: where a `.dmg` is opened from, and often
    /// cleaned up.
    Downloads,
    /// macOS's randomised read-only copy of an app opened from Downloads
    /// (`.../AppTranslocation/...`): a different path at each launch.
    Translocated,
    /// Windows: a network share (`\\host\share\...`): gone when the
    /// network is, and at a sign-in before it is up.
    Network,
    /// Windows: the user's temporary folder (where an installer unpacks
    /// to), which is cleaned up.
    Temporary,
}

impl AppPlace {
    /// The word the page sees (`kind`).
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Fine => "fine",
            Self::DiskImage => "disk_image",
            Self::Downloads => "downloads",
            Self::Translocated => "translocated",
            Self::Network => "network",
            Self::Temporary => "temporary",
        }
    }
}

/// Classify `program`'s path. Pure: no file is looked at (the path is
/// already the real one for the app's own folder, [`app_dir`]).
pub(crate) fn app_place(program: &Path, home: Option<&Path>) -> AppPlace {
    app_place_for(program, home, cfg!(windows))
}

/// Where the Windows program really is, in the ordinary form Task Scheduler
/// takes (no `\\?\`). Refused when that cannot be told (an unresolved
/// path would be judged and written as it looks) or when it has no ordinary
/// form (a volume path).
pub(crate) fn real_windows_program(
    asked: &Path,
    resolved: std::io::Result<PathBuf>,
) -> Result<PathBuf, DecideError> {
    let refused = || coded("service_bad_path", json!({"path": asked.to_string_lossy()}));
    let real = resolved.map_err(|_| refused())?;
    let text = real.to_string_lossy().into_owned();
    match batonly_connector::runtime::hermes::profile::strip_verbatim_str(&text) {
        Some(plain) => Ok(PathBuf::from(plain)),
        None if text.starts_with(r"\\?\") => Err(refused()),
        None => Ok(real),
    }
}

/// [`app_place`] for either system's paths (`windows`), so each is tested
/// wherever the tests run.
pub(crate) fn app_place_for(program: &Path, home: Option<&Path>, windows: bool) -> AppPlace {
    use std::path::Component;
    if windows {
        return windows_place(
            &program.to_string_lossy(),
            home.map(|h| h.to_string_lossy()),
        );
    }
    let normal: Vec<&std::ffi::OsStr> = program
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n),
            _ => None,
        })
        .collect();
    if normal.iter().any(|n| *n == "AppTranslocation") {
        AppPlace::Translocated
    } else if program.starts_with("/Volumes") {
        AppPlace::DiskImage
    } else if home.is_some_and(|h| in_downloads(program, h)) {
        AppPlace::Downloads
    } else {
        AppPlace::Fine
    }
}

/// Known limits: the temporary folder is the usual one under a profile, and
/// `C:\Windows\Temp`; a `%TEMP%` or a Downloads folder the person moved
/// elsewhere is not known, and a removable drive reads as fine. These are
/// "it will be gone" checks; the boundary is the library's check of who can
/// change the program's folder.
///
/// [`app_place`] for a Windows path, as text: any case, `/` or `\\`. A
/// network share is `\\host\share` (also `\\?\UNC\...`); `\\?\C:\...`
/// is the verbatim form of a local path (what a real path comes back as) and
/// is judged as `C:\...`.
fn windows_place(program: &str, home: Option<std::borrow::Cow<'_, str>>) -> AppPlace {
    let norm = |t: &str| t.replace('/', "\\").to_lowercase();
    let mut p = norm(program);
    if p.starts_with("\\\\?\\unc\\") {
        return AppPlace::Network;
    }
    if let Some(rest) = p.strip_prefix("\\\\?\\") {
        p = rest.to_owned();
    }
    if p.starts_with("\\\\") {
        return AppPlace::Network;
    }
    let inside =
        |dir: &str| p == dir || p.starts_with(&format!("{}\\", dir.trim_end_matches('\\')));
    if let Some(h) = home {
        let h = norm(&h);
        let h = h
            .strip_prefix("\\\\?\\")
            .unwrap_or(&h)
            .trim_end_matches('\\')
            .to_owned();
        if inside(&format!("{h}\\downloads")) {
            return AppPlace::Downloads;
        }
        if inside(&format!("{h}\\appdata\\local\\temp")) {
            return AppPlace::Temporary;
        }
    }
    if p.contains("\\appdata\\local\\temp\\") || p.starts_with("c:\\windows\\temp\\") {
        return AppPlace::Temporary;
    }
    AppPlace::Fine
}

/// The program for the service file: refused if it, as found or where it
/// leads, is in a place that goes away. What comes back is the resolved path,
/// and [`install`] writes exactly it: the path judged is the path used. It
/// goes through no link, so a link in between does not matter later and is
/// not judged. On Windows the path given is already the resolved one
/// ([`real_windows_program`]).
pub(crate) fn lasting_program(program: &Path, home: Option<&Path>) -> Result<PathBuf, DecideError> {
    let lasts = |place: AppPlace| match place {
        AppPlace::Fine => Ok(()),
        gone => Err(coded(code::APP_LOCATION, json!({"kind": gone.as_str()}))),
    };
    lasts(app_place(program, home))?;
    if cfg!(windows) {
        return Ok(program.to_owned());
    }
    let real = program.canonicalize().map_err(|_| {
        coded(
            "service_bad_path",
            json!({"path": program.to_string_lossy()}),
        )
    })?;
    let home = home.map(|h| h.canonicalize().unwrap_or_else(|_| h.to_owned()));
    lasts(app_place(&real, home.as_deref()))?;
    Ok(real)
}

/// What leads the service's `PATH`: the entry the library picked (a package
/// manager's `bin`, where the runtimes sit), unless it, or where it leads, is
/// in a place that goes away; then the judged program itself.
pub(crate) fn path_lead(picked: &Path, judged: &Path, home: Option<&Path>) -> PathBuf {
    if lasting_program(picked, home).is_ok() {
        picked.to_owned()
    } else {
        judged.to_owned()
    }
}

/// The unit's spec from the library's, with one resolved path: `program` is
/// what is written, and the library's pick (it resolves again and may name a
/// `PATH` link) only leads the `PATH` ([`path_lead`]). `bind` (macOS) ties the
/// unit to this copy of the program; that step resolves once more, and a path
/// that moved in between is refused. A Windows task has no variables of its
/// own: no `PATH` to prepend to, and no binding.
pub(crate) fn pinned_spec(
    picked: ServiceSpec,
    program: &Path,
    home: Option<&Path>,
    windows: bool,
    bind: bool,
) -> Result<ServiceSpec, DecideError> {
    let spec = if windows {
        picked
    } else {
        let lead = path_lead(&picked.exe, program, home);
        let ordered = ServiceSpec::new(lead, picked.data_dir, picked.env);
        with_program_on_path(ordered.map_err(|e| service_error(&e))?)?
    };
    let spec = ServiceSpec::new(program.to_owned(), spec.data_dir, spec.env)
        .map_err(|e| service_error(&e))?;
    if windows {
        return Ok(spec);
    }
    let spec = spec.bound_when(bind).map_err(|e| service_error(&e))?;
    if spec.exe != program {
        return Err(coded(
            "service_bad_path",
            json!({"path": program.to_string_lossy()}),
        ));
    }
    Ok(spec)
}

/// The real path is written, so an upgrade of a Homebrew Cellar copy takes it
/// away: say so, which the library does not when it picked a `PATH` link.
pub(crate) fn cellar_warning(program: &Path, warnings: &mut Vec<String>) {
    if program.to_string_lossy().contains("/Cellar/")
        && !warnings.iter().any(|w| w.contains("Cellar"))
    {
        warnings.push("this batonly is inside a Homebrew Cellar folder, which an upgrade removes; turn sharing on again after an upgrade".to_owned());
    }
}

/// `program` is inside `home`'s Downloads folder: by its name in any case
/// (the Mac's disk is usually case-insensitive: `downloads` is the same
/// folder), and by where a link there leads.
fn in_downloads(program: &Path, home: &Path) -> bool {
    let downloads = home.join("Downloads");
    let lower = |p: &Path| p.to_string_lossy().to_lowercase();
    let (prog, dir) = (lower(program), lower(&downloads));
    if prog == dir || prog.starts_with(&format!("{dir}/")) {
        return true;
    }
    downloads
        .canonicalize()
        .is_ok_and(|real| program.starts_with(real))
}

/// "Keep sharing when the app is closed" (`connector_keep_sharing`, G10).
/// `on`: install the service if it is not (the guard first: refused with
/// [`code::APP_LOCATION`], nothing asked, when the program is in a place
/// that goes away), switch it on if it was off, start it if it is not
/// running. Off: [`turn_off`] (stop, then disable, so it stays off across a
/// login). The dialogs and refusals are those of [`install`] and [`start`].
pub(crate) async fn keep_sharing<R, F, Fut>(
    host: &Host<R>,
    on: bool,
    ask: F,
) -> Result<Map<String, Value>, DecideError>
where
    R: Runner + Clone + Send + 'static,
    F: FnOnce(Question) -> Fut,
    Fut: Future<Output = Answer>,
{
    if !on {
        // No unit yet (a first run that declines to keep sharing): there is
        // nothing to switch off, which is the answer the person wanted.
        if let Ok((
            _,
            SetupState::NotInstalled {
                reason: NotInstalledReason::Absent,
            },
            _,
        )) = fresh(host).await
        {
            return Ok(acted("already_stopped"));
        }
        return turn_off(host).await;
    }
    let (_, st, _) = fresh(host).await?;
    if installs(&st) {
        install(host, ask).await
    } else {
        // Everything else is "turn on": a switched-off unit is switched on,
        // a stopped one started, a running one left; the rest refuse as
        // start does.
        start(host, ask).await
    }
}

/// One app.log line of a turn-on step (#1842), in the style of the
/// window's: `batonly: turn on: <step> (<s> s)`, the time since the step's
/// call began. Only our words and codes.
pub(crate) fn turn_on_step(started: std::time::Instant, what: &str) {
    batonly_core::elog!(
        "batonly: turn on: {what} ({:.1} s)",
        started.elapsed().as_secs_f32()
    );
}

/// Whether turning sharing on from `st` writes the service unit: none
/// yet, or one that was changed or is unsafe.
fn installs(st: &SetupState) -> bool {
    matches!(
        st,
        SetupState::NotInstalled {
            reason: NotInstalledReason::Absent,
        } | SetupState::Installed {
            unit_problem: Some(_),
            ..
        } | SetupState::Disabled {
            unit_problem: Some(_),
        }
    )
}

/// C44: the refusal when the main window would turn sharing on by
/// writing the service unit. Only the sharing window's "Turn sharing on"
/// does that, after its dialog (`turn_on::sharing_turn_on`).
pub(crate) const TURN_ON_IN_SHARING_WINDOW: &str = "turn_on_in_sharing_window";

/// [`keep_sharing`] as the main window may use it (C44): off as ever, and
/// on only when the service is already there to switch on or start. When
/// on would install, it refuses with [`TURN_ON_IN_SHARING_WINDOW`] before
/// anything is asked or written.
pub(crate) async fn keep_sharing_from_main<R, F, Fut>(
    host: &Host<R>,
    on: bool,
    ask: F,
) -> Result<Map<String, Value>, DecideError>
where
    R: Runner + Clone + Send + 'static,
    F: FnOnce(Question) -> Fut,
    Fut: Future<Output = Answer>,
{
    if on {
        let (_, st, _) = fresh(host).await?;
        if installs(&st) {
            return Err(DecideError::code(TURN_ON_IN_SHARING_WINDOW));
        }
        // `start` itself, never `keep_sharing`'s second look: a unit taken
        // away meanwhile is refused by `start` (`service_not_installed`),
        // never installed from here.
        return start(host, ask).await;
    }
    keep_sharing(host, on, ask).await
}

/// The connector around an app update (G10): stop it before the install,
/// start it after, whether the install worked or not (a failed install
/// leaves the old version, with sharing back on). Only a service that was
/// running is touched: a switched-off one stays off.
pub(crate) struct UpdatePause(Host<SystemManager>);

impl UpdatePause {
    pub(crate) fn system() -> Self {
        Self(Host::system())
    }
}

impl crate::updates::ConnectorAroundInstall for UpdatePause {
    fn stop(&self) -> impl Future<Output = Result<Before, StopFailed>> + Send {
        stop_if_running(&self.0)
    }

    fn start(&self, before: Before) -> impl Future<Output = Result<(), String>> + Send {
        start_after_update(&self.0, before)
    }

    fn resume(&self) -> impl Future<Output = Resume> + Send {
        resume_service(&self.0)
    }

    fn why_not_back(&self) -> impl Future<Output = Option<&'static str>> + Send {
        key_left_in_unit(&self.0)
    }
}

/// What the window says when an update could not stop sharing first. It
/// claims nothing about the state sharing is left in: the update adds that.
pub(crate) const STOP_FAILED_TEXT: &str = "Sharing could not be stopped before the update, so the update was not installed. Turn sharing off in Batonly, then try the update again.";
/// What it says when the note for starting sharing again could not be saved:
/// nothing was stopped, so nothing is added to it.
pub(crate) const NOTE_NOT_SAVED_TEXT: &str = "Batonly could not save what it needs to start sharing again after the update, so the update was not installed. Sharing was not stopped.";
/// The inner code for that case.
const NOTE_NOT_SAVED: &str = "update_note_not_saved";
/// What the app says at its start after an update that did not start sharing
/// again by itself (Windows).
pub(crate) const BACK_AFTER_UPDATE_TEXT: &str =
    "Sharing was stopped for an update and had not started again. Batonly has now started it.";
pub(crate) const OFF_AFTER_UPDATE_TEXT: &str =
    "Sharing was stopped for an update. It stays off, as you set it.";
/// The update cannot tell which folder this account's task serves.
const FOLDER_UNKNOWN: &str = "update_folder_unknown";
pub(crate) const FOLDER_UNKNOWN_TEXT: &str = "Batonly can't tell which sharing folder on this computer is in use, so the update was not installed. Ask for help.";
/// Not read: whether this account has the sign-in task at all.
const TASK_UNREAD: &str = "update_task_unread";
pub(crate) const TASK_UNREAD_TEXT: &str = "Batonly can't check whether sharing starts by itself on this computer, so the update was not installed. Ask for help.";
pub(crate) const NOT_BACK_AFTER_UPDATE_TEXT: &str = "Sharing was stopped for an update and may not have started again. Open Batonly to check, and turn sharing on if it is off.";
/// What it says when the update went in but sharing did not come back.
pub(crate) const START_FAILED_TEXT: &str = "The update was installed, but sharing could not be started again. Quit and open Batonly, then turn sharing on.";

/// The update was installed and the service file the terminal wrote still
/// holds the model key in plain text (the key now lives in its own file):
/// starting it is refused until it is written again. The window that shows
/// this is the old version, so the person quits and opens Batonly first.
pub(crate) const KEY_IN_UNIT_TEXT: &str = "The update was installed, but Batonly did not start sharing again: the file that starts sharing when you log in still holds your model key in plain text, though the key now lives in its own file. Quit and open Batonly, then turn Keep sharing off and on again; that writes the file again without the key.";

/// What the window adds when sharing could not be brought back for the same
/// reason (the stop or the install did not work).
const KEY_IN_UNIT_WHY: &str = "The file that starts sharing when you log in still holds your model key in plain text, so Batonly will not start sharing from it: turn Keep sharing off and on again to write it without the key.";

/// The window's words for a start after an update that did not work: the
/// model key left in the service file first, then a refusal of the service
/// (set up another way or changed), else the general sentence.
fn start_failed_words(e: &DecideError) -> &'static str {
    if e.code == "service_unit_unsafe"
        && e.params.get("problem").and_then(Value::as_str) == Some("model_key_in_unit")
    {
        KEY_IN_UNIT_TEXT
    } else if refusal_for(&e.code) {
        START_REFUSED_TEXT
    } else {
        START_FAILED_TEXT
    }
}

/// After a resume that did not work: `Some` words when the cause is a model
/// key left in the installed service file (read only; the same check the
/// refusal makes).
pub(crate) async fn key_left_in_unit<R>(host: &Host<R>) -> Option<&'static str>
where
    R: Runner + Clone + Send + 'static,
{
    let mut h = host.clone();
    let found = off_main(STOP_WITHIN, move || {
        let dir = unit_dir(&h).ok()?;
        let env = h.env().ok()?;
        service::model_key_in_installed_unit(
            env.platform,
            &env.home,
            env.xdg_config_home.as_deref(),
            &dir,
        )
        .then_some(KEY_IN_UNIT_WHY)
    })
    .await;
    found.ok().flatten()
}

/// Whether a service-call failure refuses the update: every one, but those
/// that mean there is nothing of ours to stop (no service manager or unit to
/// ask about, root, a unit that is not ours, no connector folder). A code not
/// listed here refuses (G14E-S7): going on would replace the program under a
/// connector that may run. So does `service_bad_path`: a path that could not
/// be used leaves the service unread.
pub(crate) fn stop_refused_for(code: &str) -> bool {
    !matches!(
        code,
        "service_unsupported_os"
            | "service_root_refused"
            | "service_not_installed"
            | "service_unit_foreign"
            | "service_unit_other_data_dir"
            | "service_not_set_up"
            | "no_connector"
            | "data_dir_ambiguous"
    )
}

/// The folder the unit file records, when there is one.
fn recorded_dir<R: Runner>(host: &Host<R>) -> Option<PathBuf> {
    host.unit()
        .and_then(|unit| batonly_connector::discovery::recorded_data_dir(&unit))
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
}

/// The folder the installed unit names, which is what runs: the one an
/// update, turning off and removing act on. The lookup ([`set_up_dir`]) only
/// when there is no unit: with two connector folders it can name the other
/// one, or none, and an update would then replace the program under a running
/// service (G14E-S7), and the person could not switch it off (G14A2-1).
fn unit_dir<R: Runner>(host: &Host<R>) -> Result<PathBuf, DecideError> {
    match recorded_dir(host) {
        Some(dir) => Ok(dir),
        None => set_up_dir((host.locate)()),
    }
}

/// The refusals that mean no folder could be named for this account's task.
fn unnamed_folder(code: &str) -> bool {
    matches!(
        code,
        "data_dir_ambiguous"
            | "no_connector"
            | "service_not_set_up"
            | "service_unit_other_data_dir"
    )
}

/// The service calls of [`stop_if_running`].
fn stop_running<R: Runner>(
    h: &mut Host<R>,
    windows: bool,
    seen: &std::sync::atomic::AtomicBool,
) -> Result<Before, DecideError> {
    let dir = unit_dir(h)?;
    let mut env = h.env()?;
    let state = service::state(&mut env, &dir).map_err(|e| service_error(&e))?;
    match state {
        SetupState::Installed { running: true, .. } => {
            seen.store(true, std::sync::atomic::Ordering::SeqCst);
            // Windows: the app exits as soon as the installer starts,
            // so the installer starts it again (G16w).
            if windows {
                if service::stop_for_update(&mut env, &dir).map_err(|e| service_error(&e))?
                    == service::UpdateStop::NoteNotSaved
                {
                    return Err(DecideError::code(NOTE_NOT_SAVED));
                }
            } else {
                service::stop(&mut env, &dir).map_err(|e| service_error(&e))?;
            }
            Ok(Before::Running)
        }
        // Enabled, not running, and written by this app: it is written
        // again after the install, so the update does not lose it.
        SetupState::Installed { running: false, .. }
            if service::unit_binding(&env, &dir).is_some() =>
        {
            // Taken out of launchd now, before the files change: a loaded
            // job keeps the old binding in memory, and one that starts
            // while the files are replaced would read half of them.
            service::unload(&mut env, &dir).map_err(|e| service_error(&e))?;
            Ok(Before::Idle)
        }
        _ => Ok(Before::Nothing),
    }
}

/// Stop the installed service for an update if it runs. `Err` (the window's
/// words) when a service that runs could not be stopped: the update is then
/// not installed, so the old program is never swapped under a running
/// connector. A platform with no service manager, or no service of ours, is
/// [`Before::Nothing`], not a failure.
pub(crate) async fn stop_if_running<R>(host: &Host<R>) -> Result<Before, StopFailed>
where
    R: Runner + Clone + Send + 'static,
{
    if host.platform.is_err() {
        return Ok(Before::Nothing);
    }
    let mut h = host.clone();
    // Set once the service was seen running: only then is a failure one that
    // may be brought back (a state that could not be read starts nothing).
    let seen_running = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = Arc::clone(&seen_running);
    let stopped = off_main(STOP_WITHIN, move || {
        let windows = h.platform == Ok(Platform::Windows);
        let mut spare = h.clone();
        match stop_running(&mut h, windows, &seen) {
            // No folder to name, or one the task does not serve, while this
            // account may be sharing: "nothing to stop" would install under it.
            Err(e) if windows && unnamed_folder(&e.code) => {
                // No connector folder and no record: this account never set
                // sharing up, so a task list that cannot be read does not
                // hold its updates back (the installer's own stop step still
                // refuses on a running program).
                // Said only when the record's place was looked at and is
                // empty: with no home folder known, or a place that cannot be
                // read, it cannot be told.
                let never = e.code == "no_connector"
                    && spare
                        .unit()
                        .is_some_and(|u| matches!(u.try_exists(), Ok(false)));
                let may = spare.env().map_or(MayShare::Unknown, |mut env| {
                    service::may_be_sharing(&mut env)
                });
                let refusal = match may {
                    MayShare::Yes => FOLDER_UNKNOWN,
                    MayShare::Unknown if !never => TASK_UNREAD,
                    MayShare::Unknown => {
                        batonly_core::elog!(
                            "batonly-desktop: update: task list not read, nothing to doubt ({})",
                            e.code
                        );
                        return Err(e);
                    }
                    MayShare::No => return Err(e),
                };
                batonly_core::elog!("batonly-desktop: update: refused, {refusal} ({})", e.code);
                Err(DecideError::code(refusal))
            }
            other => other,
        }
    })
    .await;
    match stopped {
        Ok(Ok(before)) => Ok(before),
        Ok(Err(e)) if e.code == NOTE_NOT_SAVED => Err(StopFailed {
            words: NOTE_NOT_SAVED_TEXT.to_owned(),
            resume: false,
        }),
        Ok(Err(e)) if e.code == TASK_UNREAD => Err(StopFailed {
            words: TASK_UNREAD_TEXT.to_owned(),
            resume: false,
        }),
        Ok(Err(e)) if e.code == FOLDER_UNKNOWN => Err(StopFailed {
            words: FOLDER_UNKNOWN_TEXT.to_owned(),
            resume: false,
        }),
        Ok(Err(e)) | Err(e) if !stop_refused_for(&e.code) => {
            batonly_core::elog!(
                "batonly-desktop: update: no service of this app's to stop ({})",
                e.code
            );
            Ok(Before::Nothing)
        }
        Ok(Err(e)) | Err(e) => {
            batonly_core::elog!(
                "batonly-desktop: update: the connector was not stopped first ({})",
                e.code
            );
            Err(StopFailed {
                words: STOP_FAILED_TEXT.to_owned(),
                resume: seen_running.load(std::sync::atomic::Ordering::SeqCst),
            })
        }
    }
}

/// Whether a service-call failure is one that waiting cannot change (the
/// unit is gone, changed, not ours, or refused as unsafe; no folder; root):
/// answered at once, never retried.
pub(crate) fn refusal_for(code: &str) -> bool {
    matches!(
        code,
        "service_unit_unsafe"
            | "service_unit_changed"
            | "service_not_installed"
            | "service_unit_foreign"
            | "service_unit_other_data_dir"
            | "service_root_refused"
            | "service_not_set_up"
            | "service_config_invalid"
            | "service_runtime_refused"
            | "service_bad_env"
            | "service_bad_path"
    )
}

/// What the window says when the update went in but the service was
/// refused (set up another way, or changed): sharing is off and why.
pub(crate) const START_REFUSED_TEXT: &str = "The update was installed, but sharing was not started again: what starts it on this computer was set up another way, or changed. Open Batonly and turn sharing on to set it up again.";

/// Start the service after an update. A service this app wrote is written
/// again for the new program file and, when it ran before, loaded again only
/// if the person's switch is still on ([`service::resume`]: never `enable`);
/// one that was idle is written and not started ([`Before::Idle`]). Any other
/// (set up from the terminal) is only resumed. No dialog: the person's yes to
/// the update is the yes (every other install asks). `Err` with the window's
/// words when it could not (a refusal gets its own words).
pub(crate) async fn start_after_update<R>(host: &Host<R>, before: Before) -> Result<(), String>
where
    R: Runner + Clone + Send + 'static,
{
    let mut h = host.clone();
    let home = host.home.clone();
    let r = off_main(STOP_WITHIN + START_WITHIN, move || {
        let dir = unit_dir(&h)?;
        let mut env = h.env()?;
        if let Some((exe, _)) = service::unit_binding(&env, &dir) {
            let mut warnings = Vec::new();
            let spec =
                service::spec_for(&dir, &exe, &[], &mut warnings).map_err(|e| service_error(&e))?;
            let spec = with_recorded_path(spec, service::unit_path_var(&env, &dir).as_deref())?;
            // Resolved once, and that is what is written (#1296 S-1). The
            // place was judged when the person set it up.
            let program = if cfg!(windows) {
                exe.clone()
            } else {
                exe.canonicalize().unwrap_or_else(|_| exe.clone())
            };
            let spec = pinned_spec(
                spec,
                &program,
                home.as_deref(),
                false,
                cfg!(target_os = "macos"),
            )?;
            // Written, not loaded: a load is [`service::resume`]'s, which asks
            // the person's switch under the lock.
            service::install(&mut env, &spec, true).map_err(|e| service_error(&e))?;
            if before == Before::Idle {
                return Ok(());
            }
        }
        // Switched off meanwhile: left off, the person's choice.
        service::resume(&mut env, &dir)
            .map(|_| ())
            .map_err(|e| service_error(&e))
    })
    .await;
    match r {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) | Err(e) => {
            batonly_core::elog!(
                "batonly-desktop: the connector was not started again after the update ({})",
                e.code
            );
            // The key sentence first (the unit still holds the model key),
            // then the tip's refusal words, then the general sentence.
            Err(start_failed_words(&e).to_owned())
        }
    }
}

/// How a resume ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Resume {
    /// The job is loaded and started again.
    Back,
    /// The person's switch is off: left off.
    Off,
    /// The service was refused (changed, unsafe, gone): waiting cannot help.
    Refused,
    /// It could not be loaded again (a job still there after the wait, a
    /// service manager failure, a call that ran out of time).
    Failed,
    /// Windows: it could not be brought back, and a connector is still
    /// running on the folder (one the sign-in task cannot end).
    StillRunning,
}

/// Bring the service back as it was, after a stop that did not work or an
/// install that did not: [`service::resume`] waits until the old job is
/// gone, then loads it, only while the switch is on. A refusal is answered
/// at once.
pub(crate) async fn resume_service<R>(host: &Host<R>) -> Resume
where
    R: Runner + Clone + Send + 'static,
{
    let mut h = host.clone();
    // The library waits up to its own bound (65 s) and then loads: inside
    // this budget, which ends the call first if that were ever not so.
    let r = off_main(STOP_WITHIN + START_WITHIN, move || {
        let dir = unit_dir(&h)?;
        let mut env = h.env()?;
        service::resume(&mut env, &dir).map_err(|e| service_error(&e))
    })
    .await;
    let out = match r {
        Ok(Ok(service::Resumed::Started)) => Resume::Back,
        Ok(Ok(service::Resumed::SwitchedOff)) => Resume::Off,
        Ok(Err(e)) | Err(e) if refusal_for(&e.code) => Resume::Refused,
        Ok(Err(_)) | Err(_) => Resume::Failed,
    };
    if !matches!(out, Resume::Refused | Resume::Failed) {
        return out;
    }
    batonly_core::elog!("batonly-desktop: update: sharing could not be brought back");
    if is_windows(host) && connector_still_runs(host).await {
        return Resume::StillRunning;
    }
    out
}

/// Whether a connector holds the folder now, or this account's program may be
/// about to start one. `false` when it cannot be told.
async fn connector_still_runs<R>(host: &Host<R>) -> bool
where
    R: Runner + Clone + Send + 'static,
{
    let mut h = host.clone();
    let runs = off_main(STATE_WITHIN, move || {
        let dir = unit_dir(&h).ok()?;
        let mut env = h.env().ok()?;
        Some(service::runs_or_may_start(&mut env, &dir))
    })
    .await;
    runs.ok().flatten().unwrap_or(false)
}

/// At the app's start (Windows): sharing the app stopped for an update that
/// nothing started again is brought back, never switched on
/// ([`service::resume_left_by_update`]). The words to show, if any.
pub(crate) async fn bring_back_after_update<R>(host: &Host<R>) -> Option<&'static str>
where
    R: Runner + Clone + Send + 'static,
{
    if !is_windows(host) {
        return None;
    }
    let mut h = host.clone();
    let done = off_main(STOP_WITHIN + START_WITHIN, move || {
        let dir = unit_dir(&h)?;
        let mut env = h.env()?;
        service::resume_left_by_update(&mut env, &dir).map_err(|e| service_error(&e))
    })
    .await;
    match done {
        Ok(Ok(None)) => None,
        Ok(Ok(Some(service::Resumed::Started))) => Some(BACK_AFTER_UPDATE_TEXT),
        Ok(Ok(Some(service::Resumed::SwitchedOff))) => Some(OFF_AFTER_UPDATE_TEXT),
        // No connector folder: nothing of ours was stopped.
        Ok(Err(e)) if matches!(e.code.as_str(), "no_connector" | "service_not_set_up") => None,
        Ok(Err(e)) | Err(e) => {
            batonly_core::elog!(
                "batonly-desktop: sharing stopped for an update was not started again ({})",
                e.code
            );
            Some(NOT_BACK_AFTER_UPDATE_TEXT)
        }
    }
}

/// Show `words` in a system dialog with one button.
fn tell(app: &AppHandle, words: &str) {
    use tauri_plugin_dialog::DialogExt as _;
    app.dialog()
        .message(confirm::message_text(words, confirm::MESSAGE_IS_FORMAT))
        .title("Batonly sharing")
        .show(|_| {});
}

/// Service calls that may be running at once, a timed-out one included
/// (it goes on after the app stopped waiting). The library serializes the
/// operations, so more than this are all waiting behind a stuck one. (Tests
/// share the process and its counter, so they get no bound here; the bound
/// has its own test over its own counter.)
const MAX_IN_FLIGHT: usize = if cfg!(test) { usize::MAX } else { 4 };

/// Calls running now, counted until the call itself ends.
static IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Run `f` on its own thread and wait for it, off the async threads, for
/// at most `limit`: then [`code::SERVICE_CALL_TIMEOUT`], while `f` runs to
/// its end (the library bounds each manager command with a deadline, so it
/// does end). At most [`MAX_IN_FLIGHT`] calls run at once: beyond that the
/// answer is [`code::SERVICE_CALLS_PENDING`], nothing started.
async fn off_main<T: Send + 'static>(
    limit: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, DecideError> {
    off_main_counted(&IN_FLIGHT, MAX_IN_FLIGHT, limit, f).await
}

/// [`off_main`] for a short read of the state, within [`STATE_WITHIN`] (the start error's log read, #1473).
pub(crate) async fn off_main_state<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, DecideError> {
    off_main_read(f).await
}

/// Polled state reads that may run at once (#1842, Tess, Windows 11): the
/// window's `connector_state` ([`current_in`]) and the start error's read;
/// kept apart from [`MAX_IN_FLIGHT`]. On Windows a read with no sign-in task yet
/// lists every scheduled task, which can take long; the main window reads
/// on each focus and state event, and those reads used to fill all of
/// [`MAX_IN_FLIGHT`], so the turn-on's own install was refused at once with
/// [`code::SERVICE_CALLS_PENDING`]. Now reads wait for reads only: a read
/// refused here is a failed re-read, and the screen keeps what it shows.
const MAX_READS: usize = if cfg!(test) { usize::MAX } else { 2 };

/// Polled state reads running now ([`MAX_READS`]).
static READS_IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// [`off_main`] for a polled read of the state ([`current`], the start
/// error's read), within [`STATE_WITHIN`], over [`READS_IN_FLIGHT`].
async fn off_main_read<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, DecideError> {
    off_main_counted(&READS_IN_FLIGHT, MAX_READS, STATE_WITHIN, f).await
}

/// A service call slower than this is written to app.log with its time
/// (#1842), so a slow Windows call shows where the time went.
const SLOW_CALL: Duration = Duration::from_secs(5);

/// Gives a place of [`off_main_counted`] back when the call ends, a panic
/// included.
struct Place(&'static std::sync::atomic::AtomicUsize);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// [`off_main`] over its own counter (tests use theirs).
async fn off_main_counted<T: Send + 'static>(
    counter: &'static std::sync::atomic::AtomicUsize,
    max: usize,
    limit: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, DecideError> {
    use std::sync::atomic::Ordering::SeqCst;
    if counter
        .try_update(SeqCst, SeqCst, |n| (n < max).then_some(n + 1))
        .is_err()
    {
        // #1842: a refusal was silent; app.log now says it.
        batonly_core::elog!(
            "batonly-desktop: service call refused: {} still running (limit {max})",
            counter.load(SeqCst)
        );
        return Err(coded(code::SERVICE_CALLS_PENDING, json!({"limit": max})));
    }
    let place = Place(counter);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("batonly-service".into())
        .spawn(move || {
            // The place is given back when this thread ends, on every path
            // (an answer, an error, a panic, or after the app stopped
            // waiting).
            let _place = place;
            let started = std::time::Instant::now();
            let _ = tx.send(f());
            let took = started.elapsed();
            if took >= SLOW_CALL {
                batonly_core::elog!(
                    "batonly-desktop: service call took {:.1} s",
                    took.as_secs_f32()
                );
            }
        })
        .map_err(|_| DecideError::code("internal"))?;
    tauri::async_runtime::spawn_blocking(move || rx.recv_timeout(limit))
        .await
        .map_err(|_| DecideError::code("internal"))?
        .map_err(|e| match e {
            std::sync::mpsc::RecvTimeoutError::Timeout => {
                batonly_core::elog!(
                    "batonly-desktop: service call: no answer within {} s; it goes on",
                    limit.as_secs()
                );
                coded(
                    code::SERVICE_CALL_TIMEOUT,
                    json!({"waited_s": limit.as_secs()}),
                )
            }
            std::sync::mpsc::RecvTimeoutError::Disconnected => DecideError::code("internal"),
        })
}

/// § 5.7 step 2 for `dir`, with the last exit for a stopped unit. With no
/// service manager (Windows) it is `no_service` when set up, as
/// `service::setup_state` decides; otherwise [`service::state`] and, when
/// stopped, [`service::status`]'s `last_exit`.
pub(crate) fn setup<R: Runner>(
    host: &mut Host<R>,
    dir: &Path,
) -> Result<(SetupState, Option<String>), DecideError> {
    if let Err(e) = &host.platform
        && e.code == ServiceErrorCode::UnsupportedOs
    {
        let set_up = device_dir::has_connector_state(dir)
            .map_err(|_| coded("service_io", json!({"path": dir.to_string_lossy()})))?;
        let st = if set_up {
            SetupState::NoService
        } else {
            SetupState::NotSetUp
        };
        return Ok((st, None));
    }
    let mut env = host.env()?;
    let st = service::state(&mut env, dir).map_err(|e| service_error(&e))?;
    let last_exit = match st {
        SetupState::Installed { running: false, .. } => {
            service::status(&mut env).ok().and_then(|s| s.last_exit)
        }
        _ => None,
    };
    Ok((st, last_exit))
}

/// The window's state for step 2's answer when the socket is not tried.
fn from_setup(st: &SetupState, last_exit: Option<String>) -> State {
    match st {
        SetupState::NotSetUp => State::NotSetUp,
        SetupState::NoService => State::NoService,
        SetupState::NotInstalled { reason } => State::NotInstalled { reason: *reason },
        SetupState::Installed { unit_problem, .. } => State::InstalledStopped {
            unit_problem: unit_problem.clone(),
            last_exit,
        },
        SetupState::Disabled { unit_problem } => State::Disabled {
            unit_problem: unit_problem.clone(),
        },
    }
}

/// Steps 1 and 2: done, or the socket to try (step 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Plan {
    Done(ConnectorState),
    /// Step 2 says running, or step 1 does (a connector run by hand).
    Probe(ConnectorState),
}

/// Steps 1 and 2 (§ 5.7): the lookup's answer `found`, then, for a folder
/// that is set up, `setup` (step 2). The socket is tried when the service
/// manager reports the unit running or the connector holds its lock
/// (`found.running`, which a connector run in a terminal does too); a
/// step 2 that failed while the connector runs leaves the socket to
/// decide, with no `setup`.
pub(crate) fn plan(
    found: Result<Found, DiscoveryError>,
    setup: impl FnOnce(&Path) -> Result<(SetupState, Option<String>), DecideError>,
) -> Plan {
    let found = match found {
        Ok(f) => f,
        Err(e) => {
            return Plan::Done(ConnectorState::bare(State::Refused {
                code: e.code.to_owned(),
                params: e.params,
            }));
        }
    };
    let with = |state: State, setup: Option<SetupState>| ConnectorState {
        state,
        setup,
        source: Some(found.source),
        notes: found.notes.clone(),
    };
    if !found.set_up {
        return Plan::Done(with(State::NotSetUp, None));
    }
    match setup(&found.dir) {
        Err(_) if found.running => Plan::Probe(with(State::Starting, None)),
        Err(e) => Plan::Done(with(
            State::Refused {
                code: e.code,
                params: e.params,
            },
            None,
        )),
        Ok((st, last_exit)) => {
            let installed_running = matches!(st, SetupState::Installed { running: true, .. });
            if found.running || installed_running {
                Plan::Probe(with(State::Starting, Some(st)))
            } else {
                Plan::Done(with(from_setup(&st, last_exit), Some(st)))
            }
        }
    }
}

/// Step 3's answer (`probe`: the `hello`'s `restart_needed`, or why the
/// socket can't be used) on top of a [`Plan::Probe`].
pub(crate) fn finish(mut at: ConnectorState, probe: Result<bool, Unreached>) -> ConnectorState {
    let unit_problem = match &at.setup {
        Some(
            SetupState::Installed { unit_problem, .. } | SetupState::Disabled { unit_problem },
        ) => unit_problem.clone(),
        _ => None,
    };
    at.state = match probe {
        Ok(restart_needed) => State::Running {
            restart_needed,
            unit_problem,
            paused: None,
        },
        Err(Unreached::Unreachable(e)) => State::Unreachable {
            code: e.code,
            params: e.params,
        },
        // The lookup's own refusal (`data_dir_ambiguous`).
        Err(Unreached::NotFound(Some(e))) => State::Refused {
            code: e.code,
            params: e.params,
        },
        Err(Unreached::ConnectFailed) => State::ConnectFailed,
        Err(Unreached::NeedsRestart) => State::NeedsRestart,
        Err(Unreached::Starting) => State::Starting,
        Err(Unreached::NotFound(None)) => State::NotSetUp,
        // The lock is not held (yet): starting while the service manager
        // says running; otherwise it has just ended, and step 2 stands.
        Err(Unreached::NotRunning) => match &at.setup {
            Some(SetupState::Installed { running: true, .. }) | None => State::Starting,
            Some(st) => from_setup(st, None),
        },
        Err(e @ Unreached::NotServed(_)) => {
            let e = e.error();
            State::Unreachable {
                code: e.code,
                params: e.params,
            }
        }
    };
    at
}

/// The whole state: steps 1 and 2 off the async threads, then step 3 over
/// the socket when they say so (`client`; without one, as `connect_failed`).
pub(crate) async fn current<R>(
    host: &Host<R>,
    client: Option<&Arc<Client>>,
) -> Result<ConnectorState, DecideError>
where
    R: Runner + Clone + Send + 'static,
{
    current_in(host, client, false).await
}

/// [`current`] for the window's polled read (`connector_state`, #1842): over
/// the reads' own places ([`MAX_READS`]), and with the Windows query's
/// absence cache on (`service::polled_read`). Every other caller (the watch
/// loop, `republish` after an action, the tray) reads as before.
async fn current_in<R>(
    host: &Host<R>,
    client: Option<&Arc<Client>>,
    polled: bool,
) -> Result<ConnectorState, DecideError>
where
    R: Runner + Clone + Send + 'static,
{
    // #1811: numbered at its start, so an answer that ends late never
    // replaces a newer one ([`OneRead::remember`]).
    let ticket = ONE_READ.ticket();
    let mut h = host.clone();
    let read = move || {
        let found = (h.locate)();
        // C94: the connector's own record that its copies for friends wait for OpenClaw (read-only, fresh only).
        let copies_wait = found
            .as_ref()
            .is_ok_and(|f| f.set_up && batonly_connector::daemon::copies_wait_for_openclaw(&f.dir));
        let gateway_dir = found
            .as_ref()
            .ok()
            .filter(|f| f.set_up)
            .map(|f| f.dir.clone());
        // A unit whose folder holds no setup any more (deleted by hand) is
        // not "never set up": it can still be switched off and removed.
        let orphan = matches!(&found, Ok(f) if !f.set_up) && recorded_dir(&h).is_some();
        let planned = if orphan {
            Plan::Done(ConnectorState::bare(State::Refused {
                code: "service_not_set_up".to_owned(),
                params: Map::new(),
            }))
        } else {
            plan(found, |dir| setup(&mut h, dir))
        };
        let stopped = h.env().is_ok_and(|env| service::stopped_by_update(&env));
        // C87: the connector's record that OpenClaw's gateway has not answered for a while (read-only, fresh only).
        let gateway = gateway_dir
            .as_deref()
            .and_then(batonly_connector::daemon::gateway_not_answering);
        (planned, stopped, copies_wait, gateway)
    };
    let (planned, stopped, copies_wait, gateway) = if polled {
        off_main_read(move || service::polled_read(read)).await?
    } else {
        off_main(STATE_WITHIN, read).await?
    };
    let mut state = match planned {
        Plan::Done(st) => st,
        Plan::Probe(at) => {
            let probe = match client {
                Some(c) => c.probe().await,
                None => Err(Unreached::ConnectFailed),
            };
            let mut st = finish(at, probe);
            if let (State::Running { paused, .. }, Some(c)) = (&mut st.state, client) {
                *paused = c.paused();
            }
            st
        }
    };
    if stopped {
        state.notes.push(Coded {
            code: STOPPED_FOR_UPDATE,
            params: Map::new(),
        });
    }
    note_copies_wait(&mut state, copies_wait);
    note_gateway(&mut state, gateway);
    // Every fresh answer is the one a polled read asked meanwhile gets
    // ([`OneRead`]); tests share the process, so only the app's reads keep it.
    if !cfg!(test) {
        ONE_READ.remember(ticket, &state);
    }
    Ok(state)
}

/// Add [`COPIES_WAITING_FOR_OPENCLAW`] to a running service's state when its copies wait for OpenClaw (`wait`).
pub(crate) fn note_copies_wait(state: &mut ConnectorState, wait: bool) {
    if wait && matches!(state.state, State::Running { .. }) {
        state.notes.push(Coded {
            code: COPIES_WAITING_FOR_OPENCLAW,
            params: Map::new(),
        });
    }
}

/// Add [`OPENCLAW_NOT_ANSWERING`] to a running service's state when the connector says the gateway has not answered
/// for a while (`gateway`: `Some(copies)`, the friends' copies on or not).
pub(crate) fn note_gateway(state: &mut ConnectorState, gateway: Option<bool>) {
    if let Some(copies) = gateway
        && matches!(state.state, State::Running { .. })
    {
        let mut params = Map::new();
        params.insert("copies".to_owned(), json!(copies));
        state.notes.push(Coded {
            code: OPENCLAW_NOT_ANSWERING,
            params,
        });
    }
}

/// A note of the state (C87, #1772): the service runs, but OpenClaw's gateway has not answered for a while (the
/// connector's `daemon/gateway_down` record, fresh and at least 25 s old). `params.copies`: the friends' copies are on, so their cards wait. The record goes when the gateway answers, so
/// the note goes by itself. The tray and the "My agent" line both read it: one path.
pub(crate) const OPENCLAW_NOT_ANSWERING: &str = "openclaw_not_answering";

/// A note of the state (C94, #1802): the service runs, but its copies for friends are not in use because OpenClaw had
/// not answered when sharing started (the connector's `daemon/copies_start` record, fresh). The record is gone once the
/// copies are in use, so the note goes by itself.
pub(crate) const COPIES_WAITING_FOR_OPENCLAW: &str = "copies_waiting_for_openclaw";

/// One polled read of the state at a time (#1842, Tess, Windows 11): the
/// main window reads on each focus and state event; on Windows one read can
/// take long, and reads used to stack up. A read asked for while one runs is
/// not started: it waits for the running read to end, at most
/// [`WAIT_FOR_READ`] in all, and gets that read's answer, or a newer one
/// (#1811: never an older answer, which may be from before the event that
/// asked; #1890 at app start). If that read failed, one waiting read
/// becomes the read and the others wait for it; if none ends in time, it
/// reads itself. Every read is numbered at its start ([`OneRead::ticket`]):
/// an answer that ends after a newer one never replaces it ([`current`]
/// keeps its answers too).
pub(crate) struct OneRead {
    /// The number of the read running now, if any.
    running: std::sync::Mutex<Option<u64>>,
    /// The numbers given so far ([`OneRead::ticket`]).
    begun: std::sync::atomic::AtomicU64,
    /// The newest answer, with the number of its read.
    last: std::sync::Mutex<Option<(u64, ConnectorState)>>,
    /// How many reads have ended, and the signal that one did (#1890).
    ended: std::sync::Mutex<u64>,
    ended_signal: std::sync::Condvar,
}

/// How long a read asked for while the first one runs, with no answer yet,
/// waits for it (#1890). The first read takes at most [`STATE_WITHIN`] for
/// its service-manager part and then
/// [`crate::control_client::PROBE_WITHIN`] for the socket probe; this waits
/// longer than both together, so waiters are not let go while it can still
/// answer. The bound is for a read that never comes back.
const WAIT_FOR_READ: Duration = Duration::from_secs(45);

const _: () = assert!(
    WAIT_FOR_READ.as_secs()
        > STATE_WITHIN.as_secs() + crate::control_client::PROBE_WITHIN.as_secs()
);

impl OneRead {
    pub(crate) const fn new() -> Self {
        Self {
            running: std::sync::Mutex::new(None),
            begun: std::sync::atomic::AtomicU64::new(0),
            last: std::sync::Mutex::new(None),
            ended: std::sync::Mutex::new(0),
            ended_signal: std::sync::Condvar::new(),
        }
    }

    fn last(&self) -> std::sync::MutexGuard<'_, Option<(u64, ConnectorState)>> {
        self.last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn ended(&self) -> std::sync::MutexGuard<'_, u64> {
        self.ended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn running(&self) -> std::sync::MutexGuard<'_, Option<u64>> {
        self.running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The number of a read that starts now: higher than every number given
    /// before.
    pub(crate) fn ticket(&self) -> u64 {
        self.begun
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
            .wrapping_add(1)
    }

    /// Keep `st`, the answer of read `ticket`, unless a read that started
    /// later has answered already (#1811).
    pub(crate) fn remember(&self, ticket: u64, st: &ConnectorState) {
        let mut last = self.last();
        if last.as_ref().is_none_or(|(t, _)| *t < ticket) {
            *last = Some((ticket, st.clone()));
        }
    }

    /// The newest answer, if its read is `from` or started after it.
    fn answer_since(&self, from: u64) -> Option<ConnectorState> {
        self.last()
            .as_ref()
            .filter(|(t, _)| *t >= from)
            .map(|(_, st)| st.clone())
    }

    /// `read`, unless a read runs now: then that read's answer, or a newer
    /// one ([`OneRead`]).
    pub(crate) async fn read<F, Fut>(&'static self, read: F) -> Result<ConnectorState, DecideError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<ConnectorState, DecideError>>,
    {
        self.read_within(WAIT_FOR_READ, read).await
    }

    /// [`OneRead::read`] with its wait given (the tests make it short).
    async fn read_within<F, Fut>(
        &'static self,
        wait: Duration,
        read: F,
    ) -> Result<ConnectorState, DecideError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<ConnectorState, DecideError>>,
    {
        let deadline = std::time::Instant::now() + wait;
        // The read whose answer (or a newer one) this caller takes.
        let mut waited_for: Option<u64> = None;
        let ticket = loop {
            // A read ended while this one waited: its answer, or a newer
            // one, if it had one.
            if let Some(from) = waited_for
                && let Some(st) = self.answer_since(from)
            {
                return Ok(st);
            }
            // Taken before the running read is looked at: a read that ends
            // after this counts, also one that ends before the wait starts.
            let seen = *self.ended();
            let running = {
                let mut running = self.running();
                let Some(n) = *running else {
                    let t = self.ticket();
                    *running = Some(t);
                    break t;
                };
                n
            };
            waited_for = Some(running);
            // #1811, #1890: wait (off the async threads) for the running
            // read to end, within what is left of `wait`, and take its
            // answer: never an older one. After a read that failed this
            // goes round again: one of the waiting reads becomes the read,
            // the others wait for it.
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let woke = !left.is_zero()
                && tauri::async_runtime::spawn_blocking(move || {
                    let n = self.ended();
                    let (n, _) = self
                        .ended_signal
                        .wait_timeout_while(n, left, |n| *n == seen)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    *n != seen
                })
                .await
                .unwrap_or(false);
            if !woke {
                // The running read did not end in time: read too (it still
                // ends the run when it ends).
                return read().await;
            }
        };
        let _ends = Ends(self);
        let r = read().await;
        if let Ok(st) = &r {
            self.remember(ticket, st);
        }
        r
    }
}

/// Ends [`OneRead`]'s read, on every path (an error, or the caller gone):
/// clears the running read and wakes the reads waiting for it (#1890).
struct Ends(&'static OneRead);

impl Drop for Ends {
    fn drop(&mut self) {
        *self.0.running() = None;
        let mut n = self.0.ended();
        *n = n.wrapping_add(1);
        self.0.ended_signal.notify_all();
    }
}

/// The app's [`OneRead`] for `connector_state`.
static ONE_READ: OneRead = OneRead::new();

/// A note of the state: the app stopped sharing for an update and nothing has
/// started it again yet (the terms screen says so, G14A2-4).
pub(crate) const STOPPED_FOR_UPDATE: &str = "stopped_for_update";

/// The folder a service command acts on: found and set up, else
/// `no_connector`, or the lookup's code.
fn set_up_dir(found: Result<Found, DiscoveryError>) -> Result<PathBuf, DecideError> {
    match found {
        Err(e) => Err(coded(e.code, Value::Object(e.params))),
        Ok(f) if !f.set_up => Err(DecideError::code("no_connector")),
        Ok(f) => Ok(f.dir),
    }
}

/// Fresh: the folder, step 2's state and the unit file, for a command's
/// checks and its dialog; the platform's refusal first.
async fn fresh<R>(host: &Host<R>) -> Result<(PathBuf, SetupState, PathBuf), DecideError>
where
    R: Runner + Clone + Send + 'static,
{
    if let Err(e) = &host.platform {
        return Err(service_error(e));
    }
    let mut h = host.clone();
    off_main(STATE_WITHIN, move || {
        let dir = set_up_dir((h.locate)())?;
        let (st, _) = setup(&mut h, &dir)?;
        let unit = h
            .unit()
            .ok_or_else(|| coded("service_bad_path", json!({"path": "~"})))?;
        Ok((dir, st, unit))
    })
    .await?
}

/// The refusal for a unit start would not load, or that is not there: the
/// library's code for it, with the unit file's path (`problem` for an
/// unsafe one). `Ok(running)` for a unit that can be started.
pub(crate) fn startable(st: &SetupState, unit: &Path) -> Result<bool, DecideError> {
    let path = || json!({"path": unit.to_string_lossy()});
    match st {
        SetupState::NotSetUp => Err(DecideError::code("no_connector")),
        SetupState::NoService => Err(coded(
            ServiceErrorCode::UnsupportedOs.as_str(),
            json!({"os": std::env::consts::OS}),
        )),
        SetupState::NotInstalled { reason } => Err(coded(
            match reason {
                NotInstalledReason::Absent => ServiceErrorCode::NotInstalled,
                NotInstalledReason::Foreign => ServiceErrorCode::UnitForeign,
                NotInstalledReason::OtherDataDir => ServiceErrorCode::UnitOtherDataDir,
            }
            .as_str(),
            path(),
        )),
        SetupState::Installed {
            unit_problem: Some(UnitProblem::Changed),
            ..
        }
        | SetupState::Disabled {
            unit_problem: Some(UnitProblem::Changed),
        } => Err(coded(ServiceErrorCode::UnitChanged.as_str(), path())),
        SetupState::Installed {
            unit_problem: Some(UnitProblem::Unsafe(problem)),
            ..
        }
        | SetupState::Disabled {
            unit_problem: Some(UnitProblem::Unsafe(problem)),
        } => Err(coded(
            ServiceErrorCode::UnitUnsafe.as_str(),
            json!({"path": unit.to_string_lossy(), "problem": problem}),
        )),
        SetupState::Installed {
            running,
            unit_problem: None,
        } => Ok(*running),
        // Turning it on switches it back on: not running, startable.
        SetupState::Disabled { unit_problem: None } => Ok(false),
    }
}

/// `{action}`.
fn acted(a: &str) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("action".to_owned(), json!(a));
    m
}

/// The question before sharing first goes on in the background, when the
/// task or file is made (install): Dee's "Keeping sharing on" (#1319, kept
/// unchanged by C44). Turning it back on (start) has its own
/// ([`BACK_ON_TITLE`]): whether the task or file is installed tells the two
/// apart, so one installed from a terminal is asked the second, and one
/// removed and set up again the first once more (Dee accepted both).
const KEEP_SHARING_TITLE: &str = "Keep sharing when the app is closed?";
const KEEP_SHARING_WORDS: &str = "Batonly keeps sharing while this window is closed and after you \
     restart the computer. You can turn it off in Settings, under Sharing.";

/// C44 (Dee, handover 6.12, "Turning sharing back on"): start's question,
/// for an owner whose sharing is installed and switched off. Item 2456: the
/// text is the same whether or not somebody is paired.
pub(crate) const BACK_ON_TITLE: &str = "Turn sharing on?";
pub(crate) const BACK_ON_WORDS: &str = "People you invite can ask your agent for help.";
pub(crate) const BACK_ON_NOBODY_WORDS: &str = "People you invite can ask your agent for help.";

/// Whether any device is paired with the connector whose data folder is
/// `dir` (its `peers` folder, read from disk: sharing is off, so its socket
/// can't answer). A folder or file that can't be read counts as somebody:
/// the question then keeps its usual text.
pub(crate) fn anybody_paired(dir: &Path) -> bool {
    let (peers, problems) = batonly_relay_client::device_dir::DataDir::new(dir).load_peers();
    !peers.is_empty() || !problems.is_empty()
}

/// Start's question ([`BACK_ON_TITLE`]) and restart's ("Restart
/// sharing?", the words of the only button that leads to it, under
/// "Sharing needs a restart").
pub(crate) fn turn_on_question(
    dir: &Path,
    _unit: &Path,
    restart: bool,
    _task: Option<&str>,
) -> Question {
    // Nothing here is installed or downloaded: the program is part of
    // Batonly, so no "install" or "service" (#1319). No folder, file,
    // program path, command line or account id (C48).
    let m = if restart {
        "Sharing stops for a moment and starts again. Cards your agent is working on stop, and \
         your friends can pass them again."
            .to_owned()
    } else if anybody_paired(dir) {
        BACK_ON_WORDS.to_owned()
    } else {
        BACK_ON_NOBODY_WORDS.to_owned()
    };
    Question {
        target: if restart {
            "connector_restart".to_owned()
        } else {
            "connector_start".to_owned()
        },
        title: if restart {
            "Restart sharing?"
        } else {
            BACK_ON_TITLE
        },
        message: m,
        yes: if restart {
            "Restart sharing"
        } else {
            "Turn on"
        },
    }
}

/// Install's question: the same words as the start's, and one plain line
/// when the app's own checks found something about where Batonly is kept.
/// Never the program's path, a command line, a folder or an account id.
pub(crate) fn install_question(
    _task: Option<&str>,
    _spec: &ServiceSpec,
    _unit: &Path,
    warnings: &[String],
) -> Question {
    let mut m = KEEP_SHARING_WORDS.to_owned();
    if !warnings.is_empty() {
        m.push_str("\n\nIf sharing stops after you update Batonly, turn it on again.");
    }
    Question {
        target: "connector_install".to_owned(),
        title: KEEP_SHARING_TITLE,
        message: m,
        yes: "Turn on",
    }
}

fn is_windows<R>(host: &Host<R>) -> bool {
    host.platform == Ok(Platform::Windows)
}

/// This account's sign-in task, for the dialogs: `None` off Windows; the
/// name without the account id when the account could not be read.
async fn sign_in_task<R>(host: &Host<R>) -> Option<String>
where
    R: Runner + Clone + Send + 'static,
{
    if !is_windows(host) {
        return None;
    }
    let mut h = host.clone();
    let name = off_main(STATE_WITHIN, move || {
        h.env()
            .ok()
            .and_then(|mut env| service::sign_in_task_name(&mut env))
    })
    .await;
    Some(
        name.ok()
            .flatten()
            .unwrap_or_else(|| service::WINDOWS_TASK_NAME.to_owned()),
    )
}

/// `spec` (a unit the APP writes) with the entries of the `PATH` that the
/// unit already there for this folder records (`recorded`) first, then the
/// app's own, each once (#1351). The app's `PATH` is whatever it was
/// started with: from Finder or the Dock only the system folders, so a
/// rewrite (turning sharing on, an update) would drop the folders a
/// terminal install recorded, where a setup without `openclaw_bin` or
/// `hermes_bin` finds its program. This only restores the `PATH` from
/// before the rewrite; it says nothing about whether its folders, or the
/// programs found in them, can be trusted.
/// A terminal install does not come here: it records that terminal's
/// `PATH`. `None` (no unit, another's, Windows): `spec` as it is.
fn with_recorded_path(
    spec: ServiceSpec,
    recorded: Option<&str>,
) -> Result<ServiceSpec, DecideError> {
    let Some(recorded) = recorded.filter(|r| !r.is_empty()) else {
        return Ok(spec);
    };
    let env = spec
        .env
        .into_iter()
        .map(|(k, v)| {
            if k == "PATH" {
                // The same rules as every recorded `PATH`: absolute entries
                // only, none with `:` or a control character, each once.
                let both = format!("{recorded}:{v}");
                (k, service::service_path(Some(std::ffi::OsStr::new(&both))))
            } else {
                (k, v)
            }
        })
        .collect();
    ServiceSpec::new(spec.exe, spec.data_dir, env).map_err(|e| service_error(&e))
}

/// `spec` with the program's own folder first on the service's `PATH`: an
/// app started from the Dock has a short `PATH`, and the runtimes
/// (`openclaw`, `hermes`, `node`) are usually installed beside `batonly`.
fn with_program_on_path(spec: ServiceSpec) -> Result<ServiceSpec, DecideError> {
    let Some(folder) = spec.exe.parent().and_then(Path::to_str).map(str::to_owned) else {
        return Ok(spec);
    };
    let env = spec
        .env
        .into_iter()
        .map(|(k, v)| {
            if k == "PATH" && !v.split(':').any(|e| e == folder) && !folder.contains(':') {
                (k, format!("{folder}:{v}"))
            } else {
                (k, v)
            }
        })
        .collect();
    ServiceSpec::new(spec.exe, spec.data_dir, env).map_err(|e| service_error(&e))
}

/// "Turn on" (`connector_start`): the fresh state must be an installed
/// unit start would load (else its code, nothing asked); running already:
/// `already_running`, nothing asked; else the dialog, and
/// [`service::start`] only on its yes.
pub(crate) async fn start<R, F, Fut>(
    host: &Host<R>,
    ask: F,
) -> Result<Map<String, Value>, DecideError>
where
    R: Runner + Clone + Send + 'static,
    F: FnOnce(Question) -> Fut,
    Fut: Future<Output = Answer>,
{
    let (dir, st, unit) = fresh(host).await?;
    if startable(&st, &unit)? {
        return Ok(acted(Action::AlreadyRunning.as_str()));
    }
    let task = sign_in_task(host).await;
    if let Some(c) = ask(turn_on_question(&dir, &unit, false, task.as_deref()))
        .await
        .refusal()
    {
        return Err(DecideError::code(c));
    }
    // A unit switched off is switched on again (both domains), then started.
    let was_off = matches!(st, SetupState::Disabled { .. });
    let mut h = host.clone();
    let action = off_main(START_WITHIN, move || {
        let mut env = h.env()?;
        if was_off {
            service::enable(&mut env, &dir)
        } else {
            service::start(&mut env, &dir)
        }
        .map_err(|e| service_error(&e))
    })
    .await??;
    Ok(acted(action.as_str()))
}

/// `connector_restart` (§ 5.7's `needs_restart`): as [`start`], but asked
/// whether it runs or not, and [`service::restart`] on the yes.
pub(crate) async fn restart<R, F, Fut>(
    host: &Host<R>,
    ask: F,
) -> Result<Map<String, Value>, DecideError>
where
    R: Runner + Clone + Send + 'static,
    F: FnOnce(Question) -> Fut,
    Fut: Future<Output = Answer>,
{
    let (dir, st, unit) = fresh(host).await?;
    startable(&st, &unit)?;
    let task = sign_in_task(host).await;
    if let Some(c) = ask(turn_on_question(&dir, &unit, true, task.as_deref()))
        .await
        .refusal()
    {
        return Err(DecideError::code(c));
    }
    let mut h = host.clone();
    let action = off_main(START_WITHIN, move || {
        let mut env = h.env()?;
        service::restart(&mut env, &dir).map_err(|e| service_error(&e))
    })
    .await??;
    Ok(acted(action.as_str()))
}

/// Install (or install again, for a unit that was changed or is unsafe)
/// and start; since C44 part 3b reached only through
/// `turn_on::sharing_turn_on`, whose one question answers `ask`. Refused with nothing asked for a
/// folder that is not set up, a unit that is not ours or serves another
/// folder, no `batonly` program found ([`code::PROGRAM_NOT_FOUND`]), or a
/// spec the library refuses (`service_bad_env` when the config reads a
/// key from a variable the app can't pass: install from the terminal with
/// `--env` then). Else `ask` (the turn-on's yes), and
/// [`service::install`] runs only on its yes.
pub(crate) async fn install<R, F, Fut>(
    host: &Host<R>,
    ask: F,
) -> Result<Map<String, Value>, DecideError>
where
    R: Runner + Clone + Send + 'static,
    F: FnOnce(Question) -> Fut,
    Fut: Future<Output = Answer>,
{
    // #1842: each step to app.log, with its time.
    let started = std::time::Instant::now();
    let step = |what: &str| turn_on_step(started, what);
    step("install: reading the service state");
    let (dir, st, unit) = fresh(host).await.inspect_err(|e| step(&e.code))?;
    match &st {
        SetupState::NotInstalled {
            reason: NotInstalledReason::Absent,
        }
        | SetupState::Installed { .. }
        | SetupState::Disabled { .. } => {}
        other => {
            startable(other, &unit)?;
        }
    }
    let dirs = host.program_dirs.clone();
    let home = host.home.clone();
    let windows = is_windows(host);
    let mut reader = host.clone();
    step("install: finding the program");
    let (spec, warnings) = off_main(STATE_WITHIN, move || {
        let Some(program) = find_program(&dirs) else {
            let looked: Vec<String> = dirs
                .iter()
                .map(|d| d.to_string_lossy().into_owned())
                .collect();
            return Err(coded(code::PROGRAM_NOT_FOUND, json!({"looked_in": looked})));
        };
        // The same guard for every way in: the program must not be on a disk
        // image, in Downloads or in a translocated copy (G10, S-2).
        // Windows: judged, and written into the task, by where it really is
        // (a link or junction to a share is a share), in the ordinary form
        // Task Scheduler takes (no `\\?\`).
        let (program, home) = if cfg!(windows) {
            // The profile too: it may itself be reached through a junction.
            let home = home.map(|h| h.canonicalize().unwrap_or(h));
            (
                real_windows_program(&program, program.canonicalize())?,
                home,
            )
        } else {
            (program, home)
        };
        let program = lasting_program(&program, home.as_deref())?;
        let mut warnings = Vec::new();
        let spec =
            service::spec_for(&dir, &program, &[], &mut warnings).map_err(|e| service_error(&e))?;
        // A Windows task has no `PATH` of its own (and no unit to read).
        let recorded = if windows {
            None
        } else {
            reader
                .env()
                .ok()
                .and_then(|env| service::unit_path_var(&env, &dir))
        };
        let spec = with_recorded_path(spec, recorded.as_deref())?;
        // Bound to this copy of the program: if the app is dragged away and
        // installed again, the connector does not serve on (G16).
        let spec = pinned_spec(
            spec,
            &program,
            home.as_deref(),
            windows,
            cfg!(target_os = "macos"),
        )?;
        cellar_warning(&program, &mut warnings);
        Ok((spec, warnings))
    })
    .await
    .inspect_err(|e| step(&e.code))?
    .inspect_err(|e| step(&e.code))?;
    let task = sign_in_task(host).await;
    step("install: asking");
    if let Some(c) = ask(install_question(task.as_deref(), &spec, &unit, &warnings))
        .await
        .refusal()
    {
        return Err(DecideError::code(c));
    }
    step("install: installing");
    let mut h = host.clone();
    off_main(START_WITHIN, move || {
        let mut env = h.env()?;
        service::install(&mut env, &spec, false).map_err(|e| service_error(&e))
    })
    .await
    .inspect_err(|e| step(&e.code))?
    .inspect_err(|e| step(&e.code))?;
    step("install: installed");
    Ok(acted("installed"))
}

/// "Turn off the connector" (D5, `connector_turn_off`): [`service::disable`],
/// no dialog (it only reduces access; the window confirms in its own
/// words). It stays off, also across a login, until turned on (G6).
pub(crate) async fn turn_off<R>(host: &Host<R>) -> Result<Map<String, Value>, DecideError>
where
    R: Runner + Clone + Send + 'static,
{
    if let Err(e) = &host.platform {
        return Err(service_error(e));
    }
    let mut h = host.clone();
    let (action, dir) = off_main(STOP_WITHIN, move || {
        let dir = unit_dir(&h)?;
        let mut env = h.env()?;
        // Switched off across logins on every system: on Linux too, since
        // C52 (#1523), so a login does not start it again.
        service::disable(&mut env, &dir)
            .map(|a| (a, dir))
            .map_err(|e| service_error(&e))
    })
    .await??;
    put_back_after_stop(&dir).await;
    Ok(acted(action.as_str()))
}

/// Sharing stopped (turned off, or removed): put back what it changed on
/// the owner's own OpenClaw agents (C61), by itself, with no terminal and
/// no question. The stop has happened either way; a failure is marked for
/// the line next to the sharing switch (Dee, 14 Dec), and tried again when
/// the app starts, at the next stop, or with "Put them back".
async fn put_back_after_stop(dir: &std::path::Path) {
    let _ = batonly_connector::daemon::openclaw_defaults::put_back(dir, true).await;
}

/// "Take sharing off this computer" (before C52, "Stop sharing and remove from this computer") (`connector_remove`, G16):
/// stop, switch off (every system), take the service away ([`service::uninstall`]).
/// The data folder (the pairings, the grants, the keys' files) is left as it
/// is, and its path is given back so the window can say where it is. No
/// dialog (it only reduces access; the window confirms in its own words).
/// A computer with no unit has nothing to remove: still `{action}`.
pub(crate) async fn remove<R>(host: &Host<R>) -> Result<Map<String, Value>, DecideError>
where
    R: Runner + Clone + Send + 'static,
{
    if let Err(e) = &host.platform {
        return Err(service_error(e));
    }
    let mut h = host.clone();
    let dir = off_main(STOP_WITHIN, move || {
        let dir = unit_dir(&h)?;
        let mut env = h.env()?;
        // Off first, so no login between the steps starts it. No unit is
        // not a failure: nothing to remove.
        match service::disable(&mut env, &dir) {
            Ok(_) => {}
            Err(e) if e.code == ServiceErrorCode::NotInstalled => {}
            Err(e) => return Err(service_error(&e)),
        }
        service::uninstall(&mut env).map_err(|e| service_error(&e))?;
        Ok::<PathBuf, DecideError>(dir)
    })
    .await??;
    put_back_after_stop(&dir).await;
    // Stop sharing also takes back the own-devices confirmation (G21).
    crate::own_devices::clear(&dir);
    let mut m = acted("removed");
    // A folder deleted by hand is not said to be kept.
    let kept = dir.is_dir().then(|| dir.to_string_lossy());
    m.insert("data_dir".to_owned(), json!(kept));
    Ok(m)
}

/// The state last sent with [`CONNECTOR_STATE_EVENT`], shared by the look
/// and the commands, so each change is sent once.
#[derive(Debug, Default)]
pub struct Shown(Mutex<Option<ConnectorState>>);

impl Shown {
    /// Whether `st` differs from what was last sent; it is kept as sent.
    pub(crate) fn changed(&self, st: &ConnectorState) -> bool {
        let mut last = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if last.as_ref() == Some(st) {
            return false;
        }
        *last = Some(st.clone());
        true
    }
}

/// Whether nothing is sharing right now: no connector holds its lock. A
/// stopped task counts (`nothingSharing` in `shareFlow.ts`); the tray still
/// says "not running" for it, not "off" ([`tray_line`]).
fn nothing_sharing(st: &State) -> bool {
    matches!(
        st,
        State::InstalledStopped { .. }
            | State::Disabled { .. }
            | State::NotInstalled { .. }
            | State::NotSetUp
            | State::NoService
    )
}

/// The service belongs to another connector folder than the one looked at
/// (`otherFolder` in `shareFlow.ts`): whether it runs isn't known.
fn other_folder(st: &ConnectorState) -> bool {
    matches!(
        st.setup,
        Some(SetupState::NotInstalled {
            reason: NotInstalledReason::OtherDataDir
        })
    )
}

/// Whether Settings offers to turn sharing off: a service is set up
/// (running or switched off), or that can't be told while a connector may
/// run (`hasServiceToStop` in `shareFlow.ts`).
fn has_service_to_stop(st: &ConnectorState) -> bool {
    if other_folder(st) {
        return true;
    }
    match &st.setup {
        Some(setup) => matches!(
            setup,
            SetupState::Installed { .. } | SetupState::Disabled { .. }
        ),
        None => !matches!(
            st.state,
            State::NotSetUp | State::NoService | State::NotInstalled { .. }
        ),
    }
}

/// What the tray says of sharing for `st`, the state the Settings card
/// reads (#1316). The menu offers to turn sharing off where Settings does
/// and sharing isn't already off (#1498). Only a state that is on or off is said to be: starting,
/// a needed restart and anything unread are said as they are. None where
/// sharing was never set up on this computer: nothing to say then.
#[must_use]
// The tray itself says `tray_line_after` (C106); the tests read the line without the clock.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn tray_line(st: &ConnectorState) -> Option<SharingLine> {
    tray_line_after(st, None)
}

/// C106 (#1853, Petra's Must; Tess, Windows, 17 Dec): how long a starting
/// connector may have its socket not up yet and still be said as starting:
/// the window's start watch (`SHARING_WATCH.forMs` in `shareFlow.ts`).
pub(crate) const START_WATCH: Duration = Duration::from_secs(120);

/// C106: the service manager says the sharing task runs, but its socket
/// does not answer yet (`connect_failed`): the connector is starting, right
/// after the app starts or after "Turn sharing on" (`socketNotUpYet` in
/// `shareFlow.ts`). With no task running it is not a start.
#[must_use]
pub(crate) fn socket_not_up_yet(st: &ConnectorState) -> bool {
    st.state == State::ConnectFailed
        && matches!(st.setup, Some(SetupState::Installed { running: true, .. }))
}

/// C106: for how long the states read in a row have been
/// [`socket_not_up_yet`] (`since` is when the first of them was read);
/// None, and `since` cleared, for any other state.
pub(crate) fn not_up_for(
    st: &ConnectorState,
    now: std::time::Instant,
    since: &mut Option<std::time::Instant>,
) -> Option<Duration> {
    if !socket_not_up_yet(st) {
        *since = None;
        return None;
    }
    Some(now.saturating_duration_since(*since.get_or_insert(now)))
}

/// When the tray first read the socket not up yet, in a row ([`not_up_for`]).
static NOT_UP_SINCE: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

/// [`tray_line`], where the socket has not been up for `not_up_for`
/// ([`not_up_for`]): within [`START_WATCH`] that is "Sharing is starting",
/// the tray's own words, never "Sharing isn't working".
#[must_use]
pub(crate) fn tray_line_after(
    st: &ConnectorState,
    not_up_for: Option<Duration>,
) -> Option<SharingLine> {
    if st.state == State::NotSetUp && !other_folder(st) {
        return None;
    }
    let sharing = match &st.state {
        _ if other_folder(st) => Sharing::CantTell,
        // C61: a pause shows before a pending restart, as the window's line does.
        State::Running {
            paused: Some(_), ..
        } => Sharing::Paused,
        State::Running {
            restart_needed: true,
            ..
        }
        | State::NeedsRestart => Sharing::OnNeedsRestart,
        // C87: running, the gateway not answering for a while: "Waiting for OpenClaw".
        State::Running { .. } if st.notes.iter().any(|n| n.code == OPENCLAW_NOT_ANSWERING) => {
            Sharing::WaitingForOpenClaw
        }
        State::Running { .. } => Sharing::On,
        State::Starting => Sharing::Starting,
        // C106: the task runs, its socket not up yet, within the start watch.
        State::ConnectFailed if not_up_for.is_some_and(|d| d < START_WATCH) => Sharing::Starting,
        // Set up and switched on, the connector not running: not "off"
        // (`sharingState` in `shareFlow.ts`).
        State::InstalledStopped { .. } => Sharing::NotRunning,
        State::Disabled { .. }
        | State::NotInstalled { .. }
        | State::NotSetUp
        | State::NoService => Sharing::Off,
        _ => Sharing::CantTell,
    };
    Some(SharingLine {
        sharing,
        // Where Settings offers it (#1482), but not under "Sharing is off"
        // (#1498): a switched-off task has nothing running to turn off.
        can_turn_off: has_service_to_stop(st) && sharing != Sharing::Off,
        // C52: under "Sharing is off", where the window can turn it on
        // too. Linux turns it on in a terminal: the line stands alone.
        can_turn_on: sharing == Sharing::Off && !cfg!(target_os = "linux"),
    })
}

/// What the tray says when the state couldn't be read: that it can't
/// tell, except when there is no connector to ask (simulated peers).
fn tray_line_err(e: &DecideError) -> Option<SharingLine> {
    (e.code != "no_connector").then_some(SharingLine {
        sharing: Sharing::CantTell,
        can_turn_off: true,
        can_turn_on: false,
    })
}

/// Tell the tray what a look at the state found (it keeps it only while
/// the state is watched).
fn tell_tray<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    r: Result<&ConnectorState, &DecideError>,
) {
    use tauri::Manager as _;
    if let Some(bg) = app.try_state::<crate::background::Background>() {
        bg.set_sharing(match r {
            Ok(st) => {
                // C106: a failed read says nothing of how long, so only a
                // state moves the clock.
                let up = not_up_for(
                    st,
                    std::time::Instant::now(),
                    &mut NOT_UP_SINCE
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
                tray_line_after(st, up)
            }
            Err(e) => tray_line_err(e),
        });
    }
}

/// Send `st` to the window when it changed, and to the tray.
pub(crate) fn publish<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    shown: &Shown,
    st: &ConnectorState,
) -> bool {
    tell_tray(app, Ok(st));
    let changed = shown.changed(st);
    if changed {
        let _ = app.emit_to(crate::windows::MAIN, CONNECTOR_STATE_EVENT, st);
    }
    changed
}

/// Look at the state again after a command and send it when it changed.
pub(crate) async fn republish<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    shown: &Shown,
    client: Option<&Arc<Client>>,
) {
    match current(&Host::system(), client).await {
        Ok(st) => {
            publish(app, shown, &st);
        }
        Err(e) => tell_tray(app, Err(&e)),
    }
}

/// The tray's "Turn sharing off" (#1316): the same turn-off as Settings,
/// Sharing (`connector_turn_off`), with no question first. It only narrows
/// what friends get (N10 § 2.3: stop sharing, any window, no question; C47
/// part C took the question away). The tray's line follows from the state looked
/// at again; a failure, or sharing still running (started another way),
/// is said in a dialog, as Settings says it. One at a time.
pub(crate) fn turn_off_from_tray(app: AppHandle, client: Arc<Client>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tauri::Manager as _;
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        struct Done;
        impl Drop for Done {
            fn drop(&mut self) {
                BUSY.store(false, Ordering::Release);
            }
        }
        let _done = Done;
        let host = Host::system();
        let said = tray_off(
            || turn_off(&host),
            || async {
                let now = current(&host, Some(&client)).await;
                if let Some(shown) = app.try_state::<Arc<Shown>>() {
                    match &now {
                        Ok(st) => {
                            publish(&app, &shown, st);
                        }
                        Err(e) => tell_tray(&app, Err(e)),
                    }
                }
                now
            },
        )
        .await;
        if let Some(said) = said {
            tray_tell(&app, said);
        }
    });
}

/// The tray's turn-off, in order: `off`, then `look` at the state again.
/// What to say after, if anything.
async fn tray_off<O, OF, L, LF>(off: O, look: L) -> Option<&'static str>
where
    O: FnOnce() -> OF,
    OF: Future<Output = Result<Map<String, Value>, DecideError>>,
    L: FnOnce() -> LF,
    LF: Future<Output = Result<ConnectorState, DecideError>>,
{
    let r = off().await;
    let now = look().await;
    match (&r, &now) {
        (Err(_), _) => Some(TRAY_OFF_FAILED),
        // Nothing answered, or it couldn't be read: nothing is known.
        (Ok(_), Err(_)) => Some(TRAY_UNCHECKED),
        (Ok(_), Ok(st)) if matches!(st.state, State::Refused { .. }) => Some(TRAY_UNCHECKED),
        (Ok(_), Ok(st)) if !nothing_sharing(&st.state) => Some(TRAY_STILL_ON),
        (Ok(_), Ok(_)) => None,
    }
}

/// Said when the tray's turn-off failed (Dee, 15 Dec: C52).
pub(crate) const TRAY_OFF_FAILED: &str =
    "Batonly couldn't turn sharing off. Try again, or open Batonly and turn it off in Settings.";
/// Said when the tray's turn-on failed (Dee, 15 Dec: C52). The menu then
/// reads "Sharing isn't working" with "See why…".
pub(crate) const TRAY_ON_FAILED: &str =
    "Batonly couldn't turn sharing on. Open Batonly to see why.";

/// The tray's "Turn sharing on" (C52), under "Sharing is off": the main
/// window's own turn-on (`connector_keep_sharing` with `on`), behind the
/// terms and its one system question ("Turn sharing on?", on a dialog of
/// its own: the window may be hidden). A turn-on that would set sharing
/// up again opens the `sharing` window on its turn-on screen instead, the
/// only place that installs (C44); terms not accepted open the window on
/// them. A No at the question does nothing; any other failure says
/// [`TRAY_ON_FAILED`]. One at a time.
pub(crate) fn turn_on_from_tray(app: AppHandle, client: Arc<Client>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tauri::Manager as _;
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        struct Done;
        impl Drop for Done {
            fn drop(&mut self) {
                BUSY.store(false, Ordering::Release);
            }
        }
        let _done = Done;
        if crate::terms::require(&app).is_err() {
            crate::background::show_main(&app);
            return;
        }
        let host = Host::system();
        let r = keep_sharing_from_main(&host, true, |q| confirm::ask_over(&app, q, false)).await;
        if let Some(shown) = app.try_state::<Arc<Shown>>() {
            republish(&app, &shown, Some(&client)).await;
        }
        match tray_on_next(r.as_ref().err().map(|e| e.code.as_str())) {
            TrayOnNext::Nothing => {}
            TrayOnNext::SharingWindow => {
                // C108: the sharing window opens with its question already
                // asked; "Turn on" there is the one yes.
                let _ = crate::sharing_window::open_view(&app, "turn_on_ask").await;
            }
            TrayOnNext::Say => tray_tell(&app, TRAY_ON_FAILED),
        }
    });
}

/// What follows the tray's turn-on, from its refusal code (`None`: done).
#[derive(Debug, PartialEq, Eq)]
enum TrayOnNext {
    Nothing,
    SharingWindow,
    Say,
}

fn tray_on_next(code: Option<&str>) -> TrayOnNext {
    match code {
        Some(TURN_ON_IN_SHARING_WINDOW) => TrayOnNext::SharingWindow,
        // Done; or the question's own refusals: a no, a closed or given-up
        // dialog, another question open, a yes too soon (nothing tried).
        None
        | Some(
            confirm::NOT_CONFIRMED
            | confirm::DIALOG_OPEN
            | confirm::WAIT
            | confirm::TIMED_OUT
            | confirm::TOO_FAST,
        ) => TrayOnNext::Nothing,
        Some(_) => TrayOnNext::Say,
    }
}
/// Said when sharing still runs after the tray turned it off (as Settings says it).
pub(crate) const TRAY_STILL_ON: &str = "Batonly turned off what it had set up, but sharing still looks to be running, started another way (for example by hand in a terminal). Batonly did not stop that.";

/// Said when sharing couldn't be checked after the tray turned it off (as Settings says it).
pub(crate) const TRAY_UNCHECKED: &str =
    "Batonly turned off what it had set up, but can't check whether anything is still sharing.";

/// A message of its own, not hung on the window (which may be hidden).
fn tray_tell(app: &AppHandle, text: &'static str) {
    use tauri_plugin_dialog::{DialogExt as _, MessageDialogButtons, MessageDialogKind};
    if let Some(hold) = confirm::hold_dialog() {
        app.dialog()
            .message(confirm::message_text(text, confirm::MESSAGE_IS_FORMAT))
            .title("Sharing")
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::Ok)
            .show(move |_| drop(hold));
    }
}

/// The state's look while the app runs (§ 5.7, § 5.4: no polling while
/// the socket is up). Up: looked at again when the events connection goes
/// down (a stop, a crash) and every five minutes (`restart_needed`). Not
/// up: after 2 s, doubling to 30 s while nothing changes, and at once when
/// the events connection comes up. The commands send their own change.
pub(crate) fn watch(app: AppHandle, shown: Arc<Shown>, client: Arc<Client>) {
    use tauri::Manager as _;
    /// The tray says nothing of sharing once nothing keeps it current.
    struct Unwatched(AppHandle);
    impl Drop for Unwatched {
        fn drop(&mut self) {
            if let Some(bg) = self.0.try_state::<crate::background::Background>() {
                bg.watch_sharing(false, None, None);
            }
        }
    }
    if let Some(bg) = app.try_state::<crate::background::Background>() {
        let (off_app, off_client) = (app.clone(), Arc::clone(&client));
        let (on_app, on_client) = (app.clone(), Arc::clone(&client));
        bg.watch_sharing(
            true,
            Some(Box::new(move || {
                turn_off_from_tray(off_app.clone(), Arc::clone(&off_client));
            })),
            Some(Box::new(move || {
                turn_on_from_tray(on_app.clone(), Arc::clone(&on_client));
            })),
        );
    }
    // A thread that can't start drops this with its closure.
    let unwatched = Unwatched(app.clone());
    let _ = std::thread::Builder::new()
        .name("batonly-connector-state".into())
        .spawn(move || {
            let _unwatched = unwatched;
            let host = Host::system();
            if let Some(words) = tauri::async_runtime::block_on(bring_back_after_update(&host)) {
                tell(&app, words);
            }
            let mut wait = LOOK_FIRST;
            loop {
                match tauri::async_runtime::block_on(current(&host, Some(&client))) {
                    Ok(st) => {
                        if publish(&app, &shown, &st) {
                            wait = LOOK_FIRST;
                        } else {
                            wait = (wait * 2).min(LOOK_MAX);
                        }
                    }
                    // What was read before is no longer known.
                    Err(e) => tell_tray(&app, Err(&e)),
                }
                if client.live_dir().is_some() {
                    client.wait_live_changed(true, LOOK_WHILE_LIVE);
                    wait = LOOK_FIRST;
                } else if client.wait_live_changed(false, wait) {
                    wait = LOOK_FIRST;
                }
            }
        });
}

/// C61 (Dee, 14 Dec): at every start of the app, when the last put-back of
/// what sharing changed on the owner's own OpenClaw agents failed, it is
/// tried again, only while sharing is off for good
/// ([`sharing_off_for_good`]), and not waiting: a connector that holds the
/// folder means sharing is on, and nothing is written. Terms accepted or not: it only gives the
/// owner's own settings back.
pub(crate) fn put_back_at_start() {
    tauri::async_runtime::spawn(async {
        let found = tauri::async_runtime::spawn_blocking(|| {
            let mut h = Host::system();
            let dir = unit_dir(&h).ok()?;
            sharing_off_for_good(&mut h, &dir).then_some(dir)
        })
        .await;
        let Ok(Some(dir)) = found else { return };
        if batonly_connector::daemon::openclaw_defaults::put_back_failed(&dir) {
            let _ = batonly_connector::daemon::openclaw_defaults::put_back(&dir, false).await;
        }
    });
}

/// Whether sharing is off and will not start by itself: the service is
/// switched off (every system; Linux since C52) or not installed. A
/// stopped service that is still switched on may start at any moment (a
/// login, Linux's user manager), so the
/// app-start retry leaves it to the next stop.
fn sharing_off_for_good<R: Runner>(h: &mut Host<R>, dir: &std::path::Path) -> bool {
    let Ok(mut env) = h.env() else { return false };
    matches!(
        service::state(&mut env, dir),
        Ok(SetupState::Disabled { .. } | SetupState::NotInstalled { .. })
    )
}

/// [`clear_stale_unit`] on its own thread at every start, terms accepted or
/// not: it only takes a service away (G14A2-4). With it, C61's retry of a
/// failed put-back ([`put_back_at_start`]), which only gives back.
pub(crate) fn clear_stale_unit_at_start() {
    put_back_at_start();
    let _ = std::thread::Builder::new()
        .name("batonly-stale-unit".into())
        .spawn(|| {
            if clear_stale_unit(&Host::system()) {
                batonly_core::elog!(
                    "batonly-desktop: removed a leftover sharing service whose program is not the copy it was set up for (gone, or another file at its path); sharing is off until it is turned on again"
                );
            }
        });
}

/// A leftover unit this app wrote whose program is not the copy it was bound
/// to (the app was deleted while the connector did not run, and installed
/// again, or not): taken away when the app starts, so that sharing does not
/// come back by itself (G16, S-1). A service set up from the terminal has no
/// binding and is never touched. Whether one was removed. Blocking.
pub(crate) fn clear_stale_unit<R: Runner + Clone>(host: &Host<R>) -> bool {
    let mut h = host.clone();
    let Ok(dir) = unit_dir(&h) else {
        return false;
    };
    let Ok(mut env) = h.env() else {
        return false;
    };
    let Some((exe, _)) = service::unit_binding(&env, &dir) else {
        return false;
    };
    match service::leave_if_unbound(&mut env, &dir, &exe) {
        Ok(removed) => removed,
        Err(e) => {
            batonly_core::elog!(
                "batonly-desktop: a leftover service unit could not be removed ({})",
                service_error(&e).code
            );
            false
        }
    }
}

/// The socket client, or `no_connector` (simulated peers), as for the
/// sharing commands.
fn client(state: &Approvals) -> Result<&Arc<Client>, DecideError> {
    state
        .control()
        .ok_or_else(|| DecideError::code("no_connector"))
}

/// The client for a command that only reads the service or takes access
/// away. Before the terms are accepted no client is made, and these must
/// still work (a share installed earlier keeps running): `None` then.
/// Simulated peers keep `no_connector`.
pub(crate) fn client_if_any(
    state: &Approvals,
    simulated: bool,
) -> Result<Option<Arc<Client>>, DecideError> {
    match state.control() {
        Some(c) => Ok(Some(Arc::clone(c))),
        None if simulated => Err(DecideError::code("no_connector")),
        None => Ok(None),
    }
}

fn simulated(app: &AppHandle) -> bool {
    use tauri::Manager as _;
    app.state::<crate::AppState>().backend_kind == "mock"
}

/// Where the connector stands (§ 5.7): the lookup, the service manager's
/// view and, when they say it runs, the socket's `hello`. The window reads
/// it again on `connector-state-updated`.
#[tauri::command]
pub async fn connector_state(
    app: AppHandle,
    approvals: Managed<'_, Arc<Approvals>>,
    shown: Managed<'_, Arc<Shown>>,
) -> Result<ConnectorState, DecideError> {
    let c = client_if_any(&approvals, simulated(&app))?;
    // #1842: one polled read at a time; one asked meanwhile gets the running
    // read's answer, or a newer one (#1811, [`OneRead`]).
    let host = Host::system();
    let st = ONE_READ
        .read(|| current_in(&host, c.as_ref(), true))
        .await
        .inspect_err(|e| tell_tray(&app, Err(e)))?;
    publish(&app, &shown, &st);
    Ok(st)
}

/// C44: install (or start) the service once the sharing window's "Turn
/// sharing on" dialog was answered yes. No second question is asked: the
/// one yes covers it (`turn_on::sharing_turn_on` is its only caller).
pub(crate) async fn install_after_turn_on<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    approvals: &Approvals,
    shown: &Shown,
) -> Result<Map<String, Value>, DecideError> {
    let c = Arc::clone(client(approvals)?);
    let r = keep_sharing(&Host::system(), true, |_| async { Answer::Yes }).await;
    crate::ai_key::sharing_started(&r);
    republish(app, shown, Some(&c)).await;
    r
}

/// "Turn on": start the installed service, after the system dialog.
/// `{action}`: `started`, `enabled` (it was switched off) or
/// `already_running` (nothing asked).
#[tauri::command]
pub async fn connector_start(
    app: AppHandle,
    approvals: Managed<'_, Arc<Approvals>>,
    shown: Managed<'_, Arc<Shown>>,
) -> Result<Map<String, Value>, DecideError> {
    crate::terms::require(&app).map_err(|_| DecideError::code("terms_not_accepted"))?;
    let c = Arc::clone(client(&approvals)?);
    let r = start(&Host::system(), |q| confirm::ask(&app, q)).await;
    crate::ai_key::sharing_started(&r);
    republish(&app, &shown, Some(&c)).await;
    r
}

/// Restart the installed service (to finish an update), after the system
/// dialog. `{action}`: `restarted`, or `started` when it was not running.
#[tauri::command]
pub async fn connector_restart(
    app: AppHandle,
    approvals: Managed<'_, Arc<Approvals>>,
    shown: Managed<'_, Arc<Shown>>,
) -> Result<Map<String, Value>, DecideError> {
    crate::terms::require(&app).map_err(|_| DecideError::code("terms_not_accepted"))?;
    let c = Arc::clone(client(&approvals)?);
    let r = restart(&Host::system(), |q| confirm::ask(&app, q)).await;
    crate::ai_key::sharing_started(&r);
    republish(&app, &shown, Some(&c)).await;
    r
}

/// "Turn off the connector" (D5); no dialog. Switched off, also across a
/// login (`{action: "disabled"}`), on every system (Linux since C52).
#[tauri::command]
pub async fn connector_turn_off(
    app: AppHandle,
    approvals: Managed<'_, Arc<Approvals>>,
    shown: Managed<'_, Arc<Shown>>,
) -> Result<Map<String, Value>, DecideError> {
    let c = client_if_any(&approvals, simulated(&app))?;
    let r = turn_off(&Host::system()).await;
    republish(&app, &shown, c.as_ref()).await;
    r
}

/// "Keep sharing when the app is closed" (G10 #1180; Windows is G10w
/// #1181): `on` enables and starts the service, off stops it and
/// switches it off across logins. Only turning it on is behind the beta-terms gate. `{action}`;
/// `connector_app_location {kind}` from a place that goes away; the
/// dialog and codes of Turn on. It never installs (C44): that refuses
/// with `turn_on_in_sharing_window`.
#[tauri::command]
pub async fn connector_keep_sharing(
    app: AppHandle,
    approvals: Managed<'_, Arc<Approvals>>,
    shown: Managed<'_, Arc<Shown>>,
    on: bool,
) -> Result<Map<String, Value>, DecideError> {
    // Only turning sharing ON needs the terms; turning it off only withdraws.
    if on {
        crate::terms::require(&app).map_err(|_| DecideError::code("terms_not_accepted"))?;
    }
    let c = if on {
        Some(Arc::clone(client(&approvals)?))
    } else {
        client_if_any(&approvals, simulated(&app))?
    };
    let r = keep_sharing_from_main(&Host::system(), on, |q| confirm::ask(&app, q)).await;
    republish(&app, &shown, c.as_ref()).await;
    r
}

/// "Take sharing off this computer" (before C52, "Stop sharing and remove from this computer") (G16 #1187; Windows is
/// G16w #1188): the service is stopped, switched off and taken away; the
/// data folder stays. `{action: "removed", data_dir}`. Not behind the
/// beta-terms gate (it only withdraws).
#[tauri::command]
pub async fn connector_remove(
    app: AppHandle,
    approvals: Managed<'_, Arc<Approvals>>,
    shown: Managed<'_, Arc<Shown>>,
) -> Result<Map<String, Value>, DecideError> {
    // Not behind the terms gate: removing only withdraws.
    let c = client_if_any(&approvals, simulated(&app))?;
    let r = remove(&Host::system()).await;
    // A small sharing window left open would be fronted by "Turn sharing on".
    crate::sharing_window::close_after_sharing_removed(&app, &r);
    republish(&app, &shown, c.as_ref()).await;
    r
}

/// C94: the note for copies that wait for OpenClaw.
#[cfg(test)]
mod copies_wait_tests;
/// C87: the note for a gateway that does not answer, and the tray's line for it.
#[cfg(test)]
mod gateway_note_tests;
#[cfg(all(test, unix))]
mod tests;
/// C44: which question turning sharing on asks, and its two texts.
#[cfg(test)]
mod turn_on_boxes;

#[cfg(test)]
mod pending_tests;

#[cfg(test)]
mod startup_read_tests;

#[cfg(test)]
mod read_order_tests;

#[cfg(test)]
mod tray_starting_tests;
/// The Windows rules that are plain text work (the program's place, the
/// folders looked in), tested on every system.
#[cfg(test)]
mod windows_tests;

/// The tray's sharing line (#1316), on every system.
#[cfg(test)]
// The helpers build the `Option`s that `tray_line` and `ConnectorState` take.
#[allow(clippy::unnecessary_wraps)]
mod tray_tests {
    use super::*;

    fn at(state: State, setup: Option<SetupState>) -> ConnectorState {
        ConnectorState {
            setup,
            ..ConnectorState::bare(state)
        }
    }

    fn installed() -> Option<SetupState> {
        Some(SetupState::Installed {
            running: true,
            unit_problem: None,
        })
    }

    fn line(sharing: Sharing, can_turn_off: bool) -> Option<SharingLine> {
        Some(SharingLine {
            sharing,
            can_turn_off,
            // C52: offered under "off", but not on Linux (a terminal).
            can_turn_on: sharing == Sharing::Off && !cfg!(target_os = "linux"),
        })
    }

    #[test]
    fn the_tray_says_on_or_off_only_when_the_state_says_so() {
        let running = State::Running {
            restart_needed: false,
            unit_problem: None,
            paused: None,
        };
        assert_eq!(
            tray_line(&at(running.clone(), installed())),
            line(Sharing::On, true)
        );
        // Run by hand, with no service of ours: on, and nothing the tray
        // (or Settings) can turn off.
        assert_eq!(
            tray_line(&at(
                running,
                Some(SetupState::NotInstalled {
                    reason: NotInstalledReason::Absent
                })
            )),
            line(Sharing::On, false)
        );
        assert_eq!(
            tray_line(&at(
                State::Running {
                    restart_needed: true,
                    unit_problem: None,
                    paused: None,
                },
                installed()
            )),
            line(Sharing::OnNeedsRestart, true)
        );
        assert_eq!(
            tray_line(&at(State::NeedsRestart, installed())),
            line(Sharing::OnNeedsRestart, true)
        );
        assert_eq!(
            tray_line(&at(State::Starting, installed())),
            line(Sharing::Starting, true)
        );
        // Never set up here: the tray says nothing of sharing.
        assert_eq!(tray_line(&at(State::NotSetUp, None)), None);
        // Set up and switched on, but the connector not running (#1482): not
        // "off", and the menu offers to turn it off as Settings does.
        assert_eq!(
            tray_line(&at(
                State::InstalledStopped {
                    unit_problem: None,
                    last_exit: None,
                },
                installed()
            )),
            line(Sharing::NotRunning, true)
        );
        // Switched off but still set up: off, and nothing to turn off (#1498).
        assert_eq!(
            tray_line(&at(State::Disabled { unit_problem: None }, installed())),
            line(Sharing::Off, false)
        );
        // Nothing set up: off, nothing to turn off.
        for off in [
            State::NoService,
            State::NotInstalled {
                reason: NotInstalledReason::Absent,
            },
        ] {
            assert_eq!(
                tray_line(&at(
                    off.clone(),
                    Some(SetupState::NotInstalled {
                        reason: NotInstalledReason::Absent
                    })
                )),
                line(Sharing::Off, false),
                "{off:?}"
            );
        }
        // Neither on nor off: said as such, never a stale "on" or "off".
        for unknown in [
            State::ConnectFailed,
            State::Unreachable {
                code: "x".into(),
                params: Map::new(),
            },
            State::Refused {
                code: "data_dir_ambiguous".into(),
                params: Map::new(),
            },
        ] {
            assert_eq!(
                tray_line(&at(unknown.clone(), installed())).map(|l| l.sharing),
                Some(Sharing::CantTell),
                "{unknown:?}"
            );
        }
    }

    #[test]
    fn the_tray_cant_tell_for_another_folder() {
        // A service for another folder may run: can't tell, and it can
        // still be turned off (as in Settings).
        let other = Some(SetupState::NotInstalled {
            reason: NotInstalledReason::OtherDataDir,
        });
        assert_eq!(
            tray_line(&at(State::NotSetUp, other)),
            line(Sharing::CantTell, true)
        );
        // As in Settings, only the setup's answer says "another folder".
        assert_eq!(
            tray_line(&at(
                State::NotInstalled {
                    reason: NotInstalledReason::OtherDataDir
                },
                None
            )),
            line(Sharing::Off, false)
        );
    }

    #[test]
    fn a_state_that_could_not_be_read_is_never_on_or_off() {
        assert_eq!(
            tray_line_err(&DecideError::code("service_call_timeout")),
            line(Sharing::CantTell, true)
        );
        // No connector to ask (simulated peers): nothing to say.
        assert_eq!(tray_line_err(&DecideError::code("no_connector")), None);
    }

    #[test]
    fn the_trays_turn_off_asks_nothing_and_turns_off_then_looks() {
        use std::cell::RefCell;
        let off_state = || at(State::Disabled { unit_problem: None }, installed());
        {
            let done = RefCell::new(Vec::new());
            let got = tauri::async_runtime::block_on(tray_off(
                || {
                    done.borrow_mut().push("off");
                    async { Ok(acted("disabled")) }
                },
                || {
                    done.borrow_mut().push("look");
                    async move { Ok(off_state()) }
                },
            ));
            assert_eq!(*done.borrow(), ["off", "look"]);
            assert_eq!(got, None);
        }
        // A failure, sharing still on, and a state that can't be read are
        // each said.
        let run = |off: Result<Map<String, Value>, DecideError>,
                   now: Result<ConnectorState, DecideError>| {
            tauri::async_runtime::block_on(tray_off(|| async { off }, || async { now }))
        };
        assert_eq!(
            run(Err(DecideError::code("x")), Ok(off_state())),
            Some(TRAY_OFF_FAILED)
        );
        let running = State::Running {
            restart_needed: false,
            unit_problem: None,
            paused: None,
        };
        assert_eq!(
            run(Ok(acted("disabled")), Ok(at(running, None))),
            Some(TRAY_STILL_ON)
        );
        assert_eq!(
            run(Ok(acted("disabled")), Err(DecideError::code("x"))),
            Some(TRAY_UNCHECKED)
        );
    }

    #[test]
    fn the_trays_turn_on_says_nothing_after_a_no_and_opens_the_install_where_it_lives() {
        assert_eq!(tray_on_next(None), TrayOnNext::Nothing);
        assert_eq!(
            tray_on_next(Some(TURN_ON_IN_SHARING_WINDOW)),
            TrayOnNext::SharingWindow
        );
        for quiet in [
            confirm::NOT_CONFIRMED,
            confirm::DIALOG_OPEN,
            confirm::WAIT,
            confirm::TIMED_OUT,
            confirm::TOO_FAST,
        ] {
            assert_eq!(tray_on_next(Some(quiet)), TrayOnNext::Nothing, "{quiet}");
        }
        for failed in ["start_failed", "no_connector", "busy", ""] {
            assert_eq!(tray_on_next(Some(failed)), TrayOnNext::Say, "{failed}");
        }
        // Dee's words (15 Dec, C52), as written.
        assert_eq!(
            TRAY_ON_FAILED,
            "Batonly couldn't turn sharing on. Open Batonly to see why."
        );
        assert_eq!(
            TRAY_OFF_FAILED,
            "Batonly couldn't turn sharing off. Try again, or open Batonly and turn it off in Settings."
        );
    }

    #[test]
    fn the_tray_says_what_settings_says_after_a_turn_off() {
        assert!(TRAY_STILL_ON.starts_with("Batonly turned off what it had set up"));
        assert!(TRAY_UNCHECKED.starts_with("Batonly turned off what it had set up"));
        for text in [TRAY_OFF_FAILED, TRAY_STILL_ON, TRAY_UNCHECKED] {
            let lower = text.to_lowercase();
            assert!(
                !lower.contains("install") && !lower.contains("service"),
                "{text}"
            );
        }
    }
}
