// What the list of cards shows (C33, #1434), as plain data: the view only turns it into elements. Pure: no DOM, no
// clock, no store. The controller (page.mjs) feeds it what the owner's computer sends and what its timers see.
//
// The owner's messages here are the stand-in's shapes (C66, `presence` and `cards`): the real ones (`invite.accept`,
// `card.update`) are joined in C67, which maps them onto these two.
//
// Screens:
// - `sentence` `connecting` (C96, #1811): nothing has come back yet, so the page is joining (or the owner's computer
//   answered and the cards are on their way): one line in the list's place, no button. The cards replace it by
//   themselves. `JOINING_OFF_AFTER_MS` later it becomes the agent-is-off sentence, which says the page keeps trying.
// - `sentence`: a title and a sentence (C39; either may be missing) and nothing else: the agent is off and there is
//   no list to show (N5), the link is for the app only, or an ending of the link or of the friend's access
//   (link-endings.mjs), which the owner's channel reports as `refused {code}`. The owner's agent lent to someone else
//   (C17, `invite.decline {agent_busy}`; the stand-in's `agent_busy` event too) stops the wait but keeps the link: it is
//   not used up, and opening it again asks again (N3).
//   What came from the owner's computer cannot be read or checked (#861: a code of owner-channel.mjs, or no list
//   CARDS_LATE_MS after the owner's computer answered): Dee's sentence and the button "Try again".
// - `list`: the owner's agent, its cards, "Something else" when on, and the bottom line. With neither a card nor
//   "Something else" (the owner lends nothing on this link, #861), `nothingLine` takes the place of the question and
//   the rows. While the agent is off, one
//   line at the top says so, and the dot is grey; the dot is never grey without that line (Dee, 15 Dec). While the
//   friend is paused after a six-word check, one line at the top says so (C36, Dee, 13 Dec): `pausedLine`.
//
// `paused` comes with the owner's `presence` (C36): the page keeps it with the list (`list-kept`), so a reload shows
// the line from the last result it saw until a new presence says otherwise.

import { BACK_KEPT_MS } from '../engine/settings.mjs';
import { holderOf } from '../hands/moment.mjs';
import { handsWords } from '../hands/strings.mjs';
import { agoText, sinceText } from './when.mjs';
import { linkEnding } from './link-endings.mjs';
import { cleanName, listWords } from './strings.mjs';

/** @typedef {{id: string, title: string, card: object}} Row */

export const SOMETHING_ELSE_ID = 'something-else';

/** The codes of the owner's side the page ends on (C39). `invite.app_only` and `link.bad` are the page's own. */
const ENDS_ON = new Set([
  'invite.agent_busy', 'invite.bad_accept', 'invite.link_expired', 'invite.link_used', 'invite.link_withdrawn',
  'invite.removed', 'invite.replaced', 'invite.used_up',
]);
/** The ones that end a friend who is in: removed (or the access taken back), or pushed out by a second device. */
export const ENDS_WHEN_IN = new Set(['invite.removed', 'invite.replaced']);

/**
 * @param {{ownerName?: string|null, kept?: {cards: object[], somethingElse: boolean} | null, ending?: string|null}} [start]
 *   `kept`: the list as the page last received it (a friend already in); `ending`: a code the page already knows
 *   ends it (`invite.link_expired`, `invite.app_only`, `link.bad`: a link the page cannot read, `no_link`, or one the
 *   owner's side gave before, such as `invite.removed`).
 */
export function createListState({ ownerName = null, kept = null, ending = null, badLink = false } = {}) {
  return {
    // A link the page could not read was opened in a browser that holds a list (#1791): the list shows, with a line.
    badLink: badLink === true && Boolean(kept),
    ownerName: cleanName(ownerName),
    agentOn: null, // null: nothing has come back yet
    nothingCameBack: false, // OFF_AFTER_MS passed with no answer
    list: kept ? normaliseList(kept) : null,
    in: Boolean(kept), // the owner's computer let this device in (a list came, now or before)
    ending,
    paused: kept?.paused === true, // the last six-word check this page saw did not pass (C36)
    mine: {}, // task ID -> the task, as the owner's channel last told it (C39, "Your cards")
    unreadable: null, // why no list can be drawn from what came (#861): a code of owner-channel.mjs, or `cards_late`
  };
}

/** Only well-formed rows: an ID and a title, both strings. The title is the only thing of a card the list shows. */
export function normaliseList(msg) {
  const cards = Array.isArray(msg?.cards) ? msg.cards : [];
  const seen = new Set();
  const rows = [];
  for (const c of cards) {
    if (!c || typeof c !== 'object') continue;
    if (typeof c.id !== 'string' || c.id === '' || c.id === SOMETHING_ELSE_ID || seen.has(c.id)) continue;
    const title = typeof c.title === 'string' ? c.title.trim() : '';
    if (title === '') continue; // never an ID in its place
    seen.add(c.id);
    rows.push(c);
  }
  // `grantEnded`: the access ran out or was taken back (owner-channel.mjs): nothing is offered, and it is not that the
  // owner lends nothing yet (#861).
  return { cards: rows, somethingElse: msg?.somethingElse === true, grantEnded: msg?.grantEnded === true };
}

/**
 * One step. Events: the owner's `presence`, `cards` and `refused {code}`; `agent_busy` (the owner's agent is lent to someone else, C17);
 * `nothing_came_back` (OFF_AFTER_MS, or JOINING_OFF_AFTER_MS for a joining page, passed); `unreadable {code}` (what came cannot be read, #861); `cards_late`
 * (CARDS_LATE_MS passed after the owner's computer answered, with no list);
 * `link_expired` (the link's `expires_at` passed by the page's clock while it waited).
 * @returns the new state (the old one is not changed)
 */
export function step(state, ev) {
  const s = { ...state };
  switch (ev?.type) {
    case 'presence':
      s.agentOn = ev.reachable === true && ev.sharingOn === true;
      if ('ownerName' in ev) s.ownerName = cleanName(ev.ownerName);
      if ('paused' in ev) s.paused = ev.paused === true;
      return s;
    case 'cards':
      if (s.ending) return s; // an ended link stays ended: a late list does not bring it back
      s.list = normaliseList(ev);
      s.unreadable = null;
      s.in = true;
      // The owner's computer sent it, so it can be reached now; a later presence says otherwise if it is not.
      if (s.agentOn === null) s.agentOn = true;
      if ('ownerName' in ev) s.ownerName = cleanName(ev.ownerName);
      return s;
    case 'task':
      // Where a card the friend passed is (C39). Kept by task: a card passed again does not hide an earlier piece.
      if (ev.task && typeof ev.task.id === 'string' && typeof ev.task.cardId === 'string') s.mine = { ...s.mine, [ev.task.id]: ev.task };
      return s;
    case 'tasks': {
      const mine = {};
      for (const t of Array.isArray(ev.tasks) ? ev.tasks : []) if (t && typeof t.id === 'string' && typeof t.cardId === 'string') mine[t.id] = t;
      s.mine = mine;
      return s;
    }
    case 'unreadable':
      // What came cannot be read (#861). A list already drawn stays: the friend keeps what was readable before.
      if (!s.list && typeof ev.code === 'string') s.unreadable = ev.code;
      return s;
    case 'cards_late':
      // The owner's computer answered and no list came within CARDS_LATE_MS (#861).
      if (!s.list && s.agentOn === true && !s.unreadable) s.unreadable = 'cards_late';
      return s;
    case 'nothing_came_back':
      s.nothingCameBack = true;
      return s;
    case 'agent_busy':
      // C17: only a page still waiting to get in; a friend already in is not refused.
      if (!s.in && !s.ending) s.ending = 'invite.agent_busy';
      return s;
    case 'refused':
      // How the owner's side ended it (owner-channel.mjs `refused {code}`, C39). A friend already in ends only when
      // removed (or the access taken back) or pushed out by a second device; the join's answers end a page still
      // waiting. A code the page has no screen for changes nothing.
      if (s.ending || !ENDS_ON.has(ev.code)) return s;
      if (s.in && !ENDS_WHEN_IN.has(ev.code)) return s;
      s.ending = ev.code;
      return s;
    case 'link_expired':
      // Only a page still waiting to get in stops: a friend who is in does not need the link any more.
      if (!s.in) s.ending = 'invite.link_expired';
      return s;
    default:
      return s;
  }
}

/** Whether the agent counts as off: the owner said so, or nothing came back in time. Null while unknown. */
export function agentOff(state) {
  if (state.agentOn !== null) return !state.agentOn;
  return state.nothingCameBack ? true : null;
}

/**
 * The "Your cards" rows (C39; Dee, 15 Dec): one for each card with the agent, with the owner, or in the friend's hand
 * (not one taken back: that is the friend's own card again), newest first. A card back in the friend's hand stays for
 * BACK_KEPT_MS (30 days). A row's card is the list's own, so pressing it opens the card as a row of the list would; a
 * card the list no longer offers has no row.
 * @param {object} state
 * @param {{now?: number, h24?: boolean}} [clock]
 */
export function mineRows(state, { now = Date.now(), h24 } = {}) {
  const w = listWords(state.ownerName);
  const offered = new Map((state.list?.cards ?? []).map((c) => [c.id, c]));
  if (state.list?.somethingElse) offered.set(SOMETHING_ELSE_ID, { id: SOMETHING_ELSE_ID, title: w.somethingElse });
  const rows = [];
  for (const t of Object.values(state.mine ?? {})) {
    const card = offered.get(t.cardId);
    if (!card) continue;
    const side = holderOf(t);
    const at = Date.parse(t.since ?? '');
    let where = null;
    if (side === 'agent') where = join(w.withAgent, sinceText(t.since, now, { h24 }));
    else if (side === 'owner') where = join(w.withOwner, sinceText(t.since, now, { h24 }));
    else if (side === 'friend') {
      const heading = { waiting: w.stillWithYou, question: w.backQuestion, done: w.backWithYou, not_done: w.backNotDone }[t.state];
      if (!heading) continue; // taken back, or a state the page does not know
      if (t.state !== 'waiting') {
        if (Number.isFinite(at) && now - at > BACK_KEPT_MS) continue;
        where = join(heading, agoText(t.since, now));
      } else where = heading;
    }
    if (!where) continue;
    rows.push({ id: t.id, cardId: t.cardId, title: card.title.trim(), where, side, state: t.state, at: Number.isFinite(at) ? at : Infinity, card });
  }
  rows.sort((a, b) => b.at - a.at);
  // One row a card: its newest task that still has a row (a pass taken back leaves the one before it showing). "Something
  // else" is the card "Start another card" opens, and each one the friend started is a card of its own: every one keeps
  // its row whatever its last step was, until it was taken back or its 30 days are over; a newer one does not hide it.
  const seen = new Set();
  return rows.filter((r) => {
    if (r.cardId === SOMETHING_ELSE_ID) return true;
    const again = seen.has(r.cardId);
    seen.add(r.cardId);
    return !again;
  }).map(({ at, ...r }) => r);
}

/**
 * The card "Start another card" opens (Dee, 21 Dec): the same empty composer as the first card, "Something else" when the
 * owner offers it on this link, else the card the friend was on, emptied.
 */
export function startAnotherCard(state, card) {
  if (state?.list?.somethingElse !== true) return card;
  return { id: SOMETHING_ELSE_ID, title: listWords(state.ownerName).somethingElse };
}

const join = (a, b) => (b ? `${a} · ${b}` : a);

/** What to draw. `clock`: the page's time and the browser's clock form, for the "Your cards" times. */
/** The line over a kept list when the link opened could not be read: `link.bad`'s title and sentence, then Dee's. */
function badLinkLine() {
  const e = linkEnding('link.bad', null);
  return [e.title ? `${e.title}.` : '', e.text ?? '', listWords(null).cardsStillHere].filter((t) => t !== '').join(' ');
}

export function screen(state, clock = {}) {
  const w = listWords(state.ownerName);
  if (state.ending === 'invite.app_only') return { kind: 'sentence', code: state.ending, text: w.appOnly };
  // The others (C51, C39): a title and a sentence, or one of them, and a button where Dee gave one.
  const ended = linkEnding(state.ending, state.ownerName);
  if (ended) return { kind: 'sentence', code: state.ending, ...ended };
  const off = agentOff(state);
  if (!state.list) {
    if (off === true) return { kind: 'sentence', code: 'agent_off', text: w.offNoCards };
    // What came cannot be read (#861; Dee, 16 Dec): one sentence and "Try again", never a blank page.
    if (state.unreadable) return { kind: 'sentence', code: 'unreadable', text: w.cantRead, tryAgain: w.tryAgain };
    return { kind: 'sentence', code: 'connecting', text: w.connecting };
  }
  /** @type {Row[]} */
  const rows = state.list.cards.map((c) => ({ id: c.id, title: c.title.trim(), card: c }));
  if (state.list.somethingElse) {
    rows.push({ id: SOMETHING_ELSE_ID, title: w.somethingElse, card: { id: SOMETHING_ELSE_ID, title: w.somethingElse } });
  }
  const mine = mineRows(state, clock);
  // Nothing lent on this link (#861): no card and no "Something else". In the list's place, Dee's two sentences,
  // never an empty list under a question. A skill switched on later does not reach a friend already in (Sam, 16 Dec):
  // the friend needs a new link, made after the switch.
  const nothing = rows.length === 0 && !state.list.grantEnded;
  return {
    kind: 'list',
    agentName: w.agentName,
    // "Your cards" (C39): shown with at least one row, and then the question over the cards to pick changes.
    yourCards: mine.length ? w.yourCards : '',
    mine,
    piecesLine: mine.some((r) => r.state === 'done') ? w.piecesLine : '',
    // null: no dot yet (unknown); 'on': green; 'off': grey, and only together with `offLine`.
    dot: off === null ? null : off ? 'off' : 'on',
    offLine: off === true ? w.offTop : '',
    // One line at the top of the list while the friend is paused; when a new check matches, it goes and nothing is said.
    pausedLine: state.paused ? handsWords(state.ownerName).paused : '',
    // A cut-off link in a browser that holds cards (#1791; Dee, 16 Dec): the link's own ending, then "Your cards are
    // still here.", above the list until the page is left (it is not kept).
    badLinkLine: state.badLink ? badLinkLine() : '',
    question: nothing ? '' : mine.length ? w.questionMore : w.question,
    nothingLine: nothing ? `${w.offersNothing} ${w.askNewLink}` : '',
    rows,
    bottomLine: w.bottomLine,
    terms: w.terms,
  };
}
