/**
 * C85 (#1761): an OpenClaw owner whose agent is paid with their own API key is told so, in one small grey line on
 * "What can friends ask for?", directly under "Copy invite link" and above the bottom line. No question, no box, no
 * button, no setting. Every word is Dee's.
 *
 * Dee's rule: only for OpenClaw, only when Batonly found for certain that the shared agent's
 * model is paid with an API key ("no subscription found" is not enough: `ownApiKey`, the connector's read-only
 * `openclaw_login_kind`), only while nobody has access, and on a Mac and on Linux also only while no AI key for
 * friends is saved. On Windows the owner's own sign-in always pays for the one friend, so a saved key does not matter
 * there. Never for Hermes. One warning at most: an owner the check named a subscription for does not get this line
 * too. It comes back each time those hold again.
 */
import type { InviteFacts, OfferView } from "./api";

/** Mac and Linux: only the first friend runs on the owner's own key (C16). */
export const OWN_API_KEY_LINE =
  "Your API key pays for your friend's tasks, with no limit from Batonly. Set one where you got the key.";

/** Windows: one friend at a time, always on the owner's own sign-in. */
export const OWN_API_KEY_LINE_WINDOWS = OWN_API_KEY_LINE;

/** The line for these facts, or null when it is not shown. Facts that could not be read show nothing. */
export function ownApiKeyLine(
  facts: Pick<InviteFacts, "runtime" | "windows" | "keySaved" | "ownApiKey" | "someoneHasAccess"> | null | undefined,
  view: Pick<OfferView, "runtime" | "subscriptions"> | null | undefined,
): string | null {
  if (typeof facts !== "object" || facts === null || typeof view !== "object" || view === null) return null;
  if (facts.runtime !== "openclaw" || view.runtime !== "openclaw") return null;
  if (facts.ownApiKey !== true) return null;
  if (!Array.isArray(view.subscriptions) || view.subscriptions.length > 0) return null;
  if (facts.someoneHasAccess !== false) return null;
  if (facts.windows === true) return OWN_API_KEY_LINE_WINDOWS;
  return facts.keySaved === false ? OWN_API_KEY_LINE : null;
}
