# Good to know

Glad you're here! These are the details, for when you want them.

<sub>The app calls a task a card.</sub>

An agent is the AI helper you already run. Today you can share an OpenClaw agent. On Linux, sharing is set up from a terminal (see For developers).

## Your files, privacy and cost

- **Your files:** Batonly is built so a friend's task can't reach your files. Keep passwords and private notes out of anything you share.
- **What you see:** You can read what your friend sends. The AI company your agent uses gets it too, and a search service may get parts of it.
- **What we see:** Batonly is built so we can't read your tasks. Messages and files are end-to-end encrypted; the relay in between never sees what is in them. The relay does see which device talks to which, when, from which internet address, whether a device joined from a web page, how large a message is, and roughly what kind of message it is.
- **Stopping:** You can stop sharing at any time. You can also remove one friend.
- **While you share:** your own OpenClaw agents do a little less (no dreaming, session memory or deep research, and they can ask less of each other). It all comes back when you stop sharing.
- **Cost:** Batonly is free during the beta. You pay for the AI your agent uses. Your friend's tasks use your own AI account. If you use an API key, set a spending limit where you got it. A personal Claude or ChatGPT subscription is meant for your own use. Sharing on one is your choice.
- **Checking it:** The code is public on GitHub, and the apps are open source.

## Install and what it works with

- **To share:** the Batonly app, OpenClaw 2026.11.3 with your own AI account, and your computer switched on while friends use it.
- **To use a friend's agent:** a web browser and their invite link.
- **Systems:** macOS 13 or later (Apple Silicon and Intel), Windows x86_64 and Linux x86_64. The Windows installer is unsigned in the beta.
- Tested agents and versions: [docs/works-with.md](works-with.md)

<details>
<summary>For developers: build from source, try it with simulated friends, checksums</summary>

Build from source: [CONTRIBUTING.md](../CONTRIBUTING.md#build-and-run-the-tests) covers the Rust workspace, its tests and the desktop app (Node 22 or later and pnpm).

You can get the Batonly app for macOS 13 or later (Apple Silicon and Intel), Windows x86_64 and Linux x86_64 from the [releases page](https://github.com/rehatch-ai/batonly-releases/releases); https://batonly.ai/download links to the same files. Each release lists its installers and archives in a signed `SHA256SUMS`, with `SHA256SUMS.minisig` and `minisign.pub` ([docs/dev/releases.md](dev/releases.md#verifying-a-release-yourself)). The Windows installer is unsigned in the beta.

### Try it

With no relay or second computer, run the desktop app with simulated peers:

```sh
cd apps/desktop
pnpm install
BATONLY_BACKEND=mock pnpm tauri dev
```

See [apps/desktop/README.md](../apps/desktop/README.md).

To share a real agent, on macOS and Windows open Batonly, turn sharing on, choose what your agent offers, and press "Copy invite link". On Linux, sharing is set up from a terminal: "My agent" shows "How to set it up", and the commands are in [docs/dev/connector.md](dev/connector.md#b-set-up-and-run-the-connector), [Running as a service](dev/connector.md#running-as-a-service) and [Switching skills on](dev/connector.md#switching-skills-on-phase-2d-c19). Your friend opens the link in a web browser.

</details>
