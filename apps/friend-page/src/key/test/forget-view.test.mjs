// "Forget this browser" on the page (C32): the link, the question, Cancel, Escape, Forget once, the last sentence.
import test from 'node:test';
import assert from 'node:assert/strict';
import { makeDocument } from './fake-dom.mjs';
import { mountForget, showForgotten } from '../forget-view.mjs';
import { FORGOTTEN } from '../strings.mjs';

function setUp({ ownerName = 'Sam', onForget = async () => {} } = {}) {
  const doc = makeDocument();
  const page = doc.createElement('main');
  doc.body.append(page);
  const list = doc.createElement('ul');
  const line = doc.createElement('p');
  line.append(doc.createTextNode(`${ownerName ?? 'Your friend'} can see what you send. `));
  const terms = doc.createElement('a');
  terms.textContent = 'Terms';
  line.append(terms);
  page.append(list, line);
  const view = mountForget({ line, page, ownerName, onForget });
  const ask = () => page.find((n) => n.getAttribute('class') === 'forget-ask');
  const button = (text) => ask()?.find((n) => n.tagName === 'BUTTON' && n.textContent === text) ?? null;
  return { doc, page, line, terms, view, ask, button };
}

test('the link stands after Terms, in the same line, and is a button', () => {
  const { line, terms, view } = setUp();
  const kids = line.children;
  assert.equal(kids[kids.length - 1], view.link);
  assert.equal(kids[kids.length - 2], terms);
  assert.equal(view.link.textContent, 'Forget this browser');
  assert.equal(view.link.getAttribute('type'), 'button');
});

test('pressing it does not act: the line is replaced by the question, with Forget and Cancel', () => {
  let forgot = 0;
  const { doc, line, ask, button, view } = setUp({ onForget: async () => { forgot++; } });
  view.link.click();
  assert.equal(forgot, 0);
  assert.equal(line.hidden, true, 'the bottom line is hidden (out of the tab order)');
  assert.equal(ask().find((n) => n.tagName === 'P').textContent,
    'This removes your cards from this browser. To come back you need a new link from Sam.');
  assert.ok(button('Forget'));
  assert.ok(button('Cancel'));
  assert.equal(line.nextSibling, ask(), 'in the line\'s place');
  assert.equal(doc.activeElement, button('Cancel'), 'focus on the safe choice');
  assert.equal(ask().getAttribute('role'), 'group');
  assert.equal(ask().getAttribute('aria-labelledby'), ask().find((n) => n.tagName === 'P').id);
  view.link.click(); // a second press while it shows changes nothing
  assert.equal(line.parentNode.children.filter((n) => n.getAttribute('class') === 'forget-ask').length, 1);
});

test('with no name: "... a new link from your friend."', () => {
  const { ask, view } = setUp({ ownerName: null });
  view.link.click();
  assert.equal(ask().find((n) => n.tagName === 'P').textContent,
    'This removes your cards from this browser. To come back you need a new link from your friend.');
});

test('Cancel puts the line back and the focus on the link', () => {
  const { doc, line, ask, button, view } = setUp();
  view.link.click();
  button('Cancel').click();
  assert.equal(ask(), null);
  assert.equal(line.hidden, false);
  assert.equal(doc.activeElement, view.link);
});

test('Escape does what Cancel does', () => {
  const { doc, line, ask, button, view } = setUp();
  view.link.click();
  const e = button('Forget').dispatch('keydown', { key: 'Escape' });
  assert.equal(e.defaultPrevented, true);
  assert.equal(ask(), null);
  assert.equal(line.hidden, false);
  assert.equal(doc.activeElement, view.link);
});

test('Forget runs once, even when pressed again while it works, then the page reads one sentence', async () => {
  let calls = 0;
  let finish;
  const { doc, page, ask, button, view } = setUp({ onForget: () => { calls++; return new Promise((ok) => { finish = ok; }); } });
  view.link.click();
  const yes = button('Forget');
  yes.click();
  yes.click();
  button('Cancel').click(); // Cancel is off while it works
  assert.equal(calls, 1);
  assert.equal(yes.disabled, true);
  assert.equal(ask().getAttribute('aria-busy'), 'true');
  finish();
  await new Promise((r) => setImmediate(r));
  assert.equal(page.children.length, 1);
  assert.equal(page.textContent, FORGOTTEN);
  assert.equal(page.textContent, 'Your cards are gone from this browser. You can close this page.');
  assert.equal(doc.activeElement, page.children[0]);
});

test('a wipe that failed leaves the question with Forget only (the keys are already dropped), to try again', async () => {
  let calls = 0;
  const { doc, page, line, ask, button, view } = setUp({ onForget: async () => { calls++; if (calls === 1) throw new Error('wipe.incomplete'); } });
  view.link.click();
  button('Forget').click();
  await new Promise((r) => setImmediate(r));
  assert.ok(ask());
  assert.equal(button('Forget').disabled, false);
  assert.equal(button('Cancel'), null, 'no way back to a list with no keys');
  assert.equal(ask().getAttribute('aria-busy'), null);
  assert.equal(doc.activeElement, button('Forget'));
  assert.notEqual(page.textContent, FORGOTTEN);
  button('Forget').dispatch('keydown', { key: 'Escape' });
  assert.ok(ask(), 'Escape does not go back either');
  assert.equal(line.hidden, true);
  button('Forget').click();
  await new Promise((r) => setImmediate(r));
  assert.equal(calls, 2);
  assert.equal(page.textContent, FORGOTTEN);
});

test('the hidden line carries the marker forget.css hides, and loses it on Cancel', () => {
  const { line, button, view } = setUp();
  view.link.click();
  assert.equal(line.getAttribute('data-forget-hidden'), '');
  button('Cancel').click();
  assert.equal(line.getAttribute('data-forget-hidden'), null);
});

test('the owner\'s name is text, never markup', () => {
  const { ask, view } = setUp({ ownerName: '<img src=x onerror=alert(1)>' });
  view.link.click();
  const p = ask().find((n) => n.tagName === 'P');
  assert.equal(p.children.length, 0);
  assert.match(p.textContent, /<img src=x onerror=alert\(1\)>\.$/);
});

test('another tab forgot: showForgotten replaces the page', () => {
  const { page } = setUp();
  showForgotten(page);
  assert.equal(page.textContent, FORGOTTEN);
});

test('destroy takes the link and any question away', () => {
  const { line, ask, view } = setUp();
  view.link.click();
  view.destroy();
  assert.equal(ask(), null);
  assert.equal(line.hidden, false);
  assert.equal(line.children.includes(view.link), false);
});
