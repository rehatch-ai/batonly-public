import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import {
  SUBSCRIPTION_WARNING_CONTINUE,
  SUBSCRIPTION_WARNING_TEXT,
  SUBSCRIPTION_WARNING_TICK,
  SUBSCRIPTION_WARNING_TITLE,
  SUBSCRIPTION_WARNING_USE_KEY,
  subscriptionWarningText,
} from "./subscriptionWarning";

// C44 follow-up, updated 31 Dec 2026: Sam's and Dee's exact words (one text for every sign-in).
describe("the subscription warning's words", () => {
  it("has Dee's title, one text, tick box and buttons", () => {
    expect(SUBSCRIPTION_WARNING_TITLE).toBe("Your friends' cards will use your own account");
    expect(SUBSCRIPTION_WARNING_TEXT).toBe(
      "A personal subscription is meant for your own use. With an API key the cards use the key, not your account.",
    );
    expect(SUBSCRIPTION_WARNING_TICK).toBe("I understand, and I choose to share.");
    expect(SUBSCRIPTION_WARNING_USE_KEY).toBe("Use an API key instead");
    expect(SUBSCRIPTION_WARNING_CONTINUE).toBe("Continue");
  });

  it("uses the same text for every sign-in", () => {
    for (const providers of [[], ["anthropic_claude"], ["openai_codex"], ["anthropic_claude", "openai_codex"], ["github_copilot"], ["unknown"]]) {
      expect(subscriptionWarningText(providers)).toBe(SUBSCRIPTION_WARNING_TEXT);
    }
  });

  it("has no old variant, no rules link and none of the old wording", () => {
    const src = readFileSync(new URL("./subscriptionWarning.ts", import.meta.url), "utf8");
    for (const old of ["don't allow", "could lose", "Batonly can't check or change", "through Codex", "These are my own devices", "Read the rules"]) {
      expect(src).not.toContain(old);
    }
    const component = readFileSync(new URL("../components/SubscriptionWarning.svelte", import.meta.url), "utf8");
    expect(component).not.toContain("href");
    expect(component).not.toContain("Read the rules");
    expect(component).toContain("SUBSCRIPTION_WARNING_TICK");
  });
});
