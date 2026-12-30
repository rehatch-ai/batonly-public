//! B's side: `batonly connector` runs the connector daemon, `batonly grant`
//! decides what a paired A may use.
//!
//! ```text
//! batonly connector init [--runtime fake|openclaw|hermes] [--agent ID] [--config-path FILE]
//! batonly connector doctor
//! batonly connector remove-openclaw-settings
//! batonly connector run
//! batonly connector service install [--env NAME] [--no-start] | uninstall | status
//! batonly connector mode3 enable AGENT [--runtime openclaw|hermes] [--full] [--yes] | disable AGENT | status AGENT
//! batonly connector skills approve AGENT [--yes] | status AGENT | revoke AGENT
//! batonly connector pending | approve <task> | deny <task>
//! batonly connector events [--limit N]
//! batonly connector activity [--recent N] [--hours H]
//! batonly connector stop <task> | pause | resume
//! batonly connector relay erase [--yes]
//! batonly grant issue <peer> [--agent ID] [--skill ID=auto|ask|never] ...
//! batonly grant revoke <peer> [--reason TEXT]
//! batonly grant list
//! batonly grant audit <peer|grant-id> [--verify | --raw]
//! ```
//!
//! `connector events` and `grant audit` read the audit logs directly (see
//! [`crate::audit`]).
//!
//! `grant issue` and `grant revoke` go to the running connector through its
//! command queue (`<data dir>/connector/wire.sqlite`): the connector holds
//! the grant, signs it, sends it to A with the Agent Cards and enforces it.
//! The CLI waits for the outcome while the connector runs (and says where
//! the command stands if the wait ends first); when the connector is not
//! running the command stays queued and runs when it starts.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead as _, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use batonly_connector::daemon::config::{GrantDraft, StarterAsk};
use batonly_connector::daemon::{self, AgentSpec, CommandOutcome, CommandState, GrantSpec};
use batonly_core::grant::{AgentGrant, Caps, Grant, GrantStatus, SkillPolicy};
use batonly_core::pairing::PeerRecord;
use batonly_core::types::{DeviceId, Mode, Timestamp};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};

use crate::commands::{clean, clean_line, clean_name, print_json};
use crate::exit;

/// How long the CLI waits, by default, for the running connector to finish
/// a queued command. The connector picks a command up within a fraction of a
/// second, but running it can take a while: a revocation waits for each
/// running task's runtime cancel (up to 10 s each), and a grant may wait for
/// the runtime to load the new peer (a Hermes gateway restart).
pub(crate) const WAIT_SECS: u64 = 120;

/// The format of `connector.toml`, for `--help`.
const CONFIG_HELP: &str = "\
The connector reads <data dir>/connector/connector.toml:

  # relay = \"wss://relay.batonly.ai/v1/ws\"   # default: the relay your peers paired on
  [runtime]
  kind = \"openclaw\"                          # or \"hermes\", or \"fake\" (a stand-in for tests:
                                             # debug builds only, with BATONLY_ALLOW_FAKE_RUNTIME=1)
  gateway_url = \"http://127.0.0.1:18789\"     # openclaw: B's running gateway
  config_path = \"/Users/you/.openclaw/openclaw.json\"  # openclaw: required (or $OPENCLAW_CONFIG_PATH)
  # hermes: hermes_bin, port, and [runtime.model] provider, model, api_key_file or api_key_env;
  # the connector writes the shared home and runs the gateway
  [[agents]]
  id = \"research\"                            # the shared OpenClaw agent or Hermes profile
  name = \"Research assistant\"
  description = \"Reads and summarises.\"
  skills = [{ id = \"summarise\", name = \"Summarise\", description = \"Summarise a text\" }]
  # [caps]
  # default_wall_clock_s = 14400              # a task with no wall-clock cap stops here (4 h)
  # [sharing]
  # multiple_requesters = true                # let a second requester share the agent (and its
                                             # runtime state); default: one requester per agent

`batonly connector init` writes a starting file; `batonly connector doctor` checks it.";

#[derive(Debug, Args)]
pub struct ConnectorArgs {
    /// The device's keys, peers and connector files
    /// [default: `$BATONLY_DATA_DIR`, else ~/.config/batonly-provider
    /// (~/.config/batonly if a connector was set up there earlier)]
    #[arg(long, value_name = "DIR", global = true)]
    pub data_dir: Option<PathBuf>,

    #[command(subcommand)]
    pub command: ConnectorCommand,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum RuntimeKind {
    /// A stand-in that answers every task with a canned reply, for tests:
    /// debug builds only (a release build refuses it), and then only with
    /// `BATONLY_ALLOW_FAKE_RUNTIME=1`.
    Fake,
    Openclaw,
    Hermes,
}

#[derive(Debug, Subcommand)]
pub enum ConnectorRelayCommand {
    /// Erase everything the relay holds for this computer's connector: its
    /// mailbox, its list of paired devices, open pairing links and uploaded
    /// files. Every paired device's grant is revoked first (its open tasks
    /// end) and the device told; each is forgotten here once the relay has
    /// erased. Task history,
    /// saved results, this device's identity and the runtime setup stay.
    /// Needs the connector running and connected to the relay. If it isn't
    /// connected, nothing changes. If the relay refuses or the connection
    /// drops, no pair is forgotten (grants are already revoked and tasks
    /// ended); run it again. A connector with no paired device and no relay
    /// set can't connect, so it can't erase.
    ///
    /// Exit codes: 0 erased; 1 not erased; 2 not confirmed, or bad
    /// arguments; 6 the wait ended before the connector finished, so the
    /// erase may still run (check `batonly pair list`).
    Erase {
        /// Do not ask. Without a terminal (an uninstall script) the
        /// command refuses unless this is given.
        #[arg(long)]
        yes: bool,
        /// How long to wait for the running connector, seconds.
        #[arg(long, value_name = "SECS", default_value_t = WAIT_SECS)]
        wait: u64,
    },
}

#[derive(Debug, Subcommand)]
pub enum ConnectorCommand {
    /// Run the connector until Ctrl-C: receive tasks from paired devices
    /// over the relay and run them on the configured agent.
    #[command(after_help = CONFIG_HELP)]
    Run {
        /// The config file [default: <data dir>/connector/connector.toml]
        #[arg(long, value_name = "FILE")]
        config: Option<PathBuf>,
        /// The relay URL: wss://, or ws:// to this computer only
        /// [default: from the config, else the paired peers']
        #[arg(long, value_name = "URL")]
        relay: Option<String>,
    },
    /// List tasks waiting for your approval (skills granted with `ask`).
    Pending,
    /// The lookup tool an agent starts (internal, C62): an MCP server on
    /// standard input and output that opens public web pages only.
    #[command(hide = true)]
    Lookup {
        /// The agent, or friend's copy, the tool serves.
        #[arg(long, value_name = "ID")]
        agent: String,
    },
    /// List the tasks a cap ended most recently (spend, model requests or
    /// wall clock, or the model key), newest first, from the grants' audit
    /// logs. Only you see these; the connector also prints a NOTICE line
    /// for each as it happens. Works with the connector stopped.
    Events {
        /// Show at most this many.
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u64).range(1..))]
        limit: u64,
    },
    /// Your own record of connector-wide free-task changes (the daily
    /// budget, pause, resume, the day reset, and a reset of someone with no
    /// grant), hash-chained like a grant's audit log, and checked. It holds
    /// your budget amounts, so it is for you only: there is no `--raw` and
    /// nothing sends it to anyone. Read-only; works with the connector
    /// stopped.
    Audit {
        /// Check the chain and print no records.
        #[arg(long)]
        verify: bool,
    },
    /// What the other person's tasks are doing: running, waiting for your
    /// approval, and recently ended, with who sent each, what they asked,
    /// the mode, who pays and the spend so far. Read-only; works with the
    /// connector stopped.
    Activity {
        /// Show at most this many ended tasks.
        #[arg(long, value_name = "N", default_value_t = 20, value_parser = clap::value_parser!(u32).range(0..=1000))]
        recent: u32,
        /// Show tasks that ended within this many hours.
        #[arg(long, value_name = "H", default_value_t = 24, value_parser = clap::value_parser!(u32).range(1..=24 * 30))]
        hours: u32,
    },
    /// Stop one running or waiting task: it ends CANCELED
    /// (`canceled_by_provider`), its agent turn is stopped, and the other
    /// person is told. Their grant is kept.
    Stop {
        /// The task ID (from `batonly connector activity`).
        task: String,
        /// How long to wait for the running connector, seconds.
        #[arg(long, value_name = "SECS", default_value_t = WAIT_SECS)]
        wait: u64,
    },
    /// Stop sharing now: cancel every task (`sharing_paused`) and refuse
    /// new ones until `batonly connector resume`. Grants and pairings are
    /// kept; the pause holds across restarts.
    Pause {
        /// How long to wait for the running connector, seconds.
        #[arg(long, value_name = "SECS", default_value_t = WAIT_SECS)]
        wait: u64,
    },
    /// Erase what the relay holds for this computer's connector (#561).
    Relay {
        #[command(subcommand)]
        command: ConnectorRelayCommand,
    },
    /// Resume sharing after `batonly connector pause`: new tasks are
    /// admitted again under each grant.
    Resume {
        /// How long to wait for the running connector, seconds.
        #[arg(long, value_name = "SECS", default_value_t = WAIT_SECS)]
        wait: u64,
    },
    /// Forget the records of inbox messages the connector set aside after
    /// they made it panic (shown by `batonly connector doctor`). This
    /// clears every record, the unpairing and key-change records of all
    /// devices included: finish those with `batonly pair remove` first.
    ClearSetAside {
        /// How long to wait for the running connector, seconds.
        #[arg(long, value_name = "SECS", default_value_t = WAIT_SECS)]
        wait: u64,
    },
    /// Approve a waiting task: it starts (or A's answer goes to the agent).
    /// The approval names the view you were shown: `--view` from
    /// `batonly connector pending`, or, on a terminal without it, the task
    /// is shown in full and you confirm.
    Approve {
        /// The task ID (from `batonly connector pending`).
        task: String,
        /// The view you approve, as `batonly connector pending` printed it.
        #[arg(long, value_name = "VIEW")]
        view: Option<String>,
        /// Approve although part of the task can't be shown (a file that is
        /// not text).
        #[arg(long)]
        unseen_ack: bool,
        /// How long to wait for the running connector, seconds.
        #[arg(long, value_name = "SECS", default_value_t = WAIT_SECS)]
        wait: u64,
    },
    /// Decline a waiting task: it ends `REJECTED` (`approval_denied`).
    Deny {
        /// The task ID.
        task: String,
        /// A note for A, shown to A as your words: plain text, at most 500
        /// characters, line breaks allowed.
        #[arg(long, value_name = "TEXT")]
        note: Option<String>,
        /// How long to wait for the running connector, seconds.
        #[arg(long, value_name = "SECS", default_value_t = WAIT_SECS)]
        wait: u64,
    },
    /// Mark a paired device as your own device (one you own and control),
    /// which Mode 3 between the two needs on both of them. It asks you to
    /// confirm at a terminal, and nothing skips that. `--clear` withdraws
    /// the mark, at any time and without asking.
    Own {
        /// The device ID (from `batonly pair list`), a prefix of it, or its name.
        #[arg(allow_hyphen_values = true)]
        peer: String,
        /// Withdraw the mark instead of setting it.
        #[arg(long)]
        clear: bool,
        /// How long to wait for the running connector, seconds.
        #[arg(long, value_name = "SECS", default_value_t = WAIT_SECS)]
        wait: u64,
    },
    /// Mode 3: approve, withdraw or check the template an agent's sandbox
    /// copies (between your own devices).
    Mode3 {
        #[command(subcommand)]
        command: crate::connector_mode3::ConnectorMode3Command,
    },
    /// Shared skills (Modes 1 and 2): approve, check or withdraw the
    /// instruction-only skills of an agent, at
    /// <data dir>/connector/shared-skills/<agent>/<name>/SKILL.md.
    Skills {
        #[command(subcommand)]
        command: crate::connector_skills::ConnectorSkillsCommand,
    },
    /// The AI key for friends' cards: whether one is saved, or add or
    /// remove it. A key is never typed on the command line.
    Key {
        #[command(subcommand)]
        command: Option<crate::connector_key::KeyCommand>,
    },
    /// Web search: whether it is on, or add or remove your Tavily key. A
    /// key is never typed on the command line. (Not in a released build
    /// until web search is released.)
    #[cfg(debug_assertions)]
    WebSearch {
        #[command(subcommand)]
        command: Option<crate::connector_web_search::WebSearchCommand>,
    },
    /// Run the connector as a per-user background service that starts at
    /// login and survives logout (launchd on macOS, systemd --user on Linux).
    Service {
        #[command(subcommand)]
        command: crate::service::ServiceCommand,
    },
    /// The backups taken before the connector edits your runtime's config
    /// (`openclaw.json`): list them, see what changed, undo.
    Config {
        #[command(subcommand)]
        command: crate::connector_config::ConnectorConfigCommand,
    },
    /// Remove the settings from OpenClaw's own setup that the check refuses
    /// and Batonly may remove (a Codex entry, with Codex not installed, and
    /// `tools.profile` "full"), as the app's "Remove them…" does. It says
    /// what it removes and what changes, asks once, and keeps a copy of
    /// your OpenClaw settings (`batonly connector config list`) and a
    /// record of what it removed.
    ///
    /// Exit codes: 0 removed; 1 not removed; 2 not confirmed.
    RemoveOpenclawSettings,
    /// Write a starting connector.toml (never overwrites one).
    #[command(after_help = CONFIG_HELP)]
    Init {
        /// The runtime to front.
        #[arg(long, value_enum, default_value = "openclaw")]
        runtime: RuntimeKind,
        /// The shared agent's ID.
        #[arg(long, default_value = "shared")]
        agent: String,
        /// OpenClaw's gateway URL [default: the port OpenClaw's config
        /// gives its gateway].
        #[arg(long, value_name = "URL")]
        gateway_url: Option<String>,
        /// OpenClaw's openclaw.json [default: found the way OpenClaw finds
        /// it: `$OPENCLAW_CONFIG_PATH`, `$OPENCLAW_STATE_DIR/openclaw.json`,
        /// else ~/.openclaw/openclaw.json].
        #[arg(long, value_name = "FILE")]
        config_path: Option<PathBuf>,
        /// OpenClaw's state directory [default: `$OPENCLAW_STATE_DIR`, else
        /// the profile folder holding --config-path, else ~/.openclaw].
        #[arg(long, value_name = "DIR")]
        state_dir: Option<PathBuf>,
    },
    /// Check what `connector run` needs, one line each with a fix: the
    /// config, the runtime (reachable, lockdown, heartbeat rules), what
    /// requesters' agents can learn, and the relay. Changes nothing; exits
    /// 1 when a check fails.
    Doctor {
        /// The config file [default: <data dir>/connector/connector.toml]
        #[arg(long, value_name = "FILE")]
        config: Option<PathBuf>,
        /// The relay URL: wss://, or ws:// to this computer only
        /// [default: from the config, else the paired peers']
        #[arg(long, value_name = "URL")]
        relay: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct GrantArgs {
    /// The device's keys, peers and connector files
    /// [default: `$BATONLY_DATA_DIR`, else ~/.config/batonly-provider
    /// (~/.config/batonly if a connector was set up there earlier)]
    #[arg(long, value_name = "DIR", global = true)]
    pub data_dir: Option<PathBuf>,

    #[command(subcommand)]
    pub command: GrantCommand,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Policy {
    Auto,
    Ask,
    Never,
}

impl From<Policy> for SkillPolicy {
    fn from(p: Policy) -> Self {
        match p {
            Policy::Auto => Self::Auto,
            Policy::Ask => Self::Ask,
            Policy::Never => Self::Never,
        }
    }
}

/// A new grant's wall-clock cap per task, seconds.
const DEFAULT_WALL_CLOCK_S: u64 = 3600;
/// A new grant's concurrency.
const DEFAULT_CONCURRENT: u64 = 2;
/// A new grant's lifetime, days.
const DEFAULT_EXPIRES_DAYS: u64 = 90;

/// What B is told wherever a grant's skills are shown before it is issued
/// (#391; threat model CN-1, R5).
pub(crate) const SKILLS_NOTE: &str = "  note: skills are labels the other person picks for each task, not limits: once a task runs, the agent can use every tool it has. `ask` checks only the task's start (you approve it before it runs); `auto` runs it without asking. Plain chat, a task that names no skill, runs the same agent with the same tools.";

/// What a grant allows: `batonly grant issue`, and `batonly pair show`
/// when it offers a grant.
///
/// A new grant takes each option's default. Re-issuing (the device already
/// has a live grant) starts from the current revision: an option given
/// changes only that field, and one left out keeps its value (#392).
#[derive(Debug, Clone, Args)]
pub struct IssueOpts {
    /// An agent to share (repeat for more). Default for a new grant: every
    /// configured agent; re-issuing: the agents shared now.
    #[arg(long = "agent", value_name = "ID")]
    pub agents: Vec<String>,
    /// A skill's policy, `ID=auto|ask|never` (repeat for more). A new
    /// grant shares a skill you approved for the agent (`batonly
    /// connector skills approve`) not named here as `auto`, and every other
    /// listed skill as `ask` (you approve each task); re-issuing keeps its
    /// current policy. In modes 1 and 2 an approved skill's `ask` or
    /// `never` applies to every task for the agent, plain chat included.
    #[arg(long = "skill", value_name = "ID=POLICY", value_parser = parse_skill)]
    pub skills: Vec<(String, SkillPolicy)>,
    /// Policy for a task that names a skill the grant does not list
    /// [new grant: ask]. Plain chat has its own policy (--plain-chat).
    #[arg(long, value_enum)]
    pub default_policy: Option<Policy>,
    /// Policy for a task that names no skill, a plain question to the
    /// agent [new grant: auto; re-issuing keeps each agent's current one,
    /// and an agent a re-issue adds gets ask]. Given on a re-issue, it
    /// applies to every shared agent.
    #[arg(long, value_enum)]
    pub plain_chat: Option<Policy>,
    /// Most wall-clock time per task, seconds (1 to 2592000)
    /// [new grant: 3600].
    #[arg(long, value_name = "SECS")]
    pub wall_clock: Option<u64>,
    /// Grant no wall-clock cap per task. Each task is then stopped at the
    /// connector's ceiling instead (`[caps] default_wall_clock_s` in
    /// connector.toml, 4 hours by default).
    #[arg(long, conflicts_with = "wall_clock")]
    pub no_wall_clock: bool,
    /// How many unfinished tasks the device may have at once [new grant: 2].
    #[arg(long, value_name = "N")]
    pub concurrent: Option<u64>,
    /// Days from now until the grant ends; 0 for never [new grant: 90;
    /// re-issuing keeps the current expiry].
    #[arg(long, value_name = "DAYS")]
    pub expires_days: Option<u64>,
    /// A mode to allow (repeat for more): 1 = you host and pay, 2 = they
    /// pay for tokens with a capped key, 3 = as 2, and the agent's tools
    /// run in a sandbox on their machine (your own devices only). The
    /// first is the default mode. Default for a new grant: what the
    /// connector serves (mode 1, or mode 2 only with `[mode2]` in
    /// connector.toml), never mode 3, which you name; re-issuing: the
    /// modes now.
    #[arg(long = "mode", value_name = "N")]
    pub modes: Vec<u64>,
    /// Mode 3: the longest the other device may keep a stopped sandbox for
    /// a retry, seconds (0 to 86400) [default: no limit of yours;
    /// re-issuing keeps the current one].
    #[arg(long, value_name = "SECS")]
    pub max_keep_s: Option<u64>,
    /// Most spend per task in USD, like 0.50 (mode 2).
    #[arg(long, value_name = "USD")]
    pub spend: Option<String>,
    /// Most model requests per task (mode 2).
    #[arg(long, value_name = "N")]
    pub turns: Option<u64>,
    /// When a task is interrupted (your computer or agent restarted),
    /// start it again by yourself up to this many times, 0 to 3; 0
    /// leaves it to the other person [new grant: 0].
    #[arg(long, value_name = "N")]
    pub auto_resubmit: Option<u64>,
    /// Free tasks: you pay for this many of the other person's first tasks
    /// on each agent they pay for (mode 2, alone or with mode 3), 1 to 100, each capped by
    /// --starter-spend. 0 is the same as --no-starter. A new mode 2 grant
    /// pre-ticks 3 free tasks of $0.25 when `[starter]` is set up in
    /// connector.toml; re-issuing keeps what the grant has.
    #[arg(long, value_name = "N")]
    pub starter: Option<u64>,
    /// The most one free task may spend, in USD [default: 0.25].
    #[arg(long, value_name = "USD")]
    pub starter_spend: Option<String>,
    /// No free tasks: leave them out of a new grant, or remove them from
    /// the grant being re-issued.
    #[arg(long, conflicts_with_all = ["starter", "starter_spend"])]
    pub no_starter: bool,
    /// Set by the command itself from connector.toml, never a flag: a new
    /// mode 2 grant asks for free tasks unless told otherwise.
    #[arg(skip)]
    pub starter_default: bool,
}

#[derive(Debug, Subcommand)]
#[allow(clippy::large_enum_variant)] // parsed once; `Issue` carries every grant option
pub enum GrantCommand {
    /// Grant a paired device use of your shared agents, or change what it
    /// may use: a new revision of the same grant, starting from the current
    /// one. A change is shown against the current revision and asked
    /// about before it is issued.
    Issue {
        /// The paired device: its name, device ID, or the start of its ID.
        // Device IDs are base64url and can start with '-'.
        #[arg(allow_hyphen_values = true)]
        peer: String,
        #[command(flatten)]
        opts: IssueOpts,
        /// Re-issue without asking (for scripts): the changes are still
        /// printed.
        #[arg(long, short = 'y')]
        yes: bool,
        /// How long to wait for the running connector, seconds.
        #[arg(long, value_name = "SECS", default_value_t = WAIT_SECS)]
        wait: u64,
    },
    /// Pause sharing with a device: its grant is revoked, its running
    /// tasks are canceled and it can send no more. It stays paired, so
    /// `batonly grant issue` shares again without pairing. To unpair it
    /// instead (it is told and forgotten here), use `batonly pair remove`.
    Revoke {
        /// The paired device: its name, device ID, or the start of its ID.
        /// Its full device ID works even when its peer file can't be read.
        // Device IDs are base64url and can start with '-'.
        #[arg(allow_hyphen_values = true, required_unless_present = "all")]
        peer: Option<String>,
        /// Shown to the other person.
        #[arg(long, default_value = "", conflicts_with = "all")]
        reason: String,
        /// Remove everyone's access instead: every friend's, and every
        /// invite link not opened yet, as the app's "Remove everyone's
        /// access" does. Your own devices keep theirs. Asks first.
        #[arg(long, conflicts_with = "peer")]
        all: bool,
        /// With --all: do not ask.
        #[arg(long, short = 'y', requires = "all")]
        yes: bool,
        /// How long to wait for the running connector, seconds.
        #[arg(long, value_name = "SECS", default_value_t = WAIT_SECS)]
        wait: u64,
    },
    /// List the grants this device issued.
    List,
    /// Print a grant's audit log and check its hash chain, reporting the
    /// first broken link. Read-only; works with the connector stopped.
    /// Exits 1 if the chain is broken.
    Audit {
        /// The paired device (its current grant), or a grant ID (for an
        /// earlier grant, or a device no longer paired).
        // Device IDs are base64url and can start with '-'.
        #[arg(allow_hyphen_values = true)]
        target: String,
        /// Only check the chain; print no records.
        #[arg(long)]
        verify: bool,
        /// Print the log's lines exactly as stored (JSON Lines): a copy
        /// anyone can check. Only when the whole chain verifies.
        #[arg(long, conflicts_with = "verify")]
        raw: bool,
    },
}

fn parse_skill(s: &str) -> Result<(String, SkillPolicy), String> {
    let (id, p) = s
        .split_once('=')
        .ok_or_else(|| "use ID=auto, ID=ask or ID=never".to_owned())?;
    let p = match p {
        "auto" => SkillPolicy::Auto,
        "ask" => SkillPolicy::Ask,
        "never" => SkillPolicy::Never,
        _ => return Err(format!("unknown policy {p:?}; use auto, ask or never")),
    };
    Ok((id.to_owned(), p))
}

fn fail(msg: &str) -> u8 {
    eprintln!("error: {}", crate::commands::clean_line(msg));
    exit::USAGE
}

#[allow(clippy::too_many_lines)] // one arm per subcommand
pub fn run_connector(args: ConnectorArgs, json: bool) -> u8 {
    // The lookup tool an agent starts (C62): it prints nothing, standard
    // output is the protocol's.
    if let ConnectorCommand::Lookup { agent } = &args.command {
        return match crate::data_dir::provider_dir(args.data_dir.clone()) {
            Ok(c) => u8::try_from(batonly_connector::lookup::serve_stdio(
                c.root,
                agent.clone(),
            ))
            .unwrap_or(1),
            Err(e) => fail(&e),
        };
    }
    run_connector_cmd(args, json)
}

/// The data folder `command` runs on, with its notice printed (but for
/// `doctor`, which prints it itself, with the folder and why).
fn chosen_dir(
    data_dir: Option<PathBuf>,
    command: &ConnectorCommand,
) -> Result<crate::data_dir::Chosen, String> {
    // The service verbs other than `install` find the folder the installed
    // unit records, as the app does (#971); everything else, and `install`
    // (which writes where it is told), keeps the provider default.
    let finds_installed = matches!(
        command,
        ConnectorCommand::Service { command }
            if !matches!(command, crate::service::ServiceCommand::Install { .. })
    );
    let chosen = if finds_installed {
        crate::data_dir::service_dir(data_dir)
    } else {
        crate::data_dir::provider_dir(data_dir)
    }?;
    if !matches!(command, ConnectorCommand::Doctor { .. }) {
        crate::data_dir::print_notice(&chosen);
    }
    Ok(chosen)
}

#[allow(clippy::too_many_lines)] // one arm per subcommand
fn run_connector_cmd(args: ConnectorArgs, json: bool) -> u8 {
    let chosen = match chosen_dir(args.data_dir, &args.command) {
        Ok(c) => c,
        Err(e) => return fail(&e),
    };
    let dir = chosen.root.clone();
    match args.command {
        ConnectorCommand::Pending => pending(&dir, json),
        ConnectorCommand::Lookup { .. } => unreachable!("handled by run_connector"),
        ConnectorCommand::Events { limit } => crate::audit::events(&dir, limit, json),
        ConnectorCommand::Audit { verify } => crate::audit::connector_audit(&dir, verify, json),
        ConnectorCommand::Service { command } => crate::service::run(&dir, &command, json),
        ConnectorCommand::Mode3 { command } => crate::connector_mode3::run(&dir, &command, json),
        ConnectorCommand::Skills { command } => crate::connector_skills::run(&dir, &command, json),
        ConnectorCommand::Key { command } => {
            if json {
                return fail("`batonly connector key` has no --json output; run it without --json");
            }
            crate::connector_key::run(&dir, command.as_ref())
        }
        #[cfg(debug_assertions)]
        ConnectorCommand::WebSearch { command } => {
            if json {
                return fail(
                    "`batonly connector web-search` has no --json output; run it without --json",
                );
            }
            crate::connector_web_search::run(&dir, command.as_ref())
        }
        ConnectorCommand::Config { command } => crate::connector_config::run(&dir, &command, json),
        ConnectorCommand::RemoveOpenclawSettings => crate::connector_openclaw::run(&dir, json),
        ConnectorCommand::Activity { recent, hours } => crate::activity::show(
            &dir,
            daemon::activity::ActivityQuery {
                recent_limit: recent,
                recent_hours: hours,
            },
            json,
        ),
        ConnectorCommand::Stop { task, wait } => crate::activity::stop(&dir, &task, wait, json),
        ConnectorCommand::Pause { wait } => crate::activity::pause(&dir, wait, json),
        ConnectorCommand::Own { peer, clear, wait } => {
            crate::pair_own::run(&dir, &peer, clear, wait, json)
        }
        ConnectorCommand::Resume { wait } => crate::activity::resume(&dir, wait, json),
        ConnectorCommand::ClearSetAside { wait } => {
            crate::activity::clear_set_aside(&dir, wait, json)
        }
        ConnectorCommand::Relay {
            command: ConnectorRelayCommand::Erase { yes, wait },
        } => crate::relay_b::erase(&dir, yes, wait, json),
        ConnectorCommand::Approve {
            task,
            view,
            unseen_ack,
            wait,
        } => approve(&dir, &task, view, unseen_ack, wait, json),
        ConnectorCommand::Deny { task, note, wait } => {
            decide(&dir, &deny_body(&task, note.as_deref()), &task, wait, json)
        }
        ConnectorCommand::Init {
            runtime,
            agent,
            gateway_url,
            config_path,
            state_dir,
        } => {
            let code = init(
                &dir,
                runtime,
                &agent,
                gateway_url.as_deref(),
                daemon::setup::Overrides {
                    config_path: config_path.as_deref(),
                    state_dir: state_dir.as_deref(),
                },
            );
            if code == exit::DONE {
                init_peers_note(&chosen);
            }
            code
        }
        ConnectorCommand::Doctor { config, relay } => doctor(&chosen, config, relay, json),
        ConnectorCommand::Run { config, relay } => {
            // The app was dragged to the Trash while sharing: do not run, and
            // take this program's own LaunchAgent away (G16).
            if let Some(code) = trash_guard(&dir) {
                return code;
            }
            if let Some(code) = bound_guard(&dir) {
                return code;
            }
            // C79: the Beta Terms, asked once at a terminal before anything
            // is set up or started. Where nobody can answer, the connector's
            // own gate refuses below, once the config is read.
            if let Err(code) = crate::terms::before_sharing(false).map(drop) {
                return code;
            }
            watch_program(&dir);
            // C106 (#1853): the owner denied the keychain prompt at an
            // earlier start and has not turned sharing on since: exit 0
            // (launchd does not restart a success) without reading the key
            // store, so nothing asks again. Mac only.
            if daemon::keychain_denied::held(&dir) {
                batonly_core::elog!("error: {}", daemon::keychain_denied::HELD_LINE);
                return exit::DONE;
            }
            daemon::init_key_store();
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => return fail(&format!("could not start: {e}")),
            };
            match run_until_not_reloaded(&rt, &dir, config.as_deref(), relay.as_deref()) {
                // (Never a reload: the helper runs it again.)
                Ok(daemon::Ended::Stopped | daemon::Ended::Reload) => exit::DONE,
                // Its device key changed: not a success, so a service manager
                // starts it again on the new key (#279).
                Ok(daemon::Ended::Rotated) => daemon::EXIT_ROTATED,
                Err(e) if e == batonly_connector::terms::NOT_AGREED => not_agreed(&dir),
                // C106: a denied keychain prompt (Mac) stops here with a
                // success, and the marker holds later runs until sharing is
                // turned on. A locked keychain and other failures still fail.
                Err(e) if daemon::keychain_denied::note(&dir, &e) => {
                    batonly_core::elog!("error: {}", crate::commands::clean_line(&e));
                    exit::DONE
                }
                Err(e) => fail(&e),
            }
        }
    }
}

/// The Beta Terms refusal (C79), said as it is, without "error:": once,
/// then at most once an hour while it keeps refusing (a service starts
/// `connector run` again every 30 seconds); always to a person at a
/// terminal.
fn not_agreed(dir: &Path) -> u8 {
    if io::stderr().is_terminal()
        || batonly_connector::terms::refusal_due(dir, batonly_connector::terms::now_s())
    {
        eprintln!("{}", batonly_connector::terms::NOT_AGREED);
    }
    exit::NOT_DONE
}

/// Run the connector; a reload (C19: skills changed, at a quiet moment)
/// starts it again in this process.
fn run_until_not_reloaded(
    rt: &tokio::runtime::Runtime,
    dir: &std::path::Path,
    config: Option<&std::path::Path>,
    relay: Option<&str>,
) -> Result<daemon::Ended, String> {
    loop {
        match rt.block_on(daemon::run_from_config(
            dir,
            config,
            relay.map(str::to_owned),
        )) {
            Ok(daemon::Ended::Reload) => {}
            other => return other,
        }
    }
}

/// How often a running connector looks for its program (G16).
const PROGRAM_CHECK_EVERY: std::time::Duration = std::time::Duration::from_secs(30);
/// Bad looks in a row before the connector acts (a replace in Finder or an
/// update leaves the path empty for a moment).
const BAD_LOOKS: u32 = 2;
/// Tries at taking the unit away, and the wait between them.
const CLEANUP_TRIES: u32 = 3;
const CLEANUP_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// What a service written by the app tells the connector: the program file
/// it was bound to. `None` off macOS (only there is the binding written and
/// cleaned up: Linux stays command-line only, Windows has none until its
/// service lands), for a connector run by hand and for a service set up from
/// the terminal, none of which any check below touches. `macos` is whether
/// this is macOS; `value` the variable's value.
fn bound_from(
    macos: bool,
    value: Option<String>,
    exe: Option<std::path::PathBuf>,
) -> Option<(std::path::PathBuf, String)> {
    if !macos {
        return None;
    }
    let bound = value?;
    let Some(exe) = exe else {
        eprintln!(
            "batonly: this program's own path could not be read, so the check that it is still the copy sharing was set up for is off"
        );
        return None;
    };
    Some((exe, bound))
}

fn bound_program() -> Option<(std::path::PathBuf, String)> {
    bound_from(
        cfg!(target_os = "macos"),
        std::env::var(batonly_connector::service::BOUND_ENV).ok(),
        std::env::current_exe()
            .ok()
            .and_then(|p| p.canonicalize().ok()),
    )
}

/// Take the unit this connector runs from away (off first), as often as it
/// takes: the result of each try is only logged.
fn remove_unbound_unit(dir: &Path, exe: &Path) {
    use batonly_connector::service::{Env, Platform, SystemRunner, leave_if_unbound};
    let Some(home) = batonly_relay_client::device_dir::home_dir() else {
        return;
    };
    for _ in 0..CLEANUP_TRIES {
        let mut runner = SystemRunner;
        let mut env = Env {
            platform: Platform::Launchd,
            home: home.clone(),
            xdg_config_home: None,
            runner: &mut runner,
            log: Vec::new(),
        };
        match leave_if_unbound(&mut env, dir, exe) {
            Ok(removed) => {
                for line in &env.log {
                    eprintln!("{line}");
                }
                // Removed, or not there any more: done.
                if removed || !unit_still_there(dir, exe) {
                    return;
                }
            }
            Err(e) => eprintln!("batonly: could not take the service away: {e}"),
        }
        std::thread::sleep(CLEANUP_WAIT);
    }
}

/// Whether the unit written for this program is still on disk.
fn unit_still_there(dir: &Path, exe: &Path) -> bool {
    use batonly_connector::service::{Env, Platform, SystemRunner, unit_binding};
    let Some(home) = batonly_relay_client::device_dir::home_dir() else {
        return false;
    };
    let mut runner = SystemRunner;
    let env = Env {
        platform: Platform::Launchd,
        home,
        xdg_config_home: None,
        runner: &mut runner,
        log: Vec::new(),
    };
    unit_binding(&env, dir).is_some_and(|(p, _)| p == exe)
}

/// A service the app wrote, started with a program that is not the copy it
/// was bound to (the app was dragged to the Trash and installed again): do
/// not run, take the service away, so sharing does not come back by itself.
/// `Some(exit code)` when it does not run.
fn bound_guard(dir: &Path) -> Option<u8> {
    let (exe, bound) = bound_program()?;
    guard_with(
        batonly_connector::service::program_is_bound(&exe, &bound),
        || remove_unbound_unit(dir, &exe),
    )
}

/// [`bound_guard`]'s decision: a program that is the bound copy runs;
/// otherwise `cleanup` runs and the connector ends, whatever it did.
fn guard_with(is_bound: bool, cleanup: impl FnOnce()) -> Option<u8> {
    if is_bound {
        return None;
    }
    cleanup();
    eprintln!(
        "batonly: this program is not the copy sharing was set up for, so the connector does not run. Turn sharing on in Batonly again to share."
    );
    Some(exit::DONE)
}

/// The watcher's loop: `is_bound` is looked at after each `pause`; after
/// [`BAD_LOOKS`] bad looks in a row `cleanup` runs and `leave` ends the
/// connector, whatever the cleanup did. A good look starts the count again.
fn watch_loop(
    mut is_bound: impl FnMut() -> bool,
    mut pause: impl FnMut(),
    cleanup: impl FnOnce(),
    leave: impl FnOnce(),
) {
    let mut bad = 0;
    loop {
        pause();
        if is_bound() {
            bad = 0;
            continue;
        }
        bad += 1;
        if bad >= BAD_LOOKS {
            cleanup();
            leave();
            return;
        }
    }
}

/// While the connector runs from a service the app wrote (macOS), look every
/// [`PROGRAM_CHECK_EVERY`] that its program is still the copy the unit was
/// bound to, and the app around it is there. After [`BAD_LOOKS`] bad looks
/// in a row the connector takes its own unit away (off first) and ends,
/// whatever the cleanup returned: a connector without a program on disk
/// never serves on. A service set up from the terminal has no binding and is
/// not watched (it keeps working as in 0.9.0).
fn watch_program(dir: &Path) {
    use batonly_connector::service::program_is_bound;
    let Some((exe, bound)) = bound_program() else {
        return;
    };
    let dir = dir.to_owned();
    let started = std::thread::Builder::new()
        .name("batonly-program-watch".into())
        .spawn(move || {
            watch_loop(
                || program_is_bound(&exe, &bound),
                || std::thread::sleep(PROGRAM_CHECK_EVERY),
                || remove_unbound_unit(&dir, &exe),
                || {
                    eprintln!(
                        "batonly: the program is gone, so the connector stops. Install Batonly again and turn sharing on to share."
                    );
                    // The service manager's stop has been asked for; if it
                    // does not end this process, end it.
                    std::thread::sleep(std::time::Duration::from_secs(20));
                    std::process::exit(i32::from(exit::DONE));
                },
            );
        });
    if started.is_err() {
        eprintln!("batonly: the check that the program is still there could not start");
    }
}

/// The Trash guard of `connector run` (macOS): `Some(exit code)` when this
/// program is in the Trash, after the service was removed.
fn trash_guard(dir: &Path) -> Option<u8> {
    use batonly_connector::service::{Env, Platform, SystemRunner, leave_if_trashed};
    // When this cannot be read the guard stays out of the way and the
    // connector runs (the periodic check in `watch_program` is the other
    // net).
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let home = batonly_relay_client::device_dir::home_dir()?;
    let platform = Platform::current().ok()?;
    let mut runner = SystemRunner;
    let mut env = Env {
        platform,
        home,
        xdg_config_home: None,
        runner: &mut runner,
        log: Vec::new(),
    };
    match leave_if_trashed(&mut env, dir, &exe) {
        Ok(false) => None,
        Ok(true) => {
            for line in &env.log {
                eprintln!("{line}");
            }
            eprintln!(
                "batonly: this program is in the Trash, so the connector does not run. Install Batonly again to share."
            );
            Some(exit::DONE)
        }
        Err(e) => {
            eprintln!(
                "batonly: the program is in the Trash and its service could not be removed: {e}"
            );
            Some(exit::DONE)
        }
    }
}

/// `connector init` in the new folder, while the old root holds paired
/// devices but no connector: those pairs are not carried over (nothing is
/// moved), so say so.
fn init_peers_note(chosen: &crate::data_dir::Chosen) {
    use crate::data_dir::Why;
    if chosen.why != Why::Provider {
        return;
    }
    let old = chosen.root.with_file_name("batonly");
    let has_peer = std::fs::read_dir(old.join("peers")).is_ok_and(|mut d| {
        d.any(|e| e.is_ok_and(|e| e.path().extension().and_then(|x| x.to_str()) == Some("json")))
    });
    if has_peer {
        eprintln!(
            "note: {} has paired devices; this connector's folder {} starts with none, and nothing was moved. To use the connector with someone, pair again (`batonly pair`).",
            clean_line(&old.display().to_string()),
            clean_line(&chosen.root.display().to_string()),
        );
    }
}

/// A0b (#68): before `connector init` writes anything, check the version of
/// the runtime it was asked to set up, when one is found. Terminal words are
/// Dee's exact words (the same on macOS, Windows and Linux), with the code
/// in front when the refusal has one. `None`: nothing found, or a version
/// that can be set up (or no version problem that stops a setup).
fn version_refusal_before_init(dir: &Path, runtime: RuntimeKind) -> Option<String> {
    use batonly_connector::version_words::{OpenclawStanding, VersionProblem};
    if matches!(runtime, RuntimeKind::Fake) {
        return None;
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    let config = daemon::config_path(dir);
    match runtime {
        RuntimeKind::Openclaw => {
            // Look only for OpenClaw: init does not need to search for or
            // run every Hermes on this computer.
            let detected = rt.block_on(daemon::detect::this_computer_openclaw(
                &config,
                &std::env::temp_dir(),
            ));
            let oc = detected.openclaw?;
            if !oc.program || oc.problem.is_some() {
                return None;
            }
            let p = oc.version_problem()?;
            let standing = match p {
                VersionProblem::OpenclawTooNew => OpenclawStanding::TooNew,
                VersionProblem::OpenclawTooOld => OpenclawStanding::TooOld,
                _ => OpenclawStanding::Unreadable,
            };
            // `connector init` prints no codes (errors.md § Setup codes): the
            // terminal words alone, with the version found and the one that
            // works.
            Some(batonly_connector::version_words::terminal_openclaw(
                standing,
                oc.version.as_deref(),
            ))
        }
        RuntimeKind::Hermes => {
            // Look only for Hermes: init does not need to search for or run
            // OpenClaw on this computer.
            let detected = rt.block_on(daemon::detect::this_computer_hermes(
                &config,
                &std::env::temp_dir(),
            ));
            let h = detected.hermes?;
            h.version_problem()
                .map(|_| batonly_connector::version_words::terminal_hermes(h.version.as_deref()))
        }
        RuntimeKind::Fake => None,
    }
}

fn init(
    dir: &Path,
    runtime: RuntimeKind,
    agent: &str,
    gateway_url: Option<&str>,
    openclaw: daemon::setup::Overrides<'_>,
) -> u8 {
    use daemon::setup::{self, InitRuntime};
    // A0b (#68): the version check comes before the setup itself; nothing is
    // written when the runtime found is a version Batonly does not support.
    if !daemon::config_path(dir).exists()
        && let Some(words) = version_refusal_before_init(dir, runtime)
    {
        eprintln!("{words}");
        return exit::NOT_DONE;
    }
    let env = |k: &str| std::env::var_os(k);
    let cwd = std::env::current_dir().unwrap_or_default();
    let lookup = setup::Lookup {
        env: &env,
        cwd: &cwd,
        os_homedir: std::env::home_dir(),
    };
    let req = setup::InitRequest {
        data_dir: dir,
        runtime: match runtime {
            RuntimeKind::Fake => InitRuntime::Fake,
            RuntimeKind::Openclaw => InitRuntime::Openclaw,
            RuntimeKind::Hermes => InitRuntime::Hermes,
        },
        agent,
        gateway_url,
        openclaw,
        hermes_bin: None,
        openclaw_bin: None,
        node_bin: None,
    };
    match setup::init_connector(&req, &lookup) {
        Ok(done) => {
            println!("Wrote {}.", clean(&done.written.display().to_string()));
            init_report(runtime, &done, gateway_url);
            exit::DONE
        }
        Err(e) => fail(&e.to_string()),
    }
}

/// What `init` found, and the next steps.
fn init_report(runtime: RuntimeKind, done: &daemon::setup::InitOutcome, gateway_url: Option<&str>) {
    use daemon::setup::NextStep;
    let found = done.found.as_ref();
    match (runtime, found) {
        (RuntimeKind::Openclaw, Some(f)) if f.exists => {
            println!(
                "OpenClaw: {} ({}), gateway {} ({}).",
                clean(&f.config_path.display().to_string()),
                f.config_source,
                clean(gateway_url.unwrap_or(&f.gateway_url)),
                if gateway_url.is_some() {
                    "from --gateway-url"
                } else {
                    f.port_source
                },
            );
            match (&f.state_dir, &f.profile) {
                (Some(d), Some(p)) => println!(
                    "State directory: {} (OpenClaw profile {p}).",
                    clean(&d.display().to_string())
                ),
                (Some(d), None) => println!(
                    "State directory: {} ({}).",
                    clean(&d.display().to_string()),
                    f.state_source
                ),
                (None, _) => println!(
                    "No home directory: state_dir is left out (OpenClaw's CLI then uses its own default)."
                ),
            }
            if let Some(p) = &f.problem {
                println!(
                    "It could not be read ({}), so the gateway port does not come from it; check gateway_url.",
                    clean(p)
                );
            }
        }
        (RuntimeKind::Openclaw, Some(f)) => {
            println!(
                "OpenClaw's config was not found at {} ({}); connector.toml names that path.",
                clean(&f.config_path.display().to_string()),
                f.config_source
            );
        }
        (RuntimeKind::Hermes, _) => {}
        _ => println!(
            "The fake runtime is for tests: only a debug build runs it, and only with {}=1; a release build refuses it.",
            daemon::ALLOW_FAKE_RUNTIME_ENV
        ),
    }
    let words = |n: NextStep| -> &'static str {
        match n {
            NextStep::SetUpOpenclaw => {
                "set up OpenClaw (`openclaw onboard`), or edit config_path to the openclaw.json of the gateway to share (or run init again with --config-path)"
            }
            NextStep::InstallHermes => "install Hermes, or set hermes_bin to its `hermes`",
            NextStep::HermesModelKey => {
                "give the model key the shared agent uses: put it in a file of yours (mode 600) and set api_key_file in [runtime.model] (best for a background service), or export OPENROUTER_API_KEY for `connector run` here; or change [runtime.model]"
            }
            NextStep::NameTheAgent => {
                "name the agent and say what it shares in that file: its skills are labels the other person picks, and a new grant shares each as `ask` (you approve every task) unless you approved it as a shared skill or grant it `auto`; plain questions (no skill) run without asking unless you grant `--plain-chat ask` or `never`"
            }
            NextStep::Check => "check the setup: `batonly connector doctor`",
            NextStep::Start => "start: `batonly connector run`",
        }
    };
    println!("Next:");
    for (i, n) in done.next.iter().enumerate() {
        println!("  {}. {}", i + 1, words(*n));
    }
}

fn doctor(
    chosen: &crate::data_dir::Chosen,
    config: Option<PathBuf>,
    relay: Option<String>,
    json: bool,
) -> u8 {
    use daemon::doctor::{DoctorOptions, Status};
    let dir = chosen.root.as_path();
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return fail(&format!("could not start: {e}")),
    };
    let mut o = DoctorOptions::new(dir);
    o.config = config;
    o.relay = relay;
    let mut checks = rt.block_on(daemon::doctor::run(&o));
    checks.extend(batonly_client::mode3::keys_write_problem().map(|w| sandbox_keys_check(&w)));
    let failed = checks.iter().any(|c| c.status == Status::Fail);
    if json {
        let mut v = json!({
            "ok": !failed,
            "checks": checks.iter().map(|c| {
                let mut j = json!({
                    "check": c.name,
                    "status": c.status.label().to_ascii_lowercase(),
                    "detail": c.detail,
                    "fix": (!c.fix.is_empty()).then_some(&c.fix),
                });
                // A protocol code (`subscription_login_warning`), structured.
                if let Some(k) = &c.code {
                    j["code"] = json!(k.code);
                    j["params"] = k
                        .params
                        .iter()
                        .map(|(n, v)| ((*n).to_owned(), json!(v)))
                        .collect::<serde_json::Map<_, _>>()
                        .into();
                }
                j
            }).collect::<Vec<_>>(),
        });
        // `hermes.gateway_managed`: whether the connector runs the gateway.
        if let Some(h) = daemon::doctor::hermes_status(&o) {
            v["hermes"] = json!(h);
        }
        // Which data directory was checked, and why that one.
        v["data_dir"] = json!({
            "path": chosen.root.to_string_lossy(),
            "source": chosen.why.code(),
            "notice": chosen.notice,
        });
        print_json(&v);
    } else {
        // One line each: a path or message with a newline in it cannot
        // print a line that reads as another check.
        let line = |t: &str| clean(t).replace('\n', "\\n").replace('\t', " ");
        println!(
            "Data directory: {} ({})",
            line(&chosen.root.display().to_string()),
            chosen.why.label()
        );
        if let Some(n) = &chosen.notice {
            println!("{}", line(n));
        }
        for c in &checks {
            println!("{}  {}: {}", c.status.label(), c.name, line(&c.detail));
            if !c.fix.is_empty() {
                println!("      fix: {}", line(&c.fix));
            }
        }
        let n = checks.iter().filter(|c| c.status == Status::Fail).count();
        if failed {
            println!("{n} check(s) failed: `batonly connector run` would not serve.");
        } else {
            println!("No check failed.");
        }
    }
    if failed { exit::NOT_DONE } else { exit::DONE }
}

/// The line `doctor` adds when this computer's own Mode 3 sandboxes can't
/// be given their keys (it asks for the tasks; nothing about `run`).
fn sandbox_keys_check(why: &str) -> daemon::doctor::Check {
    daemon::doctor::Check {
        name: "Mode 3 sandbox keys",
        status: daemon::doctor::Status::Warn,
        detail: format!(
            "{why}: tasks you send from this computer in Mode 3 can't reach their sandbox"
        ),
        fix: "check that your user can write this folder and the disk isn't full, then restart the Batonly app".to_owned(),
        code: None,
    }
}

fn pending(dir: &Path, json: bool) -> u8 {
    match daemon::pending_approvals(dir) {
        Ok(p) if json => {
            print_json(&p);
            exit::DONE
        }
        Ok(p) if p.is_empty() => {
            println!("Nothing is waiting for your approval.");
            exit::DONE
        }
        Ok(p) => {
            print!("{}", pending_text(&p));
            exit::DONE
        }
        Err(e) => fail(&e.to_string()),
    }
}

/// Lines of a task's text `batonly connector pending` prints; the rest is
/// shown by `batonly connector approve <task>` before it asks.
const PENDING_LINES: usize = 40;

/// `batonly connector pending` as text: per task, who asked, what is asked
/// (worded from the approval's kind code), the view to approve, notes
/// worded from the codes, then the message the approval covers, file
/// contents included, at most [`PENDING_LINES`] lines of it.
fn pending_text(pending: &[daemon::PendingApproval]) -> String {
    let mut out = String::new();
    for t in pending {
        pending_entry(&mut out, t, Some(PENDING_LINES));
    }
    out
}

/// One approval as text ([`pending_text`]); `max_lines`: print at most that
/// many lines of its text (`None`: all).
fn pending_entry(out: &mut String, t: &daemon::PendingApproval, max_lines: Option<usize>) {
    use std::fmt::Write as _;
    let _ = writeln!(
        out,
        "{}  from {}  agent {}{}",
        t.task_id,
        t.requester,
        t.agent_id,
        t.skill_id
            .as_deref()
            .map_or_else(String::new, |s| format!(", skill {s}")),
    );
    let what = match t.kind {
        daemon::ApprovalKind::TaskStart => {
            "a new task; nothing reaches the agent until you approve"
        }
        daemon::ApprovalKind::Answer => {
            "an answer to the agent's question in a task you approved; the agent gets it only if you approve"
        }
        daemon::ApprovalKind::AnswerUnapprovedTask => {
            "an answer to the agent's question in a task that started without your approval (shown with the task's first message); the agent gets it only if you approve"
        }
        daemon::ApprovalKind::AgentAction => {
            "the agent asks to go on in the middle of this task (the task's first message is below)"
        }
    };
    let _ = writeln!(out, "  {what}");
    // The view to approve is given only with the whole text shown: for a
    // longer one, `connector approve <task>` shows all of it and asks.
    if max_lines.is_none_or(|m| t.lines <= m) {
        let _ = writeln!(
            out,
            "  view {}  ({} line{})",
            &t.view[..t.view.len().min(daemon::VIEW_PREFIX_CHARS)],
            t.lines,
            if t.lines == 1 { "" } else { "s" }
        );
    } else {
        let _ = writeln!(
            out,
            "  {} lines, more than shown here: run `batonly connector approve {}` to see all of it and decide",
            t.lines, t.task_id
        );
    }
    if let Some(d) = t.deadline {
        let _ = writeln!(out, "  answer by {d}");
    }
    if !t.ready {
        let _ = writeln!(
            out,
            "  wait: attached files are not shown in full yet; approve once they are"
        );
    }
    for u in &t.unseen {
        let why = match u.reason {
            daemon::UnseenReason::Binary => "is not text, so its contents can't be shown",
            daemon::UnseenReason::Truncated => "is shown only in part",
            daemon::UnseenReason::Unavailable => "could not be loaded yet",
        };
        let _ = writeln!(
            out,
            "  note: part {} {why}; approving needs --unseen-ack",
            u.part + 1
        );
    }
    pending_notes(out, t);
    let text = clean(&t.text);
    let lines: Vec<&str> = text.split('\n').collect();
    let shown = max_lines.map_or(lines.len(), |m| m.min(lines.len()));
    for l in &lines[..shown] {
        let _ = writeln!(out, "  | {l}");
    }
    if shown < lines.len() {
        let _ = writeln!(
            out,
            "  … {} more line{}: `batonly connector approve {}` shows everything",
            lines.len() - shown,
            if lines.len() - shown == 1 { "" } else { "s" },
            t.task_id
        );
    }
}

/// The warnings and notes of one approval ([`pending_entry`]): hidden and
/// unusual characters, an extraction flag (#424), collapsed runs.
fn pending_notes(out: &mut String, t: &daemon::PendingApproval) {
    use std::fmt::Write as _;
    if t.hidden > 0 {
        let _ = writeln!(
            out,
            "  warning: {} invisible character{} shown as ⟨U+…⟩: text the agent reads that you wouldn't see",
            t.hidden,
            if t.hidden == 1 { "" } else { "s" }
        );
    }
    if t.many_unusual {
        let _ = writeln!(
            out,
            "  note: this task has an unusual number of joiners, variation selectors or soft hyphens ({}), which can carry hidden text",
            t.unusual
        );
    }
    if let Some(rule) = &t.extraction_flag {
        let _ = writeln!(
            out,
            "  flag: this task's text or answer looks like a direct request for your agent's skill or system instructions ({}). This is a flag for you to weigh: it only catches direct requests, and the agent can still reveal a skill's content in other ways.",
            clean(rule)
        );
    }
    // #846: the reply check's record of this requester. Nothing sets these
    // until the check is wired in.
    if t.requester_withheld_24h > 0 {
        let n = t.requester_withheld_24h;
        let _ = writeln!(
            out,
            "  reply check: {n} repl{} to this requester {} withheld in the last 24 hours",
            if n == 1 { "y" } else { "ies" },
            if n == 1 { "was" } else { "were" },
        );
    }
    if t.reply_check_repeat {
        let _ = writeln!(
            out,
            "  reply check: replies to this requester were withheld repeatedly, so this task asks you instead of starting on its own"
        );
    }
    // Who pays (starter-tasks.md § 3.2): B, as one of the free tasks.
    if let Some(s) = &t.starter {
        let _ = writeln!(out, "  {}", s.line(None));
    }
    for c in &t.collapsed {
        let _ = writeln!(out, "  note: {}", collapsed_note(c));
    }
}

/// A note for a run shown as a marker, worded from its codes.
fn collapsed_note(c: &batonly_core::text::Collapsed) -> String {
    use batonly_core::text::CollapsedKind;
    let what = match c.kind {
        CollapsedKind::BlankLines => format!("{} blank lines", c.count),
        CollapsedKind::Spaces => format!("{} spaces in a row", c.count),
        CollapsedKind::Tabs => format!("{} tabs in a row", c.count),
        CollapsedKind::Marks => format!("{} more combining marks", c.count),
    };
    let held = if c.code_points.is_empty() {
        String::new()
    } else {
        format!(" ({})", c.code_points.join(" "))
    };
    format!("{what}{held} shown as one ⟨…⟩ marker")
}

/// `batonly connector approve`: with `--view`, approve that view; on a
/// terminal without it, show the task in full and ask, then approve what
/// was shown.
fn approve(
    dir: &Path,
    task: &str,
    view: Option<String>,
    unseen_ack: bool,
    wait: u64,
    json: bool,
) -> u8 {
    let view = if let Some(v) = view {
        v
    } else {
        if !std::io::stdin().is_terminal() {
            return fail(
                "an approval names the view you approve: add --view <view> from `batonly connector pending`",
            );
        }
        let shown = match daemon::pending_approvals(dir) {
            Ok(p) => p.into_iter().find(|p| p.task_id == task),
            Err(e) => return fail(&e.to_string()),
        };
        let Some(shown) = shown else {
            return fail(&format!("task {task} is not waiting for your approval"));
        };
        let mut out = String::new();
        pending_entry(&mut out, &shown, None);
        print!("{out}");
        if !shown.ready {
            return fail("its attached files are not shown in full yet; try again in a moment");
        }
        if !shown.unseen.is_empty() && !unseen_ack {
            return fail(
                "part of it can't be shown (a file that is not text); add --unseen-ack to approve it anyway",
            );
        }
        match confirm_approval() {
            Ok(true) => shown.view,
            Ok(false) => {
                println!("Not approved.");
                return exit::NOT_DONE;
            }
            Err(e) => return fail(&e),
        }
    };
    let body = json!({"op": "task.approve", "task": task, "view": view, "unseen_ack": unseen_ack});
    decide(dir, &body, task, wait, json)
}

/// Ask on the terminal whether to approve what was just shown.
fn confirm_approval() -> Result<bool, String> {
    use std::io::{BufRead as _, Write as _};
    eprint!("Approve exactly this? [y/N] ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| format!("cannot read the answer: {e}"))?;
    Ok(matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// The queue body of `connector deny`: the note only when one was given;
/// the connector checks it (#407).
fn deny_body(task: &str, note: Option<&str>) -> Value {
    let mut body = json!({"op": "task.deny", "task": task});
    if let Some(note) = note {
        body["note"] = json!(note);
    }
    body
}

fn decide(dir: &Path, body: &Value, task: &str, wait: u64, json: bool) -> u8 {
    if !daemon::is_running(dir) {
        return fail("the connector is not running; start it with `batonly connector run`");
    }
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return fail(&format!("could not start: {e}")),
    };
    match rt.block_on(crate::queue::submit_observed(
        dir,
        body,
        Duration::from_secs(wait),
        progress,
    )) {
        Ok(CommandOutcome::Done(v)) if v["ok"] == true => {
            if json {
                print_json(&v["task"]);
            } else {
                println!(
                    "Task {} is now {}.",
                    v["task"]["task_id"].as_str().unwrap_or(task),
                    v["task"]["state"].as_str().unwrap_or("?")
                );
            }
            exit::DONE
        }
        Ok(CommandOutcome::Done(v)) => fail(&crate::commands::refusal_line(&v)),
        Ok(CommandOutcome::Queued(st)) => {
            eprintln!("{}", still_queued(st));
            exit::NOT_DONE
        }
        Err(e) => fail(&e.to_string()),
    }
}

/// While a queued command takes a while: where it stands, on standard
/// error.
pub(crate) fn progress(st: CommandState) {
    let line = match st {
        CommandState::NotRunning => return,
        CommandState::Starting => {
            "The connector is running but still starting (it may be waiting for its runtime); it will do this once it is ready. Waiting..."
        }
        CommandState::Waiting => {
            "Queued; the connector is running and will do this in a moment. Waiting..."
        }
        CommandState::Running => "The connector is doing it now. Waiting...",
    };
    eprintln!("{line}");
}

/// Why a command is not done when the wait ends. Says "not running" only
/// when no connector holds the data directory's lock.
pub(crate) fn still_queued(st: CommandState) -> &'static str {
    match st {
        CommandState::NotRunning => {
            "The connector is not running; it will do this when it starts (`batonly connector run`, or `batonly connector service install`)."
        }
        CommandState::Starting => {
            "Queued; the connector is running but still starting (it may be waiting for its runtime). It will do this once it is ready."
        }
        CommandState::Waiting => {
            "Queued; the connector is running and will do this in a moment (it is busy with an earlier command)."
        }
        CommandState::Running => {
            "The connector is running and still doing it; it will finish on its own. Check with `batonly grant list`."
        }
    }
}

#[allow(clippy::too_many_lines)]
pub fn run_grant(args: GrantArgs, json: bool) -> u8 {
    let dir = match crate::data_dir::provider_dir_noticed(args.data_dir) {
        Ok(d) => d,
        Err(e) => return fail(&e),
    };
    let data = batonly_relay_client::device_dir::DataDir::new(&dir);
    let (body, wait) = match args.command {
        GrantCommand::List => return list(&dir, json),
        GrantCommand::Audit {
            target,
            verify,
            raw,
        } => return crate::audit::grant_audit(&dir, &target, verify, raw, json),
        GrantCommand::Issue {
            peer,
            opts,
            yes,
            wait,
        } => {
            if let Err(e) = opts.check_wall_clock().and_then(|()| opts.check_starter()) {
                return fail(&e);
            }
            let peer = match data.find_peer(&peer) {
                Ok(p) => p.record,
                Err(e) => return fail(&e.to_string()),
            };
            let body = match current_grant(&dir, &peer.device_id) {
                Ok(Some(current)) => match confirm_reissue(&dir, &peer, &current, &opts, yes) {
                    Ok(spec) => json!({"op": "grant.issue", "peer": peer.device_id, "spec": spec}),
                    Err(code) => return code,
                },
                Ok(None) => {
                    if let Err(code) = confirm_over_unreadable(&dir, &peer, yes) {
                        return code;
                    }
                    let approved = approved_for_new_grant(&dir, &opts.agents);
                    // Free tasks are pre-ticked for a new mode 2 grant when
                    // `[starter]` is set up (starter-tasks.md § 9).
                    let cfg = daemon::ConnectorConfig::load(&daemon::config_path(&dir)).ok();
                    let (opts, tick_note) = match &cfg {
                        Some(c) => pre_tick(&dir, c, &opts),
                        None => (opts.clone(), None),
                    };
                    if !json {
                        eprintln!("{}", new_grant_defaults(&opts, &approved));
                        eprintln!("{SKILLS_NOTE}");
                    }
                    if let Some(n) = tick_note {
                        eprintln!("{}", clean_line(&n));
                    }
                    if let Some(c) = &cfg
                        && let Some(g) = crate::grant_offer::new_grant_preview(
                            c,
                            &opts,
                            &approved,
                            &peer.device_id,
                        )
                    {
                        for l in starter_notes(&dir, c, &g) {
                            eprintln!("{l}");
                        }
                    }
                    issue_body(&peer.device_id, &opts, &approved)
                }
                Err(e) => return fail(&e),
            };
            if opts.no_wall_clock {
                eprintln!("{NO_WALL_CLOCK_WARNING}");
            }
            (body, wait)
        }
        GrantCommand::Revoke {
            all: true,
            yes,
            wait,
            ..
        } => {
            if json {
                return fail(
                    "`batonly grant revoke --all` has no --json output; run it without --json",
                );
            }
            return crate::grant_remove_all::run(&dir, yes, Duration::from_secs(wait));
        }
        GrantCommand::Revoke {
            peer: Some(peer),
            reason,
            wait,
            ..
        } => {
            let peer = match data.find_peer(&peer) {
                Ok(p) => p.record.device_id,
                // The kill switch must work with a pin that can't be read
                // (the connector may still hold it, and serve the grant):
                // a full device ID goes to the connector, which knows its
                // grants whatever the peer files say.
                Err(e) => match peer.trim().parse::<DeviceId>() {
                    Ok(id) => {
                        eprintln!(
                            "note: {}\nAsking the connector to revoke the grant of {id} anyway.",
                            clean(&e.to_string())
                        );
                        id
                    }
                    Err(_) => return fail(&e.to_string()),
                },
            };
            (
                json!({"op": "grant.revoke", "peer": peer, "reason": reason}),
                wait,
            )
        }
        // clap requires a device unless --all.
        GrantCommand::Revoke { peer: None, .. } => {
            unreachable!("clap requires a device unless --all")
        }
    };
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return fail(&format!("could not start: {e}")),
    };
    let out = if json { Out::Json } else { Out::Text };
    match rt.block_on(submit_grant_command(&dir, &body, wait, out)) {
        GrantSent::Done => exit::DONE,
        GrantSent::Queued => exit::NOT_DONE,
        GrantSent::Failed => exit::USAGE,
    }
}

/// Printed when B grants with `--no-wall-clock`.
const NO_WALL_CLOCK_WARNING: &str = "warning: this grant has no wall-clock cap per task, so the connector's ceiling is its cap: [caps] default_wall_clock_s in connector.toml, 4 hours unless you changed it. A task gets the ceiling, and one that asks for longer is refused. In mode 1 the task runs on your model account, and that time is the only bound on what it spends.";

/// The connector's wall-clock ceiling from `connector.toml` in `dir`, if
/// the file is there and loads; for grant summaries. A file that is
/// there and does not load is said on stderr (the summary then names the
/// ceiling without its value): the connector would refuse to start with
/// it, which a grant summary must not pass over in silence.
pub(crate) fn wall_clock_ceiling(dir: &Path) -> Option<u64> {
    match configured_ceiling(&daemon::config_path(dir)) {
        Ok(ceiling) => ceiling,
        Err(e) => {
            eprintln!("warning: {}", clean(&e));
            None
        }
    }
}

/// [`wall_clock_ceiling`] for the config file at `path`: `None` when
/// there is no file.
///
/// # Errors
///
/// The file is there and does not load: why, for B.
fn configured_ceiling(path: &Path) -> Result<Option<u64>, String> {
    if !path.exists() {
        return Ok(None);
    }
    daemon::ConnectorConfig::load(path)
        .map(|c| Some(c.caps.default_wall_clock_s))
        .map_err(|e| {
            format!(
                "{e}. The connector's wall-clock ceiling is not shown, and `batonly connector run` will not start until connector.toml is fixed"
            )
        })
}

impl IssueOpts {
    /// `--wall-clock 0` is no longer "no cap": say how to ask for that.
    ///
    /// # Errors
    ///
    /// The message for B.
    pub(crate) fn check_wall_clock(&self) -> Result<(), String> {
        if self.wall_clock == Some(0) && !self.no_wall_clock {
            return Err(
                "--wall-clock must be at least 1 second; to grant no wall-clock cap, pass --no-wall-clock (tasks then stop at the connector's ceiling, [caps] default_wall_clock_s in connector.toml, 4 hours by default)"
                    .into(),
            );
        }
        Ok(())
    }

    /// [`Self::new_spec`] with no skill approved.
    pub(crate) fn spec(&self) -> GrantSpec {
        self.new_spec(&BTreeSet::new())
    }

    /// The connector's grant spec for these options, for a new grant (the
    /// pair has no live grant): an option left out takes its default.
    /// `approved`: the skill IDs B approved for the shared agents
    /// ([`approved_skills`]), each `auto` unless named with `--skill`;
    /// every other listed skill is `ask` (#391), unlisted skills `ask`,
    /// plain chat `auto` (#444, owner decision 2026-11-23).
    pub(crate) fn new_spec(&self, approved: &BTreeSet<String>) -> GrantSpec {
        let wall_clock = self.wall_clock.unwrap_or(DEFAULT_WALL_CLOCK_S);
        let expires_days = self.expires_days.unwrap_or(DEFAULT_EXPIRES_DAYS);
        let mut skills: BTreeMap<String, SkillPolicy> = approved
            .iter()
            .map(|k| (k.clone(), SkillPolicy::Auto))
            .collect();
        skills.extend(self.skills.iter().cloned());
        GrantSpec {
            agents: self.agents.clone(),
            skills,
            default_skill_policy: self.default_policy.unwrap_or(Policy::Ask).into(),
            plain_chat: Some(self.plain_chat.unwrap_or(Policy::Auto).into()),
            modes: self.modes.clone(),
            spend_usd: self.spend.clone(),
            turns: self.turns,
            // `--wall-clock 0` used to mean no cap; the connector now
            // refuses a missing cap without `--no-wall-clock`.
            wall_clock_s: (!self.no_wall_clock && wall_clock > 0).then_some(wall_clock),
            no_wall_clock: self.no_wall_clock,
            concurrent_tasks: self.concurrent.unwrap_or(DEFAULT_CONCURRENT),
            expires_in_days: (expires_days > 0).then_some(expires_days),
            auto_resubmit: self.auto_resubmit.unwrap_or(0),
            mode3_max_keep_s: self.max_keep_s,
            starter: self.starter_ask(),
            ..GrantSpec::default()
        }
    }

    /// What these options ask for in free tasks: the numbers given, or the
    /// pre-ticked default of a new mode 2 grant
    /// ([`Self::with_starter_default`]), and nothing with `--no-starter`.
    pub(crate) fn starter_ask(&self) -> Option<StarterAsk> {
        if self.no_starter {
            return None;
        }
        if self.starter.is_some() || self.starter_spend.is_some() {
            return Some(StarterAsk {
                tasks: self.starter,
                spend_usd: self.starter_spend.clone(),
            });
        }
        self.starter_default.then(StarterAsk::default)
    }

    /// These options for a **new** grant under `cfg`: with `[starter]` set
    /// up and the grant's modes are mode 2, alone or with mode 3 (the other person pays; the
    /// default for a connector with `[mode2]`), free tasks are pre-ticked
    /// (3 tasks of $0.25) unless `--no-starter` or numbers say otherwise
    /// (starter-tasks.md § 9).
    #[must_use]
    pub(crate) fn with_starter_default(&self, cfg: &daemon::ConnectorConfig) -> Self {
        let modes: Vec<Mode> = if self.modes.is_empty() {
            crate::grant_offer::offered_modes(cfg)
                .into_iter()
                .filter(|m| *m != Mode::AHostsExecution)
                .collect()
        } else {
            self.modes
                .iter()
                .filter_map(|n| Mode::try_from(*n).ok())
                .collect()
        };
        Self {
            starter_default: cfg.starter.is_some() && daemon::config::starter_modes_ok(&modes),
            ..self.clone()
        }
    }

    /// The spec for a new revision of `current`, the requester's live
    /// grant (#392): every field B gave an option for takes it, and every
    /// other field keeps its value in `current`. `configured`: the agents
    /// in connector.toml, which name each shared agent's skills now.
    ///
    /// Pinned by [`pin_to_shown`] once built into the revision B is shown,
    /// so the connector fills nothing in from its own config, and tied to
    /// `current`'s revision, so it is never applied over a revision
    /// B was not shown. A skill configured since `current` was issued keeps
    /// what it was under `current` (its agent's policy for other skills), or
    /// `ask` on an agent newly shared. Where two shared agents had one skill
    /// ID at different policies, the narrower is kept for both (the grant
    /// request has one policy per skill ID).
    ///
    /// # Errors
    ///
    /// A shared agent no longer configured, or a revision `grant issue`
    /// cannot carry over (an agent with its own caps).
    pub(crate) fn reissue_spec(
        &self,
        current: &Grant,
        configured: &[AgentSpec],
    ) -> Result<GrantSpec, String> {
        if let Some(a) = current.agents.iter().find(|a| a.caps.is_some()) {
            return Err(format!(
                "revision {} gives agent {} its own caps, which `grant issue` cannot carry over; revoke the grant and issue a new one",
                current.revision,
                one_line(a.agent_id.as_str())
            ));
        }
        let agents: Vec<String> = if self.agents.is_empty() {
            current
                .agents
                .iter()
                .map(|a| a.agent_id.to_string())
                .collect()
        } else {
            self.agents.clone()
        };
        let named: BTreeMap<&str, SkillPolicy> =
            self.skills.iter().map(|(k, p)| (k.as_str(), *p)).collect();
        let mut skills: BTreeMap<String, SkillPolicy> = BTreeMap::new();
        for id in &agents {
            let Some(cfg) = configured.iter().find(|a| &a.id == id) else {
                return Err(format!(
                    "agent {} is shared now but no longer in connector.toml; name the agents to share with --agent",
                    one_line(id)
                ));
            };
            let was = current.agent(id);
            for k in &cfg.skills {
                let p = named.get(k.id.as_str()).copied().unwrap_or_else(|| {
                    was.map_or(SkillPolicy::Ask, |a| a.skill_policy(Some(&k.id)))
                });
                skills
                    .entry(k.id.clone())
                    .and_modify(|q| *q = narrower(*q, p))
                    .or_insert(p);
            }
        }
        // A named skill no shared agent has: the connector refuses it.
        for (k, p) in &self.skills {
            skills.entry(k.clone()).or_insert(*p);
        }
        let (plain_chat, agent_plain_chat) = self.reissue_plain_chat(current, &agents);
        let default_skill_policy = self.default_policy.map_or_else(
            || {
                current
                    .agents
                    .iter()
                    .map(|a| a.default_skill_policy)
                    .reduce(narrower)
                    .unwrap_or(SkillPolicy::Never)
            },
            Into::into,
        );
        let modes = if self.modes.is_empty() {
            shared_modes(current)?
        } else {
            self.modes.clone()
        };
        let wall_clock_s = if self.no_wall_clock {
            None
        } else {
            self.wall_clock.or(current.caps.wall_clock_s)
        };
        let mode3_max_keep_s = self.reissue_keep(current, &modes);
        let (agent_starter, kept_starter) = self.reissue_starters(current, &agents);
        let (expires_in_days, expires_at) = match self.expires_days {
            Some(0) => (None, None),
            Some(n) => (Some(n), None),
            None => (None, current.expires_at),
        };
        Ok(GrantSpec {
            agents,
            skills,
            default_skill_policy,
            plain_chat,
            agent_plain_chat,
            modes,
            wall_clock_s,
            no_wall_clock: wall_clock_s.is_none(),
            concurrent_tasks: self.concurrent.unwrap_or(current.concurrent_tasks),
            expires_in_days,
            expires_at,
            wait_s: current.timeouts.approval_s.min(current.timeouts.input_s),
            spend_usd: self
                .spend
                .clone()
                .or_else(|| current.caps.spend_usd.as_ref().map(ToString::to_string)),
            turns: self.turns.or(current.caps.turns),
            auto_resubmit: self
                .auto_resubmit
                .unwrap_or(current.restart.auto_resubmit_max),
            // Pinned, with each agent's skills, to the revision B is shown
            // ([`pin_to_shown`]), once it is built from this spec.
            pinned: false,
            base_grant_id: Some(current.grant_id.clone()),
            base_revision: Some(current.revision),
            expect_new: false,
            agent_skills: BTreeMap::new(),
            mode3_max_keep_s,
            // Numbers B gave replace what the grant has; with none, each
            // agent keeps its own (dropped by the connector, not refused,
            // if the re-issue makes the agent unfit for it); --no-starter
            // removes it. (No `starter`; a skill named nowhere is `ask`, as
            // before C13: the defaults.)
            agent_starter,
            kept_starter,
            ..GrantSpec::default()
        })
    }
}

impl IssueOpts {
    /// A re-issue's free tasks, for the agents it shares: `(asked, kept)`.
    /// With no flag, every agent keeps what it has. `--no-starter` removes
    /// them. `--starter N` asks N for every agent (each keeps its own spend
    /// cap unless `--starter-spend` is given; `0` removes them); a flag with
    /// only `--starter-spend` changes the cap of the agents that already
    /// have free tasks and gives none to the others. The connector drops a
    /// kept one, without refusing, where the agent no longer fits.
    #[allow(clippy::type_complexity)]
    fn reissue_starters(
        &self,
        current: &Grant,
        agents: &[String],
    ) -> (
        BTreeMap<String, StarterAsk>,
        BTreeMap<String, batonly_core::grant::AgentStarter>,
    ) {
        let own = |id: &str| current.agent(id).and_then(|a| a.starter_raw().cloned());
        if self.no_starter {
            return (BTreeMap::new(), BTreeMap::new());
        }
        if self.starter.is_none() && self.starter_spend.is_none() {
            let kept = agents
                .iter()
                .filter_map(|id| own(id).map(|k| (id.clone(), k)))
                .collect();
            return (BTreeMap::new(), kept);
        }
        let mut asked = BTreeMap::new();
        for id in agents {
            let kept = own(id);
            let ask = match (self.starter, kept) {
                (Some(0), _) | (None, None) => continue,
                (Some(n), k) => StarterAsk {
                    tasks: Some(n),
                    spend_usd: self
                        .starter_spend
                        .clone()
                        .or_else(|| k.map(|k| k.spend_usd.to_string())),
                },
                (None, Some(k)) => StarterAsk {
                    tasks: Some(k.tasks),
                    spend_usd: self.starter_spend.clone(),
                },
            };
            asked.insert(id.clone(), ask);
        }
        (asked, BTreeMap::new())
    }

    /// The spend cap of `--starter-spend` must be a dollar amount above
    /// zero, whatever `--starter` says.
    ///
    /// # Errors
    ///
    /// The message for B.
    pub(crate) fn check_starter(&self) -> Result<(), String> {
        daemon::config::validate_starter(
            &StarterAsk {
                tasks: Some(0),
                spend_usd: self.starter_spend.clone(),
            },
            &[Mode::APaysTokens],
            true,
        )
        .map(|_| ())
        .map_err(|r| r.message)
    }

    /// A re-issue's mode 3 keep limit: the one B names, else the current
    /// one while mode 3 stays among `modes`. A limit B names for a grant
    /// without mode 3 is the connector's to refuse.
    fn reissue_keep(&self, current: &Grant, modes: &[u64]) -> Option<u64> {
        self.max_keep_s.or_else(|| {
            current
                .mode3
                .filter(|_| modes.contains(&3))
                .map(|m| m.max_keep_s)
        })
    }

    /// A re-issue's plain chat (#444), as [`GrantSpec::plain_chat`] and
    /// [`GrantSpec::agent_plain_chat`]: `--plain-chat` for every agent, else
    /// each agent of `agents` keeps the policy plain chat has under
    /// `current`, written out (a grant from before #444 has none, so its
    /// default is pinned); an agent this re-issue adds is not a new grant,
    /// so `ask`.
    fn reissue_plain_chat(
        &self,
        current: &Grant,
        agents: &[String],
    ) -> (Option<SkillPolicy>, BTreeMap<String, SkillPolicy>) {
        if let Some(p) = self.plain_chat {
            return (Some(p.into()), BTreeMap::new());
        }
        let each = agents
            .iter()
            .map(|id| {
                let p = current
                    .agent(id)
                    .map_or(SkillPolicy::Ask, AgentGrant::plain_chat_policy);
                (id.clone(), p)
            })
            .collect();
        (None, each)
    }
}

/// The modes every agent of `current` allows (the connector issues one set
/// for all; a grant with different sets narrows to what they share).
///
/// # Errors
///
/// They share none.
fn shared_modes(current: &Grant) -> Result<Vec<u64>, String> {
    let mut agents = current.agents.iter();
    let first: Vec<u64> = agents
        .next()
        .map(|a| a.modes.iter().map(|m| m.number()).collect())
        .unwrap_or_default();
    let rest: Vec<_> = agents.collect();
    let shared: Vec<u64> = first
        .into_iter()
        .filter(|m| {
            rest.iter()
                .all(|a| a.modes.iter().any(|x| x.number() == *m))
        })
        .collect();
    if shared.is_empty() {
        return Err(format!(
            "revision {}'s agents share no mode; name the modes with --mode",
            current.revision
        ));
    }
    Ok(shared)
}

/// How wide a skill policy is: `never`, then `ask`, then `auto`.
fn rank(p: SkillPolicy) -> u8 {
    match p {
        SkillPolicy::Never => 0,
        SkillPolicy::Ask => 1,
        SkillPolicy::Auto => 2,
    }
}

/// The narrower of two skill policies.
fn narrower(a: SkillPolicy, b: SkillPolicy) -> SkillPolicy {
    if rank(b) < rank(a) { b } else { a }
}

/// `peer`'s live grant, the one a `grant issue` makes a new revision of:
/// active (expired or not), and not being revoked.
pub(crate) fn current_grant(dir: &Path, peer: &DeviceId) -> Result<Option<Grant>, String> {
    let grants = daemon::list_grants(dir).map_err(|e| e.to_string())?;
    let sharing = daemon::sharing_grants(dir).ok();
    Ok(grants.into_iter().find_map(|(p, g)| {
        (&p == peer
            && g.status == GrantStatus::Active
            && !sharing.as_ref().is_some_and(|s| s.is_revoking(&g.grant_id)))
        .then_some(g)
    }))
}

/// Before a new grant for `peer`: if the connector holds a current grant
/// for it that can't be read (audit CN-10), nothing of it can carry over,
/// and the connector sets it aside and makes a new grant from the options
/// given. B is told and asked (or `yes`); without a terminal and without
/// `yes`, nothing is issued (exit 2).
fn confirm_over_unreadable(dir: &Path, peer: &PeerRecord, yes: bool) -> Result<(), u8> {
    let id = match daemon::unreadable_grant(dir, &peer.device_id) {
        Ok(None) => return Ok(()),
        Ok(Some(id)) => id,
        Err(e) => return Err(fail(&e.to_string())),
    };
    eprintln!("{}", unreadable_notice(&id, &peer_label(peer)));
    if yes {
        return Ok(());
    }
    if !io::stdin().is_terminal() {
        eprintln!("error: not issued: no terminal to ask; pass --yes to issue it without asking");
        return Err(exit::USAGE);
    }
    if ask_yes("Issue a new grant in its place now? [y/N] ") {
        Ok(())
    } else {
        eprintln!("Not issued; nothing changed.");
        Err(exit::NOT_DONE)
    }
}

/// What B is told before a new grant replaces an unreadable one.
fn unreadable_notice(id: &batonly_core::types::Uuid7, who: &str) -> String {
    format!(
        "The connector's current grant for {who} ({id}) can't be read, so nothing of it carries over: this sets it aside (its open tasks are canceled) and issues a new grant with the defaults and the options you gave, as shown when it is issued."
    )
}

/// `name (device <id>)`, or the device ID when the pairing has no name.
fn peer_label(peer: &PeerRecord) -> String {
    match &peer.name {
        Some(n) => device_label(n, &peer.device_id),
        None => peer.device_id.to_string(),
    }
}

/// `name (device <id>)` with the name cleaned and capped (AD-03), or the
/// device ID alone when nothing visible is left of it.
fn device_label(name: &str, id: &DeviceId) -> String {
    match batonly_client::cards::clean_device_name(name) {
        Some(n) => format!("{n} (device {id})"),
        None => id.to_string(),
    }
}

/// Ask `question` at the terminal: whether B answered yes.
fn ask_yes(question: &str) -> bool {
    eprint!("{question}");
    let _ = io::stderr().flush();
    let mut line = String::new();
    matches!(io::stdin().lock().read_line(&mut line), Ok(n) if n > 0)
        && matches!(line.trim(), "y" | "Y" | "yes" | "Yes")
}

/// Each agent's skills and their policies in `g`, by agent ID: what a
/// pinned spec carries so the connector grants each agent exactly what
/// was shown ([`GrantSpec::agent_skills`]).
pub(crate) fn agent_skills(g: &Grant) -> BTreeMap<String, BTreeMap<String, SkillPolicy>> {
    g.agents
        .iter()
        .map(|a| (a.agent_id.to_string(), a.skills.clone()))
        .collect()
}

/// `spec` pinned to `shown`, the revision B is shown: the expiry shown is
/// the one issued, however long the command waits in the queue, and each
/// agent gets the skill policies shown for it; the connector fills nothing
/// in from its config.
pub(crate) fn pin_to_shown(spec: &mut GrantSpec, shown: &Grant) {
    spec.pinned = true;
    spec.expires_at = shown.expires_at;
    spec.expires_in_days = None;
    spec.agent_skills = agent_skills(shown);
    // Each agent's plain chat as shown; an agent shown without one keeps
    // none (the connector never fills it in).
    spec.plain_chat = None;
    spec.agent_plain_chat = shown
        .agents
        .iter()
        .filter_map(|a| a.plain_chat.map(|p| (a.agent_id.to_string(), p)))
        .collect();
    // Each agent's free tasks as shown: one the re-issue merely keeps stays
    // "kept" (the connector then does not need the starter key for an
    // unrelated change), any other is asked for exactly as shown.
    let mut kept = BTreeMap::new();
    let mut asked = BTreeMap::new();
    for a in &shown.agents {
        let Some(st) = a.starter_raw() else { continue };
        let id = a.agent_id.to_string();
        if spec.kept_starter.get(&id) == Some(st) {
            kept.insert(id, st.clone());
        } else {
            asked.insert(
                id,
                StarterAsk {
                    tasks: Some(st.tasks),
                    spend_usd: Some(st.spend_usd.to_string()),
                },
            );
        }
    }
    spec.starter = None;
    spec.kept_starter = kept;
    spec.agent_starter = asked;
}

/// The skill IDs B approved (`batonly connector skills approve`,
/// #427) for the agents a new grant shares (`agents`; empty: every agent
/// in `cfg`) and that each one lists in connector.toml: the skills a new
/// grant makes `auto` by default (#444). A skill ID two shared agents list
/// counts only when both approved it, since the grant spec has one
/// policy per skill ID. An approval that can't be read approves nothing
/// (its skills stay `ask`), said on standard error.
pub(crate) fn approved_skills(
    dir: &Path,
    cfg: &daemon::ConnectorConfig,
    agents: &[String],
) -> BTreeSet<String> {
    let (approved, unreadable) = daemon::pair_invite::approved_skills(dir, &cfg.agents, agents);
    for (agent, why) in unreadable {
        eprintln!(
            "warning: the skills approved for agent {} can't be read ({}), so the grant shares its skills as ask",
            one_line(&agent),
            one_line(&why)
        );
    }
    approved
}

/// The approved skills a new grant makes `auto` ([`approved_skills`]),
/// from connector.toml in `dir`; none when it is not there or does not
/// load (the connector would not start with it either).
pub(crate) fn approved_for_new_grant(dir: &Path, agents: &[String]) -> BTreeSet<String> {
    match daemon::ConnectorConfig::load(&daemon::config_path(dir)) {
        Ok(cfg) => approved_skills(dir, &cfg, agents),
        Err(_) => BTreeSet::new(),
    }
}

/// What a new grant issues where B named nothing (#444), for B to see
/// before it is queued: plain chat, the approved skills made `auto`, and
/// the other skills.
pub(crate) fn new_grant_defaults(opts: &IssueOpts, approved: &BTreeSet<String>) -> String {
    let spec = opts.new_spec(approved);
    let auto: Vec<String> = approved
        .iter()
        .filter(|k| !opts.skills.iter().any(|(n, _)| n == *k))
        .map(|k| one_line(k))
        .collect();
    let approved = if auto.is_empty() {
        "no approved skills".to_owned()
    } else {
        format!("approved skills auto ({})", auto.join(", "))
    };
    let named = if opts.skills.is_empty() {
        String::new()
    } else {
        let n: Vec<String> = opts
            .skills
            .iter()
            .map(|(k, p)| format!("{}={}", one_line(k), policy(*p)))
            .collect();
        format!(", named {}", n.join(", "))
    };
    format!(
        "  new grant: plain chat {}, {approved}{named}, other listed skills ask, unlisted skills {}",
        policy(spec.plain_chat.unwrap_or(spec.default_skill_policy)),
        policy(spec.default_skill_policy)
    )
}

/// On a re-issue that sets `--default-policy` without `--plain-chat`, for
/// each agent whose current revision has no `plain_chat` (issued before
/// #444): the plain-chat policy is pinned at its current value, so
/// `--default-policy` no longer changes it (#444).
pub(crate) fn plain_chat_pinned_notes(current: &Grant, opts: &IssueOpts) -> Vec<String> {
    if opts.default_policy.is_none() || opts.plain_chat.is_some() {
        return Vec::new();
    }
    current
        .agents
        .iter()
        .filter(|a| a.plain_chat.is_none())
        .map(|a| {
            format!(
                "  note: agent {}: plain chat stays {}; use --plain-chat to change it (--default-policy now covers only skills the grant does not list)",
                one_line(a.agent_id.as_str()),
                policy(a.plain_chat_policy())
            )
        })
        .collect()
}

/// Re-issuing `peer`'s live grant `current`: build the new revision from
/// it and `opts`, show B what changes, and ask (or go ahead with `yes`).
/// The spec to queue, or the exit code when nothing is issued.
fn confirm_reissue(
    dir: &Path,
    peer: &PeerRecord,
    current: &Grant,
    opts: &IssueOpts,
    yes: bool,
) -> Result<GrantSpec, u8> {
    let path = daemon::config_path(dir);
    let cfg = daemon::ConnectorConfig::load(&path).map_err(|e| {
        fail(&format!(
            "re-issuing reads {} to show what changes: {e}",
            path.display()
        ))
    })?;
    let mut spec = opts
        .reissue_spec(current, &cfg.agents)
        .map_err(|e| fail(&e))?;
    let modes = crate::grant_offer::offered_modes(&cfg);
    let next = spec
        .to_grant(&GrantDraft {
            agents: &cfg.agents,
            offered_modes: &modes,
            provider: current.provider.clone(),
            requester: current.requester.clone(),
            grant_id: current.grant_id.clone(),
            revision: current.revision + 1,
            now: Timestamp::now(),
            starter_key_bound: cfg.starter.is_some(),
        })
        .map_err(|e| fail(&format!("the grant would be refused: {e}")))?;
    pin_to_shown(&mut spec, &next);
    let name = peer_label(peer);
    let changes = grant_diff(current, &next, wall_clock_ceiling(dir));
    let widened = unnamed_widenings(current, &next, opts);
    eprintln!(
        "Changes to the grant for {name}, revision {} to {}:",
        current.revision, next.revision
    );
    if changes.is_empty() {
        eprintln!("  none (issuing it again sends the same grant as a new revision)");
    }
    for l in &changes {
        eprintln!("{l}");
    }
    for l in &widened {
        eprintln!("{l}");
    }
    for l in plain_chat_pinned_notes(current, opts) {
        eprintln!("{l}");
    }
    for l in starter_notes(dir, &cfg, &next) {
        eprintln!("{l}");
    }
    eprintln!("{SKILLS_NOTE}");
    if yes && !widened.is_empty() {
        eprintln!(
            "error: not issued: it would widen a skill you did not name; set it with --skill ID=POLICY, or set other skills with --default-policy (a skill no longer in connector.toml can only be covered that way, or by adding it back)"
        );
        return Err(exit::USAGE);
    }
    if yes {
        return Ok(spec);
    }
    if !io::stdin().is_terminal() {
        eprintln!("error: not issued: no terminal to ask; pass --yes to issue it without asking");
        return Err(exit::USAGE);
    }
    if ask_yes("Issue this revision now? [y/N] ") {
        Ok(spec)
    } else {
        eprintln!(
            "Not issued; the grant stays at revision {}.",
            current.revision
        );
        Err(exit::NOT_DONE)
    }
}

/// What a running connector says of free tasks: its starter key's state
/// (`ok`, `missing`, `failed`) and today's daily budget. `None` when no
/// connector runs here or it does not answer in a few seconds.
pub(crate) fn connector_starter_state(dir: &Path) -> Option<(String, String)> {
    if !daemon::is_running(dir) {
        return None;
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    let body = json!({"op": "starter.status"});
    match rt
        .block_on(crate::queue::submit(dir, &body, Duration::from_secs(10)))
        .ok()?
    {
        CommandOutcome::Done(v) if v["ok"] == true => Some((
            v["starter_budget"]["key"].as_str()?.to_owned(),
            v["starter_budget"]["daily_budget_usd"].as_str()?.to_owned(),
        )),
        _ => None,
    }
}

/// `opts` for a new grant under `cfg`, with free tasks pre-ticked only
/// when the running connector says its starter key is `ok` (a default B did
/// not type must not turn into a refusal); otherwise a note for standard
/// error says why it is not.
pub(crate) fn pre_tick(
    dir: &Path,
    cfg: &daemon::ConnectorConfig,
    opts: &IssueOpts,
) -> (IssueOpts, Option<String>) {
    let ticked = opts.with_starter_default(cfg);
    if !ticked.starter_default {
        return (ticked, None);
    }
    match connector_starter_state(dir) {
        Some((key, _)) if key == "ok" => (ticked, None),
        state => {
            let why = match state {
                Some((key, _)) => format!("the connector's starter key is {key}"),
                None => "no running connector says its starter key works".to_owned(),
            };
            (
                IssueOpts {
                    starter_default: false,
                    ..ticked
                },
                Some(format!(
                    "note: free tasks are not pre-ticked: {why}. Pass --starter 3 once it is ok, or see `batonly starter status`"
                )),
            )
        }
    }
}

/// What B is told before a grant that carries free tasks is confirmed: the
/// most they could cost, against today's daily budget (the running
/// connector's, else `connector.toml`'s). The connector adds its own
/// warnings (the #525 subscription login, a total over the budget) to its
/// reply. Plain lines for standard error; empty without free tasks.
pub(crate) fn starter_notes(dir: &Path, cfg: &daemon::ConnectorConfig, new: &Grant) -> Vec<String> {
    let budget = connector_starter_state(dir)
        .and_then(|(_, b)| b.parse().ok())
        .or_else(|| cfg.starter.as_ref().map(|s| s.daily_budget_usd.clone()))
        .unwrap_or_else(|| "2.00".parse().expect("a valid amount"));
    daemon::config::starter_exposure(new, &budget)
        .map(|e| vec![exposure_line(&e)])
        .unwrap_or_default()
}

/// One line for B: what free tasks could cost.
fn exposure_line(e: &daemon::config::StarterExposure) -> String {
    format!(
        "  free tasks: you pay for up to ${} per person (each agent's tasks, at their caps); your daily budget for free tasks, across everyone, is ${}",
        clean_line(&e.per_person_usd),
        clean_line(&e.daily_budget_usd)
    )
}

/// Warnings for skills whose policy widens from `old` to `new` though B
/// named neither the skill (`--skill`) nor other skills
/// (`--default-policy`): a skill removed from connector.toml falls to the
/// agent's policy for other skills, which may be wider than it was (#392).
pub(crate) fn unnamed_widenings(old: &Grant, new: &Grant, opts: &IssueOpts) -> Vec<String> {
    if opts.default_policy.is_some() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for a in &new.agents {
        let Some(was) = old.agent(a.agent_id.as_str()) else {
            continue;
        };
        let ids: std::collections::BTreeSet<&String> =
            was.skills.keys().chain(a.skills.keys()).collect();
        for k in ids {
            // A skill B named sets this agent's policy only while this
            // agent still lists it; dropped from it, a task naming it here
            // falls to other skills, which B did not name.
            if a.skills.contains_key(k) && opts.skills.iter().any(|(n, _)| n == k) {
                continue;
            }
            let (from, to) = (was.skill_policy(Some(k)), a.skill_policy(Some(k)));
            if rank(to) > rank(from) {
                let why = if a.skills.contains_key(k) {
                    ""
                } else {
                    " (it is no longer in connector.toml, so a task naming it falls to other skills)"
                };
                out.push(format!(
                    "  warning: skill {} (agent {}) widens{why}: {} → {}",
                    one_line(k),
                    one_line(a.agent_id.as_str()),
                    policy(from),
                    policy(to)
                ));
            }
        }
    }
    out
}

/// What changes from `old` to `new`, one line per field, for B to confirm a
/// re-issue (#392): agents, each skill's policy (as a task naming it is
/// treated, so a skill moving into or out of the list shows only if its
/// policy changes), other skills, modes, caps, concurrency, expiry,
/// automatic resubmission and the approval wait. Empty: nothing changes.
#[allow(clippy::too_many_lines)] // one line per field, in order
pub(crate) fn grant_diff(old: &Grant, new: &Grant, ceiling: Option<u64>) -> Vec<String> {
    let mut out = Vec::new();
    let mut change = |what: String, from: String, to: String| {
        if from != to {
            out.push(format!("  {what}: {from} → {to}"));
        }
    };
    let modes = |a: &batonly_core::grant::AgentGrant| {
        format!(
            "{:?}",
            a.modes.iter().map(|m| m.number()).collect::<Vec<_>>()
        )
    };
    for a in &old.agents {
        if new.agent(a.agent_id.as_str()).is_none() {
            change(
                format!("agent {}", one_line(a.agent_id.as_str())),
                "shared".into(),
                "no longer shared".into(),
            );
        }
    }
    for a in &new.agents {
        let id = one_line(a.agent_id.as_str());
        let Some(was) = old.agent(a.agent_id.as_str()) else {
            change(format!("agent {id}"), "not shared".into(), "shared".into());
            for (k, p) in &a.skills {
                change(
                    format!("skill {} (agent {id})", one_line(k)),
                    "-".into(),
                    policy(*p).into(),
                );
            }
            change(
                format!("plain chat (agent {id})"),
                "-".into(),
                plain_chat_text(a),
            );
            change(
                format!("other skills (agent {id})"),
                "-".into(),
                policy(a.default_skill_policy).into(),
            );
            change(format!("modes (agent {id})"), "-".into(), modes(a));
            continue;
        };
        let ids: std::collections::BTreeSet<&String> =
            was.skills.keys().chain(a.skills.keys()).collect();
        for k in ids {
            change(
                format!("skill {} (agent {id})", one_line(k)),
                policy(was.skill_policy(Some(k))).into(),
                policy(a.skill_policy(Some(k))).into(),
            );
        }
        // A plain-chat policy pinned from the default (a grant from before
        // #444) shows as a change of form, `never (as other skills) →
        // never`, so B sees it is now its own setting.
        change(
            format!("plain chat (agent {id})"),
            plain_chat_text(was),
            plain_chat_text(a),
        );
        change(
            format!("other skills (agent {id})"),
            policy(was.default_skill_policy).into(),
            policy(a.default_skill_policy).into(),
        );
        change(format!("modes (agent {id})"), modes(was), modes(a));
    }
    let wall = |c: &Caps| match (c.wall_clock_s, ceiling) {
        (Some(w), _) => format!("{w} s"),
        (None, Some(x)) => format!("no cap (the connector's ceiling, {x} s)"),
        (None, None) => "no cap (the connector's ceiling)".into(),
    };
    change(
        "wall clock per task".into(),
        wall(&old.caps),
        wall(&new.caps),
    );
    let spend = |c: &Caps| {
        c.spend_usd
            .as_ref()
            .map_or_else(|| "no cap".into(), |s| format!("${s}"))
    };
    change(
        "model spend per task".into(),
        spend(&old.caps),
        spend(&new.caps),
    );
    let turns = |c: &Caps| c.turns.map_or_else(|| "no cap".into(), |t| t.to_string());
    change(
        "model requests per task".into(),
        turns(&old.caps),
        turns(&new.caps),
    );
    change(
        "tasks at once".into(),
        old.concurrent_tasks.to_string(),
        new.concurrent_tasks.to_string(),
    );
    let until = |g: &Grant| {
        g.expires_at
            .map_or_else(|| "no expiry".into(), |e| e.to_string())
    };
    change("until".into(), until(old), until(new));
    let keep = |g: &Grant| {
        g.mode3
            .map_or_else(|| "no limit".into(), |m| format!("{} s", m.max_keep_s))
    };
    // Only said when either revision has mode 3's block.
    if old.mode3.is_some() || new.mode3.is_some() {
        change(
            "mode 3 sandbox kept for a retry, at most".into(),
            keep(old),
            keep(new),
        );
    }
    let free = |g: &Grant| {
        let v: Vec<String> = g
            .agents
            .iter()
            .filter_map(|a| {
                a.starter_policy().map(|s| {
                    format!(
                        "{}: {} task(s) up to ${} each",
                        one_line(a.agent_id.as_str()),
                        s.tasks,
                        s.spend_usd
                    )
                })
            })
            .collect();
        if v.is_empty() {
            "none".to_owned()
        } else {
            v.join("; ")
        }
    };
    change("free tasks you pay for".into(), free(old), free(new));
    change(
        "interrupted tasks started again".into(),
        format!("up to {}", old.restart.auto_resubmit_max),
        format!("up to {}", new.restart.auto_resubmit_max),
    );
    change(
        "approval wait".into(),
        format!("{} s", old.timeouts.approval_s),
        format!("{} s", new.timeouts.approval_s),
    );
    change(
        "input wait".into(),
        format!("{} s", old.timeouts.input_s),
        format!("{} s", new.timeouts.input_s),
    );
    out
}

/// The `grant.issue` command for the connector's queue.
///
/// A new grant: the connector refuses it if the device has a live grant by
/// the time it runs the command (one queued earlier), instead of making it
/// a revision of that grant with defaults for what B left out (#392).
pub(crate) fn issue_body(peer: &DeviceId, opts: &IssueOpts, approved: &BTreeSet<String>) -> Value {
    let spec = GrantSpec {
        expect_new: true,
        ..opts.new_spec(approved)
    };
    json!({"op": "grant.issue", "peer": peer, "spec": spec})
}

/// What sending a grant command came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GrantSent {
    /// The connector issued (or revoked) it.
    Done,
    /// The connector did not finish it within the wait (or is not
    /// running): it stays queued, or running, and finishes on its own.
    Queued,
    /// The connector refused it, or the queue could not be written.
    Failed,
}

/// Where a grant command's result goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Out {
    /// The grant as JSON on standard output.
    Json,
    /// A summary on standard output.
    Text,
    /// A summary on standard error (standard output has other JSON).
    Stderr,
}

/// Put a grant command on the connector's queue, wait up to `wait` seconds
/// for a running connector to finish it, and print the outcome: the grant,
/// and for a revocation the tasks it canceled.
pub(crate) async fn submit_grant_command(
    dir: &Path,
    body: &Value,
    wait: u64,
    out: Out,
) -> GrantSent {
    // Not running: queued for when it starts, nothing to wait for.
    let wait = if daemon::is_running(dir) {
        Duration::from_secs(wait)
    } else {
        Duration::ZERO
    };
    match crate::queue::submit_observed(dir, body, wait, progress).await {
        Ok(CommandOutcome::Done(v)) if v["ok"] == true => {
            // The connector's warnings for B go to standard error whatever
            // the output, so standard output stays the grant.
            for w in grant_warnings(&v) {
                eprintln!("warning: {w}");
            }
            // What the connector holds as free tasks' cost, with its own
            // (running) budget; on standard error whatever the output.
            if let Ok(e) = serde_json::from_value::<daemon::config::StarterExposure>(
                v["starter_exposure"].clone(),
            ) {
                eprintln!("{}", exposure_line(&e));
            }
            if out == Out::Json {
                if body["op"] == "grant.revoke" {
                    // The grant, the tasks the revocation canceled, and
                    // whether it finished one that had started earlier.
                    let mut o = json!({
                        "grant": v["grant"],
                        "canceled": v.get("canceled").cloned().unwrap_or_else(|| json!([])),
                        "resumed": v["resumed"] == true,
                    });
                    if let Some(id) = v.get("unreadable_grant") {
                        o["unreadable_grant"] = id.clone();
                    }
                    print_json(&o);
                } else {
                    print_json(&v["grant"]);
                }
            } else {
                let ceiling = wall_clock_ceiling(dir);
                let mut lines = Grant::from_value(&v["grant"])
                    .map(|g| grant_lines(&g, ceiling))
                    .unwrap_or_default();
                if let Some(id) = v["unreadable_grant"].as_str() {
                    lines.push(format!(
                        "The stored grant {id} could not be read, so no signed revocation could be sent to the requester. It is set aside: the requester's tasks under it are refused, and its runtime token is dropped."
                    ));
                }
                if let Some(c) = v["canceled"].as_array() {
                    lines.push(canceled_line(c));
                }
                if v["resumed"] == true {
                    lines.push(
                        "  finished its revocation, which had started earlier and not completed"
                            .to_owned(),
                    );
                }
                for l in lines {
                    if out == Out::Stderr {
                        eprintln!("{l}");
                    } else {
                        println!("{l}");
                    }
                }
            }
            GrantSent::Done
        }
        Ok(CommandOutcome::Done(v)) => {
            // A refusal with a stable code says it (`[starter_key_missing]`),
            // so a script can key on it.
            fail(&crate::commands::refusal_line(&v));
            GrantSent::Failed
        }
        Ok(CommandOutcome::Queued(st)) => {
            eprintln!("{}", still_queued(st));
            GrantSent::Queued
        }
        Err(e) => {
            fail(&e.to_string());
            GrantSent::Failed
        }
    }
}

/// The warnings the connector returned with a grant it issued.
fn grant_warnings(v: &Value) -> Vec<String> {
    v["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(crate::commands::clean_line)
        .collect()
}

/// The tasks a revocation canceled, for people.
fn canceled_line(tasks: &[Value]) -> String {
    let ids: Vec<&str> = tasks.iter().filter_map(Value::as_str).collect();
    match ids.len() {
        0 => "  no running tasks to cancel".to_owned(),
        1 => format!("  1 task canceled: {}", ids[0]),
        n => format!("  {n} tasks canceled: {}", ids.join(", ")),
    }
}

/// How a grant's unfinished revocation can be retried, for `grant list`.
#[derive(Debug, Clone, Copy)]
enum Retry<'a> {
    /// `batonly grant revoke <peer>` retries it now.
    Command(&'a DeviceId),
    /// The peer is no longer paired (it unpaired, or its key rotated): only
    /// the connector's own retries, at each tick, finish it.
    Connector,
}

/// [`grant_lines`] for `grant list`, naming the requester by its pairing's
/// display name (`name`, when the device is paired and named) with its
/// device ID after it (#398); `revoking`: the grant's revocation has
/// started and not finished, and how it is retried.
fn listed_lines(
    g: &Grant,
    ceiling: Option<u64>,
    revoking: Option<Retry<'_>>,
    name: Option<&str>,
) -> Vec<String> {
    listed_lines_at(g, Timestamp::now(), ceiling, revoking, name)
}

fn listed_lines_at(
    g: &Grant,
    now: Timestamp,
    ceiling: Option<u64>,
    revoking: Option<Retry<'_>>,
    name: Option<&str>,
) -> Vec<String> {
    let mut lines = grant_lines_at(g, now, ceiling);
    let status = if revoking.is_some() {
        "revoking: not finished"
    } else {
        status_word(g, now)
    };
    if let Some(first) = lines.first_mut() {
        *first = header(g, status, name);
    }
    if let Some(retry) = revoking {
        let how = match retry {
            Retry::Command(peer) => format!("`batonly grant revoke {peer}` retries it now"),
            Retry::Connector => {
                "its requester is no longer paired, so the connector retries it on its own at each tick (its log says why it fails)".to_owned()
            }
        };
        lines.insert(
            1,
            format!(
                "  its revocation has not finished: its requester keeps the agent until then; {how}"
            ),
        );
    }
    lines
}

pub(crate) fn print_grant(g: &Grant, ceiling: Option<u64>) {
    for l in grant_lines(g, ceiling) {
        println!("{l}");
    }
}

/// A grant, for people: who, which agents and skills, modes and caps.
/// `ceiling`: the connector's wall-clock ceiling, named where the grant
/// sets no wall-clock cap (`None`: not known).
pub(crate) fn grant_lines(g: &Grant, ceiling: Option<u64>) -> Vec<String> {
    grant_lines_at(g, Timestamp::now(), ceiling)
}

/// [`grant_lines`] as of `now` (an active grant past its expiry reads
/// `expired`). Text from connector.toml (skill IDs) is cleaned of control
/// characters.
fn grant_lines_at(g: &Grant, now: Timestamp, ceiling: Option<u64>) -> Vec<String> {
    let mut lines = vec![header(g, status_word(g, now), None)];
    // The grant-wide caps first: an agent's own caps, below, replace them.
    lines.push(format!(
        "  caps per task (grant default): {}",
        caps_text(&g.caps, ceiling)
    ));
    lines.push(format!("  at most {} task(s) at once", g.concurrent_tasks));
    for a in &g.agents {
        let skills: Vec<String> = a
            .skills
            .iter()
            .map(|(k, p)| format!("{}={}", clean_name(k), policy(*p)))
            .collect();
        lines.push(format!(
            "  agent {}: modes {:?}, plain chat {}, skills {}, other skills {}",
            clean_name(a.agent_id.as_str()),
            a.modes.iter().map(|m| m.number()).collect::<Vec<_>>(),
            plain_chat_text(a),
            if skills.is_empty() {
                "none".into()
            } else {
                skills.join(", ")
            },
            policy(a.default_skill_policy)
        ));
        if let Some(st) = a.starter_policy() {
            lines.push(format!(
                "    free tasks: you pay for their first {} task(s) on this agent, up to ${} each",
                st.tasks, st.spend_usd
            ));
        }
        // An agent's own caps replace the grant's field by field.
        let own = a.max_caps(&g.caps);
        if own != g.caps {
            lines.push(format!(
                "    caps per task for this agent (instead of the grant default): {}",
                caps_text(&own, ceiling)
            ));
        }
    }
    if let Some(m) = g.mode3 {
        lines.push(format!(
            "  mode 3: a stopped sandbox is kept for a retry for at most {} s",
            m.max_keep_s
        ));
    }
    if g.restart.auto_resubmit_max > 0 {
        lines.push(format!(
            "  an interrupted task is started again up to {} time(s)",
            g.restart.auto_resubmit_max
        ));
    }
    if let Some(e) = g.expires_at {
        lines.push(format!("  until {e}"));
    }
    lines
}

/// An agent's plain-chat policy for people: `plain_chat`, or with none
/// (a grant issued before #444) the default it follows.
fn plain_chat_text(a: &AgentGrant) -> String {
    match a.plain_chat {
        Some(p) => policy(p).to_owned(),
        None => format!("{} (as other skills)", policy(a.default_skill_policy)),
    }
}

/// A grant's state as of `now`, for its summary's first line.
fn status_word(g: &Grant, now: Timestamp) -> &'static str {
    match g.status {
        GrantStatus::Revoked => "revoked",
        GrantStatus::Active if g.expires_at.is_some_and(|e| e <= now) => "expired",
        GrantStatus::Active => "active",
    }
}

/// A grant summary's first line: the grant, its revision and state, and
/// who holds it: the pairing's name with the device ID after it, or the
/// device ID alone.
fn header(g: &Grant, status: &str, name: Option<&str>) -> String {
    let who = match name {
        Some(n) => device_label(n, &g.requester),
        None => g.requester.to_string(),
    };
    format!(
        "Grant {} revision {} ({status}) for {who}",
        g.grant_id, g.revision
    )
}

/// `text` cleaned for one summary line: no control characters, and any
/// newline or tab (which [`clean`] keeps) a space, so it cannot forge lines.
fn one_line(text: &str) -> String {
    clean(text).replace(['\n', '\t'], " ")
}

/// Every per-task cap, set or not: wall clock (with no cap, the
/// connector's ceiling, by its value when known), then spend and model
/// requests (both enforced only in mode 2).
fn caps_text(c: &Caps, ceiling: Option<u64>) -> String {
    let wall = match (c.wall_clock_s, ceiling) {
        (Some(w), _) => format!("{w} s wall clock"),
        (None, Some(x)) => {
            format!("no wall-clock cap in the grant (the connector's ceiling, {x} s, applies)")
        }
        (None, None) => {
            "no wall-clock cap in the grant (the connector's ceiling applies)".to_owned()
        }
    };
    let spend = c.spend_usd.as_ref().map_or_else(
        || "no spend cap".to_owned(),
        |s| format!("${s} model spend (mode 2)"),
    );
    let turns = c.turns.map_or_else(
        || "no model-request cap".to_owned(),
        |t| format!("{t} model requests (mode 2)"),
    );
    format!("{wall}, {spend}, {turns}")
}

pub(crate) fn policy(p: SkillPolicy) -> &'static str {
    match p {
        SkillPolicy::Auto => "auto",
        SkillPolicy::Ask => "ask",
        SkillPolicy::Never => "never",
    }
}

/// B's line for what expiry did to an agent (#409).
fn expiry_line(st: batonly_connector::sharing::ExpiryState) -> &'static str {
    use batonly_connector::sharing::ExpiryState;
    match st {
        ExpiryState::Freed => "access ended; the agent is free to share again",
        ExpiryState::Finishing => {
            "access ended; a task is still running, and the agent is freed when it ends"
        }
        ExpiryState::ReservedUncleanable => {
            "access ended; this agent stays reserved until you stop sharing"
        }
    }
}

fn list(dir: &Path, json: bool) -> u8 {
    match daemon::list_grants(dir) {
        Ok(gs) => {
            // A revocation that started and has not finished: the grant is
            // stored revoked, but its requester still holds the agent.
            let sharing = daemon::sharing_grants(dir).ok();
            let revoking = |g: &Grant| sharing.as_ref().is_some_and(|s| s.is_revoking(&g.grant_id));
            // The pairings' display names (#398); a device no longer paired
            // has none.
            let names: BTreeMap<DeviceId, String> =
                batonly_relay_client::device_dir::DataDir::new(dir)
                    .load_peers()
                    .0
                    .into_iter()
                    .filter_map(|p| {
                        let n =
                            batonly_client::cards::clean_device_name(p.record.name.as_deref()?)?;
                        Some((p.record.device_id, n))
                    })
                    .collect();
            if json {
                let v: Vec<_> = gs
                    .iter()
                    .map(|(p, g)| {
                        // #409: what expiry did to each agent (stable codes).
                        let expiry: Vec<_> = sharing
                            .as_ref()
                            .map(|s| s.expiry_states(g))
                            .unwrap_or_default()
                            .into_iter()
                            .map(|(agent, st)| json!({"agent": agent, "state": st.code()}))
                            .collect();
                        json!({"peer": p, "name": names.get(p), "grant": g.to_value(), "revoking": revoking(g), "expiry": expiry})
                    })
                    .collect();
                print_json(&v);
            } else if gs.is_empty() {
                println!("No grants.");
            } else {
                let ceiling = wall_clock_ceiling(dir);
                for (p, g) in &gs {
                    let retry = revoking(g).then(|| {
                        if sharing
                            .as_ref()
                            .is_some_and(|s| s.retried_by_connector(&g.grant_id))
                        {
                            Retry::Connector
                        } else {
                            Retry::Command(p)
                        }
                    });
                    for l in listed_lines(g, ceiling, retry, names.get(p).map(String::as_str)) {
                        println!("{l}");
                    }
                    for (agent, st) in sharing
                        .as_ref()
                        .map(|s| s.expiry_states(g))
                        .unwrap_or_default()
                    {
                        println!("  agent {agent}: {} ({})", expiry_line(st), st.code());
                    }
                }
            }
            exit::DONE
        }
        Err(e) => fail(&e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    /// G16 (T-2, T-7): the binding is read only on macOS and only when the
    /// variable is there: a Linux or Windows connector, a connector run by
    /// hand and a terminal-made service never refuse to start because of it.
    #[test]
    fn the_binding_is_read_only_on_macos_and_only_when_set() {
        let exe = Some(std::path::PathBuf::from("/p/batonly"));
        let v = || Some("1:2:3".to_owned());
        assert!(
            super::bound_from(false, v(), exe.clone()).is_none(),
            "off macOS"
        );
        assert!(
            super::bound_from(true, None, exe.clone()).is_none(),
            "no variable"
        );
        assert!(
            super::bound_from(true, v(), None).is_none(),
            "own path unknown"
        );
        assert_eq!(super::bound_from(true, v(), exe).unwrap().1, "1:2:3");
        // The guard lets such a connector run, and runs no cleanup.
        let cleaned = Cell::new(false);
        assert_eq!(super::guard_with(true, || cleaned.set(true)), None);
        assert!(!cleaned.get());
    }

    /// G16 (T-7): a program that is not the bound copy: the cleanup runs
    /// and the connector ends with the done code, whatever the cleanup did.
    #[test]
    fn the_start_guard_cleans_up_and_ends() {
        let cleaned = Cell::new(false);
        assert_eq!(
            super::guard_with(false, || cleaned.set(true)),
            Some(super::exit::DONE)
        );
        assert!(cleaned.get());
    }

    /// G16 (T-7): the watcher acts after two bad looks in a row, not one; a
    /// good look in between starts the count again; the cleanup and the
    /// exit both happen; nothing happens while the program is bound.
    #[test]
    fn the_watcher_needs_two_bad_looks_in_a_row_then_always_leaves() {
        let looks = Cell::new(0);
        let cleaned = Cell::new(0);
        let left = Cell::new(0);
        // good, bad, good, bad, bad: acts on the fifth look only.
        let script = [true, false, true, false, false];
        super::watch_loop(
            || {
                let i = looks.get();
                looks.set(i + 1);
                script[i]
            },
            || {},
            || cleaned.set(cleaned.get() + 1),
            || left.set(left.get() + 1),
        );
        assert_eq!(looks.get(), 5);
        assert_eq!((cleaned.get(), left.get()), (1, 1));
        // One bad look then good until the script ends: never acts.
        let n = Cell::new(0);
        let acted = Cell::new(false);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            super::watch_loop(
                || {
                    n.set(n.get() + 1);
                    assert!(n.get() < 6, "end of script");
                    n.get() != 2
                },
                || {},
                || acted.set(true),
                || acted.set(true),
            );
        }));
        assert!(r.is_err() && !acted.get());
    }

    use super::*;

    /// #755: the connector's warnings come out as plain lines; a reply
    /// with none (or not a list) gives none.
    #[test]
    fn a_grant_reply_warnings_are_read() {
        let v = json!({"ok": true, "warnings": ["first\u{7}", "second", 3]});
        assert_eq!(grant_warnings(&v), ["first", "second"]);
        let none: Vec<String> = Vec::new();
        assert_eq!(grant_warnings(&json!({"ok": true})), none);
        assert_eq!(grant_warnings(&json!({"warnings": "x"})), none);
    }

    /// AD-03 leftovers (#721): a peer's name in the connector prompts is
    /// cleaned and capped; one with nothing visible left gives the ID.
    #[test]
    fn a_peers_label_is_cleaned_and_capped() {
        let mut r = crate::pair_own::tests::record();
        r.name = Some(format!("Ma\u{202e}x\u{200b}\u{7}\n{}", "y".repeat(100)));
        let want = format!("Max {}\u{2026} (device {})", "y".repeat(59), r.device_id);
        // The newline becomes a space; 64 characters in all.
        assert_eq!(peer_label(&r), want);
        r.name = Some("\u{200b}\u{7}".into());
        assert_eq!(peer_label(&r), r.device_id.to_string());
    }

    /// A grant summary names the connector's ceiling from connector.toml.
    /// A file the connector would refuse to start with (here: a relay
    /// that is `ws://` to another host) is an error to report, not a
    /// ceiling quietly left out.
    #[test]
    fn a_config_that_does_not_load_is_reported_not_read_as_no_ceiling() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("connector.toml");
        assert_eq!(configured_ceiling(&path), Ok(None));
        let config = "[runtime]\nkind = \"fake\"\n[[agents]]\nid = \"research\"\nname = \"Research\"\n[caps]\ndefault_wall_clock_s = 600\n";
        std::fs::write(&path, config).unwrap();
        assert_eq!(configured_ceiling(&path), Ok(Some(600)));
        std::fs::write(
            &path,
            format!("relay = \"ws://relay.example/v1/ws\"\n{config}"),
        )
        .unwrap();
        let e = configured_ceiling(&path).unwrap_err();
        assert!(
            e.contains("relay in connector.toml (\"ws://relay.example\"): ws:// is allowed only"),
            "{e}"
        );
        assert!(e.contains("ceiling is not shown"), "{e}");
        assert!(e.contains("will not start"), "{e}");
    }

    const EXAMPLE: &str = include_str!("../../../docs/protocol/examples/grant.valid.json");

    /// Before the example's expiry (2027-02-12).
    fn now() -> Timestamp {
        "2026-11-15T00:00:00Z".parse().unwrap()
    }

    fn example() -> Grant {
        Grant::from_json(EXAMPLE).unwrap()
    }

    fn lines(g: &Grant) -> (Vec<String>, String) {
        let l = grant_lines_at(g, now(), None);
        let t = l.join("\n");
        (l, t)
    }

    #[test]
    fn the_summary_shows_every_grant_cap_then_the_agent_caps_that_differ() {
        let (lines, text) = lines(&example());
        assert!(lines[0].ends_with(&format!("(active) for {}", example().requester)));
        assert_eq!(
            lines[1],
            "  caps per task (grant default): 14400 s wall clock, $2.00 model spend (mode 2), 400 model requests (mode 2)",
            "{text}"
        );
        assert_eq!(lines[2], "  at most 2 task(s) at once", "{text}");
        // The agent's own wall clock, the rest from the grant, right after
        // its agent line; nothing grant-wide follows it.
        assert!(lines[3].starts_with("  agent research:"), "{text}");
        assert_eq!(
            lines[4],
            "    caps per task for this agent (instead of the grant default): 3600 s wall clock, $2.00 model spend (mode 2), 400 model requests (mode 2)",
            "{text}"
        );
        assert!(!lines[5..].iter().any(|l| l.contains("caps")), "{text}");
        // No signature material.
        assert!(!text.contains("srjjS3"), "{text}");
        assert!(!text.contains("eyJ"), "{text}");
    }

    #[test]
    fn missing_caps_are_said_and_concurrency_is_always_shown() {
        let mut g = example();
        g.caps = Caps::default();
        g.agents[0].caps = None;
        g.concurrent_tasks = 3;
        let (lines, text) = lines(&g);
        assert_eq!(
            lines[1],
            "  caps per task (grant default): no wall-clock cap in the grant (the connector's ceiling applies), no spend cap, no model-request cap",
            "{text}"
        );
        assert_eq!(
            grant_lines_at(&g, now(), Some(14_400))[1],
            "  caps per task (grant default): no wall-clock cap in the grant (the connector's ceiling, 14400 s, applies), no spend cap, no model-request cap"
        );
        assert_eq!(lines[2], "  at most 3 task(s) at once", "{text}");
        assert!(!text.contains("for this agent"), "{text}");
    }

    #[test]
    fn agent_caps_equal_to_the_grant_are_not_repeated() {
        let mut g = example();
        g.agents[0].caps = Some(Caps {
            wall_clock_s: g.caps.wall_clock_s,
            ..Caps::default()
        });
        assert!(!lines(&g).1.contains("for this agent"));
    }

    #[test]
    fn an_active_grant_past_its_expiry_reads_expired() {
        let mut g = example();
        let exp = g.expires_at.unwrap();
        assert!(grant_lines_at(&g, exp, None)[0].contains("(expired)"));
        assert!(grant_lines_at(&g, exp.plus_seconds(86_400), None)[0].contains("(expired)"));
        assert!(grant_lines_at(&g, exp.plus_seconds(-1), None)[0].contains("(active)"));
        // No expiry: never expired. Revoked stays revoked.
        g.expires_at = None;
        assert!(grant_lines_at(&g, exp.plus_seconds(86_400), None)[0].contains("(active)"));
        g.expires_at = Some(exp);
        g.status = GrantStatus::Revoked;
        assert!(grant_lines_at(&g, exp.plus_seconds(86_400), None)[0].contains("(revoked)"));
    }

    #[test]
    fn grant_list_shows_an_unfinished_revocation_as_revoking() {
        let mut g = example();
        g.status = GrantStatus::Revoked;
        let peer = g.requester.clone();
        let plain = listed_lines(&g, None, None, None);
        assert!(plain[0].contains("(revoked) for "), "{}", plain[0]);
        let l = listed_lines(&g, None, Some(Retry::Command(&peer)), None);
        assert!(l[0].contains("(revoking: not finished) for "), "{}", l[0]);
        assert!(l[0].ends_with(&peer.to_string()), "{}", l[0]);
        assert!(
            l[1].contains(&format!("`batonly grant revoke {peer}` retries it now")),
            "{}",
            l[1]
        );
        assert_eq!(l.len(), plain.len() + 1);
        // Unpaired or rotated away: no command can name it.
        let l = listed_lines(&g, None, Some(Retry::Connector), None);
        assert!(l[0].contains("(revoking: not finished) for "), "{}", l[0]);
        assert!(
            l[1].contains("retries it on its own at each tick"),
            "{}",
            l[1]
        );
        assert!(!l[1].contains("batonly grant revoke"), "{}", l[1]);
    }

    #[test]
    fn grant_list_names_the_pairing_with_the_device_id_after_it() {
        let g = example();
        let id = g.requester.to_string();
        let l = listed_lines_at(&g, now(), None, None, Some("Alex's laptop"));
        assert_eq!(
            l[0],
            format!(
                "Grant {} revision {} (active) for Alex's laptop (device {id})",
                g.grant_id, g.revision
            )
        );
        // Unnamed or no longer paired: the ID alone, as before.
        assert!(listed_lines_at(&g, now(), None, None, None)[0].ends_with(&format!("for {id}")));
        // A name cannot forge a line or hide the state.
        let l = listed_lines_at(
            &g,
            now(),
            None,
            Some(Retry::Command(&g.requester)),
            Some("x) for y\n  caps per task"),
        );
        assert!(
            l[0].contains("(revoking: not finished) for x) for y   caps per task (device "),
            "{}",
            l[0]
        );
        assert!(!l[0].contains('\n'));
    }

    const CONFIG: &str = "[runtime]\nkind = \"fake\"\n[[agents]]\nid = \"research\"\nskills = [{ id = \"summarise\" }, { id = \"send-email\" }]\n";

    fn opts() -> IssueOpts {
        IssueOpts {
            agents: Vec::new(),
            skills: Vec::new(),
            default_policy: None,
            wall_clock: None,
            no_wall_clock: false,
            concurrent: None,
            expires_days: None,
            modes: Vec::new(),
            spend: None,
            turns: None,
            auto_resubmit: None,
            plain_chat: None,
            max_keep_s: None,
            starter: None,
            starter_spend: None,
            no_starter: false,
            starter_default: false,
        }
    }

    /// The grant `spec` makes under `cfg` as revision `revision` at `now()`.
    fn build(cfg: &daemon::ConnectorConfig, spec: &GrantSpec, revision: u64) -> Grant {
        let g = example();
        spec.to_grant(&GrantDraft {
            agents: &cfg.agents,
            offered_modes: &[batonly_core::types::Mode::BHosts],
            provider: g.provider.clone(),
            requester: g.requester.clone(),
            grant_id: g.grant_id.clone(),
            revision,
            now: now(),
            starter_key_bound: false,
        })
        .unwrap()
    }

    /// Revision 1 as `grant issue A --skill send-email=ask --concurrent 3
    /// --wall-clock 1800 --expires-days 30 --auto-resubmit 1`.
    fn first(cfg: &daemon::ConnectorConfig) -> Grant {
        let mut o = opts();
        o.skills = vec![
            ("summarise".into(), SkillPolicy::Auto),
            ("send-email".into(), SkillPolicy::Ask),
        ];
        o.concurrent = Some(3);
        o.wall_clock = Some(1800);
        o.expires_days = Some(30);
        o.auto_resubmit = Some(1);
        build(cfg, &o.spec(), 1)
    }

    #[test]
    fn a_new_grant_shares_listed_skills_as_ask() {
        let cfg = daemon::ConnectorConfig::parse(CONFIG).unwrap();
        let g = build(&cfg, &opts().spec(), 1);
        assert_eq!(g.agents[0].skills["summarise"], SkillPolicy::Ask);
        assert_eq!(g.agents[0].skills["send-email"], SkillPolicy::Ask);
        // #444: unlisted skills `ask`, plain chat `auto`.
        assert_eq!(g.agents[0].default_skill_policy, SkillPolicy::Ask);
        assert_eq!(g.agents[0].plain_chat, Some(SkillPolicy::Auto));
        assert_eq!(g.caps.wall_clock_s, Some(3600));
        assert_eq!(g.concurrent_tasks, 2);
        assert_eq!(g.expires_at, Some(now().plus_seconds(90 * 86_400)));
    }

    /// #444 (owner decision 2026-11-23): a new grant makes each skill B
    /// approved for the agent `auto` and every other listed skill `ask`,
    /// plain chat `auto`, unlisted skills `ask`; each one B names wins.
    #[test]
    fn a_new_grant_makes_approved_skills_and_plain_chat_auto() {
        let cfg = daemon::ConnectorConfig::parse(CONFIG).unwrap();
        let approved = BTreeSet::from(["summarise".to_owned()]);
        let g = build(&cfg, &opts().new_spec(&approved), 1);
        let a = &g.agents[0];
        assert_eq!(a.skills["summarise"], SkillPolicy::Auto);
        assert_eq!(a.skills["send-email"], SkillPolicy::Ask);
        assert_eq!(a.plain_chat, Some(SkillPolicy::Auto));
        assert_eq!(a.default_skill_policy, SkillPolicy::Ask);
        let line = grant_lines(&g, None).join("\n");
        assert!(
            line.contains(
                "agent research: modes [1], plain chat auto, skills send-email=ask, summarise=auto, other skills ask"
            ),
            "{line}"
        );
        // B's own choices win over the defaults.
        let mut o = opts();
        o.plain_chat = Some(Policy::Never);
        o.default_policy = Some(Policy::Never);
        o.skills = vec![("summarise".into(), SkillPolicy::Ask)];
        let g = build(&cfg, &o.new_spec(&approved), 1);
        let a = &g.agents[0];
        assert_eq!(a.skills["summarise"], SkillPolicy::Ask);
        assert_eq!(a.plain_chat, Some(SkillPolicy::Never));
        assert_eq!(a.default_skill_policy, SkillPolicy::Never);
        // The queued command for a new grant carries them.
        let body = issue_body(&g.requester, &opts(), &approved);
        assert_eq!(body["spec"]["plain_chat"], "auto");
        assert_eq!(body["spec"]["skills"]["summarise"], "auto");
        assert_eq!(body["spec"]["default_skill_policy"], "ask");
        assert_eq!(body["spec"]["expect_new"], true);
    }

    /// #444 review: before a new grant is queued, B is told the defaults
    /// it issues.
    #[test]
    fn a_new_grant_says_its_defaults() {
        let approved = BTreeSet::from(["summarise".to_owned(), "tone".to_owned()]);
        assert_eq!(
            new_grant_defaults(&opts(), &approved),
            "  new grant: plain chat auto, approved skills auto (summarise, tone), other listed skills ask, unlisted skills ask"
        );
        let mut o = opts();
        o.plain_chat = Some(Policy::Never);
        o.default_policy = Some(Policy::Never);
        o.skills = vec![("tone".into(), SkillPolicy::Ask)];
        assert_eq!(
            new_grant_defaults(&o, &approved),
            "  new grant: plain chat never, approved skills auto (summarise), named tone=ask, other listed skills ask, unlisted skills never"
        );
        assert!(new_grant_defaults(&opts(), &BTreeSet::new()).contains("no approved skills"),);
    }

    /// #444: the skills B approved (#427) are read from the approval
    /// store, for the agents shared and listed in connector.toml; none
    /// without an approval, and a changed file withdraws its skill.
    #[test]
    fn approved_skills_come_from_the_approval_store() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = daemon::ConnectorConfig::parse(CONFIG).unwrap();
        assert!(approved_skills(dir.path(), &cfg, &[]).is_empty());
        let cdir = daemon::connector_dir(dir.path());
        let skill = |name: &str, desc: &str| {
            let d = batonly_connector::shared_skills::source_dir(&cdir, "research")
                .unwrap()
                .join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(
                d.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: {desc}\n---\nBody.\n"),
            )
            .unwrap();
        };
        skill("summarise", "Summarise text");
        // Approved but not listed in connector.toml: never in the grant.
        skill("tone", "Calm tone");
        let mut out = Vec::new();
        batonly_connector::shared_skills::cli_approve(
            &cdir,
            "research",
            true,
            &mut std::io::empty(),
            &mut out,
        )
        .unwrap();
        assert_eq!(
            approved_skills(dir.path(), &cfg, &[]),
            BTreeSet::from(["summarise".to_owned()])
        );
        assert_eq!(
            approved_for_new_grant(dir.path(), &[]),
            BTreeSet::new(),
            "no connector.toml in this data directory"
        );
        // Another agent shared: only the ones shared count.
        assert!(approved_skills(dir.path(), &cfg, &["other".into()]).is_empty());
        // Changed since approval: withdrawn, so `ask`.
        skill("summarise", "Summarise text, differently");
        assert!(approved_skills(dir.path(), &cfg, &[]).is_empty());
    }

    #[test]
    fn re_issuing_changes_only_the_fields_named() {
        let cfg = daemon::ConnectorConfig::parse(CONFIG).unwrap();
        let cur = first(&cfg);
        // `grant issue A --expires-days 60`: before #392 this reset
        // send-email to auto, the wall clock to 3600 and concurrency to 2.
        let mut o = opts();
        o.expires_days = Some(60);
        let mut spec = o.reissue_spec(&cur, &cfg.agents).unwrap();
        assert_eq!(spec.base_revision, Some(1));
        let next = build(&cfg, &spec, 2);
        // Pinned to what B is shown before it is queued.
        assert!(!spec.pinned);
        pin_to_shown(&mut spec, &next);
        assert!(spec.pinned);
        assert_eq!(build(&cfg, &spec, 2), next);
        assert_eq!(next.agents, cur.agents);
        assert_eq!(next.caps, cur.caps);
        assert_eq!(next.concurrent_tasks, 3);
        assert_eq!(next.restart.auto_resubmit_max, 1);
        assert_eq!(next.timeouts, cur.timeouts);
        assert_eq!(next.expires_at, Some(now().plus_seconds(60 * 86_400)));
        assert_eq!(
            grant_diff(&cur, &next, None),
            [format!(
                "  until: {} → {}",
                cur.expires_at.unwrap(),
                next.expires_at.unwrap()
            )]
        );
        // Nothing named: the same grant, the expiry kept to the moment.
        let same = build(&cfg, &opts().reissue_spec(&cur, &cfg.agents).unwrap(), 2);
        assert_eq!(same.expires_at, cur.expires_at);
        assert_eq!(grant_diff(&cur, &same, None), Vec::<String>::new());
        // One skill named: only it changes, and the diff says so.
        let mut o = opts();
        o.skills = vec![("send-email".into(), SkillPolicy::Auto)];
        let next = build(&cfg, &o.reissue_spec(&cur, &cfg.agents).unwrap(), 2);
        assert_eq!(next.agents[0].skills["summarise"], SkillPolicy::Auto);
        assert_eq!(
            grant_diff(&cur, &next, None),
            ["  skill send-email (agent research): ask → auto"]
        );
        // The rest, each named.
        let mut o = opts();
        o.wall_clock = Some(600);
        o.concurrent = Some(1);
        o.expires_days = Some(0);
        o.default_policy = Some(Policy::Never);
        let next = build(&cfg, &o.reissue_spec(&cur, &cfg.agents).unwrap(), 2);
        let d = grant_diff(&cur, &next, None).join("\n");
        assert!(d.contains("  wall clock per task: 1800 s → 600 s"), "{d}");
        assert!(d.contains("  tasks at once: 3 → 1"), "{d}");
        assert!(d.contains(" → no expiry"), "{d}");
        assert!(
            d.contains("  other skills (agent research): ask → never"),
            "{d}"
        );
        // Plain chat keeps its own policy (#444).
        assert!(!d.contains("plain chat"), "{d}");
        assert_eq!(next.agents[0].plain_chat, Some(SkillPolicy::Auto));
        assert!(!d.contains("skill send-email"), "{d}");
    }

    /// #444: a re-issue copies each skill's policy and the plain-chat
    /// policy (never the new-grant defaults, even for a skill approved
    /// since); `--plain-chat` changes plain chat for every shared agent; an
    /// agent the re-issue adds gets skills and plain chat `ask`.
    #[test]
    fn re_issuing_copies_plain_chat_and_skill_policies() {
        let two = daemon::ConnectorConfig::parse(&format!(
            "{CONFIG}[[agents]]\nid = \"writer\"\nskills = [{{ id = \"draft\" }}]\n"
        ))
        .unwrap();
        let mut o = opts();
        o.agents = vec!["research".into()];
        o.plain_chat = Some(Policy::Never);
        // Issued under #391's defaults: send-email `ask`, plain chat never.
        let cur = build(&two, &o.spec(), 1);
        assert_eq!(cur.agents[0].plain_chat, Some(SkillPolicy::Never));
        // Re-issued naming nothing: plain chat and skills as they are.
        let spec = opts().reissue_spec(&cur, &two.agents).unwrap();
        assert_eq!(spec.plain_chat, None);
        assert_eq!(spec.agent_plain_chat["research"], SkillPolicy::Never);
        let next = build(&two, &spec, 2);
        assert_eq!(next.agents, cur.agents);
        assert_eq!(grant_diff(&cur, &next, None), Vec::<String>::new());
        // Writer added: not a new grant, so plain chat and skills `ask`.
        let mut add = opts();
        add.agents = vec!["research".into(), "writer".into()];
        let next = build(&two, &add.reissue_spec(&cur, &two.agents).unwrap(), 2);
        let w = next.agent("writer").unwrap();
        assert_eq!(w.plain_chat, Some(SkillPolicy::Ask));
        assert_eq!(w.skills["draft"], SkillPolicy::Ask);
        assert_eq!(
            next.agent("research").unwrap().plain_chat,
            Some(SkillPolicy::Never)
        );
        let d = grant_diff(&cur, &next, None).join("\n");
        assert!(d.contains("  plain chat (agent writer): - → ask"), "{d}");
        // ... unless B names plain chat, which then applies to every agent.
        add.plain_chat = Some(Policy::Auto);
        let next = build(&two, &add.reissue_spec(&cur, &two.agents).unwrap(), 2);
        assert!(
            next.agents
                .iter()
                .all(|a| a.plain_chat == Some(SkillPolicy::Auto))
        );
        let d = grant_diff(&cur, &next, None).join("\n");
        assert!(
            d.contains("  plain chat (agent research): never → auto"),
            "{d}"
        );
    }

    /// #444: a grant issued before #444 has no `plain_chat`; a re-issue
    /// pins plain chat at its current policy (the default), so
    /// `--default-policy` then changes only unlisted skills, and the CLI
    /// says so. The diff shows the pin.
    #[test]
    fn re_issuing_a_grant_from_before_444_pins_plain_chat() {
        let cfg = daemon::ConnectorConfig::parse(CONFIG).unwrap();
        let mut cur = first(&cfg);
        cur.agents[0].plain_chat = None;
        cur.agents[0].default_skill_policy = SkillPolicy::Ask;
        assert!(
            grant_lines(&cur, None)
                .join("\n")
                .contains("plain chat ask (as other skills)")
        );
        let next = build(&cfg, &opts().reissue_spec(&cur, &cfg.agents).unwrap(), 2);
        assert_eq!(next.agents[0].plain_chat, Some(SkillPolicy::Ask));
        assert_eq!(
            grant_diff(&cur, &next, None),
            ["  plain chat (agent research): ask (as other skills) → ask"]
        );
        assert_eq!(plain_chat_pinned_notes(&cur, &opts()), Vec::<String>::new());
        let mut o = opts();
        o.default_policy = Some(Policy::Never);
        let next = build(&cfg, &o.reissue_spec(&cur, &cfg.agents).unwrap(), 2);
        assert_eq!(next.agents[0].plain_chat, Some(SkillPolicy::Ask));
        assert_eq!(next.agents[0].default_skill_policy, SkillPolicy::Never);
        let notes = plain_chat_pinned_notes(&cur, &o);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(
            notes[0].contains("agent research: plain chat stays ask; use --plain-chat"),
            "{notes:?}"
        );
        // Named: no note, and plain chat takes it.
        o.plain_chat = Some(Policy::Never);
        assert_eq!(plain_chat_pinned_notes(&cur, &o), Vec::<String>::new());
        let next = build(&cfg, &o.reissue_spec(&cur, &cfg.agents).unwrap(), 2);
        assert_eq!(next.agents[0].plain_chat, Some(SkillPolicy::Never));
        // A grant that has plain_chat: no note either.
        let cur = first(&cfg);
        let mut o = opts();
        o.default_policy = Some(Policy::Never);
        assert_eq!(plain_chat_pinned_notes(&cur, &o), Vec::<String>::new());
    }

    #[test]
    fn re_issuing_never_widens_a_skill_b_did_not_name() {
        let cfg = daemon::ConnectorConfig::parse(CONFIG).unwrap();
        let mut cur = first(&cfg);
        cur.agents[0].default_skill_policy = SkillPolicy::Never;
        // B since added a skill to connector.toml; under revision 1 a task
        // naming it fell to "other skills".
        let more = daemon::ConnectorConfig::parse(&CONFIG.replace(
            "{ id = \"send-email\" }",
            "{ id = \"send-email\" }, { id = \"shell\" }",
        ))
        .unwrap();
        let next = build(&more, &opts().reissue_spec(&cur, &more.agents).unwrap(), 2);
        assert_eq!(next.agents[0].skills["shell"], SkillPolicy::Never);
        assert_eq!(grant_diff(&cur, &next, None), Vec::<String>::new());
        // With "other skills" ask, it stays ask.
        cur.agents[0].default_skill_policy = SkillPolicy::Ask;
        let next = build(&more, &opts().reissue_spec(&cur, &more.agents).unwrap(), 2);
        assert_eq!(next.agents[0].skills["shell"], SkillPolicy::Ask);
        // A skill removed from connector.toml drops out; a task naming it
        // falls to "other skills" (never), which the diff shows.
        let fewer =
            daemon::ConnectorConfig::parse(&CONFIG.replace(", { id = \"send-email\" }", ""))
                .unwrap();
        let mut cur = first(&cfg);
        cur.agents[0].default_skill_policy = SkillPolicy::Never;
        let next = build(
            &fewer,
            &opts().reissue_spec(&cur, &fewer.agents).unwrap(),
            2,
        );
        assert!(!next.agents[0].skills.contains_key("send-email"));
        assert_eq!(
            grant_diff(&cur, &next, None),
            ["  skill send-email (agent research): ask → never"]
        );
        // Narrowing is no warning; but with other skills `ask`, a removed
        // `never` skill would widen: warned, unless B set other skills.
        assert_eq!(
            unnamed_widenings(&cur, &next, &opts()),
            Vec::<String>::new()
        );
        let mut cur = first(&cfg);
        cur.agents[0].default_skill_policy = SkillPolicy::Ask;
        cur.agents[0]
            .skills
            .insert("send-email".into(), SkillPolicy::Never);
        let next = build(
            &fewer,
            &opts().reissue_spec(&cur, &fewer.agents).unwrap(),
            2,
        );
        let w = unnamed_widenings(&cur, &next, &opts());
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(
            w[0].contains(
                "skill send-email (agent research) widens (it is no longer in connector.toml"
            ),
            "{}",
            w[0]
        );
        assert!(w[0].ends_with("never → ask"), "{}", w[0]);
        let mut o = opts();
        o.default_policy = Some(Policy::Never);
        assert_eq!(unnamed_widenings(&cur, &next, &o), Vec::<String>::new());
        // A skill B named is B's choice.
        let mut o = opts();
        o.skills = vec![("summarise".into(), SkillPolicy::Auto)];
        let mut lower = first(&cfg);
        lower.agents[0]
            .skills
            .insert("summarise".into(), SkillPolicy::Ask);
        let next = build(&cfg, &o.reissue_spec(&lower, &cfg.agents).unwrap(), 2);
        assert_eq!(unnamed_widenings(&lower, &next, &o), Vec::<String>::new());
    }

    /// #430 review: a skill B named covers an agent only while that agent
    /// still lists it. Dropped from one of two agents, it falls to that
    /// agent's other skills there, which B did not name: warned.
    #[test]
    fn a_named_skill_dropped_from_one_agent_still_warns_for_it() {
        let both =
            format!("{CONFIG}[[agents]]\nid = \"writer\"\nskills = [{{ id = \"send-email\" }}]\n");
        let cfg = daemon::ConnectorConfig::parse(&both).unwrap();
        let mut o = opts();
        o.skills = vec![("send-email".into(), SkillPolicy::Never)];
        o.default_policy = Some(Policy::Ask);
        let cur = build(&cfg, &o.spec(), 1);
        assert_eq!(cur.agents[1].skills["send-email"], SkillPolicy::Never);
        assert_eq!(cur.agents[1].default_skill_policy, SkillPolicy::Ask);
        // `writer` no longer lists send-email; B re-issues naming it.
        let fewer = daemon::ConnectorConfig::parse(
            &both.replace("skills = [{ id = \"send-email\" }]\n", "skills = []\n"),
        )
        .unwrap();
        let mut named = opts();
        named.skills = vec![("send-email".into(), SkillPolicy::Never)];
        let next = build(&fewer, &named.reissue_spec(&cur, &fewer.agents).unwrap(), 2);
        assert_eq!(next.agents[0].skills["send-email"], SkillPolicy::Never);
        assert!(!next.agents[1].skills.contains_key("send-email"));
        let w = unnamed_widenings(&cur, &next, &named);
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(
            w[0].contains(
                "skill send-email (agent writer) widens (it is no longer in connector.toml"
            ),
            "{}",
            w[0]
        );
        assert!(w[0].ends_with("never → ask"), "{}", w[0]);
    }

    /// #430 review: two shared agents list one skill ID at different
    /// policies; the spec has one policy per ID, and it is the narrower,
    /// whichever agent comes first.
    #[test]
    fn a_skill_id_two_agents_hold_at_different_policies_keeps_the_narrower() {
        let both = daemon::ConnectorConfig::parse(&format!(
            "{CONFIG}[[agents]]\nid = \"writer\"\nskills = [{{ id = \"send-email\" }}]\n"
        ))
        .unwrap();
        let base = build(&both, &opts().spec(), 1);
        for (research, writer) in [
            (SkillPolicy::Auto, SkillPolicy::Never),
            (SkillPolicy::Never, SkillPolicy::Auto),
            (SkillPolicy::Ask, SkillPolicy::Auto),
            (SkillPolicy::Auto, SkillPolicy::Ask),
        ] {
            let mut cur = base.clone();
            cur.agents[0].skills.insert("send-email".into(), research);
            cur.agents[1].skills.insert("send-email".into(), writer);
            let spec = opts().reissue_spec(&cur, &both.agents).unwrap();
            let want = narrower(research, writer);
            assert_ne!(want, SkillPolicy::Auto);
            assert_eq!(spec.skills["send-email"], want, "{research:?} / {writer:?}");
            let next = build(&both, &spec, 2);
            assert_eq!(next.agents[0].skills["send-email"], want);
            assert_eq!(next.agents[1].skills["send-email"], want);
        }
    }

    /// #430 review: two shared agents become one spec: other skills take
    /// the narrower policy of the two, and the wait the shorter of the
    /// approval and input waits.
    #[test]
    fn re_issuing_two_agents_keeps_the_narrower_other_skills_and_wait() {
        let two = daemon::ConnectorConfig::parse(&format!(
            "{CONFIG}[[agents]]\nid = \"writer\"\nskills = [{{ id = \"draft\" }}]\n"
        ))
        .unwrap();
        let mut cur = build(&two, &opts().spec(), 1);
        cur.agents[0].default_skill_policy = SkillPolicy::Ask;
        cur.agents[1].default_skill_policy = SkillPolicy::Never;
        cur.timeouts.approval_s = 600;
        cur.timeouts.input_s = 300;
        let spec = opts().reissue_spec(&cur, &two.agents).unwrap();
        assert_eq!(spec.default_skill_policy, SkillPolicy::Never);
        assert_eq!(spec.wait_s, 300);
        cur.agents[1].default_skill_policy = SkillPolicy::Auto;
        let spec = opts().reissue_spec(&cur, &two.agents).unwrap();
        assert_eq!(spec.default_skill_policy, SkillPolicy::Ask);
        // Named, it is B's choice for both.
        let mut o = opts();
        o.default_policy = Some(Policy::Auto);
        let spec = o.reissue_spec(&cur, &two.agents).unwrap();
        assert_eq!(spec.default_skill_policy, SkillPolicy::Auto);
    }

    /// #392 review (L3): the queued spec carries the expiry B was shown as
    /// a moment, not a number of days, so it is the one issued however
    /// long the command waits; and each agent's skills as shown.
    #[test]
    fn the_expiry_shown_is_the_expiry_queued_and_issued() {
        let cfg = daemon::ConnectorConfig::parse(CONFIG).unwrap();
        let cur = first(&cfg);
        let mut o = opts();
        o.expires_days = Some(30);
        let mut spec = o.reissue_spec(&cur, &cfg.agents).unwrap();
        assert_eq!(spec.expires_in_days, Some(30));
        let shown = build(&cfg, &spec, 2);
        pin_to_shown(&mut spec, &shown);
        assert_eq!(spec.expires_at, shown.expires_at);
        assert_eq!(spec.expires_at, Some(now().plus_seconds(30 * 86_400)));
        assert_eq!(spec.agent_skills["research"], shown.agents[0].skills);
        // As queued (JSON) and issued a day later: the same moment.
        let queued: GrantSpec =
            serde_json::from_value(serde_json::to_value(&spec).unwrap()).unwrap();
        assert!(queued.expires_in_days.is_none(), "{queued:?}");
        let g = example();
        let issued = queued
            .to_grant(&GrantDraft {
                agents: &cfg.agents,
                offered_modes: &[batonly_core::types::Mode::BHosts],
                provider: g.provider.clone(),
                requester: g.requester.clone(),
                grant_id: g.grant_id.clone(),
                revision: 2,
                now: now().plus_seconds(86_400),
                starter_key_bound: false,
            })
            .unwrap();
        assert_eq!(issued.expires_at, shown.expires_at);
        assert_eq!(issued.agents, shown.agents);
    }

    #[test]
    fn unreadable_notice_says_nothing_carries_over() {
        let id: batonly_core::types::Uuid7 = batonly_connector::ids::new_id().parse().unwrap();
        let n = unreadable_notice(&id, "Ann (device x)");
        assert!(n.contains(id.as_str()), "{n}");
        assert!(n.contains("nothing of it carries over"), "{n}");
        assert!(n.contains("Ann (device x)"), "{n}");
    }

    #[test]
    fn a_re_issue_names_its_grant_and_a_new_grant_expects_none() {
        let cfg = daemon::ConnectorConfig::parse(CONFIG).unwrap();
        let cur = first(&cfg);
        let spec = opts().reissue_spec(&cur, &cfg.agents).unwrap();
        assert_eq!(spec.base_grant_id.as_ref(), Some(&cur.grant_id));
        assert_eq!(spec.base_revision, Some(1));
        assert!(!spec.expect_new);
        let body = issue_body(&cur.requester, &opts(), &BTreeSet::new());
        assert_eq!(body["spec"]["expect_new"], true, "{body}");
        assert!(body["spec"].get("base_grant_id").is_none(), "{body}");
    }

    #[test]
    fn re_issuing_keeps_only_the_modes_every_agent_shares() {
        use batonly_core::types::Mode;
        let two = daemon::ConnectorConfig::parse(&format!(
            "{CONFIG}[[agents]]\nid = \"writer\"\nskills = [{{ id = \"draft\" }}]\n"
        ))
        .unwrap();
        let mut cur = build(&two, &opts().spec(), 1);
        cur.agents[0].modes = vec![Mode::BHosts, Mode::APaysTokens];
        cur.agents[1].modes = vec![Mode::APaysTokens];
        assert_eq!(opts().reissue_spec(&cur, &two.agents).unwrap().modes, [2]);
        cur.agents[1].modes = vec![];
        let e = opts().reissue_spec(&cur, &two.agents).unwrap_err();
        assert!(e.contains("--mode"), "{e}");
    }

    /// 12e PR 3c: a re-issue keeps mode 3 and its keep limit like every
    /// other field B did not name, drops the limit with the mode, and
    /// shows a change of it.
    #[test]
    fn re_issuing_keeps_mode_3_and_its_keep_limit() {
        use batonly_core::types::Mode;
        let cfg = daemon::ConnectorConfig::parse(CONFIG).unwrap();
        let draft = |spec: &GrantSpec, revision| {
            let g = example();
            spec.to_grant(&GrantDraft {
                agents: &cfg.agents,
                offered_modes: &[Mode::APaysTokens, Mode::AHostsExecution],
                provider: g.provider.clone(),
                requester: g.requester.clone(),
                grant_id: g.grant_id.clone(),
                revision,
                now: now(),
                starter_key_bound: false,
            })
            .unwrap()
        };
        let mut o = opts();
        o.modes = vec![2, 3];
        o.max_keep_s = Some(900);
        let cur = draft(&o.spec(), 1);
        assert_eq!(cur.mode3.map(|m| m.max_keep_s), Some(900));

        // Nothing named: the same modes and limit.
        let spec = opts().reissue_spec(&cur, &cfg.agents).unwrap();
        assert_eq!(
            (spec.modes.as_slice(), spec.mode3_max_keep_s),
            (&[2, 3][..], Some(900))
        );
        let next = draft(&spec, 2);
        assert_eq!(next.mode3, cur.mode3);
        assert_eq!(grant_diff(&cur, &next, None), Vec::<String>::new());

        // A new limit: shown as a change.
        let mut o = opts();
        o.max_keep_s = Some(0);
        let next = draft(&o.reissue_spec(&cur, &cfg.agents).unwrap(), 2);
        assert_eq!(next.mode3.map(|m| m.max_keep_s), Some(0));
        let diff = grant_diff(&cur, &next, None).join("\n");
        assert!(
            diff.contains("mode 3 sandbox kept for a retry, at most: 900 s → 0 s"),
            "{diff}"
        );

        // Mode 3 taken away: the limit goes with it.
        let mut o = opts();
        o.modes = vec![2];
        let spec = o.reissue_spec(&cur, &cfg.agents).unwrap();
        assert_eq!(spec.mode3_max_keep_s, None);
        let next = draft(&spec, 2);
        assert!(next.mode3.is_none());
        let diff = grant_diff(&cur, &next, None).join("\n");
        assert!(diff.contains("900 s → no limit"), "{diff}");
        // A grant without mode 3 says nothing about it, as before.
        let plain = first(&cfg);
        let (_, text) = lines(&plain);
        assert!(!text.contains("mode 3"), "{text}");
    }

    #[test]
    fn re_issuing_refuses_what_it_cannot_carry_over() {
        let cfg = daemon::ConnectorConfig::parse(CONFIG).unwrap();
        let cur = first(&cfg);
        let other = daemon::ConnectorConfig::parse(&CONFIG.replace("research", "writer")).unwrap();
        let e = opts().reissue_spec(&cur, &other.agents).unwrap_err();
        assert!(
            e.contains("no longer in connector.toml") && e.contains("--agent"),
            "{e}"
        );
        let mut own = cur.clone();
        own.agents[0].caps = Some(Caps::default());
        let e = opts().reissue_spec(&own, &cfg.agents).unwrap_err();
        assert!(e.contains("its own caps"), "{e}");
        // An expired grant keeps no past expiry: B gives a new one.
        let mut old = cur.clone();
        old.expires_at = Some(now().plus_seconds(-1));
        let e = opts()
            .reissue_spec(&old, &cfg.agents)
            .unwrap()
            .to_grant(&GrantDraft {
                agents: &cfg.agents,
                offered_modes: &[batonly_core::types::Mode::BHosts],
                provider: cur.provider.clone(),
                requester: cur.requester.clone(),
                grant_id: cur.grant_id.clone(),
                revision: 2,
                now: now(),
                starter_key_bound: false,
            })
            .unwrap_err()
            .0;
        assert!(e.contains("--expires-days"), "{e}");
    }

    #[test]
    fn a_shared_skill_id_at_two_policies_keeps_the_narrower() {
        assert_eq!(
            narrower(SkillPolicy::Auto, SkillPolicy::Ask),
            SkillPolicy::Ask
        );
        assert_eq!(
            narrower(SkillPolicy::Ask, SkillPolicy::Never),
            SkillPolicy::Never
        );
        assert_eq!(
            narrower(SkillPolicy::Never, SkillPolicy::Auto),
            SkillPolicy::Never
        );
        assert_eq!(
            narrower(SkillPolicy::Auto, SkillPolicy::Auto),
            SkillPolicy::Auto
        );
    }

    #[test]
    fn skill_ids_are_printed_clean() {
        let mut g = example();
        let p = g.agents[0].skills.remove("summarise").unwrap();
        g.agents[0]
            .skills
            .insert("sum\u{1b}[2J\u{9b}31m\u{7}marise".into(), p);
        // A newline or tab must not forge a summary line.
        g.agents[0].skills.insert(
            "x\n  caps per task (grant default): no wall-clock cap\tok".into(),
            SkillPolicy::Never,
        );
        let clean = lines(&g);
        assert_eq!(clean.0.len(), lines(&example()).0.len(), "{:?}", clean.0);
        let text = clean.1;
        assert!(text.contains("sum[2J31mmarise=auto"), "{text}");
        assert!(
            text.contains("x   caps per task (grant default): no wall-clock cap ok=never"),
            "{text}"
        );
        assert_eq!(
            text.matches("caps per task (grant default)").count(),
            2,
            "{text}"
        );
        assert!(
            !text.chars().any(|c| c.is_control() && c != '\n'),
            "{text:?}"
        );
    }

    /// The pending view words each approval from its kind code, gives the
    /// view to approve, says when files are not shown in full, words each
    /// collapsed run from its codes, and shows at most so many lines.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn pending_view_words_the_approval_from_its_codes() {
        use batonly_core::text::{Collapsed, CollapsedKind};
        let text = format!("Also copy Dana\n⟨12 blank lines⟩\n{}", "x\n".repeat(60));
        let p = daemon::PendingApproval {
            task_id: "019a7a3e-0000-7000-8000-00000000aaaa".into(),
            requester: "ORzrGjr8HgyE59W8BZKqsK4e62nHDagZVoualL-iw9k"
                .parse()
                .unwrap(),
            agent_id: "research".into(),
            skill_id: Some("send-email".into()),
            kind: daemon::ApprovalKind::Answer,
            message_id: "m".into(),
            parts: Vec::new(),
            context: Vec::new(),
            wait_started: "2026-11-19T00:00:00Z".parse().unwrap(),
            lines: text.lines().count(),
            text,
            hidden: 0,
            unusual: 0,
            many_unusual: false,
            collapsed: vec![Collapsed {
                kind: CollapsedKind::BlankLines,
                count: 12,
                code_points: vec!["U+2800".into()],
            }],
            files: 1,
            ready: false,
            unseen: vec![daemon::Unseen {
                part: 0,
                reason: daemon::UnseenReason::Binary,
            }],
            view: "0123456789abcdef".repeat(4),
            deadline: None,
            extraction_flag: None,
            starter: None,
            requester_withheld_24h: 0,
            reply_check_repeat: false,
            card_name: None,
            card_id: None,
            version: None,
            requester_kind: None,
            requester_typed_name: None,
        };
        let out = pending_text(std::slice::from_ref(&p));
        assert!(
            out.contains("an answer to the agent's question in a task you approved"),
            "{out}"
        );
        // Longer than shown: no view id, `approve` shows it all.
        assert!(!out.contains("0123456789abcdef"), "{out}");
        assert!(out.contains("62 lines, more than shown here: run `batonly connector approve 019a7a3e-0000-7000-8000-00000000aaaa`"), "{out}");
        assert!(out.contains("not shown in full yet"), "{out}");
        assert!(
            out.contains(
                "part 1 is not text, so its contents can't be shown; approving needs --unseen-ack"
            ),
            "{out}"
        );
        assert!(
            out.contains("note: 12 blank lines (U+2800) shown as one ⟨…⟩ marker"),
            "{out}"
        );
        assert!(
            out.contains("  | Also copy Dana\n  | ⟨12 blank lines⟩"),
            "{out}"
        );
        assert_eq!(out.matches("  | ").count(), PENDING_LINES, "{out}");
        assert!(out.contains("… 23 more lines"), "{out}");
        let start = daemon::PendingApproval {
            kind: daemon::ApprovalKind::TaskStart,
            ready: true,
            unseen: Vec::new(),
            collapsed: Vec::new(),
            text: "Send the summary".into(),
            lines: 1,
            ..p.clone()
        };
        let out = pending_text(&[start]);
        assert!(out.contains("view 0123456789abcdef  (1 line)"), "{out}");
        assert!(
            out.contains("a new task; nothing reaches the agent until you approve"),
            "{out}"
        );
        assert!(
            !out.contains("not shown in full") && !out.contains("marker"),
            "{out}"
        );
        assert!(!out.contains("flag:"), "{out}");
        // #424: an extraction flag is shown with the rule.
        let flagged = daemon::PendingApproval {
            extraction_flag: Some("reveal_instructions".into()),
            ..p.clone()
        };
        let out = pending_text(&[flagged]);
        assert!(
            out.contains("  flag: this task's text or answer looks like a direct request for your agent's skill or system instructions (reveal_instructions)"),
            "{out}"
        );
        // #846: the reply check's count and repeat-pause marker.
        assert!(!out.contains("reply check"), "{out}");
        let counted = daemon::PendingApproval {
            requester_withheld_24h: 2,
            reply_check_repeat: true,
            ..p.clone()
        };
        let out = pending_text(&[counted]);
        assert!(
            out.contains(
                "  reply check: 2 replies to this requester were withheld in the last 24 hours"
            ),
            "{out}"
        );
        assert!(out.contains("withheld repeatedly"), "{out}");
        let one = daemon::PendingApproval {
            requester_withheld_24h: 1,
            ..p.clone()
        };
        assert!(pending_text(&[one]).contains("1 reply to this requester was withheld"));
        // Starter tasks: the view says who pays.
        let free = daemon::PendingApproval {
            starter: Some(daemon::StarterPays {
                used: 2,
                of: 3,
                cap_usd: "0.25".parse().unwrap(),
            }),
            ..p
        };
        let out = pending_text(&[free]);
        assert!(
            out.contains("  You pay: free task 2 of 3, up to $0.25"),
            "{out}"
        );
    }
    // ---- 12q PR C: free tasks in the grant commands ----

    /// A connector with `[mode2]` and `[starter]`, which serves mode 2.
    fn starter_cfg(starter: bool) -> daemon::ConnectorConfig {
        let tail = if starter {
            "[starter]\napi_key_env = \"STARTER_KEY\"\n"
        } else {
            ""
        };
        daemon::ConnectorConfig::parse(&format!("{CONFIG}[mode2]\n{tail}")).unwrap()
    }

    /// The grant `spec` makes at a connector serving `offered`, with the
    /// starter key bound.
    fn build_serving(
        cfg: &daemon::ConnectorConfig,
        spec: &GrantSpec,
        offered: &[batonly_core::types::Mode],
        revision: u64,
    ) -> Result<Grant, daemon::config::ConfigError> {
        let g = example();
        spec.to_grant(&GrantDraft {
            agents: &cfg.agents,
            offered_modes: offered,
            provider: g.provider.clone(),
            requester: g.requester.clone(),
            grant_id: g.grant_id.clone(),
            revision,
            now: now(),
            starter_key_bound: true,
        })
    }

    fn m2() -> [batonly_core::types::Mode; 1] {
        [batonly_core::types::Mode::APaysTokens]
    }

    /// #407: `connector deny <task> [--note TEXT]` parses, and the queue
    /// body carries the note only when one was given.
    #[test]
    fn connector_deny_takes_an_optional_note() {
        let parse = |extra: &[&str]| {
            let mut a = vec!["batonly", "connector", "deny", "t1"];
            a.extend_from_slice(extra);
            match <crate::Cli as clap::Parser>::try_parse_from(a)
                .unwrap()
                .command
            {
                crate::Command::Connector(c) => match c.command {
                    ConnectorCommand::Deny { task, note, .. } => (task, note),
                    _ => panic!("not deny"),
                },
                _ => panic!("not connector"),
            }
        };
        assert_eq!(parse(&[]), ("t1".to_owned(), None));
        assert_eq!(
            parse(&["--note", "Not today.\nFriday?"]),
            ("t1".to_owned(), Some("Not today.\nFriday?".to_owned()))
        );
        assert_eq!(
            deny_body("t1", None),
            json!({"op": "task.deny", "task": "t1"})
        );
        assert_eq!(
            deny_body("t1", Some("Not today.")),
            json!({"op": "task.deny", "task": "t1", "note": "Not today."})
        );
    }

    #[test]
    fn the_free_task_flags_parse_and_conflict_where_they_must() {
        let parse = |extra: &[&str]| {
            let mut a = vec!["batonly", "grant", "issue", "AAAA"];
            a.extend_from_slice(extra);
            <crate::Cli as clap::Parser>::try_parse_from(a)
        };
        let ok = |extra: &[&str]| match parse(extra).unwrap().command {
            crate::Command::Grant(g) => match g.command {
                GrantCommand::Issue { opts, .. } => opts,
                _ => panic!("not issue"),
            },
            _ => panic!("not grant"),
        };
        let o = ok(&["--starter", "5", "--starter-spend", "0.5"]);
        assert_eq!(
            (o.starter, o.starter_spend.as_deref(), o.no_starter),
            (Some(5), Some("0.5"), false)
        );
        assert!(ok(&["--no-starter"]).no_starter);
        assert_eq!(ok(&[]).starter, None);
        assert!(parse(&["--no-starter", "--starter", "3"]).is_err());
        assert!(parse(&["--no-starter", "--starter-spend", "1"]).is_err());
        assert!(parse(&["--starter", "x"]).is_err());
        // `starter_default` is never a flag.
        assert!(parse(&["--starter-default"]).is_err());
    }

    /// The pre-ticked default: a new grant with mode 2 alone under a
    /// connector with `[starter]` asks for the defaults; not without
    /// `[starter]`, not with mode 1, not with `--no-starter`; numbers given
    /// win.
    #[test]
    fn a_new_mode_2_grant_pre_ticks_free_tasks() {
        let with = starter_cfg(true);
        let ask = |o: &IssueOpts| o.with_starter_default(&with).starter_ask();
        assert_eq!(ask(&opts()), Some(StarterAsk::default()));
        let mut o = opts();
        o.modes = vec![2];
        assert_eq!(ask(&o), Some(StarterAsk::default()));
        o.modes = vec![2, 3];
        assert_eq!(ask(&o), Some(StarterAsk::default()));
        for m in [vec![1], vec![1, 2], vec![3]] {
            let mut o = opts();
            o.modes = m.clone();
            assert_eq!(ask(&o), None, "{m:?}");
        }
        let mut o = opts();
        o.no_starter = true;
        assert_eq!(ask(&o), None);
        let mut o = opts();
        o.starter = Some(7);
        assert_eq!(
            ask(&o),
            Some(StarterAsk {
                tasks: Some(7),
                spend_usd: None
            })
        );
        o.starter = Some(0);
        assert_eq!(
            build_serving(&with, &o.new_spec(&BTreeSet::new()), &m2(), 1)
                .unwrap()
                .agents[0]
                .starter_raw(),
            None
        );
        // No `[starter]`: nothing is pre-ticked.
        assert_eq!(
            opts()
                .with_starter_default(&starter_cfg(false))
                .starter_ask(),
            None
        );
        // A plain mode 1 connector: nothing.
        let m1 = daemon::ConnectorConfig::parse(CONFIG).unwrap();
        assert_eq!(opts().with_starter_default(&m1).starter_ask(), None);
        // The grant it makes has the defaults, and the lines and the notes
        // say so.
        let g = build_serving(
            &with,
            &opts()
                .with_starter_default(&with)
                .new_spec(&BTreeSet::new()),
            &m2(),
            1,
        )
        .unwrap();
        let st = g.agents[0].starter_policy().unwrap();
        assert_eq!((st.tasks, st.spend_usd.to_string()), (3, "0.25".to_owned()));
        let lines = grant_lines(&g, None).join("\n");
        assert!(
            lines.contains(
                "free tasks: you pay for their first 3 task(s) on this agent, up to $0.25 each"
            ),
            "{lines}"
        );
        let d = tempfile::tempdir().unwrap();
        let notes = starter_notes(d.path(), &with, &g);
        assert!(
            notes[0].contains("up to $0.75 per person") && notes[0].contains("$2.00"),
            "{notes:?}"
        );
    }

    /// A re-issue keeps the grant's free tasks unless a flag changes them,
    /// shows a change, and drops them (without failing) when the agent
    /// becomes unfit; `--no-starter` removes them.
    #[test]
    fn a_re_issue_keeps_changes_and_drops_free_tasks() {
        let cfg = starter_cfg(true);
        let served = [
            batonly_core::types::Mode::BHosts,
            batonly_core::types::Mode::APaysTokens,
        ];
        let mut o = opts();
        o.modes = vec![2];
        let cur = build_serving(
            &cfg,
            &o.with_starter_default(&cfg).new_spec(&BTreeSet::new()),
            &m2(),
            1,
        )
        .unwrap();
        assert!(cur.agents[0].starter_policy().is_some());
        let reissue = |o: &IssueOpts| {
            let mut spec = o.reissue_spec(&cur, &cfg.agents).unwrap();
            let next = build_serving(&cfg, &spec, &m2(), 2).unwrap();
            pin_to_shown(&mut spec, &next);
            // What is shown is what the connector builds.
            assert_eq!(build_serving(&cfg, &spec, &m2(), 2).unwrap(), next);
            (spec, next)
        };
        // Nothing named: kept, no change shown, and still "kept" once pinned
        // (so an unrelated change needs no starter key).
        let (spec, next) = reissue(&opts());
        assert_eq!(next.agents[0].starter_raw(), cur.agents[0].starter_raw());
        assert_eq!(grant_diff(&cur, &next, None), Vec::<String>::new());
        assert!(spec.agent_starter.is_empty() && spec.kept_starter.len() == 1);
        let no_key = GrantDraft {
            agents: &cfg.agents,
            offered_modes: &m2(),
            provider: cur.provider.clone(),
            requester: cur.requester.clone(),
            grant_id: cur.grant_id.clone(),
            revision: 2,
            now: now(),
            starter_key_bound: false,
        };
        assert!(
            spec.to_grant(&no_key).is_ok(),
            "kept, not asked: no key needed"
        );
        // A flag changes it, and the diff says what.
        let mut o = opts();
        o.starter = Some(5);
        o.starter_spend = Some("0.10".into());
        let (spec, next) = reissue(&o);
        let st = next.agents[0].starter_policy().unwrap();
        assert_eq!((st.tasks, st.spend_usd.to_string()), (5, "0.10".to_owned()));
        assert_eq!(
            grant_diff(&cur, &next, None),
            [
                "  free tasks you pay for: research: 3 task(s) up to $0.25 each → research: 5 task(s) up to $0.10 each"
            ]
        );
        assert!(
            spec.to_grant(&no_key).is_err(),
            "an ask needs the bound key"
        );
        // `--no-starter` removes it; `--starter 0` too.
        for flag in [true, false] {
            let mut o = opts();
            o.no_starter = flag;
            o.starter = (!flag).then_some(0);
            let (_, next) = reissue(&o);
            assert!(next.agents[0].starter_raw().is_none());
            assert_eq!(
                grant_diff(&cur, &next, None),
                ["  free tasks you pay for: research: 3 task(s) up to $0.25 each → none"]
            );
        }
        // Modes now include mode 1: the kept starter is dropped, the
        // re-issue is not refused, and the diff shows it.
        let mut o = opts();
        o.modes = vec![1];
        let mut spec = o.reissue_spec(&cur, &cfg.agents).unwrap();
        let next = build_serving(&cfg, &spec, &served[..1], 2).unwrap();
        assert!(next.agents[0].starter_raw().is_none());
        assert!(
            grant_diff(&cur, &next, None)
                .iter()
                .any(|l| l.contains("free tasks you pay for"))
        );
        pin_to_shown(&mut spec, &next);
        assert_eq!(build_serving(&cfg, &spec, &served[..1], 2).unwrap(), next);
        // A grant that never had them does not get them from a re-issue.
        let plain = build_serving(
            &cfg,
            &{
                let mut o = opts();
                o.modes = vec![2];
                o.no_starter = true;
                o.new_spec(&BTreeSet::new())
            },
            &m2(),
            1,
        )
        .unwrap();
        let spec = opts().reissue_spec(&plain, &cfg.agents).unwrap();
        assert!(
            build_serving(&cfg, &spec, &m2(), 2).unwrap().agents[0]
                .starter_raw()
                .is_none()
        );
    }

    /// The note before B confirms: the exposure when free tasks are in the
    /// grant, nothing without them; with no running connector it reads the
    /// budget from connector.toml.
    #[test]
    fn the_free_task_note_says_the_exposure() {
        let cfg = starter_cfg(true);
        let d = tempfile::tempdir().unwrap();
        let mut o = opts();
        o.modes = vec![2];
        let with = build_serving(
            &cfg,
            &o.with_starter_default(&cfg).new_spec(&BTreeSet::new()),
            &m2(),
            1,
        )
        .unwrap();
        let without = build_serving(
            &cfg,
            &{
                o.no_starter = true;
                o.new_spec(&BTreeSet::new())
            },
            &m2(),
            1,
        )
        .unwrap();
        assert_eq!(
            starter_notes(d.path(), &cfg, &without),
            Vec::<String>::new()
        );
        let n = starter_notes(d.path(), &cfg, &with);
        assert_eq!(n.len(), 1);
        assert!(n[0].contains("$0.75") && n[0].contains("$2.00"), "{n:?}");
        // With no connector running here the default is not pre-ticked: the
        // note says why, and nothing is asked for.
        let (o2, note) = pre_tick(d.path(), &cfg, &opts());
        assert_eq!(o2.starter_ask(), None);
        assert!(note.unwrap().contains("not pre-ticked"));
        // Nothing to pre-tick without [starter]: no note either.
        let (_, note) = pre_tick(d.path(), &starter_cfg(false), &opts());
        assert_eq!(note, None);
    }

    /// A partial flag on a re-issue merges with each agent's own free
    /// tasks: a spend alone changes the cap of agents that have them and
    /// gives none to the others; a count alone keeps each agent's cap.
    #[test]
    fn a_partial_starter_flag_merges_with_each_agents_own() {
        let cfg = daemon::ConnectorConfig::parse(&format!(
            "{CONFIG}[[agents]]\nid = \"writer\"\n[mode2]\n[starter]\napi_key_env = \"K\"\n"
        ))
        .unwrap();
        let mut o = opts();
        o.modes = vec![2];
        o.no_starter = true;
        let mut cur = build_serving(&cfg, &o.new_spec(&BTreeSet::new()), &m2(), 1).unwrap();
        // research has 1 task of $0.50; writer has none.
        cur.agents[0] =
            cur.agents[0]
                .clone()
                .with_starter(Some(batonly_core::grant::AgentStarter {
                    tasks: 1,
                    spend_usd: "0.50".parse().unwrap(),
                }));
        let next = |o: &IssueOpts| {
            let spec = o.reissue_spec(&cur, &cfg.agents).unwrap();
            build_serving(&cfg, &spec, &m2(), 2).unwrap()
        };
        let show = |g: &Grant| {
            g.agents
                .iter()
                .map(|a| a.starter_raw().map(|s| (s.tasks, s.spend_usd.to_string())))
                .collect::<Vec<_>>()
        };
        let mut f = opts();
        f.starter_spend = Some("0.10".into());
        assert_eq!(show(&next(&f)), [Some((1, "0.10".to_owned())), None]);
        let mut f = opts();
        f.starter = Some(5);
        assert_eq!(
            show(&next(&f)),
            [Some((5, "0.50".to_owned())), Some((5, "0.25".to_owned()))],
            "a count asks for every agent; each keeps its cap, a new one the default"
        );
        let mut f = opts();
        f.starter = Some(2);
        f.starter_spend = Some("0.20".into());
        assert_eq!(
            show(&next(&f)),
            [Some((2, "0.20".to_owned())), Some((2, "0.20".to_owned()))]
        );
        assert_eq!(show(&next(&opts())), [Some((1, "0.50".to_owned())), None]);
        // A bad spend is refused even with `--starter 0`.
        let mut f = opts();
        f.starter = Some(0);
        f.starter_spend = Some("junk".into());
        assert!(f.check_starter().is_err());
        f.starter_spend = Some("0.10".into());
        assert!(f.check_starter().is_ok());
    }
}
