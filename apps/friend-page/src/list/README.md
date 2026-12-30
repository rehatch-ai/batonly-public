# The link opens the list of cards (C33, #1434)

What the friend's page does from the moment the link opens until the list of
cards shows, and while it shows. Decided in the design note part one
([N3, N5, N9, N14, N15](../../../../docs/dev/phase2d-note-part1.md#n14-link-previews-and-the-first-screen))
and [invite.md](../../../../docs/protocol/invite.md) § The invite link, § Steps 2
and § Receiving on the friend's side. Plain JavaScript modules, no packages,
nothing the page's content policy forbids (`test/policy.test.mjs`).

| File | What it does |
| --- | --- |
| `settings.mjs` | Every fixed value: the two records kept, the wait before "off", the longest link, the Terms path |
| `strings.mjs` | Dee's words, with and without the owner's name, and the words still OPEN |
| `owner-name.mjs` | `displayName`: a name over 30 characters is shortened with an ellipsis, for display only. Every module of the page that shows the name (list, card, back of a card, glove tags, Forget) goes through it |
| `link.mjs` | `readLink` (the fragment's payload), `checkLink` (run out, app only), `scrubAddress`, `whenShown` |
| `list-model.mjs` | The screens, as plain data, from what the owner's computer sends and the timers |
| `list-view.mjs` | Draws them: text only, the list changed in place, the off line in a polite live region |
| `page.mjs` | `startList`: the order of a page start, the store, the timers, the owner channel |
| `list.css` | The list's look: black and white, the bottom line small and grey, the dot |

## What a start does, in order

1. `finishForget()` (C32) before anything else. Forgotten: its one sentence.
   Not finished: no list, nothing sent, the link leaves the address bar; the
   screen says "Your cards aren't fully gone from this browser yet. The
   removal was stopped before it finished.", with the button "Finish
   removing" and, small and grey under it, "If that doesn't work, clear this
   site's data in your browser's settings." (Dee, 15 Dec, C39). The button
   runs the wipe again: done, or done meanwhile by another tab, the page reads
   "Your cards are gone from this browser. You can close this page."; not
   done, the same screen with the focus on the button.
2. The link is read from the fragment, nothing more.
3. Nothing more until the page is **shown to a person**: visible and not
   prerendered (N14). A link preview or a mail scanner that renders the page
   without showing it stores nothing and sends nothing.
4. The page's store, if there is one: a friend already in has the list as last
   received, with the owner's device ID (`list-kept`).
5. The link:
   - run out by the page's clock: the title "This link has run out" and "Ask
     Sam for a new one."; nothing stored or sent;
   - for another relay than the page's (`relayUrlFor`, C31): "This link only
     works in the Batonly app. Ask Sam how to get it."; nothing stored,
     dialled or sent;
   - for the owner whose list this browser keeps: a friend coming back. The
     link's secret is not stored or used again (N9);
   - otherwise it is stored (`invite-link`, secret included, N9).

   Then it leaves the address bar and the history entry
   (`history.replaceState`, no new entry). With no link: a stored link (a page
   closed while it waited, N5) or the kept list goes on; with neither,
   `no_link`: the title "Open your friend's link" and "This page opens from
   the invite link a friend sent you. Open that link to get started." (Dee,
   C39). A link the page cannot read (cut short, or made by another version)
   with neither ends the page (`ended`, code `link.bad`) on the title "This
   link can't be opened" and "It is incomplete or too old. Ask your friend to
   send it again, or to copy a new one." (always "your friend", no button);
   nothing is sent. A friend the owner removed or pushed out at an earlier
   visit (below) sees that ending again, and nothing is sent; a new link is a
   new join.
6. The owner channel opens and the page says hello. While nothing has come
   back and no list is kept, the page says "Connecting to Sam's agent. This
   usually takes less than a minute." in the list's place (C96, #1811: the
   owner's computer may be making a copy, 20 to 60 seconds); a decline or an
   ending replaces it at once. With nothing back within
   `JOINING_OFF_AFTER_MS` (90 seconds) it says "Sam's agent is off right now.
   This page keeps trying, so you can leave it open." (the join request waits
   at the relay until the link runs out, and the page reconnects by itself).
   With a kept list the wait is `OFF_AFTER_MS` (4 seconds) and the list shows
   with "Sam's agent is off right now." at the top. The list comes by itself when the agent is back. While
   the page waits to get in, the link's `expires_at` stops the wait: the
   sentence that it ran out, the channel stopped, the secret deleted. A friend
   already in keeps the list and loses only the stored secret, then or at the
   next start.

The friend's page says the same sentence whether the owner's computer is off
or only sharing is: it never says "Sam's computer is off" (Dee, 13 Dec).

## The owner lends nothing on this link (#861)

An owner who lends no skill sends an Agent Card whose compute extension has
no `skills` member (the connector's `card.rs`). The page reads that as a card
with no skill cards; "Something else" still shows as the grant says. With
neither a card nor "Something else", the list keeps the agent's name and the
bottom line, and in the rows' place says "Sam's agent offers nothing on this
link. Ask Sam to switch something on and send you a new link." (Dee, 16 Dec),
with no button. A skill switched on later does not reach a friend already in
(Sam, 16 Dec), so the friend needs a new link, made after the switch. The
page is never blank for this.

## What came cannot be read (#861)

When the owner's computer answered but nothing the page can draw came, the
page says "This page can't read what Sam's agent sent. Sam may need to update
Batonly. Tell Sam, then try again." with one button, "Try again" (Dee, 16
Dec; "may": an older Batonly is one cause, and the card carries no Batonly
version, so the page cannot tell for certain). It shows when:

- every card that came was dropped (`owner-channel.mjs` says `unreadable`
  with the check that dropped it: `card_verify`, or from `wire.mjs`
  `cardsRefusal` `no_grant_agent`, `no_compute`, `agent_mismatch`,
  `grant_mismatch`, `grant_revision`, `bad_shape`: `cards` or `skills` present
  and not an object; a card without `cards` is read, with no skill cards
  (`grant_newer` waits for its
  grant and is not said); or `grant_accept` when the first grant cannot be
  taken), or
- no list came `CARDS_LATE_MS` (8 seconds) after the owner's computer
  answered (`cards_late`).

A list already drawn stays when a later card cannot be read. The sentence
takes the focus when it shows. "Try again" says hello again and waits
`CARDS_LATE_MS` afresh; the sentence stays, with the focus on the button,
until a list comes (the focus then goes to its first row). Nothing about the checks changed: the code
only names the check that already dropped the card.

## Your cards (C39)

Opening the same link again on the same device shows "Your cards" at the top
of the list, above the cards to pick, whose question then reads "What else
can it do for you?" (picture 7). One row (a button) for each card with the
agent, with the owner, or in the friend's hand (not one taken back): the
holder's small glove (decoration, hidden from screen readers), the card's
name, and where it is (Dee, 15 Dec; `when.mjs` writes the times):

| Where | Row |
| --- | --- |
| The agent has it | With Sam's agent · since 14:20 |
| The owner has it | With Sam · since 14:20 |
| Passed, not there yet | Still with you |
| Back with a question | Back with you: one question · 2 hours ago |
| Back done | Back with you · 2 hours ago |
| Back not done | Back with you: not done · 2 hours ago |

"since" is the clock today ("since 14:20", in the browser's 12- or 24-hour
form), "since yesterday, 14:20" the day before, "since 12 Dec" older. "ago"
is "just now", "1 minute ago", "12 minutes ago", "1 hour ago", "3 hours ago",
then "yesterday", then "2 days ago" up to "30 days ago", rounded down, by the
calendar day. The times are drawn again each minute while the rows show.

A card that came back stays for 30 days (Sam, 12 Dec), with the line "Pieces
stay here for 30 days. Save one to keep it longer." under the rows while one
is back with its piece; "Save" still makes the copy on the friend's device
(`card/`). After 30 days the owner channel drops it at the next start
(`engine/settings.mjs`, `BACK_KEPT_MS`). The rows come from the channel's
`task` and `tasks` (at `list_tasks` it gives this browser's own copy at once,
so they show while the owner's computer is off, then the owner's answer).
Tapping a row opens that row's own task (`onOpen(card, taskId)`), as a row of
the cards to pick opens its card; a card the list no longer offers has no row
(nor its piece, until the owner offers it again). A card passed more than once
keeps a row for every pass that still has one: every finished piece keeps its
own row for 30 days, for all cards, and an unfinished pass adds its own row on
top (no one-row-a-card rule). A pass taken back has no row, leaving the others.
"Something else" is the card "Start another card" opens, and each piece of it
keeps its own row too. If exactly one card
is in the friend's hand when the link is opened, the page opens on that card's
task (`shell.mjs`), once per page start; "Back" shows the list. This browser's own
copy opens it at once when it has exactly one such card; otherwise the page
waits for the owner's answer, so a card that came back while the page was
closed still opens. A row that moves (a card came back) keeps its focus.

## How it ends (C39)

The owner's channel says how a join or a friend's access ended
(`refused {code}`), and each ending is a screen with its own title and
sentence (`link-endings.mjs`, Dee, 15 Dec; a title has no full stop):

| Code | Title | Sentence |
| --- | --- | --- |
| `invite.link_expired` | This link has run out | Ask Sam for a new one. |
| `invite.link_withdrawn` | Sam took this link back | Ask Sam for a new one if you need it. |
| `invite.link_used`, `invite.used_up` | This link no longer works | Ask Sam for a new one. |
| `invite.removed` | Sam's agent isn't lent to you any more | Ask Sam for a new link if you need it. |
| `invite.replaced` | This link was opened on another device | (none; "Use it here" is C14's) |
| `link.bad` | This link can't be opened | It is incomplete or too old. Ask your friend to send it again, or to copy a new one. |
| `no_link` | Open your friend's link | This page opens from the invite link a friend sent you. Open that link to get started. |

`invite.agent_busy` and `invite.bad_accept` keep their one sentence (C17,
C51). A used link and a browser that lost its key look the same to the page,
so both codes show one screen, with no button. A page still waiting to get in
ends on any of them; a friend who is in ends only on `invite.removed` (the
owner removed the friend, or took the access back with `grant.revoke`) or
`invite.replaced`, and the page keeps that ending in `list-kept` in place of
the list. Every ending but `agent_busy` and `replaced` deletes the stored link
(N9). On the owner channel's side, removed and replaced drop the pair, the
grant, the Agent Card and the cards, so nothing more is sent and a new link
from the same owner is a new join on the same key. Every decline also ends the
channel's waiting request, so a page told the agent is lent to someone else
(`invite.agent_busy`) asks again with a fresh request when the link is opened
again (C17, N3; before C39 it sent nothing).

A friend who comes back with a new key (lost browser data, another browser)
is a new device, as N17 decided: the used link shows "This link no longer
works"; a new link from the owner gets it in like a new friend, with nothing
of the old device (while the old device holds an agent that serves one friend
at a time, "lent to someone else" until the owner removes it).
`tests/engine-coming-back-e2e.mjs` runs each of these on the real engine.

## The list

"Sam's agent" with its dot, "What can it do for you?", one row (a button) per
card the owner switched on, "Something else" if it is on, and the bottom line
the new line under the question ends with who can see it; "Terms" and "Forget this browser" stay at the bottom
(`/terms`, the page's own origin, a new tab, `rel="noopener noreferrer"`) and
then "Forget this browser" (C32's `mountForget`). Neither link is on any
other screen. A friend who comes back sees "Your cards" above it (below).

- **The dot** is green while the owner's agent can take cards, grey while it is
  off, and absent while the page does not know yet. It has no words and is
  hidden from screen readers. It is never grey without the line
  "Sam's agent is off right now." on the same screen (Dee, 15 Dec; a test walks
  every order of events).
- **The off line** sits in a polite live region that is always there and never
  hidden, and is written only when its words change: when the agent goes off
  while the page is open, its arrival is read out once; when it comes back, the
  line empties, and nothing is read.
- **Paused** (C36). While the friend is paused after a six-word check, one line at the top of the list says "The
  six-word check did not pass, so your cards can't go. Ask Sam to check with you again." in its own polite live
  region. It comes from `presence.paused`, is kept in `list-kept` so a reload shows it from the last result seen, and
  goes with nothing said when a new presence says the check matched.
- **Names.** The owner is read by the name the owner's computer sends (C44),
  or the link's until then; with none, "your friend" and "your friend's agent"
  in every line. Nothing else names the owner or the agent: no device code,
  no agent ID, no card ID. A row needs a title; one without is not shown.
- **Text only.** Every word, name and title is set with `textContent`; the one
  link is the page's own path.

## The owner channel (until C67)

The page talks to the owner's computer through `openChannel({link, relayUrl})`,
which returns `{send(msg), subscribe(fn), stop()}`. The messages are the owner
stand-in's (C66, `dev-tools/`): the page sends `hello`; it reads `presence`
(`reachable`, `sharingOn`, `ownerName`) and `cards` (`ownerName`, `cards`,
`somethingElse`). The real channel is C67's: it makes the keys (C32), connects
to the relay (C31), sends `invite.request` (handshake 3, not exported by the
page's core yet) and maps `invite.accept`, `card.update` and the agent's state
onto these two messages. Until then `startList` is not called from the page's
shell (`App.svelte`): nothing the page ships stores a link it cannot use.

## Tests

- `node --test "apps/friend-page/src/list/test/*.test.mjs"`: the link (the
  protocol's example, every malformed member, v 2, run out, another relay, too
  long a life, the address bar, the wait to be shown), the words with and
  without a name, the screens over every order of events, the view (Terms and
  Forget on the list only, not on a sentence screen, a card or the back of a
  card; the live region read once; focus kept; text only), a page start in
  every case above, the long name, and the content policy.
- The stand-in's own `test/friend-list.test.mjs` (C66's folder under `dev-tools/`, `npm test` there): the
  same start against the stand-in's engine: the list, the computer or sharing
  off at the first open and the cards coming by themselves, the agent going off
  and coming back while the list shows, no name, the link running out.
- `pnpm test:narrow` (`apps/friend-page/tests/narrow.mjs`): a 64-character
  name at 320 px in Chromium, Firefox and WebKit on every screen that shows it.

Windows: nothing the page runs is specific to an operating system. The
narrow-screen test runs on the CI Mac only, so Edge and Chrome on Windows are
not run, and its small static server (`tests/narrow.mjs`, which checks paths
with the platform's separator) has never run on Windows.
