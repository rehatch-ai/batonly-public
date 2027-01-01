// @vitest-environment happy-dom
//
// C85 (#1761): on "What should your agent offer?", Dee's one small grey line on the owner's own OpenClaw API key sits
// directly under "Copy invite link" and above "Friends get only what is switched on.". No question, box or button; it
// comes back each time nobody has access again; nothing shows when the facts can't be read.

import { flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { InviteFacts, OfferView } from "../lib/api";
import { OWN_API_KEY_LINE, OWN_API_KEY_LINE_WINDOWS } from "../lib/ownApiKey";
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

const view = (over: Partial<OfferView> = {}): OfferView => ({
  runtime: "openclaw",
  skills: [],
  somethingElse: true,
  askEachTask: false,
  name: "Sam",
  nameFrom: "chosen",
  keySaved: false,
  subscriptions: [],
  ...over,
});
const facts = (over: Partial<InviteFacts> = {}): InviteFacts => ({
  runtime: "openclaw",
  windows: false,
  keySaved: false,
  ownApiKey: true,
  someoneHasAccess: false,
  holder: null,
  sharing: "on",
  ...over,
});

async function open(v: OfferView, f: () => Promise<InviteFacts>) {
  const read = vi.fn(async () => structuredClone(v));
  mounted.push(mount(OfferScreen, { target: document.body, props: { read, inviteFacts: f } }));
  await settle();
  return read;
}

describe("the owner's own API key line", () => {
  it("sits directly under Copy invite link and above the last line, grey, with no button", async () => {
    await open(view(), async () => facts());
    const line = q("offer-own-api-key")!;
    expect(line.textContent).toBe(OWN_API_KEY_LINE);
    expect(line.classList.contains("muted")).toBe(true);
    expect(line.querySelector("button, input, a")).toBeNull();
    expect(line.previousElementSibling?.getAttribute("data-testid")).toBe("offer-copy");
    expect(line.nextElementSibling?.getAttribute("data-testid")).toBe("offer-last-line");
  });

  it("has Windows' words on Windows, also with a key saved", async () => {
    await open(view(), async () => facts({ windows: true, keySaved: true }));
    expect(q("offer-own-api-key")?.textContent).toBe(OWN_API_KEY_LINE_WINDOWS);
  });

  it("is not there with someone having access, a key saved on a Mac, a subscription, Hermes or no key found", async () => {
    for (const [v, f] of [
      [view(), facts({ someoneHasAccess: true })],
      [view(), facts({ keySaved: true })],
      [view({ subscriptions: ["anthropic_claude"] }), facts()],
      [view({ runtime: "hermes" }), facts({ runtime: "hermes" })],
      [view(), facts({ ownApiKey: false })],
    ] as const) {
      await open(v, async () => f);
      expect(q("offer-own-api-key")).toBeNull();
      for (const c of mounted) void unmount(c);
      mounted = [];
      flushSync();
      document.body.innerHTML = "";
    }
  });

  it("shows nothing when the facts can't be read", async () => {
    await open(view(), async () => {
      throw { code: "command_failed" };
    });
    expect(q("offer-own-api-key")).toBeNull();
    expect(q("offer-last-line")).not.toBeNull();
  });

  it("comes back when the screen is read again and nobody has access any more", async () => {
    let someone = true;
    await open(view(), async () => facts({ someoneHasAccess: someone }));
    expect(q("offer-own-api-key")).toBeNull();
    // The screen is read again (its "Try again" after a failed read is one way): the facts are read with it.
    someone = false;
    mounted.forEach((c) => void unmount(c));
    mounted = [];
    flushSync();
    document.body.innerHTML = "";
    await open(view(), async () => facts({ someoneHasAccess: someone }));
    expect(q("offer-own-api-key")?.textContent).toBe(OWN_API_KEY_LINE);
  });
});
