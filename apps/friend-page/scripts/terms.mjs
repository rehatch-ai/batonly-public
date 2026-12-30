// The three pages of terms/ (C75, #1645): the friend's terms at /terms, the
// Beta Terms at /beta-terms and the Privacy notice at /privacy. Each is read
// from its ONE text file, the relay's figures are filled in from the one place
// they are kept (apps/friend-page/terms/retention.json), the page's date
// from terms/release.json, and the text becomes HTML for
// its page at build time. Node's own modules only, so the release check
// (scripts/check-terms.mjs) runs without installing anything.
//
// The HTML is made here, from text: every character of a file is escaped,
// and the only tags are the few this file writes itself (h1, h2, p, ul, li,
// strong, and a for the three pages' own addresses). The pages have no script.
//
// Each file is a small, strict subset of Markdown, so nothing in it can
// render in a way nobody read:
//   - `# ` and `## ` headings, paragraphs, `- ` list items, one level of
//     `  - ` items inside an item, an item's own paragraph indented by two
//     spaces after a blank line, and **bold** inside a line;
//   - `{{relay.<name>}}` for a figure of retention.json,
//     `{{release.last_changed}}` for the page's date in release.json, and
//     `{{open.<name>}}` for a sentence still open, kept in the one block of
//     open sentences at the top of its file (between two `---` lines, one
//     `name: sentence` line each, and `#` comment lines);
//   - batonly.ai/terms, batonly.ai/beta-terms and batonly.ai/privacy in the
//     text become links to the page of that name on the same address.
// Anything else (another heading level, a numbered list, a quote, a table,
// code, another link, raw HTML that is not plain text) is refused.

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

// The three pages built from the folder terms/ (C75, #1645), each from its
// own text file, and the address the host serves it at: the friend's terms,
// the Beta Terms and the Privacy notice.
export const PAGES = Object.freeze({
  terms: "friend-terms.md",
  "beta-terms": "beta-terms.md",
  privacy: "privacy-notice.md",
});
/** @typedef {keyof typeof PAGES} PageName */

const TERMS_DIR = fileURLToPath(new URL("../terms/", import.meta.url));
export const RELEASE_FILE = join(TERMS_DIR, "release.json");
export const RETENTION_FILE = fileURLToPath(
  new URL("../terms/retention.json", import.meta.url),
);
/** @param {PageName} name */
export const pageFile = (name) => join(TERMS_DIR, PAGES[name]);
// The version of the Beta Terms the app asks every owner to accept; a new
// value asks everyone again. It must be the pages' date when they go live.
export const APP_TERMS_FILE = fileURLToPath(new URL("../../desktop/src-tauri/src/terms.rs", import.meta.url));

/**
 * The app's terms version, from its one place (terms.rs, `VERSION`).
 * @param {string} rust the contents of terms.rs
 */
export function appTermsVersion(rust) {
  const found = [...rust.matchAll(/^pub const VERSION: &str = "([^"]*)";$/gm)];
  if (found.length !== 1) throw new Error("terms.rs has no single `pub const VERSION: &str = \"...\";` line");
  return /** @type {string} */ (found[0]?.[1]);
}

// What marks text that is not final. Square brackets are kept for open
// markers (Dee's [A1], [A1: 18]; and any other bracket, so a marker written
// another way is not missed), and the usual placeholder words, in capitals.
const MARKER = /\[[^\]\n]*\]?|\]/g;
const PLACEHOLDER_WORDS = /\b(?:TODO|TBD|TBC|TK|FIXME|XX+|PLACEHOLDER)\b|\?\?+|\b[Ll]orem ipsum\b/g;
const SLOT = /\{\{\s*([^{}]*?)\s*\}\}/g;
const DATE = /^\d{4}-\d{2}-\d{2}$/;
const MONTHS = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/**
 * @typedef {{ approved: boolean, approved_by: string, dates: Record<PageName, string>, open_points: string[] }} Release
 */

/**
 * release.json: the approval and each page's date. Anything unexpected in it is an error.
 * @param {string} text
 * @returns {Release}
 */
export function parseRelease(text) {
  const raw = JSON.parse(text);
  if (raw === null || typeof raw !== "object" || Array.isArray(raw)) throw new Error("release.json is not an object");
  const keys = ["about", "approved", "approved_by", "dates", "open_points"];
  for (const k of Object.keys(raw)) if (!keys.includes(k)) throw new Error(`release.json: unknown key ${k}`);
  for (const k of keys) if (!Object.hasOwn(raw, k)) throw new Error(`release.json has no ${k}`);
  if (typeof raw.approved !== "boolean") throw new Error("release.json: approved must be true or false");
  if (typeof raw.approved_by !== "string") throw new Error("release.json: approved_by must be a string");
  const dates = raw.dates;
  if (dates === null || typeof dates !== "object" || Array.isArray(dates)) {
    throw new Error("release.json: dates must be an object of page dates");
  }
  const pages = Object.keys(PAGES);
  for (const k of Object.keys(dates)) if (!pages.includes(k)) throw new Error(`release.json: dates has an unknown page ${k}`);
  for (const p of pages) {
    if (!Object.hasOwn(dates, p)) throw new Error(`release.json: dates has no ${p}`);
    if (!isDate(dates[p])) throw new Error(`release.json: dates.${p} must be a real day, YYYY-MM-DD`);
  }
  if (!Array.isArray(raw.open_points) || raw.open_points.some((/** @type {unknown} */ p) => typeof p !== "string")) {
    throw new Error("release.json: open_points must be a list of sentences");
  }
  return raw;
}

/** @param {unknown} s a real day, written YYYY-MM-DD */
function isDate(s) {
  if (typeof s !== "string" || !DATE.test(s)) return false;
  const d = new Date(`${s}T00:00:00Z`);
  return !Number.isNaN(d.getTime()) && d.toISOString().slice(0, 10) === s;
}

/** @param {string} s YYYY-MM-DD, already checked: as the pages write it ("15 December 2026") */
export function longDate(s) {
  const [y, m, d] = s.split("-").map(Number);
  return `${d} ${MONTHS[(m ?? 1) - 1]} ${y}`;
}

/**
 * The relay's figures, by name. Each must be a whole number of days, or of
 * months where its name ends in _months.
 * @param {string} text the contents of retention.json
 * @returns {Record<string, number>}
 */
export function parseRetention(text) {
  const raw = JSON.parse(text);
  if (raw === null || typeof raw !== "object" || Array.isArray(raw)) throw new Error("retention.json is not an object");
  /** @type {Record<string, number>} */
  const out = {};
  for (const [k, v] of Object.entries(raw)) {
    if (k === "about") continue;
    if (!/^[a-z_]+_(?:days|months)$/.test(k)) throw new Error(`retention.json: ${k} is not a name of days or months`);
    if (!Number.isInteger(v) || v <= 0) throw new Error(`retention.json: ${k} is not a whole number`);
    out[k] = v;
  }
  return out;
}

/**
 * A text file: its block of open sentences, if it has one (between two `---`
 * lines at the very top: `name: sentence` lines and `#` comments), and the
 * text below it.
 * @param {string} file
 * @returns {{ open: Record<string, string>, text: string }}
 */
export function splitOpen(file) {
  const lines = file.replace(/\r\n/g, "\n").split("\n");
  if (lines[0] !== "---") return { open: {}, text: lines.join("\n") };
  const end = lines.indexOf("---", 1);
  if (end < 0) throw new Error("the block of open sentences has no closing --- line");
  /** @type {Record<string, string>} */
  const open = {};
  for (const line of lines.slice(1, end)) {
    if (line.trim() === "" || line.startsWith("#")) continue;
    const m = /^([a-z_]+): (\S.*)$/.exec(line);
    if (!m) throw new Error(`not a line of the block of open sentences: ${line}`);
    const [name, sentence] = [m[1] ?? "", m[2] ?? ""];
    if (Object.hasOwn(open, name)) throw new Error(`open sentence ${name} given twice`);
    open[name] = sentence;
  }
  return { open, text: lines.slice(end + 1).join("\n") };
}

/**
 * The text with every slot filled in: {{relay.<name>}} from retention.json,
 * {{release.last_changed}} from this page's date in release.json,
 * {{open.<name>}} from the file's block of open sentences. An unknown name
 * is an error, and so is a brace left over, or an open sentence the text
 * does not use.
 * @param {string} body
 * @param {Record<string, number>} retention
 * @param {Release} release
 * @param {Record<string, string>} [open]
 * @param {PageName} [page]
 */
export function fillSlots(body, retention, release, open = {}, page = "terms") {
  /** @type {Set<string>} */
  const used = new Set();
  const filled = body.replace(SLOT, (_, /** @type {string} */ name) => {
    const m = /^(relay|release|open)\.([a-z_]+)$/.exec(name);
    const [kind, key] = [m?.[1], m?.[2] ?? ""];
    if (kind === "relay" && Object.hasOwn(retention, key)) return String(retention[key]);
    if (kind === "release" && key === "last_changed") {
      const day = release.dates[page];
      if (!day) throw new Error(`release.json has no date for page ${page}`);
      return longDate(day);
    }
    if (kind === "open" && Object.hasOwn(open, key)) {
      used.add(key);
      return /** @type {string} */ (open[key]);
    }
    throw new Error(`the text names a value that retention.json, release.json and its open sentences do not have: {{${name}}}`);
  });
  const stray = /\{\{|\}\}/.exec(filled);
  if (stray) throw new Error(`the text holds a {{ or }} that is not a whole slot: ${filled.slice(Math.max(0, stray.index - 20), stray.index + 22)}`);
  for (const k of Object.keys(open)) if (!used.has(k)) throw new Error(`open sentence ${k} is not used in the text`);
  return filled;
}

/**
 * What stops the pages from being released; empty when they may ship.
 * @param {Release} release
 * @param {Record<string, string>} bodies each page's text, slots filled
 * @param {Record<string, Record<string, string>>} [open] each page's open sentences
 * @param {string} [appVersion] the app's terms version (terms.rs); unchecked when not given
 * @returns {string[]}
 */
export function releaseProblems(release, bodies, open = {}, appVersion = release.dates["beta-terms"]) {
  /** @type {string[]} */
  const problems = [];
  if (appVersion !== release.dates["beta-terms"]) {
    problems.push(
      `the app's terms version (apps/desktop/src-tauri/src/terms.rs, VERSION) is ${appVersion}, not the Beta Terms date ${release.dates["beta-terms"]}: when the Beta Terms go live it changes with them, so every owner is asked again`,
    );
  }
  if (release.approved !== true) problems.push("the pages are not marked approved (release.json: approved is false)");
  if (release.approved_by.trim() === "") problems.push("approved_by is empty: whoever approved the pages is not named");
  for (const p of release.open_points) problems.push(`an open point is left: ${p}`);
  for (const [name, sentences] of Object.entries(open)) {
    for (const k of Object.keys(sentences)) problems.push(`${name}: a sentence is still open: ${k}`);
  }
  for (const [name, body] of Object.entries(bodies)) {
    for (const m of body.matchAll(MARKER)) problems.push(`${name}: an open marker is left in the text: ${m[0]}`);
    for (const m of body.matchAll(PLACEHOLDER_WORDS)) problems.push(`${name}: a placeholder is left in the text: ${m[0]}`);
  }
  return problems;
}

// `%` too: Vite rewrites %NAME% in a page after this file's hook has run.
/** @param {string} s */
function escape(s) {
  return s.replace(/[&<>"'%]/g, (c) => `&#${c.charCodeAt(0)};`);
}

/**
 * One line of text: escaped, with **bold** as <strong> and the three pages'
 * addresses as links.
 * @param {string} s
 */
function inline(s) {
  const parts = s.split("**");
  if (parts.length % 2 === 0) throw new Error(`a ** without its pair: ${s}`);
  return parts.map((p, i) => (i % 2 === 1 ? `<strong>${links(escape(p))}</strong>` : links(escape(p)))).join("");
}

// Where the text names one of the three pages, it links to it, on the address
// the page is served from: "/terms", "/beta-terms", "/privacy".
const PAGE_ADDRESS = /\bbatonly\.ai\/(beta-terms|terms|privacy)\b(?![-/])/g;
/** @param {string} escaped */
function links(escaped) {
  return escaped.replace(PAGE_ADDRESS, (all, /** @type {string} */ name) => `<a href="/${name}">${all}</a>`);
}

// Lines the subset does not have. Checked on the line without its indent.
const REFUSED = [
  [/^#{3,}\s/, "a heading below ##"],
  [/^#[^#\s]/, "a # without a space"],
  [/^\d+[.)]\s/, "a numbered list"],
  [/^[*+]\s/, "a list item with * or +"],
  [/^>/, "a quote"],
  [/^\|/, "a table"],
  [/^(?:```|~~~)/, "code"],
  [/^(?:---|\*\*\*|___)\s*$/, "a rule"],
  [/^</, "a line that starts like HTML"],
];

/** @param {string} line */
function refuse(line) {
  const t = line.trimStart();
  for (const [re, what] of REFUSED) {
    if (/** @type {RegExp} */ (re).test(t)) throw new Error(`the terms file has ${what}, which the page does not show: ${line}`);
  }
  if (/\]\(|<https?:|\bhttps?:\/\//.test(t)) throw new Error(`the terms file has a link, which the page does not show: ${line}`);
  if (/`/.test(t)) throw new Error(`the terms file has code, which the page does not show: ${line}`);
  if (/\t/.test(line)) throw new Error(`the terms file has a tab: ${JSON.stringify(line)}`);
}

/**
 * The text as HTML (the inside of <main>), and its first heading.
 * @param {string} text the body, slots already filled
 * @returns {{ html: string, title: string }}
 */
export function renderTerms(text) {
  const lines = text.split("\n");
  /** @type {string[]} */
  const out = [];
  let title = "";
  let i = 0;
  const at = (/** @type {number} */ n) => lines[n] ?? "";
  const blank = (/** @type {number} */ n) => n >= lines.length || at(n).trim() === "";
  while (i < lines.length) {
    const line = at(i);
    if (blank(i)) {
      i++;
      continue;
    }
    refuse(line);
    if (/^ /.test(line)) throw new Error(`an indented line outside a list item: ${line}`);
    const h = /^(#{1,2}) (.+)$/.exec(line);
    if (h) {
      const level = (h[1] ?? "").length;
      const words = (h[2] ?? "").trim();
      if (level === 1) {
        if (title !== "") throw new Error(`a second # heading: ${line}`);
        if (out.length > 0) throw new Error("the # heading must come first");
        title = words;
      } else if (title === "") {
        throw new Error("the text must start with its # heading");
      }
      out.push(`<h${level}>${inline(words)}</h${level}>`);
      i++;
      continue;
    }
    if (title === "") throw new Error("the text must start with its # heading");
    if (line.startsWith("- ")) {
      out.push("<ul>");
      while (i < lines.length && at(i).startsWith("- ")) {
        /** @type {string[]} */
        const item = [inline(at(i).slice(2).trim())];
        i++;
        // The item's own lines: `  - ` items, and its paragraphs (indented by
        // two spaces, after a blank line).
        for (;;) {
          let j = i;
          while (blank(j) && j < lines.length) j++;
          if (j >= lines.length || !at(j).startsWith("  ")) break;
          const gap = j > i;
          i = j;
          refuse(at(i));
          if (at(i).startsWith("  - ")) {
            item.push("<ul>");
            while (i < lines.length && at(i).startsWith("  - ")) {
              refuse(at(i));
              item.push(`<li>${inline(at(i).slice(4).trim())}</li>`);
              i++;
            }
            item.push("</ul>");
          } else if (at(i).startsWith("   ")) {
            throw new Error(`an indent the page does not show: ${at(i)}`);
          } else {
            if (!gap) throw new Error(`a paragraph inside an item needs a blank line before it: ${at(i)}`);
            /** @type {string[]} */
            const para = [];
            while (i < lines.length && at(i).startsWith("  ") && !at(i).startsWith("  - ") && !blank(i)) {
              refuse(at(i));
              if (at(i).startsWith("   ")) throw new Error(`an indent the page does not show: ${at(i)}`);
              para.push(at(i).trim());
              i++;
            }
            item.push(`<p>${inline(para.join(" "))}</p>`);
          }
        }
        out.push(`<li>${item.join("")}</li>`);
        // A line right after an item must be the next item or a blank line:
        // other renderers (GitHub's, where the text is read) join it onto the
        // item. And no blank line between two items of one list: it would
        // read as one list there and two here.
        if (i < lines.length && !blank(i) && !at(i).startsWith("- ")) {
          throw new Error(`a line right after a list needs a blank line before it: ${at(i)}`);
        }
        let k = i;
        while (k < lines.length && blank(k)) k++;
        if (k > i && at(k).startsWith("- ")) throw new Error(`a blank line inside a list, before: ${at(k)}`);
      }
      out.push("</ul>");
      continue;
    }
    /** @type {string[]} */
    const para = [];
    while (i < lines.length && !blank(i) && !at(i).startsWith("- ") && !/^#{1,2} /.test(at(i))) {
      refuse(at(i));
      if (/^ /.test(at(i))) throw new Error(`an indented line outside a list item: ${at(i)}`);
      para.push(at(i).trim());
      i++;
    }
    out.push(`<p>${inline(para.join(" "))}</p>`);
  }
  if (title === "") throw new Error("the terms have no # heading");
  return { html: out.join("\n"), title };
}

/**
 * Reads every file and makes everything the three pages need. Throws on a
 * file a page cannot show; release problems are returned, not thrown.
 * @param {{ texts?: Partial<Record<PageName, string>>, releaseText?: string, retentionText?: string, appTermsText?: string }} [over]
 *   other contents, for tests
 */
export function loadPages(over = {}) {
  const release = parseRelease(over.releaseText ?? readFileSync(RELEASE_FILE, "utf8"));
  const retention = parseRetention(over.retentionText ?? readFileSync(RETENTION_FILE, "utf8"));
  /** @type {Record<string, { html: string, title: string, body: string, open: Record<string, string> }>} */
  const pages = {};
  for (const name of /** @type {PageName[]} */ (Object.keys(PAGES))) {
    try {
      const { open, text } = splitOpen(over.texts?.[name] ?? readFileSync(pageFile(name), "utf8"));
      const body = fillSlots(text, retention, release, open, name);
      pages[name] = { ...renderTerms(body), body, open };
    } catch (e) {
      throw new Error(`${PAGES[name]}: ${e instanceof Error ? e.message : String(e)}`);
    }
  }
  const bodies = Object.fromEntries(Object.entries(pages).map(([n, p]) => [n, p.body]));
  const open = Object.fromEntries(Object.entries(pages).map(([n, p]) => [n, p.open]));
  const appVersion = appTermsVersion(over.appTermsText ?? readFileSync(APP_TERMS_FILE, "utf8"));
  return { release, retention, pages, appVersion, problems: releaseProblems(release, bodies, open, appVersion) };
}

// Where a page's template (terms.html, beta-terms.html, privacy.html) takes
// its text and its title.
export const TERMS_SLOT = "<!--batonly:terms-->";
export const TITLE_SLOT = "<!--batonly:terms-title-->";

/**
 * A page's template with its text in it. Each slot must be there exactly once.
 * @param {string} page terms.html
 * @param {{ html: string, title: string }} terms
 */
export function fillTermsPage(page, { html, title }) {
  for (const slot of [TERMS_SLOT, TITLE_SLOT]) {
    if (page.split(slot).length !== 2) throw new Error(`terms.html must hold ${slot} exactly once`);
  }
  return page.replace(TITLE_SLOT, () => escape(title)).replace(TERMS_SLOT, () => html);
}

/**
 * The Vite plugin that puts each text into its page (terms.html,
 * beta-terms.html, privacy.html), in the dev server and the build. Any other
 * page passes through untouched.
 * @returns {import("vite").Plugin}
 */
export function termsPagePlugin() {
  return {
    name: "batonly-terms-page",
    transformIndexHtml: {
      order: "pre",
      handler(page, ctx) {
        const name = /(?:^|[\\/])([a-z-]+)\.html$/.exec(ctx.filename)?.[1] ?? "";
        if (!Object.hasOwn(PAGES, name)) return page;
        return fillTermsPage(page, /** @type {{ html: string, title: string }} */ (loadPages().pages[name]));
      },
    },
  };
}
