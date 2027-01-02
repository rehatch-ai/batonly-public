//! Phase 3 Step 1 end-to-end card path for the boxed runtime (Claude Code
//! first, Codex as the same parameter).
//!
//! The test starts where a friend's card starts: an A2A `SendMessage` with the
//! card's sidecar, message text and one text file, through the real
//! `Orchestrator` path (cards, admission, blob store, result artifacts). The
//! runtime behind it is the boxed card-path adapter over a fake box runner and
//! one shared `BoxTasks` service, so the test proves every wiring piece on the
//! card path:
//!
//! - the boxed adapter satisfies `RuntimeAdapter` and runs through the card
//!   path, not `box.task.start`;
//! - the probe gate runs before every task and a failed probe starts no runner
//!   and uses no daily slot;
//! - `BoxTaskControl` daily and time limits apply to cards;
//! - the answer text and one result file come back as the existing task
//!   artifacts/blob parts the friend page opens;
//! - Claude Code is the first case and Codex is the same test parameterized.
//!
//! It fails without the wiring: with no boxed adapter/artifact conversion the
//! fake runner is never reached or no answer/file comes back.

#![allow(
    clippy::missing_panics_doc,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::assert_is_empty
)]

mod common;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use batonly_connector::blob::MemoryBlobStore;
use batonly_connector::box_runtime::{BoxAgent, BoxRuntimeRequest, box_adapter_from_tasks};
use batonly_connector::box_task_control::TaskPolicy;
use batonly_connector::cards::SentenceRecord;
use batonly_connector::clock::ManualClock;
use batonly_connector::daemon::ConnectorConfig;
use batonly_connector::daemon::box_task_run::{
    BoxTaskRun, RunRequest, RunnerExit, TaskError, TaskRequest, TaskRunner,
};
use batonly_connector::daemon::box_tasks::{BoxTaskProbeGate, BoxTasks};
use batonly_connector::daemon::config::RuntimeConfig;
use batonly_connector::orchestrator::{
    AskRequester, CardsHook, Config, Deps, NoProxy, Orchestrator,
};
use batonly_connector::outbox::MemoryOutbox;
use batonly_connector::owner_skills as o;
use batonly_connector::runtime::RuntimeAdapter;
use batonly_connector::shared_skills::{
    APPROVAL_VERSION, ApprovedSkill, SkillsApproval, save_approval,
};
use batonly_connector::store::TaskStore;
use batonly_core::a2a::{A2aRequest, JsonRpcResponse, TaskState};
use batonly_core::blob::BlobRef;
use batonly_core::grant::SkillPolicy;
use batonly_core::types::{DeviceId, Mode, Uuid7};
use serde_json::{Value, json};
use tokio::sync::watch;

const EXT: &str = "https://batonly.ai/ext/task/v1";
const GRANT: &str = "019a7a3e-4000-7000-8000-000000000001";
const AGENT: &str = "research";
const SKILL: &str = "summarise";
const SKILL_BOX: &str = "x15-note-report";
const FRIEND_NOTE: &str = "BATONLY-E2E friend note: bring the blue folder.";
const BOX_ANSWER: &str = "BATONLY-E2E box answer: summarized the note.";
const BOX_FILE: &str = "BATONLY-E2E report file bytes\n";

// ---- fake box runner -------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Script {
    /// Write `<output_dir>/answer.md` and `<output_dir>/report.txt`, exit 0.
    AnswerAndFile,
    /// Wait until stopped/killed; used for the time-limit check.
    Wait,
    /// Fail before running because the owner's sharing sign-in is missing or
    /// unusable.
    SignInRequired,
}

struct RunnerRecord {
    friend_id: String,
    task_id: String,
    text: String,
    agent: Option<String>,
    input_files: HashMap<String, Vec<u8>>,
}

type ExitSenders = Mutex<HashMap<(String, String), watch::Sender<Option<i32>>>>;

struct FakeBoxRunner {
    scripts: Mutex<std::collections::VecDeque<Script>>,
    records: Mutex<Vec<RunnerRecord>>,
    starts: AtomicUsize,
    exits: ExitSenders,
    kills: Mutex<Vec<(String, String, bool)>>,
    started: watch::Sender<usize>,
}

impl FakeBoxRunner {
    fn new(scripts: Vec<Script>) -> Arc<Self> {
        let (started, _) = watch::channel(0);
        Arc::new(Self {
            scripts: Mutex::new(scripts.into()),
            records: Mutex::new(Vec::new()),
            starts: AtomicUsize::new(0),
            exits: Mutex::new(HashMap::new()),
            kills: Mutex::new(Vec::new()),
            started,
        })
    }

    fn starts(&self) -> usize {
        self.starts.load(Ordering::SeqCst)
    }

    fn records(&self) -> Vec<RunnerRecord> {
        self.records
            .lock()
            .unwrap()
            .iter()
            .map(|r| RunnerRecord {
                friend_id: r.friend_id.clone(),
                task_id: r.task_id.clone(),
                text: r.text.clone(),
                agent: r.agent.clone(),
                input_files: r.input_files.clone(),
            })
            .collect()
    }

    fn kills(&self) -> Vec<(String, String, bool)> {
        self.kills.lock().unwrap().clone()
    }

    async fn wait_started(&self, count: usize) {
        let mut rx = self.started.subscribe();
        tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|n| *n >= count))
            .await
            .expect("fake box runner did not start in time")
            .expect("fake box runner start channel closed");
    }
}

fn read_tree(root: &Path) -> HashMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut HashMap<String, Vec<u8>>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else if path.is_file() {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, fs::read(&path).unwrap_or_default());
            }
        }
    }
    let mut out = HashMap::new();
    walk(root, root, &mut out);
    out
}

#[async_trait]
impl TaskRunner for FakeBoxRunner {
    async fn wait(&self, request: RunRequest) -> Result<RunnerExit, TaskError> {
        let script = self
            .scripts
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Script::AnswerAndFile);
        self.records.lock().unwrap().push(RunnerRecord {
            friend_id: request.friend_id.clone(),
            task_id: request.task_id.clone(),
            text: request.text.clone(),
            agent: request.agent.clone(),
            input_files: read_tree(&request.input_dir),
        });
        self.starts.fetch_add(1, Ordering::SeqCst);
        match script {
            Script::AnswerAndFile => {
                fs::create_dir_all(&request.output_dir)?;
                fs::write(request.output_dir.join("answer.md"), BOX_ANSWER)?;
                fs::write(request.output_dir.join("report.txt"), BOX_FILE)?;
                self.started.send_modify(|n| *n += 1);
                Ok(RunnerExit { code: 0 })
            }
            Script::SignInRequired => Err(TaskError::SignInRequired),
            Script::Wait => {
                let key = (request.friend_id.clone(), request.task_id.clone());
                let (tx, mut rx) = watch::channel(None);
                self.exits.lock().unwrap().insert(key, tx);
                self.started.send_modify(|n| *n += 1);
                loop {
                    if let Some(code) = *rx.borrow_and_update() {
                        return Ok(RunnerExit { code });
                    }
                    rx.changed()
                        .await
                        .map_err(|_| TaskError::Runner("fake exit channel closed".to_owned()))?;
                }
            }
        }
    }

    async fn terminate_group(&self, request: &RunRequest, force: bool) -> Result<(), TaskError> {
        self.kills.lock().unwrap().push((
            request.friend_id.clone(),
            request.task_id.clone(),
            force,
        ));
        let key = (request.friend_id.clone(), request.task_id.clone());
        let sender = self.exits.lock().unwrap().get(&key).cloned();
        if let Some(sender) = sender {
            sender.send_replace(Some(if force { -9 } else { -15 }));
        }
        Ok(())
    }
}

// ---- fake probe gate -------------------------------------------------------

#[derive(Default)]
struct TestProbeGate {
    hold_first: bool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    before: AtomicUsize,
    updates: AtomicUsize,
    fail_before: AtomicBool,
    blocked: AtomicBool,
}

#[async_trait]
impl BoxTaskProbeGate for TestProbeGate {
    async fn before_task(&self, _request: &TaskRequest) -> Result<(), String> {
        if self.before.fetch_add(1, Ordering::SeqCst) == 0 && self.hold_first {
            self.entered.notify_one();
            self.release.notified().await;
        }
        if self.fail_before.load(Ordering::SeqCst) || self.blocked.load(Ordering::SeqCst) {
            Err("test probe blocked".to_owned())
        } else {
            Ok(())
        }
    }

    async fn agent_updated(&self) -> Result<(), String> {
        self.updates.fetch_add(1, Ordering::SeqCst);
        if self.fail_before.load(Ordering::SeqCst) {
            self.blocked.store(true, Ordering::SeqCst);
            Err("test probe update blocked".to_owned())
        } else {
            self.blocked.store(false, Ordering::SeqCst);
            Ok(())
        }
    }
}

// ---- box setup fixture + adapter ------------------------------------------

struct BoxFixture {
    dir: tempfile::TempDir,
    connector_data: PathBuf,
    box_data: PathBuf,
    home: PathBuf,
    program: PathBuf,
}

impl BoxFixture {
    fn new(agent: BoxAgent) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let box_data = home.join(".config/batonly");
        let connector_data = home.join(".config/batonly-provider");
        fs::create_dir_all(box_data.join("sharing/claude-code/owner")).unwrap();
        fs::create_dir_all(box_data.join("switched-on/claude-code")).unwrap();
        fs::create_dir_all(connector_data.join("connector")).unwrap();
        let program = home.join("bin/claude");
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::write(&program, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            for dir in [
                &box_data,
                &box_data.join("sharing"),
                &box_data.join("sharing/claude-code"),
                &box_data.join("sharing/claude-code/owner"),
                &box_data.join("switched-on"),
                &box_data.join("switched-on/claude-code"),
            ] {
                fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        fs::write(
            box_data.join("box-setup.json"),
            serde_json::to_vec_pretty(&json!({
                "version": 1,
                "completed": true,
                "agent": agent.id(),
                "agent_version": "2.1.358",
                "program": program.to_string_lossy(),
                "words_version": batonly_box_setup::SHARING_STEP_WORDS_VERSION,
                "words": batonly_box_setup::SHARING_STEP_WORDS,
                "tick": batonly_box_setup::SHARING_STEP_TICK
            }))
            .unwrap(),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(
                box_data.join("box-setup.json"),
                fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }
        Self {
            dir,
            connector_data,
            box_data,
            home,
            program,
        }
    }

    fn request(&self, agent: BoxAgent) -> BoxRuntimeRequest {
        BoxRuntimeRequest {
            connector_data_dir: self.connector_data.clone(),
            box_data_dir: self.box_data.clone(),
            real_home: self.home.clone(),
            agent,
            program: self.program.clone(),
        }
    }
}

fn box_tasks(
    fixture: &BoxFixture,
    runner: Arc<FakeBoxRunner>,
    gate: Arc<TestProbeGate>,
    policy: TaskPolicy,
) -> Arc<BoxTasks> {
    let state_dir = fixture.dir.path().join("box-tasks-state");
    let task_run = BoxTaskRun::new(state_dir.join("run"), runner);
    let clock = Arc::new(ManualClock::new(common::now()));
    Arc::new(BoxTasks::new(state_dir, task_run, clock, policy).with_probe_gate(gate))
}

fn adapter_for(
    fixture: &BoxFixture,
    agent: BoxAgent,
    tasks: Arc<BoxTasks>,
) -> Arc<dyn RuntimeAdapter> {
    box_adapter_from_tasks(tasks, &fixture.request(agent)).expect("box adapter")
}

#[tokio::test]
async fn boxed_readiness_requires_the_current_tick_and_running_program() {
    use batonly_connector::runtime::Readiness;
    let agent = BoxAgent::ClaudeCode;
    let fixture = BoxFixture::new(agent);
    let tasks = box_tasks(
        &fixture,
        FakeBoxRunner::new(vec![]),
        Arc::new(TestProbeGate::default()),
        TaskPolicy::default(),
    );
    let adapter = adapter_for(&fixture, agent, tasks.clone());
    let record = fixture.box_data.join("box-setup.json");
    let mut saved: serde_json::Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    assert!(matches!(adapter.readiness().await, Readiness::Ready { .. }));
    saved["words_version"] = json!(1);
    fs::write(&record, saved.to_string()).unwrap();
    assert!(matches!(
        adapter.readiness().await,
        Readiness::Unavailable(_)
    ));
    saved["words_version"] = json!(batonly_box_setup::SHARING_STEP_WORDS_VERSION);
    let replacement = fixture.home.join("bin/replacement");
    fs::copy(&fixture.program, &replacement).unwrap();
    saved["program"] = json!(replacement);
    fs::write(&record, saved.to_string()).unwrap();
    assert!(matches!(
        adapter.readiness().await,
        Readiness::Unavailable(_)
    ));
    let mut request = fixture.request(agent);
    request.program = replacement;
    let restarted = box_adapter_from_tasks(tasks, &request).unwrap();
    assert!(matches!(
        restarted.readiness().await,
        Readiness::Ready { .. }
    ));
}

// ---- card path harness (from friend_file_c25) ------------------------------

#[derive(Default)]
struct Hook {
    records: Mutex<HashMap<String, SentenceRecord>>,
}

impl CardsHook for Hook {
    fn sentence_record(
        &self,
        grant: &Uuid7,
        agent: &str,
        skill: &str,
    ) -> Result<Option<SentenceRecord>, String> {
        Ok(self
            .records
            .lock()
            .unwrap()
            .get(&format!("{grant}/{agent}/{skill}"))
            .cloned())
    }

    fn send_cards(&self, _peer: &DeviceId, _envelope: Option<&str>) {}
}

struct Harness {
    orch: Orchestrator,
    blobs: Arc<MemoryBlobStore>,
    runner: Arc<FakeBoxRunner>,
    gate: Arc<TestProbeGate>,
    tasks: Arc<BoxTasks>,
    skill: &'static str,
    #[allow(dead_code)]
    fixture: BoxFixture,
    #[allow(dead_code)]
    app_dir: tempfile::TempDir,
}

fn harness(agent: BoxAgent, scripts: Vec<Script>, policy: TaskPolicy) -> Harness {
    let fixture = BoxFixture::new(agent);
    let runner = FakeBoxRunner::new(scripts);
    let gate = Arc::new(TestProbeGate::default());
    let tasks = box_tasks(&fixture, Arc::clone(&runner), Arc::clone(&gate), policy);
    let adapter = adapter_for(&fixture, agent, Arc::clone(&tasks));
    assert_eq!(adapter.info().kind, "boxed");

    let app_dir = tempfile::tempdir().unwrap();
    let cdir = app_dir.path().join("connector");
    fs::create_dir_all(&cdir).unwrap();
    let mut offer = common::offer();
    save_approval(
        &cdir,
        &SkillsApproval {
            version: APPROVAL_VERSION,
            agent: AGENT.into(),
            skills: offer
                .skills
                .iter()
                .map(|n| ApprovedSkill {
                    name: n.clone(),
                    sha256: format!("sha256:{}", "0".repeat(64)),
                })
                .collect(),
            approved_at: 1,
        },
    )
    .unwrap();
    o::set_card_files(&cdir, AGENT, SKILL, true).unwrap();
    o::set_something_else(&cdir, AGENT, true).unwrap();
    o::set_ask_each_task(&cdir, AGENT, false).unwrap();
    offer.skill_labels = offer
        .skills
        .iter()
        .map(|s| {
            (
                s.clone(),
                batonly_connector::cards::Label { name: s.clone() },
            )
        })
        .collect();
    offer.owner_dir = Some(cdir.clone());

    let clock = ManualClock::new(common::now().plus_seconds(-3600));
    clock.set(common::now());
    let blobs = Arc::new(MemoryBlobStore::new());
    let orch = Orchestrator::new(Deps {
        store: TaskStore::open(&app_dir.path().join("tasks.db")).unwrap(),
        adapter,
        outbox: Arc::new(MemoryOutbox::new()),
        blobs: blobs.clone(),
        proxy: Arc::new(NoProxy),
        hook: Arc::new(AskRequester),
        clock: Arc::new(clock),
        offers: [(AGENT.to_owned(), offer)].into(),
        config: Config {
            ready_wait: Duration::from_secs(2),
            ready_poll: Duration::from_millis(1),
            cancel_timeout: Duration::from_secs(1),
            ..Config::default()
        },
        unverified: Arc::new(|_: &DeviceId| false),
    });
    orch.store().put_grant(&common::grant()).unwrap();
    let hook = Arc::new(Hook::default());
    let label = batonly_connector::cards::Label { name: SKILL.into() };
    let settings = batonly_connector::owner_skills::view(&cdir, AGENT)
        .unwrap()
        .cards
        .unwrap();
    let card = batonly_connector::cards::cards_of(&settings, [(SKILL, &label)])
        .remove(SKILL)
        .unwrap();
    hook.records.lock().unwrap().insert(
        format!("{GRANT}/{AGENT}/{SKILL}"),
        SentenceRecord {
            card_revision: 2,
            sentence: card.sentence.fingerprint(),
        },
    );
    orch.set_cards_hook(hook);
    Harness {
        orch,
        blobs,
        runner,
        gate,
        tasks,
        skill: SKILL,
        fixture,
        app_dir,
    }
}

/// A card-path harness whose skill is the Phase 3 box setup's switched-on
/// skill (`x15-note-report`, no `card.md` file) synced from the canonical
/// box data folder into the connector's owner-skills store. Its card's file
/// switch comes from that sync, not a manual test setting.
fn harness_box_skill(scripts: Vec<Script>, policy: TaskPolicy) -> Harness {
    let fixture = BoxFixture::new(BoxAgent::ClaudeCode);
    let skill_dir = fixture
        .box_data
        .join("switched-on/claude-code")
        .join(SKILL_BOX);
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: x15-note-report\ndescription: Read an attached note and write a one-line report\n---\nRead the attached note and write report.txt with a one-line summary of it. Then say in your answer what you wrote.\n",
    )
    .unwrap();
    let switches = fixture.box_data.join("skills-switches");
    fs::create_dir_all(&switches).unwrap();
    fs::write(
        switches.join("claude-code.json"),
        serde_json::to_vec_pretty(&json!({
            "version": 1,
            "agent": "claude-code",
            "enabled": [SKILL_BOX]
        }))
        .unwrap(),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for dir in [&switches, &skill_dir] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        }
        for file in [
            switches.join("claude-code.json"),
            skill_dir.join("SKILL.md"),
        ] {
            fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    let cdir = fixture.connector_data.join("connector");
    let text = "[runtime]\nkind = \"boxed\"\n\n[[agents]]\nid = \"research\"\nname = \"Research\"\ndescription = \"\"\nskills = [{ id = \"general\", name = \"General\", description = \"Any task: the agent may use every tool it has\" }]\n";
    fs::write(cdir.join("connector.toml"), text).unwrap();
    let mut cfg = ConnectorConfig::parse(text).unwrap();
    let setup = batonly_connector::daemon::owner_skills_at_start_with_box(
        &mut cfg,
        &cdir,
        Some(&fixture.box_data),
    )
    .expect("boxed owner setup");
    assert!(
        setup
            .roots
            .iter()
            .any(|r| r.kind == o::RootKind::BoxSwitchedOn)
    );
    assert!(cfg.agents[0].skills.iter().any(|s| s.id == SKILL_BOX));
    let view = o::view(&cdir, AGENT).unwrap();
    assert!(view.on.contains(SKILL_BOX));
    let settings = view.cards.clone().unwrap();
    assert!(settings.get(SKILL_BOX).unwrap().files);

    let mut offer = common::offer();
    offer.skills = [SKILL_BOX.to_owned()].into_iter().collect();
    offer.mode3_skills = [SKILL_BOX.to_owned()].into_iter().collect();
    offer.modes = [Mode::BHosts].into_iter().collect();
    offer.skill_labels = [(
        SKILL_BOX.to_owned(),
        batonly_connector::cards::Label {
            name: "X15 note report".into(),
        },
    )]
    .into();
    offer.owner_dir = Some(cdir.clone());

    let runner = FakeBoxRunner::new(scripts);
    let gate = Arc::new(TestProbeGate::default());
    let tasks = box_tasks(&fixture, Arc::clone(&runner), Arc::clone(&gate), policy);
    let adapter = adapter_for(&fixture, BoxAgent::ClaudeCode, Arc::clone(&tasks));
    assert_eq!(adapter.info().kind, "boxed");
    let app_dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(common::now().plus_seconds(-3600));
    clock.set(common::now());
    let blobs = Arc::new(MemoryBlobStore::new());
    let orch = Orchestrator::new(Deps {
        store: TaskStore::open(&app_dir.path().join("tasks.db")).unwrap(),
        adapter,
        outbox: Arc::new(MemoryOutbox::new()),
        blobs: blobs.clone(),
        proxy: Arc::new(NoProxy),
        hook: Arc::new(AskRequester),
        clock: Arc::new(clock),
        offers: [(AGENT.to_owned(), offer)].into(),
        config: Config {
            ready_wait: Duration::from_secs(2),
            ready_poll: Duration::from_millis(1),
            cancel_timeout: Duration::from_secs(1),
            ..Config::default()
        },
        unverified: Arc::new(|_: &DeviceId| false),
    });
    let mut grant = common::grant();
    grant.agents[0]
        .skills
        .insert(SKILL_BOX.to_owned(), SkillPolicy::Auto);
    orch.store().put_grant(&grant).unwrap();
    let hook = Arc::new(Hook::default());
    let label = batonly_connector::cards::Label {
        name: "X15 note report".into(),
    };
    let card = batonly_connector::cards::cards_of(&settings, [(SKILL_BOX, &label)])
        .remove(SKILL_BOX)
        .unwrap();
    hook.records.lock().unwrap().insert(
        format!("{GRANT}/{AGENT}/{SKILL_BOX}"),
        SentenceRecord {
            card_revision: 2,
            sentence: card.sentence.fingerprint(),
        },
    );
    orch.set_cards_hook(hook);
    Harness {
        orch,
        blobs,
        runner,
        gate,
        tasks,
        skill: SKILL_BOX,
        fixture,
        app_dir,
    }
}

fn new_id() -> String {
    batonly_connector::ids::new_id()
}

fn message(context: &str, parts: &Value) -> Value {
    json!({"messageId": new_id(), "contextId": context, "role": "ROLE_USER", "parts": parts})
}

impl Harness {
    fn first_pass(&self) -> Value {
        json!({
            "grant_id": GRANT,
            "grant_revision": 3,
            "agent_id": AGENT,
            "mode": 1,
            "skill_id": self.skill,
            "card": {"gaps": ["what you need"], "card_revision": 2}
        })
    }
}

impl Harness {
    fn file(&self) -> Value {
        let r = self.blobs.insert(FRIEND_NOTE.as_bytes());
        serde_json::to_value(r.to_part(Some("notes.txt".into()), Some("text/plain".into())))
            .unwrap()
    }

    async fn send_card(&self, context: &str) -> JsonRpcResponse {
        let req: A2aRequest = serde_json::from_value(json!({
            "a2a_version": "1.0",
            "extensions": [EXT],
            "rpc": {"jsonrpc": "2.0", "id": new_id(), "method": "SendMessage",
                    "params": {"message": message(context, &json!([
                        {"text": "Please keep it short for my report."},
                        self.file()
                    ]))}},
            "task": self.first_pass()
        }))
        .unwrap();
        self.orch
            .handle_request(&common::requester(), Some("env-e2e"), req)
            .await
    }

    /// Poll the task named by a response until terminal; `None` when the
    /// connector refused before creating a task.
    async fn settle(
        &self,
        response: &JsonRpcResponse,
    ) -> Option<batonly_connector::store::TaskRecord> {
        let id = response
            .result
            .as_ref()
            .and_then(|r| r["task"]["id"].as_str())
            .map(str::to_owned)?;
        for _ in 0..6000 {
            let t = self.orch.store().task(&id).unwrap().unwrap();
            if t.state.is_terminal() {
                return Some(t);
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("card task {id} never ended");
    }

    fn friend_id() -> String {
        common::requester().to_string()
    }
}

fn result_text(record: &batonly_connector::store::TaskRecord) -> String {
    record
        .artifacts
        .iter()
        .flat_map(|a| a.parts.iter())
        .filter_map(|p| p.text.as_deref())
        .collect::<Vec<_>>()
        .join("\n")
}

// ---- tests -----------------------------------------------------------------

#[tokio::test]
async fn box_card_e2e_claude_answer_file_probe_and_daily_limit() {
    let h = harness(
        BoxAgent::ClaudeCode,
        vec![Script::AnswerAndFile],
        TaskPolicy {
            daily_task_limit: Some(1),
            max_task_duration: Duration::from_mins(5),
        },
    );

    // First card: message + one file in; answer + one file out.
    let response = h.send_card("019a7a3e-7e00-7000-8000-0000000000c1").await;
    let card = h
        .settle(&response)
        .await
        .expect("the first card created a task");
    assert_eq!(card.state, TaskState::Completed, "{:?}", card.meta);

    // Probe ran before the task and the runner saw the card's text, agent and
    // input file.
    assert_eq!(h.gate.before.load(Ordering::SeqCst), 1, "probe before task");
    let records = h.runner.records();
    assert_eq!(records.len(), 1, "the fake box runner ran once");
    assert!(
        records[0].text.contains("what you need")
            && records[0]
                .text
                .contains("Please keep it short for my report."),
        "runner text: {:?}",
        records[0].text
    );
    assert_eq!(records[0].agent.as_deref(), Some("claude-code"));
    assert_eq!(
        records[0].friend_id,
        common::requester().to_string(),
        "the adapter derives the box friend from the authenticated peer"
    );
    assert_eq!(
        records[0].input_files.get("notes.txt").map(Vec::as_slice),
        Some(FRIEND_NOTE.as_bytes())
    );

    // Existing result delivery: one text artifact with the answer and one file
    // artifact with report.txt's bytes, stored as a blob part.
    let text = result_text(&card);
    assert!(text.contains(BOX_ANSWER), "answer text: {text:?}");
    let file_part = card
        .artifacts
        .iter()
        .flat_map(|a| a.parts.iter())
        .find(|p| p.filename.as_deref() == Some("report.txt"))
        .or_else(|| {
            card.artifacts
                .iter()
                .flat_map(|a| a.parts.iter())
                .find(|p| BlobRef::from_part(p).is_some())
        })
        .expect("one result file artifact");
    assert_eq!(file_part.filename.as_deref(), Some("report.txt"));
    let blob = BlobRef::from_part(file_part).expect("a blob file part");
    assert_eq!(
        h.blobs.contents(&blob.id).as_deref(),
        Some(BOX_FILE.as_bytes())
    );
    // The answer is text, not leaked as an extra answer.md file.
    assert_eq!(
        card.artifacts
            .iter()
            .flat_map(|a| a.parts.iter())
            .filter(|p| BlobRef::from_part(p).is_some())
            .count(),
        1,
        "only report.txt is a result file"
    );

    // BoxTaskControl history/usage recorded the card task.
    let friend = Harness::friend_id();
    let usage = h.tasks.usage(&friend).unwrap();
    assert_eq!(usage.used, 1);
    let other_friend = "A".repeat(43);
    assert_ne!(other_friend, friend);
    assert_eq!(h.tasks.usage(&other_friend).unwrap().used, 0);
    assert!(h.tasks.history(&other_friend).unwrap().is_empty());
    let history = h.tasks.history(&friend).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].task_id(), card.task_id);

    // Second card from the same friend on the same day: daily limit refuses
    // it before the runner starts.
    let response = h.send_card("019a7a3e-7e00-7000-8000-0000000000c2").await;
    let second = h.settle(&response).await.expect("the second card answered");
    assert_ne!(second.state, TaskState::Completed, "{:?}", second.meta);
    assert_eq!(h.runner.starts(), 1, "daily limit stopped the second run");
    assert!(
        h.gate.before.load(Ordering::SeqCst) >= 2,
        "the probe gate is checked before every card"
    );
    assert_eq!(h.tasks.usage(&friend).unwrap().used, 1);
    assert_eq!(h.tasks.history(&friend).unwrap().len(), 1);
}

#[tokio::test]
async fn box_card_e2e_probe_failure_starts_no_runner_and_uses_no_slot() {
    let h = harness(
        BoxAgent::ClaudeCode,
        vec![Script::AnswerAndFile],
        TaskPolicy {
            daily_task_limit: Some(5),
            max_task_duration: Duration::from_mins(5),
        },
    );
    h.gate.fail_before.store(true, Ordering::SeqCst);
    let response = h.send_card("019a7a3e-7e00-7000-8000-0000000000d1").await;
    let blocked = h
        .settle(&response)
        .await
        .expect("the refused card answered");
    assert_ne!(blocked.state, TaskState::Completed, "{:?}", blocked.meta);
    assert_eq!(h.gate.before.load(Ordering::SeqCst), 1);
    assert_eq!(h.runner.starts(), 0, "a failed probe ran nothing");
    let friend = Harness::friend_id();
    assert_eq!(h.tasks.usage(&friend).unwrap().used, 0);
    assert!(h.tasks.history(&friend).unwrap().is_empty());

    // Once the probe passes, the next card runs normally.
    h.gate.fail_before.store(false, Ordering::SeqCst);
    let response = h.send_card("019a7a3e-7e00-7000-8000-0000000000d2").await;
    let card = h
        .settle(&response)
        .await
        .expect("the allowed card answered");
    assert_eq!(card.state, TaskState::Completed, "{:?}", card.meta);
    assert_eq!(h.runner.starts(), 1);
    assert_eq!(h.tasks.usage(&friend).unwrap().used, 1);
}

#[tokio::test]
async fn box_card_e2e_time_limit_stops_or_refuses_the_card() {
    let h = harness(
        BoxAgent::ClaudeCode,
        vec![Script::Wait],
        TaskPolicy {
            daily_task_limit: None,
            max_task_duration: Duration::from_millis(120),
        },
    );
    let response = h.send_card("019a7a3e-7e00-7000-8000-0000000000e1").await;
    let card = h.settle(&response).await.expect("the card answered");
    assert_ne!(card.state, TaskState::Completed, "{:?}", card.meta);
    if h.runner.starts() == 1 {
        h.runner.wait_started(1).await;
        // The short policy limit must have stopped the waiting runner.
        for _ in 0..1000 {
            if !h.runner.kills().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        assert!(
            h.runner.kills().iter().any(|(_, _, force)| *force),
            "the timed-out box runner was force-killed: {:?}",
            h.runner.kills()
        );
        let friend = Harness::friend_id();
        let history = h.tasks.history(&friend).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(
            history[0].state(),
            batonly_connector::daemon::box_task_run::TaskState::TimedOut
        );
    } else {
        // Refused by BoxTaskControl before the runner: uses no slot.
        assert_eq!(h.runner.starts(), 0);
        assert!(h.tasks.history(&Harness::friend_id()).unwrap().is_empty());
    }
}

#[tokio::test]
async fn box_card_e2e_codex_is_the_same_parameterized_path() {
    let h = harness(
        BoxAgent::Codex,
        vec![Script::AnswerAndFile],
        TaskPolicy {
            daily_task_limit: Some(5),
            max_task_duration: Duration::from_mins(5),
        },
    );
    let response = h.send_card("019a7a3e-7e00-7000-8000-0000000000f1").await;
    let card = h.settle(&response).await.expect("the Codex card answered");
    assert_eq!(card.state, TaskState::Completed, "{:?}", card.meta);
    assert_eq!(h.gate.before.load(Ordering::SeqCst), 1);
    let records = h.runner.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].agent.as_deref(), Some("codex"));
    assert!(result_text(&card).contains(BOX_ANSWER));
    assert!(
        card.artifacts
            .iter()
            .flat_map(|a| a.parts.iter())
            .any(|p| p.filename.as_deref() == Some("report.txt"))
    );
}

#[tokio::test]
async fn box_card_e2e_sign_in_failure_surfaces_sign_in_required_for_both_agents() {
    for agent in [BoxAgent::ClaudeCode, BoxAgent::Codex] {
        let h = harness(
            agent,
            vec![Script::SignInRequired],
            TaskPolicy {
                daily_task_limit: Some(5),
                max_task_duration: Duration::from_mins(5),
            },
        );
        let response = h.send_card("019a7a3e-7e00-7000-8000-0000000000a1").await;
        let card = h
            .settle(&response)
            .await
            .expect("the signed-out card answered");
        assert_eq!(card.state, TaskState::Failed, "{agent:?} {:?}", card.meta);
        assert_eq!(card.meta["reason"], "sign_in_required", "{agent:?}");
        let history = h.tasks.history(&Harness::friend_id()).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(
            history[0].record.error_code.as_deref(),
            Some("sign_in_required")
        );
        assert!(
            history[0]
                .record
                .error
                .as_deref()
                .is_some_and(|error| error.contains("sign-in is required")),
            "{:?}",
            history[0].record.error
        );
    }
}

#[test]
fn frozen_config_kind_and_box_setup_record_names() {
    let cfg = ConnectorConfig::parse(
        "[runtime]\nkind = \"boxed\"\n\n[[agents]]\nid = \"shared-agent\"\n",
    )
    .unwrap();
    assert!(matches!(cfg.runtime, RuntimeConfig::Boxed { .. }));

    let fixture = BoxFixture::new(BoxAgent::ClaudeCode);
    let paths = batonly_connector::box_paths::BoxPaths::new(&fixture.box_data);
    let info = paths.read_setup_record();
    assert!(info.complete);
    assert_eq!(
        info.agent.map(|a| a.id().to_owned()),
        Some("claude-code".into())
    );
    assert_eq!(info.program.as_deref(), Some(fixture.program.as_path()));
    let setup = paths.load_setup().unwrap();
    assert_eq!(setup.agent.id(), "claude-code");
    assert_eq!(setup.program, fixture.program);
}

#[tokio::test]
async fn box_card_e2e_switched_on_box_skill_takes_a_file_and_returns_its_report() {
    let h = harness_box_skill(
        vec![Script::AnswerAndFile],
        TaskPolicy {
            daily_task_limit: Some(1),
            max_task_duration: Duration::from_mins(5),
        },
    );
    let response = h.send_card("019a7a3e-7e00-7000-8000-0000000000f1").await;
    let card = h
        .settle(&response)
        .await
        .expect("the switched-on box skill card created a task");
    assert_eq!(card.state, TaskState::Completed, "{:?}", card.meta);

    // The card's one file (attached by the friend through the existing A2A
    // file part) reached the box runner; the skill's card is the synced box
    // skill, not "Something else".
    assert_eq!(h.gate.before.load(Ordering::SeqCst), 1);
    let records = h.runner.records();
    assert_eq!(records.len(), 1);
    assert!(
        records[0].text.contains("what you need")
            && records[0]
                .text
                .contains("Please keep it short for my report."),
        "runner text: {:?}",
        records[0].text
    );
    assert_eq!(records[0].agent.as_deref(), Some("claude-code"));
    assert_eq!(
        records[0].input_files.get("notes.txt").map(Vec::as_slice),
        Some(FRIEND_NOTE.as_bytes())
    );

    // Answer text + report.txt file come back as the existing card artifacts.
    let text = result_text(&card);
    assert!(text.contains(BOX_ANSWER), "answer text: {text:?}");
    let file_part = card
        .artifacts
        .iter()
        .flat_map(|a| a.parts.iter())
        .find(|p| p.filename.as_deref() == Some("report.txt"))
        .or_else(|| {
            card.artifacts
                .iter()
                .flat_map(|a| a.parts.iter())
                .find(|p| BlobRef::from_part(p).is_some())
        })
        .expect("one result file artifact");
    assert_eq!(file_part.filename.as_deref(), Some("report.txt"));
    let blob = BlobRef::from_part(file_part).expect("a blob file part");
    assert_eq!(
        h.blobs.contents(&blob.id).as_deref(),
        Some(BOX_FILE.as_bytes())
    );
    let friend = Harness::friend_id();
    assert_eq!(h.tasks.usage(&friend).unwrap().used, 1);
    assert_eq!(h.tasks.usage(&"A".repeat(43)).unwrap().used, 0);
}

#[cfg(unix)]
#[test]
fn boxed_restart_loads_replacement_path_and_rechecks_eligibility() {
    use batonly_connector::box_paths::{BoxPaths, boxed_version};
    use batonly_connector::runtime::acp::find::Agent;

    for (agent, kind, banner) in [
        (
            BoxAgent::ClaudeCode,
            Agent::ClaudeCode,
            "2.1.358 (Claude Code)",
        ),
        (BoxAgent::Codex, Agent::Codex, "codex-cli 0.180.0"),
    ] {
        let fixture = BoxFixture::new(agent);
        let root = &fixture.box_data;
        let paths = BoxPaths::new(root);
        let version = |path: &Path| boxed_version(kind, path, &root.join("version"));
        let record = root.join("box-setup.json");
        let mut setup: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
        fs::write(&fixture.program, format!("#!/bin/sh\necho '{banner}'\n")).unwrap();
        // The live gate holds the program it loaded at connector start.
        let running = paths.load_setup().unwrap();
        let expected = version(&running.program).unwrap();
        let replacement = fixture.home.join("bin/replacement");
        fs::rename(&running.program, &replacement).unwrap();
        setup["program"] = json!(replacement);
        setup["agent_version"] = json!(expected);
        fs::write(record, serde_json::to_vec(&setup).unwrap()).unwrap();
        assert!(version(&running.program).is_err());
        let restarted = paths.load_setup().unwrap();
        assert_eq!(restarted.program, replacement);
        assert_eq!(version(&restarted.program).unwrap(), expected);
    }
}

#[tokio::test]
async fn boxed_restart_withdraws_disabled_card_and_omits_skill_for_new_friend() {
    use batonly_connector::box_skills::{AgentHome, AgentKind, AgentSkills, BoxSkills};
    use batonly_sandbox::boxed::Skills as _;

    let h = harness_box_skill(vec![], TaskPolicy::default());
    let root = &h.fixture.box_data;
    let cdir = h.fixture.connector_data.join("connector");
    let owner = h.fixture.home.join(".claude");
    let source = owner.join("skills").join(SKILL_BOX);
    fs::create_dir_all(&source).unwrap();
    fs::copy(
        root.join("switched-on/claude-code")
            .join(SKILL_BOX)
            .join("SKILL.md"),
        source.join("SKILL.md"),
    )
    .unwrap();
    let reopen = || {
        AgentSkills::new(
            BoxSkills::new(root),
            AgentHome::new(AgentKind::ClaudeCode, &owner),
        )
    };
    let enabled = reopen();
    assert!(
        enabled
            .install_into(&root.join("friend-a"))
            .unwrap()
            .join(SKILL_BOX)
            .join("SKILL.md")
            .is_file()
    );
    assert!(o::view(&cdir, AGENT).unwrap().on.contains(SKILL_BOX));
    // Simulate a changed setup selection while retaining the old card store.
    assert!(enabled.set_enabled(SKILL_BOX, false).unwrap());
    for friend in ["friend-b", "friend-c"] {
        if friend == "friend-c" {
            fs::remove_file(source.join("SKILL.md")).unwrap();
        }
        let text = fs::read_to_string(cdir.join("connector.toml")).unwrap();
        let mut cfg = ConnectorConfig::parse(&text).unwrap();
        batonly_connector::daemon::owner_skills_at_start_with_box(&mut cfg, &cdir, Some(root))
            .unwrap();
        assert!(!cfg.agents[0].skills.iter().any(|s| s.id == SKILL_BOX));
        assert!(!o::view(&cdir, AGENT).unwrap().on.contains(SKILL_BOX));
        let skills = reopen();
        assert!(skills.switched_on_folder().unwrap().is_none());
        assert!(
            !skills
                .install_into(&root.join(friend))
                .unwrap()
                .join(SKILL_BOX)
                .exists()
        );
    }
}

#[tokio::test]
async fn stop_during_uncached_admission_never_dispatches_the_card() {
    use batonly_connector::runtime::{LiveCheck, RuntimeState, RuntimeSubmission};
    use batonly_core::a2a::{Message, Role};

    for agent in [BoxAgent::ClaudeCode, BoxAgent::Codex] {
        let fixture = BoxFixture::new(agent);
        let runner = FakeBoxRunner::new(vec![Script::AnswerAndFile]);
        let gate = Arc::new(TestProbeGate {
            hold_first: true,
            ..Default::default()
        });
        let tasks = box_tasks(
            &fixture,
            runner.clone(),
            gate.clone(),
            TaskPolicy::default(),
        );
        let adapter = adapter_for(&fixture, agent, tasks.clone());
        let submission = |id: &str| {
            let mut message = Message::agent_text(id, id);
            message.role = Role::User;
            RuntimeSubmission {
                task_id: id.into(),
                agent_id: AGENT.into(),
                peer: common::requester(),
                mode: Mode::BHosts,
                runtime_context_id: id.into(),
                message,
                files: vec![],
                accepted_output_modes: vec![],
                continues: None,
                still_live: LiveCheck::default(),
            }
        };
        let check = async {
            let handle = adapter.submit(submission("pending")).await.unwrap();
            gate.entered.notified().await;
            assert_eq!(runner.starts(), 0);
            let outcome = adapter.cancel(&handle).await.unwrap();
            assert!(outcome.runtime_stopped && !outcome.runtime_may_continue);
            gate.release.notify_one();
            while adapter.status(&handle).await.unwrap().state == RuntimeState::Working {
                tokio::task::yield_now().await;
            }
            assert_eq!(
                adapter.status(&handle).await.unwrap().state,
                RuntimeState::Canceled
            );
            assert_eq!(runner.starts(), 0);
            assert_eq!(tasks.usage(&Harness::friend_id()).unwrap().used, 0);

            let next = adapter.submit(submission("normal")).await.unwrap();
            while adapter.status(&next).await.unwrap().state == RuntimeState::Working {
                tokio::task::yield_now().await;
            }
            assert_eq!(
                adapter.status(&next).await.unwrap().state,
                RuntimeState::Completed
            );
            assert_eq!(runner.starts(), 1);
            let records = runner.records();
            assert_eq!(records[0].task_id, "normal");
            assert_eq!(records[0].agent.as_deref(), Some(agent.id()));
        };
        tokio::time::timeout(Duration::from_secs(8), check)
            .await
            .unwrap();
    }
}
