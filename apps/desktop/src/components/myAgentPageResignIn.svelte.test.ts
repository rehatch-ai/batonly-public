// @vitest-environment happy-dom
//
// Re-sign-in: a stopped card whose sign-in is unusable shows the
// "Your agent needs you to sign in again." line and a "Sign in" button that
// re-runs the sign-in.

import { flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import { SIGN_IN_AGAIN, SIGN_IN_BUTTON, SIGN_IN_FAILED } from "../lib/boxSetup";
import { ownerGroups, type ActivityLike } from "../lib/ownerCards";
import MyAgentPage from "./MyAgentPage.svelte";

const NOW = Date.parse("2026-12-15T15:00:00");
const iso = (s: string) => new Date(Date.parse(s)).toISOString();
let mounted: Record<string, unknown>[] = [];
afterEach(() => {
  for (const m of mounted) unmount(m);
  mounted = [];
  document.body.innerHTML = "";
});

function signInCard(): ActivityLike {
  return {
    recent: [
      {
        task_id: "s1",
        state: "TASK_STATE_CANCELED",
        reason: "sign_in_required",
        ended_at: iso("2026-12-15T14:00:00"),
      },
    ],
  };
}

describe("re-sign-in on a stopped card", () => {
  it("marks the row and words the cause with the sign-in line", () => {
    const g = ownerGroups([], signInCard(), NOW, undefined, true);
    expect(g.finished).toHaveLength(1);
    const row = g.finished[0]!;
    expect(row.signInRequired).toBe(true);
    expect(row.cause).toBe(SIGN_IN_AGAIN);
  });

  it("shows the line and a Sign in button, and clicking it calls onSignIn once", async () => {
    const onSignIn = vi.fn(async () => {});
    const props = {
      groups: ownerGroups([], signInCard(), NOW, undefined, true),
      hasPeople: true,
      onOpenCard: vi.fn(),
      onStop: vi.fn(() => Promise.resolve()),
      onOffers: vi.fn(),
      onSignIn,
    };
    mounted.push(mount(MyAgentPage, { target: document.body, props }));
    flushSync();

    const row = document.querySelector('[data-testid="finished-today"]');
    expect(row?.textContent).toContain(SIGN_IN_AGAIN);
    const button = row?.querySelector('[data-testid="finished-sign-in"]') as HTMLButtonElement;
    expect(button.textContent?.trim()).toBe(SIGN_IN_BUTTON);
    expect(button.disabled).toBe(false);

    button.click();
    button.click();
    await Promise.resolve();
    await Promise.resolve();
    expect(onSignIn).toHaveBeenCalledTimes(1);
    expect(onSignIn).toHaveBeenCalledWith("s1");
  });

  it.each([
    ["sign_in_failed", SIGN_IN_FAILED],
    ["sign_in_canceled", "Sign-in was canceled. Try again."],
    ["sign_in_timed_out", "Sign-in timed out. Try again."],
  ])("reports %s and keeps the button", async (code, message) => {
    const onSignIn = vi.fn(async () => {
      throw { code };
    });
    const props = {
      groups: ownerGroups([], signInCard(), NOW, undefined, true),
      hasPeople: true,
      onOpenCard: vi.fn(),
      onStop: vi.fn(() => Promise.resolve()),
      onOffers: vi.fn(),
      onSignIn,
    };
    mounted.push(mount(MyAgentPage, { target: document.body, props }));
    flushSync();

    const row = document.querySelector('[data-testid="finished-today"]')!;
    const button = row.querySelector('[data-testid="finished-sign-in"]') as HTMLButtonElement;
    button.click();
    await Promise.resolve();
    await Promise.resolve();
    flushSync();

    expect(row.querySelector('[data-testid="finished-sign-in-failed"]')?.textContent?.trim()).toBe(
      message,
    );
    expect((row.querySelector('[data-testid="finished-sign-in"]') as HTMLButtonElement).disabled).toBe(false);
  });
});
