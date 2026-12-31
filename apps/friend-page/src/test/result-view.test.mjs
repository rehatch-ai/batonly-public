// The result view on a small fake page: task states, result files listed and
// downloaded under safe names, the page's limits, and every refusal shown.
import test from 'node:test';
import assert from 'node:assert/strict';

import { mountResult, saveResultFile } from '../result/view.mjs';
import { createFakeDocument } from './result-fake-dom.mjs';
import { createTaskRunStub } from './result-task-run-stub.mjs';

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));
const record = (state, resultFiles = [], more = {}) => ({
  friend_id: 'friend-1',
  task_id: 'task-1',
  state,
  input_files: ['notes.txt'],
  result_files: resultFiles,
  exit_code: state === 'succeeded' ? 0 : null,
  error: null,
  ...more,
});

test('each task state is drawn with its own heading and line, and updates in place', () => {
  const { doc, container } = createFakeDocument();
  const view = mountResult(container, { record: record('queued'), ownerName: 'Alex' });
  assert.equal(container.querySelector('.result-heading').textContent, 'Waiting to start');
  assert.equal(container.querySelector('.result-line').textContent, 'The result comes back here when it is done.');
  assert.equal(container.querySelector('.result-files').hidden, true);

  const expected = {
    running: ["Alex's agent has it", 'The result comes back here when it is done.'],
    succeeded: ['Done', ''],
    failed: ['Not done', "Alex's agent couldn't finish this task."],
    timed_out: ['Not done', 'It took longer than the time allowed.'],
    stopped: ['Stopped', 'This task was stopped before it finished.'],
    killed: ['Stopped', 'This task was stopped before it finished.'],
  };
  for (const [state, [heading, line]] of Object.entries(expected)) {
    view.update(record(state));
    assert.equal(container.querySelector('.result-heading').textContent, heading, state);
    const lineEl = container.querySelector('.result-line');
    assert.equal(lineEl.textContent, line, state);
    assert.equal(lineEl.hidden, line === '', state);
    assert.equal(container.querySelector('.result-files').hidden, true, state);
  }
  const headingEl = container.querySelector('.result-heading');
  view.update(record('running'));
  assert.equal(container.querySelector('.result-heading'), headingEl, 'the same heading element is reused');
  view.destroy();
  assert.equal(container.textContent, '');
  assert.equal(doc.body.kids.length, 0);
});

test('done result files are listed with sizes and downloaded under their safe names', async () => {
  const { doc, events, container } = createFakeDocument();
  const stub = createTaskRunStub({
    records: [record('succeeded', ['nested/report.txt', 'run.sh'])],
    files: { 'nested/report.txt': 'hello from task', 'run.sh': 'echo nope' },
  });
  const view = mountResult(container, {
    record: stub.readRecord('task-1'),
    ownerName: 'Alex',
    sizes: { 'nested/report.txt': 15 },
    loadResultFile: (path, opts) => stub.loadResultFile(path, opts),
  });
  assert.equal(container.querySelector('.result-files').hidden, false);
  assert.equal(container.querySelector('.result-files-heading').textContent, 'Result files');
  const names = container.querySelectorAll('.result-file-name').map((n) => n.textContent);
  assert.deepEqual(names, ['nested/report.txt', 'run.sh']);
  const sizes = container.querySelectorAll('.result-file-size');
  assert.equal(sizes[0].textContent, '15 bytes');
  assert.equal(sizes[0].hidden, false);
  assert.equal(sizes[1].hidden, true);

  const buttons = container.querySelectorAll('.result-download');
  assert.deepEqual(buttons.map((b) => b.textContent), ['Download', 'Download']);
  assert.ok(!buttons[0].hasAttribute('disabled'));
  buttons[0].click();
  assert.deepEqual(buttons[0].textContent, 'Downloading…');
  assert.ok(buttons[0].hasAttribute('disabled'));
  await flush();

  assert.deepEqual(stub.loadCalls, ['nested/report.txt']);
  assert.equal(events.downloads.length, 1);
  assert.equal(events.downloads[0].name, 'report.txt');
  assert.match(events.downloads[0].href, /^blob:fake\//);
  assert.equal(events.created.length, 1);
  assert.equal(events.created[0].parts[0].byteLength, 15);
  assert.equal(view.screen().files[0].state, 'saved');
  assert.equal(view.screen().files[0].said, 'Saved.');
  assert.equal(container.querySelectorAll('.result-file-said')[0].textContent, 'Saved.');

  // A second file with a script extension is saved with .txt added.
  buttons[1].click();
  await flush();
  assert.equal(events.downloads.length, 2);
  assert.equal(events.downloads[1].name, 'run.sh.txt');
  assert.deepEqual(stub.loadCalls, ['nested/report.txt', 'run.sh']);

  // Blob URLs are revoked after the short delay.
  for (const fn of events.timers) fn();
  assert.deepEqual(events.revoked, ['blob:fake/1', 'blob:fake/2']);
  assert.equal(doc.body.kids.length, 0);
});

test('onSave receives the bytes and safe name instead of making a link', async () => {
  const { events, container } = createFakeDocument();
  const saved = [];
  const stub = createTaskRunStub({
    records: [record('succeeded', ['notes.json'])],
    files: { 'notes.json': '{"a":1}' },
  });
  mountResult(container, {
    record: stub.readRecord('task-1'),
    loadResultFile: stub.loadResultFile,
    onSave: async (file) => { saved.push(file); },
  });
  container.querySelector('.result-download').click();
  await flush();
  assert.equal(saved.length, 1);
  assert.equal(saved[0].name, 'notes.json');
  assert.equal(saved[0].type, 'application/octet-stream');
  assert.equal(new TextDecoder().decode(saved[0].bytes), '{"a":1}');
  assert.equal(events.downloads.length, 0);

  const view2 = mountResult(container, {
    record: stub.readRecord('task-1'),
    loadResultFile: stub.loadResultFile,
    onSave: async () => false,
  });
  container.querySelector('.result-download').click();
  await flush();
  assert.deepEqual([view2.screen().files[0].state, view2.screen().files[0].said], ['refused', "This file couldn't be downloaded."]);
});

test('unsafe names are shown as refused and never loaded or saved', async () => {
  const { events, container } = createFakeDocument();
  const calls = [];
  const view = mountResult(container, {
    record: record('succeeded', ['../x', 'report.txt']),
    loadResultFile: async (path) => { calls.push(path); return new Uint8Array([1]); },
  });
  const rows = container.querySelectorAll('.result-file');
  assert.equal(rows.length, 2);
  assert.equal(rows[0].getAttribute('data-state'), 'refused');
  assert.equal(rows[0].querySelector('.result-file-name').textContent, 'Result file');
  assert.equal(rows[0].querySelector('.result-file-said').textContent, "A result file's name can't be used here.");
  const buttons = container.querySelectorAll('.result-download');
  assert.ok(buttons[0].hasAttribute('disabled'));
  assert.ok(!buttons[1].hasAttribute('disabled'));
  buttons[0].click();
  await flush();
  assert.deepEqual(calls, []);
  assert.equal(events.downloads.length, 0);
  buttons[1].click();
  await flush();
  assert.deepEqual(calls, ['report.txt']);
  assert.equal(events.downloads.length, 1);
  assert.equal(events.downloads[0].name, 'report.txt');
  assert.equal(view.screen().files[0].state, 'refused');
});

test('a missing or refusing loader, and a file over the page limits, are refused without a save', async () => {
  const { events, container } = createFakeDocument();
  const okRecord = record('succeeded', ['report.txt']);

  const missing = mountResult(container, { record: okRecord });
  container.querySelector('.result-download').click();
  await flush();
  assert.deepEqual([missing.screen().files[0].state, missing.screen().files[0].said], ['refused', "This file couldn't be downloaded."]);
  assert.equal(events.downloads.length, 0);

  const gone = mountResult(container, {
    record: okRecord,
    loadResultFile: async () => ({ code: 'result.unavailable' }),
  });
  container.querySelector('.result-download').click();
  await flush();
  assert.deepEqual([gone.screen().files[0].state, gone.screen().files[0].said], ['refused', 'This file is no longer here.']);

  const thrown = mountResult(container, {
    record: okRecord,
    loadResultFile: async () => { throw Object.assign(new Error('no'), { code: 'result.failed' }); },
  });
  container.querySelector('.result-download').click();
  await flush();
  assert.deepEqual([thrown.screen().files[0].state, thrown.screen().files[0].said], ['refused', "This file couldn't be downloaded."]);

  const big = mountResult(container, {
    record: okRecord,
    limits: { maxFiles: 10, maxFileBytes: 4, maxTotalBytes: 8 },
    loadResultFile: async () => new Uint8Array([1, 2, 3, 4, 5]),
  });
  container.querySelector('.result-download').click();
  await flush();
  assert.deepEqual([big.screen().files[0].state, big.screen().files[0].said], ['refused', 'This file is too large to download here.']);
  assert.equal(events.downloads.length, 0);
});

test('the total download limit is enforced across files and a failed file does not count', async () => {
  const { events, container } = createFakeDocument();
  const bytes = { 'a.txt': new Uint8Array(4), 'b.txt': new Uint8Array(4), 'c.txt': new Uint8Array(4) };
  const calls = [];
  const view = mountResult(container, {
    record: record('succeeded', ['a.txt', 'missing.txt', 'b.txt', 'c.txt']),
    limits: { maxFiles: 10, maxFileBytes: 8, maxTotalBytes: 8 },
    loadResultFile: async (path) => {
      calls.push(path);
      if (path === 'missing.txt') return { code: 'result.unavailable' };
      return bytes[path];
    },
  });
  const buttons = container.querySelectorAll('.result-download');
  buttons[0].click();
  await flush();
  buttons[1].click();
  await flush();
  buttons[2].click();
  await flush();
  buttons[3].click();
  await flush();
  assert.deepEqual(calls, ['a.txt', 'missing.txt', 'b.txt', 'c.txt']);
  assert.deepEqual(view.screen().files.map((f) => [f.state, f.said]), [
    ['saved', 'Saved.'],
    ['refused', 'This file is no longer here.'],
    ['saved', 'Saved.'],
    ['refused', 'The result files are too large to download here.'],
  ]);
  assert.deepEqual(events.downloads.map((d) => d.name), ['a.txt', 'b.txt']);
});

test('known oversized result files are refused by the model and never offered for download', () => {
  const { container } = createFakeDocument();
  const view = mountResult(container, {
    record: record('succeeded', ['big.txt', 'small.txt']),
    limits: { maxFiles: 10, maxFileBytes: 4, maxTotalBytes: 8 },
    sizes: { 'big.txt': 5, 'small.txt': 2 },
  });
  const buttons = container.querySelectorAll('.result-download');
  assert.ok(buttons[0].hasAttribute('disabled'));
  assert.ok(!buttons[1].hasAttribute('disabled'));
  assert.equal(container.querySelectorAll('.result-file-said')[0].textContent, 'This file is too large to download here.');
  assert.equal(container.querySelectorAll('.result-file-size')[0].textContent, '5 bytes');
  assert.equal(view.screen().files[0].state, 'refused');
});

test('a save that throws is refused, and saveResultFile needs browser download support', () => {
  const { container } = createFakeDocument();
  const view = mountResult(container, {
    record: record('succeeded', ['a.txt']),
    loadResultFile: async () => new Uint8Array([1]),
    onSave: () => { throw new Error('disk full'); },
  });
  container.querySelector('.result-download').click();
  return flush().then(() => {
    assert.deepEqual([view.screen().files[0].state, view.screen().files[0].said], ['refused', "This file couldn't be downloaded."]);
    const bare = { createElement: () => ({ setAttribute() {}, click() {}, remove() {} }), body: null };
    assert.throws(() => saveResultFile(bare, { bytes: new Uint8Array(1), name: 'a.txt' }), /no download support/);
  });
});

test('over the file count the screen refuses the set and lists nothing', () => {
  const { container } = createFakeDocument();
  const view = mountResult(container, {
    record: record('succeeded', ['a.txt', 'b.txt', 'c.txt']),
    limits: { maxFiles: 2, maxFileBytes: 100, maxTotalBytes: 1000 },
  });
  assert.equal(view.screen().files.length, 0);
  assert.equal(container.querySelector('.result-refusal').textContent, 'There are too many result files to show here.');
  assert.equal(container.querySelector('.result-refusal').hidden, false);
  assert.equal(container.querySelector('.result-files-heading').hidden, true);
  assert.equal(container.querySelector('.result-files').hidden, false);
  assert.equal(container.querySelectorAll('.result-download').length, 0);
});
