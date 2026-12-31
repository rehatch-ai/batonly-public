// The words on the back of a card (C37). One place, so Dee's words change here and nowhere else.
// Every line is Dee's words for C37 (14 Dec, item 361). Nothing is invented.

import { displayName } from '../list/owner-name.mjs';

const MINUTE = 60;
const HOUR = 3600;
const DAY = 86400;
const unit = (n, name) => `${n} ${name}${n === 1 ? '' : 's'}`;

// "Done in 12 minutes." Rounded to the nearest whole unit (minute, hour, day); waiting included, per version.
// Under half a minute: "under a minute". Not a finite non-negative number: no line at all ('').
export function tookText(seconds) {
  if (typeof seconds !== 'number' || !Number.isFinite(seconds) || seconds < 0) return '';
  const minutes = Math.round(seconds / MINUTE);
  if (minutes < 1) return 'Done in under a minute.';
  if (minutes < 60) return `Done in ${unit(minutes, 'minute')}.`;
  const hours = Math.round(seconds / HOUR);
  if (hours < 24) return `Done in ${unit(hours, 'hour')}.`;
  return `Done in ${unit(Math.round(seconds / DAY), 'day')}.`;
}

// `ownerName` is null when the app could read no name: the page then says "your friend" (C33).
export function pieceWords(name) {
  const ownerName = displayName(name); // a long name is shortened for display (C33)
  const agent = ownerName ? `${ownerName}'s agent` : "your friend's agent";
  const owner = ownerName ? `${ownerName}'s agent` : "Your friend's agent"; // start of a sentence
  const who = ownerName ?? 'your friend';
  return Object.freeze({
    // "Version 1 · From Sam's agent" with one version (not a button); "Version 2 of 2 · From Sam's agent" with more.
    versionLine: (n, of) => (of > 1 ? `Version ${n} of ${of} · From ${agent}` : `Version ${n} · From ${agent}`),
    // The tappable part of the line when there is more than one version: a tap shows the version before it;
    // from Version 1 it goes to the newest. Screen reader: "Version 1 of 2, show version 2".
    versionStep: (n, of) => `Version ${n} of ${of}`,
    versionStepSpoken: (n, of) => `Version ${n} of ${of}, show version ${n === 1 ? of : n - 1}`,
    save: 'Save',
    saveDone: 'Saved.',
    // In the app, when the system save dialog's chosen path could not be written (#46): a plain line under the buttons.
    saveFailed: "The piece couldn't be saved.",
    // The app's existing `dialog_open` words (`apps/desktop/src/lib/format.ts`): another system dialog is open, so
    // nothing was asked and this is not a save failure.
    saveDialogOpen: 'Another confirmation is open. Answer it first, then try again.',
    askChange: 'Ask for a change',
    passBack: 'Pass it back',
    noteSlip: 'Your note', // the slip's label (C22, C37)
    // Only with a known non-zero number: "Sam's agent read 1 web page." / "...read 2 web pages."
    webPagesLine: (count) => `${owner} read ${unit(count, 'web page')}.`,
    // C27 (Dee, 15 Dec): lookups were paused for the whole computer while the card ran (a VPN, offline, nothing
    // could be checked). The friend's slip, and the back of a card that came back without its lookup, in place of
    // the web-pages line (never "read 0 web pages"). It never names a VPN.
    lookupsPausedLine: `${owner} can't look things up online right now.`,
    tookLine: tookText,
    // A piece that is a file (C38; Dee, 15 Dec), in the piece's place, plain grey. Without a first name, "Sam" is
    // "your friend".
    fileGone: `This file is no longer here. Ask ${who} to send it another way.`,
    fileDamaged: `This file didn't arrive whole. Ask ${who} to send it another way.`,
    fileCantOpen: `This file can't be opened here. Ask ${who} to send it another way.`,
    // X12c: the download's whole-time or no-progress limit ran out (relay.transfer_timeout).
    fileTimedOut: `This file took too long to open. Ask ${who} to send it another way.`,
    // Not text: no "Save" either (the page saves text only).
    fileNotShown: (fileName) => `${fileName ? fileName : 'This file'} can't be shown on this page. Ask ${who} to send it another way.`,
    // Only when opening takes longer than about a second (FILE_OPENING_MS), so the page does not flicker.
    fileOpening: 'Opening…',
  });
}
