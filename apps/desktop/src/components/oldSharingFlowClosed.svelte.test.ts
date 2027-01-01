// @vitest-environment happy-dom
//
// C60 (#1461), PR 4: the old sharing flow cannot be opened. Its screens (the entry, the setup and what it found, the
// invite link dialog, "Done", the own-devices screen) are gone, nothing in the app names them, and the door that led
// to the setup now opens the `sharing` window. What stays live is shown working here through the real App:
// "Turn sharing on" (ShareAgain) and the `sharing` window. Only the Rust side (lib/api and Tauri's invoke) is replaced.

import { readFileSync, existsSync } from "node:fs";
import { resolve } from "node:path";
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

const MAC = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)";
const WINDOWS = "Mozilla/5.0 (Windows NT 10.0; Win64; x64)";

const here = (p: string) => resolve(__dirname, p);
const appSource = readFileSync(here("../App.svelte"), "utf8");

// The old flow's screens, removed by C44 (#1664, #1685, #1739) and #1697.
const OLD_SCREENS = ["ShareEntry", "ShareSetup", "ShareSetupFound", "ShareInvite", "ShareDone", "ShareOwnDevices"];
// Test ids the old screens had (read from their last versions: ShareEntry before 18053a1e3, ShareSetup before
// 9f69bcf96, ShareInvite and ShareDone before 11b5fb254), none of them used by a live screen today: none may show.
const OLD_IDS = [
  "share-entry",
  "share-look",
  "share-looking",
  "share-name",
  "share-next",
  "share-create",
  "share-continue",
  "share-set-up",
  "invite-link",
  "invite-copy",
  "invite-waiting",
  "done-give",
  "done-paired",
  "done-close",
];
// The old flow's link and grant commands, through their `api` wrappers (the module is replaced here, so a call
// through it never reaches `invoke`).
const OLD_API = ["sharerPairInvite", "sharerPairDecide", "sharerGrant", "sharerGrantChoices"] as const;
// The old setup's own commands, which have no `api` wrapper: only a direct `invoke` could send them.
const OLD_COMMANDS = ["share_create", "connector_install"];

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
let sent: string[] = [];
let state: Record<string, unknown> = { state: "not_set_up" };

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
  api.sharingTurnOn.mockResolvedValue({ on: false, check: { ok: false, checks: [] } });
  api.sharingPrograms.mockResolvedValue(null);
  vi.useFakeTimers();
  sent = [];
  state = { state: "not_set_up" };
  for (const name of LISTENERS) api[name].mockResolvedValue(() => {});
  for (const name of ["agents", "peers", "reverifications", "tasks"] as Name[]) api[name].mockResolvedValue([]);
  const nothing: Name[] = ["takePairLink", "updateCheck", "takeOpenTarget", "pairingState", "pairingQr", "pairLinkRelay", "explainReason", "vitalsNote"];
  for (const name of nothing) api[name].mockResolvedValue(null);
  api.warnings.mockResolvedValue({ lines: [], clock_off: false });
  api.backgroundSettings.mockResolvedValue({});
  const sharing = sharingWindowFake();
  api.sharingOpen.mockImplementation(sharing.sharingOpen);
  api.onSharingKeyStep.mockImplementation(sharing.onSharingKeyStep);
  api.sharingClose.mockImplementation(sharing.sharingClose);
  api.keyLimits.mockResolvedValue(null);
  api.billingStatus.mockResolvedValue({ needed: false, state: "not_set", last4: null, problem: null, exposed_dir: null });
  api.approvals.mockResolvedValue({ available: false, running: false, problem: null, items: [] });
  api.appInfo.mockResolvedValue({ version: "0.9.1", backend: "relay", results_dir: "/tmp/batonly" });
  api.connectorState.mockImplementation(() => Promise.resolve(state));
  api.shareDetect.mockResolvedValue({ openclaw: { config: "found", program: true, version: "2026.11.3", verdict: "reviewed" }, hermes: null });
  api.boxSetupRecord.mockResolvedValue({ complete: false, agent: null, version: null, needs_finish: false });
  api.shareCheck.mockResolvedValue({ ok: true, checks: [{ check: "relay", status: "pass", code: "relay_ok" }] });
  api.connectorPeers.mockResolvedValue({ peers: [] });
  api.connectorGrants.mockResolvedValue({ grants: [] });
  invoke.mockReset();
  invoke.mockImplementation((command: string) => {
    sent.push(command);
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
function noOldFlow() {
  for (const id of OLD_IDS) expect(q(id), id).toBeNull();
  for (const name of OLD_API) expect((api as Record<string, Mock | undefined>)[name]?.mock.calls.length ?? 0, name).toBe(0);
  for (const c of OLD_COMMANDS) expect(sent, c).not.toContain(c);
}

describe("the old sharing flow cannot be opened (C60)", () => {
  it("has no screen of its own left, and the app names none", () => {
    for (const name of OLD_SCREENS) {
      expect(existsSync(here(`./${name}.svelte`)), name).toBe(false);
      // Neither imported nor mounted (a comment may still tell its history).
      expect(appSource, name).not.toMatch(new RegExp(`import ${name}\\b|<${name}\\b`));
    }
    // The share screens the main window can still show: none is the old flow's.
    const union = appSource.match(/let share = \$state<([^>]*)>/)?.[1];
    expect(union, "App.svelte's share states").toBeDefined();
    expect(union!.split("|").map((s) => s.trim()).sort()).toEqual(['"again"', '"devices"', '"on"', '"remove"', '"where"', "null"]);
  });

  it("the door that led to the setup opens the sharing window instead", () => {
    const from = appSource.indexOf("async function openShare()");
    const to = appSource.indexOf("let share = $state<");
    expect(from, "openShare in App.svelte").toBeGreaterThan(-1);
    expect(to, "the share states in App.svelte").toBeGreaterThan(from);
    const door = appSource.slice(from, to);
    expect(door).toContain('if (to === "setup") {');
    expect(door).toMatch(/to === "setup"\) \{\s*openSharing\("turn_on"\);\s*return true;/);
  });

  it.each([
    ["macOS", MAC],
    ["Windows", WINDOWS],
  ])("on %s, a computer never set up gets the sharing window, never the old setup", async (_name, userAgent) => {
    await open(userAgent);
    await press("my-agent-offers");
    expect(api.sharingOpen).toHaveBeenCalledWith("turn_on");
    expect(document.getElementById("again-title")).toBeNull();
    noOldFlow();
  });
});

describe("what stays live still works (C60)", () => {
  it.each([
    ["macOS", MAC],
    ["Windows", WINDOWS],
  ])("on %s, Turn sharing on opens ShareAgain for sharing switched off", async (_name, userAgent) => {
    // Switched off (as `connector_turn_off` leaves it): the service is there, so turning on installs nothing.
    state = { state: "disabled", setup: { state: "disabled" }, source: "installed_unit", notes: [] };
    await open(userAgent);
    expect(q("my-agent-off")).not.toBeNull();
    await press("sharing-switch-on");
    expect(document.getElementById("again-title")).not.toBeNull();
    expect(q("again-what")).not.toBeNull();
    noOldFlow();
  });

  it.each([
    ["macOS", MAC],
    ["Windows", WINDOWS],
  ])("on %s, while sharing runs, What can friends ask for? opens the sharing window", async (_name, userAgent) => {
    state = { state: "running" };
    await open(userAgent);
    await press("my-agent-offers");
    expect(api.sharingOpen).toHaveBeenCalledWith("offer");
    noOldFlow();
  });
});
