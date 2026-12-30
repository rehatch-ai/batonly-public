# The friend's key in the browser (C32, #1433)

Batonly has no accounts: these keys are the friend. Decided in the design note,
[N8 and N9](../../../../docs/dev/phase2d-note-part1.md#n8-the-friends-key-in-a-browser);
built on the core of C30 ([`../../core-wasm/`](../../core-wasm/README.md)).
Plain JavaScript modules, no packages, nothing the page's content policy forbids
(`test/policy.test.mjs` checks the source).

| File | What it does |
| --- | --- |
| `settings.mjs` | Every fixed value: the databases, the record names, the locks, the 7-day `ttl`s, the 10 seconds Forget waits |
| `store.mjs` | The page origin's IndexedDB database. Never made by accident: only `openStore({create: true})` makes it. Also the "forget pending" mark |
| `friend-key.mjs` | `FriendKey`: make, load, the 30-day change, `open`, `seal`, the leaving message |
| `forget.mjs` | "Forget this browser": mark, tell the owner's computer, then wipe; `finishForget` for every page start |
| `wipe.mjs` | Deletes everything the origin keeps in this browser |
| `forget-view.mjs`, `strings.mjs`, `forget.css` | The link, its question and the last sentence (Dee, 13 Dec) |
| `persist.mjs` | Asks the browser to keep the page's data |

## What is kept, and where

One database, `batonly-friend`, in the page origin's IndexedDB; nothing in
`localStorage`, a cookie, the address bar or a log. From the start of a Forget
until its wipe is done (after a cut-short or failed one, until a later page
start finishes it), a second database, `batonly-friend-forget`, holds only the
"forget pending" mark (no key, no card).

| Record | What |
| --- | --- |
| `identity` | The device ID and the device key: an Ed25519 `CryptoKey` made with `extractable: false`. The page signs with it and cannot copy it; an export fails, also after a reload (the browser test checks pkcs8, jwk and raw in Chromium, Firefox and WebKit) |
| `ring` | The X25519 key ring as the core exports it (`stored`). The secret is made and used inside the core |
| `receiver` | The receiver state `open` returned last |
| `send-seq` | The last `seq` sent to each peer, stored before each seal |
| `key-update` | A new key's statement, its sealed `identity.update` and when it was sealed, until the relay took it |

The cards, pieces and the pair (C33, C37, C39) may keep their own records;
Forget wipes them with everything else.

## For the code that uses it

- **Every page start, first (C33).** `const f = await finishForget()`,
  before anything else: before `openStore`, `FriendKey.load`, a seal, or a
  relay connection. It finishes a Forget that a closed tab or a crash cut
  short, sends nothing, and never throws. What C33 must do with the result:
  - `null`: there was no Forget to finish; start as usual.
  - `{forgotten: true, left}`: the keys and the cards are gone, and the mark
    with them. Show `showForgotten(page)` and nothing else. `left` names the
    stores besides IndexedDB that could not be cleared (`localstorage`,
    `sessionstorage`, `caches`); they hold no key and no card, so the page
    still says the cards are gone, and the next start runs as usual.
  - `{forgotten: false, failed}`: the IndexedDB step failed (or the mark could
    not be read or deleted), so the keys and cards may still be there.
    `failed` names `indexeddb` or `mark` as the reason, and may also list the
    other stores that failed beside it. Do
    nothing else, and do not say the cards are gone. C33 must show a screen
    that tells the friend the Forget has not finished, and offers two ways
    out: try again (run `finishForget()` again), or clear this site's data in
    the browser's settings. Never a blank screen. C33 writes these words with
    Dee; this module has none. The mark was not deleted, so every later start
    tries again.

  While the mark is there, `openStore` refuses with `store.forget_pending`,
  and `FriendKey.create` and `FriendKey.load` refuse with
  `key.forget_pending` (checked under the key lock, so a store opened just
  before another tab's mark cannot make or load a key either), so a page that
  skips this cannot reach the keys.
- **A browser with no keys (C33).** `openStore()` resolves to null and
  `FriendKey.load` to null: this is a new device, and the only way in is a link
  (N9). `FriendKey.create({core, store: await openStore({create: true}), ...})`
  makes the keys and returns the first statement for the pairing. Then, once the
  friend is in, call `askToKeep()` (`persist.mjs`) without waiting for it.
- **Keys that cannot be used (C39).** `FriendKey.load` throws `key.lost` when
  part of what was kept is gone or the key came back unusable. To the friend
  that is a new device too; wipe first (`wipeBrowser()`), then make new keys.
  Safari's clearing after 7 days without a visit (N9) takes the whole database,
  so it reads as no keys; the page cannot tell it from a link someone else used,
  and one screen covers both (C39).
- **When the page opens (C31, C33).** `friendKey.maintain({owner, push})`, with
  `owner = {device_id, enc_pk}` from the pinned statement and `push(envelope)`
  resolving when the relay took it. It prunes old keys, changes the key when the
  core says `rotation_due` (30 days), stores the new ring and the statement in
  one write, then sends `identity.update {enc_key}` (7 days). A send that fails
  is kept (`sent: false`) and tried again at the next `maintain` or
  `sendKeyUpdate`: with the same bytes within 14 minutes, after that as a new
  `identity.update` with the same statement, since the relay refuses an
  envelope more than 15 minutes old. Like other devices, the page changes its
  key only while it runs.
- **Opening (C31).** `friendKey.open({envelope, paired, joining_inviter, joining_owner})` runs
  (`joining_owner` while the page joins by an invite link, C67: the owner's answer opens before it is paired)
  under one Web Lock across the page's tabs, reads the newest receiver state,
  and stores the new state before it resolves: act on the result, never on the
  envelope. A refusal throws the core's `CoreError` with its errors.md code.
- **Sealing (C31).** `friendKey.seal({to, recipient_enc_pk, type, body, ttl})`
  takes the same lock and stores the `seq` first. Keep the returned envelope in
  the outbox and push the same bytes on a retry (envelope.md § the outbox).
- **Another tab forgot.** Pass `onForgotten` to `create` or `load`; it runs
  when the database is deleted under this tab (Forget in another tab, or the
  friend clearing the site's data), or when a call finds the "forget pending"
  mark (another tab's Forget is running, or was cut short: a tab that already
  holds the keys drops them, and neither opens, seals nor changes the key).
  Run `finishForget()` and act on its result as at a page start
  (`showForgotten(page)`, `forget-view.mjs`, when it says forgotten): it waits for a Forget still running and finishes one that
  was cut short. Every later call throws `key.forgotten`, and this tab cannot
  make the database again.
- **"Forget this browser" (C33's list of cards).** `mountForget({line, page,
  ownerName, onForget})` puts the link after "Terms" in the bottom line. With
  `onForget = () => forgetBrowser({friendKey, owner, relay})`, where `relay`
  has `push(envelope, {signal})` and `removePeer(deviceId, {signal})` (C31).
  Close the relay connection afterwards.

## "Forget this browser"

All of it under one Web Lock (`batonly-friend-forget`), which a page start
that finds the mark waits for, so it does not cut short a Forget running in
another tab.

0. The page writes the "forget pending" mark, a database of its own, and
   waits until it is on disk. From here on the Forget finishes even if the tab
   is closed or the browser crashes: the next page start wipes before anything
   else, and a tab that already holds the keys drops them at its next call
   (it neither opens, seals nor changes the key). If the mark cannot be written, step 1 is skipped and the wipe runs at
   once.
1. The page seals `pair.remove {}` (7 days) to the owner, pushes it, then calls
   the relay's `peers.remove`: one try, for at most 10 seconds. The relay keeps
   the message for up to 7 days while the owner's computer is off. This comes
   before the wipe because it must be signed: the message is sealed with this
   browser's device key, and `peers.remove` needs a relay connection signed in
   with it.
2. Whatever step 1 did, under the key lock: the keys leave the core and memory,
   the store closes, and `localStorage`, `sessionStorage`, the Cache Storage
   and every IndexedDB database of the origin are deleted: every database the
   page uses by its name (`DB_NAMES` in `settings.mjs`), and every other one
   the browser lists; if the browser cannot list them, or the list fails, the
   known names still go. The keys and the cards live only in IndexedDB, so
   that step is the one that counts: when it went through, the mark goes last,
   and a `localStorage`, `sessionStorage` or Cache Storage that could not be
   cleared is only reported (`left` in the result), so a browser where one of
   them always fails does not run the wipe again at every start. Nothing the
   page keeps may go anywhere but IndexedDB. The page sets no
   cookie, has no service worker, and does not use the origin's private file
   system (the wipe leaves it alone: in the browser test, WebKit lost what the
   page wrote after a wipe that opened it; whoever starts using it adds it to
   the wipe). Then the page reads "Your cards are gone from this browser. You
   can close this page."
3. Nothing reaches the relay afterwards: each step of 1 checks first that its
   time is not up, and there is no retry, since there is no key left to sign
   with.

If the IndexedDB step of the wipe does not finish (a database another tab
will not let go of within 5 seconds), `forgetBrowser` throws, and the
question stays with "Forget" only, to try again: this tab's
keys are already dropped, so there is no list to go back to. The mark stays
too, so a reload finishes the wipe.

**If step 1 did not go through** (offline, or the relay slow), the owner's
computer is not told. Its list keeps a device that will never come back, until
the 90 days without a card or the relay's clean-up of N12 end it. C49 (the
owner's list) and C11 (the relay's clean-up) account for that case. Decided 14 Dec: the friend asked to forget, and once the keys are gone the
access cannot be used.

## The browser's own keeping

`askToKeep()` calls `navigator.storage.persist()`, so the browser does not clear
the data to make room. Chrome, Edge and Safari decide by themselves. **Not on
Firefox:** there it puts a question to the person and waits (seen while building
the browser test: in headless Firefox the call never resolved), which would be a
choice for the friend. Firefox
clears a site's data only when the disk runs short. Nothing stops Safari's
clearing after 7 days without a visit.

## Tests

- `node --test "apps/friend-page/src/key/test/*.test.mjs"`: the Forget flow
  (the mark first, the push failing, timing out, a seal or an answer arriving
  late, no retry, the wipe always, a mark that cannot be written, a tab closed
  during the tell, a page start with the mark set, a page start whose
  IndexedDB step fails or whose mark cannot be read, and localStorage,
  sessionStorage and Cache Storage failing every time: the keys and the mark
  still go and the next start works), the wipe (a database that is not let go
  of, a list of databases that fails, the mark last, a localStorage or Cache
  Storage that always fails: reported, and the mark still goes), the view
  (Cancel, Escape, focus, one press, a failed wipe), the request to keep, the
  policy.
- `core-wasm/browser-test` (`node node-check.mjs`, `node run.mjs`): the same
  code with the real core: in Node with a store in memory, and in Chromium,
  Firefox and WebKit with the real IndexedDB and Web Locks, one page load per
  step: make, reload, two tabs opening one envelope (one opens it, the other
  gets `envelope.replay`), Forget with a second tab open, and after; a Forget
  whose tab is closed during the tell, then a page start; a page start with
  only the mark set, where a store opened before the mark makes and loads no
  key (`key.forget_pending`).

Windows: nothing here is specific to an operating system; the browser test runs
on the CI Mac only, so Edge and Chrome on Windows are not run.
