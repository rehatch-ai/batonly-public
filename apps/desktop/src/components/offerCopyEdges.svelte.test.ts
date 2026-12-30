// @vitest-environment happy-dom
//
// C44 part 2, after the self-review: a program that can't be read copies nothing (so the key box and the Windows box
// are never skipped), six words coming on mid-make says Dee's own line, a second copy gets its own two seconds of
// "Copied", and the focus goes into a box that opens and back to "Copy invite link" when it closes.

import { flushSync, mount, unmount } from "svelte";
import { afterEach, expect, it, vi } from "vitest";

import type { InviteFacts, OfferView } from "../lib/api";
import { COPIED, COPY_INVITE } from "../lib/offer";
import { NO_LINK_COPIED_SIX_WORDS_ON } from "../lib/sixWords";
import OfferCopy from "./OfferCopy.svelte";
import OfferScreen from "./OfferScreen.svelte";

let mounted: Record<string, unknown>[] = [];
afterEach(() => {
  for (const c of mounted) void unmount(c);
  mounted = [];
  flushSync();
  document.body.innerHTML = "";
});
async function settle(n = 10) {
  for (let i = 0; i < n; i++) {
    await Promise.resolve();
    await new Promise((r) => setTimeout(r, 0));
    flushSync();
  }
}
const q = (id: string) => document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const text = (id: string) => (q(id)?.textContent ?? "").replace(/\s+/g, " ").trim();
const press = async (id: string) => {
  (q(id) as HTMLButtonElement).click();
  await settle();
};

function facts(over: Partial<InviteFacts> = {}): InviteFacts {
  return { runtime: "openclaw", windows: false, keySaved: false, someoneHasAccess: false, holder: null, sharing: "on", ...over };
}
function deps(over: Record<string, unknown> = {}) {
  return {
    facts: vi.fn(async () => facts()),
    make: vi.fn(async () => ({ link: "https://batonly.ai/pair#x" })),
    write: vi.fn(async (_t: string) => {}),
    stop: vi.fn(async (_l: string) => {}),
    turnOn: vi.fn(async () => ({ on: true }) as const),
    seeWhy: vi.fn(async () => {}),
    times: { everyMs: 5, forMs: 60 },
    slowMs: 2_000,
    copiedMs: 2_000,
    ...over,
  };
}
function view(): OfferView {
  return {
    runtime: "hermes",
    skills: [{ name: "recipes", line: "Plans a week of dinners", offer: "offerable", on: true, changed: false, waiting: false }],
    somethingElse: true,
    askEachTask: false,
    name: "Sam",
    nameFrom: "computer",
    keySaved: false,
    toolProfileRemoved: false,
    subscriptions: [],
  };
}

it.each([
  ["a person has access on Windows", { windows: true, someoneHasAccess: true }],
  ["no key is saved", { keySaved: false }],
])("a program that can't be read copies nothing and shows no box (%s)", async (_name, over) => {
  const d = deps({ facts: vi.fn(async () => facts({ runtime: null, ...over })) });
  const onKeyBox = vi.fn();
  const onLent = vi.fn();
  mounted.push(mount(OfferCopy, { target: document.body, props: { ...d, onKeyBox, onLent, onNeedsTurnOn: vi.fn() } }));
  await press("offer-copy-invite");
  expect(d.make).not.toHaveBeenCalled();
  expect(d.write).not.toHaveBeenCalled();
  expect(onKeyBox).not.toHaveBeenCalled();
  expect(onLent).not.toHaveBeenCalled();
  expect(q("offer-copy-failed")).not.toBeNull();
});

it("six words coming on while the link is made says Dee's line, not the general box", async () => {
  const d = deps({ make: vi.fn(async () => Promise.reject({ code: "invite.six_words_on" })) });
  mounted.push(mount(OfferCopy, { target: document.body, props: { ...d, onKeyBox: vi.fn(), onLent: vi.fn(), onNeedsTurnOn: vi.fn() } }));
  await press("offer-copy-invite");
  expect(text("offer-copy-line")).toBe(NO_LINK_COPIED_SIX_WORDS_ON);
  expect(q("offer-copy-failed")).toBeNull();
  expect(d.write).not.toHaveBeenCalled();
});

it("a second copy inside the two seconds shows its own two seconds of Copied", async () => {
  vi.useFakeTimers();
  try {
    const d = deps();
    mounted.push(mount(OfferCopy, { target: document.body, props: { ...d, onKeyBox: vi.fn(), onLent: vi.fn(), onNeedsTurnOn: vi.fn() } }));
    const tap = async () => {
      (q("offer-copy-invite") as HTMLButtonElement).click();
      for (let i = 0; i < 10; i++) await vi.advanceTimersByTimeAsync(0);
      flushSync();
    };
    await tap();
    expect(text("offer-copy-invite")).toBe(COPIED);
    await vi.advanceTimersByTimeAsync(1_500);
    await tap();
    await vi.advanceTimersByTimeAsync(1_000);
    flushSync();
    expect(text("offer-copy-invite")).toBe(COPIED);
    await vi.advanceTimersByTimeAsync(1_100);
    flushSync();
    expect(text("offer-copy-invite")).toBe(COPY_INVITE);
  } finally {
    vi.useRealTimers();
  }
});

it("the focus goes into the Windows box at its OK, and back to Copy invite link when it closes", async () => {
  const d = deps({ facts: vi.fn(async () => facts({ windows: true, keySaved: true, someoneHasAccess: true, holder: { typedName: "Maya", kind: null } })) });
  const { onKeyBox: _k, ...rest } = { onKeyBox: null, ...d };
  mounted.push(mount(OfferScreen, { target: document.body, props: { read: async () => ({ ...view(), runtime: "openclaw" }), copyProps: rest } }));
  await settle();
  (q("offer-copy-invite") as HTMLButtonElement).focus();
  await press("offer-copy-invite");
  expect(document.activeElement).toBe(q("offer-lent-ok"));
  await press("offer-lent-ok");
  expect(document.activeElement).toBe(q("offer-copy-invite"));
});

it("the focus goes into the key box, and back to Copy invite link from its back link", async () => {
  const d = deps({ facts: vi.fn(async () => facts({ runtime: "hermes" })) });
  mounted.push(mount(OfferScreen, { target: document.body, props: { read: async () => view(), copyProps: d } }));
  await settle();
  await press("offer-copy-invite");
  expect(q("offer-key-box")?.contains(document.activeElement)).toBe(true);
  await press("offer-box-back");
  expect(document.activeElement).toBe(q("offer-copy-invite"));
});
