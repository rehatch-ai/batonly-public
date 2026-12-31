# Incident response plan

Issue: workshop issue 281. How we respond when something goes wrong: a vulnerability report, a leaked release signing key, a bad release, or a breach of a relay we run. Reporting is covered in [SECURITY.md](../../SECURITY.md); what Batonly protects and the risks it accepts are in the [threat model](threat-model.md).

Where a control is not built yet, this plan says so and names the issue. Read those gaps before an incident, not during one.

## Roles

| Role | Who | Does |
| --- | --- | --- |
| **Incident lead** | The project owner, for now | Decides severity, owns the timeline, decides fixes, releases and advisories, and writes every public statement. The approval of a fix, release or advisory is recorded on the pull request at the exact head by the project's reviewer/approver account named in `scripts/ci/landing-gate.json`. For a project bot's pull request the opening account is a project automation account (the Builder App or the project user account); when the gate names one account for reviewer and approver, that account gives the verdict and approval; one account is not two-person control. |
| **Fixer** | The owner, or a contributor the owner brings in under the private advisory | Writes the fix in the security advisory's private fork of this repository, never in the public branches. Every fix is reviewed on the pull request before it merges, as our process requires; when the gate names one account for both roles, the reviewer and approver are one account, not two-person control. |
| **Reporter** | Whoever reported it | Kept informed; credited unless they ask not to be |

With a single maintainer there is no second person to hand over to. If the owner is unreachable, nothing is released; that is the safe failure, because the release workflow only produces a draft that the owner publishes ([releases.md § Where secrets live](../dev/releases.md#where-secrets-live)).

## Severity

| Level | Meaning | Examples | Fix and advisory target |
| --- | --- | --- | --- |
| **Critical** | Users are harmed now, or can be at scale with no special access | Release signing key leaked or misused; a malicious update reached users; a way to read sealed envelope content; code execution on B's machine from a peer without B's approval | As fast as we can, aiming for 7 days |
| **High** | A serious break of a documented guarantee, not known to be exploited | Bypassing grants, approvals or spending caps; one requester reading another's data on B; a breach of a relay we host | 30 days |
| **Medium** | Real impact under narrow conditions | A paired peer can deny a device service; metadata exposed beyond what [relay.md](../protocol/relay.md#what-the-relay-can-and-cannot-see) says the relay sees | 90 days |
| **Low** | Hardening, defence in depth | A check that is missing but is backed by another control | Next regular release |

These targets match [SECURITY.md](../../SECURITY.md). Severity can change as we learn more; tell the reporter when it does.

## Every incident

1. **Record.** Open a private GitHub Security Advisory draft (a report through the Security tab already is one; for an email report, create one). Keep the timeline, decisions and evidence there, not in public issues or PRs.
2. **Contain.** Stop the harm first: unpublish a release, revoke a secret, take a relay off line. Containment can be public before the explanation is.
3. **Assess.** What happened, since when, who is affected, and what an attacker got. Use the threat model's asset list ([threat-model.md § Assets](threat-model.md#assets)) as the checklist.
4. **Fix** in the security advisory's private fork of this repository, reviewed there on the pull request (for a project bot's pull request, when the gate names one account for both roles, one account gives the verdict and approval; not two-person control) and tested from the separate private repository, then release; the fix, the release and the advisory are published together, and the fix is merged into `develop` and `main` only at the release moment ([releases.md § Cutting a release](../dev/releases.md#cutting-a-release)).
5. **Notify where the law requires.** If personal data was affected, decide at once whether the breach must be reported to a regulator, and when. Under the GDPR, a breach likely to put people's rights at risk is reported to the supervisory authority within **72 hours** of becoming aware of it, and affected people are told without undue delay when the risk is high. Under Canada's PIPEDA, a breach with a real risk of significant harm is reported to the Privacy Commissioner and the affected people as soon as feasible. Start the clock at step 1 and write the decision, with its reasons, into the record.
6. **Tell users.** Publish the advisory (request a CVE through GitHub where warranted) at the same time as, or right after, the fixed release. Say what was affected, what users must do, and what is not affected.
7. **Learn.** Update the threat model, and the docs that made a claim the incident disproved, within two weeks.

### Records we keep longer

Batonly keeps as little as it can for as short a time as it can. The one exception is the **incident and breach register**: an entry for every breach of personal data, whether or not it was reported (what happened, when, whose data, what was done, and the notification decisions), kept for **5 years** from the incident. Canada's PIPEDA requires at least 24 months; 5 years covers stricter provincial rules too. The register is kept privately by the maintainer, not in GitHub issues, and holds no more personal data than the record needs.

## Playbook A: release signing key compromise

The release key is a minisign key (key ID in [releases.md](../dev/releases.md)). It signs `SHA256SUMS` for every release and each desktop update package. The desktop updater and `batonly update` install an update only if it is signed by the key **built into the installed version** and is strictly newer ([releases.md § Auto-update](../dev/releases.md#auto-update-pinned-to-the-release-key)). The secret key lives as a GitHub environment secret, used only by GitHub-hosted release jobs; the owner also holds a copy of it.

Treat these as a compromise: the secret key exposed in any form; a signature by the key that our release workflow didn't make; **a takeover of the owner's GitHub account**, because whoever controls it can tag a release and have the workflow sign it ([releases.md § Auto-update](../dev/releases.md#auto-update-pinned-to-the-release-key), "Limit, while the key is a GitHub secret").

**Contain**

1. Secure the GitHub account first (sessions, tokens, 2FA), or the rest is wasted.
2. Delete `RELEASE_MINISIGN_SECRET_KEY` from the `release` environment, so no workflow can sign. Rotate the other secrets in that environment too (Apple signing certificate and notarization key), and the three release Apps' private keys in the ops repository (see below): they were exposed to the same owner account.
3. Check the public releases repository, the only place installed apps and `batonly update` download from. Remove any release or `latest.json` we did not publish. Check too that `releases.example`, which clients ask for the feeds first, still redirects `latest.json` and `latest-beta.json` to their files in that repository and nowhere else ([releases.md § The feed host](../dev/releases.md#the-feed-host)); it can't name a package source, but it can serve an older feed. An attacker who has the key still needs to get a package onto that feed (or the download path) to reach users, so keeping the feed clean is the main defence while clients still trust the old key.

**A release App key** (exposed, or a token it minted was misused). The ops release workflows hold no personal access token; they mint short-lived tokens from the three release Apps (org-owned), but each App's private key does not expire. If misuse of a token is suspected, suspend the App's installation first, then rotate the key. Make a new key on the App's settings page (Private keys), straight into the ops secret it replaces, then delete the old key there; keep one key per App; note the rotation date on the incident. Deleting a key stops new tokens, but a token already minted stays valid for up to one hour, for an exposed key too (a token may have been minted just before the key was deleted): suspend the installation to cut off such a token at once, or wait out the hour, then re-check the repositories for writes you did not make. The three Apps: the read App (read-only on `batonly-public`, contents and checks, so no writes to check) is used by `release.yml` and by the reads in `publish-update.yml` (plan, build, rebuild, desktop, package, publish; checkout and merge-gate read); the publish App writes to `batonly-releases` from `publish-update.yml`; the tag App does the tag preflight and the tag on `batonly-public` from `publish-update.yml`. Check the repository each write App is installed on for writes it did not make (the tag App: tags, branches and releases in `batonly-public`; the publish App: `batonly-releases`).

**Rotate**

The step-by-step checklist is the [key rotation runbook](key-rotation-runbook.md).

1. Generate a new **standby** key ([releases.md § Owner setup](../dev/releases.md#owner-setup)), have the owner keep a copy, and record the new key ID.
2. **Sign with the standby, not the compromised key** ([releases.md § Key rotation](../dev/releases.md#key-rotation), Emergency rotation). Every build embeds a standby key beside the current one, its secret held by the owner. The emergency release is signed by the standby and embeds `{standby, new standby}`; the compromised key moves to `minisign-retired.pub`. A client that has verified it refuses a release signed by the compromised key from then on (the key floor). If the feed release the compromised key signed carries a later signing time, follow the timing note there: within a day, wait until it has passed; more than a day ahead, the publish guard's `rotation` input skips only that time comparison, never a signature check.
3. **Not fully built yet (#263):** the design is in place, the scripts, publish guard, client trust rules and desktop app follow in #263's tasks 2 to 5. Until the client side (tasks 4 and 5) has shipped in a release, and for any install from before the standby key shipped, the fallback is manual: users reinstall from a download they check against the new public key, obtained through the independent channels below.
4. **Residual race** (threat model R18): until a client has seen a standby-signed release, the compromised key can still sign a release it accepts. The advisory and the manual reinstall cover it.
5. If **both** the current and the standby key are lost or compromised, there is no in-band path: released apps can't verify any new release ([production-readiness.md](../production-readiness.md), one-way door 10). Same fallback: a manual reinstall. Losing only the current key is the planned case: the standby signs.

**Publish the new key through a channel independent of the compromised one.** The repository and the releases repository are controlled by the same GitHub account as the key, so they can't vouch for the new key alone. Publish the signing key's full public key (the base64 line of its `minisign.pub`) and its key ID in the advisory **and** on the project site `batonly.ai` **and** in the repository README, **before** running Publish update for the emergency release, (accepted by the owner, 1 Dec 2026: [releases.md § Key rotation](../dev/releases.md#key-rotation)). The site is the channel that doesn't depend on the GitHub account. It is not set up yet; set it up before the first public release.

**Tell users.** A critical advisory: which releases may be affected, how to tell a genuine package (verify `SHA256SUMS` against the new public key with minisign), and what to do (install the emergency release, or reinstall by hand). Note that the release key does not touch device keys, peers or task data: a key compromise matters only if a malicious update was installed, and then the update's code had the user's full access.

Related limits: a feed can still be frozen on a validly signed older release for a client that never saw a newer one, which learns of it only from the 90-day warning of `batonly update` (SC-07, #578; the desktop app compares signing times too since #854, with the same refusals and the 90-day stale warning of #874 and #890: [releases.md § Auto-update](../dev/releases.md#auto-update-pinned-to-the-release-key); for a rotation see the [key rotation runbook](key-rotation-runbook.md)); the release workflow has no second-person approval on the free plan ([releases.md § Where secrets live](../dev/releases.md#where-secrets-live)).

## Playbook B: a bad release

A release that is broken or has a security bug, but was built and signed by us. (If it was not built by us, it is Playbook A.)

How updates behave, which sets what we can do:

- The **desktop app** checks 15 seconds after start and every 6 hours and shows a banner; it installs only when the user clicks **Install and restart**. So a bad release spreads as users click, not all at once.
- **`batonly update`** never checks in the background; users run it. It keeps the previous binary as `batonly.old` for a manual roll back. A running connector keeps the old version until it restarts ([connector.md](../dev/connector.md)).
- Both install **only newer versions**. We can't push users back to an older release; the fix must be a new, higher version.

Steps:

1. **Yank:** delete the bad release from the public releases repository (or, if a fixed release is ready, publish that). Clients that haven't updated stop being offered it. Leave the source tag; note it in the advisory. Yanking only stops new installs; it does not recall anything. Every command-line client that already checked has recorded the bad release's signing time (SC-07, `update-seen.json`) and **refuses any release signed before it**. After a stable yank GitHub's "latest" falls back to the previous release, which those clients refuse and the rest are offered. A build signed after the previous release but before the yanked one passes the publish guard (below) and is still refused by every client that saw the yanked one. For beta, yank by publishing the fix, not by pointing the feed back. So yank, then fix forward at once.
2. **Fix forward:** cut a new release with a higher version, signed after the bad one (a fresh release run does that). Publish update refuses a tag that isn't newer than the releases repository's latest, and refuses a release whose signing time is older than the one the feed serves now (SC-07), so an older-signed build can't be pushed by mistake. The guard compares with the release the feed names now. If that release was yanked by deletion, the guard can't compare: it prints a warning and the run continues (a verification failure, or a download that fails for another reason, still stops it), so check by hand that the fix is signed after the yanked release.
3. **Advisory** if the release had a security impact: affected versions, the fixed version, and for CLI users how to roll back with `batonly.old` until they can update.

## Playbook C: relay breach

The relay is end-to-end blind by design: it holds no decryption keys and only handles signed, sealed envelopes ([relay.md](../protocol/relay.md); threat model RL-1, RL-8). Devices have no accounts or passwords there: they sign a fresh challenge with their device key on each connection ([relay.md § Device auth](../protocol/relay.md#device-auth)), so there is nothing for users to reset.

**What an attacker who controls the relay gets** ([relay.md § What the relay can and cannot see](../protocol/relay.md#what-the-relay-can-and-cannot-see)):

- Metadata: which devices are paired with which, when each connects and from which IP, envelope headers and padded sizes, blob sizes and readers, stream timing and byte counts. The relay database keeps connection logs for up to 7 days, and the attacker sees everything from the moment of the breach.
- Ciphertext: queued envelopes and stored blobs, and anything recorded while in control.
- Availability: the relay can drop, delay or replay envelopes (receivers detect replays and gaps) and refuse service.

**What is not exposed:** task content, task IDs and message types, file names, agent names, grants, caps, model keys, usage, blob contents, stream contents, the pairing secret and safety code. A relay can't forge or alter an envelope.

**One caveat:** envelopes have no forward secrecy (threat model EN-1, R1). Ciphertext recorded during a breach can be read later by whoever also obtains the recipient device's encryption private key. Forward secrecy is planned after the first public release (#303).

**Steps for a relay we run:**

1. Take the relay off line, keep its disk and logs for analysis, and assess how the attacker got in. The hosted relay's VM also runs an unrelated service (threat model RL-8): treat a breach of either as a breach of both.
2. Rebuild the host from a clean image, then deploy a relay build checked against its CI-published SHA-256 (the staging relay's operations guide, § Deploy and upgrade; private relay-operations repository).
3. Rotate everything the host held: the TLS certificate and key (the staging relay's operations guide, § Rotating the certificate; private relay-operations repository), credentials for the host, and any storage or CDN credentials the relay used.
4. Clients reconnect on their own. Envelopes lost with the old mailbox are recovered by the normal paths: A asks B's connector again (`GetTask`), and B keeps results for 30 days ([task-lifecycle.md](../protocol/task-lifecycle.md#reconciliation-on-as-side)).
5. Tell users: what period was affected, what metadata was exposed, that content was not, and the no-forward-secrecy caveat above. Users who suspect a device was also compromised should unpair and pair again ([pairing.md § Key rotation](../protocol/pairing.md#key-rotation); A and B can't yet rotate their own device key, see [mvp-decisions.md](../mvp-decisions.md)).

A bug in the relay software itself also affects people who run their own relay: publish an advisory for the relay like for any component, and say whether self-hosters must upgrade.

## Playbook D: a vulnerability in the app or the protocol

1. **Triage** (target: 7 days). Reproduce it, and decide the severity and which components are affected: desktop app, CLI, connector, relay, protocol. Check whether it is a documented, accepted risk (threat model, residual risks); if the report shows it is worse than documented, treat it as new.
2. **Fix in private** in the advisory's fork, with a regression test and a review recorded on the pull request (for a project bot's pull request, when the gate names one account for both roles, one account gives the verdict and approval; not two-person control). Do not describe the problem in public commits, PR titles or issues until the advisory is out.
3. **Protocol changes.** A fix that changes the wire format needs a new version: the envelope header's field set is closed in v1, so a header change means a v2 that the relay and every client must accept beside v1 for a transition period ([envelope.md](../protocol/envelope.md); [production-readiness.md](../production-readiness.md), item 1). Update the spec, its schemas and examples, and run `docs/protocol/validate.py`. If old clients would stay vulnerable, the advisory says so and gives a date after which the relay or peers refuse them.
4. **Release** the fix as a new version (Playbook B's update notes apply), then **publish the advisory** with a CVE where warranted, crediting the reporter. Tell the reporter before it goes out.

## Known gaps

- Rotation of the release key with a standby key, CLI and desktop: designed, being built in #263 (tasks 2 to 7); freeze protection for the update feed (#207, SC-07): the CLI and, since #854, the desktop app (key set `batonly_update::ReleaseKeys`, signing-time floor in the shared `update-seen.json`, refusals such as `update_signed_before_seen`) refuse releases signed before the newest seen, and both warn after 90 days (`update_stale`; the app's probe of a manifest with nothing newer, #874 and #890). Steps for a rotation: [key-rotation-runbook.md](key-rotation-runbook.md).
- An independent channel for publishing a new release key (`batonly.ai` plus the README; the default was accepted by the owner on 1 Dec 2026): not set up yet, to be written before the first rotation.
- Release keys: the owner holds a copy of the current key (key ID `D18D30DE150034F6`) and the standby key himself, not on a hardware key and not on paper. The standby key of 2 December 2026 (key ID `90836587915A8BC2`) was never used, its secret half was not found, so nobody can sign with it and retiring it takes nothing away; it is retired, and its public half is in `scripts/release/minisign-retired.pub`. B was never used to sign anything and never will be, even if it turns up. Builds 0.9.4 to 0.9.6 trust A, and B in name only; until a person has installed a build that carries C (0.9.7 or later), a loss or theft of A means a manual reinstall for that person. C may sign only after the overlap rule (2 releases and 180 days) or in an emergency, for those who already carry it. The new standby key (key ID `1561698D74ACEF62`) was made on 30 December 2026. Better custody (separate offline copies, a hardware key and paper backups) is an open improvement ([releases.md § Owner setup](../dev/releases.md#owner-setup), step 3.5).
- Forward secrecy for envelopes: after the first public release (#303).
- Device and encryption secrets are in owner-only files, not the OS key store (threat model R12), and devices can't rotate their own device key yet ([mvp-decisions.md](../mvp-decisions.md)): after a device compromise, the only remedy is to unpair and pair again.
