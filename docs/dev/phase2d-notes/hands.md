# C36: whose hand it is in (notes)

Builder's notes for #1437. The folder's own README is `apps/friend-page/src/hands/README.md`.

- **Words.** All from #1437, its comment of 15 Dec (the line at the Pass button), C28 (the time limit), C50 (the
  stopped slip) and Dee's answers of 15 Dec for C36 (the two "Back with you: ..." headings, "The card comes back
  here.", the cost-limit, agent-failed and unknown-cause slips, "Don't send it", and the order button, hint, line,
  card). None open.
- **The cost limit.** Dee gave two forms; the one shipped is "Ask for something smaller and pass it again.", because
  here the card comes back front side up and its words can be changed before it is passed again.
- **"Pass it again"** passes the card's kept words as a new task; it works on the stand-in for the agent-failed,
  time-limit and unknown-cause slips, and for a card the pause ended once the pause is lifted (not while it holds).
  The words are kept in memory only: after a reload "Pass it again" finds none, and the card opens for the friend to
  fill and pass with its own button (C67 may give the words back from `ListTasks`).
- **"Start another card"** (C53 follow-up, Dee 21 Dec): see the README of `src/hands`; words in `strings.mjs`
  (`startAnother`), shown by `moment().startAnother`, opened by `shell.mjs`.
- **Presses.** "Take it back" and "Pass it back" send once and wait for the engine; an `error` for that task lets
  them be pressed again. A pass refused by the owner's computer puts the terms record back as it was. Focus that
  loses its element (the Pass button after a pass, a button of the last moment) goes to the moment's heading, or to
  "‹ All cards" when there is none; the answer box is not drawn again while other news comes in.
- **The holder** is only ever the engine's `hand`. Between a pass and the first answer the card is shown on its way
  to the agent with no words.
- **Paused.** The list reads `presence.paused` and keeps it in `list-kept`, so a reload shows the line from the last
  result seen. A browser friend is paused only by the owner (C40 stays out of the beta).
- **The terms date** is read only from `apps/friend-page/terms/release.json` (`dates.terms`), imported as JSON by
  `src/hands/terms-agree.mjs`. The build bundles the whole small file once C67 imports the table.
  `release.json`'s open point "C36 and C53" is left: C53 (the same line in the app) is not built.
- **Glove change.** `pass-view.mjs`'s `setHolder` now turns the card in place when the hand stays and the face
  changes (a piece passed back with "Ask for a change" waits front side up); `createHold().setFace`.
- **Card change.** `mountCard` takes `slideHint`, `termsLine` and `passArea` (where the button, hint and line are
  drawn, outside the card face) and returns `setTermsLine`.
- **Not done here.** Wiring into `App.svelte` and the real engine (C67); Dee's picture (item 605) was not seen, so
  the spacing is CSS only; not tried on a real phone (C41).
- **Follow-up (four cause slips).** `approval_timeout`, `waited_too_long`, `friends_key_failed` and
  `friends_route_unset` / `friends_route_unknown` each have their own slip (#1437's words), never the unknown-cause
  one; the price list has no "Pass it again". Until C16 part 4's owner notices merged, the key and price-list slips
  said "Try again later." (`OWNER_NOTICES_MERGED` in `src/hands/strings.mjs`); it is true since PR 1669 (the owner's
  notices list, C49 part 3) merged, and a test fails if that list is there while it is false (#1417). The stand-in has
  the four codes and `control.endWith(id, code)`. None reaches the page from the real engine yet: C67 maps the task
  reason, the `params.code` and the relay's expired notice (`passWhere`) onto them. A card the agent was working on
  when sharing went off comes back stopped at once (C50), not "Still with you": tested.
