// The page's view of the shipped core's file rules: 16 KiB text documents by default, future rules only when the
// loaded core's info advertises them, and pluggable rules for the any-type/new-cap tests.
import test from 'node:test';
import assert from 'node:assert/strict';
import {
  FRIEND_FILE_RULES, FUTURE_FILE_RULES_FIXTURE, SUPPORTED_CORE_FILE_RULES, checkFile, fileByteSize, fileRulesFromCore,
  fileSizeLabel, makeFileRules,
} from '../file-rules.mjs';

test('the default and fallback match the shipped core and relay: 16 KiB text documents only', () => {
  assert.deepEqual(FRIEND_FILE_RULES, { maxBytes: 16 * 1024, anyType: false, maxNameBytes: 255 });
  assert.deepEqual(SUPPORTED_CORE_FILE_RULES, { maxBytes: 16 * 1024, anyType: false, maxNameBytes: 255 });
  assert.deepEqual(FRIEND_FILE_RULES, makeFileRules());
  assert.ok(Object.isFrozen(FRIEND_FILE_RULES));
  assert.throws(() => makeFileRules({ maxBytes: 0 }), /maxBytes/);
  assert.throws(() => makeFileRules({ maxBytes: 1.5 }), /maxBytes/);
  assert.throws(() => makeFileRules({ maxNameBytes: 0 }), /maxNameBytes/);
  assert.throws(() => makeFileRules({ anyType: 'yes' }), /anyType/);
  // The future fixture is test-only and never the default shown to a friend.
  assert.deepEqual(FUTURE_FILE_RULES_FIXTURE, { maxBytes: 8 * 1024 * 1024, anyType: true, maxNameBytes: 255 });
  assert.notDeepEqual(FRIEND_FILE_RULES, FUTURE_FILE_RULES_FIXTURE);
});

test('size is checked first, then the name, including C1 and bidi controls', () => {
  const rules = makeFileRules({ maxBytes: 10 });
  assert.equal(checkFile({ name: 'a.txt', size: 10 }, rules), null);
  assert.equal(checkFile({ name: 'a.txt', size: 11 }, rules), 'file.too_large');
  assert.equal(checkFile({ name: 'a.png', size: 11 }, rules), 'file.too_large', 'size before kind (core order)');
  assert.equal(checkFile({ name: 'a.txt', bytes: new Uint8Array(10) }, rules), null);
  assert.equal(checkFile({ name: 'a.txt', bytes: new ArrayBuffer(11) }, rules), 'file.too_large');
  for (const name of ['notes.md', 'a.txt', 'a.pdf', 'a.png', 'README']) assert.equal(checkFile({ name, size: 3 }, FRIEND_FILE_RULES), null, name);
  assert.equal(checkFile({ name: '', size: 1 }, rules), 'file.name');
  for (const bad of ['a\n.txt', 'a\u0000.txt', 'a\u007f.txt', 'a\u0080.txt', 'a\u009f.txt', 'a\u202e.txt', 'a\u2066.txt', 'a\u2069.txt']) {
    assert.equal(checkFile({ name: bad, size: 1 }, rules), 'file.name', JSON.stringify(bad));
  }
  assert.equal(checkFile({ name: `${'a'.repeat(252)}.txt`, size: 1 }, rules), 'file.name');
  assert.equal(fileByteSize({ bytes: new Uint16Array(3) }), 6);
  assert.equal(fileByteSize({ size: 7 }), 7);
  assert.equal(fileByteSize({}), 0);
});

test('the cap and any-type flag are pluggable and come from the loaded core only when it advertises them', () => {
  const future = { call: (op) => (op === 'info' ? { friend_file_max_bytes: 64 * 1024 * 1024, friend_file_any_type: true, friend_file_name_max_bytes: 99 } : {}) };
  assert.deepEqual(fileRulesFromCore(future), makeFileRules({ maxBytes: 64 * 1024 * 1024, anyType: true, maxNameBytes: 99 }));
  // Today's core: 16 KiB and no any-type field means text-only, never a larger promise.
  assert.deepEqual(fileRulesFromCore({ call: () => ({ friend_file_max_bytes: 16 * 1024 }) }), FRIEND_FILE_RULES);
  assert.deepEqual(fileRulesFromCore({ call: () => ({ friend_file_max_bytes: 32 * 1024 }) }), makeFileRules({ maxBytes: 32 * 1024, anyType: false }));
  assert.deepEqual(fileRulesFromCore({ call: () => ({ friend_file_max_bytes: 16 * 1024, friend_file_any_type: false }) }), FRIEND_FILE_RULES);
  // Missing or broken info keeps the supported limits, never the future fixture.
  assert.deepEqual(fileRulesFromCore({ call: () => ({}) }), FRIEND_FILE_RULES);
  assert.deepEqual(fileRulesFromCore({ call: () => { throw new Error('stopped'); } }), FRIEND_FILE_RULES);
  assert.deepEqual(fileRulesFromCore(null), FRIEND_FILE_RULES);
  assert.equal(checkFile({ name: 'a.txt', size: 16 * 1024 + 1 }, fileRulesFromCore({ call: () => ({ friend_file_max_bytes: 16 * 1024 }) })), 'file.too_large');
  assert.equal(checkFile({ name: 'a.bin', size: 65 * 1024 * 1024 }, fileRulesFromCore(future)), 'file.too_large');
});

test('the cap is shown as plain text', () => {
  assert.equal(fileSizeLabel(16 * 1024), '16 KB');
  assert.equal(fileSizeLabel(8 * 1024 * 1024), '8 MB');
  assert.equal(fileSizeLabel(1.5 * 1024 * 1024), '1.5 MB');
  assert.equal(fileSizeLabel(512), '512 bytes');
  assert.equal(fileSizeLabel(1), '1 byte');
});
