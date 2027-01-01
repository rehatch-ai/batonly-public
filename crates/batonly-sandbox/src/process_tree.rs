//! Scoped process-tree control for one boxed task.
//!
//! A boxed agent is started in its own process group, but a command it runs
//! may call `setsid`/`setpgid` or fork grandchildren into new groups and
//! sessions. Killing only the leader's process group then leaves those
//! descendants running. [`TaskProcessTree`] keeps the root's process identity
//! and walks the OS process table (`/proc` on Linux, `/bin/ps` on macOS and
//! other Unix systems) to find its descendants, freezes the complete tree so
//! nothing can fork away while it is being stopped, escalates from `SIGTERM`
//! to `SIGKILL`, and confirms that no tracked process is still running.
//!
//! Only processes whose identity (pid and start time) is already in the
//! task's tree are signalled; a reused pid is never adopted. Linux signals go
//! through `pidfd_open`/`pidfd_send_signal` after checking the start time, so
//! a reused pid cannot be signalled. Other Unix systems re-read the process
//! start time immediately before each signal.

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use std::fs;
#[cfg(target_os = "linux")]
use std::os::unix::fs::MetadataExt as _;
#[cfg(not(target_os = "linux"))]
use std::process::{Command, Stdio};

use rustix::process::{Pid, Signal};

const FREEZE_WAIT: Duration = Duration::from_secs(5);
const NORMAL_FREEZE_WAIT: Duration = Duration::from_millis(500);
const KILL_WAIT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(5);
const NORMAL_LOOKUP_RETRIES: usize = 3;
const FREEZE_LOOKUP_RETRIES: usize = 3;
/// How often a running task refreshes its tracked descendants in the first
/// seconds after start, and after that. Tracking while the root is alive keeps
/// an own-process-group child in the tracked set even if the root exits and
/// reparents it before cancel or timeout cleanup starts.
pub const TRACK_INTERVAL_FAST: Duration = Duration::from_millis(100);
pub const TRACK_INTERVAL_SLOW: Duration = Duration::from_secs(1);
pub const TRACK_FAST_WINDOW: Duration = Duration::from_secs(5);

#[cfg(test)]
static TEST_SNAPSHOT_FAILURES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// One process as seen in an OS process-table snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProcInfo {
    pid: u32,
    ppid: u32,
    pgid: u32,
    uid: i64,
    start: String,
    state: String,
}

impl ProcInfo {
    fn identity(&self) -> Identity {
        Identity {
            pid: self.pid,
            start: self.start.clone(),
        }
    }

    fn is_zombie(&self) -> bool {
        self.state
            .bytes()
            .next()
            .is_some_and(|b| matches!(b, b'Z' | b'X' | b'x'))
    }

    fn is_stopped(&self) -> bool {
        self.state
            .bytes()
            .next()
            .is_some_and(|b| matches!(b, b'T' | b't'))
    }
}

/// A process identity that survives pid checks: a reused pid has a different
/// start time and is never matched to a tracked process.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Identity {
    pid: u32,
    start: String,
}

#[derive(Default)]
struct Tracked {
    root: Option<Identity>,
    known: HashMap<u32, Identity>,
}

enum SignalOutcome {
    Sent,
    Gone,
}

/// Process-tree controller for one task whose root was spawned in its own
/// process group (process group id equal to the root pid).
pub struct TaskProcessTree {
    root_pid: u32,
    caller_id: u32,
    caller_user: u32,
    tracked: Mutex<Tracked>,
    finished: AtomicBool,
}

impl TaskProcessTree {
    /// Captures the identity of `root_pid` while the child is still alive.
    ///
    /// A failure to read the process table now is not fatal: a later
    /// terminate/kill call reads it again and fails closed if it still cannot
    /// see the tree.
    #[must_use]
    pub fn new(root_pid: u32) -> Self {
        let caller_id = std::process::id();
        let caller_user = rustix::process::geteuid().as_raw();
        let tree = Self {
            root_pid,
            caller_id,
            caller_user,
            tracked: Mutex::new(Tracked::default()),
            finished: AtomicBool::new(false),
        };
        if let Ok(Some(root)) = read_process(root_pid)
            && root.uid == i64::from(caller_user)
        {
            let mut tracked = tree.tracked.lock().unwrap_or_else(PoisonError::into_inner);
            let identity = root.identity();
            tracked.root = Some(identity.clone());
            tracked.known.insert(root_pid, identity);
        }
        tree
    }

    /// Refreshes the tracked descendants from the current process table.
    ///
    /// Callers run this while the root is alive (for example from the task
    /// wait loop) so a child that starts its own process group or session is
    /// already tracked when the root exits or is killed and the child is
    /// reparented to pid 1. A failed lookup leaves the existing tracked set
    /// unchanged.
    ///
    /// # Errors
    ///
    /// The process table could not be read.
    pub fn track(&self) -> io::Result<()> {
        if self.finished.load(Ordering::Acquire) {
            return Ok(());
        }
        let all = snapshot()?;
        let _ = self.refresh(&all);
        Ok(())
    }

    /// Asks every tracked process to stop gracefully (`SIGTERM`), then lets
    /// it continue so the signal can be handled. Callers wait their grace
    /// period and then call [`Self::kill`] to force-kill and confirm the whole
    /// tree is gone.
    ///
    /// # Errors
    ///
    /// The process table could not be read, or a verified signal could not be
    /// delivered.
    pub fn request_stop(&self) -> io::Result<()> {
        if self.finished.load(Ordering::Acquire) {
            return Ok(());
        }
        let active = self.freeze()?;
        if active.is_empty() {
            return Ok(());
        }
        let mut first_error = None;
        for proc_info in &active {
            if proc_info.is_zombie() {
                continue;
            }
            if let Err(error) = self.signal_identity(&proc_info.identity(), Signal::TERM)
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        for proc_info in &active {
            if proc_info.is_zombie() {
                continue;
            }
            if let Err(error) = self.signal_identity(&proc_info.identity(), Signal::CONT)
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    /// Force-kills the whole tracked process tree and waits until every
    /// tracked process is gone.
    ///
    /// # Errors
    ///
    /// The process table could not be read, a signal failed, or descendants
    /// remained after [`KILL_WAIT`].
    pub async fn kill(&self) -> io::Result<()> {
        if self.finished.load(Ordering::Acquire) {
            return Ok(());
        }
        self.freeze()?;
        let deadline = Instant::now() + KILL_WAIT;
        loop {
            let active = self.active()?;
            if active.is_empty() {
                self.finished.store(true, Ordering::Release);
                return Ok(());
            }
            for proc_info in &active {
                if proc_info.is_zombie() {
                    continue;
                }
                self.signal_identity(&proc_info.identity(), Signal::KILL)?;
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("{} task processes still running after kill", active.len()),
                ));
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// Blocking variant of [`Self::kill`] for drop paths.
    ///
    /// # Errors
    ///
    /// The process table could not be read, a signal failed, or descendants
    /// remained after [`KILL_WAIT`].
    pub fn kill_blocking(&self) -> io::Result<()> {
        if self.finished.load(Ordering::Acquire) {
            return Ok(());
        }
        self.freeze()?;
        let deadline = Instant::now() + KILL_WAIT;
        loop {
            let active = self.active()?;
            if active.is_empty() {
                self.finished.store(true, Ordering::Release);
                return Ok(());
            }
            for proc_info in &active {
                if proc_info.is_zombie() {
                    continue;
                }
                self.signal_identity(&proc_info.identity(), Signal::KILL)?;
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("{} task processes still running after kill", active.len()),
                ));
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    /// Best-effort cleanup after the root process already exited normally.
    ///
    /// Any discovered task descendants are still killed and confirmed gone
    /// when the process table can be read. A transient process-table lookup
    /// or signal error for a process that is not confirmed live does not turn
    /// a completed task into an error; [`Self::kill`] keeps the strict
    /// fail-closed behaviour for cancel and timeout.
    ///
    /// # Errors
    ///
    /// A known live task descendant remains running after the cleanup wait,
    /// or signalling it failed.
    pub async fn cleanup_after_exit(&self) -> io::Result<()> {
        if self.finished.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut last_error = None;
        if let Err(error) = self.freeze_for(NORMAL_FREEZE_WAIT) {
            last_error = Some(error);
        }
        let deadline = Instant::now() + KILL_WAIT;
        let mut lookup_failures = 0_usize;
        loop {
            match self.active() {
                Ok(active) if active.is_empty() => {
                    self.finished.store(true, Ordering::Release);
                    if let Some(error) = last_error {
                        tracing::warn!(
                            target: "batonly_sandbox::process_tree",
                            code = "cleanup_after_exit_degraded",
                            "normal-exit task tree cleanup completed without a clean freeze: {error}"
                        );
                    }
                    return Ok(());
                }
                Ok(active) => {
                    lookup_failures = 0;
                    let live_pids: Vec<u32> =
                        active.iter().map(|proc_info| proc_info.pid).collect();
                    for proc_info in &active {
                        if proc_info.is_zombie() {
                            continue;
                        }
                        if let Err(error) =
                            self.signal_identity(&proc_info.identity(), Signal::KILL)
                        {
                            last_error = Some(error);
                        }
                    }
                    if Instant::now() >= deadline {
                        let detail = last_error
                            .as_ref()
                            .map_or_else(String::new, |error| format!("; last error: {error}"));
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!(
                                "known task descendants still running after normal exit (pids {live_pids:?}){detail}"
                            ),
                        ));
                    }
                    tokio::time::sleep(POLL_INTERVAL).await;
                }
                Err(error) => {
                    lookup_failures += 1;
                    if last_error.is_none() {
                        last_error = Some(error);
                    }
                    if lookup_failures >= NORMAL_LOOKUP_RETRIES || Instant::now() >= deadline {
                        self.finished.store(true, Ordering::Release);
                        if let Some(error) = last_error {
                            tracing::warn!(
                                target: "batonly_sandbox::process_tree",
                                code = "cleanup_after_exit_lookup_failed",
                                "normal-exit task tree cleanup could not read the process table; completed task kept: {error}"
                            );
                        }
                        return Ok(());
                    }
                    tokio::time::sleep(POLL_INTERVAL).await;
                }
            }
        }
    }

    /// Freezes the complete current descendant tree so no member can fork or
    /// exit while the tree is stopped, and returns the stopped members.
    fn freeze(&self) -> io::Result<Vec<ProcInfo>> {
        self.freeze_for(FREEZE_WAIT)
    }

    fn freeze_for(&self, limit: Duration) -> io::Result<Vec<ProcInfo>> {
        let deadline = Instant::now() + limit;
        let mut previous: HashSet<Identity> = HashSet::new();
        let mut lookup_failures = 0_usize;
        loop {
            let all = match snapshot() {
                Ok(all) => {
                    lookup_failures = 0;
                    all
                }
                Err(error) => {
                    lookup_failures += 1;
                    if lookup_failures >= FREEZE_LOOKUP_RETRIES || Instant::now() >= deadline {
                        return Err(error);
                    }
                    std::thread::sleep(POLL_INTERVAL);
                    continue;
                }
            };
            let active = self.refresh(&all);
            let mut sent = false;
            for proc_info in &active {
                if proc_info.is_zombie() || proc_info.is_stopped() {
                    continue;
                }
                match self.signal_identity(&proc_info.identity(), Signal::STOP)? {
                    SignalOutcome::Sent => sent = true,
                    SignalOutcome::Gone => {}
                }
            }
            let current: HashSet<Identity> = active.iter().map(ProcInfo::identity).collect();
            if !sent && current == previous {
                return Ok(active);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "could not freeze the task process tree",
                ));
            }
            previous = current;
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    /// Returns the currently live tracked members, expanding the tracked set
    /// with any new descendants of a tracked live process.
    fn active(&self) -> io::Result<Vec<ProcInfo>> {
        let all = snapshot()?;
        Ok(self.refresh(&all))
    }

    fn is_ours(&self, proc_info: &ProcInfo) -> bool {
        proc_info.uid == i64::from(self.caller_user)
    }

    fn refresh(&self, all: &[ProcInfo]) -> Vec<ProcInfo> {
        let mut tracked = self.tracked.lock().unwrap_or_else(PoisonError::into_inner);
        if tracked.root.is_none()
            && let Some(root) = all
                .iter()
                .find(|proc_info| proc_info.pid == self.root_pid && self.is_ours(proc_info))
        {
            let identity = root.identity();
            tracked.root = Some(identity.clone());
            tracked.known.insert(root.pid, identity);
        }
        tracked.known.retain(|pid, identity| {
            all.iter()
                .any(|proc_info| proc_info.pid == *pid && proc_info.identity() == *identity)
        });
        let root_usable = tracked.root.is_some()
            && self.safe_target(self.root_pid)
            && !all.iter().any(|proc_info| {
                proc_info.pid == self.root_pid
                    && tracked
                        .root
                        .as_ref()
                        .is_some_and(|root| proc_info.identity() != *root)
            });
        if root_usable {
            for proc_info in all
                .iter()
                .filter(|proc_info| proc_info.pgid == self.root_pid && self.is_ours(proc_info))
            {
                if self.safe_target(proc_info.pid) {
                    tracked
                        .known
                        .entry(proc_info.pid)
                        .or_insert_with(|| proc_info.identity());
                }
            }
        }
        loop {
            let mut expanded = false;
            let live_parents: HashSet<u32> = all
                .iter()
                .filter(|proc_info| {
                    !proc_info.is_zombie()
                        && tracked
                            .known
                            .get(&proc_info.pid)
                            .is_some_and(|identity| *identity == proc_info.identity())
                })
                .map(|proc_info| proc_info.pid)
                .collect();
            for proc_info in all {
                if live_parents.contains(&proc_info.ppid)
                    && !tracked.known.contains_key(&proc_info.pid)
                    && self.safe_target(proc_info.pid)
                    && self.is_ours(proc_info)
                {
                    tracked.known.insert(proc_info.pid, proc_info.identity());
                    expanded = true;
                }
            }
            if !expanded {
                break;
            }
        }
        all.iter()
            .filter(|proc_info| {
                !proc_info.is_zombie()
                    && tracked
                        .known
                        .get(&proc_info.pid)
                        .is_some_and(|identity| *identity == proc_info.identity())
            })
            .cloned()
            .collect()
    }

    fn safe_target(&self, pid: u32) -> bool {
        pid > 1 && pid != self.caller_id
    }

    /// Signals the process only if its current start time still matches the
    /// tracked identity. A process that exited and whose pid was reused is
    /// treated as gone and never signalled.
    fn signal_identity(&self, identity: &Identity, signal: Signal) -> io::Result<SignalOutcome> {
        if !self.safe_target(identity.pid) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing to signal unsafe pid {}", identity.pid),
            ));
        }
        #[cfg(target_os = "linux")]
        {
            self.signal_linux(identity, signal)
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.signal_portable(identity, signal)
        }
    }

    #[cfg(target_os = "linux")]
    fn signal_linux(&self, identity: &Identity, signal: Signal) -> io::Result<SignalOutcome> {
        use rustix::process::{PidfdFlags, pidfd_open, pidfd_send_signal};

        let Some(raw) = i32::try_from(identity.pid).ok() else {
            return Ok(SignalOutcome::Gone);
        };
        let Some(pid) = Pid::from_raw(raw) else {
            return Ok(SignalOutcome::Gone);
        };
        let pidfd = match pidfd_open(pid, PidfdFlags::empty()) {
            Ok(pidfd) => pidfd,
            Err(rustix::io::Errno::SRCH) => return Ok(SignalOutcome::Gone),
            Err(rustix::io::Errno::NOSYS) => {
                // Very old kernels: verify the start time immediately before
                // a direct signal.
                let Some(current) = read_linux_process(identity.pid)? else {
                    return Ok(SignalOutcome::Gone);
                };
                if current.identity() != *identity || current.is_zombie() {
                    return Ok(SignalOutcome::Gone);
                }
                if current.uid != i64::from(self.caller_user) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("task process {} changed owner", identity.pid),
                    ));
                }
                return match rustix::process::kill_process(pid, signal) {
                    Ok(()) => Ok(SignalOutcome::Sent),
                    Err(rustix::io::Errno::SRCH) => Ok(SignalOutcome::Gone),
                    Err(error) => Err(error.into()),
                };
            }
            Err(error) => return Err(error.into()),
        };
        let current = read_linux_process(identity.pid)?;
        let Some(current) = current else {
            return Ok(SignalOutcome::Gone);
        };
        if current.identity() != *identity || current.is_zombie() {
            return Ok(SignalOutcome::Gone);
        }
        if current.uid != i64::from(self.caller_user) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("task process {} changed owner", identity.pid),
            ));
        }
        match pidfd_send_signal(&pidfd, signal) {
            Ok(()) => Ok(SignalOutcome::Sent),
            Err(rustix::io::Errno::SRCH) => Ok(SignalOutcome::Gone),
            Err(error) => Err(error.into()),
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn signal_portable(&self, identity: &Identity, signal: Signal) -> io::Result<SignalOutcome> {
        let Some(current) = snapshot_pid(identity.pid)? else {
            return Ok(SignalOutcome::Gone);
        };
        if current.identity() != *identity || current.is_zombie() {
            return Ok(SignalOutcome::Gone);
        }
        if current.uid != i64::from(self.caller_user) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("task process {} changed owner", identity.pid),
            ));
        }
        let Some(pid) = i32::try_from(identity.pid).ok().and_then(Pid::from_raw) else {
            return Ok(SignalOutcome::Gone);
        };
        match rustix::process::kill_process(pid, signal) {
            Ok(()) => Ok(SignalOutcome::Sent),
            Err(rustix::io::Errno::SRCH) => Ok(SignalOutcome::Gone),
            Err(error) => Err(error.into()),
        }
    }
}

fn snapshot() -> io::Result<Vec<ProcInfo>> {
    #[cfg(test)]
    if TEST_SNAPSHOT_FAILURES
        .try_update(Ordering::AcqRel, Ordering::Acquire, |remaining| {
            remaining.checked_sub(1)
        })
        .is_ok()
    {
        return Err(io::Error::other("injected process-table snapshot failure"));
    }
    snapshot_os()
}

fn read_process(pid: u32) -> io::Result<Option<ProcInfo>> {
    #[cfg(target_os = "linux")]
    {
        read_linux_process(pid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        snapshot_pid(pid)
    }
}

#[cfg(target_os = "linux")]
fn snapshot_os() -> io::Result<Vec<ProcInfo>> {
    let mut out = Vec::new();
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if let Some(info) = read_linux_process(pid)? {
            out.push(info);
        }
    }
    Ok(out)
}

#[cfg(target_os = "linux")]
fn proc_process_missing(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(3)
}

#[cfg(target_os = "linux")]
fn read_linux_process(pid: u32) -> io::Result<Option<ProcInfo>> {
    let stat = match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat,
        Err(error) if proc_process_missing(&error) => return Ok(None),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return Ok(None),
        Err(error) => return Err(error),
    };
    let uid = match fs::metadata(format!("/proc/{pid}")) {
        Ok(meta) => meta.uid(),
        Err(error) if proc_process_missing(&error) => return Ok(None),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return Ok(None),
        Err(error) => return Err(error),
    };
    parse_linux_stat(pid, uid, &stat)
}

#[cfg(target_os = "linux")]
fn parse_linux_stat(pid: u32, uid: u32, stat: &str) -> io::Result<Option<ProcInfo>> {
    let Some((_, rest)) = stat.rsplit_once(')') else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "malformed /proc stat line",
        ));
    };
    let fields: Vec<&str> = rest.split_whitespace().collect();
    if fields.len() <= 19 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "short /proc stat line",
        ));
    }
    let parse_field = |value: &str| -> io::Result<u32> {
        value
            .parse::<u32>()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad number in /proc stat"))
    };
    Ok(Some(ProcInfo {
        pid,
        ppid: parse_field(fields[1])?,
        pgid: parse_field(fields[2])?,
        uid: i64::from(uid),
        start: fields[19].to_owned(),
        state: fields[0].to_owned(),
    }))
}

#[cfg(not(target_os = "linux"))]
fn snapshot_os() -> io::Result<Vec<ProcInfo>> {
    let output = Command::new("/bin/ps")
        .args(["-axww", "-o", "pid=,ppid=,pgid=,uid=,lstart=,stat="])
        .env_clear()
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "/bin/ps failed: {}",
            output.status
        )));
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "/bin/ps output is not UTF-8"))?;
    let caller_user = i64::from(rustix::process::geteuid().as_raw());
    let mut out = Vec::new();
    for line in text.lines() {
        if line
            .split_whitespace()
            .next()
            .is_some_and(|first| first.bytes().all(|byte| byte.is_ascii_digit()))
            && let Some(info) = parse_ps_line(line, caller_user)?
        {
            out.push(info);
        }
    }
    if out.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "/bin/ps returned no readable process lines",
        ));
    }
    Ok(out)
}

#[cfg(not(target_os = "linux"))]
fn snapshot_pid(pid: u32) -> io::Result<Option<ProcInfo>> {
    let output = Command::new("/bin/ps")
        .args([
            "-p",
            &pid.to_string(),
            "-o",
            "pid=,ppid=,pgid=,uid=,lstart=,stat=",
        ])
        .env_clear()
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    if !output.status.success() {
        if String::from_utf8_lossy(&output.stdout).trim().is_empty() {
            return Ok(None);
        }
        return Err(io::Error::other(format!(
            "/bin/ps failed for pid {pid}: {}",
            output.status
        )));
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "/bin/ps output is not UTF-8"))?;
    let caller_user = i64::from(rustix::process::geteuid().as_raw());
    parse_ps_line(text.trim(), caller_user)
}

#[cfg(any(test, not(target_os = "linux")))]
fn parse_ps_line(line: &str, caller_user: i64) -> io::Result<Option<ProcInfo>> {
    if line.trim().is_empty() {
        return Ok(None);
    }
    let fields: Vec<&str> = line.split_whitespace().collect();
    // A malformed line for a process that is clearly another user can be
    // skipped without affecting this task; a malformed line for our own uid
    // (or an unreadable uid) fails closed.
    let foreign_uid = fields
        .get(3)
        .and_then(|value| value.parse::<i64>().ok())
        .is_some_and(|uid| uid != caller_user);
    // pid, ppid, pgid, uid, then `lstart` (five words: `Thu Jan 1 09:55:23
    // 2027`), then the state. The state is last because macOS `ps` can print
    // it blank (`mach_state_table[0]` is a space), leaving nine tokens.
    if fields.len() < 9 {
        if foreign_uid {
            return Ok(None);
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("malformed /bin/ps line: {line}"),
        ));
    }
    // macOS prints negative uids for legacy users (for example `-2` for
    // nobody); uid is signed here so those lines parse and are then ignored
    // as foreign in `refresh`. The other numeric columns must be plain
    // unsigned ids.
    let uid = fields[3].parse::<i64>().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("bad uid in /bin/ps line: {line}"),
        )
    })?;
    let parse_id = |value: &str| -> io::Result<u32> {
        value
            .parse::<u32>()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad number in /bin/ps"))
    };
    let parsed = (|| -> io::Result<ProcInfo> {
        Ok(ProcInfo {
            pid: parse_id(fields[0])?,
            ppid: parse_id(fields[1])?,
            pgid: parse_id(fields[2])?,
            uid,
            start: fields[4..9].join(" "),
            state: fields
                .get(9..)
                .map_or_else(String::new, |rest| rest.join(" ")),
        })
    })();
    match parsed {
        Ok(info) => Ok(Some(info)),
        Err(_) if uid != caller_user => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::os::unix::process::CommandExt as _;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::sync::{Mutex, atomic::AtomicBool};
    use std::time::{Duration, Instant};

    use super::{ProcInfo, TEST_SNAPSHOT_FAILURES, TaskProcessTree, Tracked, parse_ps_line};

    static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    struct SnapshotFailureGuard;

    impl Drop for SnapshotFailureGuard {
        fn drop(&mut self) {
            TEST_SNAPSHOT_FAILURES.store(0, std::sync::atomic::Ordering::Release);
        }
    }

    struct ChildGuard(Option<Child>);

    struct TreeDropGuard<'a>(&'a TaskProcessTree);

    impl Drop for TreeDropGuard<'_> {
        fn drop(&mut self) {
            let _ = self.0.kill_blocking();
        }
    }

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(child) = &mut self.0 {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    fn sh_quote(text: &str) -> String {
        format!("'{}'", text.replace('\'', "'\\''"))
    }

    fn wait_for_file(path: &Path) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if path.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("pid file was not written: {}", path.display());
    }

    fn wait_gone(pid: u32) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && process_alive(pid) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!process_alive(pid), "process {pid} survived cleanup");
    }

    fn process_alive(pid: u32) -> bool {
        let Some(pid) = i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        else {
            return false;
        };
        if rustix::process::test_kill_process(pid).is_err() {
            return false;
        }
        let state = Command::new("/bin/ps")
            .args(["-p", &pid.as_raw_nonzero().get().to_string(), "-o", "stat="])
            .output();
        state.is_ok_and(|output| {
            !String::from_utf8_lossy(&output.stdout)
                .trim_start()
                .starts_with('Z')
        })
    }

    #[tokio::test]
    async fn normal_exit_cleanup_retries_transient_snapshot_and_kills_leftover() {
        let _lock = TEST_LOCK.lock().await;
        let _reset = SnapshotFailureGuard;
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_path = dir.path().join("child.pid");
        let script = format!(
            "sleep 60 & echo $! > {}; exit 0",
            sh_quote(pid_path.to_str().unwrap())
        );
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command.process_group(0);
        let mut root = command.spawn().expect("spawn root");
        let root_pid = root.id();
        let tree = TaskProcessTree::new(root_pid);
        let status = root.wait().expect("wait root");
        assert!(status.success());
        wait_for_file(&pid_path);
        let child_pid: u32 = std::fs::read_to_string(&pid_path)
            .expect("pid file")
            .trim()
            .parse()
            .expect("pid");
        assert!(process_alive(child_pid));
        TEST_SNAPSHOT_FAILURES.store(1, std::sync::atomic::Ordering::Release);
        tree.cleanup_after_exit().await.expect("normal cleanup");
        wait_gone(child_pid);
    }

    #[tokio::test]
    async fn normal_exit_cleanup_tolerates_persistent_lookup_failure_but_strict_kill_fails() {
        let _lock = TEST_LOCK.lock().await;
        let _reset = SnapshotFailureGuard;
        let mut root_command = Command::new("/bin/sh");
        root_command
            .args(["-c", "exit 0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        root_command.process_group(0);
        let mut root = root_command.spawn().expect("spawn exited root");
        let tree = TaskProcessTree::new(root.id());
        assert!(root.wait().expect("wait root").success());
        TEST_SNAPSHOT_FAILURES.store(100, std::sync::atomic::Ordering::Release);
        assert!(
            tree.cleanup_after_exit().await.is_ok(),
            "normal exit must not fail when the process table cannot be read"
        );

        let mut live_command = Command::new("/bin/sleep");
        live_command
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        live_command.process_group(0);
        let live = live_command.spawn().expect("spawn live root");
        let live_tree = TaskProcessTree::new(live.id());
        TEST_SNAPSHOT_FAILURES.store(100, std::sync::atomic::Ordering::Release);
        let error = live_tree
            .kill()
            .await
            .expect_err("strict cancel/timeout kill must fail closed");
        assert!(error.kind() == io::ErrorKind::Other || error.kind() == io::ErrorKind::TimedOut);
        let _cleanup = ChildGuard(Some(live));
    }

    #[tokio::test]
    async fn new_captures_root_without_a_full_process_table_snapshot() {
        let _lock = TEST_LOCK.lock().await;
        let _reset = SnapshotFailureGuard;
        let mut command = Command::new("/bin/sleep");
        command
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command.process_group(0);
        let live = command.spawn().expect("spawn root");
        TEST_SNAPSHOT_FAILURES.store(1, std::sync::atomic::Ordering::Release);
        let tree = TaskProcessTree::new(live.id());
        {
            let tracked = tree.tracked.lock().expect("tracked");
            assert!(tracked.root.is_some(), "root identity must be captured");
        }
        let _cleanup = ChildGuard(Some(live));
    }

    #[test]
    fn parses_macos_ps_lines_with_and_without_state() {
        let normal = parse_ps_line("72642 71968 72642 501 Thu Jan  1 09:55:23 2027 Ss", 501)
            .expect("normal line")
            .expect("process");
        assert_eq!(normal.pid, 72642);
        assert_eq!(normal.ppid, 71968);
        assert_eq!(normal.pgid, 72642);
        assert_eq!(normal.uid, 501);
        assert_eq!(normal.start, "Thu Jan 1 09:55:23 2027");
        assert_eq!(normal.state, "Ss");

        // macOS `ps` can print an empty state (a space from mach_state_table),
        // leaving the line as pid, ppid, pgid, uid and the five `lstart` words.
        let empty_state = parse_ps_line("72653 72642 72653 501 Thu Jan  1 09:55:23 2027", 501)
            .expect("empty-state line")
            .expect("process");
        assert_eq!(empty_state.pid, 72653);
        assert_eq!(empty_state.start, "Thu Jan 1 09:55:23 2027");
        assert_eq!(empty_state.state, "");
        assert!(parse_ps_line("72653 72642", 501).is_err());

        // macOS `ps` prints negative uids for legacy users; this is the line
        // that broke every snapshot with "bad number in /bin/ps" on the real
        // Mac (`nobody` is -2).
        let distnoted = parse_ps_line(
            "359 1 359 -2 Thu Jan  1 09:55:23 2027 Ss /usr/sbin/distnoted",
            501,
        )
        .expect("negative uid line")
        .expect("process");
        assert_eq!(distnoted.pid, 359);
        assert_eq!(distnoted.ppid, 1);
        assert_eq!(distnoted.pgid, 359);
        assert_eq!(distnoted.uid, -2);
        assert_eq!(distnoted.start, "Thu Jan 1 09:55:23 2027");

        // Large signed/unsigned-style uids parse too, and mixed lists accept
        // the foreign lines that used to fail the whole table.
        let large = parse_ps_line("360 1 360 4294967294 Thu Jan  1 09:55:23 2027 S", 501)
            .expect("large uid line")
            .expect("process");
        assert_eq!(large.uid, 4_294_967_294);
        let table = "  359     1   359     -2 Thu Jan  1 09:55:23 2027 Ss\n\
                     72642 71968 72642 501 Thu Jan  1 09:55:23 2027 Ss\n\
                     999999999999 1 359 -2 Thu Jan  1 09:55:23 2027 S\n\
                     361 1 361 -2";
        let parsed = table
            .lines()
            .filter(|line| {
                line.split_whitespace()
                    .next()
                    .is_some_and(|first| first.bytes().all(|byte| byte.is_ascii_digit()))
            })
            .filter_map(|line| parse_ps_line(line, 501).expect("foreign malformed lines skip"))
            .collect::<Vec<_>>();
        assert_eq!(
            parsed.iter().map(|p| (p.pid, p.uid)).collect::<Vec<_>>(),
            vec![(359, -2), (72642, 501)]
        );

        // Malformed lines for our uid (or unreadable uid) still fail closed.
        assert!(parse_ps_line("999999999999 1 359 501 Thu Jan  1 09:55:23 2027 S", 501).is_err());
        assert!(
            parse_ps_line(
                "72653 72642 72653 not-a-uid Thu Jan  1 09:55:23 2027 S",
                501
            )
            .is_err()
        );
        assert!(
            parse_ps_line("72653 72642 72653 501", 501).is_err(),
            "short our-uid line must fail closed"
        );
    }

    #[test]
    fn refresh_never_tracks_another_uid() {
        let caller_user = rustix::process::geteuid().as_raw();
        let uid = i64::from(caller_user);
        let tree = TaskProcessTree {
            root_pid: 500,
            caller_id: u32::MAX,
            caller_user,
            tracked: Mutex::new(Tracked::default()),
            finished: AtomicBool::new(false),
        };
        let all = vec![
            ProcInfo {
                pid: 500,
                ppid: 1,
                pgid: 500,
                uid,
                start: "Thu Jan 1 09:55:23 2027".to_owned(),
                state: "S".to_owned(),
            },
            ProcInfo {
                pid: 501,
                ppid: 500,
                pgid: 501,
                uid: -2,
                start: "Thu Jan 1 09:55:23 2027".to_owned(),
                state: "S".to_owned(),
            },
            ProcInfo {
                pid: 502,
                ppid: 500,
                pgid: 502,
                uid: uid + 1,
                start: "Thu Jan 1 09:55:23 2027".to_owned(),
                state: "S".to_owned(),
            },
            ProcInfo {
                pid: 503,
                ppid: 500,
                pgid: 503,
                uid,
                start: "Thu Jan 1 09:55:23 2027".to_owned(),
                state: "S".to_owned(),
            },
        ];
        let active = tree.refresh(&all);
        assert_eq!(
            active.iter().map(|p| p.pid).collect::<Vec<_>>(),
            vec![500, 503]
        );
        let tracked = tree.tracked.lock().expect("tracked");
        assert!(!tracked.known.contains_key(&501));
        assert!(!tracked.known.contains_key(&502));
    }

    #[tokio::test]
    async fn tracked_own_group_child_is_killed_after_parent_exits() {
        if let Some(pid_path) = std::env::var_os("BATONLY_PROCESS_TREE_UNIT_CHILD") {
            rustix::process::setsid().expect("child setsid");
            std::fs::write(pid_path, std::process::id().to_string()).expect("write child pid");
            loop {
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        let _lock = TEST_LOCK.lock().await;
        let _reset = SnapshotFailureGuard;
        let dir = tempfile::tempdir().expect("tempdir");
        let child_path = dir.path().join("child.pid");
        let go_path = dir.path().join("go");
        let exe = std::env::current_exe().expect("current exe");
        let script = format!(
            "BATONLY_PROCESS_TREE_UNIT_CHILD={child} {exe} process_tree::tests::tracked_own_group_child_is_killed_after_parent_exits --exact --nocapture >/dev/null 2>&1 &\n\
             while [ ! -s {child} ]; do /bin/sleep 0.02; done\n\
             while [ ! -f {go} ]; do /bin/sleep 0.02; done\n\
             exit 0",
            child = sh_quote(child_path.to_str().unwrap()),
            go = sh_quote(go_path.to_str().unwrap()),
            exe = sh_quote(exe.to_str().unwrap()),
        );
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command.process_group(0);
        let root = command.spawn().expect("spawn root");
        let mut root_guard = ChildGuard(Some(root));
        let tree = TaskProcessTree::new(root_guard.0.as_ref().expect("root").id());
        let _tree_drop = TreeDropGuard(&tree);
        wait_for_file(&child_path);
        let child_pid: u32 = std::fs::read_to_string(&child_path)
            .expect("pid file")
            .trim()
            .parse()
            .expect("pid");
        assert!(process_alive(child_pid));
        tree.track().expect("track descendants before parent exit");
        std::fs::write(&go_path, b"go").expect("let root exit");
        assert!(
            root_guard
                .0
                .as_mut()
                .expect("root")
                .wait()
                .expect("wait root")
                .success()
        );
        // Re-parented to pid 1 with its own process group now; the tracked
        // identity must still take it down.
        assert!(process_alive(child_pid));
        tree.kill().await.expect("kill tracked tree");
        wait_gone(child_pid);
    }
}
