// The real owner channel (C67, #1468): every fixed value of this folder, in one named place.

/** The one record the channel keeps in the page's store (key/store.mjs): the owner's pin, the grant, the last Agent
 *  Card, the join waiting for its answer, the cards passed and what is not yet pushed. Forget wipes it with the rest.
 *  It holds no key. */
export const ENGINE_RECORD = 'engine';

/** `card.list`'s lifetime at the relay (envelope.md § TTL: 24 hours). */
export const LIST_TTL_S = 24 * 3600;

/** How long a friend's file waits at the relay for the owner's computer to fetch it: the relay keeps a page's file
 *  7 days at most (relay.md § Browsers, `[browser] file_max_ttl_secs`) and answers with what it keeps. */
export const FILE_TTL_MS = 7 * 24 * 3600 * 1000;

/** How long passing a card may wait for its file to be at the store (`blob.put` and the upload of the sealed file,
 *  up to the loaded core's cap; the page's rules are in `card/file-rules.mjs`) before the pass is refused as timed
 *  out (`relay.transfer_timeout`). */
export const FILE_SEND_MS = 120_000;

/** How long opening a piece's file may wait for `blob.get` and the download before it is `relay.transfer_timeout`. */
export const FILE_OPEN_MS = 120_000;

/** How long a transfer may make no progress before it is stopped as stalled (`relay.transfer_timeout`): no bytes sent
 *  on the browser XHR upload path (suspended once all bytes are sent, so a slow store response waits only on
 *  `FILE_SEND_MS`), or no bytes received for a download. Progress resets this wait; the whole transfer also stays
 *  within `FILE_SEND_MS`/`FILE_OPEN_MS` above. The fetch upload path (Node/tests) has no bytes-sent progress, so only
 *  the whole-time limit applies there. */
export const FILE_STALL_MS = 30_000;

/** The largest file the page opens, bytes (core-wasm PAGE_OPEN_MAX_BYTES, 8 MiB): a larger reference is not fetched. */
export const PAGE_OPEN_MAX_BYTES = 8 * 1024 * 1024;

/** How many envelopes that carried a file from the owner's computer are kept (the oldest goes first), so the file can
 *  be opened after a reload: the core reads the file's key from the envelope again with the page's own key
 *  (`file_reopen`). They are kept sealed, as they came, with the rest of the page's data (Forget wipes them). */
export const FILE_ENVELOPES_KEPT = 8;

/** How long a card that came back stays on the page (C39, Sam 12 Dec: "A · Stay for 30 days"; N9's table: 30 days
 *  after it came back, like the owner's own copy). After that the page drops it at its next start. */
export const BACK_KEPT_MS = 30 * 24 * 3600 * 1000;
