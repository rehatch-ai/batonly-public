// @vitest-environment happy-dom
//
// D4: the first-run tick box for the beta terms. Until the current version
// is accepted on this computer, the app behind it is not mounted.

import { flushSync, mount, unmount } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import MainStub from "./TermsTestMain.svelte";

vi.mock("../lib/api", () => ({
  api: {
    termsStatus: vi.fn(),
    acceptTerms: vi.fn(),
    openBetaTerms: vi.fn(),
    openPrivacyNotice: vi.fn(),
    connectorState: vi.fn(),
    connectorTurnOff: vi.fn(),
  },
}));

import { api } from "../lib/api";
import Root from "../Root.svelte";

const mocked = vi.mocked(api);
let mounted: Record<string, unknown>[] = [];
const clean = (s: string | null | undefined) => s?.replace(/\s+/g, " ").trim() ?? "";
const settle = async () => {
  for (let i = 0; i < 5; i++) await Promise.resolve();
  flushSync();
};
const screen = () => document.body.querySelector('[data-testid="terms-screen"]');
const box = () => document.body.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
const cont = () => [...document.body.querySelectorAll("button")].find((b) => clean(b.textContent).match(/^(Continue|Starting)/))!;
const app = () => document.body.querySelector('[data-testid="the-app"]');

async function start() {
  mounted.push(mount(Root, { target: document.body, props: { Main: MainStub } }));
  await settle();
}

beforeEach(() => {
  vi.clearAllMocks();
  mocked.acceptTerms.mockResolvedValue(undefined);
  mocked.connectorState.mockResolvedValue({ state: "not_set_up", setup: null, source: null, notes: [] });
});
afterEach(() => {
  for (const c of mounted) void unmount(c);
  mounted = [];
  document.body.innerHTML = "";
});

describe("the first-run terms screen (D4)", () => {
  it("shows the screen, not the app, when the terms are not accepted", async () => {
    mocked.termsStatus.mockResolvedValue({ version: "2027-01-01", accepted: false });
    await start();
    expect(screen()).not.toBeNull();
    expect(app()).toBeNull();
    expect(clean(document.body.querySelector("h1")?.textContent)).toBe("Before you start");
    expect(clean(document.body.querySelector(".tick span")?.textContent)).toBe("I accept the Beta Terms.");
    expect(clean(document.body.textContent)).not.toContain("18 or older");
    expect(clean(document.body.textContent)).not.toContain("sanctions");
    expect(document.querySelector('[data-testid="terms-needed"]')).toBeNull();
  });

  it("keeps Continue disabled until the box is ticked, and enables it when it is", async () => {
    mocked.termsStatus.mockResolvedValue({ version: "2027-01-01", accepted: false });
    await start();
    expect(box().checked).toBe(false);
    expect(cont().disabled).toBe(true);
    cont().click();
    await settle();
    expect(mocked.acceptTerms).not.toHaveBeenCalled();
    box().click();
    flushSync();
    expect(cont().disabled).toBe(false);
    box().click();
    flushSync();
    expect(cont().disabled).toBe(true);
  });

  it("records the acceptance of the version it was told, once", async () => {
    mocked.termsStatus.mockResolvedValue({ version: "2027-01-01", accepted: false });
    await start();
    box().click();
    flushSync();
    cont().click();
    cont().click();
    await settle();
    expect(mocked.acceptTerms).toHaveBeenCalledExactlyOnceWith("2027-01-01");
  });

  it("asks again for a new version, with the version the backend names", async () => {
    mocked.termsStatus.mockResolvedValue({ version: "2027-03-01", accepted: false });
    await start();
    expect(screen()).not.toBeNull();
    box().click();
    flushSync();
    cont().click();
    await settle();
    expect(mocked.acceptTerms).toHaveBeenCalledExactlyOnceWith("2027-03-01");
  });

  it("skips the screen and opens the app when the current version is stored", async () => {
    mocked.termsStatus.mockResolvedValue({ version: "2027-01-01", accepted: true });
    await start();
    expect(screen()).toBeNull();
    expect(app()).not.toBeNull();
    expect(mocked.acceptTerms).not.toHaveBeenCalled();
  });

  it("treats a status that can't be read as not accepted", async () => {
    mocked.termsStatus.mockRejectedValue("boom");
    await start();
    expect(screen()).not.toBeNull();
    expect(app()).toBeNull();
  });

  it("stays on the screen and says so when the choice can't be saved", async () => {
    mocked.termsStatus.mockResolvedValue({ version: "2027-01-01", accepted: false });
    mocked.acceptTerms.mockRejectedValue({ code: "terms_not_saved", params: {} });
    await start();
    box().click();
    flushSync();
    cont().click();
    await settle();
    expect(screen()).not.toBeNull();
    expect(app()).toBeNull();
    expect(clean(document.body.querySelector('[role="alert"]')?.textContent)).toBe("Couldn't save your choice on this computer. Try again.");
    expect(cont().disabled).toBe(false);
  });

  it("does not accept when Continue is pressed with the box unticked, even if the button is enabled", async () => {
    mocked.termsStatus.mockResolvedValue({ version: "2027-01-01", accepted: false });
    await start();
    cont().removeAttribute("disabled");
    cont().click();
    await settle();
    expect(mocked.acceptTerms).not.toHaveBeenCalled();
  });

  it("opens the beta terms and the privacy notice through their fixed-address commands only", async () => {
    mocked.termsStatus.mockResolvedValue({ version: "2027-01-01", accepted: false });
    await start();
    expect(document.body.querySelector("a")).toBeNull();
    const link = (name: string) => [...document.body.querySelectorAll("button")].find((b) => clean(b.textContent) === name)!;
    link("Beta Terms").click();
    await settle();
    expect(mocked.openBetaTerms).toHaveBeenCalledExactlyOnceWith();
    expect(mocked.openPrivacyNotice).not.toHaveBeenCalled();
    link("Privacy notice").click();
    await settle();
    expect(mocked.openPrivacyNotice).toHaveBeenCalledExactlyOnceWith();
    // The links don't tick the box.
    expect(box().checked).toBe(false);
    mocked.openPrivacyNotice.mockRejectedValue({ code: "open_failed", params: { url: "https://batonly.ai/privacy" } });
    link("Privacy notice").click();
    await settle();
    expect(clean(document.body.querySelector('[role="alert"]')?.textContent)).toBe(
      "Couldn't open your browser. Go to https://batonly.ai/privacy yourself.",
    );
  });
});

// #1288 S-1: a share set up under older terms can be taken away from this screen.
describe("sharing on the terms screen", () => {
  const q = (id: string) => document.body.querySelector<HTMLButtonElement>(`[data-testid="${id}"]`);
  const installed = {
    state: "connect_failed",
    setup: { state: "installed", running: true, unit_problem: null },
    source: "installed_unit",
    notes: [],
  } as const;
  const open = async () => {
    mocked.termsStatus.mockResolvedValue({ version: "2027-01-01", accepted: false });
    await start();
    await settle();
  };

  it("shows nothing when no service is installed, or there is none to speak of", async () => {
    await open();
    expect(screen()).not.toBeNull();
    expect(q("terms-sharing")).toBeNull();
  });

  // G14A2-4
  it("says that sharing was stopped for the update", async () => {
    mocked.termsStatus.mockResolvedValue({ version: "2027-01-01", accepted: false });
    mocked.connectorState.mockResolvedValue({ state: "installed_stopped", setup: { state: "installed", running: false, unit_problem: null }, source: "installed_unit", notes: [{ code: "stopped_for_update", params: {} }] } as never);
    await start();
    expect(document.body.textContent).toContain("stopped for the update. Accept the new terms to bring it back");
  });
  // B-1: the note can stay beside a running connector; then nothing was stopped.
  it.each([
    ["a connector that runs", { ...installed, setup: { state: "installed", running: true, unit_problem: null } }],
    ["a state that could not be read", { state: "connect_failed", setup: null, source: "default" }],
    ["a refused lookup", { state: "refused", setup: null, source: "default" }],
  ])("does not say sharing was stopped for %s", async (_n, st) => {
    mocked.termsStatus.mockResolvedValue({ version: "2027-01-01", accepted: false });
    mocked.connectorState.mockResolvedValue({ ...st, notes: [{ code: "stopped_for_update", params: {} }] } as never);
    await start();
    expect(document.body.textContent).not.toContain("stopped for the update");
  });
  it("does not say sharing was stopped while it runs", async () => {
    mocked.termsStatus.mockResolvedValue({ version: "2027-01-01", accepted: false });
    mocked.connectorState.mockResolvedValue({ ...installed, notes: [{ code: "stopped_for_update", params: {} }] } as never);
    await start();
    expect(q("terms-sharing")).not.toBeNull();
    expect(document.body.textContent).not.toContain("stopped for the update");
  });
  // G14A2-1
  it("offers turn off and remove for a service of another folder", async () => {
    mocked.termsStatus.mockResolvedValue({ version: "2027-01-01", accepted: false });
    mocked.connectorState.mockResolvedValue({ state: "not_installed", reason: "other_data_dir", setup: { state: "not_installed", reason: "other_data_dir" }, source: "default", notes: [] } as never);
    await start();
    expect(document.querySelector('[data-testid="terms-sharing-off"]')).not.toBeNull();
    expect(document.querySelector('[data-testid="terms-sharing-remove"]')).not.toBeNull();
    expect(document.body.textContent).toContain("Sharing state unknown");
  });
  it("shows nothing for a build with simulated peers", async () => {
    mocked.connectorState.mockRejectedValue({ code: "no_connector" });
    await open();
    expect(q("terms-sharing")).toBeNull();
  });

  it("turns an installed share off without the tick box, and says so", async () => {
    mocked.connectorState.mockResolvedValue({ ...installed, state: "disabled", setup: { state: "disabled" }, notes: [] } as never);
    mocked.connectorState.mockResolvedValueOnce({ ...installed, notes: [] });
    mocked.connectorTurnOff.mockResolvedValue({ action: "disabled" });
    await open();
    q("terms-sharing-off")!.click();
    await settle();
    expect(mocked.connectorTurnOff).toHaveBeenCalledTimes(1);
    expect(mocked.acceptTerms).not.toHaveBeenCalled();
    expect(q("terms-sharing-said")?.textContent).toBe("Sharing is turned off.");
    expect(q("terms-sharing-remove")).not.toBeNull();
  });

  it("looks again after turning off, and says when something still shares", async () => {
    const cases = [
      [() => mocked.connectorState.mockResolvedValue({ state: "connect_failed", setup: null, source: "default", notes: [] } as never), "still looks to be running"],
      [() => mocked.connectorState.mockRejectedValue({ code: "service_call_timeout" }), "can't check"],
      [() => mocked.connectorState.mockResolvedValue({ state: "refused", setup: null, source: "default", notes: [] } as never), "can't check"],
    ] as const;
    for (const [after, words] of cases) {
      mocked.connectorState.mockResolvedValue({ ...installed, notes: [] });
      mocked.connectorTurnOff.mockResolvedValue({ action: "disabled" } as never);
      await open();
      after();
      q("terms-sharing-off")!.click();
      await settle();
      expect(q("terms-sharing-said")?.textContent).toContain(words);
      expect(q("terms-sharing-said")?.textContent).not.toContain("Sharing is turned off");
      expect(q("terms-sharing-intro")?.textContent).toContain("Sharing state unknown");
      for (const c of mounted) void unmount(c);
      mounted = [];
      document.body.innerHTML = "";
    }
  });

  it("offers both when the state can't be read, and says when turning off failed", async () => {
    mocked.connectorState.mockRejectedValue({ code: "service_call_timeout" });
    mocked.connectorTurnOff.mockRejectedValue({ code: "service_manager_failed", message: "/Users/me/x" });
    await open();
    q("terms-sharing-off")!.click();
    await settle();
    const text = clean(document.body.textContent);
    expect(text).toContain("Sharing state unknown");
    expect(text).toContain("couldn't turn sharing off");
    expect(text).not.toContain("/Users");
  });

  it("offers both for a connector that may be running while the service can't be read", async () => {
    for (const state of ["connect_failed", "starting", "needs_restart", "unreachable", "refused"]) {
      mocked.connectorState.mockResolvedValue({ state, setup: null, source: "default", notes: [] } as never);
      await open();
      expect(q("terms-sharing-intro")?.textContent, state).toContain("Sharing state unknown");
      expect(q("terms-sharing-off"), state).not.toBeNull();
      expect(q("terms-sharing-remove"), state).not.toBeNull();
      for (const c of mounted) void unmount(c);
      mounted = [];
      document.body.innerHTML = "";
    }
  });

  it("offers a switched-off service for removal, and nothing for a connector run by hand", async () => {
    mocked.connectorState.mockResolvedValue({ ...installed, setup: { state: "disabled" }, notes: [] } as never);
    await open();
    expect(q("terms-sharing-remove")).not.toBeNull();
    for (const c of mounted) void unmount(c);
    mounted = [];
    document.body.innerHTML = "";
    mocked.connectorState.mockResolvedValue({ ...installed, setup: { state: "not_installed" }, notes: [] } as never);
    await open();
    expect(q("terms-sharing")).toBeNull();
  });

  it("removes from here with words that hold on every system", async () => {
    HTMLDialogElement.prototype.showModal = function (this: HTMLDialogElement) {
      this.setAttribute("open", "");
    };
    mocked.connectorState.mockResolvedValue({ ...installed, notes: [] });
    await open();
    q("terms-sharing-remove")!.click();
    await settle();
    expect(q("remove-what")).not.toBeNull();
    expect(q("remove-again")).toBeNull();
    expect(q("remove-trash")).toBeNull();
    const text = clean(document.body.textContent);
    expect(text).not.toContain("Share an agent");
    expect(text).not.toContain("delete the Batonly app");
  });

  it("uses Windows words for the removal on Windows", async () => {
    HTMLDialogElement.prototype.showModal = function (this: HTMLDialogElement) {
      this.setAttribute("open", "");
    };
    const ua = vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (Windows NT 10.0; Win64; x64)");
    mocked.connectorState.mockResolvedValue({ ...installed, notes: [] });
    await open();
    q("terms-sharing-remove")!.click();
    await settle();
    expect(q("remove-what")?.textContent).toContain("sign-in task");
    expect(clean(q("remove-what")?.textContent)).not.toContain("service");
    expect(q("remove-trash")).toBeNull();
    ua.mockRestore();
  });
});
