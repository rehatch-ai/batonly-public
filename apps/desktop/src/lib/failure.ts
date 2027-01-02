/**
 * #1451 (C50): the one place that turns a failure code into its words and its fix.
 *
 * A stopped step is shown as a title, one sentence with the cause, and the fix as the button (`FailureBox.svelte`).
 * Every sentence is written once, here. Screens ask `failureFor(code)`; they never write a failure in their own words,
 * and none says only "ask for help": a failure nobody has words for says so and offers "Copy details".
 *
 * Every title, cause and button is Dee's (14 Dec).
 */

import { CONTINUE as BOX_SETUP_CONTINUE, TITLE as BOX_SETUP_TITLE } from "./boxSetup";
import { checkWords, COPIES_WAITING_FIX, NOTHING_CHANGED, removableSettings, removeFailedText } from "./checkWords";
import { copyText } from "./clipboard";
import { ownFix, ownWords, reservedAgentWords, RESERVED_AGENT, type Forms } from "./failureWords";

/**
 * C61: a removal Batonly made by itself, on the owner's remembered yes, failed when sharing started. The code carries
 * the settings' names after a dot (as `needs_fixing.<codes>` does); the cause is #1516's own failure text with them.
 */
export const SETTINGS_NOT_REMOVED = "openclaw_settings_not_removed";

/** `connector_start_error`'s answer as one code: `openclaw_settings_not_removed.<names>` carries its settings. */
export function startErrorCode(e: { code: string; settings?: string[]; agent?: string } | null | undefined): string | null {
  if (!e) return null;
  // C51: a reserved agent ID carries its name after a dot, like the settings do.
  if (e.code === RESERVED_AGENT) return typeof e.agent === "string" && e.agent !== "" ? `${RESERVED_AGENT}.${e.agent}` : e.code;
  if (e.code !== SETTINGS_NOT_REMOVED) return e.code;
  const named = removableSettings({ removable: (e.settings ?? []).join(",") });
  return named.length > 0 ? `${SETTINGS_NOT_REMOVED}.${named.join(",")}` : e.code;
}

/** The settings a `openclaw_settings_not_removed.<names>` code names (only those that may ever be removed). */
function notRemovedSettings(code: string): string[] {
  return code.startsWith(`${SETTINGS_NOT_REMOVED}.`) ? removableSettings({ removable: code.slice(SETTINGS_NOT_REMOVED.length + 1) }) : [];
}

/** What the button does. The screen that shows the failure decides how; the words are here. */
export type FixAction = "keep_sharing" | "check_again" | "try_again" | "start_again" | "open_sharing" | "open_settings" | "copy_details" | "add_openrouter_key" | "turn_on" | "open_box_setup";

/** The button's words, per action. */
export const FIX_LABELS: Record<FixAction, string> = {
  keep_sharing: "Keep sharing",
  check_again: "Check again",
  try_again: "Try again",
  start_again: "Start again",
  open_sharing: "Open Sharing",
  open_settings: "Open Settings",
  copy_details: "Copy details",
  // C94 (Dee, 16 Dec): opens the key box.
  add_openrouter_key: "Add an OpenRouter key.",
  // C106: the switch's own "Turn sharing on" (`TURN_ON`), which Dee's words for a denied keychain prompt name.
  turn_on: "Turn sharing on",
  // The setup-once screen's own "Continue".
  open_box_setup: BOX_SETUP_CONTINUE,
};

/**
 * C89 (Dee, 17 Dec, word for word): the key store no longer holds this device's identity. Windows has "Credential Manager" in
 * the two places Mac has "keychain"; any platform that is not Windows (the app runs on Mac and Windows only) gets the Mac words.
 */
export function identityGoneCause(platform: "mac" | "windows", boxHasCopyDetailsOnly = false): string {
  const windows = platform === "windows";
  const where = windows ? "Windows Credential Manager" : "your Mac's keychain";
  const backup = windows ? "a backup of Credential Manager" : "a backup of your keychain";
  // The app window's box has "Copy details" only (Dee, 17 Dec): its step is hers, and Settings is reachable beside it.
  if (boxHasCopyDetailsOnly) {
    return `Batonly's keys are gone from ${where}, so sharing can't start. If you have ${backup}, put it back. Then quit Batonly and open it again. If this box comes back, press “Copy details” and tell us with “Send feedback” in Settings.`;
  }
  return `Batonly's keys are gone from ${where}, so sharing can't start. If you have ${backup}, put it back, then press “Check again”. Otherwise tell us with “Send feedback” in Settings.`;
}

/** The computer this window runs on, from the webview's user-agent (not `shareFlow.platformOf`: that imports this file). */
function thisPlatform(): "mac" | "windows" {
  return typeof navigator !== "undefined" && /Windows/i.test(navigator.userAgent) ? "windows" : "mac";
}

const IDENTITY_GONE_CODES = ["key_store_identity_gone", "app_key_store_identity_gone"];

export interface Failure {
  /** The code it was made for: the entry's own, or, when no entry has it, the original code, cleaned to what "Copy details" may copy (`unknown` if none). */
  code: string;
  title: string;
  /** One sentence naming the cause. */
  cause: string;
  /** The fix, as the button. */
  fix: { action: FixAction; label: string };
  /** True when no named cause is known: "Copy details" is offered next to the button. */
  unknown: boolean;
}

interface Entry {
  title: string;
  cause: string;
  fix: FixAction;
  /** No named cause: "Copy details" is offered next to the button. */
  copy?: boolean;
}

/** The shared agent's ID for a setup the app makes (`turn_on::SHARED_AGENT_ID` in Rust; a test compares them). */
export const SHARED_AGENT_ID = "shared-agent";

/** The entries by code. Several codes may share one entry (see {@link ALIASES}). Words are Dee's (14 Dec). */
const ENTRIES: Record<string, Entry> = {
  // The connector says OpenClaw has no setup on this computer (#1473).
  openclaw_config_missing: {
    title: "OpenClaw isn't set up yet",
    cause: "There's nothing to share until OpenClaw is set up on this computer.",
    fix: "check_again",
  },
  // The doctor's line for a gateway that does not answer (#1496). "Isn't running" may be false while it is starting.
  openclaw_gateway_not_answering: {
    title: "OpenClaw isn't answering",
    cause: "If you just started it, wait a moment. If it stays like this, start OpenClaw again.",
    fix: "check_again",
  },
  // The connector could not start and the reason is not one we can name (#1473).
  start_failed: {
    title: "Sharing couldn't start",
    cause: "Batonly can't tell why. If it keeps happening, copy the details for whoever helps you.",
    fix: "check_again",
    copy: true,
  },
  // An installed connector older than the app's Beta Terms refuses the terms record the app saved (the log line
  // `terms::NOT_AGREED`, read by `start_error.rs` as `connector_needs_update`). Say why, and that it needs updating.
  connector_needs_update: {
    title: "Sharing couldn't start",
    cause:
      "The part of Batonly that shares your agent is older than this app and doesn't know the current Beta Terms, so sharing can't start. Run batonly update in a terminal, then restart sharing, and check again.",
    fix: "check_again",
  },
  // The wait for sharing to start ran out with no reason read.
  start_timed_out: {
    title: "Sharing is taking a while",
    cause: "It may still be starting. Check again in a minute.",
    fix: "check_again",
  },
  // Settings: sharing is switched on and not running, with no cause read. The title is the tray's (C52).
  sharing_not_running: {
    title: "Sharing isn't working",
    cause: "Sharing is switched on but isn't running, and Batonly can't tell why.",
    fix: "check_again",
    copy: true,
  },
  // C94 (#1802): the service runs, but its copies for friends wait for OpenClaw. Dee's words, the same as the check's
  // (`copies_not_taken_in`), then what to do (`COPIES_WAITING_FIX`, as `connector doctor` says it). Shown under "Sharing isn't working."
  sharing_copies_waiting: {
    title: "Sharing isn't working",
    cause: `${checkWords("copies_not_taken_in")} ${COPIES_WAITING_FIX}`,
    fix: "check_again",
  },
  // C94 (#1802): the connector refuses to start sharing because friends' copies would run on a key that is not an
  // OpenRouter key. Dee's words, the same as the check's, and one button, "Add an OpenRouter key.", which opens the key box.
  copies_need_openrouter: {
    title: "Sharing isn't working",
    cause: checkWords("copies_need_openrouter"),
    fix: "add_openrouter_key",
  },
  // C106 (#1853; Dee, 17 Dec, word for word): the owner denied the connector's keychain prompt (Mac,
  // `key_store_canceled`); the connector stopped and asks again only when sharing is turned on. "batonly" is lower
  // case, as the connector's prompt shows it. The app's own denial at start (C89) has its own next step.
  key_store_canceled: {
    title: "Sharing couldn't start",
    cause:
      "Batonly couldn't open its keys, because your Mac was told not to let it use the keychain. Press “Turn sharing on” again. When your Mac asks about batonly and the keychain, type your Mac password and press “Always Allow”.",
    fix: "turn_on",
  },
  // C89 (#1777; Dee, 17 Dec, word for word): the owner denied the keychain prompt when the app started (Mac,
  // `key_store_canceled`). Quitting and opening again brings the prompt back. No title and no button but "Copy details"
  // (the box has no other); nothing about BATONLY_KEY_STORE or files. A locked keychain keeps its own line.
  app_key_store_canceled: {
    title: "",
    cause:
      "Batonly couldn't open its keys, because your Mac was told not to let it use the keychain. Quit Batonly and open it again. When your Mac asks about Batonly and the keychain, type your Mac password and press “Always Allow”.",
    fix: "copy_details",
    copy: true,
  },
  // C89 (#1777; Dee, 17 Dec, word for word): the key store works and no longer holds this device's identity (Mac and
  // Windows words: see `identityGoneCause`; this entry's own cause is the Mac one). The connector refused to start. No file
  // or folder name, no "delete", no "pair again". The box's "Check again" is the screen's own button.
  key_store_identity_gone: {
    title: "Sharing couldn't start",
    cause: identityGoneCause("mac"),
    fix: "check_again",
  },
  // C89: the same start stopped in the app's own window. Its box has "Copy details" only (no "Check again" button), so
  // Dee gave it its own step (17 Dec): put the backup back, quit and open again, "Copy details" and "Send feedback".
  app_key_store_identity_gone: {
    title: "",
    cause: identityGoneCause("mac", true),
    fix: "copy_details",
    copy: true,
  },
  // Settings: the state of sharing can't be read, where the tray says "Sharing isn't working" and its "See why…" opens
  // this. Dee's words (15 Dec, C52), not the not-running sentence.
  sharing_cant_tell: {
    title: "Sharing isn't working",
    cause: "Batonly can't tell whether sharing is on.",
    fix: "check_again",
    copy: true,
  },
  // A store (wire, task) still could not be opened after trying again (#1573). Dee's words (14 Dec): the same title as
  // `start_failed`, and no ownership fix here (the connector's log and the terminal name the folder). The first two
  // sentences are `UNOPENABLE_APP_TEXT` (batonly-core), which the app's window uses; the path never comes here.
  store_unopenable: {
    title: "Sharing couldn't start",
    cause:
      "Batonly couldn't open its own files. Another program may be using one, or this account may not be allowed to open them. If it keeps happening, copy the details for whoever helps you.",
    fix: "check_again",
    copy: true,
  },
  // The invite link of a friend ran out or was used.
  link_expired_or_used: {
    title: "This link no longer works",
    cause: "It ran out, or someone already used it.",
    fix: "start_again",
  },
  // The joining ended before it finished.
  pair_ended: {
    title: "Joining stopped",
    cause: "It ended before it finished.",
    fix: "start_again",
  },
  // A skill the owner chose could not be switched on. The title names the skill when the screen knows it (see `failureFor`).
  skill_not_switched_on: {
    title: "Couldn't switch on this skill",
    cause: "Friends can't use it until it's on.",
    fix: "try_again",
  },
  // The owner's setup check fails. The cause is the failing lines' own sentences, joined by `needsFixingFailure`.
  needs_fixing: {
    title: "Sharing can't start yet",
    cause: "",
    fix: "check_again",
  },
  // C44 part 3b: "Turn sharing on" found no program ready to share. With the program found but not ready, its own
  // line (6.11); with neither found, Dee's line for that. Dee's words (3b).
  share_nothing_ready: {
    title: "No agent to share yet",
    cause: "Batonly shares an agent from OpenClaw or Hermes, and neither is ready on this computer.",
    fix: "check_again",
  },
  // Item 895: OpenClaw is set up and Batonly can't find its program (`why: program_not_found`). Dee's words. No
  // picker: the fix is that Batonly finds it (the usual folders, `openclaw_search.rs`).
  "share_nothing_ready.openclaw_not_found": {
    title: "Batonly can't find OpenClaw",
    cause: "OpenClaw is set up on this computer, but Batonly can't find the program itself. It may be installed in a place Batonly doesn't look.",
    fix: "check_again",
    copy: true,
  },
  // Item 895: "Turn sharing on" made the setup and could not go on with it (share_not_set_up at the first turn-on).
  // Only "Share your agent" says this (`turnOnFailureCode`); other places keep their own sentence. Dee's words.
  "share_not_set_up.turn_on": {
    title: "Sharing couldn't be set up",
    cause: "Batonly didn't finish setting sharing up on this computer. Nothing is shared. Try again.",
    fix: "try_again",
    copy: true,
  },
  "share_nothing_ready.hermes": {
    title: "Hermes isn't set up yet",
    cause: "There's nothing to share until Hermes is set up on this computer.",
    fix: "check_again",
  },
  // A legacy box setup record without its program: show the setup-once
  // screen and its "Continue", never the OpenClaw/Hermes fallback.
  "share_nothing_ready.boxed": {
    title: BOX_SETUP_TITLE,
    cause: "",
    fix: "open_box_setup",
  },
  // C44 part 3b: OpenClaw already has an agent with the ID the first setup uses (`turn_on::SHARED_AGENT_ID`); Batonly
  // never writes over it. Dee's words (16 Dec, item 1051), with "Try again". "perhaps": the ID can also be taken by an
  // agent the owner made (`config_agent_with_id` matches any agent in OpenClaw's config).
  share_agent_id_taken: {
    title: "Sharing can't start yet",
    cause: "Your OpenClaw already has an agent called shared-agent, perhaps from an earlier setup of Batonly on this computer. This Batonly doesn't know it, so it leaves it alone, and nothing is shared. Please don't delete it in OpenClaw, because Batonly couldn't use that name again afterwards. If you moved or removed Batonly's folder, put it back and try again. Otherwise, tell us with “Send feedback” in Settings.",
    fix: "try_again",
  },
  // C44 part 3b: a new OpenClaw setup could not read OpenClaw's config to tell whether the ID is taken (it can't be
  // opened, or it isn't valid); nothing was asked or written. Dee's words (3b), with "Copy details".
  share_openclaw_config_unreadable: {
    title: "Sharing can't start yet",
    cause:
      "Batonly couldn't read OpenClaw's settings, so it changed nothing. This account may not be allowed to open them, or they may be damaged. Check that OpenClaw itself still works, then try again. If it keeps happening, copy the details for whoever helps you.",
    fix: "check_again",
    copy: true,
  },
  // The `sharing` window could not be made (`sharing_open`, #1842). Dee's words (16 Dec); the title is the screen's own.
  // Quitting Batonly does not stop sharing for friends already in (the connector runs on in the background), so the
  // cause may tell the person to quit it. "Try again" and "Copy details".
  window_failed: {
    title: "Batonly couldn't finish this",
    cause: "Batonly couldn't open the sharing window. Try again, and if it keeps happening, quit Batonly and open it again.",
    fix: "try_again",
    copy: true,
  },
  // Nobody has words for this one.
  unknown: {
    title: "Batonly couldn't finish this",
    cause: "It can't tell why.",
    fix: "copy_details",
    copy: true,
  },
};

/** Codes that use another code's entry. */
const ALIASES: Record<string, string> = {
  pair_cancelled: "pair_ended",
  no_pairing_open: "pair_ended",
  other: "start_failed",
  skill_unknown: "skill_not_switched_on",
  skill_denied: "skill_not_switched_on",
  "share_nothing_ready.openclaw": "openclaw_config_missing",
};

/** A failed step with no words of its own: says so; the screen offers "Copy details" next to it. Never "ask for help" alone. */
export const UNKNOWN_STEP_LINE = "Batonly couldn't finish this and can't tell why. Try again, or copy the details for whoever helps you.";

/** The code as "Copy details" may carry it: letters, digits, `_`, `.`, `,` and `-` (an agent ID has dashes), at most 60 characters. */
export function safeCode(code: string | null | undefined): string {
  return (code ?? "").replace(/[^a-z0-9_.,-]/gi, "").slice(0, 60);
}

/**
 * The words for a failure code. An unknown code gets the entry that says so and offers "Copy details", and keeps its
 * own (cleaned) code for that copy. `skill` is the skill's name as the owner's list shows it.
 */
export function failureFor(code: string | null | undefined, opts: { fix?: FixAction; skill?: string; forms?: Forms | null; variant?: string | null; platform?: "mac" | "windows" } = {}): Failure {
  // C61: "Sharing couldn't start", and the cause is #1516's failure text with the settings' names.
  const notRemoved = code ? notRemovedSettings(code) : [];
  if (notRemoved.length > 0) {
    // Dee, 14 Dec: "Check again" is the one button, and the cause says nothing was changed (the removal was undone).
    const f = failureFor("start_failed", { fix: "check_again" });
    return { ...f, code: safeCode(code), cause: `${removeFailedText(notRemoved)} ${NOTHING_CHANGED}`, unknown: false };
  }
  // C51 (Dee, 15 Dec): an OpenClaw agent of the owner's own has an ID Batonly keeps. "Check again" and "Copy details".
  const reserved = reservedAgentWords(code);
  if (reserved) {
    return { code: safeCode(code), title: reserved.title ?? ENTRIES.unknown!.title, cause: reserved.cause, fix: { action: "check_again", label: FIX_LABELS.check_again }, unknown: true };
  }
  const key = code ? (ALIASES[code] ?? code) : "unknown";
  const known = Object.prototype.hasOwnProperty.call(ENTRIES, key) && key !== "unknown";
  const e = ENTRIES[known ? key : "unknown"]!;
  // C51: a documented code with Dee's words in the table (`failureWords.ts`). Her title when she gave one, else the screen's
  // own "Batonly couldn't finish this"; "Try again" unless she named another button; "Copy details" where she asked for it.
  // A sentence that needs a name (`forms`, and `variant` for the form of the case) is unknown without one.
  const own = known ? null : ownWords(code, opts.forms ?? null, opts.variant ?? null);
  if (own) {
    const extra = ownFix(code);
    // A button of the entry's own ("Open Settings") is not the screen's to change; else the screen's, else Dee's, else "Try again".
    const action: FixAction = extra?.button === FIX_LABELS.open_settings ? "open_settings" : (opts.fix ?? (extra?.copy === true && extra.fix === null ? "copy_details" : extra?.fix ?? "try_again"));
    return {
      code: safeCode(code),
      title: own.title ?? ENTRIES.unknown!.title,
      cause: own.cause,
      fix: { action, label: FIX_LABELS[action] },
      unknown: extra?.copy === true,
    };
  }
  const action = opts.fix ?? e.fix;
  const skill = opts.skill?.trim();
  const title = known && key === "skill_not_switched_on" && skill ? `Couldn't switch on ${skill}` : e.title;
  // C89: the words for a key store that lost the identity depend on the computer: Dee gave Mac and Windows.
  const cause = known && IDENTITY_GONE_CODES.includes(key) ? identityGoneCause(opts.platform ?? thisPlatform(), key === "app_key_store_identity_gone") : e.cause;
  return { code: known ? key : safeCode(code) || "unknown", title, cause, fix: { action, label: FIX_LABELS[action] }, unknown: !known || e.copy === true };
}

/**
 * Why sharing cannot start, from the connector's reason (`connector_start_error`). With no reason read, the wait ran
 * out and sharing may still be starting. `fix` is what the screen's button does ("Keep sharing" on the invite screen).
 */
export function startFailure(code: string | null | undefined, fix: FixAction = "check_again"): Failure {
  return failureFor(code ? code : "start_timed_out", { fix });
}

/** "Needs fixing" never stands alone: the box names what needs fixing (each failing line's sentence, once) and gives the fix. */
export function needsFixingFailure(reasons: string[], codes: string[] = [], opts: { undescribed?: boolean } = {}): Failure {
  const f = failureFor("needs_fixing");
  const code = codes.length > 0 ? `needs_fixing.${codes.join(",")}` : f.code;
  return { ...f, code, cause: reasons.join(" "), unknown: opts.undescribed === true };
}

/** What "Copy details" copies: the code only. Never a path, a name, a key or the backend's own text. */
export function failureDetails(code: string | null | undefined): string {
  const safe = safeCode(code);
  return `Batonly stopped at: ${safe === "" ? "unknown" : safe}`;
}

/**
 * The slips a friend sees on a card that came back (C36's page uses these; each is written once). `owner` is the
 * owner's name as the page already shows it, isolated (it is never put in markup); `null` when the page has no name,
 * which only the slips Dee wrote a "Your friend's" form for have (the others are then null). A code with no slip here
 * is null: the page decides, and C51 adds the rest.
 */
export const FRIEND_SLIP_CODES = ["agent_stopped", "agent_key_failed", "agent_cannot_check", "agent_lent"] as const;
export type FriendSlipCode = (typeof FRIEND_SLIP_CODES)[number];

export function friendSlip(code: string, owner: string | null): string | null {
  switch (code) {
    // Sharing restarted to take an AI key, was switched off, or the computer went off: one slip, true in every case
    // (Dee, 13 Dec). It replaces "Sam's agent restarted."
    case "agent_stopped":
      return owner === null ? null : `${owner}'s agent stopped before it finished. Pass the card again.`;
    // The owner's AI key no longer works (C16; Dee, 13 Dec, #1417; the "Your friend's" form of the same line, Bob 15
    // Dec). The owner has the notice (C16 part 4).
    case "agent_key_failed":
      return owner === null
        ? "Your friend's agent can't work right now. Its AI account needs topping up or renewing, and your friend has a notice about it."
        : `${owner}'s agent can't work right now. Its AI account needs topping up or renewing, and ${owner} has a notice about it.`;
    // What AI models cost could not be checked (C16 part 4, `friends_route_unset`; Dee, 14 Dec). True only because
    // the owner gets the "Check again" notice, built in the same PR.
    case "agent_cannot_check":
      return owner === null
        ? "Your friend's agent can't work right now. Your friend has a notice about it."
        : `${owner}'s agent can't work right now. ${owner} has a notice about it.`;
    // The agent is lent to someone else (C17; Dee, 13 Dec).
    case "agent_lent":
      return owner === null
        ? null
        : `${owner}'s agent is lent to someone else right now. ${owner} has a notice about it. Open this link again later.`;
    default:
      return null;
  }
}

/**
 * The slip for a friend's card that ended with the connector's `params.code` (C16 part 4): the owner's key failed
 * (`friends_key_failed`), or what AI models cost could not be checked (`friends_route_unset`). Any other code: null.
 */
export function friendSlipOfCode(code: string | null | undefined): FriendSlipCode | null {
  switch (code) {
    case "friends_key_failed":
      return "agent_key_failed";
    case "friends_route_unset":
      return "agent_cannot_check";
    default:
      return null;
  }
}

/** Copies {@link failureDetails}; false when the clipboard refused. */
export async function copyDetails(code: string | null | undefined): Promise<boolean> {
  try {
    await copyText(failureDetails(code));
    return true;
  } catch {
    return false;
  }
}
