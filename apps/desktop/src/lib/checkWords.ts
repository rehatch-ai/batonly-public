/**
 * Plain words for the lines of the sharing health check (`connector doctor`).
 * One sentence per code, as "Connector doctor codes" and, for `subscription_login_warning`, "Connector warnings" in
 * docs/protocol/errors.md list them; the only action the app offers is "check again". The English the
 * connector prints is never shown or parsed (ui-contract.md § 1).
 */

export type CheckParams = Record<string, unknown>;

/** Extra, caller-made text. `deviceName` must already be an isolated device label (as `quotedDevice` + `isolate` make it); it is never taken from the params. */
export interface CheckExtras {
  deviceName?: string;
}

/** The one button on a check line. */
export const CHECK_AGAIN = "Check again";

/** #1516: Codex installed (it runs without its entry): no button, only this. */
export const CODEX_INSTALLED_LINE =
  "This OpenClaw has Codex installed, and Batonly can't keep Codex away from a shared agent. Uninstall Codex in OpenClaw, or share from a separate OpenClaw, then check again. Batonly hasn't changed anything.";

/**
 * C105 (#1851, Dee, 16 Dec): the first message after a fresh OpenClaw setup, by how many removable settings were found:
 * what is refused, that it is normal, and that Batonly has changed nothing (one setting, or some). Its next step (what to press) goes with the
 * "Show these settings" button on "Share your agent" (`shareStart.ts`).
 */
export const ONE_SETTING_CAUSE =
  "A new OpenClaw setup turns on a setting that Batonly won't share an agent next to. This is normal after setting up OpenClaw, and Batonly hasn't changed anything.";
/** Two or more (Dee: the plural with no number, so three settings read true too). */
export const SOME_SETTINGS_CAUSE =
  "A new OpenClaw setup turns on some settings that Batonly won't share an agent next to. This is normal after setting up OpenClaw, and Batonly hasn't changed anything.";

/** #1516: the settings the app may remove (the line's `removable` param): only these names are ever offered. The
 *  connector's `OPENCLAW_REMOVABLE_SETTINGS` (lockdown.rs) is the one list; a test in start_error.rs holds this to it. */
export const REMOVABLE_SETTINGS = ["plugins.entries.codex", "skills.install", "tools.profile"] as const;

/** The `removable` param of an `openclaw_settings_refused` line, as known names only. */
export function removableSettings(p: Record<string, unknown> | undefined): string[] {
  const raw = typeof p?.removable === "string" ? p.removable : "";
  return raw
    .split(",")
    .map((x) => x.trim())
    .filter((x): x is (typeof REMOVABLE_SETTINGS)[number] => (REMOVABLE_SETTINGS as readonly string[]).includes(x));
}

/** The `unset` param of an `openclaw_settings_refused` line, the refused settings Batonly cannot
 *  remove when others are removable, as OpenClaw names them. Only plain setting names (letters, digits and
 *  `. _ / @ : + -`, at most 200) are shown; anything else is left out, never echoed. */
export function unsetSettings(p: Record<string, unknown> | undefined): string[] {
  const raw = typeof p?.unset === "string" ? p.unset : "";
  return raw
    .split(",")
    .map((x) => x.trim())
    .filter((x) => /^[A-Za-z0-9._\/@:+-]{1,200}$/.test(x));
}

/** A mixed `openclaw_settings_refused` line: some refused settings can be removed and some cannot
 *  (`removable` and `unset` both non-empty), so the screen shows the commands to type and no Remove button. */
export function mixedSettings(p: Record<string, unknown> | undefined): { ours: string[]; theirs: string[] } | null {
  const ours = removableSettings(p);
  const theirs = unsetSettings(p);
  return ours.length > 0 && theirs.length > 0 ? { ours, theirs } : null;
}

/**  the app screen's mixed-case words, in parts so the command lines can sit in a copyable box.
 *  `text` joins them with newlines; the screen's only button is its existing "Check again". */
export function mixedSettingsParts(p: Record<string, unknown>): { first: string; second: string; commands: string; copy: string; then: string } | null {
  const m = mixedSettings(p);
  if (!m) return null;
  return {
    first: "OpenClaw has settings that apply to every agent on it, and Batonly won't share an agent next to them. Batonly hasn't changed anything.",
    second: "First remove these yourself, by typing each line in a terminal:",
    commands: m.theirs.map((s) => `openclaw config unset ${s}`).join("\n"),
    copy: "This changes OpenClaw for all your agents, and Batonly keeps no copy of these, so note their values first.",
    then: `Then press "Check again", and Batonly can remove the rest for you: ${m.ours.join(", ")}. Or share from a separate OpenClaw.`,
  };
}

/** The whole app screen's mixed-case words, as one string (newline-separated). */
export function mixedSettingsText(p: Record<string, unknown>): string | null {
  const parts = mixedSettingsParts(p);
  return parts ? `${parts.first}\n${parts.second}\n${parts.commands}\n${parts.copy}\n${parts.then}` : null;
}

/** How #1495's line names refused settings: plugins by name, the rest counted ("one other setting"). */
export function settingsNamed(pluginIds: string[], others: number): string {
  const plugins = pluginIds.map((x) => PLUGIN_NAMES[x.toLowerCase()] ?? x);
  const named =
    plugins.length === 0
      ? ""
      : plugins.length === 1
        ? `the settings of its ${plugins[0]} plugin`
        : `the settings of its ${plugins.slice(0, -1).join(", ")} and ${plugins[plugins.length - 1]} plugins`;
  const rest = others === 0 ? "" : others === 1 ? "one other setting" : `${others} other settings`;
  return named && rest ? `${named}, and ${rest}` : named || rest || "some settings";
}

/** #1516: the ordinary failure of a removal (OpenClaw is as it was), with the names as #1495's line gives them. */
export function removeFailedText(settings: string[]): string {
  const plugins = settings.filter((s) => s.startsWith("plugins.entries.")).map((s) => s.slice("plugins.entries.".length));
  const what = settingsNamed(plugins, settings.length - plugins.length);
  return settings.length === 1
    ? `Batonly couldn't remove the setting, and OpenClaw is as it was. Try again, or remove it in OpenClaw yourself, then check again: ${what}.`
    : `Batonly couldn't remove the settings, and OpenClaw is as it was. Try again, or remove them in OpenClaw yourself, then check again: ${what}.`;
}

/** #1516: the plain causes when Batonly can't write OpenClaw's settings file ("Put them back"), each said once here. */
export const DISK_FULL_CAUSE = "The disk is full.";
export const NOT_ALLOWED_CAUSE = "Batonly isn't allowed to change OpenClaw's settings file.";
/** #1516: what follows the plain cause when Batonly has a copy (the path is shown on the line only). */
export const COPY_AT = "The copy is at ";

/** The plain cause for a failed write's `cause` param, or null when there are no words for it. */
export function writeCauseText(cause: string): string | null {
  return cause === "disk_full" ? DISK_FULL_CAUSE : cause === "not_allowed" ? NOT_ALLOWED_CAUSE : null;
}

/** The sentence #1495's and #1516's lines end with when nothing was touched. */
export const NOTHING_CHANGED = "Batonly hasn't changed anything.";

/** C61 (Dee, 14 Dec): next to the sharing switch while sharing is off, when putting back what sharing changed failed. */
export const PUT_BACK_FAILED_LINE =
  "Batonly couldn't put your OpenClaw settings back, so your own agents are still missing the optional tools that plugins add.";
/** The one button with it: the same button as #1516's write-back failure. */
export const PUT_BACK_BUTTON = "Put them back";

const PLUGIN_NAMES: Record<string, string> = { anthropic: "Anthropic", codex: "Codex" };

const RUNTIME_NAMES: Record<string, string> = { hermes: "Hermes", openclaw: "OpenClaw" };

function runtimeName(p: CheckParams): string {
  const r = typeof p.runtime === "string" ? p.runtime : "";
  return RUNTIME_NAMES[r] ?? "Your agent program";
}

const WORDS: Record<string, (p: CheckParams, x: CheckExtras) => string> = {
  runtime_release: (p) => {
    const name = runtimeName(p);
    switch (p.status) {
      case "reviewed":
        return `This version of ${name} is one Batonly has checked.`;
      case "unreviewed_allowed":
        return `Batonly hasn't checked this version of ${name} yet; it is shared because you allowed it, but it isn't checked.`;
      case "unreviewed_refused":
        return `Batonly won't share ${name} for now, because it hasn't checked this version of ${name} or can't read which version it is.`;
      default:
        return `Batonly could not tell which version of ${name} this is, so it can't say whether sharing is safe.`;
    }
  },
  peer_key_unusable: (_p, x) =>
    `Batonly can't send anything to ${x.deviceName?.trim() || "one of your paired devices"}, and tasks from it are not accepted.`,
  per_requester_copies_remain: () =>
    "Copies made for earlier people you shared with are still on this computer, so sharing won't start until they are gone.",
  subscription_login_warning: () =>
    "Your shared agent's model can use your own subscription sign-in, and its terms may not allow other people's tasks. Use an API key for that model, or accept that shared tasks use your subscription.",
  old_id_not_purged: () =>
    "This computer's key change didn't fully finish: the old key wasn't removed from Batonly's server. Until the people you share with update, anyone holding the old key could still send tasks to the people you share with who haven't updated yet. Ask each of them to remove their pairing with you.",
  model_key_not_set: () =>
    "Hermes needs its model key before sharing can start, and Batonly can't find it. Add the key, then check again.",
  model_key_file_unusable: () =>
    "Batonly can't use the saved model key: its file is missing or can't be used safely. Add the key again, then check again.",
  service_holds_model_key: () =>
    "The file that starts Batonly's sharing when you log in still holds your model key in plain text, though the key now lives in its own file. Batonly won't start sharing from it until that file is written again.",
  // #1351 (a Mac): the OpenClaw program sharing starts, as its check judges it now. What a start does, never why sharing
  // stopped; no command, no path.
  openclaw_program: (p) => {
    switch (p.problem) {
      case "program_missing":
        return "The OpenClaw program set up for sharing is no longer there, so Batonly won't start sharing with it. Install the OpenClaw version named in the beta notes in the same place, then check again.";
      case "node_missing":
        return "The Node.js that OpenClaw was set up to run on is no longer there, so Batonly won't start sharing with it. Install Node.js again in the same place, then check again.";
      case "anyone_can_change":
        return "Batonly won't start sharing: anyone using this computer can change the OpenClaw program, the Node.js it runs on, or their folders.";
      case "other_account":
        return "Batonly won't start sharing: the OpenClaw program, the Node.js it runs on, or one of their folders belongs to another account on this computer.";
      case "group_can_change":
        return "Another account on this computer may be able to change the OpenClaw program or the Node.js it runs on. From a later version, Batonly won't start sharing while that is so.";
      case "check_unfinished":
        return "Batonly couldn't finish checking the OpenClaw program in time, so it may not start sharing. This can happen when the computer is very busy.";
      default:
        return "Batonly can't tell who else can change the OpenClaw program or what it runs. From a later version, Batonly won't start sharing while that is so.";
    }
  },
  // #1496: the gateway did not answer within the check's wait; it may only be starting.
  // C99 (Dee, 16 Dec): while the copies for friends wait for OpenClaw, the connector keeps a friend's card and tries
  // again by itself (`copies_retry`); otherwise the sentence says nothing of waiting or retrying.
  openclaw_gateway_not_answering: (p) =>
    p.copies_retry === "true"
      ? "OpenClaw isn't answering, so the cards your friends pass wait until it does. If it was just started, it may still be starting: wait a moment, then check again. If it stays like this, start OpenClaw again. Batonly tries again by itself every 2 minutes."
      : "OpenClaw isn't answering yet. If it was just started, it may still be starting: wait a moment, then check again. If it stays like this, start OpenClaw again.",
  // #1495: settings in OpenClaw's own config that apply to every agent on it, which Batonly won't share next to. Checked
  // before sharing changes anything; no command, no setting path. #1516: Codex installed has its own line (no button);
  // settings the app may remove get Dee's line, which goes with the "Remove it…"/"Remove them…" button.
  // Item 963 (Dee, 16 Dec): the copies for friends wait for OpenClaw.
  // Dee, 16 Dec (Sam's decision: friends' copies only on the key box's
  // routing). The app's fix, "Add an OpenRouter key." with the key box's
  // button, comes with the setup-check work.
  copies_need_openrouter: () =>
    "Sharing can't start with this AI key. Batonly needs an OpenRouter key for your friends' cards, and this key is for another service.",
  // Item 1039 (Dee, 16 Dec): the stop messages for settings Windows or a shared OpenClaw agent can't take, and the
  // warning for an OpenClaw with no AI account on Windows.
  windows_copies_refused: () =>
    "Your connector settings ask for a separate copy of the agent for each friend (isolation = \"per_requester\"). Windows can't do that yet, so the connector doesn't start.",
  shared_openclaw_model: () =>
    "Your connector settings name a model for friends ([runtime.model]). A shared OpenClaw agent always uses your own OpenClaw model, so the connector doesn't start.",
  openclaw_no_account: () =>
    "Batonly can't find an AI account in your OpenClaw settings. If your friend's cards don't get done, OpenClaw may need one: on Windows, Batonly can't give your friend a model of its own.",
  copies_not_taken_in: () =>
    "Sharing started before OpenClaw was ready, so the copies of your agent for your friends aren't in use. Your friends can't pass cards until they are.",
  openclaw_settings_refused: (p) => {
    if (p.codex_installed === "true") return CODEX_INSTALLED_LINE;
    const mixed = mixedSettingsText(p);
    if (mixed !== null) return mixed;
    const removable = removableSettings(p);
    if (removable.length === 1) return ONE_SETTING_CAUSE;
    if (removable.length > 1) return SOME_SETTINGS_CAUSE;
    const plugins = (typeof p.plugins === "string" ? p.plugins : "")
      .split(",")
      .map((x) => x.trim())
      .filter((x) => /^[A-Za-z0-9-]{1,40}$/.test(x));
    const others = Number(p.others) > 0 ? Number(p.others) : 0;
    return `OpenClaw has settings that apply to every agent on it, the shared one too, and Batonly won't share an agent next to them: ${settingsNamed(plugins, others)}. Batonly hasn't changed anything. Remove them in OpenClaw, or share from a separate OpenClaw, then check again.`;
  },
  // C104 (#1847), Dee, 17 Dec: the cause, then the next step. No peer is named. The peers' next step has no
  // "remove them in OpenClaw's settings" sentence: nothing shows an OpenClaw settings screen for removing them.
  openclaw_foreign_peers: () =>
    "Your OpenClaw is set up to talk to other agents that Batonly didn't add, perhaps from an earlier setup. Batonly leaves them alone, so sharing can't start while they are there. Tell us with “Send feedback” in Settings.",
  // C105 (#1851), Dee, 17 Dec: a refusal of the shared OpenClaw agent itself (the doctor's Lockdown line), by `part`.
  // No setting, agent or folder is named: none of them means anything to an owner. An unknown part has no words.
  openclaw_shared_agent_refused: (p) => SHARED_AGENT_REFUSED.get(typeof p.part === "string" ? p.part : "") ?? FALLBACK,
  connector_runtime_missing: () =>
    "Batonly's own sharing settings on this computer are missing a part, so sharing can't start. Tell us with “Send feedback” in Settings.",
  // C104 (#1847), Dee, 17 Dec: OpenClaw's auth. Changing the gateway's sign-in needs a terminal or a file edit (openclaw
  // config set, or the file; no OpenClaw settings screen for it is shown anywhere), so its next step is only the
  // feedback sentence (Dee's own rule for that case). No setting name, mode value or path.
  openclaw_gateway_auth_mode: () =>
    "Your OpenClaw is set to check who connects to it in a way Batonly can't share on. Batonly shares only when OpenClaw uses its usual sign-in key. Tell us with “Send feedback” in Settings.",
  openclaw_auth_profiles: () =>
    "Your OpenClaw's AI account is set up in a way Batonly can't share yet. Tell us with “Send feedback” in Settings.",
  model_key_file_outside_data_folder: () =>
    "Your shared agent's model key is in a file outside Batonly's own folder, and Windows doesn't check who else can read it there. Move the key file into Batonly's folder, which only you can read.",
};

/**
 * C94 (#1802): what the owner does while the copies for friends wait for OpenClaw, as `connector doctor` says it
 * (`copies_waiting_fix` in `daemon/doctor.rs`: Dee, 16 Dec, with the steady interval, 2 minutes).
 */
export const COPIES_WAITING_FIX =
  "Batonly tries again by itself every 2 minutes. Run batonly connector service restart. Or, in the app, turn sharing off and then on again.";

/** A check line with no words of its own (#1451): says that, never "ask for help" alone; the box offers "Copy details". */
export const CHECK_FALLBACK = "Something about sharing needs a look, and Batonly can't tell what.";
const FALLBACK = CHECK_FALLBACK;

/** C105: what each next step says (Dee, 17 Dec). Off and on writes the shared agent's entry, the deny lists and the
 *  switches again, creates the shared folder and clears dreaming's files in it. */
const SETS_UP_AGAIN =
  "Turn sharing off and on again so Batonly sets this agent up again. If it still happens, tell us with “Send feedback” in Settings.";
const SEND_FEEDBACK = "Tell us with “Send feedback” in Settings.";

/** C105 (#1851): `openclaw_shared_agent_refused`'s words by its `part` param (Dee, 17 Dec). The parts that end "so
 *  sharing is paused" are judged as the start leaves them while no connector runs, so they are shown while sharing runs;
 *  `folder`, `folder_link` and `gateway` are shown before a start too. */
const SHARED_AGENT_REFUSED: ReadonlyMap<string, string> = new Map([
  ["entry", `OpenClaw has a setting on the agent Batonly shares that Batonly didn't put there, so sharing is paused. ${SETS_UP_AGAIN}`],
  [
    "lookup",
    "Your own agents in OpenClaw could use the web lookup Batonly sets up for your friends, so sharing is paused. Turn sharing off and on again so Batonly puts its settings back. If it still happens, tell us with “Send feedback” in Settings.",
  ],
  [
    "switch",
    "A setting that Batonly turns off in OpenClaw while you share was turned back on, so sharing is paused until it's off again. Turn sharing off and on again so Batonly turns it off again. If it still happens, tell us with “Send feedback” in Settings.",
  ],
  [
    "gateway",
    `OpenClaw has a setting outside the agent Batonly shares that Batonly won't share next to, so Batonly can't share your agent while it's set this way. ${SEND_FEEDBACK}`,
  ],
  [
    "folder",
    `One of your own agents in OpenClaw uses the same folder on this computer as the agent Batonly shares, so sharing can't start. ${SEND_FEEDBACK}`,
  ],
  [
    "folder_link",
    `The folder Batonly keeps for the agent it shares is reached through a link to another place on this computer, so Batonly can't share your agent from it. ${SEND_FEEDBACK}`,
  ],
  [
    "folder_spelling",
    `OpenClaw's settings name the folder of the agent Batonly shares differently from how Batonly wrote it, so sharing is paused. ${SETS_UP_AGAIN}`,
  ],
  [
    "dreaming_files",
    "The folder Batonly keeps for the agent it shares has files OpenClaw wrote there, so sharing is paused. Turn sharing off and on again. Batonly clears these files when sharing starts. If it still happens, tell us with “Send feedback” in Settings.",
  ],
  [
    "folder_missing",
    "The folder Batonly keeps for the agent it shares is gone, so sharing is paused. Turn sharing off and on again. If it still happens, tell us with “Send feedback” in Settings.",
  ],
]);

/** The sentence for one check line; an unknown code gets a plain fallback. */
export function checkWords(code: string, params: CheckParams = {}, extras: CheckExtras = {}): string {
  return (WORDS[code] ?? (() => FALLBACK))(params ?? {}, extras);
}

/** Codes with a sentence, for the test that compares them with the protocol doc. */
export const CHECK_CODES: readonly string[] = Object.keys(WORDS);
