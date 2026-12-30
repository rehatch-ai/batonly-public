// @vitest-environment happy-dom
//
// Settings → Send feedback, through the real components with the Rust side
// (lib/api) replaced.

import { flushSync, mount, unmount } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../lib/api", () => ({
  api: {
    feedbackPreview: vi.fn(),
    feedbackSend: vi.fn(),
  },
}));

import { api } from "../lib/api";
import FeedbackSheet from "./FeedbackSheet.svelte";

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

const clean = (s: string | null | undefined) => s?.replace(/\s+/g, " ").trim() ?? "";
const q = (sel: string) => document.body.querySelector<HTMLElement>(sel);
const button = (id: string) => q(`[data-testid="${id}"]`) as HTMLButtonElement;
function type(value: string) {
  const t = q('[data-testid="feedback-text"]') as HTMLTextAreaElement;
  t.value = value;
  t.dispatchEvent(new Event("input", { bubbles: true }));
  flushSync();
}
async function press(id: string) {
  button(id).click();
  flushSync();
  await settle();
}

let mounted: Record<string, unknown>[] = [];
async function open() {
  const onClose = vi.fn();
  mounted.push(mount(FeedbackSheet, { target: document.body, props: { onClose } }));
  flushSync();
  await settle();
  return { onClose };
}

beforeEach(() => {
  polyfillDialog();
  vi.clearAllMocks();
  mocked.feedbackPreview.mockImplementation(async (text: string) => ({
    body: `${text}\n\n---\nBatonly 1.0.0 (beta)\nmacos aarch64\n`,
    destination: "github_issue",
    token: `tok:${text}`,
  }));
  mocked.feedbackSend.mockResolvedValue(undefined);
});
afterEach(() => {
  for (const c of mounted) void unmount(c);
  mounted = [];
  flushSync();
  document.body.innerHTML = "";
});

describe("Send feedback", () => {
  it("says what is included and where it goes, and has no logs option", async () => {
    await open();
    expect(clean(q("#feedback-title")?.textContent)).toBe("Send feedback");
    expect(clean(q('[data-testid="feedback-holds"]')?.textContent)).toContain("no keys, no logs");
    const goes = clean(q('[data-testid="feedback-goes"]')?.textContent);
    expect(goes).toContain("GitHub receives the text as soon as the page opens");
    expect(goes).toContain("browser history");
    expect(goes).toContain("sign-in page receives the address too");
    expect(goes).toContain("new-issue form");
    expect(goes).not.toContain("private for now");
    expect(document.body.querySelector('input[type="checkbox"]')).toBeNull();
    expect(clean(document.body.textContent).toLowerCase()).not.toContain("include logs");
  });

  it("can't preview or send an empty text, and sends nothing by opening", async () => {
    await open();
    expect(button("feedback-preview").disabled).toBe(true);
    expect(button("feedback-send").disabled).toBe(true);
    expect(mocked.feedbackPreview).not.toHaveBeenCalled();
    expect(mocked.feedbackSend).not.toHaveBeenCalled();
  });

  it("must show the report before it can be opened, and opens exactly the text shown", async () => {
    await open();
    type("The inbox is slow.");
    expect(button("feedback-send").disabled).toBe(true);
    await press("feedback-preview");
    expect(clean(q('[data-testid="feedback-body"]')?.textContent)).toBe(
      "The inbox is slow. --- Batonly 1.0.0 (beta) macos aarch64",
    );
    expect(button("feedback-send").disabled).toBe(false);
    await press("feedback-send");
    expect(mocked.feedbackSend).toHaveBeenCalledTimes(1);
    expect(mocked.feedbackSend.mock.calls[0]).toEqual(["The inbox is slow.", "tok:The inbox is slow."]);
    const opened = clean(q('[data-testid="feedback-opened"]')?.textContent);
    expect(opened).toContain("GitHub has received the text in the address");
    expect(opened).toContain("browser history");
    expect(opened).toContain("only when you press Submit");
    expect(opened).not.toContain("Nothing is sent");
  });

  it("changing the text hides the old report and needs a new look before opening", async () => {
    await open();
    type("first");
    await press("feedback-preview");
    expect(button("feedback-send").disabled).toBe(false);
    type("first, and more");
    expect(q('[data-testid="feedback-body"]')).toBeNull();
    expect(button("feedback-send").disabled).toBe(true);
    await press("feedback-send");
    expect(mocked.feedbackSend).not.toHaveBeenCalled();
  });

  it("shows the app's refusal in words and offers no send", async () => {
    mocked.feedbackPreview.mockRejectedValue({ code: "feedback_has_secret", params: {} });
    await open();
    type("my key is sk-or-v1-x");
    await press("feedback-preview");
    expect(clean(q('[data-testid="feedback-error"]')?.textContent)).toContain("an invite link");
    expect(q('[data-testid="feedback-body"]')).toBeNull();
    expect(button("feedback-send").disabled).toBe(true);
  });

  it("a report that changed since it was shown asks for a new look", async () => {
    mocked.feedbackSend.mockRejectedValue({ code: "feedback_preview_changed", params: {} });
    await open();
    type("hello");
    await press("feedback-preview");
    await press("feedback-send");
    expect(clean(q('[data-testid="feedback-error"]')?.textContent)).toContain("has changed since it was shown");
    expect(q('[data-testid="feedback-opened"]')).toBeNull();
  });

  it("names the address by hand when the browser can't open", async () => {
    mocked.feedbackSend.mockRejectedValue({ code: "open_failed", params: { url: "https://github.com/o/r/issues/new" } });
    await open();
    type("hello");
    await press("feedback-preview");
    await press("feedback-send");
    expect(clean(q('[data-testid="feedback-error"]')?.textContent)).toContain("https://github.com/o/r/issues/new");
    expect(q('[data-testid="feedback-opened"]')).toBeNull();
  });

  it("Cancel closes without calling the app", async () => {
    const { onClose } = await open();
    const cancel = [...document.body.querySelectorAll("button")].find((b) => b.textContent === "Cancel")!;
    cancel.click();
    flushSync();
    expect(onClose).toHaveBeenCalled();
    expect(mocked.feedbackPreview).not.toHaveBeenCalled();
    expect(mocked.feedbackSend).not.toHaveBeenCalled();
  });
});
