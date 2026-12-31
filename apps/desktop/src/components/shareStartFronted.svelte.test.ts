// @vitest-environment happy-dom
//
// C108 (Tess, Mac, 17 Dec; Randy's Should-fix): "Turn sharing on" in the main window while the sharing window is already
// open only brings it to the front (no ask). A failure "Share your agent" still shows may be old by then, so when Rust
// says the window was brought to the front (`sharing_view`'s `fronted`), the screen drops it and shows its button. A
// plain focus (Cmd-Tab, the return from the system question) keeps it; nothing is pressed, checked or asked by itself.

import { flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { OfferView } from "../lib/api";
import type { CheckLine } from "../lib/shareSetup";
import type { TurnedOn } from "../lib/shareStart";
import ShareStart from "./ShareStart.svelte";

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
const never = (): Promise<OfferView> => new Promise(() => {});
const focus = async () => {
  window.dispatchEvent(new Event("focus"));
  await settle();
};

const REFUSED_LINE: CheckLine = { code: "openclaw_settings_refused", status: "fail", params: { removable: "tools.profile", others: "1" } };
const REFUSED: TurnedOn = { on: false, check: { ok: false, checks: [REFUSED_LINE] } };

/** `fronted`: what Rust says on the next read (true once, as Rust takes it). */
async function start(answers: TurnedOn[], fronted = { next: false }) {
  const turnOn = vi.fn(async (): Promise<TurnedOn> => answers.shift() ?? { on: true });
  const wasFronted = vi.fn(async () => {
    const f = fronted.next;
    fronted.next = false;
    return f;
  });
  mounted.push(
    mount(ShareStart, {
      target: document.body,
      props: { onOn: vi.fn(), turnOn, wasFronted, programs: async () => null, read: never, times: { everyMs: 10, forMs: 100 } },
    }),
  );
  await settle();
  return { turnOn, wasFronted };
}

async function pressAndFail(turnOn: ReturnType<typeof vi.fn>) {
  q("share-start-turn-on")!.click();
  await settle();
  expect(q("share-start-failed")).not.toBeNull();
  expect(turnOn).toHaveBeenCalledTimes(1);
}

describe("Share your agent and an old failure", () => {
  it("a plain focus (Cmd-Tab away and back) keeps the failure", async () => {
    const { turnOn } = await start([REFUSED]);
    await pressAndFail(turnOn);
    await focus();
    expect(q("share-start-failed")).not.toBeNull();
    expect(q("share-start-show-settings")).not.toBeNull();
  });

  it("a failure from a press survives the focus coming back after the system question", async () => {
    const { turnOn } = await start([REFUSED]);
    await pressAndFail(turnOn);
    // The system question (parented to the main window) took the focus; it comes back to this window.
    await focus();
    await focus();
    expect(q("share-start-failed")).not.toBeNull();
    expect(turnOn).toHaveBeenCalledTimes(1);
  });

  it("brought to the front by the main window's Turn sharing on, it drops the failure and shows its button", async () => {
    const fronted = { next: false };
    const { turnOn } = await start([REFUSED], fronted);
    await pressAndFail(turnOn);
    fronted.next = true;
    await focus();
    expect(q("share-start-failed")).toBeNull();
    expect(q("share-start-show-settings")).toBeNull();
    expect(q("share-start-turn-on")).not.toBeNull();
    // Nothing pressed, checked or asked by itself; the owner's one press checks again.
    expect(turnOn).toHaveBeenCalledTimes(1);
    q("share-start-turn-on")!.click();
    await settle();
    expect(turnOn).toHaveBeenCalledTimes(2);
  });

  it("a mark set while nothing was shown is used up by that focus: a later failure survives a plain focus", async () => {
    const fronted = { next: false };
    const { turnOn, wasFronted } = await start([REFUSED], fronted);
    // Brought to the front with no failure shown: the focus reads (and so takes) Rust's mark, and changes nothing.
    fronted.next = true;
    await focus();
    expect(wasFronted).toHaveBeenCalledTimes(1);
    expect(fronted.next).toBe(false);
    expect(q("share-start-turn-on")).not.toBeNull();
    // Then a press fails, and a plain focus comes: the new failure stays.
    await pressAndFail(turnOn);
    await focus();
    expect(q("share-start-failed")).not.toBeNull();
  });

  it("a subscription warning showing: it stays, the mark is used up, and a later failure survives a plain focus", async () => {
    const fronted = { next: false };
    const { turnOn, wasFronted } = await start([{ on: false, own: { providers: ["anthropic_claude"] } }, REFUSED], fronted);
    q("share-start-turn-on")!.click();
    await settle();
    const cont = () => [...document.body.querySelectorAll("button")].find((b) => b.textContent?.trim() === "Continue");
    expect(cont()).toBeDefined();
    fronted.next = true;
    await focus();
    expect(wasFronted).toHaveBeenCalledTimes(1);
    expect(fronted.next).toBe(false);
    expect(cont()).toBeDefined();
    // Continue: tick first, then the second press fails; a plain focus keeps that failure.
    (document.body.querySelector('[data-testid="sub-warning-tick"]') as HTMLInputElement).click();
    await settle();
    cont()!.click();
    await settle();
    expect(turnOn).toHaveBeenCalledTimes(2);
    expect(q("share-start-failed")).not.toBeNull();
    await focus();
    expect(q("share-start-failed")).not.toBeNull();
  });

  it("busy (a press under way): the mark is used up, and the failure that press brings survives a plain focus", async () => {
    const fronted = { next: false };
    let answer: (v: TurnedOn) => void = () => {};
    const turnOn = vi.fn(() => new Promise<TurnedOn>((r) => (answer = r)));
    const wasFronted = vi.fn(async () => {
      const f = fronted.next;
      fronted.next = false;
      return f;
    });
    mounted.push(
      mount(ShareStart, {
        target: document.body,
        props: { onOn: vi.fn(), turnOn, wasFronted, programs: async () => null, read: never, times: { everyMs: 10, forMs: 100 } },
      }),
    );
    await settle();
    q("share-start-turn-on")!.click();
    await settle();
    expect(turnOn).toHaveBeenCalledTimes(1);
    fronted.next = true;
    await focus();
    expect(wasFronted).toHaveBeenCalledTimes(1);
    expect(fronted.next).toBe(false);
    answer(REFUSED);
    await settle();
    expect(q("share-start-failed")).not.toBeNull();
    await focus();
    expect(q("share-start-failed")).not.toBeNull();
    expect(turnOn).toHaveBeenCalledTimes(1);
  });
});
