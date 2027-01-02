// @vitest-environment happy-dom
//
// C52 (#1453): the one sharing switch, a state line and one button, in Settings, Sharing and on "My agent".
// Every word is Dee's (15 Dec).

import { flushSync, mount, unmount } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const api = vi.hoisted(() => ({
  connectorState: vi.fn(),
  connectorTurnOff: vi.fn(),
  connectorPause: vi.fn(),
  connectorResume: vi.fn(),
  connectorStartError: vi.fn(async () => null),
  shareOpenclawPutBackFailed: vi.fn(async () => ({ failed: false })),
  sharingOpen: vi.fn(async () => {}),
}));
vi.mock("../lib/api", () => ({ api }));

import SharingSwitch from "./SharingSwitch.svelte";
import * as W from "../lib/sharingSwitch";

let mounted: Record<string, unknown>[] = [];
const settle = async () => {
  for (let i = 0; i < 10; i++) {
    await Promise.resolve();
    flushSync();
  }
};
const q = (id: string) => document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const text = (id: string) => q(id)?.textContent?.replace(/\s+/g, " ").trim() ?? "";
async function press(id: string) {
  const b = q(id) as HTMLButtonElement | null;
  if (!b) throw new Error(`no ${id}`);
  if (b.disabled) throw new Error(`${id} is disabled`);
  b.click();
  await settle();
}

const installed = (state: string, running = state === "running") => ({
  state,
  setup: { state: "installed", running, unit_problem: null },
  source: "installed_unit",
  notes: [],
});
const ON = installed("running");
const OFF = { state: "disabled", setup: { state: "disabled" }, source: "installed_unit", notes: [] };
const NEVER = { state: "not_set_up", setup: null, source: null, notes: [] };

async function open(st: unknown, props: Record<string, unknown> = {}) {
  if (st instanceof Error || (typeof st === "object" && st !== null && "code" in st && !("state" in st))) api.connectorState.mockRejectedValue(st);
  else api.connectorState.mockResolvedValue(st);
  const onTurnOn = vi.fn();
  const onChanged = vi.fn();
  mounted.push(mount(SharingSwitch, { target: document.body, props: { onTurnOn, onChanged, ...props } }));
  await settle();
  return { onTurnOn, onChanged };
}

beforeEach(() => {
  vi.clearAllMocks();
  api.connectorTurnOff.mockResolvedValue({ action: "disabled" });
  api.connectorStartError.mockResolvedValue(null);
});
afterEach(() => {
  for (const c of mounted) void unmount(c);
  mounted = [];
  document.body.innerHTML = "";
});

describe("Dee's words (15 Dec)", () => {
  it("are these, and none names the machinery", () => {
    expect(W.ON_LINE).toBe("Sharing is on.");
    expect(W.ON_TEXT).toBe("Turning it off keeps everything set up. Cards that are with your agent stop.");
    expect(W.TURN_OFF).toBe("Turn sharing off");
    expect(W.OFF_LINE).toBe("Sharing is off. Nobody can pass you a card until you turn it on.");
    expect(W.TURN_ON).toBe("Turn sharing on");
    expect(W.NOT_WORKING_LINE).toBe("Sharing isn't working.");
    expect(W.TURNING_OFF).toBe("Turning off…");
    expect(W.TURNING_ON).toBe("Turning on…");
    expect(W.LINUX_OFF_LINE).toBe("Sharing is off. To turn it on, use a terminal.");
    expect(W.LINUX_GUIDE_LINK).toBe("How to set it up");
    const q = W.LINUX_OFF_QUESTION;
    expect(q.title).toBe("Turn sharing off?");
    expect(`${q.before}${q.link}${q.after}`).toBe("To turn it on again, use a terminal; the guide says how.");
    expect([q.link, q.yes, q.no]).toEqual(["the guide", "Turn off", "Cancel"]);
    expect(W.TAKE_OFF_BUTTON).toBe("Take sharing off this computer…");
    expect(W.TAKE_OFF_LINE).toBe(
      "Turns sharing off and removes what Batonly set up to run it. Your friends keep their access and can pass cards again when you turn sharing back on.",
    );
    const all = Object.values(W)
      .flatMap((v) => (typeof v === "string" ? [v] : Object.values(v)))
      .join(" ")
      .toLowerCase();
    for (const word of ["service", "daemon", "connector", "install", "launchd", "systemd"]) expect(all).not.toContain(word);
  });
});

describe("on", () => {
  it("is the line, what turning off does, and one button that turns off with no question", async () => {
    const { onChanged } = await open(ON);
    expect(text("sharing-switch-line")).toBe("Sharing is on.");
    expect(text("sharing-switch-text")).toBe(W.ON_TEXT);
    expect(document.body.querySelectorAll("button").length).toBe(1);
    let done: (v: unknown) => void = () => {};
    api.connectorTurnOff.mockImplementation(() => new Promise((r) => (done = r)));
    await press("sharing-switch-off");
    // While busy: "Turning off…", and the button can't be pressed again.
    expect(text("sharing-switch-off")).toBe("Turning off…");
    expect((q("sharing-switch-off") as HTMLButtonElement).disabled).toBe(true);
    expect(q("sharing-switch-question")).toBeNull();
    api.connectorState.mockResolvedValue(OFF);
    done({ action: "disabled" });
    await settle();
    expect(api.connectorTurnOff).toHaveBeenCalledTimes(1);
    expect(text("sharing-switch-line")).toBe(W.OFF_LINE);
    expect(onChanged).toHaveBeenCalledTimes(1);
  });
  it("starting says so, as the tray does (C106, #1853); run by hand, there is nothing of ours to turn off", async () => {
    await open(installed("starting"));
    expect(text("sharing-switch-line")).toBe("Sharing is starting.");
    for (const c of mounted) void unmount(c);
    mounted = [];
    await open({ state: "running", setup: { state: "not_installed", reason: "absent" }, source: "default", notes: [] });
    expect(text("sharing-switch-line")).toBe("Sharing is on.");
    expect(q("sharing-switch-off")).toBeNull();
  });
  it("says what it saw after a turn-off that left something running, or that failed", async () => {
    await open(ON);
    await press("sharing-switch-off");
    expect(text("sharing-switch-said")).toContain("still looks to be running");
    api.connectorTurnOff.mockRejectedValue({ code: "service_manager_failed" });
    await press("sharing-switch-off");
    expect(text("sharing-switch-failed")).toBe("Batonly couldn't turn sharing off. Try again.");
  });
});

describe("off", () => {
  it("is the line and 'Turn sharing on', which opens today's turn-on screen and turns nothing on here", async () => {
    const { onTurnOn } = await open(OFF);
    expect(text("sharing-switch-line")).toBe(W.OFF_LINE);
    await press("sharing-switch-on");
    expect(onTurnOn).toHaveBeenCalledTimes(1);
    expect(api.connectorTurnOff).not.toHaveBeenCalled();
  });
  // C108: taken off this computer (#1275), turning on installs: the sharing window, with the question up
  // (sharingSwitchAsk.svelte.test.ts).
  it.each([["switched off", OFF]])("%s: a place that was set up goes to today's turn-on screen", async (_n, st) => {
    const { onTurnOn } = await open(st);
    await press("sharing-switch-on");
    expect(onTurnOn).toHaveBeenCalledTimes(1);
    expect(api.sharingOpen).not.toHaveBeenCalled();
  });
  it("never set up reads as off, and 'Turn sharing on' opens the sharing window's turn-on, not today's screen", async () => {
    const { onTurnOn } = await open(NEVER);
    expect(text("sharing-switch-line")).toBe(W.OFF_LINE);
    await press("sharing-switch-on");
    // C108: with Rust's question already up there.
    expect(api.sharingOpen).toHaveBeenCalledWith("turn_on_ask");
    expect(onTurnOn).not.toHaveBeenCalled();
    expect(api.connectorTurnOff).not.toHaveBeenCalled();
  });
  it("never set up: a window that won't open says so, and trying again opens it", async () => {
    const openSetup = vi.fn().mockRejectedValueOnce({ code: "identity_error" }).mockResolvedValueOnce(undefined);
    const { onTurnOn } = await open(NEVER, { openSetup });
    await press("sharing-switch-on");
    expect(q("sharing-switch-open-failed")).not.toBeNull();
    await press("sharing-switch-open-failed-fix");
    expect(openSetup).toHaveBeenCalledTimes(2);
    expect(q("sharing-switch-open-failed")).toBeNull();
    expect(onTurnOn).not.toHaveBeenCalled();
  });
});

describe("not working", () => {
  it("switched on and not running: the line, the C50 cause and fix, and a quiet turn-off", async () => {
    api.connectorStartError.mockResolvedValue({ code: "openclaw_config_missing" } as never);
    await open(installed("installed_stopped"));
    expect(text("sharing-switch-line")).toBe("Sharing isn't working.");
    expect(text("sharing-switch-cause-cause")).toBe("There's nothing to share until OpenClaw is set up on this computer.");
    // The line above is the title: the box doesn't say one again.
    expect(q("sharing-switch-cause-title")).toBeNull();
    expect(q("sharing-switch-off")?.className).toContain("quiet");
    api.connectorState.mockClear();
    await press("sharing-switch-cause-fix");
    expect(api.connectorState).toHaveBeenCalledTimes(1);
  });
  it.each([
    ["a state that can't be read", { state: "connect_failed", setup: { state: "installed" }, source: "installed_unit", notes: [] }],
    ["a read that fails", { code: "service_call_timeout" }],
  ])("%s: Dee's 'can't tell', with Check again, Copy details and the turn-off", async (_n, st) => {
    await open(st);
    expect(text("sharing-switch-line")).toBe("Sharing isn't working.");
    expect(text("sharing-switch-cause-cause")).toBe("Batonly can't tell whether sharing is on.");
    expect(text("sharing-switch-cause-fix")).toBe("Check again");
    expect(q("sharing-switch-cause-copy")).not.toBeNull();
    expect(q("sharing-switch-off")).not.toBeNull();
  });
  it("no connector to ask: nothing at all", async () => {
    await open({ code: "no_connector" });
    expect(q("sharing-switch")).toBeNull();
  });
});

describe("Linux", () => {
  it("on: turning off asks first, with the guide in its sentence; Cancel changes nothing", async () => {
    await open(ON, { linux: true });
    expect(text("sharing-switch-line")).toBe("Sharing is on.");
    await press("sharing-switch-off");
    expect(api.connectorTurnOff).not.toHaveBeenCalled();
    expect(q("sharing-switch-question")?.textContent).toContain("Turn sharing off?");
    expect(text("sharing-switch-question-text")).toBe("To turn it on again, use a terminal; the guide says how.");
    expect(text("sharing-switch-question-guide")).toBe("the guide");
    expect(q("linux-share-guide")).toBeNull();
    await press("sharing-switch-question-guide");
    expect(q("linux-share-guide")).not.toBeNull();
    expect(text("sharing-switch-question-yes")).toBe("Turn off");
    expect(text("sharing-switch-question-no")).toBe("Cancel");
    await press("sharing-switch-question-no");
    expect(q("sharing-switch-question")).toBeNull();
    expect(api.connectorTurnOff).not.toHaveBeenCalled();
  });
  it("on: 'Turn off' turns it off", async () => {
    await open(ON, { linux: true });
    await press("sharing-switch-off");
    api.connectorState.mockResolvedValue(OFF);
    await press("sharing-switch-question-yes");
    expect(api.connectorTurnOff).toHaveBeenCalledTimes(1);
    expect(q("sharing-switch-question")).toBeNull();
    expect(text("sharing-switch-line")).toBe("Sharing is off. To turn it on, use a terminal. How to set it up");
  });
  it("off: the line and its guide, and no button that turns anything on", async () => {
    const { onTurnOn } = await open(OFF, { linux: true });
    expect(text("sharing-switch-line")).toBe("Sharing is off. To turn it on, use a terminal. How to set it up");
    expect(q("sharing-switch-on")).toBeNull();
    await press("sharing-switch-guide");
    expect(q("linux-share-guide")).not.toBeNull();
    expect(onTurnOn).not.toHaveBeenCalled();
  });
});

describe("a friend's card failed its startup check", () => {
  const startNotice = { dismiss: vi.fn(), report: vi.fn() };
  const button = (name: string) => [...document.querySelectorAll("button")].find((b) => b.textContent === name)!;

  it("reports without passing card data, and keeping sharing on only dismisses", async () => {
    await open(ON, { startNotice });
    expect(text("start-notice")).toContain("won’t retry");
    button("Report").click();
    expect(startNotice.report).toHaveBeenCalledWith();
    expect(startNotice.dismiss).not.toHaveBeenCalled();
    button("Keep sharing on").click();
    expect(startNotice.dismiss).toHaveBeenCalledTimes(1);
    expect(api.connectorPause).not.toHaveBeenCalled();
    expect(api.connectorResume).not.toHaveBeenCalled();
    expect(api.connectorTurnOff).not.toHaveBeenCalled();
    expect(text("sharing-switch-line")).toBe(W.ON_LINE);
  });

  it("pauses once and follows the connector through the confirmed resume path", async () => {
    await open(ON, { startNotice });
    api.connectorPause.mockResolvedValueOnce({});
    api.connectorState.mockResolvedValue({ ...ON, paused: "owner_paused" });
    button("Pause sharing").click();
    button("Pause sharing").click();
    await settle();
    expect(api.connectorPause).toHaveBeenCalledTimes(1);
    expect(startNotice.dismiss).toHaveBeenCalledOnce();
    expect(text("sharing-switch-line")).toBe("Sharing is paused.");
    expect(q("start-notice")).toBeNull();
    api.connectorResume.mockResolvedValueOnce({});
    api.connectorState.mockResolvedValue(ON);
    button("Resume sharing").click();
    await settle();
    expect(api.connectorResume).toHaveBeenCalledOnce();
    expect(text("sharing-switch-line")).toBe(W.ON_LINE);
  });

  it("keeps the notice and rereads the switch after a failed pause", async () => {
    await open(ON, { startNotice });
    api.connectorPause.mockRejectedValueOnce(new Error("private data"));
    button("Pause sharing").click();
    await settle();
    expect(startNotice.dismiss).not.toHaveBeenCalled();
    expect(text("sharing-switch-line")).toBe(W.ON_LINE);
    expect(document.querySelector('[role="alert"]')?.textContent).toContain("couldn’t confirm");
    expect(document.body.textContent).not.toContain("private data");
  });

  it("does not offer keep or resume for a runtime refusal", async () => {
    await open({ ...ON, paused: "runtime_setting_on" }, { startNotice });
    expect(q("start-notice")).toBeNull();
    expect(button("Resume sharing")).toBeUndefined();
  });
});
