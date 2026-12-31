// The browser test (C55) on the JOINED page (C67 part two, #1468): the built test page, in real browsers, opens an
// invite link from the owner's real connector daemon (the owner harness, crates/batonly-connector/examples/
// friend_page_owner.rs) on a real relay, joins, draws the list of cards, opens a card, passes it and takes the piece back. Through all
// of it, as tests/browser.mjs checks on the first screen:
//
//   - every request goes to the page's own origin or to its relay;
//   - nothing breaks the content policy, and no script error is thrown;
//   - no cookie exists and no service worker is registered;
//   - the page's envelopes reach the relay, and the owner's computer lets the page in (its card is listed);
//   - every envelope the local relay stored is sealed and holds none of the card's names or words.
//
// The page is dist/test with one change, made in a copy under the temp folder: the relay address of the test build
// (deploy/targets.mjs) is replaced by the harness's loopback relay, in the bundle and in the connect-src of _headers
// (`ws://127.0.0.1:*`, as the relay's port is known only after the page is served). A link names its relay and the
// page joins only on its own relay (relay/allowed.mjs relayUrlFor), so this is the one way to join a local relay
// with the shipped code. Nothing else of the build is touched.
//
//   core-wasm/build.sh && pnpm build test && cargo build -p batonly-connector --example friend_page_owner
//   pnpm test:browser-joined
//
// The whole path runs in each browser: join, the list, the card, the gaps filled, Pass, the piece back; every text the page
// shows is checked by tests/page-words.mjs (no device code of either side; no letter standing for a person). Then a
// first friend of an owner who lends no skill (#861): the list with its one row, "Something else", never a blank page;
// and a card the page cannot read (#861, case 2): Dee's sentence and "Try again".
//
// Unix only (the harness path has no .exe; CI runs it on macOS and Linux). OWNER_BIN overrides the harness's path; FRIEND_PAGE_BROWSERS (default chromium,firefox,webkit) picks the browsers.
// Firefox gets its own data folders, as in tests/browser.mjs. Tests only: nothing of Playwright ships.

import { spawn } from "node:child_process";
import { cp, mkdtemp, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { chromium, firefox, webkit } from "playwright";
import { TARGETS } from "../deploy/targets.mjs";
import { SUBPROTOCOL } from "../src/relay/settings.mjs";
import { ALLOWED, ATTRS } from "../src/card/markdown.mjs";
import { HOSTILE } from "../src/card/test/hostile-corpus.mjs";
import { problemsIn } from "./page-words.mjs";
import { sealedProblems } from "./relay-sealed.mjs";
import { serveDist } from "./serve.mjs";

const root = resolve(fileURLToPath(new URL("..", import.meta.url)));
const repo = resolve(root, "../..");
const ownerBin = process.env.OWNER_BIN || join(repo, "target/debug/examples/friend_page_owner");
const ENGINES = { chromium, firefox, webkit };
const browsers = (process.env.FRIEND_PAGE_BROWSERS ?? "chromium,firefox,webkit").split(",").map((s) => s.trim()).filter(Boolean);
const STAGING_RELAY = TARGETS.test.relay;
const WAIT_MS = 30_000;

// The piece (#882): the agent's markdown, Dee's look, then the hostile corpus (src/card/test/hostile-corpus.mjs) in the
// same piece. An entry with a code fence is left out (one fence without its end draws the whole piece as plain text,
// which the Node tests check), and so is one with a control character the agent's text cannot carry.
const PIECE = [
  "# The plan",
  "Day one: **the river**. Day two: _the hills_.",
  "",
  "3. pack",
  "4. go",
  "",
  "- see [the guide](https://www.example.com/guide)",
  "- https://example.org/map",
  "",
  "```",
  "  keep   <b>these</b> spaces",
  "```",
  "",
  "~~~csv",
  "a,b",
  "~~~",
  "",
  "---",
  "",
  ...HOSTILE.filter((h) => !h.includes("```") && !/[\u0000-\u0008\u000b-\u001f]/.test(h)).flatMap((h) => [h, ""]),
].join("\n");
const pageNeedles = new Set(["Trip planner", "Plans a trip", "Plan the trip.", "Plans trips.", "trip-planner", "a2a.request", "SendMessage", "pass_card", "invite.request", PIECE]);

let failed = 0;
/** @param {boolean} ok @param {string} what */
function expect(ok, what) {
  console.log(`${ok ? "ok  " : "FAIL"} ${what}`);
  if (!ok) failed++;
}

/** The owner harness: one JSON line in per op, one out per answer; the first line out is `{ready, link, relay}`. */
function startOwner(/** @type {string} */ origin) {
  const child = spawn(ownerBin, ["--origin", origin], { stdio: ["pipe", "pipe", "inherit"] });
  const lines = createInterface({ input: child.stdout });
  /** @type {Map<string, (v: any) => void>} */
  const answers = new Map();
  /** @type {Map<string, (e: Error) => void>} */
  const failures = new Map();
  let n = 0;
  /** @type {(v: any) => void} */
  let readyLine = () => {};
  /** @type {Promise<{link: string, relay: string}>} */
  const ready = new Promise((ok, fail) => {
    readyLine = ok;
    child.once("exit", (code) => {
      fail(new Error(`the owner harness stopped (${code})`));
      // An op still waiting for its answer fails now, not at the job's limit.
      for (const f of failures.values()) f(new Error(`the owner harness stopped (${code})`));
    });
  });
  lines.on("line", (line) => {
    const v = JSON.parse(line);
    if (v.ready) return readyLine(v);
    answers.get(v.id)?.(v);
    answers.delete(v.id);
  });
  /** @param {object & {op: string}} c @returns {Promise<any>} */
  const ask = (c) => new Promise((ok, fail) => {
    const id = `c${++n}`;
    failures.set(id, fail);
    answers.set(id, (v) => { failures.delete(id); if (v.ok) ok(v.result); else fail(new Error(`${c.op}: ${v.error}`)); });
    child.stdin.write(`${JSON.stringify({ id, ...c })}\n`);
  });
  return {
    ready,
    ask,
    quit() {
      if (child.exitCode !== null) return Promise.resolve();
      child.stdin.write('{"op":"quit"}\n');
      return new Promise((ok) => child.once("exit", ok));
    },
  };
}

/**
 * WebKit applies the policy's upgrade-insecure-requests to a WebSocket on loopback too, so the page dials
 * `wss://127.0.0.1:<port>` where the harness's relay speaks plain WebSocket. In WebKit only, the test carries the
 * page's socket to the relay through the browser tool (Playwright's routeWebSocket), frame for frame: the page still
 * runs its own code, and the relay still sees every envelope.
 * @param {import("playwright").Page} page @param {string} relay `ws://127.0.0.1:<port>` @param {string} origin the page's
 */
async function bridgeRelay(page, relay, origin) {
  const port = new URL(relay).port;
  await page.routeWebSocket(new RegExp(`^wss?://127\\.0\\.0\\.1:${port}/`), (route) => {
    // The page's own subprotocol and Origin, as the browser sends them (undici's WebSocket takes headers).
    const upstream = new WebSocket(`${relay}${new URL(route.url()).pathname}`, /** @type {any} */ ({ protocols: [SUBPROTOCOL], headers: { origin } }));
    if (process.env.E2E_DEBUG) for (const ev of ["open", "close", "error"]) upstream.addEventListener(ev, (e) => console.error("bridge", ev, /** @type {any} */ (e).code ?? ""));
    upstream.binaryType = "arraybuffer";
    /** @type {(string | Buffer)[]} */
    const early = [];
    upstream.addEventListener("open", () => {
      for (const m of early.splice(0)) upstream.send(m);
    });
    upstream.addEventListener("message", (e) => route.send(typeof e.data === "string" ? e.data : Buffer.from(e.data)));
    upstream.addEventListener("close", (e) => route.close({ code: e.code === 1005 ? 1000 : e.code, reason: e.reason }));
    upstream.addEventListener("error", () => route.close({ code: 1011, reason: "relay bridge" }));
    route.onMessage((m) => (upstream.readyState === WebSocket.OPEN ? upstream.send(m) : early.push(m)));
    route.onClose(() => upstream.close());
  });
}

/** Replaces every `from` with `to` in each file of `dir` whose name passes `pick`; returns how many it replaced. */
async function replaceIn(/** @type {string} */ dir, /** @type {(name: string) => boolean} */ pick, /** @type {string} */ from, /** @type {string} */ to) {
  let count = 0;
  for (const name of await readdir(dir)) {
    if (!pick(name)) continue;
    const text = await readFile(join(dir, name), "utf8");
    const parts = text.split(from);
    if (parts.length === 1) continue;
    count += parts.length - 1;
    await writeFile(join(dir, name), parts.join(to));
  }
  return count;
}

/**
 * An owner who lends no skill (#861): the connector's card then has no `skills` member, which the page took for a card
 * it could not read and showed nothing, for ever. A first friend now sees the list with its one row, "Something else"
 * (the grant's `plain_chat`; the owner's own "Something else" switch is checked by the owner's computer when a card is
 * passed, policy.rs, and is not in the grant). The list with nothing at all in it (Dee's two sentences and "Check
 * again") needs a grant with `plain_chat: never`, which the owner's switches do not make: list-model.test.mjs and
 * page.test.mjs draw it.
 * @param {string} b @param {any} engine @param {{origin: string}} server @param {string} dist
 */
async function lendsNoSkill(b, engine, server, dist) {
  const what = `${b}, no skill lent`;
  const owner = startOwner(server.origin);
  owner.ready.catch(() => {});
  const browser = await engine.launch(launchOptions[/** @type {keyof typeof launchOptions} */ (b)]);
  try {
    const ready = await owner.ready;
    await owner.ask({ op: "call", name: "skill.switch_off", params: { agent: "shared", skill: "trip-planner" } });
    const relay = new URL(ready.relay).origin.replace(/^http/, "ws");
    const assets = join(dist, "assets");
    await rm(assets, { recursive: true, force: true });
    await cp(join(root, "dist", "test", "assets"), assets, { recursive: true });
    await replaceIn(assets, (n) => n.endsWith(".js"), STAGING_RELAY, relay);
    const context = await browser.newContext({ ignoreHTTPSErrors: true });
    const page = await context.newPage();
    if (b === "webkit") await bridgeRelay(page, relay, server.origin);
    /** @type {string[]} */
    const errors = [];
    page.on("pageerror", (e) => errors.push(String(e)));
    await page.goto(`${server.origin}/#${ready.link.split("#")[1]}`, { waitUntil: "load" });
    const row = page.locator("button.card-row-button");
    const listed = await row.first().waitFor({ state: "visible", timeout: WAIT_MS }).then(() => true, () => false);
    expect(listed, `${what}: not blank, the list shows`);
    if (listed) expect((await row.allInnerTexts()).join("|") === "Something else", `${what}: its one row, "Something else"`);
    expect(errors.length === 0, `${what}: no script error${errors.length ? `: ${errors.join("; ")}` : ""}`);
    await context.close();
  } finally {
    await browser.close();
    await owner.quit();
  }
}

/**
 * A card this page cannot read (#861, case 2), as from an owner's Batonly of another version: the bundle served is
 * changed in one place, the compute extension's address it looks for (`src/engine/wire.mjs` COMPUTE_EXT), so the real
 * connector's card, signed and verified, is one this page does not know. The friend reads Dee's sentence and "Try
 * again", never a blank page; "Try again" asks again and gets the same sentence.
 * @param {string} b @param {any} engine @param {{origin: string}} server @param {string} dist
 */
async function cannotRead(b, engine, server, dist) {
  const what = `${b}, a card the page cannot read`;
  const owner = startOwner(server.origin);
  owner.ready.catch(() => {});
  const browser = await engine.launch(launchOptions[/** @type {keyof typeof launchOptions} */ (b)]);
  try {
    const ready = await owner.ready;
    const relay = new URL(ready.relay).origin.replace(/^http/, "ws");
    const assets = join(dist, "assets");
    await rm(assets, { recursive: true, force: true });
    await cp(join(root, "dist", "test", "assets"), assets, { recursive: true });
    await replaceIn(assets, (n) => n.endsWith(".js"), STAGING_RELAY, relay);
    expect(await replaceIn(assets, (n) => n.endsWith(".js"), "https://batonly.ai/ext/compute/v1", "https://batonly.ai/ext/compute/v0") >= 1, `${what}: the bundle looks for another extension`);
    const context = await browser.newContext({ ignoreHTTPSErrors: true });
    const page = await context.newPage();
    if (b === "webkit") await bridgeRelay(page, relay, server.origin);
    /** @type {string[]} */
    const errors = [];
    page.on("pageerror", (e) => errors.push(String(e)));
    await page.goto(`${server.origin}/#${ready.link.split("#")[1]}`, { waitUntil: "load" });
    const text = "This page can't read what Sam's agent sent. Sam may need to update Batonly. Tell Sam, then try again.";
    const line = page.locator('p.page-sentence[data-code="unreadable"]');
    const shown = await line.waitFor({ state: "visible", timeout: WAIT_MS }).then(() => true, () => false);
    expect(shown, `${what}: not blank, the page says so`);
    if (shown) {
      expect((await line.innerText()) === text, `${what}: Dee's sentence`);
      const again = page.locator('button.page-button[data-code="unreadable"]');
      expect((await again.innerText()) === "Try again", `${what}: the one button "Try again"`);
      await again.click();
      const back = await line.waitFor({ state: "visible", timeout: WAIT_MS }).then(() => true, () => false);
      expect(back && (await line.innerText()) === text, `${what}: "Try again" asks again, and the same card gets the same sentence`);
      const seen = await owner.ask({ op: "relay_seen" });
      const codes = [...new Set(seen.flatMap((e) => { const h = JSON.parse(e.raw).h; return [h.from, h.to]; }))];
      const problems = problemsIn(`${what}, visible text`, await page.locator("body").innerText(), codes);
      expect(problems.length === 0, `${what}: no device code and no letter for a person${problems.length ? `: ${problems.join("; ")}` : ""}`);
    }
    expect(errors.length === 0, `${what}: no script error${errors.length ? `: ${errors.join("; ")}` : ""}`);
    await context.close();
  } finally {
    await browser.close();
    await owner.quit();
  }
}

const work = await mkdtemp(join(tmpdir(), "batonly-friend-page-joined-test-"));
const launchOptions = {
  chromium: {},
  firefox: { env: { ...process.env, MOZ_APP_DATA: join(work, "app-data"), MOZ_LOCAL_APP_DATA: join(work, "local-app-data") } },
  webkit: {},
};

try {
  const dist = join(work, "dist");
  await cp(join(root, "dist", "test"), dist, { recursive: true });
  // The connect-src first: the server reads _headers when it starts.
  expect(await replaceIn(dist, (n) => n === "_headers", STAGING_RELAY, "ws://127.0.0.1:*") === 1, "the test build's policy names its relay once");
  const server = await serveDist(dist);
  try {
    for (const b of browsers) {
      const engine = ENGINES[/** @type {keyof typeof ENGINES} */ (b)];
      if (!engine) throw new Error(`unknown browser ${b}`);
      // One owner per browser: a link is spent by the first device that joins.
      const owner = startOwner(server.origin);
      owner.ready.catch(() => {}); // awaited below; a harness that stops first fails there, not as an unhandled rejection
      const browser = await engine.launch(launchOptions[/** @type {keyof typeof launchOptions} */ (b)]);
      try {
        const ready = await owner.ready;
        const relay = new URL(ready.relay).origin.replace(/^http/, "ws");
        // The bundle as served is read again for each browser: put this owner's relay in a fresh copy of the bundle.
        const assets = join(dist, "assets");
        await rm(assets, { recursive: true, force: true });
        await cp(join(root, "dist", "test", "assets"), assets, { recursive: true });
        expect(await replaceIn(assets, (n) => n.endsWith(".js"), STAGING_RELAY, relay) >= 1, `${b}: the bundle names the harness's relay`);

        // WebKit at an iPhone's width (#1791: Tess's real iPhone); Chromium at its default.
        const context = await browser.newContext({ ignoreHTTPSErrors: true, ...(b === "webkit" ? { viewport: { width: 390, height: 844 } } : {}) });
        const page = await context.newPage();
        if (b === "webkit") await bridgeRelay(page, relay, server.origin);
        /** @type {string[]} */
        const requests = [];
        /** @type {string[]} */
        const errors = [];
        page.on("request", (r) => requests.push(r.url()));
        page.on("websocket", (w) => requests.push(w.url()));
        page.on("pageerror", (e) => errors.push(String(e)));
        await page.addInitScript(() => {
          /** @type {any} */ (window).__violations = [];
          document.addEventListener("securitypolicyviolation", (e) => {
            /** @type {any} */ (window).__violations.push(`${e.effectiveDirective} ${e.blockedURI}`);
          });
        });

        const seenBefore = (await owner.ask({ op: "relay_seen" })).length;
        await page.goto(`${server.origin}/#${ready.link.split("#")[1]}`, { waitUntil: "load" });
        const row = page.locator("button.card-row-button").first();
        const listed = await row.waitFor({ state: "visible", timeout: WAIT_MS }).then(() => true, () => false);
        expect(listed, `${b}: the page joined and lists the owner's card`);
        /** Every text the page showed, by screen: the visible text and the accessible names (labels, the page's table). */
        /** @type {{where: string, text: string}[]} */
        const shown = [];
        const snap = async (/** @type {string} */ where) => {
          const visible = await page.locator("body").innerText();
          const names = await page.locator("body").ariaSnapshot();
          shown.push({ where: `${b}, ${where}, visible text`, text: visible }, { where: `${b}, ${where}, accessible names`, text: names });
        };
        if (listed) {
          await snap("the list");
          await row.click();
          const table = await page.locator("section.hands").waitFor({ state: "visible", timeout: WAIT_MS }).then(() => true, () => false);
          expect(table, `${b}: a card opens on the table`);
          if (table) {
            await snap("the card's front");
            // Pass: every gap gets the friend's own words (a card of the real engine has no options), then Pass.
            await owner.ask({ op: "script", do: "complete", text: PIECE });
            const gaps = page.locator("button.gap");
            expect((await gaps.count()) > 0, `${b}: the card has gaps to fill`);
            for (let i = 0, n = await gaps.count(); i < n; i++) {
              await gaps.nth(i).click();
              const input = page.locator("input.gap-input");
              if (await input.count()) {
                const words = `two days in Porto ${i}`;
                pageNeedles.add(words);
                await input.fill(words);
                await input.press("Enter");
              } else {
                await page.locator("button.option").first().click();
              }
            }
            // Terms in a new tab, and nothing typed is lost (#1791; Dee, 16 Dec, Tess on a real iPhone): the link under
            // the Pass button opens the Terms in a new tab, this page stays as it was; "‹ All cards" and back keeps the
            // card's words too.
            const typed = await page.locator("button.gap").allTextContents();
            for (const word of typed) pageNeedles.add(word);
            const termsLink = page.locator(".hands-pass a.terms-line-link");
            expect((await termsLink.count()) === 1, `${b}: the Terms link under the Pass button`);
            if (await termsLink.count()) {
              const [tab] = await Promise.all([context.waitForEvent("page", { timeout: WAIT_MS }), termsLink.click()]);
              await tab.waitForLoadState("domcontentloaded").catch(() => {});
              expect(new URL(tab.url()).pathname.replace(/\.html$/, "") === "/terms", `${b}: the Terms open in a new tab (${tab.url()})`);
              await tab.close();
              expect(JSON.stringify(await page.locator("button.gap").allTextContents()) === JSON.stringify(typed), `${b}: after the Terms, the card still holds what was typed`);
            }
            await page.locator("button.hands-back").click();
            await page.locator("button.card-row-button").first().click();
            await page.locator("section.hands").waitFor({ state: "visible", timeout: WAIT_MS });
            expect(JSON.stringify(await page.locator("button.gap").allTextContents()) === JSON.stringify(typed), `${b}: after "‹ All cards" and back, the card still holds what was typed: ${JSON.stringify(typed)}`);
            await page.locator("button.pass").click();
            await snap("after Pass");
            const back = await page.locator(".back-of-card").waitFor({ state: "visible", timeout: WAIT_MS }).then(() => true, () => false);
            expect(back, `${b}: the piece comes back, on the back of the card`);
            if (back) {
              await snap("the piece");
              // #882: drawn as markdown, from the allow-list only, links to https only; nothing of the corpus is markup.
              const drawn = await page.evaluate(({ allowed, attrs }) => {
                const piece = /** @type {HTMLElement} */ (document.querySelector(".back-of-card .piece"));
                const bad = [];
                for (const e of piece.querySelectorAll("*")) {
                  const t = e.localName;
                  const part = t === "div" && e.parentElement === piece && (e.className === "piece-md" || e.className === "piece-plain");
                  if (!part && !allowed.includes(t)) bad.push(`<${t}>`);
                  for (const a of e.getAttributeNames()) if (!(part && a === "class") && !(attrs[t] ?? []).includes(a)) bad.push(`<${t} ${a}>`);
                  if (t === "a" && !/** @type {HTMLAnchorElement} */ (e).href.startsWith("https://")) bad.push(`href ${e.getAttribute("href")}`);
                }
                const style = (/** @type {string} */ sel) => {
                  const e = piece.querySelector(sel);
                  return e ? getComputedStyle(e) : null;
                };
                const pieceSize = getComputedStyle(piece).fontSize;
                return {
                  bad,
                  outside: document.querySelectorAll(".back-of-card img, .back-of-card iframe, .back-of-card svg, .back-of-card math, .back-of-card script, .back-of-card object, .back-of-card embed").length,
                  h1: piece.querySelector("h1")?.textContent,
                  h1Same: style("h1")?.fontSize === pieceSize && Number(style("h1")?.fontWeight) >= 600,
                  ol: /** @type {HTMLOListElement|null} */ (piece.querySelector("ol"))?.start,
                  links: [...piece.querySelectorAll("a")].map((a) => [a.textContent, a.getAttribute("href"), a.rel, a.target]),
                  sites: [...piece.querySelectorAll(".link-site")].map((s) => s.textContent),
                  linkBlack: style("a")?.color === "rgb(0, 0, 0)" && (style("a")?.textDecorationLine ?? "").includes("underline"),
                  siteGrey: style(".link-site")?.color === "rgb(89, 89, 89)",
                  pre: [style("pre")?.whiteSpace, style("pre")?.overflowX, style("pre")?.backgroundColor, style("code")?.backgroundColor, style("pre code")?.fontSize === pieceSize],
                  preText: piece.querySelector("pre")?.textContent,
                  pres: [...piece.querySelectorAll("pre")].map((p) => p.textContent),
                  text: piece.innerText,
                };
              }, { allowed: [...ALLOWED], attrs: ATTRS });
              expect(drawn.bad.length === 0 && drawn.outside === 0, `${b}: the piece makes only allow-listed elements and attributes${drawn.bad.length ? `: ${drawn.bad.join(", ")}` : ""}`);
              expect(drawn.h1 === "The plan" && drawn.h1Same, `${b}: a heading is a bold line at the piece's size`);
              expect(drawn.ol === 3, `${b}: the numbered list starts at the agent's first number`);
              expect(JSON.stringify(drawn.links.slice(0, 2)) === JSON.stringify([
                ["the guide", "https://www.example.com/guide", "noopener noreferrer", "_blank"],
                ["https://example.org/map", "https://example.org/map", "noopener noreferrer", "_blank"],
              ]), `${b}: the links, https only, in a new tab: ${JSON.stringify(drawn.links.slice(0, 2))}`);
              expect(drawn.links.every(([, href, rel, target]) => href.startsWith("https://") && rel === "noopener noreferrer" && target === "_blank"), `${b}: every link of the corpus is https, in a new tab`);
              expect(drawn.sites[0] === "(example.com)" && drawn.linkBlack && drawn.siteGrey, `${b}: the link is underlined black, its site after it in grey`);
              expect(JSON.stringify(drawn.pre) === JSON.stringify(["pre", "auto", "rgba(0, 0, 0, 0)", "rgba(0, 0, 0, 0)", true]) && drawn.preText === "  keep   <b>these</b> spaces", `${b}: a code block keeps its lines, scrolls sideways, no background: ${JSON.stringify(drawn.pre)}`);
              expect(drawn.text.includes("<script>alert(1)</script>") && drawn.text.includes("x (javascript:alert(1))") && !drawn.text.includes("---") && !drawn.text.includes("~~~"), `${b}: raw HTML and a refused link show as text; the rule is left out`);
              // One fence rule (fences.mjs): a tilde fence is a code block, as Save counts it; its marks are not shown.
              expect(JSON.stringify(drawn.pres.slice(0, 2)) === JSON.stringify(["  keep   <b>these</b> spaces", "a,b"]), `${b}: a ~~~ fence is a code block, as Save counts it: ${JSON.stringify(drawn.pres.slice(0, 2))}`);
              // "Save" saves the raw text, as the agent wrote it (two fenced blocks: the whole piece, C83).
              const [download] = await Promise.all([page.waitForEvent("download", { timeout: WAIT_MS }), page.locator(".back-of-card button.save").click()]);
              const savedPath = await download.path();
              const saved = savedPath ? await readFile(savedPath, "utf8") : null;
              expect(saved === PIECE, `${b}: Save saves the piece's raw text, markdown and all`);
            }
          }
        }
        const seen = await owner.ask({ op: "relay_seen" });
        // The device code of either side: the `from` and `to` of every envelope the relay stored.
        const codes = [...new Set(seen.flatMap((e) => {
          const h = JSON.parse(e.raw).h;
          return [h.from, h.to];
        }))];
        expect(codes.length >= 2, `${b}: both device codes are known (${codes.length})`);
        const problems = shown.flatMap((s) => problemsIn(s.where, s.text, codes));
        expect(problems.length === 0, `${b}: no device code and no letter for a person in ${shown.length} texts of the page${problems.length ? `: ${problems.join("; ")}` : ""}`);
        expect(seen.length > seenBefore, `${b}: the page's envelopes reached the relay (${seen.length - seenBefore})`);
        const sealed = sealedProblems(seen, [...pageNeedles]);
        expect(sealed.length === 0, `${b}: every envelope the relay stored is sealed and holds none of the card's names or words${sealed.length ? `: ${sealed.join("; ")}` : ""}`);

        const relayOrigin = new URL(relay).origin;
        // WebKit's upgraded relay address (above) is the same relay.
        const other = requests.filter((u) => {
          const o = new URL(u).origin;
          return o !== server.origin && o !== relayOrigin && !(b === "webkit" && o === relayOrigin.replace(/^ws:/, "wss:"));
        });
        expect(other.length === 0, `${b}: ${requests.length} requests, all to the page's own origin or its relay${other.length ? `; others: ${other.join(", ")}` : ""}`);
        const violations = await page.evaluate(() => /** @type {any} */ (window).__violations.slice());
        expect(violations.length === 0, `${b}: no content-policy report${violations.length ? `: ${violations.join("; ")}` : ""}`);
        expect(errors.length === 0, `${b}: no script error${errors.length ? `: ${errors.join("; ")}` : ""}`);
        const cookies = await context.cookies();
        const docCookie = await page.evaluate(() => document.cookie);
        expect(cookies.length === 0 && docCookie === "", `${b}: no cookie`);
        const workers = await page.evaluate(async () =>
          "serviceWorker" in navigator ? (await navigator.serviceWorker.getRegistrations()).length : 0,
        );
        expect(workers === 0, `${b}: no service worker`);
        await context.close();
      } finally {
        await browser.close();
        await owner.quit();
      }
      await lendsNoSkill(b, engine, server, dist);
      await cannotRead(b, engine, server, dist);
    }
  } finally {
    await server.close();
  }
} finally {
  await rm(work, { recursive: true, force: true });
}

if (failed) {
  console.error(`${failed} check(s) failed`);
  process.exit(1);
}
console.log("ok: the joined page loads only its own files and talks only to its relay, in every browser tried");
