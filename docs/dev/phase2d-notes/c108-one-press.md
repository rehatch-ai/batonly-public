# C108: "Turn sharing on" takes one press (#1869), with C105's words (#1851)

Found by Tess on a Mac (16 Dec): handing over from the main window to the `sharing` window needed two presses of "Turn sharing on" (the main window's, then "Share your agent"'s), then "Turn on". Dee's flow (16 Dec): the owner presses "Turn sharing on", then "Turn on".

## What happens now

- **The main window, Settings or the tray: "Turn sharing on".**
  - Where sharing was never set up, or where turning on would install the service, the press opens the `sharing` window with `sharing_open("turn_on_ask")`. The "would install" test is the page's `installsOnTurnOn`, which is Rust's `connector_service::installs`. "Share your agent" then presses its own button once by itself, so Rust's question "Turn sharing on?" is up at once, with "Share your agent" behind it.
  - The main window's own turn-on screen and the tray still hand over the same way when Rust refuses with `turn_on_in_sharing_window`.
  - A service that is installed and only switched off keeps the main window's turn-on, whose back-on question is already the one yes. Dee: out of scope.
- **"What your agent offers", with sharing never set up:** "Share your agent" with its button (`turn_on`). One press, then the short question, as before.
- **The question's text:**
  - The longer text applies only when the question comes at once for an owner who never set sharing up: "Your agent can take cards from the people you invite. Batonly keeps sharing while this window is closed and after you restart the computer." (`turn_on::ASKED_AT_ONCE_WORDS`).
  - Rust decides it (`long_text`: asked at once, no setup, nobody ever paired). The page sends nothing about it.
  - An owner who set sharing up before keeps today's short texts. After the subscription warning the question says "This is the last step. …".
- **"Is everything ready?" in between.** For a set-up place Rust checks first:
  - When every check passes, no screen is shown.
  - When a check fails, it shows on "Share your agent", and "Check again" presses again and goes straight to the question.
- **Cancel** leaves "Share your agent" with its button, as before.
- **A window already open, brought to the front** by another "Turn sharing on" press (Tess, Mac, 17 Dec; Mac finding, 0.9.8): it does not mint a second ask. Rust marks the window as brought to the front (`AskNow::fronted`, set only in `open_view`'s already-open branch, taken by `sharing_view`'s `fronted`, which the page reads on every focus so a mark never outlives the focus it was set for), and "Share your agent" then drops a failure it still shows — the owner may have fixed it in the main window meanwhile — and presses its button once, so the press that fronted the window still runs (one press from the main window). A plain focus (Cmd-Tab, the return from the system question) keeps the failure, and a subscription warning on screen stays; nothing is checked or asked by a plain focus. Tests: `shareStartFronted.svelte.test.ts`, `sharing_window/ask_open_tests.rs`.

## The guard (N10)

`sharing_turn_on` asks its system question on every call, before any create, check or install of a new setup, whether the page pressed by itself or not. "Turn on" is the only yes. Randy's tightenings:

- **Who can mint the ask.** Only Rust mints it, and only for a window `sharing_open` creates. An open window only comes to the front and asks nothing. A repeat within 5 s (`ASK_COOLDOWN`) asks nothing.
- **Each half is used once.** `sharing_view` takes the page's half once; `sharing_turn_on` takes its own half once. A reload, a second read, a window closed before its press, or any other open asks nothing more.
- **On #1842's async open** (`open_view`, the page-ready wait): the ask lives in the app's state, is minted in the branch that builds a new window, and is dropped (cooldown included) when that window is not built in time, never says it is ready, or is closed first. "Try again" after a blank window asks again. Tests: `sharing_window/ask_open_tests.rs`.
- **The dialog itself.** rfd can't set a default button, so a yes under 1 s is refused (`TOO_FAST`), with one question at a time and the 3 s hold. All of this is unchanged.

Tests:
- Rust: `turn_on/at_once_tests.rs` and `sharing_window/ask_now_tests.rs`.
- Pages: `shareStartAtOnce.svelte.test.ts`, `sharingSwitchAsk.svelte.test.ts`.

## C105 (#1851): the first refusal box, Dee's words (decision B)

- **The cause** (`checkWords.ts`, `ONE_SETTING_CAUSE` and `SOME_SETTINGS_CAUSE`):
  - One setting: "A new OpenClaw setup turns on a setting that Batonly won't share an agent next to. This is normal after setting up OpenClaw, and Batonly hasn't changed anything."
  - Two or more: the same with "some settings".
- **The next step** on "Share your agent" (`shareStart.ts`, `REMOVE_OFFER_ONE` and `REMOVE_OFFER_THEM`): "Press “Show these settings”. In the main window, press “Remove it” …" or "“Remove them” …", ending "… keeps a copy of your OpenClaw settings, and puts it back (them back) when you stop sharing."
- **The remover is unchanged:** it stays in the main window, with no new command and no widening. "Show these settings" lands on "Is everything ready?" with "Remove them…" or "Remove it…" scrolled into view (`ShareSetupCheck`'s `revealRemove`).
- **Tests:** `checkWordsFirstMessage.test.ts` and `shareSetupCheckReveal.svelte.test.ts`.
- **Still open:** #1851's written security answer.
