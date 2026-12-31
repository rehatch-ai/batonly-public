// The table in the page's frame (#1791, Tess on a real Android phone): the shipped page draws the list and the table in
// a frame with main's margins ("‹ All cards" no longer sits in the screen's corner), and a focus ring
// shows only for a keyboard, in the page's black.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const read = (p) => readFileSync(new URL(p, import.meta.url), 'utf8');

test('the page draws the list and the table in its frame, with main\'s margins', () => {
  const app = read('../../App.svelte');
  assert.match(app, /<div class="page-frame" bind:this=\{host\}><\/div>/);
  const css = read('../../app.css');
  assert.match(css, /main,\s*\.page-frame \{\s*max-width: 32rem;\s*margin: 0 auto;\s*padding: 1rem 1rem 2rem;/);
  // the table's own top margin, in the page's frame and in the tests' main, however deep the table sits
  assert.match(read('../hands.css'), /^:is\(main, \.page-frame\):has\(\.hands\) \{ padding-top: \.5rem; \}/m);
});

test('a focus ring only for a keyboard, in the page\'s black', () => {
  const css = read('../../app.css');
  assert.match(css, /:focus:not\(:focus-visible\) \{\s*outline: none;\s*\}/);
  assert.match(css, /:focus-visible \{\s*outline: 2px solid #000;\s*outline-offset: 2px;\s*\}/);
});

test('reading the piece: the card lies flat and as tall as the piece; the glove is under it', () => {
  const css = read('../../glove/glove.css');
  const rule = (sel) => css.split('\n').find((l) => l.startsWith(`${sel} {`)) ?? '';
  assert.match(rule('.pass-stage[data-reading]'), /height: auto; overflow: visible/);
  assert.match(css, /\.pass-stage\[data-reading\] \.crd \{[^}]*position: relative;[^}]*height: auto; margin: 126px 0 0;[^}]*transform: none;/);
  // the flat card does not keep the turning card's top (Dee, 16 Dec: the space under the agent's glove halved)
  assert.doesNotMatch(css, /\.pass-stage\[data-reading\] \.crd \{[^}]*var\(--ct\)/);
  assert.match(rule('.pass-stage[data-reading] .face.bk'), /position: relative;.*overflow: visible; padding: 1rem;/);
  assert.match(rule('.pass-stage[data-reading] .slot.near'), /position: relative; top: auto;/);
  assert.match(css, /^\.face\.bk \{ transform: rotateY\(180deg\); padding: \.75rem;/m);
});
