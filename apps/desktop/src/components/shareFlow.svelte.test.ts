// @vitest-environment happy-dom
//
// Guided setup screens 4 to 6 and the entry button (#1184), with the adapter
// (lib/shareFlowApi) replaced.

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
// A plain copy of lib/ownDevices, so a test can spy on `needsConfirmation`. ShareAgain shows the subscription warning
// (Sam's choice B); its own tests are `shareAgainSubscription.svelte.test.ts`.
vi.mock("../lib/ownDevices", async (importOriginal) => {
  const real = await importOriginal<typeof import("../lib/ownDevices")>();
  return { ...real };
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
import { STARTING_WATCH_LINE } from "../lib/shareFlow";
import { startFailure } from "../lib/failure";
import ShareRemove from "./ShareRemove.svelte";
import ShareAgain from "./ShareAgain.svelte";
import { checkLines, shareSetupApi } from "../lib/shareSetupApi";
import { checkWords } from "../lib/checkWords";
import type { ShareCheck } from "../lib/api";
import { ownDevicesApi } from "../lib/ownDevicesApi";
import * as ownDevices from "../lib/ownDevices";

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

describe("the removal screen (G25)", () => {
  // Each look at the clock is a second later: a press here is never the opening gesture.
  beforeEach(() => {
    let t = 0;
    vi.spyOn(performance, "now").mockImplementation(() => (t += 1000));
  });
  afterEach(() => {
    vi.mocked(performance.now).mockRestore();
  });
  it.each([["an unknown state", () => api.sharing.mockResolvedValue("unknown")], ["a failed read", () => api.sharing.mockRejectedValue({ code: "x" })]])(
    "after a removal, %s is said as not checked (G14A4-4)",
    async (_, set) => {
      api.remove.mockResolvedValue({ dataDir: null });
      set();
      mounted.push(mount(ShareRemove, { target: document.body, props: { onClose: vi.fn() } }));
      flushSync();
      await settle();
      await press("remove-confirm");
      expect(text("remove-unchecked")).toContain("can't check");
      expect(document.body.querySelector("h2")?.textContent).toBe("The file that starts sharing is removed");
      expect(q("remove-still-on")).toBeNull();
    },
  );
  it("a press right after the screen opens removes nothing (G14A4-1)", async () => {
    vi.mocked(performance.now).mockReturnValue(5000);
    mounted.push(mount(ShareRemove, { target: document.body, props: { onClose: vi.fn() } }));
    flushSync();
    await settle();
    await press("remove-confirm");
    expect(api.remove).not.toHaveBeenCalled();
    vi.mocked(performance.now).mockReturnValue(5599);
    await press("remove-confirm");
    expect(api.remove).not.toHaveBeenCalled();
    vi.mocked(performance.now).mockReturnValue(5600);
    api.remove.mockResolvedValue({ dataDir: null });
    await press("remove-confirm");
    expect(api.remove).toHaveBeenCalledTimes(1);
  });
  async function openRemove() {
    const onClose = vi.fn();
    mounted.push(mount(ShareRemove, { target: document.body, props: { onClose } }));
    flushSync();
    await settle();
    return { onClose };
  }
  beforeEach(() => {
    api.sharing.mockResolvedValue("off");
  });
  it("says what is removed and what stays before it asks, and removes nothing by opening", async () => {
    const ua = vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)");
    await openRemove();
    ua.mockRestore();
    expect(text("remove-what")).toContain("the file that starts it when you log in is removed");
    expect(text("remove-what")).toContain("removed with it");
    expect(text("remove-kept")).toContain("who you paired with");
    expect(text("remove-kept")).toContain("model key file if you saved one in Batonly");
    expect(text("remove-kept")).toContain("Nothing in that folder is deleted");
    // C52 (Dee, 15 Dec): the way back is the switch's "Turn sharing on" (#1275).
    expect(text("remove-again")).toBe("To share again, turn sharing on. Batonly sets it up again.");
    expect(text("remove-trash")).toContain("within about a minute");
    expect(api.remove).not.toHaveBeenCalled();
  });
  it("puts the first focus on Cancel, not on the removal button", async () => {
    await openRemove();
    expect(document.activeElement).toBe(btn("remove-cancel"));
  });
  it("Cancel removes nothing", async () => {
    const { onClose } = await openRemove();
    await press("remove-cancel");
    expect(api.remove).not.toHaveBeenCalled();
    expect(onClose).toHaveBeenCalled();
  });
  it("removes, then says where the folder is (home as ~), with no login name", async () => {
    api.remove.mockResolvedValue({ dataDir: "/Users/someone/Library/Application Support/batonly" });
    await openRemove();
    await press("remove-confirm");
    expect(api.remove).toHaveBeenCalledTimes(1);
    expect(text("remove-done")).toBe("The file that starts sharing when you log in is removed from this computer.");
    expect(text("remove-path")).toBe("~/Library/Application Support/batonly");
    expect(document.body.querySelector("h2")?.textContent).toBe("Sharing is removed");
    expect(document.body.textContent).not.toContain("someone");
    expect(q("remove-still-on")).toBeNull();
  });
  it("on Windows the heading names the sign-in task when the state is not known to be off (G28d-N5)", async () => {
    const ua = vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (Windows NT 10.0; Win64; x64)");
    api.remove.mockResolvedValue({ dataDir: null });
    api.sharing.mockResolvedValue("unknown");
    await openRemove();
    await press("remove-confirm");
    expect(document.body.querySelector("h2")?.textContent).toBe("Batonly's sign-in task is removed");
    ua.mockRestore();
  });
  it("says so when sharing still runs after the removal (a connector started by hand)", async () => {
    api.remove.mockResolvedValue({ dataDir: null });
    api.sharing.mockResolvedValue("on");
    await openRemove();
    await press("remove-confirm");
    expect(text("remove-still-on")).toContain("still looks to be running");
    expect(document.body.querySelector("h2")?.textContent).toBe("The file that starts sharing is removed");
    expect(q("remove-path")).toBeNull();
    expect(q("remove-done-kept")).toBeNull();
  });
  it("a second press while removing does nothing more, and Escape is held", async () => {
    let finish: (v: { dataDir: string | null }) => void = () => {};
    api.remove.mockReturnValue(new Promise((r) => (finish = r)));
    await openRemove();
    btn("remove-confirm").click();
    flushSync();
    btn("remove-confirm").click();
    flushSync();
    expect(api.remove).toHaveBeenCalledTimes(1);
    expect(btn("remove-confirm").disabled).toBe(true);
    const esc = new Event("cancel", { cancelable: true });
    document.body.querySelector("dialog")!.dispatchEvent(esc);
    expect(esc.defaultPrevented).toBe(true);
    finish({ dataDir: null });
    await settle();
    expect(q("remove-done")).not.toBeNull();
    const esc2 = new Event("cancel", { cancelable: true });
    document.body.querySelector("dialog")!.dispatchEvent(esc2);
    expect(esc2.defaultPrevented).toBe(false);
  });
  it("a file Batonly did not write is not called removed, and its path is not shown", async () => {
    api.remove.mockRejectedValue({ code: "service_unit_foreign", params: { path: "/Users/me/x" } });
    await openRemove();
    await press("remove-confirm");
    expect(q("remove-done")).toBeNull();
    expect(text("remove-error")).toContain("did not write");
    expect(text("remove-error")).toContain("changed nothing");
    expect(text("remove-error")).not.toContain("terminal");
    expect(document.body.textContent).not.toContain("/Users/me");
    expect(btn("remove-confirm").disabled).toBe(false);
  });
  it.each([
    ["service_unit_other_data_dir", "another Batonly folder"],
    ["service_busy", "Another Batonly step is running"],
    ["service_unsupported_os", "isn't available on this computer yet"],
    ["no_connector", "can't tell which sharing setup"],
    ["data_dir_ambiguous", "can't tell which sharing setup"],
    ["service_call_timeout", "then try again; removing twice is safe"],
  ])("%s has its own words", async (code, words) => {
    api.remove.mockRejectedValue({ code, params: { waited_s: 60 } });
    await openRemove();
    await press("remove-confirm");
    expect(text("remove-error")).toContain(words);
    expect(q("remove-done")).toBeNull();
  });
  it("an unknown failure shows none of the backend's text", async () => {
    api.remove.mockRejectedValue(new Error("boom /Users/me"));
    await openRemove();
    await press("remove-confirm");
    expect(text("remove-error")).toBe("Batonly couldn't remove sharing and can't tell why. If it keeps happening, copy the details for whoever helps you.");
    expect(q("remove-copy-details")).not.toBeNull();
    expect(text("remove-confirm")).toBe("Try again");
    expect(document.body.textContent).not.toContain("boom");
  });
});

describe("set sharing up again (G27)", () => {
  async function openAgain(onPairNew?: () => void, watchTimes?: { everyMs: number; forMs: number }, more: { on?: boolean; platform?: "mac" | "windows"; atCheck?: boolean } = {}) {
    const onClose = vi.fn();
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose, onPairNew, ...(watchTimes ? { watchTimes } : {}), ...more } }));
    flushSync();
    await settle();
    return { onClose };
  }
  beforeEach(() => {
    api.paired.mockResolvedValue({ count: 0, names: [], others: false });
    vi.spyOn(shareSetupApi, "check").mockResolvedValue([]);
    vi.spyOn(ownDevicesApi, "read").mockResolvedValue(null);
  });
  afterEach(() => {
    vi.restoreAllMocks();
  });
  // G14A1-2
  it.each([
    [true, 1],
    [false, 0],
  ])("under Sharing is on, a left-over link still held (%s) is said", async (held, shown) => {
    api.clearLeftOver.mockResolvedValue(held);
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), on: true } }));
    flushSync();
    await settle();
    expect(api.clearLeftOver).toHaveBeenCalledTimes(1);
    expect(document.querySelectorAll('[data-testid="left-over"]').length).toBe(shown);
    if (held) {
      expect(text("left-over")).toContain("can't reach this computer");
      api.clearLeftOver.mockResolvedValue(false);
      await press("left-over-end");
      expect(q("left-over")).toBeNull();
    }
  });
  it("asks first, claims no history, and does nothing by opening", async () => {
    await openAgain();
    expect(text("again-what")).not.toMatch(/before/);
    expect(text("again-keeps")).toContain("no pairing and reads or copies no key");
    expect(api.keepSharing).not.toHaveBeenCalled();
  });
  it("quotes a name that reads like the own-device mark (G14A4-8)", async () => {
    api.sharing.mockResolvedValue("on");
    api.paired.mockResolvedValue({ count: 2, names: ["Phone (your own device)", "Mia"], others: false });
    await openAgain();
    await press("again-confirm");
    expect(text("again-names")).toContain("“Phone (your own device)”");
    expect(text("again-names")).not.toContain("“Mia”");
  });
  // G14A4-3: the way back asks for what a closed setup left out.
  it("a missing model key opens the key screen before anything is turned on", async () => {
    vi.spyOn(shareSetupApi, "check").mockResolvedValue([{ check: "model_key", status: "fail", code: "model_key_not_set" }] as never);
    await openAgain();
    await press("again-confirm");
    expect(q("share-key")).not.toBeNull();
    expect(api.keepSharing).not.toHaveBeenCalled();
  });
  it("'Not now' on the key screen still shows the subscription warning (G28c-S2)", async () => {
    // A lone missing key: since #1472 the only failing line that keeps the key screen's way on.
    vi.spyOn(shareSetupApi, "check").mockResolvedValue([{ check: "model_key", status: "fail", code: "model_key_not_set" }] as never);
    vi.spyOn(ownDevices, "needsConfirmation").mockReturnValue(true);
    await openAgain();
    await press("again-confirm");
    await press("share-key-later");
    expect(q("sub-warning")).not.toBeNull();
    expect(api.keepSharing).not.toHaveBeenCalled();
  });
  it("a subscription sign-in not yet answered shows the warning first, and an unsaved answer is said", async () => {
    vi.spyOn(shareSetupApi, "check").mockResolvedValue([]);
    vi.spyOn(ownDevices, "needsConfirmation").mockReturnValue(true);
    vi.spyOn(ownDevicesApi, "confirm").mockRejectedValue(new Error("no"));
    await openAgain();
    await press("again-confirm");
    expect(q("sub-warning")).not.toBeNull();
    expect(api.keepSharing).not.toHaveBeenCalled();
    await press("sub-warning-continue");
    expect(q("own-not-saved")).not.toBeNull();
    expect(api.keepSharing).not.toHaveBeenCalled();
    await press("own-go-on");
    expect(api.keepSharing).toHaveBeenCalledWith(true);
  });
  it("a check still running is not 'no lines': nothing is turned on (G28d-S1)", async () => {
    // Nothing is replaced but the check: without the fix its rejection reads as "no lines" and keepSharing is sent.
    vi.spyOn(shareSetupApi, "check").mockRejectedValue({ code: "share_check_busy" });
    await openAgain();
    await press("again-confirm");
    expect(api.keepSharing).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain("still checking");
    // A later press, once the check has ended, goes the ordinary road.
    vi.spyOn(shareSetupApi, "check").mockResolvedValue([{ code: "subscription_login_warning", status: "warn", params: { provider: "anthropic" } }] as never);
    await press("again-confirm");
    expect(q("sub-warning")).not.toBeNull();
  });
  it("a check that ran out of time has its own line and turns nothing on (G28e-S1)", async () => {
    vi.spyOn(shareSetupApi, "check").mockRejectedValue({ code: "share_check_timeout" });
    await openAgain();
    await press("again-confirm");
    expect(api.keepSharing).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain("did not finish in time");
    expect(document.body.textContent).not.toContain("Wait a moment");
  });
  it("any other failure of the check stops the turn-on, as on the first turn-on (C44 part 3b; was G28e-N2)", async () => {
    vi.spyOn(shareSetupApi, "check").mockRejectedValue({ code: "internal" });
    await openAgain();
    await press("again-confirm");
    expect(q("again-check-failure")).not.toBeNull();
    expect(api.keepSharing).not.toHaveBeenCalled();
  });
  it("opened at the check, a check that can't run stops: Continue stays off and nothing is turned on (#1490, C44 part 3b)", async () => {
    vi.spyOn(shareSetupApi, "check").mockRejectedValue({ code: "internal" });
    await openAgain(undefined, undefined, { atCheck: true });
    expect(q("again-check-failure")).not.toBeNull();
    expect(btn("again-continue").disabled).toBe(true);
    expect(api.keepSharing).not.toHaveBeenCalled();
  });
  // #1472, #1490: Needs fixing stays on its check, with the reason and "Check again"; nothing is turned on.
  const onCheck = () => q("again-check-again") !== null && clean(document.getElementById("again-title")?.textContent) === "Is everything ready?";
  const reasons = () => [...document.body.querySelectorAll('[data-testid="share-check-failure-cause"]')].map((e) => clean(e.textContent));
  // The check through the real adapter: share_check's own answer, mapped by checkLines.
  const checked = (answer: ShareCheck) => vi.spyOn(shareSetupApi, "check").mockResolvedValue(checkLines(answer));
  const REFUSED = { check: "OpenClaw release", status: "fail", code: "runtime_release", params: { runtime: "openclaw", version: "2026.11.3", status: "unreviewed_refused" } } as const;
  it("a check that ends in Needs fixing is not a set-up: its check stays on screen, with why, and nothing is turned on", async () => {
    checked({ ok: false, checks: [REFUSED] });
    await openAgain();
    await press("again-confirm");
    expect(onCheck()).toBe(true);
    expect(reasons()).toEqual([checkWords("runtime_release", REFUSED.params)]);
    expect(btn("again-continue").disabled).toBe(true);
    expect(api.keepSharing).not.toHaveBeenCalled();
  });
  it("a clean check, or one with only a warning, still goes straight on (#1472)", async () => {
    for (const answer of [
      { ok: true, checks: [{ check: "Relay", status: "pass" }] },
      { ok: true, checks: [{ ...REFUSED, status: "warn", params: { ...REFUSED.params, status: "unreviewed_allowed" } }] },
    ] as ShareCheck[]) {
      for (const m of mounted) void unmount(m);
      mounted = [];
      document.body.innerHTML = "";
      api.keepSharing.mockClear();
      checked(answer);
      await openAgain();
      await press("again-confirm");
      expect(onCheck()).toBe(false);
      expect(api.keepSharing).toHaveBeenCalledWith(true);
    }
  });
  it("a missing key plus another failing line stays on the check: no key screen's Not now turns it on (#1472)", async () => {
    checked({ ok: false, checks: [{ check: "Hermes model key", status: "warn", code: "model_key_not_set" }, { ...REFUSED, params: { ...REFUSED.params, runtime: "hermes" } }] });
    await openAgain();
    await press("again-confirm");
    expect(onCheck()).toBe(true);
    expect(q("share-key-later")).toBeNull();
    // "Add the key", then "Not now": back to the check, still nothing turned on.
    await press("share-add-key");
    await press("share-key-later");
    expect(onCheck()).toBe(true);
    expect(api.keepSharing).not.toHaveBeenCalled();
  });
  it("an unusable key file alone needs fixing too; only a missing key keeps the key screen (#1472)", async () => {
    checked({ ok: false, checks: [{ check: "Hermes model key", status: "fail", code: "model_key_file_unusable" }] });
    await openAgain();
    await press("again-confirm");
    expect(onCheck()).toBe(true);
    expect(q("share-key-later")).toBeNull();
    expect(api.keepSharing).not.toHaveBeenCalled();
  });
  it("a missing key as the only failing line keeps the key screen and its Not now (#1472)", async () => {
    checked({ ok: false, checks: [{ check: "Hermes model key", status: "warn", code: "model_key_not_set" }] });
    await openAgain();
    await press("again-confirm");
    expect(q("share-key-later")).not.toBeNull();
    expect(onCheck()).toBe(false);
  });
  // #1490: "Share an agent from this computer" for a setup that exists opens at its check.
  it("opened at the check, it checks at once and says why it needs fixing; nothing is created or turned on", async () => {
    // OpenClaw not signed in: a failing check with no code of its own, as share_check answers it.
    checked({ ok: false, checks: [{ check: "Relay", status: "pass" }, { check: "OpenClaw config", status: "fail" }] });
    await openAgain(undefined, undefined, { atCheck: true });
    expect(shareSetupApi.check).toHaveBeenCalledTimes(1);
    expect(onCheck()).toBe(true);
    expect(q("again-confirm")).toBeNull();
    expect(text("share-check-failure-title")).toContain("Sharing can't start yet");
    expect(reasons()).toEqual([checkWords("check_failed")]);
    expect(btn("again-continue").disabled).toBe(true);
    expect(api.keepSharing).not.toHaveBeenCalled();
  });
  it("Check again that passes continues as Turn sharing on does: the subscription warning, then on (#1490)", async () => {
    checked({ ok: false, checks: [REFUSED] });
    await openAgain(undefined, undefined, { atCheck: true });
    expect(btn("again-continue").disabled).toBe(true);
    checked({ ok: true, checks: [{ check: "Relay", status: "pass" }, { check: "Subscription", status: "warn", code: "subscription_login_warning", params: { provider: "anthropic" } }] });
    await press("again-check-again");
    // Once on opening, once for Check again.
    expect(shareSetupApi.check).toHaveBeenCalledTimes(2);
    expect(reasons()).toEqual([]);
    expect(text("share-check-result")).toBe("Everything is ready.");
    // A passing check turns nothing on by itself.
    expect(api.keepSharing).not.toHaveBeenCalled();
    await press("again-continue");
    // The same next step as "Turn sharing on": a subscription sign-in not yet confirmed is asked first.
    expect(q("sub-warning")).not.toBeNull();
    expect(api.keepSharing).not.toHaveBeenCalled();
    vi.spyOn(ownDevicesApi, "confirm").mockResolvedValue({} as never);
    await press("sub-warning-continue");
    expect(api.keepSharing).toHaveBeenCalledWith(true);
  });
  it.each([
    ["codex", "0.180.0"],
    ["claude-code", "2.1.358"],
  ])("after Turn sharing off then on, a boxed check for %s answers and enables Turn sharing on; only a real failure disables it", async (_agent, version) => {
    const passAnswer: ShareCheck = {
      ok: true,
      checks: [
        { check: "Connector", status: "pass" },
        { check: "Box setup", status: "pass", code: "runtime_release", params: { runtime: "boxed", version, status: "reviewed" } },
      ],
    };
    checked(passAnswer);
    await openAgain(undefined, undefined, { atCheck: true });
    expect(shareSetupApi.check).toHaveBeenCalledTimes(1);
    expect(onCheck()).toBe(true);
    expect(q("share-check-empty")).toBeNull();
    expect(text("share-check-result")).toBe("Everything is ready.");
    expect(btn("again-continue").disabled).toBe(false);
    expect(api.keepSharing).not.toHaveBeenCalled();
    // A real failure disables Turn sharing on; Check again after it answers enables it again.
    checked({ ok: false, checks: [{ check: "Box setup", status: "fail" }] });
    await press("again-check-again");
    expect(shareSetupApi.check).toHaveBeenCalledTimes(2);
    expect(btn("again-continue").disabled).toBe(true);
    checked(passAnswer);
    await press("again-check-again");
    expect(shareSetupApi.check).toHaveBeenCalledTimes(3);
    expect(q("share-check-empty")).toBeNull();
    expect(text("share-check-result")).toBe("Everything is ready.");
    expect(btn("again-continue").disabled).toBe(false);
  });
  it("opened at the check, a check still running says to press Check again (#1490)", async () => {
    vi.spyOn(shareSetupApi, "check").mockRejectedValue({ code: "share_check_busy" });
    await openAgain(undefined, undefined, { atCheck: true });
    expect(onCheck()).toBe(true);
    expect(text("again-error")).toContain("press “Check again” again");
    expect(api.keepSharing).not.toHaveBeenCalled();
  });
  it("'Not now' on the key screen keeps the check's lines for the subscription warning (G28d-N4)", async () => {
    vi.spyOn(shareSetupApi, "check").mockResolvedValue([
      { code: "model_key_not_set", status: "fail", params: {} },
      { code: "subscription_login_warning", status: "warn", params: { provider: "anthropic" } },
    ] as never);
    await openAgain();
    await press("again-confirm");
    await press("share-key-later");
    expect(q("sub-warning")).not.toBeNull();
    expect(api.keepSharing).not.toHaveBeenCalled();
  });
  it("a failed save, then the key road, shows the subscription warning again (G28d-N1)", async () => {
    vi.spyOn(shareSetupApi, "check").mockResolvedValue([
      { code: "model_key_not_set", status: "fail", params: {} },
      { code: "subscription_login_warning", status: "warn", params: { provider: "anthropic" } },
    ] as never);
    vi.spyOn(ownDevicesApi, "confirm").mockRejectedValue({ code: "x" });
    await openAgain();
    await press("again-confirm");
    await press("share-key-later");
    await press("sub-warning-continue");
    expect(q("own-go-on")).not.toBeNull();
    // Continue without saving: the turn-on is refused for want of the key, and the key screen opens again.
    api.keepSharing.mockRejectedValueOnce({ code: "service_bad_env", params: { problem: "model_key_needed" } });
    await press("own-go-on");
    await press("again-add-key");
    await press("share-key-later");
    // This second visit comes from "Not now", not from a new check: the warning again, and no unsaved note.
    expect(q("sub-warning")).not.toBeNull();
    expect(q("own-go-on")).toBeNull();
  });
  it("'Use an API key instead' leaves a note with words that fit this screen (G28c-N4)", async () => {
    vi.spyOn(ownDevices, "needsConfirmation").mockReturnValue(true);
    await openAgain();
    await press("again-confirm");
    await press("sub-warning-use-key");
    expect(text("again-note")).toContain("Turn sharing on");
    expect(text("again-note")).not.toContain("run the check again");
    expect(q("again-error")).toBeNull();
  });
  it("an older look held at its trouble read cannot put a restart under 'Sharing is on' (G28c-N9, G28d-N2)", async () => {
    let first: (v: "restart") => void = () => {};
    api.sharing.mockResolvedValueOnce("off");
    api.trouble.mockReturnValueOnce(new Promise((r) => (first = r as never)));
    api.sharing.mockResolvedValue("on");
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), on: true } }));
    flushSync();
    await settle();
    await press("again-check");
    first("restart");
    await settle();
    expect(document.body.textContent).not.toContain("Restart");
  });
  it("Cancel works during the check, and nothing is turned on afterwards (G28c-N2)", async () => {
    let done: (v: never[]) => void = () => {};
    vi.spyOn(shareSetupApi, "check").mockReturnValue(new Promise((r) => (done = r as never)));
    const { onClose } = await openAgain();
    await press("again-confirm");
    expect(text("again-working")).toBe("Checking…");
    await press("again-cancel");
    expect(onClose).toHaveBeenCalled();
    done([]);
    await settle();
    expect(api.keepSharing).not.toHaveBeenCalled();
  });
  it("model_key_needed is said truly, with a way to the key screen", async () => {
    vi.spyOn(shareSetupApi, "check").mockResolvedValue([]);
    api.keepSharing.mockRejectedValue({ code: "service_bad_env", params: { problem: "model_key_needed" } });
    await openAgain();
    await press("again-confirm");
    expect(text("again-error")).toContain("model key has not been saved in Batonly");
    await press("again-add-key");
    expect(q("share-key")).not.toBeNull();
  });
  it("says before it asks that a changed service is written again (#1276 S2)", async () => {
    api.needsRewrite.mockResolvedValue(true);
    await openAgain();
    expect(text("again-rewrite")).toContain("writes it again");
    expect(api.keepSharing).not.toHaveBeenCalled();
  });
  // #1300 F4-S2: the screen's one `platform` decides every sentence, the rewrite one too.
  it.each([
    ["windows", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)", "Its sign-in task"],
    ["mac", "Mozilla/5.0 (Windows NT 10.0; Win64; x64)", "The file that starts sharing"],
  ] as const)("words the rewrite for platform %s whatever the browser says", async (platform, userAgent, start) => {
    const ua = vi.spyOn(navigator, "userAgent", "get").mockReturnValue(userAgent);
    api.needsRewrite.mockResolvedValue(true);
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), platform } }));
    flushSync();
    await settle();
    expect(text("again-rewrite").startsWith(start)).toBe(true);
    ua.mockRestore();
  });
  it("says where access is ended, and nothing about rewriting an unchanged service", async () => {
    api.needsRewrite.mockResolvedValue(false);
    await openAgain();
    expect(q("again-rewrite")).toBeNull();
    expect(text("again-end-how")).toContain("See who has access");
  });
  // G28R-N2: the sharing view's own states.
  it.each([
    ["starting", null, "again-starting"],
    ["off", null, "again-off"],
    ["unknown", null, "again-starting"],
    ["off", "unknown", "again-unknown"],
    ["starting", "restart", "again-restart"],
  ] as const)("the sharing view with sharing %s and trouble %s", async (sharing, trouble, shown) => {
    api.sharing.mockResolvedValue(sharing);
    api.trouble.mockResolvedValue(trouble);
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), on: true } }));
    flushSync();
    await settle();
    expect(q(shown)).not.toBeNull();
    expect(q("again-confirm")).toBeNull();
    expect(api.keepSharing).not.toHaveBeenCalled();
  });
  it.each(["service_unit_changed", "service_unit_unsafe", "service_not_installed"])("a restart refused with %s says what is wrong and what to do (G28b-S1)", async (code) => {
    api.sharing.mockResolvedValue("starting");
    api.trouble.mockResolvedValue("restart");
    api.restart.mockRejectedValue({ code });
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), on: true } }));
    flushSync();
    await settle();
    await press("again-restart");
    expect(text("again-error")).toContain("Nothing was changed");
    expect(text("again-error")).toContain('“My agent”');
    expect(text("again-error")).not.toContain("may have been written");
  });
  it("the sharing view says 'state unknown' when the read fails", async () => {
    api.sharing.mockRejectedValue({ code: "x" });
    api.trouble.mockRejectedValue({ code: "x" });
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), on: true } }));
    flushSync();
    await settle();
    expect(q("again-unknown")).not.toBeNull();
    expect(q("again-starting")).toBeNull();
  });
  it("puts the first focus on Cancel", async () => {
    await openAgain();
    expect(document.activeElement).toBe(btn("again-cancel"));
  });
  it("turns sharing on through Keep sharing only, no invite, then says who is paired", async () => {
    api.keepSharing.mockResolvedValue(undefined);
    api.sharing.mockResolvedValue("on");
    api.paired.mockResolvedValue({ count: 2, names: ["Mia", "Jo"], others: false });
    await openAgain();
    await press("again-confirm");
    expect(api.keepSharing).toHaveBeenCalledWith(true);
    expect(api.keepSharing).toHaveBeenCalledTimes(1);
    expect(text("again-done")).toBe("Sharing is on.");
    expect(text("again-names")).toContain("Mia");
    expect(text("again-names")).toContain("Jo");
  });
  it("a folder nobody is paired in says so and offers a new pairing (the never-installed case)", async () => {
    api.keepSharing.mockResolvedValue(undefined);
    api.sharing.mockResolvedValue("on");
    const onPairNew = vi.fn();
    await openAgain(onPairNew);
    await press("again-confirm");
    expect(text("again-nobody")).toContain("Nobody is paired");
    expect(document.body.textContent).not.toContain("paired before");
    await press("again-pair");
    expect(onPairNew).toHaveBeenCalledTimes(1);
  });
  it("a device marked as own is listed, and unread files are said, never 'nobody'", async () => {
    api.keepSharing.mockResolvedValue(undefined);
    api.sharing.mockResolvedValue("on");
    api.paired.mockResolvedValue({ count: 1, names: ["My laptop"], others: true });
    await openAgain();
    await press("again-confirm");
    expect(text("again-names")).toContain("My laptop");
    expect(text("again-notread")).toContain("could not read");
    expect(q("again-nobody")).toBeNull();
  });
  it("an empty list with unread files is not 'nobody is paired'", async () => {
    api.keepSharing.mockResolvedValue(undefined);
    api.sharing.mockResolvedValue("on");
    api.paired.mockResolvedValue({ count: 0, names: [], others: true });
    await openAgain();
    await press("again-confirm");
    expect(q("again-nobody")).toBeNull();
    expect(text("again-unlisted")).toContain("can't list");
  });
  it("a list that can't be read is said, and the pairing button waits for the answer", async () => {
    api.keepSharing.mockResolvedValue(undefined);
    api.sharing.mockResolvedValue("on");
    api.paired.mockRejectedValue({ code: "x" });
    await openAgain(vi.fn());
    await press("again-confirm");
    expect(text("again-unlisted")).toContain("can't list");
  });
  it("#1473: the same on the turn-on-again screen", async () => {
    api.sharing.mockResolvedValue("starting");
    api.startError.mockResolvedValue("openclaw_config_missing");
    await openAgain(undefined, { everyMs: 5, forMs: 0 });
    await press("again-confirm");
    await until(() => text("again-failure-cause") === startFailure("openclaw_config_missing").cause);
    expect(text("again-failure-cause")).toBe( startFailure("openclaw_config_missing").cause);
    api.startError.mockResolvedValue(null);
    await press("again-check");
    await until(() => text("again-failure-cause") === startFailure(null).cause);
    expect(text("again-failure-cause")).toBe( startFailure(null).cause);
  });
  it("does not say it is on until the status says so; once it stops watching, off is not confirmed and unreadable can't tell", async () => {
    api.keepSharing.mockResolvedValue(undefined);
    api.sharing.mockResolvedValueOnce("starting").mockResolvedValueOnce("off").mockRejectedValueOnce(new Error("x")).mockResolvedValue("on");
    // No time to watch: only the reads the presses make.
    await openAgain(undefined, { everyMs: 5, forMs: 0 });
    await press("again-confirm");
    // A starting read with no time to watch: not confirmed either (exactly that line, not any line with "starting").
    expect(heading()).toBe("Almost there");
    expect(text("again-failure-cause")).toBe( startFailure(null).cause);
    // Off after the (empty) watch: not confirmed, never "not running".
    await press("again-check");
    expect(text("again-failure-cause")).toBe( startFailure(null).cause);
    // Unreadable: can't tell.
    await press("again-check");
    expect(text("again-starting")).toContain("can't tell yet");
    await press("again-check");
    expect(q("again-done")).not.toBeNull();
  });
  it("a refusal says so in our words, shows no path, and can be tried again", async () => {
    api.keepSharing.mockRejectedValue({ code: "service_bad_env", params: { path: "/Users/me/x" } });
    await openAgain();
    await press("again-confirm");
    expect(text("again-error")).toContain("Nothing was changed");
    expect(document.body.textContent).not.toContain("/Users/me");
    expect(q("again-done")).toBeNull();
    expect(btn("again-confirm").disabled).toBe(false);
  });
  it("No in the system dialog is not an error to ask for help about", async () => {
    api.keepSharing.mockRejectedValue({ code: "not_confirmed" });
    await openAgain();
    await press("again-confirm");
    expect(text("again-error")).toBe("You chose not to. Nothing was changed.");
  });
  // #1321: the Windows sign-in task can take a minute to start the connector (Hermes warms up first).
  it("after Turn on it reads again by itself, says starting while off, and reaches Sharing is on with no press", async () => {
    api.keepSharing.mockResolvedValue(undefined);
    api.sharing.mockResolvedValue("off");
    api.trouble.mockResolvedValue(null);
    await openAgain(undefined, { everyMs: 20, forMs: 5_000 }, { platform: "windows" });
    await press("again-confirm");
    expect(clean(document.body.querySelector("h2")?.textContent)).toBe("Almost there");
    expect(text("again-starting")).toBe(STARTING_WATCH_LINE);
    expect(text("again-starting")).not.toContain("not running yet");
    expect(q("again-check")).not.toBeNull();
    await settle(30);
    expect(api.sharing.mock.calls.length).toBeGreaterThan(1);
    expect(text("again-starting")).toBe(STARTING_WATCH_LINE);
    api.sharing.mockResolvedValue("on");
    await until(() => q("again-done") !== null);
    expect(q("again-done")).not.toBeNull();
    expect(document.activeElement).toBe(btn("again-close"));
    // Once on, it stops reading.
    const reads = api.sharing.mock.calls.length;
    await settle(20);
    expect(api.sharing.mock.calls.length).toBe(reads);
  });
  it("stops reading after its bound and then says it could not confirm; Check again watches again", async () => {
    api.keepSharing.mockResolvedValue(undefined);
    api.sharing.mockResolvedValue("off");
    api.trouble.mockResolvedValue(null);
    await openAgain(undefined, { everyMs: 5, forMs: 40 }, { platform: "windows" });
    await press("again-confirm");
    await until(() => text("again-failure-cause") === startFailure(null).cause);
    expect(text("again-failure-cause")).toBe( startFailure(null).cause);
    expect(text("again-failure")).not.toMatch(/not running|is off|service/);
    expect(q("again-off")).toBeNull();
    const reads = api.sharing.mock.calls.length;
    // At most one read per 5 ms over 40 ms, and the first right after the press.
    expect(reads).toBeLessThanOrEqual(10);
    await settle(20);
    expect(api.sharing.mock.calls.length).toBe(reads);
    api.sharing.mockResolvedValue("on");
    await press("again-check");
    expect(q("again-done")).not.toBeNull();
  });
  it("taken away while watching (no close event): no read after", async () => {
    api.keepSharing.mockResolvedValue(undefined);
    api.sharing.mockResolvedValue("off");
    const c = mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), watchTimes: { everyMs: 5, forMs: 5_000 } } });
    flushSync();
    await settle();
    await press("again-confirm");
    expect(text("again-starting")).toBe(STARTING_WATCH_LINE);
    void unmount(c);
    flushSync();
    const reads = api.sharing.mock.calls.length;
    await settle(20);
    expect(api.sharing.mock.calls.length).toBe(reads);
  });
  it("on the sharing view after Restart sharing, an off read at the bound is not said as off", async () => {
    api.trouble.mockResolvedValueOnce("restart").mockResolvedValue(null);
    api.sharing.mockResolvedValueOnce("starting").mockResolvedValue("off");
    api.restart.mockResolvedValue(undefined);
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), on: true, watchTimes: { everyMs: 5, forMs: 40 } } }));
    flushSync();
    await settle();
    await press("again-restart");
    await until(() => text("again-failure-cause") === startFailure(null).cause);
    expect(text("again-failure-cause")).toBe( startFailure(null).cause);
    expect(q("again-off")).toBeNull();
  });
  // #1393: Batonly moved to the Trash while this stays open: the service stops, and the screen must not keep saying on.
  it("opened while sharing runs, it reads again, and says off when the service has stopped", async () => {
    api.trouble.mockResolvedValue(null);
    api.sharing.mockResolvedValue("on");
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), on: true, recheckMs: 10 } }));
    flushSync();
    await settle();
    expect(q("again-done")).not.toBeNull();
    // Still on: it keeps reading, one at a time.
    await settle(20);
    expect(api.sharing.mock.calls.length).toBeGreaterThan(1);
    api.sharing.mockResolvedValue("off");
    await until(() => q("again-off") !== null);
    expect(q("again-done")).toBeNull();
    expect(text("again-off")).toContain('“My agent”');
    // Off: no more reads by itself.
    const reads = api.sharing.mock.calls.length;
    await settle(30);
    expect(api.sharing.mock.calls.length).toBe(reads);
  });
  const mountOn = (more: Record<string, unknown> = {}) => {
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), on: true, recheckMs: 10, ...more } }));
    flushSync();
  };
  it("a rejected re-read keeps 'Sharing is on', says it can't tell, and keeps reading until the service is off", async () => {
    api.trouble.mockResolvedValue(null);
    api.sharing.mockResolvedValue("on");
    mountOn();
    await settle();
    api.sharing.mockRejectedValue(new Error("busy"));
    await until(() => q("again-cant-tell") !== null);
    expect(q("again-done")).not.toBeNull();
    const reads = api.sharing.mock.calls.length;
    await settle(30);
    expect(api.sharing.mock.calls.length).toBeGreaterThan(reads);
    api.sharing.mockResolvedValue("on");
    await until(() => q("again-cant-tell") === null);
    api.sharing.mockRejectedValue(new Error("busy"));
    await until(() => q("again-cant-tell") !== null);
    api.sharing.mockResolvedValue("off");
    await until(() => q("again-off") !== null);
    expect(q("again-done")).toBeNull();
  });
  it("an off answer is kept when the read after it fails", async () => {
    api.sharing.mockResolvedValue("on");
    mountOn();
    await settle();
    api.sharing.mockReset();
    api.sharing.mockResolvedValueOnce("off").mockRejectedValue(new Error("busy"));
    api.trouble.mockRejectedValue(new Error("busy"));
    await until(() => q("again-off") !== null);
    await settle(40);
    expect(q("again-off")).not.toBeNull();
    expect(q("again-cant-tell")).toBeNull();
    expect(q("again-unknown")).toBeNull();
    expect(api.sharing.mock.calls.length).toBe(1);
  });
  it("a re-read that never answers is given up on, said as can't tell, and reading goes on", async () => {
    api.trouble.mockResolvedValue(null);
    api.sharing.mockResolvedValue("on");
    mountOn();
    await settle();
    api.sharing.mockReturnValue(new Promise(() => {}));
    await until(() => q("again-cant-tell") !== null);
    expect(q("again-done")).not.toBeNull();
    api.sharing.mockResolvedValue("off");
    await until(() => q("again-off") !== null);
  });
  it("reads one at a time, and stops reading when the screen goes away", async () => {
    api.trouble.mockResolvedValue(null);
    let running = 0;
    let most = 0;
    api.sharing.mockImplementation(async () => {
      running++;
      most = Math.max(most, running);
      await new Promise((r) => setTimeout(r, 15));
      running--;
      return "on";
    });
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), on: true, recheckMs: 25 } }));
    flushSync();
    await settle(30);
    expect(api.sharing.mock.calls.length).toBeGreaterThan(2);
    expect(most).toBe(1);
    void unmount(mounted.pop()!);
    flushSync();
    await settle(40);
    const reads = api.sharing.mock.calls.length;
    await settle(80);
    expect(api.sharing.mock.calls.length).toBe(reads);
  });
  it("reached by turning sharing on (not the sharing view), it also says off when the service stops", async () => {
    api.trouble.mockResolvedValue(null);
    api.sharing.mockResolvedValue("off");
    api.keepSharing.mockResolvedValue(undefined);
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), recheckMs: 10, watchTimes: { everyMs: 5, forMs: 5_000 } } }));
    flushSync();
    await settle();
    api.sharing.mockResolvedValue("on");
    api.paired.mockResolvedValue({ count: 1, names: ["Mia"], others: false });
    await press("again-confirm");
    await until(() => q("again-done") !== null);
    api.sharing.mockResolvedValue("off");
    await until(() => q("again-off") !== null);
    expect(q("again-done")).toBeNull();
    const reads = api.sharing.mock.calls.length;
    await settle(30);
    expect(api.sharing.mock.calls.length).toBe(reads);
  });
  it("opened while sharing runs and finding it off says off, and does not watch", async () => {
    api.trouble.mockResolvedValue(null);
    api.sharing.mockResolvedValue("off");
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), on: true, watchTimes: { everyMs: 5, forMs: 5_000 } } }));
    flushSync();
    await settle();
    expect(text("again-off")).toContain('“My agent”');
    const reads = api.sharing.mock.calls.length;
    await settle(20);
    expect(api.sharing.mock.calls.length).toBe(reads);
  });
  it("opened while starting, then off: says off, not starting, and stops reading", async () => {
    api.sharing.mockResolvedValueOnce("starting").mockResolvedValue("off");
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), on: true, watchTimes: { everyMs: 5, forMs: 5_000 } } }));
    flushSync();
    await settle();
    await until(() => q("again-off") !== null);
    expect(text("again-off")).toContain('“My agent”');
    const reads = api.sharing.mock.calls.length;
    await settle(20);
    expect(api.sharing.mock.calls.length).toBe(reads);
    // Nothing here turned it on: Check again reads once and says off again.
    await press("again-check");
    expect(q("again-off")).not.toBeNull();
    await settle(20);
    expect(api.sharing.mock.calls.length).toBe(reads + 1);
  });
  it("opened while sharing is starting watches until it is on", async () => {
    api.trouble.mockResolvedValue(null);
    api.sharing.mockResolvedValue("starting");
    mounted.push(mount(ShareAgain, { target: document.body, props: { onClose: vi.fn(), on: true, watchTimes: { everyMs: 20, forMs: 5_000 } } }));
    flushSync();
    await settle();
    expect(text("again-starting")).toBe(STARTING_WATCH_LINE);
    api.sharing.mockResolvedValue("on");
    await until(() => q("again-done") !== null);
    expect(q("again-done")).not.toBeNull();
  });
  it("closing the screen stops the watch", async () => {
    api.keepSharing.mockResolvedValue(undefined);
    api.trouble.mockResolvedValue(null);
    api.sharing.mockResolvedValue("off");
    await openAgain(undefined, { everyMs: 5, forMs: 5_000 });
    await press("again-confirm");
    await press("again-close");
    const reads = api.sharing.mock.calls.length;
    await settle(20);
    expect(api.sharing.mock.calls.length).toBe(reads);
  });
  it("a second press while working does nothing more, Escape is held, and the status is announced", async () => {
    let finish: () => void = () => {};
    api.keepSharing.mockReturnValue(new Promise<void>((r) => (finish = r)));
    api.sharing.mockResolvedValue("on");
    await openAgain();
    btn("again-confirm").click();
    flushSync();
    btn("again-confirm").click();
    // The check runs first (G14A4-3), then the one turn-on.
    await settle();
    expect(api.keepSharing).toHaveBeenCalledTimes(1);
    expect(q("again-working")?.getAttribute("role")).toBe("status");
    expect(text("again-working")).toBe("Turning on…");
    const esc = new Event("cancel", { cancelable: true });
    document.body.querySelector("dialog")!.dispatchEvent(esc);
    expect(esc.defaultPrevented).toBe(true);
    finish();
    await settle();
    expect(q("again-done")).not.toBeNull();
    expect(document.activeElement).toBe(btn("again-close"));
  });
  it("Cancel changes nothing", async () => {
    const { onClose } = await openAgain();
    await press("again-cancel");
    expect(api.keepSharing).not.toHaveBeenCalled();
    expect(onClose).toHaveBeenCalled();
  });
});
