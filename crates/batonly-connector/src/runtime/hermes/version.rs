//! Which Hermes the connector runs: only the commit the contract suite
//! pins and the lockdown was reviewed against, unless B opts in
//! ([`crate::runtime::UNREVIEWED_VERSION_OPT_IN`]).
//!
//! Hermes's gateway does not say which Hermes it is (its Agent Card's
//! `version` is a constant), and the commit in `hermes --version`'s banner
//! is not reliable (`upstream <sha>` is the remote branch, a tagged
//! checkout shows `+N.g<sha>`). So the connector asks the `hermes` it runs
//! for its install directory (`hermes --version`'s `Install directory:`
//! line) and asks git there which commit is checked out and whether the
//! tree is clean. Both run with a cleared environment; `hermes --version`
//! gets a throwaway `HERMES_HOME` (created, then removed) whose config
//! turns the update check off, so it reads nothing of B's and calls
//! nothing over the network. It still loads Hermes's Python packages from
//! the install, as any run of `hermes` does. On Windows, where any Hermes
//! start writes its state to `%LOCALAPPDATA%\hermes` unless told
//! otherwise, `hermes --version` gets the gateway's isolated launch
//! environment pointed at the throwaway home ([`windows_version_env`]),
//! and git only the system directories and Git for Windows
//! ([`windows_tool_env`]): nothing of B's profile either way.
//!
//! - the reviewed commit, clean tree: served;
//! - another commit, or local changes: unreviewed, served only with the
//!   opt-in;
//! - a Hermes that fails because it needs its own home to run (#1312: a
//!   Hermes newer than the reviewed commit keeps its dependency
//!   environment in its home, and stops with "no dependency environment is
//!   committed" in the throwaway one): not supported, refused with or
//!   without the opt-in, with what to install;
//! - no install directory, not a git checkout, or git or Hermes failing
//!   otherwise: unknown, refused with or without the opt-in.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::profile::{WindowsSystem, windows_gateway_env, windows_system_path};

/// The Hermes commit the lockdown was reviewed against: the contract
/// suite's pin, `HERMES_PINNED` in `scripts/contract/versions.env` (a test
/// keeps the two equal).
pub const REVIEWED_COMMIT: &str = "b5f15a6d3188e94f815d504d5ebbeb926e1bd08a";

/// The refusal code for a Hermes other than [`REVIEWED_COMMIT`].
pub const HERMES_VERSION_UNREVIEWED: &str = "hermes_version_unreviewed";

/// The refusal code for a Hermes whose commit can't be established.
pub const HERMES_VERSION_UNKNOWN: &str = "hermes_version_unknown";

/// The `connector.toml` section `hermes_bin` belongs in (a `[runtime]`
/// key with `kind = "hermes"`, never one of `[[agents]]`).
pub const HERMES_BIN_SECTION: &str = "[runtime]";

/// How to point the connector at another `hermes`, in words: the refusal
/// and `connector doctor` give it with an example line
/// ([`hermes_bin_advice`]), and `docs/dev/beta.md` repeats it with all
/// four examples. A test parses each example line under
/// [`HERMES_BIN_SECTION`] with the real config loader, so the advice can't
/// drift; `scripts/ci/test_doc_advice.py` (run on every pull request to
/// CI's base branches, docs only included) checks that beta.md says the same.
pub const HERMES_BIN_ADVICE: &str =
    "set hermes_bin under [runtime] in connector.toml to the full path of that hermes";

/// An example `hermes_bin` line on macOS, for a Hermes installed inside
/// the person's own user folder (`scripts/contract/install-hermes.sh
/// pinned ~/hermes-pinned`, here for a user named alex). Never a folder
/// such as `/opt`, which needs an administrator to make: the program
/// Batonly runs must sit where only its own user (or an administrator)
/// can change it (#1342).
pub const HERMES_BIN_EXAMPLE_MAC: &str = "hermes_bin = \"/Users/alex/hermes-pinned/bin/hermes\"";

/// The same on Linux.
pub const HERMES_BIN_EXAMPLE_LINUX: &str = "hermes_bin = \"/home/alex/hermes-pinned/bin/hermes\"";

/// The same on Windows: single quotes, so TOML takes the backslashes as
/// they are (in double quotes `\U` and `\a` are invalid escapes). A single-quoted
/// string can't hold an apostrophe, so a path with one takes
/// [`HERMES_BIN_EXAMPLE_WINDOWS_APOSTROPHE`]'s form instead. Inside the
/// user folder, never directly under `C:\`: a folder made there inherits
/// a default that lets every signed-in user change what is in it
/// (`Authenticated Users` Modify on subfolders and files, as the Windows
/// 10 and 11 security guides list the default rights of `C:\`; #1342).
pub const HERMES_BIN_EXAMPLE_WINDOWS: &str =
    "hermes_bin = 'C:\\Users\\alex\\hermes-pinned\\bin\\hermes.exe'";

/// A Windows path with an apostrophe (`C:\Users\O'Brien\...`): double
/// quotes, each backslash doubled.
pub const HERMES_BIN_EXAMPLE_WINDOWS_APOSTROPHE: &str =
    "hermes_bin = \"C:\\\\Users\\\\O'Brien\\\\hermes-pinned\\\\bin\\\\hermes.exe\"";

/// Where the `hermes` that [`HERMES_BIN_ADVICE`] points at should be, and
/// why, in plain words (#1342): the advice and `docs/dev/beta.md` say it.
pub const HERMES_BIN_PLACE: &str =
    "put that Hermes in a folder that only you can change, inside your own user folder";

/// The words that mark an example as one user's folder, not the only shape
/// a path can have.
const HERMES_BIN_FOR_ALEX: &str = "for example, for a user named alex";

/// This platform's example `hermes_bin` line: [`HERMES_BIN_EXAMPLE_MAC`],
/// [`HERMES_BIN_EXAMPLE_LINUX`] or [`HERMES_BIN_EXAMPLE_WINDOWS`]. The one
/// source for the advice and the `connector.toml` that `init` writes.
#[must_use]
pub fn hermes_bin_example() -> &'static str {
    if cfg!(windows) {
        HERMES_BIN_EXAMPLE_WINDOWS
    } else if cfg!(target_os = "macos") {
        HERMES_BIN_EXAMPLE_MAC
    } else {
        HERMES_BIN_EXAMPLE_LINUX
    }
}

/// Whether `path`, an example of where a program Batonly runs is, lies
/// inside one person's own user folder (#1342): `/Users/<name>/`,
/// `/home/<name>/` or `C:\Users\<name>\` with at least two more parts,
/// where `<name>` is not a shared profile (`Public`, `Shared`, `Default`,
/// `All Users`, `Default User`), and nothing in it names a shared or system
/// folder (`/usr/local`, `/opt`, `Program Files`, `/tmp`, `\Windows\`) or
/// climbs out (`..`). `Err` says why not. The guards of the advice, the
/// template `init` writes and the docs use this rule
/// (`scripts/ci/test_doc_advice.py` has the same one).
///
/// # Errors
///
/// Why the path is not inside one person's own user folder.
pub fn example_in_own_folder(path: &str) -> Result<(), String> {
    let lower = path.to_ascii_lowercase().replace('\\', "/");
    for bad in [
        "/usr/local",
        "/opt/",
        "program files",
        "/tmp/",
        "/windows/",
        "/users/shared",
        "/users/public",
        "/srv/",
    ] {
        if lower.contains(bad) {
            return Err(format!("{path} names a shared or system folder ({bad})"));
        }
    }
    let parts: Vec<&str> = lower.split('/').collect();
    if parts.contains(&"..") || parts.contains(&".") {
        return Err(format!("{path} climbs out of its folder"));
    }
    let rest = ["/users/", "/home/", "c:/users/"]
        .iter()
        .find_map(|home| lower.strip_prefix(home))
        .ok_or_else(|| format!("{path} is not in a user folder"))?;
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() < 3 || parts.iter().any(|p| p.is_empty()) {
        return Err(format!("{path} is not a folder inside a user folder"));
    }
    if ["public", "shared", "default", "all users", "default user"].contains(&parts[0]) {
        return Err(format!("{path} is in a shared profile"));
    }
    Ok(())
}

/// [`HERMES_BIN_ADVICE`] and [`HERMES_BIN_PLACE`] with this platform's
/// example line, marked as one for a user named alex.
#[must_use]
pub fn hermes_bin_advice() -> String {
    let example = if cfg!(windows) {
        format!(
            "{}; for a path with an apostrophe, double quotes with each backslash doubled: {HERMES_BIN_EXAMPLE_WINDOWS_APOSTROPHE}",
            hermes_bin_example()
        )
    } else {
        hermes_bin_example().to_owned()
    };
    format!("{HERMES_BIN_ADVICE}; {HERMES_BIN_PLACE} ({HERMES_BIN_FOR_ALEX}: {example})")
}

/// The refusal code for a Hermes that cannot run without its own home
/// (#1312): a layout newer than [`REVIEWED_COMMIT`]'s, refused with or
/// without the opt-in.
pub const HERMES_VERSION_UNSUPPORTED: &str = "hermes_version_unsupported";

/// How long one `hermes --version` or `git` run may go on before it is
/// stopped ([`run_output`] has the exact bounds).
const RUN_WAIT: Duration = Duration::from_secs(60);

/// What a Hermes install says about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// `hermes --version`'s first line.
    pub line: String,
    /// Its `Install directory:`, if it names an absolute one.
    pub dir: Option<PathBuf>,
}

/// The verdict on a Hermes install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The reviewed commit, with no local changes.
    Reviewed,
    /// Another commit, or local changes: served only with the opt-in.
    Unreviewed(String),
    /// It runs only with its own home (#1312): a Hermes newer than the
    /// reviewed commit. Its commit can't be read in a throwaway home, and
    /// it is never served, opt-in or not.
    Unsupported(String),
    /// Its commit can't be established: never served.
    Unknown(String),
    /// Someone else can change it, or what it loads (#1342,
    /// [`crate::runtime::program_trust`]): it was not run.
    NotAllowed(String, crate::runtime::program_trust::Problem),
}

/// Whether a check is for a setup that already runs or for a program that
/// is newly found or chosen (#1342, section 6 of the plan): a grey finding
/// ([`crate::runtime::program_trust::Severity::Grey`]) warns the first,
/// until [`crate::runtime::program_trust::GREY_REFUSED`], and refuses the
/// second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// The sharing part's start, its copies, Mode 3, the doctor.
    Running,
    /// The setup screen's search, and a program the person chooses.
    New,
}

/// What [`judge_with`] found.
#[derive(Debug, Clone)]
pub struct Judged {
    /// The verdict.
    pub verdict: Verdict,
    /// `hermes --version`'s first line, or `unknown`.
    pub line: String,
    /// The install directory it named.
    pub dir: Option<PathBuf>,
    /// The trust check's findings that did not refuse it (grey ones, for a
    /// setup that already runs): warned.
    pub warning: Option<crate::runtime::program_trust::Finding>,
    /// When the trust check refused it: every finding as a line with its
    /// path ([`crate::runtime::program_trust::Report::refusal_lines`]), for
    /// the doctor. Empty otherwise.
    pub refusal: Vec<String>,
}

/// Why `hermes --version` gave nothing to judge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unread {
    /// It stopped because it needs its own home to run (#1312): the reason.
    NeedsOwnHome(String),
    /// Anything else: the reason.
    Failed(String),
}

impl std::fmt::Display for Unread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NeedsOwnHome(why) | Self::Failed(why) => f.write_str(why),
        }
    }
}

/// What a Hermes newer than the reviewed commit says on stderr when its
/// home has no dependency environment (seen with v0.23.6, a6d60eda, on
/// Windows: "hermes: no dependency environment is committed for this
/// install; run `hermes pm repair`"). Matched without regard to case.
const NEEDS_OWN_HOME_MARKERS: &[&str] = &["no dependency environment is committed"];

/// Whether `stderr` is a Hermes saying it needs its own home to run.
fn needs_own_home(stderr: &str) -> bool {
    let s = stderr.to_ascii_lowercase();
    NEEDS_OWN_HOME_MARKERS.iter().any(|m| s.contains(m))
}

/// The most of a command's stdout that is kept (`hermes --version` and
/// `git` print a few lines); the rest is read and dropped.
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

/// The most of a failed command's stderr that is kept, to tell why it
/// failed ([`needs_own_home`]); never shown or logged.
const MAX_STDERR_BYTES: usize = 16 * 1024;

/// A run that failed: why, and the start of its stderr, decoded from at
/// most [`MAX_STDERR_BYTES`] bytes (lossily, so the text can be longer).
/// Empty when it wrote none, could not be started, its exit could not be
/// checked, it was stopped at its deadline, it exited 0 but its stdout
/// could not be read or did not close in time, its stderr could not be
/// read, or its stderr did not close within [`STDERR_WAIT`] of its exit
/// being seen. The stderr is for classifying only: `Debug` leaves it out,
/// so it is never printed.
pub(crate) struct Failed {
    pub(crate) why: String,
    pub(crate) stderr: String,
}

impl std::fmt::Debug for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Failed")
            .field("why", &self.why)
            .finish_non_exhaustive()
    }
}

/// The longest the run waits, once a failed command's exit is seen, for
/// its stderr to close (a process it left behind can hold it open),
/// whatever is left of the run's deadline: the failure is reported then, with what was read so far
/// discarded.
const STDERR_WAIT: Duration = Duration::from_secs(2);

/// Read `from` to its end, or to its first read error, on a thread,
/// keeping at most `cap` bytes; the rest is read and dropped, so the
/// writer does not block on a full pipe while the read goes on.
fn drain(
    mut from: impl std::io::Read + Send + 'static,
    cap: usize,
) -> std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut buf = [0u8; 8192];
        let read = loop {
            match from.read(&mut buf) {
                Ok(0) => break Ok(kept),
                Ok(n) => {
                    let room = cap.saturating_sub(kept.len());
                    kept.extend_from_slice(&buf[..n.min(room)]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => break Err(e),
            }
        };
        let _ = tx.send(read);
    });
    rx
}

/// [`run_output`], with only why it failed.
pub(crate) fn run_within(
    cmd: std::process::Command,
    what: &str,
    wait: Duration,
) -> Result<String, String> {
    run_output(cmd, what, wait).map_err(|f| f.why)
}

/// Run `cmd`: its stdout, or why not with the start of its stderr
/// ([`Failed`]). Stdout and stderr are drained on threads while it runs,
/// so neither can block it.
///
/// The bounds. A program busy at the start (ETXTBSY) is tried up to 20
/// more times, 25 ms apart, before `wait` starts. Its exit is checked
/// every 50 ms; at the first check after `wait` has passed, a program
/// still running is stopped (on Unix its process group too) and reaped,
/// and the run fails; one whose exit that check sees is treated as exited. After an exit is seen, a
/// failure waits at most [`STDERR_WAIT`] for its stderr, and a success at
/// most what is left of `wait` plus 1 s for its stdout.
pub(crate) fn run_output(
    mut cmd: std::process::Command,
    what: &str,
    wait: Duration,
) -> Result<String, Failed> {
    let fail = |why: String| Failed {
        why,
        stderr: String::new(),
    };
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // On Unix it leads a process group of its own, so a run that times out
    // is ended with every process still in that group: the program and
    // what it started, unless one of them left the group (`setsid`,
    // `setpgid`, or a daemon's double fork into a new session). One that
    // left is not ended, and if it holds a pipe, that pipe's drain thread
    // lasts until the pipe closes (every process holding it has closed it
    // or exited); the run still returns once the deadline is seen
    // and the program itself is ended. The programs run here are `hermes`
    // and `git`. Windows has no such group: a timed-out run there ends the
    // program itself, and a process it started that holds a pipe keeps that
    // pipe's drain thread until the pipe closes (the run still returns once
    // the deadline is seen and the program is ended).
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    // Linux refuses to exec a file another process still has open for
    // writing (ETXTBSY), as during an install or update of `hermes` (or a
    // fork that inherited the writer's descriptor): retry briefly, as the
    // gateway's own start does, so one busy moment is not a refusal.
    let mut tries = 0;
    let mut child = loop {
        match cmd.spawn() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 20 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(25));
            }
            r => break r.map_err(|e| fail(format!("{what}: {e}")))?,
        }
    };
    let out = child.stdout.take().map(|o| drain(o, MAX_OUTPUT_BYTES));
    let err = child.stderr.take().map(|e| drain(e, MAX_STDERR_BYTES));
    let deadline = Instant::now() + wait;
    let timed_out = || format!("{what} did not finish within {} s", wait.as_secs());
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                // Its group, while it is not yet reaped (so the group's id
                // can't name another group), then the program itself.
                #[cfg(unix)]
                if let Some(pgid) = i32::try_from(child.id())
                    .ok()
                    .and_then(rustix::process::Pid::from_raw)
                {
                    let _ =
                        rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err(fail(timed_out()));
            }
            Err(e) => return Err(fail(format!("{what}: {e}"))),
        }
    };
    // The command has exited; a reader ends when its pipe closes, which a
    // process it left behind could delay: the stdout read is bounded by
    // what is left of the deadline plus 1 s, the stderr read by
    // `STDERR_WAIT`.
    let left = deadline.saturating_duration_since(Instant::now()) + Duration::from_secs(1);
    if !status.success() {
        // Its stderr says why, when it closes within `STDERR_WAIT` of the
        // exit being seen; else nothing, so a process left holding it
        // delays the failure by at most `STDERR_WAIT`.
        let stderr = err
            .and_then(|rx| rx.recv_timeout(STDERR_WAIT).ok())
            .and_then(Result::ok)
            .map(|e| String::from_utf8_lossy(&e).into_owned())
            .unwrap_or_default();
        return Err(Failed {
            why: format!("{what} failed ({status})"),
            stderr,
        });
    }
    match out.map(|rx| rx.recv_timeout(left)) {
        Some(Ok(Ok(out))) => Ok(String::from_utf8_lossy(&out).into_owned()),
        Some(Ok(Err(e))) => Err(fail(format!("{what}: {e}"))),
        Some(Err(_)) => Err(fail(timed_out())),
        None => Ok(String::new()),
    }
}

/// A command with nothing of the connector's environment (as the gateway
/// runs, `HermesHome::gateway_command`): on Unix the system `PATH` and
/// `LANG`, on Windows [`windows_tool_env`].
fn cleared(program: &Path) -> std::process::Command {
    #[cfg(unix)]
    let program = &on_system_path(program);
    let mut c = std::process::Command::new(program);
    c.env_clear();
    #[cfg(unix)]
    c.env("PATH", super::profile::SYSTEM_PATH)
        .env("LANG", "en_US.UTF-8");
    #[cfg(windows)]
    {
        c.envs(windows_tool_env(&WindowsSystem::current()));
        // `CREATE_NO_WINDOW`: `hermes --version` and `git` are console programs,
        // and started by the app (a window program) each would flash a console
        // window on the person's screen (found on the first real Windows pass).
        std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
    }
    c
}

/// A bare program name (`git`) found on [`super::profile::SYSTEM_PATH`],
/// as an absolute path; anything else, or a name not found there, as given.
///
/// With an absolute program std starts it with `posix_spawn`. A bare name
/// with its own `PATH` makes std `fork` and search that `PATH` in the
/// child, and a `fork` from the connector's many threads can catch a
/// libSystem one-time setup half done in another thread: on macOS the
/// child then aborts before `exec` (seen as SIGKILL in CI).
#[cfg(unix)]
fn on_system_path(program: &Path) -> PathBuf {
    let bare = program.components().count() == 1 && !program.is_absolute();
    if bare {
        for dir in super::profile::SYSTEM_PATH.split(':') {
            let candidate = Path::new(dir).join(program);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    program.to_path_buf()
}

/// What a program the version check runs on Windows needs, and nothing of
/// B's profile: `SystemRoot`, and on `PATH` the system directories and Git
/// for Windows when B has it (as the gateway's `PATH`,
/// [`super::profile::windows_gateway_env`]). No `HOME`, `USERPROFILE` or
/// application-data directory, so git reads no global configuration.
#[must_use]
pub fn windows_tool_env(sys: &WindowsSystem) -> Vec<(&'static str, OsString)> {
    let mut path = windows_system_path(&sys.system_root);
    if let Some(g) = &sys.git_dir {
        path.push(';');
        path.push_str(g);
    }
    vec![
        ("SystemRoot", sys.system_root.clone().into()),
        ("PATH", path.into()),
    ]
}

/// The environment `hermes --version` gets on Windows, for the throwaway
/// home `dir` (a plain path, no `\\?\` prefix): the gateway's isolated
/// launch environment ([`super::profile::windows_gateway_env`]) pointed at
/// `dir`. Every place Hermes keeps things (its home, `Path.home()`,
/// application data, temporary files, its lock directory, the managed
/// scope, pip's configuration) is then inside `dir`, none in B's profile:
/// any Hermes start, `--version` included, otherwise writes its home to
/// `%LOCALAPPDATA%\hermes`.
#[must_use]
pub fn windows_version_env(dir: &OsStr, sys: &WindowsSystem) -> Vec<(&'static str, OsString)> {
    windows_gateway_env(dir, dir, sys)
}

/// The environment `hermes --version` gets besides [`cleared`]'s, for the
/// throwaway home `dir`.
fn version_env(dir: &Path) -> Vec<(&'static str, OsString)> {
    use super::profile::{MANAGED_DIR_VAR, NO_MANAGED_SCOPE, PIP_CONFIG_NONE, PIP_CONFIG_VAR};
    if cfg!(windows) {
        return windows_version_env(dir.as_os_str(), &WindowsSystem::current());
    }
    vec![
        ("HERMES_HOME", dir.into()),
        ("HOME", dir.join("home").into()),
        // As the gateway: no managed scope (`/etc/hermes`), no pip
        // configuration.
        (
            MANAGED_DIR_VAR,
            dir.join(".env").join(NO_MANAGED_SCOPE).into(),
        ),
        (PIP_CONFIG_VAR, PIP_CONFIG_NONE.into()),
    ]
}

/// `bin --version`, run with a throwaway Hermes home under `scratch`
/// (created, then removed) whose config turns the update check off.
///
/// # Errors
///
/// When its throwaway home can't be made, it cannot be run or its exit
/// can't be checked, it is still running at the first check after
/// [`RUN_WAIT`] (60 s) and is stopped, its stdout can't be read or does not
/// close in time ([`run_output`] has the bounds), or it fails:
/// [`Unread::NeedsOwnHome`] when it says it needs its own home to run
/// (#1312), else [`Unread::Failed`].
pub fn read(bin: &Path, scratch: &Path) -> Result<Installed, Unread> {
    read_within(bin, scratch, RUN_WAIT)
}

/// [`read`], stopped after `wait` (at most [`RUN_WAIT`]).
///
/// # Errors
///
/// As [`read`].
pub fn read_within(bin: &Path, scratch: &Path, wait: Duration) -> Result<Installed, Unread> {
    let wait = wait.min(RUN_WAIT);
    let dir = scratch.join(format!(
        "hermes-version-{}",
        crate::ids::new_id().replace(|c: char| !c.is_ascii_alphanumeric(), "")
    ));
    // No `\\?\` prefix in what Hermes is given: it keeps one and derives
    // paths from it (#438).
    let plain = super::profile::without_verbatim(&dir);
    let prepare = || -> std::io::Result<()> {
        std::fs::create_dir_all(dir.join("home"))?;
        if cfg!(windows) {
            // What the Windows environment names inside the home.
            std::fs::create_dir_all(dir.join("tmp"))?;
            std::fs::create_dir_all(dir.join("home").join("AppData").join("Roaming"))?;
            std::fs::create_dir_all(dir.join("home").join("AppData").join("Local"))?;
        }
        // A file, so the managed scope's path under it is never a directory.
        std::fs::write(dir.join(".env"), "")?;
        std::fs::write(dir.join("config.yaml"), "updates:\n  check: false\n")
    };
    let out = prepare()
        .map_err(|e| Unread::Failed(format!("{}: {e}", dir.display())))
        .and_then(|()| {
            let mut c = cleared(bin);
            c.arg("--version")
                .envs(version_env(&plain))
                .current_dir(&dir);
            run_output(c, &format!("{} --version", bin.display()), wait).map_err(|f| {
                if needs_own_home(&f.stderr) {
                    Unread::NeedsOwnHome(format!(
                        "{}: it needs its own Hermes home to run (it said it has no dependency environment)",
                        f.why
                    ))
                } else {
                    Unread::Failed(f.why)
                }
            })
        });
    let _ = std::fs::remove_dir_all(&dir);
    let out = out?;
    let line = out.lines().next().unwrap_or("").trim().to_owned();
    let dir = out
        .lines()
        .find_map(|l| l.trim().strip_prefix("Install directory:"))
        .map(|d| PathBuf::from(d.trim()))
        .filter(|d| d.is_absolute());
    Ok(Installed { line, dir })
}

/// The commit checked out in `dir` and whether its tree has local changes
/// (tracked or untracked), from git with a cleared environment.
///
/// # Errors
///
/// Not a git checkout, or git failing.
pub fn checkout(dir: &Path) -> Result<(String, bool), String> {
    checkout_within(dir, RUN_WAIT)
}

/// [`checkout`], each git run stopped after `wait` (at most [`RUN_WAIT`]).
///
/// # Errors
///
/// As [`checkout`].
pub fn checkout_within(dir: &Path, wait: Duration) -> Result<(String, bool), String> {
    let wait = wait.min(RUN_WAIT);
    // Only the checkout in `dir` itself (#1342): a plain `.git` folder there
    // (walked by the trust check), never one git would find above it, nor a
    // `gitdir:` file pointing elsewhere.
    if !std::fs::symlink_metadata(dir.join(".git")).is_ok_and(|m| m.is_dir()) {
        return Err(format!("{} has no .git folder of its own", dir.display()));
    }
    let ceiling = dir.parent().unwrap_or(dir).to_path_buf();
    let git = |args: &[&str]| {
        let mut c = cleared(Path::new("git"));
        c.env("GIT_CEILING_DIRECTORIES", &ceiling)
            .env("GIT_DIR", dir.join(".git"))
            .env("GIT_WORK_TREE", dir);
        // No filesystem monitor (a configured one is a program git runs)
        // and no lock taken in B's checkout.
        c.args(["-c", "core.fsmonitor=false", "--no-optional-locks", "-C"])
            .arg(dir)
            .args(args);
        run_within(
            c,
            &format!("git {} in {}", args.join(" "), dir.display()),
            wait,
        )
    };
    let head = git(&["rev-parse", "--verify", "HEAD"])?
        .trim()
        .to_lowercase();
    if head.len() != 40 || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "git rev-parse HEAD in {} gave {head:?}",
            dir.display()
        ));
    }
    let dirty = !git(&["status", "--porcelain"])?.trim().is_empty();
    Ok((head, dirty))
}

/// The verdict on the Hermes at `bin` against `reviewed` (a full commit),
/// for a program newly found ([`Policy::New`]).
#[must_use]
pub fn judge(bin: &Path, scratch: &Path, reviewed: &str) -> (Verdict, String) {
    let (verdict, line, _) = judge_installed(bin, scratch, reviewed);
    (verdict, line)
}

/// [`judge`], with the install directory `hermes --version` named, if it
/// named one (HM-03: where the install's own `.env` would be).
#[must_use]
pub fn judge_installed(
    bin: &Path,
    scratch: &Path,
    reviewed: &str,
) -> (Verdict, String, Option<PathBuf>) {
    let j = judge_with(bin, scratch, reviewed, Policy::New, RUN_WAIT);
    (j.verdict, j.line, j.dir)
}

/// The refusal of a Hermes that someone else can change (#1342): what was
/// found, without its path, and what to do.
fn not_allowed(f: &crate::runtime::program_trust::Finding) -> Verdict {
    Verdict::NotAllowed(
        format!(
            "hermes_{f}; Batonly does not run it. Install Hermes in a folder that only you can change, inside your own user folder, then {HERMES_BIN_ADVICE}"
        ),
        f.problem,
    )
}

/// The one place the trust check's findings are logged (#1383): a refusal,
/// each finding as its code, role and the person's own path, in their own
/// local log. A Hermes found or accepted is never logged; the test
/// `the_folders_found_reach_no_log` (detect.rs) keeps every log call out
/// of `judge_with` except this call, made on the refusal path only.
fn log_refusal(lines: &[String]) {
    for l in lines {
        batonly_core::elog!("batonly-connector: Hermes refused: {l}");
    }
}

/// The trust check ([`crate::runtime::program_trust::check_program`]), and
/// only when it allows it ([`Policy`]) `hermes --version` (within `wait`)
/// and git; then the install directory it named is checked too, before its
/// answer counts. Nothing is run when the trust check refuses.
#[must_use]
pub fn judge_with(
    bin: &Path,
    scratch: &Path,
    reviewed: &str,
    policy: Policy,
    wait: Duration,
) -> Judged {
    use crate::runtime::program_trust::{self as trust, Kind};
    let allowed = |r: &trust::Report| match policy {
        Policy::New => r.allows_new(),
        Policy::Running => r.allows_running(),
    };
    let refused = |r: &trust::Report| {
        // Every finding with its path, once, in the local log (#1383).
        let lines = r.refusal_lines();
        log_refusal(&lines);
        Judged {
            verdict: r.worst().map_or_else(
                || Verdict::Unknown(HERMES_VERSION_UNKNOWN.to_owned()),
                not_allowed,
            ),
            line: "unknown".to_owned(),
            dir: None,
            warning: None,
            refusal: lines,
        }
    };
    // A gateway start waits longer for the walk than the setup screen; a
    // walk that does not finish is refused either way. A new find's `wait`
    // is all the time it has (the search's budget for what is left): the
    // walk takes at most that, and the version run what the walk left.
    let begun = Instant::now();
    let walk_time = match policy {
        Policy::New => trust::MAX_WALK_TIME.min(wait),
        Policy::Running => trust::MAX_WALK_TIME_RUNNING,
    };
    let mut report = trust::check_program(bin, Kind::PythonLauncher, scratch, walk_time);
    if !allowed(&report) {
        return refused(&report);
    }
    let wait = match policy {
        Policy::New => wait.saturating_sub(begun.elapsed()),
        Policy::Running => wait,
    };
    let started = Instant::now();
    let short = &reviewed[..reviewed.len().min(12)];
    let done =
        |verdict: Verdict, line: String, dir: Option<PathBuf>, report: &trust::Report| Judged {
            verdict,
            line,
            dir,
            warning: report.worst().cloned(),
            refusal: Vec::new(),
        };
    let installed = match read_within(bin, scratch, wait) {
        Ok(i) => i,
        Err(Unread::NeedsOwnHome(e)) => {
            return done(
                Verdict::Unsupported(format!(
                    "{HERMES_VERSION_UNSUPPORTED} (reviewed={short}): {e}; a Hermes that keeps its dependency environment in its own home is newer than the commit Batonly has reviewed, so its version can't be checked in an isolated home and it is not supported yet"
                )),
                "unknown".to_owned(),
                None,
                &report,
            );
        }
        Err(Unread::Failed(e)) => {
            return done(
                Verdict::Unknown(format!("{HERMES_VERSION_UNKNOWN} (reviewed={short}): {e}")),
                "unknown".to_owned(),
                None,
                &report,
            );
        }
    };
    let Some(dir) = installed.dir.clone() else {
        return done(
            Verdict::Unknown(format!(
                "{HERMES_VERSION_UNKNOWN} (version={:?}, reviewed={short}): `hermes --version` names no install directory",
                installed.line
            )),
            installed.line,
            None,
            &report,
        );
    };
    // The install directory it named: inside what was checked before it
    // ran, or checked now, before git runs there and its answer counts.
    let walk_time = match policy {
        Policy::New => walk_time.min(wait.saturating_sub(started.elapsed())),
        Policy::Running => walk_time,
    };
    trust::check_named_install_dir(&mut report, &dir, scratch, walk_time);
    if !allowed(&report) {
        return refused(&report);
    }
    let left = wait.saturating_sub(started.elapsed());
    let verdict = match checkout_within(&dir, left) {
        Err(e) => Verdict::Unknown(format!(
            "{HERMES_VERSION_UNKNOWN} (dir={}, reviewed={short}): the install is not a git checkout Batonly can read ({e})",
            dir.display()
        )),
        Ok((head, dirty)) if head == reviewed && !dirty => Verdict::Reviewed,
        Ok((head, dirty)) => Verdict::Unreviewed(format!(
            "{HERMES_VERSION_UNREVIEWED} (commit={}, dirty={dirty}, reviewed={short}): the Hermes in {} is not the commit Batonly has reviewed{}; what it does by default outside its toolsets has not been checked against the lockdown",
            &head[..12],
            dir.display(),
            if dirty { " (it has local changes)" } else { "" }
        )),
    };
    done(verdict, installed.line, Some(dir), &report)
}

/// The warning for a setup that already runs whose Hermes someone else
/// may be able to change (a grey finding, #1342), until
/// [`crate::runtime::program_trust::GREY_REFUSED_FROM`].
#[must_use]
pub fn grey_warning(f: &crate::runtime::program_trust::Finding) -> String {
    format!(
        "WARNING: hermes_{f}. {}. From version {}, Batonly will stop sharing this Hermes: install it in a folder that only you can change, inside your own user folder, then {}",
        crate::runtime::program_trust::GREY_NEW_IS_REFUSED,
        crate::runtime::program_trust::GREY_REFUSED_FROM,
        HERMES_BIN_ADVICE
    )
}

/// The code-and-parameters part of a refusal reason, before its `): `.
fn reason_prefix(why: &str) -> String {
    why.split_once("): ")
        .map_or_else(|| why.to_owned(), |(p, _)| format!("{p})"))
}

/// A0b (#68): a refusal with its code (and parameters) in front, the
/// terminal words for the Hermes version found, then what B can do.
fn refusal(why: &str, line: &str, can_opt_in: bool) -> String {
    let version = crate::version_words::shown_version(Some(line));
    let words = crate::version_words::terminal_hermes(version.as_deref());
    let mut answer = crate::version_words::with_prefix(&reason_prefix(why), &words);
    if let Some((_, detail)) = why.split_once("): ")
        && !detail.is_empty()
    {
        answer.push(' ');
        answer.push_str(detail);
    }
    if can_opt_in {
        format!(
            "{answer} Install Hermes at commit {REVIEWED_COMMIT}, or set {} = true under [runtime] in connector.toml to serve it anyway",
            crate::runtime::UNREVIEWED_VERSION_OPT_IN
        )
    } else {
        format!("{answer} Install Hermes at commit {REVIEWED_COMMIT} from a git checkout")
    }
}

/// The refusal of a Hermes that needs its own home (#1312), opt-in or
/// not: the terminal words, then what to install and how to point the
/// connector at it.
fn unsupported_refusal(why: &str) -> String {
    let words = crate::version_words::terminal_hermes(None);
    format!(
        "{} Install Hermes at commit {REVIEWED_COMMIT} from a git checkout beside it, in a folder that only you can change (for example `scripts/contract/install-hermes.sh pinned ~/hermes-pinned`), then {} (or put it first on the PATH the connector runs with)",
        crate::version_words::with_prefix(&reason_prefix(why), &words),
        hermes_bin_advice()
    )
}

/// The refusal of an unreviewed Hermes for a Mode 3 attempt: Mode 3 has
/// no opt-in, so none is offered.
fn mode3_refusal(why: &str) -> String {
    format!(
        "{why}. Mode 3 is served only by the reviewed Hermes, and has no opt-in: install Hermes at commit {REVIEWED_COMMIT} from a git checkout without local changes"
    )
}

/// Which gateway a release check is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Serving {
    /// B's shared gateway (Modes 1 and 2): an unreviewed release is served
    /// when B opted in (`allow`).
    Shared {
        /// `[runtime] allow_unreviewed_runtime_version`.
        allow: bool,
    },
    /// A Mode 3 attempt's gateway: the reviewed release only. The opt-in
    /// neither applies nor appears in the refusal.
    Mode3,
}

/// [`check`] against `reviewed`, for the gateway `serving` names. Inside
/// the crate only: outside tests `reviewed` is always [`REVIEWED_COMMIT`].
///
/// # Errors
///
/// See [`check_installed_against`].
pub(crate) fn check_against(
    bin: &Path,
    scratch: &Path,
    serving: Serving,
    reviewed: &str,
) -> Result<String, String> {
    check_installed_against(bin, scratch, serving, reviewed).map(|(line, _)| line)
}

/// [`check_against`], with the install directory: a Hermes that passes
/// always named one (else its commit is unknown, which is refused). The
/// supervisor runs it before every start. Inside the crate only: outside
/// tests `reviewed` is always [`REVIEWED_COMMIT`].
///
/// # Errors
///
/// See [`check`]. For [`Serving::Mode3`], any Hermes but the reviewed
/// commit without local changes.
pub(crate) fn check_installed_against(
    bin: &Path,
    scratch: &Path,
    serving: Serving,
    reviewed: &str,
) -> Result<(String, PathBuf), String> {
    let j = judge_with(bin, scratch, reviewed, Policy::Running, RUN_WAIT);
    if let Some(w) = &j.warning
        && !matches!(j.verdict, Verdict::NotAllowed(..))
    {
        batonly_core::elog!("batonly-connector: {}", grey_warning(w));
    }
    match ((j.verdict, j.line, j.dir), serving) {
        ((Verdict::NotAllowed(why, _), _, _), _) => Err(why),
        ((Verdict::Reviewed, line, Some(dir)), _) => Ok((line, dir)),
        ((Verdict::Unreviewed(why), line, Some(dir)), Serving::Shared { allow: true }) => {
            batonly_core::elog!("{}", crate::runtime::unreviewed_version_warning(&why));
            Ok((line, dir))
        }
        ((Verdict::Unreviewed(why), _, _), Serving::Mode3) => Err(mode3_refusal(&why)),
        ((Verdict::Unreviewed(why), line, _), Serving::Shared { .. }) => {
            Err(refusal(&why, &line, true))
        }
        ((Verdict::Unknown(why), line, _), _) => Err(refusal(&why, &line, false)),
        ((Verdict::Unsupported(why), _, _), _) => Err(unsupported_refusal(&why)),
        ((Verdict::Reviewed, _, None), _) => Err(refusal(
            &format!("{HERMES_VERSION_UNKNOWN}: `hermes --version` names no install directory"),
            "unknown",
            false,
        )),
    }
}

/// [`check`], with the install directory `hermes --version` named.
///
/// # Errors
///
/// See [`check`].
pub fn check_installed(
    bin: &Path,
    scratch: &Path,
    allow: bool,
) -> Result<(String, PathBuf), String> {
    check_installed_against(bin, scratch, Serving::Shared { allow }, REVIEWED_COMMIT)
}

/// Check the Hermes at `bin` against [`REVIEWED_COMMIT`]: `Ok` with its
/// version line when it is the reviewed commit, or another commit (or
/// local changes) and `allow` (then with a warning on stderr, every time).
/// It blocks for up to about three minutes (`hermes --version`, then two
/// `git` runs, each within [`run_output`]'s bounds for [`RUN_WAIT`]): call
/// it off the async runtime.
///
/// # Errors
///
/// The refusal: an unreviewed Hermes without `allow`, or one whose commit
/// can't be established.
pub fn check(bin: &Path, scratch: &Path, allow: bool) -> Result<String, String> {
    check_against(bin, scratch, Serving::Shared { allow }, REVIEWED_COMMIT)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A program still open for writing when it is first run (ETXTBSY on
    /// Linux) is tried again once the writer closes it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_busy_program_is_run_once_its_writer_closes_it() {
        use std::os::unix::fs::OpenOptionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("busy");
        std::fs::write(&p, "").unwrap();
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .mode(0o755)
            .open(&p)
            .unwrap();
        std::io::Write::write_all(&mut f, b"#!/bin/sh\necho ran\n").unwrap();
        std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            drop(f);
        });
        let out = run_within(
            std::process::Command::new(&p),
            "busy",
            Duration::from_secs(10),
        );
        closer.join().unwrap();
        assert_eq!(out.unwrap().trim(), "ran");
    }

    fn sh(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    /// A git checkout with one commit, and a `hermes` that names it as its
    /// install directory (and a misleading banner commit).
    fn install(root: &Path) -> (PathBuf, PathBuf, String) {
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        sh(&src, &["init", "-q"]);
        std::fs::write(src.join("a.py"), "x = 1\n").unwrap();
        sh(&src, &["add", "a.py"]);
        sh(&src, &["commit", "-q", "-m", "one"]);
        let head = sh(&src, &["rev-parse", "HEAD"]);
        let bin = crate::runtime::hermes::test_launcher_path(root);
        crate::runtime::hermes::write_test_executable(
            &bin,
            &format!(
                "#!/bin/sh\n[ \"$1\" = --version ] || exit 3\ngrep -q 'check: false' \"$HERMES_HOME/config.yaml\" || exit 4\necho 'Hermes Agent vgit.{} (2026.9.24) · upstream {}'\necho 'Install directory: {}'\n",
                &REVIEWED_COMMIT[..7],
                REVIEWED_COMMIT,
                src.display()
            ),
        );
        (bin, src, head)
    }

    #[test]
    fn the_checked_out_commit_decides_not_the_banner() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, src, head) = install(dir.path());
        let scratch = dir.path();
        // The checkout's commit, clean: reviewed.
        assert_eq!(judge(&bin, scratch, &head).0, Verdict::Reviewed);
        let shared = Serving::Shared { allow: false };
        assert!(check_against(&bin, scratch, shared, &head).is_ok());
        assert!(check_against(&bin, scratch, Serving::Mode3, &head).is_ok());
        // The banner names the reviewed commit, the checkout does not.
        let (v, _) = judge(&bin, scratch, REVIEWED_COMMIT);
        assert!(
            matches!(&v, Verdict::Unreviewed(w) if w.starts_with("hermes_version_unreviewed (commit=")),
            "{v:?}"
        );
        let err = check(&bin, scratch, false).unwrap_err();
        assert!(
            err.contains("Can't share Hermes")
                && err.contains("Batonly works with Hermes at commit")
                && err.contains("Nothing was changed")
                && err.contains(REVIEWED_COMMIT)
                && err.contains("set allow_unreviewed_runtime_version = true"),
            "{err}"
        );
        // The opt-in serves it.
        assert!(check(&bin, scratch, true).is_ok());
        // A Mode 3 attempt has no opt-in, and its refusal offers none.
        let err = check_against(&bin, scratch, Serving::Mode3, REVIEWED_COMMIT).unwrap_err();
        assert!(
            err.starts_with("hermes_version_unreviewed (commit=") && err.contains(REVIEWED_COMMIT),
            "{err}"
        );
        assert!(err.contains("has no opt-in"), "{err}");
        assert!(!err.contains("allow_unreviewed_runtime_version"), "{err}");
        assert!(!err.contains("connector.toml"), "{err}");
        // Local changes (an untracked file too) are not the reviewed commit.
        std::fs::write(src.join("b.py"), "y = 2\n").unwrap();
        let (v, _) = judge(&bin, scratch, &head);
        assert!(
            matches!(&v, Verdict::Unreviewed(w) if w.contains("dirty=true")),
            "{v:?}"
        );
        // The throwaway homes are gone.
        assert!(
            std::fs::read_dir(scratch)
                .unwrap()
                .filter_map(Result::ok)
                .all(|e| !e
                    .file_name()
                    .to_string_lossy()
                    .starts_with("hermes-version-"))
        );
    }

    /// Output larger than a pipe's buffer does not block the command: it
    /// is drained while the command runs, kept up to the cap, and a
    /// command that never ends is still stopped once its deadline is seen.
    #[test]
    fn large_output_is_drained_and_a_hang_times_out() {
        let sh_c = |script: &str| {
            let mut c = std::process::Command::new("/bin/sh");
            c.arg("-c").arg(script);
            c
        };
        // 3 MiB, over the default pipe buffer sizes, then a last line.
        let out = run_within(
            sh_c("head -c 3145728 /dev/zero | tr '\\0' 'x'; echo; echo done"),
            "big",
            Duration::from_secs(60),
        )
        .unwrap();
        assert_eq!(out.len(), MAX_OUTPUT_BYTES);
        assert!(out.bytes().all(|b| b == b'x'));
        // A few lines are kept whole.
        let out = run_within(sh_c("echo one; echo two"), "small", Duration::from_secs(60)).unwrap();
        assert_eq!(out, "one\ntwo\n");
        // Failing, and hanging while it floods its stdout.
        let err =
            run_within(sh_c("echo x; exit 3"), "failing", Duration::from_secs(60)).unwrap_err();
        assert!(err.starts_with("failing failed"), "{err}");
        let started = Instant::now();
        let err = run_within(sh_c("exec yes"), "flood", Duration::from_millis(300)).unwrap_err();
        assert!(err.contains("did not finish"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    /// #1312: a Hermes that stops in the throwaway home because its
    /// dependency environment lives in its own home is "unsupported",
    /// refused with or without the opt-in and for Mode 3, and the refusal
    /// says what to install. Only that message does it: any other failure
    /// is still unknown, and stderr is kept for that only.
    #[test]
    fn a_hermes_that_needs_its_own_home_is_unsupported_not_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let bin = crate::runtime::hermes::test_launcher_path(dir.path());
        crate::runtime::hermes::write_test_executable(
            &bin,
            "#!/bin/sh\necho 'hermes: no dependency environment is committed for this install; run `hermes pm repair`' >&2\nexit 1\n",
        );
        let (v, line) = judge(&bin, dir.path(), REVIEWED_COMMIT);
        assert!(
            matches!(&v, Verdict::Unsupported(w) if w.starts_with("hermes_version_unsupported (reviewed=")),
            "{v:?}"
        );
        assert_eq!(line, "unknown");
        for allow in [false, true] {
            let err = check(&bin, dir.path(), allow).unwrap_err();
            assert!(err.starts_with("hermes_version_unsupported"), "{err}");
            assert!(err.contains(REVIEWED_COMMIT), "{err}");
            assert!(
                err.contains("Can't tell which version of Hermes this is.")
                    && err.contains("Batonly works with Hermes at commit"),
                "{err}"
            );
            assert!(
                err.contains("install-hermes.sh pinned ~/hermes-pinned"),
                "{err}"
            );
            assert!(!err.contains("pinned <folder>"), "{err}");
            assert!(!err.contains("allow_unreviewed_runtime_version"), "{err}");
            // Hermes's own words are not quoted.
            assert!(!err.contains("pm repair"), "{err}");
        }
        let err = check_against(&bin, dir.path(), Serving::Mode3, REVIEWED_COMMIT).unwrap_err();
        assert!(err.starts_with("hermes_version_unsupported"), "{err}");
        // Other words on stderr, or the words on stdout: unknown.
        for script in [
            "#!/bin/sh\necho 'Traceback: ModuleNotFoundError' >&2\nexit 1\n",
            "#!/bin/sh\necho 'no dependency environment is committed'\nexit 1\n",
        ] {
            crate::runtime::hermes::write_test_executable(&bin, script);
            let (v, _) = judge(&bin, dir.path(), REVIEWED_COMMIT);
            assert!(
                matches!(&v, Verdict::Unknown(w) if w.starts_with("hermes_version_unknown")),
                "{script}: {v:?}"
            );
        }
        // A program that succeeds and writes to stderr is read as before.
        let (_, _, head) = install(dir.path());
        let text = std::fs::read_to_string(&bin).unwrap();
        crate::runtime::hermes::write_test_executable(
            &bin,
            &text.replacen(
                "#!/bin/sh\n",
                "#!/bin/sh\necho 'no dependency environment is committed' >&2\n",
                1,
            ),
        );
        assert_eq!(judge(&bin, dir.path(), &head).0, Verdict::Reviewed);
    }

    /// A failed run keeps the start of its stderr, bounded, even when it
    /// floods it; a successful one is unaffected by what it wrote there.
    #[test]
    fn a_failed_run_keeps_a_bounded_stderr() {
        let sh_c = |script: &str| {
            let mut c = std::process::Command::new("/bin/sh");
            c.arg("-c").arg(script);
            c
        };
        let f = run_output(sh_c("echo why >&2; exit 2"), "x", Duration::from_secs(60)).unwrap_err();
        assert!(f.why.starts_with("x failed"), "{}", f.why);
        assert_eq!(f.stderr, "why\n");
        let f = run_output(
            sh_c("head -c 3145728 /dev/zero | tr '\\0' 'e' >&2; exit 2"),
            "flood",
            Duration::from_secs(60),
        )
        .unwrap_err();
        assert_eq!(f.stderr.len(), MAX_STDERR_BYTES);
        let out = run_output(
            sh_c("head -c 3145728 /dev/zero | tr '\\0' 'e' >&2; echo ok"),
            "ok",
            Duration::from_secs(60),
        )
        .unwrap();
        assert_eq!(out, "ok\n");
        // A process left holding stderr does not hold up the failure.
        let started = Instant::now();
        let f = run_output(
            sh_c("sleep 30 >/dev/null & echo why >&2; exit 2"),
            "left",
            Duration::from_secs(60),
        )
        .unwrap_err();
        assert!(f.why.starts_with("left failed"), "{}", f.why);
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(!format!("{f:?}").contains("why\n"));
    }

    /// A run that times out is ended with its process group: a process it
    /// started is ended too, and does not keep holding its stdout.
    #[test]
    fn a_timed_out_run_ends_what_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let mut c = std::process::Command::new("/bin/sh");
        c.arg("-c")
            .arg("sleep 300 & echo $! > \"$1\"; wait")
            .arg("sh")
            .arg(&pidfile);
        let err = run_within(c, "tree", Duration::from_millis(500)).unwrap_err();
        assert!(err.contains("did not finish"), "{err}");
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let pid = rustix::process::Pid::from_raw(pid).unwrap();
        let started = Instant::now();
        // Gone (its new parent, init or a subreaper, launchd on macOS,
        // reaps it).
        while rustix::process::test_kill_process(pid).is_ok() {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "the grandchild still runs"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn an_unknown_install_is_refused_even_with_the_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, src, _) = install(dir.path());
        // Not a git checkout.
        std::fs::remove_dir_all(src.join(".git")).unwrap();
        let err = check(&bin, dir.path(), true).unwrap_err();
        assert!(err.starts_with("hermes_version_unknown (dir="), "{err}");
        assert!(!err.contains("allow_unreviewed_runtime_version"), "{err}");
        // No install directory named.
        crate::runtime::hermes::write_test_executable(
            &bin,
            "#!/bin/sh\necho 'Hermes Agent v1.0 (2026.9.24)'\n",
        );
        let err = check(&bin, dir.path(), true).unwrap_err();
        assert!(err.contains("names no install directory"), "{err}");
        // Hermes failing.
        crate::runtime::hermes::write_test_executable(&bin, "#!/bin/sh\nexit 1\n");
        assert!(
            check(&bin, dir.path(), true)
                .unwrap_err()
                .starts_with("hermes_version_unknown")
        );
    }
}

/// #1342: the trust check decides before anything runs, by [`Policy`].
#[cfg(test)]
mod trust_tests {
    use super::*;

    /// The warning names the release that will refuse, and no path.
    #[test]
    fn the_grey_warning_names_the_release_and_no_path() {
        use crate::runtime::program_trust::{Finding, GREY_REFUSED_FROM, Problem, Role};
        let w = grey_warning(&Finding {
            problem: Problem::Group,
            role: Role::Environment,
            path: PathBuf::from("/Users/alex/secret-place"),
        });
        assert!(w.contains(GREY_REFUSED_FROM), "{w}");
        assert!(w.contains("only you can change"), "{w}");
        // The warning says which case it is (#1391): a setup that runs,
        // while the same program picked now is refused.
        assert!(w.contains("found or chosen now is refused at once"), "{w}");
        assert!(!w.contains("secret-place"), "{w}");
    }

    /// A Hermes in a folder that a group (macOS `staff`, not `admin`) may
    /// write: a new find is refused and not run; a setup that already runs
    /// goes on, with the warning, until [`crate::runtime::program_trust::GREY_REFUSED`].
    #[cfg(target_os = "macos")]
    #[test]
    fn a_group_writable_hermes_is_refused_when_new_and_warned_when_running() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("shared");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o775)).unwrap();
        if std::fs::metadata(&dir).unwrap().gid() == 80 {
            return; // an admin group folder is accepted: nothing to show here
        }
        let marker = d.path().join("ran");
        let bin = dir.join("hermes");
        std::fs::write(
            &bin,
            format!(
                "#!/bin/sh\ntouch '{}'\necho 'Hermes Agent v1'\n",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let scratch = d.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let new = judge_with(&bin, &scratch, REVIEWED_COMMIT, Policy::New, RUN_WAIT);
        assert!(
            matches!(
                new.verdict,
                Verdict::NotAllowed(_, crate::runtime::program_trust::Problem::Group)
            ),
            "{:?}",
            new.verdict
        );
        assert!(!marker.exists(), "a refused Hermes was run");
        let running = judge_with(&bin, &scratch, REVIEWED_COMMIT, Policy::Running, RUN_WAIT);
        assert!(
            marker.exists(),
            "a running setup goes on during the warning period"
        );
        assert!(running.warning.is_some());
        assert!(
            matches!(running.verdict, Verdict::Unknown(_)),
            "{:?}",
            running.verdict
        );
        // The refusal says what to do, and names no path.
        let Verdict::NotAllowed(why, _) = new.verdict else {
            unreachable!()
        };
        assert!(why.contains("only you can change"), "{why}");
        assert!(!why.contains(&*dir.to_string_lossy()), "{why}");
    }
}

/// The `hermes_bin` advice, against the real config loader (on every
/// platform). The beta notes' copy is checked by
/// `scripts/ci/test_doc_advice.py`, not here: a Rust test reading a doc
/// would make every edit of that doc run the Rust legs.
#[cfg(test)]
mod advice_tests {
    use super::*;
    use crate::daemon::config::{ConnectorConfig, RuntimeConfig};

    /// A Hermes config, with `line` put right under the section `under`.
    /// Nothing in it is refused on any platform (no `per_requester`, which
    /// Windows refuses for now), so only the line decides.
    fn with_line(under: &str, line: &str) -> String {
        let base = "[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"custom\"\nmodel = \"m\"\nbase_url = \"https://models.example/v1\"\n[[agents]]\nid = \"research\"\nname = \"Research\"\n";
        let mut out = String::new();
        for l in base.lines() {
            out.push_str(l);
            out.push('\n');
            if l == under {
                out.push_str(line);
                out.push('\n');
            }
        }
        assert!(out.contains(line), "no {under} in the base config");
        out
    }

    /// Each example line, and the path it gives.
    const EXAMPLES: [(&str, &str); 4] = [
        (
            HERMES_BIN_EXAMPLE_MAC,
            "/Users/alex/hermes-pinned/bin/hermes",
        ),
        (
            HERMES_BIN_EXAMPLE_LINUX,
            "/home/alex/hermes-pinned/bin/hermes",
        ),
        (
            HERMES_BIN_EXAMPLE_WINDOWS,
            r"C:\Users\alex\hermes-pinned\bin\hermes.exe",
        ),
        (
            HERMES_BIN_EXAMPLE_WINDOWS_APOSTROPHE,
            r"C:\Users\O'Brien\hermes-pinned\bin\hermes.exe",
        ),
    ];

    /// #1342: every example is a folder inside one person's own user
    /// folder ([`example_in_own_folder`]), and the rule refuses the old
    /// examples and every shared or system place.
    #[test]
    fn every_example_is_inside_a_users_own_folder() {
        for (line, path) in EXAMPLES {
            example_in_own_folder(path).unwrap_or_else(|e| panic!("{line}: {e}"));
        }
        for old in [
            "/opt/hermes-pinned/bin/hermes",
            r"C:\hermes-pinned\bin\hermes.exe",
            "/usr/local/bin/hermes",
            "/usr/local/bin/openclaw",
            r"C:\Users\Public\hermes\hermes.exe",
            "/Users/Shared/hermes/bin/hermes",
            r"C:\Program Files\Hermes\hermes.exe",
            "/home/alex/../bob/hermes/bin/hermes",
            "/Users/alex/hermes",
            "/opt/homebrew/bin/hermes",
            "/tmp/hermes/bin/hermes",
        ] {
            assert!(example_in_own_folder(old).is_err(), "{old} passed");
        }
    }

    #[test]
    fn the_hermes_bin_advice_parses_where_it_says() {
        assert!(
            HERMES_BIN_ADVICE.contains(&format!("under {HERMES_BIN_SECTION} in connector.toml")),
            "{HERMES_BIN_ADVICE}"
        );
        // The words name no value to copy: only the marked examples do.
        assert!(!HERMES_BIN_ADVICE.contains('='), "{HERMES_BIN_ADVICE}");
        // Every example, on every platform: each is valid TOML under the
        // section the advice names, and its string comes through unchanged.
        // That is all this proves: the loader does not check `hermes_bin`
        // for being absolute or usable, so a Windows path "parses" on Unix
        // too. Which example a person sees is chosen per platform
        // (`hermes_bin_advice`), and beta.md labels each.
        for (line, path) in EXAMPLES {
            let cfg = ConnectorConfig::parse(&with_line(HERMES_BIN_SECTION, line))
                .unwrap_or_else(|e| panic!("{line} gives a config that fails: {e}"));
            match cfg.runtime {
                RuntimeConfig::Hermes { hermes_bin, .. } => {
                    assert_eq!(hermes_bin.as_deref(), Some(Path::new(path)), "{line}");
                }
                other => panic!("not Hermes: {other:?}"),
            }
            // Under the agent, as an earlier text said, it does not parse.
            assert!(ConnectorConfig::parse(&with_line("[[agents]]", line)).is_err());
        }
        // Why the Windows example is single-quoted: in double quotes its
        // backslashes are escapes, and `\U` (no hex after it) and `\a` are
        // not valid ones.
        let doubled = HERMES_BIN_EXAMPLE_WINDOWS.replace('\'', "\"");
        assert!(ConnectorConfig::parse(&with_line(HERMES_BIN_SECTION, &doubled)).is_err());
        // And why a path with an apostrophe takes the double-quoted form:
        // single quotes end at the apostrophe.
        let single = "hermes_bin = 'C:\\Users\\O'Brien\\bin\\hermes.exe'";
        assert!(ConnectorConfig::parse(&with_line(HERMES_BIN_SECTION, single)).is_err());
        // The refusal and the doctor fix carry the words and this
        // platform's example, marked as one.
        let advice = hermes_bin_advice();
        assert!(advice.starts_with(HERMES_BIN_ADVICE), "{advice}");
        let mine = if cfg!(windows) {
            EXAMPLES[2].0
        } else if cfg!(target_os = "macos") {
            EXAMPLES[0].0
        } else {
            EXAMPLES[1].0
        };
        assert!(
            advice.contains(&format!(
                "; {HERMES_BIN_PLACE} ({HERMES_BIN_FOR_ALEX}: {mine}"
            )),
            "{advice}"
        );
        if cfg!(windows) {
            assert!(advice.contains(EXAMPLES[3].0), "{advice}");
        }
        let refusal = unsupported_refusal("hermes_version_unsupported (reviewed=b5f15a6d3188): x");
        assert!(refusal.contains(&advice), "{refusal}");
        assert!(
            refusal.contains("Can't tell which version of Hermes this is.")
                && refusal.contains("Batonly works with Hermes at commit")
                && refusal.contains(REVIEWED_COMMIT),
            "{refusal}"
        );
    }
}

/// The Windows environments, as pure functions (on every platform).
#[cfg(test)]
mod windows_env_tests {
    use super::*;

    /// B's account as the connector sees it, with B's own Hermes.
    const CONNECTOR: &[(&str, &str)] = &[
        ("SystemRoot", r"C:\Windows"),
        ("USERNAME", "b"),
        ("USERPROFILE", r"C:\Users\B"),
        ("HOMEDRIVE", "C:"),
        ("HOMEPATH", r"\Users\B"),
        ("HOME", r"C:\Users\B"),
        ("APPDATA", r"C:\Users\B\AppData\Roaming"),
        ("LOCALAPPDATA", r"C:\Users\B\AppData\Local"),
        ("TEMP", r"C:\Users\B\AppData\Local\Temp"),
        ("TMP", r"C:\Users\B\AppData\Local\Temp"),
        ("TMPDIR", r"C:\Users\B\AppData\Local\Temp"),
        (
            "HERMES_HOME",
            r"C:\Users\B\AppData\Local\hermes\profiles\work",
        ),
        ("HERMES_REAL_HOME", r"C:\Users\B"),
        ("HERMES_GATEWAY_LOCK_DIR", r"C:\Users\B\locks"),
        ("HERMES_DATA_DIR_SUFFIX", "-b"),
        ("XDG_STATE_HOME", r"C:\Users\B\.local\state"),
        ("XDG_CONFIG_HOME", r"C:\Users\B\.config"),
        ("PYTHONPATH", r"C:\Users\B\py"),
        ("PYTHONUSERBASE", r"C:\Users\B\pyuser"),
        ("HERMES_MANAGED_DIR", r"C:\Users\B\managed"),
        ("PIP_CONFIG_FILE", r"C:\Users\B\pip.ini"),
        ("GIT_CONFIG_GLOBAL", r"C:\Users\B\.gitconfig"),
        (
            "PATH",
            r"C:\Windows\System32;C:\Users\B\AppData\Local\hermes\bin;C:\Program Files\Git\cmd",
        ),
    ];

    fn sys() -> WindowsSystem {
        WindowsSystem::from_vars(
            |k: &str| {
                CONNECTOR
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| OsString::from(*v))
            },
            |d: &str| d.ends_with(r"\Git\cmd"),
        )
    }

    fn get(env: &[(&str, OsString)], k: &str) -> Option<String> {
        env.iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.to_string_lossy().into_owned())
    }

    /// `hermes --version` on Windows: every location Hermes works out
    /// (as in `profile`'s `hermes_resolves_every_windows_location_inside_the_home`)
    /// is in the throwaway home, nothing in B's profile or B's own Hermes
    /// home, and no variable that would move one is passed.
    #[test]
    fn the_windows_version_run_keeps_every_hermes_location_in_the_throwaway_home() {
        let dir = r"C:\Users\B\AppData\Local\batonly\connector\hermes-version-x1";
        let env = windows_version_env(OsStr::new(dir), &sys());
        let get = |k: &str| get(&env, k);
        let inside = |what: &str, p: &str| {
            assert!(
                p.starts_with(&format!(r"{dir}\")) || p == dir,
                "{what} is outside the throwaway home: {p}"
            );
        };
        // The home, and the default it would fall back to.
        assert_eq!(get("HERMES_HOME").as_deref(), Some(dir));
        assert_eq!(get("HERMES_DATA_DIR_SUFFIX"), None);
        inside(
            "the default home",
            &format!(r"{}\hermes", get("LOCALAPPDATA").unwrap()),
        );
        // `Path.home()` and `~`: USERPROFILE, else HOMEDRIVE + HOMEPATH.
        let user_home = get("USERPROFILE").unwrap();
        inside("Path.home()", &user_home);
        assert_eq!(get("HOME").unwrap(), user_home);
        assert_eq!(
            format!("{}{}", get("HOMEDRIVE").unwrap(), get("HOMEPATH").unwrap()),
            user_home
        );
        inside("APPDATA", &get("APPDATA").unwrap());
        inside("LOCALAPPDATA", &get("LOCALAPPDATA").unwrap());
        for k in ["TMPDIR", "TEMP", "TMP"] {
            inside(k, &get(k).unwrap());
        }
        // The lock directory: `%USERPROFILE%\.local\state\hermes`.
        assert_eq!(get("HERMES_GATEWAY_LOCK_DIR"), None);
        assert_eq!(get("XDG_STATE_HOME"), None);
        assert_eq!(get("HERMES_REAL_HOME"), None);
        // No managed scope (a path under the home's `.env` file) and no pip
        // configuration.
        assert_eq!(
            get("HERMES_MANAGED_DIR").unwrap(),
            format!(r"{dir}\.env\no-managed-scope")
        );
        assert_eq!(get("PIP_CONFIG_FILE").as_deref(), Some("nul"));
        for k in [
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_CACHE_HOME",
            "HERMES_KANBAN_HOME",
            "HERMES_SHARED_AUTH_DIR",
            "HERMES_RUNTIME_DIR",
            "HERMES_INSTALL_ROOT",
            "PYTHONPATH",
            "PYTHONHOME",
            "PYTHONUSERBASE",
            "GIT_CONFIG_GLOBAL",
        ] {
            assert_eq!(get(k), None, "{k}");
        }
        // No value names B's profile outside the throwaway home.
        for (k, v) in &env {
            for part in v.to_string_lossy().split(';') {
                assert!(
                    !part.starts_with(r"C:\Users\B") || part.starts_with(dir),
                    "{k} names B's profile: {part}"
                );
            }
        }
    }

    /// git (and the base of `hermes --version`) on Windows: the system
    /// directories and Git for Windows, nothing of B's profile, so no global
    /// git configuration.
    #[test]
    fn the_windows_tool_run_has_nothing_of_b_s_profile() {
        let env = windows_tool_env(&sys());
        assert_eq!(
            env.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
            ["SystemRoot", "PATH"]
        );
        assert_eq!(get(&env, "SystemRoot").as_deref(), Some(r"C:\Windows"));
        assert_eq!(
            get(&env, "PATH").unwrap(),
            format!(
                r"{};C:\Program Files\Git\cmd",
                windows_system_path(r"C:\Windows")
            )
        );
        // Without Git for Windows on B's PATH: the system directories only.
        let no_git = WindowsSystem {
            git_dir: None,
            ..sys()
        };
        assert_eq!(
            get(&windows_tool_env(&no_git), "PATH").unwrap(),
            windows_system_path(r"C:\Windows")
        );
    }
}

#[cfg(all(test, unix))]
mod spawn_tests {
    use super::*;

    /// A bare name is started from its absolute path on the system `PATH`
    /// (std then uses `posix_spawn`, no `fork`); a path or an unknown name
    /// is kept as given.
    #[test]
    fn a_bare_program_is_found_on_the_system_path() {
        let sh = on_system_path(Path::new("sh"));
        assert!(sh.is_absolute(), "{}", sh.display());
        assert!(sh.ends_with("sh"));
        assert_eq!(
            on_system_path(Path::new("/opt/x/git")),
            PathBuf::from("/opt/x/git")
        );
        assert_eq!(on_system_path(Path::new("./git")), PathBuf::from("./git"));
        assert_eq!(
            on_system_path(Path::new("no-such-program-batonly")),
            PathBuf::from("no-such-program-batonly")
        );
    }
}
