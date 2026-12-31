// @vitest-environment happy-dom
//
// #1341 through the whole window: the empty state and the New task hint say "no agent" only from a list that was read,
// the devices part only from devices that were read; the pair dialog's button opens the sharing screen where it can be
// opened. Only the Rust side (lib/api and Tauri's invoke) is replaced.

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
  vi.useFakeTimers();
  sent = [];
  for (const name of LISTENERS) api[name].mockResolvedValue(() => {});
  for (const name of ["agents", "peers", "reverifications", "tasks", "inviteJoins", "friendAgentRemovals"] as Name[]) {
    api[name].mockResolvedValue([]);
  }
  const nothing: Name[] = ["takePairLink", "updateCheck", "takeOpenTarget", "pairingState", "pairingQr", "pairLinkRelay", "explainReason", "shareOwnDevices", "vitalsNote"];
  for (const name of nothing) api[name].mockResolvedValue(null);
  api.warnings.mockResolvedValue({ lines: [], clock_off: false });
  api.backgroundSettings.mockResolvedValue({});
  api.keyLimits.mockResolvedValue(null);
  api.billingStatus.mockResolvedValue({ needed: false, state: "not_set", last4: null, problem: null, exposed_dir: null });
  api.approvals.mockResolvedValue({ available: false, running: false, problem: null, items: [] });
  api.appInfo.mockResolvedValue({ version: "0.9.1", backend: "relay", results_dir: "/tmp/batonly" });

  // A computer with OpenClaw and nothing set up; sharing runs once it is kept on.
  let running = false;
  api.connectorState.mockImplementation(() => Promise.resolve({ state: running ? "running" : "not_set_up" }));
  api.shareDetect.mockResolvedValue({ openclaw: { config: "found", program: true, version: "2026.11.3", verdict: "reviewed" }, hermes: null });
  api.shareCheck.mockResolvedValue({ ok: true, apiKeySeen: true, checks: [{ check: "relay", status: "pass", code: "relay_ok" }] });
  api.connectorPeers.mockResolvedValue({ peers: [{ peer: "dev-1", name: "Ada", own_device: false }] });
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

async function open(userAgent: string) {
  vi.spyOn(navigator, "userAgent", "get").mockReturnValue(userAgent);
  mounted.push(mount(App, { target: document.body }));
  await settle();
  // C46: the window opens on "My agent"; this empty state is under "Use a friend's agent".
  Array.from(document.body.querySelectorAll("nav button"))
    .find((b) => b.textContent?.trim() === "Use a friend's agent")
    ?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  await settle();
}

const peer = (device_id: string, name: string) => ({
  device_id,
  name,
  relay_host: "relay.example",
  paired_at: "2026-12-09T14:46:39Z",
  safety_code: "one two three four five six",
  status: "paired",
  key_invalid: false,
});
const NO_AGENT = "No agent is shared with you yet.";
const newTask = () => Array.from(document.body.querySelectorAll("button")).find((b) => b.textContent?.trim() === "New task");
// C44 part 3a: no "Pair a device" button; the pair dialog opens for a pairing link opened from outside.
async function openWithLink(userAgent: string) {
  api.takePairLink.mockResolvedValue("batonly://pair#abc");
  await open(userAgent);
}

describe("\"Use a friend's agent\" before the first link (C53, #1454)", () => {
  const field = () => document.body.querySelector<HTMLInputElement>('[data-testid="invite-field"]');
  const label = () => document.body.querySelector("label[for='invite-link']")?.textContent?.trim();

  it("no agent: one field, and no line about pairing or a New task button", async () => {
    await open(MAC);
    expect(field()).not.toBeNull();
    expect(label()).toBe("Paste the invite link your friend sent");
    expect(document.body.textContent).not.toContain(NO_AGENT);
    expect(document.body.textContent).not.toContain("No agent is shared with this app");
    expect(newTask()).toBeUndefined();
  });

  it("a paired device that shares nothing: the field too, nothing names the device", async () => {
    api.peers.mockResolvedValue([peer("devA", "my-pc")]);
    await open(MAC);
    expect(field()).not.toBeNull();
    expect(document.body.textContent).not.toContain("my-pc");
  });

  it("agents not read (the read failed): no field and no line says no agent", async () => {
    api.agents.mockRejectedValue(new Error("offline"));
    await open(MAC);
    expect(field()).toBeNull();
    expect(document.body.textContent).not.toContain(NO_AGENT);
  });
});

describe("the pair dialog's way to the sharing screen (#1341)", () => {
  it.each([
    ["macOS", MAC],
    ["Windows", WINDOWS],
  ])("on %s: Make a link offers the sharing screen, which opens in its place", async (_name, userAgent) => {
    await openWithLink(userAgent);
    (document.body.querySelector("input[type=radio][value=show]") as HTMLInputElement).click();
    await settle();
    await press("pair-to-share");
    expect(document.body.querySelector("#pair-title")).toBeNull();
    // C44 part 3b: the setup is the `sharing` window's "Share your agent".
    expect(api.sharingOpen).toHaveBeenCalledWith("turn_on");
    expect(api.pairStart).not.toHaveBeenCalled();
  });

  it("on Linux: the warning without a button", async () => {
    await openWithLink(LINUX);
    (document.body.querySelector("input[type=radio][value=show]") as HTMLInputElement).click();
    await settle();
    expect(text("show-warn")).toBe("A link from here doesn't let the other computer use an agent.");
    expect(q("pair-to-share")).toBeNull();
  });
});
