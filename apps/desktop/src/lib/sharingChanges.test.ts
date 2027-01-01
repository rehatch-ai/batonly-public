import { describe, expect, it } from "vitest";
import { OPENCLAW_SHARING_CHANGES, sharingChangesLine } from "./sharingChanges";

describe("sharingChangesLine", () => {
  it("says the one OpenClaw sentence for OpenClaw only", () => {
    expect(OPENCLAW_SHARING_CHANGES).toBe("While you share, your own agents do a little less.");
    expect(sharingChangesLine("openclaw")).toBe(OPENCLAW_SHARING_CHANGES);
    expect(sharingChangesLine("hermes")).toBeNull();
  });
});
