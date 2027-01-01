// The three terms pages (C75, #1645: the friend's terms, the Beta Terms, the Privacy notice): one text file each, the
// release file, the strict rendering (text only), the links between the pages, the open sentences, the release check, the
// relay's figures against the relay's code, the built pages' check, and the live check's addresses.
import { execFile, execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import {
  fillSlots,
  fillTermsPage,
  loadPages,
  longDate,
  PAGES,
  pageFile,
  parseRelease,
  parseRetention,
  RELEASE_FILE,
  renderTerms,
  RETENTION_FILE,
} from "./terms.mjs";
import { checkDist } from "./check-dist.mjs";
import { cloudflareHeadersFile } from "../deploy/headers.mjs";
import { checkPage, servedPath } from "../deploy/check-live.mjs";
import { serveDist } from "../tests/serve.mjs";

const repo = fileURLToPath(new URL("../../../", import.meta.url));
const read = (p: string) => readFileSync(join(repo, p), "utf8");
const retentionText = readFileSync(RETENTION_FILE, "utf8");
const releaseText = readFileSync(RELEASE_FILE, "utf8");
const releaseJson = JSON.parse(releaseText);
const APPROVED = JSON.stringify({ ...releaseJson, approved: true, approved_by: "Sam", open_points: [] });
const withRelease = (over: Record<string, unknown>) => JSON.stringify({ ...JSON.parse(APPROVED), ...over });
const appTermsText = `pub const VERSION: &str = "${releaseJson.dates["beta-terms"]}";\n`;
const pagesWith = (texts: Record<string, string>, release = APPROVED, app = appTermsText) =>
  loadPages({ texts: { privacy: "# P\n\nWords.\n", ...texts }, releaseText: release, retentionText, appTermsText: app });
const NAMES = Object.keys(PAGES) as (keyof typeof PAGES)[];

describe("the repository's three pages", () => {
  const t = loadPages();

  it("are shown: each its heading first, every slot filled in, nothing left in braces", () => {
    expect(Object.fromEntries(NAMES.map((n) => [n, t.pages[n]?.title]))).toEqual({
      terms: "Terms for using a friend's agent",
      "beta-terms": "Batonly Beta Terms",
      privacy: "Batonly Privacy notice",
    });
    for (const n of NAMES) {
      expect(t.pages[n]?.html.startsWith("<h1>")).toBe(true);
      expect(t.pages[n]?.html).not.toMatch(/\{\{|\}\}/);
    }
  });

  it("are Dee's texts word for word: only slots differ, each standing for exactly her words", () => {
    // Each slot in a file stands where Dee's text has a figure or the date; filled in with the
    // values of today's release.json and retention.json, the texts read as approved (the terms and Beta Terms and privacy notice 1 January 2027).
    const want = {
      terms: ["Last changed: 1 January 2027", "You are an adult, or your parent or guardian invited you. If you are under 13, use it only with them beside you.",
        "anything that shows who a child under 13 is, such as a name, school, address or photo",
        "at most 14 days;", "a file: at most 8 days;", "at most 7 days;", "at most 30 days;",
        "until 180 days after you last used it.", "They are deleted after 3 days, so those can last 3 days longer."],
      "beta-terms": ["Last changed: 1 January 2027", "You are old enough to accept these terms where you live.",
        "You choose who gets an invite link. You may invite your own child. You accept the Friend terms for them and answer for how they use it. If they are under 13, sit with them. Otherwise invite only adults. Friends agree to the Terms for using a friend's agent.",
        "A personal subscription is meant for your own use. If you share on one, that is your choice and you accept the risk. With OpenClaw or Hermes, you can also share on an API key.",
        "the record of your computer itself 12 months after it last connected."],
      privacy: ["Last changed: 1 January 2027", "A child may use Batonly when their parent or guardian invites them. The parent can see what the child sends. It goes to an AI company to do the work, and a search service may get parts of it. To ask for a child's information to be deleted, write to privacy@batonly.ai.",
        "If a page on batonly.ai fails to load, your browser may report it to Cloudflare, which hosts the site.",
        "until 180 days after it was last used, or 14 days if it was never let in;",
        "until 12 months after that computer last connected.",
        "roughly what kind of message it is, for example a task, an answer or an invite link.",
        "They are marked for deletion after 3 days and are usually gone within 5, so those can last that much longer.",
        "Both see your internet address. When you download an update, its file name also shows the version and the kind of computer.",
        "If you email hello@batonly.ai, a person reads it, and we keep your email address and message to answer you and fix problems. We delete them within 12 months, or sooner if you ask us at privacy@batonly.ai.",
        "Once a day Batonly notes how many times the home page, the download page and each short link were asked for. These are totals only, with no single visitor in them. We keep them for 12 months."],
    };
    for (const n of NAMES) for (const s of want[n]) expect(t.pages[n]?.body, `${n}: ${s}`).toContain(s);
  });

  it("write no relay figure and no date by hand: those come from retention.json and release.json", () => {
    const relayPart = (s: string) => s.slice(s.indexOf("relay"), s.indexOf("Cloudflare"));
    for (const n of ["terms", "privacy"] as const) {
      const text = readFileSync(pageFile(n), "utf8");
      const kept = text.slice(text.indexOf("It keeps:") > 0 ? text.indexOf("It keeps:") : text.indexOf("The relay keeps:"));
      expect(relayPart(kept).replace(/\{\{[^}]*\}\}/g, ""), n).not.toMatch(/\b(?:14|8|7|30|180|3) days/);
    }
    const emailSentence = "If you email hello@batonly.ai, a person reads it, and we keep your email address and message to answer you and fix problems. We delete them within 12 months, or sooner if you ask us at privacy@batonly.ai.";
    const visitsSentence = "Once a day Batonly notes how many times the home page, the download page and each short link were asked for. These are totals only, with no single visitor in them. We keep them for 12 months.";
    for (const n of NAMES) expect(readFileSync(pageFile(n), "utf8").replace(emailSentence, "").replace(visitsSentence, ""), n).not.toMatch(/December 2026|January 2027|12 months/);
  });

  it("link to one another where the text names them, and nowhere else", () => {
    const links = (n: keyof typeof PAGES) => [...(t.pages[n]?.html ?? "").matchAll(/<a href="([^"]*)">([^<]*)<\/a>/g)].map((m) => `${m[1]} ${m[2]}`);
    expect(links("terms")).toEqual(["/privacy batonly.ai/privacy"]);
    expect(links("beta-terms")).toEqual(["/terms batonly.ai/terms", "/privacy batonly.ai/privacy"]);
    expect(links("privacy")).toEqual([]);
  });

  it("keep the bold sentences of \"If something goes wrong\" bold", () => {
    for (const n of ["terms", "beta-terms"] as const) {
      const html = t.pages[n]?.html ?? "";
      const part = html.slice(html.indexOf("<h2>If something goes wrong</h2>"), html.indexOf("<h2>", html.indexOf("<h2>If something goes wrong</h2>") + 4));
      expect(part.match(/<li><strong>/g)?.length, n).toBe(3);
      expect(part).toContain("<strong>For everything to do with Batonly, whatever the reason, the most Batonly owes you in total is US$50.</strong>");
    }
  });

  it("follow release.json's approval: approved pages have nothing left open; a draft cannot be released", () => {
    // Read from release.json (Randy's review of PR 1662, nit 1). The release also needs the app's terms version.
    if (t.release.approved) {
      // Approved: what may still stop the release is only what is not built yet (open_points) and the app's terms
      // version, which changes in an app release.
      const left = t.problems.filter((p) => !/^an open point is left: |^the app's terms version /.test(p));
      expect(left).toEqual([]);
      expect(t.problems.length > 0).toBe(t.release.open_points.length > 0 || t.appVersion !== t.release.dates["beta-terms"]);
    } else {
      expect(t.problems.join("\n")).toMatch(/not marked approved/);
    }
    // Nothing else is open in any page: no marker or placeholder but the [Open: ...] of an open sentence.
    const other = t.problems.filter((p) => /^[a-z-]+: /.test(p) && !/still open|open marker is left in the text: \[Open: /.test(p));
    expect(other).toEqual([]);
  });

  it("is one text file for each page: no other copy of a text in the page's source or build inputs", () => {
    const files = (s: string) =>
      execFileSync("git", ["grep", "--untracked", "-l", "-F", s, "--", "apps/friend-page"], { cwd: repo, encoding: "utf8" })
        .trim()
        .split("\n")
        .filter((f) => !f.endsWith(".test.ts"));
    expect(files("# Terms for using a friend's agent")).toEqual(["apps/friend-page/terms/friend-terms.md"]);
    expect(files("# Batonly Beta Terms")).toEqual(["apps/friend-page/terms/beta-terms.md"]);
    expect(files("# Batonly Privacy notice")).toEqual(["apps/friend-page/terms/privacy-notice.md"]);
  });

  it("the friend's terms carry what C16 and C63 list for the friend", () => {
    const text = t.pages.terms?.body ?? "";
    for (const s of [
      "sends your card to an AI company, through an account your friend set up",
      "Private details of other people.",
      "Anything against the law",
      "Don't try to trick the agent into breaking its rules",
      "It may also send search words to a search service.",
      "The search service may keep them and use them.",
      "promises nothing in their name",
      "You are an adult, or your parent or guardian invited you. If you are under 13, use it only with them beside you.",
    ]) {
      expect(text).toContain(s);
    }
  });
});

describe("a block of sentences still open, at the top of a text", () => {
  const t = loadPages();

  it("none is left: Dee's final texts hold no open sentence, so only the approval stops the release", () => {
    for (const n of NAMES) expect(t.pages[n]?.open, n).toEqual({});
    expect(t.problems.filter((p) => /still open/.test(p))).toEqual([]);
  });

  it("the block is strict: a known shape, each name once, each used by the text", () => {
    const page = (block: string, text = "# P\n\nA {{open.a}} b.\n") => () => pagesWith({ privacy: `---\n${block}---\n${text}` });
    expect(page("a: [Open: x]\n")).not.toThrow();
    expect(pagesWith({ privacy: "---\na: [Open: x]\n---\n# P\n\nA {{open.a}} b.\n" }).problems.join("\n")).toMatch(/privacy: a sentence is still open: a/);
    expect(page("a: [Open: x]\na: [Open: y]\n")).toThrow(/given twice/);
    expect(page("a: [Open: x]\nb: [Open: y]\n")).toThrow(/b is not used/);
    expect(page("A sentence\n")).toThrow(/not a line of the block/);
    expect(page("a: x\n", "# P\n\nA {{open.c}} b.\n")).toThrow(/do not have/);
    expect(() => pagesWith({ privacy: "---\na: x\n# P\n" })).toThrow(/no closing/);
  });
});

describe("release.json", () => {
  it("refuses an unknown key, a missing key, or a value of the wrong kind", () => {
    const dates = releaseJson.dates;
    for (const [over, want] of [
      [{ signed: "Sam" }, /unknown key signed/],
      [{ approved: "yes" }, /true or false/],
      [{ approved_by: 1 }, /approved_by must be a string/],
      [{ dates: [] }, /dates must be an object/],
      [{ dates: { ...dates, privacy: "2027-02-30" } }, /dates\.privacy must be a real day/],
      [{ dates: { ...dates, privacy: "15 December 2026" } }, /dates\.privacy must be a real day/],
      [{ open_points: "none" }, /list of sentences/],
    ] as const) {
      expect(() => parseRelease(withRelease(over)), JSON.stringify(over)).toThrow(want);
    }
    const { about: _about, ...noAbout } = JSON.parse(APPROVED);
    expect(() => parseRelease(JSON.stringify(noAbout))).toThrow(/has no about/);
    const { privacy: _privacy, ...noPrivacy } = dates;
    expect(() => parseRelease(withRelease({ dates: noPrivacy }))).toThrow(/has no privacy/);
    expect(() => parseRelease(withRelease({ dates: { ...dates, extra: "2026-12-15" } }))).toThrow(/unknown page extra/);
  });

  it("each page's date is written as the pages write it, and changing one does not change another", () => {
    expect(longDate("2026-12-15")).toBe("15 December 2026");
    expect(longDate("2027-01-04")).toBe("4 January 2027");
    const privacyText = "# P\n\nLast changed: {{release.last_changed}}\n";
    const beta = pagesWith({ privacy: privacyText }, withRelease({ dates: { ...releaseJson.dates, "beta-terms": "2027-01-04" } }));
    expect(beta.pages["beta-terms"]?.body).toContain("Last changed: 4 January 2027");
    expect(beta.pages.terms?.body).toContain("Last changed: 1 January 2027");
    expect(beta.pages.privacy?.body).toContain("Last changed: 1 January 2027");
    const privacy = pagesWith({ privacy: privacyText }, withRelease({ dates: { ...releaseJson.dates, privacy: "2027-01-04" } }));
    expect(privacy.pages.privacy?.body).toContain("Last changed: 4 January 2027");
    expect(privacy.pages.terms?.body).toContain("Last changed: 1 January 2027");
    expect(privacy.pages["beta-terms"]?.body).toContain("Last changed: 1 January 2027");
  });
});

describe("the release check", () => {
  const body = "# Terms\n\nSome words.\n";
  const one = (words: string, release = APPROVED, app = appTermsText) => pagesWith({ privacy: words }, release, app).problems.join("\n");

  it("passes approved pages with nothing open", () => {
    expect(pagesWith({ privacy: body }).problems).toEqual([]);
  });

  it("fails pages not marked approved, or approved without a name", () => {
    expect(one(body, withRelease({ approved: false }))).toMatch(/not marked approved/);
    expect(one(body, withRelease({ approved_by: " " }))).toMatch(/approved_by is empty/);
  });

  it("fails on an open point, even when marked approved", () => {
    expect(one(body, withRelease({ open_points: ["Sam: the line at the Pass button"] }))).toMatch(/open point is left: Sam: the line/);
  });

  it("fails on an open marker or a placeholder word in any page, even when marked approved, naming the page", () => {
    for (const [words, want] of [
      ["You are [A1: 18] or older.", /privacy: an open marker .*\[A1: 18\]/],
      ["Run by [A7].", /open marker .*\[A7\]/],
      ["Run by TODO.", /placeholder .*TODO/],
      ["Run by TBD.", /placeholder .*TBD/],
      ["Run by PLACEHOLDER.", /placeholder .*PLACEHOLDER/],
      ["Lorem ipsum dolor.", /placeholder .*Lorem ipsum/],
      ["You are [A1, A2] or older.", /open marker .*\[A1, A2\]/],
      ["Run by [a7].", /open marker .*\[a7\]/],
      ["Changed on [date].", /open marker .*\[date\]/],
      ["Changed on [date.", /open marker .*\[date\./],
      ["Changed on date].", /open marker .*\]/],
      ["Run by TK.", /placeholder .*TK/],
      ["Kept XX days.", /placeholder .*XX/],
      ["Kept ??? days.", /placeholder .*\?\?\?/],
    ] as const) {
      expect(one(`# Terms\n\n${words}\n`)).toMatch(want);
    }
    expect(pagesWith({ "beta-terms": "# B\n\nBy [A7].\n" }).problems.join("\n")).toMatch(/^beta-terms: an open marker/m);
  });

  it("an ordinary word that looks like a placeholder in lower case is not one", () => {
    expect(one("# Terms\n\nA todo list, and a box of xx.\n")).toBe("");
  });

  it("fails until the app's terms version is the Beta Terms date, so every owner is asked again with the new Beta Terms", () => {
    expect(one(body, APPROVED, 'pub const VERSION: &str = "2026-12-08";\n')).toMatch(
      /app's terms version \(apps\/desktop\/src-tauri\/src\/terms\.rs, VERSION\) is 2026-12-08, not the Beta Terms date/,
    );
    expect(() => one(body, APPROVED, "const V: &str = \"x\";\n")).toThrow(/no single/);
    // Today's app: the repository's terms.rs is read when no other text is given.
    expect(loadPages().appVersion).toMatch(/^\d{4}-\d{2}-\d{2}$/);
  });

  // The three runs are real child processes (the exit codes of the command are what is checked), each a node start
  // of about 0.25 s alone. They used to run one after the other, blocking the test's thread: 3.3 s cold alone, and
  // 7.5 s with 48 busy processes on 16 cores, over vitest's 5 s, which turned a train red. They run together now
  // (0.15 s to 2.4 s in three runs under the same load) and the test has 30 s, which still fails a hang.
  it("the command fails with --release and passes without it on the draft", async () => {
    const run = (args: string[]) =>
      new Promise<number>((done) => {
        execFile(process.execPath, [fileURLToPath(new URL("./check-terms.mjs", import.meta.url)), ...args], (e) => {
          done(e === null ? 0 : (e as { code?: number }).code ?? -1);
        });
      });
    const [plain, release, other] = await Promise.all([run([]), run(["--release"]), run(["--other"])]);
    expect(plain).toBe(0);
    expect(release).toBe(loadPages().problems.length === 0 ? 0 : 1);
    expect(other).toBe(2);
  }, 30_000);
});

describe("the terms as HTML: text only", () => {
  const html = (body: string) => renderTerms(body).html;

  it("escapes every character that could be markup, in headings, lines and bold", () => {
    const out = html('# A <b>"x"</b> & \'y\'\n\nText <script>alert(1)</script> & <img src=x onerror=alert(1)>.\n\n- **<i>bold</i>** & more\n');
    expect(out).not.toMatch(/<(?!\/?(?:h1|h2|p|ul|li|strong)>)/);
    expect(out).toContain("&#60;script&#62;alert(1)&#60;/script&#62;");
    expect(out).toContain("<strong>&#60;i&#62;bold&#60;/i&#62;</strong>");
  });

  it("escapes % too, so Vite's %NAME% rewrite cannot change the words after the check", () => {
    expect(html("# T\n\nBuilt for %MODE%.\n")).toBe("<h1>T</h1>\n<p>Built for &#37;MODE&#37;.</p>");
  });

  it("the repository's pages use only the pages' own tags", () => {
    const out = Object.values(loadPages().pages).map((p) => p.html).join("\n");
    const tags = new Set([...out.matchAll(/<\/?([a-z0-9]+)/g)].map((m) => m[1]));
    expect([...tags].sort()).toEqual(["a", "h1", "h2", "li", "p", "strong", "ul"]);
    expect([...out.matchAll(/<a\b[^>]*>/g)].map((m) => m[0]).every((a) => /^<a href="\/(?:terms|beta-terms|privacy)">$/.test(a))).toBe(true);
  });

  it("links only the three pages' own addresses, escaped text around them, and nothing that only starts like one", () => {
    expect(html("# T\n\nSee batonly.ai/privacy, then batonly.ai/beta-terms.\n")).toBe(
      '<h1>T</h1>\n<p>See <a href="/privacy">batonly.ai/privacy</a>, then <a href="/beta-terms">batonly.ai/beta-terms</a>.</p>',
    );
    expect(html("# T\n\n**Read batonly.ai/terms**\n")).toBe('<h1>T</h1>\n<p><strong>Read <a href="/terms">batonly.ai/terms</a></strong></p>');
    for (const s of ["batonly.ai/terms-old", "batonly.ai/terms/x", "batonly.ai/pair", "notbatonly.ai/terms", "security@batonly.ai"]) {
      expect(html(`# T\n\n${s}\n`), s).not.toContain("<a ");
    }
  });

  it("draws lists, an item's own list and paragraph, and paragraphs joined across lines", () => {
    expect(html("# T\n\nOne\ntwo.\n\n- a\n  - b\n  - c\n\n  d\n  e\n- f\n")).toBe(
      "<h1>T</h1>\n<p>One two.</p>\n<ul>\n<li>a<ul><li>b</li><li>c</li></ul><p>d e</p></li>\n<li>f</li>\n</ul>",
    );
  });

  it("refuses what the page does not show, rather than showing it wrongly", () => {
    for (const [body, want] of [
      ["# T\n\n### Small\n", /heading below ##/],
      ["# T\n\n#Tight\n", /without a space/],
      ["# T\n\n1. one\n", /numbered list/],
      ["# T\n\n* one\n", /with \* or \+/],
      ["# T\n\n> quote\n", /quote/],
      ["# T\n\n| a | b |\n", /table/],
      ["# T\n\n```\ncode\n```\n", /code/],
      ["# T\n\nSee `x`.\n", /code/],
      ["# T\n\n---\n", /rule/],
      ["# T\n\n<b>x</b>\n", /starts like HTML/],
      ["# T\n\n[a](https://example.com)\n", /link/],
      ["# T\n\nGo to https://example.com now.\n", /link/],
      ["# T\n\nA\ttab.\n", /tab/],
      ["# T\n\nA **lone star.\n", /without its pair/],
      ["# T\n\n  indented\n", /indented line outside a list/],
      ["# T\n\n- a\n   - deep\n", /indent the page does not show/],
      ["# T\n\n- a\n  para without a gap\n", /needs a blank line/],
      ["# T\n\n- a\n\n- b\n", /blank line inside a list/],
      ["# T\n\n- a\n\n\n- b\n", /blank line inside a list/],
      ["# T\n\n- a\n  - b\nPara\n", /right after a list needs a blank line/],
      ["# T\n\n- a\nPara\n", /right after a list needs a blank line/],
      ["Words first.\n", /start with its # heading/],
      ["## Second level first\n", /start with its # heading/],
      ["# T\n\n# Again\n", /second # heading/],
      ["", /no # heading/],
    ] as const) {
      expect(() => html(body), body).toThrow(want);
    }
  });
});

describe("the relay's figures", () => {
  const r = parseRetention(retentionText);

  it("are whole days under names of days, read from one file", () => {
    expect(() => parseRetention('{"a_days": 1.5}')).toThrow(/whole number/);
    expect(parseRetention('{"a_months": 12}')).toEqual({ a_months: 12 });
    expect(() => parseRetention('{"a_hours": 1}')).toThrow(/name of days or months/);
    expect(() => parseRetention("[]")).toThrow(/not an object/);
    expect(Object.keys(r)).toEqual([...Object.keys(r)].sort());
  });

  it("an unknown figure in the terms is an error, never an empty space", () => {
    const rel = parseRelease(releaseText);
    expect(() => fillSlots("{{relay.nope_days}}", r, rel)).toThrow(/do not have/);
    expect(() => fillSlots("{{other.file_max_days}}", r, rel)).toThrow(/do not have/);
    expect(() => fillSlots("{{relay.toString}}", r, rel)).toThrow(/do not have/);
    expect(() => fillSlots("{{open.nope}}", r, rel)).toThrow(/do not have/);
    expect(() => fillSlots("{{release.date}}", r, rel)).toThrow(/do not have/);
    expect(fillSlots("{{ relay.file_max_days }}", r, rel)).toBe(String(r.file_max_days));
    expect(fillSlots("{{release.last_changed}}", r, rel, {}, "terms")).toBe("1 January 2027");
    expect(fillSlots("{{release.last_changed}}", r, rel, {}, "beta-terms")).toBe("1 January 2027");
    expect(fillSlots("{{release.last_changed}}", r, rel, {}, "privacy")).toBe("1 January 2027");
    // A half-written slot is an error too, never shown as it is.
    expect(() => fillSlots("at most {{relay.file_max_days} days", r, rel)).toThrow(/not a whole slot/);
    expect(() => fillSlots("at most relay.file_max_days}} days", r, rel)).toThrow(/not a whole slot/);
  });

  // Each figure against what the relay's code and the production config do. A change there fails this test, so the
  // terms (and #280's text, which reads the same file) are changed with it.
  it("match the relay's code", () => {
    const limits = read("crates/batonly-relay-client/src/limits.rs");
    const cleanup = read("crates/batonly-relay/src/browser_cleanup.rs");
    const relayEnvelope = read("crates/batonly-relay/src/envelope.rs");
    const days = (re: RegExp, text: string, unit = 1) => {
      const m = re.exec(text);
      expect(m, String(re)).not.toBeNull();
      return Number((m?.[1] ?? "").replace(/_/g, "")) / unit;
    };
    // The production relay.toml and the backup script moved to the private operations repository (R25): the figures
    // connection_record_max_days and safety_copy_days are not checked against them from here.
    expect(days(/^\s*max_ttl: (\d+) \* 24 \* 3600,/m, limits)).toBe(r.waiting_message_max_days);
    // A file: the blob limit, plus the one day of the bucket's deleting rule (relay.md § Blobs).
    expect(days(/^\s*blob_max_ttl: (\d+) \* 24 \* 3600,/m, limits) + 1).toBe(r.file_max_days);
    // A record that a message was passed on or ran out lasts at most the longest lifetime an envelope may state.
    expect(days(/TTL_RANGE: std::ops::RangeInclusive<i64> = 60\.\.=([\d_]+);/, relayEnvelope, 86_400)).toBe(r.passed_on_record_max_days);
    expect(days(/^pub const SILENT_DAYS: i64 = (\d+);/m, cleanup)).toBe(r.browser_record_after_last_use_days);
    expect(days(/^pub const UNALLOWED_DAYS: i64 = (\d+);/m, cleanup)).toBe(r.browser_never_allowed_days);
    // The record of a computer with the app: 12 months after it last connected is the rule of #1666 (C77), counted as
    // 365 days in the relay's code.
    expect(r.app_device_record_after_last_connect_months).toBe(12);
    expect(days(/^pub const APP_SILENT_DAYS: i64 = (\d+);/m, read("crates/batonly-relay/src/app_cleanup.rs"))).toBe(365);
  });
});

describe("terms.html", () => {
  const page = "<title><!--batonly:terms-title--></title><main><!--batonly:terms--></main>";

  it("takes the terms and their escaped title, each slot exactly once", () => {
    expect(fillTermsPage(page, { html: "<p>x</p>", title: "A <b> & 'c'" })).toBe(
      "<title>A &#60;b&#62; &#38; &#39;c&#39;</title><main><p>x</p></main>",
    );
    expect(() => fillTermsPage("<main><!--batonly:terms--></main>", { html: "", title: "" })).toThrow(/exactly once/);
    expect(() => fillTermsPage(page + page, { html: "", title: "" })).toThrow(/exactly once/);
  });

  it("a $ in the terms is not read as a replacement pattern", () => {
    expect(fillTermsPage(page, { html: "<p>$& $1 $$</p>", title: "$'" })).toContain("<p>$& $1 $$</p>");
  });
});

describe("the built page's check, for the terms pages", () => {
  const INDEX =
    '<!doctype html><html><head><script type="module" crossorigin src="/assets/index-a.js"></script>' +
    '<link rel="stylesheet" crossorigin href="/assets/style-a.css"></head><body><div id="app"></div></body></html>';
  const TERMS = '<!doctype html><html class="terms-page"><head><link rel="stylesheet" crossorigin href="/assets/style-a.css"></head><body><main><h1>T</h1></main></body></html>';
  let dir = "";
  beforeEach(() => {
    dir = mkdtempSync(join(tmpdir(), "friend-page-terms-dist-"));
    mkdirSync(join(dir, "assets"));
    writeFileSync(join(dir, "index.html"), INDEX);
    for (const p of ["terms", "beta-terms", "privacy"]) writeFileSync(join(dir, `${p}.html`), TERMS);
    writeFileSync(join(dir, "assets", "index-a.js"), "console.log(1)");
    writeFileSync(join(dir, "assets", "style-a.css"), "body{margin:0}");
    writeFileSync(join(dir, "_headers"), cloudflareHeadersFile("test"));
  });
  afterEach(() => rmSync(dir, { recursive: true, force: true }));
  const problems = () => (checkDist("test", dir) as string[]).join("\n");

  it("passes a build with its terms pages, linking to one another", () => {
    writeFileSync(join(dir, "privacy.html"), TERMS.replace("<h1>T</h1>", '<h1>T</h1><a href="/terms">t</a><a href="/beta-terms">b</a>'));
    expect(problems()).toBe("");
  });

  it("fails without a terms page, or with its slots still empty", () => {
    for (const p of ["terms", "beta-terms", "privacy"]) {
      rmSync(join(dir, `${p}.html`));
      expect(problems()).toMatch(new RegExp(`no ${p}\\.html`));
      writeFileSync(join(dir, `${p}.html`), TERMS.replace("<h1>T</h1>", "<!--batonly:terms-->"));
      expect(problems()).toMatch(new RegExp(`${p}\\.html still holds a slot`));
      writeFileSync(join(dir, `${p}.html`), TERMS);
    }
  });

  it("fails on a link in a terms page to anything but the terms pages", () => {
    for (const a of ['<a href="https://example.com/">x</a>', '<a href="/pair">x</a>', '<a href="/terms" target="_blank">x</a>', '<a href="//terms">x</a>', "<a>x</a>"]) {
      writeFileSync(join(dir, "privacy.html"), TERMS.replace("<h1>T</h1>", `<h1>T</h1>${a}`));
      expect(problems(), a).toMatch(/privacy\.html (?:has a link|points to)/);
    }
    writeFileSync(join(dir, "index.html"), INDEX.replace("<body>", '<body><a href="/terms">t</a>'));
    expect(problems()).toMatch(/index\.html points to something/);
  });

  it("fails on any script in terms.html, its own file or not, and on what index.html may not have either", () => {
    for (const [html, want] of [
      [TERMS.replace("</head>", '<script type="module" src="/assets/index-a.js"></script></head>'), /terms\.html has a script/],
      [TERMS.replace("<main>", "<main><script>alert(1)</script>"), /terms\.html has an inline script/],
      [TERMS.replace("<main>", "<main><style>b{}</style>"), /terms\.html has a <style>/],
      [TERMS.replace("<main>", '<main style="color:red">'), /terms\.html has a style attribute/],
      [TERMS.replace("<main>", '<main onclick="x()">'), /terms\.html has an event handler/],
      [TERMS.replace("/assets/style-a.css", "https://cdn.example.com/a.css"), /terms\.html links to something/],
      [TERMS.replace("<main>", '<main><img src="https://example.com/t.png">'), /terms\.html points to something/],
      [TERMS.replace("<main>", "<main><iframe></iframe>"), /terms\.html has an iframe/],
    ] as const) {
      writeFileSync(join(dir, "terms.html"), html);
      expect(problems()).toMatch(want);
    }
  });
});

describe("the live check fetches the terms where the link points", () => {
  it("the page at /, terms.html at /terms, any other file at its own path", () => {
    expect(servedPath("index.html")).toBe("/");
    expect(servedPath("terms.html")).toBe("/terms");
    expect(servedPath("assets/a.js")).toBe("/assets/a.js");
    expect(servedPath("assets/x.html")).toBe("/assets/x.html");
  });

  it("passes a host that serves terms.html at /terms, as the local server does", async () => {
    const dir = mkdtempSync(join(tmpdir(), "friend-page-terms-live-"));
    try {
      writeFileSync(join(dir, "index.html"), "<!doctype html><p>page</p>");
      writeFileSync(join(dir, "terms.html"), "<!doctype html><p>terms</p>");
      writeFileSync(join(dir, "_headers"), cloudflareHeadersFile("test"));
      const { createHash } = await import("node:crypto");
      const sum = (f: string) => createHash("sha256").update(readFileSync(join(dir, f))).digest("hex");
      const sums = `${sum("index.html")}  index.html\n${sum("terms.html")}  terms.html\n`;
      const server = await serveDist(dir, { https: false });
      try {
        expect(await checkPage("test", sums, server.origin)).toEqual([]);
        const res = await fetch(`${server.origin}/terms`);
        expect(await res.text()).toBe("<!doctype html><p>terms</p>");
      } finally {
        await server.close();
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
