import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { SUBSCRIPTION_WARNING_VERSION, needsConfirmation, subscriptionProviders } from "./ownDevices";
import type { CheckLine } from "./shareSetup";

const sub = (provider: unknown): CheckLine => ({ code: "subscription_login_warning", status: "warn", params: { provider } });
const pass: CheckLine = { code: "runtime_release", status: "pass", params: {} };
const rec = (providers: string[], warning_version: string | null = SUBSCRIPTION_WARNING_VERSION) => ({
  providers,
  confirmed_at: 1_800_000_000,
  agent_version: "1",
  app_version: "0.9.1",
  warning_version,
});

describe("which providers the check names", () => {
  it("is empty when there is no subscription line (also in Mode 2, where the connector never sets it)", () => {
    expect(subscriptionProviders([pass])).toEqual([]);
    expect(subscriptionProviders(null)).toEqual([]);
  });
  it("lists them sorted without repeats, and only plain codes", () => {
    expect(subscriptionProviders([sub("openai_codex"), sub("anthropic_claude"), sub("openai_codex")])).toEqual([
      "anthropic_claude",
      "openai_codex",
    ]);
    expect(subscriptionProviders([sub("<b>x</b>"), sub(7)])).toEqual(["unknown"]);
  });
});

describe("asking for the tick box", () => {
  const lines = [sub("openai_codex")];
  it("asks with no record; not with the same provider under the current words", () => {
    expect(needsConfirmation(lines, null)).toBe(true);
    expect(needsConfirmation(lines, rec(["openai_codex"]))).toBe(false);
  });
  it("asks again for a changed or an added provider, and for a record from older words", () => {
    expect(needsConfirmation(lines, rec(["anthropic_claude"]))).toBe(true);
    expect(needsConfirmation([sub("openai_codex"), sub("anthropic_claude")], rec(["openai_codex"]))).toBe(true);
    expect(needsConfirmation(lines, rec(["openai_codex"], null))).toBe(true);
  });
  it("shows unless the app sees an API key, including an unseen sign-in", () => {
    expect(needsConfirmation([pass], null, false)).toBe(true);
    expect(needsConfirmation([pass], null, true)).toBe(false);
    expect(needsConfirmation(lines, null, true)).toBe(false);
    // An unseen sign-in: an acceptance with no providers named stops the repeat,
    // and a sign-in that appears later asks again.
    expect(needsConfirmation([pass], rec([]), false)).toBe(false);
    expect(needsConfirmation(lines, rec([]), false)).toBe(true);
    expect(needsConfirmation(lines, rec(["openai_codex"]), false)).toBe(false);
  });
});

describe("the record's wording version", () => {
  it("matches the Rust record's constant", () => {
    const rust = readFileSync(new URL("../../src-tauri/src/own_devices.rs", import.meta.url), "utf8");
    expect(rust).toContain(`pub(crate) const WARNING_VERSION: &str = "${SUBSCRIPTION_WARNING_VERSION}";`);
  });
  it("does not keep the old own-devices sentence", () => {
    const src = readFileSync(new URL("./ownDevices.ts", import.meta.url), "utf8");
    expect(src).not.toContain("These are my own devices under my own account");
    expect(src).not.toContain("I understand and accept the risk");
  });
});
