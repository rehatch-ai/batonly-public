//! Batonly connector: the daemon on B's machine that dials out to the relay and fronts local agents.
//!
//! `batonly-connector` is the same as `batonly connector run`.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};

/// Run the Batonly connector on B's machine: receive tasks from paired
/// devices over the relay and run them on the configured local agent.
#[derive(Debug, Parser)]
#[command(name = "batonly-connector", version = batonly_core::VERSION, about)]
struct Cli {
    /// The device's keys, peers and connector files
    /// [default: `$BATONLY_DATA_DIR`, else ~/.config/batonly-provider
    /// (or ~/.config/batonly, if a connector was set up there earlier)]
    #[arg(long, value_name = "DIR")]
    data_dir: Option<PathBuf>,
    /// The config file [default: <data dir>/connector/connector.toml]
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
    /// The relay URL: wss://, or ws:// to this computer only
    /// [default: from the config, else the paired peers']
    #[arg(long, value_name = "URL")]
    relay: Option<String>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Mode 3 tunnel ends the SSH client runs (internal).
    #[command(subcommand, hide = true)]
    Tunnel(Tunnel),
    /// An agent's settings.
    #[command(subcommand)]
    Agent(AgentCmd),
    /// Per-requester copies of an agent with `isolation = "per_requester"`
    /// (#425; instances.md § 4.8), through the running connector.
    #[command(subcommand)]
    Instance(InstanceCmd),
    /// The lookup tool an agent starts (internal, C26): an MCP server on
    /// standard input and output that opens public web pages only.
    #[command(hide = true)]
    Lookup {
        /// The agent, or friend's copy, the tool serves: the connector
        /// counts each page opened for the card running there.
        #[arg(long, value_name = "ID")]
        agent: String,
    },
}

/// `instance list|export|reset|retry|purge`.
#[derive(Debug, Subcommand)]
enum InstanceCmd {
    /// Every copy: its person, agent, state, payer, skills, size, last task
    /// and how long it is kept.
    List {
        /// Print the connector's answer as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Write a copy's files and conversations into a new private
    /// directory. The export holds that person's content: keep it private.
    Export {
        /// The person (device ID) or the copy (`rh-req-...`).
        instance: String,
        /// A new directory to create.
        #[arg(long, value_name = "DIR")]
        out: PathBuf,
        /// Print the connector's answer as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Forget a person's conversations and keep their grant: a new copy.
    Reset {
        /// The person (device ID) or the copy (`rh-req-...`).
        instance: String,
        /// Print the connector's answer as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Try a failed copy again: it is made again from its record, checked,
    /// and `ready` if that works. A copy that failed because it is full
    /// stays failed while it is over its limit.
    Retry {
        /// The person (device ID) or the copy (`rh-req-...`).
        instance: String,
        /// Print the connector's answer as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Delete an ended copy now. `--force` also deletes one held for a key
    /// check, which declines that key change.
    Purge {
        /// The person (device ID) or the copy (`rh-req-...`).
        instance: String,
        /// Also a copy held for a key check.
        #[arg(long)]
        force: bool,
        /// Print the connector's answer as JSON.
        #[arg(long)]
        json: bool,
    },
}

/// Run an `instance` command through the running connector.
fn instance_cmd(dir: &std::path::Path, cmd: InstanceCmd) -> i32 {
    use batonly_connector::daemon::{CommandOutcome, submit_command, with_user_confirmation};
    let (body, json) = match cmd {
        InstanceCmd::List { json } => (serde_json::json!({"op": "instance.list"}), json),
        InstanceCmd::Export {
            instance,
            out,
            json,
        } => {
            // The connector runs elsewhere: an absolute path, or nothing.
            let out = match std::path::absolute(&out) {
                Ok(p) => p,
                Err(e) => {
                    batonly_core::elog!("error: {}: {e}", out.display());
                    return 2;
                }
            };
            (
                serde_json::json!({"op": "instance.export", "instance": instance, "out": out}),
                json,
            )
        }
        InstanceCmd::Reset { instance, json } => (
            serde_json::json!({"op": "instance.reset", "instance": instance}),
            json,
        ),
        InstanceCmd::Retry { instance, json } => (
            serde_json::json!({"op": "instance.retry", "instance": instance}),
            json,
        ),
        InstanceCmd::Purge {
            instance,
            force,
            json,
        } => (
            serde_json::json!({"op": "instance.purge", "instance": instance, "force": force}),
            json,
        ),
    };
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            batonly_core::elog!("error: {e}");
            return 2;
        }
    };
    // The typed command is the person's yes: a dialog op (every one here
    // but `instance list`) is sent with `confirmed: true` (#387 PR E2).
    match rt.block_on(submit_command(
        dir,
        &with_user_confirmation(&body),
        std::time::Duration::from_secs(120),
    )) {
        Ok(CommandOutcome::Done(v)) => {
            let ok = v["ok"] == true;
            if json {
                println!("{v}");
            } else if !ok {
                batonly_core::elog!(
                    "error: {}{}",
                    v["error"].as_str().unwrap_or("failed"),
                    v["reason"]
                        .as_str()
                        .map(|r| format!(" ({r})"))
                        .unwrap_or_default()
                );
            } else if let Some(rows) = v["instances"].as_array() {
                if rows.is_empty() {
                    println!("No copies.");
                }
                for r in rows {
                    println!(
                        "{}  {}  {}  {}  payer {}  {} bytes  kept until {}",
                        r["instance_id"].as_str().unwrap_or(""),
                        r["agent_id"].as_str().unwrap_or(""),
                        r["peer"].as_str().unwrap_or("(no current device)"),
                        r["state"].as_str().unwrap_or(""),
                        r["payer"].as_str().unwrap_or(""),
                        r["bytes_on_disk"],
                        r["keep_until"].as_str().unwrap_or("-"),
                    );
                }
            } else {
                println!("{v}");
            }
            i32::from(!ok)
        }
        Ok(CommandOutcome::Queued(_)) => {
            batonly_core::elog!(
                "error: the connector did not answer in time; is it running (`batonly connector run`)?"
            );
            2
        }
        Err(e) => {
            batonly_core::elog!("error: {e}");
            2
        }
    }
}

#[derive(Debug, Subcommand)]
enum AgentCmd {
    /// Mode 3 (the requester hosts execution) for an agent.
    #[command(subcommand)]
    Mode3(Mode3Cmd),
    /// The skills the shared agent uses in Modes 1 and 2: instruction-only
    /// skills at <data dir>/connector/shared-skills/<agent>/<name>/SKILL.md.
    #[command(subcommand)]
    Skills(SkillsCmd),
}

#[derive(Debug, Subcommand)]
enum SkillsCmd {
    /// Show every shared skill in full (all of it reaches the model) and
    /// approve exactly those.
    Approve {
        /// The agent ID.
        agent: String,
        /// Approve without asking.
        #[arg(long)]
        yes: bool,
    },
    /// Withdraw every shared skill of the agent.
    Revoke {
        /// The agent ID.
        agent: String,
    },
    /// Which approved skills load now, and which are withdrawn.
    Status {
        /// The agent ID.
        agent: String,
    },
}

fn skills_cmd(dir: &std::path::Path, cmd: SkillsCmd) -> i32 {
    use batonly_connector::shared_skills;
    let cdir = batonly_connector::daemon::connector_dir(dir);
    let mut out = std::io::stdout();
    let r = match cmd {
        SkillsCmd::Approve { agent, yes } => {
            let mut input = std::io::stdin().lock();
            shared_skills::cli_approve(&cdir, &agent, yes, &mut input, &mut out)
        }
        SkillsCmd::Revoke { agent } => {
            shared_skills::cli_revoke(&cdir, &agent, &mut out).map(|()| true)
        }
        SkillsCmd::Status { agent } => shared_skills::cli_status(&cdir, &agent, &mut out),
    };
    match r {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(e) => {
            batonly_core::elog!("error: {e}");
            2
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum RuntimeArg {
    Openclaw,
    Hermes,
}

#[derive(Debug, Subcommand)]
enum Mode3Cmd {
    /// Show what the agent's Mode 3 template copies into the requester's
    /// sandbox, and enable Mode 3 with exactly that template.
    Enable {
        /// The agent ID.
        agent: String,
        /// The template's runtime, when the agent has both.
        #[arg(long, value_enum)]
        runtime: Option<RuntimeArg>,
        /// Show every line of each file, not only the first ones.
        #[arg(long)]
        full: bool,
        /// Enable without asking.
        #[arg(long)]
        yes: bool,
    },
    /// Disable Mode 3 for the agent.
    Disable {
        /// The agent ID.
        agent: String,
    },
    /// Whether Mode 3 is available for the agent now, and why not.
    Status {
        /// The agent ID.
        agent: String,
    },
}

fn mode3_cmd(dir: &std::path::Path, cmd: Mode3Cmd) -> i32 {
    use batonly_connector::mode3::{Mode3Runtime, template};
    let cdir = batonly_connector::daemon::connector_dir(dir);
    let mut out = std::io::stdout();
    let r = match cmd {
        Mode3Cmd::Enable {
            agent,
            runtime,
            full,
            yes,
        } => {
            let runtime = runtime.map(|r| match r {
                RuntimeArg::Openclaw => Mode3Runtime::OpenClaw,
                RuntimeArg::Hermes => Mode3Runtime::Hermes,
            });
            let mut input = std::io::stdin().lock();
            let shown = if full {
                template::Shown::Full
            } else {
                template::Shown::Head(template::HEAD_LINES)
            };
            template::cli_enable_with(&cdir, &agent, runtime, yes, shown, &mut input, &mut out)
        }
        Mode3Cmd::Disable { agent } => {
            template::cli_disable(&cdir, &agent, &mut out).map(|()| true)
        }
        Mode3Cmd::Status { agent } => template::cli_status(&cdir, &agent, &mut out),
    };
    match r {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(e) => {
            batonly_core::elog!("error: {e}");
            2
        }
    }
}

#[derive(Debug, Subcommand)]
enum Tunnel {
    /// The SSH master's `ProxyCommand`: connect stdin and stdout to the
    /// attempt's stream.
    Attach {
        /// The attempt (the master's token is in a file in its socket
        /// directory, never on the command line).
        attempt: String,
    },
}

/// `lookup --agent <id>`: serve the lookup tool on standard input and
/// output until the agent program closes it ([`batonly_connector::lookup::serve_stdio`]).
fn lookup_cmd(dir: PathBuf, agent: String) -> i32 {
    batonly_connector::lookup::serve_stdio(dir, agent)
}

fn exit(code: i32) -> ExitCode {
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

/// `tunnel attach`: the data directory from `$BATONLY_DATA_DIR` (the
/// connector sets it for the master) or the passwd home, never `$HOME`.
#[cfg(unix)]
fn attach(attempt: &str) -> i32 {
    match batonly_connector::mode3::trust::trusted_data_dir() {
        Ok(d) => {
            let lookup = batonly_connector::mode3::registry::FileRegistry::in_data_dir(&d);
            batonly_connector::mode3::tunnel::attach_main(&lookup, attempt)
        }
        Err(e) => {
            batonly_core::elog!("batonly: tunnel attach: {e}");
            1
        }
    }
}

#[cfg(not(unix))]
fn attach(attempt: &str) -> i32 {
    let lookup = batonly_connector::mode3::registry::MemoryRegistry::default();
    batonly_connector::mode3::tunnel::attach_main(&lookup, attempt)
}

/// Print what the library crates log through `tracing`, on stderr: the
/// Mode 2 proxy's warnings (such as an idle profile-token body over the
/// limit, which the Hermes probe hint tells B to look for) go nowhere
/// without a subscriber (#345). `BATONLY_CONNECTOR_LOG` overrides the filter;
/// `debug` and `trace` are for a short diagnosis, not for a shared log.
fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_env("BATONLY_CONNECTOR_LOG")
        .unwrap_or_else(|_| default_log_filter());
    // An error means a subscriber is already set; keep it.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_writer(std::io::stderr)
        .try_init();
}

/// The filter used when `BATONLY_CONNECTOR_LOG` is not set.
fn default_log_filter() -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::new("warn,batonly_proxy=info")
}

fn main() -> ExitCode {
    batonly_core::panic_hook::install_location_only();
    if let Some(code) =
        batonly_connector::box_probe::run_probe_helper_cli(std::env::args_os().skip(1))
    {
        return ExitCode::from(code);
    }
    let cli = Cli::parse();
    // `tunnel attach` has its own trusted data directory and runs inside a
    // runtime: it resolves and prints nothing here.
    if let Some(Command::Tunnel(Tunnel::Attach { attempt })) = &cli.command {
        return exit(attach(attempt));
    }
    let dir = match cli.data_dir {
        Some(d) => d,
        None => match batonly_relay_client::device_dir::DataDir::default_provider_root() {
            Ok(r) => {
                if let Some(n) = r.notice() {
                    // Paths in it are the user's: no control characters.
                    let n: String = n
                        .chars()
                        .map(|c| if c.is_control() { '?' } else { c })
                        .collect();
                    batonly_core::elog!("{n}");
                }
                r.root
            }
            Err(e) => {
                batonly_core::elog!("error: {e}");
                return ExitCode::from(2);
            }
        },
    };
    match cli.command {
        Some(Command::Tunnel(_)) => unreachable!("handled above"),
        Some(Command::Agent(AgentCmd::Mode3(cmd))) => return exit(mode3_cmd(&dir, cmd)),
        Some(Command::Agent(AgentCmd::Skills(cmd))) => return exit(skills_cmd(&dir, cmd)),
        Some(Command::Instance(cmd)) => return exit(instance_cmd(&dir, cmd)),
        Some(Command::Lookup { agent }) => return exit(lookup_cmd(dir, agent)),
        None => {}
    }
    init_tracing();
    // C106 (#1853): held after a denied keychain prompt, as `batonly
    // connector run` is: exit 0 without reading the key store. Mac only.
    if batonly_connector::daemon::keychain_denied::held(&dir) {
        batonly_core::elog!(
            "error: {}",
            batonly_connector::daemon::keychain_denied::HELD_LINE
        );
        return ExitCode::SUCCESS;
    }
    batonly_connector::daemon::init_key_store();
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            batonly_core::elog!("error: could not start: {e}");
            return ExitCode::from(2);
        }
    };
    // C19: a reload (skills changed, at a quiet moment) starts it again
    // in this process.
    let run = loop {
        match rt.block_on(batonly_connector::daemon::run_from_config(
            &dir,
            cli.config.as_deref(),
            cli.relay.clone(),
        )) {
            Ok(batonly_connector::daemon::Ended::Reload) => {}
            other => break other,
        }
    };
    match run {
        Ok(batonly_connector::daemon::Ended::Reload) => unreachable!("looped above"),
        Ok(batonly_connector::daemon::Ended::Stopped) => ExitCode::SUCCESS,
        // Its device key changed: not a success, so the service manager
        // starts it again on the new key (#279).
        Ok(batonly_connector::daemon::Ended::Rotated) => {
            ExitCode::from(batonly_connector::daemon::EXIT_ROTATED)
        }
        // C79: the terms refusal once, then at most once an hour (a
        // service starts this again every 30 seconds).
        Err(e) if e == batonly_connector::terms::NOT_AGREED => {
            if batonly_connector::terms::refusal_due(&dir, batonly_connector::terms::now_s()) {
                batonly_core::elog!("{e}");
            }
            ExitCode::from(2)
        }
        // C106: a denied keychain prompt (Mac): a success, so launchd does
        // not start it again every minute; the marker holds later runs.
        Err(e) if batonly_connector::daemon::keychain_denied::note(&dir, &e) => {
            batonly_core::elog!("error: {e}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            batonly_core::elog!("error: {e}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn the_daemon_installs_a_tracing_subscriber() {
        assert!(!tracing::dispatcher::has_been_set());
        init_tracing();
        assert!(tracing::dispatcher::has_been_set());
    }

    #[test]
    fn the_default_filter_shows_warnings_and_the_proxy_s_info() {
        // Independent of the developer's `BATONLY_CONNECTOR_LOG`.
        let f = default_log_filter().to_string();
        assert_eq!(
            f,
            tracing_subscriber::EnvFilter::new("warn,batonly_proxy=info").to_string()
        );
    }

    #[test]
    fn cli_is_well_formed() {
        Cli::command().debug_assert();
    }
}
