// The friend page's view of the friend-file rules (`batonly-core/src/file.rs`
// `FRIEND_FILE_MAX_BYTES`, `check_friend_file`, and the core's `info` op).
//
// The page must never promise more than the loaded core and relay accept. At
// this head the shipped core and relay take 16 KiB text documents only, so the
// default and fallback rules below say exactly that. Future rules are read
// from the core's `info` only when it advertises them (`friend_file_any_type`
// and a larger `friend_file_max_bytes`); until then the page keeps the honest
// 16 KiB text-document limits and its pre-check matches the core's order.
// The core still checks every file itself: this page-side check only refuses a
// file before it is read and drives the lines the friend reads.

/** What the shipped core and relay actually accept at this head: 16 KiB of
 *  text, checked by name, names up to 255 UTF-8 bytes. */
export const SUPPORTED_CORE_FILE_RULES = Object.freeze({
  maxBytes: 16 * 1024,
  anyType: false,
  maxNameBytes: 255,
});

/** Test-only fixture for the future any-type/new-cap rules. Production never
 *  defaults to it: rules for a larger cap or any type are used only when the
 *  loaded core's `info` advertises them (`fileRulesFromCore`). */
export const FUTURE_FILE_RULES_FIXTURE = Object.freeze({
  maxBytes: 8 * 1024 * 1024,
  anyType: true,
  maxNameBytes: 255,
});

/** Make a frozen rules object from defaults, checking its cap. */
export function makeFileRules({
  maxBytes = SUPPORTED_CORE_FILE_RULES.maxBytes,
  anyType = SUPPORTED_CORE_FILE_RULES.anyType,
  maxNameBytes = SUPPORTED_CORE_FILE_RULES.maxNameBytes,
} = {}) {
  if (!Number.isSafeInteger(maxBytes) || maxBytes <= 0) throw new RangeError('file rules: maxBytes must be a positive whole number');
  if (!Number.isSafeInteger(maxNameBytes) || maxNameBytes <= 0) throw new RangeError('file rules: maxNameBytes must be a positive whole number');
  if (typeof anyType !== 'boolean') throw new RangeError('file rules: anyType must be true or false');
  return Object.freeze({ maxBytes, anyType, maxNameBytes });
}

/** The page's default rules: the shipped core's supported limits. */
export const FRIEND_FILE_RULES = makeFileRules();

/**
 * Read the rules from a loaded core when its `info` exposes them. Missing or
 * unrecognized values keep the supported 16 KiB text-document rules; any type
 * is used only when the core explicitly says `friend_file_any_type: true`.
 */
export function fileRulesFromCore(core) {
  try {
    const info = core?.call?.('info') ?? {};
    return makeFileRules({
      maxBytes: Number.isSafeInteger(info.friend_file_max_bytes) && info.friend_file_max_bytes > 0
        ? info.friend_file_max_bytes
        : SUPPORTED_CORE_FILE_RULES.maxBytes,
      anyType: info.friend_file_any_type === true,
      maxNameBytes: Number.isSafeInteger(info.friend_file_name_max_bytes) && info.friend_file_name_max_bytes > 0
        ? info.friend_file_name_max_bytes
        : SUPPORTED_CORE_FILE_RULES.maxNameBytes,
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
