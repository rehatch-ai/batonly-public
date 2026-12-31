// @vitest-environment happy-dom
//
// C44 part 2: App.svelte's "What your agent offers" (was "Pair someone") on "Sharing is on" opens the sharing
// window on the offer screen, where "Copy invite link" is the one way to make a
// link; the old link dialog and its grant screen are gone. The window and its
// adapters are real; only the Rust side (lib/api and Tauri's invoke) is
// replaced, and the entry's gate is opened for the test.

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

vi.mock("../lib/shareFlow", async (original) => ({ ...(await original<typeof import("../lib/shareFlow")>()), canShareFromHere: () => true }));

import App from "../App.svelte";

const MAC = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)";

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
  for (const name of ["agents", "peers", "reverifications", "tasks"] as Name[]) api[name].mockResolvedValue([]);
  const nothing: Name[] = ["takePairLink", "updateCheck", "takeOpenTarget", "pairingState", "pairingQr", "pairLinkRelay", "explainReason", "shareOwnDevices", "vitalsNote"];
  for (const name of nothing) api[name].mockResolvedValue(null);
  api.warnings.mockResolvedValue({ lines: [], clock_off: false });
  api.billingStatus.mockResolvedValue({ needed: false, state: "not_set", last4: null, problem: null, exposed_dir: null });
  api.approvals.mockResolvedValue({ available: false, running: false, problem: null, items: [] });
  api.appInfo.mockResolvedValue({ version: "0.9.1", backend: "relay", results_dir: "/tmp/batonly" });

  // A computer with OpenClaw set up and switched off; sharing runs once it is kept on.
  let running = false;
  // C108: installed and switched off, so "Turn sharing on" is still the main window's own turn-on (a folder whose turn-on
  // installs goes to the sharing window instead).
  api.connectorState.mockImplementation(() => Promise.resolve(running ? { state: "running" } : { state: "disabled", setup: { state: "disabled" } }));
  api.shareDetect.mockResolvedValue({ openclaw: { config: "found", program: true, version: "2026.11.3", verdict: "reviewed" }, hermes: null, set_up: true });
  api.boxSetupRecord.mockResolvedValue({ complete: false, agent: null, version: null, needs_finish: false });
  api.shareCheck.mockResolvedValue({ ok: true, checks: [{ check: "relay", status: "pass", code: "relay_ok" }] });
  api.sharingOpen.mockResolvedValue(undefined);
  api.connectorPeers.mockResolvedValue({ peers: [{ peer: "dev-1", name: "Ada", typed_name: "Ada", own_device: false }] });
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

describe("What your agent offers (was Pair someone), from 'Sharing is on'", () => {
  it("opens the sharing window on the offer screen and closes Sharing is on, making no link here", async () => {
    await open(MAC);
    await enter();
    await press("again-continue");
    expect(text("again-done")).toBe("Sharing is on.");
    expect(api.sharingOpen).not.toHaveBeenCalled();
    expect(text("again-pair")).toBe("What your agent offers");
    await press("again-pair");
    expect(api.sharingOpen).toHaveBeenCalledTimes(1);
    expect(api.sharingOpen).toHaveBeenCalledWith("offer");
    // Back to the main window: no dialog, no link, no six words, no grant.
    expect(document.body.querySelector("dialog[open]")).toBeNull();
    expect(q("again-done")).toBeNull();
    expect(q("my-agent")).not.toBeNull();
    expect(sent.filter((c) => c.startsWith("sharer_pair") || c.startsWith("sharer_grant"))).toEqual([]);
  });
});
