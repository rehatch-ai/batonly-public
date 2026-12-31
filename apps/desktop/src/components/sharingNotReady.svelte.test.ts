// @vitest-environment happy-dom
//
// #1842 (Tess, Windows 11): after "Everything is ready", "Turn sharing on" closed "Is everything ready?" and opened a
// `sharing` window that stayed white. `sharing_open` now waits for the window's page to say it is ready; a window
// that does not is closed and answered `window_failed`. "Is everything ready?" (ShareAgain) then stays open and shows
// the failure box with Dee's `window_failed` words and "Try again", instead of a blank window.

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

import { api } from "../lib/api";
import { failureFor } from "../lib/failure";
import { ownDevicesApi } from "../lib/ownDevicesApi";
import { TURN_ON_IN_SHARING_WINDOW } from "../lib/shareFlow";
import { shareFlowApi } from "../lib/shareFlowApi";
import { shareSetupApi } from "../lib/shareSetupApi";
import ShareAgain from "./ShareAgain.svelte";

const flow = vi.mocked(shareFlowApi);
// What `sharing_open` answers when the window's page did not say it was ready in time.
const NOT_READY = { code: "window_failed", params: {} };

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
  const b = q(id) as HTMLButtonElement | null;
  if (!b) throw new Error(`no ${id}`);
  b.click();
  flushSync();
  await settle();
}

let mounted: Record<string, unknown>[] = [];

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
  // Turning on would set sharing up: only the `sharing` window does that, so ShareAgain opens it.
  flow.keepSharing.mockRejectedValue({ code: TURN_ON_IN_SHARING_WINDOW, params: {} });
  flow.sharing.mockResolvedValue("off");
  flow.trouble.mockResolvedValue(null);
  flow.needsRewrite.mockResolvedValue(false);
  flow.clearLeftOver.mockResolvedValue(false);
  flow.startError.mockResolvedValue(null);
  vi.spyOn(shareSetupApi, "check").mockResolvedValue({ lines: [], apiKeySeen: true } as never);
  vi.spyOn(ownDevicesApi, "read").mockResolvedValue(null);
});
afterEach(() => {
  for (const m of mounted) unmount(m);
  mounted = [];
  document.body.innerHTML = "";
  vi.restoreAllMocks();
});

describe("a sharing window that never got ready", () => {
  it("keeps 'Is everything ready?' open with the window_failed box, and Try again opens the window again", async () => {
    const open = vi.spyOn(api, "sharingOpen").mockRejectedValueOnce(NOT_READY).mockResolvedValueOnce(undefined);
    const onClose = vi.fn();
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose } }));
    flushSync();
    await settle();
    await press("again-confirm");
    // C108 (#1869): the hand-over opens "Share your agent" with Rust's question already up.
    expect(open).toHaveBeenCalledWith("turn_on_ask");
    const words = failureFor("window_failed", { fix: "try_again" });
    expect(text("again-open-failed-title")).toBe(words.title);
    expect(text("again-open-failed-cause")).toBe(
      "Batonly couldn't open the sharing window. Try again, and if it keeps happening, quit Batonly and open it again.",
    );
    expect(text("again-open-failed-fix")).toBe("Try again");
    expect(document.querySelector("dialog")?.hasAttribute("open")).toBe(true);
    // "Try again" opens it again; a window that gets ready closes the dialog and takes the box away.
    await press("again-open-failed-fix");
    expect(open).toHaveBeenCalledTimes(2);
    expect(open).toHaveBeenLastCalledWith("turn_on_ask");
    expect(q("again-open-failed")).toBeNull();
    expect(document.querySelector("dialog")?.hasAttribute("open")).toBe(false);
  });
});
