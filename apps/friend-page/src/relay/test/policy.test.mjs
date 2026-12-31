// The relay connection's source uses nothing the page's content policy (N7)
// forbids, writes nothing to the page, and keeps nothing anywhere: no HTML
// sinks, no eval, no storage, no cookie, no other network call, no log.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readdir, readFile } from "node:fs/promises";

const dir = new URL("../", import.meta.url);
const FORBIDDEN = [
  /innerHTML/, /outerHTML/, /insertAdjacentHTML/, /document\.write/, /\beval\s*\(/, /new\s+Function\b/,
  /setTimeout\s*\(\s*["'`]/, /localStorage/, /sessionStorage/, /indexedDB/, /document\.cookie/, /\bfetch\s*\(/,
  /XMLHttpRequest/, /sendBeacon/, /EventSource/, /\bWorker\s*\(/, /importScripts/, /serviceWorker/,
  /console\./, /\bimport\s*\(/,
];

// X12b: files.mjs uploads with XMLHttpRequest for upload progress; it is the one file allowed it, and only to the
// checked slot on the page's own file store (storeUrl before the request).
const XHR_ALLOWED = new Set(["files.mjs"]);

test("the relay connection's source holds nothing the page's policy forbids", async () => {
  const files = (await readdir(dir)).filter((f) => f.endsWith(".mjs"));
  assert.ok(files.length >= 5, files.join(", "));
  for (const f of files) {
    const text = await readFile(new URL(f, dir), "utf8");
    for (const re of FORBIDDEN) {
      if (XHR_ALLOWED.has(f) && re.source === "XMLHttpRequest") continue;
      assert.doesNotMatch(text, re, `${f}: ${re}`);
    }
  }
});

test("only files.mjs may reach with XMLHttpRequest, and it names it only there", async () => {
  const files = (await readdir(dir)).filter((f) => f.endsWith(".mjs"));
  for (const f of files) {
    const text = await readFile(new URL(f, dir), "utf8");
    if (f === "files.mjs") assert.match(text, /\bXMLHttpRequest\b/);
    else assert.doesNotMatch(text, /\bXMLHttpRequest\b/, f);
  }
});
