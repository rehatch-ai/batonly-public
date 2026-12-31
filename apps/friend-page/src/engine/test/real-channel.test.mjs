// The channel the list opens (real-channel.mjs, C67 part two) where it cannot start or is stopped first: the page
// is told once, nothing waiting goes anywhere, and "Forget this browser" still forgets. Its start on the real core,
// keys and relay is in tests/engine-e2e.mjs.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { realChannels } from '../real-channel.mjs';
import { FRIEND_FILE_RULES, makeFileRules } from '../../card/file-rules.mjs';

const args = { link: { device_id: 'O'.repeat(43) }, relayUrl: 'wss://relay.test/v1/ws' };

function opts(over = {}) {
  const failed = [];
  const opened = [];
  return {
    failed,
    opened,
    o: {
      loadCore: async () => { throw new Error('no core'); },
      openStore: async () => { opened.push('store'); return null; },
      locks: null,
      pageRelay: 'wss://relay.test',
      kind: 'mac',
      connect: () => { throw new Error('never connects'); },
      onFailed: (e) => failed.push(String(e?.message ?? e)),
      ...over,
    },
  };
}

test('a core that does not load: the page is told once, and nothing is opened or sent', async () => {
  const { o, failed, opened } = opts();
  const c = realChannels(o)(args);
  c.send({ type: 'list_tasks' });
  assert.equal(await c.ready, false);
  assert.deepEqual(failed, ['no core']);
  assert.deepEqual(opened, []);
  c.send({ type: 'hello' });
  c.stop();
});

test('"Forget this browser" with no channel running forgets with nothing to tell', async () => {
  const { o } = opts();
  const calls = [];
  const c = realChannels(o)(args);
  await c.forget(async (a) => { calls.push(a); });
  assert.deepEqual(calls, [{ friendKey: null, owner: null, relay: null, locks: null }]);
});

test('stopped before it starts: no store is opened, nothing is told, and what came after is dropped', async () => {
  let release;
  const core = new Promise((r) => { release = r; });
  const { o, failed } = opts({ loadCore: () => core, openStore: async () => { throw new Error('store after stop'); } });
  const c = realChannels(o)(args);
  const heard = [];
  c.subscribe((m) => heard.push(m));
  c.stop();
  c.send({ type: 'hello' });
  release({});
  assert.equal(await c.ready, false);
  assert.deepEqual(failed, [], 'the store was never asked for');
  assert.deepEqual(heard, []);
});

test('file rules keep the effective 16 KiB text limit when the core advertises 64 MiB', async () => {
  const { o } = opts({
    loadCore: async () => ({ call: (op) => (op === 'info' ? { friend_file_max_bytes: 64 * 1024 * 1024, friend_file_name_max_bytes: 255 } : {}) }),
    openStore: async () => { throw new Error('stop after core'); },
  });
  const c = realChannels(o)(args);
  assert.deepEqual(c.fileRules, FRIEND_FILE_RULES);
  assert.equal(await c.ready, false);
  assert.deepEqual(c.fileRules, FRIEND_FILE_RULES);
  assert.equal(c.fileRules.maxBytes, 16 * 1024);
  assert.equal(c.fileRules.anyType, false);
  c.stop();
});

test('a core that also says any-type is still capped to 16 KiB text on the page until the relay setting lands', async () => {
  const { o } = opts({
    loadCore: async () => ({ call: (op) => (op === 'info' ? { friend_file_max_bytes: 64 * 1024 * 1024, friend_file_any_type: true } : {}) }),
    openStore: async () => { throw new Error('stop after core'); },
  });
  const c = realChannels(o)(args);
  await c.ready;
  assert.deepEqual(c.fileRules, FRIEND_FILE_RULES);
  c.stop();
});

test('a smaller core cap than the relay limit is respected', async () => {
  const { o } = opts({
    loadCore: async () => ({ call: (op) => (op === 'info' ? { friend_file_max_bytes: 8 * 1024 } : {}) }),
    openStore: async () => { throw new Error('stop after core'); },
  });
  const c = realChannels(o)(args);
  await c.ready;
  assert.deepEqual(c.fileRules, makeFileRules({ maxBytes: 8 * 1024, anyType: false }));
  c.stop();
});
