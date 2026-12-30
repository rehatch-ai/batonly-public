// A card that came back not done keeps its slip, and under it shows its last finished piece as it looked when it came
// back (Dee): the latest version, its line above with the row's kind of time, and the done card's controls. With no
// finished version the slip stands alone.
import test from 'node:test';
import assert from 'node:assert/strict';
import { createFakeDocument } from './fake-dom.mjs';
import { mountHands } from '../hands-view.mjs';
import { pageTask } from '../../engine/wire.mjs';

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

test('not done with a finished piece: the slip is at the top, then "Your last finished piece" with its row time, then the latest piece and controls', () => {
  const s = setup(notDone([v1, v2]));
  const hands = s.q('.hands');
  const kids = hands.kids.map((k) => k.getAttribute('class'));
  assert.ok(kids.indexOf('hands-slip') < kids.indexOf('hands-last-piece'), kids.join());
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
