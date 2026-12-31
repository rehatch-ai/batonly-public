// @vitest-environment happy-dom
//
// C44 part 2: "What your agent offers" on C46's My agent page does what
// MyAgentStart's does: with sharing running it opens the sharing window on the
// offer screen, where "Copy invite link" is, and never today's "Sharing is on".
// Setup as in shareEntryPath.svelte.test.ts.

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
}

// C46's page, not MyAgentStart's strip: the button inside the page's section.
const pageOffers = () =>
  [...document.body.querySelectorAll<HTMLButtonElement>('section[aria-label="My agent"] button')].find(
    (b) => b.textContent?.trim() === "What your agent offers",
  );

describe("C46's What your agent offers", () => {
  it.each([
    ["macOS", MAC],
    ["Windows", WINDOWS],
  ])("on %s, with sharing running, opens the sharing window on the offer screen", async (_name, userAgent) => {
    api.connectorState.mockResolvedValue({ state: "running" });
    api.sharingOpen.mockResolvedValue(undefined);
    await open(userAgent);
    const b = pageOffers();
    expect(b).toBeDefined();
    b!.click();
    await settle();
    expect(api.sharingOpen).toHaveBeenCalledWith("offer");
    expect(q("again-done")).toBeNull();
    expect(q("again-pair")).toBeNull();
  });
});
