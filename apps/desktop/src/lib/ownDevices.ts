/**
 * The subscription acceptance record (G21 #1223; Sam's choice B in C44, updated 31 Dec
 * 2026). When the health check runs, turning sharing on shows the subscription warning
 * first (`subscriptionWarning.ts`, Dee's words), unless the app sees that the shared
 * agent uses an API key. The box shows at turn-on and turning sharing on again,
 * including a recorded or unseen sign-in. Ticking the box and pressing "Continue" is
 * the owner's answer, saved here with the accepted wording version and the providers
 * named by the check (possibly none when the sign-in cannot be seen), so it is not
 * asked again unless the wording changes or a new sign-in appears. It never blocks:
 * there is always "Use an API key instead", and a record that can't be saved does not
 * stop the turn-on. A self-attestation, not enforcement; the connector does not read it.
 */
import type { OwnDevicesRecord } from "./api";
import type { CheckLine } from "./shareSetup";

export const SUBSCRIPTION_CODE = "subscription_login_warning";

/** The wording version recorded with a tick: bump it whenever the warning or tick words change, so they are asked again. */
export const SUBSCRIPTION_WARNING_VERSION = "own-use-1";

const PROVIDER_CODE = /^[a-z0-9_]{1,40}$/;

/** The providers the check named for a subscription sign-in, sorted, no repeats; `[]` when it named none. */
export function subscriptionProviders(lines: CheckLine[] | null): string[] {
  if (!lines) return [];
  const found = new Set<string>();
  for (const l of lines) {
    if (l.code !== SUBSCRIPTION_CODE) continue;
    const p = l.params?.provider;
    found.add(typeof p === "string" && PROVIDER_CODE.test(p) ? p : "unknown");
  }
  return [...found].sort();
}

/** Whether the check has a subscription sign-in at all (it is never set in Mode 2, where the model is the loopback proxy). */
export const hasSubscriptionLogin = (lines: CheckLine[] | null): boolean => subscriptionProviders(lines).length > 0;

/**
 * Whether the subscription box is due: never when the app sees the agent uses an API
 * key; otherwise unless this exact wording was accepted and no new sign-in appears.
 * The providers list may be empty when the sign-in cannot be seen: an old record
 * (without the wording version) always asks again, and a newly named provider asks
 * again.
 */
export function needsConfirmation(
  lines: CheckLine[] | null,
  record: OwnDevicesRecord | null,
  apiKeySeen = false,
): boolean {
  if (apiKeySeen) return false;
  if (record?.warning_version !== SUBSCRIPTION_WARNING_VERSION) return true;
  const now = subscriptionProviders(lines);
  return !now.every((p) => record.providers.includes(p));
}

export const OWN_CONTINUE = "Continue";
export const OWN_USE_KEY = "Use an API key instead";
export const OWN_KEY_NOTE = "Add an API key for that model in your agent's settings, then run the check again.";
/** The same advice on "Turn sharing on", which has no check button. */
export const OWN_USE_KEY_BACK = "Add an API key for that model in your agent's settings, then press “Turn sharing on” again.";
export const OWN_NOT_SAVED = "Batonly couldn't save your confirmation. You can continue, and Batonly will ask again next time.";
