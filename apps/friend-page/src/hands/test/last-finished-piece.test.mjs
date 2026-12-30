// A card that came back not done keeps its slip, and under it shows its last finished piece as it looked when it came
// back (Dee): the latest version, its line above with the row's kind of time, and the done card's controls. With no
// finished version the slip stands alone.
import test, { mock } from 'node:test';
import assert from 'node:assert/strict';
import { createFakeDocument } from './fake-dom.mjs';
import { mountHands } from '../hands-view.mjs';
import { pageTask } from '../../engine/wire.mjs';
import { spokenWords } from '../announce.mjs';
import { moment } from '../moment.mjs';

const CARD = { id: 'trip-plan', title: 'Plan a trip', pieceTitle: 'Your trip plan', sentence: [{ text: 'Plan a trip.' }] };
const HOUR = 3600 * 1000;
const NOW = Date.parse('2026-12-20T12:00:00Z');
const ago = (ms) => new Date(NOW - ms).toISOString();

const v1 = { n: 1, title: 'Your trip plan', text: 'Day 1: arrive.', tookSeconds: 180, endedAt: ago(26 * HOUR), webPages: 2 };
const v2 = { n: 2, title: 'Your trip plan', text: 'Day 1: arrive by train.', tookSeconds: 90, endedAt: ago(2 * HOUR), webPages: 0 };
const notDone = (versions, more = {}) => ({
  id: 'p1', cardId: 'trip-plan', hand: 'friend', state: 'not_done', cause: { code: 'agent_failed' }, versions,
  since: ago(30 * 60 * 1000), ...more,
});

function setup(task, opts = {}) {
  const saved = [];
  const { container } = createFakeDocument();
  const sent = [];
  const h = mountHands(container, {
    card: CARD, task, ownerName: 'Sam', agreed: '2026-12-15',
    send: (m) => sent.push(m), newId: () => 't1', now: () => NOW,
    matchMedia: () => ({ matches: true }), onSave: (f) => saved.push(f), ...opts,
  });
  const q = (sel) => container.querySelector(sel);
  return { container, h, sent, saved, q };
}

test('not done with a finished piece: the slip and actions come before "Your last finished piece" with its row time, then the latest piece and controls', () => {
  const s = setup(notDone([v1, v2]));
  const hands = s.q('.hands');
  const kids = hands.kids.map((k) => k.getAttribute('class'));
  assert.ok(kids.indexOf('hands-slip') < kids.indexOf('hands-actions'), kids.join());
  assert.ok(kids.indexOf('hands-actions') < kids.indexOf('hands-last-piece'), kids.join());
  assert.equal(s.q('.hands-slip').hidden, false);
  assert.equal(s.q('.hands-slip-text').textContent, "Sam's agent couldn't finish this card.");
  const last = s.q('.hands-last-piece');
  assert.equal(last.hidden, false);
  const parts = last.kids.map((k) => k.getAttribute('class'));
  assert.deepEqual(parts, ['hands-last-piece-line', 'hands-last-piece-body']);
  assert.equal(last.querySelector('.hands-last-piece-line').textContent, 'Your last finished piece · 2 hours ago');
  const back = last.querySelector('.back-of-card');
  assert.equal(back.querySelector('.version-line').textContent, "Version 2 of 2 · From Sam's agent");
  assert.equal(back.querySelector('.piece').textContent, v2.text);
  assert.deepEqual(back.querySelector('.back-buttons').kids.map((k) => k.textContent), ['Save', 'Ask for a change']);
});

test('not done with a finished piece: Save saves the latest piece and stepping shows Version 1 and saves it', () => {
  const s = setup(notDone([v1, v2]));
  const back = () => s.q('.hands-last-piece .back-of-card');
  back().querySelector('.save').click();
  assert.equal(s.saved.length, 1);
  assert.equal(s.saved[0].name, 'Your trip plan.txt');
  assert.equal(s.saved[0].text, v2.text);
  back().querySelector('.version-step').click();
  assert.equal(back().querySelector('.piece').textContent, v1.text);
  assert.equal(back().querySelector('.web-pages').textContent, "Sam's agent read 2 web pages.");
  back().querySelector('.save').click();
  assert.equal(s.saved[1].text, v1.text);
});

test('not done with a finished piece: "Ask for a change" sends the same message as on a done card', () => {
  const s = setup(notDone([v1, v2]));
  const last = () => s.q('.hands-last-piece .back-of-card');
  last().querySelector('.ask-change').click();
  assert.equal(last().querySelector('.ask-change').textContent, 'Pass it back');
  const ta = last().querySelector('textarea');
  ta.value = 'by train';
  ta.fire('input');
  last().querySelector('.ask-change').click();
  assert.deepEqual(s.sent.filter((m) => m.type === 'ask_change'), [{ type: 'ask_change', id: 'p1', note: 'by train' }]);
});

test('not done with a file piece asks the owner\'s computer for its file, as a done card does', () => {
  const withFile = { ...v2, text: '', file: { name: 'plan.md', mediaType: 'text/markdown', refused: null } };
  const s = setup(notDone([withFile]));
  assert.deepEqual(s.sent.filter((m) => m.type === 'open_file'), [{ type: 'open_file', id: 'p1', version: 1 }]);
  s.h.receive({ type: 'file', replyTo: 'p1', version: 1, text: '# Plan\nDay 1.', name: 'plan.md' });
  assert.match(s.q('.hands-last-piece .piece').textContent, /Day 1\./);
});

test('not done with no finished version: the slip stands alone, no last-piece section', () => {
  const s = setup(notDone([]));
  assert.equal(s.q('.hands-slip').hidden, false);
  assert.equal(s.q('.hands-slip-text').textContent, "Sam's agent couldn't finish this card.");
  const last = s.q('.hands-last-piece');
  assert.equal(last.hidden, true);
  assert.equal(last.textContent, '');
  assert.equal(last.querySelector('.back-of-card'), null);
});

test('the last-piece section is only for not done: a done card and a working card do not show it', () => {
  const done = setup({ id: 'p1', cardId: 'trip-plan', hand: 'friend', state: 'done', versions: [v1] });
  assert.equal(done.q('.hands-last-piece').hidden, true);
  assert.equal(done.q('.hands-last-piece .back-of-card'), null);
  assert.equal(done.q('.hands-table .back-of-card .piece').textContent, v1.text);
  const working = setup({ id: 'p1', cardId: 'trip-plan', hand: 'agent', state: 'working', versions: [v1] });
  assert.equal(working.q('.hands-last-piece').hidden, true);
  assert.equal(working.q('.hands-last-piece .back-of-card'), null);
});

test('the row time of the last finished piece is its own end time, not when the failed change came back', () => {
  const completed = {
    id: 'tsk-1', contextId: 'c1', state: 'TASK_STATE_COMPLETED',
    meta: { wall_clock_started_at: '2026-12-20T09:00:00Z', ended_at: '2026-12-20T09:30:00Z' },
    artifacts: [{ name: 'Your trip plan', parts: [{ text: 'Day 1.' }] }],
  };
  const failed = {
    id: 'tsk-2', contextId: 'c1', state: 'TASK_STATE_FAILED',
    meta: { reason: 'runtime_error', ended_at: '2026-12-20T11:30:00Z' },
    artifacts: [],
  };
  const t = pageTask({ id: 'p1', cardId: 'trip-plan', title: null, tasks: [completed, failed], pending: null });
  assert.equal(t.state, 'not_done');
  assert.equal(t.versions[0].endedAt, '2026-12-20T09:30:00Z');
  const s = setup(t);
  assert.equal(s.q('.hands-last-piece-line').textContent, 'Your last finished piece · 2 hours ago');
});

test('the actions come before the last piece, and the slip scroll never scrolls past them into the old piece', () => {
  const s = setup(notDone([v1, v2]));
  const hands = s.q('.hands');
  const kids = hands.kids.map((k) => k.getAttribute('class'));
  assert.ok(kids.indexOf('hands-slip') < kids.indexOf('hands-actions'), kids.join());
  assert.ok(kids.indexOf('hands-actions') < kids.indexOf('hands-last-piece'), kids.join());
  const seen = [];
  for (const cls of ['.hands-slip', '.hands-actions', '.hands-last-piece', '.hands-last-piece .back-of-card']) {
    const e = s.q(cls);
    e.scrollIntoView = () => seen.push(cls);
  }
  // A new slip (the card opens with its slip) brings the slip, then its way buttons, into view; nothing after them.
  s.h.receive({ type: 'presence', paused: false });
  assert.deepEqual(seen, []);
  s.h.update({ ...notDone([v1, v2]), cause: { code: 'limit_time' } });
  assert.deepEqual(seen, ['.hands-slip', '.hands-actions']);
});

test('the last-piece gate is the "Back with you: not done" moment kind, not every not_done state', () => {
  for (const [code, kind] of [['agent_stopped', 'in_hand'], ['concurrency_limit', 'still_with_you']]) {
    const s = setup(notDone([v1], { cause: { code } }));
    assert.equal(s.h.moment().kind, kind, code);
    assert.equal(s.q('.hands-last-piece').hidden, true, code);
    assert.equal(s.q('.hands-last-piece .back-of-card'), null, code);
  }
  for (const code of ['declined', 'limit_cost', 'agent_failed']) {
    const s = setup(notDone([v1], { cause: { code } }));
    assert.equal(s.h.moment().kind, 'back_not_done', code);
    assert.equal(s.q('.hands-last-piece').hidden, false, code);
    assert.equal(s.q('.hands-last-piece .piece').textContent, v1.text, code);
  }
});

test('the relative time is omitted when endedAt is absent, never taken from the failed attempt', () => {
  const noEnd = { ...v2, endedAt: undefined };
  const s = setup(notDone([noEnd]));
  assert.equal(s.q('.hands-last-piece-line').textContent, 'Your last finished piece');
});

test('the relative time ticks each minute while the card is open', () => {
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    let clock = NOW;
    const s = setup(notDone([v1, v2]), { now: () => clock });
    assert.equal(s.q('.hands-last-piece-line').textContent, 'Your last finished piece · 2 hours ago');
    clock += 60 * 60 * 1000;
    mock.timers.tick(60_000);
    assert.equal(s.q('.hands-last-piece-line').textContent, 'Your last finished piece · 3 hours ago');
    s.h.destroy();
  } finally {
    mock.timers.reset();
  }
});

test('stepping to an older version uses that version\'s endedAt and keeps the newest time off its line', () => {
  const older = { ...v1, endedAt: ago(26 * HOUR) };
  const newer = { ...v2, endedAt: ago(2 * HOUR) };
  const s = setup(notDone([older, newer]));
  assert.equal(s.q('.hands-last-piece-line').textContent, 'Your last finished piece · 2 hours ago');
  assert.equal(s.q('.hands-last-piece .took'), null, 'Done in is handed out, not drawn inside the piece');
  s.q('.hands-last-piece .version-step').click();
  assert.equal(s.q('.hands-last-piece-line').textContent, 'Your last finished piece · yesterday');
  s.q('.hands-last-piece .version-step').click();
  assert.equal(s.q('.hands-last-piece-line').textContent, 'Your last finished piece · 2 hours ago');
});

test('draft carry-over: a version step stays on the same task when it becomes done', () => {
  const s = setup(notDone([v1, v2]));
  s.q('.hands-last-piece .version-step').click();
  assert.equal(s.q('.hands-last-piece .piece').textContent, v1.text);
  s.h.receive({ type: 'task', task: { ...notDone([v1, v2]), state: 'done', hand: 'friend', cause: null, question: null } });
  assert.equal(s.q('.hands-last-piece').hidden, true);
  assert.equal(s.q('.hands-table .back-of-card .piece').textContent, v1.text);
});

test('draft carry-over: an open change note stays on the same task when it becomes done', () => {
  const s = setup(notDone([v1, v2]));
  s.q('.hands-last-piece .ask-change').click();
  const note = s.q('.hands-last-piece textarea');
  note.value = 'Shorter, please.';
  note.fire('input');
  s.h.receive({ type: 'task', task: { ...notDone([v1, v2]), state: 'done', hand: 'friend', cause: null, question: null } });
  assert.equal(s.q('.hands-last-piece').hidden, true);
  const back = s.q('.hands-table .back-of-card');
  assert.equal(back.querySelector('.piece').textContent, v2.text);
  assert.equal(back.querySelector('textarea').value, 'Shorter, please.');
});

test('the last piece is a labelled region with a heading, and the label is announced after the slip', () => {
  const s = setup(notDone([v1, v2]));
  const section = s.q('.hands-last-piece');
  const line = s.q('.hands-last-piece-line');
  assert.equal(section.tag, 'section');
  assert.equal(line.tag, 'h3');
  assert.equal(section.getAttribute('aria-labelledby'), line.id);
  assert.notEqual(line.id, '');
  const m = moment(notDone([v1, v2]), { ownerName: 'Sam' });
  assert.equal(spokenWords(m), "Back with you: not done. Sam's agent couldn't finish this card. Your last finished piece.");
  // A change of moment speaks the same words in the live region.
  const live = setup({ id: 'p1', cardId: 'trip-plan', hand: 'agent', state: 'working', versions: [v1] });
  live.h.receive({ type: 'task', task: notDone([v1, v2]) });
  assert.equal(live.q('.hands-said').textContent, "Back with you: not done. Sam's agent couldn't finish this card. Your last finished piece.");
});

test('the minute timer is cleared when the table is destroyed and when the last piece hides', () => {
  mock.timers.enable({ apis: ['setTimeout'] });
  const realClear = globalThis.clearTimeout;
  const cleared = [];
  globalThis.clearTimeout = (id) => {
    if (id !== null && id !== undefined) cleared.push(id);
    return realClear(id);
  };
  try {
    const destroyed = setup(notDone([v1, v2]));
    destroyed.h.destroy();
    assert.equal(cleared.length, 1, 'destroy clears the last-piece timer');

    const hidden = setup(notDone([v1, v2]));
    hidden.h.update({ ...notDone([v1, v2]), state: 'working', hand: 'agent', cause: null, question: null });
    assert.equal(hidden.q('.hands-last-piece').hidden, true);
    assert.equal(cleared.length, 2, 'hiding the last piece clears its timer');
    mock.timers.tick(120_000);
    assert.equal(cleared.length, 2, 'no timer kept ticking after it was cleared');
  } finally {
    globalThis.clearTimeout = realClear;
    mock.timers.reset();
  }
});
