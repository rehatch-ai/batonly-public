// The friend page's view of the friend-file rules (X12a: `batonly-core/src/file.rs`
// `FRIEND_FILE_MAX_BYTES`, `check_friend_file`, and the core's `info` op).
//
// X12a is not merged at this head. The values below are a clearly marked
// slice-local STUB of its interface, kept in this one module so X12b works and
// its tests run now, and so replacing them after X12a merges is one edit here
// (or passing a rules object from the real core through `fileRulesFromCore`).
// The core still checks every file itself: this page-side check only refuses a
// file before it is read and drives the lines the friend reads.

/** STUB for X12a core rules: replace with `FRIEND_FILE_MAX_BYTES`, any-type
 *  rules and the core's `info` values when X12a merges. 8 MiB matches the
 *  page's returned-file limit (`PAGE_OPEN_MAX_BYTES`) for now; X12a owns the
 *  final new cap. */
export const X12A_FILE_RULES_STUB = Object.freeze({
  maxBytes: 8 * 1024 * 1024,
  anyType: true,
  maxNameBytes: 255,
});

/** Make a frozen rules object from defaults, checking its cap. */
export function makeFileRules({ maxBytes = X12A_FILE_RULES_STUB.maxBytes, anyType = X12A_FILE_RULES_STUB.anyType, maxNameBytes = X12A_FILE_RULES_STUB.maxNameBytes } = {}) {
  if (!Number.isSafeInteger(maxBytes) || maxBytes <= 0) throw new RangeError('file rules: maxBytes must be a positive whole number');
  if (!Number.isSafeInteger(maxNameBytes) || maxNameBytes <= 0) throw new RangeError('file rules: maxNameBytes must be a positive whole number');
  if (typeof anyType !== 'boolean') throw new RangeError('file rules: anyType must be true or false');
  return Object.freeze({ maxBytes, anyType, maxNameBytes });
}

/** The page's default rules while X12a is a stub. */
export const FRIEND_FILE_RULES = makeFileRules();

/**
 * Read the rules from a loaded core when X12a's `info` exposes them, else the
 * stub. Kept pluggable so a later core/real X12a can supply the cap without
 * touching the card or the channel.
 */
export function fileRulesFromCore(core) {
  try {
    const info = core?.call?.('info') ?? {};
    return makeFileRules({
      maxBytes: Number.isSafeInteger(info.friend_file_max_bytes) ? info.friend_file_max_bytes : X12A_FILE_RULES_STUB.maxBytes,
      anyType: typeof info.friend_file_any_type === 'boolean' ? info.friend_file_any_type : X12A_FILE_RULES_STUB.anyType,
      maxNameBytes: Number.isSafeInteger(info.friend_file_name_max_bytes) ? info.friend_file_name_max_bytes : X12A_FILE_RULES_STUB.maxNameBytes,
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

/**
 * The page's early check of a chosen file, in the core's order: size first,
 * then name. Type is the core's to decide (X12a: any type); nothing here is
 * executed or shown, only the name is kept as text.
 * Returns `file.too_large`, `file.name`, or null.
 */
export function checkFile(file, rules = FRIEND_FILE_RULES) {
  const size = fileByteSize(file);
  if (!Number.isFinite(size) || size < 0 || size > rules.maxBytes) return 'file.too_large';
  const name = String(file?.name ?? '');
  if (name === '' || encoder.encode(name).length > rules.maxNameBytes || /[\u0000-\u001f\u007f]/.test(name)) return 'file.name';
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
