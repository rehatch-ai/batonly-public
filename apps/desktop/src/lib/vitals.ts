/**
 * Opt-in usage counts (G22b #1228). Off until the person says yes once. Only
 * our words reach the screens; the list of what was sent is shown exactly as
 * it was sent, as plain text.
 */
import { api, type VitalsNote, type VitalsSent } from "./api";

export const VITALS_TITLE = "Help improve Batonly?";
export const VITALS_INTRO =
  "Send a few usage counts, with no name or account? Never your tasks or files. You can change this in Settings.";
export const VITALS_WHAT_IS_SENT = "What is sent";
export const VITALS_SENT_HEADING = "This is everything that is sent:";
export const VITALS_SENT_LIST = [
  "That Batonly opened, that an update was installed, that sharing was still on when Batonly started a week or more after your yes, and a short code if Batonly crashed.",
  "A random number made for this install, the Batonly version, the kind of computer (Mac, Windows or Linux) and the time. The number links these counts to each other. It is not made from your name, account or computer.",
];
export const VITALS_NEVER_HEADING = "Never sent:";
export const VITALS_NEVER =
  "Your tasks or files, the names of your agents, devices or the people you pair with, folder paths, or anything else about what you share.";
export const VITALS_IP =
  "Batonly's server sees your internet address when the counts arrive and does not store it. Single events are deleted after 90 days; daily totals without the random number are kept.";
export const VITALS_YES = "Send usage counts";
export const VITALS_NO = "No thanks";
export const VITALS_NOTICE = "Read the privacy notice";

export const VITALS_SETTING_TITLE = "Usage counts";
export const VITALS_SETTING_ON = "On. Batonly sends the counts listed in the privacy notice.";
export const VITALS_SETTING_OFF = "Off. Nothing is sent.";
export const VITALS_RESET = "Get a new random number";
export const VITALS_SENT_TITLE = "What was sent";
export const VITALS_SENT_NONE = "Nothing has been sent yet.";
export const VITALS_SENT_NOTE =
  "Every event Batonly tried to send is listed, with what came back. \"No answer\" means it may still have arrived.";
export const VITALS_NOT_SAVED =
  "Batonly couldn't save this change. Nothing will be sent until it is fixed.";
export const VITALS_CONSENT_FAILED = "Batonly couldn't save your answer. Nothing is sent, and it will ask again next time.";
/** A switch or reset that failed. Still on: it is as it was. Off: nothing is sent until it can be saved. */
export const vitalsFailed = (on: boolean): string => (on ? "Batonly couldn't change this setting. It is still on." : VITALS_NOT_SAVED);

/** Report a setup-flow event. Never waits, never throws, and sends nothing unless the person said yes (the app decides). */
export function noteVitals(event: VitalsNote): void {
  try {
    void api.vitalsNote(event).catch(() => {});
  } catch {
    // The window works without it.
  }
}

/** A failure's short code for `setup_failed`: only a plain machine code, else "other". */
export function failureCode(e: unknown): string {
  const c = typeof e === "object" && e !== null && "code" in e ? (e as { code: unknown }).code : null;
  return typeof c === "string" && /^[a-z0-9_]{1,40}$/.test(c) ? c : "other";
}

const OUTCOME: Record<VitalsSent["outcome"], string> = {
  tried: "on its way",
  accepted: "received",
  refused: "refused by the server",
  no_answer: "no answer",
};

/** One row of "What was sent": what came back, then the event exactly as it was sent (its JSON), as plain printable text. */
export function sentLine(r: VitalsSent): string {
  const body = JSON.stringify(r.body).replace(/[^\x20-\x7e]/g, "?");
  return `${OUTCOME[r.outcome] ?? "no answer"}: ${body}`;
}
