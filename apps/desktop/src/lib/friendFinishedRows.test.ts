// @vitest-environment happy-dom
//
// Steerer's final rule: every finished piece keeps its own row for 30 days, for all cards, and an unfinished pass adds
// its own row on top (no one-row-a-card rule). The page's list mounted as the app mounts it.
import { afterEach, describe, expect, it, vi } from "vitest";
import { mountFriendPage, type PageChannel } from "./friendPage";

vi.mock("./api", () => ({ api: { openBetaTerms: vi.fn(async () => {}) } }));

const now = Date.now();
const ago = (ms: number) => new Date(now - ms).toISOString();
const HOUR = 3600_000;
const DAY = 24 * HOUR;
const task = (id: string, state: string, age: number, more: Record<string, unknown> = {}) => ({
  id,
  cardId: "trip",
  title: "Plan a trip",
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

describe("Finished rows in the app's list", () => {
  it("keeps both finished passes and the newer unfinished pass for an offered card", async () => {
    const { root, page, emit } = setup();
    emit({ type: "tasks", tasks: [
      task("p1", "done", 3 * HOUR),
      task("p2", "done", 2 * HOUR),
      task("p3", "working", HOUR, { hand: "agent" }),
    ] });
    await settle();
    expect(rows(root).length).toBe(3);
    rows(root)[2]!.click();
    await settle();
    expect(root.querySelector(".hands-heading")?.textContent).toBe("Back with you");
    page.stop();
  });

  it("shows an old finished result again behind a newer not done pass", async () => {
    const { root, page, emit } = setup();
    emit({ type: "tasks", tasks: [
      task("old-done", "done", 3 * HOUR, { versions: [{ n: 1, title: "Your trip plan", text: "Day 1.", tookSeconds: 60 }] }),
      task("new-fail", "not_done", HOUR, { cause: { code: "agent_failed" } }),
    ] });
    await settle();
    expect(rows(root).length).toBe(2);
    rows(root)[1]!.click();
    await settle();
    expect(root.querySelector(".hands-heading")?.textContent).toBe("Back with you");
    page.stop();
  });

  it("leaves out taken back passes and finished pieces over 30 days old", async () => {
    const { root, page, emit } = setup();
    emit({ type: "tasks", tasks: [
      task("p-old", "done", 31 * DAY),
      task("p-taken", "taken_back", HOUR),
      task("p-kept", "done", 29 * DAY),
    ] });
    await settle();
    expect(rows(root).length).toBe(1);
    page.stop();
  });
});
