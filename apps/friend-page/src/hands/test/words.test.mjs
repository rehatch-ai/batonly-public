// The words of the six moments (C36): quoted exactly, no letter for the owner or the friend anywhere (moments, slips,
// the tab's title), and nothing a friend's card must not show (no device code, task code, file type, size, turns,
// limits or cost).
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import * as S from '../strings.mjs';
import { listWords } from '../../list/strings.mjs';
import { words as cardWords } from '../../card/strings.mjs';
import { pieceWords } from '../../card/piece-strings.mjs';
import { tagText } from '../../glove/strings.mjs';

const every = (o) => Object.values(o).flatMap((v) => (typeof v === 'function' ? [v('Your trip plan'), v(2, 3)] : typeof v === 'string' ? [v] : Array.isArray(v) ? v : []));
const texts = (name) => [
  ...every(S.handsWords(name)),
  ...every(listWords(name)),
  ...every(cardWords(name)),
  ...every(pieceWords(name)),
  ...['friend', 'agent', 'owner'].map((s) => tagText(s, name)),
].filter((t) => typeof t === 'string');

test('no letter stands for the owner or the friend, in any moment, slip or tab title', () => {
  for (const name of ['Sam', null]) {
    // The article of the supported C38 line "A text document, up to about 5 pages." is not a letter standing for a person.
    for (const t of texts(name)) assert.doesNotMatch(t.replace(/^A text document,/, 'text document,'), /(^|[^\w'])[AB]([^\w'-]|$)/, t);
  }
  for (const t of [...S.TERMS_LINE.first, ...S.TERMS_LINE.changed, S.SLIDE_HINT]) assert.doesNotMatch(t, /(^|\W)[AB](\W|$)/);
  const title = /<title>([^<]*)<\/title>/.exec(readFileSync(new URL('../../../index.html', import.meta.url), 'utf8'))[1];
  assert.equal(title, 'Batonly');
  // "Waiting for B to approve" is never what the friend reads while the owner holds the card.
  assert.equal(S.handsWords('Sam').ownerHasIt, 'Sam has it');
});

test('the words are Dee\'s, quoted exactly', () => {
  const w = S.handsWords('Sam');
  assert.equal(w.agentHasIt, "Sam's agent has it");
  assert.equal(w.closeThisPage('Your trip plan'), 'You can close this page. Your trip plan comes back here.');
  assert.equal(w.startsWhenYes, 'It starts when Sam says yes. You can close this page.');
  assert.equal(w.stillWithYou, 'Still with you');
  assert.equal(w.agentOff, "Sam's agent is off right now. The card goes over by itself when it is back on.");
  assert.equal(w.paused, "The six-word check did not pass, so your cards can't go. Ask Sam to check with you again.");
  assert.equal(S.handsWords(null).paused, "The six-word check did not pass, so your cards can't go. Ask your friend to check with you again.");
  assert.equal(w.agentAsks, "Sam's agent asks");
  assert.equal(w.passBack, 'Pass it back');
  assert.equal(w.passAgain, 'Pass it again');
  assert.equal(w.takeBack, 'Take it back');
  assert.equal(w.dontSend, "Don't send it");
  assert.equal(w.headingQuestion, 'Back with you: one question');
  assert.equal(w.headingNotDone, 'Back with you: not done');
  assert.equal(w.closeThisPage(''), 'You can close this page. The card comes back here.');
  assert.equal(w.limitCost, 'This was more work than Sam allows for one card. Ask for something smaller and pass it again.');
  assert.equal(w.agentFailed, "Sam's agent couldn't finish this card.");
  assert.equal(S.handsWords(null).agentFailed, "Your friend's agent couldn't finish this card.");
  assert.equal(w.unknownCause, "This card didn't get done, and the page can't tell why.");
  assert.equal(w.declined, 'Sam declined.');
  assert.equal(S.handsWords(null).declined, 'Your friend declined.');
  assert.equal(w.stopped, "Sam's agent stopped before it finished. Pass the card again.");
  assert.equal(S.TERMS_LINE.first.join(''), 'By passing this card you agree to the Terms.');
  assert.equal(S.TERMS_LINE.first[1], 'Terms');
  assert.equal(S.TERMS_LINE.changed.join(''), 'The Terms have changed. By passing this card you agree to them.');
  assert.equal(S.TERMS_LINE.changed[1], 'Terms');
  assert.equal(S.SLIDE_HINT, 'or slide the card up');
  // a long name is shortened for display (C33)
  assert.equal(S.handsWords('M'.repeat(64)).ownerHasIt, `${'M'.repeat(29)}… has it`);
});

test('no word is left open: every line has Dee\'s words', () => {
  assert.deepEqual(S.OPEN_WORDS, []);
  for (const name of ['Sam', null]) {
    for (const [k, v] of Object.entries(S.handsWords(name))) {
      const t = typeof v === 'function' ? v(null) : v;
      assert.notEqual(t, '', k);
    }
  }
});

test('no device code, task code, file type, size, turn count, limit or cost in the moments\' words', () => {
  for (const t of every(S.handsWords('Sam'))) {
    assert.doesNotMatch(t, /\b(device|task id|bytes?|KB|MB|turns?|cost|\$|token)\b/i, t);
  }
  // The one limit named is the cause on the slip of a card that hit it (C28).
  assert.match(S.handsWords('Sam').limitTime, /60 minutes/);
});
