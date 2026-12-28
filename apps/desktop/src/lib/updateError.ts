import { DOWNLOAD_URL } from "./site";
import type { IpcError } from "./types";

function coded(err: unknown): IpcError | null {
  return typeof err === "object" && err !== null && typeof (err as IpcError).code === "string"
    ? (err as IpcError)
    : null;
}

/**
 * The UTC day (YYYY-MM-DD) of a unix-seconds timestamp from the backend, or null when it isn't a
 * finite number or can't be a date (`Date` holds only +-8.64e15 ms; `toISOString` throws past it).
 * Never throws: the Updates section must keep rendering whatever the backend sends (#892).
 */
export function isoDay(seconds: unknown): string | null {
  if (typeof seconds !== "number" || !Number.isFinite(seconds)) return null;
  const d = new Date(seconds * 1000);
  return Number.isNaN(d.getTime()) ? null : d.toISOString().slice(0, 10);
}

/** A byte count in the unit the limits are set in: "256 KiB", "300 MiB". */
function sizeText(bytes: number): string {
  const mib = 1024 * 1024;
  return bytes >= mib ? `${Math.round(bytes / mib)} MiB` : `${Math.round(bytes / 1024)} KiB`;
}

/**
 * The words for `update_not_installed`: this start runs the same version as the start that began an update
 * (Windows). The cause is not known to the app, so the words say "may". Shown as text, like the other notices.
 */
export const UPDATE_NOT_INSTALLED_TEXT = `The last update may not have been installed. If Windows asked for an administrator's approval and nobody gave it, nothing was changed, and this version of Batonly keeps working. To update, ask an administrator to install the new version from ${DOWNLOAD_URL}.`;

/**
 * The words for a notice in `update_status` (ui-contract § 0.3): `update_key_changed` and
 * `update_record_damaged`, `update_stale`, `update_never_verified`, `update_not_installed`. Key IDs in the params are for the log, never shown. An unknown code is
 * ignored (null), as agent notices are.
 */
export function updateNoticeText(notice: IpcError): string | null {
  if (notice.code === "update_key_changed")
    return "Batonly's release key was changed. Updates are signed with the new key from now on, and this computer no longer accepts the old one. Nothing to do.";
  if (notice.code === "update_record_damaged")
    return "Batonly's record of the updates it has seen was damaged, so it was set aside and started again. Update checks still work; the check against being offered an older update starts again from the next one.";
  if (notice.code === "update_not_installed") return UPDATE_NOT_INSTALLED_TEXT;
  if (notice.code === "update_stale") {
    const at = (notice.params as Record<string, unknown> | undefined)?.signed_at;
    const day = isoDay(at);
    const since = day ? `The newest release this computer has seen was signed on ${day}, more than 90 days ago.` : "The newest release this computer has seen is more than 90 days old.";
    return `${since} Batonly is released more often than that, so updates may not be reaching this computer. Check ${DOWNLOAD_URL} for the current version.`;
  }
  if (notice.code === "update_never_verified") {
    const at = (notice.params as Record<string, unknown> | undefined)?.built_at;
    const day = isoDay(at);
    const built = day ? `This copy of Batonly was built on ${day}` : "This copy of Batonly is more than 90 days old";
    return `${built}, and this computer has never seen a signed release. Updates may not be reaching it. Check ${DOWNLOAD_URL} for the current version.`;
  }
  return null;
}

/**
 * A refusal as Settings shows it. A refusal stays until a verified check clears it, so a later
 * failed check (no network) doesn't replace it: the day it was found (`refusedAt`, unix seconds)
 * says which check it is from (#878).
 */
export function refusedLine(refused: unknown, refusedAt: number | null | undefined): string {
  const text = updateErrorText(refused);
  const day = typeof refusedAt === "number" && refusedAt > 0 ? isoDay(refusedAt) : null;
  if (!day) return text;
  // The day comes from this computer's own clock, so a wrong clock dates it wrongly: say so.
  return `${text} (From the check on ${day}, by this computer's date.)`;
}

/**
 * The quiet line in Settings when the last check found no newer version (#855): the newest
 * release this computer has seen, by the day it was signed. `now` is in ms (for tests).
 */
export function upToDateText(newestSignedAt: number | null, now: number = Date.now()): string {
  if (newestSignedAt === null) return "No newer version of Batonly has been seen.";
  const day = isoDay(newestSignedAt);
  if (!day) return "No newer version of Batonly has been seen.";
  const days = Math.max(0, Math.floor((now - newestSignedAt * 1000) / 86_400_000));
  const ago = days === 0 ? "today" : days === 1 ? "1 day ago" : `${days} days ago`;
  return `No newer version of Batonly has been seen. The newest release this computer has seen was signed on ${day} (${ago}).`;
}

/**
 * The words for a failed `update_install` (or `update_check`). Most of
 * their errors are still English strings from the backend, shown as they
 * are; `update_too_large {what, limit_bytes}`, `update_install_running`,
 * `update_key_retired`, `update_key_unknown`, `update_signed_before_seen`
 * and `update_signed_in_future`, `update_signature_invalid`, `update_version_mismatch`,
 * `update_wrong_channel`, `update_outside_repository` and `update_no_platform_entry` (ui-contract § 0.3) are worded here. Key
 * IDs and times in the params are for the log, not shown. An unknown code
 * is named rather than shown as "[object Object]".
 */
export function updateErrorText(err: unknown): string {
  if (typeof err === "string") return err;
  const e = coded(err);
  if (e) {
    if (e.code === "update_too_large") {
      const params = (e.params ?? {}) as Record<string, unknown>;
      const what = params.what === "manifest" ? "The update's description" : "The update";
      const limit = params.limit_bytes;
      const size = typeof limit === "number" && limit > 0 ? ` (${sizeText(limit)})` : "";
      return `${what} is larger than Batonly accepts${size}, so nothing was installed.`;
    }
    if (e.code === "update_install_running") return "The update is already being installed.";
    if (e.code === "update_key_retired")
      return "The update is signed by a release key Batonly no longer uses, so it was ignored. Don't install it by hand; please report it.";
    if (e.code === "update_key_unknown")
      return `The update is signed by a key this version of Batonly doesn't know, so it was ignored. If Batonly has announced a new release key, download the current version from ${DOWNLOAD_URL} and install it over this one.`;
    if (e.code === "update_signed_before_seen")
      return "The update offered is older than one this computer has already seen, so it was ignored. Try again later; if it keeps happening, please report it.";
    if (e.code === "update_signed_in_future")
      return "The update's signing date is later than this computer's clock allows, so it was ignored. Check the date and time settings.";
    if (e.code === "update_signature_invalid")
      return "The update's signature doesn't check out against Batonly's release key, so it was ignored. Don't install it by hand; please report it.";
    if (e.code === "update_version_mismatch")
      return "The update's version doesn't match the version it was signed as, so it was ignored. Try again later; if it keeps happening, please report it.";
    if (e.code === "update_wrong_channel")
      return "The update was signed for a different release channel than this copy of Batonly uses, so it was ignored. If it keeps happening, please report it.";
    if (e.code === "update_outside_repository")
      return "The update points outside Batonly's releases, so it was ignored. Don't install it by hand; please report it.";
    if (e.code === "update_no_platform_entry")
      return "The update information has nothing for this computer, so nothing was installed. Try again later; if it keeps happening, please report it.";
    return `Couldn't install the update: ${e.code}`;
  }
  if (err instanceof Error) return err.message;
  return String(err);
}
