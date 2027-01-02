import { describe, expect, it } from "vitest";
// The friend's page's own line (C24, C37): the owner's short form must give the same figure.
import { tookText } from "../../../friend-page/src/card/piece-strings.mjs";
import { SIGN_IN_NEEDS_ATTENTION } from "./boxSetup";
import { allEmpty, causeLine, ownerGroups, sinceText, tookShort, type ActivityTaskLike } from "./ownerCards";

const NOW = Date.parse("2026-12-15T15:00:00");
const iso = (s: string) => new Date(Date.parse(s)).toISOString();

describe("tookShort (C46): the owner's short form, C24's figure", () => {
  it("reads as drawn", () => {
    expect(tookShort(10)).toBe("under 1 min");
    expect(tookShort(60)).toBe("1 min");
    expect(tookShort(12 * 60)).toBe("12 min");
    expect(tookShort(3600)).toBe("1 hr");
    expect(tookShort(3 * 3600)).toBe("3 hr");
    expect(tookShort(86400)).toBe("1 day");
    expect(tookShort(2 * 86400)).toBe("2 days");
    expect(tookShort(-1)).toBeNull();
    expect(tookShort(Number.NaN)).toBeNull();
  });

  it("gives the friend's page's figure for the same seconds", () => {
    for (const s of [0, 29, 30, 89, 90, 3569, 3570, 5399, 5400, 86399, 129599, 129600, 400000]) {
      const friend = tookText(s).replace(/^Done in /, "").replace(/\.$/, "");
      const figure = friend === "under a minute" ? "under 1 min" : friend
        .replace(/ minutes?$/, " min")
        .replace(/ hours?$/, " hr");
      expect(tookShort(s), `${s}s`).toBe(figure);
    }
  });
});

describe("causeLine (C46): only causes the code knows", () => {
  const t = (reason: string, more: Partial<ActivityTaskLike> = {}): ActivityTaskLike => ({
    task_id: "t",
    state: "TASK_STATE_CANCELED",
    reason,
    ...more,
  });
  it("words each known cause, Dee's words", () => {
    expect(causeLine(t("canceled_by_provider"))).toBe("You stopped it.");
    expect(causeLine(t("cap_spend", { spend_cap_usd: "0.50" }))).toBe("Stopped at the US$0.50 limit for one card.");
    expect(causeLine(t("cap_wall_clock", { wall_clock_cap_s: 3600 }))).toBe(
      "Stopped at the 60-minute limit for one card.",
    );
    expect(causeLine(t("approval_denied"))).toBe("You declined it.");
    expect(causeLine(t("interrupted"))).toBe("Your agent stopped before it finished.");
    expect(causeLine(t("sharing_paused"))).toBe("Your agent stopped before it finished.");
  });
  it("tells the owner a stopped card needs sign-in, using the existing sign-in words", () => {
    expect(causeLine(t("sign_in_required"))).toBe(SIGN_IN_NEEDS_ATTENTION);
  });
  it("names the person through personName, with the fallback", () => {
    expect(causeLine(t("approval_timeout", { requester_typed_name: "Maya" }))).toBe("Went back to Maya after a day.");
    expect(causeLine(t("approval_timeout", { requester_kind: "iphone" }))).toBe("Went back to the iPhone after a day.");
    expect(causeLine(t("approval_timeout"))).toBe("Went back to your friend after a day.");
    expect(causeLine(t("canceled_by_requester", { requester_typed_name: "Maya" }))).toBe("Maya took it back.");
    expect(causeLine(t("canceled_by_requester", { requester_kind: "ipad" }))).toBe("The iPad took it back.");
    expect(causeLine(t("canceled_by_requester"))).toBe("Your friend took it back.");
  });
  it("says nothing for a cause it cannot tell, or a limit it cannot read", () => {
    // key_* are mostly the friend's key, and peer_unpaired is a removal and a leaving alike: no line.
    for (const r of ["peer_unpaired", "key_limit", "key_expired", "key_revoked", "runtime_error", "upstream_budget", "", "made_up"]) {
      expect(causeLine(t(r))).toBeNull();
    }
    expect(causeLine(t("cap_spend", { spend_cap_usd: "1" }))).toBe("Stopped at the US$1.00 limit for one card.");
    expect(causeLine(t("cap_spend", { spend_cap_usd: "0.005" }))).toBeNull();
    expect(causeLine(t("cap_spend"))).toBeNull();
    expect(causeLine(t("cap_spend", { spend_cap_usd: "lots" }))).toBeNull();
    expect(causeLine(t("cap_wall_clock", { wall_clock_cap_s: 90 }))).toBeNull();
  });
});

describe("ownerGroups (C46): whose hand each card is in", () => {
  it("sorts the approvals and the activity into the three groups", () => {
    const g = ownerGroups(
      [
        {
          task_id: "h1",
          text: "Check the contract",
          parts: [{ type: "text" }, { type: "file", name: "contract.pdf" }, { type: "file", name: " " }],
          card_name: "Check a contract",
          requester_kind: "iphone",
        },
      ],
      {
        running: [{ task_id: "r1", state: "TASK_STATE_WORKING", started_at: iso("2026-12-15T14:20:00"), card_name: "Calm tone" }],
        recent: [
          {
            task_id: "d1",
            state: "TASK_STATE_COMPLETED",
            started_at: iso("2026-12-15T13:00:00"),
            ended_at: iso("2026-12-15T13:12:00"),
            requester_typed_name: "Maya",
          },
          { task_id: "s1", state: "TASK_STATE_CANCELED", reason: "canceled_by_provider", ended_at: iso("2026-12-15T09:00:00") },
          { task_id: "y1", state: "TASK_STATE_COMPLETED", ended_at: iso("2026-12-14T23:00:00") },
        ],
      },
      NOW,
      "en-GB",
    );
    expect(g.hand).toEqual([
      {
        taskId: "h1",
        person: expect.objectContaining({ start: "An iPhone" }),
        cardName: "Check a contract",
        text: "Check the contract",
        files: ["contract.pdf"],
      },
    ]);
    expect(g.agent).toEqual([
      { taskId: "r1", person: expect.objectContaining({ start: "A friend" }), cardName: "Calm tone", since: "since 14:20" },
    ]);
    // Yesterday's card is not "Finished today".
    expect(g.finished.map((f) => [f.taskId, f.mark, f.took, f.cause])).toEqual([
      ["d1", "Done", "12 min", null],
      ["s1", "Stopped", null, "You stopped it."],
    ]);
    expect(allEmpty(g)).toBe(false);
  });

  it("shows no card name where the connector gave none, never a code", () => {
    const g = ownerGroups([{ task_id: "h", text: "x", card_name: "  " }], null, NOW);
    expect(g.hand[0]?.cardName).toBeNull();
  });

  it("is all empty with nothing in any group", () => {
    expect(allEmpty(ownerGroups([], { running: [], recent: [] }, NOW))).toBe(true);
    expect(allEmpty(ownerGroups([], null, NOW))).toBe(true);
  });

  it("leaves out a pass refused at the door, and shows a card taken up again once", () => {
    const g = ownerGroups([], {
      running: [{ task_id: "again", state: "TASK_STATE_WORKING" }],
      recent: [
        { task_id: "door", state: "TASK_STATE_REJECTED", reason: "sharing_paused", ended_at: iso("2026-12-15T10:00:00") },
        { task_id: "no", state: "TASK_STATE_REJECTED", reason: "approval_denied", ended_at: iso("2026-12-15T10:00:00") },
        { task_id: "again", state: "TASK_STATE_FAILED", reason: "interrupted", ended_at: iso("2026-12-15T10:00:00") },
      ],
    }, NOW);
    expect(g.finished.map((f) => [f.taskId, f.cause])).toEqual([["no", "You declined it."]]);
    expect(g.agent.map((a) => a.taskId)).toEqual(["again"]);
  });

  it("has no time before the agent took the card", () => {
    expect(sinceText(null)).toBeNull();
    expect(sinceText("not a time")).toBeNull();
  });
});

it("only identifies a startup refusal on a failed card with the connector's explicit marker", () => {
  const failed = { task_id: "one", state: "TASK_STATE_FAILED", reason: "runtime_error", ended_at: new Date(NOW).toISOString() };
  const recent = [
    { ...failed, box_probe_failed: true },
    { ...failed, task_id: "generic" },
    { ...failed, task_id: "auth", reason: "sign_in_required" },
    { ...failed, task_id: "done", state: "TASK_STATE_COMPLETED", box_probe_failed: true },
  ];
  const { finished } = ownerGroups([], { recent }, NOW);
  expect(finished.filter((r) => r.startCheckFailed).map((r) => r.taskId)).toEqual(["one"]);
  expect(finished[0]?.cause).toContain("didn’t start");
  expect(finished[1]?.cause).toBeNull();
  expect(finished[2]?.cause).toBe(SIGN_IN_NEEDS_ATTENTION);
});
