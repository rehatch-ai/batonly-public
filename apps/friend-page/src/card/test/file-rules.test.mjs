// X12b: the slice-local stub of X12a's friend-file rules, its pluggable cap, and the page-side early check.
import test from 'node:test';
import assert from 'node:assert/strict';
import {
  FRIEND_FILE_RULES, X12A_FILE_RULES_STUB, checkFile, fileByteSize, fileRulesFromCore, fileSizeLabel, makeFileRules,
} from '../file-rules.mjs';

test('the X12a stub is clearly one place: any type, a positive new cap, 255-byte names', () => {
  assert.equal(X12A_FILE_RULES_STUB.anyType, true);
  assert.equal(X12A_FILE_RULES_STUB.maxBytes, 8 * 1024 * 1024);
  assert.equal(X12A_FILE_RULES_STUB.maxNameBytes, 255);
  assert.deepEqual(FRIEND_FILE_RULES, makeFileRules());
  assert.ok(Object.isFrozen(FRIEND_FILE_RULES));
  assert.throws(() => makeFileRules({ maxBytes: 0 }), /maxBytes/);
  assert.throws(() => makeFileRules({ maxBytes: 1.5 }), /maxBytes/);
  assert.throws(() => makeFileRules({ maxNameBytes: 0 }), /maxNameBytes/);
  assert.throws(() => makeFileRules({ anyType: 'yes' }), /anyType/);
});

test('size is checked first, then the name; any file type passes the page to the core', () => {
  const rules = makeFileRules({ maxBytes: 10 });
  assert.equal(checkFile({ name: 'a.bin', size: 10 }, rules), null);
  assert.equal(checkFile({ name: 'a.bin', size: 11 }, rules), 'file.too_large');
  assert.equal(checkFile({ name: 'a.png', size: 11 }, rules), 'file.too_large', 'size before kind (X12a order)');
  assert.equal(checkFile({ name: 'a.bin', bytes: new Uint8Array(10) }, rules), null);
  assert.equal(checkFile({ name: 'a.bin', bytes: new ArrayBuffer(11) }, rules), 'file.too_large');
  for (const name of ['a.html', 'run.exe', 'photo.png', 'a.pdf', 'a.docx', 'archive.zip', 'README', '.']) {
    assert.equal(checkFile({ name, size: 3 }, FRIEND_FILE_RULES), null, name);
  }
  assert.equal(checkFile({ name: '', size: 1 }, rules), 'file.name');
  assert.equal(checkFile({ name: 'a\n.bin', size: 1 }, rules), 'file.name');
  assert.equal(checkFile({ name: 'a\u007f.bin', size: 1 }, rules), 'file.name');
  assert.equal(checkFile({ name: `${'a'.repeat(252)}.bin`, size: 1 }, rules), 'file.name');
  assert.equal(fileByteSize({ bytes: new Uint16Array(3) }), 6);
  assert.equal(fileByteSize({ size: 7 }), 7);
  assert.equal(fileByteSize({}), 0);
});

test('the cap is pluggable per mount and can come from the core info when X12a exposes it', () => {
  const fakeCore = { call: (op) => (op === 'info' ? { friend_file_max_bytes: 1234, friend_file_any_type: true, friend_file_name_max_bytes: 99 } : {}) };
  assert.deepEqual(fileRulesFromCore(fakeCore), makeFileRules({ maxBytes: 1234, anyType: true, maxNameBytes: 99 }));
  // Today's core info has no any-type flag: still the stub default.
  assert.deepEqual(fileRulesFromCore({ call: () => ({ friend_file_max_bytes: 1234 }) }), makeFileRules({ maxBytes: 1234 }));
  assert.deepEqual(fileRulesFromCore({ call: () => { throw new Error('stopped'); } }), FRIEND_FILE_RULES);
  assert.deepEqual(fileRulesFromCore(null), FRIEND_FILE_RULES);
  assert.equal(checkFile({ name: 'a.bin', size: 1235 }, fileRulesFromCore(fakeCore)), 'file.too_large');
});

test('the cap is shown as plain text', () => {
  assert.equal(fileSizeLabel(8 * 1024 * 1024), '8 MB');
  assert.equal(fileSizeLabel(1.5 * 1024 * 1024), '1.5 MB');
  assert.equal(fileSizeLabel(16 * 1024), '16 KB');
  assert.equal(fileSizeLabel(512), '512 bytes');
  assert.equal(fileSizeLabel(1), '1 byte');
});
