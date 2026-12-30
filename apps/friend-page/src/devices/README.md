# Phones and computers, screen readers, supported browsers (C41, #1442)

What the friend's page does so it works on a phone and on a computer, with the keyboard alone and with a screen reader,
and what a browser too old for it gets. Plain JavaScript modules and CSS, no packages, nothing the page's content
policy forbids (`test/policy.test.mjs`).

| File | What it does |
| --- | --- |
| `strings.mjs` | Dee's words for C41: the too-old sentence (`TOO_OLD`) and the safety-setting sentence (`SAFETY_SETTING`), 15 Dec. None open |
| `browser-check.mjs` | `browserFits(document)`: the first thing the page's script does; `missingFeatures(window)`; `tooOldKind(missing)`; `OLDEST` |
| `too-old.css` | Shows the sentence in `index.html`: by CSS alone in the oldest browsers, else on the check's word |

## Supported browsers

The oldest browsers the page promises are design note part one's, N8 (C1's check of the browsers' cryptography,
#1402): **Chrome, Edge and Android Chrome 137, Firefox 129, Safari and iOS 17.0.** The page's device key is an Ed25519
WebCrypto key it cannot copy; older browsers cannot make one, and there is no fallback.

A browser that is too old gets Dee's sentence and nothing else: "This browser is too old to open your friend's agent.
Update it, or open the same link in a newer browser or on another device." It is plain text in `index.html`, so:

1. **No script needed.** `too-old.css` hides it only in a browser that has `:has()` and `contain-intrinsic-size: auto`
   (every promised browser has both; Safari before 17 lacks the second). An older browser shows it whether or not it
   can run the page's modules.
2. **The check.** In a browser that passes that gate, `src/main.ts` awaits `browserFits(document)` before it draws
   anything. It tries what the page needs: WebAssembly, `inert`, `:has()`, container units, `contain-intrinsic-size:
   auto`, and making a non-extractable Ed25519 key (made and dropped; nothing is kept; one not made within 5 seconds
   counts as missing, so a browser that never answers gets the sentence, not a blank page). If anything is missing it marks
   `<html data-too-old="...">`, the sentence shows, `#app` is hidden, and the page is not drawn.
3. **A safety setting, not an old browser** (Dee's case (a), 15 Dec). The page can tell the two apart: a browser that
   makes the Ed25519 key is at or above the floor, so if WebAssembly is all it lacks, a setting has switched it off
   (an iPhone in Lockdown Mode). That browser gets, in place of the too-old sentence: "This browser can't open your
   friend's agent, because a safety setting on this device switches off something the page needs. Open the same link
   on another device." Neither sentence tells the person to turn the setting off.

**The link is not used up.** The too-old page reads no link, connects to nothing and passes nothing; a link is spent
only by a card passed (`docs/protocol/invite.md`, "What counts as passing a card"). The link also stays in the address
bar (only the drawn page clears it, `list/page.mjs`), so it can be opened in a newer browser. `tests/devices.mjs`
checks it in three browsers: only the page's own files are fetched, no WebSocket, no `.wasm`, the address unchanged.

C67 (wiring the real engine): keep `browserFits` the first thing `main.ts` does, before anything is drawn or opened
(`test/too-old.test.mjs` checks the line).

## What the rest of C41 changed elsewhere

- **Screen readers** (`hands/announce.mjs`): each moment is announced by the words already on screen, in one polite
  live region: the heading, the line under the card, the slip and the agent's question ("Sam's agent has it. You can
  close this page. ..."). The line under the card is no longer a live region of its own. When focus has just moved to
  the heading, the region says the rest. Nothing is announced when a card is first opened.
- **The card turned over** (`glove/pass-view.mjs`): the face not up is `inert` and `aria-hidden`, so the back is read
  in place of the front.
- **Real fingers** (decided 15 Dec): every button that is not a gap inside the sentence takes a finger over at least
  44 by 44 CSS px, the usual phone size (`card.css`, `hands.css`, `forget.css`). On the list, "Terms" and "Forget this
  browser" keep their small grey type; only their areas grow to 44 px, and the two never overlap (Dee; `list.css`).
- **A refused pass** (Dee, 15 Dec): the card comes back to the friend's hand with the cause on the pale red slip, the
  slip a not-done card has (`hands/moment.mjs`, `refusalSlip`); with no cause the table knows: "Sam's agent didn't take
  this card, and the page can't tell why." The slip is announced once, when it appears, and goes with the next pass.
- **A front taller than its face** (Dee, 15 Dec): one finger scrolls the card, the slide is off and "or slide the card
  up" is not shown; the Pass button stays. A front that fits keeps both. Measured after every draw of the card
  (`hands-view.mjs`, `checkFit`; `pass-view.mjs`, `setSlide`; `card-view.mjs`, `setSlideHint`). A slide by touch started on the card's face now passes (`glove.css`): the face and the
  card drawn in it are scroll boxes, which decide their own `touch-action`, so a phone took the slide for a scroll and
  cancelled it. Two fingers still zoom (`touch-action: pinch-zoom`).
- **Light only** (`app.css`, `index.html`): `color-scheme: light`, black on white, also in a phone's dark mode.
- **Contrast** (`test/contrast.test.mjs`): the purple `#5546e8` on white is 6.1:1; the tag names 4.8:1 to 6.4:1; the
  hint's grey 7.0:1; black on the pale red slip 17.9:1. Each is read from where it is set and checked against 4.5:1.

## Tests

- `node --test "apps/friend-page/src/devices/test/*.test.mjs"`: the words, the sentence in `index.html`, the CSS gate
  and the check agreeing, `main.ts` checking first, contrast, light only, the content policy.
- `node --test "apps/friend-page/src/hands/test/announce.test.mjs"`: what a screen reader is told, moment by moment.
- `pnpm build test && pnpm test:devices` (`tests/devices.mjs`): in Chromium, Firefox and WebKit, at 320, 375 and 412
  px and at 1280 px: no sideways scroll, buttons at 44 px, the list's two links (44 px, not overlapping, small type),
  the Forget question, a tall front (no slide, no hint, scrolled by touch in Chromium), text boxes at 16 px or more;
  the keyboard alone (in WebKit with
  Option-Tab, as Safari users do); the accessibility tree (gloves hidden, gaps named "3-day, change", the Pass button
  described by the terms line in Chromium, the back read in place of the front); reduced motion; the slide by mouse,
  and by touch in Chromium; dark mode; and the built page in a browser made too old and in one with WebAssembly off.

Not tried here: a real finger on a real phone, and the iPhone Simulator and the Android emulator. Sam passes his one
card by sliding it on a phone with a home bar before the merge into `develop` (the maintainer, 15 Dec).

Windows: nothing here is specific to an operating system.
