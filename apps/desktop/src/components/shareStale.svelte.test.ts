// @vitest-environment happy-dom
//
// C106 (Petra, #1853, Should; Tess, Windows, merge-train/235, 17 Dec): the Share window stayed on "Sharing is taking
// a while" after the connector was up. After the wait ends, it keeps checking and turns to "Sharing is on" by itself:
// the "Turn sharing on" screen (`ShareAgain`) and the `sharing` window's "Share your agent" (`ShareStart`).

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
import { startFailure } from "../lib/failure";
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

describe("the Turn sharing on screen after its wait ran out", () => {
  it("keeps checking and turns to Sharing is on by itself once the connector is up", async () => {
    api.sharing.mockResolvedValue("starting");
    api.paired.mockResolvedValue({ count: 1, names: ["Mia"], others: false });
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), on: true, recheckMs: 10, watchTimes: { everyMs: 5, forMs: 40 } } }));
    flushSync();
    await until(() => text("again-failure-cause") === startFailure(null).cause);
    expect(text("again-failure-cause")).toBe(startFailure(null).cause);
    expect(q("again-done")).toBeNull();
    // Still starting: it keeps reading, and says nothing new.
    const reads = api.sharing.mock.calls.length;
    await settle(30);
    expect(api.sharing.mock.calls.length).toBeGreaterThan(reads);
    expect(text("again-failure-cause")).toBe(startFailure(null).cause);
    // The connector is up: on, with no press, and the timed-out words go.
    api.sharing.mockResolvedValue("on");
    await until(() => q("again-done") !== null);
    expect(q("again-done")).not.toBeNull();
    expect(text("again-failure-cause")).toBe("");
  });

  it("stops checking when the screen closes", async () => {
    api.sharing.mockResolvedValue("starting");
    const c = mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), on: true, recheckMs: 10, watchTimes: { everyMs: 5, forMs: 40 } } });
    flushSync();
    await until(() => text("again-failure-cause") === startFailure(null).cause);
    void unmount(c);
    flushSync();
    const reads = api.sharing.mock.calls.length;
    await settle(30);
    expect(api.sharing.mock.calls.length).toBe(reads);
  });
});

describe("Share your agent after its wait ran out", () => {
  it("keeps checking and goes on to the offer screen once the connector is up", async () => {
    let up = false;
    const read = vi.fn(async () => {
      if (!up) throw { code: "connector_unreachable" };
      return {} as OfferView;
    });
    const onOn = vi.fn();
    mounted.push(
      mount(ShareStart, {
        target: document.body,
        props: { onOn, turnOn: async () => ({ on: true }), programs: async () => null, read, times: { everyMs: 5, forMs: 40 }, recheckMs: 10 },
      }),
    );
    flushSync();
    await settle();
    await press("share-start-turn-on");
    await until(() => text("share-start-failed-title") === "Sharing is taking a while");
    expect(onOn).not.toHaveBeenCalled();
    const reads = read.mock.calls.length;
    await settle(30);
    expect(read.mock.calls.length).toBeGreaterThan(reads);
    up = true;
    await until(() => onOn.mock.calls.length > 0);
    expect(onOn).toHaveBeenCalledTimes(1);
    expect(q("share-start-failed")).toBeNull();
  });
});

// Randy's review of 1916: the timed-out words and the re-read end only with an on that the screen itself reads.
describe("the Turn sharing on screen's re-read after its wait (review)", () => {
  it("a re-read of on whose own look answers otherwise keeps the timed-out words", async () => {
    api.sharing.mockResolvedValue("starting");
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), on: true, recheckMs: 10, watchTimes: { everyMs: 5, forMs: 40 } } }));
    flushSync();
    await until(() => text("again-failure-cause") === startFailure(null).cause);
    // The re-read says on once; the screen's own look then says starting again.
    api.sharing.mockResolvedValueOnce("on").mockResolvedValue("starting");
    await settle(40);
    expect(q("again-done")).toBeNull();
    expect(text("again-failure-cause")).toBe(startFailure(null).cause);
  });

  it("a wait whose last read answers on after the bound leaves no timed-out state: off later is said, and reading stops", async () => {
    let state: "starting" | "on" | "off" = "starting";
    api.sharing.mockImplementation(() => new Promise((r) => setTimeout(() => r(state), 60)));
    api.paired.mockResolvedValue({ count: 1, names: ["Mia"], others: false });
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), on: true, recheckMs: 10, watchTimes: { everyMs: 5, forMs: 40 } } }));
    flushSync();
    // The first look (60 ms) says starting and the watch begins; its read in flight when the bound fires (40 ms into
    // the watch) answers on.
    setTimeout(() => (state = "on"), 80);
    await until(() => q("again-done") !== null);
    expect(q("again-done")).not.toBeNull();
    expect(text("again-failure-cause")).toBe("");
    // From here reads answer at once (the on screen's re-read is bounded by `recheckMs`).
    api.sharing.mockImplementation(async () => state);
    state = "off";
    await until(() => q("again-off") !== null);
    expect(q("again-off")).not.toBeNull();
    const reads = api.sharing.mock.calls.length;
    await settle(80);
    expect(api.sharing.mock.calls.length).toBe(reads);
  });
});
