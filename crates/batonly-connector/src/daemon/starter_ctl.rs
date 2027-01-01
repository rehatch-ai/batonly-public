//! B's starter-task control operations (starter-tasks.md § 9): status,
//! events, and the ops `starter.reset`, `starter.reset_day`,
//! `starter.set_budget`, `starter.pause` and `starter.resume`.
//!
//! They reach the connector as queued commands (`batonly starter ...`) or
//! through [`super::DaemonHandle::starter_command`]. The CLI queues nothing
//! while no connector runs, but a command can still wait in the queue (the
//! connector stops, or is busy): the ones that raise what B can be charged
//! or move its records ([`is_aged`]) lapse after [`MAX_AGE_MS`]; only
//! `starter.pause`, which lowers exposure, may wait.
//!
//! **Audit.** A connector-wide change (`set_budget`, `pause`, `resume`,
//! `reset_day`) is B's own, so it goes to the connector audit file
//! (`connector/connector-audit.jsonl`, same format and integrity as a
//! grant's log, B-only: the grants' logs can be exported and handed over and
//! must hold nothing of B's budget or of another person). The entry is
//! written before the change. A `set_budget` upward and a `resume` raise
//! what B can be charged, so they are refused (`starter_audit_failed`,
//! nothing changed) when it cannot be written; `pause`, `set_budget` down
//! and `reset_day` go ahead and say `audited: false`. A `reset` writes an
//! intent entry (no dollar amount) before the count changes, to the grant
//! of the person it names, or to the connector file when that person has no
//! grant; if that cannot be written the reset is refused. After each reset
//! a second entry says whether it happened. The starter key is never read
//! here (only whether it is bound, and whether it failed), and none of it
//! is sent to A (the one thing A sees, the card's `used`, `of` and
//! `spend_usd`, is built elsewhere).
//!
//! **Events.** The events of § 9 (`starter.changed`, `starter.budget`,
//! `starter.key_failed`) go into a bounded in-memory log, numbered by a
//! `seq` that rises by one per event, found by comparing what the store
//! says with what was last seen (on every tick and after every op here), so
//! every change is seen whichever code made it. `starter.events {since}`
//! reads it. Each event is also copied to the connector's event log
//! ([`super::events`], #387 PR F1), which the control socket's
//! `events.subscribe` carries under that log's own `seq`, with an
//! `agent_id` only when it is one of B's agents.

use std::collections::{HashMap, VecDeque};

use batonly_core::grant::AgentGrant;
use batonly_core::types::{DeviceId, Usd};
use serde_json::{Value, json};

use super::config::STARTER_MAX_DAILY_BUDGET_USD;
use super::{Cause, Shared};
use crate::audit::AuditEvent;
use crate::instances::ids::RequesterId;

/// The ops of this module.
pub const OP_STATUS: &str = "starter.status";
/// `starter.events {since}`.
pub const OP_EVENTS: &str = "starter.events";
/// `starter.reset {requester_id | peer, agent_id?}`.
pub const OP_RESET: &str = "starter.reset";
/// `starter.reset_day {}`.
pub const OP_RESET_DAY: &str = "starter.reset_day";
/// `starter.set_budget {daily_budget_usd}`.
pub const OP_SET_BUDGET: &str = "starter.set_budget";
/// `starter.pause {}`.
pub const OP_PAUSE: &str = "starter.pause";
/// `starter.resume {}`.
pub const OP_RESUME: &str = "starter.resume";

/// How long a command that raises what B can be charged may wait in the
/// queue before it lapses, milliseconds.
pub const MAX_AGE_MS: i64 = 60_000;

/// Whether `op` lapses in the queue after [`MAX_AGE_MS`].
#[must_use]
pub fn is_aged(op: &str) -> bool {
    matches!(op, OP_RESUME | OP_SET_BUDGET | OP_RESET | OP_RESET_DAY)
}

/// Stable codes of the ops (errors.md § Starter tooling codes).
pub mod code {
    /// The requester (or peer) is not known to this connector.
    pub const UNKNOWN_REQUESTER: &str = "starter_unknown_requester";
    /// The agent is not one of this connector's agents.
    pub const UNKNOWN_AGENT: &str = "starter_unknown_agent";
    /// A budget that is missing, not a dollar amount, or over the limit.
    pub const BAD_BUDGET: &str = "starter_bad_budget";
    /// The store could not be read or written.
    pub const STORE_ERROR: &str = "starter_store_error";
    /// An audit entry could not be written, so nothing was changed: a
    /// reset's, or the connector audit file's for a raise of the budget or a
    /// resume.
    pub const AUDIT_FAILED: &str = "starter_audit_failed";

    /// Every code above.
    pub const ALL: &[&str] = &[
        UNKNOWN_REQUESTER,
        UNKNOWN_AGENT,
        BAD_BUDGET,
        STORE_ERROR,
        AUDIT_FAILED,
    ];
}

/// The meta keys the pause and the budget B set while running survive a
/// restart under.
const META_PAUSED: &str = "starter/paused";
const META_BUDGET: &str = "starter/budget";
/// The `[starter] daily_budget_usd` the override was set against: when B
/// edits connector.toml, the file wins again.
const META_BUDGET_BASE: &str = "starter/budget_base";

/// How many events the log keeps.
const EVENT_LOG_LEN: usize = 256;

/// The event log and what it last saw.
#[derive(Default)]
pub(super) struct StarterEvents {
    next_seq: u64,
    log: VecDeque<Value>,
    /// `(requester, agent)` to `(counted, reserved)` as last seen.
    seen: HashMap<(String, String), (u64, u64)>,
    /// The first pass only records what is there.
    primed: bool,
    key_failed: bool,
    /// The budget level last announced, with its day.
    level: Option<(String, &'static str)>,
    /// The connector's event log (#387 PR F1): each event is copied there,
    /// numbered by that log's own `seq`.
    stream: Option<std::sync::Arc<super::events::EventLog>>,
}

impl StarterEvents {
    /// A log whose events also go to the connector's event log.
    pub(super) fn with_stream(stream: std::sync::Arc<super::events::EventLog>) -> Self {
        Self {
            stream: Some(stream),
            ..Self::default()
        }
    }

    fn emit(&mut self, kind: &str, now: batonly_core::types::Timestamp, mut v: Value) {
        if let Some(s) = &self.stream {
            s.starter(kind, &v);
        }
        self.next_seq += 1;
        v["seq"] = json!(self.next_seq);
        v["type"] = json!(kind);
        v["at"] = json!(now);
        self.log.push_back(v);
        while self.log.len() > EVENT_LOG_LEN {
            self.log.pop_front();
        }
    }
}

fn fail(code: &'static str, message: impl Into<String>) -> Value {
    super::command_refusal(code, message, json!({}))
}

/// Say in a reply that a setting was not saved.
fn saved_note(v: &mut Value, saved: Result<(), String>) {
    v["persisted"] = json!(saved.is_ok());
    if let Err(e) = saved {
        v["warning"] = json!(format!(
            "this holds until the connector stops, but it could not be saved for the next start: {e}"
        ));
    }
}

fn rank(level: &str) -> u8 {
    u8::from(level == "low") + 2 * u8::from(level == "reached")
}

impl Shared {
    /// The current device of `requester`, if it still has one.
    fn requester_device(&self, requester: &RequesterId) -> Option<DeviceId> {
        self.orch
            .store()
            .requester_devices(requester)
            .ok()?
            .into_iter()
            .find(|(_, _, until)| until.is_none())
            .map(|(d, _, _)| d)
    }

    /// Every peer this device has issued a grant to, any status.
    fn grant_peers(&self) -> Vec<DeviceId> {
        self.sealer
            .wire
            .meta_prefixed("grant/")
            .map(|rows| {
                rows.into_iter()
                    .filter_map(|(k, _)| k.strip_prefix("grant/")?.parse().ok())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Write `event` into the audit log of the grant of `dev`, the one
    /// person it is about. `Ok(false)`: there is no grant to write it in
    /// (the person's device ended, or it never had one), said by the
    /// caller; never into another grant's log.
    ///
    /// # Errors
    ///
    /// The log could not be written.
    fn audit_for_person(&self, dev: Option<&DeviceId>, event: &AuditEvent) -> Result<bool, String> {
        let Some(dev) = dev else {
            return Ok(false);
        };
        // A grant that cannot be read is a failure, not "no grant".
        let g = match self.grant_for(dev) {
            Ok(Some(g)) => g,
            Ok(None) => return Ok(false),
            Err(e) => return Err(format!("the grant could not be read: {e}")),
        };
        self.orch
            .audit_starter(&g.grant_id, event.clone())
            .map(|()| true)
            .map_err(|e| e.to_string())
    }

    /// The tasks B still pays for on the pair, from the requester's grant.
    fn starter_policy_of(
        &self,
        requester: &RequesterId,
        agent: &str,
    ) -> Option<batonly_core::grant::AgentStarter> {
        let dev = self.requester_device(requester)?;
        let g = self.grant_for(&dev).ok().flatten()?;
        g.agent(agent).and_then(AgentGrant::starter_policy).cloned()
    }

    /// Find what changed since the last look and log it as events:
    /// `starter.changed` per pair whose counted or reserved changed,
    /// `starter.budget` when today's spend and reservations cross 80% and
    /// 100% of the budget, `starter.key_failed` when the key is marked
    /// failed. The first look only records.
    pub(super) fn sync_starter_events(&self) {
        let now = self.now();
        let pairs = self.orch.starter_pairs_view().ok();
        let view = self.orch.starter_budget_view().ok();
        // The policy lookups read the grant store, so they are made before
        // the log's lock is taken; a change is then recorded and emitted
        // under that one lock (a reader never finds the change seen but its
        // event not yet there).
        let remaining: std::collections::HashMap<(String, String), u64> = pairs
            .iter()
            .flatten()
            .map(|p| {
                let left = p
                    .requester_id
                    .parse::<RequesterId>()
                    .ok()
                    .and_then(|rid| self.starter_policy_of(&rid, &p.agent_id))
                    .map_or(0, |pol| pol.tasks.saturating_sub(p.counted + p.reserved));
                ((p.requester_id.clone(), p.agent_id.clone()), left)
            })
            .collect();
        let mut changed: Vec<Value> = Vec::new();
        let mut ev = self
            .starter_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let failed = self.orch.starter_key_failed();
        if failed && !ev.key_failed {
            let status = self.orch.starter_key_status();
            ev.emit(
                "starter.key_failed",
                now,
                json!({"data": {"status": status}}),
            );
        }
        ev.key_failed = failed;
        if let Some(pairs) = &pairs {
            for p in pairs {
                let k = (p.requester_id.clone(), p.agent_id.clone());
                let cur = (p.counted, p.reserved);
                let before = ev.seen.insert(k, cur);
                if ev.primed && before != Some(cur) {
                    let left = remaining
                        .get(&(p.requester_id.clone(), p.agent_id.clone()))
                        .copied()
                        .unwrap_or(0);
                    changed.push(
                        json!({"requester_id": p.requester_id, "agent_id": p.agent_id,
                        "data": {"counted": cur.0, "reserved": cur.1, "remaining": left}}),
                    );
                }
            }
            // A pair that lost its ledger (unpair) is forgotten.
            ev.seen.retain(|(r, a), _| {
                pairs
                    .iter()
                    .any(|p| &p.requester_id == r && &p.agent_id == a)
            });
        }
        if let Some(v) = &view {
            let budget = self.orch.starter_budget_usd();
            let level = v.level(&budget);
            let same_day = ev.level.as_ref().is_some_and(|(d, _)| d == &v.day);
            if !same_day {
                ev.level = None;
            }
            if let Some(l) = level
                && ev.primed
                && ev
                    .level
                    .as_ref()
                    .is_none_or(|(_, before)| rank(l) > rank(before))
            {
                let spent = crate::starter::format_pico(u128::from(v.spent_pico));
                let used = crate::starter::format_pico(
                    u128::from(v.spent_pico) + u128::from(v.reserved_pico),
                );
                // The level is of spend plus reservations (`used_usd`).
                ev.emit(
                    "starter.budget",
                    now,
                    json!({"data": {"level": l, "spent_today_usd": spent, "used_usd": used}}),
                );
            }
            // Lowered or cleared: a later crossing is announced again.
            ev.level = level.map(|l| (v.day.clone(), l));
        }
        if pairs.is_some() {
            ev.primed = true;
        }
        for r in changed {
            ev.emit("starter.changed", now, r);
        }
    }

    /// The warnings of the status: shown until cleared.
    pub(super) fn starter_warnings(
        &self,
        view: &crate::orchestrator::StarterBudgetView,
    ) -> Vec<Value> {
        let mut out = Vec::new();
        if view.key == "failed" {
            out.push(json!({"code": "starter_key_failed", "params": {"status": view.key_status}}));
        }
        if view.level(&self.orch.starter_budget_usd()) == Some("reached") {
            let used = u128::from(view.spent_pico) + u128::from(view.reserved_pico);
            out.push(json!({"code": "starter_budget_reached",
                "params": {"day": view.day, "spent_usd": crate::starter::format_pico(used)}}));
        }
        out
    }

    /// The status rows of requesters that have a ledger and no grant
    /// (revoked): their count stays B's to see.
    fn ledger_only_requesters(
        &self,
        pairs: &[crate::orchestrator::StarterPairView],
        seen: &[String],
    ) -> Vec<Value> {
        let mut left: Vec<&str> = pairs
            .iter()
            .map(|p| p.requester_id.as_str())
            .filter(|r| !seen.iter().any(|s| s == r))
            .collect();
        left.dedup();
        left.into_iter()
            .filter_map(|r| {
                let rid = r.parse::<RequesterId>().ok()?;
                let agents: Vec<Value> = pairs
                    .iter()
                    .filter(|p| p.requester_id == r)
                    .map(|p| {
                        json!({"agent_id": p.agent_id, "starter": {
                            "tasks": null, "spend_usd": null,
                            "counted": p.counted, "reserved": p.reserved, "remaining": 0,
                            "spent_usd": crate::starter::format_pico(u128::from(p.spent_pico))}})
                    })
                    .collect();
                Some(json!({
                    "requester_id": r,
                    "peer": self.requester_device(&rid),
                    "grant_id": null,
                    "grant_status": null,
                    "agents": agents,
                }))
            })
            .collect()
    }

    /// `starter.status`: the budget, every requester's starter entries, the
    /// warnings. `peer` limits the requesters to one device.
    fn starter_status(&self, only: Option<&DeviceId>) -> Value {
        let view = match self.orch.starter_budget_view() {
            Ok(v) => v,
            Err(e) => return fail(code::STORE_ERROR, e.to_string()),
        };
        let pairs = match self.orch.starter_pairs_view() {
            Ok(p) => p,
            Err(e) => return fail(code::STORE_ERROR, e.to_string()),
        };
        let usd = |p: u64| crate::starter::format_pico(u128::from(p));
        let ledger_of = |r: &str, a: &str| {
            pairs
                .iter()
                .find(|p| p.requester_id == r && p.agent_id == a)
        };
        let mut seen: Vec<String> = Vec::new();
        let mut rows: Vec<Value> = Vec::new();
        for peer in self.grant_peers() {
            if only.is_some_and(|o| o != &peer) {
                continue;
            }
            let Ok(Some(g)) = self.grant_for(&peer) else {
                continue;
            };
            let requester = self.orch.store().requester_for_device(&peer).ok().flatten();
            if let Some(r) = &requester {
                seen.push(r.to_string());
            }
            let agents: Vec<Value> = g
                .agents
                .iter()
                .map(|a| {
                    let entry = a.starter_policy().map(|p| {
                        let l = requester
                            .as_ref()
                            .and_then(|r| ledger_of(r.as_str(), a.agent_id.as_str()));
                        let (counted, reserved, spent) =
                            l.map_or((0, 0, 0), |l| (l.counted, l.reserved, l.spent_pico));
                        json!({
                            "tasks": p.tasks,
                            "spend_usd": p.spend_usd,
                            "counted": counted,
                            "reserved": reserved,
                            "remaining": p.tasks.saturating_sub(counted + reserved),
                            "spent_usd": usd(spent),
                        })
                    });
                    json!({"agent_id": a.agent_id.as_str(), "starter": entry})
                })
                .collect();
            rows.push(json!({
                "requester_id": requester.map(|r| r.to_string()),
                "peer": peer,
                "grant_id": g.grant_id,
                "grant_status": g.status,
                "agents": agents,
            }));
        }
        if only.is_none() {
            rows.extend(self.ledger_only_requesters(&pairs, &seen));
        }
        let warnings = self.starter_warnings(&view);
        let seq = self
            .starter_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .next_seq;
        json!({
            "ok": true,
            "starter_budget": {
                "daily_budget_usd": view.daily_budget_usd,
                "spent_today_usd": usd(view.spent_pico),
                "reserved_usd": usd(view.reserved_pico),
                "day": view.day,
                "resets_at": view.resets_at,
                "paused": view.paused,
                "key": view.key,
            },
            "requesters": rows,
            "warnings": warnings,
            "seq": seq,
        })
    }

    /// The requester and device a `starter.reset` names: `requester_id`, or
    /// the `peer`'s device.
    fn resolve_requester(&self, body: &Value) -> Result<(RequesterId, Option<DeviceId>), Value> {
        let store = self.orch.store();
        let unknown = || {
            fail(
                code::UNKNOWN_REQUESTER,
                "no such person: name a paired device (batonly pair list) or a requester ID",
            )
        };
        if let Some(r) = body.get("requester_id").and_then(Value::as_str) {
            let rid: RequesterId = r.parse().map_err(|_| unknown())?;
            if store.requester_devices(&rid).map_or(true, |d| d.is_empty()) {
                return Err(unknown());
            }
            let dev = self.requester_device(&rid);
            return Ok((rid, dev));
        }
        let peer: DeviceId = body
            .get("peer")
            .and_then(Value::as_str)
            .and_then(|p| p.parse().ok())
            .ok_or_else(unknown)?;
        match store.requester_for_device(&peer) {
            Ok(Some(r)) => Ok((r, Some(peer))),
            Ok(None) => Err(fail(
                code::UNKNOWN_REQUESTER,
                "that device has no free-task record here: no task of theirs was ever admitted, so there is nothing to reset",
            )),
            Err(e) => Err(fail(code::STORE_ERROR, e.to_string())),
        }
    }

    /// `starter.reset`: the count of one pair (or of every pair of the
    /// requester) back to 0, open reservations kept, today's budget record
    /// untouched. Each reset is first written (an intent entry) to the
    /// person's own grant log, or, for a person with no grant, to the
    /// connector audit file, and refused if that cannot be done; after it a
    /// result entry says whether it happened. A pair with no ledger row has
    /// nothing to reset and gets no entry. The requester's cards are
    /// re-issued.
    #[allow(clippy::too_many_lines)] // intents, resets and results, in one order
    fn starter_reset(&self, body: &Value) -> Value {
        let (rid, dev) = match self.resolve_requester(body) {
            Ok(r) => r,
            Err(v) => return v,
        };
        let pairs = match self.orch.starter_pairs_view() {
            Ok(p) => p,
            Err(e) => return fail(code::STORE_ERROR, e.to_string()),
        };
        let has_ledger = |a: &str| {
            pairs
                .iter()
                .any(|p| p.requester_id == rid.as_str() && p.agent_id == a)
        };
        let agents: Vec<String> = match body.get("agent_id").and_then(Value::as_str) {
            Some(a) => {
                // An agent no longer in connector.toml may still have a count.
                if !self.agents.iter().any(|x| x.id == a) && !has_ledger(a) {
                    return fail(
                        code::UNKNOWN_AGENT,
                        format!("this connector has no agent {a}"),
                    );
                }
                vec![a.to_owned()]
            }
            None => pairs
                .iter()
                .filter(|p| p.requester_id == rid.as_str())
                .map(|p| p.agent_id.clone())
                .collect(),
        };
        let agents: Vec<String> = agents.into_iter().filter(|a| has_ledger(a)).collect();
        // The intent entries first, from what the store says now: a reset
        // that cannot be recorded does not happen. A person with a grant
        // has it in that grant's log; one without has it in the connector
        // audit file (B's own), and that too must be written first.
        let mut intents: Vec<(String, bool)> = Vec::new();
        // Notes of a restart of the connector audit file these writes caused.
        let mut notes: Vec<String> = Vec::new();
        for a in &agents {
            // A pair listed only through a reserved unit has no ledger row:
            // nothing to reset, so nothing to record.
            match self.orch.store().starter_ledger_exists(&rid, a) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => {
                    self.close_intents(&rid, dev.as_ref(), &intents);
                    return fail(code::STORE_ERROR, e.to_string());
                }
            }
            let Ok(l) = self.orch.store().starter_ledger(&rid, a) else {
                self.close_intents(&rid, dev.as_ref(), &intents);
                return fail(code::STORE_ERROR, "the ledger could not be read");
            };
            let event = AuditEvent::StarterReset {
                requester_id: rid.to_string(),
                agent_id: a.clone(),
                counted_before: l.counted,
                reset_gen: l.reset_gen + 1,
            };
            let written = match self.audit_for_person(dev.as_ref(), &event) {
                Ok(true) => Ok(false),
                Ok(false) => self
                    .orch
                    .audit_connector(event)
                    .map(|n| {
                        notes.extend(n);
                        true
                    })
                    .map_err(|e| format!("the connector audit file: {e}")),
                Err(e) => Err(format!("the grant's audit log: {e}")),
            };
            match written {
                Ok(in_connector) => intents.push((a.clone(), in_connector)),
                Err(e) => {
                    self.close_intents(&rid, dev.as_ref(), &intents);
                    return fail(
                        code::AUDIT_FAILED,
                        format!("the reset could not be recorded ({e}), so nothing was reset"),
                    );
                }
            }
        }
        // Then each reset, and after it an entry saying how it came out, so
        // no record claims a reset that did not happen.
        let mut done = Vec::new();
        let mut unrecorded = false;
        for (i, (a, in_connector)) in intents.iter().enumerate() {
            match self.orch.starter_reset_pair(&rid, a) {
                Ok(Some((before, _))) => {
                    batonly_core::elog!(
                        "batonly-connector: starter count of {rid} for {a} reset (was {before})"
                    );
                    unrecorded |= !self.reset_result(
                        &rid,
                        dev.as_ref(),
                        a,
                        *in_connector,
                        Some(before),
                        &mut notes,
                    );
                    done.push(json!({"agent_id": a, "counted_before": before}));
                }
                Ok(None) => {
                    self.reset_result(&rid, dev.as_ref(), a, *in_connector, None, &mut notes);
                }
                Err(e) => {
                    self.close_intents(&rid, dev.as_ref(), &intents[i..]);
                    let mut v = fail(
                        code::STORE_ERROR,
                        if done.is_empty() {
                            format!("{e}; nothing was reset")
                        } else {
                            format!("{e}; the agents listed in `reset` were reset before it")
                        },
                    );
                    v["reset"] = json!(done);
                    if !notes.is_empty() {
                        v["warning"] = json!(notes.join("; "));
                    }
                    return v;
                }
            }
        }
        let audited = !intents.is_empty() && intents.iter().all(|(_, c)| !c);
        let in_connector = intents.iter().any(|(_, c)| *c);
        if !done.is_empty() && in_connector {
            batonly_core::elog!(
                "batonly-connector: the reset of {rid} is in the connector audit file only: that person has no grant to write it in"
            );
        }
        // The card says the new count: sent now, after the commit.
        if !done.is_empty()
            && let Some(d) = &dev
            && let Err(e) = self.send_cards(d, Cause::Own, &[])
        {
            batonly_core::elog!("batonly-connector: cards for {d}: {e}");
        }
        self.sync_starter_events();
        let mut v = json!({"ok": true, "requester_id": rid.to_string(), "reset": done,
            "audited": audited || done.is_empty(),
            "connector_audited": in_connector});
        let mut warnings = notes;
        if unrecorded {
            warnings.push(
                "the reset is done and was recorded before it ran, but the entry saying it was done could not be written".to_owned(),
            );
        }
        if !warnings.is_empty() {
            v["warning"] = json!(warnings.join("; "));
        }
        v
    }

    /// After a reset: write the entry saying how it came out (`counted`:
    /// the count its transaction replaced; `None`: it did not happen) to
    /// where its intent went. `false`: it could not be written (said on
    /// B's log; the intent entry is there).
    fn reset_result(
        &self,
        rid: &RequesterId,
        dev: Option<&DeviceId>,
        agent: &str,
        in_connector: bool,
        counted: Option<u64>,
        notes: &mut Vec<String>,
    ) -> bool {
        let event = AuditEvent::StarterResetResult {
            requester_id: rid.to_string(),
            agent_id: agent.to_owned(),
            done: counted.is_some(),
            counted_before: counted,
        };
        // The grant may have gone since the intent was written: the result
        // then goes to the connector file, never nowhere.
        let r = if in_connector {
            self.orch
                .audit_connector(event)
                .map(|n| notes.extend(n))
                .map_err(|e| e.to_string())
        } else {
            match self.audit_for_person(dev, &event) {
                Ok(true) => Ok(()),
                Ok(false) => self
                    .orch
                    .audit_connector(event)
                    .map(|n| notes.extend(n))
                    .map_err(|e| e.to_string()),
                Err(e) => Err(e),
            }
        };
        if let Err(e) = &r {
            batonly_core::elog!(
                "batonly-connector: the result of the reset of {rid} for {agent} could not be recorded: {e}"
            );
        }
        r.is_ok()
    }

    /// Intent entries whose reset did not run: say so, best effort.
    fn close_intents(&self, rid: &RequesterId, dev: Option<&DeviceId>, left: &[(String, bool)]) {
        for (a, in_connector) in left {
            self.reset_result(rid, dev, a, *in_connector, None, &mut Vec::new());
        }
    }

    /// Keep B's pause and budget across a restart, the three rows in one
    /// transaction. `Err`: they were not saved (the setting holds until the
    /// connector stops).
    fn persist_starter_settings(&self) -> Result<(), String> {
        let flag = self.orch.starter_pause_flag();
        self.sealer
            .wire
            .set_meta_many(&[
                (
                    META_PAUSED.to_owned(),
                    if flag { "1" } else { "0" }.to_owned(),
                ),
                (
                    META_BUDGET.to_owned(),
                    self.orch.starter_budget_usd().to_string(),
                ),
                (
                    META_BUDGET_BASE.to_owned(),
                    self.orch.starter_config_budget_usd().to_string(),
                ),
            ])
            .map_err(|e| {
                batonly_core::elog!("batonly-connector: could not keep the starter settings: {e}");
                e.to_string()
            })
    }

    /// At start: B's settings from the last run. The pause is always kept.
    /// A budget set while running is kept only while it is **lower** than
    /// `[starter] daily_budget_usd` and the file is what it was then; any
    /// other stored budget (the file was edited, or the override is not
    /// lower) is deleted here, so it can never come back.
    pub(super) fn restore_starter_settings(&self) {
        let w = &self.sealer.wire;
        // A pause that cannot be read is a pause: fail closed.
        let paused = match w.meta(META_PAUSED) {
            Ok(v) => v.as_deref() == Some("1"),
            Err(e) => {
                batonly_core::elog!(
                    "batonly-connector: could not read the starter pause ({e}); starter tasks stay paused until `batonly starter resume`"
                );
                true
            }
        };
        let file = self.orch.starter_config_budget_usd();
        let stored = w
            .meta(META_BUDGET)
            .ok()
            .flatten()
            .and_then(|b| b.parse::<Usd>().ok());
        let base = w
            .meta(META_BUDGET_BASE)
            .ok()
            .flatten()
            .and_then(|b| b.parse::<Usd>().ok());
        let keep = stored
            .clone()
            .filter(|b| base.as_ref() == Some(&file) && *b < file);
        if keep.is_none()
            && (stored.is_some() || base.is_some())
            && (w.delete_meta(META_BUDGET).is_err() || w.delete_meta(META_BUDGET_BASE).is_err())
        {
            batonly_core::elog!("batonly-connector: could not clear an old starter budget");
        }
        self.orch.starter_restore(keep, paused);
    }

    /// The starter checks of a grant about to be issued, shared by the issue
    /// and `grant.preview`: refuses a single free-task cap above today's
    /// daily budget (`starter_out_of_range`: it would never run), and says
    /// when one person's total could exceed it and whether an agent newly
    /// has free tasks. Reads only.
    ///
    /// # Errors
    ///
    /// The cap above the budget.
    pub(super) fn starter_check(
        &self,
        _previous: Option<&batonly_core::grant::Grant>,
        grant: &batonly_core::grant::Grant,
    ) -> Result<StarterCheck, super::DaemonError> {
        // The lower of the running budget (which may be a temporary raise)
        // and the file's, which is what holds after the next start.
        let running = self.orch.starter_budget_usd();
        let file = self.orch.starter_config_budget_usd();
        let budget = if file.picodollars() > 0 && file < running {
            file
        } else {
            running
        };
        let mut total: u128 = 0;
        for a in &grant.agents {
            let Some(st) = a.starter_policy() else {
                continue;
            };
            total = total
                .saturating_add(u128::from(st.tasks).saturating_mul(st.spend_usd.picodollars()));
            if budget.picodollars() > 0 && st.spend_usd > budget {
                return Err(super::DaemonError::Starter {
                    code: super::config::starter_code::OUT_OF_RANGE,
                    message: format!(
                        "a free task capped at ${} would never run: your daily budget for free tasks is ${budget}; lower --starter-spend or raise the budget (`batonly starter budget`)",
                        st.spend_usd
                    ),
                });
            }
        }
        let over_budget = (budget.picodollars() > 0 && total > budget.picodollars())
            .then(|| (crate::starter::format_pico(total), budget));
        Ok(StarterCheck { over_budget })
    }

    /// The notes for a grant about to be issued ([`Self::starter_check`]):
    /// the over-budget warning. A subscription login is not a warning here
    /// (item 2456: Sam removed the subscription warning).
    ///
    /// # Errors
    ///
    /// The cap above the budget.
    pub(super) async fn starter_grant_notes(
        &self,
        previous: Option<&batonly_core::grant::Grant>,
        grant: &batonly_core::grant::Grant,
    ) -> Result<Vec<String>, super::DaemonError> {
        let check = self.starter_check(previous, grant)?;
        let mut notes = Vec::new();
        if let Some((total, budget)) = &check.over_budget {
            notes.push(format!(
                "warning: one person's free tasks could cost up to ${total}, more than your daily budget of ${budget}; the daily budget is the limit"
            ));
        }
        Ok(notes)
    }

    /// Write a connector-wide change into the connector audit file, before
    /// it is made. `must`: the change raises (or moves) what B can be
    /// charged, so an entry that cannot be written refuses it
    /// (`starter_audit_failed`, nothing changed). Otherwise a failure is
    /// said on B's log and in the reply, and the change goes ahead (it only
    /// lowers exposure). `Ok((written, note))`: whether the entry was
    /// written, and the note of a restart of the file the write caused.
    fn audit_connector_change(
        &self,
        event: AuditEvent,
        must: bool,
    ) -> Result<(bool, Option<String>), Value> {
        match self.orch.audit_connector(event) {
            Ok(note) => Ok((true, note)),
            Err(e) if must => Err(fail(
                code::AUDIT_FAILED,
                format!(
                    "the change could not be recorded in the connector audit file, so nothing was changed: {e}"
                ),
            )),
            Err(e) => {
                batonly_core::elog!(
                    "batonly-connector: the change is not in the connector audit file: {e}"
                );
                Ok((false, None))
            }
        }
    }

    /// Say in a reply whether its change is in the connector audit file,
    /// and any restart of that file the write caused.
    fn audit_note(v: &mut Value, audit: &(bool, Option<String>)) {
        let (audited, restart) = audit;
        v["audited"] = json!(audited);
        let mut add = |w: &str| match v.get("warning").and_then(Value::as_str) {
            Some(old) => v["warning"] = json!(format!("{old}; {w}")),
            None => v["warning"] = json!(w),
        };
        if !audited {
            add(
                "this change is not in the connector audit file (it could not be written); it only lowers what you can be charged, so it went ahead",
            );
        }
        if let Some(r) = restart {
            add(r);
        }
    }

    /// Grants whose free-task cap (`spend_usd`, any agent) is above
    /// `budget`, as warnings: such a task could never be admitted. Active
    /// grants only; none when the budget is 0 (everything is paused).
    fn caps_above(&self, budget: &Usd) -> Vec<String> {
        if budget.picodollars() == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for peer in self.grant_peers() {
            let Ok(Some(g)) = self.grant_for(&peer) else {
                continue;
            };
            if g.status != batonly_core::grant::GrantStatus::Active {
                continue;
            }
            for a in &g.agents {
                if let Some(p) = a.starter_policy()
                    && p.spend_usd > *budget
                {
                    out.push(format!(
                        "warning: the free-task cap of agent {} in grant {} is ${}, above the daily budget of ${budget}; those tasks will not run (lower the cap with a new grant, or raise the budget)",
                        a.agent_id.as_str(),
                        g.grant_id,
                        p.spend_usd
                    ));
                }
            }
        }
        out
    }

    /// `starter.set_budget`: the budget for the next admission; "0" pauses.
    fn starter_set_budget(&self, body: &Value) -> Value {
        let Some(b) = body
            .get("daily_budget_usd")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<Usd>().ok())
            .filter(|b| {
                STARTER_MAX_DAILY_BUDGET_USD
                    .parse::<Usd>()
                    .is_ok_and(|max| *b <= max)
            })
        else {
            return fail(
                code::BAD_BUDGET,
                format!(
                    "the daily budget is a dollar amount from 0 to {STARTER_MAX_DAILY_BUDGET_USD}, like 2.00; 0 pauses starter tasks"
                ),
            );
        };
        // The entry first; a raise that cannot be recorded does not happen.
        let old = self.orch.starter_budget_usd();
        let audited = match self.audit_connector_change(
            AuditEvent::StarterControl {
                op: "set_budget".to_owned(),
                old_budget_usd: Some(old.to_string()),
                new_budget_usd: Some(b.to_string()),
                key_failed_cleared: false,
            },
            b > old,
        ) {
            Ok(w) => w,
            Err(v) => return v,
        };
        let paused = self.orch.starter_set_budget(b.clone());
        let saved = self.persist_starter_settings();
        batonly_core::elog!(
            "batonly-connector: the daily starter budget is now ${b}{}",
            if paused { " (paused)" } else { "" }
        );
        self.sync_starter_events();
        let mut v = json!({"ok": true, "daily_budget_usd": b, "paused": paused});
        saved_note(&mut v, saved);
        Self::audit_note(&mut v, &audited);
        // A budget at or above the file's value is not kept across a
        // restart (a lower one is).
        let file = self.orch.starter_config_budget_usd();
        if b >= file {
            v["note"] = json!(
                "this budget is not lower than [starter] daily_budget_usd in connector.toml, so it holds only until the connector stops; edit connector.toml to keep it"
            );
        }
        // Caps no task could run under: against the lower of this budget and
        // the file's, which is what holds after the next start.
        let effective = if file.picodollars() > 0 && file < b {
            file
        } else {
            b.clone()
        };
        let caps = self.caps_above(&effective);
        if !caps.is_empty() {
            v["warnings"] = json!(caps);
        }
        v
    }

    /// `starter.pause` and `starter.resume`: the one flag; resume also
    /// clears the failed-key mark.
    fn starter_pause_resume(&self, resume: bool) -> Value {
        let key_failed = resume && self.orch.starter_key_failed();
        // The entry first; a resume that cannot be recorded does not happen.
        let audited = match self.audit_connector_change(
            AuditEvent::StarterControl {
                op: if resume { "resume" } else { "pause" }.to_owned(),
                old_budget_usd: None,
                new_budget_usd: None,
                key_failed_cleared: key_failed,
            },
            resume,
        ) {
            Ok(w) => w,
            Err(v) => return v,
        };
        self.orch.starter_set_paused(!resume);
        if resume {
            self.orch.starter_key_resume();
        }
        let saved = self.persist_starter_settings();
        let paused = self.orch.starter_paused();
        batonly_core::elog!(
            "batonly-connector: starter tasks {}{}",
            if resume { "resumed" } else { "paused" },
            if key_failed {
                "; the failed key mark is cleared"
            } else {
                ""
            }
        );
        self.sync_starter_events();
        let mut v = json!({"ok": true, "paused": paused, "key_failed_cleared": key_failed,
            "budget_is_zero": self.orch.starter_budget_usd().picodollars() == 0});
        saved_note(&mut v, saved);
        Self::audit_note(&mut v, &audited);
        v
    }

    /// A starter op, or `None` for another.
    pub(super) fn starter_command(&self, op: &str, body: &Value) -> Option<Value> {
        if !op.starts_with("starter.") {
            return None;
        }
        let v = match op {
            OP_STATUS => {
                self.sync_starter_events();
                let only = body
                    .get("peer")
                    .and_then(Value::as_str)
                    .and_then(|p| p.parse::<DeviceId>().ok());
                self.starter_status(only.as_ref())
            }
            OP_EVENTS => {
                self.sync_starter_events();
                let since = body.get("since").and_then(Value::as_u64).unwrap_or(0);
                let ev = self
                    .starter_events
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let rows: Vec<&Value> = ev
                    .log
                    .iter()
                    .filter(|e| e["seq"].as_u64().unwrap_or(0) > since)
                    .collect();
                json!({"ok": true, "seq": ev.next_seq, "events": rows})
            }
            OP_RESET => self.starter_reset(body),
            OP_RESET_DAY => {
                // It lifts the block on admissions while the clock is behind
                // the latest day seen: the same class as `resume`. The entry
                // first; if it cannot be written the day does not move.
                let audited = match self.audit_connector_change(
                    AuditEvent::StarterControl {
                        op: "reset_day".to_owned(),
                        old_budget_usd: None,
                        new_budget_usd: None,
                        key_failed_cleared: false,
                    },
                    true,
                ) {
                    Ok(a) => a,
                    Err(v) => return Some(v),
                };
                match self.orch.starter_reset_to_today() {
                    Ok((day, folded)) => {
                        batonly_core::elog!(
                            "batonly-connector: the starter budget record moved to {day} ({folded} later day(s) folded in)"
                        );
                        self.sync_starter_events();
                        let mut v = json!({"ok": true, "day": day, "folded": folded});
                        Self::audit_note(&mut v, &audited);
                        v
                    }
                    Err(e) => fail(code::STORE_ERROR, e.to_string()),
                }
            }
            OP_SET_BUDGET => self.starter_set_budget(body),
            OP_PAUSE | OP_RESUME => self.starter_pause_resume(op == OP_RESUME),
            _ => super::command_refusal(
                super::cmd_code::UNKNOWN_COMMAND,
                format!("unknown command {op}"),
                json!({}),
            ),
        };
        Some(v)
    }
}

/// What [`Shared::starter_check`] found for a grant that may be issued.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct StarterCheck {
    /// One person's free tasks could cost more than the daily budget: the
    /// total (USD) and the budget.
    pub(super) over_budget: Option<(String, batonly_core::types::Usd)>,
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::StarterEvents;
    use crate::daemon::events::EventLog;

    /// Each starter event keeps its own `starter.events` numbering and is
    /// copied to the connector's event log (#387 F1), under that log's
    /// `seq`, with an `agent_id` only when it is one of B's.
    #[test]
    fn starter_events_are_copied_to_the_connector_log() {
        let log = Arc::new(EventLog::new(
            Arc::new(crate::clock::SystemClock),
            ["research".to_owned()],
        ));
        log.test_emit(2);
        let mut ev = StarterEvents::with_stream(Arc::clone(&log));
        let now = batonly_core::types::Timestamp::from_unix_seconds(1_800_000_000);
        ev.emit(
            "starter.changed",
            now,
            json!({"requester_id": "req-1", "agent_id": "research",
                "data": {"counted": 1, "reserved": 0, "remaining": 2}}),
        );
        ev.emit(
            "starter.changed",
            now,
            json!({"requester_id": "req-1", "agent_id": "an agent A named",
                "data": {"counted": 2, "reserved": 0, "remaining": 1}}),
        );
        assert_eq!(ev.log[0]["seq"], 1);
        assert_eq!(ev.log[1]["seq"], 2);
        let kept = log.kept();
        assert_eq!(kept.len(), 4);
        assert_eq!(kept[2]["seq"], 3);
        assert_eq!(kept[2]["type"], "starter.changed");
        assert_eq!(kept[2]["requester_id"], "req-1");
        assert_eq!(kept[2]["agent_id"], "research");
        assert_eq!(kept[2]["data"], ev.log[0]["data"]);
        assert_eq!(kept[3]["seq"], 4);
        assert!(kept[3].get("agent_id").is_none(), "{}", kept[3]);
    }
}
