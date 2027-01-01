// @vitest-environment happy-dom
//
// A legacy box setup record without `program`: "Turn sharing on" must show
// the existing setup-once prompt ("Set up sharing once" + "Continue") that
// opens the main box setup screen, never the OpenClaw/Hermes fallback.

import { flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { OfferView } from "../lib/api";
import { CONTINUE as BOX_SETUP_CONTINUE, TITLE as BOX_SETUP_TITLE } from "../lib/boxSetup";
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
const text = (id: string) => (q(id)?.textContent ?? "").replace(/\s+/g, " ").trim();

describe("legacy box setup on Share your agent", () => {
  it("shows the box setup prompt and Continue, never the OpenClaw/Hermes fallback", async () => {
    const showBoxSetup = vi.fn(async () => {});
    const turnOn = vi.fn(async (): Promise<TurnedOn> => {
      throw { code: "share_nothing_ready", params: { runtime: "boxed" } };
    });
    mounted.push(
      mount(ShareStart, {
        target: document.body,
        props: {
          onOn: vi.fn(),
          turnOn,
          showBoxSetup,
          read: (): Promise<OfferView> => new Promise(() => {}),
          times: { everyMs: 10, forMs: 100 },
        },
      }),
    );
    await settle();
    q("share-start-turn-on")!.click();
    await settle();
    expect(turnOn).toHaveBeenCalledTimes(1);
    expect(text("share-start-failed-title")).toBe(BOX_SETUP_TITLE);
    expect(text("share-start-failed-fix")).toBe(BOX_SETUP_CONTINUE);
    expect(document.body.textContent).not.toContain("No agent to share yet");
    expect(document.body.textContent).not.toContain("OpenClaw or Hermes");
    q("share-start-failed-fix")!.click();
    await settle();
    expect(showBoxSetup).toHaveBeenCalledTimes(1);
  });
});
