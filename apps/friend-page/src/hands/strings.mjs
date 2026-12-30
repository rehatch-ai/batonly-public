// The words of the six moments (C36, #1437) and of the line at the Pass button (Sam, 15 Dec, item 606). One place,
// so Dee's words are changed here and nowhere else. Every line is quoted from #1437 and its comment of 15 Dec, from
// C28 (#1429) and C50 (#1451) for the slips they own, or from Dee's answers of 15 Dec for C36 (the two headings, a
// card with no piece title, the cost limit, the agent failed, a cause the page does not know, "Don't send it").
// Nothing is invented.
//
// The owner's name is data: it goes into textContent, never into markup. Where it is missing, "Sam" becomes "your
// friend" and "Sam's agent" becomes "your friend's agent" (capitalised at the start of a sentence), as on the list
// (C33). No letter ever stands for the owner or the friend.

import { displayName } from '../list/owner-name.mjs';
import { inApp } from '../place.mjs';

/** OPEN: nothing. Dee gave the last six texts on 15 Dec (through Bob, for C36). */
export const OPEN_WORDS = Object.freeze([]);

/**
 * Whether the owner's notices about friends' cards (C16 part 4) are in the owner's app. Until they were, the two slips
 * that point to such a notice said "Try again later." instead (Dee, 15 Dec, #1437). True since PR 1669 (the owner's
 * notices list in the main window, C49 part 3) merged; test/cause-slips.test.mjs fails if that list is there while
 * this is false.
 */
export const OWNER_NOTICES_MERGED = true;

/** @param {string|null|undefined} ownerName */
export function handsWords(ownerName, { noticesMerged = OWNER_NOTICES_MERGED } = {}) {
  const owner = displayName(ownerName); // shortened for display only (owner-name.mjs)
  const who = owner ?? 'your friend'; // inside a sentence
  const Who = owner ?? 'Your friend'; // at the start of a sentence
  const Agent = owner ? `${owner}'s agent` : "Your friend's agent";
  const here = inApp() ? 'window' : 'page';
  return Object.freeze({
    // The moments' headings (#1437).
    agentHasIt: `${Agent} has it`,
    ownerHasIt: `${Who} has it`,
    stillWithYou: 'Still with you',
    backWithYou: 'Back with you',
    headingQuestion: 'Back with you: one question', // the same place and size as "Back with you"
    headingNotDone: 'Back with you: not done',
    lastFinishedPiece: 'Your last finished piece', // above the last piece on a card that came back not done
    // "Sam's agent has it": "You can close this page. Your trip plan comes back here.", the card's piece title; a card
    // with none: "The card comes back here."
    // In the app (C53, Dee, 16 Dec): "this window".
    closeThisPage: (pieceTitle) =>
      typeof pieceTitle === 'string' && pieceTitle.trim() !== ''
        ? `You can close this ${here}. ${pieceTitle.trim()} comes back here.`
        : `You can close this ${here}. The card comes back here.`,
    // "Sam has it": only when the owner asked to see each task (the design record: "It starts when Sam says yes. You
    // can close this page.").
    startsWhenYes: `It starts when ${who} says yes. You can close this ${here}.`,
    // "Still with you" while the owner's computer is off or sharing is switched off (Dee, 13 Dec).
    agentOff: `${Agent} is off right now. The card goes over by itself when it is back on.`,
    // The friend is paused after a six-word check (Dee, 13 Dec): one line at the top of the list, under "Still with
    // you" on a card, and on the slip of a card the pause ended.
    paused: `The six-word check did not pass, so your cards can't go. Ask ${who} to check with you again.`,
    // "Back with you: one question".
    agentAsks: `${Agent} asks`,
    passBack: 'Pass it back',
    passAgain: 'Pass it again',
    takeBack: 'Take it back',
    // On a card that has ended (C53 follow-up; Dee, 21 Dec): never names the owner.
    startAnother: 'Start another card',
    // The same action in "Still with you", where the card is drawn in the friend's own hand.
    dontSend: "Don't send it",
    // The slips of a card that came back front side up.
    declined: `${Who} declined.`, // no words from the owner are on it
    stopped: `${Agent} stopped before it finished. Pass the card again.`, // C16, C50: one slip for every case
    limitTime: `It took longer than the 60 minutes ${who} allows for one task.`, // C28
    // The cost limit, in the form that is true here: the card comes back front side up and its words can be changed
    // before it is passed again. No money figure.
    limitCost: `This was more work than ${who} allows for one card. Ask for something smaller and pass it again.`,
    agentFailed: `${Agent} couldn't finish this card.`, // never where a nearer cause has its own slip
    unknownCause: "This card didn't get done, and the page can't tell why.",
    // A pass the owner's computer refused with no cause the table knows (Dee, 15 Dec, for C41): the card is back in
    // the friend's hand with this on the pale red slip.
    notTaken: `${Agent} didn't take this card, and the page can't tell why.`,
    // A pass from the owner's app that got no answer in time (C53, #1454; Dee, 17 Dec): the card is back in the
    // friend's hand with "Pass it again", which passes the same card.
    notAnswered: `${Agent} didn't answer, so this card may not have reached it. Pass it again.`,
    // #1437, the four causes with a slip of their own (never the unknown-cause slip).
    notInTime: `${Who} didn't get to this card within a day, so it didn't go.`, // approval_timeout
    offThreeDays: `${Agent} was off for 3 days, so this card didn't go.`, // the relay's expired notice, 72 hours
    keyFailed: noticesMerged // the owner's AI key no longer works (C16)
      ? `${Agent} can't work right now. Its AI account needs topping up or renewing, and ${who} has a notice about it.`
      : `${Agent} can't work right now. Try again later.`,
    priceListUnread: noticesMerged // the price list could not be read, so the card was refused before it started (C16)
      ? `${Agent} can't work right now. ${Who} has a notice about it.`
      : `${Agent} can't work right now. Try again later.`,
  });
}

// The line under the Pass button on a friend's first card, and after the terms changed (Sam, 15 Dec, item 606; Dee's
// words). Each is three parts so "Terms" alone is the link: before, the link's word, after.
export const TERMS_LINE = Object.freeze({
  first: Object.freeze(['By passing this card you agree to the ', 'Terms', '.']),
  changed: Object.freeze(['The ', 'Terms', ' have changed. By passing this card you agree to them.']),
});

// Under the Pass button, the slide's hint, quoted in the same decision ("directly under 'or slide the card up'").
export const SLIDE_HINT = 'or slide the card up';

/**
 * On Safari only, after the first piece, once, with no button (C39, #1440; Dee's words, phase2d-note-part1.md, "Safari
 * on iPhone deletes a site's data after 7 days"): Safari clears the site's data after a week without a visit
 * (forgets.mjs). Not one of the moments' words: "this device" is the friend's own phone, not a device code.
 * @param {string|null|undefined} ownerName
 */
export function forgetsLine(ownerName) {
  const who = displayName(ownerName) ?? 'your friend';
  return `Safari clears this page if you don't open it for a week. Then you'd need a new link from ${who}. "Save" keeps a piece on this device.`;
}
