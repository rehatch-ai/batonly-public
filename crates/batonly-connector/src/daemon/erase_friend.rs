//! The erase of one friend's words at each exit (C16, #1417; Sam, 15 Dec
//! 2026): **Remove** (the owner unpairs the friend, `unpair_by_user`),
//! **"Forget this browser"** (the friend's device sends `pair.remove`, which
//! unpairs it the same way) and **the end of access** (the friend's grant at
//! admission runs out, [`super::invite_admit::FRIEND_IDLE_END_DAYS`]). All
//! three run [`Shared::erase_friend`], for every friend: one with a copy of
//! their own and the first OpenClaw friend, who has none.
//!
//! What goes, by the friend's grants (never by device ID or time, so no other
//! friend is touched, [`crate::store::FriendErase`]):
//!
//! - the task store: the friend's tasks with their messages, results, files,
//!   status messages, events, queued messages, contexts and starter units (a
//!   task still running goes about a minute after it ends);
//! - the wire store: the sealed envelopes of those tasks (at an unpair when
//!   the pin is forgotten, `forget_peer`; at the end of access here), and the
//!   card sentence records of the friend's grants;
//! - the blob store: the files those tasks referenced (their attachments and
//!   result files, the local copy first);
//! - the runtime: the friend's own sessions in the shared agent
//!   ([`crate::runtime::RuntimeAdapter::erase_friend_sessions`]); a friend's
//!   copy is purged at once (at an unpair by the copies' unpair, at the end of
//!   access here), not kept `after_expiry_days`; the card of a friend let in
//!   by a link says so ([`LINK_FRIEND_AFTER_EXPIRY_DAYS`]).
//! - the boxed runtime: the friend's box task history and run folder (task
//!   records, results and work folders) through [`crate::daemon::box_tasks::BoxTasks::erase_friend`],
//!   and their per-task settings folders under `box-sessions/<agent>/<friend_id>`
//!   for both supported agents; an active task is stopped and waited for
//!   before anything is removed. Owner-level box data (sharing sign-in,
//!   switched-on skills and probe reports) stays.
//!
//! The runtime's part is noted first ([`ERASE_SESSIONS`]) and done by the
//! expiry pass, which retries it until it works: an unpair holds `grant_ops`
//! and does not wait on the runtime. The boxed task and session part is tried
//! at once here too, and left in the same note for retry if it cannot finish.
//!
//! Not an exit: a revoke (`batonly grant revoke`) keeps the friend's cards for
//! the 30 days (O17), a key rotation moves the friend to their new key, and
//! B's erase of its relay data (#561) keeps local history. An own device is
//! not a friend.

use std::time::Duration;

use batonly_core::grant::GrantStatus;
use batonly_core::types::{DeviceId, Timestamp, Uuid7};
use serde::{Deserialize, Serialize};

use super::Shared;

/// Wire-meta prefix: the runtime sessions of a friend whose words were
/// erased and that the runtime has not deleted yet, by device ID
/// ([`Pending`]).
pub(super) const ERASE_SESSIONS: &str = "friend_erase_sessions/";

/// The days a friend let in by an invite link keeps their copy after
/// their access ends, as their card says (`retention.after_expiry_days`):
/// none, since the end of access erases it (Steerer, 15 Dec 2026). Other
/// friends' cards keep `[instances] retain_after_expiry_days`.
pub(super) const LINK_FRIEND_AFTER_EXPIRY_DAYS: u32 = 0;

/// How long the friend's files are waited for at the relay, all together
/// (each local copy is deleted before the relay is asked; what is left when
/// the wait runs out goes with the blob sweep and the relay's expiry). An
/// unpair holds `grant_ops` meanwhile.
const BLOB_WAIT: Duration = Duration::from_secs(10);

/// How long the runtime is given for one friend's sessions in a pass.
const SESSIONS_WAIT: Duration = Duration::from_secs(30);

/// The longest wait before a failed session erase is tried again, ms.
const SESSIONS_RETRY_MAX_MS: i64 = 3_600_000;

/// How long to wait before retrying a failed session erase after `tries`
/// failed tries: a minute, doubling, capped at an hour.
fn session_retry_wait_ms(tries: u32) -> i64 {
    60_000_i64
        .saturating_mul(1_i64 << tries.saturating_sub(1).min(10))
        .min(SESSIONS_RETRY_MAX_MS)
}

/// Which exit ended the friend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Exit<'a> {
    /// Removed by the owner, or by the friend's own `pair.remove`: the pin is
    /// being forgotten, which erases the wire rows. `repaired_at`: the device
    /// was paired again before this unpairing finished, at that time; the
    /// new pairing's grants (issued since) and sessions are not touched.
    Unpaired {
        /// When the new pin on disk was paired, if there is one.
        repaired_at: Option<Timestamp>,
        /// The unpaired pin was an own device's: nothing is erased. Read
        /// before the unpair began to forget anything (the unpairing row's
        /// copy of the pin, else the pin as loaded): once the unpair has
        /// begun, a reload saves the pin without its mark, so the pin read
        /// later would not say it.
        own_device: bool,
        /// The unpaired pair's grant, as the unpairing row names it: erased
        /// with a re-pair too, though its revoke (after the re-pair) gave
        /// it a revision issued later than the new pin.
        old_grant: Option<&'a str>,
    },
    /// Access ran out: the pin stays and no `pair.remove` is sent.
    AccessEnded,
}

/// The runtime part of an erase still to do ([`ERASE_SESSIONS`]).
#[derive(Debug, Default, Serialize, Deserialize)]
struct Pending {
    /// The session keys the friend's tasks recorded.
    session_keys: Vec<String>,
    /// Every session of the device's peer goes too, not only those keys:
    /// only for an unpair of the device's one pairing, and only while the
    /// device is still not paired when the runtime is asked.
    #[serde(default)]
    whole_peer: bool,
    /// Failed tries so far.
    #[serde(default)]
    tries: u32,
    /// Not tried again before this, ms.
    #[serde(default)]
    next_try: i64,
}

/// The IDs of `grants` held by `peer`; with `repaired` (the time the peer
/// was paired again, and the unpaired pair's grant), only the unpaired
/// pair's: those issued before that time, and that grant whatever its
/// revision says (its revoke, after the re-pair, issued a new one).
fn grants_of(
    grants: Vec<batonly_core::grant::Grant>,
    peer: &DeviceId,
    repaired: Option<(Timestamp, Option<&str>)>,
) -> Vec<Uuid7> {
    grants
        .into_iter()
        .filter(|g| &g.requester == peer)
        .filter(|g| {
            repaired.is_none_or(|(t, old)| {
                g.issued_at < t || old.is_some_and(|o| o == g.grant_id.as_str())
            })
        })
        .map(|g| g.grant_id)
        .collect()
}

impl Shared {
    /// Every grant stored for `peer`, in any state; with `repaired`, only
    /// the unpaired pair's ([`grants_of`]): a later pairing's are its own.
    fn friend_grants(
        &self,
        peer: &DeviceId,
        repaired: Option<(Timestamp, Option<&str>)>,
    ) -> Vec<Uuid7> {
        match self.orch.store().grants() {
            Ok(gs) => grants_of(gs, peer, repaired),
            Err(e) => {
                batonly_core::elog!("batonly-connector: erasing {peer}'s words: the grants: {e}");
                Vec::new()
            }
        }
    }

    /// Whether `peer` was let in by an invite link (its pin says so): the
    /// friends whose access ends after [`super::invite_admit::FRIEND_IDLE_END_DAYS`].
    pub(super) fn link_friend(&self, peer: &DeviceId) -> bool {
        self.sealer.peer(peer).is_some_and(|r| r.joined_by_link)
    }

    /// What `grant`'s card says of the friend's copy: for a friend let in
    /// by a link, kept no days after the end of access
    /// ([`LINK_FRIEND_AFTER_EXPIRY_DAYS`]).
    pub(super) fn card_copy_for(
        &self,
        grant: &batonly_core::grant::Grant,
        copy: Option<super::card::CardCopy>,
    ) -> Option<super::card::CardCopy> {
        copy.map(|mut c| {
            if self.link_friend(&grant.requester) {
                c.after_expiry_days = LINK_FRIEND_AFTER_EXPIRY_DAYS;
            }
            c
        })
    }

    /// Whether `peer` is one of the owner's own devices (not a friend).
    fn own_device_pin(&self, peer: &DeviceId) -> bool {
        matches!(self.sealer.dir.load_peer(peer), Ok(Some(s)) if s.record.own_device)
    }

    /// The one erase of a friend's words (see the module), for `exit`.
    /// Never fails the exit: what cannot be done now is logged, and the
    /// task store's sweep, the blob sweep and the expiry pass finish it.
    pub(super) async fn erase_friend(&self, peer: &DeviceId, exit: Exit<'_>) {
        let repaired_at = match exit {
            // An own device is not a friend.
            Exit::Unpaired {
                own_device: true, ..
            } => return,
            Exit::Unpaired {
                repaired_at,
                old_grant,
                ..
            } => repaired_at.map(|t| (t, old_grant)),
            Exit::AccessEnded if self.own_device_pin(peer) => return,
            Exit::AccessEnded => None,
        };
        let grants = self.friend_grants(peer, repaired_at);
        if grants.is_empty() {
            return;
        }
        let store = self.orch.store();
        let found = match store.erase_friend_grants(&grants, self.now()) {
            Ok(f) => f,
            Err(e) => {
                batonly_core::elog!(
                    "batonly-connector: error: {peer}'s cards could not be erased now ({e}); the task store's sweep erases them at 30 days"
                );
                return;
            }
        };
        for g in &grants {
            self.forget_sentence_records(g);
            let _ = self
                .sealer
                .wire
                .delete_meta(&format!("{}{g}", super::grant_reissue::ACCESS_END));
            let _ = self
                .sealer
                .wire
                .delete_meta(&format!("{}{g}", super::switch_reissue::SWITCH_GRANT));
        }
        if exit == Exit::AccessEnded {
            // The pin stays: the rows of the tasks just erased are found now,
            // for this pairing only (an unpair does it as the pin goes).
            let _files = self
                .peer_files
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            super::wire::erase_unpaired_text(store, &self.sealer.wire, peer.as_str());
            // What that deleted is out of the log too (#597).
            self.sealer.wire.truncate_log();
        }
        let _ = tokio::time::timeout(BLOB_WAIT, async {
            for b in &found.blobs {
                self.orch.delete_blob(b).await;
            }
        })
        .await;
        let whole_peer = matches!(
            exit,
            Exit::Unpaired {
                repaired_at: None,
                ..
            }
        );
        self.note_session_erase(peer, found.session_keys, whole_peer);
        if self.runtime_kind == "boxed" || self.box_tasks.is_some() {
            let r =
                tokio::time::timeout(SESSIONS_WAIT, self.erase_box_friend(peer, &[], whole_peer))
                    .await;
            match r {
                Ok(Ok(())) => {}
                Ok(Err(e)) => batonly_core::elog!(
                    "batonly-connector: {peer}'s boxed task data and sessions are not erased yet ({e}); tried again with a growing wait"
                ),
                Err(_) => batonly_core::elog!(
                    "batonly-connector: {peer}'s boxed task data and sessions are not erased yet (the runtime did not answer in time); tried again with a growing wait"
                ),
            }
        }
        batonly_core::elog!(
            "batonly-connector: {peer}'s cards are erased ({}){}",
            match exit {
                Exit::Unpaired { .. } => "removed",
                Exit::AccessEnded => "access ended",
            },
            if found.running > 0 {
                "; a card still running goes once it ends"
            } else {
                ""
            }
        );
    }

    /// Delete the card sentence records of `grant` (card.md rule 4).
    fn forget_sentence_records(&self, grant: &Uuid7) {
        let wire = &self.sealer.wire;
        let prefix = format!("{}{grant}/", super::CARD_SENTENCE);
        match wire.meta_prefixed(&prefix) {
            Ok(rows) => {
                for (k, _) in rows {
                    let _ = wire.delete_meta(&k);
                }
            }
            Err(e) => batonly_core::elog!("batonly-connector: {e}"),
        }
    }

    /// Note the runtime part of `peer`'s erase ([`ERASE_SESSIONS`]), joined
    /// with one still noted.
    fn note_session_erase(&self, peer: &DeviceId, keys: Vec<String>, whole_peer: bool) {
        let wire = &self.sealer.wire;
        let key = format!("{ERASE_SESSIONS}{peer}");
        let mut p: Pending = wire
            .meta(&key)
            .ok()
            .flatten()
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or_default();
        p.session_keys.extend(keys);
        p.whole_peer |= whole_peer;
        // Due now: a new erase is tried at the next pass.
        (p.tries, p.next_try) = (0, 0);
        p.session_keys.sort();
        p.session_keys.dedup();
        if let Err(e) = wire.set_meta(&key, &serde_json::to_string(&p).unwrap_or_default()) {
            batonly_core::elog!(
                "batonly-connector: {peer}'s conversations in the agent could not be noted for erasing ({e})"
            );
        }
    }

    /// Erase the boxed runtime's per-friend task data and session settings
    /// for `peer`. For the boxed adapter, its own erase does the task folder,
    /// history and session folders; when the daemon also has a box task
    /// service, erase that too, and for non-boxed runtimes with box task data
    /// remove the session folders under the canonical box root.
    async fn erase_box_friend(
        &self,
        peer: &DeviceId,
        session_keys: &[String],
        whole_peer: bool,
    ) -> Result<(), String> {
        let mut first_error = None;
        if self.runtime_kind == "boxed"
            && let Err(e) = self
                .adapter
                .erase_friend_sessions(peer, session_keys, whole_peer)
                .await
            && first_error.is_none()
        {
            first_error = Some(format!("boxed runtime erase: {e}"));
        }
        if let Err(e) = self.erase_box_tasks_and_sessions(peer).await
            && first_error.is_none()
        {
            first_error = Some(e);
        }
        first_error.map_or(Ok(()), Err)
    }

    /// Erase the daemon box task service's per-friend data and, for a
    /// non-boxed runtime, the per-friend session folders under the canonical
    /// box root. The boxed adapter erases its own session folders with its
    /// own task service; this removes the daemon's second task service data
    /// as well and stays safe if it is the one holding the active task.
    async fn erase_box_tasks_and_sessions(&self, peer: &DeviceId) -> Result<(), String> {
        let friend_id = peer.as_str();
        let mut first_error = None;
        if let Some(tasks) = &self.box_tasks
            && let Err(e) = tasks.erase_friend(friend_id).await
        {
            first_error = Some(format!("box task erase: {}", e.code()));
        }
        if first_error.is_none() && self.runtime_kind != "boxed" && self.box_tasks.is_some() {
            match crate::box_paths::resolve_box_root(&self.data_dir) {
                Ok(root) => {
                    if let Err(e) = crate::box_live::erase_friend_box_sessions(&root, friend_id) {
                        first_error = Some(e);
                    }
                }
                Err(e) => {
                    first_error = Some(format!("box data root: {}", e.code()));
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    /// The runtime part of the erases noted ([`ERASE_SESSIONS`]): each
    /// friend's sessions deleted, the note dropped once that worked. A
    /// failure (or no answer within [`SESSIONS_WAIT`]) is tried again with a
    /// growing wait, logged at its first failure.
    async fn finish_session_erases(&self) {
        let wire = &self.sealer.wire;
        let Ok(rows) = wire.meta_prefixed(ERASE_SESSIONS) else {
            return;
        };
        for (key, v) in rows {
            let Ok(peer) = key[ERASE_SESSIONS.len()..].parse::<DeviceId>() else {
                let _ = wire.delete_meta(&key);
                continue;
            };
            // A note that does not read is the device's whole peer, due now.
            let mut p: Pending = serde_json::from_str(&v).unwrap_or(Pending {
                whole_peer: true,
                ..Pending::default()
            });
            let now = self.now().unix_millis();
            if p.next_try > now {
                continue;
            }
            // Paired again since: that pairing's sessions are its own.
            let whole_peer = p.whole_peer && self.sealer.peer(&peer).is_none();
            let boxed = self.runtime_kind == "boxed" || self.box_tasks.is_some();
            let r = tokio::time::timeout(SESSIONS_WAIT, async {
                // The boxed adapter's erase also handles its box task data and
                // session folders.
                let adapter_result = self
                    .adapter
                    .erase_friend_sessions(&peer, &p.session_keys, whole_peer)
                    .await
                    .map_err(|e| e.to_string());
                let box_result = if boxed {
                    self.erase_box_tasks_and_sessions(&peer).await
                } else {
                    Ok(())
                };
                adapter_result.and(box_result)
            })
            .await;
            let e = match r {
                Ok(Ok(())) => {
                    let _ = wire.delete_meta_if(&key, &v);
                    continue;
                }
                Ok(Err(e)) => e,
                Err(_) => "the runtime did not answer in time".to_owned(),
            };
            p.tries = p.tries.saturating_add(1);
            p.next_try = now.saturating_add(session_retry_wait_ms(p.tries));
            if p.tries == 1 {
                batonly_core::elog!(
                    "batonly-connector: {peer}'s conversations in the agent are not erased yet ({e}); tried again with a growing wait"
                );
            }
            let _ = wire.set_meta(&key, &serde_json::to_string(&p).unwrap_or_default());
        }
    }

    /// The end of access (each expiry pass): a friend let in by an invite
    /// link ([`Self::link_friend`]) whose current grant has run out, with no card still open, has
    /// their words erased once for that expiry and their copy purged. The
    /// pin stays and no `pair.remove` is sent. Not a friend in `held`
    /// (their extension was due but failed, `grant_reissue`). Then the
    /// runtime part of every noted erase.
    pub(super) async fn erase_ended_access(&self, held: &[DeviceId]) {
        let now = self.now();
        let open: Vec<DeviceId> = match self.orch.store().open_tasks() {
            Ok(t) => t.into_iter().map(|t| t.requester).collect(),
            Err(e) => {
                batonly_core::elog!("batonly-connector: end of access: open cards: {e}");
                return;
            }
        };
        for peer in self.sealer.peer_ids() {
            // An unpair begun decides the erase itself, from the pin as
            // it was (the pin read now may have lost its own-device mark).
            if !self.link_friend(&peer)
                || open.contains(&peer)
                || held.contains(&peer)
                || self.unpair_begun(&peer)
            {
                continue;
            }
            let Ok(Ok(Some(g))) = self.current_grant(&peer) else {
                continue;
            };
            let Some(end) = g.expires_at else {
                continue;
            };
            if g.status != GrantStatus::Active || !g.is_expired_at(now) {
                continue;
            }
            match self
                .orch
                .store()
                .grant_erased_since(&g.grant_id, end.unix_millis())
            {
                Ok(false) => {}
                Ok(true) => continue,
                Err(e) => {
                    batonly_core::elog!("batonly-connector: end of access: {e}");
                    continue;
                }
            }
            if let Some(c) = &self.copies {
                let ops = crate::instances::GrantOps::new(self.grant_ops.lock().await);
                if c.unpair(&ops, &peer).await.is_err() {
                    // Logged there; the next pass tries again.
                    continue;
                }
            }
            // Read again after the waits above: an unpair begun meanwhile
            // decides the erase itself.
            if self.unpair_begun(&peer) {
                continue;
            }
            self.erase_friend(&peer, Exit::AccessEnded).await;
        }
        self.finish_session_erases().await;
    }
}

#[cfg(test)]
mod tests;
