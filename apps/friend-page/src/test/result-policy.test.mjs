// The page's content policy on the result-files and task-state screen: no eval, no
// workers, no network or third-party loads, no raw HTML, no inline style, no
// storage of its own, and text-only drawing.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { join } from 'node:path';

const dir = fileURLToPath(new URL('../result/', import.meta.url));
const files = readdirSync(dir).filter((f) => /\.(mjs|css)$/.test(f));
const code = (f) => readFileSync(join(dir, f), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '').replace(/^\s*\/\/.*$/gm, '').replace(/\s\/\/ .*$/gm, '');

const FORBIDDEN = [
  [/\beval\s*\(/, 'eval'],
  [/\bnew\s+Function\b|\bFunction\s*\(/, 'new Function'],
  [/\bWorker\b|\bSharedWorker\b|serviceWorker/, 'worker'],
  [/\binnerHTML\b|\bouterHTML\b|insertAdjacentHTML|document\.write|createContextualFragment|DOMParser|setHTMLUnsafe/, 'raw HTML'],
  [/setAttribute\(\s*['"]style['"]|\.cssText\b|\bstyle\s*=/, 'inline style'],
  [/\bfetch\s*\(|XMLHttpRequest|WebSocket|EventSource|sendBeacon|import\s*\(/, 'network or dynamic import'],
  [/https?:\/\//, 'outside address'],
  [/@import|url\(/, 'CSS that loads something'],
  [/document\.cookie|localStorage|sessionStorage|indexedDB/, 'storage'],
  [/\bconsole\./, 'a log'],
];

test('the result folder has its files', () => {
  for (const f of ['task-run.mjs', 'model.mjs', 'strings.mjs', 'view.mjs', 'result.css']) assert.ok(files.includes(f), f);
});

for (const f of files) {
  test(`${f}: nothing the content policy forbids`, () => {
    const c = code(f);
    for (const [re, name] of FORBIDDEN) assert.doesNotMatch(c, re, `${f} has ${name}`);
  });
}

test('the view draws text only and makes no link from data', () => {
  const v = code('view.mjs');
  assert.doesNotMatch(v, /\.(innerText|outerText)\s*=/);
  // The one href is the locally made blob URL of a download the friend pressed.
  assert.equal([...v.matchAll(/setAttribute\('href'/g)].length, 1);
  assert.match(v, /setAttribute\('href', url\)/);
  assert.match(v, /URL\.createObjectURL\(new win\.Blob/);
  assert.match(v, /a\.setAttribute\('download', name\)/);
  // Nothing loads an element or stylesheet from elsewhere.
  assert.doesNotMatch(v, /createElement\(['"](?:img|script|iframe|link|style)['"]\)/);
});

test('the model and strings import only local page modules', () => {
  for (const f of ['model.mjs', 'strings.mjs', 'view.mjs', 'task-run.mjs']) {
    for (const m of code(f).matchAll(/from\s+['"]([^'"]+)['"]/g)) {
      assert.ok(m[1].startsWith('.') || m[1].startsWith('/'), `${f}: ${m[1]}`);
    }
  }
});
