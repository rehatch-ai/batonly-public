// The words on a card in the friend's hand (C34). One place, so Dee's words are changed here and nowhere else.
// Every line below is quoted from the phase plan (C23, C33, C34, C36, C41) or is Dee's (C38: the friend's file, 15 Dec),
// except the progress, cancel, cancelled and timed-out lines, which are plain working words until Dee gives final ones;
// the older limits and refusals are kept while the page's effective limit is the relay's 16 KiB text documents (the
// core accepts 64 MiB of any type, but the relay still caps a page's upload at 16 KiB until the relay-setting slice).
//
// OPEN_WORDS lists what the plan does not give yet. Until Dee gives them, the page shows nothing for them
// (no text), and the PR says so. Do not fill them in from here.

import { displayName } from '../list/owner-name.mjs';
import { inApp } from '../place.mjs';
import { EFFECTIVE_PAGE_FILE_RULES, FRIEND_FILE_RULES, fileSizeLabel } from './file-rules.mjs';

export const OPEN_WORDS = Object.freeze([]); // Dee gave the last three texts on 14 Dec

// `ownerName` is null when the app could read no name: the page then says "your friend" (C33).
export function words(ownerName, fileRules = FRIEND_FILE_RULES) {
  const fileLimit = fileSizeLabel(fileRules.maxBytes);
  const supportedTextOnly = !fileRules.anyType && fileRules.maxBytes === EFFECTIVE_PAGE_FILE_RULES.maxBytes;
  const owner = displayName(ownerName); // a long name is shortened for display (C33)
  const agent = owner ? `${owner}'s agent` : "your friend's agent";
  const Agent = owner ? `${owner}'s agent` : "Your friend's agent"; // at the start of a sentence
  const who = owner ?? 'your friend';
  return Object.freeze({
    back: '‹ All cards', // "‹ All cards"
    addNote: '+ Add a note',
    addFile: '+ Add a file',
    noteSlip: 'Your note', // the slip's label (C37, handover); the plan names no other
    somethingElseTitle: 'Something else',
    pass: `Pass to ${agent}`,
    // "3-day, change": each gap is a button naming its word (C41).
    gapButton: (word) => `${word}, change`,
    // Dee, 16 Dec (#861): in grey under an empty gap, shown only after a press to pass. A gap takes the friend's own
    // words (it has no choices), so it asks to fill it in; no name. The box's placeholder stays the owner's hint.
    emptyGapSaid: 'Fill this in',
    somethingElseBoxLabel: 'What do you need?', // the box's placeholder and its aria-label
    somethingElseEmptySaid: 'Write what you need first.',
    // Dee, 14 Dec (C68): a file that comes back over the page's limit
    // (PAGE_OPEN_MAX_BYTES in core-wasm, 8 MiB). Plain text, no button or link.
    // In the app (C53, Dee, 16 Dec): "too big to open here."
    fileTooBig: (fileName) =>
      `${fileName ? fileName : 'This file'} is too big to open ${inApp() ? 'here' : 'on this page'}. ` +
      `Ask ${owner ? owner : 'your friend'} to send it another way.`,
    // N5 (Dee, 14 Dec): the slip on a card that waited 72 hours for an agent that stayed off (pass-wait.mjs, C24).
    // "3 days" is that wait; if the engine's wait changes, ask Dee again.
    waitedTooLong: `${owner ? `${owner}'s agent` : "Your friend's agent"} was off for 3 days, so this card didn't go.`,
    // The two slips of a card that comes back from the owner's hand ("Ask me before each task", C23, N24).
    // Dee, 13 Dec (C36): declined, with no words from the owner on it.
    declined: `${owner ? owner : 'Your friend'} declined.`,
    // Dee, Q6, settled 14 Dec: no press within a day (the connector's card_approval_wait).
    notInTime: `${owner ? owner : 'Your friend'} didn't get to this card within a day, so it didn't go.`,
    passAgain: 'Pass it again', // Dee, Q6: the button under that slip

    // ---- the friend's file (C38; Dee, 15 Dec). Each line shows under "+ Add a file"; a refused file is not put on
    // the card. Without a first name, "Sam's agent" is "Your friend's agent" and "Sam" is "your friend".
    // Before the friend chooses (the design record's line, in place of the issue's "Text files only for now, ...").
    fileLimits: supportedTextOnly
      ? 'A text document, up to about 5 pages.'
      : fileRules.anyType
        ? `Any file up to ${fileLimit}.`
        : `A text document, up to ${fileLimit}.`,
    fileTooLong: supportedTextOnly
      ? `This file is too long. ${Agent} takes a text document of up to about 5 pages. Choose a shorter one.`
      : fileRules.anyType
        ? `This file is too large. ${Agent} takes any file up to ${fileLimit}. Choose a smaller one.`
        : `This file is too long. ${Agent} takes a text document of up to ${fileLimit}. Choose a shorter one.`,
    // X12b: progress and cancel while a file is being prepared and uploaded.
    filePreparing: (percent) => `Preparing… ${percent}%`,
    fileUploading: (percent) => `Uploading… ${percent}%`,
    fileCancelUpload: 'Cancel',
    fileCancelling: 'Cancelling…',
    fileCancelled: 'Upload cancelled. Pass the card again.',
    // X12c: the transfer's whole-time or no-progress limit ran out (relay.transfer_timeout); plain working words.
    fileTimedOut: "Your file took too long to send. Check your internet connection, then pass the card again.",
    filePhoto: `${Agent} can't read photos yet. Choose a text file.`,
    // A PDF or a Word document by its ending: every card that takes a file has "+ Add a note" to paste into.
    filePdf: `${Agent} can't read PDFs yet. Copy the text into your note instead.`,
    fileWord: `${Agent} can't read Word documents yet. Copy the text into your note instead.`,
    fileKind: `${Agent} can read only plain text files for now. Choose a text file.`,
    fileNotText: "This file can't be read as plain text. Choose another one.",
    fileName: "This file's name can't be used. Rename it, then choose it again.",
    // The pass did not go because its file did not: the file stays on the card.
    fileNotSent: "Your file couldn't be sent. Check your internet connection, then pass the card again.",
    fileTooMany: "You've sent many files lately, so this one can't go yet. Pass the card without it, or try again in a few days.",
    // The sentence the page already has for a browser that is no longer let in (hands/card-causes.mjs).
    fileBrowserOut: `${Agent} can't take cards from this ${inApp() ? 'computer' : 'browser'} any more. Ask ${who} for a new link.`,
    // The chosen file on the card: its name alone; the "×" is read "notes.md, remove".
    fileRemove: (fileName) => `${fileName}, remove`,
  });
}

// The slip for a card the owner's side ended while it was in the owner's hand, by the task's reason and
// state; null otherwise (other slips are C36's). Never the owner's own words: the app sends none.
// "within a day" is true only of a first pass that waited: that one ends TASK_STATE_REJECTED. An answer to
// the agent's question, or the agent's own request mid-card, also ends approval_timeout, but FAILED, and
// after the day or the end of the card's time, whichever is sooner (task-lifecycle.md § Timeouts): null.
export function ownerHandSlip(reason, state, w) {
  if (reason === 'approval_denied') return w.declined;
  if (reason === 'approval_timeout' && state === 'TASK_STATE_REJECTED') return w.notInTime;
  return null;
}
