use super::*;

#[test]
fn the_service_error_for_a_fake_runtime_points_at_the_variable_in_debug_builds_only() {
    let debug = fake_service_error("refused".into(), true);
    assert!(
        debug.contains("--env BATONLY_ALLOW_FAKE_RUNTIME"),
        "{debug}"
    );
    let release = fake_service_error("refused".into(), false);
    assert_eq!(release, "refused", "nothing a release build could do");
}

fn spec() -> ServiceSpec {
    ServiceSpec::new(
        PathBuf::from("/opt/batonly/bin/batonly"),
        PathBuf::from("/Users/b/Data & 100%/batonly"),
        vec![
            ("PATH".into(), "/opt/homebrew/bin:/usr/bin:/bin".into()),
            ("BATONLY_DATA_DIR".into(), "/somewhere/else".into()),
            (
                "OPENCLAW_CONFIG_PATH".into(),
                "/Users/b/oc/\"$x\".json".into(),
            ),
        ],
    )
    .unwrap()
}

/// Records commands and answers from a script.
#[derive(Default)]
struct Fake {
    calls: Vec<String>,
    /// Commands (by text prefix) that fail.
    failing: Vec<String>,
    /// Output for a command, by its text prefix.
    outputs: Vec<(String, String)>,
    /// Answers for an exact command, used up in order before the rules
    /// above apply.
    script: Vec<(String, std::collections::VecDeque<(bool, String)>)>,
    /// The unit path `systemctl show --property=FragmentPath,...` reports
    /// when nothing above answers it (set by [`env`]).
    fragment: String,
    /// A wait under a second (the service lock's, 100 ms a try) is slept
    /// for real unless this is set; the longer ones (the start loops')
    /// never are. The real wait is the product's own 10 s for a lock another
    /// process holds, and it covers a lock held for a moment after its
    /// owner dropped it (#1092, #1086, #1115). The holder is inferred, not
    /// observed, to be a sibling test's forked child before its exec (each
    /// test has its own folder and the lock file is close-on-exec). Only
    /// the test that wants the Busy answer turns it off.
    no_real_wait: bool,
    /// Commands (by text prefix) that cannot be run at all.
    unrunnable: Vec<String>,
}

impl Fake {
    /// Every command that starts with one of `failing` fails.
    fn failing_all(failing: &[&str]) -> Self {
        Self {
            failing: failing.iter().map(|f| (*f).to_owned()).collect(),
            ..Self::default()
        }
    }

    fn then(mut self, cmd: &str, answers: &[(bool, &str)]) -> Self {
        self.script.push((
            cmd.to_owned(),
            answers.iter().map(|(o, t)| (*o, (*t).to_owned())).collect(),
        ));
        self
    }
}

const GUI_T: &str = "launchctl print gui/501/ai.batonly.connector";
const USER_T: &str = "launchctl print user/501/ai.batonly.connector";
const GUI_D: &str = "launchctl print gui/501";

impl Runner for Fake {
    fn uid(&mut self) -> Result<u32, String> {
        Ok(501)
    }

    fn sleep(&mut self, d: std::time::Duration) {
        if !self.no_real_wait && d < std::time::Duration::from_secs(1) {
            // A real wait for the lock, left out of the ledger: how many
            // tries a lock took is not what the tests above check.
            std::thread::sleep(d);
            return;
        }
        self.calls.push(format!("sleep {}", d.as_secs()));
    }

    fn run(&mut self, cmd: &Cmd) -> Result<CmdOutput, String> {
        let text = cmd.to_string();
        self.calls.push(text.clone());
        if self.unrunnable.iter().any(|p| text.starts_with(p.as_str())) {
            return Err("cannot run".to_owned());
        }
        if let Some((_, q)) = self.script.iter_mut().find(|(c, _)| *c == text)
            && let Some((ok, t)) = q.pop_front()
        {
            return Ok(CmdOutput { ok, text: t });
        }
        let out = self
            .outputs
            .iter()
            .find(|(p, _)| text.starts_with(p.as_str()))
            .map_or_else(
                || {
                    if text == SD_FRAGMENT {
                        format!("FragmentPath={}\nDropInPaths=\n", self.fragment)
                    } else {
                        String::new()
                    }
                },
                |(_, o)| o.clone(),
            );
        Ok(CmdOutput {
            ok: !self.failing.iter().any(|f| text.starts_with(f.as_str())),
            text: out,
        })
    }
}

fn env<'a>(platform: Platform, home: &Path, fake: &'a mut Fake) -> Env<'a, Fake> {
    fake.fragment = unit_path(platform, home, None)
        .to_string_lossy()
        .into_owned();
    Env {
        platform,
        home: home.to_owned(),
        xdg_config_home: None,
        runner: fake,
        log: Vec::new(),
    }
}

#[test]
fn unit_paths() {
    let h = Path::new("/home/b");
    assert_eq!(
        unit_path(Platform::Launchd, h, None),
        Path::new("/home/b/Library/LaunchAgents/ai.batonly.connector.plist")
    );
    assert_eq!(
        unit_path(Platform::Systemd, h, None),
        Path::new("/home/b/.config/systemd/user/batonly-connector.service")
    );
    assert_eq!(
        unit_path(Platform::Systemd, h, Some(Path::new("/x/cfg"))),
        Path::new("/x/cfg/systemd/user/batonly-connector.service")
    );
    // A relative XDG_CONFIG_HOME is ignored, as the spec says.
    assert_eq!(
        unit_path(Platform::Systemd, h, Some(Path::new("cfg"))),
        Path::new("/home/b/.config/systemd/user/batonly-connector.service")
    );
    assert_eq!(
        log_path(Path::new("/d")),
        Path::new("/d/connector/logs/connector.log")
    );
}

#[test]
fn spec_leaves_baton_data_dir_out_and_refuses_bad_values() {
    let s = spec();
    let names: Vec<&str> = s.env.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(names, ["OPENCLAW_CONFIG_PATH", "PATH"]);
    assert!(!s.env.iter().any(|(k, _)| k == "BATONLY_DATA_DIR"));
    assert_eq!(s.env[0].1, "/Users/b/oc/\"$x\".json");
    assert!(ServiceSpec::new("batonly".into(), "/d".into(), vec![]).is_err());
    assert!(ServiceSpec::new("/b".into(), "d".into(), vec![]).is_err());
    assert!(ServiceSpec::new("/b".into(), "/d\nx".into(), vec![]).is_err());
    assert!(ServiceSpec::new("/b".into(), "/d".into(), vec![("A B".into(), "x".into())]).is_err());
    assert!(ServiceSpec::new("/b".into(), "/d".into(), vec![("K".into(), "x\ny".into())]).is_err());
}

#[test]
fn launchd_plist_text() {
    let p = spec().launchd_plist();
    assert!(p.contains("<key>Label</key>\n  <string>ai.batonly.connector</string>"));
    assert!(p.contains(
        "    <string>/opt/batonly/bin/batonly</string>\n    <string>connector</string>\n    <string>run</string>\n    <string>--data-dir</string>\n    <string>/Users/b/Data &amp; 100%/batonly</string>\n"
    ));
    assert!(p.contains("<key>RunAtLoad</key>\n  <true/>"));
    assert!(
        p.contains("<key>KeepAlive</key>\n  <dict>\n    <key>SuccessfulExit</key>\n    <false/>")
    );
    assert!(p.contains("<key>ExitTimeOut</key>\n  <integer>60</integer>"));
    assert!(p.contains(
        "<key>StandardErrorPath</key>\n  <string>/Users/b/Data &amp; 100%/batonly/connector/logs/connector.log</string>"
    ));
    assert!(p.contains(
        "<key>OPENCLAW_CONFIG_PATH</key>\n    <string>/Users/b/oc/&quot;$x&quot;.json</string>"
    ));
    assert!(!p.contains("BATONLY_DATA_DIR"));
    // Never a system daemon: no UserName, no root.
    assert!(!p.contains("UserName") && !p.contains("GroupName"));
    // XML comments may not hold "--".
    for c in p.split("<!--").skip(1) {
        let body = c.split("-->").next().unwrap();
        assert!(!body.contains("--"), "{body}");
    }
    assert_eq!(
        marker_data_dir(&p).as_deref(),
        Some("/Users/b/Data & 100%/batonly")
    );
}

#[test]
fn an_old_unit_with_baton_data_dir_is_ours_and_rewritten_without_it() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
    let old = s.launchd_plist().replace(
        "<key>EnvironmentVariables</key>\n  <dict>\n",
        "<key>EnvironmentVariables</key>\n  <dict>\n    <key>BATONLY_DATA_DIR</key>\n    <string>/old/provider</string>\n",
    );
    assert!(old.contains("<key>BATONLY_DATA_DIR</key>"));
    assert_eq!(classify(Some(&old), &s, Platform::Launchd), Existing::Ours);
    let unit = unit_path(Platform::Launchd, home.path(), None);
    std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for dir in [
            home.path().to_path_buf(),
            home.path().join("Library"),
            unit.parent().unwrap().to_path_buf(),
        ] {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    std::fs::write(&unit, old).unwrap();
    let mut fake = Fake::default();
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    install(&mut e, &s, true).unwrap();
    let written = std::fs::read_to_string(&unit).unwrap();
    assert!(!written.contains("BATONLY_DATA_DIR"), "{written}");
    assert!(written.contains("--data-dir"));
}

/// The 0.9.8 format for `s` on `p`: the current text plus the one extra
/// `BATONLY_DATA_DIR` environment entry 0.9.8 wrote (built here, not with
/// the production upgrade path, so the test is independent of it).
fn old_098_unit(s: &ServiceSpec, p: Platform) -> String {
    let mut env = s.env.clone();
    env.push((
        "BATONLY_DATA_DIR".into(),
        s.data_dir.to_string_lossy().into_owned(),
    ));
    env.sort();
    ServiceSpec {
        exe: s.exe.clone(),
        data_dir: s.data_dir.clone(),
        env,
    }
    .render(p)
}

#[test]
fn start_and_restart_upgrade_a_098_unit_in_place() {
    for p in [Platform::Launchd, Platform::Systemd] {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
        let unit = unit_path(p, home.path(), None);
        std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            for dir in [
                home.path().to_path_buf(),
                unit.parent().unwrap().to_path_buf(),
            ] {
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        let old = old_098_unit(&s, p);
        assert!(old.contains("BATONLY_DATA_DIR"), "{old}");
        std::fs::write(&unit, &old).unwrap();

        // `start` upgrades the file in place, then starts the service.
        let mut fake = match p {
            Platform::Launchd => Fake {
                failing: vec![GUI_T.into(), USER_T.into()],
                ..Fake::default()
            },
            Platform::Systemd => Fake::default().then(SD_SHOW, &[sd("loaded", "inactive")]),
            Platform::Windows => unreachable!(),
        };
        let mut e = env(p, home.path(), &mut fake);
        assert_eq!(start(&mut e, data.path()).unwrap(), Action::Started);
        let written = std::fs::read_to_string(&unit).unwrap();
        assert_eq!(
            written,
            s.render(p),
            "start did not upgrade the 0.9.8 unit in place"
        );
        assert!(!written.contains("BATONLY_DATA_DIR"));
        assert!(
            e.log.iter().any(|l| l.contains("0.9.8 format")),
            "{:?}",
            e.log
        );

        // `restart` upgrades a 0.9.8 unit too (write it again fresh).
        std::fs::write(&unit, &old).unwrap();
        let mut fake = match p {
            Platform::Launchd => Fake {
                failing: vec![GUI_T.into(), USER_T.into()],
                ..Fake::default()
            },
            Platform::Systemd => Fake::default().then(SD_SHOW, &[sd("loaded", "inactive")]),
            Platform::Windows => unreachable!(),
        };
        let mut e = env(p, home.path(), &mut fake);
        assert_eq!(restart(&mut e, data.path()).unwrap(), Action::Started);
        let written = std::fs::read_to_string(&unit).unwrap();
        assert_eq!(
            written,
            s.render(p),
            "restart did not upgrade the 0.9.8 unit in place"
        );
    }
}

/// A near-miss 0.9.8 unit (still ours, still carrying the marker for this
/// data directory, but differing beyond the one known `BATONLY_DATA_DIR`
/// entry) is left untouched and start/restart still refuse it.
#[test]
fn near_miss_098_units_are_left_untouched_and_refused() {
    type Op = fn(&mut Env<'_, Fake>, &Path) -> Result<Action, ServiceError>;
    let loaders: [Op; 2] = [start, restart];
    for p in [Platform::Launchd, Platform::Systemd] {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
        let unit = unit_path(p, home.path(), None);
        std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            for dir in [
                home.path().to_path_buf(),
                unit.parent().unwrap().to_path_buf(),
            ] {
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        let dd = data.path().to_string_lossy().into_owned();
        let u = unit.to_string_lossy().into_owned();
        let legacy = old_098_unit(&s, p);

        // A `BATONLY_DATA_DIR` value that disagrees with the marker.
        let bad_value = match p {
            Platform::Launchd => legacy.replace(
                &format!("<key>BATONLY_DATA_DIR</key>\n    <string>{dd}</string>"),
                "<key>BATONLY_DATA_DIR</key>\n    <string>/elsewhere</string>",
            ),
            Platform::Systemd => legacy.replace(
                &format!("Environment=\"BATONLY_DATA_DIR={dd}\"\n"),
                "Environment=\"BATONLY_DATA_DIR=/elsewhere\"\n",
            ),
            Platform::Windows => unreachable!(),
        };
        assert_ne!(bad_value, legacy);

        // A whitespace change.
        let whitespace = match p {
            Platform::Launchd => {
                legacy.replace("  <key>RunAtLoad</key>", "   <key>RunAtLoad</key>")
            }
            Platform::Systemd => legacy.replace("Type=simple\n", "Type=simple \n"),
            Platform::Windows => unreachable!(),
        };
        assert_ne!(whitespace, legacy);

        for near in [bad_value, whitespace] {
            for op in loaders {
                std::fs::write(&unit, &near).unwrap();
                let mut fake = Fake::default();
                let mut e = env(p, home.path(), &mut fake);
                check(
                    &op(&mut e, data.path()).unwrap_err(),
                    Code::UnitChanged,
                    &json!({ "path": u }),
                    &format!(
                        "{u} was written by batonly but has been changed since; run `batonly connector service install` again to write it afresh"
                    ),
                );
                assert_eq!(std::fs::read_to_string(&unit).unwrap(), near);
            }
        }

        // A unit for another data directory: refused as such, untouched.
        let data2 = tempfile::tempdir().unwrap();
        let s2 = ServiceSpec::new("/b/batonly".into(), data2.path().to_owned(), vec![]).unwrap();
        let other = old_098_unit(&s2, p);
        let d2 = data2.path().to_string_lossy().into_owned();
        for op in loaders {
            std::fs::write(&unit, &other).unwrap();
            let mut fake = Fake::default();
            let mut e = env(p, home.path(), &mut fake);
            check(
                &op(&mut e, data.path()).unwrap_err(),
                Code::UnitOtherDataDir,
                &json!({ "path": u, "data_dir": clean(&d2) }),
                &format!(
                    "{u} runs the connector for another data directory ({}); use `--data-dir` with that one",
                    clean(&d2)
                ),
            );
            assert_eq!(std::fs::read_to_string(&unit).unwrap(), other);
        }
    }
}

/// A legacy-format unit whose extra difference is still renderable (one
/// extra environment entry, or a different executable) is absorbed and
/// rewritten to the current format, not refused: the extra entry or exe is
/// kept, only the known `BATONLY_DATA_DIR` entry is dropped.
#[test]
fn a_098_unit_with_an_extra_env_or_a_different_exe_is_absorbed_and_rewritten() {
    for p in [Platform::Launchd, Platform::Systemd] {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let unit = unit_path(p, home.path(), None);
        std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            for dir in [
                home.path().to_path_buf(),
                unit.parent().unwrap().to_path_buf(),
            ] {
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
        }

        let s_extra = ServiceSpec::new(
            "/b/batonly".into(),
            data.path().to_owned(),
            vec![("FOO".into(), "bar".into())],
        )
        .unwrap();
        let old = old_098_unit(&s_extra, p);
        assert!(old.contains("BATONLY_DATA_DIR") && old.contains("FOO"));
        std::fs::write(&unit, &old).unwrap();
        let mut fake = match p {
            Platform::Launchd => Fake {
                failing: vec![GUI_T.into(), USER_T.into()],
                ..Fake::default()
            },
            Platform::Systemd => Fake::default().then(SD_SHOW, &[sd("loaded", "inactive")]),
            Platform::Windows => unreachable!(),
        };
        let mut e = env(p, home.path(), &mut fake);
        assert_eq!(start(&mut e, data.path()).unwrap(), Action::Started);
        let written = std::fs::read_to_string(&unit).unwrap();
        assert_eq!(written, s_extra.render(p));
        assert!(written.contains("FOO") && !written.contains("BATONLY_DATA_DIR"));

        let s_exe =
            ServiceSpec::new("/opt/other/batonly".into(), data.path().to_owned(), vec![]).unwrap();
        let old = old_098_unit(&s_exe, p);
        assert!(old.contains("BATONLY_DATA_DIR") && old.contains("/opt/other/batonly"));
        std::fs::write(&unit, &old).unwrap();
        let mut fake = match p {
            Platform::Launchd => Fake {
                failing: vec![GUI_T.into(), USER_T.into()],
                ..Fake::default()
            },
            Platform::Systemd => Fake::default().then(SD_SHOW, &[sd("loaded", "inactive")]),
            Platform::Windows => unreachable!(),
        };
        let mut e = env(p, home.path(), &mut fake);
        assert_eq!(start(&mut e, data.path()).unwrap(), Action::Started);
        let written = std::fs::read_to_string(&unit).unwrap();
        assert_eq!(written, s_exe.render(p));
        assert!(written.contains("/opt/other/batonly") && !written.contains("BATONLY_DATA_DIR"));
    }
}

/// The status/state check the desktop app runs before Start and Restart
/// ([`batonly_desktop`]'s `connector_service::setup`, which calls
/// [`state`]) upgrades a 0.9.8-format unit in place, so it is reported
/// as installed (not `Changed`); a near-miss is still reported `Changed`
/// and left untouched.
#[test]
fn state_upgrades_a_098_unit_in_place_and_refuses_near_misses() {
    for p in [Platform::Launchd, Platform::Systemd] {
        let (home, data) = installed(p);
        write_config(data.path(), OK_CFG);
        let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
        let old = old_098_unit(&s, p);
        let unit = unit_path(p, home.path(), None);
        let run = |_unit: &std::path::Path, p: Platform| {
            let mut fake = match p {
                Platform::Launchd => Fake {
                    failing: vec![GUI_T.into(), USER_T.into()],
                    ..Fake::default()
                },
                Platform::Systemd => Fake {
                    outputs: vec![(
                        "systemctl --user show".into(),
                        "LoadState=loaded\nActiveState=inactive\nSubState=dead\n".into(),
                    )],
                    ..Fake::default()
                },
                Platform::Windows => unreachable!(),
            };
            let mut e = env(p, home.path(), &mut fake);
            state(&mut e, data.path()).unwrap()
        };

        // The exact 0.9.8 shape is upgraded in place, not reported changed.
        std::fs::write(&unit, &old).unwrap();
        assert_eq!(
            run(&unit, p),
            SetupState::Installed {
                running: false,
                unit_problem: None
            },
            "{p:?}"
        );
        assert_eq!(std::fs::read_to_string(&unit).unwrap(), s.render(p));

        // Near-misses (a whitespace change; a BATONLY_DATA_DIR value that
        // disagrees with the marker) are still reported changed and left
        // untouched.
        let dd = data.path().to_string_lossy().into_owned();
        let near_misses: Vec<String> = match p {
            Platform::Launchd => vec![
                old.replace("  <key>RunAtLoad</key>", "   <key>RunAtLoad</key>"),
                old.replace(
                    &format!("<key>BATONLY_DATA_DIR</key>\n    <string>{dd}</string>"),
                    "<key>BATONLY_DATA_DIR</key>\n    <string>/elsewhere</string>",
                ),
            ],
            Platform::Systemd => vec![
                old.replace("Type=simple\n", "Type=simple \n"),
                old.replace(
                    &format!("Environment=\"BATONLY_DATA_DIR={dd}\"\n"),
                    "Environment=\"BATONLY_DATA_DIR=/elsewhere\"\n",
                ),
            ],
            Platform::Windows => unreachable!(),
        };
        for near in near_misses {
            assert_ne!(near, old);
            std::fs::write(&unit, &near).unwrap();
            assert_eq!(
                run(&unit, p),
                SetupState::Installed {
                    running: false,
                    unit_problem: Some(UnitProblem::Changed)
                },
                "{p:?}"
            );
            assert_eq!(std::fs::read_to_string(&unit).unwrap(), near);
        }
    }
}

#[test]
fn systemd_unit_text() {
    let u = spec().systemd_unit();
    assert!(u.starts_with("# batonly-connector-service v1 data-dir-hex="));
    assert!(u.contains(
        "ExecStart=\"/opt/batonly/bin/batonly\" \"connector\" \"run\" \"--data-dir\" \"/Users/b/Data & 100%%/batonly\"\n"
    ));
    assert!(!u.contains("BATONLY_DATA_DIR"));
    assert!(u.contains("Environment=\"OPENCLAW_CONFIG_PATH=/Users/b/oc/\\\"$x\\\".json\"\n"));
    assert!(u.contains("Restart=on-failure\n"));
    assert!(u.contains("KillMode=mixed\nKillSignal=SIGTERM\nTimeoutStopSec=60\n"));
    assert!(u.contains(
        "StandardOutput=append:/Users/b/Data & 100%%/batonly/connector/logs/connector.log\n"
    ));
    assert!(u.contains("WantedBy=default.target\n"));
    assert!(!u.contains("User=") && !u.contains("multi-user.target"));
    assert_eq!(
        marker_data_dir(&u).as_deref(),
        Some("/Users/b/Data & 100%/batonly")
    );
    // `$` in ExecStart is escaped (systemd expands it there).
    let s = ServiceSpec::new("/b/$HOME/batonly".into(), "/d".into(), vec![]).unwrap();
    assert!(s.systemd_unit().contains("ExecStart=\"/b/$$HOME/batonly\""));
}

#[test]
fn classify_existing_units() {
    let s = spec();
    for p in [Platform::Launchd, Platform::Systemd] {
        let ours = s.render(p);
        assert_eq!(classify(None, &s, p), Existing::Absent);
        assert_eq!(classify(Some(&ours), &s, p), Existing::Same);
        assert_eq!(
            classify(Some(&ours.replace("/opt/batonly", "/usr/local")), &s, p),
            Existing::Ours
        );
        let other = ServiceSpec::new(s.exe.clone(), "/elsewhere".into(), vec![]).unwrap();
        assert_eq!(
            classify(Some(&other.render(p)), &s, p),
            Existing::OtherDataDir("/elsewhere".into())
        );
        assert_eq!(classify(Some("<plist/>"), &s, p), Existing::Foreign);
    }
}

#[test]
fn install_writes_then_is_idempotent_launchd() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
    // Not loaded anywhere; the GUI domain exists.
    let mut fake = Fake {
        failing: vec![GUI_T.into(), USER_T.into()],
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    install(&mut e, &s, false).unwrap();
    let unit = unit_path(Platform::Launchd, home.path(), None);
    assert_eq!(std::fs::read_to_string(&unit).unwrap(), s.launchd_plist());
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&unit).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let log = std::fs::metadata(log_path(data.path())).unwrap();
        assert_eq!(log.permissions().mode() & 0o777, 0o600);
    }
    assert!(e.log[0].starts_with("Wrote "), "{:?}", e.log);
    let u = unit.to_string_lossy();
    assert_eq!(
        fake.calls,
        [
            GUI_T.into(),
            USER_T.into(),
            GUI_D.into(),
            "launchctl enable gui/501/ai.batonly.connector".into(),
            format!("launchctl bootstrap gui/501 {u}"),
        ]
    );

    // Again, now loaded (in gui/ only): nothing to do.
    let mut fake = Fake {
        failing: vec![USER_T.into()],
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    install(&mut e, &s, false).unwrap();
    assert!(e.log[0].ends_with("is up to date."), "{:?}", e.log);
    assert_eq!(fake.calls, [GUI_T, USER_T, GUI_D]);

    // Changed (a new batonly path), loaded: booted out, waited for
    // until gone, and loaded again.
    let s2 = ServiceSpec::new("/new/batonly".into(), data.path().to_owned(), vec![]).unwrap();
    let mut fake = Fake {
        failing: vec![USER_T.into()],
        ..Fake::default()
    }
    .then(GUI_T, &[(true, ""), (true, ""), (false, "")]);
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    install(&mut e, &s2, false).unwrap();
    assert!(e.log[0].starts_with("Updated "), "{:?}", e.log);
    assert_eq!(
        fake.calls[..],
        [
            GUI_T.to_owned(),
            USER_T.into(),
            GUI_D.into(),
            "launchctl bootout gui/501/ai.batonly.connector".into(),
            GUI_T.into(),
            "sleep 1".into(),
            GUI_T.into(),
            "launchctl enable gui/501/ai.batonly.connector".into(),
            format!("launchctl bootstrap gui/501 {u}"),
        ]
    );
}

#[test]
fn a_job_that_does_not_go_is_reported() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
    let mut fake = Fake::default();
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    install(&mut e, &s, true).unwrap();
    // Always loaded: uninstall gives up after the wait.
    let err = uninstall(&mut e).unwrap_err().to_string();
    assert!(err.contains("still stopping after 65 s"), "{err}");
    assert_eq!(
        fake.calls.iter().filter(|c| c.starts_with("sleep")).count(),
        65
    );
    assert!(unit_path(Platform::Launchd, home.path(), None).exists());
}

#[test]
fn a_bootstrap_still_tearing_down_is_retried_once() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
    let unit = unit_path(Platform::Launchd, home.path(), None);
    let boot = format!("launchctl bootstrap gui/501 {}", unit.to_string_lossy());
    let mut fake = Fake {
        failing: vec![GUI_T.into(), USER_T.into()],
        ..Fake::default()
    }
    .then(
        &boot,
        &[(false, "Bootstrap failed: 37: Operation already in progress")],
    );
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    install(&mut e, &s, false).unwrap();
    assert_eq!(
        fake.calls[fake.calls.len() - 3..],
        [boot.clone(), "sleep 2".into(), boot.clone()]
    );

    // Twice: reported. Another error: not retried.
    let mut fake = Fake {
        failing: vec![GUI_T.into(), USER_T.into(), "launchctl bootstrap".into()],
        outputs: vec![(
            "launchctl bootstrap".into(),
            "Bootstrap failed: 5: Input/output error".into(),
        )],
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    let err = install(&mut e, &s, false).unwrap_err().to_string();
    assert!(err.contains("failed: 5:"), "{err}");
    assert_eq!(
        fake.calls
            .iter()
            .filter(|c| c.starts_with("launchctl bootstrap"))
            .count(),
        2
    );
    let mut fake = Fake {
        failing: vec![GUI_T.into(), USER_T.into(), "launchctl bootstrap".into()],
        outputs: vec![(
            "launchctl bootstrap".into(),
            "Bootstrap failed: 113: Could not find service".into(),
        )],
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    install(&mut e, &s, false).unwrap_err();
    assert_eq!(
        fake.calls
            .iter()
            .filter(|c| c.starts_with("launchctl bootstrap"))
            .count(),
        1
    );
}

#[test]
fn without_a_gui_session_it_loads_into_the_user_domain() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
    let u = unit_path(Platform::Launchd, home.path(), None);
    let mut fake = Fake {
        failing: vec![GUI_T.into(), USER_T.into(), GUI_D.into()],
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    install(&mut e, &s, false).unwrap();
    assert!(
        e.log
            .iter()
            .any(|l| l.contains("No GUI login session") && l.contains("automatic login")),
        "{:?}",
        e.log
    );
    assert_eq!(
        fake.calls[3..],
        [
            "launchctl enable user/501/ai.batonly.connector".to_owned(),
            format!("launchctl bootstrap user/501 {}", u.to_string_lossy()),
        ]
    );
    // If launchd refuses that too, the error says what to do.
    let mut fake = Fake {
        failing: vec![
            GUI_T.into(),
            USER_T.into(),
            GUI_D.into(),
            "launchctl bootstrap".into(),
        ],
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    let err = install(&mut e, &s, false).unwrap_err().to_string();
    assert!(err.contains("log in"), "{err}");
    // Uninstall finds it in the user domain.
    let mut fake = Fake {
        failing: vec![GUI_T.into()],
        ..Fake::default()
    }
    .then(USER_T, &[(true, ""), (false, "")]);
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    uninstall(&mut e).unwrap();
    assert_eq!(
        fake.calls,
        [
            GUI_T,
            USER_T,
            "launchctl bootout user/501/ai.batonly.connector",
            USER_T
        ]
    );
}

/// Installed over SSH into user/, then a GUI login loaded it into gui/
/// too: uninstall boots out both, status shows both, and install keeps
/// one copy, in gui/.
#[test]
fn a_job_loaded_in_both_domains_is_handled_everywhere() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
    let unit = unit_path(Platform::Launchd, home.path(), None);
    let mut fake = Fake::default();
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    install(&mut e, &s, true).unwrap();

    // (c) status: both domains.
    let mut fake = Fake::default()
        .then(
            GUI_T,
            &[
                (true, ""),
                (true, "\tstate = spawn scheduled\n\tlast exit code = 2\n"),
            ],
        )
        .then(
            USER_T,
            &[(true, ""), (true, "\tstate = running\n\tpid = 77\n")],
        );
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    let st = status(&mut e).unwrap();
    assert_eq!(st.domains.len(), 2);
    assert_eq!(st.domains[0].target, "gui/501/ai.batonly.connector");
    assert_eq!(st.domains[0].state.as_deref(), Some("spawn scheduled"));
    assert_eq!(st.domains[1].target, "user/501/ai.batonly.connector");
    assert_eq!(st.domains[1].pid, Some(77));
    assert!(st.loaded);

    // (b) install, unchanged unit, in user/ while a GUI session exists:
    // moved to gui/.
    let mut fake = Fake {
        failing: vec![GUI_T.into()],
        ..Fake::default()
    }
    .then(USER_T, &[(true, ""), (false, "")]);
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    install(&mut e, &s, false).unwrap();
    assert!(
        e.log
            .iter()
            .any(|l| l.contains("Moving the job out of user/501")),
        "{:?}",
        e.log
    );
    assert_eq!(
        fake.calls,
        [
            GUI_T.into(),
            USER_T.into(),
            GUI_D.into(),
            "launchctl bootout user/501/ai.batonly.connector".into(),
            USER_T.into(),
            "launchctl enable gui/501/ai.batonly.connector".into(),
            format!("launchctl bootstrap gui/501 {}", unit.to_string_lossy()),
        ]
    );

    // (b) install with copies in both: both out, one back in gui/.
    let mut fake = Fake::default()
        .then(GUI_T, &[(true, ""), (false, "")])
        .then(USER_T, &[(true, ""), (false, "")]);
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    install(&mut e, &s, false).unwrap();
    let bootouts: Vec<&String> = fake
        .calls
        .iter()
        .filter(|c| c.contains("bootout"))
        .collect();
    assert_eq!(
        bootouts,
        [
            "launchctl bootout gui/501/ai.batonly.connector",
            "launchctl bootout user/501/ai.batonly.connector"
        ]
    );
    assert!(
        fake.calls
            .last()
            .unwrap()
            .starts_with("launchctl bootstrap gui/501 ")
    );

    // (a) uninstall: out of both domains, then the file goes.
    let mut fake = Fake::default()
        .then(GUI_T, &[(true, ""), (false, "")])
        .then(USER_T, &[(true, ""), (false, "")]);
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    uninstall(&mut e).unwrap();
    assert_eq!(
        fake.calls,
        [
            GUI_T,
            USER_T,
            "launchctl bootout gui/501/ai.batonly.connector",
            GUI_T,
            "launchctl bootout user/501/ai.batonly.connector",
            USER_T,
        ]
    );
    assert!(!unit.exists());
}

#[test]
fn install_refuses_foreign_and_other_data_dir_units() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
    for p in [Platform::Launchd, Platform::Systemd] {
        let unit = unit_path(p, home.path(), None);
        std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
        std::fs::write(&unit, "hand-written\n").unwrap();
        let mut fake = Fake::default();
        let mut e = env(p, home.path(), &mut fake);
        let err = install(&mut e, &s, false).unwrap_err().to_string();
        assert!(err.contains("not written by batonly"), "{err}");
        let err = uninstall(&mut e).unwrap_err().to_string();
        assert!(err.contains("not written by batonly"), "{err}");
        assert_eq!(std::fs::read_to_string(&unit).unwrap(), "hand-written\n");

        let other = ServiceSpec::new("/b/batonly".into(), "/other".into(), vec![]).unwrap();
        std::fs::write(&unit, other.render(p)).unwrap();
        let err = install(&mut e, &s, false).unwrap_err().to_string();
        assert!(err.contains("another data directory (/other)"), "{err}");
        assert_eq!(fake.calls, Vec::<String>::new());
    }
}

#[test]
fn install_no_start_runs_nothing() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
    for p in [Platform::Launchd, Platform::Systemd] {
        let mut fake = Fake::default();
        let mut e = env(p, home.path(), &mut fake);
        install(&mut e, &s, true).unwrap();
        assert!(unit_path(p, home.path(), None).is_file());
        assert_eq!(fake.calls, Vec::<String>::new());
    }
}

#[test]
fn install_and_uninstall_systemd() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
    let mut fake = Fake {
        outputs: vec![("loginctl".into(), "no\n".into())],
        ..Fake::default()
    };
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    install(&mut e, &s, false).unwrap();
    assert!(
        e.log.iter().any(|l| l.contains("enable-linger")),
        "{:?}",
        e.log
    );
    assert_eq!(
        fake.calls,
        [
            "systemctl --user daemon-reload",
            SD_FRAGMENT,
            "systemctl --user enable batonly-connector.service",
            "systemctl --user restart batonly-connector.service",
            "loginctl show-user 501 --property=Linger --value",
        ]
    );
    let mut fake = Fake::default();
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    install(&mut e, &s, false).unwrap();
    assert_eq!(
        fake.calls[3],
        "systemctl --user start batonly-connector.service"
    );

    let mut fake = Fake::default();
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    uninstall(&mut e).unwrap();
    assert!(!unit_path(Platform::Systemd, home.path(), None).exists());
    assert_eq!(
        fake.calls,
        [
            "systemctl --user disable --now batonly-connector.service",
            "systemctl --user daemon-reload",
        ]
    );
    // Nothing left: nothing to do.
    let mut fake = Fake::default();
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    uninstall(&mut e).unwrap();
    assert_eq!(fake.calls, Vec::<String>::new());
}

#[test]
fn uninstall_launchd_boots_out_then_removes() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
    let mut fake = Fake {
        failing: vec![USER_T.into()],
        ..Fake::default()
    }
    .then(GUI_T, &[(true, ""), (false, "")]);
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    install(&mut e, &s, true).unwrap();
    uninstall(&mut e).unwrap();
    assert_eq!(
        fake.calls,
        [
            GUI_T,
            USER_T,
            "launchctl bootout gui/501/ai.batonly.connector",
            GUI_T
        ]
    );
    assert!(!unit_path(Platform::Launchd, home.path(), None).exists());
}

#[test]
fn a_failed_bootstrap_is_reported() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
    let mut fake = Fake {
        failing: vec![GUI_T.into(), USER_T.into(), "launchctl bootstrap".into()],
        outputs: vec![(
            "launchctl bootstrap".into(),
            "Bootstrap failed: 125: Domain does not support specified action".into(),
        )],
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    let err = install(&mut e, &s, false).unwrap_err().to_string();
    assert!(err.contains("Bootstrap failed: 125"), "{err}");
}

#[test]
fn env_may_not_name_managed_variables_and_exe_keeps_a_path_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let c = daemon::config_path(dir.path());
    std::fs::create_dir_all(c.parent().unwrap()).unwrap();
    std::fs::write(
        &c,
        "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:18789\"\n[[agents]]\nid = \"a\"\n",
    )
    .unwrap();
    for k in [
        "PATH",
        "BATONLY_DATA_DIR",
        "HERMES_HOME",
        "OPENCLAW_CONFIG_PATH",
    ] {
        let e = spec_of(dir.path(), &[k.to_owned()]).unwrap_err();
        assert_eq!(e.code, Code::BadEnv);
        assert_eq!(e.params, json!({"name": k, "problem": "set_by_service"}));
        let why = if k == "BATONLY_DATA_DIR" {
            "the service passes the data directory itself; leave it out"
        } else {
            "the service sets it itself; leave it out"
        };
        assert_eq!(e.to_string(), format!("--env {k}: {why}"));
    }

    // A symlink on PATH that resolves to this executable is kept.
    let real_dir = dir
        .path()
        .join("Cellar")
        .join("batonly")
        .join("1.0")
        .join("bin");
    std::fs::create_dir_all(&real_dir).unwrap();
    let real = real_dir.join("batonly");
    std::fs::write(&real, "").unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(&real, bin.join("batonly")).unwrap();
    let pv = std::env::join_paths([bin.clone()]).unwrap();
    let (exe, warn) = pick_exe(&real, Some(&pv));
    assert_eq!(exe, bin.join("batonly"));
    assert_eq!(warn, None);
    // Not on PATH: the resolved Cellar path, with a warning.
    let (exe, warn) = pick_exe(&real, None);
    assert_eq!(exe, real.canonicalize().unwrap());
    assert!(warn.unwrap().contains("Cellar"));
}

#[test]
fn root_is_refused() {
    struct Root;
    impl Runner for Root {
        fn uid(&mut self) -> Result<u32, String> {
            Ok(0)
        }

        fn run(&mut self, _: &Cmd) -> Result<CmdOutput, String> {
            Ok(CmdOutput {
                ok: true,
                text: "0\n".into(),
            })
        }
    }
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
    let mut r = Root;
    let mut e = Env {
        platform: Platform::Launchd,
        home: home.path().to_owned(),
        xdg_config_home: None,
        runner: &mut r,
        log: Vec::new(),
    };
    let err = install(&mut e, &s, false).unwrap_err();
    assert_eq!(err.code, Code::RootRefused);
    assert!(err.to_string().contains("root"));
}

/// 826-02: a unit that still sets a starter key variable is flagged
/// when connector.toml now reads the key from a file, and not otherwise.
#[test]
fn a_unit_still_holding_a_starter_variable_is_flagged() {
    let d = tempfile::tempdir().unwrap();
    let cfg = |starter: &str| {
        let dir = daemon::connector_dir(d.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            daemon::config_path(d.path()),
            format!(
                "relay = \"ws://127.0.0.1:9/v1/ws\"\n[runtime]\nkind = \"fake\"\n[mode2]\n[starter]\n{starter}[[agents]]\nid = \"a\"\nname = \"A\"\nskills = [{{ id = \"s\" }}]\n"
            ),
        )
        .unwrap();
    };
    let unit = &unit_text(d.path(), &["BATONLY_STARTER_OPENROUTER_KEY", "MY_OLD_VAR"]);
    let file = if cfg!(windows) { r"C:\k" } else { "/k" };
    cfg(&format!(
        "api_key_file = '{file}'\napi_key_env = \"MY_OLD_VAR\"\n"
    ));
    assert_eq!(
        starter_vars_in_unit(unit, d.path()),
        ["BATONLY_STARTER_OPENROUTER_KEY", "MY_OLD_VAR"]
    );
    assert_eq!(
        starter_vars_in_unit(&unit_text(d.path(), &[]), d.path()).len(),
        0
    );
    // Variable only: it is meant to be there.
    cfg("api_key_env = \"MY_OLD_VAR\"\n");
    assert_eq!(starter_vars_in_unit(unit, d.path()).len(), 0);
}

#[test]
fn status_parsing() {
    let mut s = Status {
        unit: PathBuf::new(),
        installed: "batonly",
        data_dir: None,
        loaded: true,
        state: None,
        pid: None,
        last_exit: None,
        log: None,
        error: None,
        domains: Vec::new(),
        starter_key_in_unit: Vec::new(),
        model_key_in_unit: Vec::new(),
    };
    let print = "gui/501/ai.batonly.connector = {\n\tactive count = 1\n\tpath = /x\n\tstate = running\n\n\tprogram = /b\n\tpid = 4242\n\tlast exit code = (never exited)\n\tenvironment = {\n\t\tstate = nested\n\t}\n}\n";
    parse_launchctl_print(print, &mut s);
    assert_eq!(s.state.as_deref(), Some("running"));
    assert_eq!(s.pid, Some(4242));
    assert_eq!(s.last_exit.as_deref(), Some("(never exited)"));

    let mut s2 = s.clone();
    s2.loaded = false;
    parse_systemctl_show(
        "LoadState=loaded\nActiveState=active\nSubState=running\nMainPID=0\nExecMainStatus=0\n",
        &mut s2,
    );
    assert!(s2.loaded);
    assert_eq!(s2.state.as_deref(), Some("active (running)"));
    assert_eq!(s2.pid, None);
}

#[test]
fn status_of_a_missing_unit_runs_nothing() {
    let home = tempfile::tempdir().unwrap();
    let mut fake = Fake::default();
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    let s = status(&mut e).unwrap();
    assert_eq!(s.installed, "none");
    assert_eq!(fake.calls, Vec::<String>::new());
}

#[test]
fn service_path_keeps_absolute_entries() {
    let p = std::env::join_paths(["/opt/homebrew/bin", "rel", "/usr/bin", "/opt/homebrew/bin"])
        .unwrap();
    assert_eq!(service_path(Some(&p)), "/opt/homebrew/bin:/usr/bin");
    assert_eq!(service_path(None), FALLBACK_PATH);
}

#[test]
fn key_env_is_found_for_hermes_mode1() {
    let cfg = daemon::ConnectorConfig::parse(
        "[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\napi_key_env = \"MY_KEY\"\n[[agents]]\nid = \"a\"\n",
    )
    .unwrap();
    assert_eq!(key_env_of(&cfg).as_deref(), Some("MY_KEY"));
    let cfg =
        daemon::ConnectorConfig::parse("[runtime]\nkind = \"fake\"\n[[agents]]\nid = \"a\"\n")
            .unwrap();
    assert_eq!(key_env_of(&cfg), None);
}

#[test]
fn the_starter_key_variable_is_found() {
    let cfg = daemon::ConnectorConfig::parse(
        "[runtime]\nkind = \"fake\"\n[[agents]]\nid = \"a\"\n[mode2]\n[starter]\napi_key_env = \"STARTER_KEY\"\n",
    )
    .unwrap();
    assert_eq!(starter_env_of(&cfg).as_deref(), Some("STARTER_KEY"));
    let cfg =
        daemon::ConnectorConfig::parse("[runtime]\nkind = \"fake\"\n[[agents]]\nid = \"a\"\n")
            .unwrap();
    assert_eq!(starter_env_of(&cfg), None);
}

/// [`spec_for`] with a fixed program path.
fn spec_of(dir: &Path, vars: &[String]) -> Result<ServiceSpec, ServiceError> {
    spec_for(dir, Path::new("/b/batonly"), vars, &mut Vec::new())
}

fn write_config(data: &Path, text: &str) {
    let c = daemon::config_path(data);
    std::fs::create_dir_all(c.parent().unwrap()).unwrap();
    std::fs::write(c, text).unwrap();
}

/// A service manager that cannot be started.
struct Missing;

impl Runner for Missing {
    fn uid(&mut self) -> Result<u32, String> {
        Ok(501)
    }

    fn run(&mut self, cmd: &Cmd) -> Result<CmdOutput, String> {
        Err(format!("could not run {}: gone", cmd.program))
    }
}

#[track_caller]
fn check(e: &ServiceError, code: Code, params: &Value, text: &str) {
    assert_eq!((e.code, &e.params), (code, params));
    assert_eq!(e.to_string(), text);
}

#[test]
fn spec_for_takes_the_program_it_is_given_and_refuses_a_relative_one() {
    let data = tempfile::tempdir().unwrap();
    write_config(
        data.path(),
        "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:18789\"\n[[agents]]\nid = \"a\"\n",
    );
    let mut warnings = Vec::new();
    let e = spec_for(data.path(), Path::new("batonly"), &[], &mut warnings).unwrap_err();
    check(
        &e,
        Code::BadPath,
        &json!({"path": "batonly"}),
        "batonly is not an absolute path",
    );
    let s = spec_of(data.path(), &[]).unwrap();
    assert_eq!(s.exe, Path::new("/b/batonly"));
    // The library never asks which program is running: an app is not the
    // connector.
    assert!(!include_str!("../service.rs").contains("current_exe("));
}

#[test]
fn config_and_variable_failures_have_their_code_params_and_english() {
    // not set up, config invalid, bad env.
    let data = tempfile::tempdir().unwrap();
    let cfg = daemon::config_path(data.path());
    let shown = cfg.to_string_lossy().into_owned();
    check(
        &spec_of(data.path(), &[]).unwrap_err(),
        Code::NotSetUp,
        &json!({"path": shown}),
        &format!(
            "{} does not exist; set up the connector first (`batonly connector init`) and check it runs (`batonly connector run`)",
            cfg.display()
        ),
    );
    write_config(data.path(), "not toml [");
    let e = spec_of(data.path(), &[]).unwrap_err();
    check(
        &e,
        Code::ConfigInvalid,
        &json!({"path": shown}),
        &daemon::ConnectorConfig::load(&cfg).unwrap_err().to_string(),
    );
    write_config(
        data.path(),
        "[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\napi_key_env = \"MY_KEY\"\n[[agents]]\nid = \"a\"\n",
    );
    check(
        &spec_of(data.path(), &[]).unwrap_err(),
        Code::BadEnv,
        &json!({"name": "MY_KEY", "problem": "model_key_needed"}),
        "connector.toml reads the model's API key from $MY_KEY, which the service would not have; pass `--env MY_KEY` to copy its value into the service file (owner-only, stored in clear)",
    );
    write_config(
        data.path(),
        "[runtime]\nkind = \"fake\"\n[[agents]]\nid = \"a\"\n",
    );
    let e = spec_of(data.path(), &[]).unwrap_err();
    assert_eq!((e.code, &e.params), (Code::RuntimeRefused, &json!({})));
    assert!(e.to_string().contains("kind = \"fake\""), "{e}");

    check(
        &ServiceSpec::new("/b".into(), "/d".into(), vec![("A B".into(), "x".into())]).unwrap_err(),
        Code::BadEnv,
        &json!({"name": "A B", "problem": "bad_name"}),
        "\"A B\" is not an environment variable name",
    );
}

#[test]
fn unit_and_file_failures_have_their_code_params_and_english() {
    let data = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
    // Foreign and other-data-directory units.
    let unit = unit_path(Platform::Systemd, home.path(), None);
    let u = unit.to_string_lossy().into_owned();
    std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
    std::fs::write(&unit, "hand-written\n").unwrap();
    let mut fake = Fake::default();
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    check(
        &install(&mut e, &s, true).unwrap_err(),
        Code::UnitForeign,
        &json!({"path": u}),
        &format!(
            "{u} exists and was not written by batonly; move it away or remove it yourself first"
        ),
    );
    check(
        &uninstall(&mut e).unwrap_err(),
        Code::UnitForeign,
        &json!({"path": u}),
        &format!("{u} was not written by batonly; leaving it alone"),
    );
    // A hidden character in the other unit's folder is not passed on.
    let other = ServiceSpec::new("/b/batonly".into(), "/ot\u{202E}her".into(), vec![]).unwrap();
    std::fs::write(&unit, other.render(Platform::Systemd)).unwrap();
    check(
        &install(&mut e, &s, true).unwrap_err(),
        Code::UnitOtherDataDir,
        &json!({"path": u, "data_dir": "/other"}),
        &format!(
            "{u} runs the connector for another data directory (/other); uninstall that first (`batonly connector service uninstall`)"
        ),
    );

    // A file that cannot be read: the unit path is a folder.
    std::fs::remove_file(&unit).unwrap();
    std::fs::create_dir(&unit).unwrap();
    let err = status(&mut e).unwrap_err();
    assert_eq!((err.code, &err.params), (Code::Io, &json!({"path": u})));
    assert!(err.to_string().starts_with(&format!("{u}: ")), "{err}");
}

#[test]
fn service_manager_failures_have_their_code_params_and_english() {
    let data = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
    // The service manager.
    let mut fake = Fake {
        failing: vec!["systemctl --user daemon-reload".into()],
        outputs: vec![("systemctl".into(), "no bus\n".into())],
        ..Fake::default()
    };
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    check(
        &install(&mut e, &s, false).unwrap_err(),
        Code::ManagerFailed,
        &json!({"tool": "systemctl", "status": "failed"}),
        "`systemctl --user daemon-reload` failed: no bus",
    );
    let mut r = Missing;
    let mut e = Env {
        platform: Platform::Launchd,
        home: home.path().to_owned(),
        xdg_config_home: None,
        runner: &mut r,
        log: Vec::new(),
    };
    check(
        &install(&mut e, &s, false).unwrap_err(),
        Code::ManagerFailed,
        &json!({"tool": "launchctl", "status": "not_runnable"}),
        "could not run launchctl: gone",
    );
}

#[test]
fn a_folder_that_cannot_be_made_is_the_one_named() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
    let connector = daemon::connector_dir(data.path());
    let logs = log_path(data.path()).parent().unwrap().to_owned();
    let mut fake = Fake::default();
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    // A file where each folder belongs, the inner one first.
    std::fs::create_dir_all(&connector).unwrap();
    for blocked in [&logs, &connector] {
        let _ = std::fs::remove_dir_all(blocked);
        std::fs::write(blocked, "").unwrap();
        let err = install(&mut e, &s, true).unwrap_err();
        assert_eq!(
            (err.code, &err.params),
            (Code::Io, &json!({"path": blocked.to_string_lossy()}))
        );
    }
}

#[test]
fn spec_for_collects_warnings_also_when_an_error_follows() {
    let data = tempfile::tempdir().unwrap();
    write_config(
        data.path(),
        "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:18789\"\n[[agents]]\nid = \"a\"\n",
    );
    let mut warnings = Vec::new();
    let exe = Path::new("/nowhere/target/debug/batonly");
    spec_for(data.path(), exe, &[], &mut warnings).unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("cargo build folder"), "{warnings:?}");

    // The starter variable's warning, then the fake runtime is refused.
    let file = data.path().join("starter-key");
    write_config(
        data.path(),
        &format!(
            "relay = \"ws://127.0.0.1:9/v1/ws\"\n[runtime]\nkind = \"fake\"\n[mode2]\n[starter]\napi_key_file = '{}'\n[[agents]]\nid = \"a\"\nname = \"A\"\nskills = [{{ id = \"s\" }}]\n",
            file.display()
        ),
    );
    let name = crate::starter::DEFAULT_KEY_ENV.to_owned();
    let mut warnings = Vec::new();
    let err = spec_for(data.path(), exe, std::slice::from_ref(&name), &mut warnings).unwrap_err();
    assert_eq!(err.code, Code::RuntimeRefused);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains(&format!("leave --env {name} out")),
        "{warnings:?}"
    );
}

/// errors.md § Service codes and [`ServiceErrorCode`] are the same set.
#[test]
fn the_documented_service_codes_are_the_ones_emitted() {
    const DOC: &str = include_str!("../../../../docs/protocol/errors.md");
    let section = DOC
        .split("\n## Service codes (B only)")
        .nth(1)
        .expect("errors.md has the service codes section");
    let section = section.split("\n## ").next().unwrap_or(section);
    let mut documented: Vec<&str> = section
        .lines()
        .filter_map(|l| l.strip_prefix("| `"))
        .filter_map(|l| l.split_once("` |").map(|(code, _)| code))
        .collect();
    documented.sort_unstable();
    let mut emitted: Vec<&str> = ServiceErrorCode::ALL.iter().map(|c| c.as_str()).collect();
    emitted.sort_unstable();
    assert_eq!(documented, emitted);
}

// Start, stop, restart, state and the log tail (#387 C1).

const SD_SHOW: &str = "systemctl --user show batonly-connector.service --property=ActiveState";
const SD_RELOAD: &str = "systemctl --user daemon-reload";
const SD_ENABLE: &str = "systemctl --user enable batonly-connector.service";
const SD_UNIT_FILE: &str =
    "systemctl --user show batonly-connector.service --property=UnitFileState";
const SD_FRAGMENT: &str =
    "systemctl --user show batonly-connector.service --property=FragmentPath,DropInPaths";
const BOOTOUT_GUI: &str = "launchctl bootout gui/501/ai.batonly.connector";
const BOOTOUT_USER: &str = "launchctl bootout user/501/ai.batonly.connector";

/// A unit `install --no-start` wrote for a fresh data directory (no
/// command run), on `p`.
fn installed(p: Platform) -> (tempfile::TempDir, tempfile::TempDir) {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
    let mut fake = Fake::default();
    let mut e = env(p, home.path(), &mut fake);
    install(&mut e, &s, true).unwrap();
    assert_eq!(fake.calls, Vec::<String>::new());
    (home, data)
}

fn sd(load: &str, active: &str) -> (bool, &'static str) {
    let text = format!("LoadState={load}\nActiveState={active}\n");
    (true, Box::leak(text.into_boxed_str()))
}

#[test]
fn launchd_start_loads_an_unloaded_job_like_install() {
    let (home, data) = installed(Platform::Launchd);
    let u = unit_path(Platform::Launchd, home.path(), None);
    let u = u.to_string_lossy();
    let mut fake = Fake {
        failing: vec![GUI_T.into(), USER_T.into()],
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert_eq!(start(&mut e, data.path()).unwrap(), Action::Started);
    assert_eq!(
        e.log.last().map(String::as_str),
        Some("Started the connector service.")
    );
    assert_eq!(
        fake.calls,
        [
            GUI_T.into(),
            USER_T.into(),
            GUI_D.into(),
            "launchctl enable gui/501/ai.batonly.connector".into(),
            format!("launchctl bootstrap gui/501 {u}"),
        ]
    );
    // No GUI session: the user domain, as install does.
    let mut fake = Fake {
        failing: vec![GUI_T.into(), USER_T.into(), GUI_D.into()],
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    start(&mut e, data.path()).unwrap();
    assert_eq!(
        fake.calls[3..],
        [
            "launchctl enable user/501/ai.batonly.connector".to_owned(),
            format!("launchctl bootstrap user/501 {u}"),
        ]
    );
}

#[test]
fn launchd_start_reloads_a_loaded_job_and_leaves_a_running_one() {
    let (home, data) = installed(Platform::Launchd);
    let u = unit_path(Platform::Launchd, home.path(), None);
    // Loaded in gui/, exited cleanly: booted out (it may hold an older
    // unit) and loaded from the file as it is now.
    let mut fake = Fake {
        failing: vec![USER_T.into()],
        ..Fake::default()
    }
    .then(GUI_T, &[(true, "\tstate = not running\n"), (false, "")]);
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert_eq!(start(&mut e, data.path()).unwrap(), Action::Started);
    assert_eq!(
        fake.calls,
        [
            GUI_T.into(),
            USER_T.into(),
            BOOTOUT_GUI.into(),
            GUI_T.into(),
            GUI_D.into(),
            "launchctl enable gui/501/ai.batonly.connector".into(),
            format!("launchctl bootstrap gui/501 {}", u.to_string_lossy()),
        ]
    );
    // Running (in user/): nothing to do, and it says so.
    let mut fake = Fake {
        failing: vec![GUI_T.into()],
        outputs: vec![(USER_T.into(), "\tstate = running\n\tpid = 9\n".into())],
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert_eq!(start(&mut e, data.path()).unwrap(), Action::AlreadyRunning);
    assert_eq!(
        e.log,
        ["The connector service is already running (user/501/ai.batonly.connector)."]
    );
    assert_eq!(fake.calls, [GUI_T, USER_T]);
}

#[test]
fn launchd_stop_boots_out_every_copy_and_waits() {
    let (home, data) = installed(Platform::Launchd);
    let mut fake = Fake::default()
        .then(
            GUI_T,
            &[(true, "\tstate = running\n"), (true, ""), (false, "")],
        )
        .then(
            USER_T,
            &[(true, "\tstate = spawn scheduled\n"), (false, "")],
        );
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert_eq!(stop(&mut e, data.path()).unwrap(), Action::Stopped);
    assert!(
        e.log.last().unwrap().contains("macOS: your next login"),
        "{:?}",
        e.log
    );
    assert_eq!(
        fake.calls,
        [
            GUI_T,
            USER_T,
            BOOTOUT_GUI,
            GUI_T,
            "sleep 1",
            GUI_T,
            BOOTOUT_USER,
            USER_T,
        ]
    );
    // Not loaded anywhere: nothing to stop, a success.
    let mut fake = Fake {
        failing: vec![GUI_T.into(), USER_T.into()],
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert_eq!(stop(&mut e, data.path()).unwrap(), Action::AlreadyStopped);
    assert!(e.log[0].contains("nothing to stop"), "{:?}", e.log);
    assert_eq!(fake.calls, [GUI_T, USER_T]);
}

#[test]
fn a_stop_that_does_not_finish_is_still_stopping() {
    let (home, data) = installed(Platform::Launchd);
    // launchd: always loaded.
    let mut fake = Fake {
        failing: vec![USER_T.into()],
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    check(
        &stop(&mut e, data.path()).unwrap_err(),
        Code::ManagerFailed,
        &json!({"tool": "launchctl", "status": "still_stopping"}),
        "gui/501/ai.batonly.connector was still stopping after 65 s; run this again in a moment",
    );
    assert_eq!(
        fake.calls.iter().filter(|c| c.starts_with("sleep")).count(),
        65
    );
    // systemd: always deactivating.
    let (home, data) = installed(Platform::Systemd);
    let mut fake = Fake {
        outputs: vec![(
            SD_SHOW.into(),
            "LoadState=loaded\nActiveState=deactivating\n".into(),
        )],
        ..Fake::default()
    };
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    check(
        &stop(&mut e, data.path()).unwrap_err(),
        Code::ManagerFailed,
        &json!({"tool": "systemctl", "status": "still_stopping"}),
        "batonly-connector.service was still stopping after 65 s; run this again in a moment",
    );
    assert_eq!(
        fake.calls.iter().filter(|c| c.starts_with("sleep")).count(),
        65
    );
    assert_eq!(
        fake.calls[1],
        "systemctl --user stop batonly-connector.service"
    );
}

#[test]
fn launchd_restart_boots_out_then_loads() {
    let (home, data) = installed(Platform::Launchd);
    let u = unit_path(Platform::Launchd, home.path(), None);
    let mut fake = Fake {
        failing: vec![USER_T.into()],
        ..Fake::default()
    }
    .then(GUI_T, &[(true, "\tstate = running\n"), (false, "")]);
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert_eq!(restart(&mut e, data.path()).unwrap(), Action::Restarted);
    assert_eq!(
        fake.calls,
        [
            GUI_T.into(),
            USER_T.into(),
            BOOTOUT_GUI.into(),
            GUI_T.into(),
            GUI_D.into(),
            "launchctl enable gui/501/ai.batonly.connector".into(),
            format!("launchctl bootstrap gui/501 {}", u.to_string_lossy()),
        ]
    );
    // Not loaded: started.
    let mut fake = Fake {
        failing: vec![GUI_T.into(), USER_T.into()],
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert_eq!(restart(&mut e, data.path()).unwrap(), Action::Started);
    assert!(!fake.calls.iter().any(|c| c.contains("bootout")));
}

#[test]
fn systemd_start_stop_restart() {
    let (home, data) = installed(Platform::Systemd);
    let start_cmd = "systemctl --user start batonly-connector.service";
    // Inactive: reloaded first (a unit `install --no-start` wrote or
    // changed is the one started), then started.
    let mut fake = Fake::default().then(SD_SHOW, &[sd("loaded", "inactive")]);
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    assert_eq!(start(&mut e, data.path()).unwrap(), Action::Started);
    // Switched on as well (C52): a unit the app switched off starts at the
    // next login again after a start from the terminal.
    assert_eq!(
        fake.calls,
        [SD_SHOW, SD_RELOAD, SD_FRAGMENT, SD_ENABLE, start_cmd]
    );
    // Running: nothing to do.
    let mut fake = Fake::default().then(SD_SHOW, &[sd("loaded", "active")]);
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    assert_eq!(start(&mut e, data.path()).unwrap(), Action::AlreadyRunning);
    assert_eq!(e.log, ["The connector service is already running."]);
    assert_eq!(fake.calls, [SD_SHOW]);

    // Stop: stopped, then waited for.
    let mut fake = Fake::default().then(
        SD_SHOW,
        &[
            sd("loaded", "active"),
            sd("loaded", "deactivating"),
            sd("loaded", "inactive"),
        ],
    );
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    assert_eq!(stop(&mut e, data.path()).unwrap(), Action::Stopped);
    assert_eq!(
        fake.calls,
        [
            SD_SHOW,
            "systemctl --user stop batonly-connector.service",
            SD_SHOW,
            "sleep 1",
            SD_SHOW,
        ]
    );
    // Stopped (or failed) already: nothing to do.
    for st in ["inactive", "failed"] {
        let mut fake = Fake::default().then(SD_SHOW, &[sd("loaded", st)]);
        let mut e = env(Platform::Systemd, home.path(), &mut fake);
        assert_eq!(stop(&mut e, data.path()).unwrap(), Action::AlreadyStopped);
        assert_eq!(fake.calls, [SD_SHOW]);
    }

    // Restart: running, restarted; stopped, started.
    let mut fake = Fake::default().then(SD_SHOW, &[sd("loaded", "active")]);
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    assert_eq!(restart(&mut e, data.path()).unwrap(), Action::Restarted);
    assert_eq!(
        fake.calls,
        [
            SD_SHOW,
            SD_RELOAD,
            SD_FRAGMENT,
            "systemctl --user restart batonly-connector.service"
        ]
    );
    let mut fake = Fake::default().then(SD_SHOW, &[sd("loaded", "inactive")]);
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    assert_eq!(restart(&mut e, data.path()).unwrap(), Action::Started);
}

#[test]
fn a_failing_service_manager_has_its_code_params_and_english() {
    let (home, data) = installed(Platform::Systemd);
    let mut fake = Fake {
        failing: vec!["systemctl --user start".into()],
        outputs: vec![
            (
                SD_SHOW.into(),
                "LoadState=loaded\nActiveState=inactive\n".into(),
            ),
            ("systemctl --user start".into(), "no bus\n".into()),
        ],
        ..Fake::default()
    };
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    check(
        &start(&mut e, data.path()).unwrap_err(),
        Code::ManagerFailed,
        &json!({"tool": "systemctl", "status": "failed"}),
        "`systemctl --user start batonly-connector.service` failed: no bus",
    );
    let mut fake = Fake {
        failing: vec![SD_SHOW.into()],
        outputs: vec![(SD_SHOW.into(), "Failed to connect to bus\n".into())],
        ..Fake::default()
    };
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    check(
        &stop(&mut e, data.path()).unwrap_err(),
        Code::ManagerFailed,
        &json!({"tool": "systemctl", "status": "failed"}),
        &format!("`{SD_SHOW}` failed: Failed to connect to bus"),
    );
    // systemd: a daemon-reload that fails stops the restart there.
    let mut fake = Fake {
        failing: vec![SD_RELOAD.into()],
        outputs: vec![(SD_RELOAD.into(), "no bus\n".into())],
        ..Fake::default()
    };
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    check(
        &restart(&mut e, data.path()).unwrap_err(),
        Code::ManagerFailed,
        &json!({"tool": "systemctl", "status": "failed"}),
        "`systemctl --user daemon-reload` failed: no bus",
    );
    assert!(!fake.calls.iter().any(|c| c.contains("restart")));
    // launchd: a bootstrap that fails.
    let (home, data) = installed(Platform::Launchd);
    let u = unit_path(Platform::Launchd, home.path(), None);
    let mut fake = Fake {
        failing: vec![GUI_T.into(), USER_T.into(), "launchctl bootstrap".into()],
        outputs: vec![(
            "launchctl bootstrap".into(),
            "Bootstrap failed: 125: Domain does not support specified action\n".into(),
        )],
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    check(
        &start(&mut e, data.path()).unwrap_err(),
        Code::ManagerFailed,
        &json!({"tool": "launchctl", "status": "failed"}),
        &format!(
            "`launchctl bootstrap gui/501 {}` failed: Bootstrap failed: 125: Domain does not support specified action",
            u.to_string_lossy()
        ),
    );
    // A tool that cannot be run.
    let mut r = Missing;
    let mut e = Env {
        platform: Platform::Launchd,
        home: home.path().to_owned(),
        xdg_config_home: None,
        runner: &mut r,
        log: Vec::new(),
    };
    check(
        &restart(&mut e, data.path()).unwrap_err(),
        Code::ManagerFailed,
        &json!({"tool": "launchctl", "status": "not_runnable"}),
        "could not run launchctl: gone",
    );
}

#[test]
fn start_stop_restart_refuse_a_missing_foreign_or_other_unit_and_run_nothing() {
    type Op = fn(&mut Env<'_, Fake>, &Path) -> Result<Action, ServiceError>;
    let ops: [Op; 3] = [start, stop, restart];
    let data = tempfile::tempdir().unwrap();
    for p in [Platform::Launchd, Platform::Systemd] {
        let home = tempfile::tempdir().unwrap();
        let unit = unit_path(p, home.path(), None);
        let u = unit.to_string_lossy().into_owned();
        let mut fake = Fake::default();
        let mut e = env(p, home.path(), &mut fake);
        for op in ops {
            check(
                &op(&mut e, data.path()).unwrap_err(),
                Code::NotInstalled,
                &json!({"path": u}),
                &format!(
                    "{u} does not exist; install the service first (`batonly connector service install`)"
                ),
            );
        }
        std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
        std::fs::write(&unit, "hand-written\n").unwrap();
        for op in ops {
            check(
                &op(&mut e, data.path()).unwrap_err(),
                Code::UnitForeign,
                &json!({"path": u}),
                &format!("{u} was not written by batonly; leaving it alone"),
            );
        }
        let other = ServiceSpec::new("/b/batonly".into(), "/other".into(), vec![]).unwrap();
        std::fs::write(&unit, other.render(p)).unwrap();
        for op in ops {
            check(
                &op(&mut e, data.path()).unwrap_err(),
                Code::UnitOtherDataDir,
                &json!({"path": u, "data_dir": "/other"}),
                &format!(
                    "{u} runs the connector for another data directory (/other); use `--data-dir` with that one"
                ),
            );
        }
        assert_eq!(std::fs::read_to_string(&unit).unwrap(), other.render(p));
        assert_eq!(fake.calls, Vec::<String>::new());
    }
}

#[test]
fn state_tells_the_cases_apart() {
    let ok_cfg = "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:18789\"\n[[agents]]\nid = \"a\"\n";
    // Not set up: nothing run, whatever the unit.
    let (home, data) = installed(Platform::Launchd);
    let mut fake = Fake::default();
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert_eq!(state(&mut e, data.path()).unwrap(), SetupState::NotSetUp);
    assert_eq!(fake.calls, Vec::<String>::new());

    // Set up, no unit; a foreign unit; another data directory's unit.
    let home2 = tempfile::tempdir().unwrap();
    write_config(data.path(), ok_cfg);
    let mut fake = Fake::default();
    let mut e = env(Platform::Launchd, home2.path(), &mut fake);
    assert_eq!(
        state(&mut e, data.path()).unwrap(),
        SetupState::NotInstalled {
            reason: NotInstalledReason::Absent
        }
    );
    let unit = unit_path(Platform::Launchd, home2.path(), None);
    std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
    std::fs::write(&unit, "hand-written\n").unwrap();
    assert_eq!(
        state(&mut e, data.path()).unwrap(),
        SetupState::NotInstalled {
            reason: NotInstalledReason::Foreign
        }
    );
    let other = ServiceSpec::new("/b/batonly".into(), "/other".into(), vec![]).unwrap();
    std::fs::write(&unit, other.render(Platform::Launchd)).unwrap();
    assert_eq!(
        state(&mut e, data.path()).unwrap(),
        SetupState::NotInstalled {
            reason: NotInstalledReason::OtherDataDir
        }
    );
    assert_eq!(fake.calls, Vec::<String>::new());

    // Installed: running or not, from status.
    let mut fake = Fake {
        failing: vec![USER_T.into()],
        outputs: vec![(GUI_T.into(), "\tstate = running\n\tpid = 5\n".into())],
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert_eq!(
        state(&mut e, data.path()).unwrap(),
        SetupState::Installed {
            running: true,
            unit_problem: None
        }
    );
    let mut fake = Fake {
        failing: vec![GUI_T.into(), USER_T.into()],
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert_eq!(
        state(&mut e, data.path()).unwrap(),
        SetupState::Installed {
            running: false,
            unit_problem: None
        }
    );
}

#[test]
fn state_reads_running_from_systemd() {
    let ok_cfg = "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:18789\"\n[[agents]]\nid = \"a\"\n";
    let (home, data) = installed(Platform::Systemd);
    write_config(data.path(), ok_cfg);
    for (text, running) in [
        (
            "LoadState=loaded\nActiveState=active\nSubState=running\n",
            true,
        ),
        (
            "LoadState=loaded\nActiveState=activating\nSubState=auto-restart\n",
            false,
        ),
        (
            "LoadState=loaded\nActiveState=inactive\nSubState=dead\n",
            false,
        ),
    ] {
        let mut fake = Fake {
            outputs: vec![("systemctl --user show".into(), text.into())],
            ..Fake::default()
        };
        let mut e = env(Platform::Systemd, home.path(), &mut fake);
        assert_eq!(
            state(&mut e, data.path()).unwrap(),
            SetupState::Installed {
                running,
                unit_problem: None
            },
            "{text}"
        );
    }
    assert_eq!(
        serde_json::to_value(SetupState::Installed {
            running: true,
            unit_problem: None
        })
        .unwrap(),
        json!({"state": "installed", "running": true, "unit_problem": null})
    );
    assert_eq!(
        serde_json::to_value(SetupState::NotSetUp).unwrap(),
        json!({"state": "not_set_up"})
    );
}

#[test]
fn log_tail_is_bounded_escaped_and_empty_without_a_file() {
    let data = tempfile::tempdir().unwrap();
    assert_eq!(log_tail(data.path(), 50).unwrap(), Vec::<String>::new());
    let log = log_path(data.path());
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();

    // Control and hidden characters come back escaped, never raw; bytes
    // that are not UTF-8 as the replacement character.
    let bytes = b"first\nesc \x1b[2J here\r\nrtl \xE2\x80\xAE x\nbad \xff byte\nlast\n";
    std::fs::write(&log, bytes).unwrap();
    let all = log_tail(data.path(), 50).unwrap();
    assert_eq!(
        all,
        [
            "first",
            "esc \\u{1b}[2J here",
            "rtl \\u{202e} x",
            "bad \u{FFFD} byte",
            "last"
        ]
    );
    for l in &all {
        assert!(!l.chars().any(char::is_control), "{l:?}");
    }
    assert_eq!(
        log_tail(data.path(), 2).unwrap(),
        ["bad \u{FFFD} byte", "last"]
    );
    assert_eq!(log_tail(data.path(), 0).unwrap(), Vec::<String>::new());

    // A big file: only its end is read, whole lines only, within 8 KiB.
    let mut big = String::new();
    for i in 0..5000 {
        let _ = writeln!(big, "line {i:05} {}", "x".repeat(90));
    }
    std::fs::write(&log, &big).unwrap();
    let tail = log_tail(data.path(), 10_000).unwrap();
    let total: usize = tail.iter().map(|l| l.len() + 1).sum();
    assert!(total <= LOG_TAIL_MAX_BYTES, "{total}");
    assert!(tail.len() > 50, "{}", tail.len());
    assert!(
        tail[0].starts_with("line ") && tail[0].len() == 101,
        "{}",
        tail[0]
    );
    assert!(tail.last().unwrap().starts_with("line 04999 "));
    // Lines that grow when escaped still fit.
    std::fs::write(&log, "\x01".repeat(20_000).replace("\x01\x01", "\x01\n")).unwrap();
    let tail = log_tail(data.path(), 10_000).unwrap();
    let total: usize = tail.iter().map(|l| l.len() + 1).sum();
    assert!(total <= LOG_TAIL_MAX_BYTES, "{total}");
    // One line over 1 KiB is cut as the log writer cuts it.
    std::fs::write(&log, format!("{}\n", "y".repeat(3000))).unwrap();
    let tail = log_tail(data.path(), 5).unwrap();
    assert_eq!(tail.len(), 1);
    assert!(tail[0].ends_with("...(+1976 bytes)"), "{}", tail[0]);

    // A window that starts right after a line break keeps its first
    // line; one that starts inside a line drops it.
    let body = "abcdefg\n".repeat(LOG_TAIL_MAX_BYTES / 8);
    std::fs::write(&log, format!("{}\n{body}", "X".repeat(50))).unwrap();
    let tail = log_tail(data.path(), 10_000).unwrap();
    assert_eq!(tail.len(), LOG_TAIL_MAX_BYTES / 8);
    assert!(tail.iter().all(|l| l == "abcdefg"));
    std::fs::write(&log, format!("{}{body}", "X".repeat(50))).unwrap();
    let tail = log_tail(data.path(), 10_000).unwrap();
    assert_eq!(tail.len(), LOG_TAIL_MAX_BYTES / 8 - 1);
    // No line break in the window: its end, as one line, cut.
    std::fs::write(&log, "z".repeat(20_000)).unwrap();
    let tail = log_tail(data.path(), 5).unwrap();
    assert_eq!(tail.len(), 1);
    assert!(tail[0].ends_with("...(+7168 bytes)"), "{}", tail[0]);

    // A link or a folder in the file's place is refused with service_io.
    std::fs::remove_file(&log).unwrap();
    let target = data.path().join("elsewhere");
    std::fs::write(&target, "secret\n").unwrap();
    std::os::unix::fs::symlink(&target, &log).unwrap();
    let shown = log.to_string_lossy().into_owned();
    let err = log_tail(data.path(), 5).unwrap_err();
    assert_eq!((err.code, &err.params), (Code::Io, &json!({"path": shown})));
    assert!(!err.to_string().contains("secret"), "{err}");
    std::fs::remove_file(&log).unwrap();
    std::fs::create_dir(&log).unwrap();
    check(
        &log_tail(data.path(), 5).unwrap_err(),
        Code::Io,
        &json!({"path": shown}),
        &format!("{shown} is not a plain file"),
    );
    std::fs::remove_dir(&log).unwrap();

    // A link in place of the `logs` or `connector` folder.
    let logs = log.parent().unwrap().to_owned();
    let elsewhere = data.path().join("other-logs");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("connector.log"), "secret\n").unwrap();
    std::fs::remove_dir(&logs).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &logs).unwrap();
    let shown = logs.to_string_lossy().into_owned();
    check(
        &log_tail(data.path(), 5).unwrap_err(),
        Code::Io,
        &json!({"path": shown}),
        &format!("{shown} is a link"),
    );
    let connector = daemon::connector_dir(data.path());
    let moved = data.path().join("connector-real");
    std::fs::rename(&connector, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &connector).unwrap();
    assert_eq!(
        log_tail(data.path(), 5).unwrap_err().to_string(),
        format!("{} is a link", connector.display())
    );
}

/// A pipe in place of the log: refused at once, never waited on (the open
/// does not block). Linux only: the FIFO is made with rustix, whose
/// `mkfifoat` is not built for macOS, and the crate has no other safe way
/// to make one.
#[cfg(target_os = "linux")]
#[test]
fn log_tail_does_not_block_on_a_pipe() {
    let data = tempfile::tempdir().unwrap();
    let log = log_path(data.path());
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    rustix::fs::mkfifoat(
        rustix::fs::CWD,
        &log,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
    )
    .unwrap();
    let shown = log.to_string_lossy().into_owned();
    check(
        &log_tail(data.path(), 5).unwrap_err(),
        Code::Io,
        &json!({"path": shown}),
        &format!("{shown} is not a plain file"),
    );
}

#[test]
fn root_is_refused_with_the_verb_asked_for() {
    struct Root;
    impl Runner for Root {
        fn uid(&mut self) -> Result<u32, String> {
            Ok(0)
        }

        fn run(&mut self, _: &Cmd) -> Result<CmdOutput, String> {
            Ok(CmdOutput {
                ok: true,
                text: "0\n".into(),
            })
        }
    }
    let (home, data) = installed(Platform::Launchd);
    let mut r = Root;
    let mut e = Env {
        platform: Platform::Launchd,
        home: home.path().to_owned(),
        xdg_config_home: None,
        runner: &mut r,
        log: Vec::new(),
    };
    check(
        &stop(&mut e, data.path()).unwrap_err(),
        Code::RootRefused,
        &json!({}),
        "refusing to stop the connector service for root; run this as the user whose agent you share",
    );
    assert!(
        start(&mut e, data.path())
            .unwrap_err()
            .to_string()
            .starts_with("refusing to start ")
    );
}

#[test]
fn status_running_reads_both_managers() {
    let mut s = Status::blank(PathBuf::new());
    assert!(!s.running());
    s.state = Some("active (running)".into());
    assert!(s.running());
    s.state = Some("activating (auto-restart)".into());
    assert!(!s.running());
    s.state = Some("running".into());
    s.domains.push(DomainStatus {
        target: "gui/501/x".into(),
        state: Some("spawn scheduled".into()),
        pid: None,
        last_exit: None,
    });
    assert!(!s.running());
    s.domains[0].state = Some("running".into());
    assert!(s.running());
}

#[test]
fn state_serializes_with_its_reason() {
    assert_eq!(
        serde_json::to_value(SetupState::NotInstalled {
            reason: NotInstalledReason::OtherDataDir
        })
        .unwrap(),
        json!({"state": "not_installed", "reason": "other_data_dir"})
    );
    assert_eq!(
        serde_json::to_value(SetupState::NoService).unwrap(),
        json!({"state": "no_service"})
    );
}

/// [`setup_state_with`] with a fake runner, on launchd; fails if it ran a
/// command.
fn fake_setup(data: &Path, home: &Path) -> Result<SetupState, ServiceError> {
    let mut fake = Fake::default();
    let r = setup_state_with(data, Ok(Platform::Launchd), home, None, &mut fake);
    assert_eq!(fake.calls, Vec::<String>::new());
    r
}

/// `setup_state` decides "not set up" and "not installed" from files
/// alone, with no command (no unit in the temporary home); with no
/// service support it is `NoService`.
#[test]
fn setup_state_needs_no_service_manager_for_the_first_cases() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    assert_eq!(
        fake_setup(data.path(), home.path()).unwrap(),
        SetupState::NotSetUp
    );
    // A task store alone (a connector run with `--config` elsewhere): set
    // up, as the data-folder discovery counts it.
    let tasks = daemon::connector_dir(data.path()).join("tasks.sqlite");
    std::fs::create_dir_all(tasks.parent().unwrap()).unwrap();
    std::fs::write(&tasks, "").unwrap();
    assert_eq!(
        fake_setup(data.path(), home.path()).unwrap(),
        SetupState::NotInstalled {
            reason: NotInstalledReason::Absent
        }
    );
    // A connector folder that cannot be looked at: service_io, not "not
    // set up" (root reads it anyway: skipped then).
    if process_uid().is_ok_and(|u| u != 0) {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = daemon::connector_dir(data.path());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        let err = fake_setup(data.path(), home.path()).unwrap_err();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            (err.code, &err.params),
            (Code::Io, &json!({"path": data.path().to_string_lossy()}))
        );
    }
    // No service support (Windows): NoService once set up.
    let unsupported = Platform::current().err().unwrap_or_else(|| {
        ServiceError::new(Code::UnsupportedOs, json!({"os": "x"}), "not supported")
    });
    assert_eq!(
        setup_state_with(
            data.path(),
            Err(unsupported),
            home.path(),
            None,
            &mut Fake::default()
        )
        .unwrap(),
        SetupState::NoService
    );
    std::fs::remove_file(&tasks).unwrap();
    write_config(
        data.path(),
        "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:18789\"\n[[agents]]\nid = \"a\"\n",
    );
    assert_eq!(
        fake_setup(data.path(), home.path()).unwrap(),
        SetupState::NotInstalled {
            reason: NotInstalledReason::Absent
        }
    );
}

/// The tools are absolute paths, never a `PATH` search; the test folder
/// (debug builds only) replaces them all.
#[test]
fn service_tools_are_absolute_paths() {
    let p = tool_path_in("launchctl", None).map(|p| p.display().to_string());
    if cfg!(target_os = "macos") {
        assert_eq!(p.unwrap(), "/bin/launchctl");
    }
    for name in ["systemctl", "loginctl"] {
        if let Ok(p) = tool_path_in(name, None) {
            assert!(
                p == Path::new("/usr/bin").join(name) || p == Path::new("/bin").join(name),
                "{}",
                p.display()
            );
        }
    }
    assert!(tool_path_in("id", None).is_err());
    assert!(tool_path_in("sh", Some(Path::new("/stubs"))).is_err());
    assert_eq!(
        tool_path_in("systemctl", Some(Path::new("/stubs"))).unwrap(),
        Path::new("/stubs/systemctl")
    );
    // A relative folder is ignored.
    assert_ne!(
        tool_path_in("launchctl", Some(Path::new("stubs"))).ok(),
        Some(PathBuf::from("stubs/launchctl"))
    );
}

#[test]
fn a_unit_in_install_shape_reads_back_to_its_spec() {
    let s = spec();
    for p in [Platform::Launchd, Platform::Systemd] {
        let text = s.render(p);
        assert_eq!(recorded_spec(&text, p).unwrap(), s, "{p:?}");
        // `$` in the program and `%`, quotes and `&` survive.
        let odd = ServiceSpec::new(
            "/b/$x %y \"q\" & <z>/batonly".into(),
            "/d/a'b".into(),
            vec![("K".into(), "v $HOME %h \\ \"".into())],
        )
        .unwrap();
        assert_eq!(recorded_spec(&odd.render(p), p).unwrap(), odd, "{p:?}");
    }
}

/// Start and restart load only a unit exactly as `install` writes it,
/// owner-only and not a link; stop still stops a changed one. All before
/// any command.
#[test]
fn start_and_restart_refuse_a_changed_or_unsafe_unit() {
    use std::os::unix::fs::PermissionsExt as _;
    type Op = fn(&mut Env<'_, Fake>, &Path) -> Result<Action, ServiceError>;
    let loaders: [Op; 2] = [start, restart];
    for p in [Platform::Launchd, Platform::Systemd] {
        let (home, data) = installed(p);
        let unit = unit_path(p, home.path(), None);
        let u = unit.to_string_lossy().into_owned();
        let good = std::fs::read_to_string(&unit).unwrap();
        let mut fake = Fake::default();
        let mut e = env(p, home.path(), &mut fake);

        // An edited unit (one more line), marker kept.
        let edited = match p {
            Platform::Launchd => good.replace(
                "  <key>RunAtLoad</key>",
                "  <key>Sockets</key>\n  <dict/>\n  <key>RunAtLoad</key>",
            ),
            Platform::Systemd => good.replace("[Service]\n", "[Service]\nExecStartPre=/bin/true\n"),
            // Not a unit file: see `tests_windows`.
            Platform::Windows => unreachable!("not in this table"),
        };
        assert_ne!(edited, good);
        std::fs::write(&unit, &edited).unwrap();
        for op in loaders {
            check(
                &op(&mut e, data.path()).unwrap_err(),
                Code::UnitChanged,
                &json!({"path": u}),
                &format!(
                    "{u} was written by batonly but has been changed since; run `batonly connector service install` again to write it afresh"
                ),
            );
        }
        std::fs::write(&unit, &good).unwrap();

        // Writable by others.
        std::fs::set_permissions(&unit, std::fs::Permissions::from_mode(0o664)).unwrap();
        for op in loaders {
            let err = op(&mut e, data.path()).unwrap_err();
            assert_eq!(
                (err.code, &err.params),
                (Code::UnitUnsafe, &json!({"path": u, "problem": "writable"}))
            );
        }
        std::fs::set_permissions(&unit, std::fs::Permissions::from_mode(0o600)).unwrap();

        // A link to a unit that is right in every other way.
        let real = home.path().join("real-unit");
        std::fs::rename(&unit, &real).unwrap();
        std::os::unix::fs::symlink(&real, &unit).unwrap();
        for op in loaders {
            let err = op(&mut e, data.path()).unwrap_err();
            assert_eq!(
                (err.code, &err.params),
                (Code::UnitUnsafe, &json!({"path": u, "problem": "link"}))
            );
            assert_eq!(err.to_string(), format!("{u} is a link; not loading it"));
        }
        std::fs::remove_file(&unit).unwrap();
        std::fs::rename(&real, &unit).unwrap();

        // systemd: a drop-in folder with a file in it; an empty one is fine.
        if p == Platform::Systemd {
            let d = unit.with_file_name("batonly-connector.service.d");
            std::fs::create_dir(&d).unwrap();
            std::fs::write(d.join("x.conf"), "[Service]\nExecStartPre=/bin/true\n").unwrap();
            for op in loaders {
                let err = op(&mut e, data.path()).unwrap_err();
                assert_eq!(
                    (err.code, &err.params),
                    (
                        Code::UnitUnsafe,
                        &json!({"path": d.to_string_lossy(), "problem": "drop_in"})
                    )
                );
            }
            std::fs::remove_file(d.join("x.conf")).unwrap();
        }
        assert_eq!(fake.calls, Vec::<String>::new());

        // Back as install wrote it: start goes ahead.
        let mut fake = Fake {
            failing: vec![GUI_T.into(), USER_T.into()],
            outputs: vec![(SD_SHOW.into(), "ActiveState=inactive\n".into())],
            ..Fake::default()
        };
        let mut e = env(p, home.path(), &mut fake);
        assert_eq!(start(&mut e, data.path()).unwrap(), Action::Started);

        // Stop checks the marker only: an edited unit is still stopped.
        std::fs::write(&unit, &edited).unwrap();
        let mut fake =
            Fake::default().then(SD_SHOW, &[sd("loaded", "active"), sd("loaded", "inactive")]);
        if p == Platform::Launchd {
            fake = Fake {
                failing: vec![USER_T.into()],
                ..Fake::default()
            }
            .then(GUI_T, &[(true, "\tstate = running\n"), (false, "")]);
        }
        let mut e = env(p, home.path(), &mut fake);
        assert_eq!(stop(&mut e, data.path()).unwrap(), Action::Stopped);
    }
}

/// Reports root and records every command.
#[derive(Default)]
struct RootFake {
    calls: Vec<String>,
}

impl Runner for RootFake {
    fn uid(&mut self) -> Result<u32, String> {
        Ok(0)
    }

    fn run(&mut self, cmd: &Cmd) -> Result<CmdOutput, String> {
        self.calls.push(cmd.to_string());
        Ok(CmdOutput {
            ok: true,
            text: String::new(),
        })
    }
}

/// N1: root is refused first by every verb on both systems: nothing is
/// read, written or run.
#[test]
fn root_is_refused_first_by_every_verb() {
    for p in [Platform::Systemd, Platform::Launchd] {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let s = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
        let mut r = RootFake::default();
        let mut e = Env {
            platform: p,
            home: home.path().to_owned(),
            xdg_config_home: None,
            runner: &mut r,
            log: Vec::new(),
        };
        let root = |err: ServiceError, verb: &str| {
            assert_eq!(err.code, Code::RootRefused, "{p:?} {verb}: {err}");
            assert!(
                err.to_string().starts_with(&format!(
                    "refusing to {verb} the connector service for root"
                )),
                "{err}"
            );
        };
        root(install(&mut e, &s, false).unwrap_err(), "install");
        root(install(&mut e, &s, true).unwrap_err(), "install");
        root(uninstall(&mut e).unwrap_err(), "uninstall");
        root(status(&mut e).unwrap_err(), "check");
        root(start(&mut e, data.path()).unwrap_err(), "start");
        root(stop(&mut e, data.path()).unwrap_err(), "stop");
        root(restart(&mut e, data.path()).unwrap_err(), "restart");
        root(disable(&mut e, data.path()).unwrap_err(), "turn off");
        root(enable(&mut e, data.path()).unwrap_err(), "turn on");
        write_config(
            data.path(),
            "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:18789\"\n[[agents]]\nid = \"a\"\n",
        );
        root(state(&mut e, data.path()).unwrap_err(), "check");
        assert_eq!(r.calls, Vec::<String>::new(), "{p:?}");
        // install wrote nothing: no unit folder, nothing in the data
        // directory but the config this test wrote.
        assert!(!home.path().join("Library").exists());
        assert!(!home.path().join(".config").exists());
        let entries: Vec<_> = std::fs::read_dir(daemon::connector_dir(data.path()))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, ["connector.toml"], "{p:?}");
    }
}

/// N3: a unit folder writable by group or others, or one that is a link,
/// is refused before a load.
#[test]
fn the_unit_folder_must_be_private_and_not_a_link() {
    use std::os::unix::fs::PermissionsExt as _;
    for p in [Platform::Launchd, Platform::Systemd] {
        let (home, data) = installed(p);
        let unit = unit_path(p, home.path(), None);
        let dir = unit.parent().unwrap().to_owned();
        let shown = dir.to_string_lossy().into_owned();
        // install made it 0755.
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o775)).unwrap();
        let mut fake = Fake::default();
        let mut e = env(p, home.path(), &mut fake);
        let err = start(&mut e, data.path()).unwrap_err();
        assert_eq!(
            (err.code, &err.params),
            (
                Code::UnitUnsafe,
                &json!({"path": shown, "problem": "folder_writable"})
            )
        );
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        // The folder is a link to a real one.
        let real = home.path().join("real-units");
        std::fs::rename(&dir, &real).unwrap();
        std::os::unix::fs::symlink(&real, &dir).unwrap();
        let err = restart(&mut e, data.path()).unwrap_err();
        assert_eq!(
            (err.code, &err.params),
            (
                Code::UnitUnsafe,
                &json!({"path": shown, "problem": "folder_link"})
            )
        );
        assert_eq!(fake.calls, Vec::<String>::new());
    }
}

/// N6: the program a unit records, when it exists, must be the user's or
/// root's and not writable by group or others.
#[test]
fn a_program_others_can_write_is_refused() {
    use std::os::unix::fs::PermissionsExt as _;
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    let exe = bin.path().join("batonly");
    std::fs::write(&exe, "").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o775)).unwrap();
    let s = ServiceSpec::new(exe.clone(), data.path().to_owned(), vec![]).unwrap();
    let mut fake = Fake::default();
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    // Install checks the program before it writes the unit (B-01): nothing
    // is written, nothing is run, for either form of install.
    for no_start in [true, false] {
        let err = install(&mut e, &s, no_start).unwrap_err();
        assert_eq!(
            (err.code, &err.params),
            (
                Code::UnitUnsafe,
                &json!({"path": exe.to_string_lossy(), "problem": "program_writable"})
            )
        );
        assert!(!e.unit().exists(), "a refused install left a unit");
    }
    // A unit written while the program was safe, then the program changed:
    // start refuses it.
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    install(&mut e, &s, true).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o775)).unwrap();
    let err = start(&mut e, data.path()).unwrap_err();
    assert_eq!(
        (err.code, &err.params),
        (
            Code::UnitUnsafe,
            &json!({"path": exe.to_string_lossy(), "problem": "program_writable"})
        )
    );
    // And install refuses to load it too (N5).
    let err = install(&mut e, &s, false).unwrap_err();
    assert_eq!(err.code, Code::UnitUnsafe);
    assert_eq!(fake.calls, Vec::<String>::new());
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut fake = Fake {
        failing: vec![GUI_T.into(), USER_T.into()],
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert_eq!(start(&mut e, data.path()).unwrap(), Action::Started);
}

/// SF-6: a failure after the unit was written (here the log file is a
/// link) removes a new unit and puts a changed one back as it was; nothing
/// is run.
#[test]
fn an_install_refused_after_the_write_leaves_no_new_unit() {
    use std::os::unix::fs::PermissionsExt as _;
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    let exe = bin.path().join("batonly");
    std::fs::write(&exe, "").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    let s = ServiceSpec::new(exe.clone(), data.path().to_owned(), vec![]).unwrap();
    // The log is a link to a file elsewhere: `prepare_log` refuses it.
    let log = log_path(data.path());
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    let elsewhere = data.path().join("elsewhere.log");
    std::fs::write(&elsewhere, "x\n").unwrap();
    std::os::unix::fs::symlink(&elsewhere, &log).unwrap();
    let mut fake = Fake::default();
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    for no_start in [true, false] {
        let err = install(&mut e, &s, no_start).unwrap_err();
        assert_eq!(err.code, Code::Io, "{err}");
        assert!(!e.unit().exists(), "a refused install left a new unit");
    }
    // A unit this command wrote earlier (another program) is put back.
    std::fs::remove_file(&log).unwrap();
    let old_exe = bin.path().join("batonly-old");
    std::fs::write(&old_exe, "").unwrap();
    std::fs::set_permissions(&old_exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    let old = ServiceSpec::new(old_exe, data.path().to_owned(), vec![]).unwrap();
    install(&mut e, &old, true).unwrap();
    let before = std::fs::read_to_string(e.unit()).unwrap();
    std::fs::remove_file(&log).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &log).unwrap();
    assert!(install(&mut e, &s, false).is_err());
    assert_eq!(std::fs::read_to_string(e.unit()).unwrap(), before);
    assert_eq!(fake.calls, Vec::<String>::new());
}

/// A manager command that hangs is killed at its deadline, with output
/// that fits still read.
#[test]
fn a_manager_command_is_stopped_at_its_deadline() {
    let t = std::time::Instant::now();
    let r = run_with_deadline(
        Path::new("/bin/sleep"),
        &["30".to_owned()],
        std::time::Duration::from_millis(200),
    );
    assert!(matches!(r, Err(RunError::Deadline)));
    assert!(t.elapsed() < std::time::Duration::from_secs(10));
    let ok = run_with_deadline(
        Path::new("/bin/echo"),
        &["hello".to_owned()],
        std::time::Duration::from_secs(30),
    )
    .ok()
    .unwrap();
    assert_eq!((ok.ok, ok.text.trim()), (true, "hello"));
}

/// N4: after the reload, systemd must load the unit from our file and from
/// no drop-in.
#[test]
fn systemd_must_load_our_file_and_no_drop_in() {
    let (home, data) = installed(Platform::Systemd);
    let unit = unit_path(Platform::Systemd, home.path(), None);
    let u = unit.to_string_lossy().into_owned();
    for (answer, path, problem) in [
        (
            "FragmentPath=/etc/systemd/user/batonly-connector.service\nDropInPaths=\n".to_owned(),
            u.clone(),
            "fragment",
        ),
        (
            format!(
                "FragmentPath={u}\nDropInPaths=/etc/systemd/user/batonly-connector.service.d/x.conf /run/y.conf\n"
            ),
            "/etc/systemd/user/batonly-connector.service.d/x.conf".to_owned(),
            "drop_in",
        ),
    ] {
        let mut fake = Fake {
            outputs: vec![
                (SD_SHOW.into(), "ActiveState=inactive\n".into()),
                (SD_FRAGMENT.into(), answer),
            ],
            ..Fake::default()
        };
        let mut e = env(Platform::Systemd, home.path(), &mut fake);
        let err = start(&mut e, data.path()).unwrap_err();
        assert_eq!(
            (err.code, &err.params),
            (Code::UnitUnsafe, &json!({"path": path, "problem": problem}))
        );
        assert_eq!(fake.calls, [SD_SHOW, SD_RELOAD, SD_FRAGMENT]);
    }
}

/// Take the service lock tests intend to hold, allowing a fork child to
/// finish execing first if it transiently inherited that lock on macOS.
fn lock_service_file_for_test(file: &std::fs::File) {
    use rustix::fs::{FlockOperation, flock};
    let mut tries = 0;
    loop {
        match flock(file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => break,
            Err(e) if e == rustix::io::Errno::WOULDBLOCK && tries < 600 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => panic!("could not take the test service lock: {e}"),
        }
    }
}

/// (b): a second process holding the service lock: the caller waits (the
/// fake's sleeps), then gets `service_busy`, having run nothing.
#[test]
fn a_held_service_lock_gives_service_busy() {
    let (home, data) = installed(Platform::Launchd);
    let lock = lock_path(data.path());
    assert!(lock.is_file(), "install made the lock file");
    // Another open file: its lock conflicts as another process's would.
    let other = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock)
        .unwrap();
    lock_service_file_for_test(&other);
    let mut fake = Fake {
        no_real_wait: true,
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    let err = stop(&mut e, data.path()).unwrap_err();
    assert_eq!(
        (err.code, &err.params),
        (Code::Busy, &json!({"path": lock.to_string_lossy()}))
    );
    assert_eq!(fake.calls.len(), 100);
    assert!(fake.calls.iter().all(|c| c == "sleep 0"));
    drop(other);
    // The lock goes when the last copy of the open file goes. A child that
    // another test thread forks while `other` is open would hold a copy
    // until it execs, so on a loaded machine the lock can outlive the drop
    // for a moment (inferred as the cause when this took the whole binary
    // red once in an exit-gate run): wait for the state, not a sleep, up to
    // 30 s.
    let mut tries = 0;
    let done = loop {
        let mut fake = Fake {
            failing: vec![GUI_T.into(), USER_T.into()],
            ..Fake::default()
        };
        let mut e = env(Platform::Launchd, home.path(), &mut fake);
        match stop(&mut e, data.path()) {
            Err(err) if err.code == Code::Busy && tries < 600 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            r => break r,
        }
    };
    assert_eq!(done.unwrap(), Action::AlreadyStopped);
}

/// (a): an installed unit start would refuse is reported with its
/// problem, so the app offers "install again", not "start".
#[test]
fn state_carries_the_unit_problem() {
    use std::os::unix::fs::PermissionsExt as _;
    let (home, data) = installed(Platform::Launchd);
    write_config(
        data.path(),
        "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:18789\"\n[[agents]]\nid = \"a\"\n",
    );
    let unit = unit_path(Platform::Launchd, home.path(), None);
    let good = std::fs::read_to_string(&unit).unwrap();
    let run = |home: &Path, data: &Path| {
        let mut fake = Fake {
            failing: vec![GUI_T.into(), USER_T.into()],
            ..Fake::default()
        };
        let mut e = env(Platform::Launchd, home, &mut fake);
        state(&mut e, data).unwrap()
    };
    std::fs::write(&unit, good.replace("<true/>", "<true/>\n")).unwrap();
    assert_eq!(
        run(home.path(), data.path()),
        SetupState::Installed {
            running: false,
            unit_problem: Some(UnitProblem::Changed)
        }
    );
    std::fs::write(&unit, &good).unwrap();
    std::fs::set_permissions(&unit, std::fs::Permissions::from_mode(0o620)).unwrap();
    let st = run(home.path(), data.path());
    assert_eq!(
        st,
        SetupState::Installed {
            running: false,
            unit_problem: Some(UnitProblem::Unsafe("writable".into()))
        }
    );
    assert_eq!(
        serde_json::to_value(&st).unwrap(),
        json!({"state": "installed", "running": false, "unit_problem": {"kind": "unsafe", "problem": "writable"}})
    );
}

const GUI_DIS: &str = "launchctl disable gui/501/ai.batonly.connector";
const USER_DIS: &str = "launchctl disable user/501/ai.batonly.connector";
const GUI_EN: &str = "launchctl enable gui/501/ai.batonly.connector";
const USER_EN: &str = "launchctl enable user/501/ai.batonly.connector";
const PD_GUI: &str = "launchctl print-disabled gui/501";
const PD_USER: &str = "launchctl print-disabled user/501";
const OK_CFG: &str = "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:18789\"\n[[agents]]\nid = \"a\"\n";

/// G6: disable switches the job off in both domains first, then boots out
/// every loaded copy; it is `disabled`, not `stopped`.
#[test]
fn launchd_disable_switches_off_then_boots_out() {
    let (home, data) = installed(Platform::Launchd);
    let mut fake =
        Fake::failing_all(&[USER_T]).then(GUI_T, &[(true, "\tstate = running\n"), (false, "")]);
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert_eq!(disable(&mut e, data.path()).unwrap(), Action::Disabled);
    let ran: Vec<&str> = fake
        .calls
        .iter()
        .map(String::as_str)
        .filter(|c| c.contains("disable") || c.contains("bootout"))
        .collect();
    assert_eq!(
        ran,
        [
            GUI_DIS,
            USER_DIS,
            "launchctl bootout gui/501/ai.batonly.connector"
        ]
    );
    assert_eq!(Action::Disabled.as_str(), "disabled");
    // Not loaded: only the switch is set; nothing to boot out.
    let mut fake = Fake::failing_all(&[GUI_T, USER_T]);
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert_eq!(disable(&mut e, data.path()).unwrap(), Action::Disabled);
    assert!(fake.calls.iter().any(|c| c == GUI_DIS));
    assert!(!fake.calls.iter().any(|c| c.contains("bootout")));
}

/// A headless Mac has no GUI domain: the user domain's switch is enough;
/// with neither, it fails.
#[test]
fn launchd_disable_needs_one_domain_to_take_it() {
    let (home, data) = installed(Platform::Launchd);
    let mut fake = Fake::failing_all(&[GUI_T, USER_T, GUI_DIS]);
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert_eq!(disable(&mut e, data.path()).unwrap(), Action::Disabled);
    let mut fake = Fake::failing_all(&[GUI_T, USER_T, GUI_DIS, USER_DIS]);
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    let err = disable(&mut e, data.path()).unwrap_err();
    assert_eq!(err.code, Code::ManagerFailed);
    assert!(!fake.calls.iter().any(|c| c.contains("bootout")));
}

/// Linux switches the unit off and on across a login (C52, #1523).
#[test]
fn systemd_disable_and_enable_switch_the_unit() {
    let (home, data) = installed(Platform::Systemd);
    // Off: switched off and stopped in one call, then waited for (C52, #1523).
    let mut fake = Fake::default().then(
        SD_SHOW,
        &[sd("loaded", "deactivating"), sd("loaded", "inactive")],
    );
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    assert_eq!(disable(&mut e, data.path()).unwrap(), Action::Disabled);
    assert_eq!(
        fake.calls,
        [
            "systemctl --user disable --now batonly-connector.service",
            SD_SHOW,
            "sleep 1",
            SD_SHOW,
        ]
    );
    // On: reloaded and checked as a start is, switched on, then started.
    let mut fake = Fake::default().then(SD_SHOW, &[sd("loaded", "inactive")]);
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    assert_eq!(enable(&mut e, data.path()).unwrap(), Action::Enabled);
    assert_eq!(
        fake.calls,
        [
            SD_RELOAD,
            SD_FRAGMENT,
            SD_ENABLE,
            SD_SHOW,
            "systemctl --user start batonly-connector.service"
        ]
    );
    // Running already: only switched on.
    let mut fake = Fake::default().then(SD_SHOW, &[sd("loaded", "active")]);
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    assert_eq!(enable(&mut e, data.path()).unwrap(), Action::AlreadyRunning);
    assert!(fake.calls.iter().any(|c| c == SD_ENABLE));
    assert!(!fake.calls.iter().any(|c| c.contains(" start ")));
}

/// A resume after an update leaves a unit the person switched off as it
/// is (C52): nothing reloaded, enabled or started.
#[test]
fn resume_on_systemd_leaves_a_switched_off_unit_off() {
    let (home, data) = installed(Platform::Systemd);
    let mut fake = Fake {
        outputs: vec![(SD_UNIT_FILE.into(), "UnitFileState=disabled\n".into())],
        ..Fake::default()
    };
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    assert_eq!(resume(&mut e, data.path()).unwrap(), Resumed::SwitchedOff);
    assert_eq!(fake.calls, [SD_UNIT_FILE]);
}

/// Marker and ownership rules are those of stop and start.
#[test]
fn disable_and_enable_refuse_a_missing_foreign_or_other_unit_and_run_nothing() {
    let data = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let unit = unit_path(Platform::Launchd, home.path(), None);
    let mut fake = Fake::default();
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    for op in [disable::<Fake>, enable::<Fake>] {
        assert_eq!(
            op(&mut e, data.path()).unwrap_err().code,
            Code::NotInstalled
        );
    }
    std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
    std::fs::write(&unit, "hand-written\n").unwrap();
    for op in [disable::<Fake>, enable::<Fake>] {
        assert_eq!(op(&mut e, data.path()).unwrap_err().code, Code::UnitForeign);
    }
    let other = ServiceSpec::new("/b/batonly".into(), "/other".into(), vec![]).unwrap();
    std::fs::write(&unit, other.render(Platform::Launchd)).unwrap();
    for op in [disable::<Fake>, enable::<Fake>] {
        assert_eq!(
            op(&mut e, data.path()).unwrap_err().code,
            Code::UnitOtherDataDir
        );
    }
    assert_eq!(fake.calls, Vec::<String>::new());
}

/// Enable clears the switch in both domains, then loads the job as start.
#[test]
fn launchd_enable_switches_on_and_starts() {
    let (home, data) = installed(Platform::Launchd);
    let mut fake = Fake::failing_all(&[GUI_T, USER_T]);
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert_eq!(enable(&mut e, data.path()).unwrap(), Action::Enabled);
    let pos = |c: &str| fake.calls.iter().position(|x| x.starts_with(c)).unwrap();
    assert!(pos(GUI_EN) < pos("launchctl bootstrap"));
    assert!(fake.calls.iter().any(|c| c == USER_EN));
    // Running already: the switch is cleared, nothing is loaded again.
    let mut fake = Fake::failing_all(&[USER_T]).then(GUI_T, &[(true, "\tstate = running\n")]);
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert_eq!(enable(&mut e, data.path()).unwrap(), Action::AlreadyRunning);
    assert!(fake.calls.iter().any(|c| c == GUI_EN));
    assert!(!fake.calls.iter().any(|c| c.contains("bootstrap")));
}

/// `print-disabled` text as launchd prints it, new and old forms.
#[test]
fn print_disabled_is_read_in_both_forms() {
    let new = "disabled services = {\n\t\"com.other\" => enabled\n\t\"ai.batonly.connector\" => disabled\n}\n";
    assert_eq!(parse_print_disabled(new, LAUNCHD_LABEL), Some(true));
    let on = new.replace("=> disabled", "=> enabled");
    assert_eq!(parse_print_disabled(&on, LAUNCHD_LABEL), Some(false));
    let old = "disabled services = {\n\t\"ai.batonly.connector\" = true;\n}\n"
        .replace(" = true;", " => true");
    assert_eq!(parse_print_disabled(&old, LAUNCHD_LABEL), Some(true));
    assert_eq!(parse_print_disabled("{\n}\n", LAUNCHD_LABEL), None);
    // A longer label is not ours.
    let near = "\t\"ai.batonly.connector.x\" => disabled\n";
    assert_eq!(parse_print_disabled(near, LAUNCHD_LABEL), None);
}

/// Off is told apart from stopped, by our switch or the person's in Login
/// Items (both are launchd's override); running wins; Linux never asks.
#[test]
fn state_tells_disabled_from_stopped() {
    let (home, data) = installed(Platform::Launchd);
    write_config(data.path(), OK_CFG);
    let off = "disabled services = {\n\t\"ai.batonly.connector\" => disabled\n}\n";
    let on = "disabled services = {\n\t\"ai.batonly.connector\" => enabled\n}\n";
    let run = |gui: &str, user_ok: bool, running: bool| {
        let mut fake = Fake::failing_all(if running { &[USER_T] } else { &[GUI_T, USER_T] });
        if running {
            fake.outputs
                .push((GUI_T.into(), "\tstate = running\n".into()));
        }
        fake.outputs.push((PD_GUI.into(), gui.into()));
        if !user_ok {
            fake.failing.push(PD_USER.into());
        }
        let mut e = env(Platform::Launchd, home.path(), &mut fake);
        state(&mut e, data.path()).unwrap()
    };
    assert_eq!(
        run(off, true, false),
        SetupState::Disabled { unit_problem: None }
    );
    assert_eq!(
        run(on, false, false),
        SetupState::Installed {
            running: false,
            unit_problem: None
        }
    );
    // Switched off while it still runs (Login Items, mid-session): it runs.
    assert_eq!(
        run(off, true, true),
        SetupState::Installed {
            running: true,
            unit_problem: None
        }
    );
    // An off switch is not an error even for a changed unit: both shown.
    let unit = unit_path(Platform::Launchd, home.path(), None);
    let good = std::fs::read_to_string(&unit).unwrap();
    std::fs::write(&unit, good.replace("<true/>", "<true/>\n")).unwrap();
    assert_eq!(
        run(off, true, false),
        SetupState::Disabled {
            unit_problem: Some(UnitProblem::Changed)
        }
    );
    assert_eq!(
        serde_json::to_value(SetupState::Disabled { unit_problem: None }).unwrap(),
        json!({"state": "disabled", "unit_problem": null})
    );
    // Linux (C52): the unit file's state tells a switched-off unit from a
    // stopped one; launchd is never asked.
    let (home, data) = installed(Platform::Systemd);
    write_config(data.path(), OK_CFG);
    let run_sd = |unit_file: &str, active: &str| {
        let mut fake = Fake::default();
        fake.outputs.push((SD_UNIT_FILE.into(), unit_file.into()));
        fake.outputs.push((
            "systemctl --user show".into(),
            format!("ActiveState={active}\n"),
        ));
        let mut e = env(Platform::Systemd, home.path(), &mut fake);
        let st = state(&mut e, data.path()).unwrap();
        assert!(!fake.calls.iter().any(|c| c.contains("print-disabled")));
        st
    };
    assert!(matches!(
        run_sd("UnitFileState=enabled\n", "inactive"),
        SetupState::Installed { running: false, .. }
    ));
    assert_eq!(
        run_sd("UnitFileState=disabled\n", "inactive"),
        SetupState::Disabled { unit_problem: None }
    );
    // Switched off by hand while it still runs: it runs.
    assert!(matches!(
        run_sd("UnitFileState=disabled\n", "active"),
        SetupState::Installed { running: true, .. }
    ));
}

/// G16: the Trash is the user's `.Trash` or a volume's `.Trashes`.
#[test]
fn in_trash_by_path() {
    let home = Path::new("/Users/b");
    assert!(in_trash(
        Path::new("/Users/b/.Trash/Batonly.app/Contents/MacOS/batonly"),
        home
    ));
    assert!(in_trash(
        Path::new("/Volumes/X/.Trashes/501/Batonly.app/Contents/MacOS/batonly"),
        home
    ));
    assert!(!in_trash(
        Path::new("/Applications/Batonly.app/Contents/MacOS/batonly"),
        home
    ));
    // Look-alikes are not the Trash.
    assert!(!in_trash(Path::new("/Users/b/.TrashX/batonly"), home));
    assert!(!in_trash(Path::new("/Users/c/.Trash/batonly"), home));
}

/// A unit written for `exe` in `home` (nothing run), on launchd; the data
/// folder.
fn install_for(home: &Path, data: &Path, exe: &Path) {
    let s = ServiceSpec::new(exe.to_owned(), data.to_owned(), vec![]).unwrap();
    let mut fake = Fake::default();
    let mut e = env(Platform::Launchd, home, &mut fake);
    install(&mut e, &s, true).unwrap();
}

/// G16: a connector whose program is in the Trash, and whose unit runs that
/// program, removes its own unit and boots the job out; a unit that runs
/// another program (a healthy install beside an old copy) is left alone.
#[test]
fn a_trashed_program_removes_its_own_launch_agent() {
    let home = tempfile::tempdir().unwrap();
    let trashed = home
        .path()
        .join(".Trash/Batonly.app/Contents/MacOS/batonly");
    let data = tempfile::tempdir().unwrap();
    install_for(
        home.path(),
        data.path(),
        Path::new("/Applications/Batonly.app/Contents/MacOS/batonly"),
    );
    let unit = unit_path(Platform::Launchd, home.path(), None);
    // The healthy install's unit runs another program: untouched (S-3).
    let mut fake = Fake::default();
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert!(leave_if_trashed(&mut e, data.path(), &trashed).unwrap());
    assert!(unit.exists());
    assert_eq!(fake.calls, Vec::<String>::new());
    // A unit that runs the trashed program: removed, switched off, booted out.
    install_for(home.path(), data.path(), &trashed);
    let mut fake = Fake::failing_all(&[USER_T]).then(GUI_T, &[(true, "\tstate = running\n")]);
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert!(leave_if_trashed(&mut e, data.path(), &trashed).unwrap());
    assert!(!unit.exists(), "the unit file is gone");
    assert!(
        fake.calls
            .iter()
            .any(|c| c.starts_with("launchctl disable"))
    );
    assert!(
        fake.calls
            .iter()
            .any(|c| c == "launchctl bootout gui/501/ai.batonly.connector")
    );
    // Not in the Trash: nothing run. Linux: no Trash guard.
    install_for(
        home.path(),
        data.path(),
        Path::new("/Applications/Batonly.app/Contents/MacOS/batonly"),
    );
    let mut fake = Fake::default();
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    let fine = Path::new("/Applications/Batonly.app/Contents/MacOS/batonly");
    assert!(!leave_if_trashed(&mut e, data.path(), fine).unwrap());
    assert_eq!(fake.calls, Vec::<String>::new());
    let (shome, sdata) = installed(Platform::Systemd);
    let mut fake = Fake::default();
    let mut e = env(Platform::Systemd, shome.path(), &mut fake);
    let t = shome.path().join(".Trash/batonly");
    assert!(!leave_if_trashed(&mut e, sdata.path(), &t).unwrap());
    assert_eq!(fake.calls, Vec::<String>::new());
}

/// G16: a unit the app wrote is bound to its program file. When the program
/// is gone, or another file stands at its path (the app was dragged away and
/// installed again), the unit is removed (switched off first) and the job
/// booted out. A unit set up from the terminal (no binding), one that runs
/// another program and one for another folder are left alone (R-2, S-3).
#[test]
fn a_unit_is_removed_when_its_program_is_not_the_bound_copy() {
    let apps = tempfile::tempdir().unwrap();
    let exe = apps.path().join("Batonly.app/Contents/MacOS/batonly");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::write(&exe, "x").unwrap();
    // The unit records the program's real path (a temp folder is a link on
    // macOS).
    let exe = exe.canonicalize().unwrap();
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let write = |bound: bool, program: &Path| {
        let mut spec =
            ServiceSpec::new(program.to_owned(), data.path().to_owned(), vec![]).unwrap();
        if bound {
            spec = spec.bound_when(true).unwrap();
        }
        let mut fake = Fake::default();
        let mut e = env(Platform::Launchd, home.path(), &mut fake);
        install(&mut e, &spec, true).unwrap();
    };
    let unit = unit_path(Platform::Launchd, home.path(), None);
    // Set up from the terminal: never touched, whatever happens to the file.
    write(false, &exe);
    std::fs::remove_file(&exe).unwrap();
    let mut fake = Fake::default();
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert!(!leave_if_unbound(&mut e, data.path(), &exe).unwrap());
    assert!(unit.exists());
    assert_eq!(fake.calls, Vec::<String>::new());
    // The app's unit, program still the same file: nothing happens.
    std::fs::write(&exe, "x").unwrap();
    write(true, &exe);
    let id = program_identity(&exe).unwrap();
    assert!(program_is_bound(&exe, &id));
    let mut fake = Fake::default();
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert!(!leave_if_unbound(&mut e, data.path(), &exe).unwrap());
    assert!(unit.exists());
    // Another file at the same path (installed again): not the bound copy.
    let fresh = exe.with_file_name("batonly.new");
    std::fs::write(&fresh, "y").unwrap();
    std::fs::rename(&fresh, &exe).unwrap();
    assert!(!program_is_bound(&exe, &id));
    // A unit that runs another program, or is for another folder: left.
    let other = apps.path().join("Other.app/Contents/MacOS/batonly");
    let mut fake = Fake::default();
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert!(!leave_if_unbound(&mut e, data.path(), &other).unwrap());
    let elsewhere = tempfile::tempdir().unwrap();
    assert!(!leave_if_unbound(&mut e, elsewhere.path(), &exe).unwrap());
    assert!(unit.exists());
    // Its own unit: switched off first, the file removed, the job booted out.
    let mut fake = Fake::failing_all(&[USER_T]).then(GUI_T, &[(true, "\tstate = running\n")]);
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert!(leave_if_unbound(&mut e, data.path(), &exe).unwrap());
    assert!(!unit.exists());
    let at = |p: &str| fake.calls.iter().position(|c| c.starts_with(p)).unwrap();
    assert!(at("launchctl disable") < at("launchctl bootout gui/501"));
    // The bundle gone altogether is the same.
    std::fs::remove_dir_all(apps.path().join("Batonly.app")).unwrap();
    assert!(!program_is_bound(&exe, &id));
    // Linux: no such check.
    let (shome, sdata) = installed(Platform::Systemd);
    let mut fake = Fake::default();
    let mut e = env(Platform::Systemd, shome.path(), &mut fake);
    assert!(!leave_if_unbound(&mut e, sdata.path(), Path::new("/gone/batonly")).unwrap());
    assert_eq!(fake.calls, Vec::<String>::new());
}

/// The app bundle holding a program, by path.
#[test]
fn the_app_bundle_of_a_program() {
    assert_eq!(
        app_bundle_of(Path::new(
            "/Applications/Batonly.app/Contents/MacOS/batonly"
        )),
        Some(PathBuf::from("/Applications/Batonly.app"))
    );
    assert_eq!(app_bundle_of(Path::new("/opt/homebrew/bin/batonly")), None);
}

/// G16 (T-2): the binding is written only where it is wanted (macOS): a spec
/// for Linux or Windows carries no `BATONLY_BOUND_PROGRAM`, so no connector
/// there ever refuses to start because of it; where wanted it records the
/// program's real path and an identity that does not use the device number
/// (T-3, T-12).
#[test]
fn the_binding_is_written_only_where_wanted_and_without_the_device_number() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    std::fs::write(&real, "program").unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let data = tempfile::tempdir().unwrap();
    let spec = ServiceSpec::new(link.clone(), data.path().to_owned(), vec![]).unwrap();
    let off = spec.clone().bound_when(false).unwrap();
    assert_eq!(off.exe, link, "nothing changed");
    assert!(!off.render(Platform::Systemd).contains(BOUND_ENV));
    assert!(!off.render(Platform::Launchd).contains(BOUND_ENV));
    let on = spec.bound_when(true).unwrap();
    assert_eq!(on.exe, real.canonicalize().unwrap(), "the real path");
    let text = on.render(Platform::Launchd);
    assert!(text.contains(BOUND_ENV));
    let id = program_identity(&real).unwrap();
    assert!(text.contains(&id));
    // inode:size:mtime, no device number.
    assert_eq!(id.split(':').count(), 3);
}

/// G16 (T-6): the removal looks at the binding again under the lock: a unit
/// written anew for another copy since is not the one removed.
#[test]
fn a_removal_for_an_old_binding_leaves_a_unit_bound_to_another_copy() {
    let apps = tempfile::tempdir().unwrap();
    let exe = apps.path().join("Batonly.app/Contents/MacOS/batonly");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::write(&exe, "x").unwrap();
    let exe = exe.canonicalize().unwrap();
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let spec = ServiceSpec::new(exe.clone(), data.path().to_owned(), vec![])
        .unwrap()
        .bound_when(true)
        .unwrap();
    let mut fake = Fake::default();
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    install(&mut e, &spec, true).unwrap();
    let unit = unit_path(Platform::Launchd, home.path(), None);
    let mut fake = Fake::default();
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert!(!remove_own_unit(&mut e, data.path(), &exe, Some("1:1:1"), "t").unwrap());
    assert!(unit.exists());
    assert_eq!(fake.calls, Vec::<String>::new());
}

/// G10b: `unload` takes the job out of launchd and leaves the unit file; a
/// unit that is not ours is refused; Linux does nothing.
#[test]
fn unload_boots_the_job_out_and_keeps_the_unit() {
    let (home, data) = installed(Platform::Launchd);
    let unit = unit_path(Platform::Launchd, home.path(), None);
    let mut fake = Fake::failing_all(&[USER_T]).then(GUI_T, &[(true, "\tstate = waiting\n")]);
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    unload(&mut e, data.path()).unwrap();
    assert!(unit.exists());
    assert!(
        fake.calls
            .iter()
            .any(|c| c == "launchctl bootout gui/501/ai.batonly.connector")
    );
    let (shome, sdata) = installed(Platform::Systemd);
    let mut fake = Fake::default();
    let mut e = env(Platform::Systemd, shome.path(), &mut fake);
    unload(&mut e, sdata.path()).unwrap();
    assert_eq!(fake.calls, Vec::<String>::new());
}

const PD: &str = "launchctl print-disabled gui/501";
const SW_OFF: &str = "\t\"ai.batonly.connector\" => disabled\n";

/// G10b (B-1): `resume` waits until the old job is gone before it loads
/// the unit, and runs no `enable`.
#[test]
fn resume_waits_for_the_old_job_to_be_gone_then_loads() {
    let (home, data) = installed(Platform::Launchd);
    let mut fake = Fake::failing_all(&[USER_T, "launchctl bootout"]).then(
        GUI_T,
        &[
            (true, "\tstate = running\n"),
            (true, "\tstate = running\n"),
            (false, ""),
        ],
    );
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert_eq!(resume(&mut e, data.path()).unwrap(), Resumed::Started);
    let at = |p: &str| fake.calls.iter().position(|c| c.starts_with(p));
    assert!(at("launchctl bootout").unwrap() < at("launchctl bootstrap").unwrap());
    assert!(at("launchctl enable").is_none());
    assert!(at("sleep 1").is_some(), "it waited for the job");
}

/// G10b (N-3): on Linux `resume` reloads, checks the unit file and starts it;
/// it never runs `enable`.
#[test]
fn resume_on_systemd_reloads_checks_and_starts_without_enable() {
    let (home, data) = installed(Platform::Systemd);
    let u = unit_path(Platform::Systemd, home.path(), None)
        .to_string_lossy()
        .into_owned();
    let mut fake = Fake {
        outputs: vec![(
            SD_FRAGMENT.into(),
            format!("FragmentPath={u}\nDropInPaths=\n"),
        )],
        ..Fake::default()
    };
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    assert_eq!(resume(&mut e, data.path()).unwrap(), Resumed::Started);
    let at = |p: &str| fake.calls.iter().position(|c| c.starts_with(p));
    assert!(at(SD_RELOAD).unwrap() < at("systemctl --user start").unwrap());
    // The unit file is looked at between the two (#1265 F-2).
    assert!(at(SD_RELOAD).unwrap() < at(SD_FRAGMENT).unwrap());
    assert!(at(SD_FRAGMENT).unwrap() < at("systemctl --user start").unwrap());
    assert!(at("systemctl --user enable").is_none());
}

/// #1265 F-2: a drop-in beside the unit stops `resume` before the start.
#[test]
fn resume_on_systemd_refuses_a_drop_in_and_starts_nothing() {
    let (home, data) = installed(Platform::Systemd);
    let u = unit_path(Platform::Systemd, home.path(), None)
        .to_string_lossy()
        .into_owned();
    let mut fake = Fake {
        outputs: vec![(
            SD_FRAGMENT.into(),
            format!("FragmentPath={u}\nDropInPaths=/elsewhere/override.conf\n"),
        )],
        ..Fake::default()
    };
    let mut e = env(Platform::Systemd, home.path(), &mut fake);
    let err = resume(&mut e, data.path()).unwrap_err();
    assert_eq!(err.code, Code::UnitUnsafe, "{err:?}");
    assert_eq!(err.params["problem"], "drop_in", "{err:?}");
    assert!(
        !fake
            .calls
            .iter()
            .any(|c| c.starts_with("systemctl --user start")),
        "{:?}",
        fake.calls
    );
}

/// G10b (N-3): a second process holding the service lock gives
/// `service_busy` from `resume` too, and nothing is run.
#[test]
fn resume_with_the_service_lock_held_gives_service_busy() {
    let (home, data) = installed(Platform::Launchd);
    let lock = lock_path(data.path());
    let other = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock)
        .unwrap();
    lock_service_file_for_test(&other);
    let mut fake = Fake {
        no_real_wait: true,
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    let err = resume(&mut e, data.path()).unwrap_err();
    assert_eq!(
        (err.code, &err.params),
        (Code::Busy, &json!({"path": lock.to_string_lossy()}))
    );
    assert!(fake.calls.iter().all(|c| c == "sleep 0"));
}

/// #1208 N-3b / #1265 F-1: a switch that cannot be read ends `resume` with
/// nothing loaded; one that answers with an error is read as "not switched
/// off", and even then nothing is enabled.
#[test]
fn resume_with_a_switch_that_cannot_be_read_enables_nothing() {
    let (home, data) = installed(Platform::Launchd);
    let mut fake = Fake {
        unrunnable: vec!["launchctl print-disabled".to_owned()],
        ..Fake::default()
    };
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert!(resume(&mut e, data.path()).is_err());
    let ran = |fake: &Fake, p: &str| fake.calls.iter().any(|c| c.starts_with(p));
    assert!(!ran(&fake, "launchctl bootstrap"), "{:?}", fake.calls);
    assert!(!ran(&fake, "launchctl enable"), "{:?}", fake.calls);

    let mut fake = Fake::failing_all(&[
        "launchctl print-disabled",
        GUI_T,
        USER_T,
        "launchctl bootout",
    ]);
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert_eq!(resume(&mut e, data.path()).unwrap(), Resumed::Started);
    assert!(!ran(&fake, "launchctl enable"), "{:?}", fake.calls);
}

/// G10b (B-1): a job still loaded after the wait is an error, nothing is
/// loaded.
#[test]
fn resume_with_a_job_that_never_ends_is_an_error() {
    let (home, data) = installed(Platform::Launchd);
    let mut fake = Fake::failing_all(&[USER_T, "launchctl bootout"]);
    fake.outputs
        .push((GUI_T.into(), "\tstate = running\n".into()));
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    let err = resume(&mut e, data.path()).unwrap_err();
    assert_eq!(err.code, Code::ManagerFailed);
    assert!(
        !fake
            .calls
            .iter()
            .any(|c| c.starts_with("launchctl bootstrap"))
    );
}

/// G10b (S-1): enabled or switched off, loaded or not: a switch that is off
/// is left off and nothing is run beyond looking; no state runs `enable`.
#[test]
fn resume_follows_the_switch_and_never_enables() {
    for (off, loaded) in [(false, false), (false, true), (true, false), (true, true)] {
        let (home, data) = installed(Platform::Launchd);
        let mut fake = if loaded {
            Fake::failing_all(&[USER_T]).then(GUI_T, &[(true, "\tstate = running\n"), (false, "")])
        } else {
            Fake::failing_all(&[GUI_T, USER_T])
        };
        if off {
            fake.outputs.push((PD.into(), SW_OFF.into()));
        }
        let mut e = env(Platform::Launchd, home.path(), &mut fake);
        let got = resume(&mut e, data.path()).unwrap();
        assert_eq!(got == Resumed::SwitchedOff, off, "{off} {loaded}");
        assert_eq!(
            fake.calls
                .iter()
                .any(|c| c.starts_with("launchctl bootstrap")),
            !off
        );
        assert!(!fake.calls.iter().any(|c| c.starts_with("launchctl enable")));
        if off {
            assert!(
                !fake
                    .calls
                    .iter()
                    .any(|c| c.starts_with("launchctl bootout"))
            );
        }
    }
}

/// G10b (N-b): `unload` refuses a unit that is not ours (nothing run), and
/// reports a `bootout` that failed.
#[test]
fn unload_refuses_a_foreign_unit_and_reports_a_failed_bootout() {
    let (home, data) = installed(Platform::Launchd);
    let unit = unit_path(Platform::Launchd, home.path(), None);
    let mut fake = Fake::failing_all(&[USER_T, "launchctl bootout"]);
    fake.outputs
        .push((GUI_T.into(), "\tstate = waiting\n".into()));
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert!(
        unload(&mut e, data.path()).is_err(),
        "a failed bootout is an error"
    );
    std::fs::write(&unit, "not ours\n").unwrap();
    let mut fake = Fake::default();
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    assert!(unload(&mut e, data.path()).is_err());
    assert!(fake.calls.is_empty(), "{:?}", fake.calls);
}

/// G3: with a key file the service needs no `--env` and its unit carries
/// no key: `key_env_of` finds nothing, `spec_for` takes no variable.
#[test]
fn a_model_key_file_needs_no_env_in_the_service() {
    let cfg = daemon::ConnectorConfig::parse(
        "[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\napi_key_file = \"/k/key\"\napi_key_env = \"MY_KEY\"\n[[agents]]\nid = \"a\"\n",
    )
    .unwrap();
    assert_eq!(key_env_of(&cfg), None);
    // Both set: the file wins, so no `--env` is demanded (the variable
    // alone would be `model_key_needed`, above).
    let data = tempfile::tempdir().unwrap();
    write_config(
        data.path(),
        "[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\napi_key_file = \"/k/key\"\napi_key_env = \"MY_KEY\"\n[[agents]]\nid = \"a\"\n",
    );
    let spec = spec_of(data.path(), &[]).unwrap();
    assert!(
        spec.env.iter().all(|(k, _)| k != "MY_KEY"),
        "no key variable in the unit"
    );
}

/// G3b: a unit that still sets the model key's variable although the config
/// now reads the key from a file is found (names only), and `--env` for that
/// variable warns at install.
#[test]
fn a_model_key_variable_left_in_the_unit_is_found_and_env_for_it_warns() {
    let d = tempfile::tempdir().unwrap();
    write_config(
        d.path(),
        "[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\napi_key_file = \"/k/key\"\napi_key_env = \"MY_KEY\"\n[[agents]]\nid = \"a\"\n",
    );
    let unit = unit_text(d.path(), &["MY_KEY"]);
    let unit = unit.as_str();
    assert_eq!(
        model_vars_in_unit(unit, d.path()),
        vec!["MY_KEY".to_owned()]
    );
    assert_eq!(
        model_vars_in_unit(&unit_text(d.path(), &[]), d.path()).len(),
        0
    );
    // Install with `--env MY_KEY`: it works (the library does not refuse) and warns.
    let mut warnings = Vec::new();
    // (The variable is not set here, so the install then fails; the warning
    // comes first, as the starter's does.)
    let _ = spec_for(
        d.path(),
        Path::new("/b/batonly"),
        &["MY_KEY".to_owned()],
        &mut warnings,
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("--env MY_KEY copies the model key")),
        "{warnings:?}"
    );
    assert!(!warnings.iter().any(|w| w.contains("secret-value")));
    // Without `--env` there is nothing to warn about; without a file the
    // variable is the source and the unit is right to carry it.
    let mut none = Vec::new();
    spec_for(d.path(), Path::new("/b/batonly"), &[], &mut none).unwrap();
    assert!(none.iter().all(|w| !w.contains("model key")), "{none:?}");
    write_config(
        d.path(),
        "[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\napi_key_env = \"MY_KEY\"\n[[agents]]\nid = \"a\"\n",
    );
    assert_eq!(model_vars_in_unit(unit, d.path()).len(), 0);
}

/// G3b review: the app's key setup removes the `api_key_env` line, so an
/// older unit that copied the documented variable is still found by its name.
#[test]
fn an_old_unit_with_the_documented_model_variable_is_found_after_the_env_line_is_gone() {
    let d = tempfile::tempdir().unwrap();
    write_config(
        d.path(),
        "[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\napi_key_file = \"/k/key\"\n[[agents]]\nid = \"a\"\n",
    );
    let unit = unit_text(d.path(), &["OPENROUTER_API_KEY"]);
    assert_eq!(
        model_vars_in_unit(&unit, d.path()),
        vec!["OPENROUTER_API_KEY".to_owned()]
    );
    assert_eq!(
        model_vars_in_unit(&unit_text(d.path(), &[]), d.path()).len(),
        0
    );
    // Typed out of habit with only the file named: warned, not silent.
    let cfg = daemon::ConnectorConfig::load(&daemon::config_path(d.path())).unwrap();
    assert!(model_env_warning(&cfg, &["OPENROUTER_API_KEY".to_owned()]).is_some());
    assert!(model_env_warning(&cfg, &["OTHER".to_owned()]).is_none());
}

/// G3b security review B1 / B1-R: the exact sequence of the app: an old unit
/// holds the key under some variable, then the key is saved to a file (the
/// config gets `api_key_file`; the variable's line stays, or is gone when the
/// config was edited by hand and the name is the documented one): status,
/// enable, start and restart still find and refuse the key.
#[test]
fn an_old_unit_with_the_key_is_refused_after_the_key_is_saved_to_a_file() {
    for (var, keep_line) in [
        ("OPENROUTER_API_KEY", true),
        ("OPENROUTER_API_KEY", false),
        ("MY_LLM_KEY", true),
    ] {
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let cfg = |tail: &str| {
            format!(
                "[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\n{tail}[[agents]]\nid = \"a\"\n"
            )
        };
        let env_line = format!("api_key_env = \"{var}\"\n");
        write_config(data.path(), &cfg(&env_line));
        let s = ServiceSpec::new(
            "/b/batonly".into(),
            data.path().to_owned(),
            vec![(var.into(), "distinctive-secret-value".into())],
        )
        .unwrap();
        let mut fake = Fake::failing_all(&[GUI_T, USER_T]);
        let mut e = env(Platform::Launchd, home.path(), &mut fake);
        install(&mut e, &s, true).unwrap();
        // What `share_key_save` does to the config: the file is named beside
        // the variable's line (or, edited by hand, instead of it).
        let after = if keep_line {
            format!("{env_line}api_key_file = \"/k/key\"\n")
        } else {
            "api_key_file = \"/k/key\"\n".to_owned()
        };
        write_config(data.path(), &cfg(&after));
        fake.calls.clear();
        let mut e = env(Platform::Launchd, home.path(), &mut fake);
        assert_eq!(
            status(&mut e).unwrap().model_key_in_unit,
            vec![var.to_owned()]
        );
        assert!(model_key_in_installed_unit(
            Platform::Launchd,
            home.path(),
            None,
            data.path()
        ));
        // Another folder's unit is not this folder's.
        assert!(!model_key_in_installed_unit(
            Platform::Launchd,
            home.path(),
            None,
            home.path()
        ));
        for r in [
            enable(&mut e, data.path()),
            start(&mut e, data.path()),
            restart(&mut e, data.path()),
        ] {
            let err = r.unwrap_err();
            assert_eq!(err.code, Code::UnitUnsafe, "{var}");
            assert_eq!(err.params["problem"], "model_key_in_unit");
            assert!(!err.to_string().contains("distinctive-secret-value"));
        }
        assert!(
            !fake.calls.iter().any(|c| c.contains("bootstrap")
                || c.contains("enable")
                || c.contains("kickstart")),
            "{:?}",
            fake.calls
        );
        // A plain install writes the unit afresh without the key; then it loads.
        let clean = ServiceSpec::new("/b/batonly".into(), data.path().to_owned(), vec![]).unwrap();
        let mut e = env(Platform::Launchd, home.path(), &mut fake);
        install(&mut e, &clean, true).unwrap();
        assert_eq!(status(&mut e).unwrap().model_key_in_unit.len(), 0);
        assert!(!model_key_in_installed_unit(
            Platform::Launchd,
            home.path(),
            None,
            data.path()
        ));
    }
}

/// S-2: a unit that carries the marker but is not in the shape `install`
/// writes is refused as changed, and the key in it is still named.
#[test]
fn a_unit_not_in_the_written_shape_still_names_the_key() {
    let d = tempfile::tempdir().unwrap();
    write_config(
        d.path(),
        "[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\napi_key_file = \"/k/key\"\n[[agents]]\nid = \"a\"\n",
    );
    let odd = unit_text(d.path(), &["OPENROUTER_API_KEY"])
        .replace("<key>EnvironmentVariables</key>", "<key>Env</key>");
    assert_eq!(
        model_vars_in_unit(&odd, d.path()),
        vec!["OPENROUTER_API_KEY".to_owned()]
    );
    let none =
        unit_text(d.path(), &[]).replace("<key>EnvironmentVariables</key>", "<key>Env</key>");
    assert_eq!(model_vars_in_unit(&none, d.path()).len(), 0);
    let odd_systemd =
        unit_text_systemd(d.path(), &["OPENROUTER_API_KEY"]).replace("ExecStart=", "ExecStart =");
    assert_eq!(
        model_vars_in_unit(&odd_systemd, d.path()),
        vec!["OPENROUTER_API_KEY".to_owned()]
    );
}

/// N-e: a variable every unit sets is never a model key's name.
#[test]
fn a_reserved_name_as_the_key_variable_does_not_refuse_every_unit() {
    let d = tempfile::tempdir().unwrap();
    write_config(
        d.path(),
        "[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\napi_key_file = \"/k/key\"\napi_key_env = \"BATONLY_DATA_DIR\"\n[[agents]]\nid = \"a\"\n",
    );
    assert_eq!(
        model_vars_in_unit(&unit_text(d.path(), &[]), d.path()).len(),
        0
    );
}

/// F2: a name that is part of the unit's text but is not a variable it sets
/// (`KeepAlive` is in every launchd unit) finds nothing, and an empty or
/// malformed name never matches.
#[test]
fn the_unit_check_compares_names_not_text() {
    let d = tempfile::tempdir().unwrap();
    for name in ["KeepAlive", "", "BATONLY_DATA_DIR=x", "PATH"] {
        write_config(
            d.path(),
            &format!(
                "[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\napi_key_file = \"/k/key\"\napi_key_env = \"{name}\"\n[[agents]]\nid = \"a\"\n"
            ),
        );
        for unit in [unit_text(d.path(), &[]), unit_text_systemd(d.path(), &[])] {
            assert_eq!(model_vars_in_unit(&unit, d.path()).len(), 0, "{name:?}");
        }
    }
}

/// F3: an OpenClaw config with per-requester copies reads the same model key,
/// so the same guard applies.
#[test]
fn the_model_key_guard_also_covers_openclaw_copies() {
    let d = tempfile::tempdir().unwrap();
    write_config(
        d.path(),
        "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:1\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\napi_key_file = \"/k/key\"\n[[agents]]\nid = \"a\"\nisolation = \"per_requester\"\n",
    );
    let cfg = match daemon::ConnectorConfig::load(&daemon::config_path(d.path())) {
        Ok(c) => c,
        Err(e) => panic!("the config loads: {e}"),
    };
    assert_eq!(
        model_vars_in_unit(&unit_text(d.path(), &["OPENROUTER_API_KEY"]), d.path()),
        vec!["OPENROUTER_API_KEY".to_owned()]
    );
    assert!(model_env_warning(&cfg, &["OPENROUTER_API_KEY".to_owned()]).is_some());
}

/// A unit as `install` writes it for `data_dir`, setting the given variables.
fn unit_text(data_dir: &Path, vars: &[&str]) -> String {
    spec_with(data_dir, vars).launchd_plist()
}

fn unit_text_systemd(data_dir: &Path, vars: &[&str]) -> String {
    spec_with(data_dir, vars).systemd_unit()
}

fn spec_with(data_dir: &Path, vars: &[&str]) -> ServiceSpec {
    ServiceSpec::new(
        "/b/batonly".into(),
        data_dir.to_owned(),
        vars.iter()
            .map(|v| ((*v).into(), "secret-value".into()))
            .collect(),
    )
    .unwrap()
}

/// G3b: an old unit that still holds the model key's variable (the key in
/// clear) is not loaded by start, restart or enable once the config reads the
/// key from a file: nothing is run, and the answer names the problem, not the
/// value.
#[test]
fn an_old_unit_holding_the_model_key_is_not_loaded_again() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let cfg_file = |file: bool| {
        format!(
            "[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\n{}api_key_env = \"MY_KEY\"\n[[agents]]\nid = \"a\"\n",
            if file {
                "api_key_file = \"/k/key\"\n"
            } else {
                ""
            }
        )
    };
    // Installed while the variable was the source.
    write_config(data.path(), &cfg_file(false));
    let s = ServiceSpec::new(
        "/b/batonly".into(),
        data.path().to_owned(),
        vec![("MY_KEY".into(), "distinctive-secret-value".into())],
    )
    .unwrap();
    let mut fake = Fake::failing_all(&[GUI_T, USER_T]);
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    install(&mut e, &s, true).unwrap();
    // Still loadable while the variable is the source.
    assert_eq!(
        enable(&mut e, data.path()).map_err(|e| e.code).err(),
        None::<Code>
    );
    // Moved to the file without installing again.
    write_config(data.path(), &cfg_file(true));
    fake.calls.clear();
    let mut e = env(Platform::Launchd, home.path(), &mut fake);
    for r in [enable(&mut e, data.path()), start(&mut e, data.path())] {
        let err = r.unwrap_err();
        assert_eq!(err.code, Code::UnitUnsafe);
        assert_eq!(err.params["problem"], "model_key_in_unit");
        assert!(!err.to_string().contains("distinctive-secret-value"));
        assert!(!err.params.to_string().contains("distinctive-secret-value"));
    }
    assert!(
        !fake
            .calls
            .iter()
            .any(|c| c.contains("bootstrap") || c.contains("enable")),
        "{:?}",
        fake.calls
    );
}
