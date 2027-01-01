//! Native tests of the ops: the same code the page runs, built for the host.
//! The browser runs the same checks on the wasm build (browser-test/).

use batonly_core::a2a::Part;
use batonly_core::blob::BlobRef;
use batonly_core::crypto::{DeviceKey, EncKeyRing, EncryptionSecret};
use batonly_core::envelope::{self, OpenContext, ReceiverState};
use batonly_core::types::{DeviceId, Timestamp, b64u_decode, b64u_encode};
use ed25519_dalek::Signer as _;
use serde_json::{Value, json};

use super::call;

fn run(req: &Value) -> Value {
    serde_json::from_slice(&call(req.to_string().as_bytes())).expect("answer is JSON")
}

fn ok(req: &Value) -> Value {
    let a = run(req);
    assert_eq!(a["ok"], true, "{req}: {a}");
    a["out"].clone()
}

fn code(req: &Value) -> String {
    let a = run(req);
    assert_eq!(a["ok"], false, "{req}: {a}");
    a["error"]["code"].as_str().expect("code").to_owned()
}

fn sign(key: &DeviceKey, input: &Value) -> String {
    let msg = b64u_decode(input.as_str().expect("signing_input")).expect("b64u");
    b64u_encode(key.signing_key().sign(&msg).to_bytes())
}

fn key(seed: u8) -> DeviceKey {
    DeviceKey::from_seed(&[seed; 32])
}

const T0: u64 = 1_794_492_150_000;

/// A ring for `dk`, made through `key_new` and `key_finish`.
fn new_ring(dk: &DeviceKey, now: u64) -> Value {
    let id = dk.device_id();
    let begun = ok(&json!({"op": "key_new", "device_id": id.as_str(), "now": now}));
    ok(&json!({"op": "key_finish", "sig": sign(dk, &begun["signing_input"])}))
}

#[test]
fn seal_and_open_between_two_pages() {
    let (a, b) = (key(1), key(2));
    // B's page: its ring, exported. A's page: its ring.
    let b_ring = new_ring(&b, T0);
    ok(&json!({"op": "ring_forget"}));
    let a_ring = new_ring(&a, T0);
    let a_pk = a_ring["statement"]["enc_pk"].clone();
    // A seals to B (A's ring stays loaded; sealing doesn't need it).
    let begun = ok(&json!({
        "op": "seal", "from": a.device_id().as_str(), "to": b.device_id().as_str(),
        "recipient_enc_pk": b_ring["statement"]["enc_pk"], "ts": T0, "ttl": 3600,
        "payload": {"seq": 1, "type": "a2a.request", "body": {"hello": "B"}},
    }));
    // A wrong signature is refused and lets the envelope go.
    assert_eq!(
        code(
            &json!({"op": "seal_finish", "id": begun["id"], "sig": sign(&b, &begun["signing_input"])})
        ),
        "seal.bad_signature"
    );
    assert_eq!(
        code(
            &json!({"op": "seal_finish", "id": begun["id"], "sig": sign(&a, &begun["signing_input"])})
        ),
        "seal.unknown"
    );
    let begun = ok(&json!({
        "op": "seal", "from": a.device_id().as_str(), "to": b.device_id().as_str(),
        "recipient_enc_pk": b_ring["statement"]["enc_pk"], "ts": T0, "ttl": 3600,
        "payload": {"seq": 1, "type": "a2a.request", "body": {"hello": "B"}},
    }));
    let sent = ok(
        &json!({"op": "seal_finish", "id": begun["id"], "sig": sign(&a, &begun["signing_input"])}),
    );
    // B's page loads its ring and opens it.
    ok(
        &json!({"op": "ring_load", "device_id": b.device_id().as_str(), "stored": b_ring["stored"]}),
    );
    let open = json!({
        "op": "open", "device_id": b.device_id().as_str(), "envelope": sent["envelope"],
        "paired": [a.device_id().as_str()], "state": null, "now": T0 + 1000,
    });
    let opened = ok(&open);
    assert_eq!(opened["payload"]["body"], json!({"hello": "B"}));
    assert_eq!(opened["seq"]["status"], "next");
    // The same again with the state the first open returned: a replay.
    let mut again = open.clone();
    again["state"] = opened["state"].clone();
    assert_eq!(code(&again), "envelope.replay");
    // The state must be passed (null only before the first open).
    let mut no_state = open.clone();
    no_state.as_object_mut().expect("object").remove("state");
    assert_eq!(code(&no_state), "request.invalid");
    // Asking with A's ID while B's ring is loaded is refused.
    let mut wrong = open.clone();
    wrong["device_id"] = json!(a.device_id().as_str());
    assert_eq!(code(&wrong), "key.other_device");
    // The core's own open (the app's) accepts what the page sealed.
    let b_keys = EncKeyRing::import(b_ring["stored"].as_str().expect("stored"), &b.device_id())
        .expect("import");
    let (me, from) = (b.device_id(), a.device_id());
    let is_paired = move |d: &DeviceId| *d == from;
    let state = ReceiverState::default();
    let cx = OpenContext {
        me: &me,
        keys: &b_keys,
        is_paired: &is_paired,
        provisional: &envelope::no_provisional,
        state: &state,
        now: Timestamp::from_unix_millis(1_794_492_151_000),
    };
    envelope::open(sent["envelope"].as_str().expect("text").as_bytes(), &cx).expect("opens");
    let _ = a_pk;
}

#[test]
fn the_encryption_key_rotates_with_an_outside_signer() {
    let a = key(3);
    let id = a.device_id();
    let first = new_ring(&a, T0);
    let st0 = first["statement"].clone();
    let status = ok(&json!({"op": "ring_status", "device_id": id.as_str(), "now": T0 + 1}));
    assert_eq!(status["rotation_due"], false);
    let later = T0 + 30 * 86_400_000;
    let status = ok(&json!({"op": "ring_status", "device_id": id.as_str(), "now": later}));
    assert_eq!(status["rotation_due"], true);
    // A signature by another key is refused; the new key is let go.
    let begun = ok(&json!({"op": "key_new", "device_id": id.as_str(), "now": later}));
    assert_eq!(
        code(&json!({"op": "key_finish", "sig": sign(&key(4), &begun["signing_input"])})),
        "key.bad_signature"
    );
    assert_eq!(
        code(&json!({"op": "key_finish", "sig": sign(&a, &begun["signing_input"])})),
        "key.unknown"
    );
    let rotated = new_ring(&a, later);
    assert_ne!(rotated["statement"]["kid"], st0["kid"]);
    let status = ok(&json!({"op": "ring_status", "device_id": id.as_str(), "now": later}));
    assert_eq!(status["retired"][0]["kid"], st0["kid"]);
    // The owner's side accepts the new statement as an update.
    let upd = ok(
        &json!({"op": "statement_check_update", "statement": rotated["statement"],
        "device_id": id.as_str(), "pinned": st0}),
    );
    assert_eq!(upd["newer"], rotated["statement"]);
    // A rotation dated at or before the current key is refused.
    let begun = ok(&json!({"op": "key_new", "device_id": id.as_str(), "now": later}));
    assert_eq!(
        code(&json!({"op": "key_finish", "sig": sign(&a, &begun["signing_input"])})),
        "key.clock_behind"
    );
    // 14 days on, the old key goes.
    let pruned =
        ok(&json!({"op": "ring_prune", "device_id": id.as_str(), "now": later + 14 * 86_400_000}));
    assert_eq!(pruned["pruned"], 1);
    let back =
        ok(&json!({"op": "ring_load", "device_id": id.as_str(), "stored": pruned["stored"]}));
    assert_eq!(back["statement"], rotated["statement"]);
    // Another device's ID cannot load it.
    assert_eq!(
        code(
            &json!({"op": "ring_load", "device_id": key(4).device_id().as_str(), "stored": pruned["stored"]})
        ),
        "key.bad_signature"
    );
    ok(&json!({"op": "ring_forget"}));
    assert_eq!(
        code(&json!({"op": "ring_status", "device_id": id.as_str(), "now": later})),
        "key.no_ring"
    );
}

#[test]
fn malformed_requests_are_refused_not_panicked() {
    assert_eq!(code(&json!("x")), "request.invalid");
    assert_eq!(code(&json!({"op": "nope"})), "request.invalid");
    assert_eq!(
        serde_json::from_slice::<Value>(&call(b"{")).expect("json")["error"]["code"],
        "request.invalid"
    );
    assert_eq!(code(&json!({"op": "seal"})), "request.invalid");
    assert_eq!(
        code(&json!({"op": "seal_finish", "id": "x", "sig": "@@"})),
        "request.invalid"
    );
    assert_eq!(
        code(&json!({"op": "verify", "device_id": "x"})),
        "request.invalid"
    );
    assert_eq!(
        code(&json!({"op": "jcs", "text": "{\"a\":1e400}"})),
        "jcs.not_json"
    );
    assert_eq!(
        code(&json!({"op": "jcs", "text": "{\"a\":1.5}"})),
        "jcs.not_canonical"
    );
    assert_eq!(
        ok(&json!({"op": "jcs", "text": "{\"b\":1,\"a\":[true]}"})),
        "{\"a\":[true],\"b\":1}"
    );
    // A low-order recipient key: the core refuses to seal to it.
    let a = key(5);
    assert_eq!(
        code(&json!({
            "op": "seal", "from": a.device_id().as_str(), "to": a.device_id().as_str(),
            "recipient_enc_pk": b64u_encode([0u8; 32]), "ts": T0, "ttl": 3600,
            "payload": {"seq": 1, "type": "a2a.request", "body": {}},
        })),
        "key.weak_key"
    );
    assert_eq!(
        code(&json!({
            "op": "seal", "from": a.device_id().as_str(), "to": a.device_id().as_str(),
            "recipient_enc_pk": b64u_encode(EncryptionSecret::from_bytes([9; 32]).public_key()),
            "ts": T0, "ttl": 59, "payload": {"seq": 1, "type": "a2a.request", "body": {}},
        })),
        "seal.ttl"
    );
}

#[cfg(feature = "test-vectors")]
mod with_vectors {
    use super::*;
    use crate::vectors::{ENVELOPE_VECTOR, seed};

    #[test]
    fn every_vector_passes() {
        let checks = ok(&json!({"op": "vectors"}));
        let checks = checks.as_array().expect("list");
        assert!(checks.len() >= 40, "{checks:?}");
        for c in checks {
            assert_eq!(c["ok"], true, "{c}");
        }
    }

    /// The page's refusal codes are the app's: each case through the op the
    /// page calls, and through batonly-core's own `envelope::open`.
    #[test]
    fn refusals_match_the_app() {
        let expect: Value =
            serde_json::from_str(include_str!("../tests/refusals.expect.json")).expect("json");
        let codes = expect["codes"].as_object().expect("codes");
        let a = DeviceKey::from_seed(&seed("device A"));
        let v: Value = serde_json::from_str(ENVELOPE_VECTOR).expect("json");
        let ts = v["envelope"]["h"]["ts"].as_u64().expect("ts");
        let rsk: [u8; 32] = b64u_decode(v["recipient"]["x25519_sk"].as_str().expect("sk"))
            .expect("b64u")
            .try_into()
            .expect("32");
        let begun = ok(
            &json!({"op": "test_key_from_secret", "device_id": a.device_id().as_str(),
            "secret": b64u_encode(rsk), "now": ts - 60_000}),
        );
        ok(&json!({"op": "key_finish", "sig": sign(&a, &begun["signing_input"])}));
        let ring = EncKeyRing::with_current(
            &a,
            EncryptionSecret::from_bytes(rsk),
            Timestamp::from_unix_millis(i64::try_from(ts - 60_000).expect("ts")),
        );

        let cases = ok(&json!({"op": "refusal_cases"}));
        let cases = cases.as_array().expect("list");
        assert_eq!(cases.len(), codes.len());
        for case in cases {
            let name = case["name"].as_str().expect("name");
            let want = codes[name]
                .as_str()
                .unwrap_or_else(|| panic!("{name} has no code"));
            let replay = case["replay"] == true;
            // Through the op.
            let first = run(case);
            let got = if replay {
                let mut again = case.clone();
                again["state"] = first["out"]["state"].clone();
                run(&again)
            } else {
                first
            };
            let got_code = if got["ok"] == true {
                "ok"
            } else {
                got["error"]["code"].as_str().expect("code")
            };
            assert_eq!(got_code, want, "{name} through the op: {got}");
            // Through the core's own open, as the app calls it.
            let paired: Vec<DeviceId> = case["paired"]
                .as_array()
                .expect("paired")
                .iter()
                .map(|d| d.as_str().expect("id").parse().expect("id"))
                .collect();
            let inviter: Option<DeviceId> = case["joining_inviter"]
                .as_str()
                .map(|d| d.parse().expect("id"));
            let is_paired = |d: &DeviceId| paired.contains(d);
            let provisional = |d: &DeviceId| -> &'static [&'static str] {
                if inviter.as_ref() == Some(d) {
                    batonly_core::pairing::kind::JOINER_FROM_INVITER
                } else {
                    &[]
                }
            };
            let mut state = ReceiverState::default();
            let me = a.device_id();
            let now = Timestamp::from_unix_millis(
                i64::try_from(case["now"].as_u64().expect("now")).expect("now"),
            );
            let text = case["envelope"].as_str().expect("text");
            let open = |state: &ReceiverState| {
                let cx = OpenContext {
                    me: &me,
                    keys: &ring,
                    is_paired: &is_paired,
                    provisional: &provisional,
                    state,
                    now,
                };
                envelope::open(text.as_bytes(), &cx)
            };
            let mut core = open(&state);
            if replay {
                let opened = core.expect("first open");
                state.commit(&opened, now).expect("commit");
                core = open(&state);
            }
            let core_code = match &core {
                Ok(_) => "ok",
                Err(r) => r.code.as_str(),
            };
            assert_eq!(core_code, want, "{name} through envelope::open");
        }
    }

    /// The shipped build has none of the test ops; this one has them.
    #[test]
    fn info_says_test_ops() {
        assert_eq!(ok(&json!({"op": "info"}))["test_ops"], true);
    }
}

#[cfg(not(feature = "test-vectors"))]
#[test]
fn the_shipped_build_has_no_test_ops() {
    assert_eq!(ok(&json!({"op": "info"}))["test_ops"], false);
    for op in [
        "vectors",
        "vector_inputs",
        "test_seal_fixed",
        "test_key_from_secret",
        "refusal_cases",
    ] {
        assert_eq!(code(&json!({"op": op})), "request.invalid", "{op}");
    }
}

// ---------- a friend's file (#1469, C68) ----------

/// Seal `body` from `from` to `to_pk` and sign it with `from`.
fn sealed_env(from: &DeviceKey, to: &DeviceKey, to_pk: &Value, ts: u64, body: &Value) -> R2 {
    let begun = run(&json!({
        "op": "seal", "from": from.device_id().as_str(), "to": to.device_id().as_str(),
        "recipient_enc_pk": to_pk, "ts": ts, "ttl": 3600,
        "payload": {"seq": 1, "type": "a2a.request", "body": body},
    }));
    if begun["ok"] != true {
        return Err(begun["error"]["code"].as_str().expect("code").to_owned());
    }
    let begun = &begun["out"];
    let sent = ok(
        &json!({"op": "seal_finish", "id": begun["id"], "sig": sign(from, &begun["signing_input"])}),
    );
    Ok(sent["envelope"].as_str().expect("text").to_owned())
}

type R2 = Result<String, String>;

const BLOB_ID: &str = "019a7a3e-6000-7000-8000-0000000000b1";

fn file_body(handle: &Value) -> Value {
    json!({"message": {"parts": [
        {"text": "Summarise it."},
        {"batonly_file": handle, "blob_id": BLOB_ID, "expires_at": T0 + 7 * 86_400_000},
    ]}})
}

#[test]
fn a_friends_file_is_sealed_so_only_the_owner_opens_it() {
    let (friend, owner) = (key(11), key(12));
    let owner_ring = new_ring(&owner, T0);
    ok(&json!({"op": "ring_forget"}));
    // A 16 KiB text file still fits under the new cap.
    let text = "a".repeat(16 * 1024);
    let sealed = ok(&json!({"op": "file_seal", "name": "notes.md", "data": b64u_encode(&text)}));
    assert_eq!(sealed["media_type"], "text/markdown");
    assert_eq!(sealed["size"], 16 * 1024);
    let ct = b64u_decode(sealed["ciphertext"].as_str().expect("ct")).expect("b64u");
    assert_eq!(
        ct.len() as u64,
        batonly_core::blob::ciphertext_len(16 * 1024).expect("len")
    );
    // Nothing the page got holds the key: only the ciphertext and a handle.
    let keys: Vec<&String> = sealed.as_object().expect("object").keys().collect();
    assert_eq!(keys, ["ciphertext", "handle", "media_type", "size"]);
    let env = sealed_env(
        &friend,
        &owner,
        &owner_ring["statement"]["enc_pk"],
        T0,
        &file_body(&sealed["handle"]),
    )
    .expect("sealed");
    // Sent: the handle is gone, so the file goes in one envelope only.
    assert_eq!(
        sealed_env(
            &friend,
            &owner,
            &owner_ring["statement"]["enc_pk"],
            T0,
            &file_body(&sealed["handle"]),
        ),
        Err("file.unknown".to_owned())
    );
    // The owner's computer opens it with the app's own code.
    let keys = EncKeyRing::import(
        owner_ring["stored"].as_str().expect("stored"),
        &owner.device_id(),
    )
    .expect("import");
    let (me, from) = (owner.device_id(), friend.device_id());
    let is_paired = move |d: &DeviceId| *d == from;
    let state = ReceiverState::default();
    let cx = OpenContext {
        me: &me,
        keys: &keys,
        is_paired: &is_paired,
        provisional: &envelope::no_provisional,
        state: &state,
        now: Timestamp::from_unix_millis(i64::try_from(T0).expect("ms")),
    };
    let opened = envelope::open(env.as_bytes(), &cx).expect("opens");
    let parts = &opened.payload.body["message"]["parts"];
    assert_eq!(parts[0]["text"], "Summarise it.");
    let part: Part = serde_json::from_value(parts[1].clone()).expect("part");
    assert_eq!(part.filename.as_deref(), Some("notes.md"));
    assert_eq!(part.media_type.as_deref(), Some("text/markdown"));
    let r = BlobRef::from_part(&part).expect("a blob part");
    assert_eq!(r.id, BLOB_ID);
    assert_eq!(
        batonly_core::blob::open(&ct, &r, 16 * 1024).expect("opens"),
        text.as_bytes()
    );
    // Another device (the friend's own ring) cannot open the envelope.
    ok(&json!({"op": "ring_forget"}));
    new_ring(&friend, T0);
    assert_eq!(
        code(
            &json!({"op": "open", "device_id": friend.device_id().as_str(), "envelope": env,
            "paired": [owner.device_id().as_str()], "state": null, "now": T0})
        ),
        "envelope.misrouted"
    );
}

#[test]
fn a_friends_file_is_checked_before_it_is_sealed() {
    let seal = |name: &str, data: &[u8]| {
        let answer = run(&json!({"op": "file_seal", "name": name, "data": b64u_encode(data)}));
        if answer["ok"] == true {
            answer["out"].clone()
        } else {
            json!(answer["error"]["code"].as_str().expect("code"))
        }
    };
    // Any file type is accepted as opaque bytes; the extension is only a
    // media-type hint.
    let pdf = seal("report.pdf", b"%PDF-1.7");
    assert_eq!(pdf["media_type"], "application/pdf");
    assert_eq!(pdf["size"], 8);
    let png = seal("photo.png", &[0x89, b'P', b'N', b'G']);
    assert_eq!(png["media_type"], "image/png");
    let exe = seal("payload.exe", b"MZ\x90\x00");
    assert_eq!(exe["media_type"], "application/octet-stream");
    assert_eq!(
        seal("notes", b"x")["media_type"],
        "application/octet-stream"
    );
    assert_eq!(seal("notes.txt", &[0xff, 0xfe])["media_type"], "text/plain");
    // A file over 16 KiB is no longer refused by the old text cap.
    let grown = seal("grown.txt", &vec![b'a'; 16 * 1024 + 1]);
    assert_eq!(grown["size"], 16 * 1024 + 1);
    assert_eq!(seal("", b"x"), "file.name");
    assert_eq!(seal("a/b.txt", b"x"), "file.name");
    assert_eq!(seal("..", b"x"), "file.name");
    // Zero bytes is a valid file.
    let empty = seal("empty.bin", b"");
    assert_eq!(empty["size"], 0);
    assert_eq!(empty["media_type"], "application/octet-stream");
    // A huge request is refused by its length, before it is decoded.
    let huge = "A"
        .repeat(usize::try_from(super::b64u_len(super::FRIEND_FILE_MAX_BYTES)).expect("len") + 1);
    assert_eq!(
        code(&json!({"op": "file_seal", "name": "a.bin", "data": huge})),
        "file.too_large"
    );
    // The page learns the limits from the core.
    let info = ok(&json!({"op": "info"}));
    assert_eq!(info["friend_file_max_bytes"], super::FRIEND_FILE_MAX_BYTES);
    assert_eq!(info["friend_file_max_bytes"], 64 * 1024 * 1024);
    assert_eq!(info["friend_files_max_per_task"], 4);
    assert_eq!(info["friend_task_files_max_bytes"], 128 * 1024 * 1024);
    assert_eq!(info["friend_storage_per_friend_bytes"], 256 * 1024 * 1024);
    assert_eq!(
        info["friend_storage_total_bytes"],
        10 * 1024 * 1024 * 1024_u64
    );
    assert_eq!(info["friend_storage_total_files"], 1000);
}

#[test]
fn a_friends_file_placeholders_are_checked() {
    // Placeholders: unknown handle, extra members, the same file twice.
    let (friend, owner) = (key(13), key(14));
    let ring = new_ring(&owner, T0);
    let pk = &ring["statement"]["enc_pk"];
    assert_eq!(
        sealed_env(&friend, &owner, pk, T0, &file_body(&json!("nope"))),
        Err("file.unknown".to_owned())
    );
    let h = ok(&json!({"op": "file_seal", "name": "a.txt", "data": b64u_encode(b"hi")}))["handle"]
        .clone();
    let mut extra = file_body(&h);
    extra["message"]["parts"][1]["key"] = json!("x");
    assert_eq!(
        sealed_env(&friend, &owner, pk, T0, &extra),
        Err("request.invalid".to_owned())
    );
    let mut twice = file_body(&h);
    let again = twice["message"]["parts"][1].clone();
    twice["message"]["parts"]
        .as_array_mut()
        .expect("parts")
        .push(again);
    assert_eq!(
        sealed_env(&friend, &owner, pk, T0, &twice),
        Err("request.invalid".to_owned())
    );
    // A failed signature keeps the file for the next try.
    let begun = ok(&json!({
        "op": "seal", "from": friend.device_id().as_str(), "to": owner.device_id().as_str(),
        "recipient_enc_pk": pk, "ts": T0, "ttl": 3600,
        "payload": {"seq": 1, "type": "a2a.request", "body": file_body(&h)},
    }));
    assert_eq!(
        code(
            &json!({"op": "seal_finish", "id": begun["id"], "sig": sign(&owner, &begun["signing_input"])})
        ),
        "seal.bad_signature"
    );
    // Sealed again while an older seal with the file still waits: the older
    // one is let go, so only one envelope with the file can be sent.
    let seal_h = || {
        ok(&json!({
            "op": "seal", "from": friend.device_id().as_str(), "to": owner.device_id().as_str(),
            "recipient_enc_pk": pk, "ts": T0, "ttl": 3600,
            "payload": {"seq": 1, "type": "a2a.request", "body": file_body(&h)},
        }))
    };
    let (first, second) = (seal_h(), seal_h());
    assert_eq!(
        code(
            &json!({"op": "seal_finish", "id": first["id"], "sig": sign(&friend, &first["signing_input"])})
        ),
        "seal.unknown"
    );
    ok(
        &json!({"op": "seal_finish", "id": second["id"], "sig": sign(&friend, &second["signing_input"])}),
    );
    assert_eq!(
        sealed_env(&friend, &owner, pk, T0, &file_body(&h)),
        Err("file.unknown".to_owned())
    );
    // file_forget lets a file go before it is sent.
    let h = ok(&json!({"op": "file_seal", "name": "a.txt", "data": b64u_encode(b"hi")}))["handle"]
        .clone();
    ok(&json!({"op": "file_forget", "handle": h}));
    assert_eq!(
        sealed_env(&friend, &owner, pk, T0, &file_body(&h)),
        Err("file.unknown".to_owned())
    );
}

/// `body` sealed from `from` to `to` with the app's own `envelope::seal`.
fn app_sealed(from: &DeviceKey, to: &DeviceKey, to_pk: &Value, body: &Value) -> String {
    let rpk: [u8; 32] = b64u_decode(to_pk.as_str().expect("pk"))
        .expect("b64u")
        .try_into()
        .expect("32 bytes");
    let payload =
        envelope::Payload::new(1, "a2a.request", body.as_object().expect("object").clone());
    let ts = Timestamp::from_unix_millis(i64::try_from(T0).expect("ms"));
    let env = envelope::seal_payload(
        &envelope::SealParams {
            sender: from,
            to: &to.device_id(),
            recipient_enc_pk: &rpk,
            id: envelope::new_envelope_id(ts).expect("id"),
            ts: T0,
            ttl: 3600,
        },
        &payload,
    )
    .expect("sealed");
    String::from_utf8(env.to_vec()).expect("utf-8")
}

/// The owner's computer sends a piece back with a file: the page gets no
/// key, and the file is checked before it is given back.
#[test]
fn a_file_that_comes_back_is_checked_and_opened() {
    let (friend, owner) = (key(15), key(16));
    ok(&json!({"op": "ring_forget"}));
    let ring = new_ring(&friend, T0);
    let pk = &ring["statement"]["enc_pk"];
    let piece = "Version 2: the summary.\n";
    let (ct, secret) = batonly_core::blob::seal(piece.as_bytes()).expect("seal");
    let exp = Timestamp::from_unix_millis(i64::try_from(T0).expect("ms") + 86_400_000);
    let part = secret
        .to_ref(&BLOB_ID.parse().expect("id"), exp)
        .to_part(Some("summary.md".into()), Some("text/markdown".into()));
    let mut big = secret.to_ref(&BLOB_ID.parse().expect("id"), exp);
    big.size = super::PAGE_OPEN_MAX_BYTES + 1;
    let big = big.to_part(Some("big.txt".into()), Some("text/plain".into()));
    let mut bad = serde_json::to_value(&part).expect("part");
    bad["metadata"][batonly_core::a2a::TASK_EXTENSION]["blob"]["alg"] = json!("other");
    // A sender cannot set the core's own markers.
    let forged = json!({"text": "x", "batonly_file": "AAAA", "batonly_file_refused": "no"});
    let body = json!({"artifacts": [{"parts": [part, big, bad, forged]}]});
    // Sealed with the app's own envelope::seal: the page's seal op refuses
    // the forged markers.
    let env = app_sealed(&owner, &friend, pk, &body);
    let opened = ok(
        &json!({"op": "open", "device_id": friend.device_id().as_str(),
        "envelope": env, "paired": [owner.device_id().as_str()], "state": null, "now": T0}),
    );
    let parts = &opened["payload"]["body"]["artifacts"][0]["parts"];
    let ext = batonly_core::a2a::TASK_EXTENSION;
    for i in 0..3 {
        assert!(
            parts[i]["metadata"][ext]["blob"].get("key").is_none(),
            "part {i} carries no key"
        );
        assert!(parts[i]["metadata"][ext]["blob"]["sha256"].is_string());
    }
    assert!(
        !opened.to_string().contains(
            secret
                .to_ref(&BLOB_ID.parse().expect("id"), exp)
                .key
                .as_str()
        )
    );
    assert_eq!(parts[1]["batonly_file_refused"], "file.too_large");
    assert_eq!(parts[2]["batonly_file_refused"], "file.malformed");
    assert_eq!(parts[3], json!({"text": "x"}));
    let handle = parts[0]["batonly_file"].clone();
    let open_file =
        |ct: &[u8]| json!({"op": "file_open", "handle": handle, "ciphertext": b64u_encode(ct)});
    let got = ok(&open_file(&ct));
    assert_eq!(got["name"], "summary.md");
    assert_eq!(got["is_text"], true);
    assert_eq!(
        b64u_decode(got["data"].as_str().expect("data")).expect("b64u"),
        piece.as_bytes()
    );
    // A changed byte, a cut, or another blob's bytes: nothing comes back.
    let mut tampered = ct.clone();
    tampered[30] ^= 1;
    assert_eq!(code(&open_file(&tampered)), "file.decrypt");
    assert_eq!(code(&open_file(&ct[..ct.len() - 1])), "file.decrypt");
    let (other, _) = batonly_core::blob::seal(piece.as_bytes()).expect("seal");
    assert_eq!(code(&open_file(&other)), "file.decrypt");
    // Longer than the reference's ciphertext can be: refused on its length,
    // before decoding (text that is not base64url is request.invalid there).
    let not_b64u = "!".repeat(ct.len().div_ceil(3) * 4 + 1);
    assert_eq!(
        code(&json!({"op": "file_open", "handle": handle, "ciphertext": not_b64u})),
        "file.decrypt"
    );
    assert_eq!(
        code(&json!({"op": "file_open", "handle": handle, "ciphertext": "!"})),
        "request.invalid"
    );
    // The key is gone: forgotten, or the page's keys were let go.
    ok(&json!({"op": "file_forget", "handle": handle}));
    assert_eq!(code(&open_file(&ct)), "file.unknown");
    let opened = ok(
        &json!({"op": "open", "device_id": friend.device_id().as_str(),
        "envelope": env, "paired": [owner.device_id().as_str()], "state": null, "now": T0}),
    );
    let handle = opened["payload"]["body"]["artifacts"][0]["parts"][0]["batonly_file"].clone();
    ok(&json!({"op": "ring_forget"}));
    assert_eq!(
        code(&json!({"op": "file_open", "handle": handle, "ciphertext": b64u_encode(&ct)})),
        "file.unknown"
    );
    // After a reload: the stored ring, then file_reopen of the stored
    // envelope gives new handles, past the replay check, with only the file
    // parts.
    ok(
        &json!({"op": "ring_load", "device_id": friend.device_id().as_str(), "stored": ring["stored"]}),
    );
    let reopen = json!({"op": "file_reopen", "device_id": friend.device_id().as_str(),
        "envelope": env, "paired": [owner.device_id().as_str()], "now": T0 + 60_000});
    let again = ok(&reopen);
    let files = again["files"].as_array().expect("files");
    assert_eq!(files.len(), 3);
    assert!(!again.to_string().contains("Version 2"));
    assert!(
        files
            .iter()
            .all(|f| f["metadata"][ext]["blob"].get("key").is_none())
    );
    let got = ok(
        &json!({"op": "file_open", "handle": files[0]["batonly_file"], "ciphertext": b64u_encode(&ct)}),
    );
    assert_eq!(got["name"], "summary.md");
    // Still a sealed, signed envelope from a paired device: not otherwise.
    let mut unpaired = reopen.clone();
    unpaired["paired"] = json!([]);
    assert_eq!(code(&unpaired), "envelope.unknown_sender");
}

/// A file sealed to an encryption key the page has since let go (rotated
/// and pruned after 14 days): the envelope is refused, and no file handle
/// is made.
#[test]
fn a_file_sealed_to_a_key_that_is_gone_is_refused() {
    let (friend, owner) = (key(17), key(18));
    ok(&json!({"op": "ring_forget"}));
    let first = new_ring(&friend, T0);
    let old_pk = first["statement"]["enc_pk"].clone();
    new_ring(&friend, T0 + 1000);
    let later = T0 + 1000 + 14 * 86_400_000 + 1;
    let pruned =
        ok(&json!({"op": "ring_prune", "device_id": friend.device_id().as_str(), "now": later}));
    assert_eq!(pruned["pruned"], 1);
    let (_, secret) = batonly_core::blob::seal(b"x").expect("seal");
    let part = secret
        .to_ref(
            &BLOB_ID.parse().expect("id"),
            Timestamp::from_unix_millis(i64::try_from(later).expect("ms")),
        )
        .to_part(Some("a.txt".into()), Some("text/plain".into()));
    let env =
        sealed_env(&owner, &friend, &old_pk, later, &json!({"parts": [part]})).expect("sealed");
    let refused = run(
        &json!({"op": "open", "device_id": friend.device_id().as_str(),
        "envelope": env, "paired": [owner.device_id().as_str()], "state": null, "now": later}),
    );
    assert_eq!(refused["error"]["code"], "envelope.stale_key");
    assert!(!refused.to_string().contains("batonly_file"));
}
