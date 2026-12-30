// A long owner name is shortened with an ellipsis for display (Dee via C44, 15 Dec); the name itself is kept whole.
import test from 'node:test';
import assert from 'node:assert/strict';
import { NAME_SHOWN_MAX, displayName } from '../owner-name.mjs';
import { listWords } from '../strings.mjs';
import { createListState, step } from '../list-model.mjs';
import { words } from '../../card/strings.mjs';
import { pieceWords } from '../../card/piece-strings.mjs';
import { tagText } from '../../glove/strings.mjs';
import { confirmText } from '../../key/strings.mjs';
import { CARDS_MSG } from './harness.mjs';

const LONG = 'Maximiliana Alexandrina Konstantinopoulou-Papadopoul'.padEnd(64, 'x'); // 64 characters
const graphemes = (t) => Array.from(new Intl.Segmenter(undefined, { granularity: 'grapheme' }).segment(t)).length;

test('a name of up to 30 characters shows whole; a longer one is cut to 29 and an ellipsis', () => {
  assert.equal(LONG.length, 64);
  assert.equal(displayName('Sam'), 'Sam');
  assert.equal(displayName('  Sam  '), 'Sam');
  assert.equal(displayName('a'.repeat(NAME_SHOWN_MAX)), 'a'.repeat(30));
  const cut = displayName(LONG);
  assert.equal(cut, `${LONG.slice(0, 29)}…`);
  assert.equal(graphemes(cut), 30);
  assert.equal(displayName(null), null);
  assert.equal(displayName(''), null);
  assert.equal(displayName('   '), null);
  assert.equal(displayName(42), null);
});

test('never half a character: emoji and accented letters are cut whole', () => {
  const family = '👩‍👩‍👧‍👦';
  const cut = displayName(family.repeat(40));
  assert.equal(cut, `${family.repeat(29)}…`);
  const accents = 'é'.repeat(40); // é as two code points
  assert.equal(displayName(accents), `${'é'.repeat(29)}…`);
  assert.equal(displayName(`${'a'.repeat(28)} bcdef`), `${'a'.repeat(28)}…`, 'no space before the ellipsis');
});

test('every place that shows the name shortens it: list, card, back of a card, glove tags, Forget', () => {
  const short = displayName(LONG);
  const w = listWords(LONG);
  assert.equal(w.agentName, `${short}'s agent`);
  assert.equal(w.taskLine, `Pick one. ${short}'s agent does it on ${short}'s computer, and the result comes back here. ${short} and the AI company the agent uses can see what you send.`);
  assert.equal(w.offTop, `${short}'s agent is off right now.`);
  assert.equal(words(LONG).pass, `Pass to ${short}'s agent`);
  assert.equal(pieceWords(LONG).versionLine(1, 1), `Version 1 · From ${short}'s agent`);
  assert.equal(tagText('agent', LONG), `${short}'s agent`);
  assert.equal(tagText('owner', LONG), short);
  assert.equal(confirmText(LONG), `This removes your cards from this browser. To come back you need a new link from ${short}.`);
  for (const s of [w.agentName, w.taskLine, words(LONG).pass, tagText('owner', LONG)]) assert.doesNotMatch(s, new RegExp(LONG));
});

test('for display only: the state and what the page keeps hold the whole name', () => {
  const s = step(createListState({ ownerName: LONG }), { ...CARDS_MSG, ownerName: LONG });
  assert.equal(s.ownerName, LONG);
});
