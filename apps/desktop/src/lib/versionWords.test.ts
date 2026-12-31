import { describe, expect, it } from "vitest";
import { HERMES_SUPPORTED, HERMES_SUPPORTED_COMMIT, OPENCLAW_SUPPORTED, openclawProblem, releaseProblem, unsupportedVersionWords, versionProblemOf } from "./versionWords";

// A0b (#68): Dee's exact words, the same on Mac, Windows and Linux.
describe("Dee's words for a version Batonly does not support yet", () => {
  const H = 'You can still use a friend\'s agent: open "Use a friend\'s agent".';

  it("names OpenClaw too new", () => {
    expect(unsupportedVersionWords("openclaw_too_new", "2026.12.24")).toEqual({
      title: "Batonly can't share this version of OpenClaw yet",
      text: `You have OpenClaw 2026.12.24. Batonly works with OpenClaw ${OPENCLAW_SUPPORTED}. Nothing was changed. ${H}`,
    });
  });

  it("names OpenClaw too old, with the version to install and not the newest", () => {
    expect(unsupportedVersionWords("openclaw_too_old", "2026.3.13")).toEqual({
      title: "This version of OpenClaw is too old to share",
      text: `You have OpenClaw 2026.3.13. Batonly works with OpenClaw ${OPENCLAW_SUPPORTED}. Install ${OPENCLAW_SUPPORTED}, not the newest one, then press "Check again".`,
    });
  });

  it("names Hermes with its version and the commit that works, and without a version when unreadable", () => {
    expect(unsupportedVersionWords("hermes_unsupported", "Hermes-Agent-v1.1.2")).toEqual({
      title: "Batonly can't share this version of Hermes yet",
      text: `You have Hermes Hermes-Agent-v1.1.2. Batonly works with Hermes at commit ${HERMES_SUPPORTED}. Nothing was changed. ${H}`,
    });
    const unreadable = {
      title: "Batonly can't tell which version of Hermes this is",
      text: `Batonly works with Hermes at commit ${HERMES_SUPPORTED}. It couldn't read the version on this computer. Press "Check again".`,
    };
    expect(unsupportedVersionWords("hermes_unreadable", null)).toEqual(unreadable);
    expect(unsupportedVersionWords("hermes_unsupported", null)).toEqual(unreadable);
  });

  it("names an unreadable OpenClaw without a version and says how to see it", () => {
    expect(unsupportedVersionWords("openclaw_unreadable", null)).toEqual({
      title: "Batonly can't tell which version of OpenClaw this is",
      text: `Batonly works with OpenClaw ${OPENCLAW_SUPPORTED}. It couldn't read the version on this computer. Press "Check again".`,
    });
  });

  it("classifies from the backend's field or from the verdict and version", () => {
    expect(
      versionProblemOf({ runtime: "openclaw", version: "2026.12.24", verdict: "not_supported", versionProblem: "openclaw_too_new" }),
    ).toBe("openclaw_too_new");
    expect(versionProblemOf({ runtime: "openclaw", version: "2026.12.24", verdict: "not_supported" })).toBe("openclaw_too_new");
    expect(versionProblemOf({ runtime: "openclaw", version: "2026.3.13", verdict: "not_supported" })).toBe("openclaw_too_old");
    expect(versionProblemOf({ runtime: "openclaw", version: "2026.11.3-beta.1", verdict: "not_supported" })).toBe("openclaw_too_new");
    expect(versionProblemOf({ runtime: "openclaw", version: null, verdict: "unknown" })).toBe("openclaw_unreadable");
    expect(versionProblemOf({ runtime: "openclaw", version: "2026.11.3", verdict: "reviewed" })).toBeNull();
    expect(versionProblemOf({ runtime: "openclaw", version: "2026.11.3", verdict: "reviewed", problem: "node_not_found" })).toBeNull();
    expect(versionProblemOf({ runtime: "hermes", version: "v1.1.2", verdict: "not_supported" })).toBe("hermes_unsupported");
    expect(versionProblemOf({ runtime: "hermes", version: null, verdict: "unknown" })).toBe("hermes_unreadable");
    expect(versionProblemOf({ runtime: "hermes", version: "v1.1.2", verdict: "not_allowed_other_account" })).toBeNull();
    expect(openclawProblem("2026.11.3")).toBeNull();
    expect(openclawProblem("2026.11.3-beta.1")).toBe("openclaw_too_new");
    expect(releaseProblem("hermes", "v1.1.2", "program_trust")).toBeNull();
  });

  it("has the supported OpenClaw and Hermes versions the connector uses", async () => {
    const { readFileSync } = await import("node:fs");
    const rust = readFileSync(new URL("../../../../crates/batonly-connector/src/runtime/openclaw/mod.rs", import.meta.url), "utf8");
    expect(rust).toContain("pub const MAX_REVIEWED_VERSION: (u32, u32, u32) = (2026, 11, 3);");
    const env = readFileSync(new URL("../../../../scripts/contract/versions.env", import.meta.url), "utf8");
    expect(env).toContain(`OPENCLAW_PINNED=${OPENCLAW_SUPPORTED}`);
    expect(env).toContain(`HERMES_PINNED=${HERMES_SUPPORTED_COMMIT}`);
    const hermes = readFileSync(new URL("../../../../crates/batonly-connector/src/runtime/hermes/version.rs", import.meta.url), "utf8");
    expect(hermes).toContain(`pub const REVIEWED_COMMIT: &str = "${HERMES_SUPPORTED_COMMIT}";`);
  });
});
