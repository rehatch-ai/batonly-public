// X12b: file sending is shown on the page again (it was hidden for a while): the button, picker and their lines are
// drawn, and the progress bar has its style.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
const css = readFileSync(new URL('../card.css', import.meta.url), 'utf8');
test('file sending is shown on the page and has a progress style', () => {
  assert.doesNotMatch(css, /\.card \.add-file,[^\n]*\{ display: none; \}/);
  assert.match(css, /\.card \.file-progress \{/);
  assert.match(css, /\.card \.file-progress-bar \{/);
});
