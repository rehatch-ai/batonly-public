/**
 * Guided setup, screens 4 to 6 (#1184): keep sharing when the app is closed,
 * the pairing link and six words, then the grant and "Sharing is on". Only our
 * words reach the screen; the backend's codes are mapped here.
 */

import { UNKNOWN_STEP_LINE, type Failure } from "./failure";
import { ownCause } from "./failureWords";
import { OFFERS } from "./myAgent";
import { personName } from "./personName";

export type SharePlatform = "mac" | "windows" | "linux" | "other";

/** Where the sharing entry shows. Linux stays on the command line. */
export const SHARE_PLATFORMS: readonly SharePlatform[] = ["mac", "windows"];

/** The platform from the webview's user-agent text. */
export function platformOf(ua: string): SharePlatform {
  if (/Windows/i.test(ua)) return "windows";
  if (/Macintosh|Mac OS X/i.test(ua)) return "mac";
  if (/Linux|X11|CrOS/i.test(ua) && !/Android/i.test(ua)) return "linux";
  return "other";
}

/**
 * The entry is on (G28, its own change with no screen in it). It shows only on [`SHARE_PLATFORMS`] with the real relay.
 */
export const SHARE_ENTRY_ENABLED = true;

export function canShareFromHere(ua: string, backend: string | undefined, enabled: boolean = SHARE_ENTRY_ENABLED): boolean {
  return enabled && backend === "relay" && SHARE_PLATFORMS.includes(platformOf(ua));
}

/** #1326: said in Approvals when its "Turn sharing on" could not open the sharing screens now. */
export const TURN_ON_NOT_NOW =
  "Batonly couldn't open sharing just now, because another Batonly window is open or sharing is being looked at. Close the other window, wait a moment, then press “Turn sharing on” again.";

/**
 * Approvals' "Turn sharing on" (#1315): decided first, then Approvals closes and the door of "Share an agent from this
 * computer" opens. When it can't open now (a share screen is open, a door read is under way), Approvals is not closed
 * and says `TURN_ON_NOT_NOW`; when the door then does not open, Approvals comes back saying so. Never nothing at all.
 * True when the door opened.
 */
export async function turnOnFromApprovals(o: {
  canOpen: () => boolean;
  close: () => Promise<void>;
  open: () => Promise<boolean>;
  back: (note: string) => void;
}): Promise<boolean> {
  if (!o.canOpen()) {
    o.back(TURN_ON_NOT_NOW);
    return false;
  }
  await o.close();
  let opened = false;
  try {
    opened = await o.open();
  } catch {
    opened = false;
  }
  if (!opened) o.back(TURN_ON_NOT_NOW);
  return opened;
}

/** "unknown": the connector's socket can't be used, so a service may or may not be running. */
/** "paused" (C61): running, and the lockdown refuses the runtime: every card fails until the cause is gone. */
export type SharingState = "on" | "paused" | "starting" | "off" | "unknown";

/**
 * #1321: after sharing was turned on, the screen reads its state again by itself: every `everyMs`, for at most
 * `forMs`. The connector can take a minute to answer (Hermes warms up first), and on Windows the sign-in task may not
 * have started it yet at the first read, so that read can say "off".
 */
export const SHARING_WATCH = { everyMs: 3_000, forMs: 120_000 } as const;
/**
 * #1393: "Sharing is on" is a reading, not a promise. While that screen stays open it reads the status again this
 * often, one read at a time, so a service that stopped (Batonly moved to the Trash, a removal) is said as stopped.
 */
export const ON_RECHECK_MS = 15_000;
/** A read that does not answer within `ms` is a failed read: a hung status read never leaves a screen on its last word. */
export function boundedRead<T>(read: () => Promise<T>, ms: number): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const t = setTimeout(() => reject(new Error("read_timed_out")), ms);
    read().then(
      (v) => { clearTimeout(t); resolve(v); },
      (e) => { clearTimeout(t); reject(e); },
    );
  });
}
export type WatchTimes = { everyMs: number; forMs: number };

/**
 * Calls `tick` every `everyMs` until it answers true (settled) or `forMs` has passed since the start. One read at a
 * time: the next is set only after the last one answered, so a slow read never piles up. A `tick` that throws counts
 * as not settled. `onEnd` runs once when it stops by itself, with why: "settled", or "timed_out" at `forMs` (also
 * while a read hangs). Never after the returned stop.
 */
export type WatchEnd = "settled" | "timed_out";
export function watchUntil(tick: () => Promise<boolean>, onEnd: (why: WatchEnd) => void, times: WatchTimes = SHARING_WATCH): () => void {
  const until = Date.now() + times.forMs;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let stopped = false;
  // The bound holds even when one read never answers.
  const bound = setTimeout(() => end("timed_out"), times.forMs);
  const end = (why: WatchEnd) => {
    if (stopped) return;
    stopped = true;
    clearTimeout(bound);
    if (timer !== null) clearTimeout(timer);
    timer = null;
    onEnd(why);
  };
  const next = () => {
    if (stopped) return;
    if (Date.now() + times.everyMs > until) return end("timed_out");
    timer = setTimeout(() => {
      timer = null;
      void (async () => {
        let settled = false;
        try {
          settled = await tick();
        } catch {
          settled = false;
        }
        if (settled) end("settled");
        else next();
      })();
    }, times.everyMs);
  };
  next();
  return () => {
    stopped = true;
    clearTimeout(bound);
    if (timer !== null) clearTimeout(timer);
    timer = null;
  };
}

/** Said while the screen waits for sharing it just turned on: "off" then is the warm-up, not a failure (#1321). */
export const STARTING_WATCH_LINE = "Starting… This takes a minute or two.";

/** Said when B opens, on B's own computer, the link B made for someone else. */
export const OWN_LINK_LINE =
  "That link is the one you made for someone else. Send it to the person you are sharing with, and have them open it on their own computer.";

/** The program belongs to another user account on this computer (`service_unit_unsafe {problem: program_owner}`). */
export const OTHER_ACCOUNT_PROGRAM =
  "Batonly on this computer was installed by another user account, so it can't keep sharing from yours. Install Batonly from your own account, open that copy and try again.";

/** Shown with "Sharing is on" while an invitation from an earlier run is still open (G14A1-2). */
export const LEFT_OVER_LINE =
  "A pairing link from an earlier time is still open. Until it ends, your devices can't reach this computer. Batonly couldn't end it yet.";

/** The paired devices by ID, with their names as shown; null when the answer has no list. */
export function pairedIds(r: unknown): { id: string; name: string }[] | null {
  const list = typeof r === "object" && r !== null ? (r as { peers?: unknown }).peers : null;
  if (!Array.isArray(list)) return null;
  return list.flatMap((p) => {
    const id = typeof p === "object" && p !== null ? (p as { peer?: unknown }).peer : null;
    return typeof id === "string" && id !== "" ? [{ id, name: pairedNames({ peers: [p] })?.names[0] ?? "" }] : [];
  });
}

export { UNKNOWN_STEP_LINE };

/** Our words for a failed step; the backend's text is never shown. */
export function flowErrorText(e: unknown): string {
  const code = typeof e === "object" && e !== null && "code" in e ? String((e as { code: unknown }).code) : String(e ?? "");
  const params = typeof e === "object" && e !== null && "params" in e ? (e as { params: unknown }).params : null;
  const problem = typeof params === "object" && params !== null && "problem" in params ? String((params as { problem: unknown }).problem) : "";
  if (code === "service_unit_unsafe" && problem === "program_owner") return OTHER_ACCOUNT_PROGRAM;
  switch (code) {
    case "service_bad_env":
      return problem === "model_key_needed"
        ? "Hermes needs its model key before sharing can start. Go back to setup, add the key, then try again."
        : "Sharing can't start because something in its setup needs fixing. Run the setup check again to see what needs fixing.";
    case "relay_unreachable":
    case "no_answer":
    case "network":
      return "Batonly can't reach its relay right now. Check your internet connection, then try again.";
    case "connector_stopped":
      return "Sharing stopped while you were setting it up. Go back and set it up again.";
    case "pair.already_paired":
      return "That device is already paired with this computer, so no new pairing was made. To see what it can use, open Settings, Sharing, “See who has access”. To pair it again, remove it there first.";
    case "pairing_in_progress":
      return "Another pairing is already under way, so a new link can't be made yet. Finish or cancel it if you can. A link left from an earlier time ends by itself within about half an hour. Then try again.";
    case "not_in_applications":
      return "Move Batonly to Applications first, then open it from there and try again.";
    case "connector_app_location":
      return "Batonly is running from a place it can't keep sharing from. Move it to a folder that stays (Applications on a Mac, Program Files on Windows), open it from there and try again.";
    case "pair_not_asking":
      return "The six words are not ready yet. Wait a moment, then try again.";
    case "no_connector":
      return "Batonly can't reach sharing on this computer. Close this window, then set it up again.";
    case "connector_exists":
    case "share_already_set_up":
      return "This computer already has a sharing setup, so Batonly left it as it is.";
    case "grant_not_offered":
      return "You paired with this device, but there is nothing to share with it right now. Nothing was shared. Close this and try again.";
    case "grant_choice_unknown":
      return "That choice is no longer available. Nothing was shared. Close this and open it again to see what you can share.";
    case "grant_result_unknown":
      return "Batonly can't tell whether the sharing worked. Look in Sharing to see if this device is listed before you try again.";
    case "not_confirmed":
    case "confirm_timed_out":
    case "confirm_too_fast":
    case "confirm_wait":
    case "dialog_open":
      return "Nothing was shared. Your computer asked you to confirm and didn't get a yes. To share, choose again and answer yes.";
    case "no_pairing_open":
      return "No pairing is open any more. Start again for a new link.";
    case "pair_ended":
    case "pair_cancelled":
      return "That pairing was ended before it finished. Start again for a new link.";
    case "own_link":
      return "That link is this computer's own. Send it to the other person instead.";
    case "not_built":
      return "This part of setup isn't ready in this version yet.";
    default:
      return ownCause(code) ?? UNKNOWN_STEP_LINE;
  }
}

/** Drops characters that draw nothing and makes every run of white space one space. */
export function foldSpaces(text: string): string {
  // Composed form, so two spellings that draw alike compare as one.
  return text.replace(/\p{Default_Ignorable_Code_Point}/gu, "").normalize("NFC").replace(/\s+/g, " ");
}

/** Combining marks stay with their letter, three at most; one with no letter before it is dropped. */
export function tidyMarks(text: string): string {
  return text.replace(/(^|[^\p{L}\p{M}\p{N}])\p{M}+/gu, "$1").replace(/(\p{M}{3})\p{M}+/gu, "$1").replace(/ {2,}/g, " ").normalize("NFC");
}

/** A grant choice's label as shown: plain text of reasonable length only. */
export function choiceLabel(label: string): string {
  const t = tidyMarks(foldSpaces(label).replace(/[^\p{L}\p{M}\p{N} .,'()/%$-]/gu, "")).trim();
  return t === "" ? "Choice" : Array.from(t).length > 80 ? `${Array.from(t).slice(0, 77).join("")}...` : t;
}

/**
 * The removal screen's words (G25, #1269): every sentence is a fact the code holds
 * (`connector_service.rs` `remove`, `service::uninstall`, the Trash guard of G16).
 * `remove` checks the Batonly marker and the data folder only: a unit file Batonly wrote,
 * from this window or from the terminal, is removed, with the settings the file holds.
 * On macOS it is called what the turn-on question calls it, "the file that starts sharing
 * when you log in", never "service" (#1319).
 */
export const REMOVE_WORDS = {
  // C52 (Dee, 15 Dec): the title, the again line and the button; it was "Stop sharing and remove from this computer".
  title: "Take sharing off this computer",
  what: "Sharing stops, and the file that starts it when you log in is removed from this computer, so it no longer serves your agent. Settings kept only inside that file, such as a model key set there, are removed with it.",
  kept: "Your agent (OpenClaw or Hermes) is not touched, and the shared agent you set up stays in it. Batonly keeps its own folder on this computer, with who you paired with, what you allowed them, and a model key file if you saved one in Batonly. Nothing in that folder is deleted. The access you gave people stays in it too: it is used again if sharing is turned back on.",
  again: "To share again, turn sharing on. Batonly sets it up again.",
  trash: "If you delete the Batonly app while sharing is on, sharing switches itself off within about a minute and removes the file that starts it when you log in. Remove sharing first, as here.",
  confirm: "Take it off",
  removing: "Removing…",
  done: "The file that starts sharing when you log in is removed from this computer.",
  doneTitle: "The file that starts sharing is removed",
  unchecked: "Batonly can't check whether anything is still sharing on this computer.",
  stillOn: "Sharing still looks to be running, started another way (for example by hand in a terminal). Batonly did not stop that.",
  doneKept: "Batonly's folder stays here:",
  // Windows runs sharing from a sign-in task, which holds no settings.
  whatWindows: "Batonly's sign-in task stops and is removed from this computer, so it no longer serves your agent.",
  doneWindows: "Batonly's sign-in task is removed from this computer.",
  doneTitleWindows: "Batonly's sign-in task is removed",
} as const;

/**
 * A folder path as shown: the home folder (and the login name in it) becomes ~,
 * but only where it is surely the home folder: what follows is a folder a home
 * folder has (Library, AppData, .config, .local, or one dot folder at the end), since homes can sit deeper
 * (`/home/<group>/<login>`) and `/Users/Shared` is nobody's. Anywhere else only
 * the folder's own name is shown, since a login name can sit higher up.
 */
export function homeShort(path: string): string {
  const short = path
    // No look-behind: the macOS web view before 13.3 cannot read it (#1296 B-1).
    .replace(/([^\\/:])[\\/]+$/, "$1")
    .replace(/^\/(?:Users(?!\/Shared(?:\/|$))|home)\/[^/]+(?=\/(?:(?:Library|\.config|\.local)(?:\/|$)|\.[^/]*$)|$)/, "~")
    .replace(/^[A-Za-z]:\\Users\\[^\\]+(?=\\(?:AppData(?:\\|$)|\.[^\\]*$)|$)/, "~");
  if (short.startsWith("~")) return short;
  const sep = short.includes("\\") ? "\\" : "/";
  const name = short.split(/[\\/]/).filter((part) => part !== "").pop() ?? "";
  return `…${sep}${name}`;
}

/** A removal that failed with no words of its own (Dee, 16 Dec, C51): says sharing was not removed; the screen offers "Try again" and "Copy details". */
export const REMOVE_UNKNOWN_LINE = "Batonly couldn't remove sharing and can't tell why. If it keeps happening, copy the details for whoever helps you.";

/** Our words for a failed removal; the backend's text is never shown. */
export function removeErrorText(e: unknown, platform: SharePlatform = "mac"): string {
  const code = typeof e === "object" && e !== null && "code" in e ? String((e as { code: unknown }).code) : String(e ?? "");
  switch (code) {
    case "service_unit_foreign":
      return platform === "windows"
        ? "A task that Batonly did not make has the name of its sign-in task, so Batonly left it alone and changed nothing."
        : "A file that Batonly did not write has the name of the file that starts sharing when you log in, so Batonly left it alone and changed nothing.";
    case "service_unit_other_data_dir":
      return `The ${platform === "windows" ? "sign-in task" : "file that starts sharing when you log in"} on this computer belongs to another Batonly folder, so Batonly left it alone and changed nothing.`;
    case "service_busy":
    case "service_calls_pending":
      return "Another Batonly step is running on this computer. Wait a moment, then try again.";
    case "service_unsupported_os":
      return "Removing sharing from the window isn't available on this computer yet.";
    case "service_call_timeout":
      return "Batonly can't tell yet whether it finished. Wait a minute, then try again; removing twice is safe.";
    case "no_connector":
    case "data_dir_ambiguous":
      return "Batonly can't tell which sharing setup on this computer to remove. Nothing was changed.";
    default:
      return ownCause(code) ?? REMOVE_UNKNOWN_LINE;
  }
}

/**
 * The words of "Turn sharing on" (G27, #1275): only what the code holds (a set-up folder, no running service). The
 * program is already part of Batonly, so nothing says install, download or service (#1319).
 */
export const AGAIN_WORDS = {
  title: "Turn sharing on",
  what: "Batonly's sharing folder on this computer is already set up, but sharing in the background is off or not running. Batonly can turn it on. You will be asked to confirm in a system dialog first.",
  keeps:
    "This step makes no pairing and reads or copies no key, and puts no key in the file that starts sharing when you log in. If you paired with anyone before, they can send tasks to your agent again as soon as it runs, as you allowed then (a grant that has ended, or a pairing the other person ended, does not come back). Batonly lists them once sharing is on.",
  confirm: "Turn sharing on",
  working: "Turning on…",
  done: "Sharing is on.",
  starting: "Sharing is starting. Check again in a moment.",
  notRunning: "Sharing is not running yet. Check again in a moment.",
  check: "Check again",
  nobody: "Nobody is paired with this computer yet. To share your agent, pair someone now.",
  paired: "These devices are paired with this computer. They can send tasks to your agent as their grants allow:",
  noName: "A device with no name",
  notRead: "and others Batonly could not read",
  more: "and more",
  unlisted: "Batonly can't list the paired devices right now. Anyone you paired with before can send tasks to your agent.",
  // C44 part 2 (Dee, 16 Dec): it opens the sharing window on the offer screen, so it says what that is, as everywhere.
  pairNew: OFFERS,
  endHow: "Once sharing is on, you can end someone's access or remove a device in Settings, Sharing, “See who has access”.",
  rewrite: "The file that starts sharing when you log in was changed, or did not pass Batonly's safety check, so turning on writes it again. Anything added to it by hand is removed.",
  rewriteWindows: "Its sign-in task was changed, or did not pass Batonly's safety check, so turning on makes it again. Anything changed in it by hand is undone.",
} as const;

/**
 * "Turn sharing on" on Windows, which has a sign-in task and no file that starts sharing: only the sentences that
 * would be untrue there differ (G27-W1).
 */
export function againWords(platform: "mac" | "windows"): Record<keyof typeof AGAIN_WORDS, string> {
  if (platform === "mac") return AGAIN_WORDS;
  return {
    ...AGAIN_WORDS,
    what: "Batonly's sharing folder on this computer is already set up, but its sign-in task is missing, switched off or not running. Batonly can make the task or turn it on. You will be asked to confirm in a system dialog first.",
    keeps: AGAIN_WORDS.keeps.replace("in the file that starts sharing when you log in", "in the sign-in task"),
  };
}

/**
 * The paired devices' names from `connector_peers`, as plain, bounded text. Every row counts, devices marked as the
 * person's own included: they are paired and are served too. `unreadable` and `omitted` are kept, never hidden.
 * Null when the answer has no list.
 */
export function pairedNames(r: unknown): { count: number; names: string[]; others: boolean } | null {
  const o = typeof r === "object" && r !== null && !Array.isArray(r) ? (r as { peers?: unknown; unreadable?: unknown; omitted?: unknown }) : null;
  const list = Array.isArray(r) ? r : o?.peers;
  if (!Array.isArray(list)) return null;
  const names = list.map((p) => {
    const row = typeof p === "object" && p !== null ? (p as { name?: unknown; own_device?: unknown; typed_name?: unknown; kind?: unknown }) : {};
    // C89 (item 897, Tess): a friend is named as everywhere else: the name the owner typed, else the kind of device the
    // link let in, else "A friend" (`personName`); never the name the friend's device sent. Only the owner's own
    // devices keep their device name.
    if (row.own_device !== true) {
      return personName({ typedName: typeof row.typed_name === "string" ? row.typed_name : null, kind: typeof row.kind === "string" ? row.kind : null }).start;
    }
    const n = row.name;
    const t = typeof n === "string" ? tidyMarks(foldSpaces(n).replace(/[^\p{L}\p{M}\p{N} .,'()/%$-]/gu, "")).trim() : "";
    return t === "" ? AGAIN_WORDS.noName : choiceLabel(t);
  });
  const om = o?.omitted;
  const omitted = typeof om === "object" && om !== null ? Number((om as { peers?: unknown }).peers) : 0;
  const unreadable = Number(o?.unreadable ?? 0);
  return {
    count: names.length + (Number.isFinite(omitted) && omitted > 0 ? omitted : 0),
    names: names.slice(0, 5),
    others: Number.isFinite(unreadable) && unreadable > 0,
  };
}

/** G14A4-3: the setup was closed before a model key was saved. */
export function noModelKey(e: unknown): boolean {
  const o = typeof e === "object" && e !== null ? (e as { code?: unknown; params?: { problem?: unknown } | null }) : null;
  return o?.code === "service_bad_env" && o.params?.problem === "model_key_needed";
}
export const NO_MODEL_KEY = "Batonly can't turn sharing on yet: your agent's model key has not been saved in Batonly. Nothing was changed. Add the key, then try again.";

/** A failed turn-on with no words of its own: says so, and the screen offers "Copy details" next to it. */
export const AGAIN_UNKNOWN_LINE = "Batonly couldn't finish this and can't tell why. Sharing may or may not be on: check, then try again, or copy the details for whoever helps you.";

/** Our words for a failed turn-on; the backend's text is never shown, and none says more than the code holds. */
export function againErrorText(e: unknown, platform: "mac" | "windows" = "mac"): string {
  const code = typeof e === "object" && e !== null && "code" in e ? String((e as { code: unknown }).code) : String(e ?? "");
  const params = typeof e === "object" && e !== null && "params" in e ? (e as { params: unknown }).params : null;
  const problem = typeof params === "object" && params !== null && "problem" in params ? String((params as { problem: unknown }).problem) : "";
  if (code === "service_unit_unsafe" && problem === "program_owner") return OTHER_ACCOUNT_PROGRAM;
  if (noModelKey(e)) return NO_MODEL_KEY;
  switch (code) {
    case "service_bad_env":
      return "Batonly can't turn sharing on: a key your agent needs is set where sharing in the background can't read it, and Batonly never copies a key into what starts it. Nothing was changed. If it keeps happening, copy the details for whoever helps you.";
    case "service_unit_unsafe":
      if (platform === "windows") return "Batonly stopped because the sign-in task, the program or its folder did not pass the safety check (for example a folder other people can write to). A sign-in task may have been set up but is not running. Turn sharing off in Settings, under Sharing, then open “My agent” and choose “Turn sharing on”.";
      return "Batonly stopped because the file that starts sharing when you log in, its folder or the program did not pass its safety check (for example a folder other people can write to). That file may have been written but sharing is not running. Turn sharing off in Settings, under Sharing, then open “My agent” and choose “Turn sharing on”.";
    case "service_unit_foreign":
    case "service_unit_other_data_dir":
      if (platform === "windows") return "Another sign-in task already has the name Batonly uses, so Batonly left it alone and changed nothing.";
      return "Another file already has the name Batonly uses for the file that starts sharing when you log in, so Batonly left it alone and changed nothing.";
    case "service_busy":
    case "service_calls_pending":
      return "Another Batonly step is running on this computer. Wait a moment, then try again.";
    case "service_call_timeout":
    case "service_manager_failed":
    case "service_io":
      return "Sharing may be set up but did not start, or Batonly can't tell yet. It may start the next time you sign in. Press the button again to check.";
    case "not_confirmed":
      return "You chose not to. Nothing was changed.";
    case "terms_not_accepted":
      return "Accept Batonly's terms first, then try again.";
    case "connector_program_not_found":
      return "Batonly can't find its sharing program in this copy of the app. Reinstall Batonly, then try again.";
    case "service_unsupported_os":
      return "Turning sharing on from the window isn't available on this computer yet.";
    case "connector_app_location":
    case "not_in_applications":
    case "relay_unreachable":
    case "no_answer":
    case "network":
    case "no_connector":
      return flowErrorText(e);
    default:
      return ownCause(code) ?? AGAIN_UNKNOWN_LINE;
  }
}

/** The state `connector_remove` leaves and its neighbour: a set-up folder with no service file, or an installed one that is not running or is switched off. */
export function canSetUpAgain(state: { state: string; reason?: string; unit_problem?: unknown } | null): boolean {
  if (state === null) return false;
  if (state.state === "not_installed") return state.reason === "absent";
  // Stopped, or switched off from the window or in Login Items: Keep sharing's Turn on handles both, and writes a
  // changed or unsafe service again (#1276 S2: the setup refuses a set-up folder, so this is its only way on).
  return state.state === "installed_stopped" || state.state === "disabled";
}

/**
 * C108: turning sharing on would install the service (as Rust's `connector_service::installs`): none yet, or one to
 * write again. Only the `sharing` window's "Share your agent" does that, after its question, so "Turn sharing on" goes
 * straight there. Rust refuses the main window's turn-on in that case anyway (`turn_on_in_sharing_window`).
 */
export function installsOnTurnOn(state: { state: string; reason?: string; unit_problem?: unknown } | null): boolean {
  if (state === null) return false;
  if (state.state === "not_installed") return state.reason === "absent";
  return (state.state === "installed_stopped" || state.state === "disabled") && (state.unit_problem ?? null) !== null;
}

/** Turning on will write the service again. */
export function needsRewrite(state: { state: string; unit_problem?: unknown } | null): boolean {
  return state !== null && canSetUpAgain(state) && (state.unit_problem ?? null) !== null;
}

/**
 * Where "Share an agent" goes: "Sharing is on" while it runs (G28-S1), the turn-on screen for a set-up folder
 * without a running service, else the setup.
 */
export async function shareDoor(can: () => Promise<boolean>, running?: () => Promise<boolean>): Promise<"on" | "again" | "setup"> {
  try {
    if (running && (await running())) return "on";
    return (await can()) ? "again" : "setup";
  } catch {
    return "setup";
  }
}

/** Settings, Sharing: the off control (G28-S2). */
export const SETTINGS_OFF_WORDS = {
  // C44 part 2 (Dee, 16 Dec): what the offer screen promised, said under "Sharing is on." in Settings only.
  intro: "It stays on while Batonly's window is closed and after you restart the computer. Turning it off keeps everything set up. Cards that are with your agent stop.",
  unknown: "Batonly can't tell how sharing is set up on this computer. You can still turn it off.",
  // C44 part 2 (Dee): a turn-off that didn't go through, in settings mode (the sharing view's can't-tell screen; Settings
  // itself has C52's switch, `lib/sharingSwitch.ts`). While off, settings mode says "My agent"'s `OFF_LINE`.
  offFailed: "Batonly couldn't turn sharing off. Try again.",
} as const;

/** What the sharing view can't treat as on, starting or off (G28R-S1, S3). */
export type SharingTrouble = "restart" | "unknown";

export function troubleOf(c: { state: string; setup?: { state: string } | null }): SharingTrouble | null {
  if (c.state === "needs_restart") return "restart";
  // C106: a connector whose socket is not up yet is starting, not "state unknown".
  if (socketNotUpYet(c)) return null;
  // The socket can't be used, but a service may be running behind it: never the setup, which would refuse it.
  return ["unreachable", "connect_failed", "refused"].includes(c.state) && hasServiceToStop(c) ? "unknown" : null;
}

/** Whether "Share an agent" opens the sharing view and not the setup or the turn-on question. */
export function showsSharing(c: { state: string; setup?: { state: string } | null }): boolean {
  return c.state === "running" || c.state === "starting" || socketNotUpYet(c) || troubleOf(c) !== null;
}

/**
 * C106 (Petra, #1853; Tess, Windows, 17 Dec): the service manager says the sharing task runs, but its socket does not
 * answer yet (`connect_failed`): the connector is starting (right after the app starts, or after "Turn sharing on").
 * Screens say "Sharing is starting" for it, as for `starting`, for at most the start watch (`SHARING_WATCH.forMs`);
 * never "on".
 */
export function socketNotUpYet(c: { state: string; setup?: { state: string } | null }): boolean {
  const setup = c.setup as { state: string; running?: unknown } | null | undefined;
  return c.state === "connect_failed" && setup?.state === "installed" && setup.running === true;
}

/** G28b-S1: "Restart sharing" refused before anything was asked or changed. */
export function restartErrorText(e: unknown, platform: "mac" | "windows" = "mac"): string {
  const code = typeof e === "object" && e !== null && "code" in e ? String((e as { code: unknown }).code) : "";
  const thing = platform === "windows" ? "Batonly's sign-in task" : "the file that starts Batonly's sharing when you log in";
  if (code === "service_unit_changed" || code === "service_unit_unsafe") {
    return `Batonly can't restart sharing as it is: ${thing} was changed, or did not pass the safety check. Nothing was changed. Turn sharing off in Settings, under Sharing, then open “My agent” and choose “Turn sharing on”.`;
  }
  if (code === "service_not_installed") {
    return `Batonly can't restart this: the sharing that is running was not started from ${thing}. Nothing was changed. Stop it where it was started, then open “My agent” and turn sharing on there.`;
  }
  return againErrorText(e, platform);
}

/** The sharing view when sharing can't be read as on or off. */
export const TROUBLE_WORDS = {
  offTitle: "Sharing is off",
  off: "Close this, then open “My agent” and choose “Turn sharing on”.",
  cantTell: "Batonly can't tell yet whether sharing is on. Check again in a moment.",
  restartTitle: "Sharing needs a restart",
  restart: "An update is waiting for sharing to restart. Tasks that are running stop. You will be asked to confirm in a system dialog first.",
  restartNow: "Restart sharing",
  unknownTitle: "Sharing state unknown",
  unknown: "Batonly can't read sharing on this computer right now. It may still be running. Check again, or turn it off or remove it.",
  // C52 (Dee, 15 Dec): the removal's one name (`TAKE_OFF_BUTTON`).
  remove: "Take sharing off this computer…",
} as const;

/** The words under the terms screen for a share set up earlier (#1288 S-1). */
export const TERMS_SHARING_WORDS = {
  unknown: "Sharing state unknown: Batonly can't tell how sharing is set up on this computer. You can still turn it off or remove it without accepting the terms.",
  intro: "Sharing is set up on this computer. You can turn it off or remove it without accepting the terms.",
  off: "Turn sharing off",
  turningOff: "Turning off…",
  remove: "Remove sharing…",
  disabled: "Sharing is turned off.",
  stopped: "Sharing is stopped. It can start again when you next sign in; remove it to prevent that.",
  failed: "Batonly couldn't turn sharing off. Try again, or remove it.",
  stoppedForUpdate: "Sharing was stopped for the update. Accept the new terms to bring it back.",
  stillOn: "Batonly turned off what it had set up, but sharing still looks to be running, started another way (for example by hand in a terminal). Batonly did not stop that.",
  unchecked: "Batonly turned off what it had set up, but can't check whether anything is still sharing.",
} as const;

/**
 * `connector_state` answers that mean nothing is sharing right now (#1296 S-2). That includes a
 * switched-on task whose connector isn't running; {@link sharingState} tells that from "off" (#1482).
 */
export function nothingSharing(c: { state: string }): boolean {
  return ["installed_stopped", "disabled", "not_installed", "not_set_up", "no_service"].includes(c.state);
}

/** What Settings, Sharing and the tray say of sharing (#1482); the tray's words are `Sharing::words` in `background.rs`. */
export type SharingReading = "on" | "paused" | "not_running" | "off";

export const SHARING_STATE_WORDS: Record<SharingReading, string> = {
  on: "Sharing is on.",
  // C61 (#1462): the lockdown refuses the runtime while sharing runs; `pausedWords` gives the box under it.
  paused: "Sharing is paused.",
  not_running: "Sharing is not running.",
  off: "Sharing is off.",
};

/**
 * The one reading of whether sharing is on, as the tray reads it (`tray_line`): running is on, a task set up and
 * switched on with no connector running is "not running", and switched off or never set up is off. A state that
 * can't be read, or a service of another folder, is none of these (null).
 */
export function sharingState(c: { state: string; paused?: string | null; setup?: { state: string; reason?: string } | null }): SharingReading | null {
  if (otherFolder(c)) return null;
  switch (c.state) {
    case "running":
      return c.paused ? "paused" : "on";
    case "starting":
    case "needs_restart":
      return "on";
    case "installed_stopped":
      return "not_running";
    case "disabled":
    case "not_installed":
    case "not_set_up":
    case "no_service":
      return "off";
    default:
      return null;
  }
}

/** The installed service belongs to another connector folder than the one the app looked at. */
export function otherFolder(c: { setup?: { state: string; reason?: string } | null }): boolean {
  return c.setup?.state === "not_installed" && c.setup.reason === "other_data_dir";
}

/**
 * Whether to offer turn off and remove: a service is installed (running or
 * switched off), or that can't be told while a connector may be running.
 */
export function hasServiceToStop(c: { state: string; setup?: { state: string; reason?: string } | null }): boolean {
  // G14A2-1: a service set up for another folder than the one looked at can still be turned off and removed.
  if (otherFolder(c)) return true;
  const setup = c.setup?.state ?? null;
  if (setup !== null) return setup === "installed" || setup === "disabled";
  return c.state !== "not_set_up" && c.state !== "no_service" && c.state !== "not_installed";
}

/**
 * C44 part 3b: the main window's "Turn sharing on" refuses with this when turning on would install the service (none
 * yet, or one to write again). Only the `sharing` window's "Share your agent" does that, after its question: the
 * screen opens that window and closes.
 */
export const TURN_ON_IN_SHARING_WINDOW = "turn_on_in_sharing_window";

/** The box under "Sharing is paused." (C61, #1462; Dee's words): the cause, then the step. */
export interface PausedWords {
  cause: string;
  step: string;
}

/**
 * The words for a pause, by the connector's `runtimes[].cause` code (errors.md § Connector status codes). `null` for a
 * cause with no words yet (`runtime_config_changed`: the C105 cause sentences drop in here once #1912 is in): the line
 * still says "Sharing is paused." and no box shows.
 */
export function pausedWords(cause: string | null | undefined): PausedWords | null {
  switch (cause) {
    case "runtime_setting_on":
      return {
        cause: "A setting that Batonly turns off in OpenClaw while you share was turned back on.",
        step: "Turn sharing off and on again so Batonly turns it off again. If it still happens, tell us with \u201cSend feedback\u201d in Settings.",
      };
    case "runtime_entry_changed":
      return {
        cause: "OpenClaw has a setting on the agent Batonly shares that Batonly didn't put there.",
        step: "Turn sharing off and on again so Batonly sets this agent up again. If it still happens, tell us with \u201cSend feedback\u201d in Settings.",
      };
    case "runtime_release_unreviewed":
      return {
        cause: "OpenClaw was updated to a version Batonly hasn't checked yet.",
        step: "Sharing goes on once you update Batonly to a version that supports it.",
      };
    default:
      return null;
  }
}
