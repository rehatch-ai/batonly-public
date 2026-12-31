// The real engine's messages, as the page reads and writes them (C67, #1468). Pure: no network, no store, no clock of
// its own. `owner-channel.mjs` does the I/O; this file is the one place that knows the wire's field names, so the rest
// of the page keeps the stand-in's shapes (C66): `cards`, `task`, `error`, `presence` in; `pass_card`, `answer`,
// `ask_change`, `take_back` out.
//
// card.md § How cards travel to the friend, § Passing a card, § Versions of a piece, § Times on a card, § Web pages a
// card read;
// task-lifecycle.md § Submitting a task, § Batonly task metadata, § Cancel; errors.md § Task reasons.

export const COMPUTE_EXT = 'https://batonly.ai/ext/compute/v1';
export const TASK_EXT = 'https://batonly.ai/ext/task/v1';
export const SOMETHING_ELSE_ID = 'something-else';

/** envelope.md § TTL, in seconds. */
export const TTL = Object.freeze({
  pass: 72 * 3600, // a2a.request with SendMessage: the card waits 72 hours (N5)
  request: 24 * 3600, // every other a2a.request, and card.list
});

const isObj = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
const str = (v) => (typeof v === 'string' ? v : null);

// ---------------------------------------------------------------- IDs

/**
 * A UUIDv7 (RFC 9562): 48 bits of ms time, then random bits. `rand(n)` gives n random bytes.
 * @param {number} nowMs
 * @param {(n: number) => Uint8Array} rand
 */
export function uuidv7(nowMs, rand) {
  const b = rand(16);
  let t = Math.floor(nowMs);
  for (let i = 5; i >= 0; i--) {
    b[i] = t % 256;
    t = Math.floor(t / 256);
  }
  b[6] = 0x70 | (b[6] & 0x0f);
  b[8] = 0x80 | (b[8] & 0x3f);
  const h = Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
}

// ---------------------------------------------------------------- the cards (card.update)

/**
 * The agent the grant shares with this friend: the grant's one agent (the grant at admission names one).
 * @returns {{agentId: string, skills: Record<string, string>, plainChat: string}|null}
 */
export function grantAgent(grant) {
  const a = Array.isArray(grant?.agents) ? grant.agents[0] : null;
  if (!isObj(a) || typeof a.agent_id !== 'string') return null;
  const skills = isObj(a.skills) ? a.skills : {};
  const plainChat = str(a.plain_chat) ?? str(a.default_skill_policy) ?? 'never';
  return { agentId: a.agent_id, skills, plainChat };
}

/**
 * Why a verified Agent Card offers this grant nothing, as a code (#861), or null when `cardsMessage` reads it. The
 * codes name the check, for logs and tests; the friend reads one sentence for all of them.
 * - `no_grant_agent`: the grant names no agent;
 * - `no_compute`: the card has no compute extension, or its params are not an object;
 * - `agent_mismatch`: the card is another agent's (normal when the owner shares more than one);
 * - `grant_mismatch`: it was made for another grant;
 * - `grant_revision`: its grant revision is missing or not a whole number;
 * - `grant_newer`: it was made for a newer grant revision than the one held (it waits for that grant);
 * - `bad_shape`: `cards` is present and not an object, or `skills` is present and not an object.
 * A card without `cards` is an agent the owner has not offered as cards yet (the connector writes `cards` only while
 * the owner's record of what the agent offers exists, card.md § How cards travel; Tess's Hermes finding): it is read,
 * with no skill cards, and "Something else" as its grant says.
 * @param {object} card @param {object} grant
 * @returns {string|null}
 */
export function cardsRefusal(card, grant) {
  const g = grantAgent(grant);
  if (!g) return 'no_grant_agent';
  const params = (card?.capabilities?.extensions ?? []).find((e) => e?.uri === COMPUTE_EXT)?.params;
  if (!isObj(params)) return 'no_compute';
  if (params.agent_id !== g.agentId) return 'agent_mismatch';
  if (params.grant_id !== grant.grant_id) return 'grant_mismatch';
  // Made for the grant revision held, or an older one; a newer one waits for its grant (agent-card.md § Verify).
  if (!Number.isInteger(params.grant_revision)) return 'grant_revision';
  if (params.grant_revision > grant.revision) return 'grant_newer';
  // The connector leaves `skills` out when the owner lends no skill (card.rs `build_unsigned`), and `cards` out while the
  // owner has not chosen what the agent offers (card.rs `add_cards`): such a card offers no skill cards, and "Something
  // else" as its grant says (#861; Tess's Hermes finding). Present, each must be an object.
  if (!(params.cards === undefined || isObj(params.cards)) || !(params.skills === undefined || isObj(params.skills))) return 'bad_shape';
  return null;
}

/** A sentence part as the card model draws it: `{text}` or `{gap, hint, options, value}`. */
function sentenceOf(parts) {
  if (!Array.isArray(parts)) return null;
  const out = [];
  let n = 0;
  for (const p of parts) {
    if (!isObj(p)) return null;
    if (typeof p.text === 'string' && !('gap' in p)) out.push({ text: p.text });
    else if (typeof p.gap === 'string') {
      // The gap's key is its place in the sentence, never its hint: two gaps may share a hint, and the words go back
      // in the sentence's order (card.md § Passing a card).
      out.push({ gap: `g${n}`, hint: p.gap, options: [], value: typeof p.word === 'string' ? p.word : '' });
      n++;
    } else return null;
  }
  return n > 0 ? out : null;
}

/**
 * The page's `cards` message from a verified Agent Card and the grant (card.md: the grant wins where they disagree:
 * a card whose skill the grant does not list, or lists as `never`, is not offered; "Something else" is on when the
 * grant's `plain_chat` is not `never`).
 * @param {object} card the Agent Card, its signature checked against the owner (`card_verify`)
 * @param {object} grant the grant, verified (`grant_verify`)
 * @param {string|null} ownerName
 * @returns {{type: 'cards', ownerName: string|null, cards: object[], somethingElse: boolean, agentId: string,
 *   cardRevision: number} | null} null: not this grant's agent, or not offered as cards
 */
export function cardsMessage(card, grant, ownerName) {
  if (cardsRefusal(card, grant)) return null;
  const g = grantAgent(grant);
  const params = (card?.capabilities?.extensions ?? []).find((e) => e?.uri === COMPUTE_EXT).params;
  // Not offered as cards yet (no `cards`): no skill cards, whatever `skills` says.
  const skills = params.skills === undefined || params.cards === undefined ? {} : params.skills;
  const named = new Map((Array.isArray(card.skills) ? card.skills : []).filter(isObj).map((s) => [s.id, s]));
  const cards = [];
  for (const [id, entry] of Object.entries(skills)) {
    const policy = g.skills[id];
    if (policy !== 'auto' && policy !== 'ask') continue;
    const sentence = sentenceOf(entry?.card?.sentence);
    const title = str(named.get(id)?.name);
    if (!sentence || !title) continue;
    cards.push({ id, title, sentence, allowsFile: entry.card.files === true });
  }
  return {
    type: 'cards',
    ownerName,
    cards,
    somethingElse: g.plainChat === 'auto' || g.plainChat === 'ask',
    agentId: g.agentId,
    cardRevision: Number.isInteger(params.card_revision) ? params.card_revision : 0,
  };
}

// ---------------------------------------------------------------- what the friend sends

function sendMessage({ rpcId, messageId, contextId, parts, taskId, references }) {
  const message = { messageId, contextId, role: 'ROLE_USER', parts };
  if (taskId) message.taskId = taskId;
  if (references) message.referenceTaskIds = references;
  return {
    jsonrpc: '2.0',
    id: rpcId,
    method: 'SendMessage',
    params: { message, configuration: { acceptedOutputModes: ['text/plain', 'text/markdown'], returnImmediately: true } },
  };
}

const body = (rpc, task) => (task ? { a2a_version: '1.0', extensions: [TASK_EXT], rpc, task } : { a2a_version: '1.0', extensions: [TASK_EXT], rpc });

/** The notes the friend added, as the one note a pass carries (card.md: at most one text part). */
export function noteOf(notes) {
  const kept = (Array.isArray(notes) ? notes : []).map((n) => String(n).trim()).filter((n) => n !== '');
  return kept.length ? kept.join('\n\n') : null;
}

/**
 * A first pass, or "Something else" (card.md § Passing a card).
 * @param {object} msg the page's `pass_card` ({cardId, gaps, notes, text})
 * @param {object} card the page's card (its sentence, in order)
 * @param {{grant: object, agentId: string, cardRevision: number, ids: {rpcId: string, messageId: string, contextId: string}}} o
 */
export function passBody(msg, card, { grant, agentId, cardRevision, ids, file = null }) {
  const sidecar = { grant_id: grant.grant_id, grant_revision: grant.revision, agent_id: agentId, mode: 1 };
  let parts;
  if (msg.cardId === SOMETHING_ELSE_ID) {
    parts = [{ text: String(msg.text ?? '').trim() }];
  } else {
    sidecar.skill_id = card.id;
    const gaps = (card.sentence ?? []).filter((p) => p.gap).map((p) => String(msg.gaps?.[p.gap] ?? p.value ?? '').trim());
    sidecar.card = { gaps, card_revision: cardRevision };
    const note = noteOf(msg.notes);
    parts = note === null ? [] : [{ text: note }];
    // The friend's one file (C38), after the note: the core puts the sealed file's A2A part in its place
    // (`{batonly_file, blob_id, expires_at}`, core.d.ts FilePlaceholder). Never on "Something else" (card.md rule 8).
    if (file) parts.push({ batonly_file: file.handle, blob_id: file.blobId, expires_at: file.expiresAt });
  }
  return body(sendMessage({ ...ids, parts }), sidecar);
}

/** "Ask for a change": Version n + 1 in the same conversation, naming the card (Version 1's task ID). */
export function changeBody(note, { grant, agentId, skillId, cardId, ids }) {
  const sidecar = { grant_id: grant.grant_id, grant_revision: grant.revision, agent_id: agentId, mode: 1, card: { change_of: cardId } };
  if (skillId) sidecar.skill_id = skillId;
  return body(sendMessage({ ...ids, parts: [{ text: String(note).trim() }], references: [cardId] }), sidecar);
}

/** An answer to the agent's question: one text part in the same task. */
export function answerBody(text, { taskId, ids }) {
  return body(sendMessage({ ...ids, taskId, parts: [{ text: String(text).trim() }] }));
}

/** "Take it back": CancelTask, by the task's ID, or by the pass's message ID before the task ID is known. */
export function cancelBody({ taskId = null, messageId = null, rpcId }) {
  const params = taskId ? { id: taskId } : { id: messageId, metadata: { [TASK_EXT]: { by_message_id: true } } };
  return body({ jsonrpc: '2.0', id: rpcId, method: 'CancelTask', params });
}

/** "What do I have out?" after a reload (card.md § Finding the cards again). */
export function listBody({ rpcId, pageToken = null }) {
  return body({ jsonrpc: '2.0', id: rpcId, method: 'ListTasks', params: pageToken ? { pageToken } : {} });
}

// ---------------------------------------------------------------- what the engine sends

/** The Batonly metadata of a task or a status event. */
export const metaOf = (x) => (isObj(x?.metadata?.[TASK_EXT]) ? x.metadata[TASK_EXT] : {});

/** The text of a message or an artifact: its text parts, in order. */
export function textOf(x) {
  const parts = Array.isArray(x?.parts) ? x.parts : [];
  return parts.map((p) => (typeof p?.text === 'string' ? p.text : '')).filter((t) => t !== '').join('\n\n');
}

/**
 * Every task the engine sends (an `a2a.response` result, a `task` event, a `statusUpdate`, an `artifactUpdate`), as
 * one snapshot: `{id, contextId, state, meta, message, artifacts}`. Null when it names no task.
 */
export function snapshotOf(x) {
  if (!isObj(x)) return null;
  if (isObj(x.task)) return snapshotOf(x.task);
  if (isObj(x.statusUpdate)) {
    const u = x.statusUpdate;
    if (typeof u.taskId !== 'string') return null;
    return { id: u.taskId, contextId: str(u.contextId), state: str(u.status?.state), at: str(u.status?.timestamp), meta: metaOf(u), message: u.status?.message ?? null, artifacts: [] };
  }
  if (isObj(x.artifactUpdate)) {
    const u = x.artifactUpdate;
    if (typeof u.taskId !== 'string') return null;
    return { id: u.taskId, contextId: str(u.contextId), state: null, at: null, meta: {}, message: null, artifacts: isObj(u.artifact) ? [u.artifact] : [] };
  }
  if (typeof x.id !== 'string') return null;
  return {
    id: x.id,
    contextId: str(x.contextId),
    state: str(x.status?.state),
    at: str(x.status?.timestamp),
    meta: metaOf(x),
    message: x.status?.message ?? null,
    artifacts: Array.isArray(x.artifacts) ? x.artifacts.filter(isObj) : [],
  };
}

const TERMINAL = new Set(['TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED']);
export const isTerminal = (state) => TERMINAL.has(state);

/**
 * Whether the card certainly never started (C61, Dee 17 Dec): the connector wrote its card times (`received_at`) and
 * wrote no `wall_clock_started_at`, which every task carries once it has started (card_times.rs). Anything less is
 * "cannot tell", and the card is taken as one that did start: "stopped before it finished" is never said of the one
 * that never started, and "off right now" is never said of one that may have run.
 */
function neverStarted(meta) {
  return typeof meta?.received_at === 'string' && meta.received_at !== '' && !('wall_clock_started_at' in meta);
}

/**
 * The cause code a page slip is chosen by (hands/moment.mjs), from an ended task's reason and `params.code`
 * (errors.md § Task reasons; C16's and C28's `params.code`, which win over the reason).
 */
export function causeOf(state, meta) {
  // The connector writes the params of an end (`TaskReason` + params) into the metadata itself: `code` sits next to
  // `reason` (orchestrator/mod.rs `apply`, mode2.rs).
  const code = str(meta?.code);
  if (code === 'friends_key_failed' || code === 'friends_route_unset' || code === 'friends_route_unknown') return code;
  if (code === 'limit_time' || code === 'limit_cost') return code;
  const reason = str(meta?.reason);
  switch (reason) {
    case 'approval_denied': return 'declined';
    case 'approval_timeout': return 'approval_timeout';
    case 'cap_wall_clock': return 'limit_time';
    case 'cap_spend': return 'limit_cost';
    // A pause that came before the card started (C61): "off right now", only where the metadata proves it never started.
    case 'sharing_paused':
      return neverStarted(meta) ? 'sharing_paused' : 'agent_stopped';
    // The agent stopped before it finished: sharing paused or restarted, the computer or the connector went off (C50).
    case 'canceled_by_provider':
    case 'interrupted':
    case 'runtime_unavailable':
    case 'runtime_not_ready':
      return 'agent_stopped';
    // Paused by the owner: the pair is not checked any more (peer_unverified).
    case 'peer_unverified': return 'paused';
    case 'runtime_error':
    case 'runtime_rate_limited':
    case 'runtime_response_too_large':
      return 'agent_failed';
    default:
      return reason ?? (state === 'TASK_STATE_FAILED' ? 'agent_failed' : null);
  }
}

/**
 * How many web pages the owner's agent read for this version (`web_pages`, C73; card.md § Web pages a card read):
 * a whole number of at least 1, else null (no line). Only a number is taken; anything else in the member is ignored.
 */
function webPagesOf(meta) {
  const n = meta?.web_pages;
  return Number.isSafeInteger(n) && n > 0 ? n : null;
}

/** The ID of a blob part's file (`batonly-blob:<id>`, envelope.md § Large payloads and blobs), or null. */
export function blobIdOf(part) {
  const url = str(part?.url);
  return url && url.startsWith('batonly-blob:') ? url.slice('batonly-blob:'.length) : null;
}

/** Every file part of a task's artifacts, in order: what the core's `open` left of each (a handle or a refusal). */
export function fileParts(artifacts) {
  const out = [];
  for (const a of Array.isArray(artifacts) ? artifacts : []) {
    for (const p of Array.isArray(a?.parts) ? a.parts : []) if (isObj(p) && blobIdOf(p)) out.push(p);
  }
  return out;
}

/**
 * A piece that is a file (C38; C25: a sealed file part with its name and kind), as the page shows it: its name and
 * kind as the owner's computer gave them (UNTRUSTED text), and the core's refusal code when the page will not open
 * it (`file.too_large`, `file.malformed`, ...). Never the handle, the blob's ID or anything of its key. The first
 * file part only: a card's piece carries one file (card.md).
 */
function versionFile(artifacts) {
  const p = fileParts(artifacts)[0];
  if (!p) return null;
  return {
    name: str(p.filename),
    mediaType: str(p.mediaType),
    refused: str(p.batonly_file_refused) ?? (str(p.batonly_file) ? null : 'file.malformed'),
  };
}

/** Seconds between two RFC 3339 times, or null. */
function secondsBetween(a, b) {
  const s = Date.parse(a ?? '');
  const e = Date.parse(b ?? '');
  return Number.isFinite(s) && Number.isFinite(e) && e >= s ? Math.round((e - s) / 1000) : null;
}

/**
 * One card as the page shows it (the stand-in's `task`, C66), from what the page knows of it: the engine's tasks for
 * the card, Version 1 first (`versions` of the page record), and the pass's own wait while no answer came
 * (`pending`: `null`, or `{where}` from card/pass-wait.mjs; `change: true` for a change asked for after a version: `not_there_yet`, `owner_has_it`, `waited_too_long`).
 * @param {{id: string, cardId: string, tasks: object[], pending: null|{where: string, at?: string, change?: boolean}, takenBack?: boolean}} rec
 */
export function pageTask(rec) {
  const base = { id: rec.id, cardId: rec.cardId, title: str(rec.title), reason: null, cause: null, question: null, versions: [], startedAt: null, endedAt: null, since: null };
  const versions = [];
  for (const t of rec.tasks) {
    if (t.state !== 'TASK_STATE_COMPLETED') continue;
    const piece = t.artifacts.map(textOf).filter((x) => x !== '').join('\n\n');
    const file = versionFile(t.artifacts);
    versions.push({
      n: versions.length + 1,
      title: str(t.artifacts[0]?.name),
      text: piece,
      tookSeconds: secondsBetween(t.meta.wall_clock_started_at, t.meta.ended_at),
      webPages: webPagesOf(t.meta),
      endedAt: str(t.meta.ended_at),
      ...(file ? { file } : {}),
    });
  }
  base.versions = versions;
  const last = rec.tasks.at(-1) ?? null;
  if (last && rec.pending?.change) {
    // A change asked for on a card with versions, no answer yet (the desktop app queues it while the owner's computer
    // is off): the card is with the friend or the agent as a new pass is, and keeps the versions it has.
    base.since = str(rec.pending.at) ?? str(last.changedAt);
    if (rec.pending.where === 'waited_too_long') return { ...base, hand: 'friend', state: 'not_done', cause: { code: 'waited_too_long' } };
    if (rec.pending.where === 'owner_has_it') return { ...base, hand: 'agent', state: 'working' };
    // `queuedChange`: nothing can take it back while it waits (the app only queues a cancel behind it), so the page
    // shows the off line and no "Don't send it".
    return { ...base, hand: 'friend', state: 'waiting', reason: 'owner_off', queuedChange: true };
  }
  if (!last) {
    // Passed, no answer yet. `since`: when the page saw it move (the relay's notice or receipt), else when it passed.
    base.since = str(rec.pending?.at) ?? str(rec.passedAt);
    if (rec.pending?.where === 'waited_too_long') return { ...base, hand: 'friend', state: 'not_done', cause: { code: 'waited_too_long' } };
    if (rec.pending?.where === 'owner_has_it') return { ...base, hand: 'agent', state: 'working' };
    // `passWaiting`: not delivered yet (or no answer yet), so the page keeps the card on its way with no off message
    // until a short wait settles it; a plain waiting task with reason `owner_off` is still the off state.
    return { ...base, hand: 'friend', state: 'waiting', reason: 'owner_off', passWaiting: true };
  }
  base.startedAt = str(last.meta.wall_clock_started_at);
  base.endedAt = str(last.meta.ended_at);
  // `since` (C39, "Your cards"): when the card came into the hand it is in now. The last state change's time
  // (owner-channel.mjs keeps it), and for work under way the engine's own start when it is later (work that went
  // back to the agent after a question answered is with it since the answer, not since the first start).
  base.since = str(last.changedAt) ?? base.endedAt ?? base.startedAt;
  if (last.state === 'TASK_STATE_WORKING' && base.startedAt && !(Date.parse(base.since) > Date.parse(base.startedAt))) base.since = base.startedAt;
  switch (last.state) {
    case 'TASK_STATE_SUBMITTED':
    case 'TASK_STATE_WORKING':
      return { ...base, hand: 'agent', state: 'working' };
    case 'TASK_STATE_AUTH_REQUIRED':
      return { ...base, hand: 'owner', state: 'awaiting_owner' };
    case 'TASK_STATE_INPUT_REQUIRED':
      return { ...base, hand: 'friend', state: 'question', question: textOf(last.message) };
    case 'TASK_STATE_COMPLETED':
      return { ...base, hand: 'friend', state: 'done' };
    case 'TASK_STATE_CANCELED':
      if (last.meta.reason === 'canceled_by_requester' || rec.takenBack) return { ...base, hand: 'friend', state: 'taken_back' };
      return { ...base, hand: 'friend', state: 'not_done', cause: { code: causeOf(last.state, last.meta) } };
    case 'TASK_STATE_FAILED':
    case 'TASK_STATE_REJECTED':
      // A change that was refused or failed leaves the earlier versions as they were; the card shows the slip.
      return { ...base, hand: 'friend', state: 'not_done', cause: { code: causeOf(last.state, last.meta) } };
    default:
      return { ...base, hand: 'agent', state: 'working' };
  }
}
