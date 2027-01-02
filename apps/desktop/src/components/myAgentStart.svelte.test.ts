// @vitest-environment happy-dom
//
// C44 part 3a: "My agent", the one way in to sharing (MyAgentStart).

import { flushSync, mount, unmount } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import MyAgentStart from "./MyAgentStart.svelte";
import type { MyAgentReads } from "../lib/myAgent";
import { CONTINUE as BOX_SETUP_CONTINUE, TITLE as BOX_SETUP_TITLE } from "../lib/boxSetup";
import type { DetectView } from "../lib/shareSetup";
import type { SharePlatform } from "../lib/shareFlow";

// C52: the switch inside reads the state the tray reads; nothing else of `api` is used here.
const api = vi.hoisted(() => ({
  connectorState: vi.fn(),
  connectorTurnOff: vi.fn(),
  connectorStartError: vi.fn(async () => null),
  shareOpenclawPutBackFailed: vi.fn(async () => ({ failed: false })),
}));
vi.mock("../lib/api", () => ({ api }));
const OFF = { state: "disabled", setup: { state: "disabled" }, source: "installed_unit", notes: [] };
const ON = { state: "running", setup: { state: "installed", running: true, unit_problem: null }, source: "installed_unit", notes: [] };

let mounted: Record<string, unknown>[] = [];

beforeEach(() => {
  vi.useFakeTimers();
  api.connectorState.mockReset().mockResolvedValue(OFF);
  api.connectorTurnOff.mockReset().mockResolvedValue({ action: "disabled" });
});
afterEach(() => {
  for (const c of mounted) void unmount(c);
  mounted = [];
  flushSync();
  document.body.innerHTML = "";
  vi.useRealTimers();
});

async function settle() {
  for (let i = 0; i < 20; i++) {
    await Promise.resolve();
    flushSync();
  }
}
const q = (id: string) => document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const text = (id: string) => q(id)?.textContent?.replace(/\s+/g, " ").trim() ?? "";
async function press(id: string) {
  const b = q(id) as HTMLButtonElement | null;
  if (!b) throw new Error(`no ${id}`);
  b.click();
  await settle();
}

const found = (f: Partial<DetectView>): DetectView => ({ found: [], existing: null, ...f });

function show(o: {
  hasCards?: boolean;
  platform?: SharePlatform;
  backend?: string;
  reads?: Partial<MyAgentReads>;
  anybody?: () => Promise<boolean>;
}) {
  const onHandOver = vi.fn();
  const openFirst = vi.fn(async () => true);
  const openTurnOn = vi.fn(async () => {});
  const openOffers = vi.fn(async () => {});
  const openBoxSetup = vi.fn();
  const reads: MyAgentReads = {
    running: async () => false,
    setUpOff: async () => false,
    detect: async () => found({}),
    ...o.reads,
  };
  const spied = {
    running: vi.fn(reads.running),
    setUpOff: vi.fn(reads.setUpOff),
    detect: vi.fn(reads.detect),
    ...(reads.boxReady ? { boxReady: vi.fn(reads.boxReady) } : {}),
    ...(reads.boxNeedsFinish ? { boxNeedsFinish: vi.fn(reads.boxNeedsFinish) } : {}),
  };
  mounted.push(
    mount(MyAgentStart, {
      target: document.body,
      props: {
        platform: o.platform ?? "mac",
        hasCards: o.hasCards,
        backend: o.backend ?? "relay",
        onHandOver,
        openBoxSetup,
        reads: spied,
        anybody: o.anybody ?? (async () => false),
        openFirst,
        openTurnOn,
        openOffers,
      },
    }),
  );
  return { onHandOver, openBoxSetup, openFirst, openTurnOn, openOffers, reads: spied };
}

describe("finding the agent", () => {
  it("shows nothing for the first second, then one grey line, and nothing once it passes", async () => {
    let answer: (v: boolean) => void = () => {};
    show({ reads: { running: () => new Promise<boolean>((r) => (answer = r)) } });
    await settle();
    expect(text("my-agent")).toBe("");
    await vi.advanceTimersByTimeAsync(999);
    await settle();
    expect(q("my-agent-looking")).toBeNull();
    await vi.advanceTimersByTimeAsync(1);
    await settle();
    expect(text("my-agent-looking")).toBe("Looking for your agent…");
    answer(true);
    await settle();
    expect(q("my-agent-looking")).toBeNull();
    expect(text("my-agent-no-cards")).toBe("No tasks yet. Your friend's tasks will show here.");
  });
});

describe("a working agent", () => {
  it("opens the sharing window by itself through the first-open rule, saying nobody has access", async () => {
    const { openFirst, onHandOver, openOffers } = show({ reads: { running: async () => true } });
    await settle();
    expect(openFirst).toHaveBeenCalledTimes(1);
    expect(openFirst).toHaveBeenCalledWith(true);
    // C44 part 2: the button opens the sharing window on the offer screen, where "Copy invite link" is.
    expect(text("my-agent-offers")).toBe("Share my agent");
    await press("my-agent-offers");
    expect(openOffers).toHaveBeenCalledTimes(1);
    expect(onHandOver).not.toHaveBeenCalled();
    expect(openFirst).toHaveBeenCalledTimes(1);
  });
  it("says somebody has access when somebody has, or when that can't be read it does not ask at all", async () => {
    const a = show({ reads: { running: async () => true }, anybody: async () => true });
    await settle();
    expect(a.openFirst).toHaveBeenCalledWith(false);
    for (const c of mounted) void unmount(c);
    mounted = [];
    const b = show({ reads: { running: async () => true }, anybody: () => Promise.reject(new Error("no")) });
    await settle();
    expect(b.openFirst).not.toHaveBeenCalled();
    expect(q("my-agent-offers")).not.toBeNull();
  });
  it("a program ready and not shared yet: the same line and button, which open 'Share your agent' in the sharing window", async () => {
    const { onHandOver, openFirst, openTurnOn } = show({ reads: { detect: async () => found({ found: [{ runtime: "openclaw", version: "1", verdict: "reviewed" }] }) } });
    await settle();
    expect(text("my-agent-no-cards")).toBe("No tasks yet. Your friend's tasks will show here.");
    await press("my-agent-offers");
    // C44 part 3b: the `sharing` window's first screen, not a setup in the main window.
    expect(openTurnOn).toHaveBeenCalledTimes(1);
    expect(onHandOver).not.toHaveBeenCalled();
    // Nothing to offer yet: no window by itself.
    expect(openFirst).not.toHaveBeenCalled();
  });
  it("legacy box setup needing finish: shows the box setup prompt, never OpenClaw/Hermes, and Continue opens it", async () => {
    const detect = vi.fn(async () => found({}));
    const { openBoxSetup, openFirst, openTurnOn } = show({
      reads: { running: async () => true, boxNeedsFinish: async () => true, boxReady: async () => false, detect },
    });
    await settle();
    expect(text("my-agent-title")).toBe(BOX_SETUP_TITLE);
    expect(q("my-agent-text")).toBeNull();
    expect(document.body.textContent).not.toContain("No agent found on this computer");
    expect(document.body.textContent).not.toContain("Batonly lends an agent you already run with OpenClaw or Hermes");
    expect(q("my-agent-show-where")).toBeNull();
    expect(q("my-agent-offers")).toBeNull();
    expect(text("my-agent-box-setup")).toBe(BOX_SETUP_CONTINUE);
    expect(detect).not.toHaveBeenCalled();
    await press("my-agent-box-setup");
    expect(openBoxSetup).toHaveBeenCalledTimes(1);
    expect(openTurnOn).not.toHaveBeenCalled();
    expect(openFirst).not.toHaveBeenCalled();
  });
  it("box setup complete: shows the ready card state and offers the friend link without OpenClaw or Hermes", async () => {
    const detect = vi.fn(async () => found({}));
    const { openFirst, openTurnOn } = show({ reads: { boxReady: async () => true, detect } });
    await settle();
    expect(q("my-agent-title")).toBeNull();
    expect(text("my-agent-no-cards")).toBe("No tasks yet. Your friend's tasks will show here.");
    expect(text("my-agent-offers")).toBe("Share my agent");
    expect(detect).not.toHaveBeenCalled();
    await press("my-agent-offers");
    expect(openTurnOn).toHaveBeenCalledTimes(1);
    expect(openFirst).not.toHaveBeenCalled();
  });
});

describe("the no-cards line (C89)", () => {
  it("shows with no card in any group, and goes while any card is in one", async () => {
    show({ reads: { running: async () => true } });
    await settle();
    expect(q("my-agent-no-cards")).not.toBeNull();
    for (const c of mounted) void unmount(c);
    mounted = [];
    flushSync();
    document.body.innerHTML = "";
    show({ hasCards: true, reads: { running: async () => true } });
    await settle();
    expect(q("my-agent")).not.toBeNull();
    expect(q("my-agent-no-cards")).toBeNull();
  });
});

describe("a read that answers after the page has gone", () => {
  it("changes nothing and asks nothing", async () => {
    let answer: (v: boolean) => void = () => {};
    const { openFirst } = show({ reads: { running: () => new Promise<boolean>((r) => (answer = r)) } });
    await settle();
    for (const c of mounted) void unmount(c);
    mounted = [];
    flushSync();
    answer(true);
    await settle();
    expect(openFirst).not.toHaveBeenCalled();
    expect(q("my-agent")).toBeNull();
  });
});

describe("sharing turned off", () => {
  it("says so above the page and turns it on through today's path", async () => {
    const { onHandOver } = show({ reads: { setUpOff: async () => true } });
    await settle();
    // C52: the one switch: its line and its one button.
    expect(text("sharing-switch-line")).toBe("Sharing is off. Nobody can pass you a card until you turn it on.");
    expect(text("sharing-switch-on")).toBe("Turn sharing on");
    await press("sharing-switch-on");
    expect(onHandOver).toHaveBeenCalledWith("again");
  });
});

describe("sharing on (C52)", () => {
  it("the switch says so and turns off with one press, then the page looks again", async () => {
    api.connectorState.mockResolvedValue(ON);
    const { reads } = show({ reads: { running: async () => true } });
    await settle();
    expect(text("sharing-switch-line")).toBe("Sharing is on.");
    expect(text("sharing-switch-text")).toBe("Turning it off keeps everything set up. Cards that are with your agent stop.");
    expect(q("my-agent-no-cards")).not.toBeNull();
    api.connectorState.mockResolvedValue(OFF);
    await press("sharing-switch-off");
    expect(api.connectorTurnOff).toHaveBeenCalledTimes(1);
    expect(reads.running).toHaveBeenCalledTimes(2);
  });
  it("a turn-off that failed keeps its line while the page looks again", async () => {
    api.connectorState.mockResolvedValue(ON);
    api.connectorTurnOff.mockRejectedValue({ code: "service_manager_failed" });
    const { reads } = show({ reads: { running: async () => true } });
    await settle();
    await press("sharing-switch-off");
    expect(reads.running).toHaveBeenCalledTimes(2);
    expect(text("sharing-switch-failed")).toBe("Batonly couldn't turn sharing off. Try again.");
    expect(text("sharing-switch-line")).toBe("Sharing is on.");
  });
});

describe("no agent yet", () => {
  it("a Hermes whose version can't be read: its own title and text, and 'Check again' as the only button", async () => {
    const { reads } = show({ reads: { detect: async () => found({ found: [{ runtime: "hermes", version: null, verdict: "unknown" }] }) } });
    await settle();
    expect(text("my-agent-title")).toBe("Batonly can't tell which version of Hermes this is");
    expect(text("my-agent-text")).toBe(
      'Batonly works with Hermes at commit b5f15a6d3188. It couldn\'t read the version on this computer. Press "Check again".',
    );
    expect(q("my-agent-show-where")).toBeNull();
    expect(q("my-agent")!.querySelectorAll("button")).toHaveLength(1);
    await press("my-agent-check");
    expect(reads.detect).toHaveBeenCalledTimes(2);
  });
  it("a Hermes the trust check refused is still the not-set-up screen, with 'Check again' and no unsupported-version words", async () => {
    const { reads } = show({ reads: { detect: async () => found({ found: [{ runtime: "hermes", version: "v1.1.2", verdict: "not_allowed_other_account" }] }) } });
    await settle();
    expect(text("my-agent-title")).toBe("Hermes isn't set up yet");
    expect(text("my-agent-text")).toBe("There's nothing to share until Hermes is set up on this computer.");
    expect(q("my-agent-show-where")).toBeNull();
    expect(q("my-agent")!.querySelectorAll("button")).toHaveLength(1);
    await press("my-agent-check");
    expect(reads.detect).toHaveBeenCalledTimes(2);
  });
  it.each([
    [
      { runtime: "openclaw" as const, version: "2026.12.24", verdict: "not_supported" as const },
      "Batonly can't share this version of OpenClaw yet",
      'You have OpenClaw 2026.12.24. Batonly works with OpenClaw 2026.11.3. Nothing was changed. You can still use a friend\'s agent: open "Use a friend\'s agent".',
    ],
    [
      { runtime: "openclaw" as const, version: "2026.3.13", verdict: "not_supported" as const },
      "This version of OpenClaw is too old to share",
      'You have OpenClaw 2026.3.13. Batonly works with OpenClaw 2026.11.3. Install 2026.11.3, not the newest one, then press "Check again".',
    ],
    [
      { runtime: "openclaw" as const, version: null, verdict: "unknown" as const },
      "Batonly can't tell which version of OpenClaw this is",
      'Batonly works with OpenClaw 2026.11.3. It couldn\'t read the version on this computer. Press "Check again".',
    ],
    [
      { runtime: "hermes" as const, version: "v1.1.2", verdict: "not_supported" as const },
      "Batonly can't share this version of Hermes yet",
      'You have Hermes v1.1.2. Batonly works with Hermes at commit b5f15a6d3188. Nothing was changed. You can still use a friend\'s agent: open "Use a friend\'s agent".',
    ],
  ])("an unsupported version (%o) shows Dee's title and text on Mac and Windows", async (f, title, body) => {
    for (const platform of ["mac", "windows"] as const) {
      const { reads } = show({ platform, reads: { detect: async () => found({ found: [f] }) } });
      await settle();
      expect(text("my-agent-title")).toBe(title);
      expect(text("my-agent-text")).toBe(body);
      expect(q("my-agent-show-where")).toBeNull();
      expect(q("my-agent-check")).not.toBeNull();
      expect(q("my-agent")!.querySelectorAll("button")).toHaveLength(1);
      await press("my-agent-check");
      expect(reads.detect).toHaveBeenCalledTimes(2);
      for (const c of mounted) void unmount(c);
      mounted = [];
      flushSync();
      document.body.innerHTML = "";
    }
  });
  it("no program: the words, 'Check again', and the one place to show Batonly where it is", async () => {
    const { reads, onHandOver } = show({});
    await settle();
    expect(text("my-agent-title")).toBe("No agent found on this computer");
    expect(text("my-agent-text")).toBe("Batonly lends an agent you already run with OpenClaw or Hermes. Set one up, then check again.");
    expect(text("my-agent-hint")).toBe("Have Claude Code or Codex? Choose Set up sharing at the side.");
    expect(text("my-agent-check")).toBe("Check again");
    await press("my-agent-check");
    expect(reads.detect).toHaveBeenCalledTimes(2);
    await press("my-agent-show-where");
    expect(onHandOver).toHaveBeenCalledWith("where");
  });
  it("a read that fails: the one C50 screen, whose 'Check again' reads again", async () => {
    let fail = true;
    const { reads } = show({
      reads: {
        detect: async () => {
          if (fail) throw Object.assign(new Error("x"), { code: "share_detect_busy" });
          return found({});
        },
      },
    });
    await settle();
    expect(q("my-agent-failed")).not.toBeNull();
    fail = false;
    await press("my-agent-failed-fix");
    expect(reads.detect).toHaveBeenCalledTimes(2);
    expect(text("my-agent-title")).toBe("No agent found on this computer");
  });
});

describe("where nothing is read", () => {
  it("Linux, off: the switch's line and its link, which opens the guide; no button, and no finding", async () => {
    api.connectorState.mockResolvedValue({ state: "not_set_up", setup: null, source: null, notes: [] });
    const { reads } = show({ platform: "linux" });
    await settle();
    expect(text("sharing-switch-line")).toBe("Sharing is off. To turn it on, use a terminal. How to set it up");
    expect(document.body.querySelectorAll("button").length).toBe(1);
    expect(q("linux-share-guide")).toBeNull();
    await press("sharing-switch-guide");
    expect(q("linux-share-guide")).not.toBeNull();
    expect(reads.running).not.toHaveBeenCalled();
  });
  it("starts reading once the backend is known, and never without the real relay", async () => {
    const { reads } = show({ backend: "fake" });
    await settle();
    expect(q("my-agent")).toBeNull();
    expect(reads.running).not.toHaveBeenCalled();
  });
});
