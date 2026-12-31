//! "What should your agent offer?" (C44, #1445): the screen in the
//! `sharing` window where the owner switches on what friends get. Every
//! command here is `sharing` only, with its label check first (N10 § 2.3:
//! switching a skill on, "Something else" on, "Ask me before each task" off
//! and changing the owner's name ask no question there, and only there).
//!
//! - **The skills** are the connector's (`skill.list`, C19): each row is a
//!   name from a fixed alphabet, the owner's own one line, and the marks
//!   the connector gives. The screen shows them as text only.
//! - **The switches** go to the connector as its ops (`skill.switch_on` and
//!   `_off`, `sharing.something_else_on` and `_off`, `sharing.ask_on` and
//!   `_off`). Those that widen (a skill or "Something else" on, "Ask me
//!   before each task" off) carry `confirmed: true`, only from here, and are
//!   behind the terms gate; those that narrow carry nothing more.
//! - **The name** friends see is the invite links' (`invite.name`, C12):
//!   read with no member, set with `name`. The connector checks it
//!   (`batonly_core::pairing::name_ok`, trimmed); an empty name is refused
//!   here before it is sent.
//! - **Who pays** is told from this computer's setup: the program, whether
//!   an AI key for friends' cards is saved (Hermes's `friends = true`, which
//!   only the key box writes), whether Batonly took OpenClaw's tool profile
//!   out (C61), and the personal subscriptions the last check named.
//!
//! - **A card** (C45, #1446) is opened from the name of a skill switched
//!   on: its sentence with gaps (`card.sentence_set`, the owner's own
//!   words, checked here first so each cause gets its own line), "Friends
//!   can add a file" (`card.files_on`, which widens, and `card.files_off`)
//!   and the card's name as a friend's list shows it. "Friends can add a
//!   file" is on to start: switching a skill on here also switches its
//!   card's file on, unless the owner set that card's file switch before.
//!
//! The window is told only the app's own facts and the owner's own skill
//! names, lines and card sentences; never a friend's text, a path or a key.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use tauri::{AppHandle, Runtime, State, Webview};

use crate::approvals::Approvals;
use crate::billing::IpcError;
use crate::windows::{self, Window};

/// How long a read or a switch waits for the connector.
const WITHIN: Duration = Duration::from_secs(15);

/// The connector's refusal codes the screen tells apart; any other is
/// `command_failed`.
const CODES: &[&str] = &[
    "skill_not_found",
    "skill_not_offerable",
    "skills_too_many",
    "not_set_up",
    "no_connector",
    "connector_not_running",
    "starting",
    "connect_failed",
    "unknown_command",
];

/// The subscription providers the last health check named (C44: the
/// personal-subscription sentence). Set by `share_setup::check`; empty
/// until a check ran in this run of the app.
static SUBSCRIPTIONS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The providers a check's lines name for a subscription sign-in
/// (`subscription_login_warning {provider}`): sorted, no repeats, each a
/// code of `[a-z0-9_]` (anything else is `other_oauth`).
pub(crate) fn subscriptions_of(lines: &[Value]) -> Vec<String> {
    let mut found: Vec<String> = lines
        .iter()
        .filter(|l| l.get("code").and_then(Value::as_str) == Some("subscription_login_warning"))
        .map(|l| {
            l.get("params")
                .and_then(|p| p.get("provider"))
                .and_then(Value::as_str)
                .filter(|p| {
                    !p.is_empty()
                        && p.len() <= 40
                        && p.bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                })
                .unwrap_or("other_oauth")
                .to_owned()
        })
        .collect();
    found.sort();
    found.dedup();
    found
}

/// Keep what a check found, for the screen (`share_setup::check`).
pub(crate) fn remember_check(lines: &[Value]) {
    *SUBSCRIPTIONS.lock().unwrap_or_else(PoisonError::into_inner) = subscriptions_of(lines);
}

fn subscriptions() -> Vec<String> {
    SUBSCRIPTIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// This computer's sharing setup, as the screen needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Setup {
    /// `openclaw` or `hermes`.
    pub runtime: &'static str,
    /// The shared agent's ID (the connector's; never shown).
    pub agent: String,
    /// An AI key for friends' cards is saved.
    pub key_saved: bool,
    /// Batonly took the owner's OpenClaw tool profile out (C61).
    pub tool_profile_removed: bool,
}

/// The setup of the connector's folder `dir`: `not_set_up` without a
/// shared agent of OpenClaw or Hermes.
pub(crate) fn setup_of(dir: &std::path::Path) -> Result<Setup, IpcError> {
    use batonly_connector::daemon::{self, RuntimeConfig};
    let not = || IpcError::new("not_set_up");
    let cfg = daemon::ConnectorConfig::load(&daemon::config_path(dir)).map_err(|_| not())?;
    let agent = cfg.agents.first().map(|a| a.id.clone()).ok_or_else(not)?;
    let (runtime, key_saved) = match &cfg.runtime {
        RuntimeConfig::Hermes { model, .. } => {
            ("hermes", model.as_ref().is_some_and(|m| m.friends))
        }
        RuntimeConfig::Openclaw { .. } => ("openclaw", false),
        RuntimeConfig::Boxed {} => ("boxed", false),
        RuntimeConfig::Fake { .. } => return Err(not()),
    };
    let tool_profile_removed =
        runtime == "openclaw" && daemon::openclaw_defaults::tool_profile_removed(dir);
    Ok(Setup {
        runtime,
        agent,
        key_saved,
        tool_profile_removed,
    })
}

/// The longest card name the window is given; a longer one (or one with a
/// character the sentence's rule refuses) shows as the skill's name.
const CARD_NAME_MAX: usize = 64;

/// A skill's card as the window gets it (C45): `{name, sentence, drafted,
/// files}`, or `None` when the connector sent none or one that does not
/// pass card.md's rule (the screen then offers no card to open). The
/// sentence is re-read as the connector's own type and checked with its
/// own rule, so only text and gap parts within the limits reach the window.
fn card_of(v: &Value, skill: &str) -> Option<Value> {
    use batonly_connector::cards::{Sentence, text_ok};
    let c = v.get("card")?;
    let sentence: Sentence = serde_json::from_value(c.get("sentence")?.clone()).ok()?;
    sentence.check().ok()?;
    let name = c
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty() && n.chars().count() <= CARD_NAME_MAX && text_ok(n, false))
        .unwrap_or(skill);
    Some(json!({
        "name": name,
        "sentence": sentence,
        "drafted": c.get("drafted") == Some(&Value::Bool(true)),
        "files": c.get("files") == Some(&Value::Bool(true)),
    }))
}

/// One skill row as the window gets it: the name (the skill's ID, which
/// the switches name), its `title` (the name a person reads, `skill.list`'s
/// `title`: the card's name, Dee 16 Dec 2026; the name when it is missing
/// or breaks the card name's rule), the owner's one line (an offerable
/// skill only), `offer` (`offerable`, `needs_tools`, `refused`), `on`,
/// `changed`, `waiting`, and `card` for an offerable skill switched on
/// ([`card_of`], else `null`). Anything else the connector sends is left
/// out.
fn row_of(v: &Value) -> Option<Value> {
    let name = v.get("name").and_then(Value::as_str)?;
    if !batonly_connector::shared_skills::valid_name(name) {
        return None;
    }
    let title = v
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| {
            !n.is_empty()
                && n.chars().count() <= CARD_NAME_MAX
                && batonly_connector::cards::text_ok(n, false)
        })
        .unwrap_or(name);
    let offer = v
        .get("offer")
        .and_then(Value::as_str)
        .filter(|o| matches!(*o, "offerable" | "needs_tools" | "refused"))
        .unwrap_or("refused");
    let flag = |k: &str| v.get(k) == Some(&Value::Bool(true));
    let line = if offer == "offerable" {
        v.get("description").and_then(Value::as_str)
    } else {
        None
    };
    let on = offer == "offerable" && flag("on");
    let card = if on { card_of(v, name) } else { None };
    Some(json!({
        "name": name,
        "title": title,
        "line": line,
        "offer": offer,
        "on": on,
        "changed": flag("changed"),
        "waiting": flag("waiting"),
        "card": card,
    }))
}

/// What the screen shows, from `skill.list`'s answer, `invite.name`'s
/// answer (`None` when it could not be read) and the setup.
///
/// `somethingElse` is on until the owner switches it off: it starts on, so
/// a link is useful with no switch touched. Until the owner chose, the
/// connector applies each friend's grant (`policy::owner_policy`), and the
/// grant at admission that a link gives lets plain questions in (C13); a
/// friend paired by six words before C13 keeps their grant's own choice.
/// `askEachTask` is off until switched on.
pub(crate) fn view_of(
    list: &Map<String, Value>,
    name: Option<&Map<String, Value>>,
    setup: &Setup,
    subscriptions: &[String],
) -> Value {
    let skills: Vec<Value> = list
        .get("skills")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(row_of).collect())
        .unwrap_or_default();
    let something_else = list.get("something_else") != Some(&Value::Bool(false));
    let ask_each_task = list.get("ask_each_task") == Some(&Value::Bool(true));
    let owner = name
        .and_then(|n| n.get("name"))
        .and_then(Value::as_str)
        .filter(|n| batonly_core::pairing::name_ok(n));
    let from = match (
        owner,
        name.and_then(|n| n.get("from")).and_then(Value::as_str),
    ) {
        (Some(_), Some("chosen")) => "chosen",
        (Some(_), _) => "computer",
        (None, _) => "none",
    };
    json!({
        "runtime": setup.runtime,
        "skills": skills,
        "somethingElse": something_else,
        "askEachTask": ask_each_task,
        "name": owner,
        "nameFrom": from,
        "keySaved": setup.key_saved,
        "toolProfileRemoved": setup.tool_profile_removed,
        "subscriptions": subscriptions,
    })
}

/// `code` as one of [`CODES`], else `command_failed`.
fn ipc_of(code: &str) -> IpcError {
    IpcError::new(
        CODES
            .iter()
            .find(|c| **c == code)
            .copied()
            .unwrap_or("command_failed"),
    )
}

pub(crate) async fn call(
    state: &Approvals,
    op: &str,
    params: Map<String, Value>,
    feature: &str,
) -> Result<Map<String, Value>, IpcError> {
    let client = state
        .control()
        .ok_or_else(|| IpcError::new("no_connector"))?;
    client
        .call(op, params, Some(feature), WITHIN, false)
        .await
        .map(|(v, _)| v)
        .map_err(|e| ipc_of(&e.error().code))
}

/// The setup, read off the async runtime.
pub(crate) async fn setup() -> Result<Setup, IpcError> {
    tauri::async_runtime::spawn_blocking(|| setup_of(&crate::share_setup::locate()?.dir))
        .await
        .map_err(|_| IpcError::new("command_failed"))?
}

pub(crate) fn agent_params(agent: &str) -> Map<String, Value> {
    let mut p = Map::new();
    p.insert("agent".to_owned(), Value::String(agent.to_owned()));
    p
}

/// The screen: the skills, the switches for the whole agent, the name
/// friends see and what tells who pays. `sharing` only.
///
/// # Errors
///
/// `wrong_window`, `not_set_up`, the connector's codes ([`CODES`]).
#[tauri::command]
pub async fn offer_view<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Arc<Approvals>>,
) -> Result<Value, IpcError> {
    windows::require(&webview, Window::Sharing)?;
    let setup = setup().await?;
    let list = call(&state, "skill.list", agent_params(&setup.agent), "queue").await?;
    // The name only reads with no member; it still is a Dialog op.
    let mut read = Map::new();
    read.insert("confirmed".to_owned(), Value::Bool(true));
    let name = call(&state, "invite.name", read, "invites").await.ok();
    Ok(view_of(&list, name.as_ref(), &setup, &subscriptions()))
}

/// What a switch is.
#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "what", rename_all = "snake_case", deny_unknown_fields)]
pub enum Switch {
    /// One skill.
    Skill { skill: String, on: bool },
    /// "Something else".
    SomethingElse { on: bool },
    /// "Ask me before each task".
    AskEachTask { on: bool },
    /// "Friends can add a file" on one card (C45).
    CardFiles { skill: String, on: bool },
}

impl Switch {
    /// The connector's op, and whether it widens what friends get.
    pub(crate) fn op(&self) -> (&'static str, bool) {
        match self {
            Self::Skill { on: true, .. } => ("skill.switch_on", true),
            Self::Skill { on: false, .. } => ("skill.switch_off", false),
            Self::SomethingElse { on: true } => ("sharing.something_else_on", true),
            Self::SomethingElse { on: false } => ("sharing.something_else_off", false),
            Self::AskEachTask { on: true } => ("sharing.ask_on", false),
            Self::AskEachTask { on: false } => ("sharing.ask_off", true),
            Self::CardFiles { on: true, .. } => ("card.files_on", true),
            Self::CardFiles { on: false, .. } => ("card.files_off", false),
        }
    }

    /// The op's params for `agent`: the skill's name for a skill, and
    /// `confirmed: true` only for a switch that widens (the press in this
    /// window is the yes). The connector refuses `confirmed` on an op that
    /// only narrows (`Confirm::Never`: its socket takes the member only for
    /// a `Dialog` op).
    pub(crate) fn params(&self, agent: &str) -> Result<Map<String, Value>, IpcError> {
        let mut p = agent_params(agent);
        if let Self::Skill { skill, .. } | Self::CardFiles { skill, .. } = self {
            if !batonly_connector::shared_skills::valid_name(skill) {
                return Err(IpcError::new("skill_not_found"));
            }
            p.insert("skill".to_owned(), Value::String(skill.clone()));
        }
        if self.op().1 {
            p.insert("confirmed".to_owned(), Value::Bool(true));
        }
        Ok(p)
    }
}

/// One switch, one press, no question. `sharing` only; a switch that
/// widens is behind the terms gate. The answer is the screen again
/// ([`offer_view`]), as the connector has it now.
///
/// A skill switched on here gets its card's "Friends can add a file" on
/// too (C45: on to start), as one more op with the same yes, with `start`:
/// the connector does it only while the card's file switch was never set.
/// If that op fails, the skill stays on with its file off, and the card
/// shows it so.
///
/// # Errors
///
/// `wrong_window`, `terms_not_accepted`, `not_set_up`, the connector's
/// codes ([`CODES`]).
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn offer_switch<R: Runtime>(
    webview: Webview<R>,
    app: AppHandle<R>,
    state: State<'_, Arc<Approvals>>,
    change: Switch,
) -> Result<Value, IpcError> {
    windows::require(&webview, Window::Sharing)?;
    let (op, widens) = change.op();
    if widens {
        crate::terms::require(&app)?;
    }
    let setup = setup().await?;
    call(&state, op, change.params(&setup.agent)?, "queue").await?;
    if let Some((files, p)) = change
        .files_to_start()
        .and_then(|f| f.start_params(&setup.agent).ok().map(|p| (f, p)))
    {
        let _ = call(&state, files.op().0, p, "queue").await;
    }

    view_now(&state, &setup).await
}

/// The screen as the connector has it now.
async fn view_now(state: &Approvals, setup: &Setup) -> Result<Value, IpcError> {
    let list = call(state, "skill.list", agent_params(&setup.agent), "queue").await?;
    let mut read = Map::new();
    read.insert("confirmed".to_owned(), Value::Bool(true));
    let name = call(state, "invite.name", read, "invites").await.ok();
    Ok(view_of(&list, name.as_ref(), setup, &subscriptions()))
}

impl Switch {
    /// The params of the switch [`Self::files_to_start`] gives: `start`
    /// makes the connector turn the file on only while the card's switch
    /// was never set, so an owner's own choice is never changed.
    pub(crate) fn start_params(&self, agent: &str) -> Result<Map<String, Value>, IpcError> {
        let mut p = self.params(agent)?;
        p.insert("start".to_owned(), Value::Bool(true));
        Ok(p)
    }

    /// The switch that follows this one: a skill switched on gets its
    /// card's file on (C45, "on to start").
    pub(crate) fn files_to_start(&self) -> Option<Self> {
        match self {
            Self::Skill { skill, on: true } => Some(Self::CardFiles {
                skill: skill.clone(),
                on: true,
            }),
            _ => None,
        }
    }
}

/// Why the owner's sentence can't be kept, told apart for the card's line
/// (C45, Dee): `sentence_gap_empty` (a gap whose hint is only spaces),
/// `sentence_hidden` (a line break or a character a person can't see),
/// `sentence_too_long` (fixed words over the limit), `sentence_hint_too_long`
/// (a gap's hint over its limit), or `sentence_refused` for anything else
/// card.md's rule refuses. Text parts left empty are dropped first, so
/// emptying a box of fixed words takes those words out.
pub(crate) fn sentence_to_save(
    parts: Vec<batonly_connector::cards::SentencePart>,
) -> Result<batonly_connector::cards::Sentence, IpcError> {
    // One check for the app and the terminal (C102).
    batonly_connector::cards::owner_sentence::to_save(parts).map_err(IpcError::new)
}

/// The owner's own sentence for one card (C45, `card.sentence_set` with
/// the yes: the press in this window). `sharing` only. The sentence is
/// checked here first ([`sentence_to_save`]); a refusal from the connector
/// is `sentence_refused`. The answer is the screen again ([`offer_view`]).
///
/// # Errors
///
/// `wrong_window`, `skill_not_found`, the codes of [`sentence_to_save`],
/// `not_set_up`, the connector's codes ([`CODES`]).
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn offer_card_sentence<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Arc<Approvals>>,
    skill: String,
    sentence: Vec<batonly_connector::cards::SentencePart>,
) -> Result<Value, IpcError> {
    windows::require(&webview, Window::Sharing)?;
    if !batonly_connector::shared_skills::valid_name(&skill) {
        return Err(IpcError::new("skill_not_found"));
    }
    let sentence = sentence_to_save(sentence)?;
    let setup = setup().await?;
    let mut p = agent_params(&setup.agent);
    p.insert("skill".to_owned(), Value::String(skill));
    p.insert("sentence".to_owned(), json!(sentence));
    p.insert("confirmed".to_owned(), Value::Bool(true));
    sentence_set(&state, p).await?;
    view_now(&state, &setup).await
}

async fn sentence_set(state: &Approvals, p: Map<String, Value>) -> Result<(), IpcError> {
    let client = state
        .control()
        .ok_or_else(|| IpcError::new("no_connector"))?;
    client
        .call("card.sentence_set", p, Some("queue"), WITHIN, false)
        .await
        .map(|_| ())
        .map_err(|e| {
            let e = e.error();
            match (
                e.code.as_str(),
                e.params.get("member").and_then(Value::as_str),
            ) {
                // The skill is not switched on (any more).
                ("bad_request", Some("skill")) => IpcError::new("skill_not_found"),
                ("bad_request", _) => IpcError::new("sentence_refused"),
                (c, _) => ipc_of(c),
            }
        })
}

/// `name` trimmed, as "Your name" saves it. The rule is the connector's own
/// and nothing more (`batonly_core::pairing::name_ok`, Dee, 15 Dec): emoji
/// with joiners or variation selectors, and names in every language, are
/// taken. A name it refuses is told apart only for its line: `name_empty`
/// when nothing in it is drawn (only spaces or only hidden characters, the
/// rule's own "something drawn" part: "Type a name first."), else
/// `name_refused` (a control character or a direction mark, or more than
/// 64 characters: "This name has hidden characters. Type it again by
/// hand.").
pub(crate) fn name_to_save(name: &str) -> Result<&str, IpcError> {
    let n = name.trim();
    if batonly_core::pairing::name_ok(n) {
        return Ok(n);
    }
    let drawn = n
        .chars()
        .any(|c| !c.is_whitespace() && !batonly_core::text::is_hidden(c));
    Err(IpcError::new(if drawn {
        "name_refused"
    } else {
        "name_empty"
    }))
}

/// "Your name": the name friends see on links made from now on. One press,
/// no question. `sharing` only. The answer is `{name, nameFrom}`.
///
/// # Errors
///
/// `wrong_window`, `name_empty`, `name_refused` ([`name_to_save`]), the
/// connector's codes ([`CODES`]).
// Tauri commands receive owned arguments by design.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn offer_name_set<R: Runtime>(
    webview: Webview<R>,
    state: State<'_, Arc<Approvals>>,
    name: String,
) -> Result<Value, IpcError> {
    windows::require(&webview, Window::Sharing)?;
    let n = name_to_save(&name)?;
    let mut p = Map::new();
    p.insert("name".to_owned(), Value::String(n.to_owned()));
    p.insert("confirmed".to_owned(), Value::Bool(true));
    let v = client_name(&state, p).await?;
    Ok(json!({
        "name": v.get("name").and_then(Value::as_str).filter(|n| batonly_core::pairing::name_ok(n)),
        "nameFrom": if v.get("from").and_then(Value::as_str) == Some("chosen") { "chosen" } else { "computer" },
    }))
}

async fn client_name(
    state: &Approvals,
    p: Map<String, Value>,
) -> Result<Map<String, Value>, IpcError> {
    let client = state
        .control()
        .ok_or_else(|| IpcError::new("no_connector"))?;
    client
        .call("invite.name", p, Some("invites"), WITHIN, false)
        .await
        .map(|(v, _)| v)
        .map_err(|e| {
            let e = e.error();
            if e.code == "bad_request" {
                IpcError::new("name_refused")
            } else {
                ipc_of(&e.code)
            }
        })
}

pub mod invite;

#[cfg(test)]
mod tests;
