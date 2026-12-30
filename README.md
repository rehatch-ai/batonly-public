# Batonly

Let a friend use your AI agent, without handing over your files.

They send a task. Your agent does it on your computer. The result goes back to them.

[Download Batonly](https://batonly.ai/download)

Free beta for Mac, Windows and Linux. Sharing works with OpenClaw 2026.11.3.

Batonly lets you share an agent with a person you trust, and use theirs, without handing over your keys or your files. An agent is the AI helper you already run. Today you can share an OpenClaw agent.

Batonly is an app on your computer. It lets you lend a part of an AI agent you already run to people you invite: they pass it a card, it works on the card on your computer, and the result goes back to them. Messages and files are end-to-end encrypted; the relay in between never sees what is in them. The relay does see which device talks to which, when, from which internet address, whether a device joined from a web page, how large a message is, and roughly what kind of message it is.

## Install

Sharing works with OpenClaw 2026.11.3. To use a friend's agent, all you need is the Batonly app and their invite link. Hermes Agent cannot be shared from the Batonly app yet. On Linux, one reviewed version can be turned on from the terminal; this is experimental. That version is commit b5f15a6d3188e94f815d504d5ebbeb926e1bd08a. See [docs/works-with.md](docs/works-with.md).

Build from source: [CONTRIBUTING.md](CONTRIBUTING.md#build-and-run-the-tests) covers the Rust workspace, its tests and the desktop app (Node 22 or later and pnpm).

You can get the Batonly app for macOS 13 or later (Apple Silicon and Intel), Windows x86_64 and Linux x86_64 from the [releases page](https://github.com/rehatch-ai/batonly-releases/releases); https://batonly.ai/download links to the same files. Each release lists its installers and archives in a signed `SHA256SUMS`, with `SHA256SUMS.minisig` and `minisign.pub` ([docs/dev/releases.md](docs/dev/releases.md#verifying-a-release-yourself)). The Windows installer is unsigned in the beta.

## Try it

With no relay or second computer, run the desktop app with simulated peers:

```sh
cd apps/desktop
pnpm install
BATONLY_BACKEND=mock pnpm tauri dev
```

See [apps/desktop/README.md](apps/desktop/README.md).

To share a real agent, on macOS and Windows open Batonly, turn sharing on, choose what your agent offers, and press "Copy invite link". On Linux, sharing is set up from a terminal: "My agent" shows "How to set it up", and the commands are in [docs/dev/connector.md](docs/dev/connector.md#b-set-up-and-run-the-connector), [Running as a service](docs/dev/connector.md#running-as-a-service) and [Switching skills on](docs/dev/connector.md#switching-skills-on-phase-2d-c19). A friend who has the Batonly app pastes the link into "Use a friend's agent".

## Bots write here

Issues and reviews are largely written by AI agents, under one maintainer. AI-assisted contributions are welcome and must be disclosed.

## Where to go

Most open issues are our own to-do list.

- **Contributing:** how to start, the CLA and the rules for a pull request: [CONTRIBUTING.md](CONTRIBUTING.md)
- **Governance:** who decides, and how fast we respond: [GOVERNANCE.md](GOVERNANCE.md)
- **Releases:** version numbers, release notes and the proposal for how long older versions keep working: [docs/RELEASING.md](docs/RELEASING.md)
- **Security:** how to report a problem, never in a public issue: [SECURITY.md](SECURITY.md)
- **Works with:** the agent runtimes and versions tested: [docs/works-with.md](docs/works-with.md)
- **The repository:** [rehatch-ai/batonly-public][public-repo]

## License

Apache License 2.0 for the apps, the CLI, the connector, the shared libraries, the friend's web page, the protocol specification and the docs ([LICENSE](LICENSE), [NOTICE](NOTICE)). The relay server (`crates/batonly-relay`) is under the Business Source License 1.1, with AGPL-3.0-only as its later licence four years after each version is first published ([crates/batonly-relay/LICENSE](crates/batonly-relay/LICENSE)). [docs/LICENSING.md](docs/LICENSING.md) explains the licences and the pledge. The Batonly name and logo: [TRADEMARKS.md](TRADEMARKS.md).

[public-repo]: https://github.com/rehatch-ai/batonly-public
