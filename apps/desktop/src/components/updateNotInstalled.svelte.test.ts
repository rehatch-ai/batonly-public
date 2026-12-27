// @vitest-environment happy-dom
//
//
// An update the Windows installer ended without installing (no administrator's approval, error 1602): the notice
// `update_not_installed` shows Dee's words in Settings and beside an offered update, as text (never as HTML).
// Through the real App with the Rust side (lib/api) replaced.
// Through the real App with the Rust side (lib/api) replaced.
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
import { UPDATE_NOT_INSTALLED_TEXT, updateNoticeText } from "../lib/updateError";

const LISTENERS: Name[] = [
  "onTaskUpdated", "onAgentsChanged", "onPeersChanged", "onReverifyChanged", "onUpdateAvailable", "onPairLink", "onOwnLink",
  "onOpenTarget", "onBackgroundNote", "onApprovalsUpdated", "onStatusChanged", "onPairingChanged",
  "onConnectorActivity",
  "onConnectorPeers",
  "onConnectorNotices",
];
let app: Record<string, unknown> | null = null;

async function settle() {
  for (let i = 0; i < 10; i++) {
    await Promise.resolve();
    flushSync();
  }
}
const click = async (label: string) => {
  const b = [...document.body.querySelectorAll("button")].find((x) => x.textContent?.trim().startsWith(label));
  expect(b, label).toBeTruthy();
  (b as HTMLButtonElement).click();
  await settle();
};
const texts = (testid: string) => [...document.body.querySelectorAll(`[data-testid=${testid}]`)].map((e) => e.textContent);

const NOT_INSTALLED = { code: "update_not_installed", params: {} };
const WORDS =
  "The update was not installed. Windows needed an administrator's approval to install it, and it was not given in time. Nothing was changed, and this version of Batonly keeps working. To update, ask an administrator to install the new version from https://batonly.ai/download.";
const status = (over: Record<string, unknown> = {}) => ({
  up_to_date: false, newest_signed_at: null, notices: [], refused: null, ...over,
});

beforeEach(() => {
  const proto = HTMLDialogElement.prototype;
  proto.showModal = function (this: HTMLDialogElement) { this.setAttribute("open", ""); };
  proto.close = function (this: HTMLDialogElement) { this.removeAttribute("open"); this.dispatchEvent(new Event("close")); };
  localStorage.clear();
  kept.clear();
  for (const f of Object.values(api)) f.mockReset();
  for (const name of LISTENERS) api[name].mockImplementation(() => Promise.resolve(() => {}));
  for (const n of ["agents", "peers", "reverifications", "tasks"] as Name[]) api[n].mockResolvedValue([]);
  for (const n of ["takePairLink", "updateCheck", "takeOpenTarget", "pairingState", "pairingQr", "pairLinkRelay", "explainReason", "keyLimits", "autoPay"] as Name[]) api[n].mockResolvedValue(null);
  api.billingStatus.mockResolvedValue({ needed: false, state: "not_set", last4: null, problem: null, exposed_dir: null });
  api.approvals.mockResolvedValue({ available: false, running: false, problem: null, items: [] });
  api.appInfo.mockResolvedValue({ version: "0.1.0", backend: "relay", results_dir: "/tmp/batonly" });
  api.warnings.mockResolvedValue({ lines: [], clock_off: false });
  api.backgroundSettings.mockResolvedValue({ keep_running: false });
  api.onBackgroundNote.mockResolvedValue(() => {});
});
afterEach(() => {
  if (app) void unmount(app);
  app = null;
  document.body.innerHTML = "";
});

async function openSettings() {
  app = mount(App, { target: document.body });
  flushSync();
  await settle();
  await click("Settings");
}

describe("update_not_installed", () => {
  it("is worded by one constant", () => {
    expect(updateNoticeText(NOT_INSTALLED)).toBe(UPDATE_NOT_INSTALLED_TEXT);
    expect(UPDATE_NOT_INSTALLED_TEXT).toBe(WORDS);
  });

  it("shows in Settings as the exact text", async () => {
    api.updateStatus.mockResolvedValue(status({ notices: [NOT_INSTALLED] }));
    await openSettings();
    expect(texts("update-notice")).toEqual([WORDS]);
  });

  it("shows beside an offered update as the exact text", async () => {
    api.updateStatus.mockResolvedValue(status({ notices: [NOT_INSTALLED] }));
    api.updateCheck.mockResolvedValue({ version: "0.9.4", current: "0.9.3", notes: null });
    app = mount(App, { target: document.body });
    flushSync();
    await settle();
    expect(texts("update-notice")).toEqual([WORDS]);
  });

  it("is text only: params with markup are never rendered as HTML", async () => {
    api.updateStatus.mockResolvedValue(
      status({ notices: [{ code: "update_not_installed", params: { x: "<img src=x onerror=alert(1)>" } }] }),
    );
    await openSettings();
    expect(document.body.querySelector("img")).toBeNull();
    const el = document.body.querySelector("[data-testid=update-notice]");
    expect(el?.children).toHaveLength(0);
    expect(el?.textContent).toBe(WORDS);
  });
});
