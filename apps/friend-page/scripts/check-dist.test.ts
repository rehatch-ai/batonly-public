import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { checkDist, checkSource, checkStyles, cssClasses } from "./check-dist.mjs";
import { cloudflareHeadersFile } from "../deploy/headers.mjs";

const GOOD_HTML =
  '<!doctype html><html><head><script type="module" crossorigin src="/assets/index-a.js"></script>' +
  '<link rel="stylesheet" crossorigin href="/assets/style-a.css"></head><body><div id="app"></div></body></html>';

let dir = "";
beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), "friend-page-dist-"));
  mkdirSync(join(dir, "assets"));
  writeFileSync(join(dir, "index.html"), GOOD_HTML);
  // The three terms pages (C75): no script; their cases are in terms.test.ts.
  for (const page of ["terms", "beta-terms", "privacy"]) {
    writeFileSync(join(dir, `${page}.html`), '<!doctype html><link rel="stylesheet" href="/assets/style-a.css"><main><h1>T</h1></main>');
  }
  writeFileSync(join(dir, "assets", "index-a.js"), 'const ns="http://www.w3.org/2000/svg";console.log(ns)');
  writeFileSync(join(dir, "assets", "style-a.css"), "body{margin:0}");
  writeFileSync(join(dir, "_headers"), cloudflareHeadersFile("test"));
});
afterEach(() => rmSync(dir, { recursive: true, force: true }));

const problems = () => checkDist("test", dir) as string[];

describe("the built page's check", () => {
  it("passes a clean build", () => {
    expect(problems()).toEqual([]);
  });

  it("fails without _headers, or with the other address's headers", () => {
    rmSync(join(dir, "_headers"));
    expect(problems().join("\n")).toMatch(/_headers/);
    writeFileSync(join(dir, "_headers"), cloudflareHeadersFile("production"));
    expect(problems().join("\n")).toMatch(/does not set exactly/);
  });

  it("fails when a header is missing or changed", () => {
    const text = cloudflareHeadersFile("test");
    writeFileSync(join(dir, "_headers"), text.replace(/^ {2}X-Content-Type-Options:.*\n/m, ""));
    expect(problems().join("\n")).toMatch(/does not set exactly/);
    writeFileSync(join(dir, "_headers"), text.replace("worker-src 'none'", "worker-src 'self'"));
    expect(problems().join("\n")).toMatch(/does not set exactly/);
    writeFileSync(join(dir, "_headers"), text.replace("  ! Access-Control-Allow-Origin\n", ""));
    expect(problems().join("\n")).toMatch(/does not remove Access-Control-Allow-Origin/);
  });

  it("fails on an inline script, an outside script or an inline style", () => {
    writeFileSync(join(dir, "index.html"), GOOD_HTML.replace("<body>", "<body><script>alert(1)</script>"));
    expect(problems().join("\n")).toMatch(/inline script/);
    writeFileSync(join(dir, "index.html"), GOOD_HTML.replace("/assets/index-a.js", "https://cdn.example.com/x.js"));
    expect(problems().join("\n")).toMatch(/not one of its own files/);
    writeFileSync(join(dir, "index.html"), GOOD_HTML.replace("<body>", "<body><style>b{}</style>"));
    expect(problems().join("\n")).toMatch(/<style>/);
  });

  it("fails on another address, a cookie, a service worker, eval or a policy of its own", () => {
    const js = join(dir, "assets", "index-a.js");
    for (const [code, want] of [
      ['fetch("https://analytics.example.com/hit")', /names another address/],
      ["document.cookie='a=b'", /cookie/],
      ['navigator.serviceWorker.register("/sw.js")', /service worker/],
      ['new Worker("/w.js")', /a worker/],
      ['eval("1")', /eval/],
      ['trustedTypes.createPolicy("mine",{})', /policy of its own/],
    ] as const) {
      writeFileSync(js, code);
      expect(problems().join("\n")).toMatch(want);
    }
  });

  it("fails on a link handed to the app's own scheme (C42)", () => {
    const js = join(dir, "assets", "index-a.js");
    for (const code of ['location.href="batonly://pair#"+h', "const s='batonly:'+'//pair'", "x=`BATONLY:pair`"]) {
      writeFileSync(js, code);
      expect(problems().join("\n")).toMatch(/names the app's own scheme/);
    }
    for (const code of ['const e="https://batonly.ai/ext/task/v1"', 'const t="Things we share with Batonly: none"']) {
      writeFileSync(js, code);
      expect(problems()).toEqual([]);
    }
  });

  it("allows the bare https scheme with no host (#882), and nothing that names a host after it", () => {
    const js = join(dir, "assets", "index-a.js");
    writeFileSync(js, 'if(!s.startsWith("https://"))return null;');
    expect(problems()).toEqual([]);
    for (const code of ['const u="https://e"', 'const u="https://."', 'const u="https:///x"']) {
      writeFileSync(js, code);
      expect(problems().join("\n")).toMatch(/names another address/);
    }
  });

  it("allows the relay and the file store of its own address only", () => {
    const js = join(dir, "assets", "index-a.js");
    writeFileSync(js, 'const r="wss://staging-relay.batonly.ai:2096"');
    expect(problems()).toEqual([]);
    writeFileSync(js, 'const r="wss://relay.batonly.ai"');
    expect(problems().join("\n")).toMatch(/names another address: wss:\/\/relay\.batonly\.ai/);
  });

  it("allows the page's own origin with a path in static meta tags, and not another origin", () => {
    writeFileSync(
      join(dir, "index.html"),
      GOOD_HTML.replace(
        "<head>",
        '<head><meta property="og:image" content="https://batonly-friend-page-test.pages.dev/share-picture.png">',
      ),
    );
    expect(problems()).toEqual([]);
    writeFileSync(
      join(dir, "index.html"),
      GOOD_HTML.replace(
        "<head>",
        '<head><meta property="og:image" content="https://elsewhere.example/share-picture.png">',
      ),
    );
    expect(problems().join("\n")).toMatch(/names another address: https:\/\/elsewhere\.example\/share-picture\.png/);
  });

  it("fails on files the host would run or read as configuration", () => {
    for (const f of ["_worker.js", "_routes.json", "_redirects"]) {
      writeFileSync(join(dir, f), "x");
      expect(problems().join("\n")).toMatch(/a name the host runs/);
      rmSync(join(dir, f));
    }
    mkdirSync(join(dir, "functions"));
    writeFileSync(join(dir, "functions", "_middleware.js"), "x");
    expect(problems().join("\n")).toMatch(/functions\/_middleware\.js: a name the host runs/);
  });

  it("fails on protocol-relative, unquoted or single-quoted outside addresses, and a meta refresh", () => {
    const js = join(dir, "assets", "index-a.js");
    writeFileSync(js, 'fetch("//evil.example/x")');
    expect(problems().join("\n")).toMatch(/names another address: \/\/evil\.example/);
    writeFileSync(js, "a{background:url(//evil.example/i.png)}");
    expect(problems().join("\n")).toMatch(/names another address/);
    writeFileSync(js, "const ok = 1 // a comment, not an address");
    expect(problems()).toEqual([]);
    for (const tag of ["<link href=//evil.example/a.css>", "<img src='//evil.example/i.png'>", "<img src=https://evil.example/i.png>"]) {
      writeFileSync(join(dir, "index.html"), GOOD_HTML.replace("<body>", `<body>${tag}`));
      expect(problems().join("\n")).toMatch(/not one of its own files/);
    }
    writeFileSync(join(dir, "index.html"), GOOD_HTML.replace("<head>", '<head><meta http-equiv="refresh" content="0;url=/x">'));
    expect(problems().join("\n")).toMatch(/http-equiv/);
  });

  it("fails on a source map or an unexpected kind of file", () => {
    writeFileSync(join(dir, "assets", "index-a.js.map"), "{}");
    expect(problems().join("\n")).toMatch(/source map/);
    rmSync(join(dir, "assets", "index-a.js.map"));
    writeFileSync(join(dir, "sw.json"), "{}");
    expect(problems().join("\n")).toMatch(/not a kind of file/);
  });
});

describe("the page's source check", () => {
  it("passes the page's own source", () => {
    expect(checkSource(join(__dirname, "..", "src"))).toEqual([]);
  });

  it("fails on raw HTML, a policy or a cookie in the source", () => {
    const src = join(dir, "src");
    mkdirSync(src);
    writeFileSync(join(src, "A.svelte"), "<p>{@html x}</p>");
    writeFileSync(join(src, "b.ts"), "el.innerHTML = s; trustedTypes.createPolicy('x', {}); document.cookie;");
    const all = (checkSource(src) as string[]).join("\n");
    expect(all).toMatch(/\{@html\}/);
    expect(all).toMatch(/writes raw HTML/);
    expect(all).toMatch(/Trusted Types policy/);
    expect(all).toMatch(/cookie/);
  });

  it("skips test files only: exact rule, shipped files stay strict", () => {
    const src = join(dir, "src");
    mkdirSync(join(src, "glove", "test"), { recursive: true });
    const raw = "el.innerHTML = s; /insertAdjacentHTML/;";
    // Test files (the policy test names the forbidden words in its own regexes) are not scanned.
    writeFileSync(join(src, "glove", "test", "policy.test.mjs"), raw);
    writeFileSync(join(src, "glove", "test", "helper.mjs"), raw);
    writeFileSync(join(src, "glove", "a.test.ts"), raw);
    writeFileSync(join(src, "glove", "b.test.js"), raw);
    expect(checkSource(src)).toEqual([]);
    // Anything else under src is still scanned, whatever it is named.
    for (const name of ["glove/view.mjs", "glove/view.ts", "glove/View.svelte", "glove/tests.mjs", "glove/contest.mjs", "glove/test.mjs", "glove/mytest/x.mjs", "glove/x.test.css.mjs", "test.svelte"]) {
      mkdirSync(join(src, name.split("/").slice(0, -1).join("/") || "."), { recursive: true });
      writeFileSync(join(src, name), raw);
      expect((checkSource(src) as string[]).join("\n"), name).toContain(`${name}: writes raw HTML`);
      rmSync(join(src, name));
    }
    // A shipped file cannot reach a test file to hide it from the scan.
    writeFileSync(join(src, "glove", "main.mjs"), 'import "./test/helper.mjs";');
    expect((checkSource(src) as string[]).join("\n")).toMatch(/imports a test file/);
  });

  it("no test file is an entry of the build", () => {
    const cfg = readFileSync(join(__dirname, "..", "vite.config.ts"), "utf8");
    // The only entries are index.html and the three terms pages (C75): no lib, and no other input that
    // could name a test.
    const input =
      'rolldownOptions: {\n        input: { index: "index.html", terms: "terms.html", "beta-terms": "beta-terms.html", privacy: "privacy.html" },\n      },';
    expect(cfg.split(input)).toHaveLength(2);
    expect(cfg.replace(input, "")).not.toMatch(/rollupOptions|rolldownOptions|lib\s*:|\binput\b/);
    for (const page of ["index.html", "terms.html", "beta-terms.html", "privacy.html"]) {
      expect(readFileSync(join(__dirname, "..", page), "utf8")).not.toMatch(/\.test\./);
    }
  });
});

describe("the page's stylesheets are part of the build", () => {
  let src = "";
  beforeEach(() => {
    src = mkdtempSync(join(tmpdir(), "friend-page-src-"));
    mkdirSync(join(src, "list", "test"), { recursive: true });
    writeFileSync(join(src, "list", "list.css"), "/* .not-a-class */ .card-list { margin: 0 } .card-row:focus > .dot, main:has(> .hands) { padding: .5rem }");
    // A test's stylesheet is not the page's.
    writeFileSync(join(src, "list", "test", "fixture.css"), ".only-in-a-test { color: red }");
  });
  afterEach(() => rmSync(src, { recursive: true, force: true }));

  it("reads the class selectors of a stylesheet, not its comments or values", () => {
    expect(cssClasses("/* .x */ a.b, .c:hover > .d-e { margin: .5rem } @media (min-width: 40rem) { .f { x: 1.5px } }")).toEqual(["b", "c", "d-e", "f"]);
    expect(cssClasses('@charset "UTF-8";.g{margin:0}@import url("x.css");.h{}')).toEqual(["g", "h"]);
  });

  it("passes when every class of every stylesheet is in the built CSS, minified", () => {
    writeFileSync(join(dir, "assets", "style-a.css"), "body{margin:0}.card-list{margin:0}.card-row:focus>.dot,main:has(>.hands){padding:.5rem}");
    expect(checkStyles(src, dir)).toEqual([]);
  });

  it("fails when a stylesheet is left out of the build, naming what is missing", () => {
    expect(checkStyles(src, dir)).toEqual(["list/list.css is not part of the build: .card-list, .card-row, .dot, .hands missing from the built CSS"]);
    writeFileSync(join(dir, "assets", "style-a.css"), ".card-list{margin:0}.card-row:focus>.dot{}");
    expect(checkStyles(src, dir)).toEqual(["list/list.css is not part of the build: .hands missing from the built CSS"]);
  });
});
