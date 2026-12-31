// A card in the friend's hand (C34): what has been typed, what is shown, and whether it may be passed.
// No page, no network: the view (card-view.mjs) draws what `view()` returns, and `toPassMessage()` is the
// ONE place that knows the field names of what is sent (so C30's protocol core changes this file only).
//
// A card is: {id, title, sentence: [{text} | {gap, options, value}], allowsFile}
// "Something else" is the card with id SOMETHING_ELSE_ID: no sentence, one box for the friend's own words.

import { words } from './strings.mjs';
import { FRIEND_FILE_RULES } from './file-rules.mjs';

export const SOMETHING_ELSE_ID = 'something-else';

// One draft per card, kept while the friend goes "‹ All cards" and back, so nothing typed is lost.
export function createDrafts() {
  const byCard = new Map();
  return {
    get(card) {
      let d = byCard.get(card.id);
      if (!d) {
        d = newDraft(card);
        byCard.set(card.id, d);
      }
      return d;
    },
    // After the card is passed, the next time it is opened it starts from its own words again.
    clear(cardId) {
      byCard.delete(cardId);
    },
  };
}

function newDraft(card) {
  const gaps = {};
  for (const p of card.sentence ?? []) if (p.gap) gaps[p.gap] = p.value ?? '';
  return { cardId: card.id, gaps, notes: [], text: '', shownEmpty: new Set(), shownEmptyBox: false, openGap: null, file: null, fileSaid: null, fileProgress: null };
}

// ---------------------------------------------------------------- the friend's file (C38)
// `draft.file`: the chosen file, checked and sealed by the page's core ({handle, name}); `draft.fileSaid`: why a file
// is not on the card, or did not go (a code below), shown under "+ Add a file" until the friend chooses again.

// With the page's current text-only effective rules (16 KiB, while the relay still caps a page's upload at 16 KiB
// and the connector path is still a text document), the page tells a photo, PDF or Word file by its ending (a photo
// also by its type) before sending it to the core. When the rules later advertise any type, nothing is refused by
// ending or MIME here. `draft.fileProgress` holds preparing progress until the core answers.
const PHOTO = new Set(['jpg', 'jpeg', 'png', 'gif', 'heic', 'heif', 'webp', 'bmp', 'tif', 'tiff', 'avif']);
const WORD = new Set(['doc', 'docx', 'odt', 'rtf', 'pages']);
export function fileKindOf(name, type = '') {
  const s = String(name ?? '');
  const dot = s.lastIndexOf('.');
  const ext = dot >= 0 ? s.slice(dot + 1).toLowerCase() : '';
  if (PHOTO.has(ext) || String(type).toLowerCase().startsWith('image/')) return 'photo';
  if (ext === 'pdf') return 'pdf';
  if (WORD.has(ext)) return 'word';
  return null;
}
export function chooseFile(draft, file) { draft.file = { handle: file.handle, name: String(file.name ?? '') }; draft.fileSaid = null; draft.fileProgress = null; }
export function refuseFile(draft, code) { draft.file = null; draft.fileSaid = code; draft.fileProgress = null; }
export function setFileProgress(draft, progress) { draft.fileProgress = progress; }
export function clearFileProgress(draft) { draft.fileProgress = null; }
// The pass did not go because its file did not: the file stays, unless the page's core no longer holds it.
export function fileNotSent(draft, code) {
  if (code === 'file.unknown' || code === 'file.failed') draft.file = null;
  draft.fileSaid = code;
}
/** The chosen file goes: its handle, for the core to let go, or null. */
export function removeFile(draft) { const h = draft.file?.handle ?? null; draft.file = null; draft.fileSaid = null; draft.fileProgress = null; return h; }

/** The codes a pass with a file is refused with because of its file (owner-channel.mjs): said under the button. */
export const isFileCode = (code) => typeof code === 'string' && (code.startsWith('relay.') || code.startsWith('file.'));

/** The line for a code, in Dee's words; every code the page may meet has one. */
export function fileLine(code, w) {
  switch (code) {
    case 'photo': return w.filePhoto;
    case 'pdf': return w.filePdf;
    case 'word': return w.fileWord;
    case 'file.too_large': return w.fileTooLong;
    case 'file.kind': return w.fileKind;
    case 'file.not_text': return w.fileNotText;
    case 'file.name': return w.fileName;
    case 'file.cancelled': return w.fileCancelled;
    case 'relay.transfer_timeout': return w.fileTimedOut;
    case 'relay.quota_exceeded': return w.fileTooMany;
    case 'relay.not_allowed': return w.fileBrowserOut;
    default: return w.fileNotSent; // the connection, the store, or a file the core let go
  }
}

/** A long name is cut in the middle with "…", so its ending stays (Dee, 15 Dec). */
export const FILE_NAME_SHOWN = 32;
export function shortName(name) {
  const c = [...String(name ?? '')];
  if (c.length <= FILE_NAME_SHOWN) return c.join('');
  const tail = Math.floor((FILE_NAME_SHOWN - 1) / 2);
  return `${c.slice(0, FILE_NAME_SHOWN - 1 - tail).join('')}…${c.slice(c.length - tail).join('')}`;
}

export const isSomethingElse = (card) => card.id === SOMETHING_ELSE_ID;

export function setGap(draft, gap, value) {
  draft.gaps[gap] = value;
  draft.shownEmpty.delete(gap);
  draft.openGap = null;
}
// A gap of the real engine's cards has no options: the friend types the words (card.md, at most `card_gap_chars`).
// Typing keeps the gap open, so the caret stays; it closes on Enter or Escape, or when its gap is pressed again.
export const GAP_MAX_CHARS = 500;
export function typeGap(draft, gap, value) {
  draft.gaps[gap] = String(value);
  if (!isEmpty(value)) draft.shownEmpty.delete(gap);
}
export function toggleGap(draft, gap) {
  draft.openGap = draft.openGap === gap ? null : gap;
}
export function addNote(draft) {
  draft.notes.push('');
  return draft.notes.length - 1;
}
export function setNote(draft, index, text) {
  if (index >= 0 && index < draft.notes.length) draft.notes[index] = text;
}
export function removeNote(draft, index) {
  draft.notes.splice(index, 1);
}
export function setText(draft, text) {
  draft.text = text;
  if (!isEmpty(text)) draft.shownEmptyBox = false;
}

const isEmpty = (v) => typeof v !== 'string' || v.trim() === '';

// The gaps that have no word. A gap left empty is said on the gap itself, before the card can be passed.
export function emptyGaps(card, draft) {
  return (card.sentence ?? []).filter((p) => p.gap && isEmpty(draft.gaps[p.gap])).map((p) => p.gap);
}

// "Something else" with no words of its own cannot be passed either: nothing to say.
export function canPass(card, draft) {
  if (isSomethingElse(card)) return !isEmpty(draft.text);
  return emptyGaps(card, draft).length === 0;
}

// The pass button was pressed. Returns the message to send, or null after marking each empty gap as said.
export function tryPass(card, draft, id) {
  if (!canPass(card, draft)) {
    for (const g of emptyGaps(card, draft)) draft.shownEmpty.add(g);
    if (isSomethingElse(card)) draft.shownEmptyBox = true;
    return null;
  }
  return toPassMessage(card, draft, id);
}

// The only place the page's pass message is built.
export function toPassMessage(card, draft, id) {
  const notes = draft.notes.map((n) => n.trim()).filter((n) => n !== '');
  if (isSomethingElse(card)) return { type: 'pass_card', id, cardId: card.id, notes, text: draft.text.trim() };
  const msg = { type: 'pass_card', id, cardId: card.id, gaps: { ...draft.gaps }, notes };
  if (card.allowsFile === true && draft.file) msg.file = draft.file.handle; // the core's handle (C38)
  return msg;
}

// What to draw. Plain data: the view only turns it into elements.
export function view(card, draft, { ownerName = null, fileRules = FRIEND_FILE_RULES } = {}) {
  const w = words(ownerName, fileRules);
  const parts = isSomethingElse(card)
    ? []
    : (card.sentence ?? []).map((p) =>
        p.gap
          ? {
              kind: 'gap', // the only purple thing on the card
              gap: p.gap,
              value: draft.gaps[p.gap],
              options: p.options ?? [],
              // The real engine's gaps: no options, the friend's own words; the owner's hint shows while it is empty.
              free: !(p.options?.length > 0),
              hint: typeof p.hint === 'string' ? p.hint : '',
              open: draft.openGap === p.gap,
              label: w.gapButton(draft.gaps[p.gap] || ''),
              error: draft.shownEmpty.has(p.gap) && isEmpty(draft.gaps[p.gap]) ? w.emptyGapSaid : null,
              invalid: draft.shownEmpty.has(p.gap) && isEmpty(draft.gaps[p.gap]),
            }
          : { kind: 'text', text: p.text },
      );
  return {
    title: card.title ?? w.somethingElseTitle,
    backLabel: w.back,
    parts,
    box: isSomethingElse(card)
      ? {
          label: w.somethingElseBoxLabel,
          text: draft.text,
          invalid: draft.shownEmptyBox && isEmpty(draft.text),
          error: draft.shownEmptyBox && isEmpty(draft.text) ? w.somethingElseEmptySaid : null,
        }
      : null,
    notes: draft.notes.map((text) => ({ label: w.noteSlip, text })),
    addNoteLabel: w.addNote,
    // "+ Add a file" only on a card whose switch is on (C38). Before a file is chosen, the line says what it may be;
    // a chosen file shows its name; why a file is not on the card, or did not go, shows under the button.
    addFile: card.allowsFile === true && !isSomethingElse(card)
      ? {
          label: w.addFile,
          limits: draft.file ? null : w.fileLimits,
          chosen: draft.file ? { name: draft.file.name, shown: shortName(draft.file.name), removeLabel: w.fileRemove(draft.file.name) } : null,
          progress: !draft.file && draft.fileProgress
            ? (() => {
                const p = draft.fileProgress;
                const total = Number.isFinite(p.total) && p.total > 0 ? p.total : 0;
                const loaded = Number.isFinite(p.loaded) && p.loaded > 0 ? p.loaded : 0;
                const percent = total > 0 ? Math.max(0, Math.min(100, Math.floor((loaded * 100) / total))) : 0;
                return { percent, text: w.filePreparing(percent) };
              })()
            : null,
          said: draft.fileSaid ? fileLine(draft.fileSaid, w) : null,
        }
      : null,
    passLabel: w.pass,
  };
}
