// The page's start (shell.mjs, C67 part two) on fakes: the list on the channel the real one stands for, what a
// reload asks for, a row opening the table with what the page knows, the table's updates, and the way back.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { startList } from '../../list/page.mjs';
import { CARDS_MSG, ON, PAGE_RELAY, byClass, flush, hashOf, makeChannel, makeClock, makeStore, makeWin, payload, storeOpener } from '../../list/test/harness.mjs';
import { startPage } from '../../shell.mjs';

function setUp() {
  const w = makeWin({ hash: hashOf(payload()) });
  const store = makeStore();
  const channel = makeChannel();
  const clock = makeClock();
  const madeWith = [];
  const forgets = [];
  const tables = [];
  const channels = (opts) => {
    madeWith.push(opts);
    return (args) => {
      const c = channel.open(args);
      return { ...c, forget: async (f) => { forgets.push(f); } };
    };
  };
  const table = (root, args) => {
    const view = { received: [], updates: [], destroyed: false };
    tables.push({ root, args, view });
    return {
      receive: (m) => view.received.push(m),
      update: (t) => view.updates.push(t),
      destroy: () => { view.destroyed = true; },
    };
  };
  const start = () => startPage({
    root: w.root, win: w.win, pageRelay: PAGE_RELAY, loadCore: async () => ({}), kind: 'mac', connect: () => ({}),
    openStore: storeOpener(store), now: clock.now, newId: () => 'id-1', channels, table,
    list: (a) => startList({ ...a, setTimer: clock.setTimer, clearTimer: clock.clearTimer, finishForget: async () => null }),
  });
  return { w, store, channel, madeWith, forgets, tables, start };
}

test('the page asks where its cards\' tasks are before anything else, on the channel the list opens', async () => {
  const s = setUp();
  const page = await s.start();
  await flush();
  assert.equal(s.madeWith.length, 1);
  assert.equal(s.madeWith[0].pageRelay, PAGE_RELAY);
  assert.equal(s.madeWith[0].kind, 'mac');
  assert.equal(s.channel.opened.length, 1);
  assert.deepEqual(s.channel.sent[0], { type: 'list_tasks' });
  page.stop();
});

test('a row opens the table with the card, its latest task, the owner\'s name and the pause; back closes it', async () => {
  const s = setUp();
  const page = await s.start();
  await flush();
  s.channel.emit(ON);
  s.channel.emit(CARDS_MSG);
  const task = { id: 't1', cardId: 'trip-plan', state: 'working' };
  s.channel.emit({ type: 'tasks', tasks: [task] });
  await flush();
  const rows = byClass(s.w.root, 'card-row-button');
  assert.ok(rows.length >= 1);
  rows[0].click();
  await flush();
  assert.equal(s.tables.length, 1);
  const { args, view, root } = s.tables[0];
  assert.equal(args.card.id, 'trip-plan');
  assert.deepEqual(args.task, task);
  assert.equal(args.ownerName, 'Sam');
  assert.equal(args.paused, false);
  assert.equal(args.fileRules.maxBytes, 16 * 1024);
  assert.equal(args.fileRules.anyType, false);
  assert.equal(root.hidden, false);

  // What the channel says goes to the table, and a reload's answer updates the open card.
  const later = { ...task, state: 'done' };
  s.channel.emit({ type: 'tasks', tasks: [later] });
  assert.deepEqual(view.updates.at(-1), later);
  assert.equal(view.received.at(-1).type, 'tasks');
  args.send({ type: 'pass_card', id: 'x' });
  assert.deepEqual(s.channel.sent.at(-1), { type: 'pass_card', id: 'x' });

  // A second press while the table is open opens nothing more.
  rows[0].click();
  await flush();
  assert.equal(s.tables.length, 1);

  args.onBack();
  assert.equal(view.destroyed, true);
  assert.equal(root.hidden, true);
  page.stop();
});

test('#1791: "‹ All cards" and back keeps every word: each table this page opens gets the same drafts', async () => {
  const s = setUp();
  const page = await s.start();
  await flush();
  s.channel.emit(ON);
  s.channel.emit(CARDS_MSG);
  await flush();
  byClass(s.w.root, 'card-row-button')[0].click();
  await flush();
  const first = s.tables[0].args;
  assert.ok(first.drafts && first.pieceDrafts, 'the page hands its drafts to the table');
  first.drafts.get(first.card).text = 'two days in Porto'; // what the friend typed
  first.onBack();
  byClass(s.w.root, 'card-row-button')[0].click();
  await flush();
  const second = s.tables[1].args;
  assert.equal(second.drafts, first.drafts);
  assert.equal(second.pieceDrafts, first.pieceDrafts);
  assert.equal(second.drafts.get(second.card).text, 'two days in Porto');
  page.stop();
});

test('two quick presses before the table is made open one table', async () => {
  const s = setUp();
  const page = await s.start();
  await flush();
  s.channel.emit(ON);
  s.channel.emit(CARDS_MSG);
  await flush();
  const row = byClass(s.w.root, 'card-row-button')[0];
  row.click();
  row.click();
  await flush();
  await flush();
  assert.equal(s.tables.length, 1);
  page.stop();
});

test('another tab forgets this browser while a card is open: the table goes and the list\'s screen shows', async () => {
  const s = setUp();
  const page = await s.start();
  await flush();
  s.channel.emit(ON);
  s.channel.emit(CARDS_MSG);
  await flush();
  byClass(s.w.root, 'card-row-button')[0].click();
  await flush();
  const { view, root } = s.tables[0];
  s.store.goneNow();
  await flush();
  assert.equal(s.channel.stopped, true);
  assert.equal(view.destroyed, true);
  assert.equal(root.hidden, true);
  assert.equal(root.parentNode.childNodes[0].hidden, false, 'the list\'s root shows its screen');
  // Nothing opens after the end.
  const row = byClass(s.w.root, 'card-row-button')[0];
  row?.click();
  await flush();
  assert.equal(s.tables.length, 1);
  page.stop();
});

test('the page stopped while a card was being opened: no table is made after the stop', async () => {
  const s = setUp();
  const page = await s.start();
  await flush();
  s.channel.emit(ON);
  s.channel.emit(CARDS_MSG);
  await flush();
  byClass(s.w.root, 'card-row-button')[0].click();
  page.stop();
  await flush();
  await flush();
  assert.equal(s.tables.length, 0);
});

// C39: if exactly one card is in the friend's hand when the link is opened, the page opens on that card.
const task = (cardId, state, hand) => ({ id: `t-${cardId}`, cardId, state, hand, since: new Date().toISOString(), versions: [] });

test('exactly one card in the friend\'s hand at the start: the page opens on it, once', async () => {
  const s = setUp();
  const page = await s.start();
  await flush();
  s.channel.emit(ON);
  s.channel.emit(CARDS_MSG);
  s.channel.emit({ type: 'tasks', tasks: [task('trip-plan', 'done', 'friend'), task('summarise', 'working', 'agent')] });
  await flush();
  assert.equal(s.tables.length, 1);
  assert.equal(s.tables[0].args.card.id, 'trip-plan');
  // Back to the list, and the owner's answer comes: it does not open again.
  s.tables[0].args.onBack();
  s.channel.emit({ type: 'tasks', tasks: [task('trip-plan', 'done', 'friend')] });
  await flush();
  assert.equal(s.tables.length, 1);
  page.stop();
});

test('none, or two, in the friend\'s hand at the start: the list stays', async () => {
  for (const tasks of [[], [task('trip-plan', 'working', 'agent')], [task('trip-plan', 'done', 'friend'), task('summarise', 'question', 'friend')]]) {
    const s = setUp();
    const page = await s.start();
    await flush();
    s.channel.emit(CARDS_MSG);
    s.channel.emit({ type: 'tasks', tasks });
    await flush();
    assert.equal(s.tables.length, 0, JSON.stringify(tasks.map((t) => t.state)));
    page.stop();
  }
});

test('where the cards are known before the list: it opens when the list comes', async () => {
  const s = setUp();
  const page = await s.start();
  await flush();
  s.channel.emit({ type: 'tasks', tasks: [task('summarise', 'question', 'friend')] });
  await flush();
  assert.equal(s.tables.length, 0, 'no list yet');
  s.channel.emit(CARDS_MSG);
  await flush();
  assert.equal(s.tables.length, 1);
  assert.equal(s.tables[0].args.card.id, 'summarise');
  page.stop();
});

test('this browser\'s copy is behind: the card that came back while the page was closed opens on the owner\'s answer', async () => {
  const s = setUp();
  const page = await s.start();
  await flush();
  s.channel.emit(CARDS_MSG);
  // This browser last saw the card with the agent; the owner's computer says it is back.
  s.channel.emit({ type: 'tasks', tasks: [task('trip-plan', 'working', 'agent')], local: true });
  await flush();
  assert.equal(s.tables.length, 0);
  s.channel.emit({ type: 'tasks', tasks: [task('trip-plan', 'done', 'friend')] });
  await flush();
  assert.equal(s.tables.length, 1);
  assert.equal(s.tables[0].args.card.id, 'trip-plan');
  page.stop();
});

test('this browser\'s copy has one card back: it opens at once, and the owner\'s answer does not open it again', async () => {
  const s = setUp();
  const page = await s.start();
  await flush();
  s.channel.emit(CARDS_MSG);
  s.channel.emit({ type: 'tasks', tasks: [task('trip-plan', 'done', 'friend')], local: true });
  await flush();
  assert.equal(s.tables.length, 1);
  s.tables[0].args.onBack();
  s.channel.emit({ type: 'tasks', tasks: [task('summarise', 'question', 'friend')] });
  await flush();
  assert.equal(s.tables.length, 1);
  page.stop();
});

// C39: on Safari, the first piece says once that Safari clears the page after a week (hands/forgets.mjs).
const SAFARI = 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Mobile/15E148 Safari/604.1';
const CHROME_IOS = 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/131.0.6778.73 Mobile/15E148 Safari/604.1';

async function openRow(s) {
  byClass(s.w.root, 'card-row-button')[0].click();
  await flush();
  return s.tables.at(-1);
}

test('Safari: the first table is asked to tell; once told it is kept, and no later table or page start tells again', async () => {
  const s = setUp();
  s.w.win.navigator = { userAgent: SAFARI };
  const page = await s.start();
  await flush();
  s.channel.emit(ON);
  s.channel.emit(CARDS_MSG);
  await flush();
  let t = await openRow(s);
  assert.equal(t.args.tellForgets, true);
  // Back before a piece showed: not told, so the next table is still asked.
  t.args.onBack();
  t = await openRow(s);
  assert.equal(t.args.tellForgets, true);
  t.args.onForgetsTold();
  await flush();
  assert.deepEqual(s.store.data.get('forgets-told'), { told: true });
  t.args.onBack();
  t = await openRow(s);
  assert.equal(t.args.tellForgets, false);
  page.stop();

  // The next page start reads that it was told.
  const again = setUp();
  again.w.win.navigator = { userAgent: SAFARI };
  again.store.data.set('forgets-told', { told: true });
  const page2 = await again.start();
  await flush();
  again.channel.emit(ON);
  again.channel.emit(CARDS_MSG);
  await flush();
  assert.equal((await openRow(again)).args.tellForgets, false);
  page2.stop();
});

test('not Safari (Chrome on iPhone, or no navigator): no table is asked to tell', async () => {
  for (const nav of [{ userAgent: CHROME_IOS }, undefined]) {
    const s = setUp();
    s.w.win.navigator = nav;
    const page = await s.start();
    await flush();
    s.channel.emit(ON);
    s.channel.emit(CARDS_MSG);
    await flush();
    assert.equal((await openRow(s)).args.tellForgets, false);
    assert.equal(s.store.data.has('forgets-told'), false);
    page.stop();
  }
});

test('a card that comes back while the tab is hidden shows the tab title; the page stopping puts the title back (C43)', async () => {
  const s = setUp();
  s.w.doc.title = 'Batonly';
  const page = await startPage({
    root: s.w.root, win: s.w.win, pageRelay: PAGE_RELAY, loadCore: async () => ({}), kind: 'mac', connect: () => ({}),
    openStore: storeOpener(s.store), newId: () => 'id-1', tabTitle: 'back',
    channels: () => (args) => s.channel.open(args), table: () => ({ receive() {}, update() {}, destroy() {} }),
    list: (a) => startList({ ...a, now: makeClock().now, setTimer: makeClock().setTimer, clearTimer: makeClock().clearTimer, finishForget: async () => null }),
  });
  await flush();
  s.w.doc.visibilityState = 'hidden';
  s.channel.emit({ type: 'task', task: { id: 't1', cardId: 'trip-plan', state: 'working' } });
  assert.equal(s.w.doc.title, 'Batonly');
  s.channel.emit({ type: 'task', task: { id: 't1', cardId: 'trip-plan', state: 'done' } });
  assert.equal(s.w.doc.title, 'back');
  page.stop();
  assert.equal(s.w.doc.title, 'Batonly');
});
