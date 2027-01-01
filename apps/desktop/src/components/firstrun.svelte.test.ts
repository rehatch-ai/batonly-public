// @vitest-environment happy-dom
//
// W4 and W5: the sharer's invite screen offers the download link before
// the invite (with a copy button), and the Beta terms link is always in
// Settings > About (the first-run screen is the terms tick box, terms.svelte.test.ts).

import { flushSync, mount, unmount } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DOWNLOAD_URL } from "../lib/site";

vi.mock("../lib/api", () => ({
  api: {
    pairLinkRelay: vi.fn(),
    pairingState: vi.fn(),
    pairingQr: vi.fn(),
    pairCancel: vi.fn(),
    onPairingChanged: vi.fn(),
    backgroundSettings: vi.fn(),
    setKeepRunning: vi.fn(),
    onBackgroundNote: vi.fn(),
    openBetaTerms: vi.fn(),
    keyLimits: vi.fn(),
    autoPay: vi.fn(async () => null),
  },
}));

import { api } from "../lib/api";
import { kept } from "../lib/kept";
import PairDialog from "./PairDialog.svelte";
import SettingsDialog from "./SettingsDialog.svelte";

const mocked = vi.mocked(api);
let mounted: Record<string, unknown>[] = [];
const clean = (s: string | null | undefined) => s?.replace(/\s+/g, " ").trim() ?? "";
const settle = async () => {
  for (let i = 0; i < 5; i++) await Promise.resolve();
  flushSync();
};

let writeText: ReturnType<typeof vi.fn>;

beforeEach(() => {
  const proto = HTMLDialogElement.prototype;
  proto.showModal = function (this: HTMLDialogElement) {
    this.setAttribute("open", "");
  };
  proto.close = function (this: HTMLDialogElement) {
    this.removeAttribute("open");
    this.dispatchEvent(new Event("close"));
  };
  vi.clearAllMocks();
  localStorage.clear();
  // Drafts and the pairing name are kept by the Rust side (lib/kept.ts); the window's copy starts empty.
  kept.clear();
  mocked.keyLimits.mockResolvedValue({
    stored_unreadable: false,
    spend_usd: "10.00",
    lifetime_s: 172_800,
    min_spend_usd: "0.000001",
    max_spend_usd: "1000.00",
    min_lifetime_s: 93_600,
    max_lifetime_s: 2_678_400,
    default_spend_usd: "10.00",
    default_lifetime_s: 172_800,
  });
  mocked.pairLinkRelay.mockResolvedValue(null);
  mocked.pairingState.mockResolvedValue(null);
  mocked.pairingQr.mockResolvedValue(null);
  mocked.pairCancel.mockResolvedValue(undefined);
  mocked.onPairingChanged.mockResolvedValue(() => {});
  mocked.backgroundSettings.mockResolvedValue({ keep_running: false } as never);
  mocked.onBackgroundNote.mockResolvedValue(() => {});
  mocked.openBetaTerms.mockResolvedValue(undefined);
  writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
});

afterEach(() => {
  for (const c of mounted) void unmount(c);
  mounted = [];
  flushSync();
  document.body.innerHTML = "";
});

describe("the invite screen: install first, then invite (W4)", () => {
  async function openMakeLink() {
    mounted.push(mount(PairDialog, { target: document.body, props: { onClose: vi.fn() } }));
    flushSync();
    const show = document.body.querySelector<HTMLInputElement>('input[type="radio"][value="show"]')!;
    show.checked = true;
    show.dispatchEvent(new Event("change", { bubbles: true }));
    await settle();
  }
  const line = () => document.body.querySelector('[data-testid="install-first"]');
  const copyButton = () =>
    [...document.body.querySelectorAll("button")].find((b) => /download link|Copied/.test(b.textContent ?? ""))!;

  it("shows the line and the download link when making an invite, not when joining", async () => {
    mounted.push(mount(PairDialog, { target: document.body, props: { onClose: vi.fn() } }));
    flushSync();
    expect(line()).toBeNull();
    for (const c of mounted) void unmount(c);
    mounted = [];
    document.body.innerHTML = "";

    await openMakeLink();
    expect(clean(line()?.textContent)).toContain(
      "They don't have Batonly yet? Send the download link first, then make the link when they're ready. Links last 15 minutes.",
    );
    expect(clean(line()?.querySelector("code")?.textContent)).toBe(DOWNLOAD_URL);
  });

  it("copies the download link to the clipboard", async () => {
    await openMakeLink();
    copyButton().click();
    await settle();
    expect(writeText).toHaveBeenCalledExactlyOnceWith("https://batonly.ai/download");
    expect(clean(copyButton().textContent)).toBe("Copied");
  });

  it("falls back to selecting the link when the clipboard refuses", async () => {
    writeText.mockRejectedValue(new Error("denied"));
    await openMakeLink();
    copyButton().click();
    await settle();
    expect(clean(document.body.querySelector('[role="alert"]')?.textContent)).toBe(
      "Couldn't copy. Select the link and copy it instead.",
    );
    expect(clean(copyButton().textContent)).toBe("Copy download link");
  });

  it("clears the copy-failed alert once a copy works", async () => {
    writeText.mockRejectedValueOnce(new Error("denied"));
    await openMakeLink();
    copyButton().click();
    await settle();
    expect(document.body.querySelector('[role="alert"]')).not.toBeNull();
    copyButton().click();
    await settle();
    expect(writeText).toHaveBeenCalledTimes(2);
    expect(document.body.querySelector('[role="alert"]')).toBeNull();
    expect(clean(copyButton().textContent)).toBe("Copied");
  });
});

describe("the beta terms link (W5)", () => {
  const note = () => document.body.querySelector('[data-testid="age-terms"]');
  const termsButton = () =>
    [...note()!.querySelectorAll("button")].find((b) => clean(b.textContent) === "Beta terms")!;

  it("opens the beta terms through the fixed-address command, and says where they are if that fails", async () => {
    mounted.push(mount(SettingsDialog, { target: document.body, props: { onClose: vi.fn(), onEraseRelay: vi.fn(), onFeedback: vi.fn(), onRotation: vi.fn() } }));
    await settle();
    expect(note()!.querySelector("a")).toBeNull();
    termsButton().click();
    await settle();
    expect(mocked.openBetaTerms).toHaveBeenCalledExactlyOnceWith();
    expect(document.body.querySelector('[role="alert"]')).toBeNull();

    mocked.openBetaTerms.mockRejectedValue({ code: "open_failed", params: { url: "https://batonly.ai/beta-terms" } });
    termsButton().click();
    await settle();
    const alert = document.body.querySelector('[role="alert"]');
    expect(clean(alert?.textContent)).toBe("Couldn't open your browser. Go to https://batonly.ai/beta-terms yourself.");
  });

  it("is always in Settings > About", async () => {
    mounted.push(mount(SettingsDialog, { target: document.body, props: { onClose: vi.fn(), onEraseRelay: vi.fn(), onFeedback: vi.fn(), onRotation: vi.fn() } }));
    await settle();
    const headings = [...document.body.querySelectorAll("h3")].map((h) => clean(h.textContent));
    expect(headings).toContain("About");
    expect(clean(note()?.textContent)).toBe("Beta terms");
    expect(clean(note()?.textContent)).not.toContain("18 or older");
    expect(clean(note()?.textContent)).not.toContain("old enough");
  });
});
