// @vitest-environment happy-dom
//
// C44 part 2: "Copy invite link", with Dee's lines of 16 Dec. A press decides with C17's `atCopyInvite` (copy, the AI
// key box, the Windows "already lent" box), turns sharing on first when it is off (Rust's own question), waits while it
// starts, and says plainly when it isn't working. The link goes straight to the clipboard and is never shown.

import { flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { InviteFacts, OfferView } from "../lib/api";
import {
  COPIED,
  COPY_FAILED,
  COPY_INVITE,
  MAKING,
  NOT_WORKING,
  ON_AND_COPIED,
  ONE_PERSON,
  SEE_WHY,
  STILL_STARTING,
  TOOK_TOO_LONG,
  TURNING_ON_FIRST,
} from "../lib/offer";
import { WINDOWS_LENT_TITLE } from "../lib/oneFriend";
import { TITLE as KEY_TITLE } from "../lib/aiKey";
import OfferCopy from "./OfferCopy.svelte";
import OfferScreen from "./OfferScreen.svelte";

let mounted: Record<string, unknown>[] = [];
afterEach(() => {
  for (const c of mounted) void unmount(c);
  mounted = [];
  flushSync();
  document.body.innerHTML = "";
  vi.useRealTimers();
});
async function settle(n = 10) {
  for (let i = 0; i < n; i++) {
    await Promise.resolve();
    await new Promise((r) => setTimeout(r, 0));
    flushSync();
  }
}
/**
 * Under fake timers (`vi.useFakeTimers()` with no `shouldAdvanceTime`) the clock moves only when the test says so, so a
 * slow machine cannot run the two-second timers early (it did once on the tip). `settle`'s own `setTimeout(0)` would
 * never fire there: this lets the pending promises run without moving the clock.
 */
async function settleFake(n = 10) {
  for (let i = 0; i < n; i++) {
    await vi.advanceTimersByTimeAsync(0);
    flushSync();
  }
}
const q = (id: string) => document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const text = (id: string) => (q(id)?.textContent ?? "").replace(/\s+/g, " ").trim();
const press = async (id: string) => {
  (q(id) as HTMLButtonElement).click();
  await settle();
};

const LINK = "https://batonly.ai/pair#secret-part";

function facts(over: Partial<InviteFacts> = {}): InviteFacts {
  return { runtime: "openclaw", windows: false, keySaved: false, someoneHasAccess: false, holder: null, sharing: "on", ...over };
}

function deps(over: Record<string, unknown> = {}) {
  return {
    facts: vi.fn(async () => facts()),
    make: vi.fn(async () => ({ link: LINK })),
    write: vi.fn(async (_t: string) => {}),
    stop: vi.fn(async (_l: string) => {}),
    turnOn: vi.fn(async () => ({ on: true }) as const),
    seeWhy: vi.fn(async () => {}),
    onKeyBox: vi.fn(),
    onLent: vi.fn(),
    onNeedsTurnOn: vi.fn(),
    times: { everyMs: 5, forMs: 60 },
    slowMs: 2_000,
    copiedMs: 2_000,
    ...over,
  };
}

/** What the offer screen passes on to `OfferCopy`: the screen keeps its own box callbacks. */
function copyOnly(d: ReturnType<typeof deps>) {
  const { onKeyBox: _k, onLent: _l, onNeedsTurnOn: _n, ...rest } = d;
  return rest;
}

function start(d: ReturnType<typeof deps>, more: Record<string, unknown> = {}) {
  const c = mount(OfferCopy, { target: document.body, props: { ...d, ...more } as never });
  mounted.push(c);
  flushSync();
  return c;
}

describe("a press that copies at once", () => {
  it("copies the link, reads Copied for two seconds, and says the link lets one person in", async () => {
    vi.useFakeTimers();
    const d = deps();
    start(d);
    expect(text("offer-copy-invite")).toBe(COPY_INVITE);
    expect(q("offer-one-person")).toBeNull();
    (q("offer-copy-invite") as HTMLButtonElement).click();
    await settleFake();
    expect(d.make).toHaveBeenCalledTimes(1);
    expect(d.write).toHaveBeenCalledWith(LINK);
    expect(text("offer-copy-invite")).toBe(COPIED);
    expect(text("offer-one-person")).toBe(ONE_PERSON);
    expect(ONE_PERSON).toBe("Link copied. It works for one person, for 24 hours.");
    expect(document.body.textContent?.match(/Link copied\./g)).toHaveLength(1);
    expect(document.body.textContent).not.toContain("Your link is copied.");
    expect(q("offer-copy-line")).toBeNull();
    // The link itself is never on the screen.
    expect(document.body.textContent).not.toContain("secret-part");
    // Still Copied one millisecond before the two seconds are up, back to the button's words at two seconds.
    await vi.advanceTimersByTimeAsync(1_999);
    flushSync();
    expect(text("offer-copy-invite")).toBe(COPIED);
    await vi.advanceTimersByTimeAsync(1);
    flushSync();
    expect(text("offer-copy-invite")).toBe(COPY_INVITE);
    expect(text("offer-one-person")).toBe(ONE_PERSON);
  });

  it("asks no question of its own: nothing but the facts, the link and the clipboard", async () => {
    const d = deps();
    start(d);
    await press("offer-copy-invite");
    expect(d.turnOn).not.toHaveBeenCalled();
    expect(d.onKeyBox).not.toHaveBeenCalled();
    expect(d.onLent).not.toHaveBeenCalled();
  });

  it("says it is making the link after two seconds, then that it is copied", async () => {
    vi.useFakeTimers();
    let finish: (v: { link: string }) => void = () => {};
    const d = deps({ make: vi.fn(() => new Promise<{ link: string }>((r) => (finish = r))) });
    start(d);
    (q("offer-copy-invite") as HTMLButtonElement).click();
    await settleFake(2);
    expect(q("offer-copy-line")).toBeNull();
    expect((q("offer-copy-invite") as HTMLButtonElement).disabled).toBe(true);
    // Nothing yet one millisecond before the two seconds; the line at two seconds.
    await vi.advanceTimersByTimeAsync(1_999);
    flushSync();
    expect(q("offer-copy-line")).toBeNull();
    await vi.advanceTimersByTimeAsync(1);
    flushSync();
    expect(text("offer-copy-line")).toBe(MAKING);
    finish({ link: LINK });
    await settleFake();
    expect(q("offer-copy-line")).toBeNull();
    expect(text("offer-one-person")).toBe(ONE_PERSON);
    expect(document.body.textContent?.match(/Link copied\./g)).toHaveLength(1);
  });

  it("a failed copy ends the live link again, keeps the button's words, and clears at the next press", async () => {
    const d = deps({ write: vi.fn(async () => Promise.reject(new Error("denied"))) });
    start(d);
    await press("offer-copy-invite");
    expect(d.stop).toHaveBeenCalledExactlyOnceWith(LINK);
    expect(text("offer-copy-line")).toBe(COPY_FAILED);
    expect(q("offer-copy-link-open")).toBeNull();
    expect(text("offer-copy-invite")).toBe(COPY_INVITE);
    expect(q("offer-one-person")).toBeNull();
    d.write.mockResolvedValue(undefined);
    await press("offer-copy-invite");
    expect(q("offer-copy-line")).toBeNull();
    expect(d.make).toHaveBeenCalledTimes(2);
  });

  it("a failed copy whose link also fails to stop says a link is still open and offers End that link, never showing it", async () => {
    const d = deps({
      write: vi.fn(async () => Promise.reject(new Error("denied"))),
      stop: vi.fn(async () => Promise.reject(new Error("stop_failed"))),
    });
    start(d);
    await press("offer-copy-invite");
    expect(d.stop).toHaveBeenCalledExactlyOnceWith(LINK);
    expect(text("offer-copy-line")).toBe(COPY_FAILED);
    expect(text("offer-copy-link-open")).toContain("is still open");
    expect(text("offer-copy-end-link")).toBe("End that link");
    expect(document.body.textContent).not.toContain("secret-part");
    // It tries again from the button and lets go once the link ends.
    d.stop.mockResolvedValue(undefined);
    await press("offer-copy-end-link");
    expect(d.stop).toHaveBeenCalledTimes(2);
    expect(q("offer-copy-link-open")).toBeNull();
    expect(q("offer-copy-end-link")).toBeNull();
  });

  it("says a link that couldn't be made in the owner's words for its code", async () => {
    const d = deps({ make: vi.fn(async () => Promise.reject({ code: "invite.not_connected" })) });
    start(d);
    await press("offer-copy-invite");
    expect(text("offer-copy-failed")).toContain("Batonly couldn't reach its server just now, so no link was made.");
    expect(d.write).not.toHaveBeenCalled();
  });

  it("copies nothing while the screen couldn't be read", async () => {
    const d = deps();
    start(d, { disabled: true });
    expect((q("offer-copy-invite") as HTMLButtonElement).disabled).toBe(true);
    expect(d.facts).not.toHaveBeenCalled();
  });
});

describe("what comes before a link (C16, C17)", () => {
  it("Hermes with no key opens the key box, from the first press", async () => {
    const d = deps({ facts: vi.fn(async () => facts({ runtime: "hermes" })) });
    start(d);
    await press("offer-copy-invite");
    expect(d.onKeyBox).toHaveBeenCalledWith("hermes");
    expect(d.make).not.toHaveBeenCalled();
  });

  it("OpenClaw with no key copies for the first friend and opens the box while one person has access", async () => {
    const d = deps();
    start(d);
    await press("offer-copy-invite");
    expect(d.make).toHaveBeenCalledTimes(1);
    d.facts.mockResolvedValue(facts({ someoneHasAccess: true }));
    await press("offer-copy-invite");
    expect(d.onKeyBox).toHaveBeenCalledWith("openclaw");
    expect(d.make).toHaveBeenCalledTimes(1);
  });

  it("on Windows, while a person has access, opens the 'already lent' box naming them", async () => {
    const holder = { typedName: "Maya", kind: "iphone" };
    const d = deps({ facts: vi.fn(async () => facts({ windows: true, keySaved: true, someoneHasAccess: true, holder })) });
    start(d);
    await press("offer-copy-invite");
    expect(d.onLent).toHaveBeenCalledWith(holder);
    expect(d.make).not.toHaveBeenCalled();
  });

  it("with the key just saved in that box, reads facts and copies once sharing is on", async () => {
    const d = deps();
    start(d, { copyAtOnce: true });
    await settle();
    expect(d.facts).toHaveBeenCalledTimes(1);
    expect(d.make).toHaveBeenCalledTimes(1);
    expect(d.write).toHaveBeenCalledWith(LINK);
  });

  it("with the key just saved, waits for the restarted connector before making the link", async () => {
    let reads = 0;
    const d = deps({
      facts: vi.fn(async () => facts({ sharing: ++reads === 1 ? "starting" : "on" })),
      times: { everyMs: 100, forMs: 500 },
    });
    start(d, { copyAtOnce: true });
    await settle(3);
    expect(text("offer-copy-line")).toBe(STILL_STARTING);
    expect(d.make).not.toHaveBeenCalled();
    await new Promise((r) => setTimeout(r, 150));
    await settle();
    expect(d.make).toHaveBeenCalledTimes(1);
    expect(d.write).toHaveBeenCalledWith(LINK);
    expect(text("offer-copy-line")).toBe(ON_AND_COPIED);
  });

  it("with the key just saved, a wait that runs out copies nothing and says so", async () => {
    const d = deps({
      facts: vi.fn(async () => facts({ sharing: "starting" })),
      times: { everyMs: 30, forMs: 60 },
    });
    start(d, { copyAtOnce: true });
    await settle(3);
    expect(text("offer-copy-line")).toBe(STILL_STARTING);
    await new Promise((r) => setTimeout(r, 150));
    await settle();
    expect(text("offer-copy-line")).toBe(TOOK_TOO_LONG);
    expect(d.make).not.toHaveBeenCalled();
    expect(d.write).not.toHaveBeenCalled();
  });

  it("with the key just saved, sharing not working says so and copies nothing", async () => {
    const d = deps({ facts: vi.fn(async () => facts({ sharing: "not_working" })) });
    start(d, { copyAtOnce: true });
    await settle();
    expect(text("offer-copy-not-working")).toBe(`${NOT_WORKING} ${SEE_WHY}`);
    expect(d.make).not.toHaveBeenCalled();
    expect(d.write).not.toHaveBeenCalled();
  });

  it("with the key just saved, a window closed during the wait copies nothing", async () => {
    let reads = 0;
    const d = deps({
      facts: vi.fn(async () => facts({ sharing: ++reads === 1 ? "starting" : "on" })),
      times: { everyMs: 100, forMs: 500 },
    });
    const c = start(d, { copyAtOnce: true });
    await settle(3);
    expect(text("offer-copy-line")).toBe(STILL_STARTING);
    void unmount(c);
    mounted = [];
    await new Promise((r) => setTimeout(r, 150));
    await settle();
    expect(d.facts).toHaveBeenCalledTimes(1);
    expect(d.make).not.toHaveBeenCalled();
    expect(d.write).not.toHaveBeenCalled();
  });

  it("with the key just saved on Windows while someone has access, still copies instead of the lent box", async () => {
    const holder = { typedName: "Maya", kind: null };
    const d = deps({
      facts: vi.fn(async () => facts({ windows: true, keySaved: true, someoneHasAccess: true, holder })),
    });
    start(d, { copyAtOnce: true });
    await settle();
    expect(d.onLent).not.toHaveBeenCalled();
    expect(d.make).toHaveBeenCalledTimes(1);
    expect(d.write).toHaveBeenCalledWith(LINK);
  });
});

describe("sharing that isn't running (Dee, 16 Dec)", () => {
  it("off: turns sharing on first (Rust's question), waits, then copies", async () => {
    const d = deps({ facts: vi.fn(async () => facts({ sharing: "off" })) });
    start(d);
    (q("offer-copy-invite") as HTMLButtonElement).click();
    await settle(3);
    expect(d.turnOn).toHaveBeenCalledTimes(1);
    expect(text("offer-copy-line")).toBe(TURNING_ON_FIRST);
    d.facts.mockResolvedValue(facts());
    await new Promise((r) => setTimeout(r, 20));
    await settle();
    expect(d.write).toHaveBeenCalledWith(LINK);
    expect(text("offer-copy-line")).toBe(ON_AND_COPIED);
  });

  it("off: Cancel on the question leaves the screen as it was", async () => {
    const d = deps({ facts: vi.fn(async () => facts({ sharing: "off" })), turnOn: vi.fn(async () => Promise.reject({ code: "not_confirmed" })) });
    start(d);
    await press("offer-copy-invite");
    expect(q("offer-copy-line")).toBeNull();
    expect(q("offer-copy-failed")).toBeNull();
    expect(d.make).not.toHaveBeenCalled();
  });

  it("off: a turn-on that needs more (a check) hands over to 'Turn sharing on'", async () => {
    const d = deps({ facts: vi.fn(async () => facts({ sharing: "off" })), turnOn: vi.fn(async () => ({ on: false, check: { ok: false, checks: [] } })) });
    start(d);
    await press("offer-copy-invite");
    expect(d.onNeedsTurnOn).toHaveBeenCalledTimes(1);
    expect(d.make).not.toHaveBeenCalled();
  });

  it("starting: waits with Dee's line, then copies", async () => {
    const d = deps({ facts: vi.fn(async () => facts({ sharing: "starting" })) });
    start(d);
    (q("offer-copy-invite") as HTMLButtonElement).click();
    await settle(3);
    expect(text("offer-copy-line")).toBe(STILL_STARTING);
    expect(d.turnOn).not.toHaveBeenCalled();
    d.facts.mockResolvedValue(facts());
    await new Promise((r) => setTimeout(r, 20));
    await settle();
    expect(text("offer-copy-line")).toBe(ON_AND_COPIED);
  });

  it("a wait that runs out copies nothing and says so", async () => {
    const d = deps({ facts: vi.fn(async () => facts({ sharing: "starting" })) });
    start(d);
    await press("offer-copy-invite");
    await new Promise((r) => setTimeout(r, 120));
    await settle();
    expect(text("offer-copy-line")).toBe(TOOK_TOO_LONG);
    expect(d.make).not.toHaveBeenCalled();
  });

  it("not working: says so, with 'See why', and copies nothing", async () => {
    const d = deps({ facts: vi.fn(async () => facts({ sharing: "not_working" })) });
    start(d);
    await press("offer-copy-invite");
    expect(text("offer-copy-not-working")).toBe(`${NOT_WORKING} ${SEE_WHY}`);
    await press("offer-copy-see-why");
    expect(d.seeWhy).toHaveBeenCalledTimes(1);
    expect(d.make).not.toHaveBeenCalled();
  });

  it("a window closed during the wait copies nothing", async () => {
    let finish: (v: { link: string }) => void = () => {};
    const d = deps({ make: vi.fn(() => new Promise<{ link: string }>((r) => (finish = r))) });
    const c = start(d);
    (q("offer-copy-invite") as HTMLButtonElement).click();
    await settle(2);
    void unmount(c);
    mounted = [];
    finish({ link: LINK });
    await settle();
    expect(d.write).not.toHaveBeenCalled();
  });
});

describe("on the offer screen", () => {
  function view(over: Partial<OfferView> = {}): OfferView {
    return {
      runtime: "openclaw",
      skills: [{ name: "recipes", line: "Plans a week of dinners", offer: "offerable", on: false, changed: false, waiting: false }],
      somethingElse: true,
      askEachTask: false,
      name: "Sam",
      nameFrom: "computer",
      keySaved: false,
      toolProfileRemoved: false,
      subscriptions: [],
      ...over,
    };
  }

  it("to share: switch on what you lend, press Copy invite link, send it: two clicks, no question", async () => {
    let now = view();
    const d = deps();
    const change = vi.fn(async () => {
      now = view({ skills: [{ ...now.skills[0]!, on: true }] });
      return now;
    });
    mounted.push(mount(OfferScreen, { target: document.body, props: { read: async () => now, change, copyProps: copyOnly(d) } }));
    await settle();
    let clicks = 0;
    document.body.addEventListener("click", () => clicks++, true);
    (q("offer-skill-switch") as HTMLInputElement).click();
    await settle();
    await press("offer-copy-invite");
    expect(clicks).toBe(2);
    expect(change).toHaveBeenCalledWith({ what: "skill", skill: "recipes", on: true });
    expect(d.write).toHaveBeenCalledWith(LINK);
    expect(d.turnOn).not.toHaveBeenCalled();
    // No name screen, no six words, no "Issue grant".
    expect(document.body.textContent).not.toMatch(/six words|Issue grant|What to call it/);
  });

  it("the key box opens in place of the screen, goes back with 'What can friends ask for?', and copies once saved", async () => {
    const d = deps({ facts: vi.fn(async () => facts({ runtime: "hermes" })) });
    mounted.push(mount(OfferScreen, { target: document.body, props: { read: async () => view({ runtime: "hermes" }), copyProps: copyOnly(d) } }));
    await settle();
    await press("offer-copy-invite");
    expect(q("offer-screen")).toBeNull();
    expect(document.body.textContent).toContain(KEY_TITLE.hermes);
    expect(text("offer-box-back")).toBe("What can friends ask for?");
    await press("offer-box-back");
    expect(q("offer-screen")).not.toBeNull();
    expect(d.make).not.toHaveBeenCalled();
  });

  it("the Windows box names the person and goes back with OK", async () => {
    const d = deps({ facts: vi.fn(async () => facts({ windows: true, keySaved: true, someoneHasAccess: true, holder: { typedName: "Maya", kind: null } })) });
    mounted.push(mount(OfferScreen, { target: document.body, props: { read: async () => view(), copyProps: copyOnly(d) } }));
    await settle();
    await press("offer-copy-invite");
    expect(document.body.textContent).toContain(WINDOWS_LENT_TITLE);
    expect(text("offer-lent-line")).toContain("Maya");
    await press("offer-lent-ok");
    expect(q("offer-screen")).not.toBeNull();
    expect(d.make).not.toHaveBeenCalled();
  });
});
