// Draws the back of one card (C37) into `container`, from piece-model.mjs. Plain DOM, no framework, like
// card-view.mjs. The piece is UNTRUSTED TEXT from the agent: it is only ever put on the page as text nodes, never as
// HTML. Its markdown (#882) is drawn by markdown.mjs: allow-listed elements and text nodes only, links to https only.
// Order on the back: the one small version line, the piece (largest), the lines under it, then the buttons.
//
// callbacks: {onPassBack(message), onSave(file), onOpenFile(n)}; without onSave, "Save" makes a file on this device.
// A piece that is a file (C38): the view asks `onOpenFile(n)` once for the version on the screen, and the answer comes
// back through `fileOpened(n, result)`; its text shows as the piece, or a line in its place (text only, plain grey).
// `onTook(line)`: when given, "Done in …" is not drawn on the card but handed to the caller on every draw (the table
// shows it under its heading, outside the card; #1791).
// `forgetsLine`: a line under the buttons, no button with it (C39: on Safari, once, hands/forgets.mjs), or null.

import {
  FILE_OPENING_MS, cancelChange, createPieceDrafts, fileToOpen, openedFile, openingFile, pieceView, setChangeNote, slowFile, startChange,
  stepVersion, tryPassBack,
} from './piece-model.mjs';
import { cleanForDisplay, parseMarkdown, renderMarkdown } from './markdown.mjs';

// "Save": a plain text file on the friend's device, made here in the browser. Nothing is sent anywhere.
export function saveToDevice(doc, file) {
  const win = doc.defaultView;
  const url = win.URL.createObjectURL(new win.Blob([file.text], { type: file.type }));
  const a = doc.createElement('a');
  a.setAttribute('href', url);
  a.setAttribute('download', file.name);
  a.hidden = true;
  doc.body.append(a);
  a.click();
  a.remove();
  win.setTimeout(() => win.URL.revokeObjectURL(url), 1000);
}

export function mountPiece(container, task, { drafts = createPieceDrafts(), ownerName = null, onPassBack, onSave, onOpenFile, forgetsLine = null, onTook = null } = {}) {
  const doc = container.ownerDocument;
  const draft = drafts.get(task);
  let focusKey = null;

  // The parse of each text shown, kept so stepping between versions does not parse again (a few at most).
  const parses = new Map();
  const parsed = (t) => {
    let tree = parses.get(t);
    if (!tree) {
      tree = parseMarkdown(t);
      if (parses.size >= 8) parses.delete(parses.keys().next().value);
      parses.set(t, tree);
    }
    return tree;
  };
  const el = (tag, attrs = {}, ...kids) => {
    const n = doc.createElement(tag);
    for (const [k, v] of Object.entries(attrs)) if (v !== null && v !== undefined && v !== false) n.setAttribute(k, v === true ? '' : String(v));
    for (const k of kids) n.append(k);
    return n;
  };
  const text = (tag, cls, s) => { const n = el(tag, { class: cls }); n.textContent = s; return n; };

  let shownTask = task;
  let drawnRoot = null;
  function draw(currentTask = task) {
    shownTask = currentTask;
    const n = onOpenFile ? fileToOpen(currentTask, draft) : null;
    if (n !== null) {
      openingFile(draft, n);
      (doc.defaultView ?? globalThis).setTimeout(() => {
        if (draft.files[n] !== 'opening') return;
        slowFile(draft, n);
        if (drawnRoot?.parentNode === container) draw(shownTask); // not into a view the table replaced
      }, FILE_OPENING_MS);
      onOpenFile(n);
    }
    const v = pieceView(currentTask, draft, { ownerName });
    if (!v) { container.replaceChildren(); return; }
    const root = el('section', { class: 'back-of-card' });

    // 1. The one small line above the piece. With more than one version its first part is a button that shows the version before it.
    const line = el('p', { class: 'version-line' });
    if (v.stepLabel) {
      const step = el('button', { type: 'button', class: 'version-step', 'aria-label': v.stepSpoken });
      step.textContent = v.stepLabel;
      step.addEventListener('click', () => { stepVersion(currentTask, draft); focusKey = 'step'; draw(currentTask); });
      line.append(step, doc.createTextNode(v.versionLine.slice(v.stepLabel.length)));
    } else {
      line.textContent = v.versionLine;
    }
    root.append(line);
    if (v.pieceTitle) root.append(text('h3', 'piece-title', v.pieceTitle));

    // 2. The piece: first and largest. All of it, wrapped; no height limit, nothing cut off.
    // #882: each part is the agent's markdown (allow-listed elements and text nodes only) or plain text.
    const piece = el('div', { class: 'piece' });
    for (const part of v.pieceParts) {
      if (part.markdown) {
        const md = el('div', { class: 'piece-md' });
        renderMarkdown(md, parsed(part.text));
        piece.append(md);
      } else {
        piece.append(text('div', 'piece-plain', cleanForDisplay(part.text))); // control and direction marks out, as in markdown
      }
    }
    root.append(piece);
    if (v.fileLine) root.append(text('p', 'file-line', v.fileLine));

    // 3. Under the piece only what the design draws.
    // "Done in …": under the piece, or (onTook, the table of hands: #1791, Dee) handed out to stand under the heading,
    // outside the card; '' when the time is not known.
    if (onTook) onTook(v.took);
    else if (v.took) root.append(text('p', 'under-piece took', v.took));
    if (v.webPages) root.append(text('p', 'under-piece web-pages', v.webPages));

    // 4. "Save" and "Ask for a change" sit under the piece, never above it.
    const buttons = el('div', { class: 'back-buttons' });
    let saveNote = null;
    if (v.file) {
      const save = el('button', { type: 'button', class: 'save' });
      save.textContent = v.saveLabel;
      const say = (cls, text) => {
        if (saveNote) saveNote.remove();
        saveNote = el('p', { class: cls, role: 'status' }, text);
        root.append(saveNote);
      };
      save.addEventListener('click', () => {
        if (saveNote) { saveNote.remove(); saveNote = null; }
        if (!onSave) { saveToDevice(doc, v.file); say('save-done', v.saveDone); return; }
        const failed = (e) => say('save-failed', e?.code === 'dialog_open' ? v.saveDialogOpen : v.saveFailed);
        try {
          const done = onSave(v.file);
          if (done && typeof done.then === 'function') done.then((ok) => { if (ok !== false) say('save-done', v.saveDone); }, failed);
          else say('save-done', v.saveDone);
        } catch (e) {
          failed(e);
        }
      });
      buttons.append(save);
    }

    if (v.note) {
      const slip = el('div', { class: 'note-slip' });
      const ta = el('textarea', { 'aria-label': v.note.label, placeholder: v.note.label, 'aria-invalid': v.note.invalid ? 'true' : null });
      ta.value = v.note.text;
      ta.addEventListener('input', () => setChangeNote(draft, ta.value)); // no redraw: the caret stays
      const rm = el('button', { type: 'button', class: 'remove-note', 'aria-label': `${v.note.label}, remove` });
      rm.textContent = '×';
      rm.addEventListener('click', () => { cancelChange(draft); focusKey = 'ask'; draw(currentTask); });
      slip.append(ta, rm);
      root.append(slip);
    }

    const ask = el('button', { type: 'button', class: 'ask-change' });
    ask.textContent = v.askLabel;
    ask.addEventListener('click', () => {
      if (!draft.asking) { startChange(draft); focusKey = 'note'; draw(currentTask); return; }
      const msg = tryPassBack(currentTask, draft);
      if (!msg) { focusKey = 'note'; draw(currentTask); return; }
      onPassBack?.(msg);
    });
    buttons.append(ask);
    root.append(buttons);
    // 5. Under the buttons, on Safari after the first piece, once: how to keep it (C39).
    if (typeof forgetsLine === 'string' && forgetsLine !== '') root.append(text('p', 'under-piece forgets-line', forgetsLine));

    container.replaceChildren(root);
    drawnRoot = root;
    if (focusKey === 'note') root.querySelector('.note-slip textarea')?.focus();
    else if (focusKey === 'step') root.querySelector('.version-step')?.focus();
    else if (focusKey === 'ask') root.querySelector('.ask-change')?.focus();
    focusKey = null;
  }

  draw();
  return {
    redraw: draw,
    draft,
    /** What the page's channel gave for Version `n`'s file (owner-channel.mjs `file`). */
    fileOpened(n, r) {
      openedFile(draft, n, r);
      draw(shownTask);
    },
  };
}
