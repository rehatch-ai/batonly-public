// A page that is still joining (C96, #1811): the owner's computer may be making its copy (20 to 60 s), so until
// JOINING_OFF_AFTER_MS the page says it is connecting, not that the agent is off. Dee's words, from the issue.
import test from 'node:test';
import assert from 'node:assert/strict';
import { startList } from '../page.mjs';
import { JOINING_OFF_AFTER_MS, LIST_RECORD, OFF_AFTER_MS } from '../settings.mjs';
import { createListState, screen, step } from '../list-model.mjs';
import { CARDS_MSG, OWNER_DEVICE, PAGE_RELAY, byClass, flush, hashOf, makeChannel, makeClock, makeStore, makeWin, one, payload, storeOpener } from './harness.mjs';

const CONNECTING = "Connecting to Sam's agent. This usually takes less than a minute. Then you can ask it for something, and the result comes back to this page.";
const OFF_NO_CARDS = "Sam's agent is off right now. This page keeps trying, so you can leave it open.";
const S = 1000;

function setUp({ hash = hashOf(payload()), records = {} } = {}) {
  const w = makeWin({ hash });
  const store = makeStore(records);
  const channel = makeChannel();
  const clock = makeClock();
  const start = () => startList({
    root: w.root, win: w.win, pageRelay: PAGE_RELAY, openChannel: channel.open, onOpen() {}, onForget: async () => {},
    finishForget: async () => null, openStore: storeOpener(store, { exists: Object.keys(records).length > 0 }),
    now: clock.now, setTimer: clock.setTimer, clearTimer: clock.clearTimer,
  });
  return { ...w, store, channel, clock, start };
}
const sentence = (root) => one(root, 'page-sentence')?.textContent ?? null;
const title = (root) => one(root, 'page-title')?.textContent ?? null;
const rows = (root) => byClass(root, 'card-row-button').map((b) => b.textContent);
const buttons = (root) => root.all().filter((n) => n.tagName?.toLowerCase() === 'button').length;

test('the wait is 90 s for a joining page, and the 4 s of a page with cards is unchanged', () => {
  assert.equal(JOINING_OFF_AFTER_MS, 90_000);
  assert.equal(OFF_AFTER_MS, 4_000);
});

test('model: nothing back yet is "Connecting", with no button; past the wait it is the off sentence', () => {
  let s = createListState({ ownerName: 'Sam' });
  assert.deepEqual(screen(s), { kind: 'sentence', code: 'connecting', text: CONNECTING });
  s = step(s, { type: 'nothing_came_back' });
  assert.deepEqual(screen(s), { kind: 'sentence', code: 'agent_off', text: OFF_NO_CARDS });
  // The cards replace either one.
  assert.equal(screen(step(s, CARDS_MSG)).kind, 'list');
  assert.equal(screen(step(createListState({ ownerName: 'Sam' }), CARDS_MSG)).kind, 'list');
});

test('model: no name says "your friend" in both sentences', () => {
  const s = createListState({});
  assert.equal(screen(s).text, "Connecting to your friend's agent. This usually takes less than a minute. Then you can ask it for something, and the result comes back to this page.");
  assert.equal(screen(step(s, { type: 'nothing_came_back' })).text, "Your friend's agent is off right now. This page keeps trying, so you can leave it open.");
});

test('model: a friend with cards keeps the list with its first line, never the new sentences', () => {
  const kept = { cards: CARDS_MSG.cards, somethingElse: false };
  const s = step(createListState({ ownerName: 'Sam', kept }), { type: 'nothing_came_back' });
  const v = screen(s);
  assert.equal(v.kind, 'list');
  assert.equal(v.offLine, "Sam's agent is off right now.");
});

test('page, joining: "Connecting" at 0 s and 89 s, the off sentence at 91 s; no button, no Terms', async () => {
  const t = setUp();
  const h = await t.start();
  assert.equal(sentence(t.root), CONNECTING);
  assert.equal(buttons(t.root), 0);
  assert.equal(t.root.all().some((n) => n.tagName === 'A'), false);
  t.clock.advance(OFF_AFTER_MS);
  assert.equal(sentence(t.root), CONNECTING, 'not off at 4 s');
  t.clock.advance(85 * S);
  assert.equal(sentence(t.root), CONNECTING, 'not off at 89 s');
  t.clock.advance(2 * S);
  assert.equal(sentence(t.root), OFF_NO_CARDS, 'off at 91 s');
  assert.equal(buttons(t.root), 0);
  h.stop();
});

test('page, joining: the cards replace the line by themselves, before and after the 90 s', async () => {
  for (const at of [30 * S, 120 * S]) {
    const t = setUp();
    const h = await t.start();
    t.clock.advance(at);
    t.channel.emit({ type: 'presence', reachable: true, sharingOn: true, ownerName: 'Sam' });
    t.channel.emit(CARDS_MSG);
    assert.equal(sentence(t.root), null, `${at / S} s: the line is gone`);
    assert.equal(rows(t.root).length, 3, `${at / S} s: the cards show`);
    t.clock.advance(JOINING_OFF_AFTER_MS);
    assert.equal(one(t.root, 'off-line').textContent, '', 'the agent is on');
    h.stop();
  }
});

test('page, joining: a decline or an expired or used link shows its own sentence at once, not after 90 s', async () => {
  const cases = [
    ['invite.agent_busy', "Sam's agent is lent to someone else right now."],
    ['invite.link_expired', 'This link has run out'],
    ['invite.link_used', 'This link no longer works'],
    ['invite.used_up', 'This link no longer works'],
  ];
  for (const [code, words] of cases) {
    const t = setUp();
    const h = await t.start();
    t.clock.advance(5 * S);
    assert.equal(sentence(t.root), CONNECTING);
    t.channel.emit({ type: 'refused', code });
    await flush();
    assert.ok((title(t.root) ?? '').concat(' ', sentence(t.root) ?? '').includes(words), `${code}: ${title(t.root)} | ${sentence(t.root)}`);
    assert.notEqual(sentence(t.root), CONNECTING);
    h.stop();
  }
});

test('page, joining: the owner answers "off" itself before 90 s: the off sentence at once', async () => {
  const t = setUp();
  const h = await t.start();
  t.channel.emit({ type: 'presence', reachable: false, sharingOn: false, ownerName: 'Sam' });
  assert.equal(sentence(t.root), OFF_NO_CARDS);
  t.channel.emit({ type: 'presence', reachable: true, sharingOn: true, ownerName: 'Sam' });
  t.channel.emit(CARDS_MSG);
  assert.equal(rows(t.root).length, 3);
  h.stop();
});

test('page, paired (cards kept): the line is the list\'s own at 4 s, never "Connecting"', async () => {
  const kept = { ownerDevice: OWNER_DEVICE, ownerName: 'Sam', relayUrl: 'wss://relay.batonly.ai/v1/ws', cards: CARDS_MSG.cards, somethingElse: false };
  const t = setUp({ hash: '', records: { [LIST_RECORD.kept]: kept } });
  const h = await t.start();
  assert.equal(sentence(t.root), null, 'no "Connecting" on a list');
  assert.equal(one(t.root, 'off-line').textContent, '');
  t.clock.advance(OFF_AFTER_MS - 1);
  assert.equal(one(t.root, 'off-line').textContent, '', 'not at 3.9 s');
  t.clock.advance(1);
  assert.equal(one(t.root, 'off-line').textContent, "Sam's agent is off right now.", 'at 4 s');
  assert.equal(rows(t.root).length, 2);
  h.stop();
});
