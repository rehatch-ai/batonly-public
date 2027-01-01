// C85 (#1761): Dee's rule for the grey line on the owner's own OpenClaw API key, and her words.
import { describe, expect, it } from "vitest";

import { OWN_API_KEY_LINE, OWN_API_KEY_LINE_WINDOWS, ownApiKeyLine } from "./ownApiKey";

const facts = (over: Partial<Parameters<typeof ownApiKeyLine>[0] & object> = {}) => ({
  runtime: "openclaw" as "openclaw" | "hermes" | null,
  windows: false,
  keySaved: false,
  ownApiKey: true as boolean | undefined,
  someoneHasAccess: false,
  ...over,
});
const view = (over: { runtime?: "openclaw" | "hermes"; subscriptions?: string[] } = {}) => ({
  runtime: "openclaw" as "openclaw" | "hermes",
  subscriptions: [] as string[],
  ...over,
});

describe("the line on the owner's own API key", () => {
  it("is Dee's words for every variant", () => {
    const words = "Your API key pays for your friend's tasks, with no limit from Batonly. Set one where you got the key.";
    expect(OWN_API_KEY_LINE).toBe(words);
    expect(OWN_API_KEY_LINE_WINDOWS).toBe(words);
  });

  it("shows on a Mac and on Linux while nobody has access and no AI key for friends is saved", () => {
    expect(ownApiKeyLine(facts(), view())).toBe(OWN_API_KEY_LINE);
    expect(ownApiKeyLine(facts({ keySaved: true }), view())).toBeNull();
    expect(ownApiKeyLine(facts({ someoneHasAccess: true }), view())).toBeNull();
  });

  it("shows on Windows while nobody has access, whether or not a key is saved", () => {
    expect(ownApiKeyLine(facts({ windows: true }), view())).toBe(OWN_API_KEY_LINE_WINDOWS);
    expect(ownApiKeyLine(facts({ windows: true, keySaved: true }), view())).toBe(OWN_API_KEY_LINE_WINDOWS);
    expect(ownApiKeyLine(facts({ windows: true, someoneHasAccess: true }), view())).toBeNull();
  });

  it("needs an API key found for certain: no subscription found is not enough", () => {
    expect(ownApiKeyLine(facts({ ownApiKey: false }), view())).toBeNull();
    expect(ownApiKeyLine(facts({ ownApiKey: undefined }), view())).toBeNull();
  });

  it("is never for Hermes", () => {
    expect(ownApiKeyLine(facts({ runtime: "hermes" }), view({ runtime: "hermes" }))).toBeNull();
    expect(ownApiKeyLine(facts({ runtime: "hermes" }), view())).toBeNull();
    expect(ownApiKeyLine(facts(), view({ runtime: "hermes" }))).toBeNull();
    expect(ownApiKeyLine(facts({ runtime: null }), view())).toBeNull();
  });

  it("is one warning at most: not when the check named a subscription", () => {
    expect(ownApiKeyLine(facts(), view({ subscriptions: ["openai_codex"] }))).toBeNull();
    expect(ownApiKeyLine(facts({ windows: true }), view({ subscriptions: ["other_oauth"] }))).toBeNull();
  });

  it("shows nothing when the facts or the screen could not be read", () => {
    expect(ownApiKeyLine(null, view())).toBeNull();
    expect(ownApiKeyLine(facts(), null)).toBeNull();
    expect(ownApiKeyLine(undefined, view())).toBeNull();
  });
});
