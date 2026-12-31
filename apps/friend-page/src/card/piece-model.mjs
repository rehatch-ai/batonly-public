// The back of a card (C37): the piece, its versions, "Save" and "Ask for a change". All the logic, no page
// needed. The piece comes from the agent, so it is UNTRUSTED TEXT: this file never makes HTML from it, and
// the view puts it on the page as text only. "Save" makes a file on the friend's device only; nothing is sent.
//
// A task is as the owner's side sends it: `versions[n-1]` is
// {n, title, text, file?, tookSeconds, webPages}. `toAskChangeMessage()` is the ONE place that knows the
// sent field names, as `toPassMessage()` is for C34, so C30's protocol core changes that one function.

import { closesFence, insideFence, openingFence } from './fences.mjs';
import { pieceWords } from './piece-strings.mjs';
import { words as cardWords } from './strings.mjs';

export const SAVE_TYPE = 'text/plain;charset=utf-8'; // every saved file, whatever the agent says it is
export const MAX_NAME = 80; // characters of a saved file's name, before its extension

// One draft per task: which version is on the screen, and the note slip while it is being written.
export function createPieceDrafts() {
  const byTask = new Map();
  return {
    get(task) {
      let d = byTask.get(task.id);
      if (!d) {
        d = { shown: null, asking: false, note: '', shownEmpty: false, files: {} };
        byTask.set(task.id, d);
      }
      return d;
    },
  };
}

const versionsOf = (task) => (Array.isArray(task?.versions) ? task.versions : []);

// The version on the screen: the latest, until the friend steps back. A new version always shows itself.
function shownIndex(task, draft) {
  const last = versionsOf(task).length - 1;
  if (draft.shown === null || draft.shown > last) return last;
  return draft.shown;
}

// A tap on the version label shows the version before the one on the screen; from Version 1 it goes to the
// newest (Dee, 14 Dec: Version 1 of 2 shows Version 2, not Version 1 again).
export function stepVersion(task, draft) {
  const last = versionsOf(task).length - 1;
  if (last < 1) return;
  const i = shownIndex(task, draft);
  draft.shown = i === 0 ? last : i - 1;
}

// "Ask for a change": the note slip appears and the button becomes "Pass it back".
export function startChange(draft) {
  draft.asking = true;
  draft.shown = null; // the change is asked of the newest version, so that is the one on the screen
  draft.shownEmpty = false;
}
export const setChangeNote = (draft, text) => { draft.note = String(text); };
export function cancelChange(draft) {
  draft.asking = false;
  draft.note = '';
  draft.shownEmpty = false;
}

// "Pass it back": null (and the slip marked, nothing sent) while the note is empty, else the message.
// The change is asked of the LATEST version: Version 2 follows Version 1 whichever one is on the screen.
export function tryPassBack(task, draft) {
  const note = draft.note.trim();
  if (note === '') {
    draft.shownEmpty = true;
    return null;
  }
  return toAskChangeMessage(task.id, note);
}
export const toAskChangeMessage = (id, note) => ({ type: 'ask_change', id, note });

// ---------------------------------------------------------------- a piece that is a file (C38)
// `draft.files[n]`: Version n's file as the page opened it: 'opening' (asked), 'slow' (asked over FILE_OPENING_MS
// ago), `{text, name}` (opened; text null: not a text file), or `{code}` (it could not be opened).

/** How long opening may take before "Opening…" shows (Dee: under about a second, nothing, so nothing flickers). */
export const FILE_OPENING_MS = 1000;

/** The version whose file the page should open now, or null (none, refused by the core, or already asked). */
export function fileToOpen(task, draft) {
  const versions = versionsOf(task);
  const i = shownIndex(task, draft);
  const v = versions[i];
  if (!v?.file || v.file.refused || draft.files[i + 1] !== undefined) return null;
  return i + 1;
}
export function openingFile(draft, n) { draft.files[n] = 'opening'; }
export function slowFile(draft, n) { if (draft.files[n] === 'opening') draft.files[n] = 'slow'; }
/** The versions whose file was asked for and has no answer yet. */
export const pendingFiles = (draft) => Object.keys(draft.files ?? {}).filter((n) => draft.files[n] === 'opening' || draft.files[n] === 'slow').map(Number);
export function openedFile(draft, n, r) {
  draft.files[n] = typeof r?.code === 'string' ? { code: r.code } : { text: typeof r?.text === 'string' ? r.text : null, name: r?.name ?? null };
}

/** The line in the piece's place for a file the page does not show, or '' (C68's line for one over 8 MiB). */
function fileSaid(v, got, w, ownerName) {
  if (v.file.refused === 'file.too_large') return cardWords(ownerName).fileTooBig(v.file.name);
  if (v.file.refused) return w.fileDamaged;
  if (got === 'slow') return w.fileOpening;
  if (!got || got === 'opening') return '';
  if (got.code === 'relay.not_found') return w.fileGone;
  if (got.code === 'relay.transfer_timeout') return w.fileTimedOut;
  if (got.code === 'file.decrypt' || got.code === 'file.integrity' || got.code === 'file.malformed') return w.fileDamaged;
  if (got.code) return w.fileCantOpen;
  if (got.text === null) return w.fileNotShown(got.name ?? v.file.name);
  return '';
}

// ---------------------------------------------------------------- the file "Save" makes

// Also used by markdown.mjs (#882) on the piece it draws.
export const CONTROL = /[\u0000-\u001f\u007f-\u009f]/g; // become a space
// Zero-width, direction and other default-ignorable marks: removed (soft hyphen, Arabic letter mark, Mongolian vowel
// separator, word joiner and invisible operators, variation selectors, tag characters).
export const INVISIBLE = /[\u00ad\u061c\u180e\u200b-\u200f\u202a-\u202e\u2060-\u2064\u2066-\u2069\ufe00-\ufe0f\ufeff\u{e0000}-\u{e007f}]/gu;
const NOT_IN_A_NAME = /[<>:"/\\|?*]/g; // Windows and path characters
const RESERVED = /^(con|prn|aux|nul|com[0-9]|lpt[0-9])$/i;
// What a name the agent chose for a returned file may end in. Anything else gets ".txt" added, so a saved
// file is never named like a program, a web page or a script.
const PLAIN_EXTENSIONS = new Set(['txt', 'md', 'csv', 'log', 'json']);

function cleanBase(raw) {
  let s = String(raw ?? '').normalize('NFC').replace(INVISIBLE, '').replace(CONTROL, ' ').replace(NOT_IN_A_NAME, ' ');
  s = s.replace(/\s+/g, ' ').trim().replace(/^[. ]+/, '').replace(/[. ]+$/, '');
  s = [...s].slice(0, MAX_NAME).join('').trim().replace(/[. ]+$/, '');
  if (RESERVED.test(s) || RESERVED.test(s.split('.')[0] ?? '')) s = `_${s}`;
  return s === '' ? 'piece' : s;
}

// ---------------------------------------------------------------- one fenced block as its own file (C83)

// The info words a fenced block may carry to be handed over as its own file, and the extension each gives.
// The extension comes only from this list, never from the agent's text.
const FENCE_KINDS = new Map([['csv', 'csv'], ['tsv', 'tsv'], ['json', 'json'], ['md', 'md']]);

// CSV formula rule (Randy's review decides; keep it off unless he turns it on): when on, a CSV or TSV cell
// that a spreadsheet would run as a formula gets an apostrophe in front. Off: the block's bytes, unchanged.
export const CSV_FORMULA_GUARD = false;

const lineBody = (line) => line.replace(/\r?\n$|\r$/, '');

// The fenced blocks in `text`, by the one fence rule the screen uses too (fences.mjs). Each {word, inner, closed}:
// `word` the first word after the opening mark, lower case; `inner` the lines between, each with its own line
// ending, less the opening line's indent as CommonMark takes it off.
function fencedBlocks(text) {
  const lines = text.match(/[^\r\n]*(?:\r\n|\r|\n)|[^\r\n]+$/g) ?? [];
  const blocks = [];
  let open = null;
  for (const line of lines) {
    const body = lineBody(line);
    if (open) {
      if (closesFence(body, open)) {
        blocks.push({ word: open.word, inner: open.inner.join(''), closed: true });
        open = null;
      } else {
        open.inner.push(insideFence(line, open));
      }
      continue;
    }
    const o = openingFence(body);
    if (o) open = { ...o, inner: [] };
  }
  if (open) blocks.push({ word: open.word, inner: open.inner.join(''), closed: false });
  return blocks;
}

// The one block "Save" hands over as its own file, or null: exactly one fenced block, closed, with one of
// the four words, and something in it.
function theOneBlock(text) {
  const blocks = fencedBlocks(text);
  if (blocks.length !== 1) return null;
  const [b] = blocks;
  if (!b.closed || !FENCE_KINDS.has(b.word) || b.inner === '') return null;
  return { ext: FENCE_KINDS.get(b.word), text: b.inner };
}

// A cell a spreadsheet would run: one starting with =, + or @, or with a tab or a carriage return. A cell
// starting with - is left alone, so plain negative numbers stay numbers (Steerer, 16 Dec; #1757).
const runsAsFormula = (cell) => /^[=+@\t\r]/.test(cell);

/**
 * The CSV formula rule: an apostrophe in front of every cell that would run as a formula, inside the quotes
 * for a quoted cell. Everything else, quotes, separators and line endings included, is kept as it was.
 * `sep` is ',' for CSV and '\t' for TSV.
 */
export function guardFormulas(text, sep) {
  let out = '';
  let i = 0;
  const n = text.length;
  while (i <= n) {
    // One cell from `i`.
    if (text[i] === '"') {
      let j = i + 1;
      let value = '';
      while (j < n) {
        if (text[j] === '"' && text[j + 1] === '"') { value += '"'; j += 2; continue; }
        if (text[j] === '"') break;
        value += text[j];
        j += 1;
      }
      out += runsAsFormula(value) ? `"'${text.slice(i + 1, j)}` : text.slice(i, j);
      i = j;
      // The closing quote and anything after it up to the separator or line end stays as it was.
      while (i < n && text[i] !== sep && text[i] !== '\n' && text[i] !== '\r') { out += text[i]; i += 1; }
    } else {
      let j = i;
      while (j < n && text[j] !== sep && text[j] !== '\n' && text[j] !== '\r') j += 1;
      const cell = text.slice(i, j);
      out += runsAsFormula(cell) ? `'${cell}` : cell;
      i = j;
    }
    if (i >= n) break;
    if (text[i] === '\r' && text[i + 1] === '\n') { out += '\r\n'; i += 2; } else { out += text[i]; i += 1; }
    if (i === n) break; // a last line ending starts no cell
  }
  return out;
}

// The file for a version: {name, type, text}. A text piece is a plain text file named after the piece's
// title; when it holds exactly one fenced csv, tsv, json or md block (C83), that block alone, named after the
// title with the block's extension. A piece that came back as a file hands over that file: its own text
// under its own name, the name cleaned and given ".txt" unless it already ends in a plain extension. The
// type is always plain text. `formulaGuard`: the CSV formula rule (CSV_FORMULA_GUARD), for CSV and TSV only.
export function fileFor(version, { formulaGuard = CSV_FORMULA_GUARD } = {}) {
  const text = String(version?.text ?? '');
  // Only once the page opened it (C38): until then a returned file has no text here, and the piece saves as text.
  if (version?.file && typeof version.file === 'object' && typeof version.file.text === 'string') {
    const clean = cleanBase(version.file.name);
    const dot = clean.lastIndexOf('.');
    const ext = dot > 0 ? clean.slice(dot + 1).toLowerCase() : '';
    return { name: PLAIN_EXTENSIONS.has(ext) ? clean : `${clean}.txt`, type: SAVE_TYPE, text: version.file.text };
  }
  const block = theOneBlock(text);
  if (block) {
    const sep = block.ext === 'csv' ? ',' : block.ext === 'tsv' ? '\t' : null;
    const body = formulaGuard && sep ? guardFormulas(block.text, sep) : block.text;
    return { name: `${cleanBase(version?.title)}.${block.ext}`, type: SAVE_TYPE, text: body };
  }
  return { name: `${cleanBase(version?.title)}.txt`, type: SAVE_TYPE, text };
}

// ---------------------------------------------------------------- what to draw

/**
 * A file drawn as markdown (#882) only on a positive sign: its name ends in .md, or it has no extension and its media
 * type is text/markdown. A .txt, .csv, .json, .log or anything unknown stays plain text.
 */
export function isMarkdownFile(name, mediaType) {
  const n = typeof name === 'string' ? name : '';
  if (/\.md$/i.test(n)) return true;
  const type = typeof mediaType === 'string' ? mediaType.split(';')[0].trim().toLowerCase() : '';
  return type === 'text/markdown' && !/\.[^./\\]+$/.test(n);
}

const hasText = (s) => typeof s === 'string' && s.trim() !== '';

// Plain data: the view only turns it into elements. Nothing about the piece but its title and text and the
// two lines the design draws; a file type, byte size, task code, turn count, limit or cost is never read.
export function pieceView(task, draft, { ownerName = null } = {}) {
  const w = pieceWords(ownerName);
  const versions = versionsOf(task);
  if (versions.length === 0) return null;
  const i = shownIndex(task, draft);
  const v = versions[i];
  const of = versions.length;
  // C27: a pause code from the owner's connector (`vpn`, `offline`, `cannot_check`, or one this page does not
  // know yet) replaces the web-pages line; the code itself is never shown.
  const paused = typeof v.lookupsPaused === 'string' && v.lookupsPaused !== '';
  const webPages = paused
    ? w.lookupsPausedLine
    : Number.isInteger(v.webPages) && v.webPages > 0
      ? w.webPagesLine(v.webPages)
      : '';
  // A piece that is a file: its text once opened (after the piece's own text, if any), or the line in its place.
  let piece = String(v.text ?? '');
  // The saved file's name: the piece's own title, else the card's (the owner's runtimes send results with no
  // name, so a real piece has none and its file would always be "piece"). Never a name from the piece's text.
  const pieceTitle = hasText(v.title) ? v.title.trim() : hasText(task?.title) ? task.title.trim() : '';
  const named = { ...v, title: pieceTitle };
  let file = fileFor(named);
  // #882: what the view draws, part by part. The piece's own text is the agent's markdown; an opened file's text is
  // markdown only when its name ends in .md (a .txt, .csv, .json or .log stays plain text).
  const pieceParts = piece === '' ? [] : [{ text: piece, markdown: true }];
  let fileLine = '';
  if (v.file) {
    const got = draft.files?.[i + 1];
    fileLine = fileSaid(v, got, w, ownerName);
    if (got && typeof got === 'object' && typeof got.text === 'string') {
      piece = [piece, got.text].filter((t) => t !== '').join('\n\n');
      if (got.text !== '') pieceParts.push({ text: got.text, markdown: isMarkdownFile(got.name ?? v.file.name, v.file.mediaType) });
      file = fileFor({ ...named, file: { name: got.name ?? v.file.name, text: got.text } });
    } else if (piece === '') {
      file = null; // nothing to save: no "Save" (a file that is not text, or not opened)
    }
  }
  return {
    versionLine: w.versionLine(i + 1, of),
    pieceTitle,
    stepLabel: of > 1 ? w.versionStep(i + 1, of) : null, // the tappable part of the line
    stepSpoken: of > 1 ? w.versionStepSpoken(i + 1, of) : null,
    piece, // text, never HTML
    pieceParts, // [{text, markdown}]: drawn by markdown.mjs (allow-list, text nodes only) or as plain text
    fileLine, // C38: plain grey, in the piece's place
    took: w.tookLine(v.tookSeconds), // '' when the time is not a known number
    webPages,
    saveLabel: w.save,
    saveDone: w.saveDone,
    saveFailed: w.saveFailed,
    saveDialogOpen: w.saveDialogOpen,
    askLabel: draft.asking ? w.passBack : w.askChange,
    asking: draft.asking,
    note: draft.asking ? { label: w.noteSlip, text: draft.note, invalid: draft.shownEmpty } : null,
    file, // null: no "Save"
  };
}
