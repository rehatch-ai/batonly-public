# The page joined to the real engine (C67, #1468)

The owner channel the list (C33) and the table (C36) were built against, made real: the friend's key (C32), the
relay connection (C31) and handshake 3, behind the stand-in's channel shape (C66), so those modules run unchanged.
Plain JavaScript modules, no packages, nothing the page's content policy forbids (`test/policy.test.mjs`).

| File | What it does |
| --- | --- |
| `settings.mjs` | Every fixed value: the one record kept, the card list's lifetime, a friend's file's whole-time and stall waits (C38/X12c) |
| `kind.mjs` | `deviceKind(navigator)`: the kind of device sent with the join, only one the page is sure of, else `other` |
| `wire.mjs` | Pure. The Agent Card and the grant to the page's `cards`; `pass_card`, `answer`, `ask_change`, `take_back` to A2A requests; the engine's tasks to the page's `task`; every reason and code to a slip's cause |
| `owner-channel.mjs` | `openOwnerChannel({...})`: `{ready, send, subscribe, stop, forget}`. The join, the record, the outbox, what comes in |
| `real-channel.mjs` | `realChannels({...})`: the `openChannel` the list calls. Returns at once; loads the core, opens the store, makes or loads the friend's key, then starts `openOwnerChannel`. What is sent meanwhile waits and goes in order. After the core loads, `fileRules` reflects the effective page limits: the smaller of the core's advertised file cap and the relay's current 16 KiB browser-upload cap, kept text-only until the relay-setting slice and page wiring allow more; `shell.mjs` hands that to the table |

The page's start is [`../shell.mjs`](../shell.mjs) (`startPage`, called by `App.svelte`): the list (C33) on
`realChannels`, a `list_tasks` at each start so a reload knows where its cards are, and the table (C36, `mountHands`)
when a row is pressed. The tests on the real engine are `../../tests/engine-e2e.mjs` and `engine-key-e2e.mjs` (the
owner harness, `crates/batonly-connector/examples/friend_page_owner.rs`), and `../../tests/browser-joined.mjs` (the
built page in the browsers, joined).

The core's ops it uses are in [`../../core-wasm/src/invite.rs`](../../core-wasm/src/invite.rs):
`invite_request`, `invite_answer` (handshake 3 on the friend's side, the core's own `InviteJoining`, made with the
device ID only, since the device key never enters the core), `grant_accept` (the core's own `Grant::accept`: signed
by the pinned owner, for this device, active on an issue and revoked on a revoke, newer than the grant held, a revoked
grant never active again) and `card_verify` (the owner's signed Agent Card, checked against the pinned owner).

## The join

`hello` with no pin: the core builds the `invite.request` (the link's exact name, the friend's current statement and
kind), the page seals it, stores the join (the request's statement, kind and time) and the envelope, then pushes it
with the link's token (`pair_token`). One request per attempt: a reload or a second `hello` pushes nothing new; an
envelope the relay never took goes again, the same bytes. The answer is checked against the transcript the request
proved, by the request's own time, so an accept read days later (a page closed overnight) still pairs. An accept
that does not verify ends the attempt (`invite.bad_accept`); a decline gives its code (`refused {code}`, C39 has the
sentences); `relay.not_allowed` on the push is `invite.used_up`.

## What the page reads

| The engine sends | The page gets |
| --- | --- |
| `grant.issue` (`grant_accept`, then not past its `expires_at` by the page's clock) | kept; the cards drawn again |
| `grant.revoke` (`grant_accept`) | the revoked grant kept, so it never comes back in use; `cards` with none; a pass, answer, change or take back is refused `grant_revoked` and nothing is sent (an expired grant the same) |
| `card.update` (each Agent Card verified) | a higher `card_revision` for the same agent and grant only, made for the grant revision held or an older one (one for a newer revision waits for that grant); `presence {reachable, sharingOn: true, paused: false}` and `cards` |
| `a2a.response`, `a2a.event` | `task` for the card (by its conversation, `contextId`); `error {replyTo}` for a refused request |
| the relay's `delivered` or `acked` receipt for a pass | the card is with the agent (`working`) |
| the relay's `expired` notice for a pass | `not_done`, cause `waited_too_long` |

| Engine state | Page task |
| --- | --- |
| `SUBMITTED`, `WORKING` | `working`, hand agent |
| `AUTH_REQUIRED` | `awaiting_owner`, hand owner |
| `INPUT_REQUIRED` | `question`, the status message as the question |
| `COMPLETED` | `done`; each completed task of the card is the next version |
| `CANCELED` by the friend | `taken_back` |
| `FAILED`, `REJECTED`, other `CANCELED` | `not_done` with the cause below |

Causes (`wire.mjs` `causeOf`): the end's `code` first, then the reason. The connector sets `code` today for
`friends_key_failed` and `friends_route_unset`; `limit_time` and `limit_cost` come with C28 (#1429, not merged yet);
`friends_route_unknown` is read as the issue names it, though the connector logs it only today. Reasons: `approval_denied` declined; `approval_timeout`;
`cap_wall_clock` limit_time; `cap_spend` limit_cost; `canceled_by_provider`, `interrupted`,
`runtime_unavailable`, `runtime_not_ready` agent_stopped; `sharing_paused` agent_stopped too, except for a card the metadata proves never started (`received_at`, no `wall_clock_started_at`, C61), which shows as sharing_paused ("off right now"); `peer_unverified` paused; the runtime's own failures
agent_failed; any other reason is passed on, and the table shows its unknown-cause slip.

## What the page sends

| Page | Engine |
| --- | --- |
| `hello` (paired) | `card.list` |
| `pass_card` | `SendMessage`, 72 hours: a new conversation, the card's skill, `card {gaps, card_revision}`, the notes as one text part; "Something else": no skill, one text part |
| `answer` | `SendMessage` in the same task, 72 hours |
| `ask_change` | `SendMessage` in the same conversation, `card {change_of}` and `referenceTaskIds` naming Version 1 |
| `take_back` | `CancelTask` by the task's ID, or by the pass's message ID before the task's ID is known |
| `list_tasks` | First `tasks` from this browser's own copy (`local: true`: it can be behind), then `ListTasks`, every page (`nextPageToken`) before the cards are given |

Each page task also carries `title` (the card's name when passed) and `since` (C39, "Your cards": when it came into
the hand it is in now: the pass, the relay's notice, or the last state change's time, never ahead of the page's clock;
work under way since the engine's start or the answer, whichever is later). A card back with the friend for more than
30 days (`settings.mjs`, `BACK_KEPT_MS`) is dropped at the next start.

## The friend's file (C38, #1439)

| Page | What happens |
| --- | --- |
| `seal_file {id, file}` | The core checks the chosen file (size before it is read, then name: `file.too_large`, `file.name`) and seals it as opaque bytes; any file type is accepted, including pictures, PDFs, binary files and an empty file; the extension only gives an advisory media type and nothing parses or runs the content. The name is a display label (1 to 255 UTF-8 bytes, no control character, no `/` or `\`, not `.` or `..`). The core accepts any type up to its 64 MiB cap, but the relay still refuses a page's sealed upload over 16 KiB and the connector path is still 16 KiB text documents; the page's rules in `../card/file-rules.mjs` therefore keep the effective 16 KiB text-document limit (the smaller of the core's advertised cap and the relay's current 16 KiB cap), and the table's wording and pre-check follow that effective limit until the relay-setting slice and page wiring allow more. It reports `file_progress {replyTo, phase: 'sealing', loaded, total}` while it reads the bytes (never its content), then gives `file_sealed {replyTo, file}` (the core's handle) or `file_refused {replyTo, code}`. Nothing is sent or stored; the sealed bytes wait in memory |
| `drop_file {file}` | The chosen file is let go (`file_forget`) |
| `pass_card {..., file}` | Only on a card whose switch is on, never "Something else" (`card_file_not_allowed`). `blob.put` readable by the owner's computer only, 7 days at most, then one `PUT` to the build's file store (`../relay/files.mjs`), within 2 minutes (`FILE_SEND_MS`); on the browser XHR upload path it is stopped if no bytes are sent for 30 seconds (`FILE_STALL_MS`), suspended once all bytes are sent so a slow store response waits only on `FILE_SEND_MS` (the fetch test path has no bytes-sent progress, so only the whole-time limit applies). It reports `file_progress {replyTo, phase: 'uploading', loaded, total}` for bytes sent (clamped 0..total, never backwards); `cancel_upload {id}` stops it (`error {replyTo, code: 'file.cancelled'}`), deletes any uploaded blob and keeps the sealed file so passing again retries the upload; then the pass, with the file's part after the note (the core puts the part, with its key, in place of `{batonly_file, blob_id, expires_at}`). A file that could not go: `error {replyTo, code}` (`relay.transfer_timeout` for the whole-time or stall limit, `relay.quota_exceeded`, `relay.not_allowed`, `relay.rate_limited`, `relay.transfer`, ...), the card not passed, the file still chosen, and a file already uploaded deleted (`blob.delete`). `blob.put` is never sent again by itself |
| `open_file {id, version}` | A piece that is a file (a version's `file {name, mediaType, refused}`, never its handle): `blob.get`, whose size must be the sealed length the reference names (else `file.integrity`, nothing downloaded), the download of exactly that size, within 2 minutes (`FILE_OPEN_MS`) and stopped if no bytes arrive for 30 seconds (`FILE_STALL_MS`), the core's `openFile` (every chunk, the size and the SHA-256). `file {replyTo, version, name, mediaType, text}` (`text` null: not a text file) or `file {replyTo, version, code}` (`relay.not_found`, `relay.transfer`, `relay.transfer_timeout`, `file.decrypt`, `file.integrity`, `file.too_large`, ...) |

A file moves only to and from the build's file store (`deploy/targets.mjs` `fileStore`, the origin the content
policy's `connect-src` names): a signed address on any other origin is refused before anything is fetched, and a
signed address is never logged or stored. After a reload the core no longer holds the key of a piece's file: the
channel keeps the newest 8 envelopes that carried a file (sealed, as they came; an older one naming only files a newer
one names goes) and has the core read the key again with the page's own key (`file_reopen`). `stop()` ends every
transfer still running, aborts uploads and downloads, and clears the in-memory sealed files and uploads. A
cancelled, failed or timed-out upload keeps the sealed file for a retry and deletes any blob already put; a
timeout/stall answers `relay.transfer_timeout`, which the table says under "+ Add a file" (or in the piece's
place for an opened file).

## Tests

- `node --test "apps/friend-page/src/engine/test/*.test.mjs"`: each kind and the unsure cases; the protocol's own
  examples through the wire mapping; every state and every cause; the channel on fakes of the core, the key and the
  relay (the join and what is stored before what is pushed, a decline, the whole road of a card, take it back before
  and after the task's ID, the expired notice, a refused pass, a sharing pause, a reload, an envelope left unpushed;
  the friend's file both ways, its refusals and a reload; X12b/X12c progress edges, cancel, whole-time and stall
  timeouts, stop cleanup and retry); the content policy.
- `node --test "apps/friend-page/src/relay/test/*.test.mjs"`: `blob.put` and `blob.get`; the transfers to the page's
  own file store only, of exactly the size given, with progress edges, timeout/stall cancellation and body cleanup.
- `tests/engine-e2e.mjs` (C38): a picture, a file over 16 KiB and a binary file sealed as opaque bytes, and a path-shaped name refused; a file passed with a card reaches the agent; a piece that is a file opens as text; neither file's words reach the relay's envelopes. The channel's X12b/X12c tests (sealing and upload progress, progress edges, cancel, network failure, timeout/stall and retry) run on fake XHR/core in `src/engine/test/owner-channel.test.mjs`.
- The core's ops natively (`core-wasm/src/tests_invite.rs`), against the owner's side of the core itself.

Windows: nothing here is specific to an operating system.
