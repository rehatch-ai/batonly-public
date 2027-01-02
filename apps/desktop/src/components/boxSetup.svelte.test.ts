// @vitest-environment happy-dom
//
// Phase 3, slice X10: the owner's setup-once screen. The approved
// sharing-step words and tick are exact; every skill starts off and only
// switched-on skills are copied; the one-time sign-in goes through the
// sign-in interface; "Continue" is gated on every step; after it finishes
// nothing is asked per task. No real box is needed.

import { flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  COMPLETE_LINE,
  COMPLETE_TITLE,
  NO_AGENT,
  READ_FAILED,
  SHARING_STEP_TICK,
  SHARING_STEP_WORDS,
  SIGN_IN_LINE,
  SIGN_IN_NEEDS_ATTENTION,
  SIGN_IN_READY,
  SIGN_IN_STARTING,
  SIGN_IN_UNAVAILABLE,
  SKILLS_LINE,
  SWITCH_FAILED,
  TICK_FAILED,
  errorLine,
  type BoxSetupBlocker,
  type BoxSetupView,
} from "../lib/boxSetup";
import BoxSetup from "./BoxSetup.svelte";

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

function base(over: Partial<BoxSetupView> = {}): BoxSetupView {
  return {
    complete: false,
    agent: { kind: "claude-code", version: "2.1.358", supported: true },
    find_error: null,
    skills: [
      { name: "notes", label: "Notes", description: "", enabled: false, available: true },
      { name: "calendar", label: "Calendar", description: "", enabled: false, available: true },
    ],
    skills_error: null,
    sign_in: { state: "signed_out", error: null },
    accepted: false,
    words_version: 2,
    blockers: ["not_accepted", "sign_in_required"],
    can_continue: false,
    completed: null,
    record_error: null,
    ...over,
  };
}

const ORDER: BoxSetupBlocker[] = [
  "record_unreadable",
  "find_failed",
  "no_agent",
  "agent_not_supported",
  "skills_failed",
  "not_accepted",
  "sign_in_failed",
  "sign_in_required",
];

function recalc(now: BoxSetupView): BoxSetupView {
  const blockers: BoxSetupBlocker[] = [];
  if (!now.agent) blockers.push("no_agent");
  else if (!now.agent.supported) blockers.push("agent_not_supported");
  else {
    if (now.skills_error) blockers.push("skills_failed");
    if (now.sign_in.error) blockers.push("sign_in_failed");
    else if (now.sign_in.state !== "signed_in") blockers.push("sign_in_required");
  }
  if (!now.accepted) blockers.push("not_accepted");
  now.blockers = ORDER.filter((b) => blockers.includes(b));
  now.can_continue = blockers.length === 0 && !now.complete;
  return now;
}

function fake(start: BoxSetupView = base()) {
  let now = structuredClone(start);
  const f = {
    now: () => recalc(structuredClone(now)),
    read: vi.fn(async () => recalc(structuredClone(now))),
    accept: vi.fn(async (accepted: boolean, version: number) => {
      if (version !== now.words_version) throw { code: "words_changed" };
      now.accepted = accepted;
      return recalc(structuredClone(now));
    }),
    setSkill: vi.fn(async (name: string, on: boolean) => {
      const skill = now.skills.find((s) => s.name === name);
      if (!skill) throw { code: "skill_failed" };
      if (on && !skill.available) throw { code: "skill_failed" };
      skill.enabled = on;
      return recalc(structuredClone(now));
    }),
    signIn: vi.fn(async () => {
      if (now.sign_in.error) throw { code: now.sign_in.error.code };
      now.sign_in = { state: "signed_in", error: null };
      return recalc(structuredClone(now));
    }),
    finish: vi.fn(async () => {
      const view = recalc(structuredClone(now));
      if (!view.can_continue) throw { code: "not_accepted" };
      now.complete = true;
      now.can_continue = false;
      now.blockers = [];
      now.completed = {
        agent: now.agent!.kind,
        version: now.agent!.version,
        words_version: now.words_version,
      };
      return structuredClone(now);
    }),
  };
  return f;
}

async function open(f = fake()) {
  for (const c of mounted) void unmount(c);
  mounted = [];
  flushSync();
  document.body.innerHTML = "";
  mounted.push(
    mount(BoxSetup, {
      target: document.body,
      props: {
        read: f.read,
        accept: f.accept,
        setSkill: f.setSkill,
        signIn: f.signIn,
        finish: f.finish,
      },
    }),
  );
  await settle();
  return f;
}

function press(el: HTMLElement | null) {
  el!.click();
  flushSync();
}

function ready(): BoxSetupView {
  return base({
    accepted: true,
    sign_in: { state: "signed_in", error: null },
    blockers: [],
    can_continue: true,
  });
}

describe("setup once screen", () => {
  it("shows the exact approved sharing-step words and tick, with skills off by default", async () => {
    expect(SHARING_STEP_WORDS).toBe(
      "Your agent works for your friend on your computer, in a closed-off space, using your sign-in. A friend's task can get to the sign-in your agent uses and might use your account's connections. Share only with someone you trust. A personal subscription is meant for your own use.",
    );
    expect(SHARING_STEP_TICK).toBe("I understand, and I choose to share.");
    await open();
    expect(text("box-setup-words")).toBe(SHARING_STEP_WORDS);
    expect(text("box-setup-tick-text")).toBe(SHARING_STEP_TICK);
    expect((q("box-setup-tick") as HTMLInputElement).checked).toBe(false);
    expect(text("box-setup-agent-found")).toBe("Claude Code");
    expect(text("box-setup-skills-line")).toBe(SKILLS_LINE);
    const switches = all("box-setup-skill") as HTMLInputElement[];
    expect(switches.map((s) => s.checked)).toEqual([false, false]);
  });

  it.each<BoxSetupBlocker>([
    "no_agent",
    "agent_not_supported",
    "find_failed",
    "skills_failed",
    "not_accepted",
    "sign_in_failed",
    "sign_in_required",
  ])("keeps Continue off while %s blocks it", async (blocker) => {
    const view = { ...base(), blockers: [blocker], can_continue: false };
    const f = fake(view);
    f.read.mockImplementation(async () => structuredClone(view));
    await open(f);
    expect((q("box-setup-continue") as HTMLButtonElement).disabled).toBe(true);
    expect(q("box-setup-screen")!.dataset.blockers).toBe(blocker);
  });

  it("turns Continue on only when every step is ready", async () => {
    await open();
    expect((q("box-setup-continue") as HTMLButtonElement).disabled).toBe(true);
    expect(q("box-setup-screen")!.dataset.canContinue).toBe("false");
    await open(fake(ready()));
    expect((q("box-setup-continue") as HTMLButtonElement).disabled).toBe(false);
    expect(q("box-setup-screen")!.dataset.canContinue).toBe("true");
  });

  it("ticks the one box for the current words version and puts it back if saving failed", async () => {
    const f = await open();
    press(q("box-setup-tick"));
    await settle();
    expect(f.accept).toHaveBeenCalledWith(true, 2);
    expect((q("box-setup-tick") as HTMLInputElement).checked).toBe(true);
    expect(q("box-setup-tick-failed")).toBeNull();

    const g = fake();
    g.accept.mockRejectedValueOnce({ code: "words_changed" });
    await open(g);
    press(q("box-setup-tick"));
    await settle();
    expect((q("box-setup-tick") as HTMLInputElement).checked).toBe(false);
    expect(text("box-setup-tick-failed")).toBe(TICK_FAILED);
  });

  it("switches skills on, keeps unavailable ones off, and puts a failed switch back", async () => {
    const view = base({
      skills: [
        { name: "notes", label: "Notes", description: "", enabled: false, available: true },
        { name: "locked", label: "Locked", description: "", enabled: false, available: false, why: "unsafe" },
      ],
    });
    const f = await open(fake(view));
    const switches = all("box-setup-skill") as HTMLInputElement[];
    press(switches[0]!);
    await settle();
    expect(f.setSkill).toHaveBeenCalledWith("notes", true);
    expect((all("box-setup-skill")[0] as HTMLInputElement).checked).toBe(true);
    expect((all("box-setup-skill")[1] as HTMLInputElement).checked).toBe(false);
    expect((all("box-setup-skill")[1] as HTMLInputElement).disabled).toBe(true);
    expect(q("box-setup-skill-unavailable")).not.toBeNull();

    f.setSkill.mockRejectedValueOnce({ code: "skill_failed" });
    press(all("box-setup-skill")[0]!);
    await settle();
    expect((all("box-setup-skill")[0] as HTMLInputElement).checked).toBe(true);
    expect(text("box-setup-skill-failed")).toBe(SWITCH_FAILED);
  });

  it("starts the one-time sign-in and shows each sign-in state and error", async () => {
    const f = await open();
    expect(text("box-setup-sign-in-line")).toBe(SIGN_IN_LINE);
    expect(text("box-setup-sign-in-button")).toBe("Sign in");
    press(q("box-setup-sign-in-button"));
    await settle();
    expect(f.signIn).toHaveBeenCalledTimes(1);
    expect(text("box-setup-sign-in-ready")).toBe(SIGN_IN_READY);
    expect(q("box-setup-sign-in-button")).toBeNull();

    await open(fake(base({ sign_in: { state: "signing_in", error: null } })));
    expect(text("box-setup-sign-in-starting")).toBe(SIGN_IN_STARTING);
    expect(q("box-setup-sign-in-button")).toBeNull();

    await open(fake(base({ sign_in: { state: "needs_attention", error: null } })));
    expect(text("box-setup-sign-in-attention")).toBe(SIGN_IN_NEEDS_ATTENTION);
    expect(text("box-setup-sign-in-button")).toBe("Sign in");

    await open(fake(base({ sign_in: { state: null, error: { code: "no_real_box" } } })));
    expect(text("box-setup-sign-in-error")).toBe(SIGN_IN_UNAVAILABLE);
    expect(text("box-setup-sign-in-button")).toBe("Try again");
  });

  it("keeps Sign in visible when a damaged credential reads as signed out", async () => {
    await open(
      fake(
        base({
          sign_in: { state: "signed_out", error: null },
          blockers: ["not_accepted", "sign_in_required"],
          can_continue: false,
        }),
      ),
    );
    expect(q("box-setup-sign-in-ready")).toBeNull();
    expect(text("box-setup-sign-in-line")).toBe(SIGN_IN_LINE);
    expect(text("box-setup-sign-in-button")).toBe("Sign in");
    expect(q("box-setup-continue")?.hasAttribute("disabled")).toBe(true);
  });

  it("shows a sign-in start failure in the app's words", async () => {
    const f = await open();
    f.signIn.mockRejectedValueOnce({ code: "no_real_box" });
    press(q("box-setup-sign-in-button"));
    await settle();
    expect(text("box-setup-sign-in-failed")).toBe(SIGN_IN_UNAVAILABLE);
  });

  it("legacy record missing program is not all-set, shows Continue, and finishes on rewrite", async () => {
    const legacy = base({
      accepted: true,
      sign_in: { state: "signed_in", error: null },
      blockers: [],
      can_continue: true,
    });
    const f = await open(fake(legacy));
    expect(q("box-setup-complete")).toBeNull();
    expect(document.getElementById("box-setup-title")?.textContent).not.toBe(COMPLETE_TITLE);
    expect((q("box-setup-continue") as HTMLButtonElement).disabled).toBe(false);
    expect((q("box-setup-tick") as HTMLInputElement).checked).toBe(true);
    expect(q("box-setup-sign-in-ready")).not.toBeNull();
    press(q("box-setup-continue"));
    await settle();
    expect(f.finish).toHaveBeenCalledTimes(1);
    expect(document.getElementById("box-setup-title")?.textContent).toBe(COMPLETE_TITLE);
    expect(q("box-setup-screen")).toBeNull();
  });
  it("finishes once on Continue and shows the completed screen with no more setup", async () => {
    const f = await open(fake(ready()));
    press(q("box-setup-continue"));
    await settle();
    expect(f.finish).toHaveBeenCalledTimes(1);
    expect(document.getElementById("box-setup-title")?.textContent).toBe(COMPLETE_TITLE);
    expect(text("box-setup-complete-line")).toBe(COMPLETE_LINE);
    expect(text("box-setup-complete-line")).toBe("Sharing is set up.");
    expect(text("box-setup-complete-agent")).toBe("Claude Code");
    expect(q("box-setup-tick")).toBeNull();
    expect(q("box-setup-continue")).toBeNull();
    expect(q("box-setup-skill")).toBeNull();
  });

  it("says why Continue was refused when it fails", async () => {
    const f = await open(fake(ready()));
    f.finish.mockRejectedValueOnce({ code: "save_failed" });
    press(q("box-setup-continue"));
    await settle();
    expect(text("box-setup-continue-failed")).toBe(errorLine("save_failed"));
    expect(q("box-setup-screen")).not.toBeNull();
  });

  it("shows find, unsupported, no-agent and skills errors with a retry", async () => {
    await open(fake(base({ agent: null, find_error: { code: "find_failed" }, skills: [] })));
    expect(text("box-setup-agent-error")).toBe(errorLine("find_failed"));
    press(q("box-setup-agent-retry"));
    await settle();

    await open(fake(base({ agent: null, skills: [] })));
    expect(text("box-setup-agent-error")).toBe(NO_AGENT);

    const unsupported = { kind: "claude-code" as const, version: "2.1.357", supported: false };
    await open(fake(base({ agent: unsupported })));
    expect(text("box-setup-agent-unsupported")).toBe("Batonly couldn't check your agent. Check it and try again.");

    await open(fake(base({ skills: [], skills_error: { code: "skills_failed" } })));
    expect(text("box-setup-skills-error")).toBe(errorLine("skills_failed"));
    expect(q("box-setup-skills-retry")).not.toBeNull();
  });

  it("rechecks an unreadable installation without signing in again or changing the owner’s choices", async () => {
    const f = await open(fake(base({
      recovery_agent: "codex",
      agent: { kind: "codex", version: "0.181.0", supported: false },
      accepted: true,
    })));
    expect(text("box-setup-agent-unsupported")).toBe("Batonly couldn't check your agent. Check it and try again.");
    expect(text("box-setup-agent-retry")).toBe("Try again");
    const tick = q("box-setup-tick") as HTMLInputElement;
    expect(tick.checked && tick.disabled).toBe(true);
    press(tick);
    await settle();
    expect(f.accept).not.toHaveBeenCalled();
    expect(tick.checked).toBe(true);
    expect(q("box-setup-sign-in-button")).toBeNull();
    expect((q("box-setup-continue") as HTMLButtonElement).disabled).toBe(true);
    f.read.mockResolvedValueOnce({
      ...ready(),
      recovery_agent: "codex",
      agent: { kind: "codex", version: "0.180.0", supported: true },
    });
    press(q("box-setup-agent-retry"));
    await settle();
    expect(text("box-setup-agent-found")).toBe("Codex");
    expect(text("box-setup-recheck")).toBe("Press Continue. If sharing is on, turn it off and on again.");
    expect((q("box-setup-tick") as HTMLInputElement).disabled).toBe(true);
    expect((q("box-setup-tick") as HTMLInputElement).checked).toBe(true);
    expect((q("box-setup-continue") as HTMLButtonElement).disabled).toBe(false);
    expect(f.signIn).not.toHaveBeenCalled();
    expect(f.finish).not.toHaveBeenCalled();
  });

  it("shows a read failure and retries", async () => {
    const f = fake();
    f.read.mockRejectedValueOnce(new Error("no state"));
    await open(f);
    expect(text("box-setup-read-error")).toBe(READ_FAILED);
    press(q("box-setup-retry"));
    await settle();
    expect(q("box-setup-screen")).not.toBeNull();
  });
});
