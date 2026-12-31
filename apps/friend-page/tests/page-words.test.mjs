// The checks of C55 (#1456) have their own tests: each rule fails on what the issue says it fails on, passes plain
// English, and the page's own table of words (every string module the page shows words from) passes both.
//
//   node --test apps/friend-page/tests/page-words.test.mjs
import assert from 'node:assert/strict';
import test from 'node:test';

import { handsWords } from '../src/hands/strings.mjs';
import * as hands from '../src/hands/strings.mjs';
import { listWords } from '../src/list/strings.mjs';
import { words as cardWords } from '../src/card/strings.mjs';
import { pieceWords } from '../src/card/piece-strings.mjs';
import { tagText } from '../src/glove/strings.mjs';
import { resultWords } from '../src/result/strings.mjs';
import { deviceCodesIn, lettersForPeople, problemsIn } from './page-words.mjs';

test('a "B" standing alone is found anywhere', () => {
  for (const t of ['Waiting for B', 'B', 'B to approve', 'Plan B.', 'Sent to B, then back', "B's agent has it", 'Ask (B) first', 'x\nB\ny']) {
    assert.notEqual(lettersForPeople(t).length, 0, t);
  }
});

test('a "B" inside a word is not a letter for a person', () => {
  for (const t of ['Back with you', 'Bob', 'B2B', 'ABC', 'Your_B_card', 'Bring it back']) assert.deepEqual(lettersForPeople(t), [], t);
});

test('an "A" that cannot be the word "a" is found: end of a sentence or line, before punctuation or \'s, the known phrases', () => {
  for (const t of ['Waiting for A', 'Passed to A', "A's agent has it", 'It is with A.', 'Sent by A, then', 'Ask A', 'Ask A\nthen go', 'It was A!', 'For A to say', 'to A', "A’s agent"]) {
    assert.notEqual(lettersForPeople(t).length, 0, t);
  }
});

test('plain English with the word "a" is allowed, "A card ..." included', () => {
  for (const t of ['A card is in your hand', 'Pass a card', 'A trip plan comes back here.', 'Sam has a card. A piece comes back', 'Take a look', 'Mark a grade']) {
    assert.deepEqual(lettersForPeople(t), [], t);
  }
});

test('a device code of either side is found, whatever its letter case; nothing else is', () => {
  const codes = ['dev_9f3a2c71b0e44d', 'DEV_1122334455AA'];
  assert.equal(deviceCodesIn('Paired with dev_9f3a2c71b0e44d.', codes).length, 1);
  assert.equal(deviceCodesIn('id DEV_9F3A2C71B0E44D', codes).length, 1);
  assert.equal(deviceCodesIn('dev_1122334455aa and dev_9f3a2c71b0e44d', codes).length, 2);
  assert.deepEqual(deviceCodesIn('Sam has it', codes), []);
  assert.deepEqual(deviceCodesIn('anything', [undefined, '', 'ab']), []);
});

test('problemsIn names the screen, and never prints a whole code', () => {
  const [p] = problemsIn('list, visible text', 'Hello dev_9f3a2c71b0e44d', ['dev_9f3a2c71b0e44d']);
  assert.match(p, /^list, visible text: a device code is shown/);
  assert.equal(p.includes('9f3a2c71b0e44d'), false);
  assert.deepEqual(problemsIn('x', 'Sam has it', ['dev_9f3a2c71b0e44d']), []);
});

// The page's table of words: every string the page's word modules hold, for a named owner and an unnamed one.
const every = (o) =>
  Object.values(o).flatMap((v) =>
    typeof v === 'function' ? [v('Your trip plan'), v(2, 3), v(null)] : typeof v === 'string' ? [v] : Array.isArray(v) ? v.filter((x) => typeof x === 'string') : [],
  );
test("the page's table of words has no letter for a person", () => {
  const texts = [];
  for (const name of ['Sam', null]) {
    texts.push(...every(handsWords(name)), ...every(listWords(name)), ...every(cardWords(name)), ...every(pieceWords(name)));
    const result = resultWords(name);
    texts.push(...every(result));
    for (const state of Object.values(result.states)) texts.push(state.heading, state.line);
    for (const s of ['friend', 'agent', 'owner']) texts.push(tagText(s, name));
  }
  texts.push(...hands.TERMS_LINE.first, ...hands.TERMS_LINE.changed, hands.SLIDE_HINT);
  const found = texts.filter((t) => typeof t === 'string').flatMap((t) => lettersForPeople(t).map((q) => `${t} -> ${q}`));
  assert.deepEqual(found, []);
  assert.ok(texts.length > 100, `the table has words: ${texts.length}`);
});

test('a non-breaking space before the end of a line, and capitals in "FOR A", do not hide a letter', () => {
  for (const t of ['Waiting for A ', 'FOR A', 'To A', 'for A to say']) assert.notEqual(lettersForPeople(t).length, 0, JSON.stringify(t));
});
