//! The OpenClaw adapter (#72): [`RuntimeAdapter`] over OpenClaw's A2A v1.0
//! channel on loopback, from spike #1 (OpenClaw 2026.11.3).
//!
//! - **Submit** is `SendMessage` with `returnImmediately`, one bearer token
//!   per Batonly peer, and a connector-minted `contextId`; **status** is
//!   `GetTask`, polled with backoff inside a per-peer budget below
//!   OpenClaw's 30 requests a minute (polls count). No streaming, push,
//!   A2A cancel or task continuation exist.
//! - **Cancel** (and revocation, caps, the wall clock): `CancelTask` is
//!   `-32004` and the run goes on, so [`OpenClawAdapter::cancel`] stops the
//!   session's run from the operator side, `openclaw gateway call
//!   sessions.abort` (the gateway's own Stop: it aborts the embedded agent
//!   run, its model call and its tools), and reports the turn stopped only
//!   once the transcript shows the session without an active run
//!   ([`OpenClawAdapter::stop_turn`]).
//! - **Limits:** peer text is cut at 64 KiB without an error, so the
//!   adapter announces a lower inline limit and refuses larger messages
//!   (`RequestTooLarge`); a request over 1 MiB gets a plain-text HTTP 413;
//!   a finished task whose reply is over 1 MiB answers every `GetTask` with
//!   `-32000`, reported as `FAILED` / `runtime_response_too_large`; the rate
//!   limit is `-32000` with HTTP 200.
//! - **Restart:** OpenClaw forgets every task, even finished ones, on a
//!   restart and when the A2A channel restarts after a peer change, while
//!   its session recovery re-runs an interrupted turn in the same session.
//!   [`OpenClawAdapter::follow_session`] finds the turn in the session's
//!   transcript (`chat.history`) by the `messageId` the adapter journaled
//!   before sending, and follows it there, so the core reattaches instead of
//!   resubmitting a turn OpenClaw is already re-running.
//! - **Lockdown:** [`OpenClawAdapter::start`] writes the shared agent's
//!   config to the Phase 1 template ([`shared_config`]) through `openclaw
//!   config patch`, then verifies what OpenClaw runs with
//!   [`crate::lockdown::SharedAgentTools::check`] and
//!   [`crate::lockdown::check_openclaw_workspace_on_disk`]. Every
//!   [`OpenClawAdapter::readiness`] repeats the check on the file. The
//!   template turns OpenClaw's memory dreaming off for the gateway, the
//!   live check requires it off, and `start` first removes what dreaming
//!   left in the shared workspace (#428, [`shared_config::purge_dreaming`]).
//! - **Mode 3** ([`slots`]): with [`OpenClawConfig::mode3_slots`], the
//!   template also holds a fixed pool of slot agents, each in exactly one of
//!   two shapes, and the adapter assigns, frees and quarantines them.

mod control;
pub mod copy_router;
pub mod copy_turns;
pub mod doctor;
mod erase_friend;
mod http;
pub mod instances;
mod journal;
mod limiter;
mod live_sessions;
pub mod onboard_defaults;
#[cfg(unix)]
pub mod program;
pub mod put_back;
mod retry;
mod rpc;
mod session;
pub mod shared_config;
pub mod slot_turns;
pub mod slots;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use batonly_core::a2a::{Artifact, Part};
use batonly_core::types::{DeviceId, Timestamp};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::lockdown::{GlobalToolsProfile, HeartbeatEra};

pub use control::{CliControl, GatewayStatus, OpenClawControl, is_unreachable, unreachable};
pub use shared_config::TemplateError;

use self::http::{HttpClient, HttpReply};
use self::journal::Journal;
use self::limiter::{PeerLimiter, PollBackoff};
use self::rpc::{Outcome, RpcError};
use self::session::Turn;
use super::files;
use super::{
    AdapterCapabilities, AdapterError, CancelOutcome, CancelSupport, Readiness, RuntimeAdapter,
    RuntimeFailure, RuntimeHandle, RuntimeInfo, RuntimeProtocol, RuntimeState, RuntimeSubmission,
    RuntimeUpdate, SessionRecovery,
};
use crate::ids::new_id;
use crate::lockdown::openclaw_agent_id;
use ::http::StatusCode;

/// OpenClaw cuts peer text at this many bytes without telling anyone
/// (spike #1, finding 8).
pub const OPENCLAW_TEXT_CAP: usize = 64 * 1024;
/// What the adapter accepts inline: the cap less room for the separators
/// OpenClaw adds between parts and for file headers.
pub const MAX_INLINE_TEXT_BYTES: usize = OPENCLAW_TEXT_CAP - 1024;
/// OpenClaw's request and reply limit.
pub const OPENCLAW_BODY_CAP: usize = 1024 * 1024;
/// One message's budget for A's text and files: OpenClaw's text cap (the
/// JSON body cap never binds before it: text escapes at most sixfold).
const FILE_TURN_BUDGET: files::Budget = files::Budget {
    text: MAX_INLINE_TEXT_BYTES,
    json: OPENCLAW_BODY_CAP - 64 * 1024,
};
/// Marks a file turn's `messageId` (`<A's message ID>-files-<k>`); the
/// connector's message IDs are UUIDs, which never contain it.
const FILE_TURN_ID: &str = "-files-";
/// How long one file turn may take before the task fails.
const FILE_TURN_TIMEOUT: Duration = Duration::from_secs(600);

/// Sessions kept as confirmed ([`OpenClawAdapter::first_read_gate`]); past
/// this the set starts again (one more read per session).
const CONFIRMED_SESSIONS_MAX: usize = 256;

/// What the first-read gate knows ([`OpenClawAdapter::first_read_gate`]).
#[derive(Debug, Default)]
struct FirstReadState {
    /// Sessions whose effective tools one read confirmed as nothing beyond
    /// the allowlist. Cleared by a refusal.
    confirmed: std::collections::BTreeSet<String>,
    /// Sessions still waiting for that read: when the wait began and when
    /// the read was last tried (`None` before the first try).
    unconfirmed: BTreeMap<String, (tokio::time::Instant, Option<tokio::time::Instant>)>,
}

/// What [`OpenClawAdapter::first_read_gate`] decided for a session.
enum FirstRead {
    Confirmed,
    Hold,
    Refused(String),
}

/// Whose turn a send, a file turn or a read belongs to: the shared agent's
/// (gated by the first read of its session, OC-06), or one copy's (gated by
/// `check_session` before every result, [`copy_turns::CopyTurns`]).
enum Lane<'a> {
    Shared,
    Copy(&'a copy_turns::CopyTurns),
}

/// The shared-agent ID Mode 3 reserves: its templates live in
/// `batonly-shared/mode3/`, where a shared agent `mode3`'s workspace would be.
pub const RESERVED_MODE3_ID: &str = "mode3";

/// The first OpenClaw with the A2A channel (spike #1, finding 1).
pub const MIN_VERSION: (u32, u32, u32) = (2026, 8, 1);

/// The OpenClaw releases whose defaults were reviewed against the lockdown
/// (docs/dev/openclaw-defaults.md): from this one to
/// [`MAX_REVIEWED_VERSION`]. Only 2026.11.3 was reviewed; older releases
/// from [`MIN_VERSION`] still work with the adapter but are served only
/// with B's opt-in ([`crate::runtime::UNREVIEWED_VERSION_OPT_IN`]).
pub const MIN_REVIEWED_VERSION: (u32, u32, u32) = (2026, 11, 3);

/// The newest reviewed OpenClaw release: the contract suite's pin,
/// `OPENCLAW_PINNED` in `scripts/contract/versions.env` (a test keeps the
/// two equal). A release outside `[MIN_REVIEWED_VERSION,
/// MAX_REVIEWED_VERSION]`, or a pre-release, is refused
/// ([`OPENCLAW_VERSION_UNREVIEWED`]) unless B opts in.
pub const MAX_REVIEWED_VERSION: (u32, u32, u32) = (2026, 11, 3);

/// The refusal code for an OpenClaw outside the reviewed range.
pub const OPENCLAW_VERSION_UNREVIEWED: &str = "openclaw_version_unreviewed";

/// The first OpenClaw release that is refused outright (#927): 2026.11.13
/// queues a hidden follow-up turn after every tool-using run, and its reply
/// replaces the real answer (5 of 5 live runs; no config switch; upstream
/// has since fixed it on main, but no stable release has the fix). This and
/// every later release is refused even with B's opt-in
/// ([`crate::runtime::UNREVIEWED_VERSION_OPT_IN`]), until a release review
/// passes and this bound is raised or removed. Releases between
/// [`MAX_REVIEWED_VERSION`] and this one stay served with the opt-in.
pub const FIRST_REFUSED_VERSION: (u32, u32, u32) = (2026, 11, 13);

/// The refusal code for an OpenClaw at or after [`FIRST_REFUSED_VERSION`]:
/// local text only (connector start, readiness, `doctor`), never sent on
/// the wire. The opt-in does not override it.
pub const OPENCLAW_VERSION_REFUSED: &str = "openclaw_version_refused";

/// The refusal code for an OpenClaw version that can't be read (no opt-in
/// serves it).
pub const OPENCLAW_VERSION_UNKNOWN: &str = "openclaw_version_unknown";

fn dotted((y, m, p): (u32, u32, u32)) -> String {
    format!("{y}.{m}.{p}")
}

/// Why OpenClaw `version` is not a reviewed release, `None` when it is
/// one: a release from [`MIN_REVIEWED_VERSION`] to
/// [`MAX_REVIEWED_VERSION`]. A pre-release or a version with any suffix is
/// not a reviewed release, whatever its number. The text starts with
/// [`OPENCLAW_VERSION_UNREVIEWED`] and its parameters.
#[must_use]
pub fn unreviewed_version(version: &str) -> Option<String> {
    if release_version(version)
        .is_some_and(|v| (MIN_REVIEWED_VERSION..=MAX_REVIEWED_VERSION).contains(&v))
    {
        return None;
    }
    let (min, max) = (dotted(MIN_REVIEWED_VERSION), dotted(MAX_REVIEWED_VERSION));
    let v = version.trim();
    Some(format!(
        "{OPENCLAW_VERSION_UNREVIEWED} (version={v}, min={min}, max={max}): OpenClaw {v} is not a release Batonly has reviewed ({min} to {max}); what it does by default outside its tools has not been checked against the lockdown"
    ))
}

/// The first three runs of digits in `version`, whatever surrounds them
/// (`v2026.12.0`, `2026.11.13-beta.1`, `2026.11.13+local`); a run too long
/// for a `u32` counts as the largest, a missing one as 0. `None` when
/// `version` holds no digit at all.
fn loose_version(version: &str) -> Option<(u32, u32, u32)> {
    let mut runs = version
        .split(|c: char| !c.is_ascii_digit())
        .filter(|r| !r.is_empty())
        .map(|r| r.parse::<u32>().unwrap_or(u32::MAX));
    let y = runs.next()?;
    Some((y, runs.next().unwrap_or(0), runs.next().unwrap_or(0)))
}

/// Whether `version` is three ASCII-numeric parts (`2026.11.3`), with
/// anything after a `-`, `+` or space allowed (`2026.11.3-beta.1`): the
/// shape of every real release. `2026.11`, `2026.11.x` and a part in other
/// digits (full-width, say) are not, and are refused as unreadable
/// ([`OPENCLAW_VERSION_UNKNOWN`]) even with the opt-in (G927-01).
fn has_three_numeric_parts(version: &str) -> bool {
    let core = version.trim().split(['-', '+', ' ']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether OpenClaw `version` can be read as a release number at all:
/// [`parse_version`] succeeds and [`has_three_numeric_parts`].
fn readable_version(version: &str) -> bool {
    parse_version(version).is_some() && has_three_numeric_parts(version)
}

/// Why OpenClaw `version` is refused outright, `None` when it is not: its
/// number, read loosely ([`loose_version`]: a pre-release, a suffix or a
/// `v` prefix of 2026.11.13 or later counts, so does a value that is
/// unreadable but looks that new), is at least [`FIRST_REFUSED_VERSION`].
/// No opt-in serves it. The text starts with [`OPENCLAW_VERSION_REFUSED`].
#[must_use]
pub fn refused_version(version: &str) -> Option<String> {
    if loose_version(version)? < FIRST_REFUSED_VERSION {
        return None;
    }
    let first = dotted(FIRST_REFUSED_VERSION);
    let v = version.trim();
    let words = crate::version_words::terminal_openclaw(
        crate::version_words::OpenclawStanding::TooNew,
        Some(v),
    );
    Some(crate::version_words::with_prefix(
        &format!("{OPENCLAW_VERSION_REFUSED} (version={v}, first_refused={first})"),
        &format!("{words} {}", install_advice()),
    ))
}

/// What to do when the OpenClaw found cannot be served: install the
/// reviewed version.
fn install_advice() -> String {
    format!(
        "Install OpenClaw {} to share it.",
        dotted(MAX_REVIEWED_VERSION)
    )
}

/// What to do when an unreviewed OpenClaw between the adapter minimum and
/// the reviewed release cannot be served: install the reviewed version, or
/// opt in to serve it anyway.
fn unreviewed_advice() -> String {
    format!(
        "Install OpenClaw {}, or set {} = true under [runtime] in connector.toml to serve it anyway.",
        dotted(MAX_REVIEWED_VERSION),
        crate::runtime::UNREVIEWED_VERSION_OPT_IN
    )
}

/// The code-and-parameters part of a refusal reason, before its `): `.
fn reason_prefix(why: &str) -> String {
    why.split_once("): ")
        .map_or_else(|| why.to_owned(), |(p, _)| format!("{p})"))
}

/// The refusal code for an automation (cron job) that runs as the shared
/// agent or another of Batonly's agents (a Mode 3 slot, say), or in one of
/// their sessions.
pub const OPENCLAW_CRON_TARGETS_SHARED_AGENT: &str = "openclaw_cron_targets_shared_agent";

/// The refusal code for enabled internal hooks that do not come with
/// OpenClaw (hook packs B installed, a plugin's, a workspace's): they run
/// on the shared agent's events too, outside the lockdown's review.
pub const OPENCLAW_HOOK_PACKS_INSTALLED: &str = "openclaw_hook_packs_installed";

/// The refusal code for plugins that do not come with OpenClaw and are
/// loaded or enabled (openclaw-NEW-1): a plugin's typed hooks see and can
/// change every agent's turns, the shared agent's included, with no
/// setting that names them, so an installed third-party plugin is refused
/// as a hook pack is. B uninstalls it (`openclaw plugins uninstall <id>`)
/// or runs the shared agent on its own gateway; [`OPENCLAW_RESTART_ONCE_MORE`]
/// follows, as for hook packs.
pub const OPENCLAW_PLUGINS_INSTALLED: &str = "openclaw_plugins_installed";

/// A `plugins.list` record's origin (`unknown` when it has none).
fn plugin_origin(p: &Value) -> &str {
    p.get("origin").and_then(Value::as_str).unwrap_or("unknown")
}

/// Whether a `plugins.list` record is a plugin that does not come with
/// OpenClaw (`origin` other than `bundled`, or none), on or off: what
/// [`foreign_plugins`] looks at before it asks whether it is off, and what
/// [`onboard_defaults::codex_installed`] counts (#1516).
pub(crate) fn installed_apart(p: &Value) -> bool {
    plugin_origin(p) != "bundled"
}

/// The plugins in a `plugins.list` answer that do not come with OpenClaw
/// (`origin` other than `bundled`, or none) and are not plainly off: off
/// is `enabled: false` with a `runtime.state` of `disabled` or `unloaded`.
/// Anything else (enabled, loaded, a service that failed, a state or
/// shape this release does not name) counts. Their IDs and origins, each
/// sorted. An answer without a `plugins` list fails closed.
fn foreign_plugins(list: &Value) -> Result<(Vec<String>, Vec<String>), String> {
    let plugins = list
        .get("plugins")
        .and_then(Value::as_array)
        .ok_or("plugins.list has no plugins list")?;
    let mut ids = std::collections::BTreeSet::new();
    let mut origins = std::collections::BTreeSet::new();
    for p in plugins {
        if !installed_apart(p) {
            continue;
        }
        let origin = plugin_origin(p);
        let off = p.get("enabled") == Some(&Value::Bool(false))
            && matches!(
                p.pointer("/runtime/state").and_then(Value::as_str),
                Some("disabled" | "unloaded")
            );
        if off {
            continue;
        }
        ids.insert(
            p.get("id")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_owned(),
        );
        origins.insert(origin.to_owned());
    }
    Ok((ids.into_iter().collect(), origins.into_iter().collect()))
}

/// The refusal code for a shared agent whose skills, as the gateway
/// resolves them, are not exactly the approved copies in the shared
/// workspace (#427). `skills` names each skill that differs.
pub const OPENCLAW_SKILLS_NOT_APPROVED: &str = "openclaw_skills_not_approved";

/// The skills a `skills.status` answer marks visible to the model
/// (`modelVisible` not `false`), by name, with the file each one is read
/// from. An answer without a `skills` list, or a visible entry without a
/// name or a file, fails closed. Used for the shared agent (#427).
fn model_visible_skills(status: &Value) -> Result<Vec<(String, PathBuf)>, String> {
    let skills = status
        .get("skills")
        .and_then(Value::as_array)
        .ok_or("skills.status has no skills list")?;
    let mut out = Vec::new();
    for k in skills {
        if k.get("modelVisible") == Some(&Value::Bool(false)) {
            continue;
        }
        let (Some(name), Some(file)) = (
            k.get("name").and_then(Value::as_str),
            k.get("filePath").and_then(Value::as_str),
        ) else {
            return Err("skills.status lists a skill without a name or file".into());
        };
        out.push((name.to_owned(), PathBuf::from(file)));
    }
    Ok(out)
}

/// Like [`model_visible_skills`], but for a slot agent (#588): every skill
/// that is not `blockedByAgentFilter` (OpenClaw exempts workshop skills
/// from the agent filter, so `modelVisible` alone would miss them).
pub(crate) fn slot_eligible_skills(status: &Value) -> Result<Vec<(String, PathBuf)>, String> {
    let skills = status
        .get("skills")
        .and_then(Value::as_array)
        .ok_or("skills.status has no skills list")?;
    let mut out = Vec::new();
    for k in skills {
        if k.get("blockedByAgentFilter") == Some(&Value::Bool(true)) {
            continue;
        }
        let (Some(name), Some(file)) = (
            k.get("name").and_then(Value::as_str),
            k.get("filePath").and_then(Value::as_str),
        ) else {
            return Err("skills.status lists a skill without a name or file".into());
        };
        out.push((name.to_owned(), PathBuf::from(file)));
    }
    Ok(out)
}

/// The names that make `visible` (from [`model_visible_skills`]) differ
/// from `approved_names` read from `dir`: a visible skill that is not
/// approved, or is read from anywhere but `dir/<name>/SKILL.md` (compared
/// after resolving links), and an approved one that is not visible. Sorted.
fn skill_catalog_problems(
    visible: &[(String, PathBuf)],
    approved_names: &[&str],
    dir: &Path,
) -> Vec<String> {
    let mut out = std::collections::BTreeSet::new();
    for (name, file) in visible {
        let want = dir.join(name).join(crate::shared_skills::SKILL_FILE);
        let same = std::fs::canonicalize(file)
            .ok()
            .zip(std::fs::canonicalize(&want).ok())
            .is_some_and(|(a, b)| a == b);
        if !same || !approved_names.contains(&name.as_str()) {
            out.insert(name.clone());
        }
    }
    for name in approved_names {
        if !visible.iter().any(|(n, _)| n == name) {
            out.insert((*name).to_owned());
        }
    }
    out.into_iter().collect()
}

/// The refusal code for hook packs that are gone from disk while the
/// gateway that may have loaded them has not been seen to restart since
/// (no parameters): one more gateway restart finishes it.
pub const OPENCLAW_RESTART_ONCE_MORE: &str = "openclaw_restart_once_more";

/// What B is told under [`OPENCLAW_RESTART_ONCE_MORE`].
pub(crate) fn restart_once_more() -> String {
    format!(
        "{OPENCLAW_RESTART_ONCE_MORE}: the hook packs or plugins are gone; restart the OpenClaw gateway once more to finish"
    )
}

/// What B is told when [`crate::lockdown::openclaw_kept_settings_problems`]
/// refuses B's config before the connector writes it (#1495), and what to do.
pub(crate) fn kept_settings_refusal(kept: &crate::lockdown::KeptSettings) -> String {
    format!(
        "{}. {}. Remove each with `openclaw config unset <name>`, or share an agent from its own OpenClaw gateway",
        kept_settings_found(kept),
        kept.text()
    )
}

/// [`kept_settings_refusal`] for a write the connector refuses (`connector
/// run`, a copy's sync): when what is refused is exactly what `batonly
/// connector remove-openclaw-settings` removes (the offer `connector doctor`
/// names, [`onboard_defaults::offer`]), the settings and that step, in the
/// doctor's fix words ([`onboard_defaults::terminal_words::doctor_fix`], one
/// source), so B is not sent to `openclaw config unset` (no backup, no
/// record). When OpenClaw did not answer whether Codex is installed
/// ([`onboard_defaults::Offer::Unchecked`]), the settings and that OpenClaw
/// isn't answering (Dee, item 937). Otherwise [`kept_settings_refusal`].
/// Asks the gateway whether Codex is installed only when its entry is
/// refused, as the doctor does.
pub(crate) async fn kept_settings_refused(
    control: &dyn OpenClawControl,
    root: &Value,
    agent: &str,
    profile: GlobalToolsProfile,
    kept: &crate::lockdown::KeptSettings,
) -> String {
    match onboard_defaults::offer(control, root, agent, profile).await {
        onboard_defaults::Offer::Remove(_) => format!(
            "{}. {}",
            kept_settings_found(kept),
            onboard_defaults::terminal_words::doctor_fix()
        ),
        // OpenClaw did not answer whether Codex is installed (item 937): the
        // settings and Dee's line that OpenClaw isn't answering, as the
        // doctor says it, never `openclaw config unset`.
        onboard_defaults::Offer::Unchecked => format!(
            "{}. {}",
            kept_settings_found(kept),
            onboard_defaults::terminal_words::DOCTOR_NOT_ANSWERING
        ),
        onboard_defaults::Offer::Nothing | onboard_defaults::Offer::CodexInstalled => {
            kept_settings_refusal(kept)
        }
    }
}

/// The settings [`kept_settings_refusal`] names, without the lockdown's
/// reasons (which say how to remove each by hand) or what to do:
/// `connector doctor` says only this when its fix line names `batonly
/// connector remove-openclaw-settings` (C72), so the line gives one way
/// forward, not two.
pub(crate) fn kept_settings_found(kept: &crate::lockdown::KeptSettings) -> String {
    format!(
        "{} are settings of yours that apply to every agent on this OpenClaw gateway, the shared one included, and Batonly does not share an agent next to them; nothing in OpenClaw's config was changed",
        kept.settings.join(", ")
    )
}

/// The version the gateway names (`status`), `None` when it does not
/// answer or names none.
async fn named_gateway_version(control: &dyn OpenClawControl) -> Option<String> {
    let v = control.gateway_version().await.ok().flatten()?;
    (!v.trim().is_empty()).then_some(v)
}

/// Where a `cron.list` job (OpenClaw 2026.11.3 `CronJobSchema`, with the
/// list's `effectiveAgentId`) names an agent: the agent it runs as, the
/// one OpenClaw resolved for it, and its owner.
const CRON_AGENT_FIELDS: &[&str] = &["/agentId", "/effectiveAgentId", "/owner/agentId"];

/// Where such a job names a session: its wake and delivery lane, the
/// session its run joins (`sessionTarget`, stored as `session:<key>`), its
/// owner's, the conversation it was created in, and its tool policy's
/// owner.
const CRON_SESSION_FIELDS: &[&str] = &[
    "/sessionKey",
    "/sessionTarget",
    "/owner/sessionKey",
    "/sourceConversation/sessionKey",
    "/scheduledToolPolicy/ownerSessionKey",
];

/// The agent a cron job's session reference belongs to, as OpenClaw
/// resolves it: a leading `session:` (the stored `sessionTarget` form) is
/// dropped, then `agent:<id>:...` names `<id>` (`parseAgentSessionKey`,
/// the prefix in any case). `None` for a key without an agent (`main`,
/// `isolated`, a bare key, which stays with the job's own agent). Trimmed
/// as JavaScript trims (U+FEFF counts as white space there).
fn session_ref_agent(key: &str) -> Option<String> {
    use crate::lockdown::js_trim;
    let k = js_trim(key);
    let k = k.strip_prefix("session:").map_or(k, js_trim);
    let head = k.get(..6)?;
    if !head.eq_ignore_ascii_case("agent:") {
        return None;
    }
    let id = js_trim(k[6..].split(':').next().unwrap_or(""));
    (!id.is_empty()).then(|| openclaw_agent_id(id))
}

/// The IDs of the `cron.list` jobs that run as one of Batonly's agents,
/// belong to one or run in one of their sessions ([`CRON_AGENT_FIELDS`],
/// [`CRON_SESSION_FIELDS`]). Batonly's agents are the shared agent
/// `agent_id` and every reserved ID, whether or not such an agent exists
/// yet ([`crate::lockdown::openclaw_batonly_agent`]: the Mode 3 slots
/// `rh-slot-<k>`, per-requester copies `rh-req-*`, `mode3`). An answer
/// without a `jobs` list fails closed.
fn jobs_for_batonly_agents(list: &Value, agent_id: &str) -> Result<Vec<String>, String> {
    let ours = |a: &str| crate::lockdown::openclaw_batonly_agent(a, agent_id);
    let jobs = list
        .get("jobs")
        .and_then(Value::as_array)
        .ok_or("cron.list has no jobs list")?;
    let text = |j: &Value, at: &str| -> Option<String> {
        let s = crate::lockdown::js_trim(j.pointer(at).and_then(Value::as_str)?);
        (!s.is_empty()).then(|| s.to_owned())
    };
    Ok(jobs
        .iter()
        .filter(|j| {
            CRON_AGENT_FIELDS
                .iter()
                .any(|at| text(j, at).is_some_and(|a| ours(&a)))
                || CRON_SESSION_FIELDS.iter().any(|at| {
                    text(j, at)
                        .and_then(|k| session_ref_agent(&k))
                        .is_some_and(|a| ours(&a))
                })
        })
        .map(|j| {
            j.get("id")
                .or_else(|| j.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_owned()
        })
        .collect())
}

/// The enabled internal hooks in a `hooks.status` answer that do not come
/// with OpenClaw: their names and their sources (`managed`, `plugin`,
/// `workspace`, ...), each sorted. Enabled is OpenClaw's own
/// `enabledByConfig`, which also counts a hook pack whose requirements are
/// not met yet. An answer without a `hooks` list fails closed.
fn foreign_hooks(status: &Value) -> Result<(Vec<String>, Vec<String>), String> {
    let hooks = status
        .get("hooks")
        .and_then(Value::as_array)
        .ok_or("hooks.status has no hooks list")?;
    let mut names = std::collections::BTreeSet::new();
    let mut sources = std::collections::BTreeSet::new();
    for h in hooks {
        let source = h.get("source").and_then(Value::as_str).unwrap_or("unknown");
        if h.get("enabledByConfig") == Some(&Value::Bool(false)) || source == "openclaw-bundled" {
            continue;
        }
        names.insert(
            h.get("name")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_owned(),
        );
        sources.insert(
            source
                .strip_prefix("openclaw-")
                .unwrap_or(source)
                .to_owned(),
        );
    }
    Ok((names.into_iter().collect(), sources.into_iter().collect()))
}

/// The code of the refusal when a removal Batonly makes by itself on a
/// remembered yes fails (C61), written as `<code> (settings=<a>,<b>): …`:
/// the app reads it from the log (`start_error`) and shows #1516's failure
/// words with those names.
pub const REMOVE_FAILED_CODE: &str = "openclaw_settings_not_removed";

/// The file, next to the journal, with the `tools.agentToAgent.allow` the
/// connector wrote last.
pub(crate) const A2A_ALLOW_FILE: &str = "openclaw-agent-to-agent-allow.json";

/// The file, next to the journal (and [`A2A_ALLOW_FILE`]), with the
/// standing hook refusal ([`HookRefusal`]); absent when there is none.
pub(crate) const HOOK_REFUSAL_FILE: &str = "openclaw-hook-refusal.json";

/// Where the standing hook refusal is recorded.
fn hook_refusal_path(journal_path: &Path) -> PathBuf {
    journal_path.with_file_name(HOOK_REFUSAL_FILE)
}

/// The prefix of the runtime task IDs of turns the adapter follows in a
/// session transcript after OpenClaw lost the task (OpenClaw's own task IDs
/// are UUIDs, so they never collide).
const FOLLOW_PREFIX: &str = "batonly-follow:";

/// How far a request got ([`OpenClawAdapter::call_delivered`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Delivery {
    /// Nothing left the connector: its own rate limiter or size limit
    /// stopped it, or it could not be encoded. No turn exists anywhere.
    NotSent,
    /// Sent, and OpenClaw clearly did not take it (an HTTP 4xx, a JSON-RPC
    /// error answer, or no connection). Its session may still show late.
    Refused,
    /// Sent with no clear answer: a turn may exist.
    Unclear,
}

/// Adapter settings.
#[derive(Debug, Clone)]
pub struct OpenClawConfig {
    /// The gateway, `http://127.0.0.1:<port>` (loopback only).
    pub gateway_url: String,
    /// The shared agent's ID (lowercase letters, digits, `-`, `_`; not
    /// `main`).
    pub agent_id: String,
    /// OpenClaw's config file (`OPENCLAW_CONFIG_PATH`, by default
    /// `~/.openclaw/openclaw.json`).
    pub config_path: PathBuf,
    /// The directory that holds `batonly-shared/<agent id>`.
    pub workspace_root: PathBuf,
    /// The adapter's journal file (the connector's data directory).
    pub journal_path: PathBuf,
    /// OpenClaw's `rateLimitPerMinute` (30; the template does not change it).
    pub rate_limit_per_minute: u32,
    /// Requests per minute per peer the adapter leaves unused.
    pub rate_headroom: u32,
    /// Longest a request waits for budget before giving up as rate limited.
    pub max_rate_wait: Duration,
    /// First poll interval (also [`AdapterCapabilities::poll_interval`]).
    pub poll_initial: Duration,
    /// Longest poll interval while a task does not change.
    pub poll_max: Duration,
    /// Poll interval for a turn followed in the transcript (each read runs
    /// the CLI).
    pub follow_poll: Duration,
    /// Timeout of one HTTP call.
    pub request_timeout: Duration,
    /// How long the gateway must have answered before the adapter reports
    /// [`Readiness::Ready`] (lets session recovery start first).
    pub settle: Duration,
    /// How long a new peer's token may take to work after the config write
    /// (OpenClaw defers the A2A channel restart while runs are active).
    pub peer_ready_wait: Duration,
    /// How often readiness re-checks the gateway's live config and tool
    /// catalog. Each check runs the CLI at least nine times: `status`,
    /// `--version`, `config.get`, `cron.list` (one per page),
    /// `plugins.list`, `hooks.status` (one per agent), `skills.status`,
    /// `tools.catalog` and `tools.effective` (up to five sessions); in
    /// Mode 2 also `chat.history` for up to five sessions.
    pub live_check_interval: Duration,
    /// How often a running task's poll starts the live check itself
    /// (OC-06, [`OpenClawAdapter::live_refusal`]): at most once per this
    /// and per [`Self::live_check_interval`]. Kept apart from readiness's,
    /// since each check runs many CLI calls and polls come every second.
    pub poll_live_check_interval: Duration,
    /// How long a session's results wait for the first successful read of
    /// its effective tools ([`OpenClawAdapter::first_read_gate`]) before the
    /// turn is stopped and fails as refused.
    pub first_read_hold_ms: u32,
    /// The least time between two tries of that read for one session, in
    /// milliseconds (a `u32`, to keep the config small: its futures are near
    /// the `large_futures` limit).
    pub first_read_retry_ms: u32,
    /// How long, and for at least [`Self::ended_polls`] polls, a followed
    /// turn must look ended without a reply before it fails: OpenClaw's
    /// session recovery restarts an interrupted turn a few seconds after the
    /// gateway comes up.
    pub ended_grace: Duration,
    /// See [`Self::ended_grace`].
    pub ended_polls: u32,
    /// Longest the adapter follows a turn in its transcript, counted from
    /// when it sent the message. After that the turn is given up: the task
    /// ends interrupted with `runtime_may_continue: true`.
    pub follow_deadline: Duration,
    /// How long [`OpenClawAdapter::cancel`] keeps trying to stop a turn and
    /// see it stopped before it gives up, checked between steps (each step
    /// runs the CLI, which may itself take up to `call_timeout`, and the
    /// read after an abort is always made). Not a hard bound: that is the
    /// core's `cancel_timeout`, which should be well above it.
    pub stop_wait: Duration,
    /// Pause between two transcript reads while cancel waits for the turn
    /// to show up or to stop.
    pub stop_poll: Duration,
    /// Mode 2: point the shared agent's model at this loopback proxy (the
    /// template then adds the `batonly-mode2` provider and the entry's
    /// `model`). `None`: Mode 1, the agent uses B's default model.
    pub mode2: Option<crate::mode2::ProxyEndpoint>,
    /// Send files too large for A's message in file turns also in Mode 1
    /// tasks, on B's key (`[files] mode1_file_turns`; off by default). Mode 2
    /// tasks always may.
    pub mode1_file_turns: bool,
    /// Mode 3: the pool of slot agents ([`slots`]). `None` (the default
    /// until the `[mode3]` config PR): no slots, and none may exist.
    pub mode3_slots: Option<slots::SlotsConfig>,
    /// OpenClaw's state directory, where the shared agent's auth store is
    /// (`[runtime] state_dir`, else `$OPENCLAW_STATE_DIR`). `None`: the
    /// folder holding `config_path` when it is `.openclaw` or a profile's
    /// `.openclaw-<name>`, else `~/.openclaw`
    /// ([`crate::runtime::subscription::openclaw_state_dir`]). Read for
    /// the `subscription_login_warning` check (#525) and the workshop
    /// skills check (#427). The tests' helpers
    /// always set it (each has a test that says so), so no test reads the
    /// tester's own `~/.openclaw`.
    pub state_dir: Option<PathBuf>,
    /// Serve an OpenClaw other than the reviewed release(s)
    /// ([`MIN_REVIEWED_VERSION`] to [`MAX_REVIEWED_VERSION`]; an older
    /// release or a pre-release needs it too) instead of refusing it, with
    /// a warning
    /// ([`crate::runtime::UNREVIEWED_VERSION_OPT_IN`]; off by default).
    pub allow_unreviewed_version: bool,
    /// CONTRACT SUITE ONLY (never set from `connector.toml` or the CLI;
    /// the daemon leaves it `false`, and it exists only with the `test-util`
    /// feature, so a release build has no such field): skip the hard refusal of OpenClaw
    /// [`FIRST_REFUSED_VERSION`] and later ([`refused_version`], #927), so
    /// the `latest` leg can still run the newest release. Everything else
    /// about the release check, the opt-in included, is unchanged.
    #[cfg(feature = "test-util")]
    pub contract_serve_refused_version: bool,
    /// The skills B approved for the shared agent (#427,
    /// [`crate::shared_skills::approved`]): copied into the workspace's
    /// `skills/` at start and listed in the entry's `skills`. Empty: none
    /// (`skills: []`).
    pub shared_skills: Vec<crate::shared_skills::SharedSkill>,
    /// The agent's lookups (C62): how the connector starts the lookup tool
    /// when they are on ([`crate::lookup::give`]). Then `mcp` holds exactly
    /// that server, every agent of B's own denies its tool, and a peer
    /// session may have that one tool beyond the allowlist. `None`: off, no
    /// `mcp` at all.
    pub lookup: Option<crate::lookup::give::Launch>,
}

impl OpenClawConfig {
    /// Defaults for a gateway at `gateway_url` with B's config at
    /// `config_path`.
    #[must_use]
    pub fn new(
        gateway_url: &str,
        agent_id: &str,
        config_path: PathBuf,
        workspace_root: PathBuf,
        journal_path: PathBuf,
    ) -> Self {
        Self {
            gateway_url: gateway_url.trim_end_matches('/').to_owned(),
            agent_id: agent_id.to_owned(),
            config_path,
            workspace_root,
            journal_path,
            rate_limit_per_minute: 30,
            rate_headroom: 4,
            max_rate_wait: Duration::from_secs(90),
            poll_initial: Duration::from_secs(2),
            poll_max: Duration::from_secs(10),
            follow_poll: Duration::from_secs(5),
            request_timeout: Duration::from_secs(30),
            settle: Duration::from_secs(15),
            peer_ready_wait: Duration::from_secs(600),
            live_check_interval: Duration::from_secs(60),
            poll_live_check_interval: Duration::from_secs(60),
            first_read_hold_ms: 30_000,
            first_read_retry_ms: 2_000,
            ended_grace: Duration::from_secs(30),
            ended_polls: 3,
            follow_deadline: Duration::from_hours(4),
            stop_wait: Duration::from_secs(20),
            stop_poll: Duration::from_millis(500),
            mode2: None,
            mode1_file_turns: false,
            mode3_slots: None,
            state_dir: None,
            allow_unreviewed_version: false,
            #[cfg(feature = "test-util")]
            contract_serve_refused_version: false,
            shared_skills: Vec::new(),
            lookup: None,
        }
    }

    /// [`Self::state_dir`], or OpenClaw's default for this environment
    /// ([`crate::runtime::subscription::openclaw_state_dir`], as the
    /// subscription check resolves it).
    fn resolved_state_dir(&self) -> Result<PathBuf, String> {
        crate::runtime::subscription::openclaw_state_dir(
            self.state_dir.as_deref(),
            &self.config_path,
            &|k| std::env::var_os(k),
        )
        .ok_or_else(|| {
            "cannot tell OpenClaw's state directory (set [runtime] state_dir) to check for workshop skills".to_owned()
        })
    }

    /// The shared workspace, made ready at start before anything is
    /// written: created, purged of what memory dreaming left there (#428,
    /// before any check: the template turns dreaming off, the on-disk check
    /// refuses its files), and holding exactly the approved skills,
    /// hash-checked, with no workshop skill (#427), before the entry naming
    /// them is written.
    fn prepare_workspace(&self) -> Result<PathBuf, TemplateError> {
        let ws = shared_config::ensure_workspace(&self.workspace_root, &self.agent_id)?;
        shared_config::purge_dreaming(&self.workspace_root, &self.agent_id)?;
        crate::shared_skills::install_openclaw(&ws, &self.shared_skills)
            .and_then(|()| self.check_workshop())
            .map_err(|e| TemplateError::Input(format!("shared skills: {e}")))?;
        Ok(ws)
    }

    /// No workshop skill for the shared agent (#427).
    fn check_workshop(&self) -> Result<(), String> {
        crate::shared_skills::check_openclaw_workshop(&self.resolved_state_dir()?, &self.agent_id)
    }

    /// The names of [`Self::shared_skills`].
    fn skill_names(&self) -> Vec<String> {
        self.shared_skills.iter().map(|s| s.name.clone()).collect()
    }

    fn validate(&self) -> Result<(), TemplateError> {
        let bad = |w: &str| Err(TemplateError::Input(w.to_owned()));
        if !loopback_url(&self.gateway_url) {
            return bad(
                "gateway_url must be http://127.0.0.1:<port> or http://[::1]:<port> (loopback IP, explicit port, no userinfo)",
            );
        }
        let a = &self.agent_id;
        if a.is_empty()
            || a.len() > 64
            || a == "main"
            // Reserved: Mode 3's template namespace (`batonly-shared/mode3/`)
            // and its slot agents.
            || a == RESERVED_MODE3_ID
            || crate::mode3::registry::slot_index(a).is_some()
            || a.starts_with(crate::mode3::registry::SLOT_PREFIX)
            || !a
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        {
            return bad(
                "agent_id must be lowercase letters, digits, '-' or '_', and not main, mode3 or rh-slot-*",
            );
        }
        if self.rate_limit_per_minute <= self.rate_headroom {
            return bad("rate_headroom must be below rate_limit_per_minute");
        }
        Ok(())
    }
}

/// Whether `url` is plain HTTP to a loopback IP literal with an explicit
/// port and nothing else in the authority. Parsed as `http::Uri` (what the
/// client connects to), so `http://127.0.0.1:1@evil.com` is refused.
pub(crate) fn loopback_url(url: &str) -> bool {
    let Ok(uri) = url.parse::<::http::Uri>() else {
        return false;
    };
    let Some(auth) = uri.authority() else {
        return false;
    };
    uri.scheme_str() == Some("http")
        && !auth.as_str().contains('@')
        && auth.port_u16().is_some()
        && matches!(auth.host(), "127.0.0.1" | "[::1]")
        && uri
            .path_and_query()
            .is_none_or(|p| p.as_str() == "/" || p.as_str().is_empty())
}

/// The explicit port of `url` ([`loopback_url`] requires one).
fn url_port(url: &str) -> Option<u16> {
    url.parse::<::http::Uri>().ok()?.authority()?.port_u16()
}

/// The OpenClaw A2A peer name for a Batonly requester: `bt-` and 32 hex
/// digits of SHA-256 over the device ID. Lowercase, as OpenClaw requires,
/// so case-folding cannot merge two peers.
#[must_use]
pub fn peer_name(device: &DeviceId) -> String {
    let digest = Sha256::digest(device.as_str().as_bytes());
    format!("{}{}", shared_config::PEER_PREFIX, hex(&digest[..16]))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// OpenClaw's session key for a peer and context.
#[must_use]
pub fn session_key(agent_id: &str, peer: &str, context_id: &str) -> String {
    format!("agent:{agent_id}:a2a:default:direct:{peer}:{context_id}")
}

/// The peer and context in one of our session keys.
fn parse_session_key<'a>(agent_id: &str, key: &'a str) -> Option<(&'a str, &'a str)> {
    let rest = key.strip_prefix(&format!("agent:{agent_id}:a2a:default:direct:"))?;
    rest.split_once(':')
}

/// Slack for clocks when a transcript message must be newer than the
/// journal's send time (same host, so only rounding).
const RECORD_SLACK_MS: i64 = 1_000;

fn new_token() -> Result<String, AdapterError> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| AdapterError::Protocol(format!("no randomness: {e}")))?;
    Ok(hex(&b))
}

fn parse_version(v: &str) -> Option<(u32, u32, u32)> {
    let core = v.split(['-', ' ', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u32>().ok());
    Some((it.next()??, it.next()??, it.next().flatten().unwrap_or(0)))
}

/// A release version `year.month.patch` and nothing else: a pre-release
/// (`2026.11.5-beta.1`) or anything unreadable is `None`.
fn release_version(v: &str) -> Option<(u32, u32, u32)> {
    let mut it = v.trim().split('.');
    let mut part = || {
        it.next()
            .filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|p| p.parse::<u32>().ok())
    };
    let v = (part()?, part()?, part()?);
    it.next().is_none().then_some(v)
}

/// The heartbeat rules for every OpenClaw version seen: the CLI's (read at
/// start and on every live check), the Agent Card's, and the gateway's
/// `status` (OpenClaw 2026.11.5 retired heartbeat; a CLI upgraded before
/// its gateway restarted still runs the old gateway).
/// [`HeartbeatEra::Runner`], which refuses more, unless each is a release
/// of at least [`crate::lockdown::OPENCLAW_HEARTBEAT_RETIRED`]: a gateway
/// that has not answered or named no version counts as unknown, as does a
/// pre-release.
fn heartbeat_era(up: &Up) -> HeartbeatEra {
    let seen: Vec<_> = [&up.cli_version, &up.version, &up.gateway_version]
        .into_iter()
        .map(|v| v.as_deref().and_then(release_version))
        .collect();
    HeartbeatEra::of(&seen)
}

/// The rule for B's global `tools.profile` (C70, #1517): accepted only when
/// the installed program's version (`openclaw --version`, read at start and
/// on every live check) and the running gateway's (`status`) are both known
/// and reviewed releases ([`GlobalToolsProfile::of`]). A gateway that has
/// not answered or named no version refuses it.
fn tools_profile_rule(up: &Up) -> GlobalToolsProfile {
    GlobalToolsProfile::of(&[up.cli_version.as_deref(), up.gateway_version.as_deref()])
}

/// The inputs of the adapter's file check, owned, so it can run on a
/// blocking thread (it reads and hashes the shared agent's skills; a
/// copy's skill files are checked per copy, `OpenClawInstances::check_skills`).
struct VerifyInputs {
    cfg: OpenClawConfig,
    workspace: String,
    has_copies: bool,
    copies: Option<(instances::InstanceTemplate, PathBuf)>,
    slots: Option<slots::SlotTemplate>,
    era: HeartbeatEra,
    tools_profile: GlobalToolsProfile,
}

impl VerifyInputs {
    fn verify(&self, peers: &BTreeMap<String, String>) -> Result<(), TemplateError> {
        let (text, _) = read_config(&self.cfg.config_path)?;
        // With copies the shared entry has no peer (it is unreachable).
        if self.has_copies && !peers.is_empty() {
            return Err(TemplateError::Mismatch(
                "the shared agent of a per_requester connector has no peers (its entry is unreachable)".into(),
            ));
        }
        // A copy's skill files are not part of this whole-runtime check: a
        // changed one fails that copy alone (`OpenClawInstances::check_skills`).
        shared_config::verify_with_instances_apart(
            &text,
            self.cfg.config_path.parent(),
            &self.cfg.agent_id,
            &self.workspace,
            peers,
            self.cfg.mode2.as_ref(),
            self.slots.as_ref(),
            self.era,
            &self.cfg.skill_names(),
            self.copies.as_ref().map(|(t, s)| (t, s.as_path())),
            self.tools_profile,
            self.cfg.lookup.as_ref(),
        )?;
        crate::shared_skills::check_openclaw(Path::new(&self.workspace), &self.cfg.shared_skills)
            .and_then(|()| self.cfg.check_workshop())
            .map_err(|e| TemplateError::Mismatch(format!("shared skills: {e}")))
    }

    /// The committed peers, or the ones being written.
    fn verify_now(
        &self,
        committed: &BTreeMap<String, String>,
        pending: Option<&BTreeMap<String, String>>,
    ) -> Result<(), TemplateError> {
        let r = self.verify(committed);
        if r.is_ok() {
            return r;
        }
        match pending {
            Some(p) if self.verify(p).is_ok() => Ok(()),
            _ => r,
        }
    }
}

/// Why a connector with copies serves nothing before their sync.
const NOT_SYNCED: &str = "per-requester copies are not taken in yet (the copies' sync has not succeeded); the shared agent's entry is written and served once it has";

#[derive(Debug, Default)]
struct Up {
    /// [`OpenClawConfig::contract_serve_refused_version`]: skips the
    /// [`refused_version`] check, for the contract suite only.
    serve_refused_for_contract: bool,
    since: Option<(tokio::time::Instant, Timestamp)>,
    version: Option<String>,
    /// The CLI's version (`openclaw --version`) at start.
    cli_version: Option<String>,
    /// The version the gateway last reported (`status`), `None` before it
    /// answered or when it named none.
    gateway_version: Option<String>,
    /// When the live config and catalog last passed.
    live_ok_at: Option<tokio::time::Instant>,
    /// The last live check refused what the gateway runs (OC-06), and why:
    /// running tasks are stopped ([`OpenClawAdapter::live_refusal`]), and a
    /// check that gets no answer still refuses, until a check passes.
    live_refused: Option<String>,
    /// The number of the last live check started ([`Up::live_from`]).
    live_seq: u64,
    /// The number of the live check whose result stands (`live_ok_at`,
    /// `live_refused`), or of the last "check again" clear
    /// ([`Up::check_live_again`]). A check numbered lower, which started
    /// earlier and ends later, changes neither (#919): its pass must not
    /// clear a newer refusal or a clear, nor its refusal a newer pass.
    /// Numbers, not instants: two checks never tie.
    live_from: u64,
    /// Running tasks stopped under the current refusal (logged as a count).
    refused_stops: usize,
    /// When a running task's poll last started a live check
    /// ([`OpenClawAdapter::live_refusal`]): at most one per interval from
    /// there, also while the gateway does not answer.
    live_polled_at: Option<tokio::time::Instant>,
    /// Sessions whose effective tools one read confirmed as nothing beyond
    /// the allowlist; a session's results wait for it
    /// ([`OpenClawAdapter::first_read_gate`]). Cleared by a refusal.
    first_read: Box<FirstReadState>,
    /// The unreviewed versions already warned about (served under
    /// [`OpenClawConfig::allow_unreviewed_version`]).
    unreviewed_warned: std::collections::BTreeSet<String>,
    /// Hook packs were refused, and hooks have not passed on a restarted
    /// gateway since. Kept on disk too ([`HookRefusal`]).
    hook_refusal: Option<HookRefusal>,
    /// The refusal this start found on disk, if any.
    hook_refusal_loaded: Option<HookRefusal>,
}

/// A refusal of hook packs that still stands, in two steps: the packs must
/// be seen gone from disk, and after that the gateway must be seen to
/// have restarted (it loads hooks at start, and `hooks.status` reads the
/// disk). A gateway restarted before the packs were seen gone does not
/// count: it may have loaded them. Written next to the agent-to-agent
/// record, so a connector restart does not forget it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct HookRefusal {
    /// The gateway's pid: while the packs are on disk, when they were last
    /// seen; once they are gone, at the first check that saw them gone
    /// (or the first pid known after it). `None` while it has named none.
    pub(crate) pid: Option<u64>,
    /// A check has seen the packs gone from disk; `pid` is the gateway
    /// that ran then, and only another one lifts the refusal.
    #[serde(default)]
    pub(crate) clean_seen: bool,
    /// The connector restarted and found this refusal standing with the
    /// gateway at the same pid: either the gateway has not restarted, or
    /// its pid does not change when it does (pid 1 in a container), which
    /// the connector can't tell apart (`connector doctor` says so).
    #[serde(default)]
    pub(crate) outlived_restart: bool,
}

impl HookRefusal {
    /// The packs are on disk, the gateway at `pid`.
    fn packs_seen(pid: Option<u64>) -> Self {
        Self {
            pid,
            clean_seen: false,
            outlived_restart: false,
        }
    }

    /// The record with no pid and nothing seen yet: what an unreadable
    /// file stands for (fail closed).
    const UNREADABLE: Self = Self {
        pid: None,
        clean_seen: false,
        outlived_restart: false,
    };

    /// The record at `path`: `None` when there is none. A file that can't
    /// be read or parsed is [`Self::UNREADABLE`].
    pub(crate) fn load(path: &Path) -> Option<Self> {
        match std::fs::read(path) {
            Ok(bytes) => Some(serde_json::from_slice(&bytes).unwrap_or(Self::UNREADABLE)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => Some(Self::UNREADABLE),
        }
    }

    /// Write the record to `path` (a temporary file, then a rename).
    fn store(self, path: &Path) -> std::io::Result<()> {
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(&self)?)?;
        std::fs::rename(&tmp, path)
    }

    /// Remove the record at `path`.
    fn clear(path: &Path) -> std::io::Result<()> {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Whether the gateway now at `pid` is another process than the one
    /// that ran when the packs were seen gone: that was seen, and both
    /// pids are known and differ. An unknown pid, then or now, counts as
    /// not restarted.
    pub(crate) fn restarted(self, pid: Option<u64>) -> bool {
        self.clean_seen && matches!((self.pid, pid), (Some(then), Some(now)) if then != now)
    }

    /// The first check that sees the packs gone: the record is anchored
    /// again, to the gateway running now (`pid`, asked after the clean
    /// answers), whatever pid it held. That gateway may have started while
    /// the packs were still there, so the refusal stands until another one
    /// is seen.
    fn first_clean(self, pid: Option<u64>) -> Self {
        Self {
            pid,
            clean_seen: true,
            ..self
        }
    }

    /// A later check with the packs gone and the gateway at `pid`: `None`
    /// when it restarted (the refusal is lifted), else the record, taking
    /// the first pid known if it had none.
    fn later_clean(self, pid: Option<u64>) -> Option<Self> {
        (!self.restarted(pid)).then_some(Self {
            pid: self.pid.or(pid),
            ..self
        })
    }

    /// The record after a connector restart found it (`loaded`, as read at
    /// start) standing: marked when the gateway, now at `pid`, is still at
    /// the pid the record was loaded with.
    fn after_connector_restart(self, loaded: Option<Self>, pid: Option<u64>) -> Self {
        let same = loaded.is_some_and(|l| l.pid.is_some() && l.pid == pid);
        Self {
            outlived_restart: self.outlived_restart || same,
            ..self
        }
    }
}

impl Up {
    /// Makes the live check due again (a task saw something it does not
    /// hold): the pass is dropped, and a check that started before this
    /// does not bring it back when it ends (#919).
    fn check_live_again(&mut self) {
        self.live_ok_at = None;
        self.live_seq += 1;
        self.live_from = self.live_seq;
    }

    /// The state at start, with the hook refusal recorded next to
    /// `journal_path`, if one stands.
    fn with_hook_refusal(journal_path: &Path) -> Self {
        let loaded = HookRefusal::load(&hook_refusal_path(journal_path));
        Self {
            hook_refusal: loaded,
            hook_refusal_loaded: loaded,
            ..Self::default()
        }
    }

    /// Check each named OpenClaw version against the reviewed range:
    /// `Err` with the first unreviewed one's reason, unless `allow`, which
    /// warns once per version (and adapter, so on every start) instead. An
    /// unreadable version is refused either way. `None` (not reported) is not
    /// checked here: the CLI's version always is.
    fn review_versions(
        &mut self,
        allow: bool,
        versions: &[Option<&str>],
    ) -> Result<(), TemplateError> {
        for v in versions.iter().flatten() {
            // From FIRST_REFUSED_VERSION on, no opt-in serves it (#927),
            // checked before anything else so a newer-looking value that
            // can't be read is still refused with this reason.
            if let Some(why) = refused_version(v).filter(|_| !self.serve_refused_for_contract) {
                return Err(TemplateError::Unreviewed(why));
            }
            // A version that can't be read is not a release at all: no
            // opt-in serves it.
            if !readable_version(v) {
                let words = crate::version_words::terminal_openclaw(
                    crate::version_words::OpenclawStanding::Unreadable,
                    None,
                );
                return Err(TemplateError::Unreviewed(
                    crate::version_words::with_prefix(
                        &format!("{OPENCLAW_VERSION_UNKNOWN} (version={:?})", v.trim()),
                        &format!("{words} {}", install_advice()),
                    ),
                ));
            }
            let Some(why) = unreviewed_version(v) else {
                continue;
            };
            if !allow {
                let standing = crate::version_words::openclaw_standing(Some(v));
                let words = crate::version_words::terminal_openclaw(standing, Some(v));
                let advice = if parse_version(v).is_some_and(|p| p < MIN_VERSION) {
                    install_advice()
                } else {
                    unreviewed_advice()
                };
                return Err(TemplateError::Unreviewed(
                    crate::version_words::with_prefix(
                        &reason_prefix(&why),
                        &format!("{words} {advice}"),
                    ),
                ));
            }
            if self.unreviewed_warned.insert(v.trim().to_owned()) {
                batonly_core::elog!("{}", crate::runtime::unreviewed_version_warning(&why));
            }
        }
        Ok(())
    }

    /// A gateway that answered a live check without naming its version:
    /// its release can't be reviewed, so it is refused like an unreviewed
    /// one, unless `allow`, which warns once instead. (At start nothing is
    /// written or served before the gateway names a version.)
    fn review_unnamed_gateway(&mut self, allow: bool) -> Result<(), TemplateError> {
        let (min, max) = (dotted(MIN_REVIEWED_VERSION), dotted(MAX_REVIEWED_VERSION));
        let why = format!(
            "{OPENCLAW_VERSION_UNREVIEWED} (version=unknown, min={min}, max={max}): the OpenClaw gateway names no version, so it can't be checked against the releases Batonly has reviewed ({min} to {max})"
        );
        if !allow {
            let words = crate::version_words::terminal_openclaw(
                crate::version_words::OpenclawStanding::Unreadable,
                None,
            );
            return Err(TemplateError::Unreviewed(
                crate::version_words::with_prefix(
                    &reason_prefix(&why),
                    &format!("{words} {}", unreviewed_advice()),
                ),
            ));
        }
        if self.unreviewed_warned.insert("unknown".to_owned()) {
            batonly_core::elog!("{}", crate::runtime::unreviewed_version_warning(&why));
        }
        Ok(())
    }
}

/// Whether a peer session may be left tool `t`: the allowlist
/// ([`crate::lockdown::OPENCLAW_PEER_ALLOWED_TOOLS`]), and with the agent's
/// lookups on the lookup tool's tools, by their exact names (C62; web
/// search where this build offers it, C63). One rule for the shared agent
/// and the friends' copies.
pub(crate) fn peer_may_have(t: &str, lookups: bool) -> bool {
    crate::lockdown::OPENCLAW_PEER_ALLOWED_TOOLS.contains(&t)
        || (lookups && crate::lookup::give::openclaw_offers(t))
}

/// Every tool in a `tools.catalog` result.
pub(crate) fn catalog_tools(catalog: &Value) -> Vec<String> {
    catalog
        .get("groups")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|g| g.get("tools").and_then(Value::as_array))
        .flatten()
        .filter_map(|t| t.get("id").and_then(Value::as_str))
        .map(str::to_owned)
        .collect()
}

/// The tools that are neither denied by name nor on the reviewed
/// allowlist ([`crate::lockdown::OPENCLAW_PEER_ALLOWED_TOOLS`]).
pub(crate) fn unreviewed_tools(tools: &[String], deny: &[&str]) -> Vec<String> {
    tools
        .iter()
        .filter(|t| {
            !deny.contains(&t.as_str())
                && !crate::lockdown::OPENCLAW_PEER_ALLOWED_TOOLS.contains(&t.as_str())
        })
        .cloned()
        .collect()
}

/// The tools a `tools.effective` result leaves available: every
/// `toolAccess.tools` entry not `excluded`, and every tool listed under
/// `groups`.
///
/// # Errors
///
/// When the answer lacks `toolAccess.tools` or an entry lacks a string
/// `id` or `status`: an answer of unexpected shape fails closed.
pub(crate) fn effective_tools(eff: &Value) -> Result<Vec<String>, String> {
    let tools = eff
        .pointer("/toolAccess/tools")
        .and_then(Value::as_array)
        .ok_or("tools.effective has no toolAccess.tools")?;
    let mut out = Vec::new();
    for t in tools {
        let (Some(id), Some(status)) = (
            t.get("id").and_then(Value::as_str),
            t.get("status").and_then(Value::as_str),
        ) else {
            return Err("tools.effective entry without id or status".to_owned());
        };
        if status != "excluded" {
            out.push(id.to_owned());
        }
    }
    // `groups` lists what the session is offered (spike #72: only the
    // available tools appear there); count it too.
    for t in catalog_tools(eff) {
        if !out.contains(&t) {
            out.push(t);
        }
    }
    Ok(out)
}

/// [`effective_tools`], for the contract tests (C62).
///
/// # Errors
///
/// As [`effective_tools`].
#[cfg(feature = "test-util")]
pub fn effective_tools_for_test(eff: &Value) -> Result<Vec<String>, String> {
    effective_tools(eff)
}

/// `channels.a2a` with every peer token blanked, to compare the live config
/// (where OpenClaw redacts tokens) with the template.
fn without_tokens(a2a: &Value) -> Value {
    let mut v = a2a.clone();
    if let Some(peers) = v.get_mut("peers").and_then(Value::as_object_mut) {
        for p in peers.values_mut() {
            if let Some(t) = p.get_mut("token") {
                *t = Value::Null;
            }
        }
    }
    v
}

/// What [`OpenClawAdapter::start`] returns: the adapter, or why it cannot
/// be started.
pub type StartFuture = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<OpenClawAdapter, TemplateError>> + Send>,
>;

/// The OpenClaw adapter. Build it with [`OpenClawAdapter::start`].
pub struct OpenClawAdapter {
    cfg: OpenClawConfig,
    control: Arc<dyn OpenClawControl>,
    http: HttpClient,
    limiter: PeerLimiter,
    backoff: PollBackoff,
    /// Polls of followed turns (each runs the CLI).
    follow_backoff: PollBackoff,
    journal: Journal,
    workspace: String,
    /// Peer name → token, as in OpenClaw's config.
    peers: Mutex<BTreeMap<String, String>>,
    /// The peers being written, while a write is under way: the file may
    /// show either set.
    pending: Mutex<Option<BTreeMap<String, String>>>,
    /// Serialises config writes (shared with the copies' writes when there
    /// are copies: [`OpenClawInstances::config_lock`]).
    config_lock: Arc<tokio::sync::Mutex<()>>,
    /// Per-requester copies (12c 6a2 B2), when the connector serves any
    /// agent with `isolation = "per_requester"`: every check and write of
    /// the config then holds the copies' template, the shared entry stays
    /// unreachable (no peer, the channel-wide bindings to the dead end,
    /// not exposed), and nothing is written or served until the copies are
    /// synced. `None`: the Phase 1 paths, unchanged.
    instances: Option<Arc<instances::OpenClawInstances>>,
    /// Serialises the live checks running tasks' polls start
    /// ([`Self::live_refusal`]), so several tasks run one check.
    live_lock: tokio::sync::Mutex<()>,
    up: Mutex<Up>,
    /// Peers whose token OpenClaw has been seen to accept.
    confirmed: Mutex<HashSet<String>>,
    /// How many journaled sessions the live check asked `tools.effective` about in its last run, for the log line of a
    /// slow check ([`Self::check_live`], item F3).
    live_sessions_asked: std::sync::atomic::AtomicUsize,
    /// Followed turns that look ended: since when, and for how many polls.
    ended: Mutex<HashMap<String, (tokio::time::Instant, u32)>>,
    /// Mode 2: whether any shared-agent session has reported its model in
    /// `chat.history`, and whether the connector warned that none has.
    session_model_seen: std::sync::atomic::AtomicBool,
    session_model_warned: std::sync::atomic::AtomicBool,
    /// The heartbeat warning printed for this start (#183), if any: printed
    /// once, the first time the live config shows heartbeat on for one of
    /// B's own agents.
    heartbeat_warned: Mutex<Option<String>>,
    /// [`Self::start`] left the pre-write check and the template write to
    /// [`Self::finish_deferred`]: the gateway's version was not known.
    deferred: std::sync::atomic::AtomicBool,
    /// Mode 3: the slot pool, when configured.
    slots: Option<slots::SlotPool>,
    /// The last `subscription_login_warning` check (#525), once the start
    /// check ran: the live-check tick checks again and logs a change.
    subscription_seen: Arc<Mutex<Option<crate::runtime::subscription::Detection>>>,
}

impl std::fmt::Debug for OpenClawAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenClawAdapter")
            .field("gateway_url", &self.cfg.gateway_url)
            .field("agent_id", &self.cfg.agent_id)
            .finish_non_exhaustive()
    }
}

impl OpenClawAdapter {
    /// Write the shared agent's config to the template (when it is not
    /// already exactly that), verify it with the lockdown, and build the
    /// adapter. Batonly peers already in the config keep their tokens.
    ///
    /// # Errors
    ///
    /// [`TemplateError`] if the settings are unusable, the config cannot be
    /// written, or the lockdown refuses what OpenClaw then runs. The
    /// connector must not serve the agent then. A gateway that does not
    /// answer (down, still starting, hung) is not an error: the live check
    /// is left due, and [`Self::readiness`] reports the gateway unavailable
    /// until it passes. With a 2026.11.5+ CLI and a gateway that has not
    /// reported its version, the heartbeat rules are not known yet, so the
    /// pre-write check and the write wait too: the first
    /// [`Self::readiness`] that gets the gateway's version does them
    /// (nothing is ever written under the 2026.11.5 rules before that).
    pub fn start(cfg: OpenClawConfig, control: Arc<dyn OpenClawControl>) -> StartFuture {
        // Boxed (an `async fn` here would be near the `large_futures` limit
        // for every caller that holds the future across its own awaits).
        Box::pin(Self::start_inner(cfg, control, None))
    }

    /// [`Self::start`] for a connector that serves per-requester copies
    /// (12c 6a2 B2): the template, the lockdown checks and the live check
    /// then include the copies of `instances` (built over the same `config`
    /// file and agent, with the config lock this adapter will share). The
    /// shared agent's entry is still written, in its Phase 1 shape, but
    /// stays unreachable: no peer, both channel-wide `a2a` bindings routed
    /// to the dead end `rh-none`, and it is not in `exposeAgents`. **Nothing
    /// is written or served until [`instances::OpenClawInstances::sync_all`]
    /// has succeeded as a whole** (readiness reports the copies not taken in
    /// yet), so the config is never between the shared template and the
    /// copies', and a write never overwrites a copy the connector does not
    /// know yet.
    ///
    /// # Errors
    ///
    /// As [`Self::start`]; also [`TemplateError::Input`] when `instances` was
    /// built for another agent or config file.
    pub fn start_with_instances(
        cfg: OpenClawConfig,
        control: Arc<dyn OpenClawControl>,
        instances: Arc<instances::OpenClawInstances>,
    ) -> StartFuture {
        Box::pin(Self::start_inner(cfg, control, Some(instances)))
    }

    #[allow(clippy::too_many_lines)] // the checks before a write, in order
    async fn start_inner(
        cfg: OpenClawConfig,
        control: Arc<dyn OpenClawControl>,
        instances: Option<Arc<instances::OpenClawInstances>>,
    ) -> Result<Self, TemplateError> {
        cfg.validate()?;
        let ws = cfg.prepare_workspace()?;
        let workspace = ws.to_string_lossy().into_owned();
        let journal =
            Journal::open(&cfg.journal_path).map_err(|e| TemplateError::Input(e.to_string()))?;
        let current = read_config(&cfg.config_path)?;
        // Every A2A peer reaches the shared agent: refuse to start next to
        // peers the connector did not create, rather than delete them.
        let foreign = if instances.is_some() {
            shared_config::foreign_peers_beside_copies(&current.1)
        } else {
            shared_config::foreign_peers(&current.1)
        };
        if !foreign.is_empty() {
            return Err(TemplateError::Input(format!(
                "channels.a2a has peers Batonly did not create ({}); remove them or move them to another OpenClaw instance",
                foreign.join(", ")
            )));
        }
        // The installed version, also when no peer (and so no Agent Card)
        // exists yet, and the running gateway's when it answers: they
        // decide the heartbeat rules (OpenClaw 2026.11.5 retired heartbeat).
        let version = control
            .version()
            .await
            .map_err(|e| TemplateError::Input(e.to_string()))?;
        if parse_version(&version).is_none_or(|v| v < MIN_VERSION) {
            return Err(TemplateError::Input(format!(
                "OpenClaw {version} is older than {}.{}.{}",
                MIN_VERSION.0, MIN_VERSION.1, MIN_VERSION.2
            )));
        }
        // A gateway that does not answer, or names no version, is unknown:
        // nothing is written (not the template, not a peer token) until it
        // names one (`finish_deferred`), so its release is checked first and
        // decides the heartbeat rules the write is checked under.
        let gateway_version = named_gateway_version(control.as_ref()).await;
        // With copies, also until they are synced (`finish_deferred`).
        let deferred =
            gateway_version.is_none() || instances.as_ref().is_some_and(|i| !i.is_synced());
        // Only reviewed releases, before anything is written (the opt-in
        // serves others, with a warning).
        // A hook refusal from before a connector restart still stands.
        let mut up = Up::with_hook_refusal(&cfg.journal_path);
        #[cfg(feature = "test-util")]
        {
            up.serve_refused_for_contract = cfg.contract_serve_refused_version;
        }
        let both = [Some(version.as_str()), gateway_version.as_deref()];
        up.review_versions(cfg.allow_unreviewed_version, &both)?;
        let up = Up {
            version: Some(version.clone()),
            cli_version: Some(version),
            gateway_version,
            ..up
        };
        let pool = match &cfg.mode3_slots {
            Some(sc) => Some(slots::SlotPool::new(sc, &current.1, cfg.mode2.as_ref())?),
            None => None,
        };
        // The copies and the adapter read one slot set and one heartbeat
        // era (B2-02): the slots decide `exposeAgents`, which the sync and
        // the adapter's checks both expect; the era is set from here.
        if let Some(i) = &instances {
            if !i.is_for(
                &cfg.agent_id,
                &cfg.config_path,
                pool.as_ref().map(slots::SlotPool::template).as_ref(),
            ) {
                return Err(TemplateError::Input(
                    "the copies were set up for another agent, config file or Mode 3 slot set than the adapter's".into(),
                ));
            }
            i.set_era(heartbeat_era(&up));
            i.set_tools_profile(tools_profile_rule(&up));
        }
        // Before any write: B's heartbeat settings must not enrol the
        // shared agent (nor a slot) once its entry exists (#183).
        if !deferred {
            shared_config::check_heartbeat_before_write(
                &current.1,
                &cfg.agent_id,
                heartbeat_era(&up),
            )?;
            if let Some(p) = &pool {
                slots::check_heartbeat_before_write(
                    &current.1,
                    &cfg.agent_id,
                    p.ids(),
                    heartbeat_era(&up),
                )?;
            }
            if let Some(i) = &instances {
                instances::check_heartbeat_before_write(
                    &current.1,
                    &cfg.agent_id,
                    &i.template(),
                    heartbeat_era(&up),
                )?;
            }
        }
        // The shared entry of a `per_requester` agent has no peer: any
        // requester peer of an earlier run is dropped by the template write.
        let peers = if instances.is_some() {
            BTreeMap::new()
        } else {
            shared_config::batonly_peers(&current.1)
        };
        let budget = (cfg.rate_limit_per_minute - cfg.rate_headroom) as usize;
        let me = Self {
            http: HttpClient::new(cfg.request_timeout, OPENCLAW_BODY_CAP + 64 * 1024),
            limiter: PeerLimiter::new(budget, cfg.max_rate_wait),
            backoff: PollBackoff::new(cfg.poll_initial, cfg.poll_max),
            follow_backoff: PollBackoff::new(cfg.follow_poll, cfg.follow_poll * 6),
            journal,
            workspace,
            peers: Mutex::new(peers),
            pending: Mutex::new(None),
            config_lock: instances
                .as_ref()
                .map_or_else(Arc::default, |i| i.config_lock()),
            instances,
            live_lock: tokio::sync::Mutex::new(()),
            up: Mutex::new(up),
            confirmed: Mutex::new(HashSet::new()),
            live_sessions_asked: std::sync::atomic::AtomicUsize::new(0),
            ended: Mutex::new(HashMap::new()),
            session_model_seen: std::sync::atomic::AtomicBool::new(false),
            session_model_warned: std::sync::atomic::AtomicBool::new(false),
            heartbeat_warned: Mutex::new(None),
            deferred: std::sync::atomic::AtomicBool::new(deferred),
            slots: pool,
            subscription_seen: Arc::new(Mutex::new(None)),
            control,
            cfg,
        };
        if deferred {
            batonly_core::elog!(
                "batonly-connector: the shared agent's entry is written once OpenClaw's gateway reports its version{}",
                if me.instances.is_some() {
                    " and the per-requester copies are synced"
                } else {
                    ""
                }
            );
            return Ok(me);
        }
        let peers = me.peers_snapshot();
        {
            // With copies the check and the write take the config lock the
            // copies' writes take (one state), and the sync flag is read
            // under it: a whole sync that failed meanwhile defers the start
            // (B2-04).
            let lock = Arc::clone(&me.config_lock);
            let _one_state = if me.instances.is_some() {
                Some(lock.lock().await)
            } else {
                None
            };
            if me.instances.as_ref().is_some_and(|i| !i.is_synced()) {
                me.deferred.store(true, std::sync::atomic::Ordering::SeqCst);
                batonly_core::elog!(
                    "batonly-connector: the copies' sync failed meanwhile; the shared agent's entry is written once it has succeeded"
                );
                return Ok(me);
            }
            if me.verify_with_blocking(&peers).await.is_err() || me.a2a_allow_due() {
                me.write_template(&peers).await?;
            }
            me.verify_with_blocking(&peers).await?;
        }
        me.warn_channel_spellings();
        match me.verify_live(&peers).await {
            Ok(()) => lock(&me.up).live_ok_at = Some(tokio::time::Instant::now()),
            Err(LiveError::Refused(e)) => return Err(e),
            // The gateway did not answer (down, still starting, hung): not a
            // refusal. The live check stays due, so `readiness` reports the
            // gateway unavailable (not a lockdown refusal) and repeats the
            // check until it passes; the connector waits for that within its
            // readiness window and serves nothing before.
            Err(LiveError::Unreachable(why)) => batonly_core::elog!(
                "batonly-connector: OpenClaw gateway unreachable ({why}); its live config is checked again while waiting for it"
            ),
        }
        Ok(me)
    }

    /// #525: on the live-check tick, once the start check ran, check the
    /// shared agent's model logins again and log only what changed
    /// ([`crate::runtime::subscription::change_lines`]: logins found or
    /// gone, "not checked" reasons that came or went), since B may log in
    /// or switch models while the connector runs.
    async fn recheck_subscription(&self) {
        let Some(before) = lock(&self.subscription_seen).clone() else {
            return;
        };
        let Some(check) = self.subscription_check() else {
            return;
        };
        let Ok(now) = tokio::task::spawn_blocking(check).await else {
            return;
        };
        for l in crate::runtime::subscription::change_lines(&before, &now) {
            batonly_core::elog!("{l}");
        }
    }

    /// Check what the gateway runs, not only the file: the live config's
    /// shared entry, `channels.a2a` (tokens are redacted there, so only their
    /// presence is compared) and routing, and that every tool in the live
    /// catalog is denied by name or on the reviewed allowlist.
    ///
    /// A gateway call that got no answer is [`LiveError::Unreachable`];
    /// see [`LiveError`] for the split.
    async fn verify_live(&self, peers: &BTreeMap<String, String>) -> Result<(), LiveError> {
        // Both versions again: the gateway may have restarted on another
        // release, and the CLI been upgraded in place (one `--version` run).
        // One `status` answer for the whole check: the version and the pid.
        let status = self
            .control
            .gateway_status()
            .await
            .map_err(|e| LiveError::call("gateway status", &e))?;
        let gateway_version = status.version;
        // The CLI not answering `--version` (a slow or busy machine, an
        // upgrade under way) is transient, never a refusal.
        let cli_version = self
            .control
            .version()
            .await
            .map_err(|e| LiveError::Unreachable(format!("CLI version: {e}")))?;
        {
            let mut up = lock(&self.up);
            // An upgrade in place (the CLI, or the gateway restarted on a
            // new release) leaves the reviewed range here.
            let both = [Some(cli_version.as_str()), gateway_version.as_deref()];
            up.review_versions(self.cfg.allow_unreviewed_version, &both)?;
            // A gateway naming no version can't be reviewed at all.
            if gateway_version.is_none() {
                up.review_unnamed_gateway(self.cfg.allow_unreviewed_version)?;
            }
            up.gateway_version = gateway_version;
            up.cli_version = Some(cli_version);
        }
        // The versions changed: the copies read the same rules (B3A-03).
        self.share_era();
        let era = self.heartbeat_era();
        // With copies, the template and the gateway's config are read in one
        // state (the copies' writes hold the same lock), and the copies'
        // part is checked exactly, then taken out.
        let live = if self.instances.is_some() {
            Box::pin(self.live_config_without_copies()).await?
        } else {
            self.control
                .live_config()
                .await
                .map_err(|e| LiveError::call("live config", &e))?
        };
        let live = self.check_live_slots(live, era, status.pid)?;
        self.check_live_port(&live)?;
        let id = &self.cfg.agent_id;
        // C103: with the same copy of B's default agent's model as the
        // write, read from the same live config.
        let want_entry = shared_config::shared_entry_for(
            &live,
            id,
            &self.workspace,
            self.cfg.mode2.as_ref(),
            &self.cfg.skill_names(),
        );
        let live_entry = live.pointer(&format!("/agents/entries/{id}"));
        if live_entry != Some(&want_entry) {
            // Name the field: OpenClaw may normalise what it was given (a
            // Mode 2 `model` without its empty `fallbacks`, say).
            return Err(LiveError::mismatch(format!(
                "the gateway runs agents.entries.{id} other than the template ({})",
                shared_config::differing_fields(&want_entry, live_entry)
            )));
        }
        let want = without_tokens(&shared_config::a2a_channel(id, peers));
        if live.pointer("/channels/a2a").map(without_tokens) != Some(want) {
            return Err(LiveError::mismatch(
                "the gateway runs channels.a2a other than the template".into(),
            ));
        }
        shared_config::check_routes(&live, id)?;
        if let Some(p) = crate::lockdown::openclaw_live_dreaming_problem(&live) {
            return Err(LiveError::mismatch(p));
        }
        // C70: B's global tool profile only on a reviewed release, by the
        // versions just read.
        if let Some(p) =
            crate::lockdown::openclaw_live_global_profile_problem(&live, self.tools_profile_rule())
        {
            return Err(LiveError::mismatch(p));
        }
        shared_config::check_heartbeat(&live, id, era)?;
        self.warn_heartbeat(&live, era);
        // The sessions this check asks about, read side by side, each once (`live_sessions`).
        let reads = live_sessions::LiveReads::new();
        // Mode 2: the gateway's proxy provider, its key aside (OpenClaw
        // redacts it in the live config).
        if let Some(e) = &self.cfg.mode2 {
            let live_provider = live
                .pointer(&format!(
                    "/models/providers/{}",
                    shared_config::PROXY_PROVIDER
                ))
                .map(shared_config::live_provider_view);
            let want = shared_config::live_provider_view(&shared_config::proxy_provider(e));
            if live_provider.as_ref() != Some(&want) {
                return Err(LiveError::mismatch(format!(
                    "the gateway runs models.providers.{} other than the Mode 2 proxy ({})",
                    shared_config::PROXY_PROVIDER,
                    shared_config::differing_fields(&want, live_provider.as_ref())
                )));
            }
            self.check_session_models(e, &reads).await?;
        }
        shared_config::check_proxy_refs(&live, id)?;
        self.check_jobs_and_hooks(&live, status.pid).await?;
        self.check_live_skills(id).await?;
        self.check_live_tools(id, &reads).await
    }

    /// OC-07: the gateway that answers must say it listens on
    /// `gateway_url`'s port. A live config that names another
    /// `gateway.port` (or one that is not a port) is refused, so the
    /// connector never checks one gateway and sends tasks to another
    /// listener. One that names none (the port then comes from
    /// `$OPENCLAW_GATEWAY_PORT`, a profile or OpenClaw's default) is not
    /// compared.
    fn check_live_port(&self, live: &Value) -> Result<(), LiveError> {
        let Some(named) = live.pointer("/gateway/port") else {
            return Ok(());
        };
        let want = url_port(&self.cfg.gateway_url);
        if named
            .as_u64()
            .is_some_and(|p| Some(p) == want.map(u64::from))
        {
            return Ok(());
        }
        Err(LiveError::mismatch(format!(
            "the gateway's gateway.port ({named}) is not gateway_url's port ({}); set gateway_url to the port the gateway listens on",
            want.map_or_else(|| "none".to_owned(), |p| p.to_string())
        )))
    }

    /// The skills the gateway gives the shared agent's model are exactly
    /// the approved ones, each from its copy in the shared workspace
    /// (`skills.status`, [`model_visible_skills`]): no other skill is
    /// visible, and a skill of the same name elsewhere never stands in for
    /// an approved one.
    async fn check_live_skills(&self, id: &str) -> Result<(), LiveError> {
        let status = self
            .control
            .skills_status(id)
            .await
            .map_err(|e| LiveError::call("skills.status", &e))?;
        let visible = model_visible_skills(&status).map_err(LiveError::mismatch)?;
        let names: Vec<&str> = self
            .cfg
            .shared_skills
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        let problems = skill_catalog_problems(
            &visible,
            &names,
            &crate::shared_skills::openclaw_skills_dir(Path::new(&self.workspace)),
        );
        if problems.is_empty() {
            return Ok(());
        }
        Err(LiveError::mismatch(format!(
            "{OPENCLAW_SKILLS_NOT_APPROVED} (skills={}): the shared agent's skills are not exactly the approved copies in its workspace",
            problems.join(",")
        )))
    }

    /// The live tool review: every tool OpenClaw offers is one Batonly
    /// reviewed, and a peer session is left nothing beyond the allowlist.
    async fn check_live_tools(
        &self,
        id: &str,
        reads: &live_sessions::LiveReads,
    ) -> Result<(), LiveError> {
        let catalog = self
            .control
            .tools_catalog(id)
            .await
            .map_err(|e| LiveError::call("tools catalog", &e))?;
        let tools = catalog_tools(&catalog);
        if tools.is_empty() {
            return Err(LiveError::mismatch(
                "tools.catalog listed no tools (cannot review)".into(),
            ));
        }
        let unreviewed = unreviewed_tools(&tools, &shared_config::deny_list());
        if !unreviewed.is_empty() {
            return Err(LiveError::mismatch(format!(
                "OpenClaw offers tools Batonly has not reviewed ({}); disable their plugins or update Batonly",
                unreviewed.join(", ")
            )));
        }
        // What the policy actually leaves a peer session: nothing beyond the
        // allowlist (which is empty). Needs a session; the newest one the
        // adapter sent to stands for all (they share the agent's policy).
        if let Some(eff) = self.effective_for_some_session(reads).await? {
            let extra = self
                .extra_peer_tools(&eff)
                .map_err(TemplateError::Mismatch)?;
            if !extra.is_empty() {
                return Err(LiveError::mismatch(format!(
                    "OpenClaw leaves the shared agent tools ({})",
                    extra.join(", ")
                )));
            }
        }
        Ok(())
    }

    /// Mode 3's part of the live check: a new gateway process (its `pid`,
    /// from this check's `status` answer) opens the slots' recovery window;
    /// the slots must be exactly as the pool holds them. Returns the live
    /// config without the slot parts, for the Phase 1 checks.
    fn check_live_slots(
        &self,
        live: Value,
        era: HeartbeatEra,
        pid: Option<u64>,
    ) -> Result<Value, LiveError> {
        let Some(p) = &self.slots else {
            return Ok(live);
        };
        if let Some(pid) = pid {
            p.observe_gateway(pid);
        }
        let t = p.template();
        slots::check_slots(&live, &self.cfg.agent_id, &t, era, true)?;
        Ok(slots::strip_slots(&live, &t))
    }

    /// The start of every session key of the shared agent
    /// ([`session_key`]). The journal also holds the sessions of Mode 3
    /// slots ([`slot_turns::SlotTurns`]), which run another model and have
    /// other tools by design: the shared agent's live checks never read
    /// those as its own.
    fn own_session_prefix(&self) -> String {
        format!("agent:{}:a2a:", self.cfg.agent_id)
    }

    /// Mode 2: the model the shared agent's recent sessions run, from
    /// `chat.history`'s `sessionInfo.modelProvider` / `model`, must be the
    /// proxy's. A session moved to another model (a `/model` directive, the
    /// picker or `sessions.patch`) would call B's own model, uncapped, so
    /// the adapter stops serving. Sessions OpenClaw does not know, or that
    /// report no model yet, are skipped.
    async fn check_session_models(
        &self,
        e: &crate::mode2::ProxyEndpoint,
        reads: &live_sessions::LiveReads,
    ) -> Result<(), LiveError> {
        use std::sync::atomic::Ordering::Relaxed;
        let mut known = false;
        let keys = self
            .journal
            .accepted_sessions(&self.own_session_prefix(), EFFECTIVE_SESSION_TRIES);
        // Asked side by side, decided in the sessions' order: the first that decides still decides.
        let histories = reads
            .ask_in_order(
                &keys,
                |k: String| async move { reads.history(&*self.control, &k).await },
                |r| matches!(r, Err(AdapterError::RateLimited)),
            )
            .await;
        for h in histories {
            let h = match h {
                Ok(Some(h)) => h,
                Ok(None) => continue,
                Err(err) => return Err(LiveError::call("live sessions", &err)),
            };
            known = true;
            let info = &h["sessionInfo"];
            let Some(provider) = info.get("modelProvider").and_then(Value::as_str) else {
                continue;
            };
            self.session_model_seen.store(true, Relaxed);
            let model = info
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if provider != shared_config::PROXY_PROVIDER || model != e.model {
                return Err(LiveError::mismatch(format!(
                    "a shared-agent session runs model {provider}/{model}, not the Mode 2 proxy's {}; it was switched at runtime (a /model directive, the model picker or sessions.patch)",
                    shared_config::proxy_model_ref(e)
                )));
            }
        }
        // Sessions exist but none has ever said which model it runs: the
        // check above is a no-op, so say so once.
        if known
            && !self.session_model_seen.load(Relaxed)
            && !self.session_model_warned.swap(true, Relaxed)
        {
            batonly_core::elog!(
                "batonly-connector: warning: no shared-agent session reports its model (chat.history sessionInfo.modelProvider), so a model switched off the Mode 2 proxy at runtime cannot be detected"
            );
        }
        Ok(())
    }

    /// Print [`shared_config::heartbeat_warning`] for the live config, once
    /// per start, on stderr only: it is B's business, never sent to a peer.
    /// B's own agents are left as they are.
    fn warn_heartbeat(&self, live: &Value, era: HeartbeatEra) {
        let mut warned = lock(&self.heartbeat_warned);
        if warned.is_none()
            && let Some(w) = shared_config::heartbeat_warning(live, &self.cfg.agent_id, era)
        {
            batonly_core::elog!("batonly-connector: warning: {w}");
            *warned = Some(w);
        }
    }

    /// The heartbeat warning printed since this adapter started (#183), if
    /// any.
    #[must_use]
    pub fn heartbeat_warning(&self) -> Option<String> {
        lock(&self.heartbeat_warned).clone()
    }

    /// Mode 2: whether the connector warned that no shared-agent session
    /// reports its model, so runtime model switches go undetected (stays
    /// set once warned, until a session reports one).
    #[must_use]
    pub fn session_model_unverified(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        self.session_model_warned.load(Relaxed) && !self.session_model_seen.load(Relaxed)
    }

    /// `tools.effective` for the newest session OpenClaw accepted a task in
    /// (one with a task ID), falling back to older ones when OpenClaw does
    /// not know a session; `None` when no session is usable (before the
    /// first task). One unknown key never keeps the adapter unavailable.
    ///
    /// OC-06: OpenClaw answers an unknown key with the generic
    /// `INVALID_REQUEST`, which a malformed call gets too. That code moves
    /// on only once `chat.history` confirms OpenClaw has no such session;
    /// for a session it knows, it is a refusal, so a call the gateway no
    /// longer accepts never turns the check off.
    async fn effective_for_some_session(
        &self,
        reads: &live_sessions::LiveReads,
    ) -> Result<Option<Value>, LiveError> {
        let keys = self
            .journal
            .accepted_sessions(&self.own_session_prefix(), EFFECTIVE_SESSION_TRIES);
        self.live_sessions_asked
            .store(keys.len(), std::sync::atomic::Ordering::Relaxed);
        // Every session is asked side by side (item #1811), each at most once in this check; what is decided
        // from the answers is decided in the sessions' order below, as when they were asked one after another:
        // the first session that answers stands, and nothing a later one says matters then. A rate-limited
        // ask is asked again alone, only that ask (`tools.effective` or the `chat_history` after it).
        let effective = reads
            .ask_in_order(
                &keys,
                |k: String| async move { self.control.tools_effective(&k).await },
                |r: &Result<Value, AdapterError>| matches!(r, Err(AdapterError::RateLimited)),
            )
            .await;
        // `INVALID_REQUEST` is told from an unknown session by the session's history: asked for those only.
        let needs_history: Vec<String> = keys
            .iter()
            .zip(&effective)
            .filter(|(_, r)| matches!(r, Err(e) if is_invalid_request(e) && !is_unknown_session(e)))
            .map(|(k, _)| k.clone())
            .collect();
        let histories = reads
            .ask_in_order(
                &needs_history,
                |k: String| async move { reads.history(&*self.control, &k).await },
                |r: &Result<Option<Value>, AdapterError>| {
                    matches!(r, Err(AdapterError::RateLimited))
                },
            )
            .await;
        let mut history_of: std::collections::HashMap<&str, Result<Option<Value>, AdapterError>> =
            needs_history
                .iter()
                .map(String::as_str)
                .zip(histories)
                .collect();
        for (key, answer) in keys.iter().zip(effective) {
            match answer {
                Ok(v) if v.pointer("/toolAccess/tools").is_some() => return Ok(Some(v)),
                // A known session answering in an unexpected shape: fail
                // closed rather than skip the check.
                Ok(_) => {
                    return Err(LiveError::mismatch(
                        "OpenClaw tools.effective has no toolAccess.tools".into(),
                    ));
                }
                // Only a session OpenClaw does not know moves on.
                Err(e) if is_unknown_session(&e) => {}
                Err(e) if is_invalid_request(&e) => match history_of.remove(key.as_str()) {
                    Some(Ok(None)) => {}
                    Some(Ok(Some(_))) => {
                        return Err(LiveError::mismatch(format!(
                            "OpenClaw refused tools.effective for a session it knows ({e})"
                        )));
                    }
                    Some(Err(h)) => return Err(LiveError::call("live sessions", &h)),
                    // Asked whenever the answer was INVALID_REQUEST: not reached.
                    None => return Err(LiveError::call("tools.effective", &e)),
                },
                Err(e) => return Err(LiveError::call("tools.effective", &e)),
            }
        }
        Ok(None)
    }

    /// The tools an effective-policy answer leaves a peer session beyond
    /// what it may have: nothing beyond the allowlist, and `skills_read`
    /// only for an agent with shared skills (#427).
    fn extra_peer_tools(&self, eff: &Value) -> Result<Vec<String>, String> {
        let available = effective_tools(eff)?;
        let no_skills = self.cfg.shared_skills.is_empty();
        Ok(available
            .into_iter()
            .filter(|t| {
                !peer_may_have(t, self.cfg.lookup.is_some())
                    || (no_skills && t.as_str() == crate::lockdown::OPENCLAW_SKILL_READ_TOOL)
            })
            .collect())
    }

    /// OC-06: `tools.effective` needs a session, so the live check cannot
    /// read what a peer session is left before its first task. Until one
    /// read of this session's own effective tools has succeeded, nothing of
    /// the session is delivered (a status, a result, a file turn's end).
    /// A read that gets no answer, or finds the session unknown, is retried
    /// at [`OpenClawConfig::first_read_retry_ms`] and holds the results; after
    /// [`OpenClawConfig::first_read_hold_ms`] the turn is stopped and fails as
    /// refused. Reads of different sessions queue on the live-check lock, so
    /// no turn passes while another's check is still running.
    async fn first_read_gate(&self, key: &str) -> FirstRead {
        if lock(&self.up).first_read.confirmed.contains(key) {
            return FirstRead::Confirmed;
        }
        let _one = self.live_lock.lock().await;
        let (since, tried) = {
            let mut up = lock(&self.up);
            if up.first_read.confirmed.contains(key) {
                return FirstRead::Confirmed;
            }
            *up.first_read
                .unconfirmed
                .entry(key.to_owned())
                .or_insert((tokio::time::Instant::now(), None))
        };
        if tried.is_some_and(|t| {
            t.elapsed() < Duration::from_millis(self.cfg.first_read_retry_ms.into())
        }) {
            return self.first_read_waits(key, since);
        }
        lock(&self.up)
            .first_read
            .unconfirmed
            .insert(key.to_owned(), (since, Some(tokio::time::Instant::now())));
        match self.control.tools_effective(key).await {
            Ok(v) if v.pointer("/toolAccess/tools").is_some() => match self.extra_peer_tools(&v) {
                Ok(extra) if extra.is_empty() => {
                    let mut up = lock(&self.up);
                    up.first_read.unconfirmed.remove(key);
                    if up.first_read.confirmed.len() >= CONFIRMED_SESSIONS_MAX {
                        up.first_read.confirmed.clear();
                    }
                    up.first_read.confirmed.insert(key.to_owned());
                    FirstRead::Confirmed
                }
                Ok(extra) => self.first_read_refused(
                    key,
                    format!("OpenClaw leaves the session tools ({})", extra.join(", ")),
                ),
                Err(e) => self.first_read_refused(key, e),
            },
            Ok(_) => self.first_read_refused(
                key,
                "OpenClaw tools.effective has no toolAccess.tools".into(),
            ),
            // Unknown to OpenClaw yet, or no answer: hold, bounded.
            Err(_) => self.first_read_waits(key, since),
        }
    }

    fn first_read_waits(&self, key: &str, since: tokio::time::Instant) -> FirstRead {
        if since.elapsed() >= Duration::from_millis(self.cfg.first_read_hold_ms.into()) {
            return self.first_read_refused(
                key,
                format!(
                    "no read of the session's effective tools within {} s",
                    self.cfg.first_read_hold_ms.div_ceil(1000)
                ),
            );
        }
        FirstRead::Hold
    }

    fn first_read_refused(&self, key: &str, why: String) -> FirstRead {
        lock(&self.up).first_read.unconfirmed.remove(key);
        batonly_core::elog!(
            "batonly-connector: warning: OpenClaw session {key}: {why}; its turn is stopped and the task fails"
        );
        FirstRead::Refused(why)
    }

    fn peers_snapshot(&self) -> BTreeMap<String, String> {
        self.peers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// What [`Self::start`] left undone for a gateway that had not named
    /// its version (it did not answer `status`, or answered without one):
    /// once it names one, the review of that release (a refusal, with the
    /// lockdown prefix, unless it is a reviewed one or B opted in), the
    /// pre-write heartbeat check, and the template write (the shared
    /// entry, the peers, the agent-to-agent list) under the rules its
    /// version selects. Until it names one, nothing is written and the
    /// gateway is reported unavailable (not a refusal), so the connector
    /// keeps waiting. `Err` is the readiness to report.
    async fn finish_deferred(&self) -> Result<(), Readiness> {
        use std::sync::atomic::Ordering;
        if !self.deferred.load(Ordering::SeqCst) {
            return Ok(());
        }
        // The CLI call before the lock; the flag again under it.
        let version = self.control.gateway_version().await.map_err(|e| {
            Readiness::Unavailable(format!(
                "{} (gateway version: {e}); the shared agent's entry is written once it answers",
                crate::runtime::GATEWAY_UNREACHABLE
            ))
        })?;
        // A gateway that names no version leaves the rules unknown: keep
        // waiting, write nothing. Any version it names is known: a release
        // of 2026.11.5 or later selects those rules, anything else (a
        // pre-release included) the 2026.11.3 ones, which refuse a
        // 2026.11.5 write before it happens or in the lockdown after.
        let Some(version) = version.filter(|v| !v.trim().is_empty()) else {
            return Err(Readiness::Unavailable(
                "OpenClaw gateway reports no version; the shared agent's entry is written once it does".to_owned(),
            ));
        };
        let _guard = self.config_lock.lock().await;
        if !self.deferred.load(Ordering::SeqCst) {
            return Ok(());
        }
        let refused = |e: TemplateError| {
            Readiness::Unavailable(format!("{}{e}", crate::runtime::LOCKDOWN_PREFIX))
        };
        // The version first, and the copies' rules from it (item 963):
        // copies that could not be synced while the version was unknown are
        // synced again by the daemon's start, which then judges with these.
        {
            let mut up = lock(&self.up);
            up.review_versions(self.cfg.allow_unreviewed_version, &[Some(&version)])
                .map_err(refused)?;
            up.gateway_version = Some(version);
        }
        self.share_era();
        // The sync flag again, under the lock (B2-04).
        if self.instances.as_ref().is_some_and(|i| !i.is_synced()) {
            return Err(Readiness::Unavailable(NOT_SYNCED.to_owned()));
        }
        let (_, current) = read_config(&self.cfg.config_path).map_err(refused)?;
        shared_config::check_heartbeat_before_write(
            &current,
            &self.cfg.agent_id,
            self.heartbeat_era(),
        )
        .map_err(refused)?;
        if let Some(p) = &self.slots {
            slots::check_heartbeat_before_write(
                &current,
                &self.cfg.agent_id,
                p.ids(),
                self.heartbeat_era(),
            )
            .map_err(refused)?;
        }
        if let Some(i) = &self.instances {
            instances::check_heartbeat_before_write(
                &current,
                &self.cfg.agent_id,
                &i.template(),
                self.heartbeat_era(),
            )
            .map_err(refused)?;
        }
        let peers = self.peers_snapshot();
        if self.verify_with_blocking(&peers).await.is_err() || self.a2a_allow_due() {
            Box::pin(self.write_template(&peers))
                .await
                .map_err(refused)?;
        }
        self.deferred.store(false, Ordering::SeqCst);
        Ok(())
    }

    /// No automation runs as the shared agent or another of Batonly's
    /// agents, or in their sessions, and no enabled internal hook that does not come with OpenClaw is present
    /// (refusals: OpenClaw keeps jobs and hook installs in its state, not
    /// the config). `pid` is the gateway's, from this check's `status`.
    async fn check_jobs_and_hooks(&self, live: &Value, pid: Option<u64>) -> Result<(), LiveError> {
        let id = &self.cfg.agent_id;
        // And B's other agents never reach the shared agent's sessions:
        // the list the gateway runs is set, and admits none of Batonly's
        // agents (the lockdown's check of the file, on the live list).
        if let Some(p) = crate::lockdown::openclaw_a2a_problem(live) {
            return Err(LiveError::mismatch(p));
        }
        if let Some(p) = crate::lockdown::openclaw_a2a_admits_problem(live, id) {
            return Err(LiveError::mismatch(format!("the gateway runs {p}")));
        }
        let jobs = self
            .control
            .cron_list()
            .await
            .map_err(|e| LiveError::call("cron.list", &e))?;
        let mine = jobs_for_batonly_agents(&jobs, id).map_err(LiveError::mismatch)?;
        if !mine.is_empty() {
            return Err(LiveError::mismatch(format!(
                "{OPENCLAW_CRON_TARGETS_SHARED_AGENT} (agent={id}, jobs={}): OpenClaw has automations that run as the shared agent or another of Batonly's agents (IDs starting rh-, mode3); remove them or give them one of your own agents",
                mine.join(",")
            )));
        }
        self.check_hooks(live, pid).await
    }

    /// No plugin that does not come with OpenClaw, enabled or loaded
    /// (`plugins.list`, [`foreign_plugins`]; openclaw-NEW-1), and no enabled
    /// internal hook that does not come with OpenClaw, for any
    /// agent: `hooks.status` per agent in the live config (the shared one
    /// included; the hooks found depend on the agent's workspace), merged.
    /// A plugin removed from the index may stay loaded in the running
    /// gateway as a pack does, so both share the restart rule below.
    /// `hooks.status` reads the disk, not what the gateway loaded, so after
    /// a refusal the packs must be seen gone and then the gateway seen to
    /// have restarted ([`HookRefusal`]: its pid, known when they were seen
    /// gone and now (`pid`, from this check's `status`), must differ). The
    /// refusal is kept on disk, so it outlives a connector restart.
    async fn check_hooks(&self, live: &Value, pid: Option<u64>) -> Result<(), LiveError> {
        let mut agents: Vec<String> = live
            .pointer("/agents/entries")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(name, _)| openclaw_agent_id(name))
            .collect();
        agents.push(openclaw_agent_id(&self.cfg.agent_id));
        agents.sort();
        agents.dedup();
        // Third-party plugins first (openclaw-NEW-1): one list for the
        // gateway.
        let plugins = self
            .control
            .plugins_list()
            .await
            .map_err(|e| LiveError::call("plugins.list", &e))?;
        let (plugin_ids, origins) = foreign_plugins(&plugins).map_err(LiveError::mismatch)?;
        let mut names = std::collections::BTreeSet::new();
        let mut sources = std::collections::BTreeSet::new();
        for a in &agents {
            let status = self
                .control
                .hooks_status(a)
                .await
                .map_err(|e| LiveError::call(&format!("hooks.status ({a})"), &e))?;
            let (n, s) = foreign_hooks(&status).map_err(LiveError::mismatch)?;
            names.extend(n);
            sources.extend(s);
        }
        if !names.is_empty() || !plugin_ids.is_empty() {
            // The pid after the packs were seen, not the one from before:
            // a gateway that restarted in between loaded them too. A
            // failed call leaves it unknown, which never counts as a
            // restart.
            let now = self.control.gateway_pid().await.ok().flatten();
            self.set_hook_refusal(Some(HookRefusal::packs_seen(now)));
            let mut why = Vec::new();
            if !plugin_ids.is_empty() {
                why.push(format!(
                    "{OPENCLAW_PLUGINS_INSTALLED} (plugins={}, origin={}): OpenClaw has plugins that do not come with it, enabled or loaded; a plugin's hooks run on the shared agent's turns too (requesters' messages and replies); uninstall them (`openclaw plugins uninstall <id>`) or run the shared agent on its own OpenClaw gateway. Once the connector has seen them gone, it asks for one restart of the OpenClaw gateway",
                    plugin_ids.join(","),
                    origins.join(",")
                ));
            }
            if !names.is_empty() {
                why.push(format!(
                    "{OPENCLAW_HOOK_PACKS_INSTALLED} (hooks={}, source={}): OpenClaw has internal hooks that do not come with it, which run on the shared agent's events too (requesters' turns); remove or move these hook packs (out of OpenClaw's hooks directories, or to another OpenClaw instance). Once the connector has seen them gone, it asks for one restart of the OpenClaw gateway",
                    names.into_iter().collect::<Vec<_>>().join(","),
                    sources.into_iter().collect::<Vec<_>>().join(",")
                ));
            }
            return Err(LiveError::mismatch(why.join("; ")));
        }
        let (then, loaded) = {
            let up = lock(&self.up);
            (up.hook_refusal, up.hook_refusal_loaded)
        };
        let Some(then) = then else {
            return Ok(());
        };
        // Gone from the disk, maybe not from the running gateway: it loads
        // hooks at start.
        let (next, now) = if then.clean_seen {
            (then.later_clean(pid), pid)
        } else {
            // Seen gone for the first time. The gateway running now (asked
            // after the clean answers, like the pid of a refusal) may have
            // started while the packs were still there, whatever pid the
            // record holds: it has to restart once more.
            let now = self.control.gateway_pid().await.ok().flatten();
            (Some(then.first_clean(now)), now)
        };
        let Some(next) = next else {
            self.set_hook_refusal(None);
            return Ok(());
        };
        self.set_hook_refusal(Some(next.after_connector_restart(loaded, now)));
        Err(LiveError::mismatch(restart_once_more()))
    }

    /// Record (or with `None` lift) the standing hook refusal, in memory
    /// and on disk. A record that can't be written still holds for this
    /// run; one that can't be removed stands again at the next start.
    fn set_hook_refusal(&self, refusal: Option<HookRefusal>) {
        let path = hook_refusal_path(&self.cfg.journal_path);
        let mut up = lock(&self.up);
        if up.hook_refusal == refusal {
            return;
        }
        up.hook_refusal = refusal;
        if refusal.is_none() {
            up.hook_refusal_loaded = None;
        }
        let written = match refusal {
            Some(r) => r.store(&path),
            None => HookRefusal::clear(&path),
        };
        if let Err(e) = written {
            batonly_core::elog!(
                "batonly-connector: warning: could not update the hook refusal record {} ({e}); a refusal that is not recorded is forgotten when the connector restarts, one that is not removed stands until the gateway restarts again",
                path.display()
            );
        }
    }

    /// The Agent Card's version against the reviewed range; a refusal
    /// also ends the ready period.
    fn review_card_version(&self, version: &str) -> Result<(), TemplateError> {
        let mut up = lock(&self.up);
        let r = up.review_versions(self.cfg.allow_unreviewed_version, &[Some(version)]);
        if r.is_err() {
            up.since = None;
        }
        r
    }

    /// Whether the config holds a peer of a copy (the A2A channel, and its
    /// Agent Card, exist then).
    fn has_copy_peers(&self) -> bool {
        self.instances.is_some()
            && read_config(&self.cfg.config_path).is_ok_and(|(_, c)| {
                c.pointer("/channels/a2a/peers")
                    .and_then(Value::as_object)
                    .is_some_and(|p| {
                        p.keys()
                            .any(|k| k.starts_with(crate::instances::InstanceId::PREFIX))
                    })
            })
    }

    /// The gateway's Agent Card, for readiness: an exchange that got no
    /// answer ([`rpc::no_answer`]) is tried again within `request_timeout`
    /// ([`retry`], #528). `Err` when there was none (the last failure).
    async fn agent_card(&self) -> Result<HttpReply, String> {
        let url = format!("{}/.well-known/agent-card.json", self.cfg.gateway_url);
        let url = url.as_str();
        retry::read_with_retry(
            "Agent Card",
            self.http.timeout(),
            || true,
            |left| async move {
                let r = self.http.get_within(url, left).await;
                let no_answer = rpc::no_answer(&r, 0);
                match r {
                    Ok(reply) if no_answer => {
                        retry::Try::NoAnswer(format!("HTTP {}", reply.status))
                    }
                    Ok(reply) => retry::Try::Done(Ok(reply)),
                    Err(f) if no_answer => retry::Try::NoAnswer(format!("{f:?}")),
                    Err(f) => retry::Try::Done(Err(format!("{f:?}"))),
                }
            },
        )
        .await
        .map_err(|(e, _)| e)
    }

    async fn check_live(&self) -> Result<(), Readiness> {
        let started = {
            let mut up = lock(&self.up);
            up.live_seq += 1;
            up.live_seq
        };
        let checking = std::time::Instant::now();
        let mut live = Box::pin(self.verify_live(&self.peers_snapshot())).await;
        // Item F3: a live check that took long, with how many sessions it asked about (a name, a time, a count).
        if checking.elapsed() >= SLOW_LIVE_CHECK {
            batonly_core::elog!(
                "batonly-connector: OpenClaw live check took {} ms ({} sessions asked)",
                checking.elapsed().as_millis(),
                self.live_sessions_asked
                    .load(std::sync::atomic::Ordering::Relaxed)
            );
        }
        let pending = lock(&self.pending).clone();
        if live.is_err()
            && let Some(p) = pending
        {
            // A peer write is under way: the gateway may run either set.
            // Only a pass overrides the committed set's result: an answered
            // mismatch stays a refusal even if the gateway then stops
            // answering, and an unanswered check stays unreachable.
            // Its reads are not retried: the first check's were, and the
            // next readiness check runs both again (#528).
            if retry::without_retries(self.verify_live(&p)).await.is_ok() {
                live = Ok(());
            }
        }
        let mut up = lock(&self.up);
        // A check that started before the one whose result stands (or
        // before a "check again" clear): that result is newer, so it stays,
        // and this caller gets it (#919). A newer refusal wins; a newer
        // check that did not pass, or a clear, is not overridden by this
        // pass.
        if started < up.live_from {
            return match (&up.live_refused, up.live_ok_at) {
                (Some(refused), _) => Err(Readiness::Unavailable(refused.clone())),
                (None, Some(_)) => Ok(()),
                (None, None) => Err(Readiness::Unavailable(
                    "OpenClaw live check is due again (a later check did not pass)".to_owned(),
                )),
            };
        }
        up.live_from = started;
        if let Err(e) = live {
            up.since = None;
            up.live_ok_at = None;
            return Err(Readiness::Unavailable(match e {
                LiveError::Refused(e) => {
                    let why = format!("{}(live) {e}", crate::runtime::LOCKDOWN_PREFIX);
                    if up.live_refused.is_none() {
                        up.refused_stops = 0;
                    }
                    up.live_refused = Some(why.clone());
                    up.first_read.confirmed.clear();
                    why
                }
                // An unanswered check leaves an earlier refusal standing:
                // still a lockdown refusal (OC-06), never a pass.
                LiveError::Unreachable(why) => match &up.live_refused {
                    Some(refused) => {
                        format!("{refused} (still refused: the check since got no answer, {why})")
                    }
                    // Not a lockdown refusal: the gateway may come back, and
                    // the next call checks again.
                    None => format!("{} ({why})", crate::runtime::GATEWAY_UNREACHABLE),
                },
            }));
        }
        up.live_ok_at = Some(tokio::time::Instant::now());
        up.live_refused = None;
        Ok(())
    }

    /// Whether the live check refuses what the gateway runs, for a running
    /// task's poll (OC-06): the check runs here too when it is due (not
    /// only at a new task's start), one at a time however many tasks poll.
    /// A refusal stands until a check passes. A gateway that does not
    /// answer is not a refusal: the poll itself then fails.
    async fn live_refusal(&self) -> bool {
        let every = self.cfg.live_check_interval;
        let polled_every = self.cfg.poll_live_check_interval.max(every);
        let due = || {
            let up = lock(&self.up);
            up.live_refused.is_none()
                && up.live_ok_at.is_none_or(|t| t.elapsed() >= polled_every)
                && up
                    .live_polled_at
                    .is_none_or(|t| t.elapsed() >= polled_every)
        };
        if due() {
            let _one = self.live_lock.lock().await;
            if due() {
                lock(&self.up).live_polled_at = Some(tokio::time::Instant::now());
                let _ = self.check_live().await;
            }
        }
        lock(&self.up).live_refused.is_some()
    }

    /// OC-06: a running task under a refused live check is stopped in the
    /// gateway and fails (`runtime_unavailable`); its result, if any, is
    /// not read. What the stop achieved goes with the failure
    /// ([`RuntimeFailure::Refused`]): a turn not seen to stop may still run.
    async fn stop_refused(&self, handle: &RuntimeHandle) -> RuntimeUpdate {
        self.stop_refused_of(&self.cfg.agent_id, handle).await
    }

    /// [`Self::stop_refused`] for a turn of agent `agent_id` (a copy's).
    async fn stop_refused_of(&self, agent_id: &str, handle: &RuntimeHandle) -> RuntimeUpdate {
        let stopped = match self.stop_turn_of(agent_id, handle).await {
            Ok(o) if o.runtime_stopped => true,
            Ok(_) => {
                warn_not_stopped(&handle.task_id, &"not seen to stop");
                false
            }
            Err(e) => {
                warn_not_stopped(&handle.task_id, &e);
                false
            }
        };
        let n = {
            let mut up = lock(&self.up);
            up.refused_stops += 1;
            up.refused_stops
        };
        batonly_core::elog!(
            "batonly-connector: warning: OpenClaw task {}: the live check refuses what the gateway runs; the task fails ({}; {n} running task{} stopped under this refusal)",
            handle.task_id,
            if stopped {
                "its turn stopped"
            } else {
                "its turn may still run"
            },
            if n == 1 { "" } else { "s" }
        );
        self.backoff.forget(&handle.task_id);
        RuntimeUpdate::state(RuntimeState::Failed(RuntimeFailure::Refused {
            runtime_may_continue: !stopped,
        }))
    }

    /// Check the config file against the template for `peers` and the
    /// lockdown.
    fn verify_with(&self, peers: &BTreeMap<String, String>) -> Result<(), TemplateError> {
        self.verify_inputs().verify(peers)
    }

    /// [`Self::verify_with`] off the async threads when there are copies
    /// (the check reads every copy's files on disk, B3A-07; their skill files
    /// are swept per copy apart); the caller holds the
    /// config lock then. Without copies it is the old inline check.
    async fn verify_with_blocking(
        &self,
        peers: &BTreeMap<String, String>,
    ) -> Result<(), TemplateError> {
        if self.instances.is_none() {
            return self.verify_with(peers);
        }
        let inputs = self.verify_inputs();
        let peers = peers.clone();
        tokio::task::spawn_blocking(move || inputs.verify(&peers))
            .await
            .map_err(|e| TemplateError::Input(format!("the file check did not finish: {e}")))?
    }

    /// Whether OpenClaw's gateway has named its version to this adapter
    /// (item 963): until it has, copies that could not be synced are waiting
    /// for OpenClaw, which `connector doctor` says.
    #[must_use]
    pub fn gateway_version_known(&self) -> bool {
        lock(&self.up).gateway_version.is_some()
    }

    /// The copies read the heartbeat rules this adapter reads: called
    /// wherever the OpenClaw versions the rules come from are stored (B3A-03).
    fn share_era(&self) {
        if let Some(i) = &self.instances {
            i.set_era(self.heartbeat_era());
            i.set_tools_profile(self.tools_profile_rule());
        }
    }

    /// What the file check reads, owned: the check reads every copy's files
    /// on disk, so with copies it runs off the async threads
    /// ([`Self::verify_now_blocking`], B2-05).
    fn verify_inputs(&self) -> VerifyInputs {
        VerifyInputs {
            cfg: self.cfg.clone(),
            workspace: self.workspace.clone(),
            has_copies: self.instances.is_some(),
            // The copies' template, read with the file: callers hold the
            // config lock the copies' writes take (readiness does).
            copies: self
                .instances
                .as_ref()
                .map(|i| (i.template(), i.state_dir().to_owned())),
            slots: self.slot_template(),
            era: self.heartbeat_era(),
            tools_profile: self.tools_profile_rule(),
        }
    }

    /// Mode 3: the slot part of the template as the slots are now.
    fn slot_template(&self) -> Option<slots::SlotTemplate> {
        self.slots.as_ref().map(slots::SlotPool::template)
    }

    /// The heartbeat rules for the OpenClaw versions seen ([`heartbeat_era`]).
    fn heartbeat_era(&self) -> HeartbeatEra {
        heartbeat_era(&lock(&self.up))
    }

    /// The rule for B's global `tools.profile` for the versions seen
    /// ([`tools_profile_rule`]).
    fn tools_profile_rule(&self) -> GlobalToolsProfile {
        tools_profile_rule(&lock(&self.up))
    }

    /// `config` without the copy part the copies' template holds (the shared
    /// agent's Phase 1 shape back in place), as the checks and writes of
    /// B's own agents read it. Unchanged without copies.
    fn without_copies_of(&self, config: Value) -> Value {
        match &self.instances {
            Some(i) => instances::strip_instances(
                &config,
                &self.cfg.agent_id,
                &i.template(),
                self.slots.is_some(),
            ),
            None => config,
        }
    }

    /// The copies' part of a live config: checked exactly (live shape,
    /// tokens redacted) against the copies' template, then taken out as
    /// [`Self::without_copies_of`] does. Mode 3's checks read what is left.
    /// Without copies the config as it is.
    fn live_without_copies(&self, live: Value) -> Result<Value, TemplateError> {
        let Some(i) = &self.instances else {
            return Ok(live);
        };
        let t = i.template();
        let slots = self.slot_template();
        instances::check_instances(&live, &t, slots.as_ref(), self.heartbeat_era(), true)?;
        Ok(instances::strip_instances(
            &live,
            &self.cfg.agent_id,
            &t,
            slots.is_some(),
        ))
    }

    /// [`Self::verify_now`] under the config lock the copies' writes take,
    /// so the file, the template and the disk are read in one state, off
    /// the async threads. A copy's skill files are not part of it (swept per
    /// copy just before, `OpenClawInstances::sweep_skills`). The sync
    /// flag is read again under the lock: a whole sync that failed while
    /// this call waited for it is seen (B2-04).
    async fn verify_now_locked(&self) -> Result<(), Readiness> {
        let _one_state = self.config_lock.lock().await;
        if self.instances.as_ref().is_some_and(|i| !i.is_synced()) {
            return Err(Readiness::Unavailable(NOT_SYNCED.to_owned()));
        }
        // A copy whose skill files changed is that copy's failure, found
        // here and failed alone: the whole-runtime check below leaves the
        // copies' skill files out.
        if let Some(i) = &self.instances {
            i.sweep_skills().await;
        }
        self.verify_now_blocking()
            .await
            .map_err(|e| Readiness::Unavailable(format!("{}{e}", crate::runtime::LOCKDOWN_PREFIX)))
    }

    /// [`Self::verify_now`] on a blocking thread. The caller holds the
    /// config lock when there are copies.
    async fn verify_now_blocking(&self) -> Result<(), TemplateError> {
        if self.instances.is_none() {
            return self.verify_now();
        }
        let inputs = self.verify_inputs();
        let committed = self.peers_snapshot();
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        tokio::task::spawn_blocking(move || inputs.verify_now(&committed, pending.as_ref()))
            .await
            .map_err(|e| TemplateError::Input(format!("the file check did not finish: {e}")))?
    }

    /// The gateway's live config with the copies' part checked and taken
    /// out ([`Self::live_without_copies`]), read under the config lock so
    /// the copies' template and the gateway's config are one state.
    ///
    /// A mismatch in **one copy's own parts** suspends that copy alone
    /// ([`instances::OpenClawInstances::suspend_mismatched`]) and the check
    /// is made again once; a mismatch anywhere else (the dead end, the
    /// bindings, `exposeAgents`, a stray peer) is a refusal as before.
    async fn live_config_without_copies(&self) -> Result<Value, LiveError> {
        let why = {
            let _one_state = self.config_lock.lock().await;
            let live = self
                .control
                .live_config()
                .await
                .map_err(|e| LiveError::call("live config", &e))?;
            match self.live_without_copies(live) {
                Ok(v) => return Ok(v),
                Err(e) => e,
            }
        };
        let (Some(i), TemplateError::Mismatch(_)) = (&self.instances, &why) else {
            return Err(why.into());
        };
        match i.suspend_mismatched().await {
            Ok(ids) if !ids.is_empty() => {
                for id in &ids {
                    batonly_core::elog!(
                        "batonly-connector: copy {id}: OpenClaw's config differs from what the connector wrote ({why}); the copy is suspended and the others keep serving"
                    );
                }
            }
            _ => return Err(why.into()),
        }
        let _one_state = self.config_lock.lock().await;
        let live = self
            .control
            .live_config()
            .await
            .map_err(|e| LiveError::call("live config", &e))?;
        Ok(self.live_without_copies(live)?)
    }

    /// The check [`Self::readiness`] runs: the committed peers, or the ones
    /// being written.
    fn verify_now(&self) -> Result<(), TemplateError> {
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        self.verify_inputs()
            .verify_now(&self.peers_snapshot(), pending.as_ref())
    }

    /// What the lockdown refuses and the template write would leave as it
    /// is (#1495), refused before anything is written, with what to do
    /// ([`kept_settings_refused`]).
    async fn refuse_kept_settings(&self, current: &Value) -> Result<(), TemplateError> {
        let profile = self.tools_profile_rule();
        let kept =
            crate::lockdown::openclaw_kept_settings_problems(current, &self.cfg.agent_id, profile);
        if kept.is_empty() {
            return Ok(());
        }
        let said = kept_settings_refused(
            self.control.as_ref(),
            current,
            &self.cfg.agent_id,
            profile,
            &kept,
        )
        .await;
        Err(TemplateError::Lockdown(crate::lockdown::LockdownError {
            runtime: "OpenClaw",
            agent: self.cfg.agent_id.clone(),
            problems: vec![said],
        }))
    }

    /// Patch the template with `peers` into OpenClaw's config.
    async fn write_template(&self, peers: &BTreeMap<String, String>) -> Result<(), TemplateError> {
        // C61: what the owner said "Remove" to before goes again by itself,
        // before the check below would refuse it.
        self.remove_remembered_defaults().await?;
        let (_, full) = read_config(&self.cfg.config_path)?;
        // With copies: one patch for both parts, written from the config as
        // it is without the copies (so the checks below, B's own
        // agent-to-agent list included, never read a copy as B's agent).
        let (current, (mut patch, mut replace)) = if let Some(i) = &self.instances {
            let t = i.template();
            let slots = self.slot_template();
            let patch = instances::patch_with_instances(
                &full,
                &self.cfg.agent_id,
                &self.workspace,
                peers,
                self.cfg.mode2.as_ref(),
                slots.as_ref(),
                &self.cfg.skill_names(),
                &t,
            )?;
            (
                instances::strip_instances(&full, &self.cfg.agent_id, &t, slots.is_some()),
                patch,
            )
        } else {
            let patch = shared_config::patch_with_slots(
                &full,
                &self.cfg.agent_id,
                &self.workspace,
                peers,
                self.cfg.mode2.as_ref(),
                self.slot_template().as_ref(),
                &self.cfg.skill_names(),
            )?;
            (full, patch)
        };
        // C62: the lookup tool's server, and its name denied to B's own agents.
        let (id, l) = (&self.cfg.agent_id, self.cfg.lookup.as_ref());
        shared_config::lookup_patch(&current, id, l, &mut patch, &mut replace);
        // What the lockdown refuses and this write would leave as it is
        // (#1495): refused before anything is written, so B's config is not
        // changed for a share that is then refused. `connector doctor` and
        // the app's check run the same rule.
        self.refuse_kept_settings(&current).await?;
        let dreaming_was_on = current
            .pointer(&format!(
                "/plugins/entries/{}/config/dreaming/enabled",
                crate::lockdown::OPENCLAW_MEMORY_PLUGIN
            ))
            .is_none_or(|v| *v != Value::Bool(false));
        // The plugin counts as on unless its entry is the bare disable marker.
        let research_was_on = current
            .pointer(&format!(
                "/plugins/entries/{}",
                crate::lockdown::OPENCLAW_DEEP_RESEARCH_PLUGIN
            ))
            .is_none_or(|v| *v != json!({"enabled": false}));
        // The patch's list, derived again if it is still the connector's.
        // Recorded before the write, with the list it replaces, so a write
        // cut short can't make the connector's list look like B's.
        let allow = self.a2a_allow(&current);
        let stored = self.stored_a2a_allow();
        let changed = stored.as_ref().map(|s| &s.list) != Some(&allow.list);
        patch["tools"]["agentToAgent"]["allow"] = json!(allow.list);
        // C61: what the four switches were before sharing, noted before the
        // write (no note, no write: what is switched off must come back).
        self.note_switches(&current, &patch, stored.is_some())?;
        self.store_a2a_allow(&allow);
        self.control
            .patch_config(&patch, &replace)
            .await
            .map_err(|e| TemplateError::Input(e.to_string()))?;
        if research_was_on && self.reports_restart_failures() {
            batonly_core::elog!(
                "batonly-connector: OpenClaw's deep-research plugin is now off for the whole gateway, including your own agents: it starts with the gateway and resumes stored research jobs on the agent's model and credentials, which Batonly cannot allow while it shares an agent on this gateway (#750). Stored research jobs stay in OpenClaw's state for seven days and resume if you turn the plugin back on."
            );
        }
        if dreaming_was_on {
            batonly_core::elog!(
                "batonly-connector: OpenClaw memory dreaming is now off for every agent on this gateway, including your own: Batonly needs it off while it shares an agent on this gateway (#428). To keep dreaming for your own agents, run the shared agent on a separate OpenClaw gateway."
            );
        }
        // OpenClaw may have rewritten the list: check, and apply it once
        // more if it did.
        let written =
            |v: &Value| v.pointer("/tools/agentToAgent/allow") == Some(&json!(allow.list));
        if !read_config(&self.cfg.config_path).is_ok_and(|(_, v)| written(&v)) {
            batonly_core::elog!(
                "batonly-connector: warning: OpenClaw's config does not hold the agent-to-agent list just written; writing it again"
            );
            let again = json!({"tools": {"agentToAgent": {"allow": allow.list}}});
            self.control
                .patch_config(&again, &["tools.agentToAgent.allow".to_owned()])
                .await
                .map_err(|e| TemplateError::Input(e.to_string()))?;
        }
        if changed {
            let after = json!({"tools": {
                "agentToAgent": {"allow": allow.list},
                "sessions": current.pointer("/tools/sessions").cloned().unwrap_or(Value::Null),
            }});
            let line = crate::lockdown::openclaw_sessions_note(&after).unwrap_or_else(|w| w);
            batonly_core::elog!("batonly-connector: {line}");
        }
        Ok(())
    }

    /// C61: note what the four switches were before sharing
    /// ([`put_back::note_switches`]) and what `patch` sets them to, beside
    /// the journal. `a2a_stored`: the connector had recorded an
    /// agent-to-agent list of its own before; with no switches note yet
    /// (a sharing period that began before C61), the list in B's config may
    /// be the connector's, so what it was is not known and it is not noted.
    fn note_switches(
        &self,
        current: &Value,
        patch: &Value,
        a2a_stored: bool,
    ) -> Result<(), TemplateError> {
        let note = self
            .cfg
            .journal_path
            .with_file_name(put_back::SWITCHES_FILE);
        let in_period = put_back::read_switches(&note)
            .ok()
            .flatten()
            .is_some_and(|s| s.config_path == self.cfg.config_path);
        let written: Vec<(&str, Value)> = put_back::SWITCH_NAMES
            .iter()
            .filter(|n| in_period || !a2a_stored || **n != "tools.agentToAgent.allow")
            .filter_map(|n| onboard_defaults::at(patch, n).map(|v| (*n, v.clone())))
            .collect();
        put_back::note_switches(&note, &self.cfg.config_path, current, &written).map_err(|e| {
            TemplateError::Input(format!(
                "Batonly could not note your OpenClaw settings before sharing changes them, so nothing was changed: {e}"
            ))
        })
    }

    /// C61: remove, with no question, the OpenClaw setup settings the owner
    /// said "Remove" to before, with the same values
    /// ([`onboard_defaults::remove_remembered_held`]; this connector holds
    /// the lock). Nothing is asked of OpenClaw when no yes is remembered.
    async fn remove_remembered_defaults(&self) -> Result<(), TemplateError> {
        // The connector's folder is `<data dir>/connector`
        // (`onboard_defaults::start_record`, which the doctor's check uses
        // too, C105).
        let Some(cdir) = self.cfg.journal_path.parent() else {
            return Ok(());
        };
        let Some(record) = onboard_defaults::start_record(cdir) else {
            return Ok(());
        };
        if !onboard_defaults::yes_path(&record).exists() {
            return Ok(());
        }
        let Some(data_dir) = cdir.parent() else {
            return Ok(());
        };
        let failed = |names: &[String], why: &dyn std::fmt::Display| {
            // No names known yet: not #1516's failure with its names.
            if names.is_empty() {
                return TemplateError::Input(format!(
                    "Batonly could not remove the OpenClaw settings the owner said yes to before: {why}"
                ));
            }
            TemplateError::Input(format!(
                "{REMOVE_FAILED_CODE} (settings={}): Batonly could not remove the OpenClaw settings the owner said yes to before: {why}",
                names.join(",")
            ))
        };
        let store = crate::config_backup::Store::open(data_dir)
            .map_err(|e| failed(&[], &format!("the backups can't be opened: {e}")))?;
        match onboard_defaults::remove_remembered_held(
            self.control.as_ref(),
            &store,
            &self.cfg.config_path,
            &self.cfg.agent_id,
            &record,
        )
        .await
        {
            Ok(None) => Ok(()),
            Ok(Some(r)) => {
                let names: Vec<&str> = r.entries.iter().map(|e| e.name.as_str()).collect();
                batonly_core::elog!(
                    "batonly-connector: removed {} from {} by itself, as the owner said yes before; the file as it was is backup {}, and what was removed is recorded in {}",
                    names.join(", "),
                    self.cfg.config_path.display(),
                    r.backup,
                    record.display()
                );
                Ok(())
            }
            // Not put back as it was: not #1516's ordinary failure (which
            // says OpenClaw is as it was), so no code; the log names the
            // backup, which `batonly connector config undo` puts back.
            Err((_, e @ onboard_defaults::RemoveDefaultsError::NotRestored { .. })) => {
                Err(TemplateError::Input(format!(
                    "Batonly could not remove the OpenClaw settings the owner said yes to before: {e}"
                )))
            }
            Err((names, e)) => Err(failed(&names, &e)),
        }
    }

    /// Where the connector records the `tools.agentToAgent.allow` it wrote
    /// last and who chose it ([`crate::lockdown::A2aAllow`]).
    fn a2a_allow_path(&self) -> PathBuf {
        self.cfg.journal_path.with_file_name(A2A_ALLOW_FILE)
    }

    /// What the connector recorded last, if anything.
    fn stored_a2a_allow(&self) -> Option<crate::lockdown::A2aAllow> {
        let text = std::fs::read_to_string(self.a2a_allow_path()).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn store_a2a_allow(&self, allow: &crate::lockdown::A2aAllow) {
        let path = self.a2a_allow_path();
        let tmp = path.with_extension("json.tmp");
        let ok = serde_json::to_vec(allow)
            .is_ok_and(|b| std::fs::write(&tmp, b).is_ok() && std::fs::rename(&tmp, &path).is_ok());
        if !ok {
            batonly_core::elog!(
                "batonly-connector: warning: could not record the agent-to-agent list in {}; at the next start a list there is treated as yours and kept",
                path.display()
            );
        }
    }

    /// The `tools.agentToAgent.allow` to write for `current`
    /// ([`crate::lockdown::openclaw_a2a_allow`]).
    fn a2a_allow(&self, current: &Value) -> crate::lockdown::A2aAllow {
        crate::lockdown::openclaw_a2a_allow(
            current,
            &self.cfg.agent_id,
            self.stored_a2a_allow().as_ref(),
        )
    }

    /// Whether B's config holds another `tools.agentToAgent.allow` than the
    /// one to write now (an agent B added since the last start, say).
    fn a2a_allow_due(&self) -> bool {
        let Ok((_, current)) = read_config(&self.cfg.config_path) else {
            return false;
        };
        let have = current.pointer("/tools/agentToAgent/allow").cloned();
        let current = self.without_copies_of(current);
        have != Some(json!(self.a2a_allow(&current).list))
    }

    /// Write `peers` and verify; on success they become the committed set.
    async fn change_peers(&self, peers: BTreeMap<String, String>) -> Result<(), AdapterError> {
        // The shared entry of a `per_requester` agent is unreachable: it
        // never gets a requester's peer (each requester has a copy).
        if self.instances.is_some() && !peers.is_empty() {
            return Err(AdapterError::Unavailable(
                "this connector's agent gives each person their own copy; the shared agent takes no peer"
                    .into(),
            ));
        }
        // Start left the template to `finish_deferred` (the gateway's
        // version, and so the heartbeat rules, unknown): no write before it.
        // A removal (a revoke, an unpair) must not be lost: it changes only
        // the set `finish_deferred` writes, which leaves the peer out. An
        // addition waits.
        if self.deferred.load(std::sync::atomic::Ordering::SeqCst) {
            let mut current = self
                .peers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let removal_only = peers.iter().all(|(n, t)| current.get(n) == Some(t));
            if removal_only {
                *current = peers;
                return Ok(());
            }
            return Err(unreachable(
                "OpenClaw gateway has not reported its version yet; nothing is written before it does",
            ));
        }
        *self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(peers.clone());
        let written = async {
            Box::pin(self.write_template(&peers)).await?;
            self.verify_with_blocking(&peers).await
        }
        .await;
        if written.is_ok() {
            *self
                .peers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = peers;
        }
        *self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        written.map_err(|e| AdapterError::Unavailable(format!("writing peers: {e}")))
    }

    /// Drop every Batonly peer whose device is not in `live` (the requesters
    /// holding a live grant), so the config never keeps a token without
    /// one: a revoke made while the connector was down, or one made during
    /// a deferred start and lost to a restart before the deferred write
    /// (the peer set is rebuilt from the file at start). The daemon calls
    /// this right after [`Self::start`]. During a deferred start the
    /// removal is made in memory and the deferred write leaves the peers
    /// out; otherwise it is written now.
    ///
    /// # Errors
    ///
    /// [`AdapterError::Unavailable`] if the config cannot be written or
    /// fails the lockdown afterwards; the connector must not serve then.
    pub async fn retain_peers(&self, live: &[DeviceId]) -> Result<(), AdapterError> {
        let keep: HashSet<String> = live.iter().map(peer_name).collect();
        let _guard = self.config_lock.lock().await;
        let mut peers = self.peers_snapshot();
        let dropped: Vec<String> = peers
            .keys()
            .filter(|n| !keep.contains(*n))
            .cloned()
            .collect();
        if dropped.is_empty() {
            return Ok(());
        }
        peers.retain(|n, _| keep.contains(n));
        self.change_peers(peers).await?;
        let mut confirmed = lock(&self.confirmed);
        for n in &dropped {
            confirmed.remove(n);
        }
        Ok(())
    }

    /// Make sure `device` has a peer token in OpenClaw, and return its peer
    /// name and token. Adding a peer rewrites `channels.a2a`, which restarts
    /// OpenClaw's A2A channel and makes it forget every A2A task (spike
    /// #72): tasks in flight are then followed in their transcripts. Call
    /// this when a grant is created, not only on the first task.
    ///
    /// # Errors
    ///
    /// [`AdapterError::Unavailable`] if the config cannot be written, fails
    /// the lockdown afterwards, or the token does not start working within
    /// [`OpenClawConfig::peer_ready_wait`].
    pub async fn provision_peer(
        &self,
        device: &DeviceId,
    ) -> Result<(String, String), AdapterError> {
        let name = peer_name(device);
        let token = if let Some(t) = self.token_of(&name) {
            t
        } else {
            // The lock covers the config write only, not the wait for
            // OpenClaw to load the token (up to peer_ready_wait).
            let _guard = self.config_lock.lock().await;
            if let Some(t) = self.token_of(&name) {
                t
            } else {
                let token = new_token()?;
                let mut peers = self.peers_snapshot();
                peers.insert(name.clone(), token.clone());
                self.change_peers(peers).await?;
                token
            }
        };
        if !lock(&self.confirmed).contains(&name) {
            // Every caller waits until the token works, not only the one
            // that wrote it.
            self.wait_token(&name, &token).await?;
            lock(&self.confirmed).insert(name.clone());
        }
        Ok((name, token))
    }

    /// Wait until OpenClaw accepts a new token (its A2A channel restarted).
    async fn wait_token(&self, peer: &str, token: &str) -> Result<(), AdapterError> {
        let deadline = tokio::time::Instant::now() + self.cfg.peer_ready_wait;
        loop {
            let probe = rpc::get_task(&new_id(), "batonly-token-probe");
            match self.call(peer, token, &probe).await {
                // Any JSON-RPC answer means the token was accepted.
                Ok(_) | Err(AdapterError::NotFound | AdapterError::RateLimited) => return Ok(()),
                Err(_) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
                Err(e) => {
                    return Err(AdapterError::Unavailable(format!(
                        "OpenClaw did not accept the new peer token: {e}"
                    )));
                }
            }
        }
    }

    fn token_of(&self, peer: &str) -> Option<String> {
        self.peers_snapshot().get(peer).cloned()
    }

    /// One JSON-RPC call for `peer`, inside its budget.
    async fn call(&self, peer: &str, token: &str, body: &Value) -> Result<Value, AdapterError> {
        self.call_checked(peer, token, body).await.0
    }

    /// As [`Self::call`], and whether OpenClaw clearly did not take the
    /// request (nothing sent, an HTTP 4xx or a JSON-RPC error answer), as
    /// opposed to an ambiguous failure after which a turn may exist.
    async fn call_checked(
        &self,
        peer: &str,
        token: &str,
        body: &Value,
    ) -> (Result<Value, AdapterError>, bool) {
        let (r, delivery) = self.call_delivered(peer, token, body).await;
        (r, delivery != Delivery::Unclear)
    }

    /// As [`Self::call_checked`], telling a request that never left the
    /// connector ([`Delivery::NotSent`]) from one OpenClaw refused.
    async fn call_delivered(
        &self,
        peer: &str,
        token: &str,
        body: &Value,
    ) -> (Result<Value, AdapterError>, Delivery) {
        if !self.limiter.acquire(peer).await {
            return (Err(AdapterError::RateLimited), Delivery::NotSent);
        }
        let (r, delivery, _) = self
            .exchange(peer, token, body, self.cfg.request_timeout)
            .await;
        (r, delivery)
    }

    /// A read-only JSON-RPC call for `peer` (`GetTask`): as [`Self::call`],
    /// but an exchange that got no answer ([`rpc::no_answer`]) is tried
    /// again, within `request_timeout` for all the tries, and only when
    /// the peer's budget has a slot free at once ([`retry`], #528).
    async fn read_call(
        &self,
        peer: &str,
        token: &str,
        body: &Value,
    ) -> Result<Value, AdapterError> {
        if !self.limiter.acquire(peer).await {
            return Err(AdapterError::RateLimited);
        }
        // Each retry takes its slot in `may_retry`.
        retry::read_with_retry(
            "GetTask",
            self.cfg.request_timeout,
            || self.limiter.try_acquire(peer),
            |left| async move {
                match self.exchange(peer, token, body, left).await {
                    (Err(e), _, true) => retry::Try::NoAnswer(e),
                    (r, _, _) => retry::Try::Done(r),
                }
            },
        )
        .await
        .map_err(retry::after_tries)
    }

    /// One exchange, its rate-limit slot already taken, within `timeout`:
    /// the result, whether OpenClaw clearly did not take the request (as
    /// [`Self::call_checked`]; [`Delivery`]), and whether it got no answer at all
    /// ([`rpc::no_answer`]).
    async fn exchange(
        &self,
        peer: &str,
        token: &str,
        body: &Value,
        timeout: Duration,
    ) -> (Result<Value, AdapterError>, Delivery, bool) {
        let bytes = match serde_json::to_vec(body) {
            Ok(b) => b,
            Err(e) => {
                return (
                    Err(AdapterError::Protocol(e.to_string())),
                    Delivery::NotSent,
                    false,
                );
            }
        };
        if bytes.len() >= OPENCLAW_BODY_CAP {
            return (Err(AdapterError::RequestTooLarge), Delivery::NotSent, false);
        }
        let len = bytes.len();
        let reply = self
            .http
            .post_json_within(
                &format!("{}/a2a/v1", self.cfg.gateway_url),
                Some(token),
                bytes,
                timeout,
            )
            .await;
        let delivery = if rpc::clear_refusal(&reply, len) || rpc::not_sent(&reply) {
            Delivery::Refused
        } else {
            Delivery::Unclear
        };
        let no_answer = rpc::no_answer(&reply, len);
        let mapped = match rpc::outcome(reply, len) {
            Ok(Outcome::Result(v)) => Ok(v),
            Ok(Outcome::Rpc(RpcError::RateLimited)) => {
                self.limiter.pause(peer);
                Err(AdapterError::RateLimited)
            }
            Ok(Outcome::Rpc(e)) => Err(e.into_adapter()),
            Err(e) => Err(e),
        };
        (mapped, delivery, no_answer)
    }

    /// The message OpenClaw gets (text and data parts, then A's files as
    /// text, or a note naming them), and the file turns to send before it.
    /// OpenClaw drops A2A file parts and the shared agent has no file tools,
    /// so a file reaches it only as text ([`files`]): inline when it fits
    /// in the 63 KiB, else in file turns of up to 63 KiB each.
    fn wire_message(
        sub: &RuntimeSubmission,
        file_turns: bool,
    ) -> Result<(Value, Vec<String>), AdapterError> {
        let mut parts: Vec<Value> = Vec::new();
        for p in &sub.message.parts {
            if let Some(t) = &p.text {
                parts.push(json!({ "text": t }));
            } else if let Some(d) = &p.data {
                parts.push(json!({ "data": d }));
            }
        }
        let used = files::Budget {
            text: inline_bytes(&parts),
            json: 0,
        };
        let delivery = files::plan(
            &sub.files,
            FILE_TURN_BUDGET.less(used),
            FILE_TURN_BUDGET,
            file_turns,
            // The `@` guard is for Hermes only: A's file text goes to
            // OpenClaw as it is.
            false,
        )?;
        parts.extend(delivery.inline.into_iter().map(|t| json!({ "text": t })));
        if inline_bytes(&parts) > MAX_INLINE_TEXT_BYTES {
            return Err(AdapterError::RequestTooLarge);
        }
        if parts.is_empty() {
            return Err(AdapterError::Protocol(
                "message has no text or data part".into(),
            ));
        }
        Ok((
            json!({
                "messageId": sub.message.message_id,
                "contextId": sub.runtime_context_id,
                "role": "ROLE_USER",
                "parts": parts,
            }),
            delivery.turns,
        ))
    }

    /// Send the file turns in A's runtime context, one at a time, each
    /// after the one before has ended, checking before each and while
    /// waiting that the task is still live ([`AdapterError::Stopped`]).
    /// They are not journaled: if the connector dies during them, A's
    /// message was never sent, and the core cannot follow a turn it does not
    /// know (it ends the task interrupted, with `runtime_may_continue`).
    #[allow(clippy::too_many_arguments)] // the lane's agent, peer, token, and the turn
    async fn send_file_turns(
        &self,
        agent: &str,
        peer: &str,
        token: &str,
        sub: &RuntimeSubmission,
        wire_id: &str,
        turns: &[String],
        lane: &Lane<'_>,
    ) -> Result<(), AdapterError> {
        let key = session_key(agent, peer, &sub.runtime_context_id);
        for (k, text) in turns.iter().enumerate() {
            if !sub.still_live.is_live() {
                return Err(AdapterError::Stopped);
            }
            let message_id = format!("{wire_id}{FILE_TURN_ID}{}", k + 1);
            // Journaled like A's message, so `stop_turn` can find and abort
            // a running file turn; `follow_session` never follows one.
            self.journal
                .record(&key, &message_id, Timestamp::now().unix_millis(), None)?;
            let message = json!({
                "messageId": message_id,
                "contextId": sub.runtime_context_id,
                "role": "ROLE_USER",
                "parts": [{ "text": text }],
            });
            let body = rpc::send_message(&new_id(), &message);
            let mut tries = 0;
            let sent = loop {
                match self.call_checked(peer, token, &body).await {
                    // A repeated messageId returns the same task.
                    (Err(AdapterError::RateLimited), _) if tries < 2 => tries += 1,
                    r => break r,
                }
            };
            let result = match sent {
                (Ok(v), _) => v,
                // OpenClaw did not take it: nothing of the task runs.
                (Err(e), true) => {
                    self.journal.mark_done(&key, &message_id);
                    return Err(file_turn_failed(k, &e));
                }
                // It may be running the file turn: a resend would add the
                // file again, so the task is not plainly resubmittable.
                (Err(e), false) => {
                    return Err(AdapterError::SubmitOutcomeUnknown(format!(
                        "file part {}: {e}",
                        k + 1
                    )));
                }
            };
            let task = rpc::task_of_send(&result).map_err(|e| {
                AdapterError::SubmitOutcomeUnknown(format!("file part {}: {e}", k + 1))
            })?;
            if task
                .context_id
                .as_deref()
                .is_some_and(|c| c != sub.runtime_context_id)
            {
                self.journal.mark_done(&key, &message_id);
                return Err(AdapterError::Protocol(format!(
                    "file part {}: OpenClaw changed the contextId",
                    k + 1
                )));
            }
            self.journal.set_task(&key, &message_id, &task.id);
            let handle = RuntimeHandle {
                task_id: task.id,
                context_id: sub.runtime_context_id.clone(),
                session_key: Some(key.clone()),
            };
            self.backoff.observed(&handle.task_id, &task.status.state);
            Box::pin(self.wait_file_turn(sub, &handle, k, (agent, peer, token), lane)).await?;
        }
        if !sub.still_live.is_live() {
            return Err(AdapterError::Stopped);
        }
        Ok(())
    }

    /// On a copy's lane: a copy the runtime stopped serving (a suspend, a
    /// failed sync) stops its file turn at once, not when the turn ends
    /// (D-01). Reads the runtime's flag, the store probe and the copy's skill
    /// files on disk (`CopyTurns::intact`), no gateway call.
    async fn copy_still_serves(
        &self,
        sub: &RuntimeSubmission,
        handle: &RuntimeHandle,
        k: usize,
        agent: &str,
        lane: &Lane<'_>,
    ) -> Result<(), AdapterError> {
        if let Lane::Copy(c) = lane
            && let Err(e) = c.intact().await
        {
            self.abort_file_turn(sub, handle, agent).await;
            return Err(AdapterError::Unavailable(format!(
                "{}file part {}: {e}",
                crate::runtime::LOCKDOWN_PREFIX,
                k + 1
            )));
        }
        Ok(())
    }

    /// Wait for file turn `k` (`handle`) to end, aborting it through
    /// [`Self::stop_turn`] if the task stops being live meanwhile.
    async fn wait_file_turn(
        &self,
        sub: &RuntimeSubmission,
        handle: &RuntimeHandle,
        k: usize,
        (agent, peer, token): (&str, &str, &str),
        lane: &Lane<'_>,
    ) -> Result<(), AdapterError> {
        let deadline = tokio::time::Instant::now() + FILE_TURN_TIMEOUT;
        loop {
            if !sub.still_live.is_live() {
                // The task ended (cancel, revocation, a cap): abort the
                // file turn running now the way a cancel aborts A's turn.
                self.abort_file_turn(sub, handle, agent).await;
                return Err(AdapterError::Stopped);
            }
            if tokio::time::Instant::now() >= deadline {
                // Do not leave it running on B's model.
                self.abort_file_turn(sub, handle, agent).await;
                return Err(AdapterError::Protocol(format!(
                    "file part {} took longer than {} s",
                    k + 1,
                    FILE_TURN_TIMEOUT.as_secs()
                )));
            }
            // The shared agent's session is read before its first poll; a
            // copy's is read when the end of the turn is read (below), so the
            // 60 s bound does not start while the turn still runs (R844-04).
            if let (Lane::Shared, Some(key)) = (lane, &handle.session_key) {
                match Box::pin(self.first_read_gate(key)).await {
                    FirstRead::Confirmed => {}
                    FirstRead::Hold => {
                        tokio::time::sleep(self.cfg.poll_initial).await;
                        continue;
                    }
                    FirstRead::Refused(why) => {
                        self.abort_file_turn(sub, handle, agent).await;
                        return Err(AdapterError::Unavailable(format!(
                            "{}file part {}: {why}",
                            crate::runtime::LOCKDOWN_PREFIX,
                            k + 1
                        )));
                    }
                }
            }
            self.copy_still_serves(sub, handle, k, agent, lane).await?;
            let polled = match lane {
                Lane::Shared => self.task_status(handle).await,
                Lane::Copy(c) => match self.read_task(handle, peer, token).await {
                    // The end of the turn: its session is checked (and the
                    // runtime's flag read) before it is taken as read.
                    Ok(u)
                        if matches!(
                            u.state,
                            RuntimeState::Completed | RuntimeState::InputRequired
                        ) =>
                    {
                        match c.gate(handle).await {
                            // The runtime's flag once more, as a result's
                            // gate reads it (the check can take long).
                            FirstRead::Confirmed => {
                                self.copy_still_serves(sub, handle, k, agent, lane).await?;
                                self.mark_seen(&self.backoff, handle, u.state);
                                Ok(u)
                            }
                            FirstRead::Hold => {
                                tokio::time::sleep(self.cfg.poll_initial).await;
                                continue;
                            }
                            FirstRead::Refused(why) => {
                                self.abort_file_turn(sub, handle, agent).await;
                                return Err(AdapterError::Unavailable(format!(
                                    "{}file part {}: {why}",
                                    crate::runtime::LOCKDOWN_PREFIX,
                                    k + 1
                                )));
                            }
                        }
                    }
                    Ok(u) => {
                        self.mark_seen(&self.backoff, handle, u.state);
                        Ok(u)
                    }
                    Err(e) => Err(e),
                },
            };
            match polled {
                Ok(u) => match u.state {
                    RuntimeState::Completed | RuntimeState::InputRequired => return Ok(()),
                    RuntimeState::Submitted
                    | RuntimeState::Working
                    | RuntimeState::AuthRequired => {}
                    s => {
                        return Err(AdapterError::Protocol(format!(
                            "file part {} ended {s:?}",
                            k + 1
                        )));
                    }
                },
                Err(AdapterError::RateLimited) => {
                    tokio::time::sleep(self.cfg.poll_initial).await;
                }
                // The poll failed: after a revocation the peer's token is
                // gone (401, task not found) while the turn still runs. The
                // abort goes through the operator CLI, not that token.
                Err(e) => {
                    self.abort_file_turn(sub, handle, agent).await;
                    if !sub.still_live.is_live() {
                        return Err(AdapterError::Stopped);
                    }
                    return Err(file_turn_failed(k, &e));
                }
            }
        }
    }

    /// Abort a file turn that may still run ([`Self::stop_turn`]) and close
    /// its journal entry, so a later task in the session is not left with
    /// two open entries. Best effort: a turn that could not be seen to stop
    /// is reported in the log.
    async fn abort_file_turn(&self, sub: &RuntimeSubmission, handle: &RuntimeHandle, agent: &str) {
        match self.stop_turn_of(agent, handle).await {
            Ok(o) if o.runtime_stopped => {}
            _ => batonly_core::elog!(
                "batonly-connector: warning: a file turn of task {} may still run in OpenClaw",
                sub.task_id
            ),
        }
        self.backoff.forget(&handle.task_id);
        if let Some(key) = &handle.session_key {
            self.journal.mark_done(key, &handle.task_id);
        }
    }

    /// Whether a task in `mode` may send its files in file turns.
    fn file_turns_for(&self, mode: batonly_core::types::Mode) -> bool {
        mode == batonly_core::types::Mode::APaysTokens || self.cfg.mode1_file_turns
    }

    fn mark_seen(&self, backoff: &PollBackoff, handle: &RuntimeHandle, state: RuntimeState) {
        backoff.observed(&handle.task_id, &format!("{state:?}"));
        if state.is_final() {
            backoff.forget(&handle.task_id);
            lock(&self.ended).remove(&handle.task_id);
            if let Some(k) = &handle.session_key {
                lock(&self.up).first_read.unconfirmed.remove(k);
                let id = handle
                    .task_id
                    .strip_prefix(FOLLOW_PREFIX)
                    .unwrap_or(&handle.task_id);
                self.journal.mark_done(k, id);
            }
        }
    }

    async fn task_status(&self, handle: &RuntimeHandle) -> Result<RuntimeUpdate, AdapterError> {
        let key = handle
            .session_key
            .as_deref()
            .ok_or_else(|| AdapterError::Protocol("handle has no session key".into()))?;
        let (peer, _) = parse_session_key(&self.cfg.agent_id, key)
            .ok_or_else(|| AdapterError::Protocol("not this agent's session key".into()))?;
        let token = self
            .token_of(peer)
            .ok_or_else(|| AdapterError::Protocol("peer has no token any more".into()))?;
        self.task_status_for(handle, peer, &token).await
    }

    /// [`Self::task_status`] for `peer` with `token` (a copy's own peer),
    /// the state marked as seen.
    async fn task_status_for(
        &self,
        handle: &RuntimeHandle,
        peer: &str,
        token: &str,
    ) -> Result<RuntimeUpdate, AdapterError> {
        let update = self.read_task(handle, peer, token).await?;
        self.mark_seen(&self.backoff, handle, update.state);
        Ok(update)
    }

    /// One poll of the task and the checks on a final answer, the state not
    /// yet marked as seen: the caller decides whether the result may be
    /// delivered ([`copy_turns::CopyTurns`] holds it for `check_session`).
    async fn read_task(
        &self,
        handle: &RuntimeHandle,
        peer: &str,
        token: &str,
    ) -> Result<RuntimeUpdate, AdapterError> {
        let key = handle
            .session_key
            .as_deref()
            .ok_or_else(|| AdapterError::Protocol("handle has no session key".into()))?;
        self.backoff.wait(&handle.task_id).await;
        let body = rpc::get_task(&new_id(), &handle.task_id);
        let mut update = match self.read_call(peer, token, &body).await {
            Ok(v) => rpc::task_of_get(&v)?.update()?,
            // The task is finished but its reply is over OpenClaw's limit:
            // every GetTask fails the same way, so it is final.
            Err(AdapterError::ResponseTooLarge) => {
                RuntimeUpdate::state(RuntimeState::Failed(RuntimeFailure::ResponseTooLarge))
            }
            Err(e) => {
                if e == AdapterError::NotFound {
                    self.backoff.forget(&handle.task_id);
                }
                return Err(e);
            }
        };
        // What the agent said reaches A only once the turn is seen in the
        // shared agent's own session: OpenClaw's A2A task does not say
        // which agent or session ran it.
        if matches!(
            update.state,
            RuntimeState::Completed | RuntimeState::InputRequired
        ) && let Some(why) = match self.gateway_changed(key, &handle.task_id).await? {
            Some(why) => Some(why),
            None => self.ran_in_own_session(key, &handle.task_id).await?,
        } {
            // This task fails, and only this one. The gateway's live config
            // is checked again at the next readiness check (one check
            // however many tasks fail): if it no longer holds, that check
            // refuses, as any live check does, until it holds again.
            batonly_core::elog!(
                "batonly-connector: warning: OpenClaw task {}: {}; the task fails without its result, and the live config is checked again",
                handle.task_id,
                batonly_core::log::untrusted(&why)
            );
            update = RuntimeUpdate::state(RuntimeState::Failed(RuntimeFailure::Error));
            lock(&self.up).check_live_again();
        }
        // From 2026.11.10 OpenClaw keeps finished A2A tasks across a restart.
        // A graceful restart aborts the running task and it comes back
        // failed ("agent run aborted for restart") while OpenClaw resumes
        // the session with a prompt of its own: that is not a failure of
        // A's message but a turn that may still run, so it is reported as a
        // task OpenClaw lost, which the core resolves with `follow_session`
        // (interrupted, `runtime_may_continue`).
        if update.state == RuntimeState::Failed(RuntimeFailure::Error) {
            // The two guessed rules (the failure text names the restart; the
            // session still runs the turn) apply only on a gateway that
            // reports 2026.11.10 or later, the release that fails a task for
            // a restart. Before it (2026.11.3, 2026.11.5) they could turn an
            // ordinary failure polled while `chat.history` still counts the
            // run active into a lost task: those releases behave as before.
            let guess = self.reports_restart_failures();
            // The substring match is on OpenClaw's own failure text for the
            // dispatch, which can carry other error text; narrow it to the
            // exact text once it is recorded on a live 2026.11.10 gateway.
            let said_restart = guess
                && update.message.as_ref().is_some_and(|m| {
                    m.parts
                        .iter()
                        .filter_map(|p| p.text.as_deref())
                        .any(session::says_restart_abort)
                });
            if self
                .cut_off_by_restart(key, &handle.task_id, said_restart, guess)
                .await?
            {
                self.backoff.forget(&handle.task_id);
                return Err(AdapterError::NotFound);
            }
        }
        Ok(update)
    }

    /// Whether the gateway reports OpenClaw 2026.11.10 or later (the
    /// gateway's own version, else the CLI's): the release that fails a task
    /// for a restart and resumes the session. An unknown or pre-release
    /// version counts as older.
    fn reports_restart_failures(&self) -> bool {
        let up = lock(&self.up);
        let v = up.gateway_version.as_deref().or(up.cli_version.as_deref());
        v.and_then(release_version) >= Some((2026, 11, 10))
    }

    /// Whether a failed task `task_id` is a turn cut off by a graceful
    /// restart, which may still run (so it must not be reported failed):
    /// the session shows it ([`Turn::Restarted`]), or, when `guess` (a
    /// gateway of 2026.11.10 or later), the session is still
    /// running that very turn (a failed task whose turn is still going),
    /// or the failed task itself says it was aborted for the restart
    /// (`said_restart`) and the session does not show a reply for it. The
    /// last two cover the 2026.11.10 shapes where `chat.history` removed
    /// the abort code and the resumed run has not answered yet (the turn
    /// reads Running, or ended without a mark): only those two are guessed
    /// from other evidence; a failed task with neither stays failed, as on
    /// 2026.11.3.
    ///
    /// A transcript call without an answer is an error, so the poll is
    /// repeated, unless the task itself says it was aborted for the restart
    /// (then it is lost whatever the read says); a session or message that
    /// is not there shows no restart by itself.
    async fn cut_off_by_restart(
        &self,
        key: &str,
        task_id: &str,
        said_restart: bool,
        guess: bool,
    ) -> Result<bool, AdapterError> {
        let Some(message_id) = self.journal.message_of_task(key, task_id) else {
            return Ok(said_restart);
        };
        let history = match self.control.chat_history(key, HISTORY_LIMIT).await {
            Ok(h) => h,
            Err(_) if said_restart => return Ok(true),
            Err(e) => return Err(e),
        };
        let Some(history) = history else {
            return Ok(said_restart);
        };
        let idem = self.idempotency_key(key, &message_id);
        let turn = session::turn_of(
            &history,
            session::Ours {
                message_id: &message_id,
                idempotency_key: idem.as_deref(),
            },
        );
        Ok(match turn {
            Turn::Restarted { .. } => true,
            Turn::Running => guess,
            Turn::Ended | Turn::Unclear | Turn::Absent { .. } => said_restart,
            Turn::Replied(_) => false,
        })
    }

    /// OC-07: why a final answer for OpenClaw task `task_id` in session
    /// `key` is not from the gateway process the task was sent to (its
    /// `status` pid now is another, or none), or `None` when it is, or when
    /// the pid at the send is not known. A `status` call without an answer
    /// is an error, so the poll is repeated.
    async fn gateway_changed(
        &self,
        key: &str,
        task_id: &str,
    ) -> Result<Option<String>, AdapterError> {
        let Some(sent_to) = self.journal.gateway_pid_of_task(key, task_id) else {
            return Ok(None);
        };
        let now = self.control.gateway_status().await?.pid;
        if now == Some(sent_to) {
            return Ok(None);
        }
        Ok(Some(format!(
            "the gateway process changed while it ran (pid {sent_to}, now {})",
            now.map_or_else(|| "none named".to_owned(), |p| p.to_string())
        )))
    }

    /// Whether OpenClaw task `task_id` ran in session `key`, the one the
    /// adapter sent it for: `None` if the session holds the task's message
    /// ([`session::holds`]: its `messageId` or idempotency key, recorded no
    /// earlier than the journal's send time), else why not. An unknown
    /// session, a message missing from it, or a task the journal has no
    /// message for fails the task, never a skip. A transcript call without
    /// an answer is an error, so the poll is repeated. Run once per task:
    /// only on the final states that carry the agent's words.
    async fn ran_in_own_session(
        &self,
        key: &str,
        task_id: &str,
    ) -> Result<Option<String>, AdapterError> {
        let Some(message_id) = self.journal.message_of_task(key, task_id) else {
            return Ok(Some(
                "no record of the message sent, so the session that ran it cannot be confirmed"
                    .to_owned(),
            ));
        };
        let not_before = self
            .journal
            .sent_at(key, &message_id)
            .map_or(i64::MAX, |t| t.saturating_sub(RECORD_SLACK_MS));
        let Some(history) = self.control.chat_history(key, HISTORY_LIMIT).await? else {
            return Ok(Some(
                "OpenClaw does not know the agent's own session the task was sent for".to_owned(),
            ));
        };
        let idem = self.idempotency_key(key, &message_id);
        let ours = session::Ours {
            message_id: &message_id,
            idempotency_key: idem.as_deref(),
        };
        if !session::holds(&history, ours, not_before) {
            return Ok(Some(
                "its message is not in the agent's own session the task was sent for".to_owned(),
            ));
        }
        Ok(None)
    }

    /// Warn (once, at start) about strings in B's other channels that
    /// OpenClaw would read as the shared agent's ID but that the lockdown
    /// does not refuse ([`crate::lockdown::openclaw_channel_warnings`]).
    fn warn_channel_spellings(&self) {
        let Ok((_, root)) = read_config(&self.cfg.config_path) else {
            return;
        };
        let at = crate::lockdown::openclaw_channel_warnings(&root, &self.cfg.agent_id);
        if !at.is_empty() {
            batonly_core::elog!(
                "batonly-connector: warning: {} read as the shared agent's ID ({}) to OpenClaw; if any of them selects an agent, change it",
                at.join(", "),
                self.cfg.agent_id
            );
        }
    }

    /// The idempotency key OpenClaw records on message `message_id` sent
    /// in our session `key` ([`session::channel_idempotency_key`]).
    fn idempotency_key(&self, key: &str, message_id: &str) -> Option<String> {
        // The shared agent's key, or a copy's (its peer is the copy).
        parse_session_key(&self.cfg.agent_id, key)
            .map(|(peer, _)| peer.to_owned())
            .or_else(|| {
                instances::parse_instance_session_key(key).map(|(id, _)| id.as_str().to_owned())
            })
            .map(|peer| session::channel_idempotency_key(&peer, message_id))
    }

    /// The state of a turn followed in its session transcript.
    async fn followed_status(&self, handle: &RuntimeHandle) -> Result<RuntimeUpdate, AdapterError> {
        let update = self.read_followed(handle).await?;
        self.mark_seen(&self.follow_backoff, handle, update.state);
        Ok(update)
    }

    /// [`Self::followed_status`], the state not yet marked as seen (a
    /// copy's result is held for `check_session` first).
    async fn read_followed(&self, handle: &RuntimeHandle) -> Result<RuntimeUpdate, AdapterError> {
        let message_id = handle.task_id.trim_start_matches(FOLLOW_PREFIX);
        let key = handle
            .session_key
            .as_deref()
            .ok_or_else(|| AdapterError::Protocol("handle has no session key".into()))?;
        self.follow_backoff.wait(&handle.task_id).await;
        let Some(history) = self.control.chat_history(key, HISTORY_LIMIT).await? else {
            lock(&self.ended).remove(&handle.task_id);
            return Err(AdapterError::NotFound);
        };
        let idem = self.idempotency_key(key, message_id);
        let turn = session::turn_of(
            &history,
            session::Ours {
                message_id,
                idempotency_key: idem.as_deref(),
            },
        );
        let turn = if turn == Turn::Ended && !self.ended_long_enough(&handle.task_id) {
            // Recovery may not have restarted it yet.
            Turn::Running
        } else {
            if turn != Turn::Ended {
                lock(&self.ended).remove(&handle.task_id);
            }
            turn
        };
        // The deadline only gives up on a turn still in progress (or not in
        // view); a reply that is already there is always delivered.
        let in_progress = matches!(turn, Turn::Running | Turn::Unclear | Turn::Absent { .. });
        if in_progress && self.past_follow_deadline(key, message_id) {
            // Give up: the journal entry is closed, so the core's
            // follow_session sees no candidate and ends the task interrupted
            // with runtime_may_continue.
            self.journal.mark_done(key, message_id);
            self.follow_backoff.forget(&handle.task_id);
            lock(&self.ended).remove(&handle.task_id);
            return Err(AdapterError::NotFound);
        }
        let update = match turn {
            Turn::Absent {
                complete: true,
                idle: true,
            } => return Err(AdapterError::NotFound),
            // A graceful restart cut the turn off and OpenClaw resumed the
            // session with a prompt of its own: the core asks
            // `follow_session` (Unknown) and ends the task interrupted.
            Turn::Restarted { .. } => {
                self.follow_backoff.forget(&handle.task_id);
                lock(&self.ended).remove(&handle.task_id);
                return Err(AdapterError::NotFound);
            }
            // A run is active, the view is cut off, or OpenClaw did not say:
            // keep following.
            Turn::Absent { .. } | Turn::Unclear | Turn::Running => {
                RuntimeUpdate::state(RuntimeState::Working)
            }
            Turn::Replied(text) if text.len() > OPENCLAW_BODY_CAP => {
                // Same limit as the A2A path, so results do not depend on
                // whether OpenClaw restarted.
                RuntimeUpdate::state(RuntimeState::Failed(RuntimeFailure::ResponseTooLarge))
            }
            Turn::Replied(text) => RuntimeUpdate {
                state: RuntimeState::Completed,
                message: None,
                artifacts: vec![Artifact {
                    artifact_id: new_id(),
                    name: None,
                    description: None,
                    parts: vec![Part::text(text)],
                    metadata: None,
                    extensions: Vec::new(),
                }],
            },
            Turn::Ended => RuntimeUpdate::state(RuntimeState::Failed(RuntimeFailure::Error)),
        };
        // OC-07: a reply read from another gateway process than the one the
        // turn was found in is not delivered.
        // Recorded in the journal when the turn was found, so it holds over a
        // connector restart too.
        let found_in = self.journal.gateway_pid_of_message(key, message_id);
        let update = match found_in {
            Some(found_in) if update.state == RuntimeState::Completed => {
                let now = self.control.gateway_status().await?.pid;
                if now == Some(found_in) {
                    update
                } else {
                    batonly_core::elog!(
                        "batonly-connector: warning: OpenClaw task {}: the gateway process changed while the turn was followed (pid {found_in}, now {}); the task fails without its result",
                        handle.task_id,
                        now.map_or_else(|| "none named".to_owned(), |p| p.to_string())
                    );
                    lock(&self.up).check_live_again();
                    RuntimeUpdate::state(RuntimeState::Failed(RuntimeFailure::Error))
                }
            }
            _ => update,
        };
        // A reply that starts with the question marker is a question here
        // too, as on the A2A path (C22), once OC-07 has let it through.
        Ok(rpc::marked_question(update))
    }

    /// Whether a followed turn has run past [`OpenClawConfig::follow_deadline`]
    /// since its message was sent (from the durable journal). Unknown send
    /// times never expire.
    fn past_follow_deadline(&self, key: &str, message_id: &str) -> bool {
        let Some(at) = self.journal.sent_at(key, message_id) else {
            return false;
        };
        let age_ms = Timestamp::now().unix_millis().saturating_sub(at);
        u128::try_from(age_ms).is_ok_and(|a| a >= self.cfg.follow_deadline.as_millis())
    }

    /// Count one "ended without a reply" observation of a followed turn;
    /// true once it has lasted [`OpenClawConfig::ended_grace`] and
    /// [`OpenClawConfig::ended_polls`] polls.
    fn ended_long_enough(&self, task_id: &str) -> bool {
        let mut ended = lock(&self.ended);
        let e = ended
            .entry(task_id.to_owned())
            .or_insert((tokio::time::Instant::now(), 0));
        e.1 += 1;
        e.0.elapsed() >= self.cfg.ended_grace && e.1 >= self.cfg.ended_polls
    }

    /// Stop the turn of `handle` (cancel, revocation, caps, wall clock):
    /// OpenClaw's `CancelTask` is `-32004`, so the adapter aborts the
    /// session's run from the operator side (`sessions.abort`), then reads
    /// the transcript until the session has no active run. It reports the
    /// turn stopped only once it has seen that, within
    /// [`OpenClawConfig::stop_wait`]:
    ///
    /// - the turn is running (our message is the session's latest peer
    ///   turn and a run is active): abort the runs the session lists
    ///   (`activeRunIds`; the whole session if it lists none), and again
    ///   every few seconds, by run ID only, while one of those still runs, so
    ///   a later run in the session (the next task's) is never hit;
    /// - the turn has a reply: it is over, stopped;
    /// - the turn ended without a reply after an abort: stopped;
    /// - it ended without a reply and no abort was needed: stopped only if
    ///   it was sent in this gateway's life (after the adapter's
    ///   `Up.since`, and OpenClaw still knows its A2A task, which a restart
    ///   forgets). Otherwise (a followed turn, or a gateway restarted under
    ///   the handle) session recovery may still re-run it: wait, and abort
    ///   if a run appears; recovery starts within `ended_grace` (30 s),
    ///   longer than the wait, so such a turn is normally not stopped;
    /// - our message is not in view yet (still queued, or the session not
    ///   created): wait for it.
    ///
    /// A turn already over needs no abort for its subagents either: the
    /// lockdown denies `sessions_spawn` and `subagents` to the shared agent
    /// ([`crate::lockdown::OPENCLAW_REVIEWED_DENY`]), so it has none.
    ///
    /// Anything else (no session key, a message the journal does not know,
    /// an abort OpenClaw refuses, or the wait running out) is
    /// [`CancelOutcome::NOT_STOPPED`]. The wait is `stop_wait` plus at most
    /// one read after an abort; one CLI call can take up to its own
    /// `call_timeout`, so the bound that holds is the core's
    /// `cancel_timeout`.
    ///
    /// Its reads are not retried ([`retry::without_retries`]): the loop
    /// already reads again until its wait is over, and a cancel holds up
    /// the loops that wait for it (#528).
    async fn stop_turn(&self, handle: &RuntimeHandle) -> Result<CancelOutcome, AdapterError> {
        retry::without_retries(self.stop_turn_reads(&self.cfg.agent_id, handle)).await
    }

    /// [`Self::stop_turn`] for a turn of agent `agent_id` (a Mode 3 slot's:
    /// [`slot_turns::SlotTurns`]), whose session key must be that agent's.
    async fn stop_turn_of(
        &self,
        agent_id: &str,
        handle: &RuntimeHandle,
    ) -> Result<CancelOutcome, AdapterError> {
        retry::without_retries(self.stop_turn_reads(agent_id, handle)).await
    }

    /// [`Self::stop_turn`]'s work, for a turn in a session of `agent_id`.
    async fn stop_turn_reads(
        &self,
        agent_id: &str,
        handle: &RuntimeHandle,
    ) -> Result<CancelOutcome, AdapterError> {
        let Some(key) = handle.session_key.as_deref() else {
            return Ok(CancelOutcome::NOT_STOPPED);
        };
        if parse_session_key(agent_id, key).is_none() {
            return Ok(CancelOutcome::NOT_STOPPED);
        }
        let followed = handle.task_id.starts_with(FOLLOW_PREFIX);
        let message_id = match handle.task_id.strip_prefix(FOLLOW_PREFIX) {
            Some(m) => Some(m.to_owned()),
            None => self.journal.message_of_task(key, &handle.task_id),
        };
        let Some(message_id) = message_id else {
            return Ok(CancelOutcome::NOT_STOPPED);
        };
        let idem = self.idempotency_key(key, &message_id);
        let deadline = tokio::time::Instant::now() + self.cfg.stop_wait;
        let stopped = CancelOutcome {
            runtime_stopped: true,
            runtime_may_continue: false,
        };
        // When the latest abort went out, and the runs it named (empty: the
        // session was aborted without a run ID, and is not aborted again).
        let mut aborted: Option<(tokio::time::Instant, Vec<String>)> = None;
        // Whether a turn that ended by itself was sent in this gateway's
        // life; asked once.
        let mut this_gateway: Option<bool> = None;
        // Whether the transcript was read after the latest abort: a slow
        // CLI must not run the wait out between an abort and the read that
        // would see it worked, so the deadline waits for that one read.
        let mut checked;
        loop {
            // A failed read is retried until the deadline.
            let (turn, active) = match self.control.chat_history(key, HISTORY_LIMIT).await {
                Ok(Some(h)) => (
                    Some(session::turn_of(
                        &h,
                        session::Ours {
                            message_id: &message_id,
                            idempotency_key: idem.as_deref(),
                        },
                    )),
                    session::active_run_ids(&h).unwrap_or_default(),
                ),
                Ok(None) | Err(_) => (None, Vec::new()),
            };
            checked = true;
            match turn {
                // The resumed run continues the task's work: stop it too.
                Some(Turn::Running | Turn::Restarted { running: true }) => {
                    let targets: Option<Vec<Option<String>>> = match &aborted {
                        // First abort: the runs active now, or the session.
                        None if active.is_empty() => Some(vec![None]),
                        None => Some(active.iter().cloned().map(Some).collect()),
                        // Again only for those runs, if one still runs.
                        Some((at, ids)) if at.elapsed() >= REABORT_EVERY => {
                            let still: Vec<Option<String>> = ids
                                .iter()
                                .filter(|i| active.contains(i))
                                .cloned()
                                .map(Some)
                                .collect();
                            (!still.is_empty()).then_some(still)
                        }
                        Some(_) => None,
                    };
                    if let Some(targets) = targets {
                        for run in &targets {
                            if let Err(e) = self
                                .control
                                .abort_session(agent_id, key, run.as_deref())
                                .await
                            {
                                warn_not_stopped(&handle.task_id, &e);
                                return Ok(CancelOutcome::NOT_STOPPED);
                            }
                        }
                        let ids = targets.into_iter().flatten().collect();
                        aborted = Some((tokio::time::Instant::now(), ids));
                        checked = false;
                    }
                }
                Some(Turn::Replied(_) | Turn::Restarted { running: false }) => {
                    self.journal.mark_done(key, &message_id);
                    return Ok(stopped);
                }
                Some(Turn::Ended) if aborted.is_some() => {
                    self.journal.mark_done(key, &message_id);
                    return Ok(stopped);
                }
                Some(Turn::Ended) if !followed => {
                    if this_gateway.is_none() {
                        this_gateway =
                            Some(self.sent_in_this_gateway(handle, key, &message_id).await);
                    }
                    if this_gateway == Some(true) {
                        self.journal.mark_done(key, &message_id);
                        return Ok(stopped);
                    }
                }
                _ => {}
            }
            if checked && tokio::time::Instant::now() >= deadline {
                return Ok(CancelOutcome::NOT_STOPPED);
            }
            tokio::time::sleep(self.cfg.stop_poll).await;
        }
    }

    /// Whether the turn of `handle` (an A2A task, not a followed turn) was
    /// sent to the gateway running now: its message went out after the
    /// adapter last saw the gateway come up, and OpenClaw still knows the
    /// task (a restart, or an A2A channel reload, forgets every task).
    async fn sent_in_this_gateway(
        &self,
        handle: &RuntimeHandle,
        key: &str,
        message_id: &str,
    ) -> bool {
        let since = lock(&self.up).since.map(|s| s.1.unix_millis());
        let sent = self.journal.sent_at(key, message_id);
        if !matches!((since, sent), (Some(up), Some(at)) if at >= up) {
            return false;
        }
        self.task_status(handle).await.is_ok()
    }
}

/// How often [`OpenClawAdapter::stop_turn`] repeats `sessions.abort` while
/// the turn still runs.
const REABORT_EVERY: Duration = Duration::from_secs(3);

/// Lock a mutex, recovering from poisoning (the data is plain state).
/// The UTF-8 bytes of the text OpenClaw joins from `parts`.
fn inline_bytes(parts: &[Value]) -> usize {
    parts
        .iter()
        .map(|p| match (p.get("text"), p.get("data")) {
            (Some(Value::String(t)), _) => t.len() + 1,
            (_, Some(d)) => d.to_string().len() + 1,
            _ => 0,
        })
        .sum()
}

/// A file turn failed before A's message was sent: nothing of A's task
/// ran, so the task can be sent again.
fn file_turn_failed(k: usize, e: &AdapterError) -> AdapterError {
    match e {
        AdapterError::Unavailable(_)
        | AdapterError::RequestTooLarge
        | AdapterError::RateLimited => e.clone(),
        e => AdapterError::Protocol(format!("file part {}: {e}", k + 1)),
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Why [`OpenClawAdapter::verify_live`] failed.
///
/// - **Unreachable:** a gateway call got no answer ([`unreachable`]): the
///   CLI could not start, timed out or could not be read, or OpenClaw's
///   failure envelope names a transport code (`UNKNOWN`, which OpenClaw
///   gives for a down or hung gateway, `UNAVAILABLE`, `TIMEOUT`, or any
///   failure marked retryable). Retrying can fix it: the adapter is
///   unavailable (not refused) and the check runs again, so the connector
///   waits within its readiness window (180 s; it can overrun by up to one
///   CLI call timeout, 60 s, when the gateway hangs).
/// - **Refused:** the gateway answered and what it runs differs from the
///   template or the lockdown, or it answered something that cannot be
///   checked: a failure code such as `UNAUTHORIZED`, output that is not
///   JSON, a `config.get` without an object `runtimeConfig`, a reply over
///   the size cap. Retrying will not fix it: fail closed at once.
#[derive(Debug)]
enum LiveError {
    Refused(TemplateError),
    Unreachable(String),
}

impl LiveError {
    /// A failed gateway call for the check of `what`.
    fn call(what: &str, e: &AdapterError) -> Self {
        if is_unreachable(e) {
            Self::Unreachable(format!("{what}: {e}"))
        } else {
            Self::Refused(TemplateError::LiveCheck(format!("{what}: {e}")))
        }
    }

    /// The gateway answered something other than the template.
    fn mismatch(why: String) -> Self {
        Self::Refused(TemplateError::Mismatch(why))
    }
}

impl From<TemplateError> for LiveError {
    fn from(e: TemplateError) -> Self {
        Self::Refused(e)
    }
}

/// A live check this long or longer is named in the log ([`OpenClawAdapter::check_live`]).
const SLOW_LIVE_CHECK: Duration = Duration::from_secs(5);

/// Sessions [`OpenClawAdapter::effective_for_some_session`] tries.
const EFFECTIVE_SESSION_TRIES: usize = 5;

/// Whether a CLI failure names an unknown session by its code alone.
/// OpenClaw 2026.11.3 answers `tools.effective` for an unknown key with
/// the generic `INVALID_REQUEST` instead ("unknown session key …", checked
/// live, #107): see [`is_invalid_request`].
fn is_unknown_session(e: &AdapterError) -> bool {
    matches!(e, AdapterError::NotFound)
        || matches!(e, AdapterError::Unavailable(m)
            if m.contains("NOT_FOUND") || m.contains("UNKNOWN_SESSION"))
}

/// Whether a CLI failure is OpenClaw's generic `INVALID_REQUEST`, which
/// may or may not mean an unknown session (OC-06).
fn is_invalid_request(e: &AdapterError) -> bool {
    matches!(e, AdapterError::Unavailable(m) if m.contains("INVALID_REQUEST"))
}

/// Messages read per transcript call (OpenClaw pages by `limit`; a turn
/// further back than this is treated as out of view, never as absent).
const HISTORY_LIMIT: u32 = 1000;

/// Mode 3: the slot part of the template the adapter built from `cfg` will
/// have (`None` without slots), for the copies' [`instances::InstancesConfig::slots`]:
/// the copies and the adapter must read one slot set (B2-02), so whoever
/// builds both takes it from here, from the config file as it is now.
///
/// # Errors
///
/// The config file cannot be read, or the slots are unusable.
pub fn slot_template_for(
    cfg: &OpenClawConfig,
) -> Result<Option<slots::SlotTemplate>, TemplateError> {
    let Some(sc) = &cfg.mode3_slots else {
        return Ok(None);
    };
    let current = read_config(&cfg.config_path)?;
    Ok(Some(
        slots::SlotPool::new(sc, &current.1, cfg.mode2.as_ref())?.template(),
    ))
}

fn read_config(path: &Path) -> Result<(String, Value), TemplateError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| TemplateError::Read(format!("{}: {e}", path.display())))?;
    let v: Value = json5::from_str(&text).map_err(|e| TemplateError::Read(e.to_string()))?;
    Ok((text, v))
}

#[async_trait]
impl RuntimeAdapter for OpenClawAdapter {
    fn info(&self) -> RuntimeInfo {
        let up = self
            .up
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        RuntimeInfo {
            kind: "openclaw".to_owned(),
            version: up.version.clone().unwrap_or_else(|| "unknown".to_owned()),
        }
    }

    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            protocol: RuntimeProtocol::A2aV1_0,
            streaming: false,
            push: false,
            cancel: CancelSupport::Stops,
            file_parts: false,
            task_continuation: false,
            max_inline_text_bytes: MAX_INLINE_TEXT_BYTES,
            keeps_tasks_across_restart: false,
            may_resume_after_restart: true,
            poll_interval: self.cfg.poll_initial,
        }
    }

    /// The shared agent's models and the logins they can use (#525). Mode
    /// 2 points the entry at the loopback proxy: nothing to check then.
    fn subscription_check(&self) -> Option<crate::runtime::SubscriptionCheck> {
        use crate::runtime::subscription::{Detection, OpenClawScope, detect_openclaw};
        if self.cfg.mode2.is_some() {
            return None;
        }
        let scope = OpenClawScope::resolve(
            self.cfg.state_dir.as_deref(),
            &self.cfg.config_path,
            &self.cfg.agent_id,
            &|k| std::env::var_os(k),
        );
        let seen = Arc::clone(&self.subscription_seen);
        Some(Box::new(move || {
            let d = match scope {
                Some(s) => detect_openclaw(&s),
                None => Detection::not_checked(
                    "no home directory to find OpenClaw's state directory in; set [runtime] state_dir",
                ),
            };
            *lock(&seen) = Some(d.clone());
            d
        }))
    }

    // The readiness steps read in order: deferred entry (OC-03), lockdown,
    // live check, subscription re-check (#525), Agent Card and version.
    #[allow(clippy::too_many_lines)]
    async fn readiness(&self) -> Readiness {
        // With copies: nothing is written or served before the copies are
        // synced as a whole (the template would lack the ones the config
        // holds, and a write could overwrite them), and a later whole-sync
        // failure stops serving until one succeeds again (G4).
        if self.instances.as_ref().is_some_and(|i| !i.is_synced()) {
            lock(&self.up).since = None;
            // C87 (#1772): with copies the gateway itself may be down, and
            // the copies' sync cannot succeed then. Say the gateway does not
            // answer (so the with-copies waiting line shows) rather than the
            // copies' own "not synced" reason; a gateway that answers leaves
            // the sync to say its own reason (a config mismatch with the
            // gateway up is not "gateway down").
            if self.control.gateway_version().await.is_err() {
                return Readiness::Unavailable(format!(
                    "{}; the per-requester copies wait for it",
                    crate::runtime::GATEWAY_UNREACHABLE
                ));
            }
            return Readiness::Unavailable(NOT_SYNCED.to_owned());
        }
        if let Err(r) = Box::pin(self.finish_deferred()).await {
            lock(&self.up).since = None;
            return r;
        }
        // With copies the file, the template and the disk are read in one
        // state: under the lock the copies' writes take.
        let verified = if self.instances.is_some() {
            Box::pin(self.verify_now_locked()).await
        } else {
            self.verify_now().map_err(|e| {
                Readiness::Unavailable(format!("{}{e}", crate::runtime::LOCKDOWN_PREFIX))
            })
        };
        if let Err(r) = verified {
            lock(&self.up).since = None;
            return r;
        }
        let due = lock(&self.up)
            .live_ok_at
            .is_none_or(|t| t.elapsed() >= self.cfg.live_check_interval);
        if due && let Err(r) = self.check_live().await {
            return r;
        }
        if due {
            self.recheck_subscription().await;
        }
        let card = self.agent_card().await;
        let unreachable = || {
            self.up
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .since = None;
            Readiness::Unavailable(crate::runtime::GATEWAY_NOT_REACHABLE.to_owned())
        };
        let Ok(card) = card else {
            return unreachable();
        };
        let version = if card.status == StatusCode::NOT_FOUND {
            // OpenClaw starts the A2A channel (and its Agent Card) only once
            // a peer is configured (spike #72). Without peers there is
            // nothing to serve yet; the first submission adds one and waits
            // for its token.
            if !self.peers_snapshot().is_empty() || self.has_copy_peers() {
                return Readiness::WarmingUp;
            }
            None
        } else {
            let Some(card) = card
                .status
                .is_success()
                .then(|| serde_json::from_slice::<Value>(&card.body).ok())
                .flatten()
            else {
                return unreachable();
            };
            let version = card
                .get("version")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            if parse_version(&version).is_none_or(|v| v < MIN_VERSION) {
                return Readiness::Unavailable(format!(
                    "OpenClaw {version:?} is older than {}.{}.{} or unreadable",
                    MIN_VERSION.0, MIN_VERSION.1, MIN_VERSION.2
                ));
            }
            if let Err(e) = self.review_card_version(&version) {
                return Readiness::Unavailable(format!("{}{e}", crate::runtime::LOCKDOWN_PREFIX));
            }
            let skills: Vec<&str> = card
                .get("skills")
                .and_then(Value::as_array)
                .map(|s| {
                    s.iter()
                        .filter_map(|s| s.get("id").and_then(Value::as_str))
                        .collect()
                })
                .unwrap_or_default();
            // The shared agent and the Mode 3 slots. OpenClaw lists the
            // exposed agents in `agents.entries` order
            // (`listAgentIds(config).filter(exposed)`), not in
            // `exposeAgents` order, so compare them as a set.
            // With copies the shared agent is not exposed: the dead end is.
            let mut want: Vec<&str> = vec![if self.instances.is_some() {
                instances::NONE_AGENT
            } else {
                self.cfg.agent_id.as_str()
            }];
            if let Some(p) = &self.slots {
                want.extend(p.ids().iter().map(String::as_str));
            }
            let mut got = skills.clone();
            got.sort_unstable();
            want.sort_unstable();
            if got != want {
                // The A2A channel serves the old config (not reloaded yet) or
                // exposes other agents.
                return Readiness::WarmingUp;
            }
            Some(version)
        };
        let mut up = self
            .up
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if version.is_some() {
            up.version = version;
            if let Some(i) = &self.instances {
                i.set_era(heartbeat_era(&up));
                i.set_tools_profile(tools_profile_rule(&up));
            }
        }
        if up.since.is_none()
            && let Some(p) = &self.slots
        {
            // The gateway is (back) up: its restart recovery may resume
            // sessions for a while, so no slot is freed before it ends.
            p.note_gateway_up();
        }
        let since = *up
            .since
            .get_or_insert_with(|| (tokio::time::Instant::now(), Timestamp::now()));
        if since.0.elapsed() < self.cfg.settle {
            return Readiness::WarmingUp;
        }
        Readiness::Ready { since: since.1 }
    }

    /// OpenClaw 2026.11.3's default queue mode (`steer`) folds a second
    /// message in a session into the running turn (#449). The shared
    /// entry's queue mode stays as it is (the lockdown pins the entry's
    /// exact shape); the core runs one task per context instead.
    fn one_turn_per_context(&self) -> bool {
        true
    }

    /// The session's run state in `chat.history` (`hasActiveRun`,
    /// `activeRunIds`), as the stop reads it. A task without a session key
    /// (none in its checkpoint or handle; the adapter always sets one, so
    /// only a record from before) or one OpenClaw does not answer for
    /// cannot be told: the core waits out its grace and then leaves that
    /// runtime context.
    async fn context_idle(
        &self,
        session_key: Option<&str>,
        handle: Option<&RuntimeHandle>,
    ) -> Option<bool> {
        let key = session_key.or_else(|| handle.and_then(|h| h.session_key.as_deref()))?;
        parse_session_key(&self.cfg.agent_id, key)?;
        idle_in_history(&self.control.chat_history(key, 1).await)
    }

    fn session_key(&self, submission: &RuntimeSubmission) -> Option<String> {
        Some(session_key(
            &self.cfg.agent_id,
            &peer_name(&submission.peer),
            &submission.runtime_context_id,
        ))
    }

    async fn submit(&self, submission: RuntimeSubmission) -> Result<RuntimeHandle, AdapterError> {
        // Fail closed: a Mode 3 task never runs in B's shared agent. Its
        // attempt has its own adapter ([`slot_turns::SlotTurns`]) behind
        // the Mode 3 router; this is the second line behind that router.
        if submission.mode == batonly_core::types::Mode::AHostsExecution {
            return Err(AdapterError::Unsupported(
                "a Mode 3 task on the shared OpenClaw agent",
            ));
        }
        // Fail closed: this adapter serves exactly one OpenClaw agent.
        if openclaw_agent_id(&submission.agent_id) != self.cfg.agent_id {
            return Err(AdapterError::Unsupported(
                "a submission for an agent this OpenClaw adapter does not serve",
            ));
        }
        let (mut message, file_turns) =
            Self::wire_message(&submission, self.file_turns_for(submission.mode))?;
        // Item F3: whether this peer's token was new, and how long OpenClaw took to accept it (the card's own wait is on
        // the connector's "turn started" line).
        let token_new = self.token_of(&peer_name(&submission.peer)).is_none();
        let provisioning = std::time::Instant::now();
        let (peer, token) = self.provision_peer(&submission.peer).await?;
        batonly_core::elog!(
            "batonly-connector: task {}: turn sent to OpenClaw (peer token new: {}, ready after {:.1} s)",
            crate::notices::short_task(&submission.task_id),
            if token_new { "yes" } else { "no" },
            provisioning.elapsed().as_secs_f64()
        );
        let agent = self.cfg.agent_id.clone();
        self.send_turn(
            (&agent, &peer, &token),
            submission,
            &mut message,
            &file_turns,
            &Lane::Shared,
        )
        .await
    }

    async fn status(&self, handle: &RuntimeHandle) -> Result<RuntimeUpdate, AdapterError> {
        if self.live_refusal().await {
            return Ok(self.stop_refused(handle).await);
        }
        if let Some(key) = &handle.session_key {
            match Box::pin(self.first_read_gate(key)).await {
                FirstRead::Confirmed => {}
                FirstRead::Hold => return Ok(RuntimeUpdate::state(RuntimeState::Working)),
                FirstRead::Refused(_) => return Ok(self.stop_refused(handle).await),
            }
        }
        if handle.task_id.starts_with(FOLLOW_PREFIX) {
            self.followed_status(handle).await
        } else {
            self.task_status(handle).await
        }
    }

    async fn cancel(&self, handle: &RuntimeHandle) -> Result<CancelOutcome, AdapterError> {
        // CancelTask is -32004 and the run goes on (spike #1, finding 6):
        // stop the session's run from the operator side instead.
        self.stop_turn(handle).await
    }

    async fn follow_session(&self, session_key: &str) -> Result<SessionRecovery, AdapterError> {
        let Some((_, context)) = parse_session_key(&self.cfg.agent_id, session_key) else {
            return Ok(SessionRecovery::Unknown);
        };
        self.follow_in(session_key, context).await
    }

    async fn drop_peer(&self, peer: &DeviceId) -> Result<(), AdapterError> {
        let name = peer_name(peer);
        let _guard = self.config_lock.lock().await;
        let mut peers = self.peers_snapshot();
        if peers.remove(&name).is_none() {
            return Ok(());
        }
        self.change_peers(peers).await?;
        lock(&self.confirmed).remove(&name);
        Ok(())
    }

    async fn erase_friend_sessions(
        &self,
        peer: &DeviceId,
        session_keys: &[String],
        whole_peer: bool,
    ) -> Result<(), AdapterError> {
        self.erase_friend_sessions_in_shared(peer, session_keys, whole_peer)
            .await
    }

    fn file_limits(&self) -> Option<super::FileLimits> {
        // UTF-8 text only, inline or in file turns (`wire_message`). A
        // connector with Mode 2 serves Mode 2 only.
        let turns = self.cfg.mode2.is_some() || self.cfg.mode1_file_turns;
        Some(files::limits(
            turns,
            MAX_INLINE_TEXT_BYTES,
            MAX_INLINE_TEXT_BYTES,
        ))
    }
}

impl OpenClawAdapter {
    /// Send A's message (after its file turns) to agent `agent` as `peer`
    /// with `token`: the turn is journaled first, then sent, and its handle
    /// returned. The shared agent's submit and a copy's
    /// ([`copy_turns::CopyTurns`]) are this one path.
    async fn send_turn(
        &self,
        (agent, peer, token): (&str, &str, &str),
        submission: RuntimeSubmission,
        message: &mut Value,
        file_turns: &[String],
        lane: &Lane<'_>,
    ) -> Result<RuntimeHandle, AdapterError> {
        let key = session_key(agent, peer, &submission.runtime_context_id);
        // Never A's own messageId: one the adapter derives (secret-keyed),
        // which a retry sends again.
        let message_id = self.journal.wire_id(&key, &submission.message.message_id);
        message["messageId"] = json!(message_id);
        self.send_file_turns(
            agent,
            peer,
            token,
            &submission,
            &message_id,
            file_turns,
            lane,
        )
        .await?;
        // OC-07: the gateway process the turn goes to, read before the
        // send; a result read later from another process is not this
        // turn's ([`Self::gateway_changed`]). A `status` that gets no answer
        // sends nothing (the task fails resubmittable). A gateway that names
        // no pid is not compared.
        let gateway_pid = self.control.gateway_status().await?.pid;
        self.journal.record(
            &key,
            &message_id,
            Timestamp::now().unix_millis(),
            gateway_pid,
        )?;
        let body = rpc::send_message(&new_id(), message);
        // A repeated messageId returns the same task (spike #1), so a send
        // retried after the rate limit cannot start the turn twice.
        let mut tries = 0;
        let sent = loop {
            match self.call_checked(peer, token, &body).await {
                (Err(AdapterError::RateLimited), _) if tries < 2 => tries += 1,
                r => break r,
            }
        };
        let result = match sent {
            (Ok(v), _) => v,
            (Err(e), true) => {
                // OpenClaw did not take the message: no turn to follow.
                self.journal.mark_done(&key, &message_id);
                return Err(e);
            }
            // Sent, but no clear answer (timeout, broken connection, 5xx):
            // OpenClaw may be running it. The journal entry stays, so
            // follow_session can still find the turn.
            (Err(e), false) => return Err(AdapterError::SubmitOutcomeUnknown(e.to_string())),
        };
        let task = match rpc::task_of_send(&result) {
            Ok(t) => t,
            // An answer we cannot read: the task may exist.
            Err(e) => return Err(AdapterError::SubmitOutcomeUnknown(e.to_string())),
        };
        if task
            .context_id
            .as_deref()
            .is_some_and(|c| c != submission.runtime_context_id)
        {
            // Not the session the journal names: never follow it there.
            self.journal.mark_done(&key, &message_id);
            return Err(AdapterError::Protocol(
                "OpenClaw changed the contextId".into(),
            ));
        }
        self.journal.set_task(&key, &message_id, &task.id);
        // The first poll waits the initial interval.
        self.backoff.observed(&task.id, &task.status.state);
        Ok(RuntimeHandle {
            task_id: task.id,
            context_id: submission.runtime_context_id,
            session_key: Some(key),
        })
    }

    /// [`RuntimeAdapter::follow_session`] for a session key already known to
    /// be the shared agent's or a copy's, in runtime context `context`.
    async fn follow_in(
        &self,
        session_key: &str,
        context: &str,
    ) -> Result<SessionRecovery, AdapterError> {
        // Unfinished entries older than this are stale (twice the follow
        // deadline, at least a day): no turn of theirs is followed any more.
        let stale = (self.cfg.follow_deadline * 2).max(Duration::from_hours(24));
        let since = Timestamp::now()
            .unix_millis()
            .saturating_sub(i64::try_from(stale.as_millis()).unwrap_or(i64::MAX));
        let Some(sent) = self.journal.candidate(session_key, since) else {
            return Ok(SessionRecovery::Unknown);
        };
        if sent.message_id.contains(FILE_TURN_ID) {
            // A file turn, not A's message: its reply ("received part k")
            // is no result, and A's message was never sent.
            return Ok(SessionRecovery::Unknown);
        }
        let Some(history) = self
            .control
            .chat_history(session_key, HISTORY_LIMIT)
            .await?
        else {
            // No such session: OpenClaw never started the turn.
            return Ok(SessionRecovery::NotRunning);
        };
        let follow = || RuntimeHandle {
            task_id: format!("{FOLLOW_PREFIX}{}", sent.message_id),
            context_id: context.to_owned(),
            session_key: Some(session_key.to_owned()),
        };
        let idem = self.idempotency_key(session_key, &sent.message_id);
        let ours = session::Ours {
            message_id: &sent.message_id,
            idempotency_key: idem.as_deref(),
        };
        Ok(match session::turn_of(&history, ours) {
            // Whole history in view, no run active, and our message never
            // arrived: OpenClaw cannot be running it.
            Turn::Absent {
                complete: true,
                idle: true,
            } => SessionRecovery::NotRunning,
            // History cut off, a run active elsewhere in the session, the
            // turn ended without a reply (recovery may still restart it), or
            // OpenClaw did not say: cannot rule a run out.
            // A restart's resume (2026.11.5) runs on its own prompt: its
            // reply is not A's, and it may still be running.
            Turn::Absent { .. } | Turn::Ended | Turn::Unclear | Turn::Restarted { .. } => {
                SessionRecovery::Unknown
            }
            Turn::Running | Turn::Replied(_) => {
                // OC-07: the gateway process the turn is found in; its reply
                // must be read from the same one ([`Self::followed_status`]).
                let pid = self.control.gateway_status().await?.pid;
                self.journal
                    .set_gateway_pid(session_key, &sent.message_id, pid)?;
                SessionRecovery::Following(follow())
            }
        })
    }
}

impl From<TemplateError> for AdapterError {
    fn from(e: TemplateError) -> Self {
        Self::Unavailable(e.to_string())
    }
}

/// Logs an abort OpenClaw refused. Its error can carry OpenClaw's own text
/// (audit CN-06).
fn warn_not_stopped(task_id: &impl std::fmt::Display, e: &impl std::fmt::Display) {
    batonly_core::elog!(
        "batonly-connector: warning: OpenClaw did not stop the turn of task {task_id}: {}",
        batonly_core::log::untrusted(&e.to_string())
    );
}

/// [`RuntimeAdapter::context_idle`] from a session's `chat.history` read:
/// idle when no run is active there, or when OpenClaw has no such session
/// (nothing ran there); `None` when it cannot be told.
fn idle_in_history(read: &Result<Option<Value>, AdapterError>) -> Option<bool> {
    match read {
        Ok(Some(h)) => session::session_active(h).map(|active| !active),
        Ok(None) => Some(true),
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #427: the model-visible skills must be exactly the approved copies
    /// in the shared workspace; a list of another shape fails closed.
    #[test]
    fn the_skill_catalog_is_exactly_the_approved_copies() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("skills");
        for n in ["tone", "elsewhere"] {
            std::fs::create_dir_all(dir.join(n)).unwrap();
            std::fs::write(dir.join(n).join("SKILL.md"), "x").unwrap();
        }
        let own = t.path().join("own/tone/SKILL.md");
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(&own, "x").unwrap();
        let entry =
            |n: &str, f: &Path, v: bool| json!({"name": n, "filePath": f, "modelVisible": v});
        let problems = |list: Value, approved: &[&str]| {
            let vis = model_visible_skills(&json!({"skills": list})).unwrap();
            skill_catalog_problems(&vis, approved, &dir)
        };
        let ours = dir.join("tone/SKILL.md");
        let none: Vec<String> = Vec::new();
        assert_eq!(
            problems(json!([entry("tone", &ours, true)]), &["tone"]),
            none
        );
        // Hidden skills don't count; none approved, none visible: fine.
        assert_eq!(problems(json!([entry("b-own", &own, false)]), &[]), none);
        // Read from elsewhere, not approved, approved but not visible.
        assert_eq!(
            problems(json!([entry("tone", &own, true)]), &["tone"]),
            ["tone"]
        );
        assert_eq!(
            problems(
                json!([entry("tone", &ours, true), entry("b-own", &own, true)]),
                &["tone"]
            ),
            ["b-own"]
        );
        assert_eq!(problems(json!([]), &["tone"]), ["tone"]);
        for bad in [json!({}), json!({"skills": [{"name": "tone"}]})] {
            assert!(model_visible_skills(&bad).is_err(), "{bad}");
        }
    }

    /// For slots, `slot_eligible_skills` counts every skill not blocked
    /// by the agent filter, including workshop skills that have
    /// `modelVisible: false` but are not `blockedByAgentFilter`.
    #[test]
    fn slot_eligible_skills_counts_non_blocked() {
        let status = json!({"skills": [
            {"name": "approved", "filePath": "/ws/skills/approved/SKILL.md",
             "modelVisible": true},
            {"name": "workshop", "filePath": "/ws/agent/workshop-skills/learned/SKILL.md",
             "modelVisible": false, "blockedByAgentFilter": false},
            {"name": "blocked", "filePath": "/ws/skills/blocked/SKILL.md",
             "modelVisible": false, "blockedByAgentFilter": true},
        ]});
        let eligible = slot_eligible_skills(&status).unwrap();
        let names: Vec<&str> = eligible.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["approved", "workshop"]);
        // model_visible_skills would only return "approved".
        let visible = model_visible_skills(&status).unwrap();
        let vis_names: Vec<&str> = visible.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(vis_names, ["approved"]);
    }

    /// openclaw-NEW-1: only bundled plugins, and third-party ones that are
    /// both disabled and not loaded, pass; a list of another shape fails
    /// closed.
    #[test]
    fn foreign_plugins_counts_what_is_not_plainly_off() {
        let list = json!({"plugins": [
            {"id": "memory-core", "origin": "bundled", "enabled": true, "runtime": {"state": "active"}},
            {"id": "off", "origin": "global", "enabled": false, "runtime": {"state": "disabled"}},
            {"id": "idle", "origin": "config", "enabled": false, "runtime": {"state": "unloaded"}},
            {"id": "b", "origin": "workspace", "enabled": true, "runtime": {"state": "unloaded"}},
            {"id": "a", "origin": "global", "enabled": false, "runtime": {"state": "active"}},
            {"id": "c", "enabled": false},
        ]});
        assert_eq!(
            foreign_plugins(&list).unwrap(),
            (
                vec!["a".to_owned(), "b".to_owned(), "c".to_owned()],
                vec![
                    "global".to_owned(),
                    "unknown".to_owned(),
                    "workspace".to_owned()
                ]
            )
        );
        assert_eq!(
            foreign_plugins(&json!({"plugins": []})).unwrap(),
            (Vec::new(), Vec::new())
        );
        for bad in [json!({}), json!({"plugins": {}}), json!([])] {
            assert!(foreign_plugins(&bad).is_err(), "{bad}");
        }
    }

    /// #449: the idle reading of a context from a real `chat.history`
    /// (OpenClaw 2026.11.3, a finished A2A turn), and from the same with a
    /// run active, listed, or no session information.
    #[test]
    fn context_idle_reads_the_run_state_of_a_real_chat_history() {
        let h: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/openclaw-chat-history.json"
        )))
        .unwrap();
        assert_eq!(idle_in_history(&Ok(Some(h.clone()))), Some(true));
        let mut active = h.clone();
        active["sessionInfo"]["hasActiveRun"] = json!(true);
        assert_eq!(idle_in_history(&Ok(Some(active))), Some(false));
        let mut listed = h.clone();
        listed["sessionInfo"]["activeRunIds"] = json!(["run-1"]);
        assert_eq!(idle_in_history(&Ok(Some(listed))), Some(false));
        let mut unsaid = h;
        unsaid.as_object_mut().unwrap().remove("sessionInfo");
        assert_eq!(idle_in_history(&Ok(Some(unsaid))), None);
        assert_eq!(idle_in_history(&Ok(None)), Some(true));
        assert_eq!(
            idle_in_history(&Err(AdapterError::Unavailable("down".into()))),
            None
        );
    }

    #[test]
    fn names_and_keys() {
        let d: DeviceId = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
            .parse()
            .unwrap();
        let p = peer_name(&d);
        assert!(p.starts_with("bt-") && p.len() == 35);
        assert!(p.bytes().all(|b| !b.is_ascii_uppercase()));
        let k = session_key("shared", &p, "ctx-1");
        assert_eq!(parse_session_key("shared", &k), Some((p.as_str(), "ctx-1")));
        assert_eq!(parse_session_key("other", &k), None);
        assert_eq!(parse_version("2026.11.3"), Some((2026, 11, 3)));
        assert_eq!(parse_version("2026.9.1-beta.1"), Some((2026, 9, 1)));
        assert!(parse_version("2026.3.13").unwrap() < MIN_VERSION);
        assert_eq!(parse_version("x"), None);
    }

    #[test]
    fn first_refused_version_and_later_are_refused_whatever_the_form() {
        assert!(MAX_REVIEWED_VERSION < FIRST_REFUSED_VERSION);
        for ok in [
            "2026.11.3",
            "2026.11.4",
            "2026.11.12",
            "2026.11.12-beta.13",
            "2026.10.30",
            "2025.12.31",
            "unknown",
            "",
            "x.y",
            "2026.11",
        ] {
            assert_eq!(refused_version(ok), None, "{ok}");
        }
        for bad in [
            "2026.11.13",
            " 2026.11.13\n",
            "2026.11.14",
            "2026.11.99",
            "2026.12.0",
            "2027.1.0",
            "2026.11.13-beta.1",
            "2026.11.13+local",
            "2026.12.0-rc.1",
            "v2026.11.13",
            "OpenClaw 2026.12.1 (abc)",
            "2027",
            "2026.99999999999.1",
            "2026.11.99999999999",
        ] {
            let why = refused_version(bad).expect(bad);
            assert!(
                why.starts_with(&format!(
                    "openclaw_version_refused (version={}, first_refused=2026.11.13)",
                    bad.trim()
                )),
                "{why}"
            );
            assert!(
                why.contains("Can't share OpenClaw")
                    && why.contains("Nothing was changed")
                    && why.contains("Batonly app")
                    && why.contains("Install OpenClaw 2026.11.3")
                    && !why.contains("allow_unreviewed_runtime_version"),
                "{why}"
            );
            // No opt-in serves it; only the contract bypass does.
            let mut up = Up::default();
            let e = up
                .review_versions(true, &[Some(bad)])
                .unwrap_err()
                .to_string();
            assert!(e.starts_with("openclaw_version_refused"), "{bad}: {e}");
            let e = up
                .review_versions(false, &[Some(bad)])
                .unwrap_err()
                .to_string();
            assert!(e.starts_with("openclaw_version_refused"), "{bad}: {e}");
        }
        // 2026.11.4 to 2026.11.12: unreviewed, served with the opt-in only.
        for p in 4..=12 {
            let v = format!("2026.11.{p}");
            let mut up = Up::default();
            assert!(up.review_versions(true, &[Some(&v)]).is_ok(), "{v}");
            let e = up
                .review_versions(false, &[Some(&v)])
                .unwrap_err()
                .to_string();
            assert!(e.starts_with("openclaw_version_unreviewed"), "{e}");
        }
        // The contract-only bypass skips this check and nothing else.
        let mut up = Up {
            serve_refused_for_contract: true,
            ..Up::default()
        };
        assert!(up.review_versions(true, &[Some("2026.11.13")]).is_ok());
        assert!(
            up.review_versions(false, &[Some("2026.11.13")])
                .unwrap_err()
                .to_string()
                .starts_with("openclaw_version_unreviewed")
        );
    }

    #[test]
    fn only_releases_up_to_the_reviewed_one_are_reviewed() {
        assert!(
            MIN_VERSION <= MIN_REVIEWED_VERSION && MIN_REVIEWED_VERSION <= MAX_REVIEWED_VERSION
        );
        for ok in ["2026.11.3", " 2026.11.3\n"] {
            assert_eq!(unreviewed_version(ok), None, "{ok}");
        }
        for bad in [
            "2026.8.1",
            "2026.10.20",
            "2026.11.4",
            "2026.12.0",
            "2027.1.1",
            "2026.11.3-beta.1",
            "2026.11.3+local",
            "2026.10.1-rc.1",
            "v2026.11.3",
            "",
        ] {
            let why = unreviewed_version(bad).expect(bad);
            assert!(
                why.starts_with(&format!(
                    "openclaw_version_unreviewed (version={}, min=2026.11.3, max=2026.11.3)",
                    bad.trim()
                )),
                "{why}"
            );
        }
        // An unreadable version is refused even with the opt-in, and so is
        // one without three ASCII-numeric parts (G927-01).
        let mut up = Up::default();
        for v in [
            "unknown",
            "",
            "x.y",
            "2026.11",
            "2026",
            "2026.11.x",
            "garbage",
            "2026.11.3x",
            "\u{ff12}\u{ff10}\u{ff12}\u{ff16}.\u{ff11}\u{ff11}.\u{ff13}",
            "2026.11.\u{ff13}",
            "2026..3",
        ] {
            let e = up
                .review_versions(true, &[Some(v)])
                .unwrap_err()
                .to_string();
            assert!(e.starts_with("openclaw_version_unknown"), "{e}");
        }
        // Otherwise the opt-in warns once per version and never refuses.
        assert!(
            up.review_versions(false, &[Some("2026.11.3"), None])
                .is_ok()
        );
        assert!(
            up.review_versions(false, &[Some("2026.11.3"), Some("2026.11.5")])
                .is_err()
        );
        assert!(
            up.review_versions(true, &[Some("2026.11.5"), Some("2026.11.5")])
                .is_ok()
        );
        assert_eq!(up.unreviewed_warned.len(), 1);
    }

    #[test]
    fn heartbeat_era_needs_every_version_retired() {
        let up = |cli: &str, card: &str, gw: Option<&str>| Up {
            cli_version: Some(cli.to_owned()),
            version: Some(card.to_owned()),
            gateway_version: gw.map(str::to_owned),
            ..Up::default()
        };
        let retired = HeartbeatEra::Retired;
        let runner = HeartbeatEra::Runner;
        assert_eq!(
            heartbeat_era(&up("2026.11.5", "2026.11.5", Some("2026.11.5"))),
            retired
        );
        assert_eq!(
            heartbeat_era(&up("2026.12.1", "2026.11.5", Some("2026.11.6"))),
            retired
        );
        assert_eq!(heartbeat_era(&up("2026.11.3", "2026.11.3", None)), runner);
        // A CLI upgraded before its gateway restarted: the old gateway runs.
        assert_eq!(
            heartbeat_era(&up("2026.11.5", "2026.11.5", Some("2026.11.3"))),
            runner
        );
        assert_eq!(heartbeat_era(&up("2026.11.5", "2026.11.3", None)), runner);
        // A gateway that has not answered, or named no version: unknown.
        assert_eq!(heartbeat_era(&up("2026.11.5", "2026.11.5", None)), runner);
        assert_eq!(
            heartbeat_era(&up("2026.11.5", "2026.11.5", Some(""))),
            runner
        );
        assert_eq!(heartbeat_era(&Up::default()), runner);
        // Pre-releases never select the retired rules.
        assert_eq!(
            heartbeat_era(&up("2026.11.5-beta.1", "2026.11.5", Some("2026.11.5"))),
            runner
        );
        assert_eq!(
            heartbeat_era(&up("2026.11.5", "2026.11.5", Some("2026.11.6-rc.2"))),
            runner
        );
        assert_eq!(release_version("2026.11.5"), Some((2026, 11, 5)));
        assert_eq!(release_version(" 2026.12.0\n"), Some((2026, 12, 0)));
        for bad in [
            "2026.11.5-beta.1",
            "2026.11.5+abc",
            "2026.11",
            "2026.11.5.1",
            "v2026.11.5",
            "",
        ] {
            assert_eq!(release_version(bad), None, "{bad}");
        }
    }

    /// A cron job is one of Batonly's agents' by the agent it runs as, the
    /// one OpenClaw resolved, its owner, or any session it names, in the
    /// forms OpenClaw stores (2026.11.3 `CronJobSchema`).
    #[test]
    fn cron_jobs_naming_batonly_s_agents_are_found() {
        assert_eq!(
            session_ref_agent("agent:shared:main").as_deref(),
            Some("shared")
        );
        assert_eq!(
            session_ref_agent(" session:agent:Shared:a2a:default:direct:p:c ").as_deref(),
            Some("shared")
        );
        assert_eq!(
            session_ref_agent("session: AGENT: shared :x").as_deref(),
            Some("shared")
        );
        assert_eq!(session_ref_agent("agent:shared").as_deref(), Some("shared"));
        for none in [
            "main",
            "isolated",
            "current",
            "session:nightly",
            "shared",
            "agent:",
            "ag",
            "",
            "sessión",
        ] {
            assert_eq!(session_ref_agent(none), None, "{none}");
        }
        let mine = [
            json!({"id": "a", "agentId": " SHARED "}),
            json!({"id": "b", "agentId": "main", "effectiveAgentId": "shared"}),
            json!({"id": "c", "agentId": "main", "owner": {"agentId": "Shared"}}),
            json!({"id": "d", "agentId": "main", "owner": {"sessionKey": "agent:shared:main"}}),
            json!({"id": "e", "agentId": "main", "sessionKey": "agent:shared:a2a:default:direct:p:c"}),
            json!({"id": "f", "agentId": "main", "sessionTarget": "session:agent:shared:a2a:default:direct:p:c"}),
            json!({"id": "g", "agentId": "main", "sessionTarget": "agent:shared:main"}),
            json!({"id": "h", "agentId": "main", "sourceConversation": {"sessionKey": "Agent:shared:main"}}),
            json!({"id": "i", "agentId": "main", "scheduledToolPolicy": {"version": 1, "mode": "account", "ownerSessionKey": "agent:shared:main", "ownerAccountId": "x"}}),
            json!({"name": "unnamed-id", "agentId": "shared"}),
        ];
        let others = [
            json!({"id": "o1", "agentId": "main", "effectiveAgentId": "main", "sessionTarget": "main"}),
            json!({"id": "o2", "agentId": "main", "sessionTarget": "isolated", "sessionKey": "shared"}),
            json!({"id": "o3", "agentId": "main", "sessionTarget": "session:agent:main:shared",
                   "owner": {"agentId": "main", "sessionKey": "agent:main:agent:shared:x"}}),
            json!({"id": "o4", "agentId": "shared-2", "sessionKey": "agent:sharedx:main"}),
            json!({"id": "o5", "agentId": null, "owner": {}, "sessionTarget": "session:shared"}),
        ];
        let all: Vec<Value> = mine.iter().chain(&others).cloned().collect();
        assert_eq!(
            jobs_for_batonly_agents(&json!({"jobs": all}), "shared").unwrap(),
            ["a", "b", "c", "d", "e", "f", "g", "h", "i", "unnamed-id"]
        );
        assert_eq!(
            jobs_for_batonly_agents(&json!({"jobs": []}), "shared").unwrap(),
            Vec::<String>::new()
        );
        // No list to check: fail closed.
        assert!(jobs_for_batonly_agents(&json!({}), "shared").is_err());
        assert!(jobs_for_batonly_agents(&json!({"jobs": {}}), "shared").is_err());
    }

    /// The same check for Batonly's other agents: a job that names a Mode
    /// 3 slot, a per-requester copy, `mode3` or another reserved ID is
    /// found in every field; B's own agents with look-alike IDs are not.
    #[test]
    fn cron_jobs_naming_a_slot_or_another_reserved_agent_are_found() {
        // Any of Batonly's agents counts, in every field, whether or not
        // the agent exists: a Mode 3 slot (inside or outside a pool), a
        // per-requester copy, `mode3`, another reserved ID.
        let reserved = [
            json!({"id": "s1", "agentId": "rh-slot-0"}),
            json!({"id": "s2", "agentId": "main", "effectiveAgentId": "RH-Slot-63"}),
            json!({"id": "s3", "agentId": "main", "owner": {"agentId": "rh-slot-1"}}),
            json!({"id": "s4", "agentId": "main", "owner": {"sessionKey": "agent:rh-slot-1:main"}}),
            json!({"id": "s5", "agentId": "main", "sessionKey": "agent:rh-req-ab:a2a:default:direct:p:c"}),
            json!({"id": "s6", "agentId": "main",
                   "sessionTarget": "session:agent:rh-slot-0:a2a:default:direct:rh-slot-0:c"}),
            json!({"id": "s7", "agentId": "main", "sessionTarget": "agent:rh-slot-2:main"}),
            json!({"id": "s8", "agentId": "main",
                   "sourceConversation": {"sessionKey": "agent:mode3:main"}}),
            json!({"id": "s9", "agentId": "main", "scheduledToolPolicy": {
                "version": 1, "mode": "account", "ownerSessionKey": "agent:rh-slot-3:main",
                "ownerAccountId": "x"}}),
            json!({"id": "s10", "agentId": "mode3"}),
            json!({"id": "s11", "agentId": "rh-later"}),
            // Trimmed as JavaScript trims: U+FEFF is white space there.
            json!({"id": "s12", "agentId": "main", "sessionKey": "\u{feff}agent:rh-slot-0:main"}),
            json!({"id": "s13", "agentId": "main",
                   "sessionTarget": "session:\u{feff}agent:\u{feff}shared\u{feff}:main"}),
            json!({"id": "s14", "agentId": "\u{feff}shared\u{feff}"}),
        ];
        assert_eq!(
            jobs_for_batonly_agents(&json!({"jobs": reserved}), "shared").unwrap(),
            [
                "s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9", "s10", "s11", "s12", "s13",
                "s14"
            ]
        );
        assert_eq!(
            session_ref_agent("\u{feff} agent:shared:x\u{feff}").as_deref(),
            Some("shared")
        );
        // U+0085 is not white space to JavaScript: no agent key.
        assert_eq!(session_ref_agent("\u{85}agent:shared:x"), None);
        // B's own agents with look-alike IDs are left alone.
        let b_s = json!({"jobs": [
            {"id": "b1", "agentId": "rhubarb", "sessionKey": "agent:mode30:main"},
            {"id": "b2", "agentId": "slot-0", "sessionTarget": "session:rh-slot-0"},
            {"id": "b3", "agentId": "main", "sessionKey": "rh-slot-0",
             "owner": {"sessionKey": "agent:main:rh-slot-0:x"}},
        ]});
        assert_eq!(
            jobs_for_batonly_agents(&b_s, "shared").unwrap(),
            Vec::<String>::new()
        );
    }

    /// The hook refusal record: written whole, read back, and lifted only
    /// by a gateway seen to be another process after the packs were seen
    /// gone, both pids known.
    #[test]
    fn hook_refusal_record_round_trips_and_lifts_in_two_steps() {
        let dir = tempfile::tempdir().unwrap();
        let path = hook_refusal_path(&dir.path().join("journal.json"));
        assert_eq!(path, dir.path().join("openclaw-hook-refusal.json"));
        assert_eq!(HookRefusal::load(&path), None);
        let seen = HookRefusal::packs_seen(Some(7));
        for r in [
            seen,
            HookRefusal::packs_seen(None),
            seen.first_clean(Some(7))
                .after_connector_restart(Some(seen), Some(7)),
        ] {
            r.store(&path).unwrap();
            assert_eq!(HookRefusal::load(&path), Some(r));
            assert!(!path.with_extension("json.tmp").exists());
        }
        // A record that can't be read stands, with no pid; one written
        // before the flags existed reads as packs not seen gone.
        std::fs::write(&path, "{").unwrap();
        assert_eq!(HookRefusal::load(&path), Some(HookRefusal::UNREADABLE));
        std::fs::write(&path, r#"{"pid":7}"#).unwrap();
        assert_eq!(HookRefusal::load(&path), Some(seen));
        HookRefusal::clear(&path).unwrap();
        HookRefusal::clear(&path).unwrap();
        assert_eq!(HookRefusal::load(&path), None);

        // Packs still seen: no pid lifts it, another one included.
        assert!(!seen.restarted(Some(8)));
        // First seen gone: anchored to the gateway running then, whatever
        // the record held (it may have restarted before the packs went).
        let clean = seen.first_clean(Some(8));
        assert_eq!((clean.pid, clean.clean_seen), (Some(8), true));
        assert_eq!(clean.later_clean(Some(8)), Some(clean));
        assert_eq!(clean.later_clean(None), Some(clean));
        assert_eq!(clean.later_clean(Some(9)), None);
        // No pid when seen gone: the first one known is taken, and only a
        // later one lifts.
        let unknown = seen.first_clean(None);
        assert_eq!(unknown.later_clean(None), Some(unknown));
        let adopted = unknown.later_clean(Some(8)).unwrap();
        assert_eq!(adopted.pid, Some(8));
        assert_eq!(adopted.later_clean(Some(8)), Some(adopted));
        assert_eq!(adopted.later_clean(Some(9)), None);
        // Found standing by a connector restart with the gateway at the
        // pid it was loaded with: marked, and it stays marked.
        assert!(
            !clean
                .after_connector_restart(None, Some(8))
                .outlived_restart
        );
        assert!(
            !clean
                .after_connector_restart(Some(clean), Some(9))
                .outlived_restart
        );
        assert!(
            !clean
                .after_connector_restart(Some(clean), None)
                .outlived_restart
        );
        assert!(
            !unknown
                .after_connector_restart(Some(unknown), None)
                .outlived_restart
        );
        let marked = clean.after_connector_restart(Some(clean), Some(8));
        assert!(marked.outlived_restart);
        assert!(
            marked
                .after_connector_restart(None, Some(8))
                .outlived_restart
        );
        assert!(!HookRefusal::packs_seen(Some(8)).outlived_restart);
    }

    #[test]
    fn real_tools_effective_fixture_parses_to_no_tools() {
        // `gateway call tools.effective` for an A2A session under the
        // template, OpenClaw 2026.11.3: every entry `excluded`, `groups`
        // empty (it lists only available tools).
        let v: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/openclaw-tools-effective.json"
        ))
        .unwrap();
        assert!(
            v.pointer("/toolAccess/tools")
                .and_then(Value::as_array)
                .is_some_and(|t| t.len() > 50)
        );
        assert_eq!(effective_tools(&v).unwrap(), Vec::<String>::new());
        // Unexpected shapes fail closed.
        assert!(effective_tools(&json!({"groups": []})).is_err());
        assert!(effective_tools(&json!({"toolAccess": {"tools": [{"id": "x"}]}})).is_err());
        assert_eq!(
            effective_tools(
                &json!({"toolAccess": {"tools": [{"id": "x", "status": "available"}]}})
            )
            .unwrap(),
            ["x"]
        );
    }

    #[test]
    fn validate_refuses_remote_and_main() {
        let c = |url: &str, agent: &str| {
            OpenClawConfig::new(url, agent, "/c".into(), "/w".into(), "/j".into()).validate()
        };
        assert!(c("http://127.0.0.1:18801", "shared").is_ok());
        assert!(c("http://[::1]:18801", "shared").is_ok());
        assert!(c("http://localhost:1/", "shared").is_err());
        assert!(c("http://127.0.0.1:1@evil.com", "shared").is_err());
        assert!(c("http://127.0.0.1@evil.com:1", "shared").is_err());
        assert!(c("http://127.0.0.1", "shared").is_err(), "explicit port");
        assert!(c("http://127.0.0.1:1/a2a?x", "shared").is_err());
        assert!(c("http://10.0.0.2:18801", "shared").is_err());
        assert!(c("https://127.0.0.1:18801", "shared").is_err());
        assert!(c("http://127.0.0.1.evil.com:1", "shared").is_err());
        assert!(c("http://127.0.0.1:1", "main").is_err());
        for reserved in ["mode3", "rh-slot-0", "rh-slot-x"] {
            assert!(c("http://127.0.0.1:1", reserved).is_err(), "{reserved}");
        }
        assert!(c("http://127.0.0.1:1", "Shared").is_err());
    }

    #[test]
    fn inline_references_reach_openclaw_unchanged() {
        // The Hermes-only `@` guard is not applied.
        let sub = RuntimeSubmission {
            task_id: "t".into(),
            agent_id: "shared".into(),
            peer: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
                .parse()
                .unwrap(),
            mode: batonly_core::types::Mode::BHosts,
            runtime_context_id: "ctx".into(),
            message: batonly_core::a2a::Message {
                message_id: "m".into(),
                context_id: Some("ctx".into()),
                task_id: None,
                role: batonly_core::a2a::Role::User,
                parts: vec![
                    Part::text("@diff @git:1"),
                    Part {
                        data: Some(json!({"a": "@staged"})),
                        ..Part::default()
                    },
                ],
                metadata: None,
                extensions: vec![],
                reference_task_ids: vec![],
            },
            files: vec![super::super::RuntimeFile {
                filename: Some("@file:x".into()),
                media_type: Some("text/plain".into()),
                bytes: Arc::from(&b"@folder:."[..]),
            }],
            accepted_output_modes: vec![],
            still_live: super::super::LiveCheck::default(),
            continues: None,
        };
        let (m, turns) = OpenClawAdapter::wire_message(&sub, false).unwrap();
        assert_eq!(turns.len(), 0);
        let s = m.to_string();
        assert!(!s.contains('\u{2060}'), "{s}");
        for want in [
            "@diff @git:1",
            "\"a\":\"@staged\"",
            "@file:x (text/plain",
            "@folder:.",
        ] {
            assert!(s.contains(want), "{want:?} not in {s}");
        }
    }
}
