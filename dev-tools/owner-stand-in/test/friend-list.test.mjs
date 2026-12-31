// BATONLY-DEV-ONLY-STAND-IN: development and test tool; never part of a released page or app.
//
// The friend's page list of cards (C33, #1434) against this stand-in: the page's own start (apps/friend-page/src/list
// page.mjs) with the stand-in's engine as the owner channel, no network. This test lives here, not under the page,
// because nothing outside this folder may name the stand-in (scripts/ci/check-stand-in-stays-out.sh).
import test from 'node:test';
import assert from 'node:assert/strict';
import { createStandIn } from '../engine.mjs';
import { startList } from '../../../apps/friend-page/src/list/page.mjs';
import { OFF_AFTER_MS } from '../../../apps/friend-page/src/list/settings.mjs';
import { NOW, PAGE_RELAY, byClass, flush, hashOf, makeClock, makeStore, makeWin, one, payload, storeOpener } from '../../../apps/friend-page/src/list/test/harness.mjs';

async function open({ ownerName = 'Sam', linkName = 'Sam', before } = {}) {
  const si = createStandIn({ stepMs: null, ownerName, now: () => NOW });
  before?.(si.control);
  const w = makeWin({ hash: hashOf(payload({ name: linkName ?? undefined })) });
  const clock = makeClock();
  const store = makeStore();
  const h = await startList({
    root: w.root,
    win: w.win,
    pageRelay: PAGE_RELAY,
    openChannel: () => ({ send: (m) => si.send(m), subscribe: (f) => si.subscribe(f), stop: () => {} }),
    finishForget: async () => null,
    openStore: storeOpener(store, { exists: false }),
    now: clock.now,
    setTimer: clock.setTimer,
    clearTimer: clock.clearTimer,
  });
  return { si, c: si.control, root: w.root, win: w.win, h, clock, store };
}

const rows = (root) => byClass(root, 'card-row-button').map((b) => b.textContent);
const sentence = (root) => one(root, 'page-sentence')?.textContent ?? null;
const title = (root) => one(root, 'page-title')?.textContent ?? null;

test('the link opens the list: the stand-in\'s cards, "Something else", the bottom line, a green dot', async () => {
  const t = await open();
  assert.equal(t.win.location.hash, '');
  assert.equal(one(t.root, 'agent-name').textContent, "Sam's agent");
  assert.equal(one(t.root, 'list-question').textContent, 'What can it do for you?');
  assert.deepEqual(rows(t.root), ['Plan a trip', 'Summarise a document', 'Draft a reply', 'Trip planner', 'Something else']);
  assert.equal(one(t.root, 'task-line').textContent, "Pick one. Sam's agent does it on Sam's computer, and the result comes back here. Sam and the AI company the agent uses can see what you send.");
  assert.equal(one(t.root, 'bottom-line-text').textContent, '');
  assert.equal(one(t.root, 'agent-dot').getAttribute('data-state'), 'on');
  t.c.setSomethingElse(false);
  assert.deepEqual(rows(t.root), ['Plan a trip', 'Summarise a document', 'Draft a reply', 'Trip planner']);
  t.h.stop();
});

test('computer off or sharing off at the first open: one sentence; the cards come by themselves', async () => {
  for (const off of ['setComputerOn', 'setSharingOn']) {
    const t = await open({ before: (c) => c[off](false) });
    assert.equal(sentence(t.root), "Sam's agent is off right now. This page keeps trying, so you can leave it open.");
    t.c[off](true);
    assert.equal(rows(t.root).length, 5);
    t.h.stop();
  }
});

test('the agent goes off while the list shows: the list stays, the line at the top, the dot grey; back: both go', async () => {
  const t = await open();
  t.c.setComputerOn(false);
  assert.equal(one(t.root, 'off-line').textContent, "Sam's agent is off right now.");
  assert.equal(one(t.root, 'agent-dot').getAttribute('data-state'), 'off');
  assert.equal(rows(t.root).length, 5);
  t.c.setComputerOn(true);
  assert.equal(one(t.root, 'off-line').textContent, '');
  assert.equal(one(t.root, 'agent-dot').getAttribute('data-state'), 'on');
  t.c.setSharingOn(false);
  assert.equal(one(t.root, 'off-line').textContent, "Sam's agent is off right now.");
  t.h.stop();
});

test('no owner name: "your friend" in every line, also when the link had one', async () => {
  const t = await open({ ownerName: null });
  assert.equal(one(t.root, 'agent-name').textContent, "Your friend's agent");
  assert.equal(one(t.root, 'task-line').textContent, "Pick one. Your friend's agent does it on your friend's computer, and the result comes back here. Your friend and the AI company the agent uses can see what you send.");
  assert.equal(one(t.root, 'bottom-line-text').textContent, '');
  t.c.setComputerOn(false);
  assert.equal(one(t.root, 'off-line').textContent, "Your friend's agent is off right now.");
  t.h.stop();
});

test('the link runs out while the agent stays off: the page stops waiting', async () => {
  const t = await open({ before: (c) => c.setComputerOn(false) });
  t.clock.advance(OFF_AFTER_MS);
  t.clock.advance(Date.parse(payload().expires_at) - NOW);
  assert.equal(title(t.root), 'This link has run out');
  assert.equal(sentence(t.root), 'Ask Sam for a new one.');
  t.c.setComputerOn(true);
  assert.equal(title(t.root), 'This link has run out');
  assert.equal(sentence(t.root), 'Ask Sam for a new one.');
  await flush();
  t.h.stop();
});
