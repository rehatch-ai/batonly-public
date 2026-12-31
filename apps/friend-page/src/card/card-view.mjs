// Draws one card (C34) into `container`, from card-model.mjs. Plain DOM, no framework, so it drops into
// whatever project C29 sets up. Only a gap carries the class `gap` (purple in card.css); nothing else is purple.
//
// callbacks: {onBack(), onPass(message), onAddFile(file), onDropFile(handle)}   `newId()` makes the task id.
//
// "+ Add a file" (C38, X12b): the button opens the device's file picker. A file over the cap, with an unusable name,
// or (while the core rules are text-only) a photo, PDF or Word file is said at once; any other file goes to
// `onAddFile(file)` (the table seals it on the page's core) and comes back through `fileResult`: on the card, by its
// name alone, with a "×", or the line saying why not under the button. `fileProgress` shows the core preparing it.
// Every name and line goes in as text; nothing of a file is shown, opened or run.
//
// On the table of the six moments (C36, hands-view.mjs) the Pass button has under it the slide's hint and, on a
// friend's first card or after the terms changed, the line "By passing this card you agree to the Terms." (Sam,
// 15 Dec, item 606): `slideHint: true`, `termsLine: 'first' | 'changed' | null`. The line is the button's
// description (aria-describedby), so a screen reader reads it with the button; "Terms" is the page's own terms page in
// a new tab, so the card is not lost. `passArea`: an element outside the card where the button, the hint and the line
// are drawn instead (the table puts them above the card, outside its face, C36).

import {
  GAP_MAX_CHARS, addNote, chooseFile, clearFileProgress, createDrafts, fileKindOf, fileNotSent, refuseFile, removeFile, removeNote, setFileProgress,
  setGap, setNote, setText, toggleGap, tryPass, typeGap, view,
} from './card-model.mjs';
import { FRIEND_FILE_RULES, checkFile } from './file-rules.mjs';
import { SLIDE_HINT, TERMS_LINE } from '../hands/strings.mjs';
import { TERMS_PATH } from '../list/settings.mjs';

let termsLineCount = 0;

export function mountCard(container, card, { drafts = createDrafts(), ownerName = null, newId, onBack, onPass, onAddFile, onDropFile, fileRules = FRIEND_FILE_RULES, slideHint: slideHintAtStart = false, termsLine: termsLineAtStart = null, passArea = null, onDrawn } = {}) {
  let termsLine = termsLineAtStart;
  let slideHint = slideHintAtStart;
  const doc = container.ownerDocument;
  const draft = drafts.get(card);
  let focusKey = null;

  const el = (tag, attrs = {}, ...kids) => {
    const n = doc.createElement(tag);
    for (const [k, v] of Object.entries(attrs)) if (v !== null && v !== undefined && v !== false) n.setAttribute(k, v === true ? '' : String(v));
    for (const k of kids) n.append(k);
    return n;
  };

  function draw() {
    const v = view(card, draft, { ownerName, fileRules });
    const root = el('section', { class: 'card', 'aria-label': v.title });
    const back = el('button', { type: 'button', class: 'back' }, v.backLabel);
    back.addEventListener('click', () => onBack?.());
    root.append(back);

    const front = el('p', { class: 'sentence' });
    for (const p of v.parts) {
      if (p.kind === 'text') {
        front.append(doc.createTextNode(p.text));
        continue;
      }
      const wrap = el('span', { class: 'gap-wrap' });
      const b = el('button', { type: 'button', class: 'gap', 'data-gap': p.gap, 'aria-expanded': String(p.open), 'aria-invalid': p.invalid ? 'true' : null, 'aria-describedby': p.error ? `err-${p.gap}` : null }, p.value || p.hint || '…');
      b.setAttribute('aria-label', p.label);
      b.addEventListener('click', () => { toggleGap(draft, p.gap); focusKey = `gap:${p.gap}`; draw(); });
      wrap.append(b);
      if (p.open && p.free) {
        // The friend's own words for this gap (C67: the real engine's cards have no options). Text only: the value is
        // set as a property, the hint as text the browser shows.
        const input = el('input', { type: 'text', class: 'gap-input', 'data-gap': p.gap, maxlength: GAP_MAX_CHARS, placeholder: p.hint || null });
        input.setAttribute('aria-label', p.hint || p.label);
        input.value = p.value ?? '';
        input.addEventListener('input', () => typeGap(draft, p.gap, input.value)); // no redraw: the caret stays
        // It closes on Enter or Escape, or when its gap is pressed again; never on leaving it, so Tab goes on to the
        // next thing and a press on Pass is not lost to a redraw. Pass reads the words typed so far either way.
        const close = () => { if (draft.openGap === p.gap) { toggleGap(draft, p.gap); focusKey = `gap:${p.gap}`; draw(); } };
        input.addEventListener('keydown', (e) => { if (e.key === 'Enter' || e.key === 'Escape') { e.preventDefault?.(); close(); } });
        wrap.append(input);
        focusKey = focusKey === `gap:${p.gap}` ? `input:${p.gap}` : focusKey;
      } else if (p.open) {
        const list = el('span', { class: 'options', role: 'group' });
        for (const o of p.options) {
          const ob = el('button', { type: 'button', class: 'option', 'data-option': o }, o);
          ob.addEventListener('click', () => { setGap(draft, p.gap, o); focusKey = `gap:${p.gap}`; draw(); });
          list.append(ob);
        }
        wrap.append(list);
      }
      if (p.error) wrap.append(el('span', { class: 'gap-error', id: `err-${p.gap}` }, p.error));
      front.append(wrap);
    }
    if (v.parts.length) root.append(front);

    if (v.box) {
      const box = el('textarea', { class: 'own-words', 'aria-label': v.box.label, placeholder: v.box.label, 'aria-invalid': v.box.invalid ? 'true' : null, 'aria-describedby': v.box.error ? 'err-box' : null });
      box.value = v.box.text;
      box.addEventListener('input', () => {
        setText(draft, box.value); // no redraw: the caret stays
        if (box.value.trim() !== '') { root.querySelector('#err-box')?.remove(); box.removeAttribute('aria-invalid'); box.removeAttribute('aria-describedby'); }
      });
      root.append(box);
      if (v.box.error) root.append(el('span', { class: 'gap-error', id: 'err-box' }, v.box.error));
    }

    v.notes.forEach((n, i) => {
      const slip = el('div', { class: 'note-slip' });
      const ta = el('textarea', { 'aria-label': n.label, placeholder: n.label });
      ta.value = n.text;
      ta.addEventListener('input', () => setNote(draft, i, ta.value));
      const rm = el('button', { type: 'button', class: 'remove-note', 'aria-label': `${n.label}, remove` }, '×');
      rm.addEventListener('click', () => { removeNote(draft, i); draw(); });
      slip.append(ta, rm);
      root.append(slip);
    });

    if (v.notes.length === 0) {
      // One note at a time: while its slip is open, "+ Add a note" is hidden (it stays clear of the glove too).
      const add = el('button', { type: 'button', class: 'add-note' }, v.addNoteLabel);
      add.addEventListener('click', () => { addNote(draft); focusKey = `note:${draft.notes.length - 1}`; draw(); });
      root.append(add);
    }
    if (v.addFile) {
      const a = v.addFile;
      if (a.chosen) {
        // The friend's file on the card: its name alone (cut in the middle when long), and the "×" that takes it off.
        const chip = el('div', { class: 'file-chosen' });
        const nameEl = el('span', { class: 'file-name', title: a.chosen.name });
        nameEl.textContent = a.chosen.shown;
        // A file that did not go stays with the reason, read with its "×" (focus goes there).
        const rm = el('button', { type: 'button', class: 'remove-file', 'aria-label': a.chosen.removeLabel, 'aria-describedby': a.said ? 'file-said' : null }, '×');
        rm.addEventListener('click', () => {
          const h = removeFile(draft);
          if (h) onDropFile?.(h);
          focusKey = 'add-file';
          draw();
        });
        chip.append(nameEl, rm);
        root.append(chip);
      } else {
        // Read with the button: why the last file is not on the card, then what may be added.
        const f = el('button', { type: 'button', class: 'add-file', 'aria-describedby': a.said ? 'file-said file-limits' : 'file-limits' }, a.label);
        const pick = el('input', { type: 'file', class: 'file-pick', hidden: true, tabindex: '-1', 'aria-hidden': 'true' });
        pick.addEventListener('change', () => {
          const file = pick.files?.[0];
          pick.value = '';
          if (!file) return;
          focusKey = 'add-file';
          // Size and name first (core order), then the text-only endings while the supported core rules are text-only.
          const refusal = checkFile(file, fileRules);
          if (refusal) { clearFileProgress(draft); refuseFile(draft, refusal); draw(); return; }
          if (!fileRules.anyType) {
            const kind = fileKindOf(file.name, file.type);
            if (kind) { clearFileProgress(draft); refuseFile(draft, kind); draw(); return; }
          }
          setFileProgress(draft, { name: String(file.name ?? ''), loaded: 0, total: Number(file.size) || 0 });
          draw();
          onAddFile?.(file);
        });
        f.addEventListener('click', () => pick.click());
        root.append(f, pick);
        if (a.limits) root.append(el('p', { class: 'file-limits', id: 'file-limits' }, a.limits));
      }
      if (a.progress) {
        const wrap = el('div', { class: 'file-progress' });
        const bar = el('progress', { class: 'file-progress-bar', max: '100', value: String(a.progress.percent), 'aria-label': a.progress.text });
        wrap.append(bar, el('span', { class: 'file-progress-text' }, a.progress.text));
        root.append(wrap);
      }
      if (a.said) root.append(el('p', { class: 'file-said', id: 'file-said' }, a.said));
    }

    const pass = el('button', { type: 'button', class: 'pass' }, v.passLabel);
    const passFocused = passArea && doc.activeElement && passArea.querySelector?.('.pass') === doc.activeElement;
    pass.addEventListener('click', () => {
      const msg = tryPass(card, draft, newId());
      if (!msg) { focusKey = 'first-empty'; draw(); return; }
      onPass?.(msg);
    });
    const passKids = [pass];
    if (slideHint) passKids.push(el('p', { class: 'slide-hint' }, SLIDE_HINT));
    const words = termsLine ? TERMS_LINE[termsLine] : null;
    if (words) {
      const id = `pass-terms-${++termsLineCount}`;
      const link = el('a', { class: 'terms-line-link', href: TERMS_PATH, target: '_blank', rel: 'noopener noreferrer' }, words[1]);
      passKids.push(el('p', { class: 'terms-line', id }, words[0], link, words[2]));
      pass.setAttribute('aria-describedby', id);
    }
    if (passArea) passArea.replaceChildren(...passKids);
    else root.append(...passKids);

    container.replaceChildren(root);
    if (focusKey === 'first-empty') (root.querySelector('.gap[aria-invalid="true"]') ?? root.querySelector('.own-words[aria-invalid="true"]'))?.focus();
    else if (focusKey?.startsWith('gap:')) root.querySelector(`.gap[data-gap="${focusKey.slice(4)}"]`)?.focus();
    else if (focusKey?.startsWith('input:')) root.querySelector(`.gap-input[data-gap="${focusKey.slice(6)}"]`)?.focus();
    else if (focusKey?.startsWith('note:')) root.querySelectorAll('.note-slip textarea')[Number(focusKey.slice(5))]?.focus();
    else if (focusKey === 'add-file') (root.querySelector('.remove-file') ?? root.querySelector('.add-file'))?.focus();
    else if (passFocused) pass.focus(); // the button outside the card was drawn again under the friend's finger
    focusKey = null;
    onDrawn?.(); // the card's size may have changed (a note added or removed, a gap opened): C41's fit check
  }

  draw();
  return {
    redraw: draw,
    draft,
    // What the page's core said of the chosen file (C38): `{handle, name}` sealed, `{code}` refused, or `{notSent}` the
    // pass did not go because of its file.
    fileResult(r) {
      clearFileProgress(draft);
      if (r?.notSent) fileNotSent(draft, r.notSent);
      else if (typeof r?.handle === 'string') chooseFile(draft, r);
      else refuseFile(draft, typeof r?.code === 'string' ? r.code : 'file.failed');
      focusKey = 'add-file';
      draw();
    },
    // X12b/X12c: the core is reading the chosen file (0 to 100%), before it answers `fileResult`. Progress is
    // clamped to the file size and never goes backwards; a total of zero stays at 0%. No focus is moved.
    fileProgress(p) {
      if (!p) return;
      const name = String(p.name ?? '');
      const prev = draft.fileProgress && draft.fileProgress.name === name ? draft.fileProgress : null;
      const totalRaw = Number(p.total);
      const prevTotal = prev && Number.isFinite(prev.total) && prev.total > 0 ? prev.total : 0;
      const total = Number.isFinite(totalRaw) && totalRaw > 0 ? totalRaw : prevTotal;
      const loadedRaw = Number(p.loaded);
      let loaded = Number.isFinite(loadedRaw) && loadedRaw > 0 ? loadedRaw : 0;
      loaded = total > 0 ? Math.min(total, loaded) : 0;
      if (prev && prev.total === total) loaded = Math.max(prev.loaded, loaded);
      setFileProgress(draft, { name, phase: 'sealing', loaded, total });
      draw();
    },
    // The line under the Pass button changes (a card was passed): only when it changed, so focus and the caret stay.
    setTermsLine(kind) {
      if ((kind ?? null) === termsLine) return;
      termsLine = kind ?? null;
      draw();
    },
    // "or slide the card up" goes while the slide is off (a front taller than its face, C41; Dee, 15 Dec).
    setSlideHint(on) {
      if (!!on === slideHint) return;
      slideHint = !!on;
      draw();
    },
  };
}
