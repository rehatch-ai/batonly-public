# C75 (#1645): the terms pages at /terms, /beta-terms and /privacy

Note text for the phase notes (part two gathers these at the end of the phase).

- **Built:** the friend's page project builds three more pages, each from one text file in `apps/friend-page/terms/`:
  the friend's terms at `/terms` (where C33's "Terms" link points, in a new tab), the Beta Terms at `/beta-terms` and the
  Privacy notice at `/privacy` (where the app's first-run screen links). They have no script, are light only (black on
  white even when the screen asks for dark), get the friend's page's headers (no cookie, nothing from other companies),
  link to one another where the text names them, and are checked at 320 px in three browsers (`pnpm test:terms`).
  [friend-page.md § The terms pages](../friend-page.md#the-terms-pages-c75) has the details.
- **The words:** Dee's final texts of 15 Dec, word for word; no builder wrote any of them. Settled: age 18 and Rehatch
  Inc of Alberta, Canada, with its postal address (Sam); hello@, abuse@, privacy@ (the Privacy Officer) and security@
  batonly.ai; the Pass-button line (Sam: yes, so Dee's sentences that rely on it stand). No sentence is open and no
  placeholder is left. Sam approved the three texts on 15 Dec 2026 (item 606), with Quebec kept out of the beta.
- **One value, one place:** each page's date is in `terms/release.json` under `dates` (one per page: `terms`, `beta-terms`, `privacy`; the day Sam approves that page's words); the
  relay's figures are in `scripts/deploy/production-relay/retention.json` (#280's numbers), checked against the relay's
  code, the production `relay.toml` and the backup script; the two bucket rules behind the file and safety copy figures
  are set by hand (#1646). The 12 months after which the relay removes the record of a computer with the app are true:
  #1666 (C77) is built (`app_cleanup.rs`, 365 days).
- **The release check:** `friend-terms-release.yml` fails a pull request into `main`, and a push to `main`, while
  `release.json` is not approved by a named person, an open point or open sentence is left, a text holds a marker or a
  placeholder word, or the app's terms version (`VERSION` in `apps/desktop/src-tauri/src/terms.rs`) is not the Beta
  Terms date (so every owner is asked again when the Beta Terms go live). It runs from the ops repository on our own machines, with no hosted
  fallback, and never for a fork's or Dependabot's pull request. A production build refuses the same draft by itself;
  only the `friend page` job in `ci.yml` may build production from it, to check the build.
- **C42's line:** the "Terms" link leads to the terms page of C75, and the page is not released while that page has no
  approved text (friend-page.md, The real address (C42)). The addresses the texts and the app name (`batonly.ai/terms`,
  `/beta-terms`, `/privacy`) are served by the main site's own terms pages; the friend page has its own copies at
  `pair.example`, and only `batonly.ai/pair` is redirected there (C42, friend-page-release.md; 30 Dec decision).
- **Open:** `release.json` `open_points`, what the texts promise and is not built yet: C36 #1437 and C53 #1454 (the
  Pass-button line, the changed-terms notice), C76 #1663 (its facts). C77 #1666 (the 12 months) is built and was taken out; so was "Erase for every friend" when Sam approved the wording of its
  outside-the-check clause (15 Dec: the app erases its own copy; OpenClaw's stored copy of a deleted conversation and
  Hermes's own records stay on the owner's computer, and the three pages say so). The release check fails until each
  open point is built and taken out. The app's `VERSION` is set to the pages'
  date in an app release. Also to make true before release: #1646 (the
  two bucket rules). Not decided here: whether `friend's terms approved` becomes a required
  check on `main` (a repository setting, Sam's).
- **C78 (#1667), the day a new version applies:** `terms.rs` of the app and of the connector each carry
  `EFFECTIVE_FROM` (a UTC day) and `PREVIOUS_VERSION` beside `VERSION`; an app test holds all three equal to the
  terminal's. Before that day an owner who accepted `PREVIOUS_VERSION` still stands (the backend starts, nothing is
  refused, nothing is asked, in the app and in the terminal); from that day only `VERSION` stands and both ask, as before.
  An owner who accepted `VERSION` early stands on both days; anyone on an older version is asked at once. To change the
  Beta Terms: set `PREVIOUS_VERSION` to the old `VERSION`, `VERSION` to the new one, `EFFECTIVE_FROM` to the day (7 days
  after the announcement mail), in both files, with `release.json` `dates['beta-terms']`. Now `EFFECTIVE_FROM` is the day of `VERSION` itself
  (15 Dec), so nothing changes today. The terminal's changed-terms prompt keeps leaving out Dee's middle sentence: it is
  only shown from the day, when the change has taken effect. A computer whose clock is set back before the day counts the
  previous version again; that is the owner's own computer and a refusal there protects no one.
