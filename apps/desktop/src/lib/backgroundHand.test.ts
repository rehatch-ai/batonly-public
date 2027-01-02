// #1450 (C49 part 4b, Dee): a click on the notice for several waiting cards opens "In your hand".
import { describe, expect, it } from "vitest";
import { resolveTarget } from "./background";

const never = () => Promise.reject(new Error("not fetched"));

describe("the several-cards notice", () => {
  it("opens In your hand, fetching nothing", async () => {
    expect(await resolveTarget({ kind: "hand" }, [], never)).toEqual({ open: "hand" });
  });
  it("opens the box setup screen for a legacy box setup prompt", async () => {
    expect(await resolveTarget({ kind: "box_setup" }, [], never)).toEqual({ open: "box_setup" });
  });
});
