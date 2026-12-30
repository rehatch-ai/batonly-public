# Security policy

Batonly lets one person run tasks on another person's AI agent, so a security bug can expose someone else's data, money or machine. We take reports seriously and are grateful for them.

## Supported versions

Batonly is before 1.0. Only the **latest release** gets security fixes; we don't backport to older releases. If you run an older version, update first (`batonly update`, or the desktop app's update banner) and check whether the problem is still there.

| Version | Supported |
| --- | --- |
| Latest release | Yes |
| Anything older | No |

## Reporting a vulnerability

**Please don't report security problems in public issues, pull requests or discussions.**

- **Preferred:** GitHub private vulnerability reporting on [this repository, the public one][public-repo]. Open its **Security** tab and choose **Report a vulnerability**. The report stays private between you and the maintainers, and we can work on the advisory with you there.
- **Alternative:** email **security@batonly.ai**, if you can't use GitHub or would rather not. The maintainer reads the mailbox. The named deputy is a helper bot: it passes on that a mail has come, and the maintainer reads it.

A report goes to those two places and nowhere else. Don't send it to a contributor or a bot, don't post it as a comment, and don't open an issue, pull request or discussion about it: if you do, the maintainer will hide it once it is seen and ask you to send it again privately.

Please include as much of this as you can:

- What is affected: the desktop app, the `batonly` CLI, B's connector, the relay server or the protocol, and the version (`batonly --version`, or the version the desktop app shows) and operating system.
- What an attacker can do, and what they need first (for example: a paired peer, the relay operator, a process on the same machine, someone with only the pairing link).
- Steps to reproduce, a proof of concept, or the code path, plus any logs. Remove keys, tokens and other people's data from what you send.
- Whether you have told anyone else, and any date you plan to publish.

## What happens next

| Step | Target |
| --- | --- |
| We acknowledge your report | Within 24–48 hours |
| We confirm or rule out the problem and tell you its severity | Within 7 days |
| Fix released and advisory published | By severity, from confirmation: **critical** as fast as we can, aiming for 7 days; **high** 30 days; **medium** 90 days; **low** in a regular release |

We will keep you updated while we work on it and tell you before we publish.

## What is public, and when

Batonly is developed in this one repository, in the open, and outside pull requests are welcome under the rules in [CONTRIBUTING.md](CONTRIBUTING.md). Our rule is that a security fix is **not** published here before it is released: it is made in the private fork of the security advisory, reviewed there and tested from a separate private repository before the release, and the fix, the release and the advisory are published **together**, with you credited in the advisory. Once the advisory is out, the advisory and the fix are public for everyone.

Our process for a security fix is to write and review it in a temporary private copy of this repository that GitHub creates inside the security advisory, so only the people on the advisory can see it. GitHub's automatic checks do not run in that private copy, so a maintainer will run our tests on the fix's commits from a separate private repository before it is released. We have not yet run this on a real fix. We do not publish anything about the fix until the release and the advisory come out together.

The friend's web page runs in a friend's browser, so whoever publishes a new version of it could change what it does with a friend's cards. For that reason only a short list of GitHub accounts may start a publish: one GitHub login per line in `apps/friend-page/deploy/DEPLOYERS`. Today the list has one account, `sammyhuang`, the maintainer's. A GitHub account is a login, not necessarily a single person, and it can be a bot's. The publish job is written to run in a protected environment that needs a named reviewer's approval, but that environment is not set up yet; until it is, the publish stops before anything is uploaded. When it is set up, the list and that approval will be changed together. The page is not released yet, and the workflow that would publish it is not in this repository.

Advisories are published as **GitHub Security Advisories** in this repository, with a CVE where one is warranted. Resolved advisories, including issues found and fixed before the first public release, will be listed in the repository's **Security** tab. There are none yet. We credit reporters in the advisory unless you ask us not to.

## Coordinated disclosure

We ask you to give us **90 days** from your report before you publish details, or until a fix is released and the advisory is out, whichever comes first. If a problem is being exploited in the wild, we may publish sooner, and we'll tell you. If we need longer, we'll explain why and agree a date with you.

## Scope

In scope:

- The **desktop app** (A's app) and its updater.
- The **`batonly` CLI**, including `batonly update`.
- **B's connector**: how it receives tasks, applies grants, approvals and caps, drives the agent runtimes, and isolates one requester from another and from B's own data.
- The **relay server** (`batonly-relay`), including self-hosted deployments of it.
- The **protocol**: envelopes, pairing, grants, Agent Cards, usage records, task lifecycle and streams, as specified in [docs/protocol](docs/protocol/README.md), and the release signing and update process ([docs/dev/releases.md](docs/dev/releases.md)).

Out of scope:

- Bugs in third-party software Batonly uses, such as the agent runtimes (OpenClaw, Hermes), OpenRouter, Microsandbox or E2B. Please report those to their maintainers. **Do tell us** if Batonly uses one of them in an unsafe way, for example by configuring it insecurely, passing it data it shouldn't see, or relying on a guarantee it doesn't give.
- Risks we already document and accept, listed in [docs/security/threat-model.md](docs/security/threat-model.md) (residual risks), unless you can show they are worse than described there.
- Attacks that need full control of the user's own operating system account, or physical access to an unlocked machine.
- Denial of service by flooding a relay you don't operate, social engineering, and spam.
- Findings from automated scanners without a demonstrated impact.

## Safe harbor

We won't pursue or support legal action against you for security research that is done in good faith and follows this policy. That means you:

- test only against your own installs, your own devices and peers you control, or a relay you run yourself;
- don't access, change or keep other people's data, and stop and tell us if you come across any;
- don't degrade service for other users of a relay we host;
- give us reasonable time to fix the problem before you disclose it, as described above.

If you're unsure whether something is allowed, ask us first at security@batonly.ai.

## Bug bounty

There is no bug bounty programme yet. We will credit you in the advisory.

## More

- How we handle incidents, such as a leaked signing key or a relay breach: [docs/security/incident-response.md](docs/security/incident-response.md).
- What Batonly protects, from whom, and the risks it accepts: [docs/security/threat-model.md](docs/security/threat-model.md).

[public-repo]: https://github.com/rehatch-ai/batonly-public
