//! The running connector's side of "What should your agent offer?" (C19,
//! #1420; [`crate::owner_skills`] holds the rules):
//! - the ops `skill.list`, `skill.switch_on`, `skill.switch_off`,
//!   `sharing.something_else_on` and `sharing.something_else_off`,
//!   `card.sentence_set` (C20, #1421: the owner's own sentence for a card,
//!   or back to the one Batonly drafts, N20), `card.files_on` and
//!   `card.files_off` (C25, #1426: "Friends can add a file" on one card,
//!   N22), and
//!   C23's `sharing.ask_on` and `sharing.ask_off` ("Ask me before each
//!   task"); `skill.list` also names the personal subscriptions friends'
//!   cards run on (C28, [`subscriptions`]);
//! - the skills watch: every [`WATCH_EVERY`] it withdraws a switched-on
//!   skill whose source changed, and when what would load differs from what
//!   loaded at start, it restarts the connector in this process at the next
//!   quiet moment, when no card is with the agent ([`Ended::Reload`]).
//!   Until then each such skill's row says `waiting`. The owner's lookup
//!   switch (C27, [`super::lookups_ops`]) is applied by the same restart.
//!   Once the restart is
//!   decided, a new card waits for it ([`ReloadGate`]): it stays in the
//!   durable inbox and is acted on by the next run, so no card is cut off.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use batonly_core::a2a::TaskState;
use serde_json::{Value, json};

use super::{Shared, cmd_code, command_refusal, connector_dir};
use crate::cards::{Label, Sentence};
use crate::owner_skills::{self, Root};

mod subscriptions;

/// How often the watch looks at the owner's skills.
pub const WATCH_EVERY: Duration = Duration::from_secs(30);

/// The owner's skills as this run of the connector loaded them.
#[derive(Debug, Clone, Default)]
pub struct OwnerSkillsSetup {
    /// The owner's program's skill folders ([`owner_skills::roots`]).
    pub roots: Vec<Root>,
    /// Per agent, the skills loaded at start, with their hashes.
    pub loaded: BTreeMap<String, Vec<(String, String)>>,
    /// Per agent, the skills `connector.toml` lists itself (a skill
    /// approved in the terminal loads only when listed, #427).
    pub listed: BTreeMap<String, BTreeSet<String>>,
    /// The agents this run gave the lookup tool (C27: `[[agents]] lookups`
    /// as `connector.toml` had it at start). The Agent Card's
    /// `cards.lookups` says this.
    pub lookups: BTreeSet<String>,
    /// Agents served with a copy per requester (`per_requester`): their
    /// copies each carry their own skill set, so the shared-agent
    /// held-back filter is not applied to them.
    pub per_requester: BTreeSet<String>,
    /// `[sharing] multiple_requesters`: the held-back filter for a shared
    /// agent is out of scope then (connector.md).
    pub multiple_requesters: bool,
}

/// What would load when this process last started again for the skills
/// (it outlives each run of the daemon in the process): the skills per
/// agent, and the agents with lookups on (C27).
type Wanted = (BTreeMap<String, Vec<(String, String)>>, BTreeSet<String>);
static RELOADED_FOR: std::sync::Mutex<Option<Wanted>> = std::sync::Mutex::new(None);

/// The Mode 2 keys of cards not yet acted on when a run stops for a
/// restart for the skills ([`ReloadGate`]), handed to the next run in this
/// process on the same data folder (memory only, as every held key). By
/// folder, so no other connector in the process (tests run several) takes
/// them.
type Carried = Vec<(std::path::PathBuf, String, crate::mode2::HeldKey)>;
static CARRIED_KEYS: std::sync::Mutex<Carried> = std::sync::Mutex::new(Vec::new());

/// Keep the Mode 2 keys of cards still in the inbox for the next run in
/// this process on `data_dir`.
pub(super) fn carry_keys(
    data_dir: &std::path::Path,
    keys: impl IntoIterator<Item = (String, crate::mode2::HeldKey)>,
) {
    CARRIED_KEYS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .extend(keys.into_iter().map(|(id, k)| (data_dir.to_owned(), id, k)));
}

/// The keys the last run on `data_dir` carried over, for a run that starts
/// there.
pub(super) fn carried_keys(
    data_dir: &std::path::Path,
) -> std::collections::HashMap<String, crate::mode2::HeldKey> {
    let mut all = CARRIED_KEYS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (mine, others): (Carried, Carried) = std::mem::take(&mut *all)
        .into_iter()
        .partition(|(d, _, _)| d == data_dir);
    *all = others;
    mine.into_iter().map(|(_, id, k)| (id, k)).collect()
}

/// Holds new cards from the moment a restart for the skills is decided
/// until this run stops, so no card is admitted and then cut off by it
/// (Randy, PR 1584). A card's admission and the watch's decision are
/// serialised by one lock: either the card is being admitted (the watch
/// waits for the next pass) or the gate is closed first (the card waits,
/// and the watch then looks at the store, where every card admitted before
/// is). A waiting card is never refused: when this run stops it stays in
/// the durable inbox, and the next run acts on it.
#[derive(Debug, Default)]
pub(super) struct ReloadGate {
    state: std::sync::Mutex<GateState>,
    opened: tokio::sync::Notify,
}

#[derive(Debug, Default)]
struct GateState {
    closed: bool,
    admitting: usize,
}

/// A card being admitted: the gate can't close until it is dropped.
pub(super) struct Admitting<'a>(&'a ReloadGate);

impl Drop for Admitting<'_> {
    fn drop(&mut self) {
        let mut s = self.0.lock();
        s.admitting = s.admitting.saturating_sub(1);
    }
}

/// Whether the watch may restart now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Decided {
    /// Restart: the gate stays closed until this run stops.
    Restart,
    /// A card is with the agent or being admitted: not now.
    NotNow,
}

impl ReloadGate {
    fn lock(&self) -> std::sync::MutexGuard<'_, GateState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Close the gate unless a card is being admitted, then ask
    /// `card_with_an_agent` (the store); open it again when one is.
    pub(super) fn decide(&self, card_with_an_agent: impl FnOnce() -> bool) -> Decided {
        {
            let mut s = self.lock();
            if s.admitting > 0 {
                return Decided::NotNow;
            }
            s.closed = true;
        }
        if card_with_an_agent() {
            self.open();
            return Decided::NotNow;
        }
        Decided::Restart
    }

    fn open(&self) {
        self.lock().closed = false;
        self.opened.notify_waiters();
    }

    /// Before a card the owner approves is started: `None` while the gate
    /// is closed.
    pub(super) fn try_enter(&self) -> Option<Admitting<'_>> {
        let mut s = self.lock();
        if s.closed {
            return None;
        }
        s.admitting += 1;
        Some(Admitting(self))
    }

    /// Before a card is admitted: wait while the gate is closed. `None`:
    /// the run stopped meanwhile (the card stays in the inbox).
    pub(super) async fn enter(
        &self,
        stop: &mut tokio::sync::watch::Receiver<bool>,
    ) -> Option<Admitting<'_>> {
        loop {
            let opened = self.opened.notified();
            tokio::pin!(opened);
            opened.as_mut().enable();
            {
                let mut s = self.lock();
                if !s.closed {
                    s.admitting += 1;
                    return Some(Admitting(self));
                }
            }
            tokio::select! {
                () = &mut opened => {}
                () = super::until_set(stop) => return None,
            }
        }
    }
}

/// The watch's own state.
#[derive(Debug, Default)]
pub(super) struct Watch {
    last: Option<Instant>,
    /// Said once in the log while a change waits for a quiet moment.
    waiting_said: bool,
    /// C18: each agent's card settings as last seen (`None` before the
    /// first look, which the start's own card check covers).
    cards_seen: Option<BTreeMap<String, String>>,
}

/// Task states in which a card is with the agent: a restart now could end
/// it. A card waiting for B's yes (`AUTH_REQUIRED`) is kept in the store
/// and survives a restart.
const WITH_THE_AGENT: &[TaskState] = &[
    TaskState::Submitted,
    TaskState::Working,
    TaskState::InputRequired,
];

/// The active, unexpired grants stored under `cdir`'s data directory, read
/// for a blocking owner-skills call (the skills list). A read that fails is
/// logged and gives no grants (the list says what the files say).
fn live_grants_in(
    cdir: &std::path::Path,
) -> Vec<(batonly_core::types::DeviceId, batonly_core::grant::Grant)> {
    let data_dir = cdir.parent().unwrap_or(cdir);
    let now = batonly_core::types::Timestamp::now();
    match crate::daemon::list_grants(data_dir) {
        Ok(gs) => gs
            .into_iter()
            .filter(|(_, g)| {
                g.status == batonly_core::grant::GrantStatus::Active && !g.is_expired_at(now)
            })
            .collect(),
        Err(e) => {
            batonly_core::elog!("batonly-connector: skills: grants could not be read: {e}");
            Vec::new()
        }
    }
}

impl OwnerSkillsSetup {
    /// What would load for `agent` now: approved and unchanged, and either
    /// listed in `connector.toml` or switched on from the owner's folders.
    fn would_load(
        &self,
        cdir: &std::path::Path,
        agent: &str,
    ) -> Result<Vec<(String, String)>, String> {
        let now = batonly_core::types::Timestamp::now();
        let live = live_grants_in(cdir);
        self.would_load_with(cdir, agent, &live, now)
    }

    /// [`Self::would_load`] with the live grants given: on a shared agent
    /// (one copy for every friend) a skill a live Mode 1/2 grant leaves out
    /// (explicit `never`, or an unlisted skill whose default is `never` or
    /// `ask`) does not load; an explicit `ask` stays loaded and waiting.
    /// The watch sees a grant change that lets it load and restarts then.
    fn would_load_with(
        &self,
        cdir: &std::path::Path,
        agent: &str,
        live: &[(batonly_core::types::DeviceId, batonly_core::grant::Grant)],
        now: batonly_core::types::Timestamp,
    ) -> Result<Vec<(String, String)>, String> {
        let sourced: BTreeSet<String> = owner_skills::load(cdir, agent)?
            .map(|r| r.sources.into_iter().map(|s| s.name).collect())
            .unwrap_or_default();
        let listed = self.listed.get(agent);
        let mut out: Vec<(String, String)> = owner_skills::loadable(cdir, agent)?
            .into_iter()
            .filter(|(n, _)| sourced.contains(n) || listed.is_some_and(|l| l.contains(n)))
            .collect();
        if !self.multiple_requesters && !self.per_requester.contains(agent) {
            out.retain(|(n, _)| !owner_skills::held_back::holds_back(live, agent, n, now));
        }
        Ok(out)
    }
}

/// The log's lines for the skills of `agent` withdrawn now because their
/// source changed: the withdrawal, then whose cards it no longer holds
/// back ([`owner_skills::withdrawn_lines`], Dee's words).
pub(super) fn log_withdrawn(cdir: &std::path::Path, agent: &str, gone: &[String]) {
    for n in gone {
        batonly_core::elog!(
            "batonly-connector: skill {n} of {agent} changed since it was switched on; it is withdrawn until switched on again"
        );
    }
    for l in owner_skills::withdrawn_lines(cdir, agent, gone) {
        batonly_core::elog!("batonly-connector: {l}");
    }
}

impl Shared {
    /// The skills watch, from the ticker.
    pub(super) fn watch_owner_skills(&self) {
        let Some(setup) = &self.owner_skills else {
            return;
        };
        {
            let mut w = self
                .owner_skills_watch
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if w.last.is_some_and(|t| t.elapsed() < WATCH_EVERY) {
                return;
            }
            w.last = Some(Instant::now());
        }
        let cdir = connector_dir(&self.data_dir);
        let now = self.now();
        let live: Vec<_> = match self.orch.store().grants() {
            Ok(gs) => gs
                .into_iter()
                .filter(|g| {
                    g.status == batonly_core::grant::GrantStatus::Active && !g.is_expired_at(now)
                })
                .map(|g| (g.requester.clone(), g))
                .collect(),
            Err(e) => {
                batonly_core::elog!("batonly-connector: skills: grants could not be read: {e}");
                return;
            }
        };
        let mut pending = false;
        let mut wanted = BTreeMap::new();
        for a in &self.agents {
            match owner_skills::check_sources(&cdir, &a.id) {
                Ok(gone) => log_withdrawn(&cdir, &a.id, &gone),
                Err(e) => batonly_core::elog!("batonly-connector: skills of {}: {e}", a.id),
            }
            match setup.would_load_with(&cdir, &a.id, &live, now) {
                Ok(now) => {
                    let then = setup.loaded.get(&a.id).cloned().unwrap_or_default();
                    pending |= now != then;
                    wanted.insert(a.id.clone(), now);
                }
                Err(e) => batonly_core::elog!("batonly-connector: skills of {}: {e}", a.id),
            }
        }
        self.watch_cards(&cdir);
        // C27: the lookup switch as the file has it now (the file that is
        // not the app's is never written by it: what loaded stands).
        let lookups = if self.other_config_file {
            None
        } else {
            super::lookups_ops::lookups_in_file(&self.data_dir)
        }
        .unwrap_or_else(|| setup.lookups.clone());
        pending |= lookups != setup.lookups;
        let wanted = (wanted, lookups);
        if !pending {
            return;
        }
        // A start for this same set already ran and did not load it (the
        // runtime refused one, say): never start again for it, or the
        // connector would start every 30 s. A next change is a new set.
        {
            let last = RELOADED_FOR
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if last.as_ref() == Some(&wanted) {
                let mut w = self
                    .owner_skills_watch
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !w.waiting_said {
                    w.waiting_said = true;
                    batonly_core::elog!(
                        "batonly-connector: the skills switched on did not all load at the last start; see the lines above, and restart the connector once fixed"
                    );
                }
                return;
            }
        }
        if self.reload_gate.decide(|| self.card_with_an_agent()) == Decided::NotNow {
            let mut w = self
                .owner_skills_watch
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !w.waiting_said {
                w.waiting_said = true;
                batonly_core::elog!(
                    "batonly-connector: the skills changed; the change applies when no card is with the agent"
                );
            }
            return;
        }
        *RELOADED_FOR
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(wanted);
        batonly_core::elog!(
            "batonly-connector: the skills or lookups changed; starting again to apply them"
        );
        self.reload_exit.send_replace(true);
    }

    /// Tests: decide the restart for the skills as the watch does once
    /// what would load has changed (the fake runtime has no skills of its
    /// own, so the watch never runs there). Whether it was decided; then
    /// the run's end is [`super::Ended::Reload`].
    #[cfg(any(test, feature = "test-util"))]
    pub(super) fn decide_skills_restart(&self) -> bool {
        if self.reload_gate.decide(|| self.card_with_an_agent()) == Decided::NotNow {
            return false;
        }
        self.reload_exit.send_replace(true);
        true
    }

    /// C18: a change the owner made to a card (its sentence, its file
    /// switch, the agent offered as cards or not) reaches every friend
    /// without them doing anything: the cards that differ from the ones last
    /// sent go out again ([`Shared::refresh_changed_cards`]), each with
    /// `card_revision` + 1. A skill switched on or off reaches them at the
    /// start that loads it.
    fn watch_cards(&self, cdir: &std::path::Path) {
        let mut seen = BTreeMap::new();
        for a in &self.agents {
            match owner_skills::load(cdir, &a.id) {
                Ok(r) => {
                    let said = serde_json::to_string(&r.map(|r| r.cards)).unwrap_or_default();
                    seen.insert(a.id.clone(), said);
                }
                Err(e) => batonly_core::elog!("batonly-connector: cards of {}: {e}", a.id),
            }
        }
        let changed = {
            let mut w = self
                .owner_skills_watch
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let changed = w.cards_seen.as_ref().is_some_and(|prev| *prev != seen);
            w.cards_seen = Some(seen);
            changed
        };
        if changed {
            let sent = self.refresh_changed_cards();
            if !sent.is_empty() {
                batonly_core::elog!(
                    "batonly-connector: the cards changed; sent to {} friend(s)",
                    sent.len()
                );
            }
        }
    }

    /// Whether any card is with an agent now (or the store can't tell).
    fn card_with_an_agent(&self) -> bool {
        self.orch
            .store()
            .tasks_in_states(WITH_THE_AGENT)
            .map_or(true, |t| !t.is_empty())
    }

    /// The ops of [`crate::owner_skills`]: `None` for any other op.
    #[allow(clippy::too_many_lines)] // the checks, the op, the lookups and subscriptions, the grants that follow
    pub(super) async fn owner_skill_command(&self, op: &str, body: &Value) -> Option<Value> {
        if !matches!(
            op,
            "skill.list"
                | "skill.switch_on"
                | "skill.switch_off"
                | "sharing.something_else_on"
                | "sharing.something_else_off"
                | "card.files_off"
                | "card.files_on"
                | "card.sentence_set"
                | "sharing.ask_on"
                | "sharing.ask_off"
        ) {
            return None;
        }
        let Some(setup) = self.owner_skills.clone() else {
            return Some(command_refusal(
                cmd_code::COMMAND_FAILED,
                "this connector's runtime has no skills of its own to offer",
                json!({}),
            ));
        };
        let Some(agent) = body.get("agent").and_then(Value::as_str) else {
            return Some(bad("agent"));
        };
        if !self.agents.iter().any(|a| a.id == agent) {
            return Some(command_refusal(
                cmd_code::BAD_REQUEST,
                "this connector shares no such agent",
                json!({"member": "agent"}),
            ));
        }
        let skill = body.get("skill").and_then(Value::as_str).map(str::to_owned);
        let lookups_wanted = op == "skill.list";
        // Item 865: a switch off narrows the live grants at admission.
        // Switch-on never widens a live grant (Sam, 16 Dec 2026).
        let follow = matches!(op, "skill.switch_off" | "sharing.something_else_off");
        let (setup_lookups, agent_id) = (setup.lookups.clone(), agent.to_owned());
        // The labels the running Agent Card drafts from (N20): a skill
        // switched on since start is drafted from its approval record.
        let labels: BTreeMap<String, Label> = self
            .agents
            .iter()
            .filter(|a| a.id == agent)
            .flat_map(|a| a.skills.iter().map(|s| (s.id.clone(), s.label())))
            .collect();
        let sentence = body.get("sentence").cloned();
        let start = body.get("start") == Some(&Value::Bool(true));
        let (cdir, agent, op) = (
            connector_dir(&self.data_dir),
            agent.to_owned(),
            op.to_owned(),
        );
        let r = tokio::task::spawn_blocking(move || {
            let call = Call {
                labels: &labels,
                skill: skill.as_deref(),
                sentence: sentence.as_ref(),
                start,
            };
            owner_skill_blocking(&cdir, &setup, &agent, &op, &call)
        })
        .await
        .unwrap_or_else(|_| {
            command_refusal(
                cmd_code::COMMAND_FAILED,
                "the connector failed while changing the skills",
                json!({}),
            )
        });
        let mut r = r;
        if lookups_wanted && r.get("ok") == Some(&Value::Bool(true)) {
            // C27: the lookup switch, and a pause for the whole computer.
            let in_file = if self.other_config_file {
                None
            } else {
                let dir = self.data_dir.clone();
                tokio::task::spawn_blocking(move || super::lookups_ops::lookups_in_file(&dir))
                    .await
                    .ok()
                    .flatten()
            };
            r["lookups"] = super::lookups_ops::view(
                in_file.as_ref(),
                &setup_lookups,
                &agent_id,
                &crate::lookup::net::SystemNet,
                self.home.as_ref(),
            )
            .await;
        }
        if lookups_wanted && r.get("ok") == Some(&Value::Bool(true)) {
            // C28: the personal subscriptions friends' cards run on.
            let on_copies = self
                .copies
                .as_ref()
                .is_some_and(|c| c.serves_agent(&agent_id));
            let config = (!self.other_config_file).then(|| super::config_path(&self.data_dir));
            r["subscriptions"] =
                subscriptions::subscriptions(self.data_dir.clone(), config, on_copies).await;
        }
        if follow && r.get("ok") == Some(&Value::Bool(true)) {
            // A re-issue that fails is tried again by the expiry pass.
            self.reissue_on_switches().await;
        }
        // A switch is looked at by the watch's next pass, not in 30 s.
        self.look_again_soon();
        Some(r)
    }

    /// The skills watch looks at its next pass, not in 30 s.
    pub(super) fn look_again_soon(&self) {
        self.owner_skills_watch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last = None;
    }
}

/// What an op of [`owner_skill_blocking`] is given beyond its name.
struct Call<'a> {
    /// The labels of the skills the running Agent Card lists, by ID
    /// ([`super::config::SkillSpec::label`]).
    labels: &'a BTreeMap<String, Label>,
    /// `skill`.
    skill: Option<&'a str>,
    /// `sentence` (`card.sentence_set`): a sentence, or `null` for the
    /// drafted one.
    sentence: Option<&'a Value>,
    /// `start` (`card.files_on`, C45): on only if never set.
    start: bool,
}

fn owner_skill_blocking(
    cdir: &std::path::Path,
    setup: &OwnerSkillsSetup,
    agent: &str,
    op: &str,
    call: &Call<'_>,
) -> Value {
    let skill = call.skill;
    let store = |e: String| command_refusal(cmd_code::STORE_ERROR, e, json!({}));
    let switched = |e: owner_skills::SwitchError| {
        let code = match e.code {
            "switch_failed" => cmd_code::STORE_ERROR,
            c => c,
        };
        command_refusal(code, e.message, json!({}))
    };
    match op {
        "skill.list" => match list(cdir, setup, agent, call.labels) {
            Ok(v) => v,
            Err(e) => store(e),
        },
        "skill.switch_on" | "skill.switch_off" => {
            let Some(name) = skill.filter(|n| crate::shared_skills::valid_name(n)) else {
                return bad("skill");
            };
            let r = if op == "skill.switch_on" {
                owner_skills::switch_on(cdir, &setup.roots, agent, name, None).map(|_| true)
            } else {
                owner_skills::switch_off(cdir, agent, name)
            };
            match r {
                Ok(changed) => json!({"ok": true, "skill": name, "changed": changed}),
                Err(e) => switched(e),
            }
        }
        "card.sentence_set" => sentence_set(cdir, agent, call),
        "card.files_on" | "card.files_off" => files_set(cdir, agent, call, op == "card.files_on"),
        "sharing.ask_on" | "sharing.ask_off" => {
            let on = op == "sharing.ask_on";
            // Only the switch changes: a card already in the owner's hand
            // stays there until pressed or until its deadline (N24).
            match owner_skills::set_ask_each_task(cdir, agent, on) {
                Ok(()) => json!({
                    "ok": true,
                    "ask_each_task": on,
                    "cards_waiting": cards_waiting_or_null(cdir, agent),
                }),
                Err(e) => store(e),
            }
        }
        _ => {
            let on = op == "sharing.something_else_on";
            match owner_skills::set_something_else(cdir, agent, on) {
                Ok(()) => json!({"ok": true, "something_else": on}),
                Err(e) => store(e),
            }
        }
    }
}

fn bad(member: &str) -> Value {
    command_refusal(
        cmd_code::BAD_REQUEST,
        format!("{member} is missing or not valid"),
        json!({"member": member}),
    )
}

/// The label a card of `agent` is drafted from, and the name a person
/// reads for the skill: the running Agent Card's (`labels`), else, for a
/// skill not on it (switched on since start, or off), its readable name
/// ([`crate::cards::readable_name`]), as the next start will list it.
fn label_of(labels: &BTreeMap<String, Label>, skill: &str) -> Label {
    labels.get(skill).cloned().unwrap_or_else(|| Label {
        name: crate::cards::readable_name(skill),
    })
}

/// A card as the owner sees it: its name (the label's, the title a
/// friend's list shows, C45), its sentence now, `drafted` while it is the
/// one Batonly drafted (N20), and "Friends can add a file".
fn card_view(rec: Option<&owner_skills::OwnerSwitches>, skill: &str, label: &Label) -> Value {
    let setting = rec.and_then(|r| r.cards.get(skill));
    let (sentence, drafted) = crate::cards::sentence_of(setting, skill, label);
    json!({
        "name": label.name,
        "sentence": sentence,
        "drafted": drafted,
        "files": setting.is_some_and(|s| s.files),
    })
}

/// `card.sentence_set`: the owner's own sentence for a skill switched on,
/// checked as card.md says (`sentence`), or `null`: back to the drafted
/// one. The answer is the card as it is now ([`card_view`]); the skills
/// watch sends it to every friend at its next look.
fn sentence_set(cdir: &std::path::Path, agent: &str, call: &Call<'_>) -> Value {
    let Some(skill) = call.skill.filter(|n| crate::shared_skills::valid_name(n)) else {
        return bad("skill");
    };
    let sentence = match call.sentence {
        Some(Value::Null) => None,
        Some(v @ Value::Array(_)) => {
            match serde_json::from_value::<Sentence>(v.clone())
                .map_err(|_| "the sentence is not a list of text and gap parts".to_owned())
                .and_then(|s| s.check().map(|()| s))
            {
                Ok(s) => Some(s),
                Err(e) => {
                    return command_refusal(
                        cmd_code::BAD_REQUEST,
                        e,
                        json!({"member": "sentence"}),
                    );
                }
            }
        }
        _ => return bad("sentence"),
    };
    if let Err(v) = switched_on(cdir, agent, skill) {
        return v;
    }
    let store = |e: String| command_refusal(cmd_code::STORE_ERROR, e, json!({}));
    if let Err(e) = owner_skills::set_card_sentence(cdir, agent, skill, sentence) {
        return store(e);
    }
    let rec = match owner_skills::load(cdir, agent) {
        Ok(r) => r,
        Err(e) => return store(e),
    };
    let label = label_of(call.labels, skill);
    json!({"ok": true, "skill": skill, "card": card_view(rec.as_ref(), skill, &label)})
}

/// Whether `skill` is one of the approved skills of `agent` and the agent
/// is offered as cards (its record exists): a card's setting never turns
/// cards on by itself. Otherwise the refusal.
fn switched_on(cdir: &std::path::Path, agent: &str, skill: &str) -> Result<(), Value> {
    let store = |e: String| command_refusal(cmd_code::STORE_ERROR, e, json!({}));
    let not_on = || {
        command_refusal(
            cmd_code::BAD_REQUEST,
            "that skill is not switched on",
            json!({"member": "skill"}),
        )
    };
    match owner_skills::is_switched_on(cdir, agent, skill) {
        Ok(true) => Ok(()),
        Ok(false) => Err(not_on()),
        Err(e) => Err(store(e)),
    }
}

/// `card.files_on` and `card.files_off` (C25, N22): "Friends can add a
/// file" on one card of a skill switched on. On widens what a friend may
/// send (`dialog`, from the `sharing` window, N10); off only narrows, and a
/// card already waiting with a file then ends `card_file_not_allowed` at
/// its start (card.md rule 8). The answer is the card as it is now
/// ([`card_view`]); the skills watch sends it to every friend at its next
/// look.
fn files_set(cdir: &std::path::Path, agent: &str, call: &Call<'_>, on: bool) -> Value {
    let Some(skill) = call.skill.filter(|n| crate::shared_skills::valid_name(n)) else {
        return bad("skill");
    };
    if let Err(v) = switched_on(cdir, agent, skill) {
        return v;
    }
    let store = |e: String| command_refusal(cmd_code::STORE_ERROR, e, json!({}));
    let set = if on && call.start {
        owner_skills::start_card_files(cdir, agent, skill).map(|_| ())
    } else {
        owner_skills::set_card_files(cdir, agent, skill, on)
    };
    if let Err(e) = set {
        return store(e);
    }
    let rec = match owner_skills::load(cdir, agent) {
        Ok(r) => r,
        Err(e) => return store(e),
    };
    let label = label_of(call.labels, skill);
    json!({"ok": true, "skill": skill, "card": card_view(rec.as_ref(), skill, &label)})
}

/// How many of `agent`'s cards wait in the owner's hand
/// (`TASK_STATE_AUTH_REQUIRED`, whatever the wait is for): the number the
/// switch's line gives before "Ask me before each task" is turned off (N24).
/// Turning it off leaves each of them waiting. No task store yet: none.
///
/// # Errors
///
/// The task store can't be read.
pub(crate) fn cards_waiting(cdir: &std::path::Path, agent: &str) -> Result<usize, String> {
    let path = cdir.join("tasks.sqlite");
    if !path.exists() {
        return Ok(0);
    }
    let store = crate::store::TaskStore::open_read_only(&path).map_err(|e| e.to_string())?;
    Ok(store
        .tasks_in_states(&[TaskState::AuthRequired])
        .map_err(|e| e.to_string())?
        .iter()
        .filter(|t| t.agent_id == agent)
        .count())
}

/// [`cards_waiting`], or `null` when the task store can't be read: the
/// count is for one line, and never fails the answer it is in.
fn cards_waiting_or_null(cdir: &std::path::Path, agent: &str) -> Value {
    cards_waiting(cdir, agent).map_or(Value::Null, |n| json!(n))
}

/// `skill.list`'s answer: each row of [`owner_skills::rows`] with
/// `waiting` (switched on or off, not yet applied by this run), `title`
/// (the name a person reads: the card's name, [`label_of`]) and, for a
/// skill switched on, its `card` ([`card_view`]), the two switches for the
/// whole agent (`null` until the owner chose), and `cards_waiting`
/// ([`cards_waiting_or_null`]).
fn list(
    cdir: &std::path::Path,
    setup: &OwnerSkillsSetup,
    agent: &str,
    labels: &BTreeMap<String, Label>,
) -> Result<Value, String> {
    let (rows, gone) = owner_skills::rows_and_withdrawn(cdir, &setup.roots, agent)?;
    log_withdrawn(cdir, agent, &gone);
    let rec = owner_skills::load(cdir, agent)?;
    let loaded: BTreeSet<&str> = setup
        .loaded
        .get(agent)
        .map(|v| v.iter().map(|(n, _)| n.as_str()).collect())
        .unwrap_or_default();
    let would: BTreeSet<String> = setup
        .would_load(cdir, agent)?
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    let rows: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let waiting = would.contains(&r.name) != loaded.contains(r.name.as_str());
            let mut v = serde_json::to_value(&r).unwrap_or_default();
            v["waiting"] = json!(waiting);
            let label = label_of(labels, &r.name);
            // The name a person reads (Dee, 16 Dec 2026): the card's.
            v["title"] = json!(label.name);
            if r.on && rec.is_some() {
                v["card"] = card_view(rec.as_ref(), &r.name, &label);
            }
            v
        })
        .collect();
    Ok(json!({
        "ok": true,
        "agent": agent,
        "skills": rows,
        "something_else": rec.as_ref().and_then(|r| r.something_else),
        "ask_each_task": rec.as_ref().and_then(|r| r.ask_each_task),
        "cards_waiting": cards_waiting_or_null(cdir, agent),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owner_skills::RootKind;

    mod files_c25;
    mod sentence_c102;

    /// The race of a card and the restart (Randy, PR 1584): a card being
    /// admitted holds the restart off; once the restart is decided a new
    /// card waits, is never admitted, and is kept when the run stops; when
    /// the store shows a card with the agent, the gate opens again.
    #[tokio::test]
    async fn a_card_and_the_restart_never_overlap() {
        let (stop_tx, _) = tokio::sync::watch::channel(false);
        let gate = ReloadGate::default();

        // A card admitted first: no restart now, and the store is not even
        // asked.
        let a = gate.enter(&mut stop_tx.subscribe()).await.unwrap();
        assert_eq!(gate.decide(|| panic!("asked")), Decided::NotNow);
        drop(a);

        // A card with the agent (in the store): not now, and the gate opens.
        assert_eq!(gate.decide(|| true), Decided::NotNow);
        assert!(gate.enter(&mut stop_tx.subscribe()).await.is_some());

        // Decided: an owner's approval is not started, and a card that
        // comes now waits.
        assert_eq!(gate.decide(|| false), Decided::Restart);
        assert!(gate.try_enter().is_none());
        let mut rx = stop_tx.subscribe();
        let waiting = gate.enter(&mut rx);
        tokio::pin!(waiting);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut waiting)
                .await
                .is_err(),
            "a card was admitted after the restart was decided"
        );
        // The run stops for the restart: the card is not admitted (its row
        // stays in the inbox for the next run).
        stop_tx.send_replace(true);
        assert!(waiting.await.is_none());
    }

    /// The gate opening wakes a waiting card.
    #[tokio::test]
    async fn a_waiting_card_goes_on_when_the_gate_opens() {
        let (stop_tx, _) = tokio::sync::watch::channel(false);
        let gate = std::sync::Arc::new(ReloadGate::default());
        assert_eq!(gate.decide(|| false), Decided::Restart);
        let g = std::sync::Arc::clone(&gate);
        let mut rx = stop_tx.subscribe();
        let t = tokio::spawn(async move { g.enter(&mut rx).await.is_some() });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!t.is_finished());
        gate.open();
        assert!(t.await.unwrap());
    }

    /// N24: the count is the agent's cards in the owner's hand, and
    /// turning the switch off leaves each of them waiting. The handler
    /// touches no task, so the state check here is a guard; the proof that
    /// nothing starts is `cards_admission`'s
    /// `turning_ask_off_starts_no_waiting_card_and_it_goes_back_after_a_day`,
    /// which turns the switch with `set_ask_each_task`, the only call this op
    /// makes.
    #[test]
    fn ask_off_counts_the_waiting_cards_and_starts_none() {
        use crate::store::{TaskStore, tests::record};
        let t = tempfile::tempdir().unwrap();
        let cdir = t.path().join("connector");
        std::fs::create_dir_all(&cdir).unwrap();
        let setup = OwnerSkillsSetup::default();
        let labels = BTreeMap::new();
        let call = Call {
            labels: &labels,
            skill: None,
            sentence: None,
            start: false,
        };
        let run = |op: &str| owner_skill_blocking(&cdir, &setup, "research", op, &call);
        // No task store yet: nothing waits.
        assert_eq!(run("sharing.ask_on")["cards_waiting"], 0);
        let store = TaskStore::open(&cdir.join("tasks.sqlite")).unwrap();
        for (id, state, agent) in [
            ("tsk_a", TaskState::AuthRequired, "research"),
            ("tsk_b", TaskState::AuthRequired, "research"),
            ("tsk_c", TaskState::AuthRequired, "other"),
            ("tsk_d", TaskState::Working, "research"),
        ] {
            let mut r = record(id, &format!("m_{id}"), state);
            r.agent_id = agent.into();
            store.insert_task(&r, &[]).unwrap();
        }
        assert_eq!(run("skill.list")["cards_waiting"], 2);
        // A store that can't be read: the count is null, and the answer and
        // the switch are not lost for it.
        std::fs::create_dir_all(t.path().join("broken")).unwrap();
        std::fs::write(t.path().join("broken").join("tasks.sqlite"), "not sqlite").unwrap();
        let broken = owner_skill_blocking(
            &t.path().join("broken"),
            &setup,
            "research",
            "sharing.ask_on",
            &call,
        );
        assert_eq!(broken["ok"], true, "{broken}");
        assert_eq!(broken["cards_waiting"], Value::Null);
        let v = run("sharing.ask_off");
        assert_eq!(v["cards_waiting"], 2, "{v}");
        for id in ["tsk_a", "tsk_b"] {
            let t = store.task(id).unwrap().unwrap();
            assert_eq!(t.state, TaskState::AuthRequired, "{id}");
        }
    }

    /// The handler of each op: list, switch on and off (with `waiting`
    /// until a start applies it), the refusal codes, and "Something else".
    #[test]
    fn owner_skill_ops_list_switch_and_refuse() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src");
        for (n, extra) in [("tone", false), ("pdf", true)] {
            let d = src.join(n);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(
                d.join("SKILL.md"),
                format!("---\nname: {n}\ndescription: {n} line\n---\nDo it.\n"),
            )
            .unwrap();
            if extra {
                std::fs::write(d.join("run.py"), "").unwrap();
            }
        }
        let cdir = t.path().join("connector");
        std::fs::create_dir_all(&cdir).unwrap();
        let setup = OwnerSkillsSetup {
            roots: vec![Root {
                kind: RootKind::OpenclawManaged,
                dir: src,
            }],
            ..OwnerSkillsSetup::default()
        };
        let labels = BTreeMap::new();
        let run = |op: &str, skill: Option<&str>| {
            let call = Call {
                labels: &labels,
                skill,
                sentence: None,
                start: false,
            };
            owner_skill_blocking(&cdir, &setup, "research", op, &call)
        };
        let v = run("skill.list", None);
        assert_eq!(v["ok"], true, "{v}");
        let rows = v["skills"].as_array().unwrap();
        assert_eq!(rows[0]["name"], "pdf");
        assert_eq!(rows[0]["offer"], "needs_tools");
        assert_eq!(rows[1]["offer"], "offerable");
        assert_eq!(rows[1]["on"], false);
        assert_eq!(v["something_else"], Value::Null);

        let v = run("skill.switch_on", Some("tone"));
        assert_eq!(v["ok"], true, "{v}");
        let v = run("skill.list", None);
        let tone = &v["skills"][1];
        assert_eq!(tone["on"], true);
        // Not loaded by this run yet: waiting for the next start.
        assert_eq!(tone["waiting"], true);

        for (skill, code) in [
            (Some("pdf"), "skill_not_offerable"),
            (Some("nope"), "skill_not_found"),
            (Some("../x"), "bad_request"),
            (None, "bad_request"),
        ] {
            let v = run("skill.switch_on", skill);
            assert_eq!(v["code"], code, "{skill:?}: {v}");
        }

        let v = run("skill.switch_off", Some("tone"));
        assert_eq!(v["changed"], true, "{v}");
        let v = run("skill.list", None);
        assert_eq!(v["skills"][1]["on"], false);
        assert_eq!(v["skills"][1]["waiting"], false);

        let v = run("sharing.something_else_on", None);
        assert_eq!(v["something_else"], true, "{v}");
        let v = run("sharing.something_else_off", None);
        assert_eq!(v["something_else"], false, "{v}");
        assert_eq!(run("skill.list", None)["something_else"], false);

        // "Ask me before each task" (C23): off to start, each op sets it,
        // and the answer says how many cards still wait.
        let v = run("skill.list", None);
        assert_eq!(v["ask_each_task"], Value::Null);
        assert_eq!(v["cards_waiting"], 0);
        let v = run("sharing.ask_on", None);
        assert_eq!(
            (&v["ask_each_task"], &v["cards_waiting"]),
            (&json!(true), &json!(0)),
            "{v}"
        );
        assert_eq!(run("skill.list", None)["ask_each_task"], true);
        let v = run("sharing.ask_off", None);
        assert_eq!(v["ask_each_task"], false, "{v}");
        assert_eq!(run("skill.list", None)["ask_each_task"], false);
    }

    /// #44: `would_load` on a shared agent leaves out a skill a live
    /// Mode 1/2 grant leaves out (explicit `never`, or unlisted with default
    /// `never`/`ask`), so the watch sees the grant change that lets it load
    /// and restarts then; an explicit `ask` stays loaded and waits. A
    /// per-requester agent and `multiple_requesters` are not filtered.
    #[test]
    fn a_shared_agents_would_load_follows_the_live_grants() {
        use batonly_core::grant::{Grant, GrantStatus, SkillPolicy};
        use batonly_core::types::Timestamp;

        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src");
        for n in ["old", "new"] {
            let d = src.join(n);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(
                d.join("SKILL.md"),
                format!("---\nname: {n}\ndescription: {n} line\n---\nDo {n}.\n"),
            )
            .unwrap();
        }
        let cdir = t.path().join("connector");
        std::fs::create_dir_all(&cdir).unwrap();
        let roots = vec![Root {
            kind: RootKind::OpenclawManaged,
            dir: src,
        }];
        for n in ["old", "new"] {
            owner_skills::switch_on(&cdir, &roots, "research", n, None).unwrap();
        }
        let setup = OwnerSkillsSetup {
            roots,
            ..OwnerSkillsSetup::default()
        };
        let now: Timestamp = "2026-12-01T00:00:00Z".parse().unwrap();
        let mk = |skills: &[(&str, SkillPolicy)], default: SkillPolicy| {
            let dev = crate::sharing::tests::dev(1);
            let mut g = crate::sharing::tests::grant(&dev, &["research"], GrantStatus::Active);
            g.expires_at = None;
            let a = &mut g.agents[0];
            a.skills.clear();
            for (name, p) in skills {
                a.skills.insert((*name).to_owned(), *p);
            }
            a.default_skill_policy = default;
            (dev, g)
        };
        let names = |live: &[(batonly_core::types::DeviceId, Grant)]| {
            setup
                .would_load_with(&cdir, "research", live, now)
                .unwrap()
                .into_iter()
                .map(|(n, _)| n)
                .collect::<Vec<_>>()
        };
        let old_never = mk(&[("old", SkillPolicy::Auto)], SkillPolicy::Never);
        let old_ask_default = mk(&[("old", SkillPolicy::Auto)], SkillPolicy::Ask);
        let new_auto = mk(
            &[("old", SkillPolicy::Auto), ("new", SkillPolicy::Auto)],
            SkillPolicy::Never,
        );
        // The old grant omits `new` (default never) or has default ask:
        // `new` is held back.
        assert_eq!(names(std::slice::from_ref(&old_never)), ["old"]);
        assert_eq!(names(&[old_ask_default]), ["old"]);
        // An explicit ask on `new` keeps it loaded: the friend's cards wait
        // for the owner as before (explicit ask is honoured).
        let old_explicit_ask = mk(
            &[("old", SkillPolicy::Auto), ("new", SkillPolicy::Ask)],
            SkillPolicy::Never,
        );
        assert_eq!(
            names(std::slice::from_ref(&old_explicit_ask)),
            ["new", "old"]
        );
        // The new auto grant alone: both load.
        assert_eq!(names(std::slice::from_ref(&new_auto)), ["new", "old"]);
        // Old grant still live beside the new auto grant: `new` stays held.
        assert_eq!(names(&[old_never.clone(), new_auto.clone()]), ["old"]);
        // The old grant ended: the change the watch notices loads `new`.
        let mut ended = old_never;
        ended.1.status = GrantStatus::Revoked;
        assert_eq!(names(&[ended, new_auto]), ["new", "old"]);
        // The same grant under a per-requester agent is not filtered.
        let mut per = setup.clone();
        per.per_requester.insert("research".to_owned());
        let old_again = mk(&[("old", SkillPolicy::Auto)], SkillPolicy::Never);
        assert_eq!(
            per.would_load_with(&cdir, "research", &[old_again], now)
                .unwrap()
                .into_iter()
                .map(|(n, _)| n)
                .collect::<Vec<_>>(),
            ["new", "old"]
        );
        // `[sharing] multiple_requesters` is out of scope: not filtered.
        let mut multi = setup;
        multi.multiple_requesters = true;
        let old_again = mk(&[("old", SkillPolicy::Auto)], SkillPolicy::Never);
        assert_eq!(
            multi
                .would_load_with(&cdir, "research", &[old_again], now)
                .unwrap()
                .into_iter()
                .map(|(n, _)| n)
                .collect::<Vec<_>>(),
            ["new", "old"]
        );
    }

    /// The body of each skill of [`Owner`]: what must never reach a card.
    const SECRET: &str = "sk-or-v1-0123456789abcdef hunter2 PRIVATE-NOTES";

    /// An owner with two skills, `tone` and `pdf`, whose bodies hold
    /// [`SECRET`], none switched on.
    struct Owner {
        _t: tempfile::TempDir,
        cdir: std::path::PathBuf,
        setup: OwnerSkillsSetup,
    }

    impl Owner {
        fn new() -> Self {
            let t = tempfile::tempdir().unwrap();
            let src = t.path().join("src");
            for (n, line) in [("tone", "Write in a calm tone"), ("pdf", "Make PDFs")] {
                let d = src.join(n);
                std::fs::create_dir_all(&d).unwrap();
                std::fs::write(
                    d.join("SKILL.md"),
                    format!(
                        "---\nname: {n}\ndescription: {line}\n---\nKey: {SECRET}\nAlways answer calmly.\n"
                    ),
                )
                .unwrap();
            }
            let cdir = t.path().join("connector");
            std::fs::create_dir_all(&cdir).unwrap();
            let setup = OwnerSkillsSetup {
                roots: vec![Root {
                    kind: RootKind::OpenclawManaged,
                    dir: src,
                }],
                ..OwnerSkillsSetup::default()
            };
            Self { _t: t, cdir, setup }
        }

        fn run_with(
            &self,
            labels: &BTreeMap<String, Label>,
            op: &str,
            skill: Option<&str>,
            sentence: Option<&Value>,
        ) -> Value {
            let call = Call {
                labels,
                skill,
                sentence,
                start: false,
            };
            owner_skill_blocking(&self.cdir, &self.setup, "research", op, &call)
        }

        fn run(&self, op: &str, skill: Option<&str>, sentence: Option<&Value>) -> Value {
            self.run_with(&BTreeMap::new(), op, skill, sentence)
        }

        /// `tone`'s card in `skill.list`.
        fn tone_card(&self) -> Option<Value> {
            let v = self.run("skill.list", None, None);
            v["skills"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["name"] == "tone")
                .unwrap()
                .get("card")
                .cloned()
        }
    }

    fn mine() -> Value {
        json!([
            {"text": "Make "}, {"gap": "which text", "word": "my letter"},
            {"text": " calmer for "}, {"gap": "who reads it"}
        ])
    }

    /// C20 (N20): a skill switched on gets the sentence Batonly drafts
    /// from its readable name (Dee, 16 Dec 2026), with nothing of its line
    /// or body; the owner
    /// changes any word and any gap with `card.sentence_set`, and the
    /// change is kept, also when the skill is switched off and on again;
    /// `null` goes back to the draft.
    #[test]
    fn the_drafted_sentence_and_the_owners_change() {
        let o = Owner::new();
        // Off: no card.
        assert_eq!(o.tone_card(), None);
        assert_eq!(o.run("skill.switch_on", Some("tone"), None)["ok"], true);
        let drafted = json!({
            "name": "Tone",
            "sentence": [{"text": "Tone: "}, {"gap": "what you need"}],
            "drafted": true,
            "files": false,
        });
        let list = o.run("skill.list", None, None);
        assert_eq!(o.tone_card(), Some(drafted.clone()), "{list}");
        // The row's title is the card's name; the row's name stays the ID.
        assert_eq!(list["skills"][1]["title"], "Tone", "{list}");
        assert_eq!(list["skills"][1]["name"], "tone", "{list}");
        // Nothing of the body, only the name and the line the row shows.
        for word in SECRET.split(' ').chain(["calmly"]) {
            assert!(!list.to_string().contains(word), "{word} in {list}");
        }
        // The Agent Card's label wins for a skill it lists.
        let labels: BTreeMap<String, Label> = [(
            "tone".to_owned(),
            Label {
                name: "Calm tone".into(),
            },
        )]
        .into();
        let v = o.run_with(&labels, "skill.list", None, None);
        assert_eq!(v["skills"][1]["card"]["sentence"][0]["text"], "Calm tone: ");
        // C45: the name a friend's list shows, the label's, and the row's
        // title with it.
        assert_eq!(v["skills"][1]["card"]["name"], "Calm tone");
        assert_eq!(v["skills"][1]["title"], "Calm tone");

        // The owner changes every word and the gap.
        let v = o.run("card.sentence_set", Some("tone"), Some(&mine()));
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["card"]["sentence"], mine());
        assert_eq!(v["card"]["drafted"], false);
        assert_eq!(o.tone_card().unwrap()["sentence"], mine());
        // Kept across switching off and on again.
        assert_eq!(o.run("skill.switch_off", Some("tone"), None)["ok"], true);
        assert_eq!(o.run("skill.switch_on", Some("tone"), None)["ok"], true);
        let c = o.tone_card().unwrap();
        assert_eq!(
            (c["sentence"].clone(), c["drafted"].clone()),
            (mine(), json!(false))
        );

        // Back to the draft.
        let v = o.run("card.sentence_set", Some("tone"), Some(&Value::Null));
        assert_eq!(v["card"], drafted, "{v}");
        assert_eq!(o.tone_card(), Some(drafted));
    }

    /// C20: a sentence card.md refuses, a skill not switched on and an
    /// agent not offered as cards are refused, and the card keeps its
    /// sentence; a sentence never makes the record that turns cards on.
    #[test]
    fn a_sentence_card_md_refuses_is_refused_and_the_card_kept() {
        let o = Owner::new();
        assert_eq!(o.run("skill.switch_on", Some("tone"), None)["ok"], true);
        assert_eq!(
            o.run("card.sentence_set", Some("tone"), Some(&mine()))["ok"],
            true
        );
        for (skill, sentence, member) in [
            (Some("tone"), Some(json!([{"text": "no gap"}])), "sentence"),
            (
                Some("tone"),
                Some(json!([{"text": "a\nb "}, {"gap": "x"}])),
                "sentence",
            ),
            (
                Some("tone"),
                Some(json!([{"gap": "x", "text": "both"}])),
                "sentence",
            ),
            (Some("tone"), Some(json!({"text": "x"})), "sentence"),
            (Some("tone"), None, "sentence"),
            (Some("pdf"), Some(mine()), "skill"),
            (Some("../x"), Some(mine()), "skill"),
            (None, Some(mine()), "skill"),
        ] {
            let v = o.run("card.sentence_set", skill, sentence.as_ref());
            assert_eq!(v["code"], "bad_request", "{skill:?} {sentence:?}: {v}");
            assert_eq!(v["params"]["member"], member, "{v}");
        }
        assert_eq!(o.tone_card().unwrap()["sentence"], mine());

        // No record (the skill approved all the same): refused, and none
        // is made.
        let rec = o.cdir.join("owner-switches").join("research.json");
        std::fs::remove_file(&rec).unwrap();
        let v = o.run("card.sentence_set", Some("tone"), Some(&mine()));
        assert_eq!(v["params"]["member"], "skill", "{v}");
        assert!(!rec.exists());
        assert_eq!(o.tone_card(), None);
    }
}
