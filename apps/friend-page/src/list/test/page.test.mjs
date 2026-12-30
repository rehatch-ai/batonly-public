// From the link to the list (C33): the order of a page start, what is stored, what leaves the address bar, what is
// sent, and every screen on the way.
import test from 'node:test';
import assert from 'node:assert/strict';
import { startList } from '../page.mjs';
import { CARDS_LATE_MS, JOINING_OFF_AFTER_MS, LIST_RECORD, OFF_AFTER_MS } from '../settings.mjs';
import { CARDS_MSG, NOW, OFF, ON, OWNER_DEVICE, PAGE_RELAY, SHARING_OFF, byClass, flush, hashOf, makeChannel, makeClock, makeStore, makeWin, one, payload, storeOpener } from './harness.mjs';

function setUp({ hash = hashOf(payload()), visible = true, prerendering = false, records = {}, exists = Object.keys(records).length > 0, forget = null, onForget } = {}) {
  const w = makeWin({ hash, visible, prerendering });
  const order = [];
  const store = makeStore(records, order);
  const openStore = storeOpener(store, { exists });
  const channel = makeChannel();
  const clock = makeClock();
  const origReplace = w.win.history.replaceState.bind(w.win.history);
  w.win.history.replaceState = (...a) => { order.push(['scrub']); origReplace(...a); };
  const start = () => startList({
    root: w.root,
    win: w.win,
    pageRelay: PAGE_RELAY,
    openChannel: (a) => { order.push(['channel']); return channel.open(a); },
    onOpen: () => {},
    onForget,
    finishForget: async () => { order.push(['finishForget']); return forget; },
    openStore,
    now: clock.now,
    setTimer: clock.setTimer,
    clearTimer: clock.clearTimer,
  });
  return { ...w, store, openStore, channel, clock, order, start };
}

const sentence = (root) => one(root, 'page-sentence')?.textContent ?? null;
/** A titled screen (C39): its title and its sentence, as one line. */
const titled = (root) => [one(root, 'page-title')?.textContent, sentence(root)].filter((x) => x != null).join(' | ');
const rows = (root) => byClass(root, 'card-row-button').map((b) => b.textContent);

test('a first open: finish any Forget, store the link, then take it out of the address bar, then say hello', async () => {
  const t = setUp();
  const h = await t.start();
  assert.equal(h.status, 'running');
  assert.deepEqual(t.order.map((x) => x[0]), ['finishForget', 'put', 'scrub', 'channel']);
  assert.equal(t.order[1][1], LIST_RECORD.link);
  const kept = t.store.data.get(LIST_RECORD.link);
  assert.equal(kept.secret, payload().secret);
  assert.equal(kept.device_id, OWNER_DEVICE);
  assert.equal('features' in kept, false);
  assert.equal(t.win.location.hash, '');
  assert.deepEqual(t.openStore.calls, [{}, { create: true }]);
  assert.deepEqual(t.channel.sent, [{ type: 'hello' }]);
  assert.equal(t.channel.opened[0].link.secret, payload().secret);
  assert.equal(t.channel.opened[0].relayUrl, 'wss://relay.batonly.ai/v1/ws');
  assert.equal(sentence(t.root), "Connecting to Sam's agent. This usually takes less than a minute. Then you can ask it for something, and the result comes back to this page.", 'the joining line before anything is known');
  t.channel.emit(ON);
  t.channel.emit(CARDS_MSG);
  assert.deepEqual(rows(t.root), ['Plan a trip', 'Summarise a document', 'Something else']);
  assert.equal(one(t.root, 'agent-dot').getAttribute('data-state'), 'on');
  await flush();
  const list = t.store.data.get(LIST_RECORD.kept);
  assert.equal(list.ownerDevice, OWNER_DEVICE);
  assert.equal(list.ownerName, 'Sam');
  assert.equal(list.relayUrl, 'wss://relay.batonly.ai/v1/ws');
  assert.equal(list.cards.length, 2);
  h.stop();
});

test('N14: a hidden or prerendered page (a link preview, a mail scanner) stores nothing, sends nothing', async () => {
  const t = setUp({ visible: false, prerendering: true });
  let done = false;
  const p = t.start().then((h) => { done = true; return h; });
  await flush();
  await flush();
  assert.equal(done, false);
  assert.deepEqual(t.order.map((x) => x[0]), ['finishForget']);
  assert.equal(t.channel.opened.length, 0);
  assert.equal(t.store.data.size, 0);
  assert.deepEqual(t.openStore.calls, []);
  t.doc.visibilityState = 'visible';
  t.doc.fire('visibilitychange');
  await flush();
  assert.equal(t.channel.opened.length, 0, 'still prerendered');
  t.doc.prerendering = false;
  t.doc.fire('prerenderingchange');
  const h = await p;
  assert.equal(h.status, 'running');
  assert.deepEqual(t.channel.sent, [{ type: 'hello' }]);
  h.stop();
});

test('agent off at the first open: nothing back in time reads the one sentence; the list comes by itself', async () => {
  for (const off of [null, OFF, SHARING_OFF]) {
    const t = setUp();
    const h = await t.start();
    if (off) t.channel.emit(off);
    else t.clock.advance(JOINING_OFF_AFTER_MS);
    assert.equal(sentence(t.root), "Sam's agent is off right now. This page keeps trying, so you can leave it open.");
    assert.equal(t.root.all().some((n) => n.tagName === 'A'), false, 'no Terms on this screen');
    t.channel.emit(ON);
    t.channel.emit(CARDS_MSG);
    assert.equal(rows(t.root).length, 3);
    h.stop();
  }
});

test('nothing lent on this link (#861): the line, no button; the cards replace it if they come', async () => {
  const t = setUp();
  const h = await t.start();
  t.channel.emit(ON);
  t.channel.emit({ type: 'cards', cards: [], somethingElse: false, ownerName: 'Sam' });
  assert.equal(one(t.root, 'nothing-line').textContent, "Sam's agent offers nothing on this link. Ask Sam to switch something on and send you a new link.");
  assert.equal(one(t.root, 'nothing-yet').all().some((n) => n.tagName === 'BUTTON'), false, 'no button');
  t.channel.emit(CARDS_MSG);
  assert.equal(rows(t.root).length, 3);
  assert.equal(one(t.root, 'nothing-yet').hidden, true);
  h.stop();
});

test('what came cannot be read (#861, case 2): the sentence takes the focus; "Try again" asks again, keeps it, and waits afresh', async () => {
  const t = setUp();
  const h = await t.start();
  t.channel.emit(ON);
  t.clock.advance(5000);
  t.channel.emit({ type: 'unreadable', code: 'card_verify' });
  const text = "This page can't read what Sam's agent sent. Sam may need to update Batonly. Tell Sam, then try again.";
  assert.equal(sentence(t.root), text);
  assert.equal(t.doc.activeElement, one(t.root, 'page-sentence'), 'the focus is on the sentence');
  const button = byClass(t.root, 'page-button')[0];
  assert.equal(button.textContent, 'Try again');
  assert.equal(button.getAttribute('type'), 'button');
  const hellos = () => t.channel.sent.filter((m) => m.type === 'hello').length;
  const before = hellos();
  button.focus();
  button.click();
  assert.equal(hellos(), before + 1);
  // The sentence stays, with the focus on the button: never a blank page while it asks.
  assert.equal(sentence(t.root), text);
  assert.equal(t.doc.activeElement, button);
  t.clock.advance(CARDS_LATE_MS * 2);
  assert.equal(sentence(t.root), text);
  assert.equal(t.doc.activeElement, button, 'nothing redrew under the friend');
  // The list comes: it shows, and the focus goes to its first row.
  t.channel.emit(CARDS_MSG);
  assert.equal(rows(t.root).length, 3);
  assert.equal(t.doc.activeElement, byClass(t.root, 'card-row-button')[0]);
  h.stop();
});

test('the owner\'s computer answered and no list came (#861): CARDS_LATE_MS later the page says so, one wait at a time', async () => {
  const late = "This page can't read what Sam's agent sent. Sam may need to update Batonly. Tell Sam, then try again.";
  const t = setUp();
  const h = await t.start();
  t.channel.emit(ON);
  t.clock.advance(CARDS_LATE_MS - 1);
  assert.equal(sentence(t.root), "Connecting to Sam's agent. This usually takes less than a minute. Then you can ask it for something, and the result comes back to this page.");
  t.clock.advance(1);
  assert.equal(sentence(t.root), late);
  h.stop();
  // A list in time: nothing is said, then or later (the wait ended with the list).
  const u = setUp();
  const g = await u.start();
  u.channel.emit(ON);
  u.clock.advance(CARDS_LATE_MS - 1000);
  u.channel.emit(CARDS_MSG);
  u.clock.advance(CARDS_LATE_MS * 2);
  assert.equal(rows(u.root).length, 3);
  assert.equal(sentence(u.root), null);
  g.stop();
  // The agent goes off and comes back: the wait starts again from its return, not from the first answer.
  const v = setUp();
  const k = await v.start();
  v.channel.emit(ON);
  v.clock.advance(3000);
  v.channel.emit(OFF);
  v.clock.advance(2000);
  v.channel.emit(ON);
  v.clock.advance(CARDS_LATE_MS - 1);
  assert.notEqual(sentence(v.root), late, 'the first wait does not fire');
  v.clock.advance(1);
  assert.equal(sentence(v.root), late);
  k.stop();
});

test('the link runs out while the page waits: it stops waiting, says so, and the secret goes', async () => {
  const t = setUp();
  const h = await t.start();
  t.channel.emit(OFF);
  t.clock.advance(Date.parse(payload().expires_at) - NOW);
  assert.equal(titled(t.root), 'This link has run out | Ask Sam for a new one.');
  assert.equal(t.channel.stopped, true);
  await flush();
  assert.equal(t.store.data.has(LIST_RECORD.link), false);
  t.channel.emit(CARDS_MSG);
  assert.equal(titled(t.root), 'This link has run out | Ask Sam for a new one.', 'nothing after the stop');
  assert.equal(t.clock.pending(), 0);
  h.stop();
});

test('the link already run out when opened: the sentence; nothing stored, nothing sent; the link leaves the address bar', async () => {
  const t = setUp({ hash: hashOf(payload({ expires_at: '2026-12-15T11:59:59Z', name: undefined })) });
  const h = await t.start();
  assert.equal(h.status, 'ended');
  assert.equal(titled(t.root), 'This link has run out | Ask your friend for a new one.');
  assert.equal(t.channel.opened.length, 0);
  assert.equal(t.store.data.size, 0);
  assert.equal(t.win.location.hash, '');
});

test('a link for another relay: the app-only sentence; nothing stored, dialled or sent', async () => {
  const t = setUp({ hash: hashOf(payload({ relay: 'wss://relay.example.org/v1/ws' })) });
  const h = await t.start();
  assert.equal(h.status, 'ended');
  assert.equal(sentence(t.root), 'This link only works in the Batonly app. Ask Sam how to get it.');
  assert.equal(t.channel.opened.length, 0);
  assert.equal(t.store.data.size, 0);
  assert.equal(t.win.location.hash, '');
});

test('a friend coming back by the same link: the kept list at once; the secret is not stored or used again', async () => {
  const kept = { ownerDevice: OWNER_DEVICE, ownerName: 'Sam', relayUrl: 'wss://relay.batonly.ai/v1/ws', cards: CARDS_MSG.cards, somethingElse: true };
  const t = setUp({ records: { [LIST_RECORD.kept]: kept } });
  const h = await t.start();
  assert.deepEqual(rows(t.root), ['Plan a trip', 'Summarise a document', 'Something else']);
  assert.equal(one(t.root, 'agent-dot').hidden, true, 'no dot until the page knows');
  assert.equal(t.store.data.has(LIST_RECORD.link), false);
  assert.equal(t.win.location.hash, '');
  assert.equal(t.channel.opened[0].link, null);
  assert.equal(t.channel.opened[0].relayUrl, 'wss://relay.batonly.ai/v1/ws');
  t.channel.emit(OFF);
  assert.equal(one(t.root, 'off-line').textContent, "Sam's agent is off right now.");
  assert.equal(rows(t.root).length, 3, 'the list as usual');
  h.stop();
});

test('coming back after the link ran out, or with no link at all: still the kept list', async () => {
  const kept = { ownerDevice: OWNER_DEVICE, ownerName: 'Sam', relayUrl: 'wss://relay.batonly.ai/v1/ws', cards: CARDS_MSG.cards, somethingElse: false };
  for (const hash of [hashOf(payload({ expires_at: '2026-12-01T00:00:00Z' })), '']) {
    const t = setUp({ hash, records: { [LIST_RECORD.kept]: kept } });
    const h = await t.start();
    assert.equal(h.status, 'running');
    assert.deepEqual(rows(t.root), ['Plan a trip', 'Summarise a document']);
    t.clock.advance(OFF_AFTER_MS);
    assert.equal(one(t.root, 'off-line').textContent, "Sam's agent is off right now.");
    assert.equal(one(t.root, 'agent-dot').getAttribute('data-state'), 'off');
    h.stop();
  }
});

test('a page closed while it waited: opened again with no link, it waits on the stored one', async () => {
  const stored = { ...payload(), expiresMs: Date.parse(payload().expires_at) };
  delete stored.features;
  delete stored.type;
  delete stored.versions;
  const t = setUp({ hash: '', records: { [LIST_RECORD.link]: stored } });
  const h = await t.start();
  assert.equal(h.status, 'running');
  assert.equal(t.channel.opened[0].link.device_id, OWNER_DEVICE);
  t.channel.emit(OFF);
  assert.equal(sentence(t.root), "Sam's agent is off right now. This page keeps trying, so you can leave it open.");
  h.stop();
  const late = setUp({ hash: '', records: { [LIST_RECORD.link]: { ...stored, expiresMs: NOW - 1 } } });
  const h2 = await late.start();
  assert.equal(h2.status, 'ended');
  assert.equal(titled(late.root), 'This link has run out | Ask Sam for a new one.');
  assert.equal(late.store.data.has(LIST_RECORD.link), false, 'the secret goes');
});

test('no link and nothing kept: no_link, and nothing is sent', async () => {
  const t = setUp({ hash: '' });
  const h = await t.start();
  assert.equal(h.status, 'no_link');
  assert.equal(t.channel.opened.length, 0);
});

test('a link the page cannot read, nothing kept: its title and sentence, no button, nothing sent', async () => {
  const BAD = "This link can't be opened | It is incomplete or too old. Ask your friend to send it again, or to copy a new one.";
  const cut = hashOf(payload()).slice(0, 40);
  for (const hash of ['#garbage!', cut, hashOf(payload({ v: 2 })), hashOf(payload({ expires_at: '2026-12-17T12:00:00Z' }))]) {
    const t = setUp({ hash });
    const h = await t.start();
    assert.equal(h.status, 'ended', hash);
    assert.equal(titled(t.root), BAD, hash);
    assert.equal(t.root.all().filter((n) => n.tagName?.toLowerCase() === 'button').length, 0, 'no button');
    assert.equal(t.channel.opened.length, 0);
    assert.equal(t.win.location.hash, '', 'whatever was in the fragment leaves the address bar');
  }
});

test('a Forget cut short is finished first: forgotten shows its one sentence; unfinished shows no list and sends nothing', async () => {
  const t = setUp({ forget: { forgotten: true, left: [] } });
  assert.equal((await t.start()).status, 'forgotten');
  assert.equal(one(t.root, 'forgotten').textContent, 'Your cards are gone from this browser. You can close this page.');
  assert.equal(t.channel.opened.length, 0);
  assert.deepEqual(t.openStore.calls, []);
  assert.equal(t.win.location.hash, '', 'the new link\'s secret leaves the address bar and the history entry');
  assert.deepEqual(t.log, [['replaceState', '/']]);
  const u = setUp({ forget: { forgotten: false, failed: ['indexeddb'] } });
  assert.equal((await u.start()).status, 'forget_unfinished');
  assert.equal(u.channel.opened.length, 0);
  assert.equal(byClass(u.root, 'card-row-button').length, 0);
  assert.equal(u.win.location.hash, '', 'the secret does not stay in the address bar');
});

test('"Forget this browser" on the list: once it went through, the page stops and sends nothing more', async () => {
  let forgot = 0;
  const t = setUp({ onForget: async () => { forgot++; } });
  const h = await t.start();
  t.channel.emit(CARDS_MSG);
  one(t.root, 'forget-link').click();
  one(t.root, 'forget-yes').click();
  await flush();
  assert.equal(forgot, 1);
  assert.equal(t.channel.stopped, true);
  assert.equal(one(t.root, 'forgotten').textContent, 'Your cards are gone from this browser. You can close this page.');
  t.channel.emit(OFF);
  assert.equal(byClass(t.root, 'card-row-button').length, 0, 'nothing drawn after');
  h.stop();
});

test('another tab forgot this browser: this tab stops and says so', async () => {
  const t = setUp();
  const h = await t.start();
  t.channel.emit(CARDS_MSG);
  t.store.goneNow();
  await flush();
  assert.equal(t.channel.stopped, true);
  assert.equal(one(t.root, 'forgotten').textContent, 'Your cards are gone from this browser. You can close this page.');
  h.stop();
});

test('no name in the link or from the owner: "your friend" everywhere on the list', async () => {
  const t = setUp({ hash: hashOf(payload({ name: undefined })) });
  const h = await t.start();
  t.clock.advance(JOINING_OFF_AFTER_MS);
  assert.equal(sentence(t.root), "Your friend's agent is off right now. This page keeps trying, so you can leave it open.");
  t.channel.emit({ ...CARDS_MSG, ownerName: null });
  t.channel.emit({ ...OFF, ownerName: null });
  assert.equal(one(t.root, 'agent-name').textContent, "Your friend's agent");
  assert.equal(one(t.root, 'off-line').textContent, "Your friend's agent is off right now.");
  assert.equal(one(t.root, 'bottom-line-text').textContent, '');
  assert.equal(one(t.root, 'task-line').textContent, "Pick one. Your friend's agent does it on your friend's computer, and the result comes back here. Your friend and the AI company the agent uses can see what you send.");
  h.stop();
});

test('a storage that refuses: the link still leaves the address bar, and the page goes on', async () => {
  const t = setUp();
  t.store.put = async () => { throw new Error('QuotaExceededError'); };
  const h = await t.start();
  assert.equal(t.win.location.hash, '');
  assert.equal(h.status, 'running');
  t.channel.emit(CARDS_MSG);
  await flush();
  assert.equal(rows(t.root).length, 3);
  h.stop();
});

test('a friend who is in keeps no secret past the link\'s time: at a start, and while the page runs', async () => {
  const kept = { ownerDevice: OWNER_DEVICE, ownerName: 'Sam', relayUrl: 'wss://relay.batonly.ai/v1/ws', cards: CARDS_MSG.cards, somethingElse: true };
  const stored = { v: 3, relay: payload().relay, device_id: OWNER_DEVICE, enc_pk: payload().enc_pk, secret: payload().secret, expires_at: payload().expires_at, expiresMs: Date.parse(payload().expires_at), name: 'Sam' };
  // At a start, past its time.
  const old = setUp({ hash: '', records: { [LIST_RECORD.kept]: kept, [LIST_RECORD.link]: { ...stored, expiresMs: NOW - 1 } } });
  const h1 = await old.start();
  assert.equal(old.store.data.has(LIST_RECORD.link), false);
  assert.equal(rows(old.root).length, 3);
  h1.stop();
  // While the page runs: the friend got in on it, then its time runs out; the list stays.
  const t = setUp();
  const h = await t.start();
  t.channel.emit(CARDS_MSG);
  await flush();
  assert.equal(t.store.data.has(LIST_RECORD.link), true);
  t.clock.advance(Date.parse(payload().expires_at) - NOW);
  await flush();
  assert.equal(t.store.data.has(LIST_RECORD.link), false);
  assert.equal(rows(t.root).length, 3);
  assert.equal(t.channel.stopped, false);
  h.stop();
});

test('anything that throws on the way still takes the link out of the address bar', async () => {
  const t = setUp();
  const start = () => startList({ root: t.root, win: t.win, pageRelay: 'not a relay', openChannel: () => { throw new Error('x'); }, finishForget: async () => null, openStore: t.openStore, now: t.clock.now, setTimer: t.clock.setTimer, clearTimer: t.clock.clearTimer });
  await assert.rejects(start());
  assert.equal(t.win.location.hash, '');
  const u = setUp();
  await assert.rejects(startList({ root: u.root, win: u.win, pageRelay: PAGE_RELAY, openChannel: () => { throw new Error('no channel'); }, finishForget: async () => null, openStore: u.openStore, now: u.clock.now, setTimer: u.clock.setTimer, clearTimer: u.clock.clearTimer }), /no channel/);
  assert.equal(u.win.location.hash, '');
  assert.equal(u.clock.pending(), 0, 'no timer left running');
});

// Every exit of a page start (startList and begin), each opened with a link in the address bar: none may leave the
// fragment (the link's secret) in the address bar or the history entry. A new exit path belongs in this table.
test('no exit of a page start leaves the link in the address bar', async () => {
  const kept = { ownerDevice: OWNER_DEVICE, ownerName: 'Sam', relayUrl: 'wss://relay.batonly.ai/v1/ws', cards: CARDS_MSG.cards, somethingElse: true };
  const stored = { v: 3, relay: payload().relay, device_id: OWNER_DEVICE, enc_pk: payload().enc_pk, secret: payload().secret, expires_at: payload().expires_at, expiresMs: Date.parse(payload().expires_at), name: 'Sam' };
  const LINK = hashOf(payload());
  const cases = [
    ['forgotten (a Forget cut short, then a new link)', { forget: { forgotten: true, left: [] } }, 'forgotten'],
    ['forget not finished', { forget: { forgotten: false, failed: ['indexeddb'] } }, 'forget_unfinished'],
    ['a link the page cannot read', { hash: '#garbage!' }, 'ended'],
    ['a six-word link (v 2)', { hash: hashOf(payload({ v: 2 })) }, 'ended'],
    ['a link claiming too long a life', { hash: hashOf(payload({ expires_at: '2026-12-17T12:00:00Z' })) }, 'ended'],
    ['a link run out', { hash: hashOf(payload({ expires_at: '2026-12-15T11:00:00Z' })) }, 'ended'],
    ['a link for another relay', { hash: hashOf(payload({ relay: 'wss://relay.example.org/v1/ws' })) }, 'ended'],
    ['a friend coming back', { records: { [LIST_RECORD.kept]: kept } }, 'running'],
    ['a friend coming back on a run-out link', { hash: hashOf(payload({ expires_at: '2026-12-01T00:00:00Z' })), records: { [LIST_RECORD.kept]: kept } }, 'running'],
    ['a first open', {}, 'running'],
    ['a first open, store refuses', { failPut: true }, 'running'],
    ['another owner\'s list kept, a new link', { records: { [LIST_RECORD.kept]: { ...kept, ownerDevice: 'x'.repeat(43) } } }, 'running'],
    ['an unreadable link, a stored link waiting', { hash: '#garbage!', records: { [LIST_RECORD.link]: stored } }, 'running'],
    ['an unreadable link, a stored link run out', { hash: '#garbage!', records: { [LIST_RECORD.link]: { ...stored, expiresMs: NOW - 1 } } }, 'ended'],
    ['an unreadable link, a kept list', { hash: '#garbage!', records: { [LIST_RECORD.kept]: kept } }, 'running'],
    ['a bare #', { hash: '#' }, 'no_link'],
  ];
  for (const [what, opts, status] of cases) {
    const t = setUp({ hash: LINK, ...opts });
    if (opts.failPut) t.store.put = async () => { throw new Error('QuotaExceededError'); };
    const h = await t.start();
    assert.equal(h.status, status, what);
    assert.equal(t.win.location.hash, '', `${what}: the fragment is gone`);
    assert.equal(t.win.location.href.includes('#'), false, what);
    h.stop();
  }
  // The two that throw.
  const bad = setUp();
  await assert.rejects(startList({ root: bad.root, win: bad.win, pageRelay: 'not a relay', openChannel: bad.channel.open, finishForget: async () => null, openStore: bad.openStore, now: bad.clock.now, setTimer: bad.clock.setTimer, clearTimer: bad.clock.clearTimer }));
  assert.equal(bad.win.location.hash, '', 'a start that throws');
  const noChannel = setUp();
  await assert.rejects(startList({ root: noChannel.root, win: noChannel.win, pageRelay: PAGE_RELAY, openChannel: () => { throw new Error('x'); }, finishForget: async () => null, openStore: noChannel.openStore, now: noChannel.clock.now, setTimer: noChannel.clock.setTimer, clearTimer: noChannel.clock.clearTimer }));
  assert.equal(noChannel.win.location.hash, '', 'a channel that cannot open');
});
