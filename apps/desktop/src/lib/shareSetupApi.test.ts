import { beforeEach, describe, expect, it, vi } from "vitest";

const mocked = vi.hoisted(() => ({
  shareDetect: vi.fn(),
  shareKeySave: vi.fn(),
  shareCheck: vi.fn(),
  connectorState: vi.fn(),
  connectorKeepSharing: vi.fn(),
  shareOpenclawRemoveDefaults: vi.fn(),
  shareOpenclawRestoreSettings: vi.fn(),
}));
vi.mock("./api", () => ({ api: mocked }));

import { checkLines, detectView, shareSetupApi } from "./shareSetupApi";
import { shareFlowApi } from "./shareFlowApi";
import { setupErrorText } from "./shareSetup";
import { flowErrorText } from "./shareFlow";

beforeEach(() => vi.clearAllMocks());

describe("what this computer has", () => {
  it("lists OpenClaw only with its program, and Hermes when found", () => {
    const v = detectView({
      openclaw: { config: "found", program: true, version: "1.2.3", verdict: "reviewed" },
      hermes: { version: null, verdict: "unknown" },
    });
    expect(v.found).toEqual([
      { runtime: "openclaw", version: "1.2.3", verdict: "reviewed" },
      { runtime: "hermes", version: null, verdict: "unknown" },
    ]);
    expect(v.existing).toBeNull();
    expect(detectView({ openclaw: { config: "found", program: false, version: null, verdict: "unknown" }, hermes: null }).found).toEqual([]);
    expect(detectView({ openclaw: null, hermes: null }).found).toEqual([]);
  });
  it("shows an OpenClaw found on a Mac that can't be used, with why (#1351)", () => {
    const v = detectView({
      openclaw: { config: "found", program: false, version: null, verdict: "unknown", problem: "program_not_found" },
      hermes: null,
    });
    expect(v.found).toEqual([{ runtime: "openclaw", version: null, verdict: "unknown", problem: "program_not_found" }]);
    const n = detectView({
      openclaw: { config: "found", program: true, version: null, verdict: "unknown", problem: "node_not_found" },
      hermes: null,
    });
    expect(n.found).toEqual([{ runtime: "openclaw", version: null, verdict: "unknown", problem: "node_not_found" }]);
  });
  it("keeps every Hermes found, with its folder, and no path of a program (#1342)", () => {
    const v = detectView({
      openclaw: null,
      hermes: { version: "v1", verdict: "reviewed" },
      hermes_found: [
        { folder: "/Users/alex/hermes-pinned/bin", version: "v1", verdict: "reviewed" },
        { folder: "/opt/homebrew/bin", version: null, verdict: "not_allowed_anyone" },
      ],
    });
    expect(v.hermesFound).toEqual([
      { folder: "/Users/alex/hermes-pinned/bin", version: "v1", verdict: "reviewed" },
      { folder: "/opt/homebrew/bin", version: null, verdict: "not_allowed_anyone" },
    ]);
  });
  it("carries each version problem from share_detect (A0b, #68)", () => {
    const v = detectView({
      openclaw: { config: "found", program: true, version: "2026.12.24", verdict: "not_supported", version_problem: "openclaw_too_new" },
      hermes: { version: null, verdict: "not_supported", version_problem: "hermes_unreadable" },
      hermes_found: [{ folder: "/Users/alex/bin", version: null, verdict: "unknown", version_problem: "hermes_unreadable" }],
    });
    expect(v.found).toEqual([
      { runtime: "openclaw", version: "2026.12.24", verdict: "not_supported", versionProblem: "openclaw_too_new" },
      { runtime: "hermes", version: null, verdict: "not_supported", versionProblem: "hermes_unreadable" },
    ]);
    expect(v.hermesFound).toEqual([
      { folder: "/Users/alex/bin", version: null, verdict: "unknown", versionProblem: "hermes_unreadable" },
    ]);
  });
  it("asks share_detect", async () => {
    mocked.shareDetect.mockResolvedValue({ openclaw: null, hermes: null });
    await expect(shareSetupApi.detect()).resolves.toEqual({ found: [], existing: null, hermesFound: [], setUp: false });
    expect(mocked.shareDetect).toHaveBeenCalledTimes(1);
  });
  it("says a folder set up already only when share_detect says set_up: true (#1490)", () => {
    expect(detectView({ openclaw: null, hermes: null, set_up: true }).setUp).toBe(true);
    expect(detectView({ openclaw: null, hermes: null, set_up: false }).setUp).toBe(false);
    // An older answer without the field is not taken as set up.
    expect(detectView({ openclaw: null, hermes: null }).setUp).toBe(false);
    expect(detectView({ openclaw: null, hermes: null, set_up: "yes" } as never).setUp).toBe(false);
  });
});

describe("words and key", () => {
  it("a refusal has words on the screens", () => {
    expect(setupErrorText({ code: "share_already_set_up" })).toContain("already has a sharing setup");
    expect(flowErrorText({ code: "share_already_set_up" })).toContain("already has a sharing setup");
    expect(setupErrorText({ code: "terms_not_accepted" })).toContain("beta terms");
  });
  it("saves the key and says whether the service file still holds it", async () => {
    mocked.shareKeySave.mockResolvedValue({ saved: true, serviceHoldsKey: true });
    await expect(shareSetupApi.saveKey("k")).resolves.toEqual({ serviceHoldsKey: true });
    mocked.shareKeySave.mockResolvedValue({ saved: true });
    await expect(shareSetupApi.saveKey("k")).resolves.toEqual({ serviceHoldsKey: false });
  });
});

describe("the check", () => {
  it("keeps coded lines, drops skipped and uncoded ones", () => {
    const lines = checkLines({
      ok: true,
      checks: [
        { check: "a", status: "pass", code: "runtime_release", params: { runtime: "hermes", status: "reviewed" } },
        { check: "b", status: "skip", code: "x" },
        { check: "c", status: "pass" },
        { check: "d", status: "warn", code: "subscription_login_warning" },
      ],
    });
    expect(lines).toEqual([
      { code: "runtime_release", status: "pass", params: { runtime: "hermes", status: "reviewed" } },
      { code: "subscription_login_warning", status: "warn", params: {} },
    ]);
  });
  it("keeps the boxed setup's passing coded line among its plain passing lines", () => {
    const lines = checkLines({
      ok: true,
      checks: [
        { check: "Connector", status: "pass" },
        { check: "Connector config", status: "pass" },
        { check: "Box setup", status: "pass", code: "runtime_release", params: { runtime: "boxed", version: "0.180.0", status: "reviewed" } },
        { check: "Relay", status: "pass" },
        { check: "Key storage", status: "pass" },
      ],
    });
    expect(lines).toEqual([{ code: "runtime_release", status: "pass", params: { runtime: "boxed", version: "0.180.0", status: "reviewed" } }]);
  });
  it("a failing check without a code still fails the screen's check", () => {
    const lines = checkLines({ ok: false, checks: [{ check: "x", status: "fail" }] });
    expect(lines).toEqual([{ code: "check_failed", status: "fail", params: {} }]);
    expect(checkLines({ ok: false, checks: [{ check: "x", status: "fail", code: "peer_key_unusable" }] })).toHaveLength(1);
  });
  // #1496, as `share_check` answers: a stopped gateway gives the coded "OpenClaw gateway" line (the CLI line is not run
  // then); next to an uncoded failure the check still says something needs fixing, alone it says "may still be starting".
  it("a gateway that is not answering yet hides no other failure", async () => {
    const { checkResultWords, failReasons, lineStatusWords } = await import("./shareSetup");
    const gateway = { check: "OpenClaw gateway", status: "fail" as const, code: "openclaw_gateway_not_answering", params: {} };
    const cli = { check: "OpenClaw CLI", status: "pass" as const };
    const release = { check: "OpenClaw release", status: "pass" as const, code: "runtime_release", params: { runtime: "openclaw", version: "2026.11.3", status: "reviewed" } };
    for (const uncoded of [
      { check: "OpenClaw config", status: "fail" as const },
      { check: "Heartbeat rules", status: "fail" as const },
      { check: "Hook packs and plugins", status: "fail" as const },
      { check: "Relay", status: "fail" as const },
    ]) {
      const lines = checkLines({ ok: false, checks: [cli, gateway, release, uncoded] });
      expect(lines.map((l) => l.code)).toEqual(["openclaw_gateway_not_answering", "runtime_release", "check_failed"]);
      expect(checkResultWords(lines), uncoded.check).toBe("Something needs fixing before sharing can start.");
      expect(failReasons(lines)).toHaveLength(2);
      expect(lineStatusWords(lines[0]!)).toBe("Not answering yet");
      expect(lineStatusWords(lines[2]!)).toBe("Needs fixing");
    }
    const alone = checkLines({ ok: false, checks: [cli, gateway, release] });
    expect(alone.map((l) => l.code)).toEqual(["openclaw_gateway_not_answering", "runtime_release"]);
    expect(checkResultWords(alone)).toBe("OpenClaw may still be starting. Check again in a moment.");
  });
  it("a missing model key (a warning in the connector) fails the check here", () => {
    const lines = checkLines({ ok: true, checks: [{ check: "Hermes model", status: "warn", code: "model_key_not_set" }] });
    expect(lines).toEqual([{ code: "model_key_not_set", status: "fail", params: {} }]);
  });
  it("asks share_check", async () => {
    mocked.shareCheck.mockResolvedValue({ ok: true, checks: [] });
    await expect(shareSetupApi.check()).resolves.toEqual([]);
  });
});

describe("Sharing is on", () => {
  it("reads the connector's state", async () => {
    for (const [state, want] of [
      [{ state: "running" }, "on"],
      [{ state: "starting" }, "starting"],
      [{ state: "needs_restart" }, "starting"],
      [{ state: "installed_stopped" }, "off"],
      [{ state: "not_set_up" }, "off"],
    ] as const) {
      mocked.connectorState.mockResolvedValue(state);
      await expect(shareFlowApi.sharing()).resolves.toBe(want);
    }
  });
});

describe("OpenClaw's setup settings (#1516)", () => {
  it("removing and putting back each reach their one command, and a refusal passes through as is", async () => {
    mocked.shareOpenclawRemoveDefaults.mockResolvedValue({ removed: ["tools.profile"] });
    await shareSetupApi.removeSettings();
    expect(mocked.shareOpenclawRemoveDefaults).toHaveBeenCalledWith();
    mocked.shareOpenclawRestoreSettings.mockRejectedValue({ code: "share_restore_failed", params: { cause: "disk_full" } });
    await expect(shareSetupApi.restoreSettings("b-1")).rejects.toEqual({ code: "share_restore_failed", params: { cause: "disk_full" } });
    expect(mocked.shareOpenclawRestoreSettings).toHaveBeenCalledWith("b-1");
  });
});
