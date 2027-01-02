// @vitest-environment happy-dom

import { flushSync, mount, unmount } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi, type Mock } from "vitest";
import type { api as realApi } from "../lib/api";
import { kept } from "../lib/kept";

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

import App from "../App.svelte";
import { SET_UP_SHARING } from "./SideList.svelte";

const LISTENERS: Name[] = [
  "onTaskUpdated", "onAgentsChanged", "onPeersChanged", "onReverifyChanged", "onUpdateAvailable", "onPairLink", "onOwnLink",
  "onOpenTarget", "onBackgroundNote", "onApprovalsUpdated", "onStatusChanged", "onPairingChanged",
  "onConnectorActivity", "onConnectorPeers", "onConnectorNotices",
];
let app: Record<string, unknown> | null = null;

async function settle() {
  for (let i = 0; i < 10; i++) {
    await Promise.resolve();
    flushSync();
  }
}

beforeEach(() => {
  localStorage.clear();
  kept.clear();
  for (const f of Object.values(api)) f.mockReset();
  for (const name of LISTENERS) api[name].mockImplementation(() => Promise.resolve(() => {}));
  for (const n of ["agents", "peers", "reverifications", "tasks"] as Name[]) api[n].mockResolvedValue([]);
  for (const n of [
    "takePairLink", "updateCheck", "takeOpenTarget", "pairingState", "pairingQr", "pairLinkRelay", "explainReason",
    "keyLimits", "autoPay", "connectorActivity", "connectorPeers",
  ] as Name[]) api[n].mockResolvedValue(null);
  api.billingStatus.mockResolvedValue({ needed: false, state: "not_set", last4: null, problem: null, exposed_dir: null });
  api.appInfo.mockResolvedValue({ version: "0.1.0", backend: "relay", results_dir: "/tmp/batonly" });
  api.warnings.mockResolvedValue({ lines: [], clock_off: false });
  api.backgroundSettings.mockResolvedValue({ keep_running: false });
  api.approvals.mockResolvedValue({ available: true, running: true, problem: null, items: [] });
  api.vitalsStatus.mockResolvedValue({ asked: true, enabled: false, sent: [] });
});
afterEach(() => {
  if (app) void unmount(app);
  app = null;
  document.body.innerHTML = "";
});

describe("paused sharing in the app", () => {
  it("explains the pause without starting detection or sign-in", async () => {
    app = mount(App, { target: document.body });
    flushSync();
    await settle();
    [...document.body.querySelectorAll<HTMLButtonElement>("nav button")]
      .find((b) => b.textContent?.trim() === SET_UP_SHARING)!
      .click();
    flushSync();
    await settle();
    expect(document.body.querySelector('[data-testid="box-setup-page"]')?.textContent?.trim())
      .toBe("Sharing Claude Code and Codex is paused.");
    expect(api.boxSetupState).not.toHaveBeenCalled();
    expect(api.boxSetupSignIn).not.toHaveBeenCalled();
    expect(api.boxSetupContinue).not.toHaveBeenCalled();
  });
});
