// @vitest-environment happy-dom
//
// C108 (#1869, Dee 16 Dec): "Turn sharing on" in the main window or the tray opens the `sharing` window on "Share your
// agent" with Rust's question already up: the screen presses its own button once by itself, so the owner's presses are
// "Turn sharing on", then "Turn on". The page sends nothing about the question's text (Randy). Opened by "What your agent
// offers", nothing is pressed (its button is pressed there, once).

import { flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { OfferView, SharingView } from "../lib/api";
import { SUBSCRIPTION_WARNING_TITLE } from "../lib/subscriptionWarning";
import type { TurnedOn } from "../lib/shareStart";
import ShareStart from "./ShareStart.svelte";
import SharingWindow from "./SharingWindow.svelte";

let mounted: Record<string, unknown>[] = [];
afterEach(() => {
  for (const c of mounted) void unmount(c);
  mounted = [];
  flushSync();
  document.body.innerHTML = "";
});
async function settle() {
  for (let i = 0; i < 12; i++) {
    await Promise.resolve();
    flushSync();
  }
}
const q = (id: string) => document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const text = (id: string) => (q(id)?.textContent ?? "").replace(/\s+/g, " ").trim();
async function press(id: string) {
  const b = q(id);
  if (!b) throw new Error(`no ${id}`);
  b.click();
  await settle();
}

const TIMES = { everyMs: 10, forMs: 100 };
const never = (): Promise<OfferView> => new Promise(() => {});

async function start(turnOn: (own: boolean) => Promise<TurnedOn>, askAtOnce: boolean) {
  const calls = vi.fn(turnOn);
  const onOn = vi.fn();
  mounted.push(
    mount(ShareStart, {
      target: document.body,
      props: { onOn, askAtOnce, turnOn: calls, programs: async () => null, read: never, times: TIMES },
    }),
  );
  await settle();
  return { calls, onOn };
}

describe("Share your agent, opened by Turn sharing on", () => {
  it("presses its own button once by itself, sending nothing about the question's text", async () => {
    const { calls } = await start(async () => ({ on: true }), true);
    expect(calls).toHaveBeenCalledTimes(1);
    expect(calls.mock.calls[0]).toEqual([false]);
    expect(q("share-start-starting")).not.toBeNull();
  });

  it("opened by What your agent offers, presses nothing: the owner presses its button once", async () => {
    const { calls } = await start(async () => ({ on: true }), false);
    expect(calls).not.toHaveBeenCalled();
    await press("share-start-turn-on");
    expect(calls).toHaveBeenCalledTimes(1);
  });

  it.each(["not_confirmed", "confirm_too_fast", "dialog_open"])(
    "Cancel (%s) leaves Share your agent with its button, and nothing is pressed again by itself",
    async (code) => {
      const { calls } = await start(async () => Promise.reject({ code }), true);
      expect(calls).toHaveBeenCalledTimes(1);
      expect(q("share-start-turn-on")).not.toBeNull();
      expect(q("share-start-failed")).toBeNull();
      await settle();
      expect(calls).toHaveBeenCalledTimes(1);
      // The owner starts again there: one press, Rust's question again.
      await press("share-start-turn-on");
      expect(calls).toHaveBeenCalledTimes(2);
    },
  );

  it("a failed check shows; Check again goes straight on to the question, with no extra Continue", async () => {
    let n = 0;
    const { calls } = await start(async () => {
      n += 1;
      return n === 1 ? { on: false, check: { ok: false, checks: [{ code: "check_failed", status: "fail", params: {} }] } } : { on: true };
    }, true);
    expect(q("share-start-failed")).not.toBeNull();
    expect(q("share-start-turn-on")).toBeNull();
    await press("share-start-failed-fix");
    expect(calls).toHaveBeenCalledTimes(2);
    expect(q("share-start-starting")).not.toBeNull();
  });

  it("with a subscription sign-in the order stays: the warning, then Continue asks the second question", async () => {
    let n = 0;
    const { calls } = await start(async () => {
      n += 1;
      return n === 1 ? { on: false, own: { providers: ["anthropic_claude"] } } : { on: true };
    }, true);
    expect(document.body.textContent).toContain(SUBSCRIPTION_WARNING_TITLE);
    expect(calls.mock.calls).toEqual([[false]]);
    const cont = [...document.body.querySelectorAll("button")].find((b) => b.textContent?.trim() === "Continue");
    cont!.click();
    await settle();
    expect(calls.mock.calls).toEqual([[false]]);
    (document.body.querySelector('[data-testid="sub-warning-tick"]') as HTMLInputElement).click();
    await settle();
    cont!.click();
    await settle();
    expect(calls.mock.calls).toEqual([[false], [true]]);
  });
});

describe("the sharing window hands Rust's askNow to Share your agent", () => {
  const view = (askNow?: boolean): SharingView => ({ view: "turn_on", form: "save", runtime: "openclaw", cardLimitUsd: "0.50", ...(askNow === undefined ? {} : { askNow }) });

  it.each([
    [true, 1],
    [false, 0],
    [undefined, 0],
  ])("askNow %s presses %i time(s)", async (askNow, times) => {
    const sharingTurnOn = vi.fn(async (): Promise<TurnedOn> => ({ on: false, check: { ok: false, checks: [] } }));
    const api = await import("../lib/api");
    const spy = vi.spyOn(api.api, "sharingTurnOn").mockImplementation(sharingTurnOn);
    const progs = vi.spyOn(api.api, "sharingPrograms").mockResolvedValue(null);
    mounted.push(mount(SharingWindow, { target: document.body, props: { given: view(askNow) } }));
    await settle();
    expect(q("share-start")).not.toBeNull();
    expect(sharingTurnOn).toHaveBeenCalledTimes(times);
    spy.mockRestore();
    progs.mockRestore();
  });
});

describe("the press by itself is used once per window", () => {
  it("handed back to Share your agent from the offer screen, nothing is pressed by itself", async () => {
    const api = await import("../lib/api");
    const turnOn = vi.spyOn(api.api, "sharingTurnOn").mockResolvedValue({ on: false, check: { ok: false, checks: [] } });
    const progs = vi.spyOn(api.api, "sharingPrograms").mockResolvedValue(null);
    const view = vi.spyOn(api.api, "offerView").mockResolvedValue({
      runtime: "openclaw",
      skills: [],
      somethingElse: true,
      askEachTask: false,
      name: null,
      nameFrom: "none",
      keySaved: false,
      toolProfileRemoved: false,
      subscriptions: [],
    });
    const facts = vi.spyOn(api.api, "offerInviteFacts").mockResolvedValue({
      runtime: "openclaw",
      windows: false,
      keySaved: false,
      someoneHasAccess: false,
      holder: null,
      sharing: "off",
    });
    // As after a window opened with the question up and turned on: the offer screen, with Rust's askNow left in `shown`.
    mounted.push(
      mount(SharingWindow, {
        target: document.body,
        props: { given: { view: "offer", form: "save", runtime: "openclaw", cardLimitUsd: "0.50", askNow: true } },
      }),
    );
    await settle();
    // "Copy invite link" with sharing off turns it on first (one press, Rust's question); not on: back to "Share your agent".
    q("offer-copy-invite")!.click();
    for (let i = 0; i < 4; i++) await settle();
    expect(q("share-start")).not.toBeNull();
    expect(turnOn).toHaveBeenCalledTimes(1);
    for (let i = 0; i < 4; i++) await settle();
    // Share your agent shows its button; it pressed nothing by itself.
    expect(q("share-start-turn-on")).not.toBeNull();
    expect(turnOn).toHaveBeenCalledTimes(1);
    for (const m of [turnOn, progs, view, facts]) m.mockRestore();
  });
});
