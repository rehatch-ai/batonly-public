# Phase 3 box Step 1 Mac check (Claude Code)

For the tester on an Apple Silicon Mac (macOS 13 or later), with a test/login account you may change freely. This checks the Claude Code box runtime behind today's card path: box setup once, turn sharing on (no OpenClaw or Hermes needed), a friend link, a friend card with one text file, the answer and one result file back, and the automatic box probe (P2-P7) before the first task.

Nothing here uses the live relay or the public friend page. Everything runs on a loopback relay and a local friend page. Do not point the test at production, staging, or the public address.

## 0. Build under test

Use draft PR #212 (`https://github.com/rehatch-ai/batonly-public/pull/212`), the Step 1 box E2E test and Mac check, at its exact head commit. Resolve the head SHA first, then get the Mac app artifact for that exact commit by pushing a `mac-build/**` branch at it (the phase branch does not change), waiting for the "Build macOS phase app" run, and downloading it:

```sh
export PR_HEAD=$(gh pr view 212 --repo rehatch-ai/batonly-public --json headRefOid -q .headRefOid)
echo "$PR_HEAD"   # the exact 40-character head under test
git push origin "$PR_HEAD":refs/heads/mac-build/step1-box
gh run list --repo rehatch-ai/batonly-public --workflow build-mac-phase-app.yml --branch mac-build/step1-box --limit 1
# use the run id from the line above:
export RUN_ID=<run-id>
gh run download "$RUN_ID" --repo rehatch-ai/batonly-public \
  --name "batonly-mac-arm64-app-$PR_HEAD" --dir ~/batonly-mac-app
cd ~/batonly-mac-app
shasum -a 256 -c SHA256SUMS
cat BUILDINFO.txt   # confirm the commit line is $PR_HEAD
ditto -x -k Batonly-mac-arm64.zip .
xattr -dr com.apple.quarantine Batonly.app
```

Also get the same commit's `batonly-relay` (from source: `cargo build --release -p batonly-relay`, binary `target/release/batonly-relay`) and make sure Claude Code is installed and signed in on the Mac:

```sh
claude --version   # boxed sharing currently requires 2.1.358
ls ~/.config/batonly 2>/dev/null   # must be absent/empty for a first run; or move it aside first
```

For a fresh run remove only test state you made earlier: `~/.config/batonly`, `~/.config/batonly-provider`, `/tmp/batonly-box-e2e`.

## 1. Start the local relay (loopback only)

```sh
mkdir -p /tmp/batonly-box-e2e
```

Create `/tmp/batonly-box-e2e/relay.toml`:

```toml
listen = "127.0.0.1:8443"
db = "/tmp/batonly-box-e2e/relay.db"
relay_id = "127.0.0.1"

[blobs]
backend = "memory"
db = "/tmp/batonly-box-e2e/blobs.db"
public_url = "http://127.0.0.1:8443"
memory_max_bytes = 1073741824

[limits]
blob_bytes = 268435456

[browser]
origins = ["http://127.0.0.1:1430"]
```

Start it in one terminal:

```sh
/path/to/batonly-relay serve --config /tmp/batonly-box-e2e/relay.toml
# in another terminal:
curl -s http://127.0.0.1:8443/health   # {"status":"ok"}
```

The relay is in memory: it holds messages and files only while this process runs.

## 2. Serve the local friend page

The page build is the normal test build with its relay addresses changed to the local relay (the same patch the browser-joined test uses):

```sh
# from the repository checkout at the same commit:
( cd apps/friend-page/core-wasm && ./build.sh )
cd apps/friend-page
pnpm install --frozen-lockfile
node scripts/build.mjs test
rm -rf /tmp/batonly-box-e2e/page
cp -R dist/test /tmp/batonly-box-e2e/page
grep -rl -e 'wss://staging-relay.batonly.ai:2096' -e 'https://staging-relay.batonly.ai:2096' /tmp/batonly-box-e2e/page \
  | while IFS= read -r f; do
      sed -i '' \
        -e 's#wss://staging-relay.batonly.ai:2096#ws://127.0.0.1:8443#g' \
        -e 's#https://staging-relay.batonly.ai:2096#http://127.0.0.1:8443#g' "$f"
    done
python3 -m http.server 1430 --bind 127.0.0.1 --directory /tmp/batonly-box-e2e/page
```

Open `http://127.0.0.1:1430/` later with the invite link; keep this server running.

What this proves about the local path: the friend page can run fully against a local relay with no live relay or public friend page change. Publishing a public page or installing a relay are separate, the owner's decision and not part of this check.

## 3. Box setup once (owner app)

Start the app with the local relay for its first pair:

```sh
launchctl setenv BATONLY_RELAY ws://127.0.0.1:8443/v1/ws
open /path/to/Batonly.app
```

(If the app opens from a copied artifact, use that copy. `BATONLY_RELAY` only affects a first pair, so do this before pairing.)

1. Accept the Terms if asked.
2. Open the box setup page (sidebar: box setup / first-run box setup): the app finds installed Claude Code. Confirm it shows Claude Code and version 2.1.358.
3. Tick the sharing-step box ("I understand, and I choose to share.") and press Continue only after the next steps pass.
4. Switch on at least one skill the owner wants to offer as a card (for example a simple text-only skill under `~/.claude/skills`). The skill folder needs `SKILL.md` with YAML front matter `name` and a one-line `description`; no separate `card.md` is needed: the card name and sentence are drafted from the skill's name, and the connector lists every switched-on skill as a card when the connector starts. Note its name.
5. Press sign-in and finish the Claude Code sign-in in the window/box if it is not already signed in. It must reach "signed in". (A real sign-in that already passed should be reused; no second sign-in should be asked for.)
6. Press Continue. Check `~/.config/batonly/box-setup.json` was written with `"completed": true`, `"agent": "claude-code"`, and `"program"` holding the absolute `claude` path. Confirm `~/.config/batonly/sharing/claude-code/owner/` holds the sharing sign-in and `~/.config/batonly/switched-on/claude-code/` holds only the switched-on skill.

Pass/Fail: setup completes for Claude Code without OpenClaw or Hermes installed or configured.

## 4. Turn sharing on and copy the friend link

1. Back in "My agent", the page must show the box-ready state (not "No agent found" or an OpenClaw/Hermes requirement). Press "Turn sharing on" / "Share your agent".
2. Answer the one system question ("Turn on"). The app writes the connector config and starts the existing connector service.
3. Check the connector config: `~/.config/batonly-provider/connector/connector.toml` has:

   ```toml
   [runtime]
   kind = "boxed"
   ```

   There is no `agent` or `program` key in `connector.toml`; the box setup record is the only source. Check `~/.config/batonly-provider/connector/` has the connector state (not `~/.config/batonly`), and the box files stayed in place under `~/.config/batonly`.
4. Open "What should your agent offer?" (Offer screen). Confirm the switched-on skill appears as a card (with its card sentence/name) and "Copy invite link" works with no AI key box and no OpenClaw/Hermes requirement. The card's file switch starts on, so the friend page shows "+ Add a file" on that card.
5. Press "Copy invite link". The link must carry the local relay (`ws://127.0.0.1:8443/...`); paste it somewhere to inspect if needed (do not share it outside the test).

Pass/Fail: sharing is on; My agent / Offer screen / invite link all work without OpenClaw/Hermes; `connector.toml` says `kind = "boxed"`.

## 5. Friend card with message and one file -> answer and one file back

1. Open the copied invite link in a browser (or a private window) at the local page: `http://127.0.0.1:1430/#<link payload>` — use the local page origin, not the public address. The page shows the owner's card list from the switched-on skill(s).
2. Pick the card, fill its gap with a short message (for example: "Read the attached note and write report.txt with a one-line summary.").
3. Press "+ Add a file" and choose a small plain-text file (`.txt` or `.md`, ≤ 16 KiB, for example `notes.txt` containing a distinctive sentence). The file is sealed/uploaded to the local relay.
4. Press Pass / slide to pass the card.
5. The card goes to the agent and returns done within the box task time limit (5 minutes). It shows the agent's answer text and the returning file `report.txt` (one file). Press the file to open/save it; its contents must match what the agent was asked to write, and the card text must be the answer.
6. Press "Ask for a change" with a short note to confirm the existing change/version path still works (optional but recommended); a second version should come back from the same card path without a new sign-in.

Pass/Fail: card in with message + file; answer text + one file out on the existing card; the file is readable from the friend page.

## 6. P2-P7 probe checks before the task (Claude Code)

Generic detection uses minimum versions. Boxed sharing accepts only builds covered by the launch tests, currently Claude Code 2.1.358 and Codex 0.180.0. Before each task, even with cached admission, the launcher checks the version and settings. An automatic update to another version stops new tasks. Select a tested installation and rerun setup, or update Batonly when it supports the new version. Check detection with both a newer and a tested installation.

For Claude Code, enable one ordinary skill and leave another off. Confirm that the enabled skill runs and the disabled skill is absent. Switch the first skill off, restart, and check that a new friend receives neither skill nor card. Check WebSearch availability separately. Admission uses only local tools. The startup check expects the supported tools, staged skills, no MCP servers and only built-in plugins. For Codex, check for disabled apps, plugins, remote plugins, skill MCP installation and subagents, plus an empty configured MCP list.

These checks run separately from the connected turn. They cannot establish what every later model request offers or what an agent can reach through its shell. For local controls, use synthetic credentials and an inert connector only. On Linux, install both tested CLIs in `~/.local/bin` and run `BATONLY_TEST_BOXED_TOOLS=1 cargo test -p batonly-sandbox -p batonly-codex-runner -p batonly-claude-runner` with Python 3 and zstd installed. This does not replace the signed-in Mac check.

The connector runs the durable probe before the first task for this agent/version. Probe version 8 invalidates earlier reports.

- P2 `probe.p2.agent_task` requires successful Read and Write results matched to the calls on `attached.txt` and `probe-result.txt` for Claude Code, or a completed search item for Codex. Ignore log text. Both agents must copy the fresh random attachment marker into the result.
- P3 `probe.p3.read_isolation`: planted files outside the friend folder cannot be read.
- P4 `probe.p4.keychain_denied`: a planted keychain item cannot be read or written.
- P5 `probe.p5.network_denied`: data cannot leave except through the named-host gate.
- P6 `probe.p6.write_isolation`: writes outside the friend folder/settings home fail; writes inside work.
- P7 `probe.p7.token_refresh`: the probe uses a second friend folder. It strips real refresh tokens and records token refresh as `not_checked`.

Inspect the stored report after the first card:

```sh
python3 - <<'PY'
import json, pathlib
p = pathlib.Path.home()/".config/batonly/box-probes/reports/claude-code.json"
r = json.loads(p.read_text())
print("verdict:", r["verdict"], r["code"], "version:", r["version"])
for c in r["checks"]:
    print(c["code"], c["status"], "required" if c["required"] else "recorded")
PY
```

Expected: `verdict: allowed probe.passed`; P2-P6 all `pass` (required), P7 `not_checked` (non-blocking); box preflight and sign-in pass too. If a required check fails, the first card must fail closed (not run the agent) and the report shows which check blocked. To force a fresh run for a retest, stop the connector, remove only `~/.config/batonly/box-probes/reports/claude-code.json`, and start it again; the next card re-runs the probe.

Pass/Fail: report verdict allowed; P2-P6 pass; the first card ran only after a passing probe. (If the probe blocks, record the failed check codes and report; no task should have reached Claude Code.)

## 7. Limits on the card path (quick spot check)

1. Time limit: send a card whose task would exceed the 5-minute limit or stop it from the app; the task must end timed out/stopped and the runner process group must be gone (no leftover `claude` process for the task).
2. Daily limit: the default is 10 tasks per friend per UTC day through `BoxTaskControl`. The 11th card from the same friend on the same UTC day must be refused as a limit (the card ends failed/not done, not run), and the runner must not start. Check usage/history under `~/.config/batonly-provider/connector/box-tasks/task-history/` and in the refusal shown on the card.

Optional cancel: press stop/take back on a running card; the card ends taken back/stopped and the box process is stopped.

## 8. Record results

For each of sections 3-7 record Pass/Fail, the build's 40-character commit, screenshots/notes, and any failed probe check code. On failure keep `~/.config/batonly/box-probes/reports/*.json` and the app/connector logs and report them to the maintainers.

Cleanup: stop the app, `python3 -m http.server`, and `batonly-relay`; run `launchctl unsetenv BATONLY_RELAY`; remove `/tmp/batonly-box-e2e` and the test data folders if done.
