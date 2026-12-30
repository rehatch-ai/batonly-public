// @vitest-environment happy-dom
//
// #45: every "Something else" card the friend started keeps its own row, whatever its last step was, until it was
// taken back or its 30 days are over. The page's list and table, mounted as the app mounts them.
import { afterEach, describe, expect, it, vi } from "vitest";
import { mountFriendPage, type PageChannel } from "./friendPage";
import { createListState, mineRows, step } from "../../../friend-page/src/list/list-model.mjs";

vi.mock("./api", () => ({ api: { openBetaTerms: vi.fn(async () => {}) } }));

const SE = "something-else";
const now = Date.now();
const ago = (ms: number) => new Date(now - ms).toISOString();
const HOUR = 3600_000;
const DAY = 24 * HOUR;
const task = (id: string, state: string, age: number, more: Record<string, unknown> = {}) => ({
  id,
  cardId: SE,
  title: "",
  hand: "friend",
  state,
  reason: null,
  cause: null,
  question: null,
  versions: [],
  since: ago(age),
  ...more,
});

function setup() {
  let listener: (m: Record<string, unknown>) => void = () => {};
  const channel: PageChannel = {
    send: () => {},
    subscribe: (l) => {
      listener = l;
      return () => {};
    },
    stop: () => {},
  };
  const root = document.createElement("div");
  document.body.append(root);
  const page = mountFriendPage(root, {
    ownerName: "Sam",
    sixWordPair: false,
    channel,
    store: { get: async () => undefined, put: async () => {} },
    newId: () => "page-1",
    now: () => now,
  });
  listener({ type: "presence", reachable: true, sharingOn: true, paused: false, ownerName: "Sam" });
  listener({ type: "cards", ownerName: "Sam", cards: [{ id: "trip", title: "Plan a trip", sentence: [{ text: "Plan a trip." }] }], somethingElse: true });
  return { root, page, emit: (m: Record<string, unknown>) => listener(m) };
}

const settle = () => new Promise((r) => setTimeout(r, 0));
const rows = (root: HTMLElement) => Array.from(root.querySelectorAll<HTMLButtonElement>("button.mine-row-button"));

afterEach(() => {
  document.body.replaceChildren();
});

describe("Something else rows in the app's list", () => {
  it("keeps an older row for each last step and opens its own task", async () => {
    const cases: Array<[string, Record<string, unknown>]> = [
      ["not_done", { hand: "friend", cause: { code: "agent_failed" } }],
      ["working", { hand: "agent" }],
      ["awaiting_owner", { hand: "owner" }],
      ["question", { hand: "friend", question: "Which day?" }],
      ["waiting", { hand: "friend", reason: "owner_off" }],
    ];
    for (const [state, more] of cases) {
      const { root, page, emit } = setup();
      emit({ type: "tasks", tasks: [task("se-old", state, 2 * HOUR, more), task("se-new", "done", HOUR)] });
      await settle();
      expect(rows(root).length, state).toBe(2);
      emit({ type: "tasks", tasks: [task("se-old", state, 2 * HOUR, more), task("se-new", "done", HOUR), task("se-3", "done", 30 * 60_000)] });
      await settle();
      expect(rows(root).length, state).toBe(3);
      page.stop();
      document.body.replaceChildren();
    }
  });

  it("shows an old hidden not done card again and opens its last good task", async () => {
    const { root, page, emit } = setup();
    const old = task("se-old", "not_done", 3 * HOUR, {
      cause: { code: "agent_failed" },
      versions: [{ n: 1, title: "Your answer", text: "Last good result.", tookSeconds: 60 }],
    });
    emit({ type: "tasks", tasks: [old, task("se-new", "done", HOUR)] });
    await settle();
    expect(rows(root).length).toBe(2);
    rows(root)[1]!.click();
    await settle();
    expect(root.querySelector(".hands-heading")?.textContent).toBe("Back with you: not done");
    expect(root.querySelector(".hands-slip-text")?.textContent).toBe("Sam's agent couldn't finish this card.");

    const s = step(step(createListState({ ownerName: "Sam" }), { type: "cards", ownerName: "Sam", cards: [], somethingElse: true }), { type: "tasks", tasks: [old, task("se-new", "done", HOUR)] });
    const list = mineRows(s, { now }) as Array<{ id: string }>;
    expect(list.map((r) => r.id)).toEqual(["se-new", "se-old"]);
    expect((s.mine["se-old"] as { versions: Array<{ text: string }> }).versions[0]!.text).toBe("Last good result.");
    page.stop();
  });

  it("leaves out taken back cards and cards more than 30 days old", async () => {
    const { root, page, emit } = setup();
    emit({ type: "tasks", tasks: [
      task("se-taken", "taken_back", HOUR),
      task("se-old", "not_done", 31 * DAY, { cause: { code: "agent_failed" } }),
      task("se-live", "working", 30 * 60_000, { hand: "agent" }),
    ] });
    await settle();
    expect(rows(root).map((b) => b.getAttribute("data-card"))).toEqual([SE]);
    page.stop();
  });
});
