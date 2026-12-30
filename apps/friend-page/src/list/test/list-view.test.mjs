// The list drawn (C33): text only, the Terms link and "Forget this browser" in the bottom line, the dot, and the off
// line's live region (Dee, 15 Dec: read out once when it comes, not when it goes).
import test from 'node:test';
import assert from 'node:assert/strict';
import { createListState, screen, step } from '../list-model.mjs';
import { mountList } from '../list-view.mjs';
import { mountCard } from '../../card/card-view.mjs';
import { mountPiece } from '../../card/piece-view.mjs';
import { createFakeDocument } from '../../card/test/fake-dom.mjs';
import { CARDS_MSG, OFF, ON, byClass, makeWin, one } from './harness.mjs';

function setUp(opts = {}) {
  const { ownerName = 'Sam', kept = null } = opts;
  const onForget = 'onForget' in opts ? opts.onForget : async () => {};
  const { root } = makeWin();
  const opened = [];
  const view = mountList(root, { onOpen: (c) => opened.push(c), onForget });
  let state = createListState({ ownerName, kept });
  const go = (ev) => { if (ev) state = step(state, ev); view.draw(screen(state), state.ownerName); };
  go();
  return { root, view, opened, go, get state() { return state; } };
}

const termsOf = (root) => root.all().filter((n) => n.tagName === 'A' && n.textContent === 'Terms');

test('the list: name, question, one button per card, "Something else", the bottom line', () => {
  const { root, go } = setUp();
  go(ON);
  go(CARDS_MSG);
  assert.equal(one(root, 'agent-name').textContent, "Sam's agent");
  assert.equal(root.children[0].getAttribute('class'), 'batonly-mark', 'the Batonly wordmark heads the list');
  assert.equal(root.children[0].getAttribute('aria-label'), 'Batonly');
  assert.equal(one(root, 'list-question').textContent, 'What can it do for you?');
  assert.equal(one(root, 'list-question').nextSibling, one(root, 'task-line'), 'the new line is directly under the question');
  assert.equal(one(root, 'task-line').textContent, "Pick one. Sam's agent does it on Sam's computer, and the result comes back here. Sam and the AI company the agent uses can see what you send.");
  const rows = byClass(root, 'card-row-button');
  assert.deepEqual(rows.map((b) => b.textContent), ['Plan a trip', 'Summarise a document', 'Something else']);
  assert.ok(rows.every((b) => b.tagName === 'BUTTON' && b.getAttribute('type') === 'button'));
  assert.equal(one(root, 'bottom-line-text').textContent, '', 'the who-can-see line is in the line under the question');
});

test('nothing lent on this link (#861): the line in the rows\' place, no button; the cards replace it when they come', () => {
  const { root, go } = setUp();
  go(ON);
  go({ type: 'cards', cards: [], somethingElse: false });
  assert.equal(one(root, 'agent-name').textContent, "Sam's agent");
  assert.equal(one(root, 'list-question').hidden, true);
  assert.equal(one(root, 'nothing-yet').hidden, false);
  assert.equal(one(root, 'nothing-line').textContent, "Sam's agent offers nothing on this link. Ask Sam to switch something on and send you a new link.");
  assert.equal(one(root, 'nothing-yet').all().some((n) => n.tagName === 'BUTTON'), false, 'no button');
  assert.equal(one(root, 'task-line').hidden, true, 'the new line is not shown when nothing is switched on');
  assert.equal(one(root, 'bottom-line-text').textContent, '', 'the who-can-see line is in the line under the question');
  go(CARDS_MSG);
  assert.equal(one(root, 'nothing-yet').hidden, true);
  assert.equal(one(root, 'list-question').hidden, false);
  assert.equal(byClass(root, 'card-row-button').length, 3);
});

test('"Terms": small, in the bottom line, the page\'s own /terms, a new tab, no opener or referrer', () => {
  const { root, go } = setUp();
  go(CARDS_MSG);
  const terms = termsOf(root);
  assert.equal(terms.length, 1);
  const [t] = terms;
  assert.equal(t.getAttribute('href'), '/terms');
  assert.equal(t.getAttribute('target'), '_blank');
  assert.equal(t.getAttribute('rel'), 'noopener noreferrer');
  assert.equal(t.parentNode, one(root, 'bottom-line'));
  // "Forget this browser" stands after it, on the list.
  const line = one(root, 'bottom-line');
  const kids = line.children;
  assert.equal(kids.at(-2), t);
  assert.equal(kids.at(-1).textContent, 'Forget this browser');
});

test('"Terms" is on the list a returning friend sees, before anything came back', () => {
  const { root } = setUp({ kept: CARDS_MSG });
  assert.equal(termsOf(root).length, 1);
  assert.equal(byClass(root, 'card-row-button').length, 3);
});

test('"Terms" and "Forget this browser" are on no one-sentence screen and on no card screen', () => {
  const { root, go } = setUp();
  go({ type: 'nothing_came_back' });
  assert.equal(one(root, 'page-sentence').textContent, "Sam's agent is off right now. This page keeps trying, so you can leave it open.");
  assert.equal(termsOf(root).length, 0);
  assert.equal(root.all().filter((n) => n.textContent === 'Forget this browser').length, 0);
  go({ type: 'link_expired' });
  assert.equal(termsOf(root).length, 0);
  // A card (C34) and the back of a card (C37), as they draw.
  const { container } = createFakeDocument();
  const words = (n) => n.all().filter((k) => !k.isText).map((k) => `${k.tag}:${k.textContent}`).join('|');
  mountCard(container, CARDS_MSG.cards[0], { ownerName: 'Sam', newId: () => 't1' });
  assert.doesNotMatch(words(container), /Terms|Forget this browser/);
  mountPiece(container, { id: 't1', versions: [{ n: 1, title: 'Your trip plan', text: 'Day 1.', tookSeconds: 1, webPages: 0 }] }, { ownerName: 'Sam' });
  assert.doesNotMatch(words(container), /Terms|Forget this browser/);
});

test('a row opens its card; "Something else" opens the Something else card', () => {
  const { root, go, opened } = setUp();
  go(CARDS_MSG);
  byClass(root, 'card-row-button')[1].click();
  byClass(root, 'card-row-button')[2].click();
  assert.deepEqual(opened.map((c) => c.id), ['summarise', 'something-else']);
});

test('the dot: hidden from screen readers; green, grey, or not there while unknown; grey only with the line', () => {
  const { root, go } = setUp({ kept: CARDS_MSG });
  const dot = one(root, 'agent-dot');
  assert.equal(dot.getAttribute('aria-hidden'), 'true');
  assert.equal(dot.hidden, true);
  go(ON);
  assert.equal(dot.hidden, false);
  assert.equal(dot.getAttribute('data-state'), 'on');
  assert.equal(one(root, 'off-line').textContent, '');
  go(OFF);
  assert.equal(dot.getAttribute('data-state'), 'off');
  assert.equal(one(root, 'off-line').textContent, "Sam's agent is off right now.");
  assert.equal(dot.textContent, '', 'the dot has no words');
});

test('the off line: a polite live region that is always there, written once when the agent goes off, emptied when back', () => {
  const { root, go } = setUp();
  go(ON);
  go(CARDS_MSG);
  const line = one(root, 'off-line');
  assert.equal(line.getAttribute('role'), 'status');
  assert.equal(line.getAttribute('aria-live'), 'polite');
  assert.equal(line.hidden, false, 'never hidden: a region shown and filled at once is not read reliably');
  // Count what a screen reader would hear: every write of new words into the region.
  const writes = [];
  const desc = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(line), 'textContent');
  Object.defineProperty(line, 'textContent', {
    get() { return desc.get.call(this); },
    set(v) { writes.push(String(v)); desc.set.call(this, v); },
  });
  go(OFF);
  go(OFF); // the same news again
  go({ ...OFF, reachable: false, sharingOn: false });
  go(CARDS_MSG); // a list update while off
  assert.deepEqual(writes.filter((w) => w !== ''), ["Sam's agent is off right now."], 'read out once');
  go(ON);
  assert.equal(line.textContent, '');
  assert.deepEqual(writes.filter((w) => w !== ''), ["Sam's agent is off right now."], 'its going away adds no words');
  assert.equal(one(root, 'off-line'), line, 'the same region, not a new one');
  go(OFF);
  assert.equal(writes.filter((w) => w !== '').length, 2, 'off again later: read again, once');
});

test('the list changes in place: a focused row keeps its element and focus; a switched-off card leaves', () => {
  const { root, go } = setUp();
  go(CARDS_MSG);
  const second = byClass(root, 'card-row-button')[1];
  second.focus();
  go({ ...CARDS_MSG, cards: [{ id: 'new', title: 'New card' }, ...CARDS_MSG.cards.slice(1)] });
  const rows = byClass(root, 'card-row-button');
  assert.deepEqual(rows.map((b) => b.textContent), ['New card', 'Summarise a document', 'Something else']);
  assert.equal(rows[1], second);
  assert.equal(root.ownerDocument.activeElement, second);
  assert.equal(second.isConnected, true);
});

test('the owner\'s name changes: every line follows, and "Forget this browser" asks with the new name', async () => {
  const { root, go } = setUp();
  go(CARDS_MSG);
  go({ ...CARDS_MSG, ownerName: null });
  assert.equal(one(root, 'agent-name').textContent, "Your friend's agent");
  assert.equal(one(root, 'task-line').textContent, "Pick one. Your friend's agent does it on your friend's computer, and the result comes back here. Your friend and the AI company the agent uses can see what you send.");
  assert.equal(one(root, 'bottom-line-text').textContent, '');
  assert.equal(root.all().filter((n) => n.textContent === 'Forget this browser').length, 1, 'one link, not two');
  one(root, 'forget-link').click();
  assert.equal(one(root, 'forget-ask-text').textContent, 'This removes your cards from this browser. To come back you need a new link from your friend.');
});

test('names and titles are text, never markup', () => {
  const { root, go } = setUp({ ownerName: '<img src=x onerror=alert(1)>' });
  go({ ...CARDS_MSG, ownerName: '<b>Sam</b>', cards: [{ id: 'a', title: '<a href="https://evil">x</a>' }] });
  assert.equal(one(root, 'agent-name').textContent, "<b>Sam</b>'s agent");
  assert.equal(byClass(root, 'card-row-button')[0].textContent, '<a href="https://evil">x</a>');
  assert.equal(root.all().filter((n) => n.tagName === 'A').length, 1, 'only Terms is a link');
  assert.equal(root.all().filter((n) => n.tagName === 'B' || n.tagName === 'IMG').length, 0);
});

test('without onForget the bottom line ends with Terms', () => {
  const { root, go } = setUp({ onForget: undefined });
  go(CARDS_MSG);
  assert.equal(one(root, 'bottom-line').children.at(-1).textContent, 'Terms');
});
