# The friend's page: build, checks and the test deploy

**Note:** the friend page workflows named below (`friend-...yml`) are not in this repository.

The page a friend opens from an invite link (Phase 2D, C29 #1430). Design note
part one, [N7](phase2d-note-part1.md#n7-trust-in-the-web-pages-code) (its own
address, the headers, who may deploy) and N13 (Svelte 5, Vite, the Rust core
in WebAssembly).

## Where things are

| What | Where |
| --- | --- |
| The page (Svelte 5, Vite, TypeScript) | `apps/friend-page/` |
| The core's WebAssembly binding (C30) | `apps/friend-page/core-wasm/`, a member of the root Cargo workspace |
| The built core the page imports (C30) | `apps/friend-page/src/lib/core/` |
| The addresses: the page, its relay, its file store, the two Pages projects, the `batonly.ai` `/pair` redirect | `apps/friend-page/deploy/targets.mjs`, the one place they are written |
| The response headers | `apps/friend-page/deploy/headers.mjs`, written into the build as `_headers` |
| Who may deploy (Question S4) | `apps/friend-page/deploy/DEPLOYERS` |
| The hand-started test deploy | `.github/workflows/friend-page-deploy.yml` |
| The release at the real address, roll back, the go-live steps (C42, #1443) | `.github/workflows/friend-page-release.yml`, [friend-page-release.md](friend-page-release.md) |
| What must be shown before the release (C42) | `apps/friend-page/deploy/go-live.json` |
| The zone redirect rules for `batonly.ai` (C42) | `apps/friend-page/deploy/redirect-rules.mjs` |
| The uptime check and the daily check of the live files (C42) | `.github/workflows/friend-page-uptime.yml` |
| The CI job | `friend page` in `.github/workflows/ci.yml` |
| The three terms pages (C75, #1645), one text file each, Dee's words, approved by Sam only: the friend's terms (`/terms`), the Beta Terms (`/beta-terms`), the Privacy notice (`/privacy`) | `apps/friend-page/terms/friend-terms.md`, `beta-terms.md`, `privacy-notice.md` |
| Their approval and their per-page dates | `apps/friend-page/terms/release.json` |
| The six moments and the line at the Pass button (C36, #1437); the terms' date it compares with is `dates.terms` above | `apps/friend-page/src/hands/` |
| Phones and computers, screen readers, the supported browsers and the too-old sentence (C41, #1442) | `apps/friend-page/src/devices/` |
| The relay's retention figures the pages show, the one place they are written | `apps/friend-page/terms/retention.json` |
| The release check of the pages | `.github/workflows/friend-terms-release.yml` (`node apps/friend-page/scripts/check-terms.mjs --release`) |

## The two addresses

- **production**, `https://pair.example`: the real address, released by
  hand with `friend-page-release.yml`, with the redirect from
  `https://batonly.ai/pair` (C42, [friend-page-release.md](friend-page-release.md));
  the main site keeps serving its own `/terms`, `/beta-terms` and `/privacy`
  pages. Not released yet.
- **test**, `https://batonly-friend-page-test.pages.dev`: a Cloudflare Pages
  project's own name, outside `batonly.ai`. A unit test fails if the test
  address is ever the real one, or any `batonly.ai` name. It talks to the
  staging relay (`wss://staging.example:2096`), whose files the relay
  serves itself.

Each build is for one address. Its relay and file store are the only other
hosts in the content policy's `connect-src` (besides `'self'`, from which the
page fetches the core's `.wasm` file, C30), and `src/lib/target.ts` gives them to the
page's code; nothing reads it yet, so today the two builds differ only in
`_headers` (C31 makes the relay connection use it).

## Build and checks

```sh
cd apps/friend-page
core-wasm/build.sh  # the protocol core's .wasm the page loads (never committed; Rust with wasm32-unknown-unknown)
pnpm install --frozen-lockfile
pnpm check          # types
pnpm test           # unit tests: headers against the note's table, the build checks, the live check
pnpm build          # both addresses; or: pnpm build test
pnpm exec playwright install chromium firefox webkit   # once
pnpm test:browser   # the built pages in three browsers, with a network log
pnpm test:narrow    # a 64-character owner name at 320 px, in three browsers (C33, C36)
pnpm test:terms     # the three terms pages from the build at 320 px, in three browsers (C75)
pnpm test:devices   # phones and a computer, the keyboard, a screen reader's tree, reduced motion, too old (C41); needs the test build
pnpm test:redirect  # an invite's fragment over the batonly.ai/pair redirect, in three browsers (C42); no build
node scripts/check-terms.mjs [--release]   # the terms pages alone; --release fails on a draft
```

`pnpm build` writes `dist/<target>/` (what is served, `_headers` included) and
`dist/<target>.SHA256SUMS` (not served), prints every file's SHA-256, and ends
with `build hash <target>: <sha256 of SHA256SUMS>`. Dependencies are pinned
by `pnpm-lock.yaml` and installed with `--frozen-lockfile`; the CI job builds
twice from scratch and fails unless the hashes are the same.

The build fails (`scripts/check-dist.mjs`) when:

- a file has a name Cloudflare Pages runs or reads as configuration
  (`_worker.js`, `functions/`, `_routes.json`, `_redirects`);

- `_headers` does not set exactly the page's headers, or does not remove the
  host's `Access-Control-Allow-Origin`;
- an HTML page has an inline script or style, an event-handler attribute, a
  `<meta http-equiv>`, or a `src` or `href` (quoted or not) that is not one of
  its own files (a terms page may also link to the other two, and to nothing
  else); a terms page (`terms.html`, `beta-terms.html`, `privacy.html`) is
  missing, has any script, or still holds a slot of its template;
- any file names another address, `//host` ones included (only the target's
  relay and file store, XML namespaces and Svelte's error links are allowed),
  uses `document.cookie`,
  `cookieStore`, a service worker, a worker, `eval`, `new Function` or
  `sendBeacon`, or makes a Trusted Types policy other than Svelte's;
- there is a source map or a kind of file a static page does not serve;
- the page's source uses `{@html}`, `innerHTML` and the like, makes a Trusted
  Types policy, or touches a cookie.
- a stylesheet of the page's source (`src/**/*.css`, not a test's) is left out
  of the build: every class it names must be in the built CSS. The page's own
  stylesheets are imported by `src/main.ts`, after `app.css`, in the order
  `tests/narrow/index.html` and `tests/devices/index.html` link them; those
  tests link the files themselves, so without this check they would pass on a
  page built unstyled.

`pnpm test:browser` serves each build over HTTPS on 127.0.0.1 with its
`_headers` (a throwaway self-signed certificate: the policy's
`upgrade-insecure-requests` sends WebKit to https even for the page's own
files) and, in Chromium, Firefox and WebKit, checks that every request goes to
the page's own origin, that nothing breaks the content policy, that the first
screen is drawn under `require-trusted-types-for`, that there is no cookie and
no service worker, and that the policy is in force (a fetch elsewhere is
refused and reported; raw HTML and a second Trusted Types policy are refused).

`pnpm test:narrow` (C33) serves the page's source (no build) on 127.0.0.1 and
draws every screen that shows the owner's name (the list of cards, its Forget
question, the one-sentence screens, a card and its pass button, the back of a
card, the table with the glove tags, the paused list and the six moments' table, C36) with a 64-character name, with spaces
and in one word, at 320 px in Chromium, Firefox and WebKit: no sideways
scroll, every line inside the screen, each glove tag inside its table, and the
name shown shortened with its ellipsis (`src/list/owner-name.mjs`). On a first card the terms line (C36)
stands directly under the slide's hint, above the card, centred, the hint's size and colour, on the screen, and is
the Pass button's description. It serves `terms/release.json` too: the terms' date is read from there.

`pnpm test:devices` (C41) draws a card's table from the source at 320, 375 and 412 px and at 1280 px in Chromium,
Firefox and WebKit: no sideways scroll, every button but the gaps inside the sentence at least 44 by 44 px, the
list's two small links 44 px each and apart, a card front taller than its face with no slide and no hint, boxes to type in at 16 px or more, the
keyboard alone (WebKit with Option-Tab), the accessibility tree, reduced motion, the slide by mouse (and by touch in
Chromium) and dark mode. It then opens the test build twice per browser: as a promised browser, and as one that
cannot make an Ed25519 key, which must show Dee's one sentence alone, fetch only the page's own files and leave the
link in the address bar; and as a new browser with WebAssembly switched off, which gets Dee's safety-setting sentence. The oldest browsers promised are N8's: Chrome, Edge and Android Chrome 137, Firefox 129,
Safari and iOS 17.0 (`src/devices/README.md`).

The owner stand-in check (`scripts/ci/check-stand-in-stays-out.sh`) runs on
both build outputs in CI and on the test build before every deploy.

### Trusted Types

Svelte 5 writes its compiled templates through one policy of its own,
`svelte-trusted-html`, which passes them through unchanged. The content policy
allows that name and no other (`trusted-types svelte-trusted-html`), so no
other code can make a policy; and since `{@html}` would send any string through
Svelte's policy, the build refuses it in the page's source.

### Cookies

The page never reads or sets a cookie, the build check refuses code that does,
and the live check fails on any `Set-Cookie` from the host.

## The test deploy

Started by hand only:

```sh
gh workflow run friend-page-deploy.yml --ref feature/phase2d-pass-a-card
```

1. **build** (GitHub-hosted, no credentials): refuses any ref but
   `feature/phase2d-pass-a-card` or `main` (N7), and anyone who started
   the run who is not in `deploy/DEPLOYERS`; runs the types, unit tests, two
   builds of the test address (hashes must match) and the stand-in check, puts
   the build hash and every file's hash in the run summary, and uploads the
   build.
2. **deploy** (environment `friend-page-test`, which holds the only
   credentials): checks `DEPLOYERS` again, checks every downloaded file against
   the build's SHA256SUMS and that nothing else is there, uploads with
   Cloudflare's `wrangler` (pinned by `deploy/wrangler/pnpm-lock.yaml`, metrics
   off, run from an empty folder so it picks up no `functions/` or
   `wrangler.toml`), then fetches every file back from the test address and fails unless
   each answers 200 with the build's bytes and exactly the page's headers, and
   no `Set-Cookie` or `Access-Control-Allow-Origin` (`deploy/check-live.mjs`).

`node deploy/check-live.mjs page test dist/test.SHA256SUMS` runs the same live
check by hand; `node deploy/check-live.mjs redirect` checks the `batonly.ai/pair`
redirect (a 302 with `Location` exactly the page's address, no cookie, no
script in its body; the old `pair.js` gone; no cookie for the whole domain on
the main site's home page), and checks the production page's own origin:
`/`, `/terms`, `/beta-terms` and `/privacy` carry the production headers and no
cookie, and an unknown path serves nothing outside the build. C42.

### Setting up the test deploy (Sam's, not done)

Nothing has been deployed and no account, project, token or environment has
been made. The workflow stops at "Credentials are there" until these exist:

1. A Cloudflare Pages project named `batonly-friend-page-test` (Direct Upload,
   production branch `main`). Pages names are global: if the name is taken,
   choose another and change `pagesProject` and `origin` in
   `deploy/targets.mjs`.
2. An API token that can only edit Cloudflare Pages (Account › Cloudflare
   Pages › Edit), and the account ID. Such a token reaches **every** Pages
   project in its account; it cannot be limited to one. So the test project
   belongs in a Cloudflare account that will never hold the real page, or the
   test token could put a page live at the real address. Which account is
   Sam's choice.
3. A GitHub environment `friend-page-test`, made with its rules **before** any
   secret is added (GitHub makes a referenced environment by itself, with no
   rules, on the first run): Sam as required reviewer; deployment branches
   `feature/phase2d-pass-a-card` and `main` only; then the secrets
   `CLOUDFLARE_API_TOKEN` and `CLOUDFLARE_ACCOUNT_ID`.

**One account for the maintainer and the bots (history).** When this was written, the bots worked through the maintainer's GitHub login (`sammyhuang`), so neither `DEPLOYERS` nor the environment's required reviewer could tell the maintainer from a bot. That only the maintainer starts or approves a deploy was a rule the bots kept, not one GitHub enforced.

## The terms pages (C75)

Three more pages are built with the friend's page, each from one text file in
`terms/`, Dee's words:

| Page | Text | Served at | Linked from |
| --- | --- | --- | --- |
| The friend's terms | `friend-terms.md` | `/terms` | C33's "Terms" link (a new tab, `rel="noopener noreferrer"`); the Beta Terms |
| The Beta Terms | `beta-terms.md` | `/beta-terms` | the app's first-run screen (`https://batonly.ai/beta-terms`, `apps/desktop/src-tauri/src/site.rs`) |
| The Privacy notice | `privacy-notice.md` | `/privacy` | the app (`https://batonly.ai/privacy`, `site.rs`); the friend's terms; the Beta Terms |

At build time `scripts/terms.mjs` reads each text, fills each
`{{relay.<name>}}` from `terms/retention.json`,
`{{release.last_changed}}` from that page's date in `terms/release.json`
(`dates`, one per page: `terms`, `beta-terms`, `privacy`; the day Sam approves
that page's words), and `{{open.<name>}}` from the
file's own block of open sentences, and writes the text into its page as
HTML: every character escaped, and only `h1`, `h2`, `p`, `ul`, `li`, `strong`,
and `a` where the text names `batonly.ai/terms`, `batonly.ai/beta-terms` or
`batonly.ai/privacy` (a link to that page on the same address). Bold in the
text stays bold on the page. Each file is a strict subset of Markdown;
anything else in it (another link, a table, code, a third heading level)
stops the build rather than showing wrongly. The pages have no script, are
light only and get the friend's page's own headers (`_headers`, one rule for
every path: `deploy/headers.mjs`): no cookie, nothing from other companies.
The host serves each without `.html`; the live check fetches them there.

The words are Dee's and only Sam approves them. The three texts are complete:
no sentence is open and no placeholder is left (a file may still hold a block
of open sentences at its top, each inside an `[Open: ...]` marker; none does
now). Sam approved the three texts on 15 Dec 2026 (item 606), and the privacy
notice corrections on 30 Dec 2026: `release.json` says `approved: true`, and
its `open_points` list what the texts promise and is not built yet; it is
empty now (C36/C53, C76, C77 and erase for every friend have been taken out).
While a point is left, or before Sam
approves, or while the app's terms version is not the Beta Terms date:

- `node apps/friend-page/scripts/check-terms.mjs --release` fails, and so does
  `friend-terms-release.yml`, which runs it on a pull request into `main` and
  a push to `main` (from the ops repository on our own machines, not by this repository's hosted CI; never for
  a fork's or Dependabot's pull request);
- `pnpm build production` refuses to start. Only the `friend page` job in
  `ci.yml` may build production from the draft (`FRIEND_PAGE_DRAFT_TERMS=allow`,
  to check the build); `scripts/ci/test_friend_terms_release.py` fails if any
  other workflow says so.

The release check also fails until the app's terms version (`VERSION` in
`apps/desktop/src-tauri/src/terms.rs`) is the Beta Terms date: when the Beta
Terms go live the app asks every owner again. The Privacy notice date does not
change the terms date, so a privacy correction alone asks nobody again. Changing `VERSION` is a change to the
app and goes out with an app release, together with the terminal's copy
(`VERSION` in `crates/batonly-connector/src/terms.rs`, C79): the app's test
`the_terminal_has_the_same_version` fails while the two differ.

The test address may show the draft.

`scripts/terms.test.ts` checks each figure of `retention.json` against what
the repository says: the relay's code and the file bucket's one extra day
(relay.md § Blobs) for the file figure. The production `relay.toml` and the
backup script's 3-day expiry for the safety copies are in the private
operations repository (R25), not here, so no test in this repository checks
the connection-record and safety-copy figures against them: whoever changes
them there changes `retention.json` here by hand. A change to the relay's code
fails the test until the figure, and the pages, change with it. The two bucket rules themselves are
set by hand on the production account, and nothing here can see them (#1646).
The record of a computer with the app (`app_device_record_after_last_connect_months`,
12) has no code to check against yet: the relay removes no such record by
itself until #1666 (C77) is built; until then the pages say what the relay
does not do, and they are not released.

## The real address (C42)

The release, roll back, the go-live steps and the checks after go-live are in
[friend-page-release.md](friend-page-release.md). In short:

- The "Terms" link leads to the terms page of C75. The page is not released
  while that page has no approved text: the production build,
  `friend-terms-release.yml` and the release workflow all refuse it.
- `https://batonly.ai/terms`, `/beta-terms` and `/privacy`, which the texts and
  the app name, are served by the main site itself; only
  `https://batonly.ai/pair` is redirected to `pair.example`.
- Zone settings must not change the page (no injected script, no cookie), and
  no other part of `batonly.ai` may set a cookie with `Domain=batonly.ai`.
- Cloudflare Pages answers an unknown path with `index.html`; the live check
  accepts that only when it is the build's own file with the page's headers.
