// The words of the result-files and task-state screen. One place, so they can be
// changed here and nowhere else. The task-state and result-file lines are plain
// working words until final product words are given; the agent name uses the
// page's existing "your friend" / "your friend's agent" fallback (C33) and adds
// no privacy wording.

import { displayName } from '../list/owner-name.mjs';

/** @param {string|null|undefined} ownerName */
export function resultWords(ownerName) {
  const owner = displayName(ownerName);
  const Agent = owner ? `${owner}'s agent` : "Your friend's agent";
  return Object.freeze({
    states: Object.freeze({
      pending: Object.freeze({ heading: 'Waiting to start', line: 'The result comes back here when it is done.' }),
      running: Object.freeze({ heading: `${Agent} has it`, line: 'The result comes back here when it is done.' }),
      done: Object.freeze({ heading: 'Done', line: '' }),
      failed: Object.freeze({ heading: 'Not done', line: `${Agent} couldn't finish this task.` }),
      timeout: Object.freeze({ heading: 'Not done', line: 'It took longer than the time allowed.' }),
      stopped: Object.freeze({ heading: 'Stopped', line: 'This task was stopped before it finished.' }),
      unknown: Object.freeze({ heading: 'Not done', line: "This task's state can't be read." }),
    }),
    filesHeading: 'Result files',
    download: 'Download',
    downloading: 'Downloading…',
    saved: 'Saved.',
    fileFallback: 'Result file',
    refusal: (code) => {
      switch (code) {
        case 'result.too_many': return 'There are too many result files to show here.';
        case 'result.unsafe_name': return "A result file's name can't be used here.";
        case 'result.too_large': return 'This file is too large to download here.';
        case 'result.total_too_large': return 'The result files are too large to download here.';
        case 'result.unavailable': return 'This file is no longer here.';
        default: return "This file couldn't be downloaded.";
      }
    },
  });
}
