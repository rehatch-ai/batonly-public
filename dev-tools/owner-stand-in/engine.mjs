// BATONLY-DEV-ONLY-STAND-IN: development and test tool; never part of a released page or app.
//
// The stand-in for the owner's computer: a small state machine that answers the friend's page the way
// the owner's computer will. It knows no network. `send()` takes what the page sends; what comes back goes
// to every `subscribe()`r. The server (server.mjs) and the tests both drive it through these two calls.
// The `control` object holds the owner-side levers (computer off, sharing off, approve, advance...).
// Message shapes live in messages.mjs only.

import { CARDS, SOMETHING_ELSE, cardById, makePiece } from './fixtures.mjs';
import * as M from './messages.mjs';
import { CAUSE, ERROR_CODE, FRIEND, HAND, REASON, STATE } from './messages.mjs';

/**
 * @param {object} [opts]
 * @param {string|null} [opts.ownerName]  "Sam"; null shows the page's "your friend" wording
 * @param {number|null} [opts.stepMs]     delay before the agent's next step; null = manual (call control.advance)
 * @param {boolean} [opts.somethingElse]  offer "Something else"
 * @param {() => number} [opts.now]       clock, ms
 */
export function createStandIn(opts = {}) {
  const o = { ownerName: 'Sam', stepMs: 1500, somethingElse: true, now: Date.now, ...opts };
  const s = {
    ownerName: o.ownerName,
    computerOn: true,
    sharingOn: true,
    paused: false,
    askEachTask: false,
    // What the agent does with the next task it takes: 'done' | 'question' | 'fail'.
    scenario: 'done',
    failCause: CAUSE.AGENT_FAILED,
    pieceKind: 'short', // 'short' | 'long' | 'file'
    joined: false,
    stepMs: o.stepMs,
    somethingElse: o.somethingElse,
  };
  /** @type {Map<string, any>} */
  const tasks = new Map();
  const timers = new Map();
  const subscribers = new Set();

  const emit = (msg) => subscribers.forEach((fn) => fn(structuredClone(msg)));
  const reachable = () => s.computerOn && s.sharingOn;
  const emitTask = (t) => emit(M.task(t));

  function emitPresence() {
    emit(M.presence({ reachable: s.computerOn, sharingOn: s.sharingOn, paused: s.paused, ownerName: s.ownerName }));
  }
  function emitCards() {
    emit(M.cards({ ownerName: s.ownerName, cards: structuredClone(CARDS), somethingElse: s.somethingElse }));
  }
  // The page can read the list only while the agent can be reached (picture 2, fact 7).
  function emitJoin() {
    emitPresence();
    if (reachable()) emitCards();
  }

  function schedule(id, fn) {
    clearTimer(id);
    if (s.stepMs === null) return;
    timers.set(id, setTimeout(() => { timers.delete(id); fn(); }, s.stepMs));
  }
  function clearTimer(id) {
    clearTimeout(timers.get(id));
    timers.delete(id);
  }

  function setState(t, state, fields = {}) {
    Object.assign(t, { state, reason: null, cause: null, question: null }, fields);
    t.hand = { waiting: HAND.FRIEND, awaiting_owner: HAND.OWNER, working: HAND.AGENT }[state] ?? HAND.FRIEND;
    emitTask(t);
  }

  function finish(t, state, fields, at = o.now()) {
    clearTimer(t.id);
    t.endedAt = at;
    setState(t, state, fields);
  }

  function startWork(t) {
    t.startedAt = o.now();
    setState(t, STATE.WORKING);
    schedule(t.id, () => advance(t.id));
  }

  // The agent's next step on a working task.
  function advance(id) {
    const t = tasks.get(id);
    if (!t || t.state !== STATE.WORKING) return false;
    if (t.deliverNext) {
      // After an answer, or a change asked for: the next piece.
      return deliver(t);
    }
    if (s.scenario === 'question' && !t.asked) {
      t.asked = true;
      setState(t, STATE.QUESTION, { question: 'Which dates are you thinking of?' });
      return true;
    }
    if (s.scenario === 'fail') {
      finish(t, STATE.NOT_DONE, { cause: { code: s.failCause } });
      return true;
    }
    return deliver(t);
  }

  function deliver(t) {
    const card = cardById(t.cardId);
    const n = t.versions.length + 1;
    const at = o.now();
    t.versions.push({
      ...makePiece({ kind: s.pieceKind, card, version: n, note: t.lastNote }),
      endedAt: new Date(at).toISOString(),
    });
    t.deliverNext = false;
    finish(t, STATE.DONE, {}, at);
    return true;
  }

  // A passed card is delivered when it can be: it goes to the agent, or to the owner first.
  function admit(t) {
    if (s.askEachTask) {
      setState(t, STATE.AWAITING_OWNER);
    } else {
      startWork(t);
    }
  }

  function waitingReason() {
    if (s.paused) return REASON.PAUSED;
    if (!s.computerOn) return REASON.OWNER_OFF;
    if (!s.sharingOn) return REASON.SHARING_OFF;
    return null;
  }

  // Tasks that waited go over by themselves when the agent is back (the relay keeps them up to 14 days).
  function releaseWaiting() {
    for (const t of tasks.values()) {
      if (t.state === STATE.WAITING && !waitingReason()) admit(t);
    }
  }

  // ---------------------------------------------------------------- what the page sends

  function send(msg) {
    const bad = M.checkFriendMessage(msg);
    if (bad) return emit(M.error(msg?.id ?? null, bad));
    if (msg.type === FRIEND.HELLO) {
      s.joined = true;
      return emitJoin();
    }
    if (!s.joined) return emit(M.error(msg.id ?? null, ERROR_CODE.NOT_JOINED));
    switch (msg.type) {
      case FRIEND.LIST_TASKS:
        return emit(M.tasks([...tasks.values()]));
      case FRIEND.PASS_CARD:
        return passCard(msg);
      case FRIEND.ANSWER:
      case FRIEND.ASK_CHANGE:
      case FRIEND.TAKE_BACK: {
        const t = tasks.get(msg.id);
        if (!t) return emit(M.error(msg.id, ERROR_CODE.UNKNOWN_TASK));
        if (msg.type === FRIEND.ANSWER) return answer(t, msg);
        if (msg.type === FRIEND.ASK_CHANGE) return askChange(t, msg);
        return takeBack(t, msg);
      }
    }
  }

  function passCard(msg) {
    const card = cardById(msg.cardId);
    if (!card || (card === SOMETHING_ELSE && !s.somethingElse)) return emit(M.error(msg.id, ERROR_CODE.UNKNOWN_CARD));
    if (tasks.has(msg.id)) return emit(M.error(msg.id, ERROR_CODE.DUPLICATE_TASK));
    // A gap left empty is the page's to catch; if it gets here anyway, say so.
    const gaps = card.sentence?.filter((p) => p.gap) ?? [];
    if (gaps.some((g) => !(msg.gaps?.[g.gap] ?? g.value))) return emit(M.error(msg.id, ERROR_CODE.GAP_EMPTY));
    const t = { id: msg.id, cardId: card.id, hand: HAND.FRIEND, state: STATE.WAITING, versions: [] };
    tasks.set(t.id, t);
    const why = waitingReason();
    if (why) setState(t, STATE.WAITING, { reason: why });
    else admit(t);
  }

  function answer(t, msg) {
    if (t.state !== STATE.QUESTION) return emit(M.error(msg.id, ERROR_CODE.BAD_STATE));
    t.deliverNext = true;
    startWork(t);
  }

  function askChange(t, msg) {
    if (t.state !== STATE.DONE && !(t.state === STATE.NOT_DONE && t.versions.length > 0)) {
      return emit(M.error(msg.id, ERROR_CODE.BAD_STATE));
    }
    t.lastNote = msg.note;
    t.deliverNext = true; // the next step delivers the next version, with no question
    t.endedAt = null;
    // Ask for a change goes the same road as a new card: waiting, the owner, or the agent.
    const why = waitingReason();
    if (why) setState(t, STATE.WAITING, { reason: why });
    else admit(t);
  }

  function takeBack(t, msg) {
    if (t.state === STATE.DONE || t.state === STATE.NOT_DONE || t.state === STATE.TAKEN_BACK) {
      return emit(M.error(msg.id, ERROR_CODE.BAD_STATE));
    }
    finish(t, STATE.TAKEN_BACK);
  }

  // ---------------------------------------------------------------- the owner's side

  const endWorking = (cause) => {
    for (const t of tasks.values()) {
      if (t.state === STATE.WORKING) finish(t, STATE.NOT_DONE, { cause: { code: cause } });
      // A card the owner had not answered yet is not the agent's; it goes back with the same slip.
      else if (t.state === STATE.AWAITING_OWNER) finish(t, STATE.NOT_DONE, { cause: { code: cause } });
    }
  };

  const control = {
    state: () => ({ ...s, tasks: [...tasks.values()].map((t) => M.task(t).task) }),
    setOwnerName(name) { s.ownerName = name; if (s.joined) emitJoin(); },
    setComputerOn(on) {
      if (s.computerOn === on) return;
      s.computerOn = on;
      if (!on) endWorking(CAUSE.AGENT_STOPPED);
      if (s.joined) emitJoin();
      if (on) releaseWaiting();
      else for (const t of tasks.values()) if (t.state === STATE.WAITING) setState(t, STATE.WAITING, { reason: waitingReason() });
    },
    setSharingOn(on) {
      if (s.sharingOn === on) return;
      s.sharingOn = on;
      if (!on) endWorking(CAUSE.AGENT_STOPPED);
      if (s.joined) emitJoin();
      if (on) releaseWaiting();
      else for (const t of tasks.values()) if (t.state === STATE.WAITING) setState(t, STATE.WAITING, { reason: waitingReason() });
    },
    // Paused after a six-word check that did not pass (C36, C49). Cards the agent had are ended.
    setPaused(on) {
      if (s.paused === on) return;
      s.paused = on;
      if (on) endWorking(CAUSE.PAUSED);
      if (s.joined) emitPresence();
      if (!on) releaseWaiting();
      else for (const t of tasks.values()) if (t.state === STATE.WAITING) setState(t, STATE.WAITING, { reason: REASON.PAUSED });
    },
    setAskEachTask(on) { s.askEachTask = on; },
    setScenario(name, failCause) {
      if (!['done', 'question', 'fail'].includes(name)) throw new Error(`unknown scenario: ${name}`);
      s.scenario = name;
      if (failCause) s.failCause = failCause;
    },
    setPieceKind(kind) {
      if (!['short', 'long', 'file'].includes(kind)) throw new Error(`unknown piece kind: ${kind}`);
      s.pieceKind = kind;
    },
    setSomethingElse(on) { s.somethingElse = on; if (s.joined && reachable()) emitCards(); },
    setStepMs(ms) { s.stepMs = ms; },
    approve(id) {
      const t = tasks.get(id);
      if (!t || t.state !== STATE.AWAITING_OWNER) return false;
      startWork(t);
      return true;
    },
    // "No" carries no words for the friend (C36): only the code.
    decline(id) {
      const t = tasks.get(id);
      if (!t || t.state !== STATE.AWAITING_OWNER) return false;
      finish(t, STATE.NOT_DONE, { cause: { code: CAUSE.DECLINED } });
      return true;
    },
    // End an open card with any cause code (C36's slips: approval_timeout on a card the owner holds, waited_too_long on
    // one still waiting, friends_key_failed, friends_route_unset). Only a card not ended yet.
    endWith(id, code) {
      const t = tasks.get(id);
      if (!t || ![STATE.WAITING, STATE.AWAITING_OWNER, STATE.WORKING].includes(t.state)) return false;
      finish(t, STATE.NOT_DONE, { cause: { code } });
      return true;
    },
    advance,
    // Run every working task to its next step.
    advanceAll() { [...tasks.keys()].forEach(advance); },
    reset() {
      timers.forEach((_, id) => clearTimer(id));
      tasks.clear();
    },
    close() { control.reset(); subscribers.clear(); },
  };

  return {
    send,
    subscribe(fn) { subscribers.add(fn); return () => subscribers.delete(fn); },
    control,
  };
}

// Which of the six moments (C36) a task is in, plus the two a card can come back with. For tests and the
// control panel; the page works its own out from `hand`, `state`, `reason` and `cause`.
export function momentOf(t) {
  switch (t.state) {
    case STATE.WORKING: return 'agent_has_it';
    case STATE.AWAITING_OWNER: return 'owner_has_it';
    case STATE.WAITING: return 'still_with_you';
    case STATE.QUESTION: return 'back_one_question';
    case STATE.DONE: return 'back_done';
    case STATE.NOT_DONE: return 'back_not_done';
    case STATE.TAKEN_BACK: return 'taken_back';
    default: return 'unknown';
  }
}
