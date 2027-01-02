// @vitest-environment happy-dom
//
// Item 2456: the old last line, OpenClaw changes line and background line become one bottom line under "Copy invite link".

import { flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { OfferView } from "../lib/api";
import { SHARING_STAYS_ON, lastLine } from "../lib/offer";
import OfferScreen from "./OfferScreen.svelte";

let mounted: Record<string, unknown>[] = [];
afterEach(() => {
  for (const c of mounted) void unmount(c);
  mounted = [];
  flushSync();
  document.body.innerHTML = "";
});
async function settle() {
  for (let i = 0; i < 8; i++) {
    await Promise.resolve();
    flushSync();
  }
}
const q = (id: string) => document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const all = (id: string) => [...document.body.querySelectorAll<HTMLElement>(`[data-testid="${id}"]`)];
const text = (id: string) => (q(id)?.textContent ?? "").replace(/\s+/g, " ").trim();

function base(over: Partial<OfferView> = {}): OfferView {
  return {
    runtime: "hermes",
    skills: [],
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

async function open(read: () => Promise<OfferView> = async () => base()) {
  mounted.push(mount(OfferScreen, { target: document.body, props: { read, copyProps: { facts: vi.fn(), make: vi.fn(), write: vi.fn(), turnOn: vi.fn(), seeWhy: vi.fn() } } }));
  await settle();
}

describe("the one bottom line", () => {
  it("is the exact approved words", () => {
    expect(SHARING_STAYS_ON).toBe("Sharing stays on until you turn it off in Settings.");
    expect(lastLine({ runtime: "openclaw", keySaved: false }, "While you share, your own agents do a little less.")).toBe(
      "Friends' tasks use your AI account. While you share, your own agents do a little less. Sharing stays on until you turn it off in Settings.",
    );
  });

  it.each(["hermes", "openclaw"] as const)("stands once at the end of the screen with %s, with no separate background line", async (runtime) => {
    await open(async () => base({ runtime }));
    expect(all("offer-last-line")).toHaveLength(1);
    expect(q("offer-background")).toBeNull();
    expect(q("offer-changes")).toBeNull();
    expect(text("offer-last-line")).toContain(SHARING_STAYS_ON);
    const lines = all("offer-screen")[0]!.querySelectorAll("p");
    expect(lines[lines.length - 1]!.dataset.testid).toBe("offer-last-line");
  });

  it("is not shown while the screen cannot be read", async () => {
    await open(async () => Promise.reject({ code: "no_connector" }));
    expect(q("offer-last-line")).toBeNull();
    expect(q("offer-background")).toBeNull();
  });
});
