// "Your cards" at the top of the list (C39, #1440; Dee, 15 Dec): one row per card with the agent, with the owner or in
// the friend's hand, with the holder's glove, the card's name and where it is; the question over the cards to pick
// becomes "What else can it do for you?"; a card that came back stays 30 days, with the line about pieces.
import test from 'node:test';
import assert from 'node:assert/strict';
import { createListState, mineRows, screen, step } from '../list-model.mjs';
import { mountList } from '../list-view.mjs';
import { startList } from '../page.mjs';
import { LIST_RECORD, MINUTE_MS } from '../settings.mjs';
import { CARDS_MSG, OWNER_DEVICE, PAGE_RELAY, byClass, flush, makeChannel, makeClock, makeStore, makeWin, one, storeOpener } from './harness.mjs';
import { makeDocument } from '../../key/test/fake-dom.mjs';

const NOW = new Date(2026, 11, 15, 16, 30).getTime(); // local time, so the calendar day is the page's
const iso = (ms) => new Date(ms).toISOString();
const MIN = 60_000;
const HOUR = 60 * MIN;
const DAY = 24 * HOUR;
const clock = { now: NOW, h24: true };
const T = (cardId, state, sinceMs, more = {}) => ({ id: `t-${cardId}`, cardId, state, since: sinceMs === null ? null : iso(sinceMs), versions: [], ...more });
const listed = (ownerName = 'Sam') => step(createListState({ ownerName }), { ...CARDS_MSG, ownerName });
const at1420 = new Date(2026, 11, 15, 14, 20).getTime();

test('each place a card can be, in Dee\'s words, with and without the owner\'s name', () => {
  const cases = [
    [T('trip-plan', 'working', at1420, { hand: 'agent' }), "With Sam's agent · since 14:20", "With your friend's agent · since 14:20", 'agent'],
    [T('trip-plan', 'awaiting_owner', at1420, { hand: 'owner' }), 'With Sam · since 14:20', 'With your friend · since 14:20', 'owner'],
    [T('trip-plan', 'waiting', at1420, { hand: 'friend' }), 'Still with you', 'Still with you', 'friend'],
    [T('trip-plan', 'question', NOW - 2 * HOUR, { hand: 'friend' }), 'Back with you: one question · 2 hours ago', 'Back with you: one question · 2 hours ago', 'friend'],
    [T('trip-plan', 'done', NOW - 2 * HOUR, { hand: 'friend' }), 'Back with you · 2 hours ago', 'Back with you · 2 hours ago', 'friend'],
    [T('trip-plan', 'not_done', NOW - 2 * HOUR, { hand: 'friend' }), 'Back with you: not done · 2 hours ago', 'Back with you: not done · 2 hours ago', 'friend'],
    // Declined is a not-done card like any other (Dee, design record 3.3).
    [T('trip-plan', 'not_done', NOW - 2 * HOUR, { hand: 'friend', cause: { code: 'declined' } }), 'Back with you: not done · 2 hours ago', 'Back with you: not done · 2 hours ago', 'friend'],
  ];
  for (const [task, named, bare, side] of cases) {
    const a = mineRows(step(listed('Sam'), { type: 'task', task }), clock);
    assert.deepEqual(a.map((r) => [r.title, r.where, r.side]), [['Plan a trip', named, side]], task.state);
    const b = mineRows(step(listed(null), { type: 'task', task }), clock);
    assert.equal(b[0].where, bare, `${task.state}, no name`);
  }
});

test('with "Your cards" showing, the question reads "What else can it do for you?"; without, as before', () => {
  const none = screen(listed(), clock);
  assert.equal(none.yourCards, '');
  assert.deepEqual(none.mine, []);
  assert.equal(none.question, 'What can it do for you?');
  const some = screen(step(listed(), { type: 'task', task: T('trip-plan', 'working', at1420) }), clock);
  assert.equal(some.yourCards, 'Your cards');
  assert.equal(some.question, 'What else can it do for you?');
  assert.equal(some.piecesLine, '', 'no piece back yet');
});

test('a card back with its piece: the line about pieces; it stays 30 days, then goes', () => {
  const back = (ms) => screen(step(listed(), { type: 'task', task: T('trip-plan', 'done', ms) }), clock);
  const s = back(NOW - 29 * DAY);
  assert.equal(s.mine.length, 1);
  assert.equal(s.mine[0].where, 'Back with you · 29 days ago');
  assert.equal(s.piecesLine, 'Pieces stay here for 30 days. Save one to keep it longer.');
  assert.equal(back(NOW - 31 * DAY).mine.length, 0);
  assert.equal(back(NOW - 31 * DAY).question, 'What can it do for you?');
});

test('a card taken back, an unknown state, or a card the list no longer offers has no row; newest first', () => {
  let s = listed();
  s = step(s, { type: 'tasks', tasks: [
    T('trip-plan', 'taken_back', NOW - HOUR, { hand: 'friend' }),
    T('gone-card', 'working', NOW - HOUR),
    T('summarise', 'odd', NOW - HOUR, { hand: 'friend' }),
  ] });
  assert.deepEqual(mineRows(s, clock), []);
  s = step(s, { type: 'tasks', tasks: [T('trip-plan', 'done', NOW - 3 * HOUR), T('summarise', 'working', NOW - HOUR)] });
  assert.deepEqual(mineRows(s, clock).map((r) => r.cardId), ['summarise', 'trip-plan']);
  // "Something else" passed: its row carries the list's own name for it.
  s = step(s, { type: 'task', task: T('something-else', 'working', NOW) });
  assert.equal(mineRows(s, clock)[0].title, 'Something else');
});

test('a card passed again keeps its finished piece beside the newer unfinished pass; a pass taken back leaves the earlier piece showing', () => {
  let s = listed();
  s = step(s, { type: 'tasks', tasks: [T('trip-plan', 'done', NOW - 3 * HOUR, { id: 'p1' }), T('trip-plan', 'working', NOW - HOUR, { id: 'p2' })] });
  assert.deepEqual(mineRows(s, clock).map((r) => [r.id, r.state]), [['p2', 'working'], ['p1', 'done']]);
  s = step(s, { type: 'task', task: T('trip-plan', 'taken_back', NOW - 30 * MIN, { id: 'p2', hand: 'friend' }) });
  assert.deepEqual(mineRows(s, clock).map((r) => [r.id, r.state]), [['p1', 'done']]);
  assert.equal(screen(s, clock).piecesLine, 'Pieces stay here for 30 days. Save one to keep it longer.');
});

/** A glove stand-in that records what it was asked to draw. */
function gloves() {
  const made = [];
  const mount = (box, o) => {
    const el = box.ownerDocument.createElement('span');
    el.setAttribute('class', `glove-stub ${o.side}`);
    el.setAttribute('aria-hidden', 'true');
    box.append(el);
    const g = { o, destroyed: false, destroy() { g.destroyed = true; el.remove(); } };
    made.push(g);
    return g;
  };
  return { made, mount };
}

test('the view: the heading, a button per row with the holder\'s glove, the name and where; pressing opens that card', () => {
  const doc = makeDocument();
  const root = doc.createElement('main');
  doc.body.append(root);
  const opened = [];
  const g = gloves();
  const view = mountList(root, { onOpen: (c) => opened.push(c.id), mountGlove: g.mount });
  let s = step(listed(), { type: 'task', task: T('trip-plan', 'working', at1420) });
  view.draw(screen(s, clock), 'Sam');
  assert.equal(one(root, 'your-cards').hidden, false);
  assert.equal(one(root, 'your-cards-heading').textContent, 'Your cards');
  assert.equal(one(root, 'your-cards-heading').tagName.toLowerCase(), 'h2');
  const b = one(root, 'mine-row-button');
  assert.equal(b.getAttribute('type'), 'button');
  assert.equal(one(b, 'mine-title').textContent, 'Plan a trip');
  assert.equal(one(b, 'mine-where').textContent, "With Sam's agent · since 14:20");
  assert.deepEqual(g.made.map((x) => [x.o.side, x.o.ownerName, x.o.small]), [['agent', 'Sam', true]]);
  assert.equal(one(root, 'list-question').textContent, 'What else can it do for you?');
  // "Your cards" is above the cards to pick.
  const order = root.all().map((n) => n.getAttribute('class'));
  assert.ok(order.indexOf('your-cards') < order.indexOf('list-question'));
  b.focus();
  b.click();
  assert.deepEqual(opened, ['trip-plan']);

  // The card comes back: the same row, the focus kept, the glove now the friend's.
  s = step(s, { type: 'task', task: T('trip-plan', 'done', NOW - 12 * MIN) });
  view.draw(screen(s, clock), 'Sam');
  assert.equal(one(root, 'mine-row-button'), b);
  assert.equal(doc.activeElement, b);
  assert.equal(one(b, 'mine-where').textContent, 'Back with you · 12 minutes ago');
  assert.equal(g.made[0].destroyed, true);
  assert.equal(g.made.at(-1).o.side, 'friend');
  assert.equal(one(root, 'pieces-line').textContent, 'Pieces stay here for 30 days. Save one to keep it longer.');

  // None left: the section hides and the question is as before.
  view.draw(screen(step(s, { type: 'tasks', tasks: [] }), clock), 'Sam');
  assert.equal(one(root, 'your-cards').hidden, true);
  assert.equal(byClass(root, 'mine-row-button').length, 0);
  assert.equal(one(root, 'list-question').textContent, 'What can it do for you?');
});

test('the page: "Your cards" from what the channel says (the real glove), drawn again each minute while it shows', async () => {
  const w = makeWin({ hash: '' });
  const kept = { ownerDevice: OWNER_DEVICE, ownerName: 'Sam', relayUrl: 'wss://relay.batonly.ai/v1/ws', cards: CARDS_MSG.cards, somethingElse: true };
  const store = makeStore({ [LIST_RECORD.kept]: kept });
  const channel = makeChannel();
  const c = makeClock(NOW);
  const h = await startList({
    root: w.root, win: w.win, pageRelay: PAGE_RELAY, openChannel: channel.open, onOpen() {}, finishForget: async () => null,
    openStore: storeOpener(store), now: c.now, setTimer: c.setTimer, clearTimer: c.clearTimer,
  });
  channel.emit({ type: 'tasks', tasks: [T('trip-plan', 'done', NOW - 59 * MIN)] });
  await flush();
  assert.equal(one(w.root, 'mine-where').textContent, 'Back with you · 59 minutes ago');
  c.advance(MINUTE_MS);
  assert.equal(one(w.root, 'mine-where').textContent, 'Back with you · 1 hour ago');
  h.stop();
  assert.equal(c.pending(), 0, 'no timer left once stopped');
  assert.equal(one(w.root, 'glove')?.getAttribute('aria-hidden'), 'true', 'the real glove, hidden from screen readers');
});

test('the view: a focused row keeps its focus when the rows change order', () => {
  const doc = makeDocument();
  const root = doc.createElement('main');
  doc.body.append(root);
  const view = mountList(root, { onOpen: () => {}, mountGlove: gloves().mount });
  let s = step(listed(), { type: 'tasks', tasks: [T('trip-plan', 'working', NOW - HOUR), T('summarise', 'working', NOW - 2 * HOUR)] });
  view.draw(screen(s, clock), 'Sam');
  const [first, second] = byClass(root, 'mine-row-button');
  assert.equal(first.getAttribute('data-card'), 'trip-plan');
  second.focus();
  // "summarise" comes back now: it moves to the top, and keeps the focus.
  s = step(s, { type: 'task', task: T('summarise', 'done', NOW) });
  view.draw(screen(s, clock), 'Sam');
  assert.deepEqual(byClass(root, 'mine-row-button').map((b) => b.getAttribute('data-card')), ['summarise', 'trip-plan']);
  assert.equal(doc.activeElement, second);
});
