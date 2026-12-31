/**
 * Guided setup, screens 1 to 3 (#1182): what this computer can share, the name
 * the other person sees, and the health check. Only our own words are shown:
 * the connector's English, paths and version text never reach the screen
 * (ui-contract.md § 1). The check lines use checkWords.ts.
 */
import { checkWords } from "./checkWords";
import { UNKNOWN_STEP_LINE } from "./failure";
import { ownCause } from "./failureWords";
import type { VersionProblem } from "./versionWords";

export type ShareRuntime = "openclaw" | "hermes";

/**
 * `reviewed`: a version Batonly has checked. `unchecked_allowed`: not checked, but the person allowed it from the
 * command line, so the connector serves it (shown as unchecked). `not_supported`: what the lockdown refuses.
 * `unknown`: the version could not be read.
 */
export type ShareVerdict =
  | "reviewed"
  | "unchecked_allowed"
  | "not_supported"
  | "unknown"
  // #1342: not run, because someone else can change the program or what it loads.
  | "not_allowed_anyone"
  | "not_allowed_other_account"
  | "not_allowed_cannot_tell"
  | "not_allowed_unfinished"
  // #1342: not run, the search's time ran out first.
  | "not_checked";

export interface FoundRuntime {
  runtime: ShareRuntime;
  /** Version text as the backend read it, already limited to `[A-Za-z0-9._+-]`; `null` when unreadable. */
  version: string | null;
  verdict: ShareVerdict;
  /** #1351 (OpenClaw on a Mac): why it can't be used, when the verdict does not say it. */
  problem?: OpenclawProblem;
  /** A0b (#68): why its version is not supported yet (the app's words pick their case from it). */
  versionProblem?: VersionProblem;
}

/** #1351: why an OpenClaw found on a Mac can't be used. */
export type OpenclawProblem = "program_not_found" | "node_not_found";

/** A connector that already exists on this computer. */
export interface ExistingConnector {
  /** Set up from the command line (for example a 0.9.0 tester). */
  from_cli: boolean;
  runtime: ShareRuntime | null;
}

export interface DetectView {
  found: FoundRuntime[];
  existing: ExistingConnector | null;
  /**
   * #1490: this computer's sharing folder is set up already (`share_detect`'s `set_up`, the same test
   * `sharing_turn_on` uses to skip the setup). Such a setup is never created again: it goes to its check ("Is everything ready?").
   */
  setUp?: boolean;
  /** #1342: every Hermes the search looked at, in order; each row's folder is for this screen only. */
  hermesFound?: HermesRow[];
}

/** #1342: one Hermes the search found. */
export interface HermesRow {
  folder: string;
  version: string | null;
  verdict: ShareVerdict;
  /** A0b (#68): why its version is not supported yet. */
  versionProblem?: VersionProblem;
}

export type CheckStatus = "pass" | "warn" | "fail";

export interface CheckLine {
  code: string;
  status: CheckStatus;
  params: Record<string, unknown>;
}

// The key box's own words are C16's (`lib/aiKey.ts`); these are the setup's words around it.
export const KEY_LATER = "Not now";
export const KEY_SERVICE_HOLDS =
  "An older copy of the key is also stored in the file that starts Batonly's sharing when you log in. Sharing won't start until that file is written again; turning sharing on does that.";
export const KEY_ADD = "Add the key";
/** Check-line codes that mean the key is missing or cannot be used: the screen offers the key screen. */
export const KEY_CHECK_CODES: readonly string[] = ["model_key_not_set", "model_key_file_unusable"];

export const RUNTIME_LABEL: Record<ShareRuntime, string> = { openclaw: "OpenClaw", hermes: "Hermes" };

const VERSION_OK = /^[A-Za-z0-9._+-]{1,64}$/;

/** The version as shown: only plain version text, else "version unknown". */
export function versionText(f: Pick<FoundRuntime, "version">): string {
  return f.version !== null && VERSION_OK.test(f.version) ? `version ${f.version}` : "version unknown";
}

export function verdictWords(v: ShareVerdict): string {
  switch (v) {
    case "reviewed":
      return "Ready to share";
    case "unchecked_allowed":
      return "Unchecked: you allowed it";
    case "not_supported":
      return "Not supported yet";
    case "not_allowed_anyone":
      return "Batonly won't run this program: anyone using this computer can change it or its folder.";
    case "not_allowed_other_account":
      return "Batonly won't run this program: another account on this computer can change it or its folder.";
    case "not_allowed_cannot_tell":
      return "Batonly won't run this program: it can't tell who else can change it.";
    case "not_allowed_unfinished":
      return "Batonly couldn't finish checking this program in time. This can happen when the computer is very busy.";
    case "not_checked":
      return "Not checked yet.";
    default:
      return "Batonly couldn't tell which version this is";
  }
}

/**
 * What to do about a version that can't be shared (#1312: a newer Hermes said only "couldn't tell", with no way
 * forward). `null` for one that can. The beta notes name the supported versions; there is no override in the app.
 */
export function verdictHint(f: Pick<FoundRuntime, "runtime" | "verdict">): string | null {
  const label = RUNTIME_LABEL[f.runtime];
  switch (f.verdict) {
    case "not_supported":
      return `Batonly works only with the ${label} version it has checked, and this one is different. Install that version (the beta notes name it), then choose Look again.`;
    case "unknown":
      return `Install the ${label} version named in the beta notes, then choose Look again.`;
    case "not_allowed_anyone":
    case "not_allowed_other_account":
    case "not_allowed_cannot_tell":
      return `Install ${label} in a folder that only you can change, inside your own user folder, then choose Look again.`;
    case "not_checked":
    case "not_allowed_unfinished":
      return "Choose Look again.";
    default:
      return null;
  }
}

/**
 * #1351: the line and the way on for an OpenClaw found on a Mac that can't be used. The words say what Batonly could
 * not find ("in the usual places": it can't know a program is not there at all), never a command, and never advise a
 * way that leads to an OpenClaw version Batonly doesn't share (the beta notes name the one it does).
 */
export function problemWords(f: Pick<FoundRuntime, "problem">): { line: string; hint: string } | null {
  switch (f.problem) {
    case "program_not_found":
      return {
        line: "OpenClaw is set up on this Mac, but Batonly could not find the OpenClaw program in the usual places.",
        hint: "Install the OpenClaw version named in the beta notes, then choose Look again.",
      };
    case "node_not_found":
      return {
        line: "Batonly could not find Node.js, which this OpenClaw runs on, in the usual places on this Mac.",
        hint: "Install Node.js 26, then choose Look again.",
      };
    default:
      return null;
  }
}

/** A runtime can be shared when its version is checked, or was allowed from the command line; there is no override in the app. */
export function canShare(f: FoundRuntime): boolean {
  return f.problem === undefined && (f.verdict === "reviewed" || f.verdict === "unchecked_allowed");
}

export function shareable(found: FoundRuntime[]): FoundRuntime[] {
  return found.filter(canShare);
}

export function statusWords(s: CheckStatus): string {
  return s === "pass" ? "Ready" : s === "warn" ? "Worth a look" : "Needs fixing";
}

/** #1496: the doctor's code for an OpenClaw gateway that did not answer within the check's wait (it may only be starting). */
export const GATEWAY_NOT_ANSWERING = "openclaw_gateway_not_answering";

/** A line's label: a gateway that is only starting is never "Needs fixing" (#1496). */
export function lineStatusWords(l: CheckLine): string {
  return l.status === "fail" && l.code === GATEWAY_NOT_ANSWERING ? "Not answering yet" : statusWords(l.status);
}

/** The check's result line: when the only failures are a gateway that is not answering yet, it says so (#1496). */
export function checkResultWords(lines: CheckLine[]): string {
  if (checkPassed(lines)) return "Everything is ready.";
  const fails = lines.filter((l) => l.status === "fail");
  return fails.length > 0 && fails.every((l) => l.code === GATEWAY_NOT_ANSWERING)
    ? "OpenClaw may still be starting. Check again in a moment."
    : "Something needs fixing before sharing can start.";
}

/** A check with a failing line is shown as one failure box (#1451) whose button is "Check again"; the screen draws no second one. */
export function checkShowsFailure(lines: CheckLine[] | null): boolean {
  return lines !== null && lines.some((l) => l.status === "fail");
}

/** The only failures are a gateway that has not answered yet (#1496): it may only be starting, so the check says that. */
export function onlyGatewayStarting(lines: CheckLine[]): boolean {
  const fails = lines.filter((l) => l.status === "fail");
  return fails.length > 0 && fails.every((l) => l.code === GATEWAY_NOT_ANSWERING);
}

/**
 * #1472, #1490: the check says "Needs fixing": a line fails that is not a missing model key alone. Nothing is turned on
 * then; only a result whose one failing line is the missing key keeps the key screen's way on.
 */
export function needsFixing(lines: CheckLine[] | null): boolean {
  return lines?.some((l) => l.status === "fail" && l.code !== "model_key_not_set") ?? false;
}

/** #1490: why the check says "Needs fixing": the failing lines' own sentences, each once, in order. */
export function failReasons(lines: CheckLine[]): string[] {
  const out: string[] = [];
  for (const l of lines) {
    if (l.status !== "fail") continue;
    const t = checkWords(l.code, l.params);
    if (!out.includes(t)) out.push(t);
  }
  return out;
}

/** The check passes for "Continue" when no line fails. */
export function checkPassed(lines: CheckLine[]): boolean {
  return lines.length > 0 && lines.every((l) => l.status !== "fail");
}

/** Our words for a failed create or check; the backend's text is never shown. */
export function setupErrorText(e: unknown): string {
  const code = typeof e === "object" && e !== null && "code" in e ? String((e as { code: unknown }).code) : "";
  switch (code) {
    case "not_built":
      return "This part of setup isn't ready in this version yet.";
    case "connector_exists":
    case "share_already_set_up":
      return "This computer already has a sharing setup, so Batonly left it as it is.";
    case "terms_not_accepted":
      return "Accept the beta terms first, then try again.";
    case "share_key_empty":
      return "Paste the key first.";
    case "share_key_bad_format":
      return "That doesn't look like a model key. It should be one line with no spaces. Copy it again from the company's website.";
    case "share_key_write_failed":
      return "Batonly couldn't save the key, so nothing changed. Try again.";
    case "share_not_set_up":
      return "Sharing isn't set up on this computer yet. Go back and set it up first.";
    case "share_not_hermes":
      return "This agent doesn't need a model key.";
    default:
      return ownCause(code) ?? UNKNOWN_STEP_LINE;
  }
}

/** Our words for a failed key save: a setup file that can't take the key, else the setup words. The confirmation codes come only from an app or connector older than C47 part C, which asked a system question first. */
export function keyErrorText(e: unknown): string {
  const code = typeof e === "object" && e !== null && "code" in e ? String((e as { code: unknown }).code) : "";
  switch (code) {
    case "not_confirmed":
    case "confirm_timed_out":
    case "confirm_too_fast":
    case "confirm_wait":
    case "dialog_open":
      return "The key wasn't saved, because the question on your screen didn't get a yes. Wait a moment, then paste the key again to save it.";
    // Dee, 15 Dec (C51 batch 3): each cause as it was; "Ask for help." gives way to a fix. Something of Batonly's own that
    // was changed from outside has a real fix; the others end with "Copy details" (the box's button).
    case "share_config_changed":
      return "Batonly can't add the key: the sharing setup file was changed by hand or can't be read. Nothing was saved. Turn sharing off in Settings, under Sharing, then open “My agent” and choose “Turn sharing on”.";
    case "share_config_invalid":
      return "Batonly can't add the key: the sharing setup file was changed by hand or can't be read. Nothing was saved. If it keeps happening, copy the details for whoever helps you.";
    case "share_data_dir_outside_profile":
      return "Batonly can't add the key: its sharing folder is not inside your own user folder. Nothing was saved. If it keeps happening, copy the details for whoever helps you.";
    default:
      return setupErrorText(e);
  }
}
