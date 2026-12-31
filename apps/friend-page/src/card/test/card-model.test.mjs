import { test } from 'node:test';
import assert from 'node:assert/strict';
import { OPEN_WORDS, ownerHandSlip, words } from '../strings.mjs';
import { makeFileRules } from '../file-rules.mjs';
import * as C from '../card-model.mjs';

// Made-up cards in the shape the owner's side sends (no real data).
const trip = {
  id: 'trip-plan', title: 'Plan a trip', allowsFile: false,
  sentence: [{ text: 'Plan a ' }, { gap: 'length', options: ['weekend', 'week'], value: 'weekend' }, { text: ' trip to ' }, { gap: 'place', options: ['the coast', 'a city'], value: '' }, { text: '.' }],
};
const doc = { ...trip, id: 'summarise', title: 'Summarise', allowsFile: true };
const elseCard = { id: C.SOMETHING_ELSE_ID, title: 'Something else' };

test('only gaps are marked as gaps; text parts are plain', () => {
  const v = C.view(trip, C.createDrafts().get(trip));
  assert.deepEqual(v.parts.map((p) => p.kind), ['text', 'gap', 'text', 'gap', 'text']);
  assert.equal(v.parts[1].label, 'weekend, change');
});

test('tapping a gap opens it; choosing a word changes that word and closes it', () => {
  const d = C.createDrafts().get(trip);
  C.toggleGap(d, 'length');
  assert.equal(C.view(trip, d).parts[1].open, true);
  C.setGap(d, 'length', 'week');
  const v = C.view(trip, d);
  assert.equal(v.parts[1].value, 'week');
  assert.equal(v.parts[1].open, false);
});

test('"+ Add a note" adds a note slip; notes can be typed and removed', () => {
  const d = C.createDrafts().get(trip);
  const i = C.addNote(d);
  C.setNote(d, i, 'by train');
  assert.deepEqual(C.view(trip, d).notes, [{ label: 'Your note', text: 'by train' }]);
  C.removeNote(d, 0);
  assert.equal(C.view(trip, d).notes.length, 0);
});

test('"+ Add a file" only on a card whose switch is on, never on "Something else"', () => {
  const dr = C.createDrafts();
  assert.equal(C.view(trip, dr.get(trip)).addFile, null);
  assert.deepEqual(C.view(doc, dr.get(doc)).addFile, { label: '+ Add a file', limits: 'A text document, up to about 5 pages.', chosen: null, progress: null, said: null });
  const future = makeFileRules({ maxBytes: 100, anyType: true });
  assert.equal(C.view(doc, dr.get(doc), { fileRules: future }).addFile.limits, 'Any file up to 100 bytes.');
  assert.match(words('Sam', future).fileTooLong, /takes any file up to 100 bytes/);
  assert.equal(C.view({ ...elseCard, allowsFile: true }, dr.get(elseCard)).addFile, null);
});

test('"Something else" is one box for the friend\'s own words', () => {
  const d = C.createDrafts().get(elseCard);
  const v = C.view(elseCard, d);
  assert.equal(v.parts.length, 0);
  assert.notEqual(v.box, null);
  assert.equal(C.canPass(elseCard, d), false);
  C.setText(d, '  What is a good book?  ');
  assert.deepEqual(C.toPassMessage(elseCard, d, 't1'), { type: 'pass_card', id: 't1', cardId: 'something-else', notes: [], text: 'What is a good book?' });
});

test('an empty gap is said on the gap before the card can be passed; filling it clears it', () => {
  const d = C.createDrafts().get(trip);
  assert.deepEqual(C.emptyGaps(trip, d), ['place']);
  assert.equal(C.view(trip, d).parts[3].invalid, false); // not said before a pass is tried
  assert.equal(C.tryPass(trip, d, 't1'), null);
  const v = C.view(trip, d);
  assert.equal(v.parts[3].invalid, true);
  assert.equal(v.parts[1].invalid, false); // only the empty one
  C.setGap(d, 'place', 'a city');
  assert.equal(C.view(trip, d).parts[3].invalid, false);
  const m = C.tryPass(trip, d, 't1');
  assert.deepEqual(m, { type: 'pass_card', id: 't1', cardId: 'trip-plan', gaps: { length: 'weekend', place: 'a city' }, notes: [] });
});

test('a gap holding only spaces counts as empty', () => {
  const d = C.createDrafts().get(trip);
  C.setGap(d, 'place', '   ');
  assert.deepEqual(C.emptyGaps(trip, d), ['place']);
});

test('what was typed survives "‹ All cards" and back (same draft); a passed card starts again', () => {
  const dr = C.createDrafts();
  const d = dr.get(trip);
  C.setGap(d, 'place', 'a city');
  C.setNote(d, C.addNote(d), 'hello');
  assert.equal(dr.get(trip), d);
  assert.equal(dr.get(trip).gaps.place, 'a city');
  dr.clear('trip-plan');
  assert.equal(dr.get(trip).gaps.place, '');
});

test('empty notes are not sent', () => {
  const d = C.createDrafts().get(trip);
  C.setGap(d, 'place', 'a city');
  C.addNote(d);
  assert.deepEqual(C.toPassMessage(trip, d, 't1').notes, []);
});

test('words: "your friend" wording when the owner has no name; no letter stands for a person', () => {
  assert.equal(words('Sam').pass, "Pass to Sam's agent");
  assert.equal(words(null).pass, "Pass to your friend's agent");
  assert.equal(words('Sam').back, '‹ All cards');
  const all = JSON.stringify([words('Sam'), words(null)]);
  // The article of the supported line "A text document, up to about 5 pages." is not a letter standing for a person.
  assert.doesNotMatch(all.replaceAll('"A text document,', '"text document,'), /\b[AB]\b/);
});

test('Dee\'s three texts (14 Dec) are in, and nothing is left open', () => {
  const w = words('Sam');
  assert.equal(w.emptyGapSaid, 'Fill this in');
  assert.equal(words(null).emptyGapSaid, 'Fill this in', 'no name in it (Dee, 16 Dec, #861)');
  assert.equal(w.somethingElseBoxLabel, 'What do you need?');
  assert.equal(w.somethingElseEmptySaid, 'Write what you need first.');
  assert.deepEqual([...OPEN_WORDS], []);
});

test('empty gap: "Fill this in" only after a press to pass', () => {
  const d = C.createDrafts().get(trip);
  assert.equal(C.view(trip, d).parts[3].error, null);
  C.tryPass(trip, d, 't1');
  const v = C.view(trip, d);
  assert.equal(v.parts[3].error, 'Fill this in');
  assert.equal(v.parts[1].error, null);
  C.setGap(d, 'place', 'a city');
  assert.equal(C.view(trip, d).parts[3].error, null);
});

test('"Something else": box label, and an empty box cannot be passed', () => {
  const d = C.createDrafts().get(elseCard);
  let v = C.view(elseCard, d);
  assert.equal(v.box.label, 'What do you need?');
  assert.equal(v.box.error, null);
  assert.equal(C.tryPass(elseCard, d, 't1'), null);
  v = C.view(elseCard, d);
  assert.equal(v.box.error, 'Write what you need first.');
  assert.equal(v.box.invalid, true);
  C.setText(d, '   ');
  assert.equal(C.tryPass(elseCard, d, 't1'), null);
  C.setText(d, 'a book');
  assert.equal(C.view(elseCard, d).box.error, null);
  assert.equal(C.tryPass(elseCard, d, 't1').text, 'a book');
});

test('a card back from the owner\'s hand: Dee\'s slips, by reason, with no words of the owner (C23, N24)', () => {
  const sam = words('Sam');
  const none = words(null);
  const REJECTED = 'TASK_STATE_REJECTED';
  assert.equal(ownerHandSlip('approval_denied', REJECTED, sam), 'Sam declined.');
  assert.equal(ownerHandSlip('approval_denied', REJECTED, none), 'Your friend declined.');
  assert.equal(ownerHandSlip('approval_timeout', REJECTED, sam), "Sam didn't get to this card within a day, so it didn't go.");
  assert.equal(ownerHandSlip('approval_timeout', REJECTED, none), "Your friend didn't get to this card within a day, so it didn't go.");
  assert.equal(sam.passAgain, 'Pass it again');
  assert.equal(ownerHandSlip('cap_wall_clock', 'TASK_STATE_FAILED', sam), null);
  assert.equal(ownerHandSlip(undefined, undefined, sam), null);
});

test('an answer or a mid-card request that ran out of time is not "within a day" (Randy, 1628)', () => {
  // The friend's answer to the agent's question, or the agent's own request, waited for the owner and ran
  // out: approval_timeout, but FAILED, after the day or the card's time, whichever is sooner.
  for (const w of [words('Sam'), words(null)]) {
    assert.equal(ownerHandSlip('approval_timeout', 'TASK_STATE_FAILED', w), null);
    assert.equal(ownerHandSlip('approval_timeout', undefined, w), null);
  }
});
