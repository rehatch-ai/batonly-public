// Steerer's final rule: every finished piece keeps its own row for 30 days, for all cards, and an unfinished pass adds
// its own row on top (no one-row-a-card rule).
import test from 'node:test';
import assert from 'node:assert/strict';
import { createListState, mineRows, screen, step } from '../list-model.mjs';
import { CARDS_MSG, ON } from './harness.mjs';

const NOW = Date.parse('2026-12-15T16:30:00.000Z');
const HOUR = 60 * 60_000;
const DAY = 24 * HOUR;
const iso = (ms) => new Date(ms).toISOString();
const T = (id, cardId, state, since, more = {}) => ({ id, cardId, title: 'Plan a trip', state, versions: [], since: iso(since), ...more });
const listed = () => step(step(createListState({ ownerName: 'Sam' }), { ...ON, ownerName: 'Sam' }), CARDS_MSG);
const rowsOf = (tasks, now = NOW) => mineRows(step(listed(), { type: 'tasks', tasks }), { now, h24: true });

test('every finished piece of an offered card keeps its own row for 30 days; an unfinished pass adds its row on top', () => {
  const first = T('p1', 'trip-plan', 'done', NOW - 3 * HOUR, { hand: 'friend' });
  const second = T('p2', 'trip-plan', 'done', NOW - 2 * HOUR, { hand: 'friend' });
  assert.deepEqual(rowsOf([first, second]).map((r) => [r.id, r.state]), [['p2', 'done'], ['p1', 'done']]);
  for (const [state, more] of [
    ['not_done', { hand: 'friend', cause: { code: 'agent_failed' } }],
    ['working', { hand: 'agent' }],
    ['awaiting_owner', { hand: 'owner' }],
    ['waiting', { hand: 'friend', reason: 'owner_off' }],
    ['question', { hand: 'friend', question: 'Which day?' }],
  ]) {
    const third = T('p3', 'trip-plan', state, NOW - HOUR, more);
    assert.deepEqual(rowsOf([first, second, third]).map((r) => [r.id, r.state]), [['p3', state], ['p2', 'done'], ['p1', 'done']], state);
  }
});

test('a taken back pass has no row, and a finished piece goes after 30 days', () => {
  const done = T('p1', 'trip-plan', 'done', NOW - 2 * HOUR, { hand: 'friend' });
  const taken = T('p2', 'trip-plan', 'taken_back', NOW - HOUR, { hand: 'friend' });
  assert.deepEqual(rowsOf([done, taken]).map((r) => r.id), ['p1']);
  assert.deepEqual(rowsOf([T('old', 'trip-plan', 'done', NOW - 31 * DAY, { hand: 'friend' })]), []);
  assert.deepEqual(rowsOf([T('kept', 'trip-plan', 'done', NOW - 29 * DAY, { hand: 'friend' })]).map((r) => r.id), ['kept']);
});

test('an old offered-card finished result hidden behind a newer not done pass comes back and is shown', () => {
  const done = T('old-done', 'trip-plan', 'done', NOW - 3 * HOUR, { hand: 'friend', versions: [{ n: 1, title: 'Your trip plan', text: 'Day 1.', tookSeconds: 60 }] });
  const failed = T('new-fail', 'trip-plan', 'not_done', NOW - HOUR, { hand: 'friend', cause: { code: 'agent_failed' } });
  const s = step(listed(), { type: 'tasks', tasks: [done, failed] });
  const rows = mineRows(s, { now: NOW, h24: true });
  assert.deepEqual(rows.map((r) => [r.id, r.state]), [['new-fail', 'not_done'], ['old-done', 'done']]);
  const drawn = screen(s, { now: NOW, h24: true });
  assert.deepEqual(drawn.mine.map((r) => [r.id, r.state]), [['new-fail', 'not_done'], ['old-done', 'done']]);
  assert.equal(drawn.piecesLine, 'Pieces stay here for 30 days. Save one to keep it longer.');
  assert.equal(s.mine['old-done'].versions[0].text, 'Day 1.');
});
