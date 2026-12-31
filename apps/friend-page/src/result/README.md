# Task state and result files

The friend page's state and result-file screen for boxed task runs. Plain JavaScript
modules, no packages, no third-party loads, nothing the page's content policy forbids
(`test/result-policy.test.mjs`).

| File | What it does |
| --- | --- |
| `task-run.mjs` | The task-run interface: the record shape from the task-run core, state mapping and core limits |
| `model.mjs` | Pure data: result-file listing, path checks, safe saved names, limits, refusal cases, screen data |
| `strings.mjs` | The words of the states, files and refusals |
| `view.mjs` | `mountResult(container, {...})`: draws the state and file list, downloads on a press |
| `result.css` | The screen's look |
| `../test/result-task-run-stub.mjs` | Test-only stub of the task-run record and result-file fetch interface |

## Interface and stub

This slice reads the record shape persisted by the task-run core
(`crates/batonly-connector/src/daemon/box_task_run.rs`), snake_case as stored:

```text
friend_id, task_id, state, input_files, result_files, exit_code, error
```

`state` is one of `queued`, `running`, `succeeded`, `failed`, `timed_out`, `stopped`,
`killed`; the page maps those to `pending`, `running`, `done`, `failed`, `timeout`,
`stopped` (`killed` is shown as `stopped`). `result_files` is a list of safe relative
paths under the friend's `results/<task_id>/` folder. An unknown or missing state is
shown as a safe not-done line and never turns into a download.

The connector-to-page message that delivers this record and the callback that fetches
one result file are not built in this slice. `mountResult` takes the interface directly:

```js
const view = mountResult(container, {
  record,                     // task-run core record shape
  ownerName,                  // optional; "your friend" fallback as elsewhere on the page
  limits,                     // optional; defaults to the task-run core bounds
  sizes,                      // optional known sizes by relative path
  loadResultFile(path, { maxBytes }), // bytes, {bytes}, or {code}
  onSave,                     // owner's app only; browser download when omitted
});
view.update(nextRecord);
```

`test/result-task-run-stub.mjs` supplies records and result bytes for tests. The later transport
can hand the same record and a loader to `mountResult` without changing the model or the
view.

## States

| Task-run state | Shown as | Files |
| --- | --- | --- |
| `queued` | pending (waiting to start) | none |
| `running` | running (the agent has it) | none |
| `succeeded` | done | listed and downloadable |
| `failed` | failed (not done) | none |
| `timed_out` | timeout (not done) | none |
| `stopped`, `killed` | stopped | none |

The task-run core copies results out only for a succeeded run and removes partial results
otherwise, so result files are listed only for a done task.

## Result files, safe names and limits

The page repeats the task-run core's bounds (`TaskLimits::default`): at most 128 result
entries, at most 8 MiB for one file, and at most 32 MiB in total. A record over the count
is refused as a whole (`result.too_many`) and lists nothing. A file known to be over the
single-file or total limit is listed as refused and has no working download button. The
loader's actual bytes are checked again on every press.

Each `result_files` entry is treated as untrusted:

- its path must match the core's grammar (relative, `/` separated, each segment 1 to 128
  ASCII letters, digits, `.`, `-` or `_`, no `.` or `..`, no trailing dot, no reserved
  Windows device name, whole path at most 512 bytes); anything else is refused as
  `result.unsafe_name` and never fetched;
- the download name is the base name of that path, normalised and cleaned like the app's
  saved result files (`crates/batonly-client/src/results.rs`): path and look-alike slash
  characters, controls, format/bidi characters and Windows-reserved characters removed,
  reserved device names and leading `-` prefixed, at most 200 bytes, and only the app's
  allow-listed document/image/audio/video extensions kept — every other file gets `.txt`
  added, never dropped;
- duplicate saved names get `-2`, `-3`, ... so one file never overwrites another.

Refusal codes shown to the friend: `result.too_many`, `result.unsafe_name`,
`result.too_large`, `result.total_too_large`, `result.unavailable`, `result.failed`.

## Page file-send rules

This screen adds nothing to the page's attach-file path. `card/file-rules.mjs` stays at
the effective relay limit of 16 KiB text documents (`anyType: false`) until the
relay-setting slice raises it; the result screen does not advertise a larger send limit or
any file type.

## Tests

- `node --test "apps/friend-page/src/test/result-*.test.mjs"`: state mapping and screens,
  result-file listing, safe paths and saved names, count and size limits, every refusal
  case, the DOM view with the task-run stub, and the content policy.
