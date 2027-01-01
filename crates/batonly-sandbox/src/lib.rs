//! A's Mode 3 sandboxes (#20; docs/protocol/mode3.md § 4).
//!
//! B's agent runs its tools in a microVM on A's machine. This crate is the
//! interface A's app uses to create, use and destroy those sandboxes
//! ([`SandboxProvider`]) and its first backend, Microsandbox driven through
//! its `msb` command ([`msb::MsbProvider`]).
//!
//! What it covers: validated specs ([`spec`]), create with the
//! deny-by-default egress profile, a host-enforced lifetime and the
//! `batonly` guest user with `/home/batonly/work/{in,out}`, exec, copy-in,
//! pause and resume (keeping a sandbox), stopping guest processes before
//! copy-out, stop, destroy, status, and listing A's own sandboxes for the
//! orphan sweep, and the image pull policy ([`pull`]): `create` never
//! contacts a registry, and [`SandboxProvider::pull`], called once A
//! approved the image, connects to public addresses only and stops past the
//! card's size. Sandbox egress goes through A's own proxy ([`egress`]),
//! which admits public addresses outside A's networks only, and only
//! tested msb versions are run. Later #20 work adds the Windows profile;
//! #22 adds the tunnel end.

pub mod boxed;
pub mod egress;
pub mod msb;
#[cfg(unix)]
pub mod process_tree;
pub mod pull;
pub mod spec;
pub mod ssh;

use std::time::Duration;

use async_trait::async_trait;

#[cfg(any(test, target_os = "macos"))]
pub use boxed::profile::{
    MacBoxLauncher, PreparedMacBox, ProfileAgent, ProfileRequest, SYSTEM_SANDBOX_EXEC,
    render_profile,
};
pub use boxed::{
    AgentSpec, BoxError, BoxId, BoxLauncher, BoxLimits, BoxRequest, CLAUDE_ALLOWED_HOSTS,
    CODEX_ALLOWED_HOSTS, CommandSpec, GatePort, NetworkGate, NoRealBoxGate, NoRealBoxLauncher,
    NoRealBoxSignIn, NoRealBoxSkills, PROBE_SHELL_PROGRAM, PreparedBox, SignIn, SignInBoxRequest,
    SignInBoxResult, SignInContext, SignInState, Skill, Skills, TaskControl, TaskFile, TaskRecord,
    TaskResult, TaskRunRequest, TaskRunner, TaskStop,
};
pub use pull::PullLimit;
pub use spec::{EgressEntry, ImageRef, Resources, SandboxName, SandboxSpec};

/// The label every sandbox this crate creates carries, so the orphan sweep
/// (spec § 4.4) only ever touches A's own sandboxes.
pub const OWNER_LABEL: &str = "batonly.owner=a-app";

/// What can go wrong.
#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    /// A value was refused before reaching the backend.
    #[error("invalid sandbox request: {0}")]
    Invalid(&'static str),
    /// The backend isn't installed or can't run here.
    #[error("sandbox backend unavailable: {0}")]
    Unavailable(String),
    /// The backend ran and failed. `detail` is its trimmed error output.
    #[error("sandbox backend failed ({op}): {detail}")]
    Backend {
        /// The operation, e.g. `create`.
        op: &'static str,
        /// What the backend said, at most 2 KiB.
        detail: String,
    },
    /// The backend didn't finish in time and was killed.
    #[error("sandbox backend timed out ({op})")]
    Timeout {
        /// The operation.
        op: &'static str,
    },
    /// The backend's answer couldn't be understood.
    #[error("unexpected sandbox backend output ({op}): {detail}")]
    Protocol {
        /// The operation.
        op: &'static str,
        /// Why.
        detail: String,
    },
    /// A's policy stopped the request: an image pull that would connect to a
    /// non-public address or went past its size limit (spec § 4.2).
    #[error("refused by A's policy: {0}")]
    Policy(String),
    /// Another pull or create on the same backend home held it too long.
    #[error("sandbox backend busy: {0}")]
    Busy(String),
    /// An operation over several sandboxes left some of them alone (or
    /// couldn't inspect them): nothing else was removed, so it can be tried
    /// again. Counts only, no backend text.
    #[error("{op} incomplete: {left} sandbox(es) left")]
    Incomplete {
        /// The operation.
        op: &'static str,
        /// How many sandboxes were not handled.
        left: usize,
    },
    /// A local I/O error (temporary files, the backend's home directory).
    #[error("sandbox I/O: {0}")]
    Io(#[from] std::io::Error),
}

/// A sandbox's state as the backend reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SandboxState {
    /// Booted and running.
    Running,
    /// Frozen by the hypervisor (spec § 4.4, § 8).
    Paused,
    /// Not running: stopped, ended by its lifetime, or crashed.
    Stopped,
    /// Anything else the backend reports (starting, draining, …).
    Other,
}

/// A sandbox's state with the identity of its current boot (spec § 4.1:
/// a connection through the host-side SSH server boots a stopped sandbox,
/// which A must be able to notice).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunState {
    /// The state.
    pub state: SandboxState,
    /// An opaque value that changes whenever the sandbox stops or starts
    /// and stays the same while it runs; `None` if the backend has none.
    pub boot: Option<String>,
}

/// A command to run in a sandbox.
#[derive(Clone, Debug)]
pub struct ExecRequest {
    /// Program and arguments; passed as separate arguments, never through a
    /// host shell.
    pub argv: Vec<String>,
    /// Guest user to run as; `None` is the image's default.
    pub user: Option<String>,
    /// Kill the command after this long.
    pub timeout: Duration,
}

/// A finished command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecOutput {
    /// The command's exit code. msb reports a guest command killed by a
    /// signal as 255; `None` only if the msb client itself was killed.
    pub code: Option<i32>,
    /// Standard output, cut at [`ExecOutput::MAX_BYTES`].
    pub stdout: Vec<u8>,
    /// Standard error, cut at [`ExecOutput::MAX_BYTES`].
    pub stderr: Vec<u8>,
}

impl ExecOutput {
    /// The most of each stream kept; the rest is read and dropped, so a
    /// noisy guest can't grow A's memory.
    pub const MAX_BYTES: usize = 1 << 20;
}

/// The most output files listed per task (spec § 8).
pub const MAX_OUTPUTS: usize = 256;

/// The guest's output listing, after A's checks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    /// Checked paths relative to `out/`, sorted, at most [`MAX_OUTPUTS`].
    pub paths: Vec<String>,
    /// Entries left out: not UTF-8, failing [`valid_output_path`], outside
    /// `out/`, cut off by the listing cap, or past [`MAX_OUTPUTS`]. Reported
    /// to A's user with the results (spec § 8).
    pub dropped: usize,
}

/// How reading one output file ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadOutcome {
    /// Bytes written to the sink.
    pub written: u64,
    /// The whole file was read: the read exited 0 and stayed within `cap`.
    /// Anything else is a failed file (spec § 8); discard what was written.
    pub complete: bool,
}

/// Checks a path relative to `out/` from the guest's listing (spec § 8).
#[must_use]
pub fn valid_output_path(rel: &str) -> bool {
    !rel.is_empty()
        && rel.len() <= 255
        && !rel.contains(['\n', '\0'])
        && !rel.starts_with('/')
        && rel
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != "..")
}

/// What a successful pull did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PullReport {
    /// Bytes registries sent (0 when the image was already cached).
    pub downloaded: u64,
    /// How much the backend's image cache grew, where it can be measured.
    pub cache_growth: u64,
}

/// One way to run sandboxes on A's machine (spec § 4.1).
#[async_trait]
pub trait SandboxProvider: Send + Sync {
    /// Fetches `image` (by digest) so [`SandboxProvider::create`] can use
    /// it, under A's pull policy (spec § 4.2, [`pull`]): every connection
    /// goes to a public address, and the pull stops past `limit`. Call it
    /// only once A approved the image: nothing else contacts a registry. An
    /// image already cached returns at once. Pulls and creates on one
    /// backend home run one at a time (the size check watches the whole
    /// image cache); one that waits too long fails with
    /// [`SandboxError::Busy`]. A pull whose future is dropped still cleans
    /// up in the background.
    async fn pull(&self, image: &ImageRef, limit: PullLimit) -> Result<PullReport, SandboxError>;

    /// Creates and boots a sandbox from an image already fetched with
    /// [`SandboxProvider::pull`]; it never pulls, and fails if the image
    /// isn't there.
    async fn create(&self, spec: &SandboxSpec) -> Result<(), SandboxError>;

    /// Runs a command and waits for it.
    async fn exec(&self, name: &SandboxName, req: &ExecRequest)
    -> Result<ExecOutput, SandboxError>;

    /// Writes `bytes` to an absolute guest path (input files, spec § 4.4).
    async fn write_file(
        &self,
        name: &SandboxName,
        guest_path: &str,
        bytes: &[u8],
    ) -> Result<(), SandboxError>;

    /// Freezes the VM with the hypervisor: no guest process runs until
    /// [`SandboxProvider::resume`].
    async fn pause(&self, name: &SandboxName) -> Result<(), SandboxError>;

    /// Unfreezes a paused VM.
    async fn resume(&self, name: &SandboxName) -> Result<(), SandboxError>;

    /// Stops the VM, keeping its disk.
    async fn stop(&self, name: &SandboxName) -> Result<(), SandboxError>;

    /// Stops the VM if needed and deletes it with its disk. Destroying a
    /// sandbox that doesn't exist succeeds.
    async fn destroy(&self, name: &SandboxName) -> Result<(), SandboxError>;

    /// Checks, just before a connection to the sandbox's SSH server is
    /// served, what the backend's safety rests on: for Microsandbox, that
    /// msb is still a tested version and the sandbox's egress goes through
    /// A's proxy. The default checks nothing.
    ///
    /// # Errors
    ///
    /// Why the connection must not be served.
    async fn ready(&self, name: &SandboxName) -> Result<(), SandboxError> {
        let _ = name;
        Ok(())
    }

    /// The sandbox's state, or `None` if it doesn't exist.
    async fn state(&self, name: &SandboxName) -> Result<Option<SandboxState>, SandboxError>;

    /// The sandbox's state and boot identity, or `None` if it doesn't exist.
    /// The default has no boot identity.
    async fn run_state(&self, name: &SandboxName) -> Result<Option<RunState>, SandboxError> {
        Ok(self
            .state(name)
            .await?
            .map(|state| RunState { state, boot: None }))
    }

    /// Ends every process in the guest except the backend's own init and
    /// agent, before outputs are copied (spec § 8). For a consistent copy,
    /// not for A's safety: the guest is B's.
    async fn stop_guest_processes(&self, name: &SandboxName) -> Result<(), SandboxError>;

    /// Lists the regular files under `/home/batonly/work/out/`, as paths
    /// relative to it (spec § 8). The guest's answer is untrusted: at most
    /// [`MAX_OUTPUTS`] entries are kept, names longer than 255 bytes, with a
    /// newline, or with empty, `.` or `..` components are dropped. Call
    /// [`SandboxProvider::stop_guest_processes`] first.
    async fn list_outputs(&self, name: &SandboxName) -> Result<Listing, SandboxError>;

    /// Streams one output file (a path from [`SandboxProvider::list_outputs`])
    /// into `sink`, at most `cap` bytes, killing the read past `cap`. Unless
    /// it returns `Ok` with `complete`, discard whatever reached `sink`
    /// (also on `Err`: a timeout can come after part of the file).
    async fn read_output(
        &self,
        name: &SandboxName,
        rel: &str,
        sink: &mut (dyn tokio::io::AsyncWrite + Unpin + Send),
        cap: u64,
        timeout: Duration,
    ) -> Result<ReadOutcome, SandboxError>;

    /// Every sandbox this crate created on this backend (by name prefix and
    /// [`OWNER_LABEL`]), for the orphan sweep.
    async fn list_own(&self) -> Result<Vec<SandboxName>, SandboxError>;
}
