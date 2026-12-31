# Contributing to Batonly

Thank you for helping. This page covers how to start, what we ask of a pull request, and how the repository works. Who decides and how fast we respond is in [GOVERNANCE.md](GOVERNANCE.md). By taking part, you agree to follow our [Code of Conduct](CODE_OF_CONDUCT.md).

## Where to ask

- **Questions and ideas:** GitHub Discussions in [the public repository][public-repo].
- **Bugs:** open an issue with the bug form. Include your OS, the Batonly version (`batonly --version`), the agent runtime and its version, and the output of `batonly connector doctor` if the problem is on the sharer's side (the person whose agent is being shared). Remove keys, tokens and other people's data first.
- **Security problems:** never in a public issue, pull request or discussion. Follow [SECURITY.md](SECURITY.md): use GitHub's private vulnerability reporting, or email security@batonly.ai.

## What Batonly is not

Batonly does one thing: you send a task to a friend's AI agent and get the result back. To keep it that way, it is not:

- **A chat.** No message threads, no chat screens, no talking to an AI. You send a task and you get a result.
- **A settings panel.** Batonly picks the setting for you. An option is added only when it makes a person's task much easier.
- **Something for technical people only.** A friend opens a link: nothing to install, and nothing to type that looks like a key, a code or an ID.
- **A way to hand over your whole agent.** A friend gets only what the owner has switched on, and nothing else.
- **A security quiz.** The protections are on from the start. Main screens do not ask about them or warn about them unless something is wrong. Settings that must exist live on a separate screen.

If you propose a new screen, button or setting, show how it makes the task much easier for an ordinary person. If it does not, we will say no, kindly and early. That is not a verdict on you or on the idea.

## Your first contribution

The most useful first contributions aren't small code changes. They are reproducing bugs and testing new runtime versions on machines we don't have.

### Build and run the tests

Batonly is a Rust workspace. Install Rust with [rustup](https://rustup.rs); `rust-toolchain.toml` picks the toolchain.

```sh
cargo build
cargo test --workspace
```

The desktop app also needs Node 22 or later and pnpm. See [apps/desktop/README.md](apps/desktop/README.md):

```sh
cd apps/desktop
pnpm install
pnpm check && pnpm test
BATONLY_BACKEND=mock pnpm tauri dev   # the app with simulated peers, no relay needed
```

### Reproduce a bug

Pick an open bug and confirm it, or rule it out, on a system we don't test on: another Linux distribution, Windows edition or macOS version. Comment on the issue with your OS and version, the Batonly version, and exactly what you did and saw. A confirmed reproduction is often worth more than a fix.

### Test a runtime version

Batonly works with AI agent runtimes (OpenClaw and Hermes Agent) that run on the sharer's computer. We test against fixed versions of each, listed in [`scripts/contract/versions.env`](scripts/contract/versions.env):

- **OpenClaw:** `OPENCLAW_PINNED` (an npm version), with the Node version in `NODE_VERSION`.
- **Hermes Agent:** `HERMES_PINNED` (a commit), with the Python version in `HERMES_PYTHON`.

The contract tests check that Batonly still controls the runtime safely: which tools it may use and what it may read. A new runtime release is supported only after these tests pass on it and we've reviewed its security settings; until then it is "not supported yet", not a bug ([docs/dev/scope.md](docs/dev/scope.md)). Running the tests against a new release is a real help. The tests use a fake model inside the test process, so they need no provider and no API key. Install into a fresh, empty directory, never over your own runtime setup. The Hermes script needs [uv](https://docs.astral.sh/uv/):

```sh
scripts/contract/install-openclaw.sh latest /tmp/rt/openclaw   # or pinned, or a version
scripts/contract/install-hermes.sh latest /tmp/rt/hermes       # or pinned, or a git ref; needs uv
BATONLY_CONTRACT_OPENCLAW=/tmp/rt/openclaw cargo test -p batonly-connector --test contract_openclaw -- --nocapture
BATONLY_CONTRACT_HERMES=/tmp/rt/hermes cargo test -p batonly-connector --test contract_hermes -- --nocapture
```

Open an issue with the runtime version and the summary the test prints at the end (a pass or fail for each stage). Failures are the most useful part. The details, including how the tests isolate the runtime, are in [docs/dev/connector.md](docs/dev/connector.md#runtime-contract-tests).

### Other good first contributions

- A troubleshooting entry, written from a problem you actually hit.
- A review of an open pull request: run it, try to break it, and say what you found.

## Before you open a pull request

- **Open an issue first** for anything over about 50 lines, and for any change to the protocol.
- **Keep your first pull request to about 200 changed lines.** Split larger work.
- **Disclose AI assistance.** AI-assisted contributions are welcome. Say in the pull request's **AI tools used** section which tools you used and for what. You must be able to explain every line you submit.
- **Security-sensitive paths** need an issue first, a `SECURITY: READY` verdict ([how a pull request is reviewed](#how-a-pull-request-is-reviewed)), and approval at the exact head by the project's reviewer/approver account named in `scripts/ci/landing-gate.json` (`batonly-bot`; see [GOVERNANCE.md](GOVERNANCE.md)): the core crypto in `crates/batonly-core`, `docs/protocol`, `docs/security`, the updater (`crates/batonly-update`) and the release workflows. This is to protect users, not to keep you out. For a project bot's pull request, when the gate names one account as reviewer and approver, one account gives both the verdict and approval; that is not two-person control.
- **Do it, test it, write about it.** A change isn't done until it has tests and the docs it affects are updated in the same pull request.
- **Sign the CLA** when Batonly's contributor-agreement bot asks on your first pull request (see [below](#the-cla)).

We aim to give a first review within 7 days. See [GOVERNANCE.md](GOVERNANCE.md) for the response times we keep.

## How a pull request is reviewed

Every pull request needs a **READY** verdict in a review comment on its exact head before it merges. For an outside contribution, a reviewer gives the verdict and the project's approver account approves. Project bots open pull requests through project automation accounts: the Builder App (`batonly-builder[bot]`) and the project user account (`batonly-bot`). The landing gate reads the reviewer and approver from `scripts/ci/landing-gate.json` and pins both identities by login, numeric user id and account type; when that file names one account for both roles, that account gives both the `READY` verdict and the approval. One account is not two-person control, and the landing gate checks both the verdict and approval at the exact head.

A change on a security-sensitive path (the list under [Before you open a pull request](#before-you-open-a-pull-request)) or one whose issue says "Security review: yes" needs **SECURITY: READY** in the verdict as well, from the reviewer account after reading the change for security (keys, what a stranger can send, what the shared agent can reach, what is logged). Both words are needed: `READY` without `SECURITY: READY` does not merge such a change. When the reviewer and approver are one account, the same account gives both lines; that is not two-person control.

## Code style

- Format with `cargo fmt --all`.
- `cargo clippy --workspace --all-targets -- -D warnings` must pass. The workspace forbids `unsafe` code, and clippy's pedantic lints are on, so any warning fails CI.
- Add tests with the change. `cargo test --workspace` must pass.
- If you change Windows-specific code, run clippy and the tests on Windows too, before you push.
- New dependencies need a license on the allowlist in `deny.toml`.

The main checks CI runs are listed under [CI checks](#ci-checks).

## The CLA

We ask you to sign a Contributor License Agreement once, through Batonly's contributor-agreement bot, on your first pull request. Read the [individual CLA](.github/CLA.md) before you sign. If you contribute for your employer, your employer signs the [corporate CLA](.github/CCLA.md). The bot asks once on your first pull request and remembers you after that.

The CLA is a licence grant, not a copyright transfer: you keep the copyright in your work and give us, and everyone who receives Batonly from us, a broad licence to it, including a patent licence, like the Apache individual CLA. Our pledge limits what we do with it: the apps, the command-line tool, the connector, the shared libraries, the friend's web page and the protocol specification are Apache-2.0, and the relay server is published under the Business Source License 1.1 and becomes AGPL-3.0-only four years after each version is published. Why we have a contributor agreement, and exactly what it does and doesn't do, is in [docs/LICENSING.md](docs/LICENSING.md). We don't use the DCO, so you don't need a `Signed-off-by` line.

## Branching model (Git Flow)

| Branch | Purpose | Branches from | Merges into |
| --- | --- | --- | --- |
| `develop` | **Default branch.** Integration branch that holds all code changes | — | — |
| `main` | Production releases only; every commit is a tagged release | — | — |
| `feature/<issue#>-<short-name>` | New work, one issue per branch | `develop` | `develop` (PR) |
| `fix/<issue#>-<short-name>` | Non-urgent bug fixes | `develop` | `develop` (PR) |
| `release/<version>` | Release stabilization: version bump and final fixes only | `develop` | `main` and `develop` |
| `release/beta` | The private beta: beta releases are `v0.9.N` tags on this branch, and reach testers on the beta update channel ([docs/dev/releases.md](docs/dev/releases.md#beta-channel-private-beta)). Changed by pull request only | `develop` | — |
| `hotfix/<version>` | Urgent fix to a released version | `main` | `main` and `develop` |

## Rules

- Never commit directly to `main` or `develop`; always open a pull request. From outside the project, fork the repository and open your pull request against `develop`.
- Open feature and fix PRs against `develop`. Squash-merge them, with a title that references the issue (e.g. `Relay mailbox with at-least-once delivery (#10)`).
- Merge release and hotfix branches into `main` with a merge commit, tag the release as `vX.Y.Z` (semantic versioning), then merge back into `develop`.
- Delete branches after they are merged.

## Example

```sh
git switch develop && git pull
git switch -c feature/10-relay-mailbox
# ...commit work...
git push -u origin feature/10-relay-mailbox
gh pr create --base develop --fill
```

## CI checks

[`.github/workflows/ci.yml`](.github/workflows/ci.yml) runs on every pull request to `develop`, `main`, a `feature/**` or a `release/*` branch, and on pushes to `develop`, `main`, `release/*` and long-lived `feature/phase…` branches. `release/*` is one level (`release/beta`, `release/1.2.0`): a nested name like `release/a/b` isn't a release branch and doesn't run CI as one. Other branches are covered by their pull request. Run the same checks locally before you push:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check            # cargo install cargo-deny --locked
uv run --with jsonschema --with pynacl python docs/protocol/validate.py   # protocol spec examples and vectors
```

| Check | Runs on |
| --- | --- |
| `fmt`, `cargo-deny` (licenses, advisories, bans, sources) | GitHub-hosted macOS (Apple Silicon) |
| `clippy` and `test` | Linux, Windows, macOS Intel and macOS Apple Silicon, each on GitHub-hosted runners |
| `protocol-spec` ([docs/protocol/validate.py](docs/protocol/validate.py): schemas, examples, signatures, test vectors) | GitHub-hosted macOS (Apple Silicon) |
| `desktop UI` (the desktop app's front end: types, unit tests, build) | GitHub-hosted macOS (Apple Silicon) |
| `blob store vs S3` (the blob store's S3 path against versitygw: `s3_round_trip`) | GitHub-hosted Linux |

These are the main checks. Other jobs and workflows run too; see [.github/workflows](.github/workflows).

Lints are set for the whole workspace in `Cargo.toml`: `unsafe_code` is forbidden and clippy's pedantic group warns, so CI fails on any warning. Dependencies must use a permissive license from the allowlist in `deny.toml`.

Every job runs on GitHub-hosted images (`macos-15`, `macos-15-intel`, `ubuntu-latest`, `windows-2025`), for a fork's pull request as for ours; no job runs on a machine of ours, and no repository variable or secret is read by a pull request run.

## Design changes

`docs/design-proposal.md` is the source of truth for the design. Change it through a pull request like any code change, and link the issues it affects.

[public-repo]: https://github.com/rehatch-ai/batonly-public
