// @vitest-environment happy-dom
//
// C45 (#1446): opening a card in the `sharing` window. The name of a skill switched on opens it (with a chevron, and
// "Open the card for <name>" for a screen reader); the sentence with gaps, one box per part, saved when the owner
// leaves a box; "Batonly wrote this from your skill. Change any word." only while it is the draft; "Friends can add a
// file", on to start, with Dee's line; "What your friend sees" with the card as a friend's list shows it; "Friends see
// the card's name and this sentence."; no lookup switch; every failure in Dee's words. Nothing is rendered as HTML.

import { flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { OfferCard as Card, OfferSwitch, OfferView, SentencePart } from "../lib/api";
import {
  CARD_BACK,
  CARD_DRAFTED,
  CARD_FILES,
  CARD_FILES_FAILED,
  CARD_FILES_LINE,
  CARD_GAP_LABEL,
  CARD_NOT_OPENED,
  CARD_PREVIEW,
  CARD_SEES,
  CARD_WORDS_LABEL,
  SENTENCE_GAP_EMPTY,
  SENTENCE_HIDDEN,
  SENTENCE_HINT_TOO_LONG,
  SENTENCE_NOT_SAVED,
  SENTENCE_REFUSED,
  SENTENCE_TOO_LONG,
  TRY_AGAIN,
  openCardLabel,
} from "../lib/offer";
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

const DRAFT: SentencePart[] = [{ text: "Use Trip planner for " }, { gap: "what you need" }, { text: "." }];

function card(over: Partial<Card> = {}): Card {
  return { name: "Trip planner", sentence: structuredClone(DRAFT), drafted: true, files: true, ...over };
}

function base(c: Card | null = card()): OfferView {
  return {
    runtime: "hermes",
    skills: [
      { name: "trip", line: "Plans trips", offer: "offerable", on: true, changed: false, waiting: false, card: c },
      { name: "recipes", line: "Dinners", offer: "offerable", on: false, changed: false, waiting: false, card: null },
      { name: "build", line: null, offer: "needs_tools", on: false, changed: false, waiting: false, card: null },
    ],
    somethingElse: true,
    askEachTask: false,
    name: "Sam",
    nameFrom: "computer",
    keySaved: false,
    toolProfileRemoved: false,
    subscriptions: [],
  };
}

/** A connector that keeps the card as the app's commands would. */
function fake(start: OfferView = base()) {
  let now = structuredClone(start);
  const tripCard = () => now.skills[0]!.card!;
  return {
    read: vi.fn(async () => structuredClone(now)),
    change: vi.fn(async (c: OfferSwitch) => {
      if (c.what === "card_files") tripCard().files = c.on;
      return structuredClone(now);
    }),
    saveName: vi.fn(async () => ({ name: "Sam", nameFrom: "chosen" as const })),
    saveSentence: vi.fn(async (_skill: string, sentence: SentencePart[]) => {
      // As offer_card_sentence: empty text parts dropped, then kept as the owner's.
      tripCard().sentence = sentence.filter((p) => !("text" in p) || p.text !== "");
      tripCard().drafted = false;
      return structuredClone(now);
    }),
  };
}

async function openScreen(f = fake()) {
  mounted.push(mount(OfferScreen, { target: document.body, props: f }));
  await settle();
  return f;
}

async function openCard(f = fake()) {
  await openScreen(f);
  q("offer-open-card")!.click();
  await settle();
  return f;
}

function edit(box: HTMLInputElement, value: string) {
  box.value = value;
  box.dispatchEvent(new Event("input", { bubbles: true }));
  box.dispatchEvent(new Event("change", { bubbles: true }));
  flushSync();
}

describe("opening a card", () => {
  it("only a skill switched on opens, by its name with a chevron, read as Dee wrote it", async () => {
    await openScreen();
    const opens = all("offer-open-card");
    expect(opens).toHaveLength(1);
    expect(opens[0]!.getAttribute("aria-label")).toBe(openCardLabel("trip"));
    expect(openCardLabel("trip")).toBe("Open the card for trip");
    expect(opens[0]!.querySelector(".chevron")?.getAttribute("aria-hidden")).toBe("true");
    expect(opens[0]!.querySelector(".chevron")?.textContent).toBe("›");
    // The switch keeps its own name, the skill's.
    const sw = all("offer-skill-switch")[0]!;
    expect(document.getElementById(sw.getAttribute("aria-labelledby")!)?.textContent).toBe("trip");
    // Off, greyed out and "Can't be offered" rows have no arrow.
    const rows = all("offer-skill");
    expect(rows[1]!.querySelector('[data-testid="offer-open-card"]')).toBeNull();
    expect(rows[2]!.querySelector('[data-testid="offer-open-card"]')).toBeNull();
  });

  it("a skill switched on with no card the app could read does not open", async () => {
    await openScreen(fake(base(null)));
    expect(all("offer-open-card")).toHaveLength(0);
  });

  it("shows the sentence, the draft line, the file switch on with its line, the preview and the last line", async () => {
    await openCard();
    expect(q("offer-screen")).toBeNull();
    expect(text("offer-card-back")).toBe(CARD_BACK);
    expect(CARD_BACK).toBe("What can friends ask for?");
    expect(text("offer-card-title")).toBe("Trip planner");
    expect(document.activeElement).toBe(q("offer-card-title"));
    const words = all("offer-card-words") as HTMLInputElement[];
    const gaps = all("offer-card-gap") as HTMLInputElement[];
    expect(words.map((w) => w.value)).toEqual(["Use Trip planner for ", "."]);
    expect(gaps.map((g) => g.value)).toEqual(["what you need"]);
    expect(words.every((w) => w.getAttribute("aria-label") === CARD_WORDS_LABEL)).toBe(true);
    expect(gaps[0]!.getAttribute("aria-label")).toBe(CARD_GAP_LABEL);
    expect([CARD_WORDS_LABEL, CARD_GAP_LABEL]).toEqual(["Words of the sentence", "Hint for a gap your friend fills in"]);
    expect(text("offer-card-drafted")).toBe("Batonly wrote this from your skill. Change any word.");
    expect(CARD_DRAFTED).toBe("Batonly wrote this from your skill. Change any word.");
    const files = q("offer-card-files") as HTMLInputElement;
    expect(files.checked).toBe(true);
    expect(files.getAttribute("role")).toBe("switch");
    expect(document.getElementById(files.getAttribute("aria-labelledby")!)?.textContent).toBe(CARD_FILES);
    expect(CARD_FILES).toBe("Friends can add a file");
    expect(text("offer-card-files-line")).toBe("A text document of up to about 5 pages, used for this card only.");
    expect(CARD_FILES_LINE).toBe(text("offer-card-files-line"));
    expect(text("offer-card-preview-title")).toBe(CARD_PREVIEW);
    expect(CARD_PREVIEW).toBe("What your friend sees");
    // The card as a friend's list shows it: its name only, on a row that can't be pressed.
    expect(text("offer-card-preview")).toBe("Trip planner");
    expect(q("offer-card-preview")!.querySelector("button, a, input")).toBeNull();
    expect(text("offer-card-sees")).toBe("Friends see the card's name and this sentence.");
    expect(CARD_SEES).toBe(text("offer-card-sees"));
    // Only "Friends can add a file": no lookup switch, and the skill-wording line is the sharing screen's only.
    expect(all("offer-card-files")).toHaveLength(1);
    expect(q("offer-card")!.querySelectorAll('[role="switch"]')).toHaveLength(1);
    expect(text("offer-card")).not.toMatch(/look things up|web pages|keep secrets/i);
  });

  it("an owner's sentence has no draft line", async () => {
    await openCard(fake(base(card({ drafted: false }))));
    expect(q("offer-card-drafted")).toBeNull();
  });

  it("changes any word and any gap, saved when the owner leaves the box", async () => {
    const f = await openCard();
    edit(all("offer-card-words")[0] as HTMLInputElement, "Plan ");
    await settle();
    expect(f.saveSentence).toHaveBeenLastCalledWith("trip", [{ text: "Plan " }, { gap: "what you need" }, { text: "." }]);
    edit(all("offer-card-gap")[0] as HTMLInputElement, "where you go");
    await settle();
    expect(f.saveSentence).toHaveBeenLastCalledWith("trip", [{ text: "Plan " }, { gap: "where you go" }, { text: "." }]);
    // No longer the draft.
    expect(q("offer-card-drafted")).toBeNull();
    // Leaving a box unchanged saves nothing.
    (all("offer-card-gap")[0] as HTMLInputElement).dispatchEvent(new Event("change", { bubbles: true }));
    await settle();
    expect(f.saveSentence).toHaveBeenCalledTimes(2);
    // Emptying a box of fixed words takes them out.
    edit(all("offer-card-words")[1] as HTMLInputElement, "");
    await settle();
    expect(all("offer-card-words").map((w) => (w as HTMLInputElement).value)).toEqual(["Plan "]);
  });

  it("keeps a gap's starting word as it was", async () => {
    const f = await openCard(
      fake(base(card({ sentence: [{ text: "Make " }, { gap: "which text", word: "my letter" }], drafted: false }))),
    );
    edit(all("offer-card-gap")[0] as HTMLInputElement, "what to change");
    await settle();
    expect(f.saveSentence).toHaveBeenLastCalledWith("trip", [{ text: "Make " }, { gap: "what to change", word: "my letter" }]);
  });

  it.each([
    ["sentence_gap_empty", SENTENCE_GAP_EMPTY],
    ["sentence_too_long", SENTENCE_TOO_LONG],
    ["sentence_hint_too_long", SENTENCE_HINT_TOO_LONG],
    ["sentence_hidden", SENTENCE_HIDDEN],
    ["sentence_refused", SENTENCE_REFUSED],
  ])("a sentence Batonly can't use (%s) says why, and what was typed stays", async (code, words) => {
    const f = fake();
    f.saveSentence.mockRejectedValueOnce({ code });
    await openCard(f);
    edit(all("offer-card-gap")[0] as HTMLInputElement, "");
    await settle();
    expect(text("offer-card-sentence-failed")).toBe(words);
    expect(q("offer-card-sentence-retry")).toBeNull();
    expect((all("offer-card-gap")[0] as HTMLInputElement).value).toBe("");
    // Fixed, and left: saved, and the line goes.
    edit(all("offer-card-gap")[0] as HTMLInputElement, "what you need now");
    await settle();
    expect(q("offer-card-sentence-failed")).toBeNull();
  });

  it("Dee's words for each cause, with no numbers", () => {
    expect(SENTENCE_GAP_EMPTY).toBe('Every gap needs a few words that say what goes there, such as "what you need".');
    expect(SENTENCE_TOO_LONG).toBe("This sentence is too long. Shorten it.");
    expect(SENTENCE_HINT_TOO_LONG).toBe("This hint is too long. Keep it to a few words.");
    expect(SENTENCE_HIDDEN).toBe("Something in this sentence can't be used. Delete it and type it again by hand.");
    expect(SENTENCE_REFUSED).toBe("Batonly can't use the sentence as typed. Keep it short, and give every gap a few words.");
    for (const w of [SENTENCE_GAP_EMPTY, SENTENCE_TOO_LONG, SENTENCE_HINT_TOO_LONG, SENTENCE_HIDDEN, SENTENCE_REFUSED]) {
      expect(w).not.toMatch(/\d/);
    }
  });

  it("a sentence not saved for another reason says so, keeps what was typed, and Try again saves it", async () => {
    const f = fake();
    f.saveSentence.mockRejectedValueOnce({ code: "connect_failed" });
    await openCard(f);
    edit(all("offer-card-gap")[0] as HTMLInputElement, "where you go");
    await settle();
    expect(text("offer-card-sentence-failed")).toBe(`${SENTENCE_NOT_SAVED} ${TRY_AGAIN}`);
    expect(SENTENCE_NOT_SAVED).toBe("The sentence wasn't saved. Friends still see it as it was.");
    expect((all("offer-card-gap")[0] as HTMLInputElement).value).toBe("where you go");
    q("offer-card-sentence-retry")!.click();
    await settle();
    expect(f.saveSentence).toHaveBeenLastCalledWith("trip", [
      { text: "Use Trip planner for " },
      { gap: "where you go" },
      { text: "." },
    ]);
    expect(q("offer-card-sentence-failed")).toBeNull();
  });

  it("switches the file off and on with one press", async () => {
    const f = await openCard();
    q("offer-card-files")!.click();
    await settle();
    expect(f.change).toHaveBeenLastCalledWith({ what: "card_files", skill: "trip", on: false });
    expect((q("offer-card-files") as HTMLInputElement).checked).toBe(false);
    q("offer-card-files")!.click();
    await settle();
    expect(f.change).toHaveBeenLastCalledWith({ what: "card_files", skill: "trip", on: true });
    expect((q("offer-card-files") as HTMLInputElement).checked).toBe(true);
  });

  it("a file switch that couldn't be changed goes back, with Dee's line and no link", async () => {
    const f = fake();
    f.change.mockRejectedValueOnce({ code: "connect_failed" });
    await openCard(f);
    q("offer-card-files")!.click();
    await settle();
    expect((q("offer-card-files") as HTMLInputElement).checked).toBe(true);
    expect(text("offer-card-files-failed")).toBe("That couldn't be changed just now.");
    expect(CARD_FILES_FAILED).toBe(text("offer-card-files-failed"));
    expect(q("offer-card-files-failed")!.querySelector("button, a")).toBeNull();
  });

  it("a card that can't be read says so in place of everything but the back link, and Try again reads it", async () => {
    const f = fake();
    f.saveSentence.mockRejectedValueOnce({ code: "connect_failed" });
    await openCard(f);
    f.read.mockRejectedValueOnce({ code: "connect_failed" });
    edit(all("offer-card-gap")[0] as HTMLInputElement, "x y");
    await settle();
    expect(text("offer-card-unopened")).toBe(`${CARD_NOT_OPENED} ${TRY_AGAIN}`);
    expect(CARD_NOT_OPENED).toBe("This card couldn't be opened.");
    expect(q("offer-card-sentence")).toBeNull();
    expect(q("offer-card-files")).toBeNull();
    expect(q("offer-card-preview")).toBeNull();
    expect(text("offer-card-back")).toBe(CARD_BACK);
    q("offer-card-retry")!.click();
    await settle();
    expect(q("offer-card-unopened")).toBeNull();
    expect(text("offer-card-title")).toBe("Trip planner");
  });

  it("goes back to the screen, with the focus on the name that opened the card", async () => {
    await openCard();
    q("offer-card-back")!.click();
    await settle();
    expect(q("offer-card")).toBeNull();
    expect(q("offer-screen")).not.toBeNull();
    expect(document.activeElement).toBe(q("offer-open-card"));
  });

  it("a save that comes back never wipes what is being typed in another box", async () => {
    const f = fake();
    let answer: (() => void) | undefined;
    const real = f.saveSentence.getMockImplementation()!;
    f.saveSentence.mockImplementationOnce(
      (skill, sentence) => new Promise((ok) => (answer = () => void real(skill, sentence).then(ok))),
    );
    await openCard(f);
    edit(all("offer-card-words")[0] as HTMLInputElement, "Plan ");
    await settle();
    // While that save runs, the owner types in the gap and leaves it.
    edit(all("offer-card-gap")[0] as HTMLInputElement, "where you go");
    await settle();
    answer!();
    await settle();
    expect((all("offer-card-gap")[0] as HTMLInputElement).value).toBe("where you go");
    // The box left meanwhile is saved after the first save.
    expect(f.saveSentence).toHaveBeenLastCalledWith("trip", [{ text: "Plan " }, { gap: "where you go" }, { text: "." }]);
  });

  it("a box left while the file switch runs is saved after it", async () => {
    const f = fake();
    let answer: (() => void) | undefined;
    const real = f.change.getMockImplementation()!;
    f.change.mockImplementationOnce((c) => new Promise((ok) => (answer = () => void real(c).then(ok))));
    await openCard(f);
    q("offer-card-files")!.click();
    await settle();
    edit(all("offer-card-gap")[0] as HTMLInputElement, "where you go");
    await settle();
    expect(f.saveSentence).not.toHaveBeenCalled();
    answer!();
    await settle();
    expect(f.saveSentence).toHaveBeenLastCalledWith("trip", [
      { text: "Use Trip planner for " },
      { gap: "where you go" },
      { text: "." },
    ]);
  });

  it("a file switch whose answer was lost shows what the connector has", async () => {
    const f = fake();
    const real = f.change.getMockImplementation()!;
    // The switch went through; only the answer failed.
    f.change.mockImplementationOnce(async (c) => {
      await real(c);
      throw { code: "connect_failed" };
    });
    await openCard(f);
    q("offer-card-files")!.click();
    await settle();
    expect((q("offer-card-files") as HTMLInputElement).checked).toBe(false);
    expect(text("offer-card-files-failed")).toBe(CARD_FILES_FAILED);
  });

  it("back to the screen when the skill went off meanwhile puts the focus on the screen's title", async () => {
    const f = fake();
    await openCard(f);
    f.read.mockResolvedValueOnce({ ...base(), skills: base().skills.map((s) => ({ ...s, on: false, card: null })) });
    f.saveSentence.mockRejectedValueOnce({ code: "skill_not_found" });
    edit(all("offer-card-gap")[0] as HTMLInputElement, "x y");
    await settle();
    expect(text("offer-card-unopened")).toBe(`${CARD_NOT_OPENED} ${TRY_AGAIN}`);
    q("offer-card-back")!.click();
    await settle();
    expect(document.activeElement?.id).toBe("offer-title");
  });

  it("shows the card's name and sentence as text, never as markup", async () => {
    const evil = "<img src=x onerror=alert(1)>";
    await openCard(fake(base(card({ name: evil, sentence: [{ text: evil }, { gap: evil }], drafted: false }))));
    expect(document.body.querySelector("img")).toBeNull();
    expect(text("offer-card-title")).toBe(evil);
    expect(text("offer-card-preview")).toBe(evil);
    expect((all("offer-card-words")[0] as HTMLInputElement).value).toBe(evil);
  });
});
