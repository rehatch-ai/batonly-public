// "What should your agent offer?" (C44, #1445): the words of the screen in the `sharing` window, Dee's exactly, and
// which line shows when. A word nobody gave yet is an empty `OPEN_` constant, and the screen leaves its line out.
import type { OfferView } from "./api";

export const TITLE = "What should your agent offer?";

/** A skill that needs tools: in grey where the switch would be. */
export const NEEDS_TOOLS_MARK = "Can't be offered yet";
/** Its line under the skill's name (C19, Dee). */
export const NEEDS_TOOLS_LINE = "Needs tools on your computer.";
/** A skill Batonly refuses (#427's rule; Dee, 14 Dec): in grey where the switch would be, no switch on the row. */
export const REFUSED_MARK = "Can't be offered";
export const REFUSED_LINE = "Batonly lends only a skill that is one short file of plain instructions. This one isn't.";
/** A skill whose file changed since it was switched on (C19, Dee). */
export const CHANGED_LINE = "Changed since you switched it on. Switch it on again to offer the new version.";
/**
 * A switch the connector has not applied yet (C19: "the switch shows that it is waiting"; Dee, 16 Dec): small and grey
 * under the skill's name, gone without a notice once the agent picked it up. The agent picks it up at its next quiet
 * restart, when no card is with it.
 */
// Sam (16 Dec): a skill switched on later does not reach friends already in, so Dee's on-line speaks of people invited
// from now on. The off-line holds only once a switch-off reaches people already in (item 865, the narrowing re-issue,
// built by the C52 builder).
export const WAITING_ON = "People you invite from now on get it when your agent is next free.";
export const WAITING_OFF = "Friends can still use it until your agent is next free.";

export const SOMETHING_ELSE = "Something else";
export const ASK_EACH_TASK = "Ask me before each task";

/** Said once, here, and not on each card's screen (C45; Dee's ninth handover, Sam, 15 Dec). */
export const SECRETS_LINE = "If they ask, the agent may repeat how your skill is worded, so keep secrets out of it.";

/**
 * Sharing goes on in the background after the first share, with no question (Sam, 15 Dec, #1445 comment, point 4).
 * The off switch it names is "Turn sharing off" in Settings, under Sharing (`TermsSharing`), which since C44 part 2
 * says what this line promises (`SETTINGS_OFF_WORDS.intro`) and, while off, has "Turn sharing on".
 */
export const BACKGROUND_LINE =
  "Batonly keeps sharing while this window is closed and after you restart the computer. You can turn it off in Settings, under Sharing.";

/** The name line (picture 5, second version). */
export const NAME_LINE_BEFORE = "Friends see you as";
export const NAME_TAKEN = "Taken from this computer";
export const NAME_CHANGE = "Change";
/** Where the app could read no name. */
export const NO_NAME = "your friend";
export const ADD_NAME = "Add your name";

/** The box behind "Change" and "Add your name" (Dee, 15 Dec). */
export const NAME_BOX_TITLE = "Your name";
export const NAME_BOX_LINE = "Friends see this name on their page.";
export const NAME_BOX_LABEL = "Name";
export const NAME_BOX_SAVE = "Save";
export const NAME_BOX_CANCEL = "Cancel";
export const NAME_EMPTY = "Type a name first.";
export const NAME_HIDDEN = "This name has hidden characters. Type it again by hand.";
/** The field takes at most this many characters; a longer paste is cut here, where the owner sees it (Dee). */
export const NAME_MAX = 30;
/** A name the connector could not save for another reason (Dee, 16 Dec): in the box, under the field. */
export const NAME_SAVE_FAILED = "Batonly couldn't save the name. Try again.";

/** The screen could not be read (Dee, 16 Dec): in place of the list, with "Try again" (`TRY_AGAIN`, below); "Copy
 * invite link" is grey. */
export const READ_FAILED = "Batonly couldn't read what your agent offers.";
/** A switch press that didn't go through (Dee, 16 Dec): under that row, the switch back where it was. */
export const SWITCH_FAILED = "Batonly couldn't change that, so it is as it was. Try again.";

// ---------- "Copy invite link" (C44 part 2; Dee, 16 Dec) ----------

export const COPY_INVITE = "Copy invite link";
/** The button's words for two seconds after a copy. */
export const COPIED = "Copied";
/** Under the button, above "Friends get only what is switched on.", from the first copy until the owner leaves. */
export const ONE_PERSON = "The link lets one person in and works for 24 hours.";
/** The clipboard refused (the button keeps its words); gone at the next press. */
export const COPY_FAILED = "Batonly couldn't copy the link, so nothing was copied. Try again.";
/** After two seconds of making a link, one grey line under the grey button. */
export const MAKING = "Making your link…";
/** When the wait was longer than those two seconds: in place of "Making your link…", until the next press. */
export const LINK_COPIED = "Your link is copied.";
/** Sharing was turned off: the press turns it on first, then copies. */
export const TURNING_ON_FIRST = "Turning sharing on first. The link is copied when your agent answers, which can take a minute or two.";
/** Sharing is still starting: the same wait. */
export const STILL_STARTING = "Sharing is still starting. The link is copied when your agent answers, which can take a minute or two.";
/** The two endings of that wait. */
export const ON_AND_COPIED = "Sharing is on. Your link is copied.";
export const TOOK_TOO_LONG = "Your agent is taking a while to start, so no link was copied. Try again in a minute.";
/** Sharing is switched on and not running, with the quiet link to "My agent", which says why. */
export const NOT_WORKING = "No link was copied, because sharing isn't working.";
export const SEE_WHY = "See why";
/**
 * C61 (Petra's Should line, 17 Dec): sharing runs and is paused (the lockdown refuses the runtime), so no link is
 * handed out; with the same quiet "See why", which opens Settings, Sharing ("Sharing is paused." with the cause and
 * step). Dee's words (17 Dec).
 */
export const PAUSED_NO_LINK = "No link was copied, because sharing is paused.";

/** The last line under "Copy invite link": its first sentence, and who pays. */
export const FRIENDS_GET = "Friends get only what is switched on.";
export const PAID_BY_KEY = "Their tasks run on your computer and are paid from your OpenRouter credit.";
export const HERMES_NEEDS_KEY = "Their tasks run on your computer and need an AI key, which you add once.";
export const OWN_ACCOUNT = "Their tasks run on your computer and use your own AI account.";

/** Where the agent runs on a personal AI subscription (Dee, 31 Dec 2026: one line for every sign-in). */
export const SUBSCRIPTION_LINE = "A personal subscription is meant for your own use. Sharing on one is your choice.";

/**
 * The last line under "Copy invite link". It follows the key: with an AI key saved, for both programs, the tasks are
 * paid from the OpenRouter credit; Hermes without one needs one; OpenClaw without one uses the owner's own AI account,
 * and where that is a personal subscription the subscription line takes the place of the second sentence. "Friends get
 * only what is switched on." always stands first (Dee, 15 Dec).
 */
export function lastLine(v: Pick<OfferView, "runtime" | "keySaved" | "subscriptions">): string {
  if (v.keySaved) return `${FRIENDS_GET} ${PAID_BY_KEY}`;
  if (v.runtime === "hermes") return `${FRIENDS_GET} ${HERMES_NEEDS_KEY}`;
  if (v.subscriptions.length > 0) return `${FRIENDS_GET} ${SUBSCRIPTION_LINE}`;
  return `${FRIENDS_GET} ${OWN_ACCOUNT}`;
}

/** The field's text cut at {@link NAME_MAX} characters (not UTF-16 units: an emoji part is one). */
export const cutName = (text: string): string => [...text].slice(0, NAME_MAX).join("");

/**
 * Whether "Save" is on: something other than spaces is in the field. Which names are taken is the connector's rule
 * alone (`batonly_core::pairing::name_ok`, Dee, 15 Dec: emoji and names in every language are taken whole), checked in
 * Rust when "Save" is pressed: a name of only hidden characters comes back `name_empty` ("Type a name first."), one
 * with a direction mark or a control character `name_refused` ("This name has hidden characters. Type it again by
 * hand.").
 */
export const nameBlank = (text: string): boolean => text.trim() === "";

// Opening a card (C45, #1446; Dee's redrawn picture 5, right, and her answers of 15 Dec). The card's name and its
// sentence are the owner's own; every other word here is Dee's.

/** The skill's name opens its card, with a chevron after it; this is what a screen reader says (Dee). */
export const openCardLabel = (skill: string): string => `Open the card for ${skill}`;
/** The back link, the same words as the AI key box's (Dee). */
export const CARD_BACK = "What your agent offers";
/** Under the sentence while it is still Batonly's draft (#1421, #1446). */
export const CARD_DRAFTED = "Batonly wrote this from your skill. Change any word.";
/** What a screen reader calls each box of the sentence (Dee). */
export const CARD_WORDS_LABEL = "Words of the sentence";
export const CARD_GAP_LABEL = "Hint for a gap your friend fills in";
/** The card's own switch, on to start, and its line (Dee, 15 Dec: the design note's words, with the full stop). */
export const CARD_FILES = "Friends can add a file";
export const CARD_FILES_LINE = "A text document of up to about 5 pages, used for this card only.";
/** The preview (#1446). */
export const CARD_PREVIEW = "What your friend sees";
export const CARD_SEES = "Friends see the card's name and this sentence.";

/** A sentence Batonly can't use, one line per cause (Dee); a cause the code can't tell apart gets the general one. */
export const SENTENCE_GAP_EMPTY = 'Every gap needs a few words that say what goes there, such as "what you need".';
export const SENTENCE_TOO_LONG = "This sentence is too long. Shorten it.";
export const SENTENCE_HINT_TOO_LONG = "This hint is too long. Keep it to a few words.";
export const SENTENCE_HIDDEN = "Something in this sentence can't be used. Delete it and type it again by hand.";
export const SENTENCE_REFUSED = "Batonly can't use the sentence as typed. Keep it short, and give every gap a few words.";
/** The sentence could not be saved for another reason, with "Try again" (Dee). */
export const SENTENCE_NOT_SAVED = "The sentence wasn't saved. Friends still see it as it was.";
export const TRY_AGAIN = "Try again";
/** "Friends can add a file" could not be changed: the switch goes back, no link (Dee). */
export const CARD_FILES_FAILED = "That couldn't be changed just now.";
/** The card could not be read: in place of the sentence, the switch and the preview, with "Try again" (Dee). */
export const CARD_NOT_OPENED = "This card couldn't be opened.";

/** The line for a code `offer_card_sentence` refused with: a cause of the sentence, else "wasn't saved". */
export function sentenceLine(code: string | undefined): { text: string; retry: boolean } {
  switch (code) {
    case "sentence_gap_empty":
      return { text: SENTENCE_GAP_EMPTY, retry: false };
    case "sentence_too_long":
      return { text: SENTENCE_TOO_LONG, retry: false };
    case "sentence_hint_too_long":
      return { text: SENTENCE_HINT_TOO_LONG, retry: false };
    case "sentence_hidden":
      return { text: SENTENCE_HIDDEN, retry: false };
    case "sentence_refused":
      return { text: SENTENCE_REFUSED, retry: false };
    default:
      return { text: SENTENCE_NOT_SAVED, retry: true };
  }
}
