# Release key rotation: the owner's runbook

For the owner. Plain words, no code you have to write. The design behind it is in [releases.md, Key rotation](../dev/releases.md#key-rotation) (workshop issue 263); a compromise starts at [Playbook A](incident-response.md#playbook-a-release-signing-key-compromise). This runbook is the checklist you follow while it happens.

The words, once: the **current key** signs every release now. The **standby key** is a second key every app and command-line build already trusts, kept by the owner, that signs nothing until a rotation. A **rotation** makes the standby the new current key and brings in a new standby. A **retired key** is one we no longer trust.

## What needs your decision before the first real release

These were recorded as defaults in releases.md and are now final: the owner accepted all of them on 1 Dec 2026 ("all recs").

| Decision | Default |
| --- | --- |
| The standby key ships from the first beta on | Yes (accepted by the owner, 1 Dec 2026; the current standby key was made 30 Dec 2026) |
| Clients remember retired keys by observation (no signed epoch number in the release) | Yes |
| One retired-key list for stable and beta | Yes |
| The standby secret is held by the owner himself, apart from the current key's copy; separate offline copies (on a hardware key and on paper) are an open improvement | Open improvement |
| A key may sign only after 2 releases and 180 days (whichever is longer) from the first release that carries it | Yes |
| New keys are announced on batonly.ai and in the README as well as GitHub | Yes |
| Planned rotation every year, or sooner if the key is old or its custody changed | Suggested, not yet written down as a default |

## Before anything: creating the standby key (once)

**Standby keys:** the owner holds a copy of the current key (key ID `D18D30DE150034F6`) and the standby key himself, not on a hardware key and not on paper. The standby key of 2 December 2026 (key ID `90836587915A8BC2`) was never used, its secret half was not found, so nobody can sign with it and retiring it takes nothing away; it is retired, and its public half is in `scripts/release/minisign-retired.pub`. B was never used to sign anything and never will be, even if it turns up. The new standby key (key ID `1561698D74ACEF62`) was made on 30 December 2026, and its public half is committed as `scripts/release/minisign-next.pub`. Builds 0.9.4 to 0.9.6 trust A, and B in name only; until a person has installed a build that carries C (0.9.7 or later), a loss or theft of A means a manual reinstall for that person. C may sign only after the overlap rule (2 releases and 180 days) or in an emergency, for those who already carry it. The release plan step requires a standby key (`--require-standby`). Better custody (separate offline copies, a hardware key and paper backups) is an open improvement. The steps below are how a standby key is made.

1. Use a trusted computer of your own that does not hold the current key's copy.
2. Work in a scratch folder **outside the repository**, so the secret can never be committed by accident: `d=$(mktemp -d) && chmod 700 "$d" && cd "$d"`. Then generate the key the same way as the current one ([releases.md, Owner setup step 3](../dev/releases.md#owner-setup)): `minisign -G -W -p minisign-next.pub -s minisign-next.key`. It has no password because a GitHub secret can't type one; its protection is where you keep it. The repository's `.gitignore` now also ignores `*.key` and `minisign-next.key` as a second guard, but do not rely on it.
3. Keep `minisign-next.key` with the owner himself, apart from the current key, not on a hardware key and not on paper. Better custody (separate offline copies, a hardware key and paper backups) is an open improvement. Then **shred the scratch copy**: delete the file (`rm -P` on macOS, `shred -u` on Linux; on an SSD neither is a guarantee, so prefer a machine whose disk you will wipe or discard) and remove the scratch folder. Write down who can fetch each copy and where it is (production-readiness "Still open").
4. Copy only `minisign-next.pub` into `scripts/release/` and commit it in a PR. The secret file never enters the repository or a GitHub secret before a rotation.
5. Check the key ID with `python3 scripts/release/keyset.py key-id scripts/release/minisign-next.pub` and note it down.
6. Once it is committed, turn the warning into a rule: add `--require-standby` to the plan step's key check in `release.yml` (a workflow edit, pipeline reviews it). **Done for the first standby key** (patch 03b, #263); for a later standby key nothing changes, the rule stays on.

**The standby never signs anything early, not a test, not a drill.** One release signed by it and served by a channel makes every client that sees it refuse the current key for good, and the next release signed by the current key then reaches nobody. The release scripts refuse it unless a flag is passed that no workflow passes.

## Pre-flight: before you sign any rotation release

A rotation release is signed by the standby key B. A client can only accept it if its build already carries B. So B must have **shipped in released builds first**. Do not skip this: if B hasn't shipped, no installed app or command line can verify the rotation release, and nobody updates.

Tick every box, in this order (the new key files come first because the pre-flight check reads them):

- [ ] Both new key files are ready (B as `minisign.pub`, the new standby C as `minisign-next.pub`, A in `minisign-retired.pub`) and `python3 scripts/release/keyset.py check scripts/release --require-standby` says "release key files: ok".
- [ ] **The overlap rule is met.** A key may sign only once every supported client embeds it: **2 releases and 180 days, whichever is longer, after the first release that carries it.** This is the default recorded in releases.md ([Key rotation, Planned rotation, point 3](../dev/releases.md#planned-rotation)); the owner accepted it on 1 Dec 2026, so it stands. The script cannot check it, because it needs the release dates. Count by hand: find the first release whose files contained B, and check both the number of releases since and the date.
  - In an **emergency** the full overlap may be impossible to wait for, but B must still have shipped in builds clients already run. Only clients that carry B can accept the emergency release; for the others, and if B has not shipped at all, there is no in-band path: tell users to reinstall by hand (Playbook A). releases.md doesn't give a shorter overlap for an emergency, so treat anything shorter as your own call, and write it in the incident log.
- [ ] The last published release's `scripts/release/minisign-next.pub` is B's key. Get that release's key files with a scratch checkout of its tag: `git worktree add "$(mktemp -d)/prev" <last-release-tag>` (note the folder it prints; the key files are in its `scripts/release`). **Never use `main`, your working tree or the branch you are about to release as the previous folder**: they hold the new keys, so the check would prove nothing (the script refuses the same folder or identical key files, but it can't tell a wrong folder that differs). Then run `python3 scripts/release/keyset.py preflight <scratch>/prev/scripts/release scripts/release` (add `--allow-retired-signing` for a planned rotation whose first release is signed by the old key A). It must print that the previous release's builds embed the signing key; it refuses and says why otherwise. Remove the scratch checkout afterwards (`git worktree remove <scratch>/prev`).
- [ ] The announcement is live (planned and emergency alike), before Publish update.

## When to rotate

- **Planned**: once a year, when the current key is old, or when the people or devices that could reach it change. You decide; there is no rush and no one affected.
- **Emergency**: the current key, or your GitHub account, may be exposed. Start with Playbook A's "Contain" steps first (secure the account, delete the signing secret, check the public releases repository), then come back here.
- **Both keys lost or exposed**: no in-band path exists. Apps already installed can't verify any new release. Everyone reinstalls by hand from a download they check against the new public key. See Playbook A.

## Planned rotation (A is current, B is standby, C is new)

Do these in order. Nothing is urgent, so take the time to check.

1. Make the new standby C, as above. Note its key ID.
2. **Announce first.** On batonly.ai and in the README publish: A's and B's key IDs, and B's full public key (the long base64 line of its `.pub` file). Users check against the full key, not the ID. The key ID is only a label.
3. Open a PR that makes the file changes: `minisign.pub` becomes B's key, `minisign-next.pub` becomes C's, and A's key goes into `minisign-retired.pub`. Run `python3 scripts/release/keyset.py check scripts/release --require-standby`; it must say "release key files: ok".
4. Put B's secret into `RELEASE_MINISIGN_SECRET_KEY` (environment `release`). Fetch it from where the owner keeps it, paste, and close.
5. Cut the release as usual ([Cutting a release](../dev/releases.md#cutting-a-release)). It is signed by B and carries `{B, C}`.
   - If some supported client is older than the release that first carried B, the release can instead be signed by A (`signing.pub` = A) with the flag `--allow-retired-signing`, and Publish update's `retired_signing` input. Use this only if you know such clients exist.
6. Run **Publish update**. Leave `rotation` off.
7. Wait for the overlap: C may become the signing key no earlier than 2 releases and 180 days after the first release that carries it.
8. **Check on a test machine**: an installed older build runs `batonly update`; it must print "Release key changed" and then update. Run it again; there should be no second message. A desktop app should update and keep working.
9. Delete A's secret from every place (the old backup included), after the overlap.

## Emergency rotation (A is compromised, B is not)

1. **Contain** (Playbook A, "Contain"): the account, then delete the signing secret from the `release` environment, then check the public releases repository and the feed.
2. Make the new standby C.
3. Open a PR: `minisign.pub` = B, `minisign-next.pub` = C, A into `minisign-retired.pub`. Check it as in the planned rotation. Put B's secret into `RELEASE_MINISIGN_SECRET_KEY`.
4. **Publish the advisory and the key change** (A's and B's key IDs, B's full public key) on batonly.ai, the README and GitHub **before** running Publish update.
5. **Look at the signing time of the release the feed serves now.** Publish update refuses a release signed before it.
   - Same day or earlier: nothing special.
   - Up to one day ahead of the clock (the compromised key may have dated it): wait until that time has passed, then publish. `rotation` does not help here.
   - More than a day ahead: run Publish update with `rotation` on. It skips only that one time comparison, and only when the feed release was signed by a retired key. Any user whose clock runs ahead may still need to reinstall by hand.
6. Cut the release, signed by B, and run Publish update.
7. Delete A's secret everywhere. Then do the "After" list.

**Be honest with yourself and with users about what this does not fix.** Until a client has seen a release signed by B, it still trusts A, so anyone holding A's secret can still sign a release that client accepts. Rotation narrows that window; it does not close it. That is why the advisory and the manual reinstall matter, and why you contain first and keep the feed clean (releases.md calls this the residual risk, threat model R18).

## After a rotation (both kinds)

- Standby C exists and the owner holds it; custody written down.
- Owner setup in releases.md names the new key IDs.
- Run the drill commands below on a throwaway checkout to prove the scripts still behave.
- Write a line in the incident log: date, which kind, why, who did it.

## What users see, and the refusal codes

The command line (`batonly update`) and the desktop app word the same refusals differently. The codes are shared.

| Where | What it says | Code | What it means | What you or they do |
| --- | --- | --- | --- | --- |
| Command line | "Release key changed: the latest release is signed by Batonly's next release key" | none (a notice) | The client saw a release signed by the standby and now trusts only that key. | Nothing. It matches your announcement. With no announcement, treat it as a possible compromise. |
| Desktop app | No note in the update dialog yet (the change is recorded; a notice is shown in Settings once #874 is released; until then it goes to stderr only, which a Windows release build loses) | none | Same as above. | Same as above. |
| Command line | "the release offered names a retired key (key ID ...)" | `update_key_retired` | A release signed by a key this computer has already seen retired. | Do not install it by hand. After a real rotation this should not appear; report it, because it can mean someone is serving old-key releases. |
| Desktop app | "The update is signed by a release key Batonly no longer uses, so it was ignored. Don't install it by hand; please report it." | `update_key_retired` | Same. | Same. |
| Command line | "the release offered is signed by a key this build doesn't trust (key ID ...)", with the steps to reinstall | `update_key_unknown` | The build missed a rotation, or the release isn't Batonly's. | Download the current release, check it against the full public key on batonly.ai (below), and reinstall. Two generations behind always means this. |
| Desktop app | "The update is signed by a key this version of Batonly doesn't know, so it was ignored. If Batonly has announced a new release key, download the current version from the download page and install it over this one." | `update_key_unknown` | Same. | Same. |
| Command line | "the release offered was signed on ..., before the newest release this computer has already seen on this channel" | none | A replay of an older release, or a rotation release dated before the last one served. | Try later. For a rotation, see step 5 of the emergency list. |
| Desktop app | "The update offered is older than one this computer has already seen, so it was ignored. Try again later; if it keeps happening, please report it." | `update_signed_before_seen` | Same. | Same. |
| Command line | "signed on ..., later than this computer's clock allows" | none | The release is dated more than a day past the computer's clock. | Check the computer's clock. |
| Desktop app | "The update's signing date is later than this computer's clock allows, so it was ignored. Check the date and time settings." | `update_signed_in_future` | Same. | Same. |

How a user checks a release by hand: `minisign -Vm SHA256SUMS -P <full public key from batonly.ai>`, then `sha256sum -c SHA256SUMS --ignore-missing` (on a Mac, which has no `sha256sum`, use `shasum -a 256 -c SHA256SUMS --ignore-missing`). A key ID alone proves nothing, because anyone can make a key with the same ID.

## Mistakes and how to recover

- **The standby signed early.** Clients that saw it now refuse the current key. Do not publish a release signed by the current key; it reaches none of them. Treat it as the rotation that has now happened: the standby B becomes `minisign.pub`, A goes to `minisign-retired.pub`, and you **create a new standby key C** (the scratch-folder steps above), then announce and carry on from step 3 of the planned list. Check with the pre-flight list first: B has shipped by definition, but C has not.
- **A client lost its `update-seen.json`.** It forgets retired keys and signing times. A build that still carries the old key accepts it once more; a newer build without it still refuses it. Nothing to do; it relearns on the next standby-signed release.
- **Publish update refused with "was signed at".** The release is older than the feed's. Cut a fresh release, signed now. Use `rotation` only for the far-ahead case above.
- **Publish update refused with "is a retired key" or "--allow-retired-signing".** The signing key file names a retired key. Fix the files, or use the deliberate flag for a planned rotation's first release.
- **"--allow-standby-signing" appears in a message.** The signing key file names the standby while the current key is still current. Do not pass the flag. Commit the standby as `minisign.pub` instead.
- **Rollback after a planned rotation.** Before Publish update runs, you can undo everything: revert the key-file commit, put the old secret A back (it is not compromised, so that is safe), and delete the draft release. After Publish update, a client that has recorded the new key can't be told to trust the old one again, so there is no rollback for clients. Fix forward: publish a corrected release signed by the key the clients now trust, with a higher version. Only a manual reinstall changes what a client trusts.
- **Rollback after an emergency rotation: there is none.** The old key A is compromised, so never put its secret back and never sign with it again, even to "undo" a bad release. If the rotation release is wrong, fix forward with a higher version signed by B. The way out of any later trouble is the next rotation (B to C), which the new standby C exists for.

## The drill

The scripts and clients are rehearsed with made-up keys, never the real ones:

- Release side: `python3 -I scripts/release/test_release_rotation_drill.py` (needs the `minisign` command; CI runs it with the other release script tests).
- The pre-flight check (`keyset.py preflight`) is covered by the same Python test. Nothing runs it in CI yet: pipeline would have to wire it into the release plan step as a check of the last release's key files against the tree being released, in a workflow edit of its own.
- Client side: `cargo test -p batonly-update the_rotation_drill_end_to_end`.

The drill proves the code, not the people. The first real rotation exercises this document, so read it through with me once before it is needed.
