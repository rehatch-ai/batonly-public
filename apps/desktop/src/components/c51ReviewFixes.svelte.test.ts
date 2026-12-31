// @vitest-environment happy-dom
//
// #1452 (C51), Randy's review of 1684: Copy details on a removal whose own words say to copy them, and on a refused
// restart.

import { flushSync, mount, unmount } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

// C47 part C: the key box is in the `sharing` window, here mounted in the same page (lib/test-sharing-window).
const sharing = vi.hoisted(() => ({ fake: null as null | ReturnType<typeof import("../lib/test-sharing-window").sharingWindowFake> }));
vi.mock("../lib/api", async (importOriginal) => {
  const real = await importOriginal<typeof import("../lib/api")>();
  const { sharingWindowFake } = await import("../lib/test-sharing-window");
  sharing.fake = sharingWindowFake();
  return { ...real, api: { ...real.api, sharingOpen: sharing.fake.sharingOpen, onSharingKeyStep: sharing.fake.onSharingKeyStep, sharingClose: sharing.fake.sharingClose } };
});
vi.mock("../lib/shareFlowApi", () => ({
  shareFlowApi: {
    keepSharing: vi.fn(),
    invite: vi.fn(),
    progress: vi.fn(),
    decide: vi.fn(),
    cancel: vi.fn(),
    grantChoices: vi.fn(),
    grant: vi.fn(),
    sharing: vi.fn(),
    remove: vi.fn(),
    paired: vi.fn(),
    needsRewrite: vi.fn(),
    devices: vi.fn(),
    hasGrant: vi.fn(),
    clearLeftOver: vi.fn(),
    trouble: vi.fn(),
    willRewrite: vi.fn(),
    restart: vi.fn(),
    startError: vi.fn(),
  },
}));

import { shareFlowApi } from "../lib/shareFlowApi";
import ShareRemove from "./ShareRemove.svelte";
import ShareAgain from "./ShareAgain.svelte";
import { shareSetupApi } from "../lib/shareSetupApi";
import { ownDevicesApi } from "../lib/ownDevicesApi";

const api = vi.mocked(shareFlowApi);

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
async function settle() {
  for (let i = 0; i < 5; i++) {
    await Promise.resolve();
    await new Promise((r) => setTimeout(r, 0));
    flushSync();
  }
}
const clean = (s: string | null | undefined) => s?.replace(/\s+/g, " ").trim() ?? "";
const q = (id: string) => document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const text = (id: string) => clean(q(id)?.textContent);
async function press(id: string) {
  (q(id) as HTMLButtonElement).click();
  flushSync();
  await settle();
}

let mounted: Record<string, unknown>[] = [];
beforeEach(() => {
  polyfillDialog();
  vi.clearAllMocks();
  api.sharing.mockReset().mockResolvedValue("off");
  api.trouble.mockReset().mockResolvedValue(null);
  api.startError.mockReset().mockResolvedValue(null);
  api.paired.mockReset().mockResolvedValue({ count: 0, names: [], others: false });
  api.clearLeftOver.mockResolvedValue(false);
  vi.spyOn(shareSetupApi, "check").mockResolvedValue({ lines: [], apiKeySeen: true });
  vi.spyOn(ownDevicesApi, "read").mockResolvedValue(null);
});
afterEach(() => {
  vi.restoreAllMocks();
  for (const c of mounted) void unmount(c);
  mounted = [];
  flushSync();
  document.body.innerHTML = "";
});

describe("Randy's review of 1684 (C51)", () => {
  it("a removal refused with words that say to copy the details offers Copy details; one that does not, does not", async () => {
    vi.spyOn(performance, "now").mockReturnValue(1000);
    mounted.push(mount(ShareRemove, { target: document.body, props: { onClose: vi.fn() } }));
    flushSync();
    await settle();
    vi.mocked(performance.now).mockReturnValue(7000); // past the same-gesture guard
    api.remove.mockRejectedValue({ code: "service_bad_path" });
    await press("remove-confirm");
    expect(text("remove-error")).toBe("Batonly can't start sharing from the folder it is in. If it keeps happening, copy the details for whoever helps you.");
    expect(q("remove-copy-details")).not.toBeNull();
    api.remove.mockRejectedValue({ code: "service_busy" });
    await press("remove-confirm");
    expect(text("remove-error")).toContain("Another Batonly step is running");
    expect(q("remove-copy-details")).toBeNull();
  });

  it("a restart refused with a fault whose words say to copy the details offers Copy details, and the next restart starts clean", async () => {
    api.sharing.mockResolvedValue("starting");
    api.trouble.mockResolvedValue("restart");
    api.restart.mockRejectedValue({ code: "service_bad_env" });
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), on: true } }));
    flushSync();
    await settle();
    await press("again-restart");
    expect(text("again-error")).toContain("If it keeps happening, copy the details for whoever helps you.");
    expect(q("again-copy-details")).not.toBeNull();
    // A refusal that does not say to copy them: no stale button from the one before.
    api.restart.mockRejectedValue({ code: "service_unit_changed" });
    await press("again-restart");
    expect(text("again-error")).toContain("Nothing was changed");
    expect(q("again-copy-details")).toBeNull();
  });
});
