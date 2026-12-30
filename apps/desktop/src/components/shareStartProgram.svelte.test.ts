// @vitest-environment happy-dom
//
// C44 part 2b (#1445, Steerer's ruling B): on "Share your agent", Dee's grey line under "Turn sharing on" names the
// program it sets up, with a link to the other, only when both programs are found and nothing is set up yet
// (`sharing_programs`). A press on the link changes only that line and asks nothing; the button passes the program the
// line names. A chosen program that is no longer ready is Dee's 6b: its own failure, with the line still there.

import { flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { OfferView } from "../lib/api";
import { CHECK_AGAIN } from "../lib/checkWords";
import { PROGRAM_LINE, PROGRAM_LINK, type Program, type Programs, type TurnedOn } from "../lib/shareStart";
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
async function press(id: string) {
  const b = q(id);
  if (!b) throw new Error(`no ${id}`);
  b.click();
  await settle();
}

function start(programs: () => Promise<Programs>, turnOn: (own: boolean, program?: Program) => Promise<TurnedOn> = async () => ({ on: true })) {
  const calls = vi.fn(turnOn);
  const read = (): Promise<OfferView> => new Promise(() => {});
  mounted.push(
    mount(ShareStart, {
      target: document.body,
      props: { onOn: vi.fn(), turnOn: calls, programs, read, times: { everyMs: 10, forMs: 100 } },
    }),
  );
  flushSync();
  return { calls };
}

const BOTH: Programs = { shares: "openclaw", other: "hermes" };

describe("Share your agent: which program", () => {
  it("has Dee's exact words", () => {
    expect(PROGRAM_LINE.openclaw).toBe("This shares your OpenClaw agent, and this version can't change that later.");
    expect(PROGRAM_LINE.hermes).toBe("This shares your Hermes agent, and this version can't change that later.");
    expect(PROGRAM_LINK.hermes).toBe("Share your Hermes agent instead");
    expect(PROGRAM_LINK.openclaw).toBe("Share your OpenClaw agent instead");
  });

  it("with both programs found, names OpenClaw under the button with the link to Hermes", async () => {
    start(async () => BOTH);
    await settle();
    expect(text("share-start-program")).toBe(
      "This shares your OpenClaw agent, and this version can't change that later. Share your Hermes agent instead",
    );
    expect(q("share-start-other")?.tagName).toBe("BUTTON");
    // Under "Turn sharing on".
    const button = q("share-start-turn-on")!;
    expect(button.compareDocumentPosition(q("share-start-program")!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("with Hermes first, says the mirror", async () => {
    start(async () => ({ shares: "hermes", other: "openclaw" }));
    await settle();
    expect(text("share-start-program")).toBe(
      "This shares your Hermes agent, and this version can't change that later. Share your OpenClaw agent instead",
    );
  });

  it.each<[string, () => Promise<Programs>]>([
    ["one program found or already set up (null)", async () => null],
    ["a failed read", async () => Promise.reject({ code: "share_detect_busy" })],
    ["a malformed answer", async () => ({ shares: "openclaw", other: "openclaw" }) as Programs],
    ["an unknown program", async () => ({ shares: "other", other: "hermes" }) as unknown as Programs],
  ])("shows neither line nor link with %s, and the press names no program", async (_, programs) => {
    const { calls } = start(programs);
    await settle();
    expect(q("share-start-program")).toBeNull();
    expect(q("share-start-other")).toBeNull();
    await press("share-start-turn-on");
    expect(calls).toHaveBeenCalledTimes(1);
    expect(calls.mock.calls[0]).toEqual([false]);
  });

  it("a press on the link changes only the line, asks nothing, and the button then sets up the program it names", async () => {
    const { calls } = start(async () => BOTH);
    await settle();
    await press("share-start-other");
    expect(calls).not.toHaveBeenCalled();
    expect(text("share-start-program")).toBe(
      "This shares your Hermes agent, and this version can't change that later. Share your OpenClaw agent instead",
    );
    expect(q("share-start-turn-on")).not.toBeNull();
    await press("share-start-turn-on");
    expect(calls.mock.calls[0]).toEqual([false, "hermes"]);
  });

  it("the button names the line's program also without a press on the link", async () => {
    const { calls } = start(async () => BOTH);
    await settle();
    await press("share-start-turn-on");
    expect(calls.mock.calls[0]).toEqual([false, "openclaw"]);
  });

  it("two presses on the link choose the first program again", async () => {
    const { calls } = start(async () => BOTH);
    await settle();
    await press("share-start-other");
    await press("share-start-other");
    await press("share-start-turn-on");
    expect(calls.mock.calls[0]).toEqual([false, "openclaw"]);
  });

  it("a press before the read has answered waits for it, so the two detections never run together", async () => {
    let answer: (p: Programs) => void = () => {};
    const { calls } = start(() => new Promise<Programs>((r) => (answer = r)));
    await settle();
    await press("share-start-turn-on");
    expect(calls).not.toHaveBeenCalled();
    answer(BOTH);
    await settle();
    expect(calls.mock.calls[0]).toEqual([false, "openclaw"]);
  });

  it("a chosen program whose version is not supported shows its failure with Check again as the only control", async () => {
    const { calls } = start(async () => BOTH, async (_own, program) =>
      program === "hermes" ? Promise.reject({ code: "share_nothing_ready", params: { runtime: "hermes", version_problem: "hermes_unsupported", version: "v1.1.2" } }) : { on: true },
    );
    await settle();
    await press("share-start-other");
    await press("share-start-turn-on");
    expect(text("share-start-failed-title")).toBe("Batonly can't share this version of Hermes yet");
    expect(text("share-start-failed-cause")).toBe(
      'You have Hermes v1.1.2. Batonly works with Hermes at commit b5f15a6d3188. Nothing was changed. You can still use a friend\'s agent: open "Use a friend\'s agent".',
    );
    expect(q("share-start-text")).toBeNull();
    expect(text("share-start-failed-fix")).toBe(CHECK_AGAIN);
    expect(q("share-start-program")).toBeNull();
    expect(q("share-start-other")).toBeNull();
    const buttons = q("share-start")!.querySelectorAll("button");
    expect([...buttons].map((b) => b.textContent?.trim())).toEqual([CHECK_AGAIN]);
    await press("share-start-failed-fix");
    expect(calls).toHaveBeenCalledTimes(2);
    expect(calls.mock.calls[1]).toEqual([false, "hermes"]);
  });

  it("a press with an unsupported OpenClaw says so, with Check again as the only control", async () => {
    const { calls } = start(async () => ({ shares: "openclaw", other: "hermes" }), async (_own, program) =>
      program === "openclaw" ? Promise.reject({ code: "share_nothing_ready", params: { runtime: "openclaw", version_problem: "openclaw_too_new", version: "2026.12.24" } }) : { on: true },
    );
    await settle();
    await press("share-start-turn-on");
    expect(calls.mock.calls[0]).toEqual([false, "openclaw"]);
    expect(text("share-start-failed-title")).toBe("Batonly can't share this version of OpenClaw yet");
    expect(text("share-start-failed-cause")).toBe(
      'You have OpenClaw 2026.12.24. Batonly works with OpenClaw 2026.11.3. Nothing was changed. You can still use a friend\'s agent: open "Use a friend\'s agent".',
    );
    expect(q("share-start-text")).toBeNull();
    expect(q("share-start-program")).toBeNull();
    expect(q("share-start-other")).toBeNull();
    expect([...q("share-start")!.querySelectorAll("button")].map((b) => b.textContent?.trim())).toEqual([CHECK_AGAIN]);
    await press("share-start-failed-fix");
    expect(calls.mock.calls[1]).toEqual([false, "openclaw"]);
  });

  it("keeps the program line and link for a failure that is not about a version", async () => {
    const { calls } = start(async () => BOTH, async (_own, program) =>
      program === "hermes" ? Promise.reject({ code: "share_nothing_ready", params: { runtime: "hermes" } }) : { on: true },
    );
    await settle();
    await press("share-start-other");
    await press("share-start-turn-on");
    expect(text("share-start-failed-title")).toBe("Hermes isn't set up yet");
    expect(q("share-start-text")).not.toBeNull();
    expect(text("share-start-program")).toContain(PROGRAM_LINE.hermes);
    await press("share-start-other");
    expect(q("share-start-failed")).toBeNull();
    expect(text("share-start-program")).toContain(PROGRAM_LINE.openclaw);
    await press("share-start-turn-on");
    expect(calls.mock.calls[1]).toEqual([false, "openclaw"]);
  });

  it("after a press that set up and stopped, the line is read again and goes once Rust says set up", async () => {
    const programs = vi.fn<() => Promise<Programs>>().mockResolvedValueOnce(BOTH).mockResolvedValue(null);
    const { calls } = start(programs, async () => ({ on: false, check: { ok: false, checks: [] } }));
    await settle();
    expect(q("share-start-program")).not.toBeNull();
    await press("share-start-turn-on");
    expect(calls.mock.calls[0]).toEqual([false, "openclaw"]);
    expect(programs).toHaveBeenCalledTimes(2);
    expect(q("share-start-program")).toBeNull();
    // The next press names no program: Rust keeps the one set up.
    await press("share-start-failed-fix");
    expect(calls.mock.calls[1]).toEqual([false]);
  });

  it("a failed step past the question reads the line again; Cancel does not", async () => {
    const programs = vi.fn<() => Promise<Programs>>().mockResolvedValue(BOTH);
    let code = "not_confirmed";
    start(programs, async () => Promise.reject({ code }));
    await settle();
    await press("share-start-turn-on");
    expect(programs).toHaveBeenCalledTimes(1);
    code = "install_failed";
    await press("share-start-turn-on");
    expect(programs).toHaveBeenCalledTimes(2);
    expect(q("share-start-program")).not.toBeNull();
  });

  it("choosing back from a failure keeps the keyboard on the link", async () => {
    start(async () => BOTH, async () => Promise.reject({ code: "share_nothing_ready", params: { runtime: "openclaw" } }));
    await settle();
    await press("share-start-turn-on");
    expect(q("share-start-failed")).not.toBeNull();
    q("share-start-other")!.focus();
    await press("share-start-other");
    expect(q("share-start-failed")).toBeNull();
    expect(document.activeElement).toBe(q("share-start-other"));
  });

  it("the link does nothing while a press is under way", async () => {
    let done: (t: TurnedOn) => void = () => {};
    start(async () => BOTH, () => new Promise<TurnedOn>((r) => (done = r)));
    await settle();
    await press("share-start-turn-on");
    expect((q("share-start-other") as HTMLButtonElement).disabled).toBe(true);
    q("share-start-other")!.click();
    await settle();
    expect(text("share-start-program")).toContain(PROGRAM_LINE.openclaw);
    done({ on: false, check: { ok: false, checks: [] } });
    await settle();
  });
});

describe("the ends of a press that keep the line", () => {
  it("are the question's own non-yes and a program not ready", async () => {
    const { KEEPS_PROGRAM_LINE, LEFT_AS_IT_WAS } = await import("../lib/shareStart");
    expect(KEEPS_PROGRAM_LINE).toEqual([...LEFT_AS_IT_WAS, "share_nothing_ready"]);
  });
});
