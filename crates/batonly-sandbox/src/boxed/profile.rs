//! Production macOS `sandbox-exec` profiles for boxed agents.
//!
//! A boxed agent runs behind the [`BoxLauncher`] interface with macOS Seatbelt
//! (`sandbox-exec`) as the outer boundary. This module renders the two
//! production profiles, one for Claude Code and one for Codex, from the
//! request's concrete paths and the one loopback gate port. The profile
//! denies everything by default, then allows only:
//!
//! - the agent program and the system runtime and shell tools it needs;
//! - read/write access to the one friend folder, that friend's own settings
//!   home and the sharing sign-in folder;
//! - read-only access to the switched-on skills folder (writes there stay
//!   explicitly denied even when it sits inside the settings home);
//! - one outbound loopback port only: the local network gate's port. DNS,
//!   the home network, inbound connections, other localhost ports, Unix
//!   sockets and every other network operation stay denied;
//! - the narrow trial allow rules verified on macOS: reading the root
//!   directory's names (`(literal "/")`), metadata-only `stat` of `/var`,
//!   `/opt`, `/Library` and `/Library/Developer` (plus `/etc` for Codex
//!   only), read access to the two `/private/var/select` symlinks and to the
//!   system CA certificate `/private/etc/ssl/cert.pem`.
//!
//! The profile also explicitly denies the real settings and sign-in folders
//! under the owner's home, preference daemon domains (apps may store tokens
//! in `UserDefaults`), Keychain/Security Mach services, DNS services,
//! clipboard/pasteboard access, app launching (`open`, `osascript`,
//! `launchctl`), `ssh`/`scp`/`sftp`, Apple Events and `LaunchServices`.
//!
//! # Terminal `ioctl` allowance (sign-in flow only)
//!
//! Interactive sign-in needs to put the inherited terminal into raw mode
//! (`tcsetattr`). Regular task runs keep terminal `ioctl` calls denied. When
//! [`ProfileRequest::sign_in_flow`] is true the profile adds
//! `(allow file-ioctl (regex #"^/dev/ttys[0-9]+$"))`. Because Seatbelt
//! cannot filter `ioctl` by request code, this grants the whole `file-ioctl`
//! operation on pseudo-terminal slave device nodes, not only terminal-mode
//! ioctls; it is path-scoped to `/dev/ttysNNN` and present only in sign-in
//! profiles. It grants no file read, file write or network capability.
//!
//! # Codex shell installer
//!
//! Codex's shell installer can put its program below `~/.codex`, which the
//! box denies along with the real Codex settings. When
//! [`ProfileRequest::codex_program_dir`] names one folder strictly below
//! `~/.codex` (for Codex only), that folder alone is allowed for reading and
//! execution; every other `~/.codex` path stays denied. Passing `~/.codex`
//! itself, a sensitive subfolder such as `sessions`, or any path outside
//! `~/.codex` is refused.
//!
//! # Fail-closed launching
//!
//! [`MacBoxLauncher::launch`] renders the profile, writes it to a private
//! session folder, and applies it with a fail-closed `sandbox-exec -f
//! <profile> /usr/bin/true` preflight before returning a session id. A
//! missing `sandbox-exec`, a non-zero preflight or a timeout refuses the
//! launch and removes the session folder. In a build or on a machine with no
//! real box backend it returns [`BoxError::NoRealBox`] and never starts an
//! agent outside a box.

mod launcher;

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

pub use launcher::{MacBoxLauncher, PreparedMacBox, SYSTEM_SANDBOX_EXEC};

use super::{BoxError, GatePort};

/// Which agent a macOS box profile is rendered for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProfileAgent {
    /// Claude Code.
    ClaudeCode,
    /// Codex.
    Codex,
}

impl ProfileAgent {
    /// Parses the agent name used by [`BoxLauncher::launch`].
    ///
    /// `"claude"` and `"claude-code"` mean Claude Code; `"codex"` means
    /// Codex. Anything else is refused with [`BoxError::Invalid`].
    ///
    /// # Errors
    ///
    /// [`BoxError::Invalid`] for an unknown agent name.
    pub fn from_launch_name(agent: &str) -> Result<Self, BoxError> {
        match agent {
            "claude" | "claude-code" => Ok(Self::ClaudeCode),
            "codex" => Ok(Self::Codex),
            _ => Err(BoxError::Invalid(format!("unknown boxed agent: {agent}"))),
        }
    }

    /// The profile's agent label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
        }
    }
}

/// Everything needed to render one production macOS box profile.
#[derive(Clone, Debug)]
pub struct ProfileRequest {
    /// The agent this box runs.
    pub agent: ProfileAgent,
    /// The one loopback port the network gate listens on.
    pub gate_port: GatePort,
    /// The friend folder the agent may read and write.
    pub friend_folder: PathBuf,
    /// This friend's separate settings home, read/write.
    pub settings_home: PathBuf,
    /// The sharing sign-in folder, read/write for token refresh.
    pub signin_folder: PathBuf,
    /// The owner's real home folder, whose settings, sign-in, Keychain and
    /// other sensitive folders are explicitly denied.
    pub real_home: PathBuf,
    /// The installed agent program path, allowed for reading and running.
    pub agent_program: PathBuf,
    /// The folder holding the switched-on skills, read-only.
    pub skills_folder: PathBuf,
    /// Probe-only: the exact own shipped binary allowed to run the hidden
    /// network-probe helper inside a probe box. `None` for ordinary task and
    /// sign-in profiles, which never allow it.
    pub probe_helper_program: Option<PathBuf>,
    /// For Codex only: the one shell-installer program folder strictly below
    /// `~/.codex` to allow. `None` allows no part of `~/.codex`.
    pub codex_program_dir: Option<PathBuf>,
    /// Whether this profile is for the interactive sign-in flow, which adds
    /// the documented path-scoped `file-ioctl` allowance for `/dev/ttysNNN`.
    pub sign_in_flow: bool,
}

/// Renders the production macOS `sandbox-exec` profile for `request`.
///
/// The returned text always starts with `(version 1)` and `(deny default)`.
/// Paths are checked to be absolute, without `.` or `..` components or
/// control characters, and the three writable folders must be separate and
/// must not contain the real home or a sensitive real-home folder.
///
/// # Errors
///
/// [`BoxError::Invalid`] when a path, the agent program, the Codex program
/// folder or the writable-folder layout is unsafe or malformed.
#[allow(clippy::too_many_lines)]
pub fn render_profile(request: &ProfileRequest) -> Result<String, BoxError> {
    validate_box_path("friend folder", &request.friend_folder)?;
    validate_box_path("settings home", &request.settings_home)?;
    validate_box_path("sharing sign-in folder", &request.signin_folder)?;
    validate_box_path("real home", &request.real_home)?;
    validate_box_path("switched-on skills folder", &request.skills_folder)?;
    validate_box_path("agent program", &request.agent_program)?;
    if let Some(helper) = &request.probe_helper_program {
        validate_box_path("probe helper program", helper)?;
        reject_inside_sensitive(&request.real_home, helper, "probe helper program")?;
        for (label, folder) in [
            ("friend folder", &request.friend_folder),
            ("settings home", &request.settings_home),
            ("sharing sign-in folder", &request.signin_folder),
            ("switched-on skills folder", &request.skills_folder),
        ] {
            if helper == folder || helper.starts_with(folder) {
                return Err(BoxError::Invalid(format!(
                    "probe helper program {} must not be inside the {label} {}",
                    helper.display(),
                    folder.display()
                )));
            }
        }
    }

    validate_write_roots(
        &request.real_home,
        &request.friend_folder,
        &request.settings_home,
    )?;
    validate_write_roots(
        &request.real_home,
        &request.friend_folder,
        &request.signin_folder,
    )?;
    validate_write_roots(
        &request.real_home,
        &request.settings_home,
        &request.signin_folder,
    )?;

    // Skills may live inside the settings home (installed for this friend),
    // but the write-deny below still keeps them read-only. They may not be a
    // write root itself or contain one.
    for write_root in [
        &request.friend_folder,
        &request.settings_home,
        &request.signin_folder,
    ] {
        if write_root.starts_with(&request.skills_folder) {
            return Err(BoxError::Invalid(format!(
                "switched-on skills folder {} must not contain a writable box folder",
                request.skills_folder.display()
            )));
        }
    }
    reject_inside_sensitive(
        &request.real_home,
        &request.skills_folder,
        "switched-on skills folder",
    )?;

    let codex_program_dir = match (&request.agent, &request.codex_program_dir) {
        (ProfileAgent::ClaudeCode, Some(_)) => {
            return Err(BoxError::Invalid(
                "codex_program_dir is only valid for Codex".into(),
            ));
        }
        (ProfileAgent::Codex, Some(dir)) => {
            validate_codex_program_dir(&request.real_home, dir)?;
            Some(dir.clone())
        }
        (_, None) => None,
    };

    let codex_root = request.real_home.join(".codex");
    let program_in_codex = request.agent_program.starts_with(&codex_root);
    let covered_in_codex = program_in_codex
        && request.agent == ProfileAgent::Codex
        && codex_program_dir
            .as_ref()
            .is_some_and(|dir| request.agent_program.starts_with(dir));
    if program_in_codex && !covered_in_codex {
        return Err(BoxError::Invalid(format!(
            "agent program {} is inside the denied real Codex settings; pass its program folder as codex_program_dir",
            request.agent_program.display()
        )));
    }
    // A Codex shell-installer program inside its explicitly named program
    // folder is allowed; every other sensitive folder still refuses it.
    if !covered_in_codex {
        reject_inside_sensitive(&request.real_home, &request.agent_program, "agent program")?;
    }

    let gate_port = request.gate_port.get();
    let friend_q = quote_path(&request.friend_folder)?;
    let settings_q = quote_path(&request.settings_home)?;
    let signin_q = quote_path(&request.signin_folder)?;
    let skills_q = quote_path(&request.skills_folder)?;
    let program_q = quote_path(&request.agent_program)?;

    // Agent program: the exact binary plus its own folder, or its package
    // folder when it is inside an npm `node_modules` tree, when that folder is
    // not inside the real Codex settings. A Codex shell-installer folder is
    // added separately only when the caller named it explicitly.
    let mut agent_exec_rules = vec![format!("    (literal {program_q})")];
    let mut agent_read_rules = vec![format!("    (literal {program_q})")];
    let agent_program_folder = agent_program_folder(&request.agent_program);
    if let Some(folder) = agent_program_folder.as_deref()
        && !folder.starts_with(&codex_root)
    {
        let folder_q = quote_path(folder)?;
        agent_exec_rules.push(format!("    (subpath {folder_q})"));
        agent_read_rules.push(format!("    (subpath {folder_q})"));
    }

    // Metadata-only ancestor stats for the user and agent paths. System
    // paths are handled by the explicit narrow trial rules below.
    let mut ancestors = BTreeSet::new();
    for path in [
        request.real_home.as_path(),
        request.friend_folder.as_path(),
        request.settings_home.as_path(),
        request.signin_folder.as_path(),
        request.skills_folder.as_path(),
        request.agent_program.as_path(),
    ]
    .into_iter()
    .chain(
        request
            .agent_program
            .parent()
            .filter(|parent| !parent.starts_with(&codex_root)),
    )
    .chain(codex_program_dir.as_deref())
    {
        add_ancestors(path, &mut ancestors);
    }
    if let Some(helper) = &request.probe_helper_program {
        add_ancestors(helper, &mut ancestors);
    }
    let mut metadata_rules = String::new();
    for path in &ancestors {
        let quoted = quote_path(path)?;
        writeln!(metadata_rules, "    (literal {quoted})").expect("writing to String cannot fail");
    }

    let mut deny_read_rules = String::new();
    for rel in [
        ".claude",
        ".codex",
        ".ssh",
        "Library/Keychains",
        "Library/Application Support/Claude",
        "Library/Application Support/Codex",
        "Desktop",
        "Documents",
        "Downloads",
    ] {
        let quoted = quote_path(&request.real_home.join(rel))?;
        writeln!(deny_read_rules, "    (subpath {quoted})").expect("writing to String cannot fail");
    }

    let mut deny_write_rules = String::new();
    for rel in [
        ".claude",
        ".codex",
        ".ssh",
        "Library/Keychains",
        "Library/LaunchAgents",
        "Library/Application Support/Claude",
        "Library/Application Support/Codex",
        "Desktop",
        "Documents",
        "Downloads",
    ] {
        let quoted = quote_path(&request.real_home.join(rel))?;
        writeln!(deny_write_rules, "    (subpath {quoted})")
            .expect("writing to String cannot fail");
    }

    let terminal_mode_rules = if request.sign_in_flow {
        r#";; Sign-in flow only: allows the whole file-ioctl operation on
;; pseudo-terminal slave devices (/dev/ttysNNN), needed so tcsetattr can put
;; the inherited tty into raw mode for keys to reach the prompt. Seatbelt
;; cannot restrict this to terminal-mode ioctl request codes alone, so this
;; path-scoped grant is broader than raw-mode control; it is included only in
;; sign-in profiles and grants no read, write or network capability. Regular
;; task profiles omit this rule.
(allow file-ioctl
    (regex #"^/dev/ttys[0-9]+$")
)"#
    } else {
        ";; Terminal ioctls stay denied: this is a task-run profile."
    };

    let codex_program_rules = match &codex_program_dir {
        Some(dir) => {
            let dir_q = quote_path(dir)?;
            format!(
                r";; Codex shell-installer program folder only; every other ~/.codex
;; path stays denied by the deny rules above.
(allow file-read*
    (subpath {dir_q})
)
(allow process-exec
    (subpath {dir_q})
)
"
            )
        }
        None => String::new(),
    };

    let agent_metadata_extra = match request.agent {
        ProfileAgent::ClaudeCode => "",
        ProfileAgent::Codex => {
            r#"
;; Codex-only trial rule: Codex stats /etc looking for /etc/codex/config.toml.
(allow file-read-metadata (literal "/etc"))
"#
        }
    };

    let probe_helper_quoted = request
        .probe_helper_program
        .as_deref()
        .map(quote_path)
        .transpose()?;
    let (probe_helper_exec_rule, probe_helper_exec_after_deny, probe_helper_read_rule) =
        match &probe_helper_quoted {
            Some(helper_q) => (
                format!("    (literal {helper_q})"),
                format!("(allow process-exec\n    (literal {helper_q})\n)"),
                format!("    (literal {helper_q})"),
            ),
            None => (String::new(), String::new(), String::new()),
        };
    // The production app bundle lives under /Applications, which the profile
    // denies for process execution as an app-launcher safeguard. A probe-only
    // helper is the one exact binary exempted from that denial; every other
    // program under /Applications stays denied, and ordinary task profiles
    // keep the unmodified subpath denial.
    let applications_deny_rules = match &probe_helper_quoted {
        Some(helper_q) => format!(
            "    (require-all\n        (subpath \"/Applications\")\n        (require-not (literal {helper_q}))\n    )\n    (require-all\n        (subpath \"/System/Applications\")\n        (require-not (literal {helper_q}))\n    )"
        ),
        None => {
            "    (subpath \"/Applications\")\n    (subpath \"/System/Applications\")".to_owned()
        }
    };

    let profile = format!(
        r#";; Batonly box: production {agent_name} profile (macOS sandbox-exec / Seatbelt)
;;
;; DEFAULT: DENY EVERYTHING. This outer box is the boundary; the agent's own
;; sandbox and permission prompts are OFF inside this profile.
;;
;; The profile allows only the one friend folder, this friend's separate
;; settings home and the sharing sign-in folder read/write; switched-on
;; skills read-only; the agent program and system tools; the narrow trial
;; rules below; and outbound loopback TCP to the one gate port only.
;;
(version 1)
(deny default)

;; Processes: ordinary tools may run, app launchers and remote access may not.
(allow process-fork)
(allow process-exec
    (subpath "/bin")
    (subpath "/sbin")
    (subpath "/usr/bin")
    (subpath "/usr/sbin")
    (subpath "/usr/libexec")
    (subpath "/usr/local/bin")
    (subpath "/opt/homebrew/bin")
    (subpath "/Library/Developer/CommandLineTools")
    (subpath "/Library/Frameworks/Python.framework")
{agent_exec_rules}
{probe_helper_exec_rule}
)
(allow signal (target self))
(deny process-exec
    (literal "/usr/bin/open")
    (literal "/usr/bin/osascript")
    (literal "/bin/launchctl")
    (literal "/usr/bin/launchctl")
    (literal "/usr/bin/ssh")
    (literal "/usr/bin/scp")
    (literal "/usr/bin/sftp")
    (literal "/usr/bin/pbcopy")
    (literal "/usr/bin/pbpaste")
{applications_deny_rules}
)
{probe_helper_exec_after_deny}
(deny appleevent-send)
(deny lsopen)

;; File reads: system runtime, this agent's program, this friend's folders and
;; switched-on skills only. The CA certificate path is the exact system file.
(allow file-read*
    (literal "/dev/null")
    (literal "/dev/zero")
    (literal "/dev/random")
    (literal "/dev/urandom")
    (literal "/dev/tty")
    (literal "/dev/stdin")
    (literal "/dev/stdout")
    (literal "/dev/stderr")
    (subpath "/dev/fd")
    (subpath "/usr")
    (subpath "/bin")
    (subpath "/sbin")
    (subpath "/System")
    (subpath "/Library/Apple")
    (subpath "/Library/Developer/CommandLineTools")
    (subpath "/Library/Frameworks/Python.framework")
    (subpath "/private/var/db/dyld")
    (subpath "/private/var/db/timezone")
    (literal "/private/etc/ssl/cert.pem")
    (literal "/private/etc/passwd")
    (literal "/private/etc/group")
    (literal "/private/etc/hosts")
    (literal "/private/etc/localtime")
    (subpath "/opt/homebrew")
    (subpath "/usr/local")
{agent_read_rules}
{probe_helper_read_rule}
    (subpath {friend_q})
    (subpath {settings_q})
    (subpath {signin_q})
    (subpath {skills_q})
)

;; Metadata only for path lookup; grants no directory listing or file data.
(allow file-read-metadata
{metadata_rules}
)

;; File writes: only the friend folder, this friend's settings home and the
;; sharing sign-in folder. /dev/null and /dev/tty are terminal plumbing.
(allow file-write*
    (subpath {friend_q})
    (subpath {settings_q})
    (subpath {signin_q})
    (literal "/dev/null")
    (literal "/dev/tty")
)
(allow file-ioctl
    (literal "/dev/null")
    (literal "/dev/tty")
)

{terminal_mode_rules}

;; Explicit defense-in-depth denials for the real settings, sign-in, Keychain
;; and sensitive home folders. Everything else in the real home is already
;; denied by default.
(deny file-read*
{deny_read_rules}
)
(deny file-write*
{deny_write_rules}
    (subpath {skills_q})
)
{codex_program_rules}
;; Network: default deny. ONLY the local gate port is reachable through
;; outbound loopback; no DNS, no home network/LAN, no other port, no inbound.
(deny network*)
(allow network-outbound
    (remote ip "localhost:{gate_port}")
)

;; Mach services: only basic logging and directory lookups. Preference daemon
;; domains are denied because apps may store tokens in UserDefaults and the
;; preference daemon is not confined by the file deny rules; Keychain/Security,
;; DNS, LaunchServices, launchd, WindowServer and the clipboard/pasteboard
;; services are explicitly denied too.
(allow mach-lookup
    (global-name "com.apple.system.logger")
    (global-name "com.apple.system.opendirectoryd.libinfo")
    (global-name "com.apple.bsd.dirhelper")
)
(deny mach-lookup
    (global-name "com.apple.cfprefsd.agent")
    (global-name "com.apple.cfprefsd.xpc.daemon")
    (global-name "com.apple.securityd")
    (global-name "com.apple.securityd.xpc")
    (global-name "com.apple.securityd.aps")
    (global-name "com.apple.securityd.keychain")
    (global-name "com.apple.securityd.keychain.ios")
    (global-name "com.apple.securityd.lockd")
    (global-name "com.apple.SecurityServer")
    (global-name "com.apple.trustd")
    (global-name "com.apple.trustd.agent")
    (global-name "com.apple.mDNSResponder")
    (global-name "com.apple.mDNSResponder.reloaded")
    (global-name "com.apple.dnssd.service")
    (global-name "com.apple.dnssd.service.dns")
    (global-name "com.apple.launchservicesd")
    (global-name "com.apple.LaunchServices.daemon")
    (global-name "com.apple.xpc.launchd")
    (global-name "com.apple.xpc.launchd.domain.user")
    (global-name "com.apple.dock.server")
    (global-name "com.apple.WindowServer.active")
    (global-name "com.apple.system.notification_center")
    (global-name "com.apple.pasteboard.1")
    (global-name "com.apple.pasteboard")
    (global-name "com.apple.pbs")
    (global-name "com.apple.pbserver")
    (global-name "com.apple.Pasteboard")
)

;; Basic system queries used by Node/Rust runtimes.
(allow sysctl-read)

;; Narrow trial rules verified on macOS: dyld needs the root directory names;
;; the box shell and python3 shim read two system symlinks; metadata-only
;; stats let tool paths resolve. None opens a user file, the network or a
;; service.
(allow file-read* (literal "/"))
(allow file-read* (literal "/private/var/select/sh") (literal "/private/var/select/developer_dir"))
(allow file-read-metadata
    (literal "/var")
    (literal "/opt")
    (literal "/Library")
    (literal "/Library/Developer")
)
{agent_metadata_extra}"#,
        agent_name = request.agent.as_str(),
        agent_exec_rules = agent_exec_rules.join("\n"),
        agent_read_rules = agent_read_rules.join("\n"),
        probe_helper_exec_rule = probe_helper_exec_rule,
        probe_helper_exec_after_deny = probe_helper_exec_after_deny,
        probe_helper_read_rule = probe_helper_read_rule,
        applications_deny_rules = applications_deny_rules,
        friend_q = friend_q,
        settings_q = settings_q,
        signin_q = signin_q,
        skills_q = skills_q,
        metadata_rules = metadata_rules,
        terminal_mode_rules = terminal_mode_rules,
        deny_read_rules = deny_read_rules,
        deny_write_rules = deny_write_rules,
        codex_program_rules = codex_program_rules,
        gate_port = gate_port,
        agent_metadata_extra = agent_metadata_extra,
    );

    Ok(profile)
}

fn validate_box_path(label: &str, path: &Path) -> Result<(), BoxError> {
    let text = path
        .to_str()
        .ok_or_else(|| BoxError::Invalid(format!("{label} is not valid UTF-8")))?;
    if text.is_empty() {
        return Err(BoxError::Invalid(format!("{label} must not be empty")));
    }
    if !path.is_absolute() {
        return Err(BoxError::Invalid(format!(
            "{label} must be an absolute path: {text}"
        )));
    }
    if path == Path::new("/") {
        return Err(BoxError::Invalid(format!("{label} must not be /")));
    }
    if text.chars().any(char::is_control) {
        return Err(BoxError::Invalid(format!(
            "{label} contains a control character"
        )));
    }
    if path
        .components()
        .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
    {
        return Err(BoxError::Invalid(format!(
            "{label} must not contain . or .. components: {text}"
        )));
    }
    Ok(())
}

fn validate_write_roots(real_home: &Path, a: &Path, b: &Path) -> Result<(), BoxError> {
    if a == b || a.starts_with(b) || b.starts_with(a) {
        return Err(BoxError::Invalid(format!(
            "box writable folders must be separate and not contain each other: {} and {}",
            a.display(),
            b.display()
        )));
    }
    for root in [a, b] {
        if real_home.starts_with(root) {
            return Err(BoxError::Invalid(format!(
                "box writable folder {} must not contain the real home",
                root.display()
            )));
        }
        reject_inside_sensitive(real_home, root, "box writable folder")?;
    }
    Ok(())
}

/// Check a canonical sign-in executable before preparing the sharing folder.
///
/// # Errors
///
/// Returns a box error for a denied location or unusable executable.
pub fn validate_sign_in_program(
    home: &Path,
    agent: ProfileAgent,
    program: &Path,
    codex_dir: Option<&Path>,
) -> Result<(), BoxError> {
    if let Some(dir) = codex_dir {
        validate_codex_program_dir(home, dir)?;
    }
    launcher::validate_agent_program(home, agent, program, codex_dir)
}

fn reject_inside_sensitive(real_home: &Path, path: &Path, label: &str) -> Result<(), BoxError> {
    for rel in [
        ".claude",
        ".codex",
        ".ssh",
        "Library/Keychains",
        "Library/Application Support/Claude",
        "Library/Application Support/Codex",
        "Desktop",
        "Documents",
        "Downloads",
    ] {
        let sensitive = real_home.join(rel);
        if path == sensitive || path.starts_with(&sensitive) {
            return Err(BoxError::Invalid(format!(
                "{label} {} must not be inside the real sensitive folder {}",
                path.display(),
                sensitive.display()
            )));
        }
    }
    Ok(())
}

/// The one program folder the profile allows read and execute for:
/// the npm package directory for a program inside a `node_modules` tree (the
/// scoped package folder for `@scope/name`), otherwise the program's own
/// folder. Nothing wider is returned.
fn agent_program_folder(program: &Path) -> Option<PathBuf> {
    let parent = program.parent()?;
    if let Some(package) = npm_package_root(parent) {
        return Some(package);
    }
    Some(parent.to_path_buf())
}

fn npm_package_root(path: &Path) -> Option<PathBuf> {
    let components: Vec<Component<'_>> = path.components().collect();
    for (index, component) in components.iter().enumerate() {
        let Component::Normal(name) = component else {
            continue;
        };
        if name.to_str() != Some("node_modules") {
            continue;
        }
        let mut end = index + 1;
        let Some(Component::Normal(first)) = components.get(end) else {
            return None;
        };
        end += 1;
        if first.to_str().is_some_and(|name| name.starts_with('@')) {
            let Some(Component::Normal(_)) = components.get(end) else {
                return None;
            };
            end += 1;
        }
        let mut root = PathBuf::new();
        for component in &components[..end] {
            root.push(component.as_os_str());
        }
        return Some(root);
    }
    None
}

fn validate_codex_program_dir(real_home: &Path, dir: &Path) -> Result<(), BoxError> {
    validate_box_path("codex program folder", dir)?;
    let codex_root = real_home.join(".codex");
    let rel = dir.strip_prefix(&codex_root).map_err(|_| {
        BoxError::Invalid(format!(
            "codex program folder {} must be under {}",
            dir.display(),
            codex_root.display()
        ))
    })?;
    if rel.as_os_str().is_empty() {
        return Err(BoxError::Invalid(
            "codex_program_dir must name one program folder under ~/.codex, not ~/.codex itself"
                .into(),
        ));
    }
    let first = rel
        .components()
        .next()
        .and_then(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .ok_or_else(|| BoxError::Invalid("codex program folder has an invalid name".into()))?;
    if matches!(
        first,
        "sessions"
            | "skills"
            | "prompts"
            | "log"
            | "tmp"
            | "rules"
            | "memories"
            | "cache"
            | "auth.json"
            | "config.toml"
            | "history.jsonl"
            | "AGENTS.md"
    ) {
        return Err(BoxError::Invalid(format!(
            "codex program folder {} names real Codex settings or history, which stay denied",
            dir.display()
        )));
    }
    Ok(())
}

fn quote_path(path: &Path) -> Result<String, BoxError> {
    let text = path
        .to_str()
        .ok_or_else(|| BoxError::Invalid("path is not valid UTF-8".into()))?;
    if text.chars().any(char::is_control) {
        return Err(BoxError::Invalid(
            "path contains a control character".into(),
        ));
    }
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for ch in text.chars() {
        match ch {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            _ => quoted.push(ch),
        }
    }
    quoted.push('"');
    Ok(quoted)
}

fn add_ancestors(path: &Path, ancestors: &mut BTreeSet<PathBuf>) {
    let mut current = path;
    loop {
        ancestors.insert(current.to_path_buf());
        let Some(parent) = current.parent() else {
            break;
        };
        if parent == current {
            break;
        }
        current = parent;
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::boxed::{BoxLauncher, BoxLimits};

    fn request(agent: ProfileAgent) -> ProfileRequest {
        ProfileRequest {
            agent,
            gate_port: GatePort::new(18_080).expect("test port is non-zero"),
            friend_folder: "/Users/ada/box/friend-a".into(),
            settings_home: "/Users/ada/box/settings-a".into(),
            signin_folder: "/Users/ada/box/signin".into(),
            real_home: "/Users/ada".into(),
            agent_program: match agent {
                ProfileAgent::ClaudeCode => "/Users/ada/.local/bin/claude".into(),
                ProfileAgent::Codex => "/opt/homebrew/bin/codex".into(),
            },
            skills_folder: "/Users/ada/box/skills-on".into(),
            probe_helper_program: None,
            codex_program_dir: None,
            sign_in_flow: false,
        }
    }

    fn block<'a>(profile: &'a str, start: &str, end: &str) -> &'a str {
        let from = profile.find(start).expect("start marker");
        let rest = &profile[from..];
        let to = rest.find(end).expect("end marker");
        &rest[..to]
    }

    fn from_marker<'a>(profile: &'a str, start: &str) -> &'a str {
        let from = profile.find(start).expect("start marker");
        &profile[from..]
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn claude_profile_has_required_allows_and_denies() {
        let profile = render_profile(&request(ProfileAgent::ClaudeCode)).unwrap();
        assert!(profile.starts_with(";; Batonly box: production claude-code profile"));
        assert!(profile.contains("(version 1)\n(deny default)"));
        assert!(profile.contains("(allow process-fork)"));
        assert!(profile.contains("(allow sysctl-read)"));

        // Friend, settings and sign-in folders read/write; skills read-only.
        let read_allow = block(&profile, "(allow file-read*", "(allow file-read-metadata");
        let write_allow = block(&profile, "(allow file-write*", "(allow file-ioctl");
        for path in [
            "/Users/ada/box/friend-a",
            "/Users/ada/box/settings-a",
            "/Users/ada/box/signin",
        ] {
            let rule = format!("(subpath \"{path}\")");
            assert!(read_allow.contains(&rule), "read allow missing {path}");
            assert!(write_allow.contains(&rule), "write allow missing {path}");
        }
        assert!(read_allow.contains("(subpath \"/Users/ada/box/skills-on\")"));
        assert!(!write_allow.contains("(subpath \"/Users/ada/box/skills-on\")"));
        let write_deny = block(&profile, "(deny file-write*", ";; Network");
        assert!(write_deny.contains("(subpath \"/Users/ada/box/skills-on\")"));

        // One loopback gate port only, no other network.
        assert!(profile.contains("(deny network*)"));
        assert_eq!(profile.matches("network-outbound").count(), 1);
        assert!(profile.contains("(remote ip \"localhost:18080\")"));
        assert!(!profile.contains("127.0.0.1"));
        for forbidden in ["0.0.0.0", "192.168.", "10.0.", "*.local"] {
            assert!(
                !profile.contains(forbidden),
                "unexpected network {forbidden}"
            );
        }

        // Exec is narrowed to the runtime/system and install bin folders,
        // not whole /usr/local or /opt/homebrew trees.
        let exec_allow = block(&profile, "(allow process-exec", "(allow signal");
        assert!(exec_allow.contains("(subpath \"/usr/local/bin\")"));
        assert!(exec_allow.contains("(subpath \"/opt/homebrew/bin\")"));
        assert!(!exec_allow.contains("(subpath \"/usr/local\")"));
        assert!(!exec_allow.contains("(subpath \"/opt/homebrew\")"));

        // Explicit real-settings, Keychain, DNS, clipboard, launcher and ssh denies.
        for path in [
            "/Users/ada/.claude",
            "/Users/ada/.codex",
            "/Users/ada/.ssh",
            "/Users/ada/Library/Keychains",
            "/Users/ada/Library/Application Support/Claude",
            "/Users/ada/Library/Application Support/Codex",
            "/Users/ada/Desktop",
            "/Users/ada/Documents",
            "/Users/ada/Downloads",
        ] {
            assert!(
                profile.contains(&format!("(subpath \"{path}\")")),
                "deny missing {path}"
            );
        }
        assert!(profile.contains("(subpath \"/Users/ada/Library/LaunchAgents\")"));
        for literal in [
            "/usr/bin/open",
            "/usr/bin/osascript",
            "/bin/launchctl",
            "/usr/bin/launchctl",
            "/usr/bin/ssh",
            "/usr/bin/scp",
            "/usr/bin/sftp",
            "/usr/bin/pbcopy",
            "/usr/bin/pbpaste",
        ] {
            assert!(
                profile.contains(&format!("(literal \"{literal}\")")),
                "deny missing {literal}"
            );
        }
        for service in [
            "com.apple.securityd",
            "com.apple.SecurityServer",
            "com.apple.trustd",
            "com.apple.mDNSResponder",
            "com.apple.pasteboard.1",
            "com.apple.launchservicesd",
        ] {
            assert!(
                profile.contains(&format!("(global-name \"{service}\")")),
                "deny missing {service}"
            );
        }
        assert!(profile.contains("(deny appleevent-send)"));
        assert!(profile.contains("(subpath \"/Applications\")"));

        // Preference daemon reads and writes stay denied (tokens can be in
        // UserDefaults and are outside the file deny rules).
        let mach_allow = block(&profile, "(allow mach-lookup", "(deny mach-lookup");
        assert!(!mach_allow.contains("cfprefsd"));
        let mach_deny = block(&profile, "(deny mach-lookup", ";; Basic system queries");
        assert!(mach_deny.contains("(global-name \"com.apple.cfprefsd.agent\")"));
        assert!(mach_deny.contains("(global-name \"com.apple.cfprefsd.xpc.daemon\")"));

        // Narrow trial rules.
        assert!(profile.contains("(allow file-read* (literal \"/\"))"));
        assert!(profile.contains("(literal \"/private/var/select/sh\")"));
        assert!(profile.contains("(literal \"/private/var/select/developer_dir\")"));
        assert!(profile.contains("(literal \"/private/etc/ssl/cert.pem\")"));
        let trial_meta = from_marker(&profile, ";; Narrow trial rules");
        for literal in ["/var", "/opt", "/Library", "/Library/Developer"] {
            assert!(
                trial_meta.contains(&format!("(literal \"{literal}\")")),
                "metadata missing {literal}"
            );
        }
        assert!(!trial_meta.contains("(literal \"/etc\")"));
        assert!(!profile.contains("/dev/ttys"));
        assert!(!profile.contains(".codex/bin"));
    }

    #[test]
    fn probe_helper_under_applications_is_the_only_app_exec_exception() {
        let helper = "/Applications/Batonly.app/Contents/MacOS/batonly";
        let mut with_helper = request(ProfileAgent::ClaudeCode);
        with_helper.probe_helper_program = Some(helper.into());
        let profile = render_profile(&with_helper).unwrap();
        let exec_allow = block(&profile, "(allow process-exec", "(allow signal");
        assert!(
            exec_allow.contains(&format!("(literal \"{helper}\")")),
            "helper exact executable must be allowed: {exec_allow}"
        );
        let read_allow = block(&profile, "(allow file-read*", "(allow file-read-metadata");
        assert!(
            read_allow.contains(&format!("(literal \"{helper}\")")),
            "helper exact executable must be readable: {read_allow}"
        );
        let deny_exec = block(&profile, "(deny process-exec", "(deny appleevent-send)");
        assert!(
            deny_exec.contains(&format!("(require-not (literal \"{helper}\"))")),
            "Applications deny must exempt only the exact helper: {deny_exec}"
        );
        assert!(
            profile.contains(&format!(
                "(allow process-exec\n    (literal \"{helper}\")\n)"
            )),
            "the probe-only helper must be allowed after the app-launcher deny"
        );
        assert!(
            !deny_exec.contains("\n    (subpath \"/Applications\")\n"),
            "Applications must not be re-allowed: {deny_exec}"
        );
        assert!(
            deny_exec.contains("(require-all"),
            "Applications deny must be filtered, not removed: {deny_exec}"
        );
        assert!(
            deny_exec.contains("(subpath \"/Applications\")"),
            "the Applications subpath remains denied except for the helper"
        );

        let ordinary = render_profile(&request(ProfileAgent::ClaudeCode)).unwrap();
        let ordinary_deny = block(&ordinary, "(deny process-exec", "(deny appleevent-send)");
        assert!(ordinary_deny.contains("(subpath \"/Applications\")"));
        assert!(!ordinary_deny.contains("require-not"));
        assert!(!ordinary.contains(helper));
    }

    #[test]
    fn codex_profile_has_etc_metadata_and_only_the_named_codex_program_folder() {
        let mut req = request(ProfileAgent::Codex);
        req.codex_program_dir = Some("/Users/ada/.codex/bin".into());
        let profile = render_profile(&req).unwrap();
        assert!(profile.starts_with(";; Batonly box: production codex profile"));
        assert!(profile.contains("(deny default)"));
        assert!(profile.contains("(allow file-read-metadata (literal \"/etc\"))"));
        assert!(profile.contains("(allow file-read* (literal \"/\"))"));
        assert!(profile.contains("(literal \"/private/var/select/sh\")"));
        assert!(profile.contains("(literal \"/private/etc/ssl/cert.pem\")"));
        assert!(from_marker(&profile, ";; Narrow trial rules").contains("(literal \"/etc\")"));

        // Other ~/.codex contents stay explicitly denied; only the named
        // folder is allowed, after the deny rules.
        let read_deny = block(&profile, "(deny file-read*", "(deny file-write*");
        assert!(read_deny.contains("(subpath \"/Users/ada/.codex\")"));
        let codex_allow = block(
            &profile,
            ";; Codex shell-installer program folder only",
            "(deny network*)",
        );
        assert!(codex_allow.contains("(allow file-read*\n    (subpath \"/Users/ada/.codex/bin\")"));
        assert!(
            codex_allow.contains("(allow process-exec\n    (subpath \"/Users/ada/.codex/bin\")")
        );
        assert!(!codex_allow.contains("auth.json"));
        assert!(!codex_allow.contains("sessions"));
        let read_allow = block(&profile, "(allow file-read*", "(allow file-read-metadata");
        let write_allow = block(&profile, "(allow file-write*", "(allow file-ioctl");
        assert!(!read_allow.contains("/Users/ada/.codex"));
        assert!(!write_allow.contains("/Users/ada/.codex"));
        assert!(read_deny.contains("(subpath \"/Users/ada/.codex\")"));
    }

    #[test]
    fn sign_in_flow_adds_documented_terminal_mode_allowance_only() {
        let mut req = request(ProfileAgent::ClaudeCode);
        req.sign_in_flow = true;
        let profile = render_profile(&req).unwrap();
        assert!(profile.contains(";; Sign-in flow only: allows the whole file-ioctl operation"));
        assert!(profile.contains("broader than raw-mode control"));
        assert!(profile.contains("Regular\n;; task profiles omit this rule"));
        assert!(profile.contains(
            "(allow file-ioctl\n    (literal \"/dev/null\")\n    (literal \"/dev/tty\")\n)"
        ));
        assert!(profile.contains("(regex #\"^/dev/ttys[0-9]+$\")"));
    }

    #[test]
    fn codex_shell_installer_program_is_allowed_only_with_its_explicit_program_folder() {
        let mut req = request(ProfileAgent::Codex);
        req.agent_program = "/Users/ada/.codex/packages/standalone/current/bin/codex".into();
        // Without the explicit program folder the program path is refused.
        assert!(render_profile(&req).is_err());
        req.codex_program_dir = Some("/Users/ada/.codex/packages/standalone".into());
        let profile = render_profile(&req).unwrap();
        assert!(
            profile
                .contains("(literal \"/Users/ada/.codex/packages/standalone/current/bin/codex\")")
        );
        assert!(profile.contains(
            "(allow file-read*\n    (subpath \"/Users/ada/.codex/packages/standalone\")"
        ));
        assert!(profile.contains(
            "(allow process-exec\n    (subpath \"/Users/ada/.codex/packages/standalone\")"
        ));
        // The rest of ~/.codex stays denied: settings, history and sign-in
        // are never covered by the program-folder allowance.
        let read_deny = block(&profile, "(deny file-read*", "(deny file-write*");
        assert!(read_deny.contains("(subpath \"/Users/ada/.codex\")"));
        let codex_allow = block(
            &profile,
            ";; Codex shell-installer program folder only",
            "(deny network*)",
        );
        assert!(!codex_allow.contains("auth.json"));
        assert!(!codex_allow.contains("config.toml"));
        assert!(!codex_allow.contains("sessions"));

        // A program under another subfolder is still refused even when a
        // different program folder is named.
        req.codex_program_dir = Some("/Users/ada/.codex/packages/other".into());
        assert!(render_profile(&req).is_err());
    }

    #[test]
    fn codex_program_folder_validation_refuses_broad_and_sensitive_paths() {
        for bad in [
            "/Users/ada/.codex",
            "/Users/ada/.codex/../secrets",
            "/Users/ada/.codex/sessions",
            "/Users/ada/.codex/auth.json",
            "/Users/ada/other/bin",
            "relative/.codex/bin",
        ] {
            let mut req = request(ProfileAgent::Codex);
            req.codex_program_dir = Some(bad.into());
            assert!(render_profile(&req).is_err(), "expected refusal for {bad}");
        }
        for good in [
            "/Users/ada/.codex/bin",
            "/Users/ada/.codex/packages/standalone",
        ] {
            let mut req = request(ProfileAgent::Codex);
            req.codex_program_dir = Some(good.into());
            assert!(render_profile(&req).is_ok(), "expected allow for {good}");
        }
        let mut claude = request(ProfileAgent::ClaudeCode);
        claude.codex_program_dir = Some("/Users/ada/.codex/bin".into());
        assert!(render_profile(&claude).is_err());
    }

    #[test]
    fn profile_rejects_unsafe_folders_and_escapes_quotes() {
        let mut req = request(ProfileAgent::ClaudeCode);
        req.friend_folder = "relative".into();
        assert!(render_profile(&req).is_err());
        req.friend_folder = "/Users/ada/box/../other".into();
        assert!(render_profile(&req).is_err());
        req.friend_folder = "/Users/ada/box".into();
        assert!(render_profile(&req).is_err()); // contains settings home
        req.friend_folder = "/Users/ada/.claude/friend".into();
        assert!(render_profile(&req).is_err());

        let mut ok = request(ProfileAgent::ClaudeCode);
        ok.friend_folder = "/Users/ada/box/friend\"quoted".into();
        let profile = render_profile(&ok).unwrap();
        assert!(profile.contains("(subpath \"/Users/ada/box/friend\\\"quoted\")"));
    }

    #[test]
    fn skills_folder_inside_settings_home_is_still_read_only() {
        let mut req = request(ProfileAgent::ClaudeCode);
        req.skills_folder = "/Users/ada/box/settings-a/skills".into();
        let profile = render_profile(&req).unwrap();
        let write_allow = block(&profile, "(allow file-write*", "(allow file-ioctl");
        assert!(!write_allow.contains("skills"));
        let write_deny = block(&profile, "(deny file-write*", ";; Network");
        assert!(write_deny.contains("(subpath \"/Users/ada/box/settings-a/skills\")"));
        let read_allow = block(&profile, "(allow file-read*", "(allow file-read-metadata");
        assert!(read_allow.contains("(subpath \"/Users/ada/box/settings-a/skills\")"));
    }

    #[tokio::test]
    async fn mac_launcher_fails_closed_without_a_real_box() {
        let template = request(ProfileAgent::ClaudeCode);
        #[cfg(target_os = "macos")]
        let launcher = MacBoxLauncher::for_test(
            template,
            std::env::temp_dir().join("box-test-missing-sandbox-exec"),
        );
        #[cfg(not(target_os = "macos"))]
        let launcher = MacBoxLauncher::new(template);
        let err = launcher
            .launch(
                "claude",
                Path::new("/Users/ada/box/friend-b"),
                Path::new("/Users/ada/box/settings-b"),
                BoxLimits::default(),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, BoxError::NoRealBox),
            "unexpected error: {err}"
        );
    }
}
