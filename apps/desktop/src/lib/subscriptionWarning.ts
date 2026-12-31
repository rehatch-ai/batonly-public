/**
 * C44 follow-up, updated 31 Dec 2026 (Sam's words): one warning for every
 * personal-subscription sign-in in the app, with the tick box. Title unchanged; the text
 * and tick box are word for word. Buttons unchanged: "Use an API key instead", then
 * "Continue", which waits for the tick. No rules link.
 *
 * The box shows at turn-on and turning sharing on again unless the app sees the agent
 * using an API key (including a recorded or unseen sign-in). Once ticked, it is not asked
 * again unless a new sign-in appears; the record keeps the accepted wording version.
 */
import { OWN_CONTINUE, OWN_USE_KEY } from "./ownDevices";

export const SUBSCRIPTION_WARNING_TITLE = "Your friends' cards will use your own account";

export const SUBSCRIPTION_WARNING_TEXT =
  "A personal subscription is meant for your own use. With an API key the cards use the key, not your account.";

export const SUBSCRIPTION_WARNING_TICK = "I understand, and I choose to share.";

/** The two buttons, in Dee's order: "Use an API key instead", then "Continue". */
export const SUBSCRIPTION_WARNING_USE_KEY = OWN_USE_KEY;
export const SUBSCRIPTION_WARNING_CONTINUE = OWN_CONTINUE;

/** The warning text; one text for every sign-in (the provider list is kept for the callers' shape). */
export function subscriptionWarningText(_providers: string[] = []): string {
  return SUBSCRIPTION_WARNING_TEXT;
}
