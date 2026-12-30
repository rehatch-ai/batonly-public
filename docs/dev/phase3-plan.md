# Phase 3 plan: a proposal to read

Written on 5 Dec 2026 (UTC; batonly-m, for batonly1 and Sam) from GitHub and this repository, at the phase tip `8d3acd58` (#1102). **This is a proposal. No decision is taken here and nothing in it is scheduled.** It groups the open issues of Phase 3, First public release, Phase 4 and Post-launch into six workstreams, puts the ones that are hard to undo first, gives each a size, and names what only Sam can do. It has no dates: each item waits on a condition, not on a clock.

It builds on `phase3-start.md` (what Phase 2 left on purpose, row by row; it is not in this repository), [../production-readiness.md](../production-readiness.md) (the one-way doors, written at the Phase 1 handoff) and [../mvp-decisions.md](../mvp-decisions.md). Where those already say it, this page points to them.

**How to read the sizes.** They come from reading the issue and searching the code at the tip. They are not measurements.

- **S:** one PR in one area, on a pattern the code already has.
- **M:** several PRs in one area, or a new surface on parts that exist.
- **L:** a new subsystem, a protocol or stored-format change, a new dependency, or an outside party.

"Not verified" marks what I did not read to the end. Check the issue before you act on a row; states move.

## The order, and why

| # | Workstream | Why here | Size | Needs Sam |
| --- | --- | --- | --- | --- |
| 1 | Decisions that cannot be undone | A released build or an invited user makes each one hard or impossible to change | Mostly decisions; #44 is L if #304 says yes | Yes, nearly all |
| 2 | The hosted relay, ready for strangers | Limits, legal text and storage formats are promises once strangers use the relay | M to L | Yes: terms, domain, AWS, reviewer |
| 3 | Release and signing | The updater key and the signing identities are baked into what users install | S in code, blocked on the owner | Yes: certificates, secrets, tag |
| 4 | The control API and the app | Two-way doors: each op can be added or changed later | M, with one L (#1076) | One Windows test machine window |
| 5 | More runtimes and model formats | Two-way doors, but the largest builds | M to L | No, except #801 |
| 6 | Test health and loose ends | Small, cheap, and they keep CI trusted | S | No |

Workstream 6 can run next to any other. Workstreams 4 and 5 do not depend on 1 to 3, except as noted.

## 1. Decisions that cannot be undone

The list of one-way doors is [production-readiness.md § 1](../production-readiness.md) and `phase3-start.md` § 8 (not in this repository). Four of them are open now and decide what the rest of Phase 3 may build.

| Item | What is open | Size | Needs Sam |
| --- | --- | --- | --- |
| **#304** user identity key above the device keys | Whether a key signs the device keys. Today the device ID is the public key (`crates/batonly-core` has no identity-key code that I found). Without it, replacing a device means re-pairing every peer. It must be decided before the first external build, while no outside users exist | A decision; **L** if yes (#44 below) | The decision |
| **#44, #24** link B's phone, phone alerts and approvals | #44 needs #304: a signed device list on the relay and an envelope fan-out to each device. #24 needs #44 and #16. Neither starts before #304 is decided | L each | After #304 |
| **The production relay address** | The code default is the hosted relay's public name (the `relay` host of the project domain, path `/v1/ws`). On 4 Dec that name had no DNS record; only staging answered. Pairs made on staging stay on staging; moving later means everyone re-pairs | S (DNS and config) | The address, and the DNS record, before invites go out |
| **The relay's licence** | The relay server is under the Business Source License 1.1, with AGPL-3.0-only four years after each version is first published (R17, R18, #1981, #1982). This supersedes #494's move to AGPL-3.0; [LICENSING.md](../LICENSING.md) sets out which part is under which licence | Done | — |
| **#302** external review of envelope v1, pairing, relay auth and the Mode 2 key handling | Who reviews, and when. The frozen formats (envelope v1, handshake 2, safety-code version 2, link prefixes, BIP-39 list, blob encryption, store schemas) are cheaper to fix before the review than after | L (an outside party) | Who, the budget and the date |
| **#303** envelope v2 with forward secrecy | The issue says "before public launch"; its milestone says Post-launch. They disagree. v1 is the launch format, so v2 later needs version negotiation and a migration path | L | Which one is right |

## 2. The hosted relay, ready for strangers

Work that is not needed for an invited-user beta and is needed before strangers use the relay. Order inside the group: formats first (#290, #291), then limits (#429, #490), then the outside-facing parts.

| Issue | What | What the code shows | Size | Needs Sam |
| --- | --- | --- | --- | --- |
| #290 | The replay seen-set as an indexed table; key rotation when the clock is behind | The seen-set is one JSON row rewritten whole. The change moves a stored format, so it needs a migration | M | No |
| #291 | Stream file blobs; make the Mode 1 file opt-in per grant | Files are held in memory; the opt-in is not per grant. A per-grant switch changes the grant, so it is a wire change | M to L | No |
| #429 | Per-device daily download limit, per-pair daily Mode 3 stream cap, byte metrics, two traffic fixes | Four items listed on the issue; relay code in `conn.rs`, `rate.rs`, `metrics.rs`. Suggested values are on the issue (about 1 GiB a day, about 2 GiB a day) | M | The limits to publish |
| #490 | Relay access control: an `[access] devices_file` allowlist and pruning of idle device rows | Not on the tip (no `devices_file` in `crates/batonly-relay` or the self-hosting guide). Branch `feat/490-relay-access-devices` is 9 files, +249 -2 against the tip, no PR; the review of head `2b2f316e` is READY with two should-fix findings from the earlier head still to be addressed | S | No |
| #26 | Self-hostable relay as one binary | The relay crate already has the SQLite mailbox, memory and S3 blobs and a `main.rs`, and [self-hosting.md](../self-hosting.md) covers install and config. What is left on the issue (its boxes are unticked) is not verified: probably a check and a docs pass | S (not verified) | No |
| #301 | Review the Cloudflare setup (long-lived WebSockets are dropped, about 10 per device-hour from staging) | Drops are lossless, noticed within one ping interval (25 s), a reconnect of about 2 s. The review is zone settings and a test of another port | S | Access to the Cloudflare zone |
| #280 | Terms of service, privacy policy with retention numbers, abuse and takedown process | No published text exists. Drafts of the three texts are on branches `docs/relay-terms-m`, `docs/relay-privacy-m` and `docs/relay-abuse-m` (no PRs yet; the first reviews are in on #597 (5 Dec, 05:44Z): all three drafts were BLOCKING at the first heads, and the branches carry the fixes. The abuse text is READY at `733cff62` (#597 comment 7433235881); the terms (`32b4dbba`) and privacy (`6bf7fcdc`) deltas have no verdict yet), with the retention numbers checked in code: connection log at most 7 days, messages at most 14 days, files at most 7 days on the relay's own sweep, with the bucket's backstop deleting an object a day later (`config.rs:389`; the live bucket's rule is not checked). The issue's older de-dup figure of 16 days is out of date: the entry ends at most an hour after the acknowledgement, or at most `max_ttl` plus an hour plus one sweep interval (5 s by default) if never acknowledged | M (writing and review) | The text, a legal reader, and who takes abuse reports |
| Production deploy (no issue) | The relay on the production host with S3 blobs | the relay deploy notes and files exist (in the operations repo); nothing has been deployed. S3 is in `ca-west-1` | M | **Yes: AWS and DNS are Sam's. Nobody else touches them** |

## 3. Release and signing

Everything here is built or small in code and waits on the owner. Details and order are in `docs/owner-checklist-m` and [beta.md](beta.md#what-waits-on-the-owner).

| Issue | What | Size | Needs Sam |
| --- | --- | --- | --- |
| #264, #404 | The first real release run: signing, stapling, notarisation. Stapling is built and has never run against Apple | S (a run) | The six `APPLE_*` secrets in the `release` environment, the Developer ID certificate, the App Store Connect key, the download page host, the invite list, then the `v*` tag |
| #262 | Windows Authenticode signing for the CLI and the desktop installers | S in `release.yml` once there is a certificate | The certificate, or Azure Artifact Signing |
| #19 | Signed releases and auto-update, pinned to a signing key | M (not verified how much is built) | The updater key: it is baked into released clients ([production-readiness.md](../production-readiness.md) row 10), so it is a one-way door |

Both #264 and #404 close after the first real release run; neither can be closed by a session.

## 4. The control API and the app

The follow-ups of #387, plus the app's loose ends. All two-way doors: each op can be added later. Order by what the beta users meet first.

| Issue | What | What the code shows | Size | Needs Sam |
| --- | --- | --- | --- | --- |
| #1076 | The connector service on Windows, and keeping it off across a login (G6) | [`service.rs`](../../crates/batonly-connector/src/service.rs) supports launchd and systemd only; its header says Windows is "for later" because a scheduled task cannot ask the connector to stop gracefully. A real Windows service is new code, and the issue asks for a live run on a real Windows host | **L** | A the Windows test machine window for the live run |
| #1073 | Skill operations and "try it yourself" over the socket (G2) | Until it lands skill approval is command-line only (beta notes). The ops need the § 5.6 dialogs (`confirmed` only from Rust) | M | No |
| #1074 | Pairing as the sharer over the socket (G4) | The safety-words step keeps its own confirmation | M | No |
| #1075 | The connector's own CLI uses the socket (G5) | Touches every changing CLI command; same executor, same refusals | M | No |
| #1077 | An `audit` read for the sharer | One op. The issue's acceptance asks for it to be documented in ui-contract § 5.5 and § 5.12 with a named test, and for its limits to be tested; at the tip those sections have no such op, so the two sections, the test and the limit tests are part of the work | S | No |
| #1078 | Per-requester copy snapshot and settings ops | Two ops | S | No |
| #1071 | Service commands: four items from the #1039 read | Item 1 was fixed by #1069; items 2 and 4 are still true at the tip, item 3 not rechecked | S | No |
| #266 | A data-directory setting in the app | The issue says about half a day | S | No |
| #386 | The UI/UX study at max effort, and building its results. The owner decided on 18 Nov that the first public release waits for it | Not code yet: the issue lists personas and journeys. batonly-j's note of 4 Dec says its stages 3 and 4 are First public release work | Not sized: the study comes first | Who runs the study, and what counts as done (the owner decision gates the release) |
| #631 | The remaining screens of the redesigned app (stage 4 of #386) | Deferred to the public release by the owner (23 Nov, recorded in `docs/mvp-decisions.md`). Related to #386 | Not sized: depends on the study | No, once #386 is decided |
| #265 | Universal links for `https://batonly.ai/pair` | No associated-domains setting in `apps` (searched). Needs the app-site association file on the site | M | The domain, the Apple team ID |
| #1072 | Attach a screenshot and logs to feedback, with consent | The sheet sends text only. Needs a consent design, a redaction pass and a destination before code | M | The consent text and where reports go |
| #422 | Codes, not words, for the Rust-composed UI text | Done except the Rust-side catalogue, which ui-contract 2.12.3 names as an exception | S | Whether the exception counts |
| #393 | Ask before editing B's `openclaw.json`: preview, backup, undo | Branch `feature/393-strip-b01-k` is 9 files, +764 -20 against the tip, READY, no PR | M | No |

## 5. More runtimes and model formats

The largest builds, and independent of each other.

| Issue | What | What the code shows | Size | Needs Sam |
| --- | --- | --- | --- | --- |
| #41 | Mode 2 proxy: OpenAI Responses (Codex), Anthropic Messages, Gemini | I found only Chat Completions in `mode2.rs` (searched by name; not read end to end). The issue lists what each format needs, and Responses has the most rules (usage in `response.completed`, no 5xx on a reached cap) | M each; Responses first | No |
| #40 | ACP adapter, exposed as A2A (Claude Code, Codex) | No ACP code found in `crates`. A new runtime family beside OpenClaw and Hermes. Mode 2 must go through `providers/set`, never `ANTHROPIC_BASE_URL` | **L** | No |
| #23 | Mode 3 fallback: a remote-exec MCP server in A's sandbox | No MCP server found. For runtimes with no remote backend; Mode 3A does not need it. Depends on #3 and #20 | **L** | No |
| #801 | The grant's own resource limit for Mode 3 | **Required before Mode 3B** (mode3.md § 9). Not needed for 3A | M | Whether Mode 3B is in Phase 3 |

## 6. Test health and loose ends

| Item | What | Size |
| --- | --- | --- |
| #1092, #1047 | The two open flakes (service lock under parallel tests; the 60 s admission budget). Fixes are #1094 and #1096 | S, in review |
| #946 | Paid new send: four follow-ups from the late review of #902. Branch `batch/w2-k-pay` is 5 files, +127 -16 against the tip, READY, no PR | S |
| #344 | Re-verify the global audit mutex. The issue gives no more than that; the first step is to read the code and say what is wrong, if anything | S (not verified) |
| The Mode 3 live job | Last green on 26 Nov; not run on the tip. Dispatch once on the tip, then on a schedule if it stays green | S |
| #20 W4, #279 | The Windows other-user test; #279 runs 1, 3, 4, 5 on the tip, run 2 and the 7-day notice not yet run | S, needs the window |
| #27 | Document direct mode for power users: "possible without Batonly; not supported by us" (owner, 1 Dec) | S |

## After Phase 3

Phase 4 and Post-launch are not planned here. They are #29 (signed agent bundles), #30 (orchestrating several agents), #31 (public agent directory), #32 (paid tasks), #406 (A asks B for access) and #987 (approve and stop asking). #29, #31 and #32 add new one-way doors (a bundle format, a directory, payment rails), so each needs the same read as section 1 before it starts.

## What needs Sam, in one list

1. **Decide #304** (identity key above device keys), and say whether #44 and #24 follow.
2. **Pick the production relay address** and own the DNS record. The relay's licence is settled: the Business Source License 1.1, with AGPL-3.0-only four years after each version is first published (R17; #494 is superseded).
3. **Pick the reviewer and date for #302**, and say which of #303's two statements is right.
4. **Supply the release inputs:** the six `APPLE_*` secrets, the Developer ID certificate, the App Store Connect key, a Windows certificate or Azure Artifact Signing, the updater key, the download page host, the invite list, and the tag.
5. **AWS** for the production relay (S3 `ca-west-1`, the host, DNS). No session acts here without Sam.
6. **Legal and policy:** the terms, the privacy policy and who takes abuse reports (#280); the published relay limits (#429).
7. **Cloudflare zone access** for the #301 review; the domain and Apple team ID for #265.
8. **A Windows test machine window** for #1076's live run and the #20 W4 test.
9. **The UI/UX study (#386):** who runs it and what counts as done, since the first public release waits for it, and #631 follows.
10. **Whether Mode 3B is in Phase 3** (#801), and whether the #422 exception counts.

## What this page does not do

It does not rank by value to users, set an owner for any item, or promise any item. Where a row says "not verified", the first step of that item is to check it.
