// @vitest-environment happy-dom
//
// A card that came back not done in the desktop app keeps its slip, and under it shows the last finished piece as it
// came back, with the row's kind of time and the done card's controls. With no finished version the slip stands alone.
import { afterEach, describe, expect, it, vi } from "vitest";
import { mountFriendPage, type PageChannel } from "./friendPage";

vi.mock("./api", () => ({ api: { openBetaTerms: vi.fn(async () => {}) } }));

const HOUR = 3600 * 1000;
const NOW = Date.parse("2026-12-20T12:00:00Z");
const ago = (ms: number) => new Date(NOW - ms).toISOString();

function setup({ now = () => NOW }: { now?: () => number } = {}) {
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
    now,
  });
  listener({ type: "presence", reachable: true, sharingOn: true, paused: false, ownerName: "Sam" });
  listener({ type: "cards", ownerName: "Sam", cards: [], somethingElse: true });
  return { root, page, emit: (m: Record<string, unknown>) => listener(m) };
}

const settle = () => new Promise((r) => setTimeout(r, 0));
const task = (versions: unknown[]) => ({
  id: "page-1",
  cardId: "something-else",
  title: "",
  hand: "friend",
  state: "not_done",
  reason: "agent_failed",
  cause: { code: "agent_failed" },
  question: null,
  versions,
  since: ago(30 * 60 * 1000),
});
const v1 = { n: 1, title: "Your trip plan", text: "Day 1: arrive.", tookSeconds: 180, endedAt: ago(26 * HOUR) };
const v2 = { n: 2, title: "Your trip plan", text: "Day 1: arrive by train.", tookSeconds: 90, endedAt: ago(2 * HOUR), webPages: 0 };

async function openNotDone(root: HTMLElement) {
  (root.querySelector("button.mine-row-button") as HTMLElement).click();
  await settle();
}

afterEach(() => {
  document.body.replaceChildren();
  vi.useRealTimers();
});

describe("a not-done card in the desktop app shows its last finished piece", () => {
  it("keeps the slip above the last piece, its row time, the piece and its controls", async () => {
    const { root, page, emit } = setup();
    emit({ type: "tasks", tasks: [task([v1, v2])] });
    await settle();
    await openNotDone(root);
    const hands = root.querySelector(".hands")!;
    const kids = Array.from(hands.children).map((e) => e.getAttribute("class"));
    expect(kids.indexOf("hands-slip")).toBeLessThan(kids.indexOf("hands-actions"));
    expect(kids.indexOf("hands-actions")).toBeLessThan(kids.indexOf("hands-last-piece"));
    expect(root.querySelector(".hands-slip-text")?.textContent).toBe("Sam's agent couldn't finish this card.");
    const last = root.querySelector(".hands-last-piece") as HTMLElement;
    expect(last.hidden).toBe(false);
    expect(last.querySelector(".hands-last-piece-line")?.textContent).toBe("Your last finished piece · 2 hours ago");
    const back = last.querySelector(".back-of-card")!;
    expect(back.querySelector(".version-line")?.textContent).toBe("Version 2 of 2 · From Sam's agent");
    expect(back.querySelector(".piece")?.textContent).toBe(v2.text);
    expect(Array.from(back.querySelectorAll(".back-buttons button")).map((b) => b.textContent)).toEqual(["Save", "Ask for a change"]);
    page.stop();
  });

  it("with no finished version, the slip stands alone", async () => {
    const { root, page, emit } = setup();
    emit({ type: "tasks", tasks: [task([])] });
    await settle();
    await openNotDone(root);
    expect(root.querySelector(".hands-slip-text")?.textContent).toBe("Sam's agent couldn't finish this card.");
    const last = root.querySelector(".hands-last-piece") as HTMLElement;
    expect(last.hidden).toBe(true);
    expect(last.textContent).toBe("");
    expect(last.querySelector(".back-of-card")).toBeNull();
    page.stop();
  });

  it("keeps the actions above the last piece, and scrolling to the slip and actions never reaches the old piece", async () => {
    const scrolled: Element[] = [];
    const realScroll = HTMLElement.prototype.scrollIntoView;
    HTMLElement.prototype.scrollIntoView = function (this: HTMLElement) {
      scrolled.push(this);
    };
    const { root, page, emit } = setup();
    try {
      emit({ type: "tasks", tasks: [task([v1, v2])] });
      await settle();
      await openNotDone(root);
      expect(scrolled).toEqual([root.querySelector(".hands-slip"), root.querySelector(".hands-actions")]);
      expect(scrolled).not.toContain(root.querySelector(".hands-last-piece"));
    } finally {
      HTMLElement.prototype.scrollIntoView = realScroll;
      page.stop();
    }
  });

  it("ticks the relative time each minute while the card is open", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval"] });
    let clock = NOW;
    const { root, page, emit } = setup({ now: () => clock });
    emit({ type: "tasks", tasks: [task([v1, v2])] });
    await vi.advanceTimersByTimeAsync(0);
    (root.querySelector("button.mine-row-button") as HTMLElement).click();
    await vi.advanceTimersByTimeAsync(0);
    expect(root.querySelector(".hands-last-piece-line")?.textContent).toBe("Your last finished piece · 2 hours ago");
    clock += HOUR;
    await vi.advanceTimersByTimeAsync(60_000);
    expect(root.querySelector(".hands-last-piece-line")?.textContent).toBe("Your last finished piece · 3 hours ago");
    page.stop();
  });
});
