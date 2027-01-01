import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { SHARED_AGENT_ID } from "./failure";
import { LEFT_AS_IT_WAS } from "./shareStart";

// The twin of `turn_on::tests::the_window_names_the_same_agent_id`, so a page-only change is checked too
// (CI skips the Rust tests when no Rust file changed).
const rust = (file: string) => readFileSync(new URL(`../../src-tauri/src/${file}`, import.meta.url), "utf8");

describe("the turn-on page and Rust agree", () => {
  it("names the same fixed agent ID", () => {
    expect(rust("turn_on.rs")).toContain(`pub(crate) const SHARED_AGENT_ID: &str = "${SHARED_AGENT_ID}";`);
  });

  it("has no own-devices switch left in Rust (Sam's choice B: the warning is gone with item 2456)", () => {
    expect(rust("turn_on.rs")).not.toContain("OWN_DEVICES_ON_TURN_ON");
  });

  it("leaves the screen as it was for exactly the question's own refusals", () => {
    const confirm = rust("confirm.rs");
    const codes = ["NOT_CONFIRMED", "TOO_FAST", "DIALOG_OPEN", "WAIT", "TIMED_OUT"].map((name) => {
      const m = confirm.match(new RegExp(`pub const ${name}: &str = "([a-z_]+)";`));
      expect(m, name).not.toBeNull();
      return m![1];
    });
    expect([...LEFT_AS_IT_WAS].sort()).toEqual(codes.sort());
  });
});
