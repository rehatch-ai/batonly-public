// Phase 3 setup once: the web view's IPC contract. Every call names its
// command and passes only the tick, a skill's name/switch, or nothing.

import { beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

import { api } from "./api";

beforeEach(() => {
  invoke.mockReset();
  invoke.mockResolvedValue({});
});

describe("box setup IPC commands", () => {
  it("state calls box_setup_state with no arguments", async () => {
    await api.boxSetupState();
    expect(invoke).toHaveBeenCalledWith("box_setup_state");
  });

  it("accept sends only the tick and words version", async () => {
    await api.boxSetupAccept(true, 1);
    expect(invoke).toHaveBeenCalledWith("box_setup_accept", { accepted: true, wordsVersion: 1 });
  });

  it("skill sends only the name and switch", async () => {
    await api.boxSetupSkill("notes", true);
    expect(invoke).toHaveBeenCalledWith("box_setup_skill", { name: "notes", on: true });
  });

  it("sign-in, re-sign-in and continue send nothing", async () => {
    await api.boxSetupSignIn();
    expect(invoke).toHaveBeenCalledWith("box_setup_sign_in");
    await api.boxSetupReSignIn();
    expect(invoke).toHaveBeenCalledWith("box_setup_re_sign_in");
    await api.boxSetupContinue();
    expect(invoke).toHaveBeenCalledWith("box_setup_continue");
  });
});
