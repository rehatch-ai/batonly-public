// BATONLY-DEV-ONLY-STAND-IN: this file is a development and test tool. It must never be part of a
// released page or app (scripts/ci/check-stand-in-stays-out.sh fails the build if it is).
//
// Every message shape the stand-in speaks is in THIS file and nowhere else. When the written protocol
// lands (C5 invite rules, C65 the card), change the names, fields and checks here; the engine and the
// server only call the builders and `checkFriendMessage`.
//
// First version: follows Dee's pictures (C33 to C37), not the protocol. Nothing here is the protocol.

export const SHAPES_VERSION = 'pictures-1';

// What the friend's page sends to the owner's computer.
export const FRIEND = Object.freeze({
  HELLO: 'hello', // "I opened the link": answered with presence, and with the cards when it can
  LIST_TASKS: 'list_tasks', // "what do I have out?": answered with tasks
  PASS_CARD: 'pass_card', // the friend passes a card: {id, cardId, gaps, notes, text}; "Something else" is the card 'something-else' with its words in text
  ANSWER: 'answer', // an answer to the agent's question: {id, text}
  ASK_CHANGE: 'ask_change', // "Ask for a change": {id, note}; the piece comes back as the next version
  TAKE_BACK: 'take_back', // "Take it back": {id}
});

// What the owner's computer sends to the friend's page.
export const OWNER = Object.freeze({
  PRESENCE: 'presence', // {reachable, sharingOn, paused, ownerName}
  CARDS: 'cards', // {ownerName, cards, somethingElse}
  TASK: 'task', // a whole task, sent again after every change (see task())
  TASKS: 'tasks', // every task, in answer to list_tasks
  ERROR: 'error', // {replyTo, code}
});

// Whose hand the card is in. The page must never show a card in two hands.
export const HAND = Object.freeze({ FRIEND: 'friend', AGENT: 'agent', OWNER: 'owner' });

export const STATE = Object.freeze({
  WAITING: 'waiting', // passed, not delivered yet: hand friend, `reason` says why ("Still with you")
  AWAITING_OWNER: 'awaiting_owner', // the owner asked to see each task: hand owner
  WORKING: 'working', // hand agent
  QUESTION: 'question', // the agent asks: hand friend ("Back with you: one question")
  DONE: 'done', // hand friend, `versions` has the piece ("Back with you")
  NOT_DONE: 'not_done', // hand friend, `cause` says why ("Back with you: not done")
  TAKEN_BACK: 'taken_back', // hand friend, card front side up
});

// Why a card waits.
export const REASON = Object.freeze({
  OWNER_OFF: 'owner_off',
  SHARING_OFF: 'sharing_off',
  PAUSED: 'paused', // after a six-word check that did not pass
});

// Why a card came back not done. `code` only; the words are the page's (C36, C50).
export const CAUSE = Object.freeze({
  DECLINED: 'declined', // the owner said no; no words from the owner travel
  AGENT_STOPPED: 'agent_stopped', // sharing restarted or switched off, or the computer went off
  PAUSED: 'paused', // ended by the six-word pause
  LIMIT_TIME: 'limit_time',
  LIMIT_COST: 'limit_cost',
  AGENT_FAILED: 'agent_failed',
  // C36 follow-up (#1437): four causes with a slip of their own. The names are the real engine's (errors.md):
  APPROVAL_TIMEOUT: 'approval_timeout', // the owner did not answer a first pass within a day
  WAITED_TOO_LONG: 'waited_too_long', // never delivered: the relay's expired notice after 72 hours (the page's pass-wait.mjs)
  KEY_FAILED: 'friends_key_failed', // the owner's AI key no longer works (C16 part 4)
  ROUTE_UNSET: 'friends_route_unset', // the price list could not be read: refused before it started (C16)
  ROUTE_UNKNOWN: 'friends_route_unknown', // the price list or the zero-retention list could not be had (C16)
});

// C67 (#1468): how the real engine says each cause, for the page's channel (src/engine/wire.mjs `causeOf`). The
// engine's task `reason`, or its `code`, which wins: `friends_key_failed` and `friends_route_unset` today (C16);
// `limit_time` and `limit_cost` with C28 (#1429, not merged); `friends_route_unknown` as the issue names it (a log code
// of the connector today). The stand-in sends the cause code itself.
export const REAL_CAUSE = Object.freeze({
  [CAUSE.DECLINED]: { reason: 'approval_denied' },
  [CAUSE.AGENT_STOPPED]: { reason: 'sharing_paused' },
  [CAUSE.PAUSED]: { reason: 'peer_unverified' },
  [CAUSE.LIMIT_TIME]: { reason: 'cap_wall_clock', code: 'limit_time' },
  [CAUSE.LIMIT_COST]: { reason: 'cap_spend', code: 'limit_cost' },
  [CAUSE.AGENT_FAILED]: { reason: 'runtime_error' },
  [CAUSE.APPROVAL_TIMEOUT]: { reason: 'approval_timeout' },
  [CAUSE.WAITED_TOO_LONG]: { notice: 'expired' }, // the relay's notice for the pass; no task exists
  [CAUSE.KEY_FAILED]: { reason: 'runtime_error', code: 'friends_key_failed' },
  [CAUSE.ROUTE_UNSET]: { reason: 'runtime_error', code: 'friends_route_unset' },
  [CAUSE.ROUTE_UNKNOWN]: { reason: 'runtime_error', code: 'friends_route_unknown' },
});

export const ERROR_CODE = Object.freeze({
  BAD_MESSAGE: 'bad_message',
  UNKNOWN_CARD: 'unknown_card',
  UNKNOWN_TASK: 'unknown_task',
  DUPLICATE_TASK: 'duplicate_task',
  BAD_STATE: 'bad_state',
  GAP_EMPTY: 'gap_empty',
  NOT_JOINED: 'not_joined',
});

// ---------------------------------------------------------------- what the owner sends

export const presence = ({ reachable, sharingOn, paused, ownerName }) => ({
  type: OWNER.PRESENCE,
  reachable,
  sharingOn,
  paused,
  ownerName: ownerName ?? null,
});

// A card is a sentence with gaps. `sentence` is a list of parts: {text} or {gap, options, value}.
export const cards = ({ ownerName, cards: list, somethingElse }) => ({
  type: OWNER.CARDS,
  ownerName: ownerName ?? null,
  cards: list,
  somethingElse,
});

// `versions[n-1]` is Version n: {n, title, text, file?, tookSeconds, webPages, endedAt}.
export const task = (t) => ({
  type: OWNER.TASK,
  task: {
    id: t.id,
    cardId: t.cardId,
    hand: t.hand,
    state: t.state,
    reason: t.reason ?? null,
    cause: t.cause ?? null,
    question: t.question ?? null,
    versions: t.versions.map((v) => ({ ...v })),
    startedAt: t.startedAt ?? null,
    endedAt: t.endedAt ?? null,
  },
});

export const tasks = (list) => ({ type: OWNER.TASKS, tasks: list.map((t) => task(t).task) });

export const error = (replyTo, code) => ({ type: OWNER.ERROR, replyTo: replyTo ?? null, code });

// ---------------------------------------------------------------- what the friend sends

const isStr = (v) => typeof v === 'string';
const isId = (v) => isStr(v) && /^[A-Za-z0-9_-]{1,64}$/.test(v);

// Returns null when the message is well formed, else an error code.
export function checkFriendMessage(m) {
  if (!m || typeof m !== 'object' || Array.isArray(m) || !isStr(m.type)) return ERROR_CODE.BAD_MESSAGE;
  switch (m.type) {
    case FRIEND.HELLO:
    case FRIEND.LIST_TASKS:
      return null;
    case FRIEND.PASS_CARD: {
      if (!isId(m.id) || !isId(m.cardId)) return ERROR_CODE.BAD_MESSAGE;
      if (m.gaps !== undefined && (typeof m.gaps !== 'object' || m.gaps === null)) return ERROR_CODE.BAD_MESSAGE;
      if (m.notes !== undefined && !(Array.isArray(m.notes) && m.notes.every(isStr))) return ERROR_CODE.BAD_MESSAGE;
      if (m.text !== undefined && !isStr(m.text)) return ERROR_CODE.BAD_MESSAGE;
      return null;
    }
    case FRIEND.ANSWER:
      return isId(m.id) && isStr(m.text) ? null : ERROR_CODE.BAD_MESSAGE;
    case FRIEND.ASK_CHANGE:
      return isId(m.id) && isStr(m.note) ? null : ERROR_CODE.BAD_MESSAGE;
    case FRIEND.TAKE_BACK:
      return isId(m.id) ? null : ERROR_CODE.BAD_MESSAGE;
    default:
      return ERROR_CODE.BAD_MESSAGE;
  }
}
