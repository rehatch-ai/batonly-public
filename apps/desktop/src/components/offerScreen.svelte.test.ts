// @vitest-environment happy-dom
//
// C44: "What should your agent offer?" in the `sharing` window, in Dee's words. Every skill starts off and is
// switched with one press; "Something else" starts on and "Ask me before each task" off; the name line and the box
// behind "Change" and "Add your name"; the lines under "Copy invite link". Nothing is rendered as HTML.

import { flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { OfferSwitch, OfferView } from "../lib/api";
import {
  CHANGED_LINE,
  NAME_EMPTY,
  NAME_HIDDEN,
  NEEDS_TOOLS_LINE,
  NEEDS_TOOLS_MARK,
  REFUSED_LINE,
  REFUSED_MARK,
  SECRETS_LINE,
  TITLE,
} from "../lib/offer";
import { OPENCLAW_SHARING_CHANGES } from "../lib/sharingChanges";
import OfferScreen from "./OfferScreen.svelte";
import SharingWindow from "./SharingWindow.svelte";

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

function base(over: Partial<OfferView> = {}): OfferView {
  return {
    runtime: "hermes",
    skills: [
      { name: "recipes", line: "Plans a week of dinners", offer: "offerable", on: false, changed: false, waiting: false },
      { name: "build", line: null, offer: "needs_tools", on: false, changed: false, waiting: false },
      { name: "odd", line: null, offer: "refused", on: false, changed: false, waiting: false },
    ],
    somethingElse: true,
    askEachTask: false,
    name: "Sam",
    nameFrom: "computer",
    keySaved: false,
    toolProfileRemoved: false,
    subscriptions: [],
    ...over,
  };
}

/** A connector that applies each switch to `now`. */
function fake(start: OfferView = base()) {
  let now = structuredClone(start);
  const fakes = {
    now: () => now.name,
    read: vi.fn(async () => structuredClone(now)),
    change: vi.fn(async (c: OfferSwitch) => {
      if (c.what === "something_else") now.somethingElse = c.on;
      else if (c.what === "ask_each_task") now.askEachTask = c.on;
      else now.skills = now.skills.map((s) => (s.name === c.skill ? { ...s, on: c.on } : s));
      return structuredClone(now);
    }),
    saveName: vi.fn(async (n: string) => {
      // As offer_name_set answers, from the connector's rule (name_ok).
      if (/^[\s\u200B-\u200F\u202A-\u202E\u2060-\u206F\uFEFF]*$/u.test(n)) throw { code: "name_empty" };
      if (/[\p{Cc}\u200E\u200F\u061C\u202A-\u202E\u2066-\u2069]/u.test(n)) throw { code: "name_refused" };
      now = { ...now, name: n, nameFrom: "chosen" };
      return { name: n, nameFrom: "chosen" as const };
    }),
  };
  return fakes;
}

async function open(f = fake()) {
  mounted.push(mount(OfferScreen, { target: document.body, props: f }));
  await settle();
  return f;
}

function type(field: HTMLInputElement, value: string) {
  field.value = value;
  field.dispatchEvent(new Event("input", { bubbles: true }));
  flushSync();
}

function press(el: HTMLElement | null) {
  el!.click();
  flushSync();
}

describe("What should your agent offer?", () => {
  it("lists the skills, all off, with the two greyed rows in Dee's words", async () => {
    await open();
    expect(text("offer-screen")).toContain(TITLE);
    const rows = all("offer-skill");
    expect(rows.map((r) => r.querySelector(".name")?.textContent)).toEqual(["recipes", "build", "odd"]);
    const switches = all("offer-skill-switch") as HTMLInputElement[];
    expect(switches).toHaveLength(1);
    expect(switches[0]!.checked).toBe(false);
    expect(switches[0]!.getAttribute("role")).toBe("switch");
    // "Can't be offered yet" in grey where the switch would be; "Can't be offered" with no switch on the row.
    expect(rows[1]!.querySelector('[data-testid="offer-skill-mark"]')?.textContent).toBe(NEEDS_TOOLS_MARK);
    expect(rows[1]!.textContent).toContain(NEEDS_TOOLS_LINE);
    expect(rows[2]!.querySelector('[data-testid="offer-skill-mark"]')?.textContent).toBe(REFUSED_MARK);
    expect(rows[2]!.textContent).toContain(REFUSED_LINE);
    expect(rows[2]!.querySelector("input")).toBeNull();
    expect(rows[1]!.classList.contains("grey") && rows[2]!.classList.contains("grey")).toBe(true);
    expect(rows[0]!.textContent).toContain("Plans a week of dinners");
    expect(text("offer-secrets")).toBe(SECRETS_LINE);
  });

  it("shows each skill by the name a person reads, and switches it by its ID", async () => {
    // Tess's skill (16 Dec 2026): "loan-calculator" reads "Loan calculator" (Dee's rule, from the connector).
    const v = base();
    v.skills[0] = { ...v.skills[0]!, name: "loan-calculator", title: "Loan calculator" };
    const f = await open(fake(v));
    const rows = all("offer-skill");
    expect(rows.map((r) => r.querySelector(".name")?.textContent)).toEqual(["Loan calculator", "build", "odd"]);
    expect(rows[0]!.textContent).not.toContain("loan-calculator");
    press(q("offer-skill-switch"));
    await settle();
    expect(f.change).toHaveBeenCalledWith({ what: "skill", skill: "loan-calculator", on: true });
  });

  it("starts Something else on and Ask me before each task off", async () => {
    await open();
    expect((q("offer-something-else") as HTMLInputElement).checked).toBe(true);
    expect((q("offer-ask") as HTMLInputElement).checked).toBe(false);
    expect(text("offer-screen")).toContain("Something else");
    expect(text("offer-screen")).toContain("Ask me before each task");
  });

  it("switches a skill on with one press and no question, and off again", async () => {
    const f = await open();
    press(q("offer-skill-switch"));
    await settle();
    expect(f.change).toHaveBeenCalledWith({ what: "skill", skill: "recipes", on: true });
    expect((q("offer-skill-switch") as HTMLInputElement).checked).toBe(true);
    press(q("offer-skill-switch"));
    await settle();
    expect(f.change).toHaveBeenLastCalledWith({ what: "skill", skill: "recipes", on: false });
    expect((q("offer-skill-switch") as HTMLInputElement).checked).toBe(false);
    press(q("offer-something-else"));
    press(q("offer-ask"));
    await settle();
    expect(f.change).toHaveBeenCalledWith({ what: "something_else", on: false });
  });

  it("puts a switch back when the connector refused it", async () => {
    const f = fake();
    f.change.mockRejectedValueOnce({ code: "connector_not_running" });
    await open(f);
    press(q("offer-skill-switch"));
    await settle();
    expect((q("offer-skill-switch") as HTMLInputElement).checked).toBe(false);
    // A word nobody gave yet stays out: no empty alert.
    expect(q("offer-failed")).toBeNull();
  });

  it("shows what the connector has when a switch went through but the screen could not be read after it", async () => {
    const f = fake();
    f.change.mockImplementationOnce(async (c) => {
      // The switch is applied, then the answer is lost.
      await fake().change(c);
      f.read.mockResolvedValueOnce({ ...base(), skills: base().skills.map((s, i) => (i === 0 ? { ...s, on: true } : s)) });
      throw { code: "connect_failed" };
    });
    await open(f);
    press(q("offer-skill-switch"));
    await settle();
    expect((q("offer-skill-switch") as HTMLInputElement).checked).toBe(true);
  });

  it("shows no switch at all when neither the switch nor the screen could be read", async () => {
    const f = fake();
    await open(f);
    f.change.mockRejectedValueOnce({ code: "connect_failed" });
    f.read.mockRejectedValueOnce({ code: "connect_failed" });
    press(q("offer-skill-switch"));
    await settle();
    expect(q("offer-skill-switch")).toBeNull();
    expect(q("offer-skills")).toBeNull();
  });

  it("takes one press at a time", async () => {
    const f = fake();
    let release: () => void = () => {};
    f.change.mockImplementationOnce(
      (c) =>
        new Promise((r) => {
          release = () => r({ ...base(), somethingElse: (c as { on: boolean }).on });
        }),
    );
    await open(f);
    press(q("offer-something-else"));
    expect((q("offer-ask") as HTMLInputElement).disabled).toBe(true);
    release();
    await settle();
    expect(f.change).toHaveBeenCalledTimes(1);
    expect((q("offer-ask") as HTMLInputElement).disabled).toBe(false);
  });

  it("says a changed skill in C19's words", async () => {
    const v = base();
    v.skills[0] = { ...v.skills[0]!, changed: true };
    await open(fake(v));
    expect(all("offer-skill")[0]!.textContent).toContain(CHANGED_LINE);
  });

  it("shows a skill's own words as text, never as HTML", async () => {
    const v = base();
    v.skills[0] = { ...v.skills[0]!, line: '<img src=x onerror="alert(1)"><a href="https://x">x</a>' };
    await open(fake(v));
    const row = all("offer-skill")[0]!;
    expect(row.querySelector("img, a")).toBeNull();
    expect(row.textContent).toContain('<img src=x onerror="alert(1)">');
  });
});

describe("the name line", () => {
  it("says the name taken from this computer, with Change", async () => {
    await open();
    expect(text("offer-name")).toBe("Friends see you as Sam · Taken from this computer Change");
  });

  it("drops Taken from this computer once the owner chose a name", async () => {
    await open(fake(base({ name: "Sammy", nameFrom: "chosen" })));
    expect(text("offer-name")).toBe("Friends see you as Sammy Change");
  });

  it('says "your friend" with Add your name where no name could be read', async () => {
    await open(fake(base({ name: null, nameFrom: "none" })));
    expect(text("offer-name")).toBe('Friends see you as "your friend" Add your name');
    press(q("offer-name-add"));
    expect((q("offer-name-field") as HTMLInputElement).value).toBe("");
    expect((q("offer-name-save") as HTMLButtonElement).disabled).toBe(true);
  });

  it("opens Your name with the present name, saves it, and closes with no saved screen", async () => {
    const f = await open();
    press(q("offer-name-change"));
    expect(text("offer-name-box")).toContain("Your name");
    expect(text("offer-name-box")).toContain("Friends see this name on their page.");
    const field = q("offer-name-field") as HTMLInputElement;
    expect(field.value).toBe("Sam");
    expect(document.activeElement).toBe(field);
    field.value = "  Sammy ";
    field.dispatchEvent(new Event("input", { bubbles: true }));
    flushSync();
    press(q("offer-name-save"));
    await settle();
    expect(f.saveName).toHaveBeenCalledWith("Sammy");
    expect(q("offer-name-box")).toBeNull();
    expect(text("offer-name")).toBe("Friends see you as Sammy Change");
    expect(document.activeElement).toBe(q("offer-name-change"));
  });

  it("cuts a long paste at 30 characters where the owner sees it", async () => {
    await open();
    press(q("offer-name-change"));
    const field = q("offer-name-field") as HTMLInputElement;
    field.value = "x".repeat(50);
    field.dispatchEvent(new Event("input", { bubbles: true }));
    flushSync();
    expect(field.value).toBe("x".repeat(30));
  });

  it("keeps Save off while only spaces are in the field, and Return says Type a name first.", async () => {
    const f = await open();
    press(q("offer-name-change"));
    const field = q("offer-name-field") as HTMLInputElement;
    type(field, "   ");
    expect((q("offer-name-save") as HTMLButtonElement).disabled).toBe(true);
    field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    flushSync();
    expect(text("offer-name-error")).toBe(NAME_EMPTY);
    expect(f.saveName).not.toHaveBeenCalled();
  });

  it("says Type a name first. for a name of only hidden characters", async () => {
    await open();
    press(q("offer-name-change"));
    type(q("offer-name-field") as HTMLInputElement, "\u200B\u2066");
    press(q("offer-name-save"));
    await settle();
    expect(text("offer-name-error")).toBe(NAME_EMPTY);
    expect(q("offer-name-box")).not.toBeNull();
  });

  it("saves nothing with a pasted direction mark, and says so under the field", async () => {
    const f = await open();
    press(q("offer-name-change"));
    type(q("offer-name-field") as HTMLInputElement, "Sa\u202Em");
    press(q("offer-name-save"));
    await settle();
    expect(text("offer-name-error")).toBe(NAME_HIDDEN);
    expect(f.now()).toBe("Sam");
    expect(q("offer-name-box")).not.toBeNull();
  });

  it("takes emoji and names in every language whole", async () => {
    for (const name of [
      "\u{1F468}\u200D\u{1F469}\u200D\u{1F467}",
      "\u{1F3F3}\uFE0F\u200D\u{1F308} \u{1F44B}\u{1F3FD}",
      "\u0646\u06CC\u06A9\u200C\u0646\u0627\u0645",
      "\u092A\u094D\u0930\u093F\u092F\u093E",
    ]) {
      const f = await open();
      press(q("offer-name-change"));
      type(q("offer-name-field") as HTMLInputElement, name);
      press(q("offer-name-save"));
      await settle();
      expect(f.saveName).toHaveBeenCalledWith(name);
      expect(q("offer-name-box")).toBeNull();
      expect(q("offer-name")!.querySelector("bdi")!.textContent).toBe(name);
      for (const c of mounted) void unmount(c);
      mounted = [];
      document.body.innerHTML = "";
    }
  });

  it("Escape closes the box and saves nothing", async () => {
    const f = await open();
    press(q("offer-name-change"));
    q("offer-name-field")!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
    await settle();
    expect(q("offer-name-box")).toBeNull();
    expect(f.saveName).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(q("offer-name-change"));
  });

  it("Cancel closes the box and saves nothing", async () => {
    const f = await open();
    press(q("offer-name-change"));
    press(q("offer-name-cancel"));
    await settle();
    expect(q("offer-name-box")).toBeNull();
    expect(f.saveName).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(q("offer-name-change"));
  });
});

describe("the one line under Copy invite link", () => {
  it("Hermes: today's line, with sharing stays on, and no OpenClaw sentence", async () => {
    await open();
    expect(text("offer-last-line")).toBe(
      "Friends get only what is switched on. Their tasks run on your computer and need an AI key, which you add once. Sharing stays on until you turn it off in Settings.",
    );
    expect(q("offer-changes")).toBeNull();
    expect(q("offer-background")).toBeNull();
  });

  it("OpenClaw: one line with the OpenClaw sentence inside it, whether or not tools were removed", async () => {
    await open(fake(base({ runtime: "openclaw" })));
    expect(text("offer-last-line")).toBe(
      "Friends' tasks use your AI account. While you share, your own agents do a little less. Sharing stays on until you turn it off in Settings.",
    );
    expect(OPENCLAW_SHARING_CHANGES).toBe("While you share, your own agents do a little less.");
    expect(q("offer-changes")).toBeNull();
    expect(q("offer-background")).toBeNull();
    for (const c of mounted) void unmount(c);
    mounted = [];
    document.body.innerHTML = "";
    await open(fake(base({ runtime: "openclaw", toolProfileRemoved: true, subscriptions: ["openai_codex"] })));
    expect(text("offer-last-line")).toBe(
      "Friends' tasks use your AI account. While you share, your own agents do a little less. Sharing stays on until you turn it off in Settings.",
    );
  });

  it("follows the key, saying OpenRouter credit first, and keeps the OpenClaw sentence", async () => {
    await open(fake(base({ keySaved: true })));
    expect(text("offer-last-line")).toBe(
      "Friends' tasks are paid from your OpenRouter credit. Sharing stays on until you turn it off in Settings.",
    );
    for (const c of mounted) void unmount(c);
    mounted = [];
    document.body.innerHTML = "";
    await open(fake(base({ runtime: "openclaw", keySaved: true })));
    expect(text("offer-last-line")).toBe(
      "Friends' tasks are paid from your OpenRouter credit. While you share, your own agents do a little less. Sharing stays on until you turn it off in Settings.",
    );
  });
});

describe("the sharing window", () => {
  it("shows the screen the main window asked for", async () => {
    mounted.push(
      mount(SharingWindow, {
        target: document.body,
        props: { view: async () => ({ view: "offer" as const, form: "save" as const, runtime: null, cardLimitUsd: "" }) },
      }),
    );
    await settle();
    expect(q("offer-screen")).not.toBeNull();
  });

  it("falls back to the key step when what to show can't be read", async () => {
    mounted.push(
      mount(SharingWindow, {
        target: document.body,
        props: { view: async () => Promise.reject(new Error("no")) },
      }),
    );
    await settle();
    expect(q("offer-screen")).toBeNull();
    expect(q("sharing-window")!.children.length).toBeGreaterThan(0);
  });
});
