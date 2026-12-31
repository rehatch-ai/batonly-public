# C38: "+ Add a file" in the browser (#1439)

Phase 2D, from N22 ([phase2d-note-part2.md § 8](../phase2d-note-part2.md#8-n22-a-friends-file)), C25 ([c25-friend-file.md](c25-friend-file.md): the owner's side) and C68 (the core's sealing in the browser, PR 1608). Two pull requests, each from the tip of `feature/phase2d-pass-a-card`:

1. **The engine side** (this note's first part): the page's channel seals, sends and opens a friend's file. No words.
2. **The card** (C38 part two): "+ Add a file", the line before the friend chooses, the refusals, the chosen file on the card, and a piece that is a file opened and saved, in Dee's words.

## Part one: the engine side

- **Chosen, checked, sealed.** `seal_file` gives the chosen file to the core's `sealFile` at once (C68: the size before the file is read, then its name). The shipped core accepts any file type as opaque bytes up to 64 MiB, with the extension only an advisory media type and no kind or UTF-8 refusal, so the current refusals are `file.too_large` and `file.name`; the page keeps its 16 KiB text-document rules while the relay still caps page uploads at 16 KiB. The sealed bytes wait in the page's memory under the core's handle; the file's key never leaves the core. Nothing is stored: a reload forgets a file not yet passed.
- **Passed.** A pass with a file is taken only on a card whose switch is on, never on "Something else" (card.md rule 8, `card_file_not_allowed`). The channel asks the relay for an upload slot (`blob.put`, readable by the owner's computer only, 7 days at most: the relay clamps a page's file to `[browser] file_max_ttl_secs`), puts the sealed bytes with one `PUT`, and only then seals the pass with the file's part after the note. The upload runs outside the channel's one-at-a-time chain, within 2 minutes; a file that could not go gives the relay's code (`relay.quota_exceeded`, `relay.not_allowed`, `relay.rate_limited`) or `relay.transfer`, the card is not passed and the file stays chosen. A file uploaded for a pass that did not go is deleted at the relay (`blob.delete`), so it does not count against the browser's files for 7 days. `blob.put` is never sent again by the connection itself: a second slot would be a second file, and a wait for the relay's rate would hold every push behind it.
- **Left at the relay (accepted).** When the relay refuses a pass after the owner's first answer, the file uploaded for it is not deleted: it stays at the relay, 7 days at most, and then expires. Randy ruled this acceptable for C38.
- **The file store.** A signed address is fetched only on the build's file store (`deploy/targets.mjs` `fileStore`, already in the content policy's `connect-src`); any other origin is refused before anything is fetched. No redirect is followed, no credentials are sent, and a download is read only up to the size the relay gave. A signed address is never logged or stored.
- **A piece that is a file** (C25) shows on its version as `file {name, mediaType, refused}`: the owner's computer's name and kind, as untrusted text, and the core's refusal when the page will not open it (`file.too_large` over 8 MiB, `file.malformed`). Never the handle or the blob's ID. `open_file` asks `blob.get`, refuses a size other than the sealed length the reference names before anything is downloaded (`file.integrity`), downloads within 2 minutes, and has the core check the file whole (every chunk, the size, the SHA-256) before it gives the page its text; a file that is not text gives no text. The page never gets the bytes.
- **After a reload** the core holds no key for a piece's file. The channel keeps the newest 8 envelopes that carried a file, sealed as they came (one naming only files a newer one names goes), and the core reads the key from the envelope again with the page's own key (`file_reopen`, every check of `open` but the replay check, nothing committed).

### The owner harness

`friend_page_owner.rs` now has the relay's memory file store, a script for a piece that is a file (`complete_file`) and `submitted`, what the agent was given for each card (the proof that a friend's file reached it).

### Tests

- `src/engine/test/owner-channel.test.mjs`: a file refused or sealed when chosen; a pass with a file (the slot for the owner only, the `PUT` to the page's own store, the part after the note, nothing of the file stored); rule 8; each way a file could not go, the card not passed, the file kept and an uploaded one deleted; `drop_file`; `stop()` during a transfer; a piece that is a file opened, refused, gone, of another size than its reference, cut, damaged, not text; after a reload.
- `src/engine/test/wire.test.mjs`: the pass's parts with a file; a version's file, never its handle.
- `src/relay/test/files.test.mjs`, `connection.test.mjs`: the file store only, the exact size; the two relay frames.
- `tests/engine-e2e.mjs`, on the real core, relay and connector: refusals before sealing; a file passed reaches the agent; a piece that is a file opens as text; none of the files' words in the relay's envelopes.

Windows: nothing here is specific to an operating system.

## Part two: the card

- **Before choosing.** "+ Add a file" (only on a card whose switch is on, never "Something else") opens the device's file picker, with no filter, so a photo can be chosen and told why. Under the button, read with it (`aria-describedby`): "A text document, up to about 5 pages."
- **Refused.** A photo (by its ending, or an `image/` type), a PDF and a Word document are told by the page at once while its effective rules are text-only, without reading the file; anything else goes to the page's core (`seal_file`), which says `file.too_large` or `file.name` (or, only for an explicit future any-type rules set, seals the file). Each shows its line under the button in plain grey, and the file is not put on the card.
- **Chosen.** The file's name alone on the card, cut in the middle with "…" when long so its ending stays, with a "×" read "notes.md, remove". One file a card: the button goes while a file is on it. The "×" lets the core forget the file (`drop_file`).
- **Not sent.** A pass refused because of its file (any `relay.*` or `file.*` code) puts the card back in the friend's hand and the line under the button says why: too many files lately, the browser no longer let in, or (anything else) the connection. No slip; the line is read with the "×". The file stays on the card, except when the page's core no longer holds it (`file.unknown`, `file.failed`): then it is taken off, to be chosen again. A pass that went takes the file with it, whether the answer comes as a `task` or a reload's tasks: the card no longer holds it, so "Pass it again" goes without it. A file still being sealed when the card is passed does not go; a sealed file nobody waits for (another chosen, the card passed, the table closed) is let go (`drop_file`).
- **A piece that is a file.** The back asks the channel once for the version on the screen (`open_file`). "Opening…" shows only after a second. Opened as text, the text is the piece (after the piece's own text, if any) and "Save" saves it as a plain text file under its own name (`fileFor`). Not text: "chart.png can't be shown on this page. ..." and no "Save" (when the piece has text of its own besides the file, "Save" saves that text). An answer that comes while the back is not drawn is kept for it; an error from the owner's computer instead of the file (a revoked grant) ends the wait with "This file can't be opened here. ..." so "Opening…" never stays. Gone at the relay, not whole, or not opened for another reason: Dee's three lines. Over 8 MiB: C68's line. Every name and line goes in as text.

### Tests (part two)

- `src/hands/test/add-file.test.mjs`: Dee's words with and without a first name; a line for every code; the endings told by the page; the middle cut; the pass's handle; on the table, the line before choosing, the refusals, the chosen file and its "×" (a name full of markup stays text), a pass whose file did not go and one that went (by a `task` or `update()`), the file taken off; a sealed file nobody waits for let go; what is read with the button and the "×"; a piece that is a file asked once, "Opening…" after a second, its text and "Save", a file that is not text, an error in place of the file, and an answer kept while the back is not drawn.
- `src/card/test/card-model.test.mjs`, `src/hands/test/words.test.mjs`: the letter check lets the article of "A text document, ..." through, and nothing else.

## Words (Dee, 15 Dec)

Given for part two, all of them: the line before the friend chooses ("A text document, up to about 5 pages.", in place of the issue's "Text files only for now, up to about N pages."), one refusal for each code above, the chosen file's name on the card, and the lines of a piece that is a file the page cannot open or show. "Save" hands over only a text file, so a returned file that is not text gets no "Save".
