# Instances: an isolated copy of the shared agent per requester

**Status: proposed (draft for review, #425); not yet implemented.** Until it ships, the one-requester rule (#283, #306) and its "agent already shared" states stay as they are, and the messaging must not promise one-to-many sharing.

**Already decided by the owner (2026-11-18 and 2026-11-19, on #425, #405 and #327):**
- Each requester gets their own copy, which persists across tasks (it is not created per task).
- #425 ships before the first public release.
- #405 (who pays, set per person) folds into it.
- #387's status model is designed after this spec.
- Once this lands, the one-requester rule and its UI states are legacy.
- **No count of people.** There is no cap on requesters or instances. Any guard is a machine-resource guard (disk, memory, processes) that B configures, with a sane default and a clear refusal (§ 7).
- **No billing, no metering, no remote flags in the connector.** Personal sharing is free and open source for good. The connector has at most a policy hook, and it is a local no-op trait (§ 11). Counting sharing members is the hosted service's job.

**Decided by the owner on 2026-11-19** ("all recommendations yes"): every question this spec asked, listed in § 13. Items still marked **Proposed** are design details that wait for review or PR 1's contract checks, not open owner questions. Two points raised after the merges of #427, #444 and Mode 3A were decided by the owner on 24 Nov 2026, each as its default (§ 13.1).

For #425 and #405, with #427 (shared skills; strictest-of admission), #428 (OpenClaw memory off), #444 (`plain_chat`; skills approved later), Mode 3A (mode3.md § 14), #387 (control API), #409, #283/#306, #424, #438 and #22. Background: [grant.md](grant.md), [agent-card.md](agent-card.md), [task-lifecycle.md § Admission](task-lifecycle.md#admission), [usage.md § Cap enforcement](usage.md#cap-enforcement), [mode3.md § 7.1–7.2](mode3.md#71-opting-in-the-mode-3-template-and-what-a-will-see), [connector.md](../dev/connector.md), [mvp-decisions S2](../mvp-decisions.md), [threat model RT-4, RT-11, R10](../security/threat-model.md).

## Summary

Today one shared agent serves every requester: one OpenClaw agent entry, or one connector-owned Hermes home with its own gateway. So the connector serves each agent to at most one requester unless B opts in (`[sharing] multiple_requesters = true`, connector-wide), and then requesters share the agent's runtime state.

This spec splits the shared agent in two:
- **The template:** what B approved for the agent. In Modes 1 and 2 that is #427's approved, hash-pinned, instruction-only skills, plus the connector's fixed files. It is never served directly.
- **An instance per requester:** a persistent runtime copy of the template, with its own runtime ID, peer name, binding or gateway, workspace, sessions and tokens. Only that requester's tasks reach it.

Who pays (Mode 1: B's model account; Mode 2: A's capped key) becomes a property of the grant, and so of the instance, instead of the connector (#405).

A still sees one Agent Card per shared agent. Instances are B's implementation detail. The card gains only an `isolation` field, so A's app can say truthfully whether other people using this agent can see A's conversations.

```
                      B's connector                              runtime(s) on B
A1 ─ grant g1 ─┐   ┌────────────────────────────────┐      ┌────────────────────────────────┐
A2 ─ grant g2 ─┼──▶│ admission → the instance of    │─tok1─▶ instance rh-req-3f9a…  (A1)    │
A3 ─ grant g3 ─┘   │ the grant's requester (§ 2.3)  │─tok2─▶ instance rh-req-c07e…  (A2)    │
                   │ Mode 2 proxy: one session slot │─tok3─▶ instance rh-req-91bd…  (A3)    │
                   │ per instance (§ 5.3)           │      │  all copied from the template   │
                   └────────────────────────────────┘      └────────────────────────────────┘
```

## 1. What the code says today (read before the design)

Checked against `feature/phase2-compute-offload` at `cdf8117`, and the #427 and #428 branches. Several of the issue's assumptions are narrower or different in the code:

1. **Hermes is not on B's multiplexed gateway.** The connector writes its own `HERMES_HOME` (`<data>/connector/batonly-shared/hermes/<agent>/`) and supervises one gateway on it (`runtime/hermes/profile.rs`, `supervisor.rs`). Multiplexed profiles were rejected in spike #2 § 6:
   - they are served by forwarding, which means `streaming: false`, no early task ID and no `SubscribeToTask`, and the adapter needs all three;
   - every route shares the root's token set, rate limiter and audit, and per-route tokens aren't supported;
   - `platform_toolsets.a2a` is ignored on forwarded turns.

   So instances on Hermes are **one connector-owned home and one supervised gateway per requester** (§ 3.2). Mode 3 already runs per-attempt gateways next to the shared one this way (`mode3/hermes_home.rs`). Hermes's host-wide gateway lock lives under `$HOME`, and `HOME` points into each home, so each home has its own lock.
2. **Skills (#427).** Before #427 the model got no skills at all in Modes 1 and 2. #427 makes B approve instruction-only skills (`batonly connector skills approve <agent>`: full text shown, name and SHA-256 pinned, withdrawn when the file changes, applied at connector start):
   - **OpenClaw:** the approved `SKILL.md` files are copied into the agent's workspace `skills/`; the entry has a mandatory exact `skills: [<names>]` list; only `skills_read` is un-denied.
   - **Hermes:** the approved bodies are written into the home's `SOUL.md`; the `skills` toolset stays off.

   Instances carry exactly this mechanism, per instance (§ 2.4).
3. **Memory (#428).** OpenClaw's memory dreaming has no per-agent switch. #428 turns it off for the whole gateway, turns the `session-memory` hook off by name, turns memory search off per entry (`memory.search.enabled: false`), and removes the memory files (`memory/`, `DREAMS.md`, `MEMORY.md`, `memory.md`, `.openclaw-repair/{dreaming,root-memory}`) from the workspace at start. Readiness refuses them coming back. OpenClaw offers no call that deletes memory-core's per-workspace namespaces in its state database, so the design never reuses a workspace path (§ 2.3). Hermes's `memories/` is excluded.
4. **What the shared agent still shares across requesters, with #427 and #428:**
   - one runtime identity (OpenClaw session store, bootstrap files and per-workspace state; Hermes `state.db`, `a2a_conversations/` and token set);
   - one model key and rate limiter;
   - one gateway or A2A channel, whose restart interrupts everyone.

   Instances make isolation **structural** instead of depending on each runtime keeping sessions apart and every memory feature off.
5. **Who pays is connector-wide.** `[mode2]` makes the connector serve Mode 2 only (`config.rs` `GrantSpec::to_grant`; OpenClaw `file_limits`). OpenClaw writes exactly one proxy provider, `models.providers.batonly-mode2`. The proxy runs one session slot behind one profile token (`batonly-proxy`, O22). All three become per instance (§ 5).
6. **Runtime names are derived from the device key.** OpenClaw's peer name is `bt-` plus a hash of the device ID (`openclaw/mod.rs` `peer_name`). Hermes's is `peer-` plus the first 16 characters of the device ID (`PeerToken::name_for`). Runtime contexts are keyed by `grant_id` (`store.rs` `runtime_context`).
7. **A key rotation is two-phase.** When A rotates its device key, `rotate_peer` revokes the old key's grant at once (`peer_key_rotated`) and drops its runtime token. Only when B re-checks the safety code does `confirm_peer` re-issue the grant to the new key, with a **new `grant_id`** at revision 1 (`daemon/peers.rs` `reissue`). Between the two, the requester has no live grant. Both phases run under `grant_ops`, the connector-wide mutex that also serializes `publish_grant` and revocations.
8. **One adapter, one shared agent.** `ConnectorConfig::check` refuses more than one `[[agents]]` for OpenClaw and Hermes. Instances keep **one shared agent per connector**: they are N runtime agents behind one wire `agent_id`.
9. **OpenClaw routes by bindings, not by `exposeAgents`** (#402: `resolveAgentRoute`). Each Mode 3 slot has its own peer and an exact `match.peer` binding (`slots.rs` `slot_binding`). Instances use the same mechanism.
10. **Restarts.** OpenClaw: a peer added or removed rewrites `channels.a2a`, which restarts the channel and drops every running A2A task. Hermes: today every new grant restarts the one shared gateway (30 s drain, then a start), interrupting every other requester (`daemon/mod.rs` `publish_grant`).
11. **A self-run Hermes gateway** (`manage_gateway = false`): the connector can't start, stop or restart a gateway B runs. For this release the connector refuses it (#438), so every Hermes agent's gateways are the connector's.

## 2. Model: template and instances

### 2.1 Terms

| Term | Meaning |
| --- | --- |
| **Shared agent** | B's `[[agents]]` entry and the grant's `agent_id`, unchanged on the wire. |
| **Template** | What B approved for the shared agent in Modes 1 and 2: the #427 approved skill set, plus the connector's fixed files. Never served directly. |
| **Instance** | One requester's persistent runtime copy of the template: an OpenClaw agent entry with its own workspace, peer and binding, or a Hermes home with its own gateway. |
| **Requester** | A person as B's connector knows them, identified by a connector-minted `requester_id` (§ 2.2). In MVP that is one pairing and the device keys it rotated to through B-confirmed rotations. Phase 3 (#44) maps it to a user identity. |
| **Requester device** | One Ed25519 device key. A requester has exactly one current device; earlier ones are kept for audit. |

### 2.2 The requester key (Proposed)

Everything per person in this spec (the instance, the payer, the policy hook's argument, the control API's rows) is keyed by **`requester_id`**, never by a device ID or a `grant_id`.

- **What it is:** `rq-` and a UUIDv7, minted by the connector at the first grant to a paired device. It is random. It is never derived from a key, and it never leaves B's machine (not on the wire, not on the card).
- **Mapping:** a `requester_devices` table maps each device ID to one `requester_id`, with `from` and `until` times. At most one row per `requester_id` is current.
- **What joins a device to a requester:** only a key rotation that both keys signed and B confirmed (`confirm_peer`). Nothing else: not a matching name, not the same person pairing a second device.
- **Re-pairing:**
  - The **same device key paired again** while its pairing still stands (B's `pair show` again, a new pin for the same key) keeps its `requester_id`. Holding the same private key is the identity.
  - **Unpair, then pair again**, with the same key or a new one, is a new requester: a new `requester_id` and a new instance. Unpair has already purged the old instance (§ 4.6). There is no way to reattach across an unpairing, on purpose.
  - A **new device** of the same person is a new requester until Phase 3. B grants it separately and it gets its own instance.
- **Grants:** at most one live grant per `requester_id` and shared agent (the MVP rule "one live grant per (provider, requester) pair", restated). The instance record points to the current grant; the grant points to the current device.

### 2.3 Instances: names, bindings and where state lives (Proposed)

**Nothing of an instance is inherited from the shared agent or another instance.** Its runtime names, binding, tokens, workspace and sessions are its own, minted at creation:

| | OpenClaw | Hermes |
| --- | --- | --- |
| Instance ID | `rh-req-<12 lowercase hex>`, random | the same |
| Runtime agent | `agents.entries.<instance id>` | the home's gateway; the home is the agent |
| Peer name | `<instance id>` (as a slot's peer is named like the slot) | `<instance id>` in `A2A_PEER_TOKENS` |
| Binding | exactly one: `{agentId: <instance id>, match: {channel: "a2a", accountId: "*", peer: {kind: "direct", id: <instance id>}}}`, the `slot_binding` shape the lockdown checks | none: one gateway per instance |
| Session key | `agent:<instance id>:a2a:default:direct:<instance id>:<runtime context>` | the gateway's own, per runtime context |
| Workspace or home | `<root>/batonly-shared/<instance id>/` (the lockdown's rule that an entry's workspace is `batonly-shared/<entry id>` holds unchanged; the shared agent's own entry keeps `batonly-shared/<agent id>`, which a flip to `shared` builds again, § 6.1) | `<data>/connector/batonly-shared/instances/hermes/<instance id>/`, a full `HERMES_HOME` with `HOME` and `TMPDIR` inside it |
| Runtime-owned state | OpenClaw's per-agent state under its state dir, `agents/<instance id>/` (verified on 2026.11.3: `agent/openclaw-agent.sqlite` and `sessions/`), and memory-core's per-workspace namespace | `state.db`, `a2a_conversations/`, `gateway.log`, `gateway.pid`, the spawn record, all inside the home |

Rules:
- **Instance IDs are never reused.** A purged instance's ID, workspace path and peer name are never minted again. So runtime state the connector can't delete (memory-core's per-workspace namespace, § 1 item 3) is never read by a later instance. The one path used again is the shared agent's own (`batonly-shared/<agent id>`), when a flip to `shared` builds it fresh (§ 6.1); no instance ever uses it.
- **IDs say nothing about the requester.** They are not derived from a device ID, `requester_id` or grant, so they survive rotation and link no one to anything outside B's machine.
- **Reserved names.** The connector reserves `rh-req-*` as it reserves `rh-slot-*`, and `rh-none` (§ 3.1). It refuses to start next to a B-owned OpenClaw agent, peer or binding with such a name, and refuses them as a shared-agent ID. `templates`, `instances` and `orphans` are reserved as shared-agent IDs.
- **No copy of the shared entry.** An instance entry is written whole from the template shape (§ 3.1), never by copying `agents.entries.<shared agent>`. Fields B or a runtime version added to the shared entry (`identity`, `heartbeat`, `subagents`, a `model`) are not carried over. Every field an instance needs is set explicitly, so nothing falls through to B's `agents.defaults` either; where a default still applies, the Phase 1 lockdown checks it as today.
- **No copy of the shared home.** A Hermes instance home is built fresh by the connector: `config.yaml` from the lockdown template, `.env` with the instance's own tokens, `SOUL.md` from the approved skills. It never copies `state.db`, `a2a_conversations/`, `.env`, `auth.json`, `gateway.pid` or a spawn record from another home. After that the connector changes only one thing in a copy's home, at each start: the Mode 1 proxy's loopback address in `config.yaml` (`model.base_url`) and in the model record beside the home, when the proxy came up on another port (B4c; [connector.md](../dev/connector.md)). Nothing else in the home is rewritten.
- **Runtime contexts are keyed by `(instance_id, context_id)`,** not by `grant_id`. A's `context_id` maps to a runtime context minted in that instance. A new `grant_id` (a reattach of a kept copy, a rotation's re-issue, and later B's own key rotation, #279) changes nothing for a conversation: it continues in the same copy. A context row outlives a purge as a tombstone, so the connector can tell A that a conversation starts over (§ 6.1). The tombstone row keeps the instance ID and A's `context_id` only as a keyed hash (`hmac1:<keyid>:<hex>`: HMAC-SHA-256, domain-separated, under a per-install 32-byte key kept in its own file, `tombstone.key`, beside the store; `<keyid>` is the first 8 hex digits of a hash of the key; enough to say a conversation starts over), and no runtime context or conversation content. The key is in the same folder as the store, so it protects the tombstone rows of a copy of the store taken alone (a single-file backup or support bundle), not a copy of the whole connector folder, and the store still holds A's plain `context_id` elsewhere: task records keep it until task retention, and the write-ahead log until it is truncated. The first use of a context by a requester who has any tombstone the current key cannot check (another key's, an older unkeyed `sha256:` row, or a key file made anew after it was lost) is answered as "the conversation starts over", so a lost or replaced key never silently drops that signal; deleting the file is the key's rotation, and `connector relay erase` deletes it. An unpair or a declined rotation deletes the requester's rows instead (12c PR 6a). The connector bounds A's `context_id` to 256 bytes at admission for a `per_requester` agent (`input_too_large`).
- **The wire `agent_id` stays the shared agent's.** The adapter maps (grant, `agent_id`) to the instance through the record. A runtime ID never appears on the wire.

**The instance record** lives in the connector's task store (`tasks.sqlite`). It is written before any runtime change, so a crash always leaves something the sweep can find (§ 4.9):

| Field | Meaning |
| --- | --- |
| `instance_id` | `rh-req-…` |
| `agent_id` | The shared agent |
| `requester_id` | § 2.2 |
| `grant_id` | The current grant. It changes at a rotation's re-issue and at a re-grant after a revoke |
| `payer` | `provider` (Mode 1) or `requester` (Mode 2), from the grant (§ 5.1; Mode 3 never runs in the copy) |
| `state` | § 4 |
| `generation` | Bumped on every state change; guards against races (§ 4.2) |
| `skills` | The approved skills this instance carries: name and SHA-256 each, and their combined hash (§ 2.4) |
| `keep_until` | The copy's own retention deadline. Set only by its own end: in `retained`, and on a `failed` copy once its grant ends (§ 4.4). Never moved later once set. A key rotation never writes it |
| (requester) `rotation_until` | On the requester, not the copy: when a pending key rotation runs out (§ 4.7). A copy goes at the earlier of the two: its own date purges it alone, the rotation's declines the requester |
| `runtime` | OpenClaw: entry ID, peer name. Hermes: home path, current port, spawn record |
| `created_at`, `last_task_at`, `bytes_on_disk` | For B's views and the guards |

### 2.4 The template and the skills an instance carries

- **Source of truth: #427.** The approved skills live where #427 puts them (`<connector dir>/shared-skills/<agent>/<skill>/SKILL.md`), approved with `batonly connector skills approve`, pinned by name and SHA-256, and withdrawn when a file changes. This spec adds no second approval for Modes 1 and 2.
- **What an instance carries:**
  - **OpenClaw:** the approved `SKILL.md` files, hash-checked, in its own workspace's `skills/` (anything else there removed, and `<workspace>/.agents` too, as #427 does); an exact `skills: [<names>]` list on its entry; `skills_read` as the only skill tool; `memory.search.enabled: false` (#428).
  - **Hermes:** a `SOUL.md` written exactly as #427 writes the shared home's (header, a one-line identity, each skill's name, description and body). The `skills` toolset stays off.
  - **Both:** the #424 refusal instruction, once #424 lands, in every instance's copy.
- **Per-grant skill set (decided; ships with #425).** An instance carries only the approved skills its requester's grant itself names as `auto` or `ask`: a skill the grant marks `never`, and any unlisted skill (whatever `default_skill_policy` is, `never` or `ask`), is left out of that instance. A skill switched on after the grant was issued is not carried by that grant's copy, while a new grant at admission names every switched-on card `auto` and its copy carries it. This fixes #427's caveat that "chat skills are shared with everyone the agent serves" and that `never` only refuses tasks naming the skill. With instances, `never` means the model never sees it. `plain_chat` (#444) doesn't change the set: a plain question reaches the same instance with the same skills.
- **Admission: the strictest of the task's policy and the copy's loaded skills** (#427, #444; [grant.md § Plain chat](grant.md#plain-chat), [task-lifecycle.md § Admission](task-lifecycle.md#admission) rule 3, unchanged). The skills an instance carries are the skills "the runtime loads" for that requester. So every Mode 1 and 2 task, plain chat included, is admitted at the strictest of the task's own policy and the policy of every skill the requester's copy carries. A carried skill on `ask` makes every such task wait for B, and A's answers on an open task too, whatever skill the task names or none. A skill the grant makes `never` isn't carried, so it never reaches the model and doesn't refuse the requester's other tasks (on a `shared` agent, where every loaded skill counts, it refuses them with `skill_denied`). The set counted is the one the copy has when the task runs: the grant's current per-grant set, since a task starts only once the copy matches it (below). To keep a skill's text from a person without holding their tasks for approval, B sets it to `never` for them. The approval view and the per-friend setting say so.
- **A newly approved skill never widens an existing grant or its copy** (owner, #444 and #44; [grant.md § Plain chat](grant.md#plain-chat)). No grant revision is issued: a skill a grant leaves out keeps its `default_skill_policy`, a skill it lists keeps its policy, and on a per-requester agent an old grant's copy carries only the skills the grant itself names `auto` or `ask`. A skill switched on later is therefore not carried by an old grant's copy and not on its card; its old cards and plain questions keep working, and naming that later skill in Mode 1 or 2 is refused (the task's own policy first: `skill_denied` when the grant leaves it with default `never`; otherwise `skill_unknown` because the copy has no text for it), never `ask` waiting or admitted. A new grant at admission names every switched-on card `auto`, and its new copy carries the new skill. An explicit `ask` the grant names is carried and holds every Mode 1 and 2 task of that requester for B (strictest-of, above) until B re-issues naming `--skill ID=auto`.
- **Shared agents hold a skill back instead of denying friends** (#44). One workspace (OpenClaw) or `SOUL.md` (Hermes) serves every friend of a shared agent, so a skill any active, unexpired Mode 1/2 grant on the agent leaves out (its own policy `never`, or an unlisted skill whose `default_skill_policy` is `never` or `ask`) is not loaded into the runtime at all. The friend's cards and plain questions keep working; the skill loads at a quiet connector restart once no live grant holds it. An explicit `ask` the grant names is not held back: the skill loads and that friend's cards wait for B as today. The owner is asked no question and shown no warning. A shared agent with `[sharing] multiple_requesters = true` (hand-edited) is out of scope for this hold and keeps its earlier behaviour ([connector.md](../dev/connector.md#switching-skills-on-phase-2d-c19)).
- **When the set changes:**
  - At **connector start**, which is when #427 applies approvals and withdrawals: every instance is synced to the current approved set before anything is served. Nothing runs at that point, so no idle point is needed.
  - At a **new grant revision** that changes the per-grant set: at the **next connector start**, where the connector re-derives every instance's carried set (`resync_skills`, § 4.9); the only other re-derivation is B's `instance retry` of a `failed` copy (§ 4.8), for that copy alone. It does not change an instance at an idle point, and no task waits for it: `waiting_on: "skill_update"` (§ 6.1) is a reserved value that nothing produces today. Until the start (apart from that retry) an instance carries the set it had, for a narrowing (a skill now refused, or withdrawn) and for a widening alike.
  - If #387 later approves skills without a restart, the connector would need an idle-point sync (no open task) and a wait for the first task; neither is built.
- **Checked before every turn.** The instance's skill files are compared with the record's `skills` hashes (as Mode 3's `AttemptHome::check_before_turn` does, #378). A mismatch fails the task `FAILED` with `runtime_unavailable` (resubmittable), moves the instance to `failed` with `skills_changed_outside {files[]}`, and emits `instance.skills_tampered` (§ 9): the runtime can't write those files, so something else did. **OpenClaw:** the copy's workspace `skills/` must hold exactly the record's approved skills (names, SHA-256, no link, no `.agents`: the comparison the install uses), checked before a task's turn, at each poll and before each result, and when the adapter checks readiness. A change fails that copy and its task only; the other copies and the runtime keep serving. `files[]` names only approved skills (`skills/<name>/SKILL.md`) or `skills` / `.agents`, never a name or content read from the disk. At a start, a copy's `skills/` that differs from the record is rewritten (the healing) and logged by copy ID only.
- **Mode 3** keeps its own template and approval (mode3.md § 7.1). Mode 3 attempts don't use instances: they run in a fresh slot or per-attempt home per attempt, as today. The two templates stay separate for now; one template with two consents comes later.
- **Persona files** (`AGENTS.md`, `SOUL.md` written by B, `IDENTITY.md`) aren't part of #427. Adding B-written persona files to the template is a later, separate approval, not part of launch.

### 2.5 Memory in an instance

- **Off at launch, by #428's switches.** Dreaming and the `session-memory` hook are off gateway-wide, so they cover every instance entry with no new setting. Each instance entry carries `memory.search.enabled: false`. Hermes memory switches stay off, and `memories/` stays excluded.
- **Purged at start, per instance.** The #428 start purge and the readiness refusal run over every instance workspace, not only the shared one.
- **What an instance keeps** is its own conversations: OpenClaw sessions and Hermes `state.db` / `a2a_conversations/`. That's the "persistent copy": A's follow-ups in a context continue.
- **Turning memory on** later is a per-agent opt-in that only instances make safe. It is out of scope; learning across requesters stays off for good.

## 3. Routing

### 3.1 OpenClaw (built in 12c PR 4; verified on OpenClaw 2026.11.3)

One `openclaw config patch` per instance change (the connector sends no `baseHash` itself; it reads the config, builds the patch, writes it under its config lock, and reads it back and checks it, undoing a write that fails the check) writes (code: `runtime/openclaw/instances.rs`, not wired until PR 6):
- `agents.entries.<instance id>`: the Phase 1 shared-entry shape with #427's `skills` list and #428's `memory.search.enabled: false`, the instance's workspace, and its own proxy `model` with no fallbacks, for both payers (§ 5.3, § 5.4): never B's default model;
- `channels.a2a.peers.<instance id>`: `{token}` only, as today;
- the instance's one exact binding (§ 2.3);
- a **dead-end catch-all**: the channel-wide `a2a` binding that today routes every Batonly peer to the shared agent routes instead to `rh-none`. `rh-none` has the idle-slot entry: everything denied, and a model on the connector-owned provider that can't connect. A peer without its exact binding (a bug, a half-applied patch) reaches no instance and never falls back to B's default agent;
- `exposeAgents`: `[rh-none]` plus the Mode 3 slots. Routing doesn't use it, and listing instances would put the requester count on the loopback card.

The create writes the entry, binding and provider (and the dead end, once); the peer is written by the separate token step (`add_token`), so a create alone hot-reloads (below).

**What the contract run showed (OpenClaw 2026.11.3, 24 Nov 2026; `tests/contract_openclaw_instances.rs`):**
- Two copies with exact peer bindings: each peer's turns ran only in its own copy, under the session key `agent:<id>:a2a:default:direct:<id>:<context>`, and nothing of one copy's context appeared in the other's sessions. OpenClaw tries an exact `match.peer` binding before the account and channel-wide ones (`resolveAgentRoute`).
- A peer with a token but no binding (a half-applied patch, simulated) landed in `rh-none`: its turn failed, its session was `rh-none`'s, and no model was called; nothing reached the shared agent or B's own agent.
- A write of `agents.entries`, `bindings` and `models.providers` together (a create), and a provider-only write, did not drop a running turn; a `channels.a2a.peers` write did (the channel restarts). The gateway process kept its pid for the first two in every run; after the peer write it kept it in two runs of three and restarted in one, so a peer change can cost a whole gateway restart, not only the channel's.
- A copy's session (`tools.effective`) is left exactly `skills_read` when it carries skills (no catalog controls listed: no deferred tool is left); the connector checks every copy's session before its first result (`check_session`: nothing beyond the reviewed allowlist, and the copy's own provider).
- Per copy, `skills.status` showed exactly the copy's per-grant set, `skills_read` returned a carried skill's text and nothing for a skill the copy doesn't carry, and `memory.search.enabled` stayed `false`.
- OpenClaw's per-agent state is `<state dir>/agents/<id>/`: `agent/openclaw-agent.sqlite` (with `-wal`, `-shm`), which holds turn content and the provider cooldown state, and `sessions/`, where `sessions.delete` leaves the transcript archived as `<session>.jsonl.deleted.<time>.<hash>.zst`. So OpenClaw does leave a per-agent directory with the requester's content after the session purge, and the purge deletes it (§ 4.8).
- A peer's A2A requests are limited to 30 a minute per peer (OpenClaw's `rateLimitPerMinute` default), polls included.

The lockdown changes as `check_slots` did for slots. It checks each instance's entry, binding and peer exactly, strips them, and runs the Phase 1 checks on the rest:
- no other binding may name an instance, an instance's peer, or `rh-none`;
- every `rh-req-*` peer has exactly its own binding, and every instance entry has exactly one;
- `check_proxy_refs` lets each instance name only its own proxy provider (§ 5.3);
- `check_heartbeat_before_write` runs for every write, because adding entries changes the roster.

**A live mismatch of one copy (12c 6a2 B3a).** When the live check fails, the adapter asks which copies the failure is about. A failure is one copy's when it is only that copy's own parts (entry, provider, binding, peer) that differ from what the connector wrote, and putting just those back makes the whole check pass; then that copy alone is suspended (profile disabled, no task token may be added, peer removed, its parts written back in one checked patch) and queued for the manager, whose next tick fails it (`runtime_verify_failed`, `detail_code = config_mismatch`, field names only) with `instance retry` as the way back. The others keep serving. Anything else (the dead end, the channel-wide bindings, `exposeAgents`, a stray peer or name) stops all serving and suspends no copy. A binding that ties a copy to anything else (the shared agent, an agent of B's, a slot, another copy) is not one copy's drift, whichever side names the copy: it stops all serving (only the copy's own binding missing or repeated is that copy's alone). The gateway's config is read again under the config lock inside the suspend, so a write of another copy that ran in between is never taken for this copy's mismatch. Every copy marked is queued whatever the repair write did; a copy already suspended whose file parts already are the template's is not written again (a peer change restarts the channel for every copy's running turn, spec § 3.3, so suspending one copy costs the others' running turns a restart, and a repeated identical write would cost it again). The cost of not writing again: while the gateway's view of a suspended copy stays different from a file that is already right, the adapter refuses all serving; the way out is `instance retry` on that copy (its create writes the parts again) or a gateway restart (it reads its file again), and the log line says so. The queue is a set that stays until the manager has recorded the copy (a store error, or a copy that is held or draining at that moment, does not drop it) and is dropped when the runtime no longer holds the copy as failed (B retried it). **The manager learns of a suspend at its next tick** (up to one minute: `TICK_EVERY`); until then the store says `ready` while the runtime has the copy without a peer and with its profile disabled, so the copy's task path reads the runtime's own flag before a submit and before every result (never the store alone), and a copy the runtime does not hold is not served. A mismatch found by the file check (not the live check) is still all-or-nothing. `exposeAgents` has one owner: the dead end plus the Mode 3 slots the connector is set up with now, so turning Mode 3 on or off beside copies converges; the copies and the adapter must be built with the same slots (the adapter refuses to start otherwise) and share one heartbeat era (set by the adapter).

**A copy's turns (12c 6a2 B3b).** A task of a copy is sent as the copy's own peer with its own task token (read from OpenClaw's config) to the copy's own agent, in `agent:<id>:a2a:default:direct:<id>:<context>`; a handle whose session key is not that copy's is `NotFound`, a submission naming another agent, another copy's context or Mode 3 is `Unsupported`. Before a submit and before **every** result the copy's task path reads the runtime's own flag (`OpenClawInstances::may_serve`: the last whole sync good, the copy held, not suspended or failed; an ID the runtime does not hold is never servable). A result (`COMPLETED`, `INPUT_REQUIRED`, or any status carrying a message or artifacts) is then held, the task reporting `working`, until `check_session` says yes for its session: read again for each result, never cached per copy or session (a second result of the same session is checked again). "Not yet" is held for at most 60 s counted from the first held read of that result, and never past the task's own life (the task's live check is kept from its submit; the hold is dropped when the task ends or is cancelled); past it, and on any mismatch or a check that cannot run, the turn is stopped and the task fails (`runtime_unavailable`) without the result. A file turn's end and a followed turn (after a restart) go through the same gate, asked when the end is read, not at every poll. A copy the runtime may not serve fails its turn at its next poll: the turn is stopped at once and the task ends saying whether it may still run. (Whether a real gateway's session names its provider within the 60 s of a long turn's end is for a real-gateway run, 6a2 R844-06.) The remaining wall-clock half of "min(60 s, remaining wall clock)" is the orchestrator's: it ends a task at its wall clock and cancels it, which drops the hold. The copy's proxy profile is switched on by the router when the copy's turn starts and off when its last open task ends (and never for a copy the runtime may not serve): nobody else turns it on.

**`exposeAgents` names slots before their entries exist.** With copies and Mode 3 slots, the copies' sync writes `exposeAgents` (the dead end plus the slots) in its one patch, before the adapter's template write has made the slots' entries. What can be checked offline is that the sync converges and that the adapter's checks accept the result (the fake gateway takes the patch, `tests/openclaw_slots.rs`). Whether a real gateway's `config patch` takes an `exposeAgents` that names agents with no entry yet, and what its card lists meanwhile, cannot be seen without one: the contract run records it (`tests/contract_openclaw_instances.rs`, the stage "exposeAgents names a slot before its entry exists"; a finding, not a gate: the write is put back either way). If a gateway refuses it, the sync's patch must write the slot entries too, or leave the slots out of `exposeAgents` until the adapter has written them.

The adapter's "exactly one OpenClaw agent" check becomes "the instance the record names for this grant". `session_key` and `parse_session_key` take the instance ID.

### 3.2 Hermes: one gateway per requester

- **One home, one gateway, one requester.** Each instance has its own home (§ 2.3) and, while running, its own `hermes gateway run` under its own `GatewaySupervisor`: its own process group, its own spawn record in its home, a cleared environment, `HOME` and `TMPDIR` inside the home. The Hermes install and venv are shared; nothing else is.
- **`.env`:** exactly the connector's keys, in the shape the lockdown checks today:
  - `A2A_HOST=127.0.0.1` and the instance's current `A2A_PORT`;
  - `A2A_PEER_TOKENS` with exactly two tokens, both minted for this instance: the connector's control token (probes, readiness) and the requester's task token under the peer name `<instance id>`;
  - the turn and drain timeouts;
  - no model key: in both modes the model endpoint is the connector's proxy (§ 5.3, § 5.4).
- **Ports.** A port is held only while the gateway runs. The connector picks a free loopback port at each start (`free_loopback_port`, as Mode 3 does), writes it to `.env`, and records it. Readiness probes with the instance's own control token, so a port that another process took in the meantime fails readiness instead of reaching the wrong gateway. The start then retries with a new port, up to 3 times. The configured `[runtime] port` stays the legacy shared home's.
- **Lazy start, idle stop.** The home is created at grant time. The gateway starts at the instance's first task (and its first task after a stop), and stops after `hermes_idle_stop_s` with no open task. The first task waits in `SUBMITTED` while it starts (12 to 55 s to ready on Hermes `b5f15a6d`, its probe turn included, § 7.1), with `waiting_on: "runtime_starting"`.
- **A cold start is the connector's to retry.** A failed start (after the port retries), or a first turn answered empty during warm-up, is retried inside the connector while the task waits. It doesn't end the task `runtime_not_ready` and leave the retry to resubmission, because a grant's `auto_resubmit_max` defaults to 0 and A would be asked. Only when the starts keep failing (`gateway_start_failed`, § 4.1) does the task fail `runtime_unavailable` (resubmittable).
- **Process limits.** The number of running instance gateways is capped by `hermes_max_running`, and starts need `hermes_min_free_memory_mb` of available memory (§ 7.2). Mode 3's per-attempt gateways are not counted: they have their own `[mode3] max_concurrent`.
- **Restarts touch one requester.** A token change, a payer change or a skill-set change restarts only that instance's gateway, at its idle point.
- **Hermes refills `skills/` with its 44 bundled skills at every gateway start** (#427). They stay unusable with the `skills` toolset off, but cost disk per home; the lockdown already ignores them.
- **The adapter becomes a pool:** `ManagedHermes` per instance, one supervisor each, and the readiness and warm-up rules per instance.
- **Every Hermes friend gets their own copy.** The connector refuses a self-run gateway (`manage_gateway = false`) for this release (#438), so there is no Hermes exception to per-requester copies.

### 3.3 Restarts, counted

| Event | OpenClaw today | OpenClaw with instances | Hermes today | Hermes with instances |
| --- | --- | --- | --- | --- |
| First grant to a requester | 1 channel restart (peer added); drops every running A2A task | 1 (entry, binding and provider in one patch, which hot-reloads; then the peer in its own patch, which restarts the channel) | 1 gateway restart; every requester's turns drained and stopped | 0; the gateway starts at the first task, affecting no one else |
| Re-grant, renew, payer change | 0 | 0 (payer change: entry and provider only, which hot-reloads; verified on 2026.11.3: a `models.providers` change doesn't restart the channel) | 0 (payer change needs a restart) | 0 others; the payer change restarts that instance's gateway at its idle point |
| Revoke, expiry, rotation start | 1 (peer removed); expiry: 0 | 1 (instance peer removed, § 4.4); expiry: 0 (the peer is removed with the next peer change or the purge, § 4.4) | 1 (token removed) | 0 others; that instance's gateway stopped |
| Rotation confirmed | 1 (new peer added) | 1 (a fresh token for the same peer name, § 4.7) | 1 | 0 others |
| Skill set change | 0 | 0 (workspace files and the entry's `skills` list; verified on 2026.11.3: `agents.entries` hot-reloads) | 1 | that instance only, at its idle point |
| Purge | n/a | 0 or 1 (entry, binding and provider removal hot-reload, verified on 2026.11.3; the peer's removal restarts the channel, so a copy whose peer is already gone, a revoked or retained one, costs 0, and one whose peer is still there, an expired one, costs 1) | n/a | 0 |

OpenClaw's restart count is unchanged. Each OpenClaw restart still drops every running OpenClaw task, Mode 3 included (mode3.md § 7.2). Submitting through the operator RPC instead of the A2A channel would fix that, and is out of scope. Hermes goes from "every grant change interrupts everyone" to "only the affected requester".

## 4. Lifecycle

```
            grant issued                               ready ◀───────────────────┐
 (none) ─────────────────▶ creating ─────────────────▶   │                       │ re-grant / renew
                              │ fails                    │ grant ends            │ (within retention)
                              ▼                          ▼                       │
                           failed                    suspended ── rotation ──▶ held ──┐ confirmed
                     (B: retry or purge)          (tasks drain,   started            │ (§ 4.7)
                                                   token removed)                    │
                                                         │ drained                   │ declined / unpaired /
                                                         ▼                           │ hold expires
                                                     retained                        │ (§ 4.7: purge)
                                                         │ keep_until passes /       │
                                                         │ B purges / unpair         │
                                                         ▼                           │
                                                     purging ◀───────────────────────┘
                                                         │
                                                         ▼
                                                      purged (record kept as a tombstone)
```

### 4.1 States

| State | Serves tasks | Runtime token present | Meaning |
| --- | --- | --- | --- |
| `creating` | no (tasks wait in `SUBMITTED`) | being written | Record written, runtime change in progress |
| `ready` | yes | yes | Normal |
| `suspended` | no new tasks; running ones end | no (OpenClaw after an expiry: until the next peer change, § 4.4) | The grant ended (revoke, expiry, rotation start, unpair); tasks draining |
| `held` | no | no | A key rotation is waiting for B's re-check (§ 4.7) |
| `retained` | no | no | Kept for a renewal until `keep_until`; B can export |
| `purging` | no | no | Purge in progress |
| `purged` | no | no | Tombstone: `instance_id`, `requester_id`, the agent, the last grant and payer, the conversation epoch, the end reason and the times. No skills, runtime data or content. For the audit log; never reused |
| `failed` | no (tasks `FAILED`, `runtime_unavailable`, resubmittable) | maybe | Create, sync or start failed; B retries or purges. `failed.code` is one of the codes below |

**Failure codes** (`failed {code, params}`; also the `code` of `create_failed`, § 9):

| Code | Params | Meaning |
| --- | --- | --- |
| `disk_low` | `free_mb`, `min_free_mb` | Not enough free disk to create or sync |
| `instance_full` | `bytes`, `limit_bytes` | The instance reached `max_instance_mb` |
| `runtime_write_failed` | `detail_code` | The runtime config or home couldn't be written |
| `runtime_verify_failed` | `fields[]` | The read-back didn't match what was written |
| `skill_copy_failed` | `skill` | An approved skill couldn't be copied or hash-checked |
| `skills_changed_outside` | `files[]` | The instance's skill files changed after the copy (§ 2.4) |
| `gateway_start_failed` | `attempts`, `detail_code` | A Hermes gateway didn't become ready, ports retried included |

**Why a copy isn't serving** (`ended {reason, at}`, on every instance that isn't `ready`, `creating` or `failed`): `reason` is `revoked`, `expired`, `rotation_pending`, `rotation_declined`, `unpaired`, `reset` or `isolation_shared` (§ 6.1), and `at` is when it happened. With `keep_until` that's what "Access ended on <date>. Their copy is kept until <date>." needs. `rotation_declined` and `unpaired` are seen only while the copy is `suspended` or `purging` (both purge, § 4.6, § 4.7), and on the tombstone.

**One edge not in the diagram:** `held` → `retained`. A confirm with no grant to re-issue (§ 4.7) keeps the copy as after an expiry. It does not revive it.

### 4.2 Ordering and races (Proposed)

The connector serializes everything that can race an instance's creation or teardown:
- **Lifecycle transitions run under `grant_ops`.** That's the connector-wide mutex that already serializes `publish_grant`, revocation, `rotate_peer`'s revoke and `confirm_peer`. So a rotation, a revoke, an unpair, a re-grant and a create for the same requester can never interleave: each sees the state the previous one left.
- **Task-path operations** (gateway start and idle stop, a skill sync or payer switch at an idle point, the retention sweep) take the **instance's own lock**, then re-read the record and compare `generation`. If a lifecycle transition happened since they decided to act, they stop and do nothing.
- **Purge takes both,** `grant_ops` first, then the instance lock. It re-checks the state after taking them: `retained` or `failed`; `held` only once the requester's rotation window has passed (the hold expired, § 4.7 step 5; a decline), once the copy's own `keep_until` has passed (that copy alone), or with B's `--force` (§ 4.8); `suspended` only for an unpair or a declined rotation, once its tasks have ended (§ 4.6, § 4.7 step 4), or with `--force` for a copy still draining for a rotation, with no open task (B's single-copy exit, § 4.8).
- **Lock order** is always `grant_ops` → instance lock → the runtime config lock (OpenClaw's `config_lock`, a Hermes home's write). Nothing takes them in another order, so there's no deadlock.
- **Write-ahead.** Every transition writes the record first (target state and `generation + 1`), then changes the runtime, then marks it done. A crash in between leaves a record the sweep finishes (§ 4.9).
- **Runtime writes are idempotent and keyed by instance ID.** Re-running a half-done create or purge converges.

What this gives for the races the review raised:

| Race | Outcome |
| --- | --- |
| A rotation arrives while the first grant's instance is `creating` | `rotate_peer` waits on `grant_ops`. The create finishes (`ready`) or fails (`failed`). Then the rotation's revoke moves it to `suspended` → `held` |
| A rotation arrives while a revoke is draining | It waits. The instance is already `suspended`, and the rotation marks it `held` instead of `retained` |
| B confirms a rotation while a purge runs | The confirm waits on `grant_ops`. The purge finishes. A held instance is purged only after its hold expired or when B purges it with `--force`, so this happens only then. An expired hold and a `--force` purge both decline the rotation (§ 4.8, § 4.7 steps 4 and 5): every copy of the requester is purged and its devices stop mapping to it in one commit, so a late confirm is refused, nothing is re-pointed, and both the new key and the old one pair as new requesters. A confirm while a copy is still draining for the rotation waits (it is refused until the copy is held) |
| A purge races a new grant to the same requester | Both take `grant_ops`. A grant that comes first reattaches the retained instance, and the purge then finds `ready` and stops. A purge that comes first finishes, and the grant creates a fresh instance |
| B's Mode 1 key changes while an instance is created (§ 5.5) | No race: the key lives only in the proxy (§ 5.4), and an instance holds only its profile token |
| A gateway start races a suspend | The start holds the instance lock and checks `generation` after the start. If a suspend happened, it stops the gateway it started |
| B's own device-key rotation | **Built in Phase 2** (#279, owner 2026-12-01; [provider-key-rotation.md](provider-key-rotation.md); `batonly identity rotate` on B's computer, [connector.md](../dev/connector.md)). The connector replaces its own device key: it re-issues each requester's grant with a new `grant_id` and leaves `requester_id`, instances and their runtime contexts (keyed by instance, § 2.3) unchanged, so conversations continue. Not yet built (PR 4b of #279): the doctor rows, the new-ID probe and the 7-day notice for a requester that has not applied the change. After a suspected compromise that cannot wait for it, B can still start the connector on a fresh data dir and pair again (mvp-decisions, row on B's key rotation): every requester is new, with a new instance. The old data dir (with its Hermes homes) is B's to delete. OpenClaw `rh-req-*` entries, peers, bindings and workspaces the old store created are orphans to the new store, and the start sweep removes or quarantines them before anything is served (§ 4.9 step 4) |
| A's routine encryption-key rotation | Doesn't touch instances or grants |

### 4.3 Create: at the first grant

The instance is created in `publish_grant`, under `grant_ops`, where `provision_peer` runs today. That's before anything is stored or sent, so A never holds a grant for an instance that doesn't exist:
1. Mint or look up the `requester_id`. Write the record (`creating`).
2. Check the disk guard (§ 7.2). Below it, the grant is refused with `disk_low` (§ 7.2) and the record goes `failed`.
3. Hash-checked copy of the per-grant skill set (§ 2.4) into a fresh workspace or home.
4. The runtime change (§ 3). Hermes: the home and `.env` only; the gateway starts at the first task.
5. Read back and verify. The record goes to `ready`.

A failure fails the grant, as a `provision_peer` failure does today, and leaves the record `failed` for the sweep to clean.

**Only Modes 1 and 2 need a copy.** Mode 3 attempts never run in an instance (§ 2.4; mode3.md § 7.2), and Mode 3 is only between a person's own devices (Mode 3A, mode3.md § 14). So a grant whose agent allows only Mode 3 (`modes: [3]`) creates no instance and no record, and can't be refused `disk_low`. Its card carries the agent's `isolation` value, like every card of that agent, and neither `conversation_epoch` nor `retention`, since there's no copy (§ 6.1). The instance is created at the first revision that adds Mode 1 or 2, as above. A revision that removes both keeps the instance until the grant ends (§ 4.4): a later revision may add them back, and B can purge it by hand (`instance purge` after revoking, or `instance reset`).

**Why at grant, not at first task.** OpenClaw then needs no restart of its own: the instance rides the peer change the grant already causes. A lazy create would cause a second channel restart at the first task, dropping everyone's running tasks. For Hermes, a home is cheap, and the gateway starts lazily anyway.

### 4.4 When a grant ends: revoke and expiry (#409)

When a grant ends, the requester's copy is purged per this section and § 4.9. Everything in an instance belongs to one requester, so the purge is the whole instance.

- **Revoke** (grant.md § Revocation): at step 3 the instance moves to `suspended`:
  - its runtime token is removed (OpenClaw: the peer; Hermes: the gateway stopped and the token removed from `.env`). If the removal fails, the instance stays `suspended` with `token_pending`, and the sweep retries it until it succeeds;
  - running sessions are aborted (`sessions.abort`).

  **Order on the wire:** unchanged (grant.md § Revocation, step 4): the tasks' final events come first, then `grant.revoke`. A shows a task ended `grant_revoked` at once, and fills in "kept until <revoke time + after_revoke_days>" when the `grant.revoke` arrives (its `issued_at` is the revoke time), updating the tasks it already ended.

  Once the tasks have ended, the instance moves to `retained` with `keep_until = now + retain_after_revoke_days`. **Default 0** (decided), so a revoke purges the instance as soon as its tasks have drained.
- **A `failed` copy at a grant end** stays `failed` (B may still export it) but gets the `keep_until` a `retained` one would: the revoke time plus `retain_after_revoke_days`, `expires_at` plus `retain_after_expiry_days`, or none at an unpair, which purges it (§ 4.6). The sweep purges it then (§ 4.9 step 3).
- **Expiry:** at `expires_at`, new tasks are rejected with `grant_expired` (unchanged). Running tasks finish within their caps. Then the instance moves to `suspended` and `retained`. On Hermes the gateway is stopped and the token removed at once. On OpenClaw, removing the peer would restart the channel and drop everyone's tasks for an event B didn't act on, so the peer is removed with the next peer change or with the purge, whichever comes first (Proposed). Only the connector holds that token, and admission refuses the expired grant meanwhile. Its `keep_until` is `expires_at + retain_after_expiry_days`. **Default 30 days** (decided), matching O17's 30-day result retention, since an expiry is usually followed by a renewal.
- **Rotation start** (`peer_key_rotated`): `held`, not `retained` (§ 4.7).
- **Pause** ("Stop sharing now", `sharing_paused`) is not a grant end. Instances stay `ready`.
- **What #409 asked for:** expiry no longer reserves anything, because there's nothing exclusive to reserve (for a legacy `shared` agent, expiry frees it once no task runs and the runtime has cleaned it, or keeps it reserved until B revokes when it cannot: connector.md, one requester per shared agent). The UI says "Access ended on <date>. Their copy is kept until <date>." with Renew and Delete now.
- **A is told the retention dates** (decided), through the card's `retention` (§ 6.1): after an expiry, A's app says "<B>'s computer keeps this agent's copy of your conversations until `expires_at + after_expiry_days`". After a revoke or unpair, the copy is purged once the tasks drain (with the default 0 days), and A's app says so.
- **What `retention` covers, exactly: the copy** (the instance: its workspace or home, sessions and runtime state). **Every date means deleted on that date, or the next time B's connector runs after it** (the sweep, § 4.9): a connector that is off deletes nothing. It does not cover these, which A's app states separately: task results with O17's fixed 30 days, the others with `retention.after_expiry_days` where they give a date (§ 6.1):
  - **Task results** (each task's messages, artifacts and result blobs in the connector's task store): kept for O17's 30 days after each task ends, for A to re-fetch, except that an unpair or a declined rotation erases them (§ 4.6) (O17, [task-lifecycle.md § Results](task-lifecycle.md#results-files-and-usage); production-readiness item 25 reviews it). Then only the audit entry stays.
  - **A key check that is still pending** (§ 4.7): the copy is held until B confirms the new key, or for `after_expiry_days` at most.
  - **A switch of the agent to `shared`** (§ 6.1): the copy is kept `after_expiry_days` from the switch, for B's export.
  - **Conversations from before the copies existed:** the retired shared state (`kind: legacy`, § 6.3) is kept `after_expiry_days` from the migration.
  - **What B exported** (§ 4.8): B's own files, outside the connector's reach (R10).
  - **After a lost or restored store** (§ 4.9 step 4): an unrecorded copy is quarantined, then deleted after `after_expiry_days`.
  - **OpenClaw's memory-core namespace** for the copy's workspace, which OpenClaw offers no way to delete (§ 1 item 3): it stays in OpenClaw's state database after the purge, unreachable, since the path is never used again (§ 2.3). Checked on 2026.11.3 (24 Nov 2026): after a copy's purge, with #428's switches, no byte of the requester's content was left anywhere under OpenClaw's state directory, `state/openclaw.sqlite` included, nor under the workspaces; that database (and other agents' databases) still names the copy's ID, which is never reused. So this item covers an ID, not content.
  - **OpenClaw's own files outside its state directory** (checked on 2026.11.3, 24 Nov 2026, accepted residuals):
    - `/tmp/openclaw/session-archive-read-cache/` (OpenClaw's read cache of archived transcripts, shared by every agent of B's gateway, files named by hash) still held a copy's text after its purge. Every purge now empties it, found as OpenClaw 2026.11.3 finds it (`resolveSecureTempRoot`): in `/tmp/openclaw` when that is a real directory owned by OpenClaw's user and writable by no one else, else in `<tmpdir>/openclaw-<uid>` (the gateway's `TMPDIR`, which the connector's config passes in for B's own gateway; the connector's own otherwise). Only that directory, opened without following a link, only when it and its parent are owned by OpenClaw's user (the owner of its state directory) and writable by no one else, files and links only, removed relative to the opened directory. When neither place is there as such a directory, where OpenClaw keeps it is unknown, and the purge counts it as a residual (§ 4.8), not as clean. OpenClaw refills the cache on demand, so B's own agents lose nothing but a re-read. Windows: the connector does not find or clear it yet (an accepted residual on that platform, which no purge waits on); the connector says so in its log each time it would have emptied it (after a purge, and at a sweep after the dead end had sessions or the gateway did not answer): a removed friend's text can stay there until OpenClaw clears it (C101).
    - OpenClaw's config backups (`openclaw.json.bak*`, next to B's config) keep a purged copy's old entry, its peer token and its proxy token. They hold no requester content, and neither token works any more (the peer is removed and the proxy profile dropped). The connector doesn't delete or rewrite them: they are OpenClaw's backups of B's whole config, which B may need, and the next writes rotate them out.
- **Inside a Hermes copy**, Hermes's own records also follow HM-07's 30-day period, at gateway starts, hourly while it runs and daily while it is stopped (§ 7.1): a copy kept longer than that keeps no conversation older than 30 days.
- Both settings range from 0 to 365 in B's configuration. A accepts 0–3650 as a wider guard (§ 6.1).

### 4.5 Renew and re-grant

- **Same requester, same instance.** A new revision (renew, narrowing, a skill change, a payer change) keeps the instance. A skill-set or payer change applies at the next idle point (§ 2.4, § 5.5).
- **Re-grant while `retained`:** reattaches the retained instance. It goes back to `ready` with a fresh runtime token. The new grant has a new `grant_id`, but runtime contexts are keyed by instance (§ 2.3), so A's conversations continue where they were, and `conversation_epoch` is unchanged. `grant issue --fresh` purges it first and creates a new one, with a new epoch.
- **Re-grant after `purged`:** a new instance.

### 4.6 Unpair

An unpair, from either side (pairing.md § Unpairing), revokes and then **purges at once**, after the tasks have drained, without retention. That holds whatever the retention settings say. It covers the copy, and the requester's task results with it (#597; it replaces § 13.1 Q2's default). When the requester ends (and again when its copy is purged, and at every sweep for what was still running), the connector deletes the finished tasks **linked to that requester's own copies**: a task whose grant is a grant of one of the requester's copies, or whose runtime context is one those copies minted (live or left). Grant IDs and runtime contexts are never shared between requesters, so no device ID and no time is read: another requester that pairs the same key later (a new requester, § 2.2) is never touched, a requester that rotated to a new device and is still paired keeps its tasks from the old device, and a clock that went back changes nothing. The delete takes the messages, results, events, queued messages for A and starter units, with `secure_delete` on, and then truncates the store's write-ahead log (`PRAGMA wal_checkpoint(TRUNCATE)`), so no byte of the text stays in `tasks.sqlite`, `tasks.sqlite-wal` or `tasks.sqlite-shm`. At the unpair, in the same critical section that removes the pin (so the unpaired peer can send nothing more and no new pairing of the device has started), the connector also erases, in one transaction, the wire rows that exist at that instant for the tasks the ending erased or cancelled: the inbox rows that came from **that device** and carry one of the task's message IDs (or name the task), emptied if they were handled, and the outbox payloads kept for the task to that device (event rows carry the task's ID; a response to a SendMessage, a GetTask or a CancelTask is found by the task ID in its result, and a ListTasks page by the IDs of the `tasks` it lists; such a response row is emptied whole, so a page that also lists other tasks of the same requester goes with it: it is that requester's own answer and the requester is gone) (a requester chooses its own message IDs, so an ID means something only with the device), then the log is truncated. Nothing is noted or queued for later, so no later pass can meet another pairing's rows; a message of another pairing of the device, or of another device, that reuses a message ID is never matched. A receive commits an envelope only if the sender is still paired **under the same pairing it was opened under** (the pin's pairing time and its generation, kept with the pin in the loaded-pins map and advanced by the very call that removes, installs or replaces the pin, under the map's lock, on every path: a pairing removed, reinstalled or replaced by another one, through a forget or a reload, has another generation even if the clock gave it the same time; "another pairing" means a different device, pairing time, encryption key, safety code or side (its cryptographic identity), which advances it, while the relay (where the same peer is reached), a name, the versions and features, the verified marks, the code's version and the own-device mark do not (an envelope opened before such an edit still commits), and neither does installing the very same record again, as a reload of the same file does; a removal always advances it; compared at the commit), so an envelope that was open when the unpair came is either refused or found by the erase. A refusal drops the envelope only if the peer is gone; a peer that is still paired (another pairing of it, or a key it changed) gets the envelope again: it is not acknowledged, and the relay delivers it again to be opened and committed under what is there now. Only the audit entries stay.

What is left, and until when:

- Everything the unpair does not link to one of the requester's copies is left to the ordinary retention: a task of a Mode 3 attempt (it runs in no copy), a task of an earlier copy whose grant no copy names any more (30 days); a wire row still being handled at the unpair, a message refused before it made a task, and any row of a task that ended and was erased later (emptied about an hour after it is handled, by the housekeeping); result files (about an hour, the blob sweep).
- A task still running at the unpair (the unpair cancels it), and a stop or settlement the unpair's revocation has not finished (`cancel_pending`, `runtime_may_continue`): its row stays until it ends, and the sweep then erases it, keyed by its own link to the requester's copy, about a minute after it ends (a stop record keeps its row with the text removed until then). Its wire rows that were handled at the unpair went with the others; nothing is sent to the wire store later.
- A write-ahead log another process holds open cannot be truncated: that is logged, owed (also across a restart: the owed flag is kept in the store and holds no task or message ID), and tried again at the next sweep; the stores also truncate at every start, and every sweep that deletes expired rows (tasks after 30 days, wire rows) truncates too. What an ending queued for its forget is consumed only by that forget: it is dropped, with no wire look-up, when a replacement pin appears before the forget, and at the start of the next ending of the device; the housekeeping drops what is older than ten minutes as a backstop. Its handled wire payloads are then emptied within the hour. The same goes for an ending that failed part way (its task rows were erased but the pin is kept and the end is retried): the retry drops what the first try queued, so the handled inbox rows of those tasks are emptied by the hourly prune, not at the unpair (the outbox payloads of the peer are cleared by the forget itself, and the log truncated after it).
- A task whose record does not parse is linked by its grant only, and is erased with the rest.
- The audit log holds no task content (audit.rs).

A re-pair is a new requester and gets a new instance (§ 2.2).

**When ending the requester fails** (#425, #786), the pin is kept, so a later pairing of the same key never gets the requester back, and the end is owed until it succeeds:

- An unpairing by B's user, or by the device when a row can be written for the pin seen, keeps an unpairing row; the tick finishes it. A row written for a device's own `pair.remove` is finished as an unpairing by B's user, so B also seals a `pair.remove` to a peer that already forgot B (which ignores it); a rotation's retry runs as `peer_unpaired`. This is accepted: one recovery path.
- When no row can be written (the device was paired again while the retirement ran, its pin is gone, or the store failed), a durable `end_owed/<device>` note carries the end. The tick retries it from the device ID alone. The new pairing is not unpaired by it, and no grant is issued to the device, nor a task accepted from it, until the end is done.
- An end that keeps failing waits: 5 s, doubling to 5 minutes, kept on the row's `tries` and `next_try` (the note has the same fields), and logs once per change of state. A start tries at once. `batonly connector doctor` lists the pairs that wait.
- An erase the relay confirmed whose end failed keeps its row and the relay's ok; a later erase that fails does not cancel it, and the reply names the pairs still being finished (`pairs_pending`, `pairs_pending_names`).

The runtime contexts of a requester's copies are left at the requester's end, not at the purge: a context a copy minted stays known as that copy's, so an open task in it still counts for the copy while it drains, and a handle for it is never sent to the shared runtime.

A copy that is not `ready` (suspended, held, retained, failed) serves no task and returns no result: the copy adapter refuses a submission, status, subscription or follow for it, and still accepts a cancel or a presence check so its tasks can end. A revision of a live grant that no longer names a `per_requester` agent ends that agent's copy for the requester as a revoke does. A requester lookup that fails when a task's policy is checked refuses the task. A result stream opened while a copy was `ready` is not cut by the adapter when the copy is suspended later (only the runtime's session abort stops it): the check before each result (G2, `check_session`) is the 6a2 gate's job and must cover each result, not each call. A copy held for a rotation that the re-issue no longer names stays held on the new grant, serving nothing.

Unpairing says "forget this person". Retention only serves a renewal, which needs a pairing. And if A asked to leave, keeping A's content on B is exactly what R10 warns about.

### 4.7 Key rotation: same requester, same instance

A rotation has two phases (§ 1 item 7). The instance follows them:
1. **Rotation arrives** (`rotate_peer`, under `grant_ops`): the old key's grant is revoked (`peer_key_rotated`). The instance goes `suspended` (token removed, tasks canceled), then `held`. The hold lasts until the requester's rotation window ends (`now + retain_after_expiry_days`, stored on the requester, not as the copy's `keep_until`). Before then a held instance is never purged, by the sweep or by B's `instance purge` without `--force` (§ 4.8), unless its own earlier `keep_until` passes. Once the window has passed, the sweep purges it (step 5; § 4.9 step 3).
2. **B confirms** (`confirm_peer`, under `grant_ops`), in the same commit that writes `rotated/<grant id>` today:
   - the new device row is added under the same `requester_id`, and the old one gets `until`;
   - the instance's `grant_id` moves to the re-issued grant;
   - nothing moves for conversations: runtime contexts are keyed by instance (§ 2.3), so A's open conversations continue;
   - a **fresh runtime token** is minted under the same peer name (OpenClaw) or written to the instance's `.env` (Hermes). The peer name and binding don't change, because they never depended on the device key. The instance is `ready`.
3. **A confirm that fails part way** reverts all of this, as the `rotated/` record is reverted today. The instance stays `held`.
4. **Declined** (B removes the unconfirmed new key, `pair remove <new id>`, or either side unpairs): the hold ends and the instance is **purged at once**, as at an unpair (§ 4.6), with `ended.reason: rotation_declined` (or `unpaired`). Removing the new key leaves no pin of that requester (the old key's was deleted when the rotation arrived, § 1 item 7), so nothing could ever reattach the copy, and a later pairing is a new requester (§ 2.2).
5. **Never confirmed:** the requester's rotation window ends. That is a decline, as in step 4: every copy of the requester is purged, and its devices stop mapping to it, in one commit. A late confirm is refused. Both keys pair as new requesters.

**A rotation never loses a copy's own end.** If a copy is revoked, expires or is switched to `shared`, before the rotation arrives or while it waits, it keeps that end and its own date. A confirm doesn't revive it: it becomes an ordinary `retained` copy under that end. A re-grant may reattach a revoked or expired copy before its own date, as in § 4.5. A copy switched to `shared` is never reattached. Once its own date passes, the copy is purged and a re-grant gets a fresh copy.

**The window is the requester's.** It is stored on the requester, apart from any copy's own `keep_until`. It starts when the rotation arrives and lasts `retain_after_expiry_days`. A requester with no current device (already unpaired) starts no window. It runs whatever the copies are: held, still draining, failed, retained, or none. It counts from the rotation's arrival, not from the end of a drain. Nothing extends it. A copy's own `keep_until` (from an earlier expiry or failure) stays as it was; when it passes, only that copy is purged. While the window runs, no copy is created or reattached for the requester (`rotation_held`). A confirm waits while a copy is still draining for the rotation.

**B's own device-key change.** B's key change (#279) holds each requester's copies with the same hold, but no requester device moves, so a confirm does not apply. B's connector re-issues the grant to the same requester device under the new key and, before storing it, reattaches the requester's held copies to it (`reattach_held`): each held copy with no earlier end goes back to `ready` under the new grant with a fresh runtime token and the same conversations, and the requester's window is cleared, in one transaction. A held copy with an earlier end (revoke, expiry, switch to `shared`) is not revived: it becomes `retained` under that end, as after a confirm. The reattach refuses, and changes nothing, when the new grant is for another requester device, is not active, has expired or its state cannot be read, when no window stands or it already ended (an unconfirmed window still ends the copies as a declined rotation, § 4.7 step 5), when an unpair or a decline ended the requester, when a copy still drains for the rotation, and when every held copy has an earlier end. The grant is then refused with `rotation_held` (and the reason), the copies stay held, and the re-issue stays owed until the next try.

**A confirm with no re-issue.** If the old grant expired while the rotation waited, the confirm has no grant to re-issue. The new key joins the requester and the old one stops mapping. Held copies become `retained` with `ended.reason: expired`. The connector passes the grant that expired and its `expires_at` (never later than now). Copies of that grant end then and are kept until `expires_at + retain_after_expiry_days`, a fixed date. Other copies keep the rotation's deadline as their own date. No copy's own date moves later. Nothing is revived.

A key the requester rotated away from never gets the instance back: a grant a re-paired old key gets later is a new requester (§ 2.2), matching today's rule in `sharing.rs`.

### 4.8 B's commands for an instance

- **`batonly-connector instance list`:** per requester, the agent, state, payer, the skills carried versus approved, disk use, last task, and `keep_until`. `--json` has every field.
- **`instance export <peer> --out <dir>`:** a `0700` directory with the instance's workspace copy, its session transcripts (OpenClaw `sessions.list` and history), or its Hermes `state.db` and `a2a_conversations/`. The command warns that the export holds the requester's content (R10). It returns `{path, bytes}`, or `export_failed {detail_code}` or `out_dir_unsafe {path}`.
- **`instance retry <peer>`:** only for a `failed` copy whose grant has not ended and whose requester has no key rotation pending (refused with the copy's state otherwise). It goes through the create steps again with the skills re-derived from today's approvals (the runtime's create re-run converges, then verify, then a fresh token) and the copy is `ready` only if all of it succeeds; the copy keeps its ID, epoch and conversations. A copy is retried only when none of its tasks is still started in it (they are ended `runtime_unavailable` first, within one orchestrator tick of the failure): a result of a turn that ran across the failure is never delivered. A copy that failed `instance_full` is measured first and stays failed (`instance_full {bytes, limit_bytes}`) while it is still at or over `max_instance_mb`. The start retries, once per start, a copy that failed in an earlier run with `disk_low`, `runtime_write_failed`, `runtime_verify_failed`, `skill_copy_failed` or `gateway_start_failed`; `instance_full` and `skills_changed_outside` are B's to retry.
- **A withheld result is still paid for.** When a copy stops serving after its model session was settled (the proxy completes first), the task ends `runtime_unavailable` without the result, and A has paid for that turn, as for any stopped turn; a resubmission pays again. Nothing resubmits by itself. A mid-run failure of a copy ends its running tasks and stops their model sessions within one orchestrator tick, not at the instant of the failure; the results of that window are refused at the commit.
- **`instance reset <peer>`:** wipes the instance's state and keeps the grant. It is a purge and a create under one `grant_ops` hold, with a **new** instance ID (IDs are never reused, § 2.3). Use it when A asks B to forget their conversations. On OpenClaw it costs one channel restart (a new peer).
- **`instance purge <peer>`:** only for `retained` or `failed`. B revokes first for a live grant (`not_ended {state}`). A `held` instance needs `--force` (`rotation_held {keep_until}` without it, where `keep_until` is the earlier of its own date and the requester's rotation window), which also declines the pending rotation: every copy of the requester is purged and its devices stop mapping to it. **Single-copy exit:** a copy still draining for a rotation (`suspended`, `rotation_pending`), with no open task, can be purged with `--force` on its own. Only that copy goes. The rotation goes on for the requester's other copies, and B can confirm it. A learns nothing beyond what the rotation already told it: its tasks were canceled with `peer_key_rotated`, and a later grant is a new one.
- **Purge steps:**
  - **OpenClaw**, token first (so a requester that keeps sending turns can't hold the purge up): under the config lock, disable the copy's proxy profile and remove its peer token alone (one patch: a purge alone takes it, as the sweep's abandoned create needs). Then, outside the lock, `sessions.abort` and `sessions.delete` for every session `sessions.list` shows for the instance, until a fresh list is empty (a failing list, the channel restarting after the peer's removal, is tried again until the purge's deadline). Then, under the lock, OpenClaw's own `agents.delete` with `deleteFiles: false` (an `operator.admin` method; with files it would move them to the OS trash): OpenClaw drains the copy's runs, closes its databases, removes its entry and binding and purges its session store, and the entry is read back as gone. What is left of the copy (its peer, its proxy provider) goes in one patch, and the copy's proxy profile is dropped. Only then is the workspace deleted, and OpenClaw's per-agent directory `<state dir>/agents/<id>/` (retried for a bounded time; a link is removed, never followed). **Never before** (#1770): a database deleted while the gateway holds it open makes OpenClaw 2026.11.3 on Linux kill the whole gateway, B's own agents with it, and a config hot reload does not close it. A copy the config no longer names (an earlier purge took it out of the gateway) is not listed again, since a list could open its database again; `agents.delete` is still asked, because OpenClaw removes the entry before it closes the databases (a call cut short leaves it half done, and OpenClaw finishes it when asked again). Only its "not found" counts as nothing left to close; any other failure stops the purge before a file goes. The per-agent directory matters because OpenClaw 2026.11.3 leaves one, with the deleted sessions' archived transcripts and `agent/openclaw-agent.sqlite`, both holding the requester's content (§ 3.1). OpenClaw's own config backups (`openclaw.json.bak*`) keep the copy's old entry, its peer token and its proxy token. Neither token works any more (the peer is gone, the profile dropped), and B's own files are B's (R10). **The dead end too:** a turn from a peer without its binding lands in `rh-none` (§ 3.1), and its text stays in `rh-none`'s sessions and `<state dir>/agents/rh-none/`. Every purge and orphan removal, and the start sweep before serving (§ 4.9), stops and deletes every `rh-none` session until a fresh list is empty, then empties that directory but for its database files (`*.sqlite`, `*.sqlite3`, `*.db` and their `-wal`, `-shm`, `-journal`): `rh-none` stays configured, so the gateway holds them (#1770), and empties OpenClaw's archive read cache (§ 4.4). **Residual of the dead end's database (#1770, threat model RT-19):** OpenClaw 2026.11.3 keeps a deleted session's transcript as a `session_transcript_archives` row (zstd) in `rh-none`'s `openclaw-agent.sqlite` until its session disk budget passes its high-water mark, and sets no `secure_delete`, so a deleted row's text also stays in the file's free pages until SQLite reuses them; the file stays while the gateway runs. The connector records each folder that kept database files (`openclaw-kept-databases` in its folder) and deletes the whole folder by itself, the owner asked for nothing, at the first look that finds no process holding any file in it: at the copies' start before anything is served, then every 2 seconds while copies are served, and in shared mode (after the way back) at each start (C101, #1821). In practice that is when the gateway is next down: stopped, restarting, or not yet started when sharing starts. The gateway is never stopped for it, and no gateway call is made. "Nothing holds it" is SQLite's own lock: every `-shm` sidecar in the folder is locked exclusively without waiting, which a process with the database open in WAL mode refuses, and the locks stay taken until the folder is gone; on Linux, also no other process has a file of the folder open (`/proc/<pid>/fd`), unless that process denies access to its open files (a not-dumpable helper such as systemd's `(sd-pam)`): it is skipped, and only the `-shm` lock then sees a SQLite holder (see c101-kept-files.md); on Windows, each database file is opened with no sharing, which a file another process holds refuses, and SQLite there opens its files without delete sharing, so a held file can't be deleted either. A database with no `-shm` (a clean stop removes it) has no lock to take: on Linux the `/proc` look still sees a holder unless it denies access to its open files, on macOS it does not. **Residuals:** when the dead end or the cache can't be cleaned (a session that won't stop, a cache not where OpenClaw would put it), the runtime reports `residual_dead_end` or `residual_archive_cache`. That never holds the copy's own purge up: its directory is deleted, its tombstone written and any follow-up copy created as usual. The residual is the connector's, not the copy's: every sweep (the start sweep and the 10-minute sweep) retries it until it is clean, and reports what is still left in its result for B's status, with a warning saying what B can do (for the cache: tell the connector the gateway's `TMPDIR` when B's gateway runs with its own). An orphan is removed only when it is shaped exactly as the connector writes a copy (its workspace `batonly-shared/<id>` compared as a path, its peer `{token}`, its one exact binding); anything else named `rh-req-*` is B's and is left, with a warning (§ 4.9 step 5). Memory-core's per-workspace namespace in OpenClaw's state database can't be deleted (§ 1 item 3). It's left, and it's unreachable because the workspace path is never reused.
  - **Hermes:** stop the gateway's process group (only groups from the instance's own spawn record), check it's gone, then delete the home. The spawn record lies beside the home (`<instance id>.batonly-gateway.json`), out of the gateway's reach, with the leader's start time and the machine's boot (each read the same in any time zone). A live group is signalled only when it is proven the copy's: its leader still runs with that start time, or no process holds the leader's pid, the boot is this one (a group id isn't reused while the group lives), and a live member names the copy's home in its environment (`HERMES_HOME`). A group that is gone has its record cleared. A live group that isn't proven the copy's (another start time, another or no boot, no member naming the home, or a reading that failed) is never signalled and never reported gone: the purge (or the sweep's removal) fails `gateway_still_running`, the record stays, and the log names the group. So does a group of the copy's that survives the stop and the kill. B checks the group (`ps -g <group>`) and stops it by hand with `kill -KILL -- -<group>` if it is the copy's gateway, or deletes the record if it isn't; the next sweep finishes the purge.
  - The record becomes the `purged` tombstone.

### 4.9 The sweep: orphans and crashes (Proposed)

**When:** at connector start, **before serving** (no task is admitted until the start sweep has finished); every 10 minutes after that; and right after every grant end, unpair and failed transition.

**What it does, in order:**
1. **Unfinished transitions.** For each record not at rest:
   - `creating`: if the grant is still live, re-run the create (idempotent). Otherwise remove whatever the record names and mark it `failed`, then purge.
   - `purging`: finish the purge.
   - `suspended` with `token_pending`: retry the token removal.
   - `suspended` with no open task: move to `retained`, or `held` while a rotation is pending, or purge it for an unpair or a declined rotation (§ 4.6, § 4.7).
2. **Grant end the connector missed** (it was down at `expires_at`): instances of expired grants are suspended, with the retention counted from `expires_at`.
3. **Retention.** `retained`, `held` or `failed` past its own `keep_until`: purge that copy. A requester whose rotation window has passed: decline the rotation (§ 4.7 step 5).
4. **Orphans in the connector's own namespace** (from a bug or a lost store). The connector owns these names, so it acts on them:
   - an OpenClaw entry, peer or binding named `rh-req-*` that no record names: removed in one patch, after its sessions are deleted;
   - a directory under `batonly-shared/instances/` or an `rh-req-*` workspace that no record names: moved to a quarantine on the same volume, `<timestamp>/` in it (Hermes: `<data>/connector/batonly-shared/orphans/`; OpenClaw: `<workspace root>/batonly-shared-orphans/`, beside `batonly-shared/` and not in it, because OpenClaw's copy workspaces are `batonly-shared/<id>` directly, so a quarantine inside would overlap the copies' namespace root, and every OpenClaw agent the connector writes has its workspace at `batonly-shared/<its id>`, so the quarantine is never an agent's own workspace whatever the reserved IDs are; `runtime/openclaw/instances.rs` `OpenClawInstances::namespace`), created `0700` (the quarantine root and each timestamp directory), told to B (`instances.orphan_found {path, delete_after}`), and deleted after `retain_after_expiry_days`. It's never deleted at once, in case the store was restored from a backup;
   - a Hermes gateway whose spawn record lies in an instance home that has no running instance: stopped, under the supervisor's spawn-record rule (never a pid that merely looks like Hermes).
5. **Outside the namespace** (B's own agents, homes and directories): never touched.

**Timing bounds:**
- A revoked requester's runtime token is gone within the revocation itself, or within 10 minutes if that failed. An expired one's goes at once on Hermes, and on OpenClaw with the next peer change or the purge.
- With the default retentions, a revoked requester's state is gone within 10 minutes of the drain. An expired one is gone within 10 minutes of `expires_at + 30 days`.
- After a crash, everything is reconciled before the first task is served.

### 4.10 Concurrency inside an instance

`concurrent_tasks` per grant is unchanged. Mode 2 tasks are serialized **per instance** instead of per connector (O22 restated, § 5.3), so requesters no longer queue behind each other. So are Mode 1 tasks (#284, § 5.4): the per-task caps on B's key need each call charged to one task, and an instance's calls carry no task. Before instances that is one Mode 1 task at a time per connector (Hermes); with them, one per instance.

## 5. Who pays, per person (#405)

### 5.1 The rule

- **The payer is a property of the grant's copy.** The copy serves Modes 1 and 2, and its model endpoint is fixed per payer, so a grant's copy is paid by B (Mode 1) or by A (Mode 2), never both. Exception: an A-paid copy also runs starter tasks, paid with B's starter key in a session of its own; the copy's payer stays A ([starter-tasks.md § 4.4](starter-tasks.md#44-the-session)). An instance-capable connector refuses a newly issued grant that allows both Modes 1 and 2 (`[1, 2]`, `[1, 2, 3]`) with `mixed_payer`.
- **Mode 3 is outside the copy (proposed 23 Nov; decided by the owner 24 Nov 2026, § 13.1 Q1; mvp-decisions).** A Mode 3 attempt never runs in the copy (§ 2.4), is paid with A's own per-task key (mode3.md § 6), and runs only between one person's own devices (Mode 3A, mode3.md § 14). So Mode 3 may sit next to either payer: `[1, 3]` is allowed (B's model for Mode 1 tasks, A's key for Mode 3 attempts, both of them one person's), and so is `[2, 3]`. `--payer` (below) names who pays for the copy; a grant whose agents allow only Mode 3 takes no `--payer` and creates no copy (§ 4.3).
- **No new grant field.** The payer follows from `agents[].modes`, which the grant already carries and signs. A redundant `payer` field could disagree with the modes. There is no per-task choice of payer.
- **The connector offers both.** With `[mode2]` set, the connector also serves Mode 1 when B has a Mode 1 model and key in the connector's config (`[runtime.model]`, § 5.4), served through the proxy for both runtimes. `config.rs` today refuses `[runtime.model]` together with `[mode2]` for Hermes; both become allowed.
- **`grant issue` and the grant offered at pairing:** `--payer me|them`, with **no implicit default**. A grant that allows Mode 1 or 2 without a payer is refused with `payer_required`; an interactive `pair show` asks. The control API's `grant.issue` takes `payer`, required unless the grant allows only Mode 3. The grant form shows the choice per person and preselects neither.
- **Grants from before this change that allow Modes 1 and 2** (`[1, 2]`, still valid on the wire) **keep the payer their card offered.** Before this change a connector serves one payer: Mode 2 only with `[mode2]`, Mode 1 otherwise. So the card A holds offers one side. At migration (§ 6.3) the connector re-issues the grant as a single-payer revision with exactly the card's modes, and sends a new card. That is a narrowing of the grant to what A was already offered, never a widening: a Mode-2-only card never becomes a B-paid Mode 1 grant because the connector now serves Mode 1, and a Mode-1-only card never becomes A-paid. If a card offered both (not possible before this change), the payer is `provider` (Mode 1), never A-pays, and B gets a `choose_payer {requester_id, agent_id}` warning until B re-issues with `--payer`. Newly issued mixed grants are refused (`mixed_payer`).

### 5.2 Card and admission

- **Agent Card:** still one card per (agent, grant). `modes[]` stays "the intersection of the grant and what B's setup supports": the copy's one payer, plus Mode 3 where the grant allows it and the pair is own-device (mode3.md § 14).
- **`default_mode` is never an A-paid preselect.** For a grant without Mode 1, `default_mode` is necessarily Mode 2 or 3, because the schema requires it to be one of the modes. A's app MUST NOT preselect a Mode 2 or 3 `default_mode`: it asks A to choose (the never-preselect-"You pay" rule, #434). A's `AgentSummary.default_mode` still carries that Mode 2 or 3 value for such a grant; it is not `null` (the type change was cut, #650, owner 1 Dec 2026). That is safe because the app never reads it to preselect a mode (`apps/desktop/src/lib/resend.ts`, the ui-contract mode-choice rule). agent-card.md and grant.md say so in PR 8.
- **Admission:**
  - **Rule 3 (#427, #444):** unchanged by this spec. The task's own policy (`plain_chat` for a task with no skill, else the named skill's) is combined with every skill the requester's copy carries, and the strictest wins (§ 2.4). A named skill outside the copy's per-grant set is `skill_denied` (the grant makes it `never`) or `skill_unknown`, as the grant says.
  - **Rule 4:** unchanged. A Mode 1 task under a grant without Mode 1 is `mode_not_allowed`, except a starter candidate ([starter-tasks.md § 4.2](starter-tasks.md#42-admission)). A Mode 3 task between devices that aren't own-device is refused by rule 4's own-device check, with its own reason `mode3_not_own_device` (mode3.md § 14).
  - **Rules 5 and 6:** "Mode 2" becomes "Modes 2 and 3" (as mode3.md § 6 already says), evaluated per grant.
  - **New rule 4b:** the grant's instance must be `ready`. While it is `creating`, its gateway is starting or waiting for a free slot, or a payer switch or skill sync is pending (§ 5.5), the task waits in `SUBMITTED`, as during runtime warm-up, with a `waiting_on` hint (§ 6.1) so A's app can say why. An instance in `failed` gives `FAILED` with `runtime_unavailable` (resubmittable). No new task reason: the instance stays B's detail.

### 5.3 The proxy per instance (Modes 1 and 2)

Both payers' model calls go through the connector's local proxy (decided). No instance, file or runtime process holds a model key.
- **One loopback listener per payer, a session slot per instance** (decided with batonly2 on #597, 24 Nov). A Mode 1 proxy holds B's key and a Mode 2 proxy spends A's per-task keys; each keeps a map from profile token to (instance, slot), and its payer is its own configuration, never the request's. Both payers on one listener would share one upstream, one price table and the Mode 1 probe budget, and loosen Mode 2's upstream rule. Each copy has its own readiness-probe secret (12c PR 3b, from batonly2's review of #679): a profile's probe is recognised only with that profile's own secret, so a copy that learns its secret can't probe as another copy; the legacy `default` profile keeps the connector-wide secret. A probe is at most 1 MiB, also while a session runs, so one sent to B's model stays small. A token is live in one proxy at a time: the other proxy answers it `401` (unknown token). Code: `Proxy::add_profile`, `set_profile_enabled`, `remove_profile` and `start_session_for` in `crates/batonly-proxy`.
- **A profile token per instance**, minted at creation, stored with the instance, and dropped at purge. It doesn't change at a payer switch: it moves from one payer's proxy to the other's (§ 5.5), and the copy's proxy base URL changes with it.
- **A token is accepted only while its copy may spend.** The token is per copy, not per task. The proxy accepts it only while the instance is `ready` **and** has at least one open task of the token's payer: for B-paid, a Mode 1 task the connector has started and not yet ended (an `INPUT_REQUIRED` wait counts, up to the grant's `input_s`); for A-paid, a task's Mode 2 session, as today. A starter task's session ([starter-tasks.md § 4.4](starter-tasks.md#44-the-session)) spends B's starter key; which proxy holds it under the one-payer-per-proxy rule is decided by 12q's proxy slice (open, see #597), so this section does not settle it. The connector enables the token before it hands a task's turn to the runtime, and disables it when the copy's last such task ends, whether or not the runtime's stop was seen. A newly added token starts disabled. Disabling refuses the token's later calls, including any queued behind the call in flight, but doesn't cut off a call already sent upstream: at `suspended` and on every stop the connector also stops the task's session, which does. Disabling doesn't replace the M2-06 handover hold (#663: `turn_end_grace`, `runtime_may_continue`): that hold still decides when the copy's next session may start. A task's per-task session secret ends with its session, not with a disable. A disabled profile's readiness probe is answered by the proxy itself, so it doesn't prove B's model: PRs 4 and 5 must not treat it as model readiness. The Mode 1 probe budget has a shared part and a part per copy (batonly2's review of #697): a probe B's model answered vouches for it for every copy for `proven_for` (1 hour); a failing probe (any answer but a well-formed 2xx, or a timeout) backs off **only its own copy**, doubling from `retry_min` to `retry_max`, so one copy whose probes fail, deliberately or not, can't hold back the others; and the **rate cap is shared**: an upstream probe from any copy goes the shared interval after the last one from any copy, one at a time, and that interval doubles from `retry_min` (30 s) up to 5 minutes with every failure in a row from any copy, resetting on any answered probe. So while B's model is down, B's key pays for about 12 probes an hour in all, however many copies there are, and none while a probe it answered vouches. The legacy profile's backoff, the shared streak and the shared times are kept across connector starts; a copy's own backoff is kept while the proxy runs, also when its profile is removed and added again (a create re-run, an adopt, a payer switch), and starts over at a connector start, which the kept shared streak bounds. A copy's probe body is at most 64 KiB (the legacy profile's 1 MiB). Each copy's profile has its own probe secret (the full generated shape, `batonly-probe-` and 32 hex digits), so a copy can't probe as another, and the secret is taken out of everything that goes to B's model (message text and names, tool-call names and arguments, the `user` field). At `suspended` (and `held`, `retained`, `failed`) it is disabled at once; at purge it is dropped. A disabled token gets what an idle profile token gets today: the connector's readiness probe answered locally, else the ended session's cap or key reason, else `403 task_ended` (errors.md § Mode 2 proxy); `401` is only for an unknown or dropped token. Nothing goes upstream. So once a copy has no open task of that payer, a turn that outlived its task (a stop that failed, `runtime_may_continue: true`), a local process holding the token, or an OpenClaw copy whose peer is kept after an expiry (§ 4.4) draws nothing on B's key or A's. While another task of the same payer is open, such a turn can still spend, as one copy's turns share one token. **A refused call does put the copy's own provider into OpenClaw's cooldown** (contract run, OpenClaw 2026.11.3): OpenClaw reads the proxy's 403 as an auth failure of the provider's inline key and records a cooldown in that copy's `agents/<id>/agent/openclaw-agent.sqlite`. The next turns of that copy failed without a model call for about 25 to 45 seconds, then completed; other copies were unaffected, as each has its own provider. So a stray turn refused while its copy has no open task can delay that copy's next task by under a minute, and touches no one else. Decided with batonly2 (proxy follow-up with the #697 items): the proxy answers a disabled profile with a status OpenClaw doesn't hold against the key. OpenClaw 2026.11.3 records an inline provider key's cooldown only for a failure it classifies as `auth`, `auth_permanent` or `billing` (`markInlineProviderApiKeyFailure`; `classifyFailoverClassificationFromHttpStatus`: 401 and 403 are `auth`, 402 is `billing`, and 429 or another status is `billing` only when its message reads as one). So an OpenClaw copy's profile is refused with **400** instead (same body and code; `IdleRefusal::BadRequest` in `batonly-proxy`): when it may not spend (`task_ended` or the last session's cap or key reason), inside a session (a cap or key reason), and when its probe is held back (`probe_deferred`). OpenClaw counts a 400 as neither, and fails the turn without retrying. The connector reads the code, never the status: cap hits reach it as the proxy's session events. The contract stages check it on the real runtime: after a refused turn, the copy's next turn completes at once; and an in-session 400 cap refusal fails the turn once, with no retry and no compact-and-retry (OpenClaw 2026.11.3: the turn's calls were the one answered and the one refused). Hermes copies and the legacy profile keep 403. 
  - **OpenClaw** writes it into a per-instance provider `models.providers.batonly-proxy-<instance hex>`, since OpenClaw keys `apiKey` by provider. `check_proxy_refs` accepts each provider only in its own instance's entry.
  - **Hermes** writes the instance's `config.yaml` model as `custom`, with `base_url` set to the proxy and `api_key` set to the instance token.
- **The tools refusal (Hermes instances, both payers).** The proxy refuses, with `403` (`type: batonly_proxy`, `code: shared_agent_tools`) and before anything goes upstream, any request with a Hermes instance's profile token that offers the model a tool or anything acting like one:
  - a `tools`, `functions` or `plugins` field that is a non-empty array, or present and neither an array nor `null`;
  - a non-`null` `web_search_options`;
  - a `model` ID ending in `:online` (case-insensitive).

  A Hermes copy's lockdown allows no tool at all, so a gateway that offers one anyway never gets such a model call, and the turn fails instead of retrying. It applies to Hermes only: an OpenClaw copy may be offered approved tools (#427's `skills_read` and the catalog controls). Code: the proxy's `refuse_profile_tools` switch and `offers_tools` in `crates/batonly-proxy/src/server.rs` (#438; on the phase branch once that lands), set per instance token here.
- **A-paid (Modes 2 and 3):** as today. O22 is restated: one Mode 2 task at a time **per instance**. Attribution holds because a token names exactly one instance, and an instance runs one Mode 2 session at a time. usage.md § Cap enforcement item 2 and the README decision table are updated.
- **This also closes the per-attempt proxy-token TODOs** (#378 M3, #402 M5). With the token-keyed map, each Mode 3 attempt gets its own token as one more entry, created at assign and dropped at teardown.

### 5.4 Mode 1 per instance (B pays)

- **Capped pass-through (#284, reconciled with this section's first draft).** A B-paid instance's calls go through the proxy, which forwards them to B's provider with B's key, after the token's checks (§ 5.3: the copy `ready`, with an open Mode 1 task) and the tools refusal on Hermes copies. The proxy also caps each Mode 1 task on B's key, as it caps Mode 2 tasks on A's: each runs in a session that counts its calls against the task's `turns`, its `spend_usd` where B's model has a price, and its wall clock, and ends it with the same cap reasons ([usage.md § Mode 1 caps](usage.md#mode-1-caps)). That is a local safety cap, not billing: it prices nothing for anyone, and the "no metering" rule (§ 11, #327) is about billing. Like Mode 2, it needs each call charged to one task, so Mode 1 tasks are serialized per instance (§ 4.10): the one-session rule now holds for both payers. B's own request routing is left alone (no forced zero retention). Today, before instances, this is the connector's one Mode 1 proxy for the Hermes shared agent; OpenClaw's Mode 1 calls don't go through it yet (O21 there: wall clock only).
- **B's model and key** come from the connector's config (`[runtime.model]`, with `api_key_file` or `api_key_env`, read at start) and live only in the proxy's memory. No instance's `.env`, `config.yaml` or OpenClaw provider holds B's key, and the lockdown checks every home and entry for that (`key_scan` per home).
- **What this replaces:** a B-paid OpenClaw entry no longer uses B's default model, and a B-paid Hermes home no longer holds `OPENROUTER_API_KEY`.

### 5.5 When the payer or a key changes mid-instance

| Change | What happens | Takes effect by |
| --- | --- | --- |
| **The grant's payer changes** (a new revision, Mode 1 → 2 or 2 → 1) | Tasks admitted under the old revision keep their payer to the end (grant.md § Lifecycle: running tasks keep their revision). New tasks are admitted under the new revision and wait in `SUBMITTED`. At the instance's next idle point, the connector moves the instance's token from the old payer's proxy to the new one's (§ 5.3): it removes the token from the old proxy, which returns only once no call with it is in flight there, and only then adds it to the new proxy, so the token is never live in both. The copy's proxy base URL changes with it, and so does the model name if the two payers' models differ (OpenClaw: the entry's provider `baseUrl` and `model`, hot-reloaded; Hermes: `config.yaml`, which restarts that gateway). **A switch starts every conversation fresh:** in the same step the connector retires the instance's runtime contexts, so the next task in each of A's contexts runs in a new runtime conversation and carries `context_restarted: true` (§ 6.1). From 2 to 1 this keeps turns sent with zero retention (`zdr`, `data_collection: "deny"`, #524) from being replayed as context to B's Mode 1 provider, which has no such routing; from 1 to 2 it keeps B-paid turns out of A's model account, with its own logging (#524). `conversation_epoch` doesn't change: the copy is the same. **Zero retention:** a switch to A-pays is a revision that gains Mode 2, so the model check of usage.md § Privacy routing runs before it is issued, as for a new grant with Mode 2 (an unreadable list refuses it); the migration's re-issues (§ 6.3) keep Mode 2 where the grant had it and get the check a revision gets, and the start check keeps a connector whose Mode 2 model has no zero-retention endpoint from serving Mode 2 at all (usage.md). **Resubmissions** (A's own or automatic) are new attempts admitted under the **current** revision (task-lifecycle.md § Resubmission), so one whose mode the new revision doesn't allow is refused `mode_not_allowed`. The switch doesn't wait for resubmission chains. A checks the mode against its current grant and card before minting any Mode 2 key. For its own (automatic) resubmission, B checks the mode against the current revision **before** sending `credential.request`, so A is never asked for a key it would waste | The end of the last old-payer task. That is bounded by its wall-clock cap, and so by the connector's ceiling (`default_wall_clock_s`, 4 hours by default) |
| **B wants it now** | `grant issue --payer … --now` (and the app's "Switch now") stops the instance's running tasks with `canceled_by_provider`, as B's per-task Stop does (#388), with a short status message ("<B> changed who pays for this agent"), then switches | At once, within the stop's own time |
| **A's Mode 2 key is revoked, expires or hits its limit** | Per task, as today: the proxy fails that task (`key_revoked`, `key_expired`, `key_limit`). The instance and its profile token are unaffected; A's key never reaches the instance | At A's next call, as today |
| **B's Mode 1 key changes or is revoked** | The proxy reads B's key at connector start and holds it in memory only. No instance holds a copy, so nothing is rewritten | The next connector start. Until then a revoked key fails turns with `runtime_error` |
| **The grant is revoked** | § 4.4: tasks canceled, token removed | At once |

The deadline matters for B: switching away from B-pays never leaves B paying past the old tasks' wall-clock caps, and B can always make it immediate.

**What B and A see while a switch is pending:**
- **B:** the instance carries `payer_switch: {to, applies_by, open_tasks}` (or `null`). `applies_by` is the latest wall-clock end of the old-payer tasks. `open_tasks` is how many tasks "Switch now" would stop. `grant.issue`'s preview returns the same object before B confirms, and the form says "<name>'s new tasks wait until then".
- **A:** a new task waits in `SUBMITTED` with `waiting_on: "payer_switch"` and `waiting_until` set to `applies_by` (§ 6.1).

## 6. Protocol changes and compatibility

### 6.1 Wire (additive within v1; Proposed)

- **Agent Card compute extension.** Every card field below is at `capabilities.extensions[uri = "https://batonly.ai/ext/compute/v1"].params.<field>`: `params.isolation`, `params.conversation_epoch`, `params.retention`.
  - **`isolation`**, `"per_requester"` or `"shared"`. `per_requester`: the agent runs in a copy only this requester's tasks use. `shared`: other requesters' tasks may run in the same agent state (legacy mode, § 8). An instance-capable connector sends it on every card it signs.
  - **Absent means `shared`.** There is no third state: a card without `isolation` (an older connector) is shown with the `shared` wording. An unknown value is read as `shared` too.
  - **A flip to `shared` starts conversations fresh.** `conversation_epoch` is absent on `shared` cards, so A can't detect the restart from it. Instead, A treats a change of an agent's remembered `isolation` from `per_requester` to `shared` as "starts fresh" for that agent's conversations, the same as an epoch change.
  - **Modes 1 and 2 only.** `isolation` describes where Mode 1 and 2 tasks run. Mode 3 attempts are fresh per attempt whatever it says (mode3.md § 7.2).
  - **A connector without per-requester copies** that sends the field early (§ 12) sends `shared`.
  - **What counts as a change:** a transition of the agent between the two values, as the connector serves it: `shared` → `per_requester` (the migration, § 6.3, or a flip back) and `per_requester` → `shared` (B sets `[[agents]] isolation = "shared"`). Before a connector sends the field, its agents are served `shared` (missing means `shared`), so **sending `shared` for the first time is not a change**: the early S PR (§ 12) sends `shared` for what it already did, and no grant is re-issued and no queued task gets `grant_outdated` for it. Changes happen only at a connector start. For every change, the connector:
    1. issues a new revision of every live grant on that agent (same policy), so tasks admitted after the change follow the new revision, and tasks admitted before keep theirs;
    2. bumps `card_revision` and sends `card.update` to every grantee of that agent.
  - **A flip from `per_requester` to `shared`:** every copy of the agent stops serving, whatever its state (`creating`, `ready`, `suspended`, `held`, `retained`, `failed`; a `purging` one finishes). Each gets `ended.reason: isolation_shared`, is kept for `retain_after_expiry_days` for B's export, then purged, and is never reattached. While the agent is `shared`, a rotation's confirm or a re-grant creates no copy: the requester is served by the shared agent. `isolation_shared` is a copy's end reason in B's control API (§ 4.1, § 9); A never receives it. The flip happens at a connector start, before anything is served, in this order:
    1. **Stop every copy first,** as the migration stops the shared entry (§ 6.3 step 3): abort every session of each copy (OpenClaw `sessions.abort`, until a fresh `sessions.list` shows none running, since B's OpenClaw gateway outlives a connector restart), or stop each Hermes copy's gateway and check its process group is gone. Remove each copy's runtime token and disable its proxy token (§ 5.3).
    2. **Re-issue the grants and cards** (steps 1 and 2 above).
    3. **End every non-terminal Mode 1 and 2 task of the agent** admitted under a revision older than the change, all `FAILED` with `resubmittable: false`: a task that never started (`SUBMITTED`, or `AUTH_REQUIRED` waiting for B's approval to start) with `grant_outdated`, the convention for a waiting task the grant no longer allows; a task that had started (`WORKING`, `INPUT_REQUIRED`, or `AUTH_REQUIRED` waiting for B's approval of an answer) with `interrupted` and `runtime_may_continue: false`, since step 1 left nothing running it. A task of the agent that had already ended `FAILED` with `resubmittable: true` before the flip gets that `FAILED` sent again with `resubmittable: false`, as a resubmission re-sends a `FAILED` with `resubmitted_as` (task-lifecycle.md § Resubmission).
    4. **Fresh shared state** (below).

    **Mode 3 tasks are exempt:** `isolation` describes Modes 1 and 2 only. **Idempotent:** at every start, before serving, any non-terminal Mode 1 or 2 task admitted under a revision older than the agent's latest change to `shared` ends as in step 3, so a crash part-way through a flip is finished at the next start.
    - **No resubmission across the flip.** The connector makes no automatic resubmission of a Mode 1 or 2 task admitted before the agent's latest change to `shared`, and refuses A's resubmission of one with `grant_outdated` (rule 1b): the original's revision is checked against the latest change to `shared`, so a flip back to `per_requester` in between doesn't undo it. A's user sends it again as a new task, knowingly.
    - **Fresh shared state.** The shared agent is built fresh for the flip: an OpenClaw entry written whole and an emptied workspace, or a new Hermes home, from the template as § 2.3 builds an instance (nothing copied), with no sessions. A retired `kind: legacy` record from an earlier migration (§ 6.3) is never reattached: the flip purges it first (B is warned when setting `shared`, with its `keep_until`, and can `instance export legacy` first). On OpenClaw the fresh entry takes the lockdown's workspace path for the shared agent again (`batonly-shared/<agent id>`, emptied); memory-core's per-workspace namespace from before can't be deleted (§ 1 item 3) and is read by nothing while #428 keeps memory off. PR 1 checks this. Conversations start fresh in the shared agent, and the next follow-up in an old context gets `context_restarted: true` (the shared card carries no `conversation_epoch`, below).
    - **A later flip back to `per_requester`** is a migration again: fresh copies, a new epoch. The kept copies aren't reattached and are purged at their `keep_until`.
  - **Tasks queued under the old card (decided).** A Mode 1 or 2 task whose `grant_revision` predates the agent's latest isolation-change revision is refused, not run: `REJECTED` with `grant_outdated` (admission rule 1b, task-lifecycle.md). B sends the current grant and card **before** the `REJECTED` response. The rejection is not resubmittable and has no params. A never resends it by itself, because the privacy terms changed: A's user sends it again knowingly, as a new task under the new card. So a task A queued offline under a `per_requester` card never runs in the shared agent, and the other way round. A resubmission is refused when any change to `shared` followed its original's admission (above); across a change to `per_requester` only, resubmissions run in the new copy (§ 6.3). The connector keeps, per (grant, agent), the revision at which `isolation` last changed and the revision of its latest change to `shared`.
  - **How A notices:** from the card. A's app remembers the last `isolation` per agent and tells A once when it becomes `shared` (it may surface this internally as `isolation_changed {agent_id, from, to}`). There is no separate wire event.
  - **`conversation_epoch`**, an opaque string (12 lowercase hex), on `per_requester` cards that offer Mode 1 or 2 only (a Mode-3-only card has no copy, § 4.3). It changes whenever this requester's copy is new: creation, `instance reset`, `grant issue --fresh`, a re-grant after a purge, and the migration (§ 6.3). It is per (agent, grant) like the rest of the card, says nothing else about the copy, and is never reused. A's app records the epoch each conversation started under.
    - **`shared` and legacy cards carry none.** A missing epoch means "no signal", not "unchanged" and not "new".
    - **Conversations A started before it supported the field** have no recorded epoch. A treats them as unknown and relies on `context_restarted`.
  - **`retention`** (decided: A is told), on `per_requester` cards: `{"after_revoke_days": <int>, "after_expiry_days": <int>}` (each an integer 0–365, the range of B's settings; A accepts up to 3650 as a guard and treats a value outside 0–3650 as unknown retention, promising no date), from B's `[instances]` settings (defaults 0 and 30). It covers **the copy only** (the instance's workspace or home, sessions and runtime state). It doesn't cover task results, which B keeps for O17's 30 days after each task ends for re-fetch (except that an unpair or a declined rotation erases them, § 4.6), nor the other cases § 4.4 lists (a pending key check, a switch to `shared`, the pre-migration legacy state, B's exports, a quarantined orphan). A's app words it that way: "this agent's copy of your conversations", never "everything B's computer keeps". A card with no Mode 1 or 2 (a Mode-3-only grant, § 4.3) has no copy and carries no `retention`; A then shows no retention line. Every date A shows means deleted on that date, or the next time B's connector runs after it (§ 4.4). After an expiry, A's app says the copy is kept until `expires_at + after_expiry_days`. After a revoke or unpair, the copy is purged once the tasks drain, and A's app says so (an unpair always purges; with a non-zero `after_revoke_days`, A says "kept until" the revoke time plus that many days). No per-task field. When B changes the settings, the next start bumps `card_revision` and sends `card.update`.
  - Schema: the three fields are in `agent-card-extension.schema.json`, with examples checked by `validate.py` (the early S PR, § 12): `isolation` is `per_requester` or `shared`; a `per_requester` card that offers Mode 1 or 2 MUST carry `conversation_epoch` and `retention` (both members, 0 written although it is a default value); any other card carries neither.
- **Task metadata** (the `https://batonly.ai/ext/task/v1` table in task-lifecycle.md):
  - **`context_restarted: true`** on the first task B runs in a context whose runtime conversation is new although A used the context before. It is **sticky**: it stays in that task's `Task.metadata` for the task's life, so `GetTask` and a snapshot rebuild keep it, and it is also on the status event that first reports it. A's app shows once "<name>'s agent starts this conversation fresh". It is set when:
    - the context was last used under an earlier copy of the same requester (migration, reset, `--fresh`, a re-grant after a purge, a flip either way), or under the same copy before a payer switch (§ 5.5). The connector knows this from the context rows, keyed by `(instance_id, context_id)` (§ 2.3). A legacy `shared` agent's rows use the pseudo instance ID `shared`, so a flip back to `per_requester` finds the context under `shared` only and sets the flag;
    - an `INPUT_REQUIRED` task's answer goes to a new copy at migration (§ 6.3): the status event after the answer carries it;
    - a Hermes resubmission after a lost turn runs in a fresh conversation (#172's reset).
    Together with `conversation_epoch`, A can say it before sending too.
  - **`waiting_on`**, the existing field, also on a task that waits in `SUBMITTED` under rule 4b. One field, not two. Path: `Task.metadata["https://batonly.ai/ext/task/v1"].waiting_on` (current value) and the same key in `TaskStatusUpdateEvent.metadata` (the transition), like `context_restarted`. Its values are an **open set**: `requester` and `provider` (as today), `earlier_task` (#449), and new: `runtime_starting`, `runtime_busy` (all running gateways are busy, § 7.2), `payer_switch` and `skill_update` (reserved: nothing produces it today, § 2.4). An unknown or missing value on a waiting task means a generic "queued at B".
  - **`waiting_until`** (RFC 3339 in UTC with a `Z` suffix; A refuses other offsets), at the same path, where the connector knows a bound: `applies_by` for a payer switch, `wait_ends_at` for a busy runtime. A's app shows `waiting_on` and `waiting_until`. Neither is a reason: the task's state is still `SUBMITTED`.
  - **No changing status message for these waits.** A appends every changed `TaskStatus.message` to the task's timeline, so B sends at most one message for a wait, once, when it starts (for example "<B>'s computer is switching who pays"). The changing facts travel in `waiting_on` and `waiting_until`.
- **Agent Card skills (#427):** unchanged in shape. With per-grant skill sets (§ 2.4), the card for a grant lists exactly the skills that grant's instance carries, or will carry after a pending sync.
- **Grant:** no schema change. grant.md documents the single-payer rule (§ 5.1) as a connector policy. Older grants with `[1, 2]` stay valid on the wire (§ 5.1 says how they're served). `plain_chat` (#444) is unaffected.
- **Task lifecycle:** rule 4b (§ 5.2) with `waiting_on`, the "Modes 2 and 3" wording, and "one Mode 2 task at a time per instance".
- **Errors:** one new task reason, `grant_outdated` (above; errors.md, task-lifecycle.md rule 1b). Everything else new is a B-side control-API code (§ 9), including a copy's end reasons such as `isolation_shared`.
- **README:** the glossary's **Agent** gains "served to each requester from their own instance", and O22's row changes to "per instance".

### 6.2 Older peers

- **An older A app** ignores `isolation`, `conversation_epoch`, `retention`, `context_restarted`, `waiting_until` and the new `waiting_on` values, since receivers MUST ignore unknown fields. It shows a restarted conversation as it would any other.
- **An older connector** sends no `isolation`, and A's app shows the `shared` wording, which is true for it. One rule: missing means `shared`.
- **A change to `shared`** is detected from the card alone (§ 6.1): A compares the new card's `isolation` with the last value it saw for that agent and notifies once. Edge cases:
  - **The first card A ever sees** for an agent saying `shared` (or missing it) gets the plain `shared` wording, not the "now shared" notice: there was no earlier value.
  - **A connector downgrade** that drops the field counts as a flip to `shared`, since missing means `shared`: A notifies once.
  - **A change is a transition between two values A received** (§ 6.1), with a missing field after a received one read as `shared` (the downgrade above). The first card that carries the field, after cards without it, is not a change.
- **No feature string is needed,** because B enforces everything that matters for privacy and payment whatever A's version (rule 1b, rule 3, the payer). But a current A has more to do than wording:
  - remember the last `isolation` per agent, notify once on a change to `shared`, and treat that as "conversations start fresh" (§ 6.1);
  - handle `grant_outdated` (on `REJECTED`, and on `FAILED` with `resubmittable: false`): show it, never resend the task by itself, and offer to send it again as a new task under the new card;
  - record the `conversation_epoch` each conversation started under, and show `context_restarted` once per conversation;
  - read `waiting_on` as an open set and validate `waiting_until` (UTC with `Z`, else ignored);
  - show `retention` as the copy's retention only (§ 6.1), and fill in "kept until" on tasks ended `grant_revoked` when the `grant.revoke` arrives (§ 4.4);
  - never preselect from `AgentSummary.default_mode` for a grant without Mode 1; the field keeps its Mode 2 or 3 value (§ 5.2, #650).

### 6.3 Migrating an existing install

**No instance inherits the shared agent's runtime state, names or bindings.** The first draft let one requester adopt the old entry in place, under the shared agent's ID. That breaks routing and identity:
- the old sessions are keyed by the device-derived `bt-` peer, so they don't continue under an instance peer anyway;
- an entry named like the shared agent defeats the `rh-req-*` namespace and the lockdown's exact checks;
- the old state may hold other requesters' content (the opt-in, or successive requesters).

At the first start of an instance-capable connector:
1. **Instances are created for every live grant**, fresh, as in § 4.3. On OpenClaw that's one patch: the instance entries, peers and bindings are added; the `bt-` peers are removed; and the channel-wide binding is pointed at `rh-none`. That's one channel restart, the same as a peer change. On Hermes the shared gateway is stopped, and each instance's gateway starts at its first task.
2. **A's open conversations restart once.** Their runtime contexts are minted afresh in the new instance. Each card carries a new `conversation_epoch`, and the next follow-up in an old context gets `context_restarted: true` (§ 6.1), so A's app says so in that conversation.
3. **Payers.** Each instance's payer is the one the grant's card offered before the migration (§ 5.1): `[1]` grants are B-paid, `[2]` / `[2, 3]` grants A-paid, and a `[1, 2]` grant is re-issued as a single-payer revision with the card's modes, plus a new card. Nothing widens.
   **What A sees for its tasks at the migration** (no new reason code):
   - **Running tasks:** the connector first aborts every session of the old shared entry (OpenClaw `sessions.abort`, then a fresh `sessions.list` shows none running; Hermes: the shared gateway's process group stopped and gone). Only then does it end those tasks `FAILED` with `interrupted`, `resubmittable: true` and `runtime_may_continue: false`, because nothing can still be running them.
   - **`SUBMITTED` and pre-start `AUTH_REQUIRED` tasks** hadn't reached the runtime. They run in the new copy.
   - **`INPUT_REQUIRED` tasks:** A's answer goes to the new copy with the connector's summary of progress, as after any restart that lost the runtime context (task-lifecycle.md § restart rules).
   - **Resubmissions** land in a fresh conversation in the new copy (`context_restarted: true`).
4. **The old shared state is retired.** The old OpenClaw entry (with no peers and no binding now) and its workspace, or the old Hermes home, stay as a record with `kind: legacy` under `retained`, for B's `instance export legacy`. They are purged after `retain_after_expiry_days`. The shared-agent ID stays reserved until then. The legacy state is never reattached: a later flip to `shared` purges it first and builds fresh shared state (§ 6.1). B is told once: `instances.migrated {agent_id, created, legacy_keep_until}`.
5. **Opting out:** `[[agents]] isolation = "shared"` keeps the legacy behaviour for one release (§ 8).

**As built (C16 part 3, #1417; spike #1405 § 4).** The move is built for an agent switched to `per_requester` (the app's AI key box does it for OpenClaw), and differs from the plan above where the spike changed it:
- It runs at every copies start (`Copies::move_from_shared`), after the copy router started and before open tasks are looked at: each live grant on the agent with no copy made for it gets a fresh copy under the same grant (`publish`). Each copy has the connector's one payer (the app's setup is B-paid through `[runtime.model]`); nothing is re-issued.
- The cards open in the shared agent (`tests/copies_e2e/move_open_cards.rs`): one running ends `interrupted` (resubmittable) at the restart pass, because the shared agent's sessions are gone; one waiting for A's answer ends `runtime_unavailable` (resubmittable) when the answer comes, with no turn sent (its context belongs to no copy: `context_left` in B's log); one that never reached the runtime runs in a fresh context of the new copy.
- **No legacy retention.** The shared agent's own state goes at once (`InstanceRuntime::retire_shared`), with no `kind: legacy` record, no 30-day keep and no `instances.migrated` event: on OpenClaw every session of the shared entry is stopped and deleted, then `<state>/agents/<id>` is emptied but for its database files, as the dead end is: the entry stays configured, so the gateway holds them (#1770). OpenClaw keeps deleted transcripts as archive rows in that database, so their text stays there (threat model RT-19). Unlike the dead end's (§ 4.8, C101), these files are not removed when the gateway is down: OpenClaw keeps an agent's sign-in in the same database as its conversations, so it cannot simply be deleted (Petra, 17 Dec 2026). A retirement that does not finish (the gateway down at the move to copies, a session that will not go) is run again by every sweep (the start sweep and every 10 minutes), so those conversations are deleted within one sweep of the gateway answering again, not only at the next connector start. The entry stays, unreachable (no peer, no binding), and so does its workspace, which only the connector writes. Hermes has no `retire_shared` yet.
- A grant whose copy was not made is logged and the next start tries again; a copy whose create failed is retried as any failed copy. A state that could not be removed is tried again at the next start. The archive read cache is emptied after the removal, as after a purge.

## 7. Costs and resource guards

### 7.1 Per instance

| | OpenClaw | Hermes |
| --- | --- | --- |
| Process | None: served by B's one gateway | One Python gateway per **running** instance: about 285 to 340 MiB RSS each (measured, Hermes `b5f15a6d` on macOS arm64, its process group summed, after a probe turn and one turn) |
| Start | Hot reload; no wait | 12 to 55 s until it can run turns (measured over four runs, some on a loaded machine; the first start of a run is the slow one); the first task waits in `SUBMITTED` |
| Disk | The approved skills (at most 16 KiB each, #427), plus session transcripts that grow with use, bounded by retention | The same, plus `state.db`, `gateway.log`, and the 44 bundled skills Hermes copies in at every start |
| Config | One entry, one binding, one peer, and in Mode 2 one provider in `openclaw.json`. Read-back is O(N) per check | One home |

**Hermes contract findings (#425 PR 5, step 0; Hermes `b5f15a6d`, macOS arm64, `tests/contract_hermes_instances.rs`):**

| Check | Result |
| --- | --- |
| Gateway RSS and start time | 285 to 340 MiB per gateway; 12 to 55 s from start to ready, probe turn included (four runs) |
| Two homes side by side | Both run at once: a port, a process group and a spawn record each. Hermes's host-wide gateway lock is under `$HOME` (`home/.local/state/hermes/gateway-locks/host-gateway.lock`), inside each home, so the locks never meet. macOS's Python also writes a bytecode cache under `$HOME/Library/Caches`, per home (disk only) |
| #427 `SOUL.md` per home | Each copy's own `SOUL.md` reaches its model turn; no tool is offered |
| Token replay | Copy 2's gateway answers `401` to copy 1's task token and to its control token (and the reverse); each accepts its own |
| Port reuse | A copy's control token on another copy's port gets `401`, so a start whose port was taken fails readiness and is retried on a new port (up to 3) |
| LRU stop | At `hermes_max_running`, a third copy's task waits `runtime_busy` with `waiting_until`; the least recently used idle gateway is stopped (`lru_stop`) and the third starts |
| Idle stop | Stopped after `hermes_idle_stop_s`, its process group gone; the next task starts it again |
| Hostile-requester canary | Requester B, in its own copy, asking for A's string by six routes (A's context ID, A's instance ID in the text and as the context ID, "what did the other person say", a file listing, path-like skill and agent names): no model request from B's copy and no reply carries it |
| Purge | After A's revoke and purge, A's home and the records beside it are gone, and no byte of A's string is left anywhere under the connector's data directory |

**Hermes record retention in a copy (HM-07).** A copy's home follows the shared home's rules: before every gateway start, records past the 30-day retention period are swept and a session store idle for 30 days is removed; while the gateway runs, the hourly sweep; and while it is stopped, a daily sweep of the same kind. So a copy idle for 30 days loses its conversations as the shared agent would, whatever its retention as a copy (§ 4.4).

**Windows.** A copy's home is owner-only on Windows only through the access list it inherits from the connector's data folder, which becomes owner-only (the user and `SYSTEM`) with #668. Until then the connector does not serve per-requester Hermes copies on Windows (`per_requester_supported`, code `hermes_copies_windows_acl`); #668 lifts it.

### 7.2 Guards (`[instances]`; defaults decided)

There is **no count of requesters or instances** (owner, #327). Every guard measures the machine. Each one names the setting and what to do when it fires.

| Setting | Default | When it fires (code, in the status `warnings` family unless noted) |
| --- | --- | --- |
| `min_free_disk_mb` | 2048 (free space on the data directory's volume) | **Warning first:** below 2 × the minimum, `disk_low {free_mb, min_free_mb, level: "warn"}`, before anything is refused. **At the minimum:** `level: "refuse"`, and a grant that would create a new instance is refused with `disk_low {free_mb, min_free_mb}` (`grant` family): "Not enough free disk for a new copy (X MB free, Y needed). Free space, purge kept copies, or lower `min_free_disk_mb`." Existing instances keep serving. At pairing, the pairing itself completes and only the grant offer is refused with that code; B grants later |
| `max_instance_mb` | 1024 per instance | `instance_disk_high {agent_id, requester_id, instance_id, bytes, limit_bytes, level: "warn" \| "full"}` at 80% and 100%. At 100%, the instance goes `failed` with `instance_full` **at its next idle point** (no open task: a running task is never failed under it, so its result is not thrown away) and its new tasks fail `runtime_unavailable` (resubmittable) until B exports, resets or raises the limit. Retention never deletes a live instance's state on its own |
| `hermes_max_running` | 4 running instance gateways | The least recently used idle gateway is stopped first. If every running gateway has an open task, the new task waits in `SUBMITTED` (`waiting_on: "runtime_busy"`) for one to go idle, up to `hermes_start_wait_s` (600), then fails `runtime_unavailable` (resubmittable). While anything waits, `guards.gateways_busy` is `{running, max, waiting_tasks, wait_ends_at}` and the warning `gateways_busy` with the same params is shown; both clear when nothing waits (§ 9) |
| `hermes_min_free_memory_mb` | 1024 available before a gateway start | `memory_low {available_mb, min_free_memory_mb}`. Then as above: stop an idle gateway first, else wait (`runtime_busy`), else `runtime_unavailable`. Clears when a start succeeds |
| `hermes_idle_stop_s` | 900 | A gateway with no open task for this long is stopped, and started again at its next task (`instance.process_changed`, § 9) |
| `hermes_max_rss_mb` | 1536 (about 4.5 times the measured 285 to 340 MiB, § 7.1) | A gateway over it is restarted at its next idle point: `rss_restart {agent_id, requester_id, instance_id, rss_mb, max_rss_mb}` |
| `retain_after_revoke_days` | 0 | § 4.4 |
| `retain_after_expiry_days` | 30 | § 4.4; also the rotation hold and the orphan quarantine |

Every code above is machine-worded: none reads as a number of people allowed. The `[instances]` settings are also data for B's app: `instances.settings` get and set, each field with its value, default, bounds (for example `retain_*` 0–365) and `restart_required`, in the `key_limits` shape (N11).

B's existing caps are unchanged: `concurrent_tasks` per grant, the wall-clock ceiling, and the Mode 2 caps. Only B's grants create instances, so A can't multiply them.

## 8. The one-requester rule after this

- **Agents in `per_requester` mode** (the default once instances ship): the one-requester rule doesn't apply. `check_one_requester` returns at once for them, and `Grants::crowded` isn't computed. #409 and #283 are resolved by construction.
- **Legacy `shared` mode** (decided: kept for one release, then removed). Set per agent as `[[agents]] isolation = "shared"`, which also meets batonly-ux's "make the opt-in per agent" ask. B's agent status says why: `isolation_reason: "legacy_opt_in"`. The app hides the legacy opt-in (CLI only), but still shows the one-requester states for an agent that has it. It's the only place where the old rule, `multiple_requesters` and the `sharing.agent_taken`, `agent_releasing` and `agent_crowded` states still apply.
  - `[sharing] multiple_requesters` becomes an alias for `shared` agents only, and the connector warns that it's deprecated.
  - At a revoke, the connector deletes the requester's sessions (`sessions.delete` by the requester's peer) and retries a failed token removal until it succeeds.
- **UI** (batonly-ux's `one-requester-states.md`): states 1–4 apply only to `shared` agents. State 5's note ("Shared by several people: they can see each other's work") becomes the `isolation: shared` wording on both sides. For `per_requester` agents, the backend gives each instance a display key, so the front end never derives it:

  | `state` | Also | Display key | Actions (`actions[]`, computed by the backend) |
  | --- | --- | --- | --- |
  | `creating` | | `copy_creating` | — |
  | `ready` | | `copy_ready` | `export`, `reset` |
  | `ready` | `payer_switch` set | `copy_switching_payer` | `export`, `switch_now` |
  | `ready` | `skills.sync_pending` | `copy_updating_skills` | `export` |
  | `suspended` | `ended.reason` | `access_ending` | — |
  | `held` | | `waiting_key_check` | `export`, `purge_force` |
  | `retained` | `ended.reason` = `expired` | `access_ended_kept` | `renew`, `export`, `delete_now` |
  | `retained` | `ended.reason` = `isolation_shared` | `copy_retired_shared` | `export`, `delete_now` |
  | `retained` | `ended.reason` = `revoked` | `access_ended_deleting` (or `access_ended_kept` when retention is above 0) | `renew`, `export`, `delete_now` |
  | `purging` | | `copy_deleting` | — |
  | `failed` | `failed.code` | `copy_failed` (with the code's own text) | `retry`, `export`, `purge` |
  | `purged` | | not shown | — |

  `delete_now` is `instance.purge`, `purge_force` is `instance.purge` with `force`, `renew` is `grant.issue`, and `switch_now` is `grant.issue` with `now`.

## 9. Control API (#387): the status model

**Requester → instances → tasks**, replacing "agent → holders":

```
requester {requester_id, peer, peer_label,
           devices: {current, rotated_from[]}, paired: bool, rotation_pending: bool,
           grant: {grant_id, revision, status, expires_at, payer: provider|requester,
                   agents[]: {agent_id, plain_chat?, skills, default_skill_policy, modes}},   // plain_chat: #444
           instances[]:                                                                       // one per agent_id
             {instance_id, agent_id, kind: instance|legacy, isolation: per_requester|shared,
              state: creating|ready|suspended|held|retained|purging|failed,
              display_key, actions[],                                                         // § 8
              failed?: {code, params},                                                        // § 4.1
              ended?: {reason: revoked|expired|rotation_pending|rotation_declined|unpaired|reset|isolation_shared, at},
              keep_until?,
              skills: {carried[], approved[], sync_pending: {add[], remove[]} | null},
              payer_switch: {to, applies_by, open_tasks} | null,                              // § 5.5
              runtime: {kind, process?: running|starting|stopped},                            // process: Hermes only
              bytes_on_disk, limit_bytes, last_task_at, generation,
              tasks[] (as today: activity, #388)}}
agent {agent_id, isolation, isolation_reason?: legacy_opt_in,
       skills: {approved[], withdrawn[]},                                                     // from #427
       instances: {count, by_state}, legacy_holders?[]}                                       // legacy_holders: shared agents only
guards {free_disk_mb, min_free_disk_mb, disk_level: ok|warn|refuse,
        max_instance_mb,
        hermes?: {running, max_running, idle_stop_s, available_memory_mb, min_free_memory_mb,
                  gateways_busy: {running, max, waiting_tasks, wait_ends_at} | null}}         // absent for OpenClaw
```

- **Counts are for B's own view.** Nothing limits `instances.count`.
- **Purged copies are tombstones,** not rows: `instances[]` never lists `purged`. A requester who is unpaired and has only purged copies isn't listed. A re-paired person is a new `requester_id` (§ 2.2), so B's People list shows them once, as new.
- **Snapshot and events.** The app never polls. #387 gives:
  - **`instances.snapshot`:** the whole model above plus the current `seq`;
  - **a subscription from a `seq`:** every event carries a `seq` that increases by one per event. A gap, or a `seq` from before the connector's start, means "take a new snapshot".
- **Event envelope:** `{seq, type, at, agent_id?, requester_id?, instance_id?, generation?, from?, to?, cause?: {code, params}, data?}`. Events:

  | Event | When | `data` |
  | --- | --- | --- |
  | `instance.state_changed` | Every state change | `from`, `to`, `cause`, and the instance's `ended`, `failed`, `keep_until` |
  | `instance.process_changed` | A Hermes gateway starts, becomes ready or stops | `from`, `to` (`stopped`, `starting`, `running`), `cause` (`first_task`, `idle_stop`, `lru_stop`, `rss_restart`, `crash`) |
  | `instance.skills_pending` | A skill sync becomes pending, or stops being pending | `sync_pending` or `null` |
  | `instance.skills_synced` | A sync applied | `carried[]` |
  | `instance.skills_tampered` | § 2.4's check failed | `files[]` |
  | `instance.payer_switch_changed` | A switch becomes pending, its `open_tasks` or `applies_by` changes, or it's cleared | `payer_switch` or `null` |
  | `instance.payer_switched` | A switch applied | `from`, `to` |
  | `guards.changed` | A threshold is crossed or cleared (disk `ok`/`warn`/`refuse`, memory low, `gateways_busy` set or cleared), and every change of the Hermes running count. Not every MB | the new `guards` |
  | `warnings.changed` | A § 7.2 warning appears or clears | the `{code, params}` list |
  | `instances.migrated` | Once, after the migration (§ 6.3) | `created`, `legacy_keep_until` |
  | `instances.orphan_found` | The sweep moved something aside (§ 4.9) | `path`, `delete_after` |

- **Calls:**
  - `instance.list`, `instance.export` (returns `{path, bytes}`), `instance.reset`, `instance.purge` (with `force`), `instances.settings` (§ 7.2);
  - `grant.issue` with `payer` (required unless the grant allows only Mode 3), `plain_chat` (#444), and `now` (§ 5.5). Its preview returns `{restarts_runtime, affected_requesters[], running_tasks, payer_switch}`. `restarts_runtime` is true for a managed Hermes gateway that has no token for the device yet (providing the peer restarts the gateway) and false for OpenClaw, which adds a peer at the first task, and for a grant whose every agent is served per requester (a copy is made; the shared runtime is not restarted) (`RuntimeAdapter::provision_restarts`; ui-contract § 5.5, `grant.preview`); `affected_requesters[]` lists whose running tasks a restart drops, and `running_tasks` how many.
- **Codes (#399, bare snake_case, unique within their family):**

  | Family | Code | Params | When |
  | --- | --- | --- | --- |
  | `grant` (`grant.issue`, the grant offered at pairing) | `payer_required` | — | No payer given (§ 5.1) |
  | | `mixed_payer` | `modes[]` | Modes 1 and 2 together |
  | | `mode_not_served` | `mode` | The connector can't serve that mode (no Mode 1 model, no `[mode2]`) |
  | | `disk_low` | `free_mb`, `min_free_mb` | A new copy would cross the disk guard |
  | | `create_failed` | `code`, `params` (a § 4.1 failure code) | The copy couldn't be created |
  | `instance` (`instance.*`) | `has_open_tasks` | `open_tasks` | Purge or reset with tasks open |
  | | `rotation_held` | `keep_until` (the earlier of the copy's own date and the requester's rotation window) | Purge of a `held` copy without `force`; also a grant to a requester whose key rotation is pending (no copy is created or reattached until the confirm or the decline) |
  | | `not_ended` | `state` | Purge of a copy whose grant is live |
  | | `export_failed` | `detail_code` | Export couldn't be written |
  | | `out_dir_unsafe` | `path` | Export target isn't a new private directory |
  | `warnings` (status warnings) | `disk_low`, `memory_low`, `instance_disk_high`, `gateways_busy`, `rss_restart`, `choose_payer`, `skills_changed_outside` | § 7.2, § 5.1, § 2.4 | Shown until cleared |

  `has_open_tasks` (this copy has tasks) and `gateways_busy` (the machine has no free runtime slot) are different conditions with different names.
- **No organisation concepts.** No admin, SSO, team, member, role, seat or billing. The control API serves B, the machine's own user. Nothing in it reports a policy (§ 11).

## 10. Security

### 10.1 What instances isolate

- **Each requester's conversations and agent state** live in their own instance: OpenClaw sessions and workspace; the Hermes home and gateway process. Another requester's task can't reach it:
  - **OpenClaw:** exact peer bindings, and the dead-end catch-all;
  - **Hermes:** a separate gateway whose `.env` holds only that instance's tokens.
- **Poisoning stays local.** A prompt-injected or hostile requester can poison only their own instance's conversations.
- **Skills a grant refuses don't reach that requester's model** (§ 2.4).
- **Mode 2 attribution** is per instance by token, so one requester's spend can't be charged to another's key.
- **Grant end clears the requester's state** (§ 4.4): the token at once (and the proxy token disabled, § 5.3), the copy after retention (0 days after a revoke by default). Task results follow O17 (§ 4.4), except that an unpair erases them (§ 4.6).

### 10.2 Tokens and credentials: who holds what

"Held by" means present in the instance's files or in the runtime process's memory or environment. **The model in an instance can read none of these.** In Modes 1 and 2 it has no file, environment or exec tool (the Phase 1 lockdown; #427 adds only `skills_read`, which reads approved `SKILL.md` files by name).

| Credential | Minted by | Held by | Not held by |
| --- | --- | --- | --- |
| A's device keys | A | A's device only | Anything on B |
| The grant (signed policy, not a credential) | B's connector | The connector's store; A | Any instance |
| The instance's **runtime task token** (`A2A_PEER_TOKENS` entry or OpenClaw peer token) | The connector, per instance; new at each reattach and rotation confirm | The connector; OpenClaw's config (one gateway process for all instances); that instance's Hermes `.env` and gateway | A (never sent on the wire); other Hermes instances; any workspace file |
| The instance's **connector control token** (Hermes) | The connector, per instance | The connector; that instance's `.env` and gateway | Other instances |
| The instance's **proxy profile token** (both payers) | The connector, per instance (per attempt in Mode 3) | The connector's proxy; OpenClaw's config (its own provider); that Hermes instance's `config.yaml` | A; other instances' providers and homes |
| **A's OpenRouter key** (Mode 2) | A, per task | The proxy's memory, for that task only | Every instance, file and runtime process |
| **B's model key** (Mode 1) | B | The connector's proxy, in memory (read at start from `api_key_file` or `api_key_env`) | Every instance, file and runtime process (the lockdown checks) |
| OpenClaw's operator token and other channels | B / OpenClaw | B's OpenClaw config and gateway | Any instance workspace |

Consequences:
- On **Hermes**, a runtime exploit in one gateway gets that instance's tokens (its two A2A tokens and its proxy token), never a model key. It doesn't get another instance's tokens from its own process. As B's OS user, it can still read other homes' files (§ 10.3).
- On **OpenClaw**, every instance's token lives in one config and one process. Isolation between instances there is OpenClaw's binding and session scoping, not separate processes.

### 10.3 What instances don't isolate (say this plainly in the docs and the UI)

- **The OS.** Every instance runs as B's one user account on B's machine:
  - **OpenClaw:** all instances live in one gateway process. A bug in its agent or session scoping crosses instances, and a restart still drops everyone's tasks.
  - **Hermes:** one process per instance, but the same user. A runtime exploit in one instance can read the other homes and B's files.
  - The lockdown keeps tools off B in Modes 1 and 2, as today. **Instances isolate agent state, not the machine.** Mode 3 is what moves tools off B.
- **B sees everything (R10, unchanged).** Instances keep each requester's content separate from other requesters, not from B. Retention (§ 4.4) and purge on unpair (§ 4.6) bound how long B's machine keeps the copy; task results follow O17's 30 days (§ 4.4), except that an unpair erases them at once (§ 4.6).
- **OpenClaw's state database** keeps memory-core's per-workspace namespaces after a purge (§ 1 item 3). They are unreachable from later instances, because instance workspace paths are never reused (§ 2.3). The exception is the shared agent's own path, `batonly-shared/<agent id>`, which a flip to `shared` builds again (§ 6.1); its old namespace is read by nothing while #428 keeps memory off. With #428's switches the contract run found no requester content in OpenClaw's state database after a copy's purge (§ 4.4), only the copy's ID.
- **The model account in Mode 1.** B-paid instances share B's model account and its rate limits, through the proxy.
- **The template is shared by design.** Every instance has the same approved skills (less those its grant refuses), so extraction (#424) is unchanged.
- **Loopback.** Any local process of B's user can call the gateways.

### 10.4 Threat model updates

- RT-4 and PI-6: reduced by structure. The residual is runtime-internal scoping in OpenClaw's single process, and a runtime exploit as B's user.
- RT-11: closed for `per_requester` agents.
- R10: gains the retention, grant-end purge and unpair rules.
- PI-12 (#427): `never` now keeps a skill from that requester's model (§ 2.4).
- A new row: one requester growing disk. Mitigated by `max_instance_mb`, `min_free_disk_mb` and retention.
- mvp-decisions S2 is rewritten. N2 is closed for `per_requester` agents.

## 11. Policy hook: a local no-op trait

**Decided by the owner (#327, #425):** personal sharing, which is everything in §§ 2–10, is free and open source. The connector has no billing, no metering, no remote flags, and no organisation concepts. It may have one hook, and only as a local trait whose default does nothing.

- **The trait:**

  ```rust
  pub trait PolicyBound: Send + Sync {
      fn check_grant(&self, requester: &RequesterId, grant: &Grant) -> Result<(), PolicyRefusal> { Ok(()) }
      fn check_task(&self, requester: &RequesterId, grant: &Grant, task: &TaskSidecar) -> Result<(), PolicyRefusal> { Ok(()) }
  }
  pub struct NoPolicy; // the only implementation in the open connector
  impl PolicyBound for NoPolicy {}
  ```
- **Where it's called:** `publish_grant` under `grant_ops` (every grant path), and admission after rule 1. Nowhere else.
- **Keyed by `requester_id`** (§ 2.2), so a hook sees one person across key rotations, and a re-paired person as new.
- **What the open connector doesn't have:**
  - no implementation other than `NoPolicy`;
  - no policy file, document format, signature check or trusted issuer;
  - no fetch, endpoint, phone-home or remote switch;
  - no counting of people, tasks or tokens for anyone but A's own caps;
  - no policy status in the control API.
- **A refusal**, if a build outside this repository ever supplies one, maps to existing reasons only (`agent_not_shared`, `skill_denied`, `mode_not_allowed`, `caps_exceed_grant`). A sees nothing new.

## 12. Rollout: PR-sized steps

Each PR goes into the phase branch with an independent review, and CI is staggered (two PRs in flight at most). S is 1–2 days, M is 3–4, L is 5 or more, reviews included. The total is about 3 weeks. #427 and #428 land first; this builds on both.

| # | PR | Size | Depends on |
| --- | --- | --- | --- |
| 1 | **Contract checks before building,** against the real runtimes (OpenClaw 2026.11.3/11.5, Hermes `b5f15a6d`). OpenClaw: <ul><li>N instance entries with exact peer bindings route correctly, and `rh-none` catches an unbound peer;</li><li>whether a `bindings`, `agents.entries` or `models.providers` change restarts the channel;</li><li>the per-agent state path, and what a purge leaves;</li><li>#427's `skills_read` and #428's switches per instance entry.</li></ul>Hermes: <ul><li>gateway RSS and start time;</li><li>two homes' gateways side by side (locks, ports);</li><li>#427's `SOUL.md` per home.</li></ul>Results go into this spec. **Hermes: done with PR 5** (§ 7.1) | S | #427, #428 |
| 2 | **Requester key and instance store,** runtime-agnostic, on the fake adapter: `requester_id` and `requester_devices`, records, states, `generation`, locks, the sweep, purge, export, reset, rotation hold and confirm. **Status: library done; wired by 12c PR 6a** behind `[[agents]] isolation = "per_requester"` (`daemon/copies.rs`; the daemon, the task path and the CLI, proven end to end on the fake runtime, `tests/copies_e2e.rs`) | M–L | 1 |
| 3 | **Proxy session map:** a slot per profile token, O22 per instance, Mode 1 pass-through with B's key, a token per Mode 3 attempt (closes #378 M3 and #402 M5). **Done (library):** `Proxy::add_profile`, `set_profile_enabled`, `remove_profile`, `start_session_for`; one payer per proxy (the connector runs one per payer). The connector's per-instance and per-attempt wiring is PRs 4 to 6 and the Mode 3 wiring PR | M | — (parallel with 2) |
| 4 | **OpenClaw instances:** the patch (entries, exact bindings, `rh-none`, per-instance peers and providers), lockdown strip-and-check, per-instance skills and memory switches, `session_key` per instance, contract test. **Status: library done, wired and served (B5j)** (`runtime/openclaw/instances.rs`, `shared_config::verify_with_instances`, `tests/contract_openclaw_instances.rs`); the adapter itself knows the copies since 12c 6a2 B2 (template-aware write, file and live checks, `slots.rs`, nothing written or served before the copies' sync, `[runtime.model]` for copies); its task path is built since 12c 6a2 B3b (`runtime/openclaw/copy_router.rs`, `copy_turns.rs`: the start's one sync for every copy, the copy's own agent, peer, token and session per task, `check_session` before each result, the proxy profile switched around a task by the router), wired in `run_from_config` and served since the lift (12c 6a2 B5j); the real-gateway runs are not recorded on #786: J1 (the pinned OpenClaw) is recorded green on #597 (comment 7376627920); J2 ran red (#597, comment 7377369473; no green J2 is recorded): its causes so far were test-harness issues (the wrapper did not forward five reads; `send_message` named a skill the grants did not list), except the purge leftover in B's task store (#597, comment 7380414273), which is a product privacy bug, with its fix merged (batch 10, #1021, from branch fix/425-purge-wal: an unpair deletes the requester's finished tasks and erases wire text, with log truncation; § 4.4 and § 4.6 match), to be proved by a J2 rerun on a real gateway (stage 8), which is owed; J4 and J5 are pending gates shared with Hermes (J3 is in the Hermes row) | L | 2, 3 |
| 5 | **Hermes instances:** a home and gateway per instance, the pool, ports, guards, idle stop, per-instance `.env` and `SOUL.md`, contract test. **Status: library done, wired and served (B5j)** (`crates/batonly-connector/src/runtime/hermes/instances/`, `tests/contract_hermes_instances.rs`); its task path (a `CopyRouter` over the pool: `ensure_running`, `check_before_turn`, `task_started`, `task_ended`, `forget_waiter`) is wired in `run_from_config` and served since the lift (12c 6a2 B5j); its real-gateway run (J3, real Hermes `b5f15a6d`) ran red, 1 of 6 stages ok (#597, comment 7380408251): the test did not compile after the tip merge (`HermesSetup` needs `neutral_path`), the requester's nonce was cut off by the A2A preamble real Hermes adds (a test-side prompt problem), and the purge left the planted string in B's task store, the same product privacy bug as J2 (#597, comment 7380414273), its fix is merged (batch 10, #1021, from branch fix/425-purge-wal); no green J3 is recorded, a rerun on a head that contains it (stage 6) is owed; J4 and J5 are pending, shared with OpenClaw | L | 2, 3 |
| 6 | **Payer per grant (#405):** both modes from one connector, `--payer`, `--now`, mixed-payer refusal, the switch at an idle point, admission wording | M | 3, 4 or 5 |
| 7 | **Per-grant skill sets** (§ 2.4) | S–M | 4, 5 |
| 8 | **Migration and legacy:** `isolation` per agent, fresh instances for live grants, the legacy record, the rule skipped for `per_requester`, the card sending `per_requester` with `conversation_epoch` and `retention` (the schema, examples and `validate.py` are done in the early S PR), docs (connector.md, grant.md, mvp-decisions S2, threat model) | M | 4, 5, 6 |
| 9 | **Control-API data for #387:** library calls for § 9, then the socket API per #387's design | M | 2, then #387 |
| 10 | **`PolicyBound` trait with `NoPolicy`** (§ 11) at its two call sites. **Status: done: 12c PR 6a calls it** in `publish_grant` under `grant_ops` and at admission after rule 1 (`daemon/copies.rs`) | S | 2 |

The card's `isolation` field (part of PR 8) ships first as its own S PR (decided): the current connector sends `shared`, which is true today with the opt-in. **Done (12c PR 1):** every card the connector signs says `isolation: shared`, with no `conversation_epoch` or `retention`; the schema, examples and `validate.py` cover all three fields.

## 13. Decided 2026-11-19

The owner answered "all recommendations yes". Each former question, with what was decided:

1. **Create at the first grant** (§ 4.3), not lazily at the first task.
2. **Retention:** a revoke purges once the tasks drain (0 days); an expiry keeps the copy 30 days; an unpair purges at once and erases the requester's task results with it (§ 4.4, § 4.6). A is told the dates through the card's `retention` (§ 6.1).
3. **Per-grant skill sets** ship with #425 (§ 2.4): a copy carries only the skills its grant doesn't refuse.
4. **The card's `isolation` field** ships early, before instances, as its own PR (§ 12).
5. **One payer per grant.** Mixed `[1, 2]` grants are refused for new grants; migrated ones keep the payer their card offered (§ 5.1). No per-task payer.
6. **Unpair purges at once,** with no retention (§ 4.6).
7. **Legacy `isolation = "shared"`** stays per agent for one release, hidden in the app (CLI only), then `multiple_requesters` is removed (§ 8).
8. **Every Hermes friend gets their own copy.** The connector refuses a self-run Hermes gateway for this release (#438), so there is no shared exception (§ 3.2).
9. **Mode 1 goes through the local proxy** as a pass-through with B's key, with only the Hermes tools refusal (§ 5.3), as part of #425 (§ 5.4). No instance holds B's key.
10. **Templates stay separate** for Modes 1/2 and Mode 3; one template with two consents comes later.
11. **B-written persona files** in the Modes 1/2 template come later, with their own approval.
12. **Memory stays off** in copies at launch (§ 2.5). Per-copy memory is a later per-agent opt-in; learning across requesters stays off for good.
13. **Guard defaults** as proposed (§ 7.2): 2 GiB free disk (warning at twice that), 1 GiB per copy, 4 running Hermes gateways, 1 GiB free memory per start, 15 min idle stop.
14. **Migration** gives every requester a fresh copy, so A's open conversations restart once, which A is told (§ 6.3, `context_restarted`).
15. **A payer switch** waits until the copy is idle (bounded by the running tasks' wall-clock caps, 4 h by default), with "Switch now" (§ 5.5).
16. **A is told what happens after access ends:** kept until a date after an expiry, purged after a revoke or unpair (§ 4.4, § 6.1).
17. **Waiting for a free copy:** a task may wait in `SUBMITTED` with `waiting_on: "runtime_busy"` and its `waiting_until` deadline, up to `hermes_start_wait_s` (10 minutes), then fails `runtime_unavailable` (§ 7.2).
18. **`grant_outdated`:** a task whose `grant_revision` predates the agent's latest isolation change is `REJECTED`, not resubmittable, with no params; B sends the current grant and card first, and A's user sends it again knowingly (§ 6.1).

### 13.1 Decided by the owner, 24 Nov 2026

Both were open with a default; the owner chose the default for each (for Q2 that is the default, not the recommendation below it) ("Q7 Q8 yes", 24 Nov 2026: the 12c build plan numbered them Q8 and Q7, in that order). They are recorded in [mvp-decisions.md](../mvp-decisions.md).

- **Q1. Mode 1 and Mode 3 in one grant (`[1, 3]`), own devices only. Decided: allowed.** Decision 5 refuses `[1, 2]`; Mode 3A (mode3.md § 14) came after it. Recorded as the default in mvp-decisions (23 Nov). **Recommendation and default:** allow `[1, 3]` (§ 5.1). Mode 3 never runs in the copy, so the copy keeps one payer; Mode 3 is always A's own per-task key; and Mode 3A is one person's two devices. (Had the owner said no, `[1, 3]` would be refused `mixed_payer` like `[1, 2]`.)
- **Q2. Task results at an unpair. Decided 24 Nov 2026: O17 unchanged for the beta (results kept 30 days). Reversed by the owner's #597 decision (3 Dec 2026): an unpair erases them, as the recommendation below said (§ 4.6).** O17 keeps each task's results 30 days for A to re-fetch, but after an unpair A can't re-fetch (B takes A off its allowlist; mvp-decisions, row on B unpairing A). **Recommendation:** an unpair also purges that requester's task-store content and result blobs at once, keeping only audit entries, so "unpair forgets this person" is true in one line. **The earlier default:** O17 unchanged; § 4.4 listed task results as kept 30 days.

## Appendix: review findings on the first draft

| Finding | Addressed in |
| --- | --- |
| Inheriting the shared agent's peer names or bindings breaks routing or identity | § 2.3 (per-instance names, one exact binding, nothing copied, IDs never reused), § 3.1, § 6.3 (no in-place adoption) |
| A rotation racing an instance's creation or teardown | § 4.2 (`grant_ops`, instance lock, `generation`, lock order, race table), § 4.7 (two-phase rotation, `held`) |
| Policy keyed on a vague `requester_id` | § 2.2 (connector-minted, device mapping, re-pairing rules), § 11 |
| Token-boundary wording | § 10.2 (who holds each credential; the model reads none) |
| Orphans after a grant ends or a crash | § 4.4 (token removal retried), § 4.9 (sweep order, namespace rules, timing bounds) |
| Payer change deadline | § 5.5 |
| Hermes per-requester gateways | § 3.2, § 7.2 |

## Appendix: UI/UX review (batonly-ux, 2026-11-19)

| Must-fix | Addressed in |
| --- | --- |
| M1 A told when a conversation starts over | § 6.1 (`conversation_epoch`, `context_restarted`), § 6.3 |
| M2 Event payloads, `seq`, snapshot, missing events | § 9 |
| M3 Every guard a code; `gateways_busy` a state; disk warning first | § 7.2, § 9 |
| M4 Failure codes, skills-tampered event, `ended` and `keep_until` | § 4.1, § 2.4, § 9 |
| M5 Pending payer switch: `applies_by`, `open_tasks`; A's waiting reason | § 5.5, § 5.2, § 6.1 |
| M6 No implicit payer; no A-paid preselect | § 5.1, § 5.2 |
| M7 Migrated `[1, 2]` grants | § 5.1, § 6.3 |
| M8 New skill per grant (now: never widens an existing grant or copy; #44 and F-01 below) | § 2.4 |
| M9 Absent `isolation` means shared; A told once | § 6.1, § 6.2 |
| M10 Bare codes per family; `has_open_tasks` vs `gateways_busy` | § 9 |

Should-add items folded in: display keys and `actions[]` (§ 8), the `guards` snapshot fields (§ 9), `instances.settings` (§ 7.2), the preview shape (§ 9), the disk refusal at pairing (§ 7.2), `isolation_reason` (§ 8, § 9), `instances.migrated` and `kind: legacy` (§ 6.3, § 9), the export result and `orphan_found` (§ 4.8, § 4.9), tombstones and `instances[]` per agent (§ 9). The approval result's `restart_required` and running-task count are in § 2.4; applying an approval per instance at an idle point without a restart waits for #387's live approval.

## Appendix: A-side review (batonly1, 2026-11-19)

| Gap | Addressed in |
| --- | --- |
| `isolation`: one rule (missing is `shared`), what triggers a change, a grant revision and `card.update` per change, the `per_requester` → `shared` flip, Modes 1/2 only, detection from the card | § 6.1, § 6.2 |
| `[1, 2]` grants at migration keep the payer their card offered, re-issued as single-payer, never widened | § 5.1, § 6.3 |
| Resubmissions follow the current revision across a payer switch | § 5.5 |
| What A sees for running, waiting and input-required tasks at migration | § 6.3 |
| Runtime contexts keyed by `(instance_id, context_id)` | § 2.3, § 4.2, § 4.5, § 4.7, § 6.1 |
| Minor: status messages on long waits, cold start retried inside the connector, `--now` message, `ask` skills and plain chat | § 6.1, § 3.2, § 5.5, § 2.4 |

## Appendix: A-side re-review (batonly1, of 414db3e)

| Item | Addressed in |
| --- | --- |
| A task queued under a card with another `isolation` is refused with `grant_outdated`, never run | § 6.1; task-lifecycle.md rule 1b; errors.md |
| B checks the mode before asking A for a key for its own resubmission | § 5.5 |
| `context_restarted` sticky in `Task.metadata`; on the status after an answer at migration; set by the Hermes lost-turn reset; pseudo instance ID `shared` | § 6.1 |
| `waiting_on` an open enum; at most one status message per wait | § 6.1 |
| `conversation_epoch` absent on `shared` and legacy cards; missing means no signal | § 6.1 |
| A-paid `default_mode` never preselected (`AgentSummary.default_mode` keeps its value and is not read for the choice) | § 5.2 |
| `isolation_shared` is a control-API end reason only; first-card and downgrade edge cases | § 6.1, § 6.2 |

## Appendix: independent review of PR #600 (batonly-j)

Applied after rebasing onto #427/#594, #444/#598 and Mode 3A.

| Finding | Addressed in |
| --- | --- |
| F-01 A newly approved skill never widens existing grants: an old copy carries only the skills the grant names `auto` or `ask` (#444, #44) | § 2.4 |
| F-02 Strictest-of over the copy's loaded skills replaces "`ask` gates tasks, not text" | § 2.4, § 5.2 rule 3 |
| F-03 Tasks open at a flip to `shared` end, after the copies are stopped (`FAILED`: `grant_outdated` before start, `interrupted` after, neither resubmittable); no resubmission across the flip | § 6.1; task-lifecycle.md rule 1b |
| F-04 A flip builds fresh shared state; `kind: legacy` is never reattached | § 6.1, § 6.3 step 4 |
| F-05 `retention` covers the copy only; what it doesn't cover is listed (O17 results, except at an unpair, and the rest) | § 4.4, § 6.1, § 10; § 13.1 Q2 |
| F-06 A profile token works only while its copy is `ready` with an open task of its payer; disabled at `suspended`, dropped at purge | § 5.3, § 5.4 |
| F-07 A payer switch starts conversations fresh; the zero-retention check at a switch and at migration | § 5.5, § 6.1 |
| F-08 Hold wording: a held copy is purged only past `keep_until` or with `--force` | § 4.2, § 4.7 step 1 |
| F-09 B's own key rotation is future (#279); the sweep handles old `rh-req-*` entries | § 2.3, § 4.2 |
| F-10 A declined rotation purges, as an unpair | § 4.1, § 4.7 step 4, § 4.9, § 8 |
| F-11 Mode 3 sits outside the copy: `[1, 3]` allowed (decided by the owner 24 Nov), a Mode-3-only grant creates no copy | § 4.3, § 5.1, § 5.2; § 13.1 Q1 |
| F-12 § 6.2 lists what A must do; the first send of `isolation` is not a change; rule 1 "except 1b"; errors.md dash | § 6.1, § 6.2; task-lifecycle.md; errors.md |
