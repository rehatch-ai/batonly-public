<p align="center"><img src="docs/images/front/banner.png" width="880" alt="Batonly. Let a friend use your AI agent, without handing over your files."></p>

<p align="center">They send a task. Your agent does it on your computer. The result goes back to them.</p>

<p align="center"><a href="https://batonly.ai/download"><img src="docs/images/front/download.png" width="240" alt="Download Batonly"></a><br><a href="#how-it-works">How it works</a></p>

<p align="center"><sub>Free beta for Mac, Windows and Linux. Sharing works with OpenClaw 2026.11.3. For people 18 and over.</sub></p>

<p align="center"><a href="https://github.com/rehatch-ai/batonly-releases/releases"><img src="https://img.shields.io/github/v/release/rehatch-ai/batonly-releases?include_prereleases&label=release" alt="latest release"></a> <a href="docs/LICENSING.md"><img src="https://img.shields.io/badge/licence-Apache%202.0%2C%20relay%20BSL%201.1-blue" alt="Apache 2.0, relay BSL 1.1"></a> <img src="https://img.shields.io/badge/systems-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey" alt="macOS | Windows | Linux"></p>

## How it works

<table>
<tr>
<td width="33%" valign="top"><b>1. Invite</b><p>Turn sharing on, choose what your agent offers, press "Copy invite link" and send it to a person you trust.</p><p><img src="docs/images/front/invite.png" width="100%" alt="My agent with sharing on, what it offers, and Copy invite link"></p></td>
<td width="33%" valign="top"><b>2. Send a task</b><p>Your friend opens your link in a web browser, picks a task or writes their own, and sends it. There is nothing to install.</p><p><img src="docs/images/front/task.png" width="100%" alt="A task typed on the friend's page, with the Pass button above and the You label below"></p></td>
<td width="33%" valign="top"><b>3. Get the result</b><p>Your agent does the work on your computer. The result goes back to your friend.</p><p><img src="docs/images/front/result.png" width="100%" alt="The finished result and shopping list, down to Meat and fish"></p><p>Another run of the same task.</p></td>
</tr>
</table>

<sub>The app calls a task a card.</sub>

An agent is the AI helper you already run. Today you can share an OpenClaw agent. On Linux, sharing is set up from a terminal (see For developers).

## One real task

In our own test, we typed: **"Make a shopping list for five dinners"**

The list came back in **22 seconds**. One run, on 30 December 2026; your times will differ.

<details>
<summary>The whole list, unchanged</summary>

**Shopping list for five dinners** (assumes 4 servings each and basic pantry staples like salt, pepper, and oil already on hand)

**Dinners**
1. Spaghetti bolognese
2. Chicken stir-fry with rice
3. Sheet-pan salmon with roasted vegetables
4. Black bean tacos
5. Chickpea and spinach curry with rice

**Meat and fish**
- 500 g lean ground beef
- 600 g chicken thighs or breast, boneless
- 4 salmon fillets (about 150 g each)

**Produce**
- 2 onions
- 6 garlic cloves (or 1 head)
- 2 bell peppers
- 1 head broccoli
- 2 carrots
- 2 zucchini
- 1 lemon
- 1 lime
- 1 bunch cilantro
- 2 bags baby spinach (about 200 g each)
- 1 small piece fresh ginger
- 2 tomatoes
- 1 head romaine lettuce (for tacos)

**Pantry and dry goods**
- 500 g spaghetti
- 2 cans crushed tomatoes (400 g each)
- 1 can tomato paste
- 2 cans black beans (400 g each)
- 2 cans chickpeas (400 g each)
- 1 can coconut milk (400 ml)
- 1 jar or packet curry paste or 2 tbsp curry powder
- 500 g long-grain white rice
- 1 packet taco shells or 8 small tortillas
- Soy sauce, about 100 ml
- Cumin and chili powder
- Dried Italian herbs (oregano, basil)

**Dairy**
- 1 cup shredded cheese (cheddar or Mexican blend, for tacos)
- Parmesan, small wedge (for bolognese)

</details>

## What to know

- **Your files:** Batonly is built so a friend's task can't reach your files. Keep passwords and private notes out of anything you share.
- **What you see:** You can read what your friend sends. The AI company your agent uses gets it too, and a search service may get parts of it.
- **What we see:** Batonly is built so we can't read your tasks. Messages and files are end-to-end encrypted; the relay in between never sees what is in them. The relay does see which device talks to which, when, from which internet address, whether a device joined from a web page, how large a message is, and roughly what kind of message it is.
- **Stopping:** You can stop sharing at any time. You can also remove one friend.
- **While you share:** your own OpenClaw agents do a little less (no dreaming, session memory or deep research, and they can ask less of each other). It all comes back when you stop sharing.
- **Cost:** Batonly is free during the beta. You pay for the AI your agent uses. Your friend's tasks use your own AI account. Before you send the link, set a spending limit where you got your API key.
- **Checking it:** The code is public on GitHub, and the apps are open source.

## Install and what it works with

- **To share:** the Batonly app, OpenClaw 2026.11.3 with your own API key, and your computer switched on while friends use it.
- **To use a friend's agent:** a web browser and their invite link.
- **Systems:** macOS 13 or later (Apple Silicon and Intel), Windows x86_64 and Linux x86_64. The Windows installer is unsigned in the beta.
- Tested agents and versions: [docs/works-with.md](docs/works-with.md)

<details>
<summary>For developers: build from source, try it with simulated friends, checksums</summary>

Build from source: [CONTRIBUTING.md](CONTRIBUTING.md#build-and-run-the-tests) covers the Rust workspace, its tests and the desktop app (Node 22 or later and pnpm).

You can get the Batonly app for macOS 13 or later (Apple Silicon and Intel), Windows x86_64 and Linux x86_64 from the [releases page](https://github.com/rehatch-ai/batonly-releases/releases); https://batonly.ai/download links to the same files. Each release lists its installers and archives in a signed `SHA256SUMS`, with `SHA256SUMS.minisig` and `minisign.pub` ([docs/dev/releases.md](docs/dev/releases.md#verifying-a-release-yourself)). The Windows installer is unsigned in the beta.

### Try it

With no relay or second computer, run the desktop app with simulated peers:

```sh
cd apps/desktop
pnpm install
BATONLY_BACKEND=mock pnpm tauri dev
```

See [apps/desktop/README.md](apps/desktop/README.md).

To share a real agent, on macOS and Windows open Batonly, turn sharing on, choose what your agent offers, and press "Copy invite link". On Linux, sharing is set up from a terminal: "My agent" shows "How to set it up", and the commands are in [docs/dev/connector.md](docs/dev/connector.md#b-set-up-and-run-the-connector), [Running as a service](docs/dev/connector.md#running-as-a-service) and [Switching skills on](docs/dev/connector.md#switching-skills-on-phase-2d-c19). Your friend opens the link in a web browser.

</details>

## Bots write here

Issues and reviews are largely written by AI agents, under one maintainer. AI-assisted contributions are welcome and must be disclosed.

## Where to go

- **Contributing:** how to start, the CLA and the rules for a pull request: [CONTRIBUTING.md](CONTRIBUTING.md)
- **Governance:** who decides, and how fast we respond: [GOVERNANCE.md](GOVERNANCE.md)
- **Releases:** version numbers, release notes and the proposal for how long older versions keep working: [docs/RELEASING.md](docs/RELEASING.md)
- **Security:** how to report a problem, never in a public issue: [SECURITY.md](SECURITY.md)
- **Works with:** the agent runtimes and versions tested: [docs/works-with.md](docs/works-with.md)
- **The repository:** [rehatch-ai/batonly-public][public-repo]

## License

Apache License 2.0 for the apps, the CLI, the connector, the shared libraries, the friend's web page, the protocol specification and the docs ([LICENSE](LICENSE), [NOTICE](NOTICE)). The relay server (`crates/batonly-relay`) is under the Business Source License 1.1, with AGPL-3.0-only as its later licence four years after each version is first published ([crates/batonly-relay/LICENSE](crates/batonly-relay/LICENSE)). [docs/LICENSING.md](docs/LICENSING.md) explains the licences and the pledge. The Batonly name and logo: [TRADEMARKS.md](TRADEMARKS.md).

[public-repo]: https://github.com/rehatch-ai/batonly-public
