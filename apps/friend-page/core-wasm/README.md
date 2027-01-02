# The protocol core in the friend's page (C30, #1431)

`batonly-core`, unchanged, built for WebAssembly, as the design note decides
([N13 and N8](../../../docs/dev/phase2d-note-part1.md)). C1's proof
([spike #1402](../../../docs/spikes/1402-browser-crypto.md)) is the starting
point; its throwaway copies of sealing and opening are replaced here by the
core's own API.

| Path | What it is |
| --- | --- |
| `src/lib.rs` | The ops: one JSON-in, JSON-out entry point (`call`). Plain Rust; the native tests run it too |
| `src/abi.rs` | The wasm memory interface (wasm32 only), the one place with `unsafe`. Imports only `env.bc_random`, backed by `crypto.getRandomValues`. No wasm-bindgen |
| `src/vectors.rs` | Test ops (feature `test-vectors`), never in a shipped build |
| `build.sh` | `./build.sh` makes `../src/lib/core/batonly_core.wasm`; `./build.sh test` the test build. Prints the SHA-256. Neither file is committed |
| `../src/lib/core/core.js`, `core.d.ts` | What the page imports: `loadCore`, `call`, `sealWith`, `newKeyWith`, `sealFile`, `openFile` |
| `tests/refusals.expect.json` | The code `open` must give for each malformed or refused envelope |
| `browser-test/` | The same checks in Node, and in headless Chromium, Firefox and WebKit through Playwright (CI jobs `friend's page core (browsers)`: Chromium and Firefox, on GitHub-hosted macOS; `friend's page core (WebKit, Linux)`: WebKitGTK). WebKitGTK is tested in CI on Linux; Safari is checked by hand by Tess before the phase merges (the ops repository's notes). With them the friend's key of C32 (`key-checks.js`, `key.html`) |

## The keys (N8)

- **Device key (Ed25519):** a WebCrypto key the page cannot export. It never
  enters the core. Two calls are split for it:
  - **Seal, then attach the signature:** `seal` returns `signing_input`
    (`"batonly-envelope-v1" 0x0A JCS(h) 0x0A ct`); WebCrypto signs it;
    `seal_finish` verifies the signature strictly as the sender's before it
    returns the envelope. In the core: `envelope::seal_unsigned` and
    `UnsignedEnvelope::attach_signature`, with every check of `seal`.
  - **The encryption key statement's outside signer:** `key_new` returns the
    statement's `signing_input`; `key_finish` attaches the signature, checks it
    as `EncKeyStatement::verify` would, and starts the ring or rotates it. In
    the core: `EncKeyStatement::unsigned`, `UnsignedStatement::attach_signature`,
    `EncKeyRing::with_signed_current` and `rotate_to_signed`.
- **Encryption key (X25519):** made and used inside the core. It leaves only
  as `stored` (`EncKeyRing::export`), which the page keeps in its origin's
  IndexedDB and gives back with `ring_load` (`EncKeyRing::import`, which
  verifies every statement against the device ID). `ring_forget` drops it.
  The core's buffers are wiped after each call; JavaScript strings holding
  `stored` cannot be.

## A friend's file

The rules are in one place, `batonly_core::file`: **any file type** is
accepted as opaque bytes (text, pictures, PDFs, archives, executable-looking
files and empty files alike), at most **64 MiB** per file
(`FRIEND_FILE_MAX_BYTES`). Nothing in the core parses or runs a file's
contents, and its name is only a display label (1 to 255 UTF-8 bytes, no
control character, no `/` or `\`, not `.` or `..`). A file over the cap is
`file.too_large`; a bad name is `file.name`; the old text-only refusals
`file.kind` and `file.not_text` are gone. The media type from the name is an
advisory hint only (`media_type_for`). The same module exports the task and
storage limits (`FRIEND_FILES_MAX_PER_TASK`, `FRIEND_TASK_FILES_MAX_BYTES`,
`FRIEND_STORAGE_PER_FRIEND_*`, `FRIEND_STORAGE_TOTAL_*`), the
`FriendStorageAccounting` interface with an in-memory ledger, and streaming
`FriendFileSealer`/`FriendFileOpener` wrappers that enforce the cap while the
blob layer authenticates every chunk and checks the size and SHA-256.

The relay's `[browser] file_max_bytes` setting now defaults to the same
64 MiB cap, and its total blob storage cap defaults to 10 GiB; the page's
picker still asks for text files and keeps its 16 KiB early guard, and the
connector folder still accepts only UTF-8 text at up to 16 KiB per card,
until those separate changes land.
The limits are exposed in `info` (`friend_file_max_bytes`,
`friend_files_max_per_task`, `friend_task_files_max_bytes`, and the storage
values).

- **Sealing.** `sealFile` (core.js) refuses a file over the limit before it
  reads it; `file_seal` checks its name and size again before anything is
  sealed. It is sealed as a blob, as the app does
  (`batonly_core::blob`, a fresh content key per file), and the page gets the
  ciphertext and a handle; no call gives the key to the page's script (a
  script that seals to a key of its own could still read the keys of files it
  sealed itself, whose bytes it already has). The page uploads the ciphertext
  (`blob.put`, readable by the owner's computer) and puts
  `{"batonly_file": handle, "blob_id", "expires_at"}` where the file's part
  goes in the `seal` payload; the core puts the A2A file part with its key
  there, inside the envelope sealed to the owner's computer. The key is let
  go once `seal_finish` succeeds; `file_forget` lets a file go unsent. A file
  goes in one envelope only: sealing it again lets go of an older seal that
  still waits with it, so that one can no longer be finished. At most
  8 sealed files wait (`MAX_PENDING_FILES`), oldest dropped.
- **Opening.** `open` takes the key out of every file part it returns and
  adds `batonly_file` (a handle) or `batonly_file_refused` (a code: a
  malformed reference, or one over `PAGE_OPEN_MAX_BYTES`, 8 MiB, since the
  page holds a file in memory). `openFile` with the downloaded ciphertext
  checks every chunk, then the size and SHA-256, before it gives anything
  back (`file.decrypt`, `file.integrity`); `text` is set only for a text kind
  that is UTF-8, and the page shows a file only as text. A file over the
  limit is shown as one plain line in its place, Dee's words in
  `src/card/strings.mjs` (`fileTooBig`), chosen by `refusedFileLine` in
  `src/card/returned-file.mjs` for the piece's view (C38/C39) to use. The
  8 MiB is one named constant, a value Sam can change. The core keeps at
  most 64 received keys (`MAX_RECEIVED_FILES`); a handle that is gone
  (dropped, forgotten, `ring_forget`, a reload) is `file.unknown`.
  `file_reopen` of the stored envelope gives new handles: every check of
  `open` but the replay check, nothing committed, and only the file parts
  come back, so there is nothing to act on twice. `batonly_file` and
  `batonly_file_refused` are set only by the core; a sender's own are
  dropped. Check `batonly_file_refused` first.
- **Tests.** Natively (`src/tests.rs`: the owner's side opens with the app's
  own `envelope::open` and `blob::open`), and in the browsers
  (`browser-test/checks.js`, step 8): the limit and one byte over, the
  opaque any-type checks (including a bad name and a file over 16 KiB), the
  round trip, the repo's blob vector (`blob.vector.json`) opened through the
  shipped build's own ops, a changed byte, and a key that is gone (forgotten,
  a reload, then `file_reopen`; and an envelope sealed to an encryption key
  pruned after 14 days, `envelope.stale_key`).
- **Left to C38 and C31:** the button, the upload and download over the
  relay connection, and the friend's words for each refusal.

## Opening, and replays

`open` prunes expired entries from the receiver state the page passes in,
opens the envelope with `envelope::open`, commits it, and returns the new
state. The state is the page's to keep (C31, C32), and replay protection
holds only if the page passes the newest state to every `open`, runs one
`open` at a time across its tabs (a Web Lock), and stores the returned state
before it acts on the payload: the app's rule of one lock across open and
commit. A missing `state` member is refused; `null` means "before the first
open".

## Refusals

`open` runs `envelope::open` itself, so a refusal carries the errors.md code
the app gives (`envelope.malformed`, `envelope.bad_signature`, ...), with
`should_reply`, `authenticated`, `paired` and the header when it parsed. The
native test runs every case of `refusal_cases` through both this crate's op
and the core's `envelope::open` and checks both against
`tests/refusals.expect.json`; the browsers check the wasm build against the
same file. Other refusals have stable codes of their own: `request.invalid`,
`seal.*`, `key.*`, `jcs.*`, and `receiver.sender_full` (not an errors.md
code: the sender has too many live entries in the seen set). If the core panics (an abort in wasm), every later
call throws `core.stopped`; load a new core and `ring_load` again.

## Left to later issues

- **C32** (built, [`../src/key/`](../src/key/README.md)): the device key and
  `stored` in IndexedDB, the 30-day change and pruning, sending the
  statement, one `open` at a time across tabs, "Forget this browser".
- **C31 and C33:** the relay connection and the friend's side of pairing are
  TypeScript. The pairing session types in `pairing/session.rs` take a
  `&DeviceKey` only for its device ID; if C33 wants them in the core, that is
  a small change there (C1). The joiner's provisional admission is already in
  `open`: `joining_inviter` for six-word pairing (`pair.*`), `joining_owner`
  for an invite link (`invite.accept` and `invite.decline` from the link's
  owner, `invite::handshake::kind::FRIEND_FROM_OWNER`; C67 part two, tested in
  `src/tests_joining.rs`). Never both.
- **Device key rotation** (`pairing::Rotation`, `own_rotation`) is not split:
  the friend's page never rotates its device key (a new browser is a new link).
- **Loading the wasm under the content policy:** N7's `connect-src` lists only
  the relay and the file store, and `fetch` of the page's own `.wasm` file is
  governed by `connect-src`. C29 either adds `'self'` to `connect-src` or
  bundles the bytes into the script; `loadCore` takes bytes, a module or a
  response, so either works.
