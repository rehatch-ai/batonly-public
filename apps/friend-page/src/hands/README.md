# Whose hand it is in: the six moments (C36, #1437)

One card on the table: C35's gloves and pass, C34's card on the front, C37's piece on the back, and what each moment
says. Plain JavaScript modules, no packages, nothing the page's content policy forbids (`test/policy.test.mjs`).
Built against the owner stand-in (C66); C67 (#1468) joins it to the real engine and calls it from the list.

| File | What it does |
| --- | --- |
| `strings.mjs` | Dee's words for the moments, the slips, the line at the Pass button and the slide's hint. None open |
| `moment.mjs` | `moment(task, {ownerName, paused, pieceTitle})`: the moment as plain data. The holder is the engine's own `hand` |
| `forgets.mjs` | `isSafari(navigator)` and the record `forgets-told`: the Safari line, once (C39) |
| `terms-agree.mjs` | The terms' date (`TERMS_DATE`, from `dates.terms` of `apps/friend-page/terms/release.json`), the record `terms-agreed`, `termsLineKind` |
| `hands-view.mjs` | `mountHands(container, {...})`: draws the table and the moment, sends what the friend does |
| `announce.mjs` | What a screen reader is told when the moment changes: the words on screen, in one polite live region (C41) |

A pass the owner's computer refuses (`error` with its `replyTo`) brings the card back to the friend's hand with the
cause on the pale red slip (`refusalSlip` in `moment.mjs`: the slip the cause table of C51 (`card-causes.mjs`) has for the cause, the same sentence a not-done card with it shows (without "Copy details"), else "Sam's agent didn't take this
card, and the page can't tell why."), announced once (the wire carries the reason only, no number: `concurrency_limit` has Dee's sentence without one, under "Still with you"); the next pass takes it away (C41; Dee, 15 Dec). A front taller
than its face has no slide and no "or slide the card up" (C41).
| `hands.css` | The table's look |

## The moments

| Engine state (stand-in) | Moment | Holder | What the friend sees |
| --- | --- | --- | --- |
| no task, `taken_back` | the card in hand | friend | the card front side up, its Pass button, "or slide the card up", and the terms line while it applies |
| `working` | "Sam's agent has it" | agent | "You can close this page. Your trip plan comes back here." (the card's piece title; with none, "The card comes back here."), "Take it back" |
| `awaiting_owner` | "Sam has it" | owner | two gloves at the top, the owner's holds the card; "It starts when Sam says yes. You can close this page.", "Take it back" |
| `waiting` | "Still with you" | friend | the agent's glove grey; "Sam's agent is off right now. ..." or, paused, "The six-word check did not pass, ..."; "Don't send it" (not on a change queued after a done version: nothing can take it back while the owner is off) |
| `question` | "Back with you: one question" | friend | the slip "Sam's agent asks", the question, a box, "Pass it back" |
| `done` | "Back with you" | friend | turned over: the piece and "Done in 3 minutes." (C37) |
| `not_done` agent off, the card never started (C61: `sharing_paused` with a start time absent and the connector's `received_at` present) | "Back with you: not done" | friend | the slip "Sam's agent is off right now. Pass the card again later.", "Pass it again"; a card that may have started keeps the stopped slip next row |
| `not_done` agent stopped | the card in hand | friend | front side up, the slip "Sam's agent stopped before it finished. Pass the card again.", its own Pass button |
| `not_done` declined (Dee, design record 3.3, 16 Dec 2026: a not-done card with nothing special about it) | "Back with you: not done" | friend | front side up with the friend's words, "Sam declined." alone on the pale red slip, the card's own Pass button usable at once, no "Pass it again" |
| `not_done` cost limit | "Back with you: not done" | friend | the pale red slip; the card's words can be changed and it is passed with its own button |
| `not_done` approval_timeout, waited_too_long, friends_key_failed | "Back with you: not done" | friend | the pale red slip of that cause and "Pass it again" |
| `not_done` friends_route_unset / friends_route_unknown | "Back with you: not done" | friend | the pale red slip of the price list, no "Pass it again" (it would fail the same way) |
| `not_done` other | "Back with you: not done" | friend | the pale red slip and "Pass it again" (the same words, a new task); not while the friend is paused |

The key and price-list slips point to the owner's notice ("... has a notice about it."): the owner's notices list is
in the app since PR 1669 (C49 part 3). With the switch off they read "... can't work right now. Try again later."
One switch: `OWNER_NOTICES_MERGED` in `strings.mjs`, true; `test/cause-slips.test.mjs` fails if the list's component
(`apps/desktop/src/components/OwnerNoticeList.svelte`) is there while it is false. `waited_too_long` is the page's own word (`card/pass-wait.mjs`, the relay's expired notice after 72
hours): C67 turns a `WAITED_TOO_LONG` answer of `passWhere` into that cause on the card's task.

No letter stands for the owner or the friend anywhere; no device code, task code, file type, size, turn count, limits
or cost is on a card (a limit is named only on the slip of the card that hit it, C28). With no owner name the lines
say "your friend" and "your friend's agent".

A card is never in two hands: the table has one card, and its holder is set only from the engine's `hand`. Between a
pass and the engine's first answer the card is shown on its way to the agent, with no words; the answer puts it where
it is (a refused pass, `error` with `replyTo`, gives it back to the friend).

## "Start another card" (C53 follow-up; Dee, 21 Dec)

One secondary button in the row under the card, below "Save" and "Ask for a change" on a done card, on every card that
has ended: done ("Back with you"), declined, or not finished (`moment().startAnother`: task state `done` or
`not_done`, never "Still with you"; also a declined pass the owner refused). Never while a card the friend sees waiting (`canStartAnother()` of `shell.mjs`: no task `working`,
`awaiting_owner`, `waiting` or `question` that has a row in "Your cards"; an old task with no row never blocks). A retry of an ended card that the owner's computer refuses (any code but the
"Still with you" one) keeps the button; the app's reopened table gets the same through `endedBefore`. No helper sentence, and the button
never names the owner. Pressing it closes the table and opens the same empty composer as the first card: "Something
else" when the owner offers it (else the same card, emptied), under the heading "What can it do for you?", with
"Pass to <owner>'s agent" / "Pass to your friend's agent". A pass from it is a new task (new ID) of that card and says
"<owner>'s agent has it" / "Your friend's agent has it". Every finished piece keeps its own row in the
list for 30 days, for all cards, and an unfinished pass adds its own row on top (`mineRows`); a row opens its own task (`onOpen(card, taskId)`; a reload's auto-open too). The tasks are kept by `task-book.mjs`
(shared with the app's `friendPage.ts`): `canStartAnother(isShown)` is false only while an in-flight task has a "Your cards" row, and the open table is
drawn again (`refresh()`) once the list has taken a task, tasks or cards message. A pass the owner refused as declined has no task and shows the
button too.

## The last finished piece under a not-done slip

When a card is in the "Back with you: not done" moment (`MOMENT.BACK_NOT_DONE`) and it has a finished version
(`versions` non-empty), the table keeps the slip and its way forward, then shows the last finished piece as it came
back: the same back of a card as a done piece, with its version line, piece, file line and its `Save` and
`Ask for a change` controls. The section is a labelled region with a heading above the piece: "Your last finished
piece", followed by " · " and that version's time in the same form as the "Your cards" rows ("2 hours ago"), from its
end time (`endedAt`). No time is shown when `endedAt` is absent; the label is also spoken after the slip
(`announce.mjs`). The time is updated each minute while the table is open, and stepping versions updates it to the
shown version's end time. With no finished version, the slip stands alone and there is no such section. The piece is
kept in the same draft by the task's ID, so stepping versions, a change note and an opened file carry over when the
card becomes `done`.

## The line at the Pass button (Sam, 15 Dec, item 606)

From the top: the Pass button, "or slide the card up", the line, then the card, all outside the card's face (Dee,
15 Dec). "By passing this card you agree to the Terms." on every card screen until this browser has passed a card;
"The Terms have changed. By passing this card you agree to them." when `TERMS_DATE` differs from the date kept, until
the next pass. "Terms" is the page's `/terms`, underlined, in a new tab. The line is the button's
`aria-describedby`. A slide passes exactly as the button does, and keeps the date the same way. A pass the owner's
computer refuses (`error` with its `replyTo`) puts the date kept before it back (`restoreAgreed`). It is not on
"Pass it back" (C37), not on the list (C33), and not in the owner's app.

The date kept is the record `terms-agreed` (`{date}`) in the page's one store (`key/store.mjs`), next to `list-kept`;
"Forget this browser" deletes the whole database, so it goes with the cards. The date compared with is read only from
`terms/release.json` (`dates.terms`, the date the friend's terms page shows, C75).

## The Safari line (C39, #1440)

Safari deletes a site's data after 7 days without a visit, and with it this browser's keys, so the friend would
need a new link. On Safari only (`isSafari`: Apple's own `Version/… Safari/`, not Chrome, Firefox, Edge, DuckDuckGo
or an in-app view on the same device), the first piece the page shows has, under "Save" and "Ask for a change", with
no button: "Safari clears this page if you don't open it for a week. Then you'd need a new link from Sam. "Save"
keeps a piece on this device." ("your friend" with no name; Dee, phase2d-note-part1.md). It is said once: when it is
drawn, `shell.mjs` keeps the record `forgets-told` (`{told: true}`) in the page's store and no later table or page
start says it again. A store that cannot be read counts as told. "Forget this browser", or Safari's own clearing,
deletes the record with the rest, so a browser that lost its data is told again. What the user agent cannot tell
apart is told too: Safari opened inside another app, and another browser on iOS asking for the desktop site (both
send Safari's own string). A new name while the piece shows keeps the line, with the name.

## For C67

- `mountHands(container, {card, task, ownerName, paused, agreed, store, send, newId, onBack, onSave, now})`
  (and `onStartAnother`, `canStartAnother()` and `composer`, for "Start another card": `shell.mjs` and the app's
  `friendPage.ts` pass them; `refresh()` of the handle draws the buttons again when another card ends; `now` is the
  clock for the last piece's relative time, default `Date.now`)
  (and, in the owner's app only, `noAnswerAfterMs`: a pass with no answer in that long goes back into the friend's
  hand with the `notAnswered` slip and "Pass it again", which sends the same pass message again; and `waiting`: what
  `waiting()` of the card's last table gave as it closed, `{msg, noAnswer, agreedBefore}`, so the card opens waiting or
  with its slip, or `{refused: code, agreedBefore}`, a pass refused while the card was closed, so it opens with the
  refused slip and the terms date from before that pass; C53, #1454)
  returns `{receive(msg), update(task), setPaused(on), setOwnerName(name), moment(), task(), waiting(), destroy()}`.
  `agreed` comes from `readAgreed(store)`.
- It reads the stand-in's `task`, `error` and `presence` (`paused`, `ownerName`) and sends `pass_card`, `answer`,
  `ask_change` and `take_back`. C67 maps the real engine onto these.
- The friend's file (C38, X12b/X12c): it sends `seal_file`, `drop_file`, `open_file` and `cancel_upload`, and reads
  `file_sealed`, `file_refused`, `file_progress` and `file` (engine/owner-channel.mjs). The card shows the effective
  limits: 16 KiB text documents while the relay still caps a page's upload at 16 KiB (the core accepts 64 MiB of any
  type, but the page caps wording and pre-check to the relay's current cap), with the file rules passed in from the
  channel gating the wording and the page's early refusal. When the relay setting and page wiring later allow any type,
  the picker takes any file type. The card shows preparing progress, the table shows upload progress with Cancel while the
  pass is on its way; progress is clamped to the total, never goes backwards or back from uploading to preparing, and
  late progress after Cancel leaves "Cancelling…" in place. A cancelled, failed, timed-out or stalled upload
  (`file.cancelled`, `relay.transfer`, `relay.transfer_timeout`) keeps the file so passing again retries it; timeout
  and network failures say so under "+ Add a file". Closing the table during an upload cancels it and lets the chosen
  file go. A pass refused for its file (`relay.*`, `file.*`) is said under "+ Add a file", not on a slip; an opened
  file that times out says so in the piece's place.
- The list reads `presence.paused` and keeps it in `list-kept` (the paused line at the top, across a reload).

## Tests

- `node --test "apps/friend-page/src/hands/test/*.test.mjs"`: the moments as data, the words (exact, no letter, no
  codes), the terms date and its record, the table on a small fake page (one hand, each moment, the ways forward, the
  terms line, slide and button alike, focus), and the content policy.
- The stand-in's own `test/friend-hands.test.mjs` (C66's folder under `dev-tools/`): the table against the stand-in's engine; after every step one
  hand holds the card, the engine's.
- `pnpm test:devices` (C41): the table on phones and a computer, by keyboard, in a screen reader's tree, with reduced
  motion, slid by mouse and by touch.
- `pnpm test:narrow`: the table's screens with a 64-character name at 320 px in three browsers, and the terms line's
  place, size, colour and description.

Windows: nothing here is specific to an operating system.
