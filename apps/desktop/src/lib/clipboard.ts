// One place that copies text to the system clipboard. On macOS the app's web view can refuse
// `navigator.clipboard.writeText` (no secure context, or the text arrives after the click), so the copy goes
// through Rust (`copy_text`, NSPasteboard). Windows and Linux keep the web clipboard they already use; with no
// web clipboard there (or in tests), the same native helper is called and its refusal is the copy failure.

import { api } from "./api";

/** Whether this window is the macOS app's web view (WKWebView reports Macintosh in its user agent). */
function onMac(): boolean {
  const nav = globalThis.navigator;
  const platform = nav?.platform ?? "";
  const agent = nav?.userAgent ?? "";
  return /Mac/i.test(platform) || /Macintosh|Mac OS X/.test(agent);
}

/** Writes `text` to the clipboard, through the app's native side on macOS and the web clipboard elsewhere. Rejects on failure. */
export async function copyText(text: string): Promise<void> {
  const web = globalThis.navigator?.clipboard;
  if (web && !onMac()) {
    await web.writeText(text);
    return;
  }
  await api.copyText(text);
}
