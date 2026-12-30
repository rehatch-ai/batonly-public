// The link opens the list of cards (C33, #1434): what the page does from the moment it starts until the list shows,
// and while it shows. Design note part one: N3, N5, N9, N14, N15; invite.md § Steps 2 and § Receiving on the friend's
// side; C32's README, "Every page start, first".
//
// In order, at every start:
// 1. `finishForget()` before anything else (C32). Forgotten: the one sentence, and nothing else. Not finished: Dee's
//    sentence, "Finish removing" and the grey way out (C39), and nothing else.
// 2. The link, if the address has one, is read; nothing is done with it yet.
// 3. Nothing more until the page is shown to a person: visible and not prerendered (N14). A link preview or a mail
//    scanner that renders the page without showing it stores nothing and sends nothing.
// 4. The page's store, if there is one: a friend already in has the list as last received and the owner's device ID.
// 5. With a link:
//    - run out by the page's clock: "This link has run out. ..."; nothing is stored or sent;
//    - for another relay: the app-only sentence; nothing is stored, dialled or sent;
//    - for the owner whose list this browser keeps: a friend coming back. The link's secret is not used or kept again
//      (N9);
//    - otherwise: stored (its secret with it, N9), so a closed page still gets in later (N5).
//    Then, stored or not, the link leaves the address bar and the history entry (N14).
//    With no link: an ending kept from an earlier visit (removed, pushed out: C39) shows again; else a stored link (a
//    page closed while it waited) or the kept list goes on; with neither, the no-link screen (`no_link`, C39), or,
//    when a link was opened that the page cannot read (cut short, or made by another version), its screen (`ended`,
//    code `link.bad`); nothing is sent.
// 6. The owner channel opens and the page says hello. What comes back draws the list. With nothing back within
//    OFF_AFTER_MS (JOINING_OFF_AFTER_MS while it joins, saying "Connecting" meanwhile), the page says the agent is off; while waiting to get in, the link's `expires_at` ends the wait.
//
// The owner channel is the stand-in's shape for now (C66): `{send(msg), subscribe(fn) -> unsubscribe, stop()}`, made
// by `openChannel({link, relayUrl})`. C67 makes the real one: keys (C32), the relay (C31) and handshake 3.

import { finishForget as finishForgetDefault } from '../key/forget.mjs';
import { showForgotten } from '../key/forget-view.mjs';
import { openStore as openStoreDefault } from '../key/store.mjs';
import { LinkError, checkLink, readLink, scrubAddress, whenShown } from './link.mjs';
import { ENDS_WHEN_IN, createListState, screen, step } from './list-model.mjs';
import { mountList } from './list-view.mjs';
import { CARDS_LATE_MS, JOINING_OFF_AFTER_MS, LIST_RECORD, MINUTE_MS, OFF_AFTER_MS } from './settings.mjs';
import { FORGET_CLEAR_SITE_DATA, OPEN_FORGET_TRY_AGAIN, OPEN_FORGET_UNFINISHED } from './strings.mjs';

/**
 * @param {object} o
 * @param {HTMLElement} o.root            where the page draws
 * @param {{document: Document, location: Location, history: History}} o.win
 * @param {string} o.pageRelay            the relay this build is for (PAGE_TARGET.relay)
 * @param {(args: {link: object, relayUrl: string|null}) => {send: Function, subscribe: Function, stop: Function}} o.openChannel
 * @param {(card: object) => void} [o.onOpen]           a row was pressed
 * @param {() => Promise<unknown>} [o.onForget]          "Forget" was confirmed (C32's forgetBrowser)
 * @param {() => Promise<any>} [o.finishForget]
 * @param {(opts?: {create?: boolean}) => Promise<any>} [o.openStore]
 * @param {() => number} [o.now]
 * @param {typeof setTimeout} [o.setTimer]
 * @param {typeof clearTimeout} [o.clearTimer]
 * @returns {Promise<{status: string, stop: () => void, state: () => object}>}
 *   status: `forgotten`, `forget_unfinished`, `no_link`, `ended` (expired, app only or a link it cannot read, from the
 *   start), `running`.
 */
export async function startList(o) {
  try {
    const h = await begin(o);
    // Every exit, whichever path it took: the link's secret does not stay in the address bar or the history entry.
    // Each path scrubs where it should; this is the guard that no path, now or later, forgets to.
    if (o.win.location.hash) scrubAddress(o.win);
    return h;
  } catch (e) {
    // Whatever went wrong, the link's secret does not stay in the address bar.
    try { if (o.win.location.hash) scrubAddress(o.win); } catch { /* nothing more to do */ }
    throw e;
  }
}

async function begin(o) {
  const {
    root,
    win,
    pageRelay,
    openChannel,
    onOpen,
    onForget,
    finishForget = finishForgetDefault,
    openStore = openStoreDefault,
    now = Date.now,
    setTimer = setTimeout,
    clearTimer = clearTimeout,
  } = o;
  const doc = win.document;
  const idle = (status) => ({ status, stop() {}, state: () => ({}) });

  // 1. A Forget that a closed tab or a crash cut short is finished before anything else.
  const f = await finishForget();
  if (f?.forgotten === true) {
    // A new link opened after a Forget that was cut short: its secret leaves the address bar too.
    if (win.location.hash) scrubAddress(win);
    showForgotten(root);
    return idle('forgotten');
  }
  if (f && f.forgotten === false) {
    // The link's secret does not stay in the address bar meanwhile; the friend still has the link itself.
    if (win.location.hash) scrubAddress(win);
    showForgetUnfinished(root, o);
    return idle('forget_unfinished');
  }

  // 2. The link, read only. A link the page cannot read is no link to it; it still leaves the address bar below.
  let link = null;
  let unreadable = false;
  try {
    link = readLink(win.location.hash);
  } catch (e) {
    if (!(e instanceof LinkError)) throw e;
    unreadable = true;
  }

  // 3. Shown to a person first (N14).
  await whenShown(doc);

  // 4. What this browser keeps.
  let store = await openStore().catch(() => null);
  const keptRecords = store ? await store.getMany([LIST_RECORD.kept, LIST_RECORD.link]).catch(() => ({})) : {};
  let kept = validKept(keptRecords[LIST_RECORD.kept]);
  // A friend the owner removed (or pushed out by a second device) while in (C39): the page keeps how it ended, so a
  // reload without a link shows it again. It is not a friend coming back: a new link from the owner is a new join.
  const keptEnded = typeof kept?.ended === 'string' ? kept.ended : null;
  let storedLink = validStoredLink(keptRecords[LIST_RECORD.link]);
  if (storedLink && kept && !(now() < storedLink.expiresMs)) {
    // A friend who is in, with a stored link past its time: the secret goes (N9). A page that was still waiting on it
    // says it ran out, below, and deletes it there.
    await forgetLink(store);
    storedLink = null;
  }

  // 5. The link.
  let ownerDevice = kept?.ownerDevice ?? null;
  let waitingOn = null; // the link this page waits on to get in, if it is not in yet
  let relayUrl = kept?.relayUrl ?? null;
  const coming = link && kept && !keptEnded && kept.ownerDevice === link.device_id;
  // A cut-off link in a browser that holds a list (#1791; Dee, 16 Dec): the list stays, with a line over it.
  let badLink = false;
  if (unreadable) {
    scrubAddress(win);
    link = null;
    badLink = Boolean(kept && !keptEnded);
  }
  if (link) {
    const check = checkLink(link, { pageRelay, now: now() });
    if (coming) {
      // A friend coming back: in already, whatever the link's own clock says. Its secret is not kept again.
      scrubAddress(win);
      if (check.ok) relayUrl = check.relayUrl;
    } else if (!check.ok) {
      scrubAddress(win);
      if (check.code === 'link.malformed' && kept && !keptEnded) {
        badLink = true; // the kept list goes on below, with the line; nothing of the link is kept or sent
      } else {
        if (check.code === 'link.malformed') return showEnding(root, 'link.bad', null);
        if (storedLink && storedLink.device_id === link.device_id) await forgetLink(store);
        return showEnding(root, check.code, link.name);
      }
    } else {
      relayUrl = check.relayUrl;
      try {
        store ??= await openStore({ create: true });
        // A new link after an ending this browser kept (removed, pushed out): the new link is what the page waits on
        // now, so a reload before the list comes waits on it, not on the old ending (C39).
        await store.put(keptEnded ? { [LIST_RECORD.link]: storedForm(link), [LIST_RECORD.kept]: undefined } : { [LIST_RECORD.link]: storedForm(link) });
      } catch {
        // Nothing can be kept in this browser (a private window that refuses IndexedDB, say). The page goes on with
        // the link in memory; a reload then needs the link again, which has left the address bar below regardless.
      }
      scrubAddress(win);
      ownerDevice = link.device_id;
      waitingOn = link;
      if (kept && (keptEnded || kept.ownerDevice !== link.device_id)) kept = null; // another owner's list, or an ended one, is not shown
    }
  } else if (keptEnded) {
    // Removed, or pushed out by a second device, at an earlier visit, and no new link: how it ended, again.
    return showEnding(root, keptEnded, kept.ownerName ?? null);
  } else if (!kept && storedLink) {
    // A page closed while it waited (N5): it goes on waiting on the link it stored.
    const check = checkLink(storedLink, { pageRelay, now: now() });
    if (!check.ok) {
      await forgetLink(store);
      if (check.code === 'link.malformed') return showEnding(root, 'no_link', null, 'no_link');
      return showEnding(root, check.code, storedLink.name);
    }
    relayUrl = check.relayUrl;
    ownerDevice = storedLink.device_id;
    waitingOn = storedLink;
  } else if (!kept) {
    // A link opened that the page cannot read (cut short, or made by another version), with nothing else to go on:
    // the friend is told, in the words for it, and nothing is sent.
    if (unreadable) return showEnding(root, 'link.bad', null);
    // Opened without a link (C39, Dee): its title and sentence.
    return showEnding(root, 'no_link', null, 'no_link');
  }

  // 6. Running.
  let state = createListState({ ownerName: kept ? kept.ownerName : (waitingOn?.name ?? null), kept, badLink });
  let stopped = false;
  const timers = new Set();
  const later = (ms, fn) => {
    const t = setTimer(() => { timers.delete(t); if (!stopped) fn(); }, ms);
    timers.add(t);
  };
  const forgetWrapped = onForget
    ? async () => {
        await onForget();
        stop(); // the page now reads one sentence (forget-view.mjs); nothing more is drawn or sent
      }
    : undefined;
  // "Try again" (#861): what came could not be read. The page asks again (a hello asks a friend who is in for
  // `card.list`, owner-channel.mjs) and waits CARDS_LATE_MS afresh; the sentence stays, with the focus on the button,
  // until a list comes or the same answer comes back.
  const tryAgain = () => {
    if (stopped) return;
    armLate();
    channel?.send({ type: 'hello' });
  };
  const view = mountList(root, { onOpen, onForget: forgetWrapped, onTryAgain: tryAgain });
  let lateTimer = null;
  function clearLate() {
    if (lateTimer === null) return;
    clearTimer(lateTimer);
    timers.delete(lateTimer);
    lateTimer = null;
  }
  function armLate() {
    clearLate();
    const t = setTimer(() => {
      timers.delete(t);
      lateTimer = null;
      if (!stopped) dispatch({ type: 'cards_late' });
    }, CARDS_LATE_MS);
    lateTimer = t;
    timers.add(t);
  }
  const draw = () => { if (!stopped) view.draw(screen(state, { now: now() }), state.ownerName); };
  // "Your cards" says "12 minutes ago" and "since 14:20" (C39): while it has a row, it is drawn again each minute.
  let ticking = false;
  const tick = () => {
    ticking = false;
    if (Object.keys(state.mine).length === 0) return;
    draw();
    ticking = true;
    later(MINUTE_MS, tick);
  };

  let channel = null;
  let unsubscribe = () => {};
  function stop() {
    if (stopped) return;
    stopped = true;
    for (const t of timers) clearTimer(t);
    timers.clear();
    unsubscribe();
    try { channel?.stop(); } catch { /* already stopped */ }
  }

  const dispatch = (ev) => {
    if (stopped) return;
    const was = state;
    state = step(state, ev);
    // The owner's computer answered and the list is not there yet: CARDS_LATE_MS later, the page says it cannot read
    // what came (#861). One wait at a time; a list, or the agent going off, ends it.
    if (state.list || state.agentOn !== true) clearLate();
    else if (!state.unreadable && lateTimer === null) armLate();
    if (state.unreadable && !was.unreadable && !state.list && !state.ending) {
      draw();
      // The screen changed under the friend: the focus goes to the sentence, as on an ending's title.
      (root.querySelectorAll?.('.page-title')[0] ?? root.querySelectorAll?.('.page-sentence')[0] ?? root.children?.[0])?.focus?.();
      return;
    }
    if (ev.type === 'link_expired') forgetLink(store); // the link's time is up: its secret goes, in or not (N9)
    if (state.ending && !was.ending) {
      // The link ran out while the page waited, the owner's side refused it, or the friend was removed or pushed
      // out (C39): stop. A final refusal deletes the link's secret (N9); `agent_busy` is not final, and `replaced`
      // keeps it for "Use it here" (C14).
      if (ev.type === 'refused' && !KEEPS_LINK.has(state.ending)) forgetLink(store);
      // Removed or pushed out is kept whether or not the list had come (a page paired but not yet shown a list too),
      // so a reload shows it again and does not ask again by itself: "Use it here" (C14) is the friend's tap.
      if (ENDS_WHEN_IN.has(state.ending)) keepEnded(state.ending);
      draw();
      stop(); // the table (a card the friend had open) closes with the channel, and the list's place shows again
      // The screen changed under the friend (a row or a card may have had the focus): the focus goes to its title.
      (root.querySelectorAll?.('.page-title')[0] ?? root.querySelectorAll?.('.page-sentence')[0] ?? root.children?.[0])?.focus?.();
      return;
    }
    if (state.in && (ev.type === 'cards' || state.paused !== was.paused)) keep();
    draw();
  };

  async function keepEnded(code) {
    if (!store || ownerDevice === null) return;
    try {
      await store.put({ [LIST_RECORD.kept]: { ownerDevice, ownerName: state.ownerName, relayUrl, cards: [], somethingElse: false, paused: false, ended: code } });
    } catch {
      // Not kept: a reload may show the list as last kept; nothing is sent under it (the channel dropped the pair).
    }
  }

  // The list as last received, so it shows from this browser's copy while the agent is off (N9).
  async function keep() {
    if (!store || ownerDevice === null) return;
    if (!state.list) return;
    const { cards, somethingElse } = state.list;
    try {
      // `paused`: the last six-word check result this page saw (C36), so a reload still shows the paused line.
      await store.put({ [LIST_RECORD.kept]: { ownerDevice, ownerName: state.ownerName, relayUrl, cards, somethingElse, paused: state.paused } });
    } catch {
      // Kept or not, the list shows now; it only cannot show from this browser's copy the next time.
    }
  }

  // Another tab forgot this browser (or the friend cleared the site's data): this tab stops and says so.
  store?.onGone?.(async () => {
    if (stopped) return;
    stop();
    const again = await finishForget();
    if (again?.forgotten === false) showForgetUnfinished(root, o);
    else showForgotten(root);
  });

  draw();
  // A page still joining (no list kept) says "Connecting" and waits longer than one that holds cards (C96, #1811): the
  // owner's computer may be making its copy. An answer or the cards, whenever they come, replace the wait.
  later(state.in ? OFF_AFTER_MS : JOINING_OFF_AFTER_MS, () => dispatch({ type: 'nothing_came_back' }));
  // While a link (and its secret) is kept, its `expires_at` ends it: a page still waiting stops; a friend who is in
  // only loses the stored secret.
  const secretKept = waitingOn ?? storedLink;
  if (secretKept) later(Math.max(0, secretKept.expiresMs - now()), () => dispatch({ type: 'link_expired' }));

  // A friend coming back gets no link: its secret is not used again (N9).
  try {
    channel = openChannel({ link: waitingOn, relayUrl });
    unsubscribe = channel.subscribe((msg) => {
      if (msg?.type === 'presence' || msg?.type === 'cards') dispatch(msg);
      else if (msg?.type === 'unreadable' && typeof msg.code === 'string') dispatch({ type: 'unreadable', code: msg.code });
      else if (msg?.type === 'task' || msg?.type === 'tasks') {
        dispatch(msg);
        if (!ticking && Object.keys(state.mine).length > 0) {
          ticking = true;
          later(MINUTE_MS, tick);
        }
      }
      else if (msg?.type === 'refused' && typeof msg.code === 'string') dispatch({ type: 'refused', code: msg.code });
    });
    channel.send({ type: 'hello' });
  } catch (e) {
    stop();
    throw e;
  }

  return { status: 'running', stop, state: () => state };
}

// ---------------------------------------------------------------- helpers

/** Only what the page uses of the link is stored, secret included (N9). Deleted at expiry, here. */
function storedForm(link) {
  const { v, relay, device_id, enc_pk, secret, expires_at, expiresMs, name, wire_name } = link;
  return { v, relay, device_id, enc_pk, secret, expires_at, expiresMs, name, wire_name: wire_name ?? null };
}

function validStoredLink(r) {
  if (!r || typeof r !== 'object' || r.v !== 3) return null;
  if (typeof r.relay !== 'string' || typeof r.device_id !== 'string' || typeof r.secret !== 'string') return null;
  if (!Number.isFinite(r.expiresMs)) return null;
  return { ...r, name: typeof r.name === 'string' ? r.name : null, wire_name: typeof r.wire_name === 'string' ? r.wire_name : null };
}

function validKept(r) {
  if (!r || typeof r !== 'object' || typeof r.ownerDevice !== 'string' || !Array.isArray(r.cards)) return null;
  return r;
}

/** Endings after which the stored link stays: `agent_busy` asks again when the link is opened again (C17, N3), and
 *  `replaced` has "Use it here" (C14, N9). */
const KEEPS_LINK = new Set(['invite.agent_busy', 'invite.replaced']);

async function forgetLink(store) {
  try {
    await store?.put({ [LIST_RECORD.link]: undefined });
  } catch {
    // The store is gone (Forget): the link went with it.
  }
}

function showEnding(root, code, ownerName, status = 'ended') {
  const view = mountList(root);
  const state = createListState({ ownerName, ending: code });
  view.draw(screen(state), state.ownerName);
  return { status, stop() {}, state: () => state };
}

/**
 * A Forget whose wipe did not finish (C32: `{forgotten: false}`): the keys and cards may still be there, so the page
 * says neither that they are gone nor shows them (Dee, 15 Dec, #1440): the sentence, "Finish removing", and in grey
 * under it the other way out. The button runs the wipe again (`finishForget`, the same as a page start), once at a
 * time: done (or finished meanwhile by another tab, so no mark is left), the page reads C32's one sentence; not done,
 * this screen again, with the focus back on the button. Nothing is sent and no list is shown either way.
 */
function showForgetUnfinished(root, o, { focus = 'sentence' } = {}) {
  const finishForget = o.finishForget ?? finishForgetDefault;
  const doc = root.ownerDocument;
  const p = doc.createElement('p');
  p.setAttribute('class', 'page-sentence');
  p.setAttribute('data-code', 'forget_unfinished');
  p.textContent = OPEN_FORGET_UNFINISHED;
  p.tabIndex = -1;
  const again = doc.createElement('button');
  again.setAttribute('type', 'button');
  again.setAttribute('class', 'page-button');
  again.textContent = OPEN_FORGET_TRY_AGAIN;
  const note = doc.createElement('p');
  note.setAttribute('class', 'page-note');
  note.textContent = FORGET_CLEAR_SITE_DATA;
  let busy = false;
  again.addEventListener('click', async () => {
    if (busy) return;
    busy = true;
    again.disabled = true;
    again.setAttribute('aria-busy', 'true');
    const f = await finishForget(); // never throws (forget.mjs)
    if (f?.forgotten === false) showForgetUnfinished(root, o, { focus: 'button' });
    else showForgotten(root);
  });
  root.replaceChildren(p, again, note);
  (focus === 'button' ? again : p).focus();
}
