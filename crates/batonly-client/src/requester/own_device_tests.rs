//! The own-device mark on A's side (mode3.md § 14.2, pairing.md § Own
//! devices): who sets it, when it is held, what clears it, and what Mode 3
//! may do without it.

#![allow(clippy::assert_is_empty)]

use batonly_core::pairing::reverify::RecordChange;
use serde_json::{Value, json};

use super::super::peers::tests::{
    B, a_paired_with, grant_message, issue, pin, rotate_and_confirm, rotate_to,
};
use super::super::peers::{peer_views, pending_rotations};
use super::super::{ActionWorld, GRANT, Out, Received, SendTask};
use super::*;
use crate::model::{Caps, DisplayStatus, PeerView, WhyNot};

/// The code and `missing` param of a coded refusal.
fn coded<T: std::fmt::Debug>(r: Result<T>) -> (&'static str, Option<String>) {
    match r {
        Err(RequesterError::Coded { code, params, .. }) => (
            code,
            params
                .get("missing")
                .and_then(Value::as_str)
                .map(str::to_owned),
        ),
        other => panic!("not a coded refusal: {other:?}"),
    }
}

fn view_of(dir: &std::path::Path, a: &Requester, id: &DeviceId) -> PeerView {
    peer_views(dir, &a.store)
        .unwrap()
        .into_iter()
        .find(|v| v.device_id == id.as_str())
        .unwrap()
}

/// The pair's record as its file holds it.
fn filed(a: &Requester, id: &DeviceId) -> PeerRecord {
    a.dir.load_peer(id).unwrap().unwrap().record
}

/// Change the pair's file as another writer would, and reload.
fn refile(a: &mut Requester, id: &DeviceId, edit: impl FnOnce(&mut PeerRecord)) {
    let mut stored = a.dir.load_peer(id).unwrap().unwrap();
    edit(&mut stored.record);
    a.dir.save_peer(&stored).unwrap();
    a.reload_peers().unwrap();
}

/// Mark the pair as another process of this device does (the CLI while
/// this one runs): this user's confirmation in the store, then the mark in
/// the file, not read by this process yet.
fn mark_elsewhere(a: &Requester, id: &DeviceId) {
    let mut stored = a.dir.load_peer(id).unwrap().unwrap();
    let c = Confirmation::of(&stored.record);
    a.store
        .set_meta(
            &format!("{CONFIRMED}{id}"),
            &serde_json::to_string(&c).unwrap(),
        )
        .unwrap();
    stored.record.own_device = true;
    a.dir.save_peer(&stored).unwrap();
}

/// B's Agent Card for `research` under the grant `issue` makes, revision
/// `revision`, with `mode3` as its Mode 3 entry's `own_device` member
/// (`None`: no such member), signed by B and delivered to A.
fn send_card(a: &mut Requester, b: &mut B, revision: u64, own_device: Option<Value>) {
    let modes = json!([{"mode": 1}, mode3_entry(own_device)]);
    let got = send_card_with(a, b, revision, &modes);
    assert!(matches!(got, Received::Accepted { .. }), "{got:?}");
}

/// A card's Mode 3 entry, with `own_device` as its member (`None`: no
/// such member).
fn mode3_entry(own_device: Option<Value>) -> Value {
    let mut mode3 = json!({"mode": 3, "sandbox": {
        "image": "ghcr.io/x/tools@sha256:1829893486be257df5049ab3b7fc95afbd0fc09d89803cbc580bda1ba5386b29",
        "size_mib": 1200,
        "platforms": ["linux/arm64", "linux/amd64"],
        "resources": {"vcpus": 2, "memory_mib": 2048, "disk_mib": 8192},
        "egress": ["api.github.com:443"]
    }});
    if let Some(v) = own_device {
        mode3["own_device"] = v;
    }
    mode3
}

/// [`send_card`] with the card's `modes` as given: what A's `receive`
/// answered.
fn send_card_with(a: &mut Requester, b: &mut B, revision: u64, modes: &Value) -> Received {
    let mut card = json!({
        "name": "Research assistant",
        "description": "Reads and summarises.",
        "version": "1",
        "supportedInterfaces": [{
            "url": format!("batonly:{}/agents/research", b.id()),
            "protocolBinding": "JSONRPC",
            "protocolVersion": "1.0",
        }],
        "capabilities": {"extensions": [{
            "uri": "https://batonly.ai/ext/compute/v1",
            "params": {
                "v": 1,
                "agent_id": "research",
                "provider": b.id().as_str(),
                "grant_id": "019a7a3e-4000-7000-8000-000000000001",
                "grant_revision": 1,
                "card_revision": revision,
                "issued_at": "2026-11-12T14:05:00Z",
                "modes": modes,
                "default_mode": 1,
                "caps": {"spend_usd": "2.00"},
            },
        }]},
        "skills": [{"id": "summarise", "name": "Summarise", "description": "Summaries"}],
    });
    let sig = batonly_core::jws::sign(
        &card,
        b.key.signing_key(),
        batonly_core::jws::DocumentType::AgentCard,
    )
    .unwrap();
    card["signatures"] = json!([sig]);
    let env = b.envelope(a, "card.update", json!({ "cards": [card] }));
    a.receive(&env).unwrap()
}

/// A paired with B, with a grant that allows Modes 1 and 3 for `research`
/// and a card whose Mode 3 entry says `own_device` (or doesn't).
pub(in crate::requester) fn a_with_mode3(
    dir: &std::path::Path,
    b: &mut B,
    card_says: bool,
) -> Requester {
    let mut a = a_paired_with(dir, b);
    issue(&mut a, b, 1, &json!([1, 3]), "2.00");
    send_card(&mut a, b, 1, card_says.then_some(Value::Bool(true)));
    a
}

fn mode3_task() -> SendTask {
    SendTask {
        text: "hi".into(),
        agent_id: Some("research".into()),
        mode: Some(3),
        caps: Caps {
            spend_usd: Some("1.00".parse().unwrap()),
            ..Caps::default()
        },
        ..SendTask::default()
    }
}

/// A task as stored, by local ID.
pub(in crate::requester) fn task(a: &Requester, id: &str) -> TaskView {
    a.store.task(id).unwrap().unwrap()
}

/// A Mode 3 task to `b` that is still in A's outbox: a real Mode 3
/// `SendMessage` (its sidecar says `mode: 3`), queued with its task and
/// bookkeeping the way a send queues one. (The send path itself does not
/// send Mode 3 on this branch; the orchestration will.)
fn queued_mode3(a: &mut Requester, b: &B) -> String {
    use batonly_core::a2a::{Message, Part, Role, TaskSidecar};
    let grant = a.grant(&b.id()).unwrap().unwrap();
    let local_id = super::super::new_uuid().unwrap();
    let caps = Caps {
        spend_usd: Some("1.00".parse().unwrap()),
        ..Caps::default()
    };
    let mut t = crate::requester::tests::view();
    t.local_id.clone_from(&local_id);
    t.context_id = super::super::new_uuid().unwrap();
    t.agent_key = format!("{}/research", b.id());
    t.agent_name = "research".into();
    t.mode = 3;
    t.caps = caps.clone();
    t.delivery = DeliveryState::Sending;
    t.touch();
    let message = Message {
        message_id: local_id.clone(),
        context_id: Some(t.context_id.clone()),
        task_id: None,
        role: Role::User,
        parts: vec![Part::text("queued")],
        metadata: None,
        extensions: Vec::new(),
        reference_task_ids: Vec::new(),
    };
    let sidecar = TaskSidecar {
        grant_id: Some(grant.grant_id.clone()),
        grant_revision: Some(grant.revision),
        agent_id: Some("research".into()),
        skill_id: None,
        mode: Some(batonly_core::types::Mode::AHostsExecution),
        caps: Some(caps),
        credential: None,
        mode3: None,
        resubmit_of: None,
        card: None,
    };
    a.a2a(
        &b.id(),
        "SendMessage",
        json!({ "message": message }),
        Some(sidecar),
        &local_id,
        Some(&t),
    )
    .unwrap();
    // As queued: a Mode 3 request, still in the outbox.
    let stored = task(a, &local_id);
    assert_eq!((stored.mode, stored.delivery), (3, DeliveryState::Sending));
    let queued = b.queued(a, "a2a.request");
    assert!(
        queued
            .iter()
            .any(|(_, o)| o.payload.body["task"]["mode"] == 3
                && o.payload.body["rpc"]["params"]["message"]["messageId"] == local_id.as_str()),
        "a queued Mode 3 request"
    );
    local_id
}

/// An open Mode 3 task B is working on.
pub(in crate::requester) fn open_mode3(a: &Requester, b: &B, local_id: &str) {
    let mut t = crate::requester::tests::view();
    t.local_id = local_id.into();
    t.agent_key = format!("{}/research", b.id());
    t.agent_name = "research".into();
    t.task_id = Some(format!("b-{local_id}"));
    t.mode = 3;
    t.delivery = DeliveryState::Acked;
    t.state = Some(TaskState::Working);
    t.touch();
    a.store.put_task(&t).unwrap();
}

/// The methods of the `a2a.request`s A has queued for B about `local_id`.
fn queued_methods(a: &Requester, b: &B, local_id: &str) -> Vec<String> {
    let about: HashSet<String> = a
        .store
        .outbox_pending()
        .unwrap()
        .into_iter()
        .filter(|e| e.local_id.as_deref() == Some(local_id))
        .map(|e| e.envelope_id)
        .collect();
    b.queued(a, "a2a.request")
        .into_iter()
        .filter(|(id, _)| about.contains(id))
        .filter_map(|(_, o)| o.payload.body["rpc"]["method"].as_str().map(str::to_owned))
        .collect()
}

/// A record written before the field existed reads as unmarked; only this
/// device's user marks a pair, the mark is in its file, and withdrawing it
/// is always allowed.
#[test]
fn the_user_marks_and_unmarks_a_verified_pair() {
    let dir = tempfile::tempdir().unwrap();
    let b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    // As pairing leaves it: unmarked, and the file has no such member.
    let file = dir.path().join("peers").join(format!("{}.json", b.id()));
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains("own_device"), "{text}");
    assert_eq!(a.own_device_standing(&b.id()), OwnDeviceStanding::NotMarked);
    let v = view_of(dir.path(), &a, &b.id());
    assert!(!v.own_device && !v.own_device_held);
    assert_eq!(v.own_device_blocked, None);
    assert_eq!(
        coded(a.mode3_pair_allowed(&b.id())),
        ("mode3_needs_own_device", Some("this_device".into()))
    );

    a.mark_own_device(&b.id()).unwrap();
    assert!(filed(&a, &b.id()).own_device);
    assert!(a.holds_own_device(&b.id()));
    a.mode3_pair_allowed(&b.id()).unwrap();
    let v = view_of(dir.path(), &a, &b.id());
    assert!(v.own_device && v.own_device_held);
    assert_eq!(v.own_device_cleared_by, None);
    // Marking again changes nothing; the mark survives a restart.
    a.mark_own_device(&b.id()).unwrap();
    drop(a);
    let mut a = Requester::open(dir.path()).unwrap();
    assert!(a.holds_own_device(&b.id()));

    // Withdrawn: gone from the file, at once.
    assert!(a.unmark_own_device(&b.id()).unwrap());
    assert!(!filed(&a, &b.id()).own_device);
    assert!(!a.holds_own_device(&b.id()));
    assert!(!view_of(dir.path(), &a, &b.id()).own_device);
    // Again, and for a device that is not paired: nothing to do, no error.
    assert!(!a.unmark_own_device(&b.id()).unwrap());
    assert!(!a.unmark_own_device(&B::new().id()).unwrap());
}

/// Marking is refused, with a code and nothing changed, unless the pair
/// counts as verified with the current safety code; withdrawing still
/// works in each of those states.
#[test]
fn marking_is_refused_unless_the_pair_is_verified_with_the_current_code() {
    type Spoil = fn(&mut PeerRecord);
    // A key nothing can be sealed to, in a statement that verifies (as
    // an earlier build could pin).
    let cases: [(&str, B, Spoil); 3] = [
        ("peer_unverified", B::new(), |r| {
            r.safety_code_verified = false;
        }),
        ("peer_old_code", B::new(), |r| r.safety_code_version = 1),
        ("peer_key_unusable", B::with_enc_pk(&[0; 32]), |_| {}),
    ];
    for (code, b, spoil) in cases {
        let dir = tempfile::tempdir().unwrap();
        let mut a = a_paired_with(dir.path(), &b);
        refile(&mut a, &b.id(), spoil);
        assert_eq!(coded(a.mark_own_device(&b.id())).0, code);
        assert!(!filed(&a, &b.id()).own_device, "{code}");
        assert!(!a.holds_own_device(&b.id()), "{code}");
        let v = view_of(dir.path(), &a, &b.id());
        assert_eq!(v.own_device_blocked.as_deref(), Some(code));
        assert!(!v.own_device && !v.own_device_held);
        // A mark that was there before is without effect, and can still
        // be withdrawn.
        mark_elsewhere(&a, &b.id());
        a.reload_peers().unwrap();
        assert!(!a.holds_own_device(&b.id()), "{code}");
        assert!(a.mode3_pair_allowed(&b.id()).is_err(), "{code}");
        let v = view_of(dir.path(), &a, &b.id());
        assert!(v.own_device && !v.own_device_held, "{code}");
        assert!(a.unmark_own_device(&b.id()).unwrap(), "{code}");
        assert!(!filed(&a, &b.id()).own_device, "{code}");
    }

    // A device that is not paired.
    let dir = tempfile::tempdir().unwrap();
    let b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    let stranger = B::new().id();
    assert_eq!(coded(a.mark_own_device(&stranger)).0, "peer_unpaired");
    // A re-check that is owed but not written to the record: unverified.
    a.store
        .set_meta(&format!("requester/reverify_unrecorded/{}", b.id()), "1")
        .unwrap();
    assert_eq!(coded(a.mark_own_device(&b.id())).0, "peer_unverified");
    assert!(!filed(&a, &b.id()).own_device);
}

/// It fails closed: a pair whose record can't be read is not held, can't
/// be marked, and gets no Mode 3, whatever was read before.
#[test]
fn an_unreadable_record_is_not_held_and_cannot_be_marked() {
    let dir = tempfile::tempdir().unwrap();
    let b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    a.mark_own_device(&b.id()).unwrap();
    assert!(a.holds_own_device(&b.id()));
    let file = dir.path().join("peers").join(format!("{}.json", b.id()));
    let good = std::fs::read_to_string(&file).unwrap();

    std::fs::write(&file, "{ not a record").unwrap();
    // The record this process read earlier still says marked: not enough.
    assert!(a.peers[&b.id()].own_device);
    assert_eq!(
        a.own_device_standing(&b.id()),
        OwnDeviceStanding::Unreadable
    );
    assert!(!a.holds_own_device(&b.id()));
    assert!(a.mode3_pair_allowed(&b.id()).is_err());
    assert_eq!(coded(a.mark_own_device(&b.id())).0, "pair_unreadable");
    // Nothing was written over it.
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ not a record");

    // A file that pins another device under this one's name.
    let other = B::new();
    pin(dir.path(), &other);
    let theirs = dir
        .path()
        .join("peers")
        .join(format!("{}.json", other.id()));
    std::fs::copy(&theirs, &file).unwrap();
    assert_eq!(
        a.own_device_standing(&b.id()),
        OwnDeviceStanding::Unreadable
    );

    // Readable again: held again, as the file says.
    std::fs::write(&file, good).unwrap();
    assert!(a.holds_own_device(&b.id()));
}

/// A failed or incomplete re-verification leaves the mark in the record,
/// without effect until a re-verification matches.
#[test]
fn an_unverified_pair_keeps_its_mark_without_effect() {
    let dir = tempfile::tempdir().unwrap();
    let b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    a.mark_own_device(&b.id()).unwrap();

    // Flagged, as an incomplete check leaves it.
    a.dir
        .apply_reverify(&b.id(), &RecordChange::Unverified)
        .unwrap();
    a.reload_peers().unwrap();
    assert!(
        filed(&a, &b.id()).own_device,
        "the mark stays in the record"
    );
    assert_eq!(
        a.own_device_standing(&b.id()),
        OwnDeviceStanding::Unverified
    );
    assert!(a.mode3_pair_allowed(&b.id()).is_err());
    let v = view_of(dir.path(), &a, &b.id());
    assert!(v.own_device && !v.own_device_held);
    assert_eq!(v.own_device_cleared_by, None);

    // A re-verification that matches puts it back in effect.
    let mut b = b;
    a.reverify_start(&b.id()).unwrap();
    crate::requester::reverify::tests::b_answers(&mut a, &mut b, true);
    let s = a.reverify_view(&b.id()).unwrap().session;
    a.reverify_decide(&b.id(), &s, true).unwrap();
    assert!(a.holds_own_device(&b.id()));
}

/// This device's user answering *Doesn't match* clears the mark, and a
/// later match does not bring it back: the user marks the pair again.
#[test]
fn doesnt_match_clears_the_mark_for_good() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    a.mark_own_device(&b.id()).unwrap();

    a.reverify_start(&b.id()).unwrap();
    crate::requester::reverify::tests::b_answers(&mut a, &mut b, true);
    let s = a.reverify_view(&b.id()).unwrap().session;
    a.reverify_decide(&b.id(), &s, false).unwrap();
    let rec = filed(&a, &b.id());
    assert!(!rec.safety_code_verified && !rec.own_device);
    assert!(!a.peers[&b.id()].own_device);
    let v = view_of(dir.path(), &a, &b.id());
    assert!(!v.own_device && !v.own_device_held);
    assert_eq!(v.own_device_cleared_by.as_deref(), Some("no_match"));
    assert_eq!(coded(a.mark_own_device(&b.id())).0, "peer_unverified");

    // Verified again: still unmarked, until the user marks it.
    a.reverify_start(&b.id()).unwrap();
    crate::requester::reverify::tests::b_answers(&mut a, &mut b, true);
    let s = a.reverify_view(&b.id()).unwrap().session;
    a.reverify_decide(&b.id(), &s, true).unwrap();
    assert!(filed(&a, &b.id()).safety_code_verified);
    assert_eq!(a.own_device_standing(&b.id()), OwnDeviceStanding::NotMarked);
    // Even if the file were to say marked again, the note keeps it cleared.
    refile(&mut a, &b.id(), |r| r.own_device = true);
    assert!(!a.holds_own_device(&b.id()));
    assert!(!view_of(dir.path(), &a, &b.id()).own_device);

    a.mark_own_device(&b.id()).unwrap();
    assert!(a.holds_own_device(&b.id()));
    assert_eq!(view_of(dir.path(), &a, &b.id()).own_device_cleared_by, None);
}

/// An accepted device key rotation clears the mark: the new pin never
/// inherits it, a note tells the user the key change cleared it, and
/// after the re-check matches the pair is still unmarked until the user
/// marks it again.
#[test]
fn an_accepted_key_rotation_clears_the_mark_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    a.mark_own_device(&b.id()).unwrap();

    let mut new = B::new();
    rotate_to(&mut a, &mut b, &new);
    // The old key is forgotten; the new one is pinned unmarked.
    assert!(!a.holds_own_device(&b.id()));
    assert!(!filed(&a, &new.id()).own_device);
    assert!(!pending_rotations(&a.store).unwrap()[0].record.own_device);
    assert_eq!(
        a.own_device_standing(&new.id()),
        OwnDeviceStanding::Unverified
    );
    let v = view_of(dir.path(), &a, &new.id());
    assert!(!v.own_device && !v.own_device_held);
    assert_eq!(v.own_device_cleared_by.as_deref(), Some("key_rotation"));
    assert_eq!(v.own_device_blocked.as_deref(), Some("peer_unverified"));
    // Not while the re-check is owed.
    assert_eq!(coded(a.mark_own_device(&new.id())).0, "peer_unverified");

    // A second rotation before the user marked it again keeps the note.
    let mut newer = B::new();
    rotate_to_again(&mut a, &mut new, &newer);
    let v = view_of(dir.path(), &a, &newer.id());
    assert_eq!(v.own_device_cleared_by.as_deref(), Some("key_rotation"));

    // The re-check matches: verified, and still unmarked.
    a.confirm_peer(&newer.id()).unwrap();
    crate::requester::reverify::tests::b_answers(&mut a, &mut newer, true);
    let s = a.reverify_view(&newer.id()).unwrap().session;
    a.reverify_decide(&newer.id(), &s, true).unwrap();
    assert!(filed(&a, &newer.id()).safety_code_verified);
    assert_eq!(
        a.own_device_standing(&newer.id()),
        OwnDeviceStanding::NotMarked
    );
    let v = view_of(dir.path(), &a, &newer.id());
    assert!(!v.own_device);
    assert_eq!(v.own_device_cleared_by.as_deref(), Some("key_rotation"));
    assert_eq!(v.own_device_blocked, None);

    // A new confirmation by the user sets it, and the note goes.
    a.mark_own_device(&newer.id()).unwrap();
    assert!(a.holds_own_device(&newer.id()));
    assert_eq!(
        view_of(dir.path(), &a, &newer.id()).own_device_cleared_by,
        None
    );
    // Nothing is left about the keys it replaced: only the new key's own
    // confirmation.
    assert!(a.store.meta_prefixed(CLEARED).unwrap().is_empty());
    let confirmed: Vec<String> = a
        .store
        .meta_prefixed(CONFIRMED)
        .unwrap()
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    assert_eq!(confirmed, [format!("{CONFIRMED}{}", newer.id())]);
}

/// `b` (a key still waiting for A's re-check) moves on to `new`.
fn rotate_to_again(a: &mut Requester, b: &mut B, new: &B) {
    // Later than the rotation that pinned `b`.
    let at = now().plus_seconds(1);
    let r = batonly_core::pairing::Rotation::sign(&b.key, &new.key, &new.enc, at).unwrap();
    let env = b.envelope(a, "identity.update", json!({ "rotate": r }));
    assert!(matches!(
        a.receive(&env).unwrap(),
        Received::Accepted { .. }
    ));
}

/// A rotation of an unmarked pair leaves no note; a confirmed rotation of
/// a marked one is covered above.
#[test]
fn a_rotation_of_an_unmarked_pair_leaves_no_note() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    let mut new = B::new();
    rotate_and_confirm(&mut a, &mut b, &mut new);
    let v = view_of(dir.path(), &a, &new.id());
    assert!(!v.own_device);
    assert_eq!(v.own_device_cleared_by, None);
}

/// A routine encryption key update changes nothing about the mark: a
/// marked pair stays marked and held, and an unmarked one stays unmarked.
#[test]
fn a_routine_encryption_key_update_keeps_the_mark_as_it_is() {
    for marked in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_paired_with(dir.path(), &b);
        if marked {
            a.mark_own_device(&b.id()).unwrap();
        }
        let pk = batonly_core::crypto::EncryptionSecret::from_bytes([7; 32]).public_key();
        let newer =
            batonly_core::crypto::EncKeyStatement::sign(&b.key, &pk, now().plus_seconds(60));
        let env = b.envelope(&a, "identity.update", json!({"enc_key": newer.to_value()}));
        assert!(matches!(
            a.receive(&env).unwrap(),
            Received::Accepted { .. }
        ));
        let rec = filed(&a, &b.id());
        assert_eq!(rec.enc_key, newer, "the new key is pinned");
        assert_eq!(rec.own_device, marked);
        assert_eq!(a.holds_own_device(&b.id()), marked);
        let v = view_of(dir.path(), &a, &b.id());
        assert_eq!((v.own_device, v.own_device_held), (marked, marked));
        assert_eq!(v.own_device_cleared_by, None);
    }
}

/// Unpairing: the pair stops being held from the moment `pair.remove` is
/// sent, and the mark is gone with the record. The same two devices
/// paired again start unmarked.
#[test]
fn unpairing_drops_the_mark() {
    let dir = tempfile::tempdir().unwrap();
    let b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    a.mark_own_device(&b.id()).unwrap();
    a.unpair(&b.id()).unwrap();
    assert_eq!(a.own_device_standing(&b.id()), OwnDeviceStanding::NotPaired);
    assert!(a.mode3_pair_allowed(&b.id()).is_err());
    assert_eq!(coded(a.mark_own_device(&b.id())).0, "peer_unpaired");

    pin(dir.path(), &b);
    a.reload_peers().unwrap();
    assert!(a.knows(&b.id()));
    assert_eq!(a.own_device_standing(&b.id()), OwnDeviceStanding::NotMarked);

    // B's `pair.remove`, from the moment it is accepted.
    a.mark_own_device(&b.id()).unwrap();
    let mut b = b;
    let env = b.envelope(&a, "pair.remove", json!({}));
    a.receive(&env).unwrap();
    assert!(!a.knows(&b.id()));
    assert!(!a.holds_own_device(&b.id()));
}

/// Nothing received sets the mark or raises anything about it: not a
/// grant that allows Mode 3, not a card that says B marked this device,
/// not a key update, not a payload that names the member.
#[test]
fn nothing_received_ever_sets_the_mark() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    let unmarked = |a: &Requester, b: &B, what: &str| {
        assert!(!filed(a, &b.id()).own_device, "{what}");
        assert!(!a.peers[&b.id()].own_device, "{what}");
        assert!(!a.holds_own_device(&b.id()), "{what}");
        let v = view_of(dir.path(), a, &b.id());
        assert!(!v.own_device && !v.own_device_held, "{what}");
        assert_eq!(v.own_device_cleared_by, None, "{what}");
        assert!(a.store.meta_prefixed(CLEARED).unwrap().is_empty(), "{what}");
        assert!(a.mode3_pair_allowed(&b.id()).is_err(), "{what}");
    };

    issue(&mut a, &mut b, 1, &json!([1, 3]), "2.00");
    unmarked(&a, &b, "a grant with Mode 3");
    send_card(&mut a, &mut b, 1, Some(json!(true)));
    unmarked(&a, &b, "a card that says B marked this device");
    // The card's word is kept as B's state, and nothing more.
    assert_eq!(
        a.mode3_own_device(&b.id(), "research"),
        Mode3OwnDevice {
            this_device: false,
            other_device: true,
        }
    );
    // Payloads that carry the member, known and unknown.
    for (kind, body) in [
        ("identity.update", json!({"own_device": true})),
        ("pair.own", json!({"own_device": true})),
        ("card.update", json!({"cards": [], "own_device": true})),
        ("grant.issue", json!({"own_device": true})),
    ] {
        let env = b.envelope(&a, kind, body);
        let _ = a.receive(&env);
        unmarked(&a, &b, kind);
    }
    // No notice of any kind about it: the device list is as it was.
    let v = view_of(dir.path(), &a, &b.id());
    assert_eq!(v.status, crate::model::PeerStatus::Paired);
    assert_eq!(peer_views(dir.path(), &a.store).unwrap().len(), 1);
}

/// A Mode 3 send, its key and its resubmission are refused, with
/// `mode3_needs_own_device` and which device is missing, unless this
/// device holds the pair and B's latest verified card says B does.
#[test]
fn a_mode3_send_is_refused_unless_both_devices_marked_the_pair() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, false);
    let needs = "mode3_needs_own_device";
    let refused = |a: &mut Requester, b: &B, missing: &str| {
        let want = (needs, Some(missing.to_owned()));
        assert_eq!(coded(a.plan_send(&b.id(), &mode3_task())), want);
        assert_eq!(coded(a.send_task(&b.id(), &mode3_task())), want);
        assert_eq!(coded(a.mode3_send_allowed(&b.id(), "research")), want);
    };

    refused(&mut a, &b, "both");
    a.mark_own_device(&b.id()).unwrap();
    refused(&mut a, &b, "other_device");
    // B's card says so, but this device has not marked the pair.
    send_card(&mut a, &mut b, 2, Some(json!(true)));
    a.unmark_own_device(&b.id()).unwrap();
    refused(&mut a, &b, "this_device");
    // Anything but JSON true in the newer card is "not marked".
    a.mark_own_device(&b.id()).unwrap();
    send_card(&mut a, &mut b, 3, Some(json!("true")));
    refused(&mut a, &b, "other_device");

    // A resubmission, before a key is minted for it.
    let mut old = crate::requester::tests::view();
    old.local_id = "old".into();
    old.agent_key = format!("{}/research", b.id());
    old.agent_name = "research".into();
    old.task_id = Some("b-old".into());
    old.mode = 3;
    old.state = Some(TaskState::Failed);
    old.reason = Some(reason::INTERRUPTED.into());
    old.resubmittable = Some(true);
    old.touch();
    a.store.put_task(&old).unwrap();
    assert_eq!(
        coded(a.resubmit_check("old")),
        (needs, Some("other_device".into()))
    );
    // A key for a stored Mode 3 task (a renewal, B's own resubmission).
    assert_eq!(
        coded(a.mode3_key_allowed("old", &b.id())),
        (needs, Some("other_device".into()))
    );
    // Its actions say why not.
    let world = ActionWorld::load(&a.dir, &a.store, None).unwrap();
    let facts = world.facts(&task(&a, "old"));
    assert!(facts.mode3_needs_own_device);
    let acts = task(&a, "old").actions_with(&facts);
    assert_eq!(acts.resubmit.why_not, Some(WhyNot::Mode3NeedsOwnDevice));
    assert_eq!(acts.send_again.why_not, Some(WhyNot::Mode3NeedsOwnDevice));

    // Nothing was queued, and no key was minted, for any of it.
    assert!(queued_methods(&a, &b, "old").is_empty());
    assert!(a.ledger().unwrap().is_empty());
    assert!(b.queued(&a, "a2a.request").is_empty());

    // Both marked: the own-device rule lets it through (Mode 3 itself is
    // not sent on this branch, which is another refusal).
    send_card(&mut a, &mut b, 4, Some(json!(true)));
    a.mode3_send_allowed(&b.id(), "research").unwrap();
    a.mode3_key_allowed("old", &b.id()).unwrap();
    let e = a.send_task(&b.id(), &mode3_task()).unwrap_err();
    assert!(
        !matches!(&e, RequesterError::Coded { code, .. } if *code == needs),
        "{e}"
    );
    let world = ActionWorld::load(&a.dir, &a.store, None).unwrap();
    assert!(!world.facts(&task(&a, "old")).mode3_needs_own_device);
    // Modes 1 and 2 never look at the mark.
    a.unmark_own_device(&b.id()).unwrap();
    a.mode3_key_allowed("l", &b.id()).unwrap();
    a.send_task(
        &b.id(),
        &SendTask {
            text: "hi".into(),
            agent_id: Some("research".into()),
            mode: Some(1),
            ..SendTask::default()
        },
    )
    .unwrap();
}

/// Withdrawing the mark ends Mode 3 with that device at once: a task
/// still queued here ends as A's own outcome with nothing sent, an open
/// one is canceled as the user's cancel, and other modes go on.
#[test]
fn withdrawing_the_mark_ends_queued_and_open_mode3_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    let queued = queued_mode3(&mut a, &b);
    open_mode3(&a, &b, "open");
    assert_eq!(queued_methods(&a, &b, &queued), ["SendMessage"]);
    // While both hold the pair, nothing ends.
    a.finish_retirements().unwrap();
    assert!(task(&a, &queued).reason.is_none());
    assert_eq!(task(&a, "open").state, Some(TaskState::Working));

    a.unmark_own_device(&b.id()).unwrap();

    // Queued: A's own outcome, no state, its request taken back.
    let t = task(&a, &queued);
    assert_eq!(t.state, None);
    assert_eq!(t.reason.as_deref(), Some("mode3_needs_own_device"));
    assert_eq!(t.reason_params["missing"], "this_device");
    assert_eq!(t.status, DisplayStatus::NotDelivered);
    assert!(t.has_ended() && !t.can_cancel());
    assert!(
        queued_methods(&a, &b, &queued).is_empty(),
        "nothing is sent"
    );
    // Open: the user's cancel goes to B, and it ends here as A's own.
    let t = task(&a, "open");
    assert_eq!(t.state, Some(TaskState::Canceled));
    assert_eq!(t.reason.as_deref(), Some("mode3_needs_own_device"));
    assert_eq!(queued_methods(&a, &b, "open"), ["CancelTask"]);
    // The Mode 1 task of the fixture goes on.
    assert_eq!(task(&a, "l").state, Some(TaskState::Working));

    // Again: nothing more happens (no second cancel).
    a.end_mode3_unheld().unwrap();
    a.finish_retirements().unwrap();
    assert_eq!(queued_methods(&a, &b, "open"), ["CancelTask"]);
    assert_eq!(task(&a, &queued).state, None);
    // Unpairing later leaves A's own outcome on the task never sent.
    a.unpair(&b.id()).unwrap();
    assert_eq!(
        task(&a, &queued).reason.as_deref(),
        Some("mode3_needs_own_device")
    );
}

/// B's card no longer saying B holds the pair ends what is still queued
/// here, and nothing else: an open task is B's to end, and this device's
/// own mark stays.
#[test]
fn a_card_without_the_member_ends_only_what_is_still_queued() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    let queued = queued_mode3(&mut a, &b);
    open_mode3(&a, &b, "open");

    // The card's own arrival ends it: nothing else runs here.
    send_card(&mut a, &mut b, 2, None);
    let t = task(&a, &queued);
    assert_eq!(t.state, None);
    assert_eq!(t.reason.as_deref(), Some("mode3_needs_own_device"));
    assert_eq!(t.reason_params["missing"], "other_device");
    assert!(queued_methods(&a, &b, &queued).is_empty());
    assert_eq!(task(&a, "open").state, Some(TaskState::Working));
    assert!(queued_methods(&a, &b, "open").is_empty());
    assert!(a.holds_own_device(&b.id()), "A's own mark is untouched");
}

/// A pair that stops being verified is no longer held: its Mode 3 tasks
/// end as for a withdrawal, the cancel still being sent.
#[test]
fn a_flagged_pair_ends_its_mode3_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    let queued = queued_mode3(&mut a, &b);
    open_mode3(&a, &b, "open");

    a.reverify_start(&b.id()).unwrap();
    crate::requester::reverify::tests::b_answers(&mut a, &mut b, true);
    let s = a.reverify_view(&b.id()).unwrap().session;
    a.reverify_decide(&b.id(), &s, false).unwrap();

    let t = task(&a, &queued);
    assert_eq!(
        (t.state, t.reason.as_deref()),
        (None, Some("mode3_needs_own_device"))
    );
    let t = task(&a, "open");
    assert_eq!(
        (t.state, t.reason.as_deref()),
        (Some(TaskState::Canceled), Some("mode3_needs_own_device"))
    );
    assert_eq!(queued_methods(&a, &b, "open"), ["CancelTask"]);
}

/// Tasks that A's unpairing or the peer's key rotation ends keep those
/// reasons: they win over `mode3_needs_own_device`.
#[test]
fn unpairing_and_a_key_rotation_keep_their_own_reasons() {
    for rotate in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut b = B::new();
        let mut a = a_with_mode3(dir.path(), &mut b, true);
        a.mark_own_device(&b.id()).unwrap();
        let queued = queued_mode3(&mut a, &b);
        open_mode3(&a, &b, "open");
        let want = if rotate {
            rotate_to(&mut a, &mut b, &B::new());
            "peer_key_rotated"
        } else {
            a.unpair(&b.id()).unwrap();
            "peer_unpaired"
        };
        for id in [queued.as_str(), "open"] {
            let t = task(&a, id);
            assert_eq!(t.state, Some(TaskState::Canceled), "{want} {id}");
            assert_eq!(t.reason.as_deref(), Some(want), "{id}");
        }
    }
}

/// A newer card that is B's but offers no mode A's app can use is still
/// the agent's latest card: the older revision that said `own_device`
/// does not stand in for it, and can't come back.
#[test]
fn a_newer_card_with_no_usable_mode_replaces_the_one_that_said_own_device() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    a.mode3_send_allowed(&b.id(), "research").unwrap();
    let queued = queued_mode3(&mut a, &b);

    // Revision 2 lists Mode 3 only, and no longer says `own_device`.
    let _ = send_card_with(&mut a, &mut b, 2, &json!([mode3_entry(None)]));
    let held = a.cards(&b.id()).unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(crate::cards::card_revision(&held[0]), Some(2));
    assert_eq!(
        a.mode3_own_device(&b.id(), "research"),
        Mode3OwnDevice {
            this_device: true,
            other_device: false,
        }
    );
    assert_eq!(
        coded(a.mode3_send_allowed(&b.id(), "research")),
        ("mode3_needs_own_device", Some("other_device".into()))
    );
    // What was queued ends, as for any card that stops saying so.
    assert_eq!(
        task(&a, &queued).reason.as_deref(),
        Some("mode3_needs_own_device")
    );
    // The older revision, sent again, is not taken back.
    send_card(&mut a, &mut b, 1, Some(json!(true)));
    assert_eq!(
        crate::cards::card_revision(&a.cards(&b.id()).unwrap()[0]),
        Some(2)
    );
    assert!(!a.mode3_own_device(&b.id(), "research").other_device);
    // A newer one that says it again counts again.
    let _ = send_card_with(&mut a, &mut b, 3, &json!([mode3_entry(Some(json!(true)))]));
    a.mode3_send_allowed(&b.id(), "research").unwrap();
}

/// An agent shared in Mode 3 only: its card offers nothing A's app can
/// use yet, but it is kept, and what it says about the own-device mark is
/// read from it.
#[test]
fn a_mode3_only_card_is_kept_and_its_member_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    issue(&mut a, &mut b, 1, &json!([1, 3]), "2.00");
    assert!(a.cards(&b.id()).unwrap().is_empty());
    assert!(!a.mode3_own_device(&b.id(), "research").other_device);

    let _ = send_card_with(&mut a, &mut b, 1, &json!([mode3_entry(None)]));
    assert_eq!(a.cards(&b.id()).unwrap().len(), 1, "kept as the latest");
    assert!(!a.mode3_own_device(&b.id(), "research").other_device);
    let _ = send_card_with(&mut a, &mut b, 2, &json!([mode3_entry(Some(json!(true)))]));
    assert!(a.mode3_own_device(&b.id(), "research").other_device);
    // It never marks A: both halves are still needed.
    assert_eq!(
        coded(a.mode3_send_allowed(&b.id(), "research")),
        ("mode3_needs_own_device", Some("this_device".into()))
    );
    a.mark_own_device(&b.id()).unwrap();
    a.mode3_send_allowed(&b.id(), "research").unwrap();
}

/// An answer that comes after the words' deadline changes nothing in the
/// record: a late *Doesn't match* does not clear the mark.
#[test]
fn a_late_doesnt_match_leaves_the_mark() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    a.mark_own_device(&b.id()).unwrap();
    a.reverify_start(&b.id()).unwrap();
    crate::requester::reverify::tests::b_answers(&mut a, &mut b, true);
    let s = a.reverify_view(&b.id()).unwrap().session;

    // Past the 15 minutes the words have.
    crate::requester::tests::advance_clock(16 * 60 * 1000);
    let _ = a.reverify_decide(&b.id(), &s, false);
    crate::requester::tests::advance_clock(-16 * 60 * 1000);

    let rec = filed(&a, &b.id());
    assert!(rec.safety_code_verified, "the record did not change");
    assert!(rec.own_device, "the mark stays");
    assert!(a.holds_own_device(&b.id()));
    assert_eq!(view_of(dir.path(), &a, &b.id()).own_device_cleared_by, None);
    assert_eq!(history(&a, &b.id()), ["set/user"]);
}

/// The events of a pair's own-device history, each as `change/by`.
fn history(a: &Requester, id: &DeviceId) -> Vec<String> {
    own_device_history(&a.store, id)
        .unwrap()
        .into_iter()
        .map(|e| {
            assert!(
                e.at.parse::<batonly_core::types::Timestamp>().is_ok(),
                "{e:?}"
            );
            format!("{}/{}", e.change, e.by)
        })
        .collect()
}

/// Setting and clearing the mark are recorded in A's store, with when and
/// why: by the user, by a key change, by a *Doesn't match*. The device
/// list says since when a pair is marked.
#[test]
fn setting_and_clearing_are_recorded_with_when_and_why() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    assert!(history(&a, &b.id()).is_empty());
    assert_eq!(view_of(dir.path(), &a, &b.id()).own_device_since, None);

    a.mark_own_device(&b.id()).unwrap();
    assert_eq!(history(&a, &b.id()), ["set/user"]);
    let since = view_of(dir.path(), &a, &b.id()).own_device_since.unwrap();
    assert_eq!(
        since,
        own_device_history(&a.store, &b.id()).unwrap()[0].at,
        "marked since the entry"
    );
    // Marking again adds nothing.
    a.mark_own_device(&b.id()).unwrap();
    assert_eq!(history(&a, &b.id()).len(), 1);

    a.unmark_own_device(&b.id()).unwrap();
    assert_eq!(history(&a, &b.id()), ["set/user", "cleared/user"]);
    assert_eq!(view_of(dir.path(), &a, &b.id()).own_device_since, None);
    // Withdrawing a mark that isn't there adds nothing.
    a.unmark_own_device(&b.id()).unwrap();
    assert_eq!(history(&a, &b.id()).len(), 2);

    // *Doesn't match*.
    a.mark_own_device(&b.id()).unwrap();
    a.reverify_start(&b.id()).unwrap();
    crate::requester::reverify::tests::b_answers(&mut a, &mut b, true);
    let s = a.reverify_view(&b.id()).unwrap().session;
    a.reverify_decide(&b.id(), &s, false).unwrap();
    assert_eq!(history(&a, &b.id())[2..], ["set/user", "cleared/no_match"]);
    assert_eq!(view_of(dir.path(), &a, &b.id()).own_device_since, None);

    // A key change: the new key takes the history on, with the clearing.
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    a.mark_own_device(&b.id()).unwrap();
    let new = B::new();
    rotate_to(&mut a, &mut b, &new);
    assert_eq!(history(&a, &new.id()), ["set/user", "cleared/key_rotation"]);
    assert_eq!(view_of(dir.path(), &a, &new.id()).own_device_since, None);
    // It survives a restart: it is in the store.
    drop(a);
    let a = Requester::open(dir.path()).unwrap();
    assert_eq!(history(&a, &new.id()).len(), 2);

    // The history keeps its newest entries only.
    let dir = tempfile::tempdir().unwrap();
    let b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    for _ in 0..20 {
        a.mark_own_device(&b.id()).unwrap();
        a.unmark_own_device(&b.id()).unwrap();
    }
    let kept = history(&a, &b.id());
    assert_eq!(kept.len(), 32);
    assert_eq!(kept[31], "cleared/user");
}

/// A mark that is only in the pair's file (set by another process, such
/// as the CLI, since this one read it) is still cleared with a note when
/// a key rotation is accepted.
#[test]
fn a_rotation_clears_a_mark_this_process_has_not_read_yet() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    mark_elsewhere(&a, &b.id());
    assert!(!a.peers[&b.id()].own_device, "not read by this process");

    let new = B::new();
    rotate_to(&mut a, &mut b, &new);
    assert!(!filed(&a, &new.id()).own_device);
    let v = view_of(dir.path(), &a, &new.id());
    assert_eq!(v.own_device_cleared_by.as_deref(), Some("key_rotation"));
    assert_eq!(history(&a, &new.id()), ["cleared/key_rotation"]);
}

/// A mark that can't be saved is not set: the pair's file can't be
/// written, so marking is refused and nothing counts as marked. A mark
/// that can't be taken out of the file still stops counting: the note in
/// the store stands in for the file.
#[test]
fn a_mark_that_cannot_be_saved_is_not_set_and_one_that_cannot_be_removed_stops_counting() {
    use batonly_relay_client::device_dir::test_hooks::block_save;
    let dir = tempfile::tempdir().unwrap();
    let b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    let file = dir.path().join("peers").join(format!("{}.json", b.id()));

    block_save(&file, true);
    assert_eq!(coded(a.mark_own_device(&b.id())).0, "pair_unreadable");
    block_save(&file, false);
    assert!(!filed(&a, &b.id()).own_device);
    assert!(!a.peers[&b.id()].own_device);
    assert!(!a.holds_own_device(&b.id()));
    assert!(!view_of(dir.path(), &a, &b.id()).own_device);
    assert_eq!(
        history(&a, &b.id()),
        ["set/user", "cleared/not_saved"],
        "the history does not end in a mark that was not saved"
    );

    // Marked, then the file can't be written when the user withdraws it.
    a.mark_own_device(&b.id()).unwrap();
    assert!(a.holds_own_device(&b.id()));
    block_save(&file, true);
    assert!(a.unmark_own_device(&b.id()).unwrap());
    block_save(&file, false);
    assert!(
        filed(&a, &b.id()).own_device,
        "the file could not be changed"
    );
    assert!(!a.holds_own_device(&b.id()), "but it no longer counts");
    assert!(a.mode3_pair_allowed(&b.id()).is_err());
    assert!(!view_of(dir.path(), &a, &b.id()).own_device);
    // Nor after a restart.
    drop(a);
    let mut a = Requester::open(dir.path()).unwrap();
    assert!(!a.holds_own_device(&b.id()));
    // The user marks it again: a new confirmation, and it counts.
    a.mark_own_device(&b.id()).unwrap();
    assert!(a.holds_own_device(&b.id()));
}

/// A device joined by invite link has no compared words: its peer view
/// carries no placeholder words and no matched date; a pair with compared
/// words is unchanged.
#[test]
fn a_link_joined_device_shows_no_words_or_matched_date() {
    let dir = tempfile::tempdir().unwrap();
    let b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    let paired = view_of(dir.path(), &a, &b.id());
    assert!(paired.safety_code_verified);
    assert_eq!(
        paired.safety_code,
        filed(&a, &b.id()).safety_code.to_string()
    );
    assert_eq!(paired.verified_at, paired.paired_at);
    refile(&mut a, &b.id(), |r| {
        r.joined_by_link = true;
        r.safety_code_verified = false;
        r.safety_code_verified_at = None;
        r.safety_code = batonly_core::pairing::SafetyCode::from_hash(&[0; 64]);
    });
    let view = view_of(dir.path(), &a, &b.id());
    assert!(view.joined_by_link);
    assert!(!view.safety_code_verified);
    assert_eq!(view.safety_code, "");
    assert_eq!(view.verified_at, "");
    assert!(!serde_json::to_string(&view).unwrap().contains("abandon"));
}

/// The app's confirmation names the pair as it was shown: a pair that
/// changed since (re-verified, pinned anew) is not marked on the strength
/// of the old confirmation.
#[test]
fn a_confirmation_for_a_pair_that_changed_since_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    let shown = view_of(dir.path(), &a, &b.id()).verified_at;

    // Re-verified in between: another `verified_at`.
    crate::requester::tests::advance_clock(5000);
    a.reverify_start(&b.id()).unwrap();
    crate::requester::reverify::tests::b_answers(&mut a, &mut b, true);
    let s = a.reverify_view(&b.id()).unwrap().session;
    a.reverify_decide(&b.id(), &s, true).unwrap();
    crate::requester::tests::advance_clock(-5000);
    let now_shown = view_of(dir.path(), &a, &b.id()).verified_at;
    assert_ne!(shown, now_shown);

    assert_eq!(
        coded(a.mark_own_device_as_shown(&b.id(), &shown)).0,
        "confirmation_stale"
    );
    assert!(!filed(&a, &b.id()).own_device);
    assert!(history(&a, &b.id()).is_empty());
    a.mark_own_device_as_shown(&b.id(), &now_shown).unwrap();
    assert!(a.holds_own_device(&b.id()));
    // A pair that can't be marked says why, before the confirmation counts.
    let stranger = B::new().id();
    assert_eq!(
        coded(a.mark_own_device_as_shown(&stranger, &now_shown)).0,
        "peer_unpaired"
    );
}

/// The last check before anything is pushed: a Mode 3 task still queued
/// here whose pair stopped being own-device without anything that ended
/// it (another process withdrew the mark in the file) is ended there and
/// never pushed; other tasks go on.
#[test]
fn the_push_ends_a_queued_mode3_task_that_may_no_longer_be_sent() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    let queued = queued_mode3(&mut a, &b);
    assert_eq!(
        a.mode3_still_sendable(&queued).unwrap(),
        Mode3Push::Queued,
        "both hold it"
    );
    // Withdrawn in the file by another writer; this process ran nothing.
    let mut stored = a.dir.load_peer(&b.id()).unwrap().unwrap();
    stored.record.own_device = false;
    a.dir.save_peer(&stored).unwrap();
    assert!(task(&a, &queued).reason.is_none());

    assert_eq!(a.mode3_still_sendable(&queued).unwrap(), Mode3Push::Skip);
    let t = task(&a, &queued);
    assert_eq!(t.reason.as_deref(), Some("mode3_needs_own_device"));
    assert_eq!(t.reason_params["missing"], "this_device");
    assert!(
        queued_methods(&a, &b, &queued).is_empty(),
        "nothing is sent"
    );
    // A Mode 1 task, and one that is gone, are not this check's.
    assert_eq!(a.mode3_still_sendable("l").unwrap(), Mode3Push::Other);
    assert_eq!(
        a.mode3_still_sendable("no-such-task").unwrap(),
        Mode3Push::Other
    );
}

/// Withdrawing the mark while the pair's record can't be read still ends
/// Mode 3 with that device: a record that can't be read is not held.
#[test]
fn withdrawing_the_mark_of_an_unreadable_pair_ends_its_mode3_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    let queued = queued_mode3(&mut a, &b);
    open_mode3(&a, &b, "open");
    let file = dir.path().join("peers").join(format!("{}.json", b.id()));
    std::fs::write(&file, "{ not a record").unwrap();

    assert!(a.unmark_own_device(&b.id()).unwrap());

    let t = task(&a, &queued);
    assert_eq!(t.state, None);
    assert_eq!(t.reason.as_deref(), Some("mode3_needs_own_device"));
    assert!(
        queued_methods(&a, &b, &queued).is_empty(),
        "nothing is sent"
    );
    let t = task(&a, "open");
    assert_eq!(t.state, Some(TaskState::Canceled));
    assert_eq!(t.reason.as_deref(), Some("mode3_needs_own_device"));
}

/// A grant B revoked ends a Mode 3 task still queued here with the
/// grant's own reason, not as a missing own-device mark.
#[test]
fn a_revoked_grant_ends_a_queued_mode3_task_with_its_own_reason() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    let queued = queued_mode3(&mut a, &b);

    grant_message(&mut a, &mut b, 2, &json!([1, 3]), "2.00", "grant.revoke");

    let t = task(&a, &queued);
    assert_eq!(t.state, Some(TaskState::Rejected));
    assert_eq!(t.reason.as_deref(), Some("grant_revoked"));
    assert!(t.reason_params.is_empty());
    assert!(t.has_ended());
    assert!(
        queued_methods(&a, &b, &queued).is_empty(),
        "nothing is sent"
    );
    assert!(a.holds_own_device(&b.id()), "A's own mark is untouched");
}

/// A key minted for a Mode 3 task goes through the own-device rule in the
/// mint itself: refused, with nothing minted, until both devices hold the
/// pair. A key minted for a task still queued here is released as unsent
/// when the task ends.
#[tokio::test]
async fn a_mode3_key_is_minted_only_for_an_own_device_pair_and_released_unsent() {
    use crate::credentials::{
        CredentialError, CredentialProvider, KeyInfo, MintRequest, MintedKey,
    };
    use batonly_core::grant::{Mode2Format, Mode2Provider};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Counting(AtomicUsize);
    #[async_trait::async_trait]
    impl CredentialProvider for Counting {
        fn provider(&self) -> Mode2Provider {
            Mode2Provider::OpenRouter
        }
        fn format(&self) -> Mode2Format {
            Mode2Format::OpenAiChatCompletions
        }
        fn base_url(&self) -> String {
            "http://127.0.0.1:9/api/v1".into()
        }
        async fn mint(&self, _: &MintRequest) -> std::result::Result<MintedKey, CredentialError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(MintedKey {
                key: batonly_proxy::Secret::new("sk-or-v1-own"),
                handle: "hown".into(),
            })
        }
        async fn revoke(&self, _: &str) -> std::result::Result<(), CredentialError> {
            Ok(())
        }
        async fn list(&self, _: &str) -> std::result::Result<Vec<KeyInfo>, CredentialError> {
            Ok(Vec::new())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    let queued = queued_mode3(&mut a, &b);
    // Verified with the old code since (another writer): this device
    // doesn't hold the pair, nothing here ended the task yet, and nothing
    // else refuses a key, so only the mint's own check stands in the way.
    refile(&mut a, &b.id(), |r| r.safety_code_version = 1);
    let counting = Arc::new(Counting(AtomicUsize::new(0)));
    let provider: Arc<dyn CredentialProvider> = counting.clone();
    let limit: batonly_core::types::Usd = "0.50".parse().unwrap();
    let caps = Caps::default();

    // Not marked here: refused before anything is minted or recorded.
    let refused = a
        .mint_for(
            &provider,
            &queued,
            &b.id(),
            &limit,
            &caps,
            true,
            false,
            None,
        )
        .await;
    assert_eq!(
        coded(refused),
        ("mode3_needs_own_device", Some("this_device".into()))
    );
    assert_eq!(counting.0.load(Ordering::SeqCst), 0);
    assert!(a.ledger().unwrap().is_empty());

    assert!(task(&a, &queued).reason.is_none(), "still queued");

    // Both hold it: minted, and in the ledger for the task.
    refile(&mut a, &b.id(), |r| r.safety_code_version = 2);
    let cred = a
        .mint_for(
            &provider,
            &queued,
            &b.id(),
            &limit,
            &caps,
            true,
            false,
            None,
        )
        .await
        .unwrap();
    assert_eq!(counting.0.load(Ordering::SeqCst), 1);
    let row = a
        .ledger_entry(cred.credential_id.as_str())
        .unwrap()
        .unwrap();
    assert_eq!(
        (row.local_id.as_str(), row.state.as_str()),
        (queued.as_str(), "live")
    );

    // Withdrawn: the task never sent takes its key back with it, unsent.
    a.unmark_own_device(&b.id()).unwrap();
    assert_eq!(
        task(&a, &queued).reason.as_deref(),
        Some("mode3_needs_own_device")
    );
    let row = a
        .ledger_entry(cred.credential_id.as_str())
        .unwrap()
        .unwrap();
    assert_eq!(row.state, "released");
    assert!(row.unsent, "released as never sent");
}

/// Unpairing records that the mark went with the pair, and the history of
/// a pair that is gone is kept with the others that are, bounded; a key a
/// rotation replaced hands its history on and leaves no row behind.
#[test]
fn the_history_of_a_pair_that_is_gone_is_kept_bounded() {
    let gone = |a: &Requester| -> Vec<String> {
        own_device_events(&a.store)
            .unwrap()
            .into_iter()
            .map(|e| format!("{}:{}/{}", e.device, e.event.change, e.event.by))
            .collect()
    };
    let dir = tempfile::tempdir().unwrap();
    let b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    a.mark_own_device(&b.id()).unwrap();
    a.unpair(&b.id()).unwrap();
    assert!(history(&a, &b.id()).is_empty(), "its own row is gone");
    assert_eq!(
        gone(&a),
        [
            format!("{}:set/user", b.id()),
            format!("{}:cleared/unpaired", b.id())
        ]
    );
    assert!(a.store.meta_prefixed(HISTORY).unwrap().is_empty());

    // A pair that was never marked leaves nothing.
    let other = B::new();
    pin(dir.path(), &other);
    a.reload_peers().unwrap();
    a.unpair(&other.id()).unwrap();
    assert_eq!(gone(&a).len(), 2);

    // A rotation: the new key has the history, the old key no row.
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    a.mark_own_device(&b.id()).unwrap();
    a.unmark_own_device(&b.id()).unwrap();
    let new = B::new();
    rotate_to(&mut a, &mut b, &new);
    assert_eq!(history(&a, &new.id()), ["set/user", "cleared/user"]);
    assert!(history(&a, &b.id()).is_empty());
    assert!(a.store.meta(HISTORY_GONE).unwrap().is_none());

    // Pairs that come and go: the newest 100 events are kept.
    let dir = tempfile::tempdir().unwrap();
    let mut a = a_paired_with(dir.path(), &B::new());
    for _ in 0..60 {
        let b = B::new();
        pin(dir.path(), &b);
        a.reload_peers().unwrap();
        a.mark_own_device(&b.id()).unwrap();
        a.unpair(&b.id()).unwrap();
    }
    let all = gone(&a);
    assert_eq!(all.len(), 100);
    assert!(all[99].ends_with(":cleared/unpaired"));
}

/// A whole-second stamp has no fraction ("...:12Z") and sorts after
/// ("...:12.050Z") as text, so a later event in the same second came
/// before an earlier one. The history is in time order, by the parsed time.
#[test]
fn events_of_the_same_second_stay_in_time_order() {
    let dir = tempfile::tempdir().unwrap();
    let b = B::new();
    let a = a_paired_with(dir.path(), &b);
    let rows = |at: &[&str]| -> String {
        serde_json::to_string(
            &at.iter()
                .map(|t| json!({"at": t, "change": "set", "by": "user"}))
                .collect::<Vec<_>>(),
        )
        .unwrap()
    };
    // Stored out of text order on purpose: the later stamp has a fraction.
    a.store
        .set_meta(
            &format!("{HISTORY}{}", b.id()),
            &rows(&["2026-11-23T11:43:12Z", "2026-11-23T11:43:12.050Z"]),
        )
        .unwrap();
    let ats: Vec<String> = own_device_events(&a.store)
        .unwrap()
        .into_iter()
        .map(|e| e.event.at)
        .collect();
    assert_eq!(ats, ["2026-11-23T11:43:12Z", "2026-11-23T11:43:12.050Z"]);
}

/// A live history row: the device, and its events as (at, change, by).
type Row<'a> = (&'a str, &'a [(&'a str, &'a str, &'a str)]);

/// Stores `rows` as live history rows, and `gone` as the shared list of
/// pairs that are gone, and returns [`own_device_events`] as
/// "device at change".
fn ordered(rows: &[Row<'_>], gone: &[(&str, &str, &str, &str)]) -> Vec<String> {
    entries(rows, gone)
        .into_iter()
        .map(|e| format!("{} {} {}", e.device, e.event.at, e.event.change))
        .collect()
}

/// As [`ordered`], the entries themselves.
fn entries(rows: &[Row<'_>], gone: &[(&str, &str, &str, &str)]) -> Vec<OwnDeviceHistoryEntry> {
    let dir = tempfile::tempdir().unwrap();
    let a = a_paired_with(dir.path(), &B::new());
    for (device, events) in rows {
        let row: Vec<Value> = events
            .iter()
            .map(|(at, change, by)| json!({"at": at, "change": change, "by": by}))
            .collect();
        a.store
            .set_meta(
                &format!("{HISTORY}{device}"),
                &serde_json::to_string(&row).unwrap(),
            )
            .unwrap();
    }
    if !gone.is_empty() {
        let list: Vec<Value> = gone
            .iter()
            .map(|(device, at, change, by)| {
                json!({"device": device, "at": at, "change": change, "by": by})
            })
            .collect();
        a.store
            .set_meta(HISTORY_GONE, &serde_json::to_string(&list).unwrap())
            .unwrap();
    }
    own_device_events(&a.store).unwrap()
}

/// Pairs that are gone and pairs that are live are interleaved by time;
/// each keeps its own order.
#[test]
fn events_of_gone_and_live_pairs_are_interleaved_by_time() {
    let got = ordered(
        &[(
            "dev-live",
            &[
                ("2026-11-23T10:00:03Z", "set", "user"),
                ("2026-11-23T10:00:05Z", "cleared", "user"),
            ],
        )],
        &[
            ("dev-gone-1", "2026-11-23T10:00:01Z", "set", "user"),
            ("dev-gone-2", "2026-11-23T10:00:02Z", "set", "user"),
            ("dev-gone-1", "2026-11-23T10:00:04Z", "cleared", "unpaired"),
            ("dev-gone-2", "2026-11-23T10:00:06Z", "cleared", "unpaired"),
        ],
    );
    assert_eq!(
        got,
        [
            "dev-gone-1 2026-11-23T10:00:01Z set",
            "dev-gone-2 2026-11-23T10:00:02Z set",
            "dev-live 2026-11-23T10:00:03Z set",
            "dev-gone-1 2026-11-23T10:00:04Z cleared",
            "dev-live 2026-11-23T10:00:05Z cleared",
            "dev-gone-2 2026-11-23T10:00:06Z cleared",
        ]
    );
}

/// The clock stepped back between a pair's mark and its withdrawal: the
/// withdrawal still comes after the mark (its stored order, which `pair
/// list` reads too), and other pairs are placed by the mark's time.
#[test]
fn a_stamp_that_went_backwards_keeps_its_pairs_order() {
    let got = ordered(
        &[
            (
                "dev-b",
                &[
                    ("2026-11-23T10:00:05.200Z", "set", "user"),
                    ("2026-11-23T09:58:10Z", "cleared", "user"),
                ],
            ),
            ("dev-c", &[("2026-11-23T09:59:00Z", "set", "user")]),
            ("dev-d", &[("2026-11-23T10:00:06Z", "set", "user")]),
        ],
        &[
            ("dev-gone", "2026-11-23T09:58:00Z", "set", "user"),
            ("dev-gone", "2026-11-23T09:57:00Z", "cleared", "unpaired"),
        ],
    );
    assert_eq!(
        got,
        [
            "dev-gone 2026-11-23T09:58:00Z set",
            "dev-gone 2026-11-23T09:57:00Z cleared",
            "dev-c 2026-11-23T09:59:00Z set",
            "dev-b 2026-11-23T10:00:05.200Z set",
            "dev-b 2026-11-23T09:58:10Z cleared",
            "dev-d 2026-11-23T10:00:06Z set",
        ]
    );
}

/// A stamp that is not used for the order (not the stored form, or more
/// than a day past this computer's clock) stays right after the event
/// stored before it: not first as the oldest, not last as the latest.
/// Each entry says which it is.
#[test]
fn an_unusable_stamp_stays_after_its_predecessor() {
    let got = entries(
        &[
            (
                "dev-b",
                &[
                    ("2026-11-23T10:00:00Z", "set", "user"),
                    ("2026-11-23T10:00:30+00:00", "cleared", "user"),
                    ("2026-11-23T10:02:00Z", "set", "user"),
                ],
            ),
            (
                "dev-c",
                &[
                    ("2026-11-23T10:01:00Z", "set", "user"),
                    ("9999-12-31T23:59:59Z", "cleared", "user"),
                ],
            ),
            ("dev-d", &[("not a time", "set", "user")]),
        ],
        &[],
    );
    let listed: Vec<(String, &str, StampTime)> = got
        .iter()
        .map(|e| (e.device.clone(), e.event.at.as_str(), e.time))
        .collect();
    let row = |d: &str, at: &'static str, t| (d.to_owned(), at, t);
    assert_eq!(
        listed,
        [
            row("dev-d", "not a time", StampTime::Unreadable),
            row("dev-b", "2026-11-23T10:00:00Z", StampTime::Readable),
            row("dev-b", "2026-11-23T10:00:30+00:00", StampTime::Unreadable),
            row("dev-c", "2026-11-23T10:01:00Z", StampTime::Readable),
            row("dev-c", "9999-12-31T23:59:59Z", StampTime::Ahead),
            row("dev-b", "2026-11-23T10:02:00Z", StampTime::Readable),
        ]
    );
    assert!(got.iter().all(|e| !e.earlier_pairing));
    assert_eq!(StampTime::of("2026-11-23T10:00:00Z"), StampTime::Readable);
    assert_eq!(
        StampTime::of("2026-11-23T10:00:00.050Z"),
        StampTime::Readable
    );
    for at in [
        "2026-11-23T10:00:30+00:00",
        "2026-11-23T10:00:30.123456Z",
        "10000-01-01T00:00:00Z",
        "not a time",
        "",
    ] {
        assert_eq!(StampTime::of(at), StampTime::Unreadable, "{at}");
    }
    assert_eq!(StampTime::of("9999-12-31T23:59:59Z"), StampTime::Ahead);
    // Up to a day ahead is still used: a clock a little behind another.
    let soon = batonly_core::types::Timestamp::from_unix_millis(now().unix_millis() + 3_600_000)
        .to_string();
    assert_eq!(StampTime::of(&soon), StampTime::Readable);
    let later =
        batonly_core::types::Timestamp::from_unix_millis(now().unix_millis() + 25 * 3_600_000)
            .to_string();
    assert_eq!(StampTime::of(&later), StampTime::Ahead);
}

/// A device ID paired again: the entries of its earlier pairing come
/// before those of the current one, whatever their stamps say (here the
/// clock was put back between the two), so the last entry listed for it
/// is its last change, the one `pair list` shows; the earlier ones say
/// where they came from. Other devices are still placed by time.
#[test]
fn a_device_paired_again_lists_its_earlier_pairing_first() {
    let dir = tempfile::tempdir().unwrap();
    let b = B::new();
    let a = a_paired_with(dir.path(), &b);
    let id = b.id().to_string();
    let ev = |at: &str, change: &str, by: &str| json!({"at": at, "change": change, "by": by});
    let gone = |device: &str, at: &str, change: &str, by: &str| json!({"device": device, "at": at, "change": change, "by": by});
    a.store
        .set_meta(
            HISTORY_GONE,
            &json!([
                gone(&id, "2026-11-23T10:30:00Z", "set", "user"),
                gone("dev-other", "2026-11-23T10:20:00Z", "set", "user"),
                gone(&id, "2026-11-23T10:31:00Z", "cleared", "unpaired"),
            ])
            .to_string(),
        )
        .unwrap();
    a.store
        .set_meta(
            &format!("{HISTORY}{id}"),
            &json!([
                ev("2026-11-23T10:06:00Z", "set", "user"),
                ev("2026-11-23T10:07:00Z", "cleared", "user"),
            ])
            .to_string(),
        )
        .unwrap();
    a.store
        .set_meta(
            &format!("{HISTORY}dev-third"),
            &json!([ev("2026-11-23T10:10:00Z", "set", "user")]).to_string(),
        )
        .unwrap();
    let got: Vec<(String, String, bool)> = own_device_events(&a.store)
        .unwrap()
        .into_iter()
        .map(|e| (e.device, e.event.at, e.earlier_pairing))
        .collect();
    let row = |d: &str, at: &str, earlier| (d.to_owned(), at.to_owned(), earlier);
    assert_eq!(
        got,
        [
            row("dev-third", "2026-11-23T10:10:00Z", false),
            row("dev-other", "2026-11-23T10:20:00Z", true),
            row(&id, "2026-11-23T10:30:00Z", true),
            row(&id, "2026-11-23T10:31:00Z", true),
            row(&id, "2026-11-23T10:06:00Z", false),
            row(&id, "2026-11-23T10:07:00Z", false),
        ]
    );
    let last = own_device_events(&a.store)
        .unwrap()
        .into_iter()
        .rfind(|e| e.device == id)
        .unwrap();
    assert_eq!(
        Some(last.event),
        own_device_history(&a.store, &b.id()).unwrap().pop()
    );
}

/// The mark counts only with this user's confirmation, recorded in A's
/// store when they gave it and bound to the pin: a mark written straight
/// into the pair's file, a file put back from an old backup, or a
/// confirmation given for an earlier pin of the device is not one. The
/// file is set right, and the store's record is what counts.
#[test]
fn a_mark_counts_only_with_the_users_confirmation_for_this_pin() {
    let file_of =
        |dir: &std::path::Path, id: &DeviceId| dir.join("peers").join(format!("{id}.json"));
    // Written into the file by something else.
    let dir = tempfile::tempdir().unwrap();
    let b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    refile(&mut a, &b.id(), |r| r.own_device = true);
    assert!(!a.holds_own_device(&b.id()));
    assert!(!filed(&a, &b.id()).own_device, "taken out of the file");
    assert!(!view_of(dir.path(), &a, &b.id()).own_device);
    assert!(!a.own_device_marked(&b.id()));
    // The user's own mark and withdrawal still work.
    a.mark_own_device(&b.id()).unwrap();
    assert!(a.holds_own_device(&b.id()));
    assert!(
        a.store
            .meta(&format!("{CONFIRMED}{}", b.id()))
            .unwrap()
            .is_some()
    );
    let record: Value = serde_json::from_str(
        &a.store
            .meta(&format!("{CONFIRMED}{}", b.id()))
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    for field in ["paired_at", "verified_at", "kid"] {
        assert!(record[field].is_string(), "{field}");
    }

    // A backup of the marked file, put back after the user withdrew it.
    let backup = std::fs::read(file_of(dir.path(), &b.id())).unwrap();
    a.unmark_own_device(&b.id()).unwrap();
    assert!(
        a.store
            .meta(&format!("{CONFIRMED}{}", b.id()))
            .unwrap()
            .is_none()
    );
    // As the user's withdrawal leaves no note, only the record is missing.
    std::fs::write(file_of(dir.path(), &b.id()), &backup).unwrap();
    a.reload_peers().unwrap();
    assert!(!a.holds_own_device(&b.id()));
    assert!(!filed(&a, &b.id()).own_device);

    // A confirmation given for an earlier pin (the device paired again).
    a.mark_own_device(&b.id()).unwrap();
    refile(&mut a, &b.id(), |r| {
        r.paired_at = r.paired_at.plus_seconds(60);
    });
    assert!(!a.holds_own_device(&b.id()));
    assert!(!view_of(dir.path(), &a, &b.id()).own_device);
    // Marked again for this pin: it counts.
    a.mark_own_device(&b.id()).unwrap();
    assert!(a.holds_own_device(&b.id()));
}

/// Only the pin (the device ID and when it was paired) binds the user's
/// confirmation: a re-verification that matches keeps the mark in effect.
#[test]
fn a_matching_reverification_of_a_marked_pair_keeps_it_held() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    a.mark_own_device(&b.id()).unwrap();
    let before = view_of(dir.path(), &a, &b.id()).verified_at;
    crate::requester::tests::advance_clock(5000);
    a.reverify_start(&b.id()).unwrap();
    crate::requester::reverify::tests::b_answers(&mut a, &mut b, true);
    let s = a.reverify_view(&b.id()).unwrap().session;
    a.reverify_decide(&b.id(), &s, true).unwrap();
    crate::requester::tests::advance_clock(-5000);
    assert_ne!(view_of(dir.path(), &a, &b.id()).verified_at, before);
    assert!(a.holds_own_device(&b.id()));
    assert!(filed(&a, &b.id()).own_device);
}

/// Every save of a pin on a device key rotation's path leaves the new
/// key's file unmarked, whatever the rotation's row holds: pinned on
/// acceptance, pinned when the rotation is carried out later, confirmed,
/// declined, refused.
#[test]
fn every_save_on_a_rotation_leaves_the_new_pin_unmarked() {
    // Accepted and carried out, then confirmed.
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    a.mark_own_device(&b.id()).unwrap();
    let mut new = B::new();
    rotate_to(&mut a, &mut b, &new);
    assert!(!filed(&a, &new.id()).own_device, "pinned");
    a.confirm_peer(&new.id()).unwrap();
    crate::requester::reverify::tests::b_answers(&mut a, &mut new, true);
    let s = a.reverify_view(&new.id()).unwrap().session;
    a.reverify_decide(&new.id(), &s, true).unwrap();
    assert!(!filed(&a, &new.id()).own_device, "confirmed");
    assert!(
        a.dir.load_peer(&b.id()).unwrap().is_none(),
        "the old key is gone"
    );

    // A row that says marked (written by an older build, or edited) is
    // pinned unmarked when it is carried out.
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    a.mark_own_device(&b.id()).unwrap();
    let new = B::new();
    rotate_to(&mut a, &mut b, &new);
    a.dir.remove_peer(&new.id()).unwrap();
    let key = format!("{}{}", super::super::peers::ROTATION, new.id());
    let mut row: Value = serde_json::from_str(&a.store.meta(&key).unwrap().unwrap()).unwrap();
    row["record"]["own_device"] = json!(true);
    row["pinned"] = json!(false);
    a.store.set_meta(&key, &row.to_string()).unwrap();
    a.finish_retirements().unwrap();
    assert!(!filed(&a, &new.id()).own_device, "pinned from the row");
    assert!(!a.peers[&new.id()].own_device);
    assert!(!a.holds_own_device(&new.id()));

    // Declined: the new pin goes, and nothing is left marked.
    a.unpair(&new.id()).unwrap();
    assert!(a.dir.load_peer(&new.id()).unwrap().is_none());
    assert!(a.store.meta_prefixed(CONFIRMED).unwrap().is_empty());

    // Refused (the new key is already paired): the old key goes, marked
    // or not, and the other pin keeps its own state.
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    a.mark_own_device(&b.id()).unwrap();
    let other = B::new();
    pin(dir.path(), &other);
    a.reload_peers().unwrap();
    let r = batonly_core::pairing::Rotation::sign(&b.key, &other.key, &other.enc, now()).unwrap();
    let env = b.envelope(&a, "identity.update", json!({ "rotate": r }));
    let _ = a.receive(&env).unwrap();
    assert!(a.dir.load_peer(&b.id()).unwrap().is_none());
    assert!(!filed(&a, &other.id()).own_device);
    assert!(a.store.meta_prefixed(CONFIRMED).unwrap().is_empty());
}

/// Stands in for the relay in a push pass: records the envelope IDs it
/// was given, and answers each but `silent`, for which no answer comes
/// (the connection is gone before the relay's reply).
struct Relay {
    pushed: Vec<String>,
    silent: Option<String>,
}

impl super::super::Pusher for Relay {
    #[allow(clippy::unnecessary_literal_bound)] // the trait's signature
    fn url(&self) -> &str {
        ""
    }

    fn push_env(
        &mut self,
        env: &Value,
    ) -> impl std::future::Future<
        Output = std::result::Result<(), batonly_relay_client::client::ClientError>,
    > {
        let id = env
            .pointer("/h/id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.pushed.push(id.clone());
        std::future::ready(if self.silent.as_deref() == Some(id.as_str()) {
            Err(batonly_relay_client::client::ClientError::Timeout(
                std::time::Duration::from_secs(30),
            ))
        } else {
            Ok(())
        })
    }
}

/// A device whose forgetting is recorded but not finished (it failed
/// after the row was committed) gets nothing pushed in the same pass, a
/// queued Mode 3 request included: only the row's own `pair.remove` would.
#[tokio::test]
async fn nothing_is_pushed_to_a_device_being_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    let queued = queued_mode3(&mut a, &b);
    // Committed, and `finish_retirements` never got as far as dropping
    // what is queued for it.
    a.store
        .set_meta(
            &format!("{}{}", super::super::peers::RETIRE, b.id()),
            &json!({"reason": "peer_unpaired", "by": "self", "keep": "not-this-one"}).to_string(),
        )
        .unwrap();
    assert!(!queued_methods(&a, &b, &queued).is_empty());

    let mut relay = Relay {
        pushed: Vec::new(),
        silent: None,
    };
    assert_eq!(a.push_queued(&mut relay).await.unwrap(), 0);
    assert!(relay.pushed.is_empty(), "{:?}", relay.pushed);
    assert_eq!(task(&a, &queued).delivery, DeliveryState::Sending);
}

/// A Mode 3 request whose push got no answer may be on the relay: when
/// the pair stops being own-device, it is not taken for never sent. B is
/// told to cancel it by its message ID, and it ends canceled. One whose
/// push was answered is sent as usual.
#[tokio::test]
async fn a_push_with_no_answer_is_not_taken_for_never_sent() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    let queued = queued_mode3(&mut a, &b);
    let request = a
        .store
        .outbox_pending()
        .unwrap()
        .into_iter()
        .find(|e| e.local_id.as_deref() == Some(queued.as_str()))
        .unwrap()
        .envelope_id;
    let mut relay = Relay {
        pushed: Vec::new(),
        silent: Some(request.clone()),
    };
    assert!(a.push_queued(&mut relay).await.is_err());
    assert!(relay.pushed.contains(&request), "the request was pushed");
    assert!(
        a.store
            .meta(&format!("{PUSHING}{request}"))
            .unwrap()
            .is_some()
    );
    assert_eq!(task(&a, &queued).delivery, DeliveryState::Sending);

    a.unmark_own_device(&b.id()).unwrap();
    let t = task(&a, &queued);
    assert_eq!(t.state, Some(TaskState::Canceled));
    assert_eq!(t.reason.as_deref(), Some("mode3_needs_own_device"));
    assert_ne!(
        t.status,
        DisplayStatus::NotDelivered,
        "not \"nothing sent\""
    );
    // Not pushed again; a cancel by its message ID goes instead.
    assert_eq!(queued_methods(&a, &b, &queued), ["CancelTask"]);
    let cancel = b
        .queued(&a, "a2a.request")
        .into_iter()
        .find(|(_, o)| o.payload.body["rpc"]["method"] == "CancelTask")
        .unwrap()
        .1;
    assert_eq!(cancel.payload.body["rpc"]["params"]["id"], queued.as_str());
    assert!(a.store.meta_prefixed(PUSHING).unwrap().is_empty());

    // Answered: sent, and nothing is left behind.
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    let queued = queued_mode3(&mut a, &b);
    let mut relay = Relay {
        pushed: Vec::new(),
        silent: None,
    };
    assert!(a.push_queued(&mut relay).await.unwrap() >= 1);
    assert_eq!(task(&a, &queued).delivery, DeliveryState::Queued);
    assert!(a.store.meta_prefixed(PUSHING).unwrap().is_empty());
}

/// Queued Mode 3 task `local_id`'s request, made to look sealed 20 min
/// ago by this device's clock (only its `ts` changes, as the stand-in
/// relay never opens it): it is sealed again before it is pushed.
/// Returns the request's envelope ID and the aged bytes.
fn age_request(a: &Requester, local_id: &str) -> (String, Vec<u8>) {
    let e = a
        .store
        .outbox_pending()
        .unwrap()
        .into_iter()
        .find(|e| e.local_id.as_deref() == Some(local_id))
        .unwrap();
    let mut env: Value = serde_json::from_slice(&e.bytes).unwrap();
    let ts = env["h"]["ts"].as_u64().unwrap();
    env["h"]["ts"] = json!(ts - 20 * 60 * 1000);
    let bytes = serde_json::to_vec(&env).unwrap();
    assert!(a.store.outbox_reseal(&e.envelope_id, &bytes).unwrap());
    (e.envelope_id, bytes)
}

/// The Mode 3 check comes before a stale envelope is sealed again: a
/// queued Mode 3 task that may no longer be sent is ended for that, and
/// its request is neither sealed again nor pushed. (Its note is gone, so
/// sealing it again first would have dropped it as `undelivered`.)
#[tokio::test]
async fn a_mode3_task_that_may_no_longer_be_sent_is_not_sealed_again() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    let queued = queued_mode3(&mut a, &b);
    let (request, _) = age_request(&a, &queued);
    a.store
        .delete_meta(&format!("{}{request}", crate::store::OUTBOX_NOTE))
        .unwrap();
    // Withdrawn in the file by another writer; this process ran nothing.
    let mut stored = a.dir.load_peer(&b.id()).unwrap().unwrap();
    stored.record.own_device = false;
    a.dir.save_peer(&stored).unwrap();

    let mut relay = Relay {
        pushed: Vec::new(),
        silent: None,
    };
    assert_eq!(a.push_queued(&mut relay).await.unwrap(), 0);
    assert!(relay.pushed.is_empty(), "{:?}", relay.pushed);
    let t = task(&a, &queued);
    assert_eq!(t.reason.as_deref(), Some("mode3_needs_own_device"));
    assert_eq!(t.reason_params["missing"], "this_device");
    assert!(
        queued_methods(&a, &b, &queued).is_empty(),
        "nothing is sent"
    );
    assert!(a.store.meta_prefixed(PUSHING).unwrap().is_empty());
}

/// A stale Mode 3 request is sealed again under its own ID before it is
/// pushed: a push of the fresh copy that gets no answer leaves the marker
/// on that ID, so the request is not taken for never sent.
#[tokio::test]
async fn the_marker_names_a_request_sealed_again() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    let queued = queued_mode3(&mut a, &b);
    let (request, aged) = age_request(&a, &queued);
    let mut relay = Relay {
        pushed: Vec::new(),
        silent: Some(request.clone()),
    };
    assert!(a.push_queued(&mut relay).await.is_err());
    assert!(relay.pushed.contains(&request), "the same ID was pushed");
    let row = a
        .store
        .outbox_pending()
        .unwrap()
        .into_iter()
        .find(|e| e.envelope_id == request)
        .unwrap();
    assert_ne!(row.bytes, aged, "sealed again");
    let env: Value = serde_json::from_slice(&row.bytes).unwrap();
    assert!(!super::super::outbox::sealed_long_ago(
        &env,
        super::super::now_ms()
    ));
    assert!(
        a.store
            .meta(&format!("{PUSHING}{request}"))
            .unwrap()
            .is_some()
    );

    a.unmark_own_device(&b.id()).unwrap();
    let t = task(&a, &queued);
    assert_eq!(t.state, Some(TaskState::Canceled));
    assert_ne!(t.status, DisplayStatus::NotDelivered, "maybe sent");
    assert_eq!(queued_methods(&a, &b, &queued), ["CancelTask"]);
}

/// A confirmation left behind by a clearing that could not remove it
/// goes as soon as the file is read unmarked, so a marked file put back
/// from a backup later is not honoured.
#[test]
fn a_confirmation_left_behind_goes_when_the_file_reads_unmarked() {
    let dir = tempfile::tempdir().unwrap();
    let b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    a.mark_own_device(&b.id()).unwrap();
    let file = dir.path().join("peers").join(format!("{}.json", b.id()));
    let backup = std::fs::read(&file).unwrap();
    // Cleared in the file; the record's removal never happened.
    let mut stored = a.dir.load_peer(&b.id()).unwrap().unwrap();
    stored.record.own_device = false;
    a.dir.save_peer(&stored).unwrap();
    let key = format!("{CONFIRMED}{}", b.id());
    assert!(a.store.meta(&key).unwrap().is_some());

    assert_eq!(a.own_device_standing(&b.id()), OwnDeviceStanding::NotMarked);
    assert!(a.store.meta(&key).unwrap().is_none(), "the record went");

    std::fs::write(&file, backup).unwrap();
    a.reload_peers().unwrap();
    assert!(!a.holds_own_device(&b.id()));
    assert!(!filed(&a, &b.id()).own_device);
}

/// Taking back a request whose push got no answer records, in the same
/// transaction, the cancel and the ending it owes: after a crash right
/// after it (nothing else done), the next pass queues the cancel and ends
/// the task canceled, even while the pair is held again.
#[tokio::test]
async fn a_cancel_owed_when_a_crash_cut_it_short_is_finished_next_time() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    let queued = queued_mode3(&mut a, &b);
    let request = a
        .store
        .outbox_pending()
        .unwrap()
        .into_iter()
        .find(|e| e.local_id.as_deref() == Some(queued.as_str()))
        .unwrap()
        .envelope_id;
    let mut relay = Relay {
        pushed: Vec::new(),
        silent: Some(request.clone()),
    };
    assert!(a.push_queued(&mut relay).await.is_err());
    // The taking back committed, and the process stopped there.
    let owed = format!("{CANCEL_OWED}{queued}");
    let row = json!({
        "why": "mode3_needs_own_device",
        "params": {"missing": "this_device"},
        "request": request,
    });
    assert!(
        a.store
            .outbox_withdraw(&request, &[(owed.clone(), row.to_string())])
            .unwrap()
    );
    assert!(task(&a, &queued).reason.is_none(), "not ended yet");
    assert!(a.holds_own_device(&b.id()));

    // The next pass, on a connection whose sync has read the relay.
    a.outbox.drops_wait = false;
    a.outbox.begin_pass("connection");
    assert_eq!(a.mode3_still_sendable(&queued).unwrap(), Mode3Push::Skip);
    let t = task(&a, &queued);
    assert_eq!(t.state, Some(TaskState::Canceled));
    assert_eq!(t.reason.as_deref(), Some("mode3_needs_own_device"));
    assert_eq!(t.reason_params["missing"], "this_device");
    assert_eq!(queued_methods(&a, &b, &queued), ["CancelTask"]);
    assert!(a.store.meta(&owed).unwrap().is_none());
    assert!(a.store.meta_prefixed(PUSHING).unwrap().is_empty());
    // Done: another pass adds nothing.
    a.end_mode3_unheld().unwrap();
    assert_eq!(queued_methods(&a, &b, &queued), ["CancelTask"]);
}

/// How the scripted relay answers one push.
#[derive(Clone, Copy)]
enum Answer {
    /// No answer (the connection dropped).
    Silent,
    /// Refused with this code.
    Refuse(batonly_relay_client::frames::ErrorCode),
}

/// A relay stand-in that answers by envelope ID first, then in turn,
/// and accepts what neither names.
#[derive(Default)]
struct Scripted {
    pushed: Vec<String>,
    by_id: HashMap<String, Answer>,
    next: std::collections::VecDeque<Answer>,
}

impl Scripted {
    fn then(answers: &[Answer]) -> Self {
        Self {
            next: answers.iter().copied().collect(),
            ..Self::default()
        }
    }
}

impl super::super::Pusher for Scripted {
    #[allow(clippy::unnecessary_literal_bound)] // the trait's signature
    fn url(&self) -> &str {
        ""
    }

    fn push_env(
        &mut self,
        env: &Value,
    ) -> impl std::future::Future<
        Output = std::result::Result<(), batonly_relay_client::client::ClientError>,
    > {
        use batonly_relay_client::client::ClientError;
        let id = env
            .pointer("/h/id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.pushed.push(id.clone());
        let answer = self
            .by_id
            .get(&id)
            .copied()
            .or_else(|| self.next.pop_front());
        std::future::ready(match answer {
            None => Ok(()),
            Some(Answer::Silent) => Err(ClientError::Timeout(std::time::Duration::from_secs(30))),
            Some(Answer::Refuse(code)) => Err(ClientError::Relay {
                code,
                message: String::new(),
                retry_after_ms: None,
            }),
        })
    }
}

/// The request envelope of queued task `local_id`.
fn request_of(a: &Requester, local_id: &str) -> String {
    a.store
        .outbox_pending()
        .unwrap()
        .into_iter()
        .find(|e| e.local_id.as_deref() == Some(local_id))
        .unwrap()
        .envelope_id
}

/// A Mode 3 A whose outbox gives rows up as soon as they qualify (a pass
/// begun on a connection, drops not waiting for a sync), with a queued
/// Mode 3 task to `b`.
fn giving_up(dir: &std::path::Path, b: &mut B) -> (Requester, String) {
    let mut a = a_with_mode3(dir, b, true);
    a.mark_own_device(&b.id()).unwrap();
    a.outbox.drops_wait = false;
    a.outbox.begin_pass("connection");
    let queued = queued_mode3(&mut a, b);
    (a, queued)
}

/// Whether the marker of envelope `request` is there.
fn marked(a: &Requester, request: &str) -> bool {
    a.store
        .meta(&format!("{PUSHING}{request}"))
        .unwrap()
        .is_some()
}

/// Ended as maybe sent, given up for `cause`: canceled with A's own
/// `send_abandoned {cause}` (it notifies, and never reads as the user's
/// cancel), with a cancel by its message ID queued, never as not
/// delivered, and nothing left behind.
fn ended_maybe_sent(a: &Requester, b: &B, queued: &str, request: &str, cause: &str) {
    let t = task(a, queued);
    assert_eq!(t.state, Some(TaskState::Canceled));
    assert_eq!(t.reason.as_deref(), Some("send_abandoned"));
    assert_eq!(t.reason_params.get("cause"), Some(&json!(cause)));
    assert_eq!(t.reason_params.len(), 1, "{:?}", t.reason_params);
    assert_eq!(t.status, DisplayStatus::Canceled);
    assert!(t.wants_attention(), "it notifies");
    let said = &t.timeline.last().unwrap().text;
    assert_eq!(
        Some(said.as_str()),
        crate::model::reason::explain_for("send_abandoned", &t.reason_params)
    );
    assert_ne!(said, "You canceled this task.");
    assert_ne!(t.delivery, DeliveryState::Expired);
    assert_ne!(t.status, DisplayStatus::NotDelivered, "maybe sent");
    assert_eq!(queued_methods(a, b, queued), ["CancelTask"]);
    assert!(
        !a.store
            .outbox_pending()
            .unwrap()
            .iter()
            .any(|e| e.envelope_id == request),
        "not pushed again"
    );
    assert!(!marked(a, request));
    assert!(a.store.meta_prefixed(CANCEL_OWED).unwrap().is_empty());
}

/// A refusal at the relay comes before its de-duplication (clock skew,
/// rate limit): after a push that got no answer, a refused push of the
/// same envelope proves nothing about the first one. The marker stays,
/// and withdrawing the mark later still sends the cancel. With no earlier
/// push, a refusal removes it.
#[tokio::test]
async fn a_refusal_never_clears_the_marker_of_an_unanswered_push() {
    use batonly_relay_client::frames::ErrorCode as Code;
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    let request = request_of(&a, &queued);
    let mut relay = Scripted::then(&[Answer::Silent]);
    assert!(a.push_queued(&mut relay).await.is_err());
    assert!(marked(&a, &request));

    for code in [Code::ClockSkew, Code::RateLimited] {
        let mut relay = Scripted::then(&[Answer::Refuse(code)]);
        assert_eq!(a.push_queued(&mut relay).await.unwrap(), 0);
        assert!(relay.pushed.contains(&request), "{code:?}: pushed again");
        assert!(marked(&a, &request), "{code:?}: the marker stays");
    }
    // Refused for its time, sealed a while ago, and nothing to seal it
    // again from: held, and the marker still stays.
    let e = a
        .store
        .outbox_pending()
        .unwrap()
        .into_iter()
        .find(|e| e.envelope_id == request)
        .unwrap();
    let mut env: Value = serde_json::from_slice(&e.bytes).unwrap();
    env["h"]["ts"] = json!(env["h"]["ts"].as_u64().unwrap() - 5 * 60 * 1000);
    assert!(
        a.store
            .outbox_reseal(&request, &serde_json::to_vec(&env).unwrap())
            .unwrap()
    );
    a.store
        .delete_meta(&format!("{}{request}", crate::store::OUTBOX_NOTE))
        .unwrap();
    let mut relay = Scripted::then(&[Answer::Refuse(Code::ClockSkew)]);
    assert_eq!(a.push_queued(&mut relay).await.unwrap(), 0);
    assert!(relay.pushed.contains(&request));
    assert!(marked(&a, &request), "held: the marker stays");

    a.unmark_own_device(&b.id()).unwrap();
    let t = task(&a, &queued);
    assert_eq!(t.state, Some(TaskState::Canceled));
    assert_ne!(t.status, DisplayStatus::NotDelivered, "maybe sent");
    assert_eq!(queued_methods(&a, &b, &queued), ["CancelTask"]);

    // No earlier push: the refusal proves the relay does not hold it.
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    let request = request_of(&a, &queued);
    let mut relay = Scripted::then(&[Answer::Refuse(Code::RateLimited)]);
    assert_eq!(a.push_queued(&mut relay).await.unwrap(), 0);
    assert!(relay.pushed.contains(&request));
    assert!(!marked(&a, &request));
}

/// A Mode 3 request whose push got no answer, then given up because it
/// waited too long and can't be sealed again: its task ends canceled
/// with a cancel by its message ID, never as not delivered.
#[tokio::test]
async fn a_request_given_up_after_an_unanswered_push_is_canceled() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    let request = request_of(&a, &queued);
    let mut relay = Scripted::then(&[Answer::Silent]);
    assert!(a.push_queued(&mut relay).await.is_err());
    assert!(marked(&a, &request));
    age_request(&a, &queued);
    a.store
        .delete_meta(&format!("{}{request}", crate::store::OUTBOX_NOTE))
        .unwrap();

    let mut relay = Scripted::default();
    assert_eq!(a.push_queued(&mut relay).await.unwrap(), 0);
    assert!(!relay.pushed.contains(&request), "given up, not pushed");
    ended_maybe_sent(&a, &b, &queued, &request, "waited");
}

/// The same for a row whose bytes can't be read.
#[tokio::test]
async fn an_unreadable_request_after_an_unanswered_push_is_canceled() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    let request = request_of(&a, &queued);
    let mut relay = Scripted::then(&[Answer::Silent]);
    assert!(a.push_queued(&mut relay).await.is_err());
    assert!(a.store.outbox_reseal(&request, b"not an envelope").unwrap());

    let mut relay = Scripted::default();
    assert_eq!(a.push_queued(&mut relay).await.unwrap(), 0);
    ended_maybe_sent(&a, &b, &queued, &request, "waited");
}

/// A recipient that refused for too long has every row waiting for it
/// given up: each Mode 3 request with a marker ends canceled, the
/// refused row and the rows after it alike.
#[tokio::test]
async fn rows_given_up_for_a_refusing_recipient_consult_the_marker() {
    use batonly_relay_client::frames::ErrorCode as Code;
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, first) = giving_up(dir.path(), &mut b);
    let first_request = request_of(&a, &first);
    let mut relay = Scripted::then(&[Answer::Silent]);
    assert!(a.push_queued(&mut relay).await.is_err());
    // A second one, after it, whose push got no answer once too.
    let second = queued_mode3(&mut a, &b);
    let second_request = request_of(&a, &second);
    a.store
        .set_meta(&format!("{PUSHING}{second_request}"), "1")
        .unwrap();
    // Refusing for two hours, the latest a minute ago.
    let now = super::super::now_ms();
    a.store
        .set_meta(
            &format!("{}{}", super::super::outbox::REFUSING, b.id()),
            &format!("{},{}", now - 2 * 60 * 60 * 1000, now - 60 * 1000),
        )
        .unwrap();

    let mut relay = Scripted::then(&[Answer::Refuse(Code::NotAllowed)]);
    assert_eq!(a.push_queued(&mut relay).await.unwrap(), 0);
    assert_eq!(relay.pushed, std::slice::from_ref(&first_request));
    ended_maybe_sent(&a, &b, &first, &first_request, "refused");
    ended_maybe_sent(&a, &b, &second, &second_request, "refused");
}

/// A Mode 3 request given up with no marker (never pushed, or every push
/// answered) still ends as not delivered.
#[tokio::test]
async fn a_request_given_up_with_no_marker_is_undelivered() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    let (request, _) = age_request(&a, &queued);
    a.store
        .delete_meta(&format!("{}{request}", crate::store::OUTBOX_NOTE))
        .unwrap();

    let mut relay = Scripted::default();
    assert_eq!(a.push_queued(&mut relay).await.unwrap(), 0);
    assert!(relay.pushed.is_empty());
    let t = task(&a, &queued);
    assert_eq!(t.state, None);
    assert_eq!(t.reason.as_deref(), Some("undelivered"));
    assert_eq!(t.delivery, DeliveryState::Expired);
    assert!(queued_methods(&a, &b, &queued).is_empty());
    assert!(a.store.meta_prefixed(PUSHING).unwrap().is_empty());
}

/// A device being forgotten with more older rows ahead of its `keep` row
/// than one pass takes per device still gets that row pushed in the
/// first pass: the rows that are never pushed to it take no share.
#[tokio::test]
async fn a_retiring_device_gets_its_keep_row_in_the_first_pass() {
    let dir = tempfile::tempdir().unwrap();
    let b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    for _ in 0..20 {
        a.request_cards(&b.id()).unwrap();
    }
    let keep = a.queue(Out::new(&b.id(), "card.list", Map::new())).unwrap();
    a.store
        .set_meta(
            &format!("{}{}", super::super::peers::RETIRE, b.id()),
            &json!({"reason": "peer_unpaired", "by": "self", "keep": keep}).to_string(),
        )
        .unwrap();

    let mut relay = Scripted::default();
    assert_eq!(a.push_queued(&mut relay).await.unwrap(), 1);
    assert_eq!(relay.pushed, [keep]);
}

/// Only the request of a queued Mode 3 task is marked: a cancel the user
/// queued for it while it was still unsent is not, though it names the
/// same task. A marker on such a row (left by an earlier build) does not
/// make giving it up end the task: the request stays queued, for a task
/// that is not canceled.
#[tokio::test]
async fn only_the_request_is_marked_and_a_cancel_row_given_up_ends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    let request = request_of(&a, &queued);
    a.cancel_task(&queued).unwrap();
    let cancel = a
        .store
        .outbox_pending()
        .unwrap()
        .into_iter()
        .find(|e| e.local_id.as_deref() == Some(queued.as_str()) && e.envelope_id != request)
        .unwrap();
    // The request is answered; the cancel's push gets none.
    let mut relay = Scripted::default();
    relay
        .by_id
        .insert(cancel.envelope_id.clone(), Answer::Silent);
    assert!(a.push_queued(&mut relay).await.is_err());
    assert_eq!(relay.pushed, [request.clone(), cancel.envelope_id.clone()]);
    assert!(
        !marked(&a, &cancel.envelope_id),
        "only the request is marked"
    );

    // A marker on a cancel row given up alone.
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    let request = request_of(&a, &queued);
    a.cancel_task(&queued).unwrap();
    let cancel = a
        .store
        .outbox_pending()
        .unwrap()
        .into_iter()
        .find(|e| e.local_id.as_deref() == Some(queued.as_str()) && e.envelope_id != request)
        .unwrap();
    a.store
        .set_meta(&format!("{PUSHING}{}", cancel.envelope_id), "1")
        .unwrap();
    a.drop_row(
        &cancel,
        "a2a.request",
        "a test",
        super::super::outbox::Cause::Waited,
    )
    .unwrap();
    let t = task(&a, &queued);
    assert_eq!((t.state, t.reason.as_deref()), (None, None), "not ended");
    assert_eq!(t.delivery, DeliveryState::Sending);
    assert_eq!(queued_methods(&a, &b, &queued), ["SendMessage"]);
    assert!(a.store.meta_prefixed(PUSHING).unwrap().is_empty());
    assert!(a.store.meta_prefixed(CANCEL_OWED).unwrap().is_empty());
}

/// A re-verification reveal the relay refuses ends its session, which may
/// change how the pair stands: nothing more goes to that device in the
/// pass, a Mode 3 request queued after it included (its check at the
/// start of the pass may be stale). The next pass sends it.
#[tokio::test]
async fn a_refused_reveal_holds_the_rest_for_its_device() {
    use batonly_relay_client::frames::ErrorCode as Code;
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    let reveal = a.queue(Out::new(&b.id(), "card.list", Map::new())).unwrap();
    a.watch_as_reveal(&reveal, &b.id());
    let queued = queued_mode3(&mut a, &b);
    let request = request_of(&a, &queued);

    let mut relay = Scripted::default();
    relay
        .by_id
        .insert(reveal.clone(), Answer::Refuse(Code::NotAllowed));
    assert_eq!(a.push_queued(&mut relay).await.unwrap(), 0);
    assert_eq!(relay.pushed, std::slice::from_ref(&reveal));
    assert_eq!(task(&a, &queued).delivery, DeliveryState::Sending);
    assert!(!marked(&a, &request));

    let mut relay = Scripted::default();
    assert!(a.push_queued(&mut relay).await.unwrap() >= 1);
    assert!(relay.pushed.contains(&request));
    assert_eq!(task(&a, &queued).delivery, DeliveryState::Queued);
}

/// A Mode 3 request refused for its time (sealed a while ago) is sealed
/// again and pushed again within the same call: a second push that gets
/// no answer leaves the marker, although the refusal before it removed
/// it.
#[tokio::test]
async fn a_second_push_after_sealing_again_that_gets_no_answer_keeps_the_marker() {
    use batonly_relay_client::frames::ErrorCode as Code;
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    let request = request_of(&a, &queued);
    let e = a
        .store
        .outbox_pending()
        .unwrap()
        .into_iter()
        .find(|e| e.envelope_id == request)
        .unwrap();
    let mut env: Value = serde_json::from_slice(&e.bytes).unwrap();
    env["h"]["ts"] = json!(env["h"]["ts"].as_u64().unwrap() - 5 * 60 * 1000);
    let aged = serde_json::to_vec(&env).unwrap();
    assert!(a.store.outbox_reseal(&request, &aged).unwrap());

    let mut relay = Scripted::then(&[Answer::Refuse(Code::ClockSkew), Answer::Silent]);
    assert!(a.push_queued(&mut relay).await.is_err());
    assert_eq!(relay.pushed, [request.clone(), request.clone()]);
    let row = a
        .store
        .outbox_pending()
        .unwrap()
        .into_iter()
        .find(|e| e.envelope_id == request)
        .unwrap();
    assert_ne!(row.bytes, aged, "sealed again");
    assert!(marked(&a, &request), "the second push got no answer");
}

/// Queued Mode 3 task `queued` given up after a push with no answer, cut
/// short after its first step (as `give_up_maybe_sent` writes it): its
/// request withdrawn with the cancel it owes, the task not ended yet.
/// Returns the request's envelope ID.
async fn give_up_cut_short(a: &mut Requester, queued: &str) -> String {
    let request = request_of(a, queued);
    let mut relay = Scripted::then(&[Answer::Silent]);
    assert!(a.push_queued(&mut relay).await.is_err());
    assert!(marked(a, &request));
    let owed = json!({
        "why": "send_abandoned",
        "params": {"cause": "waited"},
        "request": request,
    });
    assert!(
        a.store
            .outbox_withdraw(
                &request,
                &[(format!("{CANCEL_OWED}{queued}"), owed.to_string())]
            )
            .unwrap()
    );
    assert!(task(a, queued).reason.is_none(), "not ended yet");
    request
}

/// Giving up a request after a push with no answer withdraws it with the
/// cancel it owes in one transaction, and no row about the task is left
/// after that. A crash right after it (nothing else done) is finished
/// when the requester opens again; a failure that stopped it short
/// without a crash, by the next pass over the outbox. Either way the task
/// ends canceled with `send_abandoned {cause}`, and a cancel by its
/// message ID is sent.
#[tokio::test]
async fn a_give_up_cut_short_is_finished_through_the_cancel_it_owes() {
    // A crash, then a restart.
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    let request = give_up_cut_short(&mut a, &queued).await;
    drop(a);
    let mut a = Requester::open(dir.path()).unwrap();
    // Not before a sync on the new connection has read the relay.
    assert_eq!(task(&a, &queued).reason, None, "waits for the sync");
    a.outbox.drops_wait = false;
    a.outbox.begin_pass("connection");
    a.end_mode3_unheld().unwrap();
    ended_maybe_sent(&a, &b, &queued, &request, "waited");
    let mut relay = Scripted::default();
    a.push_queued(&mut relay).await.unwrap();
    assert!(!relay.pushed.contains(&request), "not pushed again");
    assert!(
        queued_methods(&a, &b, &queued).is_empty(),
        "the cancel went"
    );
    assert_eq!(task(&a, &queued).reason.as_deref(), Some("send_abandoned"));

    // No crash: the next pass, with no row about the task left.
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    let request = give_up_cut_short(&mut a, &queued).await;
    assert!(queued_methods(&a, &b, &queued).is_empty());
    // The cancel's own push gets no answer, so it is still to be seen.
    let mut relay = Scripted::then(&[Answer::Silent]);
    assert!(a.push_queued(&mut relay).await.is_err());
    assert!(!relay.pushed.contains(&request), "not pushed again");
    ended_maybe_sent(&a, &b, &queued, &request, "waited");
    // Done: another pass adds nothing.
    let mut relay = Scripted::default();
    a.push_queued(&mut relay).await.unwrap();
    assert!(queued_methods(&a, &b, &queued).is_empty());
    assert_eq!(task(&a, &queued).reason.as_deref(), Some("send_abandoned"));
}

/// A resubmission given up after a push with no answer: B may hold that
/// attempt, so its predecessor stays resubmitted and is not offered
/// again, and the canceled attempt is not one to resubmit either.
#[tokio::test]
async fn a_resubmission_given_up_maybe_sent_leaves_its_predecessor_resubmitted() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    let mut old = crate::requester::tests::view();
    old.local_id = "old".into();
    old.agent_key = format!("{}/research", b.id());
    old.task_id = Some("b-old".into());
    old.mode = 3;
    old.delivery = DeliveryState::Acked;
    old.state = Some(TaskState::Failed);
    old.resubmittable = Some(true);
    old.resubmitted = true;
    old.touch();
    a.store.put_task(&old).unwrap();
    let mut t = task(&a, &queued);
    t.resubmit_of = Some("old".into());
    t.touch();
    a.store.put_task(&t).unwrap();
    assert_eq!(a.newer_attempts(&old).unwrap().len(), 1);
    assert!(!Requester::may_resubmit(
        &old,
        &a.newer_attempts(&old).unwrap()
    ));

    let request = request_of(&a, &queued);
    let mut relay = Scripted::then(&[Answer::Silent]);
    assert!(a.push_queued(&mut relay).await.is_err());
    assert!(a.store.outbox_reseal(&request, b"not an envelope").unwrap());
    let mut relay = Scripted::default();
    a.push_queued(&mut relay).await.unwrap();
    ended_maybe_sent(&a, &b, &queued, &request, "waited");

    let old = task(&a, "old");
    assert!(old.resubmitted, "still shown as resubmitted");
    let newer = a.newer_attempts(&old).unwrap();
    assert_eq!(newer.len(), 1);
    assert!(!Requester::may_resubmit(&old, &newer), "not offered again");
    assert!(!Requester::may_resubmit(&newer[0], &[]));
}

/// A task record that cannot be decoded may be an attempt of this tree, so
/// the key budget does not count past it: it refuses instead (#811).
#[tokio::test]
async fn an_undecodable_task_record_stops_the_tree_count() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (a, _queued) = giving_up(dir.path(), &mut b);
    let mut old = crate::requester::tests::view();
    old.local_id = "old".into();
    old.touch();
    a.store.put_task(&old).unwrap();
    assert!(a.newer_attempts(&old).is_ok());
    a.store
        .lock_for_tests()
        .execute(
            "INSERT INTO tasks (local_id, version, terminal, created_at, view) \
             VALUES ('unreadable', 1, 0, ?1, '{\"old\":1}')",
            [old.created_at.as_str()],
        )
        .unwrap();
    assert!(a.newer_attempts(&old).is_err());
}

/// A queued Mode 3 task that may not be sent and could not be ended
/// (held): `n` more rows about it, after its request.
fn held_mode3(a: &mut Requester, b: &B, n: usize) -> String {
    let queued = queued_mode3(a, b);
    let request = request_of(a, &queued);
    // Its request can't be taken back: not found as its request.
    a.store.delete_meta(&format!("{ENV}{request}")).unwrap();
    let to = b.id();
    for _ in 0..n {
        let mut o = Out::new(&to, "card.list", Map::new());
        o.local_id = Some(&queued);
        a.queue(o).unwrap();
    }
    let mut stored = a.dir.load_peer(&b.id()).unwrap().unwrap();
    stored.record.own_device = false;
    a.dir.save_peer(&stored).unwrap();
    queued
}

/// The rows of a held Mode 3 task take no share of a pass: a row queued
/// after twenty of them is pushed in the first pass.
#[tokio::test]
async fn a_held_mode3_task_takes_no_share_of_a_pass() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    let queued = held_mode3(&mut a, &b, 20);
    let after = a.queue(Out::new(&b.id(), "card.list", Map::new())).unwrap();

    let mut relay = Scripted::default();
    assert_eq!(a.push_queued(&mut relay).await.unwrap(), 1);
    assert_eq!(relay.pushed, [after]);
    let t = task(&a, &queued);
    assert_eq!(
        (t.state, t.delivery),
        (None, DeliveryState::Sending),
        "held"
    );
}

/// The rows of a held Mode 3 task do not count toward the cut-off of
/// what waits for a refusing recipient: one refusal with 500 of them
/// waiting drops nothing.
#[tokio::test]
async fn a_held_mode3_task_does_not_count_toward_the_cut_off() {
    use batonly_relay_client::frames::ErrorCode as Code;
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    a.outbox.drops_wait = false;
    a.outbox.begin_pass("connection");
    let first = a.queue(Out::new(&b.id(), "card.list", Map::new())).unwrap();
    let queued = held_mode3(&mut a, &b, super::super::outbox::WAITING_LIMIT);
    let before = a.store.outbox_pending().unwrap().len();

    let mut relay = Scripted::default();
    relay
        .by_id
        .insert(first.clone(), Answer::Refuse(Code::NotAllowed));
    assert_eq!(a.push_queued(&mut relay).await.unwrap(), 0);
    assert_eq!(relay.pushed, [first]);
    assert_eq!(
        a.store.outbox_pending().unwrap().len(),
        before,
        "none dropped"
    );
    let t = task(&a, &queued);
    assert_eq!(
        (t.state, t.delivery),
        (None, DeliveryState::Sending),
        "held"
    );
}

/// This device's own key rotation (#220) to `b`, recorded as far as
/// promotion: its pending key made and marked sent, the rotation queued
/// for `b` and accepted by the relay. Stored.
fn ready_to_promote(a: &Requester, b: &B) -> super::super::own_rotation::Stored {
    use batonly_core::pairing::own_rotation::{PeerPin, RotationEvent};
    let ks = a.dir.key_store().unwrap();
    let at = now().plus_seconds(1);
    batonly_core::crypto::DeviceIdentity::begin_rotation(&ks, at, at).unwrap();
    let mut st = super::super::own_rotation::Stored::for_test(&a.device_id(), &ks);
    let pins = [PeerPin::readable(b.id())];
    st.rotation
        .record(RotationEvent::Registered, &pins)
        .unwrap();
    st.rotation
        .record(RotationEvent::Allowed(b.id()), &pins)
        .unwrap();
    st.rotation.mark_sent(&ks).unwrap();
    st.rotation
        .record(RotationEvent::Queued(b.id()), &pins)
        .unwrap();
    st.rotation
        .record(RotationEvent::Accepted(b.id()), &pins)
        .unwrap();
    a.save_rotation(&st).unwrap();
    st
}

/// The cancel queued for `queued`'s request, sealed by this device's
/// current (new) identity.
fn cancel_sealed_by_new_key(a: &Requester, queued: &str) {
    let me = a.device_id();
    let rows: Vec<_> = a
        .store
        .outbox_pending()
        .unwrap()
        .into_iter()
        .filter(|e| e.local_id.as_deref() == Some(queued))
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let from = serde_json::from_slice::<Value>(&rows[0].bytes).unwrap()["h"]["from"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(from, me.as_str(), "sealed by the new key");
}

/// At the promotion of this device's own key rotation, a queued Mode 3
/// request a push of which got no answer (it may be at the relay, and B
/// may hold it) is given up as maybe sent: canceled with `send_abandoned`
/// and cause `rotated`, with a cancel by its message ID, sealed by the new
/// key (B acts on it only once it took that key); never `undelivered`.
/// Its task is not ended a second time as `peer_key_rotated`.
#[tokio::test]
async fn a_rotation_gives_up_a_mode3_request_that_may_have_been_sent() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    let old = a.device_id();
    let request = request_of(&a, &queued);
    a.store
        .set_meta(&format!("{PUSHING}{request}"), "1")
        .unwrap();
    let mut st = ready_to_promote(&a, &b);
    a.outbox.drops_wait = true;
    assert!(a.promote_own_key(&mut st).unwrap());
    assert_ne!(a.device_id(), old);
    ended_maybe_sent(&a, &b, &queued, &request, "rotated");
    cancel_sealed_by_new_key(&a, &queued);
    assert_eq!(
        task(&a, &queued).timeline.last().map(|l| l.text.as_str()),
        Some(crate::model::reason::SEND_ABANDONED_ROTATED)
    );
}

/// A kill after the key store promoted and before the rows were dropped:
/// the next open finishes it with the pins loaded, so the cancel the
/// Mode 3 request owes is queued (sealed by the new key), as without the
/// kill.
#[tokio::test]
async fn a_promotion_finished_at_open_still_queues_the_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    let old = a.device_id();
    let request = request_of(&a, &queued);
    a.store
        .set_meta(&format!("{PUSHING}{request}"), "1")
        .unwrap();
    let mut st = ready_to_promote(&a, &b);
    super::super::own_rotation::crash::at("promoted");
    assert!(a.promote_own_key(&mut st).is_err());
    drop(a);
    let a = Requester::open(dir.path()).unwrap();
    assert_ne!(a.device_id(), old);
    ended_maybe_sent(&a, &b, &queued, &request, "rotated");
    cancel_sealed_by_new_key(&a, &queued);
}

/// At the promotion, a queued Mode 3 request never pushed ends
/// `undelivered` with cause `rotated`: B never saw it.
#[tokio::test]
async fn a_rotation_drops_a_mode3_request_never_pushed_as_undelivered() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    let request = request_of(&a, &queued);
    let mut st = ready_to_promote(&a, &b);
    a.outbox.drops_wait = true;
    assert!(a.promote_own_key(&mut st).unwrap());
    let t = task(&a, &queued);
    assert_eq!(t.delivery, DeliveryState::Expired);
    assert_eq!(t.reason.as_deref(), Some(crate::model::reason::UNDELIVERED));
    assert_eq!(t.reason_params.get("cause"), Some(&json!("rotated")));
    assert!(queued_methods(&a, &b, &queued).is_empty(), "no cancel");
    assert!(
        !a.store
            .outbox_pending()
            .unwrap()
            .iter()
            .any(|e| e.envelope_id == request)
    );
}

/// A task queued after the switch to the new key (sealed by it) is not
/// ended when a promotion that a kill cut short is finished later: only
/// what the old key had queued, and the tasks it sent, end.
#[tokio::test]
async fn a_task_queued_after_the_switch_is_not_ended_by_the_rotation() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    let mut st = ready_to_promote(&a, &b);
    super::super::own_rotation::crash::at("dropped");
    assert!(a.promote_own_key(&mut st).is_err());
    let mut t = crate::requester::tests::view();
    t.local_id = "n".into();
    t.agent_key = format!("{}/research", b.id());
    t.delivery = DeliveryState::Sending;
    t.touch();
    a.a2a(
        &b.id(),
        "SendMessage",
        json!({"message": {"messageId": "n"}}),
        None,
        "n",
        Some(&t),
    )
    .unwrap();
    a.rotation_on_open();
    assert!(
        a.own_rotation_state()
            .unwrap()
            .unwrap()
            .promoted_ms
            .is_some()
    );
    let t = task(&a, "n");
    assert!(t.state.is_none(), "{:?}", t.state);
    assert_eq!(t.delivery, DeliveryState::Sending);
    assert!(
        a.store
            .outbox_pending()
            .unwrap()
            .iter()
            .any(|e| e.local_id.as_deref() == Some("n")),
        "still to be sent"
    );
}

/// A row the new key sealed for a task B already holds (here a `GetTask`
/// queued after the switch, before the promotion was recorded) does not
/// keep that task open: it still ends `peer_key_rotated`.
#[tokio::test]
async fn a_new_key_row_for_a_delivered_task_does_not_keep_it_open() {
    let dir = tempfile::tempdir().unwrap();
    let b = B::new();
    let mut a = a_paired_with(dir.path(), &b);
    let mut st = ready_to_promote(&a, &b);
    super::super::own_rotation::crash::at("dropped");
    assert!(a.promote_own_key(&mut st).is_err());
    a.a2a(&b.id(), "GetTask", json!({"id": "t1"}), None, "l", None)
        .unwrap();
    a.rotation_on_open();
    let t = task(&a, "l");
    assert_eq!(t.state, Some(TaskState::Canceled));
    assert_eq!(
        t.reason.as_deref(),
        Some(crate::model::reason::PEER_KEY_ROTATED)
    );
}

/// #641 item 1. A cancel owed by a request given up maybe sent is not sent
/// to a device being forgotten: nothing goes to it but its own
/// `pair.remove`, and the task ends `peer_unpaired` with the owed row
/// just going (the rule `finish_owed_cancels` documents).
#[tokio::test]
async fn an_owed_cancel_to_a_device_being_forgotten_is_not_sent() {
    // Being forgotten, not finished: the owed row is left alone, no cancel.
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    let request = give_up_cut_short(&mut a, &queued).await;
    a.store
        .set_meta(
            &format!("{}{}", super::super::peers::RETIRE, b.id()),
            &json!({"reason": "peer_unpaired", "by": "self"}).to_string(),
        )
        .unwrap();
    let mut relay = Scripted::default();
    a.push_queued(&mut relay).await.unwrap();
    assert!(relay.pushed.is_empty(), "nothing goes to it");
    let t = task(&a, &queued);
    assert_eq!((t.state, t.reason.as_deref()), (None, None), "not ended");
    assert!(queued_methods(&a, &b, &queued).is_empty(), "no cancel");
    assert!(
        a.store
            .meta(&format!("{CANCEL_OWED}{queued}"))
            .unwrap()
            .is_some()
    );
    // Forgetting finishes: the task ends with the unpairing's reason, and
    // the next pass only removes the owed row.
    a.finish_retirements().unwrap();
    let t = task(&a, &queued);
    assert_eq!(t.state, Some(TaskState::Canceled));
    assert_eq!(t.reason.as_deref(), Some("peer_unpaired"));
    let mut relay = Scripted::default();
    a.push_queued(&mut relay).await.unwrap();
    assert!(!relay.pushed.contains(&request));
    assert!(queued_methods(&a, &b, &queued).is_empty(), "never a cancel");
    assert!(a.store.meta_prefixed(CANCEL_OWED).unwrap().is_empty());
    assert!(a.store.meta_prefixed(PUSHING).unwrap().is_empty());
    assert_eq!(task(&a, &queued).reason.as_deref(), Some("peer_unpaired"));
}

/// #641 item 2. A request given up after a push with no answer, while the
/// user's own cancel of the task waits in the outbox: the user canceled
/// it, so it ends `canceled_by_requester` (not "couldn't be sent in
/// time", and no notice), and only that one cancel goes.
#[tokio::test]
async fn a_give_up_after_the_users_cancel_ends_as_the_users_cancel_with_one_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    let request = request_of(&a, &queued);
    let mut relay = Scripted::then(&[Answer::Silent]);
    assert!(a.push_queued(&mut relay).await.is_err());
    assert!(marked(&a, &request));
    age_request(&a, &queued);
    a.store
        .delete_meta(&format!("{}{request}", crate::store::OUTBOX_NOTE))
        .unwrap();
    // The user cancels the task still unsent.
    a.cancel_task(&queued).unwrap();
    let waiting = |a: &Requester| {
        a.store
            .outbox_pending()
            .unwrap()
            .iter()
            .filter(|e| e.local_id.as_deref() == Some(queued.as_str()))
            .count()
    };
    assert_eq!(waiting(&a), 2, "the request and the cancel");
    let cancel = a
        .store
        .outbox_pending()
        .unwrap()
        .into_iter()
        .find(|e| e.local_id.as_deref() == Some(queued.as_str()) && e.envelope_id != request)
        .unwrap()
        .envelope_id;

    // The pass gives the request up; the cancel's push gets no answer, so
    // it is still to be seen.
    let mut relay = Scripted::default();
    relay.by_id.insert(cancel, Answer::Silent);
    assert!(a.push_queued(&mut relay).await.is_err());
    assert!(!relay.pushed.contains(&request), "given up, not pushed");
    let t = task(&a, &queued);
    assert_eq!(t.state, Some(TaskState::Canceled));
    assert_eq!(t.reason.as_deref(), Some("canceled_by_requester"));
    assert!(t.reason_params.is_empty());
    assert_eq!(t.status, DisplayStatus::Canceled);
    assert!(
        !t.wants_attention(),
        "the user's own cancel does not notify"
    );
    assert_eq!(t.timeline.last().unwrap().text, "You canceled this task.");
    assert_eq!(
        queued_methods(&a, &b, &queued),
        ["CancelTask"],
        "one cancel"
    );
    assert!(a.store.meta_prefixed(CANCEL_OWED).unwrap().is_empty());
    assert!(!marked(&a, &request));
}

/// #641 item 3. A cut-short retry (the cancel queued, the ending not
/// done) queues no other cancel on the next pass.
#[tokio::test]
async fn a_retry_of_a_cut_short_give_up_does_not_queue_another_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    give_up_cut_short(&mut a, &queued).await;
    // What the earlier try did before the ending failed.
    a.cancel_task(&queued).unwrap();
    assert_eq!(queued_methods(&a, &b, &queued), ["CancelTask"]);

    assert_eq!(a.mode3_still_sendable(&queued).unwrap(), Mode3Push::Skip);
    assert_eq!(queued_methods(&a, &b, &queued), ["CancelTask"], "still one");
    let t = task(&a, &queued);
    assert_eq!(t.reason.as_deref(), Some("send_abandoned"));
    assert!(a.store.meta_prefixed(CANCEL_OWED).unwrap().is_empty());
}

/// #641 item 4. A cancel owed after a crash is not finished on a new
/// connection before a sync has read what waits at the relay (B may have
/// answered); it is, once the sync is done.
#[tokio::test]
async fn an_owed_cancel_waits_for_the_first_sync_of_the_connection() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    give_up_cut_short(&mut a, &queued).await;
    a.outbox.drops_wait = true;
    a.outbox.begin_pass("c1");
    let mut relay = Scripted::default();
    a.push_queued(&mut relay).await.unwrap();
    let t = task(&a, &queued);
    assert_eq!((t.state, t.reason.as_deref()), (None, None), "not ended");
    assert!(queued_methods(&a, &b, &queued).is_empty(), "no cancel yet");
    assert!(
        a.store
            .meta(&format!("{CANCEL_OWED}{queued}"))
            .unwrap()
            .is_some()
    );

    // The sync read what waited: a pass is due, and finishes it.
    assert!(a.outbox.caught_up("c1"), "a pass is due at once");
    a.outbox.begin_pass("c1");
    let mut relay = Scripted::default();
    a.push_queued(&mut relay).await.unwrap();
    assert_eq!(task(&a, &queued).reason.as_deref(), Some("send_abandoned"));
    assert!(a.store.meta_prefixed(CANCEL_OWED).unwrap().is_empty());
}

/// #641 item 5. A cancel that can't be queued leaves the task, and what
/// is owed, as they are (the words would say B was told); the next pass
/// that can queue it ends the task.
#[tokio::test]
async fn a_cancel_that_cant_be_queued_keeps_the_task_open_and_the_debt() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    give_up_cut_short(&mut a, &queued).await;
    // Nothing can be sealed to B now.
    a.peers.remove(&b.id());
    assert!(
        a.cancel_task(&queued).is_err(),
        "the cancel can't be queued"
    );
    assert_eq!(a.mode3_still_sendable(&queued).unwrap(), Mode3Push::Skip);
    let t = task(&a, &queued);
    assert_eq!((t.state, t.reason.as_deref()), (None, None), "not ended");
    assert!(
        a.store
            .meta(&format!("{CANCEL_OWED}{queued}"))
            .unwrap()
            .is_some()
    );
    assert!(!a.store.meta_prefixed(PUSHING).unwrap().is_empty());

    a.reload_peers().unwrap();
    assert_eq!(a.mode3_still_sendable(&queued).unwrap(), Mode3Push::Skip);
    let t = task(&a, &queued);
    assert_eq!(t.state, Some(TaskState::Canceled));
    assert_eq!(t.reason.as_deref(), Some("send_abandoned"));
    assert_eq!(queued_methods(&a, &b, &queued), ["CancelTask"]);
    assert!(a.store.meta_prefixed(CANCEL_OWED).unwrap().is_empty());
}

/// #641 item 6. An owed row whose task is gone or ended already only goes,
/// with the marker it names, and the task is left as it is; so is one
/// whose task B has answered for since (B has the request: nothing is
/// owed, and a lingering row would hold the task out of a key rotation's
/// ending).
#[test]
fn an_owed_row_for_a_task_that_is_gone_ended_or_answered_only_goes() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    let owe = |a: &Requester, local_id: &str, request: &str| {
        a.store
            .write_meta(
                &[
                    (
                        format!("{CANCEL_OWED}{local_id}"),
                        json!({"why": "send_abandoned", "params": {"cause": "waited"}, "request": request})
                            .to_string(),
                    ),
                    (format!("{PUSHING}{request}"), "1".to_owned()),
                ],
                &[],
            )
            .unwrap();
    };
    // Gone.
    owe(&a, "ghost", "r-ghost");
    // Ended already.
    open_mode3(&a, &b, "ended");
    let mut t = task(&a, "ended");
    t.state = Some(TaskState::Completed);
    t.touch();
    a.store.put_task(&t).unwrap();
    owe(&a, "ended", "r-ended");
    // Answered by B.
    open_mode3(&a, &b, "answered");
    owe(&a, "answered", "r-answered");
    let before = task(&a, "answered");
    // The relay accepted the request, B has not answered: nothing finishes
    // it here, and its row stays as it was.
    let mut t = crate::requester::tests::view();
    t.local_id = "accepted".into();
    t.agent_key = format!("{}/research", b.id());
    t.agent_name = "research".into();
    t.mode = 3;
    t.delivery = DeliveryState::Queued;
    t.touch();
    a.store.put_task(&t).unwrap();
    owe(&a, "accepted", "r-accepted");

    a.finish_owed_cancels().unwrap();
    assert_eq!(
        a.store
            .meta_prefixed(CANCEL_OWED)
            .unwrap()
            .into_iter()
            .map(|(k, _)| k)
            .collect::<Vec<_>>(),
        [format!("{CANCEL_OWED}accepted")],
        "only the accepted one's row stays"
    );
    a.store
        .write_meta(
            &[],
            &[
                format!("{CANCEL_OWED}accepted"),
                format!("{PUSHING}r-accepted"),
            ],
        )
        .unwrap();
    assert!(a.store.meta_prefixed(PUSHING).unwrap().is_empty());
    assert_eq!(task(&a, "ended").state, Some(TaskState::Completed));
    let after = task(&a, "answered");
    assert_eq!((after.state, &after.reason), (before.state, &before.reason));
    assert!(queued_methods(&a, &b, "answered").is_empty(), "no cancel");
}

/// #680 review, must-fix. A recipient that refused for too long has every
/// row waiting for it dropped in one sweep. The give-up of the request
/// relied on the user's own cancel queued for the task; the sweep then
/// drops that cancel too: it is queued again, so a cancel by the message
/// ID is still there, and the task says it is the user's cancel.
#[tokio::test]
async fn a_user_cancel_dropped_by_the_refusal_sweep_is_queued_again() {
    use batonly_relay_client::frames::ErrorCode as Code;
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    let request = request_of(&a, &queued);
    let mut relay = Scripted::then(&[Answer::Silent]);
    assert!(a.push_queued(&mut relay).await.is_err());
    assert!(marked(&a, &request));
    a.cancel_task(&queued).unwrap();
    // Refusing for two hours, the latest a minute ago.
    let now = super::super::now_ms();
    a.store
        .set_meta(
            &format!("{}{}", super::super::outbox::REFUSING, b.id()),
            &format!("{},{}", now - 2 * 60 * 60 * 1000, now - 60 * 1000),
        )
        .unwrap();

    let mut relay = Scripted::then(&[Answer::Refuse(Code::NotAllowed)]);
    assert_eq!(a.push_queued(&mut relay).await.unwrap(), 0);
    let t = task(&a, &queued);
    assert_eq!(t.state, Some(TaskState::Canceled));
    assert_eq!(t.reason.as_deref(), Some("canceled_by_requester"));
    assert_eq!(queued_methods(&a, &b, &queued), ["CancelTask"], "not lost");
    assert!(
        !a.store
            .outbox_pending()
            .unwrap()
            .iter()
            .any(|e| e.envelope_id == request)
    );
    assert!(a.outbox.relied_cancels.is_empty());
}

/// #680 review, nit 2. A connection does not inherit the previous
/// connection's catch-up: before its own sync, nothing is given up, even
/// in what runs before its first pass (`sync_with` finishing an unpairing).
#[test]
fn a_new_connection_does_not_inherit_the_previous_catch_up() {
    let mut o = crate::requester::outbox::OutboxState::default();
    o.drops_wait = true;
    o.caught_up("c1");
    o.begin_pass("c1");
    assert!(o.may_drop());
    o.new_connection("c2");
    assert!(!o.may_drop(), "c2 has not synced");
    o.caught_up("c2");
    o.new_connection("c2");
    assert!(o.may_drop());
}

/// #641 item 5, #680 review. A cancel that can't be queued is logged once
/// per task, not on every pass; the task stays open, the user can cancel
/// it again, and it holds nothing: unpairing and a peer's key rotation
/// end it, an own key rotation goes through.
#[tokio::test]
async fn an_unqueueable_cancel_is_logged_once_stays_repeatable_and_holds_nothing() {
    // Once, and repeatable by the user.
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    give_up_cut_short(&mut a, &queued).await;
    a.peers.remove(&b.id());
    for _ in 0..3 {
        assert_eq!(a.mode3_still_sendable(&queued).unwrap(), Mode3Push::Skip);
    }
    assert_eq!(a.outbox.owed_stuck_logged.len(), 1, "said once");
    let t = task(&a, &queued);
    assert!(t.can_cancel(), "the cancel is still offered");
    assert!(a.cancel_task(&queued).is_err(), "can't be queued now");
    a.reload_peers().unwrap();
    a.cancel_task(&queued).unwrap();
    assert_eq!(queued_methods(&a, &b, &queued), ["CancelTask"]);

    // Unpairing ends it.
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    give_up_cut_short(&mut a, &queued).await;
    a.peers.remove(&b.id());
    assert_eq!(a.mode3_still_sendable(&queued).unwrap(), Mode3Push::Skip);
    a.reload_peers().unwrap();
    a.unpair(&b.id()).unwrap();
    assert_eq!(task(&a, &queued).reason.as_deref(), Some("peer_unpaired"));

    // The peer's key rotation ends it.
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    give_up_cut_short(&mut a, &queued).await;
    a.peers.remove(&b.id());
    assert_eq!(a.mode3_still_sendable(&queued).unwrap(), Mode3Push::Skip);
    a.reload_peers().unwrap();
    rotate_to(&mut a, &mut b, &B::new());
    assert_eq!(
        task(&a, &queued).reason.as_deref(),
        Some("peer_key_rotated")
    );

    // This device's own key rotation is not held up by it.
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    give_up_cut_short(&mut a, &queued).await;
    a.peers.remove(&b.id());
    assert_eq!(a.mode3_still_sendable(&queued).unwrap(), Mode3Push::Skip);
    a.reload_peers().unwrap();
    let mut st = ready_to_promote(&a, &b);
    a.promote_own_key(&mut st).unwrap();
    // It leaves the held task open, as it holds nothing and is held by
    // nothing.
    assert_eq!(task(&a, &queued).state, None);

    // An unusable key: nothing can be sealed to it, so no cancel and no
    // `pair.remove`; unpairing ends the task locally all the same.
    let dir = tempfile::tempdir().unwrap();
    let b = B::with_enc_pk(&[0; 32]);
    let mut a = a_paired_with(dir.path(), &b);
    let mut t = crate::requester::tests::view();
    t.local_id = "u1".into();
    t.agent_key = format!("{}/research", b.id());
    t.agent_name = "research".into();
    t.mode = 3;
    t.delivery = DeliveryState::Sending;
    t.touch();
    a.store.put_task(&t).unwrap();
    a.store
        .set_meta(
            &format!("{CANCEL_OWED}u1"),
            &json!({"why": "send_abandoned", "params": {"cause": "waited"}, "request": "r"})
                .to_string(),
        )
        .unwrap();
    assert!(task(&a, "u1").can_cancel(), "offered");
    assert!(a.cancel_task("u1").is_err(), "but can't be queued");
    assert_eq!(a.mode3_still_sendable("u1").unwrap(), Mode3Push::Skip);
    assert_eq!(task(&a, "u1").state, None, "left open");
    a.unpair(&b.id()).unwrap();
    let t = task(&a, "u1");
    assert_eq!(t.state, Some(TaskState::Canceled));
    assert_eq!(t.reason.as_deref(), Some("peer_unpaired"));
    assert!(a.store.outbox_pending().unwrap().is_empty(), "nothing sent");
    a.finish_owed_cancels().unwrap();
    assert!(a.store.meta_prefixed(CANCEL_OWED).unwrap().is_empty());
}

/// #680, batonly1's exception. B's answer to a request A had given up does
/// not bring back a task whose own-device mark was withdrawn: it is
/// canceled by its task ID and ends `mode3_needs_own_device`. While the
/// pair is still held, it goes on as B's.
#[test]
fn bs_answer_to_a_given_up_request_resurrects_it_only_while_the_pair_is_held() {
    let owe = |a: &Requester, local_id: &str| {
        a.store
            .write_meta(
                &[(
                    format!("{CANCEL_OWED}{local_id}"),
                    json!({"why": "send_abandoned", "params": {"cause": "waited"}, "request": "r"})
                        .to_string(),
                )],
                &[],
            )
            .unwrap();
    };
    // Held: B's task goes on, no cancel.
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    open_mode3(&a, &b, "l1");
    owe(&a, "l1");
    a.finish_owed_cancels().unwrap();
    assert_eq!(task(&a, "l1").state, Some(TaskState::Working));
    assert!(queued_methods(&a, &b, "l1").is_empty());
    assert!(a.store.meta_prefixed(CANCEL_OWED).unwrap().is_empty());

    // The mark withdrawn: canceled, by the task ID.
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    a.mark_own_device(&b.id()).unwrap();
    a.unmark_own_device(&b.id()).unwrap();
    open_mode3(&a, &b, "l2");
    owe(&a, "l2");
    a.finish_owed_cancels().unwrap();
    let t = task(&a, "l2");
    assert_eq!(t.state, Some(TaskState::Canceled));
    assert_eq!(t.reason.as_deref(), Some("mode3_needs_own_device"));
    assert_eq!(queued_methods(&a, &b, "l2"), ["CancelTask"]);
    assert!(a.store.meta_prefixed(CANCEL_OWED).unwrap().is_empty());
}

// ---------- A's Mode 3 send path (#22): offer, approval, send order ----------

/// The image of [`mode3_entry`].
const CARD_IMAGE: &str =
    "ghcr.io/x/tools@sha256:1829893486be257df5049ab3b7fc95afbd0fc09d89803cbc580bda1ba5386b29";

fn approved_terms() -> batonly_core::mode3::Resources {
    batonly_core::mode3::Resources {
        vcpus: 1,
        memory_mib: 512,
        disk_mib: 2048,
    }
}

/// A paired with B, both devices holding the pair as own-device, and a
/// Mode 3 card of revision 1; not on battery.
fn a_ready_for_mode3(dir: &std::path::Path, b: &mut B) -> Requester {
    let mut a = a_with_mode3(dir, b, true);
    a.mark_own_device(&b.id()).unwrap();
    a.set_battery_probe(|| Some(false));
    a
}

fn approve(a: &Requester, b: &B) -> Result<crate::mode3::approval::Approval> {
    a.approve_mode3(
        &b.id(),
        "research",
        1,
        CARD_IMAGE,
        approved_terms(),
        Vec::new(),
    )
}

fn mode3_code<T: std::fmt::Debug>(r: Result<T>) -> &'static str {
    coded(r).0
}

/// The card's `sandbox` is read with core's `CardSandbox`; an entry that
/// is not valid (here: no platforms) offers A nothing.
#[test]
fn the_card_offer_comes_from_the_core_type_and_a_bad_entry_offers_nothing() {
    use crate::mode3::view::Mode3Env;
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_ready_for_mode3(dir.path(), &mut b);
    let o = a
        .mode3_offer(&b.id(), "research", &Mode3Env::default())
        .unwrap()
        .expect("a valid entry is offered");
    assert_eq!(o.image, CARD_IMAGE);
    assert_eq!(o.card_revision, 1);
    assert_eq!(o.egress, ["api.github.com:443"]);
    assert!(o.approved.is_none());
    // A newer card whose Mode 3 entry lacks `platforms`: ignored.
    let mut bad = mode3_entry(Some(json!(true)));
    bad["sandbox"].as_object_mut().unwrap().remove("platforms");
    let got = send_card_with(&mut a, &mut b, 2, &json!([{"mode": 1}, bad]));
    assert!(matches!(got, Received::Accepted { .. }), "{got:?}");
    assert!(
        a.mode3_offer(&b.id(), "research", &Mode3Env::default())
            .unwrap()
            .is_none()
    );
}

/// Approving is refused for a pair that can't run Mode 3, for a stale
/// revision and for more than the offer or the backend allows; it holds
/// while the card keeps the image and is gone when the image changes.
#[test]
fn an_approval_holds_until_the_image_changes() {
    use crate::mode3::view::Mode3Env;
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    // Not marked here: nothing is approved.
    assert_eq!(mode3_code(approve(&a, &b)), "mode3_needs_own_device");
    a.mark_own_device(&b.id()).unwrap();
    assert_eq!(
        mode3_code(a.approve_mode3(&b.id(), "research", 9, CARD_IMAGE, approved_terms(), vec![])),
        "stale_revision"
    );
    let big = batonly_core::mode3::Resources {
        vcpus: 3,
        ..approved_terms()
    };
    assert_eq!(
        mode3_code(a.approve_mode3(&b.id(), "research", 1, CARD_IMAGE, big, vec![])),
        "over_offer"
    );
    let small = batonly_core::mode3::Resources {
        memory_mib: 128,
        ..approved_terms()
    };
    assert_eq!(
        mode3_code(a.approve_mode3(&b.id(), "research", 1, CARD_IMAGE, small, vec![])),
        "over_offer",
        "the backend can't build 128 MiB"
    );
    let host = vec!["evil.com:443".parse().unwrap()];
    assert_eq!(
        mode3_code(a.approve_mode3(&b.id(), "research", 1, CARD_IMAGE, approved_terms(), host)),
        "over_offer"
    );
    assert!(a.mode3_approval(&b.id(), "research").unwrap().is_none());

    approve(&a, &b).unwrap();
    assert!(a.mode3_approval(&b.id(), "research").unwrap().is_some());
    let offer = |a: &Requester, b: &B| {
        a.mode3_offer(&b.id(), "research", &Mode3Env::default())
            .unwrap()
            .unwrap()
    };
    assert!(offer(&a, &b).approved.is_some());
    // A newer card with the same image: still approved.
    send_card(&mut a, &mut b, 2, Some(json!(true)));
    assert!(a.mode3_approval(&b.id(), "research").unwrap().is_some());
    // Another image: the approval no longer holds.
    let mut other = mode3_entry(Some(json!(true)));
    other["sandbox"]["image"] = json!(CARD_IMAGE.replace("1829", "2829"));
    send_card_with(&mut a, &mut b, 3, &json!([{"mode": 1}, other]));
    assert!(a.mode3_approval(&b.id(), "research").unwrap().is_none());
    let o = offer(&a, &b);
    assert!(o.approved.is_none());
    if crate::mode3::approval::host_platform().is_some() {
        assert_eq!(o.unavailable_reason.as_deref(), Some("needs_reapproval"));
    }
    // Withdrawn on request.
    a.revoke_mode3_approval(&b.id(), "research").unwrap();
}

/// The order of a Mode 3 send's checks, all before a key: own-device
/// (before a skill), A's own spend cap, A's approval, the battery.
#[test]
fn a_mode3_send_checks_in_order_before_any_key() {
    use crate::mode3::view::Mode3Send;
    if crate::mode3::approval::host_platform().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_with_mode3(dir.path(), &mut b, true);
    let with_skill = SendTask {
        skill_id: Some("no-such-skill".into()),
        ..mode3_task()
    };
    // Not marked: the own-device refusal wins over a skill's, a missing
    // spend cap and a missing approval.
    let nospend = SendTask {
        caps: Caps::default(),
        ..with_skill.clone()
    };
    assert_eq!(
        mode3_code(a.plan_send(&b.id(), &nospend)),
        "mode3_needs_own_device"
    );
    a.mark_own_device(&b.id()).unwrap();
    a.set_battery_probe(|| Some(true));

    // Marked: A's spend cap comes before the approval ...
    let none = SendTask {
        caps: Caps::default(),
        ..mode3_task()
    };
    assert_eq!(
        mode3_code(a.plan_send(&b.id(), &none)),
        crate::requester::SPEND_CAP_MISSING
    );
    // ... then the approval, ...
    assert_eq!(
        mode3_code(a.plan_send(&b.id(), &mode3_task())),
        "mode3_not_approved"
    );
    approve(&a, &b).unwrap();
    // ... over it ...
    let over = SendTask {
        mode3: Some(Mode3Send {
            resources: Some(batonly_core::mode3::Resources {
                vcpus: 2,
                ..approved_terms()
            }),
            ..Mode3Send::default()
        }),
        ..mode3_task()
    };
    assert_eq!(
        mode3_code(a.plan_send(&b.id(), &over)),
        "mode3_over_approval"
    );
    let long = SendTask {
        mode3: Some(Mode3Send {
            keep_s: Some(u64::MAX / 2),
            ..Mode3Send::default()
        }),
        ..mode3_task()
    };
    assert_eq!(mode3_code(a.plan_send(&b.id(), &long)), "mode3_invalid");
    // ... then the battery, unless A confirmed.
    assert_eq!(
        mode3_code(a.plan_send(&b.id(), &mode3_task())),
        "confirm_battery"
    );
    let confirmed = SendTask {
        mode3: Some(Mode3Send {
            battery_ok: true,
            ..Mode3Send::default()
        }),
        ..mode3_task()
    };
    let (mode, caps) = a.plan_send(&b.id(), &confirmed).unwrap();
    assert_eq!(mode, batonly_core::types::Mode::AHostsExecution);
    assert!(caps.spend_usd.is_some());
    // Nothing was queued or minted by any of it.
    assert!(b.queued(&a, "a2a.request").is_empty());
    assert!(a.ledger().unwrap().is_empty());
    // The block the send carries: the card's image, A's platform, the
    // approval, keep_s 3600.
    let plan = a.plan_mode3(&b.id(), "research", &confirmed).unwrap();
    assert_eq!(plan.size_mib, 1200, "the card's size is the pull limit");
    let block = plan.block;
    assert_eq!(block.image.as_str(), CARD_IMAGE);
    assert_eq!(
        Some(block.platform),
        crate::mode3::approval::host_platform()
    );
    assert_eq!((block.resources, block.keep_s), (approved_terms(), 3600));
    assert!(block.egress.is_empty());
}

/// A Mode 3 send mints A's key as Mode 2 does (`own_caps::a_pays`), and
/// the queued request carries the `mode3` block and the credential.
#[tokio::test]
async fn a_mode3_send_mints_a_key_and_carries_the_block() {
    use crate::credentials::{
        CredentialError, CredentialProvider, KeyInfo, MintRequest, MintedKey,
    };
    use batonly_core::grant::{Mode2Format, Mode2Provider};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Counting(AtomicUsize);
    #[async_trait::async_trait]
    impl CredentialProvider for Counting {
        fn provider(&self) -> Mode2Provider {
            Mode2Provider::OpenRouter
        }
        fn format(&self) -> Mode2Format {
            Mode2Format::OpenAiChatCompletions
        }
        fn base_url(&self) -> String {
            "http://127.0.0.1:9/api/v1".into()
        }
        async fn mint(&self, _: &MintRequest) -> std::result::Result<MintedKey, CredentialError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(MintedKey {
                key: batonly_proxy::Secret::new("sk-or-v1-own"),
                handle: "hown".into(),
            })
        }
        async fn revoke(&self, _: &str) -> std::result::Result<(), CredentialError> {
            Ok(())
        }
        async fn list(&self, _: &str) -> std::result::Result<Vec<KeyInfo>, CredentialError> {
            Ok(Vec::new())
        }
    }

    if crate::mode3::approval::host_platform().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_ready_for_mode3(dir.path(), &mut b);
    let counting = Arc::new(Counting(AtomicUsize::new(0)));
    let provider: Arc<dyn CredentialProvider> = counting.clone();
    a.set_credential_provider(provider);

    // Not approved: refused, no key minted.
    let e = a.send_task_minting(&b.id(), &mode3_task()).await;
    assert_eq!(mode3_code(e), "mode3_not_approved");
    assert_eq!(counting.0.load(Ordering::SeqCst), 0);

    approve(&a, &b).unwrap();
    let view = a.send_task_minting(&b.id(), &mode3_task()).await.unwrap();
    assert_eq!(view.mode, 3);
    assert_eq!(counting.0.load(Ordering::SeqCst), 1, "one key, A's");
    let sent = b.queued(&a, "a2a.request");
    let req = sent
        .iter()
        .find(|(_, o)| o.payload.body["rpc"]["method"] == "SendMessage")
        .expect("the request is queued");
    let task = &req.1.payload.body["task"];
    assert_eq!(task["mode"], 3);
    assert_eq!(task["mode3"]["image"], CARD_IMAGE);
    assert_eq!(task["mode3"]["keep_s"], 3600);
    assert!(task["credential"]["api_key"].is_string(), "A's own key");
    // The key's secret is in no queued plaintext field beyond the
    // credential the request is meant to carry.
    assert_eq!(a.ledger().unwrap().len(), 1);
}

/// What the person was shown is what is approved: an image that is not
/// the card's now (a card that changed under the same revision number,
/// which restarts with each grant) is refused, nothing is stored.
#[test]
fn an_approval_is_for_the_image_that_was_shown() {
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let a = a_ready_for_mode3(dir.path(), &mut b);
    let shown = CARD_IMAGE.replace("1829", "2829");
    assert_eq!(
        mode3_code(a.approve_mode3(&b.id(), "research", 1, &shown, approved_terms(), vec![])),
        "stale_revision"
    );
    assert!(a.mode3_approval(&b.id(), "research").unwrap().is_none());
    approve(&a, &b).unwrap();
    assert!(a.mode3_approval(&b.id(), "research").unwrap().is_some());
}

/// After the image changes the send is refused as not approved, with no
/// key and no ledger row; a refused send leaves nothing behind.
#[tokio::test]
async fn a_changed_image_needs_a_new_approval_and_no_refusal_leaves_a_ledger_row() {
    use crate::mode3::view::Mode3Send;
    if crate::mode3::approval::host_platform().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_ready_for_mode3(dir.path(), &mut b);
    approve(&a, &b).unwrap();
    a.plan_send(&b.id(), &mode3_task()).unwrap();
    let mut other = mode3_entry(Some(json!(true)));
    other["sandbox"]["image"] = json!(CARD_IMAGE.replace("1829", "2829"));
    send_card_with(&mut a, &mut b, 2, &json!([{"mode": 1}, other]));
    // Every refusal on the way, through the minting send too.
    assert_eq!(
        mode3_code(a.send_task_minting(&b.id(), &mode3_task()).await),
        "mode3_not_approved"
    );
    assert_eq!(
        mode3_code(a.plan_send(&b.id(), &mode3_task())),
        "mode3_not_approved"
    );
    a.set_battery_probe(|| Some(true));
    let wider = SendTask {
        mode3: Some(Mode3Send {
            egress: Some(vec!["evil.com:443".parse().unwrap()]),
            ..Mode3Send::default()
        }),
        ..mode3_task()
    };
    assert!(a.send_task_minting(&b.id(), &wider).await.is_err());
    assert!(a.ledger().unwrap().is_empty(), "no ledger row");
    assert!(b.queued(&a, "a2a.request").is_empty());
}

/// A battery that can't be read asks nothing (`power::on_battery`: `None`
/// is "unknown: don't ask"); one that reads `true` asks, and `battery_ok`
/// answers.
#[test]
fn the_battery_question_is_asked_only_when_it_reads_true() {
    use crate::mode3::view::Mode3Send;
    if crate::mode3::approval::host_platform().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_ready_for_mode3(dir.path(), &mut b);
    approve(&a, &b).unwrap();
    a.set_battery_probe(|| None);
    a.plan_send(&b.id(), &mode3_task()).unwrap();
    a.set_battery_probe(|| Some(true));
    assert_eq!(
        mode3_code(a.plan_send(&b.id(), &mode3_task())),
        "confirm_battery"
    );
    let ok = SendTask {
        mode3: Some(Mode3Send {
            battery_ok: true,
            ..Mode3Send::default()
        }),
        ..mode3_task()
    };
    a.plan_send(&b.id(), &ok).unwrap();
}

/// A model key provider that counts its mints.
struct CountingMint(std::sync::atomic::AtomicUsize);

#[async_trait::async_trait]
impl crate::credentials::CredentialProvider for CountingMint {
    fn provider(&self) -> batonly_core::grant::Mode2Provider {
        batonly_core::grant::Mode2Provider::OpenRouter
    }
    fn format(&self) -> batonly_core::grant::Mode2Format {
        batonly_core::grant::Mode2Format::OpenAiChatCompletions
    }
    fn base_url(&self) -> String {
        "http://127.0.0.1:9/api/v1".into()
    }
    async fn mint(
        &self,
        _: &crate::credentials::MintRequest,
    ) -> std::result::Result<crate::credentials::MintedKey, crate::credentials::CredentialError>
    {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(crate::credentials::MintedKey {
            key: batonly_proxy::Secret::new("sk-or-v1-own"),
            handle: "hown".into(),
        })
    }
    async fn revoke(
        &self,
        _: &str,
    ) -> std::result::Result<(), crate::credentials::CredentialError> {
        Ok(())
    }
    async fn list(
        &self,
        _: &str,
    ) -> std::result::Result<Vec<crate::credentials::KeyInfo>, crate::credentials::CredentialError>
    {
        Ok(Vec::new())
    }
}

fn counting_provider(a: &mut Requester) -> std::sync::Arc<CountingMint> {
    let counting = std::sync::Arc::new(CountingMint(std::sync::atomic::AtomicUsize::new(0)));
    let provider: std::sync::Arc<dyn crate::credentials::CredentialProvider> = counting.clone();
    a.set_credential_provider(provider);
    counting
}

fn mints(c: &CountingMint) -> usize {
    c.0.load(std::sync::atomic::Ordering::SeqCst)
}

fn coded_field<T: std::fmt::Debug>(r: Result<T>) -> (&'static str, Option<String>) {
    match r {
        Err(RequesterError::Coded { code, params, .. }) => (
            code,
            params
                .get("field")
                .and_then(Value::as_str)
                .map(str::to_owned),
        ),
        other => panic!("not a coded refusal: {other:?}"),
    }
}

/// An approved send that asks for more egress than A approved is refused
/// as `mode3_over_approval` with the field `egress`, and no key is minted.
#[tokio::test]
async fn an_approved_send_over_the_approved_egress_is_refused_with_no_key() {
    use crate::mode3::view::Mode3Send;
    if crate::mode3::approval::host_platform().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_ready_for_mode3(dir.path(), &mut b);
    let counting = counting_provider(&mut a);
    // Approved with no egress at all.
    approve(&a, &b).unwrap();
    let wider = SendTask {
        mode3: Some(Mode3Send {
            egress: Some(vec!["api.github.com:443".parse().unwrap()]),
            ..Mode3Send::default()
        }),
        ..mode3_task()
    };
    assert_eq!(
        coded_field(a.send_task_minting(&b.id(), &wider).await),
        ("mode3_over_approval", Some("egress".into()))
    );
    assert_eq!(mints(&counting), 0);
    assert!(a.ledger().unwrap().is_empty());
    assert!(b.queued(&a, "a2a.request").is_empty());
}

/// The battery refusal comes before any key: the minting send mints none.
#[tokio::test]
async fn the_battery_refusal_mints_no_key() {
    if crate::mode3::approval::host_platform().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_ready_for_mode3(dir.path(), &mut b);
    let counting = counting_provider(&mut a);
    approve(&a, &b).unwrap();
    a.set_battery_probe(|| Some(true));
    assert_eq!(
        mode3_code(a.send_task_minting(&b.id(), &mode3_task()).await),
        "confirm_battery"
    );
    assert_eq!(mints(&counting), 0);
    assert!(a.ledger().unwrap().is_empty());
    assert!(b.queued(&a, "a2a.request").is_empty());
}

/// B narrows its egress (or A lowers its settings) under the same image:
/// the stored approval is checked against the card as it is at send, so
/// the send is refused here and no key is minted.
#[tokio::test]
async fn a_send_rechecks_the_approval_against_the_current_card_and_settings() {
    use crate::mode3::approval::Mode3Settings;
    if crate::mode3::approval::host_platform().is_none() {
        return;
    }
    // This test approves a sandbox with egress: not possible where the
    // backend runs the relaxed (Windows) profile.
    if !crate::mode3::approval::egress_allowed_here(&["api.github.com:443".parse().unwrap()]) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_ready_for_mode3(dir.path(), &mut b);
    let counting = counting_provider(&mut a);
    a.approve_mode3(
        &b.id(),
        "research",
        1,
        CARD_IMAGE,
        approved_terms(),
        vec!["api.github.com:443".parse().unwrap()],
    )
    .unwrap();
    a.plan_send(&b.id(), &mode3_task()).unwrap();
    // Settings lowered below the approved memory.
    let lowered = Mode3Settings {
        max_resources: batonly_core::mode3::Resources {
            memory_mib: 256,
            ..Mode3Settings::default().max_resources
        },
        ..Mode3Settings::default()
    };
    lowered.save(&a.store).unwrap();
    assert_eq!(
        coded_field(a.send_task_minting(&b.id(), &mode3_task()).await),
        ("mode3_not_approved", Some("resources.memory_mib".into()))
    );
    Mode3Settings::default().save(&a.store).unwrap();
    a.plan_send(&b.id(), &mode3_task()).unwrap();
    // The same image, a card that now lists no egress.
    let mut narrow = mode3_entry(Some(json!(true)));
    narrow["sandbox"]["egress"] = json!([]);
    let got = send_card_with(&mut a, &mut b, 2, &json!([{"mode": 1}, narrow]));
    assert!(matches!(got, Received::Accepted { .. }), "{got:?}");
    assert_eq!(
        coded_field(a.send_task_minting(&b.id(), &mode3_task()).await),
        ("mode3_not_approved", Some("egress".into()))
    );
    assert_eq!(mints(&counting), 0);
    assert!(a.ledger().unwrap().is_empty());
}

/// On the relaxed (Windows) profile a sandbox with egress is refused at
/// approval, and at send before a key is minted; empty egress works.
#[tokio::test]
async fn the_relaxed_profile_refuses_egress_at_approval_and_at_send_with_no_key() {
    use crate::mode3::view::Mode3Send;
    use batonly_sandbox::msb::EgressProfile::{Relaxed, Strict};
    if crate::mode3::approval::host_platform().is_none() {
        return;
    }
    let host: batonly_core::mode3::EgressEntry = "api.github.com:443".parse().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_ready_for_mode3(dir.path(), &mut b);
    let counting = counting_provider(&mut a);
    // Approval: refused on the relaxed profile, nothing saved.
    a.set_egress_profile(Relaxed);
    assert_eq!(
        coded_field(a.approve_mode3(
            &b.id(),
            "research",
            1,
            CARD_IMAGE,
            approved_terms(),
            vec![host.clone()],
        )),
        ("egress_unavailable", Some("egress".into()))
    );
    assert!(a.mode3_approval(&b.id(), "research").unwrap().is_none());
    // Empty egress is approved there, and sends.
    a.approve_mode3(&b.id(), "research", 1, CARD_IMAGE, approved_terms(), vec![])
        .unwrap();
    a.plan_send(&b.id(), &mode3_task()).unwrap();
    // Send: approved with egress where it works (the strict profile), then
    // the relaxed profile refuses it before any key is minted.
    a.set_egress_profile(Strict);
    a.approve_mode3(
        &b.id(),
        "research",
        1,
        CARD_IMAGE,
        approved_terms(),
        vec![host.clone()],
    )
    .unwrap();
    let with_egress = SendTask {
        mode3: Some(Mode3Send {
            egress: Some(vec![host]),
            ..Mode3Send::default()
        }),
        ..mode3_task()
    };
    a.plan_send(&b.id(), &with_egress).unwrap();
    a.set_egress_profile(Relaxed);
    assert_eq!(
        coded_field(a.send_task_minting(&b.id(), &with_egress).await),
        ("egress_unavailable", Some("egress".into()))
    );
    assert_eq!(mints(&counting), 0, "no key was minted");
    assert!(a.ledger().unwrap().is_empty());
    assert!(b.queued(&a, "a2a.request").is_empty());
}

/// A send that lowers its resources under what the sandbox backend builds
/// is refused as `resources_unsupported` (the approval allows it).
#[test]
fn a_send_below_the_backend_floor_is_refused() {
    use crate::mode3::view::Mode3Send;
    if crate::mode3::approval::host_platform().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let a = a_ready_for_mode3(dir.path(), &mut b);
    approve(&a, &b).unwrap();
    let tiny = SendTask {
        mode3: Some(Mode3Send {
            resources: Some(batonly_core::mode3::Resources {
                memory_mib: 128,
                ..approved_terms()
            }),
            ..Mode3Send::default()
        }),
        ..mode3_task()
    };
    assert_eq!(
        coded_field(a.plan_send(&b.id(), &tiny)),
        ("resources_unsupported", Some("resources".into()))
    );
}

/// The stored grant of `b`, changed by `f`.
fn edit_grant(a: &Requester, b: &B, f: impl FnOnce(&mut Value)) {
    let key = format!("{GRANT}{}", b.id());
    let mut v: Value = serde_json::from_str(&a.store.meta(&key).unwrap().unwrap()).unwrap();
    f(&mut v);
    a.store.set_meta(&key, &v.to_string()).unwrap();
}

/// Where A's approval of `b`'s `research` sandbox is stored.
fn approval_key(b: &B) -> String {
    format!("{}{}/research", crate::mode3::approval::APPROVAL, b.id())
}

/// Nothing is pruned and the approval is still stored.
fn assert_approval_kept(a: &Requester, b: &B, what: &str) {
    assert_eq!(a.prune_mode3_approvals().unwrap(), 0, "{what}");
    assert!(a.store.meta(&approval_key(b)).unwrap().is_some(), "{what}");
}

/// The approval is stored but can't be used: none is reported and a send
/// is refused.
fn assert_approval_unused(a: &Requester, b: &B, what: &str) {
    assert_approval_kept(a, b, what);
    assert!(
        a.mode3_approval(&b.id(), "research").unwrap().is_none(),
        "{what}"
    );
    assert!(a.plan_send(&b.id(), &mode3_task()).is_err(), "{what}");
}

/// A card that lists no Mode 3 for a while keeps the approval (#763): it
/// can't be used meanwhile, holds again when the entry returns with the
/// same image, and never holds for another image, also when that image
/// arrives after such a gap.
#[test]
fn an_approval_survives_a_card_with_no_mode3_for_now() {
    if crate::mode3::approval::host_platform().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_ready_for_mode3(dir.path(), &mut b);
    approve(&a, &b).unwrap();
    assert_approval_kept(&a, &b, "approved");
    send_card_with(&mut a, &mut b, 2, &json!([{"mode": 1}]));
    assert_approval_unused(&a, &b, "no Mode 3 in the card");
    // The entry returns with the image A approved: nothing to approve.
    send_card_with(
        &mut a,
        &mut b,
        3,
        &json!([{"mode": 1}, mode3_entry(Some(json!(true)))]),
    );
    assert_approval_kept(&a, &b, "Mode 3 is back");
    assert!(a.mode3_approval(&b.id(), "research").unwrap().is_some());
    a.plan_send(&b.id(), &mode3_task()).unwrap();
    // Gone again, then back with another image: kept for
    // `needs_reapproval`, and not an approval of that image.
    send_card_with(&mut a, &mut b, 4, &json!([{"mode": 1}]));
    let mut other = mode3_entry(Some(json!(true)));
    other["sandbox"]["image"] = json!(CARD_IMAGE.replace("1829", "2829"));
    send_card_with(&mut a, &mut b, 5, &json!([{"mode": 1}, other]));
    assert_approval_kept(&a, &b, "another image");
    assert!(a.mode3_approval(&b.id(), "research").unwrap().is_none());
    assert_eq!(
        mode3_code(a.plan_send(&b.id(), &mode3_task())),
        "mode3_not_approved"
    );
}

/// The same for the egress list: an approval with egress, a card with no
/// Mode 3 for a while, then the same image with that host no longer
/// offered. The approval is above the offer and a send is refused.
#[test]
fn an_approval_kept_over_a_gap_does_not_cover_changed_egress() {
    if crate::mode3::approval::host_platform().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_ready_for_mode3(dir.path(), &mut b);
    let host = serde_json::from_value(json!("api.github.com:443")).unwrap();
    let approved = a.approve_mode3(
        &b.id(),
        "research",
        1,
        CARD_IMAGE,
        approved_terms(),
        vec![host],
    );
    if approved.is_err() {
        // No sandbox with egress on this computer.
        assert_eq!(mode3_code(approved), "egress_unavailable");
        return;
    }
    send_card_with(&mut a, &mut b, 2, &json!([{"mode": 1}]));
    assert_approval_kept(&a, &b, "no Mode 3 in the card");
    let mut other = mode3_entry(Some(json!(true)));
    other["sandbox"]["egress"] = json!(["pypi.org:443"]);
    send_card_with(&mut a, &mut b, 3, &json!([{"mode": 1}, other]));
    assert_approval_kept(&a, &b, "other egress hosts");
    let o = a
        .mode3_offer(
            &b.id(),
            "research",
            &crate::mode3::view::Mode3Env::default(),
        )
        .unwrap()
        .unwrap();
    assert!(o.approved.is_none(), "{o:?}");
    assert_eq!(o.unavailable_reason.as_deref(), Some("needs_reapproval"));
    assert_eq!(
        mode3_code(a.plan_send(&b.id(), &mode3_task())),
        "mode3_not_approved"
    );
}

/// A's own key rotation as A's store sees it (#763): B revokes the grant
/// of the old key, issues one that lists only Mode 2 to the new key, and
/// lists Mode 3 again once B marked the new key. The approval is kept all
/// the way, unused until the grant lists Mode 3 again, and then holds
/// with no new approval. The same for a grant that expired, can't be read
/// or is missing.
#[test]
fn an_approval_survives_a_revoked_or_narrowed_grant() {
    if crate::mode3::approval::host_platform().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let a = a_ready_for_mode3(dir.path(), &mut b);
    approve(&a, &b).unwrap();
    let grant_key = format!("{GRANT}{}", b.id());
    let good = a.store.meta(&grant_key).unwrap().unwrap();
    edit_grant(&a, &b, |g| g["status"] = json!("revoked"));
    assert_approval_kept(&a, &b, "revoked");
    assert!(a.plan_send(&b.id(), &mode3_task()).is_err(), "revoked");
    a.store.set_meta(&grant_key, &good).unwrap();
    edit_grant(&a, &b, |g| {
        g["agents"][0]["modes"] = json!([2]);
        g["agents"][0]["default_mode"] = json!(2);
    });
    assert_approval_unused(&a, &b, "only Mode 2 granted");
    edit_grant(&a, &b, |g| g["expires_at"] = json!("2020-01-01T00:00:00Z"));
    assert_approval_kept(&a, &b, "expired");
    a.store.set_meta(&grant_key, "not json").unwrap();
    assert_approval_kept(&a, &b, "unreadable");
    a.store.delete_meta(&grant_key).unwrap();
    assert_approval_unused(&a, &b, "no grant");
    // Mode 3 is granted again: the approval holds as it was.
    a.store.set_meta(&grant_key, &good).unwrap();
    assert_approval_kept(&a, &b, "granted again");
    assert!(a.mode3_approval(&b.id(), "research").unwrap().is_some());
    a.plan_send(&b.id(), &mode3_task()).unwrap();
}

/// A kept approval allows nothing by itself: without A's own-device mark
/// a send is refused as `mode3_needs_own_device`, approval or not.
#[test]
fn a_kept_approval_does_not_replace_the_own_device_mark() {
    if crate::mode3::approval::host_platform().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_ready_for_mode3(dir.path(), &mut b);
    approve(&a, &b).unwrap();
    a.unmark_own_device(&b.id()).unwrap();
    assert_approval_kept(&a, &b, "mark withdrawn");
    assert_eq!(
        mode3_code(a.plan_send(&b.id(), &mode3_task())),
        "mode3_needs_own_device"
    );
}

/// Unpairing removes the approval at once, whoever unpairs, with the
/// device's grant and cards and before any prune; the same device paired
/// again starts with none.
#[test]
fn unpairing_removes_the_approval() {
    if crate::mode3::approval::host_platform().is_none() {
        return;
    }
    // A's user unpairs.
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_ready_for_mode3(dir.path(), &mut b);
    approve(&a, &b).unwrap();
    a.unpair(&b.id()).unwrap();
    assert!(a.store.meta(&approval_key(&b)).unwrap().is_none());
    pin(dir.path(), &b);
    a.reload_peers().unwrap();
    assert!(a.knows(&b.id()));
    assert!(a.store.meta(&approval_key(&b)).unwrap().is_none());
    assert_eq!(a.prune_mode3_approvals().unwrap(), 0);

    // B's `pair.remove`.
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_ready_for_mode3(dir.path(), &mut b);
    approve(&a, &b).unwrap();
    let env = b.envelope(&a, "pair.remove", json!({}));
    a.receive(&env).unwrap();
    assert!(!a.knows(&b.id()));
    assert!(a.store.meta(&approval_key(&b)).unwrap().is_none());
}

/// The prune by itself: a row of a device that is not paired (no pin), or
/// that names no device, is deleted; a paired device's row stays.
#[test]
fn the_prune_deletes_rows_of_devices_not_paired() {
    if crate::mode3::approval::host_platform().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let a = a_ready_for_mode3(dir.path(), &mut b);
    approve(&a, &b).unwrap();
    let kept = a.store.meta(&approval_key(&b)).unwrap().unwrap();
    let stranger = approval_key(&B::new());
    a.store.set_meta(&stranger, &kept).unwrap();
    let odd = format!("{}not-a-device/research", crate::mode3::approval::APPROVAL);
    a.store.set_meta(&odd, &kept).unwrap();
    assert_eq!(a.prune_mode3_approvals().unwrap(), 2);
    assert!(a.store.meta(&stranger).unwrap().is_none());
    assert!(a.store.meta(&odd).unwrap().is_none());
    assert_eq!(a.store.meta(&approval_key(&b)).unwrap(), Some(kept));
}

/// B replaces its own device key: the approval was for the old device
/// ID, so it goes with that key's grant and cards once A re-checked the
/// new one, and the new ID has none.
#[test]
fn the_peers_key_rotation_ends_the_approval() {
    if crate::mode3::approval::host_platform().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let mut a = a_ready_for_mode3(dir.path(), &mut b);
    approve(&a, &b).unwrap();
    let mut new = B::new();
    rotate_and_confirm(&mut a, &mut b, &mut new);
    assert!(a.store.meta(&approval_key(&b)).unwrap().is_none());
    assert!(a.store.meta(&approval_key(&new)).unwrap().is_none());
    assert!(a.mode3_approval(&new.id(), "research").unwrap().is_none());
    assert_eq!(a.prune_mode3_approvals().unwrap(), 0);
}

/// A pin file that is there but can't be read is not "unpaired": the
/// device isn't loaded, and the prune keeps its approval, which nothing
/// can use until the pin reads again.
#[test]
fn the_prune_keeps_the_approval_of_a_device_whose_pin_cant_be_read() {
    if crate::mode3::approval::host_platform().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let a = a_ready_for_mode3(dir.path(), &mut b);
    approve(&a, &b).unwrap();
    drop(a);
    let path = dir.path().join("peers").join(format!("{}.json", b.id()));
    let good = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"not a pin").unwrap();
    let mut a = Requester::open(dir.path()).unwrap();
    assert!(!a.knows(&b.id()));
    assert_eq!(a.prune_mode3_approvals().unwrap(), 0);
    assert!(a.store.meta(&approval_key(&b)).unwrap().is_some());
    assert!(a.plan_send(&b.id(), &mode3_task()).is_err());
    // The pin reads again: the pair and its approval are as they were.
    std::fs::write(&path, &good).unwrap();
    a.reload_peers().unwrap();
    assert!(a.knows(&b.id()));
    assert_approval_kept(&a, &b, "the pin reads again");
    // No pin file at all: not paired, and the row goes.
    drop(a);
    std::fs::remove_file(&path).unwrap();
    let a = Requester::open(dir.path()).unwrap();
    assert_eq!(a.prune_mode3_approvals().unwrap(), 1);
}

/// Settings lowered under an approval, or a card that narrowed its egress,
/// leave the approval above what a send may use: the offer says
/// `needs_reapproval` (R3) and a send says `mode3_not_approved`.
#[test]
fn an_approval_above_the_settings_now_needs_approving_again() {
    if crate::mode3::approval::host_platform().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let a = a_ready_for_mode3(dir.path(), &mut b);
    approve(&a, &b).unwrap();
    let offer = |a: &Requester| {
        a.mode3_offer(
            &b.id(),
            "research",
            &crate::mode3::view::Mode3Env::default(),
        )
        .unwrap()
        .unwrap()
    };
    assert!(offer(&a).approved.is_some());
    // A lowers its own limits below what it approved.
    let mut settings = crate::mode3::approval::Mode3Settings::default();
    settings.max_resources.disk_mib = 1024;
    settings.save(&a.store).unwrap();
    let o = offer(&a);
    assert!(o.approved.is_none(), "{o:?}");
    assert_eq!(o.unavailable_reason.as_deref(), Some("needs_reapproval"));
    assert_eq!(
        mode3_code(a.plan_send(&b.id(), &mode3_task())),
        "mode3_not_approved"
    );
}

/// A Mode 3 send with files is refused before any file is uploaded, and
/// after the checks that come first.
#[test]
fn mode3_files_are_refused_before_an_upload() {
    if crate::mode3::approval::host_platform().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let a = a_ready_for_mode3(dir.path(), &mut b);
    assert_eq!(
        mode3_code(a.precheck_mode3_files(&b.id(), &mode3_task(), 1)),
        "mode3_not_approved"
    );
    approve(&a, &b).unwrap();
    assert!(matches!(
        a.precheck_mode3_files(&b.id(), &mode3_task(), 1),
        Err(RequesterError::Invalid(_))
    ));
    a.precheck_mode3_files(&b.id(), &mode3_task(), 0).unwrap();
    // Not Mode 3: not this check's business.
    let m1 = SendTask {
        mode: Some(1),
        ..mode3_task()
    };
    a.precheck_mode3_files(&b.id(), &m1, 3).unwrap();
}

/// #680 review, nit 2, at the level of `sync_with`: before its first pass
/// it finishes an unpairing, which ends the Mode 3 tasks that may no longer
/// run. On a new connection that must not go on the previous connection's
/// word that the relay was read: an owed cancel is not finished until this
/// connection's own sync has caught up.
#[tokio::test]
async fn a_new_connection_does_not_finish_an_owed_cancel_before_its_own_sync() {
    use batonly_relay::config::Config;
    use batonly_relay_client::clock::ManualClock;
    let dir = tempfile::tempdir().unwrap();
    let mut b = B::new();
    let (mut a, queued) = giving_up(dir.path(), &mut b);
    give_up_cut_short(&mut a, &queued).await;
    // The previous connection's pass had caught up.
    a.outbox.drops_wait = true;
    a.outbox.caught_up("old");
    a.outbox.begin_pass("old");

    let clock = ManualClock::at_system_time();
    let relay = batonly_relay::start(
        Config {
            listen: "127.0.0.1:0".parse().unwrap(),
            relay_id: "127.0.0.1".to_owned(),
            ..Config::default()
        },
        std::sync::Arc::new(batonly_relay::mailbox::MemoryMailbox::new()),
        std::sync::Arc::new(clock),
    )
    .await
    .unwrap();
    a.client_opts.ts = Some(i64::try_from(now_ms()).unwrap());
    let mut c = a.connect(&relay.ws_url()).await.unwrap();
    a.sync(
        &mut c,
        std::time::Duration::from_millis(200),
        |_| true,
        |_| {},
    )
    .await
    .unwrap();
    let t = task(&a, &queued);
    assert_eq!((t.state, t.reason.as_deref()), (None, None), "not ended");
    assert!(
        a.store
            .meta(&format!("{CANCEL_OWED}{queued}"))
            .unwrap()
            .is_some()
    );
}

#[test]
fn an_unseen_other_mark_says_it_may_just_not_be_shared_yet() {
    for (this_device, other_device, unseen) in [
        (true, false, true),
        (false, false, true),
        (false, true, false),
    ] {
        let said = needs_own_device(Mode3OwnDevice {
            this_device,
            other_device,
        })
        .to_string();
        assert_eq!(
            said.contains("only once the other one shares Mode 3 with it"),
            unseen,
            "{said}"
        );
        assert_eq!(
            said.contains("naming any replaces the grant's list and the first is the default"),
            unseen,
            "{said}"
        );
        assert!(said.ends_with(" See `batonly pair own --help`."), "{said}");
    }
}

#[test]
fn a_mode_outside_the_grant_says_what_to_ask_for() {
    let said = super::super::mode3::mode_not_allowed(2);
    assert!(
        said.starts_with("the grant does not allow mode 2: ask them"),
        "{said}"
    );
    assert!(
        said.contains("`batonly grant issue <this computer> --mode 2`"),
        "{said}"
    );
    assert!(
        said.ends_with("then run `batonly task sync` here"),
        "{said}"
    );
}
