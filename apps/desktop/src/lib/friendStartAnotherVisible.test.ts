// @vitest-environment happy-dom
//
// "Start another card" is held back only by a card the friend sees waiting in "Your cards", not by an old task of the
// app's store the page cannot show (Tess, Windows, 0.9.2 beta). The page's own list and table, mounted as the app mounts them.
import { afterEach, describe, expect, it, vi } from "vitest";
import { mountFriendPage, type PageChannel } from "./friendPage";

vi.mock("./api", () => ({ api: { openBetaTerms: vi.fn(async () => {}) } }));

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
  });
  listener({ type: "presence", reachable: true, sharingOn: true, paused: false, ownerName: "Sam" });
  listener({ type: "cards", ownerName: "Sam", cards: [{ id: "trip", title: "Plan a trip", sentence: [{ text: "Plan a trip." }] }], somethingElse: true });
  return { root, page, emit: (m: Record<string, unknown>) => listener(m) };
}

const settle = () => new Promise((r) => setTimeout(r, 0));
const ago = (ms: number) => new Date(Date.now() - ms).toISOString();
const doneCard = { id: "done-1", cardId: "something-else", hand: "friend", state: "done", reason: null, cause: null, versions: [], since: ago(1000) };
const task = (id: string, cardId: string, hand: string, state: string, age: number) => ({ id, cardId, hand, state, reason: null, cause: null, versions: [], since: ago(age) });

async function openDone(root: HTMLElement) {
  for (const row of Array.from(root.querySelectorAll("button.mine-row-button"))) {
    (row as HTMLElement).click();
    await settle();
    if (root.querySelector(".hands-heading")) return;
  }
}
const startAnother = (root: HTMLElement) => root.querySelector(".hands-start-another");

afterEach(() => {
  document.body.replaceChildren();
});

describe("Start another card needs no card the friend sees waiting", () => {
  it("an old awaiting_owner conversation of a card the owner no longer offers does not hide the button", async () => {
    const { root, page, emit } = setup();
    emit({ type: "tasks", tasks: [doneCard, task("old-1", "gone-card", "owner", "awaiting_owner", 3 * 86400000)] });
    await settle();
    await openDone(root);
    expect(startAnother(root)?.textContent).toBe("Start another card");
    page.stop();
  });

  it("a visible awaiting_owner card hides the button", async () => {
    const { root, page, emit } = setup();
    emit({ type: "tasks", tasks: [doneCard, task("live-1", "trip", "owner", "awaiting_owner", 60000)] });
    await settle();
    await openDone(root);
    expect(root.querySelector(".hands-heading")).not.toBeNull();
    expect(startAnother(root)).toBeNull();
    page.stop();
  });

  it("the button shows again when the visible card comes back", async () => {
    const { root, page, emit } = setup();
    emit({ type: "tasks", tasks: [doneCard, task("live-1", "trip", "owner", "awaiting_owner", 60000)] });
    await settle();
    await openDone(root);
    expect(startAnother(root)).toBeNull();
    emit({ type: "task", task: { ...task("live-1", "trip", "friend", "done", 60000) } });
    await settle();
    expect(startAnother(root)?.textContent).toBe("Start another card");
    page.stop();
  });

  it("the button goes when a card goes out while the done card is open", async () => {
    const { root, page, emit } = setup();
    emit({ type: "tasks", tasks: [doneCard] });
    await settle();
    await openDone(root);
    expect(startAnother(root)).not.toBeNull();
    emit({ type: "task", task: task("live-1", "trip", "agent", "working", 1000) });
    await settle();
    expect(startAnother(root)).toBeNull();
    page.stop();
  });

  it("an old working, waiting or question conversation of a card no longer offered does not hide it", async () => {
    for (const [state, hand] of [["working", "agent"], ["waiting", "friend"], ["question", "friend"]] as Array<[string, string]>) {
      const { root, page, emit } = setup();
      emit({ type: "tasks", tasks: [doneCard, task("old-1", "gone-card", hand, state, 3 * 86400000)] });
      await settle();
      await openDone(root);
      expect(startAnother(root)?.textContent, state).toBe("Start another card");
      page.stop();
      document.body.replaceChildren();
    }
  });

  it("an older in-flight conversation of an offered card keeps its own row behind its newer task and hides the button", async () => {
    const { root, page, emit } = setup();
    emit({ type: "tasks", tasks: [doneCard, task("older", "trip", "agent", "working", 5 * 86400000), task("newer", "trip", "friend", "not_done", 2000)] });
    await settle();
    await openDone(root);
    expect(startAnother(root)).toBeNull();
    page.stop();
  });

  it("the owner withdrawing the card of a waiting task brings the button back; offering it again takes it away", async () => {
    const { root, page, emit } = setup();
    emit({ type: "tasks", tasks: [doneCard, task("live-1", "trip", "owner", "awaiting_owner", 60000)] });
    await settle();
    await openDone(root);
    expect(startAnother(root)).toBeNull();
    emit({ type: "cards", ownerName: "Sam", cards: [], somethingElse: true });
    await settle();
    expect(startAnother(root)?.textContent).toBe("Start another card");
    emit({ type: "cards", ownerName: "Sam", cards: [{ id: "trip", title: "Plan a trip", sentence: [{ text: "Plan a trip." }] }], somethingElse: true });
    await settle();
    expect(startAnother(root)).toBeNull();
    page.stop();
  });
});
