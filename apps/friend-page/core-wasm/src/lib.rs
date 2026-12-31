//! The protocol core in the friend's page (#1431, C30).
//!
//! `batonly-core`, unchanged, built for WebAssembly, as the design note
//! decides (docs/dev/phase2d-note-part1.md, N13). One entry point takes a
//! JSON request `{"op": ..., ...}` and gives a JSON answer, `{"ok": true,
//! "out": ...}` or `{"ok": false, "error": {"code": ..., "detail": ...}}`.
//! [`call`] is that entry point in Rust; `abi.rs` puts it behind wasm
//! memory for the page (`src/lib/core/core.js`).
//!
//! **Keys (N8).** The device key (Ed25519) never enters this crate: it is a
//! `WebCrypto` key the page cannot export. Sealing an envelope and making an
//! encryption key statement are therefore split in two calls: the first
//! returns the exact bytes to sign (`signing_input`), the page signs them
//! with `WebCrypto`, and the second attaches the signature, which the core
//! verifies (strict Ed25519) before it gives anything back. The encryption
//! key (X25519) lives here, in the instance's memory, and leaves it only as
//! `stored` (the exported ring), for the page to keep in its own origin's
//! `IndexedDB` and give back with `ring_load` after a reload.
//!
//! **Ops** (the shipped build):
//! - `info`: this build's version and whether it has the test ops.
//! - `seal` / `seal_finish`: seal a payload to a peer; sign; attach.
//! - `open`: open an envelope with the ring, run every receiving check of
//!   `envelope::open`, commit it to the receiver state the page passes in,
//!   and give back the new state. Refusals carry the errors.md code.
//! - `key_new` / `key_finish`: a new encryption key (the first one, or the
//!   30-day change) and its statement, signed by the page.
//! - `ring_load`, `ring_status`, `ring_prune`, `ring_forget`.
//! - `statement_verify`, `statement_check_update`: a peer's statement.
//! - `jcs`: the canonical form of a JSON text.
//! - `verify`: a strict Ed25519 context signature.
//! - `file_seal`, `file_open`, `file_reopen`, `file_forget`: a friend's
//!   file (#1469, C68), below.
//! - `invite_request`, `invite_answer`: handshake 3 on the friend's side;
//!   `grant_accept`, `card_verify`: the owner's signed grant and Agent Card
//!   (C67, `invite.rs`).
//!
//! **Files.** A file's content key is made and kept here, like the
//! encryption key; no call gives it to the page's script. `file_seal` checks
//! the file with `batonly_core::file::check_friend_file` (any type as opaque
//! bytes, at most `batonly_core::file::FRIEND_FILE_MAX_BYTES` = 64 MiB, safe
//! display name) before anything is sealed, seals it as a blob
//! (`batonly_core::blob`, as the app does), and returns the ciphertext for
//! the page to upload with a handle. The page then puts
//! `{"batonly_file": handle, "blob_id", "expires_at"}` where the file's
//! part goes in a `seal` payload, and the core puts the A2A file part
//! there, with its key, inside the envelope sealed to the owner's computer.
//! The other way, `open` takes the key out of every file part in what it
//! returns and gives a handle in its place (`batonly_file`); `file_open`
//! takes the downloaded ciphertext and checks every chunk, the size and the
//! SHA-256 before it gives anything back. Files are never parsed or run.
//!
//! Errors never carry key material or plaintext.

use std::cell::RefCell;
use std::collections::VecDeque;

use batonly_core::a2a::{BLOB_SCHEME, Part, TASK_EXTENSION};
use batonly_core::blob::{self, BlobCryptoError, BlobRef, BlobSecret};
use batonly_core::crypto::{
    CryptoError, EncKeyRing, EncKeyStatement, EncryptionSecret, StatementUpdate, UnsignedStatement,
    rotation_due, verify_with_context,
};
use batonly_core::envelope::{
    self, OpenContext, Payload, ReceiverState, Rejected, SealError, SeqStatus, UnsignedEnvelope,
    UnsignedSealParams,
};
use batonly_core::file::{
    self, FRIEND_FILE_MAX_BYTES, FRIEND_FILES_MAX_PER_TASK, FRIEND_STORAGE_PER_FRIEND_BYTES,
    FRIEND_STORAGE_PER_FRIEND_FILES, FRIEND_STORAGE_TOTAL_BYTES, FRIEND_STORAGE_TOTAL_FILES,
    FRIEND_TASK_FILES_MAX_BYTES,
};
use batonly_core::jcs;
use batonly_core::pairing::invite::handshake::kind::FRIEND_FROM_OWNER;
use batonly_core::pairing::kind::JOINER_FROM_INVITER;
use batonly_core::types::{DeviceId, Timestamp, Uuid7, b64u_decode, b64u_encode};
use serde_json::{Map, Value, json};

#[cfg(target_arch = "wasm32")]
mod abi;
mod invite;
#[cfg(feature = "test-vectors")]
mod vectors;

/// How many sealed envelopes may wait for their signature at once. The page
/// signs each right after sealing it; the cap only bounds a page that
/// forgets to finish. The oldest is dropped first.
pub const MAX_PENDING_SEALS: usize = 32;

/// How many sealed files may wait to go in an envelope at once. A card
/// takes one file; the cap bounds a page that seals and never sends. The
/// oldest is dropped first.
pub const MAX_PENDING_FILES: usize = 8;

/// How many file parts from opened envelopes the core keeps keys for at
/// once, oldest dropped first. A dropped one is `file.unknown` in
/// `file_open`: `file_reopen` of the envelope (from the page's own store of
/// envelopes) gives a fresh handle.
pub const MAX_RECEIVED_FILES: usize = 64;

/// The largest file the page opens, bytes of plaintext: a file the owner's
/// computer sends back with a piece. The page holds it in memory (and, as
/// base64url, in the core's answer), so it is bounded well below the app's
/// 128 MiB for a download to disk.
pub const PAGE_OPEN_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// A refusal: a stable code and a fixed reason. For `open` the code is the
/// errors.md envelope code (`envelope.bad_signature`, ...), the same the
/// app's `envelope::open` gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The code.
    pub code: &'static str,
    /// A fixed, human-readable reason; never key material or plaintext.
    pub detail: String,
    /// Extra members for `open` refusals (`should_reply`, `header`, ...).
    pub extra: Map<String, Value>,
}

impl Refusal {
    fn new(code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
            extra: Map::new(),
        }
    }

    fn to_value(&self) -> Value {
        let mut m = self.extra.clone();
        m.insert("code".into(), json!(self.code));
        m.insert("detail".into(), json!(self.detail));
        Value::Object(m)
    }
}

type R<T> = Result<T, Refusal>;

/// A request the page sent wrongly (a missing member, a bad encoding).
fn bad(detail: impl Into<String>) -> Refusal {
    Refusal::new("request.invalid", detail)
}

fn crypto_refusal(e: &CryptoError) -> Refusal {
    let code = match e {
        CryptoError::Rng => "key.rng",
        CryptoError::Malformed(_) => "key.malformed",
        CryptoError::BadSignature => "key.bad_signature",
        CryptoError::InvalidStatement(_) => "key.invalid_statement",
        CryptoError::WeakKey => "key.weak_key",
        CryptoError::Canonical(_) => "key.not_canonical",
        CryptoError::ClockBehind => "key.clock_behind",
        _ => "key.failed",
    };
    Refusal::new(code, e.to_string())
}

fn seal_refusal(e: &SealError) -> Refusal {
    let code = match e {
        SealError::Ttl(_) => "seal.ttl",
        SealError::Ts(_) => "seal.ts",
        SealError::TooLarge(_) => "seal.too_large",
        SealError::BadSignature => "seal.bad_signature",
        SealError::Crypto(c) => return crypto_refusal(c),
        _ => "seal.failed",
    };
    Refusal::new(code, e.to_string())
}

fn open_refusal(r: &Rejected) -> Refusal {
    let mut out = Refusal::new(r.code.as_str(), r.detail.clone());
    out.extra
        .insert("should_reply".into(), json!(r.should_reply()));
    out.extra
        .insert("authenticated".into(), json!(r.authenticated));
    out.extra.insert("paired".into(), json!(r.paired));
    if let Some(h) = &r.header {
        out.extra.insert(
            "header".into(),
            serde_json::to_value(h).unwrap_or(Value::Null),
        );
    }
    out
}

/// What this instance holds between calls.
#[derive(Default)]
struct State {
    /// This device's encryption keys, once made or loaded.
    ring: Option<Ring>,
    /// A new encryption key waiting for its statement's signature.
    pending_key: Option<(EncryptionSecret, UnsignedStatement)>,
    /// Sealed envelopes waiting for their signature, oldest first, each
    /// with the handles of the files it carries.
    pending_seals: VecDeque<(UnsignedEnvelope, Vec<String>)>,
    /// Sealed files waiting to go in an envelope, oldest first.
    files_out: VecDeque<OutFile>,
    /// Files named in opened envelopes, oldest first.
    files_in: VecDeque<InFile>,
}

/// A file the page sealed: its key stays here.
struct OutFile {
    handle: String,
    secret: BlobSecret,
    name: String,
    media_type: &'static str,
}

/// A file part from an opened envelope, with its key.
struct InFile {
    handle: String,
    blob: BlobRef,
    name: Option<String>,
    media_type: Option<String>,
}

struct Ring {
    device: DeviceId,
    keys: EncKeyRing,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// Run one request (JSON text) and give the answer (JSON text).
#[must_use]
pub fn call(request: &[u8]) -> Vec<u8> {
    let answer = match serde_json::from_slice::<Value>(request) {
        Ok(v) => match STATE.with(|s| dispatch(&mut s.borrow_mut(), &v)) {
            Ok(out) => json!({"ok": true, "out": out}),
            Err(e) => json!({"ok": false, "error": e.to_value()}),
        },
        Err(_) => json!({"ok": false, "error": bad("the request is not JSON").to_value()}),
    };
    answer.to_string().into_bytes()
}

fn dispatch(st: &mut State, v: &Value) -> R<Value> {
    let op = v.get("op").and_then(Value::as_str).unwrap_or("");
    match op {
        "info" => Ok(json!({
            "core": batonly_core::VERSION,
            "test_ops": cfg!(feature = "test-vectors"),
            "friend_file_max_bytes": FRIEND_FILE_MAX_BYTES,
            "friend_files_max_per_task": FRIEND_FILES_MAX_PER_TASK,
            "friend_task_files_max_bytes": FRIEND_TASK_FILES_MAX_BYTES,
            "friend_storage_per_friend_bytes": FRIEND_STORAGE_PER_FRIEND_BYTES,
            "friend_storage_per_friend_files": FRIEND_STORAGE_PER_FRIEND_FILES,
            "friend_storage_total_bytes": FRIEND_STORAGE_TOTAL_BYTES,
            "friend_storage_total_files": FRIEND_STORAGE_TOTAL_FILES,
            "page_open_max_bytes": PAGE_OPEN_MAX_BYTES,
        })),
        "seal" => seal(st, v),
        "seal_finish" => seal_finish(st, v),
        "open" => open(st, v),
        "key_new" => key_new(st, v),
        "key_finish" => key_finish(st, v),
        "ring_load" => ring_load(st, v),
        "ring_status" => ring_status(st, v),
        "ring_prune" => ring_prune(st, v),
        "ring_forget" => {
            *st = State::default();
            Ok(Value::Null)
        }
        "statement_verify" => statement_verify(v),
        "statement_check_update" => statement_check_update(v),
        "jcs" => canonical(v),
        "verify" => verify(v),
        "invite_request" => invite::request(st, v),
        "invite_answer" => invite::answer(v),
        "grant_accept" => invite::grant_accept(v),
        "card_verify" => invite::card_verify(v),
        "file_seal" => file_seal(st, v),
        "file_open" => file_open(st, v),
        "file_reopen" => file_reopen(st, v),
        "file_forget" => {
            let h = s(v, "handle")?;
            st.files_out.retain(|f| f.handle != h);
            st.files_in.retain(|f| f.handle != h);
            Ok(Value::Null)
        }
        #[cfg(feature = "test-vectors")]
        other => vectors::dispatch(st, other, v),
        #[cfg(not(feature = "test-vectors"))]
        _ => Err(bad("unknown op")),
    }
}

// ---------- reading the request ----------

fn s<'a>(v: &'a Value, k: &str) -> R<&'a str> {
    v.get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| bad(format!("{k} is missing or not a string")))
}

fn u(v: &Value, k: &str) -> R<u64> {
    v.get(k)
        .and_then(Value::as_u64)
        .ok_or_else(|| bad(format!("{k} is missing or not a whole number")))
}

fn bytes(v: &Value, k: &str) -> R<Vec<u8>> {
    b64u_decode(s(v, k)?).map_err(|_| bad(format!("{k} is not base64url")))
}

fn fixed<const N: usize>(v: &Value, k: &str) -> R<[u8; N]> {
    bytes(v, k)?
        .try_into()
        .map_err(|_| bad(format!("{k} is not {N} bytes")))
}

fn device(v: &Value, k: &str) -> R<DeviceId> {
    s(v, k)?
        .parse()
        .map_err(|_| bad(format!("{k} is not a device ID")))
}

/// A time in ms since the epoch.
fn time(v: &Value, k: &str) -> R<Timestamp> {
    let ms = i64::try_from(u(v, k)?).map_err(|_| bad(format!("{k} is out of range")))?;
    Ok(Timestamp::from_unix_millis(ms))
}

fn ring<'a>(st: &'a State, v: &Value) -> R<&'a Ring> {
    let r = st
        .ring
        .as_ref()
        .ok_or_else(|| Refusal::new("key.no_ring", "no encryption key is loaded"))?;
    // Every op that uses the ring names the device, so a page that mixed up
    // two identities is refused instead of answered with the wrong keys.
    if device(v, "device_id")? != r.device {
        return Err(Refusal::new(
            "key.other_device",
            "the loaded keys are another device's",
        ));
    }
    Ok(r)
}

// ---------- sealing ----------

/// `{from, to, recipient_enc_pk, ts, ttl, payload: {seq, type, body,
/// reply_to?}}` -> `{id, signing_input}`. The envelope waits here for
/// `seal_finish`.
///
/// A file from `file_seal` goes in as `{"batonly_file": handle, "blob_id":
/// the relay's blob ID, "expires_at": ms}` anywhere in `body`; the core
/// puts the A2A file part, with the file's key, in its place. Each handle
/// once per envelope. The files stay here until `seal_finish` succeeds.
fn seal(st: &mut State, v: &Value) -> R<Value> {
    let from = device(v, "from")?;
    let to = device(v, "to")?;
    let rpk: [u8; 32] = fixed(v, "recipient_enc_pk")?;
    let ts = u(v, "ts")?;
    let ttl = u(v, "ttl")?;
    let p = v
        .get("payload")
        .and_then(Value::as_object)
        .ok_or_else(|| bad("payload is missing or not an object"))?;
    let mut body = p
        .get("body")
        .and_then(Value::as_object)
        .cloned()
        .map(Value::Object)
        .ok_or_else(|| bad("payload.body is missing or not an object"))?;
    let mut used = Vec::new();
    place_files(st, &mut body, &mut used)?;
    let Value::Object(body) = body else {
        unreachable!("an object stays an object")
    };
    let mut payload = Payload::new(u(&v["payload"], "seq")?, s(&v["payload"], "type")?, body);
    if let Some(r) = p.get("reply_to") {
        let r = r
            .as_str()
            .ok_or_else(|| bad("payload.reply_to is not a string"))?;
        payload.reply_to = Some(
            r.parse::<Uuid7>()
                .map_err(|_| bad("payload.reply_to is not an envelope ID"))?,
        );
    }
    let now =
        Timestamp::from_unix_millis(i64::try_from(ts).map_err(|_| bad("ts is out of range"))?);
    let id = envelope::new_envelope_id(now).map_err(|e| crypto_refusal(&e))?;
    let params = UnsignedSealParams {
        from: &from,
        to: &to,
        recipient_enc_pk: &rpk,
        id,
        ts,
        ttl,
    };
    let unsigned =
        envelope::seal_payload_unsigned(&params, &payload).map_err(|e| seal_refusal(&e))?;
    Ok(hold_seal(st, unsigned, used))
}

/// Keep a sealed envelope (and the handles of the files it carries) until
/// its signature comes back.
fn hold_seal(st: &mut State, unsigned: UnsignedEnvelope, files: Vec<String>) -> Value {
    let out = json!({
        "id": unsigned.header().id.as_str(),
        "signing_input": b64u_encode(unsigned.signing_input()),
    });
    // A file goes in one envelope only: an older seal still waiting with any
    // of these files is let go, so it can never be sent as well.
    st.pending_seals
        .retain(|(_, held)| !held.iter().any(|h| files.contains(h)));
    if st.pending_seals.len() >= MAX_PENDING_SEALS {
        st.pending_seals.pop_front();
    }
    st.pending_seals.push_back((unsigned, files));
    out
}

/// `{id, sig}` -> `{envelope}` (the envelope's JSON text, to send). The
/// signature must verify as the sender's; either way the sealed envelope is
/// let go, and a failed one is sealed again.
fn seal_finish(st: &mut State, v: &Value) -> R<Value> {
    let id = s(v, "id")?;
    let sig = bytes(v, "sig")?;
    let at = st
        .pending_seals
        .iter()
        .position(|(e, _)| e.header().id.as_str() == id)
        .ok_or_else(|| Refusal::new("seal.unknown", "no sealed envelope waits under this id"))?;
    let (unsigned, files) = st.pending_seals.remove(at).expect("position is in range");
    let env = unsigned
        .attach_signature(&sig)
        .map_err(|e| seal_refusal(&e))?;
    // Sent: its files' keys are in the envelope and go from here.
    st.files_out.retain(|f| !files.contains(&f.handle));
    Ok(json!({
        "envelope": String::from_utf8(env.to_vec()).expect("JSON is UTF-8"),
    }))
}

// ---------- opening ----------

/// `{device_id, envelope (JSON text), paired: [device IDs], joining_inviter?,
/// joining_owner?, state (the last state an `open` returned; null only
/// before the first), now}` -> `{header, payload, via_pairing, seq, state}`.
///
/// `joining_inviter`: while this device joins by the six-word pairing
/// (handshake 2), the inviter named in its link, from whom the joiner's
/// handshake messages are admitted before the pair exists
/// (`pairing::kind::JOINER_FROM_INVITER`). `joining_owner`: while it joins
/// on an invite link (handshake 3, C67), the owner named in the link, from
/// whom only `invite.accept` and `invite.decline` are admitted before the
/// pair exists (`invite::handshake::kind::FRIEND_FROM_OWNER`; invite.md
/// § Receiving on the friend's side). Not both.
///
/// The receiver state (seen envelopes, `seq`) is the page's to keep, as the
/// app keeps it in its store. Expired entries are pruned at `now`, then the
/// opened envelope is committed to the state in the same call. Replay
/// protection holds only if the page passes the newest state every time and
/// runs one `open` at a time across its tabs, storing the returned state
/// before it acts on the payload (the app's rule: one lock across open and
/// commit). A missing `state` member is refused, so it is never forgotten by
/// accident.
///
/// Every file part in the payload comes back without its key: in its place
/// the part gets `batonly_file` (a handle for `file_open`), or
/// `batonly_file_refused` (a code) when the reference is malformed or over
/// [`PAGE_OPEN_MAX_BYTES`].
fn open(st: &mut State, v: &Value) -> R<Value> {
    let r = ring(st, v)?;
    let text = s(v, "envelope")?;
    let paired = paired(v)?;
    let joining = |k: &str| -> R<Option<DeviceId>> {
        match v.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(_) => Ok(Some(device(v, k)?)),
        }
    };
    let inviter = joining("joining_inviter")?;
    let owner = joining("joining_owner")?;
    if inviter.is_some() && owner.is_some() {
        return Err(bad("joining_inviter and joining_owner are not both given"));
    }
    let mut state: ReceiverState = match v.get("state") {
        None => return Err(bad("state is missing (null before the first open)")),
        Some(Value::Null) => ReceiverState::default(),
        Some(x) => {
            serde_json::from_value(x.clone()).map_err(|_| bad("state is not a receiver state"))?
        }
    };
    let now = time(v, "now")?;
    state.prune(now);
    let is_paired = |d: &DeviceId| paired.contains(d);
    let provisional = |d: &DeviceId| -> &'static [&'static str] {
        if inviter.as_ref() == Some(d) {
            JOINER_FROM_INVITER
        } else if owner.as_ref() == Some(d) {
            FRIEND_FROM_OWNER
        } else {
            &[]
        }
    };
    let cx = OpenContext {
        me: &r.device,
        keys: &r.keys,
        is_paired: &is_paired,
        provisional: &provisional,
        state: &state,
        now,
    };
    let opened = envelope::open(text.as_bytes(), &cx).map_err(|e| open_refusal(&e))?;
    let seq = state.commit(&opened, now).map_err(|e| match e {
        envelope::CommitError::Replay => Refusal::new(
            envelope::ErrorCode::Replay.as_str(),
            "(from, id) already seen",
        ),
        // Not an errors.md code: the sender has too many live envelopes in
        // the seen set (`MAX_SEEN_PER_SENDER`); the app drops it too.
        _ => Refusal::new("receiver.sender_full", e.to_string()),
    })?;
    let mut payload = serde_json::to_value(&opened.payload)
        .map_err(|_| Refusal::new("open.failed", "the payload does not serialise"))?;
    take_file_keys(st, &mut payload);
    Ok(json!({
        "header": opened.header,
        "payload": payload,
        "via_pairing": opened.via_pairing,
        "seq": seq_value(seq),
        "state": state,
    }))
}

fn seq_value(seq: SeqStatus) -> Value {
    match seq {
        SeqStatus::Next => json!({"status": "next"}),
        SeqStatus::Gap { gap, evicted } => json!({"status": "gap", "gap": gap, "evicted": evicted}),
        SeqStatus::FilledGap => json!({"status": "filled_gap"}),
        SeqStatus::Stale => json!({"status": "stale"}),
    }
}

fn paired(v: &Value) -> R<Vec<DeviceId>> {
    v.get("paired")
        .and_then(Value::as_array)
        .ok_or_else(|| bad("paired is missing or not a list"))?
        .iter()
        .map(|d| {
            d.as_str()
                .and_then(|d| d.parse().ok())
                .ok_or_else(|| bad("paired holds something that is not a device ID"))
        })
        .collect()
}

/// `{device_id, envelope, paired, now}` -> `{files: [file parts]}`: the
/// file parts of an envelope the page opened before, each with a new
/// handle (`batonly_file`) or a refusal code, after a handle is gone (a
/// reload, `file_forget`, `ring_forget`, or the cap). Every check of `open`
/// runs (the signature, the pair, expiry, decryption) except the replay
/// check, and nothing is committed: only the file parts come back, never
/// the rest of the payload, so the page has nothing to act on twice.
fn file_reopen(st: &mut State, v: &Value) -> R<Value> {
    let r = ring(st, v)?;
    let text = s(v, "envelope")?;
    let paired = paired(v)?;
    let now = time(v, "now")?;
    let is_paired = |d: &DeviceId| paired.contains(d);
    let state = ReceiverState::default();
    let cx = OpenContext {
        me: &r.device,
        keys: &r.keys,
        is_paired: &is_paired,
        provisional: &envelope::no_provisional,
        state: &state,
        now,
    };
    let opened = envelope::open(text.as_bytes(), &cx).map_err(|e| open_refusal(&e))?;
    let mut payload = serde_json::to_value(&opened.payload)
        .map_err(|_| Refusal::new("open.failed", "the payload does not serialise"))?;
    take_file_keys(st, &mut payload);
    let mut files = Vec::new();
    collect_file_parts(&payload, &mut files);
    Ok(json!({ "files": files }))
}

/// Every object in `v` that `take_file_keys` marked as a file part.
fn collect_file_parts(v: &Value, out: &mut Vec<Value>) {
    match v {
        Value::Object(obj) => {
            if obj.contains_key("batonly_file") || obj.contains_key("batonly_file_refused") {
                out.push(v.clone());
            }
            obj.values()
                .for_each(|inner| collect_file_parts(inner, out));
        }
        Value::Array(list) => list.iter().for_each(|inner| collect_file_parts(inner, out)),
        _ => {}
    }
}

// ---------- the encryption key ----------

/// `{device_id, now}` -> `{signing_input}`: a fresh X25519 key and its
/// statement, dated `now`, waiting for the device key's signature
/// (`key_finish`). A second `key_new` replaces a key still waiting.
fn key_new(st: &mut State, v: &Value) -> R<Value> {
    let secret = EncryptionSecret::generate().map_err(|e| crypto_refusal(&e))?;
    Ok(begin_key(
        st,
        &device(v, "device_id")?,
        secret,
        time(v, "now")?,
    ))
}

fn begin_key(st: &mut State, device: &DeviceId, secret: EncryptionSecret, now: Timestamp) -> Value {
    let unsigned = EncKeyStatement::unsigned(device, &secret.public_key(), now);
    let out = json!({ "signing_input": b64u_encode(unsigned.signing_input()) });
    st.pending_key = Some((secret, unsigned));
    out
}

/// `{sig}` -> `{statement, stored}`. With no ring loaded, the key starts a
/// ring; with one loaded for the same device, the ring rotates to it (the
/// old key is kept 14 days). `stored` is the whole ring for `IndexedDB`.
fn key_finish(st: &mut State, v: &Value) -> R<Value> {
    let sig = bytes(v, "sig")?;
    let (secret, unsigned) = st
        .pending_key
        .take()
        .ok_or_else(|| Refusal::new("key.unknown", "no new key waits for a signature"))?;
    let device = unsigned.device_id().clone();
    let statement = unsigned
        .attach_signature(&sig)
        .map_err(|e| crypto_refusal(&e))?;
    match &mut st.ring {
        Some(r) if r.device == device => {
            r.keys
                .rotate_to_signed(&device, secret, &statement)
                .map_err(|e| crypto_refusal(&e))?;
        }
        Some(_) => {
            return Err(Refusal::new(
                "key.other_device",
                "the loaded keys are another device's",
            ));
        }
        None => {
            let keys = EncKeyRing::with_signed_current(&device, secret, &statement)
                .map_err(|e| crypto_refusal(&e))?;
            st.ring = Some(Ring { device, keys });
        }
    }
    let r = st.ring.as_ref().expect("set above");
    Ok(json!({
        "statement": statement.to_value(),
        "stored": r.keys.export().as_str(),
    }))
}

/// `{device_id, stored}` -> `{statement}`: the ring the page kept. Every
/// statement in it is verified against `device_id`.
fn ring_load(st: &mut State, v: &Value) -> R<Value> {
    let device = device(v, "device_id")?;
    let keys = EncKeyRing::import(s(v, "stored")?, &device).map_err(|e| crypto_refusal(&e))?;
    let statement = keys.current_statement().to_value();
    st.ring = Some(Ring { device, keys });
    Ok(json!({ "statement": statement }))
}

/// `{device_id, now}` -> `{statement, rotation_due, retired}`.
fn ring_status(st: &State, v: &Value) -> R<Value> {
    let r = ring(st, v)?;
    let now = time(v, "now")?;
    let current = r.keys.current_statement();
    Ok(json!({
        "statement": current.to_value(),
        "rotation_due": rotation_due(current, now),
        "retired": r.keys.retired().iter().map(|k| json!({
            "kid": k.statement.kid.as_str(),
            "retired_at": k.retired_at,
        })).collect::<Vec<_>>(),
    }))
}

/// `{device_id, now}` -> `{pruned, stored}`: delete retired keys past their
/// 14 days.
fn ring_prune(st: &mut State, v: &Value) -> R<Value> {
    ring(st, v)?;
    let now = time(v, "now")?;
    let r = st.ring.as_mut().expect("checked above");
    let pruned = r.keys.prune(now).map_err(|e| crypto_refusal(&e))?;
    Ok(json!({ "pruned": pruned, "stored": r.keys.export().as_str() }))
}

// ---------- a peer's statement, the canonical form, signatures ----------

/// `{statement, device_id}` -> the verified statement.
fn statement_verify(v: &Value) -> R<Value> {
    let st = v
        .get("statement")
        .ok_or_else(|| bad("statement is missing"))?;
    EncKeyStatement::verify(st, &device(v, "device_id")?)
        .map(|s| s.to_value())
        .map_err(|e| crypto_refusal(&e))
}

/// `{statement, device_id, pinned}` -> `{newer: statement}` or
/// `{already_pinned: true}`.
fn statement_check_update(v: &Value) -> R<Value> {
    let st = v
        .get("statement")
        .ok_or_else(|| bad("statement is missing"))?;
    let pinned: EncKeyStatement = serde_json::from_value(
        v.get("pinned")
            .cloned()
            .ok_or_else(|| bad("pinned is missing"))?,
    )
    .map_err(|_| bad("pinned is not a statement"))?;
    match EncKeyStatement::check_update(st, &device(v, "device_id")?, &pinned)
        .map_err(|e| crypto_refusal(&e))?
    {
        StatementUpdate::Newer(s) => Ok(json!({ "newer": s.to_value() })),
        StatementUpdate::AlreadyPinned => Ok(json!({ "already_pinned": true })),
    }
}

/// `{text}` -> the canonical (JCS) form of the JSON text.
fn canonical(v: &Value) -> R<Value> {
    let value: Value = serde_json::from_str(s(v, "text")?)
        .map_err(|_| Refusal::new("jcs.not_json", "not JSON"))?;
    jcs::to_string(&value)
        .map(Value::String)
        .map_err(|e| Refusal::new("jcs.not_canonical", e.to_string()))
}

/// `{device_id, ctx, msg, sig}` -> whether `sig` is `device_id`'s strict
/// Ed25519 signature over `ctx 0x0A msg`.
fn verify(v: &Value) -> R<Value> {
    let ok = verify_with_context(
        &device(v, "device_id")?,
        s(v, "ctx")?,
        &bytes(v, "msg")?,
        &bytes(v, "sig")?,
    )
    .is_ok();
    Ok(json!(ok))
}

// ---------- files (C68) ----------

/// An opaque name for a file the core holds: 16 random bytes.
fn new_handle() -> R<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b)
        .map_err(|_| Refusal::new("key.rng", "random number generator failed"))?;
    Ok(b64u_encode(b))
}

fn blob_refusal(e: BlobCryptoError) -> Refusal {
    let code = match e {
        BlobCryptoError::Rng => "key.rng",
        BlobCryptoError::TooLarge => "file.too_large",
        BlobCryptoError::Malformed(_) => "file.malformed",
        BlobCryptoError::Decrypt => "file.decrypt",
        BlobCryptoError::Integrity => "file.integrity",
        _ => "file.failed",
    };
    Refusal::new(code, e.to_string())
}

/// Base64url text of at most `max` bytes is at most this long.
fn b64u_len(max: u64) -> u64 {
    max.div_ceil(3).saturating_mul(4)
}

/// `{name, data}` (the file's bytes, base64url) -> `{handle, ciphertext,
/// size, media_type}`. The file is checked first (size, then name: any
/// type, opaque bytes; `file.too_large`, `file.name`), then sealed with a
/// fresh content key that stays here.
/// The page uploads `ciphertext` (`blob.put` of its length, readable by the
/// owner's computer) and names the handle in `seal`.
fn file_seal(st: &mut State, v: &Value) -> R<Value> {
    let name = s(v, "name")?;
    // The size before anything is decoded or sealed.
    if s(v, "data")?.len() as u64 > b64u_len(FRIEND_FILE_MAX_BYTES) {
        let r = file::FriendFileRefusal::TooLarge;
        return Err(Refusal::new(r.code(), r.detail()));
    }
    let data = zeroize::Zeroizing::new(bytes(v, "data")?);
    let checked =
        file::check_friend_file(name, &data).map_err(|r| Refusal::new(r.code(), r.detail()))?;
    let media_type = checked.media_type;
    let (ct, secret) = blob::seal(&data).map_err(blob_refusal)?;
    let handle = new_handle()?;
    let out = json!({
        "handle": handle,
        "ciphertext": b64u_encode(&ct),
        "size": data.len(),
        "media_type": media_type,
    });
    if st.files_out.len() >= MAX_PENDING_FILES {
        st.files_out.pop_front();
    }
    st.files_out.push_back(OutFile {
        handle,
        secret,
        name: name.to_owned(),
        media_type,
    });
    Ok(out)
}

/// Replace every `{"batonly_file": handle, "blob_id", "expires_at"}` in
/// `v` with that file's A2A part, recording the handles in `used`.
fn place_files(st: &State, v: &mut Value, used: &mut Vec<String>) -> R<()> {
    match v {
        Value::Object(m) if m.contains_key("batonly_file") => {
            if m.len() != 3 {
                return Err(bad(
                    "a file goes in as {batonly_file, blob_id, expires_at} and nothing else",
                ));
            }
            let handle = s(v, "batonly_file")?.to_owned();
            let id: Uuid7 = s(v, "blob_id")?
                .parse()
                .map_err(|_| bad("blob_id is not a blob ID"))?;
            let expires_at = time(v, "expires_at")?;
            if used.contains(&handle) {
                return Err(bad("a file goes in an envelope once"));
            }
            let f = st
                .files_out
                .iter()
                .find(|f| f.handle == handle)
                .ok_or_else(|| {
                    Refusal::new("file.unknown", "no sealed file waits under this handle")
                })?;
            let part = f
                .secret
                .to_ref(&id, expires_at)
                .to_part(Some(f.name.clone()), Some(f.media_type.to_owned()));
            *v = serde_json::to_value(&part).expect("a part serialises");
            used.push(handle);
            Ok(())
        }
        Value::Object(m) => m.values_mut().try_for_each(|x| place_files(st, x, used)),
        Value::Array(a) => a.iter_mut().try_for_each(|x| place_files(st, x, used)),
        _ => Ok(()),
    }
}

/// Take the key out of every file reference in an opened payload, keeping
/// it here under a handle.
fn take_file_keys(st: &mut State, v: &mut Value) {
    match v {
        Value::Object(obj) => {
            // Only the core sets these: a sender's own are dropped.
            obj.remove("batonly_file");
            obj.remove("batonly_file_refused");
            let is_blob_part = obj
                .get("url")
                .and_then(Value::as_str)
                .is_some_and(|url| url.starts_with(BLOB_SCHEME));
            if is_blob_part {
                match hold_received(st, obj) {
                    Ok(handle) => obj.insert("batonly_file".into(), json!(handle)),
                    Err(why) => obj.insert("batonly_file_refused".into(), json!(why)),
                };
            }
            // Whatever the part looked like, no content key goes to the page.
            if let Some(blob) = obj
                .get_mut("metadata")
                .and_then(|meta| meta.get_mut(TASK_EXTENSION))
                .and_then(|ext| ext.get_mut("blob"))
                .and_then(Value::as_object_mut)
                && let Some(Value::String(mut key)) = blob.remove("key")
            {
                zeroize::Zeroize::zeroize(&mut key);
            }
            for inner in obj.values_mut() {
                take_file_keys(st, inner);
            }
        }
        Value::Array(list) => list.iter_mut().for_each(|inner| take_file_keys(st, inner)),
        _ => {}
    }
}

/// Keep a received file part's reference under a new handle, or say why
/// not (a code).
fn hold_received(st: &mut State, obj: &Map<String, Value>) -> Result<String, &'static str> {
    let part: Part =
        serde_json::from_value(Value::Object(obj.clone())).map_err(|_| "file.malformed")?;
    let blob = BlobRef::from_part(&part).ok_or("file.malformed")?;
    blob.validate(PAGE_OPEN_MAX_BYTES)
        .map_err(|e| blob_refusal(e).code)?;
    let handle = new_handle().map_err(|e| e.code)?;
    if st.files_in.len() >= MAX_RECEIVED_FILES {
        st.files_in.pop_front();
    }
    st.files_in.push_back(InFile {
        handle: handle.clone(),
        blob,
        name: part.filename,
        media_type: part.media_type,
    });
    Ok(handle)
}

/// `{handle, ciphertext}` (base64url, as downloaded) -> `{name, media_type,
/// size, data, is_text}`. Every chunk's tag, then the size and SHA-256 of
/// the reference, are checked before anything is given back. `is_text`:
/// the media type is a text kind and the bytes are UTF-8; show only such a
/// file, and only as text.
fn file_open(st: &State, v: &Value) -> R<Value> {
    let handle = s(v, "handle")?;
    let f = st
        .files_in
        .iter()
        .find(|f| f.handle == handle)
        .ok_or_else(|| {
            Refusal::new("file.unknown", "no received file is held under this handle")
        })?;
    let want = f
        .blob
        .ciphertext_len()
        .ok_or_else(|| blob_refusal(BlobCryptoError::TooLarge))?;
    if s(v, "ciphertext")?.len() as u64 > b64u_len(want) {
        return Err(blob_refusal(BlobCryptoError::Decrypt));
    }
    let ct = bytes(v, "ciphertext")?;
    let plain = zeroize::Zeroizing::new(
        blob::open(&ct, &f.blob, PAGE_OPEN_MAX_BYTES).map_err(blob_refusal)?,
    );
    let is_text = f.media_type.as_deref().is_some_and(file::is_text_type)
        && std::str::from_utf8(&plain).is_ok();
    Ok(json!({
        "name": f.name,
        "media_type": f.media_type,
        "size": plain.len(),
        "data": b64u_encode(plain.as_slice()),
        "is_text": is_text,
    }))
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_invite;
#[cfg(test)]
mod tests_joining;
