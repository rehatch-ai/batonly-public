# Phase 3 X17: Beta Terms and friend wording draft for the box path

**Status: DRAFT only. Not published, not approved, and not legal text.** This document does not change the live Beta Terms (`apps/friend-page/terms/beta-terms.md`), the Terms for using a friend's agent (`apps/friend-page/terms/friend-terms.md`) or the Privacy notice (`apps/friend-page/terms/privacy-notice.md`). Every proposed line below is **PENDING wording and legal review** and **PENDING real-Mac results (build `8838c288`)** before the owner decides whether any live page changes. Nothing here adds a new data collection, retention period, recipient or promise; it only describes behavior in the merged box path.

## What the merged box path does (source facts for reviewers)

- On a Mac, the owner sets sharing up once from the app's "Set up sharing" screen. Batonly finds an installed Claude Code or Codex program, shows the approved sharing-step words and tick, lists the owner's skills (all off until switched on), and runs the one-time sign-in inside a closed-off box.
- Sign-in uses a sharing-only sign-in folder under the owner's app data folder, never the owner's real settings or keychain. Batonly checks only that the provider marker file exists; it never returns, reads or stores the sign-in value.
- Completing setup writes an owner-only record, `~/.config/batonly/box-setup.json` (`0600`), naming the one agent and its absolute program path. The app's read-only `box_setup_record` command returns only `{complete, agent, version}`, never the program path or any secret.
- Turning sharing on from "My agent" asks one system question, writes `[runtime] kind = "boxed"` in the connector config with no agent or program field, and starts the existing connector service. The offer screen, invite link and friend card flow work without OpenClaw or Hermes.
- A friend's card still travels through the same relay, grant, A2A `SendMessage` and result artifact path. The message and any attached file become a box task; the answer text and result files come back the same way as today. Each friend has their own folder, settings home, task history and daily quota (10 tasks per friend per UTC day), with a 5-minute task limit, stop/cancel and a probe gate before tasks. The box's network is limited to the provider hosts through the loopback gate.
- No change is made to the relay, the public friend page, or the Privacy notice's categories of data. This draft only scopes existing provider wording for the box's own sign-in and built-in search.

## DRAFT wording for the Beta Terms (owner-facing)

Each item is **PENDING wording and legal review** and **PENDING real-Mac results (build `8838c288`)**.

### DRAFT 1 — "What Batonly is" (scope addition)

Existing first bullet says Batonly lets the owner lend an agent "with OpenClaw or Hermes". Proposed addition after that bullet:

> On a Mac, you can also share Claude Code or Codex in a closed-off space on your computer, using the sign-in you choose for sharing.

### DRAFT 2 — "Your agent and your accounts" (who gets the card's AI and search)

Existing sentence:

> Where Batonly sets it up, that is OpenRouter for the AI and Tavily for web search.

Proposed DRAFT replacement, scoping that sentence to OpenClaw and Hermes and adding the box:

> For OpenClaw and Hermes, where Batonly sets it up, the AI goes through OpenRouter and web search through Tavily. For a box with Claude Code or Codex, the AI and the agent's own built-in web search go through the account you signed in to (Anthropic for Claude Code, OpenAI for Codex). Batonly promises nothing in their name.

### DRAFT 3 — "The people you let in" (the sharing sign-in inside the box)

Proposed DRAFT addition:

> When you share Claude Code or Codex in a box, a friend's task can reach the sharing sign-in Batonly keeps for it, and may send back what it can read there in its answer or a result file. Share only on an account your provider allows others to use, and keep anything secret out of the skills you switch on.

### DRAFT 4 — "The people you let in" (what the agent program keeps)

Existing bullet ends by naming OpenClaw's stored copy. Proposed DRAFT addition:

> Claude Code and Codex may keep records of their own too, which the app cannot erase.

### Kept unchanged in the Beta Terms (no new wording proposed)

- The personal subscription paragraph already names Anthropic's and OpenAI's rules for personal subscriptions and says the risk is the owner's if they share on one. The approved setup tick already says: "A friend's task can get to that sign-in. A personal subscription is meant for your own use."
- The Safety paragraph ("cannot reach your files, your own agent's memory or your home network") stays as written; the box's sharing sign-in is the exception already named in the setup tick and DRAFT 3 above.
- "Your keys stay on your computer. They go only to the company they belong to, never to Batonly." stays as written.

## DRAFT wording for the friend-facing Terms for using a friend's agent

Each item is **PENDING wording and legal review** and **PENDING real-Mac results (build `8838c288`)**.

### DRAFT 5 — "Where your card goes" (AI and search companies)

Existing sentence:

> Where Batonly sets the agent up, the AI goes through OpenRouter and the search through Tavily. Your friend can tell you if theirs is different.

Proposed DRAFT replacement:

> For OpenClaw and Hermes, where Batonly sets it up, the AI goes through OpenRouter and web search through Tavily. For a Claude Code or Codex box, the AI goes through the account your friend signed in to (Anthropic for Claude Code, OpenAI for Codex), and the agent's own built-in web search, if it uses one, goes through that same account. Your friend can tell you if theirs is different.

### DRAFT 6 — "What is kept, and for how long" (the agent program's own records)

Existing paragraph says OpenClaw keeps a stored copy and Hermes may keep records of its own. Proposed DRAFT addition:

> If your friend shares with a Claude Code or Codex box, that program may keep records of its own too. The app cannot erase those.

### Kept unchanged in the friend Terms (no new wording proposed)

- "The result is written by an AI. It can be wrong. Check it before you rely on it."
- The browser's 30-day storage, relay retention periods, and the app's erase-on-access-end behavior.
- The friend page itself needs no new sentence for the box path; a friend sees the same card, answer and file downloads.

## DRAFT wording check for the Privacy notice (factual only)

**PENDING privacy and legal review** and **PENDING real-Mac results (build `8838c288`)**. No new category of data, retention period or recipient is proposed; this only keeps the existing provider sentence accurate for the box.

In "Other companies, and other countries", the AI and search sentence currently reads: "Where Batonly sets it up, these are OpenRouter and Tavily." Proposed DRAFT scope:

> For OpenClaw and Hermes, where Batonly sets it up, these are OpenRouter for the AI and Tavily for web search. For a Claude Code or Codex box, these are the account the owner signed in to (Anthropic for Claude Code, OpenAI for Codex), which also carries the agent's built-in web search when a card uses it. They get what the card says, may keep it, and have their own privacy rules. This goes from the owner's computer straight to them, not through Batonly, and Batonly promises nothing in their name.

## Known defects and limits (for reviewers; not proposed user copy unless the owner approves)

All of these are merged behavior or accepted residuals; real-Mac confirmation is **PENDING (build `8838c288`)**.

- **Single-agent setup:** the box setup serves one agent at a time and picks the first supported installed agent (Claude Code before Codex), with no chooser screen; the connector refuses more than one shared agent with `[runtime] kind = "boxed"`.
- **10-minute sign-in timeout:** the interactive sign-in inside the box is stopped after 10 minutes if the provider marker has not appeared; retry starts again.
- **No standalone probe CLI:** the P2-P7 probe gate runs automatically through the connector before the first task for an agent version and after an update (and every task admission checks the stored verdict). There is no command to run or inspect a probe directly; the report is at `~/.config/batonly/box-probes/reports/<agent>.json`.
- **Tick reset and banner:** the sharing-step tick is held in memory while setup is incomplete; closing or restarting the app before finishing resets it, and there is no reminder banner for an unfinished setup.
- **`answer.md` size:** the answer text has no separate smaller cap; it is bounded by the task result limits (32 MiB total cap and the per-file copy cap of 8 MiB; result reads cap at 32 MiB).
- **D-1 sign-in exposure:** a friend's task can reach the sharing sign-in folder inside the box by design, and can return what it reads there through its answer or result files. The owner is told this in the approved setup tick; DRAFT 3 above proposes saying it in the Beta Terms too.
- **Cancel/task-start race:** a cancel that arrives before the runner registers its stop control can be reported stopped while the task still starts; the task remains bounded by the 5-minute limit and process-group kill.
- **Network gate residuals (merged SNI check):** only the initial plaintext TLS `ClientHello` SNI is checked against the `CONNECT` host; encrypted HTTP/1.1 `Host` or HTTP/2 `:authority`, TLS 1.2 renegotiation `ClientHello`s, post-handshake messages and an ECH inner `server_name` are not inspected. The gate refuses with zero bytes forwarded upstream on a missing/malformed/mismatched/non-TLS hello; the upstream TCP connect to the already-allowlisted pinned public address happens before the hello check. QUIC/HTTP3 is not tunneled (UDP is denied by the box profile).
- **Real-Mac items PENDING until the tester reports on `8838c288`:** real interactive sign-in, the sharing sign-in file it leaves and refreshes, the Codex sign-in approval, the P2-P7 probe report, and the full card path (message and one file in, answer text and one file out).

## Review checklist (all PENDING)

- [ ] PENDING wording/legal review of DRAFT 1-6 and the Privacy notice check by the wording and legal reviewers.
- [ ] PENDING real-Mac results on `8838c288` for sign-in, the sign-in file and the Codex approval; correct any draft line that does not match what happens before asking the owner.
- [ ] PENDING owner decision before any live terms or privacy page changes. Until then the approved pages stay exactly as they are.
