// @vitest-environment happy-dom
//
// Item 895 (Tess, finding 5; Dee's words; Steerer's (ii)): when the check refuses settings OpenClaw's own setup left,
// "Sharing can't start yet" gets "Show these settings" first, which opens main's "Is everything ready?", and "Check
// again" beside it. The next step (C105, Dee's decision B) only where that screen can remove them.

import { flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { OfferView } from "../lib/api";
import { resolveTarget } from "../lib/background";
import type { CheckLine } from "../lib/shareSetup";
import { REMOVE_OFFER_ONE, REMOVE_OFFER_THEM, SHOW_SETTINGS, type Programs, type TurnedOn } from "../lib/shareStart";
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

const refused = (params: Record<string, string>): CheckLine => ({ code: "openclaw_settings_refused", status: "fail", params });

async function start(lines: CheckLine[]) {
  const showCheck = vi.fn(async () => {});
  const turnOn = vi.fn(async (): Promise<TurnedOn> => ({ on: false, check: { ok: false, checks: lines } }));
  mounted.push(
    mount(ShareStart, {
      target: document.body,
      props: {
        onOn: vi.fn(),
        turnOn,
        showCheck,
        programs: async (): Promise<Programs> => null,
        read: (): Promise<OfferView> => new Promise(() => {}),
        times: { everyMs: 10, forMs: 100 },
      },
    }),
  );
  await settle();
  q("share-start-turn-on")!.click();
  await settle();
  return { showCheck, turnOn };
}

describe("Sharing can't start yet: Show these settings", () => {
  it("has Dee's words", () => {
    expect(SHOW_SETTINGS).toBe("Show these settings");
    // C105 (#1851, Dee, decision B): the next step, for one setting and for more.
    expect(REMOVE_OFFER_ONE).toBe(
      "Press “Show these settings”. In the main window, press “Remove it” and Batonly takes it out for you. It asks once first, keeps a copy of your OpenClaw settings, and puts it back when you stop sharing.",
    );
    expect(REMOVE_OFFER_THEM).toBe(
      "Press “Show these settings”. In the main window, press “Remove them” and Batonly takes them out for you. It asks once first, keeps a copy of your OpenClaw settings, and puts them back when you stop sharing.",
    );
  });

  it("puts Show these settings first, Check again beside it, and says Batonly can remove them", async () => {
    const { showCheck, turnOn } = await start([refused({ removable: "plugins.entries.codex,skills.install" })]);
    expect(text("share-start-failed-title")).toBe("Sharing can't start yet");
    expect(text("share-start-failed-cause").endsWith(REMOVE_OFFER_THEM)).toBe(true);
    const show = q("share-start-show-settings")!;
    const again = q("share-start-failed-fix")!;
    expect(show.textContent).toBe(SHOW_SETTINGS);
    expect(again.textContent).toBe("Check again");
    expect(show.compareDocumentPosition(again) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(show.classList.contains("primary")).toBe(true);
    expect(again.classList.contains("primary")).toBe(false);
    show.click();
    await settle();
    expect(showCheck).toHaveBeenCalledTimes(1);
    expect(turnOn).toHaveBeenCalledTimes(1);
    again.click();
    await settle();
    expect(turnOn).toHaveBeenCalledTimes(2);
  });

  it("offers the remove sentence for a mixed set's removable subset", async () => {
    await start([
      refused({
        removable: "skills.install",
        unset: "plugins.entries.codex,agents.defaults.models.a/b",
      }),
    ]);
    expect(q("share-start-show-settings")).not.toBeNull();
    expect(text("share-start-failed-cause").endsWith(REMOVE_OFFER_ONE)).toBe(true);
  });

  it.each([
    ["Codex is installed", { removable: "plugins.entries.codex", codex_installed: "true" }],
    ["the settings are not ones it removes", { removable: "something.else" }],
    ["no removable list", {}],
  ])("keeps the button but not the sentence when %s", async (_, params) => {
    await start([refused(params as Record<string, string>)]);
    expect(q("share-start-show-settings")).not.toBeNull();
    expect(text("share-start-failed-cause")).not.toContain("Show these settings”");
  });

  it("is not offered for another failing check", async () => {
    await start([{ code: "check_failed", status: "fail", params: {} }]);
    expect(q("share-start-show-settings")).toBeNull();
    expect(q("share-start-failed-fix")?.textContent).toBe("Check again");
  });

  it("main opens the check for the target, and nothing else", async () => {
    expect(await resolveTarget({ kind: "share_check" }, [], async () => Promise.reject(new Error("no")))).toEqual({ open: "share_check" });
  });
});
