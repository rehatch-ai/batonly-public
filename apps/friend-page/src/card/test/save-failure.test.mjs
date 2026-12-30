// #46: with onSave (the desktop app), Save hands the file to it and a real failure says so under the buttons; cancelling
// says nothing. The friend's own page (no onSave) still uses the browser download link.
import test from 'node:test';
import assert from 'node:assert/strict';
import { mountPiece } from '../piece-view.mjs';
import { createFakeDocument } from './fake-dom.mjs';

const v1 = { n: 1, title: 'Your trip plan', text: 'Day 1: arrive.', tookSeconds: 180 };
const tick = () => new Promise((r) => setTimeout(r, 0));

test('onSave gets the file; a resolved save says nothing and a failed save shows the message', async () => {
  const { container } = createFakeDocument();
  const saved = [];
  let fail = false;
  mountPiece(container, { id: 't1', versions: [v1] }, {
    onSave: (file) => {
      saved.push(file);
      return fail ? Promise.reject({ code: 'save_failed' }) : Promise.resolve(true);
    },
  });
  const back = () => container.kids[0];
  const line = () => back().querySelector('.save-failed');
  assert.equal(line(), null);
  back().querySelector('.save').click();
  await tick();
  assert.deepEqual(saved, [{ name: 'Your trip plan.txt', type: 'text/plain;charset=utf-8', text: 'Day 1: arrive.' }]);
  assert.equal(line(), null);

  fail = true;
  back().querySelector('.save').click();
  await tick();
  assert.equal(line().getAttribute('role'), 'status');
  assert.equal(line().textContent, "The piece couldn't be saved.");

  fail = false;
  back().querySelector('.save').click();
  await tick();
  assert.equal(line(), null);
});

test('a cancelled save resolves false and says nothing', async () => {
  const { container } = createFakeDocument();
  mountPiece(container, { id: 't1', versions: [v1] }, { onSave: () => Promise.resolve(false) });
  container.kids[0].querySelector('.save').click();
  await tick();
  assert.equal(container.kids[0].querySelector('.save-failed'), null);
});

test('dialog_open shows that another dialog is open, not that saving failed', async () => {
  const { container } = createFakeDocument();
  mountPiece(container, { id: 't1', versions: [v1] }, { onSave: () => Promise.reject({ code: 'dialog_open' }) });
  const back = container.kids[0];
  back.querySelector('.save').click();
  await tick();
  const line = back.querySelector('.save-failed');
  assert.equal(line.textContent, 'Another confirmation is open. Answer it first, then try again.');
  assert.notEqual(line.textContent, "The piece couldn't be saved.");
});
