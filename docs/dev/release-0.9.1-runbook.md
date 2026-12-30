# Release 0.9.1 (private beta, guided setup): runbook and rehearsal

**History.** This runbook was written for the old repository, which is now archived. Its commands name that repository.

Written 2026-12-08 from the v0.9.0 run (release run 47850707644, tag run, all jobs green in about 27 minutes), the dry runs on `release/beta` (47850625388, 47737003094) and [releases.md](releases.md). Nothing here has been run for 0.9.1. The 0.9.1 notes and the invite text are in [beta.md](beta.md#release-notes-for-091-and-the-tester-invite-draft-guided-setup).

**Who does what.** *Session* means the steering or builder session, which can open pull requests and read runs. *Sam* means the owner: only he can push a `v*` tag (tag ruleset), publish a draft, and decide on the download page host and the invite list. A session never pushes a tag, publishes a draft or runs **Publish update** without Sam's yes for that step.

**Where things stand (8 Dec).** `release/beta` is at the v0.9.0 commit (it holds `0.9.0` version numbers); the phase branch (`feature/phase2b-guided-setup`) is 100 commits ahead and carries `0.1.0`. `v0.9.0` exists only as a **draft** in this repository: it was never published and **Publish update never ran**, so `batonly-releases` has no beta release, no `beta` feed release and no stable release. Notarization is already proven (the v0.9.0 run's `desktop (macos-universal, signed + notarized)` and `sign + notarize (macOS)` jobs passed). So 0.9.1 is the first release any tester can install, and nobody is on 0.9.0 through the updater; see R7.

Read-only helper for R0, R2 and R3: `scripts/release/preflight.sh` (`compare`, `versions <ref> <X.Y.Z>`, `tag <vX.Y.Z>`). It changes nothing.

## R0. Compare `release/beta` with the phase tip (session, read-only)

Run `scripts/release/preflight.sh compare`. On 8 Dec it shows:

- `release/beta` has 4 commits the phase branch does not: the `0.9.0` version commit (`Cargo.toml`, `Cargo.lock`, `apps/desktop/package.json`), that version PR's own merge, and the develop sync with its merge. The output on 8 Dec was `100 commits ahead, 4 on release/beta`, `versions origin/release/beta 0.9.0: ok`, `tag v0.9.0: ok: a beta tag`; compare yours with it. The sync PR must keep their effect: **version stays `0.9.0` until R2**, never `0.1.0`.
- Outside `crates/`, `apps/` and `docs/`, the files that differ are `.github/workflows/release.yml`, `Cargo.lock`, `Cargo.toml`, and in `scripts/release/` `build-desktop.sh` and two tests (the desktop app now carries the `batonly` program: [releases.md](releases.md)). The phase branch's copies are the ones to ship; the rehearsal in R1 proves them.
- Check the Hermes template fingerprint, as [Cutting a release](releases.md#cutting-a-release) asks: `git diff v0.9.0 origin/feature/phase2b-guided-setup -- crates/batonly-connector/src/runtime/hermes/instances/template_fingerprint.rs`. On 8 Dec it is empty (unchanged). If it is not empty, stop: each change needs its note on how 0.9.0 copies still pass.
- **The guided setup is really in the build.** The 0.9.1 notes promise it, so before R1 check: G8 (#1178) is merged, both front-end adapters (`apps/desktop/src/lib/shareSetupApi.ts`, `shareFlowApi.ts`) call the real commands and are not mocks, and no `not_built` is left in `apps/desktop/src-tauri/src/share_setup.rs` (`grep -c not_built` says 0). On 8 Dec at the phase tip `1d5a1cbb` they were not: shipping then gives testers a wizard that finds nothing. If any is missing, stop and say so.
- Check the phase branch is what Sam wants shipped: its open items are closed or listed in the notes, and the phase tip's `ci.yml` is green (a step to do now, not a fact).

**Rollback:** nothing was changed.

## R1. Sync PR into `release/beta` (session; merge by Sam or on his word)

1. Branch `sync/phase2b-into-release-beta` from `origin/release/beta`, then `git merge origin/feature/phase2b-guided-setup` (a merge commit, never a rebase: it is how v0.9.0's sync went).
2. Conflicts are expected in `Cargo.toml`, `Cargo.lock` and `apps/desktop/package.json` (`0.9.0` against `0.1.0`). Keep `0.9.0` in all three; take every other `Cargo.lock` change from the phase branch (new dependencies). Run `scripts/release/preflight.sh versions HEAD 0.9.0`.
3. Gates before pushing: `cargo fmt --all -- --check`, the CI clippy line, tests of the touched crates, `python3 -I scripts/release/test_release_*.py` (the channel test needs `minisign`), the desktop front-end gates.
4. PR into `release/beta`. CI runs the required checks of the "release branches" ruleset (`fmt`, `cargo-deny`, `protocol-spec`, `clippy + test` on four runners, `desktop UI`). Merge with a merge commit when all are green. Do not merge `release/beta` back into the phase branch or `develop`.
5. The merge is a push to `release/beta` that touches the build, so it starts a **beta dry run** on its own (no secrets, nothing published, about 35 minutes). Wait for it: it is the rehearsal. Green means `plan` says `channel=beta`, `reproducibility check` passes and `package` verifies the bundle. For the Linux runners the hosted path: `gh workflow run release.yml --ref release/beta -f hosted=true -f channel=beta -R sammyhuang/batonly` (without `-f channel=beta` a manual run rehearses stable). It uses paid hosted minutes, so ask Sam first.

**Rollback:** until the PR merges, close it. After it merges, `release/beta` takes pull requests only and no force push: revert with a PR (`git revert -m 1 <merge>`). Nothing is signed or published at this step.

## R2. Bump to 0.9.1, only on `release/beta` (session; merge as in R1)

1. Branch from `release/beta` after R1. Change the version in the three files that carry it: `Cargo.toml` (`[workspace.package] version`), `Cargo.lock` (the workspace crates' own entries, the ones with no `source`; run it after editing `Cargo.toml`, then `cargo check --locked` and `preflight.sh versions` to verify; `--locked` alone only refuses a stale lock, so never hand-edit the lock) and `apps/desktop/package.json`. The Tauri config has no version of its own (it follows `Cargo.toml`). Nothing else changes.
2. `scripts/release/preflight.sh versions HEAD 0.9.1` must say `ok`. The same check, for the tag, is done by the workflow's `plan` job: it refuses a tag that does not equal `workspace.package.version`.
3. PR into `release/beta`, merge on green. **Never put this commit on `main` or `develop`**: a commit on both branches is refused by `plan`, and one only on `main` would build as stable ([releases.md](releases.md#owner-actions-for-the-beta-channel)).
4. The merge starts another beta dry run (it touches `Cargo.toml`). Wait for green: this run is on the exact commit that will be tagged.

**Rollback:** a revert PR into `release/beta`. No tag exists yet.

## R3. Tag (Sam)

1. `git fetch origin`, then `scripts/release/preflight.sh compare` once more: `release/beta` has no commit nobody looked at since the green dry run.
2. Sam tags the commit that R2 made (`<sha>`): `git tag -s v0.9.1 -m "Batonly v0.9.1" <sha> && git push origin v0.9.1`. Only a repository admin can create a `v*` tag.
3. Check: `scripts/release/preflight.sh tag v0.9.1` says `ok: a beta tag` (on `release/beta`, not on `main`, version equal).

**Rollback:** before the signed run has made a draft, cancel the run (Actions → the run → Cancel) and delete the tag (`git push origin :refs/tags/v0.9.1`; Sam, admin). A tag that has run is not reused: if the run signed anything, drop the draft (R5) and cut `v0.9.2`. Version numbers are used once.

## R4. The signed run (starts by itself on the tag push)

- **Workflow:** `Release` (`.github/workflows/release.yml`), mode release, started by the tag push. There are no inputs. Environment `release` (secrets: the six Apple secrets and `RELEASE_MINISIGN_SECRET_KEY`, all set) is reachable only from `v*` tags. No approval pause (free plan).
- **Green looks like** (v0.9.0's run): `plan` (prints `channel=beta`), `build` on macOS, Linux and Windows, `rebuild (linux-x86_64)`, `reproducibility check`, `desktop` for Linux and Windows and `desktop (macos-universal, compile)`, then `sign + notarize (macOS)` and `desktop (macos-universal, signed + notarized)`, then `package` and `sign SHA256SUMS + draft release`. The two ad hoc dry-run jobs show as skipped. In the `desktop (macos-universal, signed + notarized)` log: notarization says `Accepted` for the `.app` and the `.dmg`, `stapler validate` succeeds, `spctl` reports `Notarized Developer ID`, and the signing step finds `arm64` and `x86_64` in `Contents/MacOS/batonly`.
- **Time:** about 30 minutes (v0.9.0: 27 minutes). Watch it for the first 10; the macOS jobs are the ones that fail late.
- **If a job fails:** read it, do not re-run to get green without knowing why. Re-running only failed jobs keeps the earlier `plan` output. A failure before `sign SHA256SUMS + draft release` leaves no draft: fix on `release/beta` (R1/R2 style) and tag `v0.9.2`; delete the failed tag and any draft first.

**Rollback:** nothing is public. Delete the run's draft, and the tag if you will not reuse the number (you will not).

## R5. Download and verify the draft (session prepares, Sam decides)

The draft is in this private repository, titled `Batonly v0.9.1 (beta)` and marked a pre-release. A draft without `(beta)` means the build is stable: do not publish it ([releases.md](releases.md#owner-actions-for-the-beta-channel)).

Into an empty folder, `gh release download v0.9.1 -R sammyhuang/batonly` (the files listed in v0.9.0's draft: three command-line archives, `Batonly_0.9.1_universal.dmg`, `Batonly_0.9.1_universal.app.tar.gz`, `Batonly_0.9.1_x64_en-US.msi`, the AppImage and `.deb`, a `.sig` for each update package, `desktop-channel-windows.txt`, `latest-beta.json`, `SHA256SUMS`, `SHA256SUMS.minisig`, `minisign.pub`). Then:

1. **Checksums and signature.** `minisign -Vm SHA256SUMS -p minisign.pub`; the trusted comment must read `batonly v0.9.1 <40-hex commit> beta timestamp:<t>` with the tagged commit. `shasum -a 256 -c SHA256SUMS` (all listed files present). `minisign.pub` equals `scripts/release/minisign.pub` at the tag (key ID `D18D30DE150034F6`).
2. **Update packages.** `python3 -I scripts/release/verify-release.py` is what Publish update runs; the release job already ran it. To check by hand that each `.sig` carries `version:0.9.1` and `channel:beta`, read its trusted comment (`minisign -V -x <file>.sig -m <file> -p minisign.pub`).
3. **macOS notarization.** On a Mac that has not seen the build, mount the `.dmg`: `spctl -a -t open --context context:primary-signature -v Batonly_0.9.1_universal.dmg` says `accepted` / `Notarized Developer ID`; `xcrun stapler validate` on the `.dmg` and the `.app` succeeds; `codesign -dv --verbose=4` on the `.app` shows the hardened runtime and the team identifier; `lipo -archs` of `Contents/MacOS/batonly` shows both `x86_64` and `arm64`; `plutil -extract LSMinimumSystemVersion raw Batonly.app/Contents/Info.plist` prints `13.0` (the release test reads only the configuration; stop if it differs). Seen once on an unsigned dry-run build: release run 48197735522 of #1301 (head `fbb65d16`), `Batonly.app/Contents/Info.plist` inside the `.app.tar.gz`, says `13.0`. Drag the app to Applications, open it: no Gatekeeper block.
4. **Windows `.msi`.** Unsigned in the beta, so SmartScreen says unknown publisher: expected, and the invite says so. On a clean Windows machine install it and check that the app starts, that `batonly.exe` and `batonly-connectorw.exe` are in the install folder (the build does not check that the `.msi` holds them), and that `desktop-channel-windows.txt` says `update_channel: beta`.
5. **Linux CLI.** Unpack `batonly-0.9.1-linux-x86_64.tar.gz`; `./batonly --version` prints `batonly 0.9.1`. Linux has no guided setup, by design.
6. **Terms.** If this release changes the terms version (`terms::VERSION`), its notes must say so, and that a share set up earlier keeps serving until it is turned off (G14A2-5: the owner decides before such a release).
7. **Notes.** Paste the 0.9.1 notes from [beta.md](beta.md) into the draft, after checking each line against the build (the "Check against the build before use" list there).

**Rollback:** do not publish; delete the draft. A published draft in this private repository is visible only to the repository's collaborators (Sam), and **Publish update** (R7) is what reaches testers, so R6 is also still reversible.

## R6. Publish the draft (Sam)

**Publish only after the G18 passes (Mac and Windows) are recorded on #1190** (`g18-mac-pack.md`, `g18-windows-pack.md`). The one draft holds every platform, and nothing in the workflow checks this.

Releases → the draft → Publish release (keep "pre-release" ticked). This only makes it final in the private repository: nobody outside it sees it, and no app updates yet.

**Rollback:** edit the release back to a draft, or delete it (the tag stays; the number is used).

## R7. Publish update, beta channel (Sam says yes; session may start it)

1. `gh workflow run publish-update.yml --ref main -f tag=v0.9.1 -f channel=beta -R sammyhuang/batonly`. It must run from `main`, uses environment `publish-update` (`RELEASES_REPO_TOKEN`, no signing secrets), and uses `main`'s copy of the workflow, scripts and `minisign.pub` (**check first:** `main` holds the tooling brought there before v0.9.0, not this phase's changes to `release.yml`, `verify-release.py` and the desktop program. Run `git diff origin/main origin/release/beta -- .github/workflows/publish-update.yml scripts/release/verify-release.py scripts/release/keyset.py scripts/release/updater.py`: on 8 Dec it is empty on `main`, `release/beta` and the phase tip; if that changes, bring the files to `main` first, the usual way, without a version change). Inputs `rotation` and `retired_signing` stay off. (superseded 27 Dec 2026: see the note at the top of [releases.md](releases.md))
2. What it does: checks the tag is on `release/beta` and newer than the feed (none yet) and than the latest stable (none yet); copies exactly the verified files to `rehatch-ai/batonly-releases` as a **pre-release** `v0.9.1`, never "latest"; creates the fixed `beta` release on first use and puts `latest-beta.json` on it; checks that GitHub's "latest" did not change. If it stops halfway, run it again with the same inputs ([If a beta publish stops halfway](releases.md#if-a-beta-publish-stops-halfway)). Its first `gh release create` also needs the token's actor on the tag ruleset's bypass list for `v*` and `beta`: the first time, that is the likely stop.
3. **What testers see.** The app asks `https://releases.example/latest-beta.json` first, then GitHub's `…/releases/download/beta/latest-beta.json`. A 0.9.1 beta app finds no newer version and shows nothing. A 0.9.0 beta app (only a person who took the 0.9.0 files by hand from the draft; no one is known to) shows the update banner within 15 seconds of starting or 6 hours of the last check, and "Install and restart" downloads, verifies the signature against the key built into 0.9.0, and installs. After that, a connector service started from the app is stopped before the install, written again for the new program and started after (the update behaviour of #1208). A stable-channel app never sees it.
4. Check afterwards: `gh release list -R rehatch-ai/batonly-releases` shows `v0.9.1` and `beta` as pre-releases and nothing marked Latest; `curl -sIL https://github.com/rehatch-ai/batonly-releases/releases/download/beta/latest-beta.json` answers 200; `batonly update --check --channel beta` from a 0.9.0 CLI (if one exists) offers 0.9.1.

**Rollback:** the feed moves only forward and a published release is not deleted lightly (testers may have it). To stop new updates: the beta release's `latest-beta.json` can be replaced only by a newer version, so ship `v0.9.2`. If the run failed before creating the release, a rerun is safe; if a draft is left in `batonly-releases`, delete it and rerun. If GitHub's "latest" changed, run the command the run's message gives at once.

## R8. Invite (Sam owns the host and the list; session writes the words)

- **Tester wording:** the invite text and release notes of G17 in [beta.md](beta.md#release-notes-for-091-and-the-tester-invite-draft-guided-setup). Wording was reviewed by a fresh reviewer; Sam is not asked to read it. Check the button labels against the verified build first, and that the guided setup is real (R0's check, again on the tagged build).
- **Download page.** After R7: `minisign -Vm SHA256SUMS -p minisign.pub`, then `python3 scripts/release/download-page.py v0.9.1 SHA256SUMS site/` (session). **Sam** picks the host and address and publishes `site/` there. Suggested: Cloudflare Pages with a Cloudflare Access allow list of tester emails. The list is personal data: in Access only, never in this repository, an issue or a comment. Until Sam has chosen a host, send the files from the release by hand.
- **Who is invited first:** Sam decides. One tester on each of macOS and Windows first is the cheap way to see a real install and the "Share an agent" flow before the rest.
- **After invites:** if G22a and G22b are in the build when this runs, testers' vitals arrive only if they turn the switch on, and the owner's summary is `batonly-relay vitals`; otherwise drop this line (at the 8 Dec tip neither is merged).

**Rollback:** remove a tester from the Access list; take the page down. Installed apps keep working. A bad build is answered with `v0.9.2` and a new R4 to R7, not by deleting `v0.9.1`.

## One-page order

| Step | Who | What | Waits for |
| --- | --- | --- | --- |
| R0 | session | `preflight.sh compare` | nothing |
| R1 | session, Sam merges | sync PR, dry run green | R0 |
| R2 | session, Sam merges | version 0.9.1 on `release/beta`, dry run green | R1 |
| R3 | **Sam** | signed tag on the R2 commit | R2 green |
| R4 | automatic | signed run, about 30 min | R3 |
| R5 | session + Sam | download, verify, notes | R4 green |
| R6 | **Sam** | publish the draft | R5, and the G18 passes recorded |
| R7 | **Sam says yes** | Publish update, `channel: beta`, from `main` | R6, `main` has the tooling |
| R8 | **Sam** | page host, invite list, invites | R7 |
