// The page's start (C67 part two, #1468): the list of cards (list/page.mjs) on the real owner channel
// (engine/real-channel.mjs), and the card on the table (hands/hands-view.mjs) when a row is pressed. App.svelte calls
// `startPage` once, after the first screen is drawn.
//
// One channel per page start. The list reads its `presence` and `cards`; the table reads `task`, `error` and
// `presence`. A reload asks the owner's computer for the friend's tasks (`list_tasks`), so a card opened again shows
// where its task is (`update(task)`), and the list's "Your cards" rows (C39). If exactly one card is in the friend's
// hand at the start, the page opens on it once. Text only: nothing here draws a word of its own.

import { realChannels } from './engine/real-channel.mjs';
import { createDrafts } from './card/card-model.mjs';
import { createPieceDrafts } from './card/piece-model.mjs';
import { mountHands } from './hands/hands-view.mjs';
import { FRIEND_FILE_RULES } from './card/file-rules.mjs';
import { isSafari, readForgetsTold, recordForgetsTold } from './hands/forgets.mjs';
import { readAgreed } from './hands/terms-agree.mjs';
import { forgetBrowser } from './key/forget.mjs';
import { openStore as openStoreDefault } from './key/store.mjs';
import { mineRows, startAnotherCard } from './list/list-model.mjs';
import { startList } from './list/page.mjs';
import { createTaskBook } from './task-book.mjs';
import { createTabTitle } from './tab-title.mjs';

/**
 * @param {object} o
 * @param {Element} o.root                   where the list and the table are drawn
 * @param {Window} o.win
 * @param {string} o.pageRelay
 * @param {string} [o.fileStore]             the build's file store origin (C38)
 * @param {() => Promise<object>} o.loadCore
 * @param {string} o.kind                    engine/kind.mjs `deviceKind`
 * @param {(opts: object) => object} o.connect makes the relay connection
 * @param {object} [o.locks]
 * @param {typeof openStoreDefault} [o.openStore]
 * @param {() => string} [o.newId]
 * @param {() => number} [o.now]
 * @param {(where: string, e: unknown) => void} [o.onDrop]
 * @param {typeof realChannels} [o.channels]  tests only: in place of real-channel.mjs
 * @param {typeof startList} [o.list]         tests only: in place of list/page.mjs (its clock and timers)
 * @param {string} [o.tabTitle]            tests only: in place of the open tab title (tab-title.mjs)
 * @param {typeof mountHands} [o.table]       tests only: in place of hands/hands-view.mjs
 * @returns {Promise<{status: string, stop: () => void}>}
 */
export async function startPage(o) {
  const doc = o.root.ownerDocument;
  const openStore = o.openStore ?? openStoreDefault;
  const newId = o.newId ?? (() => crypto.randomUUID());
  const listRoot = doc.createElement('div');
  const tableRoot = doc.createElement('div');
  tableRoot.hidden = true;
  o.root.replaceChildren(listRoot, tableRoot);

  /** @type {ReturnType<ReturnType<typeof realChannels>>|null} */
  let channel = null;
  let hands = null;
  let ownerName = null;
  let paused = false;
  let opening = false; // a row was pressed and its table is being made: a second press opens nothing
  let ended = false; // the list stopped its channel (Forget here or in another tab, the link ran out) or the page stopped
  const tabTitle = createTabTitle(doc, { title: o.tabTitle });
  const book = createTaskBook(); // the tasks, as the owner's computer last told it (a card started again has more than one)
  let list = null; // the list's handle, once it started
  let tasksKnown = false; // where the friend's cards are has been told once (this browser's copy at least)
  let ownerTold = false; // the owner's computer answered where they are (not only this browser's copy)
  let firstLook = false; // the page has looked once whether to open on a card (C39)

  // C39: if exactly one card is in the friend's hand when the link is opened, the page opens on that card. Looked at
  // once per page start, when both the list and where the cards are are known; never over a card already open.
  // This browser's own copy can be behind (a card came back while the page was closed): it may open the card, but
  // the look is only spent on it when it does; else the owner's answer has the look.
  const openOnOne = () => {
    if (firstLook || !tasksKnown || !list || hands || opening || ended) return;
    const st = list.state?.();
    if (!st?.list) return;
    const inHand = mineRows(st, { now: (o.now ?? Date.now)() }).filter((r) => r.side === 'friend');
    if (inHand.length !== 1 && !ownerTold) return;
    firstLook = true;
    if (inHand.length === 1) onOpen(inHand[0].card, inHand[0].id);
  };

  const open = (o.channels ?? realChannels)({
    loadCore: o.loadCore, openStore, locks: o.locks, pageRelay: o.pageRelay, fileStore: o.fileStore, kind: o.kind,
    connect: o.connect, now: o.now, onDrop: o.onDrop,
  });

  const hear = (msg) => {
    tabTitle.hear(msg);
    if (msg?.type === 'presence') {
      if (typeof msg.ownerName === 'string') ownerName = msg.ownerName;
      if ('paused' in msg) paused = msg.paused === true;
    }
    if (msg?.type === 'task' && msg.task) book.remember(msg.task);
    if (msg?.type === 'tasks') {
      tasksKnown = true;
      if (msg.local !== true) ownerTold = true;
      for (const t of msg.tasks ?? []) book.remember(t);
      if (hands) {
        // The table's own task: a card started again has an older and a newer one, and a fresh composer has none yet.
        const own = hands.view.task?.()?.id;
        const t = own ? book.task(own) : hands.fresh ? null : book.latestOf(hands.cardId);
        if (t) hands.view.update(t);
      }
    }
    hands?.view.receive(msg);
    // After the list took the same message (it subscribed after this), so its state is current. Another card may have
    // ended, gone out, or been withdrawn or offered again meanwhile: the open table offers "Start another card" again,
    // or stops, by the rows as they are now.
    if (msg?.type === 'task' || msg?.type === 'tasks' || msg?.type === 'cards') queueMicrotask(() => { if (!ended) hands?.view.refresh?.(); });
    if (msg?.type === 'tasks' || msg?.type === 'cards') queueMicrotask(openOnOne);
  };

  const close = () => {
    hands?.view.destroy();
    hands = null;
    tableRoot.replaceChildren();
    tableRoot.hidden = true;
    listRoot.hidden = false;
  };

  // What the friend typed on a card, and on a piece's "Ask for a change", for as long as the page runs: the same drafts
  // for every table this page opens, so "‹ All cards" and back keeps every word (card-model.mjs; #1791, Dee, 16 Dec).
  const drafts = createDrafts();
  const pieceDrafts = createPieceDrafts();

  // C39: on Safari, the first piece says once that Safari clears the page after a week (hands/forgets.mjs).
  const safari = isSafari(o.win?.navigator ?? {});
  let forgetsTold = !safari; // told on this page start, or not Safari: never again

  // Only a card the friend sees waiting ("Your cards" has its row) holds the button back; an old task they cannot see does not.
  const canStartAnother = () => {
    const rows = mineRows({ ...(list?.state?.() ?? {}), ownerName }, { now: (o.now ?? Date.now)() });
    return book.canStartAnother((t) => rows.some((r) => r.id === t.id));
  };

  // "Start another card": the same empty composer as the first card, "Something else" when the owner offers it, else
  // the same card, empty.
  function startAnother() {
    if (!hands || ended || !canStartAnother()) return; // checked again: a card may have gone out since the button was drawn
    const card = hands.card;
    const target = startAnotherCard({ ...(list?.state?.() ?? {}), ownerName }, card);
    close();
    drafts.clear(target.id);
    onOpen(target, null, true);
  }

  async function onOpen(card, taskId = null, fresh = false) {
    if (!channel || hands || opening || ended) return;
    opening = true;
    let store;
    let agreed;
    let tellForgets = false;
    try {
      store = await openStore().catch(() => null);
      agreed = store ? await readAgreed(store).catch(() => null) : null;
      if (!forgetsTold) tellForgets = !(await readForgetsTold(store));
    } finally {
      opening = false;
    }
    if (ended || hands) return;
    listRoot.hidden = true;
    tableRoot.hidden = false;
    const view = (o.table ?? mountHands)(tableRoot, {
      card, task: fresh ? null : (taskId ? book.task(taskId) : book.latestOf(card.id)) ?? null, ownerName, paused, agreed, store,
      send: (m) => channel?.send(m), newId, now: o.now ?? Date.now, onBack: close, drafts, pieceDrafts,
      fileRules: channel?.fileRules ?? o.fileRules ?? FRIEND_FILE_RULES,
      onStartAnother: startAnother, canStartAnother, composer: fresh,
      tellForgets: tellForgets && !forgetsTold,
      onForgetsTold: () => {
        forgetsTold = true;
        recordForgetsTold(store);
      },
    });
    hands = { cardId: card.id, card, fresh, view };
  }

  list = await (o.list ?? startList)({
    root: listRoot,
    win: o.win,
    pageRelay: o.pageRelay,
    openStore,
    now: o.now,
    openChannel: (args) => {
      channel = open(args);
      channel.subscribe(hear);
      // After a reload: where each card's task is.
      channel.send({ type: 'list_tasks' });
      // The list stops its channel when it ends (Forget in this tab or another, the link ran out): the table goes
      // too, so the list's own screen shows and nothing more is sent from a card.
      const real = channel;
      return {
        ...real,
        stop() {
          ended = true;
          close();
          tabTitle.stop();
          real.stop();
        },
      };
    },
    onOpen,
    onForget: () => (channel ? channel.forget(forgetBrowser) : forgetBrowser({ friendKey: null, owner: null, relay: null, locks: o.locks })),
  });
  openOnOne();
  return {
    status: list.status,
    stop() {
      ended = true;
      close();
      tabTitle.stop();
      list.stop();
    },
  };
}
