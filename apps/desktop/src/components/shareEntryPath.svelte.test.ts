// @vitest-environment happy-dom
//
// G28: the whole sharing path with the entry on, as the app wires it: the entry
// button, screens 1 to 6, "Sharing is on", then the Sharing screen. The window
// and its adapters are real; only the Rust side (lib/api and Tauri's invoke)
// is replaced.

import { flushSync, mount, unmount } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi, type Mock } from "vitest";
import type { api as realApi } from "../lib/api";

type Name = keyof typeof realApi;
const api = vi.hoisted(() => {
  const made: Record<string, Mock> = {};
  return new Proxy(made, {
    get(target, key: string) {
      target[key] ??= vi.fn();
      return target[key];
    },
  }) as unknown as Record<Name, Mock>;
});
vi.mock("../lib/api", () => ({ api }));
const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

import { sharingWindowFake } from "../lib/test-sharing-window";
import App from "../App.svelte";
import Root from "../Root.svelte";

const MAC = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)";
const WINDOWS = "Mozilla/5.0 (Windows NT 10.0; Win64; x64)";
const LINUX = "Mozilla/5.0 (X11; Linux x86_64)";

const LISTENERS: Name[] = [
  "onTaskUpdated",
  "onAgentsChanged",
  "onPeersChanged",
  "onReverifyChanged",
  "onUpdateAvailable",
  "onPairLink",
  "onOwnLink",
  "onOpenTarget",
  "onBackgroundNote",
  "onApprovalsUpdated",
  "onStatusChanged",
  "onPairingChanged",
  "onConnectorPeers",
  "onConnectorNotices",
  "onConnectorGrants",
  "onConnectorActivity",
];

let mounted: Record<string, unknown>[] = [];
// The commands the screens send, in order.
let sent: string[] = [];

function polyfillDialog() {
  const proto = HTMLDialogElement.prototype;
  proto.showModal = function (this: HTMLDialogElement) {
    this.setAttribute("open", "");
  };
  proto.close = function (this: HTMLDialogElement) {
    this.removeAttribute("open");
    this.dispatchEvent(new Event("close"));
  };
}

beforeEach(() => {
  polyfillDialog();
  localStorage.clear();
  for (const f of Object.values(api)) f.mockReset();
  // C108: a sharing window opened with its question up presses once by itself; it gets an answer in every test.
  api.sharingTurnOn.mockResolvedValue({ on: false, check: { ok: false, checks: [] } });
  api.sharingPrograms.mockResolvedValue(null);
  vi.useFakeTimers();
  sent = [];
  for (const name of LISTENERS) api[name].mockResolvedValue(() => {});
  for (const name of ["agents", "peers", "reverifications", "tasks"] as Name[]) api[name].mockResolvedValue([]);
  const nothing: Name[] = ["takePairLink", "updateCheck", "takeOpenTarget", "pairingState", "pairingQr", "pairLinkRelay", "explainReason", "shareOwnDevices", "vitalsNote"];
  for (const name of nothing) api[name].mockResolvedValue(null);
  api.warnings.mockResolvedValue({ lines: [], clock_off: false });
  api.backgroundSettings.mockResolvedValue({});
  // C47 part C: the key box is in the `sharing` window, here mounted in the same page.
  const sharing = sharingWindowFake();
  api.sharingOpen.mockImplementation(sharing.sharingOpen);
  api.onSharingKeyStep.mockImplementation(sharing.onSharingKeyStep);
  api.sharingClose.mockImplementation(sharing.sharingClose);
  api.keyLimits.mockResolvedValue(null);
  api.billingStatus.mockResolvedValue({ needed: false, state: "not_set", last4: null, problem: null, exposed_dir: null });
  api.approvals.mockResolvedValue({ available: false, running: false, problem: null, items: [] });
  api.appInfo.mockResolvedValue({ version: "0.9.1", backend: "relay", results_dir: "/tmp/batonly" });

  // A computer with OpenClaw and nothing set up; sharing runs once it is kept on.
  let running = false;
  api.connectorState.mockImplementation(() => Promise.resolve({ state: running ? "running" : "not_set_up" }));
  api.shareDetect.mockResolvedValue({ openclaw: { config: "found", program: true, version: "2026.11.3", verdict: "reviewed" }, hermes: null });
  api.boxSetupRecord.mockResolvedValue({ complete: false, agent: null, version: null, needs_finish: false });
  api.shareCheck.mockResolvedValue({ ok: true, checks: [{ check: "relay", status: "pass", code: "relay_ok" }] });
  // C49 part 4b: a person's row opens their page and has no Remove; the removal steps below run on a row that keeps
  // it, one of the owner's own devices (shown by its own name).
  api.connectorPeers.mockResolvedValue({ peers: [{ peer: "dev-1", name: "Ada", own_device: true }] });
  api.connectorGrants.mockResolvedValue({ grants: [{ peer: "dev-1", grant: {}, agents: [{ holder_state: "active" }] }] });
  invoke.mockReset();
  invoke.mockImplementation((command: string) => {
    sent.push(command);
    if (command === "connector_keep_sharing") running = true;
    return Promise.resolve(null);
  });
});

afterEach(() => {
  for (const c of mounted) void unmount(c);
  mounted = [];
  flushSync();
  document.body.innerHTML = "";
  vi.useRealTimers();
  vi.restoreAllMocks();
});

async function settle() {
  for (let i = 0; i < 20; i++) {
    await Promise.resolve();
    flushSync();
  }
}
async function wait(ms: number) {
  await vi.advanceTimersByTimeAsync(ms);
  await settle();
}
const q = (id: string) => document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const text = (id: string) => q(id)?.textContent?.replace(/\s+/g, " ").trim() ?? "";
async function press(id: string) {
  const b = q(id) as HTMLButtonElement | null;
  if (!b) throw new Error(`no ${id}`);
  if (b.disabled) throw new Error(`${id} is disabled`);
  b.click();
  await settle();
}

// C44 part 3a: the one way in is "My agent" (MyAgentStart): its button for the state it read.
async function enter() {
  await settle();
  const b = q("my-agent-offers") ?? q("sharing-switch-on");
  if (!b) throw new Error("no My agent button");
  (b as HTMLButtonElement).click();
  await settle();
}

async function open(userAgent: string) {
  vi.spyOn(navigator, "userAgent", "get").mockReturnValue(userAgent);
  mounted.push(mount(App, { target: document.body }));
  await settle();
}

describe("the sharing path, entry on", () => {
  it.each([
    ["macOS", MAC],
    ["Windows", WINDOWS],
  ])("on %s opens the sharing window on 'Share your agent', which turns sharing on there", async (_name, userAgent) => {
    await open(userAgent);
    await enter();
    // C44 part 3b: the button opens the `sharing` window on its first screen; nothing is asked or set up from here.
    expect(api.sharingOpen).toHaveBeenCalledWith("turn_on");
    expect(text("share-start-text")).toBe("Turn sharing on first. Then you choose what your agent offers and copy an invite link.");
    expect(q("share-name")).toBeNull();
    api.sharingTurnOn.mockResolvedValue({ on: true });
    api.offerView.mockReturnValue(new Promise(() => {}));
    await press("share-start-turn-on");
    expect(api.sharingTurnOn).toHaveBeenCalledWith(false);
    expect(q("share-start-starting")).not.toBeNull();
    // The main window set up and installed nothing.
    expect(sent).not.toContain("connector_keep_sharing");
    expect(sent).not.toContain("share_create");
    expect(sent).not.toContain("connector_install");
  });

  // The pack's off-and-on steps: remove from Settings, then back on from the button.
  it.each([
    ["macOS", MAC, "file that starts"],
    ["Windows", WINDOWS, "sign-in task"],
  ])("on %s removes sharing and turns it on again, in that system's words", async (_name, userAgent, thing) => {
    let state: { state: string; reason?: string } = { state: "running" };
    api.connectorState.mockImplementation(() => Promise.resolve(state));
    invoke.mockImplementation((command: string) => {
      sent.push(command);
      if (command === "connector_remove") state = { state: "not_installed", reason: "absent" };
      if (command === "connector_keep_sharing") state = { state: "running" };
      return Promise.resolve(command === "connector_remove" ? { action: "removed" } : null);
    });
    await open(userAgent);
    [...document.body.querySelectorAll("button")].find((b) => b.textContent?.trim() === "Settings")?.click();
    await settle();
    await press("remove-sharing-open");
    expect(text("remove-what")).toContain(thing);
    expect(q("remove-trash") === null).toBe(thing === "sign-in task");
    expect(sent).not.toContain("connector_remove");
    await wait(600);
    await press("remove-confirm");
    expect(text("remove-done")).toContain(thing);
    await press("remove-close");
    api.sharingTurnOn.mockResolvedValue({ on: false, check: { ok: false, checks: [] } });
    api.sharingPrograms.mockResolvedValue(null);
    await enter();
    // C108 (#1869): set up and taken off this computer, turning on installs: "Turn sharing on" opens the sharing window
    // with Rust's question already up (its check comes first there), never the main window's own turn-on screen.
    expect(api.sharingOpen).toHaveBeenLastCalledWith("turn_on_ask");
    expect(document.getElementById("again-title")).toBeNull();
    expect(sent).not.toContain("connector_keep_sharing");
    // "Share your agent" pressed its own button once by itself: Rust's question is the next thing the owner sees.
    expect(api.sharingTurnOn).toHaveBeenCalledTimes(1);
    expect(api.sharingTurnOn).toHaveBeenCalledWith(false);
  });

  // G14A4-2, G28c-N6 (C44 part 3a): the read behind "My agent" opens no share screen by itself, however late it
  // answers, and never over another dialog; only a press hands over.
  it("a late answer of the My agent read opens no screen by itself", async () => {
    const held: ((v: { state: string }) => void)[] = [];
    api.connectorState.mockImplementation(() => new Promise((r) => held.push(r as never)));
    await open(MAC);
    const other = document.createElement("dialog");
    other.setAttribute("open", "");
    document.body.append(other);
    api.connectorState.mockResolvedValue({ state: "running" });
    expect(held.length).toBeGreaterThan(0);
    for (const r of held) r({ state: "running" });
    await settle();
    expect(q("again-done")).toBeNull();
    expect(q("again-confirm")).toBeNull();
    // A press while another dialog is open hands nothing over either.
    await press("my-agent-offers");
    expect(q("again-done")).toBeNull();
    other.remove();
  });

  const button = (label: string) => [...document.body.querySelectorAll("button")].find((b) => b.textContent?.trim() === label);
  async function click(label: string) {
    const b = button(label);
    if (!b || b.disabled) throw new Error(`no usable button "${label}"`);
    b.click();
    await settle();
  }

  it("has no button on Linux, only the line", async () => {
    await open(LINUX);
    expect(q("my-agent-offers")).toBeNull();
    // C52: the switch, Linux's: no button while off (a terminal turns it on).
    expect(q("sharing-switch")).not.toBeNull();
    expect(q("sharing-switch-on")).toBeNull();
    // Settings: the Sharing part is the switch alone (G28-N4: nothing else of sharing).
    await click("Settings");
    // ("My agent" is hidden while Settings is open: the one switch shown is Settings'.)
    expect(document.getElementById("settings-sharing")).not.toBeNull();
    expect(document.body.querySelectorAll('[data-testid="sharing-switch"]').length).toBe(1);
    expect(document.querySelector("dialog [data-testid=sharing-switch]")).not.toBeNull();
    for (const id of ["see-devices-open", "remove-sharing-open", "terms-sharing-off"]) expect(q(id)).toBeNull();
  });
});

// #1490 (Tess, Windows, OpenClaw not signed in): a setup whose check ended in "Needs fixing" is reached again at its
// check, through the real door and adapter; nothing asks for a name, nothing is created, nothing is a dead end.
describe("a setup that needs fixing, from the button (#1490; C108)", () => {
  const NOT_SIGNED_IN = { ok: false, checks: [{ check: "relay", status: "pass", code: "relay_ok" }, { check: "OpenClaw config", status: "fail" }] };
  it.each([
    ["macOS", MAC],
    ["Windows", WINDOWS],
  ])("on %s, a folder set up with no service yet hands Turn sharing on to the sharing window, with the question up", async (_name, userAgent) => {
    // What share_create leaves: the folder set up, no service yet. Turning on installs, which only the sharing window
    // does: Rust's check runs there first, and a failed one shows on "Share your agent" (C108, turn_on.rs).
    const state: Record<string, unknown> = { state: "not_installed", reason: "absent" };
    api.connectorState.mockImplementation(() => Promise.resolve(state));
    api.shareDetect.mockResolvedValue({ openclaw: { config: "found", program: true, version: "2026.11.3", verdict: "reviewed" }, hermes: null, set_up: true });
  api.boxSetupRecord.mockResolvedValue({ complete: false, agent: null, version: null, needs_finish: false });
    invoke.mockImplementation((command: string) => {
      sent.push(command);
      return Promise.resolve(null);
    });
    api.sharingTurnOn.mockResolvedValue({ on: false, check: NOT_SIGNED_IN });
    api.sharingPrograms.mockResolvedValue(null);
    await open(userAgent);
    await enter();
    expect(api.sharingOpen).toHaveBeenLastCalledWith("turn_on_ask");
    expect(document.getElementById("again-title")).toBeNull();
    expect(sent).not.toContain("connector_keep_sharing");
    // "Share your agent" pressed its own button once by itself: Rust's question is the next thing the owner sees.
    expect(api.sharingTurnOn).toHaveBeenCalledTimes(1);
    expect(api.sharingTurnOn).toHaveBeenCalledWith(false);
  });
  it("a door that cannot tell opens the sharing window's first screen, never a setup in the main window", async () => {
    // A state the door does not offer "Turn sharing on" for: what was the setup is now the `sharing` window (C44 3b).
    api.connectorState.mockResolvedValue({ state: "not_installed", reason: "foreign" });
    api.shareDetect.mockResolvedValue({ openclaw: { config: "found", program: true, version: "2026.11.3", verdict: "reviewed" }, hermes: null, set_up: true });
  api.boxSetupRecord.mockResolvedValue({ complete: false, agent: null, version: null, needs_finish: false });
    api.shareCheck.mockResolvedValue(NOT_SIGNED_IN);
    await open(WINDOWS);
    await enter();
    await settle();
    expect(q("share-next")).toBeNull();
    expect(q("share-name")).toBeNull();
    expect(q("share-error")).toBeNull();
  });
});
