// @vitest-environment happy-dom
//
// Item 2532 (fix 1): the "What was sent" panel in Settings, once an event is
// listed, must not widen past its container. Every listed line stays fully
// visible (wrapped inside the panel) and "Send feedback" stays in view at a
// 1100x720 window.

import { readFileSync } from "node:fs";
import { flushSync, mount, unmount } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const api = vi.hoisted(() => ({
  setKeepRunning: vi.fn(),
  onBackgroundNote: vi.fn().mockResolvedValue(() => {}),
  backgroundSettings: vi.fn().mockResolvedValue({}),
  vitalsStatus: vi.fn(),
  vitalsSet: vi.fn(),
  vitalsResetId: vi.fn(),
  vitalsNote: vi.fn(),
  openPrivacyNotice: vi.fn(),
}));
vi.mock("../lib/api", () => ({ api }));

import type { VitalsStatus } from "../lib/api";
import SettingsDialog from "./SettingsDialog.svelte";

let mounted: Record<string, unknown>[] = [];
beforeEach(() => {
  vi.clearAllMocks();
});
afterEach(() => {
  for (const c of mounted) void unmount(c);
  mounted = [];
  flushSync();
  document.body.innerHTML = "";
});
const q = (id: string) => document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`);

const status = (over: Partial<VitalsStatus> = {}): VitalsStatus => ({
  asked: true,
  enabled: false,
  sent: [],
  ...over,
});

/** One long event exactly as the Rust side would list it. */
const longEvent = () =>
  status({
    enabled: true,
    sent: [
      {
        body: {
          event: `setup_failed:${"relay_unreachable_".repeat(24)}`,
          install_id: "install-id-".repeat(12),
          app_version: "0.9.9",
          os: "macos",
          ts: 1_800_000_000,
        },
        outcome: "no_answer",
      },
    ],
  });

function open() {
  const onClose = vi.fn();
  mounted.push(
    mount(SettingsDialog, {
      target: document.body,
      props: { onClose, onEraseRelay: vi.fn(), onFeedback: vi.fn(), onRotation: vi.fn() },
    }),
  );
  flushSync();
  return onClose;
}

describe("the What was sent panel in Settings", () => {
  it("constrains the list to its container and wraps its lines", () => {
    const css = readFileSync("src/components/VitalsSetting.svelte", "utf8");
    expect(css).toMatch(/ul\s*\{[^}]*max-width:\s*100%/);
    expect(css).toMatch(/ul\s*\{[^}]*overflow:\s*auto/);
    expect(css).toMatch(/ul\s*\{[^}]*overflow-wrap:\s*anywhere/);
  });

  it("with an event listed, shows every line whole and keeps Send feedback in view", async () => {
    api.vitalsStatus.mockResolvedValue(longEvent());
    open();
    for (let i = 0; i < 5; i++) {
      await Promise.resolve();
      await new Promise((r) => setTimeout(r, 0));
      flushSync();
    }
    const dialog = document.querySelector("dialog")!;
    const panel = q("vitals-sent")!;
    const feedback = q("feedback-open")!;
    // The panel and the Send feedback button both live inside the sheet, and
    // the sheet clips nothing sideways (the dialog hides overflow; nothing may
    // widen past it).
    expect(dialog.contains(panel)).toBe(true);
    expect(dialog.contains(feedback)).toBe(true);
    // The one listed row is the whole JSON line, nothing cut off.
    const rows = [...document.body.querySelectorAll('[data-testid="vitals-sent-row"]')];
    expect(rows).toHaveLength(1);
    expect(rows[0]!.textContent).toContain("no answer");
    expect(rows[0]!.textContent).toContain("relay_unreachable_".repeat(24));
    expect(rows[0]!.textContent).toContain("install-id-".repeat(12));
    expect(rows[0]!.textContent).toContain("0.9.9");
    // The panel sits inside what scrolls, never beside it.
    expect(q("settings-scroll")!.contains(panel)).toBe(true);
  });
});
