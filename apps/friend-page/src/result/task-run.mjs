// The task-run interface the friend page reads for result files and states.
//
// The record shape is the one persisted by the task-run core
// (`crates/batonly-connector/src/daemon/box_task_run.rs`), serialized with
// snake_case field names:
//
//   {
//     friend_id: string,
//     task_id: string,
//     state: 'queued' | 'running' | 'succeeded' | 'failed' | 'timed_out' | 'stopped' | 'killed',
//     input_files: string[],
//     result_files: string[],   // safe relative paths under the friend's results/<task_id>/
//     exit_code: number | null,
//     error: string | null,
//   }
//
// The core keeps result files only for a succeeded run and enforces at most
// 128 entries, 8 MiB per file and 32 MiB in total. The friend page treats the
// record and every path in it as untrusted input and repeats those bounds in
// `model.mjs`.
//
// The connector-to-page message that carries this record and the callback
// that fetches one result file are not built yet. `mountResult` takes them as
// its interface: `{ record, loadResultFile(path, { maxBytes }) }`. Tests use
// the stub in `test/task-run-stub.mjs`; a later transport supplies the same
// two pieces without changing the model or the view.

/** Task states a friend sees, mapped from the task-run core's record states. */
export const FRIEND_TASK_STATE = Object.freeze({
  queued: 'pending',
  pending: 'pending',
  running: 'running',
  succeeded: 'done',
  done: 'done',
  failed: 'failed',
  timed_out: 'timeout',
  timeout: 'timeout',
  stopped: 'stopped',
  killed: 'stopped',
});

/** The six friend-facing states, in lifecycle order. */
export const TASK_STATES = Object.freeze(['pending', 'running', 'done', 'failed', 'timeout', 'stopped']);

/** Limits enforced by the task-run core (`TaskLimits::default`) and repeated by the page. */
export const TASK_RUN_LIMITS = Object.freeze({
  maxFiles: 128,
  maxFileBytes: 8 * 1024 * 1024,
  maxTotalBytes: 32 * 1024 * 1024,
});

/**
 * The friend-facing state for a task-run record state. Unknown or missing
 * states become `unknown`, which the view shows as a safe not-done line and
 * never turns into a download.
 * @param {unknown} state
 */
export function taskStateOf(state) {
  return typeof state === 'string' && Object.prototype.hasOwnProperty.call(FRIEND_TASK_STATE, state)
    ? FRIEND_TASK_STATE[state]
    : 'unknown';
}
