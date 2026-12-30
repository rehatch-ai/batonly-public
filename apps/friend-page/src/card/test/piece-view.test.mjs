import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { mountPiece } from '../piece-view.mjs';
import { createPieceDrafts, openedFile } from '../piece-model.mjs';
import { createFakeDocument } from './fake-dom.mjs';

const v1 = { n: 1, title: 'Your trip plan', text: 'Day 1: arrive.', tookSeconds: 180, webPages: 2 };
const v2 = { n: 2, title: 'Your trip plan', text: 'Day 1: arrive by train.', tookSeconds: 90, webPages: 0 };
const classes = (root) => root.kids[0].kids.map((k) => k.className.split(' ')[0]);

test('the order on the back: the small line, the piece, the line under it, then Save and Ask for a change', () => {
  const { container } = createFakeDocument();
  mountPiece(container, { id: 't1', versions: [v1] }, { ownerName: 'Sam' });
  assert.deepEqual(classes(container), ['version-line', 'piece-title', 'piece', 'under-piece', 'under-piece', 'back-buttons']);
  const back = container.kids[0];
  assert.equal(back.querySelector('.version-line').textContent, "Version 1 · From Sam's agent");
  assert.equal(back.querySelector('.piece-title').textContent, 'Your trip plan');
  assert.equal(back.querySelector('.piece').textContent, 'Day 1: arrive.');
  assert.equal(back.querySelector('.took').textContent, 'Done in 3 minutes.');
  assert.equal(back.querySelector('.web-pages').textContent, "Sam's agent read 2 web pages.");
  assert.deepEqual(back.querySelector('.back-buttons').kids.map((k) => k.textContent), ['Save', 'Ask for a change']);
});

test('a piece full of markup is shown as text: no element made from it (#882: one paragraph of markdown)', () => {
  const evil = '<img src=x onerror=alert(1)><script>alert(2)</script> [a](javascript:alert(3))';
  const { container } = createFakeDocument();
  mountPiece(container, { id: 't1', versions: [{ ...v1, text: evil, title: '<b>t</b>' }] });
  const piece = container.kids[0].querySelector('.piece');
  assert.deepEqual(piece.all().filter((n) => !n.isText).map((n) => n.tag), ['div', 'p']);
  assert.equal(piece.textContent, evil.replace('[a](javascript:alert(3))', 'a (javascript:alert(3))')); // a refused link: text (address), plain
  const all = container.kids[0].all().filter((n) => !n.isText);
  assert.deepEqual([...new Set(all.map((n) => n.tag))].sort(), ['button', 'div', 'h3', 'p']);
  assert.equal(container.kids[0].querySelector('.piece-title').textContent, '<b>t</b>');
  for (const n of all) for (const v of Object.values(n.attrs)) assert.ok(!v.includes('onerror') && !v.includes('<'), v);
});

test('"Save" makes one plain text file on this device from the version on the screen, and sends nothing', () => {
  const { doc, events, container } = createFakeDocument();
  const sent = [];
  mountPiece(container, { id: 't1', versions: [v1, v2] }, { onPassBack: (m) => sent.push(m) });
  const back = container.kids[0];
  back.querySelector('.save').click();
  assert.equal(events.downloads.length, 1);
  assert.equal(events.downloads[0].name, 'Your trip plan.txt');
  assert.equal(events.created[0].type, 'text/plain;charset=utf-8');
  assert.deepEqual(events.created[0].parts, [v2.text]);
  assert.equal(doc.body.kids.length, 0); // the link is removed again
  events.timers.forEach((f) => f());
  assert.deepEqual(events.revoked, ['blob:fake/1']);
  assert.deepEqual(sent, []);
});

test('stepping back shows Version 1, and "Save" then saves Version 1', () => {
  const { events, container } = createFakeDocument();
  mountPiece(container, { id: 't1', versions: [v1, v2] }, { ownerName: 'Sam' });
  assert.equal(container.kids[0].querySelector('.version-line').textContent, "Version 2 of 2 · From Sam's agent");
  container.kids[0].querySelector('.version-step').click();
  const back = container.kids[0];
  assert.equal(back.querySelector('.version-step').textContent, 'Version 1 of 2');
  assert.equal(back.querySelector('.version-step').getAttribute('aria-label'), 'Version 1 of 2, show version 2');
  assert.equal(back.querySelector('.piece').textContent, v1.text);
  back.querySelector('.save').click();
  assert.deepEqual(events.created[0].parts, [v1.text]);
  back.querySelector('.version-step').click(); // from Version 1 the tap goes to the newest
  assert.equal(container.kids[0].querySelector('.piece').textContent, v2.text);
  assert.equal(container.kids[0].querySelector('.version-step').getAttribute('aria-label'), 'Version 2 of 2, show version 1');
});

test('one version: the label is plain text, not a button', () => {
  const { container } = createFakeDocument();
  mountPiece(container, { id: 't1', versions: [v1] }, { ownerName: 'Sam' });
  assert.equal(container.kids[0].querySelector('.version-step'), null);
  assert.equal(container.kids[0].querySelector('.version-line').textContent, "Version 1 · From Sam's agent");
});

test('"Ask for a change" puts the note slip on, "Pass it back" sends the one message; empty sends nothing', () => {
  const { events, container } = createFakeDocument();
  const sent = [];
  mountPiece(container, { id: 't1', versions: [v1] }, { onPassBack: (m) => sent.push(m) });
  container.kids[0].querySelector('.ask-change').click();
  let back = container.kids[0];
  assert.equal(back.querySelector('.ask-change').textContent, 'Pass it back');
  assert.equal(events.focus, back.querySelector('textarea'));
  back.querySelector('.ask-change').click(); // empty note
  assert.deepEqual(sent, []);
  back = container.kids[0];
  assert.equal(back.querySelector('textarea').getAttribute('aria-invalid'), 'true');
  const ta = back.querySelector('textarea');
  ta.value = 'by train';
  ta.handlers.input.forEach((f) => f());
  back.querySelector('.ask-change').click();
  assert.deepEqual(sent, [{ type: 'ask_change', id: 't1', note: 'by train' }]);
});

test('the page can redraw with Version 2 when it arrives', () => {
  const { container } = createFakeDocument();
  const m = mountPiece(container, { id: 't1', versions: [v1] });
  m.redraw({ id: 't1', versions: [v1, v2] });
  assert.equal(container.kids[0].querySelector('.piece').textContent, v2.text);
});

test('a finished card shows its title, and after Save it says Saved.', () => {
  const { container } = createFakeDocument();
  mountPiece(container, { id: 't1', title: 'Plan a trip', versions: [{ ...v1, title: '' }] });
  assert.equal(container.kids[0].querySelector('.piece-title').textContent, 'Plan a trip', 'the card\'s title when the piece has none');
  assert.equal(container.kids[0].querySelector('.save-done'), null);
  container.kids[0].querySelector('.save').click();
  const done = container.kids[0].querySelector('.save-done');
  assert.equal(done.textContent, 'Saved.');
  assert.equal(done.getAttribute('role'), 'status');
});

// test marker
test('the CSS: the piece is larger than the version line and the buttons, and nothing cuts a long piece off', () => {
  const css = readFileSync(new URL('../card.css', import.meta.url), 'utf8');
  const rule = (sel) => css.split('\n').find((l) => l.startsWith(`${sel} {`)) ?? '';
  const rem = (l) => Number(/font-size:\s*([\d.]+)rem/.exec(l)?.[1]);
  assert.ok(rem(rule('.back-of-card .piece')) > rem(rule('.back-of-card .version-line')));
  assert.ok(rem(rule('.back-of-card .piece')) > rem(rule('.back-of-card .under-piece')));
  const piece = rule('.back-of-card .piece');
  assert.ok(!/max-height|overflow:\s*hidden|text-overflow|line-clamp|(^|[\s;{])height:/.test(piece), piece);
  assert.match(piece, /overflow-wrap:\s*anywhere/);
});

test('the view source makes no HTML, runs no string as code and reaches no address', () => {
  for (const f of ['../piece-view.mjs', '../piece-model.mjs', '../piece-strings.mjs']) {
    const src = readFileSync(new URL(f, import.meta.url), 'utf8').replace(/\/\/.*$/gm, '');
    const rawHtml = ['inner', 'outer', 'insertAdjacent'].map((w) => `${w}HTML`).join('|');
    assert.ok(!new RegExp(`${rawHtml}|document\\.write|eval\\(|new Function|https?://|fetch\\(|localStorage|sendBeacon|Worker`).test(src), f);
  }
});

test('#882: the piece is drawn as markdown; an opened .md file too; a .txt, .csv, .json or .log file stays plain text', () => {
  const md = '# Plan\n- **one**\n- [guide](https://www.example.com/g)';
  const fileV = (name, mediaType = null) => ({ ...v1, text: md, file: { name, mediaType, refused: null } });
  for (const [name, mediaType, asMarkdown] of [
    ['notes.md', null, true], ['NOTES.MD', 'text/plain', true], ['notes', 'text/markdown', true], ['notes', 'text/markdown; charset=utf-8', true],
    ['notes.txt', 'text/markdown', false], ['data.csv', null, false], ['data.json', null, false], ['run.log', null, false], ['notes', null, false],
  ]) {
    const drafts = createPieceDrafts();
    const task = { id: 't1', versions: [fileV(name, mediaType)] };
    openedFile(drafts.get(task), 1, { text: md, name });
    const { container } = createFakeDocument();
    mountPiece(container, task, { drafts, onOpenFile: () => {} });
    const piece = container.kids[0].querySelector('.piece');
    const parts = piece.kids.map((k) => k.className);
    assert.deepEqual(parts, ['piece-md', asMarkdown ? 'piece-md' : 'piece-plain'], name);
    assert.deepEqual(piece.kids[0].querySelectorAll('h1').map((n) => n.textContent), ['Plan']);
    if (!asMarkdown) assert.equal(piece.kids[1].textContent, md, name);
    else assert.equal(piece.kids[1].querySelector('a').attrs.href, 'https://www.example.com/g', name);
  }
});

test('#882: "Save" still saves the raw text as the agent wrote it, markdown and all', () => {
  const md = '# Plan\n\n- **one** [guide](https://www.example.com/g)\n\u202eend';
  const { events, container } = createFakeDocument();
  mountPiece(container, { id: 't1', versions: [{ ...v1, text: md }] });
  container.kids[0].querySelector('.save').click();
  assert.deepEqual(events.created[0].parts, [md]);
});

test('#882: a plain text file is shown without control and direction marks; Save keeps them', () => {
  const raw = 'gnp.‮exe\u0007 end';
  const drafts = createPieceDrafts();
  const task = { id: 't1', versions: [{ ...v1, text: '', file: { name: 'a.txt', mediaType: 'text/plain', refused: null } }] };
  openedFile(drafts.get(task), 1, { text: raw, name: 'a.txt' });
  const { events, container } = createFakeDocument();
  mountPiece(container, task, { drafts, onOpenFile: () => {} });
  assert.equal(container.kids[0].querySelector('.piece-plain').textContent, 'gnp.exe  end');
  container.kids[0].querySelector('.save').click();
  assert.deepEqual(events.created[0].parts, [raw]);
});

test('C83: a piece holding one csv block: the card shows the whole piece, and "Save" saves the block as "<title>.csv"', () => {
  const csv = 'region,total\n"North, East",12\n=SUM(B2),"say ""hi"""\n';
  const text = `Here is the table you asked for:\n\n\`\`\`csv\n${csv}\`\`\`\n\nTell me if you need more.`;
  const { events, container } = createFakeDocument();
  mountPiece(container, { id: 't1', versions: [{ ...v1, title: 'Q3 report', text }] });
  const back = container.kids[0];
  // #882: the piece is drawn as markdown, so the fenced block is a code block (its lines kept, the fences not shown).
  assert.equal(back.querySelector('.piece pre').textContent, csv.trimEnd());
  assert.equal(back.querySelector('.piece').textContent, `Here is the table you asked for:${csv.trimEnd()}Tell me if you need more.`);
  assert.equal(back.querySelector('.save').textContent, 'Save');
  back.querySelector('.save').click();
  assert.equal(events.downloads.length, 1);
  assert.equal(events.downloads[0].name, 'Q3 report.csv');
  assert.equal(events.created[0].type, 'text/plain;charset=utf-8');
  assert.deepEqual(events.created[0].parts, [csv]);
});

test('#1791: with onTook, "Done in …" is handed out on every draw and not drawn on the card', () => {
  const said = [];
  const { container } = createFakeDocument();
  mountPiece(container, { id: 't1', versions: [v1, v2] }, { onTook: (t) => said.push(t) });
  assert.equal(container.kids[0].querySelector('.took'), null);
  assert.deepEqual(classes(container), ['version-line', 'piece-title', 'piece', 'back-buttons']); // Version 2 read no web pages
  container.kids[0].querySelector('.version-step').click(); // Version 1: its own time
  assert.deepEqual(said, ['Done in 2 minutes.', 'Done in 3 minutes.']);
});

test('#1791: Save and Ask for a change stand apart, about 8 px', () => {
  const css = readFileSync(new URL('../card.css', import.meta.url), 'utf8');
  assert.match(css, /^\.back-of-card \.back-buttons \{ margin-top: 1rem; display: flex; flex-wrap: wrap; gap: \.5rem; \}/m);
});
