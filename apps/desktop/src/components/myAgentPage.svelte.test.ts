// @vitest-environment happy-dom
//
// C46 (#1447): "My agent", sorted by whose hand each card is in. Through the real component.

import { createRawSnippet, flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import { NO_CARDS, ownerGroups, type ActivityLike, type ApprovalLike } from "../lib/ownerCards";
import MyAgentPage from "./MyAgentPage.svelte";

const NOW = Date.parse("2026-12-15T15:00:00");
let mounted: Record<string, unknown>[] = [];
afterEach(() => {
  for (const m of mounted) unmount(m);
  mounted = [];
  document.body.innerHTML = "";
});

function show(approvals: ApprovalLike[], activity: ActivityLike | null, more: Record<string, unknown> = {}) {
  const props = {
    groups: ownerGroups(approvals, activity, NOW),
    hasPeople: true,
    onOpenCard: vi.fn(),
    onStop: vi.fn(() => Promise.resolve()),
    onOffers: vi.fn(),
    ...more,
  };
  mounted.push(mount(MyAgentPage, { target: document.body, props }));
  flushSync();
  return props;
}

const buttons = () => [...document.querySelectorAll("button")].map((b) => b.textContent?.trim());
const iso = (s: string) => new Date(Date.parse(s)).toISOString();

describe("MyAgentPage (C46)", () => {
  it("shows a card in the owner's hand with who, the card, the words and the file, and no pass or decline", () => {
    const p = show(
      [
        {
          task_id: "h1",
          text: "<b>Check</b> the contract",
          parts: [{ type: "file", name: "contract.pdf" }],
          card_name: "Check a contract",
          requester_kind: "iphone",
        },
      ],
      null,
    );
    const hand = document.querySelector('[data-testid="in-your-hand"]');
    expect(hand?.textContent).toContain("An iPhone · Check a contract");
    expect(hand?.textContent).toContain("contract.pdf");
    expect(hand?.textContent).toContain("Waiting for you");
    // What the friend wrote is text, never markup.
    expect(hand?.querySelector("b")).toBeNull();
    expect(hand?.textContent).toContain("<b>Check</b> the contract");
    // No counts.
    expect(hand?.textContent).not.toMatch(/\d+ (line|character|attached file|invisible)/);
    // Only the box passes or declines.
    expect(buttons()).not.toContain("Pass to my agent");
    expect(buttons()).not.toContain("Decline");
    (document.querySelector('[data-testid="in-your-hand"] button') as HTMLButtonElement).click();
    expect(p.onOpenCard).toHaveBeenCalledWith("h1");
    // The gloves are a picture: hidden from screen readers, nothing in them pressable.
    const gloves = document.querySelector('[data-testid="owner-gloves"]');
    expect(gloves?.getAttribute("aria-hidden")).toBe("true");
    expect(gloves?.querySelector("button, a, [tabindex]")).toBeNull();
    expect(gloves?.textContent).toContain("You");
    expect(gloves?.textContent).toContain("Your agent");
    expect(gloves?.textContent).toContain("An iPhone");
  });

  it("stops a card with the agent in one press, with no question", async () => {
    const p = show([], { running: [{ task_id: "r1", state: "TASK_STATE_WORKING", started_at: iso("2026-12-15T14:20:00") }] });
    const row = document.querySelector('[data-testid="with-your-agent"]');
    expect(row?.textContent).toContain("A friend");
    expect(row?.textContent).toMatch(/since /);
    const stop = row?.querySelector("button") as HTMLButtonElement;
    expect(stop.textContent?.trim()).toBe("Stop");
    stop.click();
    stop.click();
    await Promise.resolve();
    expect(p.onStop).toHaveBeenCalledTimes(1);
    expect(p.onStop).toHaveBeenCalledWith("r1");
    expect(document.querySelector('[role="dialog"], [role="alertdialog"]')).toBeNull();
  });

  it("shows Done with the time, and Stopped with only its cause", () => {
    show([], {
      recent: [
        { task_id: "d", state: "TASK_STATE_COMPLETED", started_at: iso("2026-12-15T13:00:00"), ended_at: iso("2026-12-15T13:12:00") },
        { task_id: "s", state: "TASK_STATE_CANCELED", reason: "canceled_by_requester", requester_typed_name: "Maya", ended_at: iso("2026-12-15T14:00:00") },
      ],
    });
    const done = document.querySelector('[data-testid="finished-today"]')?.textContent ?? "";
    expect(done).toContain("Done 12 min");
    expect(done).toContain("Stopped");
    expect(done).toContain("Maya took it back.");
  });

  it("hides an empty group, heading included, and says one line when all three are empty", () => {
    show([], { running: [{ task_id: "r", state: "TASK_STATE_WORKING" }] });
    expect(document.body.textContent).toContain("With your agent");
    expect(document.body.textContent).not.toContain("In your hand");
    expect(document.body.textContent).not.toContain("Finished today");
    expect(document.body.textContent).not.toContain(NO_CARDS);
    document.body.innerHTML = "";
    show([], null);
    expect(document.body.textContent).toContain(NO_CARDS);
    expect(buttons()).toEqual(["What can friends ask for?"]);
  });

  it("gives the page to C44 before anyone has access or any card came in, with the no-cards line to show", () => {
    const emptyAgent = createRawSnippet((noCards: () => unknown) => ({
      render: () => `<div data-testid="c44">C44</div>`,
      setup: () => void noCards,
    }));
    show([], null, { hasPeople: false, emptyAgent });
    expect(document.querySelector('[data-testid="c44"]')).not.toBeNull();
    expect(document.querySelector('[data-testid="offers-link"]')).toBeNull();
  });

  it("shows the no-cards line and one button when nothing is set up by C44", () => {
    const p = show([], null, { hasPeople: false });
    expect(document.body.textContent).toContain(NO_CARDS);
    (document.querySelector("button") as HTMLButtonElement).click();
    expect(p.onOffers).toHaveBeenCalledTimes(1);
  });
});
