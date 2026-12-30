// Words and rules for Settings → Send feedback (#404). The Rust side
// (src-tauri/src/feedback.rs) sends codes and data; every sentence is
// written here, from the wording catalogue (kept outside the repo).
// Tested in feedback.test.ts.
//
// The report is the user's text plus app version, update channel, operating
// system and CPU architecture, and nothing else. There is no logs option
// until log export exists (#286).

import { asIpcError } from "./billing";

/** Most characters of the text; a test pins this to `TEXT_MAX_CHARS` in feedback.rs. */
export const FEEDBACK_MAX_CHARS = 2000;

/** What the report holds, as the sheet says it. */
export const FEEDBACK_HOLDS =
  "Your text, the Batonly version and update channel, and your operating system and CPU type. Nothing else: no names of devices or people, no file paths, no keys, no logs, no tasks.";

/** Where it goes, as the sheet says it. */
export const FEEDBACK_GOES =
  "Batonly doesn't upload anything itself. “Open GitHub” opens a github.com address in your browser with this text written into the address, so GitHub receives the text as soon as the page opens, and the address stays in your browser history. If you aren't signed in to GitHub, its sign-in page receives the address too. GitHub then shows it in a new-issue form, and the issue is posted only when you press Submit there.";

/** The line under the box: what not to write. */
export const FEEDBACK_DONT = "Please don't write keys, invite links, passwords or what your tasks say.";

/** After "Open GitHub" worked. */
export const FEEDBACK_OPENED =
  "Your browser should now show GitHub with your text. GitHub has received the text in the address, and it is in your browser history; the issue is posted only when you press Submit there.";

/** Whether `text` can be previewed or sent (the app checks again). */
export function feedbackReady(text: string): boolean {
  const t = text.trim();
  return t.length > 0 && [...t].length <= FEEDBACK_MAX_CHARS;
}

/** "1,234 of 2,000". */
export function feedbackCount(text: string): string {
  const n = [...text.trim()].length;
  return `${n.toLocaleString("en-US")} of ${FEEDBACK_MAX_CHARS.toLocaleString("en-US")}`;
}

/**
 * A failed preview or send, in words. Codes: feedback_empty, feedback_too_long, feedback_hidden_text,
 * feedback_has_secret, feedback_preview_changed, open_failed.
 */
export function feedbackErrorText(e: unknown): string {
  const err = asIpcError(e);
  switch (err.code) {
    case "feedback_empty":
      return "Write something first.";
    case "feedback_too_long":
      return `That is too long. Please keep it under ${FEEDBACK_MAX_CHARS.toLocaleString("en-US")} characters.`;
    case "feedback_hidden_text":
      return "The text holds characters that can't be seen or typed. Remove them and try again.";
    case "feedback_has_secret":
      return "The text looks like it holds a key, a token, an invite link or a word code. Remove it and try again.";
    case "feedback_preview_changed":
      return "What would be sent has changed since it was shown. Press “Show what will be sent” again.";
    case "open_failed": {
      const url = (err.params as Record<string, unknown> | undefined)?.url;
      return typeof url === "string"
        ? `Batonly couldn't open your browser. You can send the same text yourself at ${url}.`
        : "Batonly couldn't open your browser.";
    }
    default:
      return "Something went wrong. Try again.";
  }
}
