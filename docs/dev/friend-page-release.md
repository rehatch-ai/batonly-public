# The friend's page: releasing it at pair.example, rolling back, and the checks

**Note:** the friend page workflows named below (`friend-...yml`) are not in this repository.

C42 (#1443). The page itself, its build and its test address are in
[friend-page.md](friend-page.md); the decision behind the two addresses is
[N7](phase2d-note-part1.md#n7-trust-in-the-web-pages-code).

## The addresses

| Address | What answers |
| --- | --- |
| `https://pair.example/` | The friend's page and nothing else: the Cloudflare Pages project `batonly-friend-page` (`TARGETS.production` in `apps/friend-page/deploy/targets.mjs`), with this one custom domain |
| `https://pair.example/terms`, `/beta-terms`, `/privacy` | The three terms pages of C75, built with the page |
| `https://batonly.ai/pair` (also `/pair/`, `/pair.html`, and the same on `www.example`) | A plain `302` to `https://pair.example/`, with no cookie and no script: the link people share does not change, and the browser carries its `#` part over by itself |
| `https://batonly.ai/terms`, `/beta-terms`, `/privacy` | Served by the main site itself; not redirected (the friend's page also has its own copies at `https://pair.example/terms`, `/beta-terms` and `/privacy`). The texts and the app keep naming the `batonly.ai` addresses |

The `/pair` redirect is written once, `SITE_REDIRECTS` in `deploy/targets.mjs`.
`node apps/friend-page/deploy/redirect-rules.mjs` prints it as a Cloudflare
Single Redirect rule for the `batonly.ai` zone. The rule answers before the
main site's Pages project (`batonly-site`) is reached, so its old `/pair` page
(`pair.html` and `pair.js`, which handed the link to the app by `batonly://`)
is never served at `/pair`. Only `/pair` is redirected (30 Dec decision): the
main site keeps serving its own `/terms`, `/beta-terms` and `/privacy` pages.

The page never hands a link to an app: the build fails if any of its scripts
names the `batonly:` scheme (`scripts/check-dist.mjs`; an HTML page may link
only to its own files already). The check errs on the side of failing: a
minified `{batonly:1}` would fail the build too. A person with the app who taps a
link gets the page in the browser like everyone else. To use a link in the app
they paste it into "Use a friend's agent" (C53) without opening it first,
because a link used in a browser cannot be used in the app as well. A link made
by an older build is refused on the page with C5's sentence (`badLink`,
[C67 notes](phase2d-notes/c67-engine.md)), never half-accepted.

## Who may release

Only Sam (Question S4, 14 Dec 2026): `apps/friend-page/deploy/DEPLOYERS`, and
Sam as the required reviewer of the GitHub environment `friend-page-production`,
which holds the only credentials. The bots work through Sam's GitHub login, so
GitHub cannot tell them apart from Sam: that a bot never starts or approves a
release is a rule the bots keep, not one GitHub enforces
([friend-page.md](friend-page.md), "One account for Sam and the bots").

## A release

```sh
gh workflow run friend-page-release.yml --ref main
```

`.github/workflows/friend-page-release.yml`, started by hand only:

1. **build** (GitHub-hosted, no credentials): refuses any ref but `main` and
   anyone not in `DEPLOYERS`; refuses while a go-live gate is open
   (`node deploy/go-live.mjs`, below); builds the core, runs the types and the
   unit tests, runs the terms' release check (`check-terms.mjs --release`:
   approved, no open point, the app's terms version is the pages' date), builds
   the production page twice from scratch and fails unless the two
   `SHA256SUMS` are the same, runs the owner stand-in check, and puts the
   commit, the build hash and every file's hash in the run summary.
2. **deploy** (environment `friend-page-production`, after Sam approves it):
   checks `DEPLOYERS` again, checks every downloaded file against the build's
   `SHA256SUMS` and that nothing else is there, uploads with the pinned
   `wrangler` from an empty folder, then fetches every file back from
   `https://pair.example` and fails unless each answers 200 with the build's
   bytes, exactly the page's headers, and no `Set-Cookie` or
   `Access-Control-Allow-Origin` (`deploy/check-live.mjs page`). Once
   `BATONLY_FRIEND_PAGE_LIVE` is `true` it checks the `/pair` redirect too.

**How a build is checked against its hash.** The build hash is the SHA-256 of
the build's `SHA256SUMS`, which lists every served file's SHA-256. Anyone can
rebuild a commit (`core-wasm/build.sh`, `pnpm install --frozen-lockfile`,
`pnpm build production`) and compare `dist/production.SHA256SUMS` with the
run's summary: the build is reproducible, which CI checks on every change. The
live check compares what the address serves, byte for byte, with that list.

**After each release** the run's artifact (`friend-page-production`, kept 90
days) is the reference of the daily check: it compares the live files with the
`SHA256SUMS` of the latest successful release run. So release at least once
every 90 days, or the daily check fails for want of a reference.

## Roll back

Run the release again with an earlier commit of `main` that was released before
(its run is in the workflow's history). The workflow refuses a commit that is
not on `main`, one whose own `go-live.json` still has an open gate (so never
one from before the first release, whose own checks are older), and one for
which no run of the workflow ended in success: each run is named
`Friend page release <commit>`, and `deploy/released.mjs` looks for that name
through GitHub's API with the run's own token (`actions: read`). If the runs
cannot be read, the roll back stops:

```sh
gh workflow run friend-page-release.yml --ref main -f commit=<40-character commit>
```

The gates, `DEPLOYERS` and the upload tool come from `main`'s head; the page is
built from that commit with that commit's own tests and checks, twice, and
checked live as any release; its run becomes the daily check's reference.

When the page must change back faster than a build takes, Sam
can promote the previous deployment in the Cloudflare dashboard (Workers &
Pages, `batonly-friend-page`, Deployments, Rollback). Then run
`node apps/friend-page/deploy/check-live.mjs page production <that build's SHA256SUMS>`
by hand, and then release that same commit with the workflow, so that the
daily check's reference matches what is live.

## The checks after go-live

`.github/workflows/friend-page-uptime.yml`, off until the repository variable
`BATONLY_FRIEND_PAGE_LIVE` is `true`:

- every 30 minutes: `https://pair.example/` answers 200, and the `/pair`
  redirect (at `/pair`, `/pair/` and `/pair.html`) is a plain `302` to the
  page, with no script and no cookie; the main site's old `pair.js` is not
  served; the main site's home page sets no cookie for `Domain=batonly.ai`
  (one that would reach the page's address, N7); the page's own origin
  answers `/terms`, `/beta-terms` and `/privacy` with the production headers
  and no cookie, and an unknown path serves nothing outside the build;
- once a day (and on a run by hand): every live file is the build of the
  latest successful release run, with the page's headers. The workflow reads
  that run's artifact with its own token (`actions: read`).

A failure opens or updates one issue labelled `ops:friend-page`; the first
check that passes closes it. Both checks are plain HTTPS requests from GitHub's
own workflows: no secret, no server of ours.

## When a check fails

- **The page or a redirect does not answer** (an outage): look at Cloudflare's
  status and the zone's redirect rules; a release that left the page broken is
  rolled back as above.
- **A file, a header or a cookie is not the released build's**: treat it as a
  security incident ([incident-response.md](../security/incident-response.md)).
  The page may have been changed by whoever controls the host, the zone or the
  credentials (N7, "What is still trusted"). Roll back to a released commit,
  read the Cloudflare account's audit log and the release workflow's runs, and
  tell Sam.

## Go-live, once, in this order

These steps wait until the phase is ready to go live, and only Sam puts the
page live (Steerer, 15 Dec). Steps on Sam's own accounts (Cloudflare, GitHub
settings, mail) go to Steerer first, not to Sam; Steerer decides who does each
and when. Nothing below has been done.

1. **The Pages project.** `batonly-friend-page`, Direct Upload, production
   branch `main`, with `pair.example` as its only custom domain. An API
   token that can edit Cloudflare Pages reaches **every** Pages project in its
   account, the main site's `batonly-site` included, and the test token must
   never reach this one ([friend-page.md](friend-page.md), "Setting up the test
   deploy"). Which account holds it is Sam's choice. If the name is taken,
   choose another and change `pagesProject` in `deploy/targets.mjs`.
2. **The zone settings on `pair.example`**: Email Obfuscation, Rocket
   Loader, Web Analytics' automatic script, Zaraz and anything else that
   injects script stay off, as does any bot feature that sets a cookie. No part
   of `batonly.ai` sets a cookie with `Domain=batonly.ai`.
3. **The GitHub environment `friend-page-production`**, made with its rules
   **before** any secret is added: Sam as required reviewer, `main` as its only
   deployment branch; then `CLOUDFLARE_API_TOKEN` and `CLOUDFLARE_ACCOUNT_ID`.
4. **The go-live gates**, `apps/friend-page/deploy/go-live.json`. Each is
   marked done, with where its evidence can be seen, by a pull request Sam
   approves:
   - mail to `security@batonly.ai` reaches Sam and Steerer;
   - mail to `privacy@batonly.ai` (the Privacy Officer address on the privacy
     page), `hello@batonly.ai` and `abuse@batonly.ai` each reaches Sam;

   each shown by a test message from an outside address; and
   - the C67 test "a card passed from the page reaches the relay sealed"
     (`apps/friend-page/tests/engine-e2e.mjs`) passes on the commit to be
     released: the friend's terms say cards travel locked, which is true only
     once it holds (Dee, 15 Dec).
5. **The terms pages** pass their release check: Sam's approval, no open
   point, and the app's terms version the same as the pages' date
   ([friend-page.md](friend-page.md), "The terms pages (C75)").
6. **The release**: `gh workflow run friend-page-release.yml --ref main`.
7. **The zone redirect, `/pair` only, in one step**: the rule from
   `node apps/friend-page/deploy/redirect-rules.mjs`, as the
   `http_request_dynamic_redirect` phase of the `batonly.ai` zone. The main
   site keeps serving its own `/terms`, `/beta-terms` and `/privacy` pages and
   gets no redirect for them (30 Dec decision). A PUT of that phase replaces
   all its rules, so any rule the zone already has is added to the list first.
8. **The old pair page leaves the main site**: a change to `batonly-site`
   removes `pair.html` and `pair.js` (the zone rule already stops them being
   reached at `/pair`). Then
   `node apps/friend-page/deploy/check-live.mjs redirect` must pass; it fails
   while `pair.js` is served. It checks the redirect's status code and
   `Location` exactly, and that it sets no cookie and its body holds no
   script. Any other body is accepted: Cloudflare's documentation of Single
   Redirects
   ([settings](https://developers.cloudflare.com/rules/url-forwarding/single-redirects/settings/))
   says what the status code and the `Location` header are and says nothing
   of the body, so an empty one is not promised (Steerer, 15 Dec).
9. **Switch the checks on**: set the repository variable
   `BATONLY_FRIEND_PAGE_LIVE` to `true`, and run
   `gh workflow run friend-page-uptime.yml` once.
10. **Open a fresh invite link** on a phone and on a computer: each lands on
    `https://pair.example/` with the page, never the old page that asked to
    install the app. Note both on #1443.

## What the repository cannot see

The checks here see what the addresses serve. They cannot see the zone's
settings, who holds the Cloudflare account or the tokens, or where mail to the
four addresses goes; those are the go-live steps above and Sam's accounts.
The redirect test in CI (`pnpm test:redirect`) shows that Chromium, Firefox and
WebKit keep a link's `#` part over a `302` and that neither server sees it; the
phone and computer of step 10 show it on the real addresses.
