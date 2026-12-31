//! Letting a device in on an invite link (Phase 2D, C13, #1414): the first
//! device that answers a live invite link is admitted with no action by the
//! owner, and gets exactly the grant at admission (grant.md § The grant at
//! admission, N6). Spec: invite.md § Steps 3 and 4, § Receiving a request,
//! § The owner's answer, § A second device, § Not admitted.
//!
//! - **Opened from a device not admitted: `invite.request` only.** The
//!   receive path opens it (and nothing else) from a sender with no pair
//!   while this computer keeps an invite record
//!   ([`batonly_core::pairing::invite::owner_provisional`]), commits its
//!   envelope to the seen set, and queues it here ([`PENDING`]) instead of
//!   the inbox, which serves only paired devices. A request from a device
//!   that is paired (the link's holder asking again) comes through the inbox
//!   and is queued the same way.
//! - **Judged, then settled.** Each queued request is judged against its
//!   record ([`invites::judge`], C8), then settled under the store's lock
//!   ([`invites::settle`]): what admission acts on is what the store decided
//!   there, never the judged answer alone, so a link spent, withdrawn or
//!   moved in between lets nobody in.
//! - **Admission, durable first** (invite.md § Steps, 4): the device is the
//!   link's holder (the settle); a device it replaces is removed completely
//!   (grant revoked, `pair.remove {reason: "replaced"}`, off the allowlist,
//!   its pin deleted); the new device is queued for `peers.allow` and its
//!   pin saved; the grant at admission is issued. Only then is
//!   `invite.accept` sealed, followed by the grant and the cards. (Issuing
//!   the grant seals its own `grant.issue` and cards ahead of the accept;
//!   the friend's side drops them, having no pair yet, and both go again
//!   after the accept.)
//! - **While sharing is paused** nothing is answered: requests wait and
//!   are judged when it is on again, if their link still lives (N5).
//! - **Not left half in.** A step that fails undoes what was done (the pin,
//!   the grant, the holder), and the request stays queued and is tried again
//!   a minute later while the link lives, at most [`MAX_TRIES`] times. The
//!   friend's side shows its one waiting sentence meanwhile (invite.md §
//!   Receiving on the friend's side, "Nothing comes back"); the owner gets
//!   one `invite.not_let_in` notice.
//! - **The owner's notices** (C14): `invite.joined` for a link's first
//!   holder; `invite.replaced` for every swap, naming only the device now
//!   in, with the cards the removal of the device pushed out stopped
//!   (`swap_stopped_slot`); `invite.refused` for a used link
//!   names the device that holds it, never the device that tried (N3).
//! - **Nothing the joiner sends widens anything.** The grant is built from
//!   the owner's switches and the defaults in [`admission_spec`] alone; the
//!   request's `kind` reaches only the owner's notice, as a closed list
//!   value, and nothing it carries is kept as a person's name (N15).
//!
//! Nothing here logs a link, its secret or its relay token: a log line names
//! the record's own random ID at most.

use std::collections::BTreeSet;

use batonly_core::grant::SkillPolicy;
use batonly_core::pairing::invite::DeclineReason;
use batonly_core::pairing::{PeerRecord, Role, SafetyCode};
use batonly_core::types::{DeviceId, Mode, Timestamp};
use batonly_relay_client::device_dir::StoredPeer;
use serde_json::{Map, Value};

use super::config::{GrantSpec, UnnamedSkills};
use super::{Cause, DaemonError, Shared};
use crate::invites::{self, Judged, Refused, Settled};

/// Meta key prefix: a pin an invite link made whose admission was
/// finished (the accept sealed after the pin and the grant), by device ID;
/// the value is the pin's `paired_at` (ms), so it names that pin only.
/// Kept for the pin's life, unlike the invite record, which goes 5 minutes
/// after its link ends; deleted when the pin is forgotten.
pub(super) const ADMITTED: &str = "invite_admitted/";

fn admitted_key(id: &DeviceId) -> String {
    format!("{ADMITTED}{id}")
}

/// Meta key prefix: an `invite.request` received and not answered yet, by
/// envelope ID ([`Pending`]).
const PENDING: &str = "invite_request/";
/// How long a request whose admission failed waits before it is tried
/// again.
const RETRY_MS: i64 = 60_000;
/// How many times a request is tried before it is given up (logged; the
/// friend's side sees the link run out).
pub(super) const MAX_TRIES: u32 = 10;

/// The grant at admission's lifetime: `friend_idle_end` (invite.md §
/// Values; Sam, 14 Dec 2026, Question S3: 90 days after the last card),
/// kept in one place, [`batonly_core::friends::IDLE_END_DAYS`]. Each card
/// taken moves the end forward (`grant_reissue`;
/// [`batonly_core::friends::REISSUE_BELOW_DAYS`] equals it).
pub const FRIEND_IDLE_END_DAYS: u64 = batonly_core::friends::IDLE_END_DAYS.unsigned_abs();
/// Its wall-clock cap per card (grant.md § The grant at admission).
pub const ADMISSION_WALL_CLOCK_S: u64 = 3600;
/// Its cards at once.
pub const ADMISSION_CONCURRENT: u64 = 2;
/// Its spend limit per card, US dollars (C16; Sam, 15 Dec 2026: US$0.50 per
/// card). It holds wherever the owner's key pays through the Mode 1 proxy
/// at a priced model (every Hermes friend, every OpenClaw copy), and a
/// friend's card there never runs without it
/// ([`batonly_proxy::Passthrough::friends`]). The one place the figure is
/// kept: screens that show it read it from here.
pub const ADMISSION_SPEND_USD: &str = "0.50";
/// "Something else" (plain questions) until the owner's switch is built
/// (C19, C44): on, Sam's default (N6: "'Something else' starts on").
pub const SOMETHING_ELSE_DEFAULT: SkillPolicy = SkillPolicy::Auto;

/// The grant at admission (grant.md § The grant at admission; N6), from
/// the owner's switches alone: `switched_on` (the skills the owner approved
/// for sharing, each a card) `auto`, every other skill refused, plain
/// questions by "Something else", Mode 1 only (only the owner pays), one
/// hour and [`ADMISSION_SPEND_USD`] per card, two at once, no daily limit,
/// and [`FRIEND_IDLE_END_DAYS`].
/// It is a new grant, never a revision of one issued meanwhile. Nothing of
/// the request is an input.
#[must_use]
pub fn admission_spec(switched_on: &BTreeSet<String>) -> GrantSpec {
    GrantSpec {
        skills: switched_on
            .iter()
            .map(|k| (k.clone(), SkillPolicy::Auto))
            .collect(),
        default_skill_policy: SkillPolicy::Never,
        plain_chat: Some(SOMETHING_ELSE_DEFAULT),
        modes: vec![Mode::BHosts.number()],
        wall_clock_s: Some(ADMISSION_WALL_CLOCK_S),
        spend_usd: Some(ADMISSION_SPEND_USD.to_owned()),
        concurrent_tasks: ADMISSION_CONCURRENT,
        expires_in_days: Some(FRIEND_IDLE_END_DAYS),
        // N24: a card waits a day in the owner's hand. The same value is
        // the friend's wait to answer the agent's question, as before.
        wait_s: crate::cards::CARD_APPROVAL_WAIT_S,
        expect_new: true,
        // A skill the owner did not switch on is not listed (N6): the
        // grant's `never` refuses it.
        unnamed_skills: UnnamedSkills::Unlisted,
        ..GrantSpec::default()
    }
}

/// A queued request ([`PENDING`]).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct Pending {
    /// The envelope's verified sender.
    from: String,
    /// The opened body, unread beyond its type.
    body: Map<String, Value>,
    /// Tries that failed, and when the next is due (ms).
    #[serde(default)]
    tries: u32,
    #[serde(default)]
    next_try: i64,
    /// The owner was told it could not be let in (once per request).
    #[serde(default)]
    noticed: bool,
}

/// How a device got in, for the owner's notice.
#[derive(Debug, Clone, Copy)]
enum Joined {
    /// It is the link's first holder (`invite.joined`).
    First,
    /// It took the link from the device that held it, which was removed
    /// (`invite.replaced`). `out_passed`: the cards its removal stopped
    /// ([`Shared::swap_stopped_slot`]).
    TookTheLink { out_passed: Option<u64> },
}

/// How one try ended.
enum Tried {
    /// Answered, or dropped for good: the row goes.
    Done,
    /// Not let in for now: everything was undone, try again later. The
    /// code is the owner's notice's.
    Again(&'static str),
    /// As [`Tried::Again`], waiting on something the owner fixes (C17:
    /// free disk for the copy): tried every minute while the link lives,
    /// not counted against [`MAX_TRIES`].
    Wait(&'static str),
}

/// Why an admission could not be finished (`invite.not_let_in`'s
/// `reason`).
mod why {
    /// The device it replaces could not be removed.
    pub const REPLACE: &str = "replace_failed";
    /// Its pin could not be saved.
    pub const PIN: &str = "pin_failed";
    /// The grant at admission was refused or could not be issued.
    pub const GRANT: &str = "grant_failed";
    /// The answer could not be sealed.
    pub const SEND: &str = "send_failed";
    /// The invite record could not be read or written.
    pub const STORE: &str = "store_failed";
}

impl Shared {
    /// Receiving: queue an `invite.request` opened from `from` (the
    /// envelope's verified sender) for [`Self::spawn_invite_admissions`].
    /// Durable when this returns; the same envelope delivered again is the
    /// same row.
    ///
    /// # Errors
    ///
    /// The store: the envelope must not be acked.
    pub(super) fn queue_invite_request(
        &self,
        envelope_id: &str,
        from: &DeviceId,
        body: &Map<String, Value>,
    ) -> Result<(), DaemonError> {
        let row = Pending {
            from: from.as_str().to_owned(),
            body: body.clone(),
            tries: 0,
            next_try: 0,
            noticed: false,
        };
        let text = serde_json::to_string(&row).map_err(|e| DaemonError::Peer(e.to_string()))?;
        self.sealer
            .wire
            .set_meta(&format!("{PENDING}{envelope_id}"), &text)?;
        Ok(())
    }

    /// Whether this computer keeps an invite record a request could be
    /// answered on (until `clock_slack` past its link's end): only then is
    /// `invite.request` opened from a device not admitted.
    pub(super) fn holds_invites(&self, now: Timestamp) -> bool {
        self.invites
            .store()
            .records()
            .is_ok_and(|rs| rs.iter().any(|r| !r.due_for_deletion(now)))
    }

    /// One pass over the queued requests on its own task, unless one is
    /// running: from the ticker, so a request is answered within a tick.
    pub(super) fn spawn_invite_admissions(self: &std::sync::Arc<Self>) {
        if self
            .invite_inflight
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        let me = std::sync::Arc::clone(self);
        tokio::spawn(async move {
            me.invite_admissions().await;
            me.invite_inflight
                .store(false, std::sync::atomic::Ordering::SeqCst);
        });
    }

    /// Answer every queued request that is due, one at a time, oldest
    /// envelope first. While sharing is paused nothing is answered: the
    /// requests wait, neither admitted nor declined, and are judged when
    /// sharing is on again if their link still lives (invite.md § Steps,
    /// 3; N5).
    pub(super) async fn invite_admissions(&self) {
        let _one = self.invite_admit.lock().await;
        // A removal whose withdrawal could not be written is tried again
        // first (if it fails again, row 4 still answers an admitted holder
        // with no pin `removed`).
        self.retry_link_withdrawals();
        // Admissions a crash cut short on links that ended meanwhile.
        self.end_unfinished_admissions().await;
        if self.orch.sharing_paused().is_some() {
            return;
        }
        let Ok(rows) = self.sealer.wire.meta_prefixed(PENDING) else {
            return;
        };
        let now_ms = self.now().unix_millis();
        for (key, text) in rows {
            let Ok(mut row) = serde_json::from_str::<Pending>(&text) else {
                let _ = self.sealer.wire.delete_meta(&key);
                continue;
            };
            if row.next_try > now_ms {
                continue;
            }
            let Ok(from) = row.from.parse::<DeviceId>() else {
                let _ = self.sealer.wire.delete_meta(&key);
                continue;
            };
            let tried = self.invite_try(&from, &row.body).await;
            match tried {
                Tried::Done => {
                    let _ = self.sealer.wire.delete_meta_if(&key, &text);
                }
                Tried::Again(reason) | Tried::Wait(reason) => {
                    if matches!(tried, Tried::Again(_)) {
                        row.tries += 1;
                    }
                    row.next_try = self.now().unix_millis().saturating_add(RETRY_MS);
                    let token_record = self.record_of(&row.body);
                    if !row.noticed {
                        row.noticed = true;
                        self.events
                            .invite_not_let_in(token_record.as_deref(), reason);
                    }
                    if row.tries >= MAX_TRIES {
                        batonly_core::elog!(
                            "batonly-connector: invite: a device could not be let in after {MAX_TRIES} tries ({reason}); its request is dropped"
                        );
                        let _ = self.sealer.wire.delete_meta_if(&key, &text);
                    } else if let Ok(t) = serde_json::to_string(&row) {
                        let _ = self.sealer.wire.set_meta(&key, &t);
                    }
                }
            }
        }
    }

    /// C17's "Check again": the requests waiting on invite link `invite`
    /// are tried at the next pass. How many there were.
    pub(super) fn invite_try_now(&self, invite: &str) -> usize {
        let Ok(rows) = self.sealer.wire.meta_prefixed(PENDING) else {
            return 0;
        };
        let mut n = 0;
        for (key, text) in rows {
            let Ok(mut row) = serde_json::from_str::<Pending>(&text) else {
                continue;
            };
            if self.record_of(&row.body).as_deref() != Some(invite) {
                continue;
            }
            n += 1;
            row.next_try = 0;
            if let Ok(t) = serde_json::to_string(&row)
                && self
                    .sealer
                    .wire
                    .delete_meta_if(&key, &text)
                    .unwrap_or(false)
            {
                let _ = self.sealer.wire.set_meta(&key, &t);
            }
        }
        n
    }

    /// The record ID a request's token names, for the owner's notices.
    fn record_of(&self, body: &Map<String, Value>) -> Option<String> {
        let token = body.get("token").and_then(Value::as_str)?;
        Some(self.invites.store().find_by_token(token).ok()??.id)
    }

    /// Whether admitting `from` on a link held by `holder` would give the
    /// shared agent to a second person while it serves one at a time (row
    /// 6, C17): another requester than these two holds a live grant on it.
    fn invite_agent_busy(&self, from: &DeviceId, holder: Option<&DeviceId>) -> bool {
        if self.multiple_requesters {
            return false;
        }
        let Ok(grants) =
            super::peers::sharing_grants(self.orch.store(), &self.sealer.wire, self.now())
        else {
            // Can't tell: say busy, which spends nothing and is asked again.
            return true;
        };
        let agents: Vec<&str> = self
            .agents
            .iter()
            .map(|a| a.id.as_str())
            .filter(|a| self.copies.as_ref().is_none_or(|c| !c.serves_agent(a)))
            .collect();
        !grants.conflicts(from, &agents, holder).is_empty()
    }

    /// One try at answering a request from `from`.
    async fn invite_try(&self, from: &DeviceId, body: &Map<String, Value>) -> Tried {
        let now = self.now();
        let store = self.invites.store().clone();
        // C15: while the six-word check is on, no link lets anyone new in.
        // Its turn-on withdrew every link; a withdrawal that failed part way
        // is finished here, before any request is judged, so the request is
        // answered as on a withdrawn link (its holder is accepted again).
        // Nobody is let in until that is done.
        let (six_words, why) = store.six_words();
        if let Some(why) = why {
            batonly_core::elog!("batonly-connector: invite links: {why}; taken as on");
        }
        if six_words && let Err(e) = store.withdraw_all(invites::Withdrawal::LinkOnly, now) {
            batonly_core::elog!("batonly-connector: invite links: {e}");
            return Tried::Again(why::STORE);
        }
        if six_words {
            self.want_invite_closes();
        }
        let holder = body
            .get("token")
            .and_then(Value::as_str)
            .and_then(|t| store.find_by_token(t).ok().flatten())
            .and_then(|r| r.holder);
        let busy = self.invite_agent_busy(from, holder.as_ref());
        let data_dir = self.data_dir.clone();
        let judged = invites::judge(
            &store,
            from,
            body,
            |_| super::pair_invite::already_paired(&data_dir, from),
            busy,
            now,
        );
        let judged = match judged {
            Ok(j) => j,
            Err(Refused::Check(r)) => {
                batonly_core::elog!(
                    "batonly-connector: dropped an invite.request from {from}: {}",
                    r.code().unwrap_or("malformed")
                );
                return Tried::Done;
            }
            Err(Refused::Store(e)) => {
                batonly_core::elog!("batonly-connector: invite links: {e}");
                return Tried::Again(why::STORE);
            }
        };
        let settled = match invites::settle(&store, &judged, now, busy) {
            Ok(s) => s,
            Err(invites::StoreError::NotFound) => return Tried::Done,
            Err(e) => {
                batonly_core::elog!("batonly-connector: invite links: {e}");
                return Tried::Again(why::STORE);
            }
        };
        match settled {
            Settled::Decline(reason) => {
                self.invite_decline(&judged, reason);
                Tried::Done
            }
            Settled::Changed => {
                batonly_core::elog!(
                    "batonly-connector: invite link {} changed while a request from {from} was judged; nobody was let in",
                    judged.record.id
                );
                Tried::Done
            }
            Settled::AcceptAgain => self.invite_accept_again(&judged).await,
            Settled::Admitted { out } => self.invite_admit(&judged, out).await,
        }
    }

    /// Answer `invite.decline {reason}` to the request's device, sealed to
    /// the key its request carried (it is not paired). The owner is told of
    /// a refusal that is not the device's own business (rows 5 and 6).
    fn invite_decline(&self, j: &Judged, reason: DeclineReason) {
        let rec = joiner_record(j, &j.record.relay, self.now());
        let body = j.request.decline(reason).to_body();
        if let Err(e) = self
            .sealer
            .send_to(&rec, None, "invite.decline", body, Cause::Own)
        {
            batonly_core::elog!(
                "batonly-connector: invite.decline to {} not sent: {}",
                j.request.joiner,
                super::send_error_text(&e)
            );
        }
        match reason {
            // The notice names the device that holds the link, which is
            // what "Remove" acts on; the device that tried is not named
            // (N3). Read again: the settle saw the record after the judge.
            DeclineReason::LinkUsed => {
                let now = self.invites.store().get(&j.record.id).ok();
                let r = now.as_ref().unwrap_or(&j.record);
                // A holder removed meanwhile is not named, nor its kind:
                // "Remove" has nothing left to act on.
                let named = !r.holder_removed;
                let holder = r.holder.as_ref().filter(|_| named).map(DeviceId::as_str);
                let kind = r.holder_kind.filter(|_| named);
                self.events
                    .invite_refused(&j.record.id, reason.as_str(), kind, holder);
                let holder = r.holder.as_ref().filter(|_| named);
                self.notice_link_used(&j.record.id, holder, kind);
            }
            DeclineReason::AgentBusy => {
                self.events.invite_refused(
                    &j.record.id,
                    reason.as_str(),
                    Some(j.request.kind),
                    None,
                );
                // C17: the owner's notice, with the one way forward, naming
                // who the agent is lent to.
                let to = self.lent_to(&j.request.joiner, j.record.holder.as_ref());
                self.notice_lent(&j.record.id, j.request.kind, to);
            }
            _ => {}
        }
    }

    /// Row 4: the holder asks again. A holder whose admission was finished
    /// ([`invites::InviteRecord::holder_admitted`]) gets an `invite.accept`
    /// over this request's transcript, then its current grant and cards,
    /// nothing changing; if it has no pin or no live grant any more, the
    /// owner removed or revoked it: its link is withdrawn and it is answered
    /// `removed`, never granted again (Randy's review of C13). A holder
    /// whose admission a crash or a failure cut short has it finished.
    async fn invite_accept_again(&self, j: &Judged) -> Tried {
        let peer = &j.request.joiner;
        let store = self.invites.store().clone();
        let admitted = match store.get(&j.record.id) {
            Ok(r) => r.holder.as_ref() == Some(peer) && r.holder_admitted,
            Err(invites::StoreError::NotFound) => return Tried::Done,
            Err(e) => {
                batonly_core::elog!("batonly-connector: invite links: {e}");
                return Tried::Again(why::STORE);
            }
        };
        let granted = match self.holds_live_grant(peer) {
            Ok(g) => g,
            // Can't tell: never "revoked" on a read error.
            Err(e) => {
                batonly_core::elog!("batonly-connector: {peer}'s grant: {e}");
                return Tried::Again(why::STORE);
            }
        };
        let served = self.sealer.peer(peer).is_some() && granted;
        match (admitted, served) {
            (true, true) => self.send_accept(j),
            (true, false) => {
                if let Err(e) = store.withdraw(&j.record.id, invites::Withdrawal::HolderRemoved) {
                    batonly_core::elog!("batonly-connector: invite links: {e}");
                    return Tried::Again(why::STORE);
                }
                batonly_core::elog!(
                    "batonly-connector: {peer} asked again on invite link {} after its access ended; answered removed",
                    j.record.id
                );
                self.invite_decline(j, DeclineReason::Removed);
                Tried::Done
            }
            (false, _) => self.finish_admission(j, Joined::First).await,
        }
    }

    /// Whether `peer` holds a live grant. One this computer issued under an
    /// earlier device identity is not live (C17): an admission issues a
    /// new grant from the link's terms, never sends that one again.
    fn holds_live_grant(&self, peer: &DeviceId) -> Result<bool, DaemonError> {
        Ok(self.grant_for(peer)?.is_some_and(|g| {
            g.status == batonly_core::grant::GrantStatus::Active && !self.of_old_identity(&g)
        }))
    }

    /// Whether `j`'s device still holds its link, read again under the
    /// store's lock: a revoke or a removal that ran during the admission
    /// (they do not wait for it) withdraws the link, and the admission then
    /// stops before the grant and before the accept.
    fn still_holds(&self, j: &Judged) -> Result<bool, invites::StoreError> {
        let r = self.invites.store().get(&j.record.id)?;
        Ok(r.holder.as_ref() == Some(&j.request.joiner)
            && matches!(r.state, invites::State::Held | invites::State::Spent))
    }

    /// The admission stops because the device's link was withdrawn while it
    /// ran: what was done for it is undone, and nothing is answered.
    async fn stop_admission(&self, j: &Judged) -> Tried {
        batonly_core::elog!(
            "batonly-connector: invite link {} was ended while {} was being let in; it is not let in",
            j.record.id,
            j.request.joiner
        );
        if self.sealer.peer(&j.request.joiner).is_some()
            && let Err(e) = self.unpair_undone(&j.request.joiner).await
        {
            batonly_core::elog!("batonly-connector: {e}");
        }
        Tried::Done
    }

    /// Seal `invite.accept` for `j` to its pinned device, then its grant and
    /// cards.
    fn send_accept(&self, j: &Judged) -> Tried {
        let peer = &j.request.joiner;
        let accepted = j
            .request
            .accept(&j.link, &j.record.enc_key, Vec::new())
            .map_err(|e| e.to_string())
            .and_then(|a| {
                let rec = self
                    .sealer
                    .peer(peer)
                    .ok_or_else(|| "its pin is gone".to_owned())?;
                self.sealer
                    .send_to(&rec, None, "invite.accept", a.to_body(), Cause::Own)
                    .map_err(|e| super::send_error_text(&e))
            });
        if let Err(e) = accepted {
            batonly_core::elog!("batonly-connector: invite.accept to {peer} not sent: {e}");
            return Tried::Again(why::SEND);
        }
        self.send_grant_and_cards(peer);
        Tried::Done
    }

    /// The current grant (`grant.issue`) and the cards to `peer`, after an
    /// accept. A failure is logged: `peer` can ask with `card.list`.
    fn send_grant_and_cards(&self, peer: &DeviceId) {
        match self.grant_for(peer) {
            Ok(Some(g)) if g.status == batonly_core::grant::GrantStatus::Active => {
                let mut body = Map::new();
                body.insert("grant".into(), g.to_value());
                if let Err(e) = self
                    .sealer
                    .send(peer, None, "grant.issue", body, Cause::Own)
                {
                    batonly_core::elog!(
                        "batonly-connector: grant.issue to {peer} not sent: {}",
                        super::send_error_text(&e)
                    );
                }
                if let Err(e) = self.send_cards(peer, Cause::Own, &[]) {
                    batonly_core::elog!("batonly-connector: cards for {peer}: {e}");
                }
            }
            Ok(_) => batonly_core::elog!("batonly-connector: {peer} holds no live grant to send"),
            Err(e) => batonly_core::elog!("batonly-connector: {peer}'s grant: {e}"),
        }
    }

    /// Rows 7 and 8, after the settle made `j`'s device the link's holder:
    /// the rest of invite.md § Steps, 4, in its order.
    async fn invite_admit(&self, j: &Judged, out: Option<DeviceId>) -> Tried {
        // Row 8: the device it replaces goes completely first. The cards
        // its removal stopped are what that removal's revocation canceled
        // (the removal then erases the ended tasks, so they are not read
        // from the store), for the owner's notice.
        let mut joined = Joined::First;
        if let Some(out) = &out {
            let live = self.holds_live_grant(out);
            self.swap_stopped_slot(out, true);
            let removed = self.unpair_replaced(out).await;
            let stopped = self.swap_stopped_slot(out, false);
            match removed {
                Ok(u)
                    if u.outcome != super::peers::UnpairOutcome::PairedAgain
                        && self.sealer.peer(out).is_none() => {}
                Ok(_) | Err(_) => {
                    batonly_core::elog!(
                        "batonly-connector: {out} could not be removed for the device that took its invite link"
                    );
                    return Tried::Again(self.undo_admission_of(j, why::REPLACE, false).await);
                }
            }
            joined = Joined::TookTheLink {
                out_passed: match live {
                    // No live grant: nothing of it could be running.
                    Ok(false) => Some(0),
                    Ok(true) | Err(_) => stopped,
                },
            };
        }
        self.finish_admission(j, joined).await
    }

    /// The cards the revocation of `peer`'s removal stopped, for a swap:
    /// with `open`, an empty slot is made that the revocation fills in
    /// (`Shared::revoke_or_retry`); without, the slot is taken out and
    /// returned: `None` when no revocation by this removal reported its
    /// count (one that an earlier call started, or that failed and is
    /// retried).
    pub(super) fn swap_stopped_slot(&self, peer: &DeviceId, open: bool) -> Option<u64> {
        let mut slots = self
            .swap_stopped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if open {
            slots.insert(peer.clone(), None);
            None
        } else {
            slots.remove(peer).flatten()
        }
    }

    /// The steps of an admission after the holder (and the swap): the pin
    /// (with `peers.allow` queued), the grant at admission, then the accept,
    /// the grant and the cards, the record marked admitted, and the owner's
    /// notice. A step already done (by a try a crash or a failure cut short)
    /// is not done again. `how`: whether the device took the link from
    /// another (the notice says so); a try that finishes an admission a
    /// crash cut short no longer knows, and raises `invite.joined`, which is
    /// true of the device now in.
    async fn finish_admission(&self, j: &Judged, how: Joined) -> Tried {
        let joiner = j.request.joiner.clone();
        if self.sealer.peer(&joiner).is_none()
            && let Err(e) = self.pin_invited(j)
        {
            batonly_core::elog!("batonly-connector: {joiner}'s pin was not saved: {e}");
            return Tried::Again(self.undo_admission_of(j, why::PIN, false).await);
        }
        // The grant at admission. Its own `grant.issue` and cards go before
        // the accept; the friend's side drops what comes before its pair is
        // saved (invite.md § Receiving on the friend's side), and both are
        // sent again after the accept.
        match self.still_holds(j) {
            Ok(true) => {}
            Ok(false) => return self.stop_admission(j).await,
            Err(e) => {
                batonly_core::elog!("batonly-connector: invite links: {e}");
                return Tried::Again(self.undo_admission_of(j, why::STORE, true).await);
            }
        }
        let granted = match self.holds_live_grant(&joiner) {
            Ok(g) => g,
            Err(e) => {
                batonly_core::elog!("batonly-connector: {joiner}'s grant: {e}");
                return Tried::Again(self.undo_admission_of(j, why::STORE, true).await);
            }
        };
        if !granted {
            let (switched_on, unreadable) =
                super::pair_invite::approved_skills(&self.data_dir, &self.agents, &[]);
            for (agent, e) in unreadable {
                batonly_core::elog!(
                    "batonly-connector: the skills switched on for agent {agent} can't be read ({e}); none is offered"
                );
            }
            if let Err(e) = self
                .issue_at_admission(&joiner, &admission_spec(&switched_on))
                .await
            {
                batonly_core::elog!(
                    "batonly-connector: the grant for {joiner} was not issued: {e}"
                );
                // C17: too little free disk for a copy; the friend waits
                // to get in while the link lives, and the owner is told.
                if super::one_friend::is_disk_low(&e) {
                    let need = super::one_friend::disk_needed_mb(&e);
                    self.notice_disk_low(&j.record.id, j.request.kind, need);
                    return Tried::Wait(self.undo_admission_of(j, why::GRANT, true).await);
                }
                return Tried::Again(self.undo_admission_of(j, why::GRANT, true).await);
            }
        }
        // Only now is the device told, if its link is still its.
        match self.still_holds(j) {
            Ok(true) => {}
            Ok(false) => return self.stop_admission(j).await,
            Err(e) => {
                batonly_core::elog!("batonly-connector: invite links: {e}");
                return Tried::Again(self.undo_admission_of(j, why::STORE, true).await);
            }
        }
        if let Tried::Again(reason) = self.send_accept(j) {
            return Tried::Again(self.undo_admission_of(j, reason, true).await);
        }
        // The owner's notice (C49) before the mark: a stop between the two
        // finds the admission not finished, and the next try finds the
        // notice naming this device and raises no second one. An admission
        // undone takes it away with the pin.
        let kind = j.request.kind;
        let joining = match how {
            Joined::First => super::owner_notices::Joining::First,
            Joined::TookTheLink { out_passed } => {
                super::owner_notices::Joining::TookTheLink { out_passed }
            }
        };
        self.notice_joined(&j.record.id, kind, &joiner, joining);
        // From here, a holder with no pin or no grant was removed or
        // revoked, never cut short. A write that fails is tried again (the
        // next try finds every step done and only sends the accept again).
        if let Err(e) = invites::mark_admitted(self.invites.store(), &j.record.id, &joiner) {
            batonly_core::elog!("batonly-connector: invite links: {e}");
            return Tried::Again(why::STORE);
        }
        match how {
            Joined::First => {
                batonly_core::elog!(
                    "batonly-connector: a device ({}) joined on invite link {}",
                    kind.as_str(),
                    j.record.id
                );
                self.events
                    .invite_joined(&j.record.id, kind, joiner.as_str());
            }
            Joined::TookTheLink { out_passed } => {
                batonly_core::elog!(
                    "batonly-connector: a device ({}) joined on invite link {}, in place of the device that held it",
                    kind.as_str(),
                    j.record.id
                );
                self.events
                    .invite_replaced(&j.record.id, kind, joiner.as_str(), out_passed);
            }
        }
        // Last, after the owner's notice: the pin-side note. Without it the
        // sweep keeps the record and the cleanup writes it from the mark
        // ([`Self::end_unfinished_admissions`]); a crash before the mark
        // leaves neither, and the device is undone once its link ends.
        let noted = self
            .sealer
            .peer(&joiner)
            .is_some_and(|p| self.note_admitted(&p));
        if !noted {
            batonly_core::elog!(
                "batonly-connector: {joiner}'s admission could not be noted yet; the next pass notes it"
            );
        }
        Tried::Done
    }

    /// Undo an admission of `j`'s device that could not be finished, so it
    /// is not left half in; returns `reason`. With `unpin`, first the device
    /// is unpaired (its grant revoked, its pin deleted, off the allowlist),
    /// keeping its link; then the link is put back: to the device it
    /// replaced when that one is still in (its removal failed), else open.
    /// A step that fails stops the undo where it is, with the link still
    /// the device's, so the next try finishes the admission instead (row 4)
    /// and a crash between the two steps leaves nobody half in for long:
    /// [`Self::end_unfinished_admissions`] ends it if the link ends first.
    async fn undo_admission_of(
        &self,
        j: &Judged,
        reason: &'static str,
        unpin: bool,
    ) -> &'static str {
        let joiner = &j.request.joiner;
        if unpin && let Err(e) = self.unpair_undone(joiner).await {
            batonly_core::elog!(
                "batonly-connector: undoing {joiner}'s admission: {e}; it is finished on the next try"
            );
            return reason;
        }
        let before_still_in = j
            .record
            .holder
            .as_ref()
            .filter(|h| *h != joiner)
            .is_some_and(|h| self.sealer.peer(h).is_some());
        let back_to = before_still_in.then_some(&j.record);
        if let Err(e) = invites::undo_admission(self.invites.store(), &j.record.id, joiner, back_to)
        {
            batonly_core::elog!(
                "batonly-connector: invite links: {e}; the admission is finished on the next try"
            );
        }
        reason
    }

    /// Whether `r` names a holder whose pin an invite link made (never
    /// checked with six words) and that carries no note of a finished
    /// admission yet: the sweep keeps such a record, past its keeping time,
    /// until [`Self::end_unfinished_admissions`] has read it (and noted the
    /// pin, or undone it).
    pub(super) fn admission_unfinished(&self, r: &invites::InviteRecord) -> bool {
        // Whatever the record says: until the pin carries its note, the
        // record's mark is what tells a finished admission from one a crash
        // cut short, so it stays for the cleanup to read.
        r.holder.as_ref().is_some_and(|holder| {
            self.sealer
                .peer(holder)
                .is_some_and(|p| self.link_pin_unfinished(&p))
        })
    }

    /// Whether `p` is a pin an invite link made whose admission is not
    /// recorded as finished on the pin's side ([`ADMITTED`], written after
    /// the record's mark and kept for the pin's life). A card passed is not
    /// a finished admission: the grant goes out ahead of the accept, so a
    /// device whose accept never went could still send one.
    pub(super) fn link_pin_unfinished(&self, p: &PeerRecord) -> bool {
        p.joined_by_link
            && !p.safety_code_verified
            && self
                .sealer
                .wire
                .meta(&admitted_key(&p.device_id))
                .ok()
                .flatten()
                .is_none_or(|v| v != p.paired_at.unix_millis().to_string())
    }

    /// End admissions a crash or a failure cut short (Randy's review of
    /// C13), so nobody stays in with a grant and no accept. Keyed off the
    /// pins, not only the invite records, so a record that is gone never
    /// leaves a device in: every pin an invite link made whose admission is
    /// not recorded as finished ([`ADMITTED`]) is unpaired, with its grant,
    /// unless an invite record marks it admitted (then the note is written)
    /// or a link that still lives names it as holder (its request is tried
    /// again, or it asks again). A card passed does not count: the grant
    /// goes out ahead of the accept. Fails closed: a device whose accept
    /// went but whose mark a crash prevented is removed once its link ends.
    async fn end_unfinished_admissions(&self) {
        let now = self.now();
        let pins: Vec<PeerRecord> = self
            .sealer
            .peer_ids()
            .into_iter()
            .filter_map(|id| self.sealer.peer(&id))
            .filter(|p| self.link_pin_unfinished(p))
            .collect();
        for p in pins {
            let id = &p.device_id;
            // Read the record and write the note under the folder's lock: a
            // pass that read records before checking pins could write the
            // note from a mark changed or withdrawn meanwhile.
            let Ok((finished, in_progress)) = self.invites.store().with_records(|records| {
                let named: Vec<&invites::InviteRecord> = records
                    .iter()
                    .filter(|r| r.holder.as_ref() == Some(id) && !r.holder_removed)
                    .collect();
                if named.iter().any(|r| r.holder_admitted) {
                    // Finished before the pin's note existed, or the
                    // note was not written: write it now.
                    self.note_admitted(&p);
                    return (true, false);
                }
                let in_progress = named.iter().any(|r| {
                    r.live_at(now)
                        && matches!(r.state, invites::State::Held | invites::State::Spent)
                });
                (false, in_progress)
            }) else {
                // Can't tell what is in progress: undo nothing this pass.
                return;
            };
            if finished || in_progress {
                continue;
            }
            batonly_core::elog!(
                "batonly-connector: {id} was let in by an invite link whose admission was never finished, and the link has ended; removing it"
            );
            // Read again: an earlier unpairing in this pass awaited, and the
            // pin may have been checked or noted meanwhile.
            if !self
                .sealer
                .peer(id)
                .is_some_and(|now| now.paired_at == p.paired_at && self.link_pin_unfinished(&now))
            {
                continue;
            }
            if let Err(e) = self.unpair_undone(id).await {
                batonly_core::elog!("batonly-connector: {e}");
            }
        }
    }

    /// Note on the pin's side that `p`'s admission was finished
    /// ([`ADMITTED`]).
    fn note_admitted(&self, p: &PeerRecord) -> bool {
        self.sealer
            .wire
            .set_meta(
                &admitted_key(&p.device_id),
                &p.paired_at.unix_millis().to_string(),
            )
            .is_ok()
    }

    /// Queue `peers.allow` for the device `j` admits and save its pin,
    /// loaded at once.
    fn pin_invited(&self, j: &Judged) -> Result<(), DaemonError> {
        let now = self.now();
        let stored = StoredPeer {
            record: joiner_record(j, &j.record.relay, now),
            last_seq_sent: 0,
            last_seq_received: 0,
            seen: Vec::new(),
            peer_paired_at_ms: None,
        };
        self.admit_invited_pin(&stored)
    }

    /// A card from `peer` (an `a2a.request` with `SendMessage`, committed):
    /// every invite link it holds is spent from now on (invite.md § What
    /// counts as passing a card).
    pub(super) fn invite_card_passed(&self, peer: &DeviceId) {
        match self.invites.store().card_passed_by(peer) {
            Ok(0) => {}
            Ok(_) => batonly_core::elog!(
                "batonly-connector: {peer} passed its first card: its invite link lets nobody else in"
            ),
            Err(e) => batonly_core::elog!("batonly-connector: invite links: {e}"),
        }
    }
}

/// The pin of the device `j` admits, at `now`: its verified statement, no
/// name (N15: a person's name is only what the owner types), the link's
/// relay, and no safety code: nobody compared words, and the owner's
/// consent is the link itself (N1). It is marked `joined_by_link`, never
/// as checked (`safety_code_verified` false, no check time): the serving
/// gate takes either (`PeerRecord::may_be_served`). The words field holds
/// zeros and is never shown.
fn joiner_record(j: &Judged, relay: &str, now: Timestamp) -> PeerRecord {
    PeerRecord {
        device_id: j.request.joiner.clone(),
        name: None,
        enc_key: j.request.enc_key.clone(),
        relay: relay.to_owned(),
        versions: j.request.versions.clone(),
        features: j.request.features.clone(),
        paired_at: now,
        safety_code: SafetyCode::from_hash(&[0; 64]),
        safety_code_verified: false,
        safety_code_version: 2,
        safety_code_verified_at: None,
        role: Role::Inviter,
        own_device: false,
        joined_by_link: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// N6: the grant at admission is built from the owner's switches and
    /// these defaults only.
    #[test]
    fn the_grant_at_admission_is_n6() {
        let on: BTreeSet<String> = ["summarise".to_owned()].into();
        let s = admission_spec(&on);
        assert_eq!(s.skills.get("summarise"), Some(&SkillPolicy::Auto));
        assert_eq!(s.skills.len(), 1);
        assert_eq!(s.default_skill_policy, SkillPolicy::Never);
        assert_eq!(s.wait_s, crate::cards::CARD_APPROVAL_WAIT_S);
        assert_eq!(s.plain_chat, Some(SkillPolicy::Auto));
        // Only the owner pays.
        assert_eq!(s.modes, vec![1]);
        assert_eq!(s.wall_clock_s, Some(3600));
        assert_eq!(s.concurrent_tasks, 2);
        assert_eq!(s.expires_in_days, Some(90));
        assert!(s.expect_new);
        assert_eq!(s.unnamed_skills, UnnamedSkills::Unlisted);
        // A spend limit per card (C16): the constant, never a figure here.
        assert_eq!(s.spend_usd.as_deref(), Some(ADMISSION_SPEND_USD));
        assert!(s.turns.is_none());
        assert!(s.agents.is_empty() && s.starter.is_none());
        // Nothing switched on: no skill, plain questions only.
        assert!(admission_spec(&BTreeSet::new()).skills.is_empty());
    }
}
