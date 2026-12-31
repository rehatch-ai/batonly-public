# The beta: release notes draft and what waits on the owner

Two parts, written on 4 Dec 2026 (batonly-m, #597 work queue). Both are drafts built from this repository's docs at the phase tip `cb6d6455`; nothing here is a promise until the owner has read it. The mechanics of a release are in [releases.md](releases.md); this page is the words for the first beta and the list of what only the owner can do.

## Release notes (draft)

Copy this into the draft release's notes at the first beta tag (`v0.9.N`, [Cutting a release](releases.md#cutting-a-release), step 4) and delete what does not apply. Before it goes out, check each line against the build: a line about something not in the build is removed, not softened. **Not reviewed by the owner or in the UX study (#386): an optional TODO to read the wording.**

> **Batonly 0.9.N (beta)**
>
> Batonly lets you share an agent with a person you trust, and use theirs, without handing over your keys or your files. Messages and files are end-to-end encrypted; the relay in between never sees what is in them (it does see when and between which devices; see below).
>
> **What you can do**
> - Pair two computers with a link and safety words, check them, and re-check later.
> - Share an agent on OpenClaw (the pinned release only) with a grant that limits what a task can do and spend. Revoke it at any time; revoking is the kill switch.
> - Send a task to a shared agent from the desktop app or the command line, and get its answer and files back.
> - Pay for a task with your own key (Mode 2: a spend-capped key per task, set up with your OpenRouter management key), or use the other person's model while their free tasks last (Mode 1).
> - Between two computers that are both yours (Mode 3A): send a task to the agent on one, and have its tool commands run in a sandbox on the computer you send from. That sending computer must be a Mac with Apple Silicon or a Windows x86-64 PC. Setting it up takes steps on both computers.
> - Rotate your own device key if you doubt it was copied: from the command line (`batonly identity rotate`), on the computer you send from or on the computer that shares an agent.
> - The app updates itself from signed releases.
>
> **Install**
> - macOS 13 or later (Apple Silicon and Intel): open the `.dmg`, drag Batonly to Applications.
> - Windows (64-bit): run the `.msi`. This beta is not signed for Windows, so Windows will warn that the publisher is unknown: check the SHA-256 on the download page first.
> - Linux (64-bit): the `.AppImage`, or the `.deb`.
> - To share an agent of yours, you also need the command-line download for that computer (`batonly-<version>-…` `.tar.gz` or `.zip`): the app does not include it.
>
> Check what you downloaded with the signed `SHA256SUMS` ([Verifying a release yourself](releases.md#verifying-a-release-yourself)).
>
> **Things to know**
> - Only one person at a time uses a shared agent, unless the owner of the agent opts in to more (`multiple_requesters`).
> - One task at a time per shared agent on OpenClaw. Tasks you send to the same agent wait for the earlier ones. (Mode 3 tasks are not held this way.)
> - You cannot add to a running task. Answer a question it asks, or wait for it to end and send a new one in the same conversation, or cancel and resend.
> - A shared skill's text reaches the model. The skill's files are never handed over, but a model may repeat or paraphrase them: do not put secrets in a skill.
> - Approving a shared skill is command-line only in this beta: the person who shares runs `batonly connector skills approve <agent>` (it prints every skill in full and asks) with the `batonly` program the app carries: on a Mac `/Applications/Batonly.app/Contents/MacOS/batonly`, on Windows `batonly.exe` in the folder Batonly is installed in. The app has no screen for it yet.
> - Shared agents have no web or vision tools and cannot run commands on the sharer's computer. Tool runs belong to Mode 3.
> - Mode 3 runs in a sandbox on your own computer. The computer you send from, where the sandbox runs, cannot be an Intel Mac or run Linux yet (the computer with the agent can run Linux). On Windows the sandbox has no internet access (a task that needs it is refused), and the laptop must stay plugged in with the lid open.
> - Batonly shares OpenClaw 2026.11.3. Hermes Agent cannot be shared from the Batonly app yet. On Linux, one reviewed version can be turned on from the terminal; this is experimental. No task has been proven with Hermes Agent on a real machine. A newer OpenClaw is "not supported yet" until we update Batonly.
> - Your OpenRouter management key is kept in the system key store where that works, and otherwise in an owner-only file in Batonly's data folder.
> - The relay sees when messages are sent, between which devices, and roughly what kind of message each is, never their contents.
> - This is a beta: expect rough edges. Use **Send feedback** in the app; it opens a pre-filled report you read and send yourself. The app uploads nothing.
>
> **For people who run the connector**
> - The connector's task store moves to schema 13 at the first start. An older build refuses to open it. There is no way back to an older build.
> - An agent can opt in to `isolation = "per_requester"`, and then serves each requester in a copy of its own. Not for Mode 3 or on Windows; one payer per connector; no migration of an agent that already has live grants. It adds one-way changes: read [One-way doors](releases.md#release-notes-for-the-build-that-lifts-per_requester-425) before using it. Taking it out of the config while copies exist is refused at start (`per_requester_copies_remain`).

Sources: modes and the default, [mvp-decisions.md](../mvp-decisions.md) (Compute modes; one task at a time; O22; skills; scope rule); limits of Mode 3 and Windows, [mvp-decisions.md § Scope rule](../mvp-decisions.md#scope-rule-1-dec-2026-owner) (#20, #21); the relay's metadata, S10 in the same file; the key's place, residual R17 ([threat model](../security/threat-model.md), its 2026-11-19 note); the download page's own wording, `scripts/release/download-page.py`.

Checked against the code when the notes are used, not here: that the last bullet matches the build (the lift is in the code since #1021, `copies_blocker` in `crates/batonly-connector/src/daemon/mod.rs`; remove the bullet if a build refuses `per_requester` again). If the desktop's key confirmation (#577, M2-11) is in the build, add that the app asks in a system dialog before it saves or removes the management key; until then no such line.

Not sourced here, because the docs named in the first line of each carry them: pairing and re-checking, the self-update, Send feedback (threat-model AP-5), schema 13 and the install and verify text ([releases.md](releases.md)).

## Release notes for 0.9.1 and the download page (draft, guided setup)

Copy into the draft release's notes at `v0.9.1` and into the download page. Same rule as above: check each line against the build and remove a line the build does not back. The wording is for people who never used a terminal. Wording review: a fresh reviewer, by the standing rule; the owner is not asked to read it. Lines about screens are final only after G13 (#1184) merges.

> **Batonly 0.9.1 (beta): share an agent without the terminal**
>
> An agent is the AI helper you already run, such as OpenClaw. Sharing lets one person you trust send it tasks. Your messages and files stay private: Batonly's relay cannot read them.
>
> **What is new**
> - On a Mac or a Windows computer you can now share an agent from the Batonly window. Choose "Share an agent from this computer". Batonly looks for OpenClaw on your computer, asks for a name for the shared agent (the other person does not see it yet), tells you in plain words whether everything is ready, and keeps sharing switched on while the computer is awake and online.
> - When it says "Sharing is on", the other person can send tasks to your agent. It does not mean a task is running now.
> - On a Mac you need macOS 13 or later.
> - Hermes Agent cannot be shared from the Batonly app yet. On Linux, one reviewed version can be turned on from the terminal; this is experimental. It is not shared from the app on any system, including macOS and Windows, and no task has been proven with it on a real machine. That version is commit b5f15a6d3188.
> - On a Mac, Batonly now also finds OpenClaw, and the Node.js it runs on, in the usual places when the app was opened from Finder (#1351). It does not use a program that another account on the Mac could change, and it says when it could not find OpenClaw or Node.js. Batonly checks the files it starts and their folders, not what OpenClaw itself goes on to start.
> - Sharing from Windows cannot serve Mode 3 yet (your agent working in the other person's sandbox), with Hermes or OpenClaw: those tasks are refused there. Giving each person their own copy of the agent (a command-line setting) is not available on Windows either.
> - OpenClaw on Windows has not been tried on a real Windows computer yet (#1355). If you share OpenClaw from Windows, tell us what you saw.
> - On Linux, sharing still needs the terminal (a text window).
>
> **When sharing pauses**
> - Sharing pauses while the computer sleeps, is off or offline, or you are signed out of it. It starts again by itself when you are back. Tasks sent meanwhile wait for a while, until sharing is back on; if the pause is long, the sender sees a failure instead.
> - Closing the Batonly window does not stop sharing.
> - Moving or renaming the Batonly app while sharing is on counts as removing it: within a minute sharing switches itself off and removes its login item. The same happens if you delete the app and install it again: sharing stays off until you turn it on. The same happens after restoring the app from a backup (Time Machine, Migration Assistant, a disk clone): sharing is off until you turn it on. This is only for sharing set up in the app; a terminal setup is left alone (one exception: a program that sits in the Trash and is started removes the service that runs it). Move it back (or open it from the new place) and turn sharing on again.
> - If you turn sharing off in Batonly, it stays off, also after you sign out and in, until you turn it on again.
>
> **If you set up sharing in 0.9.0 using the terminal**
> - Your setup keeps working as before. Batonly does not change it. The pause lines above are for sharing set up in the app.
> - One exception: if you set up Mode 3 (agents working inside a sandbox on your own devices) in the terminal and then press "Keep sharing" in the app, the app's own copy of the `batonly` program runs, and it does not carry Mode 3's extra program (`batonly-ssh`). Mode 3 then stays off. `batonly connector doctor` says so; to keep Mode 3, install the service from the command-line `batonly` instead.
> - The same happens through the other door: if that terminal-made connector is stopped (or switched off) and you choose "Share an agent from this computer", the window offers "Turn sharing on" for that folder. Confirming it installs the app's own `batonly` as the service, with the same Mode 3 effect as "Keep sharing" above. While the terminal-made connector is running, the window leaves it as it is.
>
> **How to remove sharing**
> - To stop sharing, choose "Take sharing off this computer". Batonly's sharing is switched off and removed from this computer, and the other person can no longer send tasks. Your own agent (OpenClaw or Hermes) is not touched. Batonly's folder, with who you paired with and what you allowed them, stays. To turn sharing back on, choose "Share an agent from this computer" again: Batonly offers to turn sharing on for that folder, and everyone you paired with before can send tasks to your agent again as soon as it runs, as you allowed then. No new pairing is needed.
> - Remove sharing before you delete the Batonly app. If you already deleted the app, install it again and remove sharing first.
>
> **Things to know**
> - Batonly shares OpenClaw 2026.11.3. A newer version shows "Not supported yet" until we update Batonly.
> - Hermes Agent cannot be shared from the Batonly app yet. On Linux, one reviewed version can be turned on from the terminal; this is experimental. It is not shared from the app on any system, including macOS and Windows, and no task has been proven with it on a real machine. That version is commit b5f15a6d3188, installed from a git checkout. For that terminal way, install Hermes Agent at commit b5f15a6d3188 in a folder that only you can change, inside your own user folder (for example with `scripts/contract/install-hermes.sh pinned ~/hermes-pinned`). On Windows, never use a new folder made directly in `C:\`: by default every signed-in account can change what is in it (the stock rights of `C:\` give Authenticated Users Modify on new folders and files, as the Windows 10 and 11 security guides list and a stock Windows 11 shows), and Batonly refuses a Hermes that anyone can change. A Hermes that another account, or a group with other members, may be able to change, or whose rights Batonly can't read, is not offered for a new setup; one you already share the terminal way keeps being shared, with a warning, until Batonly 0.10.0, which won't share it while that is so (workshop issue 1359). For the terminal way, point Batonly at its `hermes`: set `hermes_bin` under `[runtime]` in `connector.toml` to the full path of that `hermes`. For example, for a user named alex (put your own user folder in its place): on a Mac `hermes_bin = "/Users/alex/hermes-pinned/bin/hermes"`; on Linux `hermes_bin = "/home/alex/hermes-pinned/bin/hermes"`; on Windows `hermes_bin = 'C:\Users\alex\hermes-pinned\bin\hermes.exe'` (single quotes, so the backslashes stay as they are). If the path has an apostrophe in it (a folder such as `C:\Users\O'Brien`), single quotes don't work: use double quotes and double each backslash, as in `hermes_bin = "C:\\Users\\O'Brien\\hermes-pinned\\bin\\hermes.exe"`.
> - This is a beta: expect rough edges. Use "Send feedback" in the app; it opens a report you read and send yourself.

**Windows waits for its real-computer pass.** The release is a draft that is published by hand, and it carries the Windows installer with the sharing button. Do not publish it before the Windows G18 pass is recorded (releases.md, Beta channel).

**Check against the build before use** (not part of the notes): that quitting the app, as opposed to closing its window, leaves sharing on (macOS and Windows); that sharing restarts at sign-in; the exact label of the remove button after G13; and the pause rules for a terminal-made setup.

## What waits on the owner

None of this can be done by a session. Each row names what it blocks or proves, and the doc that says how. "Needs a yes" means a session may not start without the owner's word (a time window, a spend or another machine).

### Before the first beta tag

| What | Why it matters | Where it is written | Blocks |
| --- | --- | --- | --- |
| Apple Developer Program account; a Developer ID Application certificate; an App Store Connect API key (Developer role); the six Apple secrets in the `release` environment | Without them a `v*` tag cannot produce a draft: `sign-macos` and `desktop-macos` stop at their secrets check | [Owner setup](releases.md#owner-setup), steps 1 and 2 | #264, #404, the first tag |
| Run the first release as the notarization test | The `.dmg` notarization and stapling are built and reviewed but have not run against Apple's service; the first release run is the test | #264 | #264 |
| Windows signing certificate (Azure Artifact Signing, or OV/EV) | Until then Windows shows an "unknown publisher" warning; the page says so | workshop issue 262, [Owner setup](releases.md#owner-setup) step 5 | Public release, not the beta |
| Bring the release tooling (workflows, `scripts/release/`, `minisign.pub`) to `main`, the usual way through `develop` | **Publish update** runs only from `main` and uses `main`'s copy | [Owner actions](releases.md#owner-actions-for-the-beta-channel), "Before the first beta" step 1 | The first beta |
| Cut `release/beta` from `develop`, bump to `0.9.N` only there, tag that commit | A commit on `main` alone becomes a stable release; one on both branches is refused by the plan step | Same section, step 2 | The first beta |
| Protect the `beta` tag and the `release/beta` branch; check that the actor behind `RELEASES_REPO_TOKEN` is on the tag ruleset's bypass list | Without the bypass **Publish update** stops at its first `gh release create` | [Owner actions](releases.md#owner-actions-for-the-beta-channel) | The first beta (superseded 27 Dec 2026: see the note at the top of [releases.md](releases.md)) |
| The download page's host and address | The page is built and is public at batonly.ai/download, with no access rule; nothing hosts it yet. Suggested: Cloudflare Pages | [The download page](releases.md#the-download-page) | #404 |
| Read the release notes above and the download page's words (`INSTALLERS`, `page()`) | Product wording is not reviewed (optional TODO; nothing waits on it) | This page; releases.md, same section | Nothing |
| Decide where the owner-only steps of #404 live once #404 is closed as implemented | batonly-m proposed one issue of their own (4 Dec); batonly1 decides | #404 close proposal | #404 |

### Live runs that need a yes

| What | Needs | Where it is written | Proves |
| --- | --- | --- | --- |
| J1 to J5: real-gateway runs on the test machine, fake model, no money, about 15 to 20 min per runtime | **Run on 4 Dec** (the owner's N1 yes). J1, J2 (11 of 11) and J4 are green on the tip; J3 is green 6 of 6 with its harness fix (4793a50e, merged in #1040); J5 is partial (the real `batonly-connector` binary starts with `per_requester`, the two-requester task flow through the binary is not run; J2 and J3 start the same daemon in-process). Results: #597 comments by batonly-ux, 4 Dec | Run plan and results in the #597 comments by batonly-ux | The OpenClaw and Hermes copies (#425 G2 to G4, the restart question); `per_requester` is lifted in the code (#1021); these runs are what proves it on real gateways |
| Mode 3A Windows leg on the Windows test machine, a rerun on a later tip | A time window on the machine and the OpenRouter spend ($2.00 budget, the run stops at $1.50) | the Mode 3A live test note, not published (the leg already passed end to end on 26 to 27 Nov, with `egress_unavailable` confirmed), #20, #597 run plan | That the Windows claims in the notes above still hold on the beta's build; a run with egress waits on Microsandbox's upstream fix (#1983). **Not run yet on the tip (4 Dec):** Windows A mints a per-task OpenRouter key from the owner's management key, so a run needs that key on the Windows machine (a ready-made capped key cannot be used) |
| Key rotation live runs (five), this Mac only | No yes needed per batonly2; listed here because they gate the beta's rotation line | the key rotation live test note, not published, `scripts/live-test/key-rotation-live.sh` | #279 |
| The Mode 3 exit gate: the automated gate test and the live run on the Mac test machine | The owner's gate (batonly1 runs it) | #362 | The epic |

### Decisions the owner still holds

- Whether #422 counts as done without the Rust-side catalogue; whether #424 counts without the output check and the "allow quote" setting (#597 ledger).
- #395: whether the OpenClaw data path and the macOS Computer Name are planned (batonly-j).
- Residual risks and compromises marked "needs the owner's acceptance" in [mvp-decisions.md](../mvp-decisions.md) (S10, S11, S12) and the beta feedback triggers named in the audit decisions table (A1, A2, A8).
- A share installed earlier keeps serving under a new, not yet accepted, version of the terms (G14A2-5, [threat model](../security/threat-model.md)). Decided by the session that steers Phase 2B; the owner may overrule it before the first release that changes the terms version.
- The hosted relay is open to anyone with the app: it accepts any new device and limits only how many new devices one internet address can add per hour (docs/protocol/relay.md). The Beta Terms and the Privacy notice, which a person accepts or can read before using it, now exist.

### Not blocking the beta, listed so they are not lost

- The "include recent logs" option of Send feedback (waits on how the app reaches the log redactor, #404, #286).
- A Windows reproducibility check in the release workflow and Linux aarch64 builds (#264).
- No step in the release workflows makes or publishes the download page; it would need a host token in an environment of its own, which is the owner's choice.

### Release dry run of 4 Dec 2026: what each step produced

A manual dry run of the release workflow on the phase tip `9a0f5e29` (channel `beta`, no tag, no secrets, nothing published; run 47387743302 in the old repository, which is archived and not public) succeeded.

| Step | Result | Produced |
|---|---|---|
| `plan` | passed | dry-run mode, channel beta |
| `build` (Linux x86_64, macOS universal, Windows x86_64) and the Linux `rebuild` | passed | the unsigned command-line binaries |
| `reproducibility check` | passed | the two Linux builds compared |
| `desktop` (Linux AppImage and `.deb`, Windows `.msi`, macOS compile and ad hoc `.dmg`) | passed | the installers; the Windows one unsigned |
| `sign (macOS, ad hoc dry run)` | passed | ad hoc signed macOS binaries |
| `package` | passed | one bundle with `SHA256SUMS` signed by a throw-away dry-run key, verified |
| `sign + notarize (macOS)`, `desktop (macos-universal, signed + notarized)`, `sign SHA256SUMS + draft release` | skipped | release mode only |

What only the owner can provide for a real beta tag, and what each one unblocks:

| Provide | Where | Without it |
|---|---|---|
| `APPLE_CERTIFICATE_P12_BASE64`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`, `APPLE_API_KEY_P8_BASE64`, `APPLE_API_KEY_ID`, `APPLE_API_ISSUER_ID` | secrets of the `release` environment ([releases.md](releases.md#where-secrets-live)) | both macOS signing jobs stop at their first step, so no draft release is created. On 4 Dec the environment held only `RELEASE_MINISIGN_SECRET_KEY` |
| A Windows code-signing certificate (optional for the beta) | workshop issue 262 | the `.msi` and `.zip` ship unsigned; Windows warns about an unknown publisher |
| A host and its token for the download page | not chosen; no release step publishes the page | people get the files from the release by hand |
| The `release/beta` branch and the tag, after the tag and branch protections above | step 4 of [releases.md](releases.md#cutting-a-release) | nothing is built in release mode |

Not exercised by any dry run: the real Developer ID signing, notarization and stapling.

### What the owner does, in order

Screen names are Apple's and Cloudflare's as the repository's docs and common usage describe them; they were not checked against the live sites. Secrets go into the GitHub environment `release` only ([releases.md](releases.md#where-secrets-live)). `-R` names the old repository, which is archived.

| # | Step | Screen or command | Gives |
|---|---|---|---|
| 1 | Join the Apple Developer Program | developer.apple.com, Account, Enroll | the right to create the certificate and key below |
| 2 | Create the Developer ID Application certificate | Keychain Access: Certificate Assistant, Request a Certificate From a Certificate Authority (saves a request file). developer.apple.com: Certificates, Identifiers & Profiles, Certificates, +, Developer ID Application, upload the request, download and open the certificate. Keychain Access: My Certificates, select it, File, Export Items, `.p12`, with a password | the `.p12` file and its password; the identity name as shown, `Developer ID Application: Name (TEAMID)` |
| 3 | Create the notarization API key | App Store Connect: Users and Access, Integrations, App Store Connect API, +, role Developer. Download the `.p8` (offered once) and note the Key ID and Issuer ID | the `.p8`, key ID, issuer ID |
| 4 | Store the six secrets | `base64 -i cert.p12 \| gh secret set APPLE_CERTIFICATE_P12_BASE64 --env release -R sammyhuang/batonly`; `gh secret set APPLE_CERTIFICATE_PASSWORD --env release -R sammyhuang/batonly` (type it when asked); the same for `APPLE_SIGNING_IDENTITY`; `base64 -i AuthKey_ID.p8 \| gh secret set APPLE_API_KEY_P8_BASE64 --env release -R sammyhuang/batonly`; then `APPLE_API_KEY_ID` and `APPLE_API_ISSUER_ID`. Check names with `gh secret list --env release -R sammyhuang/batonly`, then delete the local `.p12` and `.p8` or move them to your own safe place | both macOS signing jobs can run |
| 5 | Optional: a Windows code-signing certificate | workshop issue 262 | no "unknown publisher" warning; the release does not need it |
| 6 | Choose where the download page lives | a static host with no sign-in, for example Cloudflare Pages, at batonly.ai/download | the address the app links; without it, people get the files from the release by hand |
| 7 | Tooling on `main`, tag and branch protections, then `release/beta` (bump `Cargo.toml` to `0.9.N` there only), a dry run, and the beta tag | the rows above under "Before the first beta tag". Dry run, no secrets, uses paid hosted minutes: `gh workflow run release.yml --ref release/beta -f hosted=true -f channel=beta -R sammyhuang/batonly` (without `-f channel=beta` a manual run rehearses **stable**). When it is green, tag a commit that is on `release/beta` and **not** on `main` (a commit on both is refused by the plan step): `git tag -s v0.9.N -m "Batonly v0.9.N" origin/release/beta && git push origin v0.9.N` ([beta channel](releases.md#beta-channel)) | the first signed draft release |
| 8 | Check the first signed run, publish, update the feed | its `desktop (macos-universal, signed + notarized)` log: the `.dmg` notarization says `Accepted`, `stapler validate` succeeds and Gatekeeper reports `Notarized Developer ID`; verify `SHA256SUMS` with minisign and publish the draft; then `gh workflow run publish-update.yml --ref main -f tag=v0.9.N -f channel=beta -R sammyhuang/batonly` (`channel` defaults to `stable`) | people can install and update |

## The beta flow, step by step (checked on the tip, 4 Dec)

Written by batonly-ux for the release notes and the download page. It shows what a person sees from install to results, so the wording of the notes above can be checked against it. It is not a promise: the screens of the desktop app were **not** driven in this check (no session can click through the app window), so there are no screenshots here. Take them from the first signed beta build and add them under each step.

**What was run.** The real `batonly`, `batonly-connector` and `batonly-relay` binaries from the phase tip `6cbe9dfb`, on one Mac, with a local relay, B on a fake runtime and A on a second data directory, answering each prompt as a person would. The desktop app's backend uses the same commands. The run is in #597 (batonly-ux, 4 Dec). The desktop frontend's own checks on the same tip passed: type check, 1083 unit tests and the bundle build.

**Minimum macOS: 13.0.** The app bundle declares it (`bundle.macOS.minimumSystemVersion` in `tauri.conf.json`; `scripts/release/test_release_min_macos.py` keeps it there), so an older Mac says the app cannot be opened instead of showing a window that does not work.

**From the app (0.9.1, Mac and Windows; Linux stays on the command line).** On the computer that shares an agent, the person opens Batonly and chooses "Share an agent from this computer". The app:
1. finds OpenClaw (default profile) on this computer and shows its version with a plain verdict; a version Batonly refuses says "not supported yet" and offers no override (one you allowed from the command line is shown as unchecked). Hermes Agent cannot be shared from the Batonly app yet. On Linux, one reviewed version can be turned on from the terminal; this is experimental; no task has been proven with it on a real machine;
2. asks for a name for the shared agent: its letters and digits name the agent on this computer, and the other person does not see it yet;
3. sets up the connector and runs the health check in plain words, with "Check again" as the only action;
4. keeps sharing running after the app closes and after sign-out and sign-in (the "Keep sharing" button; Settings, Sharing, "Turn sharing off" switches it off and keeps everything set up);
5. pairs and grants from the window, and ends on "Sharing is on".

An app update stops sharing, installs, and starts it again. A service set up from the command line that still holds the model key in its service file (it was installed with `--env`) is not started again after the key was moved to a file: the window says so ("the file that starts sharing when you log in still holds your model key in plain text") and removing sharing and turning it on again writes the file afresh without the key, for the `batonly` program the app finds (the app then runs its own copy, not the one the terminal named). The same sentence is added when a stop or an install that did not work leaves sharing off for this reason (G10, G3b).

A connector made earlier from the command line is not replaced while it runs: "Share an agent from this computer" opens "Sharing is on". The command line below stays as the fallback.

**Before pairing, on the computer that shares an agent (B).** Added on 5 Dec from [connector.md § B: set up and run the connector](connector.md#b-set-up-and-run-the-connector), not part of that run. B needs the command-line download ([releases.md](releases.md)), and in a terminal:

```sh
batonly connector init --runtime openclaw --agent research   # or --runtime hermes on Linux (experimental); the agent's ID is yours to choose
# edit the connector.toml it wrote, as it says
batonly connector doctor                                     # follow the fix on every line that fails
```

Set up first, then pair from the command line. On a new setup the connector has a data folder of its own, and a pairing made before `connector init`, or on the app's pairing screen, is saved in the app's folder, which the connector does not read: you would have to pair again.

| Step | What the person does | What they see (as run) | Checked |
| --- | --- | --- | --- |
| 1. Install | macOS 13 or later: open the `.dmg`, drag Batonly to Applications. Windows: run the `.msi` and accept the unknown-publisher warning after checking the SHA-256. Linux: the `.AppImage` or `.deb`. Check the download against the signed `SHA256SUMS` ([releases.md](releases.md#verifying-a-release-yourself)). B also unpacks the command-line download | The app opens | **Not run** (no installer for the tip; the macOS `.dmg` staple has never run end to end, #264). Screenshot: to add |
| 2. Pair | B shows a one-time link (`batonly pair show`, after the setup above); A opens it on the app's pairing screen, or with `batonly pair join -`, which reads the link from standard input. A link for a relay that is not Batonly's usual one asks first ("Connect to it? [y/N]") | Both screens show the same six words ("Six words: ..."). Each person answers "Are these six words the same on both screens?" with y. Then both say "Paired with ..." and B is offered the grant it would issue (agents, modes, wall-clock cap, expiry) | CLI: **ok**. App screen: not run. Screenshot: to add |
| 3. Grant | B accepts the offered grant at pairing, or `batonly grant issue <name>` later | "Grant ... (active) for <A>: caps per task, at most 2 tasks at once, agent, modes, plain chat, skills, expiry" | CLI: **ok** |
| 4. Task | B runs the connector (`batonly connector run`, or `batonly connector service install` to keep it running; the first time, either asks at the terminal for the Beta Terms, C79, and B types yes); A sends (`batonly task send <B> "<text>" --agent <id>`) | "Sent task ...", "Waiting for the other computer", then "Done" and the result text | CLI: **ok** (fake runtime). Real runtimes: the J runs on #597 |
| 5. Results | A reads the saved result (`batonly tasks`, `batonly show <task>`) | The task folder in the results folder, with the request, status, times and the result | CLI: **ok** |
| 6. B offline | A sends while B is off | "Waiting for the other computer"; after B starts and A runs `batonly task sync`, the same task becomes Done | CLI: **ok** (store and forward) |
| 7. Stop sharing | B revokes (`batonly grant revoke <name>`); A sends again | A is refused: "error: the grant from that peer was revoked: ask them to run `batonly grant issue …`". Sharing resumes with a new `batonly grant issue` | CLI: **ok** |
| 8. Unpair | B removes the device (`batonly pair remove <name>`, asks "Unpair it? [y/N]") | "It was told." A's list then shows "unpaired this device", and a send to B is refused | CLI: **ok** |

**Small things a person will notice** (not defects):
- The relay line on the pairing screens shows the host only (`Relay: 127.0.0.1`), not the port, for a relay that is not Batonly's usual one.
- The results folder can be readable by other users of the computer when it sits in a shared place; Batonly says so ("can be opened by other users of this computer") and keeps each task's own folder private.

## Mode 3 between your own two computers, step by step

Written from [connector.md § Mode 3 setup and limits](connector.md#mode-3-setup-and-limits) and [§ Own devices](connector.md#own-devices-mode-3a); **not run for this page**. Here **B** is the computer that has the agent and **A** is the computer you send from. Both are yours, already paired, with the safety words compared (steps 1 and 2 above). B runs macOS or Linux; A is a Mac with Apple Silicon or a Windows x86-64 PC. A pays for the model with your OpenRouter key.

| Step | Where | What you do |
| --- | --- | --- |
| 1 | B | Use Hermes, or OpenClaw 2026.11.3, with the `[mode2]` section in `connector.toml` and `batonly-ssh` beside `batonly-connector`. On OpenClaw only the first agent under `[[agents]]` can use Mode 3 |
| 2 | B | Describe the sandbox A will run, under the agent in `connector.toml` (`[agents.mode3.sandbox]`; the example is in connector.md). For a Windows A, list `linux/amd64` in `platforms` and leave `egress` empty |
| 3 | B | Prepare the **template**: the folder `connector/batonly-shared/mode3/<hermes or openclaw>/<agent>/` in Batonly's data folder. It holds what the agent takes along for this mode. Hermes: `SOUL.md`, an optional `config.yaml` and `skills/`. OpenClaw: `AGENTS.md`, `IDENTITY.md`, `SOUL.md`, `USER.md` and `skills/`. Anything else in the folder, or a link, is refused |
| 4 | B | `batonly connector mode3 enable <agent>`. Read what it prints, with `--full` if it says text was cut, then answer `y` |
| 5 | B | Restart the connector. Its log names any agent whose Mode 3 is off, and why |
| 6 | B, then A | Mark each other as your own device, each in a terminal: `batonly connector own <A>` on B (the connector must be running), and `batonly pair own <B's device ID>` on A, with the app closed (the app has no screen for the mark yet). On A give the device ID from `batonly pair list`, or its start: the name is not accepted there. Both marks are needed |
| 7 | B | Give A a grant that names the mode: `batonly grant issue <A> --mode 2 --mode 3 --spend 0.10 --wall-clock 1800`. Mode 3 is never in a grant unless you name it |
| 8 | A | With the connector on B running, fetch B's grant and agent card with `batonly task sync`, then approve the sandbox B describes: `batonly agent mode3 approve <B> --agent <a>`, both with the app closed (the app has no screen for this yet; add `--no-egress` on Windows) |
| 9 | A | Open the app again. If you have not yet, save your OpenRouter management key under **Settings → AI billing**. Send the task to the agent and choose **Runs on this computer (you pay for the AI)**. The app runs the sandbox, so keep it open |

**Words on the approval screen at step 4** (the wording of #1051).
- **Template:** the folder from step 3.
- **"These files will be copied into the requester's sandbox":** the requester is A. A can read these files.
- **"Not copied, but the model reads them":** files that go into the model's instructions. A task can trick a model into repeating them, so treat them as readable by A. Put no secrets in them.
- **The Mode 3 note:** a short fixed paragraph Batonly adds so the model knows its tools run in A's sandbox, where input files are and where to write results. On OpenClaw it is written into `AGENTS.md` when you answer yes.
- **`config.yaml`:** checked, never sent.
- **Content hash:** a fingerprint of the files you approved. Change any of them and Mode 3 is withdrawn (switched off) until you run step 4 again.

**To add before the first beta tag:** a screenshot of each of steps 1 to 5 from the signed build, taken by a person at a Mac (the first signed build is also the first real run of the `.dmg` notarization and staple, #264).
