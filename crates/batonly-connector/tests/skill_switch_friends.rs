//! Issue #44, 0.9.7 skill-switch fault: switching on one more skill must
//! not cut off friends already paired. The tests here are end to end:
//!
//! 1. The shared OpenClaw case: an old friend on the shared OpenClaw
//!    agent keeps completing an old card and a plain "Something else"
//!    question after the owner switches on a new skill; the new skill is
//!    not in the shared runtime while the old grant marks it `never`; a
//!    new invitee after the old friend is removed gets the new skill.
//! 2. Per-requester OpenClaw copies: the old friend's copy has no new skill
//!    file and still works; the new friend's copy has it and works.
//! 3. Per-requester Hermes copies: the old friend's `SOUL.md` has no new
//!    skill body and still works; the new friend's copy has it and works.
//! 4. An explicit `ask` on a grant still waits for the owner, unchanged.
//!
//! The old friend's grant is an old card's grant: it names only `old`
//! (`auto`), with `default_skill_policy = never` and `unnamed_skills =
//! unlisted`, so `new` is not named and takes `never`. "Something else" is
//! switched on.
#![cfg(unix)]
#![allow(
    clippy::missing_panics_doc,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::assert_is_empty
)]

mod common;
mod openclaw_fake;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use batonly_connector::daemon::config::{
    CopiesInputs, HermesCopies, HermesSetup, ReleaseCheck, SupervisorTimings, build_hermes_copies,
    copies_inputs, hermes_copies_config, skills_for, start_openclaw_with_copies,
};
use batonly_connector::daemon::{
    AgentSpec, Daemon, DaemonOptions, GrantSpec, OwnerSkillsSetup, SkillSpec, UnnamedSkills,
    connector_dir,
};
use batonly_connector::instances::store::Payer;
use batonly_connector::instances::{InstanceId, InstanceSettings};
use batonly_connector::mode2::{Mode2Settings, bind_mode1, mode1_prices};
use batonly_connector::owner_skills::{self, Root, RootKind};
use batonly_connector::runtime::fake::{Behaviour, FakeAdapter, openclaw_like};
use batonly_connector::runtime::hermes::instances::InstanceGateway;
use batonly_connector::runtime::hermes::instances::copy_adapter::GatewayOpener;
use batonly_connector::runtime::openclaw::instances::{
    ArchiveCache, CopyProxies, InstancesConfig, OpenClawInstances, ProxyTarget,
};
use batonly_connector::runtime::openclaw::{OpenClawAdapter, OpenClawControl as _};
use batonly_connector::runtime::{AdapterCapabilities, CancelSupport, RuntimeAdapter};
use batonly_connector::shared_skills::{self, SharedSkill};
use batonly_core::a2a::{A2aRequest, JsonRpcResponse, TaskState};
use batonly_core::grant::{Grant, SkillPolicy};
use batonly_core::pairing::{Confirmation, PairingPayload};
use batonly_core::types::{DeviceId, Timestamp};
use batonly_relay::mailbox::MemoryMailbox;
use batonly_relay_client::client::{Client, Options as ClientOptions};
use batonly_relay_client::device_dir::{DataDir, StoredPeer};
use batonly_relay_client::pairing::{self, Decision, Device, Inviter, Paired, PairingUi};
use common::IssueTied as _;
use openclaw_fake::{FakeControl, FakeOpenClaw};
use serde_json::{Value, json};

const AGENT: &str = "research";
const OLD: &str = "old";
const NEW: &str = "new";
const OLD_BODY: &str = "OLD-SKILL-BODY-7d4c1e";
const NEW_BODY: &str = "NEW-SKILL-BODY-9a2f6b";
const T: Duration = Duration::from_secs(120);
/// Long enough that the daemon's watch does not run during these tests:
/// the test itself restarts the connector when the next start applies the
/// owner's change, as `run_from_config` does.
const NO_WATCH_TICK: Duration = Duration::from_secs(3600);

// ---- relay, pairing and control socket (as daemon_e2e) ----

struct Relay {
    running: batonly_relay::Running,
}

impl Relay {
    async fn start() -> Self {
        let mut c = batonly_relay::config::Config {
            listen: "127.0.0.1:0".parse().unwrap(),
            relay_id: "127.0.0.1".to_owned(),
            ..batonly_relay::config::Config::default()
        };
        c.timeouts.sweep_ms = 3_600_000;
        c.timeouts.shutdown_grace_ms = 2_000;
        let running = batonly_relay::start(
            c,
            Arc::new(MemoryMailbox::new()),
            Arc::new(batonly_relay_client::clock::SystemClock),
        )
        .await
        .unwrap();
        Self { running }
    }

    fn url(&self) -> String {
        self.running.ws_url()
    }
}

fn scratch(name: &str) -> common::Scratch {
    common::Scratch::new("batonly-skillswitch", name)
}

struct SaveUi {
    dir: DataDir,
}

impl PairingUi for SaveUi {
    fn confirm(&self, _c: Confirmation) -> impl Future<Output = Decision> + Send {
        std::future::ready(Decision::Match)
    }

    fn persist(&self, paired: &Paired) -> Result<(), String> {
        self.dir
            .save_peer(&StoredPeer::from_paired(paired))
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// Pair B (inviter) and A (joiner). Returns A's device ID.
async fn pair(relay: &Relay, b_dir: &Path, a_dir: &Path) -> DeviceId {
    let (b_dd, a_dd) = (DataDir::new(b_dir), DataDir::new(a_dir));
    let (b_id, _) = b_dd.identity(Timestamp::now()).unwrap();
    let (a_id, _) = a_dd.identity(Timestamp::now()).unwrap();
    let opts = pairing::Options::default();
    let url = relay.url();
    let mut bc = Client::connect(&url, b_id.device.signing_key(), &ClientOptions::default())
        .await
        .unwrap()
        .0;
    let mut ac = Client::connect(&url, a_id.device.signing_key(), &ClientOptions::default())
        .await
        .unwrap()
        .0;
    let (b_dev, a_dev) = (
        Device {
            identity: &b_id,
            name: Some("Owner's PC"),
            features: &[],
        },
        Device {
            identity: &a_id,
            name: Some("Friend's laptop"),
            features: &[],
        },
    );
    let inviter = Inviter::open(&mut bc, b_dev, &url, &opts).await.unwrap();
    let payload = PairingPayload::parse_link(&inviter.link()).unwrap();
    let (b_ui, a_ui) = (SaveUi { dir: b_dd }, SaveUi { dir: a_dd });
    let (bp, ap) = tokio::join!(
        inviter.run(&mut bc, b_dev, &b_ui, &opts),
        pairing::join(payload, &mut ac, a_dev, &a_ui, &opts),
    );
    bp.unwrap();
    ap.unwrap();
    bc.close().await;
    ac.close().await;
    a_id.device.device_id()
}

struct Socket {
    c: batonly_connector::control_client::Stream,
    n: u32,
}

impl Socket {
    async fn open(b_dir: &Path) -> Self {
        use batonly_connector::control_client::{Stream, pointer_path};
        let pointer: Value =
            serde_json::from_slice(&std::fs::read(pointer_path(b_dir)).unwrap()).unwrap();
        let endpoint = PathBuf::from(pointer["path"].as_str().unwrap());
        let c = Stream::connect(&endpoint, T).await.unwrap();
        let mut s = Self { c, n: 0 };
        let hello = s
            .call(
                "hello",
                json!({"versions": [1], "client": "cli", "client_version": "0.1.0"}),
            )
            .await;
        assert!(
            hello["result"]["features"]
                .as_array()
                .unwrap()
                .contains(&json!("pairing")),
            "{hello}"
        );
        s
    }

    async fn call(&mut self, op: &str, params: Value) -> Value {
        self.n += 1;
        let id = self.n.to_string();
        self.c
            .send(&json!({"id": id, "op": op, "params": params}))
            .await
            .unwrap();
        loop {
            let v = self.c.recv(Some(T)).await.unwrap();
            if v.get("id") == Some(&json!(id)) && !v.contains_key("progress") {
                return Value::Object(v);
            }
        }
    }

    async fn ok(&mut self, op: &str, params: Value) -> Value {
        let v = self.call(op, params).await;
        assert_eq!(v["ok"], true, "{op}: {v}");
        v["result"].clone()
    }
}

// ---- agents, grants, skills and cards ----

fn agents() -> Vec<AgentSpec> {
    vec![AgentSpec {
        id: AGENT.into(),
        name: Some("Research assistant".into()),
        description: Some("Summarises things.".into()),
        skills: vec![
            SkillSpec {
                id: OLD.into(),
                name: Some("Old".into()),
                description: Some("Does the old thing".into()),
                tags: vec![],
            },
            SkillSpec {
                id: NEW.into(),
                name: Some("New".into()),
                description: Some("Does the new thing".into()),
                tags: vec![],
            },
        ],
        mode3: None,
    }]
}

fn old_grant_spec() -> GrantSpec {
    GrantSpec {
        skills: [(OLD.to_owned(), SkillPolicy::Auto)].into(),
        default_skill_policy: SkillPolicy::Never,
        plain_chat: Some(SkillPolicy::Auto),
        unnamed_skills: UnnamedSkills::Unlisted,
        ..GrantSpec::default()
    }
}

fn new_grant_spec() -> GrantSpec {
    // Real admission names every switched-on card auto; both OLD and NEW
    // are switched on and loaded on a shared agent, so both are named.
    GrantSpec {
        skills: [
            (OLD.to_owned(), SkillPolicy::Auto),
            (NEW.to_owned(), SkillPolicy::Auto),
        ]
        .into(),
        default_skill_policy: SkillPolicy::Never,
        plain_chat: Some(SkillPolicy::Auto),
        unnamed_skills: UnnamedSkills::Unlisted,
        ..GrantSpec::default()
    }
}

fn skill_file(name: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: The {name} skill\n---\n{body}\n")
}

fn write_skill_source(root: &Path, name: &str, body: &str) {
    let d = root.join(name);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("SKILL.md"), skill_file(name, body)).unwrap();
}

fn switch_on_skill(cdir: &Path, roots: &[Root], name: &str) {
    owner_skills::switch_on(cdir, roots, AGENT, name, None).unwrap();
}

fn loaded_map(cdir: &Path) -> BTreeMap<String, Vec<SharedSkill>> {
    let list = shared_skills::approved(cdir, AGENT).unwrap().skills;
    [(AGENT.to_owned(), list)].into()
}

#[allow(clippy::unnecessary_wraps)]
fn runs_in(names: &[String]) -> Option<BTreeMap<String, BTreeMap<String, Vec<String>>>> {
    let per = names
        .iter()
        .map(|n| (n.clone(), vec!["chat".to_owned()]))
        .collect();
    Some([(AGENT.to_owned(), per)].into())
}

fn loaded_names(loaded: &BTreeMap<String, Vec<SharedSkill>>) -> Vec<String> {
    loaded
        .get(AGENT)
        .into_iter()
        .flatten()
        .map(|s| s.name.clone())
        .collect()
}

fn owner_setup(roots: &[Root], loaded: &BTreeMap<String, Vec<SharedSkill>>) -> OwnerSkillsSetup {
    let loaded_pairs = loaded
        .get(AGENT)
        .into_iter()
        .flatten()
        .map(|s| (s.name.clone(), s.sha256.clone()))
        .collect();
    let listed = [OLD.to_owned(), NEW.to_owned()].into_iter().collect();
    OwnerSkillsSetup {
        roots: roots.to_vec(),
        loaded: [(AGENT.to_owned(), loaded_pairs)].into(),
        listed: [(AGENT.to_owned(), listed)].into(),
        ..OwnerSkillsSetup::default()
    }
}

#[allow(clippy::needless_pass_by_value)]
fn send_request(_grant: &Grant, context: &str, parts: Value, task: Value) -> A2aRequest {
    let id = batonly_connector::ids::new_id();
    serde_json::from_value(json!({
        "a2a_version": "1.0",
        "extensions": ["https://batonly.ai/ext/task/v1"],
        "rpc": {
            "jsonrpc": "2.0",
            "id": id,
            "method": "SendMessage",
            "params": {
                "message": {
                    "messageId": batonly_connector::ids::new_id(),
                    "contextId": context,
                    "role": "ROLE_USER",
                    "parts": parts,
                },
                "configuration": {"acceptedOutputModes": ["text/plain"], "returnImmediately": true},
            },
        },
        "task": task,
    }))
    .unwrap()
}

fn task_sidecar(grant: &Grant, skill: Option<&str>, card: Option<Value>) -> Value {
    let mut v = json!({
        "grant_id": grant.grant_id.as_str(),
        "grant_revision": grant.revision,
        "agent_id": AGENT,
        "mode": 1,
    });
    if let Some(s) = skill {
        v["skill_id"] = json!(s);
    }
    if let Some(c) = card {
        v["card"] = c;
    }
    v
}

/// A first pass of a card for `skill`, with one gap filled.
fn card_pass(grant: &Grant, skill: &str, gap: &str, card_revision: u64) -> A2aRequest {
    send_request(
        grant,
        &batonly_connector::ids::new_id(),
        json!([{"text": "Keep it short."}]),
        task_sidecar(
            grant,
            Some(skill),
            Some(json!({"gaps": [gap], "card_revision": card_revision})),
        ),
    )
}

/// A plain "Something else" question.
fn something_else(grant: &Grant, text: &str) -> A2aRequest {
    send_request(
        grant,
        &batonly_connector::ids::new_id(),
        json!([{"text": text}]),
        task_sidecar(grant, None, None),
    )
}

/// A task naming `skill` with no card (for a refusal by name; or a bare
/// pass when cards are not in play).
fn named_task(grant: &Grant, skill: &str, text: &str) -> A2aRequest {
    send_request(
        grant,
        &batonly_connector::ids::new_id(),
        json!([{"text": text}]),
        task_sidecar(grant, Some(skill), None),
    )
}

/// A task naming `skill` with a first-pass card (a forged/old card for a
/// skill the old friend must not reach).
fn named_card_task(grant: &Grant, skill: &str, gap: &str) -> A2aRequest {
    send_request(
        grant,
        &batonly_connector::ids::new_id(),
        json!([{"text": "Keep it short."}]),
        task_sidecar(
            grant,
            Some(skill),
            Some(json!({"gaps": [gap], "card_revision": 1})),
        ),
    )
}

fn task_id_of(resp: &JsonRpcResponse) -> String {
    let v = serde_json::to_value(resp).unwrap();
    v["result"]["task"]["id"]
        .as_str()
        .or_else(|| v["result"]["id"].as_str())
        .unwrap_or_else(|| panic!("no task in {v}"))
        .to_owned()
}

async fn terminal(
    h: &batonly_connector::daemon::DaemonHandle,
    resp: &JsonRpcResponse,
    within: Duration,
) -> batonly_connector::store::TaskRecord {
    let id = task_id_of(resp);
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let t = h.orchestrator().store().task(&id).unwrap().unwrap();
        if t.state.is_terminal() {
            return t;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for task {id} (state {:?}, meta {:?})",
            t.state,
            t.meta
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn reason_of(t: &batonly_connector::store::TaskRecord) -> &str {
    t.meta
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

// ========================= 1. shared OpenClaw ==========================

fn write_base(dir: &Path, port: u16) -> PathBuf {
    let ws_main = dir.join("ws-main");
    std::fs::create_dir_all(&ws_main).unwrap();
    let cfg = json!({
        "gateway": {"mode":"local","port":port,"bind":"loopback",
                    "auth":{"mode":"token","token":"gw-test-token"},"tailscale":{"mode":"off"}},
        "discovery": {"mdns":{"mode":"off"}},
        "agents": {"ownership":"explicit",
                   "defaults":{"systemAgent":{"agentId":"main"},"heartbeat":{"agentId":"main"}},
                   "entries":{"main":{"workspace": ws_main.to_str().unwrap()}}},
        "talk": {"agentId":"main"},
    });
    let p = dir.join("openclaw.json");
    std::fs::write(&p, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
    p
}

struct SharedGateway {
    dir: tempfile::TempDir,
    root: PathBuf,
    oc: FakeOpenClaw,
    control: Arc<FakeControl>,
    config_path: PathBuf,
}

impl SharedGateway {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let oc = FakeOpenClaw::start(AGENT).await;
        let config_path = write_base(&root, oc.port());
        let control = FakeControl::new(&oc, &config_path);
        *control.copy_providers.lock().unwrap() = true;
        std::fs::create_dir_all(root.join("openclaw-state/agents")).unwrap();
        std::fs::create_dir_all(root.join("oc-tmp")).unwrap();
        Self {
            dir,
            root,
            oc,
            control,
            config_path,
        }
    }

    async fn adapter(&self, shared: &[SharedSkill]) -> Arc<OpenClawAdapter> {
        let mut cfg = openclaw_fake::adapter_config(
            &self.oc.url,
            AGENT,
            self.config_path.clone(),
            &self.root,
            self.root.join("journal.json"),
        );
        cfg.poll_initial = Duration::from_millis(5);
        cfg.poll_max = Duration::from_millis(20);
        cfg.follow_poll = Duration::from_millis(5);
        cfg.settle = Duration::ZERO;
        cfg.max_rate_wait = Duration::from_millis(200);
        cfg.peer_ready_wait = Duration::from_secs(5);
        cfg.live_check_interval = Duration::ZERO;
        cfg.poll_live_check_interval = Duration::ZERO;
        cfg.ended_grace = Duration::ZERO;
        cfg.ended_polls = 3;
        cfg.stop_wait = Duration::from_millis(300);
        cfg.stop_poll = Duration::from_millis(5);
        cfg.shared_skills = shared.to_vec();
        let a = OpenClawAdapter::start(cfg, self.control.clone())
            .await
            .unwrap();
        batonly_connector::daemon::wait_runtime_ready(&a, T)
            .await
            .unwrap();
        Arc::new(a)
    }

    fn workspace(&self) -> PathBuf {
        self.root.join("batonly-shared").join(AGENT)
    }

    async fn start_daemon(
        &self,
        b_dir: &Path,
        relay: &Relay,
        roots: &[Root],
        loaded: &BTreeMap<String, Vec<SharedSkill>>,
        adapter: Arc<OpenClawAdapter>,
    ) -> Daemon {
        let mut o = DaemonOptions::new(
            b_dir.to_path_buf(),
            agents(),
            adapter as Arc<dyn RuntimeAdapter>,
        );
        o.tick = NO_WATCH_TICK;
        o.orchestrator.ready_poll = Duration::from_millis(10);
        o.relay_url = Some(relay.url());
        o.control_socket = true;
        o.skill_runs_in = runs_in(&loaded_names(loaded));
        o.owner_skills = Some(owner_setup(roots, loaded));
        let d = Daemon::start(o).unwrap();
        assert!(d.wait_ready(T).await, "daemon reconciled");
        assert!(d.wait_connected(T).await, "daemon connected");
        d
    }
}

/// `skill.list`'s row for `skill` says a restart is waiting to apply it.
async fn waiting_for_skill(b_dir: &Path, skill: &str) -> bool {
    let mut s = Socket::open(b_dir).await;
    let v = s.ok("skill.list", json!({"agent": AGENT})).await;
    let rows = v["skills"]
        .as_array()
        .unwrap_or_else(|| panic!("no skills in {v}"));
    let row = rows
        .iter()
        .find(|r| r["name"].as_str() == Some(skill))
        .unwrap_or_else(|| panic!("no row for {skill} in {v}"));
    row["waiting"]
        .as_bool()
        .unwrap_or_else(|| panic!("no waiting flag in {row}"))
}

/// As `connector run` does for the next start: build the shared runtime
/// from every approved skill and start the daemon over the same files.
async fn restart_shared(
    gw: &SharedGateway,
    b_dir: &Path,
    relay: &Relay,
    roots: &[Root],
    cdir: &Path,
    old_daemon: Daemon,
    old_adapter: Arc<OpenClawAdapter>,
) -> (
    Daemon,
    Arc<OpenClawAdapter>,
    BTreeMap<String, Vec<SharedSkill>>,
) {
    old_daemon.shutdown().await;
    old_adapter.stop().await;
    let loaded = loaded_map(cdir);
    let shared = loaded.get(AGENT).cloned().unwrap_or_default();
    let adapter = gw.adapter(&shared).await;
    let daemon = gw
        .start_daemon(b_dir, relay, roots, &loaded, adapter.clone())
        .await;
    (daemon, adapter, loaded)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shared_openclaw_old_friend_keeps_working_after_new_skill_switch() {
    common::watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("shared-oc-b");
    let old_dir = scratch("shared-oc-old");
    let new_dir = scratch("shared-oc-new");
    let old_dev = pair(&relay, &b_dir, &old_dir).await;

    let gw = SharedGateway::new().await;
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    let src = b_dir.join("owner-skills");
    write_skill_source(&src, OLD, OLD_BODY);
    write_skill_source(&src, NEW, NEW_BODY);
    let roots = vec![Root {
        kind: RootKind::OpenclawManaged,
        dir: src,
    }];
    // At the first start only `old` is switched on and approved.
    switch_on_skill(&cdir, &roots, OLD);
    owner_skills::set_something_else(&cdir, AGENT, true).unwrap();

    let loaded0 = loaded_map(&cdir);
    let adapter0 = gw
        .adapter(loaded0.get(AGENT).cloned().unwrap_or_default().as_slice())
        .await;
    let daemon0 = gw
        .start_daemon(&b_dir, &relay, &roots, &loaded0, adapter0.clone())
        .await;
    let h = daemon0.handle();
    let old_grant = h.issue_tied(&old_dev, &old_grant_spec()).await.unwrap();
    drop(h);

    // The owner switches on the new skill with "Something else" on.
    {
        let mut s = Socket::open(&b_dir).await;
        s.ok(
            "sharing.something_else_on",
            json!({"agent": AGENT, "confirmed": true}),
        )
        .await;
        s.ok(
            "skill.switch_on",
            json!({"agent": AGENT, "skill": NEW, "confirmed": true}),
        )
        .await;
    }

    // If the watch asks for a restart here (the bug), apply it as the
    // connector would; with the fix it does not, because the old grant
    // holds the new skill back.
    let (mut daemon, adapter, _loaded) = if waiting_for_skill(&b_dir, NEW).await {
        restart_shared(&gw, &b_dir, &relay, &roots, &cdir, daemon0, adapter0).await
    } else {
        (daemon0, adapter0, loaded0)
    };
    let h = daemon.handle();

    // Old friend: old card and plain "Something else" still complete.
    let r = h
        .orchestrator()
        .handle_request(
            &old_dev,
            None,
            card_pass(&old_grant, OLD, "the old task", 1),
        )
        .await;
    let t = terminal(&h, &r, T).await;
    assert_eq!(
        t.state,
        TaskState::Completed,
        "old card was cut off after the switch: {:?} {}",
        t.state,
        reason_of(&t)
    );
    let r = h
        .orchestrator()
        .handle_request(
            &old_dev,
            None,
            something_else(&old_grant, "What is a good book?"),
        )
        .await;
    let t = terminal(&h, &r, T).await;
    assert_eq!(
        t.state,
        TaskState::Completed,
        "plain Something else was cut off after the switch: {:?} {}",
        t.state,
        reason_of(&t)
    );

    // The shared workspace does not have the new skill while the old grant
    // is live.
    let ws = gw.workspace();
    assert!(
        !ws.join("skills").join(NEW).join("SKILL.md").is_file(),
        "the new skill is in the shared runtime while the old grant marks it never"
    );
    assert!(
        ws.join("skills").join(OLD).join("SKILL.md").is_file(),
        "the old skill is still loaded"
    );
    let status = gw.control.skills_status(AGENT).await.unwrap();
    let visible: Vec<&str> = status["skills"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert!(
        !visible.contains(&NEW),
        "the shared runtime lists the new skill: {visible:?}"
    );

    // Old friend cannot reach the new skill by name, by a card, or through
    // Something else (the runtime does not hold it).
    let r = h
        .orchestrator()
        .handle_request(&old_dev, None, named_task(&old_grant, NEW, "Use new."))
        .await;
    let t = terminal(&h, &r, T).await;
    assert_eq!(
        (t.state, reason_of(&t)),
        (TaskState::Rejected, "skill_denied"),
        "naming the new skill: {:?} {:?}",
        t.state,
        t.meta
    );
    let r = h
        .orchestrator()
        .handle_request(
            &old_dev,
            None,
            named_card_task(&old_grant, NEW, "the new task"),
        )
        .await;
    let t = terminal(&h, &r, T).await;
    assert_eq!(
        (t.state, reason_of(&t)),
        (TaskState::Rejected, "skill_denied"),
        "a card for the new skill: {:?} {:?}",
        t.state,
        t.meta
    );
    assert!(
        !ws.join("skills").join(NEW).join("SKILL.md").is_file(),
        "Something else did not install the new skill"
    );

    // Remove the old friend; now the next start loads the new skill.
    h.revoke_grant(&old_dev, "done").await.unwrap();
    drop(h);
    daemon.shutdown().await;
    adapter.stop().await;
    let loaded = loaded_map(&cdir);
    let shared = loaded.get(AGENT).cloned().unwrap_or_default();
    let adapter = gw.adapter(&shared).await;
    daemon = gw
        .start_daemon(&b_dir, &relay, &roots, &loaded, adapter.clone())
        .await;
    let h = daemon.handle();
    assert!(
        gw.workspace()
            .join("skills")
            .join(NEW)
            .join("SKILL.md")
            .is_file(),
        "the new skill did not load after the old friend was removed"
    );

    // A new invitee after the old friend is removed gets the new skill.
    let new_dev = pair(&relay, &b_dir, &new_dir).await;
    h.reload_peers();
    let new_grant = h.issue_tied(&new_dev, &new_grant_spec()).await.unwrap();
    let r = h
        .orchestrator()
        .handle_request(
            &new_dev,
            None,
            card_pass(&new_grant, NEW, "the new task", 1),
        )
        .await;
    let t = terminal(&h, &r, T).await;
    assert_eq!(
        t.state,
        TaskState::Completed,
        "new invitee's new card: {:?} {}",
        t.state,
        reason_of(&t)
    );
    daemon.shutdown().await;
    adapter.stop().await;
    drop(gw.dir);
}

// =================== 2. per-friend copies on OpenClaw ===================

#[derive(Default)]
struct DummyProxies {
    log: Mutex<Vec<(String, bool)>>,
}

#[async_trait::async_trait]
impl CopyProxies for DummyProxies {
    fn target(&self, _: Payer) -> Option<ProxyTarget> {
        Some(ProxyTarget {
            port: 18_901,
            model: "openai/gpt-4o-mini".into(),
        })
    }
    fn add(
        &self,
        _: &InstanceId,
        _: Payer,
        _: &batonly_proxy::Secret,
        _: &batonly_proxy::Secret,
    ) -> Result<(), String> {
        Ok(())
    }
    fn set_enabled(&self, id: &InstanceId, enabled: bool) -> Result<(), String> {
        self.log
            .lock()
            .unwrap()
            .push((id.as_str().to_owned(), enabled));
        Ok(())
    }
    async fn remove(&self, _: &InstanceId) -> Result<(), String> {
        Ok(())
    }
}

struct OcCopiesGateway {
    dir: tempfile::TempDir,
    root: PathBuf,
    oc: FakeOpenClaw,
    control: Arc<FakeControl>,
    config_path: PathBuf,
}

impl OcCopiesGateway {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let oc = FakeOpenClaw::start(AGENT).await;
        let config_path = write_base(&root, oc.port());
        let control = FakeControl::new(&oc, &config_path);
        *control.copy_providers.lock().unwrap() = true;
        std::fs::create_dir_all(root.join("openclaw-state/agents")).unwrap();
        std::fs::create_dir_all(root.join("oc-tmp")).unwrap();
        Self {
            dir,
            root,
            oc,
            control,
            config_path,
        }
    }

    async fn start_run(
        &self,
        b_dir: &Path,
        relay: &Relay,
        roots: &[Root],
        loaded: &BTreeMap<String, Vec<SharedSkill>>,
    ) -> OcCopiesRun {
        let cdir = connector_dir(b_dir);
        std::fs::create_dir_all(&cdir).unwrap();
        let mut cfg = openclaw_fake::adapter_config(
            &self.oc.url,
            AGENT,
            self.config_path.clone(),
            &self.root,
            self.root.join("journal.json"),
        );
        cfg.poll_initial = Duration::from_millis(5);
        cfg.poll_max = Duration::from_millis(20);
        cfg.follow_poll = Duration::from_millis(5);
        cfg.settle = Duration::ZERO;
        cfg.max_rate_wait = Duration::from_millis(200);
        cfg.peer_ready_wait = Duration::from_secs(5);
        cfg.live_check_interval = Duration::ZERO;
        cfg.poll_live_check_interval = Duration::ZERO;
        cfg.ended_grace = Duration::ZERO;
        cfg.ended_polls = 3;
        cfg.stop_wait = Duration::from_millis(300);
        cfg.stop_poll = Duration::from_millis(5);
        let icfg = InstancesConfig {
            purge_wait: Duration::from_millis(500),
            stop_poll: Duration::from_millis(10),
            archive_cache: ArchiveCache::At(self.root.join("oc-tmp/cache")),
            ..InstancesConfig::new(
                AGENT,
                self.config_path.clone(),
                self.root.clone(),
                self.root.join("openclaw-state"),
                cdir.clone(),
            )
        };
        let proxies = Arc::new(DummyProxies::default());
        let built = start_openclaw_with_copies(
            cfg,
            self.control.clone(),
            icfg,
            CopiesInputs {
                proxies,
                payers: Arc::default(),
                model_keys: Vec::new(),
                settings: InstanceSettings::default(),
                skills: skills_for(loaded),
            },
            &[],
        )
        .await
        .unwrap();
        let mut o = DaemonOptions::new(
            b_dir.to_path_buf(),
            agents(),
            built.adapter.clone() as Arc<dyn RuntimeAdapter>,
        );
        o.tick = NO_WATCH_TICK;
        o.orchestrator.ready_poll = Duration::from_millis(10);
        o.relay_url = Some(relay.url());
        o.copies = Some(built.setup);
        o.skill_runs_in = runs_in(&loaded_names(loaded));
        o.owner_skills = Some(owner_setup(roots, loaded));
        let daemon = Daemon::start(o).unwrap();
        assert!(daemon.wait_ready(T).await, "daemon reconciled");
        assert!(daemon.wait_connected(T).await, "daemon connected");
        OcCopiesRun {
            daemon,
            inst: built.instances,
            adapter: built.adapter,
        }
    }
}

struct OcCopiesRun {
    daemon: Daemon,
    inst: Arc<OpenClawInstances>,
    adapter: Arc<OpenClawAdapter>,
}

impl OcCopiesRun {
    async fn copy_of(&self, peer: &DeviceId) -> InstanceId {
        let v = self
            .daemon
            .handle()
            .instance_command(&json!({"op": "instance.list"}))
            .await;
        assert_eq!(v["ok"], true, "{v}");
        v["instances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["peer"].as_str() == Some(peer.as_str()))
            .unwrap_or_else(|| panic!("no copy of {peer} in {v}"))["instance_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    }

    fn h(&self) -> batonly_connector::daemon::DaemonHandle {
        self.daemon.handle()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn openclaw_copies_old_friend_keeps_old_skill_and_new_copy_gets_new() {
    common::watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("oc-copies-b");
    let old_dir = scratch("oc-copies-old");
    let new_dir = scratch("oc-copies-new");
    let old_dev = pair(&relay, &b_dir, &old_dir).await;

    let gw = OcCopiesGateway::new().await;
    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    let src = b_dir.join("owner-skills");
    write_skill_source(&src, OLD, OLD_BODY);
    write_skill_source(&src, NEW, NEW_BODY);
    let roots = vec![Root {
        kind: RootKind::OpenclawManaged,
        dir: src,
    }];
    switch_on_skill(&cdir, &roots, OLD);
    owner_skills::set_something_else(&cdir, AGENT, true).unwrap();
    let loaded0 = loaded_map(&cdir);

    let run0 = gw.start_run(&b_dir, &relay, &roots, &loaded0).await;
    let old_grant = run0
        .h()
        .issue_tied(&old_dev, &old_grant_spec())
        .await
        .unwrap();
    let old_copy = run0.copy_of(&old_dev).await;
    {
        let ws = run0.inst.workspace(&old_copy);
        assert!(
            ws.join("skills").join(OLD).join("SKILL.md").is_file(),
            "old friend's copy has its old skill"
        );
        assert!(
            !ws.join("skills").join(NEW).join("SKILL.md").is_file(),
            "old friend's copy has no new skill before the switch"
        );
    }
    run0.daemon.shutdown().await;
    run0.adapter.stop().await;

    // The owner switches on the new skill and a new friend is invited
    // afterwards; the next start builds copies from both skills.
    switch_on_skill(&cdir, &roots, NEW);
    owner_skills::set_something_else(&cdir, AGENT, true).unwrap();
    let new_dev = pair(&relay, &b_dir, &new_dir).await;
    let loaded = loaded_map(&cdir);
    let run = gw.start_run(&b_dir, &relay, &roots, &loaded).await;
    let h = run.h();
    h.reload_peers();

    // The existing old friend's copy still has only the old skill file.
    let old_copy_again = run.copy_of(&old_dev).await;
    let old_ws = run.inst.workspace(&old_copy_again);
    assert!(
        !old_ws.join("skills").join(NEW).join("SKILL.md").is_file(),
        "old friend's copy got the new skill file: {}",
        old_ws.display()
    );
    assert!(
        old_ws.join("skills").join(OLD).join("SKILL.md").is_file(),
        "old friend's copy lost its old skill file"
    );
    let old_text =
        std::fs::read_to_string(old_ws.join("skills").join(OLD).join("SKILL.md")).unwrap();
    assert!(old_text.contains(OLD_BODY));

    // The old friend's old card and plain question still complete.
    let r = h
        .orchestrator()
        .handle_request(
            &old_dev,
            None,
            card_pass(&old_grant, OLD, "the old task", 1),
        )
        .await;
    let t = terminal(&h, &r, T).await;
    assert_eq!(
        t.state,
        TaskState::Completed,
        "old friend's old card was cut off: {:?} {}",
        t.state,
        reason_of(&t)
    );
    let r = h
        .orchestrator()
        .handle_request(
            &old_dev,
            None,
            something_else(&old_grant, "What is a good book?"),
        )
        .await;
    let t = terminal(&h, &r, T).await;
    assert_eq!(
        t.state,
        TaskState::Completed,
        "old friend's Something else was cut off: {:?} {}",
        t.state,
        reason_of(&t)
    );

    // Old friend cannot reach the new skill by name or by a card; the
    // copy does not have it.
    let r = h
        .orchestrator()
        .handle_request(&old_dev, None, named_task(&old_grant, NEW, "Use new."))
        .await;
    let t = terminal(&h, &r, T).await;
    assert_eq!(
        (t.state, reason_of(&t)),
        (TaskState::Rejected, "skill_denied"),
        "old friend naming the new skill: {:?} {:?}",
        t.state,
        t.meta
    );
    let r = h
        .orchestrator()
        .handle_request(
            &old_dev,
            None,
            named_card_task(&old_grant, NEW, "the new task"),
        )
        .await;
    let t = terminal(&h, &r, T).await;
    assert_eq!(
        (t.state, reason_of(&t)),
        (TaskState::Rejected, "skill_denied"),
        "old friend passing a card for the new skill: {:?} {:?}",
        t.state,
        t.meta
    );
    assert!(
        !old_ws.join("skills").join(NEW).join("SKILL.md").is_file(),
        "old friend's copy got the new skill after Something else"
    );

    // The new friend's copy has the new skill and its card works.
    let new_grant = h.issue_tied(&new_dev, &new_grant_spec()).await.unwrap();
    let new_copy = run.copy_of(&new_dev).await;
    let new_ws = run.inst.workspace(&new_copy);
    let new_file = new_ws.join("skills").join(NEW).join("SKILL.md");
    assert!(
        new_file.is_file(),
        "new friend's copy lacks the new skill file: {}",
        new_ws.display()
    );
    let new_text = std::fs::read_to_string(&new_file).unwrap();
    assert!(new_text.contains(NEW_BODY));
    let r = h
        .orchestrator()
        .handle_request(
            &new_dev,
            None,
            card_pass(&new_grant, NEW, "the new task", 1),
        )
        .await;
    let t = terminal(&h, &r, T).await;
    assert_eq!(
        t.state,
        TaskState::Completed,
        "new friend's new card: {:?} {}",
        t.state,
        reason_of(&t)
    );
    run.daemon.shutdown().await;
    run.adapter.stop().await;
    drop(gw.dir);
}

// ==================== 3. per-friend copies on Hermes ====================

const HERMES_MODEL: &str = "test/model";

fn hermes_cfg() -> batonly_connector::daemon::ConnectorConfig {
    batonly_connector::daemon::ConnectorConfig::parse(&format!(
        "relay = \"ws://127.0.0.1:9/v1/ws\"\n[runtime]\nkind = \"hermes\"\n[runtime.model]\nprovider = \"openrouter\"\nmodel = \"{HERMES_MODEL}\"\nbase_url = \"http://127.0.0.1:9/v1\"\napi_key_env = \"OPENROUTER_API_KEY\"\n[[agents]]\nid = \"{AGENT}\"\nisolation = \"per_requester\"\nskills = [{{ id = \"{OLD}\" }}, {{ id = \"{NEW}\" }}]\n"
    ))
    .unwrap()
}

struct HermesRun {
    daemon: Daemon,
    instances: Arc<batonly_connector::runtime::hermes::instances::HermesInstances>,
    fakes: Arc<Mutex<HashMap<String, FakeAdapter>>>,
    _proxy: Arc<batonly_proxy::Proxy>,
}

impl HermesRun {
    fn h(&self) -> batonly_connector::daemon::DaemonHandle {
        self.daemon.handle()
    }

    async fn copy_of(&self, peer: &DeviceId) -> InstanceId {
        let v = self
            .h()
            .instance_command(&json!({"op": "instance.list"}))
            .await;
        assert_eq!(v["ok"], true, "{v}");
        v["instances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["peer"].as_str() == Some(peer.as_str()))
            .unwrap_or_else(|| panic!("no copy of {peer} in {v}"))["instance_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    }

    fn soul_of(&self, id: &InstanceId) -> String {
        let home = self.instances.home(id).unwrap();
        std::fs::read_to_string(home.root().join("SOUL.md")).unwrap()
    }
}

async fn start_hermes_run(
    b_dir: &Path,
    relay: &Relay,
    roots: &[Root],
    loaded: &BTreeMap<String, Vec<SharedSkill>>,
) -> HermesRun {
    let cdir = connector_dir(b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    let cdir = std::fs::canonicalize(&cdir).unwrap();
    let hm = batonly_connector::daemon::config::HermesModel {
        provider: "custom".into(),
        model: HERMES_MODEL.into(),
        base_url: Some("http://127.0.0.1:9/v1".into()),
        api_key_env: None,
        api_key_file: None,
        friends: false,
    };
    let (proxy, endpoint) = bind_mode1(
        HERMES_MODEL,
        "http://127.0.0.1:9/v1".into(),
        None,
        Some(batonly_connector::mode2::Mode1Metering {
            prices: mode1_prices(&hm),
            connector_dir: cdir.clone(),
            friends: false,
        }),
    )
    .await
    .unwrap();
    let proxy = Arc::new(proxy);
    let cfg = hermes_cfg();
    let mut inputs: CopiesInputs =
        copies_inputs(&cfg, None, Some((&proxy, &endpoint)), loaded, None).unwrap();
    let settings = InstanceSettings {
        hermes_min_free_memory_mb: 1,
        ..InstanceSettings::default()
    };
    inputs.settings = settings;
    let shared_slice = loaded.get(AGENT).map_or(&[][..], Vec::as_slice);
    let setup = HermesSetup {
        agent: AGENT,
        connector_dir: &cdir,
        hermes_bin: None,
        port: 0,
        mode1_file_turns: false,
        manage_gateway: true,
        model: None,
        mode1: None,
        mode2: None,
        supervisor: SupervisorTimings::default(),
        allow_unreviewed_version: false,
        allow_install_env: false,
        shared_skills: shared_slice,
        lookup: None,
        neutral_path: batonly_connector::neutral_path::NeutralSetting::Off,
    };
    let release = ReleaseCheck {
        bin: PathBuf::from("/nonexistent/hermes"),
        version: "test".into(),
        install_dir: PathBuf::from("/nonexistent"),
    };
    let clock: Arc<dyn batonly_connector::clock::Clock> =
        Arc::new(batonly_connector::clock::SystemClock);
    let icfg = hermes_copies_config(&setup, &release, &inputs, Arc::clone(&clock));
    let mut facts = batonly_connector::runtime::hermes::copy_facts("test", false, clock.now());
    facts.capabilities.poll_interval = Duration::from_millis(5);
    let fakes: Arc<Mutex<HashMap<String, FakeAdapter>>> = Arc::default();
    let opener: GatewayOpener = {
        let fakes = Arc::clone(&fakes);
        Arc::new(move |gw, _device| {
            let agent = gw.home().agent().to_owned();
            let f = fakes
                .lock()
                .unwrap()
                .entry(agent.clone())
                .or_insert_with(|| {
                    let f = FakeAdapter::new(
                        AdapterCapabilities {
                            streaming: true,
                            cancel: CancelSupport::Stops,
                            poll_interval: Duration::from_millis(5),
                            ..openclaw_like()
                        },
                        Arc::new(batonly_connector::clock::SystemClock),
                    );
                    f.set_default(Behaviour::complete_text(&format!("answer from {agent}")));
                    f
                })
                .clone();
            Ok(Arc::new(f) as Arc<dyn RuntimeAdapter>)
        })
    };
    let copies =
        build_hermes_copies(icfg, facts, Some(opener), Arc::clone(&inputs.skills), None).unwrap();
    let HermesCopies {
        instances,
        front,
        setup,
        ..
    } = copies;
    instances.set_fake_start(Arc::new(|_id, home| {
        Box::pin(async move {
            Ok(InstanceGateway::fake(
                home,
                1,
                Duration::ZERO,
                Arc::new(|| {}),
            ))
        })
    }));
    let mut o = DaemonOptions::new(b_dir.to_path_buf(), agents(), front);
    // Small enough to retry a task that raced the copy gateway's first
    // start; the 30 s owner-skills watch guard keeps the watch quiet.
    o.tick = Duration::from_millis(100);
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o.relay_url = Some(relay.url());
    o.mode1_proxy = Some((
        Arc::clone(&proxy),
        Mode2Settings {
            handover_quiet: Duration::ZERO,
            model: Some(HERMES_MODEL.into()),
            ..Mode2Settings::default()
        },
        batonly_connector::policy::Mode1Caps::default(),
    ));
    o.copies = Some(setup);
    o.skill_runs_in = runs_in(&loaded_names(loaded));
    o.owner_skills = Some(owner_setup(roots, loaded));
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await, "daemon reconciled");
    assert!(daemon.wait_connected(T).await, "daemon connected");
    HermesRun {
        daemon,
        instances,
        fakes,
        _proxy: proxy,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hermes_copies_old_friend_keeps_old_soul_and_new_copy_gets_new() {
    common::watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("hermes-copies-b");
    let old_dir = scratch("hermes-copies-old");
    let new_dir = scratch("hermes-copies-new");
    let old_dev = pair(&relay, &b_dir, &old_dir).await;

    let cdir = connector_dir(&b_dir);
    std::fs::create_dir_all(&cdir).unwrap();
    let src = b_dir.join("owner-skills");
    write_skill_source(&src, OLD, OLD_BODY);
    write_skill_source(&src, NEW, NEW_BODY);
    let roots = vec![Root {
        kind: RootKind::Hermes,
        dir: src,
    }];
    switch_on_skill(&cdir, &roots, OLD);
    owner_skills::set_something_else(&cdir, AGENT, true).unwrap();
    let loaded0 = loaded_map(&cdir);

    let run0 = start_hermes_run(&b_dir, &relay, &roots, &loaded0).await;
    let old_grant = run0
        .h()
        .issue_tied(&old_dev, &old_grant_spec())
        .await
        .unwrap();
    run0.daemon.shutdown().await;

    // The owner switches on the new skill; a new invitee follows.
    switch_on_skill(&cdir, &roots, NEW);
    owner_skills::set_something_else(&cdir, AGENT, true).unwrap();
    let new_dev = pair(&relay, &b_dir, &new_dir).await;
    let loaded = loaded_map(&cdir);
    let run = start_hermes_run(&b_dir, &relay, &roots, &loaded).await;
    let h = run.h();
    h.reload_peers();

    // Old friend's SOUL.md has the old skill body and no new skill body.
    let old_copy = run.copy_of(&old_dev).await;
    let old_soul = run.soul_of(&old_copy);
    assert!(
        old_soul.contains(OLD_BODY),
        "old friend's SOUL.md lacks the old skill:\n{old_soul}"
    );
    assert!(
        !old_soul.contains(NEW_BODY),
        "old friend's SOUL.md has the new skill:\n{old_soul}"
    );

    // Old friend's old card and plain question still complete.
    let r = h
        .orchestrator()
        .handle_request(
            &old_dev,
            None,
            card_pass(&old_grant, OLD, "the old task", 1),
        )
        .await;
    let t = terminal(&h, &r, T).await;
    assert_eq!(
        t.state,
        TaskState::Completed,
        "old friend's old card was cut off: {:?} {}",
        t.state,
        reason_of(&t)
    );
    let r = h
        .orchestrator()
        .handle_request(
            &old_dev,
            None,
            something_else(&old_grant, "What is a good book?"),
        )
        .await;
    let t = terminal(&h, &r, T).await;
    assert_eq!(
        t.state,
        TaskState::Completed,
        "old friend's Something else was cut off: {:?} {}",
        t.state,
        reason_of(&t)
    );

    // Old friend cannot reach the new skill by name or by a card; its
    // SOUL.md still has no new skill body.
    let r = h
        .orchestrator()
        .handle_request(&old_dev, None, named_task(&old_grant, NEW, "Use new."))
        .await;
    let t = terminal(&h, &r, T).await;
    assert_eq!(
        (t.state, reason_of(&t)),
        (TaskState::Rejected, "skill_denied"),
        "old friend naming the new skill: {:?} {:?}",
        t.state,
        t.meta
    );
    let r = h
        .orchestrator()
        .handle_request(
            &old_dev,
            None,
            named_card_task(&old_grant, NEW, "the new task"),
        )
        .await;
    let t = terminal(&h, &r, T).await;
    assert_eq!(
        (t.state, reason_of(&t)),
        (TaskState::Rejected, "skill_denied"),
        "old friend passing a card for the new skill: {:?} {:?}",
        t.state,
        t.meta
    );
    assert!(
        !run.soul_of(&old_copy).contains(NEW_BODY),
        "old friend's SOUL.md got the new skill after Something else"
    );

    // New friend's copy has the new skill body and its card works.
    let new_grant = h.issue_tied(&new_dev, &new_grant_spec()).await.unwrap();
    let new_copy = run.copy_of(&new_dev).await;
    let new_soul = run.soul_of(&new_copy);
    assert!(
        new_soul.contains(NEW_BODY),
        "new friend's SOUL.md lacks the new skill:\n{new_soul}"
    );
    let r = h
        .orchestrator()
        .handle_request(
            &new_dev,
            None,
            card_pass(&new_grant, NEW, "the new task", 1),
        )
        .await;
    let t = terminal(&h, &r, T).await;
    assert_eq!(
        t.state,
        TaskState::Completed,
        "new friend's new card: {:?} {}",
        t.state,
        reason_of(&t)
    );
    // The copy's runtime was actually sent the card's words.
    let sent = format!(
        "{:?}",
        run.fakes
            .lock()
            .unwrap()
            .get(new_copy.as_str())
            .unwrap()
            .submissions()
    );
    assert!(
        sent.contains("the new task"),
        "new copy was not sent the task: {sent}"
    );
    run.daemon.shutdown().await;
}

// ============== 4. explicit ask still waits for the owner ==============

/// A card-less admission harness with the fake runtime and a real
/// sentence record: a grant naming `old` `ask` waits for B (`AUTH_REQUIRED`)
/// and never reaches the runtime until approved.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn explicit_ask_on_an_old_grant_still_waits_for_the_owner() {
    common::watchdog();
    let relay = Relay::start().await;
    let b_dir = scratch("ask-b");
    let a_dir = scratch("ask-a");
    let a_dev = pair(&relay, &b_dir, &a_dir).await;
    let fake = FakeAdapter::new(
        AdapterCapabilities {
            cancel: CancelSupport::Stops,
            poll_interval: Duration::from_millis(5),
            ..openclaw_like()
        },
        Arc::new(batonly_connector::clock::SystemClock),
    );
    fake.set_default(Behaviour::complete_text("done"));
    let mut o = DaemonOptions::new(
        b_dir.to_path_buf(),
        vec![AgentSpec {
            id: AGENT.into(),
            name: Some("Research assistant".into()),
            description: Some("Summarises things.".into()),
            skills: vec![SkillSpec {
                id: OLD.into(),
                name: Some("Old".into()),
                description: Some("Does the old thing".into()),
                tags: vec![],
            }],
            mode3: None,
        }],
        Arc::new(fake.clone()),
    );
    o.tick = NO_WATCH_TICK;
    o.orchestrator.ready_poll = Duration::from_millis(10);
    o.relay_url = Some(relay.url());
    let daemon = Daemon::start(o).unwrap();
    assert!(daemon.wait_ready(T).await, "daemon reconciled");
    assert!(daemon.wait_connected(T).await, "daemon connected");
    let h = daemon.handle();
    // The old grant explicitly asks before each old-skill task.
    let spec = GrantSpec {
        skills: [(OLD.to_owned(), SkillPolicy::Ask)].into(),
        default_skill_policy: SkillPolicy::Never,
        plain_chat: Some(SkillPolicy::Never),
        unnamed_skills: UnnamedSkills::Unlisted,
        ..GrantSpec::default()
    };
    let grant = h.issue_tied(&a_dev, &spec).await.unwrap();
    let r = h
        .orchestrator()
        .handle_request(&a_dev, None, named_task(&grant, OLD, "Do the old thing."))
        .await;
    // It waits for B: AUTH_REQUIRED, not rejected and not run.
    let id = task_id_of(&r);
    let deadline = tokio::time::Instant::now() + T;
    let task = loop {
        let t = h.orchestrator().store().task(&id).unwrap().unwrap();
        if t.state == TaskState::AuthRequired || t.state.is_terminal() {
            break t;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "task never waited: {:?}",
            t.state
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(
        task.state,
        TaskState::AuthRequired,
        "explicit ask did not wait for the owner: {:?} {}",
        task.state,
        reason_of(&task)
    );
    assert_eq!(
        task.meta.get("reason").and_then(Value::as_str),
        Some("awaiting_provider_approval"),
        "{:?}",
        task.meta
    );
    assert!(
        fake.submissions().is_empty(),
        "the task ran before the owner approved"
    );
    daemon.shutdown().await;
}
