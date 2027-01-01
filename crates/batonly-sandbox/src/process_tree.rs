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
const KILL_WAIT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(5);

/// One process as seen in an OS process-table snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProcInfo {
    pid: u32,
    ppid: u32,
    pgid: u32,
    uid: u32,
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
        if let Ok(all) = snapshot() {
            let mut tracked = tree.tracked.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(root) = all.iter().find(|proc_info| proc_info.pid == root_pid) {
                let identity = root.identity();
                tracked.root = Some(identity.clone());
                tracked.known.insert(root_pid, identity);
            }
        }
        tree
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

    /// Freezes the complete current descendant tree so no member can fork or
    /// exit while the tree is stopped, and returns the stopped members.
    fn freeze(&self) -> io::Result<Vec<ProcInfo>> {
        let deadline = Instant::now() + FREEZE_WAIT;
        let mut previous: HashSet<Identity> = HashSet::new();
        loop {
            let all = snapshot()?;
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

    fn refresh(&self, all: &[ProcInfo]) -> Vec<ProcInfo> {
        let mut tracked = self.tracked.lock().unwrap_or_else(PoisonError::into_inner);
        if tracked.root.is_none()
            && let Some(root) = all.iter().find(|proc_info| proc_info.pid == self.root_pid)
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
                .filter(|proc_info| proc_info.pgid == self.root_pid)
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
                if current.uid != self.caller_user {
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
        if current.uid != self.caller_user {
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
        if current.uid != self.caller_user {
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

#[cfg(target_os = "linux")]
fn snapshot() -> io::Result<Vec<ProcInfo>> {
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
        uid,
        start: fields[19].to_owned(),
        state: fields[0].to_owned(),
    }))
}

#[cfg(not(target_os = "linux"))]
fn snapshot() -> io::Result<Vec<ProcInfo>> {
    let output = Command::new("/bin/ps")
        .args(["-ww", "-A", "-o", "pid=,ppid=,pgid=,uid=,stat=,lstart="])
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
    let mut out = Vec::new();
    for line in text.lines() {
        if let Some(info) = parse_ps_line(line)? {
            out.push(info);
        }
    }
    Ok(out)
}

#[cfg(not(target_os = "linux"))]
fn snapshot_pid(pid: u32) -> io::Result<Option<ProcInfo>> {
    let output = Command::new("/bin/ps")
        .args([
            "-ww",
            "-p",
            &pid.to_string(),
            "-o",
            "pid=,ppid=,pgid=,uid=,stat=,lstart=",
        ])
        .env_clear()
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    if !output.status.success() {
        if output.stdout.is_empty() {
            return Ok(None);
        }
        return Err(io::Error::other(format!(
            "/bin/ps failed for pid {pid}: {}",
            output.status
        )));
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "/bin/ps output is not UTF-8"))?;
    parse_ps_line(text.trim())
}

#[cfg(not(target_os = "linux"))]
fn parse_ps_line(line: &str) -> io::Result<Option<ProcInfo>> {
    if line.trim().is_empty() {
        return Ok(None);
    }
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.len() < 10 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("malformed /bin/ps line: {line}"),
        ));
    }
    let parse_field = |value: &str| -> io::Result<u32> {
        value
            .parse::<u32>()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad number in /bin/ps"))
    };
    Ok(Some(ProcInfo {
        pid: parse_field(fields[0])?,
        ppid: parse_field(fields[1])?,
        pgid: parse_field(fields[2])?,
        uid: parse_field(fields[3])?,
        state: fields[4].to_owned(),
        start: fields[5..].join(" "),
    }))
}
