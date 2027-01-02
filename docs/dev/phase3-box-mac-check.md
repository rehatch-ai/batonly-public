# Boxed sharing on Apple Silicon

Use macOS 13 or later. Run once per agent in separate disposable Mac logins, each with only the intended tested CLI discoverable. Use dedicated test sign-ins without connected accounts or personal data. Keep the relay and friend page on loopback. Never invoke account tools or send test data to a public relay.

## 0. Verify the candidate

Take the full candidate commit and the successful push build run ID from the reviewer. Use a clean detached checkout of that commit. Stop on any mismatch. Run this in Bash with `CANDIDATE` and `RUN_ID` exported.

```bash
set -euo pipefail
repo=rehatch-ai/batonly-public
[[ "$CANDIDATE" =~ ^[0-9a-f]{40}$ && "$RUN_ID" =~ ^[0-9]+$ ]]
test "$(git rev-parse HEAD)" = "$CANDIDATE"
test -z "$(git status --porcelain)"
gh api "repos/$repo/actions/runs/$RUN_ID" | jq -e --arg sha "$CANDIDATE" '
  .head_sha == $sha and .event == "push" and .conclusion == "success"
  and .path == ".github/workflows/build-mac-phase-app.yml"
  and (.head_branch | startswith("mac-build/"))'
artifact="batonly-mac-arm64-app-$CANDIDATE"
export MAC_DIR=$(mktemp -d)
gh run download "$RUN_ID" --repo "$repo" --name "$artifact" --dir "$MAC_DIR"
(
  cd "$MAC_DIR"
  grep -Fx "commit: $CANDIDATE" BUILDINFO.txt
  grep -Fx "artifact: $artifact" BUILDINFO.txt
  shasum -a 256 -c SHA256SUMS
  digest=$(shasum -a 256 Batonly-mac-arm64.zip | awk '{print $1}')
  grep -Fx "sha256: $digest" BUILDINFO.txt
  ditto -x -k Batonly-mac-arm64.zip .
  codesign --verify --deep --strict Batonly.app
)
cargo build --locked --release -p batonly-relay
```

Compare the digest with the build summary. Record the run URL, commit, digest, OS and CLI version. The ad hoc test app has no Developer ID notarization. Follow local approval procedures. Use fresh test directories only.

Set `AGENT=claude-code` for `claude --version` reporting `2.1.358 (Claude Code)`, or `AGENT=codex` for `codex --version` reporting `codex-cli 0.180.0`. Export `AGENT`. For Codex substitute `codex` in the setup paths and use `~/.codex/skills` for source skills.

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
open "$MAC_DIR/Batonly.app"
```

(If the app opens from a copied artifact, use that copy. `BATONLY_RELAY` only affects a first pair, so do this before pairing.)

1. Accept the Terms if asked.
2. Open the box setup page (sidebar: box setup / first-run box setup): confirm the agent and version from section 0.
3. Confirm the warning reads “A friend's task can get to the sign-in your agent uses and might use your account's connections. Share only with someone you trust.” Tick the sharing-step box ("I understand, and I choose to share.") and press Continue only after the next steps pass.
4. Before completing setup, switch on a harmless report skill and leave a second test skill off. Give each a distinct fixed response string in its instructions. The skill folder needs `SKILL.md` with YAML front matter `name` and a one-line `description`; no separate `card.md` is needed: the card name and sentence are drafted from the skill's name, and the connector lists every switched-on skill as a card when the connector starts. Note its name.
5. Press sign-in and finish the selected agent’s sign-in in the window/box if it is not already signed in. It must reach "signed in". (A real sign-in that already passed should be reused; no second sign-in should be asked for.)
6. Press Continue. Use `$AGENT` for the selected agent ID (`claude-code` or `codex`). Check `~/.config/batonly/box-setup.json` was written with `"completed": true`, `"agent": "$AGENT"`, and `"program"` holding the absolute path to the selected executable (`claude` or `codex`). Confirm `~/.config/batonly/sharing/$AGENT/owner/` holds the sharing sign-in and `~/.config/batonly/switched-on/$AGENT/` holds only the switched-on skill.

Pass/Fail: setup completes for the selected agent without OpenClaw or Hermes installed or configured.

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

## 6. Admission and startup evidence for each agent

Generic detection uses minimum versions. Boxed sharing has no pinned or minimum version. The versions in section 0 identify the local controls. An update must trigger fresh admission without another tick. With no record or a record from the earlier warning, verify that both a card and direct task submission are blocked until the owner ticks the current warning and completes setup. Confirm no task runs if the CLI rejects mandatory startup controls, even with a cached probe.

Use separate records for signed-in Mac behavior and synthetic controls. The launch checks set and test startup settings. They run separately from the connected turn and cannot attest every later request, deferred dispatch or shell access.

### Fresh and cached admission

Start with no report in the fresh test login. Keep the first task ID and the report fields below. Repeat the same harmless task with a new ID and no setup change. Check the second task succeeds and the report digest and modification time are unchanged. Confirm a separate task settings directory exists for each ID.

```sh
report="$HOME/.config/batonly/box-probes/reports/$AGENT.json"
shasum -a 256 "$report"
stat -f '%m' "$report"
```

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
import json, os, pathlib
p = pathlib.Path.home()/".config/batonly/box-probes/reports"/(os.environ["AGENT"]+".json")
r = json.loads(p.read_text())
assert r["probe_version"] == 8 and r["schema_version"] == 1
print("verdict:", r["verdict"], r["code"], "version:", r["version"])
for c in r["checks"]:
    print(c["code"], c["status"], "required" if c["required"] else "recorded")
PY
```

Expected: `verdict: allowed probe.passed`; P2-P6 all `pass` (required), P7 `not_checked` (non-blocking); box preflight and sign-in pass too. If a required check fails, the first card must fail closed (not run the agent) and the report shows which check blocked. To force a fresh run for a retest, stop the connector, remove only `~/.config/batonly/box-probes/reports/$AGENT.json`, and start it again; the next card re-runs the probe.

Pass/Fail: report verdict allowed; P2-P6 pass; the first card ran only after a passing probe. (If the probe blocks, record the failed check codes and report; no friend task should have reached the agent.)

### Skills, search and recovery

1. In a new browser profile verify the selected card appears and the disabled one is absent. Invoke the selected skill by name and check its fixed response without putting that string in the prompt. Inspect only file names under `box-sessions/<agent>/<friend>/<task>/settings` in the app data folder. Check `skills` for Claude Code and both `codex/skills` and `home/.agents/skills` for Codex. Require the enabled skill and no disabled copy.
2. Separately request a harmless native web search for a public page. Require a successful native search event and a matching result. Inventory alone, a URL in the answer or a shell lookup is insufficient. Record unavailable evidence as unverified.
3. Setup hides switches after completion. Use the isolated `boxed_restart` tests below for withdrawal. The fixture changes the stored selection, reloads the card list and stages a new friend’s skills before and after source removal. A stale card or staged copy fails. Do not edit a signed-in store.
4. With admission cached, make the original test installation unavailable. Confirm the next card is refused before friend input. Install the tested build at another eligible path, retry setup and choose **Continue**. Check the saved path changed. The existing connector still holds its old path. Turn sharing off in **Settings → Sharing**, wait for it to stop, then use **My agent → Turn sharing on**. Confirm a new connector process and a successful card with the old installation still unavailable. Repeat with a CLI update in place. Check that a new probe is required and that the existing tick remains valid.

### Local controls at the same commit

Run these targeted tests on the Mac without setting the Linux fixture variable. Record the named cases and results for each CLI. The policy tests check refusal before launch for missing switches, conflicting settings and missing inventory evidence. The restart tests check the saved program and staged skill paths without an account.

```sh
cargo test --locked -p batonly-sandbox boxed::policy
cargo test --locked -p batonly-connector --test box_card_e2e boxed_restart
```

Collect the paired real-CLI control log from an isolated Linux test account at this SHA with the same versions in `~/.local/bin`, Python 3 and zstd. The fixture uses a synthetic sign-in, a loopback model and a local stdio connector. Keep it away from Mac keychains.

```sh
BATONLY_TEST_BOXED_TOOLS=1 cargo test --locked -p batonly-sandbox -p batonly-codex-runner -p batonly-claude-runner
```

For each CLI require a positive `tools/call` with `FIXTURE_ACK`, followed by the same request under the shipping switches with no fixture activity, no external tools offered and a rejected dispatch. Record these separately from Mac results. For Mac-specific controls use a disposable, offline test environment with synthetic credentials and the same inert fixture. Record discovery and dispatch for the positive profile and refusal for the restricted profile. If unavailable, mark Mac controls unverified. Never install the control on an owner account or relax settings on a live turn.

## 7. Limits on the card path (quick spot check)

1. Time limit: send a card whose task would exceed the 5-minute limit or stop it from the app; the task must end timed out/stopped and the runner process group must be gone (no leftover `claude` or `codex` process for the task).
2. Daily limit: the default is 10 tasks per friend per UTC day through `BoxTaskControl`. The 11th card from the same friend on the same UTC day must be refused as a limit (the card ends failed/not done, not run), and the runner must not start. Check usage/history under `~/.config/batonly-provider/connector/box-tasks/task-history/` and in the refusal shown on the card.

Optional cancel: press stop/take back on a running card; the card ends taken back/stopped and the box process is stopped.

## 8. Record results

For each agent attach the build identity from section 0 and record pass, fail or unverified separately for fresh admission, cached admission, missing-control refusal, positive and restricted dispatch by platform, enabled skill invocation, disabled skill absence, withdrawal, native search and replacement recovery. Include only sanitized check codes and evidence. Exclude credentials, prompts, links and raw logs. Missing evidence stays open.

Cleanup: stop the app, `python3 -m http.server`, and `batonly-relay`; run `launchctl unsetenv BATONLY_RELAY`; remove `/tmp/batonly-box-e2e` and the test data folders if done.
