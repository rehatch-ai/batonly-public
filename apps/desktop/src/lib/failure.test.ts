import { describe, expect, it } from "vitest";
import { FIX_LABELS, FRIEND_SLIP_CODES, failureDetails, failureFor, friendSlip, friendSlipOfCode, needsFixingFailure, startFailure } from "./failure";
import { AGAIN_UNKNOWN_LINE, againErrorText, flowErrorText, UNKNOWN_STEP_LINE } from "./shareFlow";
import { setupErrorText } from "./shareSetup";

describe("the failure pattern (#1451)", () => {
  const codes = ["openclaw_config_missing", "openclaw_gateway_not_answering", "connector_needs_update", "start_failed", "start_timed_out", "sharing_not_running", "store_unopenable", "link_expired_or_used", "pair_ended", "skill_not_switched_on", "unknown"];

  it("gives every code a title, a cause sentence and a fix with a button label", () => {
    for (const c of codes) {
      const f = failureFor(c);
      expect(f.title, c).not.toBe("");
      expect(f.cause, c).not.toBe("");
      expect(f.fix.label, c).toBe(FIX_LABELS[f.fix.action]);
    }
  });

  it("names the stops the owner screens reach: OpenClaw not running, a link that ran out, a skill that could not be switched on", () => {
    expect(failureFor("openclaw_gateway_not_answering").title).toBe("OpenClaw isn't answering");
    expect(failureFor("link_expired_or_used").title).toBe("This link no longer works");
    expect(failureFor("skill_unknown").title).toBe("Couldn't switch on this skill");
    expect(failureFor("skill_denied", { skill: "Trip planner" }).title).toBe("Couldn't switch on Trip planner");
    expect(failureFor("pair_cancelled").title).toBe("Joining stopped");
  });

  it("names a store that could not be opened with Dee's words, offers Copy details, and holds no path (#1573)", () => {
    const f = startFailure("store_unopenable");
    expect(f.code).toBe("store_unopenable");
    expect(f.title).toBe("Sharing couldn't start");
    expect(f.cause).toBe(
      "Batonly couldn't open its own files. Another program may be using one, or this account may not be allowed to open them. If it keeps happening, copy the details for whoever helps you.",
    );
    expect(f.fix).toEqual({ action: "check_again", label: "Check again" });
    expect(f.unknown).toBe(true); // "Copy details" is offered
    for (const text of [f.title, f.cause, failureDetails(f.code)]) {
      expect(text).not.toMatch(/[\\/]|\.sqlite|owns/i);
    }
    expect(failureDetails(f.code)).toBe("Batonly stopped at: store_unopenable");
  });

  it("says an older sharing component must be updated, and why, without jargon", () => {
    const f = failureFor("connector_needs_update");
    expect(f.title).toBe("Sharing couldn't start");
    expect(f.cause).toBe(
      "The part of Batonly that shares your agent is older than this app and doesn't know the current Beta Terms, so sharing can't start. Run batonly update in a terminal, then restart sharing, and check again.",
    );
    expect(f.fix).toEqual({ action: "check_again", label: "Check again" });
    expect(f.unknown).toBe(false);
    expect(f.cause).toContain("batonly update");
    expect(f.cause).toContain("restart sharing");
    expect(failureDetails(f.code)).toBe("Batonly stopped at: connector_needs_update");
  });

  it("never says only 'ask for help', and never tells the person to type a command", () => {
    for (const c of codes) {
      const f = failureFor(c);
      const text = `${f.title} ${f.cause}`;
      expect(text, c).not.toMatch(/ask for help/i);
      if (c === "connector_needs_update") continue; // the one command this fix says to run (batonly update)
      expect(text, c).not.toMatch(/`|batonly [a-z]+ |connector /);
    }
  });

  it("a code nobody has words for says so and offers Copy details", () => {
    const f = failureFor("some_new_code_zz");
    expect(f.unknown).toBe(true);
    expect(f.fix.action).toBe("copy_details");
    expect(failureFor(null).unknown).toBe(true);
    // The code it was made for stays, cleaned, so "Copy details" has something to copy.
    expect(failureFor("some_new_code_zz").code).toBe("some_new_code_zz");
    expect(failureFor("a b/c\\d").code).toBe("abcd");
    expect(failureFor(null).code).toBe("unknown");
    expect(failureDetails(failureFor("some_new_code_zz").code)).toBe("Batonly stopped at: some_new_code_zz");
    expect(failureFor("constructor").unknown).toBe(true);
  });

  it("the fix can be set by the screen, the words stay", () => {
    const f = startFailure("openclaw_config_missing", "keep_sharing");
    expect(f.fix.label).toBe("Keep sharing");
    expect(f.cause).toBe("There's nothing to share until OpenClaw is set up on this computer.");
    expect(startFailure(null).cause).toBe("It may still be starting. Check again in a minute.");
  });

  it("a failing check names what needs fixing and gives the fix; a line with no words offers Copy details", () => {
    const f = needsFixingFailure(["A.", "B."], ["x", "y"], { undescribed: false });
    expect(f.cause).toBe("A. B.");
    expect(f.fix.label).toBe("Check again");
    expect(f.unknown).toBe(false);
    expect(needsFixingFailure(["A."], ["x"], { undescribed: true }).unknown).toBe(true);
  });

  it("Copy details copies a code only", () => {
    expect(failureDetails("pair_ended")).toBe("Batonly stopped at: pair_ended");
    expect(failureDetails("a b/c\\d\n/Users/sam/key")).toBe("Batonly stopped at: abcdUserssamkey");
    expect(failureDetails(null)).toBe("Batonly stopped at: unknown");
  });

  it("the steps with no words of their own say so and keep no 'Nothing was shared' where sharing may be on", () => {
    expect(flowErrorText({ code: "zzz" })).toBe(UNKNOWN_STEP_LINE);
    expect(setupErrorText({ code: "zzz" })).not.toMatch(/ask for help/i);
    expect(UNKNOWN_STEP_LINE).not.toContain("Nothing was shared");
    expect(UNKNOWN_STEP_LINE).not.toMatch(/ask for help/i);
    expect(UNKNOWN_STEP_LINE).toBe("Batonly couldn't finish this and can't tell why. Try again, or copy the details for whoever helps you.");
    expect(againErrorText({ code: "zzz" })).toBe(AGAIN_UNKNOWN_LINE);
    expect(AGAIN_UNKNOWN_LINE).not.toMatch(/ask for help/i);
  });
});

describe("the friend's slips (C16, C17, C36)", () => {
  it("are Dee's words of 13 Dec, with the owner's name", () => {
    expect(friendSlip("agent_stopped", "Sam")).toBe("Sam's agent stopped before it finished. Pass the card again.");
    expect(friendSlip("agent_key_failed", "Sam")).toBe("Sam's agent can't work right now. Its AI account needs topping up or renewing, and Sam has a notice about it.");
    expect(friendSlip("agent_lent", "Sam")).toBe("Sam's agent is lent to someone else right now. Sam has a notice about it. Open this link again later.");
  });
  it("every slip code has one, and another code has none (the page decides; C51 adds the rest)", () => {
    for (const c of FRIEND_SLIP_CODES) expect(friendSlip(c, "Sam")).not.toBeNull();
    expect(friendSlip("agent_restarted", "Sam")).toBeNull();
    for (const c of FRIEND_SLIP_CODES) expect(friendSlip(c, "Sam")).not.toMatch(/restarted|Nothing was shared/);
  });
});

describe("the friend's slips when the owner's key or the price list stops cards (C16 part 4)", () => {
  it("are Dee's words, with the owner's name and in the \"Your friend's\" form", () => {
    expect(friendSlip("agent_cannot_check", "Sam")).toBe("Sam's agent can't work right now. Sam has a notice about it.");
    expect(friendSlip("agent_cannot_check", null)).toBe("Your friend's agent can't work right now. Your friend has a notice about it.");
    expect(friendSlip("agent_key_failed", null)).toBe(
      "Your friend's agent can't work right now. Its AI account needs topping up or renewing, and your friend has a notice about it.",
    );
  });
  it("only the slips Dee wrote a nameless form for have one", () => {
    expect(friendSlip("agent_stopped", null)).toBeNull();
    expect(friendSlip("agent_lent", null)).toBeNull();
  });
  it("a card's connector code picks its slip; any other code none", () => {
    expect(friendSlipOfCode("friends_key_failed")).toBe("agent_key_failed");
    expect(friendSlipOfCode("friends_route_unset")).toBe("agent_cannot_check");
    for (const c of ["runtime_error", "", null, undefined]) expect(friendSlipOfCode(c)).toBeNull();
  });
});

describe("a removal on the owner's remembered yes failed at the start of sharing (C61)", () => {
  it("is 'Sharing couldn't start' with #1516's failure text, nothing changed, and Check again", async () => {
    const { startErrorCode, SETTINGS_NOT_REMOVED } = await import("./failure");
    const code = startErrorCode({ code: SETTINGS_NOT_REMOVED, settings: ["plugins.entries.codex", "tools.profile", "evil"] });
    expect(code).toBe("openclaw_settings_not_removed.plugins.entries.codex,tools.profile");
    // Whatever button the screen asks for, Dee's is Check again.
    const f = startFailure(code, "keep_sharing");
    expect(f.title).toBe("Sharing couldn't start");
    expect(f.cause).toBe(
      "Batonly couldn't remove the settings, and OpenClaw is as it was. Try again, or remove them in OpenClaw yourself, then check again: the settings of its Codex plugin, and one other setting. Batonly hasn't changed anything.",
    );
    expect(f.fix).toEqual({ action: "check_again", label: "Check again" });
    expect(f.unknown).toBe(false);
    expect(f.cause).not.toContain("/");
    const one = startFailure(startErrorCode({ code: SETTINGS_NOT_REMOVED, settings: ["tools.profile"] }));
    expect(one.cause).toContain("Batonly couldn't remove the setting, and OpenClaw is as it was.");
    // No known name: the code alone, which has no words of its own.
    expect(startErrorCode({ code: SETTINGS_NOT_REMOVED, settings: ["x"] })).toBe(SETTINGS_NOT_REMOVED);
    expect(startErrorCode({ code: "other" })).toBe("other");
    expect(startErrorCode(null)).toBeNull();
  });
});
