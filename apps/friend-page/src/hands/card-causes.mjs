// #1452 (C51): the table from a documented task reason (errors.md, "Task reasons", and the friends' cards codes) to the
// slip a friend's card shows. The words are Dee's, exactly (batch 1 of 15 Dec); a code whose words are not given yet
// would hold an empty `OPEN_` constant, show nothing (the card says it can't tell why and offers "Copy details"), and
// fail `test/card-causes.test.mjs`.
//
// Each code is exactly one of:
//   { as }      worded already: it shows the slip of that page cause (the ones strings.mjs holds);
//   { notCard } never reaches a friend's card, with the reason;
//   { cause, button } its own sentence, and the card's button: 'again' ("Pass it again"), 'change' (the card comes back
//               front side up with its own Pass button and no "Pass it again", as the cost limit does) or 'none'.
// A sentence is written with `{Who}` / `{who}` (the owner, or "your friend") and `{Agent}` / `{agent}` (the owner's
// agent, or "your friend's agent"; capitalised at the start of a sentence or not), as strings.mjs writes them, and
// `copy: true` adds "Copy details"; `still: true` keeps the card under "Still with you". An empty `cause` is an OPEN_ constant: nothing is shown and the test fails.

import { displayName } from '../list/owner-name.mjs';
import { inApp, pausedBySixWords } from '../place.mjs';

const NONE = '';

/** The button under the unknown-cause slip (Dee, 15 Dec: after the press it reads "Copied" for two seconds). */
export const COPY_DETAILS = 'Copy details';
export const COPIED = 'Copied';
export const COPIED_MS = 2000;

const S_NOT_LENT_LINK = "{Agent} isn't lent to you any more. Ask {who} for a new link if you need it.";
const S_NOT_LENT = "{Agent} isn't lent to you any more. Ask {who} if you still need it.";
const S_NO_CARD = "{Agent} doesn't offer this card any more. Pick another card from the list.";
const S_NOT_READY = "{Agent} wasn't ready for a moment. Pass the card again.";
const S_BROWSER_NEW_LINK = "{Agent} can't take cards from this browser any more. Ask {who} for a new link.";
// In the app only (C53, Dee, 16 Dec): a pause that a six-word check lifts.
const S_SIX_WORDS_FIRST = "{Who} needs a six-word check with you first. Start one with {who} next to you or on a call, then pass the card again.";

/** Every documented code that can end a friend's card, by code. Sorted by code. */
export const CARD_CAUSES = Object.freeze({
  "agent_not_shared": Object.freeze({ cause: S_NOT_LENT, button: "none" }),
  "approval_denied": Object.freeze({ as: "declined" }), // the owner declined (existing slip "declined")
  "approval_timeout": Object.freeze({ as: "approval_timeout" }), // existing slip: not done in a day
  "awaiting_provider_approval": Object.freeze({ notCard: "not a failure: the 'has it' moment" }),
  "awaiting_requester_input": Object.freeze({ notCard: "not a failure: the question moment" }),
  "canceled_by_provider": Object.freeze({ as: "agent_stopped" }), // existing slip: stopped before it finished (the owner pressed Stop on this task)
  "canceled_by_requester": Object.freeze({ notCard: "the friend's own 'Take it back'" }),
  "cap_spend": Object.freeze({ as: "limit_cost" }), // existing slip: more work than allowed, ask for something smaller
  "cap_turns": Object.freeze({ as: "limit_cost" }), // Dee, batch 1: the cost-limit slip, word for word
  "cap_wall_clock": Object.freeze({ as: "limit_time" }), // existing slip: the 60-minute limit
  "caps_exceed_grant": Object.freeze({ notCard: "the page asks for no caps of its own" }),
  "caps_missing": Object.freeze({ notCard: "Mode 2 only (the requester's own key); a friend's card is Mode 1 on the owner's key" }),
  "card_file_not_allowed": Object.freeze({ cause: "{Agent} doesn't take a file with this card any more. Take the file off and pass it again.", button: "change" }),
  "card_gaps": Object.freeze({ cause: "{Who} changed this card after you opened it. Reload the page and fill it in again.", button: "none" }),
  "card_gone": Object.freeze({ cause: "The piece this change was for isn't kept any more. Start the card again from the list.", button: "none" }),
  "card_needed": Object.freeze({ cause: "This page is out of date. Reload it, then pass the card again.", button: "none" }),
  // The number is not on the wire (the connector rejects with the reason only; the requester's app adds it from the grant),
  // and the same reason comes from the connector-wide and per-device limits: Dee's sentence has none (16 Dec). The card
  // stays under "Still with you", with "Pass it again" and no "Copy details".
  "concurrency_limit": Object.freeze({ cause: "{Agent} has all the cards it can take right now. Pass this one again in a little while.", button: "again", still: true }),
  "connector_fault": Object.freeze({ cause: "{Agent} couldn't take this card. Pass it again.", button: "again" }),
  "context_busy_timeout": Object.freeze({ cause: "This card waited behind another of your cards and never started. Pass it again.", button: "again" }),
  "credential_missing": Object.freeze({ notCard: "Mode 2 only (the requester's own key)" }),
  "friends_key_failed": Object.freeze({ as: "friends_key_failed" }), // existing slip (C16)
  "friends_model_without_zero_retention": Object.freeze({ notCard: "the owner's log only; the card ends with friends_route_unset" }),
  "friends_models_refused": Object.freeze({ notCard: "the owner's log only; the card ends with friends_route_unset" }),
  "friends_route_unknown": Object.freeze({ as: "friends_route_unknown" }), // existing slip (C16)
  "friends_route_unset": Object.freeze({ as: "friends_route_unset" }), // existing slip (C16)
  "grant_expired": Object.freeze({ cause: S_NOT_LENT, button: "none" }),
  "grant_outdated": Object.freeze({ cause: "{Who} changed how the agent is lent while this card was on its way. Pass it again.", button: "again" }),
  "grant_revoked": Object.freeze({ cause: S_NOT_LENT, button: "none" }),
  "grant_unknown": Object.freeze({ cause: S_NOT_LENT_LINK, button: "none" }),
  "input_hidden_text": Object.freeze({ cause: "Some text on this card holds characters you can't see, and {agent} doesn't take them. Type that text in again, then pass the card.", button: "change" }),
  "input_timeout": Object.freeze({ cause: "{Agent} asked a question and got no answer in time. Pass the card again.", button: "again" }),
  "input_too_large": Object.freeze({ cause: "This card holds more than {agent} can take. Shorten it or take a file off, and pass it again.", button: "change" }),
  "interrupted": Object.freeze({ as: "agent_stopped" }), // existing slip: stopped before it finished (Dee, 13 Dec: restart, switched off, computer went off)
  "key_expired": Object.freeze({ notCard: "the requester's own OpenRouter key; a friend has none" }),
  "key_limit": Object.freeze({ notCard: "the requester's own OpenRouter key; a friend has none" }),
  "key_revoked": Object.freeze({ notCard: "the requester's own OpenRouter key; a friend has none" }),
  "mode3_mismatch": Object.freeze({ notCard: "Mode 3 runs only between a person's own devices; a friend's card is never Mode 3" }),
  "mode3_needs_own_device": Object.freeze({ notCard: "Mode 3 runs only between a person's own devices; a friend's card is never Mode 3" }),
  "mode3_not_own_device": Object.freeze({ notCard: "Mode 3 runs only between a person's own devices; a friend's card is never Mode 3" }),
  "mode_not_allowed": Object.freeze({ cause: S_NOT_LENT, button: "none" }),
  "not_resubmittable": Object.freeze({ cause: "This card can't be passed again as it is. Start it again from the list.", button: "none" }),
  "peer_key_rotated": Object.freeze({ cause: S_BROWSER_NEW_LINK, button: "none" }),
  "peer_key_unusable": Object.freeze({ cause: "{Agent} can't send anything back to this browser. Ask {who} to remove you and send a new link.", button: "none" }),
  "peer_unpaired": Object.freeze({ cause: S_NOT_LENT_LINK, button: "none" }),
  "peer_unverified": Object.freeze({ cause: S_BROWSER_NEW_LINK, button: "none" }),
  "plain_chat_denied": Object.freeze({ notCard: "a friend's card always names its skill; the page offers no plain chat" }),
  "plain_chat_not_allowed": Object.freeze({ notCard: "a friend's card always names its skill; the page offers no plain chat" }),
  "provider_key_rotated": Object.freeze({ as: "agent_stopped" }), // existing slip: stopped before it finished (the owner's connector restarted for a key change)
  "provider_rotating": Object.freeze({ cause: S_NOT_READY, button: "again" }),
  "reply_check_unavailable": Object.freeze({ notCard: "dormant: B never sends it (the reply check was cut on 2026-12-01)" }),
  "reply_withheld": Object.freeze({ notCard: "dormant: B never sends it (the reply check was cut on 2026-12-01)" }),
  "request_refused": Object.freeze({ cause: "{Agent} didn't take this card, and the page can't tell why.", button: "again", copy: true }),
  "runtime_error": Object.freeze({ as: "agent_failed" }), // existing slip: the agent couldn't finish this card
  "runtime_not_ready": Object.freeze({ cause: S_NOT_READY, button: "again" }),
  "runtime_rate_limited": Object.freeze({ cause: "{Agent} has too much to do right now. Pass the card again later.", button: "again" }),
  "runtime_response_too_large": Object.freeze({ cause: "The piece was too large to come back. Ask for something shorter and pass it again.", button: "change" }),
  "runtime_unavailable": Object.freeze({ cause: "{Agent} can't work right now. Try again later.", button: "again" }),
  "sandbox_unavailable": Object.freeze({ notCard: "Mode 3 only; a friend's card is never Mode 3" }),
  "send_abandoned": Object.freeze({ notCard: "a queued Mode 3 request only" }),
  "sharing_paused": Object.freeze({ cause: "{Agent} is off right now. Pass the card again later.", button: "again" }),
  "sign_in_required": Object.freeze({ as: "agent_failed" }), // existing slip: the agent couldn't finish this card
  "skill_denied": Object.freeze({ cause: S_NO_CARD, button: "none" }),
  "skill_unknown": Object.freeze({ cause: S_NO_CARD, button: "none" }),
  "starter_unavailable": Object.freeze({ notCard: "starter tasks are between app users; the friend's page has none" }),
  "starter_used_up": Object.freeze({ notCard: "starter tasks are between app users; the friend's page has none" }),
  "task_id_too_long": Object.freeze({ notCard: "only a task stored by an earlier build of the owner's app" }),
  "undelivered": Object.freeze({ cause: "This card never reached {agent}. Pass it again.", button: "again" }),
  "upstream_budget": Object.freeze({ notCard: "the requester's own OpenRouter key; a friend has none" }),
});

const own = (table, code) => (typeof code === 'string' && Object.hasOwn(table, code) ? table[code] : null);

/** The page cause a documented code shows as: its `as` slip's cause, else the code itself. */
export function pageCause(code, table = CARD_CAUSES) {
  const e = own(table, code);
  return e && 'as' in e ? e.as : code;
}

/** The button of a code with its own sentence: 'again', 'change' or 'none'; null for any other code. */
export function buttonOf(code, table = CARD_CAUSES) {
  const e = own(table, code);
  return e && 'cause' in e ? e.button : null;
}

/**
 * The sentence of a code that has its own, with the owner's name as `handsWords` writes it, or null while it is OPEN or
 * a number it needs is not known (the slip then says it can't tell why, and offers "Copy details").
 * @param {string|null|undefined} code
 * @param {string|null|undefined} ownerName
 */
export function ownCauseSlip(code, ownerName, table = CARD_CAUSES) {
  const e = own(table, code);
  if (!e || !('cause' in e) || typeof e.cause !== 'string' || e.cause.trim() === '') return null;
  const owner = displayName(ownerName);
  // In the app (C53, Dee, 16 Dec): "this computer" for "this browser"; a pause a six-word check lifts has its own.
  let cause = e.cause;
  if (inApp()) {
    cause = code === 'peer_unverified' && pausedBySixWords() ? S_SIX_WORDS_FIRST : cause.replace('this browser', 'this computer');
  }
  const forms = {
    who: owner ?? 'your friend',
    Who: owner ?? 'Your friend',
    agent: owner ? `${owner}'s agent` : "your friend's agent",
    Agent: owner ? `${owner}'s agent` : "Your friend's agent",
  };
  // One pass, so a name that holds "{who}" is never expanded again.
  return cause.replace(/\{(who|Who|agent|Agent)\}/g, (_, k) => forms[k]);
}

/** Whether the card with this code offers "Copy details" next to its own sentence. */
export function copiesDetails(code, table = CARD_CAUSES) {
  const e = own(table, code);
  return !!(e && 'cause' in e && e.copy === true);
}


/** Whether the card with this code stays under "Still with you" (it is the friend's, waiting) rather than coming back not done. */
export function staysWithYou(code, table = CARD_CAUSES) {
  const e = own(table, code);
  return !!(e && 'cause' in e && e.still === true);
}
