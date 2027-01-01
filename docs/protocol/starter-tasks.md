# Starter tasks: B pays for an asker's first tasks

**Status: decided design, not yet implemented.** Owner decision 3 of the launch plan (batonly-ux study, `analysis/02-launch-plg.md` § 5, fix 3 of § 2): a new asker needs no AI key to try B's agent. B pays for each requester's first few tasks on an agent, each under a small spend cap. After that, the grant's normal payer rules apply. The field shape, counting, fallback and metadata were pinned on 2026-11-19 with the A-side session and the UI study, and the owner answered the remaining questions the same day ([§ 12](#12-owner-decisions-on-the-open-questions)). Everything here is **Decided**; § 12 item 8 was changed by the owner on 2026-11-24 to follow the Mode 1 caps of #284.

This spec builds on [grant.md](grant.md), [task-lifecycle.md](task-lifecycle.md), [usage.md](usage.md) and [errors.md](errors.md), and fits what was decided or landed after 19 Nov: plain chat (#444, `agents[].plain_chat`, [grant.md § Plain chat](grant.md#plain-chat)), the own-device rule for Mode 3 (Mode 3A, [mode3.md § 14](mode3.md#14-mode-3a-own-devices-and-mode-3b-reserved)), per-requester instances (#425, [instances.md](instances.md): `requester_id`, one payer per grant, Mode 1 through the proxy, the owner's decisions of 24 Nov), the Mode 1 caps on B's key (#284, #622, [usage.md § Mode 1 caps](usage.md#mode-1-caps)) and the cap-end rules of #663 (M2-06).

## Summary

- **Grant field, per agent:** `agents[].starter = {"tasks": N, "spend_usd": "<USD>"}`. Absent means no starter tasks. B's tooling fills in 3 and `"0.25"` when B turns it on.
- **What A sends:** a Mode 1 task with no key. B's connector decides whether it is a starter task. A never mints or attaches a key for it.
- **What B enforces:** the Mode 1 caps on B's key ([usage.md § Mode 1 caps](usage.md#mode-1-caps)), with B's starter key, in the agent's A-paid copy, so the spend cap is `spend_usd` and it holds on both runtimes. The grant's other caps apply as usual.
- **What counts:** every admitted task that reaches `WORKING`. Resubmissions and follow-up tasks count. Answers inside a task don't. A task that fails through B's fault having spent $0 gives its unit back.
- **Where the count lives:** B's connector, per requester per agent. It survives re-issues, revoke-then-regrant and the #425 migration.
- **What A sees:** the card's starter status, `starter: {"used": n, "of": N, "spend_usd": "<USD>"}` on that requester's Agent Card, re-sent whenever it changes, so A knows the count before its first task. Each starter task's metadata also carries `{"used": n, "of": N}`.
- **Out of allowance:** a no-key task follows the grant's normal payer rules. On an A-paid agent that means `REJECTED` with `starter_used_up`.
- **B's exposure:** at most N × `spend_usd` per requester per agent (plus one request's overshoot per task), and never more than B's daily starter budget across everyone.

## 1. Mode 1 caps, in the A-paid copy

Since #284 the connector caps Mode 1 tasks on B's key in its local proxy ([usage.md § Mode 1 caps](usage.md#mode-1-caps)): a metered session per task, as in Mode 2, with `turns` and, for a priced model, `spend_usd` enforced, and one Mode 1 task at a time per shared profile (per copy once #425 ships, [instances.md § 5.4](instances.md#54-mode-1-per-instance-b-pays)). That holds only where Mode 1 goes through the proxy, a Hermes shared agent with `[runtime.model]`, and the spend cap only for a priced model. OpenClaw's Mode 1 calls do not go through the proxy yet (O21: wall clock only), and B's `[runtime.model]` may be a `custom` endpoint with no price.

A starter task needs its spend cap to hold on both runtimes. It therefore runs in the agent's **A-paid copy** ([§ 2.2](#22-which-agents-may-offer-starter-tasks); until #425 ships, the shared agent as it serves Mode 2) under the Mode 1 caps, with B's starter key upstream instead of A's credential. It is billed and reported as a Mode 1 task (`payer: "provider"`), and it ends on the same cap reasons. Its model is always priced, because the starter key is an OpenRouter key ([§ 4.1](#41-bs-starter-key)), so `spend_usd` and `turns` always hold. An A-paid copy's model endpoint is already the proxy, on both runtimes:

| Runtime | Before #425 (today) | After #425 |
| --- | --- | --- |
| Hermes | The home's `config.yaml` names the proxy and the profile token (`[mode2]`) | The instance's `config.yaml` names the proxy and the instance token |
| OpenClaw | The shared entry's model is `batonly-mode2/<model>`, the proxy | The instance's own provider `batonly-proxy-<instance hex>`, the proxy |

So the cap is enforced the same way on OpenClaw and Hermes, and needs no change to either runtime's config. OpenClaw's Mode 1 without the proxy (B's own model config, Phase 1) never runs a starter task: an agent that allows Mode 1 has no starter allowance.

One known gap carries over from Mode 2 on OpenClaw before #425: the `batonly-mode2` provider is global, so B's own OpenClaw sessions can pick it at runtime. Such calls are charged to the running session, here a starter session paid with B's own key and bounded by its cap. More generally, as for any metered session, a call made with the copy's profile token is charged to the session running at that moment (residual R15, [mvp-decisions.md](../mvp-decisions.md) A4), so a local process holding the token can end a starter task `cap_spend` or `cap_turns`; the cap itself holds.

## 2. The grant field

### 2.1 Shape

```json
"agents": [
  {
    "agent_id": "research",
    "skills": {"summarise": "auto", "send-email": "ask"},
    "plain_chat": "auto",
    "default_skill_policy": "ask",
    "modes": [2],
    "default_mode": 2,
    "starter": {"tasks": 3, "spend_usd": "0.25"}
  }
]
```

| Field | Meaning |
| --- | --- |
| `agents[].starter` | Optional. B pays for this requester's first `tasks` tasks on this agent, in Mode 1, each capped at `spend_usd`, even though the agent's `modes` are A-paid only. Absent: no starter tasks. |
| `starter.tasks` | Integer, 0 to 100. How many tasks B pays for, counted per requester per agent ([§ 3](#3-counting)). `0` is the same as absent. |
| `starter.spend_usd` | Decimal string, USD, above zero. The spend cap of each starter task ([§ 4.3](#43-caps)). |

`starter: null` is refused (absent and present never collapse). The Rust parser is stricter than the JSON schema in one case: the schema's `integer` accepts `tasks: 3.0`, the Rust parser refuses it, so write `tasks` as a plain integer.

Schema: `agent_starter` in [schemas/grant.schema.json](schemas/grant.schema.json); example: [examples/grant.starter.valid.json](examples/grant.starter.valid.json).

The field sits on the agent, not the grant, because the count is per agent and the payer is set per agent's modes.

### 2.2 Which agents may offer starter tasks

- **Only an A-paid agent with Mode 2.** `starter` is meaningful only when the agent's `modes` hold `2` and no `1`: `[2]` or `[2, 3]` (one payer per grant, [instances.md § 5.1](instances.md#51-the-rule)). On an agent that allows Mode 1 (`[1]`, or `[1, 3]`, allowed since the owner's decision of 24 Nov, instances.md § 13.1 Q1), B pays for every Mode 1 task anyway. An agent whose `modes` are `[3]` alone has no copy for Modes 1 and 2 (instances.md § 4.3), so a starter task would have nowhere to run.
- **B's tooling MUST NOT issue `starter` on an agent whose `modes` include 1 or lack 2** (control API error `starter_needs_a_paid`, [§ 9](#9-control-api-387-and-cli)). A connector that reads such a grant (an older revision, a hand edit) ignores `starter`: no task on that agent is a starter task and nothing is counted.
- **B's setup must be able to meter.** B needs a starter key ([§ 4.1](#41-bs-starter-key)). Without one, B's tooling refuses to issue `starter` (`starter_key_missing`).
- **Mode 3.** An agent with `modes` `[2, 3]` may offer starter tasks. A starter task is always Mode 1: it runs in the A-paid copy on B's computer with B's key. It never runs in A's sandbox. The own-device rule (Mode 3A, [task-lifecycle.md § Admission](task-lifecycle.md#admission) rule 4) concerns Mode 3 tasks only: a starter task needs no own-device pair, and `mode3_not_own_device` never applies to one.

### 2.3 Issuance and defaults

- B turns starter tasks on per person and agent when sharing: the grant form, `pair show`, `grant issue` and the control API's `grant.issue`. When B turns them on without numbers, the tooling fills in `{"tasks": 3, "spend_usd": "0.25"}` (**Decided**).
- The grant form **pre-ticks** "Pay for <name>'s first 3 tasks" whenever B picks "They pay", and shows the exposure ("at most $0.75 for <name>, and never more than $2.00 a day for everyone"). B can untick it. `pair show` and `grant issue` with `--payer them` do the same unless B passes `--no-starter`. These are defaults of B's tooling, not of `connector.toml`; the wire field stays optional.
- When B turns starter tasks on, the internal subscription-login detection still checks whether a model login the shared agent's turns can use is B's personal plan, but no owner-facing `subscription_login_warning` is emitted (item 2456); starter tasks are still allowed ([mvp-decisions.md](../mvp-decisions.md), #525; [errors.md § Connector warnings](errors.md#connector-warnings-b-only)).
- A connector MUST NOT add `starter` when it re-reads or re-sends a stored revision. It appears only in a revision B issues, so an existing grant never starts spending B's money by itself.
- Changing `tasks` or `spend_usd` is a new revision, as any grant change. Tasks already admitted keep the cap they were admitted with ([grant.md § Lifecycle](grant.md#lifecycle)).

### 2.4 Signature and older peers

- `starter` is inside the signed grant. A verifies the JWS over the JSON value it received (JCS of the document as received, without `signatures`, [agent-card.md § Signing](agent-card.md#signing)), never over a re-serialisation of its own model. So a field A does not model is still covered.
- **An older A** ignores the unknown field. It sees an A-paid agent, asks its user for a key, and never sends a no-key task. Nothing breaks; it just doesn't get the free tries until it updates.
- **An older connector** never issues `starter`, so A never sees it from one. If A were to send a no-key Mode 1 task to an A-paid agent on an older connector, it would get `mode_not_allowed`, as today.
- The Agent Card's `modes[]` stays the grant's payer's modes. The grant's `starter` is the policy; the card's starter status ([§ 3.4](#34-what-a-learns)) only reports the count. A card with a starter status for an agent whose grant has no `starter` is ignored on that point: the grant wins ([agent-card.md § Signing](agent-card.md#signing), verify step 6). An older A ignores the unknown card field too.

## 3. Counting

### 3.1 What counts (Decided)

A starter task **counts** once it reaches `WORKING` for the first time. That is when B's key can first be spent.

| Case | Counts? |
| --- | --- |
| Admitted, reaches `WORKING`, ends `COMPLETED` | Yes |
| Reaches `WORKING`, then ends `FAILED` (a cap, `cap_spend` after a refused `request_over_cap` included; input timeout; approval declined mid-task; any reason not in the next row) | Yes |
| Reaches `WORKING`, then ends `FAILED` through B's fault (`interrupted`, `runtime_not_ready` or `runtime_rate_limited` that the connector did not trace to the task's own input, or `runtime_error` whose cause the connector classed as B's starter key or the proxy, [§ 3.2](#32-reservations)) with $0 spent | No: the unit is given back |
| Reaches `WORKING`, then ends `FAILED` `runtime_error` with $0 spent, cause not classed as B's key or the proxy (a context overflow, a moderated prompt, any other refusal A's input can cause) | Yes |
| Reaches `WORKING`, then ends `FAILED` `interrupted`, `runtime_not_ready` or `runtime_rate_limited` with $0 spent that the connector traced to the task's own input (a runtime that fails on this task's input, a rate limit hit by this requester's own tasks) | Yes |
| The same, with more than $0 spent | Yes |
| Reaches `WORKING`, then `CANCELED` (by A, by B, grant revoked, sharing paused) | Yes |
| `REJECTED` at admission, or by B's approval (declined or timed out before start) | No |
| `CANCELED` before it reached `WORKING` (from `SUBMITTED` or a pre-start `AUTH_REQUIRED`) | No |
| `FAILED` straight from `SUBMITTED` (`runtime_unavailable`) | No |
| A resubmission (A's own or the connector's) that reaches `WORKING` | Yes, as a task of its own |
| A follow-up: a new task in the same context after a task ended | Yes, as a task of its own |
| A's answer to `INPUT_REQUIRED` inside a task | No: it is part of that task |
| A mid-task approval inside a task | No |

### 3.2 Reservations

A count checked only at `WORKING` would let A overrun the allowance with tasks queued at once. So:

- **At admission** the connector **reserves** one unit for the task, in the same commit that admits it. A task is admitted as a starter task only if `counted + reserved < tasks`.
- **At first `WORKING`** the reservation becomes **counted**, in the same commit as the state change.
- **At a terminal state before `WORKING`** the reservation is **released**, in the same commit as the state change.
- **The B-fault refund.** A task that ended `FAILED` after `WORKING` with a B-fault reason ([§ 3.1](#31-what-counts-decided)) is refunded when its **final** usage record (after reconciliation, [usage.md § Cap enforcement](usage.md#cap-enforcement), rule 8) has `cost_usd` exactly `"0"` (any number of zero decimals). The refund is committed with that final record. Until then the unit stays counted. A resubmission of the task is a new starter task either way.
- **Which `runtime_error` is B's fault.** `runtime_error` is refunded only when the connector itself classed the turn's cause as B's: the proxy saw the task's last upstream call fail with a starter-key failure as [§ 4.4](#44-the-session) defines it (401, 402, or a 403 naming the key limit or a budget), or fail to reach or finish upstream (`upstream_unreachable`, `upstream_failed`). Any other `runtime_error` with $0 spent uses the unit: a context overflow, a moderated prompt, another refusal A's input can cause, or a runtime failure the connector did not class. When both could apply, the input rule wins: a refusal A's input can cause uses the unit even when it arrives as a mid-stream `upstream_failed` (a provider's moderation or context-length error inside the stream, for example).
- **Other B-fault reasons.** `interrupted`, `runtime_not_ready` and `runtime_rate_limited` are refunded only when the connector did not trace them to the task's own input: a runtime that fails on this task's input, or a rate limit hit by this requester's own tasks, uses the unit. **The trace rule** (12Q-P-14b): the end counts as the requester's own when an earlier attempt of the same resubmission chain ended with the same reason, or when another task of this requester (any agent) ended with the same reason within the connector's `turn_end_grace` (10 minutes); a chain or store that cannot be read counts as traced (fail closed). For `runtime_error`, the connector reads the session's typed record: B's key refused, or a call that got no answer, a 5xx or a timeout, is B's side; a refused request (400) or a 403 that is not the key's is the task's own input; the 404 classes mean nothing.
- **A bound against churn.** A requester whose last `STARTER_REFUND_STREAK` = 3 starter tasks (on any agent) were all refunded waits `STARTER_REFUND_WAIT` = 10 minutes after the last of them ended before the next starter admission; a starter candidate in that window is `REJECTED` with `starter_unavailable` and reserves nothing. It bounds how fast $0 failures can repeat. It is not a refund cap: every refund decision 3 gives still happens (§ 12 item 3).
- **What A learns of B's side.** The task's metadata carries `starter {used, of}` only, from its first event for its life. B's daily budget, key and requester ID never appear in anything sent to A.
- **Key rotation.** A task from a rotated key that B has not re-verified is refused by the unverified-pair rule (`peer_unverified`) before any requester or unit exists. With per-requester copies, a requester whose `rotation_until` is set is also `starter_unavailable`. A rotation B confirms keeps the requester, so its allowance, spend and streak move to the new key (also without copies); a declined rotation ends the requester as an unpair does. The requester is minted in its own commit just before the insert of an admitted starter task, after every refusal, never for a refused sender.
- **Only a `FAILED` task is refunded**, and only when its final record is the live session's own (the store compares the record's `seq` with the one the connector marked live; a rebuilt record never qualifies). A `CANCELED` or `COMPLETED` task counts whatever its cost. Every unit still alive at a connector start is refund-barred, since its session's end is unknown.
- **The day only moves forward.** A starter admission booked to a day before the latest one seen is refused (`starter_unavailable`); `starter.reset_day` folds the later days back into the repaired day, keeping spent and reserved, and re-keys the live units to it.
- **Reservations per session, fail closed.** B's key can be charged from the moment a task's metered session is opened (a call carrying the session's profile token is charged to it), which is before the task's first `WORKING`. So the connector persists a **marker on the task's unit before it opens the session**, and clears it only when starting created no session. A unit with the marker is never released at an early end unless the session's own final usage record (the one its live session returns when it stops, never one rebuilt from stored totals) shows `cost_usd` exactly `"0"` and the task was not resumed after a restart (this build never resumes a starter task); otherwise it is **counted**, with no refund, and its share of the day settles at no less than the full per-task cap (`starter.spend_usd`). This is a per-session rule, coarser than a per-request one, and it fails closed.
- **After a connector restart.** A unit whose marker is set and whose session's end the connector never saw is counted at the full cap, never refunded, whatever stored totals say; a starter task found running (or waiting for an answer, or for B's approval of one) is **not resumed** in this build: its runtime task is stopped and it ends `interrupted`, counted at the full cap and not refundable (a resumed task would settle at the larger of the cap and its final cost, and not be refundable). A unit without the marker whose task is gone or ended is released. A counted unit of an ended task that never gets its final record settles at the full cap after a bounded wait (10 minutes), also while the connector keeps running.

### 3.3 Where the count lives

- **B is authoritative.** The connector keeps a durable `starter_ledger` row per (requester, agent): `counted`, the open reservations (by task), `spent_usd` (the sum of final usage records, for B's display), and when it last changed. It keeps no per-task rows past the task store's retention, and every counting change is derived from the task's write in the same transaction, so a count and a task never disagree. The ledger carries a reset generation: `starter.reset` sets the count to 0 and raises it, so a late refund of a task counted before the reset never lowers the new count.
- **The key is the requester, not the grant.** Before #425 the requester is the paired device ID. With #425 it is the connector-minted `requester_id` (instances.md § 2.2), and the #425 migration maps each device's rows to its `requester_id`, carrying the counts.
- **What survives** (Decided): a new revision (renewal, narrowing, a skill change, a changed `tasks` or `spend_usd`), revoke-then-regrant, expiry-then-regrant, and the #425 migration. A device-key rotation that B confirms keeps the same requester (instances.md § 4.7), so it keeps the count too. The store enforces it: a confirmed rotation deletes nothing of the ledger, the units, the spend or the refund streak; only an unpair or a declined rotation (which ends the requester) deletes the pair's rows.
- **What resets:** unpair-then-pair-again is a new requester (instances.md § 2.2, by design) with a fresh allowance. Nothing carries over across an unpairing (Decided): the connector keeps no record of an unpaired device for this. The ledger row goes with the requester at the unpair, as the copy does (instances.md § 4.6); B's audit log keeps the spend entries, and an unpair erases the requester's task results with it (instances.md § 4.6, #597), where any other end keeps them for O17's 30 days. A finished task whose unit was not settled yet is settled at its cap when its task is erased, as when the 30 days end. The units of starter tasks that are still running stay until they settle (in the same commit that ends the mapping, the pair's ledger row and its settled, refunded and released units go), so the day's reservation always has a row. A unit of a task that has finished but is not settled yet is settled at its cap when that task is erased at the unpair (decided, #597: fail-closed for B's starter budget, so an unpair in the middle of a task neither hands the budget back nor leaves it unbounded; the final usage of a task whose requester is gone would never arrive). Today's starter spend and reservations are not in the ledger row: they live in the connector-wide daily budget record ([§ 7](#7-abuse-and-bs-exposure)), which an unpair, a copy's purge and `starter.reset` never lower. B's daily starter budget bounds what that can cost ([§ 7](#7-abuse-and-bs-exposure)). B can also reset one requester's count by hand ([§ 9](#9-control-api-387-and-cli)).
- **Lowering `tasks`** below what is counted leaves nothing: remaining is `max(0, tasks − counted − reserved)`. Raising it gives more. `tasks: 0` or removing `starter` stops new starter tasks; running ones finish.

### 3.4 What A learns

A learns the count in two places. Both report B's ledger; neither is the policy, which is the grant's `starter`.

**The card's starter status.** The Agent Card is already per agent and per grant, so per requester. Its compute extension carries, for an agent whose grant has `starter`:

```json
"capabilities": {"extensions": [{"uri": "https://batonly.ai/ext/compute/v1", "params": {
  "...": "...",
  "starter": {"used": 1, "of": 3, "spend_usd": "0.25"}
}}]}
```

- `of` and `spend_usd` are the grant's current `starter.tasks` and `starter.spend_usd`. `used` is counted plus reserved for this requester and agent, so remaining is `max(0, of − used)`. Schema: `starter` in [schemas/agent-card-extension.schema.json](schemas/agent-card-extension.schema.json); example: [examples/agent-card-extension.starter.valid.json](examples/agent-card-extension.starter.valid.json).
- **When B re-sends it.** Whenever `used`, `of` or `spend_usd` changes: a reservation at admission, a reservation released, a refund, a grant revision that sets, changes or removes `starter`, and B's reset. B's connector re-issues the card with `card_revision` + 1 and sends `card.update` (found by comparing, at each tick, what each card would say with what was last sent, so at most one starter `card.update` per peer per 10 seconds; changes that land together share one) ([agent-card.md](agent-card.md#the-batonly-compute-extension), [envelope.md](envelope.md)), after the commit that made the change. Changes that land together (several admissions in one tick) MAY share one re-issue. A grant that drops `starter` gets a card without the field.
- **What A does with it.** A verifies the card as any card and keeps the highest `card_revision`, so a late card never undoes a newer count. A's hint for "free task n of N" is the latest card's status. A shows it before the first task, after a regrant and after B's reset.

**The task's starter metadata.** On each starter task, `Task.metadata["https://batonly.ai/ext/task/v1"].starter` is `{"used": n, "of": N}`:

- `of` is the agent's `starter.tasks` in the revision the task was admitted under. `used` counts this task: counted plus reserved, this task included, at admission. So A shows "free task 2 of 3" on the task.
- It is set on the task's first event (the `SendMessage` response, or the first event of a resubmission) and stays in `Task.metadata` for the task's life, so every `GetTask` shows it. A task that is not a starter task has no `starter` key.
- It labels the task. A's hint follows the card; a card update follows every admission anyway.

**Either way, B decides.** A's hint can lag. B's admission is authoritative. A task B refuses with `starter_used_up` tells A that nothing is left: A treats the agent as out of free tasks until a newer card says otherwise.

## 4. Enforcement on B's side

### 4.1 B's starter key

- B configures a key for starter sessions:

  ```toml
  [starter]
  api_key_file = "/home/me/.config/batonly-provider/starter-key"   # preferred: an owner-only file holding the key
  # api_key_env = "BATONLY_STARTER_OPENROUTER_KEY"         # the fallback: a variable's name
  daily_budget_usd = "2.00"                                # the default; § 7; "0" pauses starter tasks
  ```

- **There is no implicit key.** B names a key file in `api_key_file` (preferred) or an environment variable in `api_key_env` (the fallback); with neither (or without a `[starter]` section) starter tasks are not configured and a starter candidate is `REJECTED` `starter_unavailable`. B's `[runtime.model]` key is never used for starter tasks.
- It MUST be an OpenRouter key, the upstream Mode 2's metering is built for: the proxy needs OpenRouter's prices and `usage.cost`. A `custom` endpoint cannot be priced, so it cannot serve starter tasks.
- **`[starter]` needs `[mode2]`** (starter sessions run on the Mode 2 proxy), and the proxy's upstream must be OpenRouter (a loopback stand-in is allowed for tests). A named file or variable that is missing, unset, empty or not an OpenRouter key (`sk-or-`) stops the whole connector at start, not only starter tasks.
- **The key file (preferred).** `api_key_file` is an absolute path to a regular file that holds the key: not a symbolic link (never followed), owned by B's user, readable by nobody else (mode `0600`; any group or other bit refuses it), with no second name (a hard link), at most 4096 bytes, one key with the trailing newline trimmed, starting with `sk-or-` and made of visible ASCII only. It is read once at start, with those checks made on the open file, and wrapped in the proxy's `Secret`. The rules are those of A's management key file. `batonly starter key set` writes it from standard input (never an argument or the environment) in one step (a private temporary file in the same folder, then a rename), and `batonly starter key status` and `batonly connector doctor` say which source is configured and whether the file can be used, never the key. A file leaves the key out of the connector's environment and out of the service unit: `batonly connector service install` then needs no `--env` and writes only the path (which is in `connector.toml`, not a secret). **On Windows** no owner or mode check is made: the file is only as private as its folder. The data directory is owner-only (your account and SYSTEM, #668), and a file created in it inherits that; a key file kept elsewhere, or one that was in the folder before it was made owner-only, keeps its own access list. `batonly starter key set` says so. The Windows reader opens the file without following a link and checks, after a second ordinary open, that its size and modified time are unchanged (std has no file index without `unsafe`). **Moving from the variable to the file:** unset the variable in your shell, and run `batonly connector service install` again (without `--env` for it) so the unit no longer holds the key; if a variable that holds the bound key is still in the connector's environment, the connector finds it by its value, takes it out of every child's environment, and warns (name only); `batonly connector doctor` and `batonly connector service status` flag it too. The documented name `BATONLY_STARTER_OPENROUTER_KEY` is always taken out of children's environments once `[starter]` exists. **Limits of the leftover check:** it finds a variable only by an exact match with the bound key (a rotated old key is not found); `service status` flags only the default name and names still in `connector.toml`; at most 32 names are noted (the rest are dropped); and `batonly connector service install --env <starter variable>` with a file source still copies the key into the unit (it warns at install). Config errors never repeat a pasted starter key (syntax and typed steps); other sections' validation errors still repeat their own non-key values (an agent or skill ID, the relay, `[runtime.model]`'s provider and model). A leftover `.starter-key.<hex>.tmp` file from a killed `key set` is removed at the next `key set` (when older than a minute). Errors name the file and what is wrong with it (`not found`, `can be read by other users`, `a symbolic link`, `not an OpenRouter key`), never its contents. If both `api_key_file` and `api_key_env` are set, the file wins and the variable is **not read**; a file that cannot be used is an error, not a reason to fall back to the variable. The connector logs which source it used, without the value.
- **Where the key lives.** It is read once at start into the Mode 2 proxy's memory (a `Secret`, never printed or in an error). **With the environment variable** (the fallback, also used by tests) it is also in **the connector process's own environment** for the life of the process (a process cannot remove its own variable without `unsafe`), and in the service unit file if `batonly connector service install --env` copies it there (owner-only, in clear); with a key file neither holds it. Any process of B's user can read another of its processes' environment, so the readers are B's own programs: the shared agent's gateway and anything it runs locally, which the lockdown denies it tools for. Every child process the connector starts either has its environment cleared or loses the variable. No instance, home, entry, checkpoint, log, audit line, usage record, card or message holds it. The instance scan finds an OpenRouter key by its `sk-or-` prefix in config-like files and by known value elsewhere; the starter key is not handed to the scanner as a known value (that would spread it). The owner decided (28 Nov 2026, 12Q-B-02): the key file is the preferred source, the variable stays as a documented fallback, and no key is ever written into the service unit by the file source.
- **Recommended:** a dedicated OpenRouter key with its own `limit` near the daily budget. That limit is the backstop, as the per-task key limit is in Mode 2.

### 4.2 Admission

The connector's admission ([task-lifecycle.md § Admission](task-lifecycle.md#admission)) changes in rule 4 and gains rule 6s:

- **Rule 4 (mode).** A Mode 1 task on an agent whose `modes` hold `2` and no `1`: if the agent has `starter` with `tasks` > 0, it is a **starter candidate** and goes on; otherwise `mode_not_allowed`, as today. A Mode 1 task on an agent that allows Mode 1 is an ordinary Mode 1 task; starter rules don't apply. Rule 4's own-device check is for Mode 3 tasks only, so it never refuses a starter candidate.
- **Rule 5 (caps).** For a starter candidate, `caps.spend_usd` may be omitted and MUST NOT exceed the agent's `starter.spend_usd` (else `caps_exceed_grant`). The grant's `spend_usd` (grant-level or the agent's `caps`) does not apply. `wall_clock_s` and `turns` are checked against the grant as usual.
- **Rule 6 (credential).** A starter candidate carries no `credential`. One that does is invalid params, `-32602`, and the connector drops the key from memory unused.
- **New rule 6s (allowance)**, after rule 6 and before the concurrency limit:
  1. No unit left for this requester and agent (`counted + reserved ≥ tasks`): `REJECTED` with `starter_used_up` ([§ 6](#6-out-of-allowance-fallback)).
  2. Starter tasks unavailable on B's side: no starter key, B paused them (`daily_budget_usd = "0"` or the app's pause), B's starter key failed (401, 402, or a 403 naming the key limit or a budget, [§ 4.4](#44-the-session)) and B has not fixed it, or today's budget cannot hold one more agent's `starter.spend_usd` ([§ 7](#7-abuse-and-bs-exposure)): `REJECTED` with `starter_unavailable`. The fit check uses the agent's `starter.spend_usd`, never A's lower `caps.spend_usd`, so the answer tells A nothing about how much of B's budget is left.
  3. Otherwise the task is a **starter task**. The unit and its share of the daily budget (the agent's `starter.spend_usd`, whatever cap A asked for) are reserved in the commit that admits it.
- Rule 7 (`concurrent_tasks`) and the later rules apply as usual. The order matters: a task refused by a later rule has reserved nothing.
- **Skills and plain chat** (rule 3, #427, #444) are checked as for any task, before rule 4: a task rule 3 refuses gets `plain_chat_denied`, `skill_denied` or `skill_unknown`, in rule 3's order, never a starter reason, and reserves nothing. A starter task may name a skill or none. It runs in the A-paid copy, so its loaded skills are the ones that copy carries ([instances.md § 2.4](instances.md#24-the-template-and-the-skills-an-instance-carries)), and the effective policy is the strictest of the task's own policy (for a task with no skill, `plain_chat`, else `default_skill_policy`) and every loaded skill's ([grant.md § Plain chat](grant.md#plain-chat)). Whether a named skill can load is decided as for Mode 2 (#427's "Works when either of you pays"); a skill that runs only in Mode 3 cannot be a starter task (`skill_unknown`). Starter tasks change who pays, never what is allowed.

### 4.3 Caps

- **Spend:** the starter task's spend cap is the agent's `starter.spend_usd`, or A's lower `caps.spend_usd`. Nothing else (Decided).
- **Wall clock and turns:** the grant's, as for any task. The connector's wall-clock ceiling applies when the grant sets none ([grant.md § Caps](grant.md#caps)).
- **Effective caps in the task metadata.** `spend_usd` and the wall clock are always present, and `turns` whenever the task has one (the grant's, or A's lower one; a grant that sets none gives none). Each is enforced: a starter task always goes through the proxy, at a priced model ([usage.md § Mode 1 caps](usage.md#mode-1-caps) item 1), also on OpenClaw, where an ordinary Mode 1 task has the wall clock only. If OpenRouter's price list can't be fetched, the spend cap is kept and calls are refused `model_price_unknown` until it can be (fail closed).
- **Resubmissions.** Each attempt that reaches `WORKING` counts as its own unit ([§ 3.1](#31-what-counts-decided)). Its caps are what any resubmission gets: those of the revision it is admitted under, less what earlier attempts in the chain used ([usage.md § Mode 1 caps](usage.md#mode-1-caps) item 6, [grant.md § Caps](grant.md#caps)), so a chain spends at most one `spend_usd`. Its wall clock runs from the first attempt's start ([task-lifecycle.md § Resubmission](task-lifecycle.md#resubmission)).

### 4.4 The session

- **Attribution.** A starter task uses the copy's metered session slot, as a Mode 2 task does: one metered session at a time per shared agent today (O22, [usage.md § Mode 1 caps](usage.md#mode-1-caps) item 2), per instance after #425 (instances.md § 5.3). Starter and Mode 2 tasks of one copy wait for each other in `SUBMITTED`, and the next session starts only after the proxy has been quiet for the handover period (30 s, which profile-token requests can postpone by at most 5 minutes, #663), so a turn that outlived its task is refused rather than charged to the next one. In #425's proxy map (profile token → instance, payer, slot) the slot's session carries its own upstream key and payer: A's credential for a Mode 2 session, B's starter key for a starter session. The copy stays A-paid, so a starter task is not a payer switch (no restart, no model change), and the copy's token is accepted while a starter session runs, as while a Mode 2 session runs (instances.md § 5.3).
- **Model.** The session's model is the copy's model, `[mode2] model`. A's free tries run on the same model as A's paid tasks later.
- **Metering and caps:** as [usage.md § Mode 1 caps](usage.md#mode-1-caps) items 1 to 6, with B's starter key and `spend_usd` the starter cap: admission per request, the `max_tokens` clamp, forced usage reporting, metering from `usage.cost` and reconciliation ([§ Cap enforcement](usage.md#cap-enforcement) items 3 to 5, 7 and 8). Outside a starter task's session the proxy sends nothing upstream with the starter key (item 5).
- **Routing: the copy's, not B's own Mode 1 routing.** The copy's contexts hold A's Mode 2 turns, sent with zero retention, and a starter task in the same context replays them; a payer switch retires contexts for the same reason (instances.md § 5.5). So a starter session keeps the copy's Mode 2 routing: the privacy routing (`zdr: true`, `data_collection: "deny"`, and the refusals of [usage.md § Privacy routing](usage.md#cap-enforcement)), `max_price` and `cancel_routing` ([§ Cap enforcement](usage.md#cap-enforcement) item 6). The grant has Mode 2, so its model passed the zero-retention model check when it was issued. The Hermes tools refusal applies (instances.md § 5.3). The other way round, contexts are not retired when A's next task is a Mode 2 task, as a payer switch does (instances.md § 5.5): a starter task runs in the A-paid copy, which loads only the skills allowed in Mode 2, so replaying its turns on A's account exposes nothing a Mode 2 task there would not.
- **BYOK** in a starter session is B's own account's, on B's starter key: as [usage.md § Mode 1 caps](usage.md#mode-1-caps) item 3, it is not reported and not ended on, and a BYOK response without the provider's charge is charged its maximum. The Mode 2 BYOK handling of A's key (`mode2_privacy` records, ending a task on BYOK) does not apply.
- **No `credential.*` messages.** The connector never sends `credential.request` or `credential.release` for a starter task. B's key has no per-task expiry, so `key_expired` cannot happen.
- **At the cap:** as [usage.md § Mode 1 caps](usage.md#mode-1-caps) item 4: the proxy refuses the call with 403 (`batonly_cap`) and `cap_spend`, `cap_turns` or `cap_wall_clock`, and the kill switch ends the task `FAILED` with that reason, `resubmittable: false`. A request that does not fit in what is left is refused alone with 413 `request_over_cap`; it counts as a turn and the session goes on. When the agent's turn then ends with no call charged since, the task ends `cap_spend`, whatever the runtime reports, `COMPLETED` included ([§ Cap enforcement](usage.md#cap-enforcement) item 5, #663). The cap wins over an answer the agent gives after a refusal, as in Mode 2. Each of these ends the task on a cap, so it counts ([§ 3.1](#31-what-counts-decided)).
- **B's key errors:** as [usage.md § Mode 1 caps](usage.md#mode-1-caps) item 4: upstream errors on B's starter key are not key reasons, since `key_*` and `upstream_budget` are about A's key. They reach the agent unchanged, and the turn fails (`runtime_error`). A **starter-key failure** is a 401, a 402, or a 403 that names the key limit or a budget (`error.metadata.limit_source`, or a workspace budget, as in [usage.md § Cap enforcement](usage.md#cap-enforcement)'s upstream table). The proxy classifies it from structured fields only and never reads `error.message`, so no text in an error body can mark B's key failed. A 401 or 402 counts unless `error.metadata.provider_name` is present (a downstream provider's own refusal, not B's key; unverified by a live call). A 403 counts only when `error.metadata.limit_source` is exactly `openrouter_key_limit` or `workspace_budget`, or `error.metadata.scope` is exactly `key_limit`; of these only `openrouter_key_limit` with `scope: "key_limit"` was measured (spike #6), and `workspace_budget` is unverified. A miss is safe: the key is not marked failed, the turn fails, and the unit is used (unless § 3.2 classes the cause as B's). That is B's fault: with $0 spent the unit is given back ([§ 3.2](#32-reservations)), and the connector marks starter tasks unavailable until B acts (`starter_unavailable`, [§ 7](#7-abuse-and-bs-exposure)) and shows B the `starter_key_failed` warning ([§ 9](#9-control-api-387-and-cli)). A's app words a `runtime_error` on a task with `starter` in its metadata as a failure on B's side ("This free task stopped on <name>'s side"). Any other 403 (a moderation refusal, for example) fails that turn only: the key is not marked failed, and the unit is used unless § 3.2 classes the cause as B's. This follows the owner's decision of 2026-11-24 (§ 12 item 8).
- **Usage records:** as [usage.md § Mode 1 caps](usage.md#mode-1-caps) item 6: interim at most every 60 s while spending, one final record on its terminal state, with `mode: 1`, `payer: "provider"`, the real spend in `model.cost_usd`, no `model.by_model`, `cost_source` `provider_reported` or `computed` (never `unknown`: the model is always priced), the effective caps, and `cap_hit`. Example of the shape: [examples/usage-record.mode1.valid.json](examples/usage-record.mode1.valid.json). B's audit log books the spend against the starter ledger.

### 4.5 Waits, approvals and instances

- **`ask` skills.** A starter task waits for B's approval like any task, holding its reservation. B's approval view says who pays: "You pay: free task 2 of 3 for <name>, up to $0.25". B declines or doesn't answer: `REJECTED`, reservation released.
- **`INPUT_REQUIRED`.** The task keeps its unit and its cap while it waits for A. A's answer is part of the task and costs no unit. An answer that waits for B (task-lifecycle.md § Auth-required) changes nothing here.
- **Wall clock** runs as for any task, waits included (O9).
- **#425 rule 4b and resource guards.** A starter task waits in `SUBMITTED` while the instance is not `ready`, as any task does, with the same `waiting_on` hints. It holds its reservation meanwhile. An instance in `failed` fails it `runtime_unavailable` straight from `SUBMITTED`, which does not count.
- **Payer switch (#425 § 5.5).** A starter task runs on an A-paid copy and is not a switch. If B re-issues the agent as B-paid (`[1]` or `[1, 3]`), B's tooling drops `starter` ([§ 2.2](#22-which-agents-may-offer-starter-tasks)); starter tasks admitted before keep running to their end. The ledger is kept, so switching back does not refill the allowance.
- **Unpair.** The units of running or unsettled starter tasks outlive the unpair until they settle ([§ 3.3](#33-where-the-count-lives)); the ledger row and the settled units go with the requester.
- **Revocation, expiry, pause and B's Stop** end starter tasks as any task. Whether the task counts follows [§ 3.1](#31-what-counts-decided).

### 4.6 No automatic resubmission

The connector never resubmits a starter task by itself (Decided), whatever `restart.auto_resubmit_max` says. The attempt would use one of A's free tasks without A choosing to. The interrupted task stays `FAILED` with `resubmittable: true`, and A's app offers "Try again (uses free task 3 of 3)" or "Try again, you pay". "Try again, you pay" is not a resubmission: like "Send again, you pay" ([§ 5](#5-what-a-does)), it sends a new Mode 2 task in the same context, with A's key and A's caps, and the old task stays as it was. A's own resubmission is admitted like a new starter task: it needs a free unit, and without one it is `REJECTED` with `starter_used_up` (the old task stays resubmittable, since the attempt never ran).

## 5. What A does

- **When to send a starter task.** For an agent whose grant has `starter` and whose card's starter status shows a unit left, A's app preselects "<name> pays (free task n of N, up to $<spend_usd>)" for a new task. A sends `mode: 1`, no `credential`, and `caps` with at most `spend_usd` = the starter cap (or none). A MUST NOT mint a key for it, and the AI-billing sheet (paste, test, keychain) does not appear.
- **A may still choose to pay.** A's user can pick "You pay" (Mode 2 with a key) while units are left. That task is an ordinary Mode 2 task and costs no unit.
- **Wording.** "<name> pays for your first N tasks", "Free task 2 of 3", "Up to $0.25 each". After the last one: "You've used <name>'s 3 free tasks. Add your AI key to keep going." Never "starter", "Mode 1" or "allowance" on screen ([ui-contract.md](../dev/ui-contract.md), plain terms).
- **On a cap hit** (`cap_spend` on a starter task): "Stopped at <name>'s $0.25 limit for free tasks", with "Send again, you pay" (a new Mode 2 task in the same context, launch plan fix 5). A's caps are its own for that new task.
- **When the free tasks run out** (the card shows none left, or B answers `starter_used_up`): by default **A asks first**. It offers "Send again, you pay" with the same message, and shows the AI-billing sheet if A has no key yet. A never spends A's key without its user's choice.
- **Opt-in: "Use my key automatically when free tasks run out"** (A's setting, per provider, off by default; Decided). With it on and a key set up, A's app sends the next task, or resends one refused `starter_used_up`, as a Mode 2 task with A's key and A's usual caps, without asking, and says so on the task ("You paid: <name>'s free tasks are used up"). A resends a refused task at most once. It never applies to `starter_unavailable` (B's side is paused or out of budget for today; A asks), and never to a task that hit `cap_spend`.
- **On `starter_unavailable`:** "<name>'s free tasks are paused for now. Try later, or pay with your own AI key."
- **The A-local send check.** A's app does not send a no-key task to an A-paid agent whose grant has no `starter`; it asks for a key, as today.

## 6. Out of allowance: fallback

Decided rule: a no-key task out of allowance falls back to the grant's normal payer rules. If there are none for it, it is refused.

| Agent's `modes` | No-key Mode 1 task, units left | No-key Mode 1 task, none left |
| --- | --- | --- |
| A-paid (`[2]`, `[2, 3]`), with `starter` | Starter task | `REJECTED` `starter_used_up` |
| A-paid, without `starter` | `mode_not_allowed` (as today) | `mode_not_allowed` |
| Mode 3 only (`[3]`) | `mode_not_allowed` (no copy; `starter` ignored) | `mode_not_allowed` |
| B-paid (`[1]`, `[1, 3]`) | Ordinary Mode 1 task (no `starter` there) | Ordinary Mode 1 task |

`starter_used_up` is not resubmittable and has no params. B's connector never turns a no-key task into a Mode 2 task by itself: only A can mint A's key.

## 7. Abuse and B's exposure

- **Per person:** at most `tasks` × (`spend_usd` + one request's overshoot) per requester per agent. The overshoot is the usual "spend can exceed the cap by at most one request" ([usage.md § Cap enforcement](usage.md#cap-enforcement)). With the defaults: about $0.75 per person and agent.
- **Many agents:** the count is per agent, so a person with three starter agents can use 3 × 3 tasks. The owner accepted this exposure (Decided); B sees the total in the grant form.
- **Re-pairing to reset:** unpair then pair again is a new requester with a fresh allowance. Each pairing needs B: a new link from B, one joiner per link, and the safety code check (pairing.md). So a reset costs B a deliberate act.
- **Many devices:** in MVP each device is its own requester. One person with four devices is four people to B, each paired by B. Phase 3 (#44) ties devices to one user identity, which then becomes the requester.
- **The daily starter budget (default `"2.00"` USD a day, Decided):** a connector-wide bound on all starter spend, across all requesters and agents. At admission the connector reserves the agent's `starter.spend_usd` (never A's lower cap) against today's budget. At the task's end the reservation is replaced by the final usage record's `cost_usd`. A task's spend is booked to the day it was admitted, even when it ends the next day. A task that would not fit is `REJECTED` with `starter_unavailable`; spend can exceed the budget only by the per-task overshoots of the tasks running when it filled. "Today" is B's local calendar day (the operating system's offset from UTC, read at most every ten minutes with a short timeout; UTC when it cannot be read, which is always the case on Windows in this build), and it only moves forward: a clock set back keeps the later day and its spent figure. A clock set forward and then corrected therefore leaves the record on a later day than the clock's, and it fails closed until then: no new day's budget opens before the record's day is reached. B recovers with `starter.reset_day` ([§ 9](#9-control-api-387-and-cli)), which moves the record back to the clock's day. `"0"` pauses starter tasks. Tasks parked before or between turns (`SUBMITTED`, `AUTH_REQUIRED`, `INPUT_REQUIRED`) hold their budget share while spending $0; each grant's `concurrent_tasks` bounds how many one requester can park.
- **Where the budget lives:** a connector-wide durable record in the connector's task store, next to the `starter_ledger` rows, one row per local day with the spent and reserved figures and the latest day seen, changed in the same commits as the reservations and final records. An unpair, a copy's purge and `starter.reset` never lower it.
- **Total exposure:** at most min(people × agents × `tasks` × `spend_usd`, days × `daily_budget_usd`), plus overshoots. The starter key's own OpenRouter `limit` is the backstop if the meter fails.
- **Key safety:** B's starter key never leaves the proxy's memory. A starter task cannot read it; its calls carry only the copy's profile token.
- **No carry-over across unpairing (Decided).** The connector keeps nothing of an unpaired device to recognise it later. #425 makes re-pairing a new person on purpose, and the daily budget bounds the cost.

## 8. Errors and reasons

New task reasons ([errors.md § Task reasons](errors.md#task-reasons)):

| Reason | A2A state | Resubmittable | Meaning |
| --- | --- | --- | --- |
| `starter_used_up` | `REJECTED` | — | A no-key Mode 1 task to an A-paid agent whose starter allowance for this requester is used up. No params. A offers "Send again, you pay" |
| `starter_unavailable` | `REJECTED` | — | A no-key Mode 1 task that would be a starter task, but B's side can't fund it now: today's starter budget is reached, B paused starter tasks, B has no starter key, or B's key failed. No params. A says to try later or pay |

An older A that does not know these shows a generic refusal ("Not accepted").

Existing reasons on starter tasks: `cap_spend`, `cap_wall_clock`, `cap_turns` as usual (`cap_spend` also when the turn ends after a 413 `request_over_cap`, [§ 4.4](#44-the-session)); B's starter key failing gives `runtime_error`, as on any Mode 1 task; `key_limit`, `key_expired`, `key_revoked`, `upstream_budget`, `credential_missing` and `caps_missing` never occur. A credential on a starter candidate is `-32602`.

## 9. Control API (#387) and CLI

**Grant issue** (control API `grant.issue`, `pair show`, `grant issue`):

- `starter: {tasks, spend_usd} | null` per agent. `--starter 3 --starter-spend 0.25`, `--no-starter`. With `payer: "them"` and starter on but no numbers, the defaults apply.
- Errors: `starter_needs_a_paid` (an agent whose modes include 1 or lack 2), `starter_out_of_range` (`tasks` over the maximum, `spend_usd` zero or malformed), `starter_key_missing` (no starter key configured).
- The preview adds `starter_exposure: {per_person_usd, daily_budget_usd}`.

**Status model** (instances.md § 9):

- Each requester row's agent entry gains `starter: {tasks, spend_usd, counted, reserved, remaining, spent_usd} | null`.
- Connector-wide: `starter_budget: {daily_budget_usd, spent_today_usd, reserved_usd, resets_at, paused, key: "ok" | "missing" | "failed"}`.
- Events: `starter.changed {requester_id, agent_id, counted, reserved, remaining}`; `starter.budget {level: "low" | "reached", spent_today_usd}` at 80% and 100%; `starter.key_failed {status}` (401, 402 or 403, as the `starter_key_failed` warning's param).
- Warnings: `starter_key_failed`, `starter_budget_reached` (shown until cleared; [errors.md § Connector warnings](errors.md#connector-warnings-b-only)).

**Operations:**

| Op | Effect |
| --- | --- |
| `starter.reset {requester_id, agent_id}` | Sets `counted` to 0 (open reservations kept; today's budget record unchanged). Audit-logged before it runs, and again with how it came out. Re-issues that requester's card with the new starter status (`card.update`) |
| `starter.reset_day {}` | Moves the daily budget record's day back to the clock's current local day, after a clock that was set forward and corrected ([§ 7](#7-abuse-and-bs-exposure)). The new day keeps the spent and reserved figures of the record it replaces, so it never lowers spend. Written to the connector audit file, not to a grant's audit log |
| `starter.set_budget {daily_budget_usd}` | Changes the daily budget; `"0"` pauses. Takes effect for the next admission. The reply warns when an existing free-task cap (any agent) is above the new budget, or above the file's value that holds after the next start |
| `starter.pause` / `starter.resume` | Pauses and resumes all starter tasks without changing the budget |

CLI: `batonly starter status [<peer>]`, `batonly starter reset <peer> [--agent <id>]`, `batonly starter budget <usd>`, `batonly starter reset-day`, `batonly starter key set [--file <path>]` and `batonly starter key status` (B's key file, [§ 4.1](#41-bs-starter-key); no running connector needed), `batonly starter pause|resume`. `connector activity` shows "you (free task 2 of 3)" as the payer of a starter task, with its metered spend.

**As built (12q PR C).** The ops are queued commands of the running connector (`{"op": "starter.reset", "peer": <device> | "requester_id": <rq-...>, "agent_id": <id>?}`, and so on); every refusal is `{"ok": false, "error", "reason": <code>, "params": {}}` with the codes of [errors.md § Starter tooling codes](errors.md#starter-tooling-codes-b-only). Where this section's wording is looser than the code:

- **The pre-ticked default** is the grant flags' default for a **new** grant whose modes are mode 2 (alone or with mode 3) on a connector with `[starter]` whose running connector reports the starter key `ok`; there is no `--payer` flag, since "they pay" is mode 2. A re-issue keeps what the grant has (`kept_starter` in the spec) and never adds `starter`; a kept `starter` on an agent that now allows Mode 1 or lacks Mode 2 is dropped, with the change shown, not refused. `--starter 0` equals `--no-starter`.
- **`starter_exposure`** is in the `grant.issue` reply and printed with the grant's summary; `batonly`'s offline preview checks `starter_key_missing` only against `[starter]` being in `connector.toml` (the running connector checks the bound key).
- **`starter.set_budget "0"` and `starter.pause`** both hold free tasks back (two facts: a pause by hand and a budget of 0; a budget never lifts a pause by hand). The pause is kept across a restart; a runtime budget is kept only while lower than `connector.toml`'s `daily_budget_usd` and the file is unchanged, else it is deleted.
- **Audit:** a per-grant log can be exported (`batonly grant audit --raw`) and handed over, so it holds nothing of B's budget. `starter.reset` writes an intent entry (no dollar amount) to the grant of the person it names **before** the count changes, and after it a second entry saying whether the reset happened (with the count its own transaction read), so a reset is never unrecorded and no entry claims a reset that did not happen. A person with no grant to write in has both entries in the **connector audit file** instead (`connector/connector-audit.jsonl` in B's data directory), and a reset whose intent cannot be written to either place is refused (`starter_audit_failed`, nothing changed). `set_budget`, `pause`, `resume` and `reset_day` write only to the connector audit file, before they act. That file has the grant logs' format and integrity (hash chain, `seq`, a head anchored in the connector's task store, an advisory lock, a torn last line cut off, a file that does not verify set aside with a `log_restarted` record); it is owner-only, **B's alone**: it holds B's old and new budget, is not reachable through `grant audit` (not in the `audit/` directory, no grant ID), and is never exported or sent to A. `set_budget` upward, `resume` and `reset_day` (which lifts the block on admissions while the clock is behind the latest day seen) raise what B can be charged, so they are refused (`starter_audit_failed`, nothing changed, the day does not move) when their entry cannot be written; `pause` and `set_budget` downward only lower it, so they go ahead and say `audited: false` with a warning. B reads and verifies it with `batonly connector audit [--verify] [--json]` (no `--raw`). **What the file can and cannot say.** A `starter_control` entry is written before its change, so one written just before a stop may record a raise or resume that did not take effect (it errs toward over-reporting). A reset request (`starter_reset`) with no `starter_reset_result` after it for the same requester and agent means the outcome is not recorded (the connector stopped between the reset and its result, or the result could not be written; `grant audit` and `connector audit` print "outcome not recorded"): `batonly starter status` shows where the count stands, and a repeat reset is harmless. A pair with no ledger row has nothing to reset and gets no entry. **Restarts.** A file that does not verify (against its stored head too) is started again with the grant logs' plan mechanism, without the failure count: a plan (`connector-audit.jsonl.restart`, a `log_restarted` record) is written and marked in the task store, the earlier file is moved to `connector-audit.jsonl.set-aside-<unix ms>` (refused if that name is taken), the new file begins with the planned record, and only then is the stored head replaced, in one step; a stop or failure anywhere is finished by the next write. The op that caused it answers with a `warning`, and `batonly connector audit` prints a line per restart (and `restarted` / `restarts` in `--json`) with whether the set-aside file still exists and still has the recorded SHA-256. A set-aside file itself is checked by hand: its hash is the one in that line (`shasum -a 256`), and its chain can be read with any JSON Lines tool (`prev` is the previous record's `hash`, as in the grant logs). A file that cannot be read as text (bytes that are not UTF-8, or a read error) is not set aside: raises and resumes stay refused until B stops the connector and moves the file (and its `.lock`) aside by hand; the next write then starts a new file and, since the stored head no longer matches, records the restart. A deleted file with a stored head is reported INCOMPLETE (exit 1), as for a grant's log. **Permissions.** Owner-only means mode 0600 on Unix; on Windows it rests on the data directory's ACL (CN-15, owed before the Windows beta). `resume`, `set_budget`, `reset` and `reset_day` lapse after a minute in the command queue.
- **Caps:** a single free-task cap above the daily budget is refused, comparing with the lower of the running budget (which may be a temporary raise) and `connector.toml`'s value, which is what holds after the next start; a per-person total above it is a warning.
- **`starter.reset_day`** takes no day: the connector reads its own local day. It folds every later day row into it, keeping spent and reserved.
- **Events** go to a bounded in-memory log read with `starter.events {since}` until the control socket (#387) carries them; the payloads are those above, in the envelope `{seq, type, at, requester_id?, agent_id?, data}`.
- **`starter_budget_reached`**'s `spent_usd` is today's spend plus reservations, the quantity the budget check uses.
- The #525 subscription-login warning is in the `grant.issue` reply's `warnings` when a grant newly gives an agent free tasks.

**UI notes for B:** in the grant form, "Pay for <name>'s first [3] tasks, up to [$0.25] each" under "They pay", pre-ticked. On the People list, "2 of 3 free tasks used, $0.31 spent". In Settings, the daily budget with today's spend and a pause switch. A cap notice for a starter task reads "<name>'s free task stopped at your $0.25 limit".

## 10. Rollout

1. **Spec** (this document; grant, task-lifecycle and errors edits; schema and example).
2. **Proxy:** the Mode 1 capped session of #622 on the A-paid copy's slot, with B's starter key upstream (`payer: provider`) and the copy's Mode 2 routing, next to the credential-keyed one; B's key errors passed through and reported to the connector. Depends on #425 PR 3 (the session map) only for instances; on today's single slot it works as is. **Done (library):** `ProxyConfig.starter_key` (refused on a passthrough proxy, empty or not a header value), `SessionParams.starter` (needs the key, `payer: provider`, a `spend_usd` cap and no `upstream_base_url`, else `StarterUnavailable`), Mode 2 routing for the session, and `SessionEvent::StarterKeyFailed(reason)`, sent once when B's key draws a 401, 402 or a 403 naming the key limit or a budget; the connector does not start a starter session yet (item 3).
3. **Connector** (**done so far:** `AgentGrant.starter` and `starter_policy()` in batonly-core): the ledger, reservations, the B-fault refund, rule 6s, the daily budget, the card's starter status and its `card.update`s, metadata `starter`, no auto-resubmit, usage records with `payer: provider` in a metered session, `[starter]` config.
4. **B's tooling:** grant flags, control API ops and status, CLI. **Done** (12q PR C, [§ 9](#9-control-api-387-and-cli)): `--starter`, `--starter-spend`, `--no-starter`; the validation and its three codes; `starter.status`, `starter.events`, `starter.reset`, `starter.reset_day`, `starter.set_budget`, `starter.pause`, `starter.resume`; `batonly starter ...`; `connector activity` naming the free task. The desktop app's screens are not part of this.
5. **A's app:** the card's starter status as its hint, the no-key send, the wording, ask-first and the opt-in automatic fallback.

## 11. Decided (2026-11-19)

1. Per-agent grant field `starter: {tasks, spend_usd}`; defaults 3 and `"0.25"` when B enables it; absent means none.
2. B counts per requester per agent, authoritatively; the count survives re-issues, revoke-then-regrant and the #425 migration; re-pairing is a new requester, bounded by a daily starter budget.
3. Counted: every admitted task that reaches `WORKING`, resubmissions and follow-ups included, `FAILED` included (but see the refund in § 12). Not counted: `REJECTED`, canceled before start, answers within a task.
4. A starter task's spend cap is `spend_usd` alone; the grant's A-paid spend caps don't apply; other caps apply.
5. Out of allowance, a no-key task follows the grant's normal payer rules, else `REJECTED` `starter_used_up` (not resubmittable, no params).
6. A learns the count from `Task.metadata[...].starter = {used, of}` on each starter task (and from the card, § 12).
7. A sends no key for a starter task.
8. Enforcement is a metered proxy session with B's key, not the Mode 1 pass-through. (Since #284, every Mode 1 task through the proxy is metered this way; a starter task uses those caps, § 1.)

## 12. Owner decisions on the open questions

**Decided (owner, 2026-11-19):** all nine recommendations adopted.

1. **Daily starter budget:** `"2.00"` USD a day by default, on B's local calendar day ([§ 7](#7-abuse-and-bs-exposure)).
2. **No automatic resubmission** of a starter task ([§ 4.6](#46-no-automatic-resubmission)).
3. **B-fault refund:** a task that fails after `WORKING` through B's fault (`interrupted`, `runtime_not_ready`, `runtime_error`, `runtime_rate_limited`, or B's key reasons) with $0 spent gives its unit back ([§ 3.1](#31-what-counts-decided), [§ 3.2](#32-reservations)). Since #284, B's key failing arrives as `runtime_error` (§ 4.4), so it is still given back. **Clarified by the security review, 2026-11-24:** `runtime_error` is refunded only when the connector traced it to B's starter key or the proxy, and the other B-fault reasons only when not traced to the task's own input ([§ 3.2](#32-reservations)); the churn bound there delays admissions and refunds nothing less.
4. **No carry-over across unpairing** ([§ 3.3](#33-where-the-count-lives), [§ 7](#7-abuse-and-bs-exposure)).
5. **A learns the count early through the card,** not a new message type: the card's starter status `{used, of, spend_usd}` in the compute extension, re-issued with `card_revision` + 1 and `card.update` on every change. The per-task `{used, of}` stays ([§ 3.4](#34-what-a-learns)).
6. **Out of free tasks, A asks first** by default, with an opt-in "Use my key automatically" ([§ 5](#5-what-a-does)).
7. **`tasks` maximum 100,** and B's grant form pre-ticks "Pay for their first 3 tasks" under "They pay" ([§ 2.3](#23-issuance-and-defaults)).
8. ~~**Reuse `key_limit`, `key_revoked` and `upstream_budget`** for B's starter key.~~ **Changed by the owner, 2026-11-24:** as for any task on B's key (#284, [usage.md § Mode 1 caps](usage.md#mode-1-caps) item 4), errors on B's starter key pass through to the agent and fail the turn `runtime_error`; the key reasons stay about A's key. With $0 spent the unit is given back ([§ 4.4](#44-the-session)).
9. **Per-agent exposure** (agents × tasks × cap per person) is accepted ([§ 7](#7-abuse-and-bs-exposure)).
