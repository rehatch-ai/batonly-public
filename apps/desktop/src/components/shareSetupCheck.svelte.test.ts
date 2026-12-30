// @vitest-environment happy-dom
//
// #1516: removing what OpenClaw's setup left, and putting the file back, on the check's list. Through the real
// component with the adapter (lib/shareSetupApi) replaced; the system question itself is Rust's (share_setup.rs).
import { flushSync, mount, unmount } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../lib/shareSetupApi", () => ({
  shareSetupApi: { removeSettings: vi.fn(), restoreSettings: vi.fn() },
}));

import { shareSetupApi } from "../lib/shareSetupApi";
import { CODEX_INSTALLED_LINE } from "../lib/checkWords";
import type { CheckLine } from "../lib/shareSetup";
import ShareSetupCheck from "./ShareSetupCheck.svelte";

const api = vi.mocked(shareSetupApi);

async function settle() {
  for (let i = 0; i < 5; i++) {
    await Promise.resolve();
    await new Promise((r) => setTimeout(r, 0));
    flushSync();
  }
}
const clean = (s: string | null | undefined) => s?.replace(/\s+/g, " ").trim() ?? "";
const q = (id: string) => document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const text = (id: string) => clean(q(id)?.textContent);
async function press(id: string) {
  (q(id) as HTMLButtonElement).click();
  flushSync();
  await settle();
}
const refused = (p: Record<string, string>): CheckLine => ({
  code: "openclaw_settings_refused",
  status: "fail",
  params: { plugins: "", others: "0", removable: "", codex_installed: "false", ...p },
});
const err = (code: string, params: Record<string, string> = {}) => ({ code, params });

let mounted: Record<string, unknown>[] = [];
function show(lines: CheckLine[] | null, onRecheck = vi.fn(async () => {})) {
  const props = $state({ lines, busy: false, onRecheck });
  mounted.push(mount(ShareSetupCheck, { target: document.body, props }));
  flushSync();
  return { props, onRecheck };
}

beforeEach(() => vi.clearAllMocks());
afterEach(() => {
  for (const c of mounted) void unmount(c);
  mounted = [];
  document.body.innerHTML = "";
});

describe("the Remove button (#1516)", () => {
  it("one setting: 'Remove it…'; two: 'Remove them…'", () => {
    show([refused({ removable: "tools.profile", others: "1" })]);
    expect(text("share-fix-remove")).toBe("Remove it…");
    unmount(mounted.pop()!);
    document.body.innerHTML = "";
    show([refused({ removable: "plugins.entries.codex,tools.profile", plugins: "codex", others: "1" })]);
    expect(text("share-fix-remove")).toBe("Remove them…");
  });

  it("no button when Codex is installed: only its line", () => {
    show([refused({ codex_installed: "true", plugins: "codex", others: "1", removable: "" })]);
    expect(q("share-fix-remove")).toBeNull();
    expect(document.body.textContent).toContain(CODEX_INSTALLED_LINE);
  });

  it("no button when nothing may be removed, or without a way to check again", () => {
    show([refused({ others: "1" })]);
    expect(q("share-fix-remove")).toBeNull();
    unmount(mounted.pop()!);
    document.body.innerHTML = "";
    const props = $state({ lines: [refused({ removable: "tools.profile" })], busy: false });
    mounted.push(mount(ShareSetupCheck, { target: document.body, props }));
    flushSync();
    expect(q("share-fix-remove")).toBeNull();
  });

  it("mixed set: screen words, a copyable box of commands, and the Remove button for the subset", () => {
    const { props } = show([
      refused({
        removable: "skills.install",
        unset: "plugins.entries.codex,agents.defaults.models.openrouter/anthropic/claude-haiku-5.5",
        plugins: "codex",
        others: "1",
      }),
    ]);
    expect(text("share-fix-remove")).toBe("Remove it…");
    expect(q("share-check-mixed")).not.toBeNull();
    expect(text("share-check-commands")).toBe(
      "openclaw config unset plugins.entries.codex openclaw config unset agents.defaults.models.openrouter/anthropic/claude-haiku-5.5",
    );
    expect(document.body.textContent).toContain("Batonly hasn't changed anything.");
    expect(document.body.textContent).toContain("First remove these yourself, by typing each line in a terminal:");
    expect(document.body.textContent).toContain("This changes OpenClaw for all your agents, and Batonly keeps no copy of these");
    expect(document.body.textContent).toContain(
      'Then press "Check again", and Batonly can remove the rest for you: skills.install. Or share from a separate OpenClaw.',
    );
    expect(q("share-check-again")?.textContent).toBe("Check again");
    expect(q("share-fix-remove")).not.toBeNull();
    expect(props.lines).toHaveLength(1);
  });

  it("removed: says so while it checks again", async () => {
    const { props, onRecheck } = show([refused({ removable: "tools.profile" })]);
    let finish!: () => void;
    onRecheck.mockImplementation(() => {
      props.lines = null;
      props.busy = true;
      return new Promise<void>((r) => (finish = r));
    });
    api.removeSettings.mockResolvedValue();
    await press("share-fix-remove");
    expect(api.removeSettings).toHaveBeenCalledOnce();
    expect(text("share-fix-removed")).toBe("Removed. Checking again…");
    props.lines = [{ code: "runtime_release", status: "pass", params: { runtime: "openclaw", status: "reviewed" } }];
    props.busy = false;
    finish();
    await settle();
    expect(q("share-fix-removed")).toBeNull();
    expect(q("share-fix-remove")).toBeNull();
  });

  it("a no changes nothing on screen and keeps the button", async () => {
    const { onRecheck } = show([refused({ removable: "tools.profile" })]);
    api.removeSettings.mockRejectedValue(err("not_confirmed"));
    await press("share-fix-remove");
    expect(onRecheck).not.toHaveBeenCalled();
    expect(q("share-fix-failed")).toBeNull();
    expect(text("share-fix-remove")).toBe("Remove it…");
  });

  it("an ordinary failure names the settings and keeps the button", async () => {
    show([refused({ removable: "plugins.entries.codex,tools.profile", plugins: "codex", others: "1" })]);
    api.removeSettings.mockRejectedValue(err("share_defaults_remove_failed"));
    await press("share-fix-remove");
    expect(text("share-fix-failed")).toBe(
      "Batonly couldn't remove the settings, and OpenClaw is as it was. Try again, or remove them in OpenClaw yourself, then check again: the settings of its Codex plugin, and one other setting.",
    );
    expect(text("share-fix-remove")).toBe("Remove them…");
  });
});

describe("Put them back (#1516)", () => {
  async function notRestored() {
    const shown = show([refused({ removable: "tools.profile" })]);
    api.removeSettings.mockRejectedValue(err("share_defaults_not_restored", { backup: "b-1" }));
    await press("share-fix-remove");
    return shown;
  }

  it("only 'Put them back' while the file may not be as it was", async () => {
    await notRestored();
    expect(text("share-fix-not-restored")).toBe(
      "Batonly couldn't finish, and OpenClaw's settings may not be as they were. Batonly has a copy from before.",
    );
    expect(q("share-fix-remove")).toBeNull();
    expect(q("share-fix-copy")).toBeNull();
    expect(text("share-fix-restore")).toBe("Put them back");
  });

  it("put back: says so, and the Remove button shows again", async () => {
    await notRestored();
    api.restoreSettings.mockResolvedValue();
    await press("share-fix-restore");
    expect(api.restoreSettings).toHaveBeenCalledWith("b-1");
    expect(text("share-fix-restored")).toBe("OpenClaw's settings are as they were.");
    expect(q("share-fix-not-restored")).toBeNull();
    expect(text("share-fix-remove")).toBe("Remove it…");
  });

  it("a failed restore keeps the text, says why, and only then where the copy is", async () => {
    await notRestored();
    for (const [cause, why] of <[string, string][]>[
      ["disk_full", "The disk is full."],
      ["not_allowed", "Batonly isn't allowed to change OpenClaw's settings file."],
    ]) {
      api.restoreSettings.mockRejectedValue(err("share_restore_failed", { cause, copy: "/data/backups/1/openclaw.json" }));
      await press("share-fix-restore");
      expect(q("share-fix-not-restored")).not.toBeNull();
      expect(text("share-fix-cause")).toBe(why);
      expect(text("share-fix-copy")).toBe("The copy is at /data/backups/1/openclaw.json");
      expect(q("share-fix-remove")).toBeNull();
    }
    api.restoreSettings.mockRejectedValue(err("share_restore_failed", { cause: "other", copy: "/c" }));
    await press("share-fix-restore");
    expect(q("share-fix-cause")).toBeNull();
    expect(text("share-fix-copy")).toBe("The copy is at /c");
  });

  it("a no to the restore question leaves it as it was", async () => {
    await notRestored();
    api.restoreSettings.mockRejectedValue(err("not_confirmed"));
    await press("share-fix-restore");
    expect(q("share-fix-not-restored")).not.toBeNull();
    expect(q("share-fix-copy")).toBeNull();
    expect(text("share-fix-restore")).toBe("Put them back");
  });
});
