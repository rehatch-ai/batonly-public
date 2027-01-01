// The real owner channel (C67, #1468): the page's friend's key (C32), the relay connection (C31) and handshake 3 (the
// core's `invite_request` / `invite_answer`), behind the stand-in's channel shape (C66), so the list (C33) and the
// table (C36) run on it unchanged: `{send(msg), subscribe(fn) -> unsubscribe, stop()}`.
//
// In: `hello`, `list_tasks`, `pass_card`, `answer`, `ask_change`, `take_back` (the stand-in's messages.mjs), and the
// friend's file (C38): `seal_file`, `drop_file`, `open_file`.
// Out: `presence`, `cards`, `task`, `tasks`, `error`, `refused` ({code}: how a join ended, for C39's sentences),
// `unreadable` ({code}: nothing that came can be listed, and the check that dropped it, #861); `file_sealed`,
// `file_refused` and `file` (C38).
//
// The friend's file (C38, #1439; N22; X12b): `seal_file {id, file}` checks and seals a chosen file at once (the core's
// rules; the page's supported limits and future-rule adapter are in `card/file-rules.mjs`), with `file_progress` while
// the file is read, so a refusal is said before the card is passed; the sealed bytes wait here, in memory only, under the core's
// handle. `pass_card {..., file: handle}` uploads them (`blob.put` readable by the owner's computer, then the store's
// `PUT`, with `file_progress` for bytes sent and `cancel_upload {id}` to stop it) and only then seals the pass with the
// file's part. Nothing of the file is stored: a reload forgets a file not yet passed. A cancelled or failed upload keeps
// the sealed file, so passing again retries the upload without reading or sealing it again. A piece that comes back as
// a file is opened on `open_file {id, version}`: `blob.get`, the download, then the core's `openFile` (every chunk, the
// size and the SHA-256 checked first); the page gets its text only, never its bytes.
//
// What it keeps, in the page's one store (Forget wipes it with the rest), in one record (`ENGINE_RECORD`), written
// before anything it says is sent: the owner's pin, the grant, the last Agent Card, the join waiting for its answer
// (the request's envelope, statement, kind and time: the answer is checked against that very transcript), and each
// card the friend passed (its engine tasks, its pass's envelope until an answer came). Every envelope is pushed only
// after the record that names it is stored, and pushed again with the same bytes after a reload if the relay never
// took it (envelope.md § the outbox).

import { download, upload } from '../relay/files.mjs';
import { BACK_KEPT_MS, ENGINE_RECORD, FILE_ENVELOPES_KEPT, FILE_OPEN_MS, FILE_SEND_MS, FILE_STALL_MS, FILE_TTL_MS, LIST_TTL_S, PAGE_OPEN_MAX_BYTES } from './settings.mjs';
import {
  COMPUTE_EXT, SOMETHING_ELSE_ID, TASK_EXT, TTL, answerBody, blobIdOf, cancelBody, cardsMessage, cardsRefusal, causeOf, changeBody,
  fileParts, isTerminal, listBody, pageTask, passBody, snapshotOf, uuidv7,
} from './wire.mjs';

/** The link as the core's handshake takes it: the owner's name exactly as the link has it (the transcript binds it),
 *  never the trimmed one the page shows. */
const wireLink = (l) => ({ relay: l.relay, device_id: l.device_id, enc_pk: l.enc_pk, secret: l.secret, expires_at: l.expires_at, name: typeof l.wire_name === 'string' ? l.wire_name : null });

/** A member of the Agent Card's compute extension (agent-card.md § The Batonly compute extension), or null. */
const extOf = (card) => (card?.capabilities?.extensions ?? []).find((e) => e?.uri === COMPUTE_EXT)?.params ?? null;
const intOf = (v) => (Number.isInteger(v) ? v : -1);

/** Whether `card` replaces `held`: the same agent and grant need a higher `card_revision`, else it is stale
 *  (agent-card.md § Signing, Verify, step 4). Another agent or grant is not compared. */
function newerCard(card, held) {
  if (!held) return true;
  const a = extOf(card);
  const b = extOf(held);
  if (a?.agent_id !== b?.agent_id || a?.grant_id !== b?.grant_id) return true;
  return intOf(a?.card_revision) > intOf(b?.card_revision);
}

/** A grant the page may use now: active and not past its `expires_at` (grant.md § Fields; null: no end). */
function grantLive(grant, nowMs) {
  if (!grant || grant.status !== 'active') return false;
  if (grant.expires_at === null || grant.expires_at === undefined) return true;
  const end = Date.parse(grant.expires_at);
  return Number.isFinite(end) && nowMs < end;
}

const str = (v) => (typeof v === 'string' && v !== '' ? v : null);

/** The earlier of an RFC 3339 time and this page's clock, as RFC 3339; the clock's when the time is missing. */
function earlier(at, nowMs) {
  const t = Date.parse(at ?? '');
  return new Date(Number.isFinite(t) && t < nowMs ? t : nowMs).toISOString();
}

/** A card back in the friend's hand (done, not done, a question) for longer than BACK_KEPT_MS. */
function backTooLong(rec, nowMs) {
  const t = pageTask(rec);
  if (t.hand !== 'friend' || t.state === 'waiting') return false;
  const since = Date.parse(t.since ?? '');
  return Number.isFinite(since) && nowMs - since > BACK_KEPT_MS;
}

const emptyState = () => ({ pair: null, grant: null, card: null, cardAhead: null, joining: null, cards: {}, outbox: [], rpc: {}, fileEnvelopes: [] });

/** Whether an opened payload names a file the page may open (a part the core gave a handle or a refusal). */
function hasFile(v) {
  if (Array.isArray(v)) return v.some(hasFile);
  if (v === null || typeof v !== 'object') return false;
  if ('batonly_file' in v || 'batonly_file_refused' in v) return true;
  return Object.values(v).some(hasFile);
}

/** The blob IDs of every file part in an opened payload. */
function blobIdsIn(v, out = []) {
  if (Array.isArray(v)) v.forEach((x) => blobIdsIn(x, out));
  else if (v !== null && typeof v === 'object') {
    const b = blobIdOf(v);
    if (b) out.push(b);
    else Object.values(v).forEach((x) => blobIdsIn(x, out));
  }
  return out;
}

/** A failure's stable code (CoreError, RelayError), or `fallback`. */
const codeOf = (e, fallback) => (typeof e?.code === 'string' ? e.code : fallback);

/** The envelope's ID, from its header: the relay's receipts and notices name it. */
const envelopeId = (text) => {
  try { return JSON.parse(text)?.h?.id ?? null; } catch { return null; }
};

/**
 * @param {object} o
 * @param {object|null} o.link        the invite link as stored (link.mjs `readLink`), or null for a friend coming back
 * @param {string} o.relayUrl
 * @param {string} o.pageRelay
 * @param {object} o.core             the loaded core (core.js)
 * @param {object} o.store            the page's store (key/store.mjs), made
 * @param {object} o.friendKey        the friend's key (key/friend-key.mjs), made or loaded
 * @param {CryptoKey} o.deviceKey     its Ed25519 key, for the relay's sign-in
 * @param {string} o.kind             the kind of device (kind.mjs)
 * @param {(opts: object) => {start: Function, stop: Function, push: Function}} o.connect  makes the RelayConnection
 * @param {() => number} [o.now]
 * @param {(n: number) => Uint8Array} [o.rand]
 * @param {(where: string, e: unknown) => void} [o.onDrop]  what was dropped and why, for tests and logs (no content)
 * @param {object} [o.locks]          Web Locks, for "Forget this browser"
 * @param {string} [o.fileStore]      the build's file store origin (deploy/targets.mjs): the only place files move
 * @param {typeof fetch} [o.fetch]    tests only: in place of the browser's fetch
 * @param {typeof XMLHttpRequest} [o.xhr] tests only: in place of the browser's XMLHttpRequest for upload progress
 * @param {{fileSendMs?: number, fileOpenMs?: number, fileStallMs?: number}} [o.timing] tests only: shorten the file
 *   transfer waits (settings.mjs defaults)
 */
export function openOwnerChannel(o) {
  const now = o.now ?? Date.now;
  const rand = o.rand ?? ((n) => crypto.getRandomValues(new Uint8Array(n)));
  const id = () => uuidv7(now(), rand);
  const subscribers = new Set();
  const emit = (msg) => { for (const fn of subscribers) { try { fn(structuredClone(msg)); } catch { /* one reader's fault */ } } };
  let st = emptyState();
  let stopped = false;
  let conn = null;
  // One thing at a time: what the page sends and what the relay brings never interleave half done.
  let chain = Promise.resolve();
  const run = (fn) => {
    const p = chain.then(() => (stopped ? undefined : fn()));
    chain = p.catch(() => {});
    return p;
  };
  const save = () => o.store.put({ [ENGINE_RECORD]: st });
  /** Sealed files chosen and not yet passed, by the core's handle: `{ciphertext}`. In memory only. */
  const sealed = new Map();
  /** Passes whose file is uploading, by the page's ID. */
  const sending = new Set();
  /** X12b: active uploads by pass ID, each with its abort for `cancel_upload`. */
  const uploading = new Map();
  /** Aborted by stop(): every transfer still running. */
  const halt = new AbortController();
  const transfer = { fileStore: o.fileStore, fetch: o.fetch, xhr: o.xhr };
  const timing = {
    fileSendMs: FILE_SEND_MS,
    fileOpenMs: FILE_OPEN_MS,
    fileStallMs: FILE_STALL_MS,
    ...(o.timing ?? {}),
  };

  const owner = () => (st.pair ? { device_id: st.pair.device_id, enc_pk: st.pair.enc_key.enc_pk } : null);
  const ownerName = () => st.pair?.name ?? o.link?.name ?? null;

  // ------------------------------------------------------------ sending

  async function seal(type, body, ttl, extra = {}) {
    const p = owner();
    return o.friendKey.seal({ to: p.device_id, recipient_enc_pk: p.enc_pk, type, body, ttl, now: now(), ...extra });
  }

  /** Keep, then push. A push the relay refuses for good drops the entry; one that never got there waits. */
  async function sendKept(entry) {
    st.outbox.push(entry);
    await save();
    pushKept(entry);
  }

  function pushKept(entry) {
    conn.push(entry.envelope, entry.pairToken ? { pairToken: entry.pairToken } : {}).then(
      () => run(async () => { st.outbox = st.outbox.filter((e) => e.id !== entry.id); await save(); }),
      (e) => run(() => pushRefused(entry, e)),
    );
  }

  async function pushRefused(entry, e) {
    if (stopped || e?.name === 'AbortError') return;
    o.onDrop?.('push', e);
    st.outbox = st.outbox.filter((x) => x.id !== entry.id);
    if (entry.join) {
      st.joining = null;
      await save();
      // The link's uses are gone, or it expired (invite.md § Steps 2). Any other refusal (an envelope older than the
      // relay's 15 minutes after a reopen, say): the request never got there, so the next hello makes a new one.
      if (e?.code === 'relay.not_allowed') emit({ type: 'refused', code: 'invite.used_up' });
      return;
    }
    if (entry.pageId && st.cards[entry.pageId]) {
      const rec = st.cards[entry.pageId];
      if (rec.tasks.length === 0) {
        delete st.cards[entry.pageId];
        await save();
        emit({ type: 'error', replyTo: entry.pageId, code: e?.code ?? 'relay.refused' });
        return;
      }
    }
    await save();
  }

  /** `before(envelopeId)` runs before the record is stored and the envelope pushed, so what it notes is kept. */
  async function rpc(kind, pageId, body, ttl, before = () => {}) {
    const rpcId = body.rpc.id;
    st.rpc[rpcId] = { kind, pageId };
    const envelope = await seal('a2a.request', body, ttl);
    const eid = envelopeId(envelope);
    before(eid);
    await sendKept({ id: eid, envelope, pageId });
    return eid;
  }

  // ------------------------------------------------------------ the join

  async function join() {
    if (st.pair || !o.link) return;
    if (st.joining) {
      // Reopened while it waits: nothing new is pushed (invite.md § Steps 2). One the relay never took goes again.
      return;
    }
    const ts = now();
    let req;
    try {
      req = o.core.call('invite_request', { device_id: o.friendKey.deviceId, link: wireLink(o.link), kind: o.kind, ts });
    } catch (e) {
      if (e?.code === 'invite.link_expired') emit({ type: 'refused', code: 'invite.link_expired' });
      return;
    }
    const envelope = await o.friendKey.seal({
      to: req.to, recipient_enc_pk: req.recipient_enc_pk, type: req.type, body: req.body, ttl: req.ttl, now: ts,
    });
    st.joining = { link: wireLink(o.link), kind: o.kind, statement: req.statement, ts };
    await sendKept({ id: envelopeId(envelope), envelope, pairToken: req.pair_token, join: true });
  }

  async function onJoinAnswer(from, payload) {
    const j = st.joining;
    let out;
    try {
      out = o.core.call('invite_answer', {
        device_id: o.friendKey.deviceId, link: j.link, kind: j.kind, statement: j.statement, ts: j.ts, now: now(),
        from, type: payload.type, body: payload.body,
      });
    } catch (e) {
      o.onDrop?.('invite_answer', e);
      if (e?.code !== 'invite.bad_accept') return; // another link's, or dropped: the wait goes on
      st.joining = null;
      await save();
      emit({ type: 'refused', code: 'invite.bad_accept' });
      return;
    }
    if (out.paired) {
      st.pair = { device_id: out.paired.device_id, enc_key: out.paired.enc_key, name: out.paired.name ?? null };
      st.joining = null;
      await save();
      return;
    }
    // Every decline ends this request. One the owner may answer differently later (`agent_busy`, C17: "Open this link
    // again later") keeps the page's stored link, so the next hello makes a fresh request (N3); before C39 the request
    // stayed as if still waiting, and opening the link again sent nothing.
    st.joining = null;
    await save();
    emit({ type: 'refused', code: out.declined });
  }

  // ------------------------------------------------------------ what the owner's computer sends

  async function onItem(item) {
    if (item.notice) return onNotice(item.notice);
    let opened;
    try {
      opened = await o.friendKey.open({
        envelope: item.envelope,
        paired: st.pair ? [st.pair.device_id] : [],
        joining_owner: !st.pair && st.joining ? st.joining.link.device_id : null,
        now: now(),
      });
    } catch (e) {
      o.onDrop?.('open', e);
      return; // refused (a replay, another device, a malformed envelope): dropped and acked
    }
    const from = opened.header?.from;
    const payload = opened.payload ?? {};
    // A file the owner's computer sent (a piece that is a file, C25): the envelope is kept, so the file's key can be
    // had again after a reload (the core's `file_reopen`); the newest few only.
    if (st.pair && from === st.pair.device_id && hasFile(payload)) {
      const ids = blobIdsIn(payload);
      // The newest envelope naming a file is enough: one that names only files a newer one names goes.
      const older = st.fileEnvelopes.filter((k) => !k.blobIds.every((b) => ids.includes(b)));
      st.fileEnvelopes = [...older, { blobIds: ids, envelope: item.envelope }].slice(-FILE_ENVELOPES_KEPT);
    }
    if (!st.pair) {
      if (payload.type === 'invite.accept' || payload.type === 'invite.decline') await onJoinAnswer(from, payload);
      else if (payload.type === 'pair.remove' && payload.body?.reason === 'replaced') await ended('invite.replaced'); // the request waiting ends too
      return;
    }
    if (from !== st.pair.device_id) return;
    switch (payload.type) {
      case 'grant.issue': return onGrant(payload.body?.grant, 'grant.issue');
      case 'grant.revoke': return onGrant(payload.body?.grant, 'grant.revoke', payload.body?.reason);
      case 'card.update': return onCards(payload.body);
      case 'a2a.response': return onResponse(payload.body?.rpc);
      case 'a2a.event': return onTask(snapshotOf(payload.body?.event));
      case 'pair.remove':
        return ended(payload.body?.reason === 'replaced' ? 'invite.replaced' : 'invite.removed');
      default:
    }
  }

  // The grant as the core's Grant::accept takes it (signed by the pinned owner, for this device, active on an issue and
  // revoked on a revoke, newer than the one held, a revoked one never active again), then the page's clock on
  // `expires_at`. A revoke is kept, so the same grant is not taken back into use; the list then has no cards.
  async function onGrant(raw, message, reason = null) {
    let grant;
    try {
      grant = o.core.call('grant_accept', { grant: raw, provider: st.pair.device_id, me: o.friendKey.deviceId, held: st.grant, message });
    } catch (e) {
      o.onDrop?.('grant', e);
      // The first grant cannot be taken (#861): nothing can be listed under it. A later one that fails (an old
      // revision again, say) leaves the grant held as it was.
      if (!st.grant && message === 'grant.issue') emit({ type: 'unreadable', code: 'grant_accept' });
      return;
    }
    if (message === 'grant.issue' && !grantLive(grant, now())) return;
    // The owner's computer took the access back (C39, Dee: the same screen as a removal). An unpairing revokes first
    // with `peer_unpaired` and then says why in `pair.remove` (removed, or replaced by a second device: invite.md § A
    // second device), so that one is kept as a revoke, nothing more is sent under it, and `pair.remove` ends it.
    if (message === 'grant.revoke' && reason !== 'peer_unpaired') return ended('invite.removed');
    st.grant = grant;
    // A card made for this grant revision that came before it.
    const ahead = st.cardAhead;
    st.cardAhead = null;
    if (ahead && message === 'grant.issue') takeCard(ahead);
    await save();
    emitCards();
  }

  /**
   * The owner removed this friend, took the access back, or a second device took the link's place (C39): what this
   * page held of the pair goes (the owner's pin, the grant, the Agent Card, the cards and what waited to be sent), so
   * nothing more is sent under it and a new link from the same owner is a new join. The keys stay (Forget wipes them).
   */
  async function ended(code) {
    st = emptyState();
    await save();
    emit({ type: 'refused', code });
  }

  /** The live grant, or null: a revoked or expired one offers nothing. */
  const liveGrant = () => (grantLive(st.grant, now()) ? st.grant : null);

  /** Takes a verified card; returns why it was not taken (`cardsRefusal`'s code), or null. */
  function takeCard(card) {
    const g = liveGrant();
    if (g) {
      // A card for a newer grant revision than the one held waits for that grant (agent-card.md § Signing, Verify).
      const p = extOf(card);
      if (p?.grant_id === g.grant_id && intOf(p?.grant_revision) > g.revision) { st.cardAhead = card; return null; }
      const why = cardsRefusal(card, g);
      if (why) return why; // another agent's, or not one this page can read
    }
    if (!newerCard(card, st.card)) return null; // stale
    st.card = card;
    return null;
  }

  async function onCards(body) {
    const list = Array.isArray(body?.cards) ? body.cards : [];
    /** @type {string[]} */
    const dropped = [];
    for (const raw of list) {
      let card;
      try { card = o.core.call('card_verify', { card: raw, provider: st.pair.device_id }); } catch (e) { o.onDrop?.('card', e); dropped.push('card_verify'); continue; }
      const why = takeCard(card);
      if (why) { o.onDrop?.('card', why); dropped.push(why); }
    }
    await save();
    emit({ type: 'presence', reachable: true, sharingOn: true, paused: false, ownerName: ownerName() });
    emitCards();
    // Nothing this page can draw came, and something was dropped (#861): the list would stay empty for ever. The
    // friend is told, by one sentence; the code says which check, another agent's card counting only when no other
    // reason is there.
    const g = liveGrant();
    if (dropped.length && g && !st.cardAhead && !(st.card && cardsMessage(st.card, g, null))) {
      emit({ type: 'unreadable', code: dropped.find((c) => c !== 'agent_mismatch') ?? dropped[0] });
    }
  }

  function emitCards() {
    if (!st.card || !st.grant) return;
    const g = liveGrant();
    if (!g) {
      // Revoked or expired: nothing may be passed under it.
      emit({ type: 'cards', ownerName: ownerName(), cards: [], somethingElse: false, grantEnded: true });
      return;
    }
    const m = cardsMessage(st.card, g, ownerName());
    if (m) emit({ type: 'cards', ownerName: m.ownerName, cards: m.cards, somethingElse: m.somethingElse });
  }


  const recByContext = (ctx) => Object.values(st.cards).find((r) => r.contextId === ctx) ?? null;

  async function onResponse(r) {
    const w = st.rpc[r?.id];
    if (!w) return;
    delete st.rpc[r.id];
    if (w.kind === 'list') {
      for (const t of Array.isArray(r.result?.tasks) ? r.result.tasks : []) await onTask(snapshotOf(t), { quiet: true });
      // The engine answers a page at a time: the next one is asked for before the cards are given.
      const next = typeof r.result?.nextPageToken === 'string' && r.result.nextPageToken !== '' ? r.result.nextPageToken : null;
      if (next) {
        await rpc('list', null, listBody({ rpcId: id(), pageToken: next }), TTL.request);
        return;
      }
      await save();
      emit({ type: 'tasks', tasks: Object.values(st.cards).map(pageTask) });
      return;
    }
    const rec = st.cards[w.pageId];
    if (r.error && w.kind === 'cancel' && rec) rec.takenBack = false;
    if (r.error) {
      if (rec && rec.tasks.length === 0 && w.kind === 'pass') delete st.cards[w.pageId];
      await save();
      emit({ type: 'error', replyTo: w.pageId, code: r.error?.data?.reason ?? 'refused' });
      if (rec && st.cards[w.pageId]) emit({ type: 'task', task: pageTask(rec) });
      return;
    }
    await onTask(snapshotOf(r.result));
    await save();
  }

  async function onTask(snap, { quiet = false } = {}) {
    if (!snap) return;
    const rec = recByContext(snap.contextId);
    if (!rec) return;
    rec.pending = null; // any answer about the pass: the owner's computer has it (card.md § Times on a card)
    let t = rec.tasks.find((x) => x.id === snap.id);
    if (!t) {
      t = { id: snap.id, state: null, meta: {}, message: null, artifacts: [] };
      rec.tasks.push(t);
    }
    // A terminal state is never replaced by another (envelope.md § Ordering).
    if (snap.state && !(isTerminal(t.state) && t.state !== snap.state)) {
      // When the state changed (C39, "Your cards"): the event's own time, never later than this page's clock; a
      // heartbeat (the same state again) does not move it.
      if (snap.state !== t.state) t.changedAt = earlier(snap.at, now());
      t.state = snap.state;
      t.message = snap.message;
    }
    t.meta = { ...t.meta, ...snap.meta };
    // Versions in order, whatever order they came in (ListTasks gives the newest first): by the engine's `version`.
    rec.tasks.sort((a, b) => (Number.isInteger(a.meta.version) ? a.meta.version : Infinity) - (Number.isInteger(b.meta.version) ? b.meta.version : Infinity));
    for (const a of snap.artifacts) {
      const i = t.artifacts.findIndex((x) => x.artifactId && x.artifactId === a.artifactId);
      if (i >= 0) t.artifacts[i] = a;
      else t.artifacts.push(a);
    }
    if (!quiet) {
      await save();
      emit({ type: 'task', task: pageTask(rec) });
      if (isTerminal(t.state)) {
        const cause = causeOf(t.state, t.meta);
        if (t.meta.reason === 'sharing_paused') emit({ type: 'presence', reachable: false, sharingOn: false, paused: false, ownerName: ownerName() });
        if (cause === 'paused') emit({ type: 'presence', reachable: true, sharingOn: true, paused: true, ownerName: ownerName() });
      }
    }
  }

  async function onNotice(n) {
    if (n?.type !== 'expired' || typeof n.id !== 'string') return;
    const rec = Object.values(st.cards).find((r) => r.pending?.envelopeId === n.id);
    if (!rec) return;
    rec.pending = { ...rec.pending, where: 'waited_too_long', at: new Date(now()).toISOString() };
    await save();
    emit({ type: 'task', task: pageTask(rec) });
  }

  function onReceipt(r) {
    run(async () => {
      if (r?.state !== 'delivered' && r?.state !== 'acked') return;
      const rec = Object.values(st.cards).find((x) => x.pending?.envelopeId === r.id);
      if (!rec || rec.pending.where === 'waited_too_long') return;
      rec.pending = { ...rec.pending, where: 'owner_has_it', at: new Date(now()).toISOString() };
      await save();
      emit({ type: 'task', task: pageTask(rec) });
    });
  }

  // ------------------------------------------------------------ what the friend does

  const cardOf = (cardId) => {
    if (cardId === SOMETHING_ELSE_ID) return { id: SOMETHING_ELSE_ID };
    const m = st.card && liveGrant() ? cardsMessage(st.card, st.grant, null) : null;
    return m?.cards.find((c) => c.id === cardId) ?? null;
  };

  async function onFriend(msg) {
    if (msg.type === 'seal_file') return sealFile(msg);
    if (msg.type === 'drop_file') {
      if (typeof msg.file === 'string' && sealed.delete(msg.file)) {
        try { o.core.call('file_forget', { handle: msg.file }); } catch { /* gone already */ }
      }
      return;
    }
    if (msg.type === 'cancel_upload') {
      // X12b/X12c: stop this pass's upload; its rejection answers as `file.cancelled` and the sealed file stays chosen.
      if (typeof msg.id === 'string') uploading.get(msg.id)?.();
      return;
    }
    if (st.pair && st.grant?.status === 'revoked') {
      // Nothing is sent under a revoked grant, not even a list request. At a page start (hello) a revoke still held
      // (kept from before C39, or an unpairing's whose `pair.remove` never came) ends it as a removal.
      if (msg.type === 'hello') return ended('invite.removed');
      if (msg.id) emit({ type: 'error', replyTo: msg.id, code: 'grant_revoked' });
      return;
    }
    if (msg.type === 'hello') {
      if (!st.pair) return join();
      const body = {};
      const envelope = await seal('card.list', body, LIST_TTL_S);
      await sendKept({ id: envelopeId(envelope), envelope });
      return;
    }
    if (!st.pair || !st.grant) {
      if (msg.id) emit({ type: 'error', replyTo: msg.id, code: 'not_joined' });
      return;
    }
    if (!liveGrant() && msg.type !== 'list_tasks') {
      // A revoked or expired grant: nothing new is sent under it (the owner refuses it too, grant_revoked).
      if (msg.id) emit({ type: 'error', replyTo: msg.id, code: 'grant_revoked' });
      return;
    }
    if (msg.type === 'open_file') return openFile(msg);
    const m = cardsMessage(st.card, st.grant, null);
    switch (msg.type) {
      case 'list_tasks':
        // Where each card is, from this browser's own copy at once (it shows while the owner's computer is off, N9),
        // then the owner's answer. `local`: this browser's copy, which can be behind the owner's.
        emit({ type: 'tasks', tasks: Object.values(st.cards).map(pageTask), local: true });
        await rpc('list', null, listBody({ rpcId: id() }), TTL.request);
        return;
      case 'pass_card': {
        const card = cardOf(msg.cardId);
        if (!card || !m || st.cards[msg.id] || sending.has(msg.id) || (card.id === SOMETHING_ELSE_ID && !m.somethingElse)) {
          emit({ type: 'error', replyTo: msg.id, code: 'unknown_card' });
          return;
        }
        if (msg.file === undefined || msg.file === null) return passCard(msg, null);
        // card.md rule 8: a file only on a card whose switch is on, never on "Something else".
        if (card.id === SOMETHING_ELSE_ID || card.allowsFile !== true) {
          emit({ type: 'error', replyTo: msg.id, code: 'card_file_not_allowed' });
          return;
        }
        if (!sealed.has(msg.file)) {
          emit({ type: 'error', replyTo: msg.id, code: 'file.unknown' });
          return;
        }
        // The upload runs outside the one-at-a-time chain, so what the relay brings meanwhile is not held up; the pass
        // itself is sealed and kept in the chain once the file is at the store.
        sending.add(msg.id);
        sendFile(msg.file, msg.id).then(
          (file) => run(async () => {
            sending.delete(msg.id);
            // A pass that did not go leaves no file at the relay (it would count against this browser's files).
            if (!(await passCard(msg, file))) dropBlob(file.blobId);
          }),
          (e) => run(() => { sending.delete(msg.id); emit({ type: 'error', replyTo: msg.id, code: codeOf(e, 'relay.transfer') }); }),
        );
        return;
      }
      case 'answer':
      case 'ask_change':
      case 'take_back': {
        const rec = st.cards[msg.id];
        if (!rec) {
          emit({ type: 'error', replyTo: msg.id, code: 'unknown_task' });
          return;
        }
        const last = rec.tasks.at(-1) ?? null;
        if (msg.type === 'answer') {
          if (last?.state !== 'TASK_STATE_INPUT_REQUIRED') return emit({ type: 'error', replyTo: msg.id, code: 'bad_state' });
          await rpc('answer', msg.id, answerBody(msg.text, { taskId: last.id, ids: { rpcId: id(), messageId: id(), contextId: rec.contextId } }), TTL.pass);
          return;
        }
        if (msg.type === 'ask_change') {
          const v1 = rec.tasks[0];
          if (!v1 || !isTerminal(last.state)) return emit({ type: 'error', replyTo: msg.id, code: 'bad_state' });
          const skillId = rec.cardId === SOMETHING_ELSE_ID ? null : rec.cardId;
          const body = changeBody(msg.note, { grant: st.grant, agentId: m.agentId, skillId, cardId: v1.meta.card_id ?? v1.id, ids: { rpcId: id(), messageId: id(), contextId: rec.contextId } });
          await rpc('change', msg.id, body, TTL.pass);
          return;
        }
        // take_back
        if (last && isTerminal(last.state)) return emit({ type: 'error', replyTo: msg.id, code: 'bad_state' });
        rec.takenBack = true;
        await rpc('cancel', msg.id, cancelBody(last ? { taskId: last.id, rpcId: id() } : { messageId: rec.messageId, rpcId: id() }), TTL.request);
        return;
      }
      default:
        emit({ type: 'error', replyTo: msg.id ?? null, code: 'bad_message' });
    }
  }

  // ------------------------------------------------------------ the friend's file (C38)

  /** A first pass (card.md § Passing a card), with the friend's file at the store when `file` is given. Checked again
   *  here: the grant or the cards may have changed while a file was uploading. */
  async function passCard(msg, file) {
    if (stopped) return false;
    const card = cardOf(msg.cardId);
    const m = st.card && liveGrant() ? cardsMessage(st.card, st.grant, null) : null;
    if (!card || !m || st.cards[msg.id] || (card.id === SOMETHING_ELSE_ID && !m.somethingElse) || (file && card.allowsFile !== true)) {
      emit({ type: 'error', replyTo: msg.id, code: liveGrant() ? 'unknown_card' : 'grant_revoked' });
      return false;
    }
    const ids = { rpcId: id(), messageId: id(), contextId: id() };
    const body = passBody(msg, card, { grant: st.grant, agentId: m.agentId, cardRevision: m.cardRevision, ids, file });
    const rec = { id: msg.id, cardId: card.id, title: str(card.title), passedAt: new Date(now()).toISOString(), contextId: ids.contextId, messageId: ids.messageId, tasks: [], pending: null };
    st.cards[msg.id] = rec;
    let sealedPass = false;
    try {
      await rpc('pass', msg.id, body, TTL.pass, (eid) => { sealedPass = true; rec.pending = { envelopeId: eid, where: 'not_there_yet' }; });
    } catch (e) {
      if (sealedPass || !file) throw e; // sealed and kept: it goes, as any pass does
      // Not sealed (a file the core let go meanwhile): nothing was sent.
      delete st.cards[msg.id];
      delete st.rpc[body.rpc.id];
      await save();
      emit({ type: 'error', replyTo: msg.id, code: codeOf(e, 'file.failed') });
      return false;
    }
    if (file) sealed.delete(file.handle); // in the envelope now: the core let its key go
    emit({ type: 'task', task: pageTask(rec) });
    return true;
  }

  /** Delete an uploaded file no pass carries; best effort (the relay deletes it at its expiry anyway). */
  function dropBlob(blobId) {
    conn.blobDelete?.(blobId).catch(() => {});
  }

  /** A file being read into the core, reported in chunks (never the content): the wrapper keeps the same File shape. */
  function readWithProgress(file, onProgress) {
    const isBlob = typeof file?.arrayBuffer === 'function' && typeof file?.size === 'number';
    if (!isBlob) return file;
    const size = Math.max(0, Number(file.size) || 0);
    const chunk = 256 * 1024;
    if (typeof file.slice !== 'function') {
      return {
        name: file.name,
        size,
        async arrayBuffer() {
          onProgress(0, size);
          const buf = await file.arrayBuffer();
          onProgress(size, size);
          return buf;
        },
      };
    }
    return {
      name: file.name,
      size,
      async arrayBuffer() {
        const out = new Uint8Array(size);
        let at = 0;
        if (size === 0) onProgress(0, 0);
        while (at < size) {
          const end = Math.min(size, at + chunk);
          const part = new Uint8Array(await file.slice(at, end).arrayBuffer());
          const take = Math.min(part.byteLength, end - at);
          out.set(part.subarray(0, take), at);
          at += take;
          onProgress(at, size);
          if (take === 0) break;
        }
        return out.buffer;
      },
    };
  }

  const fileSizeOf = (file) => (typeof file?.size === 'number' ? file.size : ArrayBuffer.isView(file?.bytes) ? file.bytes.byteLength : file?.bytes instanceof ArrayBuffer ? file.bytes.byteLength : 0);

  /** Check and seal a chosen file: `file_sealed {replyTo, file: handle}` or `file_refused {replyTo, code}`.
   *  X12b: `file_progress {replyTo, phase: 'sealing', loaded, total}` while its bytes are read. */
  async function sealFile(msg) {
    const replyTo = msg.id ?? null;
    const total = Math.max(0, Number(fileSizeOf(msg.file)) || 0);
    let last = -1;
    const progress = (loaded, whole = total) => {
      if (stopped) return;
      const t = Number(whole);
      const totalNow = Number.isFinite(t) && t > 0 ? t : 0;
      const raw = Number(loaded);
      const n = Number.isFinite(raw) ? Math.max(0, raw) : 0;
      const clamped = totalNow > 0 ? Math.min(totalNow, n) : 0;
      if (clamped <= last) return;
      last = clamped;
      emit({ type: 'file_progress', replyTo, phase: 'sealing', loaded: clamped, total: totalNow });
    };
    progress(0);
    let out;
    try {
      out = await o.core.sealFile(readWithProgress(msg.file, progress));
    } catch (e) {
      if (stopped) return;
      emit({ type: 'file_refused', replyTo, code: codeOf(e, 'file.failed') });
      return;
    }
    // stop() ran while the core was sealing: let its new handle go instead of keeping it after the stop sweep.
    if (stopped) {
      try { o.core.call('file_forget', { handle: out.handle }); } catch { /* already gone */ }
      return;
    }
    progress(total || out?.size || 0, total || out?.size || 0);
    sealed.set(out.handle, { ciphertext: out.ciphertext });
    emit({ type: 'file_sealed', replyTo, file: out.handle });
  }

  /** Upload a sealed file for the owner's computer: the placeholder its part goes in as. Within `timing.fileSendMs`,
   *  or `relay.transfer_timeout` (the whole-time limit or no bytes sent for `timing.fileStallMs`), or `relay.transfer`
   *  (no connection: the relay request waits for one, so it never waits on nothing).
   *  X12b/X12c: progress for bytes sent (clamped and monotonic), and `cancel_upload` stops it with `file.cancelled`,
   *  keeping the sealed file. Any uploaded blob is deleted when the upload stops, fails or times out. */
  async function sendFile(handle, passId = null) {
    const { ciphertext } = sealed.get(handle);
    const total = ciphertext.byteLength;
    const ctl = limited(timing.fileSendMs);
    const cancel = () => ctl.abort(Object.assign(new Error('the upload was cancelled'), { code: 'file.cancelled' }));
    if (passId) uploading.set(passId, cancel);
    let slot = null;
    try {
      slot = await conn.blobPut({ size: total, readers: [st.pair.device_id], expiresAt: now() + FILE_TTL_MS }, { signal: ctl.signal });
      if (!Number.isSafeInteger(slot?.expires_at) || typeof slot?.blob_id !== 'string' || slot.blob_id === '') {
        throw Object.assign(new Error('blob.put answer'), { code: 'relay.bad_request' });
      }
      if (passId) emit({ type: 'file_progress', replyTo: passId, phase: 'uploading', loaded: 0, total });
      let lastSent = 0;
      const onProgress = passId
        ? (loaded) => {
            const raw = Number(loaded);
            const n = Number.isFinite(raw) && raw > 0 ? Math.min(total, raw) : 0;
            if (n <= lastSent) return;
            lastSent = n;
            emit({ type: 'file_progress', replyTo: passId, phase: 'uploading', loaded: n, total });
          }
        : undefined;
      await upload(slot, ciphertext, {
        ...transfer, signal: ctl.signal, onProgress, stallMs: timing.fileStallMs,
      });
      return { handle, blobId: slot.blob_id, expiresAt: slot.expires_at };
    } catch (e) {
      if (typeof slot?.blob_id === 'string' && slot.blob_id !== '') dropBlob(slot.blob_id);
      const reason = ctl.signal.aborted ? ctl.signal.reason : null;
      throw reason ?? e;
    } finally {
      if (passId) uploading.delete(passId);
      ctl.done();
    }
  }

  /** An abort signal that fires after `ms` with `relay.transfer_timeout`, or at stop(); `abort(reason)` stops it early. */
  function limited(ms, code = 'relay.transfer_timeout', detail = 'the file took too long') {
    const ctl = new AbortController();
    const timer = setTimeout(() => ctl.abort(Object.assign(new Error(detail), { code })), ms);
    const onHalt = () => ctl.abort(halt.signal.reason);
    if (halt.signal.aborted) onHalt();
    else halt.signal.addEventListener('abort', onHalt, { once: true });
    return {
      signal: ctl.signal,
      abort: (reason) => ctl.abort(reason),
      done: () => { clearTimeout(timer); halt.signal.removeEventListener('abort', onHalt); },
    };
  }

  /** The sealed length the reference names (envelope.md § Large payloads and blobs), or null: no size, or over the
   *  page's 8 MiB (the core refuses such a part anyway). */
  function sealedLength(part) {
    const size = part?.metadata?.[TASK_EXT]?.blob?.size;
    if (!Number.isSafeInteger(size) || size < 0 || size > PAGE_OPEN_MAX_BYTES) return null;
    return 24 + 16 * Math.max(1, Math.ceil(size / 65_536)) + size;
  }

  /** The file part of Version `n` of a card (1 is the first completed task), or null. */
  function versionPart(rec, n) {
    const done = rec.tasks.filter((t) => t.state === 'TASK_STATE_COMPLETED');
    const t = Number.isInteger(n) && n >= 1 ? done[n - 1] : null;
    return t ? fileParts(t.artifacts)[0] ?? null : null;
  }

  /** A new handle for a file part whose handle the core no longer holds (a reload): from the kept envelope. */
  function reopen(blobId) {
    const kept = [...st.fileEnvelopes].reverse().find((k) => k.blobIds.includes(blobId));
    if (!kept) return null;
    try {
      const out = o.core.call('file_reopen', { device_id: o.friendKey.deviceId, envelope: kept.envelope, paired: [st.pair.device_id], now: now() });
      return out.files.find((p) => blobIdOf(p) === blobId) ?? null;
    } catch (e) {
      o.onDrop?.('file_reopen', e);
      return null;
    }
  }

  /** Open the file of a piece: `file {replyTo, version, name, mediaType, text}` (text null: not a text file the page
   *  shows) or `file {replyTo, version, code}`. */
  async function openFile(msg) {
    const reply = (x) => emit({ type: 'file', replyTo: msg.id, version: msg.version, ...x });
    const rec = st.cards[msg.id];
    const part = rec ? versionPart(rec, msg.version) : null;
    if (!part) return reply({ code: 'file.unknown' });
    if (typeof part.batonly_file !== 'string') return reply({ code: typeof part.batonly_file_refused === 'string' ? part.batonly_file_refused : 'file.malformed' });
    const blobId = blobIdOf(part);
    // The transfer runs outside the one-at-a-time chain; the core opens what came back inside it again.
    const want = sealedLength(part);
    void (async () => {
      let bytes;
      const ctl = limited(timing.fileOpenMs);
      try {
        const got = await conn.blobGet(blobId, { signal: ctl.signal });
        // The relay's size is checked against the reference before anything is downloaded (relay.md § Blobs).
        if (want === null || got?.size !== want) throw Object.assign(new Error('size'), { code: 'file.integrity' });
        bytes = await download(got, { ...transfer, signal: ctl.signal, stallMs: timing.fileStallMs });
      } catch (e) {
        const reason = ctl.signal.aborted ? ctl.signal.reason : e;
        run(() => reply({ code: codeOf(reason, 'relay.transfer') }));
        return;
      } finally {
        ctl.done();
      }
      run(async () => {
        let opened;
        try {
          opened = o.core.openFile(part.batonly_file, bytes);
        } catch (e) {
          if (e?.code !== 'file.unknown') return reply({ code: codeOf(e, 'file.failed') });
          const again = reopen(blobId);
          if (typeof again?.batonly_file !== 'string') return reply({ code: again?.batonly_file_refused ?? 'file.unknown' });
          part.batonly_file = again.batonly_file; // this page's handle from now on
          try { opened = o.core.openFile(again.batonly_file, bytes); } catch (e2) { return reply({ code: codeOf(e2, 'file.failed') }); }
        }
        opened.bytes?.fill?.(0);
        reply({ name: opened.name ?? null, mediaType: opened.media_type ?? null, text: typeof opened.text === 'string' ? opened.text : null });
      });
    })();
  }

  // ------------------------------------------------------------ start

  const ready = run(async () => {
    const kept = await o.store.get(ENGINE_RECORD);
    if (kept && typeof kept === 'object') st = { ...emptyState(), ...kept };
    // A card that came back more than 30 days ago is not kept any more (C39).
    for (const [k, rec] of Object.entries(st.cards ?? {})) if (backTooLong(rec, now())) delete st.cards[k];
    const allow = [st.pair?.device_id ?? o.link?.device_id].filter(Boolean);
    conn = o.connect({ relay: o.relayUrl, pageRelay: o.pageRelay, deviceId: o.friendKey.deviceId, deviceKey: o.deviceKey, onItem: (i) => run(() => onItem(i)), onReceipt, allow });
    conn.start();
    // What a closed page left unpushed goes again, the same bytes.
    for (const e of st.outbox) pushKept(e);
  });

  return {
    ready,
    send(msg) { return run(() => onFriend(msg)); },
    subscribe(fn) { subscribers.add(fn); return () => subscribers.delete(fn); },
    /** "Forget this browser" (key/forget.mjs `forgetBrowser`): the owner is told over this connection, then the page's
     *  data goes. */
    forget(forgetBrowser) {
      return run(() => forgetBrowser({
        friendKey: o.friendKey,
        owner: owner(),
        relay: conn,
        locks: o.locks,
      }));
    },
    stop() {
      stopped = true;
      halt.abort(Object.assign(new Error('stopped'), { code: 'relay.stopped' }));
      uploading.clear();
      sending.clear();
      for (const handle of sealed.keys()) {
        try { o.core.call('file_forget', { handle }); } catch { /* already gone */ }
      }
      sealed.clear();
      subscribers.clear();
      try { conn?.stop(); } catch { /* already */ }
    },
  };
}
