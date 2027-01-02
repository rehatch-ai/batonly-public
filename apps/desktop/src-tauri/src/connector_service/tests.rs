//! The connector's service from the window (#387 G3). Every test is named
//! `connector_service_*`. No real service manager: the library's own seam,
//! a [`Runner`] that records the commands and answers from a script, with
//! the unit in a temporary home; no process is signalled.

use std::collections::VecDeque;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::{Arc, Mutex};

use batonly_connector::daemon;
use batonly_connector::discovery;
use batonly_connector::service::{Cmd, CmdOutput, Env, Platform, Runner, ServiceSpec};

use super::*;

const GUI_T: &str = "launchctl print gui/501/ai.batonly.connector";
const USER_T: &str = "launchctl print user/501/ai.batonly.connector";
const OK_CFG: &str = "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:18789\"\n[[agents]]\nid = \"a\"\n";

#[derive(Default)]
struct Inner {
    calls: Vec<String>,
    /// Commands (by text prefix) that fail once the script is used up.
    failing: Vec<String>,
    /// Output for a command, by its text prefix.
    outputs: Vec<(String, String)>,
    /// Answers for an exact command, used up in order first.
    script: Vec<(String, VecDeque<(bool, String)>)>,
    /// Commands (by text prefix) the runner cannot even run (an error, not a
    /// failing answer).
    unrunnable: Vec<String>,
    /// What the Windows operations are told about the connector, which they
    /// ask the runner for.
    connector_runs: bool,
    /// The polite stop is taken but the connector goes on.
    ignores_stop: bool,
    /// Running the sign-in task brings a connector up.
    run_starts: bool,
}

/// A service manager that records every command and answers from a
/// script (uid 501).
#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Inner>>);

impl Fake {
    fn failing(cmds: &[&str]) -> Self {
        let f = Self::default();
        f.0.lock().unwrap().failing = cmds.iter().map(|c| (*c).to_owned()).collect();
        f
    }

    fn output(self, prefix: &str, text: &str) -> Self {
        self.0
            .lock()
            .unwrap()
            .outputs
            .push((prefix.to_owned(), text.to_owned()));
        self
    }

    /// Commands that start with `prefix` cannot be run at all.
    fn unrunnable(self, prefix: &str) -> Self {
        self.0.lock().unwrap().unrunnable.push(prefix.to_owned());
        self
    }

    fn then(self, cmd: &str, answers: &[(bool, &str)]) -> Self {
        self.0.lock().unwrap().script.push((
            cmd.to_owned(),
            answers.iter().map(|(o, t)| (*o, (*t).to_owned())).collect(),
        ));
        self
    }

    fn calls(&self) -> Vec<String> {
        self.0.lock().unwrap().calls.clone()
    }

    fn ran(&self, prefix: &str) -> bool {
        self.calls().iter().any(|c| c.starts_with(prefix))
    }
}

impl Runner for Fake {
    fn uid(&mut self) -> Result<u32, String> {
        Ok(501)
    }

    fn sleep(&mut self, d: Duration) {
        // The service lock's 100 ms waits are waited for real, as in the
        // connector's own service tests (#1092, #1115): a wait that takes no
        // time turns a lock held for a moment into Busy. They are the only
        // waits under a second the product asks the runner for; a new short
        // one would be waited for real here too. The holder is inferred, not
        // observed, to be a parallel test's child between its fork and its
        // exec (each test has its own folder and the lock file is
        // close-on-exec; with real waits, container runs went from 1 Busy in
        // 15 to 0 in 30). Longer waits (the service's polls) take no time.
        if d < Duration::from_secs(1) {
            std::thread::sleep(d);
        }
    }

    fn user(&mut self) -> Result<String, String> {
        Ok("S-1-5-21-1-2-3-1001".to_owned())
    }

    /// The program and its folder are the person's own.
    fn owner(&mut self, _: &Path) -> Result<String, String> {
        self.user()
    }

    fn connector_running(&mut self, _: &Path) -> bool {
        self.0.lock().unwrap().connector_runs
    }

    fn polite_stop(&mut self, _: &Path) -> bool {
        let mut f = self.0.lock().unwrap();
        f.calls.push("polite stop".to_owned());
        f.connector_runs = f.ignores_stop;
        true
    }

    fn run(&mut self, cmd: &Cmd) -> Result<CmdOutput, String> {
        let text = cmd.to_string();
        let mut f = self.0.lock().unwrap();
        f.calls.push(text.clone());
        if f.run_starts && text.starts_with("schtasks /Run") {
            f.connector_runs = true;
        }
        if f.unrunnable.iter().any(|p| text.starts_with(p.as_str())) {
            return Err("the command could not be run".to_owned());
        }
        if let Some((_, q)) = f.script.iter_mut().find(|(c, _)| *c == text)
            && let Some((ok, t)) = q.pop_front()
        {
            return Ok(CmdOutput { ok, text: t });
        }
        let out = f
            .outputs
            .iter()
            .find(|(p, _)| text.starts_with(p.as_str()))
            .map(|(_, o)| o.clone())
            .unwrap_or_default();
        Ok(CmdOutput {
            ok: !f.failing.iter().any(|p| text.starts_with(p.as_str())),
            text: out,
        })
    }
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

fn write_config(data: &Path) {
    let c = daemon::config_path(data);
    std::fs::create_dir_all(c.parent().unwrap()).unwrap();
    std::fs::write(c, OK_CFG).unwrap();
}

/// A temporary home and a set-up data folder, found as running or not.
struct World {
    home: tempfile::TempDir,
    data: tempfile::TempDir,
    programs: tempfile::TempDir,
}

impl World {
    fn new() -> Self {
        let w = Self {
            home: tempfile::tempdir().unwrap(),
            data: tempfile::tempdir().unwrap(),
            programs: tempfile::tempdir().unwrap(),
        };
        write_config(&w.dir());
        w
    }

    fn dir(&self) -> PathBuf {
        std::path::absolute(self.data.path()).unwrap()
    }

    fn unit(&self) -> PathBuf {
        service::unit_path(Platform::Launchd, self.home.path(), None)
    }

    /// The unit as `batonly connector service install --no-start` writes
    /// it (nothing run).
    fn install_unit(&self) {
        let spec = ServiceSpec::new("/b/batonly".into(), self.dir(), vec![]).unwrap();
        let mut fake = Fake::default();
        let mut e = Env {
            platform: Platform::Launchd,
            home: self.home.path().to_owned(),
            xdg_config_home: None,
            runner: &mut fake,
            log: Vec::new(),
        };
        service::install(&mut e, &spec, true).unwrap();
        assert_eq!(fake.calls(), Vec::<String>::new());
    }

    /// A `batonly` program where install looks.
    fn program(&self) -> PathBuf {
        let p = self.programs.path().join("batonly");
        std::fs::write(&p, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    fn host(&self, fake: &Fake, running: bool) -> Host<Fake> {
        let dir = self.dir();
        Host {
            platform: Ok(Platform::Launchd),
            home: Some(self.home.path().to_owned()),
            xdg_config_home: None,
            runner: fake.clone(),
            locate: Arc::new(move || {
                Ok(Found {
                    dir: dir.clone(),
                    set_up: true,
                    running,
                    source: Source::Default,
                    notes: Vec::new(),
                })
            }),
            program_dirs: vec![self.programs.path().to_owned()],
        }
    }
}

fn found(set_up: bool, running: bool) -> Found {
    Found {
        dir: PathBuf::from("/d"),
        set_up,
        running,
        source: Source::InstalledUnit,
        notes: vec![Coded {
            code: discovery::UNIT_DIR_NOT_RUNNING,
            params: Map::new(),
        }],
    }
}

fn installed(running: bool, unit_problem: Option<UnitProblem>) -> SetupState {
    SetupState::Installed {
        running,
        unit_problem,
    }
}

/// A stand-in system dialog: keeps each question and answers `a`.
fn dialog(
    a: Answer,
    asked: &Arc<Mutex<Vec<Question>>>,
) -> impl FnOnce(Question) -> std::future::Ready<Answer> + use<> {
    let asked = Arc::clone(asked);
    move |q| {
        asked.lock().unwrap().push(q);
        std::future::ready(a)
    }
}

/// § 5.7 steps 1 and 2: each D4 state, with the lookup's source and notes,
/// and when the socket is tried instead.
#[test]
fn connector_service_plan_maps_each_d4_state() {
    let done = |p: Plan| match p {
        Plan::Done(s) => s,
        Plan::Probe(s) => panic!("probed: {s:?}"),
    };
    // Not set up: step 2 is not asked.
    let st = done(plan(Ok(found(false, false)), |_| panic!("asked")));
    assert_eq!(st.state, State::NotSetUp);
    assert_eq!((st.setup, st.source), (None, Some(Source::InstalledUnit)));
    assert_eq!(st.notes[0].code, discovery::UNIT_DIR_NOT_RUNNING);

    // Step 2's states, not running.
    for (setup, want) in [
        (SetupState::NotSetUp, State::NotSetUp),
        (SetupState::NoService, State::NoService),
        (
            SetupState::NotInstalled {
                reason: NotInstalledReason::Absent,
            },
            State::NotInstalled {
                reason: NotInstalledReason::Absent,
            },
        ),
        (
            SetupState::NotInstalled {
                reason: NotInstalledReason::Foreign,
            },
            State::NotInstalled {
                reason: NotInstalledReason::Foreign,
            },
        ),
        (
            SetupState::NotInstalled {
                reason: NotInstalledReason::OtherDataDir,
            },
            State::NotInstalled {
                reason: NotInstalledReason::OtherDataDir,
            },
        ),
        (
            installed(false, None),
            State::InstalledStopped {
                unit_problem: None,
                last_exit: Some("78".into()),
            },
        ),
        (
            installed(false, Some(UnitProblem::Unsafe("writable".into()))),
            State::InstalledStopped {
                unit_problem: Some(UnitProblem::Unsafe("writable".into())),
                last_exit: Some("78".into()),
            },
        ),
    ] {
        let s = setup.clone();
        let st = done(plan(Ok(found(true, false)), move |d| {
            assert_eq!(d, Path::new("/d"));
            Ok((s, Some("78".into())))
        }));
        assert_eq!(st.state, want, "{setup:?}");
        assert_eq!(st.setup, Some(setup));
    }
}

/// § 5.7 steps 1 and 2: when the socket is tried, and step 2's and the
/// lookup's refusals.
#[test]
fn connector_service_plan_probes_or_refuses() {
    let done = |p: Plan| match p {
        Plan::Done(s) => s,
        Plan::Probe(s) => panic!("probed: {s:?}"),
    };
    // Running by the service manager, or by the lock (a terminal run, a
    // connector with no service): the socket decides.
    for (running, setup) in [
        (false, installed(true, None)),
        (true, installed(true, None)),
        (
            true,
            SetupState::NotInstalled {
                reason: NotInstalledReason::Absent,
            },
        ),
        (true, SetupState::NoService),
        (true, installed(false, None)),
    ] {
        let s = setup.clone();
        let Plan::Probe(at) = plan(Ok(found(true, running)), move |_| Ok((s, None))) else {
            panic!("not probed: {setup:?}");
        };
        assert_eq!(at.setup, Some(setup));
    }

    // Step 2 fails: its code, unless the connector runs.
    let refusal = || {
        coded(
            "service_manager_failed",
            json!({"tool": "launchctl", "status": "failed"}),
        )
    };
    let st = done(plan(Ok(found(true, false)), |_| Err(refusal())));
    assert_eq!(
        st.state,
        State::Refused {
            code: "service_manager_failed".into(),
            params: refusal().params
        }
    );
    let Plan::Probe(at) = plan(Ok(found(true, true)), |_| Err(refusal())) else {
        panic!("not probed");
    };
    assert_eq!(at.setup, None);

    // The lookup's refusal.
    let mut params = Map::new();
    params.insert("legacy_dir".into(), json!("/a"));
    let st = done(plan(
        Err(Coded {
            code: discovery::DATA_DIR_AMBIGUOUS,
            params: params.clone(),
        }),
        |_| panic!("asked"),
    ));
    assert_eq!(
        st.state,
        State::Refused {
            code: "data_dir_ambiguous".into(),
            params
        }
    );
    assert_eq!(st.source, None);
}

/// § 5.7 step 3: each socket state.
#[test]
fn connector_service_finish_maps_each_socket_state() {
    let at = |setup: Option<SetupState>| ConnectorState {
        state: State::Starting,
        setup,
        source: Some(Source::Default),
        notes: Vec::new(),
    };
    let problem = Some(UnitProblem::Changed);
    let up = Some(installed(true, problem.clone()));
    assert_eq!(
        finish(at(up.clone()), Ok(true)).state,
        State::Running {
            restart_needed: true,
            unit_problem: problem,
            paused: None,
        }
    );
    let by_hand = Some(SetupState::NotInstalled {
        reason: NotInstalledReason::Absent,
    });
    assert_eq!(
        finish(at(by_hand.clone()), Ok(false)).state,
        State::Running {
            restart_needed: false,
            unit_problem: None,
            paused: None,
        }
    );
    let unsafe_path = coded("control_path_unsafe", json!({"problem": "link"}));
    for (probe, want) in [
        (
            Err(Unreached::Unreachable(unsafe_path.clone())),
            State::Unreachable {
                code: "control_path_unsafe".into(),
                params: unsafe_path.params.clone(),
            },
        ),
        (Err(Unreached::ConnectFailed), State::ConnectFailed),
        (Err(Unreached::NeedsRestart), State::NeedsRestart),
        (Err(Unreached::Starting), State::Starting),
        (Err(Unreached::NotFound(None)), State::NotSetUp),
        (
            Err(Unreached::NotFound(Some(coded(
                "data_dir_ambiguous",
                json!({}),
            )))),
            State::Refused {
                code: "data_dir_ambiguous".into(),
                params: Map::new(),
            },
        ),
        // Running for the service manager, the lock not held yet.
        (Err(Unreached::NotRunning), State::Starting),
    ] {
        let st = finish(at(up.clone()), probe);
        assert_eq!(st.state, want);
        assert_eq!(st.setup, up, "step 2 is kept");
    }
    // A terminal run that has just ended: step 2 stands.
    assert_eq!(
        finish(at(by_hand), Err(Unreached::NotRunning)).state,
        State::NotInstalled {
            reason: NotInstalledReason::Absent
        }
    );
}

/// The window's JSON: the state's tag and fields, step 2's as the library
/// serializes it, the notes as `{code, params}`.
#[test]
fn connector_service_state_crosses_as_the_contract_says() {
    let st = ConnectorState {
        state: State::InstalledStopped {
            unit_problem: Some(UnitProblem::Unsafe("folder_writable".into())),
            last_exit: Some("78".into()),
        },
        setup: Some(installed(
            false,
            Some(UnitProblem::Unsafe("folder_writable".into())),
        )),
        source: Some(Source::InstalledUnit),
        notes: vec![Coded {
            code: discovery::UNIT_DIR_NOT_SET_UP,
            params: Map::new(),
        }],
    };
    assert_eq!(
        serde_json::to_value(&st).unwrap(),
        json!({
            "state": "installed_stopped",
            "unit_problem": {"kind": "unsafe", "problem": "folder_writable"},
            "last_exit": "78",
            "setup": {"state": "installed", "running": false,
                "unit_problem": {"kind": "unsafe", "problem": "folder_writable"}},
            "source": "installed_unit",
            "notes": [{"code": "unit_dir_not_set_up", "params": {}}],
        })
    );
    let st = ConnectorState::bare(State::Unreachable {
        code: "server_not_same_user".into(),
        params: Map::new(),
    });
    assert_eq!(
        serde_json::to_value(&st).unwrap(),
        json!({"state": "unreachable", "code": "server_not_same_user", "params": {},
            "setup": null, "source": null, "notes": []})
    );
    assert_eq!(
        serde_json::to_value(ConnectorState::bare(State::Running {
            restart_needed: true,
            unit_problem: None,
            paused: None,
        }))
        .unwrap()["state"],
        "running"
    );
}

/// Step 2 through the library with the service manager stubbed: not
/// installed, then stopped with its last exit, then running.
#[test]
fn connector_service_setup_reads_the_service_manager() {
    let w = World::new();
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let mut host = w.host(&fake, false);
    assert_eq!(
        setup(&mut host, &w.dir()).unwrap(),
        (
            SetupState::NotInstalled {
                reason: NotInstalledReason::Absent
            },
            None
        )
    );
    assert_eq!(fake.calls(), Vec::<String>::new(), "no unit, nothing run");

    w.install_unit();
    let fake =
        Fake::failing(&[USER_T]).output(GUI_T, "\tstate = not running\n\tlast exit code = 78\n");
    let mut host = w.host(&fake, false);
    assert_eq!(
        setup(&mut host, &w.dir()).unwrap(),
        (installed(false, None), Some("78".into()))
    );
    // Only reads.
    assert!(
        fake.calls()
            .iter()
            .all(|c| c.starts_with("launchctl print")),
        "{:?}",
        fake.calls()
    );

    let fake = Fake::failing(&[USER_T]).output(GUI_T, "\tstate = running\n\tpid = 5\n");
    let mut host = w.host(&fake, true);
    assert_eq!(
        setup(&mut host, &w.dir()).unwrap(),
        (installed(true, None), None)
    );

    // The whole state: the socket is tried; without a client it is
    // `connect_failed`.
    let st = rt().block_on(current(&host, None)).unwrap();
    assert_eq!(st.state, State::ConnectFailed);
    assert_eq!(st.setup, Some(installed(true, None)));
}

/// "Turn on": asked from a fresh state; on no nothing is loaded; on yes
/// `service::start`; running already, nothing asked.
#[test]
fn connector_service_start_asks_and_starts_only_on_yes() {
    let rt = rt();
    let w = World::new();
    w.install_unit();
    let unit = w.unit();
    for a in [Answer::No, Answer::TooFast, Answer::Busy] {
        let fake = Fake::failing(&[GUI_T, USER_T]);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let e = rt
            .block_on(start(&w.host(&fake, false), dialog(a, &asked)))
            .unwrap_err();
        assert_eq!(e.code, a.refusal().unwrap());
        assert!(!fake.ran("launchctl bootstrap") && !fake.ran("launchctl enable"));
        assert_eq!(asked.lock().unwrap().len(), 1);
    }
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let r = rt
        .block_on(start(&w.host(&fake, false), dialog(Answer::Yes, &asked)))
        .unwrap();
    assert_eq!(r["action"], "started");
    assert!(fake.ran(&format!(
        "launchctl bootstrap gui/501 {}",
        unit.to_string_lossy()
    )));
    let q = asked.lock().unwrap()[0].clone();
    // C44: a file that is there, switched off, is turned back on with
    // Dee's "Turn sharing on?" (turn_on_boxes.rs).
    assert_eq!((q.title, q.yes), ("Turn sharing on?", "Turn on"));
    let spec = ServiceSpec {
        exe: PathBuf::from("/apps/Batonly/batonly"),
        data_dir: w.dir().clone(),
        env: Vec::new(),
    };
    let install = install_question(None, &spec, &unit, &[]);
    // Installing keeps the first-share question; only the button is shared.
    assert_ne!(q.title, install.title);
    assert_eq!(q.yes, install.yes);
    // C48: no folder, no file, no path at all.
    let place = unit.parent().unwrap().display().to_string();
    for shown in [
        w.dir().display().to_string(),
        place,
        unit.display().to_string(),
    ] {
        assert!(!q.message.contains(&shown), "{}", q.message);
    }
    // #1319: nothing is installed or downloaded.
    let words = q.message.to_lowercase();
    for word in ["install", "download", "service"] {
        assert!(!words.contains(word), "{word}: {}", q.message);
    }

    // Running already: nothing asked, nothing run but reads.
    let fake = Fake::failing(&[USER_T]).output(GUI_T, "\tstate = running\n");
    let asked = Arc::new(Mutex::new(Vec::new()));
    let r = rt
        .block_on(start(&w.host(&fake, true), dialog(Answer::Yes, &asked)))
        .unwrap();
    assert_eq!(r["action"], "already_running");
    assert!(asked.lock().unwrap().is_empty());
    assert!(
        fake.calls()
            .iter()
            .all(|c| c.starts_with("launchctl print"))
    );
}

/// Start, restart and install refuse with the library's code, nothing
/// asked and nothing run, for what they could not do.
#[test]
fn connector_service_refusals_come_before_the_dialog() {
    let rt = rt();
    let w = World::new();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let unit = w.unit().to_string_lossy().into_owned();

    // No unit.
    let fake = Fake::default();
    let e = rt
        .block_on(start(&w.host(&fake, false), dialog(Answer::Yes, &asked)))
        .unwrap_err();
    assert_eq!(
        (e.code.as_str(), &e.params["path"]),
        ("service_not_installed", &json!(unit))
    );
    let e = rt
        .block_on(restart(&w.host(&fake, false), dialog(Answer::Yes, &asked)))
        .unwrap_err();
    assert_eq!(e.code, "service_not_installed");

    // A unit that is not ours: install refuses it too.
    std::fs::create_dir_all(w.unit().parent().unwrap()).unwrap();
    std::fs::write(w.unit(), "hand-written\n").unwrap();
    for e in [
        rt.block_on(start(&w.host(&fake, false), dialog(Answer::Yes, &asked))),
        rt.block_on(install(&w.host(&fake, false), dialog(Answer::Yes, &asked))),
    ] {
        assert_eq!(e.unwrap_err().code, "service_unit_foreign");
    }
    assert_eq!(std::fs::read_to_string(w.unit()).unwrap(), "hand-written\n");

    // A changed unit: start and restart refuse; install would replace it.
    std::fs::remove_file(w.unit()).unwrap();
    w.install_unit();
    let text = std::fs::read_to_string(w.unit()).unwrap();
    std::fs::write(w.unit(), format!("{text}<!-- edited -->\n")).unwrap();
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let (st, _) = setup(&mut w.host(&fake, false), &w.dir()).unwrap();
    if let SetupState::Installed {
        unit_problem: Some(p),
        ..
    } = &st
    {
        let want = match p {
            UnitProblem::Changed => "service_unit_changed",
            UnitProblem::Unsafe(_) => "service_unit_unsafe",
        };
        for e in [
            rt.block_on(start(&w.host(&fake, false), dialog(Answer::Yes, &asked))),
            rt.block_on(restart(&w.host(&fake, false), dialog(Answer::Yes, &asked))),
        ] {
            assert_eq!(e.unwrap_err().code, want);
        }
    } else {
        panic!("not a unit problem: {st:?}");
    }

    // Not set up; the lookup's refusal; no service manager.
    let mut host = w.host(&fake, false);
    host.locate = Arc::new(|| {
        Ok(Found {
            dir: PathBuf::from("/nowhere"),
            set_up: false,
            running: false,
            source: Source::Default,
            notes: Vec::new(),
        })
    });
    for e in [
        rt.block_on(start(&host, dialog(Answer::Yes, &asked))),
        rt.block_on(restart(&host, dialog(Answer::Yes, &asked))),
        rt.block_on(install(&host, dialog(Answer::Yes, &asked))),
    ] {
        assert_eq!(e.unwrap_err().code, "no_connector");
    }
    // Turning off has nothing to act on only when there is no unit either:
    // with one it acts on the unit's folder (G14A2-1).
    let none = World::new();
    let mut bare = none.host(&fake, false);
    bare.locate = Arc::clone(&host.locate);
    assert_eq!(
        rt.block_on(turn_off(&bare)).unwrap_err().code,
        "no_connector"
    );
    host.locate = Arc::new(|| {
        Err(Coded {
            code: discovery::DATA_DIR_AMBIGUOUS,
            params: Map::new(),
        })
    });
    let e = rt
        .block_on(start(&host, dialog(Answer::Yes, &asked)))
        .unwrap_err();
    assert_eq!(e.code, "data_dir_ambiguous");
    assert!(asked.lock().unwrap().is_empty(), "nothing was asked");
    assert!(
        fake.calls()
            .iter()
            .all(|c| c.starts_with("launchctl print")),
        "{:?}",
        fake.calls()
    );
}

/// Restart is asked while it runs; the yes runs `service::restart`.
#[test]
fn connector_service_restart_asks_then_restarts() {
    let rt = rt();
    let w = World::new();
    w.install_unit();
    let running = (true, "\tstate = running\n");
    let fake = Fake::failing(&[GUI_T, USER_T]).then(GUI_T, &[running, running, running]);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let r = rt
        .block_on(restart(&w.host(&fake, true), dialog(Answer::Yes, &asked)))
        .unwrap();
    assert_eq!(r["action"], "restarted");
    assert!(fake.ran("launchctl bootout gui/501/ai.batonly.connector"));
    assert!(fake.ran("launchctl bootstrap gui/501"));
    let q = asked.lock().unwrap()[0].clone();
    // The words of the button that leads here ("Restart sharing", under
    // "Sharing needs a restart"): sharing, not the connector.
    assert_eq!((q.title, q.yes), ("Restart sharing?", "Restart sharing"));
    assert!(
        q.message.starts_with("Sharing stops for a moment"),
        "{}",
        q.message
    );
    assert!(!q.message.contains("connector"), "{}", q.message);

    let fake = Fake::failing(&[GUI_T, USER_T]).then(GUI_T, &[running, running]);
    let e = rt
        .block_on(restart(&w.host(&fake, true), dialog(Answer::No, &asked)))
        .unwrap_err();
    assert_eq!(e.code, "not_confirmed");
    assert!(!fake.ran("launchctl bootout"));
}

/// "Turn off": `service::disable` (off across a login), no dialog to
/// answer.
#[test]
fn connector_service_turn_off_disables_with_no_dialog() {
    let rt = rt();
    let w = World::new();
    w.install_unit();
    let fake = Fake::failing(&[GUI_T, USER_T]).then(GUI_T, &[(true, "\tstate = running\n")]);
    let r = rt.block_on(turn_off(&w.host(&fake, true))).unwrap();
    assert_eq!(r["action"], "disabled");
    assert!(fake.ran("launchctl disable gui/501/ai.batonly.connector"));
    assert!(fake.ran("launchctl bootout gui/501/ai.batonly.connector"));
    // Not loaded: still switched off, nothing to boot out.
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let r = rt.block_on(turn_off(&w.host(&fake, false))).unwrap();
    assert_eq!(r["action"], "disabled");
    assert!(fake.ran("launchctl disable gui/501/ai.batonly.connector"));
    assert!(!fake.ran("launchctl bootout"));
}

/// Linux switches it off across a login too (C52, #1523): with no unit
/// the command reaches `service::disable`, which finds none; with one it
/// runs `systemctl --user disable --now` and says "disabled", so the
/// tray and Settings read "Sharing is off" and a login starts nothing.
#[test]
fn connector_service_turn_off_on_linux_switches_off_across_a_login() {
    let rt = rt();
    let w = World::new();
    let fake = Fake::default();
    let mut host = w.host(&fake, false);
    host.platform = Ok(Platform::Systemd);
    let e = rt.block_on(turn_off(&host)).unwrap_err();
    assert_eq!(e.code, "service_not_installed");
    assert!(!fake.ran("systemctl"));

    let spec = ServiceSpec::new("/b/batonly".into(), w.dir(), vec![]).unwrap();
    let mut writer = Fake::default();
    let mut env = Env {
        platform: Platform::Systemd,
        home: w.home.path().to_owned(),
        xdg_config_home: None,
        runner: &mut writer,
        log: Vec::new(),
    };
    service::install(&mut env, &spec, true).unwrap();
    let fake = Fake::default().output(
        "systemctl --user show batonly-connector.service --property=ActiveState",
        "ActiveState=inactive\n",
    );
    let mut host = w.host(&fake, true);
    host.platform = Ok(Platform::Systemd);
    let r = rt.block_on(turn_off(&host)).unwrap();
    assert_eq!(r["action"], "disabled");
    assert!(fake.ran("systemctl --user disable --now batonly-connector.service"));
    assert!(!fake.ran("systemctl --user stop"));
}

/// A 0.9.8-format unit (with the `BATONLY_DATA_DIR` entry the current
/// format drops) is upgraded in place by the desktop app's status check on
/// Linux (Systemd), so `setup` (via `service::state`) reports it installed
/// (not `changed`), `startable` allows it, and the app's Start and Restart
/// succeed; a whitespace near-miss still refuses with `service_unit_changed`
/// and is left untouched. This is the 0.9.9 in-app-update fix (PR249 fixed
/// the command-line path only).
// One test: the status check, Start and Restart, and the near-miss refusal
// share the same 0.9.8 unit and service-manager answers.
#[allow(clippy::too_many_lines)]
#[test]
fn connector_service_098_unit_is_upgraded_by_start_and_restart_on_linux() {
    let rt = rt();
    let w = World::new();
    let asked = Arc::new(Mutex::new(Vec::new()));

    let spec = ServiceSpec::new("/b/batonly".into(), w.dir(), vec![]).unwrap();
    let unit = service::unit_path(Platform::Systemd, w.home.path(), None);
    std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
    for dir in [
        w.home.path().to_path_buf(),
        unit.parent().unwrap().to_path_buf(),
    ] {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut legacy = ServiceSpec {
        exe: spec.exe.clone(),
        data_dir: spec.data_dir.clone(),
        env: vec![(
            "BATONLY_DATA_DIR".into(),
            w.dir().to_string_lossy().into_owned(),
        )],
    };
    legacy.env.sort();
    let old = legacy.render(Platform::Systemd);
    assert!(old.contains("BATONLY_DATA_DIR"), "{old}");
    let write_unit = |text: &str| {
        std::fs::write(&unit, text).unwrap();
        std::fs::set_permissions(&unit, std::fs::Permissions::from_mode(0o600)).unwrap();
    };

    // The service manager's answers for an inactive (not running) unit.
    let manager = || {
        Fake::default()
            .output(
                "systemctl --user show batonly-connector.service --property=LoadState,ActiveState,SubState,MainPID,ExecMainStatus",
                "LoadState=loaded\nActiveState=inactive\nSubState=dead\n",
            )
            .output(
                "systemctl --user show batonly-connector.service --property=ActiveState",
                "ActiveState=inactive\n",
            )
            .output(
                "systemctl --user show batonly-connector.service --property=FragmentPath,DropInPaths",
                &format!("FragmentPath={}\nDropInPaths=\n", unit.display()),
            )
    };

    // The status/startable check upgrades the file and reports it installed.
    write_unit(&old);
    let fake = manager();
    let mut host = w.host(&fake, false);
    host.platform = Ok(Platform::Systemd);
    let (st, _) = setup(&mut host, &w.dir()).unwrap();
    assert_eq!(
        st,
        SetupState::Installed {
            running: false,
            unit_problem: None
        }
    );
    assert!(!startable(&st, &unit).unwrap());
    assert_eq!(
        std::fs::read_to_string(&unit).unwrap(),
        spec.render(Platform::Systemd)
    );

    // Start upgrades a fresh 0.9.8 file and succeeds.
    write_unit(&old);
    let fake = manager();
    let mut host = w.host(&fake, false);
    host.platform = Ok(Platform::Systemd);
    let r = rt
        .block_on(start(&host, dialog(Answer::Yes, &asked)))
        .unwrap();
    assert_eq!(r["action"], "started");
    assert!(fake.ran("systemctl --user start batonly-connector.service"));
    assert_eq!(
        std::fs::read_to_string(&unit).unwrap(),
        spec.render(Platform::Systemd)
    );

    // Restart upgrades a fresh 0.9.8 file and succeeds.
    write_unit(&old);
    let fake = manager();
    let mut host = w.host(&fake, false);
    host.platform = Ok(Platform::Systemd);
    let r = rt
        .block_on(restart(&host, dialog(Answer::Yes, &asked)))
        .unwrap();
    assert_eq!(r["action"], "started");
    assert!(fake.ran("systemctl --user restart batonly-connector.service"));
    assert_eq!(
        std::fs::read_to_string(&unit).unwrap(),
        spec.render(Platform::Systemd)
    );

    // A whitespace near-miss still refuses, before the dialog, untouched.
    let near = old.replace("Type=simple\n", "Type=simple \n");
    assert_ne!(near, old);
    write_unit(&near);
    let fake = manager();
    let mut host = w.host(&fake, false);
    host.platform = Ok(Platform::Systemd);
    let (st, _) = setup(&mut host, &w.dir()).unwrap();
    assert_eq!(
        st,
        SetupState::Installed {
            running: false,
            unit_problem: Some(UnitProblem::Changed)
        }
    );
    assert_eq!(
        startable(&st, &unit).unwrap_err().code,
        "service_unit_changed"
    );
    for e in [
        rt.block_on(start(&host, dialog(Answer::Yes, &asked))),
        rt.block_on(restart(&host, dialog(Answer::Yes, &asked))),
    ] {
        assert_eq!(e.unwrap_err().code, "service_unit_changed");
    }
    assert_eq!(std::fs::read_to_string(&unit).unwrap(), near);
}

/// A hand-run connector beside a switched-off unit that was changed keeps
/// the reinstall hint, as an installed one does.
#[test]
fn connector_service_a_running_disabled_unit_keeps_its_unit_problem() {
    let mut at = ConnectorState::bare(State::Starting);
    at.setup = Some(SetupState::Disabled {
        unit_problem: Some(UnitProblem::Changed),
    });
    let st = finish(at, Ok(false));
    assert_eq!(
        st.state,
        State::Running {
            restart_needed: false,
            unit_problem: Some(UnitProblem::Changed),
            paused: None,
        }
    );
}

/// A switched-off unit is "off", not an error: it is startable, and
/// "Turn on" switches it on again (`service::enable`) after the dialog.
#[test]
fn connector_service_a_disabled_unit_reads_off_and_turns_on() {
    let rt = rt();
    let w = World::new();
    w.install_unit();
    let off = "disabled services = {\n\t\"ai.batonly.connector\" => disabled\n}\n";
    let fake = Fake::failing(&[GUI_T, USER_T]).output("launchctl print-disabled gui/501", off);
    let mut host = w.host(&fake, false);
    let (st, _) = setup(&mut host, &w.dir()).unwrap();
    assert_eq!(st, SetupState::Disabled { unit_problem: None });
    assert_eq!(
        from_setup(&st, None),
        State::Disabled { unit_problem: None }
    );
    assert!(!startable(&st, &w.unit()).unwrap());
    let asked = Arc::new(Mutex::new(Vec::new()));
    let r = rt
        .block_on(start(&host, dialog(Answer::Yes, &asked)))
        .unwrap();
    assert_eq!(r["action"], "enabled");
    assert!(fake.ran("launchctl enable gui/501/ai.batonly.connector"));
    assert!(fake.ran("launchctl enable user/501/ai.batonly.connector"));
    assert!(fake.ran("launchctl bootstrap gui/501"));
}

/// Install names the program Rust found, writes nothing on no, and on yes
/// writes the unit for it, with its folder first on the service's `PATH`;
/// with no program it refuses, nothing asked.
#[test]
fn connector_service_install_names_the_program_rust_found() {
    let rt = rt();
    let w = World::new();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let e = rt
        .block_on(install(&w.host(&fake, false), dialog(Answer::Yes, &asked)))
        .unwrap_err();
    assert_eq!(e.code, code::PROGRAM_NOT_FOUND);
    assert_eq!(
        e.params["looked_in"],
        json!([w.programs.path().to_string_lossy()])
    );
    assert!(asked.lock().unwrap().is_empty());

    let program = w.program().canonicalize().unwrap();
    let e = rt
        .block_on(install(&w.host(&fake, false), dialog(Answer::No, &asked)))
        .unwrap_err();
    assert_eq!(e.code, "not_confirmed");
    assert!(!w.unit().exists(), "nothing written on no");
    let q = asked.lock().unwrap()[0].clone();
    assert_eq!(q.title, "Keep sharing when the app is closed?");
    // C48: neither the program's path nor the data folder is shown.
    assert!(
        !q.message.contains(&program.display().to_string()),
        "{}",
        q.message
    );
    assert!(
        !q.message.contains(&w.dir().display().to_string()),
        "{}",
        q.message
    );

    let r = rt
        .block_on(install(&w.host(&fake, false), dialog(Answer::Yes, &asked)))
        .unwrap();
    assert_eq!(r["action"], "installed");
    let text = std::fs::read_to_string(w.unit()).unwrap();
    assert!(text.contains(&program.display().to_string()), "{text}");
    let folder = program.parent().unwrap().display().to_string();
    assert!(
        text.contains(&format!("<string>{folder}:")),
        "the program's folder first on PATH: {text}"
    );
    assert!(fake.ran("launchctl bootstrap gui/501"));
}

/// A service call that outlasts the wait: the code, while it goes on.
#[test]
fn connector_service_off_main_gives_up_waiting_with_a_code() {
    let rt = rt();
    let (tx, rx) = std::sync::mpsc::channel();
    let e = rt
        .block_on(off_main(Duration::from_millis(50), move || {
            std::thread::sleep(Duration::from_millis(300));
            tx.send(()).unwrap();
        }))
        .unwrap_err();
    assert_eq!(e.code, code::SERVICE_CALL_TIMEOUT);
    assert_eq!(e.params["waited_s"], 0);
    rx.recv_timeout(Duration::from_secs(5))
        .expect("the call ran to its end");
    assert_eq!(
        rt.block_on(off_main(Duration::from_secs(5), || 7)).unwrap(),
        7
    );
}

/// At most the limit of calls run at once, a timed-out one included; a
/// call that ends gives its place back.
#[test]
fn connector_service_calls_in_flight_are_bounded() {
    static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let rt = rt();
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let hold = std::sync::Arc::new(std::sync::Mutex::new(hold));
    for _ in 0..2 {
        let hold = hold.clone();
        let e = rt
            .block_on(off_main_counted(
                &COUNT,
                2,
                Duration::from_millis(30),
                move || {
                    let _ = hold.lock().unwrap().recv_timeout(Duration::from_secs(10));
                },
            ))
            .unwrap_err();
        assert_eq!(e.code, code::SERVICE_CALL_TIMEOUT);
    }
    // Both timed out and both still run: the third is not started.
    let started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let s2 = started.clone();
    let e = rt
        .block_on(off_main_counted(
            &COUNT,
            2,
            Duration::from_secs(1),
            move || {
                s2.store(true, std::sync::atomic::Ordering::SeqCst);
            },
        ))
        .unwrap_err();
    assert_eq!(
        (e.code.as_str(), &e.params["limit"]),
        (code::SERVICE_CALLS_PENDING, &json!(2))
    );
    assert!(!started.load(std::sync::atomic::Ordering::SeqCst));
    // They end: the places come back.
    drop(release);
    let t = std::time::Instant::now();
    while COUNT.load(std::sync::atomic::Ordering::SeqCst) != 0 {
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "places not given back"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        rt.block_on(off_main_counted(&COUNT, 2, Duration::from_secs(5), || 7))
            .unwrap(),
        7
    );
}

/// Install looks in the app's `PATH`, then the usual folders, for a
/// runnable `batonly`.
#[test]
fn connector_service_program_lookup() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let path = std::env::join_paths([a.path(), Path::new("relative"), b.path()]).unwrap();
    let dirs = program_dirs(None, Some(&path), Some(Path::new("/h")));
    assert_eq!(
        dirs,
        [
            a.path().to_owned(),
            b.path().to_owned(),
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/h/.local/bin"),
            PathBuf::from("/h/.cargo/bin"),
        ]
    );
    let only = [a.path().to_owned(), b.path().to_owned()];
    assert_eq!(find_program(&only), None);
    std::fs::write(a.path().join("batonly"), "x").unwrap();
    assert_eq!(find_program(&only), None, "not runnable");
    std::fs::create_dir(b.path().join("batonly")).unwrap();
    assert_eq!(find_program(&only), None, "a folder");
    std::fs::set_permissions(
        a.path().join("batonly"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    assert_eq!(find_program(&only), Some(a.path().join("batonly")));
}

/// G5: the program bundled in the app (its executable's folder) is found
/// first, with no `batonly` on the `PATH` at all, and it wins over one
/// there.
#[test]
fn connector_service_finds_the_bundled_program_first() {
    let app = tempfile::tempdir().unwrap();
    let on_path = tempfile::tempdir().unwrap();
    let path = std::env::join_paths([on_path.path()]).unwrap();
    let name = if cfg!(windows) {
        "batonly.exe"
    } else {
        "batonly"
    };
    for dir in [app.path(), on_path.path()] {
        std::fs::write(dir.join(name), "x").unwrap();
        std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let dirs = program_dirs(Some(app.path()), Some(&path), Some(Path::new("/h")));
    assert_eq!(dirs[0], app.path());
    assert_eq!(find_program(&dirs), Some(app.path().join(name)));
    // No `batonly` on the `PATH` or in the usual folders: the app's is the one.
    let empty = std::env::join_paths([tempfile::tempdir().unwrap().path()]).unwrap();
    let dirs = program_dirs(Some(app.path()), Some(&empty), None);
    assert_eq!(find_program(&dirs), Some(app.path().join(name)));
    // Without the app's folder it is not found there.
    let dirs = program_dirs(None, Some(&empty), None);
    assert_ne!(find_program(&dirs), Some(app.path().join(name)));
    // The running test's own folder is a real, absolute one.
    assert!(app_dir().is_some_and(|d| d.is_absolute()));
}

/// G10: where the program sits, by path kind.
#[test]
fn connector_service_app_place_by_path_kind() {
    let home = Path::new("/Users/b");
    let at = |p: &str| app_place(Path::new(p), Some(home));
    assert_eq!(
        at("/Applications/Batonly.app/Contents/MacOS/batonly"),
        AppPlace::Fine
    );
    assert_eq!(
        at("/Users/b/Applications/Batonly.app/Contents/MacOS/batonly"),
        AppPlace::Fine
    );
    assert_eq!(at("/opt/homebrew/bin/batonly"), AppPlace::Fine);
    assert_eq!(
        at("/Volumes/Batonly 0.9.1/Batonly.app/Contents/MacOS/batonly"),
        AppPlace::DiskImage
    );
    assert_eq!(
        at("/Users/b/Downloads/Batonly.app/Contents/MacOS/batonly"),
        AppPlace::Downloads
    );
    assert_eq!(
        at("/private/var/folders/x/T/AppTranslocation/ABC/d/Batonly.app/Contents/MacOS/batonly"),
        AppPlace::Translocated
    );
    // The disk is case-insensitive: another spelling is the same folder.
    assert_eq!(
        at("/Users/b/downloads/Batonly.app/Contents/MacOS/batonly"),
        AppPlace::Downloads
    );
    // A link: a Downloads folder that is a link to elsewhere still counts
    // for the place it leads to.
    let real = tempfile::tempdir().unwrap();
    let h = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(real.path(), h.path().join("Downloads")).unwrap();
    let inside = real
        .path()
        .canonicalize()
        .unwrap()
        .join("Batonly.app/batonly");
    assert_eq!(app_place(&inside, Some(h.path())), AppPlace::Downloads);
    // Someone else's Downloads, or no home known: not Downloads.
    assert_eq!(
        at("/Users/c/Downloads/Batonly.app/Contents/MacOS/batonly"),
        AppPlace::Fine
    );
    assert_eq!(
        app_place(Path::new("/Users/b/Downloads/x/batonly"), None),
        AppPlace::Fine
    );
    // A look-alike is not the volumes folder.
    assert_eq!(at("/VolumesX/batonly"), AppPlace::Fine);
}

/// A link on `PATH` that leads into Downloads is a program in Downloads; and
/// what is judged is what is written: the resolved path, through no link.
#[cfg(unix)]
#[test]
fn connector_service_app_place_follows_a_link() {
    let h = tempfile::tempdir().unwrap();
    let home = h.path().canonicalize().unwrap();
    let file = |at: &str| {
        let p = home.join(at);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "").unwrap();
        p
    };
    let link = |at: &str, to: &Path| {
        let p = home.join(at);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(to, &p).unwrap();
        p
    };
    let refused = |p: &Path| lasting_program(p, Some(&home)).unwrap_err();
    let into = link("bin/into", &file("Downloads/batonly"));
    assert_eq!(app_place(&into, Some(&home)), AppPlace::Fine);
    assert_eq!(refused(&into).code, code::APP_LOCATION);
    // A path that cannot be resolved is refused, not written as found.
    assert_eq!(refused(&home.join("bin/gone")).code, "service_bad_path");
    // A chain that only passes through Downloads: the answer is the far end,
    // which stays when Downloads is emptied.
    let kept = file("opt/batonly");
    let middle = link("Downloads/middle", &kept);
    let chain = link("bin/chain", &middle);
    assert_eq!(lasting_program(&chain, Some(&home)).unwrap(), kept);
}

/// G10: "Keep sharing" on from a place that goes away is refused with
/// nothing asked and nothing run; from a good place it installs.
#[test]
fn connector_service_keep_sharing_guards_the_location() {
    let rt = rt();
    let w = World::new();
    let fake = Fake::failing(&[GUI_T, USER_T]);
    // The program the host finds is inside a "disk image".
    let mut host = w.host(&fake, false);
    let image = std::path::PathBuf::from("/Volumes/Batonly/Batonly.app/Contents/MacOS");
    host.program_dirs = vec![image.clone()];
    // Nothing exists there, so the guard has nothing to look at: the
    // install refuses for the missing program, not the place.
    let asked = Arc::new(Mutex::new(Vec::new()));
    let e = rt
        .block_on(keep_sharing(&host, true, dialog(Answer::Yes, &asked)))
        .unwrap_err();
    assert_eq!(e.code, code::PROGRAM_NOT_FOUND);
    // A found program in the Downloads folder of the (test) home.
    let downloads = w.home.path().join("Downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    let p = downloads.join("batonly");
    std::fs::write(&p, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    host.program_dirs = vec![downloads];
    let e = rt
        .block_on(keep_sharing(&host, true, dialog(Answer::Yes, &asked)))
        .unwrap_err();
    assert_eq!(e.code, code::APP_LOCATION);
    assert_eq!(e.params["kind"], "downloads");
    assert!(asked.lock().unwrap().is_empty(), "nothing asked");
    assert!(!fake.ran("launchctl bootstrap") && !fake.ran("launchctl enable"));
    // A good place: the install is asked and runs.
    w.program();
    let host = w.host(&fake, false);
    let r = rt
        .block_on(keep_sharing(&host, true, dialog(Answer::Yes, &asked)))
        .unwrap();
    assert_eq!(r["action"], "installed");
    assert!(fake.ran("launchctl bootstrap"));
}

/// G10: on from a switched-off unit switches it on; on while running does
/// nothing; off switches it off.
#[test]
fn connector_service_keep_sharing_round_trip() {
    let rt = rt();
    let w = World::new();
    w.install_unit();
    let off = "disabled services = {\n\t\"ai.batonly.connector\" => disabled\n}\n";
    let fake = Fake::failing(&[GUI_T, USER_T]).output("launchctl print-disabled gui/501", off);
    let host = w.host(&fake, false);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let r = rt
        .block_on(keep_sharing(&host, true, dialog(Answer::Yes, &asked)))
        .unwrap();
    assert_eq!(r["action"], "enabled");
    assert!(fake.ran("launchctl enable gui/501/ai.batonly.connector"));
    // Already running: nothing asked.
    let fake = Fake::failing(&[USER_T]).output(GUI_T, "\tstate = running\n");
    let asked = Arc::new(Mutex::new(Vec::new()));
    let r = rt
        .block_on(keep_sharing(
            &w.host(&fake, true),
            true,
            dialog(Answer::No, &asked),
        ))
        .unwrap();
    assert_eq!(r["action"], "already_running");
    assert!(asked.lock().unwrap().is_empty());
    // Off: stop, then disable (the order the library keeps), no dialog.
    let fake = Fake::failing(&[USER_T]).then(
        GUI_T,
        &[
            (true, "\tstate = running\n"),
            (true, "\tstate = running\n"),
            (true, "\tstate = running\n"),
            (false, ""),
        ],
    );
    let r = rt
        .block_on(keep_sharing(
            &w.host(&fake, true),
            false,
            dialog(Answer::No, &asked),
        ))
        .unwrap();
    assert_eq!(r["action"], "disabled");
    let calls = fake.calls();
    let at = |p: &str| calls.iter().position(|c| c.starts_with(p)).unwrap();
    assert!(at("launchctl disable gui/501") < at("launchctl bootout"));
}

/// A recording stand-in for the connector around an install: what its stop,
/// its start and its resume answer.
struct Order(
    Arc<Mutex<Vec<&'static str>>>,
    Result<Before, StopFailed>,
    Result<(), String>,
    Resume,
);

impl Order {
    fn new(log: &Arc<Mutex<Vec<&'static str>>>, running: bool) -> Self {
        let before = if running {
            Before::Running
        } else {
            Before::Nothing
        };
        Self(Arc::clone(log), Ok(before), Ok(()), Resume::Back)
    }
}

impl crate::updates::ConnectorAroundInstall for Order {
    fn stop(&self) -> impl Future<Output = Result<Before, StopFailed>> + Send {
        self.0.lock().unwrap().push("stop");
        std::future::ready(self.1.clone())
    }

    fn start(&self, before: Before) -> impl Future<Output = Result<(), String>> + Send {
        self.0.lock().unwrap().push(if before == Before::Idle {
            "start_idle"
        } else {
            "start"
        });
        std::future::ready(self.2.clone())
    }

    fn resume(&self) -> impl Future<Output = Resume> + Send {
        self.0.lock().unwrap().push("resume");
        std::future::ready(self.3)
    }
}

/// G10: the update order is stop, install, start; a failed install leaves
/// the old version, started as it was; a connector that was not running is
/// left alone; one that was enabled but not running is written again for
/// the new program, not started (T-5); a stop that failed refuses the
/// install and brings sharing back, saying so only if it did (T-4); a start
/// that fails after a good install is an error, never silent.
#[test]
fn connector_service_update_order() {
    let rt = rt();
    let log = Arc::new(Mutex::new(Vec::new()));
    let run = |order: Order, install: Result<u8, String>| {
        let l = Arc::clone(&order.0);
        let r = rt.block_on(crate::updates::around_install(&order, move || {
            l.lock().unwrap().push("install");
            install
        }));
        let seen = log.lock().unwrap().clone();
        log.lock().unwrap().clear();
        (r, seen)
    };
    let (r, seen) = run(Order::new(&log, true), Ok(1));
    assert_eq!(r, Ok(1));
    assert_eq!(seen, ["stop", "install", "start"]);
    let (r, seen) = run(Order::new(&log, true), Err("no".into()));
    assert_eq!(r, Err("no".into()));
    assert_eq!(seen, ["stop", "install", "resume"]);
    let (_, seen) = run(Order::new(&log, false), Ok(1));
    assert_eq!(seen, ["stop", "install"]);
    // Enabled but not running: written again after the install, not started.
    let mut o = Order::new(&log, false);
    o.1 = Ok(Before::Idle);
    let (_, seen) = run(o, Ok(1));
    assert_eq!(seen, ["stop", "install", "start_idle"]);
    // The stop failed: nothing installed, sharing brought back.
    let mut o = Order::new(&log, true);
    o.1 = Err(StopFailed {
        words: "stop failed".into(),
        resume: true,
    });
    let (r, seen) = run(o, Ok(1));
    assert_eq!(r, Err("stop failed".into()));
    assert_eq!(seen, ["stop", "resume"]);
    // The state could not even be read: nothing is started (it may have been
    // switched off; an update never switches sharing on), and the words say
    // to check.
    let mut o = Order::new(&log, true);
    o.1 = Err(StopFailed {
        words: "stop failed".into(),
        resume: false,
    });
    let (r, seen) = run(o, Ok(1));
    assert_eq!(
        r,
        Err(format!("stop failed{}", crate::updates::STATE_UNKNOWN))
    );
    assert_eq!(seen, ["stop"]);
    // ... and when it could not be brought back, the words say so.
    let mut o = Order::new(&log, true);
    o.1 = Err(StopFailed {
        words: "stop failed".into(),
        resume: true,
    });
    o.3 = Resume::Failed;
    let (r, _) = run(o, Ok(1));
    assert!(r.unwrap_err().ends_with(crate::updates::NOT_BROUGHT_BACK));
    // ... a refused service says why; one the person switched off says that.
    let mut o = Order::new(&log, true);
    o.1 = Err(StopFailed {
        words: "stop failed".into(),
        resume: true,
    });
    o.3 = Resume::Refused;
    let (r, _) = run(o, Ok(1));
    assert!(
        r.unwrap_err()
            .ends_with(crate::updates::REFUSED_NOT_BROUGHT_BACK)
    );
    let mut o = Order::new(&log, true);
    o.1 = Err(StopFailed {
        words: "stop failed".into(),
        resume: true,
    });
    o.3 = Resume::Off;
    let (r, _) = run(o, Ok(1));
    assert!(r.unwrap_err().ends_with(crate::updates::LEFT_OFF));
    // A failed install whose service could not be brought back says so too:
    // never only a log line.
    let mut o = Order::new(&log, true);
    o.3 = Resume::Failed;
    let (r, seen) = run(o, Err("no".into()));
    assert_eq!(r, Err(format!("no{}", crate::updates::NOT_BROUGHT_BACK)));
    assert_eq!(seen, ["stop", "install", "resume"]);
    // The start failed after a good install: an error.
    let mut o = Order::new(&log, true);
    o.2 = Err("start failed".into());
    let (r, seen) = run(o, Ok(1));
    assert_eq!(r, Err("start failed".into()));
    assert_eq!(seen, ["stop", "install", "start"]);
}

/// G10 (T-1), G14E-S7: which service failures refuse an update: every one
/// but "nothing to stop" (no service manager, root, no unit of ours, no
/// connector folder), so a code nobody listed refuses. (A table,
/// free of the platform.)
#[test]
fn connector_service_which_failures_refuse_an_update() {
    for refused in [
        "service_manager_failed",
        "service_call_timeout",
        "service_calls_pending",
        "service_busy",
        "service_io",
        "service_unit_changed",
        "service_unit_unsafe",
        "service_bad_path",
        "internal",
        "a_code_added_later",
    ] {
        assert!(stop_refused_for(refused), "{refused}");
    }
    for fine in [
        "service_unsupported_os",
        "service_root_refused",
        "service_not_installed",
        "service_unit_foreign",
        "service_unit_other_data_dir",
        "service_not_set_up",
        "no_connector",
        "data_dir_ambiguous",
    ] {
        assert!(!stop_refused_for(fine), "{fine}");
    }
}

/// G10 (T-1): a platform with no service manager (Windows until G10w;
/// Linux without systemd) never refuses an update: nothing is stopped, the
/// update goes on.
#[test]
fn connector_service_a_platform_without_a_service_manager_never_refuses_an_update() {
    let rt = rt();
    let w = World::new();
    let fake = Fake::default();
    let mut host = w.host(&fake, false);
    host.platform = Err(service::no_service_manager());
    assert_eq!(rt.block_on(stop_if_running(&host)), Ok(Before::Nothing));
    assert_eq!(fake.calls(), Vec::<String>::new());
}

/// G10: the real stop for an update touches only a running service.
#[test]
fn connector_service_stop_for_update_only_stops_a_running_service() {
    let rt = rt();
    let w = World::new();
    w.install_unit();
    let fake = Fake::failing(&[GUI_T, USER_T]);
    assert_eq!(
        rt.block_on(stop_if_running(&w.host(&fake, false))),
        Ok(Before::Nothing)
    );
    assert!(!fake.ran("launchctl bootout"));
    let fake = Fake::failing(&[USER_T]).then(
        GUI_T,
        &[
            (true, "\tstate = running\n"),
            (true, "\tstate = running\n"),
            (true, "\tstate = running\n"),
            (true, "\tstate = running\n"),
            (false, ""),
        ],
    );
    assert_eq!(
        rt.block_on(stop_if_running(&w.host(&fake, true))),
        Ok(Before::Running)
    );
    assert!(fake.ran("launchctl bootout gui/501/ai.batonly.connector"));
    assert!(!fake.ran("launchctl disable"), "stopped, not switched off");
}

/// A dialog that says yes, and what it was asked.
fn yes() -> (
    impl FnOnce(Question) -> std::future::Ready<Answer>,
    Arc<Mutex<Vec<Question>>>,
) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    (dialog(Answer::Yes, &asked), asked)
}

/// A Windows computer: the app's two programs, and the sign-in task as
/// `schtasks` would export it once installed.
struct Pc {
    w: World,
    fake: Fake,
}

impl Pc {
    fn new() -> Self {
        let w = World::new();
        w.program();
        std::fs::write(w.programs.path().join("batonly-connectorw.exe"), "x").unwrap();
        Self {
            w,
            fake: Fake::default(),
        }
    }

    fn host(&self) -> Host<Fake> {
        let mut host = self.w.host(&self.fake, false);
        host.platform = Ok(Platform::Windows);
        host
    }

    /// From now on `schtasks /Query` gives the written definition back,
    /// switched on or off.
    fn exports(&self, enabled: bool) {
        let bytes = std::fs::read(self.w.dir().join("connector/service-task.xml")).unwrap();
        let wide: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let mut xml = String::from_utf16(&wide).unwrap();
        if !enabled {
            xml = xml.replace(
                "<Enabled>true</Enabled>\n    <Hidden>",
                "<Enabled>false</Enabled>\n    <Hidden>",
            );
        }
        let mut f = self.fake.0.lock().unwrap();
        f.outputs = vec![("schtasks /Query /TN".to_owned(), xml)];
        f.calls.clear();
    }

    /// No task yet: asking for it fails, and the list of all tasks, which
    /// is readable, does not name it.
    fn no_task(&self) {
        let mut f = self.fake.0.lock().unwrap();
        f.failing = vec!["schtasks /Query /TN".to_owned()];
        f.outputs = vec![(
            "schtasks /Query /FO".to_owned(),
            "\"\\Other task\",\"N/A\",\"Ready\"".to_owned(),
        )];
    }

    fn running(&self, yes: bool) {
        self.fake.0.lock().unwrap().connector_runs = yes;
    }

    fn did(&self, word: &str) -> bool {
        self.fake.calls().iter().any(|c| c.contains(word))
    }

    /// The note that makes the installer start the connector again.
    fn note(&self) -> PathBuf {
        service::unit_path(Platform::Windows, self.w.home.path(), None)
            .with_file_name("restart-after-update")
    }

    fn install(&self, rt: &tokio::runtime::Runtime) {
        self.no_task();
        let (ask, _) = yes();
        rt.block_on(keep_sharing(&self.host(), true, ask)).unwrap();
        self.fake.0.lock().unwrap().failing.clear();
    }
}

/// G10w: on, off (which holds across a sign-in), and on again; what the
/// person is asked names the program that will run.
#[test]
fn connector_service_windows_switch_round_trip() {
    let rt = rt();
    let pc = Pc::new();
    pc.no_task();
    let (ask, asked) = yes();
    let r = rt.block_on(keep_sharing(&pc.host(), true, ask)).unwrap();
    assert_eq!(r["action"], "installed");
    let message = asked.lock().unwrap()[0].message.clone();
    assert!(!message.contains("batonly-connectorw.exe"), "{message}");
    assert!(!message.contains("--data-dir"), "{message}");
    // #1319: the first Turn on in this account registers the task switched
    // on and starts it, after the one plain question.
    let q = asked.lock().unwrap()[0].clone();
    assert_eq!(
        (q.title, q.yes),
        ("Keep sharing when the app is closed?", "Turn on")
    );
    assert!(pc.did("/Create") && pc.did("/Run"));
    assert!(!pc.did("/DISABLE"));
    let written = std::fs::read(pc.w.dir().join("connector/service-task.xml")).unwrap();
    let wide: Vec<u16> = written[2..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    let xml = String::from_utf16(&wide).unwrap();
    assert!(
        xml.contains("<Enabled>true</Enabled>\n    <Hidden>"),
        "{xml}"
    );
    pc.fake.0.lock().unwrap().failing.clear();

    pc.exports(true);
    pc.running(true);
    let (ask, _) = yes();
    let r = rt.block_on(keep_sharing(&pc.host(), false, ask)).unwrap();
    assert_eq!(r["action"], "disabled");
    assert!(pc.did("/DISABLE") && pc.did("polite stop"));

    pc.exports(false);
    let (ask, asked) = yes();
    let r = rt.block_on(keep_sharing(&pc.host(), true, ask)).unwrap();
    assert_eq!(r["action"], "enabled");
    assert!(pc.did("/ENABLE") && pc.did("/Run"));
    let message = asked.lock().unwrap()[0].message.clone();
    // C48: no task name and no account id.
    assert!(!message.contains("S-1-5"), "{message}");
}

/// G14A2-4: while the note of a stop for an update is there, the state says
/// so (the terms screen words it); it reads only and starts nothing.
#[test]
fn connector_service_windows_state_says_stopped_for_update() {
    let rt = rt();
    let pc = Pc::new();
    pc.install(&rt);
    pc.exports(true);
    let noted = |rt: &tokio::runtime::Runtime| {
        rt.block_on(current(&pc.host(), None))
            .unwrap()
            .notes
            .iter()
            .any(|n| n.code == STOPPED_FOR_UPDATE)
    };
    assert!(!noted(&rt));
    std::fs::write(pc.note(), "").unwrap();
    assert!(noted(&rt));
    assert!(pc.note().exists() && !pc.did("/Run"), "nothing was started");
}

/// G10w: before an update the app stops it politely and leaves the
/// installer its note; with no installer after all, it is run again.
#[test]
fn connector_service_windows_update_stops_politely_and_leaves_the_note() {
    let rt = rt();
    let pc = Pc::new();
    pc.install(&rt);
    pc.exports(true);
    pc.running(true);
    assert_eq!(
        rt.block_on(stop_if_running(&pc.host())),
        Ok(Before::Running)
    );
    assert!(pc.did("polite stop") && !pc.did("/DISABLE"));
    assert!(pc.note().exists());

    pc.exports(true);
    assert_eq!(rt.block_on(resume_service(&pc.host())), Resume::Back);
    assert!(!pc.note().exists());
    assert!(pc.did("/Run") && !pc.did("/ENABLE"));
}

/// An update never switches sharing on.
#[test]
fn connector_service_windows_resume_leaves_a_switched_off_task() {
    let rt = rt();
    let pc = Pc::new();
    pc.install(&rt);
    pc.exports(false);
    assert_eq!(
        rt.block_on(stop_if_running(&pc.host())),
        Ok(Before::Nothing)
    );
    assert_eq!(rt.block_on(resume_service(&pc.host())), Resume::Off);
    assert!(!pc.did("/Run") && !pc.did("/ENABLE") && !pc.did("polite stop"));
}

/// A connector that will not stop, and cannot be ended, refuses the update.
#[test]
fn connector_service_windows_update_is_refused_if_it_will_not_stop() {
    let rt = rt();
    let pc = Pc::new();
    pc.install(&rt);
    pc.exports(true);
    {
        let mut f = pc.fake.0.lock().unwrap();
        f.connector_runs = true;
        f.ignores_stop = true;
        f.failing = vec!["schtasks /End".to_owned()];
    }
    let failed = rt.block_on(stop_if_running(&pc.host())).unwrap_err();
    assert!(failed.resume);
    // Kept: nothing has been seen to bring sharing back.
    assert!(pc.note().exists());
}

/// No task of ours: nothing to stop, and the update goes on.
#[test]
fn connector_service_windows_update_without_a_task_changes_nothing() {
    let rt = rt();
    let pc = Pc::new();
    pc.no_task();
    assert_eq!(
        rt.block_on(stop_if_running(&pc.host())),
        Ok(Before::Nothing)
    );
    assert!(!pc.did("/End") && !pc.did("polite stop"));
}

/// G16: remove stops, switches off and takes the unit away, and leaves
/// the data folder where it is, naming it.
#[test]
fn connector_service_remove_takes_the_service_away_and_keeps_the_data() {
    let rt = rt();
    let w = World::new();
    w.install_unit();
    std::fs::write(w.dir().join("keepsake"), "x").unwrap();
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let r = rt.block_on(remove(&w.host(&fake, false))).unwrap();
    assert_eq!(r["action"], "removed");
    assert_eq!(r["data_dir"], w.dir().to_string_lossy().as_ref());
    assert!(fake.ran("launchctl disable gui/501/ai.batonly.connector"));
    assert!(!w.unit().exists(), "the unit is gone");
    assert!(w.dir().join("keepsake").exists(), "the data stays");
    assert!(daemon::config_path(&w.dir()).exists());
    // Again, with no unit: nothing to remove, not a failure.
    let r = rt.block_on(remove(&w.host(&fake, false))).unwrap();
    assert_eq!(r["action"], "removed");
}

/// The page can't answer the dialog: no service command takes
/// `confirmed`, a path or a program (ui-contract.md § 5.6).
#[test]
fn connector_service_commands_take_no_confirmed_or_path() {
    let source = include_str!("../connector_service.rs");
    for name in [
        "connector_state",
        "connector_start",
        "connector_restart",
        "connector_turn_off",
        "connector_remove",
        "connector_keep_sharing",
    ] {
        let params = source
            .split(&format!("pub async fn {name}("))
            .nth(1)
            .and_then(|s| s.split(") ->").next())
            .unwrap_or_else(|| panic!("the {name} parameters"));
        for word in ["confirmed", "path", "program", "dir", "spec"] {
            assert!(!params.contains(word), "{name}: {params}");
        }
    }
}

/// errors.md § Connector service client codes lists this module's own
/// codes, no more, no less.
#[test]
fn connector_service_documented_codes_are_the_ones_found() {
    const DOC: &str = include_str!("../../../../../docs/protocol/errors.md");
    let section = DOC
        .split("\n## Connector service client codes (B only)")
        .nth(1)
        .expect("errors.md has the section");
    let section = section.split("\n## ").next().unwrap_or(section);
    let mut documented: Vec<&str> = section
        .lines()
        .filter_map(|l| l.strip_prefix("| `"))
        .filter_map(|l| l.split_once("` |").map(|(c, _)| c))
        .collect();
    documented.sort_unstable();
    let mut found = code::ALL.to_vec();
    found.sort_unstable();
    assert_eq!(documented, found);
}

/// G10 (S-2): the install, not only the switch, refuses a program that sits
/// in Downloads: nothing asked, nothing installed.
#[test]
fn connector_service_install_refuses_a_program_in_downloads() {
    let rt = rt();
    let w = World::new();
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let mut host = w.host(&fake, false);
    let downloads = w.home.path().join("Downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    let p = downloads.join("batonly");
    std::fs::write(&p, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    host.program_dirs = vec![downloads];
    let asked = Arc::new(Mutex::new(Vec::new()));
    let e = rt
        .block_on(install(&host, dialog(Answer::Yes, &asked)))
        .unwrap_err();
    assert_eq!(e.code, code::APP_LOCATION);
    assert!(asked.lock().unwrap().is_empty());
    assert!(!fake.ran("launchctl bootstrap"));
}

/// G10 (S-4, R-3): a stop that fails is an error the window shows (the
/// update is not installed), not a log line.
#[test]
fn connector_service_a_failed_stop_is_an_error() {
    let rt = rt();
    let w = World::new();
    w.install_unit();
    let running = [(true, "\tstate = running\n"); 8];
    let fake = Fake::failing(&[USER_T]).then(GUI_T, &running).then(
        "launchctl bootout gui/501/ai.batonly.connector",
        &[(false, "no")],
    );
    let r = rt.block_on(stop_if_running(&w.host(&fake, true)));
    assert_eq!(
        r,
        Err(StopFailed {
            words: STOP_FAILED_TEXT.to_owned(),
            resume: true
        })
    );
}

impl World {
    /// A unit for `exe`, bound to the file as it is now (as the app writes
    /// it), or not bound (as the terminal writes it).
    fn unit_for(&self, exe: &Path, bound: bool) {
        let mut spec = ServiceSpec::new(exe.to_owned(), self.dir(), vec![]).unwrap();
        if bound {
            spec = spec.bound_when(true).unwrap();
        }
        let mut fake = Fake::default();
        let mut e = Env {
            platform: Platform::Launchd,
            home: self.home.path().to_owned(),
            xdg_config_home: None,
            runner: &mut fake,
            log: Vec::new(),
        };
        service::install(&mut e, &spec, true).unwrap();
    }
}

/// G16 (S-1, R-2): at app start a unit THIS APP wrote whose program is not
/// the copy it was bound to (gone, or another file at the path) is taken
/// away and switched off, so installing the app again does not bring
/// sharing back by itself; a unit set up from the terminal, one bound to a
/// program that is still the same, and no unit are left alone.
#[test]
fn connector_service_a_leftover_unit_is_removed_at_start_only_when_bound_and_changed() {
    let w = World::new();
    let fake = Fake::failing(&[GUI_T, USER_T]);
    assert!(!clear_stale_unit(&w.host(&fake, false)), "no unit");
    let exe = w.program();
    // Set up from the terminal: not bound, never touched (even if gone).
    w.unit_for(Path::new("/b/batonly"), false);
    assert!(!clear_stale_unit(&w.host(&fake, false)));
    assert!(w.unit().exists());
    // Bound, and the same file: left.
    w.unit_for(&exe, true);
    assert!(!clear_stale_unit(&w.host(&fake, false)));
    assert!(w.unit().exists());
    // Another file at the same path (dragged away, installed again).
    let other = exe.with_file_name("batonly.new");
    std::fs::write(&other, "#!/bin/sh\n").unwrap();
    std::fs::rename(&other, &exe).unwrap();
    assert!(clear_stale_unit(&w.host(&fake, false)));
    assert!(!w.unit().exists());
    assert!(fake.ran("launchctl disable"));
    assert!(w.dir().exists(), "the data stays");
}

/// G16 (R-3): after an update the service is written again for the new
/// program file, so the connector that starts is bound to it; a unit set up
/// from the terminal is only started.
// macOS only: the app writes the binding only there.
#[cfg(target_os = "macos")]
#[test]
fn connector_service_start_after_update_binds_the_new_file() {
    let rt = rt();
    let w = World::new();
    let exe = w.program();
    w.unit_for(&exe, true);
    let other = exe.with_file_name("batonly.new");
    std::fs::write(&other, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&other, &exe).unwrap();
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let host = w.host(&fake, false);
    assert!(
        rt.block_on(start_after_update(&host, Before::Running))
            .is_ok()
    );
    let now = service::program_identity(&exe).unwrap();
    let text = std::fs::read_to_string(w.unit()).unwrap();
    assert!(text.contains(&now), "the unit names the new file");
    assert!(fake.ran("launchctl bootstrap"));
}

impl World {
    /// The config of a Hermes setup whose model key is read from a file (and
    /// may still name a variable), for the key guard.
    fn key_file_config(&self, env_line: &str) {
        let c = daemon::config_path(&self.dir());
        std::fs::write(
            c,
            format!(
                "[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"m\"\n{env_line}api_key_file = \"/k/key\"\n[[agents]]\nid = \"a\"\n"
            ),
        )
        .unwrap();
    }

    /// A unit for `exe` that sets the given variables (an old one that copied
    /// the model key), bound or not.
    fn unit_with_vars(&self, exe: &Path, bound: bool, vars: &[&str]) {
        let vars = vars
            .iter()
            .map(|v| ((*v).into(), "old-secret".into()))
            .collect();
        let mut spec = ServiceSpec::new(exe.to_owned(), self.dir(), vars).unwrap();
        if bound {
            spec = spec.bound_when(true).unwrap();
        }
        let mut fake = Fake::default();
        let mut e = Env {
            platform: Platform::Launchd,
            home: self.home.path().to_owned(),
            xdg_config_home: None,
            runner: &mut fake,
            log: Vec::new(),
        };
        service::install(&mut e, &spec, true).unwrap();
    }
}

/// G14n (A-N1): a service set up from the terminal that still holds the model
/// key in its unit is refused after an update, and the window is told the
/// cause in plain words (not the general "could not be started").
#[test]
fn connector_service_an_update_names_the_key_left_in_a_terminal_unit() {
    let rt = rt();
    let w = World::new();
    let exe = w.program();
    w.key_file_config("");
    w.unit_with_vars(&exe, false, &["OPENROUTER_API_KEY"]);
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let host = w.host(&fake, false);
    let e = rt
        .block_on(start_after_update(&host, Before::Running))
        .unwrap_err();
    assert_eq!(e, KEY_IN_UNIT_TEXT);
    assert!(!e.contains("old-secret"));
    assert!(!fake.ran("launchctl bootstrap"), "nothing was loaded");
    // Any failure that is not a refusal keeps the general sentence.
    let words = start_failed_words(&coded("service_manager_failed", Value::Null));
    assert_eq!(words, START_FAILED_TEXT);
    // The other problems of the same code are a refusal: the tip's words, not
    // the key sentence and not the general one. The key sentence comes first.
    for problem in ["drop_in", "fragment", "link"] {
        let e = coded("service_unit_unsafe", json!({"problem": problem}));
        assert_eq!(start_failed_words(&e), START_REFUSED_TEXT, "{problem}");
    }
    let key = coded(
        "service_unit_unsafe",
        json!({"problem": "model_key_in_unit"}),
    );
    assert_eq!(start_failed_words(&key), KEY_IN_UNIT_TEXT);
    assert_ne!(KEY_IN_UNIT_TEXT, START_REFUSED_TEXT);
    assert!(KEY_IN_UNIT_TEXT.contains("Quit and open Batonly"));
}

/// An around-install connector over the real service calls, with the stop
/// and the install given: how the update's two other ends (a stop that did
/// not work, an install that did not) meet a unit holding the model key.
struct Around {
    host: Host<Fake>,
    stop: Result<Before, String>,
}

impl crate::updates::ConnectorAroundInstall for Around {
    fn stop(&self) -> impl Future<Output = Result<Before, crate::updates::StopFailed>> + Send {
        let r = self
            .stop
            .clone()
            .map_err(|words| crate::updates::StopFailed {
                words,
                resume: true,
            });
        async move { r }
    }
    fn start(&self, before: Before) -> impl Future<Output = Result<(), String>> + Send {
        start_after_update(&self.host, before)
    }
    fn resume(&self) -> impl Future<Output = Resume> + Send {
        resume_service(&self.host)
    }
    fn why_not_back(&self) -> impl Future<Output = Option<&'static str>> + Send {
        key_left_in_unit(&self.host)
    }
}

/// G14n (S-2): when sharing cannot be brought back because the unit holds the
/// model key, the update's error says so: after a stop that did not work
/// (with the usual "may be off" words) and after an install that did not.
/// Without the key in the unit, neither adds the sentence.
#[test]
fn connector_service_the_other_update_ends_name_the_key_left_in_a_unit() {
    use crate::updates::around_install;
    let rt = rt();
    for (key_in_unit, stop_fails) in [(true, true), (true, false), (false, true), (false, false)] {
        let w = World::new();
        let exe = w.program();
        w.key_file_config("");
        w.unit_with_vars(
            &exe,
            false,
            if key_in_unit {
                &["OPENROUTER_API_KEY"]
            } else {
                &[]
            },
        );
        let fake = Fake::failing(&[GUI_T, USER_T]);
        let around = Around {
            host: w.host(&fake, false),
            stop: if stop_fails {
                Err("stop failed.".to_owned())
            } else {
                Ok(Before::Running)
            },
        };
        let r: Result<(), String> = rt.block_on(around_install(&around, || {
            if stop_fails {
                Ok(())
            } else {
                Err("the install failed".to_owned())
            }
        }));
        let words = r.unwrap_err();
        assert_eq!(
            words.contains(KEY_IN_UNIT_WHY),
            key_in_unit,
            "{key_in_unit} {stop_fails}: {words}"
        );
        let first = if stop_fails {
            "stop failed."
        } else {
            "the install failed"
        };
        assert!(words.starts_with(first), "{words}");
        // The usual words stay, and the cause comes after them (#1232 N-3).
        if key_in_unit {
            let usual = words.find(crate::updates::REFUSED_NOT_BROUGHT_BACK);
            assert!(
                usual.is_some_and(|at| Some(at) < words.find(KEY_IN_UNIT_WHY)),
                "{words}"
            );
        }
    }
}

/// G14n (A-N2): a unit that is both bound (the app wrote it) and under the
/// key guard: it is rewritten without the key and started; with no key in it
/// it starts as it is; and a config that names the binding's variable as the
/// key's variable does not make the bound unit refused.
#[cfg(target_os = "macos")]
#[test]
fn connector_service_a_bound_unit_and_the_key_guard_work_together() {
    let rt = rt();
    // An old bound unit that holds the key: rewritten clean, then started.
    let w = World::new();
    let exe = w.program();
    w.key_file_config("api_key_env = \"OPENROUTER_API_KEY\"\n");
    w.unit_with_vars(&exe, true, &["OPENROUTER_API_KEY"]);
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let host = w.host(&fake, false);
    assert!(
        rt.block_on(start_after_update(&host, Before::Running))
            .is_ok()
    );
    let text = std::fs::read_to_string(w.unit()).unwrap();
    assert!(
        !text.contains("OPENROUTER_API_KEY"),
        "the key is gone from the unit"
    );
    assert!(text.contains("BATONLY_BOUND_PROGRAM"), "still bound");
    assert!(fake.ran("launchctl bootstrap"));
    // A bound unit with no key in it, the key in a file: starts as written.
    let w = World::new();
    let exe = w.program();
    w.key_file_config("");
    w.unit_with_vars(&exe, true, &[]);
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let host = w.host(&fake, false);
    assert!(
        rt.block_on(start_after_update(&host, Before::Running))
            .is_ok()
    );
    assert!(fake.ran("launchctl bootstrap"));
    // The binding's own variable named as the key variable never refuses it.
    let w = World::new();
    let exe = w.program();
    w.key_file_config("api_key_env = \"BATONLY_BOUND_PROGRAM\"\n");
    w.unit_with_vars(&exe, true, &[]);
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let host = w.host(&fake, false);
    assert!(
        rt.block_on(start_after_update(&host, Before::Running))
            .is_ok()
    );
    assert!(fake.ran("launchctl bootstrap"));
}

/// G10: switching Keep sharing off before any service exists is not an
/// error (a first run that declines): `already_stopped`, nothing run.
#[test]
fn connector_service_keep_sharing_off_without_a_unit_is_already_stopped() {
    let rt = rt();
    let w = World::new();
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let r = rt
        .block_on(keep_sharing(
            &w.host(&fake, false),
            false,
            dialog(Answer::Yes, &asked),
        ))
        .unwrap();
    assert_eq!(r["action"], "already_stopped");
    assert!(!fake.ran("launchctl disable") && !fake.ran("launchctl bootout"));
}

const PRINT_DISABLED: &str = "launchctl print-disabled gui/501";
const OFF: &str = "\t\"ai.batonly.connector\" => disabled\n";
const ON: &str = "\t\"ai.batonly.connector\" => enabled\n";
const RUNNING: &str = "\tstate = running\n";

/// G10b (B-1, N-7): a resume does not take a job that is merely still there
/// for one that runs: it waits until the old job is gone, then bootstraps,
/// and never runs `launchctl enable`.
#[test]
fn connector_service_resume_waits_for_the_old_job_then_bootstraps() {
    let rt = rt();
    let w = World::new();
    w.install_unit();
    // The job answers "loaded, running" twice, then is gone; its `bootout`
    // is answered with an error (it is still ending).
    let fake = Fake::failing(&[USER_T, "launchctl bootout"])
        .then(GUI_T, &[(true, RUNNING), (true, RUNNING), (false, "")])
        .output(PRINT_DISABLED, ON);
    assert_eq!(
        rt.block_on(resume_service(&w.host(&fake, true))),
        Resume::Back
    );
    let calls = fake.calls();
    let at = |p: &str| calls.iter().position(|c| c.starts_with(p));
    assert!(at("launchctl bootout").unwrap() < at("launchctl bootstrap").unwrap());
    assert!(!fake.ran("launchctl enable"), "a resume never enables");
}

/// G10b (B-1): a job that never goes away is not brought back: the answer
/// is a failure (the window says so), and nothing is bootstrapped.
#[test]
fn connector_service_resume_reports_a_job_that_never_ends() {
    let rt = rt();
    let w = World::new();
    w.install_unit();
    let fake = Fake::failing(&[USER_T, "launchctl bootout"])
        .output(GUI_T, RUNNING)
        .output(PRINT_DISABLED, ON);
    assert_eq!(
        rt.block_on(resume_service(&w.host(&fake, true))),
        Resume::Failed
    );
    assert!(!fake.ran("launchctl bootstrap"));
    assert!(!fake.ran("launchctl enable"));
}

/// G10b (S-1, N-7): the states a resume meets: switch on or off, job loaded
/// or not. A switch that is off is left off and nothing is run; only an
/// unloaded or ended job under a switch that is on is loaded, without
/// `enable`.
#[test]
fn connector_service_resume_follows_the_switch_and_never_enables() {
    let rt = rt();
    for (switch, loaded, want, bootstrapped) in [
        (ON, false, Resume::Back, true),
        (ON, true, Resume::Back, true),
        (OFF, false, Resume::Off, false),
        (OFF, true, Resume::Off, false),
    ] {
        let w = World::new();
        w.install_unit();
        let fake = if loaded {
            // Loaded, then gone after its `bootout`.
            Fake::failing(&[USER_T]).then(GUI_T, &[(true, RUNNING), (false, "")])
        } else {
            Fake::failing(&[GUI_T, USER_T])
        }
        .output(PRINT_DISABLED, switch);
        assert_eq!(
            rt.block_on(resume_service(&w.host(&fake, true))),
            want,
            "{switch} {loaded}"
        );
        assert_eq!(fake.ran("launchctl bootstrap"), bootstrapped);
        assert!(!fake.ran("launchctl enable"), "{switch} {loaded}");
        if want == Resume::Off {
            assert!(
                !fake.ran("launchctl bootout"),
                "a switched-off job is not touched"
            );
        }
    }
}

/// G10b (S-2, N-d): a service that is refused (gone, changed, not ours) is
/// answered at once as a refusal, with nothing waited for or run.
#[test]
fn connector_service_resume_answers_a_refusal_at_once() {
    let rt = rt();
    let w = World::new();
    // No unit at all.
    let fake = Fake::failing(&[GUI_T, USER_T]);
    assert_eq!(
        rt.block_on(resume_service(&w.host(&fake, true))),
        Resume::Refused
    );
    // A unit edited since the app wrote it.
    w.install_unit();
    let text = std::fs::read_to_string(w.unit()).unwrap();
    std::fs::write(w.unit(), format!("{text}\n<!-- edited -->\n")).unwrap();
    assert_eq!(
        rt.block_on(resume_service(&w.host(&fake, true))),
        Resume::Refused
    );
    assert!(!fake.ran("launchctl bootout") && !fake.ran("launchctl bootstrap"));
    // And the refusal is told to the window in its own words.
    assert!(crate::updates::REFUSED_NOT_BROUGHT_BACK.contains("Sharing is off"));
}

/// G10b (N-6, N-b): a state read that cannot even be run refuses the update
/// with nothing to bring back: no `bootout`, no `bootstrap`, no `enable`.
#[test]
fn connector_service_a_state_that_cannot_be_read_runs_nothing() {
    let rt = rt();
    let w = World::new();
    w.install_unit();
    let fake = Fake::default().unrunnable("launchctl print");
    let r = rt.block_on(stop_if_running(&w.host(&fake, true)));
    assert_eq!(
        r,
        Err(StopFailed {
            words: STOP_FAILED_TEXT.to_owned(),
            resume: false
        })
    );
    for c in [
        "launchctl bootout",
        "launchctl bootstrap",
        "launchctl enable",
    ] {
        assert!(!fake.ran(c), "{c}");
    }
}

/// G10b (N-b): a service the person switched off is `Before::Nothing`:
/// nothing is run, and an update never touches it.
#[test]
fn connector_service_a_switched_off_service_is_left_alone() {
    let rt = rt();
    let w = World::new();
    w.install_unit();
    let fake = Fake::failing(&[GUI_T, USER_T]).output(PRINT_DISABLED, OFF);
    assert_eq!(
        rt.block_on(stop_if_running(&w.host(&fake, true))),
        Ok(Before::Nothing)
    );
    assert!(!fake.ran("launchctl bootout") && !fake.ran("launchctl enable"));
}

/// G10b (S-1): after an install the service is loaded again only while the
/// switch is on, and never with `enable`.
#[cfg(target_os = "macos")]
#[test]
fn connector_service_start_after_update_does_not_undo_a_switch_off() {
    let rt = rt();
    let w = World::new();
    let exe = w.program();
    w.unit_for(&exe, true);
    let fake = Fake::failing(&[GUI_T, USER_T]).output(PRINT_DISABLED, OFF);
    assert!(
        rt.block_on(start_after_update(&w.host(&fake, false), Before::Running))
            .is_ok()
    );
    assert!(!fake.ran("launchctl bootstrap") && !fake.ran("launchctl enable"));
    // Switch on: loaded, still without `enable`.
    let fake = Fake::failing(&[GUI_T, USER_T]).output(PRINT_DISABLED, ON);
    assert!(
        rt.block_on(start_after_update(&w.host(&fake, false), Before::Running))
            .is_ok()
    );
    assert!(fake.ran("launchctl bootstrap") && !fake.ran("launchctl enable"));
}

/// G10b (S-2): an update whose service is refused at the start says why
/// (and says sharing is off), not the generic words.
#[test]
fn connector_service_start_after_update_names_a_refusal() {
    let rt = rt();
    let w = World::new();
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let r = rt.block_on(start_after_update(&w.host(&fake, false), Before::Running));
    assert_eq!(r, Err(START_REFUSED_TEXT.to_owned()));
    assert!(!fake.ran("launchctl bootstrap"));
}

/// G10b (N-4, N-c): an idle job is taken out of launchd in the stop step,
/// before the files change; the write after the install only writes the
/// unit (no `bootout`, no `bootstrap`).
#[test]
fn connector_service_an_idle_job_is_unloaded_before_the_install() {
    let rt = rt();
    let w = World::new();
    let exe = w.program();
    w.unit_for(&exe, true);
    let fake = Fake::failing(&[USER_T]).output(GUI_T, "\tstate = waiting\n");
    let host = w.host(&fake, false);
    assert_eq!(rt.block_on(stop_if_running(&host)), Ok(Before::Idle));
    assert!(fake.ran("launchctl bootout gui/501/ai.batonly.connector"));
    let before = fake.calls().len();
    assert!(rt.block_on(start_after_update(&host, Before::Idle)).is_ok());
    let later: Vec<String> = fake.calls().split_off(before);
    assert!(
        later
            .iter()
            .all(|c| !c.starts_with("launchctl bootout") && !c.starts_with("launchctl bootstrap")),
        "written, not started: {later:?}"
    );
}

/// G14E-S7: with two connector folders the lookup names the other one, or
/// none; the update still stops the service, from its own unit's folder.
#[test]
fn connector_service_the_update_stops_the_units_folder_whatever_the_lookup_says() {
    let rt = rt();
    let w = World::new();
    w.install_unit();
    let fake = Fake::failing(&[USER_T]).output(GUI_T, "\tstate = running\n");
    let mut host = w.host(&fake, true);
    host.locate = Arc::new(|| {
        Err(discovery::Coded {
            code: discovery::DATA_DIR_AMBIGUOUS,
            params: Map::new(),
        })
    });
    // The fake's job never ends: refused, and to be brought back (#1277 N-5).
    let r = rt.block_on(stop_if_running(&host));
    assert!(matches!(&r, Err(f) if f.resume), "{r:?}");
    assert!(fake.ran("launchctl bootout gui/501/ai.batonly.connector"));
}

/// G14A2-1: the lookup names another folder than the unit does; turning off
/// and removing still act on the unit's own.
#[test]
fn connector_service_off_and_remove_act_on_the_units_folder() {
    let rt = rt();
    let w = World::new();
    w.install_unit();
    let other = tempfile::tempdir().unwrap();
    write_config(other.path());
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let mut host = w.host(&fake, false);
    let dir = std::path::absolute(other.path()).unwrap();
    host.locate = Arc::new(move || {
        Ok(Found {
            dir: dir.clone(),
            set_up: true,
            running: true,
            source: Source::Default,
            notes: Vec::new(),
        })
    });
    let r = rt.block_on(turn_off(&host)).unwrap();
    assert_eq!(r["action"], "disabled");
    let r = rt.block_on(remove(&host)).unwrap();
    assert_eq!(r["data_dir"], w.dir().to_string_lossy().as_ref());
    assert!(!w.unit().exists());
}

/// G14A2-1: the data folder deleted by hand: the state is not "never set
/// up", the service can be turned off and removed, no folder is said kept
/// and none is made again.
#[test]
fn connector_service_a_deleted_data_folder_leaves_off_and_remove() {
    let rt = rt();
    let w = World::new();
    w.install_unit();
    let dir = w.dir();
    std::fs::remove_dir_all(&dir).unwrap();
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let mut host = w.host(&fake, false);
    let gone = dir.clone();
    host.locate = Arc::new(move || {
        Ok(Found {
            dir: gone.clone(),
            set_up: false,
            running: false,
            source: Source::Default,
            notes: Vec::new(),
        })
    });
    let st = rt.block_on(current(&host, None)).unwrap();
    assert!(
        matches!(&st.state, State::Refused { code, .. } if code == "service_not_set_up"),
        "{st:?}"
    );
    let r = rt.block_on(keep_sharing(&host, false, |_| async {
        panic!("no question for off")
    }));
    assert_eq!(r.unwrap()["action"], "disabled");
    let r = rt.block_on(remove(&host)).unwrap();
    assert_eq!(r["data_dir"], Value::Null);
    assert!(!w.unit().exists());
    assert!(!dir.exists(), "nothing was made again");
    // With no unit left it reads as never set up.
    let st = rt.block_on(current(&host, None)).unwrap();
    assert_eq!(st.state, State::NotSetUp);
}

#[test]
fn connector_service_the_install_question_names_the_program_that_runs() {
    let spec = ServiceSpec {
        exe: PathBuf::from("/apps/Batonly/batonly.exe"),
        data_dir: PathBuf::from("/data"),
        env: Vec::new(),
    };
    let unit = Path::new("/record");
    let windows = install_question(Some("Batonly Connector (S-1)"), &spec, unit, &[]).message;
    // C48: no program path, no command line.
    assert!(
        !windows.contains("--data-dir") && !windows.contains(".exe") && !windows.contains("/data"),
        "{windows}"
    );
    // The first words say what it does, with no "install" and no account id.
    assert!(
        windows.starts_with("Batonly keeps sharing while this window is closed"),
        "{windows}"
    );
    assert!(
        !windows.to_lowercase().contains("install") && !windows.contains("S-1-"),
        "{windows}"
    );
    let mac = install_question(None, &spec, unit, &[]).message;
    assert!(
        !mac.contains("connector run") && !mac.contains("--data-dir") && !mac.contains("/data"),
        "{mac}"
    );
    // #1319: the same words on every system, with no install, download or
    // service, and the "Turn on" button.
    for text in [&windows, &mac] {
        let lower = text.to_lowercase();
        for word in ["install", "download", "service"] {
            assert!(!lower.contains(word), "{word}: {text}");
        }
        assert!(
            text.starts_with("Batonly keeps sharing while this window is closed"),
            "{text}"
        );
    }
    let q = install_question(None, &spec, unit, &[]);
    assert_eq!(
        (q.title, q.yes),
        ("Keep sharing when the app is closed?", "Turn on")
    );
}

/// #1319: every sentence these screens show about turning sharing on,
/// restarting it, or bringing it back after an update says neither
/// "service" nor "install", on any system, a Linux unit's `.service` path
/// included. The update's own "the update was installed" is about the app's
/// update, not sharing, and is the only "install" left.
#[test]
fn connector_service_no_sharing_text_says_service_or_install() {
    let spec = ServiceSpec {
        exe: PathBuf::from("/opt/batonly/batonly"),
        data_dir: PathBuf::from("/home/ada/.config/batonly"),
        env: Vec::new(),
    };
    let dir = spec.data_dir.clone();
    let unit = Path::new("/home/ada/.config/systemd/user/batonly-connector.service");
    let mac = Path::new("/Users/ada/Library/LaunchAgents/ai.batonly.connector.plist");
    let mut texts = Vec::new();
    for task in [None, Some("Batonly Connector (S-1-5-21-1)")] {
        for u in [unit, mac] {
            texts.push(install_question(task, &spec, u, &[]).message);
            for restart in [false, true] {
                let q = turn_on_question(&dir, u, restart, task);
                texts.push(format!("{} {} {}", q.title, q.message, q.yes));
            }
        }
    }
    // C48: no folder and no file is named.
    for t in &texts {
        assert!(!t.contains("/home/ada") && !t.contains("/Users/ada"), "{t}");
    }
    for t in [
        KEY_IN_UNIT_TEXT,
        KEY_IN_UNIT_WHY,
        START_REFUSED_TEXT,
        START_FAILED_TEXT,
        STOP_FAILED_TEXT,
        NOTE_NOT_SAVED_TEXT,
        FOLDER_UNKNOWN_TEXT,
        TASK_UNREAD_TEXT,
        BACK_AFTER_UPDATE_TEXT,
        OFF_AFTER_UPDATE_TEXT,
        NOT_BACK_AFTER_UPDATE_TEXT,
        // What the update window adds about sharing.
        crate::updates::STATE_UNKNOWN,
        crate::updates::NOT_BROUGHT_BACK,
        crate::updates::REFUSED_NOT_BROUGHT_BACK,
        crate::updates::STILL_RUNNING,
        crate::updates::LEFT_OFF,
    ] {
        texts.push(t.to_owned());
    }
    for text in &texts {
        let words = text
            .to_lowercase()
            .replace("the update was installed", "")
            .replace("the update was not installed", "");
        for word in ["service", "install"] {
            assert!(!words.contains(word), "{word}: {text}");
        }
    }
}

/// [`UpdatePause`] over the fake computer.
struct PcUpdate(Host<Fake>);

impl crate::updates::ConnectorAroundInstall for PcUpdate {
    fn stop(&self) -> impl Future<Output = Result<Before, crate::updates::StopFailed>> + Send {
        stop_if_running(&self.0)
    }
    fn start(&self, before: Before) -> impl Future<Output = Result<(), String>> + Send {
        start_after_update(&self.0, before)
    }
    fn resume(&self) -> impl Future<Output = Resume> + Send {
        resume_service(&self.0)
    }
}

/// An installed, running computer whose update will be asked for.
fn sharing_pc(rt: &tokio::runtime::Runtime) -> Pc {
    let pc = Pc::new();
    pc.install(rt);
    pc.exports(true);
    pc.running(true);
    pc
}

fn update_error(rt: &tokio::runtime::Runtime, pc: &Pc) -> String {
    rt.block_on(crate::updates::around_install(&PcUpdate(pc.host()), || {
        Ok::<(), String>(())
    }))
    .unwrap_err()
}

/// G10w-S1: never "off" while a connector still runs.
#[test]
fn connector_service_windows_a_connector_that_will_not_stop_is_not_called_off() {
    let rt = rt();
    let pc = sharing_pc(&rt);
    {
        let mut f = pc.fake.0.lock().unwrap();
        f.ignores_stop = true;
        f.failing = vec!["schtasks /End".to_owned()];
    }
    let words = update_error(&rt, &pc);
    assert!(words.contains("Sharing is still running"), "{words}");
    assert!(!words.contains("Sharing is off"), "{words}");
}

/// G10w-S2: a note that cannot be saved stops nothing and says so.
#[test]
fn connector_service_windows_a_note_that_cannot_be_saved_stops_nothing() {
    let rt = rt();
    let pc = sharing_pc(&rt);
    std::fs::create_dir_all(pc.note()).unwrap();
    assert_eq!(update_error(&rt, &pc), NOTE_NOT_SAVED_TEXT);
    assert!(!pc.did("polite stop") && !pc.did("/End"));
}

/// G14E-S7 on Windows: the app's start acts on the folder the update stopped,
/// also when the lookup cannot name one.
#[test]
fn connector_service_windows_the_apps_start_uses_the_units_folder() {
    let rt = rt();
    let pc = sharing_pc(&rt);
    rt.block_on(stop_if_running(&pc.host())).unwrap();
    pc.exports(true);
    pc.fake.0.lock().unwrap().run_starts = true;
    let mut host = pc.host();
    host.locate = Arc::new(|| {
        Err(discovery::Coded {
            code: discovery::DATA_DIR_AMBIGUOUS,
            params: Map::new(),
        })
    });
    let words = rt.block_on(bring_back_after_update(&host));
    assert_eq!(words, Some(BACK_AFTER_UPDATE_TEXT));
    // Run, never switched on.
    assert!(pc.did("/Run") && !pc.did("/ENABLE"));
}

/// N3-N3: a task with no record and two folders refuses the update; with no
/// task there is nothing to stop.
#[test]
fn connector_service_windows_a_task_with_no_known_folder_refuses_the_update() {
    let rt = rt();
    let ambiguous = |pc: &Pc| {
        let mut host = pc.host();
        host.locate = Arc::new(|| {
            Err(discovery::Coded {
                code: discovery::DATA_DIR_AMBIGUOUS,
                params: Map::new(),
            })
        });
        host
    };
    let pc = sharing_pc(&rt);
    std::fs::remove_file(pc.host().unit().unwrap()).unwrap();
    let refused = rt.block_on(stop_if_running(&ambiguous(&pc))).unwrap_err();
    assert_eq!(refused.words, FOLDER_UNKNOWN_TEXT);
    assert!(!pc.did("/End") && !pc.did("polite stop"));
    // G10w3-S1: a task list that cannot be read. Someone who never set sharing
    // up (no folder, no record) is not held back; with a folder to doubt, or a
    // record, the update is refused in words of its own.
    let unread = |pc: &Pc| pc.fake.0.lock().unwrap().failing = vec!["schtasks /Query".to_owned()];
    let lookup_finds_nothing = |pc: &Pc| {
        let mut host = pc.host();
        host.locate = Arc::new(|| {
            Ok(Found {
                dir: PathBuf::from("/nowhere"),
                set_up: false,
                running: false,
                source: Source::Default,
                notes: Vec::new(),
            })
        });
        host
    };
    let never = Pc::new();
    unread(&never);
    assert_eq!(
        rt.block_on(stop_if_running(&lookup_finds_nothing(&never))),
        Ok(Before::Nothing)
    );
    let recorded = sharing_pc(&rt);
    std::fs::write(recorded.host().unit().unwrap(), "not a task").unwrap();
    unread(&recorded);
    let refused = rt
        .block_on(stop_if_running(&lookup_finds_nothing(&recorded)))
        .unwrap_err();
    assert_eq!(refused.words, TASK_UNREAD_TEXT);
    let two = Pc::new();
    unread(&two);
    let mut host = two.host();
    host.locate = Arc::new(|| {
        Err(Coded {
            code: discovery::DATA_DIR_AMBIGUOUS,
            params: Map::new(),
        })
    });
    let refused = rt.block_on(stop_if_running(&host)).unwrap_err();
    assert_eq!(refused.words, TASK_UNREAD_TEXT);
    // The same for a lookup that finds nothing.
    let nothing = |pc: &Pc| {
        let mut host = pc.host();
        host.locate = Arc::new(|| {
            Ok(Found {
                dir: PathBuf::from("/nowhere"),
                set_up: false,
                running: false,
                source: Source::Default,
                notes: Vec::new(),
            })
        });
        host
    };
    let pc = sharing_pc(&rt);
    std::fs::remove_file(pc.host().unit().unwrap()).unwrap();
    let refused = rt.block_on(stop_if_running(&nothing(&pc))).unwrap_err();
    assert_eq!(refused.words, FOLDER_UNKNOWN_TEXT);
    let none = Pc::new();
    none.no_task();
    assert_eq!(
        rt.block_on(stop_if_running(&nothing(&none))),
        Ok(Before::Nothing)
    );
    let none = Pc::new();
    none.no_task();
    let before = rt.block_on(stop_if_running(&ambiguous(&none)));
    assert_eq!(before, Ok(Before::Nothing));
}

/// G10w-B1: what the person is told at the app's start.
#[test]
fn connector_service_windows_the_apps_start_brings_sharing_back_and_says_so() {
    let rt = rt();
    let left = |enabled: bool, comes_up: bool| {
        let pc = sharing_pc(&rt);
        rt.block_on(stop_if_running(&pc.host())).unwrap();
        pc.exports(enabled);
        pc.fake.0.lock().unwrap().run_starts = comes_up;
        let words = rt.block_on(bring_back_after_update(&pc.host()));
        assert!(!pc.did("/ENABLE"));
        (words, pc)
    };
    let (words, pc) = left(true, true);
    assert_eq!(words, Some(BACK_AFTER_UPDATE_TEXT));
    assert!(pc.did("/Run") && !pc.note().exists());
    assert_eq!(rt.block_on(bring_back_after_update(&pc.host())), None);

    let (words, pc) = left(false, true);
    assert_eq!(words, Some(OFF_AFTER_UPDATE_TEXT));
    assert!(!pc.did("/Run") && !pc.note().exists());

    let (words, pc) = left(true, false);
    assert_eq!(words, Some(NOT_BACK_AFTER_UPDATE_TEXT));
    assert!(pc.note().exists());
}

#[test]
fn connector_service_windows_turning_on_asks_first_and_names_the_task() {
    let rt = rt();
    let pc = Pc::new();
    pc.install(&rt);
    pc.exports(true);
    let asked = Arc::new(Mutex::new(Vec::new()));
    rt.block_on(keep_sharing(&pc.host(), true, dialog(Answer::No, &asked)))
        .unwrap_err();
    assert!(!pc.did("/ENABLE") && !pc.did("/Run"));
    let message = asked.lock().unwrap()[0].message.clone();
    assert!(!message.contains("Starts from"), "{message}");
    // The account id is never shown to the person, nor install or service
    // words for a program they already have (#1319).
    assert!(!message.contains("S-1-5-21"), "{message}");
    assert!(
        !message.to_lowercase().contains("install") && !message.to_lowercase().contains("service"),
        "{message}"
    );
    let (ask, _) = yes();
    let r = rt.block_on(keep_sharing(&pc.host(), true, ask)).unwrap();
    assert_eq!(r["action"], "started");
    assert!(pc.did("/ENABLE") && pc.did("/Run"));
}

#[test]
fn connector_service_windows_off_and_remove_report_what_did_not_work() {
    let rt = rt();
    for failing in ["schtasks /Change", "schtasks /End"] {
        let pc = sharing_pc(&rt);
        {
            let mut f = pc.fake.0.lock().unwrap();
            f.ignores_stop = true;
            f.failing = vec![failing.to_owned()];
        }
        let e = rt.block_on(turn_off(&pc.host())).unwrap_err();
        assert_eq!(e.code, "service_manager_failed", "{failing}");
    }
    let pc = sharing_pc(&rt);
    let r = rt.block_on(remove(&pc.host())).unwrap();
    assert_eq!(r["action"], "removed");
    assert!(pc.did("/DISABLE") && pc.did("/Delete") && !pc.note().exists());
    // Windows has no variables in a task: no model key words.
    let pc = sharing_pc(&rt);
    assert_eq!(rt.block_on(key_left_in_unit(&pc.host())), None);
}

/// #1277 M-N2: the key left in a unit is found in the unit's own folder,
/// whatever the lookup says (two connector folders).
#[test]
fn connector_service_the_key_in_the_unit_is_found_whatever_the_lookup_says() {
    let rt = rt();
    let w = World::new();
    let exe = w.program();
    w.key_file_config("");
    w.unit_with_vars(&exe, false, &["OPENROUTER_API_KEY"]);
    let fake = Fake::default();
    let mut host = w.host(&fake, false);
    host.locate = Arc::new(|| {
        Err(discovery::Coded {
            code: discovery::DATA_DIR_AMBIGUOUS,
            params: Map::new(),
        })
    });
    assert_eq!(rt.block_on(key_left_in_unit(&host)), Some(KEY_IN_UNIT_WHY));
}

/// #1277 N-5: the start after an update and the resume act on the unit's
/// folder too when the lookup cannot say which folder is meant.
#[test]
fn connector_service_start_and_resume_use_the_units_folder_whatever_the_lookup_says() {
    let rt = rt();
    let w = World::new();
    w.install_unit();
    let fake = Fake::failing(&[GUI_T, USER_T, "launchctl bootout"]).output(PRINT_DISABLED, ON);
    let mut host = w.host(&fake, true);
    host.locate = Arc::new(|| {
        Err(discovery::Coded {
            code: discovery::DATA_DIR_AMBIGUOUS,
            params: Map::new(),
        })
    });
    assert_eq!(rt.block_on(resume_service(&host)), Resume::Back);
    let loads = || {
        let calls = fake.calls();
        calls
            .iter()
            .filter(|c| c.starts_with("launchctl bootstrap"))
            .count()
    };
    let resumed = loads();
    assert!(resumed > 0);
    let started = rt.block_on(start_after_update(&host, Before::Running));
    assert!(started.is_ok(), "{started:?}");
    assert!(loads() > resumed, "the start loaded nothing");
}

/// #1208 N-6 through the call: no home folder is known, so the service was
/// not read: the update is refused, nothing is run and nothing is to resume.
#[test]
fn connector_service_no_home_refuses_the_update_and_runs_nothing() {
    let rt = rt();
    let w = World::new();
    w.install_unit();
    let fake = Fake::default();
    let mut host = w.host(&fake, true);
    host.home = None;
    let r = rt.block_on(stop_if_running(&host));
    assert!(matches!(&r, Err(f) if !f.resume), "{r:?}");
    assert_eq!(fake.calls(), Vec::<String>::new());
}

/// #1288 S-1: with an older terms version stored, sharing installed earlier
/// can still be turned off and removed, with no control client; setting up,
/// starting and Keep sharing on stay refused.
#[test]
fn connector_service_old_terms_still_let_sharing_be_taken_away() {
    let old = crate::settings::Settings {
        terms: Some(crate::terms::Acceptance {
            version: "2026-11-24".to_owned(),
            accepted_at: 1,
        }),
        ..Default::default()
    };
    assert!(!crate::terms::accepted(&old));
    // The state the app starts with until the terms are accepted.
    let before = crate::approvals::Approvals::new(false);
    assert!(matches!(client_if_any(&before, false), Ok(None)));
    let refused = |r: Option<DecideError>| r.map(|e| e.code);
    assert_eq!(
        refused(client_if_any(&before, true).err()).as_deref(),
        Some("no_connector")
    );
    assert_eq!(
        refused(client(&before).err()).as_deref(),
        Some("no_connector")
    );

    let rt = rt();
    let w = World::new();
    w.install_unit();
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let r = rt.block_on(turn_off(&w.host(&fake, false))).unwrap();
    assert_eq!(r["action"], "disabled");
    let r = rt.block_on(remove(&w.host(&fake, false))).unwrap();
    assert_eq!(r["action"], "removed");
    assert!(!w.unit().exists());

    let source = include_str!("../connector_service.rs");
    let body = |name: &str| {
        let rest = &source[source.find(&format!("pub async fn {name}(")).unwrap()..];
        &rest[..rest.find("\n}\n").unwrap()]
    };
    for name in ["connector_state", "connector_turn_off", "connector_remove"] {
        assert!(body(name).contains("client_if_any("), "{name}");
        assert!(!body(name).contains("client(&approvals)"), "{name}");
        assert!(!body(name).contains("terms::require"), "{name}");
    }
    for name in ["connector_start", "connector_restart"] {
        assert!(body(name).contains("terms::require(&app)"), "{name}");
        assert!(body(name).contains("client(&approvals)?"), "{name}");
    }
    assert!(body("connector_keep_sharing").contains("terms::require(&app)"));
}

/// #1291 S-A, N-3: through `install`, a program found as a link is written as
/// the file that was checked, not as the link.
#[cfg(unix)]
#[test]
fn connector_service_install_writes_the_path_that_was_checked() {
    let rt = rt();
    let w = World::new();
    let real = w.program().canonicalize().unwrap();
    let bin = tempfile::tempdir().unwrap();
    let link = bin.path().join("batonly");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let mut host = w.host(&fake, false);
    host.program_dirs = vec![bin.path().to_owned()];
    rt.block_on(install(&host, dialog(Answer::Yes, &asked)))
        .unwrap();
    let text = std::fs::read_to_string(w.unit()).unwrap();
    assert!(
        text.contains(&format!("<string>{}</string>", real.display())),
        "{text}"
    );
    assert!(!text.contains(&link.display().to_string()), "{text}");
}

/// G10w4-S1 (#1291 O-1): with no home folder known the record cannot be looked
/// at, so "never set up" cannot be said: the update is refused, nothing is
/// run, and there is nothing to bring back.
#[test]
fn connector_service_windows_no_home_and_no_folder_refuses_the_update() {
    let rt = rt();
    let pc = Pc::new();
    let mut host = pc.host();
    host.home = None;
    host.locate = Arc::new(|| {
        Ok(Found {
            dir: PathBuf::from("/nowhere"),
            set_up: false,
            running: false,
            source: Source::Default,
            notes: Vec::new(),
        })
    });
    let refused = rt.block_on(stop_if_running(&host)).unwrap_err();
    assert_eq!(refused.words, TASK_UNREAD_TEXT);
    assert!(!refused.resume);
    assert!(!pc.did("/End") && !pc.did("polite stop"));
}

/// #1291 S-A: a `PATH` link kept in a place that goes away does not lead the
/// service's `PATH` either; one in a lasting place does.
#[cfg(unix)]
#[test]
fn connector_service_path_lead_skips_a_link_that_goes_away() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let judged = home.join("opt/batonly");
    std::fs::create_dir_all(judged.parent().unwrap()).unwrap();
    std::fs::write(&judged, "x").unwrap();
    let link = |at: &str| {
        let p = home.join(at);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&judged, &p).unwrap();
        p
    };
    let gone = link("Downloads/bin/batonly");
    assert_eq!(path_lead(&gone, &judged, Some(&home)), judged);
    let kept = link("brew/bin/batonly");
    assert_eq!(path_lead(&kept, &judged, Some(&home)), kept);
}

/// #1296 N-1: the library's pick never replaces the judged program, and a
/// judged path the binding step would resolve elsewhere is refused.
#[cfg(unix)]
#[test]
fn connector_service_pinned_spec_writes_the_judged_path_or_refuses() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let judged = home.join("opt/batonly");
    let link = home.join("brew/bin/batonly");
    for p in [&judged, &link] {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    }
    std::fs::write(&judged, "x").unwrap();
    std::os::unix::fs::symlink(&judged, &link).unwrap();
    let env = vec![("PATH".to_owned(), "/usr/bin".to_owned())];
    let picked = ServiceSpec::new(link.clone(), home.join("data"), env).unwrap();
    // With no binding step (Linux) nothing else would undo the library's pick.
    let unbound = pinned_spec(picked.clone(), &judged, Some(&home), false, false).unwrap();
    assert_eq!(unbound.exe, judged);
    let spec = pinned_spec(picked.clone(), &judged, Some(&home), false, true).unwrap();
    assert_eq!(spec.exe, judged);
    let path = &spec.env.iter().find(|(k, _)| k == "PATH").unwrap().1;
    assert!(path.starts_with(&format!("{}:", link.parent().unwrap().display())));
    let refused = pinned_spec(picked, &link, Some(&home), false, true).unwrap_err();
    assert_eq!(refused.code, "service_bad_path");
}

/// #1296 N-3: a Cellar path is warned about once.
#[test]
fn connector_service_a_cellar_program_is_warned_about_once() {
    let mut warnings = Vec::new();
    cellar_warning(Path::new("/opt/batonly/batonly"), &mut warnings);
    assert_eq!(warnings, [] as [String; 0]);
    let cellar = Path::new("/home/linuxbrew/.linuxbrew/Cellar/batonly/1/bin/batonly");
    cellar_warning(cellar, &mut warnings);
    cellar_warning(cellar, &mut warnings);
    assert_eq!(warnings.len(), 1);
}

/// #1296 N-2: a record place that cannot be read is not "no record". (Unix:
/// a file where the record's folder goes; Windows calls that "not found".)
#[cfg(unix)]
#[test]
fn connector_service_windows_an_unreadable_record_place_refuses_the_update() {
    let rt = rt();
    let pc = Pc::new();
    pc.fake.0.lock().unwrap().failing = vec!["schtasks /Query".to_owned()];
    let mut host = pc.host();
    host.locate = Arc::new(|| {
        Ok(Found {
            dir: PathBuf::from("/nowhere"),
            set_up: false,
            running: false,
            source: Source::Default,
            notes: Vec::new(),
        })
    });
    let record = host.unit().unwrap();
    let folder = record.parent().unwrap();
    let _ = std::fs::remove_dir_all(folder);
    std::fs::create_dir_all(folder.parent().unwrap()).unwrap();
    std::fs::write(folder, "not a folder").unwrap();
    assert!(record.try_exists().is_err());
    let refused = rt.block_on(stop_if_running(&host)).unwrap_err();
    assert_eq!(refused.words, TASK_UNREAD_TEXT);
}

/// #1276 S2: the way back from a stopped unit that was changed by hand:
/// "Turn on" asks the install question and writes the unit again.
#[test]
fn connector_service_keep_sharing_writes_a_changed_unit_again() {
    let rt = rt();
    let w = World::new();
    w.install_unit();
    w.program();
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let host = w.host(&fake, false);
    let unit = host.unit().unwrap();
    let written = std::fs::read_to_string(&unit).unwrap();
    let changed = written.replace(
        "<key>KeepAlive</key>",
        "<key>Nice</key><integer>1</integer><key>KeepAlive</key>",
    );
    assert_ne!(changed, written);
    std::fs::write(&unit, &changed).unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let r = rt
        .block_on(keep_sharing(&host, true, dialog(Answer::Yes, &asked)))
        .unwrap();
    assert_eq!(r["action"], "installed");
    assert_eq!(asked.lock().unwrap().len(), 1);
    assert!(
        !std::fs::read_to_string(&unit)
            .unwrap()
            .contains("<key>Nice</key>")
    );
}

/// #1351: a setup on `platform`: an OpenClaw one (`OK_CFG`) or a Hermes one
/// without `hermes_bin`, both of which find their program on the unit's
/// `PATH`.
#[cfg(unix)]
fn path_world(hermes: bool) -> World {
    let w = World::new();
    if hermes {
        std::fs::write(
            daemon::config_path(&w.dir()),
            "[runtime]\nkind = \"hermes\"\n[[agents]]\nid = \"a\"\n",
        )
        .unwrap();
    }
    w
}

#[cfg(unix)]
impl World {
    /// The unit a terminal install wrote for `exe` on `platform`, recording
    /// `path` as its `PATH`, bound (as the app writes it) or not.
    fn unit_with_path(&self, platform: Platform, exe: &Path, bound: bool, path: &str) {
        let mut spec = ServiceSpec::new(
            exe.to_owned(),
            self.dir(),
            vec![("PATH".into(), path.into())],
        )
        .unwrap();
        if bound {
            spec = spec.bound_when(true).unwrap();
        }
        let mut fake = Fake::default();
        let mut e = Env {
            platform,
            home: self.home.path().to_owned(),
            xdg_config_home: None,
            runner: &mut fake,
            log: Vec::new(),
        };
        service::install(&mut e, &spec, true).unwrap();
    }

    /// The `PATH` the unit on `platform` records now.
    fn recorded_path(&self, platform: Platform) -> String {
        let mut fake = Fake::default();
        let e = Env {
            platform,
            home: self.home.path().to_owned(),
            xdg_config_home: None,
            runner: &mut fake,
            log: Vec::new(),
        };
        service::unit_path_var(&e, &self.dir()).expect("a unit with a PATH")
    }
}

/// The app's own `PATH` entries, as a unit would record them.
#[cfg(unix)]
fn app_entries() -> Vec<String> {
    service::service_path(std::env::var_os("PATH").as_deref())
        .split(':')
        .map(str::to_owned)
        .collect()
}

/// #1351: whatever PATH the app was opened with, the entries a terminal
/// install recorded stay, first and each once, then the app's own; the
/// program's folder leads as before. Doing it again changes nothing.
#[cfg(unix)]
fn assert_kept(recorded: &str, program_dir: &str, now: &str) {
    let entries: Vec<&str> = now.split(':').collect();
    assert_eq!(entries[0], program_dir, "the program's folder leads: {now}");
    let rest = &entries[1..];
    let old: Vec<&str> = recorded.split(':').collect();
    assert_eq!(
        &rest[..old.len()],
        &old[..],
        "the recorded entries first: {now}"
    );
    for e in app_entries() {
        assert!(entries.contains(&e.as_str()), "the app's {e} too: {now}");
    }
    let mut seen = std::collections::HashSet::new();
    assert!(entries.iter().all(|e| seen.insert(*e)), "each once: {now}");
}

/// #1351 (PR A): turning sharing on from the app rewrites a terminal-made
/// unit with the recorded PATH kept, on macOS (launchd) and Linux (systemd),
/// for an OpenClaw and a Hermes setup; a second turn-on neither changes nor
/// grows it.
#[test]
#[cfg(unix)]
fn connector_service_turning_on_keeps_the_recorded_path() {
    let rt = rt();
    let recorded = "/opt/terminal-only/bin:/Users/x/.nvm/versions/node/v26.1.0/bin";
    for platform in [Platform::Launchd, Platform::Systemd] {
        for hermes in [false, true] {
            let w = path_world(hermes);
            let program = w.program().canonicalize().unwrap();
            // Another program than the one the app finds, so the app's
            // write is a real rewrite.
            w.unit_with_path(platform, Path::new("/b/batonly"), false, recorded);
            // systemd loads our file and no drop-in (checked before a start).
            let unit = service::unit_path(platform, w.home.path(), None);
            let fake = Fake::failing(&[GUI_T, USER_T]).output(
                "systemctl --user show batonly-connector.service --property=FragmentPath,DropInPaths",
                &format!("FragmentPath={}\nDropInPaths=\n", unit.display()),
            );
            let mut host = w.host(&fake, false);
            host.platform = Ok(platform);
            let asked = Arc::new(Mutex::new(Vec::new()));
            rt.block_on(install(&host, dialog(Answer::Yes, &asked)))
                .unwrap_or_else(|e| panic!("{platform:?} hermes={hermes}: {}", e.code));
            let folder = program.parent().unwrap().display().to_string();
            let first = w.recorded_path(platform);
            assert_kept(recorded, &folder, &first);
            rt.block_on(install(&host, dialog(Answer::Yes, &asked)))
                .unwrap_or_else(|e| panic!("{platform:?} again: {}", e.code));
            assert_eq!(
                w.recorded_path(platform),
                first,
                "{platform:?} hermes={hermes}"
            );
        }
    }
}

/// #1351 (PR A): with no unit there is nothing to keep: the app writes its
/// own PATH, as before.
#[test]
#[cfg(unix)]
fn connector_service_turning_on_without_a_unit_writes_the_apps_path() {
    let rt = rt();
    let w = path_world(false);
    let program = w.program().canonicalize().unwrap();
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let asked = Arc::new(Mutex::new(Vec::new()));
    rt.block_on(install(&w.host(&fake, false), dialog(Answer::Yes, &asked)))
        .unwrap();
    let folder = program.parent().unwrap().display().to_string();
    let mut want = vec![folder.clone()];
    want.extend(app_entries().into_iter().filter(|e| *e != folder));
    assert_eq!(w.recorded_path(Platform::Launchd), want.join(":"));
}

/// #1351 (PR A): an app update rewrites a unit the app wrote (macOS only:
/// the binding) with the recorded PATH kept, for both agents; a second
/// update neither changes nor grows it.
#[test]
#[cfg(target_os = "macos")]
fn connector_service_an_update_keeps_the_recorded_path() {
    let rt = rt();
    let recorded = "/opt/terminal-only/bin:/usr/bin:/bin";
    for hermes in [false, true] {
        let w = path_world(hermes);
        let exe = w.program().canonicalize().unwrap();
        w.unit_with_path(Platform::Launchd, &exe, true, recorded);
        let fake = Fake::failing(&[GUI_T, USER_T]);
        let host = w.host(&fake, false);
        rt.block_on(start_after_update(&host, Before::Idle))
            .unwrap();
        let folder = exe.parent().unwrap().display().to_string();
        let first = w.recorded_path(Platform::Launchd);
        assert_kept(recorded, &folder, &first);
        rt.block_on(start_after_update(&host, Before::Idle))
            .unwrap();
        assert_eq!(w.recorded_path(Platform::Launchd), first, "hermes={hermes}");
    }
}

/// #1351 (PR A): an install from a terminal (the library's `spec_for`, which
/// `batonly connector service install` uses) records exactly that terminal's
/// PATH, whatever the unit there recorded before.
#[test]
#[cfg(unix)]
fn connector_service_a_terminal_install_records_its_own_path() {
    let w = path_world(false);
    w.unit_with_path(
        Platform::Launchd,
        Path::new("/b/batonly"),
        false,
        "/opt/terminal-only/bin",
    );
    let mut warnings = Vec::new();
    let spec = service::spec_for(&w.dir(), Path::new("/b/batonly"), &[], &mut warnings).unwrap();
    let path = spec
        .env
        .iter()
        .find(|(k, _)| k == "PATH")
        .unwrap()
        .1
        .clone();
    assert_eq!(path, app_entries().join(":"));
}

/// #1351 (PR A): the merge itself: recorded first, then the app's, each
/// once, relative or empty entries dropped; no recorded PATH leaves the
/// spec as it is.
#[test]
#[cfg(unix)]
fn connector_service_with_recorded_path_merges_each_once() {
    let spec = ServiceSpec::new(
        "/b/batonly".into(),
        "/d".into(),
        vec![("PATH".into(), "/usr/bin:/bin:/opt/homebrew/bin".into())],
    )
    .unwrap();
    let path_of = |s: &ServiceSpec| s.env.iter().find(|(k, _)| k == "PATH").unwrap().1.clone();
    let kept =
        with_recorded_path(spec.clone(), Some("/opt/homebrew/bin:rel::/x/bin:/usr/bin")).unwrap();
    assert_eq!(path_of(&kept), "/opt/homebrew/bin:/x/bin:/usr/bin:/bin");
    let again = with_recorded_path(kept.clone(), Some(&path_of(&kept))).unwrap();
    assert_eq!(path_of(&again), path_of(&kept));
    assert_eq!(
        path_of(&with_recorded_path(spec.clone(), None).unwrap()),
        path_of(&spec)
    );
    assert_eq!(
        path_of(&with_recorded_path(spec.clone(), Some("")).unwrap()),
        path_of(&spec)
    );
}

/// #1351: turning sharing off and removing it never start the connector,
/// so an OpenClaw setup whose program or Node.js is gone (which a start
/// refuses) is still turned off and removed: nothing of OpenClaw is looked
/// at on the way.
#[test]
fn connector_service_turning_off_is_never_blocked_by_a_gone_openclaw() {
    let rt = rt();
    let w = World::new();
    std::fs::write(
        daemon::config_path(&w.dir()),
        "[runtime]\nkind = \"openclaw\"\ngateway_url = \"http://127.0.0.1:18789\"\nopenclaw_bin = \"/gone-1351/openclaw\"\nnode_bin = \"/gone-1351/node\"\n[[agents]]\nid = \"a\"\n",
    )
    .unwrap();
    w.install_unit();
    let fake = Fake::failing(&[GUI_T, USER_T]).then(GUI_T, &[(true, "\tstate = running\n")]);
    let r = rt.block_on(turn_off(&w.host(&fake, true))).unwrap();
    assert_eq!(r["action"], "disabled");
    let fake = Fake::failing(&[GUI_T, USER_T]);
    let r = rt.block_on(remove(&w.host(&fake, false))).unwrap();
    assert_eq!(r["action"], "removed");
    assert!(!w.unit().exists());
    // Only the service manager was asked: no program of the setup ran.
    assert!(
        fake.calls().iter().all(|c| c.starts_with("launchctl")),
        "{:?}",
        fake.calls()
    );
}

#[cfg(test)]
mod from_main;
