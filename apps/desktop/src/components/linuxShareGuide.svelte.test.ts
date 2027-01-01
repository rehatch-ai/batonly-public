// @vitest-environment happy-dom
//
// C58 (#1459): the guides "Share from Linux in a terminal" and "Mark your own devices, in a terminal", through the real components.

import { flushSync, mount, unmount } from "svelte";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import terminalSource from "./TerminalGuide.svelte?raw";
import LinuxShareGuide from "./LinuxShareGuide.svelte";
import OwnDeviceGuide from "./OwnDeviceGuide.svelte";
import { BETA_NOTICE, BETA_TERMS_ADDRESS, CARD_LIMIT_USD, LINUX_GUIDE, OWN_AGENTS_PARAGRAPH, OWN_DEVICE_GUIDE, NAME_STEP, SUBSCRIPTION_PARAGRAPH, WEB_SEARCH_STEP, type Guide } from "../lib/linuxGuide";

const mounted: Record<string, unknown>[] = [];
afterEach(() => {
  while (mounted.length) unmount(mounted.pop() as never);
  document.body.innerHTML = "";
});
const show = (c: typeof LinuxShareGuide) => {
  mounted.push(mount(c, { target: document.body }) as never);
  flushSync();
};
const q = (id: string) => document.body.querySelector(`[data-testid="${id}"]`);

function expectShown(guide: Guide, testid: string) {
  expect(q(testid)?.querySelector("h2")?.textContent).toBe(guide.title);
  for (const s of guide.sections) {
    const shown = q(`${testid}-${s.id}`)?.textContent ?? "";
    for (const t of [...(s.paragraphs ?? []), s.closing, ...s.steps.flatMap((st) => [st.text, st.file, st.example, st.note, st.command])]) {
      if (t) expect(shown).toContain(t);
    }
  }
  expect(document.body.querySelectorAll("li").length).toBe(guide.sections.reduce((n, s) => n + s.steps.length, 0));
}

describe("the Linux guide", () => {
  it("has the parts in Dee's order, and Turn sharing on before Invite a friend", () => {
    expect(LINUX_GUIDE.sections.map((s) => s.id)).toEqual(["install", "key", "setup", "check", "signin", "invite", "second", "ask", "stop", "remove"]);
    expect(LINUX_GUIDE.sections.map((s) => s.heading)).toEqual([
      "Install the programs",
      "Save your AI key in a file",
      "Set it up the first time",
      "Check it",
      "Turn sharing on",
      "Invite a friend",
      "A second friend",
      "Ask me before each task",
      "Stop and start",
      "Remove a person, or remove sharing",
    ]);
  });
  it("shows every sentence, address, example and command as text", () => {
    show(LinuxShareGuide);
    expectShown(LINUX_GUIDE, "linux-share-guide");
  });
  it("opens with Dee's intro and keeps her paragraphs word for word at the top of the set-up", () => {
    expect(LINUX_GUIDE.intro).toBe("Open a terminal. Each part below is for one job. Type only the lines for the job you want, and press Enter after each one.");
    expect(LINUX_GUIDE.sections.find((x) => x.id === "setup")?.paragraphs).toEqual([SUBSCRIPTION_PARAGRAPH, OWN_AGENTS_PARAGRAPH]);
    expect(SUBSCRIPTION_PARAGRAPH).toBe("You can also give your agent an API key before you share.");
    const all = JSON.stringify(LINUX_GUIDE);
    expect(all).not.toMatch(/personal subscription|subscription|Claude|ChatGPT|Anthropic|OpenAI|rules don't allow|could lose/);
    expect(all).toContain("You can also give your agent an API key before you share.");
  });
  it("shows the settings file as an address and an example, not as a line to type", () => {
    const step = LINUX_GUIDE.sections.find((x) => x.id === "setup")?.steps.find((s) => s.file);
    expect(step?.command).toBeUndefined();
    expect(step?.example).toContain("name =");
  });
  it("names no command in the own-device guide's neighbours and keeps the Linux parts out of it", () => {
    show(OwnDeviceGuide);
    expectShown(OWN_DEVICE_GUIDE, "own-device-guide");
    const text = q("own-device-guide")?.textContent ?? "";
    for (const c of ["batonly connector own <id>", "batonly pair own <id>", "batonly task sync", "batonly agent mode3 approve <id>"]) expect(text).toContain(c);
    expect(text).not.toContain("Install the programs");
    expect(OWN_DEVICE_GUIDE.title).toBe("Mark your own devices, in a terminal");
  });
  it("puts the Beta Terms notice first, above the intro, with the address the app uses", () => {
    show(LinuxShareGuide);
    const kids = Array.from(q("linux-share-guide")?.children ?? []).map((e) => e.textContent);
    expect(kids[1]).toBe(BETA_NOTICE);
    expect(BETA_NOTICE).toBe("Sharing from a terminal is under Batonly's Beta Terms, at https://batonly.ai/beta-terms. The first time you turn sharing on, the terminal asks you to agree to them.");
    expect(kids[2]).toBe(LINUX_GUIDE.intro);
    const site = readFileSync(join(process.cwd(), "src-tauri/src/site.rs"), "utf8");
    expect(site).toContain(`const BETA_TERMS_PAGE: &str = "${BETA_TERMS_ADDRESS}";`);
  });
  it("states the card limit the connector holds", () => {
    const rust = readFileSync(join(process.cwd(), "../../crates/batonly-connector/src/daemon/invite_admit.rs"), "utf8");
    expect(rust).toContain(`pub const ADMISSION_SPEND_USD: &str = "${CARD_LIMIT_USD}";`);
    expect(LINUX_GUIDE.sections.find((s) => s.id === "second")?.closing).toContain(`US$${CARD_LIMIT_USD}`);
  });
  it("says pass and decline, never approve or deny, in a sentence; the invite step ends with Dee's sentence", () => {
    const ask = LINUX_GUIDE.sections.find((s) => s.id === "ask");
    for (const st of ask?.steps ?? []) expect(st.text).not.toMatch(/approve|deny/i);
    const invite = LINUX_GUIDE.sections.find((s) => s.id === "invite");
    expect(invite?.steps[1]?.command).toBe("batonly invite name <name>");
    expect(invite?.steps[2]?.text.endsWith("Sharing has to be on for this.")).toBe(true);
  });
  it("uses the ID in both own-device lines", () => {
    const cmds = OWN_DEVICE_GUIDE.sections.flatMap((s) => s.steps.map((st) => st.command));
    expect(cmds).toContain("batonly connector own <id>");
    expect(cmds).toContain("batonly pair own <id>");
  });
  it("keeps the key in a file: no --env, an absolute api_key_file, and the minisign check before the hash check", () => {
    const all = JSON.stringify(LINUX_GUIDE);
    expect(all).not.toContain("--env");
    expect(all).not.toContain("api_key_env");
    expect(all).toContain('api_key_file = \\"/home/');
    const cmds = LINUX_GUIDE.sections[0]?.steps.map((st) => st.command ?? "") ?? [];
    expect(cmds.findIndex((c) => c.startsWith("minisign"))).toBeLessThan(cmds.findIndex((c) => c.startsWith("sha256sum")));
  });
  it("checks the pair before the marks, and lists the devices before that", () => {
    expect(OWN_DEVICE_GUIDE.sections.map((s) => s.id)).toEqual(["systems", "list", "check", "mark", "approve"]);
  });
  it("has Dee's last words: notes under the examples, the skipped check, the key folder made first", () => {
    const text = JSON.stringify(LINUX_GUIDE) + JSON.stringify(OWN_DEVICE_GUIDE);
    expect(text).toContain("Write the key file's address in full, with your own user name in place of you.");
    const second = LINUX_GUIDE.sections.find((x) => x.id === "second")?.steps[0]?.note;
    expect(second).toBe(
      "If your Hermes already runs on an OpenRouter key, the lines for that key are there already; add only the isolation line. If it runs on another service or on a model on this computer, your friends' copies can't use it, because they need an OpenRouter key. Put an OpenRouter key in a file only you can read, and under [runtime.model] set provider = \"openrouter\" and api_key_file to that file's path. Then add the isolation line.",
    );
    expect(text).not.toContain("With Hermes the lines for the AI key are there already");
    expect(LINUX_GUIDE.sections.find((x) => x.id === "second")?.steps[0]?.example).toContain(
      "\n\n# at the end of the file (these lines are there already if your Hermes runs on an OpenRouter key)\n[runtime.model]\n",
    );
    expect(text).not.toContain("(Hermes has these lines already)");
    expect(text).toContain("Sam's research agent");
    // C102 item 4: Dee's own name step (17 Dec) is the one place with Maya.
    expect(text.replace(JSON.stringify(NAME_STEP).slice(1, -1), "")).not.toContain("Maya");
    expect(text).toContain("If you have already checked them, skip this part.");
    const key = LINUX_GUIDE.sections.find((x) => x.id === "key");
    expect(key?.steps[0]?.command).toMatch(/^mkdir -p ~\/\.config\/batonly-provider && chmod 700 .*\(umask 077 && touch .*&& chmod 600 /);
    expect(OWN_DEVICE_GUIDE.sections.find((x) => x.id === "check")?.closing).toBeUndefined();
  });
  it("draws examples and commands differently, and the second-friend example holds no second agent table", () => {
    show(LinuxShareGuide);
    const ex = document.body.querySelectorAll('pre[data-kind="example"]');
    const cm = document.body.querySelectorAll('pre[data-kind="command"]');
    expect(ex.length).toBeGreaterThan(0);
    expect(cm.length).toBeGreaterThan(0);
    for (const e of Array.from(ex)) expect(e.className).not.toBe(cm[0]?.className);
    const second = LINUX_GUIDE.sections.find((x) => x.id === "second")?.steps[0]?.example ?? "";
    expect(second).not.toContain("[[agents]]");
    expect(second).not.toContain("id =");
    expect(second).toContain("isolation = ");
  });
  it("has Dee's round-3 words: two name steps, the check split by device, the Windows lines", () => {
    const all = JSON.stringify(LINUX_GUIDE) + JSON.stringify(OWN_DEVICE_GUIDE);
    expect(all).toContain('"command":"batonly invite name"');
    expect(all).toContain("The first device waits. Don't type anything there yet.");
    expect(all).toContain("Both devices now show six words, and each asks whether they are the same on both screens.");
    expect(all).toContain("On Windows, turn sharing on in the Batonly app.");
    expect(all).not.toContain("connector run stays open");
    expect(all).toContain("add --no-egress to this line");
  });
  it("a click on a command copies exactly the command: no prompt mark in its text or drawn before it", () => {
    show(LinuxShareGuide);
    const commands = LINUX_GUIDE.sections.flatMap((s) => s.steps.flatMap((st) => (st.command ? [st.command] : [])));
    const shown = Array.from(document.body.querySelectorAll('pre[data-kind="command"]')).map((e) => e.textContent);
    expect(shown).toEqual(commands);
    expect(terminalSource).not.toMatch(/content\s*:/);
    document.body.innerHTML = "";
    show(OwnDeviceGuide);
    const own = OWN_DEVICE_GUIDE.sections.flatMap((s) => s.steps.flatMap((st) => (st.command ? [st.command] : [])));
    expect(Array.from(document.body.querySelectorAll('pre[data-kind="command"]')).map((e) => e.textContent)).toEqual(own);
  });
  it("has Dee's last two sentences: the Beta Terms line and the invite stop", () => {
    const all = JSON.stringify(LINUX_GUIDE);
    expect(all).toContain("If sharing has stopped, the Beta Terms may be waiting for your answer, for example after they changed. Type this line and answer the question:");
    expect(all).toContain("To end a link before it is used, type this line. The terminal asks for the link. Paste it, then press Enter.");
    const signin = LINUX_GUIDE.sections.find((x) => x.id === "signin");
    expect(signin?.steps[1]?.command).toBe("batonly connector service restart");
  });
  it("has Dee's line after the Hermes line", () => {
    const steps = LINUX_GUIDE.sections.find((x) => x.id === "setup")?.steps ?? [];
    const i = steps.findIndex((st) => st.text.startsWith("With Hermes, type hermes"));
    expect(steps[i + 1]?.text).toBe("The program you set up here is the one Batonly shares. This version can't change it afterwards.");
  });
  it("pins Dee's whole line for remove-openclaw-settings (16 Dec): both cases, and the question", () => {
    const step = LINUX_GUIDE.sections.find((x) => x.id === "check")?.steps.find((st) => st.command === "batonly connector remove-openclaw-settings");
    expect(step?.text).toBe(
      "If it names OpenClaw's setup settings, this removes them. It shows them first, asks once, and keeps a copy. Mostly nothing you use changes. If one of them is OpenClaw's tool profile, your own OpenClaw agents lose the optional tools that plugins add while you share, and Batonly puts them back when you stop; the question says so before you answer.",
    );
  });
  it("has the optional file step after Switch one on (C102, Dee 16 Dec)", () => {
    const steps = LINUX_GUIDE.sections.find((x) => x.id === "setup")?.steps ?? [];
    const i = steps.findIndex((st) => st.command === "batonly connector skills on shared <card>");
    expect(steps[i + 1]).toEqual({
      text: "Optional: let friends add a file to a card. Type the card's name in place of <card>. A friend can then add one text document of up to about 5 pages to a new card, used for that card only. It applies from each friend's next card. To switch it off again, type off in place of on.",
      command: "batonly connector skills files shared <card> on",
    });
  });
  it("has Dee's C102 lines, each where its topic is (17 Dec)", () => {
    const steps = (id: string) => LINUX_GUIDE.sections.find((x) => x.id === id)?.steps ?? [];
    const after = (id: string, command: string) => steps(id)[steps(id).findIndex((st) => st.command === command) + 1];
    expect(after("setup", "batonly connector skills files shared <card> on")).toEqual({
      text: "Optional: change a card's sentence. Type: batonly connector skills sentence <agent> <card> 'your sentence'. Put a gap your friend fills in between square brackets, with a hint inside, for example [where]. Batonly saves it at once and shows the sentence as your friends will see it.",
    });
    expect(after("invite", "batonly invite stop")).toEqual({
      text: "Optional: check every new person with six words. Type: batonly invite six-words on. Invite links then stop working, and a new person can get in only with the Batonly app. To switch it off again, type off in place of on.",
    });
    expect(after("second", "batonly connector service restart")).toEqual({
      text: "To add an AI key for your friends' cards, put the key from OpenRouter in a file only you can read, then type: batonly connector key add <file>. To take it out again: batonly connector key remove.",
    });
    expect(after("remove", "batonly pair list")).toEqual({
      text: "Optional: give someone a name, so Batonly shows it in place of their device ID. Type: batonly pair name <device> 'Maya'. Find the device ID with batonly pair list. A name can't be changed once it's saved.",
    });
    expect(after("remove", "batonly pair remove <name>")).toEqual({
      text: "To end everyone's access at once, including invite links not opened yet: batonly grant revoke --all.",
    });
  });
  it("leaves web search out while it is not released (Dee, F4)", () => {
    const all = LINUX_GUIDE.sections.flatMap((x) => x.steps.map((st) => `${st.text} ${st.command ?? ""}`));
    expect(all.some((t) => t.includes("web-search"))).toBe(false);
    expect(WEB_SEARCH_STEP).toBe(
      "Optional: let cards search the web. Put a key from Tavily in a file only you can read, then type: batonly connector web-search add <file>. To stop: batonly connector web-search remove.",
    );
  });
  it("draws text only", () => {
    expect(terminalSource).not.toContain("{@html");
    expect(terminalSource).not.toContain("innerHTML");
  });
});
