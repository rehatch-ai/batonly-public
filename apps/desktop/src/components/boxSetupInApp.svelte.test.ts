// @vitest-environment happy-dom
//
// The setup screen is in the app's main navigation and stays fail-closed
// when the setup state cannot be read (a command failure shows the app's
// words with a retry, not a blank or a crash).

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
import { READ_FAILED } from "../lib/boxSetup";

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

describe("setup once fail-closed in the app", () => {
  it("shows the app's read failure with a retry when the setup command fails", async () => {
    api.boxSetupState.mockRejectedValueOnce({ code: "internal" });
    api.boxSetupState.mockResolvedValueOnce({
      complete: false,
      agent: { kind: "claude-code", version: "2.1.358", supported: true },
      find_error: null,
      skills: [],
      skills_error: null,
      sign_in: { state: "signed_out", error: null },
      accepted: false,
      words_version: 1,
      blockers: ["not_accepted", "sign_in_required"],
      can_continue: false,
      completed: null,
      record_error: null,
    });
    app = mount(App, { target: document.body });
    flushSync();
    await settle();
    [...document.body.querySelectorAll<HTMLButtonElement>("nav button")]
      .find((b) => b.textContent?.trim() === SET_UP_SHARING)!
      .click();
    flushSync();
    await settle();
    expect(
      document.body.querySelector('[data-testid="box-setup-read-error"]')?.textContent?.replace(/\s+/g, " ").trim(),
    ).toBe(READ_FAILED);
    document.body.querySelector<HTMLButtonElement>('[data-testid="box-setup-retry"]')!.click();
    flushSync();
    await settle();
    expect(document.body.querySelector('[data-testid="box-setup-screen"]')).not.toBeNull();
  });
});

it("refreshes sharing status for every stopped card while preserving the stop reasons", async () => {
  api.connectorActivity.mockResolvedValue({
    recent: ["a", "b"].map((task_id) => ({
      task_id, reason: "sign_in_required", state: "TASK_STATE_CANCELED", ended_at: new Date().toISOString(),
    })),
  });
  const signedIn = { sign_in: { state: "signed_in" } };
  api.boxSetupState.mockResolvedValueOnce({ sign_in: { state: "signed_out" } }).mockResolvedValue(signedIn);
  api.boxSetupReSignIn.mockResolvedValue(signedIn);
  app = mount(App, { target: document.body });
  flushSync();
  await settle();
  const buttons = () => document.querySelectorAll<HTMLButtonElement>('[data-testid="finished-sign-in"]');
  expect(buttons()).toHaveLength(2);
  buttons()[0]!.click();
  buttons()[1]!.click();
  await settle();
  expect(api.boxSetupReSignIn).toHaveBeenCalledTimes(1);
  expect(api.boxSetupState).toHaveBeenCalledTimes(2);
  expect(buttons()).toHaveLength(0);
  const rows = document.querySelectorAll('[data-testid="finished-today"] li');
  expect(rows).toHaveLength(2);
  for (const row of rows) expect(row.textContent).toContain("Stopped because your agent needed you to sign in.");
});
