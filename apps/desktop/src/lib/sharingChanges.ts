// What sharing changes on the owner's own OpenClaw agents (item 2456): one
// sentence in the bottom line, for OpenClaw only; Hermes gets no sentence.

/** The sentence shown for OpenClaw. */
export const OPENCLAW_SHARING_CHANGES = "While you share, your own agents do a little less.";

/** The sentence for OpenClaw, or `null` for any other program. */
export function sharingChangesLine(runtime: string): string | null {
  if (runtime !== "openclaw") return null;
  return OPENCLAW_SHARING_CHANGES;
}
