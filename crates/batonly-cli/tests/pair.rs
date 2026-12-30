//! `batonly pair show` and `batonly pair join -` pair two data directories
//! through an in-process relay, answering the safety-code prompts at a
//! terminal (a pseudo-terminal, Unix only: the prompts refuse to run
//! without a person at a terminal, which the tests without one check).

#![allow(clippy::assert_is_empty)]
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

#[cfg(unix)]
mod tty;

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use batonly_relay::config::Config;
use batonly_relay::mailbox::MemoryMailbox;
use batonly_relay_client::clock::SystemClock;
use serde_json::Value;

/// `batonly pair --data-dir <dir> <args>` on a terminal.
#[cfg(unix)]
fn tty(dir: &Path, args: &[&str]) -> tty::Tty {
    let mut c = Command::new(env!("CARGO_BIN_EXE_batonly"));
    c.env("BATONLY_KEY_STORE", "file")
        .arg("pair")
        .arg("--data-dir")
        .arg(dir)
        .args(args);
    tty::spawn(c)
}

/// [`tty`] with `BATONLY_RELAY` set to `relay`, so a join over it is on the
/// usual relay and is not asked about (AC-07).
#[cfg(unix)]
fn tty_on(dir: &Path, relay: &str, args: &[&str]) -> tty::Tty {
    let mut c = Command::new(env!("CARGO_BIN_EXE_batonly"));
    c.env("BATONLY_KEY_STORE", "file")
        .env("BATONLY_RELAY", relay)
        .arg("pair")
        .arg("--data-dir")
        .arg(dir)
        .args(args);
    tty::spawn(c)
}

fn batonly(dir: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_batonly"));
    // Never the login keychain or another OS key store (#285).
    c.env("BATONLY_KEY_STORE", "file");
    c.arg("pair")
        .arg("--data-dir")
        .arg(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    c
}

/// Wait for a child, killing it after `limit`.
fn wait(mut child: Child, limit: Duration) -> (bool, String, String) {
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > limit {
            let _ = child.kill();
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn code_line(stderr: &str) -> String {
    stderr
        .lines()
        .find(|l| l.starts_with("Six words: "))
        .unwrap_or_default()
        .to_owned()
}

fn list(dir: &Path) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_batonly"))
        .env("BATONLY_KEY_STORE", "file")
        .args(["--json", "pair", "--data-dir"])
        .arg(dir)
        .arg("list")
        .output()
        .unwrap();
    assert!(out.status.success());
    serde_json::from_slice(&out.stdout).unwrap()
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn show_and_join_pair_two_devices() {
    let config = Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        relay_id: "127.0.0.1".to_owned(),
        ..Config::default()
    };
    let relay = batonly_relay::start(
        config,
        Arc::new(MemoryMailbox::new()),
        Arc::new(SystemClock),
    )
    .await
    .unwrap();
    let url = relay.ws_url();
    let (b_dir, a_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());

    let (bp, ap) = (b_dir.path().to_owned(), a_dir.path().to_owned());
    let (b, a) = tokio::task::spawn_blocking(move || {
        let mut show = tty(&bp, &["show", "--relay", &url, "--name", "B's Mac"]);
        let mut link = String::new();
        BufReader::new(show.child.stdout.as_mut().unwrap())
            .read_line(&mut link)
            .unwrap();
        assert!(link.starts_with("https://batonly.ai/pair#"), "{link}");
        show.send(b"y\n");

        let mut join = tty_on(&ap, &url, &["join", "-", "--name", "A's laptop"]);
        join.send(link.as_bytes());
        join.send(b"y\n");
        let a = join.wait(Duration::from_secs(60));
        let b = show.wait(Duration::from_secs(60));
        (b, a)
    })
    .await
    .unwrap();

    assert!(a.0, "join failed: {}\n{}", a.1, a.2);
    assert!(b.0, "show failed: {}\n{}", b.1, b.2);
    assert!(a.1.contains("Paired with B's Mac"), "{}", a.1);
    assert!(b.1.contains("Paired with A's laptop"), "{}", b.1);
    assert!(a.2.contains("Relay:        127.0.0.1"), "{}", a.2);
    let (ca, cb) = (code_line(&a.2), code_line(&b.2));
    assert_eq!(ca.split_whitespace().count(), 8, "{ca}");
    assert_eq!(ca, cb);

    let (la, lb) = (list(a_dir.path()), list(b_dir.path()));
    assert_eq!(la.as_array().unwrap().len(), 1);
    assert_eq!(lb.as_array().unwrap().len(), 1);
    assert_eq!(la[0]["role"], "joiner");
    assert_eq!(lb[0]["role"], "inviter");
    assert_eq!(la[0]["safety_code"], lb[0]["safety_code"]);
    assert_eq!(la[0]["safety_code_version"], 2);
    assert_eq!(lb[0]["safety_code_version"], 2);
    assert_eq!(la[0]["enc_key"]["device_id"], la[0]["device_id"]);
    assert_eq!(lb[0]["enc_key"]["device_id"], lb[0]["device_id"]);
    assert_ne!(la[0]["device_id"], lb[0]["device_id"]);
}

/// Two devices paired with `pair show` / `pair join`, then re-verified:
/// one runs `pair verify <peer>`, the other answers with `pair verify
/// --respond <peer>` (asked first, then the words). Both show the same
/// fresh words and both records end verified.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn pair_verify_and_respond_compare_fresh_words() {
    let relay = start_relay().await;
    let url = relay.ws_url();
    let (b_dir, a_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (bp, ap) = (b_dir.path().to_owned(), a_dir.path().to_owned());
    let (r, p, lb, la) = tokio::task::spawn_blocking(move || {
        let mut show = tty(&bp, &["show", "--relay", &url, "--name", "Bee"]);
        let mut link = String::new();
        BufReader::new(show.child.stdout.as_mut().unwrap())
            .read_line(&mut link)
            .unwrap();
        show.send(b"y\n");
        let mut join = tty_on(&ap, &url, &["join", "-", "--name", "Ay"]);
        join.send(link.as_bytes());
        join.send(b"y\n");
        assert!(join.wait(Duration::from_secs(60)).0);
        assert!(show.wait(Duration::from_secs(60)).0);

        let (la, lb) = (list(&ap), list(&bp));
        let (a_id, b_id) = (
            lb[0]["device_id"].as_str().unwrap().to_owned(),
            la[0]["device_id"].as_str().unwrap().to_owned(),
        );
        let mut respond = tty(&bp, &["verify", "--respond", "--wait", "60", &a_id]);
        respond.send(b"y\ny\n");
        let mut start = tty(&ap, &["verify", &b_id]);
        start.send(b"y\n");
        let r = start.wait(Duration::from_secs(90));
        let p = respond.wait(Duration::from_secs(90));
        (r, p, list(&bp), list(&ap))
    })
    .await
    .unwrap();
    assert!(r.0, "verify failed: {}\n{}", r.1, r.2);
    assert!(p.0, "respond failed: {}\n{}", p.1, p.2);
    assert!(p.2.contains("asks to check six words with you."), "{}", p.2);
    let (cr, cp) = (code_line(&r.2), code_line(&p.2));
    assert_eq!(cr.split_whitespace().count(), 8, "{cr}");
    assert_eq!(cr, cp);
    for l in [&la, &lb] {
        assert_eq!(l[0]["safety_code_verified"], true);
        assert_eq!(l[0]["safety_code_version"], 2);
    }
    assert_eq!(la[0]["safety_code"], lb[0]["safety_code"]);
}

/// Without a person at a terminal (standard input piped), every command
/// that asks to compare safety words refuses before it does anything.
#[test]
fn safety_word_prompts_refuse_without_a_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let link = batonly_core::pairing::PairingPayload::create(
        "ws://127.0.0.1:9/v1/ws",
        batonly_core::crypto::DeviceKey::from_seed(&[3; 32]).device_id(),
        [9; 32],
        None,
        vec![],
        batonly_core::types::Timestamp::now(),
    )
    .unwrap()
    .to_link()
    .as_str()
    .to_owned();
    for args in [
        vec!["show", "--relay", "ws://127.0.0.1:9/v1/ws"],
        vec!["join", "-"],
        vec!["join", link.as_str()],
    ] {
        let mut child = batonly(dir.path(), &args).spawn().unwrap();
        // A pipe that would answer "yes" to everything.
        let _ = child.stdin.as_mut().unwrap().write_all(b"y\ny\ny\n");
        let (ok, out, err) = wait(child, Duration::from_secs(30));
        assert!(!ok, "{args:?}: {out}");
        assert!(
            err.contains("comparing safety words needs a person at a terminal"),
            "{args:?}: {err}"
        );
        assert!(out.is_empty(), "{args:?} printed a link: {out}");
    }
    // Nothing was paired, and no link was recorded as used.
    assert!(list(dir.path()).as_array().unwrap().is_empty());
    assert!(!dir.path().join("used-links.json").exists());
}

#[test]
fn verify_refuses_an_unknown_peer() {
    let dir = tempfile::tempdir().unwrap();
    let out = batonly(dir.path(), &["verify", "nobody"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("no paired device matches"));
}

#[test]
fn join_refuses_a_bad_link() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_batonly"))
        .env("BATONLY_KEY_STORE", "file")
        .args(["pair", "--data-dir"])
        .arg(dir.path())
        .args(["join", "https://evil.example/pair#abc"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a Batonly pairing link"));
}

/// A paired device's record that can't be read may name the relay this
/// device uses: `pair show` and `pair join` refuse to start, before
/// anything is contacted.
#[test]
fn show_and_join_refuse_while_a_record_cant_be_read() {
    use batonly_core::crypto::DeviceKey;
    use batonly_core::pairing::PairingPayload;
    use batonly_core::types::Timestamp;
    use batonly_relay_client::device_dir::DataDir;

    let dir = tempfile::tempdir().unwrap();
    let other = DeviceKey::from_seed(&[5; 32]).device_id();
    let peers = DataDir::new(dir.path()).peers_dir().unwrap();
    std::fs::write(peers.join(format!("{other}.json")), b"not a pin").unwrap();
    let link = PairingPayload::create(
        "ws://127.0.0.1:9/v1/ws",
        DeviceKey::from_seed(&[3; 32]).device_id(),
        [9; 32],
        None,
        vec![],
        Timestamp::now(),
    )
    .unwrap()
    .to_link()
    .as_str()
    .to_owned();
    for args in [
        vec!["show", "--relay", "ws://127.0.0.1:9/v1/ws", "--no-grant"],
        vec!["join", link.as_str()],
    ] {
        let out = batonly(dir.path(), &args).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{err}");
        assert!(err.contains("can't be read"), "{err}");
    }
}

async fn start_relay() -> batonly_relay::Running {
    let config = Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        relay_id: "127.0.0.1".to_owned(),
        ..Config::default()
    };
    batonly_relay::start(
        config,
        Arc::new(MemoryMailbox::new()),
        Arc::new(SystemClock),
    )
    .await
    .unwrap()
}

/// The joiner's prompt is still waiting for an answer when the inviter
/// declines: the joiner must exit, not hang on its stdin read.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_decline_while_the_prompt_is_open_does_not_hang() {
    let relay = start_relay().await;
    let url = relay.ws_url();
    let (b_dir, a_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (bp, ap) = (b_dir.path().to_owned(), a_dir.path().to_owned());
    let (a, took) = tokio::task::spawn_blocking(move || {
        let mut show = tty(&bp, &["show", "--relay", &url]);
        let mut link = String::new();
        BufReader::new(show.child.stdout.as_mut().unwrap())
            .read_line(&mut link)
            .unwrap();
        // B's user says the words don't match.
        show.send(b"n\n");
        let mut join = tty_on(&ap, &url, &["join", "-"]);
        // A sends the link but never answers; its terminal stays open.
        join.send(link.as_bytes());
        let start = Instant::now();
        let a = join.wait(Duration::from_secs(30));
        let took = start.elapsed();
        let _ = show.child.kill();
        let _ = show.wait(Duration::from_secs(5));
        (a, took)
    })
    .await
    .unwrap();
    assert!(took < Duration::from_secs(20), "join hung for {took:?}");
    assert!(!a.0);
    assert!(a.2.contains("declined"), "{}", a.2);
}

/// Ctrl-C on `pair show` cancels cleanly: it exits and the link stops
/// working (the relay token was closed).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_cancels_show_and_closes_the_link() {
    let relay = start_relay().await;
    let url = relay.ws_url();
    let (b_dir, a_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (bp, ap) = (b_dir.path().to_owned(), a_dir.path().to_owned());
    let (b, a) = tokio::task::spawn_blocking(move || {
        let mut show = tty(&bp, &["show", "--relay", &url]);
        let mut link = String::new();
        BufReader::new(show.child.stdout.as_mut().unwrap())
            .read_line(&mut link)
            .unwrap();
        // The handler is installed when the session starts waiting, just
        // after the link is printed.
        std::thread::sleep(Duration::from_millis(500));
        // The shared guard (#726): never 0, 1, this test's pid or group.
        let target = batonly_core::signal_guard::kill_target(show.child.id(), false)
            .expect("the child's pid is one this test may signal");
        let status = Command::new("kill")
            .args(["-INT", "--", &target])
            .status()
            .unwrap();
        assert!(status.success());
        let b = show.wait(Duration::from_secs(20));
        let mut join = tty_on(&ap, &url, &["join", "-"]);
        join.send(link.as_bytes());
        let a = join.wait(Duration::from_secs(20));
        (b, a)
    })
    .await
    .unwrap();
    assert!(!b.0);
    assert!(b.2.contains("pairing cancelled"), "{}", b.2);
    assert!(!a.0);
    assert!(a.2.contains("expired or was used up"), "{}", a.2);
}

/// AC-07, end to end: a link naming a relay other than the usual one asks
/// first, and a "y" typed before the question is on screen answers nothing
/// (it is discarded, so the question stays open until an answer typed after
/// it). Nothing is paired on a "n".
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn join_over_an_unusual_relay_is_not_answered_by_a_typed_ahead_y() {
    let relay = start_relay().await;
    let url = relay.ws_url();
    let (b_dir, a_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (bp, ap) = (b_dir.path().to_owned(), a_dir.path().to_owned());
    let a = tokio::task::spawn_blocking(move || {
        let mut show = tty(&bp, &["show", "--relay", &url]);
        let mut link = String::new();
        BufReader::new(show.child.stdout.as_mut().unwrap())
            .read_line(&mut link)
            .unwrap();
        // No `BATONLY_RELAY`: the usual relay is the built-in one, not this.
        let mut c = Command::new(env!("CARGO_BIN_EXE_batonly"));
        c.env("BATONLY_KEY_STORE", "file")
            .env_remove("BATONLY_RELAY")
            .arg("pair")
            .arg("--data-dir")
            .arg(&ap)
            .args(["join", link.trim()]);
        // The "y" is in the terminal's input before the command starts.
        let mut join = tty::spawn_typed(c, b"y\n");
        assert!(
            join.wait_for("Connect to it? [y/N]", Duration::from_secs(30)),
            "{}",
            join.screen()
        );
        // The typed-ahead "y" was discarded: had it answered, the join
        // would be past the question and this "n" would cancel nothing.
        join.send(b"n\n");
        let a = join.wait(Duration::from_secs(30));
        let _ = show.child.kill();
        let _ = show.child.wait();
        a
    })
    .await
    .unwrap();
    assert!(!a.0, "{}", a.2);
    assert!(a.2.contains("127.0.0.1"), "{}", a.2);
    assert!(a.2.contains("not paired; nothing changed"), "{}", a.2);
    assert_eq!(list(a_dir.path()).as_array().unwrap().len(), 0);
}

/// `pair show --grant` on B with a connector set up: after pairing, the
/// grant shown is queued for the connector (not running here), with its
/// wall-clock cap; the pairing itself succeeds.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn show_with_grant_queues_the_grant_shown() {
    let relay = start_relay().await;
    let url = relay.ws_url();
    let (b_dir, a_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let init = Command::new(env!("CARGO_BIN_EXE_batonly"))
        .env("BATONLY_KEY_STORE", "file")
        .args(["connector", "--data-dir"])
        .arg(b_dir.path())
        .args(["init", "--runtime", "fake", "--agent", "research"])
        .output()
        .unwrap();
    assert!(init.status.success());
    let (bp, ap) = (b_dir.path().to_owned(), a_dir.path().to_owned());
    let b = tokio::task::spawn_blocking(move || {
        let mut show = tty(
            &bp,
            &["show", "--relay", &url, "--grant", "--wall-clock", "600"],
        );
        let mut link = String::new();
        BufReader::new(show.child.stdout.as_mut().unwrap())
            .read_line(&mut link)
            .unwrap();
        show.send(b"y\n");
        let mut join = tty_on(&ap, &url, &["join", "-", "--name", "A's laptop"]);
        join.send(link.as_bytes());
        join.send(b"y\n");
        let a = join.wait(Duration::from_secs(60));
        assert!(a.0, "join failed: {}\n{}", a.1, a.2);
        show.wait(Duration::from_secs(60))
    })
    .await
    .unwrap();
    assert!(b.0, "show failed: {}\n{}", b.1, b.2);
    assert!(b.2.contains("Grant for A's laptop"), "{}", b.2);
    assert!(b.2.contains("agent research: modes [1]"), "{}", b.2);
    assert!(
        b.2.contains(
            "caps per task (grant default): 600 s wall clock, no spend cap, no model-request cap"
        ),
        "{}",
        b.2
    );
    assert!(b.2.contains("at most 2 task(s) at once"), "{}", b.2);
    // #391: the template's skill is offered `ask`, and B is told what
    // skills and `ask` do and do not protect.
    assert!(b.2.contains("skills general=ask"), "{}", b.2);
    assert!(b.2.contains("skills are labels"), "{}", b.2);
    assert!(b.2.contains("checks only the task's start"), "{}", b.2);
    assert!(b.2.contains("it will do this when it starts"), "{}", b.2);

    // The queued command is the grant shown, pinned: nothing is left for
    // the connector to fill in from its config later.
    let wire = batonly_connector::daemon::wire::WireStore::open(
        &b_dir.path().join("connector").join("wire.sqlite"),
    )
    .unwrap();
    let cmds = wire.pending_commands().unwrap();
    assert_eq!(cmds.len(), 1);
    let spec = &cmds[0].body["spec"];
    assert_eq!(cmds[0].body["op"], "grant.issue");
    assert_eq!(spec["pinned"], true);
    assert_eq!(spec["agents"], serde_json::json!(["research"]));
    assert_eq!(spec["modes"], serde_json::json!([1]));
    assert_eq!(spec["wall_clock_s"], 600);
    // #444: a new grant: unlisted skills `ask`, plain chat `auto`, written
    // out per agent as shown.
    assert_eq!(spec["default_skill_policy"], "ask");
    assert_eq!(spec["agent_plain_chat"]["research"], "auto", "{spec}");
    assert!(b.2.contains("plain chat auto"), "{}", b.2);
    // Every skill is named explicitly, with the policy that was shown.
    let skills = spec["skills"].as_object().unwrap();
    assert!(!skills.is_empty(), "{spec}");
    for (id, p) in skills {
        let shown = format!("{id}={}", p.as_str().unwrap());
        assert!(b.2.contains(&shown), "{shown} not shown: {}", b.2);
    }
}

/// Without `--grant`, B is asked at the terminal; saying no grants
/// nothing.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn show_grants_nothing_when_b_says_no() {
    let relay = start_relay().await;
    let url = relay.ws_url();
    let (b_dir, a_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let init = Command::new(env!("CARGO_BIN_EXE_batonly"))
        .env("BATONLY_KEY_STORE", "file")
        .args(["connector", "--data-dir"])
        .arg(b_dir.path())
        .args(["init", "--runtime", "fake"])
        .output()
        .unwrap();
    assert!(init.status.success());
    let (bp, ap) = (b_dir.path().to_owned(), a_dir.path().to_owned());
    let b = tokio::task::spawn_blocking(move || {
        let mut show = tty(&bp, &["show", "--relay", &url]);
        let mut link = String::new();
        BufReader::new(show.child.stdout.as_mut().unwrap())
            .read_line(&mut link)
            .unwrap();
        show.send(b"y\nn\n");
        let mut join = tty_on(&ap, &url, &["join", "-"]);
        join.send(link.as_bytes());
        join.send(b"y\n");
        let a = join.wait(Duration::from_secs(60));
        assert!(a.0, "join failed: {}\n{}", a.1, a.2);
        show.wait(Duration::from_secs(60))
    })
    .await
    .unwrap();
    assert!(b.0, "show failed: {}\n{}", b.1, b.2);
    assert!(b.2.contains("Grant for"), "asked: {}", b.2);
    assert!(
        format!("{}{}", b.1, b.2).contains("Not granted"),
        "{}\n{}",
        b.1,
        b.2
    );
    assert!(!b.2.contains("it will do this when it starts"), "{}", b.2);
}

#[test]
fn show_refuses_a_grant_it_could_not_make_before_pairing() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_batonly"))
            .env("BATONLY_KEY_STORE", "file")
            .args(["pair", "--data-dir"])
            .arg(dir.path())
            .args(["show", "--relay", "ws://127.0.0.1:9/v1/ws"])
            .args(args)
            .output()
            .unwrap()
    };
    let o = run(&["--grant"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("connector init"));
    let init = Command::new(env!("CARGO_BIN_EXE_batonly"))
        .env("BATONLY_KEY_STORE", "file")
        .args(["connector", "--data-dir"])
        .arg(dir.path())
        .args(["init", "--runtime", "fake"])
        .output()
        .unwrap();
    assert!(init.status.success());
    let o = run(&["--grant", "--wall-clock", "0"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("wall-clock cap"));
    let o = run(&["--grant", "--agent", "nope"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("no configured agent"));
    let o = run(&["--grant", "--no-grant"]);
    assert_eq!(o.status.code(), Some(2));
}

/// Give the device in `holder` a live grant on B's agents in B's stores, as
/// B's connector would have issued it.
fn seed_grant(b: &Path, holder: &Path) {
    use batonly_core::types::Timestamp;
    let (h_id, _) = batonly_relay_client::device_dir::DataDir::new(holder)
        .identity(Timestamp::now())
        .unwrap();
    seed_grant_spec(
        b,
        &h_id.device.device_id(),
        &batonly_connector::daemon::GrantSpec::default(),
    );
}

/// Give device `h` the grant `spec` makes under B's connector.toml, in B's
/// stores, as B's connector would have issued it.
fn seed_grant_spec(
    b: &Path,
    h: &batonly_core::types::DeviceId,
    spec: &batonly_connector::daemon::GrantSpec,
) -> batonly_core::grant::Grant {
    use batonly_connector::daemon::config::GrantDraft;
    use batonly_connector::daemon::{ConnectorConfig, config_path, connector_dir};
    use batonly_core::types::{Mode, Timestamp};
    use batonly_relay_client::device_dir::DataDir;
    let cfg = ConnectorConfig::load(&config_path(b)).unwrap();
    let now = Timestamp::now();
    let (b_id, _) = DataDir::new(b).identity(now).unwrap();
    let g = spec
        .to_grant(&GrantDraft {
            agents: &cfg.agents,
            offered_modes: &[Mode::BHosts],
            provider: b_id.device.device_id(),
            requester: h.clone(),
            grant_id: batonly_connector::ids::new_id().parse().unwrap(),
            revision: 1,
            now,
            starter_key_bound: false,
        })
        .unwrap()
        .sign(b_id.device.signing_key())
        .unwrap();
    let cdir = connector_dir(b);
    batonly_connector::store::TaskStore::open(&cdir.join("tasks.sqlite"))
        .unwrap()
        .put_grant(&g)
        .unwrap();
    batonly_connector::daemon::wire::WireStore::open(&cdir.join("wire.sqlite"))
        .unwrap()
        .set_meta(&format!("grant/{h}"), g.grant_id.as_str())
        .unwrap();
    g
}

#[cfg(unix)]
/// `pair show` on B with `args`, joined from `a`: B's exit code, stdout
/// and stderr.
async fn show_joined(
    url: String,
    b: &Path,
    a: &Path,
    args: &[&str],
) -> (Option<i32>, String, String) {
    let (bp, ap) = (b.to_owned(), a.to_owned());
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    tokio::task::spawn_blocking(move || {
        let mut all = vec!["show".to_owned(), "--relay".to_owned(), url.clone()];
        all.extend(args);
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        let mut show = tty(&bp, &all);
        let mut link = String::new();
        BufReader::new(show.child.stdout.as_mut().unwrap())
            .read_line(&mut link)
            .unwrap();
        show.send(b"y\n");
        let mut join = tty_on(&ap, &url, &["join", "-", "--name", "C's laptop"]);
        join.send(link.as_bytes());
        join.send(b"y\n");
        let j = join.wait(Duration::from_secs(60));
        assert!(j.0, "join failed: {}\n{}", j.1, j.2);
        let start = Instant::now();
        while show.child.try_wait().unwrap().is_none() && start.elapsed() < Duration::from_secs(60)
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = show.child.kill();
        let code = show.child.wait().unwrap().code();
        let (_, out, screen) = show.wait(Duration::from_secs(5));
        (code, out, screen)
    })
    .await
    .unwrap()
}

/// One requester per shared agent (#283): with another device holding a
/// live grant, `pair show` pairs but offers no grant. Asked for one with
/// `--grant`, it fails (exit 1); by default (no terminal to ask) the
/// pairing succeeds (exit 0) and says why. Nothing is queued either way.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn show_offers_no_grant_to_a_second_requester() {
    let relay = start_relay().await;
    let url = relay.ws_url();
    let (b_dir, holder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let init = Command::new(env!("CARGO_BIN_EXE_batonly"))
        .env("BATONLY_KEY_STORE", "file")
        .args(["connector", "--data-dir"])
        .arg(b_dir.path())
        .args(["init", "--runtime", "fake", "--agent", "research"])
        .output()
        .unwrap();
    assert!(init.status.success());
    seed_grant(b_dir.path(), holder.path());
    let queued = || {
        batonly_connector::daemon::wire::WireStore::open(
            &b_dir.path().join("connector").join("wire.sqlite"),
        )
        .unwrap()
        .pending_commands()
        .unwrap()
        .len()
    };

    let c1 = tempfile::tempdir().unwrap();
    let (code, out, err) = show_joined(
        url.clone(),
        b_dir.path(),
        c1.path(),
        &["--grant", "--wall-clock", "600"],
    )
    .await;
    assert_eq!(code, Some(1), "{out}\n{err}");
    assert!(out.contains("Paired with C's laptop"), "{out}");
    assert!(
        err.contains("one shared agent serves one requester"),
        "{err}"
    );
    assert!(
        err.contains("[sharing] multiple_requesters = true"),
        "{err}"
    );
    assert!(
        err.contains("the running connector's config decides"),
        "{err}"
    );
    assert_eq!(err.matches("ot granted").count(), 1, "said once: {err}");
    assert_eq!(queued(), 0);

    let c2 = tempfile::tempdir().unwrap();
    let (code, out, err) = show_joined(url, b_dir.path(), c2.path(), &[]).await;
    assert_eq!(code, Some(0), "{out}\n{err}");
    assert!(out.contains("Paired with C's laptop"), "{out}");
    assert!(
        err.contains("one shared agent serves one requester"),
        "{err}"
    );
    assert_eq!(queued(), 0);
}

/// A pin `seed` names, with encryption key `enc_pk`.
fn stored_peer(
    seed: u8,
    name: &str,
    enc_pk: &[u8; 32],
) -> batonly_relay_client::device_dir::StoredPeer {
    use batonly_core::crypto::{DeviceKey, EncKeyStatement};
    use batonly_core::pairing::{PeerRecord, Role, SafetyCode};
    use batonly_core::types::Timestamp;
    let key = DeviceKey::from_seed(&[seed; 32]);
    let at = Timestamp::from_unix_seconds(1_800_000_000 + i64::from(seed));
    batonly_relay_client::device_dir::StoredPeer {
        record: PeerRecord {
            device_id: key.device_id(),
            name: Some(name.to_owned()),
            enc_key: EncKeyStatement::sign(&key, enc_pk, at),
            relay: "wss://relay.example/v1/ws".into(),
            versions: vec![1],
            features: Vec::new(),
            paired_at: at,
            safety_code: SafetyCode::from_hash(&[0; 64]),
            safety_code_verified: true,
            safety_code_version: 2,
            safety_code_verified_at: None,
            role: Role::Inviter,
            own_device: false,
            joined_by_link: false,
        },
        last_seq_sent: 0,
        last_seq_received: 0,
        seen: Vec::new(),
        peer_paired_at_ms: None,
    }
}

/// A pair an invite link let in carries no compared words in
/// `pair list --json`: the placeholder code and unmatched date are left out.
#[test]
fn pair_list_json_leaves_out_a_link_joined_pairs_placeholder_words() {
    use batonly_core::crypto::EncryptionSecret;
    let d = tempfile::tempdir().unwrap();
    let dd = batonly_relay_client::device_dir::DataDir::new(d.path());
    let mut peer = stored_peer(
        8,
        "Link friend",
        &EncryptionSecret::from_bytes([6; 32]).public_key(),
    );
    peer.record.joined_by_link = true;
    peer.record.safety_code_verified = false;
    peer.record.safety_code_verified_at = None;
    dd.save_peer(&peer).unwrap();
    let v = list(d.path());
    let row = &v[0];
    assert_eq!(row["joined_by_link"], true, "{row}");
    assert_eq!(row["safety_code_verified"], false, "{row}");
    assert!(row.get("safety_code").is_none(), "{row}");
    assert!(row.get("safety_code_verified_at").is_none(), "{row}");
    assert!(!v.to_string().contains("abandon"), "{v}");
}

/// A pin whose encryption key can't be used (as an earlier build may have
/// stored it) is listed with `key_invalid: true` and a NEEDS PAIRING AGAIN
/// notice, worded for B's computer (one with a connector set up) or A's; a
/// usable one is not flagged.
#[test]
fn pair_list_flags_a_pin_whose_key_cant_be_used() {
    use batonly_core::crypto::EncryptionSecret;
    let d = tempfile::tempdir().unwrap();
    let dd = batonly_relay_client::device_dir::DataDir::new(d.path());
    let good = stored_peer(
        1,
        "Fine",
        &EncryptionSecret::from_bytes([5; 32]).public_key(),
    );
    let bad = stored_peer(2, "Ann", &[0u8; 32]);
    dd.save_peer(&good).unwrap();
    dd.save_peer(&bad).unwrap();

    let v = list(d.path());
    let rows = v.as_array().unwrap();
    assert_eq!(rows.len(), 2, "{v}");
    for r in rows {
        let flagged = r["device_id"] == bad.record.device_id.as_str();
        assert_eq!(r["key_invalid"], flagged, "{r}");
    }

    let text = |dir: &Path| {
        let out = batonly(dir, &["list"]).output().unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    // A's computer.
    let out = text(d.path());
    assert_eq!(out.matches("NEEDS PAIRING AGAIN").count(), 1, "{out}");
    assert!(
        out.contains(&format!("batonly pair remove {}", bad.record.device_id)),
        "{out}"
    );
    // B's computer.
    let cfg = d.path().join("connector").join("connector.toml");
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    std::fs::write(&cfg, "").unwrap();
    let out = text(d.path());
    assert_eq!(out.matches("NEEDS PAIRING AGAIN").count(), 1, "{out}");
    assert!(out.contains("no task from it is accepted"), "{out}");
    assert!(out.contains("unpair this computer"), "{out}");
    assert!(
        out.contains(&format!("batonly grant revoke {}", bad.record.device_id)),
        "{out}"
    );
    assert!(
        out.contains(&format!("batonly pair remove {}", bad.record.device_id)),
        "{out}"
    );
}

/// #430 review: pairing again with a device that has a live grant offers
/// no grant built from defaults over it (it would reset its skills, caps
/// and expiry, shown to B as a fresh grant). The offer is refused and B is
/// pointed at `grant issue`, which shows the changes; the grant stays as
/// it was, and nothing is queued.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn pairing_again_keeps_a_live_grant() {
    use batonly_connector::daemon::{GrantSpec, list_grants};
    use batonly_core::grant::SkillPolicy;
    use batonly_core::types::Timestamp;
    let relay = start_relay().await;
    let url = relay.ws_url();
    let (b_dir, a_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let init = Command::new(env!("CARGO_BIN_EXE_batonly"))
        .env("BATONLY_KEY_STORE", "file")
        .args(["connector", "--data-dir"])
        .arg(b_dir.path())
        .args(["init", "--runtime", "fake", "--agent", "research"])
        .output()
        .unwrap();
    assert!(init.status.success());
    // A narrowed grant: its one skill refused, a short wall clock, 7 days.
    let (a_id, _) = batonly_relay_client::device_dir::DataDir::new(a_dir.path())
        .identity(Timestamp::now())
        .unwrap();
    let narrow = GrantSpec {
        skills: [("general".to_owned(), SkillPolicy::Never)].into(),
        wall_clock_s: Some(120),
        expires_in_days: Some(7),
        ..GrantSpec::default()
    };
    let before = seed_grant_spec(b_dir.path(), &a_id.device.device_id(), &narrow);
    let queued = || {
        batonly_connector::daemon::wire::WireStore::open(
            &b_dir.path().join("connector").join("wire.sqlite"),
        )
        .unwrap()
        .pending_commands()
        .unwrap()
        .len()
    };

    let (code, out, err) = show_joined(
        url,
        b_dir.path(),
        a_dir.path(),
        &["--grant", "--wall-clock", "600"],
    )
    .await;
    assert_eq!(code, Some(1), "{out}\n{err}");
    assert!(out.contains("Paired with"), "{out}");
    assert!(
        err.contains("this device already has a grant (revision 1)"),
        "{err}"
    );
    assert!(err.contains("kept as it is"), "{err}");
    assert!(
        err.contains("The other device may no longer hold it"),
        "{err}"
    );
    assert!(
        format!("{out}{err}").contains("To send it again unchanged, run `batonly grant issue "),
        "{out}\n{err}"
    );
    assert!(!err.contains("Grant for"), "no fresh grant shown: {err}");
    assert_eq!(queued(), 0);
    let after = list_grants(b_dir.path()).unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].1, before);
}

/// `batonly grant --data-dir <dir> <args>`, standard input not a terminal.
fn grant_cmd(dir: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_batonly"))
        .env("BATONLY_KEY_STORE", "file")
        .arg("grant")
        .arg("--data-dir")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The `grant.issue` commands waiting in B's queue (no connector runs).
fn queued_specs(b: &Path) -> Vec<Value> {
    batonly_connector::daemon::wire::WireStore::open(&b.join("connector").join("wire.sqlite"))
        .unwrap()
        .pending_commands()
        .unwrap()
        .into_iter()
        .map(|c| c.body["spec"].clone())
        .collect()
}

/// B's data dir with the connector set up (fake runtime, agent `research`
/// with skills `general` and `gone`) and Ann paired: B's dir and Ann's ID.
fn b_with_ann() -> (tempfile::TempDir, batonly_core::types::DeviceId) {
    use batonly_core::crypto::EncryptionSecret;
    let b = tempfile::tempdir().unwrap();
    let init = Command::new(env!("CARGO_BIN_EXE_batonly"))
        .env("BATONLY_KEY_STORE", "file")
        .args(["connector", "--data-dir"])
        .arg(b.path())
        .args(["init", "--runtime", "fake", "--agent", "research"])
        .output()
        .unwrap();
    assert!(init.status.success());
    let cfg = b.path().join("connector").join("connector.toml");
    let text = std::fs::read_to_string(&cfg).unwrap();
    let two = text.replace(
        "skills = [{ id = \"general\"",
        "skills = [{ id = \"gone\" }, { id = \"general\"",
    );
    assert_ne!(two, text, "{text}");
    std::fs::write(&cfg, two).unwrap();
    let ann = stored_peer(
        9,
        "Ann",
        &EncryptionSecret::from_bytes([5; 32]).public_key(),
    );
    batonly_relay_client::device_dir::DataDir::new(b.path())
        .save_peer(&ann)
        .unwrap();
    (b, ann.record.device_id)
}

/// #279 R2-1 (PR 1): on B's computer `pair verify --respond` refuses from
/// "sent" of the computer's own device key change on, before asking the
/// connector anything; before that, and without a key change, it is not
/// refused (it goes on to its terminal check).
#[test]
fn respond_refuses_while_a_key_change_is_sent_and_only_then() {
    use batonly_core::crypto::DeviceIdentity;
    use batonly_core::types::Timestamp;
    let (b, ann) = b_with_ann();
    let respond = |b: &Path| {
        let out = batonly(b, &["verify", "--respond", &ann.to_string()])
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let ks = batonly_relay_client::device_dir::DataDir::new(b.path())
        .key_store()
        .unwrap();
    let now = Timestamp::now();
    let _ = DeviceIdentity::load_or_create(&ks, now).unwrap();
    // No key change: not refused for it.
    let (_, err) = respond(b.path());
    assert!(!err.contains("changing its device key"), "{err}");
    // Begun, not sent: the same.
    let later = now.plus_seconds(5);
    let p = DeviceIdentity::begin_rotation(&ks, later, later).unwrap();
    let (_, err) = respond(b.path());
    assert!(!err.contains("changing its device key"), "{err}");
    // Sent: refused, and it says why.
    DeviceIdentity::mark_rotation_sent(&ks, &p.new_id()).unwrap();
    let (code, err) = respond(b.path());
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("changing its device key"), "{err}");
    // `pair verify` (not --respond) is not part of this PR's refusal.
    let out = batonly(b.path(), &["verify", &ann.to_string()])
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&out.stderr).contains("changing its device key"));
}

/// #430 review: `grant issue` for a device whose current grant can't be
/// read says nothing carries over and asks: without a terminal and without
/// `--yes`, nothing is queued; with `--yes`, a new grant is.
#[test]
fn grant_issue_over_an_unreadable_grant_says_so_and_asks() {
    let (b, ann) = b_with_ann();
    let g = seed_grant_spec(
        b.path(),
        &ann,
        &batonly_connector::daemon::GrantSpec::default(),
    );
    let n = rusqlite::Connection::open(b.path().join("connector").join("tasks.sqlite"))
        .unwrap()
        .execute(
            "UPDATE grants SET doc = '{' WHERE grant_id = ?1",
            [g.grant_id.as_str()],
        )
        .unwrap();
    assert_eq!(n, 1);

    let (code, out, err) = grant_cmd(b.path(), &["issue", "Ann", "--expires-days", "30"]);
    assert_eq!(code, Some(2), "{out}\n{err}");
    assert!(err.contains("can't be read"), "{err}");
    assert!(err.contains(g.grant_id.as_str()), "{err}");
    assert!(err.contains("nothing of it carries over"), "{err}");
    assert!(err.contains("Ann (device "), "{err}");
    assert!(err.contains("pass --yes"), "{err}");
    assert!(queued_specs(b.path()).is_empty());

    let (code, out, err) = grant_cmd(b.path(), &["issue", "Ann", "--expires-days", "30", "--yes"]);
    // Queued for a connector that is not running.
    assert_eq!(code, Some(1), "{out}\n{err}");
    assert!(err.contains("nothing of it carries over"), "{err}");
    let specs = queued_specs(b.path());
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0]["expect_new"], true, "{}", specs[0]);
    assert!(specs[0].get("base_grant_id").is_none(), "{}", specs[0]);
}

/// #392: a re-issue run with `--yes` that would widen a skill B did not
/// name (one removed from connector.toml, falling to a wider "other
/// skills") is refused and queues nothing; with `--default-policy` it is
/// queued, and the expiry queued is the one shown (a moment, not days),
/// with each agent's skills as shown.
#[test]
fn grant_issue_yes_refuses_an_unnamed_widening_and_queues_the_expiry_shown() {
    use batonly_core::grant::SkillPolicy;
    let (b, ann) = b_with_ann();
    let g = seed_grant_spec(
        b.path(),
        &ann,
        &batonly_connector::daemon::GrantSpec {
            skills: [
                ("gone".to_owned(), SkillPolicy::Never),
                ("general".to_owned(), SkillPolicy::Ask),
            ]
            .into(),
            default_skill_policy: SkillPolicy::Ask,
            ..batonly_connector::daemon::GrantSpec::default()
        },
    );
    // `gone` leaves connector.toml: a task naming it would fall to other
    // skills, `ask`, wider than its `never`.
    let cfg = b.path().join("connector").join("connector.toml");
    let text = std::fs::read_to_string(&cfg).unwrap();
    std::fs::write(&cfg, text.replace("{ id = \"gone\" }, ", "")).unwrap();

    let (code, out, err) = grant_cmd(b.path(), &["issue", "Ann", "--expires-days", "30", "--yes"]);
    assert_eq!(code, Some(2), "{out}\n{err}");
    assert!(
        err.contains("skill gone (agent research) widens (it is no longer in connector.toml"),
        "{err}"
    );
    assert!(err.contains("not issued: it would widen a skill"), "{err}");
    assert!(queued_specs(b.path()).is_empty());

    let (code, out, err) = grant_cmd(
        b.path(),
        &[
            "issue",
            "Ann",
            "--expires-days",
            "30",
            "--default-policy",
            "never",
            "--yes",
        ],
    );
    assert_eq!(code, Some(1), "queued: {out}\n{err}");
    // #444: a grant from before #444 has its plain chat pinned at what it
    // is now (`ask`, its default); `--default-policy` no longer moves it.
    assert!(
        err.contains("agent research: plain chat stays ask; use --plain-chat"),
        "{err}"
    );
    assert!(
        err.contains("plain chat (agent research): ask (as other skills) → ask"),
        "{err}"
    );
    let specs = queued_specs(b.path());
    assert_eq!(specs.len(), 1);
    let spec = &specs[0];
    assert_eq!(spec["agent_plain_chat"]["research"], "ask", "{spec}");
    assert_eq!(spec["default_skill_policy"], "never", "{spec}");
    assert_eq!(spec["base_grant_id"], g.grant_id.as_str(), "{spec}");
    assert_eq!(spec["base_revision"], 1, "{spec}");
    assert!(spec["expires_in_days"].is_null(), "{spec}");
    let until = spec["expires_at"].as_str().unwrap();
    assert!(
        err.contains(&format!("→ {until}")),
        "the expiry queued is the one shown: {until}\n{err}"
    );
    assert_eq!(
        spec["agent_skills"]["research"],
        serde_json::json!({"general": "ask"}),
        "{spec}"
    );
}

/// #430 review: B is told after pairing again that `grant issue` with no
/// options sends the live grant again unchanged. It does: the diff is
/// empty, and a new revision of the same grant is queued with the same
/// skills and expiry (A receives it; `daemon_e2e`
/// `an_unchanged_re_issue_reaches_an_a_that_dropped_its_copy`).
#[test]
fn grant_issue_with_no_options_queues_the_same_grant_again() {
    let (b, ann) = b_with_ann();
    let g = seed_grant_spec(
        b.path(),
        &ann,
        &batonly_connector::daemon::GrantSpec {
            plain_chat: Some(batonly_core::grant::SkillPolicy::Ask),
            ..batonly_connector::daemon::GrantSpec::default()
        },
    );
    let (code, out, err) = grant_cmd(b.path(), &["issue", "Ann", "--yes"]);
    assert_eq!(code, Some(1), "queued: {out}\n{err}");
    assert!(
        err.contains("none (issuing it again sends the same grant as a new revision)"),
        "{err}"
    );
    let specs = queued_specs(b.path());
    assert_eq!(specs.len(), 1);
    let spec = &specs[0];
    assert_eq!(spec["base_grant_id"], g.grant_id.as_str(), "{spec}");
    assert_eq!(spec["base_revision"], 1, "{spec}");
    assert_eq!(spec["pinned"], true, "{spec}");
    assert_eq!(
        spec["expires_at"],
        serde_json::to_value(g.expires_at).unwrap(),
        "{spec}"
    );
    assert_eq!(
        spec["agent_skills"]["research"],
        serde_json::to_value(&g.agents[0].skills).unwrap(),
        "{spec}"
    );
}

/// A data directory with one verified pair (`Mine`), as pairing leaves
/// it: its device ID.
fn dir_with_a_pair(verified: bool) -> (tempfile::TempDir, String) {
    use batonly_core::crypto::EncryptionSecret;
    let d = tempfile::tempdir().unwrap();
    let mut peer = stored_peer(
        3,
        "Mine",
        &EncryptionSecret::from_bytes([5; 32]).public_key(),
    );
    peer.record.safety_code_verified = verified;
    batonly_relay_client::device_dir::DataDir::new(d.path())
        .save_peer(&peer)
        .unwrap();
    let id = peer.record.device_id.as_str().to_owned();
    (d, id)
}

/// `pair own` sets the mark only for a person at a terminal: a pipe that
/// answers marks nothing, and no option or environment variable skips the
/// confirmation. Withdrawing needs no terminal. The device is named by
/// its device ID, never by its name. `pair list --json` always says
/// `own_device`.
#[test]
fn pair_own_marks_nothing_without_a_terminal_and_clears_without_one() {
    let (d, id) = dir_with_a_pair(true);
    assert_eq!(list(d.path())[0]["own_device"], false);
    let attempts: [&[&str]; 5] = [
        &["own", &id],
        &["own", &id, "--yes"],
        &["own", &id, "-y"],
        &["own", &id, "--force"],
        &["own", "--no-confirm", &id],
    ];
    for args in attempts {
        let mut cmd = batonly(d.path(), args);
        for var in [
            "BATONLY_YES",
            "BATONLY_ASSUME_YES",
            "BATONLY_OWN_DEVICE",
            "BATONLY_NONINTERACTIVE",
            "CI",
        ] {
            cmd.env(var, "1");
        }
        let mut child = cmd.spawn().unwrap();
        let _ = child.stdin.as_mut().unwrap().write_all(b"y\nyes\n1234\n");
        let (ok, out, err) = wait(child, Duration::from_secs(30));
        assert!(!ok, "{args:?}: {out}");
        if args.len() == 2 {
            assert!(
                err.contains("marking a device as your own needs a person at a terminal"),
                "{err}"
            );
        }
        assert_eq!(list(d.path())[0]["own_device"], false, "{args:?}");
    }
    // Withdrawing: no terminal needed, and nothing to do here. By the
    // start of the device ID too.
    for named in [id.as_str(), &id[..8]] {
        let child = batonly(d.path(), &["own", named, "--clear"])
            .spawn()
            .unwrap();
        let (ok, out, err) = wait(child, Duration::from_secs(30));
        assert!(ok, "{out}\n{err}");
        assert!(out.contains("was not marked"), "{out}");
    }
    // Never by its name (the other device's own text), nor by too short
    // a start of its ID, nor a device that is not paired.
    for named in ["Mine", &id[..3], "nobody"] {
        for clear in [false, true] {
            let mut args = vec!["own", named];
            if clear {
                args.push("--clear");
            }
            let child = batonly(d.path(), &args).spawn().unwrap();
            let (ok, _, err) = wait(child, Duration::from_secs(30));
            assert!(!ok, "{args:?}");
            assert!(err.contains("no paired device has the device ID"), "{err}");
            assert!(err.contains("not by its name"), "{err}");
        }
    }
}

/// What `batonly pair <args>` prints, which must succeed.
fn pair_out(dir: &Path, args: &[&str]) -> String {
    let out = batonly(dir, args).output().unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// What `batonly --json pair <args>` prints, which must succeed.
fn pair_json(dir: &Path, args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_batonly"))
        .env("BATONLY_KEY_STORE", "file")
        .args(["--json", "pair", "--data-dir"])
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

/// `pair own-history` lists every own-device event A's store holds, oldest
/// first: each pair's events in their stored order (a clock that stepped
/// back reorders nothing), pairs interleaved by time, an entry from the
/// list of pairs that are gone said so, a stamp that is not used for the
/// order said so; only the device
/// IDs starting with what is given; JSON as stored. Without A's store
/// there is no history.
#[test]
fn pair_own_history_lists_the_events_in_order() {
    let (d, id) = dir_with_a_pair(true);
    let run = |args: &[&str]| pair_out(d.path(), args);
    let json = |args: &[&str]| pair_json(d.path(), args);
    // No store yet.
    assert_eq!(run(&["own-history"]).trim(), "No own-device history.");
    assert_eq!(json(&["own-history"]), serde_json::json!([]));
    assert!(
        !batonly_client::requester::store_path(d.path()).exists(),
        "reading the history makes no store"
    );

    let gone = "gone-device";
    {
        let store = batonly_client::requester::open_store(d.path()).unwrap();
        // The paired device: marked, then (the clock stepped back)
        // withdrawn, then marked again with a stamp that can't be read,
        // and withdrawn with one far ahead of the clock.
        store
            .set_meta(
                &format!("requester/own_device_history/{id}"),
                &serde_json::json!([
                    {"at": "2026-11-23T10:00:05.200Z", "change": "set", "by": "user"},
                    {"at": "2026-11-23T09:58:10Z", "change": "cleared", "by": "user"},
                    {"at": "not a time", "change": "set", "by": "user"},
                    {"at": "9999-12-31T23:59:59Z", "change": "cleared", "by": "user"},
                ])
                .to_string(),
            )
            .unwrap();
        store
            .set_meta(
                "requester/own_device_history_gone",
                &serde_json::json!([
                    {"device": gone, "at": "2026-11-23T09:59:00Z", "change": "set", "by": "user"},
                    {"device": gone, "at": "2026-11-23T10:00:06Z", "change": "cleared", "by": "unpaired"},
                ])
                .to_string(),
            )
            .unwrap();
    }

    let out = run(&["own-history"]);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines,
        [
            format!("{gone} (earlier pairing): marked by you, 2026-11-23T09:59:00Z"),
            format!("{id}: marked by you, 2026-11-23T10:00:05.200Z"),
            format!("{id}: withdrawn by you, 2026-11-23T09:58:10Z"),
            format!("{id}: marked by you, not a time (time unreadable)"),
            format!(
                "{id}: withdrawn by you, 9999-12-31T23:59:59Z (time ahead of this computer's clock; not used for ordering)"
            ),
            format!(
                "{gone} (earlier pairing): gone with the pair when it was unpaired, 2026-11-23T10:00:06Z"
            ),
        ],
        "{out}"
    );

    // Only the paired device, by the start of its ID.
    let out = run(&["own-history", &id[..8]]);
    assert_eq!(out.lines().count(), 4, "{out}");
    assert!(
        out.lines().all(|l| l.starts_with(&format!("{id}: "))),
        "{out}"
    );
    assert_eq!(
        run(&["own-history", "nobody"]).trim(),
        "No own-device history."
    );

    // JSON: the events as stored, with their device ID, in the same order.
    let v = json(&["own-history"]);
    let rows = v.as_array().unwrap();
    assert_eq!(rows.len(), 6, "{v}");
    assert_eq!(
        rows[1],
        serde_json::json!({"device": id, "at": "2026-11-23T10:00:05.200Z", "change": "set", "by": "user"})
    );
    let order: Vec<(&str, &str)> = rows
        .iter()
        .map(|r| (r["device"].as_str().unwrap(), r["at"].as_str().unwrap()))
        .collect();
    assert_eq!(
        order,
        [
            (gone, "2026-11-23T09:59:00Z"),
            (id.as_str(), "2026-11-23T10:00:05.200Z"),
            (id.as_str(), "2026-11-23T09:58:10Z"),
            (id.as_str(), "not a time"),
            (id.as_str(), "9999-12-31T23:59:59Z"),
            (gone, "2026-11-23T10:00:06Z"),
        ]
    );
    let v = json(&["own-history", gone]);
    assert_eq!(v.as_array().unwrap().len(), 2, "{v}");
}

/// A device ID paired again after the clock was put back: `pair
/// own-history` lists the earlier pairing's entries first, as an earlier
/// pairing, so its last line for the device is the last change `pair
/// list` shows.
#[test]
fn pair_own_history_of_a_device_paired_again_ends_with_its_last_change() {
    let (d, id) = dir_with_a_pair(true);
    {
        let store = batonly_client::requester::open_store(d.path()).unwrap();
        store
            .set_meta(
                "requester/own_device_history_gone",
                &serde_json::json!([
                    {"device": id, "at": "2026-11-23T10:30:00Z", "change": "set", "by": "user"},
                    {"device": id, "at": "2026-11-23T10:31:00Z", "change": "cleared", "by": "unpaired"},
                ])
                .to_string(),
            )
            .unwrap();
        store
            .set_meta(
                &format!("requester/own_device_history/{id}"),
                &serde_json::json!([
                    {"at": "2026-11-23T10:06:00Z", "change": "set", "by": "user"},
                    {"at": "2026-11-23T10:07:00Z", "change": "cleared", "by": "user"},
                ])
                .to_string(),
            )
            .unwrap();
    }
    let out = pair_out(d.path(), &["own-history"]);
    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        [
            format!("{id} (earlier pairing): marked by you, 2026-11-23T10:30:00Z"),
            format!(
                "{id} (earlier pairing): gone with the pair when it was unpaired, 2026-11-23T10:31:00Z"
            ),
            format!("{id}: marked by you, 2026-11-23T10:06:00Z"),
            format!("{id}: withdrawn by you, 2026-11-23T10:07:00Z"),
        ],
        "{out}"
    );
    let listed = pair_out(d.path(), &["list"]);
    assert!(
        listed.contains("Own-device mark, last change: withdrawn by you, 2026-11-23T10:07:00Z"),
        "{listed}"
    );
}

/// `pair list --json` on a computer with neither A's store nor B's
/// connector: no side counts a mark, so a pair's file that says
/// `own_device` is not listed as marked.
#[test]
fn pair_list_json_without_either_side_lists_no_mark() {
    use batonly_core::crypto::EncryptionSecret;
    let d = tempfile::tempdir().unwrap();
    let mut peer = stored_peer(
        4,
        "Mine",
        &EncryptionSecret::from_bytes([5; 32]).public_key(),
    );
    peer.record.own_device = true;
    batonly_relay_client::device_dir::DataDir::new(d.path())
        .save_peer(&peer)
        .unwrap();
    let v = list(d.path());
    assert_eq!(v[0]["own_device"], false, "{v}");
    assert!(!batonly_client::requester::store_path(d.path()).exists());
}

/// The four-digit code the confirmation of `pair own` shows.
#[cfg(unix)]
fn shown_code(screen: &str) -> String {
    let at = screen.find("Type ").expect("the code is shown") + "Type ".len();
    let code: String = screen[at..].chars().take(4).collect();
    assert!(
        code.len() == 4 && code.bytes().all(|b| b.is_ascii_digit()),
        "{code:?}"
    );
    code
}

/// At a terminal, `pair own` says what the mark allows (the five facts of
/// mode3.md § 14.3), names the device as its record does, and marks only
/// when the code it has just shown is typed back: a "y", an Enter or
/// anything typed ahead marks nothing. The mark is listed with when it
/// was set, and `--clear` withdraws it.
#[cfg(unix)]
#[test]
fn pair_own_asks_a_person_for_the_code_it_shows() {
    let (d, id) = dir_with_a_pair(true);
    let question = "to confirm, anything else to cancel:";

    // Typed ahead of the question, or in answer to it: nothing but the
    // code confirms.
    for answer in [&b"y\n"[..], b"yes\n", b"\n", b"0000\n"] {
        let mut own = tty(d.path(), &["own", &id]);
        own.send(answer);
        let (ok, _, screen) = own.wait(Duration::from_secs(30));
        assert!(!ok && screen.contains("Not marked"), "{screen}");
        assert_eq!(list(d.path())[0]["own_device"], false);
    }

    let mut own = tty(d.path(), &["own", &id]);
    assert!(
        own.wait_for(question, Duration::from_secs(30)),
        "{}",
        own.screen()
    );
    let screen = own.screen();
    for said in [
        "\"Mine\"",
        id.as_str(),
        "Safety words:",
        "last compared",
        "Only mark a device that is yours",
        "Never mark a device that belongs to someone else",
        "Mode 3 between the two devices, once both have marked each other",
        "sandbox on this computer",
        "skill files approved for that agent are copied there",
        "leaves out protections",
        "each asks for its own confirmation",
        "The other device having marked this one changes nothing here",
        "withdraw it at any time",
        "lost, stolen, sold or given away",
        "--clear",
    ] {
        assert!(screen.contains(said), "missing {said:?} in:\n{screen}");
    }
    assert!(!screen.contains("[y/N]"), "{screen}");
    // Still unmarked while the question is open.
    assert_eq!(
        list(d.path())[0]["own_device"],
        false,
        "the question is open"
    );
    own.send(format!("{}\n", shown_code(&screen)).as_bytes());
    let (ok, out, screen) = own.wait(Duration::from_secs(30));
    assert!(ok, "{out}\n{screen}");
    assert!(out.contains("Marked \"Mine\" as your own device"), "{out}");
    let row = &list(d.path())[0];
    assert_eq!(row["own_device"], true);
    let since = row["own_device_since"].as_str().expect("marked since");
    let text = batonly(d.path(), &["list"]).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout).into_owned();
    assert!(
        text.contains(&format!("Marked as your own device since {since}.")),
        "{text}"
    );
    assert!(
        text.contains(&format!("batonly pair own {id} --clear")),
        "{text}"
    );

    // Already marked: no question.
    let again = tty(d.path(), &["own", &id]);
    let (ok, out, screen) = again.wait(Duration::from_secs(30));
    assert!(ok && out.contains("already marked"), "{out}\n{screen}");
    assert!(!screen.contains(question), "{screen}");

    // Withdrawn without a terminal; the list no longer says since when.
    let child = batonly(d.path(), &["own", &id, "--clear"]).spawn().unwrap();
    let (ok, out, err) = wait(child, Duration::from_secs(30));
    assert!(ok && out.contains("no longer marked"), "{out}\n{err}");
    let row = &list(d.path())[0];
    assert_eq!(row["own_device"], false);
    assert!(row.get("own_device_since").is_none(), "{row}");

    // A code from an earlier question is not this question's.
    let old = shown_code(&screen_of_a_declined_question(d.path(), &id));
    let mut own = tty(d.path(), &["own", &id]);
    assert!(own.wait_for(question, Duration::from_secs(30)));
    let now = shown_code(&own.screen());
    if now == old {
        // One time in nine thousand: nothing to tell apart.
        own.send(b"\n");
    } else {
        own.send(format!("{old}\n").as_bytes());
    }
    let (ok, _, screen) = own.wait(Duration::from_secs(30));
    assert!(!ok && screen.contains("Not marked"), "{screen}");
    assert_eq!(list(d.path())[0]["own_device"], false);
}

/// What the terminal showed for a `pair own` question answered with
/// Enter.
#[cfg(unix)]
fn screen_of_a_declined_question(dir: &Path, id: &str) -> String {
    let mut own = tty(dir, &["own", id]);
    assert!(own.wait_for("to confirm", Duration::from_secs(30)));
    own.send(b"\n");
    own.wait(Duration::from_secs(30)).2
}

/// Set up a connector in `dir` (an empty connector.toml): B's computer.
fn set_up_connector(dir: &Path) {
    let cfg = dir.join("connector").join("connector.toml");
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    std::fs::write(&cfg, "").unwrap();
}

/// The confirmation is not offered for a pair that is not verified: the
/// reason is shown and nothing is asked. On B's computer the command is
/// the connector's (`batonly connector own`), which refuses the same.
#[cfg(unix)]
#[test]
fn pair_own_is_not_offered_for_an_unverified_pair() {
    let (d, id) = dir_with_a_pair(false);
    let own = tty(d.path(), &["own", &id]);
    let (ok, out, screen) = own.wait(Duration::from_secs(30));
    assert!(!ok, "{out}");
    assert!(screen.contains("not verified"), "{screen}");
    assert!(screen.contains("batonly pair verify"), "{screen}");
    assert!(!screen.contains("to confirm"), "{screen}");
    assert_eq!(list(d.path())[0]["own_device"], false);

    set_up_connector(d.path());
    let own = tty(d.path(), &["own", &id]);
    let (ok, _, screen) = own.wait(Duration::from_secs(30));
    assert!(!ok, "{screen}");
    assert!(screen.contains("own_device_pair_unverified"), "{screen}");
    assert!(!screen.contains("to confirm"), "{screen}");
    assert!(!screen.contains("[y/N]"), "{screen}");
}

/// On a data directory with a connector set up (B's computer), `pair own`
/// runs `batonly connector own`: its refusal without a terminal, its
/// withdrawal (by the connector's store when no connector runs) and its
/// `--json`, not A's.
#[test]
fn pair_own_on_a_connector_data_dir_is_the_connectors_command() {
    let (d, id) = dir_with_a_pair(true);
    set_up_connector(d.path());

    // Marking: refused without a terminal, with the connector's reason.
    let mut child = batonly(d.path(), &["own", &id]).spawn().unwrap();
    let _ = child.stdin.as_mut().unwrap().write_all(b"y\nyes\n1234\n");
    let out = child.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains("(own_device_needs_terminal)"), "{err}");
    assert!(err.contains("No option skips this confirmation"), "{err}");
    assert!(!err.contains("B's computer"), "{err}");

    // Withdrawing, with no connector running: the connector's answer.
    let out = Command::new(env!("CARGO_BIN_EXE_batonly"))
        .env("BATONLY_KEY_STORE", "file")
        .args(["--json", "pair", "--data-dir"])
        .arg(d.path())
        .args(["own", &id, "--clear"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(0), "{err}");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["peer"], id.as_str(), "{v}");
    assert_eq!(v["own_device"], false, "{v}");
    assert_eq!(v["was_marked"], false, "{v}");
    assert_eq!(v["canceled"], serde_json::json!([]), "{v}");
    assert!(v.get("changed").is_none(), "A's answer: {v}");

    // The connector's command finds the device by its name too.
    let out = batonly(d.path(), &["own", "Mine", "--clear"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(text.contains("was not marked as your own device"), "{text}");
}

/// #444: a new grant (no live grant for the device) queues plain chat
/// `auto` unless B passes `--plain-chat`, each skill B approved for the
/// agent `auto` unless named, every other listed skill `ask` and unlisted
/// skills `ask`.
#[test]
fn grant_issue_new_grant_defaults_and_the_plain_chat_flag() {
    let (b, _ann) = b_with_ann();
    let (code, out, err) = grant_cmd(b.path(), &["issue", "Ann"]);
    assert_eq!(code, Some(1), "queued: {out}\n{err}");
    let specs = queued_specs(b.path());
    assert_eq!(specs.len(), 1);
    assert!(
        err.contains("new grant: plain chat auto, no approved skills, other listed skills ask, unlisted skills ask"),
        "{err}"
    );
    let spec = &specs[0];
    assert_eq!(spec["expect_new"], true, "{spec}");
    assert_eq!(spec["plain_chat"], "auto", "{spec}");
    assert_eq!(spec["default_skill_policy"], "ask", "{spec}");
    // No skill approved: none named, so each listed one is `ask`.
    assert!(
        spec["skills"]
            .as_object()
            .is_none_or(serde_json::Map::is_empty),
        "{spec}"
    );

    // B approves `general` for the agent: a new grant makes it `auto`.
    let (b, _ann) = b_with_ann();
    let cdir = batonly_connector::daemon::connector_dir(b.path());
    let d = batonly_connector::shared_skills::source_dir(&cdir, "research")
        .unwrap()
        .join("general");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(
        d.join("SKILL.md"),
        "---\nname: general\ndescription: Any task\n---\nBe brief.\n",
    )
    .unwrap();
    batonly_connector::shared_skills::cli_approve(
        &cdir,
        "research",
        true,
        &mut std::io::empty(),
        &mut Vec::new(),
    )
    .unwrap();
    let (code, out, err) = grant_cmd(b.path(), &["issue", "Ann", "--plain-chat", "never"]);
    assert_eq!(code, Some(1), "queued: {out}\n{err}");
    assert!(
        err.contains("new grant: plain chat never, approved skills auto (general),"),
        "{err}"
    );
    let spec = &queued_specs(b.path())[0];
    assert_eq!(spec["plain_chat"], "never", "{spec}");
    assert_eq!(
        spec["skills"],
        serde_json::json!({"general": "auto"}),
        "{spec}"
    );
    // Named per requester, it is what B says.
    let (b2, _ann) = b_with_ann();
    let cdir2 = batonly_connector::daemon::connector_dir(b2.path());
    let d2 = batonly_connector::shared_skills::source_dir(&cdir2, "research")
        .unwrap()
        .join("general");
    std::fs::create_dir_all(&d2).unwrap();
    std::fs::copy(d.join("SKILL.md"), d2.join("SKILL.md")).unwrap();
    batonly_connector::shared_skills::cli_approve(
        &cdir2,
        "research",
        true,
        &mut std::io::empty(),
        &mut Vec::new(),
    )
    .unwrap();
    let (code, out, err) = grant_cmd(b2.path(), &["issue", "Ann", "--skill", "general=ask"]);
    assert_eq!(code, Some(1), "queued: {out}\n{err}");
    let spec = &queued_specs(b2.path())[0];
    assert_eq!(
        spec["skills"],
        serde_json::json!({"general": "ask"}),
        "{spec}"
    );
    assert_eq!(spec["plain_chat"], "auto", "{spec}");
    // A bad value is refused by the flag.
    let (code, _, err) = grant_cmd(b2.path(), &["issue", "Ann", "--plain-chat", "allow"]);
    assert_eq!(code, Some(2), "{err}");
}
