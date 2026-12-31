// @vitest-environment happy-dom
//
// C55 (#1456), the part for "Turn sharing on" and "Copy invite link": each real component is mounted with what the
// app's web view lacks taken away (no `crypto.randomUUID`, not a secure context, no `navigator.clipboard`), and the
// button is pressed. It must still do its work, or take its fallback, and throw nothing. The real api adapters are
// replaced only at the edge (the calls that go to the app's own code); the components and their handlers are real.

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
vi.mock("../lib/api", async (importOriginal) => {
  const real = await importOriginal<typeof import("../lib/api")>();
  return {
    ...real,
    api: {
      ...real.api,
      offerInviteFacts: vi.fn(),
      offerInviteCopy: vi.fn(),
      offerInviteStop: vi.fn(),
      copyText: vi.fn(),
      sharingTurnOn: vi.fn(),
      sharingSeeWhy: vi.fn(),
    },
  };
});

import { api } from "../lib/api";
import { COPY_FAILED, COPY_INVITE, COPIED } from "../lib/offer";
import { shareFlowApi } from "../lib/shareFlowApi";
import { shareSetupApi } from "../lib/shareSetupApi";
import { ownDevicesApi } from "../lib/ownDevicesApi";
import type { ApprovalsState } from "../lib/types";
import ApprovalsDialog from "./ApprovalsDialog.svelte";
import OfferCopy from "./OfferCopy.svelte";
import ShareAgain from "./ShareAgain.svelte";

const flow = vi.mocked(shareFlowApi);
const LINK = "https://batonly.ai/pair#secret-part";

let mounted: Record<string, unknown>[] = [];
const seen: unknown[] = [];
const onError = (e: ErrorEvent) => seen.push(e.error ?? e.message);
const onRejection = (e: PromiseRejectionEvent) => seen.push(e.reason);

/** The web view of the Mac app: no `randomUUID`, no secure context, no clipboard. */
function takeAway() {
  vi.stubGlobal("crypto", { getRandomValues: globalThis.crypto?.getRandomValues?.bind(globalThis.crypto) });
  Object.defineProperty(window, "isSecureContext", { value: false, configurable: true });
  Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true });
}

async function settle() {
  for (let i = 0; i < 8; i++) {
    await Promise.resolve();
    await new Promise((r) => setTimeout(r, 0));
    flushSync();
  }
}
const q = (id: string) => document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const text = (id: string) => (q(id)?.textContent ?? "").replace(/\s+/g, " ").trim();
async function press(id: string) {
  (q(id) as HTMLButtonElement).click();
  flushSync();
  await settle();
}

beforeEach(() => {
  window.addEventListener("error", onError);
  window.addEventListener("unhandledrejection", onRejection);
  const proto = HTMLDialogElement.prototype;
  proto.showModal = function (this: HTMLDialogElement) {
    this.setAttribute("open", "");
  };
  proto.close = function (this: HTMLDialogElement) {
    this.removeAttribute("open");
    this.dispatchEvent(new Event("close"));
  };
  vi.clearAllMocks();
  vi.mocked(api.copyText).mockResolvedValue(undefined);
  vi.mocked(api.offerInviteStop).mockResolvedValue(undefined);
  takeAway();
});
afterEach(() => {
  for (const c of mounted) void unmount(c);
  mounted = [];
  flushSync();
  document.body.innerHTML = "";
  window.removeEventListener("error", onError);
  window.removeEventListener("unhandledrejection", onRejection);
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  delete (navigator as { clipboard?: unknown }).clipboard;
  Reflect.deleteProperty(window, "isSecureContext");
  expect(seen).toEqual([]);
  seen.length = 0;
});

describe("the web view lacks randomUUID, a secure context and the clipboard", () => {
  it("the setup is what it says", () => {
    expect(typeof crypto.randomUUID).toBe("undefined");
    expect(window.isSecureContext).toBe(false);
    expect(navigator.clipboard).toBeUndefined();
  });

  it("Turn sharing on (ShareAgain) still turns sharing on", async () => {
    flow.keepSharing.mockResolvedValue(undefined);
    flow.sharing.mockResolvedValue("off");
    flow.trouble.mockResolvedValue(null);
    flow.needsRewrite.mockResolvedValue(false);
    flow.clearLeftOver.mockResolvedValue(false);
    flow.startError.mockResolvedValue(null);
    vi.spyOn(shareSetupApi, "check").mockResolvedValue({ lines: [], apiKeySeen: true } as never);
    vi.spyOn(ownDevicesApi, "read").mockResolvedValue(null);
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn() } }));
    flushSync();
    await settle();
    await press("again-confirm");
    expect(flow.keepSharing).toHaveBeenCalledWith(true);
    expect(q("again-error")).toBeNull();
  });

  it("Turn sharing on (Approvals) still hands over to the app's way of turning sharing on", async () => {
    vi.useFakeTimers();
    const onTurnOn = vi.fn();
    const item = {
      task_id: "t1", requester_name: "Leo", requester_id: "DEVICEAAAAAAAAAAAAAAAAAAAAAA111111", agent_id: "research", skill_id: "send-email",
      kind: "task_start", message_id: "m-t1", parts: [{ type: "text", from: "requester", text: "Notes", hidden: 0, unusual: 0 }], hidden: 0,
      unusual: 0, many_unusual: false, collapsed: [], files: 0, ready: true, unseen: [], deadline: null, view: "view-t1",
    };
    const info = { available: true, running: false, problem: null, items: [item] } as unknown as ApprovalsState;
    mounted.push(mount(ApprovalsDialog, { target: document.body, props: { info, onClose: vi.fn(), onRefresh: vi.fn(), onTurnOn } }));
    flushSync();
    vi.advanceTimersByTime(1_500);
    for (let i = 0; i < 10; i++) {
      await Promise.resolve();
      flushSync();
    }
    (q("turn-on") as HTMLButtonElement).click();
    flushSync();
    expect(onTurnOn).toHaveBeenCalledTimes(1);
  });

  it("Copy invite link makes the link and copies it through the native helper when there is no clipboard", async () => {
    vi.mocked(api.offerInviteFacts).mockResolvedValue({ runtime: "openclaw", windows: false, keySaved: true, someoneHasAccess: false, holder: null, sharing: "on" });
    vi.mocked(api.offerInviteCopy).mockResolvedValue({ link: LINK });
    vi.mocked(api.copyText).mockResolvedValue(undefined);
    mounted.push(mount(OfferCopy, { target: document.body, props: { onKeyBox: vi.fn(), onLent: vi.fn(), onNeedsTurnOn: vi.fn() } }));
    flushSync();
    expect(text("offer-copy-invite")).toBe(COPY_INVITE);
    await press("offer-copy-invite");
    expect(api.offerInviteCopy).toHaveBeenCalledTimes(1);
    expect(api.copyText).toHaveBeenCalledExactlyOnceWith(LINK);
    expect(api.offerInviteStop).not.toHaveBeenCalled();
    expect(text("offer-copy-invite")).toBe(COPIED);
    expect(q("offer-copy-line")).toBeNull();
    expect(document.body.textContent).not.toContain("secret-part");
  });

  it("Copy invite link with no clipboard and a native refusal says nothing was copied, stops the link and keeps it off screen", async () => {
    vi.mocked(api.offerInviteFacts).mockResolvedValue({ runtime: "openclaw", windows: false, keySaved: true, someoneHasAccess: false, holder: null, sharing: "on" });
    vi.mocked(api.offerInviteCopy).mockResolvedValue({ link: LINK });
    vi.mocked(api.copyText).mockRejectedValue({ code: "copy_failed" });
    mounted.push(mount(OfferCopy, { target: document.body, props: { onKeyBox: vi.fn(), onLent: vi.fn(), onNeedsTurnOn: vi.fn() } }));
    flushSync();
    await press("offer-copy-invite");
    expect(api.copyText).toHaveBeenCalledExactlyOnceWith(LINK);
    expect(api.offerInviteStop).toHaveBeenCalledExactlyOnceWith(LINK);
    expect(text("offer-copy-line")).toBe(COPY_FAILED);
    expect(q("offer-copy-link-open")).toBeNull();
    expect(text("offer-copy-invite")).not.toBe(COPIED);
    expect(document.body.textContent).not.toContain("secret-part");
  });

  it("Copy invite link whose link also fails to stop says a link is still open and offers End that link", async () => {
    vi.mocked(api.offerInviteFacts).mockResolvedValue({ runtime: "openclaw", windows: false, keySaved: true, someoneHasAccess: false, holder: null, sharing: "on" });
    vi.mocked(api.offerInviteCopy).mockResolvedValue({ link: LINK });
    vi.mocked(api.copyText).mockRejectedValue({ code: "copy_failed" });
    vi.mocked(api.offerInviteStop).mockRejectedValue({ code: "command_failed" });
    mounted.push(mount(OfferCopy, { target: document.body, props: { onKeyBox: vi.fn(), onLent: vi.fn(), onNeedsTurnOn: vi.fn() } }));
    flushSync();
    await press("offer-copy-invite");
    expect(text("offer-copy-line")).toBe(COPY_FAILED);
    expect(text("offer-copy-link-open")).toContain("is still open");
    expect(text("offer-copy-end-link")).toBe("End that link");
    expect(document.body.textContent).not.toContain("secret-part");
  });

  it("Copy invite link on the Mac goes through the native helper even when a web clipboard exists", async () => {
    const writeText = vi.fn(async (_t: string) => {});
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    const ua = vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15");
    vi.mocked(api.offerInviteFacts).mockResolvedValue({ runtime: "openclaw", windows: false, keySaved: true, someoneHasAccess: false, holder: null, sharing: "on" });
    vi.mocked(api.offerInviteCopy).mockResolvedValue({ link: LINK });
    vi.mocked(api.copyText).mockResolvedValue(undefined);
    mounted.push(mount(OfferCopy, { target: document.body, props: { onKeyBox: vi.fn(), onLent: vi.fn(), onNeedsTurnOn: vi.fn() } }));
    flushSync();
    await press("offer-copy-invite");
    expect(api.copyText).toHaveBeenCalledExactlyOnceWith(LINK);
    expect(writeText).not.toHaveBeenCalled();
    expect(text("offer-copy-invite")).toBe(COPIED);
    ua.mockRestore();
  });

  it("Copy invite link copies when the clipboard is there, still with no randomUUID and no secure context", async () => {
    const writeText = vi.fn(async (_t: string) => {});
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    vi.mocked(api.offerInviteFacts).mockResolvedValue({ runtime: "openclaw", windows: false, keySaved: true, someoneHasAccess: false, holder: null, sharing: "on" });
    vi.mocked(api.offerInviteCopy).mockResolvedValue({ link: LINK });
    mounted.push(mount(OfferCopy, { target: document.body, props: { onKeyBox: vi.fn(), onLent: vi.fn(), onNeedsTurnOn: vi.fn() } }));
    flushSync();
    await press("offer-copy-invite");
    expect(writeText).toHaveBeenCalledWith(LINK);
    expect(text("offer-copy-invite")).toBe(COPIED);
  });
});
