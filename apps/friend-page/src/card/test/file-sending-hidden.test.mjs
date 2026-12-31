// File sending is hidden on the page for now (it comes later): the button, picker and their lines are not drawn.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
const css = readFileSync(new URL('../card.css', import.meta.url), 'utf8');
test('file sending is hidden on the page', () => {
  assert.match(css, /\.card \.add-file, \.card \.file-pick, \.card \.file-limits, \.card \.file-said, \.card \.file-chosen \{ display: none; \}/);
});
