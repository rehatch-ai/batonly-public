// "Use a friend's agent" (C53, #1454): the friend's page's list and card table for one owner, mounted in the app.
// As the page's own start (friend-page/src/shell.mjs `startPage`) without what only a browser has: no link in the
// address bar, no browser store, no "Forget this browser". The app's own words (`place.mjs`, Dee 16 Dec) are on.
// Text only: every word is drawn by the page's modules, as text.

import { createDrafts } from "../../../friend-page/src/card/card-model.mjs";
import { createPieceDrafts } from "../../../friend-page/src/card/piece-model.mjs";
import { mountHands } from "../../../friend-page/src/hands/hands-view.mjs";
import { hasEnded } from "../../../friend-page/src/hands/moment.mjs";
import { readAgreed, restoreAgreed, TERMS_RECORD } from "../../../friend-page/src/hands/terms-agree.mjs";
import { createTaskBook } from "../../../friend-page/src/task-book.mjs";
import { createListState, mineRows, screen, startAnotherCard, step } from "../../../friend-page/src/list/list-model.mjs";
import { mountList } from "../../../friend-page/src/list/list-view.mjs";
import { setPlace } from "../../../friend-page/src/place.mjs";
import { TERMS_PATH } from "../../../friend-page/src/list/settings.mjs";
import "../../../friend-page/src/list/list.css";
import "../../../friend-page/src/hands/hands.css";
import "../../../friend-page/src/card/card.css";
import "../../../friend-page/src/glove/glove.css";
import { NO_ANSWER_MS } from "./onePass";
import { api } from "./api";
import { FRIEND_TERMS_AGREED, kept as keptDefault, type KeptStorage } from "./kept";
import { newPageId } from "./pageId";
import { notePassFailed, PASS_NOTES } from "./passNote";

/** The page's channel shape (`openFriendChannel`). */
export interface PageChannel {
  send(msg: Record<string, unknown>): void;
  subscribe(l: (msg: Record<string, unknown>) => void): () => void;
  stop(): void;
}

/**
 * The page's store as the card table uses it for the terms' date (`terms-agree.mjs`): one record, kept by the app
 * (`kept.ts`, `FRIEND_TERMS_AGREED`). Nothing else is kept.
 */
export function termsStore(kept: KeptStorage = keptDefault) {
  return {
    async get(key: string) {
      if (key !== TERMS_RECORD) return undefined;
      const v = kept.getItem(FRIEND_TERMS_AGREED);
      return v ? { date: v } : undefined;
    },
    async put(records: Record<string, unknown>) {
      if (!(TERMS_RECORD in records)) return;
      const r = records[TERMS_RECORD] as { date?: unknown } | undefined;
      if (r && typeof r.date === "string") kept.setItem(FRIEND_TERMS_AGREED, r.date);
      // A refused first pass puts back "never agreed" (`restoreAgreed` with no date): the record goes (C53).
      else if (r === undefined) kept.removeItem(FRIEND_TERMS_AGREED);
    },
  };
}

const MINUTE_MS = 60_000;

/**
 * Mount the list (and, on a row, the card table) for one owner into `root`.
 * @returns `stop()`, which takes it all down (the channel too)
 */
export function mountFriendPage(
  root: HTMLElement,
  {
    ownerName,
    sixWordPair,
    channel,
    store = termsStore(),
    now = Date.now,
    newId = newPageId,
    passFailed = notePassFailed,
  }: {
    ownerName: string | null;
    sixWordPair: boolean;
    channel: PageChannel;
    store?: ReturnType<typeof termsStore>;
    now?: () => number;
    newId?: () => string;
    /** A press of "Pass to your friend's agent" that failed in the page: its code goes to app.log. */
    passFailed?: (code: string) => void;
  },
) {
  setPlace("app", { sixWordPair });
  const doc = root.ownerDocument;
  const listRoot = doc.createElement("div");
  const tableRoot = doc.createElement("div");
  tableRoot.hidden = true;
  root.replaceChildren(listRoot, tableRoot);

  let state = createListState({ ownerName });
  let stopped = false;
  let hands: {
    cardId: string;
    card: { id: string };
    fresh: boolean;
    view: {
      receive(m: unknown): void;
      update(t: unknown): void;
      destroy(): void;
      task(): { id?: string } | null;
      refresh(): void;
      waiting(): { msg: Record<string, unknown>; noAnswer: boolean; agreedBefore: string | null } | null;
    };
  } | null = null;
  // C53: a pass still waiting for the app's answer when its card was closed, by card ID, given to the card's next table
  // so it opens waiting (or with its no-answer slip) and a press there sends the same ID, never a second card.
  // A pass refused while its card is closed stays as `{refused: code}`, so the card opens with the refused slip; the
  // terms date the pass wrote is put back at once to the one from before it (`agreedBefore`), as an open table does.
  type Held =
    | { msg: Record<string, unknown>; noAnswer: boolean; agreedBefore: string | null }
    | { refused: string | null; agreedBefore: string | null };
  const held = new Map<string, Held>();
  const answered = (id: unknown, refused?: string | null) => {
    for (const [cardId, w] of held) {
      if (!("msg" in w) || w.msg.id !== id) continue;
      if (refused === undefined) {
        held.delete(cardId);
        continue;
      }
      held.set(cardId, { refused, agreedBefore: w.agreedBefore });
      void restoreAgreed(store, w.agreedBefore);
    }
  };
  let opening = false;
  let paused = false;
  // The tasks as the owner's computer last told it: by task ID, and the newest of each card (a card started again has
  // more than one; task-book.mjs).
  const book = createTaskBook();
  // What the friend typed on a card and on a piece's "Ask for a change", for as long as this list runs: the same drafts
  // for every table opened, as the page's shell does (shell.mjs), so a card reopened from "All cards" shows what was
  // asked, a card back not done too (C53, Tess, 17 Dec: the box was empty).
  const drafts = createDrafts();
  const pieceDrafts = createPieceDrafts();

  const view = mountList(listRoot, {
    onOpen: (card: object, taskId?: string) => void onOpen(card as { id: string }, taskId ?? null),
  });
  // The page's "Terms" links name its own path: in the app they open Batonly's terms in the system browser.
  const onClick = (e: MouseEvent) => {
    const a = (e.target as Element | null)?.closest?.("a");
    if (a && a.getAttribute("href") === TERMS_PATH) {
      e.preventDefault();
      void api.openBetaTerms().catch(() => {});
    }
  };
  root.addEventListener("click", onClick, true);

  // A press of "Pass to your friend's agent" (a click, Space or Enter) that dies in the page is not silent (C53,
  // #1454; Tess, Mac, 17 Dec: nothing happened and app.log had no line): one line per press, the first cause only.
  // The press is followed from its click (heard in capture on the page's root, before the button's own handler) until
  // a 0 ms timer after it: an ID that could not be made, an error that reached the window meanwhile (from the press, or
  // from anything else that ran in that time), or a press that sent no card and marked no gap empty. The channel tells
  // its own failures of the same pass (`friendChannel.ts`), so one press may write a page line and a channel line.
  const win = doc.defaultView;
  let press: { told: boolean; sent: boolean } | null = null;
  const tell = (code: string) => {
    if (!press || press.told) return;
    press.told = true;
    passFailed(code);
  };
  const makeId = () => {
    try {
      return newId();
    } catch (e) {
      tell(PASS_NOTES.idFailed);
      throw e;
    }
  };
  const onPress = (e: MouseEvent) => {
    if (!(e.target as Element | null)?.closest?.(".pass")) return;
    const p = { told: false, sent: false };
    press = p;
    setTimeout(() => {
      if (press === p) press = null;
      if (stopped || p.told || p.sent) return;
      // An empty gap (or empty own words) is said on the card itself (card-view.mjs `focusKey = 'first-empty'`).
      if (tableRoot.querySelector('.gap[aria-invalid="true"], .own-words[aria-invalid="true"]')) return;
      press = p;
      tell(PASS_NOTES.notSent);
      press = null;
    }, 0);
  };
  const onError = () => tell(PASS_NOTES.pageError);
  root.addEventListener("click", onPress, true);
  win?.addEventListener("error", onError);
  const draw = () => {
    if (!stopped) view.draw(screen(state, { now: now() }), state.ownerName);
  };

  // "Your cards" says "12 minutes ago" (C39): drawn again each minute while it has a row.
  const timer = setInterval(() => {
    if (mineRows(state, { now: now() }).length > 0) draw();
  }, MINUTE_MS);

  function close() {
    const w = hands?.view.waiting() ?? null;
    if (hands && w) held.set(hands.cardId, w);
    hands?.view.destroy();
    hands = null;
    tableRoot.replaceChildren();
    tableRoot.hidden = true;
    listRoot.hidden = false;
  }

  // Only a card the friend sees waiting ("Your cards" has its row) holds "Start another card" back.
  const canStartAnother = (): boolean => {
    const rows = mineRows(state, { now: now() }) as Array<{ id: string }>;
    return book.canStartAnother((t) => rows.some((r) => r.id === t.id));
  };

  // "Start another card" (Dee, 21 Dec): the same empty composer as the first card; offered only while no card waits.
  function startAnother() {
    if (!hands || stopped || !canStartAnother()) return; // checked again: a card may have gone out since it was drawn
    const target = startAnotherCard(state, hands.card);
    close();
    drafts.clear(target.id);
    void onOpen(target, null, true);
  }

  async function onOpen(card: { id: string }, taskId: string | null = null, fresh = false) {
    if (hands || opening || stopped) return;
    opening = true;
    let agreed: string | null = null;
    try {
      agreed = await readAgreed(store);
    } finally {
      opening = false;
    }
    if (stopped || hands) return;
    listRoot.hidden = true;
    tableRoot.hidden = false;
    const v = mountHands(tableRoot, {
      noAnswerAfterMs: NO_ANSWER_MS, // C53: a pass the app does not answer goes back to the friend (onePass.ts)
      waiting: fresh ? null : (held.get(card.id) ?? null),
      card,
      // a held pass is newer than any task; a row opens its own task; a fresh composer has none
      task: fresh || held.has(card.id) ? null : ((taskId ? book.task(taskId) : book.latestOf(card.id)) ?? null),
      ownerName: state.ownerName,
      paused,
      agreed,
      store,
      send: (m: Record<string, unknown>) => {
        if (m.type === "pass_card" && press) press.sent = true;
        channel.send(m);
      },
      newId: makeId,
      now,
      drafts,
      pieceDrafts,
      onBack: close,
      onSave: (file: { name: string; text: string }) => api.savePiece({ name: file.name, text: file.text }),
      tellForgets: false,
      onStartAnother: startAnother,
      canStartAnother,
      composer: fresh,
      // a pass refused while this card was closed: it had ended before the retry, so its button stays
      endedBefore: ((): boolean => {
        return !fresh && held.has(card.id) && hasEnded(taskId ? book.task(taskId) : book.latestOf(card.id));
      })(),
    });
    if (!fresh) held.delete(card.id);
    hands = { cardId: card.id, card, fresh, view: v };
  }

  const unsubscribe = channel.subscribe((msg) => {
    if (stopped) return;
    state = step(state, msg); // first: "Start another card" reads the rows from it when the open table is refreshed below
    if (msg.type === "presence" && "paused" in msg) paused = msg.paused === true;
    if (msg.type === "task" && msg.task) {
      const t = msg.task as Record<string, unknown>;
      book.remember(t);
      answered(t.id);
    }
    if (msg.type === "error") answered(msg.replyTo, typeof msg.code === "string" ? msg.code : null);
    if (msg.type === "tasks") {
      for (const t of (msg.tasks as Array<Record<string, unknown>>) ?? []) {
        book.remember(t);
        answered(t.id);
      }
      if (hands) {
        // The table's own task (a card started again has an older and a newer one); a fresh composer has none yet.
        const own = hands.view.task()?.id;
        const t = own ? book.task(own) : hands.fresh ? null : book.latestOf(hands.cardId);
        if (t) hands.view.update(t);
      }
    }
    hands?.view.receive(msg);
    if (msg.type === "task" || msg.type === "tasks" || msg.type === "cards") hands?.view.refresh();
    draw();
  });
  channel.send({ type: "hello" });
  channel.send({ type: "list_tasks" });
  draw();

  return {
    stop() {
      if (stopped) return;
      stopped = true;
      clearInterval(timer);
      root.removeEventListener("click", onClick, true);
      root.removeEventListener("click", onPress, true);
      win?.removeEventListener("error", onError);
      unsubscribe();
      close();
      channel.stop();
      setPlace("page");
    },
  };
}
