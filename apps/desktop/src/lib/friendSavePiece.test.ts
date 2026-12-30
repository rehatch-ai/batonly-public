// @vitest-environment happy-dom
//
// #46: Save on a finished card in the app hands the piece to the Rust system save dialog; cancelling says nothing and a
// real failure says it could not be saved. The page's list and table mounted as the app mounts them.
import { afterEach, describe, expect, it, vi } from "vitest";

const savePiece = vi.hoisted(() => vi.fn());
vi.mock("./api", () => ({ api: { openBetaTerms: vi.fn(async () => {}), savePiece } }));

import { mountFriendPage, type PageChannel } from "./friendPage";

const NOW = Date.parse("2026-12-15T16:30:00Z");
const ago = (ms: number) => new Date(NOW - ms).toISOString();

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
    now: () => NOW,
  });
  listener({ type: "presence", reachable: true, sharingOn: true, paused: false, ownerName: "Sam" });
  listener({ type: "cards", ownerName: "Sam", cards: [{ id: "trip", title: "Plan a trip", sentence: [{ text: "Plan a trip." }] }], somethingElse: true });
  listener({ type: "tasks", tasks: [{
    id: "t1", cardId: "trip", title: "Plan a trip", hand: "friend", state: "done",
    reason: null, cause: null, question: null, since: ago(60_000),
    versions: [{ n: 1, title: "Your trip plan", text: "Day 1: arrive.", tookSeconds: 180 }],
  }] });
  return { root, page, emit: (m: Record<string, unknown>) => listener(m) };
}

const settle = () => new Promise((r) => setTimeout(r, 0));

async function openPiece(root: HTMLElement) {
  const row = root.querySelector<HTMLButtonElement>("button.card-row-button");
  expect(row).not.toBeNull();
  row!.click();
  await settle();
}

afterEach(() => {
  document.body.replaceChildren();
  savePiece.mockReset();
});

describe("Save in the app", () => {
  it("hands the piece to the system save dialog and says nothing when it succeeds", async () => {
    savePiece.mockResolvedValue(true);
    const { root, page } = setup();
    await openPiece(root);
    root.querySelector<HTMLButtonElement>(".save")!.click();
    await settle();
    expect(savePiece).toHaveBeenCalledWith({ name: "Your trip plan.txt", text: "Day 1: arrive." });
    expect(root.querySelector<HTMLElement>(".save-failed")).toBeNull();
    page.stop();
  });

  it("says nothing when the person cancels the save dialog", async () => {
    savePiece.mockResolvedValue(false);
    const { root, page } = setup();
    await openPiece(root);
    root.querySelector<HTMLButtonElement>(".save")!.click();
    await settle();
    expect(root.querySelector<HTMLElement>(".save-failed")).toBeNull();
    page.stop();
  });

  it("says it could not be saved on a real failure", async () => {
    savePiece.mockRejectedValue({ code: "save_failed" });
    const { root, page } = setup();
    await openPiece(root);
    root.querySelector<HTMLButtonElement>(".save")!.click();
    await settle();
    const line = root.querySelector<HTMLElement>(".save-failed");
    expect(line?.textContent).toBe("The piece couldn't be saved.");
    page.stop();
  });

  it("says another dialog is open, not that saving failed, on dialog_open", async () => {
    savePiece.mockRejectedValue({ code: "dialog_open" });
    const { root, page } = setup();
    await openPiece(root);
    root.querySelector<HTMLButtonElement>(".save")!.click();
    await settle();
    const line = root.querySelector<HTMLElement>(".save-failed");
    expect(line?.textContent).toBe("Another confirmation is open. Answer it first, then try again.");
    expect(line?.textContent).not.toBe("The piece couldn't be saved.");
    page.stop();
  });
});
