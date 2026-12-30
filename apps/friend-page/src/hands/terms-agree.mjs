// Which line stands under the Pass button (Sam, 15 Dec, item 606; Dee's rule, comment on #1437):
// - "By passing this card you agree to the Terms." on every card screen until this browser has passed its first card;
// - "The Terms have changed. By passing this card you agree to them." when the terms' date has changed since this
//   browser last passed a card, until the next card is passed;
// - nothing otherwise.
// A slide up counts the same as the button. Never on "Pass it back" after "Ask for a change", on the list of cards,
// or on the owner's side: only the card's own Pass button (card-view.mjs) carries it.
//
// The terms' date is read from ONE place: `dates.terms` of apps/friend-page/terms/release.json (C75), the date the
// friend's terms page shows as "Last changed" (scripts/terms.mjs fills it from the same field). The Beta Terms and
// the Privacy notice have their own dates; the Privacy notice date alone never asks for terms acceptance again. The
// page keeps the date of the terms last agreed to in its store, next to the cards it keeps (`list-kept`); "Forget
// this browser" deletes the whole store, so it goes with them (key/wipe.mjs).

import release from '../../terms/release.json' with { type: 'json' };

const DAY = /^\d{4}-\d{2}-\d{2}$/;

/** The terms' date the page compares with, `YYYY-MM-DD`. */
export const TERMS_DATE = (() => {
  const d = release?.dates?.terms;
  if (typeof d !== 'string' || !DAY.test(d)) throw new Error('terms/release.json has no terms date');
  return d;
})();

/** The record in the page's store (key/store.mjs, the same object store as `list-kept`): {date}. */
export const TERMS_RECORD = 'terms-agreed';

/** @returns {string|null} the date kept, or null when there is none or it is not one */
export function agreedDate(record) {
  const d = record && typeof record === 'object' ? record.date : null;
  return typeof d === 'string' && DAY.test(d) ? d : null;
}

/**
 * @param {string|null} agreed  the date of the terms this browser last agreed to, or null (never passed a card)
 * @param {string} [current]
 * @returns {'first'|'changed'|null}
 */
export function termsLineKind(agreed, current = TERMS_DATE) {
  if (agreed === null || agreed === undefined) return 'first';
  return agreed === current ? null : 'changed';
}

/** The kept date, or null when there is no store or it cannot be read (the line then shows: nothing is assumed). */
export async function readAgreed(store) {
  if (!store) return null;
  try {
    return agreedDate(await store.get(TERMS_RECORD));
  } catch {
    return null;
  }
}

/** A card was passed: keep the date of the terms it agreed to. A store that cannot write keeps the line showing. */
export async function recordAgreed(store, date = TERMS_DATE) {
  if (!store) return false;
  try {
    await store.put({ [TERMS_RECORD]: { date } });
    return true;
  } catch {
    return false;
  }
}

/** A pass the owner's computer refused: put back the date kept before it (none: the record goes). */
export async function restoreAgreed(store, date) {
  if (!store) return false;
  try {
    await store.put({ [TERMS_RECORD]: date ? { date } : undefined });
    return true;
  } catch {
    return false;
  }
}
