// The table of the six moments on a small fake page (no packages): one holder, the words of each moment, the ways
// forward, and the line under the Pass button on a friend's first card (Sam, 15 Dec, item 606).
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createFakeDocument } from './fake-dom.mjs';
import { mountHands } from '../hands-view.mjs';
import { TERMS_DATE, TERMS_RECORD } from '../terms-agree.mjs';
import { mountList } from '../../list/list-view.mjs';
import { createListState, screen, step } from '../../list/list-model.mjs';

const CARD = {
  id: 'trip-plan',
  title: 'Plan a trip',
  pieceTitle: 'Your trip plan',
  sentence: [{ text: 'Plan a ' }, { gap: 'length', options: ['weekend', 'week'], value: 'weekend' }, { text: ' trip.' }],
};
const EMPTY_GAP = { id: 'reply', title: 'Draft a reply', sentence: [{ text: 'Draft a ' }, { gap: 'tone', options: ['friendly'], value: '' }] };

function setup({ card = CARD, agreed = null, ownerName = 'Sam', task = null, paused = false } = {}) {
  const { doc, win, container } = createFakeDocument();
  const sent = [];
  const kept = new Map();
  const store = { get: async (n) => kept.get(n), put: async (r) => { for (const [k, v] of Object.entries(r)) kept.set(k, v); } };
  let n = 0;
  const h = mountHands(container, { card, task, ownerName, paused, agreed, store, send: (m) => sent.push(m), newId: () => `t${++n}`, matchMedia: () => ({ matches: true }) });
  const q = (sel) => container.querySelector(sel);
  const stage = () => q('.pass-stage');
  const held = () => container.querySelectorAll('.glove').filter((g) => g.hasAttribute('data-held')).map((g) => g.dataset.side);
  const slide = (dy) => {
    const crd = q('.crd');
    crd.fire('pointerdown', { clientY: 400, pointerId: 1 });
    win.fire('pointermove', { clientY: 400 + dy, pointerId: 1 });
    // as a browser sends it: the table hears the release first (capture), then the window (#1791, Randy)
    q('.hands').fire('pointerup', { clientY: 400 + dy, pointerId: 1 });
    win.fire('pointerup', { clientY: 400 + dy, pointerId: 1 });
  };
  const taskMsg = (t) => h.receive({ type: 'task', task: { cardId: card.id, versions: [], reason: null, cause: null, question: null, ...t } });
  return { doc, win, container, h, sent, kept, q, stage, held, slide, taskMsg };
}

test('a first card, from the top: the Pass button, "or slide the card up", the terms line (read with the button), then the card', () => {
  const s = setup();
  const area = s.q('.hands-pass');
  assert.deepEqual(area.kids.map((k) => k.getAttribute('class')), ['pass', 'slide-hint', 'terms-line']);
  const order = s.q('.hands').kids.map((k) => k.getAttribute('class'));
  assert.ok(order.indexOf('hands-pass') < order.indexOf('hands-table'), order.join());
  assert.equal(s.q('.hands-table .pass'), null); // outside the card's face
  assert.equal(s.q('.pass').textContent, "Pass to Sam's agent");
  assert.equal(s.q('.slide-hint').textContent, 'or slide the card up');
  const line = s.q('.terms-line');
  assert.equal(line.textContent, 'By passing this card you agree to the Terms.');
  assert.equal(s.q('.pass').getAttribute('aria-describedby'), line.id);
  const link = line.querySelector('a');
  assert.equal(link.textContent, 'Terms');
  assert.equal(link.getAttribute('href'), '/terms');
  assert.equal(link.getAttribute('target'), '_blank');
  assert.equal(link.getAttribute('rel'), 'noopener noreferrer');
});

test('the wordmark sits top right on a card screen, drawn inside the page, and adds no height', () => {
  const s = setup();
  const brand = s.container.querySelector('.hands .batonly-mark');
  assert.ok(brand, 'the card screen has the wordmark');
  assert.equal(brand.getAttribute('role'), 'img');
  assert.equal(brand.getAttribute('aria-label'), 'Batonly');
  assert.equal(brand.querySelectorAll('svg').length, 0, 'the brand root is the svg');
  const css = readFileSync(new URL('../hands.css', import.meta.url), 'utf8');
  assert.match(css, /\.hands \.batonly-mark \{ position: absolute; top: 0; right: 0; width: 64px; height: 29px; margin: 0; \}/);
});

test('a note slip hides "+ Add a note" while it is open, and removing it brings the button back', () => {
  const s = setup();
  s.q('.add-note').click();
  assert.ok(s.q('.note-slip'));
  assert.equal(s.q('.add-note'), null, 'one note at a time; the button is hidden while the slip is open');
  s.q('.remove-note').click();
  assert.equal(s.q('.note-slip'), null);
  assert.ok(s.q('.add-note'));
});

test('pressing Pass sends the card once, keeps the terms\' date, and the line is gone', async () => {
  const s = setup();
  s.q('.pass').click();
  assert.equal(s.sent.length, 1);
  assert.equal(s.sent[0].type, 'pass_card');
  assert.equal(s.sent[0].cardId, 'trip-plan');
  await Promise.resolve();
  assert.deepEqual(s.kept.get(TERMS_RECORD), { date: TERMS_DATE });
  assert.deepEqual(s.held(), ['agent']); // on its way to the agent
  // taken back: the card is the friend's again; the line does not come back
  s.taskMsg({ id: 't1', hand: 'friend', state: 'taken_back' });
  assert.equal(s.q('.terms-line'), null);
  assert.equal(s.q('.slide-hint').textContent, 'or slide the card up');
});

test('sliding the card up counts the same as pressing: one message, the date kept, the line gone', async () => {
  const s = setup();
  s.slide(-40); // short of the distance: nothing
  assert.equal(s.sent.length, 0);
  assert.ok(s.q('.terms-line'));
  s.slide(-120);
  assert.equal(s.sent.length, 1);
  assert.equal(s.sent[0].type, 'pass_card');
  await Promise.resolve();
  assert.deepEqual(s.kept.get(TERMS_RECORD), { date: TERMS_DATE });
});

test('a slide with an empty gap passes nothing and says so on the gap; the line stays', () => {
  const s = setup({ card: EMPTY_GAP });
  s.slide(-120);
  assert.equal(s.sent.length, 0);
  assert.equal(s.q('.gap').getAttribute('aria-invalid'), 'true');
  assert.ok(s.q('.terms-line'));
  assert.deepEqual(s.held(), ['friend']);
});

test('after the terms changed: "The Terms have changed. ..." until the next pass; with today\'s date kept: no line', () => {
  const c = setup({ agreed: '2026-01-01' });
  assert.equal(c.q('.terms-line').textContent, 'The Terms have changed. By passing this card you agree to them.');
  assert.equal(c.q('.terms-line').querySelector('a').textContent, 'Terms');
  c.q('.pass').click();
  c.taskMsg({ id: 't1', hand: 'friend', state: 'taken_back' });
  assert.equal(c.q('.terms-line'), null);
  const d = setup({ agreed: TERMS_DATE });
  assert.equal(d.q('.terms-line'), null);
  assert.equal(d.q('.pass').getAttribute('aria-describedby'), null);
});

test('not on "Pass it back" after "Ask for a change", nor on the list of cards', () => {
  const s = setup({ task: { id: 't1', cardId: 'trip-plan', hand: 'friend', state: 'done', versions: [{ n: 1, title: 'Your trip plan', text: 'Day 1.', tookSeconds: 180 }] } });
  s.q('.ask-change').click();
  assert.equal(s.q('.ask-change').textContent, 'Pass it back');
  assert.equal(s.q('.terms-line'), null);
  assert.equal(s.q('.hands-pass').hidden, true);
  const { container } = createFakeDocument();
  const view = mountList(container, {});
  let st = createListState({ ownerName: 'Sam' });
  st = step(st, { type: 'cards', cards: [CARD], somethingElse: true });
  view.draw(screen(st), 'Sam');
  assert.equal(container.querySelector('.terms-line'), null);
});

test('every moment: one hand holds the card, the engine\'s', () => {
  const s = setup();
  s.q('.pass').click();
  const steps = [
    [{ id: 't1', hand: 'owner', state: 'awaiting_owner' }, 'owner', 'Sam has it', 'It starts when Sam says yes. You can close this page.'],
    [{ id: 't1', hand: 'agent', state: 'working' }, 'agent', "Sam's agent has it", 'You can close this page. Your trip plan comes back here.'],
    [{ id: 't1', hand: 'friend', state: 'question', question: 'Which dates?' }, 'friend', 'Back with you: one question', ''],
    [{ id: 't1', hand: 'agent', state: 'working' }, 'agent', "Sam's agent has it", 'You can close this page. Your trip plan comes back here.'],
    [{ id: 't1', hand: 'friend', state: 'done', versions: [{ n: 1, title: 'Your trip plan', text: 'Day 1.', tookSeconds: 180 }] }, 'friend', 'Back with you', ''],
    [{ id: 't1', hand: 'friend', state: 'waiting', reason: 'owner_off', versions: [{ n: 1, title: 'Your trip plan', text: 'Day 1.', tookSeconds: 180 }] }, 'friend', 'Still with you', "Sam's agent is off right now. The card goes over by itself when it is back on."],
  ];
  for (const [t, hand, heading, line] of steps) {
    s.taskMsg(t);
    assert.deepEqual(s.held(), [hand], t.state);
    assert.equal(s.stage().getAttribute('data-hold'), hand === 'friend' ? 'friend' : 'far', t.state);
    assert.equal(s.q('.hands-heading').textContent, heading, t.state);
    assert.equal(s.q('.hands-line').textContent, line, t.state);
    // the card in the friend's hand only while it is the friend's own card
    assert.equal(s.q('.hands-card').hasAttribute('inert'), true, t.state);
  }
});

test('"Sam has it": two gloves at the top, the owner\'s holds the card; Take it back sends take_back', () => {
  const s = setup();
  s.q('.pass').click();
  s.taskMsg({ id: 't1', hand: 'owner', state: 'awaiting_owner' });
  assert.equal(s.stage().getAttribute('data-other'), 'owner');
  assert.ok(s.q('.hands-extra .glove'));
  assert.equal(s.q('.hands-extra .glove').dataset.side, 'agent');
  assert.deepEqual(s.held(), ['owner']);
  s.q('.hands-take-back').click();
  assert.deepEqual(s.sent.at(-1), { type: 'take_back', id: 't1' });
  s.taskMsg({ id: 't1', hand: 'friend', state: 'taken_back' });
  assert.equal(s.q('.hands-extra .glove'), null);
  assert.deepEqual(s.held(), ['friend']);
  assert.equal(s.q('.hands-take-back'), null);
  assert.equal(s.q('.hands-card').hasAttribute('inert'), false);
});

test('Take it back is offered in every moment where the card is not in the friend\'s hand; "Don\'t send it" while it waits', () => {
  for (const [hand, state, label] of [['agent', 'working', 'Take it back'], ['owner', 'awaiting_owner', 'Take it back'], ['friend', 'waiting', "Don't send it"]]) {
    const s = setup({ task: { id: 'x', cardId: 'trip-plan', hand, state, reason: 'owner_off', versions: [] } });
    assert.equal(s.q('.hands-take-back')?.textContent, label, state);
    s.q('.hands-take-back').click();
    assert.deepEqual(s.sent, [{ type: 'take_back', id: 'x' }], state);
  }
  for (const state of ['question', 'done', 'taken_back']) {
    const s = setup({ task: { id: 'x', cardId: 'trip-plan', hand: 'friend', state, versions: [{ n: 1, text: 'x' }] } });
    assert.equal(s.q('.hands-take-back'), null, state);
  }
});

test('"Still with you": the agent\'s glove grey', () => {
  const s = setup({ task: { id: 'x', cardId: 'trip-plan', hand: 'friend', state: 'waiting', reason: 'sharing_off', versions: [] } });
  const far = s.q('.slot').querySelector('.glove');
  assert.equal(far.dataset.side, 'agent');
  assert.equal(far.vars.get('--glove-line'), '#c7c7cc'); // the "off" set of tokens.mjs
});

test('one question: "Sam\'s agent asks", a place to answer, and "Pass it back"; an empty answer sends nothing', () => {
  const s = setup({ task: { id: 'x', cardId: 'trip-plan', hand: 'friend', state: 'question', question: 'Which dates?', versions: [] } });
  assert.equal(s.q('.hands-slip-text').textContent, "Sam's agent asks");
  assert.equal(s.q('.hands-question').textContent, 'Which dates?');
  const box = s.q('.hands-answer');
  assert.equal(box.getAttribute('aria-labelledby'), `${s.q('.hands-slip-text').id} ${s.q('.hands-question').id}`);
  s.q('.hands-pass-back').click();
  assert.equal(s.sent.length, 0);
  assert.equal(box.getAttribute('aria-invalid'), 'true');
  box.value = ' May 3 to 5 ';
  box.fire('input');
  s.q('.hands-pass-back').click();
  assert.deepEqual(s.sent, [{ type: 'answer', id: 'x', text: 'May 3 to 5' }]);
});

test('the question is text: markup in it stays words', () => {
  const s = setup({ task: { id: 'x', cardId: 'trip-plan', hand: 'friend', state: 'question', question: '<img src=x onerror=alert(1)>', versions: [] } });
  const q = s.q('.hands-question');
  assert.equal(q.textContent, '<img src=x onerror=alert(1)>');
  assert.equal(q.kids.length, 1);
  assert.equal(q.kids[0].tag, '#text');
});

test('back with you: turned over, the piece with "Done in 3 minutes."', () => {
  const s = setup({ task: { id: 'x', cardId: 'trip-plan', hand: 'friend', state: 'done', versions: [{ n: 1, title: 'Your trip plan', text: 'Day 1.', tookSeconds: 180 }] } });
  assert.equal(s.stage().getAttribute('data-face'), 'b');
  // #1791 (Dee): "Done in …" is one grey line under the heading, outside the card; the card's back holds the version
  // line, the piece and its buttons.
  assert.equal(s.q('.hands-took').textContent, 'Done in 3 minutes.');
  assert.equal(s.q('.hands-took').hidden, false);
  assert.equal(s.q('.took'), null);
  const kids = s.q('.hands').kids.map((k) => k.getAttribute?.('class'));
  assert.equal(kids[kids.indexOf('hands-heading') + 1], 'hands-took');
  assert.equal(s.q('.hands-took').parentNode, s.q('.hands')); // on the table, not on the card's back
  assert.equal(s.q('.hands-heading').textContent, 'Back with you');
});

test('#1791: no "Done in" line while no piece shows, nor when its time is not known', () => {
  const s = setup();
  assert.equal(s.q('.hands-took').hidden, true);
  const t = setup({ task: { id: 'x', cardId: 'trip-plan', hand: 'friend', state: 'done', versions: [{ n: 1, title: 'Your trip plan', text: 'Day 1.', tookSeconds: null }] } });
  assert.equal(t.q('.hands-took').hidden, true);
  assert.equal(t.q('.hands-took').textContent, '');
});

test('not done: the cause on a pale red slip and "Pass it again", which passes the same words with a new id', () => {
  const s = setup({ agreed: TERMS_DATE });
  s.q('.pass').click();
  s.taskMsg({ id: 't1', hand: 'friend', state: 'not_done', cause: { code: 'limit_time' } });
  assert.equal(s.q('.hands-slip').getAttribute('data-tone'), 'red');
  assert.equal(s.q('.hands-slip-text').textContent, 'It took longer than the 60 minutes Sam allows for one task.');
  assert.equal(s.q('.hands-pass').hidden, true);
  s.q('.hands-pass-again').click();
  assert.equal(s.sent.length, 2);
  assert.deepEqual({ ...s.sent[1], id: 'same' }, { ...s.sent[0], id: 'same' });
  assert.notEqual(s.sent[1].id, s.sent[0].id);
});

test('paused: a card the pause ended says so on its slip, and "Pass it again" waits for a new check', () => {
  const s = setup({ paused: true });
  s.q('.pass').click();
  s.taskMsg({ id: 't1', hand: 'friend', state: 'not_done', cause: { code: 'paused' } });
  assert.equal(s.q('.hands-slip-text').textContent, "The six-word check did not pass, so your cards can't go. Ask Sam to check with you again.");
  assert.equal(s.q('.hands-pass-again'), null);
  s.h.receive({ type: 'presence', reachable: true, sharingOn: true, paused: false, ownerName: 'Sam' });
  assert.equal(s.q('.hands-pass-again').textContent, 'Pass it again');
});

test('declined and stopped: front side up with the slip; the friend changes the card and passes it again', () => {
  const s = setup({ agreed: TERMS_DATE });
  s.q('.pass').click();
  s.taskMsg({ id: 't1', hand: 'friend', state: 'not_done', cause: { code: 'declined' } });
  // Dee, 3.3: "Back with you: not done", the cause on the slip and nothing else on it, the card's own Pass button.
  assert.equal(s.q('.hands-heading').textContent, 'Back with you: not done');
  assert.equal(s.q('.hands-heading').hidden, false);
  assert.equal(s.q('.hands-slip').getAttribute('data-tone'), 'red');
  assert.equal(s.q('.hands-slip').textContent, 'Sam declined.');
  assert.equal(s.q('.hands-pass-again'), null);
  assert.equal(s.q('.hands-slip-text').textContent, 'Sam declined.');
  assert.equal(s.stage().getAttribute('data-face'), 'f');
  assert.equal(s.q('.hands-card').hasAttribute('inert'), false);
  assert.equal(s.q('.hands-pass').hidden, false);
  s.q('.pass').click();
  assert.equal(s.sent.length, 2);
  assert.equal(s.sent[1].id, 't2');
  s.taskMsg({ id: 't2', hand: 'friend', state: 'not_done', cause: { code: 'agent_stopped' } });
  assert.equal(s.q('.hands-slip-text').textContent, "Sam's agent stopped before it finished. Pass the card again.");
});

test('the cost limit: the card is the friend\'s to change, under its heading, passed again with its own button', () => {
  const s = setup({ agreed: TERMS_DATE });
  s.q('.pass').click();
  s.taskMsg({ id: 't1', hand: 'friend', state: 'not_done', cause: { code: 'limit_cost' } });
  assert.equal(s.q('.hands-heading').textContent, 'Back with you: not done');
  assert.equal(s.q('.hands-slip-text').textContent, 'This was more work than Sam allows for one card. Ask for something smaller and pass it again.');
  assert.equal(s.q('.hands-pass-again'), null);
  assert.equal(s.q('.hands-pass').hidden, false);
  assert.equal(s.q('.hands-card').hasAttribute('inert'), false);
  s.q('.pass').click();
  assert.equal(s.sent.length, 2);
});

test('a pass the owner\'s computer refused: the card is the friend\'s again', () => {
  const s = setup();
  s.q('.pass').click();
  assert.deepEqual(s.held(), ['agent']);
  s.h.receive({ type: 'error', replyTo: 't1', code: 'bad_state' });
  assert.deepEqual(s.held(), ['friend']);
  assert.equal(s.q('.hands-card').hasAttribute('inert'), false);
});

test('a task of another card, or another task, changes nothing', () => {
  const s = setup();
  s.q('.pass').click();
  s.taskMsg({ id: 'other', hand: 'owner', state: 'awaiting_owner' });
  assert.deepEqual(s.held(), ['agent']);
  assert.equal(s.q('.hands-heading').textContent, '');
});

test('no owner name: "your friend" in every line; no letter', () => {
  const s = setup({ ownerName: null, task: { id: 'x', cardId: 'trip-plan', hand: 'owner', state: 'awaiting_owner', versions: [] } });
  assert.equal(s.q('.hands-heading').textContent, 'Your friend has it');
  assert.equal(s.q('.hands-line').textContent, 'It starts when your friend says yes. You can close this page.');
});

test('focus: a button that went with its moment hands focus to the new moment\'s heading, or to the same action', () => {
  const s = setup({ task: { id: 'x', cardId: 'trip-plan', hand: 'agent', state: 'working', versions: [] } });
  s.q('.hands-take-back').focus();
  s.taskMsg({ id: 'x', hand: 'friend', state: 'taken_back' });
  // taken back has no heading: focus goes to "‹ All cards"
  assert.equal(s.doc.activeElement, s.q('.hands-back'));
  const t = setup({ task: { id: 'x', cardId: 'trip-plan', hand: 'agent', state: 'working', versions: [] } });
  t.q('.hands-take-back').focus();
  t.taskMsg({ id: 'x', hand: 'friend', state: 'waiting', reason: 'owner_off' });
  // the same action under its other label ("Don't send it") keeps the focus
  assert.equal(t.doc.activeElement, t.q('.hands-take-back'));
  t.taskMsg({ id: 'x', hand: 'friend', state: 'question', question: 'q' });
  assert.equal(t.doc.activeElement, t.q('.hands-heading'));
});
