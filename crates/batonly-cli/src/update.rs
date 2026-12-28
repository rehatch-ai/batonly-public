//! `batonly update`: replace this `batonly` with the latest signed release
//! (#19). The checks are in `batonly-update`; this is the command around
//! them: what to tell the user, when to ask, when to refuse, and what to do
//! about a running connector.

use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use batonly_connector::service;
use batonly_core::types::Timestamp;
use batonly_relay_client::device_dir::{DataDir, LockGuard, lock_file};
use batonly_update::{
    Channel, Check, HttpsTransport, KeyChange, KeyId, Pending, ReleaseKeys, STALE_AFTER, Target,
    Transport, UpdateError, Updater, Version, utc_date,
};
use clap::Args;
use serde_json::json;

use crate::commands::print_json;
use crate::exit;

#[derive(Debug, Args)]
pub struct UpdateArgs {
    /// Only check: report whether a newer release exists, install
    /// nothing. (The release's signing time is still recorded, but only in
    /// a data directory that is already there: this never creates it or
    /// changes its mode.)
    #[arg(long)]
    pub check: bool,

    /// Install without asking.
    #[arg(long, short = 'y')]
    pub yes: bool,

    /// The update channel to check, for this run only [default: the one
    /// this build is for]. Updates never go to an older version, so moving
    /// from beta to stable waits until stable is newer than this beta. The
    /// installed build then follows its own channel.
    #[arg(long, value_name = "CHANNEL", value_parser = ["stable", "beta"])]
    pub channel: Option<String>,

    /// The data directory whose pairing, task commands and connector to
    /// check for, and where the newest release signing time seen is kept
    /// [default: `$BATONLY_DATA_DIR`, else the connector's folder
    /// (see `connector doctor`) if one is set up here, else ~/.config/batonly]
    #[arg(long, value_name = "DIR")]
    pub data_dir: Option<PathBuf>,
}

/// How long the new binary gets to answer `--version`.
const VERSION_CHECK: Duration = Duration::from_secs(30);

pub fn run(args: &UpdateArgs, json: bool) -> u8 {
    match update(args, json) {
        Ok(code) => code,
        Err(e) => {
            if json {
                print_json(&e.to_json());
            }
            eprintln!("error: {}", crate::commands::clean_line(&e.message));
            exit::NOT_DONE
        }
    }
}

/// Why `batonly update` stopped: the message, and the code of an error
/// that has one of its own (`update_key_retired`, `update_key_unknown`,
/// #263), which `--json` adds.
#[derive(Debug)]
struct Failure {
    message: String,
    code: Option<&'static str>,
}

impl Failure {
    fn to_json(&self) -> serde_json::Value {
        let mut v = json!({"error": self.message});
        if let Some(code) = self.code {
            v["code"] = code.into();
        }
        v
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self {
            message,
            code: None,
        }
    }
}

impl From<UpdateError> for Failure {
    fn from(e: UpdateError) -> Self {
        Self {
            code: e.code(),
            message: e.to_string(),
        }
    }
}

/// The channel to check: `--channel`, else the one this build is for
/// (`BATONLY_UPDATE_CHANNEL` when it was built). Not saved anywhere: an
/// installed beta build follows beta by itself, a stable build stable.
pub fn channel(args: &UpdateArgs) -> Result<Channel, String> {
    args.channel
        .as_deref()
        .map_or(Ok(Channel::BUILT), Channel::parse)
        .map_err(|e| e.to_string())
}

fn update(args: &UpdateArgs, json: bool) -> Result<u8, Failure> {
    let channel = channel(args)?;
    let keys = ReleaseKeys::embedded()?;
    let target = Target::current()?;
    let current = Version::parse(batonly_core::VERSION)?;
    let transport = HttpsTransport::new()?;
    // The update record (newest signing time seen, retired-key floor) belongs
    // to this binary, not to a role: it stays in A's root, where it always
    // was. Pairing and task locks and the running connector are checked in
    // the connector's folder too (#396).
    let (dir, guarded) = update_dirs(args.data_dir.clone());
    let release = Release {
        transport: &transport,
        keys: &keys,
        current,
        target,
        channel,
    };
    let (updater, check) = check_and_record(
        &release,
        &dir,
        args.check,
        Timestamp::now(),
        batonly_update::unix_now(),
        json,
    )?;
    let Some(pending) = check.pending.clone() else {
        report_current(&check, json);
        return Ok(exit::DONE);
    };
    if args.check {
        report_available(&check, &pending, json);
        return Ok(exit::DONE);
    }

    let exe = this_exe()?;
    for d in &guarded {
        busy(d)?;
    }

    let backup = batonly_update::install::backup_path(&exe);
    let say = |line: String| {
        if json {
            eprintln!("{line}");
        } else {
            println!("{line}");
        }
    };
    say(format!(
        "Update available on the {} channel: batonly {} -> {} (commit {}).",
        check.channel, check.current, pending.version, check.commit
    ));
    say(format!("Replaces: {}", exe.display()));
    say(format!("Keeps the current one as: {}", backup.display()));
    say(format!("Downloads: {}", pending.url));
    if !args.yes && !confirm()? {
        say("Not updated.".to_owned());
        return Ok(exit::NOT_DONE);
    }

    let binary = updater.fetch_binary(&pending)?;
    // A pairing or task command may have started during the download; hold
    // their locks across the swap so none starts during it.
    let mut locks = Vec::new();
    for d in &guarded {
        locks.extend(hold_locks(d)?);
    }
    let installed = batonly_update::install(&exe, &binary, |p| reports_version(p, pending.version))
        .map_err(|e| e.to_string())?;

    let restart = guarded.iter().find_map(|d| connector_note(d.root()));
    if json {
        print_json(&json!({
            "channel": check.channel.as_str(),
            "current": check.current.to_string(),
            "latest": pending.version.to_string(),
            "commit": check.commit,
            "signed_at": check.signed_at,
            "stale": check.stale,
            "signed_by": check.signed_by.to_string(),
            "key_changed": key_changed_json(&check),
            "update_available": true,
            "installed": true,
            "exe": installed.exe,
            "backup": installed.backup,
            "connector": restart,
        }));
    } else {
        println!(
            "Updated to batonly {}. To roll back, move {} over {}.",
            pending.version,
            installed.backup.display(),
            installed.exe.display()
        );
        if let Some(note) = &restart {
            println!("{note}");
        }
    }
    Ok(exit::DONE)
}

/// Record the signing time of a checked release as the newest seen (SC-07):
/// a beta-signed time in `beta`; a stable-form time in `stable`, and on the
/// beta channel (where the feed names a stable release: graduation) in
/// `beta` as well. So a feed pointed back from a graduated stable release
/// to an older beta is refused by the beta record. Each channel is checked
/// against its own record only (a feed still naming the graduated release
/// after a stable patch is "nothing to do", not an alarm). `check_only`
/// (`--check`) records only in a data directory that already exists,
/// without changing it.
fn record_seen(
    dir: &DataDir,
    check: &Check,
    check_only: bool,
    now: Timestamp,
) -> Result<(), batonly_relay_client::device_dir::DataDirError> {
    let channels: &[Channel] = match (check.beta_signed, check.channel) {
        (true, _) => &[Channel::Beta],
        (false, Channel::Stable) => &[Channel::Stable],
        (false, Channel::Beta) => &[Channel::Beta, Channel::Stable],
    };
    for channel in channels {
        let channel = channel.as_str();
        if check_only {
            dir.record_update_seen_if_present(channel, check.signed_at, now)
                .map(|_| ())?;
        } else {
            dir.record_update_seen(channel, check.signed_at, now)?;
        }
    }
    Ok(())
}

/// The retired key IDs of `update-seen.json` as key IDs. The record only
/// holds well-formed ones (a malformed list is set aside as damage), so
/// none is dropped here in practice.
fn retired_keys(recorded: &[String]) -> Vec<KeyId> {
    recorded.iter().filter_map(|k| KeyId::parse(k)).collect()
}

/// What is checked: this build's release keys, version, platform and the
/// channel, fetched through `transport`.
struct Release<'a, T: Transport> {
    transport: &'a T,
    keys: &'a ReleaseKeys,
    current: Version,
    target: Target,
    channel: Channel,
}

/// Check the channel's latest release against `update-seen.json` (the
/// newest signing time seen on the channel, SC-07, and the release keys
/// seen retired, the key floor, #263), at `now` (`unix_now` in unix
/// seconds), and record what it proves: a key change first (also when the
/// release is refused after the standby's signature verified, review F1),
/// then the signing time. `check_only` (`--check`) records only in a data
/// directory that already exists. Returns the updater, for the download.
fn check_and_record<'a, T: Transport>(
    release: &Release<'a, T>,
    dir: &DataDir,
    check_only: bool,
    now: Timestamp,
    unix_now: u64,
    json: bool,
) -> Result<(Updater<'a, T>, Check), Failure> {
    // Under the record's lock, so a damaged file is set aside only when no
    // other check is writing it.
    let (seen, damaged) = dir
        .load_update_record_locked(now)
        .map_err(|e| e.to_string())?;
    if damaged {
        eprintln!(
            "warning: {} was damaged and was set aside; the newest release signing time seen and the release keys seen retired start again from this check",
            dir.root().join("update-seen.json").display()
        );
    }
    let channel = release.channel;
    let newest = seen.times.get(channel.as_str()).copied();
    let updater = Updater::new(
        release.transport,
        release.keys,
        release.current,
        release.target,
        channel,
        newest,
        retired_keys(&seen.retired_keys),
    );
    let check = match updater.check_at(unix_now) {
        Ok(check) => check,
        Err(e) => {
            if let Some(change) = e.key_change() {
                note_key_change(dir, channel, change, check_only, now, json);
            }
            return Err(e.into());
        }
    };
    if let Some(change) = check.key_change {
        note_key_change(dir, channel, change, check_only, now, json);
    }
    if let Err(e) = record_seen(dir, &check, check_only, now) {
        eprintln!("warning: could not record the release's signing time: {e}");
    }
    if check.stale {
        eprintln!("warning: {}", stale_message(&check));
    }
    Ok((updater, check))
}

/// A release signed by the standby key verified: record the retired key
/// and tell the user, in words that depend on whether it was recorded (a
/// failure is also a warning).
fn note_key_change(
    dir: &DataDir,
    channel: Channel,
    change: KeyChange,
    check_only: bool,
    now: Timestamp,
    json: bool,
) {
    let recorded = match record_retired(dir, change, check_only, now) {
        Ok(recorded) => recorded,
        Err(e) => {
            eprintln!(
                "warning: could not record that release key {} is retired: {e}",
                change.retired
            );
            false
        }
    };
    let note = key_change_message(channel, change, recorded);
    if json {
        eprintln!("{note}");
    } else {
        println!("{note}");
    }
}

/// Record the key a standby-signed release retired (the key floor, #263),
/// for both channels. `check_only` (`--check`) records only in a data
/// directory that already exists, as [`record_seen`]. Whether it was
/// recorded.
fn record_retired(
    dir: &DataDir,
    change: KeyChange,
    check_only: bool,
    now: Timestamp,
) -> Result<bool, batonly_relay_client::device_dir::DataDirError> {
    let id = change.retired.to_string();
    if check_only {
        dir.record_retired_key_if_present(&id, now)
    } else {
        dir.record_retired_key(&id, now).map(|()| true)
    }
}

/// What the user is told when the latest release is signed by this build's
/// standby key (docs/dev/releases.md, "Trust rules in the clients"). The
/// same words for a planned and an emergency rotation: the signed comment
/// doesn't say which, so it names where key changes are announced.
/// `recorded`: the retired key was written to `update-seen.json`. Only then
/// does it say the previous key is refused from now on.
fn key_change_message(channel: Channel, change: KeyChange, recorded: bool) -> String {
    let trusted = change.trusted;
    let retired = change.retired;
    let effect = if recorded {
        format!(
            "Batonly now trusts only that key, and refuses releases signed by the previous one ({retired})."
        )
    } else {
        format!(
            "This computer hasn't recorded the change, so the previous key ({retired}) is still accepted here until a check records it."
        )
    };
    format!(
        "Release key changed: the latest {channel} release is signed by Batonly's next release key (key ID {trusted}). {effect} Key changes are announced on https://batonly.ai (and in the README at https://github.com/rehatch-ai/batonly-public); if this one isn't announced there, report it."
    )
}

/// `key_changed` in `--json` output: the retired and the trusted key IDs,
/// or null.
fn key_changed_json(check: &Check) -> serde_json::Value {
    check.key_change.map_or(
        serde_json::Value::Null,
        |c| json!({"retired": c.retired.to_string(), "trusted": c.trusted.to_string()}),
    )
}

fn report_current(check: &Check, json: bool) {
    if json {
        print_json(&json!({
            "channel": check.channel.as_str(),
            "current": check.current.to_string(),
            "latest": check.latest.to_string(),
            "commit": check.commit,
            "signed_at": check.signed_at,
            "stale": check.stale,
            "signed_by": check.signed_by.to_string(),
            "key_changed": key_changed_json(check),
            "update_available": false,
        }));
    } else {
        println!("{}", current_message(check));
    }
}

fn current_message(check: &Check) -> String {
    if check.latest < check.current {
        format!(
            "batonly {current} is newer than the latest {channel} release ({latest}); nothing to do: updates never downgrade, so it stays on {current} until the {channel} channel passes it.",
            current = check.current,
            latest = check.latest,
            channel = check.channel,
        )
    } else {
        format!(
            "batonly {} is up to date on the {} channel.",
            check.current, check.channel
        )
    }
}

/// The warning for a channel's latest release signed more than
/// [`STALE_AFTER`] ago (SC-07).
fn stale_message(check: &Check) -> String {
    format!(
        "the latest {channel} release ({latest}) was signed on {date}, more than {days} days ago. If the releases page (https://github.com/{repo}/releases) lists a newer {channel} release, this computer isn't seeing it: report it.",
        channel = check.channel,
        latest = check.latest,
        date = utc_date(check.signed_at),
        days = STALE_AFTER.as_secs() / 86_400,
        repo = batonly_update::RELEASES_REPO,
    )
}

fn report_available(check: &Check, pending: &Pending, json: bool) {
    if json {
        print_json(&json!({
            "channel": check.channel.as_str(),
            "current": check.current.to_string(),
            "latest": pending.version.to_string(),
            "commit": check.commit,
            "signed_at": check.signed_at,
            "stale": check.stale,
            "signed_by": check.signed_by.to_string(),
            "key_changed": key_changed_json(check),
            "update_available": true,
            "archive": pending.archive,
            "url": pending.url,
        }));
    } else {
        println!(
            "Update available on the {} channel: batonly {} -> {} (commit {}). Run `{}` to install it.",
            check.channel,
            check.current,
            pending.version,
            check.commit,
            install_command(check.channel)
        );
    }
}

/// The command that installs from `channel`: `--channel` only when it
/// isn't this build's own.
fn install_command(channel: Channel) -> String {
    if channel == Channel::BUILT {
        "batonly update".to_owned()
    } else {
        format!("batonly update --channel {channel}")
    }
}

/// The running executable's real path. Refused inside a Homebrew Cellar,
/// which Homebrew manages.
fn this_exe() -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|e| format!("cannot find this executable: {e}"))?;
    let shown = exe.to_string_lossy();
    if shown.contains("/Cellar/") {
        return Err(format!(
            "{} was installed by Homebrew; update it with Homebrew instead",
            exe.display()
        ));
    }
    if shown.contains("/target/debug/") || shown.contains("/target/release/") {
        eprintln!(
            "warning: {} is in a cargo build folder; the update replaces that build",
            exe.display()
        );
    }
    Ok(exe)
}

/// Refuse while a pairing or a `batonly task` command runs on the data
/// directory: they would carry on with the old binary, or be cut off by a
/// restart.
/// The record's folder first, then the connector's if it is another one.
fn guarded_dirs(record: &DataDir, extra: Vec<PathBuf>) -> Vec<DataDir> {
    let abs = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let mut seen = vec![abs(record.root())];
    let mut v = vec![record.clone()];
    for p in extra {
        let a = abs(&p);
        if !seen.contains(&a) {
            seen.push(a);
            v.push(DataDir::new(p));
        }
    }
    v
}

/// The record's folder (`--data-dir`, else A's root: never the connector's,
/// and never an error when both default roots hold a connector) and the
/// folders to guard: that one, and with no `--data-dir` and no
/// `$BATONLY_DATA_DIR` both default roots.
fn update_dirs(flag: Option<PathBuf>) -> (DataDir, Vec<DataDir>) {
    let env_set = std::env::var_os("BATONLY_DATA_DIR").is_some();
    let home = batonly_relay_client::device_dir::home_dir().unwrap_or_else(std::env::temp_dir);
    update_dirs_in(flag, crate::pair::default_data_dir(), env_set, &home)
}

fn update_dirs_in(
    flag: Option<PathBuf>,
    requester: PathBuf,
    env_set: bool,
    home: &Path,
) -> (DataDir, Vec<DataDir>) {
    let guarded_flag = flag.is_some();
    let record = DataDir::new(flag.unwrap_or(requester));
    let extra = if guarded_flag || env_set {
        Vec::new()
    } else {
        vec![
            home.join(".config").join("batonly"),
            batonly_relay_client::device_dir::provider_dir_under(home),
        ]
    };
    let g = guarded_dirs(&record, extra);
    (record, g)
}

fn busy(dir: &DataDir) -> Result<(), String> {
    if dir.pairing_in_progress() {
        return Err(format!(
            "a pairing is in progress on {}; finish it, then update",
            dir.root().display()
        ));
    }
    if dir.requester_running() {
        return Err(format!(
            "a `batonly task` command is running on {}; let it finish, then update",
            dir.root().display()
        ));
    }
    Ok(())
}

/// Take the pairing and `batonly task` locks (without waiting), so neither
/// starts while the binary is swapped. Nothing to hold on a data directory
/// that doesn't exist.
fn hold_locks(dir: &DataDir) -> Result<Vec<LockGuard>, String> {
    if !dir.root().is_dir() {
        return Ok(Vec::new());
    }
    busy(dir)?;
    let pairing = dir.pairing_guard().map_err(|e| e.to_string())?;
    let requester = lock_file(&dir.requester_lock_path())
        .map_err(|e| e.to_string())?
        .ok_or_else(|| {
            format!(
                "a `batonly task` command is running on {}; let it finish, then update",
                dir.root().display()
            )
        })?;
    Ok(vec![pairing, requester])
}

fn confirm() -> Result<bool, String> {
    if !std::io::stdin().is_terminal() {
        return Err("not a terminal, so there's no one to ask: add --yes to install".into());
    }
    eprint!("Install it? [y/N] ");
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

/// The new binary must run and say `batonly <version>`.
fn reports_version(path: &Path, want: Version) -> Result<(), String> {
    let child = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run it: {e}"))?;
    let pid = child.id();
    // Read its output on another thread, so a full pipe can't stall it.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let Ok(out) = rx.recv_timeout(VERSION_CHECK) else {
        stop(pid);
        return Err(format!(
            "`--version` didn't answer within {} s",
            VERSION_CHECK.as_secs()
        ));
    };
    let out = out.map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&out.stdout);
    let expected = format!("batonly {want}");
    if !out.status.success() || text.trim() != expected {
        return Err(format!(
            "`--version` said {:?}, expected {expected:?}",
            text.trim()
        ));
    }
    Ok(())
}

/// Stop a `--version` run that hung (best effort; it is our own child).
fn stop(pid: u32) {
    let (cmd, args): (&str, Vec<String>) = if cfg!(windows) {
        (
            "taskkill",
            vec!["/F".into(), "/PID".into(), pid.to_string()],
        )
    } else {
        // The shared guard (#726): never 0, 1, this process or its group.
        #[cfg(unix)]
        let Some(target) = batonly_core::signal_guard::kill_target(pid, false) else {
            return;
        };
        #[cfg(not(unix))]
        let target = pid.to_string();
        ("kill", vec!["-KILL".into(), "--".into(), target])
    };
    let _ = Command::new(cmd)
        .args(&args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// What to tell the user about a connector still running the old binary.
/// The connector is never restarted here: a restart ends its running tasks
/// `Interrupted`, so B chooses when.
fn connector_note(data_dir: &Path) -> Option<String> {
    if let Some(note) = service_note() {
        return Some(note);
    }
    batonly_connector::daemon::is_running(data_dir).then(|| {
        "A connector is running on this data directory with the old version. Restart it when no task is running: press Ctrl-C where `batonly connector run` runs, then start it again.".to_owned()
    })
}

fn service_note() -> Option<String> {
    let platform = service::Platform::current().ok()?;
    // `%USERPROFILE%` on Windows, which sets no `HOME`.
    let home = service::service_home().filter(|h| h.is_absolute())?;
    let mut runner = service::SystemRunner;
    let mut env = service::Env {
        platform,
        home,
        xdg_config_home: std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
        runner: &mut runner,
        log: Vec::new(),
    };
    let s = service::status(&mut env).ok()?;
    if s.installed != "batonly" || !s.loaded {
        return None;
    }
    let how = match platform {
        service::Platform::Windows => "batonly connector service restart".to_owned(),
        service::Platform::Systemd => format!("systemctl --user restart {}", service::SYSTEMD_UNIT),
        service::Platform::Launchd => {
            "batonly connector service uninstall && batonly connector service install".to_owned()
        }
    };
    Some(format!(
        "The connector service is running the old version until it restarts. Restart it when no task is running (running tasks end Interrupted): {how}"
    ))
}

#[cfg(test)]
mod tests {
    use batonly_update::{Channel, Check, Version};

    use super::*;

    fn args(channel: Option<&str>) -> UpdateArgs {
        UpdateArgs {
            check: false,
            yes: false,
            channel: channel.map(str::to_owned),
            data_dir: None,
        }
    }

    fn check(channel: Channel, current: &str, latest: &str) -> Check {
        Check {
            channel,
            current: Version::parse(current).unwrap(),
            latest: Version::parse(latest).unwrap(),
            commit: "0".repeat(40),
            signed_at: 1_795_000_000,
            beta_signed: channel == Channel::Beta,
            stale: false,
            signed_by: key(1),
            key_change: None,
            pending: None,
        }
    }

    fn key(n: u8) -> KeyId {
        KeyId::parse(&format!("07060504030201{n:02X}")).unwrap()
    }

    #[test]
    fn a_key_change_says_which_key_is_trusted_now() {
        let mut c = check(Channel::Stable, "0.9.3", "1.0.0");
        let change = KeyChange {
            retired: key(1),
            trusted: key(2),
        };
        c.key_change = Some(change);
        let m = key_change_message(Channel::Stable, change, true);
        assert!(
            m.starts_with(
                "Release key changed: the latest stable release is signed by Batonly's next release key (key ID 0706050403020102). Batonly now trusts only that key, and refuses releases signed by the previous one (0706050403020101)."
            ),
            "{m}"
        );
        assert!(
            m.ends_with(
                "Key changes are announced on https://batonly.ai (and in the README at https://github.com/rehatch-ai/batonly-public); if this one isn't announced there, report it."
            ),
            "{m}"
        );
        assert_eq!(
            key_changed_json(&c),
            json!({"retired": "0706050403020101", "trusted": "0706050403020102"})
        );
        c.key_change = None;
        assert_eq!(key_changed_json(&c), serde_json::Value::Null);
        // Not recorded (`--check` without a data directory, or a failed
        // write): it doesn't claim the old key is refused.
        let m = key_change_message(Channel::Beta, change, false);
        assert!(!m.contains("now trusts only"), "{m}");
        assert!(
            m.contains("the previous key (0706050403020101) is still accepted here"),
            "{m}"
        );
    }

    #[test]
    fn a_retired_key_is_recorded_for_both_channels_check_only_if_present() {
        let tmp = tempfile::tempdir().unwrap();
        let now = Timestamp::from_unix_seconds(1_796_000_000);
        let dir = DataDir::new(tmp.path().join("data"));
        let change = KeyChange {
            retired: key(1),
            trusted: key(2),
        };
        // `--check` with no data directory: nothing created.
        assert!(!record_retired(&dir, change, true, now).unwrap());
        assert!(!dir.root().exists());
        assert!(record_retired(&dir, change, false, now).unwrap());
        let (seen, _) = dir.load_update_record(now).unwrap();
        assert_eq!(seen.retired_keys, ["0706050403020101"]);
        // Read back as key IDs the updater refuses.
        assert_eq!(retired_keys(&seen.retired_keys), [key(1)]);
    }

    #[test]
    fn key_errors_carry_their_code_in_json() {
        let e = Failure::from(UpdateError::RetiredKey(key(1)));
        let v = e.to_json();
        assert_eq!(v["code"], "update_key_retired");
        assert!(v["error"].as_str().unwrap().contains("names a retired key"));
        let plain = Failure::from("no network".to_owned()).to_json();
        assert_eq!(plain, json!({"error": "no network"}));
    }

    #[test]
    fn the_channel_is_the_flag_else_the_build_s() {
        assert_eq!(channel(&args(None)).unwrap(), Channel::BUILT);
        assert_eq!(channel(&args(Some("beta"))).unwrap(), Channel::Beta);
        assert_eq!(channel(&args(Some("stable"))).unwrap(), Channel::Stable);
        assert!(channel(&args(Some("nightly"))).is_err());
    }

    #[test]
    fn a_beta_ahead_of_stable_says_it_stays() {
        let m = current_message(&check(Channel::Stable, "0.9.3", "0.8.0"));
        assert!(
            m.contains("newer than the latest stable release (0.8.0)"),
            "{m}"
        );
        assert!(
            m.contains("stays on 0.9.3 until the stable channel passes it"),
            "{m}"
        );
        let m = current_message(&check(Channel::Beta, "0.9.3", "0.9.3"));
        assert_eq!(m, "batonly 0.9.3 is up to date on the beta channel.");
    }

    #[test]
    fn an_old_release_warning_names_the_channel_and_date() {
        let mut c = check(Channel::Beta, "0.9.3", "0.9.3");
        c.stale = true;
        let m = stale_message(&c);
        assert!(
            m.starts_with(
                "the latest beta release (0.9.3) was signed on 2026-11-18, more than 90 days ago."
            ),
            "{m}"
        );
        assert!(
            m.contains("https://github.com/rehatch-ai/batonly-releases/releases"),
            "{m}"
        );
    }

    #[test]
    fn the_update_record_stays_in_a_s_root_whatever_connectors_exist() {
        use batonly_relay_client::device_dir::connector_config_path;
        let home = tempfile::tempdir().unwrap();
        let a = home.path().join(".config").join("batonly");
        let p = home.path().join(".config").join("batonly-provider");
        let now = Timestamp::from_unix_seconds(1_800_000_000);
        let c = check(Channel::Beta, "0.9.3", "0.9.4");
        record_seen(&DataDir::new(&a), &c, false, now).unwrap();
        for roots in [vec![&p], vec![&a, &p]] {
            for r in roots {
                let cfg = connector_config_path(r);
                std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
                std::fs::write(&cfg, b"x = 1\n").unwrap();
            }
            // A connector in the provider folder, then in both: the record
            // is A's, and nothing fails.
            let (record, guarded) = update_dirs_in(None, a.clone(), false, home.path());
            assert_eq!(record.root(), a);
            assert!(seen(&record, now).contains_key("beta"));
            let roots: Vec<_> = guarded.iter().map(|d| d.root().to_path_buf()).collect();
            assert_eq!(roots, [a.clone(), p.clone()]);
        }
        // --data-dir is the record and the only folder, and a `.`-spelled
        // path to the same folder is not listed twice.
        let odd = a.join(".");
        let (record, guarded) = update_dirs_in(Some(a.clone()), a.clone(), false, home.path());
        assert_eq!((record.root(), guarded.len()), (a.as_path(), 1));
        assert_eq!(guarded_dirs(&DataDir::new(&a), vec![odd]).len(), 1);
    }

    fn seen(dir: &DataDir, now: Timestamp) -> std::collections::BTreeMap<String, u64> {
        dir.load_update_seen(now).unwrap().0
    }

    #[test]
    fn a_graduated_time_goes_in_both_records_a_beta_time_in_beta_only() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::new(tmp.path().join("data"));
        let now = Timestamp::from_unix_seconds(1_796_000_000);
        let mut graduated = check(Channel::Beta, "0.9.3", "1.0.0");
        graduated.beta_signed = false;
        record_seen(&dir, &graduated, false, now).unwrap();
        // A graduated release seen on beta: in both records.
        assert_eq!(
            seen(&dir, now).keys().collect::<Vec<_>>(),
            ["beta", "stable"]
        );
        // A beta-signed time only in the beta record.
        let dir2 = DataDir::new(tmp.path().join("data2"));
        record_seen(&dir2, &check(Channel::Beta, "0.9.3", "0.9.4"), false, now).unwrap();
        assert_eq!(seen(&dir2, now).keys().collect::<Vec<_>>(), ["beta"]);
        // A stable-form release on the stable channel only in `stable`.
        let dir3 = DataDir::new(tmp.path().join("data3"));
        record_seen(&dir3, &check(Channel::Stable, "0.9.3", "1.0.0"), false, now).unwrap();
        assert_eq!(seen(&dir3, now).keys().collect::<Vec<_>>(), ["stable"]);
    }

    #[test]
    fn check_only_never_creates_or_re_modes_the_data_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let now = Timestamp::from_unix_seconds(1_796_000_000);
        let dir = DataDir::new(tmp.path().join("data"));
        let c = check(Channel::Stable, "0.9.3", "1.0.0");
        record_seen(&dir, &c, true, now).unwrap();
        assert!(!dir.root().exists());
        std::fs::create_dir(dir.root()).unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(
            dir.root(),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        record_seen(&dir, &c, true, now).unwrap();
        assert_eq!(seen(&dir, now)["stable"], 1_795_000_000);
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(
                &std::fs::metadata(dir.root()).unwrap().permissions()
            ) & 0o777,
            0o755
        );
    }

    #[test]
    fn the_install_hint_names_another_channel_only() {
        assert_eq!(install_command(Channel::BUILT), "batonly update");
        let other = if Channel::BUILT == Channel::Beta {
            Channel::Stable
        } else {
            Channel::Beta
        };
        assert_eq!(
            install_command(other),
            format!("batonly update --channel {other}")
        );
    }

    // ---- the command's wiring, against a served release (#263) ---------

    use std::collections::HashMap;

    use base64::Engine as _;
    use batonly_update::{LATEST_SIG_URL, LATEST_SUMS_URL, Response};
    use blake2::Digest as _;
    use ed25519_dalek::Signer as _;

    /// When the test releases are signed, and the clock a day later.
    const SIGNED: u64 = 1_795_000_000;
    const NOW: u64 = SIGNED + 86_400;

    /// A throwaway minisign key pair, signing prehashed as `minisign -S`.
    struct TestKey {
        sk: ed25519_dalek::SigningKey,
        id: [u8; 8],
    }

    impl TestKey {
        fn new(seed: u8) -> Self {
            Self {
                sk: ed25519_dalek::SigningKey::from_bytes(&[seed; 32]),
                id: [seed, 1, 2, 3, 4, 5, 6, 7],
            }
        }

        fn public(&self) -> String {
            let mut b = b"Ed".to_vec();
            b.extend_from_slice(&self.id);
            b.extend_from_slice(self.sk.verifying_key().as_bytes());
            format!("untrusted comment: test key\n{}\n", b64(&b))
        }

        fn key_id(&self) -> String {
            ReleaseKeys::parse(&self.public())
                .unwrap()
                .current()
                .to_string()
        }

        fn sign(&self, data: &[u8], comment: &str) -> String {
            let sig = self.sk.sign(&blake2::Blake2b512::digest(data)).to_bytes();
            let mut line = b"ED".to_vec();
            line.extend_from_slice(&self.id);
            line.extend_from_slice(&sig);
            let mut global = sig.to_vec();
            global.extend_from_slice(comment.as_bytes());
            let gsig = self.sk.sign(&global).to_bytes();
            format!(
                "untrusted comment: sig\n{}\ntrusted comment: {comment}\n{}\n",
                b64(&line),
                b64(&gsig)
            )
        }
    }

    fn b64(b: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(b)
    }

    /// The stable channel's latest release, signed by `key` at `signed_at`.
    struct Served(HashMap<String, Vec<u8>>);

    impl Served {
        fn release(key: &TestKey, version: &str, signed_at: u64) -> Self {
            let sums = format!(
                "{}  batonly-{version}-macos-universal.tar.gz\n",
                "a".repeat(64)
            );
            let comment = format!(
                "batonly v{version} {} timestamp:{signed_at}",
                "0".repeat(40)
            );
            let sig = key.sign(sums.as_bytes(), &comment);
            Self(HashMap::from([
                (LATEST_SUMS_URL.to_owned(), sums.into_bytes()),
                (LATEST_SIG_URL.to_owned(), sig.into_bytes()),
            ]))
        }
    }

    impl Transport for Served {
        fn get(&self, url: &str, _: u64, _: std::time::Instant) -> Result<Response, UpdateError> {
            Ok(self.0.get(url).map_or(
                Response {
                    status: 404,
                    location: None,
                    body: Vec::new(),
                },
                |body| Response {
                    status: 200,
                    location: None,
                    body: body.clone(),
                },
            ))
        }
    }

    /// `batonly update`'s check with this build's keys `{a, b}` at 0.2.0.
    fn run_check(
        keys: &ReleaseKeys,
        served: &Served,
        dir: &DataDir,
        check_only: bool,
    ) -> Result<Check, Failure> {
        let release = Release {
            transport: served,
            keys,
            current: Version::parse("0.2.0").unwrap(),
            target: Target::MACOS,
            channel: Channel::Stable,
        };
        check_and_record(
            &release,
            dir,
            check_only,
            Timestamp::from_unix_seconds(i64::try_from(NOW).unwrap()),
            NOW,
            false,
        )
        .map(|(_, check)| check)
    }

    fn retired_in(dir: &DataDir) -> Vec<String> {
        dir.load_update_record(Timestamp::from_unix_seconds(i64::try_from(NOW).unwrap()))
            .unwrap()
            .0
            .retired_keys
    }

    #[test]
    fn the_command_records_a_key_change_and_then_refuses_the_old_key() {
        let (key_a, key_b) = (TestKey::new(1), TestKey::new(2));
        let keys = ReleaseKeys::parse(&format!("{}{}", key_a.public(), key_b.public())).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::new(tmp.path().join("data"));
        // `--check` without a data directory: taken, nothing recorded.
        let served = Served::release(&key_b, "0.3.0", SIGNED);
        let check = run_check(&keys, &served, &dir, true).unwrap();
        assert!(check.key_change.is_some());
        assert!(!dir.root().exists());
        // The standby signs: the old key is recorded as retired.
        run_check(&keys, &served, &dir, false).unwrap();
        assert_eq!(retired_in(&dir), [key_a.key_id()]);
        // The old key's release, signed later: refused from the record.
        let old = Served::release(&key_a, "0.4.0", SIGNED + 60);
        let e = run_check(&keys, &old, &dir, false).unwrap_err();
        assert_eq!(e.code, Some("update_key_retired"), "{}", e.message);
    }

    /// Review F1 through the command: a release by the old key dated a day
    /// ahead is recorded; the standby's release dated now is refused as
    /// older, but the old key is retired all the same.
    #[test]
    fn the_command_retires_the_old_key_even_when_the_standby_release_is_refused() {
        let (key_a, key_b) = (TestKey::new(1), TestKey::new(2));
        let keys = ReleaseKeys::parse(&format!("{}{}", key_a.public(), key_b.public())).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::new(tmp.path().join("data"));
        let ahead = Served::release(&key_a, "0.3.0", NOW + 86_400);
        run_check(&keys, &ahead, &dir, false).unwrap();
        assert_eq!(retired_in(&dir), Vec::<String>::new());
        let emergency = Served::release(&key_b, "0.3.1", NOW);
        let e = run_check(&keys, &emergency, &dir, false).unwrap_err();
        assert!(
            e.message.contains("before the newest release"),
            "{}",
            e.message
        );
        assert_eq!(retired_in(&dir), [key_a.key_id()]);
        let again = Served::release(&key_a, "0.4.0", NOW + 86_400);
        let e = run_check(&keys, &again, &dir, false).unwrap_err();
        assert_eq!(e.code, Some("update_key_retired"), "{}", e.message);
    }
}
