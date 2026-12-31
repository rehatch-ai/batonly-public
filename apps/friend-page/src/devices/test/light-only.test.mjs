// The friend's page is light only in this phase (C41, #1442): no style of the page follows a dark setting, and the
// page itself says it is light (app.css, index.html), so a phone in dark mode does not darken the page's controls.
// The browsers are tried in tests/devices.mjs (a dark colour scheme, the page still black on white).
import test from 'node:test';
import assert from 'node:assert/strict';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const src = fileURLToPath(new URL('../..', import.meta.url));
function cssFiles(dir) {
  const out = [];
  for (const n of readdirSync(dir)) {
    const p = join(dir, n);
    if (statSync(p).isDirectory()) out.push(...cssFiles(p));
    else if (/\.(css|svelte)$/.test(n)) out.push(p);
  }
  return out;
}

test('app.css: color-scheme light, black words on the page\'s grey', () => {
  const css = readFileSync(join(src, 'app.css'), 'utf8');
  assert.match(css, /:root \{[^}]*color-scheme: light;[^}]*color: #000;[^}]*--page: #f7f7fb;/);
  assert.match(css, /html,\s*body \{\s*background: var\(--page\);/);
  assert.doesNotMatch(css, /color-scheme:[^;]*dark/);
});

test('no style of the page follows a dark setting', () => {
  const files = cssFiles(src);
  assert.ok(files.length >= 8, files.join());
  for (const f of files) {
    const css = readFileSync(f, 'utf8');
    assert.doesNotMatch(css, /prefers-color-scheme|color-scheme:[^;]*dark|light-dark\(/, f);
  }
});
