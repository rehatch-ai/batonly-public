// What a screen reader says when a card's moment changes (C41, #1442): "Each state is announced by the words already
// on screen when the card arrives, such as 'Sam's agent has it. You can close this page.'" (Dee). Only the words on
// screen, in their order: the heading, the line under the card, the slip and the agent's question. No word of its own.
//
// One polite live region per table (hands-view.mjs), visually hidden; the line under the card is no longer a live
// region itself, so nothing is said twice. When focus has just moved to the heading (what the friend was on went
// away), the screen reader reads the heading for the focus, so the region says the rest.
//
// The region is filled only when the words change after the table is first drawn: a card opened in a moment is read
// as the page is read, not announced.

/** The words to say for moment `m` (moment.mjs), as one string. `headingRead`: the heading was just focused. */
export function spokenWords(m, { headingRead = false } = {}) {
  const parts = [];
  if (!headingRead && m?.heading) parts.push(m.heading);
  if (m?.line) parts.push(m.line);
  if (m?.slip?.text) parts.push(m.slip.text);
  if (m?.lastFinishedPiece) parts.push(m.lastFinishedPiece);
  if (m?.question) parts.push(m.question);
  return parts.map(asSentence).filter(Boolean).join(' ');
}

// A heading such as "Sam's agent has it" is said as a sentence, as in #1442's own example.
function asSentence(s) {
  const t = String(s).trim();
  if (t === '') return '';
  return /[.!?…:]$/.test(t) ? t : `${t}.`;
}

/**
 * The live region. `say(m, {headingRead, first})` sets its words; on the first draw it stays empty.
 * @param {Document} doc
 */
export function createAnnouncer(doc) {
  const region = doc.createElement('p');
  region.setAttribute('class', 'hands-said');
  region.setAttribute('role', 'status');
  region.setAttribute('aria-live', 'polite');
  region.setAttribute('aria-atomic', 'true');
  let last = null;
  return {
    element: region,
    say(m, { headingRead = false, first = false } = {}) {
      const key = spokenWords(m); // the moment's words, whoever reads the heading
      if (first) { last = key; return; }
      if (key === last) return;
      last = key;
      const words = spokenWords(m, { headingRead });
      if (region.textContent !== words) region.textContent = words;
    },
  };
}
