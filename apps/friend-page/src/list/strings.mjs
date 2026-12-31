// The words of the link and the list of cards (C33, #1434). One place, so Dee's words are changed here and nowhere
// else. Every sentence below is quoted from the issue (Dee, 13 Dec; C17's, #1418) or, for the app-only link, from the design note
// part one, N7, and invite.md § Receiving on the friend's side. Nothing is invented.
//
// The owner's name is data: it goes into textContent, never into markup. Where it is missing, "Sam" becomes "your
// friend" and "Sam's agent" becomes "your friend's agent" (capitalised at the start of a sentence), in every line.
//
// The green or grey dot by the agent's name has no words (Dee, 15 Dec): it is hidden from screen readers, and the line
// "Sam's agent is off right now." says the state. The dot is never grey without that line on the same screen.

import { displayName } from './owner-name.mjs';

/** OPEN: nothing. Dee gave the last words of this file on 15 Dec (C39, #1440). */
export const OPEN_WORDS = Object.freeze([]);

/**
 * A Forget whose wipe did not finish at a page start (C32: `{forgotten: false}`; Dee, 15 Dec, in #1440): the sentence,
 * the one button, and in grey under it the other way out. After "Finish removing" works, the page shows C32's
 * `FORGOTTEN` ("Your cards are gone from this browser. You can close this page."). The names keep their `OPEN_` prefix
 * because the issue and the test packs (C56 F19) name them so; neither may ship empty (list-model.test.mjs).
 */
export const OPEN_FORGET_UNFINISHED = "Your cards aren't fully gone from this browser yet. The removal was stopped before it finished.";
export const OPEN_FORGET_TRY_AGAIN = 'Finish removing';
export const FORGET_CLEAR_SITE_DATA = "If that doesn't work, clear this site's data in your browser's settings.";

/** The owner's name as the page may show it: a non-empty string after trimming, else null ("your friend"). */
export function cleanName(name) {
  if (typeof name !== 'string') return null;
  const t = name.trim();
  return t === '' ? null : t;
}

/** @param {string|null|undefined} ownerName */
export function listWords(ownerName) {
  const owner = displayName(ownerName); // shortened for display only (owner-name.mjs)
  const who = owner ?? 'your friend'; // inside a sentence
  const Agent = owner ? `${owner}'s agent` : "Your friend's agent"; // a heading, or the start of a sentence
  const Who = owner ?? 'Your friend';
  return Object.freeze({
    agentName: Agent,
    question: 'What can it do for you?',
    somethingElse: 'Something else',
    taskLine: `Pick one. ${Agent} does it on ${owner ? `${owner}'s computer` : "your friend's computer"}, and the result comes back here. ${Who} and the AI company the agent uses can see what you send.`,
    bottomLine: '',
    terms: 'Terms',
    // "Your cards" at the top of the list (C39, #1440; Dee, 15 Dec; picture 7). A row: the holder's glove, the card's
    // name, and where it is, its parts joined by " · " (the time from when.mjs).
    yourCards: 'Your cards',
    questionMore: 'What else can it do for you?',
    piecesLine: 'Pieces stay here for 30 days. Save one to keep it longer.', // Sam, 12 Dec: "A · Stay for 30 days"
    withAgent: owner ? `With ${owner}'s agent` : "With your friend's agent",
    withOwner: `With ${who}`,
    stillWithYou: 'Still with you', // nothing after it: the card says why when it is opened
    backWithYou: 'Back with you',
    backQuestion: 'Back with you: one question',
    backNotDone: 'Back with you: not done',
    // N5 (Dee, 13 Dec): one sentence whether the computer is off or only sharing is; never "Sam's computer is off".
    offWaiting: `${Agent} is off right now. The cards show here when it is back on.`,
    offTop: `${Agent} is off right now.`,
    // A friend with no cards yet (C96, #1811; Dee, 17 Dec): the page keeps trying by itself until the link runs out.
    offNoCards: `${Agent} is off right now. This page keeps trying, so you can leave it open.`,
    // While the page is joining: nothing has come back from the owner's computer yet, which may be making its copy.
    connecting: `Connecting to ${owner ? `${owner}'s` : "your friend's"} agent. This usually takes less than a minute. Then you can ask it for something, and the result comes back to this page.`,
    appOnly: `This link only works in the Batonly app. Ask ${who} how to get it.`,
    // C17 (Dee, 13 Dec): the owner's agent serves one friend at a time and someone else holds it. The link is not used
    // up: opened again later, it asks again.
    lent: `${Agent} is lent to someone else right now. ${Who} has a notice about it. Open this link again later.`,
    // The owner lends nothing on this link (#861; Dee, 16 Dec): in the list's place, no button. A skill switched on
    // later does not reach a friend already in (Sam, 16 Dec), so the friend asks for both, in this order: a new link
    // made before anything is switched on would be empty again.
    offersNothing: `${Agent} offers nothing on this link.`,
    askNewLink: `Ask ${who} to switch something on and send you a new link.`,
    // The page cannot read or check what the owner's agent sent (#861; Dee, 16 Dec): an older Batonly on the owner's
    // computer is one cause, not the only one, and the page cannot tell for certain, hence "may".
    cantRead: `This page can't read what ${owner ? `${owner}'s agent` : "your friend's agent"} sent. ${Who} may need to update Batonly. Tell ${who}, then try again.`,
    tryAgain: 'Try again',
    // A link the page cannot read, opened in a browser that already holds cards (#1791; Dee, 16 Dec): the list stays,
    // with the link's own ending above it (link-endings.mjs `link.bad`) and this sentence last.
    cardsStillHere: 'Your cards are still here.',
    // The endings with a title (C39: the link ran out, a used link, a link the page cannot read, no link, ...) are in
    // link-endings.mjs.
  });
}
