// #45: every "Something else" card the friend started keeps its own row, whatever its last step was, until it was
// taken back or its 30 days are over; a newer "Something else" card never hides an older one.
import test from 'node:test';
import assert from 'node:assert/strict';
import { createListState, mineRows, screen, step } from '../list-model.mjs';
import { mountList } from '../list-view.mjs';
import { CARDS_MSG, ON, byClass, makeWin } from './harness.mjs';

const NOW = Date.parse('2026-12-15T16:30:00.000Z');
const MIN = 60_000;
const HOUR = 60 * MIN;
const DAY = 24 * HOUR;
const clock = { now: NOW, h24: true };
const iso = (ms) => new Date(ms).toISOString();
const SE = 'something-else';
const T = (id, state, since, more = {}) => ({ id, cardId: SE, state, versions: [], since: iso(since), ...more });
const listed = () => step(step(createListState({ ownerName: 'Sam' }), { ...ON, ownerName: 'Sam' }), CARDS_MSG);
const rowsOf = (tasks, now = NOW) => mineRows(step(listed(), { type: 'tasks', tasks }), { now, h24: true });

test('an older Something else card keeps its row whatever its last step was: not done, with the agent, question, waiting, with the owner', () => {
  const cases = [
    ['not_done', { hand: 'friend', cause: { code: 'agent_failed' } }],
    ['working', { hand: 'agent' }],
    ['awaiting_owner', { hand: 'owner' }],
    ['question', { hand: 'friend', question: 'Which day?' }],
    ['waiting', { hand: 'friend', reason: 'owner_off' }],
  ];
  for (const [state, more] of cases) {
    const older = T('se-old', state, NOW - 2 * HOUR, more);
    const newer = T('se-new', 'done', NOW - HOUR, { hand: 'friend' });
    const rows = rowsOf([older, newer]);
    assert.deepEqual(rows.map((r) => r.id), ['se-new', 'se-old'], state);
    assert.equal(rows[1].state, state, state);
    assert.equal(rows[1].cardId, SE, state);
  }
});

test('two and three Something else cards each keep their own row, newest first', () => {
  const one = T('se-1', 'done', NOW - 3 * HOUR, { hand: 'friend' });
  const two = T('se-2', 'working', NOW - 2 * HOUR, { hand: 'agent' });
  const three = T('se-3', 'not_done', NOW - HOUR, { hand: 'friend', cause: { code: 'agent_failed' } });
  assert.deepEqual(rowsOf([one, two]).map((r) => r.id), ['se-2', 'se-1']);
  assert.deepEqual(rowsOf([one, two, three]).map((r) => r.id), ['se-3', 'se-2', 'se-1']);
  assert.equal(screen(step(listed(), { type: 'tasks', tasks: [one, two, three] }), clock).mine.length, 3);
});

test('a Something else card taken back has no row, leaving the others; one older than 30 days goes', () => {
  const back = T('se-back', 'done', NOW - HOUR, { hand: 'friend' });
  const taken = T('se-taken', 'taken_back', NOW - 30 * MIN, { hand: 'friend' });
  assert.deepEqual(rowsOf([back, taken]).map((r) => r.id), ['se-back']);
  assert.deepEqual(rowsOf([taken]), []);

  for (const state of ['done', 'not_done', 'question']) {
    const more = state === 'not_done' ? { cause: { code: 'agent_failed' } } : state === 'question' ? { question: 'Which?' } : {};
    const at29 = T('se-29', state, NOW - 29 * DAY, { hand: 'friend', ...more });
    const at31 = T('se-31', state, NOW - 31 * DAY, { hand: 'friend', ...more });
    assert.deepEqual(rowsOf([at29]).map((r) => r.id), ['se-29'], `${state} keeps 29 days`);
    assert.deepEqual(rowsOf([at31]), [], `${state} goes after 30 days`);
  }
});

test('an existing hidden record comes back: the old not done Something else card shows and opens its last good task', () => {
  const old = T('se-old', 'not_done', NOW - 3 * HOUR, {
    hand: 'friend',
    cause: { code: 'agent_failed' },
    versions: [{ n: 1, title: 'Your answer', text: 'Last good result.', tookSeconds: 60 }],
  });
  const newer = T('se-new', 'done', NOW - HOUR, { hand: 'friend' });
  const s = step(listed(), { type: 'tasks', tasks: [old, newer] });
  const rows = mineRows(s, { now: NOW, h24: true });
  assert.deepEqual(rows.map((r) => [r.id, r.state]), [['se-new', 'done'], ['se-old', 'not_done']]);
  assert.equal(rows[1].where, 'Back with you: not done · 3 hours ago');
  assert.equal(s.mine['se-old'].versions[0].text, 'Last good result.');

  const { root } = makeWin();
  const opened = [];
  const view = mountList(root, { onOpen: (card, taskId) => opened.push([card.id, taskId]) });
  const drawn = screen(s, clock);
  assert.equal(drawn.mine.length, 2, 'shown in "Your cards"');
  view.draw(drawn, 'Sam');
  const buttons = byClass(root, 'mine-row-button');
  assert.equal(buttons.length, 2);
  buttons[1].click();
  assert.deepEqual(opened, [['something-else', 'se-old']]);
});
