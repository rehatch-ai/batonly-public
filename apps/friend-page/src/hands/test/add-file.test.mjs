// "+ Add a file" (C38, #1439) on the table: the line before choosing, Dee's refusals under the button, the chosen file
// on the card with its "×", a pass whose file did not go, and a piece that is a file opened, shown and saved. The
// page's channel is played by the test (`seal_file`, `drop_file`, `open_file` out; `file_sealed`, `file_refused`,
// `file` in), as owner-channel.mjs answers them.
import test from 'node:test';
import assert from 'node:assert/strict';
import { createFakeDocument } from './fake-dom.mjs';
import { mountHands } from '../hands-view.mjs';
import { FILE_NAME_SHOWN, chooseFile, createDrafts, fileLine, shortName, toPassMessage, view } from '../../card/card-model.mjs';
import { FRIEND_FILE_RULES, FUTURE_FILE_RULES_FIXTURE, fileRulesFromCore, makeFileRules } from '../../card/file-rules.mjs';
import { createPieceDrafts, fileToOpen, openedFile, pieceView } from '../../card/piece-model.mjs';
import { words } from '../../card/strings.mjs';

const CARD = { id: 'summarise', title: 'Summarise', pieceTitle: 'Your summary', allowsFile: true, sentence: [{ text: 'Summarise ' }, { gap: 'what', options: ['this'], value: 'this' }] };

function setup({ card = CARD, task = null, ownerName = 'Sam', fileRules = FRIEND_FILE_RULES } = {}) {
  const { doc, win, container } = createFakeDocument();
  const sent = [];
  let n = 0;
  const h = mountHands(container, { card, task, ownerName, store: null, send: (m) => sent.push(m), newId: () => `t${++n}`, matchMedia: () => ({ matches: true }), fileRules });
  const q = (sel) => container.querySelector(sel);
  const choose = (file) => {
    const pick = q('.file-pick');
    pick.files = [file];
    pick.fire('change');
  };
  return { doc, win, container, h, sent, q, choose };
}

// ---------------------------------------------------------------- Dee's words (15 Dec)

test('the words are Dee\'s, quoted exactly, with and without the owner\'s first name', () => {
  const w = words('Sam');
  const y = words(null);
  assert.equal(w.addFile, '+ Add a file');
  assert.equal(w.fileLimits, 'A text document, up to about 5 pages.');
  assert.equal(w.fileTooLong, "This file is too long. Sam's agent takes a text document of up to about 5 pages. Choose a shorter one.");
  assert.equal(y.fileTooLong, "This file is too long. Your friend's agent takes a text document of up to about 5 pages. Choose a shorter one.");
  // Future rules advertised by a later core change the limits wording; the default stays the supported 16 KiB text line.
  const future = words('Sam', FUTURE_FILE_RULES_FIXTURE);
  assert.equal(future.fileLimits, 'Any file up to 8 MB.');
  assert.equal(future.fileTooLong, "This file is too large. Sam's agent takes any file up to 8 MB. Choose a smaller one.");
  assert.equal(w.filePreparing(42), 'Preparing… 42%');
  assert.equal(w.fileUploading(7), 'Uploading… 7%');
  assert.equal(w.fileCancelUpload, 'Cancel');
  assert.equal(w.fileCancelling, 'Cancelling…');
  assert.equal(w.fileCancelled, 'Upload cancelled. Pass the card again.');
  assert.equal(w.fileTimedOut, "Your file took too long to send. Check your internet connection, then pass the card again.");
  assert.equal(w.filePhoto, "Sam's agent can't read photos yet. Choose a text file.");
  assert.equal(y.filePhoto, "Your friend's agent can't read photos yet. Choose a text file.");
  assert.equal(w.filePdf, "Sam's agent can't read PDFs yet. Copy the text into your note instead.");
  assert.equal(w.fileWord, "Sam's agent can't read Word documents yet. Copy the text into your note instead.");
  assert.equal(w.fileKind, "Sam's agent can read only plain text files for now. Choose a text file.");
  assert.equal(w.fileNotText, "This file can't be read as plain text. Choose another one.");
  assert.equal(w.fileName, "This file's name can't be used. Rename it, then choose it again.");
  assert.equal(w.fileNotSent, "Your file couldn't be sent. Check your internet connection, then pass the card again.");
  assert.equal(w.fileTooMany, "You've sent many files lately, so this one can't go yet. Pass the card without it, or try again in a few days.");
  assert.equal(w.fileBrowserOut, "Sam's agent can't take cards from this browser any more. Ask Sam for a new link.");
  assert.equal(y.fileBrowserOut, "Your friend's agent can't take cards from this browser any more. Ask your friend for a new link.");
  assert.equal(w.fileRemove('notes.md'), 'notes.md, remove');
});

test('every code the channel can give has Dee\'s line; a code nobody named says the file could not be sent', () => {
  const w = words('Sam');
  const want = {
    photo: w.filePhoto, pdf: w.filePdf, word: w.fileWord, 'file.too_large': w.fileTooLong, 'file.kind': w.fileKind,
    'file.not_text': w.fileNotText, 'file.name': w.fileName, 'file.cancelled': w.fileCancelled, 'relay.quota_exceeded': w.fileTooMany,
    'relay.not_allowed': w.fileBrowserOut, 'relay.transfer': w.fileNotSent, 'relay.transfer_timeout': w.fileTimedOut,
    'relay.rate_limited': w.fileNotSent, 'relay.bad_url': w.fileNotSent,
    'file.unknown': w.fileNotSent,
  };
  for (const [code, line] of Object.entries(want)) assert.equal(fileLine(code, w), line, code);
});

test('while the core rules are text-only, photos, PDFs and Word files are refused before sending', () => {
  const want = {
    'beach.jpg': "Sam's agent can't read photos yet. Choose a text file.",
    'scan': "Sam's agent can't read photos yet. Choose a text file.",
    'report.PDF': "Sam's agent can't read PDFs yet. Copy the text into your note instead.",
    'letter.docx': "Sam's agent can't read Word documents yet. Copy the text into your note instead.",
  };
  for (const [name, line] of Object.entries(want)) {
    const s = setup();
    const file = { name, type: name === 'scan' ? 'image/png' : '', size: 12 };
    s.choose(file);
    assert.deepEqual(s.sent, [], name);
    assert.equal(s.q('.file-said').textContent, line, name);
    assert.equal(s.q('.file-pick').getAttribute('accept'), null, 'the picker itself places no type restriction');
  }
  // Once the loaded core advertises any type, the same files go to the core (the picker/UI gated by the rules).
  for (const [name, type] of [
    ['IMG_0012.JPG', 'image/jpeg'], ['scan', 'image/png'], ['report.PDF', 'application/pdf'], ['letter.docx', ''],
    ['run.exe', 'application/x-msdownload'], ['page.html', 'text/html'], ['archive.zip', 'application/zip'], ['README', ''],
  ]) {
    const s = setup({ fileRules: FUTURE_FILE_RULES_FIXTURE });
    const file = { name, type, size: 12 };
    s.choose(file);
    assert.deepEqual(s.sent.at(-1), { type: 'seal_file', id: 't1', file }, name);
    assert.equal(s.q('.file-said'), null, name);
    assert.equal(s.q('.file-limits').textContent, 'Any file up to 8 MB.');
  }
});

test('a long name is cut in the middle with "…", so its ending stays', () => {
  assert.equal(shortName('notes.md'), 'notes.md');
  const long = `${'a'.repeat(40)}-final.md`;
  const s = shortName(long);
  assert.equal([...s].length, FILE_NAME_SHOWN);
  assert.ok(s.includes('…') && s.endsWith('-final.md') && s.startsWith('aaaa'), s);
});

test('the pass carries the chosen file\'s handle, only on a card whose switch is on', () => {
  const d = createDrafts().get(CARD);
  chooseFile(d, { handle: 'h1', name: 'notes.md' });
  assert.equal(toPassMessage(CARD, d, 'p1').file, 'h1');
  assert.equal(toPassMessage({ ...CARD, allowsFile: false }, d, 'p1').file, undefined);
  const v = view(CARD, d, { ownerName: 'Sam' }).addFile;
  assert.deepEqual(v, { label: '+ Add a file', limits: null, chosen: { name: 'notes.md', shown: 'notes.md', removeLabel: 'notes.md, remove' }, progress: null, said: null });
});

// ---------------------------------------------------------------- on the table

test('before choosing: the button and the line that says what may be added, read with the button', () => {
  const s = setup();
  const b = s.q('.add-file');
  assert.equal(b.textContent, '+ Add a file');
  assert.equal(s.q('.file-limits').textContent, 'A text document, up to about 5 pages.');
  assert.equal(b.getAttribute('aria-describedby'), s.q('.file-limits').id);
  assert.equal(s.q('.file-pick').getAttribute('type'), 'file');
  assert.equal(s.q('.file-pick').hidden, true);
});

test('an oversize file is refused before it is read or sent, with its honest supported line under the button', () => {
  const s = setup();
  let read = false;
  const big = { name: 'big.txt', type: 'text/plain', size: FRIEND_FILE_RULES.maxBytes + 1, arrayBuffer() { read = true; return new ArrayBuffer(0); } };
  s.choose(big);
  assert.equal(read, false, 'nothing of an oversize file is read');
  assert.deepEqual(s.sent, []);
  assert.equal(s.q('.file-chosen'), null, 'not put on the card');
  assert.equal(s.q('.file-said').textContent, "This file is too long. Sam's agent takes a text document of up to about 5 pages. Choose a shorter one.");
  assert.equal(s.q('.add-file').getAttribute('aria-describedby'), `${s.q('.file-said').id} ${s.q('.file-limits').id}`);
  assert.equal(s.q('.file-progress'), null);
  // The cap is pluggable: injected future rules accept at the cap and refuse one byte over with their own wording.
  const { container } = createFakeDocument();
  const sent = [];
  let n = 0;
  const rules = makeFileRules({ maxBytes: 100, anyType: true });
  const h = mountHands(container, { card: CARD, ownerName: 'Sam', store: null, send: (m) => sent.push(m), newId: () => `x${++n}`, matchMedia: () => ({ matches: true }), fileRules: rules });
  const pick = () => container.querySelector('.file-pick');
  pick().files = [{ name: 'at.bin', type: '', size: 100 }];
  pick().fire('change');
  assert.equal(sent.at(-1).type, 'seal_file');
  h.receive({ type: 'file_refused', replyTo: 'x1', code: 'file.too_large' });
  pick().files = [{ name: 'over.bin', type: '', size: 101 }];
  pick().fire('change');
  assert.equal(container.querySelector('.file-said').textContent, "This file is too large. Sam's agent takes any file up to 100 bytes. Choose a smaller one.");
});

test('any other file is sealed by the page\'s core; refused, its line shows; sealed, its name shows on the card with "×"', () => {
  const s = setup();
  const big = { name: 'notes.txt', type: 'text/plain' };
  s.choose(big);
  assert.deepEqual(s.sent.at(-1), { type: 'seal_file', id: 't1', file: big });
  s.h.receive({ type: 'file_refused', replyTo: 't1', code: 'file.too_large' });
  assert.equal(s.q('.file-said').textContent, "This file is too long. Sam's agent takes a text document of up to about 5 pages. Choose a shorter one.");
  // An answer for another request changes nothing.
  s.h.receive({ type: 'file_sealed', replyTo: 'other', file: 'hX' });
  assert.equal(s.q('.file-chosen'), null);
  const evil = '<img src=x onerror=alert(1)>.md';
  s.choose({ name: evil, type: 'text/markdown' });
  s.h.receive({ type: 'file_sealed', replyTo: 't2', file: 'h2' });
  const chip = s.q('.file-chosen');
  assert.ok(chip);
  assert.equal(s.q('.file-name').textContent, evil, 'the name as text');
  assert.ok(s.q('.file-name').kids.every((k) => k.isText));
  assert.equal(s.q('.file-said'), null);
  assert.equal(s.q('.file-limits'), null);
  assert.equal(s.q('.add-file'), null, 'one file a card');
  const rm = s.q('.remove-file');
  assert.equal(rm.getAttribute('aria-label'), `${evil}, remove`);
  rm.click();
  assert.deepEqual(s.sent.at(-1), { type: 'drop_file', file: 'h2' });
  assert.equal(s.q('.file-chosen'), null);
  assert.ok(s.q('.add-file'));
});

test('a pass with a file goes with its handle; refused because of its file, the card comes back with the file and the line', () => {
  const s = setup();
  s.choose({ name: 'notes.md', type: 'text/markdown' });
  s.h.receive({ type: 'file_sealed', replyTo: 't1', file: 'h1' });
  s.q('.pass').click();
  const pass = s.sent.at(-1);
  assert.equal(pass.type, 'pass_card');
  assert.equal(pass.file, 'h1');
  s.h.receive({ type: 'error', replyTo: pass.id, code: 'relay.transfer' });
  assert.equal(s.q('.file-said').textContent, "Your file couldn't be sent. Check your internet connection, then pass the card again.");
  assert.equal(s.q('.file-name').textContent, 'notes.md', 'the file stays on the card');
  assert.equal(s.q('.hands-slip-text'), null, 'no slip: the line is under the button');
  assert.equal(s.h.task(), null, 'the card is the friend\'s again');
  // Too many files lately: Dee's line; the file stays with its "×".
  s.q('.pass').click();
  s.h.receive({ type: 'error', replyTo: s.sent.at(-1).id, code: 'relay.quota_exceeded' });
  assert.equal(s.q('.file-said').textContent, "You've sent many files lately, so this one can't go yet. Pass the card without it, or try again in a few days.");
  assert.ok(s.q('.remove-file'));
  // It went: the card no longer holds the file (the page's core let it go with the pass).
  s.q('.pass').click();
  const id = s.sent.at(-1).id;
  s.h.receive({ type: 'task', task: { id, cardId: CARD.id, hand: 'agent', state: 'working', versions: [] } });
  assert.equal(s.h.task().id, id);
});

// ---------------------------------------------------------------- a piece that is a file

const fileTask = (file, text = '') => ({ id: 'p1', cardId: CARD.id, hand: 'friend', state: 'done', reason: null, cause: null, question: null, versions: [{ n: 1, title: 'Your summary', text, tookSeconds: 60, file }] });

test('the model: which version to open, and each line in the piece\'s place', () => {
  const t = fileTask({ name: 'summary.md', mediaType: 'text/markdown', refused: null });
  const d = createPieceDrafts().get(t);
  assert.equal(fileToOpen(t, d), 1);
  d.files[1] = 'opening';
  assert.equal(fileToOpen(t, d), null, 'asked once');
  assert.equal(pieceView(t, d, { ownerName: 'Sam' }).fileLine, '', 'nothing under a second');
  assert.equal(pieceView(t, d, { ownerName: 'Sam' }).file, null, 'no Save before it opens');
  d.files[1] = 'slow';
  assert.equal(pieceView(t, d, { ownerName: 'Sam' }).fileLine, 'Opening…');
  const line = (code, name = 'Sam') => { openedFile(d, 1, { code }); return pieceView(t, d, { ownerName: name }).fileLine; };
  assert.equal(line('relay.not_found'), 'This file is no longer here. Ask Sam to send it another way.');
  assert.equal(line('relay.not_found', null), 'This file is no longer here. Ask your friend to send it another way.');
  for (const c of ['file.decrypt', 'file.integrity', 'file.malformed']) assert.equal(line(c), "This file didn't arrive whole. Ask Sam to send it another way.", c);
  for (const c of ['relay.transfer', 'file.unknown', 'relay.stopped']) assert.equal(line(c), "This file can't be opened here. Ask Sam to send it another way.", c);
  assert.equal(line('relay.transfer_timeout'), 'This file took too long to open. Ask Sam to send it another way.');
  const nullName = createPieceDrafts().get(t);
  openedFile(nullName, 1, { code: 'relay.transfer_timeout' });
  assert.equal(pieceView(t, nullName, { ownerName: null }).fileLine, 'This file took too long to open. Ask your friend to send it another way.');
  openedFile(d, 1, { name: 'chart.png', mediaType: 'image/png', text: null });
  const notText = pieceView(t, d, { ownerName: 'Sam' });
  assert.equal(notText.fileLine, "chart.png can't be shown on this page. Ask Sam to send it another way.");
  assert.equal(notText.file, null, 'no Save for a file that is not text');
  openedFile(d, 1, { name: null, text: null });
  assert.equal(pieceView(t, d, { ownerName: 'Sam' }).fileLine, "summary.md can't be shown on this page. Ask Sam to send it another way.");
  const nameless = fileTask({ name: null, mediaType: null, refused: null });
  const d2 = createPieceDrafts().get(nameless);
  openedFile(d2, 1, { name: null, text: null });
  assert.equal(pieceView(nameless, d2, { ownerName: 'Sam' }).fileLine, "This file can't be shown on this page. Ask Sam to send it another way.");
  // Refused by the core: C68's line over 8 MiB, else damaged; never asked for.
  const big = fileTask({ name: 'big.txt', mediaType: 'text/plain', refused: 'file.too_large' });
  assert.equal(fileToOpen(big, createPieceDrafts().get(big)), null);
  assert.equal(pieceView(big, createPieceDrafts().get(big), { ownerName: 'Sam' }).fileLine, 'big.txt is too big to open on this page. Ask Sam to send it another way.');
});

test('on the table: the file is asked for once, "Opening…" only after a second, then its text as the piece and Save saves it', () => {
  const saved = [];
  const { win, container } = createFakeDocument();
  const sent = [];
  const h = mountHands(container, {
    card: CARD, task: fileTask({ name: 'summary.md', mediaType: 'text/markdown', refused: null }), ownerName: 'Sam', store: null,
    send: (m) => sent.push(m), newId: () => 'x', onSave: (f) => saved.push(f), matchMedia: () => ({ matches: true }),
  });
  const q = (sel) => container.querySelector(sel);
  assert.deepEqual(sent.filter((m) => m.type === 'open_file'), [{ type: 'open_file', id: 'p1', version: 1 }]);
  assert.equal(q('.file-line'), null);
  assert.equal(q('.save'), null);
  // A second passes (the fake page's timers run by hand).
  for (const f of win.timers.splice(0)) f();
  assert.equal(q('.file-line')?.textContent, 'Opening…');
  const evil = '# Summary\n<script>alert(1)</script>';
  h.receive({ type: 'file', replyTo: 'p1', version: 1, name: 'summary.md', mediaType: 'text/markdown', text: evil });
  // #882: a .md file is drawn as markdown; its HTML stays text, and no element is made from it.
  assert.equal(q('.piece h1').textContent, 'Summary');
  assert.equal(q('.piece p').textContent, '<script>alert(1)</script>');
  assert.deepEqual(q('.piece').all().filter((k) => !k.isText).map((k) => k.tag), ['div', 'h1', 'p']);
  assert.equal(q('.file-line'), null);
  q('.save').click();
  assert.deepEqual(saved, [{ name: 'summary.md', type: 'text/plain;charset=utf-8', text: evil }]);
  assert.equal(sent.filter((m) => m.type === 'open_file').length, 1, 'asked once');
});

test('on the table: a file that is not text shows its line and no Save', () => {
  const { container } = createFakeDocument();
  const h = mountHands(container, {
    card: CARD, task: fileTask({ name: 'chart.png', mediaType: 'image/png', refused: null }), ownerName: 'Sam', store: null,
    send: () => {}, newId: () => 'x', matchMedia: () => ({ matches: true }),
  });
  h.receive({ type: 'file', replyTo: 'p1', version: 1, name: 'chart.png', mediaType: 'image/png', text: null });
  assert.equal(container.querySelector('.file-line').textContent, "chart.png can't be shown on this page. Ask Sam to send it another way.");
  assert.equal(container.querySelector('.save'), null);
  assert.ok(container.querySelector('.ask-change'));
});

// ---------------------------------------------------------------- the self-review's edges

test('a sealed file nobody waits for any more is let go: another file chosen, the card passed meanwhile, the table closed', () => {
  const s = setup();
  s.choose({ name: 'a.md', type: '' });
  s.choose({ name: 'b.md', type: '' });
  s.h.receive({ type: 'file_sealed', replyTo: 't1', file: 'hA' });
  assert.deepEqual(s.sent.at(-1), { type: 'drop_file', file: 'hA' });
  assert.equal(s.q('.file-chosen'), null);
  // Passed while b.md is still being sealed: it does not go, and its answer lets the core forget it.
  s.q('.pass').click();
  assert.equal(s.sent.at(-1).type, 'pass_card');
  assert.equal(s.sent.at(-1).file, undefined);
  s.h.receive({ type: 'file_sealed', replyTo: 't2', file: 'hB' });
  assert.deepEqual(s.sent.at(-1), { type: 'drop_file', file: 'hB' });
  // A file chosen and the table closed.
  const c = setup();
  c.choose({ name: 'c.md', type: '' });
  c.h.receive({ type: 'file_sealed', replyTo: 't1', file: 'hC' });
  c.h.destroy();
  assert.deepEqual(c.sent.at(-1), { type: 'drop_file', file: 'hC' });
});

test('the reason a file is not on the card, or did not go, is read with the button or the "×"', () => {
  const s = setup();
  s.choose({ name: 'notes.md', type: '' });
  s.h.receive({ type: 'file_refused', replyTo: 't1', code: 'file.too_large' });
  assert.equal(s.q('.add-file').getAttribute('aria-describedby'), 'file-said file-limits');
  s.choose({ name: 'notes.md', type: '' });
  s.h.receive({ type: 'file_sealed', replyTo: s.sent.at(-1).id, file: 'h1' });
  assert.equal(s.q('.remove-file').getAttribute('aria-describedby'), null);
  s.q('.pass').click();
  s.h.receive({ type: 'error', replyTo: s.sent.at(-1).id, code: 'relay.quota_exceeded' });
  assert.equal(s.q('.remove-file').getAttribute('aria-describedby'), 'file-said');
});

test('a pass answered through update() (a reload\'s tasks) also takes the file off the card', () => {
  const s = setup();
  s.choose({ name: 'notes.md', type: '' });
  s.h.receive({ type: 'file_sealed', replyTo: 't1', file: 'h1' });
  s.q('.pass').click();
  const id = s.sent.at(-1).id;
  s.h.update({ id, cardId: CARD.id, hand: 'friend', state: 'not_done', cause: { code: 'declined' }, versions: [], reason: null, question: null });
  assert.equal(s.h.task().id, id);
  s.h.update(null);
  assert.equal(s.q('.file-chosen'), null, 'the file went with the pass');
});

test('a file the owner\'s computer will not give now ends its wait; an answer that comes while the back is not drawn is kept', () => {
  const { win, container } = createFakeDocument();
  const pieceDrafts = createPieceDrafts();
  const task = fileTask({ name: 'summary.md', mediaType: 'text/markdown', refused: null });
  const h = mountHands(container, { card: CARD, task, ownerName: 'Sam', store: null, send: () => {}, newId: () => 'x', pieceDrafts, matchMedia: () => ({ matches: true }) });
  for (const f of win.timers.splice(0)) f();
  h.receive({ type: 'error', replyTo: 'p1', code: 'grant_revoked' });
  assert.equal(container.querySelector('.file-line').textContent, "This file can't be opened here. Ask Sam to send it another way.");
  // Another task object for the same card: an answer is kept in its draft whether or not the back is drawn.
  pieceDrafts.get(task).files = { 1: 'opening' };
  h.receive({ type: 'file', replyTo: 'p1', version: 1, name: 'summary.md', mediaType: 'text/markdown', text: 'Kept.' });
  assert.deepEqual(pieceDrafts.get(task).files[1], { text: 'Kept.', name: 'summary.md' });
});

// ---------------------------------------------------------------- X12b: progress, cancel and retry, safe any-type

test('while the core reads the chosen file, the card shows preparing progress; the answer clears it', () => {
  const s = setup({ fileRules: FUTURE_FILE_RULES_FIXTURE });
  s.choose({ name: 'big.pdf', type: 'application/pdf', size: 200 });
  assert.equal(s.sent.at(-1).type, 'seal_file');
  assert.equal(s.q('.file-progress-text').textContent, 'Preparing… 0%');
  assert.equal(s.q('.file-progress-bar').getAttribute('value'), '0');
  s.h.receive({ type: 'file_progress', replyTo: 't1', phase: 'sealing', loaded: 50, total: 200 });
  assert.equal(s.q('.file-progress-text').textContent, 'Preparing… 25%');
  assert.equal(s.q('.file-progress-bar').getAttribute('value'), '25');
  // Progress for another chosen file changes nothing.
  s.h.receive({ type: 'file_progress', replyTo: 'other', phase: 'sealing', loaded: 200, total: 200 });
  assert.equal(s.q('.file-progress-text').textContent, 'Preparing… 25%');
  s.h.receive({ type: 'file_sealed', replyTo: 't1', file: 'h-big' });
  assert.equal(s.q('.file-progress'), null);
  assert.equal(s.q('.file-name').textContent, 'big.pdf');
});

test('a pass with a file shows upload progress, cancels on Cancel, keeps the file, and passes again on retry', () => {
  const s = setup({ fileRules: FUTURE_FILE_RULES_FIXTURE });
  s.choose({ name: 'video.mp4', type: 'video/mp4', size: 5 });
  s.h.receive({ type: 'file_sealed', replyTo: 't1', file: 'h-video' });
  s.q('.pass').click();
  const first = s.sent.at(-1);
  assert.equal(first.type, 'pass_card');
  assert.equal(first.file, 'h-video');
  assert.equal(s.q('.hands-upload-text').textContent, 'Preparing… 0%');
  s.h.receive({ type: 'file_progress', replyTo: first.id, phase: 'uploading', loaded: 28, total: 56 });
  assert.equal(s.q('.hands-upload-text').textContent, 'Uploading… 50%');
  assert.equal(s.q('.hands-upload-bar').getAttribute('value'), '50');
  const cancel = s.q('.hands-cancel-upload');
  assert.equal(cancel.textContent, 'Cancel');
  cancel.click();
  assert.deepEqual(s.sent.at(-1), { type: 'cancel_upload', id: first.id });
  assert.equal(s.q('.hands-cancel-upload').textContent, 'Cancelling…');
  assert.equal(s.q('.hands-cancel-upload').disabled, true);
  // The channel stops the upload and answers `file.cancelled`: the card is back with its file and its line.
  s.h.receive({ type: 'error', replyTo: first.id, code: 'file.cancelled' });
  assert.equal(s.q('.hands-upload-text'), null);
  assert.equal(s.q('.file-line-text'), null);
  assert.equal(s.q('.file-name').textContent, 'video.mp4');
  assert.equal(s.q('.file-said').textContent, 'Upload cancelled. Pass the card again.');
  // Retry: the same sealed file goes again, no second seal_file.
  const seals = s.sent.filter((m) => m.type === 'seal_file').length;
  s.q('.pass').click();
  const second = s.sent.at(-1);
  assert.equal(second.type, 'pass_card');
  assert.equal(second.file, 'h-video');
  assert.notEqual(second.id, first.id);
  s.h.receive({ type: 'file_progress', replyTo: second.id, phase: 'uploading', loaded: 56, total: 56 });
  assert.equal(s.q('.hands-upload-text').textContent, 'Uploading… 100%');
  s.h.receive({ type: 'task', task: { id: second.id, cardId: CARD.id, hand: 'agent', state: 'working', versions: [] } });
  assert.equal(s.q('.hands-upload-text'), null);
  assert.equal(s.sent.filter((m) => m.type === 'seal_file').length, seals);
  assert.equal(s.q('.file-chosen'), null, 'the file went with the pass');
});

test('attachments are never executed or read by the page: any type, its name and progress are text only', () => {
  let read = false;
  const names = ['run.exe', 'page.html', '<img src=x onerror=alert(1)>.svg', 'photo.png', 'report.pdf', 'letter.docx'];
  for (const name of names) {
    const file = { name, type: 'text/html', size: 4, arrayBuffer() { read = true; return new ArrayBuffer(4); }, text() { read = true; return '<script>alert(1)</script>'; } };
    const one = setup({ fileRules: FUTURE_FILE_RULES_FIXTURE });
    one.choose(file);
    assert.equal(one.sent.at(-1).type, 'seal_file', name);
    assert.equal(one.sent.at(-1).file, file, name);
    assert.equal(read, false, name);
    assert.equal(one.q('.file-chosen'), null);
    assert.equal(one.q('.file-said'), null);
    one.h.receive({ type: 'file_sealed', replyTo: 't1', file: 'h-safe' });
    const chip = one.q('.file-chosen');
    assert.ok(chip, name);
    assert.equal(one.q('.file-name').textContent, name, 'the name is text');
    assert.ok(one.q('.file-name').kids.every((k) => k.isText), name);
    assert.equal(one.q('.file-name').attrs.get('onerror'), undefined, name);
    assert.equal(one.q('.file-said'), null);
    // Nothing of the file was shown, opened or run: only its name and the seal reply are in the DOM.
    const tags = one.container.all().filter((n) => !n.isText).map((n) => n.tag);
    assert.ok(tags.every((t) => t !== 'script' && t !== 'img' && t !== 'iframe'), name);
    assert.ok(!('download' in one.container.all().reduce((a, n) => (n.attrs.has('download') ? { ...a, download: n } : a), {})), name);
    assert.equal(one.sent.filter((m) => m.type === 'seal_file').length, 1, name);
  }
});


test('with the core advertising 64 MiB, the page still shows and pre-checks the effective 16 KiB text-document limit', () => {
  const core = { call: (op) => (op === 'info' ? { friend_file_max_bytes: 64 * 1024 * 1024, friend_file_name_max_bytes: 255 } : {}) };
  const rules = fileRulesFromCore(core);
  assert.equal(rules.maxBytes, 16 * 1024);
  assert.equal(rules.anyType, false);
  const s = setup({ fileRules: rules });
  assert.equal(s.q('.file-limits').textContent, 'A text document, up to about 5 pages.');
  // 63.9 MiB under the core's cap is still over the effective relay limit: refused by the page with the honest line.
  let read = false;
  const big = { name: 'long.txt', type: 'text/plain', size: 1024 * 1024, arrayBuffer() { read = true; return new ArrayBuffer(0); } };
  s.choose(big);
  assert.equal(read, false);
  assert.deepEqual(s.sent, []);
  assert.equal(s.q('.file-said').textContent, "This file is too long. Sam's agent takes a text document of up to about 5 pages. Choose a shorter one.");
  // At 16 KiB it goes to the core; one byte over is refused.
  const at = setup({ fileRules: rules });
  at.choose({ name: 'notes.txt', type: 'text/plain', size: 16 * 1024 });
  assert.equal(at.sent.at(-1).type, 'seal_file');
  const over = setup({ fileRules: rules });
  over.choose({ name: 'notes.txt', type: 'text/plain', size: 16 * 1024 + 1 });
  assert.deepEqual(over.sent, []);
  assert.equal(over.q('.file-said').textContent, "This file is too long. Sam's agent takes a text document of up to about 5 pages. Choose a shorter one.");
  // Non-text types are still refused on the page while the effective rules are text-only.
  const photo = setup({ fileRules: rules });
  photo.choose({ name: 'photo.png', type: 'image/png', size: 3 });
  assert.deepEqual(photo.sent, []);
  assert.equal(photo.q('.file-said').textContent, "Sam's agent can't read photos yet. Choose a text file.");
});


// ---------------------------------------------------------------- X12c: timeouts, stalls, progress edges, cleanup

test('a pass whose file times out says so under the button, keeps the file, and passing again retries the same handle', () => {
  const s = setup();
  s.choose({ name: 'notes.md', type: 'text/markdown' });
  s.h.receive({ type: 'file_sealed', replyTo: 't1', file: 'h1' });
  s.q('.pass').click();
  const first = s.sent.at(-1);
  s.h.receive({ type: 'file_progress', replyTo: first.id, phase: 'uploading', loaded: 14, total: 56 });
  assert.equal(s.q('.hands-upload-text').textContent, 'Uploading… 25%');
  s.h.receive({ type: 'error', replyTo: first.id, code: 'relay.transfer_timeout' });
  assert.equal(s.q('.hands-upload-text'), null, 'progress goes');
  assert.equal(s.q('.file-name').textContent, 'notes.md', 'the file stays on the card');
  assert.equal(s.q('.file-said').textContent, "Your file took too long to send. Check your internet connection, then pass the card again.");
  assert.equal(s.q('.hands-slip-text'), null, 'no slip: the line is under + Add a file');
  assert.equal(s.h.task(), null);
  assert.equal(s.sent.filter((m) => m.type === 'seal_file').length, 1);
  // Retry passes the same handle; the channel answers with the task and progress and file go.
  s.q('.pass').click();
  const second = s.sent.at(-1);
  assert.equal(second.type, 'pass_card');
  assert.equal(second.file, 'h1');
  assert.notEqual(second.id, first.id);
  s.h.receive({ type: 'file_progress', replyTo: second.id, phase: 'uploading', loaded: 56, total: 56 });
  assert.equal(s.q('.hands-upload-text').textContent, 'Uploading… 100%');
  s.h.receive({ type: 'task', task: { id: second.id, cardId: CARD.id, hand: 'agent', state: 'working', versions: [] } });
  assert.equal(s.q('.hands-upload-text'), null);
  assert.equal(s.q('.file-chosen'), null);
});

test('preparing and uploading progress are clamped, stay monotonic, ignore stale phases and keep Cancelling', () => {
  const s = setup({ fileRules: FUTURE_FILE_RULES_FIXTURE });
  s.choose({ name: 'big.pdf', type: 'application/pdf', size: 200 });
  s.h.receive({ type: 'file_progress', replyTo: 't1', phase: 'sealing', loaded: -10, total: 200 });
  assert.equal(s.q('.file-progress-text').textContent, 'Preparing… 0%');
  s.h.receive({ type: 'file_progress', replyTo: 't1', phase: 'sealing', loaded: 50, total: 200 });
  assert.equal(s.q('.file-progress-bar').getAttribute('value'), '25');
  s.h.receive({ type: 'file_progress', replyTo: 't1', phase: 'sealing', loaded: 20, total: 200 });
  assert.equal(s.q('.file-progress-bar').getAttribute('value'), '25', 'sealing progress never goes backwards');
  s.h.receive({ type: 'file_progress', replyTo: 't1', phase: 'sealing', loaded: 999, total: 200 });
  assert.equal(s.q('.file-progress-text').textContent, 'Preparing… 100%', 'clamped to the total');
  s.h.receive({ type: 'file_progress', replyTo: 't1', phase: 'sealing', loaded: NaN, total: 0 });
  assert.equal(s.q('.file-progress-bar').getAttribute('value'), '100', 'an unusable progress event leaves it where it was');
  s.h.receive({ type: 'file_sealed', replyTo: 't1', file: 'h-big' });
  assert.equal(s.q('.file-progress'), null);

  s.q('.pass').click();
  const pass = s.sent.at(-1);
  assert.equal(s.q('.hands-upload-text').textContent, 'Preparing… 0%');
  s.h.receive({ type: 'file_progress', replyTo: pass.id, phase: 'uploading', loaded: -5, total: 56 });
  assert.equal(s.q('.hands-upload-text').textContent, 'Uploading… 0%');
  s.h.receive({ type: 'file_progress', replyTo: pass.id, phase: 'uploading', loaded: 28, total: 56 });
  assert.equal(s.q('.hands-upload-text').textContent, 'Uploading… 50%');
  s.h.receive({ type: 'file_progress', replyTo: pass.id, phase: 'preparing', loaded: 50, total: 56 });
  assert.equal(s.q('.hands-upload-text').textContent, 'Uploading… 50%', 'a stale preparing event does not go back');
  s.h.receive({ type: 'file_progress', replyTo: pass.id, phase: 'uploading', loaded: 10, total: 56 });
  assert.equal(s.q('.hands-upload-text').textContent, 'Uploading… 50%', 'upload progress never goes backwards');
  s.h.receive({ type: 'file_progress', replyTo: pass.id, phase: 'uploading', loaded: NaN, total: 56 });
  assert.equal(s.q('.hands-upload-text').textContent, 'Uploading… 50%');
  s.h.receive({ type: 'file_progress', replyTo: pass.id, phase: 'uploading', loaded: 999, total: 56 });
  assert.equal(s.q('.hands-upload-bar').getAttribute('value'), '100');
  assert.equal(s.q('.hands-upload-text').textContent, 'Uploading… 100%');
  // Cancel: the state stays "Cancelling…" and disabled, and late progress changes nothing.
  s.q('.hands-cancel-upload').click();
  assert.equal(s.q('.hands-upload-text').textContent, 'Uploading… 100%', 'the bar keeps its place while cancelling');
  assert.equal(s.q('.hands-cancel-upload').textContent, 'Cancelling…');
  assert.equal(s.q('.hands-cancel-upload').disabled, true);
  s.h.receive({ type: 'file_progress', replyTo: pass.id, phase: 'uploading', loaded: 20, total: 56 });
  assert.equal(s.q('.hands-upload-text').textContent, 'Uploading… 100%');
  assert.equal(s.q('.hands-cancel-upload').textContent, 'Cancelling…');
  s.h.receive({ type: 'error', replyTo: pass.id, code: 'file.cancelled' });
  assert.equal(s.q('.hands-upload-text'), null);
  assert.equal(s.q('.file-name').textContent, 'big.pdf');
  assert.equal(s.q('.file-said').textContent, 'Upload cancelled. Pass the card again.');
});

test('a zero-byte or zero-total transfer shows 0% and cancel still works before uploading bytes', () => {
  const s = setup({ fileRules: FUTURE_FILE_RULES_FIXTURE });
  s.choose({ name: 'empty.bin', type: '', size: 0 });
  s.h.receive({ type: 'file_progress', replyTo: 't1', phase: 'sealing', loaded: 0, total: 0 });
  assert.equal(s.q('.file-progress-text').textContent, 'Preparing… 0%');
  assert.equal(s.q('.file-progress-bar').getAttribute('value'), '0');
  s.h.receive({ type: 'file_sealed', replyTo: 't1', file: 'h-empty' });
  s.q('.pass').click();
  const pass = s.sent.at(-1);
  assert.equal(s.q('.hands-upload-text').textContent, 'Preparing… 0%');
  s.h.receive({ type: 'file_progress', replyTo: pass.id, phase: 'uploading', loaded: 0, total: 0 });
  assert.equal(s.q('.hands-upload-text').textContent, 'Uploading… 0%');
  s.q('.hands-cancel-upload').click();
  assert.deepEqual(s.sent.at(-1), { type: 'cancel_upload', id: pass.id });
  assert.equal(s.q('.hands-cancel-upload').textContent, 'Cancelling…');
  s.h.receive({ type: 'error', replyTo: pass.id, code: 'file.cancelled' });
  assert.equal(s.q('.hands-upload-text'), null);
  assert.equal(s.q('.file-said').textContent, 'Upload cancelled. Pass the card again.');
});

test('closing the table while a pass uploads cancels the upload and lets the chosen file go', () => {
  const s = setup();
  s.choose({ name: 'notes.md', type: 'text/markdown' });
  s.h.receive({ type: 'file_sealed', replyTo: 't1', file: 'h1' });
  s.q('.pass').click();
  const pass = s.sent.at(-1);
  s.h.receive({ type: 'file_progress', replyTo: pass.id, phase: 'uploading', loaded: 14, total: 56 });
  const before = s.sent.length;
  s.h.destroy();
  assert.deepEqual(s.sent.slice(before), [
    { type: 'cancel_upload', id: pass.id },
    { type: 'drop_file', file: 'h1' },
  ]);
  // A late error or progress after close changes nothing and sends nothing more.
  s.h.receive({ type: 'file_progress', replyTo: pass.id, phase: 'uploading', loaded: 28, total: 56 });
  s.h.receive({ type: 'error', replyTo: pass.id, code: 'file.cancelled' });
  assert.equal(s.sent.length, before + 2);
});

test('a file the page core no longer holds is taken off the card; a timed-out file stays; a piece open timeout has its line', () => {
  const s = setup();
  s.choose({ name: 'notes.md', type: 'text/markdown' });
  s.h.receive({ type: 'file_sealed', replyTo: 't1', file: 'h1' });
  s.q('.pass').click();
  s.h.receive({ type: 'error', replyTo: s.sent.at(-1).id, code: 'file.unknown' });
  assert.equal(s.q('.file-chosen'), null, 'the handle is gone from the channel');
  assert.ok(s.q('.add-file'), 'the button is back');
  assert.equal(s.q('.file-said').textContent, "Your file couldn't be sent. Check your internet connection, then pass the card again.");

  const { container } = createFakeDocument();
  const h = mountHands(container, {
    card: CARD, task: fileTask({ name: 'summary.md', mediaType: 'text/markdown', refused: null }), ownerName: 'Sam', store: null,
    send: () => {}, newId: () => 'x', matchMedia: () => ({ matches: true }),
  });
  h.receive({ type: 'file', replyTo: 'p1', version: 1, code: 'relay.transfer_timeout' });
  assert.equal(container.querySelector('.file-line').textContent, 'This file took too long to open. Ask Sam to send it another way.');
  assert.equal(container.querySelector('.save'), null);
});
