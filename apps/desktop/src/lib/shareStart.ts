/**
 * C44 part 3b (#1445): "Share your agent", the `sharing` window's first screen while sharing is not set up or not
 * installed. Its one button turns sharing on (`sharing_turn_on`), which asks Rust's one system question; then the
 * offer screen. Dee's words (3b); the background line is Sam's (`BACKGROUND_LINE`), and the waiting and failure lines
 * are the ones the main window's "Turn sharing on" already uses (`STARTING_WATCH_LINE`, `startFailure`,
 * `needsFixingFailure`).
 */

import type { Failure } from "./failure";
import { CHECK_AGAIN } from "./checkWords";
import type { CheckLine } from "./shareSetup";
import { unsupportedVersionWords, type VersionProblem } from "./versionWords";

export const SHARE_START_TITLE = "Share your agent";
export const SHARE_START_TEXT = "Turn sharing on first. Then you choose what your agent offers and copy an invite link.";

/**
 * Item 895 (Dee): "Sharing can't start yet" because the doctor refuses settings OpenClaw's own setup left. Its first
 * button opens main's "Is everything ready?" (`sharing_show_check`), which can remove them; "Check again" stays beside
 * it, quieter. The last sentence only where the settings are ones that screen can remove (`removableSettings`).
 */
export const SHOW_SETTINGS = "Show these settings";
/**
 * C105 (#1851, Dee, decision B, 16 Dec): the next step after the cause on "Share your agent", by how many settings
 * Batonly can remove: "Show these settings" opens the main window on "Is everything ready?", whose "Remove it…" or
 * "Remove them…" (unchanged) asks once first: one setting, or two or more.
 */
export const REMOVE_OFFER_ONE =
  "Press “Show these settings”. In the main window, press “Remove it” and Batonly takes it out for you. It asks once first, keeps a copy of your OpenClaw settings, and puts it back when you stop sharing.";
export const REMOVE_OFFER_THEM =
  "Press “Show these settings”. In the main window, press “Remove them” and Batonly takes them out for you. It asks once first, keeps a copy of your OpenClaw settings, and puts them back when you stop sharing.";
/** The next step for `n` removable settings. */
export const removeOfferLine = (n: number): string => (n === 1 ? REMOVE_OFFER_ONE : REMOVE_OFFER_THEM);

/** An agent program, as Rust names it (`sharing_programs`, `sharing_turn_on`'s `program`). */
export type Program = "openclaw" | "hermes";

/**
 * C44 part 2b (#1445, Steerer's ruling B): `sharing_programs`' answer. Both programs found and sharing never set up on
 * this computer: the one "Turn sharing on" sets up (`shares`) and the other (`other`). Null otherwise.
 */
export type Programs = { shares: Program; other: Program } | null;

/**
 * Dee's grey line under "Turn sharing on" (16 Dec), shown only when both programs are found: it names the program the
 * button sets up. The clause "and this version can't change that later" goes when a switch is built (#1741).
 */
export const PROGRAM_LINE: Record<Program, string> = {
  openclaw: "This shares your OpenClaw agent, and this version can't change that later.",
  hermes: "This shares your Hermes agent, and this version can't change that later.",
};

/** The line's second part, a link that chooses the other program (Dee, 16 Dec); keyed by the program it chooses. */
export const PROGRAM_LINK: Record<Program, string> = {
  openclaw: "Share your OpenClaw agent instead",
  hermes: "Share your Hermes agent instead",
};

/** `sharing_turn_on`'s answer: on, or the owner's own setup check when it did not pass (nothing installed then). */
export type TurnedOn =
  | { on: true; ownSaved?: false }
  | { on: false; check: { ok: boolean; checks: CheckLine[] } }
  /** G21, Sam's choice B: the subscription warning for these providers; its Continue presses again (a second question). */
  | { on: false; own: { providers: string[] } };

/**
 * The question's own ends that are not a yes: Cancel, a press too soon or too fast, another question open, no answer
 * in time. The screen stays as it was, with no line (Dee: Cancel leaves the screen unchanged).
 */
export const LEFT_AS_IT_WAS: readonly string[] = ["not_confirmed", "confirm_too_fast", "dialog_open", "confirm_wait", "confirm_timed_out"];

/**
 * C44 part 2b: the ends of a press that leave nothing set up, so "Share your agent"'s line about the program stays as
 * it is: the question's own non-yes, and a program not ready (Dee's rule 2: the line stays to choose back). After any
 * other failed press the setup may exist (a failed check or install), and the line is read again (null once set up).
 */
export const KEEPS_PROGRAM_LINE: readonly string[] = [...LEFT_AS_IT_WAS, "share_nothing_ready"];

/**
 * The code a failed "Turn sharing on" is said with: `share_nothing_ready` carries the program found but not ready
 * (`share_nothing_ready.openclaw` or `.hermes`, each its own line); `share_not_set_up` has its own words here
 * (`share_not_set_up.turn_on`, item 895); every other code as it is.
 */
const VERSION_PROBLEMS: readonly VersionProblem[] = [
  "openclaw_too_new",
  "openclaw_too_old",
  "openclaw_unreadable",
  "hermes_unsupported",
  "hermes_unreadable",
];

/** A0b (#68): a `share_nothing_ready` refused for a version Batonly does not support, in Dee's words. */
export function unsupportedTurnOnFailure(e: unknown, code: string): Failure | null {
  if (code !== "share_nothing_ready" || typeof e !== "object" || e === null || !("params" in e)) return null;
  const params = (e as { params: unknown }).params;
  if (typeof params !== "object" || params === null) return null;
  const p = params as Record<string, unknown>;
  if (p.runtime !== "openclaw" && p.runtime !== "hermes") return null;
  const problem = VERSION_PROBLEMS.find((v) => v === p.version_problem);
  if (!problem) return null;
  const version = typeof p.version === "string" ? p.version : null;
  const w = unsupportedVersionWords(problem, version);
  return { code: "share_nothing_ready", title: w.title, cause: w.text, fix: { action: "check_again", label: CHECK_AGAIN }, unknown: false };
}

export function turnOnFailureCode(e: unknown, code: string): string {
  // Item 895: here it has Dee's own words; elsewhere `share_not_set_up` keeps the setup screens' sentence.
  if (code === "share_not_set_up") return "share_not_set_up.turn_on";
  if (code !== "share_nothing_ready") return code;
  const p = typeof e === "object" && e !== null && "params" in e ? (e as { params: unknown }).params : null;
  const r = typeof p === "object" && p !== null && "runtime" in p ? (p as { runtime: unknown }).runtime : null;
  // Item 895: OpenClaw set up, its program found nowhere Batonly looks.
  const why = typeof p === "object" && p !== null && "why" in p ? (p as { why: unknown }).why : null;
  if (r === "openclaw" && why === "program_not_found") return `${code}.openclaw_not_found`;
  return r === "openclaw" || r === "hermes" || r === "boxed" ? `${code}.${r}` : code;
}
