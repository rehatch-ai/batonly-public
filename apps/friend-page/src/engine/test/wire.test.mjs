// The real engine's messages as the page reads and writes them (C67): the protocol's own examples in, the stand-in's
// shapes out.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { moment } from '../../hands/moment.mjs';
import {
  SOMETHING_ELSE_ID, TASK_EXT, answerBody, blobIdOf, cancelBody, cardsMessage, cardsRefusal, causeOf, changeBody, fileParts, listBody,
  noteOf, pageTask, passBody, snapshotOf, uuidv7,
} from '../wire.mjs';

const example = (name) => JSON.parse(readFileSync(new URL(`../../../../../docs/protocol/examples/${name}`, import.meta.url), 'utf8'));

// The cards extension (agent-card-extension.cards.valid.json) inside an Agent Card, and a grant at admission for it.
const ext = example('agent-card-extension.cards.valid.json');
const agentCard = {
  name: "Sam's agent",
  skills: [
    { id: 'trip-planner', name: 'Trip planner', description: 'Plans trips' },
    { id: 'summarise', name: 'Summarise', description: 'Summarises' },
  ],
  capabilities: { extensions: [{ uri: 'https://batonly.ai/ext/compute/v1', params: ext }] },
};
const grant = {
  grant_id: ext.grant_id,
  revision: 1,
  agents: [{ agent_id: ext.agent_id, skills: { 'trip-planner': 'auto', summarise: 'never' }, default_skill_policy: 'never', plain_chat: 'auto' }],
};
const rand = (n) => new Uint8Array(n).fill(0xab);
const ids = { rpcId: 'r1', messageId: 'm1', contextId: 'c1' };

test('the cards are the Agent Card\'s, as the grant allows them', () => {
  const m = cardsMessage(agentCard, grant, 'Sam');
  assert.equal(m.type, 'cards');
  assert.equal(m.ownerName, 'Sam');
  assert.equal(m.somethingElse, true);
  assert.equal(m.cardRevision, ext.card_revision);
  // summarise is `never` in the grant: the grant wins.
  assert.deepEqual(m.cards.map((c) => c.id), ['trip-planner']);
  const trip = m.cards[0];
  assert.equal(trip.title, 'Trip planner');
  assert.equal(trip.allowsFile, false);
  assert.deepEqual(trip.sentence, [
    { text: 'Use Trip planner for ' },
    { gap: 'g0', hint: 'what you need', options: [], value: 'a weekend by the sea' },
    { text: '.' },
  ]);
  // "Something else" off when the grant's plain_chat is never; another grant's card is not this friend's.
  assert.equal(cardsMessage(agentCard, { ...grant, agents: [{ ...grant.agents[0], plain_chat: 'never' }] }, null).somethingElse, false);
  assert.equal(cardsMessage(agentCard, { ...grant, grant_id: 'other' }, null), null);
});

test('an owner who lends no skill: the connector leaves `skills` out, and that card offers no skill card (#861)', () => {
  const noSkills = structuredClone(agentCard);
  noSkills.skills = [];
  const p = noSkills.capabilities.extensions[0].params;
  delete p.skills;
  const lendsNothing = { ...grant, agents: [{ ...grant.agents[0], skills: {} }] };
  const m = cardsMessage(noSkills, lendsNothing, 'Sam');
  assert.deepEqual(m.cards, []);
  assert.equal(m.somethingElse, true, '"Something else" as the grant says');
  assert.equal(cardsMessage(noSkills, { ...lendsNothing, agents: [{ ...lendsNothing.agents[0], plain_chat: 'never' }] }, null).somethingElse, false);
  // No check removed: every other shape is still refused.
  const shaped = (f) => { const c = structuredClone(noSkills); f(c.capabilities.extensions[0].params); return c; };
  for (const bad of [[], 'trip-planner', null, 1, true]) {
    assert.equal(cardsMessage(shaped((q) => { q.skills = bad; }), lendsNothing, null), null, `skills ${JSON.stringify(bad)}`);
  }
  for (const bad of [[], 'x', null, 1, true]) {
    assert.equal(cardsMessage(shaped((q) => { q.cards = bad; }), lendsNothing, null), null, `cards ${JSON.stringify(bad)}`);
  }
  // No `cards` member: not offered as cards yet (Tess's Hermes finding), read with no skill cards.
  assert.deepEqual(cardsMessage(shaped((q) => { delete q.cards; }), lendsNothing, null).cards, [], 'no cards member');
  assert.equal(cardsMessage(noSkills, { ...lendsNothing, grant_id: 'other' }, null), null, 'another grant');
  assert.equal(cardsMessage(shaped((q) => { q.agent_id = 'other'; }), lendsNothing, null), null, 'another agent');
  assert.equal(cardsMessage(shaped((q) => { q.grant_revision = 2; }), lendsNothing, null), null, 'a newer grant revision');
});

test('why a verified card offers nothing, as a code (#861, case 2)', () => {
  const shaped = (f) => { const c = structuredClone(agentCard); f(c.capabilities.extensions[0].params, c); return c; };
  assert.equal(cardsRefusal(agentCard, grant), null);
  assert.equal(cardsRefusal(shaped((p) => { delete p.skills; }), grant), null, 'the zero-skill card is read');
  assert.equal(cardsRefusal(agentCard, { ...grant, agents: [] }), 'no_grant_agent');
  assert.equal(cardsRefusal(shaped((p, c) => { c.capabilities.extensions = []; }), grant), 'no_compute');
  assert.equal(cardsRefusal(shaped((p) => { p.agent_id = 'other'; }), grant), 'agent_mismatch');
  assert.equal(cardsRefusal(agentCard, { ...grant, grant_id: 'other' }), 'grant_mismatch');
  assert.equal(cardsRefusal(shaped((p) => { delete p.grant_revision; }), grant), 'grant_revision');
  assert.equal(cardsRefusal(shaped((p) => { p.grant_revision = 2; }), grant), 'grant_newer');
  assert.equal(cardsRefusal(shaped((p) => { p.skills = []; }), grant), 'bad_shape');
  assert.equal(cardsRefusal(shaped((p) => { p.cards = 1; }), grant), 'bad_shape');
  // cardsMessage reads exactly the cards cardsRefusal lets through.
  for (const c of [agentCard, shaped((p) => { p.skills = 'x'; }), shaped((p) => { p.agent_id = 'o'; })]) {
    assert.equal(cardsMessage(c, grant, null) === null, cardsRefusal(c, grant) !== null);
  }
});

test('a card made for a newer grant revision than the one held offers nothing until that grant comes', () => {
  const withRevision = (r) => {
    const c = structuredClone(agentCard);
    const p = c.capabilities.extensions.find((e) => e.uri === 'https://batonly.ai/ext/compute/v1').params;
    if (r === undefined) delete p.grant_revision; else p.grant_revision = r;
    return c;
  };
  assert.equal(ext.grant_revision, 1);
  assert.equal(cardsMessage(withRevision(2), grant, null), null, 'newer than the grant held');
  assert.equal(cardsMessage(withRevision(undefined), grant, null), null, 'no grant_revision');
  assert.ok(cardsMessage(withRevision(2), { ...grant, revision: 2 }, null), 'the grant caught up');
  assert.ok(cardsMessage(withRevision(1), { ...grant, revision: 3 }, null), 'an older revision is fine');
});

test('a pass is the card and the words for each gap, never finished text (card.md § Passing a card)', () => {
  const m = cardsMessage(agentCard, grant, 'Sam');
  const card = m.cards[0];
  const body = passBody({ type: 'pass_card', id: 'p1', cardId: card.id, gaps: { g0: '  two days in Porto ' }, notes: ['We like walking.', ' ', 'No museums.'] }, card, { grant, agentId: m.agentId, cardRevision: m.cardRevision, ids });
  const want = example('payload-card.valid.json').body;
  assert.deepEqual(Object.keys(body).sort(), Object.keys(want).sort());
  assert.deepEqual(body.extensions, [TASK_EXT]);
  assert.equal(body.rpc.method, 'SendMessage');
  assert.deepEqual(body.rpc.params.configuration, want.rpc.params.configuration);
  assert.deepEqual(body.task, { grant_id: grant.grant_id, grant_revision: 1, agent_id: ext.agent_id, mode: 1, skill_id: 'trip-planner', card: { gaps: ['two days in Porto'], card_revision: ext.card_revision } });
  // At most one text part: the notes as one note.
  assert.deepEqual(body.rpc.params.message.parts, [{ text: 'We like walking.\n\nNo museums.' }]);
  assert.equal(body.rpc.params.message.referenceTaskIds, undefined);
  // No note: no text part.
  const bare = passBody({ type: 'pass_card', id: 'p2', cardId: card.id, gaps: { g0: 'x' }, notes: [] }, card, { grant, agentId: m.agentId, cardRevision: 2, ids });
  assert.deepEqual(bare.rpc.params.message.parts, []);
  assert.equal(noteOf(['', '  ']), null);
});

test('"Something else", a change, an answer, take it back, and the list again', () => {
  const se = passBody({ type: 'pass_card', id: 'p', cardId: SOMETHING_ELSE_ID, text: ' What to pack? ', notes: [] }, { id: SOMETHING_ELSE_ID }, { grant, agentId: 'shared', cardRevision: 2, ids });
  assert.deepEqual(se.task, { grant_id: grant.grant_id, grant_revision: 1, agent_id: 'shared', mode: 1 });
  assert.deepEqual(se.rpc.params.message.parts, [{ text: 'What to pack?' }]);

  const ch = changeBody('Shorter please.', { grant, agentId: 'shared', skillId: 'trip-planner', cardId: 'tsk-1', ids });
  const want = example('payload-card.change.valid.json').body;
  assert.deepEqual(Object.keys(ch.task).sort(), Object.keys(want.task).sort());
  assert.deepEqual(ch.task.card, { change_of: 'tsk-1' });
  assert.deepEqual(ch.rpc.params.message.referenceTaskIds, ['tsk-1']);
  assert.equal(ch.rpc.params.message.contextId, 'c1');

  const an = answerBody('In May.', { taskId: 'tsk-1', ids });
  assert.equal(an.task, undefined);
  assert.equal(an.rpc.params.message.taskId, 'tsk-1');

  assert.deepEqual(cancelBody({ taskId: 'tsk-1', rpcId: 'r' }).rpc, { jsonrpc: '2.0', id: 'r', method: 'CancelTask', params: { id: 'tsk-1' } });
  assert.deepEqual(cancelBody({ messageId: 'm1', rpcId: 'r' }).rpc.params, { id: 'm1', metadata: { [TASK_EXT]: { by_message_id: true } } });
  assert.equal(listBody({ rpcId: 'r' }).rpc.method, 'ListTasks');
});

test('IDs are UUIDv7', () => {
  const u = uuidv7(Date.UTC(2026, 11, 15), rand);
  assert.match(u, /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
  assert.equal(u.slice(0, 8), (Date.UTC(2026, 11, 15)).toString(16).padStart(12, '0').slice(0, 8));
});

// Tess's Hermes finding: an agent whose owner has not chosen what it offers. The connector writes neither `cards` nor
// any skill's `card` then (card.rs `add_cards`), but still lists the skills. The page reads it: no skill cards, and
// "Something else" exactly as the grant says, never "can't read".
test('a card without `cards` (not offered as cards yet) is read: no skill cards, "Something else" as the grant says', () => {
  const notOffered = structuredClone(agentCard);
  const p = notOffered.capabilities.extensions[0].params;
  delete p.cards;
  for (const entry of Object.values(p.skills ?? {})) delete entry.card;
  assert.equal(cardsRefusal(notOffered, grant), null);
  const m = cardsMessage(notOffered, grant, 'Sam');
  assert.deepEqual(m.cards, []);
  assert.equal(m.somethingElse, grant.agents[0].plain_chat === 'auto' || grant.agents[0].plain_chat === 'ask');
  // Its skills' card entries are not read either, even where one is left: not offered as cards.
  const leftOver = structuredClone(agentCard);
  delete leftOver.capabilities.extensions[0].params.cards;
  assert.deepEqual(cardsMessage(leftOver, grant, null).cards, []);
  // The grant alone decides "Something else".
  const never = structuredClone(grant);
  never.agents[0].plain_chat = 'never';
  assert.equal(cardsMessage(notOffered, never, null).somethingElse, false);
});

const meta = (m) => ({ metadata: { [TASK_EXT]: m } });
const task = (state, m = {}, extra = {}) => snapshotOf({ id: 'tsk-1', contextId: 'c1', status: { state: `TASK_STATE_${state}`, ...extra.status }, ...meta({ card_id: 'tsk-1', version: 1, ...m }), artifacts: extra.artifacts ?? [] });
const rec = (tasks, more = {}) => ({ id: 'p1', cardId: 'trip-planner', tasks, pending: null, ...more });

test('each engine state is one moment, in one hand', () => {
  assert.deepEqual([pageTask(rec([task('SUBMITTED')])).state, pageTask(rec([task('SUBMITTED')])).hand], ['working', 'agent']);
  assert.equal(pageTask(rec([task('WORKING')])).state, 'working');
  const owner = pageTask(rec([task('AUTH_REQUIRED', { reason: 'awaiting_provider_approval', waiting_on: 'provider' })]));
  assert.deepEqual([owner.state, owner.hand], ['awaiting_owner', 'owner']);
  const q = pageTask(rec([task('INPUT_REQUIRED', {}, { status: { message: { role: 'ROLE_AGENT', parts: [{ text: 'Which dates?' }] } } })]));
  assert.deepEqual([q.state, q.hand, q.question], ['question', 'friend', 'Which dates?']);
  const done = pageTask(rec([task('COMPLETED', { wall_clock_started_at: '2026-12-15T10:00:00Z', ended_at: '2026-12-15T10:03:00Z' }, { artifacts: [{ artifactId: 'a', name: 'Your trip', parts: [{ text: 'Day 1.' }] }] })]));
  assert.deepEqual([done.state, done.hand], ['done', 'friend']);
  assert.deepEqual(done.versions, [{ n: 1, title: 'Your trip', text: 'Day 1.', tookSeconds: 180, webPages: null, endedAt: '2026-12-15T10:03:00Z' }]);
  // C73: the pages the owner's agent read, a whole number of at least 1; anything else is no line.
  const read = (n) => pageTask(rec([task('COMPLETED', { web_pages: n }, { artifacts: [{ parts: [{ text: 'Day 1.' }] }] })])).versions[0].webPages;
  assert.equal(read(2), 2);
  assert.equal(read(1), 1);
  for (const no of [undefined, null, 0, -1, 1.5, '2', true, [2], { n: 2 }, 'https://example.com/', Number.MAX_SAFE_INTEGER + 1]) assert.equal(read(no), null, String(no));
  assert.equal(pageTask(rec([task('CANCELED', { reason: 'canceled_by_requester' })])).state, 'taken_back');
  // Before any answer: still with the friend; the relay's receipt: the agent has it; its expired notice: not done.
  assert.deepEqual([pageTask(rec([])).state, pageTask(rec([])).hand], ['waiting', 'friend']);
  assert.equal(pageTask(rec([], { pending: { where: 'owner_has_it' } })).state, 'working');
  const waited = pageTask(rec([], { pending: { where: 'waited_too_long' } }));
  assert.deepEqual([waited.state, waited.cause], ['not_done', { code: 'waited_too_long' }]);
});

test('a pass with the friend\'s file: the core\'s placeholder after the note, never on "Something else" (C38)', () => {
  const m = cardsMessage(agentCard, grant, 'Sam');
  const card = m.cards[0];
  const file = { handle: 'h1', blobId: 'b1', expiresAt: 1_800_000_000_000 };
  const place = { batonly_file: 'h1', blob_id: 'b1', expires_at: 1_800_000_000_000 };
  const withNote = passBody({ type: 'pass_card', id: 'p1', cardId: card.id, gaps: { g0: 'x' }, notes: ['Read it.'] }, card, { grant, agentId: m.agentId, cardRevision: 2, ids, file });
  assert.deepEqual(withNote.rpc.params.message.parts, [{ text: 'Read it.' }, place]);
  const alone = passBody({ type: 'pass_card', id: 'p2', cardId: card.id, gaps: { g0: 'x' }, notes: [] }, card, { grant, agentId: m.agentId, cardRevision: 2, ids, file });
  assert.deepEqual(alone.rpc.params.message.parts, [place]);
  const other = passBody({ type: 'pass_card', id: 'p3', cardId: SOMETHING_ELSE_ID, text: 'Hi' }, { id: SOMETHING_ELSE_ID }, { grant, agentId: m.agentId, cardRevision: 2, ids, file });
  assert.deepEqual(other.rpc.params.message.parts, [{ text: 'Hi' }]);
});

test('a piece that is a file: its name and kind and the core\'s refusal, never its handle or blob ID (C38)', () => {
  const part = { url: 'batonly-blob:b-1', filename: 'summary.md', mediaType: 'text/markdown', batonly_file: 'h-secret' };
  assert.equal(blobIdOf(part), 'b-1');
  assert.equal(blobIdOf({ url: 'https://x' }), null);
  assert.deepEqual(fileParts([{ parts: [{ text: 'a' }, part] }]), [part]);
  const t = pageTask(rec([task('COMPLETED', {}, { artifacts: [{ parts: [{ text: 'Here.' }, part] }] })]));
  assert.deepEqual(t.versions[0].file, { name: 'summary.md', mediaType: 'text/markdown', refused: null });
  assert.equal(t.versions[0].text, 'Here.');
  assert.ok(!JSON.stringify(t).includes('h-secret') && !JSON.stringify(t).includes('b-1'));
  const refused = pageTask(rec([task('COMPLETED', {}, { artifacts: [{ parts: [{ url: 'batonly-blob:b-2', batonly_file_refused: 'file.too_large' }] }] })]));
  assert.deepEqual(refused.versions[0].file, { name: null, mediaType: null, refused: 'file.too_large' });
  // A part the core marked neither way (never from the core): refused, never opened.
  const odd = pageTask(rec([task('COMPLETED', {}, { artifacts: [{ parts: [{ url: 'batonly-blob:b-3' }] }] })]));
  assert.equal(odd.versions[0].file.refused, 'file.malformed');
  // A text piece has no file member.
  assert.equal('file' in pageTask(rec([task('COMPLETED', {}, { artifacts: [{ parts: [{ text: 'x' }] }] })])).versions[0], false);
});

test('Version 2 is the next task of the card; its piece is the next version', () => {
  const v1 = task('COMPLETED', {}, { artifacts: [{ parts: [{ text: 'One.' }] }] });
  const v2 = { ...task('COMPLETED', { version: 2 }, { artifacts: [{ parts: [{ text: 'Two.' }] }] }), id: 'tsk-2' };
  const t = pageTask(rec([v1, v2]));
  assert.equal(t.state, 'done');
  assert.deepEqual(t.versions.map((v) => [v.n, v.text]), [[1, 'One.'], [2, 'Two.']]);
  // A change that is working shows the card with the agent, Version 1 still kept.
  const working = pageTask(rec([v1, { ...task('WORKING', { version: 2 }), id: 'tsk-2' }]));
  assert.deepEqual([working.state, working.versions.length], ['working', 1]);
});

test('the real causes reach their slips: the four of C36 and the two of C28', () => {
  const cause = (state, m) => pageTask(rec([task(state, m)])).cause?.code;
  // C36's four.
  assert.equal(cause('REJECTED', { reason: 'approval_timeout' }), 'approval_timeout');
  assert.equal(cause('FAILED', { reason: 'runtime_error', code: 'friends_key_failed', resubmittable: true }), 'friends_key_failed');
  assert.equal(cause('FAILED', { reason: 'runtime_error', code: 'friends_route_unset', resubmittable: false }), 'friends_route_unset');
  assert.equal(cause('FAILED', { reason: 'runtime_error', code: 'friends_route_unknown' }), 'friends_route_unknown');
  assert.equal(pageTask(rec([], { pending: { where: 'waited_too_long' } })).cause.code, 'waited_too_long');
  // C28: limit_time and limit_cost, by code or by reason; the key's code wins over both.
  assert.equal(cause('FAILED', { reason: 'cap_wall_clock', code: 'limit_time' }), 'limit_time');
  assert.equal(cause('FAILED', { reason: 'cap_spend', code: 'limit_cost' }), 'limit_cost');
  assert.equal(cause('FAILED', { reason: 'cap_wall_clock' }), 'limit_time');
  assert.equal(cause('FAILED', { reason: 'cap_spend' }), 'limit_cost');
  assert.equal(causeOf('TASK_STATE_FAILED', { reason: 'cap_spend', code: 'friends_key_failed' }), 'friends_key_failed');
  // The others the page has a slip for.
  assert.equal(cause('REJECTED', { reason: 'approval_denied' }), 'declined');
  assert.equal(cause('CANCELED', { reason: 'sharing_paused' }), 'agent_stopped');
  assert.equal(cause('FAILED', { reason: 'interrupted' }), 'agent_stopped');
  assert.equal(cause('FAILED', { reason: 'runtime_error' }), 'agent_failed');
  assert.equal(cause('REJECTED', { reason: 'peer_unverified' }), 'paused');
});

test('every slip the real engine can bring is one the table draws (moment.mjs)', () => {
  const slips = new Set();
  for (const [state, m] of [
    ['REJECTED', { reason: 'approval_timeout' }],
    ['FAILED', { reason: 'runtime_error', code: 'friends_key_failed' }],
    ['FAILED', { reason: 'runtime_error', code: 'friends_route_unset' }],
    ['FAILED', { reason: 'runtime_error', code: 'friends_route_unknown' }],
    ['FAILED', { reason: 'cap_wall_clock', code: 'limit_time' }],
    ['FAILED', { reason: 'cap_spend', code: 'limit_cost' }],
  ]) {
    const mo = moment(pageTask(rec([task(state, m)])), { ownerName: 'Sam' });
    assert.ok(mo.slip && mo.slip.text, `${state} ${JSON.stringify(m)}`);
    slips.add(mo.slip.text);
  }
  const waited = moment(pageTask(rec([], { pending: { where: 'waited_too_long' } })), { ownerName: 'Sam' });
  slips.add(waited.slip.text);
  // None is the unknown-cause slip (the key's and the price list's share words until C16 part 4's notices merge).
  const unknown = moment(pageTask(rec([task('FAILED', { reason: 'something_new' })])), { ownerName: 'Sam' }).slip.text;
  assert.ok(!slips.has(unknown));
});

test('C39: work back with the agent after a question is "since" the answer, not since its first start', () => {
  const working = (changedAt) => ({ ...task('WORKING', { wall_clock_started_at: '2026-12-15T09:00:00Z' }), changedAt });
  assert.equal(pageTask(rec([working('2026-12-15T10:30:00.000Z')])).since, '2026-12-15T10:30:00.000Z', 'answered at 10:30');
  assert.equal(pageTask(rec([working('2026-12-15T08:59:00.000Z')])).since, '2026-12-15T09:00:00Z', 'the engine\'s start when it is later');
  assert.equal(pageTask(rec([working(undefined)])).since, '2026-12-15T09:00:00Z');
});
