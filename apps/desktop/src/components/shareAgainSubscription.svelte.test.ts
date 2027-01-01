// @vitest-environment happy-dom
//
// Item 2456: ShareAgain has no subscription box and no second question. A subscription sign-in in the check turns
// sharing on with one press, as any other passing check does; a check that fails still asks nothing more.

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
import ShareAgain from "./ShareAgain.svelte";

const api = vi.mocked(shareFlowApi);
const SIGNED_IN = [{ code: "subscription_login_warning", status: "warn", params: { provider: "openai_codex" } }];

async function settle() {
  for (let i = 0; i < 5; i++) {
    await Promise.resolve();
    await new Promise((r) => setTimeout(r, 0));
    flushSync();
  }
}
const q = (id: string) => document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`);
async function press(id: string) {
  (q(id) as HTMLButtonElement).click();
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
});
afterEach(() => {
  for (const m of mounted) unmount(m);
  mounted = [];
  document.body.innerHTML = "";
  vi.restoreAllMocks();
});

describe("ShareAgain without the subscription box", () => {
  it("a subscription sign-in turns on with one press: no box, no second question, no API-key button", async () => {
    vi.spyOn(shareSetupApi, "check").mockResolvedValue(SIGNED_IN as never);
    await openAgain();
    await press("again-confirm");
    expect(q("sub-warning")).toBeNull();
    expect(document.body.textContent).not.toContain("Use an API key instead");
    expect(document.body.textContent).not.toContain("Continue without saving");
    expect(api.keepSharing).toHaveBeenCalledTimes(1);
    expect(api.keepSharing).toHaveBeenCalledWith(true);
  });

  it("a check that names no subscription turns on as before, in one press", async () => {
    vi.spyOn(shareSetupApi, "check").mockResolvedValue([]);
    await openAgain();
    await press("again-confirm");
    expect(q("sub-warning")).toBeNull();
    expect(api.keepSharing).toHaveBeenCalledWith(true);
  });

  it("a passing check opened at the check turns on with one Continue, no warning", async () => {
    vi.spyOn(shareSetupApi, "check").mockResolvedValue(SIGNED_IN as never);
    await openAgain({ atCheck: true });
    await press("again-continue");
    expect(q("sub-warning")).toBeNull();
    expect(api.keepSharing).toHaveBeenCalledWith(true);
  });

  it("a check that can't run still stops before anything starts", async () => {
    const check = vi.spyOn(shareSetupApi, "check").mockRejectedValue({ code: "internal" });
    await openAgain();
    await press("again-confirm");
    expect(document.body.querySelector('[data-testid="again-check-failure-title"]')?.textContent).toBe("Batonly couldn't finish this");
    expect(api.keepSharing).not.toHaveBeenCalled();
    check.mockResolvedValue(SIGNED_IN as never);
    await press("again-check-failure-fix");
    expect(check).toHaveBeenCalledTimes(2);
    expect(q("again-check-failure")).toBeNull();
    expect(q("sub-warning")).toBeNull();
    expect(api.keepSharing).toHaveBeenCalledWith(true);
  });
});
