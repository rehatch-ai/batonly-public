//! `batonly connector doctor` for OpenClaw (#394): the checks the adapter
//! runs at start ([`super::OpenClawAdapter::start`] and its readiness), but
//! read-only. Nothing is written to B's config, and no gateway call
//! changes anything (`status` and an Agent Card `GET`).

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use super::control::OpenClawControl;
use super::http::HttpClient;
use super::shared_config;
use super::{MIN_VERSION, OpenClawConfig, parse_version, read_config, release_version};
use crate::daemon::doctor::{
    Check, OPENCLAW_GATEWAY_NOT_ANSWERING, RELEASE_REVIEWED, RELEASE_UNREVIEWED_ALLOWED,
    RELEASE_UNREVIEWED_REFUSED, Status, release_code,
};
use crate::lockdown::{
    GlobalToolsProfile, HeartbeatEra, OPENCLAW_HEARTBEAT_RETIRED, SharedAgentTools,
};

/// How long the doctor waits for the gateway's Agent Card.
const HTTP_WAIT: Duration = Duration::from_secs(5);

/// What the OpenClaw checks need.
#[derive(Debug)]
#[allow(clippy::struct_excessive_bools)] // independent facts the caller read
pub struct DoctorInput<'a> {
    /// `[runtime] gateway_url`.
    pub gateway_url: &'a str,
    /// The shared agent.
    pub agent_id: &'a str,
    /// B's `openclaw.json` (resolved, absolute).
    pub config_path: &'a Path,
    /// The port OpenClaw's own config and environment give the gateway
    /// ([`crate::daemon::setup::openclaw_gateway_port`]).
    pub config_port: u16,
    /// `[runtime] allow_unreviewed_runtime_version`.
    pub allow_unreviewed: bool,
    /// The connector's directory, where the adapter keeps its records
    /// (the hook refusal among them).
    pub records_dir: &'a Path,
    /// How long to wait for a gateway that does not answer yet (#1496): it
    /// may be starting. Zero asks once.
    pub gateway_wait: Duration,
    /// The agent's lookups (C62): how the lookup tool is started when they
    /// are on, so the config is judged as the connector writes it.
    pub lookup: Option<&'a crate::lookup::give::Launch>,
    /// The agent's isolation is `per_requester` (item 937): the connector
    /// then writes the shared agent's dead end (both `a2a` bindings to
    /// `rh-none`, `rh-none` in `exposeAgents`) and the copies, and the
    /// Lockdown line judges the shared agent as the run path does, with
    /// exactly those writes taken back out ([`super::instances::strip_copies`]).
    pub copies: bool,
    /// The running connector's copies' start fails while OpenClaw is not
    /// ready and is tried again ([`crate::daemon::copies_wait_for_openclaw`],
    /// item 963): a gateway that does not answer is then said with the
    /// retry (C99, #1817), and a friend's card waits in the connector.
    pub copies_retry: bool,
    /// A connector runs on the data folder ([`crate::daemon::is_running`]).
    /// When none does, the Lockdown line judges what every start writes or
    /// makes on the shared agent before its own verify as the start leaves
    /// it (C105, #1851): its entry and bindings, the three switches, the
    /// lookup tool's names in B's agents' deny lists, and on disk memory
    /// dreaming's files and the missing folder. While one runs, everything
    /// as it is.
    pub connector_running: bool,
}

/// The not-answering line's parameter while the copies' start is retried
/// (C99): the app's check words it with the retry (Dee, 16 Dec).
pub const COPIES_RETRY_PARAM: &str = "copies_retry";

/// The connector's own words for that retry, after the fix (Dee, 16 Dec):
/// the copies' start is tried again every [`crate::daemon::COPIES_START_EVERY`].
#[must_use]
pub fn copies_retry_sentence() -> String {
    format!(
        "Batonly tries again by itself every {} minutes.",
        crate::daemon::COPIES_START_EVERY.as_secs() / 60
    )
}

/// A not-answering line (either gateway line) said with the copies'
/// retry: the code's parameter, and the sentence after its fix.
fn with_copies_retry(mut c: Check) -> Check {
    if let Some(code) = c
        .code
        .as_mut()
        .filter(|k| k.code == OPENCLAW_GATEWAY_NOT_ANSWERING)
    {
        code.params.push((COPIES_RETRY_PARAM, "true".to_owned()));
        c.fix = format!("{} {}", c.fix, copies_retry_sentence());
    }
    c
}

/// How often a gateway that does not answer yet is asked again within
/// [`DoctorInput::gateway_wait`].
const GATEWAY_RETRY: Duration = Duration::from_secs(2);

/// Run the OpenClaw checks with `control` (the CLI the connector would
/// run), in order.
pub async fn checks(input: &DoctorInput<'_>, control: &dyn OpenClawControl) -> Vec<Check> {
    let mut out = Vec::new();
    let settings = OpenClawConfig::new(
        input.gateway_url,
        input.agent_id,
        input.config_path.to_path_buf(),
        "/".into(),
        "/".into(),
    );
    if let Err(e) = settings.validate() {
        out.push(Check::fail(
            "OpenClaw settings",
            e.to_string(),
            "fix [runtime] gateway_url or the agent ID in connector.toml",
        ));
        return out;
    }
    // A0b (#68): check the runtime's version before checking whether it is
    // set up, so a version Batonly does not support is named first and the
    // "set up OpenClaw" line is not shown in its place.
    let cli = cli(&mut out, control).await;
    if cli.is_none() {
        // The version could not be read: A0b's words for that, with the one
        // that works, before any "set up OpenClaw" line.
        reviewed_unreadable(&mut out);
        return out;
    }
    let release_refused = cli_release_refuses(cli.as_deref(), input.allow_unreviewed);
    if release_refused {
        reviewed(&mut out, input.allow_unreviewed, &[cli.as_deref()]);
        // With no config there is nothing else to check: the version words
        // stand in for "set up OpenClaw". With a config, the remaining
        // checks still run (their own lines are added after the refusal).
        if !input.config_path.exists() {
            return out;
        }
    }
    // The gateway over HTTP, then through the CLI: the CLI's gateway calls
    // (the live checks) go to the same port (the connector passes
    // gateway_url's port as OPENCLAW_GATEWAY_PORT), and the gateway's
    // version decides the heartbeat rules. A gateway that does not answer
    // both yet may be starting (#1496): asked again until `gateway_wait`
    // has passed, and only the last answer is reported.
    let until = tokio::time::Instant::now() + input.gateway_wait;
    let status = loop {
        let mut lines = Vec::new();
        let reachable = gateway(&mut lines, &settings.gateway_url, input.config_port).await;
        let status = if reachable {
            gateway_cli(&mut lines, control).await
        } else {
            super::GatewayStatus::default()
        };
        let fails = || lines.iter().filter(|c| c.status == Status::Fail);
        // Only a gateway that does not answer may be starting: any other
        // failure (another port, an auth error) is reported at once.
        let starting = fails().next().is_some()
            && fails().all(|c| {
                c.code
                    .as_ref()
                    .is_some_and(|k| k.code == OPENCLAW_GATEWAY_NOT_ANSWERING)
            });
        if !starting || tokio::time::Instant::now() + GATEWAY_RETRY > until {
            if input.copies_retry {
                out.extend(lines.into_iter().map(with_copies_retry));
            } else {
                out.extend(lines);
            }
            break status;
        }
        tokio::time::sleep(GATEWAY_RETRY).await;
    };
    let gateway_version = status.version;
    if !release_refused {
        reviewed(
            &mut out,
            input.allow_unreviewed,
            &[cli.as_deref(), gateway_version.as_deref()],
        );
    }
    hook_refusal(&mut out, input.records_dir, status.pid);
    let config = config_file(&mut out, input.config_path, input.copies);
    let Some((text, root)) = config else {
        return out;
    };
    // C70: B's global `tools.profile` is judged by the versions just read.
    let versions = [cli.as_deref(), gateway_version.as_deref()];
    let profile = ProfileRule::of(&versions);
    match removed_at_start(input, &root, control, versions).await {
        Some(names) => out.push(Check::pass(
            KEPT_SETTINGS,
            format!(
                "{} will be removed by the connector when it starts, as you said yes to before (by value; the start removes them before its own check)",
                names.join(", ")
            ),
        )),
        None => kept_settings(&mut out, &root, input.agent_id, control, profile).await,
    }
    let cli_release = cli.as_deref().and_then(release_version);
    if gateway_version.is_none() && cli_release.is_some_and(|v| v >= OPENCLAW_HEARTBEAT_RETIRED) {
        out.push(Check::skip(
            "Heartbeat rules",
            "the gateway has not reported its version, and the rules depend on it",
        ));
    } else {
        let era = HeartbeatEra::of(&[
            cli_release,
            gateway_version.as_deref().and_then(release_version),
        ]);
        heartbeat(&mut out, &root, input.agent_id, era);
        lockdown(&mut out, &text, &root, input, era, profile);
    }
    out
}

/// B's config file, as the adapter reads it, with no foreign A2A peers.
fn config_file(out: &mut Vec<Check>, path: &Path, copies: bool) -> Option<(String, Value)> {
    match read_config(path) {
        Ok(c) => {
            // With copies, a copy's peer is the connector's too, as the run
            // path counts it (`foreign_peers_beside_copies`), but here only
            // the peer of a copy whose entry the connector wrote (item 937).
            let foreign = if copies {
                let ids = super::instances::copy_entry_ids(&c.1);
                shared_config::foreign_peers(&c.1)
                    .into_iter()
                    .filter(|n| !ids.contains(n))
                    .collect()
            } else {
                shared_config::foreign_peers(&c.1)
            };
            if foreign.is_empty() {
                out.push(Check::pass("OpenClaw config", path.display().to_string()));
                Some(c)
            } else {
                out.push(
                    Check::fail(
                        "OpenClaw config",
                        format!(
                            "channels.a2a has peers Batonly did not create ({})",
                            foreign.join(", ")
                        ),
                        "remove them, or share a separate OpenClaw instance",
                    )
                    .with_code(crate::daemon::doctor::OPENCLAW_FOREIGN_PEERS, Vec::new()),
                );
                None
            }
        }
        Err(e) => {
            out.push(Check::fail(
                "OpenClaw config",
                e.to_string(),
                "check [runtime] config_path, and that the file is valid (`openclaw config validate`)",
            ));
            None
        }
    }
}

/// The CLI the connector runs: its version, if usable.
async fn cli(out: &mut Vec<Check>, control: &dyn OpenClawControl) -> Option<String> {
    match control.version().await {
        Ok(v) if parse_version(&v).is_some_and(|p| p >= MIN_VERSION) => {
            out.push(Check::pass("OpenClaw CLI", format!("OpenClaw {v}")));
            Some(v)
        }
        Ok(v) => {
            out.push(Check::fail(
                "OpenClaw CLI",
                if parse_version(&v).is_some() {
                    format!(
                        "OpenClaw {v} is older than {}.{}.{}",
                        MIN_VERSION.0, MIN_VERSION.1, MIN_VERSION.2
                    )
                } else {
                    format!("OpenClaw {v} is not a version Batonly can read")
                },
                "upgrade OpenClaw",
            ));
            // Still handed to the release check: A0b's words name it too old
            // or unreadable, with the version that works.
            Some(v)
        }
        Err(e) => {
            out.push(Check::fail(
                "OpenClaw CLI",
                e.to_string(),
                "install OpenClaw, or set [runtime] openclaw_bin to its `openclaw`",
            ));
            None
        }
    }
}

/// Whether the release check will fail for this CLI version (A0b: checked
/// before the config, so "set up OpenClaw" is not said in its place).
fn cli_release_refuses(cli: Option<&str>, allow: bool) -> bool {
    let Some(v) = cli else {
        return true;
    };
    if super::refused_version(v).is_some() {
        return true;
    }
    if !super::readable_version(v) {
        return true;
    }
    if parse_version(v).is_some_and(|p| p < MIN_VERSION) {
        // Below the adapter minimum: refused with or without the opt-in.
        return true;
    }
    super::unreviewed_version(v).is_some() && !allow
}

/// The code-and-parameters part of a refusal reason, before its `): `.
fn reason_prefix(why: &str) -> String {
    why.split_once("): ")
        .map_or_else(|| why.to_owned(), |(p, _)| format!("{p})"))
}

/// The `OpenClaw release` failure when the CLI's version could not be read.
fn reviewed_unreadable(out: &mut Vec<Check>) {
    use crate::version_words::{OpenclawStanding, terminal_openclaw};
    let words = terminal_openclaw(OpenclawStanding::Unreadable, None);
    out.push(release_code(
        Check::fail(
            "OpenClaw release",
            crate::version_words::with_prefix(
                "openclaw_version_unknown (version=unknown)",
                &format!("{words} {}", super::install_advice()),
            ),
            "run `openclaw --version` and check [runtime] openclaw_bin",
        ),
        "openclaw",
        "unknown",
        RELEASE_UNREVIEWED_REFUSED,
    ));
}

/// Whether the CLI's and the gateway's versions are reviewed releases
/// ([`super::unreviewed_version`]): a failure, or a warning when B opted
/// in to serving them anyway.
fn reviewed(out: &mut Vec<Check>, allow: bool, versions: &[Option<&str>]) {
    use crate::version_words::{OpenclawStanding, openclaw_standing, terminal_openclaw};
    let (y, m, p) = super::MAX_REVIEWED_VERSION;
    // From FIRST_REFUSED_VERSION on, the opt-in does not serve it (#927):
    // a failure whatever `allow` says, ahead of every other reason.
    if let Some((v, why)) = versions
        .iter()
        .flatten()
        .find_map(|v| super::refused_version(v).map(|why| (v, why)))
    {
        let words = terminal_openclaw(OpenclawStanding::TooNew, Some(v));
        out.push(release_code(
            Check::fail(
                "OpenClaw release",
                crate::version_words::with_prefix(
                    &reason_prefix(&why),
                    &format!("{words} {}", super::install_advice()),
                ),
                format!("install OpenClaw {y}.{m}.{p}"),
            ),
            "openclaw",
            v,
            RELEASE_UNREVIEWED_REFUSED,
        ));
        return;
    }
    // A version that can't be read is refused with or without the opt-in,
    // and is the reason given (its `version` is "unknown"); else the first
    // version that is not reviewed (the CLI's before the gateway's).
    let unreadable = versions
        .iter()
        .flatten()
        .find(|v| !super::readable_version(v));
    if unreadable.is_some() {
        let words = terminal_openclaw(OpenclawStanding::Unreadable, None);
        out.push(release_code(
            Check::fail(
                "OpenClaw release",
                crate::version_words::with_prefix(
                    "openclaw_version_unknown (version=unknown)",
                    &format!("{words} {}", super::install_advice()),
                ),
                format!("install OpenClaw {y}.{m}.{p}"),
            ),
            "openclaw",
            "unknown",
            RELEASE_UNREVIEWED_REFUSED,
        ));
        return;
    }
    let first = versions
        .iter()
        .flatten()
        .find_map(|v| super::unreviewed_version(v).map(|why| (v, why)));
    let Some((version, why)) = first else {
        if let Some(v) = versions.iter().flatten().next() {
            let standing = openclaw_standing(Some(v));
            if standing == OpenclawStanding::Supported {
                out.push(release_code(
                    Check::pass("OpenClaw release", format!("reviewed ({y}.{m}.{p})")),
                    "openclaw",
                    v,
                    RELEASE_REVIEWED,
                ));
            }
        }
        return;
    };
    let key = crate::runtime::UNREVIEWED_VERSION_OPT_IN;
    let below_min = parse_version(version).is_some_and(|p| p < MIN_VERSION);
    if allow && !below_min {
        out.push(release_code(
            Check::warn(
                "OpenClaw release",
                format!("UNREVIEWED, served only because {key} = true: {why}"),
                format!("install OpenClaw {y}.{m}.{p} and remove {key} from connector.toml"),
            ),
            "openclaw",
            version,
            RELEASE_UNREVIEWED_ALLOWED,
        ));
    } else {
        let standing = openclaw_standing(Some(version));
        let words = terminal_openclaw(standing, Some(version));
        let advice = if below_min {
            super::install_advice()
        } else {
            super::unreviewed_advice()
        };
        out.push(release_code(
            Check::fail(
                "OpenClaw release",
                crate::version_words::with_prefix(
                    &reason_prefix(&why),
                    &format!("{words} {advice}"),
                ),
                format!("install OpenClaw {y}.{m}.{p}"),
            ),
            "openclaw",
            version,
            RELEASE_UNREVIEWED_REFUSED,
        ));
    }
}

/// The gateway at `url` answers HTTP; `config_port` is the port OpenClaw's
/// own config gives it, named when they differ.
async fn gateway(out: &mut Vec<Check>, url: &str, config_port: u16) -> bool {
    // The gateway the connector sends tasks to: any HTTP answer will do (a
    // 404 Agent Card only means no peer is configured yet).
    let http = HttpClient::new(HTTP_WAIT, super::OPENCLAW_BODY_CAP);
    let card = http
        .get(&format!("{url}/.well-known/agent-card.json"))
        .await;
    let url_port = url.parse::<::http::Uri>().ok().and_then(|u| u.port_u16());
    let port_hint = if url_port == Some(config_port) {
        String::new()
    } else {
        format!(
            "; OpenClaw's config puts its gateway on port {}, not {}",
            config_port,
            url_port.map_or_else(|| "?".to_owned(), |p| p.to_string())
        )
    };
    let reachable = card.is_ok();
    match card {
        Ok(r) => {
            out.push(Check::pass(
                "OpenClaw gateway",
                format!("{} answers (HTTP {})", url, r.status.as_u16()),
            ));
            if !port_hint.is_empty() {
                out.push(Check::warn(
                    "OpenClaw gateway port",
                    format!(
                        "something answers at {url}, but OpenClaw's config and environment put its gateway on port {config_port}"
                    ),
                    "make sure gateway_url is the gateway of the openclaw.json in config_path",
                ));
            }
        }
        Err(e) => {
            const FIX: &str = "start the gateway (`openclaw gateway start`), and make [runtime] gateway_url match its port";
            let detail = format!("{} does not answer ({}){port_hint}", url, http_failure(&e));
            // On another port than OpenClaw's own config gives: not a
            // gateway that is only starting, so no wait is suggested.
            out.push(if port_hint.is_empty() {
                Check::fail(
                    "OpenClaw gateway",
                    detail,
                    format!("if the gateway was just started, wait a moment and check again; otherwise {FIX}"),
                )
                .with_code(OPENCLAW_GATEWAY_NOT_ANSWERING, Vec::new())
            } else {
                Check::fail("OpenClaw gateway", detail, FIX)
            });
        }
    }
    reachable
}

/// A hook refusal the connector recorded and has not lifted
/// ([`super::HookRefusal`]): what is left to do, plainly. `pid` is the
/// gateway's now, if `status` named one. Nothing is said when there is no
/// record.
fn hook_refusal(out: &mut Vec<Check>, records_dir: &Path, pid: Option<u64>) {
    let path = records_dir.join(super::HOOK_REFUSAL_FILE);
    let Some(record) = super::HookRefusal::load(&path) else {
        return;
    };
    if record.restarted(pid) {
        out.push(Check::pass(
            "Hook packs and plugins",
            "the hook packs and plugins are gone and the OpenClaw gateway has restarted since; the connector serves again at its next check",
        ));
        return;
    }
    let (detail, mut fix) = if record.clean_seen {
        (
            super::restart_once_more(),
            "restart the OpenClaw gateway, then start the connector".to_owned(),
        )
    } else {
        (
            "the connector refused hook packs or plugins at its last check and has not seen them gone since".to_owned(),
            "remove or move the hook packs (out of OpenClaw's hooks directories, or to another OpenClaw instance) and uninstall the plugins (`openclaw plugins uninstall <id>`), start the connector once so that it sees them gone, then restart the OpenClaw gateway".to_owned(),
        )
    };
    // The connector tells a restart by the gateway's process ID. One that
    // keeps its ID across restarts (PID 1 in a container) never shows one.
    if record.outlived_restart {
        use std::fmt::Write as _;
        let _ = write!(
            fix,
            ". If the gateway has restarted already and still has the same process ID ({}; PID 1 in a container, say), the connector can't see the restart: stop the connector, check that the packs and plugins are gone and that the gateway has restarted, then delete {}",
            record
                .pid
                .map_or_else(|| "unknown".to_owned(), |p| p.to_string()),
            path.display()
        );
    }
    out.push(Check::fail("Hook packs and plugins", detail, fix));
}

/// `openclaw gateway call status` (read-only): the CLI reaches the
/// gateway. Its version and pid, where it names them.
async fn gateway_cli(out: &mut Vec<Check>, control: &dyn OpenClawControl) -> super::GatewayStatus {
    match control.gateway_status().await {
        Ok(status) => {
            out.push(Check::pass(
                "OpenClaw gateway (CLI)",
                format!(
                    "`openclaw gateway call status` reaches it ({})",
                    status.version.as_deref().map_or_else(
                        || "no version named".to_owned(),
                        |v| format!("OpenClaw {v}")
                    )
                ),
            ));
            status
        }
        Err(e) => {
            const FIX: &str = "check the CLI reaches it (`openclaw gateway status`; gateway auth in openclaw.json): the connector checks the gateway through these calls";
            let detail = format!("`openclaw gateway call status` failed: {e}");
            // Only a call that got no answer may be a gateway still
            // starting; an auth error or an odd answer is not, so no wait
            // is suggested for it.
            out.push(if super::is_unreachable(&e) {
                Check::fail(
                    "OpenClaw gateway (CLI)",
                    detail,
                    format!("if the gateway was just started, wait a moment and check again; otherwise {FIX}"),
                )
                .with_code(OPENCLAW_GATEWAY_NOT_ANSWERING, Vec::new())
            } else {
                Check::fail("OpenClaw gateway (CLI)", detail, FIX)
            });
            super::GatewayStatus::default()
        }
    }
}

/// The heartbeat rules ([`shared_config::check_heartbeat_before_write`]),
/// and the warning about B's own agents' heartbeat spend.
fn heartbeat(out: &mut Vec<Check>, root: &Value, agent: &str, era: HeartbeatEra) {
    match shared_config::check_heartbeat_before_write(root, agent, era) {
        Ok(()) => out.push(Check::pass("Heartbeat rules", "the shared agent runs no heartbeat turns")),
        Err(e) => out.push(Check::fail(
            "Heartbeat rules",
            e.to_string(),
            "pin OpenClaw's heartbeat to your own agent and turn it off: `openclaw config set agents.defaults.heartbeat '{\"agentId\":\"main\",\"every\":\"0m\"}'` (your agent's ID for main); see \"OpenClaw heartbeat\" in docs/dev/connector.md",
        )),
    }
    if let Some(w) = shared_config::heartbeat_warning(root, agent, era) {
        out.push(Check::warn("Heartbeat spend", w, ""));
    }
}

/// How the doctor judges B's global `tools.profile` (C70) with the
/// versions it could read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProfileRule {
    /// Every version is known: [`GlobalToolsProfile::of`] judges.
    Known(GlobalToolsProfile),
    /// A version is not known yet (the gateway does not answer, or has not
    /// named it) and every one that is known is a reviewed release: whether
    /// `tools.profile: "full"` may stay is not known yet. The connector
    /// still refuses it ([`GlobalToolsProfile::Refused`]: unknown never
    /// becomes accepted); the doctor shows no line that only it would fail
    /// while the gateway does not answer (Tess, 16 Dec; #1817), and names
    /// everything refused whatever the versions turn out to be.
    Pending,
}

impl ProfileRule {
    fn of(versions: &[Option<&str>]) -> Self {
        let rule = GlobalToolsProfile::of(versions);
        let reviewed = |v: &str| super::unreviewed_version(v).is_none();
        if rule == GlobalToolsProfile::Refused
            && versions.iter().any(Option::is_none)
            && versions.iter().flatten().all(|v| reviewed(v))
        {
            Self::Pending
        } else {
            Self::Known(rule)
        }
    }
}

/// What a line judged by `judge` under `rule` says, or `None` for no line:
/// with the versions not known, a refusal that only an accepted
/// `tools.profile: "full"` would lift. Judged as the connector judges it
/// now (refused) otherwise, so unknown never passes what refused fails.
fn judged<T, E>(
    rule: ProfileRule,
    judge: impl Fn(GlobalToolsProfile) -> Result<T, E>,
) -> Option<Result<T, E>> {
    match rule {
        ProfileRule::Known(profile) => Some(judge(profile)),
        ProfileRule::Pending => match judge(GlobalToolsProfile::Refused) {
            Err(_) if judge(GlobalToolsProfile::Accepted).is_ok() => None,
            other => Some(other),
        },
    }
}

/// The lockdown on the shared agent's entry, once the connector has
/// written it (before, the connector writes and checks it at start).
#[allow(clippy::too_many_lines)] // one line, judged in order
fn lockdown(
    out: &mut Vec<Check>,
    text: &str,
    root: &Value,
    input: &DoctorInput<'_>,
    era: HeartbeatEra,
    rule: ProfileRule,
) {
    let agent = input.agent_id;
    match crate::lockdown::openclaw_sessions_note(root) {
        Ok(note) => out.push(Check::pass("Shared agent's sessions", note)),
        Err(w) => out.push(Check::warn(
            "Shared agent's sessions",
            w,
            "run `batonly connector run` once: it writes tools.agentToAgent.allow (your own agents)",
        )),
    }
    if root.pointer(&format!("/agents/entries/{agent}")).is_none() {
        out.push(Check::pass(
            "Lockdown",
            format!("agents.entries.{agent} is not written yet; the connector writes and checks it when it starts"),
        ));
        return;
    }
    let dir = input.config_path.parent();
    // What the gateway settings line refuses is judged on the file as it
    // is (the copies in), as that line judges it.
    let raw = root;
    // With copies, the shared agent is judged as the run path judges it
    // (`shared_config::verify_with_instances_apart`): the connector's own
    // copy writes taken out exactly, the rest as written. The copies'
    // own entries are judged by the running connector, which holds their
    // template (item 937).
    let stripped;
    let (text, root) = if input.copies {
        let ids = super::instances::copy_entry_ids(root);
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        let slots_on = root
            .pointer("/models/providers")
            .and_then(Value::as_object)
            .is_some_and(|p| {
                p.keys()
                    .any(|k| k.starts_with(super::slots::SLOT_PROVIDER_PREFIX))
            });
        let v = super::instances::strip_copies(root, agent, &ids, slots_on);
        stripped = (serde_json::to_string(&v).unwrap_or_default(), v);
        (stripped.0.as_str(), &stripped.1)
    } else {
        (text, root)
    };
    // C105 (#1851, Randy's scope; after the copies are taken out, as the
    // run path judges them): with no connector running on the data
    // folder, what every start writes on the shared agent itself is judged
    // as the start writes it (its entry and bindings, the three switches,
    // the lookup tool's names in B's own agents' deny lists;
    // `shared_config::as_started_on_shared_agent`): put-back (C61) takes
    // the switches back when sharing stops and leaves the entry, and the
    // start writes all of them before its own verify, which refuses before
    // serving. Everything else is judged as it is. While a connector runs,
    // the file as it is: a switch turned back on by hand is refused, as the
    // running connector refuses it.
    let workspace = shared_workspace(input.records_dir, agent);
    let started;
    let (text, root) = if input.connector_running {
        (text, root)
    } else {
        let v = shared_config::as_started_on_shared_agent(root, agent, &workspace, input.lookup);
        started = (serde_json::to_string(&v).unwrap_or_default(), v);
        (started.0.as_str(), &started.1)
    };
    let settings = |text: &str, root: &Value, profile: GlobalToolsProfile| {
        SharedAgentTools::from_openclaw_config_with_lookup(
            text,
            agent,
            dir,
            era,
            profile,
            input.lookup,
        )
        .map_err(|e| e.to_string())
        .and_then(|t| t.check().map_err(|e| e.to_string()))
        .and_then(|()| shared_config::check_routes(root, agent).map_err(|e| e.to_string()))
    };
    // Each refusal with the part it is in (C105), for the app's words.
    let judge = |profile: GlobalToolsProfile| {
        // With no connector running, the settings the gateway settings
        // line refuses (each by its exact name) are left to that line,
        // which offers the remover: the check still fails there, and the
        // box gives one next step for them (C105; Tess, 17 Dec: the codex
        // entry back after off and on).
        let rest;
        let (text, root) = if input.connector_running {
            (text, root)
        } else {
            let kept = crate::lockdown::openclaw_kept_settings_problems(raw, agent, profile);
            if kept.settings.is_empty() {
                (text, root)
            } else {
                let v = without_settings(root, &kept.settings);
                rest = (serde_json::to_string(&v).unwrap_or_default(), v);
                (rest.0.as_str(), &rest.1)
            }
        };
        let part = |root: &Value| {
            let lookup = input.lookup.filter(|_| input.connector_running);
            settings_part(root, &workspace, agent, dir, lookup, &|r: &Value| {
                settings(&serde_json::to_string(r).unwrap_or_default(), r, profile).is_ok()
            })
        };
        SharedAgentTools::from_openclaw_config_with_lookup(
            text,
            agent,
            dir,
            era,
            profile,
            input.lookup,
        )
        .map_err(|e| e.to_string())
        .and_then(|t| t.check().map_err(|e| e.to_string()))
        .map_err(|e| (e, part(root)))
        .and_then(|()| on_disk(text, root, agent, dir, input.connector_running))
        .and_then(|()| {
            shared_config::check_routes(root, agent).map_err(|e| (e.to_string(), part(root)))
        })
    };
    // No line: the gateway's own line says it does not answer (#1817: no
    // tools.profile line, failed or passed).
    let Some(result) = judged(rule, judge) else {
        return;
    };
    match result {
        Ok(()) => out.push(Check::pass(
            "Lockdown",
            format!("agents.entries.{agent} passes"),
        )),
        Err((e, part)) => {
            let check = Check::fail(
                "Lockdown",
                e,
                "undo the change to the shared agent's entry in openclaw.json, or remove the entry and let the connector write it again",
            );
            // C104: the box names an auth cause when the config has one;
            // otherwise (C105) where the refusal is.
            out.push(match auth_code(root) {
                Some(code) => check.with_code(code, Vec::new()),
                None => check.with_code(
                    crate::daemon::doctor::OPENCLAW_SHARED_AGENT_REFUSED,
                    vec![("part", part.param().to_owned())],
                ),
            });
        }
    }
}

/// The on-disk check of the shared workspace
/// ([`crate::lockdown::check_openclaw_workspace_on_disk`]), with the part
/// of its refusal. With no connector running on the data folder (C105,
/// Randy's scope), memory dreaming's files in it
/// ([`crate::lockdown::OPENCLAW_DREAMING_ARTEFACTS`]) and the workspace
/// not being there are not refused, since the start creates it and removes
/// exactly those files before anything is written or verified
/// (`prepare_workspace`): only when nothing else is refused, no link is
/// seen anywhere on the path (each folder on it read, none unreadable),
/// and, for a missing workspace, none of B's workspaces overlaps where it
/// will be. Everything else stays refused.
fn on_disk(
    text: &str,
    root: &Value,
    agent: &str,
    dir: Option<&Path>,
    connector_running: bool,
) -> Result<(), (String, LockdownPart)> {
    use crate::lockdown::OnDiskProblem as P;
    let Err(e) = crate::lockdown::check_openclaw_workspace_on_disk(text, agent, dir) else {
        return Ok(());
    };
    let ours = root
        .pointer(&format!(
            "/agents/entries/{}/workspace",
            json_pointer_key(agent)
        ))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let kinds: Vec<P> = e
        .problems
        .iter()
        .map(|p| crate::lockdown::openclaw_on_disk_problem(p, ours))
        .collect();
    let first = |k: P| kinds.contains(&k);
    // The on-disk check stops before its link walk and its overlap test
    // when the workspace can't be read: both are done here then.
    let links = links_on(Path::new(ours));
    let overlap_missing = first(P::Unreadable)
        && !crate::lockdown::openclaw_missing_workspace_problems(root, agent, Path::new(ours), dir)
            .is_empty();
    let start_removes = |k: &P| matches!(k, P::DreamingFiles | P::Unreadable);
    if !connector_running
        && kinds.iter().all(start_removes)
        && links == Links::None
        && !overlap_missing
    {
        return Ok(());
    }
    let part = if first(P::Overlap) || overlap_missing {
        LockdownPart::Folder
    } else if first(P::Link) || (first(P::Unreadable) && links == Links::Seen) {
        LockdownPart::FolderLink
    } else if first(P::Spelling) {
        LockdownPart::FolderSpelling
    } else if first(P::DreamingFiles) {
        LockdownPart::DreamingFiles
    } else if first(P::Unreadable) {
        LockdownPart::FolderMissing
    } else {
        LockdownPart::Entry
    };
    Err((e.to_string(), part))
}

/// What [`links_on`] found on a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Links {
    /// Every folder on it that is there was read, and none is a link.
    None,
    /// One is a link (on Windows, a junction too).
    Seen,
    /// One could not be read, or the path is not absolute.
    Unknown,
}

/// Whether `p` or any folder above it is a link.
fn links_on(p: &Path) -> Links {
    if !p.has_root() {
        return Links::Unknown;
    }
    let mut out = Links::None;
    for a in p.ancestors().filter(|a| a.has_root()) {
        match std::fs::symlink_metadata(a) {
            Ok(m) if m.file_type().is_symlink() => return Links::Seen,
            Ok(_) => {}
            // Not there: nothing to follow.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => out = Links::Unknown,
        }
    }
    out
}

/// `root` without each dotted setting in `names` (a name whose path is not
/// all object keys there is left as it is).
fn without_settings(root: &Value, names: &[String]) -> Value {
    let mut v = root.clone();
    for name in names {
        let mut path: Vec<&str> = name.split('.').collect();
        let Some(last) = path.pop() else { continue };
        let mut at = Some(&mut v);
        for k in path {
            at = at.and_then(|x| x.get_mut(k));
        }
        if let Some(Value::Object(o)) = at {
            o.remove(last);
        }
    }
    v
}

/// `key` as one JSON pointer token (`~` and `/` escaped).
fn json_pointer_key(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// The shared agent's workspace as the start writes it
/// (`shared_config::ensure_workspace`: the connector's folder canonical
/// without `\\?\`, then `batonly-shared/<agent>` joined, which the start
/// refuses when either is a link). Not canonicalised past the connector's
/// folder, so a link there is still seen by the on-disk check.
fn shared_workspace(connector_dir: &Path, agent: &str) -> String {
    let root = crate::lockdown::canonical_plain(connector_dir)
        .unwrap_or_else(|_| connector_dir.to_path_buf());
    root.join(crate::lockdown::OPENCLAW_SHARED_WORKSPACE_DIR)
        .join(agent)
        .to_string_lossy()
        .into_owned()
}

/// Where a Lockdown-line refusal is (C105, #1851), the `part` param of
/// [`crate::daemon::doctor::OPENCLAW_SHARED_AGENT_REFUSED`]: the app says
/// each in words of its own, and each says only what is true of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LockdownPart {
    /// The shared agent's own entry or bindings: every start writes them.
    Entry,
    /// A workspace of one of B's own agents overlaps the shared one.
    Folder,
    /// A link (or junction) on the shared folder's path: the start
    /// refuses it too.
    FolderLink,
    /// The shared folder written in another spelling than its canonical
    /// one: every start writes it in the entry again.
    FolderSpelling,
    /// Memory dreaming's files in the shared folder: every start removes
    /// them (shown only while a connector runs).
    DreamingFiles,
    /// The shared folder is not there: every start creates it (shown only
    /// while a connector runs).
    FolderMissing,
    /// B's own agents do not deny the lookup tool (every start adds it to
    /// their deny lists).
    Lookup,
    /// One of the three switches every start writes (memory dreaming, the
    /// `deep-research` entry, the `session-memory` hook) is not off.
    Switch,
    /// Any other setting outside the shared agent: never written by the
    /// connector.
    Gateway,
}

impl LockdownPart {
    fn param(self) -> &'static str {
        match self {
            Self::Entry => "entry",
            Self::Folder => "folder",
            Self::FolderLink => "folder_link",
            Self::FolderSpelling => "folder_spelling",
            Self::DreamingFiles => "dreaming_files",
            Self::FolderMissing => "folder_missing",
            Self::Lookup => "lookup",
            Self::Switch => "switch",
            Self::Gateway => "gateway",
        }
    }
}

/// The part of a refusal of the settings checks (the lockdown's tools
/// check and the routes), on `root` as the line judges it, the first that
/// is true: a workspace of B's own overlapping the shared one, B's own
/// agents' lookup deny lists (`lookup`: the agent's lookups on and a
/// connector running; with none running the deny lists are judged as the
/// start leaves them, so what is left of the lookup check, such as an
/// `agents.ownership` that is not `"explicit"`, is a setting outside the
/// shared agent), then `passes` (the same checks) on `root`
/// with the shared agent's entry and bindings as the start writes them
/// (`entry`), and also the three switches (`switch`); else a setting the
/// connector never writes (`gateway`). Each is named only when that thing
/// is refused itself, so the words are true whichever comes first.
fn settings_part(
    root: &Value,
    workspace: &str,
    agent: &str,
    dir: Option<&Path>,
    lookup: Option<&crate::lookup::give::Launch>,
    passes: &dyn Fn(&Value) -> bool,
) -> LockdownPart {
    if crate::lockdown::openclaw_workspace_overlaps(root, agent, dir) {
        return LockdownPart::Folder;
    }
    // Only with the agent's lookups on: without, an `mcp` is the owner's
    // own (or left from them), which no start fixes.
    if lookup.is_some()
        && !crate::lockdown::openclaw_lookup_deny_problems(root, agent, lookup).is_empty()
    {
        return LockdownPart::Lookup;
    }
    let entry = shared_config::with_shared_entry_and_bindings(root, agent, workspace);
    if passes(&entry) {
        return LockdownPart::Entry;
    }
    if passes(&crate::lockdown::openclaw_with_start_switches(&entry)) {
        return LockdownPart::Switch;
    }
    LockdownPart::Gateway
}

/// C104 (#1847): the code of the auth cause `root` has, if any.
fn auth_code(root: &Value) -> Option<&'static str> {
    use crate::daemon::doctor::{OPENCLAW_AUTH_PROFILES, OPENCLAW_GATEWAY_AUTH_MODE};
    use crate::lockdown::OpenClawAuthCause;
    crate::lockdown::openclaw_auth_cause(root).map(|c| match c {
        OpenClawAuthCause::GatewayMode => OPENCLAW_GATEWAY_AUTH_MODE,
        OpenClawAuthCause::Profiles => OPENCLAW_AUTH_PROFILES,
    })
}

/// The gateway-wide settings the connector refuses and its write would
/// leave as they are (#1495), as it judges them before it writes: the same
/// rule, so what passes here the connector accepts, and the other way round.
async fn kept_settings(
    out: &mut Vec<Check>,
    root: &Value,
    agent: &str,
    control: &dyn OpenClawControl,
    rule: ProfileRule,
) {
    use super::onboard_defaults::Offer;
    let (profile, pending) = match rule {
        ProfileRule::Known(p) => (p, false),
        // Only what is refused whatever the versions turn out to be is
        // named: `tools.profile: "full"`, which a reviewed release accepts,
        // is not named while the versions are not known (and no removal of
        // it is offered). The connector still refuses it until they are.
        ProfileRule::Pending => (GlobalToolsProfile::Accepted, true),
    };
    let kept = crate::lockdown::openclaw_kept_settings_problems(root, agent, profile);
    if pending
        && kept.is_empty()
        && !crate::lockdown::openclaw_kept_settings_problems(
            root,
            agent,
            GlobalToolsProfile::Refused,
        )
        .is_empty()
    {
        // No line (#1817), as for the lockdown.
        return;
    }
    if kept.is_empty() {
        out.push(Check::pass(
            KEPT_SETTINGS,
            "no gateway-wide setting of yours stops sharing",
        ));
        return;
    }
    let plugins: Vec<String> = kept
        .plugins()
        .into_iter()
        .map(crate::daemon::doctor::plain_id)
        .collect();
    let others = kept
        .settings
        .iter()
        .filter(|s| !s.starts_with("plugins.entries."))
        .count();
    // #1516: what the app may offer (asks the gateway whether Codex is
    // installed only when its entry is refused).
    let offer = super::onboard_defaults::offer(control, root, agent, profile).await;
    let removable = match &offer {
        Offer::Remove(l) => l.join(","),
        _ => String::new(),
    };
    // C72: what the terminal step may remove is named with it, in place of
    // `openclaw config unset`, so that Batonly's backup and record are kept.
    // The detail then says only what is refused, so `openclaw config unset`
    // is not named next to it.
    let (detail, fix) = match &offer {
        Offer::Remove(_) => (
            super::kept_settings_found(&kept),
            super::onboard_defaults::terminal_words::doctor_fix(),
        ),
        // OpenClaw did not answer whether Codex is installed: what is refused,
        // and that OpenClaw isn't answering (item 937), not `config unset`.
        Offer::Unchecked => (
            super::kept_settings_found(&kept),
            super::onboard_defaults::terminal_words::DOCTOR_NOT_ANSWERING.to_owned(),
        ),
        _ => (super::kept_settings_refusal(&kept), "remove each setting named with `openclaw config unset <name>` (the entry of a plugin OpenClaw turns on by itself, such as anthropic, holds nothing it needs; a plugin installed apart, such as codex, must also be uninstalled: `openclaw plugins uninstall <id>`), or share an agent from its own OpenClaw gateway; then check again".to_owned()),
    };
    // C104: when only the auth settings are refused, the line carries that
    // cause's code (the same as the `Lockdown` line's, so the box says it
    // once), no params; the doctor's own words stay as they are.
    let auth_only = !kept.settings.is_empty()
        && kept
            .settings
            .iter()
            .all(|s| crate::lockdown::is_openclaw_auth_setting(s));
    if let Some(code) = auth_code(root).filter(|_| auth_only) {
        out.push(Check::fail(KEPT_SETTINGS, detail, fix).with_code(code, Vec::new()));
        return;
    }
    out.push(Check::fail(KEPT_SETTINGS, detail, fix).with_code(
        crate::daemon::doctor::OPENCLAW_SETTINGS_REFUSED,
        vec![
            ("plugins", plugins.join(",")),
            ("others", others.to_string()),
            ("removable", removable),
            (
                "codex_installed",
                (offer == Offer::CodexInstalled).to_string(),
            ),
        ],
    ));
}

/// C105 (#1851; Tess, Mac: the owner pressed "Remove them", then sharing
/// off and on put them back, C61): with no connector running on the data
/// folder, the settings the gateway settings line would refuse are not
/// blocking when the next start removes exactly those by itself before its
/// own check ([`super::onboard_defaults::removed_by_itself`], the start's
/// own rule: the owner's remembered yes, by value). Only in a connector's
/// own folder, as the start acts only there. `None`: judge as before.
async fn removed_at_start(
    input: &DoctorInput<'_>,
    root: &Value,
    control: &dyn OpenClawControl,
    versions: [Option<&str>; 2],
) -> Option<Vec<String>> {
    if input.connector_running {
        return None;
    }
    let record = super::onboard_defaults::start_record(input.records_dir)?;
    let profile = GlobalToolsProfile::of(&versions);
    let kept = crate::lockdown::openclaw_kept_settings_problems(root, input.agent_id, profile);
    if kept.is_empty() {
        return None;
    }
    let names = super::onboard_defaults::removed_by_itself(
        control,
        root,
        input.agent_id,
        &record,
        versions,
    )
    .await?;
    let mut want = kept.settings.clone();
    let mut got = names.clone();
    want.sort();
    got.sort();
    (got == want).then_some(names)
}

/// The name of [`kept_settings`]'s line.
const KEPT_SETTINGS: &str = "OpenClaw gateway settings";

fn http_failure(e: &super::http::HttpFailure) -> String {
    use super::http::HttpFailure as F;
    match e {
        F::ConnectFailed(w) => format!("could not connect: {w}"),
        F::Unreachable(w) => w.clone(),
        F::ClosedWhileSending => "closed the connection".to_owned(),
        F::Timeout => format!("no reply within {} s", HTTP_WAIT.as_secs()),
        F::TooLarge => "reply too large".to_owned(),
    }
}

#[cfg(test)]
#[path = "doctor_c104_tests.rs"]
mod c104_tests;

#[cfg(test)]
#[path = "doctor_fault4a_tests.rs"]
mod fault4a_tests;

#[cfg(test)]
#[path = "doctor_c104_auth_tests.rs"]
mod c104_auth_tests;

#[cfg(test)]
#[path = "doctor_c105_tests.rs"]
mod c105_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::doctor::Status;

    /// A standing hook refusal is reported with what is left to do; a
    /// refusal that outlived a connector restart at the same pid adds how
    /// to lift it by hand.
    #[test]
    fn a_standing_hook_refusal_is_reported_plainly() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(crate::runtime::openclaw::HOOK_REFUSAL_FILE);
        let run = |record: Option<&str>, pid: Option<u64>| {
            match record {
                Some(r) => std::fs::write(&path, r).unwrap(),
                None => drop(std::fs::remove_file(&path)),
            }
            let mut out = Vec::new();
            hook_refusal(&mut out, dir.path(), pid);
            out
        };
        assert_eq!(run(None, Some(7)).len(), 0);
        // Packs not seen gone yet.
        let packs = run(Some(r#"{"pid":7}"#), Some(8));
        assert_eq!(packs[0].status, Status::Fail);
        assert!(!packs[0].detail.contains("openclaw_restart_once_more"));
        assert!(packs[0].fix.contains("remove or move"), "{}", packs[0].fix);
        // Seen gone, the gateway not restarted (or its pid unknown).
        for pid in [Some(7), None] {
            let once = run(Some(r#"{"pid":7,"clean_seen":true}"#), pid);
            assert_eq!(once[0].status, Status::Fail);
            assert!(
                once[0].detail.starts_with("openclaw_restart_once_more: "),
                "{}",
                once[0].detail
            );
            assert!(!once[0].fix.contains("delete"), "{}", once[0].fix);
        }
        // Restarted since: nothing left to do.
        let done = run(Some(r#"{"pid":7,"clean_seen":true}"#), Some(8));
        assert_eq!(done[0].status, Status::Pass);
        // It stood across a connector restart at the same pid: the remedy
        // by hand, naming the record.
        let stuck = run(
            Some(r#"{"pid":1,"clean_seen":true,"outlived_restart":true}"#),
            Some(1),
        );
        assert_eq!(stuck[0].status, Status::Fail);
        assert!(stuck[0].detail.starts_with("openclaw_restart_once_more: "));
        assert!(
            stuck[0].fix.contains("delete") && stuck[0].fix.contains("openclaw-hook-refusal.json"),
            "{}",
            stuck[0].fix
        );
        // An unreadable record stands.
        assert_eq!(run(Some("{"), Some(8))[0].status, Status::Fail);
    }

    fn reviewed_run(allow: bool, versions: &[Option<&str>]) -> Vec<Check> {
        let mut out = Vec::new();
        reviewed(&mut out, allow, versions);
        out
    }

    fn refused_release_versions_fail_with_or_without_opt_in() {
        // From 2026.11.13 the opt-in does not serve it (#927): a failure
        // with its own text, with or without the opt-in, ahead of an
        // unreadable gateway version.
        for allow in [false, true] {
            for v in ["2026.11.13", "2026.12.0", "2027.1.0", "2026.11.13-beta.1"] {
                let out = reviewed_run(allow, &[Some("2026.11.3"), Some(v)]);
                assert_eq!(out.len(), 1);
                assert_eq!(out[0].status, Status::Fail, "{v} {allow}");
                assert!(
                    out[0].detail.starts_with(&format!(
                        "openclaw_version_refused (version={v}, first_refused=2026.11.13)"
                    )),
                    "{}",
                    out[0].detail
                );
                assert!(
                    out[0].detail.contains("Can't share OpenClaw")
                        && out[0]
                            .detail
                            .contains("Batonly works with OpenClaw 2026.11.3"),
                    "{}",
                    out[0].detail
                );
            }
        }
    }

    fn unreadable_release_versions_fail_with_or_without_opt_in() {
        // No three ASCII-numeric parts: refused as unreadable, opt-in or not.
        for allow in [false, true] {
            for v in [
                "2026.11",
                "2026",
                "2026.11.x",
                "garbage",
                "2026.11.\u{ff13}",
            ] {
                let out = reviewed_run(allow, &[Some("2026.11.3"), Some(v)]);
                assert_eq!(out[0].status, Status::Fail, "{v} {allow}");
                assert!(
                    out[0]
                        .detail
                        .starts_with("openclaw_version_unknown (version=unknown)"),
                    "{}",
                    out[0].detail
                );
                assert!(
                    out[0]
                        .detail
                        .contains("Can't tell which version of OpenClaw this is")
                );
            }
        }
    }

    fn too_old_release_below_the_minimum_fails_with_or_without_opt_in() {
        // Below the adapter minimum the opt-in does not serve it: a failure
        // that says to install the working version, never a served warning.
        for allow in [false, true] {
            let old = reviewed_run(allow, &[Some("2026.3.13"), None]);
            assert_eq!(old[0].status, Status::Fail, "{allow}");
            assert!(
                old[0].detail.contains("is too old to share")
                    && old[0]
                        .detail
                        .contains("Install OpenClaw 2026.11.3 to share it.")
                    && !old[0].detail.contains("UNREVIEWED, served only"),
                "{}",
                old[0].detail
            );
        }
    }

    fn runtime_release_codes_and_warn_words_are_kept() {
        let ok = reviewed_run(false, &[Some("2026.11.3"), Some("2026.11.3")]);
        let fail = reviewed_run(false, &[Some("2026.11.3"), Some("2026.11.5")]);
        let warn = reviewed_run(true, &[Some("2026.11.5"), None]);
        // The `runtime_release` code for each status (`--json`).
        let code = |c: &Check| {
            let code = c.code.as_ref().expect("a code");
            assert_eq!(code.code, crate::daemon::doctor::RUNTIME_RELEASE);
            code.params.clone()
        };
        let params = |v: &str, status: &str| {
            vec![
                ("runtime", "openclaw".to_owned()),
                ("version", v.to_owned()),
                ("status", status.to_owned()),
            ]
        };
        assert_eq!(code(&ok[0]), params("2026.11.3", "reviewed"));
        assert_eq!(code(&warn[0]), params("2026.11.5", "unreviewed_allowed"));
        assert_eq!(code(&fail[0]), params("2026.11.5", "unreviewed_refused"));
        // An unreadable version is refused with or without the opt-in: it
        // is the reason given, before an unreviewed CLI, and its version is
        // "unknown".
        for allow in [false, true] {
            let odd = reviewed_run(allow, &[Some("2026.11.5"), Some("weird \u{1b}[2J")]);
            assert_eq!(odd[0].status, Status::Fail);
            assert_eq!(code(&odd[0]), params("unknown", "unreviewed_refused"));
            assert!(
                odd[0]
                    .detail
                    .contains("Can't tell which version of OpenClaw this is"),
                "{}",
                odd[0].detail
            );
            assert!(!odd[0].detail.contains("2026.11.5"), "{}", odd[0].detail);
        }
        assert!(warn[0].detail.contains("UNREVIEWED"), "{}", warn[0].detail);
        assert!(
            warn[0]
                .detail
                .contains("allow_unreviewed_runtime_version = true")
        );
    }

    #[test]
    fn an_unreviewed_release_fails_or_warns_with_the_opt_in() {
        let ok = reviewed_run(false, &[Some("2026.11.3"), Some("2026.11.3")]);
        assert_eq!(ok.len(), 1);
        assert_eq!(ok[0].status, Status::Pass);
        assert_eq!(reviewed_run(false, &[None, None]).len(), 0);
        let fail = reviewed_run(false, &[Some("2026.11.3"), Some("2026.11.5")]);
        assert_eq!(fail[0].status, Status::Fail);
        assert!(
            fail[0]
                .detail
                .starts_with("openclaw_version_unreviewed (version=2026.11.5")
        );
        let warn = reviewed_run(true, &[Some("2026.11.5"), None]);
        assert_eq!(warn[0].status, Status::Warn);
        refused_release_versions_fail_with_or_without_opt_in();
        unreadable_release_versions_fail_with_or_without_opt_in();
        // 2026.11.12 stays a warning with the opt-in.
        assert_eq!(
            reviewed_run(true, &[Some("2026.11.12"), None])[0].status,
            Status::Warn
        );
        too_old_release_below_the_minimum_fails_with_or_without_opt_in();
        runtime_release_codes_and_warn_words_are_kept();
    }

    /// A control whose `plugins.list` says Codex is not installed; nothing
    /// else is asked.
    struct NoCodex;

    #[async_trait::async_trait]
    impl OpenClawControl for NoCodex {
        async fn patch_config(
            &self,
            _: &Value,
            _: &[String],
        ) -> Result<(), crate::runtime::AdapterError> {
            panic!("the doctor writes nothing")
        }
        async fn chat_history(
            &self,
            _: &str,
            _: u32,
        ) -> Result<Option<Value>, crate::runtime::AdapterError> {
            unreachable!()
        }
        async fn tools_catalog(&self, _: &str) -> Result<Value, crate::runtime::AdapterError> {
            unreachable!()
        }
        async fn tools_effective(&self, _: &str) -> Result<Value, crate::runtime::AdapterError> {
            unreachable!()
        }
        async fn live_config(&self) -> Result<Value, crate::runtime::AdapterError> {
            unreachable!()
        }
        async fn version(&self) -> Result<String, crate::runtime::AdapterError> {
            unreachable!()
        }
        async fn plugins_list(&self) -> Result<Value, crate::runtime::AdapterError> {
            Ok(serde_json::json!({"plugins": [
                {"id": "anthropic", "origin": "bundled", "enabled": true},
            ]}))
        }
    }

    /// Tess, 16 Dec (Linux list L3): after a fresh non-interactive
    /// `openclaw onboard` (2026.11.3) on a reviewed release, the line
    /// refused the Codex entry and `skills.install` and said `openclaw
    /// config unset`. What it refuses is what the terminal step removes, so
    /// it names that step, and only that, as the way forward.
    #[test]
    fn a_non_interactive_onboard_names_the_removal_step() {
        let root: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/openclaw-onboard-noninteractive.json"
        ))
        .unwrap();
        let mut out = Vec::new();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(kept_settings(
                &mut out,
                &root,
                "shared",
                &NoCodex,
                ProfileRule::Known(GlobalToolsProfile::Accepted),
            ));
        let line = &out[0];
        assert_eq!(line.status, Status::Fail);
        assert_eq!(line.name, KEPT_SETTINGS);
        assert_eq!(
            line.fix,
            super::super::onboard_defaults::terminal_words::doctor_fix()
        );
        assert!(!line.detail.contains("config unset"), "{}", line.detail);
        assert!(
            line.detail
                .starts_with("plugins.entries.codex, skills.install are settings of yours"),
            "{}",
            line.detail
        );
        let code = line.code.as_ref().unwrap();
        assert!(
            code.params.contains(&(
                "removable",
                "plugins.entries.codex,skills.install".to_owned()
            )),
            "{:?}",
            code.params
        );
        // Something else refused as well: nothing is removable, and the
        // line says how to remove each by hand, as before.
        let mut more = root;
        more["tools"]["allow"] = serde_json::json!(["exec"]);
        let mut out = Vec::new();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(kept_settings(
                &mut out,
                &more,
                "shared",
                &NoCodex,
                ProfileRule::Known(GlobalToolsProfile::Accepted),
            ));
        assert!(
            out[0].fix.contains("openclaw config unset"),
            "{}",
            out[0].fix
        );
        assert!(
            out[0].detail.contains("openclaw config unset"),
            "{}",
            out[0].detail
        );
    }
    /// #1817: the doctor's rule for B's global `tools.profile` is pending
    /// only while a version is missing and every known one is reviewed; a
    /// known unreviewed version, or both reviewed, judge as before.
    #[test]
    fn the_profile_rule_is_pending_only_while_a_version_is_unknown() {
        let reviewed = "2026.11.3";
        let unreviewed = "2026.12.1";
        assert!(super::super::unreviewed_version(reviewed).is_none());
        assert!(super::super::unreviewed_version(unreviewed).is_some());
        // The gateway stopped: its version unknown.
        assert_eq!(
            ProfileRule::of(&[Some(reviewed), None]),
            ProfileRule::Pending
        );
        assert_eq!(ProfileRule::of(&[None, None]), ProfileRule::Pending);
        // A known refused version is named whatever the other is.
        assert_eq!(
            ProfileRule::of(&[Some(unreviewed), None]),
            ProfileRule::Known(GlobalToolsProfile::Refused)
        );
        assert_eq!(
            ProfileRule::of(&[Some(reviewed), Some(unreviewed)]),
            ProfileRule::Known(GlobalToolsProfile::Refused)
        );
        assert_eq!(
            ProfileRule::of(&[Some(reviewed), Some(reviewed)]),
            ProfileRule::Known(GlobalToolsProfile::Accepted)
        );
    }

    fn kept_lines(root: &Value, rule: ProfileRule) -> Vec<Check> {
        let mut out = Vec::new();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(kept_settings(&mut out, root, "shared", &NoCodex, rule));
        out
    }

    /// #1817 (Tess): with the gateway stopped, onboard's `tools.profile:
    /// "full"` gives no gateway-settings line, failed or passed; answering
    /// on a refused version it is named as before; on an accepted one the
    /// line passes. What is refused whatever the versions are is named in
    /// every state.
    #[test]
    fn the_settings_line_names_tools_profile_only_when_the_versions_are_known() {
        let full = serde_json::json!({"tools": {"profile": "full"}});
        // The gateway stopped: no line.
        let stopped = kept_lines(&full, ProfileRule::Pending);
        assert_eq!(stopped.len(), 0, "{stopped:?}");
        // Answering, refused: named.
        let refused = kept_lines(&full, ProfileRule::Known(GlobalToolsProfile::Refused));
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0].status, Status::Fail);
        assert!(
            refused[0].detail.contains("tools.profile"),
            "{}",
            refused[0].detail
        );
        // Answering, accepted: no failure.
        let accepted = kept_lines(&full, ProfileRule::Known(GlobalToolsProfile::Accepted));
        assert_eq!(accepted.len(), 1);
        assert_eq!(accepted[0].status, Status::Pass);
        // Another value is refused on every version: named while pending too.
        let other = serde_json::json!({"tools": {"profile": "minimal"}});
        let pending = kept_lines(&other, ProfileRule::Pending);
        assert_eq!(pending[0].status, Status::Fail);
        assert!(
            pending[0].detail.contains("tools.profile"),
            "{}",
            pending[0].detail
        );
        // Something else refused beside "full": that is named, tools.profile
        // is not.
        let both = serde_json::json!({"tools": {"profile": "full", "allow": ["exec"]}});
        let pending = kept_lines(&both, ProfileRule::Pending);
        assert_eq!(pending[0].status, Status::Fail);
        assert!(
            !pending[0].detail.contains("tools.profile"),
            "{}",
            pending[0].detail
        );
        assert!(
            pending[0].detail.contains("tools.allow"),
            "{}",
            pending[0].detail
        );
    }

    /// #1817: the Lockdown line under each rule. Pending: no line only when
    /// the refusal is one an accepted `tools.profile` would lift; any other
    /// refusal is said; a pass is a pass.
    #[test]
    fn the_lockdown_line_is_left_out_only_for_a_refusal_the_versions_decide() {
        let profile_only = |p: GlobalToolsProfile| match p {
            GlobalToolsProfile::Refused => Err("tools.profile".to_owned()),
            GlobalToolsProfile::Accepted => Ok(()),
        };
        let always = |_: GlobalToolsProfile| Err::<(), _>("tools.allow".to_owned());
        let passes = |_: GlobalToolsProfile| Ok::<(), String>(());
        // The gateway stopped.
        assert_eq!(judged(ProfileRule::Pending, profile_only), None);
        assert_eq!(
            judged(ProfileRule::Pending, always),
            Some(Err("tools.allow".to_owned()))
        );
        assert_eq!(judged(ProfileRule::Pending, passes), Some(Ok(())));
        // Answering on a refused version: named.
        assert_eq!(
            judged(
                ProfileRule::Known(GlobalToolsProfile::Refused),
                profile_only
            ),
            Some(Err("tools.profile".to_owned()))
        );
        // Answering on an accepted one: passes.
        assert_eq!(
            judged(
                ProfileRule::Known(GlobalToolsProfile::Accepted),
                profile_only
            ),
            Some(Ok(()))
        );
    }

    /// A control whose gateway does not answer `plugins.list` (as Tess's
    /// `openclaw gateway call` failing with `INVALID_REQUEST`).
    pub(super) struct NoAnswer;

    #[async_trait::async_trait]
    impl OpenClawControl for NoAnswer {
        async fn patch_config(
            &self,
            _: &Value,
            _: &[String],
        ) -> Result<(), crate::runtime::AdapterError> {
            panic!("the doctor writes nothing")
        }
        async fn chat_history(
            &self,
            _: &str,
            _: u32,
        ) -> Result<Option<Value>, crate::runtime::AdapterError> {
            unreachable!()
        }
        async fn tools_catalog(&self, _: &str) -> Result<Value, crate::runtime::AdapterError> {
            unreachable!()
        }
        async fn tools_effective(&self, _: &str) -> Result<Value, crate::runtime::AdapterError> {
            unreachable!()
        }
        async fn live_config(&self) -> Result<Value, crate::runtime::AdapterError> {
            unreachable!()
        }
        async fn version(&self) -> Result<String, crate::runtime::AdapterError> {
            unreachable!()
        }
        async fn plugins_list(&self) -> Result<Value, crate::runtime::AdapterError> {
            Err(super::super::unreachable("INVALID_REQUEST"))
        }
    }

    pub(super) fn kept_line(root: &Value, control: &dyn OpenClawControl) -> Check {
        let mut out = Vec::new();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(kept_settings(
                &mut out,
                root,
                "shared",
                control,
                ProfileRule::Known(GlobalToolsProfile::Refused),
            ));
        out.remove(0)
    }

    /// Item 937, Tess's real OpenRouter onboard (build of merge-train/158):
    /// with the gateway's version unknown the global profile is refused, so
    /// the Codex entry, `skills.install` and `tools.profile` are named. When
    /// OpenClaw answers, all three are removable in one press and the fix
    /// names the removal step. When it does not, the fix is Dee's "OpenClaw
    /// isn't answering" line, never `openclaw config unset`, and nothing is
    /// removable.
    #[test]
    fn an_openrouter_onboard_tells_an_unanswered_check_apart() {
        use super::super::onboard_defaults::terminal_words::{DOCTOR_NOT_ANSWERING, doctor_fix};
        let root: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/openclaw-onboard-openrouter.json"
        ))
        .unwrap();
        let removable = |c: &Check| {
            c.code
                .as_ref()
                .unwrap()
                .params
                .iter()
                .find(|(k, _)| *k == "removable")
                .map(|(_, v)| v.clone())
                .unwrap()
        };
        let answered = kept_line(&root, &NoCodex);
        assert_eq!(answered.status, Status::Fail);
        assert_eq!(answered.fix, doctor_fix());
        assert_eq!(
            removable(&answered),
            "plugins.entries.codex,skills.install,tools.profile"
        );
        let silent = kept_line(&root, &NoAnswer);
        assert_eq!(silent.status, Status::Fail);
        assert_eq!(silent.fix, DOCTOR_NOT_ANSWERING);
        assert!(!silent.detail.contains("config unset"), "{}", silent.detail);
        assert!(
            silent.detail.starts_with(
                "plugins.entries.codex, skills.install, tools.profile are settings of yours"
            ),
            "{}",
            silent.detail
        );
        assert_eq!(removable(&silent), "");
    }
}
