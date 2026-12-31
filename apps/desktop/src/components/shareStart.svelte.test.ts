// @vitest-environment happy-dom
//
// C44 part 3b: "Share your agent", the `sharing` window's first screen. Nothing is asked when it opens; its one button
// asks Rust's question; Cancel leaves it as it was; the waiting and failure lines are the main window's; a
// subscription sign-in stops before the install for the subscription warning (G21, Sam's choice B).

import { flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { OfferView } from "../lib/api";
import { CHECK_AGAIN } from "../lib/checkWords";
import { BACKGROUND_LINE } from "../lib/offer";
import { OWN_NOT_SAVED, OWN_USE_KEY_BACK } from "../lib/ownDevices";
import { SUBSCRIPTION_WARNING_TEXT, SUBSCRIPTION_WARNING_TICK, SUBSCRIPTION_WARNING_TITLE } from "../lib/subscriptionWarning";
import { STARTING_WATCH_LINE } from "../lib/shareFlow";
import type { TurnedOn } from "../lib/shareStart";
import ShareStart from "./ShareStart.svelte";

let mounted: Record<string, unknown>[] = [];
afterEach(() => {
  for (const c of mounted) void unmount(c);
  mounted = [];
  flushSync();
  document.body.innerHTML = "";
  vi.useRealTimers();
});
async function settle() {
  for (let i = 0; i < 8; i++) {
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
async function tick() {
  const b = q("sub-warning-tick") as HTMLInputElement;
  if (!b) throw new Error("no sub-warning-tick");
  b.click();
  await settle();
}

const TIMES = { everyMs: 10, forMs: 100 };

function start(turnOn: (own: boolean) => Promise<TurnedOn>, read: () => Promise<OfferView> = () => Promise.resolve({} as OfferView)) {
  const onOn = vi.fn();
  const calls = vi.fn(turnOn);
  mounted.push(mount(ShareStart, { target: document.body, props: { onOn, turnOn: calls, read, times: TIMES } }));
  flushSync();
  return { onOn, calls };
}

describe("Share your agent", () => {
  it("shows Dee's title, sentence, Sam's line and one button, and asks nothing on opening", async () => {
    const { calls } = start(async () => ({ on: true }));
    await settle();
    expect(document.getElementById("share-start-title")?.textContent).toBe("Share your agent");
    expect(text("share-start-text")).toBe("Turn sharing on first. Then you choose what your agent offers and copy an invite link.");
    expect(text("share-start-background")).toBe(BACKGROUND_LINE);
    expect(text("share-start-turn-on")).toBe("Turn sharing on");
    expect(calls).not.toHaveBeenCalled();
  });

  it.each(["not_confirmed", "confirm_too_fast", "dialog_open", "confirm_wait", "confirm_timed_out"])(
    "leaves the screen and its button as they were after %s",
    async (code) => {
      const { calls, onOn } = start(async () => Promise.reject({ code }));
      await press("share-start-turn-on");
      expect(calls).toHaveBeenCalledWith(false);
      expect(q("share-start-turn-on")).not.toBeNull();
      expect(q("share-start-failed")).toBeNull();
      expect(q("share-start-starting")).toBeNull();
      expect(onOn).not.toHaveBeenCalled();
    },
  );

  it("says the main window's waiting line while sharing starts, then shows the offer screen", async () => {
    let up = false;
    const { onOn } = start(async () => ({ on: true }), async () => {
      if (!up) throw { code: "connector_unreachable" };
      return {} as OfferView;
    });
    await press("share-start-turn-on");
    expect(text("share-start-starting")).toBe(STARTING_WATCH_LINE);
    expect(q("share-start-turn-on")).toBeNull();
    up = true;
    await new Promise((r) => setTimeout(r, 40));
    await settle();
    expect(onOn).toHaveBeenCalledTimes(1);
  });

  it("says sharing is taking a while when the wait runs out, and Check again waits again", async () => {
    const read = vi.fn(async (): Promise<OfferView> => Promise.reject({ code: "connector_unreachable" }));
    const { onOn } = start(async () => ({ on: true }), read);
    await press("share-start-turn-on");
    await new Promise((r) => setTimeout(r, 150));
    await settle();
    expect(text("share-start-failed-title")).toBe("Sharing is taking a while");
    expect(onOn).not.toHaveBeenCalled();
    await press("share-start-failed-fix");
    expect(q("share-start-starting")).not.toBeNull();
  });

  it("a check that does not pass says why, and turns nothing on", async () => {
    const { onOn } = start(async () => ({ on: false, check: { ok: false, checks: [{ code: "check_failed", status: "fail", params: {} }] } }));
    await press("share-start-turn-on");
    expect(text("share-start-failed-title")).toBe("Sharing can't start yet");
    expect(onOn).not.toHaveBeenCalled();
  });

  it("names a taken agent ID in Dee's words, with Try again", async () => {
    start(async () => Promise.reject({ code: "share_agent_id_taken", params: { agent: "Shared-Agent" } }));
    await press("share-start-turn-on");
    expect(text("share-start-failed-title")).toBe("Sharing can't start yet");
    expect(text("share-start-failed-cause")).toBe(
      "Your OpenClaw already has an agent called shared-agent, perhaps from an earlier setup of Batonly on this computer. This Batonly doesn't know it, so it leaves it alone, and nothing is shared. Please don't delete it in OpenClaw, because Batonly couldn't use that name again afterwards. If you moved or removed Batonly's folder, put it back and try again. Otherwise, tell us with “Send feedback” in Settings.",
    );
    expect(text("share-start-failed-fix")).toBe("Try again");
  });

  it.each([
    [
      { runtime: "openclaw", version: "2026.12.24", version_problem: "openclaw_too_new" },
      "Batonly can't share this version of OpenClaw yet",
      'You have OpenClaw 2026.12.24. Batonly works with OpenClaw 2026.11.3. Nothing was changed. You can still use a friend\'s agent: open "Use a friend\'s agent".',
    ],
    [
      { runtime: "openclaw", version: "2026.3.13", version_problem: "openclaw_too_old" },
      "This version of OpenClaw is too old to share",
      'You have OpenClaw 2026.3.13. Batonly works with OpenClaw 2026.11.3. Install 2026.11.3, not the newest one, then press "Check again".',
    ],
    [
      { runtime: "openclaw", version_problem: "openclaw_unreadable" },
      "Batonly can't tell which version of OpenClaw this is",
      'Batonly works with OpenClaw 2026.11.3. It couldn\'t read the version on this computer. Press "Check again".',
    ],
    [
      { runtime: "hermes", version: "v1.1.2", version_problem: "hermes_unsupported" },
      "Batonly can't share this version of Hermes yet",
      'You have Hermes v1.1.2. Batonly works with Hermes at commit b5f15a6d3188. Nothing was changed. You can still use a friend\'s agent: open "Use a friend\'s agent".',
    ],
    [
      { runtime: "hermes", version_problem: "hermes_unreadable" },
      "Batonly can't tell which version of Hermes this is",
      'Batonly works with Hermes at commit b5f15a6d3188. It couldn\'t read the version on this computer. Press "Check again".',
    ],
    [{}, "No agent to share yet", "Batonly shares an agent from OpenClaw or Hermes, and neither is ready on this computer."],
  ])("nothing ready (%o) is said in Dee's words, with Check again and no Copy details", async (params, title, cause) => {
    const { calls } = start(async () => Promise.reject({ code: "share_nothing_ready", params }));
    await press("share-start-turn-on");
    expect(text("share-start-failed-title")).toBe(title);
    expect(text("share-start-failed-cause")).toBe(cause);
    expect(text("share-start-failed-fix")).toBe(CHECK_AGAIN);
    expect(q("share-start-failed-copy")).toBeNull();
    // A0b: the "Turn sharing on first..." paragraph is hidden for an unsupported version, and kept for other failures.
    const versionProblem = "version_problem" in params ? params.version_problem : null;
    if (versionProblem) {
      expect(q("share-start-text")).toBeNull();
      expect(q("share-start")!.querySelectorAll("button")).toHaveLength(1);
    } else {
      expect(q("share-start-text")).not.toBeNull();
    }
    await press("share-start-failed-fix");
    expect(calls).toHaveBeenCalledTimes(2);
  });

  it("shows the one warning and tick box; Continue waits for the tick, then presses again as its Continue", async () => {
    const answers: TurnedOn[] = [{ on: false, own: { providers: ["anthropic_claude"] } }, { on: true, ownSaved: false }];
    const { calls, onOn } = start(async () => answers.shift()!, () => new Promise(() => {}));
    await press("share-start-turn-on");
    expect(document.getElementById("sub-warning-title")?.textContent).toBe(SUBSCRIPTION_WARNING_TITLE);
    expect(text("sub-warning-text")).toBe(SUBSCRIPTION_WARNING_TEXT);
    expect(q("sub-warning")?.textContent).toContain(SUBSCRIPTION_WARNING_TICK);
    expect(q("sub-warning")?.querySelector('input[type="checkbox"]')).not.toBeNull();
    expect(q("sub-warning")?.querySelector("a")).toBeNull();
    expect([...q("sub-warning")!.querySelectorAll("button")].map((b) => b.textContent?.trim())).toEqual(["Use an API key instead", "Continue"]);
    expect((q("sub-warning-continue") as HTMLButtonElement).disabled).toBe(true);
    expect(document.body.textContent).not.toContain("These are my own devices");
    expect(q("share-start")).toBeNull();
    expect(onOn).not.toHaveBeenCalled();
    await press("sub-warning-continue");
    expect(calls).toHaveBeenCalledTimes(1);
    await tick();
    expect((q("sub-warning-continue") as HTMLButtonElement).disabled).toBe(false);
    await press("sub-warning-continue");
    expect(calls).toHaveBeenLastCalledWith(true);
    expect(q("share-start-starting")).not.toBeNull();
    // The record could not be saved: said, and sharing goes on.
    expect(text("share-start-not-saved")).toBe(OWN_NOT_SAVED);
  });

  it("a sign-in the app cannot see (empty provider list) still shows the warning", async () => {
    start(async () => ({ on: false, own: { providers: [] } }));
    await press("share-start-turn-on");
    expect(q("sub-warning")).not.toBeNull();
    expect(text("sub-warning-text")).toBe(SUBSCRIPTION_WARNING_TEXT);
  });

  it("Cancel on the second question goes back to the first screen, unchanged", async () => {
    const answers: (() => Promise<TurnedOn>)[] = [
      async () => ({ on: false, own: { providers: ["anthropic_claude"] } }),
      async () => Promise.reject({ code: "not_confirmed" }),
    ];
    start(() => answers.shift()!());
    await press("share-start-turn-on");
    await tick();
    await press("sub-warning-continue");
    expect(q("sub-warning")).toBeNull();
    expect(q("share-start-turn-on")).not.toBeNull();
    expect(q("share-start-failed")).toBeNull();
  });

  it("'Use an API key instead' goes back to the first screen with the advice for Turn sharing on", async () => {
    start(async () => ({ on: false, own: { providers: ["openai_codex"] } }));
    await press("share-start-turn-on");
    await press("sub-warning-use-key");
    expect(q("share-start-turn-on")).not.toBeNull();
    expect(text("share-start-use-key")).toBe(OWN_USE_KEY_BACK);
  });
});
