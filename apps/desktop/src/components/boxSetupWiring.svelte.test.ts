// @vitest-environment happy-dom
//
// Phase 3 setup once: the real App reaches the setup screen through the side
// list and drives it through the app's API, with the Rust side replaced at
// the edge (every call is a mock IPC command).

import { flushSync, mount, unmount } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi, type Mock } from "vitest";
import type { api as realApi } from "../lib/api";
import type { BoxSetupView } from "../lib/boxSetup";
import { kept } from "../lib/kept";

type Name = keyof typeof realApi;
const api = vi.hoisted(() => {
  const made: Record<string, Mock> = {};
  return new Proxy(made, {
    get(target, key: string) {
      target[key] ??= vi.fn();
      return target[key];
    },
  }) as unknown as Record<Name, Mock>;
});
vi.mock("../lib/api", () => ({ api }));

// Keep exercising the dormant setup flow with fake commands. The app's
// release setting is tested separately in boxSetupInApp.
vi.mock("../lib/boxSetup", async (importOriginal) => ({
  ...await importOriginal<typeof import("../lib/boxSetup")>(),
  BOX_SHARING_PAUSED: false,
}));

import App from "../App.svelte";
import { MY_AGENT, SET_UP_SHARING } from "./SideList.svelte";
import {
  COMPLETE_TITLE,
  SHARING_STEP_TICK,
  SHARING_STEP_WORDS,
  SIGN_IN_LINE,
  SIGN_IN_READY,
} from "../lib/boxSetup";

const LISTENERS: Name[] = [
  "onTaskUpdated", "onAgentsChanged", "onPeersChanged", "onReverifyChanged", "onUpdateAvailable", "onPairLink", "onOwnLink",
  "onOpenTarget", "onBackgroundNote", "onApprovalsUpdated", "onStatusChanged", "onPairingChanged",
  "onConnectorActivity", "onConnectorPeers", "onConnectorNotices",
];
let app: Record<string, unknown> | null = null;

function view(over: Partial<BoxSetupView> = {}): BoxSetupView {
  return {
    complete: false,
    agent: { kind: "claude-code", version: "2.1.358", supported: true },
    find_error: null,
    skills: [
      { name: "notes", label: "Notes", description: "", enabled: false, available: true },
      { name: "calendar", label: "Calendar", description: "", enabled: false, available: true },
    ],
    skills_error: null,
    sign_in: { state: "signed_out", error: null },
    accepted: false,
    words_version: 1,
    blockers: ["not_accepted", "sign_in_required"],
    can_continue: false,
    completed: null,
    record_error: null,
    ...over,
  };
}

function blockers(now: BoxSetupView): BoxSetupView["blockers"] {
  const out: BoxSetupView["blockers"] = [];
  if (!now.accepted) out.push("not_accepted");
  if (now.sign_in.error) out.push("sign_in_failed");
  else if (now.sign_in.state !== "signed_in") out.push("sign_in_required");
  return out;
}
function recalc(now: BoxSetupView): BoxSetupView {
  const b = blockers(now);
  return { ...now, blockers: b, can_continue: b.length === 0 };
}

async function settle() {
  for (let i = 0; i < 10; i++) {
    await Promise.resolve();
    flushSync();
  }
}
const q = (id: string) => document.body.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const text = (id: string) => (q(id)?.textContent ?? "").replace(/\s+/g, " ").trim();

beforeEach(() => {
  localStorage.clear();
  kept.clear();
  for (const f of Object.values(api)) f.mockReset();
  for (const name of LISTENERS) api[name].mockImplementation(() => Promise.resolve(() => {}));
  for (const n of ["agents", "peers", "reverifications", "tasks"] as Name[]) api[n].mockResolvedValue([]);
  for (const n of [
    "takePairLink", "updateCheck", "takeOpenTarget", "pairingState", "pairingQr", "pairLinkRelay", "explainReason",
    "keyLimits", "autoPay", "connectorActivity", "connectorPeers",
  ] as Name[]) api[n].mockResolvedValue(null);
  api.billingStatus.mockResolvedValue({ needed: false, state: "not_set", last4: null, problem: null, exposed_dir: null });
  api.appInfo.mockResolvedValue({ version: "0.1.0", backend: "relay", results_dir: "/tmp/batonly" });
  api.warnings.mockResolvedValue({ lines: [], clock_off: false });
  api.backgroundSettings.mockResolvedValue({ keep_running: false });
  api.approvals.mockResolvedValue({ available: true, running: true, problem: null, items: [] });
  api.vitalsStatus.mockResolvedValue({ asked: true, enabled: false, sent: [] });
});
afterEach(() => {
  if (app) void unmount(app);
  app = null;
  document.body.innerHTML = "";
});

describe("setup once in the app's navigation", () => {
  it("opens from the side list and drives tick, skills, sign-in and completion through the commands", async () => {
    let now = view();
    api.boxSetupState.mockImplementation(async () => structuredClone(recalc(now)));
    api.boxSetupAccept.mockImplementation(async (accepted: boolean, version: number) => {
      expect(version).toBe(now.words_version);
      now = { ...now, accepted };
      return recalc(structuredClone(now));
    });
    api.boxSetupSkill.mockImplementation(async (name: string, on: boolean) => {
      now = { ...now, skills: now.skills.map((s) => (s.name === name ? { ...s, enabled: on } : s)) };
      return recalc(structuredClone(now));
    });
    api.boxSetupSignIn.mockImplementation(async () => {
      now = { ...now, sign_in: { state: "signed_in", error: null } };
      return recalc(structuredClone(now));
    });
    api.boxSetupContinue.mockImplementation(async () => {
      now = {
        ...now,
        complete: true,
        can_continue: false,
        blockers: [],
        completed: { agent: "claude-code", version: "2.1.358", words_version: 1 },
      };
      return structuredClone(now);
    });

    app = mount(App, { target: document.body });
    flushSync();
    await settle();

    const button = [...document.body.querySelectorAll<HTMLButtonElement>("nav button")].find(
      (b) => b.textContent?.trim() === SET_UP_SHARING,
    );
    expect(button).toBeTruthy();
    button!.click();
    flushSync();
    await settle();

    expect(q("box-setup-page")).not.toBeNull();
    expect(api.boxSetupState).toHaveBeenCalledTimes(1);
    expect(text("box-setup-words")).toBe(SHARING_STEP_WORDS);
    expect(text("box-setup-tick-text")).toBe(SHARING_STEP_TICK);
    expect(text("box-setup-sign-in-line")).toBe(SIGN_IN_LINE);
    expect((q("box-setup-continue") as HTMLButtonElement).disabled).toBe(true);

    (q("box-setup-tick") as HTMLInputElement).click();
    flushSync();
    await settle();
    expect(api.boxSetupAccept).toHaveBeenCalledWith(true, 1);

    (q("box-setup-skill") as HTMLInputElement).click();
    flushSync();
    await settle();
    expect(api.boxSetupSkill).toHaveBeenCalledWith("notes", true);

    (q("box-setup-sign-in-button") as HTMLButtonElement).click();
    flushSync();
    await settle();
    expect(api.boxSetupSignIn).toHaveBeenCalledTimes(1);
    expect(text("box-setup-sign-in-ready")).toBe(SIGN_IN_READY);
    expect((q("box-setup-continue") as HTMLButtonElement).disabled).toBe(false);

    (q("box-setup-continue") as HTMLButtonElement).click();
    flushSync();
    await settle();
    expect(api.boxSetupContinue).toHaveBeenCalledTimes(1);
    expect(document.getElementById("box-setup-title")?.textContent).toBe(COMPLETE_TITLE);
  });

  it("finishes a legacy box setup from My agent, then My agent becomes box-ready", async () => {
    const ua = vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)");
    let complete = false;
    api.boxSetupRecord.mockImplementation(async () => ({
      complete,
      agent: "claude-code",
      version: "2.1.358",
      needs_finish: !complete,
    }));
    const legacyView = view({
      accepted: true,
      sign_in: { state: "signed_in", error: null },
      blockers: [],
      can_continue: true,
    });
    api.boxSetupState.mockResolvedValue(legacyView);
    api.boxSetupContinue.mockImplementation(async () => {
      complete = true;
      return {
        ...view(),
        complete: true,
        can_continue: false,
        blockers: [],
        completed: { agent: "claude-code", version: "2.1.358", words_version: 1 },
      };
    });
    api.connectorState.mockResolvedValue({ state: "not_set_up", setup: null, source: null, notes: [] });

    app = mount(App, { target: document.body });
    flushSync();
    await settle();

    // My agent shows the box setup prompt, never the OpenClaw/Hermes fallback.
    expect(text("my-agent-title")).toBe("Set up sharing once");
    expect(text("my-agent-box-setup")).toBe("Continue");
    expect(document.body.textContent).not.toContain("No agent found on this computer");
    expect(document.body.textContent).not.toContain("OpenClaw or Hermes");
    expect(api.boxSetupState).not.toHaveBeenCalled();

    (q("my-agent-box-setup") as HTMLButtonElement).click();
    flushSync();
    await settle();

    expect(q("box-setup-page")).not.toBeNull();
    expect(q("box-setup-complete")).toBeNull();
    expect(api.boxSetupState).toHaveBeenCalledTimes(1);
    expect((q("box-setup-continue") as HTMLButtonElement).disabled).toBe(false);

    (q("box-setup-continue") as HTMLButtonElement).click();
    flushSync();
    await settle();
    expect(api.boxSetupContinue).toHaveBeenCalledTimes(1);
    expect(document.getElementById("box-setup-title")?.textContent).toBe(COMPLETE_TITLE);
    expect(complete).toBe(true);

    [...document.body.querySelectorAll<HTMLButtonElement>("nav button")]
      .find((b) => b.textContent?.trim() === MY_AGENT)!
      .click();
    flushSync();
    await settle();
    expect(q("my-agent-box-setup")).toBeNull();
    expect(text("my-agent-no-cards")).toBe("No tasks yet. Your friend's tasks will show here.");
    expect(text("my-agent-offers")).toBe("Share my agent");
    expect(api.shareDetect).not.toHaveBeenCalled();
    ua.mockRestore();
  });
});
