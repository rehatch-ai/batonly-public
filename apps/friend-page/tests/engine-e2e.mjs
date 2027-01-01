// The friend's page on the real engine (C67 part two, #1468): the page's own channel (src/engine), its real core
// (the shipped .wasm), its relay connection and its keys, against a real relay and the owner's real connector daemon
// on the fake runtime (crates/batonly-connector/examples/friend_page_owner.rs). Node only, no browser: the store is
// the memory one the core checks use (core-wasm/browser-test/memory-store.mjs). Nothing here ships.
//
//   cargo build --locked -p batonly-connector --example friend_page_owner
//   apps/friend-page/core-wasm/build.sh
//   node --test apps/friend-page/tests/engine-e2e.mjs
//
// The harness and the page's side are in engine-harness.mjs; the causes on the owner's key are in engine-key-e2e.mjs.
//
// OWNER_BIN names another build of the harness.

import assert from 'node:assert/strict';
import { after, afterEach, before, test } from 'node:test';

import { cleanly, joined } from './engine-harness.mjs';
import { sealedProblems } from './relay-sealed.mjs';

let world;
let owner;
let friend;
let cards;
let trip;
let pass;
let notDone;
let grantWith;
let issueGrant;
let clocks;
let ownerMoved;
let relayMoved;

before(async () => {
  world = await joined();
  ({ owner, friend, cards, trip, pass, notDone, grantWith, issueGrant, clocks, ownerMoved, relayMoved } = world);
});

after(async () => {
  await world?.stop();
});

// Every test leaves the owner's and the relay's clocks where it found them (real time): one left set back made every
// later confirmed command lapse on merge-train/128.
afterEach(async () => {
  if (world) assert.deepEqual(await clocks(), { owner_ms: 0, relay_ms: 0 });
});

test('join: the link lets the page in, and the owner\'s cards come, named as the owner named them', () => {
  assert.equal(cards.ownerName, 'Sam');
  assert.ok(trip(), JSON.stringify(cards));
  assert.equal(trip().title, 'Trip planner');
  assert.equal(cards.somethingElse, true);
  assert.ok(friend.got.some((m) => m.type === 'presence' && m.reachable === true));
});

test('pass: the card is worked on and comes back done, with the piece', async () => {
  await owner.ask({ op: 'script', do: 'complete', text: 'Day one: the river. Day two: the hills.' });
  pass('p-done');
  const done = await friend.until('done', friend.state('p-done', 'done'));
  assert.equal(done.versions.length, 1);
  assert.equal(done.versions[0].text, 'Day one: the river. Day two: the hills.');
});

test('a question: the agent asks, the friend answers, the card comes back done', async () => {
  await owner.ask({ op: 'script', do: 'ask', text: 'Which month?' });
  await owner.ask({ op: 'script', do: 'complete', text: 'May it is.' });
  pass('p-question');
  const q = await friend.until('the question', friend.state('p-question', 'question'));
  assert.equal(q.question, 'Which month?');
  friend.channel.send({ type: 'answer', id: 'p-question', text: 'In May, please' });
  const done = await friend.until('done after the answer', friend.state('p-question', 'done'));
  assert.equal(done.versions.at(-1).text, 'May it is.');
});

test('a change: Version 2 of the same piece', async () => {
  await owner.ask({ op: 'script', do: 'complete', text: 'Version two.' });
  friend.channel.send({ type: 'ask_change', id: 'p-done', note: 'Shorter, please.' });
  const done = await friend.until('version 2', (g) => {
    const t = friend.taskOf('p-done')(g);
    return t?.state === 'done' && t.versions.length === 2 ? t : null;
  });
  assert.equal(done.versions[1].text, 'Version two.');
  assert.equal(done.versions[0].text, 'Day one: the river. Day two: the hills.');
});

// ---------------------------------------------------------------- the friend's file (C38)
// Before "take it back": a card taken back before the runtime saw it leaves its scripted `block` unused.

const FILE_TEXT = 'Bring rain jackets; the ferry leaves at nine.';
const enc = (t) => new TextEncoder().encode(t);
const sealFile = async (id, name, bytes) => {
  friend.channel.send({ type: 'seal_file', id, file: { name, bytes } });
  return friend.until(`the file ${id} checked`, (g) => g.find((m) => (m.type === 'file_sealed' || m.type === 'file_refused') && m.replyTo === id));
};

test('a file: any type is sealed as opaque bytes; only a bad name or over-limit is refused', async () => {
  assert.equal((await sealFile('f-png', 'photo.png', new Uint8Array([0x89, 0x50]))).type, 'file_sealed');
  assert.equal((await sealFile('f-big', 'long.txt', enc('a'.repeat(16 * 1024 + 1)))).type, 'file_sealed');
  assert.equal((await sealFile('f-bin', 'odd.bin', new Uint8Array([0xff, 0xfe, 0x00]))).type, 'file_sealed');
  assert.equal((await sealFile('f-bad', 'a/b.txt', enc('x'))).code, 'file.name');
});

test('a file: sealed in the page, uploaded for the owner\'s computer only, and the agent gets its text with the card', async () => {
  await owner.ask({ op: 'call', name: 'card.files_on', params: { agent: 'shared', skill: 'trip-planner' }, });
  await friend.until('the card with its file switch on', (g) => g.filter((m) => m.type === 'cards').at(-1)?.cards.find((c) => c.id === 'trip-planner')?.allowsFile === true);
  const sealedFile = await sealFile('f-notes', 'notes.md', enc(FILE_TEXT));
  assert.equal(sealedFile.type, 'file_sealed', JSON.stringify(sealedFile));
  await owner.ask({ op: 'script', do: 'complete', text: 'Packed.' });
  const card = trip();
  const gap = card.sentence.find((p) => 'gap' in p);
  friend.channel.send({ type: 'pass_card', id: 'p-file', cardId: card.id, gaps: { [gap.gap]: 'two days in Porto' }, notes: ['See my notes.'], file: sealedFile.file });
  await friend.until('done', friend.state('p-file', 'done'));
  const given = (await owner.ask({ op: 'submitted' })).at(-1);
  const all = JSON.stringify(given);
  assert.ok(all.includes('Bring rain jackets'), `the agent got the file's text: ${all.slice(0, 400)}`);
  assert.ok(all.includes('See my notes.'));
});

test('a piece that is a file comes back, and the page opens it, checked whole, as text', async () => {
  await owner.ask({ op: 'script', do: 'complete_file', filename: 'summary.md', media_type: 'text/markdown', text: '# Summary\nPorto in two days.' });
  pass('p-piece-file');
  const done = await friend.until('done', friend.state('p-piece-file', 'done'));
  assert.deepEqual(done.versions[0].file, { name: 'summary.md', mediaType: 'text/markdown', refused: null });
  friend.channel.send({ type: 'open_file', id: 'p-piece-file', version: 1 });
  const got = await friend.until('the file opened', (g) => g.find((m) => m.type === 'file' && m.replyTo === 'p-piece-file'));
  assert.deepEqual(got, { type: 'file', replyTo: 'p-piece-file', version: 1, name: 'summary.md', mediaType: 'text/markdown', text: '# Summary\nPorto in two days.' });
});

test('take it back: a card the agent holds is taken back', async () => {
  await owner.ask({ op: 'script', do: 'block' });
  pass('p-back');
  await friend.until('working', friend.state('p-back', 'working'));
  friend.channel.send({ type: 'take_back', id: 'p-back' });
  await friend.until('taken back', friend.state('p-back', 'taken_back'));
});

// The relay holds only envelopes: a closed header, the ciphertext padded to a bucket, the signature. Nothing the
// friend typed, no card or skill, no task or message ID, no name of a file.
test('a card passed from the page reaches the relay sealed', async () => {
  const seen = await owner.ask({ op: 'relay_seen' });
  const owner_ = friend.link.device_id;
  const fromPage = seen.filter((e) => e.to === owner_);
  assert.ok(fromPage.length >= 5, `the page's envelopes reached the relay: ${fromPage.length}`);
  const tasks = friend.got.filter((m) => m.type === 'task').map((m) => m.task.id);
  // Every needle has a character base64url never holds (a space, a dot or a comma), or is long enough that chance
  // cannot make it.
  const needles = [
    'two days in Porto', 'We like walking', 'Bring rain jackets', 'notes.md', 'See my notes', 'summary.md', 'Porto in two days', 'Shorter, please', 'In May, please', 'Which month', 'Day one', 'Version two',
    'trip-planner', 'Trip planner', 'pass_card', 'a2a.request', 'SendMessage', 'invite.request', ...tasks,
  ];
  assert.deepEqual(sealedProblems(seen, needles), []);
});

// ---------------------------------------------------------------- the harness on the owner's clock (merge-train/128)

// A card moves the friend's grant on by itself a moment after it (its access then ends 90 days after it). Here that
// re-issue lands between grantWith's read of the grant and its issue, as it did on merge-train/128: the issue on the
// revision that is gone is refused, and grantWith issues it again on the new one, once.
test('grantWith: the grant moved on by a card between the read and the issue is issued again on the new revision', async () => {
  const retries = await grantWith({ concurrent_tasks: 1 }, {
    async beforeIssue(held) {
      // Any card the owner's computer takes moves the end on, so this test scripts nothing for the agent. A card
      // taken back before the agent had it leaves its script unused, and the next card gets it.
      pass('p-moved');
      await friend.until('working', friend.state('p-moved', 'working'));
      for (let i = 0; ; i++) {
        const r = await owner.ask({ op: 'call', name: 'grants.list', params: {} });
        const now = r.result.grants.map((g) => g.grant).find((g) => g.grant_id === held.grant_id && g.status === 'active');
        if (now && now.revision > held.revision) break;
        assert.ok(i < 300, 'the card moved the grant on');
        await new Promise((ok) => setTimeout(ok, 50));
      }
    },
  });
  // At least the one this test caused; a later move of the grant by itself may add one (grantWith stops at 3).
  assert.ok(retries >= 1 && retries <= 3, `retries: ${retries}`);
  friend.channel.send({ type: 'take_back', id: 'p-moved' });
  await friend.until('p-moved ended', (g) => ['taken_back', 'done'].includes(friend.taskOf('p-moved')(g)?.state));
  await grantWith({});
});

// What the harness must never do (merge-train/128): leave the owner's clock behind real time. A confirmed command is
// stamped with real time and judged on the owner's clock, so it is dated after now and refused as lapsed, as the
// connector refuses any confirmation from the future. Put back, the same change is issued.
test('the owner\'s clock set back: a confirmed grant.issue lapses, and is issued once the clock is put back', async () => {
  const { r } = await ownerMoved(-290_000, () => issueGrant({}));
  assert.equal(r.ok, false, JSON.stringify(r));
  assert.equal(r.code, 'lapsed', JSON.stringify(r));
  assert.deepEqual(await clocks(), { owner_ms: 0, relay_ms: 0 });
  assert.equal(await grantWith({}), 0);
});

// ---------------------------------------------------------------- the causes on the slips (C36, C28)

// The shortest wait a grant may set is 300 s (grant.md § timeouts): the owner's clock is moved on 290 s and real
// time does the rest. Its envelopes are then 290 s ahead, inside what the page's core takes from the future (5 min,
// envelope.md § Receiving, step 6) and the relay's 15 minutes. The clock is put back before any confirmed command
// (the queue would judge one 290 s old) and only by what was moved.
test('approval_timeout: a card left in the owner\'s hand past its wait ends on that slip', async () => {
  await cleanly(async () => {
    await grantWith({ wait_s: 300 });
    await owner.ask({ op: 'call', name: 'sharing.ask_on', params: { agent: 'shared' } });
    pass('p-ask');
    await friend.until('in the owner\'s hand', friend.state('p-ask', 'awaiting_owner'));
    const t0 = Date.now();
    const t = await ownerMoved(290_000, () => friend.until('not done', notDone('p-ask')));
    assert.equal(t.cause.code, 'approval_timeout');
    // About the last 10 s are real time (the wait runs from the owner's decision, a moment before the page hears of
    // it): a body that ends in under 5 s did not wait the card out (train 128's ended in 35 ms).
    assert.ok(Date.now() - t0 >= 5_000, `the wait ran out after ${Date.now() - t0} ms of real time`);
  }, async () => {
    await owner.ask({ op: 'call', name: 'sharing.ask_off', params: { agent: 'shared' } });
    await grantWith({});
  });
});

test('limit_time: a card past its time ends on that slip (the task reason cap_wall_clock)', async () => {
  await grantWith({ wall_clock_s: 3 });
  await cleanly(async () => {
    await owner.ask({ op: 'script', do: 'block' });
    pass('p-hour');
    const t0 = Date.now();
    const t = await friend.until('not done', notDone('p-hour'));
    assert.equal(t.cause.code, 'limit_time');
    assert.ok(Date.now() - t0 >= 2_500, `the card's 3 s ran out after ${Date.now() - t0} ms`);
  }, () => grantWith({}));
});

test('waited_too_long: a card the owner\'s computer never picked up ends on that slip (the relay\'s expired notice)', async () => {
  await owner.ask({ op: 'owner_stop' });
  const ahead = 72 * 3600 * 1000 + 60_000;
  await cleanly(async () => {
    const stored = (await owner.ask({ op: 'relay_seen' })).length;
    pass('p-wait');
    await friend.until('waiting for the owner', friend.state('p-wait', 'waiting'));
    // The relay holds the card before its clock moves on (a push after it would be refused for its clock).
    for (let i = 0; (await owner.ask({ op: 'relay_seen' })).length === stored; i++) {
      assert.ok(i < 300, 'the card reached the relay');
      await new Promise((r) => setTimeout(r, 50));
    }
    const t = await relayMoved(ahead, () => friend.until('not done', notDone('p-wait')));
    assert.equal(t.cause.code, 'waited_too_long');
  }, () => owner.ask({ op: 'owner_start' }));
});
