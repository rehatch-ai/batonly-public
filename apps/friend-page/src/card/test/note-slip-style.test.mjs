// The note slip and its field are styled like the rest (pale yellow slip, soft purple edge; no black box when focused).
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
const css = readFileSync(new URL('../card.css', import.meta.url), 'utf8');
test('the note slip, field and close button take the page look', () => {
  assert.match(css, /\.card \.note-slip, \.back-of-card \.note-slip \{ background: #fff8dc; border: 1px solid #f0e2a8; border-radius: 10px;/);
  assert.match(css, /\.card \.note-slip textarea, \.card \.own-words \{ [^}]*border: 1px solid var\(--purple-line, #c9c3fb\);/);
  assert.match(css, /\.card \.note-slip textarea:focus-visible,[^{]*\{ outline: none; border-color: var\(--purple, #5546e8\);/);
  assert.match(css, /\.card \.note-slip \.remove-note, \.back-of-card \.note-slip \.remove-note \{ background: none; border: 0; color: #595959;/);
});
