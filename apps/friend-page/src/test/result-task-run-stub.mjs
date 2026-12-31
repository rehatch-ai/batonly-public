// A test-only stub of the task-run interface described in ../result/task-run.mjs.
// It stores records in the task-run core's shape and result files by their
// relative paths; the page's download callback receives the same `{bytes}` or
// `{code}` answers a later connector transport will supply. Tests only.

function toBytes(value) {
  if (typeof value === 'string') return new TextEncoder().encode(value);
  if (value instanceof Uint8Array) return value.slice();
  if (value instanceof ArrayBuffer) return new Uint8Array(value.slice(0));
  if (ArrayBuffer.isView(value)) return new Uint8Array(value.buffer.slice(value.byteOffset, value.byteOffset + value.byteLength));
  return new Uint8Array(0);
}

export function createTaskRunStub({ records = [], files = {} } = {}) {
  const byId = new Map();
  const stored = new Map();
  const calls = [];
  const putRecord = (record) => { byId.set(record.task_id, structuredClone(record)); };
  for (const record of records) putRecord(record);
  for (const [path, bytes] of Object.entries(files)) stored.set(path, toBytes(bytes));
  return {
    putRecord,
    putFile(path, bytes) { stored.set(path, toBytes(bytes)); },
    readRecord(taskId) {
      const record = byId.get(taskId);
      return record ? structuredClone(record) : null;
    },
    loadCalls: calls,
    async loadResultFile(path) {
      calls.push(path);
      if (!stored.has(path)) return { code: 'result.unavailable' };
      return { bytes: stored.get(path).slice() };
    },
  };
}
