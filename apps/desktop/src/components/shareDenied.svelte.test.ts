// @vitest-environment happy-dom
//
// C106 (Petra, #1853, Should; Tess, Mac, 17 Dec): after a denied keychain prompt the connector log says
// `key_store_canceled`, the main window shows Dee's words for it, and the Share window stayed on "Sharing is starting…"
// and then "Sharing is taking a while". Both screens (`ShareStart`, `ShareAgain`) now say Dee's words as soon as the
// connector says it, stop waiting, and their button presses "Turn sharing on" again.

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
import { failureFor, startErrorCode, startFailure } from "../lib/failure";
import type { OfferView } from "../lib/api";
import ShareAgain from "./ShareAgain.svelte";
import ShareStart from "./ShareStart.svelte";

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
async function settle(ms = 0) {
  for (let i = 0; i < 5; i++) {
    await Promise.resolve();
    await new Promise((r) => setTimeout(r, ms));
    flushSync();
  }
}
const clean = (s: string | null | undefined) => s?.replace(/\s+/g, " ").trim() ?? "";
const q = (id: string) => document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const btn = (id: string) => q(id) as HTMLButtonElement;
const text = (id: string) => clean(q(id)?.textContent);
/** Waits (in real time, at most about two seconds) until `ok` holds. */
async function until(ok: () => boolean) {
  for (let i = 0; i < 200 && !ok(); i++) await settle(2);
}
const heading = () => clean(document.body.querySelector("h2")?.textContent);
async function press(id: string) {
  btn(id).click();
  flushSync();
  await settle();
}

let mounted: Record<string, unknown>[] = [];

beforeEach(() => {
  polyfillDialog();
  vi.clearAllMocks();
  api.keepSharing.mockResolvedValue(undefined);
  // clearAllMocks keeps implementations and queued answers: these are read by many screens, so start them clean.
  api.sharing.mockReset().mockResolvedValue("on");
  api.trouble.mockReset().mockResolvedValue(null);
  api.paired.mockReset();
  api.restart.mockReset();
  api.startError.mockReset().mockResolvedValue(null);
  api.devices.mockResolvedValue([{ id: "old", name: "Ann" }]);
  api.clearLeftOver.mockResolvedValue(false);
});
afterEach(() => {
  for (const c of mounted) void unmount(c);
  mounted = [];
  flushSync();
  document.body.innerHTML = "";
});


// Dee's sentence, word for word (PR 1917's `failure.ts`).
const TITLE = "Sharing couldn't start";
const CAUSE =
  "Batonly couldn't open its keys, because your Mac was told not to let it use the keychain. Press “Turn sharing on” again. When your Mac asks about batonly and the keychain, type your Mac password and press “Always Allow”.";
const DENIED = failureFor("key_store_canceled");

const aWhile = () => vi.fn(async (): Promise<OfferView> => {
  throw new Error("no connector yet");
});
const turnOnOk = () => vi.fn(async (): Promise<{ on: true }> => ({ on: true }));

describe("a denied keychain prompt in the Share window", () => {
  it("the words are Dee's exact sentence, with the button Turn sharing on", () => {
    expect(DENIED.title).toBe(TITLE);
    expect(DENIED.cause).toBe(CAUSE);
    expect(DENIED.fix.label).toBe("Turn sharing on");
    expect(DENIED.cause).not.toBe(startFailure(null).cause);
  });

  it("the code the start-error command gives reaches the screen as the denied code", () => {
    // `connector_start_error` answers `{code: "key_store_canceled"}` (start_error.rs, PR 1917); the screens read it
    // through `startErrorCode`. The log line's own mapping to that code is Rust's, tested there.
    expect(startErrorCode({ code: "key_store_canceled" })).toBe("key_store_canceled");
  });

  describe("Share your agent", () => {
    it("says them at once (not after the wait), stops reading, and its button turns sharing on again", async () => {
      const read = aWhile();
      const turnOn = turnOnOk();
      mounted.push(
        mount(ShareStart, {
          target: document.body,
          props: { onOn: vi.fn(), turnOn, programs: async () => null, read, startError: async () => "key_store_canceled", times: { everyMs: 5, forMs: 5000 }, recheckMs: 10 },
        }),
      );
      flushSync();
      await settle();
      await press("share-start-turn-on");
      await until(() => q("share-start-failed-title") !== null);
      expect(text("share-start-failed-title")).toBe(TITLE);
      expect(text("share-start-failed-cause")).toBe(CAUSE);
      expect(q("share-start-starting")).toBeNull();
      expect(document.body.textContent).not.toContain("taking a while");
      const reads = read.mock.calls.length;
      await settle(40);
      expect(read.mock.calls.length).toBe(reads);
      expect(text("share-start-failed-fix")).toBe("Turn sharing on");
      await press("share-start-failed-fix");
      expect(turnOn).toHaveBeenCalledTimes(2);
    });

    it("the window coming to the front again (the system question closing) keeps the denied words", async () => {
      const wasFronted = vi.fn(async () => true);
      mounted.push(
        mount(ShareStart, {
          target: document.body,
          props: { onOn: vi.fn(), turnOn: turnOnOk(), programs: async () => null, read: aWhile(), startError: async () => "key_store_canceled", wasFronted, times: { everyMs: 5, forMs: 5000 }, recheckMs: 10 },
        }),
      );
      flushSync();
      await settle();
      await press("share-start-turn-on");
      await until(() => q("share-start-failed-title") !== null);
      window.dispatchEvent(new Event("focus"));
      await settle(20);
      expect(wasFronted).toHaveBeenCalled();
      expect(text("share-start-failed-cause")).toBe(CAUSE);
    });

    it("a denial the connector says only after the wait ran out is said too", async () => {
      const read = aWhile();
      let said: string | null = null;
      mounted.push(
        mount(ShareStart, {
          target: document.body,
          props: { onOn: vi.fn(), turnOn: turnOnOk(), programs: async () => null, read, startError: async () => said, times: { everyMs: 5, forMs: 40 }, recheckMs: 10 },
        }),
      );
      flushSync();
      await settle();
      await press("share-start-turn-on");
      await until(() => text("share-start-failed-title") === startFailure(null).title);
      expect(text("share-start-failed-cause")).toBe(startFailure(null).cause);
      said = "key_store_canceled";
      await until(() => text("share-start-failed-title") === TITLE);
      expect(text("share-start-failed-cause")).toBe(CAUSE);
    });

    it("closing stops the reads (the wait and the reading after it)", async () => {
      const read = aWhile();
      const startError = vi.fn(async () => null);
      const c = mount(ShareStart, {
        target: document.body,
        props: { onOn: vi.fn(), turnOn: turnOnOk(), programs: async () => null, read, startError, times: { everyMs: 5, forMs: 40 }, recheckMs: 10 },
      });
      flushSync();
      await settle();
      await press("share-start-turn-on");
      await until(() => text("share-start-failed-title") === startFailure(null).title);
      void unmount(c);
      flushSync();
      const reads = read.mock.calls.length;
      const asks = startError.mock.calls.length;
      await settle(60);
      expect(read.mock.calls.length).toBe(reads);
      expect(startError.mock.calls.length).toBe(asks);
    });
  });

  describe("Turn sharing on", () => {
    const mountAgain = (props: Record<string, unknown> = {}) => {
      const c = mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), on: true, recheckMs: 10, watchTimes: { everyMs: 5, forMs: 5000 }, ...props } });
      mounted.push(c);
      flushSync();
      return c;
    };
    beforeEach(() => {
      api.paired.mockResolvedValue({ count: 1, names: ["Mia"], others: false });
    });

    it("says them at once and stops waiting and re-reading", async () => {
      api.sharing.mockResolvedValue("starting");
      api.startError.mockResolvedValue("key_store_canceled");
      mountAgain();
      await until(() => text("again-denied-cause") === CAUSE);
      expect(text("again-denied-title")).toBe(TITLE);
      expect(text("again-denied-cause")).toBe(CAUSE);
      expect(document.body.textContent).not.toContain("taking a while");
      expect(q("again-starting")).toBeNull();
      const reads = api.sharing.mock.calls.length;
      await settle(60);
      expect(api.sharing.mock.calls.length).toBe(reads);
    });

    it("opened on while sharing starts, a read of off with the denial: the denied words win over the 'stopped' screen", async () => {
      // The first look says starting (so the screen watches); the watch's reads then say off.
      api.sharing.mockReset().mockResolvedValueOnce("starting").mockResolvedValue("off");
      api.startError.mockResolvedValue("key_store_canceled");
      mountAgain({ on: true });
      await until(() => q("again-denied-cause") !== null);
      expect(text("again-denied-cause")).toBe(CAUSE);
      expect(q("again-off")).toBeNull();
      expect(q("again-check")).toBeNull();
    });

    it("a denial the connector says only after the wait ran out is said, and the re-reading stops", async () => {
      api.sharing.mockResolvedValue("starting");
      let said: string | null = null;
      api.startError.mockImplementation(async () => said);
      mountAgain({ watchTimes: { everyMs: 5, forMs: 40 } });
      await until(() => text("again-failure-cause") === startFailure(null).cause);
      said = "key_store_canceled";
      await until(() => q("again-denied-cause") !== null);
      expect(text("again-denied-cause")).toBe(CAUSE);
      expect(q("again-failure")).toBeNull();
      const reads = api.sharing.mock.calls.length;
      await settle(60);
      expect(api.sharing.mock.calls.length).toBe(reads);
    });

    it("its button presses Turn sharing on again (keepSharing(true)), not Check again", async () => {
      api.sharing.mockResolvedValue("starting");
      api.startError.mockResolvedValue("key_store_canceled");
      mountAgain();
      await until(() => q("again-denied-turn-on") !== null);
      expect(text("again-denied-turn-on")).toBe("Turn sharing on");
      expect(api.keepSharing).not.toHaveBeenCalled();
      api.startError.mockResolvedValue(null);
      await press("again-denied-turn-on");
      expect(api.keepSharing).toHaveBeenCalledWith(true);
      // The words are gone while it starts again.
      expect(q("again-denied-cause")).toBeNull();
    });

    it("closing stops the pending reads", async () => {
      api.sharing.mockResolvedValue("starting");
      api.startError.mockResolvedValue(null);
      const c = mountAgain({ watchTimes: { everyMs: 5, forMs: 40 } });
      await until(() => text("again-failure-cause") === startFailure(null).cause);
      void unmount(c);
      flushSync();
      const reads = api.sharing.mock.calls.length;
      const asks = api.startError.mock.calls.length;
      await settle(60);
      expect(api.sharing.mock.calls.length).toBe(reads);
      expect(api.startError.mock.calls.length).toBe(asks);
    });
  });
});
