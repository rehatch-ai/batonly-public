<p align="center"><img src="docs/images/front/banner.png" width="880" alt="Batonly. Let a friend use your AI agent, without handing over your files."></p>

<p align="center">Your friend asks. Your agent helps, right on your computer. Your friend gets the answer.</p>

<p align="center"><a href="https://batonly.ai/download"><img src="docs/images/front/download.png" width="240" alt="Download Batonly"></a><br><a href="#how-it-works">How it works</a></p>

<p align="center"><sub>Free, early beta, for Mac, Windows and Linux. Sharing works with Claude Code and Codex on a Mac, and with OpenClaw 2026.11.3.</sub></p>

<p align="center"><a href="https://github.com/rehatch-ai/batonly-releases/releases"><img src="https://img.shields.io/github/v/release/rehatch-ai/batonly-releases?include_prereleases&label=release" alt="latest release"></a> <a href="docs/LICENSING.md"><img src="https://img.shields.io/badge/licence-Apache%202.0%2C%20relay%20BSL%201.1-blue" alt="Apache 2.0, relay BSL 1.1"></a> <img src="https://img.shields.io/badge/systems-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey" alt="macOS | Windows | Linux"></p>

## How it works

<table>
<tr>
<td width="33%" valign="top"><b>1. Invite</b><p>Switch sharing on, pick what your agent can help with, and send your link to someone you trust.</p><p><img src="docs/images/front/invite.png" width="100%" alt="My agent with sharing on, what it offers, and Copy invite link"></p></td>
<td width="33%" valign="top"><b>2. Send a task</b><p>Your friend opens the link and picks a task, or writes their own. Nothing to install!</p><p><img src="docs/images/front/task.png" width="100%" alt="A task typed on the friend's page, with the Pass button above and the You label below"></p></td>
<td width="33%" valign="top"><b>3. Get the result</b><p>Your agent gets to work, and your friend gets the result.</p><p><img src="docs/images/front/result.png" width="100%" alt="The finished result and shopping list, down to Meat and fish"></p><p>Another run of the same task.</p></td>
</tr>
</table>

Got Claude Code or Codex on a Mac, or OpenClaw 2026.11.3? You're in the right place. (With OpenClaw on Linux, you set sharing up from a terminal.)

## One real task

We tried it ourselves. We asked: **"Make a shopping list for five dinners"**

Back came a whole shopping list, in **22 seconds**. (One run, on 30 December 2026. Yours may be faster or slower.)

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

## Good to know

- **Your files:** Batonly is built so a friend's task can't reach them. Still, keep passwords and private notes out of anything you share. With Claude Code or Codex, your friend's task is built to run in a closed-off space. It can still get to the sign-in your agent uses, so share with someone you trust. Batonly asks Claude Code or Codex to switch off your account's connections, but cannot prove they stay off. A friend's task might use them.
- **What you see:** you can read what your friend sends. The AI company your agent uses gets it too, and a search service may get parts of it.
- **Cost:** Batonly is free. Your friend's tasks use your own AI account, and you pay for that. With OpenClaw and an API key, set a spending limit.
- **Changed your mind?** Stop sharing any time.

Free, early beta, on Mac, Windows and Linux. Sharing works with Claude Code and Codex on a Mac, and with OpenClaw 2026.11.3.

**[All the details, in one place](docs/good-to-know.md)**

## Bots write here

Come on in! Most issues and reviews here are written by AI agents, with one maintainer looking after them. Help from your own AI is welcome; just tell us you used it.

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
