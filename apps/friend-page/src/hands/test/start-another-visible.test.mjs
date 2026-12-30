// "Start another card" is held back only by a card the friend can SEE waiting ("Your cards" has its row for it), not by an
// old task of the owner's store the page cannot show (Tess, Windows, 0.9.2 beta: a done card with no button).
import assert from 'node:assert/strict';
import test from 'node:test';

import { startList } from '../../list/page.mjs';
import { CARDS_MSG, ON, PAGE_RELAY, byClass, flush, hashOf, makeChannel, makeClock, makeStore, makeWin, payload, storeOpener } from '../../list/test/harness.mjs';
import { startPage } from '../../shell.mjs';
import { mountHands } from '../hands-view.mjs';
import { createTaskBook } from '../../task-book.mjs';
import { createFakeDocument } from './fake-dom.mjs';

const SE = { id: 'something-else', title: 'Something else' };
const ago = (ms) => new Date(Date.now() - ms).toISOString();
const done = { id: 'done-1', cardId: 'something-else', hand: 'friend', state: 'done', versions: [], since: ago(1000) };
const HAND = { working: 'agent', awaiting_owner: 'owner', waiting: 'friend', question: 'friend' };
const old = (state, extra = {}) => ({ id: 'old-1', cardId: 'gone-card', hand: HAND[state], state, versions: [], since: ago(86400000 * 3), ...extra });

async function mount(tasks, { somethingElse = true } = {}) {
  const w = makeWin({ hash: hashOf(payload()) });
  const channel = makeChannel();
  const clock = makeClock();
  const tables = [];
  const p = await startPage({
    root: w.root, win: w.win, pageRelay: PAGE_RELAY, loadCore: async () => ({}), kind: 'mac', connect: () => ({}),
    openStore: storeOpener(makeStore()), now: clock.now, newId: () => 'id-1',
    channels: () => (args) => ({ ...channel.open(args), forget: async () => {} }),
    list: (a) => startList({ ...a, setTimer: clock.setTimer, clearTimer: clock.clearTimer, finishForget: async () => null }),
    table: (root, args) => {
      tables.push(args);
      // refresh() asks the page the way the real table does, and keeps the answer
      return { receive: () => {}, update: () => {}, destroy: () => {}, task: () => args.task, refresh: () => { args.refreshed = [...(args.refreshed ?? []), args.canStartAnother()]; } };
    },
  });
  await flush();
  channel.emit(ON);
  channel.emit({ ...CARDS_MSG, somethingElse });
  channel.emit({ type: 'tasks', tasks });
  await flush();
  await flush();
  // The page opens on a lone card in the friend's hand by itself; else the done card's row is pressed.
  if (tables.length === 0) {
    for (const row of byClass(w.root, 'mine-row-button')) {
      row.click();
      await flush();
      if (tables.at(-1)?.task?.id === done.id) break;
      tables.at(-1)?.onBack();
    }
  }
  return { p, table: tables.at(-1), channel };
}

// The real table, drawn with the page's own canStartAnother.
function button(args) {
  const { container } = createFakeDocument();
  mountHands(container, { ...args, send: () => {}, newId: () => 'n1', matchMedia: () => ({ matches: true }), onStartAnother: () => {} });
  return container.querySelector('.hands-start-another');
}

test('an old in-flight task of a card the owner no longer offers does not hide the button', async () => {
  for (const state of ['awaiting_owner', 'working', 'waiting', 'question']) {
    const s = await mount([done, old(state, { question: state === 'question' ? 'Which?' : null })]);
    assert.equal(s.table.task.id, done.id, state);
    assert.equal(s.table.canStartAnother(), true, state);
    assert.equal(button(s.table)?.textContent, 'Start another card', state);
    s.p.stop();
  }
});

test('an old in-flight conversation of an offered card keeps its own row behind a newer task and hides the button', async () => {
  const card = CARDS_MSG.cards[0].id;
  const s = await mount([done, { id: 'older', cardId: card, hand: 'agent', state: 'working', versions: [], since: ago(5 * 86400000) },
    { id: 'newer', cardId: card, hand: 'friend', state: 'not_done', cause: { code: 'declined' }, versions: [], since: ago(2000) }]);
  assert.equal(s.table.canStartAnother(), false);
  s.p.stop();
});

test('a card the friend sees waiting in "Your cards" still hides the button', async () => {
  const card = CARDS_MSG.cards[0].id;
  for (const state of ['awaiting_owner', 'working', 'waiting', 'question']) {
    const s = await mount([done, { id: 'live', cardId: card, hand: HAND[state], state, question: state === 'question' ? 'Which?' : null, versions: [], since: ago(60000) }]);
    assert.equal(s.table.canStartAnother(), false, state);
    assert.equal(button(s.table), null, state);
    s.p.stop();
  }
});

test('with a visible card and an old hidden one both in flight, the visible one blocks; when it ends, the button shows', async () => {
  const card = CARDS_MSG.cards[0].id;
  const s = await mount([done, old('awaiting_owner'), { id: 'live', cardId: card, hand: 'owner', state: 'awaiting_owner', versions: [], since: ago(60000) }]);
  assert.equal(s.table.canStartAnother(), false);
  s.channel.emit({ type: 'task', task: { id: 'live', cardId: card, hand: 'friend', state: 'done', versions: [], since: ago(1000) } });
  await flush();
  assert.equal(s.table.canStartAnother(), true, 'the old hidden one still does not block');
  s.p.stop();
});

// The real refresh ordering: the table is asked after the list has taken the message, so it reads the rows as they are now.
test('a card going out while the done card is open: the table is refreshed against the new rows', async () => {
  const s = await mount([done]);
  assert.equal(s.table.canStartAnother(), true);
  s.channel.emit({ type: 'task', task: { id: 'new-1', cardId: CARDS_MSG.cards[0].id, hand: 'agent', state: 'working', versions: [], since: ago(500) } });
  await flush();
  assert.equal(s.table.refreshed.at(-1), false, 'no stale rows: the new card already blocks at the refresh');
  s.channel.emit({ type: 'tasks', tasks: [{ id: 'new-1', cardId: CARDS_MSG.cards[0].id, hand: 'friend', state: 'done', versions: [], since: ago(100) }] });
  await flush();
  assert.equal(s.table.refreshed.at(-1), true);
  s.p.stop();
});

test('the owner withdrawing a card, or offering it again, refreshes the open done card', async () => {
  const card = CARDS_MSG.cards[0].id;
  const s = await mount([done, { id: 'live', cardId: card, hand: 'owner', state: 'awaiting_owner', versions: [], since: ago(60000) }]);
  assert.equal(s.table.canStartAnother(), false);
  s.channel.emit({ ...CARDS_MSG, cards: CARDS_MSG.cards.slice(1), somethingElse: true });
  await flush();
  assert.equal(s.table.refreshed.at(-1), true, 'the row went with the card: no block');
  s.channel.emit({ ...CARDS_MSG, somethingElse: true });
  await flush();
  assert.equal(s.table.refreshed.at(-1), false, 'offered again: its row, its block');
  s.p.stop();
});

test('the task book: no predicate blocks on any task in flight; with one, only on shown tasks', () => {
  const b = createTaskBook();
  b.remember({ id: 'a', cardId: 'x', state: 'working', since: ago(1) });
  b.remember({ id: 'b', cardId: SE.id, state: 'done', since: ago(1) });
  assert.equal(b.canStartAnother(), false);
  assert.equal(b.canStartAnother(() => false), true);
  assert.equal(b.canStartAnother((t) => t.id === 'a'), false);
  assert.equal(b.canStartAnother((t) => t.id === 'b'), true);
});

// The button is below the window's edge in the app (1024x768, Tess, clean profile): it is brought into view when it comes.
test('the button is brought into view when it comes, once; not when it is hidden', () => {
  const { container } = createFakeDocument();
  const proto = Object.getPrototypeOf(container);
  const seen = [];
  proto.scrollIntoView = function (o) { seen.push([this.classes().join(' '), o?.block]); };
  try {
    let free = false;
    const t = { id: 'd1', cardId: SE.id, hand: 'friend', state: 'done', reason: null, cause: null, question: null, versions: [] };
    const h = mountHands(container, { card: SE, task: t, ownerName: 'Sam', send: () => {}, newId: () => 'n1', matchMedia: () => ({ matches: true }), onStartAnother: () => {}, canStartAnother: () => free });
    assert.equal(container.querySelector('.hands-start-another'), null);
    assert.deepEqual(seen.filter(([c]) => String(c).includes('start-another')), [], 'hidden: no scroll');
    free = true;
    h.refresh();
    assert.ok(container.querySelector('.hands-start-another'));
    assert.deepEqual(seen.filter(([c]) => String(c).includes('start-another')).map(([, b]) => b), ['nearest']);
    const n = seen.length;
    h.refresh();
    assert.equal(seen.length, n, 'drawn again: no second scroll');
    free = false;
    h.refresh();
    free = true;
    h.refresh();
    assert.equal(seen.filter(([c]) => String(c).includes('start-another')).length, 2, 'it comes again after it went');
  } finally {
    delete proto.scrollIntoView;
  }
});

test('a slip with no way button (a declined card) and the button together: the button is brought into view too', () => {
  const { container } = createFakeDocument();
  const proto = Object.getPrototypeOf(container);
  const seen = [];
  proto.scrollIntoView = function () { seen.push(this.classes().join(' ')); };
  try {
    const t = { id: 'd2', cardId: SE.id, hand: 'friend', state: 'not_done', reason: null, cause: { code: 'declined' }, question: null, versions: [] };
    mountHands(container, { card: SE, task: t, ownerName: 'Sam', send: () => {}, newId: () => 'n1', matchMedia: () => ({ matches: true }), onStartAnother: () => {}, canStartAnother: () => true });
    assert.ok(container.querySelector('.hands-start-another'));
    assert.ok(seen.some((c) => c.includes('hands-start-another')), seen.join(' | '));
  } finally {
    delete proto.scrollIntoView;
  }
});
