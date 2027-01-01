// C44: the last line under "Copy invite link" follows the key and the program, and "Your name" cuts at 30 and
// leaves which names are taken to the connector's rule.
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

import { OPENCLAW_SHARING_CHANGES } from "./sharingChanges";
import {
  FRIENDS_GET,
  HERMES_NEEDS_KEY,
  NAME_MAX,
  OWN_ACCOUNT,
  PAID_BY_KEY,
  SHARING_STAYS_ON,
  cutName,
  lastLine,
  nameBlank,
} from "./offer";

describe("the one bottom line", () => {
  const hermes = `${FRIENDS_GET} ${HERMES_NEEDS_KEY} ${SHARING_STAYS_ON}`;
  const plain = `${OWN_ACCOUNT} ${SHARING_STAYS_ON}`;
  const withLess = `${OWN_ACCOUNT} ${OPENCLAW_SHARING_CHANGES} ${SHARING_STAYS_ON}`;
  const keyed = `${PAID_BY_KEY} ${SHARING_STAYS_ON}`;
  const keyedWithLess = `${PAID_BY_KEY} ${OPENCLAW_SHARING_CHANGES} ${SHARING_STAYS_ON}`;

  it("is Dee's exact sentence, with the OpenClaw sentence only where that line showed", () => {
    expect(lastLine({ runtime: "openclaw", keySaved: false }, null)).toBe(plain);
    expect(lastLine({ runtime: "openclaw", keySaved: false }, OPENCLAW_SHARING_CHANGES)).toBe(withLess);
    expect(withLess).toBe(
      "Friends' tasks use your AI account. While you share, your own agents do a little less. Sharing stays on until you turn it off in Settings.",
    );
  });

  it("says where an OpenRouter key pays in the first sentence", () => {
    expect(lastLine({ runtime: "hermes", keySaved: true }, null)).toBe(keyed);
    expect(lastLine({ runtime: "openclaw", keySaved: true }, OPENCLAW_SHARING_CHANGES)).toBe(keyedWithLess);
    expect(PAID_BY_KEY).toBe("Friends' tasks are paid from your OpenRouter credit.");
  });

  it("Hermes without a key keeps today's line", () => {
    expect(lastLine({ runtime: "hermes", keySaved: false }, null)).toBe(hermes);
    expect(hermes).toBe(
      "Friends get only what is switched on. Their tasks run on your computer and need an AI key, which you add once. Sharing stays on until you turn it off in Settings.",
    );
  });

  it("no longer carries the provider-policy subscription sentence", () => {
    for (const subscriptions of [[], ["openai_codex"], ["anthropic_claude", "openai_codex"], ["other_oauth"]]) {
      const v = { runtime: "openclaw" as const, keySaved: false, subscriptions } as never;
      expect(lastLine(v as never)).toBe(plain);
    }
    const src = readFileSync(new URL("./offer.ts", import.meta.url), "utf8");
    expect(src).not.toContain("personal Claude");
    expect(src).not.toContain("personal ChatGPT");
  });
});

describe("Your name", () => {
  it("cuts at 30 characters, counting an emoji as one", () => {
    expect(NAME_MAX).toBe(30);
    expect(cutName("a".repeat(45))).toBe("a".repeat(30));
    expect([...cutName("🎉".repeat(40))].length).toBe(30);
    expect(cutName("Sam")).toBe("Sam");
  });

  it("keeps Save off only while nothing but spaces is in the field", () => {
    for (const t of ["", "   ", "\t "]) expect(nameBlank(t)).toBe(true);
    // Everything else goes to the connector's rule: emoji and every language are taken there.
    for (const t of ["Sam", "\u{1F468}\u200D\u{1F469}\u200D\u{1F467}", "\u200B", "\u0646\u06CC\u06A9\u200C\u0646\u0627\u0645"]) {
      expect(nameBlank(t)).toBe(false);
    }
  });

  it("cuts by characters, so a joined emoji keeps its parts up to 30", () => {
    const family = "\u{1F468}\u200D\u{1F469}\u200D\u{1F467}";
    expect(cutName(`Sam ${family}`)).toBe(`Sam ${family}`);
  });
});
