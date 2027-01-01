// A first pass is on its way to the owner's computer for a moment (0.2-0.4 s on a real run): the page must not show
// "Your friend's agent is off right now" during that transition. The transient pending state draws as the card on its
// way with no words; an answer puts it with the agent, and a pass that is still waiting after the list's own wait
// settles into the true off moment.
import test, { mock } from 'node:test';
import assert from 'node:assert/strict';
import { createFakeDocument } from './fake-dom.mjs';
import { mountHands } from '../hands-view.mjs';
import { moment } from '../moment.mjs';
import { OFF_AFTER_MS } from '../../list/settings.mjs';
import { pageTask } from '../../engine/wire.mjs';

const CARD = { id: 'trip-plan', title: 'Plan a trip', pieceTitle: 'Your trip plan', sentence: [{ text: 'Plan a ' }, { gap: 'length', options: ['weekend'], value: 'weekend' }, { text: ' trip.' }] };
const OFF = "Sam's agent is off right now. The card goes over by itself when it is back on.";

const waitingTask = (id) => pageTask({ id, cardId: CARD.id, title: CARD.title, tasks: [], pending: { where: 'not_there_yet' } });
const workingTask = (id) => pageTask({ id, cardId: CARD.id, title: CARD.title, tasks: [], pending: { where: 'owner_has_it' } });

function setup() {
  const { container } = createFakeDocument();
  const sent = [];
  let n = 0;
  const h = mountHands(container, { card: CARD, ownerName: 'Sam', agreed: '2026-12-15', send: (m) => sent.push(m), newId: () => `t${++n}`, matchMedia: () => ({ matches: true }) });
  const q = (s) => container.querySelector(s);
  const passes = () => sent.filter((m) => m.type === 'pass_card');
  return { h, q, passes };
}

test.beforeEach(() => mock.timers.enable({ apis: ['setTimeout'] }));
test.afterEach(() => mock.timers.reset());

test('the pure model: a pass not there yet is on its way, not an off agent; a waiting owner_off task is still off', () => {
  const transient = waitingTask('p1');
  assert.equal(transient.passWaiting, true);
  const onWay = moment(transient, { ownerName: 'Sam' });
  assert.equal(onWay.line, '');
  assert.equal(onWay.off, false);
  assert.equal(onWay.heading, '');
  assert.equal(onWay.takeBack, true); // "Don't send it" still works while the pass is on its way
  // Steady-state off keeps Dee's words and the grey glove.
  const off = moment({ id: 'p1', cardId: CARD.id, hand: 'friend', state: 'waiting', reason: 'owner_off', versions: [] }, { ownerName: 'Sam' });
  assert.equal(off.line, OFF);
  assert.equal(off.off, true);
  assert.equal(off.heading, 'Still with you');
});

test('a 0.2-0.4 s pass before the card arrives never shows the off message', () => {
  const s = setup();
  s.q('.pass').click();
  const id = s.passes()[0].id;
  // The real engine's local echo just after Pass: still pending (not_there_yet), no task yet.
  s.h.receive({ type: 'task', task: waitingTask(id) });
  assert.doesNotMatch(s.q('.hands').textContent, /off right now/);
  assert.equal(s.q('.hands-line').textContent, '');
  assert.equal(s.q('.hands-heading').textContent, '');
  // The relay's receipt 300 ms later: the card is with the agent, before the off wait could settle.
  mock.timers.tick(300);
  s.h.receive({ type: 'task', task: workingTask(id) });
  assert.equal(s.q('.hands-heading').textContent, "Sam's agent has it");
  assert.equal(s.q('.hands-line').textContent, 'You can close this page. Your trip plan comes back here.');
  assert.doesNotMatch(s.q('.hands').textContent, /off right now/);
  // No late off message comes either.
  mock.timers.tick(OFF_AFTER_MS * 2);
  assert.doesNotMatch(s.q('.hands').textContent, /off right now/);
  assert.equal(s.q('.hands-heading').textContent, "Sam's agent has it");
});

test('a pass still waiting after the wait settles into the truthful off moment', () => {
  const s = setup();
  s.q('.pass').click();
  const id = s.passes()[0].id;
  s.h.receive({ type: 'task', task: waitingTask(id) });
  mock.timers.tick(OFF_AFTER_MS - 1);
  assert.doesNotMatch(s.q('.hands').textContent, /off right now/);
  mock.timers.tick(1);
  assert.equal(s.q('.hands-heading').textContent, 'Still with you');
  assert.equal(s.q('.hands-line').textContent, OFF);
  assert.equal(s.q('.hands-take-back').textContent, "Don't send it");
  const far = s.q('.slot').querySelector('.glove');
  assert.equal(far.vars.get('--glove-line'), '#c7c7cc'); // the off set of glove tokens
});
