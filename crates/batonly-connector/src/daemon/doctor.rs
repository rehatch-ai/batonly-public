//! `batonly connector doctor` (#394): the checks `batonly connector run`
//! makes before it serves, run read-only and reported one by one with a
//! fix. It reuses the connector's own checks (the config loader, the
//! fake-runtime guard, the runtime adapters' start checks, the R7 path
//! warnings, the relay URL rule, the relay's `hello`), so a pass here
//! means `run` gets past them. It changes nothing of Batonly's or B's
//! config: no runtime config is written, no gateway is started, and the
//! relay is not authenticated to (that would replace a running
//! connector's connection). For OpenClaw it runs two read-only CLI calls,
//! `openclaw --version` and `openclaw gateway call status`, which (like
//! any OpenClaw CLI run) may create logs or a device identity under
//! OpenClaw's state directory.

use std::path::{Path, PathBuf};
use std::time::Duration;

use batonly_relay_client::device_dir::DataDir;

use super::{
    ALLOW_FAKE_RUNTIME_ENV, ConnectorConfig, Isolation, RuntimeConfig, check_fake_runtime_allowed,
    relay_url,
};

/// How long the relay gets to say `hello`.
const RELAY_WAIT: Duration = Duration::from_secs(10);
/// How long each `openclaw` CLI call may take.
const CLI_WAIT: Duration = Duration::from_secs(20);

/// A check's outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Fine.
    Pass,
    /// `run` works, but something B should know (privacy, spend).
    Warn,
    /// `run` would refuse or fail.
    Fail,
    /// Not checked (says why).
    Skip,
}

impl Status {
    /// `PASS`, `WARN`, `FAIL` or `SKIP`.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Warn => "WARN",
            Self::Fail => "FAIL",
            Self::Skip => "SKIP",
        }
    }
}

/// One check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// What was checked.
    pub name: &'static str,
    /// The outcome.
    pub status: Status,
    /// What was found.
    pub detail: String,
    /// What to do about it (empty for a pass).
    pub fix: String,
    /// The protocol code it reports, if any (`subscription_login_warning`,
    /// [`docs/protocol/errors.md`]), for `--json`.
    pub code: Option<CheckCode>,
}

/// A check's protocol code and its parameters, as `--json` prints them
/// (`"code"`, `"params"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckCode {
    /// The code.
    pub code: &'static str,
    /// Its parameters, in order (`provider`).
    pub params: Vec<(&'static str, String)>,
}

impl Check {
    /// A pass.
    pub fn pass(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            status: Status::Pass,
            detail: detail.into(),
            fix: String::new(),
            code: None,
        }
    }

    /// A warning.
    pub fn warn(name: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            name,
            status: Status::Warn,
            detail: detail.into(),
            fix: fix.into(),
            code: None,
        }
    }

    /// A failure.
    pub fn fail(name: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            name,
            status: Status::Fail,
            detail: detail.into(),
            fix: fix.into(),
            code: None,
        }
    }

    /// The same check, reporting `code` (one of [`CODES`]) with `params`.
    #[must_use]
    pub fn with_code(mut self, code: &'static str, params: Vec<(&'static str, String)>) -> Self {
        debug_assert!(CODES.contains(&code), "{code} is not in doctor::CODES");
        self.code = Some(CheckCode { code, params });
        self
    }

    /// Not checked.
    pub fn skip(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            status: Status::Skip,
            detail: detail.into(),
            fix: String::new(),
            code: None,
        }
    }
}

/// A paired device whose pinned encryption key can't be used (`params`:
/// `peer`).
pub const PEER_KEY_UNUSABLE: &str = "peer_key_unusable";

/// The code of the key change check's warning that the wipe of the old ID
/// on the relay failed (no `params`; #279).
pub const OLD_ID_NOT_PURGED: &str = "old_id_not_purged";

/// The code of the Windows warning for a model key file outside the data
/// folder (G3, CN-15).
pub const MODEL_KEY_FILE_OUTSIDE_DATA_FOLDER: &str = "model_key_file_outside_data_folder";

/// The code of the `Hermes model` line when the model's key is read from a
/// variable that is not set here (G24): a warning, since a shell that exports
/// it runs the connector, but the service never has it, so the app's setup
/// check counts it as a failure.
pub const MODEL_KEY_NOT_SET: &str = "model_key_not_set";

/// The code of the `Hermes model` and `OpenClaw model` failure when the
/// model's key file cannot be used (G24): missing, not a plain file of the
/// user's, readable by others, or not one token. Never the file's text.
pub const MODEL_KEY_FILE_UNUSABLE: &str = "model_key_file_unusable";

/// The code of the `OpenClaw program` check (#1351, macOS): the program
/// `connector.toml` names, or the one on `PATH`, and the Node it runs on,
/// as the trust check judges them for a setup that runs. `params`:
/// `problem`, one of `program_missing`, `node_missing`, and the trust
/// check's codes without their `program_` ([`openclaw_problem`]); with
/// `FAIL` a start refuses it, with `WARN` it starts and is warned until
/// [`crate::runtime::program_trust::GREY_REFUSED_FROM`].
pub const OPENCLAW_PROGRAM: &str = "openclaw_program";

/// [`OPENCLAW_PROGRAM`]'s `problem` for the text of a refusal or a
/// finding's code (`openclaw_program_missing`, `openclaw_node_missing`,
/// `openclaw_program_anyone_can_change`...).
#[must_use]
pub fn openclaw_problem(text: &str) -> Option<&'static str> {
    let code = text
        .trim_start_matches("OpenClaw: ")
        .split([':', ' ', ';'])
        .next()?
        .strip_prefix("openclaw_")?;
    Some(match code {
        "program_missing" => "program_missing",
        "node_missing" => "node_missing",
        "program_anyone_can_change" => "anyone_can_change",
        "program_other_account" => "other_account",
        "program_group_can_change" => "group_can_change",
        "program_cannot_tell" => "cannot_tell",
        "program_check_unfinished" | "program_tree_too_large" => "check_unfinished",
        _ => return None,
    })
}

/// The `OpenClaw program` lines (#1351) for what
/// [`super::config::openclaw_control`] gave: a refusal of the program with
/// its code (other errors as the `OpenClaw CLI` failure, as before), a grey
/// finding as a warning. The CLI and the program it resolves to, when it
/// may be run.
fn openclaw_program_checks(
    out: &mut Vec<Check>,
    got: Result<super::config::OpenclawCli, super::config::ConfigError>,
) -> Option<(crate::runtime::openclaw::CliControl, Option<PathBuf>)> {
    let (control, resolved_bin, warning) = match got {
        Ok(c) => c,
        Err(e) => {
            let coded = openclaw_problem(&e.0);
            let check = match coded {
                Some(p) => Check::fail(
                    "OpenClaw program",
                    e.0,
                    "install it again at the path connector.toml names (openclaw_bin, node_bin), or make it and its folders changeable only by you, root or an administrator",
                )
                .with_code(OPENCLAW_PROGRAM, vec![("problem", p.to_owned())]),
                None => Check::fail("OpenClaw CLI", e.0, "fix [runtime] openclaw_bin"),
            };
            out.push(check);
            return None;
        }
    };
    #[cfg(unix)]
    if let Some(w) = &warning {
        let text = crate::runtime::openclaw::program::grey_warning(w);
        let p =
            openclaw_problem(&format!("openclaw_{}", w.problem.code())).unwrap_or("cannot_tell");
        out.push(
            Check::warn(
                "OpenClaw program",
                text,
                "make OpenClaw, the Node.js it runs on and their folders changeable only by you, root or an administrator",
            )
            .with_code(OPENCLAW_PROGRAM, vec![("problem", p.to_owned())]),
        );
    }
    #[cfg(not(unix))]
    let _ = warning;
    Some((control, resolved_bin))
}

/// The code of the `OpenClaw gateway` and `OpenClaw gateway (CLI)`
/// failures (#1496): the gateway did not answer over HTTP, or through
/// `openclaw gateway call status`, within the check's wait. It may be still
/// starting, or not running. No `params`.
pub const OPENCLAW_GATEWAY_NOT_ANSWERING: &str = "openclaw_gateway_not_answering";

/// How long the app's setup check waits for an OpenClaw gateway that does
/// not answer yet (#1496): a gateway takes about 20 s to start (2026.11.3
/// on Windows). The whole check has 90 s: one more try after the wait can
/// take 25 s (HTTP 5 s, the CLI's `status` 20 s), and the CLI version and
/// relay checks around it about 35 s.
pub const APP_GATEWAY_WAIT: std::time::Duration = std::time::Duration::from_secs(25);

/// The code of the `OpenClaw gateway settings` check (`FAIL`, #1495): B's
/// OpenClaw config has gateway-wide settings the lockdown refuses and the
/// connector's write leaves as they are, so the connector refuses to share
/// before it changes anything. `params`: `plugins`, the IDs of the refused
/// `plugins.entries.<id>` settings, comma-separated ([`plain_id`] each,
/// empty when none), and `others`, how many other settings are refused.
pub const OPENCLAW_SETTINGS_REFUSED: &str = "openclaw_settings_refused";

/// The code of the `Lockdown` check (`FAIL`; C105, #1851): the lockdown
/// refuses the shared OpenClaw agent as written, or its folder on disk.
/// `params`: `part`, where the refusal is (`runtime::openclaw::doctor`
/// `LockdownPart`): `folder`, `folder_link`, `folder_spelling`,
/// `dreaming_files`, `folder_missing`, `lookup`, `entry`, `switch` or
/// `gateway` (errors.md § Connector doctor codes).
pub const OPENCLAW_SHARED_AGENT_REFUSED: &str = "openclaw_shared_agent_refused";

/// The code of the `OpenClaw config` failure (C104, #1847): OpenClaw's
/// config has `channels.a2a` peers Batonly did not create, so the connector
/// shares nothing. No `params`: the box names no peer (Dee).
pub const OPENCLAW_FOREIGN_PEERS: &str = "openclaw_foreign_peers";

/// The code of the `Connector config` failure (C104, #1847) for a
/// `connector.toml` with no `[runtime]` section. No `params`.
pub const CONNECTOR_RUNTIME_MISSING: &str = "connector_runtime_missing";

/// The codes of the `Lockdown` failure (and of the `OpenClaw gateway
/// settings` failure when only these settings are refused; C104, #1847):
/// OpenClaw's `gateway.auth.mode` is something other than `"token"`, or its
/// root `auth` block (the AI account logins) is one Batonly won't share
/// next to. No `params`: the box names no setting, value or path.
pub const OPENCLAW_GATEWAY_AUTH_MODE: &str = "openclaw_gateway_auth_mode";
pub const OPENCLAW_AUTH_PROFILES: &str = "openclaw_auth_profiles";

/// An ID from B's config as a code parameter: letters, digits and `-`
/// only (any other run of characters one `-`), at most 40 characters.
#[must_use]
pub fn plain_id(id: &str) -> String {
    let mut out = String::new();
    for c in id.chars() {
        let c = if c.is_ascii_alphanumeric() { c } else { '-' };
        if !(c == '-' && out.ends_with('-')) {
            out.push(c);
        }
    }
    out.chars().take(40).collect()
}

/// Every code a check reports in `--json` ([`Check::with_code`] takes no
/// other): errors.md § Connector doctor codes, and
/// `subscription_login_warning` from § Connector warnings. A test compares
/// them.
pub const CODES: &[&str] = &[
    super::config::COPIES_NEED_OPENROUTER_CODE,
    super::config::PER_REQUESTER_WINDOWS_DOCTOR_CODE,
    super::config::SHARED_OPENCLAW_MODEL_DOCTOR_CODE,
    OPENCLAW_NO_ACCOUNT,
    RUNTIME_RELEASE,
    BOX_SETUP_COMPLETE,
    PEER_KEY_UNUSABLE,
    OLD_ID_NOT_PURGED,
    MODEL_KEY_FILE_OUTSIDE_DATA_FOLDER,
    MODEL_KEY_NOT_SET,
    MODEL_KEY_FILE_UNUSABLE,
    SERVICE_HOLDS_MODEL_KEY,
    super::PER_REQUESTER_COPIES_REMAIN_CODE,
    OPENCLAW_PROGRAM,
    OPENCLAW_GATEWAY_NOT_ANSWERING,
    OPENCLAW_SETTINGS_REFUSED,
    OPENCLAW_SHARED_AGENT_REFUSED,
    COPIES_NOT_TAKEN_IN,
    OPENCLAW_FOREIGN_PEERS,
    CONNECTOR_RUNTIME_MISSING,
    OPENCLAW_GATEWAY_AUTH_MODE,
    OPENCLAW_AUTH_PROFILES,
    crate::runtime::subscription::SUBSCRIPTION_LOGIN_WARNING,
];

/// The code of the runtime-release checks ("Hermes release", "OpenClaw
/// release") in `--json`, with `runtime` (`hermes`, `openclaw`), `version`
/// ([`release_param`]) and `status` (one of [`RELEASE_REVIEWED`],
/// [`RELEASE_UNREVIEWED_ALLOWED`], [`RELEASE_UNREVIEWED_REFUSED`]).
pub const RUNTIME_RELEASE: &str = "runtime_release";
/// A completed box setup (`Box setup`, `PASS`, no params). The boxed
/// agents' versions are not reviewed by Batonly, so this line only says
/// the setup is complete.
pub const BOX_SETUP_COMPLETE: &str = "box_setup_complete";
/// [`RUNTIME_RELEASE`] `status`: a release Batonly reviewed (a pass).
pub const RELEASE_REVIEWED: &str = "reviewed";
/// [`RUNTIME_RELEASE`] `status`: not reviewed, served because B opted in
/// (a warning).
pub const RELEASE_UNREVIEWED_ALLOWED: &str = "unreviewed_allowed";
/// [`RUNTIME_RELEASE`] `status`: not reviewed, or unreadable, and refused
/// (a failure).
pub const RELEASE_UNREVIEWED_REFUSED: &str = "unreviewed_refused";

/// A runtime's version text as a [`RUNTIME_RELEASE`] `version`: only
/// `[A-Za-z0-9._+-]`, every run of other characters one `-` (the text
/// comes from the runtime), at most 64 characters, `unknown` when nothing
/// is left.
#[must_use]
pub fn release_param(text: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in text.chars() {
        if out.len() >= 64 {
            break;
        }
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-') {
            if gap && !out.is_empty() {
                out.push('-');
            }
            gap = false;
            out.push(c);
        } else {
            gap = true;
        }
    }
    out.truncate(64);
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "unknown".to_owned()
    } else {
        out
    }
}

/// [`Check::with_code`] for a runtime-release check.
#[must_use]
pub fn release_code(check: Check, runtime: &str, version: &str, status: &str) -> Check {
    release_code_with_reason(check, runtime, version, status, None)
}

/// [`release_code`], with an optional `reason` parameter for a refusal
/// that is not about the version (`program_trust` for a Hermes the trust
/// check refused).
#[must_use]
pub fn release_code_with_reason(
    check: Check,
    runtime: &str,
    version: &str,
    status: &str,
    reason: Option<&str>,
) -> Check {
    let mut params = vec![
        ("runtime", runtime.to_owned()),
        ("version", release_param(version)),
        ("status", status.to_owned()),
    ];
    if let Some(reason) = reason {
        params.push(("reason", reason.to_owned()));
    }
    check.with_code(RUNTIME_RELEASE, params)
}

/// What the checks run against.
#[derive(Debug, Clone)]
pub struct DoctorOptions {
    /// The data directory.
    pub data_dir: PathBuf,
    /// The config file (default `<data dir>/connector/connector.toml`).
    pub config: Option<PathBuf>,
    /// The relay URL (default: the config's, else the paired peers').
    pub relay: Option<String>,
    /// B's home directory, for the R7 path checks (`None`: skipped).
    pub home: Option<PathBuf>,
    /// The connector will run as the user's service, which has none of this
    /// process's environment variables (the app's setup check): a model key
    /// read from a variable then counts as not set, whatever this process
    /// holds. Off for `batonly connector doctor`, where the shell's own
    /// variables are the ones `connector run` would see.
    pub service_env: bool,
    /// How long to wait for an OpenClaw gateway that does not answer yet
    /// (#1496): zero for `batonly connector doctor` (it asks once),
    /// [`APP_GATEWAY_WAIT`] for the app's setup check, which may run just
    /// after the gateway was started.
    pub gateway_wait: std::time::Duration,
}

impl DoctorOptions {
    /// For `data_dir`, with `$HOME` as B's home.
    #[must_use]
    pub fn new(data_dir: &Path) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            config: None,
            relay: None,
            // As the runtimes' R7 warnings and `init` see it.
            home: ["HOME", "USERPROFILE"]
                .into_iter()
                .find_map(|k| std::env::var_os(k).filter(|h| !h.is_empty()))
                .map(PathBuf::from),
            service_env: false,
            gateway_wait: std::time::Duration::ZERO,
        }
    }
}

/// The Hermes runtime's status for `--json` (`hermes.gateway_managed`,
/// always `true`; `hermes.gateway_launch`, always `connector`), from the
/// config `o` names: `None` when it does not parse or is not Hermes. A
/// config asking for a gateway B runs (`manage_gateway = false`) carries
/// the refusal `hermes_gateway_self_run` (#438) as `gateway_refusal`.
#[must_use]
pub fn hermes_status(o: &DoctorOptions) -> Option<crate::runtime::hermes::managed::HermesStatus> {
    use crate::runtime::hermes::managed::HermesStatus;
    let path = o
        .config
        .clone()
        .unwrap_or_else(|| super::config_path(&o.data_dir));
    // Parsed without the checks, so a refused setting is still reported.
    let cfg = ConnectorConfig::parse_unchecked(&std::fs::read_to_string(&path).ok()?).ok()?;
    match cfg.runtime {
        RuntimeConfig::Hermes { manage_gateway, .. } => Some(if manage_gateway {
            HermesStatus::default()
        } else {
            let home = cfg.agents.first().and_then(|a| {
                crate::runtime::hermes::profile::HermesHome::root_for(
                    &super::connector_dir(&o.data_dir),
                    &a.id,
                )
                .ok()
            });
            HermesStatus::self_run_refused(home.as_deref())
        }),
        _ => None,
    }
}

/// Run every check, in order.
pub async fn run(o: &DoctorOptions) -> Vec<Check> {
    let mut out = Vec::new();
    let data_dir = &o.data_dir;
    let path = o
        .config
        .clone()
        .unwrap_or_else(|| super::config_path(data_dir));
    out.push(if super::is_running(data_dir) {
        Check::pass("Connector", format!("running on {}", data_dir.display()))
    } else {
        Check::pass(
            "Connector",
            format!("not running on {}", data_dir.display()),
        )
    });
    // The supervisor's report (#289): tasks restarted, inbox rows set aside.
    let health = match super::supervise::health(data_dir) {
        Ok(h) => h,
        Err(e) => {
            out.push(Check::warn(
                "Connector tasks",
                format!("could not read the connector's health report: {e}"),
                "run the doctor again; if it keeps failing, the connector's wire store may be damaged",
            ));
            super::supervise::Health::default()
        }
    };
    if health.restarts > 0 || !health.down.is_empty() {
        out.push(Check::warn(
            "Connector tasks",
            format!(
                "{} restart(s) of a connector task since it started{}",
                health.restarts,
                if health.down.is_empty() {
                    String::new()
                } else {
                    format!("; down now: {}", health.down.join(", "))
                }
            ),
            "a task panicked and was restarted; the connector log has the reason. If it keeps happening, report it",
        ));
    }
    if health.poisoned > 0 {
        let which: Vec<String> = health
            .set_aside
            .iter()
            .map(super::supervise::SetAside::describe)
            .collect();
        out.push(Check::warn(
            "Inbox rows set aside",
            format!(
                "{} message(s) or delivery(ies) could not be processed (the connector failed on them) and were set aside, nothing was sent to the device: {}",
                health.poisoned,
                which.join(", ")
            ),
            "for a pair.remove, `batonly pair remove <device>` finishes the unpairing; for an identity.update the old key stays pinned. `batonly connector clear-set-aside` forgets the records",
        ));
    }
    let cfg = if path.exists() {
        match ConnectorConfig::load(&path) {
            Ok(c) => {
                out.push(Check::pass(
                    "Connector config",
                    format!("{} (agent {})", path.display(), c.agents[0].id),
                ));
                Some(c)
            }
            Err(e) => {
                out.push(config_load_failure(&e.to_string(), &path));
                None
            }
        }
    } else {
        out.push(Check::fail(
            "Connector config",
            format!("{} does not exist", path.display()),
            "write one with `batonly connector init`",
        ));
        None
    };
    if let Some(cfg) = &cfg {
        // First: the names it finds are noted for the child scrub before
        // any runtime check starts a child.
        starter_key(&mut out, cfg);
        mode3_wrapper(&mut out, cfg, &o.data_dir);
        runtime(&mut out, cfg, o).await;
        copies(&mut out, cfg, o).await;
    }
    // A file that does not load still says which relay `run` is told to
    // use (a refused relay is itself a reason it does not load).
    let configured = match &cfg {
        Some(c) => c.relay.clone(),
        None => ConnectorConfig::raw_relay(&path),
    };
    relay(&mut out, configured.as_deref(), o).await;
    key_storage(&mut out, &o.data_dir);
    paired_devices(&mut out, &o.data_dir);
    pairs_waiting(&mut out, &o.data_dir);
    out.extend(super::own_rotation_doctor::checks_now(&o.data_dir));
    out
}

/// The `Connector config` failure for a file that does not load (#1392).
/// A file with no `[[agents]]` says plainly what is missing and what to
/// add, and that the other checks wait for it (the runtime checks need the
/// agent, so none can run before it is there); any other error keeps the
/// general advice.
fn config_load_failure(error: &str, path: &Path) -> Check {
    // Steerer, 16 Dec (option A): friends' copies on a key for another
    // endpoint than OpenRouter's do not start. Dee's line and fix, with the
    // file's full path; never the key.
    if error.contains(super::config::COPIES_NEED_OPENROUTER_CODE) {
        return Check::fail(
            "Connector config",
            super::config::COPIES_NEED_OPENROUTER,
            super::config::COPIES_NEED_OPENROUTER_FIX
                .replace("{path}", &path.display().to_string()),
        )
        .with_code(super::config::COPIES_NEED_OPENROUTER_CODE, Vec::new());
    }
    // Item 1039 (Dee, 16 Dec): the two stop messages say the same words here
    // as the load error does, with the fix that says what to remove (the
    // agent id the load adds at the end is for the log, not for this line).
    if let Some(m) = super::config::stop_message(error) {
        return Check::fail("Connector config", m.text, m.fix).with_code(m.code, Vec::new());
    }
    if error.contains(NO_AGENTS) {
        return Check::fail(
            "Connector config",
            format!(
                "{error}. The file has no [[agents]] entry: the connector shares one agent and needs it described there, so the runtime checks (Hermes, OpenClaw and the model) are not run until it is added"
            ),
            "add an agent to connector.toml, for example the three lines [[agents]], id = \"research\", name = \"Research\"; then run the doctor again",
        );
    }
    let check = Check::fail(
        "Connector config",
        error,
        "fix the file; `batonly connector run --help` shows the format",
    );
    // C104: a file with no `[runtime]` section.
    if error.contains(RUNTIME_MISSING_TEXT) {
        return check.with_code(CONNECTOR_RUNTIME_MISSING, Vec::new());
    }
    check
}

/// What the config loader says for a `connector.toml` with no `[runtime]`.
const RUNTIME_MISSING_TEXT: &str = "missing field `runtime`";

/// Dee's `PASS` line (16 Dec) when friends' copies on the owner's OpenRouter
/// key take the key box's routing although `[runtime.model]` names another
/// model: their cards run on Batonly's models (Steerer, 16 Dec). `None`
/// when the model is one of Batonly's or the routing does not apply.
fn copies_model_line(cfg: &ConnectorConfig, m: &super::config::HermesModel) -> Option<Check> {
    (cfg.friends_route_on(m) && !batonly_proxy::friends::FRIENDS_MODELS.contains(&m.model.as_str()))
        .then(|| Check::pass("OpenClaw model", super::config::COPIES_USE_BATONLY_MODELS))
}

/// The text of the config error for a file with no `[[agents]]`.
const NO_AGENTS: &str = "configure at least one [[agents]]";

/// Mode 3 is set up, but the program the connector runs has no `batonly-ssh`
/// beside it (the `batonly` inside the desktop app has none), so the
/// connector leaves Mode 3 off. The program is the installed service unit's
/// for this data folder, else, for a connector run by hand, this program when
/// it is the `batonly` command (not the desktop app, which runs the doctor
/// in-process). Says nothing when Mode 3 is not set up, the wrapper is
/// there, or the program is not known.
fn mode3_wrapper(out: &mut Vec<Check>, cfg: &ConnectorConfig, data_dir: &Path) {
    let program = crate::service::installed_program(data_dir).or_else(|| {
        std::env::current_exe()
            .ok()
            .filter(|p| p.file_stem().is_some_and(|n| n == "batonly"))
    });
    if super::config::mode3_wrapper_missing(
        cfg,
        &super::connector_dir(data_dir),
        program.as_deref(),
    ) {
        out.push(Check::warn(
            "Mode 3 wrapper",
            "Mode 3 is set up, but `batonly-ssh` is not next to the `batonly` program this connector runs, so Mode 3 stays off",
            "run the connector from the command-line `batonly` archive (it has `batonly-ssh` beside it): `batonly connector service install` from that copy",
        ));
    }
}

/// Where this connector's device and encryption keys are (#470): the OS
/// key store, or owner-only files.
#[derive(Debug, PartialEq, Eq)]
enum KeyHome {
    Files,
    /// The OS key store, by its name ("the macOS login keychain"), or why
    /// it can't be opened.
    Os(Result<String, String>),
}

/// The `Key storage` row. Read-only: the record in `keys/` is read, the
/// keys never are, and nothing is moved (the connector moves them when it
/// starts). Nothing is said before the connector has made its keys.
fn key_storage(out: &mut Vec<Check>, data_dir: &Path) {
    let dir = data_dir.join("keys");
    match batonly_core::crypto::DeviceKeyStore::recorded_location(&dir) {
        Ok(None) => {}
        Ok(Some(batonly_core::crypto::KeyLocation::Files)) => {
            out.push(key_storage_check(&dir, KeyHome::Files));
        }
        Ok(Some(batonly_core::crypto::KeyLocation::OsStore)) => {
            let name = batonly_core::crypto::native_backend(batonly_core::crypto::KEY_STORE_SERVICE)
                .map(|b| b.name().to_owned())
                .map_err(|e| e.to_string());
            out.push(key_storage_check(&dir, KeyHome::Os(name)));
        }
        Err(e) => out.push(Check::fail(
            "Key storage",
            format!("{}: {e}", dir.display()),
            "the folder must be yours and closed to others (`chmod 700`), and `key-location.key` must be the file Batonly wrote; the connector does not start while it can't tell where its keys are",
        )),
    }
}

fn key_storage_check(dir: &Path, home: KeyHome) -> Check {
    match home {
        KeyHome::Files => Check::pass(
            "Key storage",
            format!(
                "owner-only files in {}. The connector moves them into the OS key store when it starts where one can be used (a login session on macOS and Windows, a desktop session on Linux) and says why in its log when it can't; a server without one keeps files",
                dir.display()
            ),
        ),
        KeyHome::Os(Ok(name)) => Check::pass(
            "Key storage",
            format!(
                "in {name}. The doctor does not read the keys: a connector that can't open them says so and does not start"
            ),
        ),
        KeyHome::Os(Err(why)) => Check::fail(
            "Key storage",
            format!("the keys were moved into the OS key store, which can't be opened here: {why}"),
            "start the connector in the same user's login session (macOS: `security unlock-keychain`, then start it again; Linux: a desktop session with its keyring unlocked). A connector started before login, over SSH, or by a system service can't reach it. If the key store has lost the keys, restore it from a backup. Do not delete `keys/key-location.key` or the data folder: that makes a new identity, and every pairing is lost",
        ),
    }
}

/// 12Q-B-02: `[starter]`'s key source: which one is configured, and whether
/// it can be used (a file: a regular file of yours, owner-only, holding an
/// OpenRouter key; a variable: set in this shell). Never the key. Nothing is
/// said without `[starter]`.
fn starter_key(out: &mut Vec<Check>, cfg: &ConnectorConfig) {
    starter_key_with(out, cfg, &|| std::env::vars_os().collect());
}

/// [`starter_key`] with the inherited environment given. A variable found
/// to hold the key file's key is noted for the child scrub (12Q-B-02), so
/// children of `doctor` and of the set-up commands lose it too.
fn starter_key_with(
    out: &mut Vec<Check>,
    cfg: &ConnectorConfig,
    inherited: &dyn Fn() -> Vec<(std::ffi::OsString, std::ffi::OsString)>,
) {
    use crate::starter_key::State;
    let Some(r) = cfg
        .starter
        .as_ref()
        .and_then(|s| crate::starter_key::report(s, &|v| std::env::var(v).ok(), inherited))
    else {
        return;
    };
    for n in &r.leftover_env {
        crate::starter::note_key_env(n);
    }
    let detail = r.describe();
    out.push(match r.state {
        State::Usable if !r.leftover_env.is_empty() => Check::warn(
            "Starter key",
            detail,
            "unset the variable(s) named; if the service was installed with `--env`, run `batonly connector service install` again so its unit no longer holds the key",
        ),
        State::Usable => Check::pass("Starter key", detail),
        State::EnvNotSet => Check::warn(
            "Starter key",
            detail,
            "a key file is safer: `batonly starter key set`, then api_key_file under [starter]; or export the variable (the service has its own copy if it was installed with `--env`)",
        ),
        State::Unusable(_) => Check::fail(
            "Starter key",
            detail,
            "`batonly starter key set` writes a correct key file (the key is read from standard input); `batonly starter key status` shows where it stands",
        ),
    });
}

/// A `WARN  Unpairing` naming the pairs that wait on their agent copies
/// (#786): they are unpaired, but ending their requester failed, so the
/// pin is kept and the connector retries with a growing wait. Nothing is
/// said when none waits.
fn pairs_waiting(out: &mut Vec<Check>, data_dir: &Path) {
    let waiting = super::peers::pairs_waiting_on_copies(data_dir);
    if waiting.is_empty() {
        return;
    }
    out.push(Check::warn(
        "Unpairing",
        format!(
            "{} unpaired {} still waiting on {} agent copies: {}",
            waiting.len(),
            if waiting.len() == 1 { "device is" } else { "devices are" },
            if waiting.len() == 1 { "its" } else { "their" },
            waiting
                .iter()
                .map(|w| batonly_core::log::untrusted(w))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        "the connector retries by itself, and no grant is issued to them meanwhile; if it keeps failing, see the connector's log",
    ));
}

/// A `WARN  Paired device` for each paired device whose pinned encryption
/// key can't be used (`peer_key_unusable {peer}`): it needs pairing again.
/// `run` serves the others; nothing is sent to it and its tasks are
/// refused. Nothing is said when every key can be used.
fn paired_devices(out: &mut Vec<Check>, data_dir: &Path) {
    let (peers, _) = DataDir::new(data_dir).load_peers();
    for p in peers.iter().filter(|p| p.record.enc_key_invalid()) {
        let r = &p.record;
        let who = r.name.as_deref().map_or_else(
            || r.device_id.to_string(),
            |n| format!("{} ({})", batonly_core::log::untrusted(n), r.device_id),
        );
        out.push(
            Check::warn(
                "Paired device",
                format!(
                    "Paired device {who} needs pairing again: its encryption key can't be used, so nothing can be sent to it and no task from it is accepted"
                ),
                format!(
                    "ask its user to unpair this computer (`batonly pair remove`, or Devices > Unpair in the app), then pair again; or wait for it to send a newer key, which clears this. `batonly grant revoke {}` frees its agents now",
                    r.device_id
                ),
            )
            .with_code(PEER_KEY_UNUSABLE, vec![("peer", r.device_id.to_string())]),
        );
    }
}

/// The installed service file (this folder's) still sets a model key variable
/// although `[runtime.model]` reads the key from a file (G3): the manager
/// would start it at login with the key in clear. A warning, with the fix.
fn service_file_check(out: &mut Vec<Check>, cfg: &ConnectorConfig, o: &DoctorOptions) {
    use crate::service::Platform;
    let (Some(home), Ok(platform)) = (std::env::home_dir(), Platform::current()) else {
        return;
    };
    let xdg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    service_file_check_at(out, cfg, o, platform, &home, xdg.as_deref());
}

/// [`service_file_check`] with the place of the service file given.
pub(crate) fn service_file_check_at(
    out: &mut Vec<Check>,
    cfg: &ConnectorConfig,
    o: &DoctorOptions,
    platform: crate::service::Platform,
    home: &Path,
    xdg: Option<&Path>,
) {
    let (RuntimeConfig::Hermes { model: Some(m), .. }
    | RuntimeConfig::Openclaw { model: Some(m), .. }) = &cfg.runtime
    else {
        return;
    };
    if m.api_key_file.is_none() {
        return;
    }
    if crate::service::model_key_in_installed_unit(platform, home, xdg, &o.data_dir) {
        out.push(
            Check::warn(
                "Service file",
                "the installed service file still holds the model key in clear, although connector.toml reads it from api_key_file; Batonly will not start it again until it is rewritten (the service manager may still start it at login)",
                "run `batonly connector service install` again, without `--env` for the model key",
            )
            .with_code(SERVICE_HOLDS_MODEL_KEY, Vec::new()),
        );
    }
}

#[allow(clippy::too_many_lines)] // one arm per runtime, each a list of its checks
async fn runtime(out: &mut Vec<Check>, cfg: &ConnectorConfig, o: &DoctorOptions) {
    service_file_check(out, cfg, o);
    if let Err(e) =
        check_fake_runtime_allowed(&cfg.runtime, std::env::var_os(ALLOW_FAKE_RUNTIME_ENV))
    {
        out.push(Check::fail(
            "Runtime",
            e,
            "set [runtime] kind = \"openclaw\" or \"hermes\" (`batonly connector init` writes either)",
        ));
        return;
    }
    let cdir = super::connector_dir(&o.data_dir);
    let agent = &cfg.agents[0].id;
    match &cfg.runtime {
        RuntimeConfig::Fake { .. } => out.push(Check::warn(
            "Runtime",
            "fake: tasks are answered by a stand-in, not an agent",
            "for tests only",
        )),
        RuntimeConfig::Boxed {} => {
            let checked = crate::box_paths::resolve_box_root(&o.data_dir)
                .and_then(|root| crate::box_paths::BoxPaths::new(root).load_setup());
            out.push(boxed_setup_check(checked));
        }
        RuntimeConfig::Openclaw {
            gateway_url,
            config_path,
            state_dir,
            model,
            ..
        } => {
            let written = openclaw_written_lookup(&cfg.runtime);
            let lookup = lookup_check(out, cfg, agent, &cdir, written);
            openclaw(out, o, &cdir, agent, cfg, lookup.as_ref()).await;
            // Per-requester copies call `[runtime.model]` through the Mode 1
            // proxy: a key file is checked as Hermes's is.
            if cfg
                .agents
                .iter()
                .any(|a| cfg.isolation_of(&a.id) == Isolation::PerRequester)
                && let Some((m, file)) = model
                    .as_ref()
                    .and_then(|m| m.api_key_file.as_deref().map(|f| (m, f)))
            {
                out.push(model_key_file_check(
                    "OpenClaw model",
                    m,
                    file,
                    &cdir,
                    cfg!(windows),
                ));
            }
            out.extend(model.as_ref().and_then(|m| copies_model_line(cfg, m)));
            if let Ok((p, _)) =
                super::config::openclaw_paths(config_path.as_ref(), state_dir.as_ref(), gateway_url)
            {
                let store = super::task_store_read_only(&cdir).ok().flatten();
                let known = |id: &crate::instances::InstanceId| {
                    store
                        .as_ref()
                        .is_some_and(|s| matches!(s.instance(id), Ok(Some(_))))
                };
                out.extend(foreign_provider_check(&p, &known));
            }
            model_login(out, &detect_model_login(&o.data_dir, cfg).await, cfg);
            // Only Windows adds the line, so only Windows reads the files.
            let none = cfg!(windows) && {
                let c = cfg.clone();
                tokio::task::spawn_blocking(move || super::model_login::has_no_account(&c))
                    .await
                    .unwrap_or(false)
            };
            out.extend(no_account_line(cfg!(windows), none));
        }
        RuntimeConfig::Hermes {
            hermes_bin,
            model,
            allow_unreviewed_runtime_version,
            allow_hermes_install_env,
            ..
        } => {
            let written = hermes_written_lookup(&cdir, agent);
            let lookup = lookup_check(out, cfg, agent, &cdir, written);
            let h = HermesInput {
                lookup,
                allow_install_env: *allow_hermes_install_env,
                cdir: &cdir,
                agent,
                hermes_bin: hermes_bin.as_deref(),
                model: model.as_ref(),
                mode2: cfg.mode2.is_some(),
                allow_unreviewed: *allow_unreviewed_runtime_version,
                copies: cfg.isolation_of(agent) == Isolation::PerRequester,
                service_env: o.service_env,
            };
            // A0b (#68): check the version before the model/setup checks, so
            // an unsupported Hermes names the version found and the one that
            // works instead of asking to set it up.
            let mut release = Vec::new();
            // `hermes --version` and git run on a blocking thread.
            let version_refused = hermes_release(&mut release, &h).await;
            out.extend(release);
            if version_refused {
                return;
            }
            hermes(out, &h);
            model_login(out, &detect_model_login(&o.data_dir, cfg).await, cfg);
            // A copies agent has no shared home: its copies' homes are the
            // ones a requester's agent sees, under the same data directory.
            // The line says whether they are inside B's home, and names no
            // path (no home path in a copies line).
            if h.copies {
                copies_homes_path_check(out, o, &cdir);
            } else if let Ok(home) =
                crate::runtime::hermes::profile::HermesHome::root_for(&cdir, agent)
            {
                prompt_path(
                    out,
                    o,
                    "Data directory",
                    "the shared agent's Hermes home",
                    &home,
                    crate::runtime::DATA_DIR_REMEDY,
                );
            }
        }
    }
}

/// The boxed runtime's check: a completed setup is a passing
/// `box_setup_complete` line, so the app's `share_check` always has a
/// coded line to answer with without claiming Batonly reviewed the boxed
/// agent's version.
fn boxed_setup_check(
    checked: Result<crate::box_paths::BoxSetup, crate::box_paths::BoxSetupError>,
) -> Check {
    match checked {
        Ok(setup) => Check::pass(
            "Box setup",
            format!("{} setup is complete", setup.agent.id()),
        )
        .with_code(BOX_SETUP_COMPLETE, Vec::new()),
        Err(e) => Check::fail(
            "Box setup",
            e.code(),
            "finish the box setup once in the app, then turn sharing on again",
        ),
    }
}

/// The OpenClaw checks ([`crate::runtime::openclaw::doctor`]) and what
/// OpenClaw shows a requester's agent (R7).
async fn openclaw(
    out: &mut Vec<Check>,
    o: &DoctorOptions,
    cdir: &Path,
    agent: &str,
    cfg: &ConnectorConfig,
    lookup: Option<&crate::lookup::give::Launch>,
) {
    // The agent's copies (item 937): the Lockdown line then judges the
    // shared agent with the connector's own copy writes taken out.
    let copies = cfg.isolation_of(agent) == Isolation::PerRequester;
    let RuntimeConfig::Openclaw {
        gateway_url,
        openclaw_bin,
        node_bin,
        config_path,
        state_dir,
        allow_unreviewed_runtime_version,
        ..
    } = &cfg.runtime
    else {
        return;
    };
    let (config_path, env) = match super::config::openclaw_paths(
        config_path.as_ref(),
        state_dir.as_ref(),
        gateway_url,
    ) {
        Ok(p) => p,
        Err(e) => {
            out.push(Check::fail(
                "OpenClaw config",
                e.0,
                "set [runtime] config_path to the openclaw.json of the gateway to share",
            ));
            return;
        }
    };
    let Some((mut control, resolved_bin)) = openclaw_program_checks(
        out,
        super::config::openclaw_control_off_thread(
            openclaw_bin.as_ref(),
            node_bin.as_deref(),
            env,
            cdir,
        )
        .await,
    ) else {
        return;
    };
    // The CLI loads a `.env` from its cwd: not a shared temporary folder
    // before the connector has made its own.
    if !cdir.is_dir() {
        control.cwd = Some(PathBuf::from("/"));
    }
    control.call_timeout = CLI_WAIT;
    // The port OpenClaw's own config and environment give the gateway
    // (a profile's folder as the state directory gives its port), to say
    // so when gateway_url points elsewhere.
    let root = std::fs::read_to_string(&config_path)
        .ok()
        .and_then(|t| json5::from_str::<serde_json::Value>(&t).ok());
    let profile = control
        .env
        .iter()
        .find(|(k, _)| k == "OPENCLAW_STATE_DIR")
        .and_then(|(_, v)| super::setup::profile_of(Path::new(v), None));
    let (config_port, _) = super::setup::openclaw_gateway_port(
        root.as_ref(),
        &|k| std::env::var_os(k),
        profile.as_deref(),
    );
    let input = crate::runtime::openclaw::doctor::DoctorInput {
        lookup,
        gateway_url,
        agent_id: agent,
        config_path: &config_path,
        config_port,
        allow_unreviewed: *allow_unreviewed_runtime_version,
        records_dir: cdir,
        gateway_wait: o.gateway_wait,
        copies,
        copies_retry: copies && super::copies_wait_for_openclaw(&o.data_dir),
        connector_running: super::is_running(&o.data_dir),
    };
    out.extend(crate::runtime::openclaw::doctor::checks(&input, &control).await);
    // R7: what OpenClaw shows a requester's agent in every prompt.
    out.push(Check::warn(
        "Computer name",
        "OpenClaw puts this computer's name in every prompt of the shared agent (Runtime: host=...); on a Mac that is the Computer Name, by default \"<your full name>'s MacBook ...\"",
        "rename the computer (macOS: System Settings > General > About > Name; Linux: `hostnamectl set-hostname <name>`), then restart the OpenClaw gateway",
    ));
    let workspace = cdir
        .join(crate::lockdown::OPENCLAW_SHARED_WORKSPACE_DIR)
        .join(agent);
    prompt_path(
        out,
        o,
        "Data directory",
        "the shared agent's workspace",
        &workspace,
        crate::runtime::DATA_DIR_REMEDY,
    );
    if let Some(real) = &resolved_bin {
        prompt_path(
            out,
            o,
            "OpenClaw install",
            "OpenClaw's install (the prompt's Docs:/Source: lines)",
            real,
            "install OpenClaw outside your home (e.g. a system-wide npm prefix)",
        );
    }
}

/// [`super::model_login::detect`] on a blocking thread: it reads files and
/// SQLite.
async fn detect_model_login(
    data_dir: &Path,
    cfg: &ConnectorConfig,
) -> crate::runtime::subscription::Detection {
    let (data_dir, cfg) = (data_dir.to_path_buf(), cfg.clone());
    tokio::task::spawn_blocking(move || super::model_login::detect(&data_dir, &cfg))
        .await
        .unwrap_or_else(|_| {
            crate::runtime::subscription::Detection::not_checked(
                "the check stopped before it finished",
            )
        })
}

/// #525: a `WARN  Model login` per personal-subscription login the shared
/// agent's model can use (`subscription_login_warning {provider}`, also as
/// `code` and `params` in `--json`), with the fix; a `SKIP` naming what
/// could not be checked; otherwise a pass, which says what this check can
/// never see.
fn model_login(
    out: &mut Vec<Check>,
    d: &crate::runtime::subscription::Detection,
    cfg: &ConnectorConfig,
) {
    use crate::runtime::subscription::{SUBSCRIPTION_LOGIN_FIX, SUBSCRIPTION_LOGIN_WARNING};
    for l in &d.logins {
        out.push(
            Check::warn(
                "Model login",
                format!(
                    "{SUBSCRIPTION_LOGIN_WARNING} {{provider={}}}: {}",
                    l.provider,
                    l.message()
                ),
                SUBSCRIPTION_LOGIN_FIX,
            )
            .with_code(
                SUBSCRIPTION_LOGIN_WARNING,
                vec![("provider", l.provider.as_str().to_owned())],
            ),
        );
    }
    if !d.not_checked.is_empty() {
        out.push(Check::skip(
            "Model login",
            format!(
                "not checked whether the shared agent's model can use a personal subscription login: {}",
                d.not_checked.join("; ")
            ),
        ));
    } else if d.logins.is_empty() {
        let mut detail = if cfg.mode2.is_some() {
            "Mode 2: the shared agent's model is the loopback proxy, not your login".to_owned()
        } else {
            "no personal subscription login found that the shared agent's model can use".to_owned()
        };
        for l in &d.limits {
            detail.push_str("; not checked: ");
            detail.push_str(l);
        }
        out.push(Check::pass("Model login", detail));
    }
}

/// The code of the `OpenClaw account` warning in `--json` (item 1039).
pub const OPENCLAW_NO_ACCOUNT: &str = "openclaw_no_account";

/// Item 1039, Dee's words (16 Dec): on Windows Batonly can't give a friend a
/// model of its own, so OpenClaw must be signed in on its own. A WARN (Steerer,
/// 16 Dec: files can't rule out a token in the gateway's own environment, so
/// it never fails the check) only when it is certain OpenClaw has no AI
/// account at all (`none`, from [`super::model_login::has_no_account`]); a
/// personal subscription gets no line here (the first turn-on warning covers
/// it), an API key none (C85's line covers it), and anything not known none.
pub const OPENCLAW_NO_ACCOUNT_LINE: &str = "Batonly can't find an AI account in your OpenClaw settings. If your friend's cards don't get done, OpenClaw may need one: on Windows, Batonly can't give your friend a model of its own.";
/// Its fix.
pub const OPENCLAW_NO_ACCOUNT_FIX: &str =
    "Set OpenClaw up with your own AI account in OpenClaw's own setup, then run the check again.";

#[must_use]
pub fn no_account_line(windows: bool, none: bool) -> Option<Check> {
    (windows && none).then(|| {
        Check::warn(
            "OpenClaw account",
            OPENCLAW_NO_ACCOUNT_LINE,
            OPENCLAW_NO_ACCOUNT_FIX,
        )
        .with_code(OPENCLAW_NO_ACCOUNT, Vec::new())
    })
}

/// B5I-01: providers in OpenClaw's config named like a copy's
/// (`batonly-proxy-…`) that Batonly did not write: B's own, left alone by
/// every clean-up. Names only, no contents.
fn foreign_provider_check(
    config_path: &Path,
    known: &dyn Fn(&crate::instances::InstanceId) -> bool,
) -> Option<Check> {
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(config_path).ok()?).ok()?;
    let names = crate::runtime::openclaw::instances::foreign_copy_providers(&v, known);
    (!names.is_empty()).then(|| {
        Check::warn(
            "OpenClaw providers",
            format!(
                "{} named like a Batonly copy's but Batonly cannot claim it (not what it writes, or a copy it never recorded): Batonly leaves it alone",
                names.join(", ")
            ),
            "rename it: Batonly reserves provider names starting batonly-proxy-",
        )
    })
}

/// R7 for the copies' Hermes homes ([`prompt_path`] without the path: the
/// copies' lines name no path). A warning when the homes' folder is inside
/// B's home directory, a pass when it is not or B's home is not known.
fn copies_homes_path_check(out: &mut Vec<Check>, o: &DoctorOptions, cdir: &Path) {
    let Some(home) = &o.home else {
        return;
    };
    let mut homes = cdir.to_path_buf();
    homes.extend(crate::runtime::hermes::profile::HERMES_INSTANCE_HOMES_DIR.split('/'));
    out.push(
        if crate::runtime::prompt_path_warning("", &homes, home, "").is_some() {
            Check::warn(
                "Data directory",
                "the copies' Hermes homes are inside your home directory, and the runtime shows their path to requesters' agents in every prompt, so they can learn your login name",
                crate::runtime::DATA_DIR_REMEDY,
            )
        } else {
            Check::pass(
                "Data directory",
                "the copies' Hermes homes are outside your home directory",
            )
        },
    );
}

/// R7: [`crate::runtime::prompt_path_warning`] as a check.
fn prompt_path(
    out: &mut Vec<Check>,
    o: &DoctorOptions,
    name: &'static str,
    what: &str,
    path: &Path,
    remedy: &str,
) {
    let Some(home) = &o.home else {
        return;
    };
    match crate::runtime::prompt_path_warning(what, path, home, remedy) {
        Some(w) => {
            let w = w.strip_prefix("batonly-connector: warning: ").unwrap_or(&w);
            let (detail, fix) = w.split_once(". To keep it out, ").unwrap_or((w, ""));
            out.push(Check::warn(name, detail, fix));
        }
        None => out.push(Check::pass(
            name,
            format!("{} is outside your home directory", path.display()),
        )),
    }
}

#[allow(clippy::struct_excessive_bools)] // the settings the checks read
struct HermesInput<'a> {
    cdir: &'a Path,
    agent: &'a str,
    hermes_bin: Option<&'a Path>,
    model: Option<&'a super::config::HermesModel>,
    mode2: bool,
    allow_unreviewed: bool,
    /// `[runtime] allow_hermes_install_env`.
    allow_install_env: bool,
    /// The agent is served with a copy per requester: there is no shared
    /// Hermes home to read (each copy has its own), so none is looked for.
    copies: bool,
    /// [`DoctorOptions::service_env`].
    service_env: bool,
    /// The agent's lookups (C62): how the lookup tool is started when they
    /// are on, so the home is judged as the connector writes it.
    lookup: Option<crate::lookup::give::Launch>,
}

/// The agent's lookups (C62): `None` when off. When on, how this connector
/// starts the tool; when this process is not the connector's own program
/// (the app runs `doctor` in its own process), the program the settings
/// already name, if it is Batonly's ([`crate::lookup::give::Launch::written`]
/// of `written`, the command they hold). When neither is known, a warning says the tool is
/// checked when the connector starts, and the settings are judged with
/// lookups off.
fn lookup_check(
    out: &mut Vec<Check>,
    cfg: &super::config::ConnectorConfig,
    agent: &str,
    cdir: &Path,
    written: Option<String>,
) -> Option<crate::lookup::give::Launch> {
    match cfg.lookup_launch(agent, cdir) {
        Ok(l) => l,
        Err(e) => {
            let data_dir = cdir.parent().unwrap_or(cdir);
            if let Some(l) =
                written.and_then(|c| crate::lookup::give::Launch::written(&c, data_dir, agent))
            {
                return Some(l);
            }
            out.push(Check::warn(
                "Lookups",
                format!(
                    "the lookup tool could not be checked from this program: {}",
                    e.0
                ),
                "start the connector: it writes and checks the lookup tool when it starts",
            ));
            None
        }
    }
}

/// The lookup tool's command a shared Hermes home names (C62), if any.
fn hermes_written_lookup(cdir: &Path, agent: &str) -> Option<String> {
    let root = crate::runtime::hermes::profile::HermesHome::root_for(cdir, agent).ok()?;
    let text = std::fs::read_to_string(root.join("config.yaml")).ok()?;
    let doc = yaml_rust2::YamlLoader::load_from_str(&text).ok()?;
    doc.first()?["mcp_servers"][crate::lookup::give::SERVER]["command"]
        .as_str()
        .map(str::to_owned)
}

/// The lookup tool's command the OpenClaw config names (C62), if any.
fn openclaw_written_lookup(runtime: &RuntimeConfig) -> Option<String> {
    let RuntimeConfig::Openclaw {
        config_path,
        state_dir,
        gateway_url,
        ..
    } = runtime
    else {
        return None;
    };
    let (path, _) =
        super::config::openclaw_paths(config_path.as_ref(), state_dir.as_ref(), gateway_url)
            .ok()?;
    let text = std::fs::read_to_string(path).ok()?;
    let root: serde_json::Value = json5::from_str(&text).ok()?;
    root.pointer(&format!(
        "/mcp/servers/{}/command",
        crate::lookup::give::SERVER
    ))?
    .as_str()
    .map(str::to_owned)
}

/// A home inside a git work tree.
fn hermes_setup_warnings(out: &mut Vec<Check>, h: &HermesInput<'_>) {
    use crate::runtime::hermes::profile::HermesHome;
    if let Ok(root) = HermesHome::root_for(h.cdir, h.agent)
        && let Some(repo) = crate::runtime::enclosing_git_root(&root)
    {
        out.push(Check::warn(
            "Hermes home",
            format!(
                "{} is inside the git repository {}",
                root.display(),
                repo.display()
            ),
            "put the connector's data directory outside that repository (--data-dir or BATONLY_DATA_DIR)",
        ));
    }
}

/// `p` without a verbatim `\\?\` prefix before a drive (what `canonicalize`
/// adds on Windows), so two spellings of one local folder compare equal.
fn plain(p: &Path) -> PathBuf {
    let t = p.to_string_lossy();
    match t.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => p.to_path_buf(),
    }
}

/// The "Hermes model" line for a model whose key is in a file: a pass naming
/// the key file as the source, a failure with its fix when the file cannot
/// be used, and, on Windows (`windows`), a warning for a file outside the
/// connector's data folder (CN-15: there is no owner or list check there, so
/// only the data folder is known to be owner-only).
pub(crate) fn model_key_file_line(
    m: &super::config::HermesModel,
    file: &Path,
    cdir: &Path,
    windows: bool,
) -> Check {
    model_key_file_check("Hermes model", m, file, cdir, windows)
}

/// [`model_key_file_line`] under a check's own name (OpenClaw's per-requester
/// copies read the same `[runtime.model]` key).
pub(crate) fn model_key_file_check(
    name: &'static str,
    m: &super::config::HermesModel,
    file: &Path,
    cdir: &Path,
    windows: bool,
) -> Check {
    match crate::mode2::check_model_key_file(file) {
        Err(why) => Check::fail(
            name,
            why,
            "make the key file a plain file of yours, readable by nobody else (chmod 600), holding only the key",
        )
        .with_code(MODEL_KEY_FILE_UNUSABLE, Vec::new()),
        Ok(())
            if windows
                && (file
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
                    || !cdir.parent().is_some_and(|data| plain(file).starts_with(plain(data)))) =>
        {
            Check::warn(
                name,
                format!(
                    "{}/{} (key from its key file, which is outside Batonly's data folder: Windows does not check who can read it)",
                    m.provider, m.model
                ),
                "move the key file into Batonly's data folder, which only you can read",
            )
            .with_code(MODEL_KEY_FILE_OUTSIDE_DATA_FOLDER, Vec::new())
        }
        Ok(()) => Check::pass(
            name,
            format!("{}/{} (key from its key file)", m.provider, m.model),
        ),
    }
}

/// The code of the warning for an installed service file that still holds
/// the model key (G3).
pub const SERVICE_HOLDS_MODEL_KEY: &str = "service_holds_model_key";

/// The Hermes checks for a model, for the tests of another module (G3: the
/// "Hermes model" line). Unix only, like its tests (the key file's owner and
/// mode rules).
#[cfg(all(test, unix))]
pub(crate) fn hermes_checks_for_test(
    cdir: &Path,
    model: &super::config::HermesModel,
) -> Vec<Check> {
    hermes_checks_with_env_for_test(cdir, model, false)
}

/// [`hermes_checks_for_test`], with [`DoctorOptions::service_env`] given.
#[cfg(all(test, unix))]
pub(crate) fn hermes_checks_with_env_for_test(
    cdir: &Path,
    model: &super::config::HermesModel,
    service_env: bool,
) -> Vec<Check> {
    let mut out = Vec::new();
    hermes(
        &mut out,
        &HermesInput {
            cdir,
            agent: "research",
            hermes_bin: None,
            model: Some(model),
            mode2: false,
            allow_unreviewed: false,
            allow_install_env: false,
            copies: false,
            service_env,
            lookup: None,
        },
    );
    out
}

fn hermes(out: &mut Vec<Check>, h: &HermesInput<'_>) {
    use crate::runtime::hermes::profile::HermesHome;
    if h.mode2 && h.model.is_some() {
        out.push(Check::fail(
            "Hermes settings",
            "Mode 2 needs no [runtime.model]",
            "remove [runtime.model]",
        ));
    }
    {
        #[cfg(any(unix, windows))]
        match crate::runtime::hermes::supervisor::hermes_program(h.hermes_bin) {
            Ok(p) => out.push(Check::pass("Hermes", p.display().to_string())),
            Err(e) => out.push(Check::fail(
                "Hermes",
                e,
                "install Hermes, or set [runtime] hermes_bin to its `hermes`",
            )),
        }
        #[cfg(not(any(unix, windows)))]
        let _ = h.hermes_bin;
        #[cfg(not(any(unix, windows)))]
        out.push(Check::fail(
            "Hermes",
            "running the Hermes gateway is supported on macOS, Linux and Windows only",
            "use the OpenClaw runtime on this platform",
        ));
        if !h.mode2 {
            match h.model {
                None => out.push(Check::fail(
                    "Hermes model",
                    "the config has no [runtime.model] table: the shared agent has no model to ask, so the connector does not start it",
                    "add a model under [runtime] in connector.toml, for example the lines [runtime.model], provider = \"openrouter\", model = \"<the model's name>\", api_key_env = \"<the variable that holds its key>\"",
                )),
                // A key file wins over the variable (G3): its refusal is a
                // failure, with the problem's code and never the file's text.
                Some(m) => match (&m.api_key_file, &m.api_key_env) {
                    (Some(file), _) => out.push(model_key_file_line(
                        m,
                        file,
                        h.cdir,
                        cfg!(windows),
                    )),
                    (None, Some(var)) if h.service_env || std::env::var_os(var).is_none() => out.push(Check::warn(
                        "Hermes model",
                        if h.service_env {
                            format!("{var} would not reach the background service, so it would stop")
                        } else {
                            format!("{var} is not set in this shell, so `batonly connector run` here would stop")
                        },
                        if h.service_env {
                            "add the key in the app".to_owned()
                        } else {
                            format!("export {var}; the service has its own copy if it was installed with `--env {var}`")
                        },
                    )
                    .with_code(MODEL_KEY_NOT_SET, Vec::new())),
                    _ => out.push(Check::pass(
                        "Hermes model",
                        format!("{}/{}", m.provider, m.model),
                    )),
                },
            }
        }
    }
    if h.copies {
        // No shared home exists for this agent; reading one would say "not
        // written yet" for a home that never will be. Each copy's home is
        // written and checked when its gateway starts.
        out.push(Check::pass(
            "Lockdown",
            "copies: this agent has no shared Hermes home; each copy's home is written and checked when its gateway starts",
        ));
        return;
    }
    hermes_setup_warnings(out, h);
    // A home the connector wrote before: the lockdown.
    let exists = HermesHome::root_for(h.cdir, h.agent).is_ok_and(|r| r.exists());
    if let Ok(root) = HermesHome::root_for(h.cdir, h.agent)
        && let Some(c) = port_sighting_check(&root, now_unix())
    {
        out.push(c);
    }
    if exists {
        out.push(hermes_lockdown_check(HermesHome::open_with_lookup(
            h.cdir,
            h.agent,
            h.lookup.clone(),
        )));
    } else {
        out.push(Check::pass(
            "Lockdown",
            "the shared agent's Hermes home is not written yet; the connector writes and checks it when it starts",
        ));
    }
}

// ---- 12c 6a2 B5i: the copies ----

/// A code or detail from a record or a runtime, printed only when it is a
/// plain lower-case code: a value of any other shape may carry a path or a
/// person's text, and is not shown.
fn plain_code(s: &str) -> Option<&str> {
    (!s.is_empty()
        && s.len() <= 48
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
    .then_some(s)
}

const MB: u64 = 1024 * 1024;

/// What the Copies block reads: the records, the limits, the disk and
/// what the running connector said of its runtime.
struct CopiesFacts<'a> {
    /// Some agent has `isolation = "per_requester"`.
    per_requester: bool,
    /// Every copy that is not purged.
    records: &'a [crate::instances::InstanceRecord],
    /// `[instances] max_instance_mb`.
    max_instance_mb: u64,
    /// `[instances] min_free_disk_mb`.
    min_free_disk_mb: u64,
    /// Free space under the connector's directory (`None`: not known).
    free_disk_mb: Option<u64>,
    /// A connector is running on the data directory.
    running: bool,
    /// The running connector's `runtime` report ([`super::CopyRouter::runtime_status`]).
    runtime: Option<&'a serde_json::Value>,
    /// Whether a running connector answered within [`RUNTIME_ASK_WAIT`].
    answer: Answer,
    /// The OpenClaw gateway line already fails as not answering (C99): the
    /// copies' "not taken in" line then stands down to "Waiting for
    /// OpenClaw." (Dee, 16 Dec), so one line fails, not two.
    gateway_down: bool,
}

/// The `Copies runtime` line while the gateway line fails as not
/// answering (C99, Dee, 16 Dec): neither a failure nor a pass, no fix.
pub const COPIES_WAITING_SHORT: &str = "Waiting for OpenClaw.";

/// Whether the running connector answered the doctor's `instance list`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    /// It answered, or no connector runs (nothing was asked).
    Given,
    /// No answer within [`RUNTIME_ASK_WAIT`].
    None,
    /// No answer, and its copies' start records that it is failing while
    /// OpenClaw is not ready ([`super::copies_wait_for_openclaw`], fresh):
    /// the command loop runs nothing until the start succeeds (item 963).
    StartWaitsForOpenClaw,
}

/// The "Copies" block (12c 6a2 B5i): counts by state, each failed copy with
/// its code and the fix, kept copies with their purge date, the disk used
/// against `max_instance_mb` and the free disk against `min_free_disk_mb`,
/// and the runtime's own state (OpenClaw: serving, `rh-none` verified;
/// Hermes: running gateways of the most, free memory).
///
/// Counts, codes, copy IDs and dates only: never a copy's content, a token
/// or a path (a code the runtime made up is shown only when it is a plain
/// code, [`plain_code`]).
#[allow(clippy::too_many_lines)] // the block's lines, in the order B reads them
fn copies_checks(f: &CopiesFacts<'_>) -> Vec<Check> {
    use crate::instances::InstanceState;
    let mut out = Vec::new();
    if !f.per_requester {
        if !f.records.is_empty() {
            out.push(
                Check::fail(
                    "Copies",
                    format!(
                        "no agent has isolation = \"per_requester\", but {} cop{} of earlier requesters remain",
                        f.records.len(),
                        if f.records.len() == 1 { "y" } else { "ies" }
                    ),
                    "`batonly connector run` refuses to start over them (per_requester_copies_remain): set isolation = \"per_requester\" again, revoke the grants and let retention end, or delete them with `batonly-connector instance purge`",
                )
                .with_code(super::PER_REQUESTER_COPIES_REMAIN_CODE, Vec::new()),
            );
        }
        return out;
    }
    let mut by_state: std::collections::BTreeMap<&'static str, usize> =
        std::collections::BTreeMap::new();
    for r in f.records {
        *by_state.entry(r.state.as_str()).or_default() += 1;
    }
    let counts = if by_state.is_empty() {
        "none yet".to_owned()
    } else {
        by_state
            .iter()
            .map(|(s, n)| format!("{s} {n}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    // Tess, 16 Dec: "PASS Copies: failed 1" read as a pass. With a failed
    // copy the counts line fails (#1811); each failed copy's own failing
    // line names the copy and why.
    out.push(if by_state.contains_key(InstanceState::Failed.as_str()) {
        Check::fail("Copies", counts, "")
    } else {
        Check::pass("Copies", counts)
    });
    for r in f
        .records
        .iter()
        .filter(|r| r.state == InstanceState::Failed)
    {
        let why = r.failed.as_ref().map_or_else(
            || "unknown".to_owned(),
            |x| {
                let code = serde_json::to_value(x.code)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .filter(|c| plain_code(c).is_some())
                    .unwrap_or_else(|| "unknown".to_owned());
                match x
                    .params
                    .get("detail_code")
                    .and_then(serde_json::Value::as_str)
                    .and_then(plain_code)
                {
                    Some(d) => format!("{code} ({d})"),
                    None => code,
                }
            },
        );
        let id = r.instance_id.as_str();
        let fix = if why.starts_with("instance_full") {
            format!(
                "the copy is over max_instance_mb: `batonly-connector instance export {id} --out <dir>` and `instance reset {id}`, or raise [instances] max_instance_mb; then `batonly-connector instance retry {id}`"
            )
        } else {
            format!("`batonly-connector instance retry {id}`; the log says why it failed")
        };
        out.push(Check::fail(
            "Copy failed",
            format!("{id}: {why}; it serves nothing"),
            fix,
        ));
    }
    for r in f.records.iter().filter(|r| {
        matches!(r.state, InstanceState::Retained | InstanceState::Held) && r.keep_until.is_some()
    }) {
        let until = r
            .keep_until
            .map(|t| t.to_string().chars().take(10).collect::<String>())
            .unwrap_or_default();
        out.push(Check::pass(
            "Copy kept",
            format!(
                "{} is {} until {until}, then deleted",
                r.instance_id.as_str(),
                r.state.as_str()
            ),
        ));
    }
    let used: u64 = f.records.iter().map(|r| r.bytes_on_disk).sum();
    let largest = f.records.iter().map(|r| r.bytes_on_disk).max().unwrap_or(0);
    let limit = f.max_instance_mb.saturating_mul(MB);
    let over: Vec<&str> = f
        .records
        .iter()
        .filter(|r| limit > 0 && r.bytes_on_disk.saturating_mul(10) >= limit.saturating_mul(9))
        .map(|r| r.instance_id.as_str())
        .collect();
    let line = format!(
        "{} MB used by {} cop{}; the largest is {} MB of max_instance_mb {}",
        used / MB,
        f.records.len(),
        if f.records.len() == 1 { "y" } else { "ies" },
        largest / MB,
        f.max_instance_mb
    );
    out.push(if over.is_empty() {
        Check::pass("Copies disk", line)
    } else {
        Check::warn(
            "Copies disk",
            format!("{line}; at or near the limit: {}", over.join(", ")),
            "a copy at its limit stops taking new tasks (instance_full): `instance export` then `instance reset`, or raise [instances] max_instance_mb",
        )
    });
    match f.free_disk_mb {
        Some(free) if free < f.min_free_disk_mb => out.push(Check::warn(
            "Free disk",
            format!(
                "{free} MB free, less than min_free_disk_mb {}: a new grant would be refused (disk_low)",
                f.min_free_disk_mb
            ),
            "free space, `batonly-connector instance purge` a kept copy, or lower [instances] min_free_disk_mb",
        )),
        Some(free) => out.push(Check::pass(
            "Free disk",
            format!("{free} MB free (min_free_disk_mb {})", f.min_free_disk_mb),
        )),
        None => out.push(Check::skip("Free disk", "could not read the free space")),
    }
    let line = if f.answer == Answer::StartWaitsForOpenClaw {
        // Item 963: the command loop runs nothing while the start waits for
        // OpenClaw, so the start's own record says why there is no answer.
        copies_waiting_check()
    } else if f.answer == Answer::None {
        Check::warn(
            "Copies runtime",
            format!(
                "the running connector did not answer within {} s, so its runtime's state is not known",
                RUNTIME_ASK_WAIT.as_secs()
            ),
            "it may be busy starting or stuck; run the doctor again, and read the connector log if it keeps happening",
        )
    } else {
        copies_runtime_check(f.running, f.runtime)
    };
    let waiting = line
        .code
        .as_ref()
        .is_some_and(|k| k.code == COPIES_NOT_TAKEN_IN);
    out.push(if waiting && f.gateway_down {
        Check::skip("Copies runtime", COPIES_WAITING_SHORT)
    } else {
        line
    });
    out
}

#[cfg(test)]
#[path = "doctor_copy_failed_tests.rs"]
mod copy_failed_tests;

#[cfg(test)]
#[path = "doctor_c104_tests.rs"]
mod c104_tests;

#[cfg(test)]
#[path = "doctor_stop_message_tests.rs"]
mod stop_message_tests;

/// How long the doctor waits for a running connector's runtime report.
const RUNTIME_ASK_WAIT: Duration = Duration::from_secs(5);

/// What asking the running connector for its runtime's state came to.
#[derive(Debug, PartialEq)]
enum Asked {
    /// No connector runs: nothing was queued, nothing waited for.
    NotRunning,
    /// Its `runtime` report.
    Report(serde_json::Value),
    /// It answered, with no report (a runtime with nothing to say).
    Nothing,
    /// It did not answer within the bound (or the command could not be queued).
    NoAnswer,
}

/// Ask the running connector for its runtime's state through `submit`
/// (the command queue), for at most `wait` (and a second more for a
/// `submit` that does not keep its own bound). With no connector running
/// `submit` is **not called**: nothing is queued and nothing is waited for.
async fn ask_runtime<F, Fut>(running: bool, wait: Duration, submit: F) -> Asked
where
    F: FnOnce(Duration) -> Fut,
    Fut: std::future::Future<Output = Result<super::CommandOutcome, super::DaemonError>>,
{
    if !running {
        return Asked::NotRunning;
    }
    match tokio::time::timeout(wait + Duration::from_secs(1), submit(wait)).await {
        Ok(Ok(super::CommandOutcome::Done(v))) => v
            .get("runtime")
            .filter(|r| !r.is_null())
            .cloned()
            .map_or(Asked::Nothing, Asked::Report),
        _ => Asked::NoAnswer,
    }
}

/// The runtime's own state, as the running connector reported it.
/// Item 963, Dee's words (16 Dec): the copies for friends are not taken in
/// because sharing started before OpenClaw answered.
pub const COPIES_WAITING_FOR_OPENCLAW: &str = "Sharing started before OpenClaw was ready, so the copies of your agent for your friends aren't in use. Your friends can't pass cards until they are.";

/// The code of that line, for the app's check.
pub const COPIES_NOT_TAKEN_IN: &str = "copies_not_taken_in";

/// Its fix (Dee, 16 Dec), first saying how often the start asks again
/// ([`super::COPIES_START_EVERY`], the steady interval).
#[must_use]
pub fn copies_waiting_fix() -> String {
    format!(
        "Batonly tries again by itself every {} minutes. Run batonly connector service restart. Or, in the app, turn sharing off and then on again.",
        super::COPIES_START_EVERY.as_secs() / 60
    )
}

/// The `Copies runtime` line for copies that wait for OpenClaw (item 963).
fn copies_waiting_check() -> Check {
    Check::fail(
        "Copies runtime",
        COPIES_WAITING_FOR_OPENCLAW,
        copies_waiting_fix(),
    )
    .with_code(COPIES_NOT_TAKEN_IN, Vec::new())
}

fn copies_runtime_check(running: bool, runtime: Option<&serde_json::Value>) -> Check {
    let Some(rt) = runtime else {
        return Check::skip(
            "Copies runtime",
            if running {
                "the running connector reported nothing about its copies' runtime"
            } else {
                "the connector is not running: the runtime's state is read from the running connector"
            },
        );
    };
    let flag = |k: &str| rt.get(k).and_then(serde_json::Value::as_bool);
    let num = |k: &str| rt.get(k).and_then(serde_json::Value::as_u64);
    match rt.get("runtime").and_then(serde_json::Value::as_str) {
        Some("openclaw") => match (flag("serving"), flag("dead_end_verified")) {
            // Item 963: the copies could not be taken in because OpenClaw had
            // not answered when sharing started; the start asks again.
            (Some(false), _) if flag("openclaw_ready") == Some(false) => copies_waiting_check(),
            (Some(true), Some(true)) => {
                Check::pass("Copies runtime", "OpenClaw: serving; rh-none verified")
            }
            (Some(true), _) => Check::fail(
                "Copies runtime",
                "OpenClaw: serving, but rh-none or what routes to it is not as the connector wrote it",
                "do not edit rh-none, its bindings or exposeAgents in OpenClaw's config; restart the connector to write them again",
            ),
            _ => Check::warn(
                "Copies runtime",
                "OpenClaw: stopped; the copies are not synced into OpenClaw's config yet, so nothing is served",
                "wait for the connector's start to finish; if it stays so, the connector log says why",
            ),
        },
        Some("hermes") => {
            let (Some(running_n), Some(max)) = (num("running"), num("max_running")) else {
                return Check::skip("Copies runtime", "Hermes: no report");
            };
            let min = num("min_free_memory_mb").unwrap_or(0);
            let mem = num("available_memory_mb");
            let line = format!(
                "Hermes: {running_n} gateway(s) running of at most {max}; free memory {} (a start needs {min} MB)",
                mem.map_or_else(|| "unknown".to_owned(), |m| format!("{m} MB"))
            );
            if running_n >= max {
                Check::warn(
                    "Copies runtime",
                    format!(
                        "{line}; every gateway slot is in use, so a task of another copy waits"
                    ),
                    "tasks wait up to hermes_start_wait_s; raise [instances] hermes_max_running if the machine has room",
                )
            } else if mem.is_some_and(|m| m < min) {
                Check::warn(
                    "Copies runtime",
                    format!("{line}; too little to start another gateway"),
                    "close something on this machine, or lower [instances] hermes_min_free_memory_mb",
                )
            } else {
                Check::pass("Copies runtime", line)
            }
        }
        _ => Check::skip("Copies runtime", "no report"),
    }
}

/// [`copies_checks`] for the connector at `o`: the records from its task
/// store (read-only), the disk, and, with the connector running, its
/// runtime's report through the command queue.
async fn copies(out: &mut Vec<Check>, cfg: &ConnectorConfig, o: &DoctorOptions) {
    // The gateway's own line, already said above (`runtime`).
    let gateway_down = out.iter().any(|c| {
        c.status == Status::Fail
            && c.code
                .as_ref()
                .is_some_and(|k| k.code == OPENCLAW_GATEWAY_NOT_ANSWERING)
    });
    let cdir = super::connector_dir(&o.data_dir);
    let per_requester = !cfg.per_requester_agents().is_empty();
    let records = match super::task_store_read_only(&cdir) {
        Ok(None) => Vec::new(),
        Ok(Some(store)) => match store.unpurged_instances() {
            Ok(r) => r,
            Err(e) => {
                out.push(Check::warn(
                    "Copies",
                    format!("could not read the copy records: {e}"),
                    "run the doctor again; if it keeps failing, the connector's task store may be damaged",
                ));
                return;
            }
        },
        Err(e) => {
            if per_requester {
                out.push(Check::warn(
                    "Copies",
                    format!("could not read the copy records: {e}"),
                    "run the doctor again; if it keeps failing, the connector's task store may be damaged",
                ));
            }
            return;
        }
    };
    let running = super::is_running(&o.data_dir);
    let ask = serde_json::json!({"op": "instance.list"});
    let (dir, ask) = (&o.data_dir, &ask);
    let asked = ask_runtime(running && per_requester, RUNTIME_ASK_WAIT, move |wait| {
        super::submit_command(dir, ask, wait)
    })
    .await;
    let runtime = match &asked {
        Asked::Report(v) => Some(v),
        _ => None,
    };
    let free = super::copies::free_disk_mb(&cdir).ok();
    out.extend(copies_checks(&CopiesFacts {
        per_requester,
        records: &records,
        max_instance_mb: cfg.instances.max_instance_mb,
        min_free_disk_mb: cfg.instances.min_free_disk_mb,
        free_disk_mb: free,
        running,
        runtime,
        answer: if asked != Asked::NoAnswer {
            Answer::Given
        } else if super::copies_wait_for_openclaw(&o.data_dir) {
            Answer::StartWaitsForOpenClaw
        } else {
            Answer::None
        },
        gateway_down,
    }));
}

/// The `Lockdown` line for a Hermes home the connector wrote before. A home
/// whose only findings are an earlier connector's template (an A2A hint from
/// before #424, no `sessions` block from before HM-07, no `plugins` or
/// `models_dev` block from before #916) is rewritten at the
/// next connector start, so it is a warning, not "remove the home" (which
/// would also delete its `state.db`, the sessions).
fn hermes_lockdown_check(
    r: Result<
        crate::runtime::hermes::profile::HermesHome,
        crate::runtime::hermes::profile::ProfileError,
    >,
) -> Check {
    use crate::runtime::hermes::profile::ProfileError;
    match r {
        Ok(home) => Check::pass("Lockdown", home.root().display().to_string()),
        Err(e @ ProfileError::HintOutdated { .. }) => Check::warn(
            "Lockdown",
            e.to_string(),
            "nothing to remove: the next connector start rewrites the config, and the connector serves the agent only after that",
        ),
        Err(e) => Check::fail(
            "Lockdown",
            e.to_string(),
            "remove the home; the connector writes it again at start",
        ),
    }
}

/// The Unix time now, seconds.
fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// How long a sighting of another process on the gateway's port stays a
/// `doctor` finding, seconds.
const PORT_SIGHTING_SHOWN_S: u64 = 7 * 24 * 3600;

/// hermes-NEW-1: a warning when, in the last week, another process was seen
/// listening on the gateway's A2A port (or accepting a connection to it),
/// from the record in the home at `root`. It says what the connector did:
/// it closed the port for a time, and restarted the gateway only when a
/// connection was accepted.
fn port_sighting_check(root: &Path, now: u64) -> Option<Check> {
    use crate::runtime::hermes::identity::{PortSighting, port_sharers};
    let s = PortSighting::read(root)?;
    if now.saturating_sub(s.at) > PORT_SIGHTING_SHOWN_S {
        return None;
    }
    let who = port_sharers(&s.pids, &s.earlier);
    let (min, port) = (now.saturating_sub(s.at) / 60, s.port);
    let quiet = crate::runtime::hermes::port::PORT_QUIET.as_secs();
    if s.pids.is_empty() {
        // No process was seen: nothing to stop.
        return Some(Check::warn(
            "Hermes port",
            format!(
                "{min} min ago a connection to the shared agent's A2A port {port} could not be shown to have reached its gateway; the connector wrote nothing on it and sent nothing to the port for {quiet} s"
            ),
            "nothing to do if it does not come back; if it does, see which processes listen on the port (on Windows, `netstat -ano`)",
        ));
    }
    let second = crate::runtime::hermes::identity::is_second_socket(&s.pids) && !s.accepted;
    let detail = if second {
        format!(
            "{min} min ago more than one socket listened on the shared agent's A2A port {port} under its gateway's pid; the connector sent nothing to the port until that had been so for {quiet} s"
        )
    } else if s.accepted {
        format!(
            "{min} min ago {who} accepted a connection to the shared agent's A2A port {port}; the connector wrote nothing on it, sent nothing to the port until it had been free of other processes for {quiet} s, and restarted the gateway"
        )
    } else {
        format!(
            "{min} min ago {who} listened on the shared agent's A2A port {port} beside its gateway; the connector sent nothing to the port until it had been free of other processes for {quiet} s"
        )
    };
    Some(Check::warn(
        "Hermes port",
        detail,
        if second {
            "nothing else to stop; if it comes back, report it (on Windows, `netstat -ano` lists the sockets on the port)"
        } else {
            "find and stop that process; on Windows, `netstat -ano` lists who listens on the port"
        },
    ))
}

/// A refusal of the trust check with each finding's path after its words.
fn verdict_with_paths(
    verdict: crate::runtime::hermes::version::Verdict,
    refusal: &[String],
) -> crate::runtime::hermes::version::Verdict {
    use crate::runtime::hermes::version::Verdict;
    match verdict {
        Verdict::NotAllowed(why, p) if !refusal.is_empty() => {
            Verdict::NotAllowed(format!("{why} [{}]", refusal.join("; ")), p)
        }
        v => v,
    }
}

/// Whether the `hermes` the connector would run is the reviewed commit
/// ([`crate::runtime::hermes::version`]): a failure, or a warning when B
/// opted in to serving another commit.
async fn hermes_release(out: &mut Vec<Check>, h: &HermesInput<'_>) -> bool {
    use crate::runtime::hermes::version::{self, Verdict};
    // The path the connector would run (on Windows with `.exe`, `.cmd` or
    // `.bat` added, as the gateway start does).
    #[cfg(any(unix, windows))]
    let Ok(bin) = crate::runtime::hermes::supervisor::hermes_program(h.hermes_bin) else {
        // The `Hermes` check says the executable is missing.
        return false;
    };
    #[cfg(not(any(unix, windows)))]
    let Some(bin) =
        crate::runtime::resolve_program(h.hermes_bin.unwrap_or_else(|| Path::new("hermes")))
    else {
        return false;
    };
    // The throwaway home for `hermes --version` goes in the connector's
    // directory when it exists, else the system's temporary one.
    let scratch = if h.cdir.is_dir() {
        h.cdir.to_path_buf()
    } else {
        std::env::temp_dir()
    };
    let checked = bin.clone();
    // The setup that runs: a grey finding of the trust check (#1342) is a
    // warning here, as at the start, until it is refused.
    let judged = tokio::task::spawn_blocking(move || {
        version::judge_with(
            &checked,
            &scratch,
            version::REVIEWED_COMMIT,
            version::Policy::Running,
            std::time::Duration::from_secs(60),
        )
    })
    .await;
    let (verdict, line, dir, warning) = match judged {
        Ok(j) => {
            // The doctor is for the person at their own computer: a refusal
            // names the path of each finding (#1383).
            let verdict = verdict_with_paths(j.verdict, &j.refusal);
            (verdict, j.line, j.dir, j.warning)
        }
        Err(e) => (Verdict::Unknown(e.to_string()), String::new(), None, None),
    };
    if let Some(w) = &warning
        && !matches!(verdict, Verdict::NotAllowed(..))
    {
        out.push(Check::warn(
            "Hermes program",
            version::grey_warning(w),
            "install Hermes in a folder that only you can change, inside your own user folder, and point hermes_bin at it",
        ));
    }
    let version_refused = matches!(
        verdict,
        Verdict::Unreviewed(_) | Verdict::Unknown(_) | Verdict::Unsupported(_)
    );
    let unsupported = matches!(verdict, Verdict::Unsupported(_));
    out.push(hermes_release_check(verdict, &line, h.allow_unreviewed));
    // A Hermes newer than the reviewed commit (#1312) names no install
    // directory, and is refused whatever is set: the install .env check's
    // opt-in can't help it, so it is not offered.
    #[cfg(any(unix, windows))]
    out.push(if unsupported {
        unsupported_install_env_check()
    } else {
        hermes_install_env_check(&bin, dir.as_deref(), h.allow_install_env)
    });
    #[cfg(not(any(unix, windows)))]
    let _ = unsupported;
    #[cfg(not(any(unix, windows)))]
    let _ = dir;
    version_refused
}

/// The "Hermes install .env" check for a Hermes that is not supported
/// (#1312): not checked, and what to do is the release check's (install
/// the reviewed commit), never an opt-in.
#[cfg(any(unix, windows))]
fn unsupported_install_env_check() -> Check {
    Check::skip(
        "Hermes install .env",
        "not checked: this Hermes is newer than Batonly supports (see \"Hermes release\"); install Hermes at the reviewed commit first",
    )
}

/// HM-03: the "Hermes install .env" check: the install of the Hermes at
/// `bin` (installed in `dir`, as `hermes --version` named it) has no `.env`
/// of its own, which its gateway would load outside the lockdown. One
/// there, or no way to tell where the install is, stops the gateway from
/// starting, unless B opted in (`allow`).
#[cfg(any(unix, windows))]
fn hermes_install_env_check(bin: &Path, dir: Option<&Path>, allow: bool) -> Check {
    use crate::runtime::hermes::supervisor::{INSTALL_ENV_OPT_IN, install_dotenv_paths};
    const NAME: &str = "Hermes install .env";
    let found = match install_dotenv_paths(bin, dir) {
        Ok(paths) => paths
            .into_iter()
            .find(|p| std::fs::symlink_metadata(p).is_ok()),
        Err(e) if allow => {
            return Check::warn(
                NAME,
                format!("{e}; the gateway starts anyway ({INSTALL_ENV_OPT_IN} = true)"),
                format!("remove {INSTALL_ENV_OPT_IN} once Hermes names its install directory"),
            );
        }
        Err(e) => {
            return Check::fail(
                NAME,
                format!("{e}; the connector does not start the shared agent's gateway"),
                format!(
                    "install Hermes from a git checkout, or set {INSTALL_ENV_OPT_IN} = true under [runtime]"
                ),
            );
        }
    };
    match found {
        None => Check::pass(NAME, "none"),
        Some(p) if allow => Check::warn(
            NAME,
            format!(
                "{} exists and {INSTALL_ENV_OPT_IN} = true: Hermes loads it into the shared agent's gateway, outside the lockdown",
                p.display()
            ),
            format!("move or rename it, and remove {INSTALL_ENV_OPT_IN}"),
        ),
        Some(p) => Check::fail(
            NAME,
            format!(
                "{} exists: Hermes would load it into the shared agent's gateway, outside the lockdown, so the connector does not start the gateway (and stops it if the file appears while it runs)",
                p.display()
            ),
            format!(
                "move or rename it, or set {INSTALL_ENV_OPT_IN} = true under [runtime] in connector.toml"
            ),
        ),
    }
}

/// The "Hermes release" check for `verdict` on the Hermes whose
/// `--version` line is `line` (`unknown` or empty when unreadable).
fn hermes_release_check(
    verdict: crate::runtime::hermes::version::Verdict,
    line: &str,
    allow_unreviewed: bool,
) -> Check {
    use crate::runtime::hermes::version::{REVIEWED_COMMIT, Verdict};
    let key = crate::runtime::UNREVIEWED_VERSION_OPT_IN;
    let commit = &REVIEWED_COMMIT[..12];
    let refusal_prefix = |why: &str| {
        why.split_once("): ")
            .map_or_else(|| why.to_owned(), |(p, _)| format!("{p})"))
    };
    let words = |why: &str, version: Option<&str>| {
        crate::version_words::with_prefix(
            &refusal_prefix(why),
            &crate::version_words::terminal_hermes(version),
        )
    };
    let (check, status, reason) = match verdict {
        Verdict::Reviewed => (
            Check::pass("Hermes release", format!("reviewed: {line}")),
            RELEASE_REVIEWED,
            None,
        ),
        Verdict::Unreviewed(why) if allow_unreviewed => (
            Check::warn(
                "Hermes release",
                format!("UNREVIEWED, served only because {key} = true: {why}"),
                format!("install Hermes at commit {commit} and remove {key} from connector.toml"),
            ),
            RELEASE_UNREVIEWED_ALLOWED,
            None,
        ),
        Verdict::Unreviewed(why) | Verdict::Unknown(why) => {
            let version = crate::version_words::shown_version(Some(line));
            (
                Check::fail(
                    "Hermes release",
                    words(&why, version.as_deref()),
                    format!("install Hermes at commit {commit} from a git checkout"),
                ),
                RELEASE_UNREVIEWED_REFUSED,
                None,
            )
        }
        Verdict::NotAllowed(why, _) => (
            Check::fail(
                "Hermes release",
                why,
                "install Hermes in a folder that only you can change, inside your own user folder, and point hermes_bin at it",
            ),
            RELEASE_UNREVIEWED_REFUSED,
            Some("program_trust"),
        ),
        Verdict::Unsupported(why) => (
            Check::fail(
                "Hermes release",
                words(&why, None),
                format!(
                    "this Hermes is newer than Batonly supports: install Hermes at commit {commit} from a git checkout beside it, and {}",
                    crate::runtime::hermes::version::hermes_bin_advice()
                ),
            ),
            RELEASE_UNREVIEWED_REFUSED,
            None,
        ),
    };
    release_code_with_reason(check, "hermes", line, status, reason)
}

/// The relay the daemon would use ([`relay_url::chosen`]): `--relay`, else
/// the config's (`configured`), else the earliest-paired peer's. It must
/// be a URL the connector accepts (`wss://`, or `ws://` to this computer
/// only), which is checked before anything is dialled, and say `hello`;
/// nothing more is sent. Devices paired on another relay are a warning.
/// Of the URL, only its scheme, host and port are shown.
async fn relay(out: &mut Vec<Check>, configured: Option<&str>, o: &DoctorOptions) {
    let (peers, _) = DataDir::new(&o.data_dir).load_peers();
    let Some(relay) = relay_url::chosen(o.relay.as_deref(), configured, &peers) else {
        out.push(Check::skip(
            "Relay",
            "nobody is paired yet, so there is no relay to use",
        ));
        return;
    };
    if let Some(p) = relay.refusal() {
        out.push(Check::fail("Relay", p.detail, p.fix));
        return;
    }
    let shown = relay_url::origin(relay.url);
    let answer = tokio::time::timeout(
        RELAY_WAIT,
        batonly_relay_client::client::connect_raw(relay.url),
    )
    .await;
    match answer {
        Ok(Ok((_, hello))) => out.push(Check::pass(
            "Relay",
            format!("{shown} answers ({})", hello.relay_id),
        )),
        Ok(Err(e)) => out.push(Check::fail(
            "Relay",
            format!("{shown}: {e}"),
            "check the network (a proxy or VPN in the way?) and the relay URL",
        )),
        Err(_) => out.push(Check::fail(
            "Relay",
            format!("{shown}: no answer within {} s", RELAY_WAIT.as_secs()),
            "check the network (a proxy or VPN in the way?) and the relay URL",
        )),
    }
    if let Some(m) = relay.mismatch(&peers) {
        out.push(Check::warn("Paired devices' relay", m.detail, m.fix));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A copies config on the owner's OpenRouter key whose model is not one
    /// of Batonly's gets Dee's `PASS` line (16 Dec): the copies run on
    /// Batonly's models. None for one of Batonly's models.
    #[cfg(unix)]
    #[test]
    fn copies_on_the_owners_own_model_get_dees_pass_line() {
        let text = |model: &str| {
            format!(
                "relay = \"ws://127.0.0.1:9/v1/ws\"\n[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"{model}\"\napi_key_env = \"OPENROUTER_API_KEY\"\n[[agents]]\nid = \"research\"\nisolation = \"per_requester\"\n"
            )
        };
        let own = ConnectorConfig::parse(&text("openai/gpt-4o-mini")).unwrap();
        let c = copies_model_line(&own, own.mode1_model().unwrap()).unwrap();
        assert_eq!(c.status, Status::Pass);
        assert_eq!(c.detail, super::super::config::COPIES_USE_BATONLY_MODELS);
        let ours = ConnectorConfig::parse(&text(batonly_core::friends::FIRST_MODEL.id)).unwrap();
        assert!(copies_model_line(&ours, ours.mode1_model().unwrap()).is_none());
    }

    /// Sam, 16 Dec: the refusal of friends' copies on a key that is not
    /// OpenRouter's is Dee's line, its fix naming the file's full path, with
    /// its code; never the key.
    #[test]
    fn a_copies_config_on_another_key_gets_dees_line_and_the_path() {
        let path = Path::new("/home/b/.local/share/batonly/connector/connector.toml");
        let e = format!(
            "{} ({})",
            super::super::config::COPIES_NEED_OPENROUTER,
            super::super::config::COPIES_NEED_OPENROUTER_CODE
        );
        let c = config_load_failure(&e, path);
        assert_eq!(c.status, Status::Fail);
        assert_eq!(c.detail, super::super::config::COPIES_NEED_OPENROUTER);
        assert!(c.fix.contains(path.to_str().unwrap()), "{}", c.fix);
        assert!(!c.fix.contains("{path}"));
        assert_eq!(
            c.code.as_ref().map(|k| k.code),
            Some(super::super::config::COPIES_NEED_OPENROUTER_CODE)
        );
    }

    /// Item 1039 (Dee, 16 Dec): the two stop messages are the load error's
    /// words, with a fix that says what to remove and a code; the agent id
    /// the load adds for the log is not in the line.
    #[test]
    fn the_stop_messages_get_dees_words_a_fix_and_a_code() {
        use super::super::config::{
            PER_REQUESTER_WINDOWS_DOCTOR_CODE, PER_REQUESTER_WINDOWS_FIX,
            PER_REQUESTER_WINDOWS_STOP, SHARED_OPENCLAW_MODEL_DOCTOR_CODE,
            SHARED_OPENCLAW_MODEL_FIX, SHARED_OPENCLAW_MODEL_STOP,
        };
        let path = Path::new("/x/connector.toml");
        let c = config_load_failure(
            &format!("{PER_REQUESTER_WINDOWS_STOP} [agent research]"),
            path,
        );
        assert_eq!(c.status, Status::Fail);
        assert_eq!(c.detail, PER_REQUESTER_WINDOWS_STOP);
        assert_eq!(c.fix, PER_REQUESTER_WINDOWS_FIX);
        assert_eq!(
            c.code.as_ref().map(|k| k.code),
            Some(PER_REQUESTER_WINDOWS_DOCTOR_CODE)
        );
        let c = config_load_failure(SHARED_OPENCLAW_MODEL_STOP, path);
        assert_eq!(c.detail, SHARED_OPENCLAW_MODEL_STOP);
        assert_eq!(c.fix, SHARED_OPENCLAW_MODEL_FIX);
        assert_eq!(
            c.code.as_ref().map(|k| k.code),
            Some(SHARED_OPENCLAW_MODEL_DOCTOR_CODE)
        );
        assert!(!c.detail.contains("[agent"));
    }

    /// Item 1039, case (a): a WARN only on Windows and only when it is certain
    /// OpenClaw has no AI account; never another line.
    #[test]
    fn no_account_is_a_warning_only_on_windows_and_only_when_certain() {
        assert!(no_account_line(false, true).is_none());
        assert!(no_account_line(true, false).is_none());
        let c = no_account_line(true, true).unwrap();
        assert_eq!(c.status, Status::Warn);
        assert_eq!(c.detail, OPENCLAW_NO_ACCOUNT_LINE);
        assert_eq!(c.fix, OPENCLAW_NO_ACCOUNT_FIX);
        assert_eq!(c.code.as_ref().map(|k| k.code), Some(OPENCLAW_NO_ACCOUNT));
    }

    use crate::daemon::relay_url::test_peer;
    use crate::instances::store::{CarriedSkills, InstanceRecord, InstanceState, Payer};
    use crate::instances::{Failure, FailureCode, InstanceId, RequesterId};
    use batonly_core::types::Timestamp;

    fn release_params(c: &Check) -> Vec<(&'static str, String)> {
        let code = c.code.as_ref().expect("a code");
        assert_eq!(code.code, RUNTIME_RELEASE);
        code.params.clone()
    }

    /// G5: with no Mode 3 set up the wrapper row says nothing (it is only for
    /// a Mode 3 setup whose program has no `batonly-ssh` beside it).
    #[test]
    fn mode3_wrapper_row_is_silent_without_mode3() {
        let cfg = ConnectorConfig::parse(
            "relay = \"ws://127.0.0.1:9/v1/ws\"\n[runtime]\nkind = \"fake\"\n[[agents]]\nid = \"a\"\nname = \"A\"\nskills = [{ id = \"s\" }]\n",
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut out = Vec::new();
        mode3_wrapper(&mut out, &cfg, dir.path());
        assert_eq!(out.len(), 0);
        assert!(!crate::daemon::config::mode3_wrapper_missing(
            &cfg,
            dir.path(),
            Some(Path::new("/nonexistent/batonly"))
        ));
    }

    /// #470: the `Key storage` row reads the record only. Nothing is said
    /// before the keys exist, and nothing is made or moved to say it.
    #[test]
    fn the_key_storage_row_says_where_the_keys_are_and_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let mut out = Vec::new();
        key_storage(&mut out, d.path());
        assert!(out.is_empty(), "no keys yet: {out:?}");
        assert!(
            !d.path().join("keys").exists(),
            "the doctor made the folder"
        );
        batonly_core::crypto::FileKeyStore::open(d.path().join("keys")).unwrap();
        key_storage(&mut out, d.path());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].name, "Key storage");
        assert_eq!(out[0].status, Status::Pass);
        assert!(out[0].detail.contains("owner-only files"), "{:?}", out[0]);
        assert!(!d.path().join("keys").join("key-location.key").exists());
    }

    #[test]
    fn the_key_storage_row_names_the_os_store_or_fails_with_what_to_do() {
        let dir = Path::new("/data/keys");
        let ok = key_storage_check(dir, KeyHome::Os(Ok("the macOS login keychain".into())));
        assert_eq!(ok.status, Status::Pass);
        assert!(ok.detail.contains("the macOS login keychain"), "{ok:?}");
        let bad = key_storage_check(dir, KeyHome::Os(Err("no Secret Service".into())));
        assert_eq!(bad.status, Status::Fail);
        assert!(bad.detail.contains("no Secret Service"), "{bad:?}");
        // The fix says to log in, and warns against the way out that loses
        // every pairing.
        assert!(bad.fix.contains("login session"), "{bad:?}");
        assert!(bad.fix.contains("every pairing is lost"), "{bad:?}");
        let files = key_storage_check(dir, KeyHome::Files);
        assert_eq!(files.status, Status::Pass);
    }

    /// 12Q-B-02: the doctor says which starter key source is configured and
    /// whether it can be used, and never shows the key.
    #[test]
    fn the_starter_key_check_names_the_source_and_never_the_key() {
        const KEY: &str = "sk-or-v1-FAKEDOCTORKEY-0123456789-DISTINCTIVE";
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("starter-key");
        let cfg_for = |starter: &str| {
            let text = format!(
                "relay = \"ws://127.0.0.1:9/v1/ws\"\n[runtime]\nkind = \"fake\"\n[[agents]]\nid = \"a\"\nname = \"A\"\nskills = [{{ id = \"s\" }}]\n[mode2]\n[starter]\n{starter}"
            );
            ConnectorConfig::parse(&text).unwrap()
        };
        let run = |cfg: &ConnectorConfig| {
            let mut out = Vec::new();
            starter_key(&mut out, cfg);
            out
        };
        let none = ConnectorConfig::parse(
            "relay = \"ws://127.0.0.1:9/v1/ws\"\n[runtime]\nkind = \"fake\"\n[[agents]]\nid = \"a\"\nname = \"A\"\nskills = [{ id = \"s\" }]\n",
        )
        .unwrap();
        assert_eq!(run(&none).len(), 0);
        let by_file = cfg_for(&format!("api_key_file = '{}'\n", file.display()));
        // Missing: a failure naming the file.
        let c = run(&by_file);
        assert_eq!(c[0].status, Status::Fail);
        assert!(c[0].detail.contains("does not exist"), "{}", c[0].detail);
        // Written by the tool: a pass.
        crate::starter_key::write(&file, KEY).unwrap();
        let c = run(&by_file);
        assert_eq!(c[0].status, Status::Pass, "{}", c[0].detail);
        assert!(c[0].detail.contains("key file"), "{}", c[0].detail);
        // 826-09: a leftover variable under a custom name is noted for the
        // scrub by the check itself.
        let mut sink = Vec::new();
        starter_key_with(&mut sink, &by_file, &|| {
            vec![("MY_CUSTOM_LEFTOVER_826".into(), KEY.into())]
        });
        assert_eq!(sink[0].status, Status::Warn, "{}", sink[0].detail);
        assert!(
            crate::starter::key_envs()
                .iter()
                .any(|n| n == "MY_CUSTOM_LEFTOVER_826")
        );
        // A loose mode: a failure that says so.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
            let c = run(&by_file);
            assert_eq!(c[0].status, Status::Fail);
            assert!(c[0].detail.contains("other users"), "{}", c[0].detail);
        }
        // A variable that is not set: a warning naming it; both: the file
        // is the one reported.
        let by_env = cfg_for("api_key_env = \"BATONLY_DOCTOR_TEST_UNSET_VAR\"\n");
        let c = run(&by_env);
        assert_eq!(c[0].status, Status::Warn);
        assert!(c[0].detail.contains("BATONLY_DOCTOR_TEST_UNSET_VAR"));
        let both = cfg_for(&format!(
            "api_key_file = '{}'\napi_key_env = \"BATONLY_DOCTOR_TEST_UNSET_VAR\"\n",
            file.display()
        ));
        let c = run(&both);
        assert!(c[0].detail.contains("the file wins"), "{}", c[0].detail);
        for c in run(&by_file).iter().chain(&run(&by_env)).chain(&run(&both)) {
            let t = format!("{c:?}");
            assert!(!t.contains("FAKEDOCTORKEY"), "{t}");
        }
    }

    /// #424 review: a Hermes home whose only finding is an A2A hint from
    /// before #424 is a warning (the next start rewrites it; removing the
    /// home would delete its sessions), anything else a failure.
    #[test]
    fn an_outdated_hermes_hint_warns_and_a_mismatch_fails() {
        use crate::runtime::hermes::profile::ProfileError;
        let home = std::path::PathBuf::from("/data/connector/batonly-shared/hermes/research");
        let c = hermes_lockdown_check(Err(ProfileError::HintOutdated {
            home: home.clone(),
            finding: "platform_hints.a2a.append is missing".into(),
        }));
        assert_eq!(c.status, Status::Warn);
        assert!(c.detail.contains("platform_hints"), "{}", c.detail);
        assert!(!c.fix.contains("remove the home"), "{}", c.fix);
        // HM-07: a home from before the `sessions` block, the same.
        let c = hermes_lockdown_check(Err(ProfileError::HintOutdated {
            home: home.clone(),
            finding: crate::lockdown::hermes_sessions_missing_finding(),
        }));
        assert_eq!(c.status, Status::Warn);
        assert!(c.detail.contains("sessions"), "{}", c.detail);
        assert!(!c.fix.contains("remove the home"), "{}", c.fix);
        assert!(c.fix.contains("rewrites the config"), "{}", c.fix);
        // #916: a home from before the `plugins` and `models_dev` blocks.
        for finding in [
            crate::lockdown::hermes_plugins_missing_finding(),
            crate::lockdown::hermes_models_dev_missing_finding(),
        ] {
            let c = hermes_lockdown_check(Err(ProfileError::HintOutdated {
                home: home.clone(),
                finding,
            }));
            assert_eq!(c.status, Status::Warn);
            assert!(c.fix.contains("rewrites the config"), "{}", c.fix);
        }
        let c = hermes_lockdown_check(Err(ProfileError::NotOurs {
            path: home,
            why: "x".into(),
        }));
        assert_eq!(c.status, Status::Fail);
        assert!(c.fix.contains("remove the home"), "{}", c.fix);
    }

    /// #573: a second listener row under the gateway's pid is said as that;
    /// a connection row with pid 0 that accepted is still "accepted".
    #[test]
    fn a_second_socket_is_not_told_as_a_process_and_pid_0_is_not_a_second_socket() {
        use crate::runtime::hermes::identity::{PortSighting, SECOND_SOCKET};
        let dir = tempfile::tempdir().unwrap();
        let mut seen = PortSighting {
            at: 1_000_000,
            port: 19900,
            pids: vec![SECOND_SOCKET],
            earlier: Vec::new(),
            accepted: false,
        };
        seen.write(dir.path()).unwrap();
        let c = port_sighting_check(dir.path(), 1_000_000 + 600).unwrap();
        assert!(
            c.detail.contains("more than one socket listened") && !c.detail.contains("process"),
            "{}",
            c.detail
        );
        assert!(c.fix.contains("nothing else to stop"), "{}", c.fix);
        seen.pids = vec![SECOND_SOCKET];
        seen.accepted = true;
        seen.write(dir.path()).unwrap();
        let c = port_sighting_check(dir.path(), 1_000_000 + 600).unwrap();
        assert!(
            c.detail.contains("accepted a connection")
                && c.detail.contains("restarted the gateway")
                && !c.detail.contains("more than one socket"),
            "{}",
            c.detail
        );
        assert!(c.fix.contains("find and stop that process"), "{}", c.fix);
    }

    /// hermes-NEW-1: a recent sighting of another process on the gateway's
    /// port is a warning; an old one, or none, is not shown.
    #[test]
    fn a_recent_port_sighting_is_a_warning() {
        use crate::runtime::hermes::identity::PortSighting;
        let dir = tempfile::tempdir().unwrap();
        assert!(port_sighting_check(dir.path(), 1_000_000).is_none());
        let mut seen = PortSighting {
            at: 1_000_000,
            port: 19900,
            pids: vec![7],
            earlier: Vec::new(),
            accepted: false,
        };
        seen.write(dir.path()).unwrap();
        let c = port_sighting_check(dir.path(), 1_000_000 + 600).unwrap();
        assert_eq!(c.status, Status::Warn);
        assert!(
            c.detail.contains("another process (pid 7) listened") && c.detail.contains("19900"),
            "{}",
            c.detail
        );
        // A listener alone restarted nothing, and the line does not say so.
        assert!(!c.detail.contains("restarted"), "{}", c.detail);
        assert!(port_sighting_check(dir.path(), 1_000_000 + PORT_SIGHTING_SHOWN_S + 1).is_none());
        // One that accepted a connection did; an earlier gateway of the
        // connector is named as that.
        seen.accepted = true;
        seen.earlier = vec![7];
        seen.write(dir.path()).unwrap();
        let c = port_sighting_check(dir.path(), 1_000_000 + 600).unwrap();
        assert!(
            c.detail
                .contains("an earlier Hermes gateway this connector started (pid 7)")
                && c.detail.contains("accepted a connection")
                && c.detail.contains("restarted the gateway"),
            "{}",
            c.detail
        );
        // A connection that could not be shown to have reached the
        // gateway: said as that, with no process to stop and no restart.
        seen.pids.clear();
        seen.earlier.clear();
        seen.accepted = false;
        seen.write(dir.path()).unwrap();
        let c = port_sighting_check(dir.path(), 1_000_000 + 600).unwrap();
        assert_eq!(c.status, Status::Warn);
        assert!(
            c.detail
                .contains("could not be shown to have reached its gateway"),
            "{}",
            c.detail
        );
        assert!(
            !c.detail.contains("process") && !c.detail.contains("restarted"),
            "{}",
            c.detail
        );
        assert!(!c.fix.contains("stop that process"), "{}", c.fix);
    }

    /// HM-03: the "Hermes install .env" check fails while the install has
    /// a `.env` of its own, or nothing names the install; B's opt-in turns
    /// either into a warning.
    #[cfg(unix)]
    #[test]
    fn the_hermes_install_env_check() {
        let dir = tempfile::tempdir().unwrap();
        let p = std::fs::canonicalize(dir.path()).unwrap();
        let bin = p.join("venv/bin/hermes");
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::fs::write(&bin, "").unwrap();
        let install = p.join("hermes-agent");
        std::fs::create_dir_all(install.join("gateway")).unwrap();
        std::fs::write(install.join("gateway/run.py"), "").unwrap();
        let status = |dir: Option<&Path>, allow| hermes_install_env_check(&bin, dir, allow).status;
        assert_eq!(status(Some(&install), false), Status::Pass);
        assert_eq!(status(None, false), Status::Fail);
        assert_eq!(status(None, true), Status::Warn);
        std::fs::write(install.join(".env"), "X=1\n").unwrap();
        let c = hermes_install_env_check(&bin, Some(&install), false);
        assert_eq!(c.status, Status::Fail);
        assert!(c.detail.contains(".env exists"), "{}", c.detail);
        assert_eq!(status(Some(&install), true), Status::Warn);
    }

    /// A completed box setup for either agent has a neutral coded pass
    /// line, so `share_check` answers with a line the app keeps and the
    /// check can pass; a missing setup still fails.
    #[test]
    fn a_boxed_setup_check_has_its_code_for_both_agents() {
        use crate::box_paths::{BoxSetup, BoxSetupError};
        use crate::box_skills::AgentKind;
        for (agent, version) in [
            (AgentKind::Codex, "0.180.0"),
            (AgentKind::ClaudeCode, "2.1.358"),
        ] {
            let c = boxed_setup_check(Ok(BoxSetup {
                agent,
                program: PathBuf::from("/tmp/agent"),
                version: Some(version.to_owned()),
            }));
            assert_eq!(c.status, Status::Pass);
            assert_eq!(c.name, "Box setup");
            assert_eq!(c.code.as_ref().map(|k| k.code), Some(BOX_SETUP_COMPLETE));
            assert!(c.code.as_ref().is_some_and(|k| k.params.is_empty()));
            let _ = version;
        }
        let c = boxed_setup_check(Err(BoxSetupError::Missing));
        assert_eq!(c.status, Status::Fail);
        assert_eq!(c.code, None);
    }

    /// The "Hermes release" check has the `runtime_release` code for each
    /// status, with the version line escaped.
    #[test]
    fn the_hermes_release_check_has_its_code_for_each_status() {
        use crate::runtime::hermes::version::Verdict;
        let line = "Hermes Agent v0.12.0 (2026.11.1)\u{1b}[2J";
        let want = |status: &str| {
            vec![
                ("runtime", "hermes".to_owned()),
                ("version", "Hermes-Agent-v0.12.0-2026.11.1-2J".to_owned()),
                ("status", status.to_owned()),
            ]
        };
        let c = hermes_release_check(Verdict::Reviewed, line, false);
        assert_eq!(c.status, Status::Pass);
        assert_eq!(release_params(&c), want("reviewed"));
        let c = hermes_release_check(Verdict::Unreviewed("x".into()), line, true);
        assert_eq!(c.status, Status::Warn);
        assert_eq!(release_params(&c), want("unreviewed_allowed"));
        for v in [
            Verdict::Unreviewed("x".into()),
            Verdict::Unknown("y".into()),
        ] {
            let c = hermes_release_check(v, line, false);
            assert_eq!(c.status, Status::Fail);
            assert_eq!(release_params(&c), want("unreviewed_refused"));
        }
        // A Hermes that needs its own home (#1312) fails even with the
        // opt-in, and says what to install.
        let c = hermes_release_check(Verdict::Unsupported("z".into()), line, true);
        assert_eq!(c.status, Status::Fail);
        assert_eq!(release_params(&c), want("unreviewed_refused"));
        assert!(c.fix.contains("newer than Batonly supports"), "{}", c.fix);
        assert!(
            c.fix
                .contains(&crate::runtime::hermes::version::hermes_bin_advice()),
            "{}",
            c.fix
        );
        assert!(!c.fix.contains("allow_"), "{}", c.fix);
        // Its install .env check offers no opt-in.
        #[cfg(any(unix, windows))]
        {
            let c = unsupported_install_env_check();
            assert_eq!(c.status, Status::Skip);
            assert!(!c.detail.contains("allow_") && c.fix.is_empty(), "{c:?}");
        }
        // A trust refusal is not a version refusal: its code carries the
        // reason `program_trust` and its detail starts `hermes_program_*`.
        let c = hermes_release_check(
            Verdict::NotAllowed(
                "hermes_program_other_account: x".into(),
                crate::runtime::program_trust::Problem::OtherAccount,
            ),
            line,
            false,
        );
        assert_eq!(c.status, Status::Fail);
        assert_eq!(
            release_params(&c),
            vec![
                ("runtime", "hermes".to_owned()),
                ("version", "Hermes-Agent-v0.12.0-2026.11.1-2J".to_owned()),
                ("status", "unreviewed_refused".to_owned()),
                ("reason", "program_trust".to_owned()),
            ]
        );
        assert!(
            c.detail.starts_with("hermes_program_other_account"),
            "{}",
            c.detail
        );
        assert!(!c.detail.contains("Can't share Hermes"), "{}", c.detail);
        // Unknown even with the opt-in, and no version line: "unknown".
        let c = hermes_release_check(Verdict::Unknown("y".into()), "", true);
        assert_eq!(c.status, Status::Fail);
        assert_eq!(
            release_params(&c),
            vec![
                ("runtime", "hermes".to_owned()),
                ("version", "unknown".to_owned()),
                ("status", "unreviewed_refused".to_owned()),
            ]
        );
    }

    #[test]
    fn release_versions_keep_only_safe_characters() {
        assert_eq!(release_param("2026.11.3"), "2026.11.3");
        assert_eq!(
            release_param("2026.11.5-beta.1+g1a2b"),
            "2026.11.5-beta.1+g1a2b"
        );
        assert_eq!(release_param("  a b\n\"c\" "), "a-b-c");
        assert_eq!(release_param("\u{1b}[31m"), "31m");
        assert_eq!(release_param(""), "unknown");
        assert_eq!(release_param("()"), "unknown");
        assert_eq!(release_param(&"x".repeat(100)).len(), 64);
        // A separator cut off at 64 is not kept.
        let cut = format!("{} y", "x".repeat(63));
        assert_eq!(release_param(&cut), "x".repeat(63));
    }

    const HOSTED: &str = "wss://relay.batonly.ai/v1/ws";
    const CLEARTEXT: &str = "ws://relay.example/v1/ws";

    fn options(data_dir: &Path, relay: Option<&str>) -> DoctorOptions {
        DoctorOptions {
            data_dir: data_dir.to_path_buf(),
            config: None,
            relay: relay.map(str::to_owned),
            home: None,
            service_env: false,
            gateway_wait: std::time::Duration::ZERO,
        }
    }

    /// The supervisor's report (#289) in the doctor: a delivery the
    /// connector set aside after repeated panics is a `WARN  Inbox rows set
    /// aside` naming it (the ID only); the restarts and the tasks down of a
    /// report left by a connector that is not running now are stale and say
    /// nothing; with no report the doctor says nothing of either.
    #[tokio::test]
    async fn the_doctor_names_a_set_aside_delivery_and_ignores_a_stale_restart_report() {
        use super::super::supervise::{HEALTH_KEY, Health};
        let d = tempfile::tempdir().unwrap();
        let named = |checks: &[Check], name: &str| checks.iter().any(|c| c.name == name);
        let clean = run(&options(d.path(), None)).await;
        assert!(!named(&clean, "Connector tasks"), "{clean:?}");
        assert!(!named(&clean, "Inbox rows set aside"), "{clean:?}");
        // A wire store that holds what a connector wrote before it stopped.
        let cdir = super::super::connector_dir(d.path());
        std::fs::create_dir_all(&cdir).unwrap();
        let conn = rusqlite::Connection::open(cdir.join("wire.sqlite")).unwrap();
        conn.execute_batch("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);")
            .unwrap();
        let health = Health {
            restarts: 2,
            down: vec!["relay".to_owned()],
            ..Health::default()
        };
        let id = "01a24000-0000-7000-8000-000000000001";
        for (key, value) in [
            (
                HEALTH_KEY.to_owned(),
                serde_json::to_string(&health).unwrap(),
            ),
            (
                format!("inbox/poisoned/delivery/{id}"),
                format!("1000 delivery {id}"),
            ),
        ] {
            conn.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)",
                rusqlite::params![key, value],
            )
            .unwrap();
        }
        drop(conn);
        let checks = run(&options(d.path(), None)).await;
        let aside: Vec<&Check> = checks
            .iter()
            .filter(|c| c.name == "Inbox rows set aside")
            .collect();
        assert_eq!(aside.len(), 1, "{checks:?}");
        assert_eq!(aside[0].status, Status::Warn, "{checks:?}");
        assert!(aside[0].detail.contains("1 message(s)"), "{checks:?}");
        assert!(
            aside[0]
                .detail
                .contains(&format!("a delivery (envelope {id})")),
            "{checks:?}"
        );
        // The connector is not running: its restart count and its down list
        // belong to a run that is over.
        assert!(!named(&checks, "Connector tasks"), "{checks:?}");
    }

    /// A paired device whose pinned encryption key can't be used is a
    /// `WARN  Paired device` naming it (escaped) with the code; a usable
    /// one says nothing.
    #[test]
    fn a_pin_whose_key_cant_be_used_is_a_warning_naming_it() {
        use batonly_core::crypto::{DeviceKey, EncKeyStatement};
        let d = tempfile::tempdir().unwrap();
        let dir = DataDir::new(d.path());
        dir.save_peer(&test_peer(1, Some("Fine"), HOSTED, 100))
            .unwrap();
        let mut bad = test_peer(2, Some("Ann\u{1b}[2J"), HOSTED, 200);
        // As an earlier build may have pinned it: a small-order point.
        bad.record.enc_key = EncKeyStatement::sign(
            &DeviceKey::from_seed(&[2; 32]),
            &[0u8; 32],
            bad.record.paired_at,
        );
        dir.save_peer(&bad).unwrap();
        // And one that does not decode at all.
        let mut short = test_peer(3, None, HOSTED, 300);
        short.record.enc_key.enc_pk = "short".into();
        dir.save_peer(&short).unwrap();
        let mut out = Vec::new();
        paired_devices(&mut out, d.path());
        assert_eq!(out.len(), 2, "{out:?}");
        for c in &out {
            assert_eq!((c.name, c.status), ("Paired device", Status::Warn));
            assert!(c.detail.starts_with("Paired device "), "{c:?}");
            assert!(c.detail.contains(" needs pairing again: its encryption key can't be used, so nothing can be sent to it and no task from it is accepted"), "{c:?}");
            assert!(c.fix.contains("pair again"), "{c:?}");
            assert!(c.fix.contains("`batonly grant revoke "), "{c:?}");
        }
        let named = out
            .iter()
            .find(|c| c.detail.contains(bad.record.device_id.as_str()))
            .unwrap();
        // The name is escaped: no raw control character.
        assert!(named.detail.contains(r#""Ann\u{1b}[2J""#), "{named:?}");
        assert!(!named.detail.contains('\u{1b}'));
        assert_eq!(
            named.code,
            Some(CheckCode {
                code: "peer_key_unusable",
                params: vec![("peer", bad.record.device_id.to_string())],
            })
        );
        assert!(
            out.iter()
                .any(|c| c.detail.contains(short.record.device_id.as_str()))
        );
        // Only usable keys: nothing.
        let fine = tempfile::tempdir().unwrap();
        DataDir::new(fine.path())
            .save_peer(&test_peer(1, Some("Fine"), HOSTED, 100))
            .unwrap();
        let mut out = Vec::new();
        paired_devices(&mut out, fine.path());
        assert!(out.is_empty(), "{out:?}");
    }

    /// #786: a pair whose requester end is owed (a note) is a
    /// `WARN  Unpairing` naming it (quoted); with none owed, nothing.
    #[test]
    fn a_pair_waiting_on_its_copies_is_a_warning() {
        let d = tempfile::tempdir().unwrap();
        let mut out = Vec::new();
        pairs_waiting(&mut out, d.path());
        assert!(out.is_empty(), "no connector store: {out:?}");
        let cdir = super::super::connector_dir(d.path());
        std::fs::create_dir_all(&cdir).unwrap();
        let wire = super::super::WireStore::open(&cdir.join("wire.sqlite")).unwrap();
        pairs_waiting(&mut out, d.path());
        assert!(out.is_empty(), "nothing owed: {out:?}");
        let id = test_peer(1, None, HOSTED, 100).record.device_id;
        wire.set_meta(&format!("end_owed/{id}"), "{}").unwrap();
        drop(wire);
        pairs_waiting(&mut out, d.path());
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!((out[0].name, out[0].status), ("Unpairing", Status::Warn));
        assert!(out[0].detail.contains(id.as_str()), "{:?}", out[0]);
        assert!(out[0].detail.contains("waiting on"), "{:?}", out[0]);
    }

    /// #786: an unpairing row whose requester end failed (`tries` > 0) is
    /// named with the peer's own name (quoted); a row on its first try, or
    /// one already forgotten, says nothing.
    #[test]
    fn an_unpairing_row_that_keeps_failing_is_a_warning_naming_the_peer() {
        let d = tempfile::tempdir().unwrap();
        let cdir = super::super::connector_dir(d.path());
        std::fs::create_dir_all(&cdir).unwrap();
        let wire = super::super::WireStore::open(&cdir.join("wire.sqlite")).unwrap();
        let peer = test_peer(1, Some("Ann\u{1b}[2J"), HOSTED, 100);
        let id = peer.record.device_id.clone();
        let row = |tries: u32, forgotten: bool| {
            serde_json::json!({
                "pin": null,
                "envelope": "e1",
                "record": peer.record,
                "tries": tries,
                "forgotten": forgotten,
            })
            .to_string()
        };
        let mut out = Vec::new();
        wire.set_meta(&format!("unpairing/{id}"), &row(0, false))
            .unwrap();
        pairs_waiting(&mut out, d.path());
        assert!(out.is_empty(), "first try: {out:?}");
        wire.set_meta(&format!("unpairing/{id}"), &row(2, true))
            .unwrap();
        pairs_waiting(&mut out, d.path());
        assert!(out.is_empty(), "forgotten: {out:?}");
        wire.set_meta(&format!("unpairing/{id}"), &row(2, false))
            .unwrap();
        drop(wire);
        pairs_waiting(&mut out, d.path());
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!((out[0].name, out[0].status), ("Unpairing", Status::Warn));
        assert!(out[0].detail.contains(id.as_str()), "{:?}", out[0]);
        assert!(out[0].detail.contains("Ann"), "{:?}", out[0]);
        assert!(!out[0].detail.contains('\u{1b}'), "{:?}", out[0]);
    }

    /// #525: a subscription login is a `WARN  Model login` with the code,
    /// the provider value and the fix; none is a pass that names any file
    /// it could not read. Nothing fails.
    #[tokio::test]
    async fn a_subscription_login_is_a_warning_with_its_fix() {
        use crate::runtime::subscription::{Detection, SubscriptionLogin, SubscriptionProvider};
        let d = tempfile::tempdir().unwrap();
        let path = super::super::config_path(d.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "[runtime]\nkind = \"hermes\"\n[[agents]]\nid = \"research\"\nname = \"Research\"\n",
        )
        .unwrap();
        let cfg = ConnectorConfig::load(&path).unwrap();
        let found = Detection {
            logins: vec![SubscriptionLogin {
                provider: SubscriptionProvider::AnthropicClaude,
                runtime_provider: "anthropic".into(),
                evidence: "auth.json credential_pool.anthropic".into(),
            }],
            ..Detection::default()
        };
        let mut out = Vec::new();
        model_login(&mut out, &found, &cfg);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!((out[0].name, out[0].status), ("Model login", Status::Warn));
        assert!(
            out[0]
                .detail
                .starts_with("subscription_login_warning {provider=anthropic_claude}: the shared agent's model (anthropic) can use a Claude subscription login"),
            "{out:?}"
        );
        assert_eq!(
            out[0].fix,
            "use an API key for the shared agent's model, or accept that shared tasks use your personal subscription"
        );
        // The code, structured (for `--json`).
        assert_eq!(
            out[0].code,
            Some(CheckCode {
                code: "subscription_login_warning",
                params: vec![("provider", "anthropic_claude".to_owned())],
            })
        );
        // What could not be checked is a SKIP with why, never a pass.
        let mut out = Vec::new();
        let unchecked = Detection::not_checked("/x/auth.json could not be read (bad)");
        model_login(&mut out, &unchecked, &cfg);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!((out[0].name, out[0].status), ("Model login", Status::Skip));
        assert!(
            out[0].detail.contains("/x/auth.json could not be read"),
            "{out:?}"
        );
        assert_eq!(out[0].code, None);
        // A pass says what it can never see.
        let mut out = Vec::new();
        let clean = Detection {
            limits: vec!["the gateway's own environment".into()],
            ..Detection::default()
        };
        model_login(&mut out, &clean, &cfg);
        assert_eq!(out[0].status, Status::Pass, "{out:?}");
        assert!(
            out[0]
                .detail
                .ends_with("; not checked: the gateway's own environment"),
            "{out:?}"
        );
        // The whole run: the shared Hermes home, on a Codex login.
        let home = crate::runtime::hermes::profile::HermesHome::root_for(
            &super::super::connector_dir(d.path()),
            "research",
        )
        .unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("config.yaml"),
            "model:\n  provider: openai-codex\n",
        )
        .unwrap();
        let checks = run(&options(d.path(), None)).await;
        let w: Vec<&Check> = checks.iter().filter(|c| c.name == "Model login").collect();
        assert_eq!(w.len(), 1, "{checks:?}");
        assert_eq!(w[0].status, Status::Warn, "{checks:?}");
        assert!(
            w[0].detail.contains("{provider=openai_codex}"),
            "{checks:?}"
        );
    }

    async fn relay_checks(o: &DoctorOptions, configured: Option<&str>) -> Vec<Check> {
        let mut out = Vec::new();
        relay(&mut out, configured, o).await;
        out
    }

    /// A port on this computer nothing listens on (bound, then closed).
    fn closed_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    /// Wherever the relay URL comes from, one that is `ws://` to another
    /// host fails with the setting to fix, as `run` refuses it.
    #[tokio::test]
    async fn a_cleartext_relay_fails_naming_where_it_was_set() {
        let d = tempfile::tempdir().unwrap();
        // `--relay` (it wins over the config's).
        let c = relay_checks(&options(d.path(), Some(CLEARTEXT)), Some(HOSTED)).await;
        assert_eq!(c.len(), 1, "{c:?}");
        assert_eq!((c[0].name, c[0].status), ("Relay", Status::Fail));
        assert_eq!(
            c[0].detail,
            "--relay (\"ws://relay.example\"): ws:// is allowed only for a loopback host"
        );
        assert_eq!(
            c[0].fix,
            "use a wss:// URL (ws:// is accepted only for 127.0.0.1, [::1] or localhost), or remove --relay to use the paired devices' relay"
        );
        // `relay` in connector.toml.
        let c = relay_checks(&options(d.path(), None), Some(CLEARTEXT)).await;
        assert_eq!(c.len(), 1, "{c:?}");
        assert_eq!(c[0].status, Status::Fail);
        assert!(
            c[0].detail.starts_with("relay in connector.toml (\""),
            "{c:?}"
        );
        assert!(c[0].fix.contains("remove relay in connector.toml"), "{c:?}");
        // A peer file that names one (pairing refuses such a link).
        DataDir::new(d.path())
            .save_peer(&test_peer(1, Some("Ann"), CLEARTEXT, 100))
            .unwrap();
        let c = relay_checks(&options(d.path(), None), None).await;
        assert_eq!(c.len(), 1, "{c:?}");
        assert_eq!(c[0].status, Status::Fail);
        assert!(
            c[0].detail.starts_with("the paired devices' relay (\""),
            "{c:?}"
        );
        assert!(
            c[0].fix.starts_with("pair again on a wss:// relay"),
            "{c:?}"
        );
    }

    /// The whole run: a config whose relay is refused fails as the config
    /// and as the relay, and the paired devices' relay is not tried in
    /// its place.
    /// #1392: a Hermes config with no `[[agents]]` fails `Connector config`
    /// saying what is missing and what to add; a Hermes config without
    /// `[runtime.model]` fails `Hermes model` the same way.
    #[tokio::test]
    async fn a_hermes_config_without_agents_or_a_model_says_what_to_add() {
        let d = tempfile::tempdir().unwrap();
        let path = super::super::config_path(d.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "[runtime]\nkind = \"hermes\"\n").unwrap();
        let checks = run(&options(d.path(), None)).await;
        let c = checks
            .iter()
            .find(|c| c.name == "Connector config")
            .unwrap();
        assert_eq!(c.status, Status::Fail, "{c:?}");
        assert!(c.detail.contains("no [[agents]] entry"), "{c:?}");
        assert!(
            c.fix.contains("[[agents]]") && c.fix.contains("id ="),
            "{c:?}"
        );

        let mut out = Vec::new();
        hermes(
            &mut out,
            &HermesInput {
                cdir: d.path(),
                agent: "research",
                hermes_bin: None,
                model: None,
                mode2: false,
                allow_unreviewed: false,
                allow_install_env: false,
                copies: false,
                service_env: false,
                lookup: None,
            },
        );
        let m = out.iter().find(|c| c.name == "Hermes model").unwrap();
        assert_eq!(m.status, Status::Fail, "{m:?}");
        assert!(m.detail.contains("no [runtime.model] table"), "{m:?}");
        assert!(
            m.fix.contains("[runtime.model]") && m.fix.contains("provider ="),
            "{m:?}"
        );
    }

    #[tokio::test]
    async fn a_config_with_a_cleartext_relay_fails_both_checks() {
        let d = tempfile::tempdir().unwrap();
        let path = super::super::config_path(d.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            format!(
                "relay = \"{CLEARTEXT}\"\n[runtime]\nkind = \"fake\"\n[[agents]]\nid = \"research\"\nname = \"Research\"\n"
            ),
        )
        .unwrap();
        DataDir::new(d.path())
            .save_peer(&test_peer(1, None, HOSTED, 100))
            .unwrap();
        let checks = run(&options(d.path(), None)).await;
        let failed: Vec<(&str, &str)> = checks
            .iter()
            .filter(|c| c.status == Status::Fail)
            .map(|c| (c.name, c.detail.as_str()))
            .collect();
        assert_eq!(failed.len(), 2, "{checks:?}");
        assert_eq!(failed[0].0, "Connector config");
        assert!(
            failed[0].1.contains("relay in connector.toml"),
            "{checks:?}"
        );
        assert_eq!(failed[1].0, "Relay");
        assert!(
            failed[1].1.starts_with("relay in connector.toml (\""),
            "{checks:?}"
        );
    }

    /// A relay other than the one a device paired on is a warning beside
    /// the relay's own check: that device's tasks would not arrive.
    #[tokio::test]
    async fn devices_paired_on_another_relay_are_a_warning() {
        let d = tempfile::tempdir().unwrap();
        DataDir::new(d.path())
            .save_peer(&test_peer(1, Some("Ann"), HOSTED, 100))
            .unwrap();
        // This computer, nothing listening: allowed, and does not answer.
        let local = format!("ws://127.0.0.1:{}/v1/ws", closed_port());
        let c = relay_checks(&options(d.path(), Some(&local)), None).await;
        assert_eq!(c.len(), 2, "{c:?}");
        assert_eq!((c[0].name, c[0].status), ("Relay", Status::Fail));
        // Shown without its path.
        let shown = local.trim_end_matches("/v1/ws");
        assert!(c[0].detail.starts_with(&format!("{shown}: ")), "{c:?}");
        assert_eq!(
            (c[1].name, c[1].status),
            ("Paired devices' relay", Status::Warn)
        );
        assert!(c[1].detail.contains("\"Ann\" ("), "{c:?}");
        assert!(c[1].detail.contains("\"wss://relay.batonly.ai\""), "{c:?}");
        assert!(c[1].fix.starts_with("remove --relay"), "{c:?}");
    }

    // ---- 12c 6a2 B5i: the Copies block ----

    fn copy(state: InstanceState, bytes: u64) -> InstanceRecord {
        let mut r = InstanceRecord::creating(
            InstanceId::mint(),
            RequesterId::mint(),
            "research",
            "018f0000-0000-7000-8000-000000000001".parse().unwrap(),
            Payer::Provider,
            CarriedSkills::default(),
            Timestamp::from_unix_seconds(1_000),
        );
        r.state = state;
        r.op = None;
        r.bytes_on_disk = bytes;
        r
    }

    fn facts<'a>(
        records: &'a [InstanceRecord],
        rt: Option<&'a serde_json::Value>,
    ) -> CopiesFacts<'a> {
        CopiesFacts {
            per_requester: true,
            records,
            max_instance_mb: 1024,
            min_free_disk_mb: 2048,
            free_disk_mb: Some(50_000),
            running: rt.is_some(),
            runtime: rt,
            answer: Answer::Given,
            gateway_down: false,
        }
    }

    fn text(checks: &[Check]) -> String {
        checks
            .iter()
            .map(|c| format!("{} {} {} {}", c.name, c.status.label(), c.detail, c.fix))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Counts by state, a failed copy with its code and the fix, a kept
    /// copy with its purge date, the disk used against the limit and the
    /// free disk against the floor.
    #[test]
    fn the_copies_block_counts_states_failures_kept_copies_and_disk() {
        let ready = copy(InstanceState::Ready, 10 * MB);
        let mut failed = copy(InstanceState::Failed, 1024 * MB);
        failed.failed = Some(Failure {
            code: FailureCode::RuntimeVerifyFailed,
            params: serde_json::Map::from_iter([(
                "detail_code".to_owned(),
                serde_json::json!("start_failed"),
            )]),
        });
        let mut kept = copy(InstanceState::Retained, 5 * MB);
        kept.keep_until = Some(Timestamp::from_unix_seconds(1_800_000_000));
        let records = [ready, failed.clone(), kept.clone()];
        let checks = copies_checks(&facts(&records, None));
        let all = text(&checks);
        assert!(all.contains("failed 1, ready 1, retained 1"), "{all}");
        // Tess, 16 Dec: with a failed copy the counts line is no pass.
        let counts = checks.iter().find(|c| c.name == "Copies").unwrap();
        assert_eq!(counts.status, Status::Fail);
        let ok = copies_checks(&facts(&[copy(InstanceState::Ready, MB)], None));
        assert_eq!(
            ok.iter().find(|c| c.name == "Copies").unwrap().status,
            Status::Pass
        );
        let f = checks.iter().find(|c| c.name == "Copy failed").unwrap();
        assert_eq!(f.status, Status::Fail);
        assert!(
            f.detail.contains(failed.instance_id.as_str())
                && f.detail.contains("runtime_verify_failed (start_failed)"),
            "{}",
            f.detail
        );
        assert!(
            f.fix
                .contains(&format!("instance retry {}", failed.instance_id)),
            "{}",
            f.fix
        );
        let k = checks.iter().find(|c| c.name == "Copy kept").unwrap();
        assert!(
            k.detail.contains(kept.instance_id.as_str()) && k.detail.contains("2027-01-15"),
            "{}",
            k.detail
        );
        let d = checks.iter().find(|c| c.name == "Copies disk").unwrap();
        assert_eq!(d.status, Status::Warn, "a copy at its limit: {}", d.detail);
        assert!(
            d.detail.contains("1039 MB used by 3 copies")
                && d.detail.contains("max_instance_mb 1024")
                && d.detail.contains(failed.instance_id.as_str()),
            "{}",
            d.detail
        );
        let free = checks.iter().find(|c| c.name == "Free disk").unwrap();
        assert_eq!(free.status, Status::Pass);
        // Free disk under the floor: a warning with the code the grant gets.
        let mut low = facts(&records, None);
        low.free_disk_mb = Some(100);
        let low = copies_checks(&low);
        let free = low.iter().find(|c| c.name == "Free disk").unwrap();
        assert_eq!(free.status, Status::Warn);
        assert!(free.detail.contains("disk_low"), "{}", free.detail);
        // Nothing yet.
        assert!(text(&copies_checks(&facts(&[], None))).contains("none yet"));
    }

    /// The runtime's state: OpenClaw serving or stopped with `rh-none`
    /// verified or not; Hermes running of the most and free memory; and
    /// "not running" when no connector answered.
    #[test]
    fn the_copies_runtime_line_reports_each_runtime() {
        let oc = |serving: bool, verified: bool| {
            copies_runtime_check(
                true,
                Some(
                    &serde_json::json!({"runtime":"openclaw","serving":serving,"dead_end_verified":verified}),
                ),
            )
        };
        let c = oc(true, true);
        assert_eq!(c.status, Status::Pass);
        assert!(c.detail.contains("serving") && c.detail.contains("rh-none verified"));
        assert_eq!(oc(true, false).status, Status::Fail);
        let stopped = oc(false, true);
        assert_eq!(stopped.status, Status::Warn);
        assert!(stopped.detail.contains("stopped"), "{}", stopped.detail);
        // Item 963: not serving while OpenClaw has not answered: one failing
        // line in Dee's words, the retry's real interval first in the fix.
        let waiting = copies_runtime_check(
            true,
            Some(&serde_json::json!({"runtime":"openclaw","serving":false,
                "dead_end_verified":false,"openclaw_ready":false})),
        );
        assert_eq!(waiting.status, Status::Fail);
        assert_eq!(
            waiting.detail,
            "Sharing started before OpenClaw was ready, so the copies of your agent for your friends aren't in use. Your friends can't pass cards until they are."
        );
        assert_eq!(
            waiting.fix,
            "Batonly tries again by itself every 2 minutes. Run batonly connector service restart. Or, in the app, turn sharing off and then on again."
        );
        assert_eq!(waiting.code.as_ref().unwrap().code, COPIES_NOT_TAKEN_IN);
        // OpenClaw answered and still not serving: another cause, as before.
        let other = copies_runtime_check(
            true,
            Some(&serde_json::json!({"runtime":"openclaw","serving":false,
                "dead_end_verified":true,"openclaw_ready":true})),
        );
        assert_eq!(other.status, Status::Warn);
        // The start's pace: quick for the first minute, then every 2 minutes.
        assert_eq!(
            super::super::copies_start_wait(std::time::Duration::from_secs(10)),
            super::super::COPIES_START_QUICK
        );
        assert_eq!(
            super::super::copies_start_wait(std::time::Duration::from_secs(61)),
            std::time::Duration::from_secs(120)
        );
        let hm = |running: u64, mem: Option<u64>| {
            copies_runtime_check(
                true,
                Some(
                    &serde_json::json!({"runtime":"hermes","running":running,"max_running":4,
                    "available_memory_mb":mem,"min_free_memory_mb":1024}),
                ),
            )
        };
        let c = hm(1, Some(8000));
        assert_eq!(c.status, Status::Pass);
        assert!(
            c.detail.contains("1 gateway(s) running of at most 4")
                && c.detail.contains("free memory 8000 MB"),
            "{}",
            c.detail
        );
        assert_eq!(hm(4, Some(8000)).status, Status::Warn);
        assert_eq!(hm(1, Some(10)).status, Status::Warn);
        assert_eq!(hm(1, None).status, Status::Pass);
        let off = copies_runtime_check(false, None);
        assert_eq!(off.status, Status::Skip);
        assert!(off.detail.contains("not running"), "{}", off.detail);
    }

    /// No copy content, token or path reaches a line: a failure's detail that
    /// is not a plain code, a path in the runtime's own record, the skills'
    /// names and a stray key in the runtime's report are all planted, and
    /// none appears.
    #[test]
    fn the_copies_block_leaks_no_content_token_or_path() {
        const PLANT: &str = "PLANTED-9f3a7c";
        let mut r = copy(InstanceState::Failed, MB);
        r.failed = Some(Failure {
            code: FailureCode::RuntimeWriteFailed,
            params: serde_json::Map::from_iter([
                (
                    "detail_code".to_owned(),
                    serde_json::json!(format!("/Users/sam/{PLANT}/home")),
                ),
                ("path".to_owned(), serde_json::json!(format!("/x/{PLANT}"))),
                (
                    "token".to_owned(),
                    serde_json::json!(format!("btyp_{PLANT}")),
                ),
            ]),
        });
        r.runtime =
            Some(serde_json::json!({"home": format!("/Users/sam/{PLANT}"), "token": PLANT}));
        r.skills = CarriedSkills::new(vec![crate::instances::store::SkillPin {
            name: format!("skill-{PLANT}"),
            sha256: PLANT.to_owned(),
        }]);
        let mut kept = copy(InstanceState::Retained, MB);
        kept.runtime = r.runtime.clone();
        kept.keep_until = Some(Timestamp::from_unix_seconds(1_800_000_000));
        let records = [r, kept];
        for rt in [
            serde_json::json!({"runtime":"openclaw","serving":true,"dead_end_verified":true,
                "home": format!("/Users/sam/{PLANT}")}),
            serde_json::json!({"runtime":"hermes","running":1,"max_running":4,
                "available_memory_mb":9000,"min_free_memory_mb":1024,"path": PLANT}),
        ] {
            let checks = copies_checks(&facts(&records, Some(&rt)));
            let all = text(&checks);
            assert!(all.contains("Copy failed"), "the block ran: {all}");
            assert!(!all.contains(PLANT), "{all}");
            assert!(!all.contains("/Users/"), "{all}");
            assert!(!all.contains("btyp_"), "{all}");
            // The code is still shown, in its plain form.
            assert!(all.contains("runtime_write_failed"), "{all}");
        }
    }

    /// With no `per_requester` agent the block says nothing for an empty
    /// store, and fails (with the start's code) for copies that remain.
    #[test]
    fn copies_left_with_no_per_requester_agent_fail_the_doctor_too() {
        let records = [copy(InstanceState::Retained, MB)];
        let mut f = facts(&records, None);
        f.per_requester = false;
        let checks = copies_checks(&f);
        assert_eq!(checks.len(), 1, "{}", text(&checks));
        assert_eq!(checks[0].status, Status::Fail);
        assert_eq!(
            checks[0].code.as_ref().map(|c| c.code),
            Some("per_requester_copies_remain")
        );
        let mut none = facts(&[], None);
        none.per_requester = false;
        assert_eq!(copies_checks(&none).len(), 0);
    }

    /// 12c 6a2 B5i: a Hermes agent served with copies has no shared home:
    /// the checks that read it say "copies" and read nothing (the control:
    /// a shared agent still gets its own lines).
    #[test]
    fn the_hermes_checks_do_not_read_a_shared_home_for_a_copies_agent() {
        let d = tempfile::tempdir().unwrap();
        let run = |copies: bool| {
            let mut out = Vec::new();
            hermes(
                &mut out,
                &HermesInput {
                    cdir: d.path(),
                    agent: "research",
                    hermes_bin: Some(Path::new("/nonexistent/hermes")),
                    model: None,
                    mode2: true,
                    allow_unreviewed: false,
                    allow_install_env: false,
                    copies,
                    service_env: false,
                    lookup: None,
                },
            );
            text(&out)
        };
        let shared = run(false);
        assert!(shared.contains("shared agent's Hermes home"), "{shared}");
        let copies = run(true);
        assert!(copies.contains("copies"), "{copies}");
        assert!(!copies.contains("shared agent's Hermes home"), "{copies}");
        assert!(!copies.contains("not written yet"), "{copies}");
    }

    /// C99 (Dee, 16 Dec): while the gateway line fails as not answering,
    /// the copies' "not taken in" line stands down to "Waiting for
    /// OpenClaw.": no failure, no pass, no fix; one line fails, not two.
    #[test]
    fn the_copies_line_stands_down_while_the_gateway_does_not_answer() {
        let records = [copy(InstanceState::Ready, MB)];
        let mut f = facts(&records, None);
        f.running = true;
        f.answer = Answer::StartWaitsForOpenClaw;
        f.gateway_down = true;
        let line = copies_checks(&f)
            .into_iter()
            .find(|c| c.name == "Copies runtime")
            .unwrap();
        assert_eq!(line.status, Status::Skip);
        assert_eq!(line.detail, COPIES_WAITING_SHORT);
        assert_eq!(line.fix, "");
        assert_eq!(line.code, None);
        // The same from the report of a connector that answers.
        f.answer = Answer::Given;
        let waiting = serde_json::json!({"runtime":"openclaw","serving":false,
            "dead_end_verified":false,"openclaw_ready":false});
        f.runtime = Some(&waiting);
        let line = copies_checks(&f)
            .into_iter()
            .find(|c| c.name == "Copies runtime")
            .unwrap();
        assert_eq!(line.status, Status::Skip);
        assert_eq!(line.detail, COPIES_WAITING_SHORT);
        // Any other copies line stays as it is with the gateway down.
        f.answer = Answer::None;
        f.runtime = None;
        let line = copies_checks(&f)
            .into_iter()
            .find(|c| c.name == "Copies runtime")
            .unwrap();
        assert_eq!(line.status, Status::Warn, "{}", line.detail);
        // The gateway answering: the copies line fails as #1800 says.
        f.gateway_down = false;
        f.answer = Answer::Given;
        f.runtime = Some(&waiting);
        let line = copies_checks(&f)
            .into_iter()
            .find(|c| c.name == "Copies runtime")
            .unwrap();
        assert_eq!(line.status, Status::Fail);
        assert_eq!(line.code.as_ref().unwrap().code, COPIES_NOT_TAKEN_IN);
    }

    /// 12c 6a2 B5i: with no connector running the doctor queues nothing and
    /// waits for nothing (`submit` is never called, and it returns at once);
    /// a running connector that does not answer within the bound gives a
    /// clear line, not a hang; one that answers gives its report.
    #[tokio::test]
    async fn the_doctor_asks_only_a_running_connector_and_only_for_so_long() {
        use crate::daemon::{CommandOutcome, CommandState};
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let t = std::time::Instant::now();
        let a = ask_runtime(false, Duration::from_secs(5), |_| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { Ok(CommandOutcome::Queued(CommandState::NotRunning)) }
        })
        .await;
        assert_eq!(a, Asked::NotRunning);
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "nothing queued"
        );
        assert!(t.elapsed() < Duration::from_millis(500), "no wait");
        // Running, but it never answers (the command stays queued, or the
        // submit itself hangs): the bound ends the wait.
        let bound = Duration::from_millis(100);
        let t = std::time::Instant::now();
        let hung = tokio::time::timeout(
            Duration::from_secs(10),
            ask_runtime(true, bound, |_| std::future::pending()),
        )
        .await
        .expect("the bound ends the wait");
        assert_eq!(hung, Asked::NoAnswer);
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        let queued = ask_runtime(true, bound, |_| async {
            Ok(CommandOutcome::Queued(CommandState::NotRunning))
        })
        .await;
        assert_eq!(queued, Asked::NoAnswer);
        // The line B reads.
        let records = [copy(InstanceState::Ready, MB)];
        let mut f = facts(&records, None);
        f.running = true;
        f.answer = Answer::None;
        let line = copies_checks(&f)
            .into_iter()
            .find(|c| c.name == "Copies runtime")
            .unwrap();
        assert_eq!(line.status, Status::Warn);
        assert!(
            line.detail.contains("did not answer within 5 s"),
            "{}",
            line.detail
        );
        // Item 963: no answer because the copies' start waits for OpenClaw
        // (the start's own record, fresh): the line fails in Dee's words,
        // with the code the app's check words.
        f.answer = Answer::StartWaitsForOpenClaw;
        let line = copies_checks(&f)
            .into_iter()
            .find(|c| c.name == "Copies runtime")
            .unwrap();
        assert_eq!(line.status, Status::Fail);
        assert_eq!(line.detail, COPIES_WAITING_FOR_OPENCLAW);
        assert_eq!(line.fix, copies_waiting_fix());
        assert_eq!(line.code.as_ref().unwrap().code, COPIES_NOT_TAKEN_IN);
        // The record is read only when there was no answer: an answer is
        // what the doctor goes by.
        f.answer = Answer::Given;
        f.runtime = None;
        let line = copies_checks(&f)
            .into_iter()
            .find(|c| c.name == "Copies runtime")
            .unwrap();
        assert_ne!(line.status, Status::Fail, "{}", line.detail);
        // An answer.
        let rt = serde_json::json!({"runtime":"openclaw","serving":true,"dead_end_verified":true});
        let ok = ask_runtime(true, bound, |_| {
            let v = serde_json::json!({"ok": true, "runtime": rt});
            async move { Ok(CommandOutcome::Done(v)) }
        })
        .await;
        assert!(matches!(ok, Asked::Report(_)), "{ok:?}");
    }

    /// B5I-02: no line of the doctor's run for a Hermes copies agent names a
    /// path under the data directory or B's home (planted in both), whether
    /// or not the copies' homes are inside B's home.
    #[tokio::test]
    async fn no_doctor_line_for_a_copies_agent_names_a_home_path() {
        const PLANT: &str = "PLANTED-d17e44";
        if cfg!(windows) {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let b_home = d.path().join(format!("home-{PLANT}"));
        let data = b_home.join(format!("data-{PLANT}"));
        std::fs::create_dir_all(&data).unwrap();
        let cfg = ConnectorConfig::parse(
            "[runtime]\nkind = \"hermes\"\nhermes_bin = \"/nonexistent/hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\nbase_url = \"https://models.example/v1\"\napi_key_env = \"OPENROUTER_API_KEY\"\n[[agents]]\nid = \"research\"\nname = \"Research\"\nisolation = \"per_requester\"\n",
        )
        .unwrap();
        for home in [Some(b_home.clone()), Some(d.path().join("elsewhere")), None] {
            let mut o = DoctorOptions::new(&data);
            o.home = home;
            let mut out = Vec::new();
            runtime(&mut out, &cfg, &o).await;
            copies(&mut out, &cfg, &o).await;
            let all = text(&out);
            assert!(all.contains("Lockdown"), "the checks ran: {all}");
            assert!(!all.contains(PLANT), "{:?}: {all}", o.home);
            assert!(!all.contains(data.to_str().unwrap()), "{all}");
        }
        // Inside B's home: a warning, without the path.
        let mut o = DoctorOptions::new(&data);
        o.home = Some(b_home);
        let mut out = Vec::new();
        runtime(&mut out, &cfg, &o).await;
        let line = out.iter().find(|c| c.name == "Data directory").unwrap();
        assert_eq!(line.status, Status::Warn);
        assert!(
            line.detail.contains("copies' Hermes homes"),
            "{}",
            line.detail
        );
    }

    /// B5I-01: B's own provider named like a copy's is reported, by name.
    #[test]
    fn a_foreign_copy_named_provider_is_reported_by_name_only() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("openclaw.json");
        let foreign = serde_json::json!({"baseUrl": "https://api.example/v1", "apiKey": "sk-secret-0123456789abcdef"});
        let ours = crate::runtime::openclaw::instances::instance_provider(
            &crate::runtime::openclaw::instances::ProxyTarget {
                port: 18_901,
                model: "m".into(),
            },
            "btyp_profile-token-two-xxxx",
        );
        let ours_again = ours.clone();
        std::fs::write(
            &p,
            serde_json::json!({"models": {"providers": {
                "batonly-proxy-0123456789ab": foreign, "batonly-proxy-ba9876543210": ours,
                "fake": {"baseUrl": "http://127.0.0.1:1/v1"}}}})
            .to_string(),
        )
        .unwrap();
        // The store holds C2 only; C1's name is B's.
        let known_c2 = |id: &crate::instances::InstanceId| id.as_str() == "rh-req-ba9876543210";
        let c = foreign_provider_check(&p, &known_c2).expect("a warning");
        assert_eq!(c.status, Status::Warn);
        assert!(
            c.detail.contains("batonly-proxy-0123456789ab"),
            "{}",
            c.detail
        );
        assert!(!c.detail.contains("ba9876543210"), "{}", c.detail);
        assert!(!text(&[c]).contains("sk-secret"));
        std::fs::write(&p, "{}").unwrap();
        assert!(foreign_provider_check(&p, &known_c2).is_none());
        // A same-shaped provider the records never held is reported too.
        std::fs::write(
            &p,
            serde_json::json!({"models": {"providers": {"batonly-proxy-ba9876543210": ours_again}}})
                .to_string(),
        )
        .unwrap();
        assert!(
            foreign_provider_check(&p, &known_c2).is_none(),
            "known and shaped"
        );
        assert!(
            foreign_provider_check(&p, &|_| false).is_some(),
            "shaped but unknown"
        );
    }

    /// #1351: the `OpenClaw program` check's `problem` comes from the
    /// refusal's code, never from a path.
    #[test]
    fn openclaw_problem_reads_the_code() {
        use super::openclaw_problem as p;
        assert_eq!(
            p("OpenClaw: openclaw_program_missing: the program"),
            Some("program_missing")
        );
        assert_eq!(
            p("OpenClaw: openclaw_node_missing: x"),
            Some("node_missing")
        );
        assert_eq!(
            p("OpenClaw: openclaw_program_other_account: it belongs (its interpreter); Batonly"),
            Some("other_account")
        );
        assert_eq!(p("openclaw_program_cannot_tell: x"), Some("cannot_tell"));
        assert_eq!(
            p("openclaw_program_check_unfinished: x"),
            Some("check_unfinished")
        );
        assert_eq!(p("OpenClaw: config_path /x must be absolute"), None);
        assert_eq!(p("openclaw_bin /x: denied"), None);
    }
}

#[cfg(test)]
mod refusal_path_tests {
    use crate::runtime::hermes::version::Verdict;
    use crate::runtime::program_trust::Problem;

    /// #1383: the doctor's "Hermes release" detail of a trust refusal names
    /// the path of each finding; other verdicts are left as they are.
    #[test]
    fn a_trust_refusal_names_its_paths_in_the_doctor() {
        let lines = vec!["program_cannot_tell: x (its Python environment): C:\\p\\venv".to_owned()];
        let v = super::verdict_with_paths(
            Verdict::NotAllowed("hermes_program_cannot_tell".into(), Problem::CannotTell),
            &lines,
        );
        let Verdict::NotAllowed(why, _) = v else {
            panic!("{v:?}")
        };
        assert!(why.ends_with(" [program_cannot_tell: x (its Python environment): C:\\p\\venv]"));
        let u = super::verdict_with_paths(Verdict::Unknown("u".into()), &lines);
        assert!(matches!(u, Verdict::Unknown(w) if w == "u"));
    }
}
