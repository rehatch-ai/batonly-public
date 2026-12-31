//! Who else can change a program the connector runs (#1342).
//!
//! Running a program runs everything it loads, as this user, with the
//! network and this user's files: the cleared environment the version
//! check and the gateway get removes the person's variables (so no setting
//! or key of theirs is read), and that is all it does. What makes running
//! a program acceptable is this check, BEFORE the program runs: everything
//! it loads that can be found by reading can be changed only by this user,
//! root or an administrator, who can already change Batonly itself.
//!
//! [`check_program`] finds, by reading only (nothing is run):
//! - the program as given, every link on the way to its real file, and
//!   the folders those links sit in ([`resolve_traced`]; a loop of links
//!   ends after [`MAX_LINK_HOPS`]);
//! - for a Python launcher ([`Kind::PythonLauncher`]): its `#!`
//!   interpreter (an absolute path, `#!/usr/bin/env <name>` looked up on
//!   the system `PATH` the program is run with, or pip's `/bin/sh`
//!   trampoline, read as text); the virtual environment (the folder above
//!   the launcher's when it holds `pyvenv.cfg`), its `home =` interpreter
//!   folder; and the install folders the plain-path lines of the
//!   environment's `.pth` files name (an editable install's source
//!   folder). `import` lines of a `.pth` file are code and never followed.
//! - for Claude Code ([`Kind::ClaudeCode`]): a native binary, or a
//!   `#!/usr/bin/env node` script with Node.js resolved beside it or in
//!   the system folders, its `@anthropic-ai/claude-code` package folder
//!   (walked, and refused when too large for the walk limit). A script
//!   that is neither is "can't tell". Nothing is run: the version read is
//!   a later step and only after this check allows the program.
//! - for Codex ([`Kind::Codex`]): the same, with `@openai/codex` for an
//!   npm Node script. A shell-installer native binary under `~/.codex` is
//!   accepted only in its `bin` or `packages/standalone` program folders;
//!   only that program path and its parent folders are checked and hashed,
//!   never the rest of `~/.codex` (settings, history, sign-in files).
//!
//! [`AgentTrust`] (also named [`ClaudeTrust`]/[`CodexTrust`]) keeps a
//! SHA-256 hash of the program (and of its Node.js, for a node script).
//! [`AgentTrust::before_card`] compares it again before each use: different
//! bytes mean the program is checked again before it serves. This shows who
//! can change the program and that it changed, not what it is.
//!
//! Then it checks, on Unix, every file and folder up each real path
//! ([`unix`]), and walks every entry under the virtual environment and the
//! install folders ([`MAX_WALK_ENTRIES`], [`MAX_WALK_TIME`]), following
//! links with the same check. On Windows the file, its folder, the
//! environment and install folders get the full rule, and every folder
//! above them the narrow "can someone else replace the next entry" rule
//! ([`windows`]); there is no walk (children inherit the folder's list,
//! and widening one needs the owner's or an administrator's right).
//!
//! The base interpreter's folder (`pyvenv.cfg`'s `home`) and the folders
//! above it are checked, not walked: the counted set is the environment
//! and the install folders only.
//!
//! What a finding means for a setup that already runs, and for a program
//! that is newly found or chosen, is [`Problem::severity`] and
//! [`GREY_REFUSED`].

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

/// Whether the grey findings ([`Severity::Grey`]: a group with other
/// members, or "cannot tell") refuse a setup that already runs. `false`
/// for one announced release: such a setup is warned, in `connector
/// doctor` and on the app's screen. A newly found or chosen program is
/// refused for them already. `scripts/release/trust_grey.py` (the
/// "Hermes trust warnings end on time" step of `release.yml`) fails every
/// release at or after [`GREY_REFUSED_FROM`] while this is `false`.
pub const GREY_REFUSED: bool = false;

/// The first release that must refuse the grey findings for a setup that
/// already runs ([`GREY_REFUSED`]), as `X.Y.Z`. The beta notes announce it.
pub const GREY_REFUSED_FROM: &str = "0.10.0";

/// The sentence every warning of a grey finding on a setup that runs
/// carries (`connector doctor`, the start's stderr), so that it never reads
/// as the opposite of what the app's lists say (#1391): the same finding
/// on a program found or chosen now is refused at once, and only this setup,
/// which already runs, is let through until [`GREY_REFUSED_FROM`].
pub const GREY_NEW_IS_REFUSED: &str = "This setup runs now only because it was set up before; the same program found or chosen now is refused at once, as the app's lists show";

/// The most links followed while one path is resolved: a loop ends there.
pub const MAX_LINK_HOPS: u32 = 40;

/// The most entries the walk reads under the virtual environment and the
/// install folders together; past it the check is unfinished
/// ([`Problem::Unfinished`]).
pub const MAX_WALK_ENTRIES: usize = 100_000;

/// The longest the walk may take for a newly found or chosen program;
/// past it the check is unfinished and the program refused: a bound never
/// accepts, so a longer one makes nothing weaker. 15 s, not 3 s (#1342):
/// on a Mac whose folders all carry inherited access lists, a Hermes
/// environment of about 20,000 entries takes about 3.1 s on a quiet
/// computer, so 3 s refused every such find. The search spends at most its
/// budget for all programs together, and the screen says it is checking.
pub const MAX_WALK_TIME: Duration = Duration::from_secs(15);

/// The longest the walk may take before a gateway start (a setup that
/// already runs): longer, so a slow or busy disk is rarely reached. Passed,
/// the check is unfinished: warned, as the other grey findings, until
/// [`GREY_REFUSED`].
pub const MAX_WALK_TIME_RUNNING: Duration = Duration::from_secs(30);

/// What a program is, for where its code comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A Python console script (Hermes): its interpreter, its virtual
    /// environment and the folders its `.pth` files name.
    PythonLauncher,
    /// Claude Code: a native binary, or a Node script with its Node.js and
    /// npm package folder.
    ClaudeCode,
    /// Codex: a native binary (including the shell installer's program
    /// path under `~/.codex`), or a Node script with its npm package.
    Codex,
}

/// Who else can change something the program loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Problem {
    /// Anyone using this computer: it, or a folder above it, can be
    /// written by every account (world-writable; on Windows a right given
    /// to Everyone, Authenticated Users, Users and the like).
    Anyone,
    /// It belongs to an account other than this one, root or an
    /// administrator.
    OtherAccount,
    /// A group with members besides this user (Unix), or another single
    /// account or group (Windows), can change it.
    Group,
    /// Who can change it could not be read: an unreadable entry or access
    /// list, groups from a directory service, a network volume, a link
    /// that can't be followed, code whose place can't be found by reading.
    CannotTell,
    /// The check did not reach its end within its bounds
    /// ([`MAX_WALK_ENTRIES`], the time): what was not checked could hold
    /// anything. Grey (Sam's rule for a running setup, plan 2.1 section 6):
    /// a new find is refused; a running setup is warned at every start
    /// until [`GREY_REFUSED`]; a hard finding made before the check stopped
    /// still refuses. The limit, stated: another account (or a slow network
    /// home) that can slow the disk until the walk stops before a gateway
    /// start keeps a file it could change, deeper than the stop, from being
    /// reached; until [`GREY_REFUSED`] that gives a warning, not a refusal.
    /// Tracked in #1359, which ends with the release [`GREY_REFUSED_FROM`].
    Unfinished,
    /// The program is not there (missing, or a link whose target is gone).
    Missing,
    /// An install folder has more entries than the walk limit
    /// ([`MAX_WALK_ENTRIES`]): what was not checked could hold anything, so
    /// a new program is refused and says why.
    TooLarge,
}

/// How a [`Problem`] is treated for a setup that already runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Warned for one announced release, then refused ([`GREY_REFUSED`]).
    Grey,
    /// Refused at once.
    Hard,
}

impl Problem {
    /// [`Severity::Hard`] for [`Problem::Anyone`] and
    /// [`Problem::OtherAccount`]; the others are grey.
    #[must_use]
    pub fn severity(self) -> Severity {
        match self {
            Self::Anyone | Self::OtherAccount | Self::Missing => Severity::Hard,
            Self::Group | Self::CannotTell | Self::Unfinished | Self::TooLarge => Severity::Grey,
        }
    }

    /// The code that names it in logs, the doctor and the setup screen.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::Anyone => "program_anyone_can_change",
            Self::OtherAccount => "program_other_account",
            Self::Group => "program_group_can_change",
            Self::CannotTell => "program_cannot_tell",
            Self::Unfinished => "program_check_unfinished",
            Self::Missing => "program_missing",
            Self::TooLarge => "program_tree_too_large",
        }
    }

    /// What it means, in words without a path (for logs).
    #[must_use]
    pub fn words(self) -> &'static str {
        match self {
            Self::Anyone => "anyone using this computer can change it",
            Self::OtherAccount => "it belongs to another account on this computer",
            Self::Group => "another account or a group with other members can change it",
            Self::CannotTell => "who else can change it can't be told",
            Self::Unfinished => "it could not be checked to the end in time",
            Self::Missing => "the program is not there",
            Self::TooLarge => "its install folder has too many entries to check",
        }
    }
}

/// Which part of the install a finding is about (said in logs instead of
/// its path).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// The program itself, or a folder above it.
    Program,
    /// A link on the way to a checked path, or the folder it sits in.
    Link,
    /// The interpreter the program starts.
    Interpreter,
    /// The Node.js a Node script starts on.
    Node,
    /// The virtual environment, or an entry inside it.
    Environment,
    /// The base interpreter's folder (`pyvenv.cfg`'s `home`).
    BaseInterpreter,
    /// An install folder (a `.pth` file's, or the one the program named),
    /// or an entry inside it.
    InstallFolder,
}

impl Role {
    fn words(self) -> &'static str {
        match self {
            Self::Program => "the program or a folder above it",
            Self::Link => "a link on the way to it",
            Self::Interpreter => "its interpreter",
            Self::Node => "its Node.js",
            Self::Environment => "its Python environment",
            Self::BaseInterpreter => "the Python it is built on",
            Self::InstallFolder => "its install folder",
        }
    }
}

/// One thing found.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Finding {
    /// What is wrong.
    pub problem: Problem,
    /// Where, as a part of the install.
    pub role: Role,
    /// The path. [`Finding`]'s `Display` leaves it out (words for
    /// messages that travel); a refusal writes it to the person's own
    /// local log and the doctor ([`Report::refusal_lines`], #1383): their
    /// own folder on their own computer.
    pub path: PathBuf,
}

impl std::fmt::Display for Finding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: {} ({})",
            self.problem.code(),
            self.problem.words(),
            self.role.words()
        )
    }
}

/// What [`check_program`] found.
#[derive(Debug, Clone, Default)]
pub struct Report {
    /// Everything found, worst first.
    pub findings: Vec<Finding>,
    /// The checked folders the program may load code from: the virtual
    /// environment and the install folders (real paths). An install folder
    /// the program names later is accepted inside these without a second
    /// check ([`check_named_install_dir`]).
    pub checked_roots: Vec<PathBuf>,
    /// The findings added, to keep each once in time that does not grow
    /// with their number (a walk may find one per entry).
    seen: HashSet<Finding>,
    /// How many entries the walk read (Unix; Windows does not walk), for
    /// a report of how long a real install takes.
    pub entries_walked: usize,
    /// How many access lists were read (Windows: one `icacls /save` each)
    /// and owners asked, each path once.
    pub lists_read: usize,
}

impl Report {
    /// One line per finding, worst first: its code, which part of the
    /// install it is about, and the path (#1383: a refusal that names no
    /// path can't be told apart from another). For the local log and the
    /// doctor, never for a message that leaves this computer.
    #[must_use]
    pub fn refusal_lines(&self) -> Vec<String> {
        self.findings
            .iter()
            .map(|f| format!("{f}: {}", f.path.display()))
            .collect()
    }

    /// The worst finding.
    #[must_use]
    pub fn worst(&self) -> Option<&Finding> {
        self.findings.first()
    }

    /// Whether a setup that already runs may go on: no hard finding, and
    /// no grey one once [`GREY_REFUSED`].
    #[must_use]
    pub fn allows_running(&self) -> bool {
        self.allows_running_when(GREY_REFUSED)
    }

    /// [`Self::allows_running`] with [`GREY_REFUSED`] given (tests show
    /// both values).
    #[must_use]
    pub fn allows_running_when(&self, grey_refused: bool) -> bool {
        self.worst()
            .is_none_or(|f| f.problem.severity() == Severity::Grey && !grey_refused)
    }

    /// Whether a newly found or chosen program may run: nothing found.
    #[must_use]
    pub fn allows_new(&self) -> bool {
        self.findings.is_empty()
    }

    fn add(&mut self, problem: Problem, role: Role, path: &Path) {
        let f = Finding {
            problem,
            role,
            path: path.to_path_buf(),
        };
        if self.seen.insert(f.clone()) {
            self.findings.push(f);
        }
    }

    fn sort(&mut self) {
        // Hard before grey; within each, the order found.
        self.findings
            .sort_by_key(|f| std::cmp::Reverse(f.problem.severity()));
    }
}

/// What a host could read, and whether that is all of it: what was read
/// before a run failed still counts (a refusal found in an earlier batch
/// is never dropped), and the failure adds its own finding.
pub(crate) type Partial<T> = (Vec<T>, bool);

/// The places that decide how entries are judged (a seam for tests).
/// Some answers are asked on one platform only (groups, administrators and
/// access lists on Unix; owners and DACLs on Windows).
#[allow(dead_code)]
pub(crate) trait Host {
    /// Whether every member of Unix group `gid` is this user: `Some(true)`
    /// when no one else is in it, `Some(false)` when someone is, `None`
    /// when that can't be told. Only asked on Linux and the BSDs.
    fn group_only_me(&self, gid: u32) -> Option<bool>;
    /// Whether `path` is on a volume whose owners and rights can't be
    /// trusted (a network or FUSE volume): `None` when that can't be read.
    fn on_network_volume(&self, path: &Path) -> Option<bool>;
    /// Windows: the owner of `path` as a SID string.
    fn owner_sid(&self, path: &Path) -> Result<String, String>;
    /// Windows: the DACL of `path` as `icacls /save` writes it.
    fn dacl(&self, path: &Path) -> Result<String, String>;
    /// Windows: this account's SID.
    fn my_sid(&self) -> Result<String, String>;
    /// The folders a bare `#!/usr/bin/env` name is looked up in.
    fn system_path(&self) -> Vec<PathBuf>;
    /// The folders a Claude Code `env node` script's Node.js is looked up
    /// in, after the program's own folder: by default the system folders.
    fn node_dirs(&self) -> Vec<PathBuf> {
        self.system_path()
    }
    /// Unix: whether account `uid` is an administrator (macOS: a member of
    /// `admin`, who can become root); `false` elsewhere or when unknown.
    fn is_admin(&self, uid: u32) -> bool;
    /// Unix: the owner uid to judge `path` with; the file's own uid unless
    /// a test stand-in says otherwise.
    fn owner_uid(&self, _path: &Path, actual: u32) -> u32 {
        actual
    }
    /// macOS: which of `paths` (each entry itself, links not followed)
    /// carry an access list: what the runs that worked said, and whether
    /// all of them did (a tool that failed, for example on a list it may
    /// not read, was cut short or passed `deadline`, did not).
    fn acl_listed(&self, paths: &[PathBuf], deadline: Instant) -> Partial<PathBuf>;
    /// macOS: `ls -lde` of each of `paths` (its line and its access list)
    /// that could be read, and whether every one could.
    fn acl_texts(&self, paths: &[PathBuf], deadline: Instant) -> Partial<(PathBuf, String)>;
    /// Whether an access-list entry for `kind` (`user`, `group`) `name` is
    /// as good as this user's own: this user, root (uid 0) or the group
    /// `admin` (gid 80), resolved by id, not trusted by name.
    fn acl_exempt(&self, kind: &str, name: &str) -> bool;
    /// Unix: who besides the owner, its group and all a POSIX access list
    /// (Linux) lets write `path` (`group_only_me` judges a named group):
    /// `None` when it has none or grants no one else write.
    fn acl_writers(
        &self,
        path: &Path,
        group_only_me: &dyn Fn(u32) -> Option<bool>,
    ) -> Option<Problem>;
}

/// The running system.
pub(crate) struct System<'a> {
    /// Where icacls writes its file for a moment (Windows).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub scratch: &'a Path,
}

impl Host for System<'_> {
    fn group_only_me(&self, gid: u32) -> Option<bool> {
        #[cfg(unix)]
        {
            unix::group_only_me(gid, Path::new("/etc"))
        }
        #[cfg(not(unix))]
        {
            let _ = gid;
            None
        }
    }

    fn on_network_volume(&self, path: &Path) -> Option<bool> {
        #[cfg(unix)]
        {
            unix::on_network_volume(path)
        }
        #[cfg(not(unix))]
        {
            // A mapped network drive's real path is `\\?\UNC\...`.
            let real = std::fs::canonicalize(path).ok()?;
            let unc = |s: &str| {
                s.starts_with(r"\\?\UNC\") || (s.starts_with(r"\\") && !s.starts_with(r"\\?\"))
            };
            Some(unc(&path.to_string_lossy()) || unc(&real.to_string_lossy()))
        }
    }

    fn owner_sid(&self, path: &Path) -> Result<String, String> {
        #[cfg(windows)]
        {
            batonly_winpipe::acl::owner_of(path)
                .map(|s| s.to_string())
                .map_err(|e| e.to_string())
        }
        #[cfg(not(windows))]
        {
            let _ = path;
            Err("not Windows".into())
        }
    }

    fn dacl(&self, path: &Path) -> Result<String, String> {
        #[cfg(windows)]
        {
            crate::neutral_path::folder_sddl(path, self.scratch)
        }
        #[cfg(not(windows))]
        {
            let _ = path;
            Err("not Windows".into())
        }
    }

    fn my_sid(&self) -> Result<String, String> {
        #[cfg(windows)]
        {
            batonly_winpipe::current_user()
                .map(|s| s.to_string())
                .map_err(|e| e.to_string())
        }
        #[cfg(not(windows))]
        {
            Err("not Windows".into())
        }
    }

    fn system_path(&self) -> Vec<PathBuf> {
        crate::runtime::hermes::profile::SYSTEM_PATH
            .split(':')
            .map(PathBuf::from)
            .collect()
    }

    fn node_dirs(&self) -> Vec<PathBuf> {
        [
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect()
    }

    fn is_admin(&self, uid: u32) -> bool {
        #[cfg(target_os = "macos")]
        {
            unix::macos_admin(uid)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = uid;
            false
        }
    }

    fn acl_listed(&self, paths: &[PathBuf], deadline: Instant) -> Partial<PathBuf> {
        #[cfg(target_os = "macos")]
        {
            macos_acl::listed(paths, deadline)
        }
        #[cfg(not(target_os = "macos"))]
        {
            // Elsewhere access lists are read per entry (Linux) or are the
            // DACLs themselves (Windows).
            let _ = (paths, deadline);
            (Vec::new(), true)
        }
    }

    fn acl_texts(&self, paths: &[PathBuf], deadline: Instant) -> Partial<(PathBuf, String)> {
        #[cfg(target_os = "macos")]
        {
            macos_acl::texts(paths, deadline)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (paths, deadline);
            (Vec::new(), paths.is_empty())
        }
    }

    fn acl_exempt(&self, kind: &str, name: &str) -> bool {
        #[cfg(unix)]
        {
            use nix::unistd::{Group, Uid, User};
            match kind {
                "user" => User::from_name(name)
                    .ok()
                    .flatten()
                    .is_some_and(|u| u.uid.as_raw() == 0 || u.uid == Uid::effective()),
                "group" => Group::from_name(name)
                    .ok()
                    .flatten()
                    .is_some_and(|g| g.gid.as_raw() == unix::MACOS_ADMIN_GID),
                _ => false,
            }
        }
        #[cfg(not(unix))]
        {
            let _ = (kind, name);
            false
        }
    }

    fn acl_writers(
        &self,
        path: &Path,
        group_only_me: &dyn Fn(u32) -> Option<bool>,
    ) -> Option<Problem> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            unix::linux_acl_writers(path, group_only_me)
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let _ = (path, group_only_me);
            None
        }
    }
}

/// A [`Host`] whose answers are kept for the length of one check: the
/// group lists and `nsswitch.conf` are read once per group, and icacls runs
/// once per path, however many checked paths share a folder.
#[cfg_attr(not(unix), allow(dead_code))]
struct Cached<'h> {
    inner: &'h dyn Host,
    groups: std::cell::RefCell<std::collections::HashMap<u32, Option<bool>>>,
    admins: std::cell::RefCell<std::collections::HashMap<u32, bool>>,
    owners: std::cell::RefCell<std::collections::HashMap<PathBuf, Result<String, String>>>,
    dacls: std::cell::RefCell<std::collections::HashMap<PathBuf, Result<String, String>>>,
}

impl<'h> Cached<'h> {
    /// How many paths' access lists (Windows) were read: each once.
    fn lists_read(&self) -> usize {
        self.dacls.borrow().len()
    }

    fn new(inner: &'h dyn Host) -> Self {
        Self {
            inner,
            groups: std::cell::RefCell::default(),
            admins: std::cell::RefCell::default(),
            owners: std::cell::RefCell::default(),
            dacls: std::cell::RefCell::default(),
        }
    }
}

impl Host for Cached<'_> {
    fn group_only_me(&self, gid: u32) -> Option<bool> {
        *self
            .groups
            .borrow_mut()
            .entry(gid)
            .or_insert_with(|| self.inner.group_only_me(gid))
    }
    fn on_network_volume(&self, path: &Path) -> Option<bool> {
        self.inner.on_network_volume(path)
    }
    fn owner_sid(&self, path: &Path) -> Result<String, String> {
        self.owners
            .borrow_mut()
            .entry(path.to_path_buf())
            .or_insert_with(|| self.inner.owner_sid(path))
            .clone()
    }
    fn dacl(&self, path: &Path) -> Result<String, String> {
        self.dacls
            .borrow_mut()
            .entry(path.to_path_buf())
            .or_insert_with(|| self.inner.dacl(path))
            .clone()
    }
    fn my_sid(&self) -> Result<String, String> {
        self.inner.my_sid()
    }
    fn system_path(&self) -> Vec<PathBuf> {
        self.inner.system_path()
    }
    fn node_dirs(&self) -> Vec<PathBuf> {
        self.inner.node_dirs()
    }
    fn is_admin(&self, uid: u32) -> bool {
        *self
            .admins
            .borrow_mut()
            .entry(uid)
            .or_insert_with(|| self.inner.is_admin(uid))
    }
    fn owner_uid(&self, path: &Path, actual: u32) -> u32 {
        self.inner.owner_uid(path, actual)
    }
    fn acl_listed(&self, paths: &[PathBuf], deadline: Instant) -> Partial<PathBuf> {
        self.inner.acl_listed(paths, deadline)
    }
    fn acl_texts(&self, paths: &[PathBuf], deadline: Instant) -> Partial<(PathBuf, String)> {
        self.inner.acl_texts(paths, deadline)
    }
    fn acl_exempt(&self, kind: &str, name: &str) -> bool {
        self.inner.acl_exempt(kind, name)
    }
    fn acl_writers(
        &self,
        path: &Path,
        _group_only_me: &dyn Fn(u32) -> Option<bool>,
    ) -> Option<Problem> {
        // The group answers through this wrapper, so they are kept too.
        self.inner.acl_writers(path, &|gid| self.group_only_me(gid))
    }
}

/// Check the program at `bin` (as the connector will run it) and what it
/// loads, before it is run, the walk within `max_time` ([`MAX_WALK_TIME`]
/// for a new find, [`MAX_WALK_TIME_RUNNING`] before a gateway start).
/// `scratch` is a folder of the connector's own (Windows: icacls writes
/// there for a moment).
#[must_use]
pub fn check_program(bin: &Path, kind: Kind, scratch: &Path, max_time: Duration) -> Report {
    #[cfg(test)]
    if let Some(h) = stand_in::for_path(bin) {
        return check_program_limited(bin, kind, &*h, MAX_WALK_ENTRIES, max_time);
    }
    check_program_limited(bin, kind, &System { scratch }, MAX_WALK_ENTRIES, max_time)
}

/// What an `openclaw` program is, read and not run (#1351).
#[cfg(unix)]
pub mod openclaw;

/// What a Claude Code or Codex program is, read and not run.
pub mod claude;

/// Check the `openclaw` program at `bin` (as the connector will start
/// it, links not yet followed) before it is run (#1351): the file, its
/// links and folders, and for an `env node` script ([`openclaw::shape`])
/// its package folder (walked) and the Node.js `node` given. Not what
/// OpenClaw itself goes on to start.
#[cfg(unix)]
#[must_use]
pub fn check_openclaw(
    bin: &Path,
    node: Option<&Path>,
    scratch: &Path,
    max_time: Duration,
) -> (openclaw::Shape, Report) {
    let shape = openclaw::shape(bin);
    let found = openclaw::discover(bin, shape, node);
    (shape, check_found_here(bin, &found, scratch, max_time))
}

/// Check one Node.js program by itself (#1351): the file, its links and
/// folders. A search checks the OpenClaw package once
/// ([`check_openclaw`] without a Node.js) and then each Node.js this way.
#[cfg(unix)]
#[must_use]
pub fn check_node(node: &Path, scratch: &Path, max_time: Duration) -> Report {
    check_found_here(node, &python::Found::default(), scratch, max_time)
}

/// [`check_found`] on this system (a test's stand-in where one is set).
#[cfg(unix)]
fn check_found_here(
    bin: &Path,
    found: &python::Found,
    scratch: &Path,
    max_time: Duration,
) -> Report {
    #[cfg(test)]
    if let Some(h) = stand_in::for_path(bin) {
        return check_found(bin, found, &*h, MAX_WALK_ENTRIES, max_time);
    }
    check_found(bin, found, &System { scratch }, MAX_WALK_ENTRIES, max_time)
}

/// The trust check of an installed agent program (Claude Code or Codex),
/// with the hash kept for the per-use comparison ([`Self::before_card`]).
#[derive(Debug, Clone)]
pub struct AgentTrust {
    /// Which agent's program this is.
    pub kind: Kind,
    /// The program path as found (a link is kept).
    pub program: PathBuf,
    /// Native binary or Node script, from [`claude::shape`].
    pub shape: claude::Shape,
    /// The Node.js it runs on (a Node script only).
    pub node: Option<PathBuf>,
    /// Its npm package folder (a Node script only).
    pub package: Option<PathBuf>,
    /// Everything the trust check found; none allows a new program.
    pub report: Report,
    /// The program's content hash, stored when the check allowed it.
    pub hash: Option<claude::ProgramHash>,
}

/// A Claude Code trust result (the same type as [`AgentTrust`]).
pub type ClaudeTrust = AgentTrust;

/// A Codex trust result (the same type as [`AgentTrust`]).
pub type CodexTrust = AgentTrust;

impl AgentTrust {
    /// Whether the program may be run as a newly found or chosen one.
    #[must_use]
    pub fn allows_new(&self) -> bool {
        self.report.allows_new() && self.hash.is_some()
    }

    /// Whether the program may go on for a setup that already runs
    /// ([`Report::allows_running`]).
    #[must_use]
    pub fn allows_running(&self) -> bool {
        self.report.allows_running()
    }

    /// Before each use: compare the program's content hash (and its Node
    /// script's Node.js) again, by reading only. Same bytes keep the
    /// earlier result. Different bytes mean the program is checked again
    /// before it serves; the new result and hash replace the old ones.
    pub fn before_card(&mut self, scratch: &Path, max_time: Duration) -> bool {
        if let Some(old) = &self.hash
            && self.report.allows_new()
        {
            let shape = claude::shape(&self.program);
            let found = match self.kind {
                Kind::Codex => claude::discover_codex(&self.program, shape, &System { scratch }),
                Kind::PythonLauncher | Kind::ClaudeCode => {
                    claude::discover(&self.program, shape, &System { scratch })
                }
            };
            if claude::hash_for(&self.program, &found, max_time).is_ok_and(|now| &now == old) {
                return true;
            }
        }
        let fresh = check_agent_system(&self.program, self.kind, scratch, max_time);
        let allowed = fresh.allows_new();
        *self = fresh;
        allowed
    }
}

/// How a Claude Code candidate's two checks came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateVerdict {
    /// Trusted and its version is accepted: it may be offered or run.
    Allowed,
    /// Trusted, but its version is below the finder's minimum or unreadable:
    /// not offered.
    VersionNotAccepted,
    /// The trust check refused it; the version is not considered.
    TrustRefused,
}

/// A candidate after both checks.
#[derive(Debug, Clone)]
pub struct CandidateResult {
    /// The trust check and its hash.
    pub trust: AgentTrust,
    /// What the caller should do with it.
    pub verdict: CandidateVerdict,
}

/// Judge a Claude Code candidate: the trust check first (reading only,
/// never running it), then the finder's version standing. A trust refusal
/// takes precedence and the version is never read when trust refuses; a
/// trusted program below the minimum is not accepted.
#[must_use]
pub fn judge_claude_candidate(
    candidate: claude::Candidate<'_>,
    scratch: &Path,
    max_time: Duration,
) -> CandidateResult {
    judge_candidate(Kind::ClaudeCode, candidate, scratch, max_time)
}

/// Judge a Codex candidate the same way: trust check first, then the
/// finder's version standing. No sign-in, settings or config is read, and
/// nothing is run.
#[must_use]
pub fn judge_codex_candidate(
    candidate: claude::Candidate<'_>,
    scratch: &Path,
    max_time: Duration,
) -> CandidateResult {
    judge_candidate(Kind::Codex, candidate, scratch, max_time)
}

fn judge_candidate(
    kind: Kind,
    candidate: claude::Candidate<'_>,
    scratch: &Path,
    max_time: Duration,
) -> CandidateResult {
    let trust = check_agent_system(candidate.program, kind, scratch, max_time);
    let verdict = if !trust.allows_new() {
        CandidateVerdict::TrustRefused
    } else if candidate.version_ok {
        CandidateVerdict::Allowed
    } else {
        CandidateVerdict::VersionNotAccepted
    };
    CandidateResult { trust, verdict }
}

/// Check the Claude Code program at `bin` (as the finder found it, links
/// not yet followed) before it is run: a native binary, or a Node script
/// with Node.js resolved and its package folder walked. Nothing is run
/// and no sign-in, settings or upstream endpoint is read. `scratch` is a
/// folder of the connector's own (Windows: icacls writes there for a
/// moment); `max_time` bounds the walk and the hash.
#[must_use]
pub fn check_claude(bin: &Path, scratch: &Path, max_time: Duration) -> AgentTrust {
    check_agent_system(bin, Kind::ClaudeCode, scratch, max_time)
}

/// Check the Codex program at `bin` (a shell-installer native binary under
/// `~/.codex/bin` or `~/.codex/packages/standalone`, or an npm/Homebrew
/// install) before it is run. Only the program path, its package (for a
/// Node script) and parent folders are read; the rest of `~/.codex`
/// (settings, history, sign-in) is never opened, and nothing is run here.
#[must_use]
pub fn check_codex(bin: &Path, scratch: &Path, max_time: Duration) -> AgentTrust {
    check_agent_system(bin, Kind::Codex, scratch, max_time)
}

fn check_agent_system(bin: &Path, kind: Kind, scratch: &Path, max_time: Duration) -> AgentTrust {
    #[cfg(test)]
    if let Some(h) = stand_in::for_path(bin) {
        return check_trusted_limited(bin, &*h, MAX_WALK_ENTRIES, max_time, kind);
    }
    check_trusted_limited(bin, &System { scratch }, MAX_WALK_ENTRIES, max_time, kind)
}

/// [`check_claude`] with the walk's bounds given (tests).
#[cfg(all(test, unix))]
pub(crate) fn check_claude_limited(
    bin: &Path,
    host: &dyn Host,
    max_entries: usize,
    max_time: Duration,
) -> AgentTrust {
    check_trusted_limited(bin, host, max_entries, max_time, Kind::ClaudeCode)
}

/// [`check_codex`] with the walk's bounds given (tests).
#[cfg(all(test, unix))]
pub(crate) fn check_codex_limited(
    bin: &Path,
    host: &dyn Host,
    max_entries: usize,
    max_time: Duration,
) -> AgentTrust {
    check_trusted_limited(bin, host, max_entries, max_time, Kind::Codex)
}

fn check_trusted_limited(
    bin: &Path,
    host: &dyn Host,
    max_entries: usize,
    max_time: Duration,
    kind: Kind,
) -> AgentTrust {
    let shape = claude::shape(bin);
    let found = match kind {
        Kind::Codex => claude::discover_codex(bin, shape, host),
        Kind::PythonLauncher | Kind::ClaudeCode => claude::discover(bin, shape, host),
    };
    let mut report = check_found(bin, &found, host, max_entries, max_time);
    let mut hash = None;
    if report.allows_new() {
        if let Ok(h) = claude::hash_for(bin, &found, max_time) {
            hash = Some(h);
        } else {
            report.add(Problem::CannotTell, Role::Program, bin);
            report.sort();
        }
    }
    AgentTrust {
        kind,
        program: bin.to_path_buf(),
        shape,
        node: found.interpreter.clone(),
        package: found.install_dirs.first().cloned(),
        report,
        hash,
    }
}

/// After the program ran: the install folder it named. Inside a checked
/// root it adds nothing; any other folder is checked now, as the roots
/// were (the roots already walked are not walked again), before its
/// result counts.
pub fn check_named_install_dir(
    report: &mut Report,
    dir: &Path,
    scratch: &Path,
    max_time: Duration,
) {
    #[cfg(test)]
    if let Some(h) = stand_in::for_path(dir) {
        check_named_install_dir_with(report, dir, &*h, max_time);
        return;
    }
    check_named_install_dir_with(report, dir, &System { scratch }, max_time);
}

/// Tests that reach the trust check through other code (the setup
/// screen's search, `judge_with`): a stand-in host for the programs under
/// one folder, so what they test does not hang on the owners and access
/// lists of the machine's own folders above that one (`C:\`, a runner's
/// temporary folder). Those are tested on their own: the rules on every
/// system, the real folders on each system.
#[cfg(test)]
pub(crate) mod stand_in {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use super::{Host, Partial, Problem};

    type Shared = Arc<dyn Host + Send + Sync>;

    static HOSTS: Mutex<Vec<(u64, PathBuf, Shared)>> = Mutex::new(Vec::new());
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    /// The stand-in for `path`, when a test set one for a folder above it.
    pub(super) fn for_path(path: &Path) -> Option<Shared> {
        let hosts = HOSTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        hosts
            .iter()
            .find(|(_, root, _)| path.starts_with(root))
            .map(|(_, _, h)| Arc::clone(h))
    }

    /// Until dropped, everything under `root` is checked with `host`.
    #[must_use]
    pub(crate) fn set(root: &Path, host: Shared) -> Guard {
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        HOSTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((id, root.to_path_buf(), host));
        Guard(id)
    }

    /// Takes its own stand-in away again (not another set for the same
    /// folder).
    pub(crate) struct Guard(u64);

    impl Drop for Guard {
        fn drop(&mut self) {
            HOSTS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .retain(|(id, _, _)| *id != self.0);
        }
    }

    /// This account's SID on the stand-in.
    pub(crate) const ME: &str = "S-1-5-21-1-2-3-1001";

    /// A machine where every folder belongs to this account and only this
    /// account, SYSTEM and Administrators may change it: on Windows the
    /// owner and the list of each, on Unix no group of anyone else's, no
    /// network volume and no access lists. Unix owners and modes are still
    /// the real ones (a test's own folder is the user's own).
    pub(crate) struct Closed;

    impl Host for Closed {
        fn group_only_me(&self, _gid: u32) -> Option<bool> {
            Some(true)
        }
        fn on_network_volume(&self, _path: &Path) -> Option<bool> {
            Some(false)
        }
        fn owner_sid(&self, _path: &Path) -> Result<String, String> {
            Ok(ME.to_owned())
        }
        fn dacl(&self, _path: &Path) -> Result<String, String> {
            Ok(format!(
                "D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{ME})"
            ))
        }
        fn my_sid(&self) -> Result<String, String> {
            Ok(ME.to_owned())
        }
        fn system_path(&self) -> Vec<PathBuf> {
            crate::runtime::hermes::profile::SYSTEM_PATH
                .split(':')
                .map(PathBuf::from)
                .collect()
        }
        fn is_admin(&self, _uid: u32) -> bool {
            false
        }
        fn acl_listed(&self, _paths: &[PathBuf], _deadline: Instant) -> Partial<PathBuf> {
            (Vec::new(), true)
        }
        fn acl_texts(&self, _paths: &[PathBuf], _deadline: Instant) -> Partial<(PathBuf, String)> {
            (Vec::new(), true)
        }
        fn acl_exempt(&self, _kind: &str, _name: &str) -> bool {
            false
        }
        fn acl_writers(
            &self,
            _path: &Path,
            _group_only_me: &dyn Fn(u32) -> Option<bool>,
        ) -> Option<Problem> {
            None
        }
    }
}

pub(crate) fn check_named_install_dir_with(
    report: &mut Report,
    dir: &Path,
    host: &dyn Host,
    max_time: Duration,
) {
    let Ok(Traced { real, .. }) = resolve_traced(dir) else {
        report.add(Problem::CannotTell, Role::InstallFolder, dir);
        report.sort();
        return;
    };
    if report.checked_roots.iter().any(|r| real.starts_with(r)) {
        return;
    }
    let skip = report.checked_roots.clone();
    let mut c = Checker::new(host, report);
    c.max_time = max_time;
    c.skip = skip;
    c.path(dir, Role::InstallFolder, true);
    c.walk(&[(real.clone(), Role::InstallFolder)]);
    c.access_lists();
    let (walked, lists) = (c.entries, c.host.lists_read());
    report.entries_walked += walked;
    report.lists_read += lists;
    report.checked_roots.push(real);
    report.sort();
}

#[cfg(all(test, unix))]
pub(crate) fn check_program_with(bin: &Path, kind: Kind, host: &dyn Host) -> Report {
    check_program_limited(bin, kind, host, MAX_WALK_ENTRIES, MAX_WALK_TIME)
}

/// [`check_program_with`] with the walk's bounds given (tests).
pub(crate) fn check_program_limited(
    bin: &Path,
    kind: Kind,
    host: &dyn Host,
    max_entries: usize,
    max_time: Duration,
) -> Report {
    check_program_limited_as(bin, kind, host, max_entries, max_time, cfg!(windows))
}

/// [`check_program_limited`] with the launcher read as on Windows when
/// `windows` (tests run the Windows reading on every system).
pub(crate) fn check_program_limited_as(
    bin: &Path,
    kind: Kind,
    host: &dyn Host,
    max_entries: usize,
    max_time: Duration,
    windows: bool,
) -> Report {
    let found = match kind {
        Kind::PythonLauncher => python::discover_as(bin, host, windows),
        Kind::ClaudeCode => claude::discover(bin, claude::shape(bin), host),
        Kind::Codex => claude::discover_codex(bin, claude::shape(bin), host),
    };
    check_found(bin, &found, host, max_entries, max_time)
}

/// The check of `bin` and of what discovery found it loads.
fn check_found(
    bin: &Path,
    found: &python::Found,
    host: &dyn Host,
    max_entries: usize,
    max_time: Duration,
) -> Report {
    let mut report = Report::default();
    {
        let mut c = Checker::new(host, &mut report);
        c.max_entries = max_entries;
        c.max_time = max_time;
        c.entry_limit_problem = if found.entry_limit_is_too_large {
            Problem::TooLarge
        } else {
            Problem::Unfinished
        };
        c.path(bin, Role::Program, true);
        if let Some(i) = &found.interpreter {
            // A Node script's interpreter is Node; Python's is Python.
            let role = if found.entry_limit_is_too_large {
                Role::Node
            } else {
                Role::Interpreter
            };
            c.path(i, role, true);
        }
        // A launcher copied out of its environment: the original it is the
        // same file as is checked as the program too (#1342).
        if let Some(o) = &found.launcher_original {
            c.path(o, Role::Program, true);
        }
        for p in &found.cannot_tell {
            c.report.add(Problem::CannotTell, Role::Interpreter, p);
        }
        for p in &found.cannot_tell_program {
            c.report.add(Problem::CannotTell, Role::Program, p);
        }
        for p in &found.cannot_tell_installs {
            c.report.add(Problem::CannotTell, Role::InstallFolder, p);
        }
        for v in &found.venvs {
            c.path(v, Role::Environment, true);
        }
        for h in found.base_homes.iter().chain(&found.base_libs) {
            c.path(h, Role::BaseInterpreter, true);
        }
        for d in found.install_dirs.iter().chain(&found.install_files) {
            c.path(d, Role::InstallFolder, true);
        }
        for m in &found.missing {
            c.would_be(m, Role::InstallFolder);
        }
        let mut roots: Vec<(PathBuf, Role)> = Vec::new();
        for (p, role) in found
            .venvs
            .iter()
            .map(|v| (v, Role::Environment))
            .chain(found.install_dirs.iter().map(|d| (d, Role::InstallFolder)))
        {
            if let Ok(t) = resolve_traced(p)
                && !roots.iter().any(|(r, _)| t.real.starts_with(r))
            {
                roots.retain(|(r, _)| !r.starts_with(&t.real));
                roots.push((t.real, role));
            }
        }
        c.walk(&roots);
        c.access_lists();
        c.report.checked_roots = roots.into_iter().map(|(r, _)| r).collect();
        c.report.entries_walked = c.entries;
        c.report.lists_read = c.host.lists_read();
    }
    report.sort();
    report
}

/// The programs called `name` to look at (#1342), in order, each once (by
/// real path), at most `max`: `configured` (the one `connector.toml`
/// names); `bin` (a bare name: the first on `path_env`, as a start would
/// find it; else that path); then `name` in each of `dirs`. On Windows a
/// name without an extension is tried with `.exe`, `.cmd` and `.bat`, as
/// the gateway start does. Nothing is run. The seam for #1351: OpenClaw
/// and node give their own name and folders.
#[must_use]
pub fn search(
    name: &str,
    configured: Option<&Path>,
    path_env: Option<&std::ffi::OsStr>,
    bin: &Path,
    dirs: &[PathBuf],
    max: usize,
) -> Vec<PathBuf> {
    fn file(p: &Path) -> Option<PathBuf> {
        super::program_files(p)
            .into_iter()
            .find(|c| c.is_file())
            .and_then(|c| std::path::absolute(c).ok())
    }
    let mut found: Vec<PathBuf> = Vec::new();
    if let Some(c) = configured.and_then(file) {
        found.push(c);
    }
    let bare = bin.components().count() == 1 && !bin.is_absolute();
    if bare {
        if let Some(p) = path_env
            .into_iter()
            .flat_map(std::env::split_paths)
            .filter(|d| d.is_absolute())
            .find_map(|d| file(&d.join(bin)))
        {
            found.push(p);
        }
    } else if let Some(p) = file(bin) {
        found.push(p);
    }
    found.extend(dirs.iter().filter_map(|d| file(&d.join(name))));
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut out = Vec::new();
    for p in found {
        let key = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
        if !seen.contains(&key) {
            seen.push(key);
            out.push(p);
        }
        if out.len() == max {
            break;
        }
    }
    out
}

/// What [`resolve_traced`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Traced {
    /// The real path, every link followed.
    pub real: PathBuf,
    /// The (real) folders a link was read in on the way: replacing that
    /// link needs write on its folder, so each is checked too.
    pub link_dirs: Vec<PathBuf>,
    /// The links themselves (their own access lists are read on macOS).
    pub links: Vec<PathBuf>,
}

/// `path` resolved one component at a time, as the system does, noting
/// the folder of every link followed. A path whose last part does not
/// exist is an error, as is a loop (more than [`MAX_LINK_HOPS`] links).
///
/// # Errors
///
/// A part that can't be read, a link loop, or a path with no root.
pub(crate) fn resolve_traced(path: &Path) -> std::io::Result<Traced> {
    use std::collections::VecDeque;
    let abs = std::path::absolute(path)?;
    let mut cur = PathBuf::new();
    let mut link_dirs: Vec<PathBuf> = Vec::new();
    let mut links: Vec<PathBuf> = Vec::new();
    let mut hops = 0u32;
    // The components still to walk (a link's target goes in front).
    let mut todo: VecDeque<PathBuf> = abs
        .components()
        .map(|c| PathBuf::from(c.as_os_str()))
        .collect();
    while let Some(part) = todo.pop_front() {
        let comp = part.components().next();
        match comp {
            Some(Component::Prefix(_) | Component::RootDir) => {
                // An absolute start (a link's absolute target restarts here).
                if matches!(comp, Some(Component::Prefix(_))) {
                    cur.clone_from(&part);
                } else {
                    cur.push(std::path::MAIN_SEPARATOR_STR);
                }
            }
            Some(Component::CurDir) | None => {}
            Some(Component::ParentDir) => {
                cur.pop();
            }
            Some(Component::Normal(name)) => {
                let next = cur.join(name);
                let meta = std::fs::symlink_metadata(&next)?;
                if meta.file_type().is_symlink() {
                    hops += 1;
                    if hops > MAX_LINK_HOPS {
                        return Err(std::io::Error::other("too many links (a loop)"));
                    }
                    if !link_dirs.contains(&cur) {
                        link_dirs.push(cur.clone());
                    }
                    links.push(next.clone());
                    let target = std::fs::read_link(&next)?;
                    let mut front: Vec<PathBuf> = Vec::new();
                    if target.is_absolute() {
                        cur = PathBuf::new();
                    } else if target.has_root() {
                        // Windows: `\x` is relative to the drive.
                        let drive: PathBuf = cur.components().take(1).collect();
                        cur = drive;
                    }
                    for c in target.components() {
                        front.push(PathBuf::from(c.as_os_str()));
                    }
                    for p in front.into_iter().rev() {
                        todo.push_front(p);
                    }
                } else {
                    cur = next;
                }
            }
        }
    }
    if cur.as_os_str().is_empty() {
        return Err(std::io::Error::other("no root"));
    }
    Ok(Traced {
        real: cur,
        link_dirs,
        links,
    })
}

/// The walk's and the checks' state. (Off Unix there is no walk: its
/// bounds are set and not read.)
#[cfg_attr(not(unix), allow(dead_code))]
struct Checker<'h, 'r> {
    host: Cached<'h>,
    report: &'r mut Report,
    /// Folders walked already (by an earlier walk of the same check): not
    /// walked again.
    skip: Vec<PathBuf>,
    /// Entries whose own access list is read (macOS): every entry of every
    /// checked chain, every link on the way, and every entry the walk met.
    acl_entries: Vec<(PathBuf, Role)>,
    acl_seen: HashSet<PathBuf>,
    /// Real paths whose own entry and folders were checked already.
    checked: HashSet<PathBuf>,
    started: Instant,
    entries: usize,
    stopped: bool,
    max_entries: usize,
    max_time: Duration,
    /// What passing `max_entries` means: `Unfinished` generally, or
    /// `TooLarge` for an npm package tree.
    entry_limit_problem: Problem,
    #[cfg(windows)]
    me: Option<String>,
}

impl<'h, 'r> Checker<'h, 'r> {
    fn new(host: &'h dyn Host, report: &'r mut Report) -> Self {
        Self {
            host: Cached::new(host),
            report,
            skip: Vec::new(),
            acl_entries: Vec::new(),
            acl_seen: HashSet::new(),
            checked: HashSet::new(),
            started: Instant::now(),
            entries: 0,
            stopped: false,
            max_entries: MAX_WALK_ENTRIES,
            max_time: MAX_WALK_TIME,
            entry_limit_problem: Problem::Unfinished,
            #[cfg(windows)]
            me: host.my_sid().ok(),
        }
    }

    /// `p` as given: every link on the way, the folders those sit in, the
    /// real entry, and every folder above it. `leaf` is the full rule for
    /// the entry itself on Windows (the folders above get the narrow one).
    fn path(&mut self, p: &Path, role: Role, leaf: bool) {
        let traced = match resolve_traced(p) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.report.add(Problem::Missing, role, p);
                return;
            }
            Err(_) => {
                self.report.add(Problem::CannotTell, role, p);
                return;
            }
        };
        for d in &traced.link_dirs {
            self.chain(d, Role::Link, true);
        }
        for l in &traced.links {
            self.acl_entry(l, Role::Link);
        }
        self.chain(&traced.real, role, leaf);
    }

    /// `p` is one of the entries whose access list is read (macOS).
    fn acl_entry(&mut self, p: &Path, role: Role) {
        if self.acl_seen.insert(p.to_path_buf()) {
            self.acl_entries.push((p.to_path_buf(), role));
        }
    }

    /// A path that does not exist yet (a `.pth` or finder names it): the
    /// deepest folder of it that exists, as a checked path. Whoever may
    /// create it there could plant code.
    fn would_be(&mut self, p: &Path, role: Role) {
        let mut up = p;
        loop {
            let Some(parent) = up.parent() else {
                self.report.add(Problem::CannotTell, role, p);
                return;
            };
            match resolve_traced(parent) {
                Ok(_) => {
                    self.path(parent, role, true);
                    return;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => up = parent,
                Err(_) => {
                    self.report.add(Problem::CannotTell, role, p);
                    return;
                }
            }
        }
    }

    /// macOS access lists (`chmod +a`), which the mode bits don't show:
    /// `find -acl` over every entry checked (each given as its own start,
    /// in batches: a list `find` may not read then fails the run, where met
    /// while recursing it would be passed over in silence) says which carry
    /// a list; `ls -lde` reads those, in batches ([`macos_acl::judge`]).
    /// Within the check's time; past it, the check is unfinished; a tool
    /// that fails or is cut short: "can't tell" (named on the first entry
    /// of the run). Elsewhere the host reports no entries.
    fn access_lists(&mut self) {
        let deadline = self.started + self.max_time;
        let entries = std::mem::take(&mut self.acl_entries);
        if entries.is_empty() {
            return;
        }
        // By path, so that finding an entry's role does not grow with the
        // number of entries (the first role given for a path counts).
        let mut roles: std::collections::HashMap<&Path, Role> = std::collections::HashMap::new();
        for (p, r) in &entries {
            roles.entry(p.as_path()).or_insert(*r);
        }
        let role_of = |p: &Path| roles.get(p).copied().unwrap_or(Role::Program);
        let failed = |s: &mut Self, p: &Path, role: Role| {
            let late = Instant::now() >= deadline || s.stopped;
            let pr = if late {
                Problem::Unfinished
            } else {
                Problem::CannotTell
            };
            s.report.add(pr, role, p);
        };
        let paths: Vec<PathBuf> = entries.iter().map(|(p, _)| p.clone()).collect();
        // What was read before a run failed still counts; the failure
        // adds its own finding (never in place of a worse one).
        let (listed, listed_all) = self.host.acl_listed(&paths, deadline);
        if !listed_all {
            failed(self, &entries[0].0, entries[0].1);
        }
        if listed.is_empty() {
            return;
        }
        let (texts, texts_all) = self.host.acl_texts(&listed, deadline);
        if !texts_all {
            let read: HashSet<&Path> = texts.iter().map(|(q, _)| q.as_path()).collect();
            let unread = listed
                .iter()
                .find(|p| !read.contains(p.as_path()))
                .unwrap_or(&listed[0]);
            failed(self, unread, role_of(unread));
        }
        let found: Vec<(Problem, Role, PathBuf)> = {
            let host = &self.host;
            let exempt = |kind: &str, name: &str| host.acl_exempt(kind, name);
            texts
                .iter()
                .filter_map(|(p, text)| {
                    macos_acl::judge(text, &exempt).map(|pr| (pr, role_of(p), p.clone()))
                })
                .collect()
        };
        for (pr, role, p) in found {
            self.report.add(pr, role, &p);
        }
    }

    /// The real path `real` and every folder above it.
    fn chain(&mut self, real: &Path, role: Role, leaf: bool) {
        if !self.checked.insert(real.to_path_buf()) {
            return;
        }
        if self.host.on_network_volume(real) != Some(false) {
            self.report.add(Problem::CannotTell, role, real);
            return;
        }
        #[cfg(unix)]
        {
            let _ = leaf;
            for a in real.ancestors() {
                match std::fs::metadata(a) {
                    Ok(m) => {
                        if let Some(p) = unix::judge(a, &m, a != real, &self.host) {
                            self.report.add(p, role, a);
                        }
                        self.acl_entry(a, role);
                    }
                    Err(_) => self.report.add(Problem::CannotTell, role, a),
                }
            }
        }
        #[cfg(windows)]
        {
            windows::chain(self, real, role, leaf);
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = leaf;
            self.report.add(Problem::CannotTell, role, real);
        }
    }

    /// Every entry under `roots` (Unix), links followed with the same
    /// check, within [`MAX_WALK_ENTRIES`] and [`MAX_WALK_TIME`].
    #[cfg_attr(not(unix), allow(clippy::unused_self))]
    fn walk(&mut self, roots: &[(PathBuf, Role)]) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let mut seen: HashSet<(u64, u64)> = HashSet::new();
            let mut stack: Vec<(PathBuf, Role)> = roots.to_vec();
            while let Some((dir, role)) = stack.pop() {
                if self.stopped {
                    return;
                }
                let Ok(dm) = std::fs::metadata(&dir) else {
                    self.report.add(Problem::CannotTell, role, &dir);
                    continue;
                };
                if !seen.insert((dm.dev(), dm.ino())) {
                    continue;
                }
                if self.skip.contains(&dir) && !roots.iter().any(|(r, _)| *r == dir) {
                    continue;
                }
                let Ok(rd) = std::fs::read_dir(&dir) else {
                    self.report.add(Problem::CannotTell, role, &dir);
                    continue;
                };
                // Once per folder, not per entry.
                let env_root = roots
                    .iter()
                    .any(|(r, rl)| *rl == Role::Environment && *r == dir);
                for e in rd {
                    if !self.tick(role, &dir) {
                        return;
                    }
                    let Ok(e) = e else {
                        self.report.add(Problem::CannotTell, role, &dir);
                        continue;
                    };
                    let p = e.path();
                    let Ok(m) = std::fs::symlink_metadata(&p) else {
                        self.report.add(Problem::CannotTell, role, &p);
                        continue;
                    };
                    self.acl_entry(&p, role);
                    if m.file_type().is_symlink() {
                        self.link_in_walk(&p, role, roots, &mut stack);
                        continue;
                    }
                    if let Some(prob) = unix::judge(&p, &m, false, &self.host)
                        && !(env_root && lock_file(&p, &m))
                    {
                        self.report.add(prob, role, &p);
                    }
                    if m.is_dir() {
                        stack.push((p, role));
                    }
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = roots;
        }
    }

    /// One more entry read: `false` once a bound is passed (then
    /// [`Problem::Unfinished`] or [`Problem::TooLarge`], once).
    #[cfg_attr(not(unix), allow(dead_code))]
    fn tick(&mut self, role: Role, at: &Path) -> bool {
        self.entries += 1;
        let problem = if self.entries > self.max_entries {
            Some(self.entry_limit_problem)
        } else if self.started.elapsed() > self.max_time {
            Some(Problem::Unfinished)
        } else {
            None
        };
        if let Some(problem) = problem {
            if !self.stopped {
                self.report.add(problem, role, at);
                self.stopped = true;
            }
            return false;
        }
        true
    }

    /// A link met in the walk: its target gets the same check as any
    /// checked path (its own entry, the folders above it and the folders
    /// of every link on the way); a folder outside the walked roots is
    /// walked too. A link whose target does not exist: the deepest folder
    /// of the target that exists is checked (whoever can create the target
    /// there could plant code), so a dangling link in a healthy install
    /// passes when only this user can fill it.
    #[cfg(unix)]
    fn link_in_walk(
        &mut self,
        link: &Path,
        role: Role,
        roots: &[(PathBuf, Role)],
        stack: &mut Vec<(PathBuf, Role)>,
    ) {
        match resolve_traced(link) {
            Ok(t) => {
                for d in &t.link_dirs {
                    self.chain(d, Role::Link, true);
                }
                self.chain(&t.real, role, true);
                let inside = roots.iter().any(|(r, _)| t.real.starts_with(r));
                if !inside && t.real.is_dir() {
                    stack.push((t.real, role));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let Ok(target) = std::fs::read_link(link) else {
                    self.report.add(Problem::CannotTell, role, link);
                    return;
                };
                let target = link.parent().map_or(target.clone(), |d| d.join(&target));
                let mut up = target.as_path();
                loop {
                    let Some(parent) = up.parent() else {
                        self.report.add(Problem::CannotTell, role, link);
                        return;
                    };
                    match resolve_traced(parent) {
                        Ok(t) => {
                            for d in &t.link_dirs {
                                self.chain(d, Role::Link, true);
                            }
                            self.chain(&t.real, role, true);
                            return;
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => up = parent,
                        Err(_) => {
                            self.report.add(Problem::CannotTell, role, link);
                            return;
                        }
                    }
                }
            }
            // A loop, or a part that can't be read.
            Err(_) => self.report.add(Problem::CannotTell, role, link),
        }
    }
}

/// uv's lock file (`.lock`), which it creates writable by all (`0666`) in
/// every environment it makes, a real Hermes's and the pinned install's
/// included (measured on a real install, #1342): only a regular file named
/// exactly `.lock` (`m` is read without following links, so a link is
/// never one), and the caller asks only for an entry directly in an
/// environment's own folder. Python never loads it (no module or `.pth`
/// file has that name), so what is in it does not change what runs; its
/// folder is still checked, so nobody else can replace or rename it. Its
/// content is not looked at: anyone may write into it, and a rule on its
/// size would let any account turn a healthy install into a refusal.
#[cfg(unix)]
fn lock_file(p: &Path, m: &std::fs::Metadata) -> bool {
    m.file_type().is_file() && p.file_name().is_some_and(|n| n == ".lock")
}

/// macOS access lists (#1342), read with the system's own tools: no
/// unsafe code and no new dependency (the `acl(3)` calls would need both).
/// Run with their full paths and a cleared environment, within the
/// check's time. What a run said is kept as far as it is whole (a name
/// ended by its NUL, a block that belongs to one path asked for), also
/// when the run failed; what may be cut is dropped, and a run that was not
/// whole adds its own "can't tell".
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) mod macos_acl {
    use std::path::PathBuf;
    #[cfg(target_os = "macos")]
    use std::time::Instant;

    use super::Problem;

    /// Rights that change an entry or what is in it (`chmod(1)`, "ACL
    /// manipulation options").
    const CHANGING: &[&str] = &[
        "write",
        "append",
        "delete",
        "delete_child",
        "add_file",
        "add_subdirectory",
        "writeattr",
        "writeextattr",
        "writesecurity",
        "chown",
    ];

    /// Rights and flags that change nothing.
    const OTHER: &[&str] = &[
        "read",
        "execute",
        "list",
        "search",
        "readattr",
        "readextattr",
        "readsecurity",
        "file_inherit",
        "directory_inherit",
        "limit_inherit",
        "only_inherit",
    ];

    /// The most bytes a tool may answer; more is "cannot tell".
    #[cfg(target_os = "macos")]
    const MAX_ANSWER: u64 = 16 * 1024 * 1024;

    /// Who besides this user (`me`), root and the group `admin` (whose
    /// members can become root) an access list as `ls -lde` shows it lets
    /// change the entry: `group:everyone` is [`Problem::Anyone`], any other
    /// account or group [`Problem::Group`]. Only `allow` entries with a
    /// changing right count, inherited ones included; a `deny` entry takes
    /// nothing away from the owner and adds no one. The first line (the
    /// entry itself) is skipped; any other line that is not an entry as
    /// `ls` writes it, or a right not known, is at least
    /// [`Problem::CannotTell`]: every line is read and the worse finding
    /// kept, so it never hides another.
    #[must_use]
    pub fn judge(ls_text: &str, exempt: &dyn Fn(&str, &str) -> bool) -> Option<Problem> {
        // Every line is read: a line that can't be read never hides a worse
        // finding in another one (anyone, the hard one, wins).
        let rank = |p: Problem| match p {
            Problem::Anyone => 3,
            Problem::Group => 2,
            _ => 1,
        };
        let mut worst: Option<Problem> = None;
        let mut keep = |p: Problem| {
            if worst.is_none_or(|w| rank(p) > rank(w)) {
                worst = Some(p);
            }
        };
        for line in ls_text.lines().skip(1) {
            let Some((who, allow, rights)) = parse(line) else {
                keep(Problem::CannotTell);
                continue;
            };
            let mut changes = false;
            for r in rights.split(',') {
                if CHANGING.contains(&r) {
                    changes = true;
                } else if !OTHER.contains(&r) {
                    keep(Problem::CannotTell);
                }
            }
            if !allow || !changes {
                continue;
            }
            match who {
                ("group", "everyone") => keep(Problem::Anyone),
                (kind, name) if exempt(kind, name) => {}
                _ => keep(Problem::Group),
            }
        }
        worst
    }

    /// ` N: user:NAME [inherited ]allow|deny RIGHT,RIGHT`.
    fn parse(line: &str) -> Option<((&str, &str), bool, &str)> {
        let (n, rest) = line.trim_start().split_once(": ")?;
        if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let words: Vec<&str> = rest.split(' ').collect();
        let (who, verb, rights) = match words.as_slice() {
            [who, "inherited", verb, rights] | [who, verb, rights] => (*who, *verb, *rights),
            _ => return None,
        };
        let (kind, name) = who.split_once(':')?;
        if !matches!(kind, "user" | "group") || name.is_empty() {
            return None;
        }
        let allow = match verb {
            "allow" => true,
            "deny" => false,
            _ => return None,
        };
        (!rights.is_empty()).then_some(((kind, name), allow, rights))
    }

    /// The most bytes of paths given to one run of a tool: half of macOS's
    /// argument limit (1 MiB, the environment included, which is empty
    /// here). Few runs: each start costs tens of milliseconds from a large
    /// process (measured: about 40 ms).
    #[cfg(target_os = "macos")]
    const BATCH_BYTES: usize = 512 * 1024;

    /// `paths` in runs of at most [`BATCH_BYTES`].
    #[cfg(target_os = "macos")]
    fn batches(paths: &[PathBuf]) -> Vec<&[PathBuf]> {
        let mut out = Vec::new();
        let (mut start, mut bytes) = (0, 0);
        for (i, p) in paths.iter().enumerate() {
            let n = p.as_os_str().len() + 8;
            if bytes + n > BATCH_BYTES && i > start {
                out.push(&paths[start..i]);
                start = i;
                bytes = 0;
            }
            bytes += n;
        }
        if start < paths.len() {
            out.push(&paths[start..]);
        }
        out
    }

    /// Which of `paths` carry an access list: `/usr/bin/find -P -f PATH ...
    /// -- -maxdepth 0 -acl -print0`, each path a start of its own (given
    /// with `-f`, so none is read as an option; `--` ends the options, else
    /// BSD find reads `-maxdepth` as one), answers split on NUL. A start
    /// whose list `find` may not read fails the run: never a silent "no
    /// list", as an entry met while recursing would be.
    #[cfg(target_os = "macos")]
    pub fn listed(paths: &[PathBuf], deadline: Instant) -> super::Partial<PathBuf> {
        let mut found = Vec::new();
        let mut complete = true;
        for batch in batches(paths) {
            let mut args: Vec<std::ffi::OsString> = vec!["-P".into()];
            for p in batch {
                args.push("-f".into());
                args.push(p.as_os_str().to_owned());
            }
            args.extend(["--", "-maxdepth", "0", "-acl", "-print0"].map(Into::into));
            let (out, _, all) = tool("/usr/bin/find", &args, deadline);
            found.extend(names_of(&out));
            // On to the next batch all the same: a list in it is not left
            // unread.
            complete &= all;
        }
        (found, complete)
    }

    /// `/bin/ls -lde -- PATH ...` in batches: each path's line and its
    /// list. A block starts at each line that is not an entry of a list;
    /// each block must be the line of one path asked for (its name ends the
    /// line, or comes before ` -> ` for a link), and every path must have
    /// one. Anything else (a name with a line break, a path missing): not
    /// all read, and the batches read before it are kept.
    #[cfg(target_os = "macos")]
    pub fn texts(paths: &[PathBuf], deadline: Instant) -> super::Partial<(PathBuf, String)> {
        // Every batch is read, also after one failed: a finding in a later
        // one is never left unread.
        let mut out: Vec<(PathBuf, String)> = Vec::new();
        let mut kept: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        let mut all = true;
        for batch in batches(paths) {
            all &= read_batch(batch, deadline, &mut out, &mut kept);
        }
        let all = all && out.len() == paths.len();
        (out, all)
    }

    /// One batch of [`texts`] into `out`: each block that belongs to
    /// exactly one path asked for is kept, also from a run that failed (an
    /// entry `ls` may not read is left out of its answer, the others are
    /// in it), except the last block of a run that was stopped or said too
    /// much, which may be cut. `false`
    /// when not every path got its block.
    #[cfg(target_os = "macos")]
    fn read_batch(
        batch: &[PathBuf],
        deadline: Instant,
        out: &mut Vec<(PathBuf, String)>,
        kept: &mut std::collections::HashSet<PathBuf>,
    ) -> bool {
        let mut args: Vec<std::ffi::OsString> = vec!["-lde".into(), "--".into()];
        args.extend(batch.iter().map(|p| p.as_os_str().to_owned()));
        let (bytes, uncut, all) = tool("/bin/ls", &args, deadline);
        blocks_of(
            &String::from_utf8_lossy(&bytes),
            batch,
            uncut,
            all,
            out,
            kept,
        )
    }

    /// The names in `find -print0`'s answer `out` that are whole: ended by
    /// their NUL. The last piece of an answer that was cut may be half a
    /// name and is dropped.
    #[cfg(unix)]
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn names_of(out: &[u8]) -> Vec<PathBuf> {
        use std::os::unix::ffi::OsStrExt as _;
        let mut pieces: Vec<&[u8]> = out.split(|b| *b == 0).collect();
        pieces.pop();
        pieces
            .into_iter()
            .filter(|s| !s.is_empty())
            .map(|s| PathBuf::from(std::ffi::OsStr::from_bytes(s)))
            .collect()
    }

    /// `ls -lde`'s answer `text` for `batch`, split into one block per
    /// entry, each kept in `out` when it belongs to exactly one path asked
    /// for. `uncut`: the run ended by itself with all of it read; else its
    /// last block may be cut and is dropped. `all`: the run said it was
    /// whole. `kept`: the paths in `out` (a path already kept is not kept
    /// again). `true` when every path of the batch got its block.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn blocks_of(
        text: &str,
        batch: &[PathBuf],
        uncut: bool,
        all: bool,
        out: &mut Vec<(PathBuf, String)>,
        kept: &mut std::collections::HashSet<PathBuf>,
    ) -> bool {
        let mut blocks: Vec<String> = Vec::new();
        let mut whole = all;
        for line in text.lines() {
            if parse(line).is_some() {
                if let Some(last) = blocks.last_mut() {
                    last.push_str(line);
                    last.push('\n');
                } else {
                    // A list with no entry line before it.
                    whole = false;
                }
            } else {
                blocks.push(format!("{line}\n"));
            }
        }
        // A run stopped or over its size may have cut its last block.
        if !uncut {
            blocks.pop();
        }
        let names: Vec<String> = batch
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let mut by_name: std::collections::HashMap<&str, Vec<usize>> =
            std::collections::HashMap::new();
        for (i, n) in names.iter().enumerate() {
            by_name.entry(n.as_str()).or_default().push(i);
        }
        let mut got = 0;
        for block in blocks {
            let head = block.lines().next().unwrap_or("");
            // Exactly one path, else it is not clear whose it is.
            if let [owner] = owners_of(head, &by_name).as_slice()
                && kept.insert(batch[*owner].clone())
            {
                out.push((batch[*owner].clone(), block));
                got += 1;
            } else {
                whole = false;
            }
        }
        whole && got == batch.len()
    }

    /// The paths of a batch (by index; `by_name` maps each path as `ls`
    /// prints it to its places) that the line `head` belongs to. The line
    /// says what it is: a link's (its mode starts with `l`) names its entry
    /// after a space and before a ` -> `, and what follows is its target,
    /// never taken for the entry (a uv environment's `bin/python` is an
    /// absolute link to an interpreter that is checked too); any other
    /// line's name ends it, after a space. A name that holds ` -> ` itself
    /// may match more than one path: then the line is not clearly one
    /// path's, and is not used ("can't tell"). Looked up by name at each
    /// space of the line, so the time does not grow with the batch.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn owners_of(
        head: &str,
        by_name: &std::collections::HashMap<&str, Vec<usize>>,
    ) -> Vec<usize> {
        let mut found: Vec<usize> = Vec::new();
        let mut add = |name: &str| {
            for i in by_name.get(name).into_iter().flatten() {
                if !found.contains(i) {
                    found.push(*i);
                }
            }
        };
        if head.starts_with('l') {
            for (j, _) in head.match_indices(" -> ") {
                for (i, _) in head[..j].match_indices(' ') {
                    add(&head[i + 1..j]);
                }
            }
        } else {
            for (i, _) in head.match_indices(' ') {
                add(&head[i + 1..]);
            }
        }
        found
    }

    /// Run `program` (a full path) with `args`, a cleared environment and
    /// no input: what it wrote, whether it ended by itself with all of it
    /// read (not stopped at `deadline`, not over [`MAX_ANSWER`]: else its
    /// last part may be cut), and whether that is its whole answer (it
    /// also exited well). What a run that failed did write is given back
    /// too, so a finding in it is not lost; the caller keeps only what is
    /// whole in it.
    #[cfg(target_os = "macos")]
    fn tool(
        program: &str,
        args: &[std::ffi::OsString],
        deadline: Instant,
    ) -> (Vec<u8>, bool, bool) {
        use std::io::Read as _;
        use std::process::Stdio;
        let mut c = std::process::Command::new(program);
        c.env_clear()
            .env("LC_ALL", "C")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let Ok(mut child) = c.spawn() else {
            return (Vec::new(), true, false);
        };
        let Some(out) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return (Vec::new(), true, false);
        };
        let reader = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let r = out.take(MAX_ANSWER + 1).read_to_end(&mut buf);
            (buf, r.is_ok())
        });
        let (ended, exited_well) = loop {
            match child.try_wait() {
                Ok(Some(status)) => break (true, status.success()),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break (false, false);
                }
            }
        };
        let (buf, read_ok) = reader.join().unwrap_or((Vec::new(), false));
        let within = u64::try_from(buf.len()).is_ok_and(|n| n <= MAX_ANSWER);
        let uncut = ended && read_ok && within;
        (buf, uncut, uncut && exited_well)
    }
}

/// Unix rules.
#[cfg(unix)]
pub(crate) mod unix {
    use std::os::unix::fs::MetadataExt as _;
    use std::path::Path;

    use super::{Host, Problem};

    /// The macOS group `admin`: its members can become root (`sudo`), so
    /// its write is no worse than root's.
    pub const MACOS_ADMIN_GID: u32 = 80;

    fn me() -> u32 {
        rustix::process::geteuid().as_raw()
    }

    /// One entry at `path` (a file or folder, never a link): owned by this
    /// user, root or (macOS) an administrator; not writable by others
    /// (except, for a folder ABOVE what is checked, a root-owned one with
    /// the sticky bit, `/tmp`: others can add entries there, not replace
    /// one); writable by its group only if that is macOS's `admin`, or
    /// (Linux) a group whose only member is this user; and (Linux) no POSIX
    /// access list that lets anyone else write. `above` says the entry is a
    /// folder above the checked ones.
    pub(crate) fn judge(
        path: &Path,
        m: &std::fs::Metadata,
        above: bool,
        host: &dyn Host,
    ) -> Option<Problem> {
        let mode = judge_as(
            host.owner_uid(path, m.uid()),
            m.gid(),
            m.mode(),
            m.is_dir() && above,
            me(),
            cfg!(target_os = "macos"),
            host,
        );
        // A hard finding from the owner or mode stands; else the list is
        // read too and the worse of the two kept (another account before
        // "can't tell").
        if mode.is_some_and(|p| p.severity() == super::Severity::Hard) {
            return mode;
        }
        let list = host.acl_writers(path, &|gid| host.group_only_me(gid));
        match (mode, list) {
            (Some(Problem::Group), _) | (_, Some(Problem::Group)) => Some(Problem::Group),
            (a, b) => a.or(b),
        }
    }

    /// [`judge`] from the numbers. `above_dir`: a folder above the checked
    /// ones (only there the sticky exemption holds).
    pub(crate) fn judge_as(
        uid: u32,
        gid: u32,
        mode: u32,
        above_dir: bool,
        me: u32,
        macos: bool,
        host: &dyn Host,
    ) -> Option<Problem> {
        if uid != me && uid != 0 && !host.is_admin(uid) {
            return Some(Problem::OtherAccount);
        }
        let sticky_root_dir = above_dir && uid == 0 && mode & 0o1000 != 0;
        if mode & 0o002 != 0 && !sticky_root_dir {
            return Some(Problem::Anyone);
        }
        if mode & 0o020 != 0 && !sticky_root_dir {
            if macos {
                if gid != MACOS_ADMIN_GID {
                    return Some(Problem::Group);
                }
            } else {
                match host.group_only_me(gid) {
                    Some(true) => {}
                    Some(false) => return Some(Problem::Group),
                    None => return Some(Problem::CannotTell),
                }
            }
        }
        None
    }

    /// Whether the only member of group `gid` is this user (Linux and the
    /// BSDs), from the files under `etc`: `nsswitch.conf` must name only
    /// `files` (and `systemd`, whose dynamic and home-directory users each
    /// get a group of their own) for `passwd` and `group`, so the lists
    /// below are complete; then nobody but this user may be in the group's
    /// member list (asked through the system, nix `Group::from_gid`, the
    /// `user` feature) nor have it as their main group in `passwd` (read as
    /// text). `None` when any of it can't be read.
    pub(crate) fn group_only_me(gid: u32, etc: &Path) -> Option<bool> {
        // Some systems keep the defaults in /usr/etc (openSUSE); with
        // neither, which lists are read can't be told.
        let ns = std::fs::read_to_string(etc.join("nsswitch.conf"))
            .or_else(|_| std::fs::read_to_string("/usr/etc/nsswitch.conf"))
            .ok()?;
        if !local_only(&ns) {
            return None;
        }
        let me_name = nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(me()))
            .ok()??
            .name;
        let group = nix::unistd::Group::from_gid(nix::unistd::Gid::from_raw(gid)).ok()??;
        let passwd = std::fs::read_to_string(etc.join("passwd")).ok()?;
        Some(only_member(&me_name, &group.mem, &passwd, gid))
    }

    /// Whether `nsswitch.conf` reads `passwd` and `group` from local files
    /// only (`files`, `systemd`; actions in brackets are skipped). A file
    /// that names neither database: the glibc default, `files`.
    pub(crate) fn local_only(nsswitch: &str) -> bool {
        for line in nsswitch.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            let Some((db, sources)) = line.split_once(':') else {
                continue;
            };
            let db = db.trim();
            if db != "passwd" && db != "group" {
                continue;
            }
            for s in sources.split_whitespace() {
                if s.starts_with('[') || s.ends_with(']') {
                    continue;
                }
                if s != "files" && s != "systemd" {
                    return false;
                }
            }
        }
        true
    }

    /// Whether no one but `me` is in a group with members `mem` and
    /// `passwd`'s main groups.
    pub(crate) fn only_member(me: &str, mem: &[String], passwd: &str, gid: u32) -> bool {
        if mem.iter().any(|m| m != me) {
            return false;
        }
        !passwd.lines().any(|l| {
            let f: Vec<&str> = l.split(':').collect();
            f.len() > 3 && f[3].trim().parse::<u32>().ok() == Some(gid) && f[0] != me
        })
    }

    /// Whether account `uid` is a member of macOS's `admin` (gid 80), by
    /// the group's member list or its main group: such an account can
    /// become root, so what it owns is no worse than root's.
    #[cfg(target_os = "macos")]
    pub(crate) fn macos_admin(uid: u32) -> bool {
        let Ok(Some(user)) = nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid)) else {
            return false;
        };
        if user.gid.as_raw() == MACOS_ADMIN_GID {
            return true;
        }
        nix::unistd::Group::from_gid(nix::unistd::Gid::from_raw(MACOS_ADMIN_GID))
            .ok()
            .flatten()
            .is_some_and(|g| g.mem.contains(&user.name))
    }

    /// Who besides the owner, its group and all a POSIX access list on
    /// `path` (Linux, `system.posix_acl_access`) lets write: a named user
    /// other than this one is [`Problem::Group`] (another account), a named
    /// group is judged by `group_only_me`, when the list's mask lets them
    /// write. No list: `None`. A list that can't be read: "cannot tell".
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub(crate) fn linux_acl_writers(
        path: &Path,
        group_only_me: &dyn Fn(u32) -> Option<bool>,
    ) -> Option<Problem> {
        let mut buf = [0u8; 4096];
        match rustix::fs::lgetxattr(path, "system.posix_acl_access", &mut buf[..]) {
            Ok(n) => acl_writers(&buf[..n], me(), group_only_me),
            Err(e) if e == rustix::io::Errno::NODATA || e == rustix::io::Errno::NOTSUP => None,
            Err(_) => Some(Problem::CannotTell),
        }
    }

    /// [`linux_acl_writers`] on the list's bytes: a version 2 header, then
    /// entries of (tag u16, perm u16, id u32), little-endian.
    #[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
    pub(crate) fn acl_writers(
        bytes: &[u8],
        me: u32,
        group_only_me: &dyn Fn(u32) -> Option<bool>,
    ) -> Option<Problem> {
        const USER: u16 = 0x02;
        const GROUP: u16 = 0x08;
        const MASK: u16 = 0x10;
        const WRITE: u16 = 0x02;
        let (Some(head), Some(rest)) = (bytes.get(..4), bytes.get(4..)) else {
            return Some(Problem::CannotTell);
        };
        if head != 2u32.to_le_bytes() || !rest.len().is_multiple_of(8) {
            return Some(Problem::CannotTell);
        }
        let entries: Vec<(u16, u16, u32)> = rest
            .as_chunks::<8>()
            .0
            .iter()
            .map(|e| {
                (
                    u16::from_le_bytes([e[0], e[1]]),
                    u16::from_le_bytes([e[2], e[3]]),
                    u32::from_le_bytes([e[4], e[5], e[6], e[7]]),
                )
            })
            .collect();
        // Without a mask entry (a minimal list) no named entry exists.
        let mask_writes = entries
            .iter()
            .find(|(tag, _, _)| *tag == MASK)
            .is_none_or(|(_, perm, _)| perm & WRITE != 0);
        if !mask_writes {
            return None;
        }
        let mut worst = None;
        for (tag, perm, id) in entries {
            if perm & WRITE == 0 {
                continue;
            }
            let p = match tag {
                USER if id != me => Some(Problem::Group),
                GROUP => match group_only_me(id) {
                    Some(true) => None,
                    Some(false) => Some(Problem::Group),
                    None => Some(Problem::CannotTell),
                },
                _ => None,
            };
            worst = match (worst, p) {
                (Some(Problem::Group), _) | (_, Some(Problem::Group)) => Some(Problem::Group),
                (a, b) => a.or(b),
            };
        }
        worst
    }

    /// Whether `path` is on a network or FUSE volume, where owners and
    /// rights may not be what the server enforces.
    pub(crate) fn on_network_volume(path: &Path) -> Option<bool> {
        let s = rustix::fs::statfs(path).ok()?;
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            let name: Vec<u8> = s
                .f_fstypename
                .iter()
                .take_while(|c| **c != 0)
                .map(|c| c.to_ne_bytes()[0])
                .collect();
            let name = String::from_utf8_lossy(&name).to_ascii_lowercase();
            Some(
                ["nfs", "smbfs", "afpfs", "webdav", "cifs", "ftp"].contains(&name.as_str())
                    || name.contains("fuse"),
            )
        }
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        {
            const NETWORK: &[u64] = &[
                0x6969,      // NFS
                0x517B,      // SMB
                0xFF53_4D42, // CIFS
                0xFE53_4D42, // SMB2
                0x6573_5546, // FUSE
                0x0102_1997, // 9P
                0x5346_414F, // AFS
                0x0BD0_0BD0, // Lustre
                0x0057_AC6E, // Coda
                0x7375_7245, // Coda (old)
            ];
            // The magic number as its 32 bits (the field is signed, and as
            // wide as a long, on some targets).
            #[allow(
                clippy::unnecessary_cast,
                clippy::cast_sign_loss,
                clippy::cast_possible_truncation,
                clippy::cast_possible_wrap
            )]
            let t = u64::from(s.f_type as i64 as u32);
            Some(NETWORK.contains(&t))
        }
    }
}

/// Windows rules: owner, and the access list read as `icacls /save`
/// writes it (SDDL). Pure functions, tested on every platform.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) mod windows {
    #[cfg(windows)]
    use std::path::Path;

    use super::Problem;
    #[cfg(windows)]
    use super::{Checker, Host as _, Role};

    /// `TrustedInstaller`'s SID.
    pub const TRUSTED_INSTALLER: &str =
        "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

    /// The owners that may own anything on the way: this account, SYSTEM,
    /// Administrators, `TrustedInstaller`.
    #[must_use]
    pub fn owner_ok(owner: &str, me: &str) -> bool {
        owner.eq_ignore_ascii_case(me)
            || ["S-1-5-18", "S-1-5-32-544", TRUSTED_INSTALLER]
                .iter()
                .any(|s| owner.eq_ignore_ascii_case(s))
    }

    /// Accounts whose rights are as good as this account's own: SYSTEM,
    /// Administrators, `TrustedInstaller`, the creator owner and owner
    /// rights (the owner is checked apart), and `me`.
    fn trusted(sid: &str, me: &str) -> bool {
        [
            "SY",
            "BA",
            "CO",
            "OW",
            "S-1-5-18",
            "S-1-5-32-544",
            "S-1-3-0",
            "S-1-3-4",
            TRUSTED_INSTALLER,
        ]
        .iter()
        .any(|s| sid.eq_ignore_ascii_case(s))
            // `me` as its SID, or as the alias SDDL writes for a service
            // account (NETWORK SERVICE as `NS`, LOCAL SERVICE as `LS`): the
            // one rule `neutral_path` reads lists with.
            || crate::neutral_path::is_me(sid, me)
            || is_builtin_administrator_alias(sid, me)
    }

    /// `LA`, the alias `icacls /save` writes for the built-in Administrator
    /// (RID 500) in place of its SID (#1383: a renamed built-in
    /// Administrator's own folder lists it so), when `me` is a RID-500
    /// account. Whichever machine's or domain's it names, that account is
    /// a member of Administrators (a domain's of Domain Admins, which is),
    /// who are trusted here anyway; so for this check it is not another
    /// account. Not for any other `me`, and not in the data-folder check
    /// (`neutral_path::is_me`), which stays as it was (#1362).
    fn is_builtin_administrator_alias(sid: &str, me: &str) -> bool {
        sid == "LA" && me.starts_with("S-1-5-21-") && me.ends_with("-500")
    }

    /// Accounts that stand for everyone who can sign in.
    fn everyone(sid: &str) -> bool {
        [
            "WD",
            "S-1-1-0", // Everyone
            "AU",
            "S-1-5-11", // Authenticated Users
            "BU",
            "S-1-5-32-545", // Users
            "IU",
            "S-1-5-4", // Interactive
            "AN",
            "S-1-5-7", // Anonymous
            "NU",
            "S-1-5-2", // Network
            "BG",
            "S-1-5-32-546", // Guests
            "AC",
            "S-1-15-2-1", // All application packages
            "S-1-15-2-2", // All restricted application packages
            "DU",
            "DG", // Domain users, domain guests
        ]
        .iter()
        .any(|s| sid.eq_ignore_ascii_case(s))
    }

    /// Rights that let someone write into or change a folder or file: the
    /// full rule (as `neutral_path::sddl_writable_by_others`).
    pub const WRITE: u32 = 0x2
        | 0x4
        | 0x10
        | 0x40
        | 0x100
        | 0x1_0000
        | 0x4_0000
        | 0x8_0000
        | 0x1000_0000
        | 0x4000_0000;

    /// Rights on a folder that let someone replace an entry in it: delete
    /// a child (`FILE_DELETE_CHILD`), change the folder's rights or owner
    /// (and so give themselves that), or all rights.
    pub const REPLACE_CHILD: u32 = 0x40 | 0x4_0000 | 0x8_0000 | 0x1000_0000;

    /// Rights on an entry that let someone replace or take it: delete it,
    /// change its rights or its owner, or all rights.
    pub const REPLACE_SELF: u32 = 0x1_0000 | 0x4_0000 | 0x8_0000 | 0x1000_0000;

    /// The mask of an SDDL rights field: hex, or two-letter codes.
    /// `None` for anything not known (then refused, fail closed).
    #[must_use]
    pub fn rights_mask(rights: &str) -> Option<u32> {
        if let Some(hex) = rights
            .strip_prefix("0x")
            .or_else(|| rights.strip_prefix("0X"))
        {
            return u32::from_str_radix(hex, 16).ok();
        }
        if rights.is_empty() || !rights.len().is_multiple_of(2) {
            return None;
        }
        let mut m = 0u32;
        for t in rights.as_bytes().chunks(2) {
            m |= match std::str::from_utf8(t).ok()? {
                "GA" => 0x1000_0000,
                "GR" => 0x8000_0000,
                "GW" => 0x4000_0000,
                "GX" => 0x2000_0000,
                "RC" => 0x2_0000,
                "SD" => 0x1_0000,
                "WD" => 0x4_0000,
                "WO" => 0x8_0000,
                "RP" => 0x10,
                "WP" => 0x20,
                "CC" => 0x1,
                "DC" => 0x2,
                "LC" => 0x4,
                "SW" => 0x8,
                "LO" => 0x80,
                "DT" => 0x40,
                "CR" => 0x100,
                "FA" => 0x1F_01FF,
                "FR" => 0x12_0089,
                "FW" => 0x12_0116,
                "FX" => 0x12_00A0,
                _ => return None,
            };
        }
        Some(m)
    }

    /// Which entries of a DACL count.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Applies {
        /// Only entries on the object itself (an inherit-only entry is not).
        OnSelf,
        /// Entries on the object and those its children inherit: for a
        /// folder whose contents are not walked.
        SelfAndChildren,
    }

    /// Who besides the trusted accounts and `me` holds any of `mask` in
    /// the DACL `sddl` (the `D:` part `icacls /save` writes). `None`: no
    /// one. The worst found otherwise: [`Problem::Anyone`] for an account
    /// that stands for everyone, [`Problem::Group`] for any other.
    /// Fails closed ([`Problem::CannotTell`]): no DACL, a DACL cut short or
    /// holding something that is not an entry, an entry of another shape
    /// (object, conditional, too few fields), unknown rights. A null DACL
    /// (`D:NO_ACCESS_CONTROL`) gives everyone everything: `Anyone`. Deny,
    /// audit and label entries grant nothing and are skipped. A
    /// well-formed S part after the last entry is cut off first
    /// ([`crate::neutral_path::without_sacl`], the one reader of it, which
    /// the "Keep sharing" check uses too); one that is not is "cannot tell".
    #[must_use]
    pub fn others_hold(sddl: &str, me: &str, mask: u32, applies: Applies) -> Option<Problem> {
        const SKIPPED_TYPES: &[&str] = &["D", "OD", "XD", "AU", "OU", "XU", "AL", "ML"];
        let Some(i) = sddl.find("D:") else {
            return Some(Problem::CannotTell);
        };
        // The S part (a SACL, as `icacls /save` writes for `C:\`'s
        // integrity label) is cut off before any entry is read: only a
        // well-formed one, and nothing in it counts as a right.
        let dacl = crate::neutral_path::without_sacl(&sddl[i + 2..]);
        if dacl.starts_with("NO_ACCESS_CONTROL") {
            return Some(Problem::Anyone);
        }
        let Some(first) = dacl.find('(') else {
            return Some(Problem::CannotTell);
        };
        // Every entry is read, also after one that can't be: "can't tell"
        // never hides a worse finding (anyone, then another account).
        let rank = |p: Problem| match p {
            Problem::Anyone => 3,
            Problem::Group => 2,
            _ => 1,
        };
        let mut worst: Option<Problem> = None;
        let mut keep = |p: Problem| {
            if worst.is_none_or(|w| rank(p) > rank(w)) {
                worst = Some(p);
            }
        };
        if dacl.matches('(').count() != dacl.matches(')').count() {
            keep(Problem::CannotTell);
        }
        // Only the DACL's flags (`P`, `AI`, `AR`) may come before the first entry.
        if !dacl[..first]
            .chars()
            .all(|c| matches!(c, 'P' | 'A' | 'I' | 'R'))
        {
            keep(Problem::CannotTell);
        }
        let pieces: Vec<&str> = dacl[first..].split(')').collect();
        let (tail, entries) = pieces.split_last().unwrap_or((&"", &[]));
        let tail = tail.trim();
        // An entry cut off at the end is read as far as it goes; anything
        // else after the last entry (also an S part that is not
        // well-formed) is not read.
        let mut aces: Vec<&str> = entries.iter().map(|a| a.trim()).collect();
        if tail.starts_with('(') {
            keep(Problem::CannotTell);
            aces.push(tail);
        } else if !tail.is_empty() {
            keep(Problem::CannotTell);
        }
        for piece in aces {
            let Some(ace) = piece.strip_prefix('(') else {
                keep(Problem::CannotTell);
                continue;
            };
            let f: Vec<&str> = ace.split(';').collect();
            if SKIPPED_TYPES.contains(&f[0]) {
                continue;
            }
            if f[0] != "A" || f.len() < 6 {
                keep(Problem::CannotTell);
                continue;
            }
            // Flags are two-letter codes (`OI`, `CI`, `IO`, `ID`, ...).
            let flags = f[1];
            if !flags.len().is_multiple_of(2) {
                keep(Problem::CannotTell);
                continue;
            }
            let inherit_only = flags.as_bytes().chunks(2).any(|c| c == b"IO");
            if applies == Applies::OnSelf && inherit_only {
                continue;
            }
            let (rights, sid) = (f[2], f[5].trim());
            if rights.is_empty() || sid.is_empty() {
                keep(Problem::CannotTell);
                continue;
            }
            let Some(m) = rights_mask(rights) else {
                keep(Problem::CannotTell);
                continue;
            };
            if m & mask == 0 || trusted(sid, me) {
                continue;
            }
            keep(if everyone(sid) {
                Problem::Anyone
            } else {
                Problem::Group
            });
        }
        worst
    }

    /// The full rule for an entry whose contents are not walked (the file,
    /// its folder, the environment and install folders): no other account
    /// may write to it or into it, change it, or (for a folder) pass such
    /// a right down to what is in it.
    #[must_use]
    pub fn leaf(sddl: &str, me: &str, folder: bool) -> Option<Problem> {
        let applies = if folder {
            Applies::SelfAndChildren
        } else {
            Applies::OnSelf
        };
        others_hold(sddl, me, WRITE, applies)
    }

    /// The narrow rule for a folder above those, and the next entry down
    /// in it: can another account replace that entry? Delete a child on the
    /// folder (its own entries, not inherit-only ones: `C:\`'s
    /// "Authenticated Users: create folders" and its inherit-only Modify
    /// do not count for `C:\` itself), or delete, change the rights or the
    /// owner of the entry (read from the entry's own DACL, inherited
    /// entries included). Creating new entries does not count.
    #[must_use]
    pub fn replaceable(folder_sddl: &str, entry_sddl: &str, me: &str) -> Option<Problem> {
        let a = others_hold(folder_sddl, me, REPLACE_CHILD, Applies::OnSelf);
        let b = others_hold(entry_sddl, me, REPLACE_SELF, Applies::OnSelf);
        // The worse of the two: anyone, then another account, then "can't
        // tell".
        match (a, b) {
            (Some(Problem::Anyone), _) | (_, Some(Problem::Anyone)) => Some(Problem::Anyone),
            (Some(Problem::Group), _) | (_, Some(Problem::Group)) => Some(Problem::Group),
            (Some(p), _) | (_, Some(p)) => Some(p),
            (None, None) => None,
        }
    }

    /// What the owner and the DACL of one entry of a chain said, as the host
    /// gave them (an error: could not be read).
    pub type Read = (Result<String, String>, Result<String, String>);

    /// The findings for a chain of entries, the entry itself first and each
    /// folder above it after (`C:\` last), each as (owner, DACL): the owner
    /// of each must be a trusted one; the full rule for the entry itself
    /// when `leaf_rule` (and, for a file, its folder); the narrow rule for
    /// each folder above and the next entry down. Each finding is
    /// (index of the entry it is about, problem). An owner or access list
    /// that can't be read is "cannot tell". Pure: tested on every system.
    #[must_use]
    pub fn judge_chain(
        entries: &[Read],
        me: &str,
        leaf_rule: bool,
        is_file: bool,
    ) -> Vec<(usize, Problem)> {
        let mut out = Vec::new();
        let mut below: Option<(&str, usize)> = None;
        for (i, (owner, sddl)) in entries.iter().enumerate() {
            match owner {
                Ok(o) if owner_ok(o, me) => {}
                Ok(_) => out.push((i, Problem::OtherAccount)),
                Err(_) => out.push((i, Problem::CannotTell)),
            }
            let Ok(sddl) = sddl else {
                out.push((i, Problem::CannotTell));
                below = None;
                continue;
            };
            let full = leaf_rule && (i == 0 || (i == 1 && is_file));
            if full && let Some(pr) = leaf(sddl, me, !(i == 0 && is_file)) {
                out.push((i, pr));
            }
            if let Some((child_sddl, child)) = below
                && let Some(pr) = replaceable(sddl, child_sddl, me)
            {
                out.push((child, pr));
            }
            below = Some((sddl, i));
        }
        out
    }

    /// The checks of a real path on Windows ([`judge_chain`] over the owner
    /// and DACL of the path and every folder above it). An access list that
    /// can't be read, or whose accounts can't be read as SIDs, is "cannot
    /// tell".
    #[cfg(windows)]
    pub(super) fn chain(c: &mut Checker<'_, '_>, real: &Path, role: Role, leaf_rule: bool) {
        let Some(me) = c.me.clone() else {
            c.report.add(Problem::CannotTell, role, real);
            return;
        };
        let plain = crate::runtime::hermes::profile::without_verbatim(real);
        let entries: Vec<&Path> = plain.ancestors().collect();
        let rows: Vec<Read> = entries
            .iter()
            .map(|p| (c.host.owner_sid(p), c.host.dacl(p)))
            .collect();
        for (i, pr) in judge_chain(&rows, &me, leaf_rule, plain.is_file()) {
            c.report.add(pr, role, entries[i]);
        }
    }
}

/// Finding where a Python launcher's code comes from, by reading.
mod python {
    use std::path::{Path, PathBuf};

    use super::Host;

    /// The most `.pth` files read in one `site-packages`; more is "cannot
    /// tell".
    const MAX_PTH_FILES: usize = 200;
    /// The most bytes of a `.pth` file, or of a module an `import` line of
    /// one names; more is "cannot tell".
    const MAX_PTH_BYTES: u64 = 1024 * 1024;

    /// What was found.
    #[derive(Debug, Default)]
    pub(super) struct Found {
        /// The `#!` interpreter.
        pub interpreter: Option<PathBuf>,
        /// The environments: the launcher's (by place) and its
        /// interpreter's, when that is another.
        pub venvs: Vec<PathBuf>,
        /// Each environment's base interpreter folder (`home`).
        pub base_homes: Vec<PathBuf>,
        /// The base interpreter's library folders (`<prefix>/lib`, each
        /// `python*` in it, `Lib` on Windows): checked, not walked.
        pub base_libs: Vec<PathBuf>,
        /// Folders on `sys.path` from `.pth` files and editable finders.
        pub install_dirs: Vec<PathBuf>,
        /// Files on `sys.path` (`.egg`, `.zip`) and the finder modules.
        pub install_files: Vec<PathBuf>,
        /// Paths named that do not exist yet: whoever may create them could
        /// plant code, so the deepest folder of each that exists is checked.
        pub missing: Vec<PathBuf>,
        /// What can't be followed by reading.
        pub cannot_tell: Vec<PathBuf>,
        /// A program that is not a regular executable file, or is a kind
        /// whose loaded code can't be told by reading.
        pub cannot_tell_program: Vec<PathBuf>,
        /// Install folders or files whose contents can't be told by reading.
        pub cannot_tell_installs: Vec<PathBuf>,
        /// When the entry walk passes [`MAX_WALK_ENTRIES`], report
        /// [`Problem::TooLarge`] (an npm tree) rather than `Unfinished`.
        pub entry_limit_is_too_large: bool,
        /// Windows: the launcher in its environment (`venv\Scripts\<name>`)
        /// that the launcher given is a byte-for-byte copy of
        /// ([`copied_launcher`]).
        pub launcher_original: Option<PathBuf>,
    }

    /// The most bytes of a launcher and its original compared
    /// ([`copied_launcher`]); bigger is "can't tell".
    const MAX_LAUNCHER_BYTES: u64 = 16 * 1024 * 1024;
    /// The longest the comparison may take; longer is "can't tell".
    const MAX_LAUNCHER_COMPARE: std::time::Duration = std::time::Duration::from_secs(2);

    /// Windows (#1342): `install-hermes.sh` puts a COPY of the
    /// environment's launcher at `<prefix>\bin\hermes.exe` (a link needs
    /// privileges there), and the app's own example names that path. When
    /// the launcher's folder is in no environment, `<folder above>\venv` is
    /// taken as its environment only if it holds `pyvenv.cfg`, is not
    /// relocatable (a relocatable launcher finds Python beside itself, so
    /// a copy elsewhere would run another), and `venv\Scripts\<same name>`
    /// is the same file, byte for byte: then the copy runs what the
    /// original runs, and as much is known as when the original is chosen.
    /// Nothing is followed on the way (no link, no reparse point), the
    /// files are compared within [`MAX_LAUNCHER_BYTES`] and
    /// [`MAX_LAUNCHER_COMPARE`], and anything else (a read error, a
    /// difference) gives `None`: "can't tell", as before. Returns the
    /// environment and the original.
    pub(super) fn copied_launcher(launcher: &Path) -> Option<(PathBuf, PathBuf)> {
        let name = launcher.file_name()?;
        let venv = launcher.parent()?.parent()?.join("venv");
        let plain_dir =
            |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_dir());
        let plain_file = |p: &Path| {
            std::fs::symlink_metadata(p)
                .ok()
                .filter(|m| m.file_type().is_file() && m.len() <= MAX_LAUNCHER_BYTES)
        };
        if !plain_dir(&venv) || !plain_dir(&venv.join("Scripts")) {
            return None;
        }
        let cfg = venv.join("pyvenv.cfg");
        plain_file(&cfg)?;
        let text = std::fs::read_to_string(&cfg).ok()?;
        // Any `relocatable` line that is not plainly false refuses (uv and
        // `site.py` let the last line win, in any case of the key; this
        // reads every line, so no order or spelling hides a `true`).
        let relocatable = text.lines().any(|l| {
            l.split_once('=').is_some_and(|(k, v)| {
                k.trim().eq_ignore_ascii_case("relocatable")
                    && !v.trim().eq_ignore_ascii_case("false")
            })
        });
        if relocatable {
            return None;
        }
        let original = venv.join("Scripts").join(name);
        let (a, b) = (plain_file(launcher)?, plain_file(&original)?);
        if a.len() != b.len() || !same_bytes(launcher, &original, a.len()) {
            return None;
        }
        Some((venv, original))
    }

    /// Whether files `a` and `b` (each `len` bytes) hold the same bytes,
    /// read in pieces, opened without following a link or reparse point,
    /// within [`MAX_LAUNCHER_COMPARE`].
    fn same_bytes(a: &Path, b: &Path, len: u64) -> bool {
        use std::io::Read as _;
        let open = |p: &Path| {
            let mut o = std::fs::OpenOptions::new();
            o.read(true);
            #[cfg(windows)]
            {
                // FILE_FLAG_OPEN_REPARSE_POINT.
                std::os::windows::fs::OpenOptionsExt::custom_flags(&mut o, 0x0020_0000);
            }
            #[cfg(unix)]
            {
                std::os::unix::fs::OpenOptionsExt::custom_flags(&mut o, libc::O_NOFOLLOW);
            }
            o.open(p).ok().filter(|f| {
                f.metadata()
                    .is_ok_and(|m| m.file_type().is_file() && m.len() == len)
            })
        };
        let (Some(mut fa), Some(mut fb)) = (open(a), open(b)) else {
            return false;
        };
        let started = std::time::Instant::now();
        let (mut ba, mut bb) = (vec![0u8; 64 * 1024], vec![0u8; 64 * 1024]);
        let mut left = len;
        while left > 0 {
            if started.elapsed() > MAX_LAUNCHER_COMPARE {
                return false;
            }
            let n = usize::try_from(left.min(64 * 1024)).unwrap_or(64 * 1024);
            if fa.read_exact(&mut ba[..n]).is_err()
                || fb.read_exact(&mut bb[..n]).is_err()
                || ba[..n] != bb[..n]
            {
                return false;
            }
            left -= n as u64;
        }
        // Nothing more in either: the length did not grow meanwhile.
        let mut one = [0u8; 1];
        matches!(fa.read(&mut one), Ok(0)) && matches!(fb.read(&mut one), Ok(0))
    }

    /// What `bin` loads, read as on Windows when `windows` (a launcher
    /// copied out of its environment is recognised, [`copied_launcher`]).
    pub(super) fn discover_as(bin: &Path, host: &dyn Host, windows: bool) -> Found {
        let mut f = Found::default();
        let Ok(real) = super::resolve_traced(bin).map(|t| t.real) else {
            return f;
        };
        // The environment by place: the folder above the launcher's (`bin`,
        // `Scripts`) when it holds `pyvenv.cfg`.
        if let Some(v) = real.parent().and_then(Path::parent)
            && v.join("pyvenv.cfg").is_file()
        {
            f.venvs.push(v.to_path_buf());
        }
        if !windows && let Interp::Path(p) = interpreter(&real, host) {
            // Python takes its environment from its interpreter's place:
            // that one too, when it is another.
            if let Ok(v) = super::resolve_traced_parent_venv(&p)
                && !f.venvs.contains(&v)
            {
                f.venvs.push(v);
            }
            f.interpreter = Some(p);
        }
        if windows
            && f.venvs.is_empty()
            && let Some((venv, original)) = copied_launcher(&real)
        {
            f.venvs.push(venv);
            f.launcher_original = Some(original);
        }
        // A launcher with no environment (a wrapper script, a `hermes.exe`
        // copied anywhere else or changed, a `.cmd`, a system or conda
        // install): what it loads can't be found by reading.
        if f.venvs.is_empty() {
            f.cannot_tell.push(real);
            return f;
        }
        for v in f.venvs.clone() {
            let cfg = v.join("pyvenv.cfg");
            let Ok(text) = std::fs::read_to_string(&cfg) else {
                f.cannot_tell.push(cfg);
                continue;
            };
            if setting(&text, "include-system-site-packages")
                .is_some_and(|s| s.eq_ignore_ascii_case("true"))
            {
                // The base interpreter's own packages are on its path.
                f.cannot_tell.push(cfg.clone());
            }
            if let Some(home) = setting(&text, "home").map(PathBuf::from)
                && home.is_absolute()
            {
                if let Some(prefix) = home.parent() {
                    base_libs(prefix, &mut f.base_libs);
                }
                f.base_homes.push(home);
            }
            for sp in site_packages(&v) {
                read_site_packages(&sp, &mut f);
            }
        }
        for list in [
            &mut f.install_dirs,
            &mut f.install_files,
            &mut f.missing,
            &mut f.base_libs,
        ] {
            list.sort();
            list.dedup();
        }
        f
    }

    /// The base interpreter's library folders under `prefix`: `lib` (or
    /// `Lib`) and each `python*` in it (its standard library, `lib-dynload`
    /// inside, and where `pythonXY.zip` would be).
    fn base_libs(prefix: &Path, out: &mut Vec<PathBuf>) {
        for lib in ["lib", "Lib"] {
            let l = prefix.join(lib);
            if !l.is_dir() {
                continue;
            }
            out.push(l.clone());
            if let Ok(rd) = std::fs::read_dir(&l) {
                out.extend(rd.flatten().map(|e| e.path()).filter(|p| {
                    p.is_dir()
                        && p.file_name()
                            .is_some_and(|n| n.to_string_lossy().starts_with("python"))
                }));
            }
        }
    }

    /// A `key = value` of `pyvenv.cfg`.
    fn setting(text: &str, key: &str) -> Option<String> {
        text.lines().find_map(|l| {
            let (k, v) = l.split_once('=')?;
            (k.trim() == key).then(|| v.trim().to_owned())
        })
    }

    pub(super) enum Interp {
        /// Not a script (a compiled program).
        None,
        Path(PathBuf),
        /// A `#!` line that can't be followed by reading.
        Unknown,
    }

    /// The interpreter a script's first line names: an absolute path;
    /// `/usr/bin/env <name>` looked up on the system `PATH` the program is
    /// run with (as it would be); pip's `/bin/sh` trampoline (`'''exec'
    /// "<python>" "$0" "$@"`) read from its second line.
    pub(super) fn interpreter(file: &Path, host: &dyn Host) -> Interp {
        use std::io::Read as _;
        let mut head = Vec::new();
        let Ok(f) = std::fs::File::open(file) else {
            return Interp::Unknown;
        };
        if f.take(4096).read_to_end(&mut head).is_err() {
            return Interp::Unknown;
        }
        if !head.starts_with(b"#!") {
            return Interp::None;
        }
        let text = String::from_utf8_lossy(&head);
        let mut lines = text.lines();
        let first = lines.next().unwrap_or("")[2..].trim();
        let mut words = first.split_whitespace();
        let Some(prog) = words.next() else {
            return Interp::Unknown;
        };
        let prog = Path::new(prog);
        if !prog.is_absolute() {
            return Interp::Unknown;
        }
        if prog.file_name().is_some_and(|n| n == "env") {
            let rest: Vec<&str> = words.collect();
            // `env NAME` only: options (`-S`, `-i`) and settings are not read.
            let [name] = rest.as_slice() else {
                return Interp::Unknown;
            };
            if name.starts_with('-') || name.contains('=') || name.contains('/') {
                return Interp::Unknown;
            }
            return host
                .system_path()
                .iter()
                .map(|d| d.join(name))
                .find(|p| p.is_file())
                .map_or(Interp::Unknown, Interp::Path);
        }
        if prog == Path::new("/bin/sh")
            && let Some(second) = lines.next()
            && let Some(rest) = second.trim().strip_prefix("'''exec' \"")
            && let Some((p, _)) = rest.split_once('"')
        {
            let p = Path::new(p);
            return if p.is_absolute() {
                Interp::Path(p.to_path_buf())
            } else {
                Interp::Unknown
            };
        }
        Interp::Path(prog.to_path_buf())
    }

    /// The environment's `site-packages` folders: `lib/python*/site-packages`
    /// (and `lib64`), or `Lib/site-packages` on Windows.
    pub(super) fn site_packages(venv: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let win = venv.join("Lib").join("site-packages");
        if win.is_dir() {
            out.push(win);
        }
        for lib in ["lib", "lib64"] {
            if let Ok(rd) = std::fs::read_dir(venv.join(lib)) {
                for e in rd.flatten() {
                    let sp = e.path().join("site-packages");
                    if e.file_name().to_string_lossy().starts_with("python") && sp.is_dir() {
                        out.push(sp);
                    }
                }
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// A text file of at most [`MAX_PTH_BYTES`], as UTF-8 (a BOM dropped),
    /// or `None`.
    fn read_text(p: &Path) -> Option<String> {
        if std::fs::metadata(p).ok()?.len() > MAX_PTH_BYTES {
            return None;
        }
        let bytes = std::fs::read(p).ok()?;
        let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
        String::from_utf8(bytes.to_vec()).ok()
    }

    /// What `sp`'s `.pth` files put on `sys.path`, as Python's `site` module
    /// reads them: a line starting with `#` is skipped; a line starting
    /// with `import ` or `import` and a tab is code, never run here: the modules
    /// it imports from `sp` are read as text for the absolute paths quoted
    /// in them (an editable install's finder: setuptools' `MAPPING`,
    /// hatchling's `map_module`); any other line, its trailing whitespace
    /// dropped, is a path relative to `sp`. A folder there is walked, a
    /// file (`.egg`, `.zip`) checked, a path that does not exist checked
    /// where it would be made. A file that can't be read or is too large,
    /// or more `.pth` files than [`MAX_PTH_FILES`]: "cannot tell".
    pub(super) fn read_site_packages(sp: &Path, f: &mut Found) {
        let Ok(rd) = std::fs::read_dir(sp) else {
            f.cannot_tell.push(sp.to_path_buf());
            return;
        };
        let mut pths: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "pth"))
            .collect();
        pths.sort();
        if pths.len() > MAX_PTH_FILES {
            f.cannot_tell.push(sp.to_path_buf());
            return;
        }
        for p in pths {
            let Some(text) = read_text(&p) else {
                f.cannot_tell.push(p);
                continue;
            };
            for line in text.lines() {
                if line.starts_with('#') {
                    continue;
                }
                if line.starts_with("import ") || line.starts_with("import\t") {
                    for m in imported(line) {
                        let module = sp.join(format!("{m}.py"));
                        if !module.is_file() {
                            continue;
                        }
                        f.install_files.push(module.clone());
                        let Some(code) = read_text(&module) else {
                            f.cannot_tell.push(module);
                            continue;
                        };
                        for s in code.lines().flat_map(quoted) {
                            place(Path::new(&s), true, f);
                        }
                    }
                    continue;
                }
                let line = line.trim_end();
                if line.is_empty() {
                    continue;
                }
                place(&sp.join(line), false, f);
            }
        }
    }

    /// Where `p` goes: a folder, a file, or (when `absolute_only` and it is
    /// not absolute) nowhere; a path that does not exist is checked where
    /// it would be made. For a finder (`absolute_only`) a module file's
    /// folder is walked.
    fn place(p: &Path, absolute_only: bool, f: &mut Found) {
        if absolute_only && !p.is_absolute() {
            return;
        }
        if p.is_dir() {
            f.install_dirs.push(p.to_path_buf());
        } else if p.is_file() {
            if absolute_only {
                if let Some(d) = p.parent() {
                    f.install_dirs.push(d.to_path_buf());
                }
            } else {
                f.install_files.push(p.to_path_buf());
            }
        } else {
            f.missing.push(p.to_path_buf());
        }
    }

    /// The module names an `import a, b.c; ...` line imports (top-level
    /// names only, up to the first `;`).
    pub(super) fn imported(line: &str) -> Vec<String> {
        let stmt = line.split(';').next().unwrap_or("");
        let Some(names) = stmt.trim_start().strip_prefix("import") else {
            return Vec::new();
        };
        names
            .split(',')
            .filter_map(|n| n.split_whitespace().next())
            .map(|n| n.split('.').next().unwrap_or(n).to_owned())
            .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_alphanumeric() || c == '_'))
            .collect()
    }

    /// The strings quoted with `'` or `"` in a line of Python, with `\\`,
    /// `\'` and `\"` read as the character they stand for (setuptools
    /// writes Windows paths as `'C:\\Users\\...'`); a string with any other
    /// escape is skipped.
    pub(super) fn quoted(line: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut chars = line.chars();
        while let Some(c) = chars.next() {
            if c == '\'' || c == '"' {
                let mut s = String::new();
                let mut ok = true;
                loop {
                    match chars.next() {
                        Some(d) if d == c => break,
                        Some('\\') => match chars.next() {
                            Some(e @ ('\\' | '\'' | '"')) => s.push(e),
                            Some(_) => ok = false,
                            None => {
                                ok = false;
                                break;
                            }
                        },
                        Some(d) => s.push(d),
                        None => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    out.push(s);
                }
            }
        }
        out
    }
}

/// The environment an interpreter sits in, when it is one's `bin/python`
/// (the folder above its folder, holding `pyvenv.cfg`).
fn resolve_traced_parent_venv(interp: &Path) -> std::io::Result<PathBuf> {
    let v = interp
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| std::io::Error::other("no folder"))?;
    if v.join("pyvenv.cfg").is_file() {
        Ok(v.to_path_buf())
    } else {
        Err(std::io::Error::other("not an environment"))
    }
}

#[cfg(test)]
mod tests;
