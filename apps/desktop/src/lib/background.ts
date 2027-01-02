// The app in the background: what a notification click or a tray menu line
// opens, and the "keep running" setting. The Rust side (src-tauri/src/
// background.rs) owns the tray, the notifications and the saved setting;
// this is the window's part, kept free of Svelte so it can be tested.

import type { BackgroundNote, BackgroundSettings, OpenTarget, TaskView } from "./types";

/** What the window does for a target. */
export type Opened =
  | { open: "task"; task: TaskView }
  | { open: "approvals" }
  | { open: "hand" }
  | { open: "sharing_settings" }
  | { open: "share_check" }
  | { open: "box_setup" }
  | { open: "nothing" };

/**
 * Resolve `target` against the tasks the window holds. A task the window
 * doesn't know yet (its update is still on the way) is fetched; one that
 * can't be found opens nothing in particular, and the window is in front
 * anyway. So is the window for `inbox`, a notice about several tasks: the
 * list is what it points at.
 */
export async function resolveTarget(
  target: OpenTarget | null,
  tasks: readonly TaskView[],
  fetchTask: (localId: string) => Promise<TaskView>,
): Promise<Opened> {
  if (!target) return { open: "nothing" };
  if (target.kind === "approvals") return { open: "approvals" };
  if (target.kind === "hand") return { open: "hand" };
  if (target.kind === "sharing_settings") return { open: "sharing_settings" };
  if (target.kind === "share_check") return { open: "share_check" };
  if (target.kind === "box_setup") return { open: "box_setup" };
  if (target.kind !== "task" || typeof target.local_id !== "string") return { open: "nothing" };
  const known = tasks.find((t) => t.local_id === target.local_id);
  if (known) return { open: "task", task: known };
  try {
    return { open: "task", task: await fetchTask(target.local_id) };
  } catch {
    return { open: "nothing" };
  }
}

/**
 * What the window does with Settings, Sharing that the sharing icon asked for (#1316), now: it opens a page and
 * nothing more, so it never covers something the person is in the middle of.
 * - `wait` until the window's data is loaded, and while another dialog is open (a question, a pairing, a sheet the
 *   person types in) or a sharing step is on its way; it is tried again when that changes;
 * - `scroll` when Settings is already the one open dialog: its Sharing part comes into view, nothing in it changes;
 * - `open` Settings at Sharing otherwise.
 * A system question of the app holds it back before it reaches the window (Rust: `take_open_target`).
 */
export function sharingSettingsStep(s: {
  loaded: boolean;
  settingsOpen: boolean;
  otherDialogOpen: boolean;
  sharingBusy: boolean;
}): "open" | "scroll" | "wait" {
  if (!s.loaded || s.otherDialogOpen || s.sharingBusy) return "wait";
  return s.settingsOpen ? "scroll" : "open";
}

/**
 * Whether the person is typing in `within`: the focused element is a text field, a text area, a list box or an
 * editable region inside it (#1346). Buttons, check boxes and the like are not typing.
 */
export function isTyping(active: Element | null, within: Element | null): boolean {
  if (!active || !within || !within.contains(active) || active === within) return false;
  if (active instanceof HTMLTextAreaElement || active instanceof HTMLSelectElement) return true;
  if (active instanceof HTMLInputElement) {
    return !["button", "checkbox", "radio", "submit", "reset", "range", "color", "file", "image"].includes(active.type);
  }
  return active instanceof HTMLElement && active.isContentEditable;
}

/** Where the tray icon lives, in words, from the code Rust sends (anything unknown: the Linux word). */
export function placeWords(place: string): string {
  switch (place) {
    case "menu_bar":
      return "menu bar";
    case "notification_area":
      return "notification area";
    default:
      return "system tray";
  }
}

/**
 * What the window says about the tray, if anything: closing was held back
 * while the desktop is asked whether it shows the icon, or the icon's
 * place went away and the window came back. `ready` (and anything
 * unknown) says nothing, and takes an earlier note back.
 */
export function backgroundNoteText(note: BackgroundNote | null): string | null {
  const quits = "Closing the window now quits Batonly, and results and questions stop arriving. Minimize it to keep them coming.";
  switch (note?.kind) {
    case "checking":
      return `Batonly is checking whether this desktop shows its ${placeWords(note.place)} icon, so the window stayed open. Close it again in a few seconds: it will hide if the icon is there, and quit if it isn't.`;
    case "none":
      return `This desktop shows no ${placeWords(note.place)} icon for Batonly. ${quits}`;
    case "lost":
      return `The ${placeWords(note.place)} went away, so Batonly's window is back. ${quits}`;
    case "gone":
      return `The ${placeWords(note.place)} went away. ${quits}`;
    default:
      return null;
  }
}

/**
 * The note to show after `incoming` arrives while `current` shows.
 * `ready` takes any note back. `none` only answers a `checking` (the user
 * was told to wait for it): unasked, it would greet every start on a
 * desktop without a tray, where Settings already says so.
 */
export function nextNote(current: BackgroundNote | null, incoming: BackgroundNote): BackgroundNote | null {
  if (incoming.kind === "ready") return null;
  if (incoming.kind === "none") return current?.kind === "checking" ? incoming : current;
  return incoming;
}

/** The line under the "keep running" switch. */
export function keepRunningHelp(s: BackgroundSettings): string {
  // Off: the tray doesn't matter, and isn't asked about.
  if (!s.keep_running) return "Closing the window quits Batonly. Results and questions wait until you open it again.";
  if (s.tray === "checking") {
    return `Checking whether this desktop shows a ${placeWords(s.place)} icon for Batonly… This takes a few seconds.`;
  }
  if (!s.available) {
    return `This desktop has no ${placeWords(s.place)} icon for Batonly, so closing the window quits it. Keep the window open (or minimized) while tasks run.`;
  }
  return `Closing the window keeps Batonly in the ${placeWords(s.place)}, so results and questions still reach you. Quit from the ${placeWords(s.place)} icon.`;
}

/**
 * The words for a failed `background_settings` or `set_keep_running` (`out_of_order`, `save_failed
 * {kind}`; ui-contract § 2.12.3). The kind of a failed save is for the log, not shown. Anything else,
 * an unknown code included, gets the general line.
 */
export function backgroundErrorText(err: unknown): string {
  const code = typeof err === "object" && err !== null ? (err as { code?: unknown }).code : undefined;
  if (code === "out_of_order") return "That change is out of order; open Settings again.";
  if (code === "save_failed") return "The setting couldn't be saved. It holds until Batonly quits.";
  return "The setting couldn't be changed.";
}

/**
 * Change the setting: the switch moves at once, then shows what the Rust
 * side answers. If the change fails, a message says why and the switch
 * shows what the Rust side holds now (`refetch`): the clicked value when
 * only the save failed (the change then holds until the app quits), the
 * stored one when the change was refused.
 *
 * Each change carries a number above the last one the Rust side applied
 * (`BackgroundSettings.seq`) and above every one sent before. The calls
 * can overtake each other on their way, so the Rust side drops one that
 * arrives after a newer one, and replies to older clicks are dropped
 * here: what is saved and what is shown are both the last click.
 */
export function keepRunningToggle(
  save: (keep: boolean, seq: number) => Promise<BackgroundSettings>,
  show: (settings: BackgroundSettings, error: string | null) => void,
  refetch: () => Promise<BackgroundSettings>,
): (current: BackgroundSettings, keep: boolean) => Promise<void> {
  let sent = 0;
  return async (current, keep) => {
    const seq = (sent = Math.max(sent, current.seq) + 1);
    show({ ...current, keep_running: keep, seq }, null);
    try {
      // Also when the change was superseded: the reply is what is stored.
      const saved = await save(keep, seq);
      if (seq === sent) show(saved, null);
    } catch (e) {
      // If even that can't be asked, the click is the best guess.
      const now = await refetch().catch(() => ({ ...current, keep_running: keep, seq }));
      if (seq === sent) show(now, backgroundErrorText(e));
    }
  };
}
