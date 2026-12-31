// The page's effective file limits: 16 KiB text documents by default and even when the loaded core advertises its
// 64 MiB any-type cap, because the relay still refuses a page's upload over 16 KiB until the relay-setting slice.
import test from 'node:test';
import assert from 'node:assert/strict';
import {
  EFFECTIVE_PAGE_FILE_RULES, FRIEND_FILE_RULES, FUTURE_FILE_RULES_FIXTURE, RELAY_PAGE_FILE_MAX_BYTES, checkFile,
  fileByteSize, fileRulesFromCore, fileSizeLabel, makeFileRules,
} from '../file-rules.mjs';

test('the default and fallback match the effective relay limit: 16 KiB text documents only', () => {
  assert.equal(RELAY_PAGE_FILE_MAX_BYTES, 16 * 1024);
  assert.deepEqual(FRIEND_FILE_RULES, { maxBytes: 16 * 1024, anyType: false, maxNameBytes: 255 });
  assert.deepEqual(EFFECTIVE_PAGE_FILE_RULES, { maxBytes: 16 * 1024, anyType: false, maxNameBytes: 255 });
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
  assert.equal(checkFile({ name: 'a.png', size: 11 }, rules), 'file.too_large', 'size before kind');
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

test('the page caps the core 64 MiB cap to the relay 16 KiB effective limit and never advertises any type yet', () => {
  // The loaded core now reports 64 MiB (friend_file_max_bytes) and no any-type flag; the relay still caps at 16 KiB.
  const pr150Core = { call: (op) => (op === 'info' ? { friend_file_max_bytes: 64 * 1024 * 1024, friend_file_name_max_bytes: 255 } : {}) };
  assert.deepEqual(fileRulesFromCore(pr150Core), FRIEND_FILE_RULES);
  assert.equal(fileRulesFromCore(pr150Core).maxBytes, 16 * 1024);
  assert.equal(fileRulesFromCore(pr150Core).anyType, false);
  assert.equal(checkFile({ name: 'notes.txt', size: 16 * 1024 + 1 }, fileRulesFromCore(pr150Core)), 'file.too_large');
  assert.equal(checkFile({ name: 'notes.txt', size: 16 * 1024 }, fileRulesFromCore(pr150Core)), null);
  // A future any-type field from the core is not advertised on the page yet (relay setting still 16 KiB).
  assert.deepEqual(
    fileRulesFromCore({ call: () => ({ friend_file_max_bytes: 64 * 1024 * 1024, friend_file_any_type: true }) }),
    FRIEND_FILE_RULES,
  );
  // Smaller core caps are respected; larger name limits are read; missing/broken info keeps the 16 KiB text defaults.
  assert.deepEqual(fileRulesFromCore({ call: () => ({ friend_file_max_bytes: 8 * 1024 }) }), makeFileRules({ maxBytes: 8 * 1024 }));
  assert.deepEqual(
    fileRulesFromCore({ call: () => ({ friend_file_max_bytes: 64 * 1024 * 1024, friend_file_name_max_bytes: 99 }) }),
    makeFileRules({ maxBytes: 16 * 1024, maxNameBytes: 99 }),
  );
  assert.deepEqual(fileRulesFromCore({ call: () => ({}) }), FRIEND_FILE_RULES);
  assert.deepEqual(fileRulesFromCore({ call: () => { throw new Error('stopped'); } }), FRIEND_FILE_RULES);
  assert.deepEqual(fileRulesFromCore(null), FRIEND_FILE_RULES);
});

test('the cap is shown as plain text', () => {
  assert.equal(fileSizeLabel(16 * 1024), '16 KB');
  assert.equal(fileSizeLabel(8 * 1024 * 1024), '8 MB');
  assert.equal(fileSizeLabel(1.5 * 1024 * 1024), '1.5 MB');
  assert.equal(fileSizeLabel(512), '512 bytes');
  assert.equal(fileSizeLabel(1), '1 byte');
});
