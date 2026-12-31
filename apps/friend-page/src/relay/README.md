# The relay connection in the browser (C31, #1432)

The friend's page's connection to the relay: it signs in, keeps the
connection open, reconnects, and catches up on what waited. The app's client
(`crates/batonly-relay-client`) does not run in a browser, so this is the same
protocol ([relay.md](../../../../docs/protocol/relay.md)) written again for the
page, with the app's values. Decided in the design note,
[N12 and N13](../../../../docs/dev/phase2d-note-part1.md#n12-the-relay-facing-browsers).
N13 says this part is written in TypeScript; it is plain JavaScript modules
with JSDoc types, like the core's `core.js` (C30) and the key modules (C32),
so the same files run in the browser and in Node with no build step, and the
page's build takes them as they are. No packages, nothing the page's content
policy forbids (`test/policy.test.mjs` checks the source).

| File | What it does |
| --- | --- |
| `settings.mjs` | Every fixed value: path, subprotocol, window, waits, the tab lock's name |
| `allowed.mjs` | Which relay the page may dial: only the one it was built for |
| `connection.mjs` | `RelayConnection`: sign-in, keepalive, reconnect, catch-up, push, `peers.allow` and `peers.remove`, `blob.put` and `blob.get` (C38), one tab at a time |
| `files.mjs` | A friend's file to and from the relay's file store (C38): one `PUT`, one `GET` of exactly the size given, only on the build's file store, no redirect, no credentials, 15 minutes at most, and stopped as `relay.transfer_timeout` when progress stalls for 30 seconds (`TRANSFER_STALL_MS`) where progress is observable: bytes sent on the browser XHR upload path (suspended once all bytes are sent, so a slow store answer waits only on the whole-time limit) or bytes read from a download stream. The fetch upload path (Node/tests) has no bytes-sent progress, so only its whole-time limit applies; unused response bodies are cancelled. X12b: the upload in a browser uses XMLHttpRequest for bytes-sent progress and abort, still only on the checked store; Node tests use fetch. X12c: progress is clamped and never goes backwards, both limits abort the request and clear their timers, and a caller's abort reason (`file.cancelled`) is kept |
| `backoff.mjs` | The app's reconnect waits (#245) |
| `errors.mjs` | `RelayError`, with the relay's code |

## Only the page's own relay (N12)

`relayUrlFor(linkRelay, pageRelay)` takes the link's `relay` and the relay the
page was built for (C29's target, which also sets `connect-src`). It answers
`<scheme>://<host[:port]>/v1/ws`, made from the page's relay, or throws
`relay.not_for_page` when the link names any other scheme, host or port, a
user, a query, a fragment or another path. A self-hosted relay's link gets
that refusal, and C33 shows the app-only sentence of N7. `wss://` only;
`ws://` only to a loopback host, for tests, as the relay itself allows.

`RelayConnection` takes both (`relay`, `pageRelay`) and runs the same check,
so it cannot be made to dial another relay; it signs `relay_id` as the host it
dialled, never the one in the relay's `hello` (relay.md § Device auth).

## What it does

- **Sign-in.** `hello`, then `auth` signed with the device key: an Ed25519
  WebCrypto key the page cannot export (N8, C32). Mode `push`, window 32,
  `client: "batonly"` like every device (RL-02). A relay that speaks no
  version of ours (or closes with 4002) stops the connection for good.
- **Keeping it open.** The relay pings a browser connection every 30 s and the
  browser answers by itself (N12, C9); the page sends nothing for it. A tab
  shown again after 30 s or more hidden sends an empty `ack`; with no answer
  in 10 s, the connection is made again (a phone may have suspended it
  without the close reaching the page). Any request with no answer in 45 s
  does the same. Back online, or shown while waiting, it tries at once, but
  never before the relay's `retry_after_ms`, and not twice within 2 s that
  way.
- **Reconnecting.** After any close, with the app's waits: 0.5 s doubling to
  30 s, jittered, started over only after a connection stayed up 30 s, and
  at least the relay's `retry_after_ms` (at most an hour).
- **Catching up.** The relay sends what waited in the mailbox after each
  sign-in, then new items. Each goes to `onItem({cursor, envelope})` or
  `onItem({cursor, notice})`, one at a time, in order (also across a
  reconnect: an `onItem` still running from the last connection finishes
  before the next starts), and is acked only after `onItem` resolved, on the
  connection that delivered it. Nothing is taken before the relay accepted
  `auth`. `onItem` opens the envelope (C32's `FriendKey.open`, under
  its Web Lock) and stores the result before it resolves (envelope.md §
  Receiving, step 11). A refusal of `open` is dropped and resolves, so it is
  acked; `envelope.replay` is the normal one, an envelope delivered again
  after it was stored. If `onItem` throws, the item is not acked and the
  connection is made again: the relay sends it again. More than 40 items
  waiting unacked, a frame over `max_frame`, a frame that is not a JSON
  object, an answer out of order: the connection is made again.
- **Sending.** `push(envelope, {signal, pairToken})` takes the core's
  envelope text and puts that same text in the frame, so a retry pushes the
  same bytes. It waits for a connection; resolves with the relay's `ok`
  (`duplicate: true` included); after a reconnect it pushes again. After
  `relay.mailbox_full`, `relay.rate_limited`, `relay.internal` or
  `relay.unavailable` it pushes again in its place, after the relay's
  `retry_after_ms` or a wait that doubles with each try (1 s up to 30 s), and
  sends nothing after it until then (relay.md § push). Any other refusal
  rejects with the relay's code (`relay.clock_skew`: seal again, as C32's key
  update does). An abort rejects with the signal's reason; if the push was
  sent before (also on an earlier connection), the relay may still have it.
  `stop()` refuses every request still waiting. It holds the envelope
  only while the page is open: the caller keeps what it sealed until `push`
  resolved, and pushes it again at the next start.
  `allowPeer(id)` and `removePeer(id)` (`{signal}` too) are sent again after a
  reconnect, as both are idempotent. The devices given as `allow` (the
  owner's computer) are allowed again after every sign-in, before anything
  else is sent (N12: the relay may have cleaned the device's allowlist while
  it was away).
- **One tab.** The relay keeps one connection per device and closes the
  older one (4009), and every tab of the page has the same device key. So
  one tab holds the connection, under the Web Lock `batonly-friend-relay`:
  a tab the friend opens or looks at takes it (`steal`), and the tab it was
  taken from closes its connection and waits (`other_tab`). When the tab
  holding it closes, the browser gives the lock to a waiting tab, which
  connects and catches up. A tab without it keeps its requests until it holds
  it again. Every browser the page supports has Web Locks (N8's oldest:
  Chrome 137, Firefox 129, Safari 17); without them (Node, in the tests) the
  one connection is the only one.
- **State** (`onState`): `other_tab`, `connecting`, `open`, `waiting` (with
  `reason` and `retryAt`), `stopped`. `waiting` reasons: `unreachable` (no
  answer, or the relay refused the page's address: a page cannot tell the
  two apart), `auth_failed`, `clock` (refused while the page's clock is more
  than 5 minutes from the relay's: `clockOffMs`), `rate_limited`,
  `replaced`, `relay_error`, `relay_restarting`, `protocol`, `dead`,
  `item_failed`. C33 and C50 choose what the friend reads; this module has
  no words.

## For the code that uses it

- **C33** calls `relayUrlFor(link.relay, PAGE_TARGET.relay)` and shows the
  app-only sentence on `relay.not_for_page`; makes the connection with the
  friend's keys, `onItem` opening with `FriendKey.open` and `allow: [the
  owner's device ID]`; and `stop()` after "Forget this browser".
- **C32**: `forgetBrowser({relay})` takes this connection: it has
  `push(envelope, {signal})` and `removePeer(deviceId, {signal})`.
- **C36** keeps each card's sealed envelope until `push` resolved, and pushes
  the same text again after a reload; receipts come to `onReceipt`.

## Tests

- `node --test "apps/friend-page/src/relay/test/*.test.mjs"`: the allowed
  relays, the waits, and the connection against a relay the test plays:
  the `auth` frame and its signature, refusals, acks only after `onItem`, an
  `onItem` that throws, the window, malformed frames, `max_frame`, receipts,
  push (same bytes after a reconnect, retry after `mailbox_full`, abort),
  timeouts, the check after a hidden tab, stop. The file transfers: only the checked store and exact size, upload
  progress edges, whole-time and stall timeouts (`relay.transfer_timeout`), body cancellation and caller aborts.
  The source policy.
- `core-wasm/browser-test/relay-run.mjs`: the same code in Chromium, Firefox
  and WebKit against the real relay on 127.0.0.1, with the owner played from
  Node: sign-in and staying open past the relay's idle time, an envelope
  opened with the core, a replayed envelope (stored, then the tab stops
  before the ack; the relay sends it again; `envelope.replay`; it took effect
  once), a relay restart with catch-up, a second tab taking the connection
  and giving it back when closed, every tab closed and a new one catching up,
  a page on an unlisted address, a page whose clock is 10 minutes off, and a
  link for another relay. CI jobs `friend's page core (browsers)` (Chromium
  and Firefox) and `friend's page core (WebKit, Linux)` (WebKit).

Windows: nothing in the page's code is specific to an operating system. The
browser test runs on the CI Mac only, so Edge and Chrome on Windows are not
run; `relay-run.mjs` itself is not ready for Windows (it starts
`target/debug/batonly-relay` with no `.exe`, `RELAY_BIN` overrides it, and
stops it with signals).
