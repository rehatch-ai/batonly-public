// @vitest-environment happy-dom
//
// Opt-in usage counts (G22b #1228): the one question, the Settings switch,
// "What was sent", and the setup-flow event points.

import { readFileSync } from "node:fs";
import { flushSync, mount, unmount } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../lib/api", () => ({
  api: {
    vitalsStatus: vi.fn(),
    vitalsSet: vi.fn(),
    vitalsResetId: vi.fn(),
    vitalsNote: vi.fn(),
    openPrivacyNotice: vi.fn(),
  },
}));

import { api } from "../lib/api";
import type { VitalsStatus } from "../lib/api";
import { VITALS_INTRO, VITALS_SENT_LIST, VITALS_WHAT_IS_SENT, failureCode, sentLine } from "../lib/vitals";
import VitalsConsent from "./VitalsConsent.svelte";
import VitalsSetting from "./VitalsSetting.svelte";

const mocked = vi.mocked(api);

function polyfillDialog() {
  const proto = HTMLDialogElement.prototype;
  proto.showModal = function (this: HTMLDialogElement) {
    this.setAttribute("open", "");
  };
  proto.close = function (this: HTMLDialogElement) {
    this.removeAttribute("open");
    this.dispatchEvent(new Event("close"));
  };
}
async function settle() {
  for (let i = 0; i < 5; i++) {
    await Promise.resolve();
    await new Promise((r) => setTimeout(r, 0));
    flushSync();
  }
}
const q = (id: string) => document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const btn = (id: string) => q(id) as HTMLButtonElement;
const status = (over: Partial<VitalsStatus> = {}): VitalsStatus => ({ asked: true, enabled: false, sent: [], ...over });

let mounted: Record<string, unknown>[] = [];
beforeEach(() => {
  polyfillDialog();
  vi.clearAllMocks();
  mocked.vitalsStatus.mockResolvedValue(status());
  mocked.vitalsSet.mockImplementation(async (on) => status({ enabled: on }));
  mocked.vitalsResetId.mockResolvedValue(status({ enabled: true }));
  mocked.openPrivacyNotice.mockResolvedValue(undefined);
});
afterEach(() => {
  for (const c of mounted) void unmount(c);
  mounted = [];
  flushSync();
  document.body.innerHTML = "";
});

describe("the one question", () => {
  async function open() {
    const onDone = vi.fn();
    mounted.push(mount(VitalsConsent, { target: document.body, props: { onDone } }));
    flushSync();
    await settle();
    return { onDone };
  }
  it("shows the short words, a closed What is sent link, and lists exactly what is sent, and what never is", async () => {
    await open();
    const d = q("vitals-what-is-sent") as HTMLDetailsElement;
    expect(d.open).toBe(false);
    expect(d.querySelector("summary")?.textContent).toBe(VITALS_WHAT_IS_SENT);
    expect(VITALS_WHAT_IS_SENT).toBe("What is sent");
    expect(document.body.querySelector("dialog")!.textContent).toContain(VITALS_INTRO);
    expect(VITALS_INTRO).toBe("Send a few usage counts, with no name or account? Never your tasks or files. You can change this in Settings.");
    d.open = true;
    flushSync();
    const rows = [...document.body.querySelectorAll('[data-testid="vitals-list"] li')].map((l) => l.textContent);
    expect(rows).toEqual(VITALS_SENT_LIST);
    expect(rows).toHaveLength(2);
    expect(rows[0]).toBe("That Batonly opened, that an update was installed, that sharing was still on when Batonly started a week or more after your yes, and a short code if Batonly crashed.");
    expect(rows.join(" ")).not.toContain("step of setup");
    expect(rows.join(" ")).toContain("random number");
    expect(q("vitals-never")?.textContent).toContain("Your tasks or files, the names of your agents, devices or the people you pair with");
    expect(q("vitals-never")?.textContent).not.toContain("internet address");
    expect(q("vitals-ip")?.textContent).toContain("does not store it");
  });
  it("spaces the paragraphs inside the open What is sent panel", async () => {
    const src = readFileSync("src/components/VitalsConsent.svelte", "utf8");
    expect(src).toMatch(/details > \* \+ \* \{\s*margin-top: 10px;\s*\}/);
  });
  it("sends nothing and answers nothing until a button is pressed", async () => {
    await open();
    expect(mocked.vitalsSet).not.toHaveBeenCalled();
  });
  it("yes turns it on, no turns it off, and either closes the question", async () => {
    const a = await open();
    btn("vitals-yes").click();
    await settle();
    expect(mocked.vitalsSet).toHaveBeenCalledWith(true);
    expect(a.onDone).toHaveBeenCalled();
    for (const c of mounted) void unmount(c);
    mounted = [];
    document.body.innerHTML = "";
    const b = await open();
    btn("vitals-no").click();
    await settle();
    expect(mocked.vitalsSet).toHaveBeenLastCalledWith(false);
    expect(b.onDone).toHaveBeenCalled();
  });
  it("Escape answers nothing (it asks again next time)", async () => {
    const { onDone } = await open();
    (document.body.querySelector("dialog") as HTMLDialogElement).close();
    await settle();
    expect(mocked.vitalsSet).not.toHaveBeenCalled();
    expect(onDone).toHaveBeenCalled();
  });
  it("a failed answer says so and stays", async () => {
    mocked.vitalsSet.mockRejectedValue({ code: "terms_not_accepted" });
    const { onDone } = await open();
    btn("vitals-yes").click();
    await settle();
    expect(q("vitals-error")?.textContent).toContain("ask again next time");
    expect(onDone).not.toHaveBeenCalled();
  });
  it("opens the privacy notice through the fixed-address command", async () => {
    await open();
    (q("vitals-what-is-sent") as HTMLDetailsElement).open = true;
    flushSync();
    btn("vitals-notice").click();
    await settle();
    expect(mocked.openPrivacyNotice).toHaveBeenCalledTimes(1);
  });
  it("has a name for assistive technology", async () => {
    await open();
    const d = document.body.querySelector("dialog") as HTMLDialogElement;
    expect(document.getElementById(d.getAttribute("aria-labelledby") as string)?.textContent).toContain("Help improve Batonly");
  });
});

describe("the Settings switch", () => {
  async function open() {
    mounted.push(mount(VitalsSetting, { target: document.body }));
    flushSync();
    await settle();
  }
  it("is off by default, and turning it on or off asks the app", async () => {
    await open();
    expect(q("vitals-state")?.textContent).toContain("Nothing is sent");
    expect(q("vitals-reset")).toBeNull();
    const sw = q("vitals-switch") as HTMLInputElement;
    sw.checked = true;
    sw.dispatchEvent(new Event("change", { bubbles: true }));
    await settle();
    expect(mocked.vitalsSet).toHaveBeenCalledWith(true);
    expect(q("vitals-state")?.textContent).toContain("On.");
    expect(q("vitals-reset")).not.toBeNull();
    sw.checked = false;
    sw.dispatchEvent(new Event("change", { bubbles: true }));
    await settle();
    expect(mocked.vitalsSet).toHaveBeenLastCalledWith(false);
  });
  it("reset install id asks the app", async () => {
    mocked.vitalsStatus.mockResolvedValue(status({ enabled: true }));
    await open();
    btn("vitals-reset").click();
    await settle();
    expect(mocked.vitalsResetId).toHaveBeenCalledTimes(1);
  });
  it("shows what was sent exactly, newest first, as plain text", async () => {
    const body = { event: "<img src=x>setup_failed:relay_unreachable", install_id: "id", app_version: "0.9.1", os: "macos", ts: 1_800_000_000 };
    const row = { body, outcome: "no_answer" as const };
    mocked.vitalsStatus.mockResolvedValue(
      status({
        enabled: true,
        sent: [{ body: { event: "app_opened", install_id: "id", app_version: "0.9.1", os: "macos", ts: 1_799_999_999 }, outcome: "refused" }, row],
      }),
    );
    await open();
    const rows = [...document.body.querySelectorAll('[data-testid="vitals-sent-row"]')];
    expect(rows).toHaveLength(2);
    expect(rows[0]?.textContent).toContain("relay_unreachable");
    expect(rows[1]?.textContent).toContain("app_opened");
    expect(document.body.querySelector("img")).toBeNull();
    expect(rows[0]?.textContent).toBe(sentLine(row));
    expect(rows[0]?.textContent).toContain("no answer");
    expect(rows[1]?.textContent).toContain("refused by the server");
  });
  it("says nothing sent yet, and a first look that fails stays quiet", async () => {
    await open();
    expect(q("vitals-sent-none")?.textContent).toContain("Nothing has been sent");
    for (const c of mounted) void unmount(c);
    mounted = [];
    document.body.innerHTML = "";
    mocked.vitalsStatus.mockRejectedValue(new Error("x"));
    await open();
    expect(document.body.querySelector('[role="alert"]')).toBeNull();
    expect((q("vitals-switch") as HTMLInputElement).disabled).toBe(true);
  });
  it("a switch that fails says so", async () => {
    mocked.vitalsSet.mockRejectedValue({ code: "terms_not_accepted" });
    await open();
    const sw = q("vitals-switch") as HTMLInputElement;
    sw.checked = true;
    sw.dispatchEvent(new Event("change", { bubbles: true }));
    await settle();
    expect(q("vitals-setting-error")?.textContent).toContain("Nothing will be sent until it is fixed");
  });
  it("a switch that fails while on says it is still on", async () => {
    mocked.vitalsStatus.mockResolvedValue(status({ enabled: true }));
    mocked.vitalsResetId.mockRejectedValue({ code: "x" });
    await open();
    btn("vitals-reset").click();
    await settle();
    expect(q("vitals-setting-error")?.textContent).toContain("It is still on");
  });
  it("a no that could not be saved shows the state the app holds (off, nothing sent)", async () => {
    mocked.vitalsStatus.mockResolvedValueOnce(status({ enabled: true })).mockResolvedValue(status({ enabled: false }));
    mocked.vitalsSet.mockRejectedValue({ code: "vitals_not_saved" });
    await open();
    const sw = q("vitals-switch") as HTMLInputElement;
    sw.checked = false;
    sw.dispatchEvent(new Event("change", { bubbles: true }));
    await settle();
    expect(q("vitals-state")?.textContent).toContain("Nothing is sent");
    expect(q("vitals-setting-error")?.textContent).toContain("until it is fixed");
  });
  it("labels the switch by its heading and describes it by its state", async () => {
    await open();
    const sw = q("vitals-switch") as HTMLInputElement;
    expect(document.getElementById(sw.getAttribute("aria-labelledby") as string)?.textContent).toContain("Usage counts");
    expect(document.getElementById(sw.getAttribute("aria-describedby") as string)?.textContent).toContain("Nothing is sent");
  });
});

describe("the helpers", () => {
  it("a failure code is only a plain machine code", () => {
    expect(failureCode({ code: "relay_unreachable" })).toBe("relay_unreachable");
    expect(failureCode({ code: "/Users/me/x" })).toBe("other");
    expect(failureCode({ code: "Sam's laptop" })).toBe("other");
    expect(failureCode(new Error("boom"))).toBe("other");
    expect(failureCode(null)).toBe("other");
  });
  it("what the consent lists names nothing identifying", () => {
    const all = VITALS_SENT_LIST.join(" ");
    for (const bad of ["path", "file name", "agent name"]) expect(all.toLowerCase()).not.toContain(bad);
  });
});
