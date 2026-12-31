// The line under the Pass button (Sam, 15 Dec, item 606): its date from the ONE place, and when it shows.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { TERMS_DATE, TERMS_RECORD, agreedDate, readAgreed, recordAgreed, termsLineKind } from '../terms-agree.mjs';
import { LIST_RECORD } from '../../list/settings.mjs';
import { RECORD } from '../../key/settings.mjs';

test('the terms\' date is dates.terms of terms/release.json, the one place it is written', () => {
  const release = JSON.parse(readFileSync(new URL('../../../terms/release.json', import.meta.url), 'utf8'));
  assert.equal(TERMS_DATE, release.dates.terms);
  assert.match(TERMS_DATE, /^\d{4}-\d{2}-\d{2}$/);
});

test('the Beta Terms and privacy notice dates do not change the terms date kept for acceptance', () => {
  const release = JSON.parse(readFileSync(new URL('../../../terms/release.json', import.meta.url), 'utf8'));
  assert.equal(TERMS_DATE, '2026-12-15');
  assert.equal(release.dates.terms, '2026-12-15');
  assert.equal(release.dates['beta-terms'], '2026-12-31');
  assert.equal(release.dates.privacy, '2026-12-31');
});

test('first card: the line; after a pass: gone; after the terms changed: the changed line until the next pass', () => {
  assert.equal(termsLineKind(null, '2026-12-15'), 'first');
  assert.equal(termsLineKind('2026-12-15', '2026-12-15'), null);
  assert.equal(termsLineKind('2026-12-15', '2027-03-01'), 'changed');
});

test('kept next to the cards, in the page\'s one store, under a name of its own', () => {
  assert.equal(TERMS_RECORD, 'terms-agreed');
  assert.ok(!Object.values(LIST_RECORD).includes(TERMS_RECORD));
  assert.ok(!Object.values(RECORD).includes(TERMS_RECORD));
});

test('read and write; a store that fails or holds nonsense keeps the line showing', async () => {
  const kept = new Map();
  const store = { get: async (n) => kept.get(n), put: async (r) => { for (const [k, v] of Object.entries(r)) kept.set(k, v); } };
  assert.equal(await readAgreed(store), null);
  assert.equal(await recordAgreed(store), true);
  assert.deepEqual(kept.get(TERMS_RECORD), { date: TERMS_DATE });
  assert.equal(await readAgreed(store), TERMS_DATE);
  kept.set(TERMS_RECORD, { date: 'yesterday' });
  assert.equal(await readAgreed(store), null);
  const broken = { get: async () => { throw new Error('gone'); }, put: async () => { throw new Error('gone'); } };
  assert.equal(await readAgreed(broken), null);
  assert.equal(await recordAgreed(broken), false);
  assert.equal(await readAgreed(null), null);
  assert.equal(await recordAgreed(null), false);
  assert.equal(agreedDate(undefined), null);
});
