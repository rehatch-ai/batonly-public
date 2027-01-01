// Draws one card on the table of the six moments (C36, #1437), from moment.mjs: C35's table (the friend's glove at
// the bottom, the other side's at the top, the card between), C34's card on its front, C37's piece on its back, and
// what the moment says: the heading at the top, the line under the card, a slip, and its one way forward.
//
// Plain DOM, text only: every word, the owner's name, the agent's question and every title go in as text, never as
// markup. The one link is the page's own terms path (card-view.mjs).
//
// mountHands(container, {card, task, ownerName, paused, agreed, store, send, newId, ...}) returns
//   {receive(msg), update(task), setPaused(on), setOwnerName(name), moment(), task(), destroy()}
// - `task`: the card's latest task (the stand-in's `task`, C66), or null for a card in the friend's hand.
// - `send(msg)`: to the owner's computer. The page sends `pass_card` (card-model.mjs), `answer`, `ask_change`
//   (piece-model.mjs) and `take_back`; C67 maps them onto the real engine.
// - `receive(msg)`: what the owner's computer sends: `task` (this card's task), `error` (a pass refused), `presence`
//   (the friend paused, the owner's name). C67 feeds it the real engine's answers in these shapes.
// - The friend's file (C38, X12b): a chosen file goes as `seal_file` and comes back as `file_sealed` or `file_refused`,
//   with `file_progress` while it is read; the "×" sends `drop_file`; a piece that is a file is asked for with
//   `open_file` and comes back as `file`. While a pass with a file goes out, `file_progress` drives the upload bar and
//   Cancel sends `cancel_upload`. A pass refused because of its file (a `relay.*` or `file.*` code) says so under
//   "+ Add a file", not on a slip.
// - `agreed`: the date of the terms this browser last agreed to (terms-agree.mjs, readAgreed), `store` where a pass
//   keeps the new one.
// - `tellForgets`: this browser is Safari and was never told that it clears the page after a week (forgets.mjs). The
//   first piece this table shows carries the line, and `onForgetsTold()` is called once, when it is drawn (C39).
//
// The button and the slide are one pass: each builds the message once (card-model.mjs, tryPass), keeps the terms'
// date, and sends. The holder shown is the engine's (`hand`); between a pass and the engine's first answer the card is
// shown on its way to the agent, and the engine's answer puts it where it is. A card is never in two hands.

import { createDrafts, isFileCode, removeFile, tryPass } from '../card/card-model.mjs';
import { FRIEND_FILE_RULES } from '../card/file-rules.mjs';
import { mountCard } from '../card/card-view.mjs';
import { createPieceDrafts, openedFile, pendingFiles } from '../card/piece-model.mjs';
import { mountPiece } from '../card/piece-view.mjs';
import { words as cardWords } from '../card/strings.mjs';
import { mountGlove } from '../glove/glove-view.mjs';
import { wordmark } from '../brand/wordmark.mjs';
import { mountPass } from '../glove/pass-view.mjs';
import { createAnnouncer } from './announce.mjs';
import { COPIED, COPIED_MS, COPY_DETAILS, staysWithYou } from './card-causes.mjs';
import { MOMENT, moment as momentOf } from './moment.mjs';
import { OFF_AFTER_MS } from '../list/settings.mjs';
import { listWords } from '../list/strings.mjs';
import { agoText } from '../list/when.mjs';
import { forgetsLine as forgetsWords, handsWords } from './strings.mjs';
import { TERMS_DATE, recordAgreed, restoreAgreed, termsLineKind } from './terms-agree.mjs';

const SENT = 'sent'; // the page's own state of a task between its pass and the engine's first answer

export function mountHands(container, {
  card,
  task = null,
  ownerName = null,
  paused = false,
  agreed = null,
  store = null,
  send,
  newId,
  drafts = createDrafts(),
  pieceDrafts = createPieceDrafts(),
  onBack,
  onSave,
  tellForgets = false,
  onForgetsTold,
  matchMedia,
  fileRules = FRIEND_FILE_RULES,
  // "Start another card" (Dee, 21 Dec): pressed on a card that has ended; the page opens the empty composer. `canStartAnother()`
  // is false only while a card the friend sees waiting (an in-flight task with a "Your cards" row) is there. `composer`: this table is that empty composer
  // (heading "What can it do for you?" until a card is passed from it).
  onStartAnother,
  canStartAnother = () => true,
  composer = false,
  // The card was ended (done, declined, not finished) before a pass the owner's computer refused while this table was
  // closed (the app, C53): it still is, so "Start another card" stays.
  endedBefore = false,
  // C53 (#1454), the owner's app only: a pass with no answer in this long goes back into the friend's hand with its
  // slip and "Pass it again", which passes the same card (the same ID) again. Off (null) on the page in a browser.
  noAnswerAfterMs = null,
  // C53, the owner's app only: a pass still waiting when this card's table was last closed (`waiting()` of that table),
  // so the card opens again waiting, or with its no-answer slip, and "Pass it again" sends the same ID; or
  // `{refused: code}`, a pass refused while the card was closed, so it opens with the refused slip. Either carries
  // `agreedBefore`, the terms date kept before that pass, which a refusal puts back.
  waiting = null,
  copy = (text) => (globalThis.navigator?.clipboard ? globalThis.navigator.clipboard.writeText(text) : Promise.reject(new Error('no clipboard'))),
  // The clock for the last finished piece's relative time ("2 hours ago"): default Date.now; both the page and the app
  // pass their own (`shell.mjs`, `friendPage.ts`).
  now = Date.now,
} = {}) {
  const doc = container.ownerDocument;
  const el = (tag, cls, text) => {
    const n = doc.createElement(tag);
    if (cls) n.setAttribute('class', cls);
    if (text !== undefined) n.textContent = text;
    return n;
  };
  const button = (cls, text, onClick) => {
    const b = el('button', cls, text);
    b.setAttribute('type', 'button');
    b.addEventListener('click', onClick);
    return b;
  };

  let current = task;
  let name = ownerName;
  let isPaused = paused === true;
  let agreedDate = agreed;
  let m = null;
  let pending = null; // the message of a pass under way (button or slide), built once
  let answerText = '';
  let answerInvalid = false;
  let answerSent = false; // "Pass it back" was pressed: no second answer until the engine answers
  let tookBack = false; // "Take it back" was pressed: no second press until the engine answers
  let unlocked = false; // "Pass it again" found no words to pass (a reload loses them): the card is the friend's to fill
  let agreedBefore = agreed; // the date kept before the pass under way, put back if the owner's computer refuses it
  let forgetsFor = null; // the task whose piece carries the Safari line on this table (C39), kept through a rebuild
  let refusal = null; // the owner's computer refused the last pass: {code}; its slip shows until the next pass
  let slipKey = null;
  let actionsKey = null;
  let ids = 0;
  let drawn = false; // the first draw is read as the page is read, not announced
  let fileAsk = null; // the `seal_file` whose answer the card waits for (C38): {id, name}
  let passFile = null; // the file handle of the pass under way, until the engine answers it
  let upload = null; // X12b: the pass's upload progress {id, phase, loaded, total, cancelling}
  let uploadKey = null; // the upload element's last drawn content
  let noAnswer = null; // a pass that got no answer in time (C53): {msg, sent}, the message and its `sent` task
  let noAnswerTimer = null;
  let passOffTimer = null; // a first pass waiting before answer: no off words until this wait is over
  let passOffSettled = false;
  let endedCard = endedBefore === true; // this card had ended when it was passed again: a refused retry keeps its button
  let startAnotherEl = null; // the "Start another card" button while it is drawn
  let startAnotherSeen = false; // it was brought into view when it came, and has not gone since
  let wayShown = false; // buttons under the slip that are its way forward (not "Start another card", which is not about the slip)
  let slipShown = ''; // the slip's text, and whether its buttons showed, when last brought into view (C53); '' with none
  let sentMsg = null; // the message of the pass in its `sent` moment, kept for `waiting()`

  // The screen, built once; its parts change in place.
  const root = el('section', 'hands');
  const back = button('hands-back', cardWords(name).back, () => onBack?.());
  const heading = el('h2', 'hands-heading');
  heading.tabIndex = -1;
  // "Done in …" of the piece on the back of the card: one grey line under the heading, outside the card (#1791, Dee).
  const took = el('p', 'hands-took');
  took.hidden = true;
  const extra = el('div', 'hands-extra'); // the agent's glove beside the owner's, while the owner holds the card
  const tableEl = el('div', 'hands-table');
  // The card's Pass button, the slide's hint and the terms line, in that order from the top, above the card and
  // outside its face (Dee, 15 Dec): while the line shows, the card starts one line lower (card-view.mjs).
  const passArea = el('div', 'hands-pass');
  // X12b: the upload's progress and Cancel, outside the inert card while the card is on its way.
  const uploadEl = el('div', 'hands-upload');
  uploadEl.hidden = true;
  // The line under the card.
  const line = el('p', 'hands-line');
  const slipEl = el('div', 'hands-slip');
  const actions = el('div', 'hands-actions');
  // A not-done card that has finished versions: under its slip and way forward, the last finished piece as it came
  // back. It comes after the actions row so bringing the slip and its buttons into view never scrolls past them to
  // the bottom of the old piece.
  const lastPieceEl = el('section', 'hands-last-piece');
  lastPieceEl.hidden = true;
  // What a screen reader says when the moment changes: the words on screen, in one polite live region that is always
  // there (C41, announce.mjs).
  const said = createAnnouncer(doc);
  // How THIS press was made (#1791; Dee, 16 Dec; Randy): per activation, not the last event seen. A click's `detail` is
  // 0 for a key, a screen reader's activation or a script, and 1 or more for a finger or a mouse; a slide ends in a
  // pointerup with no click. The table hears it before the button does (capture). It is used by the next draw only.
  // After a pass made with a finger or a mouse, focus goes to the heading, never to "‹ All cards" (a phone's browser
  // may show its ring there); anything else keeps C41's rule: the heading, or "‹ All cards" with its ring.
  let byPointer = false;
  let headingWanted = false; // a pointer pass: the heading takes focus when it shows (Safari focuses no tapped button)
  root.addEventListener('pointerup', () => { byPointer = true; }, true);
  root.addEventListener('click', (e) => { byPointer = (e?.detail ?? 0) > 0; }, true);
  root.addEventListener('keydown', () => { byPointer = false; }, true);
  root.append(back, wordmark(doc), heading, took, extra, passArea, tableEl, uploadEl, line, slipEl, actions, lastPieceEl, said.element);
  container.replaceChildren(root);

  let stage = null;
  let stageOther = null;
  let cardBox = null;
  let cardView = null;
  let pieceView = null;
  let pieceFor = null;
  let lastPieceView = null;
  let lastPieceFor = null;
  let lastPieceTimer = null;
  let extraGlove = null;

  const termsKind = () => termsLineKind(agreedDate);

  // A front taller than its face (several notes): one finger scrolls the card, the slide is off and its hint goes;
  // the Pass button stays. A front that fits keeps both (C41; Dee, 15 Dec). Checked after every draw of the card.
  let fits = true;
  function checkFit() {
    if (!cardBox || !stage || !cardView) return; // not while the card is being mounted
    const sh = cardBox.scrollHeight;
    const ch = cardBox.clientHeight;
    if (ch === 0) return; // the front is not drawn (the piece is read, #1791): measured again when it is
    const next = !(typeof sh === 'number' && typeof ch === 'number' && ch > 0 && sh > ch + 1);
    if (next === fits) return;
    fits = next;
    stage.setSlide(fits);
    cardView.setSlideHint(fits);
  }

  function beforePass() {
    if (pending) return true;
    // "Pass it again" after no answer: the same message, so the same card (its ID) goes again (Petra, 17 Dec).
    if (noAnswer && m?.passAgain) { pending = noAnswer.msg; return true; }
    if (!m || !(m.editable || m.passAgain)) return false; // a card already passed, or not to be passed again yet
    const msg = tryPass(card, cardView.draft, newId());
    if (!msg) {
      // "Pass it again" with no words kept (after a reload): the card opens for the friend to fill and pass.
      if (!m.editable) { unlocked = true; draw(); }
      cardView.redraw(); // the empty gap is said on the gap itself (C34)
      return false;
    }
    pending = msg;
    return true;
  }

  function passed() {
    const msg = pending;
    pending = null;
    if (!msg) return;
    if (byPointer) headingWanted = true; // with a finger or a mouse, whether or not the browser focused the button
    // Sliding counts the same as pressing: either way the friend agreed to the terms shown, and the line goes.
    refusal = null;
    // "Pass it again" after no answer is the same pass: the date before it stays the one a refusal puts back.
    if (!(noAnswer && noAnswer.msg === msg)) agreedBefore = agreedDate;
    agreedDate = TERMS_DATE;
    recordAgreed(store);
    unlocked = false;
    if (m?.startAnother === true) endedCard = true;
    current = { id: msg.id, cardId: card.id, hand: stageOther, state: SENT };
    sentMsg = msg;
    noAnswer = null;
    watchAnswer(msg);
    passFile = typeof msg.file === 'string' ? msg.file : null;
    upload = passFile ? { id: msg.id, phase: 'preparing', loaded: 0, total: 0, cancelling: false } : null;
    // A file still being sealed does not go with this pass: its answer, when it comes, lets the core forget it.
    fileAsk = null;
    draw();
    drawUpload();
    send(msg);
  }

  // A slip says so where the friend looks (C53; Tess, Mac, 17 Dec): it is under the card, below the window's edge in
  // the owner's app (the table is taller than its window). Whenever a slip comes or says something new (a refused pass,
  // no answer, a card opened again with its slip, an answer that brings one), or the buttons under it come or go with
  // it ("Pass it again" after a pause ends), it is brought into view, then those buttons, so the way forward shows too.
  // Last in a draw, after any focus moved; only as far as needed ('nearest'); focus stays where it is.
  function slipInView() {
    const text = slipEl.hidden ? '' : (m?.slip?.text ?? '');
    const shown = text === '' ? '' : JSON.stringify([text, wayShown]);
    const came = shown !== '' && shown !== slipShown;
    slipShown = shown;
    if (came) {
      slipEl.scrollIntoView?.({ block: 'nearest' });
      if (wayShown) actions.scrollIntoView?.({ block: 'nearest' });
    }
    // "Start another card" is the last thing under an ended card, below the window's edge in the owner's app (Tess,
    // clean profile, 1024x768): when it comes it is brought into view, once; not again on each draw, so the friend's own
    // scrolling is left alone. A slip coming with it keeps the slip and its way buttons (the actions row, with this button) in view (above); a slip with no way button does not, so the button is scrolled to.
    const there = startAnotherEl !== null && !actions.hidden;
    if (there && !startAnotherSeen && (!came || !wayShown)) startAnotherEl.scrollIntoView?.({ block: 'nearest' });
    startAnotherSeen = there;
  }

  // C53: with no answer to `msg` in `noAnswerAfterMs`, the card is back in the friend's hand (see `noAnswer`).
  function watchAnswer(msg) {
    clearTimeout(noAnswerTimer);
    noAnswerTimer = null;
    if (!(typeof noAnswerAfterMs === 'number' && noAnswerAfterMs > 0)) return;
    noAnswerTimer = setTimeout(() => {
      noAnswerTimer = null;
      if (current?.state !== SENT || current.id !== msg.id) return;
      noAnswer = { msg, sent: current };
      current = null;
      draw();
    }, noAnswerAfterMs);
  }

  // The engine answered the pass: it went with its file, which the page's core let go, so the card no longer holds it.
  function passWent(t) {
    if (current?.state === SENT && t?.state !== SENT && passFile && cardView?.draft.file?.handle === passFile) {
      removeFile(cardView.draft);
      cardView.redraw();
    }
    if (current?.state === SENT) passFile = null;
    if (current?.state === SENT) { upload = null; uploadKey = null; }
  }

  // The card's own Pass button: the same pass as the slide.
  function pressPass(msg) {
    pending = msg;
    if (!stage.pass()) pending = null;
  }

  function buildTable(other) {
    if (stage && stageOther === other) return;
    stage?.destroy();
    stage = mountPass(tableEl, { ownerName: name, other, beforePass, onPass: passed, matchMedia });
    stageOther = other;
    cardBox = el('div', 'hands-card');
    cardView = null;
    fits = true; // a new stage has its slide on
    stage.faces.front.append(cardBox);
    cardView = mountCard(cardBox, card, {
      drafts,
      ownerName: name,
      newId,
      onPass: pressPass,
      onAddFile: (file) => {
        fileAsk = { id: newId(), name: String(file?.name ?? '') };
        send({ type: 'seal_file', id: fileAsk.id, file });
      },
      fileRules,
      onDropFile: (handle) => send({ type: 'drop_file', file: handle }),
      slideHint: true,
      termsLine: termsKind(),
      passArea,
      onDrawn: () => checkFit(),
    });
    pieceView = null;
    pieceFor = null;
    lastPieceView = null;
    lastPieceFor = null;
    clearLastPieceTimer();
    lastPieceEl.replaceChildren();
    lastPieceEl.removeAttribute('aria-labelledby');
    lastPieceEl.hidden = true;
  }

  function showTook(t) {
    const s = typeof t === 'string' ? t : '';
    if (took.textContent !== s) took.textContent = s;
    took.hidden = s === '';
  }

  function drawPiece() {
    if (!m.piece) {
      if (pieceView) { stage.faces.back.replaceChildren(); pieceView = null; pieceFor = null; }
      showTook('');
      return;
    }
    if (pieceView && pieceFor === current.id) { pieceView.redraw(current); return; }
    // The first piece on this table carries the line; the same piece drawn again (a new name rebuilds the table)
    // keeps it, with the name as it is now.
    const first = tellForgets && forgetsFor === null;
    const forgetsLine = first || (forgetsFor !== null && forgetsFor === current.id) ? forgetsWords(name) : null;
    pieceView = mountPiece(stage.faces.back, current, {
      drafts: pieceDrafts,
      ownerName: name,
      onSave,
      onOpenFile: (n) => send({ type: 'open_file', id: current.id, version: n }),
      forgetsLine,
      onTook: showTook,
      onPassBack: (msg) => send(msg), // "Pass it back" after "Ask for a change": no terms line here
    });
    pieceFor = current.id;
    if (first) {
      forgetsFor = current.id; // a piece of another task on this table does not say it again
      onForgetsTold?.();
    }
  }

  // The last finished piece is for the "Back with you: not done" moment only (never "Still with you", nor a front-side-up
  // in-hand moment), and only when the task has a finished version.
  function lastFinishedTask() {
    return m?.kind === MOMENT.BACK_NOT_DONE && current && Array.isArray(current.versions) && current.versions.length > 0 ? current : null;
  }

  // The version the piece view is showing: the latest, unless the friend stepped back. Its own end time gives the line
  // its row time, not the failed change's time.
  function shownFinishedVersion(t) {
    const versions = Array.isArray(t?.versions) ? t.versions : [];
    if (versions.length === 0) return null;
    const draft = pieceDrafts.get(t);
    const i = draft.shown === null || draft.shown > versions.length - 1 ? versions.length - 1 : draft.shown;
    return versions[i] ?? null;
  }

  function lastPieceLineText(t) {
    const v = shownFinishedVersion(t);
    const at = typeof v?.endedAt === 'string' && v.endedAt.trim() !== '' ? v.endedAt : null;
    const clock = typeof now === 'function' ? now() : now;
    const ago = at ? agoText(at, clock) : null;
    const label = handsWords(name).lastFinishedPiece;
    return ago ? `${label} · ${ago}` : label;
  }

  function updateLastPieceLine() {
    const t = lastFinishedTask();
    if (!t) return;
    const line = lastPieceEl.querySelector('.hands-last-piece-line');
    const text = lastPieceLineText(t);
    if (line && line.textContent !== text) line.textContent = text;
  }

  function clearLastPieceTimer() {
    if (lastPieceTimer === null) return;
    clearTimeout(lastPieceTimer);
    lastPieceTimer = null;
  }

  // The relative time on the last piece ("2 hours ago") is kept current while the card is open.
  function scheduleLastPieceTimer() {
    if (lastPieceTimer !== null) return;
    lastPieceTimer = setTimeout(() => {
      lastPieceTimer = null;
      if (lastPieceEl.hidden || !lastFinishedTask()) return;
      updateLastPieceLine();
      scheduleLastPieceTimer();
    }, 60_000);
    lastPieceTimer?.unref?.();
  }

  function drawLastPiece() {
    const t = lastFinishedTask();
    if (!t) {
      if (lastPieceView) {
        lastPieceEl.replaceChildren();
        lastPieceEl.removeAttribute('aria-labelledby');
        lastPieceView = null;
        lastPieceFor = null;
      }
      lastPieceEl.hidden = true;
      clearLastPieceTimer();
      return;
    }
    const lineText = lastPieceLineText(t);
    lastPieceEl.hidden = false;
    if (lastPieceView && lastPieceFor === t.id) {
      const line = lastPieceEl.querySelector('.hands-last-piece-line');
      if (line && line.textContent !== lineText) line.textContent = lineText;
      lastPieceView.redraw(t);
      scheduleLastPieceTimer();
      return;
    }
    const line = el('h3', 'hands-last-piece-line', lineText);
    line.id = `hands-last-piece-${++ids}`;
    lastPieceEl.setAttribute('aria-labelledby', line.id);
    const body = el('div', 'hands-last-piece-body');
    lastPieceEl.replaceChildren(line, body);
    const first = tellForgets && forgetsFor === null;
    const forgetsLine = first || (forgetsFor !== null && forgetsFor === t.id) ? forgetsWords(name) : null;
    lastPieceView = mountPiece(body, t, {
      drafts: pieceDrafts,
      ownerName: name,
      onSave,
      onOpenFile: (n) => send({ type: 'open_file', id: t.id, version: n }),
      forgetsLine,
      onTook: updateLastPieceLine, // the line carries the shown version's end time, and it is updated on stepping
      onPassBack: (msg) => send(msg),
    });
    lastPieceFor = t.id;
    if (first) {
      forgetsFor = t.id;
      onForgetsTold?.();
    }
    scheduleLastPieceTimer();
  }

  // The slip is drawn again only when what it says changes, so the answer box keeps its words, caret and focus while
  // a presence or a name comes in.
  function drawSlip() {
    const key = JSON.stringify([m.kind, current?.id ?? null, m.slip, m.question, name, answerSent]);
    if (key === slipKey) return;
    slipKey = key;
    const kids = [];
    slipEl.removeAttribute('data-tone');
    if (m.slip && m.slip.text !== '') {
      slipEl.setAttribute('data-tone', m.slip.tone);
      const text = el('p', 'hands-slip-text', m.slip.text);
      text.id = `hands-slip-${++ids}`;
      kids.push(text);
      if (typeof m.slip.details === 'string') {
        // The cause is one nobody has words for: say so, and let the friend copy the code for whoever helps.
        const details = m.slip.details;
        let copiedTimer = null;
        const copyBtn = button('hands-copy-details', COPY_DETAILS, () => {
          Promise.resolve()
            .then(() => copy(details))
            .then(() => {
              // After the press the button itself reads "Copied" for two seconds, then "Copy details" again (Dee, 15 Dec).
              copyBtn.textContent = COPIED;
              if (copiedTimer) clearTimeout(copiedTimer);
              copiedTimer = setTimeout(() => { copyBtn.textContent = COPY_DETAILS; }, COPIED_MS);
            })
            .catch(() => {});
        });
        kids.push(copyBtn);
      }
      if (m.kind === MOMENT.BACK_QUESTION) {
        const q = el('p', 'hands-question', m.question);
        q.id = `hands-question-${ids}`;
        const box = el('textarea', 'hands-answer');
        box.setAttribute('aria-labelledby', `${text.id} ${q.id}`);
        box.value = answerText;
        if (answerInvalid) box.setAttribute('aria-invalid', 'true');
        box.addEventListener('input', () => { answerText = box.value; if (answerText.trim() !== '') box.removeAttribute('aria-invalid'); });
        const pass = button('hands-pass-back', handsWords(name).passBack, () => {
          if (answerSent) return;
          const t = answerText.trim();
          if (t === '') { answerInvalid = true; box.setAttribute('aria-invalid', 'true'); box.focus(); return; }
          answerInvalid = false;
          answerSent = true;
          pass.disabled = true;
          send({ type: 'answer', id: current.id, text: t });
        });
        pass.disabled = answerSent;
        kids.push(q, box, pass);
      }
    }
    const hadFocus = isIn(doc.activeElement, slipEl);
    slipEl.replaceChildren(...kids);
    slipEl.hidden = kids.length === 0;
    if (hadFocus && slipEl.querySelector('.hands-answer')) slipEl.querySelector('.hands-answer').focus();
  }

  function drawActions() {
    const w = handsWords(name);
    const startAnother = m.startAnother === true && typeof onStartAnother === 'function' && canStartAnother() === true;
    const key = JSON.stringify([m.kind, current?.id ?? null, m.takeBack, m.takeBackLabel, m.passAgain, tookBack, name, startAnother]);
    if (key === actionsKey) return;
    actionsKey = key;
    const kids = [];
    if (m.takeBack) {
      const b = button('hands-take-back', m.takeBackLabel, () => {
        if (tookBack) return;
        tookBack = true;
        b.disabled = true;
        send({ type: 'take_back', id: current.id });
      });
      b.disabled = tookBack;
      kids.push(b);
    }
    // beforePass builds the message from the card's words, kept as they were passed
    if (m.passAgain) kids.push(button('hands-pass-again', w.passAgain, () => { stage.pass(); }));
    // A secondary action, below the card's own buttons; the name is never in it.
    wayShown = kids.length > 0;
    startAnotherEl = startAnother ? button('hands-start-another', w.startAnother, () => onStartAnother()) : null;
    if (startAnotherEl) kids.push(startAnotherEl);
    const hadFocus = isIn(doc.activeElement, actions);
    actions.replaceChildren(...kids);
    actions.hidden = kids.length === 0;
    if (hadFocus && wayShown) kids[0].focus(); // never onto "Start another card": focus that lost its button goes to the heading
  }

  // X12b: the upload's progress bar, text and Cancel, shown only while the card is on its way with a file.
  function drawUpload() {
    const show = current?.state === SENT && upload !== null;
    const key = show ? JSON.stringify([upload.id, upload.phase, upload.loaded, upload.total, upload.cancelling]) : '';
    if (key === uploadKey) return;
    uploadKey = key;
    if (!show) {
      uploadEl.replaceChildren();
      uploadEl.hidden = true;
      return;
    }
    const w = cardWords(name);
    const total = Number.isFinite(upload.total) && upload.total > 0 ? upload.total : 0;
    const loaded = Number.isFinite(upload.loaded) && upload.loaded > 0 ? upload.loaded : 0;
    const percent = total > 0 ? Math.max(0, Math.min(100, Math.floor((loaded * 100) / total))) : 0;
    const text = upload.phase === 'uploading' ? w.fileUploading(percent) : w.filePreparing(percent);
    const bar = el('progress', 'hands-upload-bar');
    bar.setAttribute('max', '100');
    bar.setAttribute('value', String(percent));
    bar.setAttribute('aria-label', text);
    const label = el('p', 'hands-upload-text', text);
    const cancel = button('hands-cancel-upload', upload.cancelling ? w.fileCancelling : w.fileCancelUpload, () => {
      if (!upload || upload.cancelling) return;
      const id = upload.id;
      upload = { ...upload, cancelling: true };
      drawUpload();
      send({ type: 'cancel_upload', id });
    });
    cancel.disabled = upload.cancelling;
    uploadEl.replaceChildren(bar, label, cancel);
    uploadEl.hidden = false;
  }

  // A first pass still on its way to the owner's computer is not shown as an off agent: the off words wait the
  // same short time the list waits for an answer (OFF_AFTER_MS) and then show, truthful, if the pass is still waiting.
  function settlePassOff() {
    const waiting = current?.state === 'waiting' && current?.reason === 'owner_off' && current?.passWaiting === true;
    if (!waiting) {
      clearPassOffTimer();
      passOffSettled = false;
      return;
    }
    if (passOffSettled || passOffTimer !== null) return;
    passOffTimer = setTimeout(() => {
      passOffTimer = null;
      if (current?.state === 'waiting' && current?.reason === 'owner_off' && current?.passWaiting === true) {
        passOffSettled = true;
        draw();
      }
    }, OFF_AFTER_MS);
    passOffTimer?.unref?.();
  }

  function clearPassOffTimer() {
    if (passOffTimer === null) return;
    clearTimeout(passOffTimer);
    passOffTimer = null;
  }

  function draw() {
    const focusWasIn = isIn(doc.activeElement, root);
    const wasKey = `${m?.kind}:${current?.id}:${current?.state}`;
    settlePassOff();
    m = momentOf(current, { ownerName: name, paused: isPaused, pieceTitle: card?.pieceTitle ?? null, refused: current ? null : refusal, noAnswer: !current && noAnswer !== null, passSettled: passOffSettled });
    if (current && current.state !== SENT) endedCard = false; // the card has a task again: its state says
    if (!current && refusal && endedCard && !staysWithYou(refusal.code)) m = { ...m, startAnother: true };
    if (unlocked && m.passAgain) m = { ...m, editable: true, passAgain: false };
    // A new moment: the presses of the last one are over.
    if (wasKey !== `${m.kind}:${current?.id}:${current?.state}`) {
      tookBack = false;
      if (m.kind !== MOMENT.BACK_QUESTION) { answerSent = false; answerText = ''; answerInvalid = false; }
    }
    root.dataset.moment = current?.state === SENT ? SENT : m.kind;
    root.dataset.holder = m.holder;
    const headingText = composer && (!current || current.state === 'taken_back') && m.heading === '' && m.slip === null ? listWords(name).question : m.heading;
    if (heading.textContent !== headingText) heading.textContent = headingText;
    heading.hidden = headingText === '';

    buildTable(m.other);
    stage.setHolder(m.holder, m.face);
    stage.setOff(m.off);
    stage.setOwnerName(name);
    // The card's words can be changed and passed only while it is the friend's own card again.
    cardBox.toggleAttribute('inert', !m.editable);
    cardBox.dataset.editable = String(m.editable);
    // The line stands under the card's own Pass button only, while the card can be passed.
    cardView.setTermsLine(m.editable ? termsKind() : null);
    checkFit();
    passArea.hidden = !m.editable;
    drawPiece();
    drawLastPiece();

    if (m.other === 'owner') {
      if (!extraGlove) extraGlove = mountGlove(extra, { side: 'agent', ownerName: name, flip: true, small: true });
      else extraGlove.setOwnerName(name);
    } else if (extraGlove) {
      extraGlove.destroy();
      extraGlove = null;
    }

    if (line.textContent !== m.line) line.textContent = m.line;
    drawSlip();
    drawActions();
    drawUpload();
    // What the friend was on went (the Pass button after a pass, a button of the last moment): focus goes to the
    // moment's heading, or to "‹ All cards" when there is none, never to the page's top.
    let headingRead = false;
    // A finger or a mouse goes to the heading only (none shows yet: it takes focus when it does); anything else keeps
    // C41's rule.
    if (focusWasIn && !isIn(doc.activeElement, root)) {
      const to = heading.hidden ? (byPointer ? null : back) : heading;
      to?.focus();
      headingRead = to === heading;
      if (to !== null) headingWanted = false;
    }
    // A moment that came with no heading, other than the card on its way, ends the ask (Randy).
    if (headingWanted && heading.hidden && current?.state !== SENT) headingWanted = false;
    if (headingWanted && !heading.hidden) {
      headingWanted = false;
      // only if focus is on no control of the table (it went nowhere else in the meantime)
      if (!isIn(doc.activeElement, root)) { heading.focus(); headingRead = true; }
    }
    // After focus has moved: a focus scrolls its element into view, which could push the slip off again (Randy).
    slipInView();
    byPointer = false; // used by this draw only
    said.say(m, { headingRead, first: !drawn });
    drawn = true;
  }

  // A new name: the card's button and the gloves' tags say it, so the table is drawn again (what was typed is kept in
  // the drafts).
  function rename(n) {
    const next = typeof n === 'string' && n.trim() !== '' ? n : null;
    if (next === name) return;
    name = next;
    back.textContent = cardWords(name).back;
    stageOther = null;
  }

  // Inside `within` and shown: an element under a hidden parent cannot keep focus.
  function isIn(node, within) {
    for (let n = node; n; n = n.parentNode ?? null) {
      if (n.hidden) return false;
      if (n === within) return true;
    }
    return false;
  }

  // A pass refused while its card was closed (C53): the card opens with the refused slip, as if it had been open.
  const heldBefore = waiting && typeof waiting === 'object' && 'agreedBefore' in waiting
    ? (typeof waiting.agreedBefore === 'string' ? waiting.agreedBefore : null)
    : undefined;
  if (waiting && typeof waiting === 'object' && 'refused' in waiting && !current) {
    refusal = { code: typeof waiting.refused === 'string' ? waiting.refused : null };
    // The date from before the refused pass (the app put it back in the store when the refusal came).
    if (heldBefore !== undefined) agreedDate = agreedBefore = heldBefore;
  }
  // A pass that was waiting when the card was closed (C53): waiting again, with a fresh wait, or with its slip.
  if (waiting && typeof waiting === 'object' && waiting.msg && typeof waiting.msg.id === 'string' && !current) {
    const sent = { id: waiting.msg.id, cardId: card.id, hand: 'agent', state: SENT };
    // The pass already wrote today's date: a refusal puts back the one from before it, not that.
    if (heldBefore !== undefined) agreedBefore = heldBefore;
    if (waiting.noAnswer === true) {
      noAnswer = { msg: waiting.msg, sent };
    } else {
      current = sent;
      sentMsg = waiting.msg;
      watchAnswer(waiting.msg);
    }
  }

  draw();
  if (composer && !heading.hidden) heading.focus(); // the friend pressed "Start another card": the new screen is read from its heading

  return {
    /** What the owner's computer sends, in the stand-in's shapes (C66). */
    receive(msg) {
      if (!msg || typeof msg !== 'object') return;
      // The late answer of a pass that got none in time (C53): the card goes on as that answer says, and the slip goes.
      if (noAnswer && ((msg.type === 'task' && msg.task?.id === noAnswer.msg.id) || (msg.type === 'error' && msg.replyTo === noAnswer.msg.id))) {
        current = noAnswer.sent;
        noAnswer = null;
      }
      if (msg.type === 'file_progress') {
        // X12b/X12c: the core reading the chosen file, or the sealed file going up for a pass. Progress is clamped
        // to the total, never goes backwards, never returns from uploading to preparing, and is ignored once Cancel
        // was pressed so "Cancelling…" stays on screen until the channel answers.
        if (fileAsk && msg.replyTo === fileAsk.id) {
          cardView?.fileProgress({ name: fileAsk.name, phase: msg.phase, loaded: msg.loaded, total: msg.total });
        } else if (current?.state === SENT && upload && msg.replyTo === upload.id && !upload.cancelling) {
          const phase = msg.phase === 'uploading' ? 'uploading' : 'preparing';
          if (upload.phase === 'uploading' && phase !== 'uploading') return;
          const prevTotal = Number.isFinite(upload.total) && upload.total > 0 ? upload.total : 0;
          const totalRaw = Number(msg.total);
          const total = Number.isFinite(totalRaw) && totalRaw > 0 ? totalRaw : prevTotal;
          const loadedRaw = Number(msg.loaded);
          let loaded = Number.isFinite(loadedRaw) && loadedRaw > 0 ? loadedRaw : 0;
          loaded = total > 0 ? Math.min(total, loaded) : 0;
          if (phase === upload.phase) loaded = Math.max(upload.loaded, loaded);
          if (phase === upload.phase && loaded === upload.loaded && total === upload.total) return;
          upload = { ...upload, phase, loaded, total };
          drawUpload();
        }
        return;
      }
      if (msg.type === 'task' && msg.task && current && msg.task.id === current.id) {
        passWent(msg.task);
        current = msg.task;
        draw();
      } else if (msg.type === 'file_sealed' && !(fileAsk && msg.replyTo === fileAsk.id)) {
        // An answer nobody waits for any more (another file chosen, the card passed meanwhile): let the core forget it.
        if (typeof msg.file === 'string') send({ type: 'drop_file', file: msg.file });
      } else if ((msg.type === 'file_sealed' || msg.type === 'file_refused') && fileAsk && msg.replyTo === fileAsk.id) {
        const name = fileAsk.name;
        fileAsk = null;
        cardView?.fileResult(msg.type === 'file_sealed' ? { handle: msg.file, name } : { code: msg.code });
      } else if (msg.type === 'file' && current && msg.replyTo === current.id) {
        // Kept in the piece's draft even while the back is not drawn, so it shows when it is.
        openedFile(pieceDrafts.get(current), msg.version, msg);
        pieceView?.redraw(current);
        lastPieceView?.redraw(current);
      } else if (msg.type === 'error' && current?.state === SENT && msg.replyTo === current.id && passFile && isFileCode(msg.code)) {
        // The pass did not go because its file did not: the card is the friend's again, the file still on it, and the
        // line under "+ Add a file" says why (Dee, 15 Dec). No card was passed, so the terms line is as before.
        agreedDate = agreedBefore;
        restoreAgreed(store, agreedBefore);
        passFile = null;
        upload = null;
        uploadKey = null;
        refusal = null;
        current = null;
        draw();
        cardView?.fileResult({ notSent: msg.code });
      } else if (msg.type === 'error' && current?.state === SENT && msg.replyTo === current.id) {
        // The pass was refused: the card is still the friend's, and no card was passed, so the terms line is as before.
        agreedDate = agreedBefore;
        restoreAgreed(store, agreedBefore);
        // The card is back in the friend's hand with the cause on the pale red slip, announced once (C41; Dee).
        refusal = { code: typeof msg.code === 'string' ? msg.code : null };
        upload = null;
        uploadKey = null;
        current = null;
        draw();
      } else if (msg.type === 'error' && current && msg.replyTo === current.id) {
        // A file the back asked for and the owner's computer will not give now (a revoked grant): never "Opening…" for ever.
        const pd = pieceDrafts.get(current);
        for (const n of pendingFiles(pd)) openedFile(pd, n, { code: typeof msg.code === 'string' ? msg.code : 'file.failed' });
        pieceView?.redraw(current);
        lastPieceView?.redraw(current);
        // An answer or a take-back the owner's computer refused: the buttons can be pressed again.
        answerSent = false;
        tookBack = false;
        slipKey = null;
        actionsKey = null;
        draw();
      } else if (msg.type === 'presence') {
        if ('paused' in msg) isPaused = msg.paused === true;
        if ('ownerName' in msg) rename(msg.ownerName);
        draw();
      }
    },
    /** The engine's word on this card's task (a reload's `tasks`, or C67's own mapping). */
    update(t) {
      if (t) noAnswer = null; // the card's task as the owner's computer has it now: the table shows that, not the slip
      if (t && current && t.id === current.id) passWent(t);
      if (!(current?.state === SENT && t?.id === current.id)) { upload = null; uploadKey = null; }
      current = t ?? null;
      draw();
    },
    /** Another card ended or went out: the buttons under the card are worked out again ("Start another card"). */
    refresh() { if (m) { drawActions(); slipInView(); } }, // the button that comes with another card's end is brought into view too
    setPaused(on) { isPaused = on === true; draw(); },
    setOwnerName(n) { rename(n); draw(); },
    moment: () => ({ ...m, state: current?.state ?? null }),
    task: () => current,
    /** C53: the pass waiting for its answer, for the next table of this card ({msg, noAnswer, agreedBefore}), or null. */
    waiting() {
      if (noAnswer) return { msg: noAnswer.msg, noAnswer: true, agreedBefore };
      if (current?.state === SENT && sentMsg && sentMsg.id === current.id) return { msg: sentMsg, noAnswer: false, agreedBefore };
      return null;
    },
    destroy() {
      clearTimeout(noAnswerTimer);
      clearPassOffTimer();
      clearLastPieceTimer();
      // X12c: a pass still uploading is cancelled first (the channel stops it, deletes any uploaded blob and keeps
      // no reply for the closed table).
      if (current?.state === SENT && upload) send({ type: 'cancel_upload', id: upload.id });
      // A file chosen and not passed: the core forgets it (the card's draft goes with the table).
      const h = cardView ? removeFile(cardView.draft) : null;
      if (h) send({ type: 'drop_file', file: h });
      upload = null;
      uploadKey = null;
      fileAsk = null;
      stage?.destroy();
      extraGlove?.destroy();
      root.remove();
    },
  };
}
