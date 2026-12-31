//! `batonly connector init` finds OpenClaw's config the way OpenClaw does
//! and writes a `connector.toml` that names it (#394), and `batonly
//! connector doctor` reports each start check with a fix, failing with
//! exit 1 when one fails. Everything runs against temporary directories,
//! a stand-in `openclaw` script and loopback listeners.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use batonly_connector::daemon::{ConnectorConfig, RuntimeConfig};

/// `batonly connector --data-dir <data> <args>` with only `env` (and a
/// minimal `PATH`).
fn batonly(data: &Path, args: &[&str], env: &[(&str, &Path)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_batonly"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .envs(env.iter().map(|(k, v)| (*k, v.as_os_str())))
        .args(["connector", "--data-dir"])
        .arg(data)
        .args(args)
        .output()
        .unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn toml_of(data: &Path) -> PathBuf {
    data.join("connector").join("connector.toml")
}

/// The OpenClaw part of the config at `data`, as the connector loads it.
fn openclaw_of(data: &Path) -> (String, Option<PathBuf>, Option<PathBuf>) {
    let c = ConnectorConfig::load(&toml_of(data)).unwrap();
    let RuntimeConfig::Openclaw {
        gateway_url,
        config_path,
        state_dir,
        ..
    } = c.runtime
    else {
        panic!("not openclaw");
    };
    (gateway_url, config_path, state_dir)
}

/// A port nothing listens on (bound, then closed).
fn closed_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[test]
fn init_finds_openclaw_through_its_config_path_variable() {
    let d = tempfile::tempdir().unwrap();
    let home = d.path().join("home");
    let oc = d.path().join("oc");
    std::fs::create_dir_all(&oc).unwrap();
    let cfg = oc.join("custom.json");
    std::fs::write(&cfg, "{ // JSON5\n gateway: { port: 18877 }, }").unwrap();
    let data = d.path().join("data");
    let o = batonly(
        &data,
        &["init", "--agent", "research"],
        &[("HOME", &home), ("OPENCLAW_CONFIG_PATH", &cfg)],
    );
    assert!(o.status.success(), "{}", text(&o));
    let out = text(&o);
    assert!(out.contains("$OPENCLAW_CONFIG_PATH"), "{out}");
    assert!(out.contains("connector doctor"), "{out}");
    let (url, config_path, state_dir) = openclaw_of(&data);
    assert_eq!(url, "http://127.0.0.1:18877");
    assert_eq!(config_path, Some(cfg));
    // No state dir variable: OpenClaw's default under HOME.
    assert_eq!(state_dir, Some(home.join(".openclaw")));
    let written = std::fs::read_to_string(toml_of(&data)).unwrap();
    assert!(!written.contains("NOT FOUND"), "{written}");
    // Never overwrites.
    let o = batonly(&data, &["init"], &[("HOME", &home)]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
}

#[test]
fn init_uses_the_state_dir_and_the_gateway_url_flag() {
    let d = tempfile::tempdir().unwrap();
    let state = d.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("openclaw.json"), "{}").unwrap();
    let data = d.path().join("data");
    let o = batonly(
        &data,
        &["init", "--gateway-url", "http://127.0.0.1:18801"],
        &[("HOME", d.path()), ("OPENCLAW_STATE_DIR", &state)],
    );
    assert!(o.status.success(), "{}", text(&o));
    let (url, config_path, state_dir) = openclaw_of(&data);
    assert_eq!(url, "http://127.0.0.1:18801");
    assert_eq!(config_path, Some(state.join("openclaw.json")));
    assert_eq!(state_dir, Some(state));
}

/// Not found: the file still parses and names where OpenClaw would keep
/// its config, init says what to do, and `run` names the missing file
/// instead of asking for a setting.
#[test]
fn init_without_openclaw_writes_a_config_that_says_what_is_missing() {
    let d = tempfile::tempdir().unwrap();
    let home = d.path().join("home");
    let data = d.path().join("data");
    let o = batonly(&data, &["init"], &[("HOME", &home)]);
    assert!(o.status.success(), "{}", text(&o));
    let out = text(&o);
    assert!(out.contains("was not found"), "{out}");
    assert!(out.contains("openclaw onboard"), "{out}");
    let want = home.join(".openclaw").join("openclaw.json");
    let (url, config_path, _) = openclaw_of(&data);
    assert_eq!(url, "http://127.0.0.1:18789");
    assert_eq!(config_path.as_deref(), Some(want.as_path()));
    let written = std::fs::read_to_string(toml_of(&data)).unwrap();
    assert!(written.contains("NOT FOUND"), "{written}");
    // The Beta Terms were accepted on this computer (C79).
    batonly_connector::terms::save_in(&home.join(".config").join("batonly"), 1).unwrap();
    let o = batonly(&data, &["run"], &[("HOME", &home)]);
    assert!(!o.status.success());
    let err = text(&o);
    assert!(err.contains("does not exist"), "{err}");
    assert!(err.contains("connector doctor"), "{err}");
    assert!(!err.contains("set [runtime] config_path in"), "{err}");
}

#[test]
fn init_with_a_config_path_flag() {
    let d = tempfile::tempdir().unwrap();
    let cfg = d.path().join("mine.json");
    std::fs::write(&cfg, "{gateway: {port: 18901}}").unwrap();
    let data = d.path().join("data");
    let o = batonly(
        &data,
        &["init", "--config-path", cfg.to_str().unwrap()],
        &[("HOME", d.path())],
    );
    assert!(o.status.success(), "{}", text(&o));
    let (url, config_path, state_dir) = openclaw_of(&data);
    assert_eq!(url, "http://127.0.0.1:18901");
    assert_eq!(config_path, Some(cfg));
    // OpenClaw's rule: not the file's folder.
    assert_eq!(state_dir, Some(d.path().join(".openclaw")));
    // Only for OpenClaw.
    let o = batonly(
        &d.path().join("data2"),
        &["init", "--runtime", "hermes", "--config-path", "/x.json"],
        &[("HOME", d.path())],
    );
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
}

/// A file in a profile's folder takes that folder as the state directory
/// and the profile's port (`--dev`: 19001); `--state-dir` wins.
#[test]
fn init_with_a_profile_folder_and_a_state_dir_flag() {
    let d = tempfile::tempdir().unwrap();
    let dev = d.path().join(".openclaw-dev");
    std::fs::create_dir_all(&dev).unwrap();
    let cfg = dev.join("openclaw.json");
    std::fs::write(&cfg, "{gateway: {port: 18000}}").unwrap();
    let data = d.path().join("data");
    let o = batonly(
        &data,
        &["init", "--config-path", cfg.to_str().unwrap()],
        &[("HOME", d.path())],
    );
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("OpenClaw profile dev"), "{}", text(&o));
    let (url, _, state_dir) = openclaw_of(&data);
    assert_eq!(url, "http://127.0.0.1:19001");
    assert_eq!(state_dir, Some(dev));
    let st = d.path().join("st");
    let data = d.path().join("data2");
    let o = batonly(
        &data,
        &["init", "--state-dir", st.to_str().unwrap()],
        &[("HOME", d.path())],
    );
    assert!(o.status.success(), "{}", text(&o));
    let (_, config_path, state_dir) = openclaw_of(&data);
    assert_eq!(config_path, Some(st.join("openclaw.json")));
    assert_eq!(state_dir, Some(st));
}

#[test]
fn init_refuses_a_remote_gateway_url_and_a_bad_agent_id() {
    let d = tempfile::tempdir().unwrap();
    for args in [
        &["init", "--gateway-url", "http://example.com:18789"][..],
        &["init", "--agent", "x\"\nrelay = \"ws://evil"][..],
    ] {
        let o = batonly(d.path(), args, &[("HOME", d.path())]);
        assert_eq!(o.status.code(), Some(2), "{}", text(&o));
        assert!(!toml_of(d.path()).exists());
    }
}

/// `batonly connector --data-dir <data> init ...` with an extra program
/// folder first on PATH (for a stand-in `openclaw`), and a temp HOME.
#[cfg(unix)]
fn batonly_with_bin(data: &Path, bin: &Path, home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_batonly"))
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("HOME", home)
        .args(["connector", "--data-dir"])
        .arg(data)
        .args(args)
        .output()
        .unwrap()
}

/// A0b (#68): `connector init` checks the version of the runtime found
/// before writing anything, and says Dee's terminal words. Nothing is
/// written when the version is not supported.
#[cfg(unix)]
#[test]
fn init_refuses_an_unsupported_openclaw_before_writing_anything() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let oc = bin.join("openclaw");
    std::fs::write(
        &oc,
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'OpenClaw 2026.12.24 (x)'; exit 0; fi\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&oc, std::fs::Permissions::from_mode(0o755)).unwrap();
    for (version, want_words) in [
        (
            "2026.12.24",
            "Can't share OpenClaw 2026.12.24 yet. Batonly works with OpenClaw 2026.11.3. Nothing was changed. You can still use a friend's agent in the Batonly app.",
        ),
        (
            "2026.3.13",
            "OpenClaw 2026.3.13 is too old to share. Batonly works with OpenClaw 2026.11.3. To install it: npm install -g openclaw@2026.11.3  Then run this command again.",
        ),
    ] {
        std::fs::write(
            &oc,
            format!("#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'OpenClaw {version} (x)'; exit 0; fi\nexit 1\n"),
        )
        .unwrap();
        std::fs::set_permissions(&oc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let data = d.path().join(format!("data-{version}"));
        let o = batonly_with_bin(&data, &bin, d.path(), &["init", "--agent", "research"]);
        assert_eq!(o.status.code(), Some(1), "{}", text(&o));
        let out = text(&o);
        assert!(out.contains(want_words), "{out}");
        assert!(!out.contains("openclaw_version_"), "{out}");
        assert!(!toml_of(&data).exists(), "nothing was written: {out}");
    }
}

#[test]
fn doctor_without_a_config_points_at_init() {
    let d = tempfile::tempdir().unwrap();
    let o = batonly(d.path(), &["doctor"], &[("HOME", d.path())]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let out = text(&o);
    assert!(out.contains("FAIL  Connector config"), "{out}");
    assert!(out.contains("batonly connector init"), "{out}");
}

#[test]
fn doctor_refuses_the_fake_runtime_without_the_opt_in_and_checks_the_relay() {
    let d = tempfile::tempdir().unwrap();
    let o = batonly(d.path(), &["init", "--runtime", "fake"], &[]);
    assert!(o.status.success(), "{}", text(&o));
    let o = batonly(d.path(), &["doctor"], &[]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("FAIL  Runtime"), "{}", text(&o));
    // With the opt-in, nothing fails (nobody paired: the relay is skipped).
    let ok = Command::new(env!("CARGO_BIN_EXE_batonly"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("BATONLY_ALLOW_FAKE_RUNTIME", "1")
        .args(["--json", "connector", "--data-dir"])
        .arg(d.path())
        .arg("doctor")
        .output()
        .unwrap();
    assert_eq!(ok.status.code(), Some(0), "{}", text(&ok));
    let v: serde_json::Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(v["ok"], true);
    let relay = v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == "Relay")
        .unwrap();
    assert_eq!(relay["status"], "skip");
    // A relay that does not answer fails.
    let url = format!("ws://127.0.0.1:{}/v1/ws", closed_port());
    let bad = Command::new(env!("CARGO_BIN_EXE_batonly"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("BATONLY_ALLOW_FAKE_RUNTIME", "1")
        .args(["connector", "--data-dir"])
        .arg(d.path())
        .args(["doctor", "--relay", &url])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(1), "{}", text(&bad));
    assert!(text(&bad).contains("FAIL  Relay"), "{}", text(&bad));
}

/// The connector authenticates to its relay, so `--relay` and the config's
/// `relay` are held to the rule a pairing link's relay is: `wss://`, or
/// `ws://` to this computer only. `run` refuses anything else before it
/// starts, and `doctor` fails it with the setting to fix.
#[test]
fn run_and_doctor_refuse_a_cleartext_relay() {
    const CLEARTEXT: &str = "ws://relay.example/v1/ws";
    let d = tempfile::tempdir().unwrap();
    let o = batonly(d.path(), &["init", "--runtime", "fake"], &[]);
    assert!(o.status.success(), "{}", text(&o));
    // `--relay`.
    let o = batonly(d.path(), &["run", "--relay", CLEARTEXT], &[]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    let err = text(&o);
    assert!(
        err.contains("--relay (\"ws://relay.example\"): ws:// is allowed only for a loopback host"),
        "{err}"
    );
    assert!(err.contains("use a wss:// URL"), "{err}");
    let o = batonly(d.path(), &["doctor", "--relay", CLEARTEXT], &[]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let out = text(&o);
    assert!(
        out.contains("FAIL  Relay: --relay (\"ws://relay.example\")"),
        "{out}"
    );
    assert!(out.contains("fix: use a wss:// URL"), "{out}");
    // This computer over ws:// passes the rule: `run` gets to its next
    // check (the fake runtime has no opt-in here).
    let local = format!("ws://127.0.0.1:{}/v1/ws", closed_port());
    let o = batonly(d.path(), &["run", "--relay", &local], &[]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    let err = text(&o);
    assert!(err.contains("BATONLY_ALLOW_FAKE_RUNTIME"), "{err}");
    assert!(!err.contains("--relay"), "{err}");
    // `relay` in connector.toml.
    let toml = toml_of(d.path());
    let config = std::fs::read_to_string(&toml).unwrap();
    std::fs::write(&toml, format!("relay = \"{CLEARTEXT}\"\n{config}")).unwrap();
    let o = batonly(d.path(), &["run"], &[]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    let err = text(&o);
    assert!(
        err.contains("relay in connector.toml (\"ws://relay.example\"): ws:// is allowed only for a loopback host"),
        "{err}"
    );
    let o = batonly(d.path(), &["doctor"], &[]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let out = text(&o);
    assert!(out.contains("FAIL  Connector config"), "{out}");
    assert!(
        out.contains("FAIL  Relay: relay in connector.toml ("),
        "{out}"
    );
}

/// OpenClaw with a stand-in `openclaw` (it answers `--version` and fails
/// every gateway call) and a loopback "gateway" that answers 404.
#[cfg(unix)]
mod openclaw {
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn fake_cli(dir: &Path) -> PathBuf {
        let p = dir.join("openclaw");
        std::fs::write(
            &p,
            "#!/bin/sh\n\
             if [ \"$1\" = --version ]; then echo 'OpenClaw 2026.11.3 (test)'; exit 0; fi\n\
             if [ \"$1 $2 $3\" = 'gateway call status' ]; then\n\
               echo \"$OPENCLAW_GATEWAY_PORT\" > \"$(dirname \"$0\")/port-seen\"\n\
               echo '{\"runtimeVersion\":\"2026.11.3\"}'; exit 0\n\
             fi\n\
             exit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    /// A gateway that answers every request with 404 until the test ends.
    fn gateway() -> u16 {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { return };
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                let _ = s.write_all(
                    b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                );
            }
        });
        port
    }

    /// `init` against `config` (with the stand-in CLI as `openclaw_bin`), then `doctor`.
    fn doctor(d: &Path, config: &str, port: u16) -> Output {
        let cfg = d.join("openclaw.json");
        std::fs::write(&cfg, config).unwrap();
        let data = d.join("data");
        let url = format!("http://127.0.0.1:{port}");
        let o = batonly(
            &data,
            &["init", "--agent", "research", "--gateway-url", &url],
            &[("HOME", d), ("OPENCLAW_CONFIG_PATH", &cfg)],
        );
        assert!(o.status.success(), "{}", text(&o));
        let toml = toml_of(&data);
        let bin = fake_cli(d);
        // The template's example line (`# openclaw_bin = ...`, an example in
        // the user's own folder, #1342) switched on with the fake CLI.
        let t = std::fs::read_to_string(&toml)
            .unwrap()
            .lines()
            .map(|l| {
                if l.starts_with("# openclaw_bin = ") {
                    format!("openclaw_bin = {:?}", bin.to_str().unwrap())
                } else {
                    l.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(t.contains("\nopenclaw_bin = "), "{t}");
        std::fs::write(&toml, t).unwrap();
        batonly(&data, &["doctor"], &[("HOME", d)])
    }

    #[test]
    fn a_reachable_gateway_and_a_clean_config_pass() {
        let d = tempfile::tempdir().unwrap();
        let port = gateway();
        let o = doctor(d.path(), "{gateway: {port: 1}}", port);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(0), "{out}");
        // The CLI's gateway call went to gateway_url's port.
        let seen = std::fs::read_to_string(d.path().join("port-seen")).unwrap();
        assert_eq!(seen.trim(), port.to_string());
        for want in [
            "PASS  OpenClaw config",
            "PASS  OpenClaw CLI: OpenClaw 2026.11.3",
            "PASS  OpenClaw gateway:",
            "PASS  OpenClaw gateway (CLI)",
            // Something answers, but OpenClaw's config says port 1.
            "WARN  OpenClaw gateway port",
            "PASS  Heartbeat rules",
            "PASS  Lockdown: agents.entries.research is not written yet",
            "WARN  Computer name",
            // The data directory is under HOME.
            "WARN  Data directory",
        ] {
            assert!(out.contains(want), "{want}: {out}");
        }
    }

    #[test]
    fn an_unreachable_gateway_and_the_heartbeat_rules_fail_with_fixes() {
        let d = tempfile::tempdir().unwrap();
        let o = doctor(
            d.path(),
            "{agents: {defaults: {heartbeat: {every: '30m'}}, entries: {main: {}}}, gateway: {port: 18789}}",
            closed_port(),
        );
        let out = text(&o);
        assert_eq!(o.status.code(), Some(1), "{out}");
        assert!(out.contains("FAIL  OpenClaw gateway"), "{out}");
        assert!(out.contains("port 18789"), "{out}");
        assert!(out.contains("openclaw gateway start"), "{out}");
        assert!(out.contains("FAIL  Heartbeat rules"), "{out}");
        assert!(out.contains("agents.defaults.heartbeat"), "{out}");
        assert!(out.contains("check(s) failed"), "{out}");
    }

    #[test]
    fn a_missing_cli_fails() {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join("openclaw.json");
        std::fs::write(&cfg, "{}").unwrap();
        let data = d.path().join("data");
        let o = batonly(
            &data,
            &["init"],
            &[("HOME", d.path()), ("OPENCLAW_CONFIG_PATH", &cfg)],
        );
        assert!(o.status.success(), "{}", text(&o));
        let o = batonly(&data, &["doctor"], &[("HOME", d.path())]);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(1), "{out}");
        assert!(out.contains("FAIL  OpenClaw CLI"), "{out}");
        assert!(out.contains("openclaw_bin"), "{out}");
    }
}

#[test]
fn init_and_doctor_say_the_connector_runs_the_hermes_gateway() {
    let d = tempfile::tempdir().unwrap();
    let data = d.path().join("data");
    let o = batonly(
        &data,
        &["init", "--runtime", "hermes"],
        &[("HOME", d.path())],
    );
    assert!(o.status.success(), "{}", text(&o));
    // #438: init never offers running the gateway yourself.
    assert!(!text(&o).contains("manage_gateway"), "{}", text(&o));
    let toml = toml_of(&data);
    let text_of = std::fs::read_to_string(&toml).unwrap();
    assert!(!text_of.contains("manage_gateway"), "{text_of}");
    let json_of = |o: &Output| -> serde_json::Value {
        serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", text(o)))
    };
    let o = batonly(&data, &["doctor", "--json"], &[("HOME", d.path())]);
    let v = json_of(&o);
    assert_eq!(
        v["hermes"]["gateway_managed"],
        serde_json::json!(true),
        "{v}"
    );
    assert_eq!(
        v["hermes"]["gateway_launch"]["code"],
        serde_json::json!("connector"),
        "{v}"
    );
    assert!(v["hermes"].get("gateway_refusal").is_none(), "{v}");
    // A config asking for a gateway B runs: refused, with a code.
    std::fs::write(
        &toml,
        text_of.replace(
            "kind = \"hermes\"\n",
            "kind = \"hermes\"\nmanage_gateway = false\n",
        ),
    )
    .unwrap();
    let o = batonly(&data, &["doctor", "--json"], &[("HOME", d.path())]);
    let v = json_of(&o);
    assert_eq!(v["ok"], serde_json::json!(false), "{v}");
    assert_eq!(
        v["hermes"]["gateway_refusal"]["code"],
        serde_json::json!("hermes_gateway_self_run"),
        "{v}"
    );
    assert!(
        v["checks"]
            .to_string()
            .contains("remove manage_gateway = false"),
        "{v}"
    );
}
