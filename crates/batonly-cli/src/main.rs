//! `batonly`: A's command line for sending tasks to shared agents and reading
//! the results (#15). Shares everything below the UI with the desktop app
//! through `batonly-client`.
//!
//! `pair show` and `pair join` pair this device with another over the relay
//! (#9); see [`pair`]. `identity rotate` replaces this computer's device
//! key after a suspected compromise (#220); see [`identity`].
//!
//! Over the relay (#14): B runs `connector run` and issues grants with
//! `grant issue`; A sends with `task send` and follows with `task watch`.
//! See [`connector`] and [`task`]. Finished tasks are saved to the results
//! folder, shared with the desktop app, where `tasks` and `show` read them.
//!
//! `update` replaces this binary with the latest release signed by the
//! release key built into it (#19); see [`update`] and `batonly-update`.

mod activity;
mod agent;
mod audit;
mod commands;
mod connector;
mod connector_config;
mod connector_key;
mod connector_mode3;
mod connector_openclaw;
mod connector_skills;
#[cfg(debug_assertions)]
mod connector_web_search;
mod data_dir;
mod grant_offer;
mod grant_remove_all;
mod host;
mod identity;
mod identity_b;
mod invite;
mod invite_six_words;
mod key_input;
mod logs;
mod own_confirm;
mod owner_line;
mod pair;
mod pair_b;
mod pair_name;
mod pair_own;
mod queue;
mod relay;
mod relay_b;
mod service;
mod starter;
mod task;
mod terms;
mod update;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// Send tasks to the AI agents someone shares with you, and read the results.
#[derive(Debug, Parser)]
#[command(name = "batonly", version = batonly_core::VERSION, about)]
struct Cli {
    /// Where results are saved [default: `$BATONLY_RESULTS_DIR`, else ~/Batonly/Tasks]
    #[arg(long, global = true, value_name = "DIR")]
    results_dir: Option<PathBuf>,

    /// Print JSON instead of text.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// List finished tasks saved in the results folder (by `batonly task`
    /// or the desktop app).
    Tasks {
        /// Show at most this many, newest first.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },

    /// Print a saved task's results.
    Show {
        /// Task ID, the end of one, or part of its folder name.
        task: String,
    },

    /// Pair with another device: show a one-time link, or join with one.
    Pair(pair::PairArgs),

    /// Replace this computer's device key after a suspected compromise, and
    /// follow that change (on a computer that shares, through the connector).
    Identity(identity::IdentityArgs),

    /// On the computer you send from: erase everything the relay holds for
    /// this device.
    Relay(relay::RelayArgs),

    /// Mode 3 for one of a paired device's agents: see, approve or
    /// withdraw the sandbox it asks to run on this computer.
    Agent(agent::AgentArgs),

    /// Over the relay: send a task to a paired device's agent, follow it,
    /// answer or cancel it.
    Task(task::TaskArgs),

    /// On the computer that shares: run the connector that serves your agents.
    Connector(connector::ConnectorArgs),

    /// On the computer that shares: grant or revoke a paired device's use of
    /// your agents.
    Grant(connector::GrantArgs),

    /// On the computer that shares: make an invite link for a friend, or
    /// stop one, or all.
    Invite(invite::InviteArgs),

    /// On the computer that shares: free tasks you pay for out of a person's
    /// allowance: see them, reset a person's count, set or pause the daily budget.
    Starter(starter::StarterArgs),

    /// Write the connector's and the app's logs into one redacted file for
    /// support.
    Logs(logs::LogsArgs),

    /// Update this `batonly` to the latest release, if it is signed by the
    /// release key built into this one and newer than it.
    Update(update::UpdateArgs),
}

/// Exit codes, so scripts can tell outcomes apart.
pub mod exit {
    /// The task finished (`COMPLETED`).
    pub const DONE: u8 = 0;
    /// The task ended without a result: failed, interrupted, canceled, declined or not delivered.
    pub const NOT_DONE: u8 = 1;
    /// Bad arguments, or the request was refused before sending; also `task cancel --no-wait` when
    /// the task's Mode 2 key could not be switched off, or the relay could not be reached.
    pub const USAGE: u8 = 2;
    /// The agent asked a question and waits for an answer (`batonly task answer`).
    pub const NEEDS_ANSWER: u8 = 3;
    /// `batonly relay erase` was told no relay and none is known (`relay_unknown`): run it again with `--relay URL`.
    pub const RELAY_UNKNOWN: u8 = 4;
    /// `batonly relay erase` on B's computer (a connector is set up here): it does not apply;
    /// `batonly connector relay erase` is the command there.
    pub const B_COMPUTER: u8 = 5;
    /// `batonly connector relay erase` was queued and the connector had not finished when the wait
    /// ended: it may still run (it lapses after 5 minutes). Not the same as not erased.
    pub const STILL_RUNNING: u8 = 6;
    /// Ctrl-C while a key was typed (`batonly connector key add`, `web-search add`): nothing was
    /// saved, and the terminal's settings were put back first (128 + SIGINT, as a shell reports it).
    pub const INTERRUPTED: u8 = 130;
}

/// The default results folder: `$BATONLY_RESULTS_DIR`, else `Batonly/Tasks`
/// under the user's home. `None` when no home is known: results hold the
/// task's request and what came back, so they never default to a folder
/// shared with other users (the system's temporary folder).
fn default_results_dir() -> Option<PathBuf> {
    results_dir_from(
        std::env::var_os("BATONLY_RESULTS_DIR"),
        batonly_relay_client::device_dir::home_dir(),
    )
}

fn results_dir_from(set: Option<std::ffi::OsString>, home: Option<PathBuf>) -> Option<PathBuf> {
    set.filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join("Batonly").join("Tasks")))
}

/// Said without a home folder and without a folder named.
const NO_FOLDER: &str = "no home folder is known, so there is no default results folder: \
     pass --results-dir or set BATONLY_RESULTS_DIR";

/// For a command that may save results: the folder, checked, or why it
/// can't be used. `chosen`: named by `--results-dir` or
/// `$BATONLY_RESULTS_DIR`, so left as it is; the default is made
/// owner-only ([`batonly_client::results::prepare_base`]). Notes about a
/// folder that is used are printed here.
fn saving_dir(results_dir: Option<PathBuf>, chosen: bool) -> Result<PathBuf, String> {
    if let Some(note) = batonly_client::results::old_temp_results() {
        eprintln!("note: {}", commands::clean(&note));
    }
    let results_dir = results_dir.ok_or(NO_FOLDER)?;
    let check = batonly_client::results::prepare_base(&results_dir, chosen);
    if !check.usable {
        return Err(check
            .note
            .unwrap_or_else(|| "Results are not saved".to_owned()));
    }
    if let Some(note) = &check.note {
        eprintln!("note: {}", commands::clean(note));
    }
    Ok(results_dir)
}

fn main() -> ExitCode {
    batonly_core::panic_hook::install_location_only();
    if let Some(code) =
        batonly_connector::box_probe::run_probe_helper_cli(std::env::args_os().skip(1))
    {
        return ExitCode::from(code);
    }
    let cli = Cli::parse();
    let json = cli.json;
    let results_dir = || cli.results_dir.clone().or_else(default_results_dir);
    // Listing and showing saved tasks only read the folder: it is not
    // checked for saving, and nothing in it is changed.
    let reading = || {
        let dir = results_dir();
        if dir.is_none() {
            eprintln!("error: {NO_FOLDER}");
        }
        dir.map(|results_dir| commands::Context {
            results_dir,
            json,
            data_dir: Some(pair::default_data_dir()),
        })
    };
    let saving = || {
        let chosen = cli.results_dir.is_some()
            || std::env::var_os("BATONLY_RESULTS_DIR").is_some_and(|v| !v.is_empty());
        saving_dir(results_dir(), chosen)
    };
    let code = match cli.command {
        Command::Tasks { limit } => reading().map_or(exit::USAGE, |c| commands::tasks(&c, limit)),
        Command::Show { task } => reading().map_or(exit::USAGE, |c| commands::show(&c, &task)),
        Command::Agent(args) => agent::run(args, json),
        Command::Task(args) => task::run(args, saving, json),
        Command::Pair(args) => pair::run(args, json),
        Command::Identity(args) => identity::run(args, json),
        Command::Logs(args) => logs::run(args, json),
        Command::Relay(args) => relay::run(args, json),
        Command::Connector(args) => connector::run_connector(args, json),
        Command::Grant(args) => connector::run_grant(args, json),
        Command::Invite(args) => invite::run(args, json),
        Command::Starter(args) => starter::run(&args, json),
        Command::Update(args) => update::run(&args, json),
    };
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_is_well_formed() {
        Cli::command().debug_assert();
    }

    /// The results folder is the one set, else under the home; with
    /// neither there is none, never a temporary folder.
    #[test]
    fn the_default_results_folder_needs_a_home() {
        let home = || Some(PathBuf::from("/home/a"));
        assert_eq!(
            results_dir_from(None, home()),
            Some(PathBuf::from("/home/a/Batonly/Tasks"))
        );
        assert_eq!(
            results_dir_from(Some("/r".into()), home()),
            Some(PathBuf::from("/r"))
        );
        assert_eq!(
            results_dir_from(Some("/r".into()), None),
            Some(PathBuf::from("/r"))
        );
        assert_eq!(
            results_dir_from(Some("".into()), home()),
            Some(PathBuf::from("/home/a/Batonly/Tasks"))
        );
        assert_eq!(results_dir_from(None, None), None);
    }

    #[test]
    fn the_simulated_commands_are_gone() {
        // `agents` and `send` ran simulated peers; `task send` is the real one.
        for cmd in ["agents", "send"] {
            let e = Cli::try_parse_from(["batonly", cmd]).unwrap_err();
            assert_eq!(e.kind(), clap::error::ErrorKind::InvalidSubcommand, "{cmd}");
        }
        let names: Vec<String> = Cli::command()
            .get_subcommands()
            .map(|c| c.get_name().to_owned())
            .filter(|n| n != "help")
            .collect();
        assert_eq!(
            names,
            [
                "tasks",
                "show",
                "pair",
                "identity",
                "relay",
                "agent",
                "task",
                "connector",
                "grant",
                "invite",
                "starter",
                "logs",
                "update"
            ]
        );
    }

    #[test]
    fn parses_an_update() {
        let cli = Cli::try_parse_from(["batonly", "update", "--check", "--json"]).unwrap();
        let Command::Update(u) = cli.command else {
            panic!("not update")
        };
        assert!(u.check && !u.yes && cli.json);
        let cli = Cli::try_parse_from(["batonly", "update", "-y"]).unwrap();
        assert!(matches!(cli.command, Command::Update(u) if u.yes && !u.check));
        let cli = Cli::try_parse_from(["batonly", "update", "--channel", "beta"]).unwrap();
        assert!(matches!(cli.command, Command::Update(u) if u.channel.as_deref() == Some("beta")));
        assert!(Cli::try_parse_from(["batonly", "update", "--channel", "nightly"]).is_err());
    }

    /// The free-task commands parse as asked: `--they-pay` is the plain way
    /// to ask for one and does not mix with a mode; `send-again` needs the
    /// user's own `--spend`; `auto-pay` sets a daily total only with a cap,
    /// and off only alone.
    #[test]
    fn the_free_task_flags_parse_and_conflict_as_they_should() {
        let parse = |a: &[&str]| {
            let mut v = vec!["batonly", "task"];
            v.extend_from_slice(a);
            Cli::try_parse_from(v)
        };
        let Command::Task(t) = parse(&["send", "B", "hi", "--they-pay"]).unwrap().command else {
            panic!("not task")
        };
        assert!(matches!(
            t.command,
            task::TaskCommand::Send {
                they_pay: true,
                mode: None,
                ..
            }
        ));
        let Command::Task(t) = parse(&["send", "B", "hi"]).unwrap().command else {
            panic!("not task")
        };
        assert!(matches!(
            t.command,
            task::TaskCommand::Send {
                they_pay: false,
                ..
            }
        ));
        assert!(parse(&["send", "B", "hi", "--they-pay", "--mode", "2"]).is_err());
        // send-again: the user's own spend, always.
        assert!(parse(&["send-again", "abc"]).is_err());
        assert!(parse(&["send-again", "abc", "--spend", "0.50"]).is_ok());
        // auto-pay: nothing to turn on without a cap.
        assert!(parse(&["auto-pay"]).is_ok());
        assert!(parse(&["auto-pay", "--daily", "1"]).is_err());
        assert!(parse(&["auto-pay", "--off", "--spend", "1"]).is_err());
        assert!(parse(&["auto-pay", "--spend", "0.25", "--daily", "1"]).is_ok());
        assert!(parse(&["auto-pay", "--off"]).is_ok());
    }

    #[test]
    fn device_ids_starting_with_a_hyphen_are_peers_not_flags() {
        // base64url device IDs start with '-' about once in 64.
        let id = "-YabcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOP";
        let cli = Cli::try_parse_from(["batonly", "task", "send", "--no-wait", id, "Summarise it"])
            .unwrap();
        let Command::Task(t) = cli.command else {
            panic!("not task")
        };
        let task::TaskCommand::Send {
            peer,
            text,
            no_wait,
            ..
        } = t.command
        else {
            panic!("not send")
        };
        assert_eq!(
            (peer.as_str(), text.as_str(), no_wait),
            (id, "Summarise it", true)
        );

        for args in [
            vec!["batonly", "grant", "issue", id, "--agent", "research"],
            vec!["batonly", "grant", "revoke", id, "--reason", "done"],
            vec!["batonly", "grant", "audit", id, "--verify"],
        ] {
            Cli::try_parse_from(&args).unwrap_or_else(|e| panic!("{args:?}: {e}"));
        }
        // Flags still work where they were.
        assert!(
            Cli::try_parse_from(["batonly", "task", "send", "--help"])
                .is_err_and(|e| e.kind() == clap::error::ErrorKind::DisplayHelp)
        );
    }

    /// The live test's grant commands (mode3a-live-test.md) parse into
    /// the spec the connector gets: mode 3 named, alone or beside another
    /// mode, with the caps and the optional keep limit.
    #[test]
    fn grant_issue_takes_mode_3_and_the_keep_limit() {
        let spec = |extra: &[&str]| {
            let mut args = vec!["batonly", "grant", "issue", "Alex"];
            args.extend_from_slice(extra);
            let Command::Grant(g) = Cli::try_parse_from(args).unwrap().command else {
                panic!("not grant")
            };
            let connector::GrantCommand::Issue { opts, .. } = g.command else {
                panic!("not issue")
            };
            opts.spec()
        };
        let s = spec(&["--mode", "3", "--spend", "0.10", "--wall-clock", "1800"]);
        assert_eq!(s.modes, [3]);
        assert_eq!(s.spend_usd.as_deref(), Some("0.10"));
        assert_eq!(s.wall_clock_s, Some(1800));
        assert_eq!(s.mode3_max_keep_s, None);
        let s = spec(&["--mode", "1", "--mode", "3"]);
        assert_eq!(s.modes, [1, 3]);
        let s = spec(&["--mode", "2", "--mode", "3", "--max-keep-s", "0"]);
        assert_eq!(
            (s.modes.as_slice(), s.mode3_max_keep_s),
            (&[2, 3][..], Some(0))
        );
        // No --mode: none named (the connector never fills in mode 3).
        assert_eq!(spec(&[]).modes, Vec::<u64>::new());
    }

    #[test]
    fn no_wall_clock_is_explicit_and_excludes_a_wall_clock() {
        let issue = |extra: &[&str]| {
            let mut args = vec!["batonly", "grant", "issue", "Alex"];
            args.extend_from_slice(extra);
            Cli::try_parse_from(args)
        };
        let Command::Grant(g) = issue(&["--no-wall-clock"]).unwrap().command else {
            panic!("not grant")
        };
        let connector::GrantCommand::Issue { opts, .. } = g.command else {
            panic!("not issue")
        };
        assert!(opts.check_wall_clock().is_ok());
        let spec = opts.spec();
        assert_eq!((spec.wall_clock_s, spec.no_wall_clock), (None, true));
        assert!(issue(&["--no-wall-clock", "--wall-clock", "60"]).is_err());
        let Command::Grant(g) = issue(&["--wall-clock", "0"]).unwrap().command else {
            panic!("not grant")
        };
        let connector::GrantCommand::Issue { opts, .. } = g.command else {
            panic!("not issue")
        };
        let e = opts.check_wall_clock().unwrap_err();
        assert!(e.contains("--no-wall-clock"), "{e}");
        // The default is still an hour.
        let Command::Grant(g) = issue(&[]).unwrap().command else {
            panic!("not grant")
        };
        let connector::GrantCommand::Issue { opts, .. } = g.command else {
            panic!("not issue")
        };
        assert_eq!(opts.spec().wall_clock_s, Some(3600));
        // `grant audit` takes --verify or --raw, not both.
        assert!(
            Cli::try_parse_from(["batonly", "grant", "audit", "Alex", "--verify", "--raw"])
                .is_err()
        );
    }
}
