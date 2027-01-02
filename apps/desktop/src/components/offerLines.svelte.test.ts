// @vitest-environment happy-dom
//
// C44 part 2: the four lines of "What should your agent offer?" that were empty slots until Dee's words of 16 Dec: a
// switch the agent hasn't picked up yet, a screen that couldn't be read, a switch press that didn't go through, and a
// name that couldn't be saved.

import { flushSync, mount, unmount } from "svelte";
import { afterEach, expect, it, vi } from "vitest";

import type { OfferView } from "../lib/api";
import { NAME_SAVE_FAILED, READ_FAILED, SWITCH_FAILED, TRY_AGAIN, WAITING_OFF, WAITING_ON } from "../lib/offer";
import OfferScreen from "./OfferScreen.svelte";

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
const noCopy = { facts: vi.fn(), make: vi.fn(), write: vi.fn(), turnOn: vi.fn(), seeWhy: vi.fn() };

function view(over: Partial<OfferView> = {}): OfferView {
  return {
    runtime: "hermes",
    skills: [
      { name: "recipes", line: "Plans a week of dinners", offer: "offerable", on: true, changed: false, waiting: true },
      { name: "garden", line: null, offer: "offerable", on: false, changed: false, waiting: true },
      { name: "notes", line: null, offer: "offerable", on: false, changed: false, waiting: false },
    ],
    somethingElse: true,
    askEachTask: false,
    name: "Sam",
    nameFrom: "computer",
    keySaved: false,
    subscriptions: [],
    ...over,
  };
}

function open(props: Record<string, unknown>) {
  mounted.push(mount(OfferScreen, { target: document.body, props: { copyProps: noCopy, ...props } }));
}

it("a switch not yet picked up says when friends get it, or until when they still can", async () => {
  open({ read: async () => view() });
  await settle();
  expect(all("offer-skill-waiting").map((p) => p.textContent)).toEqual([WAITING_ON, WAITING_OFF]);
});

it("a screen that couldn't be read says so in place of the list, with Try again, and Copy invite link is grey", async () => {
  const read = vi.fn(async (): Promise<OfferView> => Promise.reject({ code: "connect_failed" }));
  open({ read });
  await settle();
  expect(q("offer-skills")).toBeNull();
  expect(text("offer-failed")).toBe(READ_FAILED);
  expect(text("offer-try-again")).toBe(TRY_AGAIN);
  expect((q("offer-copy-invite") as HTMLButtonElement).disabled).toBe(true);
  read.mockResolvedValue(view());
  (q("offer-try-again") as HTMLButtonElement).click();
  await settle();
  expect(q("offer-failed")).toBeNull();
  expect(q("offer-skills")).not.toBeNull();
  expect((q("offer-copy-invite") as HTMLButtonElement).disabled).toBe(false);
});

it("a switch that didn't go through says so under that row, back where it was, and goes at the next press", async () => {
  const now = view();
  const change = vi.fn(async () => Promise.reject({ code: "command_failed" }));
  open({ read: async () => structuredClone(now), change });
  await settle();
  const notes = all("offer-skill")[2]!;
  (notes.querySelector('[data-testid="offer-skill-switch"]') as HTMLInputElement).click();
  await settle();
  expect(notes.querySelector('[data-testid="offer-switch-failed"]')?.textContent).toBe(SWITCH_FAILED);
  expect((notes.querySelector('[data-testid="offer-skill-switch"]') as HTMLInputElement).checked).toBe(false);
  expect(all("offer-switch-failed")).toHaveLength(1);
  change.mockResolvedValue(now as never);
  (q("offer-something-else") as HTMLInputElement).click();
  await settle();
  expect(all("offer-switch-failed")).toHaveLength(0);
});

it("a name that couldn't be saved says so in the box, which stays open with what was typed", async () => {
  open({ read: async () => view(), saveName: vi.fn(async () => Promise.reject({ code: "command_failed" })) });
  await settle();
  (q("offer-name-change") as HTMLButtonElement).click();
  await settle();
  const field = document.body.querySelector<HTMLInputElement>('[data-testid="offer-name-box"] input')!;
  field.value = "Samuel";
  field.dispatchEvent(new Event("input", { bubbles: true }));
  await settle();
  (document.body.querySelector('[data-testid="offer-name-box"] button[type="submit"], [data-testid="offer-name-save"]') as HTMLButtonElement).click();
  await settle();
  expect(text("offer-name-error")).toBe(NAME_SAVE_FAILED);
  expect(q("offer-name-box")).not.toBeNull();
  expect(field.value).toBe("Samuel");
});
