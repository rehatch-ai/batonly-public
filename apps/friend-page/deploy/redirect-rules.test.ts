import { describe, expect, it } from "vitest";
import { redirectRules } from "./redirect-rules.mjs";
import { SITE_REDIRECTS } from "./targets.mjs";

describe("the zone redirect rules (C42)", () => {
  const { rules } = redirectRules();

  it("has one rule for /pair, in the list's order", () => {
    expect(rules).toHaveLength(1);
    expect(rules.map((r) => r.action_parameters.from_value.target_url.value)).toEqual(SITE_REDIRECTS.map((r) => r.to));
  });

  it("matches batonly.ai and www.batonly.ai only, at /pair and its old forms", () => {
    expect(rules).toHaveLength(1);
    expect(rules[0]?.expression).toBe(
      '(http.host in {"batonly.ai" "www.batonly.ai"} and http.request.uri.path in {"/pair" "/pair/" "/pair.html"})',
    );
    expect(rules.some((r) => /terms|privacy/.test(r.expression))).toBe(false);
  });

  it("is a static 302 that keeps no query string", () => {
    for (const r of rules) {
      expect(r.action).toBe("redirect");
      expect(r.action_parameters.from_value.status_code).toBe(302);
      expect(r.action_parameters.from_value.preserve_query_string).toBe(false);
      expect(r.action_parameters.from_value.target_url.value.startsWith("https://pair.batonly.ai/")).toBe(true);
    }
  });

  it("gives every rule its own ref", () => {
    expect(new Set(rules.map((r) => r.ref)).size).toBe(rules.length);
  });
});
