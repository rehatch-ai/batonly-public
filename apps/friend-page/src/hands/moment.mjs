// Whose hand a card is in: the six moments (C36, #1437), as plain data. Pure: no DOM, no clock, no store. The view
// (hands-view.mjs) only turns what `moment()` returns into elements.
//
// The cause codes with a slip of their own: declined, agent_stopped, paused, limit_time, limit_cost, agent_failed (the
// stand-in's, C66), approval_timeout (errors.md, a first pass the owner did not answer within a day), waited_too_long
// (the page's own word from pass-wait.mjs: the relay's expired notice, 72 hours), friends_key_failed (the owner's AI
// key, C16) and friends_route_unset / friends_route_unknown (the price list not read, C16; no "Pass it again"). Any
// other code gets the unknown-cause slip. C67 maps the real engine's reasons, params.code and notices onto these.
//
// The task is the owner stand-in's shape (C66, `task`): {id, cardId, hand, state, reason, cause: {code}, question,
// versions}. C67 maps the real engine's task states onto it. The holder is the engine's own word (`hand`): the page
// never works out a second one, so a card is never shown in two hands.
//
//   working          "Sam's agent has it"            the agent's glove holds it, small at the top
//   awaiting_owner   "Sam has it"                    the owner's glove holds it (only with "Ask me before each task")
//   waiting          "Still with you"                passed, not there yet: the agent is off, or the friend is paused
//   question         "Back with you: one question"   "Sam's agent asks", a place to answer, "Pass it back"
//   done             "Back with you"                 turned over: the piece, "Done in 3 minutes."
//   not_done         "Back with you: not done"       the cause on a pale red slip, and one way forward
//   taken_back       the card in the friend's hand again, front side up, as it was
//
// A stopped card (C50) comes back in the friend's hand, front side up with its slip, and the friend can change the card
// and pass it again with its own button. A declined card (C36) and the cost limit ("Ask for something smaller and pass
// it again") do the same under the heading "Back with you: not done" (Dee, design record 3.3, 16 Dec 2026). Any other
// cause offers "Pass it again", which passes the same words again; not while the friend is paused (the card could not
// go). "Take it back" reads "Don't send it" in "Still with you", where the card is drawn in the friend's own hand.

import { SIDES } from '../glove/glove-model.mjs';
import { buttonOf, copiesDetails, ownCauseSlip, pageCause, staysWithYou } from './card-causes.mjs';
import { handsWords } from './strings.mjs';

export const MOMENT = Object.freeze({
  AGENT_HAS_IT: 'agent_has_it',
  OWNER_HAS_IT: 'owner_has_it',
  STILL_WITH_YOU: 'still_with_you',
  BACK_QUESTION: 'back_question',
  BACK_DONE: 'back_done',
  BACK_NOT_DONE: 'back_not_done',
  IN_HAND: 'in_hand', // not passed, taken back or stopped: the friend's own card again
});

const HAND_OF_STATE = Object.freeze({
  waiting: 'friend',
  awaiting_owner: 'owner',
  working: 'agent',
  question: 'friend',
  done: 'friend',
  not_done: 'friend',
  taken_back: 'friend',
});

/** The engine's word on who holds the card: its `hand`, or for a task without one, its state's. Null: not a task. */
export function holderOf(task) {
  if (!task || typeof task !== 'object') return null;
  if (SIDES.includes(task.hand)) return task.hand;
  return HAND_OF_STATE[task.state] ?? null;
}

/** The friend's card is back in the friend's hand to change and pass again, with its own Pass button. */
const FRONT_UP_CAUSES = new Set(['agent_stopped']);
/** Not done, and the way forward is to change the card's words first (Dee: "Ask for something smaller and pass it
 *  again"): the card is the friend's again, under the not-done heading, with no "Pass it again". A declined card is
 *  one of these too (Dee, design record 3.3, 16 Dec 2026: "nothing special about it"): "Back with you: not done", the
 *  card front side up with the friend's words, "<name> declined." on the pale red slip and nothing else on it, and the
 *  card's own Pass button, usable at once. */
const CHANGE_FIRST_CAUSES = new Set(['limit_cost', 'declined']);
/** Passing again would fail the same way while it lasts: no "Pass it again" (#1437, the price list not read). */
const NO_PASS_AGAIN_CAUSES = new Set(['friends_route_unset', 'friends_route_unknown']);

/** What "Copy details" copies: the code only, as the owner's app copies it (letters, digits, `_`, `.`, `,`; at most 60). Never a path, a name or the engine's own text. */
export function detailsOf(code) {
  const safe = typeof code === 'string' ? code.replace(/[^a-z0-9_.,]/gi, '').slice(0, 60) : '';
  return `Batonly stopped at: ${safe === '' ? 'unknown' : safe}`;
}

/** The causes with a slip of their own (causeSlip below); any other code gets the unknown-cause slip. */
const KNOWN_CAUSES = new Set(['declined', 'agent_stopped', 'paused', 'limit_time', 'limit_cost', 'approval_timeout', 'waited_too_long', 'friends_key_failed', 'friends_route_unset', 'friends_route_unknown', 'agent_failed']);

/**
 * A pass the owner's computer refused (C41; Dee, 15 Dec): the slip the card-causes table (C51) has for the cause, the
 * same sentence a not-done card with that cause shows (a refusal has no "Copy details"), else "... didn't take this
 * card, and the page can't tell why." A code the table words itself, a code it maps to a slip the page already has, or
 * a page cause the page words itself (such as `paused`); any other code, one that never reaches a card, and one that
 * Dee has not worded yet (an empty entry), say it can't tell why.
 * @param {string|null} code
 * @param {ReturnType<typeof handsWords>} w
 * @param {string|null} [ownerName]
 */
export function refusalSlip(code, w, ownerName = null) {
  const own = ownCauseSlip(code, ownerName);
  if (own !== null) return own;
  const cause = pageCause(code);
  return KNOWN_CAUSES.has(cause) ? causeSlip(cause, w) : w.notTaken;
}

/** The slip of a page cause with words of its own, or null. */
function causeSlip(code, w) {
  switch (code) {
    case 'declined': return w.declined;
    case 'agent_stopped': return w.stopped;
    case 'paused': return w.paused;
    case 'limit_time': return w.limitTime;
    case 'limit_cost': return w.limitCost;
    case 'approval_timeout': return w.notInTime;
    case 'waited_too_long': return w.offThreeDays;
    case 'friends_key_failed': return w.keyFailed;
    case 'friends_route_unset':
    case 'friends_route_unknown': return w.priceListUnread;
    case 'agent_failed': return w.agentFailed;
    default: return null;
  }
}

/**
 * @param {object|null} task  the card's latest task, or null for a card not passed yet
 * @param {{ownerName?: string|null, paused?: boolean, pieceTitle?: string|null, refused?: {code?: string|null}|null, noAnswer?: boolean, passSettled?: boolean}} [ctx]
 *   `paused`: the friend is paused after a six-word check (presence, kept across a reload).
 *   `refused`: the last pass of this card was refused (`error` with its `replyTo`): the card is in the friend's hand
 *   with the cause on the pale red slip (C41; Dee, 15 Dec).
 *   `noAnswer`: the last pass of this card got no answer in time (C53, the owner's app only): the card is in the
 *   friend's hand with the slip and "Pass it again".
 *   `passSettled`: the short pass wait is over, so a `passWaiting` task shows the off state it stood for.
 */
export function moment(task, ctx = {}) {
  let m = momentOf(task, ctx);
  // The "Back with you: not done" moment with a finished version shows the last finished piece under its slip; the
  // label is also what the announcer adds after the slip (announce.mjs).
  if (m.kind === MOMENT.BACK_NOT_DONE && Array.isArray(task?.versions) && task.versions.length > 0) {
    m = { ...m, lastFinishedPiece: handsWords(ctx.ownerName).lastFinishedPiece };
  }
  // "Start another card" (Dee, 21 Dec): on every card that has ended (done, declined, not finished), never while a card
  // waits (the engine's `waiting` and the "Still with you" of a limit that holds are not ended).
  // A declined pass the owner's computer refused is the same ended card, with no task ("<owner> declined.").
  const ended = ((task?.state === 'done' || task?.state === 'not_done') && m.kind !== MOMENT.STILL_WITH_YOU) || (!task && m.kind === MOMENT.BACK_NOT_DONE);
  return { ...m, startAnother: ended };
}

/** Whether this task is a card that has ended (the rule of `startAnother`): done, or not done and not "Still with you". */
export const hasEnded = (task) => moment(task).startAnother === true;

function momentOf(task, { ownerName = null, paused = false, pieceTitle = null, refused = null, noAnswer = false, passSettled = false } = {}) {
  const w = handsWords(ownerName);
  const base = {
    kind: MOMENT.IN_HAND,
    holder: 'friend',
    other: 'agent', // the far glove of the table: the owner's while the owner holds the card
    face: 'f',
    heading: '',
    line: '',
    off: false, // the agent's glove is grey
    slip: null, // {text, tone: 'red'|'ask'}
    editable: true, // the card's own words and its Pass button (C34) can be used
    takeBack: false,
    takeBackLabel: w.takeBack,
    passAgain: false,
    question: null, // the agent's question, as text
    piece: false,
  };
  const holder = holderOf(task);
  // A pass from the owner's app that got no answer in time (C53; Dee, 17 Dec): back in the friend's hand with the
  // slip and "Pass it again" (the same card), nothing else.
  if (!task && noAnswer) return { ...base, slip: { text: w.notAnswered, tone: 'red' }, editable: false, passAgain: !paused };
  if (!task && refused) {
    const slip = { text: refusalSlip(refused.code ?? null, w, ownerName), tone: 'red' };
    if (staysWithYou(refused.code)) return { ...base, heading: w.stillWithYou, slip };
    // Declined is a not-done card like any other (Dee, 3.3), however the page learns it.
    if (pageCause(refused.code ?? null) === 'declined') return { ...base, kind: MOMENT.BACK_NOT_DONE, heading: w.headingNotDone, slip };
    return { ...base, slip };
  }
  if (!task || holder === null) return base;
  const m = { ...base, holder, editable: false };

  switch (task.state) {
    case 'working':
      return { ...m, kind: MOMENT.AGENT_HAS_IT, heading: w.agentHasIt, line: w.closeThisPage(pieceTitle), takeBack: true };
    case 'awaiting_owner':
      return { ...m, kind: MOMENT.OWNER_HAS_IT, other: 'owner', heading: w.ownerHasIt, line: w.startsWhenYes, takeBack: true };
    case 'waiting': {
      // A first pass still on its way to the owner's computer (`passWaiting`) is not an off agent yet: it is drawn as
      // the card on its way, with no words, until the wait settles (hands-view) or the card's answer comes.
      if (task.passWaiting === true && !passSettled) return { ...base, holder: 'agent', editable: false, takeBack: true, takeBackLabel: w.dontSend };
      const byPause = task.reason === 'paused';
      // The card has been passed and waits for the agent: it can still be taken back (task-lifecycle: cancel works in
      // every waiting state), but not a change queued after a done version (`queuedChange`: nothing can take it back
      // while the owner's computer is off). The agent's glove is grey in all three cases, as drawn (#1437).
      return { ...m, kind: MOMENT.STILL_WITH_YOU, heading: w.stillWithYou, line: byPause ? w.paused : w.agentOff, off: true, takeBack: task.queuedChange !== true, takeBackLabel: w.dontSend };
    }
    case 'question':
      return { ...m, kind: MOMENT.BACK_QUESTION, heading: w.headingQuestion, slip: { text: w.agentAsks, tone: 'ask' }, question: typeof task.question === 'string' ? task.question : '' };
    case 'done':
      return { ...m, kind: MOMENT.BACK_DONE, face: 'b', heading: w.backWithYou, piece: true };
    case 'not_done': {
      const raw = task.cause?.code ?? null;
      const code = pageCause(raw); // a documented task reason that has a slip already shows as that page cause (C51)
      const own = ownCauseSlip(raw, ownerName);
      const known = own ?? causeSlip(code, w);
      // A cause nobody has words for says so and offers "Copy details" (C51): the code, cleaned, and nothing else.
      const slip = known === null
        ? { text: w.unknownCause, tone: 'red', details: detailsOf(raw) }
        : own !== null && copiesDetails(raw) ? { text: known, tone: 'red', details: detailsOf(raw) } : { text: known, tone: 'red' };
      if (FRONT_UP_CAUSES.has(code)) return { ...m, kind: MOMENT.IN_HAND, slip, editable: true };
      if (CHANGE_FIRST_CAUSES.has(code)) return { ...m, kind: MOMENT.BACK_NOT_DONE, heading: w.headingNotDone, slip, editable: true };
      // Dee's own sentences name the button: 'change' (the card is the friend's again, no "Pass it again"), 'none', or 'again'.
      const button = own !== null ? buttonOf(raw) : null;
      // Dee's concurrency_limit: the card is still the friend's, under "Still with you", with "Pass it again".
      if (own !== null && staysWithYou(raw)) return { ...m, kind: MOMENT.STILL_WITH_YOU, heading: w.stillWithYou, slip, passAgain: !paused };
      if (button === 'change') return { ...m, kind: MOMENT.BACK_NOT_DONE, heading: w.headingNotDone, slip, editable: true };
      if (button === 'none') return { ...m, kind: MOMENT.BACK_NOT_DONE, heading: w.headingNotDone, slip, passAgain: false };
      // A card the pause ended says so on its slip; "Pass it again" is not offered while the pause holds.
      return { ...m, kind: MOMENT.BACK_NOT_DONE, heading: w.headingNotDone, slip, passAgain: !paused && !NO_PASS_AGAIN_CAUSES.has(code) };
    }
    case 'taken_back':
      return { ...base };
    default:
      return { ...m, kind: MOMENT.IN_HAND, editable: false };
  }
}
