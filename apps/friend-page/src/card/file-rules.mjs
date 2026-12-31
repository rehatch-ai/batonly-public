// The friend page's view of the friend-file limits (`batonly-core/src/file.rs`
// `FRIEND_FILE_MAX_BYTES`, `check_friend_file`, the core's `info` op and the
// relay's browser upload cap).
//
// The core accepts up to 64 MiB of any type as opaque bytes and the relay's
// `[browser] file_max_bytes` default now matches that cap, but the connector's
// card path is still 16 KiB text documents and the page wiring for larger or
// other-type files is a later slice. The page must never promise more than the
// whole path accepts: it keeps a 16 KiB text-document guard and its early
// photo/PDF/Word refusal until that page/connector wiring lands. The core still
// checks every file itself; this page-side check only refuses a file before it
// is read and drives the lines the friend reads.

/** The page's own 16 KiB guard while the connector path and page wiring stay
 *  at 16 KiB text documents; the relay default is now 64 MiB. Raise this (and
 *  the any-type wording/pre-check) with the page/connector wiring slice. */
export const RELAY_PAGE_FILE_MAX_BYTES = 16 * 1024;

/** The effective page limits at this head: the 16 KiB text-document guard
 *  (even when the core advertises its 64 MiB any-type cap), with names up to
 *  255 UTF-8 bytes. */
export const EFFECTIVE_PAGE_FILE_RULES = Object.freeze({
  maxBytes: RELAY_PAGE_FILE_MAX_BYTES,
  anyType: false,
  maxNameBytes: 255,
});

/** Test-only fixture for the future any-type/new-cap rules. Production never
 *  defaults to it and `fileRulesFromCore` does not use it: the page stays on
 *  the effective 16 KiB text-document rules until the page/connector wiring
 *  allows more. */
export const FUTURE_FILE_RULES_FIXTURE = Object.freeze({
  maxBytes: 8 * 1024 * 1024,
  anyType: true,
  maxNameBytes: 255,
});

/** Make a frozen rules object from defaults, checking its cap. */
export function makeFileRules({
  maxBytes = EFFECTIVE_PAGE_FILE_RULES.maxBytes,
  anyType = EFFECTIVE_PAGE_FILE_RULES.anyType,
  maxNameBytes = EFFECTIVE_PAGE_FILE_RULES.maxNameBytes,
} = {}) {
  if (!Number.isSafeInteger(maxBytes) || maxBytes <= 0) throw new RangeError('file rules: maxBytes must be a positive whole number');
  if (!Number.isSafeInteger(maxNameBytes) || maxNameBytes <= 0) throw new RangeError('file rules: maxNameBytes must be a positive whole number');
  if (typeof anyType !== 'boolean') throw new RangeError('file rules: anyType must be true or false');
  return Object.freeze({ maxBytes, anyType, maxNameBytes });
}

/** The page's default rules: the effective 16 KiB text-document guard. */
export const FRIEND_FILE_RULES = makeFileRules();

/**
 * Read the rules from a loaded core when its `info` exposes them, capped to the
 * page's current 16 KiB guard. The core's `friend_file_max_bytes` is 64 MiB
 * and the relay default matches it, but the connector path and page wiring are
 * still 16 KiB text documents, so the page uses `min(core cap,
 * RELAY_PAGE_FILE_MAX_BYTES)` and keeps text-only rules (`anyType: false`)
 * until that wiring lands. Missing or unrecognized values keep the effective
 * 16 KiB text rules.
 */
export function fileRulesFromCore(core) {
  try {
    const info = core?.call?.('info') ?? {};
    const coreMax = Number.isSafeInteger(info.friend_file_max_bytes) && info.friend_file_max_bytes > 0
      ? info.friend_file_max_bytes
      : EFFECTIVE_PAGE_FILE_RULES.maxBytes;
    return makeFileRules({
      maxBytes: Math.min(coreMax, RELAY_PAGE_FILE_MAX_BYTES),
      anyType: false,
      maxNameBytes: Number.isSafeInteger(info.friend_file_name_max_bytes) && info.friend_file_name_max_bytes > 0
        ? info.friend_file_name_max_bytes
        : EFFECTIVE_PAGE_FILE_RULES.maxNameBytes,
    });
  } catch {
    return FRIEND_FILE_RULES;
  }
}

const encoder = new TextEncoder();

/** A file's byte size, from a browser File/Blob or a test `{name, bytes}`. */
export function fileByteSize(file) {
  if (typeof file?.size === 'number') return file.size;
  const b = file?.bytes;
  if (b instanceof ArrayBuffer) return b.byteLength;
  if (ArrayBuffer.isView(b)) return b.byteLength;
  return 0;
}

/** Characters the core (and the page) refuses in a file name: C0 controls, DEL,
 *  C1 controls, and bidi control characters that would visually reorder a name. */
const BAD_NAME_CHAR = /[\u0000-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/;

/**
 * The page's early check of a chosen file, in the core's order: size first,
 * then name. Type is checked separately by the card when the rules are
 * text-only; nothing here is executed or shown, only the name is kept as text.
 * Returns `file.too_large`, `file.name`, or null.
 */
export function checkFile(file, rules = FRIEND_FILE_RULES) {
  const size = fileByteSize(file);
  if (!Number.isFinite(size) || size < 0 || size > rules.maxBytes) return 'file.too_large';
  const name = String(file?.name ?? '');
  if (name === '' || encoder.encode(name).length > rules.maxNameBytes || BAD_NAME_CHAR.test(name)) return 'file.name';
  return null;
}

/** "8 MB", "1.5 MB", "16 KB" or "512 bytes": plain display text for the cap. */
export function fileSizeLabel(bytes) {
  const n = Number(bytes);
  if (!Number.isFinite(n) || n < 0) return '';
  if (n >= 1024 * 1024) {
    const mb = n / (1024 * 1024);
    return `${Number.isInteger(mb) ? mb : Number(mb.toFixed(1))} MB`;
  }
  if (n >= 1024) {
    const kb = n / 1024;
    return `${Number.isInteger(kb) ? kb : Number(kb.toFixed(1))} KB`;
  }
  return `${Math.round(n)} ${Math.round(n) === 1 ? 'byte' : 'bytes'}`;
}
