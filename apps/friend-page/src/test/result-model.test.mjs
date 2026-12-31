// Result files and task states: the task-run record shape maps to the six
// friend-facing states, result files are listed only for a done task, saved
// names follow the app's allow-list rule, and the task-run limits and refusal
// cases hold on the page too.
import test from 'node:test';
import assert from 'node:assert/strict';

import { FRIEND_FILE_RULES } from '../card/file-rules.mjs';
import {
  RESULT_LIMITS, RESULT_NAME_MAX_BYTES, makeResultLimits, normaliseResultPath, resultFileName, resultModel, resultScreen,
  safeFileName,
} from '../result/model.mjs';
import { TASK_STATES, TASK_RUN_LIMITS, taskStateOf } from '../result/task-run.mjs';
import { resultWords } from '../result/strings.mjs';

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

test('the task-run core states map to pending, running, done, failed, timeout and stopped', () => {
  assert.deepEqual(TASK_STATES, ['pending', 'running', 'done', 'failed', 'timeout', 'stopped']);
  const expected = {
    queued: 'pending',
    running: 'running',
    succeeded: 'done',
    failed: 'failed',
    timed_out: 'timeout',
    stopped: 'stopped',
    killed: 'stopped',
  };
  for (const [core, friend] of Object.entries(expected)) assert.equal(taskStateOf(core), friend, core);
  for (const direct of TASK_STATES) assert.equal(taskStateOf(direct), direct, direct);
  for (const bad of [null, undefined, '', 'other', 7, {}]) assert.equal(taskStateOf(bad), 'unknown');
});

test('the page limits match the task-run core defaults and reject bad values', () => {
  assert.equal(RESULT_LIMITS.maxFiles, 128);
  assert.equal(RESULT_LIMITS.maxFiles, TASK_RUN_LIMITS.maxFiles);
  assert.equal(RESULT_LIMITS.maxFileBytes, 8 * 1024 * 1024);
  assert.equal(RESULT_LIMITS.maxTotalBytes, 32 * 1024 * 1024);
  assert.ok(Object.isFrozen(RESULT_LIMITS));
  assert.deepEqual(makeResultLimits({ maxFiles: 2, maxFileBytes: 10, maxTotalBytes: 20 }), { maxFiles: 2, maxFileBytes: 10, maxTotalBytes: 20 });
  for (const bad of [{ maxFiles: 0 }, { maxFileBytes: -1 }, { maxTotalBytes: 1.5 }, { maxFiles: Number.NaN }]) {
    assert.throws(() => makeResultLimits(bad), /result limits/);
  }
});

test('every state carries its own heading and line, named or unnamed', () => {
  for (const name of ['Alex', null]) {
    const w = resultWords(name);
    for (const state of ['pending', 'running', 'done', 'failed', 'timeout', 'stopped', 'unknown']) {
      assert.equal(typeof w.states[state].heading, 'string');
      assert.equal(typeof w.states[state].line, 'string');
      assert.ok(w.states[state].heading.length > 0, state);
    }
    assert.match(w.states.running.heading, name ? /Alex's agent/ : /Your friend's agent/);
    assert.match(w.states.failed.line, name ? /Alex's agent/ : /Your friend's agent/);
    assert.equal(w.states.done.line, '');
  }
  assert.doesNotMatch(JSON.stringify(resultWords('Alex')), /privacy|private|encrypt|secure/i);
});

test('result files are listed only for a done task, never for other states', () => {
  for (const state of ['queued', 'running', 'failed', 'timed_out', 'stopped', 'killed', 'unknown']) {
    const m = resultModel(record(state, ['report.txt']));
    assert.equal(m.files.length, 0, state);
    assert.equal(m.refusal, null, state);
    assert.equal(m.state, taskStateOf(state));
  }
  const pending = resultModel(record('queued'));
  assert.equal(pending.state, 'pending');
  assert.equal(pending.taskId, 'task-1');
  assert.equal(pending.refusal, null);
  const done = resultModel(record('succeeded', ['nested/report.txt']));
  assert.equal(done.state, 'done');
  assert.deepEqual(done.files.map((f) => [f.path, f.label, f.name, f.state]), [['nested/report.txt', 'nested/report.txt', 'report.txt', 'available']]);
  assert.deepEqual(resultModel(null), { state: 'unknown', taskId: '', files: [], refusal: null, limits: RESULT_LIMITS });
  assert.deepEqual(resultModel(record('succeeded', null)).files, []);
  assert.deepEqual(resultModel(record('succeeded', 'report.txt')).files, []);
});

test('a result path must follow the task-run core path grammar', () => {
  for (const good of ['report.txt', 'nested/report.txt', 'a/b/c.json', '.hidden.txt', 'file-1_2.md']) {
    assert.equal(normaliseResultPath(good), good, good);
  }
  const bad = [
    '', '/etc/passwd', '../x', 'a/../b', './x', 'a//b', 'a/', 'a\\b', 'nested/report\u0000.txt',
    'a'.repeat(129) + '.txt', `${'a/'.repeat(260)}b`, 'report.txt.', 'CON', 'nul.txt', 'COM1.log', 'report?.txt',
    'report name.txt', 'report\u202e.txt',
  ];
  for (const p of bad) assert.equal(normaliseResultPath(p), null, JSON.stringify(p));
  assert.equal(normaliseResultPath(null), null);
  assert.equal(normaliseResultPath(42), null);
});

test('saved result names keep only the app allow-listed extensions and never run as another kind', () => {
  for (const [raw, want, added] of [
    ['report.txt', 'report.txt', false],
    ['notes.MD', 'notes.MD', false],
    ['sheet.csv', 'sheet.csv', false],
    ['photo.JPG', 'photo.JPG', false],
    ['clip.mp4', 'clip.mp4', false],
    ['payload.exe', 'payload.exe.txt', true],
    ['run.sh', 'run.sh.txt', true],
    ['page.html', 'page.html.txt', true],
    ['image.svg', 'image.svg.txt', true],
    ['archive.zip', 'archive.zip.txt', true],
    ['macros.docm', 'macros.docm.txt', true],
    ['README', 'README.txt', true],
    ['notes.pdf.', 'notes.pdf.txt', true],
    ['.bashrc', 'bashrc.txt', true],
    ['CON.txt', '_CON.txt.txt', true],
    ['-launch', '_-launch.txt', true],
    ['a:b?.txt', 'ab.txt.txt', true],
    ['x\u202ey.exe', 'xy.exe.txt', true],
    ['long'.repeat(80) + '.txt', `${'long'.repeat(50)}.txt`, false],
  ]) {
    const got = resultFileName(raw);
    if (raw === 'long'.repeat(80) + '.txt') {
      assert.equal(got.addedTxt, false);
      assert.ok(got.name.endsWith('.txt'));
      assert.ok(new TextEncoder().encode(got.name).length <= RESULT_NAME_MAX_BYTES + 4);
      continue;
    }
    assert.deepEqual([got.name, got.addedTxt], [want, added], raw);
  }
  assert.equal(safeFileName('', 'fallback'), 'fallback');
  assert.equal(safeFileName('...', 'fallback'), 'fallback');
  assert.equal(safeFileName('hello\u00a0.txt'), 'hello\u00a0.txt'); // blank-like characters keep the safe name, then get .txt
  assert.equal(resultFileName('hello\u00a0.txt').name, 'hello\u00a0.txt.txt');
});

test('duplicate safe names stay distinct and case-insensitively unique', () => {
  const m = resultModel(record('succeeded', ['a/report.txt', 'b/report.txt', 'c/REPORT.txt']));
  assert.deepEqual(m.files.map((f) => f.name), ['report.txt', 'report-2.txt', 'REPORT-3.txt']);
  assert.deepEqual(m.files.map((f) => f.label), ['a/report.txt', 'b/report.txt', 'c/REPORT.txt']);
});

test('refused entries and the count, per-file and total limits', () => {
  const m = resultModel(record('succeeded', ['../x', 'report.txt', '/etc/passwd']));
  assert.deepEqual(m.files.map((f) => [f.path, f.state, f.code]), [
    [null, 'refused', 'result.unsafe_name'],
    ['report.txt', 'available', null],
    [null, 'refused', 'result.unsafe_name'],
  ]);

  const many = Array.from({ length: 4 }, (_, i) => `f${i}.txt`);
  const overCount = resultModel(record('succeeded', many), { limits: { maxFiles: 3, maxFileBytes: 100, maxTotalBytes: 1000 } });
  assert.equal(overCount.refusal, 'result.too_many');
  assert.deepEqual(overCount.files, []);

  const sizes = new Map([['big.bin', 11], ['a.txt', 4], ['b.txt', 4], ['c.txt', 4]]);
  const limited = resultModel(record('succeeded', ['big.bin', 'a.txt', 'b.txt', 'c.txt']), {
    limits: { maxFiles: 10, maxFileBytes: 10, maxTotalBytes: 10 },
    sizes,
  });
  assert.deepEqual(limited.files.map((f) => [f.path, f.state, f.code, f.size]), [
    ['big.bin', 'refused', 'result.too_large', 11],
    ['a.txt', 'available', null, 4],
    ['b.txt', 'available', null, 4],
    ['c.txt', 'refused', 'result.total_too_large', 4],
  ]);
  const objectSizes = resultModel(record('succeeded', ['a.txt']), { sizes: { 'a.txt': 3 } });
  assert.equal(objectSizes.files[0].size, 3);
  assert.equal(resultModel(record('succeeded', ['a.txt']), { sizes: { 'a.txt': -1 } }).files[0].size, null);
});

test('the screen carries headings, lines, file labels, sizes and per-file download drafts', () => {
  const done = record('succeeded', ['nested/report.txt', 'sheet.csv']);
  const base = resultScreen(done, { ownerName: 'Alex', sizes: { 'nested/report.txt': 512 } });
  assert.equal(base.state, 'done');
  assert.equal(base.heading, 'Done');
  assert.equal(base.line, '');
  assert.equal(base.filesHeading, 'Result files');
  assert.equal(base.refusal, '');
  assert.deepEqual(base.files.map((f) => [f.label, f.name, f.sizeLabel, f.state, f.buttonLabel, f.disabled, f.said]), [
    ['nested/report.txt', 'report.txt', '512 bytes', 'available', 'Download', false, ''],
    ['sheet.csv', 'sheet.csv', '', 'available', 'Download', false, ''],
  ]);

  const states = new Map([
    ['nested/report.txt', { state: 'downloading' }],
    ['sheet.csv', { state: 'saved' }],
  ]);
  const drawing = resultScreen(done, { ownerName: 'Alex', fileStates: states });
  assert.deepEqual(drawing.files.map((f) => [f.state, f.buttonLabel, f.disabled, f.said]), [
    ['downloading', 'Downloading…', true, ''],
    ['saved', 'Download', false, 'Saved.'],
  ]);

  const refused = resultScreen(done, { fileStates: { 'nested/report.txt': { state: 'refused', code: 'result.unavailable' } } });
  assert.deepEqual([refused.files[0].state, refused.files[0].buttonLabel, refused.files[0].disabled, refused.files[0].said], [
    'refused', 'Download', true, 'This file is no longer here.',
  ]);
  const unsafe = resultScreen(record('succeeded', ['../x']), { ownerName: 'Alex' });
  assert.equal(unsafe.files.length, 1);
  assert.deepEqual([unsafe.files[0].label, unsafe.files[0].state, unsafe.files[0].disabled, unsafe.files[0].said], [
    'Result file', 'refused', true, "A result file's name can't be used here.",
  ]);
  const many = resultScreen(record('succeeded', Array.from({ length: 130 }, (_, i) => `f${i}.txt`)));
  assert.equal(many.files.length, 0);
  assert.equal(many.refusal, 'There are too many result files to show here.');
  assert.equal(many.filesHeading, '');
});

test('the state screens read as the six friend-facing states', () => {
  const cases = {
    queued: ['Waiting to start', 'The result comes back here when it is done.'],
    running: ["Alex's agent has it", 'The result comes back here when it is done.'],
    succeeded: ['Done', ''],
    failed: ['Not done', "Alex's agent couldn't finish this task."],
    timed_out: ['Not done', 'It took longer than the time allowed.'],
    stopped: ['Stopped', 'This task was stopped before it finished.'],
    killed: ['Stopped', 'This task was stopped before it finished.'],
  };
  for (const [core, [heading, line]] of Object.entries(cases)) {
    const s = resultScreen(record(core), { ownerName: 'Alex' });
    assert.deepEqual([s.heading, s.line], [heading, line], core);
  }
  const unnamed = resultScreen(record('running'), { ownerName: null });
  assert.deepEqual([unnamed.heading, unnamed.line], ["Your friend's agent has it", 'The result comes back here when it is done.']);
});

test('the page file-send rules stay the effective 16 KiB text-document limit', () => {
  assert.deepEqual(FRIEND_FILE_RULES, { maxBytes: 16 * 1024, anyType: false, maxNameBytes: 255 });
  const resultText = JSON.stringify(resultWords('Alex'));
  assert.doesNotMatch(resultText, /any type|any file|64 MB|MiB/i);
});
