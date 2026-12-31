# Governance

## Who decides

Batonly has one maintainer, who makes the decisions. There is no steering committee or foundation. Issues, reviews and pull requests are largely written by AI agents and their GitHub App, under that one maintainer. Project bots open pull requests through project automation accounts: the Builder App (`batonly-builder[bot]`) and the project user account (`batonly-bot`). `scripts/ci/landing-gate.json` names the reviewer and approver, pinned by login, numeric user id and account type, and `.github/CODEOWNERS` names the code owner for the protected paths. When those files name one account for both roles, that one account gives the `READY` verdict and the approval and is the only code owner; one account is not two-person control and does not claim an independent reviewer. The old path of entering approvals under the maintainer's personal account is replaced when those files name one account.

Batonly is developed in one public repository, which holds the code, the issues, the discussions and the outside pull requests.

- Decisions that change the code, the protocol or these rules are recorded in GitHub issues. The issue states the decision and the reasons.
- The public repo shows what is built next. Pricing, the paid exchange and security fixes are planned in private.
- Design decisions are recorded in [docs/design-proposal.md](docs/design-proposal.md) and [docs/mvp-decisions.md](docs/mvp-decisions.md), changed through pull requests like code.
- Questions and ideas go to GitHub Discussions in the public repository. A discussion that leads to a decision becomes an issue.

## Response times we keep

| What | Target |
| --- | --- |
| Security reports | Acknowledged within 24–48 hours ([SECURITY.md](SECURITY.md)) |
| New issues and discussions | Read, labeled and answered or queued twice a week |
| Pull requests | A first review within 7 days, or a label saying why not |

From the public release, we publish the median time to a first response on issues and discussions each month, in a pinned discussion.

When issues come in faster than one person can handle, we pause new feature requests before quality drops, and say so in an issue. Security reports are not affected.

We don't use bots that close issues for being stale.

## Contributions

How to contribute is in [CONTRIBUTING.md](CONTRIBUTING.md). The rules that are governance, not just process:

- **AI-assisted contributions must be disclosed.** They are welcome. Say in the pull request's **AI tools used** section which tools you used and for what. You must be able to explain every line you submit.
- **First pull requests are capped at about 200 changed lines.** Larger first contributions are split, or start as an issue.
- **Issue first** for anything over about 50 lines, and for any change to the protocol.
- **Security-sensitive paths need an issue first, a `SECURITY: READY` verdict ([how a pull request is reviewed](CONTRIBUTING.md#how-a-pull-request-is-reviewed)), and approval at the exact head by the project's reviewer/approver account named in `scripts/ci/landing-gate.json` (`batonly-bot`), which is the only code owner**: the core crypto in `crates/batonly-core`, `docs/protocol`, `docs/security`, the updater (`crates/batonly-update`), and the release workflows. For a project bot's pull request, when the gate names one account as reviewer and approver, one account gives both the verdict and approval; that is not two-person control.
- We thank every merged contribution by name in the release notes. If we miss you, tell us and we'll fix the notes.

## Who has rights on this repository

For now, only the maintainer and the project's automation acting under the maintainer's direction have these rights. Nobody outside the project can label, close or merge here. That is not a judgement on anyone's work: on this repository the right to label and answer comes only together with the right to change the code, and that stays under the maintainer's control. Project bots open pull requests through project automation accounts: the Builder App (`batonly-builder[bot]`) and the project user account (`batonly-bot`). `scripts/ci/landing-gate.json` names the reviewer and approver, pinned by login, numeric user id and account type, and `.github/CODEOWNERS` names the code owner for the protected paths; when those name one account for both roles, that account gives the verdict, approves and is the only code owner. The project’s automatic helper, which GitHub shows as github-actions, and the maintainer’s tools under the project account label and answer on the maintainer’s instruction, using only the sentences in [docs/bot-words.md](docs/bot-words.md). If this changes, this page will say so first.

## Licenses and the pledge

The apps, the command-line tool, the connector, the shared libraries, the friend's web page and the protocol specification are under Apache-2.0. The relay server is under the Business Source License 1.1, with AGPL-3.0-only as the licence it changes to four years after each version is published. Contributions are made under a contributor agreement, which is a licence grant: you keep your copyright. The licences, the pledge, the reasons for the contributor agreement and what it does and doesn't allow are in [docs/LICENSING.md](docs/LICENSING.md).

## If the maintainer stops

Batonly has a bus factor of one. This is what that means for you:

- **The protocol is documented** in [docs/protocol](docs/protocol/README.md), with test vectors. Anyone can write a compatible client or relay.
- **The relay can be self-hosted.** You don't depend on a relay we host.
- **The CLI builds are reproducible** from this repository on Linux and macOS ([docs/dev/releases.md](docs/dev/releases.md)), so anyone can check a release or build their own. Windows builds aren't reproducible yet.
- **Release signing keys are held by the maintainer.** A fork can build Batonly, but only builds signed with those keys auto-update. A fork has to be installed by hand.
- **Emergency access.** If the maintainer can't continue, the code, the protocol and the self-hosting guide let anyone carry on. No second person has access to the code, the hosted relay or the signing keys yet. The project's helper bots and the Builder App push and open code under the maintainer's direction; the reviewer/approver account named in `scripts/ci/landing-gate.json` gives verdicts and approvals, and once the required checks pass the Builder App can merge. When the gate names one account for both roles, one account fills both review and approval roles for project bot pull requests, which is not two-person control. A helper bot is the named deputy for the security mailbox: it tells the maintainer that a new mail has come. It cannot act in the maintainer's place.
- **If we decide to end the hosted relay, we give at least 90 days' notice and keep it running until then.** You can export your data during that time, and the [self-hosting guide](docs/self-hosting.md) lets you run your own relay. Nobody is left stranded.
