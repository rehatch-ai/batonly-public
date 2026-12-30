//! Shared-profile lockdown: refuse to serve a shared agent that can run
//! commands on, or read and write files of, B's machine.
//!
//! A separate agent or profile only keeps B's private memory out of the
//! prompt. With default tools, the shared agent reads that memory from disk
//! (spike #1: OpenClaw's `exec` returned B's `MEMORY.md` to a peer; spike #2:
//! Hermes's terminal runs as B, in B's home). So before the connector serves
//! an agent to a peer, the runtime adapter (#72, #73) describes the agent's
//! tool configuration as a [`SharedAgentTools`] and calls
//! [`SharedAgentTools::check`]; the connector refuses to start on an error.
//!
//! The connector writes the shared agent's configuration itself (design:
//! connector-written shared profile), so the parsers accept only that
//! template and refuse everything else as enabled or untrusted:
//!
//! Remote execution backends (an SSH sandbox or terminal) are Mode 3, which
//! is Phase 2, so the Phase 1 template refuses them outright;
//! [`is_local_host`] is kept for the Phase 2 checks. In both runtimes any
//! `${...}` substitution and any `$include` key, at any depth, is refused:
//! the checked text must be the text the runtime runs.
//!
//! - **OpenClaw** (spike #1): the shared entry may hold only `workspace`,
//!   `tools`, `skills`, `sandbox`, `model`, `id` and `name`; `skills` (a
//!   list of names, `[]` for none, then with `skills_read` denied) is
//!   mandatory (#427, OC-09). `workspace` must be the
//!   connector's directory, `<absolute path>/batonly-shared/<agent id>`
//!   (on Windows `X:\...\batonly-shared\<agent id>`, plain, never `\\?\`), and
//!   must not overlap another entry's or the default workspace (after
//!   normalising theirs; [`check_openclaw_workspace_on_disk`] repeats the
//!   check on disk at startup, refusing symlinks). `tools.deny`
//!   must contain `group:runtime` (host exec), `group:fs` (host files) and
//!   the owner-only [`OPENCLAW_OWNER_ONLY_DENY`]. `allow` and `alsoAllow`
//!   must be empty everywhere, `tools.elevated` counts as host exec, a
//!   `sandbox` never replaces the deny list: `backend` must be absent,
//!   `mode` absent or `off`, any `ssh` block is refused, `workspaceAccess`
//!   must be `none` and docker bind mounts are refused. Global sections are checked too: the root, `gateway`,
//!   `discovery`, `models`, `agents`, `agents.defaults` and every `tools`
//!   object hold only reviewed keys, and the `gateway` values that decide
//!   who can reach it are reviewed too (`bind` absent or `loopback`,
//!   `auth.mode` absent or `token`, `tailscale.mode` absent or `off`);
//!   `channels.a2a.exposeAgents` must be
//!   exactly the shared agent; no other channel may name it (exactly, or in
//!   any spelling OpenClaw reads as its ID under an agent-selecting key); it
//!   may be bound only to `a2a`,
//!   and no other agent to `a2a` (channel names compared as OpenClaw
//!   normalises them, [`openclaw_channel_id`]); no other entry may use its
//!   `id`. The agent is B's own when it is `main` (or has `id: "main"`), is
//!   marked `default`/`primary`/`system`, or is named by an agent-selection
//!   key; a selection value of another shape is untrusted.
//!   `agents.defaults.heartbeat` may hold only string `agentId` and `every`
//!   (#183), and the shared agent must not be one OpenClaw runs heartbeat
//!   turns on ([`openclaw_heartbeat_agents`]): no unattended turns. From
//!   OpenClaw 2026.11.5 ([`HeartbeatEra::Retired`]) no heartbeat block may
//!   exist at all, and the shared agent must not be the one OpenClaw gives
//!   its default proactive automation. `plugins` must be exactly
//!   memory-core's dreaming switch off and the `deep-research` plugin off
//!   ([`openclaw_plugins_template`], #428, #750): dreaming copies every agent's sessions into its workspace and
//!   promotes them into `MEMORY.md`, which OpenClaw loads into the prompt,
//!   and it has no per-agent switch. `hooks`, if present, must be exactly
//!   the `session-memory` hook off, and the entry's `memory`, if present,
//!   exactly memory search off (the template writes both).
//! - **Hermes** (spike #2): any YAML tag, anchor, alias or `<<` merge key is
//!   refused (Hermes's `PyYAML` reads them differently from this parser),
//!   and so is a control character or a Unicode line break (U+0085,
//!   U+2028, U+2029) anywhere in the text, a comment included: the two
//!   readers do not read them alike ([`yaml_dialect_gap_char`]).
//!   Only `model`, `agent.disabled_toolsets`, `memory`, `terminal`
//!   (`backend: local` only, no `cwd`) and `platform_toolsets` are allowed,
//!   with both memory switches `false`, and no value may contain `$` or
//!   start with `~`. `agent.disabled_toolsets` is read as
//!   an allowlist: every registered toolset (spike #2's 32, or the live list
//!   the adapter passes) that is not disabled must be on
//!   [`HERMES_SAFE_TOOLSETS`], so the terminal toolset is always disabled.
//!   `platform_toolsets` may name no toolset; `model.provider` is
//!   `openrouter` or `custom` and every model value printable ASCII; the
//!   `auxiliary` off switches are required, and so is Hermes's pruning of
//!   ended sessions after the retention period (`sessions.auto_prune: true`,
//!   `sessions.retention_days: 30`, HM-07); `onboarding.seen` holds only
//!   Hermes's known one-time flags.
//!   The default profile is never a shared profile.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::runtime::hermes::profile::{strip_verbatim_str, without_verbatim};
use yaml_rust2::parser::Parser;
use yaml_rust2::{Event, Yaml, YamlLoader};

/// The runtime an agent runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runtime {
    /// OpenClaw.
    OpenClaw,
    /// Hermes Agent.
    Hermes,
}

impl Runtime {
    fn name(self) -> &'static str {
        match self {
            Self::OpenClaw => "OpenClaw",
            Self::Hermes => "Hermes",
        }
    }
}

/// What a shared agent's tool configuration exposes of B's machine.
///
/// Runtime-independent: adapters for other runtimes fill it in themselves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedAgentTools {
    /// The runtime.
    pub runtime: Runtime,
    /// The agent (OpenClaw) or profile (Hermes) name.
    pub agent: String,
    /// The agent is B's own agent or profile, not a separate shared one.
    pub is_owner_agent: bool,
    /// Enabled tools or tool groups that run commands on B's host.
    pub host_exec: Vec<String>,
    /// Enabled tools or tool groups that read or write B's files.
    pub host_files: Vec<String>,
    /// Tools, tool providers or settings the lockdown cannot vouch for
    /// (unreviewed toolsets, MCP servers, allow lists, unknown keys). Any
    /// entry refuses the agent.
    pub untrusted: Vec<String>,
}

/// Why a shared agent must not be served.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("refusing to share {runtime} agent {agent:?}: {}", .problems.join("; "))]
pub struct LockdownError {
    /// Runtime name.
    pub runtime: &'static str,
    /// The agent or profile.
    pub agent: String,
    /// What must change, one entry per problem.
    pub problems: Vec<String>,
}

/// Why a runtime configuration could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// Not valid JSON5 / YAML.
    #[error("cannot parse {runtime} config: {why}")]
    Parse {
        /// Runtime name.
        runtime: &'static str,
        /// Parser message.
        why: String,
    },
    /// The config has no entry for the agent.
    #[error("OpenClaw config has no agents.entries.{0}")]
    AgentNotFound(String),
    /// A field has an unexpected type.
    #[error("{runtime} config: {field} has an unexpected type")]
    Shape {
        /// Runtime name.
        runtime: &'static str,
        /// Dotted path of the field.
        field: String,
    },
}

/// OpenClaw tool names in `group:runtime`, which run commands on the host.
pub const OPENCLAW_RUNTIME_TOOLS: &[&str] = &["exec", "process"];
/// OpenClaw tool names in `group:fs`, which read and write host files.
pub const OPENCLAW_FS_TOOLS: &[&str] = &["read", "write", "edit", "apply_patch", "ls"];
/// Owner-only OpenClaw tools and groups the template also denies, so they
/// stay off even if an A2A peer were ever treated as the owner
/// (`senderIsOwner`): automation (`cron`, `gateway`) and nodes (`nodes`,
/// which reaches `system.run` on paired devices).
pub const OPENCLAW_OWNER_ONLY_DENY: &[&str] = &[
    "group:automation",
    "group:nodes",
    "cron",
    "gateway",
    "nodes",
];
/// Every other tool in OpenClaw 2026.11.3's and 2026.11.5's catalogs, and
/// the two tools 2026.11.10 added
/// (`gateway call tools.catalog`), denied by name. Group entries are not enough: catalog
/// groups and policy groups differ (`transcripts`, listed under media,
/// stayed available with `group:media` denied), and bundled plugin tools
/// sit outside every core group (spike #72: `file_fetch`, `dir_list`,
/// `dir_fetch` and `file_write` reach paired devices and are not owner-only;
/// a peer could call `sessions` `assign_owner`; `memory_search` and
/// `transcripts` read stored notes). The adapter's readiness check fails on
/// any tool the live catalog lists that is neither here nor in
/// [`OPENCLAW_PEER_ALLOWED_TOOLS`].
pub const OPENCLAW_REVIEWED_DENY: &[&str] = &[
    // core: files, runtime, web, memory
    "ls",
    "read",
    "write",
    "edit",
    "apply_patch",
    "exec",
    "process",
    "code_execution",
    "secrets",
    "web_search",
    "web_fetch",
    "x_search",
    "memory_search",
    "memory_get",
    // core: sessions and conversations
    "presence",
    "sessions",
    "sessions_list",
    "sessions_history",
    "sessions_search",
    "conversations_list",
    "conversations_send",
    "conversations_turn",
    "sessions_send",
    "sessions_spawn",
    "github_identity_status",
    "github_publish",
    "agents_wait",
    "sessions_yield",
    "subagents",
    "session_status",
    "suggest_task",
    "dismiss_task",
    // core: UI, messaging, automation, nodes
    "browser",
    "screen",
    "theme",
    "dashboard",
    "terminal",
    "portal",
    "canvas",
    "show_widget",
    "message",
    "heartbeat_respond",
    "automations",
    "plugins",
    "openclaw",
    "computer",
    "mobile_ui",
    // core: agents and media
    "decision_evaluate",
    "agents_list",
    "get_goal",
    "create_goal",
    "update_goal",
    "progress_card",
    "ask_user",
    "skill_workshop",
    "skills_search",
    "view_image",
    "image_generate",
    "music_generate",
    "video_generate",
    "transcripts",
    "tts",
    "pdf",
    // bundled plugins: file-transfer, memory-core, ollama, talk-voice
    "dir_fetch",
    "dir_list",
    "file_fetch",
    "file_write",
    "intent",
    "node_inference",
    "talk_voice",
    // new in OpenClaw 2026.11.5 (unknown names are harmless to 2026.11.3):
    // `sessions_create` starts an independent session that can run work
    // (as `sessions_spawn`); `github_read` and `github_search` call the
    // GitHub API from B's host with B's configured GitHub identity
    // (`prepareGitHubReaderIdentity`: the agent's, else the system one);
    // `personal_instructions` edits the requesting user's personal
    // instructions, offered only when the gateway has several user
    // identities (`personalInstructionsEnabled`), so absent from the
    // contract's live catalog
    "sessions_create",
    "github_read",
    "github_search",
    "personal_instructions",
    // new in OpenClaw 2026.11.10 (#750; unknown names are harmless to
    // older releases). Reviewed from the published package; the release as
    // a whole is NOT reviewed and stays outside the reviewed range.
    // `skill_library` (core) authors skills in the requesting person's
    // personal skill library, kept in OpenClaw's own state: create,
    // update (`SKILL.md` and up to 32 support files, which may be marked
    // executable), share, unshare, transfer, remove, rollback, and
    // `activate`, which attaches a skill to the current session. It is
    // persistent instructions and files outside the shared workspace that
    // later sessions load. The catalog lists it always; OpenClaw puts it
    // in a turn's tool set only when an authenticated user profile sent
    // the turn (`canPrepareSkillAuthoring`), so a session without one does
    // not show whether the deny entry is what keeps it out. Its config
    // migration
    // (`skillLibraryToolSplit`) appends `skill_library` to every tool
    // policy list that names `skill_workshop` on OpenClaw's next config
    // write; with the name already here that changes nothing in the
    // template.
    // `deep_research` (bundled `deep-research` plugin, on by default)
    // starts research jobs: model calls on the agent's configured model
    // and credentials (up to 30 a job, token totals "not a hard token or
    // dollar budget"), web searches and fetches (up to 20 and 40), or
    // Google's managed research service when B configured it (provider
    // billing and storage). Jobs and results are kept for seven days and
    // resumed by a gateway service after a restart.
    "skill_library",
    "deep_research",
];
/// Tools a shared OpenClaw agent may keep: the catalog controls and
/// `skills_read`.
///
/// The catalog controls: OpenClaw 2026.11.3 offers them even when they are
/// denied by name (checked live, #107 re-check), so denying them would only
/// look safer. They reach the policy-filtered catalog alone: under the
/// template, `dispatch_action` answers "Unknown tool id" for every denied
/// tool (`openclaw_live.rs` asserts it, evidence in
/// `spikes/72-sender-owner/evidence/`).
///
/// `skills_read` (#427): loads one skill's `SKILL.md` by exact name from
/// the agent's eligible catalog (`readInstalledSkill`), which the entry's
/// mandatory `skills` list filters to the skills B approved
/// ([`crate::shared_skills`]); it "does not execute the skill or grant
/// additional tool permissions", and with no eligible skill OpenClaw does
/// not create it. `skills_search` and `skill_workshop` stay denied, and
/// the shared agent's workshop directory must be empty
/// ([`crate::shared_skills::check_openclaw_workshop`]).
pub const OPENCLAW_PEER_ALLOWED_TOOLS: &[&str] = &[
    "tool_search",
    "tool_describe",
    "dispatch_action",
    "skills_read",
];
/// The shared-entry skill tools the lockdown lets through when the entry
/// lists its skills (`skills`): see [`OPENCLAW_PEER_ALLOWED_TOOLS`].
pub const OPENCLAW_SKILL_READ_TOOL: &str = "skills_read";
/// The directory the connector creates shared OpenClaw workspaces in: the
/// shared agent's `workspace` is `<absolute path>/batonly-shared/<agent id>`.
pub const OPENCLAW_SHARED_WORKSPACE_DIR: &str = "batonly-shared";

/// OpenClaw's memory plugin, whose "dreaming" (#428) is on by default
/// (2026.11.3 `resolveMemoryDreamingConfig`: `dreaming.enabled ?? true`).
/// Its nightly sweep runs over the workspace of **every** configured agent
/// (`resolveMemoryDreamingWorkspaces`, `listAgentIds`): it copies each
/// agent's session transcripts, peer turns included, into
/// `<workspace>/memory/.dreams/session-corpus/<day>.txt`, writes
/// `memory/dreaming/`, `DREAMS.md`, and promotes into `MEMORY.md`, a
/// bootstrap file OpenClaw loads into every later prompt. There is no
/// per-agent switch, so the template turns it off for the whole gateway.
pub const OPENCLAW_MEMORY_PLUGIN: &str = "memory-core";

/// OpenClaw's bundled `deep-research` plugin (2026.11.10, `enabledByDefault`,
/// `activation.onStartup`; absent from 2026.11.3). Its `deep_research` tool
/// is denied to every requester by name, but the plugin also starts at
/// gateway start and resumes its stored jobs (kept seven days) after a
/// restart, so the template turns the plugin itself off for the whole
/// gateway (#750): `plugins.entries.deep-research` exactly `{enabled:
/// false}`. That is also what OpenClaw reads as an intentional disable
/// marker: on a release without the plugin (2026.11.3,
/// `hasIntentionalDisableMarker` in the config validation) the entry is
/// accepted without a "plugin not found" warning, and it changes nothing.
pub const OPENCLAW_DEEP_RESEARCH_PLUGIN: &str = "deep-research";

/// OpenClaw's bundled `session-memory` hook: on `/new`, `/reset` and a
/// session's automatic reset it writes the last messages of the session to
/// `<workspace>/memory/<day>-<time>.md`. It loads when B's config enables
/// it or when any hook install is recorded in OpenClaw's state database
/// (`hooks.internal.installs`, which the config does not show), so the
/// template disables it by name (`hooks.internal.entries.session-memory.
/// enabled: false`, which wins over an install record, 2026.11.3
/// `resolveHookEnableState`).
pub const OPENCLAW_SESSION_MEMORY_HOOK: &str = "session-memory";

/// The `plugins` section of the template: exactly memory-core's dreaming
/// off (#428) and the `deep-research` plugin off ([`OPENCLAW_DEEP_RESEARCH_PLUGIN`],
/// #750). Nothing else is allowed under `plugins`: a `slots.memory`
/// would move dreaming to another plugin's config. The seemingly safer
/// `entries.memory-core.enabled: false` or `slots.memory: "none"` are not
/// accepted either: they stop the plugin from loading, and only the loaded
/// plugin removes its managed dreaming automation (2026.11.3
/// `reconcileShortTermDreamingCronJob`), which then keeps firing unattended
/// turns.
#[must_use]
pub fn openclaw_plugins_template() -> Value {
    serde_json::json!({
        "entries": {
            OPENCLAW_MEMORY_PLUGIN: { "config": { "dreaming": { "enabled": false } } },
            OPENCLAW_DEEP_RESEARCH_PLUGIN: { "enabled": false }
        }
    })
}

/// The `hooks` section of the template: exactly the `session-memory` hook
/// off ([`OPENCLAW_SESSION_MEMORY_HOOK`]). An entry with `enabled: false`
/// does not by itself turn OpenClaw's internal hooks on.
#[must_use]
pub fn openclaw_hooks_template() -> Value {
    serde_json::json!({
        "internal": { "entries": { OPENCLAW_SESSION_MEMORY_HOOK: { "enabled": false } } }
    })
}

/// The shared agent's (and each Mode 3 slot's) `memory` in the template:
/// memory search off for that agent (2026.11.3
/// `resolveMemorySearchIndexConfig`: `agents.entries.<id>.memory.search.
/// enabled`, default on). With it on, OpenClaw indexes the agent's sessions
/// (`rememberAcrossConversations` defaults to on) into its memory index.
#[must_use]
pub fn openclaw_entry_memory_template() -> Value {
    serde_json::json!({ "search": { "enabled": false } })
}

/// The dotted paths at which `got` differs from `want`: keys `got` has and
/// `want` does not, and values that differ (a key `want` has and `got`
/// lacks is named too).
fn differing_paths(want: &Value, got: &Value, at: &str, out: &mut Vec<String>) {
    match (want, got) {
        (Value::Object(w), Value::Object(g)) => {
            for (k, gv) in g {
                let p = format!("{at}.{k}");
                match w.get(k) {
                    Some(wv) => differing_paths(wv, gv, &p, out),
                    None => out.push(p),
                }
            }
            for k in w.keys().filter(|k| !g.contains_key(*k)) {
                out.push(format!("{at}.{k}"));
            }
        }
        (w, g) if w == g => {}
        _ => out.push(at.to_owned()),
    }
}

/// Why the `deep-research` plugin must be off, for the refusal.
const DEEP_RESEARCH_ON: &str = "OpenClaw's deep-research plugin is not switched off: it starts with the gateway and resumes its stored research jobs, which call the agent's model and credentials and the web (plugins.entries.deep-research must be exactly {enabled: false}; the connector writes it at start)";

/// What, if anything, in `root` (an OpenClaw config) leaves memory-core's
/// dreaming on or able to come back (#428): `plugins` must be exactly
/// [`openclaw_plugins_template`]. `None` when it is; otherwise the problem,
/// naming the keys and what B can do.
#[must_use]
pub fn openclaw_dreaming_problem(root: &Value) -> Option<String> {
    let want = openclaw_plugins_template();
    let got = plugins_judged(root.get("plugins"));
    if got == want {
        return None;
    }
    let off = got
        .pointer(&format!(
            "/entries/{OPENCLAW_MEMORY_PLUGIN}/config/dreaming/enabled"
        ))
        .is_some_and(|v| *v == Value::Bool(false));
    if !off {
        return Some(
            "OpenClaw memory dreaming is on: it copies every session of the shared agent into its workspace and promotes it into MEMORY.md (plugins.entries.memory-core.config.dreaming.enabled must be false; the connector writes it at start)".to_owned(),
        );
    }
    let research_off = got
        .pointer(&format!("/entries/{OPENCLAW_DEEP_RESEARCH_PLUGIN}"))
        .is_some_and(|v| *v == want["entries"][OPENCLAW_DEEP_RESEARCH_PLUGIN]);
    if !research_off {
        return Some(DEEP_RESEARCH_ON.to_owned());
    }
    let mut extra = Vec::new();
    differing_paths(&want, &got, "plugins", &mut extra);
    Some(format!(
        "{} not allowed: with a shared agent, plugins must be exactly memory-core's dreaming switch off and the deep-research plugin off, {{entries: {{\"memory-core\": {{config: {{dreaming: {{enabled: false}}}}}}, \"deep-research\": {{enabled: false}}}}}} (remove each with `openclaw config unset <path>`; a plugin that setting was for must also be uninstalled, `openclaw plugins uninstall <id>`: openclaw_plugins_installed; or run the shared agent on its own OpenClaw gateway)",
        extra.join(", ")
    ))
}

/// What, if anything, in `root` leaves the `session-memory` hook able to
/// write session text into the workspace: `hooks`, when present, must be
/// exactly [`openclaw_hooks_template`]; `required` refuses it absent too.
#[must_use]
pub fn openclaw_hooks_problem(root: &Value, required: bool) -> Option<String> {
    let want = openclaw_hooks_template();
    match root.get("hooks") {
        None | Some(Value::Null) if !required => None,
        Some(h) if *h == want => None,
        None | Some(Value::Null) => Some(
            "OpenClaw's session-memory hook is not disabled (hooks.internal.entries.session-memory.enabled must be false; the connector writes it at start)".to_owned(),
        ),
        Some(h) => {
            let mut extra = Vec::new();
            differing_paths(&want, h, "hooks", &mut extra);
            Some(format!(
                "{} not allowed: with a shared agent, hooks must be exactly {{internal: {{entries: {{\"session-memory\": {{enabled: false}}}}}}}} (hooks run code in the gateway and the session-memory hook writes session text into the workspace; remove the others, or run the shared agent on its own OpenClaw gateway)",
                extra.join(", ")
            ))
        }
    }
}

/// `root` (B's OpenClaw config) with the three switches every start's
/// write sets (`shared_config::dreaming_off`): memory-core's dreaming
/// switch, the `deep-research` entry and the `session-memory` hook's entry,
/// each exactly `{enabled: false}`, set as `config patch` sets them (an
/// object on the way that is not one is replaced). Nothing else changes.
/// [`openclaw_kept_settings_problems`] judges with it, and so does the
/// doctor's Lockdown line while no connector runs (C105, #1851): put-back
/// (C61) takes the switches back when sharing stops and leaves the shared
/// agent's entry, and the next start writes them again before its own
/// check.
#[must_use]
pub fn openclaw_with_start_switches(root: &Value) -> Value {
    let mut after = root.clone();
    let set = |v: &mut Value, path: &[&str], to: Value| {
        let mut at = v;
        for k in path {
            if !at.is_object() {
                *at = Value::Object(serde_json::Map::new());
            }
            let Value::Object(o) = at else { return };
            at = o.entry((*k).to_owned()).or_insert(Value::Null);
        }
        *at = to;
    };
    let off = serde_json::json!({ "enabled": false });
    set(
        &mut after,
        &[
            "plugins",
            "entries",
            OPENCLAW_MEMORY_PLUGIN,
            "config",
            "dreaming",
        ],
        off.clone(),
    );
    set(
        &mut after,
        &["plugins", "entries", OPENCLAW_DEEP_RESEARCH_PLUGIN],
        off.clone(),
    );
    set(
        &mut after,
        &["hooks", "internal", "entries", OPENCLAW_SESSION_MEMORY_HOOK],
        off,
    );
    after
}

/// `root` (B's OpenClaw config) with what the connector's write sets
/// ([`openclaw_kept_settings_problems`]): its switches under `plugins` and
/// `hooks` set ([`openclaw_with_start_switches`]), and what it writes whole
/// taken out.
fn openclaw_as_written(root: &Value, agent_id: &str) -> Value {
    let mut after = openclaw_with_start_switches(root);
    // The write sets `tools.agentToAgent.allow`, replacing a `tools` or
    // `tools.agentToAgent` that is not an object.
    for ptr in ["/tools", "/tools/agentToAgent"] {
        if let Some(v) = after.pointer_mut(ptr).filter(|v| !v.is_object()) {
            *v = Value::Object(serde_json::Map::new());
        }
    }
    // What the write sets whole is not B's to keep.
    for (parent, key) in [
        ("/agents/entries", agent_id),
        ("/channels", "a2a"),
        ("/tools/agentToAgent", "allow"),
    ] {
        if let Some(o) = after.pointer_mut(parent).and_then(Value::as_object_mut) {
            o.remove(key);
        }
    }
    // The lookup tool's `mcp` (C62) is the connector's to write or remove,
    // when it holds that server alone ([`openclaw_mcp_is_batonly`]).
    if openclaw_mcp_is_batonly(after.get("mcp"))
        && let Some(o) = after.as_object_mut()
    {
        o.remove("mcp");
    }
    after
}

/// Whether OpenClaw's `mcp` section is absent, or holds Batonly's lookup
/// server and nothing else (whatever that server's own values): the
/// connector writes it whole, or removes it, as the agent's lookups say
/// (C62). Any other `mcp` is B's own, which the connector never changes
/// and the lockdown refuses.
#[must_use]
pub fn openclaw_mcp_is_batonly(mcp: Option<&Value>) -> bool {
    match mcp {
        None | Some(Value::Null) => true,
        Some(Value::Object(m)) => {
            m.keys().all(|k| k == "servers")
                && m.get("servers")
                    .and_then(Value::as_object)
                    .is_some_and(|s| s.len() == 1 && s.contains_key(crate::lookup::give::SERVER))
        }
        Some(_) => false,
    }
}

/// What of B's OpenClaw config the lockdown refuses and the connector's
/// write leaves as it is (#1495): the gateway-wide settings, judged on
/// `root` as the write leaves it, before anything is written. The write
/// sets only memory-core's dreaming switch, the `deep-research` entry and
/// the `session-memory` hook's entry under `plugins` and `hooks`, and
/// writes the shared agent's entry, `channels.a2a` and
/// `tools.agentToAgent.allow` whole; everything else stays B's. So a
/// refusal here is one the connector would reach only after changing B's
/// config, and the connector, `connector doctor` and the app's check (which
/// runs the doctor) all run this before. Empty when nothing is refused.
///
/// Covered: `$include` and `${...}` anywhere, the top-level keys and
/// those of `agents` and `agents.defaults`, `plugins`
/// and `hooks` beyond the template's switches, `gateway`, `discovery` and
/// `models`, the global `tools` (the shared agent's sessions and
/// sub-agents included) and `agents.defaults`' `tools` and `sandbox`. The
/// shared agent's own entry, the channels and the bindings are the
/// connector's to write and are checked after it, as before.
#[must_use]
pub fn openclaw_kept_settings_problems(
    root: &Value,
    agent_id: &str,
    profile: GlobalToolsProfile,
) -> KeptSettings {
    let after = openclaw_as_written(root, agent_id);
    let mut out = KeptSettings::default();
    let mut u = Vec::new();
    json_indirection(&after, "", &mut u);
    keys_in(Some(&after), OPENCLAW_ROOT_KEYS, "", &mut u);
    // B's own MCP servers (C62: only the lookup tool's, which the write
    // sets or removes, is taken out above).
    if after.get("mcp").is_some_and(|m| !m.is_null()) {
        u.push(
            "mcp (MCP servers; only Batonly's own lookup tool, and only with the agent's lookups on)"
                .to_owned(),
        );
    }
    // `agents` and `agents.defaults`: only reviewed keys (`openclaw_owner`;
    // which agent a selection key names is judged after the write).
    let agents = after.get("agents");
    let known = |keys: &[&'static str]| -> Vec<&'static str> {
        keys.iter()
            .chain(OPENCLAW_SELECTION_KEYS)
            .copied()
            .collect()
    };
    match agents {
        None | Some(Value::Null) => {}
        Some(a @ Value::Object(_)) => {
            keys_in(Some(a), &known(OPENCLAW_AGENTS_KEYS), "agents.", &mut u);
            keys_in(
                a.get("defaults"),
                &known(OPENCLAW_DEFAULTS_KEYS),
                "agents.defaults.",
                &mut u,
            );
        }
        Some(_) => u.push("agents".to_owned()),
    }
    for p in u.drain(..) {
        out.push_named(p);
    }
    let sections = [
        (
            openclaw_dreaming_problem(&after),
            openclaw_plugins_template(),
            "plugins",
        ),
        (
            openclaw_hooks_problem(&after, false),
            openclaw_hooks_template(),
            "hooks",
        ),
    ];
    for (problem, want, key) in &sections {
        if let Some(p) = problem {
            let mut extra = Vec::new();
            let got = if *key == "plugins" {
                plugins_judged(after.get("plugins"))
            } else {
                after.get(*key).cloned().unwrap_or(Value::Null)
            };
            differing_paths(want, &got, key, &mut extra);
            out.push(extra, p.clone());
        }
    }
    // The rest of the global sections (`openclaw_globals` words the two
    // above again: taken once).
    openclaw_globals(&after, &mut u);
    u.retain(|p| !sections.iter().any(|(s, _, _)| s.as_ref() == Some(p)));
    if let Err(e) = openclaw_global_tools(&after, agent_id, profile, &mut u) {
        out.push(vec!["tools".to_owned()], e.to_string());
    }
    let defaults = after.pointer("/agents/defaults");
    if let Err(e) = openclaw_tools(
        defaults.and_then(|d| d.get("tools")),
        "agents.defaults.tools.",
        &mut u,
    ) {
        out.push(vec!["agents.defaults.tools".to_owned()], e.to_string());
    }
    if let Some(s) = defaults.and_then(|d| d.get("sandbox")) {
        openclaw_sandbox(s, "agents.defaults.sandbox.", &mut u);
    }
    for p in u {
        out.push_named(p);
    }
    out
}

/// The shared agent's own tool profile (C70, #1517): pinned in its entry
/// (`agents.entries.<shared>.tools.profile`), so OpenClaw never reads B's
/// global `tools.profile` for it (2026.11.3 `resolveEffectiveToolPolicy`:
/// `agentTools?.profile ?? globalTools?.profile`, the agent's own wins
/// whole, nothing of the global one merged). `"coding"` is the narrowest
/// built-in profile that keeps `skills_read` (`"minimal"` and
/// `"messaging"` drop it). It is not narrow by itself: on 2026.11.3 it
/// allows most core tools (files, shell, network, memory, sessions,
/// automation, UI, agent and media tools among them), and also
/// `bundle-mcp`, so tools from MCP servers (registered as plugin tools of
/// `bundle-mcp`) pass the profile too. The profile is not what holds those
/// back. Every core tool it allows that the shared agent must not have
/// stays denied by name. An MCP server cannot be set on that gateway: a
/// top-level `mcp` key is refused (not in `OPENCLAW_ROOT_KEYS`), and the
/// live check refuses any third-party plugin (`plugins.list`). Behind
/// that, the `tools.effective` check in `check_live_tools`
/// (`runtime/openclaw/mod.rs`) refuses any tool left to a peer session
/// that is neither denied nor on [`OPENCLAW_PEER_ALLOWED_TOOLS`]; it sees
/// an MCP tool only once a session's run has found it, and the catalog
/// check (`tools.catalog`) does not list MCP tools at all. A deny still
/// wins over the profile (the contract suite pins both). Which value is
/// pinned belongs to this issue's security review.
pub const OPENCLAW_SHARED_TOOLS_PROFILE: &str = "coding";

/// The only global `tools.profile` the lockdown can accept (C70): exactly
/// the string a fresh `openclaw onboard` writes. Any other value or shape
/// stays refused, as before C70.
pub const OPENCLAW_ACCEPTED_GLOBAL_TOOLS_PROFILE: &str = "full";

/// Whether B's global `tools.profile` may stay (C70, #1517): only when the
/// shared agent's own pinned profile is known to win over it, which the
/// contract suite proves on the reviewed OpenClaw releases only. So it is
/// [`Self::Accepted`] only when every version given (the installed
/// program's and the running gateway's) is known and a reviewed release
/// ([`crate::runtime::openclaw::unreviewed_version`]: the reviewed range,
/// the same one that decides what is served without the opt-in, not a
/// second list). An unknown, newer, older or unreadable version, or none
/// given, is [`Self::Refused`]: today's refusal, and with it the button of
/// #1516.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GlobalToolsProfile {
    /// The global `tools.profile` is refused (any value).
    #[default]
    Refused,
    /// The global `tools.profile` is accepted when it is exactly
    /// [`OPENCLAW_ACCEPTED_GLOBAL_TOOLS_PROFILE`].
    Accepted,
}

impl GlobalToolsProfile {
    /// The rule for the OpenClaw versions that touch the config: the
    /// installed program's (`openclaw --version`) and the running
    /// gateway's (`status`). [`Self::Accepted`] only when there is at least
    /// one, and every one is known and a reviewed release.
    #[must_use]
    pub fn of(versions: &[Option<&str>]) -> Self {
        let reviewed = |v: Option<&str>| {
            v.is_some_and(|v| crate::runtime::openclaw::unreviewed_version(v).is_none())
        };
        if !versions.is_empty() && versions.iter().copied().all(reviewed) {
            Self::Accepted
        } else {
            Self::Refused
        }
    }
}

/// Why the gateway may not run `live`'s global `tools.profile` under `rule`
/// ([`GlobalToolsProfile`], C70), or `None`: absent, or exactly
/// [`OPENCLAW_ACCEPTED_GLOBAL_TOOLS_PROFILE`] on a reviewed release. The
/// live check runs it with the versions it has just read, so a gateway that
/// restarts on a release outside the reviewed range (served with B's
/// opt-in) is refused on B's profile as before C70.
#[must_use]
pub fn openclaw_live_global_profile_problem(
    live: &Value,
    rule: GlobalToolsProfile,
) -> Option<String> {
    let profile = live.pointer("/tools/profile")?;
    if rule == GlobalToolsProfile::Accepted
        && profile.as_str() == Some(OPENCLAW_ACCEPTED_GLOBAL_TOOLS_PROFILE)
    {
        return None;
    }
    Some(format!(
        "the gateway runs tools.profile {profile}: B's global tool profile is accepted only as \"{OPENCLAW_ACCEPTED_GLOBAL_TOOLS_PROFILE}\" on a reviewed OpenClaw release (the installed program and the running gateway)"
    ))
}

/// Why the shared entry's own `tools.profile` is not the pinned
/// [`OPENCLAW_SHARED_TOOLS_PROFILE`], or `None` when it is (C70). Absent
/// counts as wrong: without it the entry would take B's global one.
fn openclaw_entry_profile_problem(tools: Option<&Value>, scope: &str) -> Option<String> {
    match tools.and_then(|t| t.get("profile")) {
        Some(Value::String(p)) if p == OPENCLAW_SHARED_TOOLS_PROFILE => None,
        _ => Some(format!(
            "{scope}profile must be \"{OPENCLAW_SHARED_TOOLS_PROFILE}\" (the shared agent's own tool profile, so B's global one never applies to it)"
        )),
    }
}

/// A setting OpenClaw's own setup writes that the lockdown refuses and the
/// app (or `batonly connector remove-openclaw-settings`) may remove after
/// B's yes (#1516): its dotted name, and the one value it may be removed
/// with, exactly as OpenClaw's setup writes it. Any other value is B's own
/// and gets no button.
#[derive(Debug, Clone, Copy)]
pub struct RemovableSetting {
    /// The dotted name, as the refusal names it (`plugins.entries.codex`).
    pub name: &'static str,
    /// The value OpenClaw's setup writes, the only one removed.
    pub setup_value: fn() -> Value,
}

/// The settings OpenClaw's own setup writes that the lockdown refuses and
/// the app may remove after B's yes (#1516): the one list the check, the
/// removal, the doctor's fix line, the app's start error and its check
/// words all go by (`checkWords.ts` `REMOVABLE_SETTINGS` is held to it by
/// a test), sorted by name. Each is removed only in its setup shape:
///
/// - `plugins.entries.codex`: onboard's [`openclaw_onboard_plugin_entry`],
///   and only while Codex is not installed, which the caller checks (an
///   installed Codex runs without its entry);
/// - `skills.install`: exactly `{"nodeManager": "npm"}`, what a
///   non-interactive `openclaw onboard` (2026.11.3,
///   `applyNonInteractiveSkillsConfig`) always writes unless run with
///   `--skip-skills`, and the interactive one when a skill it installs
///   needs Node. `"npm"` is also OpenClaw's default when the key is absent
///   (`resolveSkillsInstallPreferences`), so removing it changes nothing;
/// - `tools.profile`: exactly `"full"`, onboard's value (removing a
///   narrower profile would widen B's own agents' tools); refused, and so
///   offered, only outside the reviewed releases (C70).
pub const OPENCLAW_REMOVABLE_SETTINGS: [RemovableSetting; 3] = [
    RemovableSetting {
        name: "plugins.entries.codex",
        setup_value: openclaw_onboard_plugin_entry,
    },
    RemovableSetting {
        name: "skills.install",
        setup_value: openclaw_onboard_skills_install,
    },
    RemovableSetting {
        name: "tools.profile",
        setup_value: openclaw_onboard_tools_profile,
    },
];

/// The names of [`OPENCLAW_REMOVABLE_SETTINGS`], in its order.
pub fn openclaw_removable_names() -> impl Iterator<Item = &'static str> {
    OPENCLAW_REMOVABLE_SETTINGS.iter().map(|s| s.name)
}

/// The refused settings in `kept.settings` that are in
/// [`OPENCLAW_REMOVABLE_SETTINGS`] with their setup value in `root`, in
/// `kept.settings` order. Empty when none is; the subset the app may remove
/// once any other refused settings are gone (message only: removal still
/// requires [`openclaw_removable_settings`]).
#[must_use]
pub fn openclaw_removable_among(root: &Value, kept: &KeptSettings) -> Vec<String> {
    kept.settings
        .iter()
        .filter(|s| {
            OPENCLAW_REMOVABLE_SETTINGS.iter().any(|r| {
                r.name == s.as_str()
                    && s.split('.')
                        .try_fold(root, |v, p| v.get(p))
                        .is_some_and(|v| *v == (r.setup_value)())
            })
        })
        .cloned()
        .collect()
}

/// The refused settings when every one is in [`OPENCLAW_REMOVABLE_SETTINGS`]
/// with its setup value in `root`, so the app may offer to remove them;
/// `None` when nothing is refused or anything else is.
#[must_use]
pub fn openclaw_removable_settings(root: &Value, kept: &KeptSettings) -> Option<Vec<String>> {
    let removable = openclaw_removable_among(root, kept);
    (!kept.settings.is_empty() && removable.len() == kept.settings.len()).then_some(removable)
}

/// [`openclaw_kept_settings_problems`]: the settings refused, by dotted
/// name, and the lockdown's text for each refusal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeptSettings {
    /// The dotted names, in order, each once (`plugins.entries.codex`,
    /// `wizard`, `tools.profile`).
    pub settings: Vec<String>,
    /// The lockdown's refusals, as it words them after a write.
    pub problems: Vec<String>,
}

impl KeptSettings {
    /// Nothing refused.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.problems.is_empty()
    }

    /// The plugin IDs of the refused `plugins.entries.<id>` settings
    /// (`anthropic`, `codex`), in order, each once.
    #[must_use]
    pub fn plugins(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for s in &self.settings {
            if let Some(id) = s
                .strip_prefix("plugins.entries.")
                .map(|r| r.split('.').next().unwrap_or(r))
                .filter(|id| !out.contains(id))
            {
                out.push(id);
            }
        }
        out
    }

    /// The refusal as one line: every setting and why.
    #[must_use]
    pub fn text(&self) -> String {
        self.problems.join("; ")
    }

    fn push(&mut self, names: Vec<String>, problem: String) {
        for n in names {
            if !self.settings.contains(&n) {
                self.settings.push(n);
            }
        }
        self.problems.push(problem);
    }

    /// A refusal that starts with the setting's dotted name (the
    /// lockdown's `keys_in` form, `(global) ` dropped).
    fn push_named(&mut self, problem: String) {
        let name = problem
            .trim_start_matches("(global) ")
            .split([' ', ','])
            .next()
            .unwrap_or_default()
            .to_owned();
        self.push(vec![name], problem);
    }
}

/// The live-config form of [`openclaw_dreaming_problem`] and
/// [`openclaw_hooks_problem`]: OpenClaw adds an empty entry for every
/// installed plugin in its runtime config, so only what decides is
/// compared: `plugins.slots.memory` absent or exactly `memory-core`,
/// memory-core's `dreaming.enabled` exactly `false`, and the
/// `session-memory` hook's `enabled` exactly `false`.
#[must_use]
pub fn openclaw_live_dreaming_problem(live: &Value) -> Option<String> {
    match live.pointer("/plugins/slots/memory") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) if s == OPENCLAW_MEMORY_PLUGIN => {}
        Some(other) => {
            return Some(format!(
                "the gateway runs plugins.slots.memory {other} (must be absent or \"memory-core\")"
            ));
        }
    }
    let off = |ptr: String| live.pointer(&ptr).is_some_and(|v| *v == Value::Bool(false));
    if !off(format!(
        "/plugins/entries/{OPENCLAW_MEMORY_PLUGIN}/config/dreaming/enabled"
    )) {
        return Some("the gateway runs OpenClaw memory dreaming on (plugins.entries.memory-core.config.dreaming.enabled must be false)".to_owned());
    }
    if !off(format!(
        "/plugins/entries/{OPENCLAW_DEEP_RESEARCH_PLUGIN}/enabled"
    )) {
        return Some(
            "the gateway runs OpenClaw's deep-research plugin (plugins.entries.deep-research.enabled must be false)".to_owned(),
        );
    }
    if !off(format!(
        "/hooks/internal/entries/{OPENCLAW_SESSION_MEMORY_HOOK}/enabled"
    )) {
        return Some("the gateway runs OpenClaw's session-memory hook (hooks.internal.entries.session-memory.enabled must be false)".to_owned());
    }
    None
}

/// What OpenClaw's memory dreaming (and its `session-memory` hook and
/// repair tools) leave in an agent's workspace (#428), relative to it:
/// `memory/` (the session corpus in `memory/.dreams/`, the phase reports in
/// `memory/dreaming/`, daily and session notes), `DREAMS.md`, `MEMORY.md`,
/// its legacy spelling `memory.md`, and the archives `openclaw doctor`
/// makes of them under `.openclaw-repair/`. In a Batonly-owned workspace
/// nothing else writes them (the shared agent has no file tools, and the
/// template turns dreaming and the hook off), so the connector removes them
/// at start ([`purge_openclaw_dreaming`]) and refuses them afterwards
/// ([`check_openclaw_workspace_on_disk`]). The workspace's `.git` stays:
/// OpenClaw `git init`s a new workspace so that the prompt's `repo=` names
/// it rather than a repository around it (R7), and nothing in OpenClaw
/// commits to it.
pub const OPENCLAW_DREAMING_ARTEFACTS: &[&str] = &[
    "memory",
    "DREAMS.md",
    "MEMORY.md",
    "memory.md",
    ".openclaw-repair/dreaming",
    ".openclaw-repair/root-memory",
];

/// Run `op`, retrying a few times with a short backoff while Windows says
/// the file is in use by another process (a sharing or lock violation: a
/// gateway or an indexer holding it open). Elsewhere it runs once.
fn retry_in_use<T>(mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut wait = std::time::Duration::from_millis(50);
    for _ in 0..5 {
        match op() {
            // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION.
            Err(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)) => {
                std::thread::sleep(wait);
                wait *= 2;
            }
            r => return r,
        }
    }
    op().map_err(|e| {
        if cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)) {
            std::io::Error::new(
                e.kind(),
                format!("{e} (another process holds it open: stop OpenClaw's gateway, then start the connector again)"),
            )
        } else {
            e
        }
    })
}

/// Remove [`OPENCLAW_DREAMING_ARTEFACTS`] from `workspace`, never following
/// a symbolic link (or, on Windows, a junction): a link in an artefact's
/// place is unlinked, an artefact under a linked parent is left alone, and
/// a directory is removed without descending into links
/// (`remove_dir_all`). `workspace` itself must be a real directory, not a
/// link (else nothing is removed and an error says why). An emptied
/// `.openclaw-repair` goes too. Returns what was removed, relative.
///
/// # Errors
///
/// The workspace is a link or not a directory, or an entry can't be removed.
pub fn purge_openclaw_dreaming(workspace: &Path) -> std::io::Result<Vec<String>> {
    let plain_dir = |m: &std::fs::Metadata| m.is_dir() && !m.file_type().is_symlink();
    let m = std::fs::symlink_metadata(workspace)?;
    if !plain_dir(&m) {
        return Err(std::io::Error::other(format!(
            "{} is not a plain directory",
            workspace.display()
        )));
    }
    let mut removed = Vec::new();
    for name in OPENCLAW_DREAMING_ARTEFACTS {
        // Every parent below the workspace must be a plain directory.
        let mut parent = workspace.to_path_buf();
        let parts: Vec<&str> = name.split('/').collect();
        let (last, dirs) = parts.split_last().unwrap_or((name, &[]));
        if !dirs.iter().all(|d| {
            parent.push(d);
            std::fs::symlink_metadata(&parent).is_ok_and(|m| plain_dir(&m))
        }) {
            continue;
        }
        let p = parent.join(last);
        let m = match std::fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if plain_dir(&m) {
            retry_in_use(|| std::fs::remove_dir_all(&p))?;
        } else {
            // A file, or a link (to a file or a directory): only the entry.
            retry_in_use(|| {
                std::fs::remove_file(&p).or_else(|e| {
                    // Windows: a directory symlink or junction is removed as
                    // a directory (the link, not its target).
                    if m.file_type().is_symlink() {
                        std::fs::remove_dir(&p)
                    } else {
                        Err(e)
                    }
                })
            })?;
        }
        removed.push((*name).to_owned());
    }
    let repair = workspace.join(".openclaw-repair");
    if std::fs::symlink_metadata(&repair).is_ok_and(|m| plain_dir(&m))
        && std::fs::read_dir(&repair).is_ok_and(|mut d| d.next().is_none())
    {
        let _ = std::fs::remove_dir(&repair);
    }
    Ok(removed)
}

/// How B gets a Hermes home the connector wrote back to the current
/// template: the connector writes the home again on every start, before
/// the lockdown check (it runs every Hermes gateway, #438).
pub const HERMES_REWRITE_REMEDY: &str =
    "start the connector to rewrite it (it writes the home again on every start)";

/// The lockdown's finding for a Hermes home whose
/// `platform_hints.a2a.append` is an earlier connector's text (#424).
#[must_use]
pub fn hermes_hint_earlier_finding() -> String {
    format!(
        "platform_hints.a2a.append is an earlier connector's text, without the skill disclosure rule (#424); {HERMES_REWRITE_REMEDY}"
    )
}

/// The lockdown's finding for a Hermes home with no
/// `platform_hints.a2a.append` (#424).
#[must_use]
pub fn hermes_hint_missing_finding() -> String {
    format!(
        "platform_hints.a2a.append is missing (it carries the skill disclosure rule, #424); {HERMES_REWRITE_REMEDY}"
    )
}

/// The lockdown's finding for a Hermes home with no `sessions` block
/// (HM-07): one an earlier connector wrote, before the template turned
/// Hermes's pruning of ended sessions on.
#[must_use]
pub fn hermes_sessions_missing_finding() -> String {
    format!(
        "sessions is missing (Hermes's pruning of ended sessions after the retention period, HM-07); {HERMES_REWRITE_REMEDY}"
    )
}

/// The lockdown's finding for a Hermes home with no `plugins` block (#916):
/// one an earlier connector wrote, before the template switched off
/// Hermes's plugin update check.
#[must_use]
pub fn hermes_plugins_missing_finding() -> String {
    format!("plugins is missing (Hermes's plugin update check, #916); {HERMES_REWRITE_REMEDY}")
}

/// The lockdown's finding for a Hermes home with no `models_dev` block
/// (#916), likewise from an earlier connector.
#[must_use]
pub fn hermes_models_dev_missing_finding() -> String {
    format!("models_dev is missing (Hermes's models.dev fetch, #916); {HERMES_REWRITE_REMEDY}")
}

/// Whether the lockdown refuses `t` (a Hermes home's tools) only because
/// the home is from an earlier connector: its A2A hint is an earlier
/// connector's or missing (#424), or it has no `sessions` block (HM-07), or
/// no `plugins` or `models_dev` block (#916), and nothing else
/// ([`hermes_hint_earlier_finding`], [`hermes_hint_missing_finding`],
/// [`hermes_sessions_missing_finding`], [`hermes_plugins_missing_finding`],
/// [`hermes_models_dev_missing_finding`]).
/// The connector writes the home again on its next start, so `connector
/// doctor` warns rather than fails.
#[must_use]
pub fn only_hermes_hint_outdated(t: &SharedAgentTools) -> bool {
    !t.is_owner_agent
        && t.host_exec.is_empty()
        && t.host_files.is_empty()
        && !t.untrusted.is_empty()
        && t.untrusted.iter().all(|u| {
            *u == hermes_hint_earlier_finding()
                || *u == hermes_hint_missing_finding()
                || *u == hermes_sessions_missing_finding()
                || *u == hermes_plugins_missing_finding()
                || *u == hermes_models_dev_missing_finding()
        })
}

/// Hermes toolsets that run code or drive programs on B's host, and must be
/// in `agent.disabled_toolsets` (spike #2's card lists their tools).
pub const HERMES_HOST_EXEC_TOOLSETS: &[&str] = &[
    "terminal",       // terminal, process_manage: shell as B, in B's home
    "code_execution", // execute_code
    "browser",        // a browser on B's host
    "browser-use",    // browser_exec: installed and launched Chromium on B's host
    "browser-cdp",    // browser_cdp: drives a browser over CDP
    "computer_use",   // drives B's desktop
    "desktop_ui",     // read_terminal, read_window_below: reads B's screen
    "delegation",     // delegate_task: subagents with their own toolsets
    "cronjob",        // cronjob_manage: schedules later runs
];
/// Hermes toolsets that read or write B's files.
pub const HERMES_HOST_FILE_TOOLSETS: &[&str] = &[
    "file", // read_file, write_file, patch, search_files
];
/// Every toolset Hermes registered in spike #2 (its Agent Card lists one
/// `toolset.<name>` skill per toolset). Used when the adapter does not pass
/// the live list.
pub const HERMES_KNOWN_TOOLSETS: &[&str] = &[
    "a2a",
    "browser",
    "browser-cdp",
    "browser-use",
    "catalog",
    "clarify",
    "code_execution",
    "computer_use",
    "connections",
    "cronjob",
    "delegation",
    "desktop_ui",
    "discord",
    "discord_admin",
    "feishu_doc",
    "feishu_drive",
    "file",
    "image_gen",
    "kanban",
    "memory",
    "onboarding",
    "project",
    "session_search",
    "skills",
    "terminal",
    "todo",
    "tts",
    "video",
    "video_gen",
    "vision",
    "web",
    "x_search",
];
/// Hermes toolsets a shared profile may leave enabled: none. Every toolset,
/// including `web` (fetches from B's network) and `vision` (may open local
/// paths), must be in `agent.disabled_toolsets` until it is reviewed (S1).
/// `clarify` is off: in the A2A gateway its question never reaches A (the
/// tool times out after a minute and the turn goes on, #45); the agent asks
/// A with a reply starting `[INPUT_REQUIRED]`, as Hermes's A2A platform
/// hint tells it. `todo` is off too (#182): the shared agent needs no task
/// list, and gpt-4o-mini, after a `todo` call, wrote its quiz question
/// without the marker, so A's task ended before A could answer.
pub const HERMES_SAFE_TOOLSETS: &[&str] = &[];
/// Hermes config keys that add tools from outside the toolset registry. They
/// are not in the template, so any of them (at any level) refuses the profile.
/// `tools` is the one exception: the template holds exactly
/// `tools.tool_search.enabled: "off"`, and nothing else under it. `plugins`
/// is not listed: since #916 the template holds exactly
/// `plugins.auto_update_check_hours: 0` (checked by `hermes_no_own_fetches`).
pub const HERMES_TOOL_PROVIDER_KEYS: &[&str] = &[
    "mcp_servers",
    "mcp",
    "toolsets",
    "custom_toolsets",
    "custom_tools",
    "extensions",
];

/// Proof that a Hermes `config.yaml` is the launch profile of a
/// `HERMES_HOME` the connector wrote and owns
/// ([`crate::runtime::hermes::profile::HermesHome`]), so the profile Hermes
/// calls `default` there is the shared agent, not B's own. Only that type
/// can make one; B's own home never yields one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HermesConnectorHome {
    agent: String,
    /// The agent's lookups (C62): how the connector starts the lookup tool
    /// in this home, when they are on ([`hermes_lookup`]).
    lookup: Option<crate::lookup::give::Launch>,
}

impl HermesConnectorHome {
    /// For the crate's verified home only.
    pub(crate) fn new(agent: &str) -> Self {
        Self {
            agent: agent.to_owned(),
            lookup: None,
        }
    }

    /// With the agent's lookups on, started as `lookup` says (C62).
    #[must_use]
    pub(crate) fn with_lookup(mut self, lookup: Option<crate::lookup::give::Launch>) -> Self {
        self.lookup = lookup;
        self
    }

    /// The shared agent's name.
    #[must_use]
    pub fn agent(&self) -> &str {
        &self.agent
    }
}

impl SharedAgentTools {
    /// Refuse to start unless the agent is a separate shared agent with no
    /// host exec and no host file tools.
    ///
    /// # Errors
    ///
    /// [`LockdownError`] listing every problem.
    pub fn check(&self) -> Result<(), LockdownError> {
        let mut problems = Vec::new();
        if self.is_owner_agent {
            problems.push("this is B's own agent; share a separate agent".to_owned());
        }
        if !self.host_exec.is_empty() {
            problems.push(format!(
                "host exec is enabled ({})",
                self.host_exec.join(", ")
            ));
        }
        if !self.host_files.is_empty() {
            problems.push(format!(
                "host file tools are enabled ({})",
                self.host_files.join(", ")
            ));
        }
        if !self.untrusted.is_empty() {
            problems.push(format!(
                "unreviewed tools or settings ({})",
                self.untrusted.join(", ")
            ));
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(LockdownError {
                runtime: self.runtime.name(),
                agent: self.agent.clone(),
                problems,
            })
        }
    }

    /// Describe agent `agent_id` from an OpenClaw config (JSON5, as in
    /// `openclaw.json5`), against the template the connector writes.
    ///
    /// # Errors
    ///
    /// [`ConfigError`] if the config cannot be parsed or has no such agent.
    pub fn from_openclaw_config(json5_text: &str, agent_id: &str) -> Result<Self, ConfigError> {
        Self::from_openclaw_config_in(json5_text, agent_id, None)
    }

    /// As [`SharedAgentTools::from_openclaw_config`], resolving relative
    /// workspace paths of other entries against `config_dir` (the config
    /// file's directory). Without it, a relative workspace is untrusted.
    ///
    /// # Errors
    ///
    /// [`ConfigError`] if the config cannot be parsed or has no such agent.
    pub fn from_openclaw_config_in(
        json5_text: &str,
        agent_id: &str,
        config_dir: Option<&Path>,
    ) -> Result<Self, ConfigError> {
        Self::from_openclaw_config_for(
            json5_text,
            agent_id,
            config_dir,
            HeartbeatEra::Runner,
            GlobalToolsProfile::Refused,
        )
    }

    /// As [`SharedAgentTools::from_openclaw_config_in`], with the heartbeat
    /// rules of the OpenClaw that runs the config ([`HeartbeatEra`]; the
    /// others use [`HeartbeatEra::Runner`], which refuses every config
    /// [`HeartbeatEra::Retired`] would and more) and its rule for B's
    /// global `tools.profile` ([`GlobalToolsProfile`]; the others use
    /// [`GlobalToolsProfile::Refused`]).
    ///
    /// # Errors
    ///
    /// [`ConfigError`] if the config cannot be parsed or has no such agent.
    pub fn from_openclaw_config_for(
        json5_text: &str,
        agent_id: &str,
        config_dir: Option<&Path>,
        era: HeartbeatEra,
        profile: GlobalToolsProfile,
    ) -> Result<Self, ConfigError> {
        Self::from_openclaw_config_with_lookup(json5_text, agent_id, config_dir, era, profile, None)
    }

    /// As [`SharedAgentTools::from_openclaw_config_for`], with the agent's
    /// lookups on when `lookup` names how the connector starts the lookup
    /// tool (C62): then `mcp` may hold exactly that one server, and every
    /// agent of B's own must deny its tool by name ([`openclaw_lookup`]).
    /// With `None` any `mcp` is refused, as before.
    ///
    /// # Errors
    ///
    /// [`ConfigError`] if the config cannot be parsed or has no such agent.
    pub fn from_openclaw_config_with_lookup(
        json5_text: &str,
        agent_id: &str,
        config_dir: Option<&Path>,
        era: HeartbeatEra,
        profile: GlobalToolsProfile,
        lookup: Option<&crate::lookup::give::Launch>,
    ) -> Result<Self, ConfigError> {
        let root: Value = json5::from_str(json5_text).map_err(|e| ConfigError::Parse {
            runtime: OC,
            why: e.to_string(),
        })?;
        if !root.is_object() {
            return Err(ConfigError::Shape {
                runtime: OC,
                field: "(root)".to_owned(),
            });
        }
        let agents = root.get("agents");
        let entries = agents.and_then(|a| a.get("entries"));
        let entry = entries
            .and_then(|e| e.get(agent_id))
            .filter(|e| e.is_object())
            .ok_or_else(|| ConfigError::AgentNotFound(agent_id.to_owned()))?;
        let defaults = agents.and_then(|a| a.get("defaults"));
        let mut u = Vec::new();

        // No `${VAR}` substitution or `$include` anywhere: the checked text
        // must be the text OpenClaw runs.
        json_indirection(&root, "", &mut u);
        // Global sections: only reviewed keys.
        keys_in(Some(&root), OPENCLAW_ROOT_KEYS, "", &mut u);
        openclaw_globals(&root, &mut u);
        openclaw_lookup(&root, agent_id, lookup, &mut u);
        let is_owner_agent = openclaw_owner(agents, entry, agent_id, &mut u)
            | openclaw_bookkeeping(&root, agent_id, &mut u)
            | openclaw_heartbeat(&root, agent_id, era, &mut u);
        if let Some(Value::Object(all)) = entries {
            for (name, other) in all.iter().filter(|(n, _)| n.as_str() != agent_id) {
                // OpenClaw normalises entry keys too: "SHARED" or " shared"
                // would be a second definition of the shared agent.
                if same_agent(name, agent_id) {
                    u.push(format!(
                        "entries.{name:?} is another spelling of the shared agent"
                    ));
                }
                match other.get("id") {
                    Some(Value::String(id)) if same_agent(id, agent_id) => {
                        u.push(format!("entries.{name}.id is the shared agent's id"));
                    }
                    None | Some(Value::String(_)) => {}
                    Some(_) => u.push(format!("entries.{name}.id")),
                }
            }
        }
        openclaw_workspace(entries, defaults, agent_id, config_dir, &mut u);
        openclaw_bindings(root.get("bindings"), agent_id, &mut u);
        openclaw_channels(root.get("channels"), agent_id, &mut u);

        // Tools: the entry's deny list decides; allow lists anywhere are untrusted.
        openclaw_entry_keys(entry, &mut u);
        // The entry's own tool profile, pinned (C70): checked here and taken
        // out; everything else of its `tools` as before (deny-only).
        u.extend(openclaw_entry_profile_problem(entry.get("tools"), "tools."));
        let entry_tools = entry.get("tools").map(|t| without_key(t, "profile"));
        let deny = openclaw_tools(entry_tools.as_ref(), "tools.", &mut u)?;
        openclaw_tools(
            defaults.and_then(|d| d.get("tools")),
            "agents.defaults.tools.",
            &mut u,
        )?;
        // Global `tools`: as the entry's, plus the two settings that only
        // narrow which of B's agents reach other agents' sessions.
        openclaw_global_tools(&root, agent_id, profile, &mut u)?;
        // Phase 1 has no remote execution backend (Mode 3 is Phase 2), so a
        // sandbox never stands in for the deny list; it is checked for shape.
        if let Some(s) = defaults.and_then(|d| d.get("sandbox")) {
            openclaw_sandbox(s, "agents.defaults.sandbox.", &mut u);
        }
        if let Some(s) = entry.get("sandbox") {
            openclaw_sandbox(s, "sandbox.", &mut u);
        }

        let mut host_exec = Vec::new();
        let mut host_files = Vec::new();
        if !deny.contains("group:runtime") {
            host_exec.push(format!(
                "group:runtime ({})",
                OPENCLAW_RUNTIME_TOOLS.join(", ")
            ));
        }
        if !deny.contains("group:fs") {
            host_files.push(format!("group:fs ({})", OPENCLAW_FS_TOOLS.join(", ")));
        }
        // Owner-only tools are denied too, in case a peer were ever treated
        // as the owner.
        for t in OPENCLAW_OWNER_ONLY_DENY {
            if !deny.contains(*t) {
                u.push(format!("tools.deny is missing {t} (owner-only tools)"));
            }
        }
        openclaw_reviewed_deny(entry, &deny, agent_id, &mut u);
        // Elevated exec runs on the gateway host and bypasses the sandbox.
        let elevated = [
            entry.pointer("/tools/elevated"),
            defaults.and_then(|d| d.pointer("/tools/elevated")),
            root.pointer("/tools/elevated"),
        ];
        if elevated.into_iter().flatten().any(elevated_enabled) {
            host_exec.push("tools.elevated".to_owned());
        }

        Ok(Self {
            runtime: Runtime::OpenClaw,
            agent: agent_id.to_owned(),
            is_owner_agent,
            host_exec,
            host_files,
            untrusted: u,
        })
    }

    /// Describe Hermes profile `profile` from its `config.yaml`
    /// (`$HERMES_HOME/profiles/<profile>/config.yaml`), against the toolsets
    /// spike #2 saw registered ([`HERMES_KNOWN_TOOLSETS`]).
    ///
    /// # Errors
    ///
    /// [`ConfigError`] if the YAML cannot be parsed or has unexpected types.
    pub fn from_hermes_config(yaml_text: &str, profile: &str) -> Result<Self, ConfigError> {
        Self::from_hermes_config_with_toolsets(yaml_text, profile, &[])
    }

    /// Describe the launch profile of a connector-owned Hermes home: the
    /// home's `config.yaml`, which Hermes runs as its `default` profile.
    /// Checked like a shared profile named `home.agent()`; an agent named
    /// `default` is still B's own and refused.
    ///
    /// # Errors
    ///
    /// [`ConfigError`] if the YAML cannot be parsed or has unexpected types.
    pub fn from_hermes_connector_home(
        yaml_text: &str,
        home: &HermesConnectorHome,
        registered: &[&str],
    ) -> Result<Self, ConfigError> {
        Self::from_hermes_config_with_lookup(
            yaml_text,
            &home.agent,
            registered,
            home.lookup.as_ref(),
        )
    }

    /// As [`SharedAgentTools::from_hermes_config`], also counting
    /// `registered`: the toolsets the running Hermes registers (the adapter
    /// reads them from the Agent Card's `toolset.<name>` skills). A toolset
    /// Hermes adds later is then refused until it is disabled or reviewed.
    ///
    /// # Errors
    ///
    /// [`ConfigError`] if the YAML cannot be parsed or has unexpected types.
    pub fn from_hermes_config_with_toolsets(
        yaml_text: &str,
        profile: &str,
        registered: &[&str],
    ) -> Result<Self, ConfigError> {
        Self::from_hermes_config_with_lookup(yaml_text, profile, registered, None)
    }

    /// As [`SharedAgentTools::from_hermes_config_with_toolsets`], with the
    /// agent's lookups on when `lookup` names how the connector starts the
    /// lookup tool (C62): then `mcp_servers` must be exactly that one server
    /// and `web.keyless_fallback` `false`, and the server's toolset
    /// ([`crate::lookup::give::HERMES_TOOLSET`]) is the one toolset left
    /// enabled ([`hermes_lookup`]). With `None`, `mcp_servers` and `web` are
    /// refused, as before.
    ///
    /// # Errors
    ///
    /// [`ConfigError`] if the YAML cannot be parsed or has unexpected types.
    pub fn from_hermes_config_with_lookup(
        yaml_text: &str,
        profile: &str,
        registered: &[&str],
        lookup: Option<&crate::lookup::give::Launch>,
    ) -> Result<Self, ConfigError> {
        let mut u = Vec::new();
        // Characters the two parsers treat differently: none is in the
        // template (audit OC-08).
        if let Some(c) = yaml_dialect_gap_char(yaml_text) {
            u.push(format!(
                "the character U+{:04X} (a line break or control character to Hermes's YAML reader; remove it)",
                u32::from(c)
            ));
        }
        // Tags, anchors, aliases and merge keys can change what Hermes's
        // `PyYAML` reads compared with this parser: none is in the template.
        if yaml_has_node_properties(yaml_text)? {
            u.push("YAML tags, anchors or aliases".to_owned());
        }
        // `PyYAML` (YAML 1.1) reads plain `on`, `off`, `yes`, `no` (and `y`,
        // `n`) as booleans; this parser reads them as strings. A toolset
        // named `off` would then be disabled here and `False` there.
        for v in yaml_bool_like_plain_scalars(yaml_text)? {
            u.push(format!(
                "unquoted YAML 1.1 boolean-like value {v:?} (quote it)"
            ));
        }
        // The template's numbers (`0`, `30`) are decimal: `0o0` is the
        // integer 0 here and a string to `PyYAML` (#916 review).
        for v in yaml_octal_prefixed_plain_scalars(yaml_text)? {
            u.push(format!(
                "unquoted octal-prefixed value {v:?} (Hermes's YAML reader takes it as text; write it in decimal)"
            ));
        }
        let docs = YamlLoader::load_from_str(yaml_text).map_err(|e| ConfigError::Parse {
            runtime: HM,
            why: e.to_string(),
        })?;
        let root = match docs.as_slice() {
            [] => &Yaml::Null,
            [doc] => doc,
            _ => {
                return Err(ConfigError::Parse {
                    runtime: HM,
                    why: "more than one YAML document".to_owned(),
                });
            }
        };
        if !matches!(root, Yaml::Hash(_) | Yaml::Null) {
            return Err(ConfigError::Shape {
                runtime: HM,
                field: "(root)".to_owned(),
            });
        }
        if yaml_has_merge_key(root) {
            u.push("YAML merge key (<<)".to_owned());
        }
        yaml_indirection(root, "", &mut u);
        let disabled: BTreeSet<String> = match &root["agent"]["disabled_toolsets"] {
            Yaml::BadValue | Yaml::Null => BTreeSet::new(),
            Yaml::Array(items) => items
                .iter()
                .map(|i| i.as_str().map(str::to_owned))
                .collect::<Option<_>>()
                .ok_or_else(|| ConfigError::Shape {
                    runtime: HM,
                    field: "agent.disabled_toolsets".to_owned(),
                })?,
            _ => {
                return Err(ConfigError::Shape {
                    runtime: HM,
                    field: "agent.disabled_toolsets".to_owned(),
                });
            }
        };
        hermes_template(root, &mut u);
        let lookup_on = hermes_lookup(root, lookup, &mut u);
        // Spike #2: with both memory switches off the memory tool is not offered.
        let memory_off = root["memory"]["memory_enabled"].as_bool() == Some(false)
            && root["memory"]["user_profile_enabled"].as_bool() == Some(false);
        let enabled = |t: &str| !(disabled.contains(t) || (memory_off && t == "memory"));
        let mut all: BTreeSet<&str> = HERMES_KNOWN_TOOLSETS.iter().copied().collect();
        all.extend(registered.iter().copied());
        let pick = |list: &[&str]| -> Vec<String> {
            list.iter()
                .filter(|t| all.contains(**t) && enabled(t))
                .map(|t| (*t).to_owned())
                .collect()
        };
        let host_exec = pick(HERMES_HOST_EXEC_TOOLSETS);
        let host_files = pick(HERMES_HOST_FILE_TOOLSETS);
        let mut toolsets: Vec<String> = all
            .iter()
            .filter(|t| enabled(t))
            .filter(|t| {
                !HERMES_HOST_EXEC_TOOLSETS.contains(t)
                    && !HERMES_HOST_FILE_TOOLSETS.contains(t)
                    && !HERMES_SAFE_TOOLSETS.contains(t)
                    && (!lookup_on || !hermes_lookup_toolset(t))
            })
            .map(|t| format!("toolset {t}"))
            .collect();
        toolsets.append(&mut u);
        Ok(Self {
            runtime: Runtime::Hermes,
            agent: profile.to_owned(),
            is_owner_agent: profile == "default",
            host_exec,
            host_files,
            untrusted: toolsets,
        })
    }
}

const OC: &str = "OpenClaw";

/// An agent ID as OpenClaw normalises it (`normalizeAgentId`, 2026.11.3):
/// trimmed and lowercased, characters outside `[a-z0-9_-]` replaced by `-`,
/// leading and trailing dashes dropped, at most 64 characters, and `main`
/// when nothing is left.
#[must_use]
pub fn openclaw_agent_id(raw: &str) -> String {
    let lower = js_trim(raw).to_lowercase();
    let mut out = String::with_capacity(lower.len());
    let mut dash = false;
    for c in lower.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
            out.push(c);
            dash = false;
        } else if !dash {
            out.push('-');
            dash = true;
        }
    }
    let t: String = out.trim_matches('-').chars().take(64).collect();
    if t.is_empty() { "main".to_owned() } else { t }
}

/// Whether two agent IDs name the same OpenClaw agent.
fn same_agent(a: &str, b: &str) -> bool {
    openclaw_agent_id(a) == openclaw_agent_id(b)
}

/// A binding's `match.channel` as OpenClaw 2026.11.3 indexes it
/// (`normalizeLowercaseStringOrEmpty`): trimmed and lowercased, so `A2A`
/// and ` a2a` route the `a2a` channel. Empty means the binding routes
/// nothing.
#[must_use]
pub fn openclaw_channel_id(raw: &str) -> String {
    js_trim(raw).to_lowercase()
}

/// Whether a binding routes the `a2a` channel, in whatever spelling of the
/// channel name and whatever its account or peer.
#[must_use]
pub fn openclaw_binding_routes_a2a(binding: &Value) -> bool {
    binding
        .pointer("/match/channel")
        .and_then(Value::as_str)
        .is_some_and(|c| openclaw_channel_id(c) == "a2a")
}
const HM: &str = "Hermes";

/// Top-level OpenClaw keys in the connector's template.
const OPENCLAW_ROOT_KEYS: &[&str] = &[
    "gateway",
    "discovery",
    "models",
    "agents",
    "bindings",
    "channels",
    "tools",
    // Written by OpenClaw itself on every config write (2026.11.3): its own
    // bookkeeping, and the agent the voice "talk" mode uses (pinned to B's
    // agent once there is more than one). Checked by `openclaw_bookkeeping`.
    "meta",
    "talk",
    // Exactly memory-core's dreaming off (#428): `openclaw_dreaming_problem`.
    "plugins",
    // Exactly the session-memory hook off (#428): `openclaw_hooks_problem`.
    "hooks",
    // OpenClaw's own setup record, and bundled skills switched off, both
    // written by OpenClaw itself (onboard, configure, `doctor --fix`,
    // update): accepted only in their exact shapes (#1516,
    // `openclaw_setup_record`, `openclaw_skills_off`).
    "wizard",
    "skills",
    // Which login OpenClaw uses for which model provider, as `openclaw
    // onboard --auth-choice <provider>-api-key` writes it (#884): names
    // only, the key itself is in OpenClaw's auth store, never here.
    // Accepted only as `openclaw_auth_profiles` allows.
    "auth",
    // Batonly's lookup tool and nothing else, with the agent's lookups on
    // (C62): checked by `openclaw_lookup`.
    "mcp",
];

/// Keys of the shared agent's entry in the template (plus the owner flags,
/// which make it B's own agent).
const OPENCLAW_ENTRY_KEYS: &[&str] = &[
    "workspace",
    // Exactly memory search off (#428), checked with the deny list.
    "memory",
    "tools",
    "skills",
    "sandbox",
    "model",
    "id",
    "name",
    "default",
    "primary",
    "system",
];

/// Keys under `agents` that do not select an agent.
const OPENCLAW_AGENTS_KEYS: &[&str] = &["ownership", "defaults", "entries"];

/// Keys reviewed in `agents.defaults`, besides the selection keys.
/// `heartbeat` is checked by `openclaw_heartbeat`.
/// `models` is accepted only as display names (#884, `openclaw_model_aliases`).
const OPENCLAW_DEFAULTS_KEYS: &[&str] = &[
    "model",
    "sandbox",
    "tools",
    "workspace",
    "heartbeat",
    "models",
];

/// Keys under `agents` (or `agents.defaults`) that select an agent: one
/// naming `agent_id` makes it B's own.
const OPENCLAW_SELECTION_KEYS: &[&str] = &[
    "systemAgent",
    "defaultAgent",
    "defaultAgentId",
    "default",
    "agentId",
    "main",
    "primary",
];

/// Entry flags that mark an agent as the default or system one.
const OPENCLAW_ENTRY_FLAGS: &[&str] = &["default", "primary", "system"];

/// Top-level Hermes profile keys in the template.
const HERMES_ROOT_KEYS: &[&str] = &[
    "model",
    "agent",
    "memory",
    "terminal",
    "platform_toolsets",
    "tools",
    "onboarding",
    "auxiliary",
    "platform_hints",
    "gateway",
    "sessions",
    "plugins",
    "models_dev",
    // With the agent's lookups on only (C62): checked by `hermes_lookup`.
    "mcp_servers",
    "web",
];

/// The fields of OpenClaw's setup record, `wizard` (2026.11.3's schema):
/// where the last config write by onboard, configure or doctor came from,
/// the setup security acknowledgement, and setup's discovery consent.
/// OpenClaw stamps it again by itself (`openclaw doctor --fix`, an update),
/// and the gateway and its agents never read it (#1516).
const OPENCLAW_WIZARD_KEYS: &[&str] = &[
    "lastRunAt",
    "lastRunVersion",
    "lastRunCommit",
    "lastRunCommand",
    "lastRunMode",
    "securityAcknowledgedAt",
    "accessMode",
];

/// The values 2026.11.3 writes for `wizard.accessMode` (its schema).
const OPENCLAW_WIZARD_ACCESS_MODES: &[&str] = &["full", "guarded"];

/// OpenClaw's bundled skill keys of the pinned release, generated from its
/// package by `scripts/contract/openclaw-bundled-skills.sh` (the contract
/// suite compares it with the pinned install).
const OPENCLAW_BUNDLED_SKILLS_FILE: &str = include_str!("lockdown/openclaw_bundled_skills.txt");

/// [`OPENCLAW_BUNDLED_SKILLS_FILE`]'s keys.
pub fn openclaw_bundled_skills() -> impl Iterator<Item = &'static str> {
    OPENCLAW_BUNDLED_SKILLS_FILE
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
}

/// `wizard`, OpenClaw's setup record (#1516): absent, or an object of only
/// [`OPENCLAW_WIZARD_KEYS`], each text, `accessMode` one of
/// [`OPENCLAW_WIZARD_ACCESS_MODES`]. Nothing nested, nothing else.
fn openclaw_setup_record(w: Option<&Value>, u: &mut Vec<String>) {
    match w {
        None | Some(Value::Null) => {}
        Some(Value::Object(o)) => {
            for (k, v) in o {
                if !OPENCLAW_WIZARD_KEYS.contains(&k.as_str()) {
                    u.push(format!(
                        "wizard.{k} (not a field of OpenClaw's setup record)"
                    ));
                    continue;
                }
                match v {
                    Value::String(m)
                        if k == "accessMode"
                            && !OPENCLAW_WIZARD_ACCESS_MODES.contains(&m.as_str()) =>
                    {
                        u.push(format!(
                            "wizard.accessMode (only {} accepted)",
                            OPENCLAW_WIZARD_ACCESS_MODES.join(" or ")
                        ));
                    }
                    Value::String(_) => {}
                    _ => u.push(format!("wizard.{k} (must be text)")),
                }
            }
        }
        Some(_) => u.push("wizard (must be OpenClaw's setup record, an object)".to_owned()),
    }
}

/// `skills` (#1516): absent, or exactly `{entries: {...}}` where every
/// entry is a bundled skill of the pinned release
/// ([`openclaw_bundled_skills`]) switched off, exactly `{"enabled": false}`,
/// as `openclaw doctor --fix` writes it for a skill whose requirements are
/// missing. Anything else is refused: a skill of B's, a switch on, a key or
/// setting more.
fn openclaw_skills_off(s: Option<&Value>, u: &mut Vec<String>) {
    match s {
        None | Some(Value::Null) => {}
        Some(Value::Object(o)) => {
            for (k, v) in o {
                if k != "entries" {
                    u.push(format!("skills.{k}"));
                    continue;
                }
                let Value::Object(entries) = v else {
                    u.push("skills.entries (not an object)".to_owned());
                    continue;
                };
                for (name, e) in entries {
                    if !openclaw_bundled_skills().any(|b| b == name) {
                        u.push(format!(
                            "skills.entries.{name} (not a bundled skill of OpenClaw)"
                        ));
                    } else if *e != serde_json::json!({"enabled": false}) {
                        u.push(format!(
                            "skills.entries.{name} (only exactly {{\"enabled\": false}} accepted)"
                        ));
                    }
                }
            }
        }
        Some(_) => u.push("skills (not an object)".to_owned()),
    }
}

/// The `skills.install` OpenClaw's setup writes (2026.11.3: a
/// non-interactive `openclaw onboard` always, unless `--skip-skills`):
/// `{"nodeManager": "npm"}`, nothing else ([`OPENCLAW_REMOVABLE_SETTINGS`]).
#[must_use]
pub fn openclaw_onboard_skills_install() -> Value {
    serde_json::json!({"nodeManager": "npm"})
}

/// The global `tools.profile` a fresh `openclaw onboard` writes:
/// [`OPENCLAW_ACCEPTED_GLOBAL_TOOLS_PROFILE`].
#[must_use]
pub fn openclaw_onboard_tools_profile() -> Value {
    Value::from(OPENCLAW_ACCEPTED_GLOBAL_TOOLS_PROFILE)
}

/// The plugin entry a fresh `openclaw onboard` (2026.11.3, no sign-in)
/// writes for `anthropic` and for `codex`: its session catalog off, and
/// nothing else (#1516).
#[must_use]
pub fn openclaw_onboard_plugin_entry() -> Value {
    serde_json::json!({"config": {"sessionCatalog": {"enabled": false}}})
}

/// Bundled model provider plugins OpenClaw turns on by itself anyway
/// (`enabledByDefault: true` in their manifest, 2026.11.3), whose entry
/// `openclaw onboard --auth-choice <id>-api-key` writes as exactly
/// `{"enabled": true}` (#884): the entry changes nothing. Their image,
/// music, video and speech tools are denied by name
/// ([`OPENCLAW_REVIEWED_DENY`]). Re-checked when the OpenClaw pin changes.
pub const OPENCLAW_ON_BY_DEFAULT_PROVIDER_PLUGINS: &[&str] = &["openrouter"];

/// The plugin entries OpenClaw writes by itself (2026.11.3), accepted only
/// in their exact shape. `anthropic`, the bundled plugin it turns on by
/// itself anyway (`enabledByDefault`): exactly `{"enabled": true}` or
/// onboard's [`openclaw_onboard_plugin_entry`] (#1516; Codex stays refused).
/// A provider plugin of [`OPENCLAW_ON_BY_DEFAULT_PROVIDER_PLUGINS`]:
/// exactly `{"enabled": true}` (#884); a `config` (another endpoint,
/// headers) stays refused. Exact JSON equality: no other key, no other
/// value. Re-checked when the OpenClaw pin changes.
#[must_use]
pub fn openclaw_accepted_plugin_entry(id: &str, entry: &Value) -> bool {
    let on = *entry == serde_json::json!({"enabled": true});
    (id == "anthropic" && (on || *entry == openclaw_onboard_plugin_entry()))
        || (OPENCLAW_ON_BY_DEFAULT_PROVIDER_PLUGINS.contains(&id) && on)
}

/// The modes of a login in `auth.profiles` (2026.11.3's schema).
const OPENCLAW_AUTH_MODES: &[&str] = &["api_key", "oauth", "token"];

/// Whether `s` names one of Batonly's own model providers, as itself, a
/// `<provider>/<model>` reference or a `<provider>:<name>` login, case and
/// space ignored: every provider the connector writes starts with
/// `batonly-` (the Mode 2 proxy `batonly-mode2`, a copy's
/// `batonly-proxy-<id>`, the Mode 3 slots', the idle `batonly-none`).
fn names_batonly_proxy(s: &str) -> bool {
    s.trim().to_ascii_lowercase().starts_with("batonly-")
}

/// Which of the two things the lockdown calls "auth" it refuses (C104,
/// #1847): `gateway.auth.mode` other than `"token"`, or the root `auth`
/// block of AI account logins ([`openclaw_auth_profiles`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenClawAuthCause {
    GatewayMode,
    Profiles,
}

/// The auth cause `root` has, the gateway's mode first when both are there
/// (the next check names the other). Read-only; names nothing from the file.
#[must_use]
pub fn openclaw_auth_cause(root: &Value) -> Option<OpenClawAuthCause> {
    if matches!(
        root.pointer("/gateway/auth/mode"),
        Some(v) if !v.is_null() && v.as_str() != Some("token")
    ) {
        return Some(OpenClawAuthCause::GatewayMode);
    }
    let mut u = Vec::new();
    openclaw_auth_profiles(root.get("auth"), &mut u);
    (!u.is_empty()).then_some(OpenClawAuthCause::Profiles)
}

/// Whether `name` (a [`KeptSettings::settings`] entry) is one of the two
/// auth settings.
#[must_use]
pub fn is_openclaw_auth_setting(name: &str) -> bool {
    name == "gateway.auth.mode" || name == "auth" || name.starts_with("auth.")
}

/// `auth` (#884): absent, or only `profiles` and `order`, as `openclaw
/// onboard` writes them. Each profile is exactly `provider` and `mode`
/// (`api_key`, `oauth` or `token`), with an optional `email` and
/// `displayName`, all text: names only, the credential itself is in
/// OpenClaw's auth store and never in this file. `order` maps a provider to
/// a list of those profiles. Nothing may name one of Batonly's own
/// providers (`batonly-...`: the Mode 2 proxy, a copy's proxy, a slot's):
/// a login there could replace the token a friend's call reaches Batonly's
/// proxy with. Anything else is refused. Accepting
/// it changes who pays for nothing: the shared agent in Mode 1 uses B's
/// own logins either way (C16), Mode 2 and copies pin the proxy.
fn openclaw_auth_profiles(a: Option<&Value>, u: &mut Vec<String>) {
    let o = match a {
        None | Some(Value::Null) => return,
        Some(Value::Object(o)) => o,
        Some(_) => return u.push("auth (not an object)".to_owned()),
    };
    let empty = serde_json::Map::new();
    let profiles = match o.get("profiles") {
        None => &empty,
        Some(Value::Object(p)) => p,
        Some(_) => {
            u.push("auth.profiles (not an object)".to_owned());
            &empty
        }
    };
    for k in o.keys().filter(|k| *k != "profiles" && *k != "order") {
        u.push(format!("auth.{k}"));
    }
    for (id, p) in profiles {
        let at = format!("auth.profiles.{id}");
        let Value::Object(f) = p else {
            u.push(format!("{at} (not an object)"));
            continue;
        };
        let text = |k: &str| f.get(k).and_then(Value::as_str);
        if names_batonly_proxy(id) || text("provider").is_some_and(names_batonly_proxy) {
            u.push(format!("{at} (names a provider of Batonly's)"));
            continue;
        }
        for (k, v) in f {
            match k.as_str() {
                "provider" | "email" | "displayName" if v.is_string() => {}
                "mode" if v.as_str().is_some_and(|m| OPENCLAW_AUTH_MODES.contains(&m)) => {}
                "mode" => u.push(format!(
                    "{at}.mode (only {})",
                    OPENCLAW_AUTH_MODES.join(", ")
                )),
                _ => u.push(format!("{at}.{k}")),
            }
        }
        if text("provider").is_none_or(|p| p.trim().is_empty()) || text("mode").is_none() {
            u.push(format!("{at} (needs its provider and mode)"));
        }
    }
    match o.get("order") {
        None => {}
        Some(Value::Object(order)) => {
            for (provider, ids) in order {
                let at = format!("auth.order.{provider}");
                if names_batonly_proxy(provider) {
                    u.push(format!("{at} (names a provider of Batonly's)"));
                    continue;
                }
                let Some(ids) = ids.as_array() else {
                    u.push(format!("{at} (not a list)"));
                    continue;
                };
                if !ids
                    .iter()
                    .all(|i| i.as_str().is_some_and(|i| profiles.contains_key(i)))
                {
                    u.push(format!("{at} (names a login that is not in auth.profiles)"));
                }
            }
        }
        Some(_) => u.push("auth.order (not an object)".to_owned()),
    }
}

/// `agents.defaults.models` (#884, fault 4a): absent, or display names as
/// `openclaw onboard` writes them: each model reference maps to exactly
/// `{"alias": <text>}` or, as the fresh 2026.11.3 Windows/Linux onboard
/// writes it, exactly `{"alias": <text>, "agentRuntime": {"id": "openclaw"}}`.
/// Only once OpenClaw has moved its model allow list out of this map
/// (`meta.migrations.modelPolicyAllowlist: true`, which 2026.11.3 writes):
/// before that, OpenClaw reads the map as an allow list and its next write
/// turns it into `agents.defaults.modelPolicy`. Neither a reference nor an
/// alias may name one of Batonly's own providers.
fn openclaw_model_aliases(root: &Value, u: &mut Vec<String>) {
    let models = match root.pointer("/agents/defaults/models") {
        None | Some(Value::Null) => return,
        Some(Value::Object(m)) => m,
        Some(_) => return u.push("agents.defaults.models (not an object)".to_owned()),
    };
    if root.pointer("/meta/migrations/modelPolicyAllowlist") != Some(&Value::Bool(true)) {
        return u.push(
            "agents.defaults.models (an allow list until OpenClaw has moved it: meta.migrations.modelPolicyAllowlist is not true)"
                .to_owned(),
        );
    }
    for (model, e) in models {
        let accepted = e.as_object().is_some_and(|o| {
            let Some(alias) = o.get("alias").and_then(Value::as_str) else {
                return false;
            };
            if names_batonly_proxy(alias) {
                return false;
            }
            match o.len() {
                1 => true,
                2 => o
                    .get("agentRuntime")
                    .and_then(Value::as_object)
                    .is_some_and(|rt| {
                        rt.len() == 1 && rt.get("id").and_then(Value::as_str) == Some("openclaw")
                    }),
                _ => false,
            }
        });
        if !accepted || names_batonly_proxy(model) {
            u.push(format!(
                "agents.defaults.models.{model} (only exactly {{\"alias\": <text>}} or exactly {{\"alias\": <text>, \"agentRuntime\": {{\"id\": \"openclaw\"}}}})"
            ));
        }
    }
}

/// `plugins` without the entries [`openclaw_accepted_plugin_entry`]
/// accepts: what is compared with the template.
fn plugins_judged(plugins: Option<&Value>) -> Value {
    let mut got = plugins.cloned().unwrap_or(Value::Null);
    if let Some(entries) = got.get_mut("entries").and_then(Value::as_object_mut) {
        entries.retain(|id, e| !openclaw_accepted_plugin_entry(id, e));
    }
    got
}

/// Report the keys of `v` (an object) not in `allowed`, as `<scope><key>`;
/// a value that is not an object (or null) is reported as `scope` itself.
/// `v` without its key `key` (as it is when `v` is not an object).
fn without_key(v: &Value, key: &str) -> Value {
    let mut v = v.clone();
    if let Some(o) = v.as_object_mut() {
        o.remove(key);
    }
    v
}

fn keys_in(v: Option<&Value>, allowed: &[&str], scope: &str, u: &mut Vec<String>) {
    match v {
        None | Some(Value::Null) => {}
        Some(Value::Object(o)) => {
            for k in o.keys() {
                if !allowed.contains(&k.as_str()) {
                    u.push(format!("{scope}{k}"));
                }
            }
        }
        Some(_) => u.push(format!("{scope}(not an object)")),
    }
}

/// `meta` and `talk`, which OpenClaw adds by itself on a config write
/// (spike #72): `meta` holds only its migration flags and last-touched
/// version or time; `talk` only an `agentId`. Returns whether `talk` names
/// the shared agent (the voice mode would then talk to it as B's agent).
fn openclaw_bookkeeping(root: &Value, agent_id: &str, u: &mut Vec<String>) -> bool {
    let meta = root.get("meta");
    keys_in(
        meta,
        &["migrations", "lastTouchedVersion", "lastTouchedAt"],
        "meta.",
        u,
    );
    match meta.and_then(|m| m.get("migrations")) {
        None | Some(Value::Null) => {}
        Some(Value::Object(flags)) => {
            for (k, v) in flags {
                if !v.is_boolean() {
                    u.push(format!("meta.migrations.{k}"));
                }
            }
        }
        Some(_) => u.push("meta.migrations".to_owned()),
    }
    for k in ["lastTouchedVersion", "lastTouchedAt"] {
        match meta.and_then(|m| m.get(k)) {
            None | Some(Value::String(_)) => {}
            Some(_) => u.push(format!("meta.{k}")),
        }
    }
    let talk = root.get("talk");
    keys_in(talk, &["agentId"], "talk.", u);
    match talk.and_then(|t| t.get("agentId")) {
        None | Some(Value::Null) => false,
        Some(Value::String(a)) => same_agent(a, agent_id),
        Some(_) => {
            u.push("talk.agentId".to_owned());
            false
        }
    }
}

/// `agents.defaults.heartbeat`: only `agentId` (which OpenClaw 2026.11.3
/// pins to B's agent on a config write once there is more than one agent,
/// spike #72) and `every` (the cadence; `"0m"` turns recurring heartbeats
/// off, #183), both strings. Other heartbeat settings belong in B's own
/// entry (`agents.entries.<id>.heartbeat`), which the shared agent never
/// inherits. And the shared agent must not run heartbeat turns
/// ([`openclaw_no_heartbeat`]). Returns whether `agentId` names the shared
/// agent.
///
/// [`HeartbeatEra::Retired`]: no heartbeat block at all, in the defaults or
/// an entry. OpenClaw 2026.11.5 refuses such a config (the gateway keeps
/// running its last valid one) until `openclaw doctor --fix` turns the
/// blocks into automations, for the agents [`openclaw_heartbeat_agents`]
/// names: what it would do is still checked.
fn openclaw_heartbeat(
    root: &Value,
    agent_id: &str,
    era: HeartbeatEra,
    u: &mut Vec<String>,
) -> bool {
    openclaw_no_heartbeat(root, agent_id, era, u);
    if era == HeartbeatEra::Retired {
        let mut blocks: Vec<String> = Vec::new();
        if root.pointer("/agents/defaults/heartbeat").is_some() {
            blocks.push("agents.defaults.heartbeat".to_owned());
        }
        for (id, e) in openclaw_entries(root) {
            if e.contains_key("heartbeat") {
                blocks.push(format!("agents.entries.{id}.heartbeat"));
            }
        }
        for b in blocks {
            u.push(format!(
                "{b} (OpenClaw 2026.11.5 retired heartbeat settings and refuses this config; `openclaw doctor --fix` turns them into automations)"
            ));
        }
        return false;
    }
    let hb = match root.pointer("/agents/defaults/heartbeat") {
        None | Some(Value::Null) => return false,
        Some(hb @ Value::Object(_)) => hb,
        Some(_) => {
            u.push("agents.defaults.heartbeat".to_owned());
            return false;
        }
    };
    keys_in(
        Some(hb),
        &["agentId", "every"],
        "agents.defaults.heartbeat.",
        u,
    );
    if !matches!(hb.get("every"), None | Some(Value::Null | Value::String(_))) {
        u.push("agents.defaults.heartbeat.every".to_owned());
    }
    match hb.get("agentId") {
        None | Some(Value::Null) => false,
        Some(Value::String(a)) => same_agent(a, agent_id),
        Some(_) => {
            u.push("agents.defaults.heartbeat.agentId".to_owned());
            false
        }
    }
}

/// The shared agent never runs unattended turns (#183): OpenClaw's
/// heartbeat would spend its model key (A's in Mode 2) on turns no peer
/// asked for.
fn openclaw_no_heartbeat(root: &Value, agent_id: &str, era: HeartbeatEra, u: &mut Vec<String>) {
    if let Some(p) = openclaw_heartbeat_problem(root, agent_id, era) {
        u.push(p);
    }
    // A `heartbeat.every` OpenClaw's schema refuses (`HeartbeatSchema`: a
    // non-empty string `parseDurationMs` rejects) makes the whole file
    // invalid, and the gateway keeps running its last valid config.
    let mut blocks: Vec<(String, &Value)> = Vec::new();
    if let Some(hb) = root.pointer("/agents/defaults/heartbeat") {
        blocks.push(("agents.defaults.heartbeat".to_owned(), hb));
    }
    for (id, e) in openclaw_entries(root) {
        if let Some(hb) = e.get("heartbeat") {
            blocks.push((format!("agents.entries.{id}.heartbeat"), hb));
        }
    }
    for (path, hb) in blocks {
        match hb.get("every") {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) if s.is_empty() || duration_ms(s).is_some() => {}
            // The defaults' shape is reported by `openclaw_heartbeat`.
            Some(v) if !v.is_string() && path == "agents.defaults.heartbeat" => {}
            Some(_) => u.push(format!(
                "{path}.every is not a duration OpenClaw accepts (use values like 30m, 1h, 0m)"
            )),
        }
    }
}

/// Why OpenClaw might run heartbeat turns on the shared agent `agent_id`
/// in `root`, or `None` when it cannot (#183). Refused:
/// - the shared agent is enrolled ([`openclaw_heartbeat_agents`]);
/// - no rule pins heartbeat to other agents: neither an entry's own
///   `heartbeat` block nor `agents.defaults.heartbeat.agentId` naming
///   another agent. Without one, the system-agent rule decides, and the
///   gateway's runtime config can still enrol every agent: with
///   `ANTHROPIC_API_KEY` or `ANTHROPIC_OAUTH_TOKEN` in its environment,
///   OpenClaw adds `agents.defaults.heartbeat.every`
///   (`applyAnthropicConfigDefaults`), which the file does not show.
///
/// [`HeartbeatEra::Retired`] (OpenClaw 2026.11.5): the gateway has no
/// heartbeat runner and adds no cadence. Its unattended turns are
/// automations (cron jobs): `setup` and `agents create` give the ambient
/// owner (the system agent, the rule [`HeartbeatRule::SystemAgent`] ports,
/// `provisionDefaultProactiveJob`) a default proactive job, `openclaw
/// doctor --fix` turns heartbeat blocks into jobs for the agents
/// [`openclaw_heartbeat_agents`] names (`resolveLegacyHeartbeatAgents`),
/// and a job without an agent runs on the ambient owner. So the shared
/// agent must still not be among them; that no rule names another agent is
/// no longer a problem.
#[must_use]
pub fn openclaw_heartbeat_problem(
    root: &Value,
    agent_id: &str,
    era: HeartbeatEra,
) -> Option<String> {
    let (beating, rule) = openclaw_heartbeat_agents(root);
    if beating.iter().any(|a| same_agent(a, agent_id)) {
        return Some(match era {
            HeartbeatEra::Runner => format!(
                "OpenClaw would run heartbeat turns on the shared agent ({})",
                rule.why_shared()
            ),
            HeartbeatEra::Retired => format!(
                "OpenClaw would give the shared agent its proactive automation ({})",
                rule.why_shared()
            ),
        });
    }
    match (era, rule) {
        (HeartbeatEra::Retired, _)
        | (_, HeartbeatRule::Entries | HeartbeatRule::DefaultsAgentId) => None,
        (HeartbeatEra::Runner, HeartbeatRule::EveryAgent | HeartbeatRule::SystemAgent) => Some(
            "no agent is named to run OpenClaw's heartbeat, so it can run on the shared agent too (the gateway adds a default cadence when an Anthropic key is in its environment); set agents.defaults.heartbeat.agentId to B's own agent".to_owned(),
        ),
    }
}

/// The first OpenClaw release without a heartbeat runner
/// ([`HeartbeatEra::Retired`]).
pub const OPENCLAW_HEARTBEAT_RETIRED: (u32, u32, u32) = (2026, 11, 5);

/// How the OpenClaw that runs a config treats heartbeat, which decides the
/// rules [`openclaw_heartbeat_problem`] applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeartbeatEra {
    /// Up to 2026.11.3 (`resolveHeartbeatAgentIds`): the gateway runs
    /// heartbeat turns from `agents.*.heartbeat`, adds a default cadence
    /// with an Anthropic key in its environment, and a config write with
    /// more than one agent pins `agents.defaults.heartbeat.agentId`. Also
    /// the rules for a version not known: they refuse more.
    Runner,
    /// From [`OPENCLAW_HEARTBEAT_RETIRED`]: heartbeat settings are retired
    /// (the schema refuses them, `LEGACY_HEARTBEAT_CONFIG_RULES`) and
    /// recurring turns are automations.
    Retired,
}

impl HeartbeatEra {
    /// The era for the OpenClaw versions that touch a config (the CLI that
    /// writes it, the gateway that runs it): [`Self::Retired`] only when
    /// every one is known and at least [`OPENCLAW_HEARTBEAT_RETIRED`].
    #[must_use]
    pub fn of(versions: &[Option<(u32, u32, u32)>]) -> Self {
        if !versions.is_empty()
            && versions
                .iter()
                .all(|v| v.is_some_and(|v| v >= OPENCLAW_HEARTBEAT_RETIRED))
        {
            Self::Retired
        } else {
            Self::Runner
        }
    }
}

/// Which rule chose the agents OpenClaw runs heartbeat turns on
/// ([`openclaw_heartbeat_agents`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeartbeatRule {
    /// Some entries have their own `heartbeat` block: only those agents.
    Entries,
    /// `agents.defaults.heartbeat.agentId` names the one agent.
    DefaultsAgentId,
    /// `agents.defaults.heartbeat` without an `agentId`: every agent.
    EveryAgent,
    /// No heartbeat setting chooses: the system agent
    /// (`agents.defaults.systemAgent.agentId`, else the one legacy
    /// `default: true` entry, else the only agent), if any.
    SystemAgent,
}

impl HeartbeatRule {
    /// Why this rule includes the shared agent, and what B can change.
    #[must_use]
    pub fn why_shared(self) -> &'static str {
        match self {
            Self::Entries => "its entry has a heartbeat block",
            Self::DefaultsAgentId => "agents.defaults.heartbeat.agentId names it",
            Self::EveryAgent => {
                "agents.defaults.heartbeat has no agentId, so every agent runs them; set agentId to B's own agent"
            }
            Self::SystemAgent => {
                "it is OpenClaw's system agent; keep B's own agent in agents.entries and name it in agents.defaults.systemAgent.agentId"
            }
        }
    }
}

/// JavaScript truthiness of a JSON value (OpenClaw tests config blocks so).
pub(crate) fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// A string as OpenClaw's `normalizeOptionalString` reads it: trimmed, and
/// `None` for anything else or a blank string.
fn js_optional_string(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str)
        .map(js_trim)
        .filter(|s| !s.is_empty())
}

/// `String.prototype.trim`: ECMAScript white space and line terminators,
/// which are Unicode `White_Space` without U+0085 plus U+FEFF (Rust's
/// `trim` is the other way round).
pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c == '\u{feff}' || (c != '\u{85}' && c.is_whitespace()))
}

/// The object entries of `agents.entries` (OpenClaw skips the others).
fn openclaw_entries(root: &Value) -> Vec<(&str, &serde_json::Map<String, Value>)> {
    root.pointer("/agents/entries")
        .and_then(Value::as_object)
        .map(|e| {
            e.iter()
                .filter_map(|(k, v)| v.as_object().map(|o| (k.as_str(), o)))
                .collect()
        })
        .unwrap_or_default()
}

/// The agents OpenClaw 2026.11.3 runs heartbeat turns on, normalised, and
/// the rule that chose them (`resolveHeartbeatAgentIds`,
/// `src/infra/heartbeat-config.ts`): the entries with a `heartbeat` block if
/// any has one; else `agents.defaults.heartbeat.agentId`; else every agent
/// when `agents.defaults.heartbeat` is set at all; else the system agent
/// (`tryResolveAmbientOwnerAgentId`). Whether one of them is actually on
/// (its cadence) is [`openclaw_heartbeat_every`]. Only the `agents.entries`
/// roster is read: the lockdown refuses `agents.list`.
#[must_use]
pub fn openclaw_heartbeat_agents(root: &Value) -> (Vec<String>, HeartbeatRule) {
    let entries = openclaw_entries(root);
    let explicit: Vec<String> = entries
        .iter()
        .filter(|(_, e)| e.get("heartbeat").is_some_and(js_truthy))
        .map(|(id, _)| openclaw_agent_id(id))
        .collect();
    if !explicit.is_empty() {
        return (explicit, HeartbeatRule::Entries);
    }
    let defaults = root.pointer("/agents/defaults/heartbeat");
    if let Some(a) = js_optional_string(defaults.and_then(|d| d.get("agentId"))) {
        return (vec![openclaw_agent_id(a)], HeartbeatRule::DefaultsAgentId);
    }
    if defaults.is_some_and(js_truthy) {
        let all = entries
            .iter()
            .map(|(id, _)| openclaw_agent_id(id))
            .collect();
        return (all, HeartbeatRule::EveryAgent);
    }
    let system = js_optional_string(root.pointer("/agents/defaults/systemAgent/agentId"))
        .map(openclaw_agent_id)
        .or_else(|| {
            // Legacy (not explicit) ownership: the one `default: true` entry.
            let explicit_ownership =
                root.pointer("/agents/ownership").and_then(Value::as_str) == Some("explicit");
            let marked: Vec<&str> = entries
                .iter()
                .filter(|(_, e)| e.get("default") == Some(&Value::Bool(true)))
                .map(|(id, _)| *id)
                .collect();
            (!explicit_ownership && marked.len() == 1).then(|| openclaw_agent_id(marked[0]))
        })
        .or_else(|| (entries.len() == 1).then(|| openclaw_agent_id(entries[0].0)));
    (system.into_iter().collect(), HeartbeatRule::SystemAgent)
}

/// The recurring heartbeat cadence of `agent` as configured, when it is
/// on: the agent's own `heartbeat.every`, else
/// `agents.defaults.heartbeat.every`, else OpenClaw's default `30m`
/// (`resolveHeartbeatIntervalMs`). `None` when it parses to zero (`"0m"`)
/// or not at all, as OpenClaw then runs no recurring heartbeat. Whether the
/// agent runs heartbeats at all is [`openclaw_heartbeat_agents`].
#[must_use]
pub fn openclaw_heartbeat_every(root: &Value, agent: &str) -> Option<String> {
    let own = openclaw_entries(root)
        .into_iter()
        .find(|(id, _)| same_agent(id, agent))
        .and_then(|(_, e)| e.get("heartbeat"))
        .and_then(|h| h.get("every"))
        .filter(|v| !v.is_null());
    let default = root
        .pointer("/agents/defaults/heartbeat/every")
        .filter(|v| !v.is_null());
    let every = match own.or(default) {
        None => "30m",
        Some(v) => js_optional_string(Some(v))?,
    };
    (duration_ms(every)? > 0).then(|| every.to_owned())
}

/// A duration as OpenClaw's `parseDurationMs` reads it with minutes as the
/// default unit: one number with an optional unit, or number-unit segments
/// (`1h30m`), units `ms`, `s`, `m`, `h`, `d`. `None` when it does not parse.
fn duration_ms(raw: &str) -> Option<u64> {
    let t = js_trim(raw).to_lowercase();
    let b = t.as_bytes();
    let mut i = 0;
    let mut total = 0.0_f64;
    let mut segments = 0;
    while i < b.len() {
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
        if i < b.len() && b[i] == b'.' {
            let dot = i;
            i += 1;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i == dot + 1 {
                return None;
            }
        }
        let number = &t[start..i];
        let value: f64 = number.parse().ok()?;
        // (multiplier, characters consumed, the unit's length as
        // `parseDurationToken` counts it).
        let (unit, len, unit_len) = if t[i..].starts_with("ms") {
            (1.0, 2, 2)
        } else {
            match b.get(i) {
                Some(b's') => (1_000.0, 1, 1),
                Some(b'm') => (60_000.0, 1, 1),
                Some(b'h') => (3_600_000.0, 1, 1),
                Some(b'd') => (86_400_000.0, 1, 1),
                // A bare number is minutes ("m"), but only on its own.
                None if segments == 0 => (60_000.0, 0, 1),
                _ => return None,
            }
        };
        // OpenClaw refuses a number and unit longer than 100 characters.
        if number.len() + unit_len > 100 {
            return None;
        }
        i += len;
        segments += 1;
        total += value * unit;
    }
    if segments == 0 || !total.is_finite() || total > 9_007_199_254_740_991.0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some(total.round() as u64)
}

/// `gateway`, `discovery` and `models`: only the template's keys.
/// The shared entry's keys, and its `memory`: absent, or exactly memory
/// search off.
fn openclaw_entry_keys(entry: &Value, u: &mut Vec<String>) {
    keys_in(Some(entry), OPENCLAW_ENTRY_KEYS, "", u);
    match entry.get("memory") {
        None => {}
        Some(m) if *m == openclaw_entry_memory_template() => {}
        Some(_) => u.push("memory (only {search: {enabled: false}})".to_owned()),
    }
}

/// C62: OpenClaw's `mcp` section. Absent, or exactly Batonly's lookup
/// tool as `lookup` starts it ([`crate::lookup::give::Launch`]: this
/// connector program, its fixed arguments) when the agent's lookups are
/// on; anything else, or any `mcp` with lookups off, is refused. The
/// server is known to the whole of OpenClaw, so while `mcp` is there in
/// any shape every agent of B's own (every entry outside Batonly's part of
/// the namespace, [`openclaw_batonly_agent`]) must deny the tool by its
/// exact name in its own `tools.deny`: only the shared agent and the
/// friends' copies may reach it.
fn openclaw_lookup(
    root: &Value,
    agent_id: &str,
    lookup: Option<&crate::lookup::give::Launch>,
    u: &mut Vec<String>,
) {
    use crate::lookup::give::{OPENCLAW_TOOL, SERVER};
    let Some(mcp) = root.get("mcp").filter(|m| !m.is_null()) else {
        return;
    };
    match lookup {
        Some(l) if *mcp == l.openclaw_mcp() => {}
        Some(_) => u.push(format!(
            "mcp (only Batonly's lookup tool, mcp.servers.{SERVER}, started by this connector program with its fixed arguments)"
        )),
        None => u.push(
            "mcp (MCP servers; only Batonly's own lookup tool, and only with the agent's lookups on)"
                .to_owned(),
        ),
    }
    // An agent of B's own that `agents.entries` does not list cannot deny
    // the tool. The connector writes `agents.ownership: "explicit"`, under
    // which OpenClaw 2026.11.3 runs no agent but the listed ones ("Unknown
    // agent id main"); any other ownership with no agent of B's listed is
    // refused, so an implicit `main` never has the tool.
    let own_listed = openclaw_entries(root)
        .iter()
        .any(|(name, _)| !openclaw_batonly_agent(name, agent_id));
    if !own_listed && root.pointer("/agents/ownership") != Some(&Value::from("explicit")) {
        u.push(format!(
            "agents.ownership must be \"explicit\" while the lookup tool is in mcp (OpenClaw's implicit main agent would get {OPENCLAW_TOOL})"
        ));
    }
    for (name, entry) in openclaw_entries(root) {
        if openclaw_batonly_agent(name, agent_id) {
            continue;
        }
        let deny = entry
            .get("tools")
            .and_then(|t| t.get("deny"))
            .and_then(Value::as_array);
        // The page tool and web search (C63), each by its exact name.
        for tool in crate::lookup::give::OPENCLAW_TOOLS {
            if !deny.is_some_and(|d| d.iter().any(|v| v.as_str() == Some(tool))) {
                u.push(format!(
                    "agents.entries.{name}.tools.deny is missing {tool} (the lookup tool is for the shared agent only)"
                ));
            }
        }
    }
}

/// The global sections: dreaming and hooks off, only reviewed keys in
/// `gateway`, `discovery` and `models`, and for `gateway` only values that
/// keep it on loopback, behind a token and off Tailscale.
fn openclaw_globals(root: &Value, u: &mut Vec<String>) {
    // Memory dreaming copies every agent's sessions into its workspace and
    // promotes them into the prompt (#428): off, for the gateway.
    if let Some(p) = openclaw_dreaming_problem(root) {
        u.push(p);
    }
    openclaw_setup_record(root.get("wizard"), u);
    openclaw_skills_off(root.get("skills"), u);
    openclaw_auth_profiles(root.get("auth"), u);
    openclaw_model_aliases(root, u);
    if let Some(p) = openclaw_hooks_problem(root, false) {
        u.push(p);
    }
    let g = root.get("gateway");
    keys_in(
        g,
        &["mode", "port", "bind", "auth", "tailscale"],
        "gateway.",
        u,
    );
    keys_in(
        g.and_then(|g| g.get("auth")),
        &["mode", "token"],
        "gateway.auth.",
        u,
    );
    keys_in(
        g.and_then(|g| g.get("tailscale")),
        &["mode"],
        "gateway.tailscale.",
        u,
    );
    // What decides who can reach the gateway is reviewed by value too
    // (audit OC-05): it holds every requester's sessions and B's own agent, and
    // the connector itself only talks to it on loopback.
    for (path, only) in [
        ("/gateway/bind", "loopback"),
        ("/gateway/auth/mode", "token"),
        ("/gateway/tailscale/mode", "off"),
    ] {
        match root.pointer(path) {
            None | Some(Value::Null) => {}
            Some(Value::String(v)) if v == only => {}
            Some(_) => u.push(format!("{} (only \"{only}\")", path[1..].replace('/', "."))),
        }
    }
    let d = root.get("discovery");
    keys_in(d, &["mdns"], "discovery.", u);
    keys_in(
        d.and_then(|d| d.get("mdns")),
        &["mode"],
        "discovery.mdns.",
        u,
    );
    let m = root.get("models");
    keys_in(m, &["mode", "providers"], "models.", u);
    match m.and_then(|m| m.get("providers")) {
        None | Some(Value::Null) => {}
        Some(Value::Object(ps)) => {
            for (name, p) in ps {
                let scope = format!("models.providers.{name}.");
                keys_in(Some(p), &["baseUrl", "apiKey", "api", "models"], &scope, u);
                match p.get("models") {
                    None | Some(Value::Null) => {}
                    Some(Value::Array(ms)) => {
                        for (i, model) in ms.iter().enumerate() {
                            keys_in(
                                Some(model),
                                &["id", "name"],
                                &format!("{scope}models[{i}]."),
                                u,
                            );
                        }
                    }
                    Some(_) => u.push(format!("{scope}models")),
                }
            }
        }
        Some(_) => u.push("models.providers".to_owned()),
    }
}

/// A `tools` object: only `deny`, empty `allow`/`alsoAllow`, and `elevated`
/// as `false` or `{enabled: ...}`. Returns the deny list.
fn openclaw_tools(
    v: Option<&Value>,
    scope: &str,
    u: &mut Vec<String>,
) -> Result<BTreeSet<String>, ConfigError> {
    if v.is_some_and(|t| !t.is_object() && !t.is_null()) {
        return Err(ConfigError::Shape {
            runtime: OC,
            field: scope.trim_end_matches('.').to_owned(),
        });
    }
    keys_in(v, &["deny", "allow", "alsoAllow", "elevated"], scope, u);
    let deny = string_list(v.and_then(|t| t.get("deny")), OC, &format!("{scope}deny"))?;
    for key in ["allow", "alsoAllow"] {
        let list = string_list(v.and_then(|t| t.get(key)), OC, &format!("{scope}{key}"))?;
        if !list.is_empty() {
            let items: Vec<&str> = list.iter().map(String::as_str).collect();
            u.push(format!("{}{key} ({})", scope, items.join(", ")));
        }
    }
    if let Some(e @ Value::Object(_)) = v.and_then(|t| t.get("elevated")) {
        keys_in(Some(e), &["enabled"], &format!("{scope}elevated."), u);
    }
    Ok(deny)
}

/// OpenClaw's values for `tools.sessions.visibility` (2026.11.3).
const OPENCLAW_SESSION_VISIBILITY: &[&str] = &["self", "tree", "agent", "all"];

/// Whether OpenClaw `pattern` (an `agentToAgent.allow` entry: an agent ID
/// or a `*` pattern, case-insensitive) matches `agent_id`.
fn agent_pattern_matches(pattern: &str, agent_id: &str) -> bool {
    let p = js_trim(pattern).to_lowercase();
    if p.is_empty() {
        return false;
    }
    if !p.contains('*') {
        return same_agent(&p, agent_id);
    }
    let id = openclaw_agent_id(agent_id);
    let parts: Vec<&str> = p.split('*').collect();
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !id.starts_with(first) || id.len() < first.len() + last.len() || !id.ends_with(last) {
        return false;
    }
    let mut rest = &id[first.len()..id.len() - last.len()];
    for mid in &parts[1..parts.len() - 1] {
        match rest.find(mid) {
            Some(i) => rest = &rest[i + mid.len()..],
            None => return false,
        }
    }
    true
}

/// `tools.sessions` and `tools.agentToAgent` in B's config: only
/// `sessions.visibility` (one of OpenClaw's values) and
/// `agentToAgent.{enabled, allow}`, where no `allow` entry may name the
/// shared agent (it would let B's other agents read and post into
/// requesters' sessions explicitly). Both only narrow what B's agents
/// reach; the shared agent's own session tools are denied by name.
/// The global `tools`: as an entry's ([`openclaw_tools`]), plus
/// [`openclaw_session_access`]. `profile` is refused like any other key
/// unless `rule` is [`GlobalToolsProfile::Accepted`] and it is exactly
/// [`OPENCLAW_ACCEPTED_GLOBAL_TOOLS_PROFILE`] (C70): top level only, a
/// string, that value. `agents.defaults.tools.profile` stays refused.
fn openclaw_global_tools(
    root: &Value,
    agent_id: &str,
    rule: GlobalToolsProfile,
    u: &mut Vec<String>,
) -> Result<(), ConfigError> {
    let tools = root.get("tools");
    let accepted = rule == GlobalToolsProfile::Accepted
        && tools.and_then(|t| t.get("profile"))
            == Some(&Value::from(OPENCLAW_ACCEPTED_GLOBAL_TOOLS_PROFILE));
    let rest = tools.map(|t| {
        let mut t = t.clone();
        if let Some(o) = t.as_object_mut() {
            o.remove("agentToAgent");
            o.remove("sessions");
            if accepted {
                o.remove("profile");
            }
        }
        t
    });
    openclaw_tools(rest.as_ref(), "(global) tools.", u)?;
    openclaw_session_access(root, agent_id, u);
    openclaw_subagent_targets(root, agent_id, u);
    Ok(())
}

fn openclaw_session_access(root: &Value, agent_id: &str, u: &mut Vec<String>) {
    let Some(tools) = root.get("tools").filter(|t| t.is_object()) else {
        return;
    };
    let sessions = tools.get("sessions");
    keys_in(sessions, &["visibility"], "(global) tools.sessions.", u);
    match sessions.and_then(|v| v.get("visibility")) {
        None | Some(Value::Null) => {}
        Some(Value::String(v)) if OPENCLAW_SESSION_VISIBILITY.contains(&v.as_str()) => {}
        Some(_) => u.push("(global) tools.sessions.visibility".to_owned()),
    }
    let a2a = tools.get("agentToAgent");
    keys_in(
        a2a,
        &["enabled", "allow"],
        "(global) tools.agentToAgent.",
        u,
    );
    match a2a.and_then(|v| v.get("enabled")) {
        None | Some(Value::Null | Value::Bool(_)) => {}
        Some(_) => u.push("(global) tools.agentToAgent.enabled".to_owned()),
    }
    for entry in openclaw_a2a_entries(root, agent_id) {
        u.push(match entry {
            Some(p) => format!(
                "(global) tools.agentToAgent.allow entry {p:?} admits the shared agent or one of Batonly's agents"
            ),
            None => "(global) tools.agentToAgent.allow".to_owned(),
        });
    }
}

/// What is wrong in `root`'s `tools.agentToAgent.allow`, entry by entry:
/// `Some(entry)` for one that could admit the shared agent or one of
/// Batonly's agents ([`admits_batonly`]), `None` for a list or an entry of
/// the wrong type. Empty when the list is absent or fine.
fn openclaw_a2a_entries(root: &Value, agent_id: &str) -> Vec<Option<String>> {
    match root.pointer("/tools/agentToAgent/allow") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(list)) => list
            .iter()
            .filter_map(|entry| match entry.as_str() {
                Some(p) if admits_batonly(p, agent_id) => Some(Some(p.to_owned())),
                Some(_) => None,
                None => Some(None),
            })
            .collect(),
        Some(_) => vec![None],
    }
}

/// Why `root`'s `tools.agentToAgent.allow` (the file's, or the one the
/// gateway runs) could let B's other agents reach the shared agent or one
/// of Batonly's agents, or `None`: the lockdown's check of that list
/// ([`admits_batonly`]) on its own, for the live config.
#[must_use]
pub fn openclaw_a2a_admits_problem(root: &Value, agent_id: &str) -> Option<String> {
    openclaw_a2a_entries(root, agent_id)
        .into_iter()
        .next()
        .map(|bad| match bad {
            Some(p) => format!(
                "tools.agentToAgent.allow entry {p:?} admits the shared agent or one of Batonly's agents"
            ),
            None => "tools.agentToAgent.allow is not a list of agent IDs".to_owned(),
        })
}

/// The note code for the connector having narrowed agent-to-agent access
/// so that B's other agents can't reach the shared agent's sessions
/// ([`openclaw_sessions_note`]).
pub const OPENCLAW_SESSIONS_NARROWED: &str = "openclaw_sessions_narrowed";

/// The warning code for agent-to-agent access not narrowed (yet): B's other
/// agents can read and post into the shared agent's sessions.
pub const OPENCLAW_SESSIONS_VISIBLE: &str = "openclaw_sessions_visible_to_other_agents";

/// The prefix of the agent IDs Batonly reserves in B's OpenClaw: its Mode 3
/// slots (`rh-slot-<k>`), per-requester copies (`rh-req-*`) and whatever
/// it adds later. One rule for [`openclaw_batonly_agent`],
/// [`admits_batonly`] and [`openclaw_reserved_agents`].
pub const OPENCLAW_RESERVED_AGENT_PREFIX: &str = "rh-";

/// The one agent ID Batonly reserves outside the prefix (Mode 3's template
/// namespace).
const OPENCLAW_RESERVED_AGENT_ID: &str = "mode3";

/// Whether `id` is in Batonly's part of B's OpenClaw agent namespace: the
/// shared agent, any ID starting [`OPENCLAW_RESERVED_AGENT_PREFIX`] (the
/// Mode 3 slots `rh-slot-*`, per-requester copies `rh-req-*`), or the
/// reserved `mode3`. Never one of B's own. The one rule for the
/// agent-to-agent and subagent lists, the reserved-ID refusal and the
/// automations check.
#[must_use]
pub fn openclaw_batonly_agent(id: &str, agent_id: &str) -> bool {
    let id = openclaw_agent_id(id);
    same_agent(&id, agent_id)
        || id.starts_with(OPENCLAW_RESERVED_AGENT_PREFIX)
        || id == OPENCLAW_RESERVED_AGENT_ID
}

/// The agent IDs of `agents.entries`, as OpenClaw keys them (the map key,
/// normalised). `agents.list`, the older array form, is refused by the
/// lockdown, so it is never read here.
fn entry_ids(root: &Value) -> Vec<String> {
    root.pointer("/agents/entries")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(name, _)| openclaw_agent_id(name))
        .collect()
}

/// The `agents.entries` keys of `root` that are in Batonly's reserved
/// namespace ([`openclaw_batonly_agent`]) without being the shared agent:
/// the Mode 3 slots, and any agent of B's own that took a reserved ID
/// (which the caller refuses up front, asking B to rename it: the
/// connector leaves reserved IDs out of every agent-to-agent list).
#[must_use]
pub fn openclaw_reserved_agents(root: &Value, agent_id: &str) -> Vec<String> {
    root.pointer("/agents/entries")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(name, _)| name)
        .filter(|name| !same_agent(name, agent_id) && openclaw_batonly_agent(name, agent_id))
        .cloned()
        .collect()
}

/// The refusal code for an agent of B's own whose ID Batonly reserves.
pub const AGENT_ID_RESERVED: &str = "agent_id_reserved";

/// What B is told about an agent of their own with a reserved ID
/// (`agents.entries.<name>`): [`AGENT_ID_RESERVED`] with the ID as
/// OpenClaw reads it and the reservation it falls under (`rh-` or
/// `mode3`), then what to do.
#[must_use]
pub fn openclaw_reserved_agent_refusal(name: &str) -> String {
    let id = openclaw_agent_id(name);
    let prefix = if id.starts_with(OPENCLAW_RESERVED_AGENT_PREFIX) {
        OPENCLAW_RESERVED_AGENT_PREFIX
    } else {
        OPENCLAW_RESERVED_AGENT_ID
    };
    format!(
        "{AGENT_ID_RESERVED} (agent={id}, prefix={prefix}): agents.entries.{name} is not Batonly's, but Batonly reserves the agent IDs {OPENCLAW_RESERVED_AGENT_PREFIX}* and {OPENCLAW_RESERVED_AGENT_ID}: rename that agent"
    )
}

/// Whether OpenClaw agent pattern `p` (an `agentToAgent.allow` entry)
/// could admit the shared agent or one of Batonly's agents, whether or not
/// that agent exists in any config yet:
/// - an ID: one in the reserved namespace ([`openclaw_batonly_agent`]);
/// - a `*` pattern: one that matches the shared agent or `mode3`, or that
///   some ID starting [`OPENCLAW_RESERVED_AGENT_PREFIX`] could match (every
///   slot `rh-slot-<k>` and every `rh-req-*` among them). A pattern
///   matches such an ID exactly when its text before the first `*` and the
///   prefix agree as far as both go, so `*`, `r*`, `*-0`, `*slot*` and
///   `rh-s*` all do, and `a*` does not.
fn admits_batonly(p: &str, agent_id: &str) -> bool {
    let t = js_trim(p).to_lowercase();
    if t.is_empty() {
        return false;
    }
    let Some((first, _)) = t.split_once('*') else {
        return openclaw_batonly_agent(&t, agent_id);
    };
    first.starts_with(OPENCLAW_RESERVED_AGENT_PREFIX)
        || OPENCLAW_RESERVED_AGENT_PREFIX.starts_with(first)
        || agent_pattern_matches(&t, agent_id)
        || agent_pattern_matches(&t, OPENCLAW_RESERVED_AGENT_ID)
}

/// B's own agents in `root` ([`entry_ids`] without Batonly's), sorted;
/// `main` when there are none (OpenClaw's implicit agent).
fn b_agents(root: &Value, agent_id: &str) -> Vec<String> {
    let mut ids: Vec<String> = entry_ids(root)
        .into_iter()
        .filter(|id| !openclaw_batonly_agent(id, agent_id))
        .collect();
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        ids.push("main".to_owned());
    }
    ids
}

/// Whether `subagents.allowAgents` entry `p` lets an agent spawn work as
/// the shared agent or one of Batonly's agents. OpenClaw reads this list
/// differently from `agentToAgent.allow` (2026.11.3 `normalizeAllowAgents`):
/// each entry is trimmed, a bare `*` means any configured agent, and
/// everything else is an agent ID, normalised ([`openclaw_agent_id`]).
/// There are no patterns: `(rh-slot-0)*` is the ID `rh-slot-0`, and `r*`
/// is the ID `r`.
fn subagent_target_admits(p: &str, agent_id: &str) -> bool {
    let t = js_trim(p);
    !t.is_empty() && (t == "*" || openclaw_batonly_agent(t, agent_id))
}

/// `agents.entries.<id>.subagents.allowAgents` of B's agents: no entry may
/// let them spawn work as the shared agent or one of Batonly's agents
/// ([`subagent_target_admits`]; spawning is gated by this list, not by
/// `tools.agentToAgent`).
fn openclaw_subagent_targets(root: &Value, agent_id: &str, u: &mut Vec<String>) {
    let entries = root.pointer("/agents/entries").and_then(Value::as_object);
    for (name, e) in entries.into_iter().flatten() {
        match e.pointer("/subagents/allowAgents") {
            None | Some(Value::Null) => {}
            Some(Value::Array(list)) => {
                for p in list {
                    match p.as_str() {
                        Some(p) if subagent_target_admits(p, agent_id) => u.push(format!(
                            "agents.entries.{name}.subagents.allowAgents entry {p:?} lets that agent spawn work as the shared agent or one of Batonly's agents"
                        )),
                        Some(_) => {}
                        None => u.push(format!("agents.entries.{name}.subagents.allowAgents")),
                    }
                }
            }
            Some(_) => u.push(format!("agents.entries.{name}.subagents.allowAgents")),
        }
    }
}

/// Who chose the `tools.agentToAgent.allow` the connector last wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum A2aOwner {
    /// The connector derived it from B's agents: derived again at each
    /// start.
    Connector,
    /// B wrote it (the connector only took out what admits Batonly's
    /// agents): kept.
    B,
}

/// The `tools.agentToAgent.allow` the connector writes, who chose it, and
/// the list B's config held when it was written (so a crash between
/// recording and writing can't turn the connector's list into B's).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct A2aAllow {
    /// Who chose it.
    pub owner: A2aOwner,
    /// The list.
    pub list: Vec<String>,
    /// B's config's list before the write.
    #[serde(default)]
    pub previous: Option<Vec<String>>,
}

/// The `tools.agentToAgent.allow` the connector writes into B's config, so
/// that OpenClaw's cross-agent session access never pairs another agent
/// with the shared one (or Batonly's other agents), while B's own agents
/// keep reaching each other. `stored` is what the connector recorded last.
///
/// - The list in B's config is the connector's: none at all; or the one it
///   recorded as its own (or the one it was replacing, if a write was cut
///   short); or that list with only agents removed that no longer exist
///   (`openclaw agents delete` prunes them). Then it is derived again from
///   B's agents ([`b_agents`]), so agents B added are included.
/// - Anything else is B's: kept, without the entries that would admit one
///   of Batonly's agents ([`admits_batonly`]). A pattern among them is
///   replaced by B's own agents it matches. If nothing is left, `[""]`
///   (OpenClaw: a blank entry admits no agent), since an empty list would
///   admit every pair. It stays B's on later starts.
#[must_use]
pub fn openclaw_a2a_allow(root: &Value, agent_id: &str, stored: Option<&A2aAllow>) -> A2aAllow {
    let current: Vec<String> = root
        .pointer("/tools/agentToAgent/allow")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let mine = b_agents(root, agent_id);
    let ids = entry_ids(root);
    let connectors = |s: &A2aAllow| {
        s.owner == A2aOwner::Connector
            && (s.list == current
                || s.previous.as_ref() == Some(&current)
                || (current.iter().all(|c| s.list.contains(c))
                    && s.list
                        .iter()
                        .filter(|e| !current.contains(e))
                        .all(|gone| !ids.contains(&openclaw_agent_id(gone)))))
    };
    let previous = Some(current.clone());
    if current.is_empty() || stored.is_some_and(connectors) {
        return A2aAllow {
            owner: A2aOwner::Connector,
            list: mine,
            previous,
        };
    }
    let mut out: Vec<String> = Vec::new();
    for e in &current {
        if !admits_batonly(e, agent_id) {
            out.push(e.clone());
        } else if e.contains('*') {
            out.extend(mine.iter().filter(|a| agent_pattern_matches(e, a)).cloned());
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|e| seen.insert(e.clone()));
    if out.is_empty() {
        out.push(String::new());
    }
    A2aAllow {
        owner: A2aOwner::B,
        list: out,
        previous,
    }
}

/// Why `root` lets B's other agents reach the shared agent's sessions, or
/// `None`: `tools.agentToAgent` is off, or its `allow` list is set (non
/// empty; no entry may name the shared agent, which the lockdown checks).
#[must_use]
pub fn openclaw_a2a_problem(root: &Value) -> Option<String> {
    let a2a = root.pointer("/tools/agentToAgent");
    if a2a.and_then(|v| v.get("enabled")) == Some(&Value::Bool(false)) {
        return None;
    }
    let set = a2a
        .and_then(|v| v.get("allow"))
        .and_then(Value::as_array)
        .is_some_and(|l| !l.is_empty());
    (!set).then(|| {
        format!(
            "{OPENCLAW_SESSIONS_VISIBLE}: tools.agentToAgent.allow is not set, so B's other OpenClaw agents can read and post into requesters' sessions of the shared agent; the connector writes it at start"
        )
    })
}

/// The doctor's line on agent-to-agent access: `Ok` with the
/// [`OPENCLAW_SESSIONS_NARROWED`] note (the agents kept connected, and
/// `tools.sessions.visibility`, which the connector does not change), or
/// `Err` with the [`OPENCLAW_SESSIONS_VISIBLE`] warning while it is not
/// narrowed (before the connector's first start on this config).
///
/// # Errors
///
/// The warning.
pub fn openclaw_sessions_note(root: &Value) -> Result<String, String> {
    if let Some(w) = openclaw_a2a_problem(root) {
        return Err(w);
    }
    let a2a = root.pointer("/tools/agentToAgent");
    let agents = if a2a.and_then(|v| v.get("enabled")) == Some(&Value::Bool(false)) {
        "none (tools.agentToAgent.enabled is false)".to_owned()
    } else {
        a2a.and_then(|v| v.get("allow"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|v| format!("{:?}", v.as_str().unwrap_or("")))
            .collect::<Vec<_>>()
            .join(",")
    };
    let visibility = root
        .pointer("/tools/sessions/visibility")
        .and_then(Value::as_str)
        .unwrap_or("all");
    Ok(format!(
        "{OPENCLAW_SESSIONS_NARROWED} (agents={agents}, visibility={visibility}): only these agents reach each other's sessions; the shared agent's sessions are out of their reach. tools.sessions.visibility is left as it is (OpenClaw checks the agent-to-agent list for every cross-agent access)"
    ))
}

/// Every reviewed tool must be denied by name ([`OPENCLAW_REVIEWED_DENY`]),
/// and the entry's `skills` list is exact ([`openclaw_entry_skills`]).
fn openclaw_reviewed_deny(
    entry: &Value,
    deny: &BTreeSet<String>,
    agent_id: &str,
    u: &mut Vec<String>,
) {
    let missing: Vec<&str> = OPENCLAW_REVIEWED_DENY
        .iter()
        .copied()
        .filter(|t| !deny.contains(*t))
        .collect();
    if !missing.is_empty() {
        u.push(format!(
            "tools.deny is missing reviewed tools ({})",
            missing.join(", ")
        ));
    }
    openclaw_entry_skills(entry, deny, agent_id, u);
}

/// The shared entry's `skills` (#427, OC-09). Without an entry `skills`
/// list OpenClaw takes every installed skill as the agent's: its bundled
/// ones, B's managed (`<state dir>/skills`) and personal
/// (`~/.agents/skills`) ones (`resolveEffectiveAgentSkillFilter`; an
/// absent key falls back to `agents.defaults.skills`, and no list there
/// means all). It lists their names, descriptions and paths in the system
/// prompt and lets `skills_read` load them. So the list is mandatory,
/// whatever the tool policy: a list of distinct skill names
/// ([`crate::shared_skills::valid_name`]), `[]` for none. With `[]`,
/// `skills_read` must be denied too, as the template does: the shared
/// agent then has exactly the Phase 1 tools.
fn openclaw_entry_skills(
    entry: &Value,
    deny: &BTreeSet<String>,
    agent_id: &str,
    u: &mut Vec<String>,
) {
    let at = format!("agents.entries.{agent_id}.skills");
    let Some(v) = entry.get("skills") else {
        u.push(format!(
            "{at} is missing: OpenClaw would give the shared agent every installed skill, B's own and its bundled ones included (the connector writes the approved list, [] for none)"
        ));
        return;
    };
    let Some(list) = v.as_array() else {
        u.push(format!("{at} is not a list of skill names"));
        return;
    };
    let mut seen = BTreeSet::new();
    for k in list {
        match k.as_str() {
            Some(n) if crate::shared_skills::valid_name(n) && seen.insert(n) => {}
            _ => {
                u.push(format!(
                    "{at} holds {k}, which is not a skill name or is listed twice"
                ));
                return;
            }
        }
    }
    if list.is_empty() && !deny.contains(OPENCLAW_SKILL_READ_TOOL) {
        u.push(format!(
            "tools.deny is missing {OPENCLAW_SKILL_READ_TOOL} while {at} is empty (no shared skill)"
        ));
    }
}

/// Check an OpenClaw `sandbox` against the template. The Phase 1 template
/// runs no sandbox backend at all (remote backends are Mode 3, Phase 2, and
/// no local backend has been reviewed), so `backend` must be absent and
/// `mode` absent or `"off"`; any `ssh` block is refused, `workspaceAccess`
/// must be `none` and docker bind mounts are refused.
fn openclaw_sandbox(s: &Value, scope: &str, u: &mut Vec<String>) {
    keys_in(
        Some(s),
        &[
            "mode",
            "backend",
            "scope",
            "workspaceAccess",
            "ssh",
            "docker",
        ],
        scope,
        u,
    );
    match s.get("backend") {
        None | Some(Value::Null) => {}
        Some(Value::String(b)) if b.eq_ignore_ascii_case("ssh") => {
            u.push(format!("{scope}backend {b} (remote backends are Phase 2)"));
        }
        Some(b) => u.push(format!(
            "{scope}backend {b} (no sandbox backend in Phase 1)"
        )),
    }
    match s.get("mode") {
        None | Some(Value::Null) => {}
        Some(Value::String(m)) if m == "off" => {}
        Some(m) => u.push(format!("{scope}mode {m} (only \"off\" in Phase 1)")),
    }
    if s.get("ssh").is_some() {
        u.push(format!("{scope}ssh (remote backends are Phase 2)"));
    }
    // The sandbox must not see B's workspace.
    match s.get("workspaceAccess") {
        None => {}
        Some(Value::String(a)) if a == "none" => {}
        Some(other) => u.push(format!("{scope}workspaceAccess {other} (only \"none\")")),
    }
    let docker = s.get("docker");
    keys_in(
        docker,
        &["image", "network", "binds"],
        &format!("{scope}docker."),
        u,
    );
    if docker
        .and_then(|d| d.get("binds"))
        .is_some_and(|b| !matches!(b, Value::Null) && b.as_array().is_none_or(|a| !a.is_empty()))
    {
        u.push(format!(
            "{scope}docker.binds (bind mounts expose B's files)"
        ));
    }
}

/// OpenClaw's workspace for an entry with none, when `agents.defaults` sets
/// none either.
pub const OPENCLAW_DEFAULT_WORKSPACE: &str = "~/.openclaw/workspace";

/// The shared agent's `workspace` must be the connector's own directory,
/// `<absolute path>/batonly-shared/<agent id>`
/// ([`OPENCLAW_SHARED_WORKSPACE_DIR`]), and must not equal, contain or sit
/// inside another entry's or the default workspace. The other workspaces are
/// normalised first: `~` expanded, relative paths resolved against
/// `config_dir`, `.`, `..` and `//` collapsed, compared case-insensitively.
/// An entry without a workspace uses `agents.defaults.workspace`, else
/// [`OPENCLAW_DEFAULT_WORKSPACE`].
fn openclaw_workspace(
    entries: Option<&Value>,
    defaults: Option<&Value>,
    agent_id: &str,
    config_dir: Option<&Path>,
    u: &mut Vec<String>,
) {
    let Some(Value::Object(all)) = entries else {
        return;
    };
    let ours = all
        .get(agent_id)
        .and_then(|e| e.get("workspace"))
        .and_then(Value::as_str);
    let Some(ours) = ours.filter(|w| workspace_matches_template(w, agent_id)) else {
        u.push(format!(
            "workspace must be an absolute path ending in {OPENCLAW_SHARED_WORKSPACE_DIR}/{agent_id}"
        ));
        return;
    };
    let ours = normalise_path(ours, None).unwrap_or_default();
    for (who, theirs) in other_workspaces(all, defaults, agent_id) {
        match normalise_path(&theirs, config_dir) {
            Some(t) if components_overlap(&ours, &t) => {
                u.push(format!("{OPENCLAW_WORKSPACE_OVERLAPS}{who}.workspace"));
            }
            Some(_) => {}
            None => u.push(format!("{who}.workspace {theirs} cannot be resolved")),
        }
    }
}

/// The effective workspace of every entry but `agent_id`, and the default.
fn other_workspaces(
    all: &serde_json::Map<String, Value>,
    defaults: Option<&Value>,
    agent_id: &str,
) -> Vec<(String, String)> {
    let default = defaults
        .and_then(|d| d.get("workspace"))
        .and_then(Value::as_str)
        .unwrap_or(OPENCLAW_DEFAULT_WORKSPACE)
        .to_owned();
    let mut out: Vec<(String, String)> = all
        .iter()
        .filter(|(n, _)| n.as_str() != agent_id)
        .map(|(n, e)| {
            let w = e.get("workspace").and_then(Value::as_str);
            (
                format!("entries.{n}"),
                w.map_or_else(|| default.clone(), str::to_owned),
            )
        })
        .collect();
    out.push(("agents.defaults".to_owned(), default));
    out
}

/// Whether `w` is the shared workspace's template path: Unix
/// [`workspace_matches_unix_template`], Windows
/// [`workspace_matches_windows_template`].
fn workspace_matches_template(w: &str, agent_id: &str) -> bool {
    if cfg!(windows) {
        workspace_matches_windows_template(w, agent_id)
    } else {
        workspace_matches_unix_template(w, agent_id)
    }
}

/// `/<components>/batonly-shared/<agent id>`: `/` only, no empty, `.`,
/// `..` or `~` component.
#[must_use]
pub fn workspace_matches_unix_template(w: &str, agent_id: &str) -> bool {
    let parts: Vec<&str> = w.split('/').collect();
    w.starts_with('/')
        && parts.len() >= 3
        && parts[1..]
            .iter()
            .all(|p| !p.is_empty() && *p != "." && *p != ".." && !p.contains('~'))
        && parts[parts.len() - 2] == OPENCLAW_SHARED_WORKSPACE_DIR
        && parts[parts.len() - 1] == agent_id
}

/// `X:\<components>\batonly-shared\<agent id>`, the plain form the
/// connector writes ([`canonical_plain`]): a drive letter, `\` only (no
/// `/`), and no component that is empty, `.` or `..`, holds `~` (an 8.3
/// short name), holds `:` (an alternate data stream), or ends in `.` or a
/// space (Windows drops those, so `batonly-shared.` would name
/// `batonly-shared`). A verbatim (`\\?\`), device (`\\.\`) or UNC path
/// never matches.
#[must_use]
pub fn workspace_matches_windows_template(w: &str, agent_id: &str) -> bool {
    if !is_drive_absolute(w) || w.contains('/') {
        return false;
    }
    let parts: Vec<&str> = w[3..].split('\\').collect();
    parts.len() >= 2
        && parts
            .iter()
            .all(|p| !p.is_empty() && !p.contains(['~', ':']) && !p.ends_with(['.', ' ']))
        && parts[parts.len() - 2] == OPENCLAW_SHARED_WORKSPACE_DIR
        && parts[parts.len() - 1] == agent_id
}

/// `X:\` at the start: a plain Windows drive-absolute path.
fn is_drive_absolute(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
}

/// [`std::fs::canonicalize`] in the plain form the OpenClaw config holds.
/// On Windows canonicalize always answers in the verbatim form
/// (`\\?\C:\...`); the `\\?\` is dropped, and an answer with no plain
/// drive form (a device, volume or network path) is an error, since the
/// shared workspace's template takes only `X:\...`
/// ([`workspace_matches_windows_template`]). On Unix it is canonicalize.
///
/// # Errors
///
/// Canonicalize's error, or (Windows) no plain drive form.
pub fn canonical_plain(p: &Path) -> std::io::Result<PathBuf> {
    let c = std::fs::canonicalize(p)?;
    if !cfg!(windows) {
        return Ok(c);
    }
    let plain = without_verbatim(&c);
    if plain.to_str().is_some_and(is_drive_absolute) {
        Ok(plain)
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "{} is not on a drive letter (a device, volume or network path)",
                c.display()
            ),
        ))
    }
}

/// The home directory (`$HOME`, else `%USERPROFILE%`).
fn home_dir() -> Option<String> {
    ["HOME", "USERPROFILE"]
        .iter()
        .find_map(|v| std::env::var(v).ok().filter(|h| !h.is_empty()))
}

/// A path as components from the root: `~` expanded, relative
/// paths joined to `base`, `.`, `..` and empty components collapsed, `/` and
/// `\` both separators, a drive prefix kept as the first component. `None`
/// when `~` or a relative path cannot be resolved.
fn normalise_path(path: &str, base: Option<&Path>) -> Option<Vec<String>> {
    // Windows: `\\?\C:\x` is `C:\x` (both sides of every comparison).
    let plain = if cfg!(windows) {
        strip_verbatim_str(path)
    } else {
        None
    };
    let path = plain.as_deref().unwrap_or(path);
    let expanded = if path == "~" || path.starts_with("~/") || path.starts_with("~\\") {
        format!("{}{}", home_dir()?, &path[1..])
    } else if path.starts_with('~') {
        return None;
    } else {
        path.to_owned()
    };
    let is_abs =
        |p: &str| p.starts_with('/') || p.starts_with('\\') || p.as_bytes().get(1) == Some(&b':');
    let full = if is_abs(&expanded) {
        expanded
    } else {
        let base = base?.to_string_lossy().into_owned();
        if !is_abs(&base) {
            return None;
        }
        format!("{base}/{expanded}")
    };
    let mut out: Vec<String> = Vec::new();
    for c in full.split(['/', '\\']) {
        match c {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            c => out.push(c.to_owned()),
        }
    }
    Some(out)
}

/// The path [`normalise_path`]'s components name: `X:\a\b` when the first is
/// a Windows drive (on Windows), else `/a/b`.
fn components_path(t: &[String]) -> PathBuf {
    match t.split_first() {
        Some((drive, rest))
            if cfg!(windows) && drive.len() == 2 && is_drive_absolute(&format!("{drive}\\")) =>
        {
            PathBuf::from(format!("{drive}\\{}", rest.join("\\")))
        }
        _ => PathBuf::from(format!("/{}", t.join("/"))),
    }
}

/// Whether either component path is the other or inside it, ignoring case
/// (macOS and Windows file systems are case-insensitive by default; on the
/// others this only refuses more).
fn components_overlap(a: &[String], b: &[String]) -> bool {
    let within = |x: &[String], y: &[String]| {
        y.len() <= x.len()
            && x.iter()
                .zip(y)
                .all(|(p, q)| p.to_lowercase() == q.to_lowercase())
    };
    within(a, b) || within(b, a)
}

/// How the lockdown starts the problem of a workspace of B's own that
/// overlaps the shared one, in the file ([`SharedAgentTools`]) and on disk
/// ([`check_openclaw_workspace_on_disk`]).
pub const OPENCLAW_WORKSPACE_OVERLAPS: &str = "workspace overlaps ";

/// After `workspace <path>` in [`check_openclaw_workspace_on_disk`]: the
/// shared workspace could not be read (missing, or not reachable).
pub const OPENCLAW_WORKSPACE_UNREADABLE: &str = ": ";

/// After `workspace <path>` in [`check_openclaw_workspace_on_disk`]: the
/// written path is not the canonical one.
pub const OPENCLAW_WORKSPACE_IS_REALLY: &str = " is really ";

/// After a component of the shared workspace's path in
/// [`check_openclaw_workspace_on_disk`]: it is a link (or a junction).
pub const OPENCLAW_WORKSPACE_LINK: &str = " is a symlink";

/// How [`check_openclaw_workspace_on_disk`] starts the problem of one of
/// [`OPENCLAW_DREAMING_ARTEFACTS`] in the shared workspace.
pub const OPENCLAW_WORKSPACE_HOLDS: &str = "workspace holds ";

/// What one problem of [`check_openclaw_workspace_on_disk`] is (C105, for
/// the doctor's words): every one of its problems is built from the
/// constants above, so this reads them back without guessing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnDiskProblem {
    /// A workspace of B's own overlaps the shared one.
    Overlap,
    /// A link (or junction) on the shared workspace's path.
    Link,
    /// The written path is not the canonical one.
    Spelling,
    /// One of [`OPENCLAW_DREAMING_ARTEFACTS`] is in the shared workspace.
    DreamingFiles,
    /// The shared workspace could not be read (missing, or not reachable).
    Unreadable,
    /// Anything else (no entry, no workspace, not the template's path, an
    /// own agent's workspace that cannot be resolved).
    Other,
}

/// [`OnDiskProblem`] of `problem`, one problem of
/// [`check_openclaw_workspace_on_disk`] for the shared workspace `ours`
/// (its entry's `workspace`, as written).
#[must_use]
pub fn openclaw_on_disk_problem(problem: &str, ours: &str) -> OnDiskProblem {
    if problem.starts_with(OPENCLAW_WORKSPACE_OVERLAPS) {
        return OnDiskProblem::Overlap;
    }
    if problem.starts_with(OPENCLAW_WORKSPACE_HOLDS) {
        return OnDiskProblem::DreamingFiles;
    }
    if problem.ends_with(OPENCLAW_WORKSPACE_LINK) {
        return OnDiskProblem::Link;
    }
    match problem.strip_prefix(&format!("workspace {ours}")) {
        Some(r) if r.starts_with(OPENCLAW_WORKSPACE_IS_REALLY) => OnDiskProblem::Spelling,
        Some(r) if r.starts_with(OPENCLAW_WORKSPACE_UNREADABLE) => OnDiskProblem::Unreadable,
        _ => OnDiskProblem::Other,
    }
}

/// Whether a workspace of B's own (an entry's, or the default one) overlaps
/// the shared agent's as `root` writes them (C105), as [`SharedAgentTools`]
/// judges it.
#[must_use]
pub fn openclaw_workspace_overlaps(
    root: &Value,
    agent_id: &str,
    config_dir: Option<&Path>,
) -> bool {
    let agents = root.get("agents");
    let mut u = Vec::new();
    openclaw_workspace(
        agents.and_then(|a| a.get("entries")),
        agents.and_then(|a| a.get("defaults")),
        agent_id,
        config_dir,
        &mut u,
    );
    u.iter().any(|p| p.starts_with(OPENCLAW_WORKSPACE_OVERLAPS))
}

/// What [`SharedAgentTools::from_openclaw_config_with_lookup`] refuses of
/// B's own agents for the lookup tool (C62): each must deny its tools by
/// name while `mcp` is there, and with none of B's listed,
/// `agents.ownership` must be `"explicit"`. The `mcp` section itself is
/// not judged here. Empty when nothing is refused. The connector's write
/// adds the names to every agent of B's (`shared_config::lookup_patch`).
#[must_use]
pub fn openclaw_lookup_deny_problems(
    root: &Value,
    agent_id: &str,
    lookup: Option<&crate::lookup::give::Launch>,
) -> Vec<String> {
    let mut u = Vec::new();
    openclaw_lookup(root, agent_id, lookup, &mut u);
    u.retain(|p| !p.starts_with("mcp "));
    u
}

/// The startup check the runtime adapter (#72) runs on B's disk, after
/// [`SharedAgentTools::check`] passes: the shared agent's workspace must
/// exist, be its own canonical path (no symlink in any component, no
/// different spelling), and not overlap the canonical path of any other
/// entry's or the default workspace, and it must hold none of
/// [`OPENCLAW_DREAMING_ARTEFACTS`] (#428; the adapter removes them at start
/// with [`purge_openclaw_dreaming`]). `config_dir` resolves relative paths.
///
/// # Errors
///
/// [`LockdownError`] listing every problem, or a parse error as a problem.
pub fn check_openclaw_workspace_on_disk(
    json5_text: &str,
    agent_id: &str,
    config_dir: Option<&Path>,
) -> Result<(), LockdownError> {
    let fail = |problems: Vec<String>| LockdownError {
        runtime: OC,
        agent: agent_id.to_owned(),
        problems,
    };
    let root: Value =
        json5::from_str(json5_text).map_err(|e| fail(vec![format!("cannot parse: {e}")]))?;
    let agents = root.get("agents");
    let Some(Value::Object(all)) = agents.and_then(|a| a.get("entries")) else {
        return Err(fail(vec!["no agents.entries".to_owned()]));
    };
    let Some(ours) = all
        .get(agent_id)
        .and_then(|e| e.get("workspace"))
        .and_then(Value::as_str)
    else {
        return Err(fail(vec!["no workspace".to_owned()]));
    };
    // The template first, here too (defence in depth: every caller runs the
    // lockdown before this check). On Windows a UNC spelling of our own
    // workspace (`\\localhost\C$\...`) canonicalises to itself, so the
    // comparison below would pass it, and its components would never
    // overlap B's `C:\...` workspaces.
    if !workspace_matches_template(ours, agent_id) {
        return Err(fail(vec![format!(
            "workspace must be an absolute path ending in {OPENCLAW_SHARED_WORKSPACE_DIR}/{agent_id}"
        )]));
    }
    let mut problems = Vec::new();
    let ours_path = PathBuf::from(ours);
    // Windows: compared without the `\\?\` canonicalize adds, as written
    // ([`canonical_plain`]). Canonicalize resolves every symlink and
    // junction, so a link anywhere in the path still makes the two differ.
    let canonical = match std::fs::canonicalize(&ours_path) {
        Ok(c) => without_verbatim(&c),
        Err(e) => {
            return Err(fail(vec![format!(
                "workspace {ours}{OPENCLAW_WORKSPACE_UNREADABLE}{e}"
            )]));
        }
    };
    if canonical != ours_path {
        problems.push(format!(
            "workspace {ours}{OPENCLAW_WORKSPACE_IS_REALLY}{} (symlink or other spelling)",
            canonical.display()
        ));
    }
    let mut prefix = PathBuf::new();
    for c in ours_path.components() {
        prefix.push(c);
        // A bare Windows drive (`C:`) is the current directory on it, not a
        // component of the path: checked from `C:\` on.
        if !prefix.has_root() {
            continue;
        }
        // On Windows `is_symlink` is true for junctions too (name-surrogate
        // reparse points).
        if std::fs::symlink_metadata(&prefix).is_ok_and(|m| m.file_type().is_symlink()) {
            problems.push(format!("{}{OPENCLAW_WORKSPACE_LINK}", prefix.display()));
        }
    }
    // Memory dreaming's output (#428): purged at every start, so one here
    // came back while the connector ran.
    for name in OPENCLAW_DREAMING_ARTEFACTS {
        if std::fs::symlink_metadata(canonical.join(name)).is_ok() {
            problems.push(format!(
                "{OPENCLAW_WORKSPACE_HOLDS}{name}, which OpenClaw memory dreaming writes from every requester's sessions (restart the connector to remove it, and keep dreaming off)"
            ));
        }
    }
    let ours_c = normalise_path(&canonical.to_string_lossy(), None).unwrap_or_default();
    on_disk_overlaps(
        all,
        agents.and_then(|a| a.get("defaults")),
        agent_id,
        &ours_c,
        config_dir,
        &mut problems,
    );
    if problems.is_empty() {
        Ok(())
    } else {
        Err(fail(problems))
    }
}

/// The overlap part of [`check_openclaw_workspace_on_disk`]: each of B's
/// workspaces (canonical when it exists) against `ours_c`, the shared one
/// normalised.
fn on_disk_overlaps(
    all: &serde_json::Map<String, Value>,
    defaults: Option<&Value>,
    agent_id: &str,
    ours_c: &[String],
    config_dir: Option<&Path>,
    problems: &mut Vec<String>,
) {
    for (who, theirs) in other_workspaces(all, defaults, agent_id) {
        let Some(t) = normalise_path(&theirs, config_dir) else {
            problems.push(format!("{who}.workspace {theirs} cannot be resolved"));
            continue;
        };
        // Canonicalise the other side too when it exists, without the
        // Windows `\\?\` (as ours).
        let t = std::fs::canonicalize(components_path(&t))
            .ok()
            .and_then(|c| normalise_path(&without_verbatim(&c).to_string_lossy(), None))
            .unwrap_or(t);
        if components_overlap(ours_c, &t) {
            problems.push(format!("{OPENCLAW_WORKSPACE_OVERLAPS}{who}.workspace"));
        }
    }
}

/// C105: what [`check_openclaw_workspace_on_disk`] would refuse besides
/// the shared workspace not being there, with `ours` (the path the start
/// creates, not there yet) standing for it: B's workspaces overlapping it
/// on disk, or not resolvable. Empty when nothing is refused.
#[must_use]
pub fn openclaw_missing_workspace_problems(
    root: &Value,
    agent_id: &str,
    ours: &Path,
    config_dir: Option<&Path>,
) -> Vec<String> {
    let agents = root.get("agents");
    let Some(Value::Object(all)) = agents.and_then(|a| a.get("entries")) else {
        return vec!["no agents.entries".to_owned()];
    };
    let Some(ours_c) = normalise_path(&ours.to_string_lossy(), None) else {
        return vec![format!("workspace {} cannot be resolved", ours.display())];
    };
    let mut problems = Vec::new();
    on_disk_overlaps(
        all,
        agents.and_then(|a| a.get("defaults")),
        agent_id,
        &ours_c,
        config_dir,
        &mut problems,
    );
    problems
}

/// Report `$include` keys and strings with `${` (substitution) anywhere.
fn json_indirection(v: &Value, path: &str, u: &mut Vec<String>) {
    match v {
        Value::String(s) if s.contains("${") => {
            u.push(format!("{} uses ${{...}} substitution", path_or_root(path)));
        }
        Value::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                json_indirection(x, &format!("{path}[{i}]"), u);
            }
        }
        Value::Object(o) => {
            for (k, x) in o {
                let p = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                if k == "$include" {
                    u.push(format!("{p} (includes are not in the template)"));
                } else if k.contains("${") {
                    u.push(format!("{p} uses ${{...}} substitution"));
                }
                json_indirection(x, &p, u);
            }
        }
        _ => {}
    }
}

fn path_or_root(path: &str) -> &str {
    if path.is_empty() { "(root)" } else { path }
}

/// Whether `host` names this machine: empty, `localhost` (and
/// `*.localhost`, `*.local`), a loopback or unspecified address (127.0.0.0/8,
/// `::1`, `0.0.0.0`, `::`, IPv4-mapped forms), a numeric form that is not a
/// plain dotted quad, or one of this machine's own host names.
#[must_use]
pub fn is_local_host(host: &str) -> bool {
    let h = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if h.is_empty()
        || h == "localhost"
        || h.ends_with(".localhost")
        || std::path::Path::new(&h)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("local"))
    {
        return true;
    }
    if let Ok(ip) = h.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified(),
            std::net::IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6
                        .to_ipv4_mapped()
                        .is_some_and(|v4| v4.is_loopback() || v4.is_unspecified())
            }
        };
    }
    // `127.1`, `2130706433`, `0x7f000001`: numeric forms resolvers accept.
    if h.chars().all(|c| c.is_ascii_digit() || c == '.') || h.starts_with("0x") {
        return true;
    }
    let short = h.split('.').next().unwrap_or_default();
    local_hostnames()
        .iter()
        .any(|n| *n == h || n.split('.').next() == Some(short))
}

/// `hostname`, without B's keys' variables in its environment.
fn hostname_command() -> std::process::Command {
    let mut hostname = std::process::Command::new("hostname");
    crate::starter::scrub_env(&mut hostname);
    hostname
}

/// This machine's host names, lowercase: `$HOSTNAME`, `$COMPUTERNAME` and
/// the output of `hostname`.
fn local_hostnames() -> Vec<String> {
    let mut names: Vec<String> = ["HOSTNAME", "COMPUTERNAME"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .collect();
    if let Ok(out) = hostname_command().output()
        && out.status.success()
    {
        names.push(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    names
        .into_iter()
        .map(|n| n.trim().trim_end_matches('.').to_ascii_lowercase())
        .filter(|n| !n.is_empty())
        .collect()
}

/// `bindings` route channels to agents (the exact template is checked by
/// `shared_config::check_routes`, with the same normalisation; change both
/// together). The shared agent may be bound only
/// to `a2a`, and no other agent may be bound to `a2a` (the channel name as
/// OpenClaw normalises it, any account); a binding of a shape the template
/// does not use is untrusted.
fn openclaw_bindings(v: Option<&Value>, agent_id: &str, u: &mut Vec<String>) {
    let items = match v {
        None | Some(Value::Null) => return,
        Some(Value::Array(items)) => items,
        Some(_) => {
            u.push("bindings".to_owned());
            return;
        }
    };
    for (i, b) in items.iter().enumerate() {
        let known = b.as_object().is_some_and(|o| {
            o.keys().all(|k| k == "agentId" || k == "match")
                && o.get("agentId").is_some_and(Value::is_string)
                && o.get("match").and_then(Value::as_object).is_some_and(|m| {
                    m.keys().all(|k| k == "channel" || k == "accountId")
                        && m.get("channel").is_some_and(Value::is_string)
                })
        });
        if !known {
            u.push(format!("bindings[{i}]"));
            continue;
        }
        let agent = b.get("agentId").and_then(Value::as_str).unwrap_or_default();
        let channel = b
            .pointer("/match/channel")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let a2a = openclaw_channel_id(channel) == "a2a";
        if same_agent(agent, agent_id) && !a2a {
            u.push(format!("bindings[{i}] (agent bound to channel {channel})"));
        }
        if !same_agent(agent, agent_id) && a2a {
            u.push(format!("bindings[{i}] (agent {agent} bound to a2a)"));
        }
    }
}

/// `channels`: the `a2a` channel must expose exactly the shared agent, with
/// only the template's keys; no other channel may name the shared agent in
/// any spelling OpenClaw reads as its ID (`defaultAgent` or anything else
/// would route B's own chats to it).
fn openclaw_channels(v: Option<&Value>, agent_id: &str, u: &mut Vec<String>) {
    let channels = match v {
        Some(Value::Object(c)) => c,
        None | Some(Value::Null) => {
            u.push(format!("channels.a2a.exposeAgents must be [{agent_id:?}]"));
            return;
        }
        Some(_) => {
            u.push("channels".to_owned());
            return;
        }
    };
    for (name, c) in channels {
        if name == "a2a" {
            keys_in(
                Some(c),
                &["enabled", "replyTimeoutMs", "exposeAgents", "peers"],
                "channels.a2a.",
                u,
            );
            let exposed = c.get("exposeAgents").and_then(Value::as_array);
            if !exposed.is_some_and(|e| e.len() == 1 && e[0].as_str() == Some(agent_id)) {
                u.push(format!("channels.a2a.exposeAgents must be [{agent_id:?}]"));
            }
            match c.get("peers") {
                None | Some(Value::Null) => {}
                Some(Value::Object(peers)) => {
                    for (p, cfg) in peers {
                        keys_in(
                            Some(cfg),
                            &["token"],
                            &format!("channels.a2a.peers.{p}."),
                            u,
                        );
                    }
                }
                Some(_) => u.push("channels.a2a.peers".to_owned()),
            }
        } else if mentions(c, agent_id) {
            u.push(format!("channels.{name} names the shared agent"));
        }
    }
    if !channels.contains_key("a2a") {
        u.push(format!("channels.a2a.exposeAgents must be [{agent_id:?}]"));
    }
}

/// Whether key `k` of a channel's config selects agents: `agentFilter`, or
/// a key whose lowercase form ends in `agent`, `agents`, `agentid` or
/// `agentids` (`defaultAgent`, `exposeAgents`, `agentIds`, ...).
fn is_agent_key(k: &str) -> bool {
    let k = k.to_lowercase();
    k == "agentfilter"
        || ["agent", "agents", "agentid", "agentids"]
            .iter()
            .any(|end| k.ends_with(end))
}

/// Whether `v` (a channel's config) names agent `id`: any string, key or
/// value, that is exactly `id`, and under an agent-selecting key
/// ([`is_agent_key`]) any spelling OpenClaw reads as `id`. Other strings
/// (labels, bot names) are not read as agent IDs here; see
/// [`openclaw_channel_warnings`].
fn mentions(v: &Value, id: &str) -> bool {
    match v {
        Value::String(x) => x == id,
        Value::Array(a) => a.iter().any(|x| mentions(x, id)),
        Value::Object(o) => o
            .iter()
            .any(|(k, x)| k == id || mentions(x, id) || (is_agent_key(k) && selects(x, id))),
        _ => false,
    }
}

/// Whether `x` names agent `id` as OpenClaw normalises agent IDs. A blank
/// string names no agent (OpenClaw reads it as unset, not `main`).
fn names_agent(x: &str, id: &str) -> bool {
    !js_trim(x).is_empty() && same_agent(x, id)
}

/// Whether the value of an agent-selecting key names agent `id` as OpenClaw
/// normalises agent IDs: the string; a list's strings, and the `id` of a
/// list's objects; a map's keys, and the lists among its values.
fn selects(v: &Value, id: &str) -> bool {
    match v {
        Value::String(x) => names_agent(x, id),
        Value::Array(a) => a.iter().any(|x| match x {
            Value::String(s) => names_agent(s, id),
            Value::Object(o) => o
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|s| names_agent(s, id)),
            _ => false,
        }),
        Value::Object(o) => o
            .iter()
            .any(|(k, x)| names_agent(k, id) || (x.is_array() && selects(x, id))),
        _ => false,
    }
}

/// Strings in B's other channels (not `a2a`) that OpenClaw would read as
/// the shared agent's ID but that are neither exactly it nor under an
/// agent-selecting key (so the lockdown does not refuse them): a label or
/// a key that may select an agent in a way the lockdown does not know.
/// For a warning at start, never a refusal.
#[must_use]
pub fn openclaw_channel_warnings(root: &Value, agent_id: &str) -> Vec<String> {
    fn walk(v: &Value, id: &str, path: &str, out: &mut Vec<String>) {
        match v {
            Value::String(x) if x != id && names_agent(x, id) => out.push(path.to_owned()),
            Value::Array(a) => {
                for (i, x) in a.iter().enumerate() {
                    walk(x, id, &format!("{path}[{i}]"), out);
                }
            }
            Value::Object(o) => {
                for (k, x) in o {
                    let at = format!("{path}.{k}");
                    if k != id && names_agent(k, id) {
                        out.push(at.clone());
                    }
                    walk(x, id, &at, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    if let Some(channels) = root.get("channels").and_then(Value::as_object) {
        for (name, c) in channels {
            if name != "a2a" {
                walk(c, agent_id, &format!("channels.{name}"), &mut out);
            }
        }
    }
    out
}

/// Whether `agent_id` is B's own OpenClaw agent. Keys that could select an
/// agent but that the lockdown cannot read go to `u`: unknown keys under
/// `agents` and `agents.defaults`, and a selection key whose value is not a
/// plain string or an object with only an `agentId` or `id` string.
fn openclaw_owner(
    agents: Option<&Value>,
    entry: &Value,
    agent_id: &str,
    u: &mut Vec<String>,
) -> bool {
    // The agent a selection value names, or None if its shape is unknown.
    let selected = |v: &Value| -> Option<String> {
        match v {
            Value::String(s) => Some(s.clone()),
            Value::Object(o) if o.len() == 1 => o
                .get("agentId")
                .or_else(|| o.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            _ => None,
        }
    };
    let mut owner = same_agent(agent_id, "main");
    for k in OPENCLAW_ENTRY_FLAGS {
        if entry
            .get(*k)
            .is_some_and(|v| !matches!(v, Value::Null | Value::Bool(false)))
        {
            owner = true;
        }
    }
    match entry.get("id") {
        None => {}
        Some(Value::String(id)) if same_agent(id, agent_id) => {}
        // `id: "main"` is the owner's agent under another key.
        Some(Value::String(id)) if same_agent(id, "main") => owner = true,
        Some(_) => u.push("id".to_owned()),
    }
    let mut scan = |scope: &str, o: &serde_json::Map<String, Value>, known: &[&str]| {
        for (k, v) in o {
            if OPENCLAW_SELECTION_KEYS.contains(&k.as_str()) {
                match selected(v) {
                    Some(s) => owner |= same_agent(&s, agent_id),
                    None => u.push(format!("{scope}{k}")),
                }
            } else if !known.contains(&k.as_str()) {
                u.push(format!("{scope}{k}"));
            }
        }
    };
    match agents {
        Some(Value::Object(a)) => {
            scan("agents.", a, OPENCLAW_AGENTS_KEYS);
            match a.get("defaults") {
                None | Some(Value::Null) => {}
                Some(Value::Object(d)) => scan("agents.defaults.", d, OPENCLAW_DEFAULTS_KEYS),
                Some(_) => u.push("agents.defaults".to_owned()),
            }
        }
        _ => u.push("agents".to_owned()),
    }
    owner
}

/// `platform_hints` of the Hermes template (#182, #424).
fn hermes_a2a_hint(hints: &Yaml, u: &mut Vec<String>) {
    // The template's rules for asking A a question (#182) and for not
    // handing over skill instructions (#424), appended to Hermes's A2A
    // platform hint: exactly the template's text, which must be there (a
    // home without the disclosure rule is refused, #424). Any other text
    // would go into the shared agent's system prompt (it could tell the
    // agent to ignore Hermes's warning that a peer's message is untrusted),
    // a `replace` would drop that warning, and another platform's hint is
    // not the shared agent's business.
    hash_keys(hints, &["a2a"], "platform_hints.", u);
    let hint = &hints["a2a"];
    hash_keys(hint, &["append"], "platform_hints.a2a.", u);
    match &hint["append"] {
        Yaml::String(s) if crate::runtime::hermes::profile::is_a2a_hint_append(s) => {}
        Yaml::String(s)
            if crate::runtime::hermes::profile::A2A_HINT_APPEND_EARLIER.contains(&s.as_str()) =>
        {
            u.push(hermes_hint_earlier_finding());
        }
        Yaml::BadValue | Yaml::Null => u.push(hermes_hint_missing_finding()),
        _ => u.push("platform_hints.a2a.append (only the template's text)".to_owned()),
    }
}

/// The Hermes template: reviewed keys only, and exact values for the
/// security-relevant ones (memory switches, terminal backend and host).
fn hermes_template(root: &Yaml, u: &mut Vec<String>) {
    // Tool-provider keys (`mcp_servers`, ...) are not in the template, so
    // they are refused here with every other unknown key.
    hash_keys(root, HERMES_ROOT_KEYS, "", u);
    hash_keys(&root["agent"], &["disabled_toolsets"], "agent.", u);
    hash_keys(
        &root["model"],
        &["provider", "default", "model", "base_url", "api_key"],
        "model.",
        u,
    );
    if let Yaml::Hash(m) = &root["model"]
        && m.values()
            .any(|v| matches!(v, Yaml::Hash(_) | Yaml::Array(_)))
    {
        u.push("model (nested values)".to_owned());
    }
    // Only the providers the connector writes (`ModelEndpoint`); which
    // endpoint, against what the connector recorded, is checked by the home
    // (`HermesHome::verify`).
    match root["model"]["provider"].as_str() {
        Some("openrouter" | "custom") => {}
        _ => u.push("model.provider (only openrouter or custom)".to_owned()),
    }
    // Printable ASCII only, as the template writes them: a look-alike
    // character in a model name or endpoint is not the value it shows.
    if let Yaml::Hash(m) = &root["model"]
        && m.values().any(|v| {
            v.as_str()
                .is_some_and(|s| !s.bytes().all(|b| (0x20..0x7f).contains(&b)))
        })
    {
        u.push("model (only printable ASCII values)".to_owned());
    }
    hash_keys(
        &root["memory"],
        &["memory_enabled", "user_profile_enabled"],
        "memory.",
        u,
    );
    for k in ["memory_enabled", "user_profile_enabled"] {
        if root["memory"][k] != Yaml::Boolean(false) {
            u.push(format!("memory.{k} must be false"));
        }
    }
    // Phase 1 has no remote execution backend (Mode 3 is Phase 2): the
    // terminal toolset stays disabled, and the backend is absent or local.
    let t = &root["terminal"];
    // `cwd` is refused: the terminal is disabled, so it has no directory.
    hash_keys(t, &["backend"], "terminal.", u);
    match t["backend"].as_str() {
        None if matches!(t["backend"], Yaml::BadValue | Yaml::Null) => {}
        Some("local") => {}
        Some("ssh") => u.push("terminal.backend ssh (remote backends are Phase 2)".to_owned()),
        _ => u.push("terminal.backend (only local)".to_owned()),
    }
    // Hermes's Tool Search bridge (`tool_search`, `tool_describe`,
    // `tool_call`) is offered on top of the enabled toolsets. Its `tool_call`
    // is scoped to enabled toolsets, but it is unreviewed: the template turns
    // it off (`tools/tool_search.py` reads "off", or `false`, as off).
    hash_keys(&root["tools"], &["tool_search"], "tools.", u);
    hash_keys(
        &root["tools"]["tool_search"],
        &["enabled"],
        "tools.tool_search.",
        u,
    );
    match &root["tools"]["tool_search"]["enabled"] {
        Yaml::String(v) if v == "off" => {}
        Yaml::Boolean(false) => {}
        _ => u.push("tools.tool_search.enabled must be \"off\" (Tool Search bridge)".to_owned()),
    }
    hermes_onboarding(&root["onboarding"], u);
    hermes_auxiliary(&root["auxiliary"], u);
    hermes_sessions(&root["sessions"], u);
    hermes_no_own_fetches(root, u);
    // Required: Hermes's per-platform switch that keeps project context
    // files (from the gateway's working directory up to its git root) out
    // of the shared agent's system prompt
    // (`runtime::hermes::profile::HERMES_GATEWAY_BLOCK`). Nothing else under
    // `gateway`: no `enabled`, no other platform.
    let gw = &root["gateway"];
    hash_keys(gw, &["platforms"], "gateway.", u);
    hash_keys(&gw["platforms"], &["a2a"], "gateway.platforms.", u);
    hash_keys(
        &gw["platforms"]["a2a"],
        &["skip_context_files"],
        "gateway.platforms.a2a.",
        u,
    );
    if gw["platforms"]["a2a"]["skip_context_files"] != Yaml::Boolean(true) {
        u.push("gateway.platforms.a2a.skip_context_files must be true".to_owned());
    }
    hermes_a2a_hint(&root["platform_hints"], u);
    // Per-platform toolsets: a list may name only toolsets the shared agent
    // may have ([`HERMES_SAFE_TOOLSETS`], none), so a host toolset or a
    // bundle (`hermes-cli`) named here is refused even where Hermes would
    // ignore it today.
    match &root["platform_toolsets"] {
        Yaml::BadValue | Yaml::Null => {}
        Yaml::Hash(h) => {
            let lists = h.iter().all(|(k, v)| {
                k.as_str().is_some()
                    && matches!(v, Yaml::Array(a) if a.iter().all(|i| {
                        i.as_str().is_some_and(|t| HERMES_SAFE_TOOLSETS.contains(&t))
                    }))
            });
            if !lists {
                u.push("platform_toolsets (no toolset may be named)".to_owned());
            }
        }
        _ => u.push("platform_toolsets".to_owned()),
    }
}

/// Whether `t` is a toolset Hermes registers for the lookup tool's server
/// (C62): `mcp-<server>`, and the server's name, which Hermes registers as
/// an alias of it (`register_toolset_alias`).
#[must_use]
pub fn hermes_lookup_toolset(t: &str) -> bool {
    t == crate::lookup::give::HERMES_TOOLSET || t == crate::lookup::give::SERVER
}

/// The lookup tool's `mcp_servers` entry as the template writes it (C62):
/// the program and its fixed arguments, and the server's requests to
/// Hermes's model (`sampling`) and to the person (`elicitation`) off; the
/// tool sends neither.
#[must_use]
pub fn hermes_lookup_server(l: &crate::lookup::give::Launch) -> Yaml {
    use yaml_rust2::yaml::Hash;
    let s = |v: &str| Yaml::String(v.to_owned());
    let off = || {
        let mut h = Hash::new();
        h.insert(s("enabled"), Yaml::Boolean(false));
        Yaml::Hash(h)
    };
    let mut server = Hash::new();
    server.insert(s("command"), s(&l.command));
    server.insert(
        s("args"),
        Yaml::Array(l.args.iter().map(|a| s(a)).collect()),
    );
    server.insert(s("sampling"), off());
    server.insert(s("elicitation"), off());
    let mut servers = Hash::new();
    servers.insert(s(crate::lookup::give::SERVER), Yaml::Hash(server));
    Yaml::Hash(servers)
}

/// C62: `mcp_servers` and `web` in a Hermes home. With the agent's lookups
/// off (`lookup` `None`) both are refused. With them on, `mcp_servers` is
/// either absent (no tool) or exactly [`hermes_lookup_server`] for
/// `lookup`, and `web` is exactly `keyless_fallback: false` (Hermes's
/// searches sent to outside services with no account, a second guard: its
/// `web` toolset is off anyway). Returns whether the lookup server is
/// there as reviewed, so its toolset may stay enabled.
fn hermes_lookup(
    root: &Yaml,
    lookup: Option<&crate::lookup::give::Launch>,
    u: &mut Vec<String>,
) -> bool {
    let servers = &root["mcp_servers"];
    let web = &root["web"];
    let Some(l) = lookup else {
        if !matches!(servers, Yaml::BadValue | Yaml::Null) {
            u.push("mcp_servers (only Batonly's own lookup tool, and only with the agent's lookups on)".to_owned());
        }
        if !matches!(web, Yaml::BadValue | Yaml::Null) {
            u.push("web".to_owned());
        }
        return false;
    };
    hash_keys(web, &["keyless_fallback"], "web.", u);
    if web["keyless_fallback"] != Yaml::Boolean(false) {
        u.push("web.keyless_fallback must be false (Hermes's searches through outside services with no account)".to_owned());
    }
    match servers {
        Yaml::BadValue | Yaml::Null => false,
        s if *s == hermes_lookup_server(l) => true,
        _ => {
            u.push(format!(
                "mcp_servers (only Batonly's lookup tool, mcp_servers.{}, started by this connector program with its fixed arguments)",
                crate::lookup::give::SERVER
            ));
            false
        }
    }
}

/// First-contact onboarding (#45 contract test): the template turns the
/// profile-build offer off, and Hermes latches its one-time hints under
/// `seen` (see the comments below).
fn hermes_onboarding(ob: &Yaml, u: &mut Vec<String>) {
    // First-contact onboarding (#45 contract test): the template turns the
    // profile-build offer off (it asks the agent to use memory and web
    // search on the first message), and Hermes latches its one-time hints
    // as `onboarding.seen.<flag>: true` in this file by itself
    // (`agent/onboarding.py`'s flags). Only those latches, by name and as
    // `true`, are accepted besides the template's value.
    hash_keys(ob, &["profile_build", "seen"], "onboarding.", u);
    // Required, like `tools.tool_search.enabled`: without the block Hermes
    // falls back to `ask`.
    if ob["profile_build"].as_str() != Some("off") {
        u.push("onboarding.profile_build must be \"off\"".to_owned());
    }
    match &ob["seen"] {
        Yaml::BadValue | Yaml::Null => {}
        Yaml::Hash(h) => {
            let latches = h.iter().all(|(k, v)| {
                k.as_str()
                    .is_some_and(|k| HERMES_ONBOARDING_FLAGS.contains(&k))
                    && matches!(v, Yaml::Boolean(true))
            });
            if !latches {
                u.push(format!(
                    "onboarding.seen (only {} as true)",
                    HERMES_ONBOARDING_FLAGS.join(", ")
                ));
            }
        }
        _ => u.push("onboarding.seen".to_owned()),
    }
}

/// The one-time hints Hermes latches under `onboarding.seen`
/// (`agent/onboarding.py`, pinned Hermes).
pub const HERMES_ONBOARDING_FLAGS: &[&str] = &[
    "busy_input_prompt",
    "tool_progress_prompt",
    "openclaw_residue_cleanup",
    "profile_build_offered",
];

/// #916: the two settings that stop the pinned Hermes's own outbound
/// fetches (no user content in them, but Mode 3B wants no egress):
/// `plugins.auto_update_check_hours: 0` and `models_dev.url` on loopback
/// ([`crate::runtime::hermes::profile::HERMES_MODELS_DEV_BLOCK`]), both
/// required, exact, and nothing else under those blocks.
fn hermes_no_own_fetches(root: &Yaml, u: &mut Vec<String>) {
    use crate::runtime::hermes::profile::HERMES_MODELS_DEV_URL;
    // A block that is absent is an earlier connector's home
    // ([`hermes_plugins_missing_finding`], [`hermes_models_dev_missing_finding`]);
    // a block with other keys or values is a mismatch.
    if matches!(root["plugins"], Yaml::BadValue | Yaml::Null) {
        u.push(hermes_plugins_missing_finding());
    } else {
        hash_keys(
            &root["plugins"],
            &["auto_update_check_hours"],
            "plugins.",
            u,
        );
        match &root["plugins"]["auto_update_check_hours"] {
            Yaml::Integer(0) => {}
            _ => u.push(
                "plugins.auto_update_check_hours must be 0 (Hermes's plugin update check goes online)"
                    .to_owned(),
            ),
        }
    }
    if matches!(root["models_dev"], Yaml::BadValue | Yaml::Null) {
        u.push(hermes_models_dev_missing_finding());
    } else {
        hash_keys(&root["models_dev"], &["url"], "models_dev.", u);
        match &root["models_dev"]["url"] {
            Yaml::String(v) if v == HERMES_MODELS_DEV_URL => {}
            _ => u.push(format!(
                "models_dev.url must be \"{HERMES_MODELS_DEV_URL}\" (Hermes's models.dev fetch)"
            )),
        }
    }
}

/// Hermes's own pruning of its session store (HM-07): exactly the
/// template's `sessions.auto_prune: true` and `sessions.retention_days`
/// ([`crate::runtime::hermes::profile::SESSION_RETENTION_DAYS`]), both
/// required. Without them Hermes keeps ended sessions (requesters' turns)
/// for 90 days or for ever, and its low-disk prompt would write the key
/// itself. A home without the block is an earlier connector's
/// ([`hermes_sessions_missing_finding`]); a block with other values is a
/// mismatch.
fn hermes_sessions(s: &Yaml, u: &mut Vec<String>) {
    use crate::runtime::hermes::profile::SESSION_RETENTION_DAYS;
    if matches!(s, Yaml::BadValue | Yaml::Null) {
        u.push(hermes_sessions_missing_finding());
        return;
    }
    hash_keys(s, &["auto_prune", "retention_days"], "sessions.", u);
    if s["auto_prune"] != Yaml::Boolean(true) {
        u.push("sessions.auto_prune must be true".to_owned());
    }
    match &s["retention_days"] {
        Yaml::Integer(n) if u64::try_from(*n) == Ok(SESSION_RETENTION_DAYS) => {}
        _ => u.push(format!(
            "sessions.retention_days must be {SESSION_RETENTION_DAYS}"
        )),
    }
}

/// Hermes's side model calls (`auxiliary`): exactly the template's off
/// switches (`auxiliary.title_generation.enabled` and `.model_upgrade_enabled`,
/// `auxiliary.background_review.enabled`), each present and `false`: a
/// missing one turns that side call on, on the shared agent's model and key
/// with A's text. Anything else is refused: a task block's `provider`,
/// `base_url` or `api_key` would send A's text to another endpoint (#170).
fn hermes_auxiliary(aux: &Yaml, u: &mut Vec<String>) {
    const TASKS: &[(&str, &[&str])] = &[
        ("title_generation", &["enabled", "model_upgrade_enabled"]),
        ("background_review", &["enabled"]),
    ];
    let names: Vec<&str> = TASKS.iter().map(|(t, _)| *t).collect();
    hash_keys(aux, &names, "auxiliary.", u);
    for (task, switches) in TASKS {
        let block = &aux[*task];
        let scope = format!("auxiliary.{task}.");
        hash_keys(block, switches, &scope, u);
        for k in *switches {
            if block[*k] != Yaml::Boolean(false) {
                u.push(format!("{scope}{k} must be false"));
            }
        }
    }
}

/// Report `$include` keys, any `$` (substitution or variables) in a key or
/// value, and any value starting with `~`, anywhere in a Hermes profile.
fn yaml_indirection(v: &Yaml, path: &str, u: &mut Vec<String>) {
    match v {
        Yaml::String(s) if s.contains('$') => {
            u.push(format!(
                "{} contains $ (no variables in the template)",
                path_or_root(path)
            ));
        }
        Yaml::String(s) if s.starts_with('~') => {
            u.push(format!(
                "{} starts with ~ (no home paths in the template)",
                path_or_root(path)
            ));
        }
        Yaml::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                yaml_indirection(x, &format!("{path}[{i}]"), u);
            }
        }
        Yaml::Hash(h) => {
            for (k, x) in h {
                let name = k.as_str().map_or_else(|| format!("{k:?}"), str::to_owned);
                let p = if path.is_empty() {
                    name.clone()
                } else {
                    format!("{path}.{name}")
                };
                if name == "$include" {
                    u.push(format!("{p} (includes are not in the template)"));
                } else if name.contains('$') {
                    u.push(format!("{p} contains $ (no variables in the template)"));
                }
                yaml_indirection(x, &p, u);
            }
        }
        _ => {}
    }
}

/// Report the keys of a YAML mapping not in `allowed`; a value that is not a
/// mapping (or absent) is reported as `scope` itself.
fn hash_keys(v: &Yaml, allowed: &[&str], scope: &str, u: &mut Vec<String>) {
    match v {
        Yaml::BadValue | Yaml::Null => {}
        Yaml::Hash(h) => {
            for k in h.keys() {
                let name = k.as_str().map_or_else(|| format!("{k:?}"), str::to_owned);
                if !allowed.contains(&name.as_str()) {
                    u.push(format!("{scope}{name}"));
                }
            }
        }
        _ => u.push(format!("{scope}(not a mapping)")),
    }
}

/// Collects whether any YAML event carries a tag or an anchor, or is an alias.
#[derive(Default)]
struct NodeProperties {
    found: bool,
}

/// Plain (unquoted) scalars YAML 1.1 resolves to a boolean but this
/// parser (YAML 1.2 core schema) keeps as strings.
const YAML11_ONLY_BOOLS: &[&str] = &[
    "y", "Y", "yes", "Yes", "YES", "n", "N", "no", "No", "NO", "on", "On", "ON", "off", "Off",
    "OFF",
];

/// Collects plain scalars in [`YAML11_ONLY_BOOLS`], keys included.
#[derive(Default)]
struct BoolLike {
    found: Vec<String>,
}

impl yaml_rust2::parser::EventReceiver for BoolLike {
    fn on_event(&mut self, ev: Event) {
        if let Event::Scalar(v, yaml_rust2::scanner::TScalarStyle::Plain, _, _) = ev
            && YAML11_ONLY_BOOLS.contains(&v.as_str())
        {
            self.found.push(v);
        }
    }
}

/// Every plain scalar that `PyYAML` would read as a boolean and this parser
/// as a string.
pub(crate) fn yaml_bool_like_plain_scalars(text: &str) -> Result<Vec<String>, ConfigError> {
    let mut b = BoolLike::default();
    Parser::new_from_str(text)
        .load(&mut b, true)
        .map_err(|e| ConfigError::Parse {
            runtime: HM,
            why: e.to_string(),
        })?;
    Ok(b.found)
}

/// Collects plain scalars this parser reads as an integer through its `0o`
/// prefix (`0o0`, `0o36`), which `PyYAML` (YAML 1.1) reads as text.
#[derive(Default)]
struct OctalPrefixed {
    found: Vec<String>,
}

impl yaml_rust2::parser::EventReceiver for OctalPrefixed {
    fn on_event(&mut self, ev: Event) {
        if let Event::Scalar(v, yaml_rust2::scanner::TScalarStyle::Plain, _, _) = ev
            && v.starts_with("0o")
            && matches!(Yaml::from_str(&v), Yaml::Integer(_))
        {
            self.found.push(v);
        }
    }
}

/// Every plain scalar that this parser reads as an integer written with
/// the `0o` prefix and `PyYAML` reads as a string: a check for the integer
/// `0` would pass `0o0` here while Hermes read a (truthy) string.
pub(crate) fn yaml_octal_prefixed_plain_scalars(text: &str) -> Result<Vec<String>, ConfigError> {
    let mut o = OctalPrefixed::default();
    Parser::new_from_str(text)
        .load(&mut o, true)
        .map_err(|e| ConfigError::Parse {
            runtime: HM,
            why: e.to_string(),
        })?;
    Ok(o.found)
}

impl yaml_rust2::parser::EventReceiver for NodeProperties {
    fn on_event(&mut self, ev: Event) {
        match ev {
            Event::Alias(_) => self.found = true,
            Event::Scalar(_, _, anchor, tag)
            | Event::SequenceStart(anchor, tag)
            | Event::MappingStart(anchor, tag)
                if anchor != 0 || tag.is_some() =>
            {
                self.found = true;
            }
            _ => {}
        }
    }
}

/// The documents of a Hermes `config.yaml` read strictly: Hermes reads it
/// with a YAML 1.1 reader and the connector with `yaml_rust2` (YAML 1.2),
/// so anything the two could read differently is refused before the
/// content is looked at: [`yaml_dialect_gap_char`], tags, anchors and
/// aliases on any node, unquoted YAML 1.1 boolean-like scalars, and a
/// repeated key. The reader of a Mode 3 attempt's `config.yaml` and of a
/// Mode 3 template's (audit OC-08). Reasons never quote the file.
pub(crate) fn strict_hermes_yaml(text: &str) -> Result<Vec<Yaml>, String> {
    let unparsable = |_| "config.yaml does not parse as YAML".to_owned();
    if yaml_dialect_gap_char(text).is_some() {
        return Err("config.yaml holds a control character or a Unicode line break".into());
    }
    if yaml_has_node_properties(text).map_err(unparsable)? {
        return Err("config.yaml uses YAML tags, anchors or aliases".into());
    }
    if !yaml_bool_like_plain_scalars(text)
        .map_err(unparsable)?
        .is_empty()
    {
        return Err("config.yaml has an unquoted YAML 1.1 boolean-like value".into());
    }
    yaml_rust2::YamlLoader::load_from_str(text)
        .map_err(|_| "config.yaml does not parse as YAML".to_owned())
}

/// The first character of `text` that Hermes's YAML reader (`PyYAML`, YAML
/// 1.1) and this one (`yaml_rust2`, YAML 1.2) do not read alike, if any:
///
/// - U+0085, U+2028 and U+2029, which YAML 1.1 counts as line breaks and
///   YAML 1.2 does not;
/// - the other control characters (C0 except tab, line feed and carriage
///   return; DEL; C1) and U+FFFE, U+FFFF, which `PyYAML` refuses to read
///   at all, so Hermes would not be running the text checked here.
///
/// A config holding one is refused whole: "the checked text must be the
/// text the runtime runs" cannot be kept for it.
pub(crate) fn yaml_dialect_gap_char(text: &str) -> Option<char> {
    text.chars().find(|c| {
        (c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
            || matches!(c, '\u{2028}' | '\u{2029}' | '\u{FFFE}' | '\u{FFFF}')
    })
}

/// Whether the YAML text uses tags (`!!merge`, `!<...>`, `!x`), anchors or
/// aliases on any node, keys included. Both the event stream and a scan of
/// the raw tokens must say no; if either sees one, it counts.
pub(crate) fn yaml_has_node_properties(text: &str) -> Result<bool, ConfigError> {
    let mut props = NodeProperties::default();
    Parser::new_from_str(text)
        .load(&mut props, true)
        .map_err(|e| ConfigError::Parse {
            runtime: HM,
            why: e.to_string(),
        })?;
    Ok(props.found || raw_tokens_have_properties(text))
}

/// A coarse lexer pass: a token outside quotes and comments that starts with
/// `!`, `&` or `*` (or a `%TAG` directive) counts as a node property.
fn raw_tokens_have_properties(text: &str) -> bool {
    for line in text.lines() {
        if line.trim_start().starts_with("%TAG") {
            return true;
        }
        let mut quote: Option<char> = None;
        let mut at_token_start = true;
        let mut prev = ' ';
        for c in line.chars() {
            if let Some(q) = quote {
                if c == q && prev != '\\' {
                    quote = None;
                }
            } else if c == '#' && (prev == ' ' || prev == '\t' || at_token_start) {
                break;
            } else if at_token_start && matches!(c, '!' | '&' | '*') {
                return true;
            } else if at_token_start && matches!(c, '"' | '\'') {
                quote = Some(c);
            }
            at_token_start =
                quote.is_none() && matches!(c, ' ' | '\t' | '{' | '[' | ',' | ':' | '?' | '-');
            prev = c;
        }
    }
    false
}

/// Whether any mapping in `v` has a `<<` key.
fn yaml_has_merge_key(v: &Yaml) -> bool {
    match v {
        Yaml::Hash(h) => h
            .iter()
            .any(|(k, v)| k.as_str() == Some("<<") || yaml_has_merge_key(v)),
        Yaml::Array(a) => a.iter().any(yaml_has_merge_key),
        _ => false,
    }
}

/// `tools.elevated` counts as off only when absent, `false`, or an object
/// with `enabled: false`.
fn elevated_enabled(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(false) => false,
        Value::Object(o) => o.get("enabled") != Some(&Value::Bool(false)),
        _ => true,
    }
}

fn string_list(
    v: Option<&Value>,
    runtime: &'static str,
    field: &str,
) -> Result<BTreeSet<String>, ConfigError> {
    let shape = || ConfigError::Shape {
        runtime,
        field: field.to_owned(),
    };
    match v {
        None | Some(Value::Null) => Ok(BTreeSet::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|i| i.as_str().map(str::to_owned))
            .collect::<Option<_>>()
            .ok_or_else(shape),
        Some(_) => Err(shape()),
    }
}

#[cfg(test)]
mod model_key_tests {
    /// #1598: `hostname` is started without B's Mode 1 model key's
    /// variables (the default name, a custom `api_key_env`, and a variable
    /// of another name whose value is exactly the key).
    #[test]
    fn hostname_gets_no_model_key() {
        crate::starter::model_key_check::assert_scrubbed(super::hostname_command);
    }
}
