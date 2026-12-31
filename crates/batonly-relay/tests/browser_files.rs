//! Files to and from a browser (#1411, C10): a page that `[browser]
//! origins` lists uploads a friend's file and downloads a piece's file
//! through the relay's file store, and no other page can. A page's upload
//! is held to the Phase 3 friend-file limits (`[browser] file_max_bytes`,
//! 64 MiB before sealing, and `file_max_ttl_secs`, 7 days) and to the
//! relay-wide storage cap (`blobs.max_total_bytes`, 10 GiB by default); the
//! apps' per-blob limits are not changed.

mod common;

use batonly_relay::config::{BlobBackend, Config};
use batonly_relay_client::frames::{self, BlobId, BlobPut, Hello, Mode, SUBPROTOCOL};
use common::{Relay, id_of, key, test_config};
use ed25519_dalek::SigningKey;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

const PAGE: &str = "https://pair.example";
const DAY_MS: i64 = 86_400_000;
/// A 16 KiB file sealed as a blob: header, plaintext, one tag.
const SEALED_16K: u64 = 24 + 16 * 1024 + 16;

fn config() -> Config {
    let mut c = test_config();
    c.blobs.backend = BlobBackend::Memory;
    c.browser.origins = vec![PAGE.to_owned()];
    c
}

/// A page's connection, signed in as `k`.
async fn page(relay: &Relay, k: &SigningKey) -> Ws {
    let mut req = relay.url().into_client_request().unwrap();
    let h = req.headers_mut();
    h.insert(
        "Sec-WebSocket-Protocol",
        HeaderValue::from_static(SUBPROTOCOL),
    );
    h.insert("Origin", HeaderValue::from_static(PAGE));
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    let hello: Hello = match ws.next().await.unwrap().unwrap() {
        Message::Text(t) => serde_json::from_str(&t).unwrap(),
        other => panic!("expected hello, got {other:?}"),
    };
    let auth = batonly_relay_client::client::auth_frame(
        k,
        &hello.nonce,
        "127.0.0.1",
        &relay.opts(Mode::Pull),
    );
    let a = ask(&mut ws, "auth", auth).await;
    assert_eq!(a["op"], "ok", "{a}");
    ws
}

/// Send one request on a page's connection and read its answer.
async fn ask(ws: &mut Ws, op: &str, body: impl serde::Serialize) -> Value {
    ws.send(Message::Text(frames::to_text(op, Some("1"), body).into()))
        .await
        .unwrap();
    loop {
        match ws.next().await.unwrap().unwrap() {
            Message::Text(t) => return serde_json::from_str(&t).unwrap(),
            Message::Ping(_) | Message::Pong(_) => {}
            other => panic!("expected a text frame, got {other:?}"),
        }
    }
}

async fn page_put(ws: &mut Ws, size: u64, reader: &SigningKey, expires_at: i64) -> Value {
    ask(
        ws,
        "blob.put",
        BlobPut {
            size,
            readers: vec![id_of(reader).to_string()],
            expires_at,
        },
    )
    .await
}

/// One raw HTTP/1.1 request to the relay; the answer's text.
async fn raw(relay: &Relay, request: String) -> String {
    let mut s = TcpStream::connect(relay.running.local_addr())
        .await
        .unwrap();
    s.write_all(request.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    String::from_utf8_lossy(&out).into_owned()
}

fn path_of(url: &str) -> &str {
    let rest = url.split_once("://").unwrap().1;
    &rest[rest.find('/').unwrap()..]
}

fn put_req(path: &str, origin: Option<&str>, body: &str) -> String {
    let origin = origin
        .map(|o| format!("Origin: {o}\r\n"))
        .unwrap_or_default();
    format!(
        "PUT {path} HTTP/1.1\r\nHost: x\r\n{origin}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn get_req(path: &str, origin: Option<&str>) -> String {
    let origin = origin
        .map(|o| format!("Origin: {o}\r\n"))
        .unwrap_or_default();
    format!("GET {path} HTTP/1.1\r\nHost: x\r\n{origin}Connection: close\r\n\r\n")
}

fn preflight_req(path: &str, origin: &str, method: &str, headers: Option<&str>) -> String {
    let headers = headers
        .map(|h| format!("Access-Control-Request-Headers: {h}\r\n"))
        .unwrap_or_default();
    format!(
        "OPTIONS {path} HTTP/1.1\r\nHost: x\r\nOrigin: {origin}\r\n\
         Access-Control-Request-Method: {method}\r\n{headers}Connection: close\r\n\r\n"
    )
}

/// The value of header `name` in a raw answer, if any.
fn header<'a>(answer: &'a str, name: &str) -> Option<&'a str> {
    let head = answer.split("\r\n\r\n").next().unwrap();
    head.lines().skip(1).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

// ---------- a friend's file goes up, a piece comes back ----------

#[tokio::test]
async fn a_listed_page_uploads_a_file_and_downloads_a_piece() {
    let relay = Relay::with_config(config()).await;
    let (kf, ko) = (key("friend page"), key("owner computer"));
    let mut owner = relay.connect(&ko, Mode::Pull).await;
    owner.peers_allow(&id_of(&kf)).await.unwrap();
    let mut friend = page(&relay, &kf).await;
    let a = ask(
        &mut friend,
        "peers.allow",
        serde_json::json!({ "device_id": id_of(&ko).to_string() }),
    )
    .await;
    assert_eq!(a["op"], "ok", "{a}");

    // The friend's file, at N22's size exactly.
    let up = page_put(&mut friend, SEALED_16K, &ko, relay.now() + DAY_MS).await;
    assert_eq!(up["op"], "ok", "{up}");
    let file = "f".repeat(usize::try_from(SEALED_16K).unwrap());
    let path = path_of(up["url"].as_str().unwrap()).to_owned();
    // The page's browser asks first, then uploads.
    let pre = raw(
        &relay,
        preflight_req(&path, PAGE, "PUT", Some("content-type")),
    )
    .await;
    assert!(pre.starts_with("HTTP/1.1 204"), "{pre}");
    assert_eq!(header(&pre, "access-control-allow-origin"), Some(PAGE));
    assert_eq!(
        header(&pre, "access-control-allow-methods"),
        Some("GET, PUT")
    );
    assert_eq!(header(&pre, "vary"), Some("Origin"));
    let put = raw(&relay, put_req(&path, Some(PAGE), &file)).await;
    assert!(put.starts_with("HTTP/1.1 200"), "{put}");
    assert_eq!(header(&put, "access-control-allow-origin"), Some(PAGE));

    // The owner's computer fetches it, as it fetches any blob.
    let id = up["blob_id"].as_str().unwrap();
    let g = owner.blob_get(id).await.unwrap();
    let got = raw(&relay, get_req(path_of(&g.url), None)).await;
    assert!(got.starts_with("HTTP/1.1 200"), "{got}");
    assert!(got.ends_with(&file));
    assert_eq!(header(&got, "access-control-allow-origin"), None);

    // A piece comes back as a file, larger than a page may upload.
    let piece = "p".repeat(64 * 1024);
    let slot = owner
        .blob_put(piece.len() as u64, &[id_of(&kf)], relay.now() + DAY_MS)
        .await
        .unwrap();
    let put = raw(&relay, put_req(path_of(&slot.url), None, &piece)).await;
    assert!(put.starts_with("HTTP/1.1 200"), "{put}");
    let g = ask(
        &mut friend,
        "blob.get",
        BlobId {
            blob_id: slot.blob_id.clone(),
        },
    )
    .await;
    assert_eq!(g["op"], "ok", "{g}");
    let path = path_of(g["url"].as_str().unwrap()).to_owned();
    let pre = raw(&relay, preflight_req(&path, PAGE, "GET", None)).await;
    assert!(pre.starts_with("HTTP/1.1 204"), "{pre}");
    let got = raw(&relay, get_req(&path, Some(PAGE))).await;
    assert!(got.starts_with("HTTP/1.1 200"), "{got}");
    assert_eq!(header(&got, "access-control-allow-origin"), Some(PAGE));
    assert!(got.ends_with(&piece));
}

// ---------- other pages cannot ----------

#[tokio::test]
async fn another_page_cannot_use_the_file_store_even_with_a_valid_url() {
    let relay = Relay::with_config(config()).await;
    let (kf, ko) = (key("friend page 2"), key("owner computer 2"));
    let mut owner = relay.connect(&ko, Mode::Pull).await;
    owner.peers_allow(&id_of(&kf)).await.unwrap();
    let mut friend = page(&relay, &kf).await;
    let a = ask(
        &mut friend,
        "peers.allow",
        serde_json::json!({ "device_id": id_of(&ko).to_string() }),
    )
    .await;
    assert_eq!(a["op"], "ok", "{a}");
    let up = page_put(&mut friend, 40, &ko, relay.now() + DAY_MS).await;
    let path = path_of(up["url"].as_str().unwrap()).to_owned();
    let body = "a".repeat(40);

    for other in [
        "https://evil.example",
        "null",
        "https://pair.example/",
        "http://pair.example",
        "https://sub.pair.example",
    ] {
        let pre = raw(&relay, preflight_req(&path, other, "PUT", None)).await;
        assert!(pre.starts_with("HTTP/1.1 403"), "{other}: {pre}");
        assert_eq!(header(&pre, "access-control-allow-origin"), None);
        let put = raw(&relay, put_req(&path, Some(other), &body)).await;
        assert!(put.starts_with("HTTP/1.1 403"), "{other}: {put}");
        assert_eq!(header(&put, "access-control-allow-origin"), None);
    }
    // Nothing was stored by those: the listed page's upload is the first.
    assert_eq!(relay.running.memory_blob_objects(), Some(0));
    let put = raw(&relay, put_req(&path, Some(PAGE), &body)).await;
    assert!(put.starts_with("HTTP/1.1 200"), "{put}");

    let g = owner
        .blob_get(up["blob_id"].as_str().unwrap())
        .await
        .unwrap();
    let get = raw(
        &relay,
        get_req(path_of(&g.url), Some("https://evil.example")),
    )
    .await;
    assert!(get.starts_with("HTTP/1.1 403"), "{get}");
    assert!(!get.contains(&body));

    // A listed page's preflight for anything but GET and PUT, or with
    // another header, is refused.
    for (method, headers) in [("DELETE", None), ("POST", None), ("PUT", Some("x-amz-acl"))] {
        let pre = raw(&relay, preflight_req(&path, PAGE, method, headers)).await;
        assert!(pre.starts_with("HTTP/1.1 403"), "{method}: {pre}");
    }
    let pre = raw(
        &relay,
        preflight_req(&path, PAGE, "PUT", Some("content-type, x-other")),
    )
    .await;
    assert!(pre.starts_with("HTTP/1.1 403"), "{pre}");
    // A preflight with no `Origin` is no page's: not allowed.
    let no_origin = raw(
        &relay,
        format!("OPTIONS {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"),
    )
    .await;
    assert!(no_origin.starts_with("HTTP/1.1 405"), "{no_origin}");
    // Two `Origin` headers, even both listed, are refused.
    let two = raw(
        &relay,
        format!("GET {path} HTTP/1.1\r\nHost: x\r\nOrigin: {PAGE}\r\nOrigin: {PAGE}\r\nConnection: close\r\n\r\n"),
    )
    .await;
    assert!(two.starts_with("HTTP/1.1 403"), "{two}");
    // A listed page can read a refusal: a URL that is not signed.
    let bad = raw(&relay, get_req(&format!("{path}x"), Some(PAGE))).await;
    assert!(!bad.starts_with("HTTP/1.1 200"), "{bad}");
    assert_eq!(header(&bad, "access-control-allow-origin"), Some(PAGE));
}

#[tokio::test]
async fn with_no_page_listed_every_page_is_refused_and_apps_are_not() {
    let mut cfg = config();
    cfg.browser.origins.clear();
    let relay = Relay::with_config(cfg).await;
    let (ka, kb) = (key("app A"), key("app B"));
    let mut a = relay.connect(&ka, Mode::Pull).await;
    a.peers_allow(&id_of(&kb)).await.unwrap();
    let slot = a
        .blob_put(40, &[id_of(&kb)], relay.now() + DAY_MS)
        .await
        .unwrap();
    let path = path_of(&slot.url).to_owned();
    let body = "a".repeat(40);
    let pre = raw(&relay, preflight_req(&path, PAGE, "PUT", None)).await;
    assert!(pre.starts_with("HTTP/1.1 403"), "{pre}");
    let put = raw(&relay, put_req(&path, Some(PAGE), &body)).await;
    assert!(put.starts_with("HTTP/1.1 403"), "{put}");
    // An app sends no `Origin` and is served as before.
    let put = raw(&relay, put_req(&path, None, &body)).await;
    assert!(put.starts_with("HTTP/1.1 200"), "{put}");
    assert_eq!(header(&put, "access-control-allow-origin"), None);
}

// ---------- the friend-file cap and relay storage cap on a page's upload ----------

#[tokio::test]
async fn a_page_upload_is_held_to_the_friend_file_cap_and_an_app_upload_is_not() {
    let relay = Relay::with_config(config()).await;
    let (kf, ko) = (key("friend page 3"), key("owner computer 3"));
    let mut owner = relay.connect(&ko, Mode::Pull).await;
    owner.peers_allow(&id_of(&kf)).await.unwrap();
    let mut friend = page(&relay, &kf).await;
    let a = ask(
        &mut friend,
        "peers.allow",
        serde_json::json!({ "device_id": id_of(&ko).to_string() }),
    )
    .await;
    assert_eq!(a["op"], "ok", "{a}");

    // One byte over the Phase 3 friend-file cap, sealed: refused.
    let sealed_max =
        batonly_core::blob::ciphertext_len(batonly_core::file::FRIEND_FILE_MAX_BYTES).unwrap();
    let over = page_put(&mut friend, sealed_max + 1, &ko, relay.now() + DAY_MS).await;
    assert_eq!(over["op"], "err", "{over}");
    assert_eq!(over["code"], "relay.too_large", "{over}");
    assert_eq!(
        over["message"], "a file from a web page is above browser.file_max_bytes, sealed",
        "{over}"
    );
    // A month asked for: kept at most 7 days.
    let now = relay.now();
    let up = page_put(&mut friend, sealed_max, &ko, now + 30 * DAY_MS).await;
    assert_eq!(up["op"], "ok", "{up}");
    assert_eq!(up["expires_at"], now + 7 * DAY_MS, "{up}");

    // The same device over an app's connection: the apps' limits.
    drop(friend);
    let mut app = relay.connect(&kf, Mode::Pull).await;
    let slot = app
        .blob_put(SEALED_16K * 4, &[id_of(&ko)], now + DAY_MS)
        .await
        .unwrap();
    assert!(slot.expires_at <= now + 7 * DAY_MS);
}

#[tokio::test]
async fn a_page_upload_is_held_to_the_relay_total_storage_cap() {
    let mut cfg = config();
    cfg.browser.file_max_bytes = 900;
    let sealed = batonly_core::blob::ciphertext_len(900).unwrap();
    cfg.limits.blob_max_size = sealed;
    cfg.limits.blob_bytes = 10_000;
    cfg.blobs.max_total_bytes = Some(sealed + 1);
    cfg.validate().unwrap();
    let relay = Relay::with_config(cfg).await;
    let (ka, kb, ko) = (
        key("friend page total A"),
        key("friend page total B"),
        key("owner computer total"),
    );
    let mut owner = relay.connect(&ko, Mode::Pull).await;
    owner.peers_allow(&id_of(&ka)).await.unwrap();
    owner.peers_allow(&id_of(&kb)).await.unwrap();
    let mut first = page(&relay, &ka).await;
    let mut second = page(&relay, &kb).await;
    for p in [&mut first, &mut second] {
        let a = ask(
            p,
            "peers.allow",
            serde_json::json!({ "device_id": id_of(&ko).to_string() }),
        )
        .await;
        assert_eq!(a["op"], "ok", "{a}");
    }
    let now = relay.now();
    let up = page_put(&mut first, sealed, &ko, now + DAY_MS).await;
    assert_eq!(up["op"], "ok", "{up}");
    // A second page, within its own device quota, is over the relay cap.
    let over = page_put(&mut second, sealed, &ko, now + DAY_MS).await;
    assert_eq!(over["op"], "err", "{over}");
    assert_eq!(over["code"], "relay.quota_exceeded", "{over}");
    assert_eq!(
        over["message"], "this relay's blob store is full; try again later",
        "{over}"
    );
}

#[tokio::test]
async fn the_file_limits_come_from_browser_settings_and_the_shorter_lifetime_wins() {
    let mut cfg = config();
    cfg.browser.file_max_bytes = 100;
    cfg.browser.file_max_ttl_secs = 3600;
    let relay = Relay::with_config(cfg).await;
    let (kf, ko) = (key("friend page 4"), key("owner computer 4"));
    let mut owner = relay.connect(&ko, Mode::Pull).await;
    owner.peers_allow(&id_of(&kf)).await.unwrap();
    let mut friend = page(&relay, &kf).await;
    let a = ask(
        &mut friend,
        "peers.allow",
        serde_json::json!({ "device_id": id_of(&ko).to_string() }),
    )
    .await;
    assert_eq!(a["op"], "ok", "{a}");
    let now = relay.now();
    let over = page_put(&mut friend, 24 + 100 + 16 + 1, &ko, now + DAY_MS).await;
    assert_eq!(over["code"], "relay.too_large", "{over}");
    let up = page_put(&mut friend, 24 + 100 + 16, &ko, now + DAY_MS).await;
    assert_eq!(up["expires_at"], now + 3_600_000, "{up}");

    // And limits.blob_max_ttl, when shorter, bounds a page too.
    let mut cfg = config();
    cfg.limits.blob_max_ttl = 600;
    let relay = Relay::with_config(cfg).await;
    let mut owner = relay.connect(&ko, Mode::Pull).await;
    owner.peers_allow(&id_of(&kf)).await.unwrap();
    let mut friend = page(&relay, &kf).await;
    ask(
        &mut friend,
        "peers.allow",
        serde_json::json!({ "device_id": id_of(&ko).to_string() }),
    )
    .await;
    let now = relay.now();
    let up = page_put(&mut friend, 40, &ko, now + DAY_MS).await;
    assert_eq!(up["expires_at"], now + 600_000, "{up}");
}

#[test]
fn the_defaults_align_with_the_phase_three_file_contract() {
    let c = Config::default();
    assert_eq!(
        c.browser.file_max_bytes,
        batonly_core::file::FRIEND_FILE_MAX_BYTES
    );
    assert_eq!(c.browser.file_max_bytes, 64 * 1024 * 1024);
    assert_eq!(c.browser.file_max_ttl_secs, 7 * 86_400);
    let sealed_max =
        batonly_core::blob::ciphertext_len(batonly_core::file::FRIEND_FILE_MAX_BYTES).unwrap();
    assert_eq!(c.browser.file_max_sealed(), sealed_max);
    assert!(sealed_max <= c.limits.blob_max_size);
    assert_eq!(
        c.blobs.max_total_bytes,
        Some(batonly_core::file::FRIEND_STORAGE_TOTAL_BYTES)
    );
    assert_eq!(c.blobs.max_total_bytes, Some(10 * 1024 * 1024 * 1024));
}
