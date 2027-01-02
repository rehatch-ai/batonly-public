// The 0.9.9 patch (item 2532): the completion line on the box-setup
// "You're all set" screen is the exact approved text, line only.

import { describe, expect, it } from "vitest";

import { COMPLETE_LINE, COMPLETE_TITLE, errorLine } from "./boxSetup";

describe("box setup completion line", () => {
  it("is the exact approved line", () => {
    expect(COMPLETE_LINE).toBe(
      'Setup is done. If you aren\'t sharing yet, go to "My agent" and press "Share my agent".',
    );
  });

  it("is the line shown for the already_complete error too", () => {
    expect(errorLine("already_complete")).toBe(COMPLETE_LINE);
  });

  it("keeps the completed title unchanged", () => {
    expect(COMPLETE_TITLE).toBe("You're all set");
  });
});
