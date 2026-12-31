// Checks a built friend's page (dist/<target>) before it can ship:
//
//   - `_headers` is there and sets exactly the headers of deploy/headers.mjs
//     (the note's table, N7), and removes Access-Control-Allow-Origin;
//   - index.html loads only its own files, with no inline script or style,
//     and the three terms pages (C75: terms.html, beta-terms.html,
//     privacy.html) are there, load no script at all and link only to one
//     another;
//   - no file reaches for another origin, a cookie, a service worker or a
//     worker, eval or a Trusted Types policy of its own;
//   - only the file kinds a static page needs, and no source maps.
//
// The browser test (tests/browser.mjs) proves the same at run time with a
// network log; this is the tripwire that needs no browser.
//
//   node scripts/check-dist.mjs <test|production> [dist-dir]

import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { FORBIDDEN_HEADERS, pageHeaders, parseHeadersFile } from "../deploy/headers.mjs";
import { target } from "../deploy/targets.mjs";

const ALLOWED_EXT = /\.(?:html|js|css|wasm|svg|png|ico|txt)$/;

// The terms pages (C75), each served at /<name> (scripts/terms.mjs, PAGES).
const TERMS_PAGES = ["terms", "beta-terms", "privacy"];

// Names Cloudflare Pages treats as configuration or server code, not files:
// a Worker in front of every request (where _headers no longer applies),
// Functions, routes and redirects. `_headers` is ours and checked above.
const HOST_RESERVED = /^(?:_worker\.js(?:\/|$)|functions\/|_routes\.json$|_redirects$)/;

// Text in the bundle that names another address but is never fetched: XML
// namespaces, and the links Svelte puts in its error messages.
const HARMLESS_URL = [
  /^http:\/\/www\.w3\.org\/(?:2000\/svg|1999\/xhtml|1998\/Math\/MathML|1999\/xlink|XML\/1998\/namespace|2000\/xmlns\/?)$/,
  /^https:\/\/svelte\.dev\/e\/[a-z_]*$/,
  // The A2A extension identifiers the page names in messages (never fetched).
  /^https:\/\/batonly\.ai\/ext\/(?:task|compute)\/v1$/,
  // The bare scheme, no host: the piece's markdown (#882, src/card/markdown.mjs) checks that a link starts with it.
  /^https:\/\/$/,
];

// What the page's own code must never use. Each is a word-boundary match in
// the built JavaScript (the Svelte runtime included).
const FORBIDDEN_CODE = [
  [/\bdocument\.cookie\b/, "document.cookie (the page never reads or sets a cookie)"],
  [/\bcookieStore\b/, "cookieStore (the page never reads or sets a cookie)"],
  [/\bserviceWorker\b/, "a service worker"],
  [/\bnew\s+(?:Shared)?Worker\s*\(/, "a worker"],
  [/\bimportScripts\s*\(/, "importScripts"],
  [/\beval\s*\(/, "eval"],
  [/\bnew\s+Function\s*\(/, "new Function"],
  [/\bsendBeacon\b/, "sendBeacon"],
];

/** @param {string} dir */
function walk(dir) {
  /** @type {string[]} */
  const out = [];
  for (const name of readdirSync(dir).sort()) {
    const p = join(dir, name);
    if (statSync(p).isDirectory()) out.push(...walk(p));
    else out.push(p);
  }
  return out;
}

/**
 * @param {"test" | "production" | "custom"} name
 * @param {string} dist
 * @returns {string[]} the problems found; empty when the build may ship
 */
export function checkDist(name, dist) {
  const t = target(name);
  /** @type {string[]} */
  const problems = [];
  const files = walk(dist);
  const rel = (/** @type {string} */ f) => relative(dist, f).split("\\").join("/");
  if (!files.some((f) => rel(f) === "index.html")) problems.push("no index.html");

  // 1. Headers.
  try {
    const { set, removed } = parseHeadersFile(readFileSync(join(dist, "_headers"), "utf8"));
    const want = pageHeaders(name);
    const show = (/** @type {[string, string][]} */ h) => h.map(([k, v]) => `${k}: ${v}`).join("\n");
    if (show(set) !== show(want)) problems.push(`_headers does not set exactly the page's headers:\n${show(set)}\nexpected:\n${show(want)}`);
    for (const [k] of set) {
      if (FORBIDDEN_HEADERS.includes(k.toLowerCase())) problems.push(`_headers sets ${k}`);
    }
    if (!removed.includes("access-control-allow-origin")) problems.push("_headers does not remove Access-Control-Allow-Origin");
  } catch (e) {
    problems.push(`_headers: ${e instanceof Error ? e.message : String(e)}`);
  }

  // 2. Every HTML page: index.html, and the three terms pages (C75): the
  // friend's terms, the Beta Terms and the Privacy notice, which have no
  // script at all and may link only to one another.
  for (const name of TERMS_PAGES) {
    if (!files.some((f) => rel(f) === `${name}.html`)) problems.push(`no ${name}.html (a terms page, served at /${name})`);
  }
  for (const page of files.filter((f) => rel(f).endsWith(".html"))) {
    const n = rel(page);
    const html = readFileSync(page, "utf8");
    for (const m of html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi)) {
      const attrs = m[1] ?? "";
      if (n !== "index.html") problems.push(`${n} has a script (only index.html may)`);
      if ((m[2] ?? "").trim() !== "") problems.push(`${n} has an inline script`);
      const src = /\bsrc="([^"]*)"/.exec(attrs)?.[1];
      if (!src || !src.startsWith("/assets/")) problems.push(`${n} loads a script that is not one of its own files: ${src ?? "(no src)"}`);
    }
    if (/<style\b/i.test(html)) problems.push(`${n} has a <style> element`);
    if (/\sstyle=/i.test(html)) problems.push(`${n} has a style attribute`);
    if (/\son[a-z]+=/i.test(html)) problems.push(`${n} has an event handler attribute`);
    for (const m of html.matchAll(/<link\b[^>]*\bhref="([^"]*)"/gi)) {
      if (!(m[1] ?? "").startsWith("/assets/")) problems.push(`${n} links to something that is not one of its own files: ${m[1]}`);
    }
    if (/<(?:iframe|object|embed|base|form)\b/i.test(html)) problems.push(`${n} has an iframe, object, embed, base or form element`);
    if (/<meta\b[^>]*\bhttp-equiv\b/i.test(html)) problems.push(`${n} has a <meta http-equiv>`);
    // Every src or href, quoted or not, must be one of the page's own files;
    // a terms page may also link to the other terms pages, and to nothing else.
    const termsPage = TERMS_PAGES.some((p) => n === `${p}.html`);
    for (const m of html.matchAll(/\b(?:src|href)\s*=\s*("[^"]*"|'[^']*'|[^\s>]+)/gi)) {
      const v = (m[1] ?? "").replace(/^["']|["']$/g, "");
      if (termsPage && TERMS_PAGES.some((p) => v === `/${p}`)) continue;
      if (!v.startsWith("/assets/") || v.startsWith("//")) problems.push(`${n} points to something that is not one of its own files: ${v}`);
    }
    if (termsPage) {
      for (const m of html.matchAll(/<a\b([^>]*)>/gi)) {
        if (!/^ href="\/(?:terms|beta-terms|privacy)"$/.test(m[1] ?? "")) problems.push(`${n} has a link that is not one of the terms pages: ${m[0]}`);
      }
    }
    if (termsPage && /<!--batonly:/.test(html)) problems.push(`${n} still holds a slot: its text was not filled in`);
  }

  // 3. Every file.
  const allowedUrls = new Set([t.origin, t.relay, t.fileStore]);
  const ownFile = (url) => url === t.origin || url.startsWith(`${t.origin}/`);
  for (const f of files) {
    const r = rel(f);
    if (r === "_headers") continue;
    if (HOST_RESERVED.test(r)) problems.push(`${r}: a name the host runs or reads as configuration, not a file of the page`);
    if (r.endsWith(".map")) problems.push(`${r}: a source map`);
    else if (!ALLOWED_EXT.test(r)) problems.push(`${r}: not a kind of file the page serves`);
    if (r.endsWith(".wasm")) continue;
    const text = readFileSync(f, "utf8");
    for (const m of text.matchAll(/\b(?:https?|wss?):\/\/[^\s"'`)<>\\]*/g)) {
      const url = m[0];
      if (allowedUrls.has(url.replace(/\/$/, "")) || ownFile(url)) continue;
      if (HARMLESS_URL.some((re) => re.test(url))) continue;
      problems.push(`${r}: names another address: ${url}`);
    }
    // The page never hands a link to an app (C42): no script names the
    // app's own scheme, so an older app is never sent a new link. (An HTML
    // page may link only to its own files, above; prose such as "Batonly:"
    // followed by a space is not a scheme.)
    if (r.endsWith(".js") && /\bbatonly:(?![\s<*])/i.test(text)) {
      problems.push(`${r}: names the app's own scheme (batonly:): the page never hands a link to an app`);
    }
    // A protocol-relative address ("//host/..."), in a string or a CSS url().
    for (const m of text.matchAll(/(?:["'`(]|url\(\s*)\/\/([a-z0-9-]+\.)+[a-z]{2,}/gi)) {
      problems.push(`${r}: names another address: ${m[0].replace(/^["'`(]|^url\(\s*/i, "")}`);
    }
    if (r.endsWith(".js")) {
      for (const [re, what] of FORBIDDEN_CODE) {
        if (re.test(text)) problems.push(`${r}: uses ${what}`);
      }
      const policies = [...text.matchAll(/createPolicy\(\s*["'`]([^"'`]*)["'`]/g)].map((m) => m[1]);
      for (const p of policies) {
        if (p !== "svelte-trusted-html") problems.push(`${r}: makes a Trusted Types policy of its own (${p})`);
      }
    }
  }
  return problems;
}

/**
 * A test file: any file under a directory named `test`, or named `*.test.ts|js|mjs`
 * (path relative to the scanned source root, so the root's own parents never count).
 * Tests are run by node or vitest and are never an entry of the build; the check below
 * makes sure no shipped file imports one, so this cannot hide a file that ships.
 * @param {string} rel
 */
function isTestFile(rel) {
  const parts = rel.split("\\").join("/").split("/");
  return parts.slice(0, -1).includes("test") || /\.test\.(?:ts|js|mjs)$/.test(parts[parts.length - 1] ?? "");
}

/**
 * The page's own source must not write raw HTML ({@html} goes through Svelte's
 * pass-through policy) nor make a Trusted Types policy.
 * @param {string} srcDir
 */
export function checkSource(srcDir) {
  /** @type {string[]} */
  const problems = [];
  for (const f of walk(srcDir)) {
    if (!/\.(?:svelte|ts|js|mjs)$/.test(f) || isTestFile(relative(srcDir, f))) continue;
    const text = readFileSync(f, "utf8");
    // A shipped file must not pull in a test file (that would put it in the build unchecked).
    if (/(?:from\s*|import\s*\(?\s*)["'][^"']*(?:\/test\/|\.test(?:\.[a-z]+)?["'])/.test(text)) problems.push(`${f}: imports a test file`);
    if (/\{@html\b/.test(text)) problems.push(`${f}: {@html} (raw HTML is not allowed in the friend's page)`);
    if (/\.innerHTML\b|\.outerHTML\b|insertAdjacentHTML|document\.write\b/.test(text)) problems.push(`${f}: writes raw HTML`);
    if (/createPolicy\b/.test(text)) problems.push(`${f}: makes a Trusted Types policy`);
    if (/\bdocument\.cookie\b|\bcookieStore\b/.test(text)) problems.push(`${f}: reads or sets a cookie`);
  }
  return problems;
}

/**
 * The class selectors of a stylesheet (comments and declarations left out).
 * @param {string} css
 */
export function cssClasses(css) {
  const out = new Set();
  const noComments = css.replace(/\/\*[\s\S]*?\*\//g, "");
  for (const m of noComments.matchAll(/([^{}]*)\{/g)) {
    // After a statement at-rule (`@charset "x";`, `@import ...;`), the selector starts past its `;`.
    const selector = (m[1] ?? "").split(";").pop()?.trim() ?? "";
    if (selector.startsWith("@")) continue;
    for (const c of selector.matchAll(/\.(-?[A-Za-z_][\w-]*)/g)) out.add(c[1]);
  }
  return [...out].sort();
}

/**
 * Every stylesheet of the page's source (not a test's) is part of the build:
 * each of its classes is in the built CSS. A stylesheet nothing imports or
 * links is left out by the bundler, and the page ships unstyled while tests
 * that link the file themselves still pass.
 * @param {string} srcDir
 * @param {string} dist
 */
export function checkStyles(srcDir, dist) {
  /** @type {string[]} */
  const problems = [];
  const built = walk(dist)
    .filter((f) => f.endsWith(".css"))
    .map((f) => readFileSync(f, "utf8"))
    .join("\n");
  const have = new Set(cssClasses(built));
  for (const f of walk(srcDir)) {
    if (!f.endsWith(".css") || isTestFile(relative(srcDir, f))) continue;
    const missing = cssClasses(readFileSync(f, "utf8")).filter((c) => !have.has(c));
    if (missing.length) problems.push(`${relative(srcDir, f).split("\\").join("/")} is not part of the build: ${missing.map((c) => `.${c}`).join(", ")} missing from the built CSS`);
  }
  return problems;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const name = /** @type {"test" | "production" | "custom"} */ (process.argv[2] ?? "");
  target(name);
  const here = fileURLToPath(new URL("..", import.meta.url));
  const dist = process.argv[3] ?? join(here, "dist", name);
  const problems = [...checkSource(join(here, "src")), ...checkDist(name, dist), ...checkStyles(join(here, "src"), dist)];
  if (problems.length) {
    for (const p of problems) console.error(`error: ${p}`);
    process.exit(1);
  }
  console.log(`ok: ${dist} is a locked-down build for ${name}`);
}
