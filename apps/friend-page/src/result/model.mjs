// Result files and task states for the friend page, as plain data. Pure: no DOM,
// no clock, no network, no store. The view (view.mjs) only turns what
// `resultScreen()` returns into elements.
//
// The record shape comes from the merged task-run core
// (`crates/batonly-connector/src/daemon/box_task_run.rs`): its states map to
// pending, running, done, failed, timeout and stopped, and its `result_files`
// entries are relative paths under the friend's results folder. Every entry
// is treated as untrusted here: paths outside the core's safe grammar are
// refused, saved names follow the app's allow-list rule
// (`crates/batonly-client/src/results.rs`: keep a document, image, audio or
// video extension; add `.txt` to everything else), and the core's count and
// size bounds are repeated on the page.

import { fileSizeLabel } from '../card/file-rules.mjs';
import { TASK_RUN_LIMITS, taskStateOf } from './task-run.mjs';
import { resultWords } from './strings.mjs';

/** The result-file limits the page enforces, matching the task-run core's defaults. */
export function makeResultLimits({
  maxFiles = TASK_RUN_LIMITS.maxFiles,
  maxFileBytes = TASK_RUN_LIMITS.maxFileBytes,
  maxTotalBytes = TASK_RUN_LIMITS.maxTotalBytes,
} = {}) {
  for (const [name, value] of [['maxFiles', maxFiles], ['maxFileBytes', maxFileBytes], ['maxTotalBytes', maxTotalBytes]]) {
    if (!Number.isSafeInteger(value) || value <= 0) throw new RangeError(`result limits: ${name} must be a positive whole number`);
  }
  return Object.freeze({ maxFiles, maxFileBytes, maxTotalBytes });
}

export const RESULT_LIMITS = makeResultLimits();

const encoder = new TextEncoder();

// The task-run core's path grammar: each segment is 1 to 128 ASCII letters,
// digits, '.', '-' or '_', does not end in a dot, and is not a Windows device
// name; the whole relative path is at most 512 bytes.
const MAX_COMPONENT_BYTES = 128;
const MAX_RELATIVE_PATH_BYTES = 512;
const SAFE_COMPONENT = /^[A-Za-z0-9._-]+$/;
const RESERVED_STEM = /^(?:CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])$/;

function validComponent(part) {
  if (part === '' || part === '.' || part === '..' || part.endsWith('.')) return false;
  if (encoder.encode(part).length > MAX_COMPONENT_BYTES) return false;
  if (!SAFE_COMPONENT.test(part)) return false;
  const stem = part.split('.')[0].toUpperCase();
  return !RESERVED_STEM.test(stem);
}

/** A safe relative result path from the task-run core, or null when it is refused. */
export function normaliseResultPath(raw) {
  if (typeof raw !== 'string' || raw === '' || encoder.encode(raw).length > MAX_RELATIVE_PATH_BYTES) return null;
  if (raw.includes('\0') || raw.includes('\\') || raw.startsWith('/')) return null;
  const parts = raw.split('/');
  if (!parts.every(validComponent)) return null;
  return parts.join('/');
}

// ---------------------------------------------------------------- safe saved names
// Mirrors the app's own saved-result-name rule so a browser download is never
// named like a program, a script, a hidden file or a Windows device.
// `crates/batonly-client/src/results.rs` is the authority for the allow list.

export const RESULT_NAME_MAX_BYTES = 200;

const FORMAT_CHAR = /[\u00ad\u0600-\u0605\u061c\u06dd\u070f\u0890-\u0891\u08e2\u180e\u200b-\u200f\u202a-\u202e\u2060-\u2064\u2066-\u206f\ufeff\ufff9-\ufffb\u{110bd}\u{110cd}\u{13430}-\u{1343f}\u{1bca0}-\u{1bca3}\u{1d173}-\u{1d17a}\u{e0001}\u{e0020}-\u{e007f}]/u;
const BLANK_LIKE = /[\u00a0\u034f\u115f\u1160\u1680\u17b4\u17b5\u180b-\u180d\u180f\u2000-\u200a\u2028\u2029\u202f\u205f\u2800\u3000\u3164\ufe00-\ufe0f\uffa0\u{e0100}-\u{e01ef}]/u;
const SLASH_LIKE = /[\u2044\u2215\u2216\u29f5\u29f8\u29f9\ufe68\uff0f\uff3c]/gu;
const CONTROL = /\p{Cc}/u;

const ALLOWED_EXTENSIONS = new Set([
  // Documents
  'txt', 'md', 'markdown', 'rst', 'csv', 'tsv', 'json', 'jsonl', 'yaml', 'yml', 'toml', 'log',
  'pdf', 'docx', 'xlsx', 'pptx',
  // Images
  'png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp', 'tif', 'tiff', 'heic', 'avif',
  // Audio
  'mp3', 'wav', 'flac', 'ogg', 'opus', 'm4a', 'aac',
  // Video
  'mp4', 'mov', 'webm', 'mkv', 'm4v',
]);

const trimDotsSpace = (s) => s.replace(/^[.\s]+|[.\s]+$/gu, '');
const trimEndDotsSpace = (s) => s.replace(/[.\s]+$/gu, '');

function fitsBytes(name, max) {
  if (encoder.encode(name).length <= max) return name;
  const dot = name.lastIndexOf('.');
  const hasExt = dot > 0 && name.length - dot - 1 < 16;
  const stem = hasExt ? name.slice(0, dot) : name;
  const ext = hasExt ? name.slice(dot) : '';
  const extBytes = encoder.encode(ext).length;
  let out = '';
  for (const c of stem) {
    if (encoder.encode(out + c).length + extBytes > max) break;
    out += c;
  }
  return out + ext;
}

function isDeviceName(name) {
  const stem = name.split('.')[0].trimEnd().toUpperCase();
  if (['CON', 'PRN', 'AUX', 'NUL', 'CONIN$', 'CONOUT$'].includes(stem)) return true;
  return /^(?:COM|LPT)[0-9\u00b9\u00b2\u00b3]$/u.test(stem);
}

/** A safe display/download file name from untrusted input, never empty. */
export function safeFileName(raw, fallback = 'result') {
  const last = String(raw ?? '').split(/[\/\\]/).pop() ?? '';
  let cleaned = '';
  for (const c of last.normalize('NFC')) {
    if (':*?"<>|'.includes(c)) continue;
    if (CONTROL.test(c) || FORMAT_CHAR.test(c)) continue;
    cleaned += SLASH_LIKE.test(c) ? '_' : c;
    SLASH_LIKE.lastIndex = 0;
  }
  cleaned = trimDotsSpace(cleaned);
  if (cleaned === '') return fallback;
  const fitted = trimEndDotsSpace(fitsBytes(cleaned, RESULT_NAME_MAX_BYTES));
  if (fitted === '') return fallback;
  if (isDeviceName(fitted) || fitted.startsWith('-')) return `_${fitted}`;
  return fitted;
}

function extensionOf(name) {
  const dot = name.lastIndexOf('.');
  if (dot <= 0) return null;
  return name.slice(dot + 1);
}

function nameNeedsTxt(raw) {
  const last = String(raw ?? '').split(/[\/\\]/).pop().normalize('NFC');
  const oddEnd = /[.\s]$/u.test(last);
  let oddChar = false;
  for (const c of last) {
    if (':*?"<>|'.includes(c) || CONTROL.test(c) || FORMAT_CHAR.test(c) || BLANK_LIKE.test(c)) {
      oddChar = true;
      break;
    }
  }
  const trimmed = trimDotsSpace(last);
  const device = isDeviceName(trimmed);
  const leadingDotOnly = last.startsWith('.') && !trimmed.includes('.');
  const dot = last.lastIndexOf('.');
  const emptyStem = dot >= 0 && trimDotsSpace(last.slice(0, dot)) === '';
  return oddEnd || oddChar || device || leadingDotOnly || emptyStem;
}

/**
 * The name a result file is saved under, and whether `.txt` was added. An
 * extension on the app's allow list is kept only when the original name also
 * passes every name check; everything else gets `.txt` added, never dropped.
 */
export function resultFileName(raw, fallback = 'result') {
  const name = safeFileName(raw, fallback);
  const rawLast = String(raw ?? '').split(/[\/\\]/).pop() ?? '';
  const ext = extensionOf(name);
  const rawExt = extensionOf(rawLast.normalize('NFC'));
  const keeps = !nameNeedsTxt(rawLast)
    && ext !== null
    && ALLOWED_EXTENSIONS.has(ext.toLowerCase())
    && rawExt !== null
    && rawExt.toLowerCase() === ext.toLowerCase();
  return keeps ? { name, addedTxt: false } : { name: `${name}.txt`, addedTxt: true };
}

function uniqueSaveName(name, used) {
  if (!used.has(name.toLowerCase())) {
    used.add(name.toLowerCase());
    return name;
  }
  const dot = name.lastIndexOf('.');
  const stem = dot > 0 ? name.slice(0, dot) : name;
  const ext = dot > 0 ? name.slice(dot) : '';
  for (let n = 2; ; n++) {
    const next = `${stem}-${n}${ext}`;
    if (!used.has(next.toLowerCase())) {
      used.add(next.toLowerCase());
      return next;
    }
  }
}

// ---------------------------------------------------------------- model and view data

function sizeOf(v) {
  return typeof v === 'number' && Number.isFinite(v) && v >= 0 ? Math.floor(v) : null;
}

function knownSize(sizes, path) {
  if (!sizes || typeof sizes !== 'object') return null;
  if (sizes instanceof Map) return sizeOf(sizes.get(path));
  return sizeOf(sizes[path]);
}

/**
 * The page's model of one task-run record:
 * `{state, taskId, files, refusal, limits}`.
 *
 * Result files are listed only for a `done` task, because the task-run core
 * copies results out only for a succeeded run and removes them otherwise.
 * Over the file count, a refused entry stays in the list as `refused` so the
 * friend sees which file could not be used; a task over the count is refused
 * as a whole (`result.too_many`).
 *
 * @param {object|null} record task-run core record shape (snake_case)
 * @param {{limits?: object, sizes?: Map<string, number>|Record<string, number>|null}} [options]
 */
export function resultModel(record, { limits = RESULT_LIMITS, sizes = null } = {}) {
  const lim = makeResultLimits(limits);
  const state = taskStateOf(record?.state);
  const taskId = typeof record?.task_id === 'string' ? record.task_id : '';
  const base = { state, taskId, files: [], refusal: null, limits: lim };
  if (state !== 'done') return base;
  const rawFiles = Array.isArray(record?.result_files) ? record.result_files : [];
  if (rawFiles.length === 0) return base;
  if (rawFiles.length > lim.maxFiles) return { ...base, refusal: 'result.too_many' };

  const used = new Set();
  const files = [];
  let total = 0;
  for (let i = 0; i < rawFiles.length; i++) {
    const raw = rawFiles[i];
    const path = normaliseResultPath(raw);
    if (path === null) {
      files.push({ key: `unsafe:${i}`, path: null, label: null, name: null, size: null, state: 'refused', code: 'result.unsafe_name' });
      continue;
    }
    const baseName = path.split('/').pop();
    const { name } = resultFileName(baseName, 'result');
    const saveName = uniqueSaveName(name, used);
    const size = knownSize(sizes, path);
    if (size !== null && size > lim.maxFileBytes) {
      files.push({ key: path, path, label: path, name: saveName, size, state: 'refused', code: 'result.too_large' });
      continue;
    }
    if (size !== null && total + size > lim.maxTotalBytes) {
      files.push({ key: path, path, label: path, name: saveName, size, state: 'refused', code: 'result.total_too_large' });
      continue;
    }
    if (size !== null) total += size;
    files.push({ key: path, path, label: path, name: saveName, size, state: 'available', code: null });
  }
  return { ...base, files };
}

/**
 * What the view draws for one record and its per-file download drafts.
 * `fileStates` maps a file key (the relative path) to `{state, code}` with
 * state `downloading`, `saved` or `refused`.
 */
export function resultScreen(record, { ownerName = null, limits = RESULT_LIMITS, sizes = null, fileStates = null } = {}) {
  const model = resultModel(record, { limits, sizes });
  const w = resultWords(ownerName);
  const words = w.states[model.state] ?? w.states.unknown;
  const draftOf = (key) => {
    if (!fileStates) return null;
    if (fileStates instanceof Map) return fileStates.get(key) ?? null;
    return Object.prototype.hasOwnProperty.call(fileStates, key) ? fileStates[key] : null;
  };
  const files = model.files.map((f) => {
    const draft = f.state === 'refused' ? null : draftOf(f.key);
    const state = f.state === 'refused' ? 'refused' : (draft?.state ?? f.state);
    const code = f.state === 'refused' ? f.code : (draft?.code ?? null);
    return {
      key: f.key,
      path: f.path,
      label: f.path ?? w.fileFallback,
      name: f.name,
      size: f.size,
      sizeLabel: f.size === null ? '' : fileSizeLabel(f.size),
      state,
      code,
      buttonLabel: state === 'downloading' ? w.downloading : w.download,
      disabled: state === 'refused' || state === 'downloading',
      said: state === 'saved' ? w.saved : state === 'refused' ? w.refusal(code) : '',
    };
  });
  return {
    state: model.state,
    taskId: model.taskId,
    heading: words.heading,
    line: words.line,
    filesHeading: model.files.length > 0 ? w.filesHeading : '',
    refusal: model.refusal === null ? '' : w.refusal(model.refusal),
    files,
  };
}
