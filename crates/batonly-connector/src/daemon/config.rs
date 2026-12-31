//! The connector's configuration file, `<data dir>/connector/connector.toml`,
//! and what a `batonly grant issue` asks for.
//!
//! ```toml
//! # Optional: the relay. Default: the relay the paired peers use.
//! relay = "wss://relay.batonly.ai/v1/ws"
//! # Optional: fetch and upload blobs only on these storage origins.
//! # Default: any public https host the relay names.
//! blob_origins = ["https://bucket.s3.ca-west-1.amazonaws.com"]
//!
//! [runtime]
//! kind = "openclaw"                      # or "hermes", or "fake" (tests only: refused
//!                                        # unless BATONLY_ALLOW_FAKE_RUNTIME=1)
//! gateway_url = "http://127.0.0.1:18789" # openclaw only
//!
//! [[agents]]
//! id = "research"                        # the OpenClaw agent / Hermes profile
//! name = "Research assistant"
//! description = "Reads and summarises. Shared by Sam."
//! skills = [{ id = "summarise", name = "Summarise", description = "Summarise a text" }]
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use batonly_core::grant::{
    AgentGrant, AgentStarter, Caps, Grant, GrantStatus, Restart, SkillPolicy, Timeouts,
};
use batonly_core::types::{DeviceId, Mode, Slug, Timestamp, Uuid7};
use serde::{Deserialize, Serialize};

use crate::clock::Clock;
use crate::runtime::RuntimeAdapter;

/// One skill of a shared agent, as the Agent Card lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillSpec {
    /// A2A `AgentSkill.id`.
    pub id: String,
    /// Display name (default: the ID).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// What it does (default: the ID).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Tags (default `["general"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

impl SkillSpec {
    /// What its card's sentence is drafted from (N20): the card name the
    /// Agent Card shows (the ID when none is set).
    #[must_use]
    pub fn label(&self) -> crate::cards::Label {
        crate::cards::Label {
            name: self.name.clone().unwrap_or_else(|| self.id.clone()),
        }
    }
}

/// One shared agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSpec {
    /// B's ID for the shared agent (grant `agent_id`), a slug.
    pub id: String,
    /// Display name (default: the ID).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Description shown to A.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The skills A may be granted.
    #[serde(default)]
    pub skills: Vec<SkillSpec>,
    /// Mode 3 for this agent: the sandbox its card names. Absent (the
    /// default): the agent's card never lists Mode 3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode3: Option<AgentMode3>,
}

/// `[agents.mode3]`: what the agent's Mode 3 tools run in, on A's machine
/// (agent-card.md § Mode 3). The card lists Mode 3 for the agent only with
/// this, an enabled and unchanged Mode 3 template (`batonly-connector agent
/// mode3 enable`), the Hermes or OpenClaw runtime and `[mode2]`
/// ([`mode3_sandboxes`]).
///
/// ```toml
/// [agents.mode3.sandbox]
/// image = "ghcr.io/batonly/mode3-base@sha256:<64 hex>"  # by index digest
/// size_mib = 1200                                # the image, uncompressed
/// platforms = ["linux/arm64", "linux/amd64"]
/// egress = ["pypi.org:443"]                      # default: none
///
/// [agents.mode3.sandbox.resources]               # each optional
/// vcpus = 2
/// memory_mib = 2048
/// disk_mib = 8192
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentMode3 {
    /// The card's `sandbox`, as A reads it.
    pub sandbox: batonly_core::mode3::CardSandbox,
}

/// Which runtime the connector fronts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum RuntimeConfig {
    /// The in-memory fake runtime: every task completes with `reply`. For
    /// trying the flow and for tests only; it runs no agent. `batonly
    /// connector run` refuses it unless `BATONLY_ALLOW_FAKE_RUNTIME=1`
    /// ([`super::check_fake_runtime_allowed`], #287). A release build still
    /// parses it but refuses it always: the stand-in is compiled out (#359).
    Fake {
        /// The text every task completes with.
        #[serde(default)]
        reply: Option<String>,
    },
    /// OpenClaw (#72): B's running gateway on loopback.
    Openclaw {
        /// The gateway, `http://127.0.0.1:<port>`.
        gateway_url: String,
        /// The `openclaw` executable (default `openclaw` on `PATH`).
        #[serde(default)]
        openclaw_bin: Option<PathBuf>,
        /// The Node.js that runs `openclaw_bin` (#1351, macOS): set by the
        /// setup screen for an `openclaw` whose first line is
        /// `#!/usr/bin/env node`, so the connector starts the Node it
        /// checked instead of the first `node` on its `PATH`. Only with
        /// `openclaw_bin`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node_bin: Option<PathBuf>,
        /// The config file of B's OpenClaw, which the adapter writes the
        /// shared agent into (default `$OPENCLAW_CONFIG_PATH`; one of the two
        /// is required: the connector never assumes `~/.openclaw`). Passed
        /// to every `openclaw` CLI run as `OPENCLAW_CONFIG_PATH`.
        #[serde(default)]
        config_path: Option<PathBuf>,
        /// OpenClaw's state directory, passed as `OPENCLAW_STATE_DIR`
        /// (default `$OPENCLAW_STATE_DIR` if set, else OpenClaw's own).
        #[serde(default)]
        state_dir: Option<PathBuf>,
        /// Serve a runtime release other than the reviewed release(s) (the
        /// contract suite's pin; an older one needs it too) instead of
        /// refusing it, with a warning at start and in `doctor` (default false;
        /// [`crate::runtime::UNREVIEWED_VERSION_OPT_IN`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        allow_unreviewed_runtime_version: bool,
        /// The model B's copies call in Mode 1 (`[runtime.model]`, 12c 6a2
        /// B2): B's endpoint and key, held by the connector's Mode 1 proxy
        /// and never written into OpenClaw's config. Only for an agent
        /// with `isolation = "per_requester"` and no `[mode2]` (one payer
        /// per connector until 6b); a shared OpenClaw agent calls B's own
        /// model through OpenClaw and has none. Checked at load
        /// ([`check_hermes_model`], the same shape as Hermes's).
        #[serde(default)]
        model: Option<HermesModel>,
    },
    /// Hermes (#73): the connector writes the shared agent's home at
    /// `<data dir>/connector/batonly-shared/hermes/<agent>` and runs its
    /// gateway.
    Hermes {
        /// The `hermes` executable (default `hermes` on `PATH`).
        #[serde(default)]
        hermes_bin: Option<PathBuf>,
        /// The gateway's A2A port on 127.0.0.1 (default 19900).
        #[serde(default)]
        port: Option<u16>,
        /// Must be `true` (the default): the connector writes the home and
        /// runs the gateway. `false` (a gateway B runs) is refused (#438,
        /// [`HERMES_SELF_RUN_CODE`]).
        #[serde(default = "yes")]
        manage_gateway: bool,
        /// The model the shared agent calls (Mode 1: B's). Required when
        /// the connector writes the home.
        #[serde(default)]
        model: Option<HermesModel>,
        /// Serve a runtime release other than the reviewed release(s) (the
        /// contract suite's pin; an older one needs it too) instead of
        /// refusing it, with a warning at start and in `doctor` (default false;
        /// [`crate::runtime::UNREVIEWED_VERSION_OPT_IN`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        allow_unreviewed_runtime_version: bool,
        /// Start the gateway even though the Hermes install has a `.env`
        /// of its own, with a warning, instead of refusing (default false;
        /// HM-03, [`crate::runtime::hermes::supervisor::INSTALL_ENV_OPT_IN`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        allow_hermes_install_env: bool,
        /// Where the gateway is told the connector's data lives (#395): the
        /// default `"auto"` makes a neutral alias for it (a link in a place
        /// that shows no login name) so no path the agent sees names B's
        /// account; `"off"` tells it the real path; an absolute path is the
        /// alias's exact place. See [`crate::neutral_path`].
        #[serde(
            default,
            skip_serializing_if = "crate::neutral_path::NeutralSetting::is_auto"
        )]
        neutral_path: crate::neutral_path::NeutralSetting,
    },
    /// Boxed Claude Code or Codex on this computer (Phase 3): the app's
    /// one-time setup record (`<box data>/box-setup.json`) names the one
    /// agent and installed program; `connector.toml` carries neither.
    Boxed {},
}

/// The model in Mode 1 (`[runtime.model]`): B's endpoint and key, which
/// the connector's Mode 1 proxy holds and forwards to (#438); the agent's
/// home (Hermes) or a copy's provider (OpenClaw, `per_requester` only) names
/// only the model and the proxy. Checked at load ([`check_hermes_model`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HermesModel {
    /// `openrouter` (with `api_key_file` or `api_key_env`), or `custom` with an
    /// OpenAI-compatible `base_url` that is not OpenRouter's; others are
    /// refused.
    pub provider: String,
    /// The model name.
    pub model: String,
    /// B's endpoint: required for `custom`, an optional mirror for
    /// `openrouter` (default `https://openrouter.ai/api/v1`).
    #[serde(default)]
    pub base_url: Option<String>,
    /// The environment variable holding B's API key (required for
    /// `openrouter`), read when the connector starts and held only by the
    /// Mode 1 proxy, never written into the agent's home.
    #[serde(default)]
    pub api_key_env: Option<String>,
    /// The file holding B's API key, an absolute path (G3, Phase 2B): an
    /// owner-only regular file read under the starter key file's rules
    /// ([`crate::starter_key`]), so a background connector needs neither the
    /// shell's environment nor a key in its service unit. Wins over
    /// `api_key_env`. Never shown by `config.get` and never changed from the
    /// app (`config_key_refused`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_file: Option<PathBuf>,
    /// The key pays for friends' cards (C16, N17): `provider` must be
    /// `openrouter` and `model` one of Batonly's models
    /// ([`batonly_proxy::friends::FRIENDS_MODELS`]); the start check then
    /// picks the model for the owner's region, read from this computer at
    /// every start ([`crate::owner_region`]). Every call goes only to
    /// endpoints that keep nothing, and every card has a spend limit
    /// ([`batonly_proxy::Passthrough::friends`]). Written by the app's key
    /// box (C16 part 2); off for a key set up by hand before it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub friends: bool,
}

fn yes() -> bool {
    true
}

/// The Hermes gateway's A2A port when `connector.toml` names none.
pub const DEFAULT_HERMES_PORT: u16 = 19_900;

/// The whole file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorConfig {
    /// The relay URL; default: the relay of the paired peers. `wss://`, or
    /// `ws://` to this computer only ([`super::relay_url::check`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<String>,
    /// Storage origins blob URLs from the relay must be on (RL-09):
    /// `https://host[:port]` each. Empty (the default): any public `https`
    /// host the relay names. Once set, a blob URL on any other origin is
    /// refused, so a relay that serves blobs itself must be listed too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blob_origins: Vec<String>,
    /// The runtime.
    pub runtime: RuntimeConfig,
    /// Shared agents.
    #[serde(default)]
    pub agents: Vec<AgentSpec>,
    /// Mode 2 (A pays for tokens through B's loopback proxy); off when
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode2: Option<Mode2Config>,
    /// `[starter]` (starter-tasks.md § 4.1): the key B pays free tasks
    /// with, and the daily budget. Off when absent. **Parsed and checked
    /// only**: nothing binds the key to the proxy yet, so starter tasks stay
    /// unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter: Option<StarterConfig>,
    /// How files from A reach the runtime.
    #[serde(default, skip_serializing_if = "FilesConfig::is_default")]
    pub files: FilesConfig,
    /// Limits the connector applies to every task.
    #[serde(default, skip_serializing_if = "CapsConfig::is_default")]
    pub caps: CapsConfig,
    /// Whether several requesters may share one agent.
    #[serde(default, skip_serializing_if = "SharingConfig::is_default")]
    pub sharing: SharingConfig,
    /// Mode 3 (A hosts execution) concurrency limits; the defaults (2 in all,
    /// 1 per requester) apply when absent.
    #[serde(default, skip_serializing_if = "Mode3Config::is_default")]
    pub mode3: Mode3Config,
    /// `[instances]` (instances.md § 7.2): the machine guards and retention
    /// of per-requester copies. Used only by agents with
    /// `isolation = "per_requester"`.
    #[serde(default, skip_serializing_if = "instances_default")]
    pub instances: crate::instances::InstanceSettings,
    /// `[[agents]] isolation` per agent ID (#425, 12c PR 6a): agents not
    /// listed are [`Isolation::Shared`]. Read from each `[[agents]]` table
    /// by [`Self::parse`] (it is not a member of [`AgentSpec`]).
    #[serde(skip)]
    pub isolation: BTreeMap<String, Isolation>,
    /// The agents whose lookups are on (`[[agents]] lookups = true`, C62):
    /// the shared agent and each friend's copy get the lookup tool
    /// ([`crate::lookup::give`]) and no other added tool. Off unless set.
    /// Read from each `[[agents]]` table by [`Self::parse`] (not a member of
    /// [`AgentSpec`]). The app shows no switch for it until the proof on
    /// real computers passes (C27).
    #[serde(skip)]
    pub lookups: BTreeSet<String>,
}

fn instances_default(s: &crate::instances::InstanceSettings) -> bool {
    *s == crate::instances::InstanceSettings::default()
}

/// How a shared agent is served to its requesters (`[[agents]] isolation`,
/// instances.md § 6.1, § 8).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Isolation {
    /// One shared agent (the default until 12c PR 6c): every requester's
    /// tasks run in the same agent state, and one requester per agent
    /// unless `[sharing] multiple_requesters`.
    #[default]
    Shared,
    /// A copy of the agent per requester (#425): each requester's Modes 1
    /// and 2 tasks run in their own copy.
    PerRequester,
}

impl Isolation {
    /// The card's `isolation` value.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::PerRequester => "per_requester",
        }
    }
}

/// Per-requester copies are refused on Windows until #668 makes the
/// connector's data folder owner-only (instances.md § 7.1).
pub const PER_REQUESTER_WINDOWS_CODE: &str = "per_requester_windows_acl";

/// Dee's stop message (16 Dec 2026) for `isolation = "per_requester"` on
/// Windows: the config load and the doctor's `Connector config` FAIL say the
/// same words (the load adds the agent id in brackets, for the log only).
/// The internal name is [`PER_REQUESTER_WINDOWS_CODE`] (#668).
pub const PER_REQUESTER_WINDOWS_STOP: &str = "Your connector settings ask for a separate copy of the agent for each friend (isolation = \"per_requester\"). Windows can't do that yet, so the connector doesn't start.";
/// Its fix (Dee's words).
pub const PER_REQUESTER_WINDOWS_FIX: &str = "Take that line out of the connector settings file, then run the check again. Your agent is then shared as before, with one friend at a time.";

/// Dee's stop message (16 Dec 2026) for `[runtime.model]` on a shared
/// OpenClaw agent, on every system (internal name `mode_not_served`).
pub const SHARED_OPENCLAW_MODEL_STOP: &str = "Your connector settings name a model for friends ([runtime.model]). A shared OpenClaw agent always uses your own OpenClaw model, so the connector doesn't start.";
/// Its fix (Dee's words).
pub const SHARED_OPENCLAW_MODEL_FIX: &str =
    "Take the [runtime.model] part out of the connector settings file, then run the check again.";

/// The doctor code of the Windows `per_requester` stop message
/// (`Connector config` FAIL, errors.md § Connector doctor codes).
pub const PER_REQUESTER_WINDOWS_DOCTOR_CODE: &str = "windows_copies_refused";
/// The doctor code of the shared OpenClaw `[runtime.model]` stop message.
pub const SHARED_OPENCLAW_MODEL_DOCTOR_CODE: &str = "shared_openclaw_model";

/// One of the two stop messages as the doctor prints it: its code, the text
/// (without the `[agent <id>]` the load adds for the log) and the fix.
#[derive(Debug, PartialEq, Eq)]
pub struct StopMessage {
    pub code: &'static str,
    pub text: &'static str,
    pub fix: &'static str,
}

/// The stop message a config load error `error` is, when it is one of the
/// two above (the doctor's `Connector config` FAIL), else none. `load`
/// puts the file's path before the message and the Windows one adds
/// `[agent <id>]` after it, so the message is looked for inside `error`.
#[must_use]
pub fn stop_message(error: &str) -> Option<StopMessage> {
    if error.contains(PER_REQUESTER_WINDOWS_STOP) {
        Some(StopMessage {
            code: PER_REQUESTER_WINDOWS_DOCTOR_CODE,
            text: PER_REQUESTER_WINDOWS_STOP,
            fix: PER_REQUESTER_WINDOWS_FIX,
        })
    } else if error.contains(SHARED_OPENCLAW_MODEL_STOP) {
        Some(StopMessage {
            code: SHARED_OPENCLAW_MODEL_DOCTOR_CODE,
            text: SHARED_OPENCLAW_MODEL_STOP,
            fix: SHARED_OPENCLAW_MODEL_FIX,
        })
    } else {
        None
    }
}

/// The code of the refusal of one runtime serving a `per_requester` agent
/// beside a `shared` one (12c 6a2 P6): the builders serve one agent per
/// runtime (`agents[0]`), and a shared agent beside copies would run the
/// shared entry the copies keep unreachable (D26).
pub const PER_REQUESTER_MIXED_CODE: &str = "per_requester_mixed_agents";

/// A TOML syntax error as words and a line number, without the toml
/// crate's copy of the offending line: B may have pasted the starter key
/// where it does not parse, and no error repeats it (12Q-B-02).
fn syntax_error(text: &str, e: &toml::de::Error) -> String {
    match e.span() {
        Some(s) => {
            let line = text
                .get(..s.start.min(text.len()))
                .map_or(0, |t| t.matches('\n').count())
                + 1;
            format!("invalid TOML at line {line}: {}", e.message())
        }
        None => format!("invalid TOML: {}", e.message()),
    }
}

/// A typed-step TOML error as words, without the toml crate's text: it
/// repeats the setting's value or name (a string where a table is expected,
/// an unknown setting, a malformed amount), and B may have pasted the
/// starter key in any of those places (12Q-B-02). Only the kind of problem
/// is said, chosen from the crate's own fixed phrases; `missing field`
/// names one of this program's own settings, so it is kept.
fn typed_error(e: &toml::de::Error) -> String {
    let m = e.message();
    let what = if m.starts_with("missing field") && !m.contains('"') {
        return format!("connector.toml: {m}");
    } else if m.starts_with("invalid type") {
        "a setting has the wrong kind of value (a text where a table or a number is expected, or the other way round)"
    } else if m.starts_with("unknown field") || m.starts_with("unknown variant") {
        "a setting or table name is not one the connector knows"
    } else {
        "a setting has a value the connector cannot use (an amount, a path, a port)"
    };
    format!(
        "connector.toml: {what}. The value is not repeated here: check each setting against `batonly connector run --help`"
    )
}

/// `[starter]`: B pays for a requester's first tasks on an A-paid agent
/// (starter-tasks.md § 4.1).
///
/// ```toml
/// [starter]
/// api_key_file = "/home/me/.config/batonly-provider/starter-key"   # preferred: a key file
/// # api_key_env = "BATONLY_STARTER_OPENROUTER_KEY"        # fallback: a variable's name
/// daily_budget_usd = "2.00"                                # default; "0" pauses
/// ```
///
/// **There is no implicit key**: at least one of `api_key_file` and
/// `api_key_env` is required, and `[runtime.model]`'s key is never used.
/// The key is never stored in this file. It is read once at start by the
/// proxy wiring, from the **file** by preference (an absolute path to an
/// owner-only regular file that holds the key, see
/// [`crate::starter_key`]; `batonly starter key set` writes it): a file
/// leaves the key out of the connector's environment and out of the service
/// unit. The variable stays as a documented fallback, also used by tests.
/// When both are set the file wins and the variable is not read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StarterConfig {
    /// The file holding B's starter key (an OpenRouter key), an absolute
    /// path. Wins over `api_key_env`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_file: Option<PathBuf>,
    /// The environment variable holding B's starter key, used when there is
    /// no `api_key_file`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// B's daily starter budget in USD; "0" pauses starter tasks.
    #[serde(default = "starter_daily_budget_default")]
    pub daily_budget_usd: batonly_core::types::Usd,
}

/// Where B's starter key is read from ([`StarterConfig::source`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StarterKeySource {
    /// The key file at this path.
    File(PathBuf),
    /// The environment variable of this name.
    Env(String),
}

fn starter_daily_budget_default() -> batonly_core::types::Usd {
    "2.00".parse().expect("a valid amount")
}

/// The largest `[starter] daily_budget_usd`: a typo guard, not a policy.
pub const STARTER_MAX_DAILY_BUDGET_USD: &str = "1000";

impl StarterConfig {
    /// Where the key is read from: the file when there is one (the variable
    /// is then not read), else the variable.
    #[must_use]
    pub fn source(&self) -> Option<StarterKeySource> {
        match (&self.api_key_file, &self.api_key_env) {
            (Some(f), _) => Some(StarterKeySource::File(f.clone())),
            (None, Some(v)) => Some(StarterKeySource::Env(v.clone())),
            (None, None) => None,
        }
    }

    /// Validate the section.
    ///
    /// # Errors
    ///
    /// [`ConfigError`] for neither `api_key_file` nor `api_key_env`, an
    /// `api_key_file` that is not an absolute path, an `api_key_env` that
    /// is not an environment variable name, or a budget over
    /// [`STARTER_MAX_DAILY_BUDGET_USD`]. The errors never echo the setting's
    /// value (a key pasted into either is not repeated).
    #[allow(clippy::missing_panics_doc)] // the constant parses
    pub fn check(&self) -> Result<(), ConfigError> {
        if self.api_key_file.is_none() && self.api_key_env.is_none() {
            return Err(ConfigError(
                "[starter] needs api_key_file (the file holding your OpenRouter key) or api_key_env (the name of a variable that holds it). Batonly never picks a key for you."
                    .to_owned(),
            ));
        }
        if self
            .api_key_file
            .as_deref()
            .is_some_and(|f| !valid_key_file_path(f))
        {
            return Err(ConfigError(
                "[starter] api_key_file must be an absolute path to a file (not the key itself)"
                    .to_owned(),
            ));
        }
        if let Some(name) = &self.api_key_env {
            let ok = !name.is_empty()
                && name.len() <= 128
                && !name.starts_with(|c: char| c.is_ascii_digit())
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !ok {
                return Err(ConfigError(
                    "[starter] api_key_env must name an environment variable (letters, digits and _), not hold the key"
                        .to_owned(),
                ));
            }
        }
        let max: batonly_core::types::Usd = STARTER_MAX_DAILY_BUDGET_USD
            .parse()
            .expect("a valid amount");
        if self.daily_budget_usd > max {
            return Err(ConfigError(format!(
                "[starter] daily_budget_usd = \"{}\": use \"0\" to \"{STARTER_MAX_DAILY_BUDGET_USD}\"",
                self.daily_budget_usd
            )));
        }
        Ok(())
    }
}

/// `[sharing]`: how many requesters one shared agent serves
/// ([`crate::sharing`], mvp-decisions S2).
///
/// ```toml
/// [sharing]
/// multiple_requesters = true   # default false: one requester per agent
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharingConfig {
    /// Let a second requester device be granted an agent another requester
    /// already holds a live grant on. Off by default: requesters on one
    /// agent share its runtime state (OpenClaw workspace files and memory,
    /// Hermes conversations), so one requester's content can reach
    /// another's tasks (threat model RT-4, RT-11, R10).
    #[serde(default)]
    pub multiple_requesters: bool,
}

impl SharingConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// `[mode3]`: Mode 3 (A hosts execution) limits.
///
/// ```toml
/// [mode3]
/// max_concurrent = 2             # connector-wide; default 2
/// max_per_peer = 1               # per requester; default 1
/// max_stream_bytes = 1073741824  # per direction, per attempt; default 1 GiB
/// call_timeout_s = 600           # per tool call; default 600
/// call_output_bytes = 67108864   # per tool call; default 64 MiB
/// keep_failure_logs = false      # keep a failed attempt's gateway logs; default off
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mode3Config {
    /// How many Mode 3 tasks may run at once, connector-wide (1 to 8).
    #[serde(default = "mode3_max_concurrent")]
    pub max_concurrent: u64,
    /// How many Mode 3 tasks one requester may run at once (1 to
    /// `max_concurrent`).
    #[serde(default = "mode3_max_per_peer")]
    pub max_per_peer: u64,
    /// The most bytes an attempt's stream carries in each direction, over
    /// all its connections ([`MODE3_MIN_STREAM_BYTES`] to
    /// [`MODE3_MAX_STREAM_BYTES`]; mode3.md § 7.7, audit M3-07). Past it
    /// the attempt ends `FAILED`.
    #[serde(default = "mode3_max_stream_bytes")]
    pub max_stream_bytes: u64,
    /// The longest one tool call may run, seconds
    /// ([`MODE3_MIN_CALL_TIMEOUT_S`] to [`MODE3_MAX_CALL_TIMEOUT_S`];
    /// mode3.md § 7.7). Past it the wrapper kills the call.
    #[serde(default = "mode3_call_timeout_s")]
    pub call_timeout_s: u64,
    /// The most one tool call may print, stdout and stderr together, bytes
    /// ([`MODE3_MIN_CALL_OUTPUT_BYTES`] to [`MODE3_MAX_CALL_OUTPUT_BYTES`];
    /// mode3.md § 7.7). Past it the wrapper kills the call.
    #[serde(default = "mode3_call_output_bytes")]
    pub call_output_bytes: u64,
    /// Keep a failed attempt's Hermes gateway logs, redacted and bounded,
    /// under `<data>/connector/diagnostics/mode3/<attempt>/`
    /// ([`crate::mode3::diagnostics`]). Off by default: the logs can quote
    /// the task (A's text, tool output from A's sandbox), which B keeps no
    /// copy of otherwise. For finding a fault; turn it off again after.
    #[serde(default)]
    pub keep_failure_logs: bool,
}

/// The shortest `[mode3] call_timeout_s`: 1 s.
pub const MODE3_MIN_CALL_TIMEOUT_S: u64 = 1;
/// The longest `[mode3] call_timeout_s`: 24 hours.
pub const MODE3_MAX_CALL_TIMEOUT_S: u64 = 86_400;
/// The smallest `[mode3] call_output_bytes`: 1 KiB.
pub const MODE3_MIN_CALL_OUTPUT_BYTES: u64 = 1 << 10;
/// The largest `[mode3] call_output_bytes`: 1 GiB.
pub const MODE3_MAX_CALL_OUTPUT_BYTES: u64 = 1 << 30;

/// The smallest `[mode3] max_stream_bytes`: 1 MiB.
pub const MODE3_MIN_STREAM_BYTES: u64 = 1 << 20;
/// The largest `[mode3] max_stream_bytes`: 1 TiB.
pub const MODE3_MAX_STREAM_BYTES: u64 = 1 << 40;

fn mode3_max_concurrent() -> u64 {
    2
}

fn mode3_max_per_peer() -> u64 {
    1
}

fn mode3_max_stream_bytes() -> u64 {
    crate::mode3::DEFAULT_MAX_STREAM_BYTES
}

fn mode3_call_timeout_s() -> u64 {
    crate::mode3::CallLimits::DEFAULT.call_timeout_s
}

fn mode3_call_output_bytes() -> u64 {
    crate::mode3::CallLimits::DEFAULT.call_output_bytes
}

impl Default for Mode3Config {
    fn default() -> Self {
        Self {
            max_concurrent: mode3_max_concurrent(),
            max_per_peer: mode3_max_per_peer(),
            max_stream_bytes: mode3_max_stream_bytes(),
            call_timeout_s: mode3_call_timeout_s(),
            call_output_bytes: mode3_call_output_bytes(),
            keep_failure_logs: false,
        }
    }
}

impl Mode3Config {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Validate Mode 3 concurrency limits.
    ///
    /// # Errors
    ///
    /// [`ConfigError`] when a limit is out of range.
    pub fn check(&self) -> Result<(), ConfigError> {
        if !(1..=8).contains(&self.max_concurrent) {
            return Err(ConfigError(format!(
                "[mode3] max_concurrent = {}: use 1 to 8",
                self.max_concurrent
            )));
        }
        if self.max_per_peer < 1 || self.max_per_peer > self.max_concurrent {
            return Err(ConfigError(format!(
                "[mode3] max_per_peer = {}: use 1 to max_concurrent ({})",
                self.max_per_peer, self.max_concurrent
            )));
        }
        if !(MODE3_MIN_STREAM_BYTES..=MODE3_MAX_STREAM_BYTES).contains(&self.max_stream_bytes) {
            return Err(ConfigError(format!(
                "[mode3] max_stream_bytes = {}: use {MODE3_MIN_STREAM_BYTES} (1 MiB) to {MODE3_MAX_STREAM_BYTES} (1 TiB)",
                self.max_stream_bytes
            )));
        }
        if !(MODE3_MIN_CALL_TIMEOUT_S..=MODE3_MAX_CALL_TIMEOUT_S).contains(&self.call_timeout_s) {
            return Err(ConfigError(format!(
                "[mode3] call_timeout_s = {}: use {MODE3_MIN_CALL_TIMEOUT_S} to {MODE3_MAX_CALL_TIMEOUT_S} seconds (24 hours)",
                self.call_timeout_s
            )));
        }
        if !(MODE3_MIN_CALL_OUTPUT_BYTES..=MODE3_MAX_CALL_OUTPUT_BYTES)
            .contains(&self.call_output_bytes)
        {
            return Err(ConfigError(format!(
                "[mode3] call_output_bytes = {}: use {MODE3_MIN_CALL_OUTPUT_BYTES} (1 KiB) to {MODE3_MAX_CALL_OUTPUT_BYTES} (1 GiB)",
                self.call_output_bytes
            )));
        }
        Ok(())
    }

    /// The wrapper's per-call limits (§ 7.7).
    #[must_use]
    pub fn call_limits(&self) -> crate::mode3::CallLimits {
        crate::mode3::CallLimits {
            call_timeout_s: self.call_timeout_s,
            call_output_bytes: self.call_output_bytes,
        }
    }
}

/// `[caps]`: limits the connector applies whatever the grant says.
///
/// ```toml
/// [caps]
/// default_wall_clock_s = 14400   # the default: 4 hours
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapsConfig {
    /// The wall-clock ceiling, seconds (1 to 2,592,000, the grant schema's
    /// range): the maximum for a grant that sets no wall-clock cap for the
    /// agent (one issued with `--no-wall-clock`, or before grants needed a
    /// cap). A task under such a grant asking for none gets this; a new
    /// one asking for more is refused `caps_exceed_grant`, and a
    /// resubmission or approval asking for more (a cap given under a
    /// higher ceiling) is lowered to it
    /// ([`crate::policy::apply_wall_clock_ceiling`]). In Mode 1 that bounds
    /// B's model spend per task. A grant that sets a cap is held to it.
    #[serde(default = "default_wall_clock")]
    pub default_wall_clock_s: u64,
}

/// [`CapsConfig::default_wall_clock_s`] when `connector.toml` sets none.
pub const DEFAULT_WALL_CLOCK_S: u64 = 4 * 3600;

fn default_wall_clock() -> u64 {
    DEFAULT_WALL_CLOCK_S
}

impl Default for CapsConfig {
    fn default() -> Self {
        Self {
            default_wall_clock_s: DEFAULT_WALL_CLOCK_S,
        }
    }
}

impl CapsConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// `[files]`: how files from A reach the shared agent
/// ([`crate::runtime::files`]).
///
/// ```toml
/// [files]
/// mode1_file_turns = true   # default false
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilesConfig {
    /// Send files too large for A's message (up to 1 MiB of text) in file
    /// turns also in Mode 1 tasks. Each file turn is a model call on B's
    /// key over the conversation so far, with no spend cap in Mode 1, so
    /// it is off by default: Mode 1 then takes files up to the inline
    /// limit (63 KiB on OpenClaw, 16 KiB on Hermes). Mode 2 tasks (A pays,
    /// within its caps) always may.
    #[serde(default)]
    pub mode1_file_turns: bool,
}

impl FilesConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// `[mode2]`: B's Mode 2 proxy for the shared agent (#17, #18).
///
/// ```toml
/// [mode2]
/// port = 18791                 # loopback port the shared profile points at
/// model = "anthropic/claude-haiku-5.5" # the model the shared profile asks for
/// # cancel_routing = "prefer"  # or "require": only providers that stop
///                              # billing when a stream is cut off
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mode2Config {
    /// Loopback port; fixed, since the shared profile's config names it.
    #[serde(default = "mode2_port")]
    pub port: u16,
    /// The model the shared profile is configured with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// OpenRouter base URL keys may name (default OpenRouter's own).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openrouter_base_url: Option<String>,
    /// Seconds the proxy must be free before the next task's session
    /// starts (O22 handover; default 30).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handover_quiet_s: Option<u64>,
    /// How strictly the proxy routes A's calls to providers that stop
    /// billing when a stream is cut off (#226): `"prefer"` (default) or
    /// `"require"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_routing: Option<batonly_proxy::CancelRouting>,
}

fn mode2_port() -> u16 {
    18791
}

impl Mode2Config {
    /// The connector's Mode 2 settings.
    #[must_use]
    pub fn settings(&self) -> crate::mode2::Mode2Settings {
        let mut s = crate::mode2::Mode2Settings {
            model: self.model.clone(),
            ..crate::mode2::Mode2Settings::default()
        };
        if let Some(u) = &self.openrouter_base_url {
            s.allowed_base_urls = vec![(batonly_core::grant::Mode2Provider::OpenRouter, u.clone())];
        }
        if let Some(q) = self.handover_quiet_s {
            s.handover_quiet = std::time::Duration::from_secs(q);
        }
        s
    }
}

/// A configuration problem, for the user.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ConfigError(pub String);

impl ConnectorConfig {
    /// Read and check the file.
    ///
    /// # Errors
    ///
    /// Missing, unreadable or invalid.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|e| {
            ConfigError(format!(
                "{}: {e}; see `batonly connector run --help` for the format",
                path.display()
            ))
        })?;
        let cfg =
            Self::parse(&text).map_err(|e| ConfigError(format!("{}: {}", path.display(), e.0)))?;
        // Every command that loads this file (`run`, `doctor`, set-up)
        // starts its children without B's starter key's variable, before
        // anything is started.
        if let Some(s) = &cfg.starter {
            crate::starter::note_key_env(crate::starter::DEFAULT_KEY_ENV);
            if let Some(name) = &s.api_key_env {
                crate::starter::note_key_env(name);
            }
        }
        // And without B's Mode 1 model key's variables (#1598), by name
        // here; `run` adds any other variable whose value is exactly the
        // key once it is read.
        if let Some(m) = cfg.runtime_model() {
            let _ = crate::starter::note_model_key_envs(
                m.api_key_env.as_deref(),
                None,
                std::iter::empty(),
            );
        }
        Ok(cfg)
    }

    /// `[runtime.model]` of a Hermes or an OpenClaw (per-requester copies)
    /// config: B's Mode 1 model and key.
    #[must_use]
    pub fn runtime_model(&self) -> Option<&HermesModel> {
        match &self.runtime {
            RuntimeConfig::Hermes { model, .. } | RuntimeConfig::Openclaw { model, .. } => {
                model.as_ref()
            }
            RuntimeConfig::Fake { .. } | RuntimeConfig::Boxed { .. } => None,
        }
    }

    /// `relay` as the file at `path` gives it, also when the file as a
    /// whole does not load: `doctor` then still checks the relay `run`
    /// would be told to use.
    pub(super) fn raw_relay(path: &Path) -> Option<String> {
        let table: toml::Table = std::fs::read_to_string(path).ok()?.parse().ok()?;
        table.get("relay")?.as_str().map(str::to_owned)
    }

    /// Parse and check TOML text.
    ///
    /// # Errors
    ///
    /// Invalid TOML or values.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let mut c = Self::parse_unchecked(text)?;
        c.check()?;
        // RL-09: keep each origin as `storage_origin` normalised it (no
        // padding, lower case, no default port), the form the blob URL
        // policy compares, so an entry that loaded is an entry that pins.
        c.blob_origins = c.storage_origins()?;
        Ok(c)
    }

    /// Parse TOML text without [`Self::check`] (`doctor` reports a refused
    /// setting): each `[[agents]] isolation` and `lookups` is taken out of
    /// its table into [`Self::isolation`] and [`Self::lookups`] first.
    ///
    /// # Errors
    ///
    /// Invalid TOML, an unknown key, an `isolation` that is neither
    /// `shared` nor `per_requester`, or a `lookups` that is not `true` or
    /// `false`.
    pub fn parse_unchecked(text: &str) -> Result<Self, ConfigError> {
        let mut table: toml::Table = text
            .parse()
            .map_err(|e: toml::de::Error| ConfigError(syntax_error(text, &e)))?;
        let mut isolation = BTreeMap::new();
        let mut lookups = BTreeSet::new();
        if let Some(toml::Value::Array(agents)) = table.get_mut("agents") {
            for a in agents.iter_mut() {
                let Some(t) = a.as_table_mut() else { continue };
                match t.remove("lookups") {
                    None | Some(toml::Value::Boolean(false)) => {}
                    Some(toml::Value::Boolean(true)) => {
                        let id = t
                            .get("id")
                            .and_then(toml::Value::as_str)
                            .ok_or_else(|| ConfigError("[[agents]] needs an id".into()))?;
                        lookups.insert(id.to_owned());
                    }
                    Some(_) => {
                        return Err(ConfigError(
                            "[[agents]] lookups must be true or false".into(),
                        ));
                    }
                }
                let Some(v) = t.remove("isolation") else {
                    continue;
                };
                let iso: Isolation = v.try_into().map_err(|_| {
                    ConfigError(
                        "[[agents]] isolation must be \"shared\" or \"per_requester\"".into(),
                    )
                })?;
                let id = t
                    .get("id")
                    .and_then(toml::Value::as_str)
                    .ok_or_else(|| ConfigError("[[agents]] needs an id".into()))?;
                isolation.insert(id.to_owned(), iso);
            }
        }
        let mut c: Self = toml::Value::Table(table)
            .try_into()
            .map_err(|e: toml::de::Error| ConfigError(typed_error(&e)))?;
        c.isolation = isolation;
        c.lookups = lookups;
        Ok(c)
    }

    /// Whether agent `id`'s lookups are on (C62; off unless set).
    #[must_use]
    pub fn lookups_on(&self, id: &str) -> bool {
        self.lookups.contains(id)
    }

    /// Whether this run gives agent `id` the lookup tool: its lookups are on
    /// and not held. While
    /// [`LOOKUPS_ON_HELD_FOR_C74`](super::lookups_ops::LOOKUPS_ON_HELD_FOR_C74),
    /// no agent is given it, not even with `lookups = true` written by hand
    /// (C74 flips the hold).
    #[must_use]
    pub fn lookups_given(&self, id: &str) -> bool {
        self.lookups_on(id) && !super::lookups_ops::LOOKUPS_ON_HELD_FOR_C74
    }

    /// How the connector starts the lookup tool for agent `id` when its
    /// lookups are on (C62): this connector program, for the data
    /// directory that holds `connector_dir`. `None` when they are off or
    /// held ([`Self::lookups_given`]).
    ///
    /// # Errors
    ///
    /// The program's or the data directory's path cannot be put in an agent
    /// program's settings ([`crate::lookup::give::Launch::new`]).
    pub fn lookup_launch(
        &self,
        id: &str,
        connector_dir: &Path,
    ) -> Result<Option<crate::lookup::give::Launch>, ConfigError> {
        if !self.lookups_given(id) {
            return Ok(None);
        }
        let data_dir = connector_dir.parent().unwrap_or(connector_dir);
        crate::lookup::give::Launch::for_this_program(data_dir, id)
            .map(Some)
            .map_err(|e| ConfigError(format!("lookups for agent {id}: {e}")))
    }

    /// Agent `id`'s isolation ([`Isolation::Shared`] unless set).
    #[must_use]
    pub fn isolation_of(&self, id: &str) -> Isolation {
        self.isolation.get(id).copied().unwrap_or_default()
    }

    /// The owner's Mode 1 model, `[runtime.model]`, for either runtime.
    #[must_use]
    pub fn mode1_model(&self) -> Option<&HermesModel> {
        match &self.runtime {
            RuntimeConfig::Hermes { model, .. } | RuntimeConfig::Openclaw { model, .. } => {
                model.as_ref()
            }
            RuntimeConfig::Fake { .. } | RuntimeConfig::Boxed { .. } => None,
        }
    }

    /// Whether the owner's Mode 1 key serves friends' cards on the key box's
    /// routing (C16): with `friends = true`, and also (Steerer, 16 Dec) for
    /// every agent that is a friend's copy (`per_requester`), whose cards on
    /// the owner's OpenRouter key take that routing whether or not the key
    /// was set up by hand without the flag. A per-requester config never
    /// mixes in a shared agent, so the key serves only copies then.
    #[must_use]
    pub fn friends_route_on(&self, m: &HermesModel) -> bool {
        m.friends
            || (self.mode2.is_none()
                && m.provider == "openrouter"
                && !self.agents.is_empty()
                && self.per_requester_agents().len() == self.agents.len())
    }

    /// The agents served with a copy per requester.
    #[must_use]
    pub fn per_requester_agents(&self) -> Vec<String> {
        self.agents
            .iter()
            .filter(|a| self.isolation_of(&a.id) == Isolation::PerRequester)
            .map(|a| a.id.clone())
            .collect()
    }

    fn check_boxed_agents(&self) -> Result<(), ConfigError> {
        if matches!(self.runtime, RuntimeConfig::Boxed {}) && self.agents.len() != 1 {
            return Err(ConfigError(
                "the boxed runtime serves exactly one shared agent".into(),
            ));
        }
        Ok(())
    }

    /// `isolation` and `[instances]` (#425, 12c PR 6a).
    fn check_isolation(&self) -> Result<(), ConfigError> {
        for id in &self.lookups {
            if !self.agents.iter().any(|a| &a.id == id) {
                return Err(ConfigError(format!(
                    "lookups is set for agent {id}, which is not configured"
                )));
            }
        }
        for id in self.isolation.keys() {
            if !self.agents.iter().any(|a| &a.id == id) {
                return Err(ConfigError(format!(
                    "isolation is set for agent {id}, which is not configured"
                )));
            }
        }
        let per = self.per_requester_agents();
        if per.is_empty() {
            return Ok(());
        }
        // Copies are owner-only on Windows only through the data folder's
        // access list, which #668 makes owner-only (instances.md § 7.1).
        if cfg!(windows) {
            return Err(ConfigError(format!(
                "{PER_REQUESTER_WINDOWS_STOP} [agent {}]",
                per[0]
            )));
        }
        if self.sharing.multiple_requesters {
            return Err(ConfigError(format!(
                "[sharing] multiple_requesters and isolation = \"per_requester\" (agent {}) do not go together: with a copy per requester the agent already serves several people, each in their own copy. Remove multiple_requesters",
                per[0]
            )));
        }
        // One runtime, one kind of agent: a `shared` agent beside a copy's
        // agent on OpenClaw or Hermes would run the shared entry or gateway
        // the copies keep unreachable (D26, D33). The fake runtime (tests)
        // may mix.
        if matches!(
            self.runtime,
            RuntimeConfig::Openclaw { .. }
                | RuntimeConfig::Hermes { .. }
                | RuntimeConfig::Boxed { .. }
        ) && per.len() != self.agents.len()
        {
            return Err(ConfigError(format!(
                "agent {} has isolation = \"per_requester\", but another agent of this runtime is shared: a runtime serves either one kind or the other ({PER_REQUESTER_MIXED_CODE}). Give them all the same isolation, or run the other agent on its own connector",
                per[0]
            )));
        }
        for id in &per {
            if crate::instances::reserved_agent_id(id) {
                return Err(ConfigError(format!(
                    "agent id {id} is reserved for per-requester copies; choose another id"
                )));
            }
        }
        // A copy's adapter takes no file turns on B's key (B5H-01): with
        // `mode1_file_turns` the front would accept files the copy refuses.
        if matches!(self.runtime, RuntimeConfig::Hermes { .. })
            && self.files.mode1_file_turns
            && self.mode2.is_none()
        {
            return Err(ConfigError(format!(
                "[files] mode1_file_turns with isolation = \"per_requester\" (agent {}): a person's copy takes no file turns on your key ({PER_REQUESTER_FILE_TURNS_CODE}). Remove mode1_file_turns, or keep the agent shared",
                per[0]
            )));
        }
        // Each copy's gateway takes its own free loopback port at every start
        // (instances.md § 3.2): a fixed `port` would be ignored, so it is
        // refused rather than silently dropped.
        if let RuntimeConfig::Hermes {
            port: Some(port), ..
        } = &self.runtime
        {
            return Err(ConfigError(format!(
                "[runtime] port = {port} with isolation = \"per_requester\" (agent {}): each person's copy runs its own gateway on a free port of its own, so a fixed port would be ignored ({PER_REQUESTER_HERMES_PORT_CODE}). Remove port",
                per[0]
            )));
        }
        if let RuntimeConfig::Hermes { .. } = self.runtime
            && let Err(code) = crate::runtime::hermes::instances::per_requester_supported()
        {
            return Err(ConfigError(format!(
                "isolation = \"per_requester\" for a Hermes agent is not available on this platform yet ({code})"
            )));
        }
        // One payer per connector until 6b (P6A2-06): a copy is paid by A
        // through `[mode2]`, or by B through a Mode 1 model. A connector
        // with neither can serve no copy's task: refused here, not at each
        // grant.
        let mode1_model = matches!(
            self.runtime,
            RuntimeConfig::Hermes { model: Some(_), .. }
                | RuntimeConfig::Openclaw { model: Some(_), .. }
        );
        if self.mode2.is_none() && !mode1_model {
            return Err(ConfigError(format!(
                "isolation = \"per_requester\" (agent {}) needs a payer for each copy's model calls: add [mode2] (the requester pays), or a [runtime.model] (you pay). Neither is set (mode_not_served)",
                per[0]
            )));
        }
        // Steerer, 16 Dec: a friend's copy on the owner's key runs only on
        // the key box's routing (Batonly's models, endpoints set to keep
        // nothing), which needs an OpenRouter key; a key for another
        // endpoint is no way around it.
        if self.mode2.is_none()
            && self
                .mode1_model()
                .is_some_and(|m| m.provider != "openrouter")
        {
            return Err(ConfigError(format!(
                "{COPIES_NEED_OPENROUTER} ({COPIES_NEED_OPENROUTER_CODE})"
            )));
        }
        self.instances
            .validate()
            .map_err(|e| ConfigError(e.to_string()))
    }

    /// `blob_origins`, each checked and normalised by
    /// [`batonly_relay_client::blob::storage_origin`] (RL-09).
    ///
    /// # Errors
    ///
    /// Which entry (from 1) breaks which rule.
    pub fn storage_origins(&self) -> Result<Vec<String>, ConfigError> {
        self.blob_origins
            .iter()
            .enumerate()
            .map(|(n, o)| {
                batonly_relay_client::blob::storage_origin(o)
                    .map_err(|why| ConfigError(format!("blob_origins entry {}: {why}", n + 1)))
            })
            .collect()
    }

    /// Check the relay URL and the agents.
    ///
    /// # Errors
    ///
    /// A relay URL that is not `wss://` (or `ws://` to this computer), a
    /// bad or duplicate ID, or no agents.
    pub fn check(&self) -> Result<(), ConfigError> {
        if let Some(url) = &self.relay {
            super::relay_url::check(super::relay_url::CONFIG_KEY, url)?;
        }
        self.storage_origins()?;
        if self.agents.is_empty() {
            return Err(ConfigError("configure at least one [[agents]]".into()));
        }
        let mut ids = std::collections::BTreeSet::new();
        for a in &self.agents {
            a.id.parse::<Slug>()
                .map_err(|_| ConfigError(format!("agent id {:?} is not a valid slug", a.id)))?;
            // It names folders and files (the shared workspace, templates,
            // approvals), which Windows refuses for a device name.
            if batonly_core::types::is_windows_device_name(&a.id) {
                return Err(ConfigError(format!(
                    "agent id {:?} is a name Windows keeps for a device (like con, nul or com1), so it can't name the agent's folders; choose another id",
                    a.id
                )));
            }
            if !ids.insert(a.id.as_str()) {
                return Err(ConfigError(format!("agent {} is listed twice", a.id)));
            }
            let mut skills = std::collections::BTreeSet::new();
            for s in &a.skills {
                if s.id.is_empty() || !skills.insert(s.id.as_str()) {
                    return Err(ConfigError(format!(
                        "agent {}: empty or duplicate skill id {:?}",
                        a.id, s.id
                    )));
                }
                // Skill IDs are printed to B (grant summaries, approvals):
                // no spaces, newlines or control characters in them.
                if s.id.chars().any(|c| c.is_whitespace() || c.is_control()) {
                    return Err(ConfigError(format!(
                        "agent {}: skill id {:?} has a space or control character",
                        a.id, s.id
                    )));
                }
            }
        }
        if let RuntimeConfig::Openclaw { .. } = self.runtime
            && self.agents.len() != 1
        {
            return Err(ConfigError(
                "the OpenClaw adapter serves exactly one shared agent".into(),
            ));
        }
        if let RuntimeConfig::Hermes { .. } = self.runtime
            && self.agents.len() != 1
        {
            return Err(ConfigError(
                "the Hermes adapter serves exactly one shared agent".into(),
            ));
        }
        self.check_boxed_agents()?;
        if let RuntimeConfig::Hermes { model: Some(m), .. } = &self.runtime {
            check_hermes_model(
                m,
                if self.per_requester_agents().is_empty() {
                    "the shared agent's model"
                } else {
                    "each person's copy's model"
                },
            )?;
        }
        if let RuntimeConfig::Openclaw { model: Some(m), .. } = &self.runtime {
            check_hermes_model(m, "each person's copy's model")?;
            // B's Mode 1 model for OpenClaw exists only for copies (12c 6a2
            // B2): the shared agent calls B's own model through OpenClaw.
            // The Mode 1 proxy meters every Mode 1 task, so every agent
            // must be a copy's (one agent today: checked above).
            if self.per_requester_agents().len() != self.agents.len() {
                return Err(ConfigError(SHARED_OPENCLAW_MODEL_STOP.into()));
            }
        }
        // The connector runs the Hermes gateway itself; one B runs is
        // refused (#438).
        if let RuntimeConfig::Hermes {
            manage_gateway: false,
            ..
        } = self.runtime
        {
            return Err(ConfigError(format!(
                "Batonly runs your Hermes agent's server; remove manage_gateway = false from connector.toml ({HERMES_SELF_RUN_CODE})"
            )));
        }
        if let Some(m2) = &self.mode2 {
            self.check_mode2(m2)?;
        }
        let w = self.caps.default_wall_clock_s;
        // The grant schema's range for wall_clock_s.
        if !(1..=2_592_000).contains(&w) {
            return Err(ConfigError(format!(
                "[caps] default_wall_clock_s = {w}: use 1 to 2592000 seconds (30 days)"
            )));
        }
        self.mode3.check()?;
        if let Some(s) = &self.starter {
            s.check()?;
            self.check_starter_needs_mode2()?;
        }
        self.check_isolation()?;
        // A sandbox the card could not carry is refused here, so no card
        // is ever built from one (B checks its own card, agent-card.md).
        for a in &self.agents {
            if let Some(m) = &a.mode3 {
                m.sandbox.validate().map_err(|e| {
                    ConfigError(format!("agent {}: [agents.mode3.sandbox]: {e}", a.id))
                })?;
            }
        }
        Ok(())
    }

    /// Whether this config can serve Mode 3 at all: the Hermes or the
    /// OpenClaw runtime with `[mode2]` (an attempt's model calls run on A's
    /// key through the Mode 2 proxy), not on Windows
    /// ([`Self::mode3_runtime`]).
    #[must_use]
    pub fn mode3_capable(&self) -> bool {
        self.mode3_runtime().is_some()
    }

    /// The runtime this config would run Mode 3 attempts on, `None` when it
    /// can serve none: Hermes or OpenClaw, with `[mode2]`, not on Windows.
    /// OpenClaw only without `allow_unreviewed_runtime_version`: Mode 3 has
    /// no opt-in for an unreviewed release (mode3.md § 7.2 step 5), and a
    /// connector that asks to serve one serves no Mode 3 at all (the
    /// running release is checked again at every attempt and turn).
    #[must_use]
    pub fn mode3_runtime(&self) -> Option<crate::mode3::Mode3Runtime> {
        if !cfg!(unix) || self.mode2.is_none() {
            return None;
        }
        match &self.runtime {
            RuntimeConfig::Hermes { .. } => Some(crate::mode3::Mode3Runtime::Hermes),
            RuntimeConfig::Openclaw {
                allow_unreviewed_runtime_version: false,
                ..
            } => Some(crate::mode3::Mode3Runtime::OpenClaw),
            _ => None,
        }
    }

    /// Whether a grant may name mode 3 under this config, as far as the
    /// config alone says: [`Self::mode3_capable`] and an agent with a
    /// `[agents.mode3.sandbox]`. The running connector also needs the
    /// agent's enabled template ([`mode3_sandboxes`]) and decides.
    #[must_use]
    pub fn mode3_configured(&self) -> bool {
        self.mode3_capable() && self.agents.iter().any(|a| a.mode3.is_some())
    }

    /// `[mode2]` with a real runtime: the connector points the shared
    /// agent's model at the proxy, so it needs a fixed port and a model, and
    /// (Hermes) must write the home itself. Anything that would leave the
    /// agent calling B's own model (B pays, no cap holds) is refused.
    /// `[starter]` runs its sessions on the Mode 2 proxy, so it needs
    /// `[mode2]`, and the key is OpenRouter's: the proxy's upstream must be
    /// OpenRouter (or a loopback stand-in, which no key of B's reaches off
    /// the machine). Without this a starter section would be accepted and
    /// never work (12Q-A-09).
    fn check_starter_needs_mode2(&self) -> Result<(), ConfigError> {
        let Some(m2) = &self.mode2 else {
            return Err(ConfigError(
                "[starter] needs [mode2]: starter tasks run on the Mode 2 proxy. Add [mode2], or remove [starter]"
                    .to_owned(),
            ));
        };
        if let Some(u) = &m2.openrouter_base_url {
            let openrouter = crate::mode2::OPENROUTER_BASE_URL.trim_end_matches('/');
            // Parsed, not split by hand: a user-info part before the host
            // must not pass as the host, and `[::1]` is a host.
            let loopback = u.parse::<http::Uri>().is_ok_and(|uri| {
                uri.scheme_str() == Some("http")
                    && uri.authority().is_some_and(|a| {
                        !a.as_str().contains('@')
                            && matches!(a.host(), "127.0.0.1" | "localhost" | "[::1]")
                    })
            });
            if u.trim_end_matches('/') != openrouter && !loopback {
                return Err(ConfigError(
                    "[starter] needs OpenRouter: [mode2] openrouter_base_url must be OpenRouter's, because the starter key is an OpenRouter key".to_owned(),
                ));
            }
        }
        Ok(())
    }

    fn check_mode2(&self, m2: &Mode2Config) -> Result<(), ConfigError> {
        let kind = match &self.runtime {
            RuntimeConfig::Fake { .. } => return Ok(()),
            RuntimeConfig::Boxed { .. } => {
                return Err(ConfigError(
                    "[mode2] is not available with [runtime] kind = \"boxed\": the boxed agent uses the owner's sign-in (Mode 1). Remove [mode2]".into(),
                ));
            }
            RuntimeConfig::Openclaw { model, .. } => {
                if model.is_some() {
                    return Err(ConfigError(
                        "[mode2] with OpenClaw: remove [runtime.model]. For now one side pays for the cards: the people who pass them (through [mode2]) or you (through [runtime.model]), not both. (mode_not_served)".into(),
                    ));
                }
                "openclaw"
            }
            RuntimeConfig::Hermes { model, .. } => {
                if model.is_some() {
                    return Err(ConfigError(
                        "[mode2] with Hermes: remove [runtime.model]. With [mode2], the shared agent uses the [mode2] model, paid with the key of the person who passed the card.".into(),
                    ));
                }
                "hermes"
            }
        };
        if m2.port == 0 {
            return Err(ConfigError(format!(
                "[mode2] port must be a fixed port with the {kind} runtime: the shared agent's config names it"
            )));
        }
        if !m2
            .model
            .as_deref()
            .is_some_and(crate::mode2::valid_model_id)
        {
            return Err(ConfigError(format!(
                "[mode2] with the {kind} runtime needs model = \"<provider/model>\" (an OpenRouter model ID such as \"anthropic/claude-haiku-5.5\"; letters, digits, - _ . / only, no :variant): the shared agent asks the proxy for it"
            )));
        }
        Ok(())
    }
}

/// What B grants one A, as `batonly grant issue` asks for it. Conservative
/// defaults for a field the command leaves out: Mode 1 only, the agents'
/// listed skills `ask` (B approves each task; a skill is only `auto` when
/// the command names it so), unlisted skills `never`, no `plain_chat` (so
/// plain chat follows the default), one hour of wall-clock per task, 90
/// days. The CLI writes out its own defaults for a new grant (#444:
/// plain chat `auto`, approved skills `auto`, unlisted skills `ask`).
///
/// This is the command `batonly` queues for its own connector, not the
/// grant document: the grant's wire format is
/// [`batonly_core::grant::Grant`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantSpec {
    /// Agent IDs to share; empty shares every configured agent.
    #[serde(default)]
    pub agents: Vec<String>,
    /// Skill policies, applied to each shared agent that has the skill;
    /// a listed skill not named here is `ask` (#391: a skill is a label A
    /// picks, so B opts in to running it without asking).
    #[serde(default)]
    pub skills: BTreeMap<String, SkillPolicy>,
    /// Policy for a task naming an unlisted skill; with no plain-chat
    /// policy for an agent ([`Self::plain_chat`], [`Self::agent_plain_chat`]),
    /// also for a task naming none.
    #[serde(default = "never")]
    pub default_skill_policy: SkillPolicy,
    /// Plain-chat policy (#444): the grant's `plain_chat` for every shared
    /// agent, unless [`Self::agent_plain_chat`] names the agent. `None`:
    /// the grant carries no `plain_chat`, so `default_skill_policy`
    /// governs plain chat as before #444. `batonly grant issue` and
    /// `batonly pair show` always write it out; the connector never fills
    /// it in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plain_chat: Option<SkillPolicy>,
    /// Per agent ID: its plain-chat policy, in place of
    /// [`Self::plain_chat`] for that agent. A re-issue keeps each agent's
    /// current one this way (#444), and a pinned spec carries the one
    /// shown. Every agent named must be shared by the grant.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_plain_chat: BTreeMap<String, SkillPolicy>,
    /// Allowed modes; empty: every mode the connector serves.
    #[serde(default = "mode1")]
    pub modes: Vec<u64>,
    /// Wall-clock cap per task, seconds. `None` is refused unless
    /// [`Self::no_wall_clock`] says it is meant.
    #[serde(default = "hour")]
    pub wall_clock_s: Option<u64>,
    /// B asked for no wall-clock cap in the grant (`--no-wall-clock`):
    /// each task then gets the connector's ceiling (`[caps]
    /// default_wall_clock_s`) at admission. Required with `wall_clock_s`
    /// `None`, refused with a cap.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_wall_clock: bool,
    /// Open tasks at once.
    #[serde(default = "two")]
    pub concurrent_tasks: u64,
    /// Days until the grant expires; `None` for no expiry.
    #[serde(default = "ninety")]
    pub expires_in_days: Option<u64>,
    /// The expiry as a moment, kept from the revision a re-issue starts
    /// from (#392); replaces [`Self::expires_in_days`] when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Timestamp>,
    /// Issue only if the requester's live grant is still this one, at
    /// [`Self::base_revision`]: a re-issue was built from, and shown to B
    /// against, that revision (#392). A grant revoked and issued anew is
    /// another grant, even at the same revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_grant_id: Option<Uuid7>,
    /// The revision of [`Self::base_grant_id`] the re-issue was built from.
    /// `None` with no base grant: whatever the live grant is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_revision: Option<u64>,
    /// Issue only if the requester has no live grant: B asked for a new
    /// grant (with defaults for what it left out), which must never become
    /// a revision of a grant issued meanwhile (#392).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub expect_new: bool,
    /// How long a task waits for B's approval or A's answer, seconds.
    #[serde(default = "day")]
    pub wait_s: u64,
    /// Spend cap per task in USD, like `"0.50"`; `None` for none (in Mode 2
    /// A must still set one per task). In Mode 1 it holds where the Mode 1
    /// proxy prices B's model (#284).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_usd: Option<String>,
    /// Turn cap per task (model requests through the proxy: Mode 2, and
    /// Mode 1 through the Mode 1 proxy, #284); `None` for none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turns: Option<u64>,
    /// The grant's `restart.auto_resubmit_max`, 0 to 3: how many attempts
    /// after the first the connector starts by itself when a task is
    /// interrupted. 0 asks A.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub auto_resubmit: u64,
    /// Pinned to what B was shown (`batonly pair show`): nothing is filled
    /// in from the connector's config. `agents` and `modes` must be listed,
    /// and every skill of each listed agent must have a policy in `skills`;
    /// a config that has changed since (another agent, a new skill, other
    /// modes) makes the grant refused instead of wider.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// With [`Self::pinned`]: each shared agent's skills and their policies
    /// exactly as B was shown them, by agent ID. [`Self::skills`] has one
    /// policy per skill ID; this one is per agent, so a skill ID that a
    /// second agent gained since B was shown the grant, or that two agents
    /// hold at different policies, can't be granted wider than shown: the
    /// connector refuses the grant unless each agent's configured skills
    /// are the ones shown, and grants each the policy shown for it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_skills: BTreeMap<String, BTreeMap<String, SkillPolicy>>,
    /// The grant's `mode3.max_keep_s` (mode3.md § 6 rule 4a): the longest
    /// a Mode 3 task may ask A to keep a stopped sandbox, seconds (0 to
    /// 86,400). `None`: the grant has no `mode3` block and only the
    /// protocol's limit applies. Only with mode 3 among the modes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode3_max_keep_s: Option<u64>,
    /// Starter tasks (starter-tasks.md § 2, § 9) B asks for on every shared
    /// agent that has no entry in [`Self::agent_starter`]: `{}` is "on,
    /// with the defaults" (3 tasks, $0.25 each), numbers left out take the
    /// defaults. `None` asks for none. Refused, never dropped, on an agent
    /// whose modes include 1 or lack 2 (`starter_needs_a_paid`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter: Option<StarterAsk>,
    /// Per agent ID: its starter ask, in place of [`Self::starter`] for
    /// that agent. A pinned spec carries the starter shown for each agent
    /// this way. Every agent named must be shared by the grant.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_starter: BTreeMap<String, StarterAsk>,
    /// Per agent ID: the `starter` of the revision a re-issue starts from,
    /// kept because B did not change it. Unlike an ask it is **dropped**,
    /// not refused, when the re-issue makes the agent allow Mode 1 or lack
    /// Mode 2 (starter-tasks.md § 4.5), and the connector never adds one
    /// to an agent that had none.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub kept_starter: BTreeMap<String, batonly_core::grant::AgentStarter>,
    /// A configured skill this spec names nowhere: `ask` (the default), or
    /// not listed (the grant at admission, C13).
    #[serde(default, skip_serializing_if = "UnnamedSkills::is_ask")]
    pub unnamed_skills: UnnamedSkills,
}

/// B's request for starter tasks on an agent: numbers left out take
/// [`AgentStarter::DEFAULT_TASKS`] and [`AgentStarter::DEFAULT_SPEND_USD`].
/// `tasks` 0 is "none". `spend_usd` stays text here so a malformed amount
/// is `starter_out_of_range`, not a parse failure of the whole request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StarterAsk {
    /// How many tasks B pays for, 0 to 100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tasks: Option<u64>,
    /// The spend cap of each starter task in USD, like `"0.25"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_usd: Option<String>,
}

/// Error codes of B's starter tooling (errors.md § Starter tooling
/// codes). Stable `snake_case`.
pub mod starter_code {
    /// An agent whose modes include 1 or lack 2.
    pub const NEEDS_A_PAID: &str = "starter_needs_a_paid";
    /// `tasks` over the maximum, `spend_usd` zero or malformed.
    pub const OUT_OF_RANGE: &str = "starter_out_of_range";
    /// No starter key is bound to the proxy.
    pub const KEY_MISSING: &str = "starter_key_missing";
    /// A `kept_starter` entry that is not what the live revision has: a
    /// new grant, an agent that had none, other numbers than stored.
    pub const NOT_KEPT: &str = "starter_not_kept";

    /// Every code above.
    pub const ALL: &[&str] = &[NEEDS_A_PAID, OUT_OF_RANGE, KEY_MISSING, NOT_KEPT];
}

/// Why a starter ask is refused: the stable code and the words for B.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StarterRefusal {
    /// A [`starter_code`].
    pub code: &'static str,
    /// For B.
    pub message: String,
}

/// Whether an agent allowing `modes` can offer starter tasks: Mode 2 and
/// not Mode 1 (starter-tasks.md § 2.2). The one place the tooling decides
/// it; [`validate_starter`] and the kept-starter drop both use it.
#[must_use]
pub fn starter_modes_ok(modes: &[Mode]) -> bool {
    modes.contains(&Mode::APaysTokens) && !modes.contains(&Mode::BHosts)
}

/// The one validation of a starter ask (starter-tasks.md § 9), for an agent
/// allowing `modes`. `key_bound` is whether B's starter key is **bound** to
/// the proxy (not whether `[starter]` parses, 12Q-P-12). `Ok(None)`: the
/// ask is for none (`tasks` 0).
///
/// # Errors
///
/// [`StarterRefusal`] with `starter_needs_a_paid`, `starter_out_of_range`
/// or `starter_key_missing`, checked in that order.
pub fn validate_starter(
    ask: &StarterAsk,
    modes: &[Mode],
    key_bound: bool,
) -> Result<Option<AgentStarter>, StarterRefusal> {
    // A spend that is given is checked even when no task is asked for.
    if let Some(t) = ask.spend_usd.as_deref()
        && !t
            .parse::<batonly_core::types::Usd>()
            .is_ok_and(|u| u.picodollars() > 0)
    {
        return Err(StarterRefusal {
            code: starter_code::OUT_OF_RANGE,
            message: "--starter-spend must be a dollar amount above zero, like 0.25".into(),
        });
    }
    if ask.tasks == Some(0) {
        return Ok(None);
    }
    if !starter_modes_ok(modes) {
        return Err(StarterRefusal {
            code: starter_code::NEEDS_A_PAID,
            message: "starter tasks are only for an agent they pay for (mode 2) and that you do not also host and pay for (mode 1): grant mode 2 alone (--mode 2), or leave --starter out".into(),
        });
    }
    let tasks = ask.tasks.unwrap_or(AgentStarter::DEFAULT_TASKS);
    if tasks > AgentStarter::MAX_TASKS {
        return Err(StarterRefusal {
            code: starter_code::OUT_OF_RANGE,
            message: format!(
                "--starter {tasks}: use 1 to {} free tasks",
                AgentStarter::MAX_TASKS
            ),
        });
    }
    let spend_text = ask
        .spend_usd
        .as_deref()
        .unwrap_or(AgentStarter::DEFAULT_SPEND_USD);
    let spend_usd: batonly_core::types::Usd = match spend_text.parse::<batonly_core::types::Usd>() {
        Ok(u) if u.picodollars() > 0 => u,
        _ => {
            return Err(StarterRefusal {
                code: starter_code::OUT_OF_RANGE,
                message: "--starter-spend must be a dollar amount above zero, like 0.25".into(),
            });
        }
    };
    if !key_bound {
        return Err(StarterRefusal {
            code: starter_code::KEY_MISSING,
            message: "no starter key is set up on this connector: add [starter] api_key_file to connector.toml (`batonly starter key set` writes the file; or api_key_env naming a variable that holds the key) and restart the connector (or pass --no-starter)".into(),
        });
    }
    Ok(Some(AgentStarter { tasks, spend_usd }))
}

/// The connector's check of a request's `kept_starter` against the revision
/// it builds on: an entry is kept only when `previous` is an active
/// revision whose agent has exactly that `starter` (so a client cannot
/// add free tasks, or numbers, through "kept", and a new grant has none).
///
/// # Errors
///
/// [`StarterRefusal`] `starter_not_kept`.
pub fn check_kept_starter(
    spec: &GrantSpec,
    previous: Option<&Grant>,
) -> Result<(), StarterRefusal> {
    for (id, st) in &spec.kept_starter {
        let live = previous
            .filter(|g| g.status == GrantStatus::Active)
            .and_then(|g| g.agent(id))
            .and_then(AgentGrant::starter_raw);
        if live != Some(st) {
            return Err(StarterRefusal {
                code: starter_code::NOT_KEPT,
                message: format!(
                    "the free tasks kept for agent {id} are not the ones the grant has now; ask for them with --starter instead"
                ),
            });
        }
    }
    Ok(())
}

/// The spec with each kept `starter` entry replaced by the one the live
/// revision stores, so what is kept is never the client's own text (equal
/// by value, "0.250" for "0.25"), after [`check_kept_starter`] passes.
///
/// # Errors
///
/// [`StarterRefusal`] `starter_not_kept`.
pub fn kept_starter_from_live(
    spec: &GrantSpec,
    previous: Option<&Grant>,
) -> Result<GrantSpec, StarterRefusal> {
    check_kept_starter(spec, previous)?;
    Ok(GrantSpec {
        kept_starter: spec
            .kept_starter
            .keys()
            .filter_map(|id| {
                let st = previous?.agent(id)?.starter_raw()?;
                Some((id.clone(), st.clone()))
            })
            .collect(),
        ..spec.clone()
    })
}

/// What B's starter tasks could cost (the preview of a grant): the most
/// one person could use, and B's daily starter budget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StarterExposure {
    /// Every starter task of every agent of the grant, at its cap, USD.
    pub per_person_usd: String,
    /// B's daily starter budget, USD.
    pub daily_budget_usd: String,
}

/// `grant`'s starter exposure, or `None` when no agent has a starter policy.
#[must_use]
pub fn starter_exposure(
    grant: &Grant,
    daily_budget: &batonly_core::types::Usd,
) -> Option<StarterExposure> {
    let mut any = false;
    let mut pico: u128 = 0;
    for p in grant
        .agents
        .iter()
        .filter_map(batonly_core::grant::AgentGrant::starter_policy)
    {
        any = true;
        pico = pico.saturating_add(u128::from(p.tasks).saturating_mul(p.spend_usd.picodollars()));
    }
    any.then(|| StarterExposure {
        per_person_usd: crate::starter::format_pico(pico),
        daily_budget_usd: daily_budget.to_string(),
    })
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's skip_serializing_if signature
fn is_zero(n: &u64) -> bool {
    *n == 0
}

fn never() -> SkillPolicy {
    SkillPolicy::Never
}
fn mode1() -> Vec<u64> {
    vec![1]
}
#[allow(clippy::unnecessary_wraps)] // serde default for an Option field
fn hour() -> Option<u64> {
    Some(3600)
}
/// The longest a grant may run before it expires, in days (ten years). A
/// grant that never expires has no `expires_at` at all.
pub const MAX_EXPIRES_DAYS: u64 = 3650;

fn two() -> u64 {
    2
}
#[allow(clippy::unnecessary_wraps)] // serde default for an Option field
fn ninety() -> Option<u64> {
    Some(90)
}
fn day() -> u64 {
    86_400
}

impl Default for GrantSpec {
    fn default() -> Self {
        Self {
            agents: Vec::new(),
            skills: BTreeMap::new(),
            default_skill_policy: never(),
            plain_chat: None,
            agent_plain_chat: BTreeMap::new(),
            modes: mode1(),
            wall_clock_s: hour(),
            no_wall_clock: false,
            concurrent_tasks: two(),
            expires_in_days: ninety(),
            expires_at: None,
            base_grant_id: None,
            base_revision: None,
            expect_new: false,
            wait_s: day(),
            spend_usd: None,
            turns: None,
            auto_resubmit: 0,
            pinned: false,
            agent_skills: BTreeMap::new(),
            mode3_max_keep_s: None,
            starter: None,
            agent_starter: BTreeMap::new(),
            kept_starter: BTreeMap::new(),
            unnamed_skills: UnnamedSkills::Ask,
        }
    }
}

/// What a grant does with a configured skill its spec names nowhere
/// ([`GrantSpec::unnamed_skills`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnnamedSkills {
    /// Listed as `ask` (#391: B opts in to running it without asking).
    #[default]
    Ask,
    /// Not listed, so the grant's `default_skill_policy` decides: the grant
    /// at admission (C13, N6), where a skill the owner did not switch on is
    /// not offered at all.
    Unlisted,
}

impl UnnamedSkills {
    #[allow(clippy::trivially_copy_pass_by_ref)] // serde's signature
    fn is_ask(&self) -> bool {
        *self == Self::Ask
    }
}

/// Why a grant cannot name mode 3 on this connector.
pub const MODE3_NOT_SERVED: &str = "this connector does not serve mode 3: it needs the Hermes or OpenClaw runtime with [mode2] (OpenClaw without allow_unreviewed_runtime_version), a sandbox for the agent ([agents.mode3.sandbox] in connector.toml) and the agent's Mode 3 template enabled (`batonly connector mode3 enable <agent>`), then a restart";

/// Everything a grant revision is built from besides the spec.
#[derive(Debug, Clone)]
pub struct GrantDraft<'a> {
    /// The connector's agents.
    pub agents: &'a [AgentSpec],
    /// Modes this connector can serve.
    pub offered_modes: &'a [Mode],
    /// B.
    pub provider: DeviceId,
    /// A.
    pub requester: DeviceId,
    /// Grant ID and revision: an existing live grant's ID with its next
    /// revision, or a new ID at 1.
    pub grant_id: Uuid7,
    /// The revision.
    pub revision: u64,
    /// Now.
    pub now: Timestamp,
    /// B's starter key is **bound** to the proxy (what the running
    /// connector holds, not whether `[starter]` parses). A starter ask is
    /// refused `starter_key_missing` without it.
    pub starter_key_bound: bool,
}

impl GrantSpec {
    /// The unsigned grant document.
    ///
    /// # Errors
    ///
    /// An unknown agent or skill, a mode the connector does not serve, or
    /// values the grant schema refuses.
    pub fn to_grant(&self, d: &GrantDraft<'_>) -> Result<Grant, ConfigError> {
        self.build(d, &mut None)
    }

    /// [`Self::to_grant`], and the stable code of a refusal that has one
    /// (a [`starter_code`]).
    ///
    /// # Errors
    ///
    /// As [`Self::to_grant`], with the code.
    pub fn to_grant_coded(
        &self,
        d: &GrantDraft<'_>,
    ) -> Result<Grant, (ConfigError, Option<&'static str>)> {
        let mut code = None;
        self.build(d, &mut code).map_err(|e| (e, code))
    }

    #[allow(clippy::too_many_lines)] // one linear build of the document
    fn build(
        &self,
        d: &GrantDraft<'_>,
        code: &mut Option<&'static str>,
    ) -> Result<Grant, ConfigError> {
        match (self.wall_clock_s, self.no_wall_clock) {
            (None, false) => {
                return Err(ConfigError(
                    "a grant needs a wall-clock cap per task (--wall-clock SECS); to leave it out, pass --no-wall-clock, and each task gets the connector's ceiling ([caps] default_wall_clock_s in connector.toml, 4 hours by default)".into(),
                ));
            }
            (Some(_), true) => {
                return Err(ConfigError(
                    "a wall-clock cap and --no-wall-clock together; choose one".into(),
                ));
            }
            _ => {}
        }
        if let Some(e) = self.expires_at
            && e <= d.now
        {
            return Err(ConfigError(format!(
                "this grant expired at {e}; give it a new expiry with --expires-days DAYS (0 for none)"
            )));
        }
        // A kept expiry is within the cap like a number of days (#531).
        if let Some(e) = self.expires_at
            && e > d.now.plus_seconds(
                i64::try_from(MAX_EXPIRES_DAYS)
                    .unwrap_or(i64::MAX)
                    .saturating_mul(86_400),
            )
        {
            return Err(ConfigError(format!(
                "a grant ends in at most {MAX_EXPIRES_DAYS} days; {e} is later (--expires-days DAYS, 0 for none)"
            )));
        }
        if self.pinned && (self.agents.is_empty() || self.modes.is_empty()) {
            return Err(ConfigError(
                "a pinned grant must list its agents and modes".into(),
            ));
        }
        if self.expires_in_days.is_some_and(|n| n > MAX_EXPIRES_DAYS) {
            return Err(ConfigError(format!(
                "a grant ends in at most {MAX_EXPIRES_DAYS} days (--expires-days); for a grant that never ends, pass 0"
            )));
        }
        let mut modes = Vec::new();
        // Mode 3 is never a default: B names it (`--mode 3`), or it is
        // not in the grant.
        let asked: Vec<u64> = if self.modes.is_empty() {
            d.offered_modes
                .iter()
                .filter(|m| **m != Mode::AHostsExecution)
                .map(|m| m.number())
                .collect()
        } else {
            self.modes.clone()
        };
        for n in &asked {
            let m = Mode::try_from(*n).map_err(|e| ConfigError(e.to_string()))?;
            if !d.offered_modes.contains(&m) {
                return Err(ConfigError(match m {
                    Mode::APaysTokens => {
                        "mode 2 needs the connector's Mode 2 proxy; add [mode2] to connector.toml, or grant mode 1".into()
                    }
                    Mode::BHosts if d.offered_modes.contains(&Mode::APaysTokens) => {
                        "this connector's shared agent uses the Mode 2 proxy, so it serves mode 2 only; grant mode 2".into()
                    }
                    Mode::AHostsExecution => MODE3_NOT_SERVED.into(),
                    Mode::BHosts => format!("this connector does not serve mode {n}"),
                }));
            }
            if !modes.contains(&m) {
                modes.push(m);
            }
        }
        if modes.is_empty() {
            return Err(ConfigError("grant at least one mode".into()));
        }
        let chosen: Vec<&AgentSpec> = if self.agents.is_empty() {
            d.agents.iter().collect()
        } else {
            self.agents
                .iter()
                .map(|id| {
                    d.agents
                        .iter()
                        .find(|a| &a.id == id)
                        .ok_or_else(|| ConfigError(format!("no configured agent {id}")))
                })
                .collect::<Result<_, _>>()?
        };
        if self.pinned {
            for a in &chosen {
                if let Some(k) = a.skills.iter().find(|k| !self.skills.contains_key(&k.id)) {
                    return Err(ConfigError(format!(
                        "agent {} now has skill {}, which the grant shown did not list; connector.toml changed since, so issue the grant again",
                        a.id, k.id
                    )));
                }
            }
        }
        if self.pinned && self.agent_skills.is_empty() {
            return Err(ConfigError(
                "a pinned grant must carry each agent's skills as shown (agent_skills); run the command again".into(),
            ));
        }
        if !self.agent_skills.is_empty() {
            if !self.pinned {
                return Err(ConfigError(
                    "per-agent skill policies come only with a pinned grant".into(),
                ));
            }
            for a in &chosen {
                let Some(shown) = self.agent_skills.get(&a.id) else {
                    return Err(ConfigError(format!(
                        "agent {} was not in the grant shown; connector.toml changed since, so issue the grant again",
                        a.id
                    )));
                };
                let now: std::collections::BTreeSet<&String> =
                    a.skills.iter().map(|k| &k.id).collect();
                if now != shown.keys().collect() {
                    return Err(ConfigError(format!(
                        "agent {}'s skills are not the ones in the grant shown; connector.toml changed since, so issue the grant again",
                        a.id
                    )));
                }
            }
            if let Some(id) = self
                .agent_skills
                .keys()
                .find(|id| !chosen.iter().any(|a| &&a.id == id))
            {
                return Err(ConfigError(format!(
                    "agent {id} has skill policies but is not shared by this grant"
                )));
            }
        }
        if let Some(id) = self
            .agent_plain_chat
            .keys()
            .find(|id| !chosen.iter().any(|a| &&a.id == id))
        {
            return Err(ConfigError(format!(
                "agent {id} has a plain-chat policy but is not shared by this grant"
            )));
        }
        for s in self.skills.keys() {
            if !chosen.iter().any(|a| a.skills.iter().any(|k| &k.id == s)) {
                return Err(ConfigError(format!(
                    "no shared agent has skill {s}; the configured skills are listed in connector.toml"
                )));
            }
        }
        if let Some(k) = self.mode3_max_keep_s {
            if !modes.contains(&Mode::AHostsExecution) {
                return Err(ConfigError(
                    "a longest keep time (--max-keep-s) is for mode 3; grant mode 3 too (--mode 3), or leave it out".into(),
                ));
            }
            if k > batonly_core::mode3::MAX_KEEP_S {
                return Err(ConfigError(format!(
                    "--max-keep-s {k}: use 0 to {} seconds (24 hours)",
                    batonly_core::mode3::MAX_KEEP_S
                )));
            }
        }
        let spend_usd: Option<batonly_core::types::Usd> = match &self.spend_usd {
            Some(s) => Some(
                s.parse()
                    .map_err(|_| ConfigError(format!("spend cap {s:?} is not a dollar amount")))?,
            ),
            None => None,
        };
        // A cap A cannot mint a key under admits no Mode 2 or 3 task at all.
        if (modes.contains(&Mode::APaysTokens) || modes.contains(&Mode::AHostsExecution))
            && let Some(s) = &spend_usd
            && s.picodollars() < batonly_core::types::Usd::MIN_KEY_LIMIT_PICO
        {
            return Err(ConfigError(format!(
                "A limit of ${s} per task is too small for any mode {} task (the smallest limit the sender's key can carry is $0.000001). Set a larger --spend, or leave it out.",
                if modes.contains(&Mode::APaysTokens) {
                    "2"
                } else {
                    "3"
                }
            )));
        }
        let caps = Caps {
            spend_usd,
            wall_clock_s: self.wall_clock_s,
            turns: self.turns,
        };
        if let Some(id) = self
            .agent_starter
            .keys()
            .find(|id| !chosen.iter().any(|a| &&a.id == id))
        {
            return Err(ConfigError(format!(
                "agent {id} has a starter ask but is not shared by this grant"
            )));
        }
        // Each agent's starter: an ask is validated (and refused), a kept
        // one from the revision this builds on is dropped when it no longer
        // applies (starter-tasks.md § 4.5); an agent with neither has none.
        let mut starters: BTreeMap<&str, AgentStarter> = BTreeMap::new();
        for a in &chosen {
            let ask = self.agent_starter.get(&a.id).or(self.starter.as_ref());
            let one = match ask {
                Some(ask) => validate_starter(ask, &modes, d.starter_key_bound).map_err(|r| {
                    *code = Some(r.code);
                    ConfigError(r.message)
                })?,
                None => self
                    .kept_starter
                    .get(&a.id)
                    .filter(|_| starter_modes_ok(&modes))
                    .cloned(),
            };
            if let Some(one) = one {
                starters.insert(&a.id, one);
            }
        }
        let agents = chosen
            .iter()
            .map(|a| {
                Ok(AgentGrant::new(
                    a.id.parse()
                        .map_err(|_| ConfigError(format!("bad agent id {}", a.id)))?,
                    a.skills
                        .iter()
                        .filter_map(|s| {
                            // The policy shown for this agent, when pinned
                            // per agent (checked above to cover every
                            // skill), else the one for this skill ID; a
                            // skill named in neither is `ask`, or not
                            // listed at all ([`UnnamedSkills::Unlisted`]).
                            let shown = self.agent_skills.get(&a.id).and_then(|m| m.get(&s.id));
                            let policy = shown.or_else(|| self.skills.get(&s.id)).copied();
                            let policy = match (policy, self.unnamed_skills) {
                                (Some(p), _) => p,
                                (None, UnnamedSkills::Ask) => SkillPolicy::Ask,
                                (None, UnnamedSkills::Unlisted) => return None,
                            };
                            Some((s.id.clone(), policy))
                        })
                        .collect(),
                    self.agent_plain_chat
                        .get(&a.id)
                        .copied()
                        .or(self.plain_chat),
                    self.default_skill_policy,
                    modes.clone(),
                    modes[0],
                    None,
                )
                .with_starter(starters.get(a.id.as_str()).cloned()))
            })
            .collect::<Result<Vec<_>, ConfigError>>()?;
        let g = Grant {
            v: 1,
            grant_id: d.grant_id.clone(),
            revision: d.revision,
            status: GrantStatus::Active,
            provider: d.provider.clone(),
            requester: d.requester.clone(),
            issued_at: d.now,
            // At most `MAX_EXPIRES_DAYS` from now, either way: checked above.
            expires_at: self.expires_at.or_else(|| {
                self.expires_in_days.filter(|n| *n > 0).map(|n| {
                    d.now
                        .plus_seconds(i64::try_from(n).unwrap_or(i64::MAX).saturating_mul(86_400))
                })
            }),
            agents,
            caps,
            concurrent_tasks: self.concurrent_tasks,
            timeouts: Timeouts {
                approval_s: self.wait_s,
                input_s: self.wait_s,
            },
            restart: Restart {
                auto_resubmit_max: self.auto_resubmit,
            },
            // The MVP proxy serves OpenRouter Chat Completions keys only.
            mode2: modes
                .contains(&Mode::APaysTokens)
                .then(|| batonly_core::grant::Mode2 {
                    providers: vec![batonly_core::grant::Mode2Provider::OpenRouter],
                    formats: vec![batonly_core::grant::Mode2Format::OpenAiChatCompletions],
                    via_a: false,
                }),
            mode3: self
                .mode3_max_keep_s
                .map(|max_keep_s| batonly_core::grant::Mode3 { max_keep_s }),
            signatures: Vec::new(),
        };
        g.validate_unsigned().map_err(|v| {
            ConfigError(
                v.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; "),
            )
        })?;
        Ok(g)
    }
}

/// Build the runtime adapter the config names.
///
/// `connector_dir` is `<data dir>/connector`, which holds the shared
/// agents' workspaces and homes and the adapters' journals. `peers` are the
/// paired devices (Hermes reads their tokens from the home's `.env`).
///
/// # Errors
///
/// The runtime cannot be set up; the connector must not serve then.
pub async fn build_runtime(
    cfg: &ConnectorConfig,
    connector_dir: &Path,
    peers: &[DeviceId],
    clock: Arc<dyn Clock>,
    mode2: Option<&crate::mode2::ProxyEndpoint>,
    mode1: Option<&crate::mode2::ProxyEndpoint>,
    shared_skills: &BTreeMap<String, Vec<crate::shared_skills::SharedSkill>>,
) -> Result<Arc<dyn RuntimeAdapter>, ConfigError> {
    build_runtime_for_mode3(
        cfg,
        connector_dir,
        peers,
        clock,
        mode2,
        mode1,
        shared_skills,
        None,
    )
    .await
    .map(|b| b.adapter)
}

/// What [`build_runtime_for_mode3`] built.
pub struct BuiltRuntime {
    /// The runtime adapter.
    pub adapter: Arc<dyn RuntimeAdapter>,
    /// OpenClaw with its Mode 3 slot pool in place: the adapter the attempt
    /// host assigns slots on. `None` for every other runtime, and for an
    /// OpenClaw whose Mode 3 is not set up (then nothing of Mode 3 is in
    /// B's OpenClaw config, and no host may be installed).
    pub openclaw_mode3: Option<Arc<crate::runtime::openclaw::OpenClawAdapter>>,
    /// The per-requester copies' setup ([`super::DaemonOptions::copies`]),
    /// for a runtime built with [`CopiesInputs`]. `None` for a shared
    /// agent.
    pub copies: Option<super::copies::CopiesSetup>,
}

/// What the daemon gives the runtime builders for an agent served with a
/// copy per requester (12c 6a2 B5): the one payer's proxy, the `[instances]`
/// settings and the approved skills a copy carries.
pub struct CopiesInputs {
    /// The connector's proxies, one per payer (one payer per connector
    /// until 6b).
    pub proxies: Arc<dyn crate::runtime::openclaw::instances::CopyProxies>,
    /// `[instances]`.
    pub settings: crate::instances::InstanceSettings,
    /// The skills a copy carries for a grant.
    pub skills: super::copies::SkillsFor,
    /// The same proxies as [`Self::proxies`], by payer: Hermes copies reach
    /// them over loopback with a route of their own
    /// ([`hermes_copies_config`]).
    pub payers: Arc<crate::runtime::openclaw::instances::PayerProxies>,
    /// B's Mode 1 key, held otherwise only in the proxy's memory: a Hermes
    /// copy's home is scanned for it.
    pub model_keys: Vec<batonly_proxy::Secret>,
}

impl std::fmt::Debug for CopiesInputs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CopiesInputs")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

/// The skills a copy carries for a grant (#427, instances.md § 2.4): the
/// approved, loaded skills of its agent (`loaded`, as
/// [`load_shared_skills`] read them at start) that the grant names itself
/// with `auto` or `ask`. A skill the grant marks `never`, and one it leaves
/// out (whatever its `default_skill_policy`, `never` or `ask`), is not
/// carried: a skill switched on after a grant was issued never reaches that
/// friend's copy. An agent with none carries none.
#[must_use]
pub fn skills_for(
    loaded: &BTreeMap<String, Vec<crate::shared_skills::SharedSkill>>,
) -> super::copies::SkillsFor {
    let loaded = loaded.clone();
    Arc::new(move |agent: &str, grant: &Grant| {
        use batonly_core::grant::SkillPolicy;
        let Some(skills) = loaded.get(agent) else {
            return crate::instances::CarriedSkills::default();
        };
        // A grant that does not name the agent carries nothing from it.
        let Some(ag) = grant.agents.iter().find(|a| a.agent_id.as_str() == agent) else {
            return crate::instances::CarriedSkills::default();
        };
        crate::instances::CarriedSkills::new(
            skills
                .iter()
                .filter(|s| matches!(ag.skills.get(&s.name), Some(p) if *p != SkillPolicy::Never))
                .map(|s| crate::instances::SkillPin {
                    name: s.name.clone(),
                    sha256: s
                        .sha256
                        .strip_prefix("sha256:")
                        .unwrap_or(&s.sha256)
                        .to_owned(),
                })
                .collect(),
        )
    })
}

/// The copies' proxies from the connector's bound proxies (`mode2`: the
/// Mode 2 proxy and its endpoint, A pays; `mode1`: the metered Mode 1
/// proxy, B pays). They are the **same** proxies the daemon's shared
/// profile uses (shared, not rebound): one payer per connector until 6b, so
/// at most one is set.
///
/// # Errors
///
/// A payer whose model is not named (the copies' entries name it).
pub fn payer_proxies(
    mode2: Option<(&Arc<batonly_proxy::Proxy>, &crate::mode2::ProxyEndpoint)>,
    mode1: Option<(&Arc<batonly_proxy::Proxy>, &crate::mode2::ProxyEndpoint)>,
) -> Result<crate::runtime::openclaw::instances::PayerProxies, ConfigError> {
    let take =
        |what: &str, p: Option<(&Arc<batonly_proxy::Proxy>, &crate::mode2::ProxyEndpoint)>| {
            p.map(|(proxy, e)| {
            if e.model.is_empty() {
                Err(ConfigError(format!(
                    "isolation = \"per_requester\" needs the {what} model named (mode_not_served)"
                )))
            } else {
                Ok((Arc::clone(proxy), e.model.clone()))
            }
        })
        .transpose()
        };
    Ok(crate::runtime::openclaw::instances::PayerProxies {
        provider: take("[runtime.model]", mode1)?,
        requester: take("[mode2] model", mode2)?,
    })
}

/// The copies' inputs for `cfg` (see [`CopiesInputs`]): the payer proxies
/// from the bound ones, `[instances]`, and the skills `shared_skills` that
/// load now.
///
/// # Errors
///
/// As [`payer_proxies`].
pub fn copies_inputs(
    cfg: &ConnectorConfig,
    mode2: Option<(&Arc<batonly_proxy::Proxy>, &crate::mode2::ProxyEndpoint)>,
    mode1: Option<(&Arc<batonly_proxy::Proxy>, &crate::mode2::ProxyEndpoint)>,
    shared_skills: &BTreeMap<String, Vec<crate::shared_skills::SharedSkill>>,
    mode1_key: Option<&batonly_proxy::Secret>,
) -> Result<CopiesInputs, ConfigError> {
    let payers = Arc::new(payer_proxies(mode2, mode1)?);
    // B's Mode 1 key is the one the proxy was bound with (`mode1_key`, read
    // once at bind): never read again from its variable, which may have
    // changed since, so the homes' key scan covers the key the proxy can use
    // (B5H-03).
    let model_keys = mode1_key.cloned().into_iter().collect();
    Ok(CopiesInputs {
        proxies: payers.clone(),
        payers,
        settings: cfg.instances.clone(),
        skills: skills_for(shared_skills),
        model_keys,
    })
}

/// What [`start_openclaw_with_copies`] built.
pub struct OpenClawCopies {
    /// The adapter, started with the copies.
    pub adapter: Arc<crate::runtime::openclaw::OpenClawAdapter>,
    /// The copies' runtime (also in [`Self::setup`]).
    pub instances: Arc<crate::runtime::openclaw::instances::OpenClawInstances>,
    /// The copies' task path (also in [`Self::setup`]).
    pub router: Arc<crate::runtime::openclaw::copy_router::OpenClawCopyRouter>,
    /// For [`super::DaemonOptions::copies`].
    pub setup: super::copies::CopiesSetup,
}

/// Start the OpenClaw adapter for an agent served with a copy per requester
/// and build the copies' setup (12c 6a2 B5g): `OpenClawInstances` over the
/// adapter's own `control` and config lock, the adapter started with them,
/// and the router. `icfg` is the copies' paths (its Mode 3 slot set is
/// taken from `oc`, so the copies and the adapter read one). `peers` are
/// the requesters that hold a live grant on a **shared** agent: the shared
/// entry of a copy's agent has no peer, so for it this is empty.
///
/// Nothing is served until the daemon starts the router (the sync of the
/// copies); the shared agent's entry stays unreachable (D26).
///
/// # Errors
///
/// The adapter or the copies cannot be set up; the connector must not
/// serve then.
pub async fn start_openclaw_with_copies(
    oc: crate::runtime::openclaw::OpenClawConfig,
    control: Arc<dyn crate::runtime::openclaw::OpenClawControl>,
    mut icfg: crate::runtime::openclaw::instances::InstancesConfig,
    inputs: CopiesInputs,
    peers: &[DeviceId],
) -> Result<OpenClawCopies, ConfigError> {
    use crate::runtime::openclaw::copy_router::OpenClawCopyRouter;
    use crate::runtime::openclaw::instances::OpenClawInstances;
    use crate::runtime::openclaw::{OpenClawAdapter, slot_template_for};
    let agent = oc.agent_id.clone();
    // One owner of `exposeAgents`: the copies read the adapter's slot set.
    icfg.slots = slot_template_for(&oc).map_err(|e| ConfigError(format!("OpenClaw: {e}")))?;
    let inst = Arc::new(
        OpenClawInstances::new(icfg, Arc::clone(&control), inputs.proxies, Arc::default())
            .map_err(|e| ConfigError(format!("OpenClaw copies: {e}")))?,
    );
    let namespace = inst
        .namespace()
        .map_err(|e| ConfigError(format!("OpenClaw copies: {e}")))?;
    let adapter = Arc::new(
        OpenClawAdapter::start_with_instances(oc, control, Arc::clone(&inst))
            .await
            .map_err(|e| ConfigError(format!("OpenClaw: {e}")))?,
    );
    adapter.retain_peers(peers).await.map_err(|e| {
        ConfigError(format!(
            "OpenClaw: dropping peers without a live grant: {e}"
        ))
    })?;
    let router = Arc::new(OpenClawCopyRouter::new(
        Arc::clone(&adapter),
        Arc::clone(&inst),
    ));
    let mut setup = super::copies::CopiesSetup::new(
        [agent],
        Arc::clone(&inst) as Arc<dyn crate::instances::InstanceRuntime>,
        Arc::clone(&router) as Arc<dyn super::CopyRouter>,
        namespace,
    );
    setup.settings = inputs.settings;
    setup.skills = inputs.skills;
    setup.runtime_label = "openclaw";
    Ok(OpenClawCopies {
        adapter,
        instances: inst,
        router,
        setup,
    })
}

/// The way back from `per_requester` to a shared agent on OpenClaw (12c 6a2
/// B5i, B2-03): at a start whose config has **no** `per_requester` agent
/// and whose store holds no copy, take the dead end `rh-none` and what
/// routed to it out of B's `openclaw.json`, so the shared adapter can start
/// on it ([`OpenClawInstances::leave_copies`]). Nothing for another runtime,
/// for a config with a `per_requester` agent (the dead end is what keeps its
/// shared entry unreachable, D26), or before OpenClaw's config exists. The
/// daemon calls it only after
/// [`check_copies_remain`](super::check_copies_remain).
///
/// # Errors
///
/// The config cannot be changed, or holds a reserved name that is B's.
pub async fn leave_openclaw_copies(
    cfg: &ConnectorConfig,
    connector_dir: &Path,
    known: BTreeSet<String>,
) -> Result<(), ConfigError> {
    use crate::runtime::openclaw::OpenClawConfig;
    let RuntimeConfig::Openclaw {
        gateway_url,
        openclaw_bin,
        node_bin,
        config_path,
        state_dir,
        ..
    } = &cfg.runtime
    else {
        return Ok(());
    };
    if !cfg.per_requester_agents().is_empty() {
        return Ok(());
    }
    let agent = &cfg.agents[0].id;
    let (config_path, env) = openclaw_paths(config_path.as_ref(), state_dir.as_ref(), gateway_url)?;
    if !config_path.exists() {
        return Ok(());
    }
    let (mut control, _, _) = openclaw_control_off_thread(
        openclaw_bin.as_ref(),
        node_bin.as_deref(),
        env,
        connector_dir,
    )
    .await?;
    // Removing the copies writes B's openclaw.json: backed up first, like
    // every other write (#393, "no backup, no write"), and before the
    // runtime with its own backups is built.
    control.backups = Some(openclaw_backups(connector_dir, &config_path)?);
    #[allow(unused_mut)] // only Mode 3 slots (Unix) change it
    let mut oc = OpenClawConfig::new(
        gateway_url,
        agent,
        config_path,
        connector_dir.to_path_buf(),
        connector_dir.join("openclaw-journal.sqlite"),
    );
    #[cfg(unix)]
    {
        oc.mode3_slots = openclaw_mode3_slots(cfg, connector_dir)?;
    }
    let Some(state) = crate::runtime::subscription::openclaw_state_dir(
        state_dir.as_deref(),
        &oc.config_path,
        &|k| std::env::var_os(k),
    ) else {
        return Ok(());
    };
    let mut icfg = crate::runtime::openclaw::instances::InstancesConfig::new(
        agent,
        oc.config_path.clone(),
        connector_dir.to_path_buf(),
        state,
        connector_dir.to_path_buf(),
    );
    icfg.slots = crate::runtime::openclaw::slot_template_for(&oc)
        .map_err(|e| ConfigError(format!("OpenClaw: {e}")))?;
    leave_copies_with(Arc::new(control), icfg, known).await
}

/// [`leave_openclaw_copies`] over a given `control` and settings (the
/// tests' seam).
///
/// # Errors
///
/// As [`leave_openclaw_copies`].
pub async fn leave_copies_with(
    control: Arc<dyn crate::runtime::openclaw::OpenClawControl>,
    icfg: crate::runtime::openclaw::instances::InstancesConfig,
    known: BTreeSet<String>,
) -> Result<(), ConfigError> {
    use crate::runtime::openclaw::instances::{NoProxies, OpenClawInstances};
    let inst = OpenClawInstances::new(icfg, control, Arc::new(NoProxies), Arc::default())
        .map_err(|e| ConfigError(format!("OpenClaw copies: {e}")))?;
    // Only a copy the connector's own records held is its to remove.
    crate::instances::InstanceRuntime::set_records(
        &inst,
        Arc::new(move |id| known.contains(id.as_str())),
    );
    let left = inst
        .leave_copies()
        .await
        .map_err(|e| ConfigError(format!("OpenClaw: leaving the per-requester copies: {e}")))?;
    if left.dead_end || left.copies > 0 || left.workspaces > 0 {
        batonly_core::elog!(
            "batonly-connector: the agent is shared again: the per-requester copies' parts were taken out of OpenClaw's config ({} leftover cop{}, dead end {})",
            left.copies,
            if left.copies == 1 { "y" } else { "ies" },
            if left.dead_end { "removed" } else { "absent" }
        );
    }
    Ok(())
}

/// The code of the refusal of `mode1_file_turns` with Hermes copies.
pub const PER_REQUESTER_FILE_TURNS_CODE: &str = "per_requester_mode1_file_turns";

/// The code of the refusal of a Hermes `port` with `per_requester`: each
/// copy's gateway takes a free loopback port of its own at every start
/// (instances.md § 3.2), so a fixed `port` would be ignored.
pub const PER_REQUESTER_HERMES_PORT_CODE: &str = "per_requester_hermes_port";

/// The refusal of a friends' copies config whose owner key is not an
/// OpenRouter key (Steerer, 16 Dec, option A: the connector does not start):
/// its code.
pub const COPIES_NEED_OPENROUTER_CODE: &str = "copies_need_openrouter";

/// Dee's words (16 Dec) for that refusal: the doctor's `Connector config`
/// line and the app's setup check.
pub const COPIES_NEED_OPENROUTER: &str = "Sharing can't start with this AI key. Batonly needs an OpenRouter key for your friends' cards, and this key is for another service.";

/// Dee's fix for it in the doctor (16 Dec), with the full path of
/// `connector.toml` in place of `{path}`. It never asks for the key itself
/// in the file or on a command line.
pub const COPIES_NEED_OPENROUTER_FIX: &str = "Set an OpenRouter key by hand. Put the key in a file only you can read. Then, in {path}, under [runtime.model], set provider = \"openrouter\" and api_key_file to that file's path. Then run batonly connector service restart.";

/// Dee's words (16 Dec) for a friends' copies config whose model is not one
/// of Batonly's (a `PASS` line): the copies run on the key box's routing.
pub const COPIES_USE_BATONLY_MODELS: &str = "The copies of your agent for your friends don't use the model in your OpenClaw settings. Batonly runs their cards on Claude Haiku 5.5 first and DeepSeek V4.1 Flash second, through services set to keep nothing of what is sent. Your own use of your agent is not changed.";

/// Where the guards line of a waiting task goes.
#[cfg(any(unix, windows))]
pub type GuardLog = Arc<dyn Fn(&str) + Send + Sync>;

/// What [`build_hermes_copies`] built.
#[cfg(any(unix, windows))]
pub struct HermesCopies {
    /// The copies' runtime (also in [`Self::setup`]).
    pub instances: Arc<crate::runtime::hermes::instances::HermesInstances>,
    /// The copies' task path (also in [`Self::setup`]).
    pub router: Arc<crate::runtime::hermes::instances::router::HermesCopyRouter>,
    /// What the daemon gets as its shared adapter: **no shared gateway
    /// runs** (D33), its readiness and facts are the copies' pool's.
    pub front: Arc<dyn RuntimeAdapter>,
    /// For [`super::DaemonOptions::copies`].
    pub setup: super::copies::CopiesSetup,
}

/// A copy's proxy route for one payer: the proxy's loopback address, the
/// payer's model, and its profile map.
#[cfg(any(unix, windows))]
fn hermes_route(
    p: Option<&(Arc<batonly_proxy::Proxy>, String)>,
) -> Option<crate::runtime::hermes::instances::ProxyRoute> {
    p.map(
        |(proxy, model)| crate::runtime::hermes::instances::ProxyRoute {
            base_url: format!("http://127.0.0.1:{}/v1", proxy.local_addr().port()),
            model: model.clone(),
            profiles: Arc::clone(proxy)
                as Arc<dyn crate::runtime::hermes::instances::ProxyProfiles>,
        },
    )
}

/// How long one start attempt of a copy's gateway may take to become ready
/// (the first probe turn after a start took 20 to 40 s in spike #2).
#[cfg(any(unix, windows))]
const HERMES_COPY_START_ATTEMPT: std::time::Duration = std::time::Duration::from_secs(150);

/// The Hermes copies' settings from the shared setup (the same release
/// check and binary as the shared agent's, [`HermesSetup::check_release`])
/// and the daemon's inputs: the connector dir, the agent, the one
/// resolved `hermes` path, the version gate, supervisor timings,
/// `[instances]`, each payer's proxy route and B's model key.
#[cfg(any(unix, windows))]
#[must_use]
pub fn hermes_copies_config(
    h: &HermesSetup<'_>,
    release: &ReleaseCheck,
    inputs: &CopiesInputs,
    clock: Arc<dyn Clock>,
) -> crate::runtime::hermes::instances::HermesInstancesConfig {
    crate::runtime::hermes::instances::HermesInstancesConfig {
        connector_dir: h.connector_dir.to_path_buf(),
        agent: h.agent.to_owned(),
        hermes_bin: release.bin.clone(),
        version_gate: Some(crate::runtime::hermes::supervisor::VersionGate {
            scratch: h.connector_dir.to_path_buf(),
            allow: h.allow_unreviewed_version,
            allow_install_env: h.allow_install_env,
        }),
        supervisor: h.supervisor.config.clone().unwrap_or_default(),
        settings: inputs.settings.clone(),
        provider: hermes_route(inputs.payers.provider.as_ref()),
        requester: hermes_route(inputs.payers.requester.as_ref()),
        model_keys: inputs.model_keys.clone(),
        start_attempt_timeout: HERMES_COPY_START_ATTEMPT,
        port_attempts: 3,
        probe: Arc::new(crate::runtime::hermes::instances::SystemProbe),
        clock,
        lookup: h.lookup.clone(),
    }
}

/// Build the Hermes copies for an agent served with a copy per requester
/// (12c 6a2 B5h): `HermesInstances`, the router over it, the front the
/// daemon takes as its shared adapter (**no shared gateway is built or
/// started**, D33) and the copies' setup. `opener` is how a copy's
/// adapter reaches its gateway (`None`: the real one; tests pass fakes);
/// `guard_log` is where the waiting tasks' guards line goes (`None`: the log).
/// Nothing is served until the daemon starts the router.
///
/// # Errors
///
/// The copies' namespace cannot be made.
#[cfg(any(unix, windows))]
pub fn build_hermes_copies(
    icfg: crate::runtime::hermes::instances::HermesInstancesConfig,
    facts: crate::runtime::hermes::instances::copy_adapter::CopyFacts,
    opener: Option<crate::runtime::hermes::instances::copy_adapter::GatewayOpener>,
    skills: super::copies::SkillsFor,
    guard_log: Option<GuardLog>,
) -> Result<HermesCopies, ConfigError> {
    use crate::runtime::hermes::instances::HermesInstances;
    use crate::runtime::hermes::instances::copy_adapter::real_opener;
    use crate::runtime::hermes::instances::router::{
        HermesCopyRouter, SHUTDOWN_BOUND, TICK_BOUND, log_pool_event,
    };
    let agent = icfg.agent.clone();
    let settings = icfg.settings.clone();
    let instances = Arc::new(HermesInstances::new(icfg, Arc::new(|e| log_pool_event(&e))));
    let namespace = crate::instances::Namespace::with_sibling_orphans(instances.homes_root())
        .map_err(|e| ConfigError(format!("Hermes copies: {e}")))?;
    let mut router = HermesCopyRouter::with_parts(
        Arc::clone(&instances),
        facts,
        opener.unwrap_or_else(real_opener),
        TICK_BOUND,
        SHUTDOWN_BOUND,
    );
    if let Some(log) = guard_log {
        router = router.with_guard_log(log);
    }
    let router = Arc::new(router);
    let front = router.front();
    let mut setup = super::copies::CopiesSetup::new(
        [agent],
        Arc::clone(&instances) as Arc<dyn crate::instances::InstanceRuntime>,
        Arc::clone(&router) as Arc<dyn super::CopyRouter>,
        namespace,
    );
    setup.settings = settings;
    setup.skills = skills;
    setup.runtime_label = "hermes";
    Ok(HermesCopies {
        instances,
        router,
        front,
        setup,
    })
}

/// Where the connector's own programs are, for Mode 3: the running
/// executable (the SSH master's `ProxyCommand`) and the `batonly-ssh`
/// wrapper beside it. `None` (with a line in the log) when the wrapper is
/// not there: Mode 3 is then off.
#[cfg(unix)]
pub(crate) fn mode3_programs() -> Option<(PathBuf, PathBuf)> {
    let program = std::env::current_exe().ok()?.canonicalize().ok()?;
    let wrapper = program.parent()?.join("batonly-ssh");
    if !wrapper.is_file() {
        batonly_core::elog!(
            "batonly-connector: Mode 3 is off: {} is not beside the connector",
            wrapper.display()
        );
        return None;
    }
    Some((program, wrapper))
}

/// The Mode 3 slot pool's settings for an OpenClaw connector, `None` unless
/// an agent is fully set up for Mode 3 ([`mode3_sandboxes`]) and the
/// wrapper is beside the connector: then, and only then, the slot agents
/// are written into B's OpenClaw config. `sandbox.ssh.command` is a
/// launcher in the data directory that names it for the wrapper
/// ([`crate::mode3::wrapper::write_openclaw_launcher`]), since OpenClaw
/// runs that command as a bare program.
#[cfg(unix)]
fn openclaw_mode3_slots(
    cfg: &ConnectorConfig,
    connector_dir: &Path,
) -> Result<Option<crate::runtime::openclaw::slots::SlotsConfig>, ConfigError> {
    if cfg.mode3_runtime() != Some(crate::mode3::Mode3Runtime::OpenClaw)
        || mode3_sandboxes_logged(cfg, connector_dir, false).is_empty()
    {
        return Ok(None);
    }
    let Some((_, wrapper)) = mode3_programs() else {
        return Ok(None);
    };
    let Some(data_dir) = connector_dir
        .parent()
        .and_then(|d| std::path::absolute(d).ok())
    else {
        return Ok(None);
    };
    let launcher = crate::mode3::wrapper::write_openclaw_launcher(&data_dir, &wrapper)
        .map_err(|e| ConfigError(format!("Mode 3: the wrapper's launcher: {e}")))?;
    let count = usize::try_from(cfg.mode3.max_concurrent).unwrap_or(1);
    Ok(Some(crate::runtime::openclaw::slots::SlotsConfig::new(
        count,
        data_dir.clone(),
        data_dir.join("connector"),
        launcher,
    )))
}

/// [`build_runtime`], and for OpenClaw the Mode 3 slot pool when Mode 3 is
/// set up ([`BuiltRuntime::openclaw_mode3`]).
///
/// # Errors
///
/// As [`build_runtime`].
#[allow(clippy::too_many_lines, clippy::too_many_arguments)] // one arm per runtime; the copies' inputs came last
pub async fn build_runtime_for_mode3(
    cfg: &ConnectorConfig,
    connector_dir: &Path,
    peers: &[DeviceId],
    clock: Arc<dyn Clock>,
    mode2: Option<&crate::mode2::ProxyEndpoint>,
    mode1: Option<&crate::mode2::ProxyEndpoint>,
    shared_skills: &BTreeMap<String, Vec<crate::shared_skills::SharedSkill>>,
    copies: Option<CopiesInputs>,
) -> Result<BuiltRuntime, ConfigError> {
    let plain = |adapter: Arc<dyn RuntimeAdapter>| BuiltRuntime {
        adapter,
        openclaw_mode3: None,
        copies: None,
    };
    if cfg.mode2.is_some() != mode2.is_some() {
        return Err(ConfigError(
            "[mode2] and the Mode 2 proxy endpoint must be given together".into(),
        ));
    }
    match &cfg.runtime {
        #[cfg(not(any(test, debug_assertions, feature = "test-util")))]
        RuntimeConfig::Fake { .. } => Err(ConfigError(super::FAKE_RUNTIME_RELEASE_REFUSAL.into())),
        #[cfg(any(test, debug_assertions, feature = "test-util"))]
        RuntimeConfig::Fake { reply } => {
            let caps = crate::runtime::AdapterCapabilities {
                poll_interval: std::time::Duration::from_millis(200),
                ..crate::runtime::fake::openclaw_like()
            };
            let fake = crate::runtime::fake::FakeAdapter::new(caps, clock);
            fake.set_default(crate::runtime::fake::Behaviour::complete_text(
                reply.as_deref().unwrap_or("ok"),
            ));
            Ok(plain(Arc::new(fake)))
        }
        RuntimeConfig::Openclaw {
            gateway_url,
            openclaw_bin,
            node_bin,
            config_path,
            state_dir,
            allow_unreviewed_runtime_version,
            ..
        } => {
            use crate::runtime::openclaw::{OpenClawAdapter, OpenClawConfig};
            let agent = &cfg.agents[0].id;
            let (config_path, env) =
                openclaw_paths(config_path.as_ref(), state_dir.as_ref(), gateway_url)?;
            let (mut control, resolved_bin, warning) = openclaw_control_off_thread(
                openclaw_bin.as_ref(),
                node_bin.as_deref(),
                env,
                connector_dir,
            )
            .await?;
            warn_openclaw(warning.as_ref());
            // Every write to B's openclaw.json is backed up first (#393).
            control.backups = Some(openclaw_backups(connector_dir, &config_path)?);
            let mut oc = OpenClawConfig::new(
                gateway_url,
                agent,
                config_path,
                connector_dir.to_path_buf(),
                connector_dir.join("openclaw-journal.sqlite"),
            );
            oc.mode2 = mode2.cloned();
            oc.mode1_file_turns = cfg.files.mode1_file_turns;
            oc.state_dir = state_dir.clone();
            oc.allow_unreviewed_version = *allow_unreviewed_runtime_version;
            oc.shared_skills = shared_skills.get(agent).cloned().unwrap_or_default();
            oc.lookup = cfg.lookup_launch(agent, connector_dir)?;
            // Mode 3: the slot pool, only when an agent is set up for it.
            #[cfg(unix)]
            {
                oc.mode3_slots = openclaw_mode3_slots(cfg, connector_dir)?;
            }
            let with_slots = oc.mode3_slots.is_some();
            let workspace = connector_dir
                .join(crate::lockdown::OPENCLAW_SHARED_WORKSPACE_DIR)
                .join(agent);
            // `copies` goes with an agent served per requester, and only
            // with it.
            let per_requester = cfg.isolation_of(agent) == Isolation::PerRequester;
            if per_requester != copies.is_some() {
                return Err(ConfigError(if per_requester {
                    "isolation = \"per_requester\": the copies' inputs are missing (per_requester_not_served)".into()
                } else {
                    "the copies' inputs were given for an agent that is shared".into()
                }));
            }
            let (adapter, copies_setup) = if let Some(inputs) = copies {
                // The shared entry of a copy's agent has no peer (D26): the
                // `peers` given are those of shared agents only.
                let state = crate::runtime::subscription::openclaw_state_dir(
                    state_dir.as_deref(),
                    &oc.config_path,
                    &|k| std::env::var_os(k),
                )
                .ok_or_else(|| {
                    ConfigError(
                        "OpenClaw: copies need OpenClaw's state directory: set [runtime] state_dir"
                            .into(),
                    )
                })?;
                let mut icfg = crate::runtime::openclaw::instances::InstancesConfig::new(
                    agent,
                    oc.config_path.clone(),
                    connector_dir.to_path_buf(),
                    state,
                    connector_dir.to_path_buf(),
                );
                icfg.lookups = oc.lookup.is_some();
                let built =
                    start_openclaw_with_copies(oc, Arc::new(control), icfg, inputs, peers).await?;
                (built.adapter, Some(built.setup))
            } else {
                let adapter = OpenClawAdapter::start(oc, Arc::new(control))
                    .await
                    .map_err(|e| ConfigError(format!("OpenClaw: {e}")))?;
                // No peer token without a live grant: a revoke made while the
                // connector was down (or lost to a restart during a deferred
                // start) is applied before anything is served or written.
                adapter.retain_peers(peers).await.map_err(|e| {
                    ConfigError(format!(
                        "OpenClaw: dropping peers without a live grant: {e}"
                    ))
                })?;
                (Arc::new(adapter), None)
            };
            // R7: what OpenClaw shows a requester's agent that we can't
            // change (B's gateway, not ours).
            batonly_core::elog!("{}", crate::runtime::OPENCLAW_HOST_NAME_WARNING);
            crate::runtime::warn_prompt_path(
                "the shared agent's workspace",
                &workspace,
                crate::runtime::DATA_DIR_REMEDY,
            );
            // The prompt's `Docs:` (and, for a git checkout, `Source:`) line
            // is OpenClaw's install path: nvm, volta, fnm or ~/.npm-global
            // put it in the home. (This is the CLI's install; the gateway is
            // usually the same one.)
            if let Some(real) = &resolved_bin {
                crate::runtime::warn_prompt_path(
                    "OpenClaw's install (the prompt's Docs:/Source: lines)",
                    real,
                    "install OpenClaw outside your home (e.g. a system-wide npm prefix)",
                );
            }
            // `repo=` is the nearest git root at or above the workspace
            // (`infra/git-root.ts` walks up to `/`, no early stop;
            // `agents.defaults.repoRoot` would override it, but the lockdown
            // refuses that key). A new workspace is `git init`ed when `git`
            // works: by the connector, which writes its `AGENTS.md` first
            // (#424, `shared_config::ensure_disclosure_block`), as OpenClaw
            // would (bootstrap is on: the lockdown refuses `skipBootstrap`),
            // and then `repo=` is the workspace, already shown. This runs before the first turn, so it can only say
            // "may".
            if let Some(repo) = crate::runtime::enclosing_git_root(&workspace) {
                batonly_core::elog!(
                    "batonly-connector: warning: the shared agent's workspace is inside the git repository {}. A new workspace is normally made its own git repository, but if that fails (no working `git`), it may show {} to requesters' agents in every prompt (repo=...). To rule it out, put the connector's data directory outside that repository (--data-dir or BATONLY_DATA_DIR)",
                    repo.display(),
                    repo.display()
                );
            }
            Ok(BuiltRuntime {
                openclaw_mode3: with_slots.then(|| Arc::clone(&adapter)),
                adapter,
                copies: copies_setup,
            })
        }
        RuntimeConfig::Boxed {} => {
            if copies.is_some() {
                return Err(ConfigError(
                    "isolation = \"per_requester\": the boxed runtime serves one shared agent only"
                        .into(),
                ));
            }
            if mode2.is_some() {
                return Err(ConfigError(
                    "[mode2] is not available with [runtime] kind = \"boxed\"".into(),
                ));
            }
            let connector_data_dir = connector_dir
                .parent()
                .map_or_else(|| connector_dir.to_path_buf(), Path::to_path_buf);
            let box_root = crate::box_paths::resolve_box_root(&connector_data_dir)
                .map_err(|e| ConfigError(format!("[runtime] kind = \"boxed\": {}", e.code())))?;
            let setup = crate::box_paths::BoxPaths::new(&box_root)
                .load_setup()
                .map_err(|e| ConfigError(format!("[runtime] kind = \"boxed\": {}", e.code())))?;
            let home = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
                .filter(|h| h.is_absolute())
                .ok_or_else(|| {
                    ConfigError(
                        "[runtime] kind = \"boxed\": the user home folder is unavailable".into(),
                    )
                })?;
            let real_home = batonly_sandbox::boxed::resolve_box_path(&home).map_err(|_| {
                ConfigError(
                    "[runtime] kind = \"boxed\": the user home folder is unavailable".into(),
                )
            })?;
            let agent =
                crate::box_runtime::BoxAgent::from_id(setup.agent.id()).ok_or_else(|| {
                    ConfigError("[runtime] kind = \"boxed\": box_agent_unsupported".into())
                })?;
            let request = crate::box_runtime::BoxRuntimeRequest {
                connector_data_dir,
                box_data_dir: box_root,
                real_home,
                agent,
                program: setup.program,
            };
            let adapter = crate::box_runtime::build_box_runtime(&request)?;
            Ok(plain(adapter))
        }
        RuntimeConfig::Hermes {
            hermes_bin,
            port,
            manage_gateway,
            model,
            allow_unreviewed_runtime_version,
            allow_hermes_install_env,
            neutral_path,
        } => {
            // `copies` goes with an agent served per requester, and only
            // with it.
            let per_requester = cfg.isolation_of(&cfg.agents[0].id) == Isolation::PerRequester;
            if per_requester != copies.is_some() {
                return Err(ConfigError(if per_requester {
                    "isolation = \"per_requester\": the copies' inputs are missing (per_requester_not_served)".into()
                } else {
                    "the copies' inputs were given for an agent that is shared".into()
                }));
            }
            let h = HermesSetup {
                neutral_path: neutral_path.clone(),
                allow_unreviewed_version: *allow_unreviewed_runtime_version,
                allow_install_env: *allow_hermes_install_env,
                agent: &cfg.agents[0].id,
                connector_dir,
                hermes_bin: hermes_bin.as_deref(),
                port: port.unwrap_or(DEFAULT_HERMES_PORT),
                manage_gateway: *manage_gateway,
                model: model.as_ref(),
                mode1,
                mode2,
                supervisor: SupervisorTimings::default(),
                mode1_file_turns: cfg.files.mode1_file_turns,
                shared_skills: shared_skills
                    .get(&cfg.agents[0].id)
                    .map_or(&[], Vec::as_slice),
                lookup: cfg.lookup_launch(&cfg.agents[0].id, connector_dir)?,
            };
            if let Some(inputs) = copies {
                // A copy's gateway takes its own free port at every start:
                // a fixed one would be ignored, so it is refused (the config
                // check says so first).
                if port.is_some() {
                    return Err(ConfigError(format!(
                        "[runtime] port with isolation = \"per_requester\": each copy's gateway takes its own free port, so a fixed port would be ignored ({PER_REQUESTER_HERMES_PORT_CODE}). Remove port"
                    )));
                }
                if cfg.files.mode1_file_turns && cfg.mode2.is_none() {
                    return Err(ConfigError(format!(
                        "[files] mode1_file_turns with isolation = \"per_requester\": a person's copy takes no file turns on your key ({PER_REQUESTER_FILE_TURNS_CODE}). Remove mode1_file_turns"
                    )));
                }
                // A gateway B runs is refused as ever (#438).
                if !h.manage_gateway {
                    return Err(ConfigError(hermes_self_run_text(
                        &crate::runtime::hermes::profile::HermesHome::root_for(
                            connector_dir,
                            h.agent,
                        )
                        .unwrap_or_default(),
                    )));
                }
                // The same consistency the shared arm requires: a model needs
                // the Mode 1 endpoint and a provider proxy behind it, `[mode2]`
                // a requester proxy, and a copy needs one payer or the other
                // (B5H-04).
                if (model.is_some() && (mode1.is_none() || inputs.payers.provider.is_none()))
                    || (mode2.is_some() && inputs.payers.requester.is_none())
                    || (inputs.payers.provider.is_none() && inputs.payers.requester.is_none())
                {
                    return Err(ConfigError(
                        "Hermes copies: the payers' proxies do not match the model settings: [runtime.model] needs the Mode 1 proxy, [mode2] the Mode 2 proxy, and each copy one payer (mode_not_served)".into(),
                    ));
                }
                #[cfg(any(unix, windows))]
                {
                    // The shared build's own release check, once: no shared
                    // home is written and no shared gateway started.
                    let release = h.check_release()?;
                    let facts = crate::runtime::hermes::copy_facts(
                        &release.version,
                        cfg.mode2.is_some(),
                        clock.now(),
                    );
                    let icfg = hermes_copies_config(&h, &release, &inputs, Arc::clone(&clock));
                    let built =
                        build_hermes_copies(icfg, facts, None, Arc::clone(&inputs.skills), None)?;
                    return Ok(BuiltRuntime {
                        adapter: built.front,
                        openclaw_mode3: None,
                        copies: Some(built.setup),
                    });
                }
                #[cfg(not(any(unix, windows)))]
                {
                    let _ = inputs;
                    return Err(ConfigError(
                        "running the Hermes gateway is supported on macOS, Linux and Windows only"
                            .into(),
                    ));
                }
            }
            Ok(plain(Arc::new(h.build(peers, clock)?)))
        }
    }
}

/// The backups every write to B's `openclaw.json` takes first (#393):
/// the connector's config backup store, watching `config_path`.
///
/// # Errors
///
/// The store can't be opened: nothing may write the file then.
pub(crate) fn openclaw_backups(
    connector_dir: &Path,
    config_path: &Path,
) -> Result<Arc<crate::config_backup::Watched>, ConfigError> {
    let data_dir = connector_dir.parent().unwrap_or(connector_dir);
    crate::config_backup::Watched::open(data_dir, config_path)
        .map(Arc::new)
        .map_err(|e| ConfigError(format!("OpenClaw config backups: {e}")))
}

/// The `openclaw` CLI the connector runs (`openclaw_bin`, default
/// `openclaw` on `PATH`) with environment `env`, and the program it
/// resolves to (`None`: not found). On macOS (#1351) the program is
/// checked first as a setup that runs
/// ([`crate::runtime::openclaw::program::resolve`]): a grey finding is
/// warned, and with `node_bin` the CLI is started by that Node.
///
/// # Errors
///
/// A relative `openclaw_bin` that cannot be made absolute; `node_bin`
/// without `openclaw_bin`, not absolute, or off macOS; on macOS a named
/// program that is gone, or one the trust check refuses.
pub(crate) fn openclaw_control(
    openclaw_bin: Option<&PathBuf>,
    node_bin: Option<&Path>,
    env: Vec<(String, String)>,
    connector_dir: &Path,
) -> Result<OpenclawCli, ConfigError> {
    let mut bin = openclaw_bin
        .cloned()
        .unwrap_or_else(|| PathBuf::from("openclaw"));
    // A relative path with a directory part would break once the
    // CLI runs in another cwd (below): make it absolute first.
    if bin.is_relative() && bin.components().count() > 1 {
        bin = std::path::absolute(&bin)
            .map_err(|e| ConfigError(format!("openclaw_bin {}: {e}", bin.display())))?;
    }
    check_node_bin(openclaw_bin.is_some(), node_bin)?;
    #[cfg(target_os = "macos")]
    {
        use crate::runtime::openclaw::program;
        let path_env = std::env::var_os("PATH");
        // A bare name is looked up on `PATH` there, as a start does.
        let named = openclaw_bin.map(|_| bin.as_path());
        let started = program::resolve(named, node_bin, path_env.as_deref(), connector_dir)
            .map_err(|r| ConfigError(format!("OpenClaw: {}", r.words())))?;
        if let Some(s) = started {
            let mut env = env;
            for (k, v) in s.env {
                env.retain(|(n, _)| *n != k);
                env.push((k, v));
            }
            let mut control = crate::runtime::openclaw::CliControl::new(s.program, env);
            control.script = s.script;
            control.cwd = Some(connector_dir.to_path_buf());
            return Ok((control, s.real, s.warning));
        }
    }
    // On Windows (#1380) the file found by its full path: a bare `openclaw`
    // is never started as such (the system adds `.exe` and nothing else, so
    // npm's `openclaw.cmd` was never run). The `.cmd` is run through
    // `cmd.exe` by Rust's own batch handling, which quotes each argument
    // for it and refuses one it cannot quote safely.
    let (bin, resolved_bin) = if cfg!(windows) {
        let found = crate::runtime::program_to_start(&bin, std::env::var_os("PATH").as_deref());
        (found.clone().unwrap_or(bin), found)
    } else {
        let r = crate::runtime::resolve_program(&bin);
        (bin, r)
    };
    let mut control = crate::runtime::openclaw::CliControl::new(bin, env);
    // The CLI loads a `.env` from its cwd (`infra/dotenv`): run it in
    // the connector's own directory, not wherever B started us.
    control.cwd = Some(connector_dir.to_path_buf());
    Ok((control, resolved_bin, None))
}

/// [`openclaw_control`] on a blocking thread: on macOS its check reads
/// folders (the package walk), which must not hold up an async task.
///
/// # Errors
///
/// As [`openclaw_control`].
pub(crate) async fn openclaw_control_off_thread(
    openclaw_bin: Option<&PathBuf>,
    node_bin: Option<&Path>,
    env: Vec<(String, String)>,
    connector_dir: &Path,
) -> Result<OpenclawCli, ConfigError> {
    let (bin, node, dir) = (
        openclaw_bin.cloned(),
        node_bin.map(Path::to_path_buf),
        connector_dir.to_path_buf(),
    );
    tokio::task::spawn_blocking(move || openclaw_control(bin.as_ref(), node.as_deref(), env, &dir))
        .await
        .map_err(|e| ConfigError(format!("OpenClaw: the program check did not end: {e}")))?
}

/// What [`openclaw_control`] gives: the CLI, the program it resolves to,
/// and a grey finding of the trust check to warn about (#1351, macOS).
pub(crate) type OpenclawCli = (
    crate::runtime::openclaw::CliControl,
    Option<PathBuf>,
    Option<crate::runtime::program_trust::Finding>,
);

/// The warning a start logs for a grey finding of OpenClaw's check.
fn warn_openclaw(warning: Option<&crate::runtime::program_trust::Finding>) {
    #[cfg(unix)]
    if let Some(w) = warning {
        batonly_core::elog!(
            "batonly-connector: {}",
            crate::runtime::openclaw::program::grey_warning(w)
        );
    }
    #[cfg(not(unix))]
    let _ = warning;
}

/// `node_bin` (#1351) is read on macOS only, only beside `openclaw_bin`,
/// and only as an absolute path: anything else is refused, never ignored.
///
/// # Errors
///
/// Which of those it is.
pub(crate) fn check_node_bin(
    openclaw_bin: bool,
    node_bin: Option<&Path>,
) -> Result<(), ConfigError> {
    let Some(n) = node_bin else {
        return Ok(());
    };
    if !cfg!(target_os = "macos") {
        return Err(ConfigError(
            "OpenClaw: node_bin is read on macOS only; remove it from [runtime]".into(),
        ));
    }
    if !openclaw_bin {
        return Err(ConfigError(
            "OpenClaw: node_bin is set without openclaw_bin; set both, or neither".into(),
        ));
    }
    if !n.is_absolute() {
        return Err(ConfigError(format!(
            "OpenClaw: node_bin {} must be absolute",
            n.display()
        )));
    }
    Ok(())
}

/// The skills that load now for `agent` (#427): those B approved
/// ([`crate::shared_skills::approved`]) that its `connector.toml` entry
/// also lists, so each one is on the Agent Card and has a policy in every
/// grant issued from that list. Each withdrawn one (changed, removed) and
/// each approved one the config does not list is named on stderr.
///
/// # Errors
///
/// The approval or the skills can't be read.
pub fn load_shared_skills(
    connector_dir: &Path,
    agent: &AgentSpec,
) -> Result<Vec<crate::shared_skills::SharedSkill>, ConfigError> {
    let id = &agent.id;
    let a = crate::shared_skills::approved(connector_dir, id)
        .map_err(|e| ConfigError(format!("shared skills of {id}: {e}")))?;
    for w in &a.withdrawn {
        batonly_core::elog!("batonly-connector: warning: {w}");
    }
    let (listed, unlisted): (Vec<_>, Vec<_>) = a
        .skills
        .into_iter()
        .partition(|k| agent.skills.iter().any(|s| s.id == k.name));
    for k in unlisted {
        batonly_core::elog!(
            "batonly-connector: warning: skill {} is approved for {id} but not listed in connector.toml (skills = [{{ id = \"{}\" }}]); it is not loaded",
            k.name,
            k.name
        );
    }
    Ok(listed)
}

/// Every agent's shared skills that load now ([`load_shared_skills`]),
/// read once at start and given to both the runtime ([`build_runtime`])
/// and the cards ([`skill_runs_in`]). Empty for the fake runtime.
///
/// This is the unfiltered set. The connector's start uses
/// [`load_all_shared_skills_for_start`], which leaves out a skill a live
/// grant on a shared agent holds back.
///
/// # Errors
///
/// An approval or a skills directory can't be read.
pub fn load_all_shared_skills(
    cfg: &ConnectorConfig,
    connector_dir: &Path,
) -> Result<BTreeMap<String, Vec<crate::shared_skills::SharedSkill>>, ConfigError> {
    if let RuntimeConfig::Fake { .. } = cfg.runtime {
        return Ok(BTreeMap::new());
    }
    cfg.agents
        .iter()
        .map(|a| Ok((a.id.clone(), load_shared_skills(connector_dir, a)?)))
        .collect()
}

/// Every agent's shared skills that load at a start: [`load_all_shared_skills`],
/// with one skill per shared agent left out while any live grant on that
/// agent leaves it out (explicit `never`, or an unlisted skill whose default
/// is `never` or `ask`; [`crate::owner_skills::held_back::holds_back`]). An
/// explicit `ask` keeps the skill loaded and waiting. One workspace
/// (OpenClaw) or `SOUL.md` (Hermes) serves every friend of a shared agent,
/// so a skill an active friend's grant does not allow must not be loaded at
/// all; a per-requester agent's copies choose their own sets
/// ([`skills_for`]). With `[sharing] multiple_requesters` on a shared agent
/// the filter is not applied (out of scope; see connector.md).
///
/// # Errors
///
/// As [`load_all_shared_skills`].
pub fn load_all_shared_skills_for_start(
    cfg: &ConnectorConfig,
    connector_dir: &Path,
    live: &[(batonly_core::types::DeviceId, Grant)],
    now: batonly_core::types::Timestamp,
) -> Result<BTreeMap<String, Vec<crate::shared_skills::SharedSkill>>, ConfigError> {
    let mut all = load_all_shared_skills(cfg, connector_dir)?;
    for a in &cfg.agents {
        if cfg.isolation_of(&a.id) != Isolation::Shared || cfg.sharing.multiple_requesters {
            continue;
        }
        if let Some(skills) = all.get_mut(&a.id) {
            skills
                .retain(|s| !crate::owner_skills::held_back::holds_back(live, &a.id, &s.name, now));
        }
    }
    Ok(all)
}

/// Per agent, per skill: where it runs, for the Agent Card (#427,
/// agent-card.md): `chat` for a shared skill the runtime loads in Modes 1
/// and 2 ([`load_shared_skills`]; a Hermes home B runs is refused when
/// the config is read, #438), `mode3` for a skill of an
/// approved, unchanged Mode 3 template. `None` for the fake runtime, which
/// loads no skill: its cards list the configured skills as they are.
#[must_use]
pub fn skill_runs_in(
    cfg: &ConnectorConfig,
    connector_dir: &Path,
    loaded: &BTreeMap<String, Vec<crate::shared_skills::SharedSkill>>,
) -> Option<BTreeMap<String, BTreeMap<String, Vec<String>>>> {
    if let RuntimeConfig::Fake { .. } = cfg.runtime {
        return None;
    }
    let mut out = BTreeMap::new();
    for a in &cfg.agents {
        let mut skills: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for k in loaded.get(&a.id).cloned().unwrap_or_default() {
            skills.entry(k.name).or_default().push("chat".to_owned());
        }
        if let Ok((approval, _)) = crate::mode3::template::mode3_template_ok(connector_dir, &a.id) {
            for k in approval.skills {
                skills.entry(k.name).or_default().push("mode3".to_owned());
            }
        }
        out.insert(a.id.clone(), skills);
    }
    Some(out)
}

/// Per agent, the sandbox its card's Mode 3 entry names: the agents Mode 3
/// is ready for when the connector starts. Fails closed, agent by agent:
/// an agent is in the map only when the config can serve Mode 3
/// ([`ConnectorConfig::mode3_runtime`]: Hermes or OpenClaw with `[mode2]`),
/// the agent has a `[agents.mode3.sandbox]`, and its Mode 3 template is
/// one for that runtime that B enabled and that is unchanged now (mode3.md
/// § 7.1). An OpenClaw connector serves only its one shared agent
/// (`agents[0]`), so only that agent can be in the map. Anything else
/// leaves the agent out, with a line in the log when B configured a
/// sandbox for it. Admission checks the template again for every task.
#[must_use]
pub fn mode3_sandboxes(
    cfg: &ConnectorConfig,
    connector_dir: &Path,
) -> BTreeMap<String, batonly_core::mode3::CardSandbox> {
    mode3_sandboxes_logged(cfg, connector_dir, true)
}

/// Mode 3 is set up but `batonly-ssh` is not beside `program`, the program
/// the connector runs, so the connector leaves Mode 3 off
/// ([`mode3_programs`]): the case of the `batonly` inside the desktop app,
/// which carries no wrapper (G5). `None`: the program is not known, nothing
/// is said. Silent; false off Unix.
#[must_use]
pub fn mode3_wrapper_missing(
    cfg: &ConnectorConfig,
    connector_dir: &Path,
    program: Option<&Path>,
) -> bool {
    #[cfg(unix)]
    {
        let beside = program
            .and_then(|p| p.canonicalize().ok())
            .and_then(|p| p.parent().map(|d| d.join("batonly-ssh")));
        mode3_enabled(cfg, connector_dir) && beside.is_some_and(|w| !w.is_file())
    }
    #[cfg(not(unix))]
    {
        let _ = (cfg, connector_dir, program);
        false
    }
}

/// Whether any agent is set up for Mode 3 ([`mode3_sandboxes`], silently).
#[must_use]
pub fn mode3_enabled(cfg: &ConnectorConfig, connector_dir: &Path) -> bool {
    !mode3_sandboxes_logged(cfg, connector_dir, false).is_empty()
}

/// [`mode3_sandboxes`], saying why an agent is left out only with `log`.
fn mode3_sandboxes_logged(
    cfg: &ConnectorConfig,
    connector_dir: &Path,
    log: bool,
) -> BTreeMap<String, batonly_core::mode3::CardSandbox> {
    let mut out = BTreeMap::new();
    for a in &cfg.agents {
        let Some(m) = &a.mode3 else { continue };
        let off = |why: &str| {
            if log {
                batonly_core::elog!("batonly-connector: Mode 3 is off for agent {}: {why}", a.id);
            }
        };
        let Some(runtime) = cfg.mode3_runtime() else {
            off(
                "it needs the Hermes or OpenClaw runtime with [mode2] (not on Windows; OpenClaw only without allow_unreviewed_runtime_version)",
            );
            continue;
        };
        if runtime == crate::mode3::Mode3Runtime::OpenClaw
            && cfg.agents.first().is_none_or(|first| first.id != a.id)
        {
            off("an OpenClaw connector serves Mode 3 only for its shared agent (the first one)");
            continue;
        }
        if let Err(e) = m.sandbox.validate() {
            off(&format!("[agents.mode3.sandbox]: {e}"));
            continue;
        }
        match crate::mode3::template::mode3_template_ok(connector_dir, &a.id) {
            Ok((approval, _)) if approval.runtime == runtime => {
                out.insert(a.id.clone(), m.sandbox.clone());
            }
            Ok(_) => off("its Mode 3 template is for another runtime than this connector's"),
            Err(e) => off(&e.to_string()),
        }
    }
    out
}

/// OpenClaw's config file and the CLI's environment. Neither is ever
/// guessed: the config path comes from `connector.toml` or
/// `$OPENCLAW_CONFIG_PATH`, and both it and the state directory are passed
/// to every CLI run, so the CLI and the adapter read the same files. The
/// port of `gateway_url` is passed as `OPENCLAW_GATEWAY_PORT`, so the CLI's
/// gateway calls reach the gateway the adapter talks to, also for a
/// profile's gateway (`openclaw --profile`/`--dev` sets that variable for
/// its own process only, #394).
pub(crate) fn openclaw_paths(
    config_path: Option<&PathBuf>,
    state_dir: Option<&PathBuf>,
    gateway_url: &str,
) -> Result<(PathBuf, Vec<(String, String)>), ConfigError> {
    let config_path = config_path
        .cloned()
        .or_else(|| std::env::var_os("OPENCLAW_CONFIG_PATH").map(PathBuf::from))
        .ok_or_else(|| {
            ConfigError(
                "OpenClaw: connector.toml does not say which OpenClaw to share: set [runtime] config_path to the openclaw.json of the gateway to share (or set $OPENCLAW_CONFIG_PATH); `batonly connector init` finds it when it writes a new file, and `batonly connector doctor` checks the setup"
                    .into(),
            )
        })?;
    if !config_path.is_absolute() {
        return Err(ConfigError(format!(
            "OpenClaw: config_path {} must be absolute",
            config_path.display()
        )));
    }
    if !config_path.exists() {
        return Err(ConfigError(format!(
            "OpenClaw: config_path {} does not exist; set up OpenClaw (`openclaw onboard`), or point [runtime] config_path at the openclaw.json of the gateway to share; `batonly connector doctor` checks the setup",
            config_path.display()
        )));
    }
    let mut env = vec![(
        "OPENCLAW_CONFIG_PATH".to_owned(),
        config_path.to_string_lossy().into_owned(),
    )];
    let state_dir = state_dir
        .cloned()
        .or_else(|| std::env::var_os("OPENCLAW_STATE_DIR").map(PathBuf::from));
    if let Some(s) = state_dir {
        if !s.is_absolute() {
            return Err(ConfigError(format!(
                "OpenClaw: state_dir {} must be absolute",
                s.display()
            )));
        }
        env.push((
            "OPENCLAW_STATE_DIR".to_owned(),
            s.to_string_lossy().into_owned(),
        ));
    }
    if let Some(port) = gateway_url
        .parse::<::http::Uri>()
        .ok()
        .and_then(|u| u.port_u16())
    {
        env.push(("OPENCLAW_GATEWAY_PORT".to_owned(), port.to_string()));
    }
    Ok((config_path, env))
}

/// Run blocking `f` (child processes) without stalling the async runtime
/// when called from one.
#[cfg(any(unix, windows))]
fn off_runtime<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(f)
        }
        _ => f(),
    }
}

/// Supervisor timings for a managed Hermes gateway (tests shorten them).
#[derive(Debug, Clone, Default)]
pub struct SupervisorTimings {
    /// `None`: the defaults.
    #[cfg(any(unix, windows))]
    pub config: Option<crate::runtime::hermes::supervisor::SupervisorConfig>,
}

/// Everything the Hermes runtime is built from.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)] // independent settings from connector.toml
pub struct HermesSetup<'a> {
    /// The shared agent.
    pub agent: &'a str,
    /// `<data dir>/connector`.
    pub connector_dir: &'a Path,
    /// The `hermes` executable.
    pub hermes_bin: Option<&'a Path>,
    /// The A2A port.
    pub port: u16,
    /// [`FilesConfig::mode1_file_turns`].
    pub mode1_file_turns: bool,
    /// `manage_gateway` from the config: must be `true` (a gateway B runs
    /// is refused, [`HERMES_SELF_RUN_CODE`]).
    pub manage_gateway: bool,
    /// The model (required in Mode 1): its name goes into the home; its
    /// endpoint and key stay with the Mode 1 proxy ([`Self::mode1`]).
    pub model: Option<&'a HermesModel>,
    /// Mode 1: the pass-through proxy the shared agent's model calls go
    /// through, with the profile token as its key (B's key stays with the
    /// proxy, [`crate::mode2::bind_mode1`]). Required in Mode 1.
    pub mode1: Option<&'a crate::mode2::ProxyEndpoint>,
    /// Mode 2: the shared agent's model is this proxy endpoint (with the
    /// profile token as its key) and the readiness probe carries its probe
    /// secret. `model` must be `None`.
    pub mode2: Option<&'a crate::mode2::ProxyEndpoint>,
    /// Supervisor timings.
    pub supervisor: SupervisorTimings,
    /// Serve a Hermes other than the reviewed commit, with a warning
    /// (`[runtime] allow_unreviewed_runtime_version`).
    pub allow_unreviewed_version: bool,
    /// Start the gateway although the Hermes install has a `.env`, with a
    /// warning (`[runtime] allow_hermes_install_env`, HM-03).
    pub allow_install_env: bool,
    /// `[runtime] neutral_path` (#395).
    pub neutral_path: crate::neutral_path::NeutralSetting,
    /// The shared skills that load now ([`load_all_shared_skills`]):
    /// written into the home's `SOUL.md` (#427).
    pub shared_skills: &'a [crate::shared_skills::SharedSkill],
    /// The agent's lookups (C62): how the lookup tool is started when they
    /// are on ([`ConnectorConfig::lookup_launch`]); `None`: off.
    pub lookup: Option<crate::lookup::give::Launch>,
}

/// What [`HermesSetup::check_release`] resolved.
#[cfg(any(unix, windows))]
#[derive(Debug, Clone)]
pub struct ReleaseCheck {
    /// The `hermes` executable, resolved once: the check and every spawn use
    /// this path.
    pub bin: PathBuf,
    /// The Hermes release.
    pub version: String,
    /// Hermes's install directory.
    pub install_dir: PathBuf,
}

impl HermesSetup<'_> {
    /// Only the reviewed Hermes (the opt-in serves another commit, with a
    /// warning), checked before anything is written and again before every
    /// gateway start: one resolved path for the check and the spawn. Also
    /// HM-03: nor one whose install has a `.env` of its own (B may opt in).
    /// The shared agent's build and the copies' build (12c 6a2 B5h) both
    /// use this one copy.
    ///
    /// # Errors
    ///
    /// No `hermes` executable, a release that is not reviewed, or an
    /// install with a `.env`.
    #[cfg(any(unix, windows))]
    pub fn check_release(&self) -> Result<ReleaseCheck, ConfigError> {
        let agent = self.agent;
        let err = |e: &dyn std::fmt::Display| ConfigError(format!("Hermes ({agent}): {e}"));
        let bin = crate::runtime::hermes::supervisor::hermes_program(self.hermes_bin)
            .map_err(|e| err(&e))?;
        // Which program this start uses, for the app's line about it (the
        // app's `PATH` may not be this process's, #1342).
        crate::daemon::detect::remember_started_program(self.connector_dir, &bin);
        let (version, install_dir) = off_runtime(|| {
            crate::runtime::hermes::version::check_installed(
                &bin,
                self.connector_dir,
                self.allow_unreviewed_version,
            )
        })
        .map_err(|e| err(&format!("{}{e}", crate::runtime::LOCKDOWN_PREFIX)))?;
        crate::runtime::hermes::supervisor::check_install_dotenv(
            &bin,
            Some(&install_dir),
            self.allow_install_env,
        )
        .map_err(|e| err(&format!("{}{e}", crate::runtime::LOCKDOWN_PREFIX)))?;
        Ok(ReleaseCheck {
            bin,
            version,
            install_dir,
        })
    }

    /// Write (or open) the home, start the gateway when managing it, and
    /// build the adapter with tokens for `peers` (the requesters holding a
    /// live grant). Tokens already in the home's `.env` are kept, so they
    /// survive connector restarts.
    ///
    /// # Errors
    ///
    /// A bad setting, a home that is not the connector's or fails the
    /// lockdown, or a missing `hermes` executable.
    #[allow(clippy::too_many_lines)] // one setup sequence
    pub fn build(
        &self,
        peers: &[DeviceId],
        clock: Arc<dyn Clock>,
    ) -> Result<crate::runtime::hermes::managed::ManagedHermes, ConfigError> {
        use crate::runtime::hermes::managed::ManagedHermes;
        use crate::runtime::hermes::profile::{
            CONNECTOR_PEER_NAME, GatewayEnv, HERMES_MAX_TURNS_CAP, HermesHome, ModelEndpoint,
            PeerToken, SharedProfile,
        };
        use crate::runtime::hermes::{HermesAdapter, HermesConfig};
        let agent = self.agent;
        let err = |e: &dyn std::fmt::Display| ConfigError(format!("Hermes ({agent}): {e}"));
        let old: BTreeMap<String, PeerToken> = HermesHome::tokens_at(self.connector_dir, agent)
            .into_iter()
            .map(|t| (t.name.clone(), t))
            .collect();
        let connector = old
            .get(CONNECTOR_PEER_NAME)
            .cloned()
            .unwrap_or_else(|| PeerToken::mint(CONNECTOR_PEER_NAME));
        let skills = self.shared_skills;
        let mut peer_tokens = BTreeMap::new();
        for p in peers {
            let name = PeerToken::name_for(p);
            let t = old
                .get(&name)
                .cloned()
                .unwrap_or_else(|| PeerToken::mint(name));
            peer_tokens.insert(p.clone(), t);
        }
        let env = GatewayEnv {
            port: self.port,
            connector,
            peers: peer_tokens.values().cloned().collect(),
            max_turns: HERMES_MAX_TURNS_CAP,
            reply_timeout_s: 21_600,
            drain_timeout_s: 30,
        };
        if !self.manage_gateway {
            return Err(ConfigError(hermes_self_run_text(
                &HermesHome::root_for(self.connector_dir, agent).unwrap_or_default(),
            )));
        }
        if self.mode2.is_some() && self.model.is_some() {
            return Err(err(&"Mode 2 needs no [runtime.model]"));
        }
        #[cfg(any(unix, windows))]
        let ReleaseCheck {
            bin,
            version,
            install_dir: _,
        } = self.check_release()?;
        // No gateway runs on other platforms: refused below.
        #[cfg(not(any(unix, windows)))]
        let version = String::new();
        let model = if let Some(e) = self.mode2 {
            // Mode 2: the loopback proxy, keyed with the profile token.
            crate::mode2::hermes_model_endpoint(e)
        } else {
            let m = self.model.ok_or_else(|| {
                err(&"set [runtime.model] (provider, model) for the shared agent")
            })?;
            let e = self.mode1.ok_or_else(|| {
                err(&"Mode 1 needs the connector's model proxy (your key stays with it).")
            })?;
            // Mode 1: the pass-through proxy, keyed with the profile token;
            // B's endpoint and key are the proxy's, never in the home.
            ModelEndpoint {
                model: m.model.clone(),
                ..crate::mode2::hermes_model_endpoint(e)
            }
        };
        let profile = SharedProfile {
            name: agent.to_owned(),
            model,
            extra_toolsets: Vec::new(),
            lookup: self.lookup.clone(),
        };
        let home = HermesHome::write(self.connector_dir, &profile, &env).map_err(|e| err(&e))?;
        // The neutral path (#395): the gateway is told the home under an
        // alias that shows no login name. A swapped or foreign alias stops
        // the start; no place to make one only warns (`auto`).
        let home = match neutral_alias(&self.neutral_path, self.connector_dir)? {
            Some(alias) => home.with_neutral(alias).map_err(|e| err(&e))?,
            None => home,
        };
        home.write_shared_skills(skills).map_err(|e| err(&e))?;
        // Sessions that continue across a change of the A2A hint (#424)
        // rebuild their system prompt, before the gateway starts.
        #[cfg(any(unix, windows))]
        if let Err(e) = off_runtime(|| home.refresh_prompts_if_requested(&bin)) {
            // A changed set of shared skills (#427): a continuing session
            // would keep a withdrawn skill's text, so it does not serve.
            if home.prompt_refresh_for_skills() {
                return Err(err(&format!(
                    "the shared skills changed, and Hermes could not rebuild the system prompt of continuing sessions ({e}); not serving until it can (tried again at the next start)"
                )));
            }
            batonly_core::elog!(
                "batonly-connector: warning: could not ask Hermes to rebuild the system prompt of continuing sessions ({e}); sessions from before this upgrade keep their earlier prompt, without the skill disclosure rule, until it succeeds (tried again at the next start)"
            );
        }
        let env = GatewayEnv {
            port: home.gateway_facts().map_err(|e| err(&e))?.port,
            ..env
        };
        hermes_gateway_warnings(&home);
        // R7: Hermes shows the model paths inside this home (HOME, cwd,
        // scratch and profile directories; see `gateway_command`).
        if home.neutral_alias().is_none() {
            crate::runtime::warn_prompt_path(
                "the shared agent's Hermes home",
                home.root(),
                crate::runtime::DATA_DIR_REMEDY,
            );
        }
        let mut hc = HermesConfig::from_home(&home).map_err(|e| err(&e))?;
        hc.version = version;
        hc.peers = peer_tokens.into_iter().collect();
        hc.mode1_file_turns = self.mode1_file_turns;
        if let Some(e) = self.mode1 {
            // The Mode 1 proxy knows its probe by the secret, and lets it
            // reach B's model at a bounded rate (#284).
            hc.probe_text = e.hermes_probe_text();
        }
        if let Some(e) = self.mode2 {
            // The proxy answers this probe itself: no task, no key, no cost.
            hc.probe_text = e.hermes_probe_text();
            hc.mode2 = true;
        }
        let adapter = HermesAdapter::new(hc, clock).map_err(|e| err(&e))?;
        #[cfg(any(unix, windows))]
        let supervisor = {
            use crate::runtime::hermes::supervisor::GatewaySupervisor;
            // Hermes's managed scope (`/etc/hermes`, `hermes_cli/managed_scope.py`)
            // needs no warning: the gateway's environment names a path that
            // is never a directory instead (`MANAGED_DIR_VAR`, HM-03), so
            // Hermes applies no managed scope to it.
            Some(GatewaySupervisor::start_checked(
                home.clone(),
                bin,
                self.supervisor.config.clone().unwrap_or_default(),
                Some(crate::runtime::hermes::supervisor::VersionGate {
                    scratch: self.connector_dir.to_path_buf(),
                    allow: self.allow_unreviewed_version,
                    allow_install_env: self.allow_install_env,
                }),
            ))
        };
        #[cfg(not(any(unix, windows)))]
        return Err(err(
            &"running the Hermes gateway is supported on macOS, Linux and Windows only",
        ));
        #[cfg(any(unix, windows))]
        Ok(ManagedHermes::new(adapter, home, env, supervisor))
    }
}

/// A key file's path as `[runtime.model] api_key_file` and `[starter]
/// api_key_file` take it: absolute, of a sensible length, no control
/// characters, and on Windows not a network (UNC) or device path (CN-15: the
/// key would be read over the network, from a folder whose list nobody
/// checks). The error never echoes it.
pub(crate) fn valid_key_file_path(f: &Path) -> bool {
    valid_key_file_text(&f.to_string_lossy(), f.is_absolute(), cfg!(windows))
}

/// [`valid_key_file_path`] with its inputs given (a test gives Windows
/// paths on any system).
fn valid_key_file_text(text: &str, absolute: bool, windows: bool) -> bool {
    // A verbatim local path (`\\?\C:\...`, what `canonicalize` answers on
    // Windows) is a local path: the prefix is taken off before the test. The
    // verbatim forms of a network share (`\\?\UNC\...`) and a device
    // (`\\.\...`) are not local.
    let mut t = text;
    if windows && let Some(rest) = text.strip_prefix(r"\\?\") {
        // Only a drive path counts (`C:\`): `UNC\...` is a share, and anything
        // else (`GLOBALROOT`, `Volume{...}`) is a device.
        let b = rest.as_bytes();
        if !(b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\') {
            return false;
        }
        t = rest;
    }
    // Windows reads `/` as `\` in a path's prefix, so `\/host\share` and
    // `/\host\share` are network paths too: two separators of either kind.
    let network = windows
        && t.chars()
            .take(2)
            .filter(|c| matches!(c, '\\' | '/'))
            .count()
            == 2;
    absolute && !network && text.len() <= 4096 && !text.chars().any(char::is_control)
}

/// Mode 1's `[runtime.model]`, for Hermes's shared agent (#438) and for
/// OpenClaw's per-requester copies (12c 6a2 B2): `openrouter` with
/// `api_key_file` or `api_key_env` (an optional `base_url` mirror) and a plain model name (no
/// `@` preset, no `:` variant), or `custom` with a `base_url` that is not
/// OpenRouter's (with or without a key); nothing else. `whose` names the
/// model in the refusal text (the shared agent's, or each copy's).
fn check_hermes_model(m: &HermesModel, whose: &str) -> Result<(), ConfigError> {
    let bad = |why: &str| Err(ConfigError(format!("[runtime.model]: {why}")));
    if m.friends && m.provider != "openrouter" {
        return bad(
            "friends = true needs provider = \"openrouter\": friends' cards go only through OpenRouter's endpoints that keep nothing",
        );
    }
    if m.friends && !batonly_proxy::friends::FRIENDS_MODELS.contains(&m.model.as_str()) {
        return bad(&format!(
            "with friends = true the model is one of Batonly's, {:?}: the owner does not choose it",
            batonly_proxy::friends::FRIENDS_MODELS
        ));
    }
    match m.provider.as_str() {
        _ if m
            .api_key_file
            .as_ref()
            .is_some_and(|f| !valid_key_file_path(f)) =>
        {
            bad("api_key_file must be an absolute path to a file (not the key itself)")
        }
        "openrouter" if m.api_key_env.is_none() && m.api_key_file.is_none() => bad(
            "provider openrouter needs api_key_file (the file holding your OpenRouter key) or api_key_env (the variable holding it).",
        ),
        // A preset (`@preset/…`) can carry tools, plugins and routing of its
        // own, and a `:` variant (`:online`) turns on web search: the shared
        // agent's model is a plain slug (HM-01). The proxy refuses both too.
        "openrouter" if m.model.contains(['@', ':']) => bad(&format!(
            "model {:?}: an OpenRouter preset (`@`) or model variant (`:`, such as `:online`) is not allowed for {whose}; use a plain model name such as \"openai/gpt-4o-mini\"",
            m.model
        )),
        "openrouter" => Ok(()),
        "custom" => match &m.base_url {
            None => bad("provider custom needs base_url (an OpenAI-compatible endpoint)"),
            Some(u) if crate::runtime::hermes::profile::is_openrouter_host(u) => bad(
                "base_url is OpenRouter's: use provider = \"openrouter\" with api_key_file or api_key_env",
            ),
            Some(_) => Ok(()),
        },
        other => bad(&format!(
            "provider {other:?} is not supported: use \"openrouter\" (with api_key_file or api_key_env) or \"custom\" (with base_url)"
        )),
    }
}

/// The code of the refusal of a Hermes gateway the connector does not run
/// (`manage_gateway = false`, #438): `{code, params: {home}}`.
pub const HERMES_SELF_RUN_CODE: &str = "hermes_gateway_self_run";

/// The refusal's text for the CLI and logs.
#[must_use]
pub fn hermes_self_run_text(home: &Path) -> String {
    format!(
        "Batonly runs your Hermes agent's server ({}); remove manage_gateway = false from connector.toml ({HERMES_SELF_RUN_CODE})",
        home.display()
    )
}

/// The neutral alias for the connector's data directory (#395), per
/// `[runtime] neutral_path`. `None` when it is off, or when `auto` found no
/// place to make one (said on stderr: what the agent is told then shows the
/// real path).
///
/// # Errors
///
/// An alias that is swapped or not the connector's, or an explicit place that
/// does not work: the start stops.
pub(crate) fn neutral_alias(
    setting: &crate::neutral_path::NeutralSetting,
    connector_dir: &Path,
) -> Result<Option<crate::neutral_path::Alias>, ConfigError> {
    use crate::neutral_path::{Names, NeutralError, NeutralSetting, establish};
    match establish(setting, connector_dir, &Names::gather()) {
        Ok(alias) => Ok(alias),
        Err(NeutralError::Unavailable(why)) if *setting == NeutralSetting::Auto => {
            batonly_core::elog!(
                "batonly-connector: warning: no neutral path could be made ({why}), so the agent is told the real path of its home, which shows your login name; set [runtime] neutral_path to a folder the connector can make a link in, or \"off\" to silence this"
            );
            Ok(None)
        }
        Err(e) => Err(ConfigError(format!("neutral path: {e}"))),
    }
}

/// The start warning about where the Hermes gateway runs: the home inside
/// a git work tree.
fn hermes_gateway_warnings(home: &crate::runtime::hermes::profile::HermesHome) {
    let root = home.root();
    if let Some(repo) = crate::runtime::enclosing_git_root(root) {
        batonly_core::elog!(
            "batonly-connector: warning: the shared agent's Hermes home {} is inside the git repository {}. The gateway the connector runs keeps git inside the home; to rule it out, put the connector's data directory outside that repository (--data-dir or BATONLY_DATA_DIR)",
            root.display(),
            repo.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = r#"
relay = "ws://127.0.0.1:9/v1/ws"
[runtime]
kind = "fake"
reply = "hello"
[[agents]]
id = "research"
name = "Research assistant"
skills = [{ id = "summarise" }, { id = "send-email", name = "Send email" }]
"#;

    fn dev(n: u8) -> DeviceId {
        batonly_core::crypto::DeviceKey::from_seed(&[n; 32]).device_id()
    }

    /// 12q: `[starter]` is parsed and checked; the key is required (no
    /// implicit fallback to `[runtime.model]`'s) and only named, never held.
    #[test]
    fn starter_section_parses_and_needs_its_own_key() {
        assert!(ConnectorConfig::parse(EXAMPLE).unwrap().starter.is_none());
        let with =
            |body: &str| ConnectorConfig::parse(&format!("{EXAMPLE}\n[mode2]\n[starter]\n{body}"));
        let c = with("api_key_env = \"BATONLY_STARTER_OPENROUTER_KEY\"\n").unwrap();
        let s = c.starter.unwrap();
        assert_eq!(
            s.api_key_env.as_deref(),
            Some("BATONLY_STARTER_OPENROUTER_KEY")
        );
        assert_eq!(
            s.source(),
            Some(StarterKeySource::Env(
                "BATONLY_STARTER_OPENROUTER_KEY".into()
            ))
        );
        assert_eq!(s.daily_budget_usd.to_string(), "2.00");
        let c = with("api_key_env = \"K\"\ndaily_budget_usd = \"0\"\n").unwrap();
        assert_eq!(c.starter.unwrap().daily_budget_usd.picodollars(), 0);
        // No key, no section: no fallback.
        assert!(with("daily_budget_usd = \"2.00\"\n").is_err());
        assert!(with("").is_err());
        // Bad names and amounts, and unknown members.
        assert!(with("api_key_env = \"\"\n").is_err());
        assert!(with("api_key_env = \"sk-or-v1-abc def\"\n").is_err());
        assert!(with("api_key_env = \"1BAD\"\n").is_err());
        assert!(with("api_key_env = \"K\"\ndaily_budget_usd = \"-1\"\n").is_err());
        assert!(with("api_key_env = \"K\"\ndaily_budget_usd = \"1001\"\n").is_err());
        assert!(with("api_key_env = \"K\"\nkey = \"x\"\n").is_err());
        // 12Q-B-02: a key file (absolute path) is the preferred source and
        // wins when both are set; neither is refused; a bad value is
        // refused without being echoed.
        let abs = if cfg!(windows) {
            r"C:\keys\s"
        } else {
            "/keys/s"
        };
        let c = with(&format!("api_key_file = '{abs}'\n")).unwrap();
        let s = c.starter.unwrap();
        assert_eq!(s.source(), Some(StarterKeySource::File(PathBuf::from(abs))));
        assert!(s.api_key_env.is_none());
        let c = with(&format!("api_key_file = '{abs}'\napi_key_env = \"K\"\n")).unwrap();
        assert!(matches!(
            c.starter.unwrap().source(),
            Some(StarterKeySource::File(_))
        ));
        let pasted = "sk-or-v1-PASTEDKEYVALUE-DISTINCTIVE";
        for bad in [
            format!("api_key_file = \"{pasted}\"\n"),
            "api_key_file = \"relative/key\"\n".to_owned(),
            "api_key_file = \"\"\n".to_owned(),
            format!("api_key_env = \"{pasted}\"\n"),
            format!("api_key_file = '{abs}'\napi_key = \"{pasted}\"\n"),
            // Not even valid TOML: the parser's copy of the line is dropped.
            format!("api_key_file = {pasted}\n"),
            format!("api_key_env = {pasted}\n"),
        ] {
            let e = with(&bad).unwrap_err().to_string();
            assert!(!e.contains("PASTEDKEYVALUE"), "{e}");
        }
        // 826-01: the typed step never repeats a setting's text either: a
        // string where a table or a number is expected, an unknown setting
        // or table name, a malformed amount.
        for text in [
            format!("starter = \"{pasted}\"\n{EXAMPLE}"),
            format!("{pasted} = 1\n{EXAMPLE}"),
            format!("{EXAMPLE}\n[mode2]\nport = \"{pasted}\"\n"),
            format!("{EXAMPLE}\n[mode2]\n[starter]\n{pasted} = \"x\"\n"),
            format!("{EXAMPLE}\n[mode2]\n[starter.{pasted}]\nx = 1\n"),
            format!(
                "{EXAMPLE}\n[mode2]\n[starter]\napi_key_env = \"K\"\ndaily_budget_usd = \"{pasted}\"\n"
            ),
            format!(
                "{EXAMPLE}\n[mode2]\n[starter]\napi_key_env = \"K\"\ndaily_budget_usd = 5\n{pasted} = 1\n"
            ),
        ] {
            let e = ConnectorConfig::parse(&text).unwrap_err().to_string();
            assert!(!e.contains("PASTEDKEYVALUE"), "{e}");
            let e = ConnectorConfig::parse_unchecked(&text);
            if let Err(e) = e {
                assert!(!e.to_string().contains("PASTEDKEYVALUE"), "{e}");
            }
        }
        // 12Q-A-09: [starter] runs on the Mode 2 proxy and needs OpenRouter.
        let bare = |m2: &str| {
            ConnectorConfig::parse(&format!(
                "{EXAMPLE}\n{m2}\n[starter]\napi_key_env = \"K\"\n"
            ))
        };
        let e = bare("").unwrap_err().to_string();
        assert!(e.contains("[starter] needs [mode2]"), "{e}");
        assert!(bare("[mode2]").is_ok());
        assert!(bare("[mode2]\nopenrouter_base_url = \"https://openrouter.ai/api/v1\"").is_ok());
        assert!(bare("[mode2]\nopenrouter_base_url = \"http://127.0.0.1:9\"").is_ok());
        assert!(bare("[mode2]\nopenrouter_base_url = \"http://[::1]:9/v1\"").is_ok());
        assert!(bare("[mode2]\nopenrouter_base_url = \"http://localhost:9\"").is_ok());
        // A user-info part before the host is not the host.
        assert!(
            bare("[mode2]\nopenrouter_base_url = \"http://127.0.0.1@example.com/v1\"").is_err()
        );
        assert!(
            bare("[mode2]\nopenrouter_base_url = \"http://127.0.0.1.example.com/v1\"").is_err()
        );
        assert!(bare("[mode2]\nopenrouter_base_url = \"https://127.0.0.1:9\"").is_err());
        let e = bare("[mode2]\nopenrouter_base_url = \"https://example.com/v1\"")
            .unwrap_err()
            .to_string();
        assert!(e.contains("needs OpenRouter"), "{e}");
    }

    /// B-01 (#393): leaving per-requester copies writes B's openclaw.json,
    /// so it takes the config backups first, like every other write: with a
    /// backup store that can't be opened it refuses before writing, and the
    /// file is unchanged.
    #[tokio::test]
    async fn leaving_copies_refuses_to_write_without_backups() {
        let t = tempfile::tempdir().unwrap();
        let oc = t.path().join("openclaw.json");
        std::fs::write(&oc, "{}\n").unwrap();
        let cfg = ConnectorConfig::parse(&format!(
            "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:1\"\nconfig_path = {:?}\nopenclaw_bin = {:?}\n[[agents]]\nid = \"research\"\n",
            oc,
            t.path().join("no-openclaw"),
        ))
        .unwrap();
        let cdir = crate::daemon::connector_dir(&t.path().join("data"));
        std::fs::create_dir_all(&cdir).unwrap();
        // The store's folder is a file: the store can't be opened.
        std::fs::write(cdir.join("config-backups"), b"not a folder").unwrap();
        // A file at openclaw_bin: on macOS a named program that is gone is
        // refused before anything else (#1351).
        std::fs::write(t.path().join("no-openclaw"), "").unwrap();
        let known = BTreeSet::from(["rh-req-0123456789ab".to_owned()]);
        let e = leave_openclaw_copies(&cfg, &cdir, known).await.unwrap_err();
        assert!(e.0.contains("OpenClaw config backups"), "{e:?}");
        assert_eq!(std::fs::read_to_string(&oc).unwrap(), "{}\n");
    }

    /// #1351: `node_bin` is read on macOS only, beside `openclaw_bin`, and
    /// absolute; anything else is refused, never ignored.
    #[test]
    fn node_bin_is_refused_where_it_would_be_ignored() {
        assert!(check_node_bin(false, None).is_ok());
        assert!(check_node_bin(true, None).is_ok());
        let abs = Path::new("/opt/homebrew/bin/node");
        let r = check_node_bin(true, Some(abs));
        if cfg!(target_os = "macos") {
            assert!(r.is_ok(), "{r:?}");
            assert!(
                check_node_bin(false, Some(abs))
                    .unwrap_err()
                    .0
                    .contains("without openclaw_bin")
            );
            assert!(
                check_node_bin(true, Some(Path::new("node")))
                    .unwrap_err()
                    .0
                    .contains("absolute")
            );
        } else {
            assert!(r.unwrap_err().0.contains("macOS only"));
        }
        // It parses, and the setting's name is the one the docs give.
        let cfg = ConnectorConfig::parse(
            "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:1\"\nconfig_path = \"/x/openclaw.json\"\nopenclaw_bin = \"/b/openclaw\"\nnode_bin = \"/b/node\"\n[[agents]]\nid = \"research\"\n",
        )
        .unwrap();
        assert!(matches!(
            cfg.runtime,
            RuntimeConfig::Openclaw { node_bin: Some(ref n), .. } if n == Path::new("/b/node")
        ));
    }

    /// An agent ID that Windows reads as a device (`con`, `nul`, `com1`)
    /// can't name the agent's folders there: refused at the config check,
    /// on every system, so a setup moved to Windows does not break.
    #[test]
    fn an_agent_id_that_names_a_windows_device_is_refused() {
        for bad in ["con", "nul", "com1"] {
            let text = EXAMPLE.replace("id = \"research\"\n", &format!("id = \"{bad}\"\n"));
            assert_ne!(text, EXAMPLE);
            let e = ConnectorConfig::parse(&text).unwrap_err().0;
            assert!(
                e.contains("a name Windows keeps for a device"),
                "{bad}: {e}"
            );
        }
    }

    /// #425 (12c PR 6a): `isolation` per agent, `shared` unless set; the
    /// opt-in is refused with `[sharing] multiple_requesters`, for an agent
    /// not configured, with bad `[instances]`, and on Windows (#668).
    #[test]
    fn lookups_are_off_unless_an_agent_turns_them_on() {
        let c = ConnectorConfig::parse(EXAMPLE).unwrap();
        assert!(!c.lookups_on("research"));
        assert_eq!(
            c.lookup_launch("research", Path::new("/d/connector")),
            Ok(None)
        );
        let on = EXAMPLE.replace("id = \"research\"\n", "id = \"research\"\nlookups = true\n");
        let c = ConnectorConfig::parse(&on).unwrap();
        assert!(c.lookups_on("research"));
        assert!(!c.lookups_on("other"));
        // Held until C74 (LOOKUPS_ON_HELD_FOR_C74): a `lookups = true`
        // written by hand gives no agent the tool. C74 flips these to
        // given, `Some(launch)` and the Hermes tool.
        const { assert!(super::super::lookups_ops::LOOKUPS_ON_HELD_FOR_C74) };
        assert!(!c.lookups_given("research"));
        assert_eq!(
            c.lookup_launch("research", Path::new("/d/connector")),
            Ok(None)
        );
        let hermes = ConnectorConfig::parse(
            "relay = \"ws://127.0.0.1:9/v1/ws\"\n[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"custom\"\nmodel = \"m\"\nbase_url = \"https://models.example/v1\"\n[[agents]]\nid = \"research\"\nlookups = true\n",
        )
        .unwrap();
        assert!(hermes.lookups_on("research"));
        assert_eq!(
            super::super::hermes_lookup_tools(&hermes),
            Vec::<String>::new()
        );
        let off = EXAMPLE.replace(
            "id = \"research\"\n",
            "id = \"research\"\nlookups = false\n",
        );
        assert!(!ConnectorConfig::parse(&off).unwrap().lookups_on("research"));
        let bad = EXAMPLE.replace(
            "id = \"research\"\n",
            "id = \"research\"\nlookups = \"yes\"\n",
        );
        let e = ConnectorConfig::parse(&bad).unwrap_err().0;
        assert!(e.contains("lookups must be true or false"), "{e}");
        let mut c = ConnectorConfig::parse(EXAMPLE).unwrap();
        c.lookups.insert("other".into());
        let e = c.check_isolation().unwrap_err().0;
        assert!(e.contains("lookups is set for agent other"), "{e}");
    }

    #[test]
    fn isolation_is_opt_in_per_agent() {
        let c = ConnectorConfig::parse(EXAMPLE).unwrap();
        assert_eq!(c.isolation_of("research"), Isolation::Shared);
        assert_eq!(c.per_requester_agents(), Vec::<String>::new());
        assert_eq!(c.instances, crate::instances::InstanceSettings::default());
        let per = EXAMPLE.replace(
            "id = \"research\"\n",
            "id = \"research\"\nisolation = \"per_requester\"\n",
        );
        // One payer per connector (6a2): the opt-in needs `[mode2]` or a
        // Mode 1 model, or it is refused at the config check.
        if !cfg!(windows) {
            let e = ConnectorConfig::parse(&per).unwrap_err().0;
            assert!(e.contains("mode_not_served"), "{e}");
            // A Hermes agent with a Mode 1 model has its payer.
            let hermes = per.replace(
                "kind = \"fake\"\nreply = \"hello\"",
                "kind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\nbase_url = \"https://models.example/v1\"\napi_key_env = \"OPENROUTER_API_KEY\"",
            );
            if cfg!(unix) {
                ConnectorConfig::parse(&hermes).unwrap();
            }
            // Both payers at once is 6b: refused.
            if cfg!(unix) {
                let e = ConnectorConfig::parse(&format!("{hermes}\n[mode2]\n"))
                    .unwrap_err()
                    .0;
                // (Refused already: [mode2] with Hermes takes no model.)
                assert!(e.contains("remove [runtime.model]"), "{e}");
            }
            // Shared agents need neither.
            ConnectorConfig::parse(EXAMPLE).unwrap();
        }
        let per = format!("{per}\n[mode2]\n");
        let parsed = ConnectorConfig::parse(&per);
        if cfg!(windows) {
            let e = parsed.unwrap_err().0;
            assert!(e.starts_with(PER_REQUESTER_WINDOWS_STOP), "{e}");
            return;
        }
        let c = parsed.unwrap();
        assert_eq!(c.isolation_of("research"), Isolation::PerRequester);
        assert_eq!(c.per_requester_agents(), ["research"]);
        // Written out as `shared` it is the default.
        let shared = EXAMPLE.replace(
            "id = \"research\"\n",
            "id = \"research\"\nisolation = \"shared\"\n",
        );
        assert_eq!(
            ConnectorConfig::parse(&shared)
                .unwrap()
                .isolation_of("research"),
            Isolation::Shared
        );
        let e = ConnectorConfig::parse(&format!("{per}\n[sharing]\nmultiple_requesters = true\n"))
            .unwrap_err()
            .0;
        assert!(e.contains("do not go together"), "{e}");
        let e = ConnectorConfig::parse(&EXAMPLE.replace(
            "id = \"research\"\n",
            "id = \"research\"\nisolation = \"copies\"\n",
        ))
        .unwrap_err()
        .0;
        assert!(e.contains("shared\" or \"per_requester"), "{e}");
        let c = ConnectorConfig::parse(&format!(
            "{per}\n[instances]\nretain_after_expiry_days = 7\n"
        ))
        .unwrap();
        assert_eq!(c.instances.retain_after_expiry_days, 7);
        assert!(
            ConnectorConfig::parse(&format!(
                "{per}\n[instances]\nretain_after_expiry_days = 400\n"
            ))
            .is_err()
        );
        assert!(ConnectorConfig::parse(&format!("{per}\n[instances]\nmax_people = 3\n")).is_err());
        // The fake runtime serves no copies from `connector run` (OpenClaw
        // and Hermes do since the lift, B5j): refused at start.
        assert!(
            super::super::check_copies_served(&c)
                .unwrap_err()
                .contains("per_requester_not_served")
        );
        super::super::check_copies_served(&ConnectorConfig::parse(EXAMPLE).unwrap()).unwrap();
    }

    /// 12c 6a2 B2: `[runtime.model]` for OpenClaw is B's Mode 1 payer for
    /// the copies, and only for them: it needs an agent with
    /// `isolation = "per_requester"`, and no `[mode2]` (one payer per
    /// connector until 6b); a shared OpenClaw agent takes none. The same
    /// model checks as Hermes's apply. With it, a `per_requester` agent has
    /// its payer (the config check of 6a2 no longer asks for `[mode2]`).
    #[test]
    fn openclaw_mode1_model_is_for_copies_only() {
        let oc = |agent_iso: &str, runtime_extra: &str, tail: &str| {
            EXAMPLE
                .replace(
                    "kind = \"fake\"\nreply = \"hello\"",
                    &format!(
                        "kind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:18789\"\nconfig_path = \"/x/openclaw.json\"\n{runtime_extra}"
                    ),
                )
                .replace("id = \"research\"\n", &format!("id = \"research\"\n{agent_iso}"))
                + tail
        };
        let model = "[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\nbase_url = \"https://models.example/v1\"\napi_key_env = \"OPENROUTER_API_KEY\"\n";
        let per = "isolation = \"per_requester\"\n";
        // A shared OpenClaw agent takes no model.
        let e = ConnectorConfig::parse(&oc("", model, "")).unwrap_err().0;
        assert_eq!(e, SHARED_OPENCLAW_MODEL_STOP);
        assert_eq!(
            stop_message(&e).map(|m| m.fix),
            Some(SHARED_OPENCLAW_MODEL_FIX)
        );
        // Nothing changes for a shared OpenClaw agent without one.
        ConnectorConfig::parse(&oc("", "", "")).unwrap();
        if cfg!(windows) {
            return;
        }
        // A copy with a model has its payer.
        let c = ConnectorConfig::parse(&oc(per, model, "")).unwrap();
        assert!(matches!(
            c.runtime,
            RuntimeConfig::Openclaw { model: Some(_), .. }
        ));
        // Both payers at once is 6b: refused.
        let e = ConnectorConfig::parse(&oc(per, model, "\n[mode2]\n"))
            .unwrap_err()
            .0;
        assert!(e.contains("remove [runtime.model]"), "{e}");
        // The model is checked as Hermes's is.
        let bad = "[runtime.model]\nprovider = \"custom\"\nmodel = \"m\"\n";
        assert!(ConnectorConfig::parse(&oc(per, bad, "")).is_err());
        // With neither payer: refused, naming both (B1A-06).
        let e = ConnectorConfig::parse(&oc(per, "", "")).unwrap_err().0;
        assert!(
            e.contains("mode_not_served") && e.contains("[runtime.model]"),
            "{e}"
        );
        // `[mode2]` alone is a payer (A pays).
        ConnectorConfig::parse(&oc(
            per,
            "",
            "\n[mode2]\nmodel = \"openai/gpt-4o-mini\"\nport = 18791\n",
        ))
        .unwrap();
    }

    /// RL-09: `blob_origins` is optional; an entry that is not an origin
    /// stops the config from loading, so a pin is never dropped silently.
    #[test]
    fn blob_origins_are_checked_when_the_config_loads() {
        assert_eq!(
            ConnectorConfig::parse(EXAMPLE).unwrap().blob_origins,
            Vec::<String>::new()
        );
        let ok = ConnectorConfig::parse(&format!(
            "blob_origins = [\"https://bucket.example\", \"https://b2.example:8443\"]\n{EXAMPLE}"
        ))
        .unwrap();
        assert_eq!(ok.blob_origins.len(), 2);
        for (bad, why) in [
            ("bucket.example", "blob_origins entry 1: scheme"),
            ("https://bucket.example/path", "blob_origins entry 1: path"),
            ("http://bucket.example", "blob_origins entry 1: scheme"),
            (
                "https://169.254.169.254",
                "blob_origins entry 1: non-public host",
            ),
        ] {
            let e = ConnectorConfig::parse(&format!("blob_origins = [\"{bad}\"]\n{EXAMPLE}"))
                .unwrap_err();
            assert_eq!(e.0, why, "{bad}");
        }
    }

    /// RL-09: a list whose only entries are empty or white space does not
    /// load (it was meant to pin); an empty list, or none, is unpinned.
    #[test]
    fn blob_origins_with_only_empty_entries_do_not_load() {
        for list in ["[\"\"]", "[\" \"]", "[\"\", \" \\n\", \",\"]"] {
            let e =
                ConnectorConfig::parse(&format!("blob_origins = {list}\n{EXAMPLE}")).unwrap_err();
            assert_eq!(e.0, "blob_origins entry 1: empty", "{list}");
        }
        let open = ConnectorConfig::parse(&format!("blob_origins = []\n{EXAMPLE}")).unwrap();
        assert_eq!(open.blob_origins, Vec::<String>::new());
    }

    /// RL-09: a padded entry (leading or trailing white space, a newline)
    /// loads in its normalised form, the one the blob URL policy pins.
    #[test]
    fn padded_blob_origins_load_normalised() {
        let c = ConnectorConfig::parse(&format!(
            "blob_origins = [\" https://bucket.example\", \"https://B2.example:443 \", \"https://c.example:8443\\n\"]\n{EXAMPLE}"
        ))
        .unwrap();
        assert_eq!(
            c.blob_origins,
            vec![
                "https://bucket.example".to_owned(),
                "https://b2.example".to_owned(),
                "https://c.example:8443".to_owned(),
            ]
        );
        let p = batonly_relay_client::blob::UrlPolicy::for_relay("wss://relay.example/v1/ws")
            .with_storage_origins(&c.blob_origins)
            .unwrap();
        assert_eq!(p.allowed_origins, c.blob_origins);
        assert!(p.check("https://elsewhere.example/k").is_err());
    }

    /// #427: per agent, the skills the runtime loads: approved shared
    /// skills (`chat`), and no map at all for the fake runtime.
    #[test]
    fn skill_runs_in_lists_the_skills_the_runtime_loads() {
        let t = tempfile::tempdir().unwrap();
        let d = crate::shared_skills::source_dir(t.path(), "research")
            .unwrap()
            .join("tone");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("SKILL.md"),
            "---\ndescription: Calm\n---\nAnswer calmly.\n",
        )
        .unwrap();
        let agent = "[[agents]]\nid = \"research\"\nskills = [{ id = \"tone\" }]\n";
        let oc = ConnectorConfig::parse(&format!(
            "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:1\"\n{agent}"
        ))
        .unwrap();
        // Not approved yet: nothing loads.
        assert_eq!(
            skill_runs_in(
                &oc,
                t.path(),
                &load_all_shared_skills(&oc, t.path()).unwrap()
            )
            .unwrap()["research"]
                .len(),
            0
        );
        let mut out = Vec::new();
        crate::shared_skills::cli_approve(
            t.path(),
            "research",
            true,
            &mut std::io::empty(),
            &mut out,
        )
        .unwrap();
        let m = skill_runs_in(
            &oc,
            t.path(),
            &load_all_shared_skills(&oc, t.path()).unwrap(),
        )
        .unwrap();
        assert_eq!(m["research"]["tone"], ["chat"]);
        // Approved but not listed in connector.toml: not loaded, so on no
        // card and in no runtime.
        let unlisted = ConnectorConfig::parse(
            "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:1\"\n[[agents]]\nid = \"research\"\nskills = [{ id = \"other\" }]\n",
        )
        .unwrap();
        let loaded = load_all_shared_skills(&unlisted, t.path()).unwrap();
        assert!(loaded["research"].is_empty(), "{loaded:?}");
        assert!(skill_runs_in(&unlisted, t.path(), &loaded).unwrap()["research"].is_empty());
        let fake = ConnectorConfig::parse(&format!("[runtime]\nkind = \"fake\"\n{agent}")).unwrap();
        assert!(skill_runs_in(&fake, t.path(), &BTreeMap::new()).is_none());
    }

    #[test]
    fn parses_and_builds_a_conservative_grant() {
        let c = ConnectorConfig::parse(EXAMPLE).unwrap();
        assert_eq!(
            c.runtime,
            RuntimeConfig::Fake {
                reply: Some("hello".into())
            }
        );
        let mut spec = GrantSpec::default();
        spec.skills.insert("send-email".into(), SkillPolicy::Never);
        let g = spec
            .to_grant(&GrantDraft {
                agents: &c.agents,
                offered_modes: &[Mode::BHosts],
                provider: dev(1),
                requester: dev(2),
                grant_id: crate::ids::new_id().parse().unwrap(),
                revision: 1,
                now: Timestamp::now(),
                starter_key_bound: false,
            })
            .unwrap();
        let a = &g.agents[0];
        // #391: a listed skill B did not name is `ask`, never `auto`.
        assert_eq!(a.skills["summarise"], SkillPolicy::Ask);
        assert_eq!(a.skills["send-email"], SkillPolicy::Never);
        assert_eq!(a.default_skill_policy, SkillPolicy::Never);
        assert_eq!(a.modes, [Mode::BHosts]);
        assert_eq!(g.caps.wall_clock_s, Some(3600));
        assert!(g.expires_at.is_some());
    }

    #[test]
    fn a_kept_expiry_is_reused_and_a_past_one_refused() {
        let c = ConnectorConfig::parse(EXAMPLE).unwrap();
        let now: Timestamp = "2026-11-15T00:00:00Z".parse().unwrap();
        let draft = GrantDraft {
            agents: &c.agents,
            offered_modes: &[Mode::BHosts],
            provider: dev(1),
            requester: dev(2),
            grant_id: crate::ids::new_id().parse().unwrap(),
            revision: 2,
            now,
            starter_key_bound: false,
        };
        let kept: Timestamp = "2027-01-01T00:00:00Z".parse().unwrap();
        let spec = GrantSpec {
            expires_at: Some(kept),
            ..GrantSpec::default()
        };
        assert_eq!(spec.to_grant(&draft).unwrap().expires_at, Some(kept));
        let spec = GrantSpec {
            expires_at: Some(now),
            ..GrantSpec::default()
        };
        let e = spec.to_grant(&draft).unwrap_err().0;
        assert!(e.contains("--expires-days"), "{e}");
        // A kept expiry is within the #531 cap like a number of days: at
        // the cap it is issued, a millisecond later refused.
        let cap = now.plus_seconds(i64::try_from(MAX_EXPIRES_DAYS).unwrap() * 86_400);
        let spec = GrantSpec {
            expires_at: Some(cap),
            ..GrantSpec::default()
        };
        assert_eq!(spec.to_grant(&draft).unwrap().expires_at, Some(cap));
        let later = Timestamp::from_unix_millis(cap.unix_millis() + 1);
        let spec = GrantSpec {
            expires_at: Some(later),
            ..GrantSpec::default()
        };
        let e = spec.to_grant(&draft).unwrap_err().0;
        assert!(e.contains("is later") && e.contains("3650"), "{e}");
        // The queued command's JSON leaves them out when unset, so a
        // command from before #392 reads the same.
        let v = serde_json::to_value(GrantSpec::default()).unwrap();
        for k in [
            "expires_at",
            "base_grant_id",
            "base_revision",
            "expect_new",
            "agent_skills",
            "plain_chat",
            "agent_plain_chat",
        ] {
            assert!(v.get(k).is_none(), "{k}: {v}");
        }
    }

    /// #444: the spec's plain-chat policy goes into each agent as given,
    /// per agent where named; a spec without one leaves the field out (the
    /// connector never fills it in), and a policy for an agent the grant
    /// does not share is refused.
    #[test]
    fn plain_chat_is_issued_only_as_the_spec_says() {
        let c = ConnectorConfig::parse(EXAMPLE).unwrap();
        let draft = GrantDraft {
            agents: &c.agents,
            offered_modes: &[Mode::BHosts],
            provider: dev(1),
            requester: dev(2),
            grant_id: crate::ids::new_id().parse().unwrap(),
            revision: 1,
            now: Timestamp::now(),
            starter_key_bound: false,
        };
        let agent = c.agents[0].id.clone();
        let g = GrantSpec::default().to_grant(&draft).unwrap();
        assert_eq!(g.agents[0].plain_chat, None);
        assert!(g.to_value()["agents"][0].get("plain_chat").is_none());
        let spec = GrantSpec {
            plain_chat: Some(SkillPolicy::Auto),
            ..GrantSpec::default()
        };
        assert_eq!(
            spec.to_grant(&draft).unwrap().agents[0].plain_chat,
            Some(SkillPolicy::Auto)
        );
        let spec = GrantSpec {
            plain_chat: Some(SkillPolicy::Auto),
            agent_plain_chat: [(agent.clone(), SkillPolicy::Never)].into(),
            ..GrantSpec::default()
        };
        assert_eq!(
            spec.to_grant(&draft).unwrap().agents[0].plain_chat,
            Some(SkillPolicy::Never)
        );
        let spec = GrantSpec {
            agent_plain_chat: [("elsewhere".to_owned(), SkillPolicy::Auto)].into(),
            ..GrantSpec::default()
        };
        let e = spec.to_grant(&draft).unwrap_err().0;
        assert!(e.contains("plain-chat policy"), "{e}");
        // The queued command reads it back; an unknown policy is refused.
        let v = serde_json::json!({"plain_chat": "ask", "agent_plain_chat": {"x": "never"}});
        let back: GrantSpec = serde_json::from_value(v).unwrap();
        assert_eq!(back.plain_chat, Some(SkillPolicy::Ask));
        assert!(
            serde_json::from_value::<GrantSpec>(serde_json::json!({"plain_chat": "allow"}))
                .is_err()
        );
    }

    #[test]
    fn a_pinned_spec_is_refused_rather_than_widened() {
        let c = ConnectorConfig::parse(EXAMPLE).unwrap();
        let draft = GrantDraft {
            agents: &c.agents,
            offered_modes: &[Mode::BHosts],
            provider: dev(1),
            requester: dev(2),
            grant_id: crate::ids::new_id().parse().unwrap(),
            revision: 1,
            now: Timestamp::now(),
            starter_key_bound: false,
        };
        let agent = c.agents[0].id.clone();
        let all: BTreeMap<String, SkillPolicy> = c.agents[0]
            .skills
            .iter()
            .map(|k| (k.id.clone(), SkillPolicy::Auto))
            .collect();
        let pinned = GrantSpec {
            agents: vec![agent.clone()],
            skills: all.clone(),
            modes: vec![1],
            pinned: true,
            agent_skills: [(agent.clone(), all.clone())].into(),
            ..GrantSpec::default()
        };
        pinned.to_grant(&draft).unwrap();
        // Pinned without each agent's skills as shown: refused (#430 review).
        let bare = GrantSpec {
            agent_skills: BTreeMap::new(),
            ..pinned.clone()
        };
        let e = bare.to_grant(&draft).unwrap_err().0;
        assert!(e.contains("agent_skills"), "{e}");
        // Implicit agents or modes are not allowed when pinned.
        for spec in [
            GrantSpec {
                agents: vec![],
                ..pinned.clone()
            },
            GrantSpec {
                modes: vec![],
                ..pinned.clone()
            },
        ] {
            assert!(spec.to_grant(&draft).unwrap_err().0.contains("pinned"));
        }
        // A skill the config has but the spec does not name: refused.
        let mut fewer = all;
        let dropped = fewer.keys().next().cloned().unwrap();
        fewer.remove(&dropped);
        let spec = GrantSpec {
            skills: fewer,
            ..pinned
        };
        let e = spec.to_grant(&draft).unwrap_err().0;
        assert!(e.contains(&dropped) && e.contains("changed"), "{e}");
    }

    /// #430 review: a pinned spec carries each agent's skills as shown. A
    /// skill ID a second agent gained since is refused, though the ID is in
    /// `skills` (for the first agent); two agents holding one ID at
    /// different policies each get their own.
    #[test]
    fn a_pinned_spec_is_checked_per_agent() {
        let two = |b_skills: &str| {
            ConnectorConfig::parse(&format!(
                "[runtime]\nkind = \"fake\"\n[[agents]]\nid = \"research\"\nskills = [{{ id = \"summarise\" }}, {{ id = \"send-email\" }}]\n[[agents]]\nid = \"writer\"\nskills = [{b_skills}]\n"
            ))
            .unwrap()
        };
        let shown_cfg = two("{ id = \"summarise\" }");
        let per_agent = |w: SkillPolicy| -> BTreeMap<String, BTreeMap<String, SkillPolicy>> {
            [
                (
                    "research".to_owned(),
                    [
                        ("summarise".to_owned(), SkillPolicy::Auto),
                        ("send-email".to_owned(), SkillPolicy::Auto),
                    ]
                    .into(),
                ),
                ("writer".to_owned(), [("summarise".to_owned(), w)].into()),
            ]
            .into()
        };
        let spec = GrantSpec {
            agents: vec!["research".into(), "writer".into()],
            // One policy per ID: the wider one.
            skills: [
                ("summarise".to_owned(), SkillPolicy::Auto),
                ("send-email".to_owned(), SkillPolicy::Auto),
            ]
            .into(),
            modes: vec![1],
            pinned: true,
            agent_skills: per_agent(SkillPolicy::Never),
            ..GrantSpec::default()
        };
        let draft = |c: &ConnectorConfig| -> Result<Grant, ConfigError> {
            spec.to_grant(&GrantDraft {
                agents: &c.agents,
                offered_modes: &[Mode::BHosts],
                provider: dev(1),
                requester: dev(2),
                grant_id: crate::ids::new_id().parse().unwrap(),
                revision: 1,
                now: Timestamp::now(),
                starter_key_bound: false,
            })
        };
        // As shown: each agent gets its own policy for `summarise`.
        let g = draft(&shown_cfg).unwrap();
        assert_eq!(g.agents[0].skills["summarise"], SkillPolicy::Auto);
        assert_eq!(g.agents[1].skills["summarise"], SkillPolicy::Never);
        // `writer` gained send-email since: refused, not granted `auto`.
        let e = draft(&two("{ id = \"summarise\" }, { id = \"send-email\" }"))
            .unwrap_err()
            .0;
        assert!(e.contains("writer") && e.contains("changed"), "{e}");
        // `writer` lost a skill since: refused too.
        let e = draft(&two("")).unwrap_err().0;
        assert!(e.contains("writer") && e.contains("changed"), "{e}");
        // Per-agent policies without pinning, or for an agent not shared:
        // refused.
        let loose = GrantSpec {
            pinned: false,
            ..spec.clone()
        };
        assert!(
            loose
                .to_grant(&GrantDraft {
                    agents: &shown_cfg.agents,
                    offered_modes: &[Mode::BHosts],
                    provider: dev(1),
                    requester: dev(2),
                    grant_id: crate::ids::new_id().parse().unwrap(),
                    revision: 1,
                    now: Timestamp::now(),
                    starter_key_bound: false,
                })
                .is_err()
        );
        let one = GrantSpec {
            agents: vec!["research".into()],
            ..spec.clone()
        };
        let e = one
            .to_grant(&GrantDraft {
                agents: &shown_cfg.agents,
                offered_modes: &[Mode::BHosts],
                provider: dev(1),
                requester: dev(2),
                grant_id: crate::ids::new_id().parse().unwrap(),
                revision: 1,
                now: Timestamp::now(),
                starter_key_bound: false,
            })
            .unwrap_err()
            .0;
        assert!(e.contains("writer"), "{e}");
    }

    #[test]
    fn refuses_mode_2_and_unknown_names() {
        let c = ConnectorConfig::parse(EXAMPLE).unwrap();
        let draft = GrantDraft {
            agents: &c.agents,
            offered_modes: &[Mode::BHosts],
            provider: dev(1),
            requester: dev(2),
            grant_id: crate::ids::new_id().parse().unwrap(),
            revision: 1,
            now: Timestamp::now(),
            starter_key_bound: false,
        };
        let spec = GrantSpec {
            modes: vec![2],
            ..GrantSpec::default()
        };
        assert!(spec.to_grant(&draft).unwrap_err().0.contains("mode 2"));
        let spec = GrantSpec {
            agents: vec!["nope".into()],
            ..GrantSpec::default()
        };
        assert!(spec.to_grant(&draft).is_err());
        let mut spec = GrantSpec::default();
        spec.skills.insert("shell".into(), SkillPolicy::Auto);
        assert!(spec.to_grant(&draft).is_err());
    }

    #[test]
    fn skill_ids_with_whitespace_or_control_characters_are_refused() {
        let cfg = |id: &str| {
            ConnectorConfig::parse(&format!(
                "[runtime]\nkind = \"fake\"\n[[agents]]\nid = \"research\"\nskills = [{{ id = {} }}]\n",
                toml::Value::String(id.into())
            ))
        };
        for bad in [
            "a b",
            "x\n  caps per task",
            "tab\there",
            "esc\u{1b}[2J",
            "c1\u{9b}31m",
            "nbsp\u{a0}x",
            "bel\u{7}",
        ] {
            let e = cfg(bad).unwrap_err().0;
            assert!(e.contains("space or control character"), "{bad:?}: {e}");
        }
        assert!(cfg("send-email").is_ok());
        assert!(cfg("web_research.v2").is_ok());
    }

    #[test]
    fn a_mode_2_spend_cap_too_small_to_mint_is_refused() {
        let c = ConnectorConfig::parse(EXAMPLE).unwrap();
        let draft = GrantDraft {
            agents: &c.agents,
            offered_modes: &[Mode::APaysTokens],
            provider: dev(1),
            requester: dev(2),
            grant_id: crate::ids::new_id().parse().unwrap(),
            revision: 1,
            now: Timestamp::now(),
            starter_key_bound: false,
        };
        let spec = |s: &str| GrantSpec {
            modes: vec![2],
            spend_usd: Some(s.into()),
            ..GrantSpec::default()
        };
        for s in ["0", "0.00", "0.0000009", "0.000000999999"] {
            let e = spec(s).to_grant(&draft).unwrap_err().0;
            assert!(e.contains("too small for any mode 2 task"), "{s}: {e}");
        }
        for s in ["0.000001", "0.50"] {
            assert!(spec(s).to_grant(&draft).is_ok(), "{s}");
        }
        // No spend cap at all is still allowed (A sets one per task).
        let none = GrantSpec {
            modes: vec![2],
            ..GrantSpec::default()
        };
        assert!(none.to_grant(&draft).is_ok());
        // A mode 1 grant has no Mode 2 key to mint: the cap does not apply.
        let m1 = GrantDraft {
            offered_modes: &[Mode::BHosts],
            ..draft.clone()
        };
        let spec = GrantSpec {
            spend_usd: Some("0".into()),
            ..GrantSpec::default()
        };
        assert!(spec.to_grant(&m1).is_ok());
    }

    #[test]
    fn a_grant_ends_within_the_longest_expiry_or_never() {
        let c = ConnectorConfig::parse(EXAMPLE).unwrap();
        let now = Timestamp::now();
        let draft = GrantDraft {
            agents: &c.agents,
            offered_modes: &[Mode::BHosts],
            provider: dev(1),
            requester: dev(2),
            grant_id: crate::ids::new_id().parse().unwrap(),
            revision: 1,
            now,
            starter_key_bound: false,
        };
        let days = |n| GrantSpec {
            expires_in_days: n,
            ..GrantSpec::default()
        };
        for n in [MAX_EXPIRES_DAYS + 1, 3_000_000, u64::MAX] {
            let e = days(Some(n)).to_grant(&draft).unwrap_err().0;
            assert!(e.contains("--expires-days"), "{n}: {e}");
        }
        let longest = days(Some(MAX_EXPIRES_DAYS)).to_grant(&draft).unwrap();
        let ends = longest.expires_at.unwrap();
        assert_eq!(
            ends,
            now.plus_seconds(i64::try_from(MAX_EXPIRES_DAYS).unwrap() * 86_400)
        );
        // What is issued reads back from its own text.
        assert_eq!(ends.to_string().parse::<Timestamp>().unwrap(), ends);
        for never in [None, Some(0)] {
            assert_eq!(days(never).to_grant(&draft).unwrap().expires_at, None);
        }
    }

    #[test]
    fn a_grant_without_a_wall_clock_cap_must_say_so() {
        let c = ConnectorConfig::parse(EXAMPLE).unwrap();
        let draft = GrantDraft {
            agents: &c.agents,
            offered_modes: &[Mode::BHosts],
            provider: dev(1),
            requester: dev(2),
            grant_id: crate::ids::new_id().parse().unwrap(),
            revision: 1,
            now: Timestamp::now(),
            starter_key_bound: false,
        };
        let none = GrantSpec {
            wall_clock_s: None,
            ..GrantSpec::default()
        };
        let e = none.to_grant(&draft).unwrap_err().0;
        assert!(e.contains("--no-wall-clock"), "{e}");
        let meant = GrantSpec {
            no_wall_clock: true,
            ..none
        };
        assert_eq!(meant.to_grant(&draft).unwrap().caps.wall_clock_s, None);
        let both = GrantSpec {
            no_wall_clock: true,
            ..GrantSpec::default()
        };
        assert!(both.to_grant(&draft).unwrap_err().0.contains("choose one"));
        // An older command with `"wall_clock_s": null` and no flag is refused;
        // one without the field gets the hour.
        let old: GrantSpec =
            serde_json::from_value(serde_json::json!({"wall_clock_s": null})).unwrap();
        assert!(old.to_grant(&draft).is_err());
        let dflt: GrantSpec = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(dflt.to_grant(&draft).unwrap().caps.wall_clock_s, Some(3600));
    }

    #[test]
    fn the_wall_clock_ceiling_defaults_to_four_hours_and_is_checked() {
        let c = ConnectorConfig::parse(EXAMPLE).unwrap();
        assert_eq!(c.caps.default_wall_clock_s, 14_400);
        let c = ConnectorConfig::parse(&format!("{EXAMPLE}\n[caps]\ndefault_wall_clock_s = 600\n"))
            .unwrap();
        assert_eq!(c.caps.default_wall_clock_s, 600);
        for bad in ["0", "2592001"] {
            let e = ConnectorConfig::parse(&format!(
                "{EXAMPLE}\n[caps]\ndefault_wall_clock_s = {bad}\n"
            ))
            .unwrap_err()
            .0;
            assert!(e.contains("default_wall_clock_s"), "{e}");
        }
        assert!(
            ConnectorConfig::parse(&format!("{EXAMPLE}\n[caps]\nspend = 1\n")).is_err(),
            "unknown keys are refused"
        );
    }

    #[test]
    fn one_requester_per_agent_unless_sharing_is_opted_into() {
        let c = ConnectorConfig::parse(EXAMPLE).unwrap();
        assert!(!c.sharing.multiple_requesters);
        let c = ConnectorConfig::parse(&format!(
            "{EXAMPLE}\n[sharing]\nmultiple_requesters = true\n"
        ))
        .unwrap();
        assert!(c.sharing.multiple_requesters);
        assert!(
            ConnectorConfig::parse(&format!("{EXAMPLE}\n[sharing]\nmax = 2\n")).is_err(),
            "unknown keys are refused"
        );
    }

    #[test]
    fn mode2_is_accepted_on_runtimes_pointed_at_the_proxy() {
        let agent = "[[agents]]\nid = \"research\"\n";
        let m2 = "[mode2]\nport = 18791\nmodel = \"openai/gpt-4o-mini\"\n";
        let openclaw = "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:18789\"\n";
        let hermes = "[runtime]\nkind = \"hermes\"\n";
        // The fake runtime needs no model.
        let c = ConnectorConfig::parse(&format!(
            "[runtime]\nkind = \"fake\"\n{agent}[mode2]\nport = 18791\n"
        ))
        .unwrap();
        let m = c.mode2.unwrap();
        assert_eq!(m.port, 18791);
        assert_eq!(m.cancel_routing, None, "prefer by default");
        // cancel_routing (#226): "prefer" or "require", nothing else.
        let fake = format!("[runtime]\nkind = \"fake\"\n{agent}[mode2]\nport = 18791\n");
        let c = ConnectorConfig::parse(&format!("{fake}cancel_routing = \"require\"\n")).unwrap();
        assert_eq!(
            c.mode2.unwrap().cancel_routing,
            Some(batonly_proxy::CancelRouting::Require)
        );
        assert!(ConnectorConfig::parse(&format!("{fake}cancel_routing = \"off\"\n")).is_err());
        // Both real runtimes are accepted with a port and a model.
        for rt in [openclaw, hermes] {
            let c = ConnectorConfig::parse(&format!("{rt}{agent}{m2}")).unwrap();
            assert_eq!(
                c.mode2.unwrap().model.as_deref(),
                Some("openai/gpt-4o-mini")
            );
        }
        // What still cannot work is refused, saying why.
        let refused = |text: String, why: &str| {
            let e = ConnectorConfig::parse(&text).unwrap_err();
            assert!(e.0.contains(why), "{e}");
        };
        for rt in [openclaw, hermes] {
            refused(format!("{rt}{agent}[mode2]\nport = 18791\n"), "needs model");
            refused(
                format!("{rt}{agent}[mode2]\nport = 18791\nmodel = \"a b\"\n"),
                "needs model",
            );
            // `:variant` (e.g. `:online`) is priced beyond token prices.
            refused(
                format!("{rt}{agent}[mode2]\nport = 18791\nmodel = \"openai/gpt-4o:online\"\n"),
                "needs model",
            );
            refused(
                format!("{rt}{agent}[mode2]\nport = 0\nmodel = \"m\"\n"),
                "fixed port",
            );
        }
        // A gateway B runs is refused, with or without [mode2] (#438).
        for extra in ["", m2] {
            refused(
                format!("[runtime]\nkind = \"hermes\"\nmanage_gateway = false\n{agent}{extra}"),
                "hermes_gateway_self_run",
            );
        }
        refused(
            format!(
                "[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\napi_key_env = \"K\"\n{agent}{m2}"
            ),
            "remove [runtime.model]",
        );
        // Without [mode2] both are fine.
        assert!(
            ConnectorConfig::parse("[runtime]\nkind = \"hermes\"\n[[agents]]\nid = \"research\"\n")
                .is_ok()
        );
    }

    /// A stand-in `hermes` in `data`; the gateway it "runs" exits at once.
    /// Its install is a git checkout of its own (not the reviewed commit).
    #[cfg(unix)]
    fn hermes_stub(data: &Path) -> PathBuf {
        let src = data.join("src");
        std::fs::create_dir_all(&src).unwrap();
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "one",
            ][..],
        ] {
            assert!(
                std::process::Command::new("git")
                    .arg("-C")
                    .arg(&src)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let bin = data.join("hermes-stub");
        crate::runtime::hermes::write_test_executable(
            &bin,
            &format!(
                "#!/bin/sh\n[ \"$1\" = --version ] && echo 'Hermes Agent v0 (2026.9.24)' && echo 'Install directory: {}'\nexit 0\n",
                src.display()
            ),
        );
        bin
    }

    /// #1342: the first start after an update has no record yet of the
    /// program it uses, and the new check may refuse it: the start records
    /// the program before it judges it, so the app can say why sharing
    /// stopped (and which program) even then.
    #[cfg(unix)]
    #[test]
    fn a_start_records_its_program_also_when_its_check_refuses() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let data = std::fs::canonicalize(dir.path()).unwrap();
        let bin = hermes_stub(&data);
        let record = data.join(crate::daemon::detect::LAST_HERMES_PROGRAM);
        assert!(!record.exists());
        let setup = HermesSetup {
            mode1_file_turns: false,
            agent: "research",
            connector_dir: &data,
            hermes_bin: Some(&bin),
            port: 19_982,
            manage_gateway: true,
            model: None,
            mode1: None,
            mode2: None,
            supervisor: SupervisorTimings::default(),
            allow_unreviewed_version: true,
            allow_install_env: false,
            neutral_path: crate::neutral_path::NeutralSetting::Off,
            shared_skills: &[],
            lookup: None,
        };
        // Its folder open to anyone: the trust check refuses the start.
        let folder = bin.parent().unwrap();
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o777)).unwrap();
        let refused = setup.check_release().unwrap_err();
        assert!(
            refused.0.contains("hermes_program_anyone_can_change"),
            "{}",
            refused.0
        );
        let real = std::fs::canonicalize(&bin).unwrap();
        assert_eq!(
            std::fs::read_to_string(&record).unwrap(),
            format!("{}\n", real.display())
        );
        // Owner-only, like the settings beside it.
        let mode = std::fs::metadata(&record).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{mode:o}");
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    /// The Hermes home written in Mode 2 points at the proxy with the
    /// profile token (never B's key), passes the lockdown (web and vision
    /// stay disabled), and the readiness probe carries the probe secret.
    #[cfg(unix)]
    #[tokio::test]
    async fn hermes_mode2_home_points_at_the_proxy() {
        use crate::runtime::RuntimeAdapter as _;
        use crate::runtime::hermes::profile::HermesHome;
        let dir = tempfile::tempdir().unwrap();
        let data = std::fs::canonicalize(dir.path()).unwrap();
        // Its checkout is not the reviewed Hermes commit (opted in below).
        let bin = hermes_stub(&data);
        let e = crate::mode2::ProxyEndpoint {
            port: 18_799,
            profile_token: batonly_proxy::Secret::new("btyp_profile-token-hermes"),
            model: "openai/gpt-4o-mini".into(),
            probe_secret: batonly_proxy::Secret::generate_probe(),
        };
        let setup = HermesSetup {
            mode1_file_turns: false,
            agent: "research",
            connector_dir: &data,
            hermes_bin: Some(&bin),
            port: 19_981,
            manage_gateway: false,
            model: None,
            mode1: None,
            mode2: Some(&e),
            supervisor: SupervisorTimings::default(),
            // The stand-in's checkout is not the reviewed Hermes commit.
            allow_unreviewed_version: true,
            allow_install_env: false,
            neutral_path: crate::neutral_path::NeutralSetting::Off,
            shared_skills: &[],
            lookup: None,
        };
        // A gateway B runs is refused (#438).
        let refused = setup
            .build(&[], Arc::new(crate::clock::SystemClock))
            .err()
            .unwrap();
        assert!(refused.0.contains(HERMES_SELF_RUN_CODE), "{}", refused.0);
        let m = HermesSetup {
            mode1_file_turns: false,
            manage_gateway: true,
            ..setup.clone()
        }
        .build(&[dev(3)], Arc::new(crate::clock::SystemClock))
        .unwrap();
        let home = HermesHome::open(&data, "research").unwrap();
        let config = std::fs::read_to_string(home.config_path()).unwrap();
        assert!(config.contains("provider: \"custom\""), "{config}");
        assert!(
            config.contains("base_url: \"http://127.0.0.1:18799/v1\""),
            "{config}"
        );
        assert!(config.contains("api_key: \"btyp_profile-token-hermes\""));
        assert!(config.contains("model: \"openai/gpt-4o-mini\""));
        assert!(config.contains("\"web\"") && config.contains("\"vision\""));
        // The lockdown accepts the Mode 2 home as written.
        home.verify(&[]).unwrap();
        assert!(m.status().gateway_managed);
        // The gateway's home is an empty git repository.
        assert!(home.root().join("home/.git/HEAD").is_file());
        let probe = m.adapter().probe_text();
        assert!(probe.contains(e.probe_secret.expose()), "{probe}");
        assert!(!probe.contains(e.profile_token.expose()));
        m.stop().await;
    }

    /// `relay` is a URL the connector authenticates to: never `ws://` to
    /// another host (the rule a pairing link's relay is held to).
    #[test]
    fn a_relay_that_is_not_wss_or_this_computer_is_refused() {
        let with = |relay: &str| EXAMPLE.replace("ws://127.0.0.1:9/v1/ws", relay);
        for ok in [
            "wss://relay.batonly.ai/v1/ws",
            "ws://127.0.0.1:8787/v1/ws",
            "ws://[::1]:8787/v1/ws",
            "ws://localhost:8787/v1/ws",
        ] {
            let c = ConnectorConfig::parse(&with(ok)).unwrap();
            assert_eq!(c.relay.as_deref(), Some(ok));
        }
        // No relay: the paired devices' is used.
        let none = EXAMPLE.replace("relay = \"ws://127.0.0.1:9/v1/ws\"\n", "");
        assert_eq!(ConnectorConfig::parse(&none).unwrap().relay, None);
        for bad in [
            "ws://relay.example/v1/ws",
            "ws://192.168.1.10:8787/v1/ws",
            "ws://localhost.example/v1/ws",
            "http://relay.example/v1/ws",
            "relay.example",
            "",
        ] {
            let e = ConnectorConfig::parse(&with(bad)).unwrap_err().0;
            assert!(e.starts_with("relay in connector.toml (\""), "{bad}: {e}");
            assert!(e.contains("use a wss:// URL"), "{bad}: {e}");
        }
        // The file's path comes first when it is loaded from disk, and the
        // relay is read from a file that does not load (for `doctor`).
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("connector.toml");
        std::fs::write(&path, with("ws://relay.example/v1/ws")).unwrap();
        let e = ConnectorConfig::load(&path).unwrap_err().0;
        assert_eq!(
            e,
            format!(
                "{}: relay in connector.toml (\"ws://relay.example\"): ws:// is allowed only for a loopback host; use a wss:// URL (ws:// is accepted only for 127.0.0.1, [::1] or localhost)",
                path.display()
            )
        );
        assert_eq!(
            ConnectorConfig::raw_relay(&path).as_deref(),
            Some("ws://relay.example/v1/ws")
        );
        std::fs::write(&path, "[runtime]\nkind = \"fake\"\n").unwrap();
        assert_eq!(ConnectorConfig::raw_relay(&path), None);
        assert_eq!(ConnectorConfig::raw_relay(&d.path().join("none")), None);
    }

    /// #438: Mode 1 goes through the connector's pass-through proxy: the
    /// home names the proxy and the profile token, never B's endpoint or
    /// key; without the proxy Mode 1 is refused; a new proxy (the next
    /// start) is written into the home.
    #[cfg(unix)]
    #[tokio::test]
    async fn hermes_mode1_home_points_at_the_pass_through_proxy() {
        use crate::runtime::RuntimeAdapter as _;
        use crate::runtime::hermes::profile::HermesHome;
        let dir = tempfile::tempdir().unwrap();
        let data = std::fs::canonicalize(dir.path()).unwrap();
        // Its checkout is not the reviewed Hermes commit (opted in below).
        let bin = hermes_stub(&data);
        let model = HermesModel {
            provider: "openrouter".into(),
            model: "openai/gpt-4o-mini".into(),
            base_url: None,
            api_key_env: Some("BATONLY_TEST_MODE1_KEY_UNSET".into()),
            api_key_file: None,
            friends: false,
        };
        let at = |port| crate::mode2::ProxyEndpoint {
            port,
            profile_token: batonly_proxy::Secret::new("btyp_profile-token-mode1"),
            model: model.model.clone(),
            probe_secret: batonly_proxy::Secret::generate_probe(),
        };
        let (e1, e2) = (at(18_801), at(18_802));
        let setup = HermesSetup {
            mode1_file_turns: false,
            agent: "research",
            connector_dir: &data,
            hermes_bin: Some(&bin),
            port: 19_982,
            manage_gateway: true,
            model: Some(&model),
            mode1: None,
            mode2: None,
            supervisor: SupervisorTimings::default(),
            allow_unreviewed_version: true,
            allow_install_env: false,
            neutral_path: crate::neutral_path::NeutralSetting::Off,
            shared_skills: &[],
            lookup: None,
        };
        // No proxy: refused (the key would otherwise go into the home).
        let refused = setup
            .build(&[], Arc::new(crate::clock::SystemClock))
            .err()
            .unwrap();
        assert!(refused.0.contains("model proxy"), "{}", refused.0);
        for e in [&e1, &e2] {
            let m = HermesSetup {
                mode1: Some(e),
                ..setup.clone()
            }
            .build(&[dev(3)], Arc::new(crate::clock::SystemClock))
            .unwrap();
            let home = HermesHome::open(&data, "research").unwrap();
            let config = std::fs::read_to_string(home.config_path()).unwrap();
            assert!(config.contains("provider: \"custom\""), "{config}");
            assert!(
                config.contains(&format!("base_url: \"{}\"", e.base_url())),
                "{config}"
            );
            assert!(config.contains("api_key: \"btyp_profile-token-mode1\""));
            assert!(config.contains("model: \"openai/gpt-4o-mini\""));
            let dotenv = std::fs::read_to_string(home.dotenv_path()).unwrap();
            assert!(!dotenv.contains("OPENROUTER_API_KEY"), "{dotenv}");
            // #284: the probe carries the Mode 1 proxy's probe secret, by
            // which the proxy bounds how often it reaches B's model.
            assert!(
                m.adapter().probe_text().contains(e.probe_secret.expose()),
                "{}",
                m.adapter().probe_text()
            );
            home.verify(&[]).unwrap();
            m.stop().await;
        }
        // The upstream and key stay with the proxy.
        let (base, key) = crate::mode2::mode1_upstream(&HermesModel {
            api_key_env: None,
            ..model.clone()
        })
        .unwrap();
        assert_eq!(base, batonly_proxy::OPENROUTER_BASE_URL);
        assert!(key.is_none());
        assert!(
            crate::mode2::mode1_upstream(&model).is_err(),
            "unset key variable"
        );
    }

    /// #438: Mode 1's model is checked when the config loads.
    #[test]
    fn hermes_mode1_models_are_checked_at_load() {
        let with = |model: &str| {
            ConnectorConfig::parse(&format!(
                "[runtime]\nkind = \"hermes\"\n[runtime.model]\n{model}[[agents]]\nid = \"research\"\n"
            ))
        };
        with("provider = \"openrouter\"\nmodel = \"m\"\napi_key_env = \"K\"\n").unwrap();
        with("provider = \"custom\"\nmodel = \"m\"\nbase_url = \"http://192.168.1.2:8080/v1\"\n")
            .unwrap();
        for (model, why) in [
            (
                "provider = \"openrouter\"\nmodel = \"m\"\n",
                "needs api_key_file",
            ),
            ("provider = \"custom\"\nmodel = \"m\"\n", "needs base_url"),
            (
                "provider = \"custom\"\nmodel = \"m\"\nbase_url = \"https://openrouter.ai/api/v1\"\n",
                "OpenRouter's",
            ),
            ("provider = \"anthropic\"\nmodel = \"m\"\n", "not supported"),
            // HM-01: no preset or `:` variant for the shared agent.
            (
                "provider = \"openrouter\"\nmodel = \"@preset/mine\"\napi_key_env = \"K\"\n",
                "preset (`@`)",
            ),
            (
                "provider = \"openrouter\"\nmodel = \"openai/gpt-4o@preset/x\"\napi_key_env = \"K\"\n",
                "preset (`@`)",
            ),
            (
                "provider = \"openrouter\"\nmodel = \"openai/gpt-4o:online\"\napi_key_env = \"K\"\n",
                "variant (`:`",
            ),
        ] {
            let e = with(model).unwrap_err();
            assert!(e.0.contains(why), "{model}: {}", e.0);
        }
    }

    /// G3b (CN-15): on Windows a network (UNC) or device-style key file path
    /// is refused, whatever the platform the test runs on; a drive path and a
    /// Unix path stay as they were.
    #[test]
    fn a_network_key_file_path_is_refused_on_windows() {
        assert!(!valid_key_file_text(r"\\host\share\key", true, true));
        assert!(!valid_key_file_text("//host/share/key", true, true));
        assert!(!valid_key_file_text(r"\/host\share\key", true, true));
        assert!(!valid_key_file_text(r"/\host\share\key", true, true));
        // Verbatim: a local drive path is local (what `canonicalize` gives on
        // Windows); the verbatim network and device forms are not.
        assert!(valid_key_file_text(r"\\?\C:\Users\me\key", true, true));
        assert!(!valid_key_file_text(r"\\?\UNC\host\share\key", true, true));
        assert!(!valid_key_file_text(r"\\?\unc\host\share\key", true, true));
        assert!(!valid_key_file_text(r"\\?\\\host\key", true, true));
        assert!(!valid_key_file_text(r"\\?\GLOBALROOT\Device\x", true, true));
        assert!(!valid_key_file_text(r"\\.\pipe\key", true, true));
        assert!(valid_key_file_text(r"C:\Users\me\key", true, true));
        // The same text elsewhere is a path like any other (`//` is `/` on Unix).
        assert!(valid_key_file_text("//host/share/key", true, false));
        assert!(!valid_key_file_text("rel/key", false, true));
        assert!(!valid_key_file_text("/k/\nkey", true, false));
    }

    #[test]
    fn refuses_bad_configs() {
        assert!(ConnectorConfig::parse("[runtime]\nkind = \"fake\"\n").is_err());
        assert!(
            ConnectorConfig::parse("[runtime]\nkind = \"fake\"\n[[agents]]\nid = \"Bad Id\"\n")
                .is_err()
        );
        assert!(
            ConnectorConfig::parse(
                "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:1\"\n[[agents]]\nid = \"a\"\n[[agents]]\nid = \"b\"\n"
            )
            .is_err()
        );
    }

    /// `[mode3] keep_failure_logs` is off unless the file turns it on.
    #[test]
    fn mode3_keep_failure_logs_is_off_by_default() {
        assert!(!Mode3Config::default().keep_failure_logs);
        let cfg = ConnectorConfig::parse(EXAMPLE).unwrap();
        assert!(!cfg.mode3.keep_failure_logs);
        let cfg =
            ConnectorConfig::parse(&format!("{EXAMPLE}\n[mode3]\nmax_per_peer = 1\n")).unwrap();
        assert!(!cfg.mode3.keep_failure_logs);
        let cfg =
            ConnectorConfig::parse(&format!("{EXAMPLE}\n[mode3]\nkeep_failure_logs = true\n"))
                .unwrap();
        assert!(cfg.mode3.keep_failure_logs);
        assert!(
            ConnectorConfig::parse(&format!(
                "{EXAMPLE}\n[mode3]\nkeep_failure_logs = \"yes\"\n"
            ))
            .is_err()
        );
    }

    #[test]
    fn mode3_config_defaults() {
        let m = Mode3Config::default();
        assert_eq!(m.max_concurrent, 2);
        assert_eq!(m.max_per_peer, 1);
        assert_eq!(m.max_stream_bytes, 1 << 30);
        m.check().unwrap();
    }

    #[test]
    fn mode3_config_max_stream_bytes() {
        for bad in [0, MODE3_MIN_STREAM_BYTES - 1, MODE3_MAX_STREAM_BYTES + 1] {
            let e = Mode3Config {
                max_stream_bytes: bad,
                ..Mode3Config::default()
            }
            .check()
            .unwrap_err();
            assert!(e.0.contains("max_stream_bytes"), "{e:?}");
        }
        for ok in [MODE3_MIN_STREAM_BYTES, MODE3_MAX_STREAM_BYTES] {
            Mode3Config {
                max_stream_bytes: ok,
                ..Mode3Config::default()
            }
            .check()
            .unwrap();
        }
        let toml = format!("{EXAMPLE}\n[mode3]\nmax_stream_bytes = 2097152\n");
        let cfg = ConnectorConfig::parse(&toml).unwrap();
        assert_eq!(cfg.mode3.max_stream_bytes, 2_097_152);
        cfg.check().unwrap();
        let toml = format!("{EXAMPLE}\n[mode3]\nmax_stream_bytes = 5\n");
        assert!(ConnectorConfig::parse(&toml).is_err());
    }

    #[test]
    fn mode3_config_invalid_max_concurrent() {
        assert!(
            Mode3Config {
                max_concurrent: 0,
                ..Mode3Config::default()
            }
            .check()
            .is_err()
        );
        assert!(
            Mode3Config {
                max_concurrent: 9,
                ..Mode3Config::default()
            }
            .check()
            .is_err()
        );
        Mode3Config {
            max_concurrent: 8,
            ..Mode3Config::default()
        }
        .check()
        .unwrap();
    }

    #[test]
    fn mode3_config_invalid_max_per_peer() {
        assert!(
            Mode3Config {
                max_per_peer: 0,
                ..Mode3Config::default()
            }
            .check()
            .is_err()
        );
        // 3 > max_concurrent (2)
        assert!(
            Mode3Config {
                max_per_peer: 3,
                ..Mode3Config::default()
            }
            .check()
            .is_err()
        );
        Mode3Config {
            max_per_peer: 2,
            ..Mode3Config::default()
        }
        .check()
        .unwrap();
    }

    #[test]
    fn mode3_config_round_trip() {
        let toml = format!("{EXAMPLE}\n[mode3]\nmax_concurrent = 4\nmax_per_peer = 2\n");
        let cfg = ConnectorConfig::parse(&toml).unwrap();
        assert_eq!(cfg.mode3.max_concurrent, 4);
        assert_eq!(cfg.mode3.max_per_peer, 2);
        cfg.check().unwrap();
        // Absent section: defaults.
        let cfg = ConnectorConfig::parse(EXAMPLE).unwrap();
        assert_eq!(cfg.mode3.max_concurrent, 2);
        assert_eq!(cfg.mode3.max_per_peer, 1);
    }

    #[test]
    fn mode3_config_deny_unknown_fields() {
        let toml = format!("{EXAMPLE}\n[mode3]\nmax_concurrent = 2\nunknown = true\n");
        assert!(ConnectorConfig::parse(&toml).is_err());
    }

    // ---------- 12e PR 3c: Mode 3 switched on ----------

    const IMAGE: &str = "ghcr.io/batonly/mode3-base@sha256:4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945";

    /// A config that can serve Mode 3: Hermes with `[mode2]`, agent
    /// `helper` with a sandbox.
    fn mode3_toml(runtime: &str, mode2: bool, sandbox: bool) -> String {
        let mut t =
            format!("{runtime}[[agents]]\nid = \"helper\"\nskills = [{{ id = \"arxiv\" }}]\n");
        if sandbox {
            use std::fmt::Write as _;
            let _ = write!(
                t,
                "[agents.mode3.sandbox]\nimage = \"{IMAGE}\"\nsize_mib = 1200\nplatforms = [\"linux/arm64\", \"linux/amd64\"]\negress = [\"pypi.org:443\"]\n[agents.mode3.sandbox.resources]\nvcpus = 2\nmemory_mib = 2048\n"
            );
        }
        if mode2 {
            t.push_str("[mode2]\nport = 18791\nmodel = \"openai/gpt-4o-mini\"\n");
        }
        t
    }

    const HERMES: &str = "[runtime]\nkind = \"hermes\"\n";
    const OPENCLAW: &str = "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:18789\"\nconfig_path = \"/tmp/oc.json\"\n";

    #[test]
    fn an_agents_mode3_sandbox_is_read_checked_and_written_back() {
        let cfg = ConnectorConfig::parse(&mode3_toml(HERMES, true, true)).unwrap();
        let sb = &cfg.agents[0].mode3.as_ref().unwrap().sandbox;
        assert_eq!(serde_json::to_value(&sb.image).unwrap(), IMAGE);
        assert_eq!(sb.size_mib, 1200);
        assert_eq!(sb.platforms.len(), 2);
        assert_eq!(sb.resources.vcpus, Some(2));
        assert_eq!(sb.resources.memory_mib, Some(2048));
        assert_eq!(sb.resources.disk_mib, None);
        assert_eq!(sb.egress.len(), 1);
        // What a card carries is what A's reader accepts.
        let v = serde_json::to_value(sb).unwrap();
        assert_eq!(
            &batonly_core::mode3::CardSandbox::from_card(&v).unwrap(),
            sb
        );
        // It survives the config being written again.
        let again = ConnectorConfig::parse(&toml::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(again.agents, cfg.agents);

        // No sandbox: nothing, and nothing written (configs as before).
        let plain = ConnectorConfig::parse(&mode3_toml(HERMES, true, false)).unwrap();
        assert!(plain.agents[0].mode3.is_none());
        assert!(!toml::to_string(&plain).unwrap().contains("mode3"));
        assert!(
            !toml::to_string(&ConnectorConfig::parse(EXAMPLE).unwrap())
                .unwrap()
                .contains("mode3")
        );

        // Refused when the config is read: a tag instead of a digest, no
        // platform, a size of 0, an egress host twice, an unknown key.
        let good = mode3_toml(HERMES, true, true);
        for (from, to) in [
            (
                IMAGE.to_owned(),
                "ghcr.io/batonly/mode3-base:latest".to_owned(),
            ),
            (
                "platforms = [\"linux/arm64\", \"linux/amd64\"]".to_owned(),
                "platforms = []".to_owned(),
            ),
            ("size_mib = 1200".to_owned(), "size_mib = 0".to_owned()),
            (
                "egress = [\"pypi.org:443\"]".to_owned(),
                "egress = [\"pypi.org:443\", \"pypi.org:443\"]".to_owned(),
            ),
            (
                "size_mib = 1200".to_owned(),
                "size_mib = 1200\nprivileged = true".to_owned(),
            ),
            ("vcpus = 2".to_owned(), "vcpus = 0".to_owned()),
        ] {
            assert!(good.contains(&from), "{from}");
            let bad = good.replace(&from, &to);
            assert!(ConnectorConfig::parse(&bad).is_err(), "{to}");
        }
    }

    #[test]
    fn mode3_is_possible_only_with_mode2_a_sandbox_and_a_runtime_that_serves_it() {
        let cfg = |runtime, mode2, sandbox| {
            ConnectorConfig::parse(&mode3_toml(runtime, mode2, sandbox)).unwrap()
        };
        let fake = "[runtime]\nkind = \"fake\"\n";
        let on = cfg(HERMES, true, true);
        assert_eq!(on.mode3_capable(), cfg!(unix));
        assert_eq!(on.mode3_configured(), cfg!(unix));
        // No sandbox for any agent: capable, nothing to grant.
        let none = cfg(HERMES, true, false);
        assert_eq!(none.mode3_capable(), cfg!(unix));
        assert!(!none.mode3_configured());
        assert_eq!(
            on.mode3_runtime(),
            cfg!(unix).then_some(crate::mode3::Mode3Runtime::Hermes)
        );
        // OpenClaw, the same way (12e PR 4).
        let oc = cfg(OPENCLAW, true, true);
        assert_eq!(oc.mode3_capable(), cfg!(unix));
        assert_eq!(oc.mode3_configured(), cfg!(unix));
        assert_eq!(
            oc.mode3_runtime(),
            cfg!(unix).then_some(crate::mode3::Mode3Runtime::OpenClaw)
        );
        // But never with the opt-in for an unreviewed OpenClaw: Mode 3 has
        // none, so such a connector serves no Mode 3 at all.
        let opted = ConnectorConfig::parse(&mode3_toml(
            &format!("{OPENCLAW}allow_unreviewed_runtime_version = true\n"),
            true,
            true,
        ))
        .unwrap();
        assert!(matches!(
            opted.runtime,
            RuntimeConfig::Openclaw {
                allow_unreviewed_runtime_version: true,
                ..
            }
        ));
        assert!(!opted.mode3_capable() && !opted.mode3_configured());
        assert_eq!(opted.mode3_runtime(), None);
        // The fake runtime: never, sandbox or not.
        let c = cfg(fake, true, true);
        assert!(!c.mode3_capable() && !c.mode3_configured());
        // Without the Mode 2 proxy: never.
        for runtime in [HERMES, OPENCLAW] {
            let no_proxy = cfg(runtime, false, true);
            assert!(!no_proxy.mode3_capable() && !no_proxy.mode3_configured());
        }
    }

    /// An OpenClaw template for `helper`, enabled.
    #[cfg(unix)]
    fn enable_openclaw_template(cdir: &Path) {
        use crate::mode3::template::{cli_enable, template_root};
        let root = template_root(cdir, crate::mode3::Mode3Runtime::OpenClaw, "helper").unwrap();
        for (rel, text) in [
            ("AGENTS.md", "# Helper\n"),
            ("SOUL.md", "calm\n"),
            (
                "skills/arxiv/SKILL.md",
                "---\nname: arxiv\ndescription: search\n---\nSearch.\n",
            ),
        ] {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        let mut out = Vec::new();
        assert!(cli_enable(cdir, "helper", None, true, &mut std::io::empty(), &mut out).unwrap());
    }

    /// OpenClaw (12e PR 4): the card's Mode 3 entry exists for the shared
    /// agent only with `[mode2]`, its sandbox, an enabled and unchanged
    /// OpenClaw template, and no opt-in for an unreviewed release. A
    /// template for the other runtime never counts, either way round.
    #[cfg(unix)]
    #[test]
    fn mode3_sandboxes_for_openclaw_need_an_openclaw_template_and_no_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        let cdir = dir.path().join("connector");
        let cfg = |runtime: &str, mode2, sandbox| {
            ConnectorConfig::parse(&mode3_toml(runtime, mode2, sandbox)).unwrap()
        };
        let on = cfg(OPENCLAW, true, true);
        assert!(mode3_sandboxes(&on, &cdir).is_empty(), "no template yet");
        enable_openclaw_template(&cdir);
        let got = mode3_sandboxes(&on, &cdir);
        assert_eq!(got.len(), 1);
        assert_eq!(got["helper"], on.agents[0].mode3.as_ref().unwrap().sandbox);
        // Each requirement missing: nothing.
        assert!(mode3_sandboxes(&cfg(OPENCLAW, true, false), &cdir).is_empty());
        assert!(mode3_sandboxes(&cfg(OPENCLAW, false, true), &cdir).is_empty());
        let opted = format!("{OPENCLAW}allow_unreviewed_runtime_version = true\n");
        assert!(mode3_sandboxes(&cfg(&opted, true, true), &cdir).is_empty());
        // An OpenClaw template under a Hermes connector: not served.
        assert!(mode3_sandboxes(&cfg(HERMES, true, true), &cdir).is_empty());
        // An OpenClaw connector has one shared agent (the config refuses a
        // second), so that agent is the only one Mode 3 can be for.
        assert!(
            ConnectorConfig::parse(&mode3_toml(OPENCLAW, true, true).replace(
                "[[agents]]\nid = \"helper\"",
                "[[agents]]\nid = \"first\"\n[[agents]]\nid = \"helper\""
            ))
            .is_err()
        );
        // The template changed since B approved it: withdrawn.
        let root = crate::mode3::template::template_root(
            &cdir,
            crate::mode3::Mode3Runtime::OpenClaw,
            "helper",
        )
        .unwrap();
        std::fs::write(root.join("SOUL.md"), "changed\n").unwrap();
        assert!(mode3_sandboxes(&on, &cdir).is_empty());
        std::fs::write(root.join("SOUL.md"), "calm\n").unwrap();
        assert_eq!(mode3_sandboxes(&on, &cdir).len(), 1);
        let mut out = Vec::new();
        crate::mode3::template::cli_disable(&cdir, "helper", &mut out).unwrap();
        assert!(mode3_sandboxes(&on, &cdir).is_empty());
    }

    /// A Hermes template for `helper`, enabled.
    #[cfg(unix)]
    fn enable_template(cdir: &Path) {
        use crate::mode3::template::{cli_enable, template_root};
        let root = template_root(cdir, crate::mode3::Mode3Runtime::Hermes, "helper").unwrap();
        for (rel, text) in [
            ("SOUL.md", "calm\n"),
            ("config.yaml", "terminal:\n  env_passthrough: []\n"),
            (
                "skills/research/arxiv/SKILL.md",
                "---\nname: arxiv\n---\nSearch.\n",
            ),
        ] {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        let mut out = Vec::new();
        assert!(cli_enable(cdir, "helper", None, true, &mut std::io::empty(), &mut out).unwrap());
    }

    /// The card's Mode 3 entry exists for an agent only with all of: the
    /// Hermes or OpenClaw runtime, `[mode2]`, the agent's sandbox, and its
    /// template (for that runtime) enabled and unchanged. Each one missing
    /// leaves the agent out.
    #[cfg(unix)]
    #[test]
    fn mode3_sandboxes_lists_only_agents_that_are_fully_set_up() {
        let dir = tempfile::tempdir().unwrap();
        let cdir = dir.path().join("connector");
        let cfg = |runtime, mode2, sandbox| {
            ConnectorConfig::parse(&mode3_toml(runtime, mode2, sandbox)).unwrap()
        };
        let on = cfg(HERMES, true, true);
        // No template yet (B has not run `agent mode3 enable`).
        assert!(mode3_sandboxes(&on, &cdir).is_empty());
        enable_template(&cdir);
        let got = mode3_sandboxes(&on, &cdir);
        assert_eq!(got.len(), 1);
        assert_eq!(got["helper"], on.agents[0].mode3.as_ref().unwrap().sandbox);
        // Its template skill runs in mode3, for the card.
        let runs = skill_runs_in(&on, &cdir, &BTreeMap::new()).unwrap();
        assert!(runs["helper"].values().any(|w| w == &["mode3"]), "{runs:?}");

        // Each requirement missing: nothing.
        assert!(mode3_sandboxes(&cfg(HERMES, true, false), &cdir).is_empty());
        assert!(mode3_sandboxes(&cfg(HERMES, false, true), &cdir).is_empty());
        // A Hermes template under an OpenClaw connector: not served.
        assert!(mode3_sandboxes(&cfg(OPENCLAW, true, true), &cdir).is_empty());
        let fake = "[runtime]\nkind = \"fake\"\n";
        assert!(mode3_sandboxes(&cfg(fake, true, true), &cdir).is_empty());

        // The template changed since B approved it: withdrawn.
        let root = crate::mode3::template::template_root(
            &cdir,
            crate::mode3::Mode3Runtime::Hermes,
            "helper",
        )
        .unwrap();
        std::fs::write(root.join("SOUL.md"), "changed\n").unwrap();
        assert!(mode3_sandboxes(&on, &cdir).is_empty());
        std::fs::write(root.join("SOUL.md"), "calm\n").unwrap();
        assert_eq!(mode3_sandboxes(&on, &cdir).len(), 1);
        // Disabled: withdrawn.
        let mut out = Vec::new();
        crate::mode3::template::cli_disable(&cdir, "helper", &mut out).unwrap();
        assert!(mode3_sandboxes(&on, &cdir).is_empty());
    }

    #[test]
    fn the_mode3_call_limits_are_read_and_checked() {
        let d = Mode3Config::default();
        assert_eq!(d.call_limits(), crate::mode3::CallLimits::DEFAULT);
        assert_eq!((d.call_timeout_s, d.call_output_bytes), (600, 64 << 20));
        let cfg = ConnectorConfig::parse(&format!(
            "{EXAMPLE}\n[mode3]\ncall_timeout_s = 120\ncall_output_bytes = 1048576\n"
        ))
        .unwrap();
        assert_eq!(
            cfg.mode3.call_limits(),
            crate::mode3::CallLimits {
                call_timeout_s: 120,
                call_output_bytes: 1 << 20,
            }
        );
        // The other limits keep their defaults.
        assert_eq!(cfg.mode3.max_concurrent, 2);
        assert_eq!(
            cfg.mode3.max_stream_bytes,
            crate::mode3::DEFAULT_MAX_STREAM_BYTES
        );
        for bad in [
            "call_timeout_s = 0",
            "call_timeout_s = 86401",
            "call_output_bytes = 1023",
            "call_output_bytes = 1073741825",
        ] {
            let e = ConnectorConfig::parse(&format!("{EXAMPLE}\n[mode3]\n{bad}\n")).unwrap_err();
            assert!(e.to_string().contains("[mode3]"), "{bad}: {e}");
        }
    }

    /// `grant issue --mode 3`: accepted only where the connector serves
    /// mode 3, never a default, and the grant round-trips with what the
    /// spec gives it (the optional `mode3.max_keep_s`).
    #[test]
    fn a_grant_names_mode_3_only_when_asked_and_served() {
        let c = ConnectorConfig::parse(EXAMPLE).unwrap();
        let draft = |offered: &'static [Mode]| GrantDraft {
            agents: &c.agents,
            offered_modes: offered,
            provider: batonly_core::crypto::DeviceKey::from_seed(&[1; 32]).device_id(),
            requester: dev(2),
            grant_id: crate::ids::new_id().parse().unwrap(),
            revision: 1,
            now: Timestamp::now(),
            starter_key_bound: false,
        };
        let key = batonly_core::crypto::DeviceKey::from_seed(&[1; 32]);
        let with3: &[Mode] = &[Mode::APaysTokens, Mode::AHostsExecution];
        let spec = |modes: &[u64], keep: Option<u64>| GrantSpec {
            modes: modes.to_vec(),
            spend_usd: Some("0.10".into()),
            mode3_max_keep_s: keep,
            ..GrantSpec::default()
        };
        let modes = |g: &Grant| g.agents[0].modes.clone();

        // Asked and served: mode 3 alone, and beside mode 2.
        let g = spec(&[3], None).to_grant(&draft(with3)).unwrap();
        assert_eq!(modes(&g), [Mode::AHostsExecution]);
        assert_eq!(g.agents[0].default_mode, Mode::AHostsExecution);
        assert!(g.mode2.is_none() && g.mode3.is_none());
        let g = spec(&[2, 3], Some(600)).to_grant(&draft(with3)).unwrap();
        assert_eq!(modes(&g), [Mode::APaysTokens, Mode::AHostsExecution]);
        assert_eq!(
            g.mode3,
            Some(batonly_core::grant::Mode3 { max_keep_s: 600 })
        );
        assert!(g.mode2.is_some());
        // Signed, sent and read back: the same grant.
        let signed = g.sign(key.signing_key()).unwrap();
        let back = Grant::verify(&signed.to_value(), &signed.provider).unwrap();
        assert_eq!(back, signed);
        assert_eq!(
            back.to_value()["mode3"],
            serde_json::json!({"max_keep_s": 600})
        );
        // `0`: no kept sandbox, and it is written.
        let g = spec(&[3], Some(0)).to_grant(&draft(with3)).unwrap();
        assert_eq!(g.to_value()["mode3"], serde_json::json!({"max_keep_s": 0}));

        // Never a default: no `--mode` gives what was served before.
        let g = spec(&[], None).to_grant(&draft(with3)).unwrap();
        assert_eq!(modes(&g), [Mode::APaysTokens]);
        assert!(g.mode3.is_none());

        // Not served (OpenClaw, no template, no sandbox, no [mode2]).
        for offered in [&[Mode::BHosts][..], &[Mode::APaysTokens]] {
            let offered: &'static [Mode] = Vec::leak(offered.to_vec());
            let e = spec(&[3], None).to_grant(&draft(offered)).unwrap_err();
            assert_eq!(e.0, MODE3_NOT_SERVED);
            let e = spec(&[offered[0].number(), 3], None)
                .to_grant(&draft(offered))
                .unwrap_err();
            assert_eq!(e.0, MODE3_NOT_SERVED);
        }
        // Mode 1 with mode 3 on a connector that serves 2 and 3: the
        // existing answer for mode 1.
        let e = spec(&[1, 3], None).to_grant(&draft(with3)).unwrap_err();
        assert!(e.0.contains("serves mode 2 only"), "{e}");

        // The keep limit: only with mode 3, and within a day.
        let e = spec(&[2], Some(600)).to_grant(&draft(with3)).unwrap_err();
        assert!(e.0.contains("--max-keep-s"), "{e}");
        let e = spec(&[3], Some(86_401))
            .to_grant(&draft(with3))
            .unwrap_err();
        assert!(e.0.contains("0 to 86400"), "{e}");
        // A cap no key can be minted under admits no mode 3 task either.
        let mut tiny = spec(&[3], None);
        tiny.spend_usd = Some("0.0000001".into());
        let e = tiny.to_grant(&draft(with3)).unwrap_err();
        assert!(e.0.contains("too small for any mode 3 task"), "{e}");
    }
    // ---- 12q PR C: starter in the grant tooling ----

    fn starter_draft(c: &ConnectorConfig, bound: bool) -> GrantDraft<'_> {
        GrantDraft {
            agents: &c.agents,
            offered_modes: &[Mode::BHosts, Mode::APaysTokens, Mode::AHostsExecution],
            provider: dev(1),
            requester: dev(2),
            grant_id: crate::ids::new_id().parse().unwrap(),
            revision: 1,
            now: Timestamp::now(),
            starter_key_bound: bound,
        }
    }

    fn ask(tasks: Option<u64>, spend: Option<&str>) -> StarterAsk {
        StarterAsk {
            tasks,
            spend_usd: spend.map(str::to_owned),
        }
    }

    fn modes_of(ns: &[u64]) -> Vec<Mode> {
        ns.iter().map(|n| Mode::try_from(*n).unwrap()).collect()
    }

    /// The one validation function, table-driven: a bad shape per code, the
    /// order of the checks, the defaults, and "0 is none".
    #[test]
    fn the_starter_validation_table() {
        use starter_code::{KEY_MISSING, NEEDS_A_PAID, OUT_OF_RANGE};
        let code = |a: &StarterAsk, m: &[u64], bound: bool| {
            validate_starter(a, &modes_of(m), bound).map_err(|r| r.code)
        };
        let ok = |t: u64, usd: &str| {
            Ok(Some(AgentStarter {
                tasks: t,
                spend_usd: usd.parse().unwrap(),
            }))
        };
        // Only mode 2 alone, or with mode 3, may offer starter tasks.
        for m in [&[2][..], &[2, 3]] {
            assert_eq!(code(&ask(None, None), m, true), ok(3, "0.25"), "{m:?}");
        }
        for m in [&[1][..], &[1, 3], &[3], &[1, 2], &[1, 2, 3], &[]] {
            assert_eq!(code(&ask(None, None), m, true), Err(NEEDS_A_PAID), "{m:?}");
        }
        // The defaults fill what is left out; numbers given are kept.
        assert_eq!(code(&ask(Some(5), None), &[2], true), ok(5, "0.25"));
        assert_eq!(code(&ask(None, Some("1.5")), &[2], true), ok(3, "1.5"));
        assert_eq!(
            code(&ask(Some(100), Some("0.000001")), &[2], true),
            ok(100, "0.000001")
        );
        // Out of range: over the maximum, zero or malformed spend.
        for bad in [
            ask(Some(101), None),
            ask(Some(u64::MAX), None),
            ask(None, Some("0")),
            ask(None, Some("0.000")),
            ask(None, Some("")),
            ask(None, Some("-1")),
            ask(None, Some("1e3")),
            ask(None, Some("$1")),
            ask(None, Some("0.1234567890123")),
        ] {
            assert_eq!(code(&bad, &[2], true), Err(OUT_OF_RANGE), "{bad:?}");
        }
        // The bound key, not the parsed setting.
        assert_eq!(code(&ask(None, None), &[2], false), Err(KEY_MISSING));
        // Checked in this order: modes, then range, then the key.
        assert_eq!(code(&ask(Some(101), None), &[1], false), Err(NEEDS_A_PAID));
        assert_eq!(code(&ask(Some(101), None), &[2], false), Err(OUT_OF_RANGE));
        // A spend that is given is checked even for 0 tasks.
        assert_eq!(
            code(&ask(Some(0), Some("junk")), &[2], true),
            Err(OUT_OF_RANGE)
        );
        assert_eq!(
            code(&ask(Some(0), Some("0")), &[1], true),
            Err(OUT_OF_RANGE)
        );
        // 0 tasks is none, on any agent, bound key or not.
        for m in [&[1][..], &[2], &[3]] {
            assert_eq!(code(&ask(Some(0), None), m, false), Ok(None), "{m:?}");
        }
    }

    /// Through `to_grant`: each bad shape is refused with its code and
    /// nothing is built; the defaults and the per-agent override apply.
    #[test]
    #[allow(clippy::many_single_char_names)]
    fn a_grant_spec_with_starter_is_built_or_refused_with_a_code() {
        let c = ConnectorConfig::parse(&format!(
            "{EXAMPLE}\n[[agents]]\nid = \"writer\"\nskills = [{{ id = \"summarise\" }}]\n"
        ))
        .unwrap();
        let spec = |modes: &[u64], starter: Option<StarterAsk>| GrantSpec {
            modes: modes.to_vec(),
            starter,
            ..GrantSpec::default()
        };
        let coded = |s: &GrantSpec, d: &GrantDraft<'_>| s.to_grant_coded(d).map_err(|(_, c)| c);
        let d = starter_draft(&c, true);
        // Mode 1 at a connector that serves 1 and 3 only.
        let only13 = GrantDraft {
            offered_modes: &[Mode::BHosts, Mode::AHostsExecution],
            ..d.clone()
        };
        for m in [&[1][..], &[1, 3], &[3]] {
            let e = coded(&spec(m, Some(StarterAsk::default())), &only13);
            assert_eq!(e.unwrap_err(), Some("starter_needs_a_paid"), "{m:?}");
        }
        // Mode 2 builds, with the defaults, on every shared agent.
        let g = spec(&[2], Some(StarterAsk::default()))
            .to_grant(&d)
            .unwrap();
        for a in &g.agents {
            let s = a.starter_policy().unwrap();
            assert_eq!((s.tasks, s.spend_usd.to_string()), (3, "0.25".to_owned()));
        }
        let g = spec(&[2, 3], Some(ask(Some(7), Some("0.5"))))
            .to_grant(&d)
            .unwrap();
        assert_eq!(g.agents[0].starter_policy().unwrap().tasks, 7);
        // No ask: no starter.
        assert!(
            spec(&[2], None).to_grant(&d).unwrap().agents[0]
                .starter_raw()
                .is_none()
        );
        // Out of range and no key.
        let e = coded(&spec(&[2], Some(ask(Some(101), None))), &d);
        assert_eq!(e.unwrap_err(), Some("starter_out_of_range"));
        let e = coded(
            &spec(&[2], Some(StarterAsk::default())),
            &starter_draft(&c, false),
        );
        assert_eq!(e.unwrap_err(), Some("starter_key_missing"));
        // `tasks` 0 asks for none, and needs no key.
        let g = spec(&[2], Some(ask(Some(0), None)))
            .to_grant(&starter_draft(&c, false))
            .unwrap();
        assert!(g.agents[0].starter_raw().is_none());
        // An agent's own ask replaces the grant-wide one; an ask for an
        // agent the grant does not share is refused.
        let mixed = GrantSpec {
            agent_starter: [("writer".to_owned(), ask(Some(1), Some("0.10")))].into(),
            ..spec(&[2], Some(ask(Some(4), None)))
        };
        let g = mixed.to_grant(&d).unwrap();
        assert_eq!(
            g.agent("research").unwrap().starter_policy().unwrap().tasks,
            4
        );
        let w = g.agent("writer").unwrap().starter_policy().unwrap();
        assert_eq!((w.tasks, w.spend_usd.to_string()), (1, "0.10".to_owned()));
        let stray = GrantSpec {
            agents: vec!["research".into()],
            agent_starter: [("writer".to_owned(), StarterAsk::default())].into(),
            ..spec(&[2], None)
        };
        assert!(stray.to_grant(&d).unwrap_err().0.contains("not shared"));
    }

    /// A re-issue keeps the stored `starter`, never adds one, and drops (not
    /// refuses) a kept one when the agent no longer fits (spec § 4.5).
    #[test]
    fn a_kept_starter_is_kept_dropped_and_never_added() {
        let c = ConnectorConfig::parse(EXAMPLE).unwrap();
        let kept = AgentStarter {
            tasks: 3,
            spend_usd: "0.25".parse().unwrap(),
        };
        let spec = |modes: &[u64], with: bool| GrantSpec {
            modes: modes.to_vec(),
            kept_starter: if with {
                [("research".to_owned(), kept.clone())].into()
            } else {
                BTreeMap::new()
            },
            ..GrantSpec::default()
        };
        let no_key = starter_draft(&c, false);
        // Kept as it was, with no key needed (it was not asked for now).
        let g = spec(&[2], true).to_grant(&no_key).unwrap();
        assert_eq!(g.agents[0].starter_raw(), Some(&kept));
        // Modes now include 1 (or lack 2): dropped, the re-issue succeeds.
        let only13 = GrantDraft {
            offered_modes: &[Mode::BHosts, Mode::AHostsExecution],
            ..no_key.clone()
        };
        for m in [&[1][..], &[1, 3], &[3]] {
            let g = spec(m, true).to_grant(&only13).unwrap();
            assert!(g.agents[0].starter_raw().is_none(), "{m:?}");
        }
        // Never added to an agent that had none.
        assert!(
            spec(&[2], false).to_grant(&no_key).unwrap().agents[0]
                .starter_raw()
                .is_none()
        );
        // The ledger's allowance is the grant's; the kept value is not
        // re-read from anywhere else, and an unknown agent's is ignored.
        let stale = GrantSpec {
            kept_starter: [("gone".to_owned(), kept)].into(),
            modes: vec![2],
            ..GrantSpec::default()
        };
        assert!(
            stale.to_grant(&no_key).unwrap().agents[0]
                .starter_raw()
                .is_none()
        );
    }

    /// What B could pay: the sum over agents of tasks at their caps, and
    /// the daily budget; nothing without a starter policy.
    #[test]
    fn the_starter_exposure_of_a_grant() {
        let c = ConnectorConfig::parse(EXAMPLE).unwrap();
        let budget: batonly_core::types::Usd = "2.00".parse().unwrap();
        let none = GrantSpec {
            modes: vec![2],
            ..GrantSpec::default()
        }
        .to_grant(&starter_draft(&c, true))
        .unwrap();
        assert_eq!(starter_exposure(&none, &budget), None);
        let g = GrantSpec {
            modes: vec![2],
            starter: Some(StarterAsk::default()),
            ..GrantSpec::default()
        }
        .to_grant(&starter_draft(&c, true))
        .unwrap();
        assert_eq!(
            starter_exposure(&g, &budget),
            Some(StarterExposure {
                per_person_usd: "0.75".into(),
                daily_budget_usd: "2.00".into()
            })
        );
        // A starter field on an agent that allows mode 1 does not count.
        let mut m1 = none.clone();
        m1.agents[0] = m1.agents[0].clone().with_starter(Some(AgentStarter {
            tasks: 3,
            spend_usd: "0.25".parse().unwrap(),
        }));
        m1.agents[0].modes = vec![Mode::BHosts, Mode::APaysTokens];
        assert_eq!(starter_exposure(&m1, &budget), None);
    }

    /// The spec's JSON shapes: `starter` as the control API takes it.
    #[test]
    fn the_starter_ask_has_the_control_api_shape() {
        let s: GrantSpec = serde_json::from_value(
            serde_json::json!({"starter": {"tasks": 3, "spend_usd": "0.25"}}),
        )
        .unwrap();
        assert_eq!(s.starter, Some(ask(Some(3), Some("0.25"))));
        let s: GrantSpec = serde_json::from_value(serde_json::json!({"starter": {}})).unwrap();
        assert_eq!(s.starter, Some(StarterAsk::default()));
        let s: GrantSpec = serde_json::from_value(serde_json::json!({"starter": null})).unwrap();
        assert_eq!(s.starter, None);
        assert!(
            serde_json::from_value::<GrantSpec>(
                serde_json::json!({"starter": {"tasks": 3, "extra": 1}})
            )
            .is_err()
        );
        // Nothing of it is written when it is not used.
        let v = serde_json::to_value(GrantSpec::default()).unwrap();
        assert!(v.get("starter").is_none() && v.get("kept_starter").is_none());
    }
    /// `neutral_alias`, the glue that decides between starting without an
    /// alias and stopping (#395): `auto` that finds no place only warns; an
    /// explicit place that does not work, and a swapped alias in any
    /// setting, stop the start; `off` makes nothing.
    #[cfg(unix)]
    #[test]
    fn neutral_alias_falls_back_only_for_auto() {
        use crate::neutral_path::NeutralSetting;
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        let data = root.join("data");
        std::fs::create_dir(&data).unwrap();
        let place = root.join("place");
        std::fs::create_dir(&place).unwrap();
        std::fs::set_permissions(&place, std::fs::Permissions::from_mode(0o700)).unwrap();
        let gone = root.join("no-such-data-dir");
        // Off: nothing, for any directory.
        assert_eq!(neutral_alias(&NeutralSetting::Off, &gone).unwrap(), None);
        // Auto, no place works (the data directory is missing): a warning,
        // and the real path.
        assert_eq!(neutral_alias(&NeutralSetting::Auto, &gone).unwrap(), None);
        // The same failure for an explicit place stops the start.
        let link = place.join("alias");
        let explicit = NeutralSetting::Path(link.clone());
        let e = neutral_alias(&explicit, &gone).unwrap_err();
        assert!(e.0.contains("neutral path"), "{e}");
        // An explicit place that works.
        let alias = neutral_alias(&explicit, &data).unwrap().unwrap();
        assert_eq!(alias.link(), link);
        // A swapped alias stops the start, explicit.
        let other = root.join("other");
        std::fs::create_dir(&other).unwrap();
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&other, &link).unwrap();
        assert!(neutral_alias(&explicit, &data).is_err());
    }

    // ---- 12c 6a2 B5g: the OpenClaw copies' builder inputs ----

    /// The TOML of a one-agent OpenClaw connector served with a copy per
    /// requester (`config_path` as given), paid by B's Mode 1 model.
    fn openclaw_copies_text(config_path: &str) -> String {
        EXAMPLE
            .replace(
                "kind = \"fake\"\nreply = \"hello\"",
                &format!(
                    "kind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:18789\"\nconfig_path = \"{config_path}\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\nbase_url = \"https://models.example/v1\"\napi_key_env = \"OPENROUTER_API_KEY\"\n"
                ),
            )
            .replace("id = \"research\"\n", "id = \"research\"\nisolation = \"per_requester\"\n")
    }

    /// A one-agent OpenClaw connector served with a copy per requester.
    /// Parsed with the checks, so Windows refuses it (use
    /// [`ConnectorConfig::parse_unchecked`] there).
    fn openclaw_copies_cfg(config_path: &str) -> ConnectorConfig {
        ConnectorConfig::parse(&openclaw_copies_text(config_path)).unwrap()
    }

    fn grant_naming(agents: &[&str], skills: &[(&str, SkillPolicy)]) -> Grant {
        let mut c = ConnectorConfig::parse(EXAMPLE).unwrap();
        c.agents = agents
            .iter()
            .map(|id| AgentSpec {
                id: (*id).to_owned(),
                ..c.agents[0].clone()
            })
            .collect();
        let draft = GrantDraft {
            agents: &c.agents,
            offered_modes: &[Mode::BHosts],
            provider: dev(1),
            requester: dev(2),
            grant_id: crate::ids::new_id().parse().unwrap(),
            revision: 1,
            now: "2026-11-15T00:00:00Z".parse().unwrap(),
            starter_key_bound: false,
        };
        GrantSpec {
            agents: agents.iter().map(|a| (*a).to_owned()).collect(),
            skills: skills.iter().map(|(k, p)| ((*k).to_owned(), *p)).collect(),
            ..GrantSpec::default()
        }
        .to_grant(&draft)
        .unwrap()
    }

    /// D26: a requester whose grant names a copy's agent is given no peer
    /// on the shared adapter; a grant on shared agents only keeps its peer;
    /// a grant naming both is left out whole (fail closed).
    #[test]
    fn peers_on_shared_agents_leave_out_every_grant_on_a_copys_agent() {
        let live = vec![
            (dev(11), grant_naming(&["research"], &[])),
            (dev(12), grant_naming(&["other"], &[])),
            (dev(13), grant_naming(&["research", "other"], &[])),
        ];
        let per = vec!["research".to_owned()];
        assert_eq!(
            super::super::peers_on_shared_agents(&live, &per),
            [dev(12)],
            "only the grant on a shared agent keeps a peer"
        );
        // No copies: every live grant keeps its peer, as before.
        assert_eq!(
            super::super::peers_on_shared_agents(&live, &[]),
            [dev(11), dev(12), dev(13)]
        );
    }

    /// A copy carries the approved, loaded skills its grant does not
    /// refuse, pinned by hash without the `sha256:` prefix.
    #[test]
    #[allow(clippy::assert_is_empty)]
    fn a_copy_carries_the_skills_its_grant_does_not_refuse() {
        let skill = |n: &str, h: &str| crate::shared_skills::SharedSkill {
            name: n.to_owned(),
            description: String::new(),
            text: String::new(),
            sha256: format!("sha256:{h}"),
        };
        let loaded: BTreeMap<String, Vec<_>> = [(
            "research".to_owned(),
            vec![
                skill("summarise", &"ab".repeat(32)),
                skill("send-email", &"cd".repeat(32)),
            ],
        )]
        .into();
        let f = skills_for(&loaded);
        let g = grant_naming(
            &["research"],
            &[
                ("summarise", SkillPolicy::Auto),
                ("send-email", SkillPolicy::Never),
            ],
        );
        let got = f("research", &g);
        assert_eq!(
            got.skills,
            [crate::instances::SkillPin {
                name: "summarise".into(),
                sha256: "ab".repeat(32),
            }]
        );
        // An agent with no loaded skills, or one the grant does not name.
        assert!(f("other", &g).skills.is_empty());
        assert!(
            f("research", &grant_naming(&["other"], &[]))
                .skills
                .is_empty()
        );
    }

    /// #44: a copy carries only the skills the grant itself names as `auto`
    /// or `ask`. A skill the grant leaves out is not carried whatever its
    /// `default_skill_policy` (`never` or `ask`), and one it marks `never`
    /// is not carried either.
    #[test]
    fn a_copy_carries_only_skills_the_grant_names() {
        let skill = |n: &str, h: &str| crate::shared_skills::SharedSkill {
            name: n.to_owned(),
            description: String::new(),
            text: String::new(),
            sha256: format!("sha256:{h}"),
        };
        let loaded: BTreeMap<String, Vec<_>> = [(
            "research".to_owned(),
            vec![
                skill("old", &"11".repeat(32)),
                skill("ask", &"22".repeat(32)),
                skill("new", &"33".repeat(32)),
                skill("never", &"44".repeat(32)),
            ],
        )]
        .into();
        let f = skills_for(&loaded);
        let cfg = ConnectorConfig::parse(
            "[runtime]\nkind = \"fake\"\n[[agents]]\nid = \"research\"\nskills = [{ id = \"old\" }, { id = \"ask\" }, { id = \"never\" }]\n",
        )
        .unwrap();
        let make = |default: SkillPolicy| {
            let draft = GrantDraft {
                agents: &cfg.agents,
                offered_modes: &[Mode::BHosts],
                provider: dev(1),
                requester: dev(2),
                grant_id: crate::ids::new_id().parse().unwrap(),
                revision: 1,
                now: Timestamp::now(),
                starter_key_bound: false,
            };
            GrantSpec {
                agents: vec!["research".into()],
                skills: [
                    ("old".to_owned(), SkillPolicy::Auto),
                    ("ask".to_owned(), SkillPolicy::Ask),
                    ("never".to_owned(), SkillPolicy::Never),
                ]
                .into(),
                default_skill_policy: default,
                ..GrantSpec::default()
            }
            .to_grant(&draft)
            .unwrap()
        };
        // An unlisted skill would take this default; it is still not
        // carried (explicit-only: a later switch-on never reaches this
        // grant's copy).
        let g = make(SkillPolicy::Ask);
        let got: Vec<String> = f("research", &g)
            .skills
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(got, ["ask", "old"]);
        // With the default `never`, the unlisted skill is left out too.
        let g = make(SkillPolicy::Never);
        let got: Vec<String> = f("research", &g)
            .skills
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(got, ["ask", "old"]);
    }

    /// #44: on a shared agent (one workspace or SOUL.md for every friend)
    /// a skill any active Mode 1/2 grant leaves out (explicit `never`, or an
    /// unlisted skill whose default is `never` or `ask`) is not loaded at
    /// all; an explicit `ask` stays loaded and waits. With an auto grant (no
    /// holder) it loads; when the old grant has ended it loads for the new
    /// grant; a per-requester agent and `multiple_requesters` are left to
    /// their own rules.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn a_shared_agent_does_not_load_a_skill_a_live_grant_holds_back() {
        let t = tempfile::tempdir().unwrap();
        for n in ["old", "new"] {
            let d = crate::shared_skills::source_dir(t.path(), "research")
                .unwrap()
                .join(n);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(
                d.join("SKILL.md"),
                format!("---\nname: {n}\ndescription: {n} line\n---\nDo {n}.\n"),
            )
            .unwrap();
        }
        let mut out = Vec::new();
        crate::shared_skills::cli_approve(
            t.path(),
            "research",
            true,
            &mut std::io::empty(),
            &mut out,
        )
        .unwrap();
        let cfg_of = |extra: &str, agent_extra: &str| {
            ConnectorConfig::parse_unchecked(&format!(
                "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:1\"\n{extra}[[agents]]\nid = \"research\"\n{agent_extra}skills = [{{ id = \"old\" }}, {{ id = \"new\" }}]\n"
            ))
            .unwrap()
        };
        let make = |cfg: &ConnectorConfig, skills: &[(&str, SkillPolicy)], default: SkillPolicy| {
            let now = Timestamp::now();
            let draft = GrantDraft {
                agents: &cfg.agents,
                offered_modes: &[Mode::BHosts],
                provider: dev(1),
                requester: dev(2),
                grant_id: crate::ids::new_id().parse().unwrap(),
                revision: 1,
                now,
                starter_key_bound: false,
            };
            let mut spec = GrantSpec {
                agents: vec!["research".into()],
                skills: skills.iter().map(|(k, p)| ((*k).to_owned(), *p)).collect(),
                default_skill_policy: default,
                ..GrantSpec::default()
            };
            if spec.modes.is_empty() {
                spec.modes = vec![1];
            }
            let mut g = spec.to_grant(&draft).unwrap();
            // An old grant issued before `new` was listed omits it (the
            // configured skills `to_grant` fills in are `ask` today); keep
            // only what this test's grant named.
            let named: BTreeSet<&str> = skills.iter().map(|(k, _)| *k).collect();
            g.agents[0].skills.retain(|k, _| named.contains(k.as_str()));
            g
        };
        let names = |cfg: &ConnectorConfig, live: &[(DeviceId, Grant)], now: Timestamp| {
            let mut v: Vec<String> = load_all_shared_skills_for_start(cfg, t.path(), live, now)
                .unwrap()["research"]
                .iter()
                .map(|s| s.name.clone())
                .collect();
            v.sort();
            v
        };
        let cfg = cfg_of("", "");
        let now = Timestamp::now();
        // Old grant omits `new`: default never holds it back.
        let old_never = make(&cfg, &[("old", SkillPolicy::Auto)], SkillPolicy::Never);
        assert_eq!(names(&cfg, &[(dev(2), old_never.clone())], now), ["old"]);
        // An old grant whose silent default is ask also holds it back.
        let old_ask_default = make(&cfg, &[("old", SkillPolicy::Auto)], SkillPolicy::Ask);
        assert_eq!(names(&cfg, &[(dev(2), old_ask_default)], now), ["old"]);
        // An explicit ask on the new skill keeps it loaded: that friend's
        // cards wait for the owner as before (explicit ask is honoured).
        let old_ask = make(
            &cfg,
            &[("old", SkillPolicy::Auto), ("new", SkillPolicy::Ask)],
            SkillPolicy::Never,
        );
        assert_eq!(names(&cfg, &[(dev(2), old_ask)], now), ["new", "old"]);
        // A new grant naming both switched-on cards auto: loads both.
        let new_auto = make(
            &cfg,
            &[("old", SkillPolicy::Auto), ("new", SkillPolicy::Auto)],
            SkillPolicy::Never,
        );
        assert_eq!(
            names(&cfg, &[(dev(2), new_auto.clone())], now),
            ["new", "old"]
        );
        // While the old grant is still active, it still holds `new` back
        // even beside the new auto grant.
        let old_live = make(&cfg, &[("old", SkillPolicy::Auto)], SkillPolicy::Never);
        assert_eq!(
            names(
                &cfg,
                &[(dev(2), old_live.clone()), (dev(3), new_auto.clone())],
                now
            ),
            ["old"]
        );
        // The old grant ends (revoked or expired): the new grant loads it.
        let mut ended = old_live.clone();
        ended.status = GrantStatus::Revoked;
        assert_eq!(
            names(&cfg, &[(dev(2), ended), (dev(3), new_auto.clone())], now),
            ["new", "old"]
        );
        let mut expired = old_live;
        expired.expires_at = Some(now);
        assert_eq!(
            names(&cfg, &[(dev(2), expired), (dev(3), new_auto.clone())], now),
            ["new", "old"]
        );
        // A per-requester agent's copies choose their own sets (the shared
        // filter is not applied here).
        let per = cfg_of("", "isolation = \"per_requester\"\n");
        let old_for_per = make(&per, &[("old", SkillPolicy::Auto)], SkillPolicy::Never);
        assert_eq!(names(&per, &[(dev(2), old_for_per)], now), ["new", "old"]);
        // A shared agent with `[sharing] multiple_requesters` is out of
        // scope: its behaviour is left as it was.
        let multi = cfg_of("[sharing]\nmultiple_requesters = true\n", "");
        let old_for_multi = make(&multi, &[("old", SkillPolicy::Auto)], SkillPolicy::Never);
        assert_eq!(
            names(&multi, &[(dev(2), old_for_multi)], now),
            ["new", "old"]
        );
    }

    /// The copies' proxies are the connector's bound proxies themselves
    /// (shared, not rebound): a profile added through them is on the bound
    /// proxy, and the model comes from its endpoint. One payer: the other
    /// is absent.
    #[tokio::test]
    async fn the_copies_proxies_are_the_bound_ones() {
        use crate::runtime::openclaw::instances::CopyProxies as _;
        let dir = tempfile::tempdir().unwrap();
        let hm = HermesModel {
            provider: "custom".into(),
            model: "test/model".into(),
            base_url: Some("http://127.0.0.1:9/v1".into()),
            api_key_env: None,
            api_key_file: None,
            friends: false,
        };
        let (proxy, endpoint) = crate::mode2::bind_mode1(
            &hm.model,
            "http://127.0.0.1:9/v1".into(),
            None,
            Some(crate::mode2::Mode1Metering {
                prices: crate::mode2::mode1_prices(&hm),
                connector_dir: dir.path().to_path_buf(),
                friends: false,
            }),
        )
        .await
        .unwrap();
        let proxy = Arc::new(proxy);
        let p = payer_proxies(None, Some((&proxy, &endpoint))).unwrap();
        let (got, model) = p.provider.as_ref().unwrap();
        assert!(Arc::ptr_eq(got, &proxy), "the same proxy, not another");
        assert_eq!(model, "test/model");
        assert!(p.requester.is_none(), "one payer per connector");
        let t = p.target(crate::instances::Payer::Provider).unwrap();
        assert_eq!(t.port, proxy.local_addr().port());
        assert!(p.target(crate::instances::Payer::Requester).is_none());
        // A profile added through the copies' handle is on the bound proxy.
        let id: crate::instances::InstanceId = "rh-req-0123456789ab".parse().unwrap();
        p.add(
            &id,
            crate::instances::Payer::Provider,
            &batonly_proxy::Secret::generate(),
            &batonly_proxy::Secret::generate_probe(),
        )
        .unwrap();
        proxy
            .set_profile_enabled(
                &crate::runtime::openclaw::instances::profile_id(&id).unwrap(),
                true,
            )
            .expect("the bound proxy holds the copy's profile");
        // A payer with no model named is refused, not served half-set.
        let mut nameless = endpoint.clone();
        nameless.model = String::new();
        let e = payer_proxies(None, Some((&proxy, &nameless)))
            .unwrap_err()
            .0;
        assert!(e.contains("mode_not_served"), "{e}");
    }

    /// P6: one runtime serves one kind of agent. The builders use
    /// `agents[0]`, so a `shared` agent beside a copy's agent would run the
    /// shared entry the copies keep unreachable. (`check` also refuses a
    /// second agent for OpenClaw and Hermes; this is the second line.)
    #[test]
    fn mixed_per_requester_and_shared_agents_are_refused_with_a_code() {
        if cfg!(windows) {
            return;
        }
        let mut c = openclaw_copies_cfg("/x/openclaw.json");
        c.check_isolation().unwrap();
        let mut other = c.agents[0].clone();
        other.id = "other".into();
        c.agents.push(other);
        let e = c.check_isolation().unwrap_err().0;
        assert!(e.contains(PER_REQUESTER_MIXED_CODE), "{e}");
        // The same kind on both is not this refusal's business.
        c.isolation.insert("other".into(), Isolation::PerRequester);
        assert!(
            !c.check_isolation()
                .err()
                .is_some_and(|e| e.0.contains(PER_REQUESTER_MIXED_CODE))
        );
        // The fake runtime (tests) may mix.
        let mut f =
            ConnectorConfig::parse(&format!("{EXAMPLE}\n[mode2]\n[[agents]]\nid = \"other\"\n"))
                .unwrap();
        f.isolation
            .insert("research".into(), Isolation::PerRequester);
        assert!(
            !f.check_isolation()
                .err()
                .is_some_and(|e| e.0.contains(PER_REQUESTER_MIXED_CODE))
        );
    }

    /// The model text names whose model it is.
    #[test]
    fn the_model_refusal_names_the_copies_model_for_openclaw() {
        let bad = HermesModel {
            provider: "openrouter".into(),
            model: "openai/gpt-4o:online".into(),
            base_url: None,
            api_key_env: Some("K".into()),
            api_key_file: None,
            friends: false,
        };
        let e = check_hermes_model(&bad, "each person's copy's model")
            .unwrap_err()
            .0;
        assert!(
            e.contains("not allowed for each person's copy's model"),
            "{e}"
        );
        assert!(!e.contains("shared agent"), "{e}");
    }

    /// C16: a key that pays for friends' cards is an OpenRouter key on
    /// Batonly's model; the owner chooses neither the service nor the model.
    #[test]
    fn a_friends_key_is_openrouter_on_batonlys_model() {
        let first = batonly_proxy::friends::FRIENDS_MODELS[0];
        let m = |provider: &str, model: &str| HermesModel {
            provider: provider.into(),
            model: model.into(),
            base_url: (provider == "custom").then(|| "https://example.test/v1".into()),
            api_key_env: Some("K".into()),
            api_key_file: None,
            friends: true,
        };
        check_hermes_model(&m("openrouter", first), "the shared agent's model").unwrap();
        let e = check_hermes_model(&m("custom", first), "the shared agent's model")
            .unwrap_err()
            .0;
        assert!(e.contains("needs provider = \"openrouter\""), "{e}");
        check_hermes_model(
            &m("openrouter", batonly_proxy::friends::FRIENDS_MODELS[1]),
            "the shared agent's model",
        )
        .unwrap();
        let e = check_hermes_model(
            &m("openrouter", "openai/gpt-4o-mini"),
            "the shared agent's model",
        )
        .unwrap_err()
        .0;
        assert!(e.contains(first), "{e}");
        // Read from connector.toml; left out, it is off.
        let parsed: HermesModel = toml::from_str(&format!(
            "provider = \"openrouter\"\nmodel = \"{first}\"\napi_key_env = \"K\"\nfriends = true\n"
        ))
        .unwrap();
        assert!(parsed.friends);
        let parsed: HermesModel =
            toml::from_str("provider = \"openrouter\"\nmodel = \"m\"\napi_key_env = \"K\"\n")
                .unwrap();
        assert!(!parsed.friends);
    }

    /// A `per_requester` agent may not take an id the copies' own names use
    /// (`rh-none`, an `rh-req-*` name, an `rh-slot-*` name, ...): the config
    /// is refused at parse time, through `check_isolation`. A shared agent
    /// with the same id is not this refusal's business.
    #[test]
    fn a_per_requester_agent_with_a_reserved_id_is_refused_at_parse() {
        if cfg!(windows) {
            // Windows refuses every per_requester agent first.
            return;
        }
        let base = openclaw_copies_text("/x/openclaw.json");
        for id in ["rh-none", "rh-req-0123456789ab", "rh-slot-0"] {
            let text = base.replace("id = \"research\"", &format!("id = \"{id}\""));
            let e = ConnectorConfig::parse(&text).unwrap_err().0;
            assert!(
                e.contains("is reserved for per-requester copies") && e.contains(id),
                "{id}: {e}"
            );
            let e = ConnectorConfig::parse_unchecked(&text)
                .unwrap()
                .check_isolation()
                .unwrap_err()
                .0;
            assert!(
                e.contains("is reserved for per-requester copies"),
                "{id}: {e}"
            );
        }
        // An ordinary id still parses.
        ConnectorConfig::parse(&base).unwrap();
    }

    /// Windows refuses a `per_requester` agent when the config is parsed
    /// (the access-list rule); elsewhere the same text parses.
    #[test]
    fn per_requester_parse_is_refused_on_windows_only() {
        for text in [
            openclaw_copies_text("/x/openclaw.json"),
            hermes_copies_text(""),
        ] {
            let r = ConnectorConfig::parse(&text);
            if cfg!(windows) {
                let e = r.unwrap_err().0;
                assert!(e.starts_with(PER_REQUESTER_WINDOWS_STOP), "{e}");
            } else {
                r.unwrap();
            }
        }
    }

    /// The lift (12c 6a2 B5j): OpenClaw and Hermes `per_requester` agents
    /// pass `check_copies_served`; the fake runtime keeps its refusal, and
    /// on Windows OpenClaw and Hermes are still refused by the backstop. The
    /// configs are built without the parse checks (which refuse Windows
    /// first), so the backstop itself runs on Windows.
    #[test]
    fn per_requester_is_served_at_start_for_openclaw_and_hermes_only() {
        let c =
            ConnectorConfig::parse_unchecked(&openclaw_copies_text("/x/openclaw.json")).unwrap();
        let h = ConnectorConfig::parse_unchecked(&hermes_copies_text("")).unwrap();
        assert_eq!(c.per_requester_agents(), ["research"]);
        assert_eq!(h.per_requester_agents(), ["research"]);
        if cfg!(windows) {
            for cfg in [&c, &h] {
                let e = super::super::check_copies_served(cfg).unwrap_err();
                assert!(e.starts_with(PER_REQUESTER_WINDOWS_STOP), "{e}");
            }
            return;
        }
        super::super::check_copies_served(&c).unwrap();
        super::super::check_copies_served(&h).unwrap();
        // No `per_requester` agent: nothing to refuse, whatever the runtime.
        super::super::check_copies_served(&ConnectorConfig::parse(EXAMPLE).unwrap()).unwrap();
        // The fake runtime: still refused, naming the runtime and the code.
        let mut fake = c.clone();
        fake.runtime = RuntimeConfig::Fake {
            reply: Some("hello".into()),
        };
        let e = super::super::check_copies_served(&fake).unwrap_err();
        assert!(
            e.contains("per_requester_not_served") && e.contains("fake"),
            "{e}"
        );
    }

    /// The builder serves copies only for an agent configured for them, and
    /// that agent only with the copies' inputs: neither a copy's agent
    /// without them (a shared adapter would run its entry) nor the inputs
    /// for a shared agent.
    #[tokio::test]
    async fn the_openclaw_builder_takes_the_copies_inputs_only_with_a_copys_agent() {
        if cfg!(windows) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let oc_json = dir.path().join("openclaw.json");
        std::fs::write(&oc_json, "{}").unwrap();
        let inputs = || {
            let payers = Arc::new(crate::runtime::openclaw::instances::PayerProxies::default());
            CopiesInputs {
                proxies: payers.clone(),
                payers,
                settings: crate::instances::InstanceSettings::default(),
                skills: skills_for(&BTreeMap::new()),
                model_keys: Vec::new(),
            }
        };
        let clock: Arc<dyn Clock> = Arc::new(crate::clock::SystemClock);
        let cfg = openclaw_copies_cfg(oc_json.to_str().unwrap());
        let e = build_runtime_for_mode3(
            &cfg,
            dir.path(),
            &[],
            Arc::clone(&clock),
            None,
            None,
            &BTreeMap::new(),
            None,
        )
        .await
        .err()
        .expect("a copy's agent with no inputs")
        .0;
        assert!(e.contains("per_requester_not_served"), "{e}");
        let shared = ConnectorConfig::parse(&EXAMPLE.replace(
            "kind = \"fake\"\nreply = \"hello\"",
            &format!(
                "kind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:18789\"\nconfig_path = \"{}\"\n",
                oc_json.display()
            ),
        ))
        .unwrap();
        let e = build_runtime_for_mode3(
            &shared,
            dir.path(),
            &[],
            clock,
            None,
            None,
            &BTreeMap::new(),
            Some(inputs()),
        )
        .await
        .err()
        .expect("inputs for a shared agent")
        .0;
        assert!(e.contains("agent that is shared"), "{e}");
    }

    // ---- 12c 6a2 B5h: the Hermes copies' builder ----

    /// The TOML of a one-agent Hermes connector served with a copy per
    /// requester, paid by B's Mode 1 model; `runtime` adds lines to
    /// `[runtime]`.
    fn hermes_copies_text(runtime: &str) -> String {
        EXAMPLE
            .replace(
                "kind = \"fake\"\nreply = \"hello\"",
                &format!(
                    "kind = \"hermes\"\n{runtime}\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\nbase_url = \"https://models.example/v1\"\napi_key_env = \"OPENROUTER_API_KEY\"\n"
                ),
            )
            .replace("id = \"research\"\n", "id = \"research\"\nisolation = \"per_requester\"\n")
    }

    /// Sam, 16 Dec: friends' copies on the owner's key run only on the key
    /// box's routing. A copies config whose key is for another endpoint, a
    /// model on the owner's own computer included, does not load; an
    /// OpenRouter key without `friends = true` takes the routing; `[mode2]`
    /// (the requester pays) and a shared agent are not touched.
    #[cfg(unix)]
    #[test]
    fn friends_copies_take_the_key_box_routing_or_do_not_start() {
        let custom = hermes_copies_text("").replace(
            "provider = \"openrouter\"\nmodel = \"m\"\nbase_url = \"https://models.example/v1\"\napi_key_env = \"OPENROUTER_API_KEY\"",
            "provider = \"custom\"\nmodel = \"m\"\nbase_url = \"http://127.0.0.1:11434/v1\"",
        );
        assert!(custom.contains("provider = \"custom\""), "{custom}");
        let e = ConnectorConfig::parse(&custom).unwrap_err().0;
        assert!(e.contains(COPIES_NEED_OPENROUTER), "{e}");
        assert!(e.contains(COPIES_NEED_OPENROUTER_CODE), "{e}");

        let copies = hermes_copies_cfg("");
        let m = copies.mode1_model().unwrap();
        assert!(!m.friends);
        assert!(
            copies.friends_route_on(m),
            "a hand-set OpenRouter key takes the routing"
        );

        let shared = ConnectorConfig::parse(
            &hermes_copies_text("").replace("isolation = \"per_requester\"\n", ""),
        )
        .unwrap();
        assert!(!shared.friends_route_on(shared.mode1_model().unwrap()));
    }

    /// Dee's words (16 Dec) are filled in, and the doctor's fix has a place
    /// for the file's full path.
    #[test]
    fn the_copies_routing_words_are_dees() {
        assert!(COPIES_NEED_OPENROUTER.starts_with("Sharing can't start with this AI key."));
        assert!(COPIES_NEED_OPENROUTER_FIX.contains("{path}"));
        assert!(!COPIES_NEED_OPENROUTER_FIX.contains("api_key ="));
        assert!(COPIES_USE_BATONLY_MODELS.ends_with("Your own use of your agent is not changed."));
    }

    /// A one-agent Hermes connector served with a copy per requester.
    /// Parsed with the checks, so Windows refuses it.
    fn hermes_copies_cfg(runtime: &str) -> ConnectorConfig {
        ConnectorConfig::parse(&hermes_copies_text(runtime)).unwrap()
    }

    /// The copies' inputs over a real bound Mode 1 proxy (what
    /// `run_from_config` hands the builder), with its endpoint.
    async fn bound_inputs(
        dir: &Path,
    ) -> (
        CopiesInputs,
        crate::mode2::ProxyEndpoint,
        Arc<batonly_proxy::Proxy>,
    ) {
        let hm = HermesModel {
            provider: "custom".into(),
            model: "m".into(),
            base_url: Some("http://127.0.0.1:9/v1".into()),
            api_key_env: None,
            api_key_file: None,
            friends: false,
        };
        let (proxy, endpoint) = crate::mode2::bind_mode1(
            "m",
            "http://127.0.0.1:9/v1".into(),
            None,
            Some(crate::mode2::Mode1Metering {
                prices: crate::mode2::mode1_prices(&hm),
                connector_dir: dir.to_path_buf(),
                friends: false,
            }),
        )
        .await
        .unwrap();
        let proxy = Arc::new(proxy);
        let inputs = copies_inputs(
            &hermes_copies_cfg(""),
            None,
            Some((&proxy, &endpoint)),
            &BTreeMap::new(),
            None,
        )
        .unwrap();
        (inputs, endpoint, proxy)
    }

    fn empty_inputs() -> CopiesInputs {
        let payers = Arc::new(crate::runtime::openclaw::instances::PayerProxies::default());
        CopiesInputs {
            proxies: payers.clone(),
            payers,
            settings: crate::instances::InstanceSettings::default(),
            skills: skills_for(&BTreeMap::new()),
            model_keys: Vec::new(),
        }
    }

    /// Copies take their own port at every start, so a fixed `port` with
    /// `per_requester` would be ignored: refused with a stable code (at the
    /// config check, and again by the builder). Without copies, `port`
    /// still works as before.
    #[test]
    fn a_hermes_port_with_per_requester_is_refused_with_a_code() {
        if cfg!(windows) {
            return;
        }
        // `parse` runs the check: it refuses a port itself.
        let line = "port = 19911";
        let e = ConnectorConfig::parse(&EXAMPLE.replace(
            "kind = \"fake\"\nreply = \"hello\"",
            &format!("kind = \"hermes\"\n{line}\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\nbase_url = \"https://models.example/v1\"\napi_key_env = \"OPENROUTER_API_KEY\"\n"),
        ).replace("id = \"research\"\n", "id = \"research\"\nisolation = \"per_requester\"\n"))
        .unwrap_err()
        .0;
        assert!(e.contains(PER_REQUESTER_HERMES_PORT_CODE), "{e}");
        hermes_copies_cfg("").check_isolation().unwrap();
        // A shared Hermes agent keeps its port.
        let shared = ConnectorConfig::parse(&EXAMPLE.replace(
            "kind = \"fake\"\nreply = \"hello\"",
            "kind = \"hermes\"\nport = 19911\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\nbase_url = \"https://models.example/v1\"\napi_key_env = \"OPENROUTER_API_KEY\"\n",
        ))
        .unwrap();
        shared.check_isolation().unwrap();
    }

    /// The Hermes builder serves copies only for a copy's agent and that
    /// agent only with the copies' inputs; a `port`, or a gateway B runs,
    /// is refused with the stable codes before anything is written; and
    /// the release check runs before a home exists (no shared home, no
    /// gateway, for a copy's agent).
    #[tokio::test]
    async fn the_hermes_builder_refuses_what_copies_do_not_serve() {
        if cfg!(windows) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(crate::clock::SystemClock);
        let (bound, endpoint, _proxy) = bound_inputs(dir.path()).await;
        let mode1 = Some(endpoint.clone());
        let build = |cfg: ConnectorConfig, inputs: Option<CopiesInputs>| {
            let (d, c, m1) = (dir.path().to_path_buf(), Arc::clone(&clock), mode1.clone());
            async move {
                build_runtime_for_mode3(
                    &cfg,
                    &d,
                    &[],
                    c,
                    None,
                    m1.as_ref(),
                    &BTreeMap::new(),
                    inputs,
                )
                .await
                .err()
                .expect("refused")
                .0
            }
        };
        let e = build(hermes_copies_cfg(""), None).await;
        assert!(e.contains("per_requester_not_served"), "{e}");
        let shared = ConnectorConfig::parse(&EXAMPLE.replace(
            "kind = \"fake\"\nreply = \"hello\"",
            "kind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\nbase_url = \"https://models.example/v1\"\napi_key_env = \"OPENROUTER_API_KEY\"\n",
        ))
        .unwrap();
        let e = build(shared, Some(empty_inputs())).await;
        assert!(e.contains("agent that is shared"), "{e}");
        // The builder is the second line: `parse` refuses these first.
        let with = |f: &dyn Fn(&mut Option<u16>, &mut bool)| {
            let mut c = hermes_copies_cfg("");
            if let RuntimeConfig::Hermes {
                port,
                manage_gateway,
                ..
            } = &mut c.runtime
            {
                f(port, manage_gateway);
            }
            c
        };
        let e = build(with(&|p, _| *p = Some(19911)), Some(empty_inputs())).await;
        assert!(e.contains(PER_REQUESTER_HERMES_PORT_CODE), "{e}");
        let e = build(with(&|_, m| *m = false), Some(empty_inputs())).await;
        assert!(e.contains(HERMES_SELF_RUN_CODE), "{e}");
        // The release check is the shared build's own: a `hermes` that is
        // not there is refused before anything is written.
        let missing = dir.path().join("no-such-hermes");
        let e = build(
            hermes_copies_cfg(&format!("hermes_bin = \"{}\"", missing.display())),
            Some(bound),
        )
        .await;
        assert!(e.contains("Hermes (research)"), "{e}");
        assert!(
            !dir.path().join("batonly-shared").exists(),
            "no shared home was written for a copy's agent"
        );
    }

    /// What the daemon gets for a copy's Hermes agent: the pool's front (no
    /// shared gateway runs: it is ready with no gateway, and a task sent to
    /// it is refused), the copies' setup labelled `hermes`, and routes that
    /// reach the bound proxy; the settings carry the one resolved binary,
    /// the version gate and B's key for the key scan.
    #[tokio::test]
    async fn the_hermes_copies_are_built_with_a_front_and_no_shared_gateway() {
        use crate::runtime::Readiness;
        if cfg!(windows) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let cdir = std::fs::canonicalize(dir.path()).unwrap();
        let hm = HermesModel {
            provider: "custom".into(),
            model: "test/model".into(),
            base_url: Some("http://127.0.0.1:9/v1".into()),
            api_key_env: None,
            api_key_file: None,
            friends: false,
        };
        let (proxy, endpoint) = crate::mode2::bind_mode1(
            &hm.model,
            "http://127.0.0.1:9/v1".into(),
            None,
            Some(crate::mode2::Mode1Metering {
                prices: crate::mode2::mode1_prices(&hm),
                connector_dir: cdir.clone(),
                friends: false,
            }),
        )
        .await
        .unwrap();
        let proxy = Arc::new(proxy);
        let cfg = hermes_copies_cfg("");
        let key = batonly_proxy::Secret::new("sk-b-key");
        let inputs = copies_inputs(
            &cfg,
            None,
            Some((&proxy, &endpoint)),
            &BTreeMap::new(),
            Some(&key),
        )
        .unwrap();
        let setup = HermesSetup {
            agent: "research",
            connector_dir: &cdir,
            hermes_bin: None,
            port: DEFAULT_HERMES_PORT,
            mode1_file_turns: false,
            manage_gateway: true,
            model: None,
            mode1: None,
            mode2: None,
            supervisor: SupervisorTimings::default(),
            allow_unreviewed_version: true,
            allow_install_env: false,
            shared_skills: &[],
            lookup: None,
            neutral_path: crate::neutral_path::NeutralSetting::Off,
        };
        let release = ReleaseCheck {
            bin: PathBuf::from("/nonexistent/hermes"),
            version: "test".into(),
            install_dir: PathBuf::from("/nonexistent"),
        };
        let clock: Arc<dyn Clock> = Arc::new(crate::clock::SystemClock);
        let icfg = hermes_copies_config(&setup, &release, &inputs, Arc::clone(&clock));
        assert_eq!(icfg.hermes_bin, release.bin, "the one resolved binary");
        assert!(
            icfg.version_gate
                .as_ref()
                .is_some_and(|g| g.allow && !g.allow_install_env)
        );
        assert_eq!(icfg.model_keys.len(), 1);
        let route = icfg.provider.as_ref().expect("B pays: the provider route");
        assert_eq!(
            route.base_url,
            format!("http://127.0.0.1:{}/v1", proxy.local_addr().port())
        );
        assert_eq!(route.model, "test/model");
        assert!(icfg.requester.is_none(), "one payer per connector");
        let facts = crate::runtime::hermes::copy_facts("test", false, clock.now());
        let built = build_hermes_copies(icfg, facts, None, inputs.skills.clone(), None).unwrap();
        assert_eq!(built.setup.runtime_label, "hermes");
        assert!(built.setup.agents.contains("research"));
        assert!(
            matches!(built.front.readiness().await, Readiness::Ready { .. }),
            "ready with no gateway of its own"
        );
        assert_eq!(built.front.info().kind, "hermes");
        assert_eq!(built.front.info().version, "test");
        assert!(
            crate::runtime::hermes::profile::HermesHome::root_for(&cdir, "research")
                .is_ok_and(|r| !r.exists()),
            "no shared home exists"
        );
    }

    /// The facts the copies give are the shared adapter's own: one list of
    /// capabilities for both, and the file limits follow the connector's
    /// payer.
    #[test]
    fn the_copies_facts_are_the_shared_adapters() {
        if cfg!(windows) {
            return;
        }
        let now = crate::clock::SystemClock.now();
        let f = crate::runtime::hermes::copy_facts("v", false, now);
        assert!(f.capabilities.streaming && f.capabilities.may_resume_after_restart);
        assert!(!f.capabilities.push && !f.capabilities.file_parts);
        assert_eq!(
            f.capabilities.max_inline_text_bytes,
            crate::runtime::hermes::DEFAULT_MAX_INLINE_TEXT_BYTES
        );
        let plain = f.file_limits.clone();
        let with_files = crate::runtime::hermes::copy_facts("v", true, now).file_limits;
        assert_ne!(plain, with_files, "Mode 2 takes file turns");
    }

    /// The Hermes arm of the builder, whole (with a stub `hermes` the release
    /// check accepts under the opt-in): it returns the copies' setup and the
    /// pool's front, and writes no shared home and starts no shared gateway
    /// (D33): the shared build (`HermesSetup::build`) would have written
    /// `batonly-shared/hermes/research`.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_hermes_arm_returns_the_front_and_starts_no_shared_gateway() {
        use crate::runtime::Readiness;
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .arg("-C")
                .arg(dir.path().join("src"))
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
        };
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        git(&["init", "-q"]);
        std::fs::write(dir.path().join("src/a.py"), "x = 1\n").unwrap();
        git(&["add", "a.py"]);
        git(&["commit", "-q", "-m", "one"]);
        let bin = dir.path().join("hermes");
        crate::runtime::hermes::write_test_executable(
            &bin,
            &format!(
                "#!/bin/sh\n[ \"$1\" = --version ] || exit 3\ngrep -q 'check: false' \"$HERMES_HOME/config.yaml\" || exit 4\necho 'Hermes Agent vgit.0000000 (2026.9.24) · upstream 0000000000000000000000000000000000000000'\necho 'Install directory: {}'\n",
                dir.path().join("src").display()
            ),
        );
        let cdir = std::fs::canonicalize(dir.path()).unwrap();
        let mut cfg = hermes_copies_cfg("");
        if let RuntimeConfig::Hermes {
            hermes_bin,
            allow_unreviewed_runtime_version,
            ..
        } = &mut cfg.runtime
        {
            *hermes_bin = Some(bin);
            *allow_unreviewed_runtime_version = true;
        }
        let clock: Arc<dyn Clock> = Arc::new(crate::clock::SystemClock);
        let (bound, endpoint, _proxy) = bound_inputs(&cdir).await;
        let built = build_runtime_for_mode3(
            &cfg,
            &cdir,
            &[],
            clock,
            None,
            Some(&endpoint),
            &BTreeMap::new(),
            Some(bound),
        )
        .await
        .unwrap();
        let setup = built.copies.expect("the copies' setup");
        assert_eq!(setup.runtime_label, "hermes");
        assert!(matches!(
            built.adapter.readiness().await,
            Readiness::Ready { .. }
        ));
        assert_eq!(built.adapter.info().kind, "hermes");
        assert!(
            !built.adapter.info().version.is_empty(),
            "the version of the release check"
        );
        assert!(
            !cdir.join("batonly-shared").exists(),
            "no shared home was written, so no shared gateway can start"
        );
    }

    /// B5H-01: a copy's adapter takes no file turns on B's key, so
    /// `mode1_file_turns` with copies and no `[mode2]` is refused (config
    /// check and builder; with `[mode2]` A pays, and file turns run on the
    /// requester's key) with a stable code, and the facts the front advertises are the copy
    /// adapter's own setting ([`crate::runtime::hermes::COPY_MODE1_FILE_TURNS`],
    /// the value the pool builds its adapter with).
    #[tokio::test]
    async fn mode1_file_turns_with_hermes_copies_is_refused_and_not_advertised() {
        if cfg!(windows) {
            return;
        }
        const { assert!(!crate::runtime::hermes::COPY_MODE1_FILE_TURNS) };
        let toml = |files: &str| {
            EXAMPLE
                .replace(
                    "kind = \"fake\"\nreply = \"hello\"",
                    "kind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\nbase_url = \"https://models.example/v1\"\napi_key_env = \"OPENROUTER_API_KEY\"\n",
                )
                .replace("id = \"research\"\n", "id = \"research\"\nisolation = \"per_requester\"\n")
                + files
        };
        let e = ConnectorConfig::parse(&toml("\n[files]\nmode1_file_turns = true\n"))
            .unwrap_err()
            .0;
        assert!(e.contains(PER_REQUESTER_FILE_TURNS_CODE), "{e}");
        // The builder is the second line.
        let mut cfg = hermes_copies_cfg("");
        cfg.files.mode1_file_turns = true;
        let dir = tempfile::tempdir().unwrap();
        let (bound, endpoint, _p) = bound_inputs(dir.path()).await;
        let e = build_runtime_for_mode3(
            &cfg,
            dir.path(),
            &[],
            Arc::new(crate::clock::SystemClock),
            None,
            Some(&endpoint),
            &BTreeMap::new(),
            Some(bound),
        )
        .await
        .err()
        .expect("refused")
        .0;
        assert!(e.contains(PER_REQUESTER_FILE_TURNS_CODE), "{e}");
        // Not advertised in Mode 1: the limits are those of a connector with
        // no file turns.
        let now = crate::clock::SystemClock.now();
        let facts = crate::runtime::hermes::copy_facts("v", false, now).file_limits;
        let none = crate::runtime::files::limits(
            crate::runtime::hermes::COPY_MODE1_FILE_TURNS,
            crate::runtime::hermes::DEFAULT_FILE_TEXT_PER_MESSAGE,
            crate::runtime::hermes::DEFAULT_INLINE_FILE_BYTES,
        );
        assert_eq!(facts, Some(none));
    }

    /// B5H-04: the copies arm refuses what the shared arm refuses: a model
    /// with no Mode 1 endpoint or provider proxy behind it, and no payer at
    /// all.
    #[tokio::test]
    async fn the_hermes_arm_refuses_payers_that_do_not_match_the_model() {
        if cfg!(windows) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (bound, endpoint, _p) = bound_inputs(dir.path()).await;
        let go = |mode1: Option<crate::mode2::ProxyEndpoint>, inputs: CopiesInputs| {
            let d = dir.path().to_path_buf();
            async move {
                build_runtime_for_mode3(
                    &hermes_copies_cfg(""),
                    &d,
                    &[],
                    Arc::new(crate::clock::SystemClock),
                    None,
                    mode1.as_ref(),
                    &BTreeMap::new(),
                    Some(inputs),
                )
                .await
                .err()
                .expect("refused")
                .0
            }
        };
        // A model, no Mode 1 endpoint.
        let e = go(None, bound).await;
        assert!(e.contains("mode_not_served"), "{e}");
        // A model and its endpoint, but no proxy behind it.
        let e = go(Some(endpoint), empty_inputs()).await;
        assert!(e.contains("mode_not_served"), "{e}");
    }

    /// B5H-03: the key the homes are scanned for is the one the proxy was
    /// bound with, passed in; the variable is never read again, so a changed
    /// or vanished variable cannot narrow the scan.
    #[test]
    fn the_key_scan_covers_the_key_the_proxy_was_bound_with() {
        // `isolation = "per_requester"` is refused on Windows until #668.
        if cfg!(windows) {
            return;
        }
        let mut cfg = hermes_copies_cfg("");
        if let RuntimeConfig::Hermes { model: Some(m), .. } = &mut cfg.runtime {
            m.api_key_env = Some("BATONLY_TEST_NO_SUCH_KEY_VARIABLE_B5H".into());
        }
        let bound = batonly_proxy::Secret::new("sk-bound-at-start");
        let i = copies_inputs(&cfg, None, None, &BTreeMap::new(), Some(&bound)).unwrap();
        assert_eq!(i.model_keys, vec![bound], "the bound key, not a re-read");
        let none = copies_inputs(&cfg, None, None, &BTreeMap::new(), None).unwrap();
        assert_eq!(none.model_keys, Vec::<batonly_proxy::Secret>::new());
    }

    /// B5H-04, the Mode 2 side: a `[mode2]` with no requester proxy behind
    /// it is refused; with one it passes the payer check (and goes on to the
    /// release check, which a missing `hermes` then refuses); a copy with no
    /// payer at all is refused.
    #[tokio::test]
    async fn the_hermes_arm_checks_the_mode2_payer_too() {
        if cfg!(windows) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (_, _, proxy) = bound_inputs(dir.path()).await;
        let missing = dir.path().join("no-such-hermes");
        // [mode2] and no [runtime.model]: A pays.
        let mode2_cfg = ConnectorConfig::parse(
            &(EXAMPLE
                .replace(
                    "kind = \"fake\"\nreply = \"hello\"",
                    &format!(
                        "kind = \"hermes\"\nhermes_bin = \"{}\"\n",
                        missing.display()
                    ),
                )
                .replace(
                    "id = \"research\"\n",
                    "id = \"research\"\nisolation = \"per_requester\"\n",
                )
                + "\n[mode2]\nport = 18791\nmodel = \"m\"\n"),
        )
        .unwrap();
        let endpoint = crate::mode2::ProxyEndpoint {
            port: proxy.local_addr().port(),
            profile_token: batonly_proxy::Secret::generate(),
            model: "m".into(),
            probe_secret: batonly_proxy::Secret::generate_probe(),
        };
        let go =
            |cfg: ConnectorConfig, m2: Option<crate::mode2::ProxyEndpoint>, i: CopiesInputs| {
                let d = dir.path().to_path_buf();
                async move {
                    build_runtime_for_mode3(
                        &cfg,
                        &d,
                        &[],
                        Arc::new(crate::clock::SystemClock),
                        m2.as_ref(),
                        None,
                        &BTreeMap::new(),
                        Some(i),
                    )
                    .await
                    .err()
                    .expect("refused")
                    .0
                }
            };
        // No requester proxy behind [mode2] (a provider proxy alone, so the
        // no-payer check is not what refuses).
        let (provider_only, _, _p) = bound_inputs(dir.path()).await;
        let e = go(mode2_cfg.clone(), Some(endpoint.clone()), provider_only).await;
        assert!(e.contains("mode_not_served"), "{e}");
        // With one, the payer check passes: the next refusal is the missing
        // `hermes`.
        let with = copies_inputs(
            &mode2_cfg,
            Some((&proxy, &endpoint)),
            None,
            &BTreeMap::new(),
            None,
        )
        .unwrap();
        assert!(with.payers.requester.is_some());
        let e = go(mode2_cfg, Some(endpoint), with).await;
        assert!(!e.contains("mode_not_served"), "{e}");
        assert!(e.contains("Hermes (research)"), "{e}");
        // No model, no [mode2], no proxy: no payer at all.
        let mut none = hermes_copies_cfg("");
        if let RuntimeConfig::Hermes {
            model, hermes_bin, ..
        } = &mut none.runtime
        {
            *model = None;
            *hermes_bin = Some(missing);
        }
        let e = go(none, None, empty_inputs()).await;
        assert!(e.contains("mode_not_served"), "{e}");
    }
}
