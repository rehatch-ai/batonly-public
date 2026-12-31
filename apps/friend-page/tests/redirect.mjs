// The invite link's fragment over the batonly.ai/pair redirect (C42, #1443; design note part one, N7: "C42 checks
// this on every browser we promise"). Two servers on 127.0.0.1, each its own origin: the "site" answers every form
// of each address of SITE_REDIRECTS (deploy/targets.mjs: /pair only) as the zone rule does (deploy/redirect-rules.mjs: a 302
// with an empty body, Location the page's address with its origin swapped for the local one), and the "page" answers any
// path with a small page. In Chromium, Firefox and WebKit, opening `<site>/pair#<payload>` must land on the page's
// own address with the fragment kept, and neither server may ever see the fragment. The main site serves /terms,
// /beta-terms and /privacy itself, so they are not redirected here.
//
//   pnpm test:redirect
//
// FRIEND_PAGE_BROWSERS (default chromium,firefox,webkit) picks what runs; a browser that is not installed is a
// failure, not a skip. Firefox gets its own data folders, as in tests/browser.mjs. Needs no build. Tests only.

import { mkdtemp, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { chromium, firefox, webkit } from "playwright";
import { SITE_REDIRECTS, TARGETS, redirectPaths } from "../deploy/targets.mjs";

const ENGINES = { chromium, firefox, webkit };
const browsers = (process.env.FRIEND_PAGE_BROWSERS ?? "chromium,firefox,webkit").split(",").map((s) => s.trim()).filter(Boolean);
// A link's fragment has the shape of an invite's payload: base64url, long.
const PAYLOAD = "v1.Yw8Qm-Ab_cd".padEnd(180, "x9");

/** @type {string[]} every request line either server saw */
const seen = [];

/** @param {import("node:http").RequestListener} handler */
async function listen(handler) {
  const server = createServer((req, res) => {
    seen.push(req.url ?? "");
    handler(req, res);
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", () => done(undefined)));
  const address = /** @type {import("node:net").AddressInfo} */ (server.address());
  return { origin: `http://127.0.0.1:${address.port}`, close: () => new Promise((done) => server.close(done)) };
}

const page = await listen((_req, res) => {
  res.writeHead(200, { "content-type": "text/html; charset=utf-8", "cache-control": "no-cache" });
  res.end("<!doctype html><title>page</title><p>page</p>");
});
/** @param {string} to the real address, moved to the local page server */
const local = (to) => to.replace(TARGETS.production.origin, page.origin);
const site = await listen((req, res) => {
  const path = new URL(req.url ?? "/", "http://x").pathname;
  const r = SITE_REDIRECTS.find((x) => redirectPaths(x).includes(path));
  if (!r) {
    res.writeHead(404, { "content-type": "text/plain" });
    res.end("not found");
    return;
  }
  res.writeHead(r.status, { location: local(r.to), "content-length": "0" });
  res.end();
});

const work = await mkdtemp(join(tmpdir(), "batonly-friend-page-redirect-test-"));
const launchOptions = {
  chromium: {},
  firefox: { env: { ...process.env, MOZ_APP_DATA: join(work, "app-data"), MOZ_LOCAL_APP_DATA: join(work, "local-app-data") } },
  webkit: {},
};

let failed = 0;
/** @param {boolean} ok @param {string} what */
function expect(ok, what) {
  console.log(`${ok ? "ok  " : "FAIL"} ${what}`);
  if (!ok) failed++;
}

expect(
  SITE_REDIRECTS.map((r) => r.name).join(",") === "pair",
  "only /pair is redirected; /terms, /beta-terms and /privacy stay on the main site",
);

try {
  for (const b of browsers) {
    const engine = ENGINES[/** @type {keyof typeof ENGINES} */ (b)];
    if (!engine) throw new Error(`unknown browser ${b}`);
    const browser = await engine.launch(launchOptions[/** @type {keyof typeof launchOptions} */ (b)]);
    try {
      for (const r of SITE_REDIRECTS) {
        for (const path of redirectPaths(r)) {
          const context = await browser.newContext();
          const tab = await context.newPage();
          const invite = r.name === "pair";
          const from = `${site.origin}${path}${invite ? `#${PAYLOAD}` : ""}`;
          await tab.goto(from, { waitUntil: "load" });
          const at = await tab.evaluate(() => ({ href: location.href, hash: location.hash }));
          const want = `${local(r.to)}${invite ? `#${PAYLOAD}` : ""}`;
          expect(at.href === want, `${b} ${path}${invite ? "#…" : ""}: lands on ${want.replace(PAYLOAD, "…")} (got ${at.href.replace(PAYLOAD, "…")})`);
          if (invite) expect(at.hash === `#${PAYLOAD}`, `${b} ${path}: the fragment arrives whole`);
          await context.close();
        }
      }
    } finally {
      await browser.close();
    }
  }
  expect(seen.length > 0 && seen.every((u) => !u.includes("#") && !u.includes(PAYLOAD)), "neither server ever saw the fragment");
} finally {
  await Promise.all([site.close(), page.close()]);
  await rm(work, { recursive: true, force: true });
}

if (failed) {
  console.error(`${failed} check(s) failed`);
  process.exit(1);
}
console.log("ok: the batonly.ai/pair redirect lands on the page's own, and an invite's fragment survives the redirect, in every browser tried");
