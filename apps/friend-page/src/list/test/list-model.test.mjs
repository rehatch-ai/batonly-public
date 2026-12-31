// The list's words and screens (C33), with and without the owner's name.
import test from 'node:test';
import assert from 'node:assert/strict';
import { createListState, screen, step } from '../list-model.mjs';
import { OPEN_WORDS, listWords } from '../strings.mjs';
import { CARDS_MSG, OFF, ON, SHARING_OFF } from './harness.mjs';

test("Dee's words, with the owner's name", () => {
  const w = listWords('Sam');
  assert.equal(w.agentName, "Sam's agent");
  assert.equal(w.question, 'What can it do for you?');
  assert.equal(w.somethingElse, 'Something else');
  assert.equal(w.taskLine, "Pick one. Sam's agent does it on Sam's computer, and the result comes back here. Sam and the AI company the agent uses can see what you send.");
  assert.equal(w.bottomLine, '');
  assert.equal(w.terms, 'Terms');
  assert.equal(w.offNoCards, "Sam's agent is off right now. This page keeps trying, so you can leave it open.");
  assert.equal(w.connecting, "Connecting to Sam's agent. This usually takes less than a minute. Then you can ask it for something, and the result comes back to this page.");
  assert.equal(w.offWaiting, "Sam's agent is off right now. The cards show here when it is back on.");
  assert.equal(w.offTop, "Sam's agent is off right now.");
  assert.equal(w.appOnly, 'This link only works in the Batonly app. Ask Sam how to get it.');
});

test('without a name: "your friend" and "your friend\'s agent", in every sentence', () => {
  for (const name of [null, undefined, '', '  ']) {
    const w = listWords(name);
    assert.equal(w.agentName, "Your friend's agent");
    assert.equal(w.taskLine, "Pick one. Your friend's agent does it on your friend's computer, and the result comes back here. Your friend and the AI company the agent uses can see what you send.");
    assert.equal(w.bottomLine, '');
    assert.equal(w.offNoCards, "Your friend's agent is off right now. This page keeps trying, so you can leave it open.");
    assert.equal(w.connecting, "Connecting to your friend's agent. This usually takes less than a minute. Then you can ask it for something, and the result comes back to this page.");
    assert.equal(w.offWaiting, "Your friend's agent is off right now. The cards show here when it is back on.");
    assert.equal(w.offTop, "Your friend's agent is off right now.");
    assert.equal(w.appOnly, 'This link only works in the Batonly app. Ask your friend how to get it.');
    for (const s of Object.values(w)) assert.doesNotMatch(String(s), /Sam|computer is off/);
  }
});

test('the friend\'s page never says the computer is off', () => {
  for (const n of ['Sam', null]) for (const s of Object.values(listWords(n))) assert.doesNotMatch(String(s), /computer is off/i);
});

test('no word of the list is OPEN (Dee gave the lost-data screen on 15 Dec, C39)', () => {
  assert.deepEqual(OPEN_WORDS, []);
});

test('a link the page cannot read: Dee\'s title and sentence, always "your friend" (C67, C39)', () => {
  for (const n of ['Sam', null]) {
    assert.deepEqual(screen(createListState({ ownerName: n, ending: 'link.bad' })), {
      kind: 'sentence', code: 'link.bad', title: "This link can't be opened",
      text: 'It is incomplete or too old. Ask your friend to send it again, or to copy a new one.',
    });
  }
});

test('refused (C39): a page still waiting ends on any code it has a screen for; a friend who is in only on removed or replaced', () => {
  const waiting = createListState({ ownerName: 'Sam' });
  for (const code of ['invite.link_used', 'invite.used_up', 'invite.link_withdrawn', 'invite.link_expired', 'invite.removed', 'invite.replaced', 'invite.bad_accept', 'invite.agent_busy']) {
    assert.equal(step(waiting, { type: 'refused', code }).ending, code, code);
  }
  assert.equal(step(waiting, { type: 'refused', code: 'invite.not_admitted' }).ending, null, 'no screen: nothing changes');
  const inside = step(waiting, CARDS_MSG);
  for (const code of ['invite.link_used', 'invite.used_up', 'invite.link_withdrawn', 'invite.link_expired', 'invite.bad_accept', 'invite.agent_busy']) {
    assert.equal(step(inside, { type: 'refused', code }).ending, null, `${code} does not end a friend who is in`);
  }
  for (const code of ['invite.removed', 'invite.replaced']) assert.equal(step(inside, { type: 'refused', code }).ending, code);
  // Ended stays ended: a later refusal or list changes nothing.
  const removed = step(inside, { type: 'refused', code: 'invite.removed' });
  assert.equal(step(removed, { type: 'refused', code: 'invite.replaced' }).ending, 'invite.removed');
  assert.equal(screen(step(removed, CARDS_MSG)).title, "Sam's agent isn't lent to you any more");
});

test('first open: nothing yet; nothing back in time: the agent is off (N5)', () => {
  let s = createListState({ ownerName: 'Sam' });
  assert.deepEqual(screen(s), { kind: 'sentence', code: 'connecting', text: "Connecting to Sam's agent. This usually takes less than a minute. Then you can ask it for something, and the result comes back to this page." });
  s = step(s, { type: 'nothing_came_back' });
  assert.equal(screen(s).text, "Sam's agent is off right now. This page keeps trying, so you can leave it open.");
});

test('computer off and sharing off read the same one sentence', () => {
  const a = screen(step(createListState({ ownerName: 'Sam' }), OFF));
  const b = screen(step(createListState({ ownerName: 'Sam' }), SHARING_OFF));
  assert.deepEqual(a, b);
  assert.equal(a.kind, 'sentence');
});

test('the list: one row per card, "Something else" last when on, the bottom line', () => {
  const s = step(step(createListState({ ownerName: 'Sam' }), ON), CARDS_MSG);
  const v = screen(s);
  assert.equal(v.kind, 'list');
  assert.equal(v.agentName, "Sam's agent");
  assert.equal(v.question, 'What can it do for you?');
  assert.deepEqual(v.rows.map((r) => r.title), ['Plan a trip', 'Summarise a document', 'Something else']);
  assert.equal(v.taskLine, "Pick one. Sam's agent does it on Sam's computer, and the result comes back here. Sam and the AI company the agent uses can see what you send.");
  assert.equal(v.bottomLine, '');
  assert.equal(v.dot, 'on');
  assert.equal(v.offLine, '');
  const without = screen(step(s, { ...CARDS_MSG, somethingElse: false }));
  assert.deepEqual(without.rows.map((r) => r.title), ['Plan a trip', 'Summarise a document']);
});

test('the owner lends nothing on this link (#861; Dee, 16 Dec): her two sentences in the rows\' place, no button, in both name forms', () => {
  const nothing = { type: 'cards', cards: [], somethingElse: false };
  for (const [name, line] of [
    ['Sam', "Sam's agent offers nothing on this link. Ask Sam to switch something on and send you a new link."],
    [null, "Your friend's agent offers nothing on this link. Ask your friend to switch something on and send you a new link."],
  ]) {
    const v = screen(step(step(createListState({ ownerName: name }), { ...ON, ownerName: name }), nothing));
    assert.equal(v.kind, 'list', 'never blank: the agent, the line, the bottom line');
    assert.deepEqual(v.rows, []);
    assert.equal(v.question, '');
    assert.equal(v.nothingLine, line);
    assert.equal('checkAgain' in v, false, 'no button');
  }
  // "Something else" alone is something lent: the list, no line.
  const v = screen(step(step(createListState({ ownerName: 'Sam' }), ON), { ...nothing, somethingElse: true }));
  assert.deepEqual(v.rows.map((r) => r.title), ['Something else']);
  assert.equal(v.question, 'What can it do for you?');
  assert.equal(v.nothingLine, '');
  // The access ran out or was taken back: nothing is offered, and the page does not ask for a new link.
  const ended = screen(step(step(createListState({ ownerName: 'Sam' }), ON), { ...nothing, grantEnded: true }));
  assert.equal(ended.nothingLine, '');
  // The cards come later: the line goes.
  const later = screen(step(step(step(createListState({ ownerName: 'Sam' }), ON), nothing), CARDS_MSG));
  assert.equal(later.nothingLine, '');
  assert.equal(later.rows.length, 3);
});

test('what came cannot be read (#861, case 2; Dee, 16 Dec): her sentence and "Try again", in both name forms', () => {
  for (const [name, text] of [
    ['Sam', "This page can't read what Sam's agent sent. Sam may need to update Batonly. Tell Sam, then try again."],
    [null, "This page can't read what your friend's agent sent. Your friend may need to update Batonly. Tell your friend, then try again."],
  ]) {
    const v = screen(step(step(createListState({ ownerName: name }), { ...ON, ownerName: name }), { type: 'unreadable', code: 'card_verify' }));
    assert.deepEqual(v, { kind: 'sentence', code: 'unreadable', text, tryAgain: 'Try again' });
  }
  // No list CARDS_LATE_MS after the owner's computer answered: the same screen.
  const late = step(step(createListState({ ownerName: 'Sam' }), ON), { type: 'cards_late' });
  assert.equal(screen(late).code, 'unreadable');
  assert.equal(late.unreadable, 'cards_late');
  // Before the owner's computer answered, `cards_late` is not the page's to say: still waiting.
  assert.equal(screen(step(createListState({ ownerName: 'Sam' }), { type: 'cards_late' })).code, 'connecting');
  // The list comes after all: it shows, and the sentence goes.
  assert.equal(screen(step(late, CARDS_MSG)).kind, 'list');
  // A list already drawn stays when a later card cannot be read.
  const shown = step(step(step(createListState({ ownerName: 'Sam' }), ON), CARDS_MSG), { type: 'unreadable', code: 'bad_shape' });
  assert.equal(screen(shown).kind, 'list');
  // The agent off says so first; an ending wins over both.
  assert.equal(screen(step(step(createListState({ ownerName: 'Sam' }), OFF), { type: 'unreadable', code: 'x' })).code, 'agent_off');
});

test('the list comes by itself when the agent is back', () => {
  let s = step(createListState({ ownerName: 'Sam' }), OFF);
  assert.equal(screen(s).kind, 'sentence');
  s = step(step(s, ON), CARDS_MSG);
  assert.equal(screen(s).kind, 'list');
});

test('no device code or agent identifier shows: a row needs a title, and never shows its ID', () => {
  const s = step(createListState({ ownerName: 'Sam' }), {
    type: 'cards',
    ownerName: 'Sam',
    agentId: 'shared-hermes-pc',
    cards: [{ id: 'shared-hermes-pc' }, { id: 'x', title: '  ' }, { id: 'ok', title: 'Plan a trip' }, { id: 'ok', title: 'Again' }, null, 'str'],
    somethingElse: false,
  });
  const v = screen(s);
  assert.deepEqual(v.rows.map((r) => r.title), ['Plan a trip']);
  assert.doesNotMatch(JSON.stringify({ ...v, rows: v.rows.map((r) => r.title) }), /shared-hermes-pc/);
});

test('the name the owner sends wins; null means no name', () => {
  let s = step(createListState({ ownerName: 'Sam' }), CARDS_MSG);
  s = step(s, { ...CARDS_MSG, ownerName: 'Samuel' });
  assert.equal(screen(s).agentName, "Samuel's agent");
  s = step(s, { ...CARDS_MSG, ownerName: null });
  assert.equal(screen(s).agentName, "Your friend's agent");
});

test('a friend already in, agent off: the kept list, with one line at the top and a grey dot', () => {
  let s = createListState({ ownerName: 'Sam', kept: CARDS_MSG });
  let v = screen(s);
  assert.equal(v.kind, 'list');
  assert.equal(v.dot, null, 'no dot until the page knows');
  assert.equal(v.offLine, '');
  s = step(s, OFF);
  v = screen(s);
  assert.equal(v.dot, 'off');
  assert.equal(v.offLine, "Sam's agent is off right now.");
  s = step(s, ON);
  assert.equal(screen(s).dot, 'on');
  assert.equal(screen(s).offLine, '');
  s = step(createListState({ ownerName: null, kept: CARDS_MSG }), { type: 'nothing_came_back' });
  assert.equal(screen(s).offLine, "Your friend's agent is off right now.");
});

test('the dot is never grey without the off line (Dee, 15 Dec), over every order of events', () => {
  const events = [ON, OFF, SHARING_OFF, CARDS_MSG, { type: 'nothing_came_back' }, { type: 'link_expired' }, { ...ON, ownerName: null }];
  const starts = [() => createListState({ ownerName: 'Sam' }), () => createListState({ ownerName: 'Sam', kept: CARDS_MSG })];
  let seen = 0;
  const walk = (s, depth) => {
    const v = screen(s);
    if (v.kind === 'list') {
      seen++;
      assert.equal(v.dot === 'off', v.offLine !== '', JSON.stringify(v));
      if (v.dot === null) assert.equal(v.offLine, '');
    }
    if (depth === 0) return;
    for (const e of events) walk(step(s, e), depth - 1);
  };
  for (const st of starts) walk(st(), 4);
  assert.ok(seen > 1000);
});

test('the link runs out while waiting: the page stops; a friend already in is not stopped', () => {
  let s = step(createListState({ ownerName: 'Sam' }), OFF);
  s = step(s, { type: 'link_expired' });
  assert.deepEqual(screen(s), { kind: 'sentence', code: 'invite.link_expired', title: 'This link has run out', text: 'Ask Sam for a new one.' });
  s = step(s, CARDS_MSG);
  assert.equal(screen(s).kind, 'sentence', 'a late list does not bring an ended link back');
  const inAlready = step(step(createListState({ ownerName: 'Sam' }), CARDS_MSG), { type: 'link_expired' });
  assert.equal(screen(inAlready).kind, 'list');
  const noName = step(createListState({}), { type: 'link_expired' });
  assert.equal(screen(noName).text, 'Ask your friend for a new one.');
});
