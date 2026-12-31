# Relay API

The relay is a WebSocket server with a durable mailbox per device. Both A's app and B's connector dial out to it. It authenticates devices by their Ed25519 keys, routes envelopes by device ID, holds them until the recipient acks, and hands out pre-signed URLs for blobs. It never holds a decryption key. The same binary serves the free hosted relay and self-hosted relays; the mailbox backend is SQLite in MVP, behind a trait so NATS JetStream can be added later (#10).

Schemas: [schemas/relay-client-frame.schema.json](schemas/relay-client-frame.schema.json) (client to relay) and [schemas/relay-server-frame.schema.json](schemas/relay-server-frame.schema.json) (relay to client), with one example per frame in [examples/](examples/). Implementation: `crates/batonly-relay` (the server, #10) and `crates/batonly-relay-client` (the device side: client, pairing, blob transfers, frames).

## Connection

- URL: `wss://<relay host>/v1/ws`, WebSocket subprotocol `batonly.relay.v1`. TLS is required except on loopback for tests.
- Frames are WebSocket **text** frames, each one JSON object with an `op` field. Maximum frame size: 393,216 bytes ([envelope.md § Size limits](envelope.md#size-limits)).
- Requests from the client carry `rid`, a client-chosen string of 1 to 128 bytes, unique on that connection. A frame without a usable `op` or `rid` closes the connection with 4000. The relay answers each with `ok` or `err` carrying the same `rid`, in the order the requests arrived.
- One live connection per device. A new authenticated connection for a device closes the older one with close code 4009. Stream connections (`/v1/stream`, [Streams](#streams-mode-3)) are exempt.
- The client sends a WebSocket ping every 30 s. The relay closes a connection with no traffic for 90 s. A browser connection is pinged by the relay instead ([Browsers](#browsers)).
- `auth`'s optional `client` is the same constant, `batonly`, from every device: A's app and CLI and B's connector send it alike, with no version, so the field itself carries neither a device's role nor its build (RL-02). The role is still inferable from the `ttl` groups a device sends and from the direction of its traffic ([What the relay can and cannot see](#what-the-relay-can-and-cannot-see)).

```
relay  → {"op":"hello","v":1,"versions":[1],"relay_id":"relay.batonly.ai","nonce":"<32 bytes b64u>","time":1762956120000,"limits":{…}}
client → {"op":"auth","rid":"1","device_id":"<id>","ts":1762956120400,"versions":[1],"client":"batonly","mode":"push","window":32,"sig":"<b64u>"}
relay  → {"op":"ok","rid":"1","session":"<opaque>","queued":3,"seen_from":"203.0.113.7"}
relay  → {"op":"deliver","cursor":1081,"env":{…}}            (queued envelopes, then new ones as they arrive)
client → {"op":"ack","rid":"2","cursors":[1081]}
relay  → {"op":"ok","rid":"2"}
```

### Browsers

Added in #1410 (N12 of the Phase 2D note): a web page (the friend's page) may connect to `/v1/ws` and `/v1/stream` like an app, with four differences. A *browser connection* is one whose WebSocket upgrade carries an `Origin` header; the apps and the connector send none and are served as before.

- **Which pages.** The relay's `[browser] origins` lists the exact origins whose pages may connect (`https://pair.batonly.ai` on the hosted relay; empty by default, so a self-hosted relay refuses every browser until its operator lists a page). An upgrade whose `Origin` is not listed (another site, `null`, more than one `Origin`) gets HTTP 403 before anything else is checked or counted, so it creates no device and uses none of its address's limits. `Origin` proves nothing about a program that is not a browser; it stops other web pages from using their visitors' browsers to reach the relay, and it selects the rules below.
- **The keepalive.** A page's script cannot send WebSocket pings, so after `auth` on `/v1/ws` the relay pings a browser connection every 30 s (`[browser] ping_ms`). The browser answers by itself, and the answer counts as traffic for the 90-second idle rule. It is no request, so it uses none of the device's limits (`control_ops_per_min` and the rest). A page whose browser stops answering (a background tab the phone suspended) is closed after 90 s like any idle connection; the page reconnects and catches up when it is shown again.
- **New devices.** A device whose first `auth` comes over a browser connection counts against the browser count of new devices per address, apart from the apps' `new_devices_per_ip_per_hour` ([Limits](#limits)).
- **Files** (added in #1411, N12 and N22). A page uses `blob.put` and `blob.get` like an app and transfers with the same pre-signed URLs ([Blobs](#blobs)). On a browser connection `blob.put` is held to a friend's file: a sealed `size` above `[browser] file_max_bytes` (64 MiB by default, any file type) gets `relay.too_large`, and `expires_at` is clamped to `[browser] file_max_ttl_secs` (7 days) or `limits.blob_max_ttl`, whichever is shorter. `blob.get` is not bounded by it: a piece the owner's computer uploads for the page is held to `limits.blob_max_size`. The file store accepts a request that carries an `Origin` only from a page in `[browser] origins`: the memory backend answers such a page with `Access-Control-Allow-Origin` and its preflight (`OPTIONS`) for `GET` and `PUT` with at most `Content-Type`, and any other page with HTTP 403, before the URL is checked; an S3 bucket gets the same rule from its cross-origin setting ([self-hosting.md § `[browser]`](../self-hosting.md#browser)). These limits are not advertised in `hello`: the page checks the friend-file cap itself before it seals a file.
- **Browser devices do not pile up** (#1412). The relay keeps, for each device, whether its first `auth` came over a browser connection (a *browser device*; a device keeps what it was, whatever later connections carry), the time of its last `auth` on `/v1/ws`, and since when no other device has had it on its allowlist. Each sweep removes a browser device when either holds:
  - no other device has had it on its allowlist for **14 days**: it never got in, was removed, or was replaced. A new device counts from its first `auth`; one taken off its last allowlist counts from the first sweep after that, so never early. Its own allowlist does not count, and `peers.allow` by another device stops the count at once;
  - it has not signed in (`auth` on `/v1/ws`) for **180 days**, whatever allowlists it is on.

  Removal is a [`device.purge`](#devicepurge) done by the relay: the mailbox (waiting envelopes are dropped without an `expired` notice), allowlist, open pairing tokens, de-dup entries, streams and uploaded blobs go, and the device leaves every other device's allowlist. A device with a live `/v1/ws` connection is skipped. Each removal checks both rules again in one transaction and only if the device has not signed in since it was read, so a device that signs in at that moment stays, and so does one another device allows at that moment under the 14-day rule (the 180-day rule holds whatever its allowlists); an `auth` that found the device just before it was removed gets `relay.unavailable` and close 1000. The times are kept with the mailbox, so a restart does not start them over. The same key can come back only as a new device: with an empty mailbox, its old files doomed, and counted as a new device per address (the browser count when it comes back from a page, the apps' count and an app's device without `Origin`). This is housekeeping: the relay forgets an idle browser device, and that does not end a friend's access. The owner's connector sends `peers.allow` again for a verified paired peer that the relay's allowlist lacks (`resend_missing_allows`, #489), so an owner whose app still lists the pair lets the key in again. Ending a friend's access is the owner's doing: the grant (it ends 90 days after the last card, [grant.md](grant.md)) and removing the friend, not this sweep. A device of the apps (no `Origin` at its first `auth`) is never removed by these two rules; it has its own, 12 months without a sign-in ([Devices of the apps](#devices-of-the-apps-12-months)). `batonly_relay_browser_devices_removed_total` counts removals.

### Devices of the apps: 12 months

Added in #1666 (C77). The relay removes a device of the apps (one whose first `auth` came without an `Origin`: the desktop app, the CLI, the connector) that has not signed in on `/v1/ws` for **365 days** (`APP_SILENT_DAYS`, `crates/batonly-relay/src/app_cleanup.rs`), counted from its last `auth`. A device with no sign-in on record (a row from before sign-ins were recorded) counts from the first sweep that finds it. The time is fixed, not a setting.

Removal is the same [`device.purge`](#devicepurge) as for a browser device, with the same checks: each removal checks again in one transaction that the device has not signed in since it was read, and an `auth` that found the device just before it was removed gets `relay.unavailable` and close 1000. A device with a live `/v1/ws` connection is not removed: it is connected now, so a sweep that finds it silent records now as its last sign-in (the relay records a sign-in only at `auth`). What still waits for a removed device goes too: envelopes sent in its last days are dropped without an `expired` notice. The times are kept with the mailbox, so a restart does not start them over. A relay clock that jumps forward by more than 365 days removes every such device that is offline; the relay has no other clock to check against. `batonly_relay_app_devices_removed_total` counts removals.

The key belongs to the computer and stays in its own key store, so a computer that comes back signs in with the same key and the relay makes its record again (an empty mailbox; counted as a new device per address). Nobody pairs again: the pairs are kept on the computers. On each connection, the connector and the apps put back on their own allowlist every verified paired device the relay lacks (`resend_missing_allows`, #489; a key still waiting for its re-check is left out), and the friend's page sends `peers.allow` for the owner's computer after every sign-in. `peers.allow` takes a device the relay has no record of, so a friend whose side connected at any time after the removal already has the computer back on its allowlist when it returns, and the returning computer's own connection puts its friends back on its own. Only a friend whose side has not connected since the removal refuses what the returning computer pushes to it (`relay.not_allowed`), until that friend's next connection. The sender holds those envelopes and pushes them again with a growing wait (5 s doubling to 5 minutes), sealing each again with a fresh time under the same ID before it falls out of the 15-minute clock window. The connector keeps trying what waits until the friend takes it or its lifetime ends, but seals nothing new for that friend after an hour of refusals or with 500 envelopes waiting; the desktop app and the CLI drop what waits for a friend that has refused for an hour or has 500 waiting. The removal deletes the computer from every other device's allowlist, so a friend that never connects again has no relay entry naming it; the friend keeps the pair in its own store. On that friend's next connection, `resend_missing_allows` adds the computer back, and if the computer is still removed then, that makes a relay entry naming a device the relay has no record of. Such an entry lets nothing in until that key signs in again.

## Device auth

1. On connect the relay sends `hello` with a fresh 32-byte random `nonce`, its `relay_id` (the host name the client dialled), the versions it speaks, its clock (`time`, ms) and its [limits](#limits).
2. The client answers with `auth` within 10 s, or the relay closes with 4001.
3. `sig = Ed25519-Sign(sk, "batonly-relay-auth-v1" || 0x0A || JCS({"device_id":…,"nonce":…,"relay_id":…,"ts":…}))`. The client MUST use the `relay_id` it expects (the host it dialled), not one copied blindly from `hello`, so a signature for one relay cannot be replayed at another.
4. The relay checks: `nonce` is the one it sent on this connection, `|ts − time| ≤ 5 min`, strict Ed25519 verification against `device_id` (which is the public key), and a common version. On failure it answers `err` with `relay.auth_failed` or `relay.unsupported_version` and closes with 4001 or 4002.
5. There are no accounts. The first successful `auth` from a device creates its mailbox and empty peer allowlist. The relay MAY rate-limit new devices per IP (an IPv6 client counts per /64) and successful `auth`s per device ([Limits](#limits)); over either limit it answers `relay.rate_limited` with `retry_after_ms` and closes with 4008.
6. `mode` is `push` (default: the relay sends `deliver` frames) or `pull` (the client calls `fetch`). `window` (1–128, default 32) caps how many envelopes the relay has `delivered` but not yet acked on this connection.

If the device's clock is more than 5 minutes from the relay's `time`, the client SHOULD warn its user, because peers will also reject its envelopes ([envelope.md § Receiving](envelope.md#receiving)).

`auth`'s `ok` on `/v1/ws` may carry `seen_from` (added in C74, #1622): the address the relay works out for this client, as text, IPv4 or IPv6 (an IPv4 address inside IPv6 is given as IPv4). It is absent from older relays, from `/v1/stream`'s `ok`, and when the relay cannot believe the address it has: a loopback peer that sends `X-Forwarded-For` while `behind_proxy` is off and no proxy ranges are trusted (#492), whose address would be a proxy on the relay's host, shared by all its clients. Clients that do not know it ignore it.

## Who is asking

Added in C74 (#1622). `GET /v1/whoami` answers the client's address as the relay sees it, so a device can learn the public address of the network it is on (B's connector refuses lookups of its home's own address with it, [connector.md](../dev/connector.md)):

```
GET /v1/whoami  →  200 {"seen_from":"203.0.113.7"}
```

- The address is the one the relay uses for its limits and connection log ([Limits](#limits)): `CF-Connecting-IP` only from a trusted proxy address, the last `X-Forwarded-For` entry behind `behind_proxy`, else the TCP peer; a spoofed header from anywhere else is not read.
- **IPv4 only:** a client the relay sees on IPv6 gets `{"seen_from":null}`. A client that wants its IPv4 address asks over IPv4 (the connector resolves the relay's name to its IPv4 addresses only for this request).
- Nothing else is in the answer: no headers echoed, no cookies. It carries `Cache-Control: no-store, private` and no `Access-Control-Allow-Origin`, so no cache keeps it and no web page can read it.
- `GET` only (any other method: 405). It needs no `auth`, and is limited per client address with the WebSocket upgrades (`limits.upgrades_per_ip_per_min`; over it, 429 with `Retry-After`). A client with no address, and the #492 case above, get 400 and no address. When the TCP peer is the client, the answer carries `Connection: close` like every plain HTTP answer.
- The relay does not log the address it answers.

A relay without it answers 404; a client then learns nothing and carries on.

## Operations

All requests below need an authenticated connection; before `auth` the relay answers `relay.unauthenticated`.

### push

```json
{"op":"push","rid":"7","env":{"h":{…},"ct":"…","sig":"…"},"pair_token":"<optional>"}
```

The relay accepts the envelope when all of these hold, otherwise it answers `err` with the code in brackets:

1. Frame and header shape and sizes are valid (`relay.bad_request`, `relay.too_large`). The envelope object has exactly `h`, `ct` and `sig`, and no object in it repeats a key. `h.to` differs from `h.from`: a device cannot push to itself (`relay.bad_request`). The envelope is at most `max_frame` − 1,024 bytes, so it fits in one `deliver` frame (`relay.too_large`).
2. `h.v` is supported (`relay.unsupported_version`).
3. `h.from` equals the authenticated device (`relay.forbidden`).
4. The relay SHOULD verify `sig` (`relay.bad_signature`); it is cheap and keeps junk out of mailboxes.
5. `|h.ts − now| ≤ 15 min` (`relay.clock_skew`), and `expires_at` (below) is in the future: an envelope that is already dead on arrival is refused (`relay.bad_request`).
6. The recipient `h.to` has `h.from` on its allowlist, **or** `pair_token` matches an open pairing token of `h.to` (six-word or invite, [pair.open](#pairopen-and-pairclose)) that has uses left and has not expired (`relay.not_allowed`). The relay gives the same error whether `h.to` does not exist or has not allowed the sender, so device IDs cannot be probed. **A token admits any envelope from any sender, whatever its type**: the relay checks only the token and cannot see the type, which is sealed. What bounds a token is the recipient's own refusal: a device admits from a sender it has not paired with only the handshake messages its open session or invite expects, and drops everything else unanswered ([envelope.md § Receiving](envelope.md#receiving), rule 4; [invite.md § Not admitted](invite.md#not-admitted-n4)). Each push the relay stores on a token uses one of its uses; a refused push, a relay duplicate and a push from a sender the recipient already allows use none.
7. The recipient's mailbox has room (`relay.mailbox_full`, with `retry_after_ms`), and the sender is within its rate limits (`relay.rate_limited`, with `retry_after_ms`). The push rate is charged once rules 1–3 pass, before the signature is checked, so refused pushes count too.

Rules 6 and 7 (room), the de-dup check and the store itself run in one storage transaction. An `err` answer to a push, `relay.internal` included, therefore means the relay did not store this push: `relay.internal` is answered only when that transaction did not commit. (It says nothing about an earlier push of the same envelope whose answer was lost.)

Errors the client causes on its own count toward the violation budget behind close code 4008 (more than 30 in a minute): `relay.bad_request`, `relay.unauthenticated`, `relay.auth_failed`, `relay.unsupported_version`, `relay.forbidden`, `relay.bad_signature`, `relay.too_large` and `relay.rate_limited` (the client's own limits). Answers that depend on the recipient (`relay.not_allowed`, `relay.mailbox_full`), on the client's clock (`relay.clock_skew`) or on the relay (`relay.internal`, `relay.unavailable`) do not. After `relay.not_allowed` or `relay.mailbox_full` for a recipient, a client SHOULD stop flushing its outbox to that recipient and retry later with backoff instead of pushing the rest of the queue at it.

On success:

```json
{"op":"ok","rid":"7","id":"<h.id>","expires_at":1763215320000,"duplicate":false}
```

`expires_at` is `min(h.ts + h.ttl·1000, now + max_ttl)`: the relay never holds an envelope longer than its own maximum, even if the header asks for more. A push whose `(from, id)` the relay already holds in its de-dup set returns `ok` with `duplicate: true` and changes nothing. The relay keeps an envelope's `(from, id)` while the envelope waits, and once it leaves the mailbox (the recipient acks it, purges its mailbox with it inside ([device.purge](#devicepurge)), or it expires on the relay) for one more hour at most (pairing-NEW-3). The hour counts from the ack or purge, or from `expires_at` if that came first. That hour covers a sender re-pushing an envelope whose `ok` it lost with a connection: rule 5, checked before de-dup, accepts the same bytes only while `h.ts` is within 15 minutes of the relay's time, so for at most 30 minutes after the relay first stored them. A copy pushed later is stored and delivered again, and a recipient that committed the first copy drops it, because its seen set keeps `(from, id)` until the envelope's lifetime ends ([envelope.md § Replay protection](envelope.md#replay-protection)). A sender that sends a request again after an `expired` notice uses a new envelope with a new `id`.

### deliver (relay to client)

```json
{"op":"deliver","cursor":1081,"env":{…}}
{"op":"deliver","cursor":1082,"notice":{"type":"expired","id":"<envelope id>","to":"<device id>","expired_at":1763215320000}}
```

`cursor` is the relay's per-mailbox position, a positive integer that increases with each item stored in this device's mailbox. In `push` mode, after `auth` the relay sends every queued item in cursor order, then new items as they arrive, keeping at most `window` items unacked. Each item sent becomes `delivered`. When the connection closes, every `delivered` item that was not acked returns to `queued` and is sent again on the next connection. A client relies on the window: it keeps the deliveries that arrive while it waits for an answer, and closes the connection as a protocol error when more wait unread than the window it asked for (the reference client allows 8 more).

### fetch (pull mode)

```json
{"op":"fetch","rid":"3","after":1080,"limit":50}
→ {"op":"ok","rid":"3","items":[{"cursor":1081,"env":{…}},…],"more":false}
```

Returns up to `limit` (1–100) queued or delivered-but-unacked items with `cursor > after`. Items returned are `delivered`. The answer is never larger than `max_frame`: the relay stops early and sets `more: true` when the next item would not fit, and always returns at least one item when one is waiting. `fetch` is rate-limited per device (`fetch_per_min`, `relay.rate_limited`). Used by the CLI and by tests; the desktop app and the connector use `push` mode.

### ack

```json
{"op":"ack","rid":"9","cursors":[1081,1082]}
```

Deletes the items from the mailbox (`acked`). Acking an unknown or already-acked cursor is not an error. The client acks only after the rules in [envelope.md § Receiving](envelope.md#receiving), including for envelopes it decided to drop.

### peers.allow, peers.remove, peers.list

```json
{"op":"peers.allow","rid":"4","device_id":"<id>"}
{"op":"peers.remove","rid":"5","device_id":"<id>"}
{"op":"peers.list","rid":"6"}  →  {"op":"ok","rid":"6","peers":["<id>",…]}
```

The allowlist says which senders may push to this device. A device cannot allow itself (`relay.bad_request`). Pairing adds the peer; revoking a grant or unpairing removes it. Removing a peer does not delete envelopes from it that are already queued.

### pair.open and pair.close

```json
{"op":"pair.open","rid":"8","token":"<b64u 32 bytes>","expires_at":1762957020000,"max_uses":5}
{"op":"pair.open","rid":"8","kind":"invite","token":"<b64u 32 bytes>","expires_at":1763042400000,"max_uses":10}
{"op":"pair.close","rid":"9","token":"<b64u>"}
```

An open pairing token lets a device that is not on the allowlist push to this device, for at most `max_uses` pushes and until `expires_at` ([push](#push), rule 6). The token is derived from the link's secret ([pairing.md § Handshake](pairing.md#handshake), [invite.md § Notation](invite.md#notation)), so the relay never learns the secret. `pair.close` ends it early; closing an unknown or already-closed token is not an error. `kind` (added for Phase 2D, #1406) says which link the token is for; the relay keeps it with the token:

| `kind` | Link | `expires_at` | `max_uses` | Live tokens per device | Closing |
| --- | --- | --- | --- | --- | --- |
| absent or `pair` | Six-word pairing, handshake 2 ([pairing.md](pairing.md)) | After now, at most 15 minutes ahead | 1 to 5 | No limit of its own (`pair_open_per_hour` applies) | Completing pairing SHOULD close it ([pairing.md § Steps](pairing.md#steps), step 7) |
| `invite` | Invite link, handshake 3 ([invite.md](invite.md)) | After now, at most 24 hours and 5 minutes ahead | 1 to 10 | 20 (one more gets `relay.quota_exceeded`) | The inviter leaves it open until it expires, also after the link is spent or withdrawn, so that a later device's request still reaches the inviter, who answers it with its own reason; the relay's own refusal cannot tell those apart, by design (RL-6) |

The numbers are the relay's checks of [invite.md § Values](invite.md#values) (the six-word lifetime is 15 minutes, as today: Sam's decision on Question S2, standing as of 14 Dec 2026). An `expires_at` or `max_uses` outside its row, or another `kind`, gets `relay.bad_request`. (The relay reads `kind: null`, which the schema does not allow, as an absent `kind`.) A frame with no `kind`, as every client before Phase 2D sends, keeps exactly the limits it had. A relay that predates `kind` ignores it (unknown fields are ignored) and refuses an invite token's `expires_at` with `relay.bad_request`, which is how an inviter learns that its relay cannot hold invite links ([invite.md § Steps](invite.md#steps), 1). Each `pair.open` counts toward `pair_open_per_hour` whatever its `kind`. The relay keeps for each token the token itself, its owner device, `kind`, `expires_at` and the uses left, in its own data file, and deletes it at expiry, when its uses run out, at `pair.close` and at `device.purge`; it never holds a token past its expiry.

### Blobs

```json
{"op":"blob.put","rid":"10","size":1048856,"readers":["<device id>"],"expires_at":1795096920000}
→ {"op":"ok","rid":"10","blob_id":"<uuidv7>","url":"https://…","method":"PUT","url_expires_at":1794493020000,"expires_at":1795096920000}
{"op":"blob.get","rid":"11","blob_id":"<uuidv7>"}
→ {"op":"ok","rid":"11","url":"https://…","url_expires_at":1794492420000,"size":1048856,"expires_at":1795096920000}
{"op":"blob.delete","rid":"12","blob_id":"<uuidv7>"}
→ {"op":"ok","rid":"12"}
```

Devices never hold storage credentials: the relay hands out short-lived pre-signed URLs and stores only ciphertext; the key is in the envelope ([envelope.md § Blobs](envelope.md#large-payloads-and-blobs)). Examples: `relay-client-frame.blob-put.valid.json`, `relay-client-frame.blob-get.valid.json`, `relay-server-frame.blob-put-ok.valid.json`, `relay-server-frame.blob-get-ok.valid.json`.

- **`blob.put`** asks for an upload slot. `size` is the exact ciphertext size (40, an empty blob, to `limits.blob_max_size`; `relay.bad_request` below, `relay.too_large` above). `readers` lists 1 to 8 distinct devices (the relay's `max_readers`), never the uploader itself (`relay.bad_request`), that may download it besides the uploader; each MUST be on the uploader's allowlist (`relay.not_allowed` otherwise), so the store serves paired devices only. `expires_at` (ms) must be in the future; the relay clamps it to now + `limits.blob_max_ttl` and answers with the clamped value. The relay records the blob against the uploader's quota (`limits.blob_bytes` and `limits.blob_items`, counting every blob it may still hold in storage; `relay.quota_exceeded` otherwise), and against the relay-wide quota (`blobs.max_total_bytes` in its config, 10 GiB by default, not advertised, counted the same way; also `relay.quota_exceeded`, #145), assigns a random UUIDv7 `blob_id`, and answers with a `PUT` URL that accepts exactly `size` bytes until `url_expires_at` (15 minutes by default, never past the blob's expiry). The uploader sends the object with one `PUT` and `Content-Length: size`; a body of another size is refused by the store. An upload URL is for one object: on the memory backend a second `PUT` gets 409 while the first is in flight or when its bytes differ from the stored object's, and succeeds without change when they are the same (a client retrying an upload whose answer it lost, #200; S3 simply overwrites). The relay reads the whole repeated body and compares SHA-256 hashes in constant time before answering.
- **`blob.get`** gives the uploader, or a listed reader that is still on the uploader's allowlist (so unpairing revokes access), a `GET` URL valid for 5 minutes by default (never past the blob's expiry), with the ciphertext `size` so the reader can refuse a mismatched reference before downloading. An unknown, expired or deleted blob gets `relay.not_found`, from the moment `expires_at` passes, whether or not the sweeper has run. Any other device gets the same `relay.not_found`, so it cannot learn whether the blob exists (#145; before, `relay.forbidden`).
- **`blob.delete`** lets the uploader delete a blob (`relay.not_found` if already gone): from then on `blob.get` answers `relay.not_found`. A listed reader that tries gets `relay.forbidden`; any other device gets `relay.not_found` (#145).
- **Expiry and deletion:** an expired, deleted or purged (`device.purge`) blob is *doomed*. Its upload URL dies `put_url_ttl_secs` after `blob.put` (or at the blob's expiry if sooner), but S3 checks a URL's expiry when a request starts, not when its body ends, so an upload started just before may keep arriving. A doomed blob therefore keeps counting toward the uploader's quota until the upload grace (`upload_grace_secs`, default 960 s: the client's 15-minute transfer limit plus slack) has passed after its URL died; only then does the sweeper delete the object. It keeps the record as a tombstone, still counted, for one more grace, deletes the object a second time in case an even slower upload landed, and only then forgets the record. So a replayed upload URL cannot leave an untracked object behind, and a storage failure never leaves an object unrecorded. The blob sweep runs apart from the mailbox sweep, so slow storage never delays envelope expiry; it deletes a few objects at a time within a time budget, stops at the first storage failure, and retries a failed object later with a backoff doubling from 1 minute to 1 hour; a delete cut off by the time budget is simply tried again next sweep. **An S3 bucket MUST have a lifecycle rule** that expires every object after `blob_max_ttl` plus a day (8 days by default). It is the backstop for an upload that outlives both deletes, a lost blob database and a relay that is gone; without it such objects live for ever.
- **Rate:** `blob.put`, `blob.get` and `blob.delete` share `limits.blob_ops_per_min` per device (burst twice that; `relay.rate_limited`).
- **Transfer limits (memory backend):** each signed transfer has a deadline from its headers to its last byte: 60 s plus its size at `blobs.transfer_min_rate` (default 8 KiB/s), never more than `upload_grace_secs` (default 960 s, the client's 15-minute transfer limit plus slack). So a small blob gets less than the client's 15 minutes: on a link slower than 8 KiB/s, a 1 MiB blob (188 s) can be cut where the client would have kept waiting. An upload whose body has not all arrived by then gets `408` and must start again with a new slot (#145). A download answers `Connection: close` (behind a proxy too), and its connection is closed at the deadline if the relay has not finished writing it by then (#200). Each URL signs an opaque tag of the device it was issued to, and one device may have at most `blobs.max_transfers_per_device` (default 8) uploads and downloads in flight together; one more gets `429` with `Retry-After` before any body is read. An upload sends `Expect: 100-continue` and holds its body back until `100 Continue` (or 1 s), so on a direct connection a refusal comes before the body. A proxy may not pass `Expect` on: Cloudflare does not (checked 2026-11-16, the staging relay's operations guide, § Connection limits (private relay-operations repository)), so there a refusal costs about 1 s and part of the body before it arrives, still as the relay's own status. `BlobHttp` retries a `429` after its `Retry-After` (1 to 60 s) plus up to half as much again at random, and a request that fails after connecting but before any answer (a reset) or gets a gateway error (`502`, `503` honouring its `Retry-After`, `504`, or Cloudflare's `520` to `524`) with a backoff from 1 s to 30 s, at most 5 times, and a connect that gets no answer within the 15 s connect timeout (shared among the host's addresses) twice more after about 1 s (any other connect failure, TLS included, fails at once; the connect timeout covers TCP only, so a stalled TLS handshake is bounded by the transfer limit); all within its 15-minute transfer limit; a download URL (5 minutes) that expires meanwhile is replaced once by a fresh `blob.get`. An upload URL lasts as long as that limit (15 minutes), so a retried upload can still end in `403` and needs a new slot. Both limits are the relay's own and not advertised in `hello`. With the S3 backend, transfers go straight to the storage provider and its own limits apply. The memory backend loses its objects on restart; it then dooms the records it still has, so those blobs answer `relay.not_found`.
- **URL handling:** a pre-signed URL is a bearer credential while it lives. Neither relay nor client logs it. A client fetches it only if it is `https` (plain `http` only to a loopback relay's own host), its host is not, and does not resolve to, a loopback, private or otherwise non-public address, unless the host is the relay's own host (as dialled, by address or by name, such as a tailnet name) or a configured storage origin's host, either of them only when it is itself private-looking (a loopback or private IP literal, `localhost`, a `*.ts.net` or `*.local` name; a public name, relay or pinned origin, keeps only its public addresses), and, when the client is configured with storage origins, its origin is one of them. Storage origins are set in B's `connector.toml` (`blob_origins = ["https://…"]`) and for A's app and CLI in `BATONLY_BLOB_ORIGINS` (origins separated by commas or spaces); each is `https://host[:port]` (plain `http` only to this computer; no `*` in the host, and a port, if given, from 1 to 65535), white space around an entry is dropped, an entry that is not refuses the config (B) or every transfer (A) instead of being skipped, and a relay that serves blobs itself must then be listed too. A value that is set but has no origin in it is refused too: on A, a `BATONLY_BLOB_ORIGINS` with separators and no origin (`","`, as a shell leaves `"$A,$B"` with both unset) refuses every transfer with a message saying there is no origin in it; on B, a `blob_origins` entry that is empty or white space refuses the config. Unset, empty or white space only (A), or no `blob_origins` or `[]` (B), means none configured. With none configured (the default) the relay may name any public `https` host (RL-09; [mvp-decisions.md](../mvp-decisions.md#security-compromises-from-the-threat-model) S11). Link-local addresses (cloud metadata) are never fetched. Clients do not follow redirects and read at most the expected number of bytes. Upload URLs sign `content-length`, so the store refuses any other size. S3 download URLs sign `response-content-type=application/octet-stream` and `response-content-disposition=attachment`, so the store answers a download as a file of opaque bytes whatever headers the upload carried; the memory backend always answers `application/octet-stream`.
- **Backends:** S3-compatible storage (Cloudflare R2, MinIO, AWS S3) through SigV4 query-string pre-signing, or, for tests and trying a relay out, the relay's own memory, served under `/v1/blobs/{id}` with HMAC-signed URLs of the same shape, which it honours only while the blob is live; a relay whose `relay_id` is not loopback must set `blobs.public_url` for it, and its config check refuses a loopback one. No multipart upload in v1: one `PUT` per blob, at most `blob_max_size` (128 MiB by default). The `PUT` MUST carry `Content-Length` equal to the slot's `size`: a chunked upload is refused (the memory backend answers `411`, a different length `403`, as S3 does). Memory-backend downloads are `Cache-Control: no-store, private`, so a CDN in front of the relay keeps no copy.

**Decided (#12, 2026-11-12):** upload slots come from the relay, so devices never hold storage credentials and the relay can enforce size, readers, quota and lifetime per device; the alternative (each device holding scoped storage keys) would need a credential service and could not enforce per-device quotas.

### device.purge

`{"op":"device.purge","rid":"13"}` deletes this device's mailbox, allowlist, open pairing tokens and uploaded blobs, takes the device off every other device's allowlist, then closes the connection. Used on uninstall. Its connection-log rows stay until they age out ([metadata rules](#what-the-relay-can-and-cannot-see)). The envelopes waiting in the mailbox are dropped without an `expired` notice to their senders, and their `(from, id)` de-dup entries end at most an hour later, as after an ack ([push](#push)). Uploaded objects are deleted by the blob sweeper after the upload grace (about half an hour at defaults), not by the call itself. A client offers it as "Erase my relay data" (`batonly relay erase`, #561). The client takes each relay in turn: the relays its pairs use, and every relay named by a relay allowlist change it still has to make. For each relay it first sends `pair.remove` to that relay's paired devices (waiting at most 10 s), then calls `device.purge`, and forgets those pairs and ends their open tasks only after that relay answered `ok`. A refused or unreachable purge changes nothing locally for that relay, and there is no queue to erase later. If some relays were erased and some were not, the result is `partly_erased` (it names what was done and each failed relay with its code and whether the purge was sent; when no relay was erased and several failed, every one is named); the failed relays' pairs are kept and running it again plans only those. A device with no pair and no pending change has no relay of its own: the caller must name one (`--relay URL` on the CLI, else `relay_unknown`), and it is never picked silently. The client binds a confirmation to one preview (`plan_id`, over the pairs and relays): if they changed since, the answer is `preview_changed` and the caller asks again. Paired devices keep what they already received.

## Streams (Mode 3)

Added in #22 for Mode 3 ([mode3.md § 3](mode3.md#3-the-stream-relay-feature), which is normative for the stream; this section is the relay's side). A stream is a spliced, byte-counted pipe between two devices that allow each other: the relay pairs two connections and forwards their binary frames unchanged. It knows nothing of what is inside (keys, frame types, offsets).

- **Advertised:** a relay that serves streams lists `"stream"` in `features` in `hello` (`["stream"]`, or `["stream","blobs"]` with a blob backend), with `stream_url` (where the endpoint is) and the `limits.stream_*` below. `stream_url` is `[stream] url` from the relay's config when set (another host of the same domain, for example one that bypasses Cloudflare), otherwise the client's `Host` header (the host it dialled) with the path `/v1/stream`; a proxy in front of the relay that rewrites `Host` must have `[stream] url` set. A client checks its host as mode3.md § 3.1 says. Without the feature, there is no `/v1/stream` (404) and no `stream_url`. Examples: `relay-server-frame.valid.json` (hello), `relay-client-frame.stream-open.valid.json`, `relay-server-frame.stream-attached.valid.json`, `relay-server-frame.stream-detached.valid.json`, `relay-server-frame.stream-timeout.valid.json`.
- **Connection:** `wss://<host>/v1/stream`, the same subprotocol, TLS rule, real-IP handling, pre-auth slot and upgrade limits as `/v1/ws` ([Limits](#limits)). The relay sends the same `hello`, and the client answers with the same `auth` ([Device auth](#device-auth)): the same signing input, so a client reuses its `auth` frame; `mode` and `window` are ignored. A stream connection takes no token from `auth_per_hour` (its `stream.open` is counted instead, below), creates no mailbox, writes no connection-log row, and **is exempt from the one-live-connection rule** (4009): it never closes the device's mailbox connection or another stream, and they never close it. The device must already have a mailbox (from its first `auth` on `/v1/ws`, within the per-IP new-device limit); otherwise, as after `device.purge`, the answer is `relay.auth_failed` and close 4001. Otherwise the answer is `ok` with `queued: 0`.
- **Open:** the client then sends exactly one text frame, `{"op":"stream.open","rid":"2","sid":"<b64u 32 bytes>","peer":"<device ID>"}`, within the auth timeout (10 s). A malformed one, a `peer` that is the device itself, or any other op gets `relay.bad_request` and close 4000. A device with `stream_max_open` stream connections already (waiting or attached, other `sid`s) gets `relay.rate_limited` with `retry_after_ms` and close 1000. Each `stream.open` costs one token from a per-device bucket of `stream_opens_per_peer_per_hour` (no extra burst): the bucket for `peer` when `peer` is on the device's own allowlist, otherwise one shared bucket for every other open, which also pays for a missing or refused `stream.open`. Only the device's own allowlist picks the bucket, so however often a peer makes the device's streams reconnect, it uses up only their pair's budget, never `auth_per_hour` (the mailbox connection) or the device's streams with other peers. Over it: `relay.rate_limited` with `retry_after_ms` and close 4008. While the device's shared bucket is empty, its stream `auth` itself is refused the same way, so a device can't keep authenticating stream connections it never opens; only the device's own opens drain that bucket.
- **Rendezvous:** the relay pairs the connection of device X naming peer Y with the connection of Y naming X with the same `sid`, when X and Y each have the other on their allowlist (checked when each connection opens). It then sends `{"op":"stream.attached"}` to both. Otherwise the connection waits up to `stream_rendezvous_s`, then gets `err` `relay.stream_timeout` (with the `stream.open` `rid`) and close 1000. The answer is the same whether the peer exists, has not allowed the sender, or just has not connected, so the endpoint cannot probe the pairing graph. A timeout is not a violation for 4008.
- **Duplicates:** a newer connection for the same `(device, sid)` replaces the older one, which is closed with 4009; its peer gets `stream.detached` and then, at once, `stream.attached` with the new one.
- **Forwarding:** after `stream.attached`, each binary frame from one end goes to the other unchanged, in order. A frame above `stream_frame_max` closes the sender's connection with 1009 (the WebSocket layer reads at most `stream_frame_max` plus 1 KiB, so a larger frame is refused before it is buffered, with the same close), and a text frame closes it with 4000. A binary frame before the first `stream.attached` is a protocol error (4000): a client waits for it. Binary frames that arrive while the end is detached are dropped (the ends resend after RESUME, mode3.md § 3.3) but still count against the sender's `stream_bytes_per_hour`, so a waiting stream is no free upload; over it the relay stops reading that end for a while.
- **Detach and hold:** when one end's connection closes, the relay sends `{"op":"stream.detached"}` to the other and keeps it waiting for up to `stream_hold_s` for the same `(device, sid)` to come back, which attaches again as above. Past the hold the waiting end gets `relay.stream_timeout` and close 1000, and must `stream.open` again.
- **Revocation:** `peers.remove` by either device, and `device.purge`, close their allowed streams (attached, or waiting with both allowlists in place) at once (close 1000); a later `stream.open` between them times out. A waiting connection that was never allowed is not closed: it times out at its rendezvous deadline as usual, so it cannot learn that the other device changed its allowlist or purged itself.
- **Idle:** a stream with no binary frame either way for `stream_idle_s` is closed (1000). The ends' keepalive frames (mode3.md § 3.2) count; WebSocket pings do not. A stream the relay is holding back for its byte limits is not idle.
- **Ends that stop reading:** a write to a stream client that does not finish within 30 s (at most half `stream_idle_s`) drops that connection without a close frame, and its peer gets `stream.detached`. A frame waiting for room toward a peer that takes nothing for `stream_idle_s` closes the sender's end (1000). So an end that stops reading cannot pin relay memory.
- **Pings while held back:** while the relay holds an end's frame for the byte limits, it does not read that end's WebSocket, so it does not answer that end's pings either. A client must not take missed pongs for a dead link while its own sends are back-pressured; its dead-link rule is no frame received for 45 s (mode3.md § 3.3), and the relay keeps forwarding the other direction meanwhile.
- **Byte limits:** each forwarded frame counts against the sending and the receiving device's `stream_bytes_per_hour`, against the pair's `stream_pair_bytes_per_hour` (both directions together), and against the stream's `stream_rate` (both directions together). Over any of them the relay stops reading from the sender until there is room (back-pressure through the sender's WebSocket and TCP window), and never closes for it; frames in the other direction keep flowing while that direction has room. The same happens when the receiving end reads slowly. Buckets are in memory, like the other rate limits.
- **Shutdown:** stream connections close with 1012 like any other.

| Limit | Default | At the limit |
| --- | --- | --- |
| `stream_max_open` | 8 per device | `relay.rate_limited` on `stream.open` |
| `stream_opens_per_peer_per_hour` | 300 per device toward each peer | `relay.rate_limited` on `stream.open`, close 4008 |
| `stream_bytes_per_hour` | 2 GiB per device, sent and received | Back-pressure |
| `stream_pair_bytes_per_hour` | 1 GiB per pair of devices | Back-pressure |
| `stream_rate` | 4 MiB/s per stream | Back-pressure |
| `stream_idle_s` | 900 | Closed (1000) |
| `stream_rendezvous_s` | 120 | `relay.stream_timeout`, close 1000 |
| `stream_hold_s` | 300 | `relay.stream_timeout`, close 1000 |
| `stream_frame_max` | 65,600 bytes (a 64 KiB DATA payload plus nonce, tag and header) | Close 1009 |

All are configurable under `[limits]` (`stream_idle_s`, `stream_rendezvous_s` and `stream_hold_s` at most 3600, and `stream_hold_s` at most `stream_idle_s`); `[stream] enabled = false` turns the endpoint off. Metrics (#38): `batonly_relay_connections{state="stream"}`, `batonly_relay_streams{state="waiting"|"attached"}`, and the counters `batonly_relay_stream_opens_total`, `_stream_attaches_total`, `_stream_timeouts_total` and `_stream_bytes_total`, with no device IDs.

## Receipts and notices

- **Receipts (best effort, not stored):** when an envelope from a sender becomes `delivered` or `acked`, and the sender is connected, the relay MAY send `{"op":"receipt","id":"<envelope id>","to":"<device id>","state":"delivered"}` (or `"acked"`). A's app uses this to show "B's computer received it" versus "waiting for B's computer". A sender that was offline gets no receipts. A client MAY drop receipts it has no room for (the reference client keeps at most 1,024 unread).
- **Notices (durable):** when an envelope expires unacked, the relay stores a `notice` of `type: "expired"` in the sender's mailbox, delivered and acked like an envelope. A's app maps an expired task request to the A-local outcome `undelivered` ([task-lifecycle.md](task-lifecycle.md#timeouts)). Notices are unsigned; a client treats them as hints and never as proof of anything about the peer.

**Decided (owner, 2026-11-12):** the recommendation is adopted. receipts tell the sender when the recipient was online, which the relay knows anyway. Recommendation: send them best effort to an online sender only, and keep `expired` notices durable.

## Limits

The relay advertises its limits in `hello`:

```json
"limits": {"max_frame": 393216, "max_ttl": 1209600, "push_per_min": 60, "push_burst": 120,
           "push_bytes_per_hour": 20971520, "mailbox_items": 5000, "mailbox_bytes": 104857600,
           "mailbox_items_per_sender": 1000, "mailbox_bytes_per_sender": 20971520,
           "peers": 256, "pair_open_per_hour": 10, "new_devices_per_ip_per_hour": 10,
           "fetch_per_min": 120, "ack_per_min": 600, "auth_per_hour": 300, "dedup_per_sender": 50000,
           "blob_max_size": 134217728, "blob_bytes": 1073741824, "blob_items": 1000, "blob_max_ttl": 604800,
           "blob_ops_per_min": 60, "control_ops_per_min": 60,
           "stream_max_open": 8, "stream_opens_per_peer_per_hour": 300, "stream_bytes_per_hour": 2147483648, "stream_pair_bytes_per_hour": 1073741824,
           "stream_rate": 4194304, "stream_idle_s": 900, "stream_rendezvous_s": 120, "stream_hold_s": 300,
           "stream_frame_max": 65600}
```

`mailbox_items_per_sender` and `mailbox_bytes_per_sender` are optional (added in #10): one sender's share of a recipient's mailbox, so a single paired peer cannot fill it and block the recipient's other peers (threat model RL-5). A push over the share gets `relay.mailbox_full`, like a push over the whole quota. Also optional and added in #10: `fetch_per_min` and `ack_per_min` (each with a burst of twice that), `auth_per_hour` per device, and `dedup_per_sender`, the live `(from, id)` de-dup entries one sender may have; a push over it gets `relay.rate_limited`. An entry lives while its envelope waits, then at most an hour after the envelope is acked, purged or expires on the relay ([push](#push)) (pairing-NEW-3). So the entries a sender holds for one recipient are at most `mailbox_items_per_sender` + `push_burst` + 60 × `push_per_min`: its share of that recipient's mailbox (waiting; past it the sender gets `relay.mailbox_full` for that recipient only) plus an hour of the sender's own pushes, whatever `max_ttl` is. The defaults give 4,720. Sizing rule: `dedup_per_sender` ≥ 2 × (`mailbox_items_per_sender` + `push_burst` + 60 × `push_per_min`) (9,440 with the defaults, which set 50,000). A relay whose limits do not meet it is still valid, and logs a warning at start. The five `blob_*` limits are optional and added in #12 ([Blobs](#blobs)); a relay without a blob store may still list them. `control_ops_per_min` is optional and added in #145: `peers.allow`, `peers.remove`, `peers.list`, `pair.close` and `device.purge` share one bucket per device (burst twice that; `relay.rate_limited` with `retry_after_ms`). A client that sees no `control_ops_per_min` assumes no such limit. The `stream_*` limits are optional and added in #22 ([Streams](#streams-mode-3)); a client offers Mode 3 only when `hello` lists the `"stream"` feature. The `"blobs"` feature (added in #491) means the relay has a blob backend: a client may tell its user before an upload that a relay without it fails `blob.put` and `blob.get` with `relay.bad_request`. It is additive: a client that does not know it ignores it, and a relay without it (an older one, or blobs off) behaves as before.

**Decided (owner, 2026-11-12):** the recommendation is adopted. defaults for the free hosted relay, all configurable on a self-hosted one:

| Limit | Default | Notes |
| --- | --- | --- |
| Maximum envelope lifetime (`max_ttl`) | 14 days | Long enough for a laptop asleep over a holiday; the connector keeps results for 30 days for re-fetch anyway |
| Pushes per device | 60/min sustained, burst 120 | Event coalescing on the connector keeps a task far below this |
| Push bytes per device | 20 MiB/hour | Envelopes only; blobs are separate |
| Mailbox per device | 5,000 items or 100 MiB | A sender gets `relay.mailbox_full` and retries with backoff |
| One sender's share of a mailbox | 1,000 items or 20 MiB | Added in #10 for RL-5; same error |
| Peers per device | 256 | |
| `pair.open` per device | 10/hour | Six-word and invite tokens alike |
| Live invite tokens per device | 20 | Phase 2D (#1406, [invite.md § Values](invite.md#values)); `relay.quota_exceeded` on the 21st `pair.open` with `kind: "invite"`. Not advertised in `hello` |
| New devices per IP | 10/hour | Abuse control for the free relay; IPv6 counts per /64; `relay.rate_limited` and close 4008 |
| `fetch` per device | 120/min, burst 240 | Added in #10 |
| `ack` per device | 600/min, burst 1,200 | Added in #10; one token per `ack` whatever its number of cursors (at most 1,000) |
| Successful `auth` per device | 300/hour, no extra burst | Added in #10; each one writes a connection-log row. Raised from 60 after the #39 gate (2026-11-15) |
| De-dup entries per sender | 50,000 | Added in #10; an entry ends at most an hour after the ack, purge or expiry since pairing-NEW-3 |
| Blobs (#12) | 128 MiB per blob (ciphertext), 1 GiB and 1,000 blobs per device, 7-day lifetime, 60 `blob.*` calls/min (burst 120); upload URLs 15 min, download URLs 5 min; 8 readers per blob | Quota counts blobs until they are gone from storage |
| Files from a web page (#1411) | 64 MiB before sealing per `blob.put` on a browser connection, 7-day lifetime (`[browser]`, Phase 3 friend files); the relay-wide blob cap defaults to 10 GiB | Downloads to a page as for any blob |
| Control ops per device (#145) | 60/min, burst 120 | Shared by `peers.allow`, `peers.remove`, `peers.list`, `pair.close` and `device.purge`; each allow or remove is a database write |

`max_frame` is at least 16,384 on any relay, so the smallest padded envelope always fits with room for framing.

A relay also bounds open connections and TLS handshakes in progress (`limits.max_connections`, default 4096, and `limits.max_tls_handshakes`, default 256, in its config, #38). They are the relay's own and are not advertised in `hello`; a socket over either is closed at accept.

Before auth, the relay also limits each client address (#145; IPv4 address, IPv6 /64, as the relay resolves it behind a trusted proxy):

- `limits.preauth_per_ip` (default 32): connections not yet authenticated. When the TCP peer is the client, the slot is taken at accept (so stalled TLS handshakes count) and a socket over the limit is closed at once. Behind a trusted proxy it is taken at the WebSocket upgrade, and an upgrade over it gets HTTP 429. It is given back when `auth` succeeds, or when a memory-backend blob request's signed URL checks out (a transfer, not a connection waiting to authenticate); a later upgrade on that connection takes a slot of its own. When the TCP peer is the client, every plain HTTP answer (`/health`, an unknown path, a blob transfer) carries `Connection: close`, so one connection serves one request and cannot be kept open with cheap or reusable signed ones; behind a trusted proxy, a connection still holding a slot is closed the same way.
- `limits.upgrades_per_ip_per_min` (default 60, burst 120): WebSocket upgrades, each failed or timed-out `auth` costing one more. An upgrade over it gets HTTP 429 with `Retry-After` (seconds).

Neither is advertised; clients treat a 429 on the upgrade like any failed connection and back off.

New devices from browsers ([Browsers](#browsers), #1410) have their own count per address, beside the apps' `new_devices_per_ip_per_hour`: `browser.new_devices_per_ipv4_per_hour` (default 30) per IPv4 address and `browser.new_devices_per_ipv6_per_hour` (default 10) per IPv6 /64. The IPv4 count is higher because many phones share one IPv4 address behind a carrier's address translation. A new device over it gets `relay.rate_limited` (`"too many new browser devices from this address"`, with `retry_after_ms`) and close 4008, and is not created. These are not advertised in `hello`.

Clients back off on `relay.rate_limited` and `relay.mailbox_full` using `retry_after_ms`, then exponentially with jitter up to 5 minutes.

## Close codes

| Code | Meaning |
| --- | --- |
| 1000 | Normal close |
| 1011 | Relay storage error; reconnect with backoff |
| 1012 | Relay restarting; reconnect with backoff |
| 4000 | Malformed frame |
| 4001 | Auth failed or timed out |
| 4002 | No common version |
| 4008 | Closed for repeated rate-limit violations |
| 1009 | Stream frame above `limits.stream_frame_max`, however large ([Streams](#streams-mode-3)) |
| 4009 | Replaced by a newer connection of the same device; on `/v1/stream`, by a newer connection of the same device and `sid` |

## What the relay can and cannot see

| The relay sees | The relay does not see |
| --- | --- |
| Device IDs (public keys) of sender and recipient, so the graph of who is paired with whom | Who the devices belong to, unless a user tells it |
| When each device connects, from which IP, and how long it stays; whether a device first connected from a web page, and when it last signed in (kept with its mailbox, for the [browser cleanup](#browsers)) | Task IDs, context IDs, sequence numbers, the exact message type |
| The whole envelope header (`v`, `id`, `from`, `to`, `ts`, `ttl`, `alg`, `rkid`, `epk`, `nonce`) and the padded ciphertext size. The sender sets `ttl` per payload type ([envelope.md § TTL](envelope.md#ttl)), so `ttl` tells the relay which group of types an envelope belongs to: a new task or follow-up, a poll, cancel, card list or key request, an answer or other long-lived message, pairing, a ping, or a Mode 3 start. An invite request has a `ttl` that ends at its link's expiry, at most a day, which sets it apart; an invite's accept falls in the 7-day group and its decline in the 24-hour one ([invite.md § Messages](invite.md#messages)). B's connector gives a 1-hour `ttl` to JSON-RPC error answers and to the reactions and answers a peer with no active grant draws from it ([envelope.md § TTL](envelope.md#ttl)), so a 1-hour answer tells the relay that a task was refused or failed. With direction and timing that shows when tasks start, roughly how they go, and which device is A and which B (RL-02; [mvp-decisions.md](../mvp-decisions.md#security-compromises-from-the-threat-model) S10) | Any task content, file names, agent names, skills, grants, caps, Agent Cards, model keys, usage |
| Blob sizes, uploader and readers | Blob contents and file names |
| Pairing and invite tokens (derived values, not the secret), each with its `kind`, so which devices make invite links and how many | The link's secret and the safety code |
| For each stream ([Streams](#streams-mode-3)): the two device IDs, the `sid`, when each end opens, attaches, detaches and closes, and byte counts and frame timing in each direction. That is more than the mailbox shows: the pattern of an SSH session's activity | Stream contents (end-to-end encrypted), the tunnel ID and connection number behind the `sid`, what runs over the stream |

What it can do: drop, delay, reorder or replay envelopes, and refuse service. What it cannot do: read, alter or forge an envelope, or replay one without the recipient noticing ([envelope.md § Replay protection](envelope.md#replay-protection)). Dropping is visible to the sender through missing receipts and to the recipient through `seq` gaps.

**Metadata minimisation rules for relay operators**, including our hosted relay: the relay MUST NOT log frame contents beyond the header fields it routes on; it deletes mailbox items when acked or expired and blobs when expired; it keeps connection logs (device ID, IP, times) at most 7 days; it keeps no history of acked envelopes beyond the `(from, id)` de-dup set. A de-dup entry is kept while the envelope waits, then at most one more hour after it is acknowledged, purged or expires on the relay. The row is deleted by the next sweep (every `sweep_ms`, 5 s by default), so at most `max_ttl` plus an hour plus one sweep interval after the push. Until then the stored end time of an entry whose envelope was acknowledged or purged before its relay expiry is that time plus an hour (unless the stated lifetime ends sooner), so it shows when the recipient acknowledged or purged. Padding ([envelope.md § Padding](envelope.md#padding)) keeps message sizes from telling message types apart within a `ttl` group; it does not hide the group `ttl` shows.
