//! Unpairing and device key rotation on A's side
//! ([pairing.md § Unpairing](../../../../docs/protocol/pairing.md#unpairing),
//! [§ Key rotation](../../../../docs/protocol/pairing.md#key-rotation)).
//!
//! - **A unpairs B** ([`Requester::unpair`]): `pair.remove {}` is sealed
//!   and queued in the outbox in the same transaction as the record of the
//!   unpairing, so it goes out on the next connection even if the process
//!   ends right after. Then, locally: every other envelope still queued for
//!   B is dropped, B's open tasks end `CANCELED` with `peer_unpaired`, B's
//!   pin, grant and cards are deleted, and B is taken off the relay
//!   allowlist on the next connection (`peers.remove`). The outbox entry
//!   is sealed already, so deleting the pin does not hold it up, and
//!   removing B from A's allowlist does not stop A's push to B (the relay
//!   checks the recipient's allowlist).
//! - **B unpairs A** (`pair.remove` from B, verified against B's pin): the
//!   same local steps, and a notice that B unpaired this device until A
//!   dismisses it. Results already received stay in A's task store and
//!   results folder.
//! - **A's `pair.remove` refused** by the relay (`not_allowed`: B no longer
//!   has A on its allowlist): B has most likely unpaired too, so it is not
//!   retried, but a note that B may not have received it stays until A
//!   dismisses it or pairs again ([`unconfirmed_unpairings`]). If B still
//!   lists this device, it has to be removed there (#276).
//! - **B's safety code changed** (`identity.update {"rotate": …}`):
//!   verified with [`Rotation::verify`], `at` at most 5 minutes ahead of
//!   this computer's clock, later than the rotation that pinned this key,
//!   and to a key that is not already paired. The old key is treated as
//!   compromised at once: it is forgotten as on unpairing, its open tasks
//!   ending with `peer_key_rotated`. The new key is pinned with
//!   `safety_code_verified: false` and allowlisted on the relay, so the
//!   users can re-check it with a re-verification
//!   ([`Requester::confirm_peer`] starts one): until that matches, no task
//!   is sent to it, and what it shares is shown as unverified. Meanwhile the old key's grant and cards are kept,
//!   only to show B's agents as unverified. The safety code stored with
//!   the new pin is the one last compared; nothing is computed from the
//!   new key. A rotation to a key that is already paired, or whose pin is
//!   there but can't be read, is refused (that pin is never written over),
//!   and the old key is forgotten all the same, with its grant and cards:
//!   pair again.
//! - **A flagged pair** (a *Doesn't match*, or a failed or incomplete
//!   re-verification, `reverify`): still a peer, but no new task is sent
//!   to it until a re-verification matches.
//!
//! Each change is recorded in the store first (in the receiving
//! transaction, or with the queued `pair.remove`) and then carried out by
//! [`Requester::finish_retirements`], which can run again at any point: it
//! runs when the requester opens, after each delivery that recorded one,
//! and at the start of each sync. Relay allowlist changes are queued the
//! same way and made over the next connection ([`Requester::flush`]).

use batonly_core::envelope::SKEW_MS;
use batonly_core::log::untrusted;
use batonly_core::pairing::{PeerRecord, Rotation};
use batonly_core::types::{DeviceId, Timestamp};
use batonly_relay_client::client::{Client, ClientError};
use batonly_relay_client::device_dir::{DataDir, StoredPeer};
use serde_json::{Map, Value, json};

use super::{
    AGENT_NOTICE, CARD, GRANT, IMPORTED, ISOLATION, Out, Requester, RequesterError, Result,
    invalid, new_envelope_id, now, now_ms,
};
use crate::model::ReverifyView;
use crate::model::{
    DeliveryState, PeerStatus, PeerView, Speaker, TaskState, TimelineEntry, reason,
};
use crate::store::Store;

/// Meta key prefix: a peer to forget, by device ID; the value is
/// `{"reason", "keep"}` (`keep`: the `pair.remove` envelope still to push).
pub(super) const RETIRE: &str = "requester/retire/";
/// Meta key prefix: a rotation waiting for A's re-check, by new device ID;
/// the value is `{"old", "at", "record", "pinned"}`.
pub(super) const ROTATION: &str = "requester/rotation/";
/// Meta key prefix: the `at` of the rotation that pinned this key.
const ROTATED_AT: &str = "requester/rotated_at/";
/// Meta key prefix: a device to add to the relay allowlist; the value is
/// `{"relay", "due"}` (`due`: ms, after a refusal).
const RELAY_ALLOW: &str = "requester/relay_allow/";
/// Meta key prefix: a device to take off the relay allowlist, as above.
const RELAY_REMOVE: &str = "requester/relay_remove/";
/// Meta key prefix: a device whose `peers.allow` this device's own key
/// change held back (#958): the new key of a key change A has not
/// re-checked. `requester/own_rotation_allow_held/<peer>/<new ID>`, one
/// row per new ID of this device it was held for (a second key change of
/// this device's never overwrites the first's). The value is `held`, or
/// `released` while a re-check A's user takes part in has it allowed
/// under that ID. It is allowed there once the re-check starts or
/// matches, and taken off again when the re-check ends without a match
/// or is cut short by a restart ([`Requester::held_allow_released`]).
const ALLOW_HELD: &str = "requester/own_rotation_allow_held/";
/// [`ALLOW_HELD`] values.
const HELD: &str = "held";
const RELEASED: &str = "released";
/// Meta key prefix: the other device unpaired this one; the value is
/// `{"name", "at"}`, kept until A dismisses it.
const UNPAIRED: &str = "requester/unpaired/";
/// Meta key prefix: A unpaired this device and its `pair.remove` is not
/// pushed yet; the value is `{"name", "id"}` (`id`: the `pair.remove`'s
/// envelope ID), for the note if the relay refuses it.
const UNPAIR_SENT: &str = "requester/unpair_sent/";
/// Meta key prefix: the relay refused A's `pair.remove` to this device, so
/// it may not have received it; the value is `{"name", "at"}`, kept until
/// A dismisses it.
const UNCONFIRMED: &str = "requester/unpair_unconfirmed/";
/// The re-check's "it isn't them" hint for a device whose key changed to
/// `new` (provider-key-rotation.md § 3.1, #279): a thief holding the old
/// key can send the same key change, and only the other person knows
/// whether they made it. It names what the CLI offers: the `[y/N]` words
/// question of `batonly pair confirm`, and, when no words come at all,
/// `batonly pair remove`. The desktop's Devices row says the same with its
/// own button names (`PeersDialog.svelte`).
#[must_use]
pub fn key_change_not_them(new: &DeviceId) -> String {
    format!(
        "If the other person did not just change their device's key, or no safety words appear even after they run the respond command on their computer (`batonly pair verify --respond <peer>`, with this device as the peer), it isn't them: answer N when asked whether the six words match, or, with no words to answer, run `batonly pair remove {new}`."
    )
}
/// How long a relay allowlist change the relay refused waits before it is
/// tried again, ms.
const ALLOWLIST_RETRY_MS: u64 = 60_000;

/// Why a rotation from a paired device was refused, and the meta rows to
/// record even so (empty: nothing changes).
pub(super) struct RotationRefused {
    /// For the log.
    pub(super) why: String,
    /// Recorded in the receiving transaction, then carried out by
    /// [`Requester::finish_retirements`].
    pub(super) rows: Vec<(String, String)>,
}

impl RotationRefused {
    /// Refused, and nothing changes.
    fn only(why: impl Into<String>) -> Self {
        Self {
            why: why.into(),
            rows: Vec::new(),
        }
    }
}

/// A rotation of a paired device's key, waiting for A's re-check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRotation {
    /// The device ID it replaces (forgotten already).
    pub old: DeviceId,
    /// The new device ID.
    pub new: DeviceId,
    /// When the device rotated, by its own clock.
    pub at: Timestamp,
    /// The pin the new key gets: unverified until confirmed.
    pub record: PeerRecord,
}

/// The other device unpaired this one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnpairedNotice {
    /// Its device ID.
    pub peer: DeviceId,
    /// Its name, as pinned.
    pub name: Option<String>,
    /// When this device learned of it (RFC 3339).
    pub at: String,
}

/// A unpaired a device, but the relay refused the `pair.remove`
/// (`not_allowed`): that device may not have received it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnconfirmedUnpairing {
    /// Its device ID.
    pub peer: DeviceId,
    /// Its name, as pinned.
    pub name: Option<String>,
    /// When the relay refused it (RFC 3339).
    pub at: String,
}

impl UnconfirmedUnpairing {
    /// What to tell A. Usually nothing is wrong: the other device had
    /// unpaired this one first, and `batonly pair remove` only pushes.
    #[must_use]
    pub fn message(&self) -> String {
        self.message_with(str::to_owned)
    }

    /// [`Self::message`] with the name, which the other device chose, as
    /// `show` writes it (escaped for a log line, cleaned for a terminal).
    #[must_use]
    pub fn message_with(&self, show: impl Fn(&str) -> String) -> String {
        Self::naming(
            &self
                .name
                .as_deref()
                .map_or_else(|| "the other device".to_owned(), show),
        )
    }

    /// [`Self::message`] for a log line ([`batonly_core::log::untrusted`]).
    fn log_line(&self) -> String {
        self.message_with(batonly_core::log::untrusted)
    }

    fn naming(name: &str) -> String {
        format!(
            "The relay refused the unpairing for {name}, which usually means {name} had already unpaired this device. If {name} still lists this device, remove it there."
        )
    }
}

/// What [`Requester::unpair`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnpairOutcome {
    /// Unpaired: `pair.remove` is queued for the other device.
    Unpaired,
    /// A new key whose safety code A had not confirmed was discarded,
    /// telling it nothing.
    Declined,
    /// Nothing was paired under that ID (any notice about it is dismissed).
    AlreadyUnpaired,
}

fn rotation_from(new: &DeviceId, v: &str) -> Option<PendingRotation> {
    let v: Value = serde_json::from_str(v).ok()?;
    Some(PendingRotation {
        old: v.get("old")?.as_str()?.parse().ok()?,
        new: new.clone(),
        at: v.get("at")?.as_str()?.parse().ok()?,
        record: {
            let mut record: PeerRecord = serde_json::from_value(v.get("record")?.clone()).ok()?;
            // A key pinned by a rotation never starts marked as the
            // user's own device, whatever the row holds.
            record.own_device = false;
            record
        },
    })
}

/// Rotations waiting for A's re-check (their new key pinned unverified).
///
/// # Errors
///
/// The store fails.
pub fn pending_rotations(store: &Store) -> Result<Vec<PendingRotation>> {
    Ok(store
        .meta_prefixed(ROTATION)?
        .into_iter()
        .filter_map(|(k, v)| {
            let new: DeviceId = k[ROTATION.len()..].parse().ok()?;
            rotation_from(&new, &v)
        })
        .collect())
}

pub(super) fn pending_rotation(store: &Store, new: &DeviceId) -> Result<Option<PendingRotation>> {
    Ok(store
        .meta(&format!("{ROTATION}{new}"))?
        .and_then(|v| rotation_from(new, &v)))
}

/// How a paired device stands, for the actions on its tasks
/// (ui-contract.md § 2.5.8). A device with no entry is unpaired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PeerStanding {
    Paired,
    /// Its safety code changed and A hasn't re-checked it: a new key
    /// pinned unverified, or an old key a pending rotation replaces.
    Unverified,
}

/// How the devices A is paired with stand ([`peer_standings`]).
#[derive(Debug, Default)]
pub(super) struct PeerStandings {
    /// Each device's [`PeerStanding`]; a device with no entry is unpaired.
    pub(super) by_device: std::collections::HashMap<DeviceId, PeerStanding>,
    /// The paired devices whose pinned encryption key can't be used
    /// (`PeerRecord::enc_key_invalid`): nothing can be sent to them,
    /// verified or not.
    pub(super) key_unusable: std::collections::HashSet<DeviceId>,
    /// The paired devices this device holds as own-device
    /// ([`super::own_device::MarkWorld::standing`]).
    pub(super) own_device: std::collections::HashSet<DeviceId>,
}

/// [`PeerStanding`] of every device A is paired with (or whose rotation
/// waits for A's re-check), and which of them have a key that can't be
/// used, from the pins in `dir` and `store`.
///
/// # Errors
///
/// The store fails.
pub(super) fn peer_standings(dir: &DataDir, store: &Store) -> Result<PeerStandings> {
    let mut key_unusable = std::collections::HashSet::new();
    let retiring: Vec<String> = store
        .meta_prefixed(RETIRE)?
        .into_iter()
        .map(|(k, _)| k[RETIRE.len()..].to_owned())
        .collect();
    let flagged = super::reverify::FlaggedApart::load(dir.root(), store)?;
    let marks = super::own_device::MarkWorld::load(dir.root(), store)?;
    let mut own_device = std::collections::HashSet::new();
    let mut out = std::collections::HashMap::new();
    for p in dir.load_peers().0 {
        let r = p.record;
        if retiring.contains(&r.device_id.as_str().to_owned()) {
            continue;
        }
        if marks.standing(&r).held() {
            own_device.insert(r.device_id.clone());
        }
        // A pin an invite link made is served like a checked one (C53): the
        // owner's consent is the link (N1). A flag still holds it back.
        let standing = if r.may_be_served() && !flagged.has(r.device_id.as_str()) {
            PeerStanding::Paired
        } else {
            PeerStanding::Unverified
        };
        if r.enc_key_invalid() {
            key_unusable.insert(r.device_id.clone());
        }
        out.insert(r.device_id, standing);
    }
    for rot in pending_rotations(store)? {
        out.entry(rot.old).or_insert(PeerStanding::Unverified);
    }
    Ok(PeerStandings {
        by_device: out,
        key_unusable,
        own_device,
    })
}

/// Devices A unpaired whose `pair.remove` the relay refused, until A
/// dismisses the note or pairs with them again.
///
/// # Errors
///
/// The store fails.
pub fn unconfirmed_unpairings(store: &Store) -> Result<Vec<UnconfirmedUnpairing>> {
    Ok(store
        .meta_prefixed(UNCONFIRMED)?
        .into_iter()
        .filter_map(|(k, v)| {
            let v: Value = serde_json::from_str(&v).ok()?;
            Some(UnconfirmedUnpairing {
                peer: k[UNCONFIRMED.len()..].parse().ok()?,
                name: v.get("name").and_then(Value::as_str).map(str::to_owned),
                at: v.get("at")?.as_str()?.to_owned(),
            })
        })
        .collect())
}

/// Devices that unpaired this one, until A dismisses the notice.
///
/// # Errors
///
/// The store fails.
pub fn unpaired_notices(store: &Store) -> Result<Vec<UnpairedNotice>> {
    Ok(store
        .meta_prefixed(UNPAIRED)?
        .into_iter()
        .filter_map(|(k, v)| {
            let v: Value = serde_json::from_str(&v).ok()?;
            Some(UnpairedNotice {
                peer: k[UNPAIRED.len()..].parse().ok()?,
                name: v.get("name").and_then(Value::as_str).map(str::to_owned),
                at: v.get("at")?.as_str()?.to_owned(),
            })
        })
        .collect())
}

/// The relay host of a relay URL, for display.
fn relay_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split('/').next().unwrap_or(rest).to_owned()
}

/// Every pinned device and every "unpaired this device" notice, for the
/// app's list of devices, oldest pair first. Reads the data directory and
/// `store` only (no lock needed).
///
/// # Errors
///
/// The store fails.
#[allow(clippy::too_many_lines)] // one read of the devices, listed in order
pub fn peer_views(data_dir: &std::path::Path, store: &Store) -> Result<Vec<PeerView>> {
    let (stored, _) = DataDir::new(data_dir).load_peers();
    let rotations = pending_rotations(store)?;
    let retiring: Vec<String> = store
        .meta_prefixed(RETIRE)?
        .into_iter()
        .map(|(k, _)| k[RETIRE.len()..].to_owned())
        .collect();
    // Flagged whatever the file says: as `refuse_unverified` refuses.
    let flagged = super::reverify::FlaggedApart::load(data_dir, store)?;
    // The own-device mark, by the rule every Mode 3 check uses.
    let marks = super::own_device::MarkWorld::load(data_dir, store)?;
    let mut out = Vec::new();
    for p in stored {
        let r = p.record;
        if retiring.contains(&r.device_id.as_str().to_owned()) {
            continue;
        }
        let standing = marks.standing(&r);
        let cleared_by = marks.cleared_by(r.device_id.as_str());
        let replaces = rotations
            .iter()
            .find(|x| x.new == r.device_id)
            .map(|x| x.old.as_str().to_owned());
        let status = if r.may_be_served() && !flagged.has(r.device_id.as_str()) {
            PeerStatus::Paired
        } else if replaces.is_some() {
            PeerStatus::SafetyCodeChanged
        } else {
            PeerStatus::Unverified
        };
        out.push(PeerView {
            device_id: r.device_id.as_str().to_owned(),
            name: r.name.as_deref().and_then(crate::cards::clean_device_name),
            relay_host: relay_host(&r.relay),
            paired_at: r.paired_at.to_string(),
            // A device joined by an invite link has never compared words:
            // its stored placeholder and its pairing date are not shown.
            safety_code: if r.safety_code_verified {
                r.safety_code.to_string()
            } else {
                String::new()
            },
            status,
            replaces,
            code_version: r.safety_code_version,
            verified_at: if r.safety_code_verified {
                r.verified_at().to_string()
            } else {
                String::new()
            },
            key_invalid: r.enc_key_invalid(),
            joined_by_link: r.joined_by_link,
            safety_code_verified: r.safety_code_verified,
            // A mark cleared for the user is shown as cleared, even where
            // the file could not be written.
            // A mark this user never confirmed here is not one.
            own_device: marks.marked(&r),
            own_device_held: standing.held(),
            own_device_blocked: standing.blocked().map(str::to_owned),
            own_device_cleared_by: cleared_by.filter(|by| !by.is_empty()).map(str::to_owned),
            own_device_since: marks
                .marked_since(r.device_id.as_str())
                .filter(|_| marks.marked(&r))
                .map(str::to_owned),
        });
    }
    let pinned: Vec<String> = out.iter().map(|p| p.device_id.clone()).collect();
    for n in unpaired_notices(store)? {
        // Paired again since (the note goes when the new pair is loaded).
        if pinned.contains(&n.peer.as_str().to_owned()) {
            continue;
        }
        out.push(PeerView {
            device_id: n.peer.as_str().to_owned(),
            name: n.name,
            relay_host: String::new(),
            paired_at: n.at,
            safety_code: String::new(),
            status: PeerStatus::UnpairedByPeer,
            replaces: None,
            code_version: 0,
            verified_at: String::new(),
            key_invalid: false,
            joined_by_link: false,
            safety_code_verified: false,
            own_device: false,
            own_device_held: false,
            own_device_blocked: None,
            own_device_cleared_by: None,
            own_device_since: None,
        });
    }
    for n in unconfirmed_unpairings(store)? {
        if pinned.contains(&n.peer.as_str().to_owned()) {
            continue;
        }
        out.push(PeerView {
            device_id: n.peer.as_str().to_owned(),
            name: n.name,
            relay_host: String::new(),
            paired_at: n.at,
            safety_code: String::new(),
            status: PeerStatus::UnpairUnconfirmed,
            replaces: None,
            code_version: 0,
            verified_at: String::new(),
            key_invalid: false,
            joined_by_link: false,
            safety_code_verified: false,
            own_device: false,
            own_device_held: false,
            own_device_blocked: None,
            own_device_cleared_by: None,
            own_device_since: None,
        });
    }
    Ok(out)
}

/// A device's name from its pairing record as A shows and keeps it
/// (AD-03: cleaned and capped, never the raw text).
fn shown_name(rec: &PeerRecord) -> Option<String> {
    rec.name
        .as_deref()
        .and_then(crate::cards::clean_device_name)
}

/// The refusal for sending to a peer whose pinned encryption key can't be
/// used (`PeerRecord::enc_key_invalid`; ui-contract.md code
/// `peer_key_unusable`): only a new pairing gives a usable one.
pub(super) fn key_unusable(rec: &PeerRecord) -> RequesterError {
    let name = rec
        .name
        .as_deref()
        .and_then(crate::cards::clean_device_name)
        .unwrap_or_else(|| "The other device".to_owned());
    invalid(format!(
        "{name}'s encryption key can't be used; pair again (remove this pair first: `batonly pair remove {}`)",
        rec.device_id
    ))
}

impl Requester {
    /// Take `peer` off this device's relay allowlist on the next
    /// connection (an invite attempt that ended, C53). Never for a peer
    /// pinned here: its messages must still reach this device.
    pub(super) fn queue_relay_remove(&self, peer: &DeviceId, relay: &str) -> Result<()> {
        if self.peers.contains_key(peer) {
            return Ok(());
        }
        self.store
            .set_meta(&format!("{RELAY_REMOVE}{peer}"), &allowlist_row(relay))?;
        Ok(())
    }
}

/// A queued relay allowlist change.
fn allowlist_row(relay: &str) -> String {
    json!({"relay": relay, "due": 0}).to_string()
}

/// The row queuing `peer`'s removal from this device's relay allowlist
/// (on `relay`), made on the next connection under the ID then current.
pub(super) fn allowlist_removal(peer: &DeviceId, relay: &str) -> (String, String) {
    (format!("{RELAY_REMOVE}{peer}"), allowlist_row(relay))
}

/// One held allowlist entry (#958).
struct HeldAllow {
    /// Its row's key.
    key: String,
    peer: DeviceId,
    /// This device's new ID it is held for.
    held_for: String,
    /// Allowed under that ID for a re-check under way.
    released: bool,
}

/// The held allowlist entries (#958).
fn held_allows(store: &Store) -> Result<Vec<HeldAllow>> {
    Ok(store
        .meta_prefixed(ALLOW_HELD)?
        .into_iter()
        .filter_map(|(key, v)| {
            let (peer, held_for) = key[ALLOW_HELD.len()..].split_once('/')?;
            Some(HeldAllow {
                peer: peer.parse().ok()?,
                held_for: held_for.to_owned(),
                released: v == RELEASED,
                key,
            })
        })
        .collect())
}

impl Requester {
    /// This device's own key change (`own_rotation`, step `Allow`) is
    /// about to allow `peer` under its new ID `new_id`: if `peer` is the
    /// new key of a key change A has not re-checked, it is not allowed
    /// now (#958: a key A does not trust yet gets no place on the new ID's
    /// allowlist). The hold is recorded, and `true` returned; the caller
    /// records the step as done without the `peers.allow`. It is allowed
    /// under the new ID once the re-check starts or matches there
    /// ([`Self::held_allow_released`]).
    pub(super) fn hold_allow(&self, peer: &DeviceId, new_id: &DeviceId) -> Result<bool> {
        if pending_rotation(&self.store, peer)?.is_none() {
            return Ok(false);
        }
        let key = format!("{ALLOW_HELD}{peer}/{new_id}");
        // Again (a step done twice): a hold released for a re-check stays
        // so.
        if self.store.meta(&key)?.is_none() {
            self.store.set_meta(&key, HELD)?;
        }
        Ok(true)
    }

    /// Whether `peer`'s `peers.allow` under a new ID of this device's is
    /// held (#958).
    #[cfg(test)]
    pub(crate) fn allow_held(&self, peer: &DeviceId) -> bool {
        held_allows(&self.store).is_ok_and(|h| h.iter().any(|h| &h.peer == peer))
    }

    /// Whether a re-check of `peer` that A's user takes part in is under
    /// way: one A's user started, or one the peer started that A's user
    /// accepted. Not a request from the peer A's user has not answered.
    fn recheck_with_user(&self, peer: &DeviceId) -> bool {
        use crate::model::{ReverifySide, ReverifyStage};
        self.reverify_view(peer).is_some_and(|v| match v.side {
            ReverifySide::Initiator => !matches!(v.stage, ReverifyStage::Done { .. }),
            ReverifySide::Responder => matches!(
                v.stage,
                ReverifyStage::WaitingForReveal | ReverifyStage::Compare { .. }
            ),
        })
    }

    /// Release what can be released of the held allowlist entries (#958),
    /// once this device's current ID is the new one they were held for
    /// (before that, the old ID's allowlist already names the key, for the
    /// re-check): a peer whose re-check matched since, or whose re-check
    /// is running or being started (`starting`), is allowed under it (a
    /// queued `peers.allow`, made on the next connection). A peer that is
    /// forgotten, or a hold of a key change of this device's that was
    /// thrown away, is dropped. Others stay held. Idempotent.
    pub(super) fn held_allow_released(&self, starting: Option<&DeviceId>) -> Result<()> {
        let me = self.device_id();
        // The new ID of a key change of this device's under way.
        let under_way = self
            .own_rotation_state()?
            .filter(|st| !st.rotation.is_promoted())
            .map(|st| st.rotation.new_id().as_str().to_owned());
        for h in held_allows(&self.store)? {
            let peer = &h.peer;
            if self.peer_forgotten(peer) {
                self.store.delete_meta(&h.key)?;
                continue;
            }
            if h.held_for != me.as_str() {
                // Not this device's ID: kept while its key change is under
                // way; dropped once that was thrown away, or once this
                // device moved past it (an ID it no longer uses).
                if under_way.as_deref() != Some(h.held_for.as_str()) {
                    self.store.delete_meta(&h.key)?;
                }
                continue;
            }
            let pending = pending_rotation(&self.store, peer)?;
            let running = starting == Some(peer) || self.recheck_with_user(peer);
            if pending.is_some() && !running {
                // Still held: an allow queued before the switch (for the
                // old ID, when the key was pinned) must not be made under
                // this one.
                self.store.delete_meta(&format!("{RELAY_ALLOW}{peer}"))?;
                continue;
            }
            let relay = match (self.peers.get(peer), &pending) {
                (Some(r), _) => r.relay.clone(),
                (None, Some(p)) => p.record.relay.clone(),
                // Its pin is not loaded now: tried again later.
                (None, None) => continue,
            };
            self.store.delete_meta(&format!("{RELAY_REMOVE}{peer}"))?;
            self.store
                .set_meta(&format!("{RELAY_ALLOW}{peer}"), &allowlist_row(&relay))?;
            // Matched: nothing is held any more. A re-check under way
            // keeps its hold, marked released, so an end without a match
            // (or a restart) takes it off again.
            if pending.is_none() {
                self.store.delete_meta(&h.key)?;
            } else {
                self.store.set_meta(&h.key, RELEASED)?;
            }
        }
        Ok(())
    }

    /// A re-check of `peer` ended without a match (#958): if its key
    /// change is still not re-checked and its allowlist entry under this
    /// device's new ID was released for the re-check only, it is taken off
    /// again (still held, for the next re-check). Before the new ID is
    /// current nothing changes: the old ID's allowlist names the key for
    /// the re-check, as before.
    pub(super) fn held_allow_ended(&self, peer: &DeviceId) -> Result<()> {
        let key = format!("{ALLOW_HELD}{peer}/{}", self.device_id());
        if self.store.meta(&key)?.as_deref() != Some(RELEASED) {
            return Ok(());
        }
        let Some(p) = pending_rotation(&self.store, peer)? else {
            return Ok(());
        };
        self.take_back(peer, &p, &key)
    }

    /// Take `peer` off the current ID's allowlist again and hold it (its
    /// row `key`): a re-check it was released for is over without a match.
    fn take_back(&self, peer: &DeviceId, p: &PendingRotation, key: &str) -> Result<()> {
        let relay = self
            .peers
            .get(peer)
            .map_or_else(|| p.record.relay.clone(), |r| r.relay.clone());
        self.store.delete_meta(&format!("{RELAY_ALLOW}{peer}"))?;
        self.store
            .set_meta(&format!("{RELAY_REMOVE}{peer}"), &allowlist_row(&relay))?;
        self.store.set_meta(key, HELD)?;
        Ok(())
    }

    /// At open (#958), after [`Self::finish_retirements`] (a re-check that
    /// matched but was cut short before its key change's row went is
    /// finished there, so it is not taken for one that did not match): no
    /// re-check session outlives the process, so a hold released for one
    /// under the current ID whose key is still not re-checked is taken
    /// back. Then what [`Self::held_allow_released`] settles: an allow
    /// still queued for a key that stays held goes (#964: a double fault
    /// can leave one), a matched key is allowed and its hold goes.
    pub(super) fn held_allows_reopened(&self) -> Result<()> {
        let me = self.device_id();
        for h in held_allows(&self.store)? {
            if !h.released || h.held_for != me.as_str() || self.recheck_with_user(&h.peer) {
                continue;
            }
            if let Some(p) = pending_rotation(&self.store, &h.peer)? {
                self.take_back(&h.peer, &p, &h.key)?;
            }
        }
        self.held_allow_released(None)
    }
}

impl Requester {
    /// Unpair `peer` (pairing.md § Unpairing): queue `pair.remove {}` for
    /// it, then forget it here (see the module docs). Run again, or for a
    /// device that is not paired, it changes nothing. For a new key whose
    /// safety code A has not confirmed (a pending rotation), the key is
    /// discarded instead, without telling it anything: that is "the codes
    /// don't match".
    ///
    /// # Errors
    ///
    /// A store or data directory failure, or a pin of `peer` that is there
    /// but can't be read (nothing is changed then).
    pub fn unpair(&mut self, peer: &DeviceId) -> Result<UnpairOutcome> {
        self.unpair_with(peer, &[])
    }

    /// [`Self::unpair`], writing the meta rows `extra` in the same
    /// transaction that records the unpairing (and queues `pair.remove`),
    /// or on their own where nothing is recorded (C53: "Remove" records
    /// its erasing with the unpairing).
    #[allow(clippy::too_many_lines)] // one unpairing, its cases in order
    pub(super) fn unpair_with(
        &mut self,
        peer: &DeviceId,
        extra: &[(String, String)],
    ) -> Result<UnpairOutcome> {
        let alone = |me: &Self| -> Result<()> {
            for (k, v) in extra {
                me.store.set_meta(k, v)?;
            }
            Ok(())
        };
        let retiring = self.store.meta(&format!("{RETIRE}{peer}"))?.is_some();
        if !retiring && !self.peers.contains_key(peer) {
            self.reload_peers()?;
        }
        // Not loaded: not paired only when there is no pin at all. One that
        // can't be read, or names another device, is an error, never "not
        // paired" (its pin, grant and allowlisting would all stay), and
        // nothing is changed, the notes below included. The error says
        // the way out for a pin that will never read again: deleting the
        // file (`pin_trouble`).
        let trouble = |dir: &DataDir| {
            super::pin_hold::pin_trouble(dir, peer).map(|t| {
                invalid(format!(
                    "{}; nothing was changed. {} Then run this again.",
                    t.what, t.way_out
                ))
            })
        };
        if !retiring && !self.peers.contains_key(peer) {
            if let Some(e) = trouble(&self.dir) {
                return Err(e);
            }
            // There and readable, but not loaded (it was written just
            // now): still paired.
            if self.dir.load_peer(peer)?.is_some() {
                return Err(invalid(format!(
                    "the pairing record of {peer} could not be loaded; nothing was changed. Run this again"
                )));
            }
        }
        // A new key waiting for its re-check whose pin isn't verified: the
        // key is declined. Read before anything is changed.
        let declined = match pending_rotation(&self.store, peer)? {
            Some(p) => {
                if let Some(e) = trouble(&self.dir) {
                    return Err(e);
                }
                let verified = self
                    .pin_of(peer)?
                    .is_some_and(|s| s.record.safety_code_verified)
                    && !self.reverify_unrecorded(peer);
                (!verified).then_some(p)
            }
            None => None,
        };
        self.store.delete_meta(&format!("{UNPAIRED}{peer}"))?;
        self.store.delete_meta(&format!("{UNCONFIRMED}{peer}"))?;
        // Whatever it refused before is no longer counted against it.
        self.forget_refusals(peer)?;
        // The user unpairs it: no re-check is owed any more (`pin_hold`),
        // but only once it is gone or on its way out (`finish_forgetting`
        // clears the row of a retired device): a failure before then
        // leaves it owed.
        if let Some(p) = declined {
            let name = shown_name(&p.record);
            alone(self)?;
            self.decline_rotation(&p)?;
            // The user's unpairing all the same: a rotation of this
            // device's own key no longer waits for it (`own_rotation`).
            self.rotation_unpaired(peer, name);
            return Ok(UnpairOutcome::Declined);
        }
        if retiring {
            alone(self)?;
            self.finish_retirements()?;
            // Unpaired by the user before, and finished now.
            self.rotation_unpaired(peer, None);
            return Ok(UnpairOutcome::AlreadyUnpaired);
        }
        let Some(rec) = self.peers.get(peer).cloned() else {
            // No pin: the user's unpairing settles what was owed for it,
            // a hold left by a pin deleted meanwhile included.
            alone(self)?;
            self.reverify_recorded(peer)?;
            self.store
                .delete_meta(&format!("{}{peer}", super::pin_hold::PIN_HELD))?;
            return Ok(UnpairOutcome::AlreadyUnpaired);
        };
        if rec.enc_key_invalid() {
            // Nothing can be sealed to it, so it isn't told: forgotten here,
            // and taken off the relay allowlist. One transaction, as for a
            // `pair.remove`: the pair is either still whole, or on its way
            // out with the allowlist change queued (`finish_retirements`
            // goes on from there, now or at the next start).
            let mut rows = vec![
                (format!("{RELAY_REMOVE}{peer}"), allowlist_row(&rec.relay)),
                (
                    format!("{RETIRE}{peer}"),
                    json!({"reason": reason::PEER_UNPAIRED, "by": "self"}).to_string(),
                ),
            ];
            rows.extend_from_slice(extra);
            self.store.write_meta(
                &rows,
                &[
                    format!("{RELAY_ALLOW}{peer}"),
                    format!("{}{peer}", super::reverify::UNRECORDED),
                ],
            )?;
            self.finish_retirements()?;
            // The user unpaired it: a rotation of this device's own key no
            // longer waits for it (`own_rotation`).
            self.rotation_unpaired(peer, shown_name(&rec));
            return Ok(UnpairOutcome::Unpaired);
        }
        let id = new_envelope_id(now()).map_err(|e| RequesterError::Seal(e.to_string()))?;
        let mut out = Out::new(peer, "pair.remove", Map::new());
        out.meta = vec![
            (
                format!("{RETIRE}{peer}"),
                json!({"reason": reason::PEER_UNPAIRED, "by": "self", "keep": id.as_str()})
                    .to_string(),
            ),
            (format!("{RELAY_REMOVE}{peer}"), allowlist_row(&rec.relay)),
            (
                format!("{UNPAIR_SENT}{peer}"),
                json!({"name": shown_name(&rec), "id": id.as_str()}).to_string(),
            ),
        ];
        out.meta.extend_from_slice(extra);
        out.id = Some(id);
        self.store.delete_meta(&format!("{RELAY_ALLOW}{peer}"))?;
        self.queue(out)?;
        self.finish_retirements()?;
        self.rotation_unpaired(peer, shown_name(&rec));
        Ok(UnpairOutcome::Unpaired)
    }

    /// The local half of "erase my relay data" (#561), run only after the
    /// relay purged this device: every pair in `peers` is forgotten as an
    /// unpairing by this user (open tasks end `peer_unpaired`, by self),
    /// with no `pair.remove` or `peers.remove` queued (those were sent
    /// before the purge, or the purge made them moot). Relay allowlist
    /// changes still queued are dropped too.
    pub(super) fn retire_all_after_erase(
        &mut self,
        peers: &[DeviceId],
        all_relays: bool,
    ) -> Result<()> {
        for peer in peers {
            self.store.set_meta(
                &format!("{RETIRE}{peer}"),
                &json!({"reason": reason::PEER_UNPAIRED, "by": "self"}).to_string(),
            )?;
        }
        // With every relay erased, nothing is left to change on one, and a
        // pending key rotation is moot (left, it would queue a relay
        // allowlist change and reconnect to the relay). When some relay
        // failed these belong to pairs that are kept.
        if all_relays {
            // A pending rotation's old key is still held with its grant,
            // cards and import mark (until A's re-check, which will not
            // come): forgotten with the row.
            for p in pending_rotations(&self.store)? {
                if p.old != p.new {
                    self.forget_documents(&p.old)?;
                }
            }
            for prefix in [RELAY_ALLOW, RELAY_REMOVE, UNPAIR_SENT, ROTATION] {
                for (key, _) in self.store.meta_prefixed(prefix)? {
                    self.store.delete_meta(&key)?;
                }
            }
        }
        self.finish_retirements()
    }

    /// `peer` was paired (again) after an unpairing: drop what that
    /// unpairing left queued for it (its `pair.remove`, the relay
    /// `peers.remove`) and the note that it unpaired this device.
    pub(super) fn forget_unpairing(&self, peer: &DeviceId) -> Result<()> {
        // Called only as the pair is first loaded, before anything can be
        // queued for it: whatever is queued is the old pair's.
        self.store.outbox_drop_peer(peer.as_str(), None)?;
        self.store.delete_meta(&format!("{RELAY_REMOVE}{peer}"))?;
        self.store.delete_meta(&format!("{UNPAIRED}{peer}"))?;
        self.store.delete_meta(&format!("{UNPAIR_SENT}{peer}"))?;
        self.store.delete_meta(&format!("{UNCONFIRMED}{peer}"))?;
        // A new pair starts with no refusals counted.
        self.store
            .delete_meta(&format!("{}{peer}", super::outbox::REFUSING))?;
        Ok(())
    }

    /// The `unpair_sent` row of `peer` if `envelope_id` is its
    /// `pair.remove`: its key and the name it keeps.
    fn unpair_sent(
        &self,
        peer: &DeviceId,
        envelope_id: &str,
    ) -> Result<Option<(String, Option<String>)>> {
        let key = format!("{UNPAIR_SENT}{peer}");
        let Some(v) = self
            .store
            .meta(&key)?
            .and_then(|v| serde_json::from_str::<Value>(&v).ok())
        else {
            return Ok(None);
        };
        if v.get("id").and_then(Value::as_str) != Some(envelope_id) {
            return Ok(None);
        }
        let name = v.get("name").and_then(Value::as_str).map(str::to_owned);
        Ok(Some((key, name)))
    }

    /// The relay took `envelope_id` for `peer`, which is unpaired: if it is
    /// the `pair.remove`, it is on its way.
    pub(super) fn unpairing_pushed(&self, peer: &DeviceId, envelope_id: &str) -> Result<()> {
        if let Some((key, _)) = self.unpair_sent(peer, envelope_id)? {
            self.store.delete_meta(&key)?;
        }
        Ok(())
    }

    /// The relay refused `envelope_id` for good (`not_allowed`, or expired):
    /// if it is the `pair.remove` to `peer`, it is not retried (on
    /// `not_allowed` the other device has most likely unpaired this one
    /// too), but A is told, now and in the device list, that the other
    /// device may not have received it. Anything else is just dropped.
    pub(super) fn unpairing_refused(&self, peer: &DeviceId, envelope_id: &str) -> Result<()> {
        let Some((sent, name)) = self.unpair_sent(peer, envelope_id)? else {
            return Ok(());
        };
        let note = UnconfirmedUnpairing {
            peer: peer.clone(),
            name,
            at: now().to_string(),
        };
        batonly_core::elog!("batonly: note: {}", note.log_line());
        self.store.set_meta(
            &format!("{UNCONFIRMED}{peer}"),
            &json!({"name": note.name, "at": note.at}).to_string(),
        )?;
        self.store.delete_meta(&sent)?;
        Ok(())
    }

    /// Whether an envelope from `peer` sealed at `ts_ms` predates the
    /// pair as pinned now (pairing.md § Unpairing: such a `pair.remove` is
    /// of an earlier pair and is ignored).
    ///
    /// Both times are the peer's clock when the pin has the `ts` of the
    /// peer's last pairing envelope (`peer_paired_at_ms`, read from the
    /// file, as B's connector does): anything the peer sealed for an earlier
    /// pair is older on that clock, and anything since is not, however far
    /// its clock is from this one; a tie counts as since (#333). A pin made
    /// before that time was kept has only `paired_at`, this device's clock:
    /// the envelope then counts as earlier only if it is older by more than
    /// the envelope skew, so a peer whose clock is behind by up to that much
    /// is still unpaired (a wrong guess costs an unwanted unpairing, which
    /// pairing again repairs; the other way would leave a pair the peer
    /// thinks is gone).
    pub(super) fn sealed_before_pairing(&self, peer: &DeviceId, ts_ms: u64) -> bool {
        let sealed = i64::try_from(ts_ms).unwrap_or(i64::MAX);
        if let Some(at) = self
            .dir
            .load_peer(peer)
            .ok()
            .flatten()
            .and_then(|s| s.peer_paired_at_ms)
        {
            return sealed < i64::try_from(at).unwrap_or(i64::MAX);
        }
        self.peers
            .get(peer)
            .is_some_and(|r| sealed.saturating_add(SKEW_MS) < r.paired_at.unix_millis())
    }

    /// Whether `peer` is gone for good: being forgotten (its `RETIRE` row
    /// is recorded, as `pin_hold` counts it, even while it is still loaded
    /// in this process), or not loaded with no pin file (forgotten on an
    /// unpairing or a key rotation, which also drops its relay allowlist
    /// entry). Not a pin that can't be read now (`pin_hold`), nor one that
    /// reads but this process has not loaded yet. A store that can't be
    /// read counts as not forgotten.
    #[must_use]
    pub fn peer_forgotten(&self, peer: &DeviceId) -> bool {
        self.retiring().is_ok_and(|r| r.contains(peer))
            || (!self.peers.contains_key(peer) && matches!(self.dir.load_peer(peer), Ok(None)))
    }

    /// Dismiss the notice that `peer` unpaired this device.
    ///
    /// # Errors
    ///
    /// The store fails.
    pub fn dismiss_unpaired(&self, peer: &DeviceId) -> Result<()> {
        self.store.delete_meta(&format!("{UNCONFIRMED}{peer}"))?;
        Ok(self.store.delete_meta(&format!("{UNPAIRED}{peer}"))?)
    }

    /// Re-check a device whose key rotated (`batonly pair confirm`, the
    /// app's "Re-check" on a changed safety code): starts a
    /// re-verification with the new key. A code computed from the keys is
    /// not a re-check (pairing.md § Key rotation); when the fresh words
    /// match on both screens, the new key is trusted
    /// ([`Self::rotation_reverified`]).
    ///
    /// # Errors
    ///
    /// `new` is not waiting for a re-check, or the re-verification cannot
    /// start.
    pub fn confirm_peer(&mut self, new: &DeviceId) -> Result<ReverifyView> {
        self.finish_retirements()?;
        pending_rotation(&self.store, new)?
            .ok_or_else(|| invalid(format!("{new} is not waiting for a safety code re-check")))?;
        if self.pin_of(new)?.is_none() {
            return Err(invalid(format!(
                "{new} has no pinned key (its peer file was deleted); pair again"
            )));
        }
        self.reload_peers()?;
        self.reverify_start(new)
    }

    /// A re-verification with `new` matched on this device: if it is the
    /// new key of a rotation, trust it. The old key's grant and cards are
    /// forgotten, what A noted of its grants goes on under the new key
    /// ([`Self::carry_grant_notes`]), and its cards are asked for (also a
    /// nudge for what it holds back until then: its re-issued grant).
    pub(super) fn rotation_reverified(&mut self, new: &DeviceId) -> Result<()> {
        let Some(p) = pending_rotation(&self.store, new)? else {
            return Ok(());
        };
        if let Some(stored) = self.pin_of(new)? {
            self.store.set_meta(
                &format!("{RELAY_ALLOW}{new}"),
                &allowlist_row(&stored.record.relay),
            )?;
        }
        self.store.delete_meta(&format!("{RELAY_REMOVE}{new}"))?;
        self.retire_replaced(&p)?;
        self.store.delete_meta(&format!("{ROTATION}{new}"))?;
        self.reload_peers()?;
        // Held by this device's own key change (#958): allowed under the
        // new ID now if it is current, else once it is.
        self.held_allow_released(None)?;
        if let Err(e) = self.request_cards(new) {
            batonly_core::elog!("batonly: asking {new} for its cards: {e}");
        }
        Ok(())
    }

    /// A confirmed rotation: what A noted of the old key's grants goes on
    /// under the new one ([`Self::carry_grant_notes`]), and so does what
    /// it remembers of its agents ([`Self::carry_agent_memory`]); the old key's
    /// grant and cards are forgotten. Not when the device came back to the
    /// key it replaces (it moved to another key and back before A
    /// re-checked either): that key's grant, cards and notes are its own,
    /// and stay as they are.
    fn retire_replaced(&self, p: &PendingRotation) -> Result<()> {
        if p.old == p.new {
            return Ok(());
        }
        self.carry_grant_notes(&p.old, &p.new)?;
        self.carry_agent_memory(&p.old, &p.new)?;
        self.forget_documents(&p.old)
    }

    /// "The codes don't match": forget the unverified new key and the old
    /// key's grant and cards, and whatever the new key sent meanwhile (its
    /// grant and cards, what A noted of its grants). Nothing is sent to
    /// either key.
    fn decline_rotation(&mut self, p: &PendingRotation) -> Result<()> {
        let new = &p.new;
        self.store.delete_meta(&format!("{RELAY_ALLOW}{new}"))?;
        // It was allowlisted for the re-check: off again.
        self.store.set_meta(
            &format!("{RELAY_REMOVE}{new}"),
            &allowlist_row(&p.record.relay),
        )?;
        self.peers.remove(new);
        self.dir.remove_peer(new)?;
        self.forget_documents(&p.old)?;
        if p.old != *new {
            self.forget_documents(new)?;
        }
        self.reverify_recorded(new)?;
        // Never marked (a rotated key starts unmarked): what it took on of
        // the device's history moves with the pair that is gone.
        self.forget_mark(new, false, super::own_device::BY_UNPAIRED)?;
        self.store
            .delete_meta(&format!("{}{new}", super::pin_hold::PIN_HELD))?;
        // A session with it is over.
        self.forget_reverify(new);
        self.store.delete_meta(&format!("{ROTATED_AT}{new}"))?;
        self.store.delete_meta(&format!("{ROTATION}{new}"))?;
        // Declined: nothing is held for it any more (its removal is queued
        // above, under whichever ID is current).
        for (k, _) in self.store.meta_prefixed(&format!("{ALLOW_HELD}{new}/"))? {
            self.store.delete_meta(&k)?;
        }
        Ok(())
    }

    /// A confirmed rotation: what A remembers about the agents of B's
    /// old key (the last `isolation` seen, notices not yet dismissed)
    /// carries over to its new key, which is the same B. Rows the new key
    /// already has win: a flip across the rotation was already noticed
    /// when the new key's card arrived (`isolation_rows` reads the old
    /// key's value for a pending rotation's new key), and a notice the
    /// user dismissed since stays dismissed. An `agent_became_shared`
    /// notice that a flip back would withdraw is not carried to a new key
    /// whose card says `per_requester` again.
    fn carry_agent_memory(&self, old: &DeviceId, new: &DeviceId) -> Result<()> {
        use crate::model::notice::AGENT_BECAME_SHARED;
        let from = format!("{ISOLATION}{old}/");
        for (k, v) in self.store.meta_prefixed(&from)? {
            let to = format!("{ISOLATION}{new}/{}", &k[from.len()..]);
            if self.store.meta(&to)?.is_none() {
                self.store.set_meta(&to, &v)?;
            }
        }
        let from = format!("{AGENT_NOTICE}{old}/");
        for (k, v) in self.store.meta_prefixed(&from)? {
            let rest = &k[from.len()..];
            let to = format!("{AGENT_NOTICE}{new}/{rest}");
            if self.store.meta(&to)?.is_some() {
                continue;
            }
            if let Some((agent, code)) = rest.rsplit_once('/')
                && code == AGENT_BECAME_SHARED
            {
                let withdrawable = serde_json::from_str::<Value>(&v)
                    .ok()
                    .is_none_or(|n| n.get("sent_while_shared") != Some(&Value::Bool(true)));
                let now = self.store.meta(&format!("{ISOLATION}{new}/{agent}"))?;
                if withdrawable && now.as_deref() == Some("per_requester") {
                    continue;
                }
            }
            self.store.set_meta(&to, &v)?;
        }
        Ok(())
    }

    /// Delete the grant and Agent Cards `peer` sent, what A noted of its
    /// grants (the notice of a grant that offered more, and what A last
    /// saw granted per agent), what A remembers about its agents (the last
    /// `isolation` seen, their notices, #425), A's approvals of its Mode 3
    /// sandboxes, and the mark that its pairing bookkeeping was imported
    /// (so a new pairing is imported again).
    fn forget_documents(&self, peer: &DeviceId) -> Result<()> {
        self.store.delete_meta(&format!("{GRANT}{peer}"))?;
        self.forget_grant_notes(peer)?;
        for prefix in [CARD, ISOLATION, AGENT_NOTICE] {
            for (k, _) in self.store.meta_prefixed(&format!("{prefix}{peer}/"))? {
                self.store.delete_meta(&k)?;
            }
        }
        self.store.delete_meta(&format!("{IMPORTED}{peer}"))?;
        // A's approvals of its sandboxes are for this device ID: a device
        // paired again, or its new key, is approved anew (#763).
        for (k, _) in self
            .store
            .meta_prefixed(&format!("{}{peer}/", crate::mode3::approval::APPROVAL))?
        {
            self.store.delete_meta(&k)?;
        }
        // Its key requests are kept only while it is a peer (audit M2-08).
        for (k, _) in self
            .store
            .meta_prefixed(&format!("{}{peer}/", super::mode2::CREDREQ))?
        {
            self.store.delete_meta(&k)?;
        }
        Ok(())
    }

    /// Whether `peer` is the old or the new key of a rotation waiting for
    /// A's re-check, is not paired, or its pinned encryption key can't be
    /// used ([`key_unusable`]): then nothing is sent to it.
    pub(super) fn refuse_unverified(&self, peer: &DeviceId) -> Result<()> {
        for p in pending_rotations(&self.store)? {
            if &p.new == peer || &p.old == peer {
                let name = p
                    .record
                    .name
                    .as_deref()
                    .and_then(crate::cards::clean_device_name)
                    .unwrap_or_else(|| "This device".to_owned());
                return Err(invalid(format!(
                    "{name}'s safety code changed (it moved to a new device key). Re-check it with the other person first: run `batonly pair confirm {}` (or re-check it in the app) and compare the fresh safety words",
                    p.new
                )));
            }
        }
        let Some(rec) = self.peers.get(peer) else {
            // "Not paired" only without a pin: one that can't be read
            // says so.
            return Err(self.not_loaded(peer));
        };
        // A pair whose interrupted re-verification could not be recorded
        // counts as flagged, whatever its file says.
        if !rec.may_be_served() || self.reverify_unrecorded(peer) {
            let name = rec
                .name
                .as_deref()
                .and_then(crate::cards::clean_device_name)
                .unwrap_or_else(|| "This device".to_owned());
            return Err(invalid(format!(
                "{name} is not verified (a safety code check failed or did not finish). Re-verify with both of you present (`batonly pair verify {peer}`), or unpair and pair again in person"
            )));
        }
        if rec.enc_key_invalid() {
            return Err(key_unusable(rec));
        }
        Ok(())
    }

    /// Pin `peer` as a verified pair, in memory only (no peer file): for
    /// tests of what a paired device is sent or minted.
    #[cfg(test)]
    pub(crate) fn pin_in_memory(&mut self, peer: &DeviceId) {
        let record = PeerRecord {
            device_id: peer.clone(),
            name: None,
            enc_key: self.identity.enc_keys.current_statement().clone(),
            relay: "ws://127.0.0.1:1/v1/ws".into(),
            versions: vec![1],
            features: Vec::new(),
            paired_at: now(),
            safety_code: batonly_core::pairing::SafetyCode::from_hash(&[0; 64]),
            safety_code_verified: true,
            safety_code_version: 2,
            safety_code_verified_at: None,
            role: batonly_core::pairing::Role::Joiner,
            own_device: false,
            joined_by_link: false,
        };
        self.peers.insert(peer.clone(), record);
    }

    /// The meta rows that record a verified `pair.remove` from `peer`.
    pub(super) fn plan_unpaired_by(&self, peer: &DeviceId) -> Vec<(String, String)> {
        let rec = self.peers.get(peer);
        let mut rows = vec![(
            format!("{RETIRE}{peer}"),
            json!({"reason": reason::PEER_UNPAIRED, "by": "peer"}).to_string(),
        )];
        if let Some(rec) = rec {
            rows.push((format!("{RELAY_REMOVE}{peer}"), allowlist_row(&rec.relay)));
        }
        rows.push((
            format!("{UNPAIRED}{peer}"),
            json!({"name": rec.and_then(|r| r.name.as_deref().and_then(crate::cards::clean_device_name)), "at": now()}).to_string(),
        ));
        rows
    }

    /// Check `identity.update {"rotate": …}` from the pinned `peer` and
    /// return the meta rows that record it, or why it is refused (with
    /// the rows to record even so).
    pub(super) fn plan_rotation(
        &self,
        peer: &DeviceId,
        rotate: &Value,
    ) -> std::result::Result<Vec<(String, String)>, RotationRefused> {
        let r = Rotation::verify(rotate, peer).map_err(|e| RotationRefused::only(e.to_string()))?;
        let now = now();
        if r.at.unix_millis() > now.unix_millis().saturating_add(SKEW_MS) {
            return Err(RotationRefused::only(
                "its time is ahead of this computer's clock",
            ));
        }
        let pinned_at = self
            .store
            .meta(&format!("{ROTATED_AT}{peer}"))
            .map_err(|e| RotationRefused::only(e.to_string()))?;
        if let Some(prev) = pinned_at.and_then(|p| p.parse::<Timestamp>().ok())
            && r.at <= prev
        {
            return Err(RotationRefused::only(
                "it is not newer than the rotation that pinned this key",
            ));
        }
        let old = self
            .peers
            .get(peer)
            .ok_or_else(|| RotationRefused::only("the old key is not paired"))?;
        let me = self.device_id();
        let earlier = pending_rotation(&self.store, peer)
            .map_err(|e| RotationRefused::only(e.to_string()))?;
        let pending = self
            .store
            .meta(&format!("{ROTATION}{}", r.new))
            .map_err(|e| RotationRefused::only(e.to_string()))?;
        // A key that is already paired, or whose pin is there but can't be
        // read (never written over), is not taken. The old key signed its
        // move away all the same, so it is treated as compromised at once,
        // as on any rotation: forgotten, with its grant and cards, and
        // taken off the relay allowlist. Nothing of the new key's changes.
        let taken = if r.new == me || self.peers.contains_key(&r.new) || pending.is_some() {
            Some("the new key is already paired".to_owned())
        } else {
            match self.dir.load_peer(&r.new) {
                Ok(None) => None,
                Ok(Some(_)) => Some("the new key is already paired".to_owned()),
                Err(e) => Some(format!(
                    "the pairing record of the new key can't be read ({e})"
                )),
            }
        };
        if let Some(why) = taken {
            let mut rows = vec![
                (
                    format!("{RETIRE}{peer}"),
                    json!({
                        "reason": reason::PEER_KEY_ROTATED,
                        "forget": true,
                        // A key waiting for its re-check: the last verified
                        // key's grant and cards, kept for it, go too.
                        "forget_old": earlier.as_ref().map(|p| p.old.as_str()),
                    })
                    .to_string(),
                ),
                (format!("{RELAY_REMOVE}{peer}"), allowlist_row(&old.relay)),
            ];
            if earlier.is_some() {
                // Its own rotation row goes (an empty row is dropped by
                // `finish_retirements`).
                rows.push((format!("{ROTATION}{peer}"), String::new()));
            }
            return Err(RotationRefused {
                why: format!("{why}; the old key is no longer trusted, pair again"),
                rows,
            });
        }
        let mut record = old.clone();
        record.device_id = r.new.clone();
        record.enc_key = r.enc_key.clone();
        record.paired_at = now;
        // The words last compared stay; nothing is computed from the new
        // key. Unverified until a re-verification with it matches.
        record.safety_code_verified = false;
        // Nor let in by a link any more: a key change needs the words
        // (invite.md § Steps, 4: it clears the mark with the check).
        record.joined_by_link = false;
        // The new key starts unmarked (pairing.md § Key rotation, step 2):
        // the own-device mark is never carried over, and a note tells the
        // user the key change cleared it.
        record.own_device = false;
        let cleared = self
            .plan_cleared_by_rotation(old, &r.new)
            .map_err(RotationRefused::only)?;
        let record =
            serde_json::to_value(&record).map_err(|e| RotationRefused::only(e.to_string()))?;
        // A key still waiting for its re-check that rotates again: the new
        // rotation replaces its row (an empty row is dropped by
        // `finish_retirements`), and still names the last verified key as
        // the old one, whose grant and cards show the agents meanwhile.
        let shown_old = earlier.as_ref().map_or(peer, |p| &p.old);
        let mut rows = Vec::new();
        if earlier.is_some() {
            rows.push((format!("{ROTATION}{peer}"), String::new()));
        }
        rows.extend([
            (
                format!("{ROTATION}{}", r.new),
                json!({"old": shown_old, "at": r.at, "record": record, "pinned": false})
                    .to_string(),
            ),
            (format!("{ROTATED_AT}{}", r.new), r.at.to_string()),
            (
                format!("{RETIRE}{peer}"),
                // A key that rotates away before A re-checked it was never
                // trusted: what it sent goes with it (`unconfirmed`).
                // Not the last verified key waiting for its own re-check
                // (the device came back to it): what that key sent is what
                // A holds from the device, and stays until its successor
                // is confirmed or declined.
                json!({
                    "reason": reason::PEER_KEY_ROTATED,
                    "unconfirmed": earlier.as_ref().is_some_and(|p| p.old != *peer),
                })
                .to_string(),
            ),
            (format!("{RELAY_REMOVE}{peer}"), allowlist_row(&old.relay)),
            // The new key is allowlisted at once, so the re-check can run. A
            // removal still queued for it (it was a key of this device
            // before, and the device comes back to it) is dropped: an empty
            // row is no change, and would otherwise undo this later.
            (format!("{RELAY_REMOVE}{}", r.new), String::new()),
            (format!("{RELAY_ALLOW}{}", r.new), allowlist_row(&old.relay)),
        ]);
        rows.extend(cleared);
        Ok(rows)
    }

    /// Carry out what was recorded (module docs): pin the new key of each
    /// pending rotation unverified, then forget each retired peer: end its
    /// open tasks, drop what is still queued for it, delete its pin and,
    /// on unpairing, its grant and cards. Safe to run again at any point.
    ///
    /// # Errors
    ///
    /// A store or data directory failure; what is left is done next time.
    pub fn finish_retirements(&mut self) -> Result<()> {
        // Every peer being forgotten is out of memory first, whatever fails
        // below: nothing is queued for it or taken from it meanwhile.
        for peer in self.retiring()? {
            self.peers.remove(&peer);
        }
        for (key, v) in self.store.meta_prefixed(ROTATION)? {
            // One rotation that can't be carried out now (its new key's pin
            // can't be read, say) holds up neither the others nor the
            // forgetting below; it is tried again next time.
            if let Err(e) = self.finish_rotation(&key, &v) {
                batonly_core::elog!(
                    "batonly: a key rotation waits: {}",
                    untrusted(&e.to_string())
                );
            }
        }
        self.finish_forgetting()
    }

    /// One pending rotation's row (`key`, `v`) of [`Self::finish_retirements`].
    fn finish_rotation(&mut self, key: &str, v: &str) -> Result<()> {
        let Some(p) = key[ROTATION.len()..]
            .parse::<DeviceId>()
            .ok()
            .and_then(|new| rotation_from(&new, v))
        else {
            self.store.delete_meta(key)?;
            return Ok(());
        };
        let was_pinned = serde_json::from_str::<Value>(v)
            .ok()
            .and_then(|v| v.get("pinned").and_then(Value::as_bool))
            .unwrap_or(false);
        match self.pin_of(&p.new)? {
            None if was_pinned => {
                // Its peer file was deleted by hand: declined.
                self.decline_rotation(&p)?;
            }
            None => {
                // A key pinned by a rotation starts unmarked, whatever the
                // row holds (`rotation_from` says so too).
                let mut record = p.record.clone();
                record.own_device = false;
                self.dir.save_peer(&StoredPeer {
                    record: record.clone(),
                    last_seq_sent: 0,
                    last_seq_received: 0,
                    seen: Vec::new(),
                    peer_paired_at_ms: None,
                })?;
                // A peer from now on, so the re-check can run.
                self.peers.insert(p.new.clone(), record);
                let mut v: Value = serde_json::from_str(v).map_err(|e| invalid(e.to_string()))?;
                v["pinned"] = json!(true);
                self.store.set_meta(key, &v.to_string())?;
                batonly_core::elog!(
                    "batonly: WARNING: the safety code changed for {}: it says it moved to a new device key {}. \
                         Nothing is sent to it until you re-check it with the other person: run `batonly pair confirm {}` \
                         and compare the fresh safety words; if they don't match, `batonly pair remove {}` and pair again. {}",
                    p.old,
                    p.new,
                    p.new,
                    p.new,
                    key_change_not_them(&p.new)
                );
            }
            // Confirmed, cut short before the pending entry went.
            Some(s) if s.record.safety_code_verified && !self.reverify_unrecorded(&p.new) => {
                self.retire_replaced(&p)?;
                self.store.delete_meta(key)?;
            }
            Some(_) => {}
        }
        Ok(())
    }

    /// Forget each retired peer ([`Self::finish_retirements`]).
    fn finish_forgetting(&mut self) -> Result<()> {
        for (key, v) in self.store.meta_prefixed(RETIRE)? {
            let Ok(peer) = key[RETIRE.len()..].parse::<DeviceId>() else {
                self.store.delete_meta(&key)?;
                continue;
            };
            // Out of memory first: nothing is queued for it even if a later
            // step fails (`reload_peers` leaves it out while this row stays).
            self.peers.remove(&peer);
            // A later pair with this device starts from its own file.
            self.reverify_recorded(&peer)?;
            let v: Value = serde_json::from_str(&v).unwrap_or(Value::Null);
            let why = v
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or(reason::PEER_UNPAIRED)
                .to_owned();
            // Who unpaired (`reason_params.by`): rows written before it
            // was recorded say so by B's unpaired-by-peer notice.
            let by = v.get("by").and_then(Value::as_str).map_or_else(
                || {
                    let notice = self.store.meta(&format!("{UNPAIRED}{peer}"));
                    if matches!(notice, Ok(Some(_))) {
                        "peer"
                    } else {
                        "self"
                    }
                },
                |b| if b == "peer" { "peer" } else { "self" },
            );
            let mut params = Map::new();
            if why == reason::PEER_UNPAIRED {
                params.insert("by".into(), json!(by));
            } else if why == reason::PEER_KEY_ROTATED {
                // B moved to a new key (A's own rotation is B's report).
                params.insert("by".into(), json!("peer"));
            }
            self.end_tasks(&peer, &why, &params)?;
            let keep = v.get("keep").and_then(Value::as_str);
            self.store.outbox_drop_peer(peer.as_str(), keep)?;
            // An allowlisting still queued for it (a rotated key waiting
            // for its re-check) must not put it back after its removal.
            self.store.delete_meta(&format!("{RELAY_ALLOW}{peer}"))?;
            for prefix in [super::enc_key::ENC_KEY_SENT, super::enc_key::ENC_KEY_USED] {
                self.store.delete_meta(&format!("{prefix}{peer}"))?;
            }
            // What was kept about reading its tasks again (refetch.rs).
            self.forget_refetches(&peer)?;
            // The record goes, and its own-device mark with it; its
            // history goes on with the new key of an accepted rotation, or
            // is kept with the pairs that are gone.
            let forget = v.get("forget").and_then(Value::as_bool) == Some(true);
            let handed_on = why == reason::PEER_KEY_ROTATED && !forget;
            let by = if why == reason::PEER_UNPAIRED {
                super::own_device::BY_UNPAIRED
            } else {
                super::own_device::CLEARED_BY_KEY_ROTATION
            };
            self.forget_mark(&peer, handed_on, by)?;
            // No re-check is owed by a device that is gone, and its
            // re-verification state goes: a new pairing starts clean.
            self.store
                .delete_meta(&format!("{}{peer}", super::pin_hold::PIN_HELD))?;
            self.forget_reverify(&peer);
            self.dir.remove_peer(&peer)?;
            // A rotation's old grant and cards still show B's agents as
            // unverified; they go when the rotation is confirmed or declined.
            // Not those of a key that was itself still waiting for A's
            // re-check (`unconfirmed`): the last verified key's are what
            // is shown, and a later rotation back to that key starts from
            // nothing it sent. The exception is the last verified key
            // waiting for its own re-check (the device came back to it,
            // then moved on again): it is not marked `unconfirmed`, and
            // what it sent stays like any rotation's old key's. A refused
            // rotation leaves nothing to confirm (`forget`): they go now.
            let unconfirmed = v.get("unconfirmed").and_then(Value::as_bool) == Some(true);
            let forget = v.get("forget").and_then(Value::as_bool) == Some(true);
            if let Some(old) = v
                .get("forget_old")
                .and_then(Value::as_str)
                .and_then(|o| o.parse::<DeviceId>().ok())
            {
                self.forget_documents(&old)?;
            }
            if why == reason::PEER_UNPAIRED || unconfirmed || forget {
                self.forget_documents(&peer)?;
            }
            if forget {
                // A key pinned by a rotation, then refused its own: the
                // time of the rotation that pinned it has nothing left to
                // guard.
                self.store.delete_meta(&format!("{ROTATED_AT}{peer}"))?;
            }
            self.store.delete_meta(&key)?;
        }
        // Mode 3 runs only between own devices: what a withdrawn mark, a
        // flagged pair or a changed card no longer allows ends here. A
        // failure is not this unpairing's or rotation's: the next pass
        // (the next sync, the next start) does what is left, and every
        // Mode 3 check refuses meanwhile.
        if let Err(e) = self.end_mode3_unheld() {
            batonly_core::elog!("batonly: ending Mode 3 tasks that may no longer run: {e}");
        }
        Ok(())
    }

    /// End `peer`'s open tasks with `why`: A can no longer follow them.
    /// Their Mode 2 keys are deleted as for any ended task.
    fn end_tasks(&self, peer: &DeviceId, why: &str, params: &Map<String, Value>) -> Result<()> {
        self.end_tasks_except(peer, why, params, true, &std::collections::HashSet::new())
    }

    /// [`Self::end_tasks`], leaving the tasks in `keep` (by local ID) as
    /// they are, and the undelivered ones too unless `undelivered`
    /// (`own_rotation`: those end with their own cause).
    pub(super) fn end_tasks_except(
        &self,
        peer: &DeviceId,
        why: &str,
        params: &Map<String, Value>,
        undelivered: bool,
        keep: &std::collections::HashSet<String>,
    ) -> Result<()> {
        // Undelivered ones too (the store counts them as finished, but with
        // no state their Mode 2 keys would stay live until their deadline).
        let undelivered: Vec<_> = if undelivered {
            self.store
                .tasks()?
                .into_iter()
                .filter(|t| t.state.is_none() && t.delivery == DeliveryState::Expired)
                .collect()
        } else {
            Vec::new()
        };
        let open = self.store.open_tasks()?;
        for mut t in open.into_iter().chain(undelivered) {
            if Self::task_peer(&t).ok().as_ref() != Some(peer)
                || keep.contains(&t.local_id)
                || t.state.is_some_and(TaskState::is_terminal)
                // Ended by A before it was sent: it keeps that outcome.
                || (t.state.is_none()
                    && t.reason.as_deref() == Some(reason::MODE3_NEEDS_OWN_DEVICE))
            {
                continue;
            }
            t.state = Some(TaskState::Canceled);
            t.set_reason(Some(why.to_owned()), params.clone());
            t.waiting_on = None;
            t.waiting_until = None;
            t.timeline.push(TimelineEntry {
                at: crate::clock::rfc3339(now_ms()),
                speaker: Speaker::System,
                text: reason::explain_for(why, params)
                    .unwrap_or("Ended.")
                    .to_owned(),
            });
            t.touch();
            self.store.put_task(&t)?;
        }
        Ok(())
    }

    /// Whether `peer` is being forgotten or was (not a paired peer).
    pub(super) fn retired(&self, peer: &DeviceId) -> bool {
        !self.peers.contains_key(peer)
    }

    /// Peers with a forgetting still to finish; [`Self::reload_peers`]
    /// leaves them out.
    pub(super) fn retiring(&self) -> Result<Vec<DeviceId>> {
        Ok(self
            .store
            .meta_prefixed(RETIRE)?
            .into_iter()
            .filter_map(|(k, _)| k[RETIRE.len()..].parse().ok())
            .collect())
    }

    /// The relays named by queued allowlist changes, each once.
    pub(super) fn pending_allowlist_relays(&self) -> Vec<String> {
        let mut relays = Vec::new();
        for prefix in [RELAY_REMOVE, RELAY_ALLOW] {
            for (_, v) in self.store.meta_prefixed(prefix).unwrap_or_default() {
                let relay = serde_json::from_str::<Value>(&v)
                    .ok()
                    .and_then(|v| v.get("relay")?.as_str().map(str::to_owned));
                if let Some(relay) = relay
                    && !relays.contains(&relay)
                {
                    relays.push(relay);
                }
            }
        }
        relays
    }

    /// The first relay named by a queued allowlist change.
    pub(super) fn pending_allowlist_relay(&self) -> Option<String> {
        self.pending_allowlist_relays().into_iter().next()
    }

    /// Allow again the paired devices a relay's `peers.list` (`listed`)
    /// lacks, as after the relay lost its database or moved (#489). Only a
    /// device this requester has loaded (so paired, not being forgotten)
    /// is allowed, and not one with a removal or an allow still queued
    /// (the queue makes those), a key pending its re-check, or an allow
    /// held for this device's own key change (#958). A refusal from the relay stops it for this
    /// connection without an error; it is tried again on the next one.
    ///
    /// # Errors
    ///
    /// The connection failed.
    pub(crate) async fn resend_missing_allows(
        &self,
        client: &mut Client,
        listed: &[String],
    ) -> Result<()> {
        // A key not re-checked yet gets no place on the allowlist (#958):
        // a peer's new key pending its re-check, and a peer whose allow
        // this device's own key change holds back, are left out.
        // (Unlike the connector, this loads unverified pins too; these two
        // sets are exactly what is unverified and held.)
        let pending: Vec<DeviceId> = pending_rotations(&self.store)?
            .into_iter()
            .map(|r| r.new)
            .collect();
        let held: Vec<DeviceId> = held_allows(&self.store)?
            .into_iter()
            .filter(|h| !h.released)
            .map(|h| h.peer)
            .collect();
        let mut ids: Vec<&DeviceId> = self
            .peers
            .keys()
            .filter(|id| !listed.iter().any(|l| l == &id.to_string()))
            .filter(|id| !pending.contains(id) && !held.contains(id))
            .collect();
        ids.sort();
        for id in ids {
            let queued = [RELAY_REMOVE, RELAY_ALLOW].iter().any(|p| {
                self.store
                    .meta(&format!("{p}{id}"))
                    .ok()
                    .flatten()
                    .is_some()
            });
            if queued {
                continue;
            }
            match client.peers_allow(id).await {
                Ok(()) => {}
                Err(ClientError::Relay { message, .. }) => {
                    batonly_core::elog!(
                        "batonly: relay allowlist for {id}: {}; trying again on the next connection",
                        batonly_core::log::untrusted(&message)
                    );
                    return Ok(());
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    /// Make the queued relay allowlist changes over `client`. A refusal
    /// keeps the change and tries it again in a minute, without holding
    /// up the others.
    ///
    /// # Errors
    ///
    /// The connection failed.
    pub(super) async fn apply_allowlist(&self, client: &mut Client) -> Result<()> {
        let now = now_ms();
        for (prefix, allow) in [(RELAY_REMOVE, false), (RELAY_ALLOW, true)] {
            for (key, v) in self.store.meta_prefixed(prefix)? {
                let Some(mut v) = serde_json::from_str::<Value>(&v)
                    .ok()
                    .filter(Value::is_object)
                else {
                    self.store.delete_meta(&key)?;
                    continue;
                };
                if v.get("due").and_then(Value::as_u64).unwrap_or(0) > now {
                    continue;
                }
                let Ok(id) = key[prefix.len()..].parse::<DeviceId>() else {
                    self.store.delete_meta(&key)?;
                    continue;
                };
                let r = if allow {
                    client.peers_allow(&id).await
                } else {
                    client.peers_remove(&id).await
                };
                match r {
                    Ok(()) => self.store.delete_meta(&key)?,
                    Err(ClientError::Relay { message, .. }) => {
                        batonly_core::elog!(
                            "batonly: relay allowlist for {id}: {}; trying again later",
                            batonly_core::log::untrusted(&message)
                        );
                        v["due"] = json!(now.saturating_add(ALLOWLIST_RETRY_MS));
                        self.store.set_meta(&key, &v.to_string())?;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::assert_is_empty)]
pub(crate) mod tests {
    use batonly_core::crypto::{DeviceIdentity, DeviceKey, EncKeyStatement};
    use batonly_core::envelope::{
        ErrorCode, OpenContext, Opened, Payload, ReceiverState, SealParams, no_provisional,
        seal_payload,
    };
    use batonly_core::pairing::{Role, SafetyCode};

    use super::*;
    use crate::requester::{Received, SendTask};

    const RELAY: &str = "ws://127.0.0.1:4100/v1/ws";

    #[test]
    fn an_unconfirmed_unpairing_logs_the_name_escaped() {
        let note = |name: Option<&str>| UnconfirmedUnpairing {
            peer: DeviceKey::generate().unwrap().device_id(),
            name: name.map(str::to_owned),
            at: "2026-11-20T00:00:00Z".into(),
        };
        let line = note(Some("Bob\n2026-11-20T00:00:00.000Z forged\u{1b}[2J")).log_line();
        assert!(!line.contains('\n') && !line.contains('\u{1b}'), "{line}");
        assert!(line.contains(r#"for "Bob\n2026-11-20"#), "{line}");
        assert!(line.contains(r"forged\u{1b}[2J"), "{line}");
        // The message the app shows keeps the name as it is.
        let plain = note(Some("Bob's Mac")).message();
        assert!(plain.contains("for Bob's Mac,"), "{plain}");
        assert!(note(None).log_line().contains("for the other device,"));
    }

    #[test]
    fn the_relay_host_is_shown_without_scheme_or_path() {
        assert_eq!(
            relay_host("wss://relay.batonly.ai/v1/ws"),
            "relay.batonly.ai"
        );
        assert_eq!(relay_host(RELAY), "127.0.0.1:4100");
    }

    /// A device B: its identity, key and current encryption key statement.
    pub(crate) struct B {
        pub(crate) key: DeviceKey,
        pub(crate) enc: EncKeyStatement,
        pub(crate) ident: DeviceIdentity,
        seq: u64,
    }

    impl B {
        pub(crate) fn new() -> Self {
            let ident = DeviceIdentity::generate(Timestamp::now()).unwrap();
            let key = DeviceKey::from_seed(&ident.device.seed());
            let enc = ident.enc_keys.current_statement().clone();
            Self {
                key,
                enc,
                ident,
                seq: 0,
            }
        }

        /// A device whose encryption key statement names `enc_pk` (one
        /// nothing can be sealed to, as an earlier build could pin).
        pub(crate) fn with_enc_pk(enc_pk: &[u8; 32]) -> Self {
            let mut b = Self::new();
            b.enc = EncKeyStatement::sign(&b.key, enc_pk, Timestamp::now());
            b
        }

        pub(crate) fn id(&self) -> DeviceId {
            self.key.device_id()
        }

        /// The payloads of `kind` A has queued for this device, opened.
        pub(crate) fn queued(&self, a: &Requester, kind: &str) -> Vec<(String, Opened)> {
            let me = self.id();
            let from = a.device_id();
            let paired = |d: &DeviceId| *d == from;
            a.store
                .outbox_pending()
                .unwrap()
                .into_iter()
                .filter(|e| e.peer == me.as_str())
                .filter_map(|e| {
                    let o = batonly_core::envelope::open(
                        &e.bytes,
                        &OpenContext {
                            me: &me,
                            keys: &self.ident.enc_keys,
                            is_paired: &paired,
                            provisional: &no_provisional,
                            state: &ReceiverState::default(),
                            now: now(),
                        },
                    )
                    .ok()?;
                    (o.payload.kind == kind).then_some((e.envelope_id, o))
                })
                .collect()
        }

        /// An envelope of `kind` from this device to A.
        pub(crate) fn envelope(&mut self, a: &Requester, kind: &str, body: Value) -> Value {
            self.envelope_at(a, kind, body, now())
        }

        /// [`Self::envelope`], sealed at `now`.
        fn envelope_at(&mut self, a: &Requester, kind: &str, body: Value, now: Timestamp) -> Value {
            self.seq += 1;
            let Value::Object(body) = body else {
                panic!("an object")
            };
            seal_payload(
                &SealParams {
                    sender: &self.key,
                    to: &a.device_id(),
                    recipient_enc_pk: &a.identity.enc_keys.current().secret.public_key(),
                    id: new_envelope_id(now).unwrap(),
                    ts: u64::try_from(now.unix_millis()).unwrap(),
                    ttl: 3600,
                },
                &Payload::new(self.seq, kind, body),
            )
            .unwrap()
            .to_value()
        }
    }

    /// A's requester with `b` pinned (as pairing leaves it), and an open
    /// task to it.
    pub(crate) fn a_paired_with(dir: &std::path::Path, b: &B) -> Requester {
        pin(dir, b);
        let req = Requester::open(dir).unwrap();
        let mut t = crate::requester::tests::view();
        t.agent_key = format!("{}/research", b.id());
        t.task_id = Some("t1".into());
        t.state = Some(TaskState::Working);
        t.touch();
        req.store.put_task(&t).unwrap();
        req
    }

    /// Pin `b` in `dir`, paired now, as pairing does.
    pub(crate) fn pin(dir: &std::path::Path, b: &B) {
        pin_named(dir, b, "Sam's MacBook");
    }

    /// [`pin`], with the name the record holds.
    pub(crate) fn pin_named(dir: &std::path::Path, b: &B, name: &str) {
        let dd = DataDir::new(dir);
        // A's identity exists before the pin, as after pairing.
        let _ = dd.identity(now()).unwrap();
        dd.save_peer(&StoredPeer {
            record: PeerRecord {
                device_id: b.id(),
                name: Some(name.into()),
                enc_key: b.enc.clone(),
                relay: RELAY.into(),
                versions: vec![1],
                features: Vec::new(),
                paired_at: now(),
                safety_code: SafetyCode::from_hash(&[0; 64]),
                safety_code_verified: true,
                safety_code_version: 2,
                safety_code_verified_at: None,
                role: Role::Joiner,
                own_device: false,
                joined_by_link: false,
            },
            last_seq_sent: 0,
            last_seq_received: 0,
            seen: Vec::new(),
            peer_paired_at_ms: None,
        })
        .unwrap();
    }

    /// AD-03 client part: a device's name is cleaned and capped where it is
    /// taken from the pairing record: the Devices list and the name a new
    /// task keeps; one with nothing visible left gives the device ID.
    #[test]
    fn a_devices_name_is_cleaned_where_it_is_read_from_its_record() {
        for (name, want) in [
            ("Sa\u{200b}m's\u{202e} Mac", Some("Sam's Mac")),
            ("\u{200b}\u{200b}", None),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut b = B::new();
            pin_named(dir.path(), &b, name);
            let mut a = Requester::open(dir.path()).unwrap();
            let views = peer_views(dir.path(), &a.store).unwrap();
            assert_eq!(views[0].name.as_deref(), want, "{name:?}");
            let grant = store_grant_from(&a, &b);
            let card = card_from(&b, &grant, 1, &json!({}));
            let env = b.envelope(&a, "card.update", json!({ "cards": [card] }));
            a.receive(&env).unwrap();
            let v = a
                .send_task(
                    &b.id(),
                    &SendTask {
                        text: "hi".into(),
                        agent_id: Some("research".into()),
                        skill_id: Some("summarise".into()),
                        mode: Some(1),
                        ..SendTask::default()
                    },
                )
                .unwrap();
            let kept = a.store.task(&v.local_id).unwrap().unwrap().peer_name;
            assert_eq!(
                kept,
                want.map_or_else(|| b.id().as_str().to_owned(), str::to_owned)
            );
        }
    }

    /// AD-03 leftovers (#721): the pairing record's name is cleaned and
    /// capped in the refusal texts, and in the names the unpairing notes
    /// keep. A name with control, bidi and zero-width characters, and a
    /// very long one, are checked.
    #[test]
    fn a_devices_name_is_cleaned_in_refusals_and_unpairing_notes() {
        let dirty = format!("Sa\u{202e}m\u{200b}\u{7}'s{}", "x".repeat(100));
        let cleaned = format!("Sam's{}\u{2026}", "x".repeat(58));
        assert_eq!(cleaned.chars().count(), 64);
        let dir = tempfile::tempdir().unwrap();
        let b = B::new();
        pin_named(dir.path(), &b, &dirty);
        let mut a = Requester::open(dir.path()).unwrap();
        let rec = a.peers.get(&b.id()).unwrap().clone();
        // The unusable-key refusal.
        let text = key_unusable(&rec).to_string();
        assert_eq!(
            text,
            format!(
                "{cleaned}'s encryption key can't be used; pair again (remove this pair first: `batonly pair remove {}`)",
                b.id()
            )
        );
        // The unverified refusal.
        a.peers.get_mut(&b.id()).unwrap().safety_code_verified = false;
        let text = a.refuse_unverified(&b.id()).unwrap_err().to_string();
        assert_eq!(
            text,
            format!(
                "{cleaned} is not verified (a safety code check failed or did not finish). Re-verify with both of you present (`batonly pair verify {}`), or unpair and pair again in person",
                b.id()
            )
        );
        // A name with nothing visible left reads as the generic words.
        a.peers.get_mut(&b.id()).unwrap().name = Some("\u{200b}\u{7}".into());
        let text = a.refuse_unverified(&b.id()).unwrap_err().to_string();
        assert_eq!(
            text,
            format!(
                "This device is not verified (a safety code check failed or did not finish). Re-verify with both of you present (`batonly pair verify {}`), or unpair and pair again in person",
                b.id()
            )
        );
        // The name an unpairing keeps for its note.
        a.peers.get_mut(&b.id()).unwrap().name = Some(dirty);
        a.unpair(&b.id()).unwrap();
        let row = a.store.meta(&format!("{UNPAIR_SENT}{}", b.id())).unwrap();
        let row: Value = serde_json::from_str(&row.expect("the unpairing note is kept")).unwrap();
        assert_eq!(row["name"], cleaned.as_str());
        // A name with nothing visible left keeps no name in the note.
        let dir = tempfile::tempdir().unwrap();
        let b = B::new();
        pin_named(dir.path(), &b, "\u{200b}\u{7}");
        let mut a = Requester::open(dir.path()).unwrap();
        a.unpair(&b.id()).unwrap();
        let row = a.store.meta(&format!("{UNPAIR_SENT}{}", b.id())).unwrap();
        let row: Value = serde_json::from_str(&row.expect("the unpairing note is kept")).unwrap();
        assert!(row["name"].is_null(), "{row}");
    }

    fn task(req: &Requester) -> crate::model::TaskView {
        req.store.task("l").unwrap().unwrap()
    }

    pub(crate) fn send(req: &mut Requester, to: &DeviceId) -> String {
        req.send_task(
            to,
            &SendTask {
                text: "hi".into(),
                ..SendTask::default()
            },
        )
        .unwrap_err()
        .to_string()
    }

    /// A pin an earlier build stored with a key nothing can be sealed to:
    /// it loads, the device list flags it, and nothing is queued for it,
    /// with an error that says to pair again; unpairing still forgets it.
    #[test]
    fn a_stored_peer_with_an_unusable_key_loads_flagged_and_refuses_sends() {
        // The all-zero point and an order-8 one.
        let mut order8 = [0u8; 32];
        order8.copy_from_slice(
            &(0..32)
                .map(|i| {
                    u8::from_str_radix(
                        &"e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800"
                            [2 * i..2 * i + 2],
                        16,
                    )
                    .unwrap()
                })
                .collect::<Vec<_>>(),
        );
        for pk in [[0u8; 32], order8] {
            let dir = tempfile::tempdir().unwrap();
            let ok = B::new();
            pin(dir.path(), &ok);
            let mut b = B::with_enc_pk(&pk);
            let mut a = a_paired_with(dir.path(), &b);
            assert!(a.knows(&b.id()), "a paired device, still");
            let views = peer_views(dir.path(), &a.store).unwrap();
            let view = |id: &DeviceId| {
                views
                    .iter()
                    .find(|v| v.device_id == id.as_str())
                    .unwrap()
                    .clone()
            };
            assert!(view(&b.id()).key_invalid);
            assert_eq!(view(&b.id()).status, PeerStatus::Paired);
            assert!(!view(&ok.id()).key_invalid);
            // Its tasks' actions say so: nothing that would be sent to it
            // is offered, an answer and a cancel included.
            let world = super::super::ActionWorld::load(&a.dir, &a.store, None).unwrap();
            let f = world.facts(&task(&a));
            assert!(f.peer_key_unusable && !f.peer_unpaired && !f.peer_unverified);
            let acts = task(&a).actions_with(&f);
            for act in [
                acts.answer,
                acts.cancel,
                acts.resubmit,
                acts.follow_up,
                acts.send_again,
            ] {
                assert_eq!(act.why_not, Some(crate::model::WhyNot::PeerKeyUnusable));
            }
            let mut other = task(&a);
            other.agent_key = format!("{}/research", ok.id());
            assert!(!world.facts(&other).peer_key_unusable);
            assert!(a.cancel_task("l").is_err(), "as the command refuses");
            let queued = a.store.outbox_pending().unwrap().len();
            let why = send(&mut a, &b.id());
            assert!(why.contains("encryption key can't be used"), "{why}");
            assert!(why.contains("pair again"), "{why}");
            let why = a.request_cards(&b.id()).unwrap_err().to_string();
            assert!(why.contains("encryption key can't be used"), "{why}");
            // Its envelopes still arrive (opening needs only A's key); the
            // pong it asks for can't be sealed and isn't queued.
            let ping = b.envelope(&a, "peer.ping", json!({}));
            assert!(matches!(
                a.receive(&ping).unwrap(),
                Received::Accepted { .. }
            ));
            assert_eq!(a.store.outbox_pending().unwrap().len(), queued);
            // Key housekeeping leaves it out.
            a.maintain_keys().unwrap();
            assert!(
                a.store
                    .outbox_pending()
                    .unwrap()
                    .iter()
                    .all(|e| e.peer != b.id().as_str())
            );
            // Unpairing forgets it without telling it.
            assert_eq!(a.unpair(&b.id()).unwrap(), UnpairOutcome::Unpaired);
            assert!(!a.knows(&b.id()));
            assert!(
                DataDir::new(dir.path())
                    .load_peer(&b.id())
                    .unwrap()
                    .is_none()
            );
            assert_eq!(task(&a).state, Some(TaskState::Canceled));
            assert!(
                a.store
                    .outbox_pending()
                    .unwrap()
                    .iter()
                    .all(|e| e.peer != b.id().as_str())
            );
            assert!(unconfirmed_unpairings(&a.store).unwrap().is_empty());
        }
    }

    /// Unpairing a device whose key can't be used writes what forgets it
    /// in one step. When that can't be written the pair is whole: still
    /// paired, still on the relay allowlist, nothing queued. The next
    /// unpair goes through.
    #[test]
    fn unpairing_a_flagged_device_changes_everything_or_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let b = B::with_enc_pk(&[0; 32]);
        let mut a = a_paired_with(dir.path(), &b);
        let allow = format!("{RELAY_ALLOW}{}", b.id());
        let remove = format!("{RELAY_REMOVE}{}", b.id());
        a.store.set_meta(&allow, &allowlist_row(RELAY)).unwrap();
        // The row that retires the pair can't be written.
        a.store
            .lock_for_tests()
            .execute_batch(&format!(
                "CREATE TRIGGER retire_fails BEFORE INSERT ON meta
                 WHEN NEW.key LIKE '{RETIRE}%'
                 BEGIN SELECT RAISE(ABORT, 'no'); END;"
            ))
            .unwrap();
        assert!(a.unpair(&b.id()).is_err());
        assert!(a.knows(&b.id()));
        assert!(a.store.meta(&allow).unwrap().is_some());
        assert!(a.store.meta(&remove).unwrap().is_none());
        assert_eq!(task(&a).state, Some(TaskState::Working));
        a.store
            .lock_for_tests()
            .execute_batch("DROP TRIGGER retire_fails;")
            .unwrap();
        assert_eq!(a.unpair(&b.id()).unwrap(), UnpairOutcome::Unpaired);
        assert!(!a.knows(&b.id()));
        assert!(a.store.meta(&allow).unwrap().is_none());
        assert!(a.store.meta(&remove).unwrap().is_some());
        assert_eq!(task(&a).state, Some(TaskState::Canceled));
    }

    /// A flagged device that sends a newer key that can be used is flagged
    /// no more: its `identity.update` is still taken (opening needs only
    /// A's key), the new key is pinned, and sends to it are queued again.
    #[test]
    fn a_newer_usable_key_from_a_flagged_device_clears_the_flag() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::with_enc_pk(&[0; 32]);
        let mut a = a_paired_with(dir.path(), &b);
        let flagged = |a: &Requester| peer_views(dir.path(), &a.store).unwrap()[0].key_invalid;
        assert!(flagged(&a));
        assert!(a.request_cards(&b.id()).is_err());
        let pk = b.ident.enc_keys.current_statement().public_key().unwrap();
        let good = EncKeyStatement::sign(&b.key, &pk, now().plus_seconds(60));
        let env = b.envelope(&a, "identity.update", json!({"enc_key": good.to_value()}));
        assert!(matches!(
            a.receive(&env).unwrap(),
            Received::Accepted { .. }
        ));
        assert!(!a.peers[&b.id()].enc_key_invalid());
        assert!(!flagged(&a));
        let world = super::super::ActionWorld::load(&a.dir, &a.store, None).unwrap();
        assert!(!world.facts(&task(&a)).peer_key_unusable);
        a.request_cards(&b.id()).unwrap();
        assert_eq!(b.queued(&a, "card.list").len(), 1);
    }

    /// Reconciliation skips a device whose pinned key can't be used and
    /// still asks the others about their open tasks.
    #[test]
    fn reconciliation_skips_a_flagged_device_and_asks_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let weak = B::with_enc_pk(&[0; 32]);
        pin(dir.path(), &weak);
        let good = B::new();
        let mut a = a_paired_with(dir.path(), &good);
        // An open task of the flagged device too.
        let mut t = task(&a);
        t.local_id = "w".into();
        t.agent_key = format!("{}/research", weak.id());
        t.task_id = Some("tw".into());
        t.touch();
        a.store.put_task(&t).unwrap();
        assert_eq!(a.reconcile().unwrap(), 1);
        let out = a.store.outbox_pending().unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].peer, good.id().as_str());
        assert_eq!(out[0].local_id.as_deref(), Some("l"));
    }

    /// A new key nothing can be sealed to is never pinned: not from
    /// `identity.update`, not from a rotation.
    #[test]
    fn a_new_pin_with_an_unusable_key_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let pinned = a.peers[&b.id()].enc_key.clone();
        let weak = EncKeyStatement::sign(&b.key, &[0; 32], now().plus_seconds(60));
        let env = b.envelope(&a, "identity.update", json!({"enc_key": weak.to_value()}));
        assert!(matches!(
            a.receive(&env).unwrap(),
            Received::Accepted { .. }
        ));
        assert_eq!(a.peers[&b.id()].enc_key, pinned);
        let stored = DataDir::new(dir.path())
            .load_peer(&b.id())
            .unwrap()
            .unwrap();
        assert_eq!(stored.record.enc_key, pinned);
        assert!(!stored.record.enc_key_invalid());
        // A rotation to a new device key with a weak encryption key.
        let new = B::with_enc_pk(&[0; 32]);
        let r = Rotation::sign(&b.key, &new.key, &new.enc, now()).unwrap();
        let env = b.envelope(&a, "identity.update", json!({ "rotate": r }));
        assert!(matches!(
            a.receive(&env).unwrap(),
            Received::Accepted { .. }
        ));
        assert!(a.knows(&b.id()));
        assert!(pending_rotations(&a.store).unwrap().is_empty());
        assert!(
            DataDir::new(dir.path())
                .load_peer(&new.id())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_unpairs_b_once_the_pair_remove_is_queued() {
        let dir = tempfile::tempdir().unwrap();
        let b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        // A request the relay expired ends too (its Mode 2 key goes with it).
        let mut undelivered = crate::requester::tests::view();
        undelivered.local_id = "u".into();
        undelivered.agent_key = format!("{}/research", b.id());
        undelivered.delivery = crate::model::DeliveryState::Expired;
        undelivered.reason = Some("undelivered".into());
        undelivered.touch();
        a.store.put_task(&undelivered).unwrap();
        // Queued before: never sent once B is unpaired.
        a.request_cards(&b.id()).unwrap();
        let facts = |a: &Requester| {
            let world = super::super::ActionWorld::load(&a.dir, &a.store, None).unwrap();
            world.facts(&task(a))
        };
        assert!(!facts(&a).peer_unpaired && !facts(&a).peer_unverified);
        assert_eq!(a.unpair(&b.id()).unwrap(), UnpairOutcome::Unpaired);
        // The task's actions now say the pair is gone; its reason says who.
        assert!(facts(&a).peer_unpaired);
        assert_eq!(
            task(&a).reason_params,
            json!({"by": "self"}).as_object().unwrap().clone()
        );
        assert_eq!(
            task(&a).actions_with(&facts(&a)).send_again.why_not,
            Some(crate::model::WhyNot::PeerUnpaired)
        );
        let out = a.store.outbox_pending().unwrap();
        assert_eq!(out.len(), 1, "only the pair.remove is left to push");
        assert_eq!(out[0].peer, b.id().as_str());
        let t = task(&a);
        assert_eq!(t.state, Some(TaskState::Canceled));
        assert_eq!(t.reason.as_deref(), Some(reason::PEER_UNPAIRED));
        let u = a.store.task("u").unwrap().unwrap();
        assert_eq!(u.state, Some(TaskState::Canceled));
        assert_eq!(u.reason.as_deref(), Some(reason::PEER_UNPAIRED));
        assert!(
            DataDir::new(dir.path())
                .load_peer(&b.id())
                .unwrap()
                .is_none()
        );
        assert!(!a.knows(&b.id()));
        // The relay to push it and take B off the allowlist is still known.
        assert_eq!(a.any_relay().as_deref(), Some(RELAY));
        assert!(send(&mut a, &b.id()).contains("not paired"));
        // Again: nothing more.
        assert_eq!(a.unpair(&b.id()).unwrap(), UnpairOutcome::AlreadyUnpaired);
        assert_eq!(a.store.outbox_pending().unwrap().len(), 1);
        // Reopened: B stays forgotten.
        drop(a);
        let a = Requester::open(dir.path()).unwrap();
        assert!(!a.knows(&b.id()));
        assert!(peer_views(dir.path(), &a.store).unwrap().is_empty());
    }

    #[test]
    fn b_unpairing_this_device_ends_its_tasks_and_leaves_a_notice() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        // A pair.remove from a device that is not paired changes nothing.
        let mut stranger = B::new();
        let forged = stranger.envelope(&a, "pair.remove", json!({}));
        assert_eq!(
            a.receive(&forged).unwrap(),
            Received::Dropped(ErrorCode::UnknownSender)
        );
        // Relabelled as B's: its signature is not B's.
        let mut relabelled = forged.clone();
        relabelled["h"]["from"] = json!(b.id());
        assert!(matches!(
            a.receive(&relabelled).unwrap(),
            Received::Dropped(_)
        ));
        assert!(a.knows(&b.id()));
        assert_eq!(task(&a).state, Some(TaskState::Working));

        let remove = b.envelope(&a, "pair.remove", json!({}));
        assert!(matches!(
            a.receive(&remove).unwrap(),
            Received::Accepted { .. }
        ));
        assert!(!a.knows(&b.id()));
        assert!(
            DataDir::new(dir.path())
                .load_peer(&b.id())
                .unwrap()
                .is_none()
        );
        assert_eq!(task(&a).reason.as_deref(), Some(reason::PEER_UNPAIRED));
        assert_eq!(
            task(&a).reason_params,
            json!({"by": "peer"}).as_object().unwrap().clone()
        );
        let n = unpaired_notices(&a.store).unwrap();
        assert_eq!(n.len(), 1);
        assert_eq!(n[0].name.as_deref(), Some("Sam's MacBook"));
        let views = peer_views(dir.path(), &a.store).unwrap();
        assert_eq!(views[0].status, PeerStatus::UnpairedByPeer);
        a.dismiss_unpaired(&b.id()).unwrap();
        assert!(unpaired_notices(&a.store).unwrap().is_empty());
        // B's later envelopes are refused.
        let ping = b.envelope(&a, "peer.ping", json!({}));
        assert_eq!(
            a.receive(&ping).unwrap(),
            Received::Dropped(ErrorCode::UnknownSender)
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one rotation, step by step
    fn a_rotation_pins_the_new_key_unverified_until_a_confirms_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let mut new = B::new();
        let rotate = |b: &mut B, a: &Requester, r: Value| {
            b.envelope(a, "identity.update", json!({ "rotate": r }))
        };
        let at = now();
        // Refused: sig_new is not the new key's; dated an hour ahead.
        let mut bad = Rotation::sign(&b.key, &new.key, &new.enc, at).unwrap();
        bad["sig_new"] = bad["sig_old"].clone();
        let ahead = Rotation::sign(&b.key, &new.key, &new.enc, at.plus_seconds(3600)).unwrap();
        for r in [bad, ahead] {
            let env = rotate(&mut b, &a, r);
            assert!(matches!(
                a.receive(&env).unwrap(),
                Received::Accepted { .. }
            ));
        }
        assert!(a.knows(&b.id()));
        assert!(pending_rotations(&a.store).unwrap().is_empty());
        assert_eq!(task(&a).state, Some(TaskState::Working));

        let good = Rotation::sign(&b.key, &new.key, &new.enc, at).unwrap();
        let env = rotate(&mut b, &a, good);
        assert!(matches!(
            a.receive(&env).unwrap(),
            Received::Accepted { .. }
        ));
        // The old key is forgotten; its task can no longer be followed.
        assert!(!a.knows(&b.id()));
        assert!(
            DataDir::new(dir.path())
                .load_peer(&b.id())
                .unwrap()
                .is_none()
        );
        assert_eq!(task(&a).reason.as_deref(), Some(reason::PEER_KEY_ROTATED));
        assert_eq!(
            task(&a).reason_params,
            json!({"by": "peer"}).as_object().unwrap().clone()
        );
        assert!(task(&a).wants_attention(), "B's safety code changed");
        // Its actions wait for A's re-check of the old key's successor.
        let world = super::super::ActionWorld::load(&a.dir, &a.store, None).unwrap();
        let facts = world.facts(&task(&a));
        assert!(facts.peer_unverified && !facts.peer_unpaired);
        // The new key is pinned unverified.
        let pinned = DataDir::new(dir.path())
            .load_peer(&new.id())
            .unwrap()
            .unwrap();
        assert!(!pinned.record.safety_code_verified);
        assert_eq!(pinned.record.enc_key, new.enc);
        assert_eq!(pinned.record.name.as_deref(), Some("Sam's MacBook"));
        // Nothing is computed from the new key: the words last compared stay.
        assert_eq!(pinned.record.safety_code, SafetyCode::from_hash(&[0; 64]));
        // It is a peer (it can re-verify), allowlisted for that at once.
        assert!(a.knows(&new.id()));
        assert!(
            a.store
                .meta(&format!("{RELAY_ALLOW}{}", new.id()))
                .unwrap()
                .is_some()
        );
        let views = peer_views(dir.path(), &a.store).unwrap();
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].status, PeerStatus::SafetyCodeChanged);
        assert_eq!(views[0].replaces.as_deref(), Some(b.id().as_str()));
        // Nothing is sent to either key until the re-check matches.
        assert!(send(&mut a, &new.id()).contains("safety code changed"));
        assert!(send(&mut a, &b.id()).contains("safety code changed"));
        // Reopened, still waiting.
        drop(a);
        let mut a = Requester::open(dir.path()).unwrap();
        assert_eq!(pending_rotations(&a.store).unwrap().len(), 1);

        // The new key's device saying `match` before anything was compared
        // is no re-check: the rotation still waits and nothing is trusted.
        let early = a.confirm_peer(&new.id()).unwrap();
        let env = new.envelope(
            &a,
            "pair.verify.result",
            json!({"session": early.session, "result": "match"}),
        );
        a.receive(&env).unwrap();
        assert!(matches!(
            &a.reverify_view(&new.id()).unwrap().stage,
            crate::model::ReverifyStage::Done { outcome, flagged: false, .. }
                if outcome == "out_of_order"
        ));
        assert_eq!(pending_rotations(&a.store).unwrap().len(), 1);
        let still = DataDir::new(dir.path())
            .load_peer(&new.id())
            .unwrap()
            .unwrap();
        assert_eq!(still.record, pinned.record);
        assert!(send(&mut a, &new.id()).contains("safety code changed"));

        // The re-check is a re-verification with the new key: words that
        // match on both screens.
        let view = a.confirm_peer(&new.id()).unwrap();
        assert_eq!(view.stage, crate::model::ReverifyStage::WaitingForPeer);
        crate::requester::reverify::tests::b_answers(&mut a, &mut new, true);
        let done = {
            let s = a.reverify_view(&new.id()).unwrap().session;
            a.reverify_decide(&new.id(), &s, true)
        }
        .unwrap();
        assert!(matches!(
            &done.stage,
            crate::model::ReverifyStage::Done { outcome, .. } if outcome == "match"
        ));
        let rec = DataDir::new(dir.path())
            .load_peer(&new.id())
            .unwrap()
            .unwrap()
            .record;
        assert!(rec.safety_code_verified);
        assert_eq!(rec.safety_code_version, 2);
        assert!(pending_rotations(&a.store).unwrap().is_empty());
        assert!(a.confirm_peer(&new.id()).is_err(), "only once");
        let ping = new.envelope(&a, "peer.ping", json!({}));
        assert!(matches!(
            a.receive(&ping).unwrap(),
            Received::Accepted { .. }
        ));
        // Without a grant from the new key yet, sending says so.
        assert!(send(&mut a, &new.id()).contains("no grant"));

        // A later rotation of the new key dated no later than the one that
        // pinned it is refused.
        let newer = B::new();
        let stale = Rotation::sign(&new.key, &newer.key, &newer.enc, at).unwrap();
        let env = rotate(&mut new, &a, stale);
        assert!(matches!(
            a.receive(&env).unwrap(),
            Received::Accepted { .. }
        ));
        assert!(a.knows(&new.id()));
        assert!(
            DataDir::new(dir.path())
                .load_peer(&newer.id())
                .unwrap()
                .is_none()
        );
    }

    /// `b` issues revision `revision` of its grant to A: one agent,
    /// `research`, in `modes`, with a spend maximum of `spend`.
    pub(crate) fn issue(a: &mut Requester, b: &mut B, revision: u64, modes: &Value, spend: &str) {
        grant_message(a, b, revision, modes, spend, "grant.issue");
    }

    /// [`issue`], or with `kind` `grant.revoke` the revoked revision.
    pub(crate) fn grant_message(
        a: &mut Requester,
        b: &mut B,
        revision: u64,
        modes: &Value,
        spend: &str,
        kind: &str,
    ) {
        let status = if kind == "grant.revoke" {
            "revoked"
        } else {
            "active"
        };
        let mut g = json!({
            "v": 1,
            "grant_id": "019a7a3e-4000-7000-8000-000000000001",
            "revision": revision,
            "status": status,
            "provider": b.id().as_str(),
            "requester": a.device_id().as_str(),
            "issued_at": "2026-11-12T14:05:00Z",
            "expires_at": null,
            "agents": [{
                "agent_id": "research",
                "skills": {"summarise": "auto"},
                "default_skill_policy": "never",
                "modes": modes,
                "default_mode": 1,
            }],
            "caps": {"spend_usd": spend},
            "concurrent_tasks": 2,
            "timeouts": {"approval_s": 86400, "input_s": 86400},
            "restart": {},
            "mode2": {"providers": ["openrouter"], "formats": ["openai-chat-completions"]},
            "signatures": [],
        });
        let sig = batonly_core::jws::sign(
            &g,
            b.key.signing_key(),
            batonly_core::jws::DocumentType::Grant,
        )
        .unwrap();
        g["signatures"] = json!([sig]);
        let env = b.envelope(a, kind, json!({ "grant": g }));
        let got = a.receive(&env).unwrap();
        assert!(matches!(got, Received::Accepted { .. }), "{got:?}");
    }

    /// `b` moves to the key `new`, and A's re-check of it matches.
    pub(crate) fn rotate_and_confirm(a: &mut Requester, b: &mut B, new: &mut B) {
        rotate_to(a, b, new);
        a.confirm_peer(&new.id()).unwrap();
        crate::requester::reverify::tests::b_answers(a, new, true);
        let s = a.reverify_view(&new.id()).unwrap().session;
        a.reverify_decide(&new.id(), &s, true).unwrap();
        assert!(pending_rotations(&a.store).unwrap().is_empty());
    }

    /// `b` moves to the key `new`: A has not re-checked it yet.
    pub(crate) fn rotate_to(a: &mut Requester, b: &mut B, new: &B) {
        let r = Rotation::sign(&b.key, &new.key, &new.enc, now()).unwrap();
        let env = b.envelope(a, "identity.update", json!({ "rotate": r }));
        assert!(matches!(
            a.receive(&env).unwrap(),
            Received::Accepted { .. }
        ));
        assert_eq!(pending_rotations(&a.store).unwrap().len(), 1);
    }

    /// #958 item 4: settle's `GetTask` for fresh result references
    /// ([`Requester::refresh_task`]) is not queued to a key A has not
    /// verified: a flagged pair, or the new key of a key change A has not
    /// re-checked. A verified pair still gets it.
    #[test]
    fn a_result_refresh_is_not_queued_to_an_unverified_key() {
        let get_tasks = |a: &Requester, b: &B| {
            b.queued(a, "a2a.request")
                .into_iter()
                .filter(|(_, o)| o.payload.body["rpc"]["method"] == "GetTask")
                .count()
        };
        // Verified: queued.
        let dir = tempfile::tempdir().unwrap();
        let b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        a.refresh_task("l").unwrap();
        assert_eq!(get_tasks(&a, &b), 1);

        // Flagged (a re-verification failed or did not finish): refused,
        // nothing queued.
        let dir = tempfile::tempdir().unwrap();
        let b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        a.peers.get_mut(&b.id()).unwrap().safety_code_verified = false;
        let e = a.refresh_task("l").unwrap_err().to_string();
        assert!(e.contains("is not verified"), "{e}");
        assert_eq!(get_tasks(&a, &b), 0);

        // The new key of a key change A has not re-checked, holding a
        // task: refused, nothing queued.
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let new = B::new();
        rotate_to(&mut a, &mut b, &new);
        let mut t = crate::requester::tests::view();
        t.local_id = "n".into();
        t.agent_key = format!("{}/research", new.id());
        t.task_id = Some("t2".into());
        t.state = Some(TaskState::Completed);
        t.touch();
        a.store.put_task(&t).unwrap();
        assert!(a.peers.contains_key(&new.id()), "pinned, unverified");
        let e = a.refresh_task("n").unwrap_err().to_string();
        assert!(e.contains("safety code changed"), "{e}");
        assert_eq!(get_tasks(&a, &new), 0);
    }

    /// #958 item 1: the allowlist entry this device's own key change held
    /// back from a key not re-checked, once the new ID is current (here:
    /// held for the ID A has now): released when the re-check starts,
    /// taken off again when it ends without a match (still held), released
    /// for good when it matches. Only a key waiting for its re-check is
    /// held.
    #[test]
    fn a_held_allow_is_released_for_the_recheck_and_taken_back_without_a_match() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let me = a.device_id();
        assert!(!a.hold_allow(&b.id(), &me).unwrap(), "a verified pair");
        let mut new = B::new();
        rotate_to(&mut a, &mut b, &new);
        let (allow, remove) = (
            format!("{RELAY_ALLOW}{}", new.id()),
            format!("{RELAY_REMOVE}{}", new.id()),
        );
        let row = |a: &Requester, k: &str| a.store.meta(k).unwrap().is_some();
        // The row pinning it wrote stands for one queued for the old ID
        // and not made before the switch: never made under the new one.
        assert!(row(&a, &allow));
        assert!(a.hold_allow(&new.id(), &me).unwrap());
        a.held_allow_released(None).unwrap();
        assert!(!row(&a, &allow), "held while no re-check runs");

        // A re-check that ends without a match.
        a.confirm_peer(&new.id()).unwrap();
        assert!(row(&a, &allow), "released for the re-check");
        crate::requester::reverify::tests::b_answers(&mut a, &mut new, true);
        let s = a.reverify_view(&new.id()).unwrap().session;
        a.reverify_decide(&new.id(), &s, false).unwrap();
        assert!(!row(&a, &allow) && row(&a, &remove), "taken off again");
        assert!(a.allow_held(&new.id()), "still held");

        // The next one matches: allowed for good, nothing held.
        a.store.delete_meta(&remove).unwrap();
        a.confirm_peer(&new.id()).unwrap();
        crate::requester::reverify::tests::b_answers(&mut a, &mut new, true);
        let s = a.reverify_view(&new.id()).unwrap().session;
        a.reverify_decide(&new.id(), &s, true).unwrap();
        assert!(pending_rotations(&a.store).unwrap().is_empty());
        assert!(row(&a, &allow) && !row(&a, &remove));
        assert!(!a.allow_held(&new.id()));
    }

    /// #958 review (1): a second key change of this device's holds the
    /// key for its own new ID without overwriting the hold for the ID in
    /// use: a re-check started meanwhile still releases it there, and
    /// throwing the second key change away leaves that release alone.
    #[test]
    fn a_second_own_key_change_does_not_lock_a_held_key_out() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let new = B::new();
        rotate_to(&mut a, &mut b, &new);
        let me = a.device_id();
        let second = B::new().id();
        assert!(a.hold_allow(&new.id(), &me).unwrap());
        assert!(a.hold_allow(&new.id(), &second).unwrap());
        assert_eq!(
            a.store
                .meta_prefixed(&format!("{ALLOW_HELD}{}/", new.id()))
                .unwrap()
                .len(),
            2,
            "one hold per new ID"
        );
        // The allow row pinning it wrote is made (as on the next
        // connection under the old ID): only a release can queue one now.
        let allow = format!("{RELAY_ALLOW}{}", new.id());
        a.store.delete_meta(&allow).unwrap();
        a.held_allow_released(None).unwrap();
        assert!(a.store.meta(&allow).unwrap().is_none(), "held");
        a.confirm_peer(&new.id()).unwrap();
        assert!(
            a.store.meta(&allow).unwrap().is_some(),
            "released under the ID in use"
        );
        assert_eq!(
            a.store
                .meta(&format!("{ALLOW_HELD}{}/{me}", new.id()))
                .unwrap()
                .as_deref(),
            Some(RELEASED)
        );
    }

    /// #964 item 1: a re-check under the current ID that matched, cut
    /// short after the pin was written verified but before the key
    /// change's row went: the next open finishes the key change and leaves
    /// the key on the allowlist (it does not take it back as if the
    /// re-check had not matched), and nothing stays held.
    #[test]
    fn a_match_cut_short_before_its_row_went_keeps_the_key_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let mut new = B::new();
        rotate_to(&mut a, &mut b, &new);
        let me = a.device_id();
        assert!(a.hold_allow(&new.id(), &me).unwrap());
        let row_key = format!("{ROTATION}{}", new.id());
        let row = a.store.meta(&row_key).unwrap().unwrap();
        let held = format!("{ALLOW_HELD}{}/{me}", new.id());
        let (allow, remove) = (
            format!("{RELAY_ALLOW}{}", new.id()),
            format!("{RELAY_REMOVE}{}", new.id()),
        );
        a.confirm_peer(&new.id()).unwrap();
        crate::requester::reverify::tests::b_answers(&mut a, &mut new, true);
        let s = a.reverify_view(&new.id()).unwrap().session;
        a.reverify_decide(&new.id(), &s, true).unwrap();
        assert!(pending_rotations(&a.store).unwrap().is_empty());
        // As if killed after the pin was written verified: the key
        // change's row and the released hold are still there; the allow
        // the release queued was made.
        a.store.set_meta(&row_key, &row).unwrap();
        a.store.set_meta(&held, RELEASED).unwrap();
        a.store.delete_meta(&allow).unwrap();
        assert!(
            a.dir
                .load_peer(&new.id())
                .unwrap()
                .unwrap()
                .record
                .safety_code_verified
        );
        drop(a);
        let a = Requester::open(dir.path()).unwrap();
        assert!(pending_rotations(&a.store).unwrap().is_empty(), "finished");
        assert!(a.store.meta(&remove).unwrap().is_none(), "not taken back");
        assert!(!a.allow_held(&new.id()), "nothing held");
        assert!(a.store.meta(&allow).unwrap().is_some());

        // Opened again: a matched key is left alone.
        a.store.delete_meta(&allow).unwrap();
        drop(a);
        let a = Requester::open(dir.path()).unwrap();
        assert!(a.store.meta(&remove).unwrap().is_none());
        assert!(a.store.meta(&allow).unwrap().is_none());
        assert!(!a.allow_held(&new.id()));
    }

    /// #964 item 2: an allow still queued at open for a key whose hold
    /// under the current ID was never released (a double fault can leave
    /// one) is not made: it goes, and the key stays held.
    #[test]
    fn an_allow_queued_for_a_held_key_goes_at_open() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let new = B::new();
        rotate_to(&mut a, &mut b, &new);
        let me = a.device_id();
        assert!(a.hold_allow(&new.id(), &me).unwrap());
        let allow = format!("{RELAY_ALLOW}{}", new.id());
        assert!(a.store.meta(&allow).unwrap().is_some(), "queued, not made");
        drop(a);
        let a = Requester::open(dir.path()).unwrap();
        assert!(a.store.meta(&allow).unwrap().is_none());
        assert!(a.allow_held(&new.id()));
        assert_eq!(
            a.store
                .meta(&format!("{ALLOW_HELD}{}/{me}", new.id()))
                .unwrap()
                .as_deref(),
            Some(HELD)
        );
    }

    /// #958 item 1: held for an ID that is not current, nothing is
    /// released (before the switch the old ID's allowlist names the key
    /// for the re-check), and with no key change of this device's under
    /// way (it was thrown away) the hold is dropped; a declined key (the
    /// user unpairs it) is held no more either.
    #[test]
    fn a_held_allow_waits_for_the_new_id_and_goes_with_a_declined_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let new = B::new();
        rotate_to(&mut a, &mut b, &new);
        let allow = format!("{RELAY_ALLOW}{}", new.id());
        a.store.delete_meta(&allow).unwrap();
        let other = B::new().id();
        assert!(a.hold_allow(&new.id(), &other).unwrap());
        a.held_allow_released(Some(&new.id())).unwrap();
        assert!(a.store.meta(&allow).unwrap().is_none());
        assert!(!a.allow_held(&new.id()), "no key change under way");
        let me = a.device_id();
        assert!(a.hold_allow(&new.id(), &me).unwrap());
        assert_eq!(a.unpair(&new.id()).unwrap(), UnpairOutcome::Declined);
        assert!(!a.allow_held(&new.id()));
        assert!(
            a.store
                .meta(&format!("{RELAY_REMOVE}{}", new.id()))
                .unwrap()
                .is_some()
        );
    }

    /// A notice's changes, each as (the change, from, to).
    type Changes = Vec<(String, Option<Value>, Option<Value>)>;

    /// The device IDs that have a `grant_seen` row.
    fn seen_under(a: &Requester) -> Vec<String> {
        let prefix = "requester/grant_seen/";
        let mut ids: Vec<String> = a
            .store
            .meta_prefixed(prefix)
            .unwrap()
            .into_iter()
            .filter_map(|(k, _)| k[prefix.len()..].split('/').next().map(str::to_owned))
            .collect();
        ids.dedup();
        ids
    }

    fn changes_of(n: &crate::requester::GrantNotice) -> Changes {
        n.changes
            .iter()
            .map(|c| (c.change.clone(), c.from.clone(), c.to.clone()))
            .collect()
    }

    /// A confirmed key rotation keeps what A noted of the device's grants:
    /// the notice waiting, and what A last saw, so the new key's first
    /// grant is compared like any re-issued one.
    #[test]
    fn a_confirmed_rotation_carries_what_a_noted_of_the_grants() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        issue(&mut a, &mut b, 1, &json!([1]), "2.00");
        issue(&mut a, &mut b, 2, &json!([1]), "3.00");
        let n = a.grant_notices().unwrap();
        assert_eq!((n.len(), &n[0].peer), (1, &b.id()));
        assert_eq!(seen_under(&a), [b.id().as_str()]);

        let mut new = B::new();
        rotate_and_confirm(&mut a, &mut b, &mut new);
        // The notice A hasn't dismissed and what A last saw are under the
        // new key; nothing is left under the old one.
        let n = a.grant_notices().unwrap();
        assert_eq!((n.len(), &n[0].peer), (1, &new.id()));
        assert_eq!(
            changes_of(&n[0]),
            [(
                "cap_raised".to_owned(),
                Some(json!("2.00")),
                Some(json!("3.00"))
            )]
        );
        assert_eq!(seen_under(&a), [new.id().as_str()]);

        // The new key's first grant adds Mode 2 and raises the cap again:
        // noticed, against what A last saw from the old key.
        a.dismiss_grant_notice(&new.id()).unwrap();
        issue(&mut a, &mut new, 1, &json!([1, 2]), "50");
        let n = a.grant_notices().unwrap();
        assert_eq!((n.len(), &n[0].peer), (1, &new.id()));
        assert_eq!(
            changes_of(&n[0]),
            [
                ("mode2_added".to_owned(), None, None),
                (
                    "cap_raised".to_owned(),
                    Some(json!("3.00")),
                    Some(json!("50"))
                )
            ]
        );
    }

    /// A grant the new key sends before A's re-check is compared with what
    /// A last saw from the old key too. Its notice is held, not shown,
    /// until the re-check matches (#958: changed deliberately; before, it
    /// showed at once with no word that the key was unverified), and then
    /// shows merged with the old key's.
    #[test]
    fn a_grant_from_a_rotated_key_before_the_recheck_is_compared_too() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        issue(&mut a, &mut b, 1, &json!([1]), "2.00");
        issue(&mut a, &mut b, 2, &json!([1]), "3.00");
        let mut new = B::new();
        rotate_to(&mut a, &mut b, &new);
        issue(&mut a, &mut new, 1, &json!([1, 2]), "3.00");
        let of = |a: &Requester, id: &DeviceId| {
            let all = a.grant_notices().unwrap();
            all.into_iter()
                .find(|n| &n.peer == id)
                .map(|n| changes_of(&n))
        };
        // Held: not shown, in the app's list either, but kept.
        assert_eq!(of(&a, &new.id()), None);
        assert!(
            crate::requester::grant_notice_views(&a.store)
                .unwrap()
                .iter()
                .all(|v| v.device_id != new.id().as_str())
        );
        let kept: crate::requester::GrantNotice = serde_json::from_str(
            &a.store
                .meta(&format!("requester/grant_notice/{}", new.id()))
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(changes_of(&kept), [("mode2_added".to_owned(), None, None)]);
        // The old (verified) key's notice still shows meanwhile.
        assert!(of(&a, &b.id()).is_some());
        let before: Vec<u64> = a
            .grant_notices()
            .unwrap()
            .iter()
            .map(|n| n.at_ms)
            .chain([kept.at_ms])
            .collect();
        // The re-check matches: one notice, under the new key, with what
        // was waiting under the old one first.
        a.confirm_peer(&new.id()).unwrap();
        crate::requester::reverify::tests::b_answers(&mut a, &mut new, true);
        let s = a.reverify_view(&new.id()).unwrap().session;
        a.reverify_decide(&new.id(), &s, true).unwrap();
        assert_eq!(a.grant_notices().unwrap().len(), 1);
        // The merged notice is new to whoever was shown either one: a
        // dismiss with either earlier time leaves it.
        let merged = a.grant_notices().unwrap().remove(0);
        assert!(
            before.iter().all(|&t| merged.at_ms > t),
            "{before:?} {}",
            merged.at_ms
        );
        a.dismiss_grant_notice_shown(&new.id(), before.iter().copied().max().unwrap())
            .unwrap();
        assert_eq!(a.grant_notices().unwrap().len(), 1);
        assert_eq!(
            of(&a, &new.id()),
            Some(vec![
                (
                    "cap_raised".to_owned(),
                    Some(json!("2.00")),
                    Some(json!("3.00"))
                ),
                ("mode2_added".to_owned(), None, None)
            ])
        );
        assert_eq!(seen_under(&a), [new.id().as_str()]);
        // A device paired for the first time still gets no notice for its
        // first grant.
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        issue(&mut a, &mut b, 1, &json!([1, 2]), "50");
        assert_eq!(a.grant_notices().unwrap().len(), 0);
    }

    /// Each notice as (the device, its changes).
    fn notices_of(a: &Requester) -> Vec<(DeviceId, Changes)> {
        let all = a.grant_notices().unwrap();
        all.iter()
            .map(|n| (n.peer.clone(), changes_of(n)))
            .collect()
    }

    /// [`notices_of`], with the notices held from a new key A has not
    /// re-checked (#958): every notice row kept.
    fn kept_notices_of(a: &Requester) -> Vec<(DeviceId, Changes)> {
        a.store
            .meta_prefixed("requester/grant_notice/")
            .unwrap()
            .into_iter()
            .filter_map(|(_, v)| serde_json::from_str::<crate::requester::GrantNotice>(&v).ok())
            .map(|n| (n.peer.clone(), changes_of(&n)))
            .collect()
    }

    /// Mode 2 added and the spend maximum raised from $2.00 to $1000.
    fn more() -> Changes {
        vec![
            ("mode2_added".to_owned(), None, None),
            (
                "cap_raised".to_owned(),
                Some(json!("2.00")),
                Some(json!("1000")),
            ),
        ]
    }

    fn confirm(a: &mut Requester, new: &mut B) {
        a.confirm_peer(&new.id()).unwrap();
        crate::requester::reverify::tests::b_answers(a, new, true);
        let s = a.reverify_view(&new.id()).unwrap().session;
        a.reverify_decide(&new.id(), &s, true).unwrap();
        assert!(pending_rotations(&a.store).unwrap().is_empty());
    }

    /// #958 review: a held notice can't be dismissed while it is hidden
    /// (by the device, or with any shown time), and once the re-check
    /// releases it (the old key had none) it is timed then, so a dismiss
    /// with a time from before leaves it.
    #[test]
    fn a_held_notice_cant_be_dismissed_and_is_timed_when_released() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        issue(&mut a, &mut b, 1, &json!([1]), "2.00");
        assert!(notices_of(&a).is_empty(), "a first grant");
        let mut new = B::new();
        rotate_to(&mut a, &mut b, &new);
        // A key waiting for its re-check with no notice: nothing held
        // (`task dismiss-notice` succeeds, doing nothing).
        assert!(!a.grant_notice_held(&new.id()).unwrap());
        issue(&mut a, &mut new, 1, &json!([1, 2]), "1000");
        assert_eq!(kept_notices_of(&a), [(new.id(), more())]);
        assert!(a.grant_notice_held(&new.id()).unwrap());
        a.dismiss_grant_notice(&new.id()).unwrap();
        a.dismiss_grant_notice_shown(&new.id(), u64::MAX).unwrap();
        assert_eq!(kept_notices_of(&a), [(new.id(), more())], "not dismissed");
        let held_ms = a
            .store
            .meta(&format!("requester/grant_notice/{}", new.id()))
            .unwrap()
            .and_then(|v| serde_json::from_str::<crate::requester::GrantNotice>(&v).ok())
            .unwrap()
            .at_ms;

        confirm(&mut a, &mut new);
        assert!(!a.grant_notice_held(&new.id()).unwrap());
        let shown = a.grant_notices().unwrap();
        assert_eq!(shown.len(), 1);
        assert!(shown[0].at_ms > held_ms, "timed when released");
        a.dismiss_grant_notice_shown(&new.id(), held_ms).unwrap();
        assert_eq!(notices_of(&a), [(new.id(), more())]);
        a.dismiss_grant_notice(&new.id()).unwrap();
        assert!(notices_of(&a).is_empty());
    }

    /// What a key sent while it waited for A's re-check goes with it when
    /// it rotates away unconfirmed: a later rotation back to that key is
    /// compared with what A last saw, not with what that key sent before.
    #[test]
    fn what_an_unconfirmed_key_sent_goes_when_it_rotates_away() {
        let dir = tempfile::tempdir().unwrap();
        let mut k0 = B::new();
        let mut a = a_paired_with(dir.path(), &k0);
        issue(&mut a, &mut k0, 1, &json!([1]), "2.00");
        let (mut k1, mut k2) = (B::new(), B::new());
        let at = now();
        let rotate = |a: &mut Requester, from: &mut B, to: &B, secs: i64| {
            let r = Rotation::sign(&from.key, &to.key, &to.enc, at.plus_seconds(secs)).unwrap();
            let env = from.envelope(a, "identity.update", json!({ "rotate": r }));
            assert!(matches!(
                a.receive(&env).unwrap(),
                Received::Accepted { .. }
            ));
        };
        // K1, waiting for the re-check, issues a grant with more.
        rotate(&mut a, &mut k0, &k1, 0);
        issue(&mut a, &mut k1, 1, &json!([1, 2]), "1000");
        // Kept, but held until the re-check (#958).
        assert_eq!(kept_notices_of(&a), [(k1.id(), more())]);
        assert_eq!(notices_of(&a), []);
        // K1 moves on to K2 before any re-check: nothing of K1's stays.
        rotate(&mut a, &mut k1, &k2, 1);
        assert!(!a.knows(&k1.id()));
        assert_eq!(kept_notices_of(&a), []);
        assert_eq!(seen_under(&a), [k0.id().as_str()]);
        assert!(a.grant(&k1.id()).unwrap().is_none());
        assert!(a.cards(&k1.id()).unwrap().is_empty());
        confirm(&mut a, &mut k2);
        issue(&mut a, &mut k2, 1, &json!([1]), "2.00");
        assert_eq!(notices_of(&a), []);
        assert_eq!(seen_under(&a), [k2.id().as_str()]);
        // K2 moves to K1 again, and K1 issues the grant with more: noticed,
        // before the re-check and after it.
        rotate(&mut a, &mut k2, &k1, 2);
        assert_eq!(pending_rotations(&a.store).unwrap().len(), 1);
        issue(&mut a, &mut k1, 2, &json!([1, 2]), "1000");
        assert_eq!(kept_notices_of(&a), [(k1.id(), more())]);
        assert_eq!(notices_of(&a), [], "held until the re-check (#958)");
        confirm(&mut a, &mut k1);
        assert_eq!(notices_of(&a), [(k1.id(), more())]);
        assert_eq!(seen_under(&a), [k1.id().as_str()]);
    }

    /// A device that moves to a new key and back to the last verified one
    /// before A re-checked either: that key's grant and what A noted of its
    /// grants stay, through the re-check, so a grant with more is noticed
    /// whether it comes before the re-check or after.
    #[test]
    fn rotating_back_to_the_last_verified_key_keeps_its_grant_notes() {
        for before_recheck in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let mut k0 = B::new();
            let mut a = a_paired_with(dir.path(), &k0);
            issue(&mut a, &mut k0, 1, &json!([1]), "2.00");
            let mut k1 = B::new();
            let at = now();
            let rotate = |a: &mut Requester, from: &mut B, to: &B, secs: i64| {
                let r = Rotation::sign(&from.key, &to.key, &to.enc, at.plus_seconds(secs)).unwrap();
                let env = from.envelope(a, "identity.update", json!({ "rotate": r }));
                assert!(matches!(
                    a.receive(&env).unwrap(),
                    Received::Accepted { .. }
                ));
            };
            rotate(&mut a, &mut k0, &k1, 0);
            rotate(&mut a, &mut k1, &k0, 1);
            // K0 waits for the re-check, as the key that replaces itself.
            let pending = pending_rotations(&a.store).unwrap();
            assert_eq!(pending.len(), 1);
            assert_eq!((&pending[0].old, &pending[0].new), (&k0.id(), &k0.id()));
            assert!(a.knows(&k0.id()) && !a.knows(&k1.id()));
            assert!(send(&mut a, &k0.id()).contains("safety code changed"));
            assert_eq!(seen_under(&a), [k0.id().as_str()]);
            assert!(a.grant(&k0.id()).unwrap().is_some());
            // No removal of K0 from the relay's allowlist is left queued.
            let removal = a.store.meta(&format!("{RELAY_REMOVE}{}", k0.id())).unwrap();
            assert!(removal.as_deref().is_none_or(str::is_empty), "{removal:?}");
            if before_recheck {
                issue(&mut a, &mut k0, 2, &json!([1, 2]), "1000");
                assert_eq!(notices_of(&a), [(k0.id(), more())]);
            }
            confirm(&mut a, &mut k0);
            // Its grant, and what A noted of it, are still there.
            assert!(a.grant(&k0.id()).unwrap().is_some());
            assert_eq!(seen_under(&a), [k0.id().as_str()]);
            if !before_recheck {
                assert_eq!(notices_of(&a), []);
                issue(&mut a, &mut k0, 2, &json!([1, 2]), "1000");
            }
            assert_eq!(
                notices_of(&a),
                [(k0.id(), more())],
                "before the re-check: {before_recheck}"
            );
            // The same grant again adds nothing; the notice stays.
            issue(&mut a, &mut k0, 3, &json!([1, 2]), "1000");
            assert_eq!(notices_of(&a), [(k0.id(), more())]);
            assert_eq!(seen_under(&a), [k0.id().as_str()]);
            // Declining instead forgets the key and all of it.
            rotate(&mut a, &mut k0, &k1, 2);
            rotate(&mut a, &mut k1, &k0, 3);
            assert_eq!(a.unpair(&k0.id()).unwrap(), UnpairOutcome::Declined);
            assert_eq!(notices_of(&a), []);
            assert_eq!(seen_under(&a), Vec::<String>::new());
            assert!(a.grant(&k0.id()).unwrap().is_none());
        }
    }

    /// The last verified key, waiting for its own re-check after the device
    /// came back to it, moves on to another key: what it sent is still
    /// what A holds from the device, so its successor's grant is compared
    /// with it. Also when the device then comes back to it once more.
    #[test]
    fn the_last_verified_key_keeps_its_notes_when_it_moves_on_again() {
        for back_again in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut k0 = B::new();
            let mut a = a_paired_with(dir.path(), &k0);
            issue(&mut a, &mut k0, 1, &json!([1]), "2.00");
            let (mut k1, mut k2) = (B::new(), B::new());
            let at = now();
            let rotate = |a: &mut Requester, from: &mut B, to: &B, secs: i64| {
                let r = Rotation::sign(&from.key, &to.key, &to.enc, at.plus_seconds(secs)).unwrap();
                let env = from.envelope(a, "identity.update", json!({ "rotate": r }));
                assert!(matches!(
                    a.receive(&env).unwrap(),
                    Received::Accepted { .. }
                ));
            };
            rotate(&mut a, &mut k0, &k1, 0);
            rotate(&mut a, &mut k1, &k0, 1);
            rotate(&mut a, &mut k0, &k2, 2);
            // K2 waits for the re-check, in place of K0, whose grant and
            // notes are still held.
            let pending = pending_rotations(&a.store).unwrap();
            assert_eq!(pending.len(), 1, "back again: {back_again}");
            assert_eq!((&pending[0].old, &pending[0].new), (&k0.id(), &k2.id()));
            assert!(a.grant(&k0.id()).unwrap().is_some());
            assert_eq!(seen_under(&a), [k0.id().as_str()]);
            if back_again {
                rotate(&mut a, &mut k2, &k0, 3);
                let pending = pending_rotations(&a.store).unwrap();
                assert_eq!(pending.len(), 1);
                assert_eq!((&pending[0].old, &pending[0].new), (&k0.id(), &k0.id()));
                assert!(a.grant(&k0.id()).unwrap().is_some());
                assert_eq!(seen_under(&a), [k0.id().as_str()]);
                confirm(&mut a, &mut k0);
                assert_eq!(seen_under(&a), [k0.id().as_str()]);
                issue(&mut a, &mut k0, 2, &json!([1, 2]), "1000");
                assert_eq!(notices_of(&a), [(k0.id(), more())]);
            } else {
                confirm(&mut a, &mut k2);
                assert_eq!(seen_under(&a), [k2.id().as_str()]);
                assert!(a.grant(&k0.id()).unwrap().is_none());
                issue(&mut a, &mut k2, 1, &json!([1, 2]), "1000");
                assert_eq!(notices_of(&a), [(k2.id(), more())]);
            }
        }
    }

    /// "The codes don't match": what the new key sent goes too.
    #[test]
    fn a_declined_rotation_forgets_what_the_new_key_sent() {
        let dir = tempfile::tempdir().unwrap();
        let mut k0 = B::new();
        let mut a = a_paired_with(dir.path(), &k0);
        issue(&mut a, &mut k0, 1, &json!([1]), "2.00");
        let mut k1 = B::new();
        rotate_to(&mut a, &mut k0, &k1);
        issue(&mut a, &mut k1, 1, &json!([1, 2]), "1000");
        // Kept, but held until the re-check (#958).
        assert_eq!(kept_notices_of(&a), [(k1.id(), more())]);
        assert_eq!(notices_of(&a), []);
        // As a pair whose interrupted re-check could not be recorded.
        a.store
            .set_meta(&format!("requester/reverify_unrecorded/{}", k1.id()), "1")
            .unwrap();
        assert_eq!(a.unpair(&k1.id()).unwrap(), UnpairOutcome::Declined);
        assert!(!a.knows(&k1.id()));
        assert_eq!(kept_notices_of(&a), []);
        assert_eq!(seen_under(&a), Vec::<String>::new());
        assert!(a.grant(&k1.id()).unwrap().is_none());
        assert!(a.grant(&k0.id()).unwrap().is_none());
        assert!(
            a.store
                .meta_prefixed("requester/reverify_unrecorded/")
                .unwrap()
                .is_empty()
        );
    }

    /// A pair with a held grant but nothing noted per agent (a store from
    /// before those rows were kept): across a rotation, the held grant
    /// stands in, so a grant with more from the new key is noticed,
    /// whether it comes before A's re-check or after.
    #[test]
    fn the_held_grant_stands_in_across_a_rotation() {
        let unnoted = |a: &Requester| {
            for (k, _) in a.store.meta_prefixed("requester/grant_seen/").unwrap() {
                a.store.delete_meta(&k).unwrap();
            }
        };
        for before_recheck in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let mut k0 = B::new();
            let mut a = a_paired_with(dir.path(), &k0);
            issue(&mut a, &mut k0, 1, &json!([1]), "2.00");
            unnoted(&a);
            assert!(a.grant(&k0.id()).unwrap().is_some());
            let mut k1 = B::new();
            rotate_to(&mut a, &mut k0, &k1);
            if before_recheck {
                issue(&mut a, &mut k1, 1, &json!([1, 2]), "1000");
                confirm(&mut a, &mut k1);
            } else {
                confirm(&mut a, &mut k1);
                assert_eq!(seen_under(&a), [k1.id().as_str()]);
                issue(&mut a, &mut k1, 1, &json!([1, 2]), "1000");
            }
            assert_eq!(
                notices_of(&a),
                [(k1.id(), more())],
                "before the re-check: {before_recheck}"
            );
        }
        // The same without a rotation: the held grant stands in as before.
        let dir = tempfile::tempdir().unwrap();
        let mut k0 = B::new();
        let mut a = a_paired_with(dir.path(), &k0);
        issue(&mut a, &mut k0, 1, &json!([1]), "2.00");
        unnoted(&a);
        issue(&mut a, &mut k0, 2, &json!([1, 2]), "1000");
        assert_eq!(notices_of(&a), [(k0.id(), more())]);
    }

    /// A key still waiting for its re-check rotates again: only the newest
    /// rotation stays pending, chained to the last verified key.
    #[test]
    fn a_second_rotation_before_the_recheck_replaces_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let mut first = B::new();
        let second = B::new();
        let at = now();
        let r1 = Rotation::sign(&b.key, &first.key, &first.enc, at).unwrap();
        let env = b.envelope(&a, "identity.update", json!({ "rotate": r1 }));
        a.receive(&env).unwrap();
        assert_eq!(pending_rotations(&a.store).unwrap().len(), 1);
        let r2 = Rotation::sign(&first.key, &second.key, &second.enc, at.plus_seconds(1)).unwrap();
        let env = first.envelope(&a, "identity.update", json!({ "rotate": r2 }));
        a.receive(&env).unwrap();
        let pending = pending_rotations(&a.store).unwrap();
        assert_eq!(pending.len(), 1, "{pending:?}");
        assert_eq!(pending[0].new, second.id());
        assert_eq!(pending[0].old, b.id(), "chained to the last verified key");
        assert!(!a.knows(&first.id()));
        assert!(
            DataDir::new(dir.path())
                .load_peer(&first.id())
                .unwrap()
                .is_none()
        );
        assert!(a.knows(&second.id()));
        let views = peer_views(dir.path(), &a.store).unwrap();
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].status, PeerStatus::SafetyCodeChanged);
        assert_eq!(views[0].replaces.as_deref(), Some(b.id().as_str()));
    }

    #[test]
    fn a_pair_remove_sealed_before_the_pairing_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        // Sealed ten minutes before this pair was made: of an earlier pair.
        let old = b.envelope_at(&a, "pair.remove", json!({}), now().plus_seconds(-600));
        assert!(matches!(
            a.receive(&old).unwrap(),
            Received::Accepted { .. }
        ));
        assert!(a.knows(&b.id()));
        assert_eq!(task(&a).state, Some(TaskState::Working));
        assert!(unpaired_notices(&a.store).unwrap().is_empty());
        // One sealed since unpairs.
        let fresh = b.envelope(&a, "pair.remove", json!({}));
        a.receive(&fresh).unwrap();
        assert!(!a.knows(&b.id()));
    }

    /// [`a_paired_with`], for a pair made as the joiner whose inviter's clock
    /// is `skew_s` seconds ahead of this one (behind when negative): the pin
    /// keeps the inviter's `pair.accept` time, on the inviter's clock.
    fn a_paired_with_a_skewed_inviter(dir: &std::path::Path, b: &B, skew_s: i64) -> Requester {
        pin(dir, b);
        let dd = DataDir::new(dir);
        let mut stored = dd.load_peer(&b.id()).unwrap().unwrap();
        stored.peer_paired_at_ms = u64::try_from(now().plus_seconds(skew_s).unix_millis()).ok();
        dd.save_peer(&stored).unwrap();
        Requester::open(dir).unwrap()
    }

    /// #333: the joiner compares the inviter's `pair.remove` with the
    /// inviter's own pairing time, whatever the two clocks say. An inviter
    /// whose clock is behind by more than the fallback's 5 minutes (its
    /// accept was sealed 10 minutes in this device's past) still unpairs
    /// this device: only the pin's own `peer_paired_at_ms` can say so.
    #[test]
    fn a_remove_from_an_inviter_with_a_slow_clock_unpairs_the_joiner() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with_a_skewed_inviter(dir.path(), &b, -600);
        // Sealed 30 s after the accept, on the inviter's clock: 9.5 minutes
        // before this device's `paired_at`.
        let remove = b.envelope_at(&a, "pair.remove", json!({}), now().plus_seconds(-570));
        a.receive(&remove).unwrap();
        assert!(!a.knows(&b.id()), "the pair ends on this side too");
    }

    /// #333: an inviter whose clock is ahead (accept sealed 4 minutes in
    /// this device's future): a `pair.remove` of an earlier pair, sealed
    /// before that accept on its clock, is still ignored, though it is
    /// later than this device's `paired_at`; one sealed since unpairs.
    #[test]
    fn a_stale_remove_from_an_inviter_with_a_fast_clock_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with_a_skewed_inviter(dir.path(), &b, 240);
        let stale = b.envelope_at(&a, "pair.remove", json!({}), now().plus_seconds(120));
        a.receive(&stale).unwrap();
        assert!(a.knows(&b.id()), "a remove of an earlier pair is ignored");
        let fresh = b.envelope_at(&a, "pair.remove", json!({}), now().plus_seconds(250));
        a.receive(&fresh).unwrap();
        assert!(!a.knows(&b.id()));
    }

    /// #333: a pin without the inviter's pairing time (an older one) uses
    /// this device's `paired_at` with the 5-minute tolerance: a remove sealed
    /// within it unpairs, one sealed before it is of an earlier pair.
    #[test]
    fn a_pin_without_the_peers_time_uses_the_tolerance() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let before = b.envelope_at(&a, "pair.remove", json!({}), now().plus_seconds(-400));
        a.receive(&before).unwrap();
        assert!(a.knows(&b.id()), "older than the tolerance: ignored");
        let within = b.envelope_at(&a, "pair.remove", json!({}), now().plus_seconds(-200));
        a.receive(&within).unwrap();
        assert!(!a.knows(&b.id()), "within the tolerance: acted on");
    }

    /// #333: a remove sealed at exactly the inviter's pairing time counts as
    /// since the pairing (a tie acts, as on B's connector).
    #[test]
    fn a_remove_sealed_at_the_peers_pairing_time_unpairs() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with_a_skewed_inviter(dir.path(), &b, -60);
        let at = now().plus_seconds(-60);
        let stored_ms = DataDir::new(dir.path())
            .load_peer(&b.id())
            .unwrap()
            .unwrap()
            .peer_paired_at_ms
            .unwrap();
        // The pin's time, to the millisecond (`now()` moved since).
        let tie = Timestamp::from_unix_millis(i64::try_from(stored_ms).unwrap());
        let _ = at;
        let remove = b.envelope_at(&a, "pair.remove", json!({}), tie);
        a.receive(&remove).unwrap();
        assert!(!a.knows(&b.id()));
    }

    #[test]
    fn pairing_again_drops_what_an_unpairing_left_behind() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        // A unpaired B while the relay was unreachable: the pair.remove and
        // the peers.remove are still queued.
        let a = {
            let mut a = a_paired_with(dir.path(), &b);
            assert_eq!(a.unpair(&b.id()).unwrap(), UnpairOutcome::Unpaired);
            assert_eq!(a.store.outbox_pending().unwrap().len(), 1);
            a
        };
        // The two pair again before that went out.
        pin(dir.path(), &b);
        drop(a);
        let mut a = Requester::open(dir.path()).unwrap();
        assert!(a.knows(&b.id()));
        assert!(
            a.store.outbox_pending().unwrap().is_empty(),
            "the old remove is not sent"
        );
        assert!(
            a.store
                .meta(&format!("{RELAY_REMOVE}{}", b.id()))
                .unwrap()
                .is_none()
        );
        // B unpairs this device, and the two pair again: one entry, paired.
        let remove = b.envelope(&a, "pair.remove", json!({}));
        a.receive(&remove).unwrap();
        assert_eq!(unpaired_notices(&a.store).unwrap().len(), 1);
        pin(dir.path(), &b);
        // The note is not shown next to the new pair, even before it loads.
        let views = peer_views(dir.path(), &a.store).unwrap();
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].status, PeerStatus::Paired);
        a.reload_peers().unwrap();
        assert!(unpaired_notices(&a.store).unwrap().is_empty());
        assert!(a.knows(&b.id()));
    }

    /// The path of `id`'s pin in `dir`.
    pub(crate) fn pin_path(dir: &std::path::Path, id: &DeviceId) -> std::path::PathBuf {
        DataDir::new(dir)
            .peers_dir()
            .unwrap()
            .join(format!("{id}.json"))
    }

    /// A rotation to a key whose pin is there but can't be read is
    /// refused, and the old key is forgotten all the same (it signed its
    /// move away): no key of the device is trusted, and the pin that
    /// can't be read is left as it is.
    #[test]
    fn a_rotation_to_a_key_whose_pin_cant_be_read_forgets_the_old_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        a.store
            .set_meta(&format!("{GRANT}{}", b.id()), "{}")
            .unwrap();
        a.store
            .set_meta(&format!("{RELAY_ALLOW}{}", b.id()), &allowlist_row(RELAY))
            .unwrap();
        let new = B::new();
        let unreadable = pin_path(dir.path(), &new.id());
        std::fs::write(&unreadable, b"not a pin").unwrap();
        assert!(DataDir::new(dir.path()).load_peer(&new.id()).is_err());

        let r = Rotation::sign(&b.key, &new.key, &new.enc, now()).unwrap();
        let env = b.envelope(&a, "identity.update", json!({ "rotate": r }));
        assert!(matches!(
            a.receive(&env).unwrap(),
            Received::Accepted { .. }
        ));
        // The new key is not taken.
        assert!(!a.knows(&new.id()));
        assert!(pending_rotations(&a.store).unwrap().is_empty());
        let meta = |k: String| a.store.meta(&k).unwrap();
        assert!(meta(format!("{ROTATION}{}", new.id())).is_none());
        assert!(meta(format!("{RELAY_ALLOW}{}", new.id())).is_none());
        assert_eq!(std::fs::read(&unreadable).unwrap(), b"not a pin");
        // The old key is forgotten, with its grant, and off the allowlist.
        assert!(!a.knows(&b.id()));
        assert!(
            DataDir::new(dir.path())
                .load_peer(&b.id())
                .unwrap()
                .is_none()
        );
        assert!(meta(format!("{GRANT}{}", b.id())).is_none());
        assert!(meta(format!("{RELAY_ALLOW}{}", b.id())).is_none());
        assert!(meta(format!("{RELAY_REMOVE}{}", b.id())).is_some());
        assert!(meta(format!("{RETIRE}{}", b.id())).is_none(), "carried out");
        assert_eq!(task(&a).state, Some(TaskState::Canceled));
        assert_eq!(task(&a).reason.as_deref(), Some(reason::PEER_KEY_ROTATED));
        assert!(send(&mut a, &b.id()).contains("not paired"));
        // The key whose pin can't be read is not "not paired": the
        // refusal says so, and how to get out of it.
        let refused = send(&mut a, &new.id());
        assert!(!refused.contains("not paired"), "{refused}");
        assert!(refused.contains("can't be read"), "{refused}");
        assert!(refused.contains("delete the file"), "{refused}");
        assert!(peer_views(dir.path(), &a.store).unwrap().is_empty());
    }

    /// Erasing relay data (#561, nit 4): a real pending rotation's row goes,
    /// and with it the old key's grant, cards and import mark (they were
    /// kept until A's re-check, which can no longer happen).
    #[test]
    fn an_erase_forgets_a_pending_rotations_old_key_documents() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let new = B::new();
        let r = Rotation::sign(&b.key, &new.key, &new.enc, now()).unwrap();
        let env = b.envelope(&a, "identity.update", json!({ "rotate": r }));
        a.receive(&env).unwrap();
        let pending = pending_rotations(&a.store).unwrap();
        assert_eq!(pending.len(), 1, "a real rotation row");
        assert_eq!(pending[0].old, b.id());
        a.store
            .set_meta(&format!("{GRANT}{}", b.id()), "{}")
            .unwrap();
        a.store
            .set_meta(&format!("{CARD}{}/g1/agent", b.id()), "{}")
            .unwrap();
        a.store
            .set_meta(&format!("{IMPORTED}{}", b.id()), "1")
            .unwrap();
        a.retire_all_after_erase(&[new.id()], true).unwrap();
        assert!(pending_rotations(&a.store).unwrap().is_empty());
        assert!(a.store.meta_prefixed(ROTATION).unwrap().is_empty());
        let old = b.id();
        assert!(a.store.meta(&format!("{GRANT}{old}")).unwrap().is_none());
        assert!(
            a.store
                .meta_prefixed(&format!("{CARD}{old}/"))
                .unwrap()
                .is_empty()
        );
        assert!(a.store.meta(&format!("{IMPORTED}{old}")).unwrap().is_none());
        assert!(!a.knows(&new.id()), "the new key's pair is forgotten");
    }

    /// A rotation to a key that is already paired is refused, and the old
    /// key is forgotten all the same; the paired key is left as it is.
    #[test]
    fn a_rotation_to_an_already_paired_key_forgets_the_old_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let c = B::new();
        pin(dir.path(), &c);
        let mut a = a_paired_with(dir.path(), &b);
        let before = std::fs::read(pin_path(dir.path(), &c.id())).unwrap();
        let r = Rotation::sign(&b.key, &c.key, &c.enc, now()).unwrap();
        let env = b.envelope(&a, "identity.update", json!({ "rotate": r }));
        a.receive(&env).unwrap();
        assert!(!a.knows(&b.id()));
        assert!(pending_rotations(&a.store).unwrap().is_empty());
        assert_eq!(task(&a).reason.as_deref(), Some(reason::PEER_KEY_ROTATED));
        assert!(a.knows(&c.id()));
        assert!(a.peers[&c.id()].safety_code_verified);
        assert_eq!(
            std::fs::read(pin_path(dir.path(), &c.id())).unwrap(),
            before
        );
    }

    /// A key waiting for its re-check rotates again to a key whose pin
    /// can't be read: refused, and that key's rotation row and the last
    /// verified key's grant go with it.
    #[test]
    fn a_refused_second_rotation_drops_the_first_one_too() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        a.store
            .set_meta(&format!("{GRANT}{}", b.id()), "{}")
            .unwrap();
        let mut first = B::new();
        let second = B::new();
        let at = now();
        let r1 = Rotation::sign(&b.key, &first.key, &first.enc, at).unwrap();
        let env = b.envelope(&a, "identity.update", json!({ "rotate": r1 }));
        a.receive(&env).unwrap();
        assert_eq!(pending_rotations(&a.store).unwrap().len(), 1);
        std::fs::write(pin_path(dir.path(), &second.id()), b"not a pin").unwrap();
        let r2 = Rotation::sign(&first.key, &second.key, &second.enc, at.plus_seconds(1)).unwrap();
        let env = first.envelope(&a, "identity.update", json!({ "rotate": r2 }));
        a.receive(&env).unwrap();
        assert!(!a.knows(&first.id()) && !a.knows(&second.id()));
        assert!(pending_rotations(&a.store).unwrap().is_empty());
        assert!(a.store.meta_prefixed(ROTATION).unwrap().is_empty());
        assert!(
            a.store.meta_prefixed(ROTATED_AT).unwrap().is_empty(),
            "the time of the rotation that pinned the first key goes too"
        );
        assert!(
            a.store
                .meta(&format!("{GRANT}{}", b.id()))
                .unwrap()
                .is_none()
        );
        assert!(peer_views(dir.path(), &a.store).unwrap().is_empty());
    }

    /// A pending rotation whose new key's pin can't be read holds up no
    /// other forgetting: a later `pair.remove` from another device is
    /// carried out at once.
    #[test]
    fn a_rotation_that_cant_be_finished_holds_up_no_unpairing() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut c = B::new();
        pin(dir.path(), &c);
        let mut a = a_paired_with(dir.path(), &b);
        let new = B::new();
        let r = Rotation::sign(&b.key, &new.key, &new.enc, now()).unwrap();
        let env = b.envelope(&a, "identity.update", json!({ "rotate": r }));
        a.receive(&env).unwrap();
        // The new key's pin can't be read, and its row says not pinned yet.
        let key = format!("{ROTATION}{}", new.id());
        let mut row: Value = serde_json::from_str(&a.store.meta(&key).unwrap().unwrap()).unwrap();
        row["pinned"] = json!(false);
        a.store.set_meta(&key, &row.to_string()).unwrap();
        std::fs::write(pin_path(dir.path(), &new.id()), b"not a pin").unwrap();
        assert!(a.finish_retirements().is_ok());

        let remove = c.envelope(&a, "pair.remove", json!({}));
        a.receive(&remove).unwrap();
        assert!(!a.knows(&c.id()), "forgotten at once");
        assert!(
            DataDir::new(dir.path())
                .load_peer(&c.id())
                .unwrap()
                .is_none()
        );
        assert!(a.store.meta(&key).unwrap().is_some(), "tried again later");
    }

    /// A re-check that matches settles a re-check owed by the key it
    /// checked, a rotated key included (the reload that trusts it does not
    /// flag it again).
    #[test]
    fn a_match_settles_a_recheck_owed() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let mut new = B::new();
        let r = Rotation::sign(&b.key, &new.key, &new.enc, now()).unwrap();
        let env = b.envelope(&a, "identity.update", json!({ "rotate": r }));
        a.receive(&env).unwrap();
        a.store
            .set_meta(
                &format!("{}{}", super::super::reverify::UNRECORDED, new.id()),
                "1",
            )
            .unwrap();
        a.confirm_peer(&new.id()).unwrap();
        crate::requester::reverify::tests::b_answers(&mut a, &mut new, true);
        let s = a.reverify_view(&new.id()).unwrap().session;
        a.reverify_decide(&new.id(), &s, true).unwrap();
        assert!(!a.recheck_owed(&new.id()).unwrap());
        assert!(a.verified(&new.id()));
        assert!(
            DataDir::new(dir.path())
                .load_peer(&new.id())
                .unwrap()
                .unwrap()
                .record
                .safety_code_verified
        );
        assert_eq!(
            peer_views(dir.path(), &a.store).unwrap()[0].status,
            PeerStatus::Paired
        );
    }

    /// Declining a rotated key ends a re-check session started with it.
    #[test]
    fn declining_a_rotated_key_ends_its_recheck_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let new = B::new();
        let r = Rotation::sign(&b.key, &new.key, &new.enc, now()).unwrap();
        let env = b.envelope(&a, "identity.update", json!({ "rotate": r }));
        a.receive(&env).unwrap();
        a.confirm_peer(&new.id()).unwrap();
        assert!(a.reverify_view(&new.id()).is_some());
        assert_eq!(a.unpair(&new.id()).unwrap(), UnpairOutcome::Declined);
        assert!(a.reverify_view(&new.id()).is_none());
        assert!(a.reverify_start(&new.id()).is_err(), "not paired");
    }

    /// A pin that is there but can't be read is never "not paired":
    /// unpairing it is an error and changes nothing; once it reads again,
    /// unpairing works.
    #[test]
    fn unpairing_a_device_whose_pin_cant_be_read_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let b = B::new();
        pin(dir.path(), &b);
        let path = pin_path(dir.path(), &b.id());
        let good = std::fs::read(&path).unwrap();
        std::fs::write(&path, b"not a pin").unwrap();
        let mut a = Requester::open(dir.path()).unwrap();
        assert!(!a.knows(&b.id()));
        let err = a.unpair(&b.id()).unwrap_err().to_string();
        assert!(err.contains("can't be read"), "{err}");
        assert!(a.store.outbox_pending().unwrap().is_empty());
        assert!(a.store.meta_prefixed(RETIRE).unwrap().is_empty());
        assert!(
            a.store
                .meta(&format!("{RELAY_REMOVE}{}", b.id()))
                .unwrap()
                .is_none()
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"not a pin");

        std::fs::write(&path, &good).unwrap();
        assert_eq!(a.unpair(&b.id()).unwrap(), UnpairOutcome::Unpaired);
        assert!(!path.exists());
    }

    /// Unix: the same with a pin this user may not open (mode 000).
    #[cfg(unix)]
    #[test]
    fn unpairing_a_device_whose_pin_cant_be_opened_is_an_error() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let b = B::new();
        pin(dir.path(), &b);
        let path = pin_path(dir.path(), &b.id());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&path).is_ok() {
            // Permissions don't bind this user (root): nothing to test.
            return;
        }
        let mut a = Requester::open(dir.path()).unwrap();
        assert!(a.unpair(&b.id()).is_err());
        assert!(a.store.outbox_pending().unwrap().is_empty());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(
            DataDir::new(dir.path())
                .load_peer(&b.id())
                .unwrap()
                .unwrap()
                .record
                .safety_code_verified,
            "the pin is untouched"
        );
    }

    #[test]
    fn codes_that_do_not_match_discard_the_new_key_without_a_word_to_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let new = B::new();
        let r = Rotation::sign(&b.key, &new.key, &new.enc, now()).unwrap();
        let env = b.envelope(&a, "identity.update", json!({ "rotate": r }));
        a.receive(&env).unwrap();
        let queued = a.store.outbox_pending().unwrap().len();
        assert_eq!(a.unpair(&new.id()).unwrap(), UnpairOutcome::Declined);
        assert_eq!(a.store.outbox_pending().unwrap().len(), queued);
        assert!(
            DataDir::new(dir.path())
                .load_peer(&new.id())
                .unwrap()
                .is_none()
        );
        assert!(pending_rotations(&a.store).unwrap().is_empty());
        assert!(peer_views(dir.path(), &a.store).unwrap().is_empty());
        assert!(a.confirm_peer(&new.id()).is_err());
    }

    /// #279 PR 5, S-28: a grant and a card from B's new key that A has not
    /// re-checked yet are held: kept (to show B's agents as unverified,
    /// and for the re-check to carry on), but nothing acts on them. No
    /// task can be sent to the new key, nothing is queued for it, and an
    /// event from it about a task A never sent to it adopts nothing. Once
    /// the re-check matches, the same grant and card are A's to use.
    #[test]
    fn a_grant_and_card_from_an_unverified_new_key_are_held_until_the_recheck() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let mut new = B::new();
        rotate_to(&mut a, &mut b, &new);
        issue(&mut a, &mut new, 1, &json!([1]), "2.00");
        let grant: Value = serde_json::from_str(
            &a.store
                .meta(&format!("{GRANT}{}", new.id()))
                .unwrap()
                .expect("the new key's grant is kept"),
        )
        .unwrap();
        let card = card_from(&new, &grant, 1, &json!({}));
        let env = new.envelope(&a, "card.update", json!({ "cards": [card] }));
        a.receive(&env).unwrap();
        assert!(
            !a.store
                .meta_prefixed(&format!("{CARD}{}/", new.id()))
                .unwrap()
                .is_empty(),
            "the new key's card is kept"
        );
        let tasks_before = a.store.tasks().unwrap();
        // Events from the new key: one about A's task to the old key by its
        // ID, one naming that task as the one it resubmits. Neither changes
        // that task (ended `peer_key_rotated`) nor adopts or makes one.
        for ev in [
            json!({"a2a_version": "1.0", "event": {"statusUpdate": {
                "taskId": "t1", "contextId": "c",
                "status": {"state": "TASK_STATE_COMPLETED"},
                "metadata": {batonly_core::a2a::TASK_EXTENSION: {}}}}}),
            json!({"a2a_version": "1.0", "event": {"statusUpdate": {
                "taskId": "t2", "contextId": "c",
                "status": {"state": "TASK_STATE_WORKING"},
                "metadata": {batonly_core::a2a::TASK_EXTENSION: {"resubmit_of": "t1"}}}}}),
        ] {
            let env = new.envelope(&a, "a2a.event", ev);
            a.receive(&env).unwrap();
        }
        assert_eq!(a.store.tasks().unwrap(), tasks_before);
        assert_eq!(task(&a).reason.as_deref(), Some(reason::PEER_KEY_ROTATED));
        assert!(a.task_of(&new.id(), "t1").unwrap().is_none());
        assert!(a.task_of(&new.id(), "t2").unwrap().is_none());
        let to_send = SendTask {
            text: "hi".into(),
            agent_id: Some("research".into()),
            skill_id: Some("summarise".into()),
            mode: Some(1),
            ..SendTask::default()
        };
        let refused = a.send_task(&new.id(), &to_send).unwrap_err().to_string();
        assert!(refused.contains("safety code changed"), "{refused}");
        assert!(a.relay_for(&new.id()).is_ok(), "pinned, for the re-check");
        assert!(
            a.store
                .outbox_pending()
                .unwrap()
                .iter()
                .all(|e| e.peer != new.id().as_str()),
            "nothing is queued for the unverified key"
        );
        // The re-check matches: the grant and card the new key sent are
        // used as they are, with no new grant needed.
        confirm(&mut a, &mut new);
        assert!(a.grant(&new.id()).unwrap().is_some());
        a.send_task(&new.id(), &to_send).unwrap();
    }

    /// #279 PR 5, the vanished-pin rule (provider-key-rotation.md § 3.3),
    /// for B's key change and A's re-check of it: no allowlist change puts
    /// back a key A forgot or adds one A already pins. A reopened A queues
    /// none; after B's key change the old key is only taken off (the new
    /// key's own row, written when A pins it and when its re-check
    /// matches, is made as on the next connection); a later rotation
    /// signed by the forgotten old key (a thief's) is dropped as from an
    /// unknown sender and allows nothing; and a rotation to a key A
    /// already pins allows nothing either. A's own key rotation is not
    /// covered: it allows every pinned peer under A's new ID (a known
    /// residual, § 3.3).
    #[test]
    fn b_s_key_change_and_the_recheck_allow_no_forgotten_or_pinned_key() {
        let allowed = |a: &Requester| -> Vec<String> {
            a.store
                .meta_prefixed(RELAY_ALLOW)
                .unwrap()
                .into_iter()
                .map(|(k, _)| k[RELAY_ALLOW.len()..].to_owned())
                .collect()
        };
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let c = B::new();
        pin(dir.path(), &c);
        let a = a_paired_with(dir.path(), &b);
        assert!(allowed(&a).is_empty());
        drop(a);
        let mut a = Requester::open(dir.path()).unwrap();
        a.finish_retirements().unwrap();
        assert!(allowed(&a).is_empty(), "opening re-asserts nothing");

        // B moves to `new` and A re-checks it.
        let mut new = B::new();
        rotate_and_confirm(&mut a, &mut b, &mut new);
        assert!(!allowed(&a).contains(&b.id().as_str().to_owned()));
        assert!(
            a.store
                .meta(&format!("{RELAY_REMOVE}{}", b.id()))
                .unwrap()
                .is_some(),
            "the old key is taken off"
        );
        // The allowlist changes are made (as on the next connection).
        for (k, _) in a.store.meta_prefixed(RELAY_ALLOW).unwrap() {
            a.store.delete_meta(&k).unwrap();
        }
        // A thief with the old key sends its own rotation, to a third key.
        let third = B::new();
        let r = Rotation::sign(&b.key, &third.key, &third.enc, now()).unwrap();
        let env = b.envelope(&a, "identity.update", json!({ "rotate": r }));
        assert_eq!(
            a.receive(&env).unwrap(),
            Received::Dropped(ErrorCode::UnknownSender)
        );
        assert!(allowed(&a).is_empty());
        assert!(!a.knows(&third.id()) && !a.knows(&b.id()));
        assert!(pending_rotations(&a.store).unwrap().is_empty());
        // The new key moves to `c`, which A already pins: refused, and
        // nothing is allowed for `c` (or the new key).
        let r = Rotation::sign(&new.key, &c.key, &c.enc, now().plus_seconds(1)).unwrap();
        let env = new.envelope(&a, "identity.update", json!({ "rotate": r }));
        a.receive(&env).unwrap();
        assert!(allowed(&a).is_empty(), "{:?}", allowed(&a));
        assert!(a.knows(&c.id()) && !a.knows(&new.id()));
        drop(a);
        let mut a = Requester::open(dir.path()).unwrap();
        a.finish_retirements().unwrap();
        assert!(allowed(&a).is_empty(), "reopened: still nothing");
    }

    /// A's grant from `b`: the spec example, issued by `b` to `a`, with no
    /// end in sight. Stored as accepted (A stores only grants it verified).
    fn store_grant_from(a: &Requester, b: &B) -> Value {
        let mut g: Value = serde_json::from_str(include_str!(
            "../../../../docs/protocol/examples/grant.valid.json"
        ))
        .unwrap();
        g["provider"] = json!(b.id().as_str());
        g["requester"] = json!(a.device_id().as_str());
        g["expires_at"] = json!("2099-01-01T00:00:00Z");
        a.store
            .set_meta(&format!("{GRANT}{}", b.id()), &g.to_string())
            .unwrap();
        g
    }

    /// The spec example's card for `research`, made by `b` for `grant` at
    /// `card_revision`, with `extra` in its compute extension (and no
    /// `isolation` unless `extra` has it), signed.
    fn card_from(b: &B, grant: &Value, card_revision: u64, extra: &Value) -> Value {
        let mut card: Value = serde_json::from_str(include_str!(
            "../../../../docs/protocol/examples/agent-card.valid.json"
        ))
        .unwrap();
        card.as_object_mut().unwrap().remove("signatures");
        card["supportedInterfaces"][0]["url"] =
            json!(format!("batonly:{}/agents/research", b.id().as_str()));
        let params = card["capabilities"]["extensions"][0]["params"]
            .as_object_mut()
            .unwrap();
        params.insert("provider".into(), json!(b.id().as_str()));
        params.insert("grant_id".into(), grant["grant_id"].clone());
        params.insert("grant_revision".into(), grant["revision"].clone());
        params.insert("card_revision".into(), json!(card_revision));
        // The example says `isolation: shared` (what the connector sends
        // today); a card here says it only through `extra`, so `{}` is a
        // card without the field (an older connector, or a downgrade).
        params.remove("isolation");
        for (k, v) in extra.as_object().unwrap() {
            params.insert(k.clone(), v.clone());
        }
        let sig = batonly_core::jws::sign(
            &card,
            b.key.signing_key(),
            batonly_core::jws::DocumentType::AgentCard,
        )
        .unwrap();
        card["signatures"] = json!([sig]);
        card
    }

    /// starter-tasks.md § 3.4: A keeps the highest `card_revision`, so a
    /// late card (an older revision, or the same one again) never lowers
    /// the free-task count; a newer card does, as B's reset or refund
    /// would. A grant without `starter` ignores the status; one that
    /// gives it shows it.
    #[test]
    fn a_late_card_never_lowers_the_starter_count() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let bid = b.id();
        let mut grant: Value = serde_json::from_str(include_str!(
            "../../../../docs/protocol/examples/grant.starter.valid.json"
        ))
        .unwrap();
        grant["provider"] = json!(bid.as_str());
        grant["requester"] = json!(a.device_id().as_str());
        grant["expires_at"] = json!("2099-01-01T00:00:00Z");
        a.store
            .set_meta(&format!("{GRANT}{bid}"), &grant.to_string())
            .unwrap();
        let mut card = |a: &mut Requester, rev: u64, used: Option<u64>| {
            let extra = used.map_or(
                json!({}),
                |u| json!({"starter": {"used": u, "of": 3, "spend_usd": "0.25"}}),
            );
            let card = card_from(&b, &grant, rev, &extra);
            let env = b.envelope(a, "card.update", json!({ "cards": [card] }));
            a.receive(&env).unwrap();
        };
        let held = |a: &Requester| -> (u64, Option<crate::model::StarterStatus>) {
            let cards = a.cards(&bid).unwrap();
            assert_eq!(cards.len(), 1);
            let g = batonly_core::grant::Grant::from_value(&grant).unwrap();
            let s = crate::cards::summarize(&cards[0], &g, &bid, "", now()).unwrap();
            (crate::cards::card_revision(&cards[0]).unwrap(), s.starter)
        };
        let status = |used| {
            Some(crate::model::StarterStatus {
                used,
                of: 3,
                spend_usd: "0.25".into(),
            })
        };
        card(&mut a, 2, Some(1));
        assert_eq!(held(&a), (2, status(1)));
        card(&mut a, 5, Some(3));
        assert_eq!(held(&a), (5, status(3)));
        // Late: older revisions, and the same one again with a lower count.
        card(&mut a, 4, Some(2));
        card(&mut a, 3, Some(0));
        card(&mut a, 5, Some(1));
        assert_eq!(held(&a), (5, status(3)), "a late card changed the count");
        // A newer card is B's word, up or down (a reset, a refund).
        card(&mut a, 6, Some(2));
        assert_eq!(held(&a), (6, status(2)));
        // A newer card with no status: no hint, and an older one with a
        // status does not bring it back.
        card(&mut a, 7, None);
        assert_eq!(held(&a), (7, None));
        card(&mut a, 6, Some(1));
        assert_eq!(held(&a), (7, None));
    }

    /// A card sealed before its grant is not lost: A asks B for its cards
    /// again, and keeps the answer once the grant is there.
    #[test]
    fn a_card_sealed_before_its_grant_asks_for_cards_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let bid = b.id();
        let mut grant: Value = serde_json::from_str(include_str!(
            "../../../../docs/protocol/examples/grant.valid.json"
        ))
        .unwrap();
        grant["provider"] = json!(bid.as_str());
        grant["requester"] = json!(a.device_id().as_str());
        grant["expires_at"] = json!("2099-01-01T00:00:00Z");
        grant["signatures"] = json!([]);
        let sig = batonly_core::jws::sign(
            &grant,
            b.key.signing_key(),
            batonly_core::jws::DocumentType::Grant,
        )
        .unwrap();
        grant["signatures"] = json!([sig]);
        let card = card_from(&b, &grant, 1, &json!({}));
        let env = b.envelope(&mut a, "card.update", json!({ "cards": [card.clone()] }));
        let got = a.receive(&env).unwrap();
        assert!(matches!(got, Received::Accepted { .. }), "{got:?}");
        assert!(a.cards(&bid).unwrap().is_empty(), "no grant yet");
        assert_eq!(
            b.queued(&a, "card.list").len(),
            1,
            "a card before its grant asks again"
        );
        let env = b.envelope(&mut a, "grant.issue", json!({ "grant": grant }));
        assert!(matches!(
            a.receive(&env).unwrap(),
            Received::Accepted { .. }
        ));
        let env = b.envelope(&mut a, "card.update", json!({ "cards": [card] }));
        assert!(matches!(
            a.receive(&env).unwrap(),
            Received::Accepted { .. }
        ));
        assert_eq!(a.cards(&bid).unwrap().len(), 1);
    }

    fn became_shared(a: &Requester) -> Vec<crate::model::AgentNotice> {
        super::super::agent_notices(&a.store)
            .unwrap()
            .into_iter()
            .filter(|n| n.code == crate::model::notice::AGENT_BECAME_SHARED)
            .collect()
    }

    /// instances.md § 6.2: A remembers the last `isolation` per B device
    /// and agent, from the cards it stores, and raises
    /// `agent_became_shared` once when it goes from `per_requester` to
    /// `shared` (a card that drops the field counts). The first card
    /// raises nothing; a flip back withdraws a notice not yet dismissed;
    /// a dismissed one stays dismissed until the next flip.
    #[test]
    fn a_card_turning_shared_raises_one_notice() {
        let per = json!({"isolation": "per_requester", "conversation_epoch": "0123456789ab"});
        let shared = json!({"isolation": "shared"});
        let dropped = json!({});
        let unknown = json!({"isolation": "pooled"});
        // (cards in order, one per message, then whether a notice is up)
        let rows: Vec<(Vec<&Value>, bool)> = vec![
            (vec![&shared], false),
            (vec![&dropped], false),
            (vec![&per], false),
            (vec![&per, &per], false),
            (vec![&shared, &shared], false),
            (vec![&per, &shared], true),
            (vec![&per, &dropped], true),
            (vec![&per, &unknown], true),
            (vec![&per, &shared, &shared], true),
            (vec![&per, &shared, &per], false),
            (vec![&shared, &per, &shared], true),
        ];
        for (i, (cards, noticed)) in rows.into_iter().enumerate() {
            let dir = tempfile::tempdir().unwrap();
            let mut b = B::new();
            let mut a = a_paired_with(dir.path(), &b);
            let grant = store_grant_from(&a, &b);
            let mut at = Vec::new();
            for (rev, extra) in (1..).zip(cards) {
                let card = card_from(&b, &grant, rev, extra);
                let env = b.envelope(&a, "card.update", json!({ "cards": [card] }));
                assert!(
                    matches!(a.receive(&env).unwrap(), Received::Accepted { .. }),
                    "row {i}"
                );
                at.push(became_shared(&a).first().map(|n| n.at.clone()));
            }
            let notices = became_shared(&a);
            assert_eq!(notices.len(), usize::from(noticed), "row {i}");
            if let Some(n) = notices.first() {
                assert_eq!(
                    n.params,
                    *json!({"device_id": b.id().as_str(), "agent_id": "research"})
                        .as_object()
                        .unwrap(),
                    "row {i}"
                );
                // Raised once: a later card that stays shared keeps it.
                let first = at.iter().flatten().next().unwrap();
                assert_eq!(&n.at, first, "row {i}");
            }
        }

        // Dismissed: gone, and a card that stays shared doesn't bring it
        // back; the next flip does.
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let grant = store_grant_from(&a, &b);
        let bid = b.id();
        let mut send = |a: &mut Requester, rev: u64, extra: &Value| {
            let card = card_from(&b, &grant, rev, extra);
            let env = b.envelope(a, "card.update", json!({ "cards": [card] }));
            a.receive(&env).unwrap();
        };
        send(&mut a, 1, &per);
        send(&mut a, 2, &shared);
        assert_eq!(became_shared(&a).len(), 1);
        a.dismiss_agent_notice(&bid, "research", "agent_became_shared")
            .unwrap();
        assert!(became_shared(&a).is_empty());
        send(&mut a, 3, &shared);
        assert!(became_shared(&a).is_empty(), "dismissed stays dismissed");
        send(&mut a, 4, &per);
        send(&mut a, 5, &dropped);
        assert_eq!(became_shared(&a).len(), 1, "the next flip");
        // An older card than A holds isn't stored, so it changes nothing.
        send(&mut a, 2, &per);
        assert_eq!(became_shared(&a).len(), 1);
        // Dismissing what isn't there is no error.
        a.dismiss_agent_notice(&bid, "other", "agent_became_shared")
            .unwrap();
    }

    /// Two cards of one agent in one `card.update`: the second compares
    /// with the first, not with what was stored before the message.
    #[test]
    fn isolation_rows_see_the_rows_planned_before_them() {
        use crate::model::Isolation::{PerRequester, Shared};
        let dir = tempfile::tempdir().unwrap();
        let b = B::new();
        let a = a_paired_with(dir.path(), &b);
        let mut pending = Vec::new();
        for iso in [PerRequester, Shared] {
            let rows = a
                .isolation_rows(&b.id(), "research", iso, None, &pending, now())
                .unwrap();
            pending.extend(rows);
        }
        let notice = format!("{AGENT_NOTICE}{}/research/agent_became_shared", b.id());
        assert!(pending.iter().any(|(k, _)| *k == notice), "{pending:?}");
        // And back again in the same message withdraws it.
        let rows = a
            .isolation_rows(&b.id(), "research", PerRequester, None, &pending, now())
            .unwrap();
        assert!(rows.contains(&(notice, "null".into())), "{rows:?}");
    }

    /// With nothing remembered (a store from before A remembered
    /// isolation), the card A held before is the earlier value, so the
    /// first flip still raises the notice; with no card either, it is the
    /// first card A sees and raises nothing. (held card, new card, notice)
    #[test]
    fn the_card_held_before_counts_when_nothing_is_remembered() {
        use crate::model::Isolation::{PerRequester, Shared};
        let rows = [
            (Some(PerRequester), Shared, true),
            (Some(Shared), Shared, false),
            (Some(Shared), PerRequester, false),
            (Some(PerRequester), PerRequester, false),
            (None, Shared, false),
            (None, PerRequester, false),
        ];
        let notice = |b: &B| format!("{AGENT_NOTICE}{}/research/agent_became_shared", b.id());
        for (i, (held, new, want)) in rows.into_iter().enumerate() {
            let dir = tempfile::tempdir().unwrap();
            let b = B::new();
            let a = a_paired_with(dir.path(), &b);
            let rows = a
                .isolation_rows(&b.id(), "research", new, held, &[], now())
                .unwrap();
            assert_eq!(
                rows.iter().any(|(k, v)| *k == notice(&b) && v != "null"),
                want,
                "row {i}"
            );
            assert!(
                rows.contains(&(
                    format!("{ISOLATION}{}/research", b.id()),
                    new.as_str().into()
                )),
                "row {i}: remembered from now on"
            );
        }

        // End to end: a card stored before A remembered isolation.
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let grant = store_grant_from(&a, &b);
        let old = card_from(&b, &grant, 1, &json!({"isolation": "per_requester"}));
        a.store
            .set_meta(
                &format!(
                    "{}research",
                    super::super::card_prefix(&b.id(), grant["grant_id"].as_str().unwrap())
                ),
                &old.to_string(),
            )
            .unwrap();
        let card = card_from(&b, &grant, 2, &json!({"isolation": "shared"}));
        let env = b.envelope(&a, "card.update", json!({ "cards": [card] }));
        a.receive(&env).unwrap();
        assert_eq!(became_shared(&a).len(), 1);
    }

    /// Mode 3 only: the card isn't one A can use (A implements Modes 1
    /// and 2), so nothing is remembered and no notice arises.
    #[test]
    fn an_agent_offering_only_mode_3_gets_no_notice() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let grant = store_grant_from(&a, &b);
        for (rev, iso) in [(1, "per_requester"), (2, "shared")] {
            let card = card_from(
                &b,
                &grant,
                rev,
                &json!({"isolation": iso, "modes": [{"mode": 3}]}),
            );
            let env = b.envelope(&a, "card.update", json!({ "cards": [card] }));
            a.receive(&env).unwrap();
        }
        assert!(became_shared(&a).is_empty());
        assert!(
            a.store
                .meta(&format!("{ISOLATION}{}/research", b.id()))
                .unwrap()
                .is_none()
        );
    }

    /// A flip back to `per_requester` withdraws the notice only if A sent
    /// the agent nothing (in Mode 1 or 2) while it was shared.
    #[test]
    fn a_notice_stays_if_a_sent_while_shared() {
        // (send a task while shared, notice after the flip back)
        for (i, (sent, stays)) in [(false, false), (true, true)].into_iter().enumerate() {
            let dir = tempfile::tempdir().unwrap();
            let mut b = B::new();
            let bid = b.id();
            let mut a = a_paired_with(dir.path(), &b);
            let grant = store_grant_from(&a, &b);
            let mut rev = 0;
            let mut card = |a: &mut Requester, extra: Value| {
                rev += 1;
                let card = card_from(&b, &grant, rev, &extra);
                let env = b.envelope(a, "card.update", json!({ "cards": [card] }));
                a.receive(&env).unwrap();
            };
            card(&mut a, json!({"isolation": "per_requester"}));
            card(&mut a, json!({"isolation": "shared"}));
            assert_eq!(became_shared(&a).len(), 1, "row {i}");
            if sent {
                let v = a
                    .send_task(
                        &bid,
                        &SendTask {
                            text: "hi".into(),
                            agent_id: Some("research".into()),
                            skill_id: Some("summarise".into()),
                            mode: Some(1),
                            ..SendTask::default()
                        },
                    )
                    .unwrap();
                let t = a.store.task(&v.local_id).unwrap().unwrap();
                assert_eq!(t.isolation, Some(crate::model::Isolation::Shared));
            }
            card(&mut a, json!({"isolation": "per_requester"}));
            assert_eq!(became_shared(&a).len(), usize::from(stays), "row {i}");
        }
    }

    /// What A remembers stays bounded: the last isolation of an agent the
    /// grant no longer shares goes, withdrawn notices go, undismissed ones
    /// stay (at most 64 per device, the oldest dropped first).
    #[test]
    fn agent_memory_is_pruned_to_the_grant_and_capped() {
        let dir = tempfile::tempdir().unwrap();
        let b = B::new();
        let a = a_paired_with(dir.path(), &b);
        store_grant_from(&a, &b);
        let id = b.id();
        let set = |k: String, v: &str| a.store.set_meta(&k, v).unwrap();
        set(format!("{ISOLATION}{id}/research"), "shared");
        set(format!("{ISOLATION}{id}/gone"), "shared");
        set(
            format!("{AGENT_NOTICE}{id}/gone/agent_became_shared"),
            r#"{"at":"2026-11-19T10:00:00Z"}"#,
        );
        set(
            format!("{AGENT_NOTICE}{id}/research/agent_became_shared"),
            "null",
        );
        for n in 0..70 {
            set(
                format!("{AGENT_NOTICE}{id}/old{n:02}/agent_became_shared"),
                &format!(r#"{{"at":"2026-11-18T10:{n:02}:00Z"}}"#),
            );
        }
        a.prune_agent_memory(&id).unwrap();
        let remembered = a.store.meta_prefixed(&format!("{ISOLATION}{id}/")).unwrap();
        assert_eq!(remembered.len(), 1, "{remembered:?}");
        let notices = super::super::agent_notices(&a.store).unwrap();
        assert_eq!(notices.len(), 64);
        let agents: Vec<_> = notices
            .iter()
            .map(|n| n.params["agent_id"].as_str().unwrap().to_owned())
            .collect();
        assert!(agents.contains(&"gone".to_owned()), "the newest stays");
        assert!(!agents.contains(&"old00".to_owned()), "the oldest go");
        assert!(
            a.store
                .meta(&format!("{AGENT_NOTICE}{id}/research/agent_became_shared"))
                .unwrap()
                .is_none(),
            "a withdrawn notice goes"
        );
    }

    /// End to end (#425 review R425-01): an agent that flips from
    /// `per_requester` to `shared` across a key rotation of B is noticed,
    /// whether the new key's card arrives before A's re-check or after it,
    /// and only once.
    #[test]
    fn a_flip_to_shared_across_a_rotation_is_noticed() {
        let per = json!({"isolation": "per_requester", "conversation_epoch": "0123456789ab"});
        let shared = json!({"isolation": "shared"});
        for before_recheck in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let mut b = B::new();
            let mut a = a_paired_with(dir.path(), &b);
            let grant = store_grant_from(&a, &b);
            let card = card_from(&b, &grant, 1, &per);
            let env = b.envelope(&a, "card.update", json!({ "cards": [card] }));
            a.receive(&env).unwrap();
            assert!(became_shared(&a).is_empty());
            let mut new = B::new();
            let send_shared = |a: &mut Requester, new: &mut B| {
                let grant = store_grant_from(a, new);
                let card = card_from(new, &grant, 1, &shared);
                let env = new.envelope(a, "card.update", json!({ "cards": [card] }));
                assert!(matches!(
                    a.receive(&env).unwrap(),
                    Received::Accepted { .. }
                ));
            };
            if before_recheck {
                rotate_to(&mut a, &mut b, &new);
                send_shared(&mut a, &mut new);
                assert_eq!(became_shared(&a).len(), 1, "before the re-check");
                a.confirm_peer(&new.id()).unwrap();
                crate::requester::reverify::tests::b_answers(&mut a, &mut new, true);
                let s = a.reverify_view(&new.id()).unwrap().session;
                a.reverify_decide(&new.id(), &s, true).unwrap();
            } else {
                rotate_and_confirm(&mut a, &mut b, &mut new);
                send_shared(&mut a, &mut new);
            }
            let n = became_shared(&a);
            assert_eq!(n.len(), 1, "before_recheck {before_recheck}");
            assert_eq!(
                n[0].params["device_id"].as_str(),
                Some(new.id().as_str()),
                "before_recheck {before_recheck}"
            );
        }
    }

    /// The "sent while shared" mark is set only by the call that says so,
    /// and undone only by it when the queue fails (#425 R425V-04): a mark
    /// already there is never cleared by a later failed send.
    #[test]
    fn the_sent_while_shared_mark_is_undone_only_by_its_setter() {
        let dir = tempfile::tempdir().unwrap();
        let b = B::new();
        let a = a_paired_with(dir.path(), &b);
        let key = format!("{AGENT_NOTICE}{}/research/agent_became_shared", b.id());
        let mark = |a: &Requester| {
            a.store
                .meta(&key)
                .unwrap()
                .and_then(|v| serde_json::from_str::<Value>(&v).ok())
                .and_then(|v| v.get("sent_while_shared").cloned())
        };
        // No notice: nothing to mark.
        assert!(!a.note_sent_while_shared(&b.id(), "research").unwrap());
        a.store
            .set_meta(&key, r#"{"at":"2026-11-19T10:00:00Z"}"#)
            .unwrap();
        assert!(a.note_sent_while_shared(&b.id(), "research").unwrap());
        assert_eq!(mark(&a), Some(json!(true)));
        // A second send finds it set: it didn't set it, so a failure of
        // that send leaves it.
        assert!(!a.note_sent_while_shared(&b.id(), "research").unwrap());
        // The setter's undo clears it, and the notice stays.
        assert!(a.set_sent_while_shared(&b.id(), "research", false).unwrap());
        assert_eq!(mark(&a), None);
        assert!(a.store.meta(&key).unwrap().is_some());
    }

    /// A notice raised by the new key's card before A's re-check, then
    /// dismissed, stays dismissed through the re-check (#425 R425V-02).
    #[test]
    fn a_notice_dismissed_before_the_recheck_stays_dismissed() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let grant = store_grant_from(&a, &b);
        let card = card_from(&b, &grant, 1, &json!({"isolation": "per_requester"}));
        let env = b.envelope(&a, "card.update", json!({ "cards": [card] }));
        a.receive(&env).unwrap();
        let mut new = B::new();
        rotate_to(&mut a, &mut b, &new);
        let grant = store_grant_from(&a, &new);
        let card = card_from(&new, &grant, 1, &json!({"isolation": "shared"}));
        let env = new.envelope(&a, "card.update", json!({ "cards": [card] }));
        a.receive(&env).unwrap();
        assert_eq!(became_shared(&a).len(), 1);
        a.dismiss_agent_notice(&new.id(), "research", "agent_became_shared")
            .unwrap();
        a.confirm_peer(&new.id()).unwrap();
        crate::requester::reverify::tests::b_answers(&mut a, &mut new, true);
        let s = a.reverify_view(&new.id()).unwrap().session;
        a.reverify_decide(&new.id(), &s, true).unwrap();
        assert!(pending_rotations(&a.store).unwrap().is_empty());
        assert_eq!(became_shared(&a).len(), 0, "stays dismissed");
    }

    /// The carry doesn't bring an `agent_became_shared` notice a flip back
    /// would withdraw to a new key whose card says `per_requester` again;
    /// one A sent to the agent while it was shared still goes along
    /// (#425 R425V-03).
    #[test]
    fn a_withdrawable_notice_is_not_carried_to_a_per_requester_key() {
        for (sent_while_shared, carried) in [(false, false), (true, true)] {
            let dir = tempfile::tempdir().unwrap();
            let b = B::new();
            let a = a_paired_with(dir.path(), &b);
            let new = B::new();
            let n = |peer: &DeviceId| format!("{AGENT_NOTICE}{peer}/research/agent_became_shared");
            let mut row = json!({"at": "2026-11-19T10:00:00Z"});
            if sent_while_shared {
                row["sent_while_shared"] = json!(true);
            }
            a.store.set_meta(&n(&b.id()), &row.to_string()).unwrap();
            a.store
                .set_meta(&format!("{ISOLATION}{}/research", b.id()), "shared")
                .unwrap();
            a.store
                .set_meta(
                    &format!("{ISOLATION}{}/research", new.id()),
                    "per_requester",
                )
                .unwrap();
            a.carry_agent_memory(&b.id(), &new.id()).unwrap();
            assert_eq!(
                a.store.meta(&n(&new.id())).unwrap().is_some(),
                carried,
                "sent while shared: {sent_while_shared}"
            );
        }
        // With the new key still `shared` (or no row), it is carried.
        let dir = tempfile::tempdir().unwrap();
        let b = B::new();
        let a = a_paired_with(dir.path(), &b);
        let new = B::new();
        let key = |peer: &DeviceId| format!("{AGENT_NOTICE}{peer}/research/agent_became_shared");
        a.store
            .set_meta(&key(&b.id()), r#"{"at":"2026-11-19T10:00:00Z"}"#)
            .unwrap();
        a.carry_agent_memory(&b.id(), &new.id()).unwrap();
        assert!(a.store.meta(&key(&new.id())).unwrap().is_some());
    }

    /// Unpairing forgets what A remembers about B's agents; a confirmed
    /// rotation carries it to B's new key (the same B), where rows the
    /// new key already has win.
    #[test]
    fn agent_memory_goes_with_the_pair_and_follows_a_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let b = B::new();
        let a = a_paired_with(dir.path(), &b);
        let seen = |a: &Requester, peer: &DeviceId| {
            a.store
                .meta(&format!("{ISOLATION}{peer}/research"))
                .unwrap()
        };
        let notice = |peer: &DeviceId| format!("{AGENT_NOTICE}{peer}/research/agent_became_shared");
        a.store
            .set_meta(&format!("{ISOLATION}{}/research", b.id()), "shared")
            .unwrap();
        a.store
            .set_meta(&notice(&b.id()), r#"{"at":"2026-11-19T10:00:00Z"}"#)
            .unwrap();
        a.store
            .set_meta(&format!("{ISOLATION}{}/ops", b.id()), "per_requester")
            .unwrap();
        let new = B::new();
        a.store
            .set_meta(&format!("{ISOLATION}{}/ops", new.id()), "shared")
            .unwrap();
        a.carry_agent_memory(&b.id(), &new.id()).unwrap();
        assert_eq!(seen(&a, &new.id()).as_deref(), Some("shared"));
        assert!(a.store.meta(&notice(&new.id())).unwrap().is_some());
        assert_eq!(
            a.store
                .meta(&format!("{ISOLATION}{}/ops", new.id()))
                .unwrap()
                .as_deref(),
            Some("shared"),
            "the new key's own row wins"
        );
        // The carry raises nothing itself: a flip across the rotation was
        // noticed when the new key's card arrived (end to end:
        // `a_flip_to_shared_across_a_rotation_is_noticed`).
        assert!(
            a.store
                .meta(&format!(
                    "{AGENT_NOTICE}{}/ops/agent_became_shared",
                    new.id()
                ))
                .unwrap()
                .is_none()
        );
        a.forget_documents(&b.id()).unwrap();
        assert!(seen(&a, &b.id()).is_none());
        assert!(a.store.meta(&notice(&b.id())).unwrap().is_none());
        assert_eq!(super::super::agent_notices(&a.store).unwrap().len(), 1);

        // Unpairing the new key forgets its rows too.
        let dir = tempfile::tempdir().unwrap();
        let mut a = a_paired_with(dir.path(), &b);
        a.store
            .set_meta(&format!("{ISOLATION}{}/research", b.id()), "per_requester")
            .unwrap();
        a.store
            .set_meta(&notice(&b.id()), r#"{"at":"2026-11-19T10:00:00Z"}"#)
            .unwrap();
        assert_eq!(a.unpair(&b.id()).unwrap(), UnpairOutcome::Unpaired);
        assert!(seen(&a, &b.id()).is_none());
        assert!(super::super::agent_notices(&a.store).unwrap().is_empty());
    }

    /// instances.md § 6.1: a task records the card's `conversation_epoch`
    /// when sent, and a follow-up of its conversation is marked as
    /// starting fresh once the card names another copy; unknown (no epoch
    /// on either side) never is.
    #[test]
    fn a_follow_up_says_it_starts_fresh_when_the_copy_changed() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        let grant = store_grant_from(&a, &b);
        let bid = b.id();
        let mut rev = 0;
        let mut card = |a: &mut Requester, extra: Value| {
            rev += 1;
            let card = card_from(&b, &grant, rev, &extra);
            let env = b.envelope(a, "card.update", json!({ "cards": [card] }));
            a.receive(&env).unwrap();
        };
        let fresh = |a: &Requester, id: &str| {
            let t = a.store.task(id).unwrap().unwrap();
            let world = super::super::ActionWorld::load(&a.dir, &a.store, None).unwrap();
            let facts = world.facts(&t);
            assert_eq!(
                t.actions_with(&facts).follow_up_starts_fresh,
                facts.follow_up_starts_fresh
            );
            facts.follow_up_starts_fresh
        };
        let send = |a: &mut Requester| -> String {
            let v = a
                .send_task(
                    &bid,
                    &SendTask {
                        text: "hi".into(),
                        agent_id: Some("research".into()),
                        skill_id: Some("summarise".into()),
                        mode: Some(1),
                        ..SendTask::default()
                    },
                )
                .unwrap();
            let mut t = a.store.task(&v.local_id).unwrap().unwrap();
            t.state = Some(TaskState::Completed);
            t.task_id = Some(format!("b-{}", t.local_id));
            t.touch();
            a.store.put_task(&t).unwrap();
            t.local_id
        };

        card(
            &mut a,
            json!({"isolation": "per_requester", "conversation_epoch": "aaaaaaaaaaaa"}),
        );
        let first = send(&mut a);
        let t = a.store.task(&first).unwrap().unwrap();
        assert_eq!(t.conversation_epoch.as_deref(), Some("aaaaaaaaaaaa"));
        assert!(!fresh(&a, &first), "the same copy");

        // B's copy for A is new: a follow-up starts fresh.
        card(
            &mut a,
            json!({"isolation": "per_requester", "conversation_epoch": "bbbbbbbbbbbb"}),
        );
        assert!(fresh(&a, &first));

        // A flip to shared starts it fresh too (the shared card has no
        // epoch).
        card(&mut a, json!({"isolation": "shared"}));
        assert!(fresh(&a, &first));

        // A task sent before A recorded them: unknown.
        card(
            &mut a,
            json!({"isolation": "per_requester", "conversation_epoch": "cccccccccccc"}),
        );
        let mut old = a.store.task(&first).unwrap().unwrap();
        old.conversation_epoch = None;
        old.isolation = None;
        old.touch();
        a.store.put_task(&old).unwrap();
        assert!(!fresh(&a, &first));

        // A task sent under a shared card (one that says nothing)
        // records shared and no epoch; a flip to per_requester starts
        // its conversation fresh.
        card(&mut a, json!({}));
        let second = send(&mut a);
        let t = a.store.task(&second).unwrap().unwrap();
        assert_eq!(
            (t.isolation, t.conversation_epoch),
            (Some(crate::model::Isolation::Shared), None)
        );
        assert!(!fresh(&a, &second));
        card(
            &mut a,
            json!({"isolation": "per_requester", "conversation_epoch": "dddddddddddd"}),
        );
        assert!(fresh(&a, &second));
    }

    /// The conversation's newest task B ran in its copy decides: once a
    /// follow-up went to the new copy, a follow-up from an older task of
    /// the conversation doesn't start fresh again; a task B never ran
    /// (refused, undelivered, never taken) or one in Mode 3 doesn't
    /// count, and a Mode 3 task gets no hint. Rows: the tasks oldest first
    /// (isolation, epoch, how it ended, mode), the card now, the answer.
    #[test]
    #[allow(clippy::too_many_lines)] // one table
    fn the_newest_task_b_ran_holds_the_terms() {
        use crate::cards::InstanceTerms;
        use crate::model::Isolation::{PerRequester as P, Shared as S};
        use crate::model::{DeliveryState, Isolation};
        #[derive(Clone, Copy)]
        enum End {
            Done,
            Outdated,
            FailedOutdated,
            Undelivered,
            Fault,
            Mode3,
        }
        type Task = (Option<Isolation>, Option<&'static str>, End);
        type Row = (Vec<Task>, Option<(Isolation, Option<&'static str>)>, bool);
        const A: Option<&str> = Some("aaaaaaaaaaaa");
        const B_: Option<&str> = Some("bbbbbbbbbbbb");
        let rows: Vec<Row> = vec![
            (vec![(Some(P), A, End::Done)], Some((P, A)), false),
            (vec![(Some(P), A, End::Done)], Some((P, B_)), true),
            (vec![(Some(P), A, End::Done)], Some((P, None)), false),
            (vec![(Some(P), A, End::Done)], None, false),
            // A flip either way.
            (vec![(Some(P), A, End::Done)], Some((S, None)), true),
            (vec![(Some(S), None, End::Done)], Some((P, A)), true),
            (vec![(Some(S), None, End::Done)], Some((S, None)), false),
            // Sent before A recorded them.
            (vec![(None, None, End::Done)], Some((P, B_)), false),
            (vec![(None, None, End::Done)], Some((S, None)), false),
            // The newest decides.
            (
                vec![(Some(P), A, End::Done), (Some(P), B_, End::Done)],
                Some((P, B_)),
                false,
            ),
            (
                vec![(Some(P), B_, End::Done), (Some(P), A, End::Done)],
                Some((P, B_)),
                true,
            ),
            (
                vec![(Some(P), A, End::Done), (None, None, End::Done)],
                Some((P, B_)),
                false,
            ),
            // Tasks B never ran in the copy don't count.
            (
                vec![(Some(P), A, End::Done), (Some(P), B_, End::Outdated)],
                Some((P, B_)),
                true,
            ),
            (
                vec![(Some(P), A, End::Done), (Some(P), B_, End::FailedOutdated)],
                Some((P, B_)),
                true,
            ),
            (
                vec![(Some(P), A, End::Done), (Some(P), B_, End::Undelivered)],
                Some((P, B_)),
                true,
            ),
            (
                vec![(Some(P), A, End::Done), (Some(P), B_, End::Fault)],
                Some((P, B_)),
                true,
            ),
            (
                vec![(Some(P), A, End::Done), (Some(P), B_, End::Mode3)],
                Some((P, B_)),
                true,
            ),
            (vec![(Some(P), A, End::Outdated)], Some((P, B_)), false),
        ];
        let peer = B::new().id();
        for (i, (spec, current, want)) in rows.iter().enumerate() {
            let tasks: Vec<crate::model::TaskView> = spec
                .iter()
                .enumerate()
                .map(|(n, (iso, epoch, end))| {
                    let mut t = crate::requester::tests::view();
                    t.local_id = format!("t{n}");
                    t.agent_key = format!("{peer}/research");
                    t.created_at = format!("2026-11-19T10:00:0{n}Z");
                    t.isolation = *iso;
                    t.conversation_epoch = epoch.map(str::to_owned);
                    t.mode = 1;
                    t.delivery = DeliveryState::Acked;
                    t.state = Some(TaskState::Completed);
                    match end {
                        End::Done => {}
                        End::Outdated => {
                            t.state = Some(TaskState::Rejected);
                            t.reason = Some(reason::GRANT_OUTDATED.into());
                        }
                        End::FailedOutdated => {
                            t.state = Some(TaskState::Failed);
                            t.reason = Some(reason::GRANT_OUTDATED.into());
                            t.resubmittable = Some(false);
                        }
                        End::Undelivered => {
                            t.state = None;
                            t.delivery = DeliveryState::Expired;
                            t.reason = Some(reason::UNDELIVERED.into());
                        }
                        End::Fault => {
                            t.state = None;
                            t.reason = Some(reason::CONNECTOR_FAULT.into());
                        }
                        End::Mode3 => t.mode = 3,
                    }
                    t
                })
                .collect();
            let now = current.map(|(isolation, epoch)| InstanceTerms {
                isolation,
                retention: None,
                conversation_epoch: epoch.map(str::to_owned),
            });
            // Asked from the oldest task: the newest decides.
            assert_eq!(
                super::super::actions::starts_fresh(&tasks, &tasks[0], &peer, now.as_ref()),
                *want,
                "row {i}"
            );
        }
        // A Mode 3 task gets no hint.
        let mut t = crate::requester::tests::view();
        t.agent_key = format!("{peer}/research");
        t.isolation = Some(P);
        t.conversation_epoch = A.map(str::to_owned);
        t.state = Some(TaskState::Completed);
        t.mode = 3;
        let now = InstanceTerms {
            isolation: S,
            retention: None,
            conversation_epoch: None,
        };
        assert!(!super::super::actions::starts_fresh(
            std::slice::from_ref(&t),
            &t,
            &peer,
            Some(&now)
        ));
    }

    /// grant.md § Revocation step 4: B ends the revoked grant's tasks
    /// (`CANCELED grant_revoked`) before it sends the revoke. Either order,
    /// a Mode 1 task of that grant gets `kept_until` = the revoke's
    /// `issued_at` + the card's `after_revoke_days`, when that is above 0;
    /// with 0 it gets none. Rows: (event before the revoke, days, want).
    #[test]
    fn a_revoke_gives_its_ended_tasks_kept_until_in_either_order() {
        use batonly_core::a2a::{
            A2aEvent, StreamResponse, TaskState as Wire, TaskStatus, TaskStatusUpdateEvent,
        };
        let rows = [
            (true, 7, Some("2026-11-26T10:00:00Z")),
            (false, 7, Some("2026-11-26T10:00:00Z")),
            (true, 0, None),
            (false, 0, None),
        ];
        for (i, (event_first, days, want)) in rows.into_iter().enumerate() {
            let dir = tempfile::tempdir().unwrap();
            let mut b = B::new();
            let bid = b.id();
            let mut a = a_paired_with(dir.path(), &b);
            let grant = store_grant_from(&a, &b);
            let card = card_from(
                &b,
                &grant,
                1,
                &json!({"isolation": "per_requester",
                        "retention": {"after_revoke_days": days, "after_expiry_days": 30}}),
            );
            let env = b.envelope(&a, "card.update", json!({ "cards": [card] }));
            a.receive(&env).unwrap();
            let v = a
                .send_task(
                    &bid,
                    &SendTask {
                        text: "hi".into(),
                        agent_id: Some("research".into()),
                        skill_id: Some("summarise".into()),
                        mode: Some(1),
                        ..SendTask::default()
                    },
                )
                .unwrap();
            let mut t = a.store.task(&v.local_id).unwrap().unwrap();
            assert_eq!(t.grant_id.as_deref(), grant["grant_id"].as_str(), "row {i}");
            t.task_id = Some("b-task".into());
            t.state = Some(TaskState::Working);
            t.touch();
            a.store.put_task(&t).unwrap();

            let mut metadata = Map::new();
            metadata.insert(
                batonly_core::a2a::TASK_EXTENSION.into(),
                json!({"reason": "grant_revoked"}),
            );
            let event = serde_json::to_value(A2aEvent {
                a2a_version: "1.0".into(),
                event: StreamResponse::StatusUpdate(TaskStatusUpdateEvent {
                    task_id: "b-task".into(),
                    context_id: t.context_id.clone(),
                    status: TaskStatus {
                        state: Wire::Canceled,
                        message: None,
                        timestamp: None,
                    },
                    metadata: Some(metadata),
                }),
            })
            .unwrap();
            let mut revoked = grant.clone();
            revoked["status"] = json!("revoked");
            revoked["revision"] = json!(4);
            revoked["issued_at"] = json!("2026-11-19T10:00:00Z");
            // (The example's signature goes: `sign` replaces it.)
            let revoked = batonly_core::grant::Grant::from_value(&revoked)
                .unwrap()
                .sign(b.key.signing_key())
                .unwrap()
                .to_value();
            let ev = b.envelope(&a, "a2a.event", event);
            let rv = b.envelope(&a, "grant.revoke", json!({ "grant": revoked }));
            let order = if event_first { [ev, rv] } else { [rv, ev] };
            let mut published = Vec::new();
            for env in order {
                let Received::Accepted { task, .. } = a.receive(&env).unwrap() else {
                    panic!("row {i}: not accepted");
                };
                published.extend(task.map(|t| *t));
                published.extend(a.take_backfilled());
            }
            let t = a.store.task(&v.local_id).unwrap().unwrap();
            assert_eq!(t.reason.as_deref(), Some("grant_revoked"), "row {i}");
            assert_eq!(
                t.reason_params.get("kept_until").and_then(Value::as_str),
                want,
                "row {i}"
            );
            // What the UI was given is the task as stored.
            let last = published
                .iter()
                .rev()
                .find(|p| p.local_id == t.local_id)
                .unwrap();
            assert_eq!(last.reason_params, t.reason_params, "row {i}");
        }
    }

    /// AD-03 client part: the names in a grant notice and in a re-verification
    /// are cleaned where they are read from the pairing record.
    #[test]
    fn the_names_in_a_notice_and_a_reverification_are_cleaned() {
        for (name, want) in [
            ("Sa\u{200b}m\u{2028}x\u{E0041}", Some("Sam x")),
            ("\u{200b}\u{feff}", None),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut b = B::new();
            pin_named(dir.path(), &b, name);
            let mut a = Requester::open(dir.path()).unwrap();
            issue(&mut a, &mut b, 1, &json!([1]), "2.00");
            issue(&mut a, &mut b, 2, &json!([1]), "3.00");
            let n = a.grant_notices().unwrap();
            assert_eq!(n[0].peer_name.as_deref(), want, "notice {name:?}");
            let v = a.reverify_start(&b.id()).unwrap();
            assert_eq!(v.name.as_deref(), want, "reverify {name:?}");
        }
    }
}
