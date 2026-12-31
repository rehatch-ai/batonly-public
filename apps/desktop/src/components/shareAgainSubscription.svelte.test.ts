// @vitest-environment happy-dom
//
// C44, Sam's choice B, updated 31 Dec 2026: "Turn sharing on" for a share that is switched off (ShareAgain) shows the
// subscription warning and its tick box unless the app sees that the agent uses an API key, including a recorded or
// unseen sign-in. Continue waits for the tick, saves the answer (providers, wording version) and turns on; a new
// sign-in, or older words, asks again.

import { flushSync, mount, unmount } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../lib/shareFlowApi", () => ({
  shareFlowApi: {
    keepSharing: vi.fn(),
    sharing: vi.fn(),
    trouble: vi.fn(),
    paired: vi.fn(),
    needsRewrite: vi.fn(),
    clearLeftOver: vi.fn(),
    startError: vi.fn(),
  },
}));

import { shareFlowApi } from "../lib/shareFlowApi";
import { shareSetupApi } from "../lib/shareSetupApi";
import { ownDevicesApi } from "../lib/ownDevicesApi";
import { OWN_NOT_SAVED, OWN_USE_KEY_BACK, SUBSCRIPTION_WARNING_VERSION } from "../lib/ownDevices";
import {
  SUBSCRIPTION_WARNING_TEXT,
  SUBSCRIPTION_WARNING_TICK,
  SUBSCRIPTION_WARNING_TITLE,
} from "../lib/subscriptionWarning";
import type { CheckLine } from "../lib/shareSetup";
import ShareAgain from "./ShareAgain.svelte";

const api = vi.mocked(shareFlowApi);
const SIGNED_IN_LINES: CheckLine[] = [{ code: "subscription_login_warning", status: "warn", params: { provider: "openai_codex" } }];
const result = (lines: CheckLine[] = [], apiKeySeen = false) => ({ lines, apiKeySeen });
const rec = (providers: string[], warning_version: string | null = SUBSCRIPTION_WARNING_VERSION) => ({
  providers,
  confirmed_at: 1_800_000_000,
  agent_version: "1",
  app_version: "0.9.1",
  warning_version,
});

async function settle() {
  for (let i = 0; i < 5; i++) {
    await Promise.resolve();
    await new Promise((r) => setTimeout(r, 0));
    flushSync();
  }
}
const q = (id: string) => document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const text = (id: string) => q(id)?.textContent?.replace(/\s+/g, " ").trim() ?? "";
async function press(id: string) {
  (q(id) as HTMLButtonElement).click();
  flushSync();
  await settle();
}
async function tick() {
  const box = q("sub-warning-tick") as HTMLInputElement;
  box.click();
  flushSync();
  await settle();
}

let mounted: Record<string, unknown>[] = [];
async function openAgain(more: { atCheck?: boolean } = {}) {
  mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), ...more } }));
  flushSync();
  await settle();
}

beforeEach(() => {
  const proto = HTMLDialogElement.prototype;
  proto.showModal = function (this: HTMLDialogElement) {
    this.setAttribute("open", "");
  };
  proto.close = function (this: HTMLDialogElement) {
    this.removeAttribute("open");
    this.dispatchEvent(new Event("close"));
  };
  vi.clearAllMocks();
  api.keepSharing.mockResolvedValue(undefined);
  api.sharing.mockResolvedValue("off");
  api.trouble.mockResolvedValue(null);
  api.needsRewrite.mockResolvedValue(false);
  api.clearLeftOver.mockResolvedValue(false);
  api.startError.mockResolvedValue(null);
  vi.spyOn(ownDevicesApi, "read").mockResolvedValue(null);
});
afterEach(() => {
  for (const m of mounted) unmount(m);
  mounted = [];
  document.body.innerHTML = "";
  vi.restoreAllMocks();
});

describe("ShareAgain and the subscription warning", () => {
  it("shows the one warning and tick box first; Continue waits for the tick; nothing started", async () => {
    vi.spyOn(shareSetupApi, "check").mockResolvedValue(result(SIGNED_IN_LINES, false));
    await openAgain();
    await press("again-confirm");
    expect(q("sub-warning")?.querySelector("h3")?.textContent).toBe(SUBSCRIPTION_WARNING_TITLE);
    expect(text("sub-warning-text")).toBe(SUBSCRIPTION_WARNING_TEXT);
    expect(q("sub-warning")?.textContent).toContain(SUBSCRIPTION_WARNING_TICK);
    expect(q("sub-warning")?.querySelector('input[type="checkbox"]')).not.toBeNull();
    expect(q("sub-warning")?.querySelector("a")).toBeNull();
    const buttons = [...q("sub-warning")!.querySelectorAll("button")].map((b) => b.textContent?.trim());
    expect(buttons).toEqual(["Use an API key instead", "Continue"]);
    expect((q("sub-warning-continue") as HTMLButtonElement).disabled).toBe(true);
    expect(document.body.textContent).not.toContain("These are my own devices");
    expect(api.keepSharing).not.toHaveBeenCalled();
  });

  it("Continue waits for the tick, then saves the providers and turns on", async () => {
    vi.spyOn(shareSetupApi, "check").mockResolvedValue(result(SIGNED_IN_LINES, false));
    const confirm = vi.spyOn(ownDevicesApi, "confirm").mockResolvedValue({ providers: ["openai_codex"] } as never);
    await openAgain();
    await press("again-confirm");
    await press("sub-warning-continue");
    expect(confirm).not.toHaveBeenCalled();
    await tick();
    expect((q("sub-warning-continue") as HTMLButtonElement).disabled).toBe(false);
    await press("sub-warning-continue");
    expect(confirm).toHaveBeenCalledWith(["openai_codex"], null);
    expect(api.keepSharing).toHaveBeenCalledWith(true);
  });

  it("an answer already in the record for this provider and wording goes straight on", async () => {
    vi.spyOn(shareSetupApi, "check").mockResolvedValue(result(SIGNED_IN_LINES, false));
    vi.spyOn(ownDevicesApi, "read").mockResolvedValue(rec(["openai_codex"]) as never);
    await openAgain();
    await press("again-confirm");
    expect(q("sub-warning")).toBeNull();
    expect(api.keepSharing).toHaveBeenCalledWith(true);
  });

  it("a provider recorded under the older words shows the box again", async () => {
    vi.spyOn(shareSetupApi, "check").mockResolvedValue(result(SIGNED_IN_LINES, false));
    vi.spyOn(ownDevicesApi, "read").mockResolvedValue(rec(["openai_codex"], null) as never);
    await openAgain();
    await press("again-confirm");
    expect(q("sub-warning")).not.toBeNull();
    expect(api.keepSharing).not.toHaveBeenCalled();
  });

  it("a new provider shows it again", async () => {
    vi.spyOn(shareSetupApi, "check").mockResolvedValue(result(SIGNED_IN_LINES, false));
    vi.spyOn(ownDevicesApi, "read").mockResolvedValue(rec(["anthropic_claude"]) as never);
    await openAgain();
    await press("again-confirm");
    expect(q("sub-warning")).not.toBeNull();
    expect(api.keepSharing).not.toHaveBeenCalled();
  });

  it("a sign-in the app cannot see is included; an acceptance with no providers named stops the repeat", async () => {
    const check = vi.spyOn(shareSetupApi, "check").mockResolvedValue(result([], false));
    const confirm = vi.spyOn(ownDevicesApi, "confirm").mockResolvedValue(rec([]) as never);
    await openAgain();
    await press("again-confirm");
    expect(q("sub-warning")).not.toBeNull();
    await tick();
    await press("sub-warning-continue");
    expect(confirm).toHaveBeenCalledWith([], null);
    expect(api.keepSharing).toHaveBeenCalledWith(true);
    // The same unseen state under the current words is not asked again.
    for (const m of mounted) unmount(m);
    mounted = [];
    document.body.innerHTML = "";
    api.keepSharing.mockClear();
    check.mockResolvedValue(result([], false));
    vi.spyOn(ownDevicesApi, "read").mockResolvedValue(rec([]) as never);
    await openAgain();
    await press("again-confirm");
    expect(q("sub-warning")).toBeNull();
    expect(api.keepSharing).toHaveBeenCalledWith(true);
  });

  it("when the app sees the agent uses an API key the box is not shown", async () => {
    vi.spyOn(shareSetupApi, "check").mockResolvedValue(result([], true));
    await openAgain();
    await press("again-confirm");
    expect(q("sub-warning")).toBeNull();
    expect(api.keepSharing).toHaveBeenCalledWith(true);
  });

  it("Use an API key instead goes back with Dee's advice; nothing saved or started", async () => {
    vi.spyOn(shareSetupApi, "check").mockResolvedValue(result(SIGNED_IN_LINES, false));
    const confirm = vi.spyOn(ownDevicesApi, "confirm");
    await openAgain();
    await press("again-confirm");
    await press("sub-warning-use-key");
    expect(q("sub-warning")).toBeNull();
    expect(document.body.textContent).toContain(OWN_USE_KEY_BACK);
    expect(confirm).not.toHaveBeenCalled();
    expect(api.keepSharing).not.toHaveBeenCalled();
  });

  it("an answer that can't be saved says so, and the owner may still go on", async () => {
    vi.spyOn(shareSetupApi, "check").mockResolvedValue(result(SIGNED_IN_LINES, false));
    vi.spyOn(ownDevicesApi, "confirm").mockRejectedValue({ code: "internal" });
    await openAgain();
    await press("again-confirm");
    await tick();
    await press("sub-warning-continue");
    expect(text("own-not-saved")).toBe(OWN_NOT_SAVED);
    expect(api.keepSharing).not.toHaveBeenCalled();
    await press("own-go-on");
    expect(api.keepSharing).toHaveBeenCalledWith(true);
  });

  it("a passing check opened at the check shows the warning too before anything starts (#1490 road)", async () => {
    vi.spyOn(shareSetupApi, "check").mockResolvedValue(result(SIGNED_IN_LINES, false));
    await openAgain({ atCheck: true });
    await press("again-continue");
    expect(q("sub-warning")).not.toBeNull();
    expect(api.keepSharing).not.toHaveBeenCalled();
  });

  // Randy (C44 part 3b): a check that can't run must not let a subscription sign-in through unseen.
  it("a check that can't run stops before anything starts, in the first turn-on's box", async () => {
    const check = vi.spyOn(shareSetupApi, "check").mockRejectedValue({ code: "internal" });
    await openAgain();
    await press("again-confirm");
    expect(text("again-check-failure-title")).toBe("Batonly couldn't finish this");
    expect(text("again-check-failure-fix")).toBe("Try again");
    expect(api.keepSharing).not.toHaveBeenCalled();
    // Its button checks again; once the check runs and finds the sign-in, the warning shows.
    check.mockResolvedValue(result(SIGNED_IN_LINES, false));
    await press("again-check-failure-fix");
    expect(check).toHaveBeenCalledTimes(2);
    expect(q("again-check-failure")).toBeNull();
    expect(q("sub-warning")).not.toBeNull();
    expect(api.keepSharing).not.toHaveBeenCalled();
  });

  it("opened at the check, a check that can't run offers no Continue", async () => {
    vi.spyOn(shareSetupApi, "check").mockRejectedValue({ code: "internal" });
    await openAgain({ atCheck: true });
    expect(q("again-check-failure")).not.toBeNull();
    expect((q("again-continue") as HTMLButtonElement).disabled).toBe(true);
    expect(api.keepSharing).not.toHaveBeenCalled();
  });
});
