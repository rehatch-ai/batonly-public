/**
 * #1452 (C51): the table from a documented failure code to its words and its fix, for every refusal that can reach the
 * sharing screens or a friend's card. The words are Dee's (15 Dec), exactly: nobody else writes them. A code whose
 * words are not given yet would hold an empty `OPEN_` constant (nothing shown) and fail `failureWords.test.ts`.
 *
 * Each documented code (the sections of `docs/protocol/errors.md` listed in the test) is exactly one of:
 *  - `via`: worded already by a screen's own function (the test calls it and checks it is not that function's unknown line);
 *  - `screen`: worded already in that file (the test checks the file still holds `has`);
 *  - `silent`: the person is shown nothing, with the reason;
 *  - own words (`words`): worded here. `fix` is the button when Dee names one ("Try again" where the screen has no other),
 *    `copy` adds "Copy details", `button` is a button of its own.
 *
 * `{who}` and `{Who}` are the other device, or the name of the other person (the caller gives it); `{links}`, `{hours}`
 * and `{minutes}` are read from the code ({@link INVITE_LINKS_MAX} and the others, which the test ties to the Rust
 * constants). `where` and `can` say where the code reaches the person and what they can do: for Dee, never shown.
 */
import type { FixAction } from "./failure";

/** `TOKENS_PER_DEVICE`, `LIFETIME_SECS / 3600` and `CLOCK_SLACK_SECS / 60` of `batonly-core/src/pairing/invite.rs` (the test checks). */
export const INVITE_LINKS_MAX = 20;
export const INVITE_HOURS = 24;
export const INVITE_CLOCK_MINUTES = 5;

export interface Words {
  /** The box's title, when Dee gave one; else the screen's own. */
  title?: string;
  /** One sentence (or two) naming the cause and the fix. */
  cause: string;
  /** The same sentence for a case that differs (`reason_params.missing`). */
  variants?: Record<string, string>;
}

export type Probe = "setup" | "key" | "flow" | "again" | "restart" | "choose" | "aiKey" | "pairFailed";

export type WordsEntry =
  | { via: Probe }
  | { screen: string; has: string }
  | { silent: string }
  | { words: Words; fix?: FixAction; copy?: true; button?: string; where: string; can: string };

/** The names a sentence is written with. */
export interface Forms {
  who?: string;
  Who?: string;
  /** The agent ID of `agent_id_reserved` (an ID the connector reserves and logged in its own normalised form). */
  id?: string;
}

/** Every documented code in scope, by code. Sorted by code. */
export const FAILURE_WORDS: Record<string, WordsEntry> = {
  "agent_id_reserved": { words: { title: "Sharing can't start yet", cause: "One of your OpenClaw agents is named “{id}”. Batonly keeps names that start with “rh-” for the copies it makes for your friends. Give that agent another name in OpenClaw, then check again.", variants: { mode3: "One of your OpenClaw agents is named “{id}”. Batonly keeps that name for its own use. Give that agent another name in OpenClaw, then check again.", nameless: "One of your OpenClaw agents has a name that starts with “rh-”. Batonly keeps those names for the copies it makes for your friends. Give that agent another name in OpenClaw, then check again." } }, fix: "check_again", copy: true, where: "Sharing can't start: the connector's log line names an OpenClaw agent of the owner's own whose ID Batonly keeps (rh-... or mode3); the app reads it as a start error (start_error.rs), shown in the failure box of the screens that start sharing.", can: "Rename that agent in OpenClaw, then check again." },
  "bad_name": { words: { cause: "The name Batonly has for this computer is too long or runs over more than one line. Change it in Settings, then try again." }, where: "Sharer pairing, making the link: this computer's name is too long or not one line.", can: "Change the name in Settings, then try again." },
  "bad_relay": { words: { cause: "Batonly can't use the server address saved on this computer, so no link was made. If it keeps happening, copy the details for whoever helps you." }, fix: "try_again", copy: true, where: "Sharer pairing, making the link: this computer's relay address can't be used.", can: "Unknown to us; probably Copy details." },
  "friends_check_busy": { silent: "Dee, 15 Dec: no sentence; while a check runs the button reads \"Checking\u2026\" and can't be pressed" },
  "friends_check_too_soon": { words: { cause: "Batonly checked a moment ago. Try again in half a minute." }, where: "Owner's notice \"Check again\": the last check started less than 30 seconds ago (the wait in seconds is known). Today nothing is said.", can: "Wait about that long, then check again." },
  "friends_key_failed": { screen: "lib/friendsNotice.ts", has: "KEY_NOTICES" },
  "friends_model_without_zero_retention": { silent: "errors.md: B's log only; the person gets the notice friends_route_unset" },
  "friends_models_refused": { silent: "errors.md: B's log only; the person gets the notice friends_route_unset" },
  "friends_not_served": { silent: "Dee, 15 Dec: no sentence; the notice is out of date then, so it is taken away and nothing is said" },
  "friends_route_unknown": { silent: "errors.md: B's log only; the person gets the notice friends_route_unset" },
  "friends_route_unset": { screen: "lib/friendsNotice.ts", has: "ROUTE_UNSET_NOTICE" },
  "identity_error": { words: { cause: "Batonly couldn't read this computer's own identity. Restart Batonly. If it keeps happening, tell us with Send feedback in Settings." }, where: "Sharer pairing, making the link: this computer's keys can't be read. (The six-words dialog already has a sentence for this code, \"Batonly couldn't read this computer's own identity. Restart Batonly. If it keeps happening, tell us with Send feedback in Settings.\" Reuse it here?)", can: "Restart Batonly; Copy details." },
  "invite.agent_busy": { screen: "../../friend-page/src/list/link-endings.mjs", has: "invite.agent_busy" },
  "invite.already_paired": { silent: "errors.md: the person sees nothing" },
  "invite.app_only": { screen: "../../friend-page/src/list/strings.mjs", has: "appOnly:" },
  "invite.bad_accept": { screen: "../../friend-page/src/list/link-endings.mjs", has: "invite.bad_accept" },
  "invite.bad_proof": { silent: "errors.md: never answered; the person sees nothing" },
  "invite.clock_off": { words: { cause: "This computer's clock is more than {minutes} minutes off. No link was made. Set the date and time right, then copy the link again." }, where: "Owner makes a link (C12/C44). errors.md has: \"This computer's clock is more than 5 minutes off the Batonly server's. No link was made. Set the date and time right, then make the link again.\"", can: "Set the clock, then make the link again." },
  "invite.link_expired": { screen: "../../friend-page/src/list/link-endings.mjs", has: "invite.link_expired" },
  "invite.link_gone": { words: { cause: "That link was already handed out, or wasn't picked up in time. Copy a new link." }, where: "Owner: the link was handed out already, or nobody took it within 60 seconds. errors.md has a fragment: \"this link was handed out already, or nobody took it in time; make a new one\".", can: "Make a new link." },
  "invite.link_used": { screen: "../../friend-page/src/list/link-endings.mjs", has: "invite.link_used" },
  "invite.link_withdrawn": { screen: "../../friend-page/src/list/link-endings.mjs", has: "invite.link_withdrawn" },
  "invite.not_admitted": { silent: "errors.md: dropped unanswered; the person sees nothing" },
  "invite.not_connected": { words: { cause: "Batonly couldn't reach its server just now, so no link was made. Try again in a moment. If it keeps happening, check this computer's internet connection." }, where: "Owner makes a link (C12/C44). errors.md has: \"The connector could not reach the Batonly server just now, so no link was made. Try again in a moment; if it keeps happening, check this computer's internet connection.\" (says \"the connector\"; Dee to confirm)", can: "Try again; check the internet connection." },
  "invite.not_kept": { words: { cause: "Batonly couldn't save the link on this computer, so no link was made. If it keeps happening, copy the details for whoever helps you." }, fix: "try_again", copy: true, where: "Owner makes a link: this computer could not keep the link record or its secret. errors.md: \"why\" only.", can: "Unknown to us; probably Copy details." },
  "invite.relay_refused": { words: { cause: "Batonly's server didn't make a link just now. Try again in a moment." }, where: "Owner makes a link: the server refused for another reason (such as too many requests). errors.md has only a fragment: \"the relay's code and 'no link was made. Try again in a moment'\" (a code is not a sentence).", can: "Try again in a moment." },
  "invite.relay_too_old": { words: { cause: "Batonly's server needs an update before invite links work. No link was made. Try again later." }, where: "Owner makes a link (C12/C44). errors.md has: \"The Batonly server this computer uses needs an update before invite links work. No link was made.\"", can: "Wait for the server update." },
  "invite.removed": { screen: "../../friend-page/src/list/link-endings.mjs", has: "invite.removed" },
  "invite.replaced": { screen: "../../friend-page/src/list/link-endings.mjs", has: "invite.replaced" },
  "invite.six_words_on": { screen: "lib/sixWords.ts", has: "NO_LINK_COPIED_SIX_WORDS_ON" },
  "invite.stopped": { words: { cause: "The link was ended while it was being made, so nothing was copied. Copy a new link if you still need one." }, where: "Owner: a stop of every link ran while one was being made, so it was not shown. errors.md has a fragment: \"the link was stopped while it was being made, so it was not shown; make a new one if you still need it\".", can: "Make a new link." },
  "invite.too_many_links": { words: { cause: "You have {links} invite links waiting to be opened, the most at one time. Each one runs out after {hours} hours. No link was made." }, where: "Owner makes a link (C12/C44). errors.md has a full sentence (20 links at once; each runs out after 24 hours).", can: "Wait for one to run out, then make a new one." },
  "invite.unknown_link": { words: { cause: "That link isn't on this computer any more. It ran out, or it was made on another computer." }, where: "Owner stops a link this computer does not hold (C12). errors.md has: \"this computer has no such invite link: it ran out, or it was made on another computer\".", can: "Make a new link if still needed." },
  "invite.used_up": { screen: "../../friend-page/src/list/link-endings.mjs", has: "invite.used_up" },
  "invite.wrong_handshake": { silent: "errors.md: the person sees nothing" },
  "key_rotation_running": { words: { cause: "This computer's key change isn't finished, so no link was made. Open Settings and finish it under “This computer's key”, then copy the link again." }, button: "Open Settings", where: "Sharer pairing, making the link: this computer's device key change was sent and is not finished. (The six-words dialog already has: \"This computer is changing its device key, so pairing is switched off until that finishes. Finish or discard the key change, then try again.\" Reuse it here?)", can: "Wait for the key change to finish, then try again." },
  "mode3_mismatch": { words: { cause: "{Who} changed how it runs tools after this task was made, so the task wasn't run. The new settings have to be approved again before you send the task again. This is set up in a terminal for now." }, where: "The task's detail panel (TaskDetail.svelte): a tools task (Mode 3) refused because the other device changed how it runs tools since the task was made.", can: "Approve the new settings again, then send the task again." },
  "mode3_needs_own_device": { words: { cause: "Running tools on this computer works only between your own devices, and the two haven't both been marked as yours. Mark each one on the other, then send again. This is set up in a terminal for now.", variants: {this_device: "Running tools on this computer works only between your own devices, and this computer hasn't marked {who} as yours. Mark it here, then send again. This is set up in a terminal for now.", other_device: "Running tools on this computer works only between your own devices, and {who} hasn't marked this computer as yours. Mark it on {who}, then send again. If it is marked there already, {who} also has to share running tools with this computer; the mark shows here only after that. This is set up in a terminal for now."} }, where: "The task's detail panel (three forms by what is missing), and a clause in the 'can't send again' explanation (actions.ts).", can: "Mark the devices as their own, then send again." },
  "mode3_not_own_device": { words: { cause: "Running tools on this computer works only between your own devices, and {who} hasn't marked this computer as yours. Mark it on {who}, then send again. This is set up in a terminal for now." }, where: "The task's detail panel: a tools task refused because the other device has not marked this computer as the person's own.", can: "Mark it on the other device, then send again." },
  "not_built": { via: "setup" },
  "pair.bad_commitment": { via: "pairFailed" },
  "pair.link_leaked": { via: "pairFailed" },
  "pair.reveal_timeout": { via: "pairFailed" },
  "pair.unsupported_version": { via: "pairFailed" },
  "pair.verify_incomplete": { screen: "lib/reverify.ts", has: "case \"incomplete\"" },
  "pair_cancelled": { via: "flow" },
  "pair_ended": { via: "flow" },
  "pair_not_asking": { via: "flow" },
  "pairing_in_progress": { via: "flow" },
  "peer_file_unreadable": { words: { cause: "Batonly couldn't read what it keeps about one of the people or devices you let in, so no link was made. If it keeps happening, copy the details for whoever helps you." }, fix: "try_again", copy: true, where: "Sharer pairing, making the link (\"Invite\"): a paired device's record on this computer can't be read.", can: "Unknown to us; probably Copy details." },
  "relay_unreachable": { via: "flow" },
  "service_bad_env": { via: "again" },
  "service_bad_path": { words: { title: "Sharing couldn't start", cause: "Batonly can't start sharing from the folder it is in. If it keeps happening, copy the details for whoever helps you." }, fix: "check_again", copy: true, where: "\"Turn sharing on\" / restart: a path the start-at-sign-in file can't hold (not absolute, not UTF-8, a control character, or no folder). Today: the unknown line.", can: "Unknown to us; probably Copy details." },
  "service_busy": { via: "again" },
  "service_config_invalid": { words: { title: "Sharing couldn't start", cause: "Batonly couldn't read its own sharing setup. If it keeps happening, copy the details for whoever helps you." }, fix: "check_again", copy: true, where: "\"Turn sharing on\" / restart: the sharing setup file can't be loaded. Today: the unknown line.", can: "Copy details; Dee decides." },
  "service_io": { via: "again" },
  "service_manager_failed": { via: "again" },
  "service_not_installed": { via: "restart" },
  "service_not_set_up": { words: { cause: "Batonly can't find its sharing setup on this computer. Open “My agent” and choose “Turn sharing on” to set it up again." }, where: "\"Turn sharing on\" / restart: this computer has no sharing setup file. Today: the unknown line.", can: "Set sharing up first." },
  "service_root_refused": { words: { cause: "Batonly is running as this computer's administrator, and sharing works only in your own account. Close Batonly, open it as yourself, then try again." }, where: "\"Turn sharing on\": Batonly is running as the administrator (root); sharing is per user.", can: "Open Batonly as your own user, then try again." },
  "service_runtime_refused": { words: { cause: "This setup is for testing and can't be shared." }, fix: "copy_details", copy: true, where: "\"Turn sharing on\": the setup names the test stand-in runtime, which the service refuses. Developer-only; not expected for a person.", can: "Copy details." },
  "service_unit_changed": { via: "restart" },
  "service_unit_foreign": { via: "again" },
  "service_unit_other_data_dir": { via: "again" },
  "service_unit_unsafe": { via: "again" },
  "service_unsupported_os": { via: "again" },
  "share_agent_id_taken": { screen: "lib/failure.ts", has: "share_agent_id_taken: {" },
  "share_ai_key_no_copies": { silent: "errors.md: the app shows no key box there, so the person never reaches it" },
  "share_ai_key_refused": { via: "aiKey" },
  "share_ai_key_remove_failed": { screen: "lib/aiKey.ts", has: "REMOVE_FAILED" },
  "share_already_set_up": { via: "setup" },
  "share_check_busy": { screen: "components/ShareAgain.svelte", has: "share_check_busy" },
  "share_check_timeout": { screen: "components/ShareAgain.svelte", has: "share_check_timeout" },
  "share_config_changed": { via: "key" },
  "share_config_invalid": { via: "key" },
  "share_data_dir_outside_profile": { via: "key" },
  "share_defaults_not_removable": { screen: "components/ShareSetupCheck.svelte", has: "share_defaults_not_removable" },
  "share_defaults_not_restored": { screen: "components/ShareSetupCheck.svelte", has: "share_defaults_not_restored" },
  "share_defaults_remove_failed": { screen: "components/ShareSetupCheck.svelte", has: "kind: \"failed\"" },
  "share_detect_busy": { words: { cause: "Batonly is still looking. Try again in a moment." }, where: "Setup screen, \"Look again\" pressed while a look is still running.", can: "Wait a moment, then look again." },
  "share_hermes_busy": { via: "choose" },
  "share_hermes_changed": { via: "choose" },
  "share_hermes_no_such_row": { words: { cause: "That Hermes program isn't there any more. Look again, then pick one." }, where: "\"Choose the Hermes program\": the row picked is no longer in the last search.", can: "Look again, then pick again." },
  "share_hermes_not_set_up": { words: { cause: "Sharing isn't set up on this computer yet. Open “My agent” and choose “Turn sharing on” first." }, where: "Settings, saving a chosen Hermes program when no sharing setup exists on this computer.", can: "Set sharing up first." },
  "share_hermes_not_usable": { via: "choose" },
  "share_hermes_settings_changed": { via: "choose" },
  "share_hermes_settings_unreadable": { via: "choose" },
  "share_hermes_write_failed": { via: "choose" },
  "share_key_bad_format": { via: "setup" },
  "share_key_empty": { via: "setup" },
  "share_key_write_failed": { via: "setup" },
  "share_not_hermes": { via: "setup" },
  "share_not_set_up": { via: "setup" },
  "share_nothing_ready": { screen: "lib/failure.ts", has: "share_nothing_ready: {" },
  "share_openclaw_changed": { words: { cause: "OpenClaw changed since Batonly last looked, so nothing was set up. Pick it again." }, where: "Setup screen (Mac), when Continue writes the setup: the OpenClaw program or its Node.js that was offered no longer passes its check; nothing written, the screen looks again.", can: "Look again, then pick it again." },
  "share_openclaw_config_unreadable": { screen: "lib/failure.ts", has: "share_openclaw_config_unreadable: {" },
  "share_put_back_failed": { screen: "components/PutBackLine.svelte", has: "failed" },
  "share_restore_failed": { screen: "components/ShareSetupCheck.svelte", has: "restoreFailed" },
  "turn_on_in_sharing_window": { silent: "C44 part 3b: never shown; the main window opens the sharing window's \"Turn sharing on\" instead (ShareAgain)" },
};

const FILL: Record<string, string> = { links: String(INVITE_LINKS_MAX), hours: String(INVITE_HOURS), minutes: String(INVITE_CLOCK_MINUTES) };

function fill(text: string, forms: Forms | null): string | null {
  let missing = false;
  // One pass, so a name that holds "{who}" is never expanded again.
  const out = text.replace(/\{(who|Who|id|links|hours|minutes)\}/g, (_m, k: string) => {
    if (k === "who" || k === "Who" || k === "id") {
      const v = forms?.[k];
      if (v === undefined) {
        missing = true;
        return "";
      }
      return v;
    }
    return FILL[k] ?? "";
  });
  return missing ? null : out;
}

/**
 * The words of a code that has its own, for a screen's sentence: `null` while the entry has none, or the sentence
 * needs a name and has none. `variant` picks a sentence of `variants` (else the plain one).
 */
export function ownWords(code: string | null | undefined, forms: Forms | null = null, variant: string | null = null, table: Record<string, WordsEntry> = FAILURE_WORDS): Words | null {
  if (!code || !Object.hasOwn(table, code)) return null;
  const e = table[code]!;
  if (!("words" in e)) return null;
  const { title, cause, variants } = e.words;
  const raw = variant !== null && variants !== undefined && Object.hasOwn(variants, variant) ? variants[variant]! : cause;
  if (raw.trim() === "") return null;
  const text = fill(raw, forms);
  if (text === null) return null;
  return title === undefined ? { cause: text } : { title, cause: text };
}

/** The sentence alone, or `null`: what a screen's text function falls back to before its unknown line. */
export function ownCause(code: string | null | undefined, forms: Forms | null = null, variant: string | null = null): string | null {
  return ownWords(code, forms, variant)?.cause ?? null;
}

/** The fix and the extras of a code with its own words. */
export function ownFix(code: string | null | undefined, table: Record<string, WordsEntry> = FAILURE_WORDS): { fix: FixAction | null; copy: boolean; button: string | null } | null {
  if (!code || !Object.hasOwn(table, code)) return null;
  const e = table[code]!;
  return "words" in e ? { fix: e.fix ?? null, copy: e.copy === true, button: e.button ?? null } : null;
}


/**
 * Codes worded by a screen's own function whose sentence sends the person to "Copy details" (Dee, 15 Dec, batch 3: the
 * ones that ended in "Ask for help." and whose cause is not something the owner can put right). They are not in the
 * table's own words; the sentence is in `shareSetup.ts`, `hermesPick.ts` and `shareFlow.ts`.
 */
export const COPY_IN_SCREENS: readonly string[] = [
  "service_bad_env",
  "share_config_invalid",
  "share_data_dir_outside_profile",
  "share_hermes_settings_unreadable",
  "share_hermes_write_failed",
];

/** Whether a failure of this code offers "Copy details" next to its sentence. */
export function offersCopy(code: string | null | undefined): boolean {
  return !!code && (ownFix(code)?.copy === true || COPY_IN_SCREENS.includes(code));
}

/** The code a start error carries (`connector_start_error`): `agent_id_reserved`, with the agent after a dot when the log names a reserved one. */
export const RESERVED_AGENT = "agent_id_reserved";

/**
 * Dee's words for `agent_id_reserved` or `agent_id_reserved.<id>` (C51, 15 Dec): the form with the name when the log
 * gave a clean reserved one ("mode3" gets its own sentence), else the form without it. Never a name that is not a
 * reserved ID in the connector's own form.
 */
export function reservedAgentWords(code: string | null | undefined): Words | null {
  if (!code || (code !== RESERVED_AGENT && !code.startsWith(`${RESERVED_AGENT}.`))) return null;
  const id = code.slice(RESERVED_AGENT.length + 1);
  const clean = /^[a-z0-9_-]{1,64}$/.test(id) && (id === "mode3" || id.startsWith("rh-"));
  return clean ? ownWords(RESERVED_AGENT, { id }, id === "mode3" ? "mode3" : null) : ownWords(RESERVED_AGENT, null, "nameless");
}
