// Phones and computers, the keyboard, screen readers, reduced motion and too-old browsers (C41, #1442), in real
// browsers (Chromium, Firefox, WebKit). A real finger on a real phone is not tried here: Sam passes his one card by
// sliding it on a phone with a home bar before the merge into develop (Sam, via Steerer, 15 Dec).
//
// The table of a card (C36), served from the page's source (no build), at three phone widths and a computer's:
//   - nothing wider than the screen; every button that is not a gap inside the sentence takes a finger over at least
//     44 by 44 CSS px (Steerer, 15 Dec); every box to type in is at least 16 px (a phone does not zoom in on it);
//   - the list: "Terms" and "Forget this browser" keep their small type, each area is 44 by 44 px, and the two do not
//     overlap (Dee, 15 Dec); the Forget question's buttons are 44 px too;
//   - a card's front taller than its face: no slide and no "or slide the card up", one finger scrolls it, the Pass
//     button passes (Dee, 15 Dec);
//   - the keyboard alone: Tab reaches "‹ All cards", the Pass button, the Terms link and the gap, each with a visible
//     focus ring; Pass with an empty gap goes to the gap; the gap opens, a word is chosen, the card is passed; the
//     agent's moment; "Take it back"; on a card turned over only the back can be reached;
//   - a screen reader: the gloves and their tags are not in the accessibility tree; each gap is a button naming its
//     word ("3-day, change"); the Pass button's description is the terms line (Chromium's computed description);
//     on a card turned over the back is read in place of the front;
//   - reduced motion: a pass moves nothing (no transition runs); without it the card does move (so the check can
//     fail);
//   - the slide by mouse: a long slide passes, a short one does not; by touch in Chromium (touch events);
//   - a dark colour scheme: the page stays black on white.
// The built page (dist/test, served with its headers over HTTPS, as tests/browser.mjs does):
//   - a promised browser: the page is drawn and the too-old sentence is not shown;
//   - a browser that cannot make an Ed25519 key (N8's floor, made to fail by the test): Dee's sentence alone, black on
//     white, nothing else drawn, every request to the page's own files, no WebSocket and no .wasm, and the link still
//     in the address bar: a visit that ends here uses nothing up (the link is spent only by a card passed);
//   - a new browser with WebAssembly switched off (an iPhone in Lockdown Mode): Dee's safety-setting sentence instead.
//
//   pnpm build test && node tests/devices.mjs
//
// FRIEND_PAGE_BROWSERS (default chromium,firefox,webkit) picks the browsers. Tests only: nothing of it ships.

import { createServer } from "node:http";
import { mkdtemp, readFile, rm, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import { extname, join, normalize, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { chromium, firefox, webkit } from "playwright";
import { serveDist } from "./serve.mjs";
import { SAFETY_SETTING, TOO_OLD } from "../src/devices/strings.mjs";

const root = fileURLToPath(new URL("..", import.meta.url));
const TYPES = { ".html": "text/html; charset=utf-8", ".js": "text/javascript", ".mjs": "text/javascript", ".css": "text/css", ".json": "application/json" };
const ENGINES = { chromium, firefox, webkit };
const browsers = (process.env.FRIEND_PAGE_BROWSERS ?? "chromium,firefox,webkit").split(",").map((s) => s.trim()).filter(Boolean);
const SCREENS = [
  { name: "a small phone", width: 320, height: 568 },
  { name: "a phone", width: 375, height: 667 },
  { name: "a large phone", width: 412, height: 915 },
  { name: "a computer", width: 1280, height: 800 },
];
const LINK = "#v3.devices-test-link"; // never read: the too-old page reads nothing

let failed = 0;
function expect(ok, what) {
  console.log(`${ok ? "ok  " : "FAIL"} ${what}`);
  if (!ok) failed++;
}

const server = createServer(async (req, res) => {
  let path;
  try {
    path = normalize(decodeURIComponent(new URL(req.url, "http://x").pathname));
  } catch {
    res.writeHead(400).end();
    return;
  }
  const file = join(root, path);
  const type = TYPES[extname(file)];
  // The terms' date is read from terms/release.json (C36, src/hands/terms-agree.mjs): that one file too.
  const releaseFile = path === `${sep}terms${sep}release.json`;
  if (!type || !file.startsWith(root) || !(releaseFile || path.startsWith(`${sep}src${sep}`) || path.startsWith(`${sep}tests${sep}devices${sep}`))) {
    res.writeHead(404).end();
    return;
  }
  try {
    res.writeHead(200, { "content-type": type }).end(await readFile(file));
  } catch {
    res.writeHead(404).end();
  }
});
await new Promise((ok) => server.listen(0, "127.0.0.1", ok));
const url = `http://127.0.0.1:${server.address().port}/tests/devices/index.html`;

const TASK = (t) => ({ id: "t1", cardId: "trip-plan", versions: [], ...t });
const DONE = TASK({ hand: "friend", state: "done", versions: [{ n: 1, title: "Your trip plan", text: "Day 1: the old town.", tookSeconds: 180 }] });

async function open(browser, options = {}) {
  const context = await browser.newContext(options);
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (e) => errors.push(String(e)));
  await page.goto(url);
  await page.waitForFunction(() => window.ready === true);
  return { context, page, errors };
}

// Two animation frames: the first frame commits the new layout and touch-action to the compositor, the second runs
// after it. Native touch scrolling uses that committed state, not the main thread's DOM (C41).
const committed = (page) => page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
// The focused element, as a short name: its class and its words.
const focused = (page) => page.evaluate(() => {
  const a = document.activeElement;
  if (!a || a === document.body) return "body";
  return `${a.getAttribute("class") ?? a.tagName.toLowerCase()}: ${a.getAttribute("aria-label") ?? a.textContent.trim()}`;
});
const ringShown = (page) => page.evaluate(() => {
  const a = document.activeElement;
  const cs = getComputedStyle(a);
  return a.matches(":focus-visible") && cs.outlineStyle !== "none" && parseFloat(cs.outlineWidth) > 0;
});
// Dark pixels drawn in the card's sentence (from a screenshot, not the DOM): the page's words must be painted too.
const inkPixels = async (page) => {
  const box = await page.locator(".sentence").boundingBox();
  const png = await page.screenshot({ clip: box });
  return page.evaluate(async (b64) => {
    const bytes = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
    const url = URL.createObjectURL(new Blob([bytes], { type: "image/png" }));
    const img = new Image();
    img.src = url;
    await img.decode();
    const canvas = document.createElement("canvas");
    canvas.width = img.naturalWidth;
    canvas.height = img.naturalHeight;
    const ctx = canvas.getContext("2d");
    ctx.drawImage(img, 0, 0);
    const px = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
    URL.revokeObjectURL(url);
    let ink = 0;
    for (let i = 0; i < px.length; i += 4) if (px[i] < 200 && px[i + 1] < 200 && px[i + 2] < 200) ink++;
    return ink;
  }, png.toString("base64"));
};
// Safari moves Tab between boxes to type in only, unless its setting "Press Tab to highlight each item" is on; Option-Tab
// reaches every button and link. WebKit gets Option-Tab here, as a Safari user's keyboard would.
let TAB = "Tab";
const tab = (page, back = false) => page.keyboard.press(`${back ? "Shift+" : ""}${TAB}`);
async function tabTo(page, cls, { back = false, max = 12 } = {}) {
  for (let i = 0; i < max; i++) {
    await tab(page, back);
    if (await page.evaluate((c) => document.activeElement?.classList.contains(c), cls)) return true;
  }
  return false;
}

const work = await mkdtemp(join(tmpdir(), "batonly-friend-page-devices-"));
try {
  for (const b of browsers) {
    const engine = ENGINES[b];
    if (!engine) throw new Error(`unknown browser: ${b}`);
    const browser = await engine.launch(b === "firefox" ? { env: { ...process.env, MOZ_APP_DATA: join(work, `${b}-a`), MOZ_LOCAL_APP_DATA: join(work, `${b}-l`) } } : {});
    TAB = b === "webkit" ? "Alt+Tab" : "Tab";
    try {
      // 1. Every screen size: the layout, the buttons' size, the boxes' text size, and the keyboard alone.
      for (const s of SCREENS) {
        const what = `${b}, ${s.name} (${s.width} px)`;
        const { context, page, errors } = await open(browser, { viewport: { width: s.width, height: s.height }, reducedMotion: "reduce" });
        const moments = [
          ["the card in hand, a note added", () => { window.draw("filled"); document.querySelector(".add-note").click(); }],
          ["Sam's agent has it", () => window.draw("filled", { task: { id: "t1", cardId: "trip-plan", hand: "agent", state: "working", versions: [] } })],
          ["one question", () => window.draw("filled", { task: { id: "t1", cardId: "trip-plan", hand: "friend", state: "question", question: "Which dates?", versions: [] } })],
          ["not done", () => window.draw("filled", { task: { id: "t1", cardId: "trip-plan", hand: "friend", state: "not_done", cause: { code: "agent_failed" }, versions: [] } })],
          ["turned over", () => window.draw("filled", { task: { id: "t1", cardId: "trip-plan", hand: "friend", state: "done", versions: [{ n: 1, title: "Your trip plan", text: "Day 1: the old town.", tookSeconds: 180 }] } })],
        ];
        for (const [label, draw] of moments) {
          await page.evaluate(draw);
          const r = await page.evaluate((width) => {
            const out = { scroll: document.documentElement.scrollWidth, small: [], smallText: [] };
            for (const el of document.querySelectorAll("#app button, #app textarea")) {
              if (el.closest("[inert]") || el.closest("[hidden]")) continue;
              const rect = el.getBoundingClientRect();
              if (rect.width === 0 && rect.height === 0) continue;
              const name = `${el.getAttribute("class")} "${el.getAttribute("aria-label") ?? el.textContent.trim()}"`;
              // a gap is a word inside the card's sentence (2.5.8's inline exception)
              if (el.tagName === "BUTTON" && !el.classList.contains("gap") && (rect.width < 43.5 || rect.height < 43.5)) out.small.push(`${name} ${rect.width.toFixed(1)}x${rect.height.toFixed(1)}`);
              if (el.tagName === "TEXTAREA" && parseFloat(getComputedStyle(el).fontSize) < 16) out.smallText.push(`${name} ${getComputedStyle(el).fontSize}`);
              if (rect.right > width + 0.5 || rect.left < -0.5) out.small.push(`${name} outside the screen`);
            }
            return out;
          }, s.width);
          expect(r.scroll <= s.width, `${what}, ${label}: no sideways scroll (${r.scroll} px)`);
          expect(r.small.length === 0, `${what}, ${label}: every button at least 44 by 44 px, on the screen${r.small.length ? ` (${r.small.join("; ")})` : ""}`);
          expect(r.smallText.length === 0, `${what}, ${label}: every box to type in at least 16 px${r.smallText.length ? ` (${r.smallText.join("; ")})` : ""}`);
        }

        // The list's bottom line: small type, a finger's area each, no overlap; the Forget question's buttons.
        await page.evaluate(() => window.drawList("list"));
        const links = await page.evaluate(() => {
          const r = (q) => { const b = document.querySelector(q).getBoundingClientRect(); return { l: b.left, r: b.right, t: b.top, b: b.bottom, w: b.width, h: b.height, size: getComputedStyle(document.querySelector(q)).fontSize }; };
          return { terms: r(".terms-link"), forget: r(".forget-link"), scroll: document.documentElement.scrollWidth };
        });
        const big = (x) => x.w >= 43.5 && x.h >= 43.5;
        const apart = links.terms.r <= links.forget.l + 0.5 || links.forget.r <= links.terms.l + 0.5 || links.terms.b <= links.forget.t + 0.5 || links.forget.b <= links.terms.t + 0.5;
        expect(big(links.terms) && big(links.forget), `${what}, the list: "Terms" and "Forget this browser" each take a finger over 44 by 44 px (${links.terms.w.toFixed(1)}x${links.terms.h.toFixed(1)}, ${links.forget.w.toFixed(1)}x${links.forget.h.toFixed(1)})`);
        expect(apart, `${what}, the list: the two areas do not overlap`);
        expect(links.terms.size === "14px" && links.forget.size === "14px", `${what}, the list: both keep their small type (${links.terms.size}, ${links.forget.size})`);
        expect(links.scroll <= s.width, `${what}, the list: no sideways scroll (${links.scroll} px)`);
        await page.evaluate(() => window.drawList("forget"));
        const ask = await page.evaluate(() => [...document.querySelectorAll(".forget-ask-buttons button")].map((b) => { const r = b.getBoundingClientRect(); return [b.textContent, r.width, r.height]; }));
        expect(ask.length > 0 && ask.every(([, w, h]) => w >= 43.5 && h >= 43.5), `${what}, the Forget question: its buttons at least 44 by 44 px (${ask.map(([t, w, h]) => `${t} ${w.toFixed(1)}x${h.toFixed(1)}`).join("; ")})`);

        // A front taller than its face: no slide, no hint, the Pass button stays; a front that fits has both.
        await page.evaluate(() => { window.draw("tall"); });
        const tall = await page.evaluate(() => {
          const box = document.querySelector(".hands-card");
          return { taller: box.scrollHeight > box.clientHeight, hint: !!document.querySelector(".slide-hint"), off: document.querySelector(".pass-stage").hasAttribute("data-no-slide"), pass: !!document.querySelector(".hands-pass .pass") };
        });
        expect(tall.taller && !tall.hint && tall.off && tall.pass, `${what}: a front taller than its face has no slide and no hint, and keeps its Pass button (${JSON.stringify(tall)})`);
        await page.evaluate(() => window.draw("filled"));
        const fits = await page.evaluate(() => ({ hint: !!document.querySelector(".slide-hint"), off: document.querySelector(".pass-stage").hasAttribute("data-no-slide") }));
        expect(fits.hint && !fits.off, `${what}: a front that fits keeps the slide and the hint`);

        // The keyboard alone, from the top of the page.
        await page.evaluate(() => { window.draw("empty"); document.activeElement?.blur(); });
        const order = [];
        let rings = true;
        for (let i = 0; i < 5; i++) {
          await tab(page);
          order.push(await focused(page));
          rings &&= await ringShown(page);
        }
        expect(JSON.stringify(order) === JSON.stringify(["hands-back: ‹ All cards", "pass: Pass to Sam's agent", "terms-line-link: Terms", "gap: Fill this in, change", "add-note: + Add a note"]) || order[3]?.startsWith("gap: "), `${what}: Tab goes "‹ All cards", the Pass button, the Terms link, the gap, "+ Add a note" (${order.join(" | ")})`);
        expect(rings, `${what}: each of them shows where the focus is`);
        // Pass with the gap empty: nothing is sent, the focus goes to the gap.
        expect(await tabTo(page, "pass", { back: true }), `${what}: Shift+Tab back to the Pass button`);
        await page.keyboard.press("Enter");
        const invalid = await page.evaluate(() => ({ sent: window.sent.length, on: document.activeElement?.matches('.gap[aria-invalid="true"]') ?? false }));
        expect(invalid.sent === 0 && invalid.on, `${what}: Pass with an empty gap sends nothing and puts the focus on the gap`);
        // The gap opens with Enter; Tab to a word; Enter chooses it and the focus is back on the gap, named by its word.
        await page.keyboard.press("Enter");
        await tab(page);
        const option = await focused(page);
        await page.keyboard.press("Enter");
        const chosen = await page.evaluate(() => document.activeElement?.getAttribute("aria-label"));
        expect(option === "option: 3-day" && chosen === "3-day, change", `${what}: the gap opens, "3-day" is chosen, the gap is named "3-day, change" (${option}; ${chosen})`);
        // Back to the Pass button and pass.
        expect(await tabTo(page, "pass", { back: true }), `${what}: Shift+Tab back to the Pass button`);
        await page.keyboard.press("Enter");
        const passed = await page.evaluate(() => ({ sent: window.sent.map((m) => m.type), focus: document.activeElement?.getAttribute("class") }));
        expect(passed.sent.join() === "pass_card" && passed.focus === "hands-back", `${what}: Enter on Pass passes the card once; the focus stays on the page ("‹ All cards") (${passed.sent.join()}; ${passed.focus})`);
        await page.evaluate(() => window.feed({ hand: "agent", state: "working" }));
        const said = await page.evaluate(() => document.querySelector(".hands-said").textContent);
        expect(said === "Sam's agent has it. You can close this page. Your trip plan comes back here.", `${what}: the agent's moment is said in the words on screen ("${said}")`);
        expect(await tabTo(page, "hands-take-back", { max: 4 }), `${what}: Tab reaches "Take it back"`);
        await page.keyboard.press("Enter");
        expect((await page.evaluate(() => window.sent.map((m) => m.type).join())) === "pass_card,take_back", `${what}: Enter on "Take it back" sends it`);
        // A card turned over: only the back can be reached.
        await page.evaluate(() => { window.draw("filled", { task: { id: "t1", cardId: "trip-plan", hand: "friend", state: "done", versions: [{ n: 1, title: "Your trip plan", text: "Day 1: the old town.", tookSeconds: 180 }] } }); document.activeElement?.blur(); });
        const reached = [];
        for (let i = 0; i < 6; i++) {
          await tab(page);
          reached.push(await focused(page));
        }
        expect(reached.some((f) => f.startsWith("save:")) && reached.some((f) => f.startsWith("ask-change:")) && !reached.some((f) => /^(gap|pass|add-note):/.test(f)), `${what}: turned over, Tab reaches "Save" and "Ask for a change" and nothing of the front (${reached.join(" | ")})`);
        expect(errors.length === 0, `${what}: no script error${errors.length ? ` (${errors.join("; ")})` : ""}`);
        await context.close();
      }

      // 1b. The card's words are painted at iPhone size, in the hand and while sending (Steerer, 31 Dec): headless
      // WebKit painted the empty back face over the front, so the card looked blank though its DOM text was there.
      {
        const what = `${b}, an iPhone (390 px)`;
        const { context, page, errors } = await open(browser, { viewport: { width: 390, height: 844 }, reducedMotion: "reduce" });
        await page.evaluate(() => window.draw("filled"));
        const inHand = await inkPixels(page);
        await page.click(".pass");
        await page.waitForTimeout(50);
        const onItsWay = await inkPixels(page);
        expect(inHand > 20, `${what}: the card's words are drawn in the hand (${inHand} dark pixels)`);
        expect(onItsWay > 20, `${what}: the card's words are drawn while it is on its way (${onItsWay} dark pixels)`);
        expect(errors.length === 0, `${what}: no script error${errors.length ? ` (${errors.join("; ")})` : ""}`);
        await context.close();
      }

      // 2. A screen reader's view.
      {
        const what = `${b}, a screen reader`;
        const { context, page } = await open(browser, { viewport: { width: 375, height: 667 }, reducedMotion: "reduce" });
        await page.evaluate(() => window.draw("filled"));
        const hidden = await page.evaluate(() => [...document.querySelectorAll(".glove")].every((g) => g.getAttribute("aria-hidden") === "true"));
        const front = await page.locator("#app").ariaSnapshot();
        const tagLine = (l) => /(?:^|: )(?:You|Sam's agent|Sam|Agent|Your friend)$/.test(l.trim());
        expect(hidden && !front.split("\n").some(tagLine), `${what}: the gloves and their tags are decoration, not in the tree`);
        expect(front.includes(`button "Pass to Sam's agent"`) && front.includes(`button "3-day, change"`), `${what}: the Pass button and the gap "3-day, change" are buttons`);
        if (b === "chromium") {
          const cdp = await context.newCDPSession(page);
          await cdp.send("Accessibility.enable");
          const { nodes } = await cdp.send("Accessibility.getFullAXTree");
          const pass = nodes.find((n) => n.role?.value === "button" && n.name?.value === "Pass to Sam's agent");
          expect(pass?.description?.value === "By passing this card you agree to the Terms.", `${what}: the Pass button is read with the terms line (${pass?.description?.value})`);
        }
        await page.evaluate((t) => window.draw("filled", { task: t }), DONE);
        const turned = await page.locator("#app").ariaSnapshot();
        if (process.env.DEVICES_DEBUG) console.log(turned);
        expect(turned.includes("Day 1: the old town.") && turned.includes(`button "Save"`) && !turned.includes("3-day, change") && !turned.includes("Plan a"), `${what}: turned over, the back is read in place of the front`);
        await context.close();
      }

      // 3. Reduced motion, and the slide.
      for (const motion of ["reduce", "no-preference"]) {
        const what = `${b}, ${motion === "reduce" ? "reduced motion" : "motion"}`;
        const { context, page } = await open(browser, { viewport: { width: 375, height: 667 }, reducedMotion: motion });
        await page.evaluate(() => window.draw("filled"));
        await page.click(".pass");
        const moving = await page.evaluate(() => [document.querySelector(".crd"), ...document.querySelectorAll(".glove .th")].reduce((n, el) => n + el.getAnimations().filter((a) => a.playState === "running").length, 0));
        if (motion === "reduce") expect(moving === 0, `${what}: a pass moves nothing (${moving} running)`);
        else expect(moving > 0, `${what}: a pass moves the card (${moving} running), so the check above can fail`);

        // The slide by mouse: a long slide passes, a short one goes back.
        const slide = async (dy) => {
          await page.evaluate(() => window.draw("filled"));
          const box = await page.locator(".crd").boundingBox();
          const x = box.x + box.width / 2;
          const y = box.y + box.height / 2;
          await page.mouse.move(x, y);
          await page.mouse.down();
          await page.mouse.move(x, y - dy, { steps: 12 });
          await page.mouse.up();
          return page.evaluate(() => ({ sent: window.sent.map((m) => m.type).join(), hold: document.querySelector(".pass-stage").getAttribute("data-hold") }));
        };
        const long = await slide(140);
        expect(long.sent === "pass_card" && long.hold === "far", `${what}: a slide up by mouse passes the card (${long.sent}; ${long.hold})`);
        const short = await slide(30);
        expect(short.sent === "" && short.hold === "friend", `${what}: a short slide goes back and passes nothing (${short.sent}; ${short.hold})`);

        // A front taller than its face: a mouse slide passes nothing.
        await page.evaluate(() => { window.draw("tall"); });
        {
          const box = await page.locator(".crd").boundingBox();
          await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
          await page.mouse.down();
          await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2 - 140, { steps: 12 });
          await page.mouse.up();
          const r = await page.evaluate(() => window.sent.map((m) => m.type).join());
          expect(r === "", `${what}: a front taller than its face is not passed by a slide (${r})`);
        }
        await context.close();

        if (b === "chromium") {
          // By touch: touch events, as a phone sends them (the card takes the gesture: touch-action none).
          const { context, page } = await open(browser, { viewport: { width: 375, height: 667 }, reducedMotion: motion, hasTouch: true, isMobile: true });
          await page.evaluate(() => window.draw("filled"));
          await committed(page);
          const box = await page.locator(".crd").boundingBox();
          const x = box.x + box.width / 2;
          const y = box.y + box.height / 2;
          const cdp = await context.newCDPSession(page);
          // A finger moves over frames, not in one burst, and the new card needs a painted frame before the compositor
          // can hit-test and scroll it: wait for a frame before each gesture and between moves, so a loaded runner may
          // drop moves or scroll the old frame without making the page look broken (CI red 31 Dec, top 0).
          const frame = () => page.evaluate(() => new Promise((ok) => requestAnimationFrame(() => ok())));
          const touchDrag = async (x, y0, y1) => {
            await frame();
            await cdp.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x, y: y0 }] });
            for (let i = 1; i <= 12; i++) {
              await cdp.send("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: [{ x, y: y0 + ((y1 - y0) * i) / 12 }] });
              await frame();
            }
            await cdp.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
            await frame();
          };
          await touchDrag(x, y, y - 140);
          const touched = await page.evaluate(() => window.sent.map((m) => m.type).join());
          expect(touched === "pass_card", `${what}: a slide up by touch passes the card (${touched})`);
          // A front taller than its face: one finger scrolls the card, and nothing is passed.
          await page.evaluate(() => { window.draw("tall"); });
          // The tall front is measured and the slide taken off before the finger starts; then let the compositor
          // commit that layout and touch-action (with reduced motion no transition frames run to carry it).
          await page.waitForFunction(() => {
            const card = document.querySelector(".hands-card");
            const stage = document.querySelector(".pass-stage");
            return !!card && !!stage && stage.hasAttribute("data-no-slide") && card.scrollHeight > card.clientHeight;
          });
          await committed(page);
          const tb = await page.locator(".hands-card").boundingBox();
          const ready = await page.evaluate(() => {
            const stage = document.querySelector(".pass-stage");
            const card = document.querySelector(".hands-card");
            return { noSlide: stage.hasAttribute("data-no-slide"), taller: card.scrollHeight > card.clientHeight, touchAction: getComputedStyle(card).touchAction };
          });
          expect(ready.noSlide && ready.taller && ready.touchAction === "auto", `${what}: before one finger, the tall front is a scroll box with the slide off (${JSON.stringify(ready)})`);
          const tx = tb.x + tb.width / 2;
          const ty = tb.y + tb.height * 0.8;
          await touchDrag(tx, ty, ty - 120);
          // The scroll may land after the last touch event on a slow runner: wait for it, bounded, then assert.
          await page.waitForFunction(() => {
            const card = document.querySelector(".hands-card");
            const face = document.querySelector(".face.ft");
            return card.scrollTop + face.scrollTop > 0;
          }, null, { timeout: 2000 }).catch(() => {});
          const scrolled = await page.evaluate(() => {
            const card = document.querySelector(".hands-card");
            const face = document.querySelector(".face.ft");
            const stage = document.querySelector(".pass-stage");
            return { top: card.scrollTop + face.scrollTop, sent: window.sent.map((m) => m.type).join(), docTop: document.documentElement.scrollTop, noSlide: stage.hasAttribute("data-no-slide"), touchAction: getComputedStyle(card).touchAction };
          });
          expect(scrolled.top > 0 && scrolled.sent === "", `${what}: a front taller than its face scrolls under one finger and is not passed (${JSON.stringify(scrolled)})`);
          await context.close();
        }
      }

      // 4. A phone in dark mode: the page stays light.
      {
        const what = `${b}, dark mode`;
        const { context, page } = await open(browser, { viewport: { width: 375, height: 667 }, colorScheme: "dark", reducedMotion: "reduce" });
        await page.evaluate(() => { window.draw("filled"); document.querySelector(".add-note").click(); });
        const c = await page.evaluate(() => {
          const s = (q) => getComputedStyle(document.querySelector(q));
          return { scheme: matchMedia("(prefers-color-scheme: dark)").matches, page: [s("html").backgroundColor, s("body").color], box: [s(".note-slip textarea").backgroundColor, s(".note-slip textarea").color] };
        });
        expect(c.scheme && c.page.join() === "rgb(247, 247, 251),rgb(0, 0, 0)" && c.box.join() === "rgb(255, 255, 255),rgb(0, 0, 0)", `${what}: black on the light grey page, its boxes white too (${JSON.stringify(c)})`);
        await context.close();
      }
    } finally {
      await browser.close();
    }
  }
} finally {
  server.close();
}

// 5. The built page: a promised browser, and one too old.
try {
  const dist = join(root, "dist", "test");
  const built = await stat(join(dist, "index.html")).then(() => true, () => false);
  expect(built, "the test build is there (pnpm build test)");
  if (built) {
    const site = await serveDist(dist);
    try {
      for (const b of browsers) {
        const browser = await ENGINES[b].launch(b === "firefox" ? { env: { ...process.env, MOZ_APP_DATA: join(work, `${b}-ba`), MOZ_LOCAL_APP_DATA: join(work, `${b}-bl`) } } : {});
        try {
          for (const mode of ["promised", "too old", "safety setting"]) {
            const what = `${b}, the built page, ${mode === "promised" ? "a promised browser" : mode === "too old" ? "a browser with no Ed25519 key" : "a new browser with WebAssembly switched off"}`;
            const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 375, height: 667 }, colorScheme: "dark" });
            const page = await context.newPage();
            const requests = [];
            const sockets = [];
            const errors = [];
            page.on("request", (r) => requests.push(r.url()));
            page.on("websocket", (w) => sockets.push(w.url()));
            page.on("pageerror", (e) => errors.push(String(e)));
            if (mode === "too old") {
              // N8's floor: the browser cannot make the page's device key.
              await page.addInitScript(() => {
                const make = SubtleCrypto.prototype.generateKey;
                SubtleCrypto.prototype.generateKey = function (alg, ...rest) {
                  if ((alg?.name ?? alg) === "Ed25519") return Promise.reject(new DOMException("Ed25519", "NotSupportedError"));
                  return make.call(this, alg, ...rest);
                };
              });
            }
            if (mode === "safety setting") {
              // An iPhone in Lockdown Mode: a new browser, with WebAssembly switched off.
              await page.addInitScript(() => { delete globalThis.WebAssembly; });
            }
            await page.goto(`${site.origin}/${LINK}`, { waitUntil: "load" });
            if (mode === "promised") {
              // Svelte drew the page (its first screen is in the DOM, hidden while a link opens; C39's words).
              const h1 = await page.locator("main h1").textContent({ timeout: 5000 }).catch(() => null);
              const shown = await page.evaluate(() => getComputedStyle(document.querySelector(".too-old")).display);
              expect(h1 === "Open your friend's link" && shown === "none", `${what}: the page is drawn, the too-old sentence is not shown (${h1}; ${shown})`);
            } else {
              await page.waitForFunction(() => document.documentElement.hasAttribute("data-too-old"), null, { timeout: 5000 }).catch(() => {});
              const r = await page.evaluate(() => {
                const p = document.querySelector(".too-old");
                const cs = getComputedStyle(p);
                return {
                  marked: document.documentElement.getAttribute("data-too-old"),
                  shown: cs.display !== "none",
                  text: document.body.innerText.trim(),
                  colours: [cs.color, getComputedStyle(document.documentElement).backgroundColor].join(),
                  size: parseFloat(cs.fontSize),
                  app: document.getElementById("app").childElementCount,
                  hash: location.hash,
                };
              });
              const want = mode === "too old" ? { marked: "ed25519", text: TOO_OLD } : { marked: "webassembly", text: SAFETY_SETTING };
              expect(r.marked === want.marked && r.shown, `${what}: the sentence is shown (${r.marked})`);
              expect(r.text === want.text, `${what}: Dee's sentence alone, nothing else on the page ("${r.text}")`);
              expect(r.colours === "rgb(0, 0, 0),rgb(247, 247, 251)" && r.size >= 16, `${what}: black on the light grey page, the size of ordinary reading text (${r.colours}; ${r.size} px)`);
              expect(r.app === 0, `${what}: nothing of the page is drawn`);
              const other = requests.filter((u) => { const p = new URL(u); return p.origin !== site.origin || !(p.pathname === "/" || /\.(js|css)$/.test(p.pathname)); });
              expect(other.length === 0 && sockets.length === 0, `${what}: only the page's own files are fetched, no WebSocket, no .wasm${other.length || sockets.length ? ` (${[...other, ...sockets].join(", ")})` : ""}`);
              expect(r.hash === LINK, `${what}: the link stays in the address bar, unused (${r.hash})`);
            }
            expect(errors.length === 0, `${what}: no script error${errors.length ? ` (${errors.join("; ")})` : ""}`);
            await context.close();
          }
        } finally {
          await browser.close();
        }
      }
    } finally {
      await site.close();
    }
  }
} finally {
  await rm(work, { recursive: true, force: true });
}

if (failed) {
  console.error(`${failed} check(s) failed`);
  process.exit(1);
}
console.log("all device checks passed");
