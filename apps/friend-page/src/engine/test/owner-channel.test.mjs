// The real owner channel (C67) on fakes of the core, the key and the relay: the order of what is stored and pushed,
// and the stand-in's messages it gives the list and the table. The real core and relay run it in the harness test.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { createFakeDocument } from '../../hands/test/fake-dom.mjs';
import { mountHands } from '../../hands/hands-view.mjs';
import { openOwnerChannel } from '../owner-channel.mjs';
import { ENGINE_RECORD } from '../settings.mjs';
import { TASK_EXT } from '../wire.mjs';

const OWNER = 'O'.repeat(43);
const ME = 'F'.repeat(43);
const link = { v: 3, relay: 'wss://relay.test/v1', device_id: OWNER, enc_pk: 'K'.repeat(43), secret: 'S'.repeat(43), expires_at: '2026-12-16T00:00:00Z', expiresMs: Date.UTC(2026, 11, 16), name: 'Sam' };
const grant = { grant_id: 'g1', revision: 1, status: 'active', requester: ME, expires_at: null, agents: [{ agent_id: 'shared', skills: { trip: 'auto' }, plain_chat: 'auto' }] };
const agentCard = {
  skills: [{ id: 'trip', name: 'Trip planner' }],
  capabilities: { extensions: [{ uri: 'https://batonly.ai/ext/compute/v1', params: { agent_id: 'shared', grant_id: 'g1', grant_revision: 1, card_revision: 3, cards: { lookups: false }, skills: { trip: { card: { sentence: [{ text: 'Plan ' }, { gap: 'what', word: 'a trip' }], files: false } } } } }] },
};

function memStore() {
  const m = new Map();
  return {
    m,
    async get(k) { return structuredClone(m.get(k)); },
    async put(o) { for (const [k, v] of Object.entries(o)) (v === undefined ? m.delete(k) : m.set(k, structuredClone(v))); },
  };
}

function world(store = memStore(), { card = agentCard, xhr, timing } = {}) {
  let n = 0;
  const calls = [];
  const core = {
    call(op, a) {
      calls.push([op, a]);
      if (op === 'invite_request') return { to: OWNER, recipient_enc_pk: link.enc_pk, type: 'invite.request', body: { token: 'T', kind: a.kind }, ttl: 3600, pair_token: 'T', statement: { kid: 'me', enc_pk: 'M' } };
      if (op === 'invite_answer') return a.type === 'invite.accept' ? { paired: { device_id: OWNER, enc_key: { kid: 'o', enc_pk: 'OK' }, name: 'Sam' } } : { declined: `invite.${a.body?.reason ?? 'link_used'}`, may_ask_again: a.body?.reason === 'agent_busy' };
      if (op === 'grant_accept') {
        // The core's Grant::accept, as far as these tests need it (tests_invite.rs runs the real one).
        const g = a.grant;
        if (a.provider !== OWNER || g.requester !== a.me) throw new Error('grant.invalid');
        if (g.status !== (a.message === 'grant.revoke' ? 'revoked' : 'active')) throw new Error('grant.invalid');
        if (a.held?.status === 'revoked' && !(a.message === 'grant.revoke' && g.revision === a.held.revision)) throw new Error('grant.invalid');
        if (a.held && a.held.status !== 'revoked' && !(g.revision > a.held.revision)) throw new Error('grant.invalid');
        return g;
      }
      if (op === 'card_verify') {
        if (a.card?.badSignature) throw new Error('card.bad_signature');
        return a.card;
      }
      if (op === 'file_forget') return null;
      if (op === 'file_reopen') return core.reopened(a);
      throw new Error(op);
    },
    // The friend's file (C38): what each test needs of core.js's sealFile and openFile.
    async sealFile(f) { calls.push(['sealFile', f.name]); return core.sealed(f); },
    sealed: () => ({ handle: 'h-out', ciphertext: new Uint8Array(56), size: 16, media_type: 'text/markdown' }),
    openFile(handle, bytes) { calls.push(['openFile', handle, bytes.byteLength]); return core.opened(handle, bytes); },
    opened: () => ({ name: 's.md', media_type: 'text/markdown', size: 4, bytes: new Uint8Array(4), text: 'Sum.' }),
    reopened: () => ({ files: [] }),
  };
  const sealed = [];
  const friendKey = {
    deviceId: ME,
    async seal(a) { n++; const env = JSON.stringify({ h: { id: `e${n}`, to: a.to, ttl: a.ttl }, sealed: { type: a.type, body: a.body } }); sealed.push(JSON.parse(env)); return env; },
    async open({ envelope }) { const e = JSON.parse(envelope); return { header: { from: e.from }, payload: e.payload }; },
  };
  const pushes = [];
  let opts = null;
  const fetched = [];
  const conn = {
    start() {},
    stop() {},
    refuse: null,
    puts: [],
    gets: [],
    blobPut(a, o) { conn.puts.push(a); return conn.putAnswer(a, o); },
    putAnswer: (a) => Promise.resolve({ op: 'ok', blob_id: 'b-1', url: 'https://files.test/v1/blobs/b-1?sig=x', method: 'PUT', url_expires_at: 1, expires_at: a.expiresAt }),
    blobGet(id, o) { conn.gets.push(id); return conn.getAnswer(id, o); },
    getAnswer: () => Promise.resolve({ op: 'ok', url: 'https://files.test/v1/blobs/b-9?sig=y', size: 44, expires_at: 1 }),
    deletes: [],
    blobDelete(id) { conn.deletes.push(id); return Promise.resolve({ op: 'ok' }); },
    push(env, o = {}) {
      pushes.push({ env: JSON.parse(env), pairToken: o.pairToken });
      if (conn.refuse) { const e = Object.assign(new Error('refused'), { code: conn.refuse }); conn.refuse = null; return Promise.reject(e); }
      return Promise.resolve({ ok: true });
    },
  };
  const msgs = [];
  const net = {
    answer: (url, init) => new Response(init.method === 'GET' ? new Uint8Array(44) : null, { status: 200 }),
    async fetch(url, init) { fetched.push({ url, method: init.method, body: init.body, redirect: init.redirect }); return net.answer(url, init); },
  };
  const open = (l = link) => {
    const ch = openOwnerChannel({ link: l, relayUrl: 'wss://relay.test/v1/ws', pageRelay: 'wss://relay.test', core, store, friendKey, deviceKey: {}, kind: 'iphone', connect: (o) => { opts = o; return conn; }, now: () => Date.UTC(2026, 11, 15, 10), fileStore: 'https://files.test', fetch: (u, i) => net.fetch(u, i), xhr, timing });
    ch.subscribe((m) => msgs.push(m));
    return ch;
  };
  const deliver = async (ch, payload) => {
    await ch.ready;
    await opts.onItem({ cursor: 1, envelope: JSON.stringify({ from: OWNER, payload }) });
  };
  return { store, calls, sealed, pushes, msgs, open, deliver, opts: () => opts, conn, core, net, fetched, card };
}

const settle = () => new Promise((r) => setTimeout(r, 0));

test('join: one request, pushed with the link\'s token after it is stored; the accept pins the owner', async () => {
  const w = world();
  const ch = w.open();
  await ch.send({ type: 'hello' });
  await settle();
  assert.deepEqual(w.opts().allow, [OWNER]);
  assert.equal(w.pushes.length, 1);
  assert.equal(w.pushes[0].pairToken, 'T');
  assert.equal(w.pushes[0].env.sealed.type, 'invite.request');
  assert.equal(w.pushes[0].env.sealed.body.kind, 'iphone');
  // Hello again while it waits: nothing new is pushed.
  await ch.send({ type: 'hello' });
  await settle();
  assert.equal(w.pushes.length, 1);
  const kept = w.store.m.get(ENGINE_RECORD);
  assert.equal(kept.joining.kind, 'iphone');
  assert.deepEqual(kept.outbox, []);

  await w.deliver(ch, { type: 'invite.accept', body: { token: 'T' } });
  assert.equal(w.store.m.get(ENGINE_RECORD).pair.device_id, OWNER);
  assert.equal(w.store.m.get(ENGINE_RECORD).joining, null);
  // The grant, then the cards: presence and the list.
  await w.deliver(ch, { type: 'grant.issue', body: { grant } });
  await w.deliver(ch, { type: 'card.update', body: { cards: [agentCard] } });
  const presence = w.msgs.find((m) => m.type === 'presence');
  assert.deepEqual(presence, { type: 'presence', reachable: true, sharingOn: true, paused: false, ownerName: 'Sam' });
  const cards = w.msgs.filter((m) => m.type === 'cards').at(-1);
  assert.deepEqual(cards.cards.map((c) => c.id), ['trip']);
  assert.equal(cards.somethingElse, true);
  ch.stop();
});

test('an owner who lends nothing: the card with no `skills` draws an empty list, a card that fails its signature still does not (#861)', async () => {
  const w = world();
  const ch = w.open();
  await ch.send({ type: 'hello' });
  await w.deliver(ch, { type: 'invite.accept', body: { token: 'T' } });
  const lendsNothing = { ...grant, agents: [{ agent_id: 'shared', skills: {}, plain_chat: 'never' }] };
  await w.deliver(ch, { type: 'grant.issue', body: { grant: lendsNothing } });
  const noSkills = structuredClone(agentCard);
  noSkills.skills = [];
  delete noSkills.capabilities.extensions[0].params.skills;
  // A card whose signature fails is dropped as before: nothing is listed from it.
  await w.deliver(ch, { type: 'card.update', body: { cards: [{ ...noSkills, badSignature: true }] } });
  assert.ok(w.calls.some(([op, a]) => op === 'card_verify' && a.card.badSignature));
  assert.equal(w.msgs.filter((m) => m.type === 'cards').length, 0);
  await w.deliver(ch, { type: 'card.update', body: { cards: [noSkills] } });
  const cards = w.msgs.filter((m) => m.type === 'cards').at(-1);
  assert.deepEqual(cards.cards, []);
  assert.equal(cards.somethingElse, false);
  ch.stop();
});

test('what cannot be read is said, with the check as a code; what can be read or waits is not (#861, case 2)', async () => {
  const joined = async () => {
    const w = world();
    const ch = w.open();
    await ch.send({ type: 'hello' });
    await w.deliver(ch, { type: 'invite.accept', body: { token: 'T' } });
    await w.deliver(ch, { type: 'grant.issue', body: { grant } });
    return { w, ch };
  };
  const unreadable = (w) => w.msgs.filter((m) => m.type === 'unreadable').map((m) => m.code);
  const shaped = (f) => { const c = structuredClone(agentCard); f(c.capabilities.extensions[0].params, c); return c; };
  for (const [cards, want] of [
    [[{ ...agentCard, badSignature: true }], ['card_verify']],
    [[shaped((p) => { p.skills = []; })], ['bad_shape']],
    [[shaped((p) => { p.grant_id = 'g0'; })], ['grant_mismatch']],
    [[shaped((p) => { p.agent_id = 'other'; })], ['agent_mismatch']],
    // Another agent's card next to a bad one: the bad one's reason.
    [[shaped((p) => { p.agent_id = 'other'; }), shaped((p) => { p.cards = 1; })], ['bad_shape']],
    // Not offered as cards yet (no `cards`, Tess's Hermes finding): read, nothing said.
    [[shaped((p) => { delete p.cards; })], []],
    // Readable, or waiting for its grant: nothing said.
    [[agentCard], []],
    [[shaped((p) => { delete p.skills; })], []],
    [[shaped((p) => { p.grant_revision = 2; })], []],
    // Another agent's card next to this agent's: the list is drawn, nothing said.
    [[shaped((p) => { p.agent_id = 'other'; }), agentCard], []],
  ]) {
    const { w, ch } = await joined();
    await w.deliver(ch, { type: 'card.update', body: { cards } });
    assert.deepEqual(unreadable(w), want, JSON.stringify(want));
    ch.stop();
  }
  // The first grant cannot be taken: said. A later one that fails leaves the grant held, and says nothing.
  const w = world();
  const ch = w.open();
  await ch.send({ type: 'hello' });
  await w.deliver(ch, { type: 'invite.accept', body: { token: 'T' } });
  await w.deliver(ch, { type: 'grant.issue', body: { grant: { ...grant, requester: 'someone else' } } });
  assert.deepEqual(unreadable(w), ['grant_accept']);
  await w.deliver(ch, { type: 'grant.issue', body: { grant } });
  await w.deliver(ch, { type: 'grant.issue', body: { grant } }); // the same revision again: refused, held grant stays
  assert.deepEqual(unreadable(w), ['grant_accept']);
  ch.stop();
});

test('a decline ends the wait with its code, and nothing of another device is read', async () => {
  const w = world();
  const ch = w.open();
  await ch.send({ type: 'hello' });
  await w.deliver(ch, { type: 'invite.decline', body: { token: 'T', reason: 'link_used' } });
  assert.deepEqual(w.msgs.at(-1), { type: 'refused', code: 'invite.link_used' });
  assert.equal(w.store.m.get(ENGINE_RECORD).joining, null);
  ch.stop();
});

test('lent to someone else (agent_busy): the next hello asks again with a fresh request (C17, N3)', async () => {
  const w = world();
  const ch = w.open();
  await ch.send({ type: 'hello' });
  await settle();
  assert.equal(w.pushes.length, 1);
  await w.deliver(ch, { type: 'invite.decline', body: { token: 'T', reason: 'agent_busy' } });
  assert.deepEqual(w.msgs.at(-1), { type: 'refused', code: 'invite.agent_busy' });
  assert.equal(w.store.m.get(ENGINE_RECORD).joining, null);
  ch.stop();
  // The link opened again later: a new page start, a new request.
  const again = w.open();
  await again.send({ type: 'hello' });
  await settle();
  assert.equal(w.pushes.length, 2);
  assert.equal(w.pushes[1].env.sealed.type, 'invite.request');
  again.stop();
});

async function joined(card = agentCard, opts = {}) {
  const w = world(opts.store, { card, xhr: opts.xhr, timing: opts.timing });
  const ch = w.open();
  await ch.send({ type: 'hello' });
  await w.deliver(ch, { type: 'invite.accept', body: { token: 'T' } });
  await w.deliver(ch, { type: 'grant.issue', body: { grant } });
  await w.deliver(ch, { type: 'card.update', body: { cards: [card] } });
  w.msgs.length = 0;
  return { w, ch };
}

const lastTask = (w) => w.msgs.filter((m) => m.type === 'task').at(-1).task;
const status = (taskId, state, m = {}, more = {}) => ({ type: 'a2a.event', body: { event: { statusUpdate: { taskId, contextId: more.ctx, status: { state: `TASK_STATE_${state}`, message: more.message }, metadata: { [TASK_EXT]: m } } } } });

test('pass, working, a question, the answer, the piece, a change, Version 2', async () => {
  const { w, ch } = await joined();
  await ch.send({ type: 'pass_card', id: 'p1', cardId: 'trip', gaps: { g0: 'a week in Porto' }, notes: [] });
  await settle();
  const pass = w.pushes.at(-1).env;
  assert.equal(pass.h.ttl, 72 * 3600);
  assert.equal(pass.sealed.type, 'a2a.request');
  assert.deepEqual(pass.sealed.body.task.card, { gaps: ['a week in Porto'], card_revision: 3 });
  const ctx = pass.sealed.body.rpc.params.message.contextId;
  assert.deepEqual([lastTask(w).state, lastTask(w).hand], ['waiting', 'friend']);
  // The relay's receipt: the agent has it.
  w.opts().onReceipt({ id: pass.h.id, to: OWNER, state: 'delivered' });
  await settle();
  assert.equal(lastTask(w).state, 'working');

  // The response, then a question.
  await w.deliver(ch, { type: 'a2a.response', body: { rpc: { jsonrpc: '2.0', id: pass.sealed.body.rpc.id, result: { task: { id: 't1', contextId: ctx, status: { state: 'TASK_STATE_SUBMITTED' }, metadata: { [TASK_EXT]: { card_id: 't1', version: 1 } } } } } } });
  assert.equal(lastTask(w).id, 'p1');
  await w.deliver(ch, status('t1', 'INPUT_REQUIRED', { reason: 'awaiting_requester_input' }, { ctx, message: { parts: [{ text: 'Which dates?' }] } }));
  assert.deepEqual([lastTask(w).state, lastTask(w).question], ['question', 'Which dates?']);
  await ch.send({ type: 'answer', id: 'p1', text: 'May.' });
  await settle();
  assert.equal(w.pushes.at(-1).env.sealed.body.rpc.params.message.taskId, 't1');
  await w.deliver(ch, status('t1', 'WORKING', {}, { ctx }));
  await w.deliver(ch, { type: 'a2a.event', body: { event: { artifactUpdate: { taskId: 't1', contextId: ctx, artifact: { artifactId: 'a1', parts: [{ text: 'Day 1.' }] } } } } });
  await w.deliver(ch, status('t1', 'COMPLETED', { ended_at: '2026-12-15T10:05:00Z' }, { ctx }));
  assert.deepEqual([lastTask(w).state, lastTask(w).versions.map((v) => v.text)], ['done', ['Day 1.']]);

  // Ask for a change: Version 2 in the same conversation, naming Version 1.
  await ch.send({ type: 'ask_change', id: 'p1', note: 'Shorter.' });
  await settle();
  const change = w.pushes.at(-1).env.sealed.body;
  assert.deepEqual(change.task.card, { change_of: 't1' });
  assert.equal(change.rpc.params.message.contextId, ctx);
  await w.deliver(ch, { type: 'a2a.response', body: { rpc: { jsonrpc: '2.0', id: change.rpc.id, result: { task: { id: 't2', contextId: ctx, status: { state: 'TASK_STATE_WORKING' }, metadata: { [TASK_EXT]: { card_id: 't1', version: 2 } } } } } } });
  assert.deepEqual([lastTask(w).state, lastTask(w).versions.length], ['working', 1]);
  await w.deliver(ch, { type: 'a2a.event', body: { event: { task: { id: 't2', contextId: ctx, status: { state: 'TASK_STATE_COMPLETED' }, artifacts: [{ artifactId: 'a2', parts: [{ text: 'Short.' }] }] } } } });
  assert.deepEqual(lastTask(w).versions.map((v) => v.text), ['Day 1.', 'Short.']);
  // A terminal state is never replaced by an older event.
  await w.deliver(ch, status('t2', 'WORKING', {}, { ctx }));
  assert.equal(lastTask(w).state, 'done');
  ch.stop();
});

test('take it back before the answer: CancelTask by the message ID; after: by the task ID', async () => {
  const { w, ch } = await joined();
  await ch.send({ type: 'pass_card', id: 'p1', cardId: 'trip', gaps: { g0: 'x' }, notes: [] });
  await ch.send({ type: 'take_back', id: 'p1' });
  await settle();
  const msgId = w.pushes.at(-2).env.sealed.body.rpc.params.message.messageId;
  assert.deepEqual(w.pushes.at(-1).env.sealed.body.rpc.params, { id: msgId, metadata: { [TASK_EXT]: { by_message_id: true } } });
  const ctx = w.pushes.at(-2).env.sealed.body.rpc.params.message.contextId;
  await w.deliver(ch, status('t9', 'CANCELED', { reason: 'canceled_by_requester' }, { ctx }));
  assert.equal(lastTask(w).state, 'taken_back');
  ch.stop();
});

test('the relay\'s expired notice for a pass: waited too long; a refusal of the pass: the card back', async () => {
  const { w, ch } = await joined();
  await ch.send({ type: 'pass_card', id: 'p1', cardId: 'trip', gaps: { g0: 'x' }, notes: [] });
  await settle();
  const eid = w.pushes.at(-1).env.h.id;
  await w.opts().onItem({ cursor: 2, notice: { type: 'expired', id: eid, to: OWNER, expired_at: 1 } });
  assert.deepEqual([lastTask(w).state, lastTask(w).cause], ['not_done', { code: 'waited_too_long' }]);

  await ch.send({ type: 'pass_card', id: 'p2', cardId: 'trip', gaps: { g0: 'x' }, notes: [] });
  await settle();
  const rpcId = w.pushes.at(-1).env.sealed.body.rpc.id;
  await w.deliver(ch, { type: 'a2a.response', body: { rpc: { jsonrpc: '2.0', id: rpcId, error: { code: -32602, message: 'bad', data: { reason: 'card_gaps' } } } } });
  assert.deepEqual(w.msgs.at(-1), { type: 'error', replyTo: 'p2', code: 'card_gaps' });
  assert.equal(w.store.m.get(ENGINE_RECORD).cards.p2, undefined);
  ch.stop();
});

test('a sharing pause ends the card stopped and says the agent is off; an unknown card is refused', async () => {
  const { w, ch } = await joined();
  await ch.send({ type: 'pass_card', id: 'p1', cardId: 'trip', gaps: { g0: 'x' }, notes: [] });
  await settle();
  const ctx = w.pushes.at(-1).env.sealed.body.rpc.params.message.contextId;
  await w.deliver(ch, status('t1', 'CANCELED', { reason: 'sharing_paused' }, { ctx }));
  assert.equal(lastTask(w).cause.code, 'agent_stopped');
  assert.equal(w.msgs.at(-1).type, 'presence');
  assert.equal(w.msgs.at(-1).reachable, false);
  await ch.send({ type: 'pass_card', id: 'p3', cardId: 'nope', gaps: {}, notes: [] });
  assert.deepEqual(w.msgs.at(-1), { type: 'error', replyTo: 'p3', code: 'unknown_card' });
  ch.stop();
});

test('after a reload: the pin is kept, hello asks for the cards, and nothing joins again', async () => {
  const { w, ch } = await joined();
  ch.stop();
  const again = world(w.store);
  const ch2 = again.open(null);
  await ch2.send({ type: 'hello' });
  await settle();
  assert.deepEqual(again.opts().allow, [OWNER]);
  assert.equal(again.pushes.length, 1);
  assert.equal(again.pushes[0].env.sealed.type, 'card.list');
  assert.equal(again.pushes[0].pairToken, undefined);
  assert.ok(!again.calls.some(([op]) => op === 'invite_request'));
  ch2.stop();
});

test('what a closed page left unpushed goes again, the same bytes', async () => {
  const store = memStore();
  await store.put({ [ENGINE_RECORD]: { pair: { device_id: OWNER, enc_key: { enc_pk: 'OK' }, name: 'Sam' }, grant, card: agentCard, joining: null, cards: {}, outbox: [{ id: 'e7', envelope: '{"h":{"id":"e7"}}' }], rpc: {} } });
  const w = world(store);
  const ch = w.open(null);
  await ch.ready;
  await settle();
  assert.deepEqual(w.pushes.map((p) => p.env), [{ h: { id: 'e7' } }]);
  await settle();
  assert.deepEqual(store.m.get(ENGINE_RECORD).outbox, []);
  ch.stop();
});

test('a join the relay refused for another reason than its uses is made again at the next hello', async () => {
  const w = world();
  const ch = w.open();
  w.conn.refuse = 'relay.clock_skew';
  await ch.send({ type: 'hello' });
  await settle();
  await settle();
  assert.equal(w.store.m.get(ENGINE_RECORD).joining, null);
  assert.ok(!w.msgs.some((m) => m.type === 'refused'));
  await ch.send({ type: 'hello' });
  await settle();
  assert.equal(w.pushes.filter((p) => p.env.sealed.type === 'invite.request').length, 2);
  // `relay.not_allowed`: the link's uses are gone.
  const w2 = world();
  const ch2 = w2.open();
  w2.conn.refuse = 'relay.not_allowed';
  await ch2.send({ type: 'hello' });
  await settle();
  await settle();
  assert.deepEqual(w2.msgs.at(-1), { type: 'refused', code: 'invite.used_up' });
  ch.stop();
  ch2.stop();
});

test('the pass\'s wait is stored with it; an answer lives 72 hours', async () => {
  const { w, ch } = await joined();
  await ch.send({ type: 'pass_card', id: 'p1', cardId: 'trip', gaps: { g0: 'x' }, notes: [] });
  const eid = w.pushes.at(-1).env.h.id;
  assert.deepEqual(w.store.m.get(ENGINE_RECORD).cards.p1.pending, { envelopeId: eid, where: 'not_there_yet' });
  const ctx = w.pushes.at(-1).env.sealed.body.rpc.params.message.contextId;
  await w.deliver(ch, status('t1', 'INPUT_REQUIRED', {}, { ctx, message: { parts: [{ text: 'Q?' }] } }));
  await ch.send({ type: 'answer', id: 'p1', text: 'A.' });
  await settle();
  assert.equal(w.pushes.at(-1).env.h.ttl, 72 * 3600);
  ch.stop();
});

test('ListTasks page by page, versions in the engine\'s order whatever order they came', async () => {
  const { w, ch } = await joined();
  await ch.send({ type: 'pass_card', id: 'p1', cardId: 'trip', gaps: { g0: 'x' }, notes: [] });
  await settle();
  const ctx = w.pushes.at(-1).env.sealed.body.rpc.params.message.contextId;
  const t = (id, version, text) => ({ id, contextId: ctx, status: { state: 'TASK_STATE_COMPLETED' }, metadata: { [TASK_EXT]: { card_id: 't1', version } }, artifacts: [{ artifactId: id, parts: [{ text }] }] });
  await ch.send({ type: 'list_tasks' });
  await settle();
  // This browser's own copy first, at once (C39: "Your cards" while the owner's computer is off).
  const own = w.msgs.filter((m) => m.type === 'tasks');
  assert.equal(own.length, 1);
  assert.deepEqual(own[0].tasks.map((x) => [x.cardId, x.state]), [['trip', 'waiting']]);
  w.msgs.length = 0;
  const first = w.pushes.at(-1).env.sealed.body.rpc;
  assert.deepEqual(first.params, {});
  await w.deliver(ch, { type: 'a2a.response', body: { rpc: { jsonrpc: '2.0', id: first.id, result: { tasks: [t('t2', 2, 'Two.')], nextPageToken: 'n1' } } } });
  const second = w.pushes.at(-1).env.sealed.body.rpc;
  assert.deepEqual(second.params, { pageToken: 'n1' });
  assert.ok(!w.msgs.some((m) => m.type === 'tasks'), 'no cards before the last page');
  await w.deliver(ch, { type: 'a2a.response', body: { rpc: { jsonrpc: '2.0', id: second.id, result: { tasks: [t('t1', 1, 'One.')] } } } });
  const got = w.msgs.at(-1);
  assert.equal(got.type, 'tasks');
  assert.deepEqual(got.tasks[0].versions.map((v) => v.text), ['One.', 'Two.']);
  // A change names the card: Version 1's ID.
  await ch.send({ type: 'ask_change', id: 'p1', note: 'More.' });
  await settle();
  assert.deepEqual(w.pushes.at(-1).env.sealed.body.task.card, { change_of: 't1' });
  ch.stop();
});

test('an older Agent Card than the one held is ignored', async () => {
  const { w, ch } = await joined();
  const older = structuredClone(agentCard);
  older.capabilities.extensions[0].params.card_revision = 2;
  older.skills[0].name = 'Old name';
  await w.deliver(ch, { type: 'card.update', body: { cards: [older] } });
  assert.equal(w.msgs.filter((m) => m.type === 'cards').at(-1).cards[0].title, 'Trip planner');
  ch.stop();
});

// ------------------------------------------------------------ the grant (Randy on PR 1687)

const cardsNow = (w) => w.msgs.filter((m) => m.type === 'cards').at(-1);
const passOne = async (ch, id = 'px') => ch.send({ type: 'pass_card', id, cardId: 'trip', gaps: { g0: 'a trip' }, notes: [] });

test('a grant for another device, a revoked one sent as an issue, or one past its expires_at is not taken', async () => {
  for (const [what, bad] of [
    ['another requester', { ...grant, requester: 'X'.repeat(43) }],
    ['status revoked on an issue', { ...grant, status: 'revoked' }],
    ['expired by the page\'s clock', { ...grant, expires_at: '2026-12-15T09:00:00Z' }],
  ]) {
    const w = world();
    const ch = w.open();
    await ch.send({ type: 'hello' });
    await w.deliver(ch, { type: 'invite.accept', body: { token: 'T' } });
    await w.deliver(ch, { type: 'grant.issue', body: { grant: bad } });
    assert.equal(w.store.m.get(ENGINE_RECORD).grant, null, what);
    const call = w.calls.find(([op]) => op === 'grant_accept')[1];
    assert.equal(call.me, ME, what);
    assert.equal(call.message, 'grant.issue', what);
    await w.deliver(ch, { type: 'card.update', body: { cards: [agentCard] } });
    assert.equal(cardsNow(w), undefined, `${what}: no cards without a grant`);
    ch.stop();
  }
});

test('a grant that runs out while the page is open offers nothing more', async () => {
  const w = world();
  const ch = w.open();
  await ch.send({ type: 'hello' });
  await w.deliver(ch, { type: 'invite.accept', body: { token: 'T' } });
  await w.deliver(ch, { type: 'grant.issue', body: { grant: { ...grant, expires_at: '2026-12-15T10:00:00Z' } } });
  // The page's clock is 10:00 sharp: the grant ends then, so it is not taken.
  assert.equal(w.store.m.get(ENGINE_RECORD).grant, null);
  await w.deliver(ch, { type: 'grant.issue', body: { grant: { ...grant, expires_at: '2026-12-15T10:00:01Z' } } });
  assert.equal(w.store.m.get(ENGINE_RECORD).grant.expires_at, '2026-12-15T10:00:01Z');
  ch.stop();
});

test('grant.revoke ends it as a removal (C39): the pair, the grant and the cards go, nothing more is sent or taken', async () => {
  const { w, ch } = await joined();
  const revoked = { ...grant, revision: 2, status: 'revoked' };
  await w.deliver(ch, { type: 'grant.revoke', body: { grant: revoked, reason: '' } });
  assert.deepEqual(w.msgs.at(-1), { type: 'refused', code: 'invite.removed' });
  const kept = w.store.m.get(ENGINE_RECORD);
  assert.equal(kept.pair, null);
  assert.equal(kept.grant, null);
  assert.equal(kept.card, null);
  assert.deepEqual(kept.cards, {});
  assert.deepEqual(kept.outbox, []);
  const before = w.pushes.length;
  await passOne(ch);
  assert.deepEqual(w.msgs.at(-1), { type: 'error', replyTo: 'px', code: 'not_joined' });
  assert.equal(w.pushes.length, before, 'nothing is sent after the access was taken back');
  // The same grant issued again is not taken: there is no pair to take it under.
  await w.deliver(ch, { type: 'grant.issue', body: { grant: { ...grant, revision: 3 } } });
  assert.equal(w.store.m.get(ENGINE_RECORD).grant, null);
  ch.stop();
});

test('an unpairing revokes with peer_unpaired first: kept as a revoke, nothing sent, and pair.remove says why', async () => {
  for (const [reason, code] of [[undefined, 'invite.removed'], ['replaced', 'invite.replaced']]) {
    const { w, ch } = await joined();
    await w.deliver(ch, { type: 'grant.revoke', body: { grant: { ...grant, revision: 2, status: 'revoked' }, reason: 'peer_unpaired' } });
    assert.equal(w.msgs.some((m) => m.type === 'refused'), false, 'not ended yet: pair.remove says how');
    assert.equal(w.store.m.get(ENGINE_RECORD).grant.status, 'revoked');
    const before = w.pushes.length;
    await passOne(ch);
    assert.equal(w.pushes.length, before, 'nothing is sent under the revoked grant');
    await w.deliver(ch, { type: 'pair.remove', body: reason ? { reason } : {} });
    assert.deepEqual(w.msgs.filter((m) => m.type === 'refused'), [{ type: 'refused', code }], code);
    ch.stop();
  }
});

test('a revoke kept with no pair.remove after it: no list request goes, and the next page start ends it as removed', async () => {
  const { w, ch } = await joined();
  await w.deliver(ch, { type: 'grant.revoke', body: { grant: { ...grant, revision: 2, status: 'revoked' }, reason: 'peer_unpaired' } });
  ch.stop();
  const again = w.open();
  const before = w.pushes.length;
  await again.send({ type: 'list_tasks' });
  await settle();
  assert.equal(w.pushes.length, before, 'no list request under the old pair');
  await again.send({ type: 'hello' });
  await settle();
  assert.deepEqual(w.msgs.at(-1), { type: 'refused', code: 'invite.removed' });
  assert.equal(w.pushes.length, before);
  again.stop();
});

test('pushed out before the accept came (pair.remove replaced while joining): the wait ends, and nothing is asked again', async () => {
  const w = world();
  const ch = w.open();
  await ch.send({ type: 'hello' });
  await settle();
  await w.deliver(ch, { type: 'pair.remove', body: { reason: 'replaced' } });
  assert.deepEqual(w.msgs.at(-1), { type: 'refused', code: 'invite.replaced' });
  assert.equal(w.store.m.get(ENGINE_RECORD).joining, null);
  ch.stop();
});

test('a revoke a page kept from before C39 ends it as a removal at the next hello', async () => {
  const { w, ch } = await joined();
  const st = w.store.m.get(ENGINE_RECORD);
  ch.stop();
  w.store.m.set(ENGINE_RECORD, { ...st, grant: { ...st.grant, status: 'revoked' } });
  const again = w.open();
  await again.send({ type: 'hello' });
  assert.deepEqual(w.msgs.at(-1), { type: 'refused', code: 'invite.removed' });
  assert.equal(w.store.m.get(ENGINE_RECORD).pair, null);
  again.stop();
});

test('pair.remove ends it (removed, or replaced by a second device): the pair goes, and nothing more is sent', async () => {
  for (const [reason, code] of [[undefined, 'invite.removed'], ['replaced', 'invite.replaced']]) {
    const { w, ch } = await joined();
    await w.deliver(ch, { type: 'pair.remove', body: reason ? { reason } : {} });
    assert.deepEqual(w.msgs.at(-1), { type: 'refused', code }, code);
    assert.equal(w.store.m.get(ENGINE_RECORD).pair, null, code);
    const before = w.pushes.length;
    await passOne(ch);
    assert.equal(w.pushes.length, before, code);
    ch.stop();
  }
});

test('a revoke for another device is not taken', async () => {
  const { w, ch } = await joined();
  await w.deliver(ch, { type: 'grant.revoke', body: { grant: { ...grant, revision: 2, status: 'revoked', requester: 'X'.repeat(43) }, reason: '' } });
  assert.equal(w.store.m.get(ENGINE_RECORD).grant.status, 'active');
  ch.stop();
});

const cardWith = (over) => {
  const c = structuredClone(agentCard);
  Object.assign(c.capabilities.extensions[0].params, over);
  return c;
};

test('an Agent Card with the same card_revision as the one held is stale; a higher one replaces it', async () => {
  const { w, ch } = await joined();
  const same = cardWith({ card_revision: 3 });
  same.skills = [{ id: 'trip', name: 'Same revision, other words' }];
  await w.deliver(ch, { type: 'card.update', body: { cards: [same] } });
  assert.equal(cardsNow(w).cards[0].title, 'Trip planner');
  const higher = cardWith({ card_revision: 4 });
  higher.skills = [{ id: 'trip', name: 'Trip planner 2' }];
  await w.deliver(ch, { type: 'card.update', body: { cards: [higher] } });
  assert.equal(cardsNow(w).cards[0].title, 'Trip planner 2');
  ch.stop();
});

test('an Agent Card made for a newer grant revision waits for that grant', async () => {
  const { w, ch } = await joined();
  const ahead = cardWith({ grant_revision: 2, card_revision: 4 });
  ahead.skills = [{ id: 'trip', name: 'For grant 2' }];
  await w.deliver(ch, { type: 'card.update', body: { cards: [ahead] } });
  assert.equal(cardsNow(w).cards[0].title, 'Trip planner', 'the held card stays');
  await w.deliver(ch, { type: 'grant.issue', body: { grant: { ...grant, revision: 2 } } });
  assert.equal(cardsNow(w).cards[0].title, 'For grant 2');
  ch.stop();
});

// Item 865: the owner switches the card off and "Something else" off; the connector re-issues the grant at admission as
// its next revision without them and sends the cards made for it. Whichever comes first, the open page ends with no
// card and no "Something else", with no reload.
for (const order of ['the grant first', 'the card first']) {
  test(`a narrowed grant and its card (${order}): the row and Something else go`, async () => {
    const { w, ch } = await joined();
    const narrowed = { ...grant, revision: 2, agents: [{ agent_id: 'shared', skills: {}, plain_chat: 'never' }] };
    const card = cardWith({ grant_revision: 2, card_revision: 4, skills: {} });
    card.skills = [];
    const issue = { type: 'grant.issue', body: { grant: narrowed } };
    const update = { type: 'card.update', body: { cards: [card] } };
    for (const m of order === 'the grant first' ? [issue, update] : [update, issue]) await w.deliver(ch, m);
    assert.equal(w.store.m.get(ENGINE_RECORD).grant.revision, 2);
    assert.deepEqual(cardsNow(w).cards, []);
    assert.equal(cardsNow(w).somethingElse, false);
    ch.stop();
  });
}

// C51 follow-up (Randy, PR 1694): what the wire carries for a refused pass is the reason only, so the card shows what the
// reason alone gives. The refusal goes THROUGH the channel and into the page's hands view.
const HANDS_CARD = { id: 'trip', title: 'Plan a trip', pieceTitle: 'Your trip plan', sentence: [{ text: 'Plan a ' }, { gap: 'length', options: ['weekend'], value: 'weekend' }, { text: ' trip.' }] };
async function refusedThroughChannel(data) {
  const { w, ch } = await joined();
  await ch.send({ type: 'pass_card', id: 'p2', cardId: 'trip', gaps: { g0: 'x' }, notes: [] });
  await settle();
  const rpcId = w.pushes.at(-1).env.sealed.body.rpc.id;
  await w.deliver(ch, { type: 'a2a.response', body: { rpc: { jsonrpc: '2.0', id: rpcId, error: { code: -32602, message: 'refused', data } } } });
  const msg = w.msgs.find((m) => m.type === 'error');
  ch.stop();
  // The page: the same message, answering the pass the hands view sent.
  const { container } = createFakeDocument();
  const sent = [];
  const h = mountHands(container, { card: HANDS_CARD, ownerName: 'Sam', agreed: '2026-12-15', send: (m) => sent.push(m), newId: () => 'hp1', matchMedia: () => ({ matches: true }), copy: () => Promise.resolve() });
  container.querySelector('.pass').click();
  h.receive({ ...msg, replyTo: sent.at(-1).id });
  return { msg, container, h };
}

test('concurrency_limit through the channel: the code alone arrives (the grant\'s number is ignored), and the card shows Dee\'s sentence without one', async () => {
  const { msg, container, h } = await refusedThroughChannel({ reason: 'concurrency_limit', limit: 2, concurrent_tasks: 2, params: { limit: 2, concurrent_tasks: 2 } });
  assert.deepEqual(msg, { type: 'error', replyTo: 'p2', code: 'concurrency_limit' });
  assert.equal(container.querySelector('.hands-slip-text').textContent, "Sam's agent has all the cards it can take right now. Pass this one again in a little while.");
  assert.equal(h.moment().heading, 'Still with you');
  assert.equal(container.querySelector('.hands-copy-details'), null);
});

test('request_refused through the channel: the can\'t-tell-why slip, and no Copy details on a refused pass', async () => {
  const { msg, container } = await refusedThroughChannel({ reason: 'request_refused' });
  assert.equal(msg.code, 'request_refused');
  assert.equal(container.querySelector('.hands-slip-text').textContent, "Sam's agent didn't take this card, and the page can't tell why.");
  assert.equal(container.querySelector('.hands-copy-details'), null);
});

// ------------------------------------------------------------ the friend's file (C38)

const fileCard = structuredClone(agentCard);
fileCard.capabilities.extensions[0].params.skills.trip.card.files = true;
const until = async (f) => { for (let i = 0; i < 50 && !f(); i++) await settle(); assert.ok(f()); };
const DAY_MS = 86_400_000;

test('a file is checked and sealed when it is chosen: its refusal code, or its handle', async () => {
  const { w, ch } = await joined(fileCard);
  w.core.sealFile = async () => { throw Object.assign(new Error('x'), { code: 'file.kind' }); };
  const before = w.pushes.length;
  await ch.send({ type: 'seal_file', id: 'f1', file: { name: 'photo.png', bytes: new Uint8Array(3) } });
  assert.deepEqual(w.msgs.at(-1), { type: 'file_refused', replyTo: 'f1', code: 'file.kind' });
  w.core.sealFile = async () => ({ handle: 'h-out', ciphertext: new Uint8Array(56), size: 16, media_type: 'text/markdown' });
  await ch.send({ type: 'seal_file', id: 'f2', file: { name: 'notes.md', bytes: new Uint8Array(16) } });
  assert.deepEqual(w.msgs.at(-1), { type: 'file_sealed', replyTo: 'f2', file: 'h-out' });
  assert.equal(w.pushes.length, before, 'nothing sent for a chosen file');
  assert.equal(w.conn.puts.length, 0, 'nothing uploaded before the card is passed');
  ch.stop();
});

test('a pass with a file: blob.put for the owner, the PUT to the page\'s own file store, then the pass with the file\'s part after the note', async () => {
  const { w, ch } = await joined(fileCard);
  await ch.send({ type: 'seal_file', id: 'f1', file: { name: 'notes.md', bytes: new Uint8Array(16) } });
  await ch.send({ type: 'pass_card', id: 'p1', cardId: 'trip', gaps: { g0: 'x' }, notes: ['Read this.'], file: 'h-out' });
  await until(() => w.msgs.some((m) => m.type === 'task'));
  assert.deepEqual(w.conn.puts, [{ size: 56, readers: [OWNER], expiresAt: Date.UTC(2026, 11, 15, 10) + 7 * DAY_MS }]);
  assert.equal(w.fetched.length, 1);
  assert.deepEqual([w.fetched[0].url, w.fetched[0].method, w.fetched[0].body.byteLength, w.fetched[0].redirect], ['https://files.test/v1/blobs/b-1?sig=x', 'PUT', 56, 'error']);
  const parts = w.pushes.at(-1).env.sealed.body.rpc.params.message.parts;
  assert.deepEqual(parts, [{ text: 'Read this.' }, { batonly_file: 'h-out', blob_id: 'b-1', expires_at: Date.UTC(2026, 11, 15, 10) + 7 * DAY_MS }]);
  assert.equal(lastTask(w).id, 'p1');
  // Nothing of the file is stored: no handle, no bytes, no address.
  const kept = JSON.stringify(w.store.m.get(ENGINE_RECORD).cards.p1);
  assert.ok(!kept.includes('files.test') && !kept.includes('sig='), kept);
  // Passed: a second pass with the same file finds nothing.
  await ch.send({ type: 'pass_card', id: 'p2', cardId: 'trip', gaps: { g0: 'x' }, notes: [], file: 'h-out' });
  assert.deepEqual(w.msgs.at(-1), { type: 'error', replyTo: 'p2', code: 'file.unknown' });
  ch.stop();
});

test('a file where none may go is refused before anything is uploaded (card.md rule 8)', async () => {
  const { w, ch } = await joined(agentCard); // the card's switch is off
  await ch.send({ type: 'seal_file', id: 'f1', file: { name: 'notes.md', bytes: new Uint8Array(16) } });
  const before = w.pushes.length;
  await ch.send({ type: 'pass_card', id: 'p1', cardId: 'trip', gaps: { g0: 'x' }, notes: [], file: 'h-out' });
  assert.deepEqual(w.msgs.at(-1), { type: 'error', replyTo: 'p1', code: 'card_file_not_allowed' });
  await ch.send({ type: 'pass_card', id: 'p2', cardId: 'something-else', text: 'Hi', notes: [], file: 'h-out' });
  assert.deepEqual(w.msgs.at(-1), { type: 'error', replyTo: 'p2', code: 'card_file_not_allowed' });
  assert.equal(w.pushes.length, before);
  assert.equal(w.conn.puts.length, 0);
  ch.stop();
});

test('a file that could not be sent: the relay\'s code or relay.transfer, the card not passed and nothing pushed', async () => {
  const { w, ch } = await joined(fileCard);
  await ch.send({ type: 'seal_file', id: 'f1', file: { name: 'notes.md', bytes: new Uint8Array(16) } });
  const before = w.pushes.length;
  const tryPass = async (id) => {
    await ch.send({ type: 'pass_card', id, cardId: 'trip', gaps: { g0: 'x' }, notes: [], file: 'h-out' });
    await until(() => w.msgs.some((m) => m.type === 'error' && m.replyTo === id));
    return w.msgs.find((m) => m.type === 'error' && m.replyTo === id).code;
  };
  w.conn.putAnswer = () => Promise.reject(Object.assign(new Error('q'), { code: 'relay.quota_exceeded' }));
  assert.equal(await tryPass('p1'), 'relay.quota_exceeded');
  w.conn.putAnswer = () => Promise.reject(Object.assign(new Error('n'), { code: 'relay.not_allowed' }));
  assert.equal(await tryPass('p2'), 'relay.not_allowed');
  w.conn.putAnswer = (a) => Promise.resolve({ op: 'ok', blob_id: 'b-1', url: 'https://files.test/x', method: 'PUT', expires_at: a.expiresAt });
  w.net.fetch = async () => { throw new TypeError('network'); };
  assert.equal(await tryPass('p3'), 'relay.transfer');
  w.net.fetch = async () => new Response(null, { status: 403 });
  assert.equal(await tryPass('p4'), 'relay.transfer');
  // A slot on any other origin than the page's file store is never fetched.
  let fetchedOther = false;
  w.net.fetch = async () => { fetchedOther = true; return new Response(null); };
  w.conn.putAnswer = (a) => Promise.resolve({ op: 'ok', blob_id: 'b-1', url: 'https://elsewhere.test/x', method: 'PUT', expires_at: a.expiresAt });
  assert.equal(await tryPass('p5'), 'relay.bad_url');
  assert.equal(fetchedOther, false);
  assert.equal(w.pushes.length, before);
  assert.deepEqual(Object.keys(w.store.m.get(ENGINE_RECORD).cards), []);
  // The file is still the friend's: the next try passes it.
  w.conn.putAnswer = (a) => Promise.resolve({ op: 'ok', blob_id: 'b-2', url: 'https://files.test/y', method: 'PUT', expires_at: a.expiresAt });
  w.net.fetch = async () => new Response(null, { status: 200 });
  await ch.send({ type: 'pass_card', id: 'p6', cardId: 'trip', gaps: { g0: 'x' }, notes: [], file: 'h-out' });
  await until(() => w.msgs.some((m) => m.type === 'task' && m.task.id === 'p6'));
  ch.stop();
});

test('drop_file lets a chosen file go: the core forgets it, and a pass with it finds nothing', async () => {
  const { w, ch } = await joined(fileCard);
  await ch.send({ type: 'seal_file', id: 'f1', file: { name: 'notes.md', bytes: new Uint8Array(16) } });
  await ch.send({ type: 'drop_file', file: 'h-out' });
  assert.ok(w.calls.some(([op, a]) => op === 'file_forget' && a.handle === 'h-out'));
  await ch.send({ type: 'pass_card', id: 'p1', cardId: 'trip', gaps: { g0: 'x' }, notes: [], file: 'h-out' });
  assert.deepEqual(w.msgs.at(-1), { type: 'error', replyTo: 'p1', code: 'file.unknown' });
  ch.stop();
});

/** A card passed and come back done with a piece that is a file (C25), its part as the core's `open` leaves it. */
// 4 bytes of text: sealed, 24 + 16 + 4 = 44 bytes (envelope.md § Large payloads and blobs).
const BLOB_META = { [TASK_EXT]: { blob: { id: 'b-9', size: 4 } } };
async function filePiece(part = { url: 'batonly-blob:b-9', filename: 's.md', mediaType: 'text/markdown', batonly_file: 'h-in', metadata: BLOB_META }, opts = {}) {
  const j = await joined(fileCard, opts);
  await j.ch.send({ type: 'pass_card', id: 'p1', cardId: 'trip', gaps: { g0: 'x' }, notes: [] });
  await settle();
  const ctx = j.w.pushes.at(-1).env.sealed.body.rpc.params.message.contextId;
  await j.w.deliver(j.ch, { type: 'a2a.event', body: { event: { task: { id: 't1', contextId: ctx, status: { state: 'TASK_STATE_COMPLETED' }, artifacts: [{ artifactId: 'a1', parts: [part] }] } } } });
  return j;
}
const fileReply = (w) => w.msgs.filter((m) => m.type === 'file').at(-1);

test('a piece that is a file: the version names it, never its handle; open_file gets it, checks it whole, and gives its text', async () => {
  const { w, ch } = await filePiece();
  const v = lastTask(w).versions[0];
  assert.deepEqual(v.file, { name: 's.md', mediaType: 'text/markdown', refused: null });
  assert.ok(!JSON.stringify(lastTask(w)).includes('h-in'), 'the core\'s handle stays in the channel');
  await ch.send({ type: 'open_file', id: 'p1', version: 1 });
  await until(() => fileReply(w));
  assert.deepEqual(w.conn.gets, ['b-9']);
  assert.deepEqual([w.fetched.at(-1).url, w.fetched.at(-1).method], ['https://files.test/v1/blobs/b-9?sig=y', 'GET']);
  assert.ok(w.calls.some(([op, h, n]) => op === 'openFile' && h === 'h-in' && n === 44));
  assert.deepEqual(fileReply(w), { type: 'file', replyTo: 'p1', version: 1, name: 's.md', mediaType: 'text/markdown', text: 'Sum.' });
  ch.stop();
});

test('a piece that is a file the page will not open: the core\'s refusal, with nothing fetched', async () => {
  const { w, ch } = await filePiece({ url: 'batonly-blob:b-9', filename: 'big.txt', mediaType: 'text/plain', batonly_file_refused: 'file.too_large' });
  assert.deepEqual(lastTask(w).versions[0].file, { name: 'big.txt', mediaType: 'text/plain', refused: 'file.too_large' });
  await ch.send({ type: 'open_file', id: 'p1', version: 1 });
  assert.deepEqual(fileReply(w), { type: 'file', replyTo: 'p1', version: 1, code: 'file.too_large' });
  assert.deepEqual(w.conn.gets, []);
  await ch.send({ type: 'open_file', id: 'p1', version: 2 });
  assert.equal(fileReply(w).code, 'file.unknown');
  ch.stop();
});

test('a file no longer at the relay, one that does not arrive whole, one that is not text', async () => {
  const { w, ch } = await filePiece();
  const ask = async () => { w.msgs.length = 0; await ch.send({ type: 'open_file', id: 'p1', version: 1 }); await until(() => fileReply(w)); return fileReply(w); };
  w.conn.getAnswer = () => Promise.reject(Object.assign(new Error('gone'), { code: 'relay.not_found' }));
  assert.equal((await ask()).code, 'relay.not_found');
  // A size the reference does not name is refused before anything is downloaded.
  const before = w.fetched.length;
  w.conn.getAnswer = () => Promise.resolve({ op: 'ok', url: 'https://files.test/z', size: 1_500_000_000 });
  assert.equal((await ask()).code, 'file.integrity');
  assert.equal(w.fetched.length, before);
  w.conn.getAnswer = () => Promise.resolve({ op: 'ok', url: 'https://files.test/z', size: 44 });
  w.net.answer = () => new Response(new Uint8Array(45));
  assert.equal((await ask()).code, 'relay.transfer', 'longer than the relay said');
  w.net.answer = () => new Response(new Uint8Array(44));
  w.core.opened = () => { throw Object.assign(new Error('x'), { code: 'file.integrity' }); };
  assert.equal((await ask()).code, 'file.integrity');
  w.core.opened = () => ({ name: 'chart.png', media_type: 'image/png', size: 3, bytes: new Uint8Array(3), text: null });
  assert.deepEqual(await ask(), { type: 'file', replyTo: 'p1', version: 1, name: 'chart.png', mediaType: 'image/png', text: null });
  ch.stop();
});

test('after a reload the file is opened again from its kept envelope (file_reopen), never from the page\'s store of a key', async () => {
  const { w, ch } = await filePiece();
  const kept = w.store.m.get(ENGINE_RECORD).fileEnvelopes;
  assert.equal(kept.length, 1);
  assert.deepEqual(kept[0].blobIds, ['b-9']);
  // The core of a reloaded page holds no handle any more.
  w.core.opened = (h) => {
    if (h === 'h-in') throw Object.assign(new Error('x'), { code: 'file.unknown' });
    return { name: 's.md', media_type: 'text/markdown', size: 4, bytes: new Uint8Array(4), text: 'Sum again.' };
  };
  w.core.reopened = (a) => { assert.equal(a.envelope, kept[0].envelope); return { files: [{ url: 'batonly-blob:b-9', batonly_file: 'h-new' }] }; };
  // The same file in a later envelope replaces the kept one; it is never kept twice.
  assert.equal(w.store.m.get(ENGINE_RECORD).fileEnvelopes.length, 1);
  await ch.send({ type: 'open_file', id: 'p1', version: 1 });
  await until(() => fileReply(w));
  assert.equal(fileReply(w).text, 'Sum again.');
  assert.ok(w.calls.some(([op, h]) => op === 'openFile' && h === 'h-new'));
  ch.stop();
});

test('a file uploaded for a pass that did not go is deleted at the relay; so is one whose upload failed', async () => {
  const { w, ch } = await joined(fileCard);
  await ch.send({ type: 'seal_file', id: 'f1', file: { name: 'notes.md', bytes: new Uint8Array(16) } });
  // The grant is revoked while the file uploads: the pass is refused, the file deleted.
  let release;
  w.net.fetch = (u, init) => new Promise((ok) => { release = () => ok(new Response(null, { status: 200 })); });
  await ch.send({ type: 'pass_card', id: 'p1', cardId: 'trip', gaps: { g0: 'x' }, notes: [], file: 'h-out' });
  await until(() => release);
  await w.deliver(ch, { type: 'grant.revoke', body: { grant: { ...grant, revision: 2, status: 'revoked' } } });
  release();
  await until(() => w.msgs.some((m) => m.type === 'error' && m.replyTo === 'p1'));
  assert.equal(w.msgs.find((m) => m.type === 'error' && m.replyTo === 'p1').code, 'grant_revoked');
  await until(() => w.conn.deletes.length === 1);
  assert.deepEqual(w.conn.deletes, ['b-1']);
  ch.stop();
  const j = await joined(fileCard);
  await j.ch.send({ type: 'seal_file', id: 'f1', file: { name: 'notes.md', bytes: new Uint8Array(16) } });
  j.w.net.fetch = async () => new Response(null, { status: 500 });
  await j.ch.send({ type: 'pass_card', id: 'p2', cardId: 'trip', gaps: { g0: 'x' }, notes: [], file: 'h-out' });
  await until(() => j.w.msgs.some((m) => m.type === 'error' && m.replyTo === 'p2'));
  await until(() => j.w.conn.deletes.length === 1);
  j.ch.stop();
});

test('stop() ends a transfer still running: no reply comes after it', async () => {
  const { w, ch } = await filePiece();
  let aborted = false;
  w.net.fetch = (u, init) => new Promise((ok, fail) => init.signal.addEventListener('abort', () => { aborted = true; fail(init.signal.reason); }));
  await ch.send({ type: 'open_file', id: 'p1', version: 1 });
  await until(() => w.fetched.length >= 0 && w.conn.gets.length === 1);
  await settle();
  ch.stop();
  await until(() => aborted);
  await settle();
  assert.equal(fileReply(w), undefined);
});

// C39 ("Your cards"): each card's name, and when it came into the hand it is in now.
test('a passed card carries its name and its times: passed, a state change (the event\'s time, never ahead of the page), not a heartbeat', async () => {
  const { w, ch } = await joined();
  await passOne(ch, 'c1');
  await settle();
  let t = lastTask(w);
  assert.equal(t.title, 'Trip planner', 'the card\'s name as the list showed it');
  assert.equal(t.state, 'waiting');
  assert.equal(t.since, '2026-12-15T10:00:00.000Z', 'passed at the page\'s clock');
  const ctx = w.pushes.at(-1).env.sealed.body.rpc.params.message.contextId;
  const ev = (state, ts) => ({ type: 'a2a.event', body: { event: { statusUpdate: { taskId: 'k1', contextId: ctx, status: { state: `TASK_STATE_${state}`, timestamp: ts }, metadata: { [TASK_EXT]: {} } } } } });
  await w.deliver(ch, ev('WORKING', '2026-12-15T09:40:00Z'));
  t = lastTask(w);
  assert.equal(t.state, 'working');
  assert.equal(t.since, '2026-12-15T09:40:00.000Z');
  await w.deliver(ch, ev('WORKING', '2026-12-15T09:55:00Z')); // a heartbeat
  assert.equal(lastTask(w).since, '2026-12-15T09:40:00.000Z', 'a heartbeat does not move it');
  await w.deliver(ch, ev('COMPLETED', '2026-12-15T11:00:00Z')); // ahead of the page's clock
  t = lastTask(w);
  assert.equal(t.state, 'done');
  assert.equal(t.since, '2026-12-15T10:00:00.000Z', 'never later than the page\'s clock');
  ch.stop();
});

test('a card back for more than 30 days is dropped at the next start; one back for less stays', async () => {
  const { w, ch } = await joined();
  ch.stop();
  const st = w.store.m.get(ENGINE_RECORD);
  const back = (id, at) => ({ id, cardId: 'trip', title: 'Trip', contextId: `ctx-${id}`, tasks: [{ id: `k-${id}`, state: 'TASK_STATE_COMPLETED', changedAt: at, meta: {}, message: null, artifacts: [] }], pending: null });
  w.store.m.set(ENGINE_RECORD, { ...st, cards: { old: back('old', '2026-11-14T09:00:00Z'), recent: back('recent', '2026-11-16T09:00:00Z'), out: { id: 'out', cardId: 'trip', contextId: 'c-out', tasks: [], pending: null, passedAt: '2026-10-01T00:00:00Z' } } });
  const again = w.open();
  await again.send({ type: 'list_tasks' });
  await settle();
  const own = w.msgs.filter((m) => m.type === 'tasks').at(-1);
  assert.equal(own.local, true, 'this browser\'s own copy says so');
  assert.deepEqual(own.tasks.map((x) => x.id).sort(), ['out', 'recent'], 'a card still waiting is never dropped');
  assert.equal(Object.hasOwn(w.store.m.get(ENGINE_RECORD).cards, 'old'), false);
  again.stop();
});


// ------------------------------------------------------------ X12b: progress, cancel and retry (friend's file)

function fakeXhr() {
  const instances = [];
  class FakeXhr {
    constructor() {
      this.upload = {};
      this.status = 0;
      this.headers = {};
      this.aborted = false;
      instances.push(this);
    }
    open(method, url) { this.method = method; this.url = url; this.responseURL = url; }
    setRequestHeader(k, v) { this.headers[k] = v; }
    send(body) { this.body = body; }
    abort() { if (this.aborted) return; this.aborted = true; this.onabort?.(); }
    progress(loaded, total) { this.upload.onprogress?.({ lengthComputable: true, loaded, total }); }
    respond(status = 200) { this.status = status; this.onload?.(); }
    fail() { this.onerror?.(); }
  }
  return { XHR: FakeXhr, instances };
}

test('X12b: sealing progress is reported in chunks (never content) and the core answer comes last', async () => {
  const { w, ch } = await joined(fileCard);
  const size = 600 * 1024;
  const data = new Uint8Array(size).fill(7);
  const file = {
    name: 'big.bin',
    size,
    async arrayBuffer() { return data.buffer; },
    slice(a, b) { const part = data.slice(a, b); return { async arrayBuffer() { return part.buffer; } }; },
  };
  w.core.sealFile = async (f) => {
    const buf = new Uint8Array(await f.arrayBuffer());
    assert.equal(f.name, 'big.bin');
    assert.equal(buf.byteLength, size);
    return { handle: 'h-big', ciphertext: new Uint8Array(56), size, media_type: 'application/octet-stream' };
  };
  w.msgs.length = 0;
  await ch.send({ type: 'seal_file', id: 'fs', file });
  const progress = w.msgs.filter((m) => m.type === 'file_progress' && m.replyTo === 'fs');
  assert.ok(progress.length >= 4, JSON.stringify(progress));
  assert.ok(progress.every((m) => m.phase === 'sealing' && m.total === size));
  assert.deepEqual(progress.map((m) => m.loaded), [...progress.map((m) => m.loaded)].sort((a, b) => a - b));
  assert.equal(progress[0].loaded, 0);
  assert.equal(progress.at(-1).loaded, size);
  assert.deepEqual(w.msgs.at(-1), { type: 'file_sealed', replyTo: 'fs', file: 'h-big' });
  assert.equal(JSON.stringify(progress).includes('big.bin'), false, 'progress names no file and carries no bytes');
  ch.stop();
});

test('X12b: upload progress, cancel stops the PUT and deletes the blob, and passing again retries the same sealed file', async () => {
  const xhr = fakeXhr();
  const { w, ch } = await joined(fileCard, { xhr: xhr.XHR });
  await ch.send({ type: 'seal_file', id: 'f1', file: { name: 'video.mp4', bytes: new Uint8Array(16) } });
  const before = w.pushes.length;
  await ch.send({ type: 'pass_card', id: 'p1', cardId: 'trip', gaps: { g0: 'x' }, notes: [], file: 'h-out' });
  await until(() => xhr.instances.length === 1);
  const first = xhr.instances[0];
  assert.deepEqual([first.method, first.url, first.headers['Content-Type']], ['PUT', 'https://files.test/v1/blobs/b-1?sig=x', 'application/octet-stream']);
  first.progress(28, 56);
  await settle();
  assert.ok(w.msgs.some((m) => m.type === 'file_progress' && m.replyTo === 'p1' && m.phase === 'uploading' && m.loaded === 28 && m.total === 56), JSON.stringify(w.msgs.slice(-4)));
  await ch.send({ type: 'cancel_upload', id: 'p1' });
  await until(() => w.msgs.some((m) => m.type === 'error' && m.replyTo === 'p1'));
  assert.equal(first.aborted, true);
  assert.deepEqual(w.msgs.find((m) => m.type === 'error' && m.replyTo === 'p1'), { type: 'error', replyTo: 'p1', code: 'file.cancelled' });
  await until(() => w.conn.deletes.length === 1);
  assert.deepEqual(w.conn.deletes, ['b-1']);
  assert.equal(w.pushes.length, before, 'nothing of the pass went out');
  assert.equal(w.store.m.get(ENGINE_RECORD).cards.p1, undefined);
  // Retry: the same handle uploads again, without sealing the file a second time.
  w.conn.putAnswer = (a) => Promise.resolve({ op: 'ok', blob_id: 'b-2', url: 'https://files.test/v1/blobs/b-2?sig=y', method: 'PUT', expires_at: a.expiresAt });
  await ch.send({ type: 'pass_card', id: 'p2', cardId: 'trip', gaps: { g0: 'x' }, notes: [], file: 'h-out' });
  await until(() => xhr.instances.length === 2);
  const second = xhr.instances[1];
  second.progress(56, 56);
  second.respond(200);
  await until(() => w.msgs.some((m) => m.type === 'task' && m.task.id === 'p2'));
  assert.equal(w.calls.filter(([op]) => op === 'sealFile').length, 1);
  const parts = w.pushes.at(-1).env.sealed.body.rpc.params.message.parts;
  assert.deepEqual(parts, [{ batonly_file: 'h-out', blob_id: 'b-2', expires_at: Date.UTC(2026, 11, 15, 10) + 7 * DAY_MS }]);
  // A cancel for an unknown pass changes nothing.
  await ch.send({ type: 'cancel_upload', id: 'nope' });
  ch.stop();
});

test('X12b: a network failure keeps the sealed file for the next pass and names no address', async () => {
  const xhr = fakeXhr();
  const { w, ch } = await joined(fileCard, { xhr: xhr.XHR });
  await ch.send({ type: 'seal_file', id: 'f1', file: { name: 'a.bin', bytes: new Uint8Array(16) } });
  await ch.send({ type: 'pass_card', id: 'p1', cardId: 'trip', gaps: { g0: 'x' }, notes: [], file: 'h-out' });
  await until(() => xhr.instances.length === 1);
  xhr.instances[0].fail();
  await until(() => w.msgs.some((m) => m.type === 'error' && m.replyTo === 'p1'));
  const err = w.msgs.find((m) => m.type === 'error' && m.replyTo === 'p1');
  assert.equal(err.code, 'relay.transfer');
  assert.ok(!JSON.stringify(err).includes('files.test'));
  await until(() => w.conn.deletes.length === 1);
  // Still chosen: the next pass uses the same sealed handle.
  await ch.send({ type: 'pass_card', id: 'p2', cardId: 'trip', gaps: { g0: 'x' }, notes: [], file: 'h-out' });
  await until(() => xhr.instances.length === 2);
  xhr.instances[1].respond(200);
  await until(() => w.msgs.some((m) => m.type === 'task' && m.task.id === 'p2'));
  assert.equal(w.calls.filter(([op]) => op === 'sealFile').length, 1);
  ch.stop();
});


// ------------------------------------------------------------ X12c: timeouts, stalls, progress edges and cleanup

const delay = (ms) => new Promise((r) => setTimeout(r, ms));
const waitFor = async (f, ms = 2000) => {
  const end = Date.now() + ms;
  while (!f()) {
    if (Date.now() > end) throw new Error('timed out waiting');
    await delay(5);
  }
};

test('X12c: an upload past its whole-time limit is stopped as relay.transfer_timeout, its blob deleted, and the sealed file retries', async () => {
  const xhr = fakeXhr();
  const { w, ch } = await joined(fileCard, { xhr: xhr.XHR, timing: { fileSendMs: 400, fileStallMs: 0 } });
  await ch.send({ type: 'seal_file', id: 'f1', file: { name: 'notes.md', bytes: new Uint8Array(16) } });
  const before = w.pushes.length;
  await ch.send({ type: 'pass_card', id: 'p1', cardId: 'trip', gaps: { g0: 'x' }, notes: [], file: 'h-out' });
  await waitFor(() => xhr.instances.length === 1);
  assert.ok(w.msgs.some((m) => m.type === 'file_progress' && m.replyTo === 'p1' && m.phase === 'uploading' && m.loaded === 0 && m.total === 56));
  await waitFor(() => w.msgs.some((m) => m.type === 'error' && m.replyTo === 'p1'));
  const err = w.msgs.find((m) => m.type === 'error' && m.replyTo === 'p1');
  assert.deepEqual(err, { type: 'error', replyTo: 'p1', code: 'relay.transfer_timeout' });
  assert.equal(xhr.instances[0].aborted, true);
  await waitFor(() => w.conn.deletes.length === 1);
  assert.deepEqual(w.conn.deletes, ['b-1']);
  assert.equal(w.pushes.length, before, 'nothing of the pass went out');
  assert.equal(w.store.m.get(ENGINE_RECORD).cards.p1, undefined);
  // The same sealed file passes on retry; it is not sealed a second time.
  w.conn.putAnswer = (a) => Promise.resolve({ op: 'ok', blob_id: 'b-2', url: 'https://files.test/v1/blobs/b-2?sig=y', method: 'PUT', expires_at: a.expiresAt });
  await ch.send({ type: 'pass_card', id: 'p2', cardId: 'trip', gaps: { g0: 'x' }, notes: [], file: 'h-out' });
  await waitFor(() => xhr.instances.length === 2);
  xhr.instances[1].respond(200);
  await waitFor(() => w.msgs.some((m) => m.type === 'task' && m.task.id === 'p2'));
  assert.equal(w.calls.filter(([op]) => op === 'sealFile').length, 1);
  ch.stop();
});

test('X12c: an upload that stops sending bytes stalls out as relay.transfer_timeout, cleans up, and retries', async () => {
  const xhr = fakeXhr();
  const { w, ch } = await joined(fileCard, { xhr: xhr.XHR, timing: { fileSendMs: 5000, fileStallMs: 400 } });
  await ch.send({ type: 'seal_file', id: 'f1', file: { name: 'notes.md', bytes: new Uint8Array(16) } });
  await ch.send({ type: 'pass_card', id: 'p1', cardId: 'trip', gaps: { g0: 'x' }, notes: [], file: 'h-out' });
  await waitFor(() => xhr.instances.length === 1);
  xhr.instances[0].progress(28, 56);
  assert.ok(w.msgs.some((m) => m.type === 'file_progress' && m.replyTo === 'p1' && m.phase === 'uploading' && m.loaded === 28 && m.total === 56));
  await waitFor(() => w.msgs.some((m) => m.type === 'error' && m.replyTo === 'p1'));
  assert.deepEqual(w.msgs.find((m) => m.type === 'error' && m.replyTo === 'p1'), { type: 'error', replyTo: 'p1', code: 'relay.transfer_timeout' });
  assert.equal(xhr.instances[0].aborted, true);
  await waitFor(() => w.conn.deletes.length === 1);
  assert.deepEqual(w.conn.deletes, ['b-1']);
  // Retry moves bytes and finishes.
  w.conn.putAnswer = (a) => Promise.resolve({ op: 'ok', blob_id: 'b-2', url: 'https://files.test/v1/blobs/b-2?sig=y', method: 'PUT', expires_at: a.expiresAt });
  await ch.send({ type: 'pass_card', id: 'p2', cardId: 'trip', gaps: { g0: 'x' }, notes: [], file: 'h-out' });
  await waitFor(() => xhr.instances.length === 2);
  xhr.instances[1].progress(56, 56);
  xhr.instances[1].respond(200);
  await waitFor(() => w.msgs.some((m) => m.type === 'task' && m.task.id === 'p2'));
  assert.equal(w.calls.filter(([op]) => op === 'sealFile').length, 1);
  ch.stop();
});

test('X12c: cancel while blob.put waits answers file.cancelled, sends no PUT, deletes nothing, and frees the pass ID', async () => {
  const xhr = fakeXhr();
  const { w, ch } = await joined(fileCard, { xhr: xhr.XHR });
  await ch.send({ type: 'seal_file', id: 'f1', file: { name: 'notes.md', bytes: new Uint8Array(16) } });
  let signal = null;
  w.conn.putAnswer = (a, o) => new Promise((ok, fail) => {
    signal = o?.signal;
    o?.signal?.addEventListener('abort', () => fail(o.signal.reason), { once: true });
  });
  await ch.send({ type: 'pass_card', id: 'p1', cardId: 'trip', gaps: { g0: 'x' }, notes: [], file: 'h-out' });
  await waitFor(() => signal !== null);
  await ch.send({ type: 'cancel_upload', id: 'p1' });
  await waitFor(() => w.msgs.some((m) => m.type === 'error' && m.replyTo === 'p1'));
  assert.deepEqual(w.msgs.find((m) => m.type === 'error' && m.replyTo === 'p1'), { type: 'error', replyTo: 'p1', code: 'file.cancelled' });
  assert.equal(signal.aborted, true);
  assert.equal(xhr.instances.length, 0, 'no PUT started');
  assert.equal(w.conn.deletes.length, 0, 'no slot to delete');
  // The pass ID is free again and the sealed file still goes.
  w.conn.putAnswer = (a) => Promise.resolve({ op: 'ok', blob_id: 'b-2', url: 'https://files.test/v1/blobs/b-2?sig=y', method: 'PUT', expires_at: a.expiresAt });
  await ch.send({ type: 'pass_card', id: 'p1', cardId: 'trip', gaps: { g0: 'x' }, notes: [], file: 'h-out' });
  await waitFor(() => xhr.instances.length === 1);
  xhr.instances[0].respond(200);
  await waitFor(() => w.msgs.some((m) => m.type === 'task' && m.task.id === 'p1'));
  ch.stop();
});

test('X12c: upload progress is clamped, monotonic, and never corrupts the final total', async () => {
  const xhr = fakeXhr();
  const { w, ch } = await joined(fileCard, { xhr: xhr.XHR });
  await ch.send({ type: 'seal_file', id: 'f1', file: { name: 'notes.md', bytes: new Uint8Array(16) } });
  w.msgs.length = 0;
  await ch.send({ type: 'pass_card', id: 'p1', cardId: 'trip', gaps: { g0: 'x' }, notes: [], file: 'h-out' });
  await waitFor(() => xhr.instances.length === 1);
  const first = xhr.instances[0];
  first.progress(-5, 56);
  first.progress(28, 56);
  first.progress(NaN, 56);
  first.progress(10, 56); // backwards
  first.progress(999, 56); // over the total
  first.respond(200);
  await waitFor(() => w.msgs.some((m) => m.type === 'task' && m.task.id === 'p1'));
  const seen = w.msgs.filter((m) => m.type === 'file_progress' && m.replyTo === 'p1').map((m) => [m.phase, m.loaded, m.total]);
  assert.deepEqual(seen, [['uploading', 0, 56], ['uploading', 28, 56], ['uploading', 56, 56]]);
  ch.stop();
});

test('X12c: an empty file sealing reports one 0/0 progress and then the sealed handle', async () => {
  const { w, ch } = await joined(fileCard);
  w.core.sealFile = async (f) => {
    assert.equal(f.name, 'empty.txt');
    assert.equal((await f.arrayBuffer()).byteLength, 0);
    return { handle: 'h-empty', ciphertext: new Uint8Array(40), size: 0, media_type: 'text/plain' };
  };
  w.msgs.length = 0;
  await ch.send({ type: 'seal_file', id: 'f0', file: { name: 'empty.txt', size: 0, async arrayBuffer() { return new ArrayBuffer(0); }, slice() { return { async arrayBuffer() { return new ArrayBuffer(0); } }; } } });
  assert.deepEqual(w.msgs.filter((m) => m.type === 'file_progress'), [{ type: 'file_progress', replyTo: 'f0', phase: 'sealing', loaded: 0, total: 0 }]);
  assert.deepEqual(w.msgs.at(-1), { type: 'file_sealed', replyTo: 'f0', file: 'h-empty' });
  ch.stop();
});

test('X12c: opening a file that never answers stops at the open limit as relay.transfer_timeout, with no late reply', async () => {
  const { w, ch } = await filePiece(undefined, { timing: { fileOpenMs: 300, fileStallMs: 0 } });
  w.msgs.length = 0;
  w.net.fetch = () => new Promise(() => {});
  await ch.send({ type: 'open_file', id: 'p1', version: 1 });
  await waitFor(() => fileReply(w));
  assert.deepEqual(fileReply(w), { type: 'file', replyTo: 'p1', version: 1, code: 'relay.transfer_timeout' });
  await delay(150);
  assert.equal(w.msgs.filter((m) => m.type === 'file').length, 1, 'one reply only');
  ch.stop();
});

test('X12c: stop() aborts an upload still running and emits no reply for it', async () => {
  const xhr = fakeXhr();
  const { w, ch } = await joined(fileCard, { xhr: xhr.XHR });
  await ch.send({ type: 'seal_file', id: 'f1', file: { name: 'notes.md', bytes: new Uint8Array(16) } });
  await ch.send({ type: 'pass_card', id: 'p1', cardId: 'trip', gaps: { g0: 'x' }, notes: [], file: 'h-out' });
  await waitFor(() => xhr.instances.length === 1);
  w.msgs.length = 0;
  ch.stop();
  xhr.instances[0].progress(10, 56);
  await waitFor(() => xhr.instances[0].aborted);
  await delay(30);
  assert.deepEqual(w.msgs, [], 'nothing is said after stop');
  assert.ok(w.calls.some(([op, a]) => op === 'file_forget' && a.handle === 'h-out'), 'the sealed handle is let go');
  ch.stop();
});


test('X12c: stop() while seal_file awaits lets the late handle go and says nothing', async () => {
  const { w, ch } = await joined(fileCard);
  let finish = null;
  w.core.sealFile = () => new Promise((ok) => { finish = ok; });
  const pending = ch.send({ type: 'seal_file', id: 'fs', file: { name: 'late.md', bytes: new Uint8Array(4) } });
  await waitFor(() => finish !== null);
  ch.stop();
  w.msgs.length = 0;
  finish({ handle: 'h-late', ciphertext: new Uint8Array(40), size: 4, media_type: 'text/markdown' });
  await pending;
  assert.deepEqual(w.msgs, [], 'nothing is emitted after stop');
  assert.ok(w.calls.some(([op, a]) => op === 'file_forget' && a.handle === 'h-late'), 'the late handle is forgotten');
});
