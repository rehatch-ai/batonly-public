import { describe, expect, it, vi } from "vitest";
import appSource from "../App.svelte?raw";
import {
  CHECK_AGAIN,
  LINUX_LINK,
  LOOKING,
  LOOKING_AFTER_MS,
  NO_AGENT_LINE,
  NO_AGENT_TEXT,
  NO_AGENT_TITLE,
  NO_CARDS,
  OFFERS,
  OFF_LINE,
  PROGRAM_ORDER,
  SHOW_WHERE,
  TURN_ON,
  notSetUpText,
  notSetUpTitle,
  readMyAgent,
  type MyAgentReads,
} from "./myAgent";
import type { DetectView, FoundRuntime } from "./shareSetup";

const ready = (runtime: "openclaw" | "hermes"): FoundRuntime => ({ runtime, version: "1.0", verdict: "reviewed" });
const view = (found: FoundRuntime[], more: Partial<DetectView> = {}): DetectView => ({ found, existing: null, ...more });
function reads(o: { running?: boolean; off?: boolean; found?: DetectView | Error }): MyAgentReads & { detect: ReturnType<typeof vi.fn> } {
  return {
    running: async () => o.running ?? false,
    setUpOff: async () => o.off ?? false,
    detect: vi.fn(async () => {
      if (o.found instanceof Error) throw o.found;
      return o.found ?? view([]);
    }),
  };
}

describe("Dee's words for My agent (C44 part 3a)", () => {
  it("are exact", () => {
    expect(NO_AGENT_TITLE).toBe("No agent found on this computer");
    expect(NO_AGENT_TEXT).toBe("Batonly lends an agent you already run with OpenClaw or Hermes. Set one up, then check again.");
    expect(NO_AGENT_LINE).toBe("Have Claude Code or Codex? Choose Set up sharing at the side.");
    expect(CHECK_AGAIN).toBe("Check again");
    expect(SHOW_WHERE).toBe("Show Batonly where it is");
    expect(notSetUpTitle("openclaw")).toBe("OpenClaw isn't set up yet");
    expect(notSetUpTitle("hermes")).toBe("Hermes isn't set up yet");
    expect(notSetUpText("openclaw")).toBe("There's nothing to share until OpenClaw is set up on this computer.");
    expect(notSetUpText("hermes")).toBe("There's nothing to share until Hermes is set up on this computer.");
    expect(LOOKING).toBe("Looking for your agent…");
    expect(LOOKING_AFTER_MS).toBe(1000);
    expect(NO_CARDS).toBe("No tasks yet. Your friend's tasks will show here.");
    expect(OFFERS).toBe("Share my agent");
    expect(OFF_LINE).toBe("Sharing is off. Nobody can pass you a card until you turn it on.");
    expect(TURN_ON).toBe("Turn sharing on");
    expect(LINUX_LINK).toBe("How to set it up");
  });
});

describe("where My agent stands", () => {
  it("is ready while sharing runs, and finds nothing more", async () => {
    const r = reads({ running: true });
    expect(await readMyAgent(r)).toEqual({ at: "ready" });
    expect(r.detect).not.toHaveBeenCalled();
  });
  it("is off when set up and switched off, or set up from the command line", async () => {
    expect(await readMyAgent(reads({ off: true }))).toEqual({ at: "off" });
    expect(await readMyAgent(reads({ found: view([ready("openclaw")], { setUp: true }) }))).toEqual({ at: "off" });
    expect(await readMyAgent(reads({ found: view([], { existing: { from_cli: true, runtime: null } }) }))).toEqual({ at: "off" });
  });
  it("opens with the program the docs name first when both are ready, and the ready one otherwise", async () => {
    expect(PROGRAM_ORDER).toEqual(["openclaw", "hermes"]);
    expect(await readMyAgent(reads({ found: view([ready("hermes"), ready("openclaw")]) }))).toEqual({ at: "new", runtime: "openclaw" });
    const hermesReady = view([{ runtime: "openclaw", version: null, verdict: "reviewed", problem: "node_not_found" }, ready("hermes")]);
    expect(await readMyAgent(reads({ found: hermesReady }))).toEqual({ at: "new", runtime: "hermes" });
  });
  it("says a program is there but its version is not supported yet, in Dee's words", async () => {
    const found = view([{ runtime: "hermes", version: null, verdict: "unknown" }]);
    expect(await readMyAgent(reads({ found }))).toMatchObject({
      at: "unsupported",
      runtime: "hermes",
      problem: "hermes_unreadable",
      title: "Batonly can't tell which version of Hermes this is",
      text: 'Batonly works with Hermes at commit b5f15a6d3188. It couldn\'t read the version on this computer. Press "Check again".',
    });
    const tooNew = view([{ runtime: "openclaw", version: "2026.12.24", verdict: "not_supported" }]);
    expect(await readMyAgent(reads({ found: tooNew }))).toMatchObject({
      at: "unsupported",
      problem: "openclaw_too_new",
      title: "Batonly can't share this version of OpenClaw yet",
      text: 'You have OpenClaw 2026.12.24. Batonly works with OpenClaw 2026.11.3. Nothing was changed. You can still use a friend\'s agent: open "Use a friend\'s agent".',
    });
    const tooOld = view([{ runtime: "openclaw", version: "2026.3.13", verdict: "not_supported" }]);
    expect(await readMyAgent(reads({ found: tooOld }))).toMatchObject({
      at: "unsupported",
      problem: "openclaw_too_old",
      title: "This version of OpenClaw is too old to share",
    });
    const unreadable = view([{ runtime: "openclaw", version: null, verdict: "unknown" }]);
    expect(await readMyAgent(reads({ found: unreadable }))).toMatchObject({
      at: "unsupported",
      problem: "openclaw_unreadable",
      title: "Batonly can't tell which version of OpenClaw this is",
    });
    const hermes = view([{ runtime: "hermes", version: "v1.1.2", verdict: "not_supported" }]);
    expect(await readMyAgent(reads({ found: hermes }))).toMatchObject({
      at: "unsupported",
      problem: "hermes_unsupported",
      title: "Batonly can't share this version of Hermes yet",
      text: 'You have Hermes v1.1.2. Batonly works with Hermes at commit b5f15a6d3188. Nothing was changed. You can still use a friend\'s agent: open "Use a friend\'s agent".',
    });
  });
  it("keeps the not-set-up screen only for a reason other than the version", async () => {
    const found = view([{ runtime: "hermes", version: null, verdict: "not_allowed_anyone" }]);
    expect(await readMyAgent(reads({ found }))).toEqual({ at: "not_set_up", runtime: "hermes" });
  });
  it("says no agent when no program is found", async () => {
    expect(await readMyAgent(reads({}))).toEqual({ at: "none" });
  });
  it("shows finish-setup for a legacy box setup record, never OpenClaw/Hermes", async () => {
    const r = reads({ off: true, found: view([ready("openclaw")]) });
    r.boxNeedsFinish = vi.fn(async () => true);
    r.boxReady = vi.fn(async () => false);
    expect(await readMyAgent(r)).toEqual({ at: "box_finish" });
    expect(r.boxNeedsFinish).toHaveBeenCalledTimes(1);
    expect(r.boxReady).not.toHaveBeenCalled();
    expect(r.detect).not.toHaveBeenCalled();
  });
  it("treats a completed box setup as ready to share without checking OpenClaw or Hermes", async () => {
    const r = reads({});
    r.boxReady = vi.fn(async () => true);
    expect(await readMyAgent(r)).toEqual({ at: "box" });
    expect(r.boxReady).toHaveBeenCalledTimes(1);
    expect(r.detect).not.toHaveBeenCalled();
  });
  it("a box setup not complete still goes through the existing detection", async () => {
    const r = reads({ found: view([ready("openclaw")]) });
    r.boxReady = vi.fn(async () => false);
    expect(await readMyAgent(r)).toEqual({ at: "new", runtime: "openclaw" });
    expect(r.detect).toHaveBeenCalledTimes(1);
  });
  it("a completed box setup with sharing off is still off, and with sharing running is ready", async () => {
    const off = reads({ off: true });
    off.boxReady = vi.fn(async () => true);
    expect(await readMyAgent(off)).toEqual({ at: "off" });
    expect(off.boxReady).not.toHaveBeenCalled();
    const on = reads({ running: true });
    on.boxReady = vi.fn(async () => true);
    expect(await readMyAgent(on)).toEqual({ at: "ready" });
    expect(on.boxReady).not.toHaveBeenCalled();
  });
  it("is the one C50 screen, with 'Check again', when a read fails", async () => {
    const s = await readMyAgent(reads({ found: Object.assign(new Error("x"), { code: "share_detect_busy" }) }));
    expect(s.at).toBe("failed");
    if (s.at === "failed") expect(s.failure.fix.label).toBe("Check again");
  });
});

describe("where the main window shows My agent", () => {
  it("is above the list and the task, so it shows with a task selected too", () => {
    const at = appSource.indexOf("<MyAgentStart");
    expect(at).toBeGreaterThan(0);
    expect(at).toBeLessThan(appSource.indexOf('<main class="body">'));
    expect(appSource.match(/<MyAgentStart/g)?.length).toBe(1);
  });
});
