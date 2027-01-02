//! Sealing a payload again after its recipient refused it for a stale key
//! (#446; envelope.md § Receiving, pairing.md § Key rotation,
//! connector.md § The wire outbox).
//!
//! A paired device that no longer holds the key an envelope was sealed to
//! answers `envelope.error` with `envelope.stale_key` (its `ref` the
//! envelope's ID) and its current key in `identity.update`. The connector
//! then seals the payload again, in a **new** envelope (a new ID and the
//! next `seq`: the relay de-dups by ID, so the old one can't be reused),
//! to the device's newly pinned key:
//!
//! - **When.** Only once the device's pin names another key than the one
//!   the refused envelope was sealed to; until then the row waits (marked
//!   in the wire store). The `identity.update` normally follows the error,
//!   and pinning it settles what waits; so do the start and the hourly
//!   housekeeping, for a stop in between.
//! - **What.** Answers, events, usage records and key requests and
//!   releases go again as they were (type, body, `reply_to`), with the same
//!   end as the first envelope (`ts + ttl`); not with under 60 s left. An
//!   `a2a.event` goes again only if no later event of its task was first
//!   sealed to the device after it (by the first `seq` of each payload; a
//!   row that seals a refused one again never counts): that one carries
//!   newer state, delivered or itself sealed again, and an older event with
//!   a higher `seq` would move the task back. So of a task's refused events
//!   only the newest goes again (A reads its open tasks again with
//!   `GetTask` after a `seq` gap). A grant, a revocation, cards and a
//!   key statement are not sent as they were: they are noted as lost
//!   state, and the current state goes again ([`Shared::resend_state`]).
//!   Anything else (`envelope.error`, `peer.*`, `pair.*`, re-verification
//!   steps, which carry their own key check, Mode 3 `tunnel.*`) is not
//!   sealed again.
//! - **Once per envelope.** The new row and the refused row's mark are
//!   written in one transaction, and a further refusal of the same row is
//!   ignored. The new envelope is a row of its own: if the device's key
//!   changes again before it opens, it can be sealed again once in turn.
//! - **Budgets.** Sealing again is a reaction to the device's refusal: at
//!   most [`RESEAL_CAP`] (64) envelopes per device per 10 minutes (a fixed
//!   window; the rest wait for the hourly housekeeping or the device's key
//!   changing again), each out of its budget for answers and its byte
//!   budget (#572; dropped without room), and its new row is drawn (held
//!   with a heavy drawer). Each row that goes nowhere is logged, up to
//!   [`LOSS_LINES`] lines per device per minute. An answer sealed again is
//!   followed by the latest event of its own task, if first sealed after
//!   it, once per task per key, [`COPY_CAP`] per device per 10 minutes and
//!   [`COPY_BYTES`] per device per hour
//!   (`Sealer::follow_answer`): A ignores a task's events until the answer
//!   tells it the task. Only
//!   the answer to a `SendMessage` acted on goes again outside the cap and
//!   the budgets (A learns the task from it alone), once: sealed again a
//!   second time, it is counted like the rest. A device the relay has
//!   refused for long gets nothing new, as for any payload. A sealing
//!   failure that would fail the same way every time gives the row up.

use batonly_core::envelope::{self, Payload, SealParams, new_envelope_id};
use batonly_core::pairing::PeerRecord;
use batonly_core::types::DeviceId;
use serde_json::{Map, Value, json};

use super::wire::{Latest, NewestEvent, SealWith, SentRow, event_task};
use super::{
    Cause, KEY_INVALID_TEXT, OVER_BYTES, Sealer, Shared, refusals, same_end, seal_failure_lasts,
};

/// Payload types sealed again as they were after a stale-key refusal.
const SEALED_AGAIN: &[&str] = &[
    "a2a.response",
    "a2a.event",
    "usage.record",
    "credential.request",
    "credential.release",
];

/// At most this many envelopes are sealed again for one peer per
/// [`RESEAL_WINDOW_MS`]; the rest wait for the next look (the hourly
/// housekeeping, the peer's key changing again, or the peer
/// refusing the same envelope again). A fixed window, by the
/// daemon's clock, kept in memory: up to twice as many across a window's
/// end, and a restart starts afresh.
pub(super) const RESEAL_CAP: u32 = 64;
/// The window of [`RESEAL_CAP`], ms.
const RESEAL_WINDOW_MS: i64 = 600_000;

/// Envelopes sealed again per peer in the current window: (window start,
/// count, the cap's log line written).
#[derive(Debug, Default)]
pub(super) struct ResealCap(std::sync::Mutex<std::collections::HashMap<String, (i64, u32, bool)>>);

impl ResealCap {
    /// Whether `peer` has room at `now` (ms): `Err(log)` when not, `log`
    /// for the first time in this window.
    fn room(&self, peer: &str, now: i64) -> Result<(), bool> {
        self.room_for(RESEAL_CAP, peer, now)
    }

    /// [`Self::room`] under `cap`.
    fn room_for(&self, cap: u32, peer: &str, now: i64) -> Result<(), bool> {
        let mut m = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = m.entry(peer.to_owned()).or_insert((now, 0, false));
        if now.saturating_sub(e.0) >= RESEAL_WINDOW_MS || now < e.0 {
            *e = (now, 0, false);
        }
        if e.1 >= cap {
            return Err(!std::mem::replace(&mut e.2, true));
        }
        Ok(())
    }

    /// One was sealed again for `peer`.
    fn spend(&self, peer: &str) {
        if let Some(e) = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(peer)
        {
            e.1 += 1;
        }
    }

    /// `peer` is forgotten.
    pub(super) fn forget(&self, peer: &str) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(peer);
    }
}

/// Wire meta prefix: the key of the peer a task's latest event was last
/// copied to, by peer and task (`{"kid"}`): one copy per task per key.
pub(super) const COPIED: &str = "stale_copy/";

/// At most this many copies of a task's latest event follow answers sealed
/// again, per peer per 10 minutes, whatever the budgets
/// ([`Sealer::follow_answer`]).
pub(super) const COPY_CAP: u32 = 16;

/// At most this many bytes of copies ([`COPY_CAP`]) per peer per hour: a
/// copy after the answer to a `SendMessage` is never refused by the byte
/// budget, so this bounds what one peer's copies take of the relay's
/// allowance for the whole device (20 MiB an hour): about a fifth. A fixed
/// window by the daemon's clock, in memory: up to twice as much across a
/// window's end, and a restart starts afresh. Over it, a copy is not sent
/// (logged; A reads its open tasks again with `GetTask`).
pub(super) const COPY_BYTES: usize = 4 * 1024 * 1024;
/// The window of [`COPY_BYTES`], ms.
const COPY_BYTES_WINDOW_MS: i64 = 3_600_000;

/// Bytes of copies per peer in the current hour: (window start ms, bytes).
#[derive(Debug, Default)]
pub(super) struct CopyBytes(std::sync::Mutex<std::collections::HashMap<String, (i64, usize)>>);

impl CopyBytes {
    /// Take `size` bytes for `peer` at `now` (ms) if they fit, in one step.
    fn take(&self, peer: &str, now: i64, size: usize) -> bool {
        let mut m = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = m.entry(peer.to_owned()).or_insert((now, 0));
        if now.saturating_sub(e.0) >= COPY_BYTES_WINDOW_MS || now < e.0 {
            *e = (now, 0);
        }
        if e.1.saturating_add(size) > COPY_BYTES {
            return false;
        }
        e.1 = e.1.saturating_add(size);
        true
    }

    /// Give back `size` bytes taken for a copy that was not stored.
    fn give_back(&self, peer: &str, size: usize) {
        if let Some(e) = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(peer)
        {
            e.1 = e.1.saturating_sub(size);
        }
    }

    /// The bytes taken for `peer` in its current window (tests).
    #[cfg(test)]
    fn used(&self, peer: &str) -> usize {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(peer)
            .map_or(0, |e| e.1)
    }

    /// `peer` is forgotten.
    pub(super) fn forget(&self, peer: &str) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(peer);
    }
}

/// The peer key a task's latest event was last copied to, from its record.
fn copied_kid(wire: &super::wire::WireStore, key: &str) -> Option<String> {
    let v: Value = serde_json::from_str(&wire.meta(key).ok()??).ok()?;
    v.get("kid")?.as_str().map(str::to_owned)
}

/// How long a copy record ([`COPIED`]) is kept: the longest life of the
/// events it stands for (7 days).
const COPIED_KEEP_MS: i64 = 7 * 86_400_000;

impl Sealer {
    /// Delete copy records older than [`COPIED_KEEP_MS`] (or that do not
    /// read): the events they stand for have ended (hourly housekeeping).
    pub(super) fn prune_copies(&self, now: i64) {
        for (key, v) in self.wire.meta_prefixed(COPIED).unwrap_or_default() {
            let at = serde_json::from_str::<Value>(&v)
                .ok()
                .and_then(|v| v.get("at_ms").and_then(Value::as_i64));
            // Only the record listed: one written meanwhile stays. A record
            // that does not say when is taken as old, and deleted once.
            if at.is_none_or(|at| now.saturating_sub(at) > COPIED_KEEP_MS) {
                let _ = self.wire.delete_meta_if(&key, &v);
            }
        }
    }
}

/// At most this many lines per peer per minute for refused rows that went
/// nowhere ([`Shared::log_stale`]).
const LOSS_LINES: u32 = 32;

/// Whether a loss line is written ([`LossLog::take`]).
enum LossLine {
    Log,
    /// The first one over the minute's lines: not written; a line says
    /// that more are not logged this minute.
    Summary,
    Quiet,
}

/// Loss lines per peer in the current minute: (minute start ms, count).
#[derive(Debug, Default)]
pub(super) struct LossLog(std::sync::Mutex<std::collections::HashMap<String, (i64, u32)>>);

impl LossLog {
    fn take(&self, peer: &str, now: i64) -> LossLine {
        let mut m = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = m.entry(peer.to_owned()).or_insert((now, 0));
        if now.saturating_sub(e.0) >= 60_000 || now < e.0 {
            *e = (now, 0);
        }
        e.1 = e.1.saturating_add(1);
        match e.1.cmp(&(LOSS_LINES + 1)) {
            std::cmp::Ordering::Less => LossLine::Log,
            std::cmp::Ordering::Equal => LossLine::Summary,
            std::cmp::Ordering::Greater => LossLine::Quiet,
        }
    }

    /// Whether to write a loss line about `peer` now; writes the minute's
    /// summary line when this is the first one over.
    pub(super) fn allow(&self, peer: &str, now: i64) -> bool {
        match self.take(peer, now) {
            LossLine::Log => true,
            LossLine::Summary => {
                batonly_core::elog!(
                    "batonly-connector: more of {peer}'s refusals for a stale key went nowhere; not logged for the rest of this minute"
                );
                false
            }
            LossLine::Quiet => false,
        }
    }

    /// `peer` is forgotten.
    pub(super) fn forget(&self, peer: &str) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(peer);
    }
}

/// What came of a stale-key refusal of one outbox row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Stale {
    /// Sealed again in a new envelope, with this ID.
    SealedAgain(String),
    /// A state type: noted as lost, so the current state goes again.
    StateNoted,
    /// It waits until the peer's new key is pinned.
    Waiting,
    /// Not sealed again, for good, and why.
    NotSealed(&'static str),
    /// Nothing to do: no row to this peer that the relay took, or its
    /// refusal is already handled.
    Ignored,
    /// Not now (a store or sealing fault that may pass): it stays waiting.
    Later(String),
}

/// Why [`Sealer::seal_copy`] did not copy the task's latest event.
#[derive(Debug, PartialEq, Eq)]
enum CopyFailure {
    /// A newer event of the task was first sealed after the one read; the
    /// caller reads the latest again and copies that instead.
    NewerEvent,
    /// The copy cannot go; the reason is logged once.
    Other(String),
}

impl From<String> for CopyFailure {
    fn from(e: String) -> Self {
        CopyFailure::Other(e)
    }
}

/// How many times [`Sealer::follow_answer`] reads the task's latest event
/// again when a newer one overtakes the copy: far more than a settled task
/// needs, so an overtake that never settles stays bounded.
const COPY_TRIES: usize = 4;

/// The key an envelope (JSON) was sealed to.
fn rkid(env: &Value) -> Option<&str> {
    env.pointer("/h/rkid").and_then(Value::as_str)
}

impl Sealer {
    /// `peer` refused the envelope `reference` for a stale key.
    pub(super) fn stale_key(&self, peer: &DeviceId, reference: &str) -> Stale {
        let row = match self.wire.sent_row(reference) {
            Ok(Some(r)) if r.peer == peer.as_str() => r,
            // Not one the relay took for this peer: nothing of ours.
            Ok(_) => return Stale::Ignored,
            Err(e) => return Stale::Later(e.to_string()),
        };
        match self.wire.mark_stale(reference) {
            Ok(true) => self.settle_stale(&row),
            Ok(false) => Stale::Ignored,
            Err(e) => Stale::Later(e.to_string()),
        }
    }

    /// Seal the refused row `row` again if its peer's pin has moved on
    /// from the key it was sealed to ([`Stale`]).
    pub(super) fn settle_stale(&self, row: &SentRow) -> Stale {
        let Some(rec) = row
            .peer
            .parse::<DeviceId>()
            .ok()
            .and_then(|to| self.peer(&to))
        else {
            return self.not_sealed(row, "its recipient is not paired");
        };
        if rec.enc_key_invalid() {
            return self.not_sealed(row, KEY_INVALID_TEXT);
        }
        let Some(sealed_to) = rkid(&row.envelope) else {
            return self.not_sealed(row, "its envelope names no key");
        };
        if sealed_to == rec.enc_key.kid.as_str() {
            return Stale::Waiting;
        }
        if refusals::carries_state(&row.kind) {
            let reason = row
                .payload
                .as_ref()
                .and_then(|p| p.pointer("/body/reason"))
                .and_then(Value::as_str);
            self.note_lost_state(&row.peer, &row.kind, reason);
            return match self.wire.stale_handled(&row.envelope_id) {
                Ok(_) => Stale::StateNoted,
                Err(e) => Stale::Later(e.to_string()),
            };
        }
        if !SEALED_AGAIN.contains(&row.kind.as_str()) {
            return self.not_sealed(row, "it is not a type that is sealed again");
        }
        let (Some(payload), Some(ends_ms)) = (row.payload.clone(), row.ends_ms) else {
            return self.not_sealed(row, "its payload was not kept");
        };
        if row.kind == "a2a.event" {
            match self.newer_event_sent(row, &payload) {
                Ok(false) => {}
                Ok(true) => {
                    return self.not_sealed(row, "a later event of its task was sent");
                }
                Err(e) => return Stale::Later(e),
            }
        }
        self.seal_again(row, &rec, payload, ends_ms)
    }

    /// Whether a later `a2a.event` of the refused event's task was first
    /// sealed to its peer after it (by the first `seq` of its payload):
    /// that one carries newer state, whether it went under the new key or
    /// was refused too (and then goes again itself). A row that seals a
    /// refused one again never counts. A later event whose task is not
    /// known counts as one of the same task. Read again in the transaction
    /// that seals it ([`SealWith::newest_event`]).
    fn newer_event_sent(&self, row: &SentRow, payload: &Value) -> Result<bool, String> {
        let task = row.task_id.clone().or_else(|| event_task(payload));
        self.wire
            .newer_event(&row.peer, row.orig_seq, task.as_deref())
            .map_err(|e| e.to_string())
    }

    /// The refusal of `row` is handled without a new envelope, for `why`.
    fn not_sealed(&self, row: &SentRow, why: &'static str) -> Stale {
        match self.wire.stale_handled(&row.envelope_id) {
            Ok(_) => Stale::NotSealed(why),
            Err(e) => Stale::Later(e.to_string()),
        }
    }

    /// Whether `to` has room under [`RESEAL_CAP`] at `now` (ms); the first
    /// time it has not in a window, logged.
    fn reseal_room(&self, to: &DeviceId, now: i64) -> bool {
        match self.reseals.room(to.as_str(), now) {
            Ok(()) => true,
            Err(log) => {
                if log {
                    batonly_core::elog!(
                        "batonly-connector: {to} refused more than {RESEAL_CAP} envelopes for a stale key within 10 minutes; the rest go again later"
                    );
                }
                false
            }
        }
    }

    /// Seal `row`'s kept `payload` again in a new envelope to `rec`'s
    /// current key, ending at `ends_ms` like the first.
    fn seal_again(&self, row: &SentRow, rec: &PeerRecord, payload: Value, ends_ms: i64) -> Stale {
        let to = &rec.device_id;
        let Ok(mut payload) = serde_json::from_value::<Payload>(payload) else {
            return self.not_sealed(row, "its kept payload does not parse");
        };
        let now = self.clock.now();
        let Some((ts, ttl)) = same_end(ends_ms, now.unix_millis()) else {
            return self.not_sealed(row, "its lifetime has ended");
        };
        if self.refused_for_long(to, &row.kind, &payload.body, Cause::Own, now) {
            return self.not_sealed(
                row,
                "the relay has refused its recipient's envelopes for long",
            );
        }
        let eid = match new_envelope_id(now) {
            Ok(e) => e,
            Err(e) => return Stale::Later(e.to_string()),
        };
        let granted = self.granted(to);
        let kind = row.kind.as_str();
        // The answer to a `SendMessage` acted on goes again once whatever
        // the budgets (A learns the task from it alone); everything else
        // is a reaction to the peer's refusal: within the cap, then out of
        // its budget for answers and its byte budget.
        let exempt = row.exempt && !row.resealed;
        let drawn = if exempt {
            refusals::Drawn::Task
        } else {
            if !self.reseal_room(to, now.unix_millis()) {
                return Stale::Waiting;
            }
            if self.count_reaction(to, kind, granted, now).is_err() {
                return self.not_sealed(row, "it is over its recipient's budget for answers");
            }
            refusals::Drawn::Reaction
        };
        let enc_pk = rec.enc_pk();
        let mut over = false;
        let mut lasting = false;
        let with = SealWith {
            drawn: !exempt,
            resolves: Some(&row.envelope_id),
            orig_seq: Some(row.orig_seq),
            newest_event: kind == "a2a.event",
            ..SealWith::default()
        };
        let sealed = self
            .wire
            .seal_once_with(eid.as_str(), to, kind, now, &with, |seq| {
                payload.seq = seq;
                let env = envelope::seal_payload(
                    &SealParams {
                        sender: &self.keys.device(),
                        to,
                        recipient_enc_pk: &enc_pk,
                        id: eid.clone(),
                        ts: u64::try_from(ts).unwrap_or(0),
                        ttl,
                    },
                    &payload,
                )
                .map_err(|e| {
                    lasting = seal_failure_lasts(&e);
                    e.to_string()
                })?
                .to_value();
                let size = serde_json::to_vec(&env).map_or(usize::MAX, |v| v.len());
                if self.take_bytes(to, kind, granted, size, drawn, now) {
                    over = true;
                    return Err(OVER_BYTES.to_owned());
                }
                let kept = serde_json::to_value(&payload).map_err(|e| e.to_string())?;
                Ok((env, Some(kept)))
            });
        match sealed {
            Ok(true) => {
                if !exempt {
                    self.reseals.spend(to.as_str());
                }
                if kind == "a2a.response"
                    && let Some(p) = &row.payload
                {
                    self.follow_answer(row, p, rec, exempt);
                }
                self.notify.notify_one();
                Stale::SealedAgain(eid.as_str().to_owned())
            }
            // A newer event of its task was sealed meanwhile (the refusal is
            // handled with that finding), or handled meanwhile.
            Ok(false) => match self.newer_event_sent(row, &serde_json::Value::Null) {
                Ok(true) if kind == "a2a.event" => {
                    Stale::NotSealed("a later event of its task was sent")
                }
                _ => Stale::Ignored,
            },
            Err(_) if over => self.not_sealed(row, "it is over its recipient's byte budget"),
            Err(_) if lasting => self.not_sealed(row, "it can never be sealed to that key"),
            Err(e) => Stale::Later(e.to_string()),
        }
    }
}

/// The task an answer's kept payload is about: a `SendMessage` answers
/// `{"task": …}`, a `GetTask` or `CancelTask` the task.
fn answer_task(payload: &Value) -> Option<String> {
    let result = payload.pointer("/body/rpc/result")?;
    let task = result.get("task").unwrap_or(result);
    task.get("id")?.as_str().map(str::to_owned)
}

impl Sealer {
    /// After an answer sealed again (`row`, refused, its kept `payload`):
    /// the latest event of the answer's own task, if it was first sealed
    /// after the answer, may have reached the peer before the answer, and
    /// so before it knew the task (A ignores a task's events until it knows
    /// the task's ID). It goes again behind the answer: the task's latest
    /// state (its last `Task` event carries the artifacts), so it never
    /// moves the task back. At most one copy per task per key of the peer,
    /// and [`COPY_CAP`] per peer per 10 minutes; counted as the answer was
    /// (`exempt`: its bytes are counted and never refused, as for a task's
    /// envelope; otherwise as a reaction).
    fn follow_answer(&self, row: &SentRow, payload: &Value, rec: &PeerRecord, exempt: bool) {
        let Some(task) = answer_task(payload) else {
            return;
        };
        // The task's latest event may move on between reading it and
        // sealing its copy (a newer event first sealed after it): read
        // again and copy the newer one. A task has finitely many events,
        // so COPY_TRIES is far more than a settled task needs.
        let mut why = None;
        for _ in 0..COPY_TRIES {
            match self.wire.latest_event_after(&row.peer, &task, row.orig_seq) {
                Ok(Latest::None) => return,
                Ok(Latest::Gone) => {
                    why = Some("its payload is no longer kept".to_owned());
                    break;
                }
                Ok(Latest::Kept(ev)) => {
                    #[cfg(test)]
                    {
                        let mut hook = self
                            .latest_read_hook
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let Some(h) = hook.take() {
                            h(self);
                        }
                    }
                    match self.seal_copy(rec, &task, &ev, exempt) {
                        Ok(()) => return,
                        // A newer event overtook the copy: read the latest
                        // again and copy that one.
                        Err(CopyFailure::NewerEvent) => {}
                        Err(CopyFailure::Other(reason)) => {
                            why = Some(reason);
                            break;
                        }
                    }
                }
                Err(e) => {
                    why = Some(e.to_string());
                    break;
                }
            }
        }
        let why =
            why.unwrap_or_else(|| format!("a newer event overtook the copy {COPY_TRIES} times"));
        let now = self.clock.now().unix_millis();
        if self.loss_log.allow(rec.device_id.as_str(), now) {
            batonly_core::elog!(
                "batonly-connector: the latest event of a task for {} did not go again after its answer: {why}; {}",
                rec.device_id,
                refusals::loss_note("a2a.event")
            );
        }
    }

    /// Whether `to` has room under [`COPY_CAP`] at `now` (ms); the first
    /// time it has not in a window, logged.
    fn copy_room(&self, to: &DeviceId, now: i64) -> Result<(), String> {
        match self.copies.room_for(COPY_CAP, to.as_str(), now) {
            Ok(()) => Ok(()),
            Err(log) => {
                if log {
                    batonly_core::elog!(
                        "batonly-connector: more than {COPY_CAP} copies of a task's latest event for {to} within 10 minutes; the rest are not sent (the sender's side reads its open tasks again with GetTask)"
                    );
                }
                Err(format!("over the {COPY_CAP} copies per 10 minutes"))
            }
        }
    }

    /// Seal a copy of the kept event `ev` of `task` in a new envelope to
    /// `rec`'s current key, with the same end ([`Self::follow_answer`]).
    fn seal_copy(
        &self,
        rec: &PeerRecord,
        task: &str,
        ev: &NewestEvent,
        exempt: bool,
    ) -> Result<(), CopyFailure> {
        let to = &rec.device_id;
        let mut payload = serde_json::from_value::<Payload>(ev.payload.clone())
            .map_err(|e| format!("its kept payload does not parse ({e})"))?;
        let now = self.clock.now();
        let (ts, ttl) = same_end(ev.ends_ms, now.unix_millis())
            .ok_or_else(|| "its lifetime has ended".to_owned())?;
        // One copy per task per key of the peer: looked at before anything
        // is counted, and again in the sealing transaction.
        let key = format!("{COPIED}{to}/{task}");
        let kid = rec.enc_key.kid.as_str();
        if copied_kid(&self.wire, &key).as_deref() == Some(kid) {
            return Ok(());
        }
        self.copy_room(to, now.unix_millis())?;
        let granted = self.granted(to);
        let drawn = if exempt {
            refusals::Drawn::Task
        } else {
            if !self.reseal_room(to, now.unix_millis()) {
                return Err(CopyFailure::Other(format!(
                    "over the {RESEAL_CAP} sealed again per 10 minutes"
                )));
            }
            if self.count_reaction(to, "a2a.event", granted, now).is_err() {
                return Err(CopyFailure::Other(
                    "over its recipient's budget for answers".to_owned(),
                ));
            }
            refusals::Drawn::Reaction
        };
        let eid = new_envelope_id(now).map_err(|e| e.to_string())?;
        let enc_pk = rec.enc_pk();
        let copied = [(
            key.clone(),
            json!({"kid": kid, "at_ms": now.unix_millis()}).to_string(),
        )];
        let with = SealWith {
            drawn: !exempt,
            orig_seq: Some(ev.orig_seq),
            copy_of: Some(&ev.envelope_id),
            newest_event: true,
            meta: &copied,
            unless_sent: Some((key.as_str(), kid)),
            ..SealWith::default()
        };
        let mut over = false;
        let mut ceiling = false;
        let mut sealed_size = 0;
        let sealed = self
            .wire
            .seal_once_with(eid.as_str(), to, "a2a.event", now, &with, |seq| {
                payload.seq = seq;
                let env = envelope::seal_payload(
                    &SealParams {
                        sender: &self.keys.device(),
                        to,
                        recipient_enc_pk: &enc_pk,
                        id: eid.clone(),
                        ts: u64::try_from(ts).unwrap_or(0),
                        ttl,
                    },
                    &payload,
                )
                .map_err(|e| e.to_string())?
                .to_value();
                let size = serde_json::to_vec(&env).map_or(usize::MAX, |v| v.len());
                if !self.copy_bytes.take(to.as_str(), now.unix_millis(), size) {
                    ceiling = true;
                    return Err(OVER_BYTES.to_owned());
                }
                sealed_size = size;
                if self.take_bytes(to, "a2a.event", granted, size, drawn, now) {
                    over = true;
                    return Err(OVER_BYTES.to_owned());
                }
                let kept = serde_json::to_value(&payload).map_err(|e| e.to_string())?;
                Ok((env, Some(kept)))
            });
        if !matches!(sealed, Ok(true)) {
            // Not stored: what was taken for it goes back.
            self.copy_bytes.give_back(to.as_str(), sealed_size);
            if !exempt {
                self.answers.give_back(to.as_str());
            }
        }
        match sealed {
            Ok(true) => {
                self.copies.spend(to.as_str());
                if !exempt {
                    self.reseals.spend(to.as_str());
                }
                Ok(())
            }
            // Copied meanwhile under this key.
            Ok(false) if copied_kid(&self.wire, &key).as_deref() == Some(kid) => Ok(()),
            // A newer event of its task (or one whose task is not known)
            // was first sealed after the one read: copy that instead.
            Ok(false) => Err(CopyFailure::NewerEvent),
            Err(_) if ceiling => Err(CopyFailure::Other(format!(
                "over the {COPY_BYTES} bytes of copies per hour"
            ))),
            Err(_) if over => Err(CopyFailure::Other(
                "over its recipient's byte budget".to_owned(),
            )),
            Err(e) => Err(CopyFailure::Other(e.to_string())),
        }
    }
}

impl Shared {
    /// `peer`'s `envelope.error` with `envelope.stale_key` (`body`).
    pub(super) fn on_stale_key(&self, peer: &DeviceId, body: &Map<String, Value>) {
        let Some(reference) = body.get("ref").and_then(Value::as_str) else {
            return;
        };
        let kind = self
            .sealer
            .wire
            .sent_row(reference)
            .ok()
            .flatten()
            .map(|r| (r.kind, r.seq));
        let out = self.sealer.stale_key(peer, reference);
        if let Some((kind, seq)) = kind {
            self.log_stale(peer, &kind, seq, &out);
        }
    }

    /// The rows waiting for a new key of `peer` (of every peer: `None`)
    /// whose pin has moved on are sealed again ([`Sealer::settle_stale`]).
    pub(super) fn settle_stale(&self, peer: Option<&DeviceId>) {
        let ids = match self.sealer.wire.stale_waiting(peer) {
            Ok(ids) => ids,
            Err(e) => {
                batonly_core::elog!("batonly-connector: {e}");
                return;
            }
        };
        for id in ids {
            let Ok(Some(row)) = self.sealer.wire.sent_row(&id) else {
                continue;
            };
            let out = self.sealer.settle_stale(&row);
            if let Ok(p) = row.peer.parse::<DeviceId>() {
                self.log_stale(&p, &row.kind, row.seq, &out);
            }
        }
    }

    /// The log line for what came of a stale-key refusal: none while it
    /// waits or when there was nothing to do; each row's outcome otherwise,
    /// up to [`LOSS_LINES`] lines per peer per minute for the rows that
    /// went nowhere (a peer decides how many it refuses), then one line
    /// saying that more are not logged that minute.
    fn log_stale(&self, peer: &DeviceId, kind: &str, seq: u64, out: &Stale) {
        if matches!(out, Stale::NotSealed(_) | Stale::Later(_))
            && !self
                .sealer
                .loss_log
                .allow(peer.as_str(), self.now().unix_millis())
        {
            return;
        }
        log_line(peer, kind, seq, out);
    }
}

/// [`Shared::log_stale`]'s line.
fn log_line(peer: &DeviceId, kind: &str, seq: u64, out: &Stale) {
    let what = format!("{peer} refused a {kind} (seq {seq}) sealed to a key it no longer holds");
    match out {
        Stale::SealedAgain(id) => batonly_core::elog!(
            "batonly-connector: {what}; sealed again to its new key in envelope {id}"
        ),
        Stale::StateNoted => {
            batonly_core::elog!("batonly-connector: {what}; its current state goes to it again");
        }
        Stale::NotSealed(why) => batonly_core::elog!(
            "batonly-connector: {what}; not sealed again: {why}; {}",
            refusals::loss_note(kind)
        ),
        Stale::Later(e) => {
            batonly_core::elog!("batonly-connector: {what}; it is sealed again later: {e}");
        }
        Stale::Waiting | Stale::Ignored => {}
    }
}

#[cfg(test)]
#[allow(clippy::assert_is_empty)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use batonly_core::crypto::{DeviceIdentity, DeviceKey, EncKeyStatement, EncryptionSecret};
    use batonly_core::pairing::{Role, SafetyCode};
    use batonly_core::types::Timestamp;
    use batonly_relay_client::device_dir::DataDir;
    use serde_json::json;

    use super::*;
    use crate::clock::{Clock, ManualClock};
    use crate::daemon::wire::WireStore;

    const PEER_SEED: [u8; 32] = [7; 32];

    fn pin(key: &EncryptionSecret, at: Timestamp) -> PeerRecord {
        let dk = DeviceKey::from_seed(&PEER_SEED);
        PeerRecord {
            device_id: dk.device_id(),
            name: None,
            enc_key: EncKeyStatement::sign(&dk, &key.public_key(), at),
            relay: "wss://relay.example".into(),
            versions: vec![1],
            features: Vec::new(),
            paired_at: at,
            safety_code: SafetyCode::from_hash(&[0; 64]),
            safety_code_verified: true,
            safety_code_version: 2,
            safety_code_verified_at: None,
            role: Role::Inviter,
            own_device: false,
            joined_by_link: false,
        }
    }

    struct T {
        sealer: Sealer,
        clock: ManualClock,
        peer: DeviceId,
        _dir: tempfile::TempDir,
    }

    impl T {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let now = Timestamp::now();
            let clock = ManualClock::new(now);
            let rec = pin(&EncryptionSecret::generate().unwrap(), now);
            let peer = rec.device_id.clone();
            let sealer = Sealer::new(
                WireStore::open_in_memory().unwrap(),
                DataDir::new(dir.path()),
                DeviceIdentity::generate(now).unwrap(),
                HashMap::from([(peer.clone(), rec)]),
                Arc::new(clock.clone()) as Arc<dyn Clock>,
            );
            Self {
                sealer,
                clock,
                peer,
                _dir: dir,
            }
        }

        /// Seal `kind` (`body`) for the peer and have the relay take it.
        /// Returns its envelope ID.
        fn taken(&self, kind: &str, body: Value, cause: Cause<'_>) -> String {
            let Value::Object(body) = body else { panic!() };
            self.sealer
                .send(&self.peer, None, kind, body, cause)
                .unwrap();
            let row = self.sealer.wire.pending_outbox().unwrap().pop().unwrap();
            self.sealer
                .wire
                .mark_taken(&row.envelope_id, self.clock.now(), true)
                .unwrap();
            row.envelope_id
        }

        /// The peer's device pins a newer key; returns its ID.
        fn new_key(&self) -> String {
            let rec = pin(&EncryptionSecret::generate().unwrap(), self.clock.now());
            let kid = rec.enc_key.kid.as_str().to_owned();
            self.sealer
                .peers
                .write()
                .unwrap()
                .insert(self.peer.clone(), rec);
            kid
        }

        fn pending(&self) -> Vec<crate::daemon::wire::OutboxRow> {
            self.sealer.wire.pending_outbox().unwrap()
        }
    }

    fn answer() -> Value {
        json!({"a2a_version": "1.0", "rpc": {"jsonrpc": "2.0", "id": "r-1", "result": {"ok": true}}})
    }

    fn event(task: &str, state: &str) -> Value {
        json!({"a2a_version": "1.0", "event": {"statusUpdate": {
            "taskId": task, "contextId": "c", "status": {"state": state}
        }}})
    }

    /// A refused answer waits for the peer's new key, then goes once in a
    /// new envelope (new ID, next `seq`) to the new key, with the same end
    /// and the same payload; a refusal of it again is ignored.
    #[test]
    fn a_refused_answer_is_sealed_again_to_the_new_key_once() {
        let t = T::new();
        let first = t.taken("a2a.response", answer(), Cause::Own);
        let row = t.sealer.wire.sent_row(&first).unwrap().unwrap();
        assert_eq!(t.sealer.stale_key(&t.peer, &first), Stale::Waiting);
        assert!(t.pending().is_empty());
        t.clock.advance(120);
        let kid = t.new_key();
        let out = t.sealer.stale_key(&t.peer, &first);
        let Stale::SealedAgain(id) = out else {
            panic!("{out:?}")
        };
        assert_ne!(id, first);
        let rows = t.pending();
        assert_eq!(rows.len(), 1);
        let again = &rows[0];
        assert_eq!(
            (again.envelope_id.as_str(), again.seq, again.kind.as_str()),
            (id.as_str(), 2, "a2a.response")
        );
        assert_eq!(again.envelope["h"]["rkid"], json!(kid));
        assert!(again.drawn, "a reaction to the peer");
        let end =
            |e: &Value| e["h"]["ts"].as_i64().unwrap() + e["h"]["ttl"].as_i64().unwrap() * 1000;
        assert_eq!(end(&again.envelope), end(&row.envelope), "the same end");
        let p = t.sealer.wire.outbox_payload(&id).unwrap().unwrap();
        let mut was = row.payload.clone().unwrap();
        was["seq"] = json!(2);
        assert_eq!(p, was, "the same payload");
        // Once per envelope.
        assert_eq!(t.sealer.stale_key(&t.peer, &first), Stale::Ignored);
        assert_eq!(t.pending().len(), 1);
        // The new envelope, refused in turn after another key change, goes
        // once more.
        t.sealer.wire.mark_taken(&id, t.clock.now(), true).unwrap();
        t.new_key();
        assert!(matches!(
            t.sealer.stale_key(&t.peer, &id),
            Stale::SealedAgain(_)
        ));
    }

    /// The pin changes after the refusal: what waits goes then.
    #[test]
    fn what_waits_goes_once_the_new_key_is_pinned() {
        let t = T::new();
        let first = t.taken("usage.record", json!({"record": {}}), Cause::Task);
        assert_eq!(t.sealer.stale_key(&t.peer, &first), Stale::Waiting);
        assert_eq!(
            t.sealer.wire.stale_waiting(None).unwrap(),
            std::slice::from_ref(&first)
        );
        t.new_key();
        let row = t.sealer.wire.sent_row(&first).unwrap().unwrap();
        assert!(matches!(t.sealer.settle_stale(&row), Stale::SealedAgain(_)));
        assert!(t.sealer.wire.stale_waiting(None).unwrap().is_empty());
        assert_eq!(t.pending().len(), 1);
    }

    /// Only the peer it went to can refuse it; a row still waiting for the
    /// relay, or none, is nothing.
    #[test]
    fn a_refusal_of_another_peers_row_is_ignored() {
        let t = T::new();
        let first = t.taken("a2a.response", answer(), Cause::Own);
        t.new_key();
        let other = DeviceKey::from_seed(&[9; 32]).device_id();
        assert_eq!(t.sealer.stale_key(&other, &first), Stale::Ignored);
        assert_eq!(t.sealer.stale_key(&t.peer, "nope"), Stale::Ignored);
        assert!(t.pending().is_empty());
    }

    /// Past its envelope's end (under 60 s left) it is not sealed again.
    #[test]
    fn an_envelope_whose_lifetime_ended_is_not_sealed_again() {
        let t = T::new();
        let first = t.taken("peer.pong", json!({}), Cause::Own);
        t.new_key();
        assert_eq!(
            t.sealer.stale_key(&t.peer, &first),
            Stale::NotSealed("it is not a type that is sealed again")
        );
        // An error answer lives an hour.
        let err = json!({"a2a_version": "1.0", "rpc": {"jsonrpc": "2.0", "id": "r-2",
            "error": {"code": -32603, "message": "busy"}}});
        let second = t.taken("a2a.response", err, Cause::Own);
        t.new_key();
        t.clock.advance(3600 - 30);
        assert_eq!(
            t.sealer.stale_key(&t.peer, &second),
            Stale::NotSealed("its lifetime has ended")
        );
        assert!(t.pending().is_empty());
    }

    /// An event goes again only if no later event of its task went under
    /// another key: a newer state is not undone.
    #[test]
    fn an_event_overtaken_under_the_new_key_is_not_sealed_again() {
        let t = T::new();
        let working = t.taken("a2a.event", event("t1", "working"), Cause::Task);
        let other = t.taken("a2a.event", event("t2", "working"), Cause::Task);
        t.new_key();
        let _ = t.taken("a2a.event", event("t1", "input-required"), Cause::Task);
        assert_eq!(
            t.sealer.stale_key(&t.peer, &working),
            Stale::NotSealed("a later event of its task was sent")
        );
        assert!(matches!(
            t.sealer.stale_key(&t.peer, &other),
            Stale::SealedAgain(_)
        ));
    }

    /// A grant, cards or key statement is not sent as it was: the current
    /// state goes again (a lost revocation with its reason).
    #[test]
    fn refused_state_is_sent_again_as_it_is_now() {
        let t = T::new();
        let first = t.taken(
            "grant.revoke",
            json!({"grant": {}, "reason": "owner"}),
            Cause::Own,
        );
        t.new_key();
        assert_eq!(t.sealer.stale_key(&t.peer, &first), Stale::StateNoted);
        let noted = t
            .sealer
            .wire
            .meta(&format!("{}{}", super::super::RESEND, t.peer))
            .unwrap()
            .unwrap();
        assert!(
            noted.contains("grant.revoke") && noted.contains("owner"),
            "{noted}"
        );
        assert!(t.pending().is_empty());
    }

    /// A drawn row is sealed again as a reaction: drawn, and dropped when
    /// over the peer's byte budget.
    #[test]
    fn a_drawn_row_stays_drawn_and_needs_room() {
        let t = T::new();
        let first = t.taken("a2a.response", answer(), Cause::Reaction(None));
        assert!(t.sealer.wire.sent_row(&first).unwrap().unwrap().drawn);
        t.new_key();
        assert!(matches!(
            t.sealer.stale_key(&t.peer, &first),
            Stale::SealedAgain(_)
        ));
        assert!(t.pending()[0].drawn);
    }

    /// Drain the peer's budget for answers at the test clock's time;
    /// returns how many it still had.
    fn drain(t: &T) -> usize {
        let now = t.clock.now().unix_millis();
        let mut n = 0;
        while matches!(
            t.sealer.answers.take(t.peer.as_str(), true, now),
            refusals::Budget::Send
        ) {
            n += 1;
        }
        n
    }

    /// The events of task `task` waiting to go, oldest first: their state.
    fn pending_states(t: &T) -> Vec<String> {
        t.pending()
            .iter()
            .map(|r| {
                let p = t
                    .sealer
                    .wire
                    .outbox_payload(&r.envelope_id)
                    .unwrap()
                    .unwrap();
                p.pointer("/body/event/statusUpdate/status/state")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect()
    }

    /// F1: two refused events of one task, settled together after the new
    /// key is pinned: only the newer goes again, so A never sees the task
    /// move back.
    #[test]
    fn of_two_refused_events_of_a_task_the_newer_goes_settled_together() {
        let t = T::new();
        let working = t.taken("a2a.event", event("t1", "working"), Cause::Task);
        let done = t.taken("a2a.event", event("t1", "completed"), Cause::Task);
        assert_eq!(t.sealer.stale_key(&t.peer, &working), Stale::Waiting);
        assert_eq!(t.sealer.stale_key(&t.peer, &done), Stale::Waiting);
        t.new_key();
        let outs: Vec<Stale> = t
            .sealer
            .wire
            .stale_waiting(None)
            .unwrap()
            .iter()
            .map(|id| {
                let row = t.sealer.wire.sent_row(id).unwrap().unwrap();
                t.sealer.settle_stale(&row)
            })
            .collect();
        assert_eq!(
            outs[0],
            Stale::NotSealed("a later event of its task was sent")
        );
        assert!(matches!(outs[1], Stale::SealedAgain(_)), "{outs:?}");
        assert_eq!(pending_states(&t), ["completed"]);
    }

    /// F1, in the order they arrive (error, key, error): the older is not
    /// sealed again once the newer exists, and the newer still goes (the
    /// first one's re-seal, had there been one, never counts as later).
    #[test]
    fn of_two_refused_events_of_a_task_the_newer_goes_in_arrival_order() {
        let t = T::new();
        let working = t.taken("a2a.event", event("t1", "working"), Cause::Task);
        let done = t.taken("a2a.event", event("t1", "completed"), Cause::Task);
        assert_eq!(t.sealer.stale_key(&t.peer, &working), Stale::Waiting);
        t.new_key();
        let row = t.sealer.wire.sent_row(&working).unwrap().unwrap();
        assert_eq!(
            t.sealer.settle_stale(&row),
            Stale::NotSealed("a later event of its task was sent")
        );
        assert!(matches!(
            t.sealer.stale_key(&t.peer, &done),
            Stale::SealedAgain(_)
        ));
        assert_eq!(pending_states(&t), ["completed"]);
        // A lone refused event, sealed again, does not hold back a refused
        // event of the same task sealed before it.
        let t = T::new();
        let a = t.taken("a2a.event", event("t2", "working"), Cause::Task);
        let b = t.taken("a2a.event", event("t2", "input-required"), Cause::Task);
        t.new_key();
        assert!(matches!(
            t.sealer.stale_key(&t.peer, &b),
            Stale::SealedAgain(_)
        ));
        assert_eq!(
            t.sealer.stale_key(&t.peer, &a),
            Stale::NotSealed("a later event of its task was sent")
        );
        assert_eq!(pending_states(&t), ["input-required"]);
    }

    /// F2: many refusals: at most the cap goes again per window, the rest
    /// wait; each one sealed again comes out of the budget for answers.
    #[test]
    fn many_refusals_stay_within_the_cap_and_draw_on_the_budget() {
        let t = T::new();
        let n = usize::try_from(RESEAL_CAP).unwrap() + 6;
        let ids: Vec<String> = (0..n)
            .map(|_| t.taken("a2a.response", answer(), Cause::Own))
            .collect();
        t.new_key();
        let sealed = ids
            .iter()
            .filter(|id| matches!(t.sealer.stale_key(&t.peer, id), Stale::SealedAgain(_)))
            .count();
        assert_eq!(sealed, usize::try_from(RESEAL_CAP).unwrap());
        assert_eq!(t.sealer.wire.stale_waiting(None).unwrap().len(), 6);
        // A granted peer starts with 120.
        assert_eq!(drain(&t), 120 - sealed);
        // The next window: the rest go at the next look.
        t.clock.advance(601);
        let rest = t
            .sealer
            .wire
            .stale_waiting(None)
            .unwrap()
            .iter()
            .map(|id| {
                let row = t.sealer.wire.sent_row(id).unwrap().unwrap();
                t.sealer.settle_stale(&row)
            })
            .filter(|o| matches!(o, Stale::SealedAgain(_)))
            .count();
        assert_eq!(rest, 6);
        assert!(t.sealer.wire.stale_waiting(None).unwrap().is_empty());
    }

    /// I2: settled out of order (another task's event first), an event is
    /// still sealed again: the other task's event, its payload cleared, is
    /// known by its task.
    #[test]
    fn events_of_two_tasks_settled_out_of_order_both_go() {
        let t = T::new();
        let a = t.taken("a2a.event", event("t1", "working"), Cause::Task);
        let b = t.taken("a2a.event", event("t2", "working"), Cause::Task);
        assert_eq!(t.sealer.stale_key(&t.peer, &a), Stale::Waiting);
        t.new_key();
        assert!(matches!(
            t.sealer.stale_key(&t.peer, &b),
            Stale::SealedAgain(_)
        ));
        assert_eq!(t.sealer.wire.sent_row(&b).unwrap().unwrap().payload, None);
        let row = t.sealer.wire.sent_row(&a).unwrap().unwrap();
        assert!(matches!(t.sealer.settle_stale(&row), Stale::SealedAgain(_)));
        assert_eq!(t.pending().len(), 2);
    }

    /// N8: an event sealed again and refused again after another key
    /// change is not sealed a second time once a newer event of its task
    /// was first sealed after it; that newer one goes.
    #[test]
    fn an_event_refused_twice_gives_way_to_a_newer_one() {
        let t = T::new();
        let first = t.taken("a2a.event", event("t1", "working"), Cause::Task);
        t.new_key();
        let Stale::SealedAgain(again) = t.sealer.stale_key(&t.peer, &first) else {
            panic!("sealed again")
        };
        t.sealer
            .wire
            .mark_taken(&again, t.clock.now(), true)
            .unwrap();
        let newer = t.taken("a2a.event", event("t1", "completed"), Cause::Task);
        t.new_key();
        assert_eq!(
            t.sealer.stale_key(&t.peer, &again),
            Stale::NotSealed("a later event of its task was sent")
        );
        assert!(matches!(
            t.sealer.stale_key(&t.peer, &newer),
            Stale::SealedAgain(_)
        ));
        assert_eq!(pending_states(&t), ["completed"]);
    }

    /// F7: a payload that can never be sealed (over the envelope limit) is
    /// given up, not tried again every hour.
    #[test]
    fn a_payload_that_can_never_be_sealed_is_given_up() {
        let t = T::new();
        let first = t.taken("a2a.response", answer(), Cause::Own);
        t.new_key();
        assert!(t.sealer.wire.mark_stale(&first).unwrap());
        let mut row = t.sealer.wire.sent_row(&first).unwrap().unwrap();
        let big = "A".repeat(batonly_core::envelope::MAX_PLAINTEXT_BYTES);
        row.payload = Some(json!({"v": 1, "seq": 1, "type": "a2a.response", "body": {"x": big}}));
        assert_eq!(
            t.sealer.settle_stale(&row),
            Stale::NotSealed("it can never be sealed to that key")
        );
        assert!(t.sealer.wire.stale_waiting(None).unwrap().is_empty());
        assert!(t.pending().is_empty());
    }

    /// F2: over the budget for answers, a refused row is dropped (not
    /// sealed again); the answer to a `SendMessage` acted on still goes,
    /// once.
    #[test]
    fn over_the_budget_only_a_send_message_answer_goes_again() {
        let t = T::new();
        let plain = t.taken("a2a.response", answer(), Cause::Reaction(None));
        let request = new_envelope_id(t.clock.now()).unwrap();
        t.sealer.note_send_message(&t.peer, request.as_str());
        let task = t.taken("a2a.response", answer(), Cause::Answer(request.as_str()));
        assert!(t.sealer.wire.sent_row(&task).unwrap().unwrap().exempt);
        t.new_key();
        drain(&t);
        assert_eq!(
            t.sealer.stale_key(&t.peer, &plain),
            Stale::NotSealed("it is over its recipient's budget for answers")
        );
        let Stale::SealedAgain(again) = t.sealer.stale_key(&t.peer, &task) else {
            panic!("the answer to a SendMessage goes again")
        };
        assert_eq!(t.pending().len(), 1);
        // Sealed again a second time, it is counted like the rest.
        t.sealer
            .wire
            .mark_taken(&again, t.clock.now(), true)
            .unwrap();
        t.new_key();
        assert_eq!(
            t.sealer.stale_key(&t.peer, &again),
            Stale::NotSealed("it is over its recipient's budget for answers")
        );
    }

    /// F3: payloads kept for a peer no longer paired are cleared by the
    /// housekeeping; a refusal of one is then not sealed again.
    #[test]
    fn a_forgotten_peer_keeps_nothing() {
        let t = T::new();
        let first = t.taken("a2a.response", answer(), Cause::Own);
        t.sealer.peers.write().unwrap().remove(&t.peer);
        t.sealer.clear_kept_unpaired();
        let row = t.sealer.wire.sent_row(&first).unwrap().unwrap();
        assert_eq!(row.payload, None);
        assert_eq!(
            t.sealer.settle_stale(&row),
            Stale::NotSealed("its recipient is not paired")
        );
    }

    /// F8: a row from before payloads were kept after the push is not
    /// sealed again.
    #[test]
    fn a_row_without_its_payload_is_not_sealed_again() {
        let t = T::new();
        let first = t.taken("a2a.response", answer(), Cause::Own);
        t.new_key();
        let mut row = t.sealer.wire.sent_row(&first).unwrap().unwrap();
        row.payload = None;
        row.ends_ms = None;
        assert!(t.sealer.wire.mark_stale(&first).unwrap());
        assert_eq!(
            t.sealer.settle_stale(&row),
            Stale::NotSealed("its payload was not kept")
        );
        assert!(t.pending().is_empty());
    }

    /// The CI failure of `a_refused_answer_is_delivered_after_b_seals_it_again`,
    /// made certain: the answer, a status and an artifact event are sealed
    /// to A's old key; B pins the new key, and the task's final `Task` event
    /// goes under it before the answer is sealed again. A ignored that
    /// event (it did not know the task yet), and the older events are not
    /// sealed again (a later event of the task went). The final event must
    /// go again behind the answer.
    #[test]
    fn the_latest_event_goes_again_behind_a_refused_answer() {
        let t = T::new();
        let request = new_envelope_id(t.clock.now()).unwrap();
        t.sealer.note_send_message(&t.peer, request.as_str());
        let answer = t.taken(
            "a2a.response",
            task_answer("t1"),
            Cause::Answer(request.as_str()),
        );
        let working = t.taken("a2a.event", event("t1", "working"), Cause::Task);
        let artifact = t.taken(
            "a2a.event",
            json!({"a2a_version": "1.0", "event": {"artifactUpdate": {
                "taskId": "t1", "contextId": "c", "artifact": {"artifactId": "a", "parts": []}
            }}}),
            Cause::Task,
        );
        t.new_key();
        let done = json!({"a2a_version": "1.0", "event": {"task": {
            "id": "t1", "contextId": "c", "status": {"state": "completed"}
        }}});
        let _ = t.taken("a2a.event", done.clone(), Cause::Task);
        assert!(matches!(
            t.sealer.stale_key(&t.peer, &answer),
            Stale::SealedAgain(_)
        ));
        let rows = t.pending();
        let kinds: Vec<&str> = rows.iter().map(|r| r.kind.as_str()).collect();
        assert_eq!(
            kinds,
            ["a2a.response", "a2a.event"],
            "the final event follows the answer"
        );
        assert!(rows[0].seq < rows[1].seq);
        let copy = t
            .sealer
            .wire
            .outbox_payload(&rows[1].envelope_id)
            .unwrap()
            .unwrap();
        assert_eq!(copy["body"], done);
        assert!(!rows[1].drawn, "it goes as the answer to a SendMessage did");
        for refused in [working, artifact] {
            assert_eq!(
                t.sealer.stale_key(&t.peer, &refused),
                Stale::NotSealed("a later event of its task was sent")
            );
        }
        assert_eq!(t.pending().len(), 2);
    }

    /// The race behind that CI failure, made certain: the task's latest
    /// event moves on between reading it and sealing its copy (a newer event
    /// first sealed after it). `follow_answer` reads it again, and the newer
    /// event goes behind the answer.
    #[test]
    fn a_newer_event_sealed_after_the_read_goes_behind_the_answer() {
        let t = T::new();
        let request = new_envelope_id(t.clock.now()).unwrap();
        t.sealer.note_send_message(&t.peer, request.as_str());
        let answer = t.taken(
            "a2a.response",
            task_answer("t1"),
            Cause::Answer(request.as_str()),
        );
        let _working = t.taken("a2a.event", event("t1", "working"), Cause::Task);
        t.new_key();
        // A newer event is sealed after `follow_answer` reads the latest.
        let done = json!({"a2a_version": "1.0", "event": {"task": {
            "id": "t1", "contextId": "c", "status": {"state": "completed"}
        }}});
        let peer = t.peer.clone();
        let hook_done = done.clone();
        *t.sealer.latest_read_hook.lock().unwrap() = Some(Box::new(move |sealer: &Sealer| {
            let Value::Object(body) = hook_done else {
                panic!()
            };
            sealer
                .send(&peer, None, "a2a.event", body, Cause::Task)
                .unwrap();
            let row = sealer.wire.pending_outbox().unwrap().pop().unwrap();
            sealer
                .wire
                .mark_taken(&row.envelope_id, sealer.clock.now(), true)
                .unwrap();
        }));
        assert!(matches!(
            t.sealer.stale_key(&t.peer, &answer),
            Stale::SealedAgain(_)
        ));
        let rows = t.pending();
        let kinds: Vec<&str> = rows.iter().map(|r| r.kind.as_str()).collect();
        assert_eq!(
            kinds,
            ["a2a.response", "a2a.event"],
            "the newer event follows the answer"
        );
        let copy = t
            .sealer
            .wire
            .outbox_payload(&rows[1].envelope_id)
            .unwrap()
            .unwrap();
        assert_eq!(copy["body"], done, "the newer event, not the older one");
    }

    /// A `SendMessage` answer about task `task`.
    fn task_answer(task: &str) -> Value {
        json!({"a2a_version": "1.0", "rpc": {"jsonrpc": "2.0", "id": "r-1",
            "result": {"task": {"id": task, "contextId": "c", "status": {"state": "working"}}}}})
    }

    /// A task's final `Task` event.
    fn done(task: &str) -> Value {
        json!({"a2a_version": "1.0", "event": {"task": {
            "id": task, "contextId": "c", "status": {"state": "completed"}
        }}})
    }

    /// The answer to a `SendMessage` acted on about `task`, taken.
    fn send_message_answer(t: &T, task: &str) -> String {
        let request = new_envelope_id(t.clock.now()).unwrap();
        t.sealer.note_send_message(&t.peer, request.as_str());
        t.taken(
            "a2a.response",
            task_answer(task),
            Cause::Answer(request.as_str()),
        )
    }

    /// F1: copies follow only each answer's own task, once per task per
    /// key: many answers stay linear, and a task no answer names is not
    /// copied.
    #[test]
    fn copies_follow_only_the_answers_own_task_once() {
        let t = T::new();
        let tasks: Vec<String> = (0..5).map(|i| format!("t{i}")).collect();
        let answers: Vec<String> = tasks.iter().map(|k| send_message_answer(&t, k)).collect();
        // A second answer about t0 (a `GetTask`, say), and a task no
        // answer names.
        let again = t.taken(
            "a2a.response",
            json!({"a2a_version": "1.0", "rpc": {"jsonrpc": "2.0", "id": "r-2",
                "result": {"id": "t0", "contextId": "c", "status": {"state": "working"}}}}),
            Cause::Own,
        );
        t.new_key();
        for k in &tasks {
            let _ = t.taken("a2a.event", done(k), Cause::Task);
        }
        let _ = t.taken("a2a.event", done("other"), Cause::Task);
        for a in answers.iter().chain([&again]) {
            assert!(matches!(
                t.sealer.stale_key(&t.peer, a),
                Stale::SealedAgain(_)
            ));
        }
        let rows = t.pending();
        let copies: Vec<Value> = rows
            .iter()
            .filter(|r| r.kind == "a2a.event")
            .map(|r| {
                t.sealer
                    .wire
                    .outbox_payload(&r.envelope_id)
                    .unwrap()
                    .unwrap()
            })
            .collect();
        assert_eq!(copies.len(), 5, "one per answered task");
        assert!(
            copies
                .iter()
                .all(|c| c["body"]["event"]["task"]["id"] != "other")
        );
        let (n, bytes) = t.sealer.wire.pending_for(&t.peer).unwrap();
        assert_eq!(n, 11);
        assert!(bytes < 11 * 4096, "{bytes}");
    }

    /// F3: when the task's latest event's payload is not kept, an older one
    /// is never sent for it.
    #[test]
    fn an_older_event_never_stands_for_the_latest() {
        let t = T::new();
        let answer = send_message_answer(&t, "t1");
        t.new_key();
        let _ = t.taken("a2a.event", event("t1", "working"), Cause::Task);
        let last = t.taken("a2a.event", done("t1"), Cause::Task);
        t.sealer.wire.mark_pushed(&last, t.clock.now()).unwrap();
        assert!(matches!(
            t.sealer.stale_key(&t.peer, &answer),
            Stale::SealedAgain(_)
        ));
        let kinds: Vec<String> = t.pending().into_iter().map(|r| r.kind).collect();
        assert_eq!(kinds, ["a2a.response"]);
    }

    /// N1: the answer and the final event both refused, the answer first:
    /// the copy stands for the event, which then does not go a second time.
    #[test]
    fn a_copied_event_is_not_sealed_again_for_its_own_refusal() {
        let t = T::new();
        let answer = send_message_answer(&t, "t1");
        let last = t.taken("a2a.event", done("t1"), Cause::Task);
        t.new_key();
        assert!(matches!(
            t.sealer.stale_key(&t.peer, &answer),
            Stale::SealedAgain(_)
        ));
        assert_eq!(t.pending().len(), 2);
        assert_eq!(t.sealer.stale_key(&t.peer, &last), Stale::Ignored);
        assert_eq!(t.pending().len(), 2, "the event goes once");
    }

    /// F2: a copy is not sealed when a newer event of its task was first
    /// sealed after the event it copies (checked in its transaction).
    #[test]
    fn a_copy_gives_way_to_a_newer_event() {
        let t = T::new();
        let _ = send_message_answer(&t, "t1");
        let first = t.taken("a2a.event", event("t1", "working"), Cause::Task);
        let _ = t.taken("a2a.event", done("t1"), Cause::Task);
        let ev = NewestEvent {
            envelope_id: first.clone(),
            payload: t
                .sealer
                .wire
                .sent_row(&first)
                .unwrap()
                .unwrap()
                .payload
                .unwrap(),
            ends_ms: t.clock.now().unix_millis() + 3_600_000,
            orig_seq: 2,
        };
        let rec = t.sealer.peer(&t.peer).unwrap();
        assert_eq!(
            t.sealer.seal_copy(&rec, "t1", &ev, true),
            Err(CopyFailure::NewerEvent)
        );
        assert!(
            t.pending().is_empty(),
            "no older copy behind the newer event"
        );
    }

    /// Every refused row that went nowhere is logged, up to the minute's
    /// lines per peer, then one summary line.
    #[test]
    fn each_loss_is_logged_up_to_a_limit() {
        let l = LossLog::default();
        let outs: Vec<LossLine> = (0..LOSS_LINES + 3).map(|_| l.take("p", 0)).collect();
        let logged = outs.iter().filter(|o| matches!(o, LossLine::Log)).count();
        assert_eq!(logged, usize::try_from(LOSS_LINES).unwrap());
        assert!(matches!(
            outs[usize::try_from(LOSS_LINES).unwrap()],
            LossLine::Summary
        ));
        assert!(matches!(outs.last(), Some(LossLine::Quiet)));
        assert!(matches!(l.take("q", 0), LossLine::Log));
        assert!(matches!(l.take("p", 60_000), LossLine::Log));
    }

    /// The copies of a task's latest event waiting to go, by task.
    fn copied_tasks(t: &T) -> Vec<String> {
        t.pending()
            .iter()
            .filter(|r| r.kind == "a2a.event")
            .map(|r| {
                let p = t
                    .sealer
                    .wire
                    .outbox_payload(&r.envelope_id)
                    .unwrap()
                    .unwrap();
                p["body"]["event"]["task"]["id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect()
    }

    /// R1 (a): at most [`COPY_CAP`] copies per peer per window, whatever
    /// the budgets.
    #[test]
    fn copies_stop_at_the_cap() {
        let t = T::new();
        let n = usize::try_from(COPY_CAP).unwrap() + 1;
        let answers: Vec<String> = (0..n)
            .map(|i| send_message_answer(&t, &format!("t{i}")))
            .collect();
        t.new_key();
        for i in 0..n {
            let _ = t.taken("a2a.event", done(&format!("t{i}")), Cause::Task);
        }
        for a in &answers {
            assert!(matches!(
                t.sealer.stale_key(&t.peer, a),
                Stale::SealedAgain(_)
            ));
        }
        assert_eq!(copied_tasks(&t).len(), n - 1);
    }

    /// R1 (b): forgetting a peer deletes its copy records, and the hourly
    /// housekeeping those past the events' lifetime.
    #[test]
    fn copy_records_go_with_the_peer_and_with_time() {
        let t = T::new();
        let answer = send_message_answer(&t, "t1");
        t.new_key();
        let _ = t.taken("a2a.event", done("t1"), Cause::Task);
        assert!(matches!(
            t.sealer.stale_key(&t.peer, &answer),
            Stale::SealedAgain(_)
        ));
        let prefix = format!("{COPIED}{}/", t.peer);
        assert_eq!(t.sealer.wire.meta_prefixed(&prefix).unwrap().len(), 1);
        let now = t.clock.now().unix_millis();
        t.sealer.prune_copies(now + 86_400_000);
        assert_eq!(
            t.sealer.wire.meta_prefixed(&prefix).unwrap().len(),
            1,
            "kept"
        );
        t.sealer.forget_sent(&t.peer);
        assert!(t.sealer.wire.meta_prefixed(&prefix).unwrap().is_empty());
        t.sealer
            .wire
            .set_meta(
                &format!("{prefix}t2"),
                &json!({"kid": "k", "at_ms": now}).to_string(),
            )
            .unwrap();
        t.sealer.prune_copies(now + COPIED_KEEP_MS + 1);
        assert!(t.sealer.wire.meta_prefixed(&prefix).unwrap().is_empty());
    }

    /// R1 (c): an exempt copy is never refused, but its bytes are charged
    /// to the peer's byte budget: a reaction then finds no room.
    #[test]
    fn an_exempt_copy_is_charged_to_the_byte_budget() {
        let t = T::new();
        let answer = send_message_answer(&t, "t1");
        t.new_key();
        let big = json!({"a2a_version": "1.0", "event": {"task": {
            "id": "t1", "contextId": "c", "status": {"state": "completed"},
            "artifacts": [{"artifactId": "a", "parts": [{"kind": "text", "text": "A".repeat(200_000)}]}]
        }}});
        let _ = t.taken("a2a.event", big, Cause::Task);
        // The budget full again, then all but 50 KiB of it taken.
        t.clock.advance(7200);
        let now = t.clock.now().unix_millis();
        let burst = 4 * 1024 * 1024;
        let left = 50 * 1024;
        let p = t.peer.as_str();
        let _ = t
            .sealer
            .bytes
            .take(p, true, burst - left, refusals::Drawn::Task, now);
        assert!(matches!(
            t.sealer
                .bytes
                .take(p, true, 3000, refusals::Drawn::Reaction, now),
            refusals::Budget::Send
        ));
        assert!(matches!(
            t.sealer.stale_key(&t.peer, &answer),
            Stale::SealedAgain(_)
        ));
        assert_eq!(copied_tasks(&t), ["t1"], "never refused");
        assert!(!matches!(
            t.sealer
                .bytes
                .take(p, true, 3000, refusals::Drawn::Reaction, now),
            refusals::Budget::Send
        ));
    }

    /// R1: a further key change allows a second copy; another answer
    /// refused under the same key does not.
    #[test]
    fn one_copy_per_task_per_key() {
        let t = T::new();
        let first = send_message_answer(&t, "t1");
        t.new_key();
        let _ = t.taken("a2a.event", done("t1"), Cause::Task);
        let Stale::SealedAgain(again) = t.sealer.stale_key(&t.peer, &first) else {
            panic!("sealed again")
        };
        assert_eq!(copied_tasks(&t), ["t1"]);
        t.sealer
            .wire
            .mark_taken(&again, t.clock.now(), true)
            .unwrap();
        let other = t.taken("a2a.response", task_answer("t1"), Cause::Own);
        t.new_key();
        assert!(matches!(
            t.sealer.stale_key(&t.peer, &again),
            Stale::SealedAgain(_)
        ));
        assert_eq!(copied_tasks(&t), ["t1", "t1"], "a new key: a second copy");
        assert!(matches!(
            t.sealer.stale_key(&t.peer, &other),
            Stale::SealedAgain(_)
        ));
        assert_eq!(copied_tasks(&t), ["t1", "t1"], "the same key: none");
    }

    /// F2: copies stop at the hourly byte ceiling: one over it is not
    /// sent, and what it would have taken is not counted.
    #[test]
    fn copies_stop_at_the_byte_ceiling() {
        let t = T::new();
        let n = 13;
        let answers: Vec<String> = (0..n)
            .map(|i| send_message_answer(&t, &format!("t{i}")))
            .collect();
        t.new_key();
        for i in 0..n {
            let big = json!({"a2a_version": "1.0", "event": {"task": {
                "id": format!("t{i}"), "contextId": "c", "status": {"state": "completed"},
                "artifacts": [{"artifactId": "a", "parts": [{"kind": "text", "text": "A".repeat(250_000)}]}]
            }}});
            let _ = t.taken("a2a.event", big, Cause::Task);
        }
        for a in &answers {
            assert!(matches!(
                t.sealer.stale_key(&t.peer, a),
                Stale::SealedAgain(_)
            ));
        }
        let copies: Vec<usize> = t
            .pending()
            .iter()
            .filter(|r| r.kind == "a2a.event")
            .map(|r| r.envelope.to_string().len())
            .collect();
        assert!(!copies.is_empty() && copies.len() < n, "{}", copies.len());
        let sent: usize = copies.iter().sum();
        assert!(sent <= COPY_BYTES);
        assert_eq!(
            t.sealer.copy_bytes.used(t.peer.as_str()),
            sent,
            "dropped ones not counted"
        );
    }

    /// F3/F4: a copy already made under this key takes no token from the
    /// budget for answers.
    #[test]
    fn a_copy_made_already_takes_no_token() {
        let t = T::new();
        let answer = send_message_answer(&t, "t1");
        t.new_key();
        let _ = t.taken("a2a.event", done("t1"), Cause::Task);
        assert!(matches!(
            t.sealer.stale_key(&t.peer, &answer),
            Stale::SealedAgain(_)
        ));
        let Latest::Kept(ev) = t
            .sealer
            .wire
            .latest_event_after(t.peer.as_str(), "t1", 0)
            .unwrap()
        else {
            panic!("kept")
        };
        let rec = t.sealer.peer(&t.peer).unwrap();
        assert_eq!(t.sealer.seal_copy(&rec, "t1", &ev, false), Ok(()));
        assert_eq!(drain(&t), 120, "no token taken");
    }
}
