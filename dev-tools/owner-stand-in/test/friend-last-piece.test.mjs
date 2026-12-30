// BATONLY-DEV-ONLY-STAND-IN: development and test tool; never part of a released page or app.
// A finished version carries its own endedAt, and "Ask for a change" from a not-done card with a finished version is
// accepted, as the real engine accepts it (the page shows that earlier piece under the slip).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createStandIn } from '../engine.mjs';

test('versions carry endedAt, and ask_change after a failed change starts the next version', () => {
  let clock = 1_000;
  const standIn = createStandIn({ stepMs: null, now: () => clock });
  const tasks = new Map();
  const errors = [];
  standIn.subscribe((m) => {
    if (m.type === 'task') tasks.set(m.task.id, m.task);
    if (m.type === 'error') errors.push(m);
  });
  standIn.send({ type: 'hello' });
  standIn.send({ type: 'pass_card', id: 't1', cardId: 'trip-plan', gaps: { length: 'weekend', place: 'the coast', people: 'two people' } });
  standIn.control.advance('t1');
  assert.equal(tasks.get('t1').state, 'done');
  assert.equal(tasks.get('t1').versions[0].endedAt, new Date(1_000).toISOString());

  standIn.send({ type: 'ask_change', id: 't1', note: 'shorter' });
  clock = 2_000;
  standIn.control.endWith('t1', 'agent_failed');
  assert.equal(tasks.get('t1').state, 'not_done');
  assert.equal(tasks.get('t1').versions.length, 1);

  clock = 3_000;
  standIn.send({ type: 'ask_change', id: 't1', note: 'shorter again' });
  assert.deepEqual(errors, []);
  assert.equal(tasks.get('t1').state, 'working');
  standIn.control.advance('t1');
  assert.equal(tasks.get('t1').state, 'done');
  assert.equal(tasks.get('t1').versions.length, 2);
  assert.equal(tasks.get('t1').versions[1].endedAt, new Date(3_000).toISOString());
});
